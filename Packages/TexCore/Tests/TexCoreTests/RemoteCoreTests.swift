import BuildCore
import Foundation
import GitCore
@testable import RemoteCore
import XCTest

private actor RecordingGate: MirrorWriteGate {
    var events: [String] = []
    func beginSyncCommit() async { events.append("begin") }
    func endSyncCommit() async { events.append("end") }
}

final class RemoteCoreTests: XCTestCase {
    // MARK: - ssh config

    func testConfigHostsSkipPatternsMatchBlocksAndKeepFirstValues() {
        let config = """
        # personal machines
        Host *
            ServerAliveInterval 30
        Host mini studio
            HostName mini.local
            User "jae hwan"
            Port=2222
            HostName ignored.local
        Host !blocked *.corp
            User nobody
        Match host mini
            User matched
        Host=lab
            Hostname = 10.0.0.5 # trailing comment
        Include extra
        """
        let hosts = SSHConfigParser.hosts(in: config) { argument in
            argument == "extra" ? ["Host included\n  User inc\nHost mini\n  User late"] : []
        }
        XCTAssertEqual(hosts.map(\.alias), ["mini", "studio", "lab", "included"])
        XCTAssertEqual(hosts[0], SSHHostEntry(alias: "mini", hostName: "mini.local", user: "jae hwan", port: 2222))
        XCTAssertEqual(hosts[1].hostName, "mini.local")
        XCTAssertEqual(hosts[2].hostName, "10.0.0.5")
        XCTAssertNil(hosts[2].user, "values under Match must not leak into later hosts")
        XCTAssertEqual(hosts[3].user, "inc")
        XCTAssertEqual(hosts[0].summary, "jae hwan@mini.local:2222")
    }

    func testIncludeGlobAndMissingConfig() throws {
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent("pitex-ssh-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: directory) }
        try "Host a\n".write(to: directory.appendingPathComponent("one.conf"), atomically: true, encoding: .utf8)
        try "Host b\n".write(to: directory.appendingPathComponent("two.conf"), atomically: true, encoding: .utf8)
        try "Host c\n".write(to: directory.appendingPathComponent("skip.txt"), atomically: true, encoding: .utf8)
        let main = directory.appendingPathComponent("config")
        try "Include \(directory.path)/*.conf\nHost main\n".write(to: main, atomically: true, encoding: .utf8)
        XCTAssertEqual(SSHConfigParser.loadHosts(from: main).map(\.alias), ["a", "b", "main"])
        XCTAssertEqual(SSHConfigParser.loadHosts(from: directory.appendingPathComponent("missing")), [])
        // R12M-34: ssh reads bytes, so a comment in a legacy encoding
        // (EUC-KR here), in the config or a file it includes, hides no host.
        let comment = Data([0x23, 0x20, 0xbc, 0xad, 0xb9, 0xf6, 0x0a])
        for (file, text) in [(main, "Include \(directory.path)/*.conf\nHost lab\n  HostName 10.0.0.5\n"),
                             (directory.appendingPathComponent("one.conf"), "Host a\n")] {
            try (comment + Data(text.utf8)).write(to: file)
        }
        let hosts = SSHConfigParser.loadHosts(from: main)
        XCTAssertEqual(hosts.map(\.alias), ["a", "b", "lab"])
        XCTAssertEqual(hosts.last?.hostName, "10.0.0.5")
        XCTAssertTrue(SSHConfigParser.matches("*.conf", "x.conf"))
        XCTAssertFalse(SSHConfigParser.matches("*.conf", "x.txt"))
        XCTAssertTrue(SSHConfigParser.matches("h?st", "host"))
    }

    // MARK: - connection and argv

    func testConnectionValidationRejectsOptionInjection() {
        XCTAssertNil(SSHConnection(name: "mini", destination: "mini").validationError)
        XCTAssertNotNil(SSHConnection(name: "x", destination: "-oProxyCommand=evil").validationError)
        XCTAssertNotNil(SSHConnection(name: "x", destination: "host name").validationError)
        XCTAssertNotNil(SSHConnection(name: "x", destination: "").validationError)
        XCTAssertNotNil(SSHConnection(name: "x", destination: "h", user: "-l").validationError)
        XCTAssertNotNil(SSHConnection(name: "x", destination: "h", user: "a@b").validationError)
        XCTAssertNotNil(SSHConnection(name: "x", destination: "h", port: 70000).validationError)
    }

    func testArgumentsQuoteTheScriptAndKeepDestinationAfterDoubleDash() throws {
        let connection = SSHConnection(name: "lab", destination: "lab.example", user: "me", port: 2200, identityFile: "/k/id")
        let client = SSHClient(connection: connection, controlDirectory: nil)
        let argv = try client.arguments(script: #"echo "$1""#, arguments: ["it's here"], tty: false)
        XCTAssertTrue(argv.contains("BatchMode=yes"))
        XCTAssertTrue(argv.contains("RemoteCommand=none"))
        XCTAssertFalse(argv.contains { $0.contains("StrictHostKeyChecking") }, "host keys stay checked")
        let dashes = try XCTUnwrap(argv.firstIndex(of: "--"))
        XCTAssertEqual(argv[dashes + 1], "lab.example")
        XCTAssertEqual(argv[dashes + 2], #"'/bin/sh' '-c' 'echo "$1"' 'pitex' 'it'\''s here'"#)
        XCTAssertEqual(Array(argv[(dashes - 8)..<dashes]), ["-l", "me", "-p", "2200", "-i", "/k/id", "-o", "IdentitiesOnly=yes"])
        XCTAssertThrowsError(try SSHClient(connection: SSHConnection(name: "x", destination: "-x"))
            .arguments(script: "true", arguments: [], tty: false))
    }

    // MARK: - hashing, parsing, planning

    func testControlDirectoryIsShortPrivateAndOwned() throws {
        let fileManager = FileManager.default
        // Room for "/<40 hex>.<16 chars>" under macOS's 104-byte socket limit.
        XCTAssertLessThan(try XCTUnwrap(SSHClient.defaultControlDirectory).path.utf8.count + 58, 104)
        let directory = URL(fileURLWithPath: "/tmp/pitex-cd-\(UUID().uuidString.prefix(8))")
        let link = URL(fileURLWithPath: "/tmp/pitex-cl-\(UUID().uuidString.prefix(8))")
        defer { try? fileManager.removeItem(at: directory); try? fileManager.removeItem(at: link) }
        XCTAssertEqual(SSHClient.usableControlDirectory(directory), directory, "created private on first use")
        try fileManager.setAttributes([.posixPermissions: 0o755], ofItemAtPath: directory.path)
        XCTAssertNil(SSHClient.usableControlDirectory(directory), "group/other access disables multiplexing")
        try fileManager.setAttributes([.posixPermissions: 0o700], ofItemAtPath: directory.path)
        try fileManager.createSymbolicLink(at: link, withDestinationURL: directory)
        XCTAssertNil(SSHClient.usableControlDirectory(link), "a symlink is not trusted")
        XCTAssertNil(SSHClient.usableControlDirectory(URL(fileURLWithPath: "/tmp/" + String(repeating: "x", count: 60))),
                     "too long for a socket path")
    }

    func testSHA256MatchesKnownVectors() {
        XCTAssertEqual(SHA256.hex(Data()), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855")
        XCTAssertEqual(SHA256.hex(Data("abc".utf8)), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")
        XCTAssertEqual(SHA256.hex(Data("abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq".utf8)),
                       "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1")
        XCTAssertEqual(SHA256.hex(Data(repeating: 0x61, count: 1_000_000)),
                       "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0")
    }

    /// R7M-06: the hasher the app uses (the system's on Apple platforms)
    /// agrees with the portable one however the bytes arrive.
    func testSystemAndPortableHashersAgree() {
        for size in [0, 1, 55, 56, 63, 64, 65, 1_000, 65_536, 131_079] {
            let data = Data((0..<size).map { UInt8(truncatingIfNeeded: $0 &* 31 &+ 7) })
            var portable = SHA256.PortableHasher()
            portable.update(data)
            var system = SHA256.Hasher()
            for start in stride(from: 0, to: size, by: 4_093) { system.update(data[start..<min(start + 4_093, size)]) }
            XCTAssertEqual(system.finalize(), portable.finalize(), "size \(size)")
        }
    }

    func testHashAndListingParsersDropUnsafeEntries() {
        let hash = String(repeating: "a", count: 64)
        let output = """
        \(hash)  ./main.tex
        \(hash) *./fig/plot.pdf
        \\\(hash)  ./weird\\nname
        \(hash)  -
        \(hash)  ./../escape.tex
        """
        XCTAssertEqual(RemoteScripts.parseHashes(output), ["main.tex": hash, "fig/plot.pdf": hash])
        let listing = RemoteDirectoryListing.parse("/home/me\nD/papers\nF/notes.md\nD/Archive\n")
        XCTAssertEqual(listing, RemoteDirectoryListing(path: "/home/me", folders: ["Archive", "papers"], files: ["notes.md"]))
        XCTAssertNil(RemoteDirectoryListing.parse("not a path\n"))
        let (now, stats, _) = RemoteScripts.parseStats(
            "1700000000\n12 1699999000 1699999001 77 ./main.tex\n9 1699999990 1699999995 78 ./fig/a b.pdf\n"
                + "0 1 1 5 /dev/null\n1 2 3 4 ./../escape.tex\nstat: cannot stat\n")
        XCTAssertEqual(now, 1_700_000_000)
        XCTAssertEqual(stats.mapValues { "\($0.key)|\($0.newest)" },
                       ["main.tex": "12 1699999000 1699999001 77|1699999001",
                        "fig/a b.pdf": "9 1699999990 1699999995 78|1699999995"])
        XCTAssertNil(RemoteScripts.parseStats("1 2 3 4 ./x\n").now, "no clock line")
        XCTAssertTrue(RemoteSyncRules.isSafeRelativePath("a/b.tex"))
        for path in ["", "/etc/passwd", "../x", "a/../b", "a//b", "a/./b", "a/\u{1}b"] {
            XCTAssertFalse(RemoteSyncRules.isSafeRelativePath(path), path)
        }
        XCTAssertTrue(RemoteSyncRules.isExcluded(name: ".main.tex.texspark-1234.tmp"))
        XCTAssertTrue(RemoteSyncRules.isExcluded(name: ".pitex-\(UUID().uuidString).tmp"))
        XCTAssertTrue(RemoteSyncRules.isExcluded(name: ".pitex-4242-7.zip.tmp"))  // the Linux submission archive temp
        XCTAssertFalse(RemoteSyncRules.isExcluded(name: "pitex-notes.tmp"))
        XCTAssertTrue(RemoteSyncRules.isExcluded(name: ".git"))
        XCTAssertFalse(RemoteSyncRules.isExcluded(name: "main.tex"))
    }

    func testPullPlanNeverOverwritesLocalEdits() {
        let plan = SyncPlanner.pull(
            remote: ["same": "1", "remoteEdit": "2b", "bothEdit": "3b", "converged": "4b", "new": "5", "newClash": "6r"],
            manifest: ["same": "1", "remoteEdit": "2", "bothEdit": "3", "converged": "4", "gone": "7", "goneEdited": "8"],
            local: ["same": "1", "remoteEdit": "2", "bothEdit": "3l", "converged": "4b", "newClash": "6l",
                    "gone": "7", "goneEdited": "8l"])
        XCTAssertEqual(plan.download, ["new", "remoteEdit"])
        XCTAssertEqual(plan.adopt, ["converged": "4b"])
        XCTAssertEqual(plan.delete, ["gone"])
        XCTAssertEqual(plan.conflicts, ["bothEdit", "goneEdited", "newClash"])
    }

    func testRemoteScriptsAreValidSingleLineSh() throws {
        for script in [RemoteScripts.statTree, RemoteScripts.statTreeWithDirs, RemoteScripts.hashPaths, RemoteScripts.probe, RemoteScripts.commitUpload,
                       RemoteScripts.tarOut, RemoteScripts.listDirectory, RemoteScripts.loginExec,
                       RemoteScripts.makeDirectories, RemoteScripts.gitState, RemoteScripts.gitExec] {
            XCTAssertFalse(script.contains("\n"), "csh login shells need single-line scripts")
            let process = Process()
            process.executableURL = URL(fileURLWithPath: "/bin/sh")
            process.arguments = ["-n", "-c", script]
            try process.run()
            process.waitUntilExit()
            XCTAssertEqual(process.terminationStatus, 0, script)
        }
    }

    /// The scripts on this platform must be byte-identical to the ones the
    /// Rust port emits — `remote-core`'s tests read the same fixtures.
    /// `hashPaths` and `probe` are the Rust `hash_readable_paths` and
    /// `probe_regular_files` (the fixtures `hashPaths.sh` and `probe.sh`
    /// stay for the older Rust variants); `commitUploadRegularFiles.sh` has
    /// no Rust counterpart until its `commit_upload` also refuses a FIFO.
    func testRemoteScriptsMatchGoldenFixtures() throws {
        // This file is at Packages/TexCore/Tests/TexCoreTests/ — the
        // repository root is five levels up.
        let root = URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent().deletingLastPathComponent()
            .deletingLastPathComponent().deletingLastPathComponent()
            .deletingLastPathComponent()
        let fixtures = root.appendingPathComponent("Fixtures/expected/remote-scripts")
        for (name, script) in [
            ("statTree.sh", RemoteScripts.statTree),
            ("hashReadablePaths.sh", RemoteScripts.hashPaths),
            ("probeRegularFiles.sh", RemoteScripts.probe),
            ("commitUploadRegularFiles.sh", RemoteScripts.commitUpload),
            ("tarOut.sh", RemoteScripts.tarOut),
            ("listDirectory.sh", RemoteScripts.listDirectory),
            ("loginExec.sh", RemoteScripts.loginExec),
            ("makeDirectories.sh", RemoteScripts.makeDirectories),
            ("gitState.sh", RemoteScripts.gitState),
            ("gitExec.sh", RemoteScripts.gitExec),
        ] {
            let fixture = try Data(contentsOf: fixtures.appendingPathComponent(name))
            XCTAssertEqual(
                Data(script.utf8), fixture,
                "\(name) must match the fixture shared with the Rust port")
        }
    }

    func testGitStateFramesKeepNULAndNewlineBytesAndRejectCutOutput() throws {
        let output = Data("0 6 0\n/repo\n0 12 2\n## main\0a\nb\0er1 0 0\n".utf8)
        let frames = try XCTUnwrap(RemoteScripts.parseGitState(output))
        XCTAssertEqual(frames.map(\.status), [0, 0, 1])
        XCTAssertEqual(frames.map(\.standardOutput), [Data("/repo\n".utf8), Data("## main\0a\nb\0".utf8), Data()])
        XCTAssertEqual(frames[1].standardError, Data("er".utf8))
        XCTAssertNil(RemoteScripts.parseGitState(output.dropLast(3)))
        XCTAssertNil(RemoteScripts.parseGitState(Data("0 99 0\nshort".utf8)))
        XCTAssertNil(RemoteScripts.parseGitState(Data("0 \(Int.max) \(Int.max)\nx".utf8)))
    }

    /// The device's /bin/sh (bash on macOS, whose `wc -c` pads with spaces)
    /// frames the same bytes git prints when run directly.
    func testGitStateScriptMatchesDirectGitOutput() throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent("pitex-git-state-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: root) }
        func run(_ executable: String, _ arguments: [String]) throws -> Data {
            let process = Process(), stdout = Pipe()
            process.executableURL = URL(fileURLWithPath: executable)
            process.arguments = arguments
            process.currentDirectoryURL = root
            process.standardOutput = stdout
            process.standardError = FileHandle.nullDevice
            try process.run()
            let data = stdout.fileHandleForReading.readDataToEndOfFile()
            process.waitUntilExit()
            return data
        }
        let shell = ProcessInfo.processInfo.environment["PITEX_TEST_SH"] ?? "/bin/sh"
        XCTAssertEqual(try XCTUnwrap(RemoteScripts.parseGitState(run(shell, ["-c", RemoteScripts.gitState, "sh"]))).count, 1,
                       "outside a repository only rev-parse runs")
        _ = try run("/usr/bin/git", ["init", "-q"])
        try "x".write(to: root.appendingPathComponent("odd\nname é.tex"), atomically: true, encoding: .utf8)
        let frames = try XCTUnwrap(RemoteScripts.parseGitState(run(shell, ["-c", RemoteScripts.gitState, "sh"])))
        XCTAssertEqual(frames.map(\.status), [0, 0, 1], "show-ref exits 1 in an unborn repository")
        XCTAssertEqual(frames[1].standardOutput, try run("/usr/bin/git", ["--no-optional-locks", "status", "--porcelain=v1",
                                                                         "-z", "--branch", "--untracked-files=normal"]))
        XCTAssertTrue(frames[1].standardOutput.contains(0))
    }

    /// R11M-35: the device's Git read runs in the C locale, so "not a
    /// repository" is recognised on a device set to another language (here
    /// a `git` that answers in Korean unless LC_ALL is C), and file names
    /// still arrive as their UTF-8 bytes.
    func testGitStateReadsNotARepositoryOnALocalizedDevice() async throws {
        let manager = FileManager.default
        let root = manager.temporaryDirectory.appendingPathComponent("pitex-git-locale-\(UUID().uuidString)")
        let bin = root.appendingPathComponent("bin"), outside = root.appendingPathComponent("outside")
        let repository = root.appendingPathComponent("repository")
        for folder in [bin, outside, repository] { try manager.createDirectory(at: folder, withIntermediateDirectories: true) }
        defer { try? manager.removeItem(at: root) }
        try """
        #!/bin/sh
        if [ "$LC_ALL" = C ]; then echo 'fatal: not a git repository (or any of the parent directories): .git' >&2
        else echo 'fatal: (현재 폴더 또는 상위 폴더 중 일부가) 깃 저장소가 아닙니다: .git' >&2; fi
        exit 128
        """.write(to: bin.appendingPathComponent("git"), atomically: true, encoding: .utf8)
        try manager.setAttributes([.posixPermissions: 0o700], ofItemAtPath: bin.appendingPathComponent("git").path)
        // A device user whose login shell speaks Korean, with `path` as PATH.
        let executable = root.appendingPathComponent("ssh-ko")
        func readGitState(in folder: URL, path: String) async throws -> [SSHCommandResult] {
            try "export PATH=\(SSHClient.quote(path)) LANG=ko_KR.UTF-8 LC_ALL=ko_KR.UTF-8\n"
                .write(to: root.appendingPathComponent(".profile"), atomically: true, encoding: .utf8)
            try "#!/bin/sh\nexport HOME=\(SSHClient.quote(root.path)) SHELL=/bin/sh\nfor argument do command=$argument; done\nexec /bin/sh -c \"$command\"\n"
                .write(to: executable, atomically: true, encoding: .utf8)
            try manager.setAttributes([.posixPermissions: 0o700], ofItemAtPath: executable.path)
            return try await SSHClient(connection: SSHConnection(name: "fixture", destination: "fixture"),
                                       sshExecutable: executable, controlDirectory: nil).readGitState(in: folder.path)
        }
        let notRepository = try await readGitState(in: outside, path: bin.path + ":/usr/bin:/bin")
        XCTAssertEqual(notRepository.count, 1)
        let answer = GitCommandResult(code: notRepository[0].status, stdout: notRepository[0].stdoutText,
                                      stderr: notRepository[0].stderrText)
        XCTAssertTrue(GitSupport.isNotRepositoryError(answer), answer.errorText)

        let git = Process()
        git.executableURL = URL(fileURLWithPath: "/usr/bin/git")
        git.arguments = ["init", "-q"]
        git.currentDirectoryURL = repository
        try git.run()
        git.waitUntilExit()
        try Data().write(to: repository.appendingPathComponent("한글 é.tex"))
        let frames = try await readGitState(in: repository, path: "/usr/bin:/bin")
        XCTAssertEqual(frames.map(\.status), [0, 0, 1])
        XCTAssertTrue(frames[1].stdoutText.contains("?? 한글 é.tex\0"), frames[1].stdoutText)
    }

    /// Runs a remote script with the local /bin/sh, as the device would.
    private func runScript(_ script: String, in root: URL, input: Data) throws -> String {
        let process = Process()
        // PITEX_TEST_SH tries another shell (macOS's /bin/sh is bash).
        process.executableURL = URL(fileURLWithPath: ProcessInfo.processInfo.environment["PITEX_TEST_SH"] ?? "/bin/sh")
        process.arguments = ["-c", script, "pitex", root.path]
        let stdin = Pipe(), stdout = Pipe()
        process.standardInput = stdin
        process.standardOutput = stdout
        try process.run()
        stdin.fileHandleForWriting.write(input)
        try stdin.fileHandleForWriting.close()
        let output = stdout.fileHandleForReading.readDataToEndOfFile()
        process.waitUntilExit()
        XCTAssertEqual(process.terminationStatus, 0)
        return String(decoding: output, as: UTF8.self)
    }

    func testCommitUploadAndProbeScriptsDecidePerFile() throws {
        let fileManager = FileManager.default
        let base = fileManager.temporaryDirectory.appendingPathComponent("pitex-script-\(UUID().uuidString)")
        defer { try? fileManager.removeItem(at: base) }
        let root = base.appendingPathComponent("project"), outside = base.appendingPathComponent("outside")
        let package = base.appendingPathComponent("package")
        for directory in [root, outside, package.appendingPathComponent("data/fresh"),
                          package.appendingPathComponent("data/link"), root.appendingPathComponent("dir.tex")] {
            try fileManager.createDirectory(at: directory, withIntermediateDirectories: true)
        }
        try fileManager.createSymbolicLink(at: root.appendingPathComponent("link"), withDestinationURL: outside)
        func put(_ text: String, _ path: String, in folder: URL) throws {
            try text.write(to: folder.appendingPathComponent(path), atomically: false, encoding: .utf8)
        }
        func hash(_ text: String) -> String { SHA256.hex(Data(text.utf8)) }
        try put("old", "keep.tex", in: root)
        try put("theirs", "moved.tex", in: root)
        try put("new", "same.tex", in: root)
        try put("exists", "taken.tex", in: root)
        // A lock left by a process that no longer exists is taken over.
        let finished = Process()
        finished.executableURL = URL(fileURLWithPath: "/bin/sh")
        finished.arguments = ["-c", "exit 0"]
        try finished.run()
        finished.waitUntilExit()
        try fileManager.createDirectory(at: root.appendingPathComponent(".pitex-upload.lock"), withIntermediateDirectories: true)
        try put("\(finished.processIdentifier)\n", ".pitex-upload.lock/pid", in: root)

        let uploads: [(path: String, base: String)] = [
            ("keep.tex", hash("old")), ("moved.tex", hash("old")), ("same.tex", hash("old")),
            ("fresh/one.tex", "-"), ("taken.tex", "-"), ("link/in.tex", "-"), ("dir.tex", "-"),
        ]
        var expect = ""
        for upload in uploads {
            try put("new", "data/" + upload.path, in: package)
            expect += "\(upload.base) \(hash("new")) \(upload.path)\n"
        }
        try put(expect, "expect", in: package)
        let archive = base.appendingPathComponent("upload.tar")
        let tar = Process()
        tar.executableURL = URL(fileURLWithPath: "/usr/bin/tar")
        tar.arguments = ["-cf", archive.path, "-C", package.path, "expect", "data"]
        try tar.run()
        tar.waitUntilExit()

        let output = try runScript(RemoteScripts.commitUpload, in: root, input: Data(contentsOf: archive))
        XCTAssertEqual(Set(output.split(separator: "\n").map(String.init)), [
            "U/keep.tex", "C/moved.tex", "S/same.tex", "U/fresh/one.tex", "C/taken.tex", "E/link/in.tex", "C/dir.tex",
        ])
        func read(_ path: String) -> String? { try? String(contentsOf: root.appendingPathComponent(path), encoding: .utf8) }
        XCTAssertEqual(read("keep.tex"), "new")
        XCTAssertEqual(read("moved.tex"), "theirs", "a changed remote file is never replaced")
        XCTAssertEqual(read("fresh/one.tex"), "new")
        XCTAssertEqual(read("taken.tex"), "exists")
        XCTAssertEqual(try fileManager.contentsOfDirectory(atPath: outside.path), [], "nothing written through the symlink")
        let leftovers = (fileManager.enumerator(atPath: root.path)?.allObjects as? [String] ?? [])
            .filter { ($0 as NSString).lastPathComponent.hasPrefix(".pitex-upload") }
        XCTAssertEqual(leftovers, [], "staging, backups and the lock are cleaned up")

        let probed = RemoteScripts.parseProbe(try runScript(
            RemoteScripts.probe, in: root,
            input: Data("keep.tex\ngone.tex\nnodir/x.tex\nlink/in.tex\ndir.tex\n".utf8)))
        XCTAssertEqual(probed, ["keep.tex": .file(hash("new")), "gone.tex": .absent, "nodir/x.tex": .absent,
                                "link/in.tex": .unavailable, "dir.tex": .unavailable])
    }

    func testProbeParserSeparatesPresentAbsentAndUnavailable() {
        let hash = String(repeating: "b", count: 64)
        let states = RemoteScripts.parseProbe("H\(hash)/a b.tex\nA/gone.tex\nE/locked/x.tex\nHzz/bad\n")
        XCTAssertEqual(states, ["a b.tex": .file(hash), "gone.tex": .absent, "locked/x.tex": .unavailable])
    }

    func testMirrorIsFoundAgainFromAnyPathInside() throws {
        let store = FileManager.default.temporaryDirectory.appendingPathComponent("pitex-store-\(UUID().uuidString)")
        defer { try? FileManager.default.removeItem(at: store) }
        let project = RemoteProject(connection: SSHConnection(name: "Mac mini", destination: "mini"), remoteRoot: "/Users/me/thesis")
        let mirror = try RemoteMirror.prepare(for: project, store: store)
        XCTAssertEqual(mirror.root.lastPathComponent, "thesis")
        XCTAssertEqual(RemoteMirror.containing(mirror.root.appendingPathComponent("ch/one.tex"), store: store)?.project, project)
        XCTAssertEqual(try RemoteMirror.prepare(for: project, store: store).directory, mirror.directory, "same folder, same mirror")
        XCTAssertNil(RemoteMirror.containing(mirror.directory.appendingPathComponent("manifest.json"), store: store))
        XCTAssertNil(RemoteMirror.containing(URL(fileURLWithPath: "/tmp/elsewhere.tex"), store: store))
    }

    /// R18M-16: a folder or file inside a mirror opens the mirror itself, whose root the device's paths start at.
    func testAMirrorsSubfolderOpensTheWholeMirror() throws {
        let store = FileManager.default.temporaryDirectory.appendingPathComponent("pitex-mirror-\(UUID().uuidString)", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: store) }
        let mirror = try RemoteMirror.prepare(
            for: RemoteProject(connection: SSHConnection(name: "box", destination: "example"), remoteRoot: "/home/u/thesis"), store: store)
        let paper = mirror.root.appendingPathComponent("paper", isDirectory: true)
        try FileManager.default.createDirectory(at: paper, withIntermediateDirectories: true)
        let main = paper.appendingPathComponent("main.tex")
        try "x".write(to: main, atomically: true, encoding: .utf8)
        for selected in [mirror.root, paper, main] {
            let found = try XCTUnwrap(RemoteMirror.containing(selected, store: store))
            let project = found.project(for: selected)
            // As spelled in `selected`, so the document's path stays below the root's.
            XCTAssertEqual(project.root.path, mirror.root.standardizedFileURL.path)
            XCTAssertEqual(project.selected.path, selected.standardizedFileURL.path)
        }
        // A link from elsewhere still opens the mirror, at the file it leads to.
        let link = store.appendingPathComponent("link", isDirectory: true)
        try FileManager.default.createSymbolicLink(at: link, withDestinationURL: paper)
        let linked = link.appendingPathComponent("main.tex")
        let project = try XCTUnwrap(RemoteMirror.containing(linked, store: store)).project(for: linked)
        XCTAssertEqual(project.selected.path, main.resolvingSymlinksInPath().path)
        XCTAssertTrue(project.selected.path.hasPrefix(project.root.path + "/paper/"))
    }

    /// R11M-21: a connection removed and added again with another key
    /// reaches the device with the new key at once, not after a relaunch,
    /// and windows on the folder still share one engine.
    func testSharedEngineTakesAConnectionReAddedWithAnotherKey() throws {
        let store = FileManager.default.temporaryDirectory.appendingPathComponent("pitex-rebind-\(UUID().uuidString)")
        defer { try? FileManager.default.removeItem(at: store) }
        let one = SSHConnection(name: "lab", destination: "lab.example", user: "me", identityFile: "/keys/one")
        let two = SSHConnection(name: "lab", destination: "lab.example", user: "me", identityFile: "/keys/two")
        let first = RemoteSync.shared(for: try RemoteMirror.prepare(for: RemoteProject(connection: one, remoteRoot: "/paper"), store: store))
        XCTAssertEqual(first.client.connection.identityFile, "/keys/one")
        let mirror = try RemoteMirror.prepare(for: RemoteProject(connection: two, remoteRoot: "/paper"), store: store)
        let second = RemoteSync.shared(for: try XCTUnwrap(RemoteMirror.containing(mirror.root, store: store)))
        XCTAssertEqual(second.client.connection.identityFile, "/keys/two")
        XCTAssertTrue(first === second)
    }

    /// R11M-33: the folder browser lists a folder picked from its list as
    /// named, even when the name ends in a space; only typed text is trimmed.
    func testListDirectoryTakesThePathAsGiven() async throws {
        let manager = FileManager.default
        let directory = manager.temporaryDirectory.appendingPathComponent("pitex-list-\(UUID().uuidString)")
        defer { try? manager.removeItem(at: directory) }
        for (folder, file) in [("draft", "plain.tex"), ("draft ", "spaced.tex")] {
            let url = URL(fileURLWithPath: directory.path + "/" + folder, isDirectory: true)
            try manager.createDirectory(at: url, withIntermediateDirectories: true)
            try Data().write(to: url.appendingPathComponent(file))
        }
        let client = try localShellClient(in: directory)
        let listing = try await client.listDirectory(directory.path + "/draft ")
        XCTAssertEqual(listing.files, ["spaced.tex"])
    }

    // MARK: - git on the device

    func testLocalURLMapsRepoPathsIntoTheMirror() {
        let project = RemoteProject(connection: SSHConnection(name: "dev", destination: "dev"), remoteRoot: "/srv/ws/sub")
        let mirror = RemoteMirror(directory: URL(fileURLWithPath: "/tmp/m"), project: project)

        // Repo rooted at the opened folder.
        XCTAssertEqual(mirror.localURL(toplevel: "/srv/ws/sub", path: "a/b.tex"),
                       mirror.root.appendingPathComponent("a/b.tex"))
        // Repo rooted above the opened folder: a change inside `sub/`
        // still lands in the mirror…
        XCTAssertEqual(mirror.localURL(toplevel: "/srv/ws", path: "sub/a.tex"),
                       mirror.root.appendingPathComponent("a.tex"))
        // …but a change in a sibling folder has no local copy.
        XCTAssertNil(mirror.localURL(toplevel: "/srv/ws", path: "other/a.tex"))
        // A toplevel unrelated to the project maps nothing.
        XCTAssertNil(mirror.localURL(toplevel: "/srv/other", path: "a.tex"))
        // Prefix trap: `/srv/ws/sub2` does not live under `/srv/ws/sub`.
        XCTAssertNil(mirror.localURL(toplevel: "/srv/ws", path: "sub2/a.tex"))
        // `..` resolves lexically: inside the repo it maps…
        XCTAssertEqual(mirror.localURL(toplevel: "/srv/ws/sub", path: "a/../b.tex"),
                       mirror.root.appendingPathComponent("b.tex"))
        // …but climbing above `remoteRoot` is rejected.
        XCTAssertNil(mirror.localURL(toplevel: "/srv/ws/sub", path: "../out.tex"))
        XCTAssertNil(mirror.localURL(toplevel: "/srv/ws/sub", path: "a/../../out.tex"))
        // The repo root itself is no file to open.
        XCTAssertNil(mirror.localURL(toplevel: "/srv/ws/sub", path: ""))
        // Trailing slashes and `.` inside the toplevel normalize away.
        XCTAssertEqual(mirror.localURL(toplevel: "/srv/ws/./sub/", path: "a.tex"),
                       mirror.root.appendingPathComponent("a.tex"))
    }

    func testNormalizedGitDevicePath() {
        XCTAssertEqual(RemoteMirror.normalizedGitDevicePath("/a//b/./c/../d"), "/a/b/d")
        XCTAssertEqual(RemoteMirror.normalizedGitDevicePath("/a/../"), "/")
        XCTAssertEqual(RemoteMirror.normalizedGitDevicePath("a/../b"), "b")
        XCTAssertEqual(RemoteMirror.normalizedGitDevicePath(""), "")
    }

    func testGitCommandWaitsForMirrorTransfer() async throws {
        let manager = FileManager.default
        let directory = manager.temporaryDirectory.appendingPathComponent("pitex-git-queue-\(UUID().uuidString)")
        let remote = directory.appendingPathComponent("remote")
        try manager.createDirectory(at: remote, withIntermediateDirectories: true)
        defer { try? manager.removeItem(at: directory) }
        let started = directory.appendingPathComponent("transfer-started")
        let release = directory.appendingPathComponent("release")
        let gitStarted = directory.appendingPathComponent("git-started")
        let executable = directory.appendingPathComponent("ssh-fixture")
        // Execute the production SSH command locally, pausing the hash
        // listing so a concurrent Git request would be observable.
        let script = """
        #!/bin/sh
        for argument do command=$argument; done
        case "$command" in
          *'find . '*)
            : > \(SSHClient.quote(started.path))
            count=0
            while [ ! -f \(SSHClient.quote(release.path)) ]; do
              count=$((count+1)); [ "$count" -lt 500 ] || exit 9
              sleep 0.02
            done ;;
          *GIT_TERMINAL_PROMPT=0*) : > \(SSHClient.quote(gitStarted.path)) ;;
        esac
        exec /bin/sh -c "$command"
        """
        try script.write(to: executable, atomically: true, encoding: .utf8)
        try manager.setAttributes([.posixPermissions: 0o700], ofItemAtPath: executable.path)
        let client = SSHClient(connection: SSHConnection(name: "fixture", destination: "fixture"),
                               sshExecutable: executable, controlDirectory: nil)
        let mirror = try RemoteMirror.prepare(
            for: RemoteProject(connection: client.connection, remoteRoot: remote.path),
            store: directory.appendingPathComponent("store"))
        let sync = RemoteSync(mirror: mirror, client: client)
        let transfer = Task { try await sync.pull() }
        defer { try? Data().write(to: release) }
        for _ in 0..<250 where !manager.fileExists(atPath: started.path) {
            try await Task.sleep(for: .milliseconds(20))
        }
        XCTAssertTrue(manager.fileExists(atPath: started.path), "transfer did not enter the fixture")
        let git = Task { try await sync.runGit(["--version"], in: remote.path) }
        try await Task.sleep(for: .milliseconds(150))
        XCTAssertFalse(manager.fileExists(atPath: gitStarted.path), "Git must wait until the transfer completes")
        try Data().write(to: release)
        _ = try await transfer.value
        let result = try await git.value
        XCTAssertEqual(result.status, 0, result.stderrText)
        XCTAssertTrue(result.stdoutText.hasPrefix("git version"))
        XCTAssertTrue(manager.fileExists(atPath: gitStarted.path))
    }

    /// A client whose "ssh" runs the command on this Mac: the production
    /// remote scripts against a local folder.
    private func localShellClient(in directory: URL) throws -> SSHClient {
        let executable = directory.appendingPathComponent("ssh-local")
        try "#!/bin/sh\nfor argument do command=$argument; done\nexec /bin/sh -c \"$command\"\n"
            .write(to: executable, atomically: true, encoding: .utf8)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: executable.path)
        return SSHClient(connection: SSHConnection(name: "fixture", destination: "fixture"),
                         sshExecutable: executable, controlDirectory: nil)
    }

    /// A local-shell "ssh" whose `sha256sum` appends every file it is given
    /// to `<directory>/hashed`: what a pull read on the device.
    private func hashLoggingClient(in directory: URL) throws -> SSHClient {
        let manager = FileManager.default
        let shims = directory.appendingPathComponent("shims")
        try manager.createDirectory(at: shims, withIntermediateDirectories: true)
        let log = SSHClient.quote(directory.appendingPathComponent("hashed").path)
        // macOS has only shasum; Linux CI images have sha256sum.
        let real = manager.isExecutableFile(atPath: "/usr/bin/sha256sum") ? "/usr/bin/sha256sum" : "/usr/bin/shasum -a 256"
        try "#!/bin/sh\nfor f do printf '%s\\n' \"$f\" >> \(log); done\nexec \(real) \"$@\"\n"
            .write(to: shims.appendingPathComponent("sha256sum"), atomically: true, encoding: .utf8)
        try manager.setAttributes([.posixPermissions: 0o700], ofItemAtPath: shims.appendingPathComponent("sha256sum").path)
        let executable = directory.appendingPathComponent("ssh-logging")
        try "#!/bin/sh\nfor argument do command=$argument; done\nPATH=\(SSHClient.quote(shims.path)):$PATH exec /bin/sh -c \"$command\"\n"
            .write(to: executable, atomically: true, encoding: .utf8)
        try manager.setAttributes([.posixPermissions: 0o700], ofItemAtPath: executable.path)
        return SSHClient(connection: SSHConnection(name: "fixture", destination: "fixture"),
                         sshExecutable: executable, controlDirectory: nil)
    }

    /// Files a pull handed to the device's hasher since the last call; clears the log.
    private func takeHashed(in directory: URL) -> [String] {
        let log = directory.appendingPathComponent("hashed")
        defer { try? FileManager.default.removeItem(at: log) }
        let text = (try? String(contentsOf: log, encoding: .utf8)) ?? ""
        return text.split(separator: "\n").map { $0.hasPrefix("./") ? String($0.dropFirst(2)) : String($0) }.sorted()
    }

    /// An idle pull reads no file on the device again: unchanged files keep
    /// their hash from the last pull. An edit that keeps the size and
    /// restores the modification time still moves the ctime, so it is
    /// hashed and taken.
    func testPullRehashesOnlyChangedRemoteFiles() async throws {
        let manager = FileManager.default
        let directory = manager.temporaryDirectory.appendingPathComponent("pitex-stat-cache-\(UUID().uuidString)")
        let remote = directory.appendingPathComponent("remote")
        try manager.createDirectory(at: remote, withIntermediateDirectories: true)
        defer { try? manager.removeItem(at: directory) }
        let names = (0..<20).map { String(format: "sec%02d.tex", $0) }
        for name in names {
            try "base".write(to: remote.appendingPathComponent(name), atomically: false, encoding: .utf8)
        }
        let client = try hashLoggingClient(in: directory)
        let mirror = try RemoteMirror.prepare(
            for: RemoteProject(connection: client.connection, remoteRoot: remote.path),
            store: directory.appendingPathComponent("store"))
        let sync = RemoteSync(mirror: mirror, client: client)
        // Past the racy window: a file changed within the last seconds is
        // never trusted by its stat.
        try await Task.sleep(for: .seconds(3))
        var report = try await sync.pull()
        XCTAssertEqual(report.downloaded.count, 20)
        XCTAssertEqual(takeHashed(in: directory), names)
        report = try await sync.pull()
        XCTAssertEqual(report.downloaded, [])
        XCTAssertEqual(takeHashed(in: directory), [], "an idle pull rehashed files")
        let edited = remote.appendingPathComponent("sec07.tex")
        var info = stat()
        XCTAssertEqual(lstat(edited.path, &info), 0)
        try "edit".write(to: edited, atomically: false, encoding: .utf8)
        #if canImport(Darwin)
        var times = [info.st_atimespec, info.st_mtimespec]
        #else
        var times = [info.st_atim, info.st_mtim]
        #endif
        XCTAssertEqual(utimensat(AT_FDCWD, edited.path, &times, 0), 0)
        report = try await sync.pull()
        XCTAssertEqual(takeHashed(in: directory), ["sec07.tex"])
        XCTAssertEqual(report.downloaded, ["sec07.tex"])
        XCTAssertEqual(try String(contentsOf: mirror.root.appendingPathComponent("sec07.tex"), encoding: .utf8), "edit")
    }

    /// R8M-06: a pull that finds the device as it was does not rewrite
    /// `hash-cache.json`.
    func testIdlePullDoesNotRewriteTheHashCache() async throws {
        let manager = FileManager.default
        let directory = manager.temporaryDirectory.appendingPathComponent("pitex-idle-cache-\(UUID().uuidString)")
        let remote = directory.appendingPathComponent("remote")
        try manager.createDirectory(at: remote, withIntermediateDirectories: true)
        defer { try? manager.removeItem(at: directory) }
        for index in 0..<4 {
            try "base".write(to: remote.appendingPathComponent("sec\(index).tex"), atomically: false, encoding: .utf8)
        }
        let client = try hashLoggingClient(in: directory)
        let mirror = try RemoteMirror.prepare(
            for: RemoteProject(connection: client.connection, remoteRoot: remote.path),
            store: directory.appendingPathComponent("store"))
        let sync = RemoteSync(mirror: mirror, client: client)
        try await Task.sleep(for: .seconds(3))
        try await sync.pull()
        try await sync.pull() // records the device stats the engine just saw
        try manager.removeItem(at: mirror.hashCacheURL)
        try await sync.pull()
        XCTAssertFalse(manager.fileExists(atPath: mirror.hashCacheURL.path), "an idle pull rewrote hash-cache.json")
    }

    /// A file changed within the device's last seconds can still change
    /// again in the same timestamp tick: its stat is not trusted next pull.
    func testPullDoesNotTrustARacyStat() async throws {
        let manager = FileManager.default
        let directory = manager.temporaryDirectory.appendingPathComponent("pitex-stat-racy-\(UUID().uuidString)")
        let remote = directory.appendingPathComponent("remote")
        try manager.createDirectory(at: remote, withIntermediateDirectories: true)
        defer { try? manager.removeItem(at: directory) }
        try "base".write(to: remote.appendingPathComponent("main.tex"), atomically: false, encoding: .utf8)
        let client = try hashLoggingClient(in: directory)
        let mirror = try RemoteMirror.prepare(
            for: RemoteProject(connection: client.connection, remoteRoot: remote.path),
            store: directory.appendingPathComponent("store"))
        let sync = RemoteSync(mirror: mirror, client: client)
        try await sync.pull()
        _ = takeHashed(in: directory)
        try await sync.pull()
        XCTAssertEqual(takeHashed(in: directory), ["main.tex"])
    }

    /// R14M-32: `hashPaths` skips unreadable files and exits 0, so `pull()`
    /// probes every listed file missing from `remote` and fails when a listed
    /// file is unreadable instead of silently reporting `.synced`.
    func testUnreadableDeviceFileFailsThePull() async throws {
        try XCTSkipIf(getuid() == 0, "root ignores file permissions")
        let manager = FileManager.default
        let directory = manager.temporaryDirectory.appendingPathComponent("pitex-unreadable-\(UUID().uuidString)")
        let remote = directory.appendingPathComponent("remote")
        try manager.createDirectory(at: remote, withIntermediateDirectories: true)
        defer { try? manager.removeItem(at: directory) }
        try "open".write(to: remote.appendingPathComponent("main.tex"), atomically: true, encoding: .utf8)
        let secret = remote.appendingPathComponent("secret.tex")
        try "secret".write(to: secret, atomically: true, encoding: .utf8)
        try manager.setAttributes([.posixPermissions: 0o000], ofItemAtPath: secret.path)
        defer { try? manager.setAttributes([.posixPermissions: 0o600], ofItemAtPath: secret.path) }
        let client = try localShellClient(in: directory)
        let mirror = try RemoteMirror.prepare(
            for: RemoteProject(connection: client.connection, remoteRoot: remote.path),
            store: directory.appendingPathComponent("store"))
        // The script itself skips what it cannot read and still exits 0.
        let hashed = try await client.run(RemoteScripts.hashPaths, arguments: [remote.path],
                                          input: Data("./main.tex\n./secret.tex\n".utf8), timeout: 10)
        XCTAssertEqual(hashed.status, 0, hashed.stderrText)
        XCTAssertEqual(RemoteScripts.parseHashes(hashed.stdoutText).keys.sorted(), ["main.tex"])
        let sync = RemoteSync(mirror: mirror, client: client)
        do {
            _ = try await sync.pull()
            XCTFail("An unreadable listed device file must fail the pull instead of reporting synced")
        } catch SSHError.remote {}
        XCTAssertFalse(manager.fileExists(atPath: mirror.root.appendingPathComponent("secret.tex").path))
        // Once readable, the pull downloads both files cleanly.
        try manager.setAttributes([.posixPermissions: 0o600], ofItemAtPath: secret.path)
        let recovered = try await sync.pull()
        XCTAssertEqual(recovered.downloaded, ["main.tex", "secret.tex"])
    }

    /// R7M-03: a FIFO where a synced file was is reported unavailable at
    /// once, by the probe and by an upload; neither opens it.
    func testFIFOAtASyncedPathNeverBlocksProbeOrUpload() async throws {
        let manager = FileManager.default
        let directory = manager.temporaryDirectory.appendingPathComponent("pitex-fifo-\(UUID().uuidString)")
        let remote = directory.appendingPathComponent("remote")
        try manager.createDirectory(at: remote, withIntermediateDirectories: true)
        defer { try? manager.removeItem(at: directory) }
        XCTAssertEqual(mkfifo(remote.appendingPathComponent("pipe.tex").path, 0o600), 0)
        try "plain".write(to: remote.appendingPathComponent("plain.tex"), atomically: true, encoding: .utf8)
        let client = try localShellClient(in: directory)

        let probed = try await client.run(RemoteScripts.probe, arguments: [remote.path],
                                          input: Data("pipe.tex\nplain.tex\n".utf8), timeout: 10)
        XCTAssertEqual(RemoteScripts.parseProbe(probed.stdoutText),
                       ["pipe.tex": .unavailable, "plain.tex": .file(SHA256.hex(Data("plain".utf8)))])

        let package = directory.appendingPathComponent("package")
        try manager.createDirectory(at: package.appendingPathComponent("data"), withIntermediateDirectories: true)
        let hash = SHA256.hex(Data("new".utf8))
        try "- \(hash) pipe.tex\n".write(to: package.appendingPathComponent("expect"), atomically: true, encoding: .utf8)
        try "new".write(to: package.appendingPathComponent("data/pipe.tex"), atomically: true, encoding: .utf8)
        let archive = directory.appendingPathComponent("upload.tar")
        let tar = Process()
        tar.executableURL = URL(fileURLWithPath: "/usr/bin/tar")
        tar.arguments = ["-cf", archive.path, "-C", package.path, "expect", "data"]
        try tar.run()
        tar.waitUntilExit()
        let committed = try await client.run(RemoteScripts.commitUpload, arguments: [remote.path], inputFile: archive, timeout: 10)
        XCTAssertEqual(committed.stdoutText, "E/pipe.tex\n")
    }

    /// R7M-03: a synced file replaced by a FIFO on the device does not hold
    /// up a pull, and the local copy is kept.
    func testPullOverAFIFOReplacingASyncedFileCompletes() async throws {
        let manager = FileManager.default
        let directory = manager.temporaryDirectory.appendingPathComponent("pitex-fifo-pull-\(UUID().uuidString)")
        let remote = directory.appendingPathComponent("remote")
        try manager.createDirectory(at: remote, withIntermediateDirectories: true)
        defer { try? manager.removeItem(at: directory) }
        try "chapter".write(to: remote.appendingPathComponent("chapter.tex"), atomically: true, encoding: .utf8)
        try "other".write(to: remote.appendingPathComponent("other.tex"), atomically: true, encoding: .utf8)
        let client = try localShellClient(in: directory)
        let mirror = try RemoteMirror.prepare(
            for: RemoteProject(connection: client.connection, remoteRoot: remote.path),
            store: directory.appendingPathComponent("store"))
        let sync = RemoteSync(mirror: mirror, client: client)
        try await sync.pull()
        try manager.removeItem(at: remote.appendingPathComponent("chapter.tex"))
        XCTAssertEqual(mkfifo(remote.appendingPathComponent("chapter.tex").path, 0o600), 0)
        try "other v2".write(to: remote.appendingPathComponent("other.tex"), atomically: true, encoding: .utf8)
        let report = try await sync.pull()
        XCTAssertEqual(report.downloaded, ["other.tex"], "the rest of the device's changes still arrive")
        XCTAssertEqual(report.deleted, [])
        XCTAssertEqual(try String(contentsOf: mirror.root.appendingPathComponent("chapter.tex"), encoding: .utf8), "chapter")
    }

    /// R7M-04: scanning the mirror takes a link at its word only as a link:
    /// a symlinked folder is not entered and a symlinked file is not read.
    func testPushNeverFollowsLinksInTheMirror() async throws {
        let manager = FileManager.default
        let directory = manager.temporaryDirectory.appendingPathComponent("pitex-links-\(UUID().uuidString)")
        let remote = directory.appendingPathComponent("remote")
        let outside = directory.appendingPathComponent("outside")
        try manager.createDirectory(at: remote, withIntermediateDirectories: true)
        try manager.createDirectory(at: outside.appendingPathComponent("folder"), withIntermediateDirectories: true)
        defer { try? manager.removeItem(at: directory) }
        try "secret".write(to: outside.appendingPathComponent("folder/secret.tex"), atomically: true, encoding: .utf8)
        try "secret".write(to: outside.appendingPathComponent("file.tex"), atomically: true, encoding: .utf8)
        try "main".write(to: remote.appendingPathComponent("main.tex"), atomically: true, encoding: .utf8)
        let client = try localShellClient(in: directory)
        let mirror = try RemoteMirror.prepare(
            for: RemoteProject(connection: client.connection, remoteRoot: remote.path),
            store: directory.appendingPathComponent("store"))
        let sync = RemoteSync(mirror: mirror, client: client)
        try await sync.pull()
        try manager.createSymbolicLink(at: mirror.root.appendingPathComponent("linked"),
                                       withDestinationURL: outside.appendingPathComponent("folder"))
        try manager.createSymbolicLink(at: mirror.root.appendingPathComponent("file.tex"),
                                       withDestinationURL: outside.appendingPathComponent("file.tex"))
        try "edited".write(to: mirror.root.appendingPathComponent("main.tex"), atomically: true, encoding: .utf8)
        let report = try await sync.push()
        XCTAssertEqual(report.uploaded, ["main.tex"])
        XCTAssertEqual(try manager.contentsOfDirectory(atPath: remote.path).sorted(), ["main.tex"])
    }

    /// R7M-05: a new engine on the same mirror (the next launch) does not
    /// make the device hash every file again, and still finds an edit made
    /// while it was gone.
    func testRelaunchedEngineReusesTheHashesOfTheLastPull() async throws {
        let manager = FileManager.default
        let directory = manager.temporaryDirectory.appendingPathComponent("pitex-relaunch-\(UUID().uuidString)")
        let remote = directory.appendingPathComponent("remote")
        try manager.createDirectory(at: remote, withIntermediateDirectories: true)
        defer { try? manager.removeItem(at: directory) }
        let names = (0..<6).map { String(format: "sec%02d.tex", $0) }
        for name in names {
            try "base \(name)".write(to: remote.appendingPathComponent(name), atomically: false, encoding: .utf8)
        }
        let client = try hashLoggingClient(in: directory)
        let mirror = try RemoteMirror.prepare(
            for: RemoteProject(connection: client.connection, remoteRoot: remote.path),
            store: directory.appendingPathComponent("store"))
        // Past the racy window: a file changed within the last seconds is
        // never trusted by its stat.
        try await Task.sleep(for: .seconds(3))
        let first = RemoteSync(mirror: mirror, client: client)
        try await first.pull()
        XCTAssertEqual(takeHashed(in: directory), names)
        try await first.pull() // records the device stats the engine just saw

        // `place` kept the hash of every file it stored.
        let cacheData = try Data(contentsOf: mirror.hashCacheURL)
        let cache = try XCTUnwrap(JSONSerialization.jsonObject(with: cacheData) as? [String: Any])
        let local = cache["local"] as? [String: [String: String]], device = cache["device"] as? [String: [String: String]]
        for name in names {
            XCTAssertEqual(local?[name]?["hash"], SHA256.hex(Data("base \(name)".utf8)), name)
            XCTAssertNotNil(device?[name], name)
        }

        let relaunched = RemoteSync(mirror: mirror, client: client)
        let report = try await relaunched.pull()
        XCTAssertEqual(report.downloaded, [])
        XCTAssertEqual(takeHashed(in: directory), [], "the relaunched engine rehashed device files")

        // An edit made while the app was closed is still found.
        let edited = mirror.root.appendingPathComponent("sec03.tex")
        var info = stat()
        XCTAssertEqual(lstat(edited.path, &info), 0)
        try "mine 03".write(to: edited, atomically: false, encoding: .utf8)
        let third = RemoteSync(mirror: mirror, client: client)
        let pushed = try await third.push()
        XCTAssertEqual(pushed.uploaded, ["sec03.tex"])
        XCTAssertEqual(try String(contentsOf: remote.appendingPathComponent("sec03.tex"), encoding: .utf8), "mine 03")
    }

    /// R7M-05: a manifest written before the hash cache existed loads, and
    /// a damaged cache only costs a rehash.
    func testOldManifestAndDamagedHashCacheStillLoad() async throws {
        let manager = FileManager.default
        let directory = manager.temporaryDirectory.appendingPathComponent("pitex-cache-damage-\(UUID().uuidString)")
        let remote = directory.appendingPathComponent("remote")
        try manager.createDirectory(at: remote, withIntermediateDirectories: true)
        defer { try? manager.removeItem(at: directory) }
        try "base".write(to: remote.appendingPathComponent("main.tex"), atomically: true, encoding: .utf8)
        let client = try localShellClient(in: directory)
        let mirror = try RemoteMirror.prepare(
            for: RemoteProject(connection: client.connection, remoteRoot: remote.path),
            store: directory.appendingPathComponent("store"))
        try await RemoteSync(mirror: mirror, client: client).pull()
        try Data("{ not json".utf8).write(to: mirror.hashCacheURL)
        let report = try await RemoteSync(mirror: mirror, client: client).pull()
        XCTAssertEqual(report.downloaded, [])
        XCTAssertEqual(report.conflicts, [])
        try manager.removeItem(at: mirror.hashCacheURL)
        let again = try await RemoteSync(mirror: mirror, client: client).push()
        XCTAssertEqual(again.uploaded, [])
    }

    /// R7M-10: `SSHClient.run` hands `maxStdoutBytes` through to the ssh process.
    func testRunCutsStdoutAtMaxStdoutBytes() async throws {
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent("pitex-cut-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: directory) }
        // An "ssh" that is `yes` itself: a shell between would leave the
        // flood running after ssh is ended.
        let executable = directory.appendingPathComponent("ssh-flood")
        try "#!/bin/sh\nexec yes\n".write(to: executable, atomically: true, encoding: .utf8)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: executable.path)
        let client = SSHClient(connection: SSHConnection(name: "fixture", destination: "fixture"),
                               sshExecutable: executable, controlDirectory: nil)
        let result = try await client.run("ignored", timeout: 10, maxStdoutBytes: 4_096)
        XCTAssertEqual(result.standardOutput.count, 4_096)
    }

    /// R8M-04: ssh ended on purpose at the cap exits 255 like a lost
    /// connection; the cut output is the result, not an error.
    func testRunCutAtMaxStdoutBytesIsNotAConnectionError() async throws {
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent("pitex-cut255-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: directory) }
        let executable = directory.appendingPathComponent("ssh-flood")
        // Foundation may start the child with SIGTERM blocked; unblocking it
        // makes the fake end like OpenSSH does, with status 255.
        try """
            #!/usr/bin/perl
            use POSIX;
            $SIG{TERM} = sub { exit 255 };
            sigprocmask(SIG_UNBLOCK, POSIX::SigSet->new(SIGTERM));
            $| = 1;
            print "0123456789012345678901234567890123456789\\n" while 1;
            """.write(to: executable, atomically: true, encoding: .utf8)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: executable.path)
        let client = SSHClient(connection: SSHConnection(name: "fixture", destination: "fixture"),
                               sshExecutable: executable, controlDirectory: nil)
        let result = try await client.run("ignored", timeout: 10, maxStdoutBytes: 4_096)
        XCTAssertEqual(result.standardOutput.count, 4_096)
        XCTAssertTrue(result.truncated)
    }

    /// R8M-04: a real exit 255 below the cap is still a lost connection.
    func testRunStatus255BelowTheCapIsAConnectionError() async throws {
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent("pitex-lost255-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: directory) }
        let executable = directory.appendingPathComponent("ssh-lost")
        try "#!/bin/sh\necho partial\necho 'no route' >&2\nexit 255\n".write(to: executable, atomically: true, encoding: .utf8)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: executable.path)
        let client = SSHClient(connection: SSHConnection(name: "fixture", destination: "fixture"),
                               sshExecutable: executable, controlDirectory: nil)
        do {
            _ = try await client.run("ignored", timeout: 10, maxStdoutBytes: 4_096)
            XCTFail("expected a connection error")
        } catch SSHError.connection {}
    }

    /// A local-shell "ssh" that rewrites `remote/main.tex` to `torn` right
    /// before the next `tar` read, once per `arm` file: the archived bytes
    /// no longer match the listing the pull planned from, as with a file
    /// truncated or rewritten while tar read it.
    private func tearingClient(in directory: URL, remote: URL, arm: URL) throws -> SSHClient {
        let executable = directory.appendingPathComponent("ssh-tearing")
        let armPath = SSHClient.quote(arm.path), file = SSHClient.quote(remote.appendingPathComponent("main.tex").path)
        try """
        #!/bin/sh
        for argument do command=$argument; done
        case "$command" in *'tar -cf'*) if [ -f \(armPath) ]; then rm \(armPath); printf torn > \(file); fi ;; esac
        exec /bin/sh -c "$command"

        """.write(to: executable, atomically: true, encoding: .utf8)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: executable.path)
        return SSHClient(connection: SSHConnection(name: "fixture", destination: "fixture"),
                         sshExecutable: executable, controlDirectory: nil)
    }

    private func tearingFixture(_ tag: String) throws -> (directory: URL, remote: URL, arm: URL, mirror: RemoteMirror, sync: RemoteSync) {
        let manager = FileManager.default
        let directory = manager.temporaryDirectory.appendingPathComponent("pitex-\(tag)-\(UUID().uuidString)")
        let remote = directory.appendingPathComponent("remote")
        try manager.createDirectory(at: remote, withIntermediateDirectories: true)
        try "base".write(to: remote.appendingPathComponent("main.tex"), atomically: true, encoding: .utf8)
        let arm = directory.appendingPathComponent("arm")
        let client = try tearingClient(in: directory, remote: remote, arm: arm)
        let mirror = try RemoteMirror.prepare(
            for: RemoteProject(connection: client.connection, remoteRoot: remote.path),
            store: directory.appendingPathComponent("store"))
        return (directory, remote, arm, mirror, RemoteSync(mirror: mirror, client: client))
    }

    /// R14M-31: a download whose bytes differ from the listed hash is not the
    /// file the pull planned for: it must fail the pull instead of reporting
    /// `.synced`, leave the local file untouched, and retry on the next pull.
    func testPullFailsOnDownloadThatDiffersFromTheListing() async throws {
        let (directory, remote, arm, mirror, sync) = try tearingFixture("torn-pull")
        defer { try? FileManager.default.removeItem(at: directory) }
        let local = mirror.root.appendingPathComponent("main.tex")
        try await sync.pull()
        try "device".write(to: remote.appendingPathComponent("main.tex"), atomically: true, encoding: .utf8)
        try Data().write(to: arm)
        do {
            _ = try await sync.pull()
            XCTFail("A torn download must fail the pull instead of reporting synced")
        } catch SSHError.remote {}
        XCTAssertEqual(try String(contentsOf: local, encoding: .utf8), "base")
        // The next pull plans from the device's current bytes and takes them.
        let report = try await sync.pull()
        XCTAssertEqual(report.downloaded, ["main.tex"])
        XCTAssertEqual(try String(contentsOf: local, encoding: .utf8), "torn")
        let pushed = try await sync.push()
        XCTAssertEqual(pushed.uploaded, [], "the baseline matches the device")
    }

    /// `push(only:)` uploads what one edit wrote; other pending mirror
    /// changes stay local until a full push (an explicit Save).
    func testPushOnlyUploadsTheNamedPaths() async throws {
        let (directory, remote, _, mirror, sync) = try tearingFixture("push-only")
        defer { try? FileManager.default.removeItem(at: directory) }
        try await sync.pull()
        try "edited".write(to: mirror.root.appendingPathComponent("main.tex"), atomically: true, encoding: .utf8)
        try "draft".write(to: mirror.root.appendingPathComponent("draft.tex"), atomically: true, encoding: .utf8)
        let report = try await sync.push(only: ["main.tex"])
        XCTAssertEqual(report.uploaded, ["main.tex"])
        XCTAssertEqual(try String(contentsOf: remote.appendingPathComponent("main.tex"), encoding: .utf8), "edited")
        XCTAssertFalse(FileManager.default.fileExists(atPath: remote.appendingPathComponent("draft.tex").path))
        let saved = try await sync.push()
        XCTAssertEqual(saved.uploaded, ["draft.tex"])
    }

    /// Taking the device's side of a conflict downloads after probing;
    /// bytes that no longer match the probe must not replace the local copy.
    func testResolveRefusesDownloadThatDiffersFromTheProbe() async throws {
        let (directory, remote, arm, mirror, sync) = try tearingFixture("torn-resolve")
        defer { try? FileManager.default.removeItem(at: directory) }
        let local = mirror.root.appendingPathComponent("main.tex")
        try await sync.pull()
        try "mine".write(to: local, atomically: true, encoding: .utf8)
        try "device".write(to: remote.appendingPathComponent("main.tex"), atomically: true, encoding: .utf8)
        let conflicts = try await sync.pull().conflicts
        XCTAssertEqual(conflicts, ["main.tex"])
        try Data().write(to: arm)
        do {
            _ = try await sync.resolve("main.tex", keepLocal: false)
            XCTFail("a download that no longer matches the probe must not be taken")
        } catch {}
        XCTAssertEqual(try String(contentsOf: local, encoding: .utf8), "mine")
        let remaining = try await sync.resolve("main.tex", keepLocal: false)
        XCTAssertEqual(remaining, [])
        XCTAssertEqual(try String(contentsOf: local, encoding: .utf8), "torn")
    }

    /// R03: a mirror edit that keeps the file's size and modification time
    /// (a timestamp-preserving copy or restore) must still be compared by
    /// its bytes before a pull replaces or deletes it.
    func testPullKeepsMirrorEditThatPreservesSizeAndModificationDate() async throws {
        let manager = FileManager.default
        let directory = manager.temporaryDirectory.appendingPathComponent("pitex-stale-cache-\(UUID().uuidString)")
        let remote = directory.appendingPathComponent("remote")
        try manager.createDirectory(at: remote, withIntermediateDirectories: true)
        defer { try? manager.removeItem(at: directory) }
        for name in ["edited.tex", "removed.tex"] {
            try "base".write(to: remote.appendingPathComponent(name), atomically: true, encoding: .utf8)
        }
        let client = try localShellClient(in: directory)
        let mirror = try RemoteMirror.prepare(
            for: RemoteProject(connection: client.connection, remoteRoot: remote.path),
            store: directory.appendingPathComponent("store"))
        let sync = RemoteSync(mirror: mirror, client: client)
        try await sync.pull()
        try await sync.pull() // caches size + date → hash of "base"
        for name in ["edited.tex", "removed.tex"] {
            let url = mirror.root.appendingPathComponent(name)
            var info = stat()
            XCTAssertEqual(lstat(url.path, &info), 0)
            try "mine".write(to: url, atomically: false, encoding: .utf8)
            #if canImport(Darwin)
            var times = [info.st_atimespec, info.st_mtimespec] // exact, to the nanosecond
            #else
            var times = [info.st_atim, info.st_mtim]
            #endif
            XCTAssertEqual(utimensat(AT_FDCWD, url.path, &times, 0), 0)
        }
        try "device".write(to: remote.appendingPathComponent("edited.tex"), atomically: true, encoding: .utf8)
        try manager.removeItem(at: remote.appendingPathComponent("removed.tex"))
        let report = try await sync.pull()
        XCTAssertEqual(try String(contentsOf: mirror.root.appendingPathComponent("edited.tex"), encoding: .utf8), "mine")
        XCTAssertEqual(try String(contentsOf: mirror.root.appendingPathComponent("removed.tex"), encoding: .utf8), "mine")
        XCTAssertEqual(report.conflicts, ["edited.tex", "removed.tex"])
    }

    /// R12: a case-only rename on a case-sensitive device must not delete
    /// the only copy in a case-insensitive mirror.
    func testCaseOnlyRemoteRenameKeepsTheMirrorFile() async throws {
        let manager = FileManager.default
        let directory = manager.temporaryDirectory.appendingPathComponent("pitex-case-rename-\(UUID().uuidString)")
        try manager.createDirectory(at: directory, withIntermediateDirectories: true)
        defer { try? manager.removeItem(at: directory) }
        let probe = directory.appendingPathComponent("Probe")
        try Data().write(to: probe)
        guard manager.fileExists(atPath: directory.appendingPathComponent("probe").path) else {
            throw XCTSkip("the temporary volume is case-sensitive")
        }
        // The device: a case-sensitive disk image.
        let image = directory.appendingPathComponent("device.dmg")
        let remote = directory.appendingPathComponent("remote")
        func hdiutil(_ arguments: [String]) throws -> Int32 {
            let process = Process()
            process.executableURL = URL(fileURLWithPath: "/usr/bin/hdiutil")
            process.arguments = arguments
            process.standardOutput = FileHandle.nullDevice
            try process.run()
            process.waitUntilExit()
            return process.terminationStatus
        }
        guard try hdiutil(["create", "-size", "8m", "-fs", "Case-sensitive APFS", "-volname", "PitexDevice", image.path]) == 0,
              try hdiutil(["attach", "-nobrowse", "-mountpoint", remote.path, image.path]) == 0 else {
            throw XCTSkip("could not mount a case-sensitive disk image")
        }
        defer { _ = try? hdiutil(["detach", "-force", remote.path]) }
        try "\\documentclass{article}\n".write(to: remote.appendingPathComponent("Main.tex"), atomically: true, encoding: .utf8)
        let client = try localShellClient(in: directory)
        let mirror = try RemoteMirror.prepare(
            for: RemoteProject(connection: client.connection, remoteRoot: remote.path),
            store: directory.appendingPathComponent("store"))
        let sync = RemoteSync(mirror: mirror, client: client)
        try await sync.pull()
        try manager.moveItem(at: remote.appendingPathComponent("Main.tex"), to: remote.appendingPathComponent("main.tex"))
        try await sync.pull()
        try await sync.pull()
        XCTAssertEqual(try manager.contentsOfDirectory(atPath: mirror.root.path).filter { $0.hasSuffix(".tex") }, ["main.tex"])
        XCTAssertEqual(try String(contentsOf: mirror.root.appendingPathComponent("main.tex"), encoding: .utf8),
                       "\\documentclass{article}\n")
        // Nothing to upload: the device and the mirror agree.
        let pushed = try await sync.push()
        XCTAssertEqual(pushed.uploaded, [])
    }

    /// R11M-11: which device paths would share one file or folder in a
    /// case-folding mirror.
    func testCaseClashesFoldFilesFoldersAndFileFolderPairs() {
        XCTAssertEqual(RemoteSyncRules.caseClashes(["Main.tex", "main.tex", "other.tex"]), ["main.tex"])
        XCTAssertEqual(RemoteSyncRules.caseClashes(["Chapters/one.tex", "chapters/two.tex", "main.tex"]), ["chapters/"])
        XCTAssertEqual(RemoteSyncRules.caseClashes(["Data", "data/x.tex"]), ["data/"])
        XCTAssertEqual(RemoteSyncRules.caseClashes(["chapters/one.tex", "chapters/two.tex", "Main.tex"]), [])
        XCTAssertTrue(RemoteSyncRules.isCaseClash("CHAPTERS/three.tex", ["chapters/"]))
        XCTAssertTrue(RemoteSyncRules.isCaseClash("Data", ["data/"]))
        XCTAssertFalse(RemoteSyncRules.isCaseClash("chapters-old/one.tex", ["chapters/"]))
    }

    /// A store on a case-folding volume (macOS temporary folders are) and a
    /// case-sensitive folder for the device, or a skip. The device is
    /// `PITEX_TEST_CASE_SENSITIVE_DIR` when set (Linux under a case-folding
    /// LD_PRELOAD shim), else a case-sensitive disk image (macOS).
    private func caseFoldingMirrorFixture(_ tag: String) throws -> (store: URL, remote: URL, client: SSHClient, cleanup: () -> Void) {
        let manager = FileManager.default
        let directory = manager.temporaryDirectory.appendingPathComponent("pitex-\(tag)-\(UUID().uuidString)")
        try manager.createDirectory(at: directory, withIntermediateDirectories: true)
        var cleanups: [() -> Void] = [{ try? manager.removeItem(at: directory) }]
        let cleanup = { cleanups.reversed().forEach { $0() } }
        func foldsCase(_ folder: URL) throws -> Bool {
            try Data().write(to: folder.appendingPathComponent("Probe"))
            defer { try? manager.removeItem(at: folder.appendingPathComponent("Probe")) }
            return manager.fileExists(atPath: folder.appendingPathComponent("probe").path)
        }
        guard try foldsCase(directory) else {
            cleanup()
            throw XCTSkip("the temporary volume is case-sensitive")
        }
        let remote: URL
        if let base = ProcessInfo.processInfo.environment["PITEX_TEST_CASE_SENSITIVE_DIR"] {
            remote = URL(fileURLWithPath: base).appendingPathComponent("\(tag)-\(UUID().uuidString)")
            try manager.createDirectory(at: remote, withIntermediateDirectories: true)
            cleanups.append { try? manager.removeItem(at: remote) }
        } else {
            remote = directory.appendingPathComponent("remote")
            func hdiutil(_ arguments: [String]) -> Int32 {
                let process = Process()
                process.executableURL = URL(fileURLWithPath: "/usr/bin/hdiutil")
                process.arguments = arguments
                process.standardOutput = FileHandle.nullDevice
                guard (try? process.run()) != nil else { return -1 }
                process.waitUntilExit()
                return process.terminationStatus
            }
            let image = directory.appendingPathComponent("device.dmg")
            guard hdiutil(["create", "-size", "8m", "-fs", "Case-sensitive APFS", "-volname", "PitexDevice", image.path]) == 0,
                  hdiutil(["attach", "-nobrowse", "-mountpoint", remote.path, image.path]) == 0 else {
                cleanup()
                throw XCTSkip("could not mount a case-sensitive disk image")
            }
            cleanups.append { _ = hdiutil(["detach", "-force", remote.path]) }
        }
        guard try !foldsCase(remote) else {
            cleanup()
            throw XCTSkip("the device folder is not case-sensitive")
        }
        return (directory.appendingPathComponent("store"), remote, try localShellClient(in: directory), cleanup)
    }

    /// R11M-11: a folder re-cased on the device (`Chapters/` to `chapters/`,
    /// as a `git pull` can do) is renamed in a case-folding mirror too, so a
    /// save replaces the file the build reads instead of recreating the old
    /// folder on the device beside it.
    func testFolderReCasedOnTheDeviceIsRenamedInTheMirror() async throws {
        let fixture = try caseFoldingMirrorFixture("recase")
        defer { fixture.cleanup() }
        let manager = FileManager.default
        try manager.createDirectory(at: fixture.remote.appendingPathComponent("Chapters"), withIntermediateDirectories: true)
        try "old text".write(to: fixture.remote.appendingPathComponent("Chapters/one.tex"), atomically: true, encoding: .utf8)
        try "main".write(to: fixture.remote.appendingPathComponent("main.tex"), atomically: true, encoding: .utf8)
        let mirror = try RemoteMirror.prepare(
            for: RemoteProject(connection: fixture.client.connection, remoteRoot: fixture.remote.path), store: fixture.store)
        let sync = RemoteSync(mirror: mirror, client: fixture.client)
        try await sync.pull()
        XCTAssertEqual(rename(fixture.remote.appendingPathComponent("Chapters").path,
                              fixture.remote.appendingPathComponent("chapters").path), 0)
        let pulled = try await sync.pull()
        XCTAssertEqual(pulled.conflicts, [])
        XCTAssertEqual(try manager.contentsOfDirectory(atPath: mirror.root.path).sorted(), ["chapters", "main.tex"])
        try "MY EDIT".write(to: mirror.root.appendingPathComponent("chapters/one.tex"), atomically: true, encoding: .utf8)
        let pushed = try await sync.push()
        XCTAssertEqual(pushed.uploaded, ["chapters/one.tex"])
        XCTAssertEqual(try manager.contentsOfDirectory(atPath: fixture.remote.path).sorted(), ["chapters", "main.tex"])
        XCTAssertEqual(try text(fixture.remote.appendingPathComponent("chapters/one.tex")), "MY EDIT")
    }

    /// R11M-11: device folders that differ only in letter case cannot both
    /// live in a case-folding mirror. Their files are reported as conflicts
    /// that cannot be settled here, and a save uploads nothing into either.
    func testDeviceFoldersDifferingOnlyInCaseAreLeftAloneAndBlockNothingElse() async throws {
        let fixture = try caseFoldingMirrorFixture("case-twins")
        defer { fixture.cleanup() }
        let manager = FileManager.default
        try manager.createDirectory(at: fixture.remote.appendingPathComponent("Chapters"), withIntermediateDirectories: true)
        try "upper one".write(to: fixture.remote.appendingPathComponent("Chapters/one.tex"), atomically: true, encoding: .utf8)
        try "upper two".write(to: fixture.remote.appendingPathComponent("Chapters/two.tex"), atomically: true, encoding: .utf8)
        try "main".write(to: fixture.remote.appendingPathComponent("main.tex"), atomically: true, encoding: .utf8)
        let mirror = try RemoteMirror.prepare(
            for: RemoteProject(connection: fixture.client.connection, remoteRoot: fixture.remote.path), store: fixture.store)
        let sync = RemoteSync(mirror: mirror, client: fixture.client)
        try await sync.pull()
        // On the device `two.tex` moves to a new `chapters/` beside `Chapters/`.
        try manager.createDirectory(at: fixture.remote.appendingPathComponent("chapters"), withIntermediateDirectories: true)
        XCTAssertEqual(rename(fixture.remote.appendingPathComponent("Chapters/two.tex").path,
                              fixture.remote.appendingPathComponent("chapters/two.tex").path), 0)
        let pulled = try await sync.pull()
        XCTAssertEqual(pulled.caseClashes, ["Chapters/one.tex", "chapters/two.tex"])
        // A conflict would refuse every save and build, and neither side can settle this one.
        XCTAssertEqual(pulled.conflicts, [])
        try "MAIN EDIT".write(to: mirror.root.appendingPathComponent("main.tex"), atomically: true, encoding: .utf8)
        let untouched = try await sync.push()
        XCTAssertEqual(untouched.uploaded, ["main.tex"])
        XCTAssertEqual(untouched.conflicts, [])
        // An edit of a clashing file is refused aloud, after the others went up.
        try "MAIN AGAIN".write(to: mirror.root.appendingPathComponent("main.tex"), atomically: true, encoding: .utf8)
        try "MY EDIT".write(to: mirror.root.appendingPathComponent("Chapters/two.tex"), atomically: true, encoding: .utf8)
        try "NEW".write(to: mirror.root.appendingPathComponent("Chapters/three.tex"), atomically: true, encoding: .utf8)
        do {
            try await sync.push()
            XCTFail("the edit did not reach the device and nothing said so")
        } catch {}
        XCTAssertEqual(try text(fixture.remote.appendingPathComponent("main.tex")), "MAIN AGAIN")
        do {
            try await sync.resolve("chapters/two.tex", keepLocal: false)
            XCTFail("Take Remote would write one device folder's file over the other's")
        } catch {}
        XCTAssertEqual(try manager.contentsOfDirectory(atPath: fixture.remote.appendingPathComponent("Chapters").path), ["one.tex"])
        XCTAssertEqual(try text(fixture.remote.appendingPathComponent("chapters/two.tex")), "upper two")
        // Told apart on the device, the folder syncs again.
        XCTAssertEqual(rename(fixture.remote.appendingPathComponent("chapters/two.tex").path,
                              fixture.remote.appendingPathComponent("Chapters/two.tex").path), 0)
        XCTAssertEqual(rmdir(fixture.remote.appendingPathComponent("chapters").path), 0)
        let settled = try await sync.pull()
        XCTAssertEqual(settled.conflicts, [])
        XCTAssertEqual(settled.caseClashes, [])
        let saved = try await sync.push()
        XCTAssertEqual(saved.uploaded, ["Chapters/three.tex", "Chapters/two.tex"])
        XCTAssertEqual(try text(fixture.remote.appendingPathComponent("Chapters/two.tex")), "MY EDIT")
    }

    /// R20D-03: two device files whose names APFS takes for one are reported and left alone; before,
    /// either answer to the conflict wrote one text over both. The mirror folds as its volume would.
    func testDeviceNamesThatFoldAlikeAreReportedByAPull() async throws {
        let manager = FileManager.default
        for (first, second) in FoldedFileNameTests.pairs {
            for foldsCase in [true, false] {
                let directory = manager.temporaryDirectory.appendingPathComponent("pitex-fold-\(UUID().uuidString)")
                defer { try? manager.removeItem(at: directory) }
                let remote = directory.appendingPathComponent("remote")
                try manager.createDirectory(at: remote, withIntermediateDirectories: true)
                for (name, text) in [(first, "one"), (second, "two"), ("main.tex", "main")] {
                    try text.write(to: remote.appendingPathComponent(name), atomically: false, encoding: .utf8)
                }
                guard try manager.contentsOfDirectory(atPath: remote.path).count == 3 else {
                    throw XCTSkip("the temporary volume cannot hold both files")
                }
                let client = try localShellClient(in: directory)
                let mirror = try RemoteMirror.prepare(
                    for: RemoteProject(connection: client.connection, remoteRoot: remote.path), store: directory.appendingPathComponent("store"))
                let sync = RemoteSync(mirror: mirror, client: client, foldsCase: foldsCase)
                let pulled = try await sync.pull()
                XCTAssertEqual(pulled.conflicts, [])
                XCTAssertEqual(Set(pulled.caseClashes), foldsCase ? [first, second] : [])
                XCTAssertEqual(Set(pulled.downloaded), foldsCase ? ["main.tex"] : ["main.tex", first, second])
                guard foldsCase else { continue }
                do {
                    try await sync.validateSaveAs(first, byteCount: 3)
                    XCTFail("the mirror cannot hold \(first) and \(second)")
                } catch {
                    XCTAssertTrue(error.localizedDescription.contains("cannot hold both"), "\(error)")
                }
                XCTAssertEqual(try text(remote.appendingPathComponent(first)), "one")
                XCTAssertEqual(try text(remote.appendingPathComponent(second)), "two")
            }
        }
    }

    /// R20D-03 on a real folding volume: no answer writes one text over both device files,
    /// and a device rename from one spelling to the other renames the mirror's copy.
    func testDeviceNamesThatFoldAlikeSurviveEveryAnswer() async throws {
        let fixture = try caseFoldingMirrorFixture("fold")
        defer { fixture.cleanup() }
        let manager = FileManager.default
        for (index, (first, second)) in FoldedFileNameTests.pairs.enumerated() {
            let remote = fixture.remote.appendingPathComponent("paper\(index)")
            try manager.createDirectory(at: remote, withIntermediateDirectories: true)
            let one = remote.appendingPathComponent(first), two = remote.appendingPathComponent(second)
            try "one".write(to: one, atomically: false, encoding: .utf8)
            let mirror = try RemoteMirror.prepare(
                for: RemoteProject(connection: fixture.client.connection, remoteRoot: remote.path), store: fixture.store)
            let sync = RemoteSync(mirror: mirror, client: fixture.client)
            try await sync.pull()
            try "two".write(to: two, atomically: false, encoding: .utf8)
            for keepLocal in [true, false] {
                let pulled = try await sync.pull()
                XCTAssertEqual(pulled.conflicts, [])
                XCTAssertEqual(Set(pulled.caseClashes), [first, second])
                for path in [first, second] {
                    do {
                        try await sync.resolve(path, keepLocal: keepLocal)
                        XCTFail("\(path) cannot be settled here")
                    } catch {}
                }
                _ = try await sync.push()
                XCTAssertEqual(try text(one), "one")
                XCTAssertEqual(try text(two), "two")
            }
            // Only the second name is left, with the first one's text: a rename.
            XCTAssertEqual(rename(one.path, two.path), 0)
            let renamed = try await sync.pull()
            XCTAssertEqual(renamed.conflicts + renamed.caseClashes, [])
            let names = try manager.contentsOfDirectory(atPath: mirror.root.path)
            XCTAssertEqual(names.map { Array($0.utf8) }, [Array(second.utf8)])
            try "edited".write(to: mirror.root.appendingPathComponent(second), atomically: true, encoding: .utf8)
            let pushed = try await sync.push()
            XCTAssertEqual(pushed.uploaded, [second])
            XCTAssertEqual(try manager.contentsOfDirectory(atPath: remote.path), [second])
            XCTAssertEqual(try text(two), "edited")
        }
    }

    /// R11M-08: Export compares the build's recorder with the sources' dates, which this Mac's clock sets;
    /// a device clock that is behind would make every recorder look older than the sources.
    func testAFetchedRecorderIsDatedByThisMac() async throws {
        let fixture = try await localFixture("recorder-date", files: ["main.tex": "main", "main.fls": "PWD /x\n", "main.log": "log"])
        defer { try? FileManager.default.removeItem(at: fixture.directory) }
        let behind = Date(timeIntervalSinceNow: -7200)
        for name in ["main.fls", "main.log"] {
            try FileManager.default.setAttributes([.modificationDate: behind], ofItemAtPath: fixture.remote.appendingPathComponent(name).path)
        }
        _ = try await fixture.sync.fetch(["main.fls", "main.log"])
        func age(_ name: String) throws -> TimeInterval {
            let attributes = try FileManager.default.attributesOfItem(atPath: fixture.mirror.root.appendingPathComponent(name).path)
            return -(try XCTUnwrap(attributes[.modificationDate] as? Date)).timeIntervalSinceNow
        }
        XCTAssertLessThan(try age("main.fls"), 60)
        XCTAssertGreaterThan(try age("main.log"), 7000)
        let pulled = try await fixture.sync.pull()
        XCTAssertEqual(pulled.conflicts, [])
        let pushed = try await fixture.sync.push()
        XCTAssertEqual(pushed.uploaded, [])
    }

    // MARK: - Round-5 macOS review: workspace writes over SSH

    private func localFixture(_ tag: String, files: [String: String]) async throws
        -> (directory: URL, remote: URL, mirror: RemoteMirror, sync: RemoteSync) {
        let manager = FileManager.default
        let directory = manager.temporaryDirectory.appendingPathComponent("pitex-\(tag)-\(UUID().uuidString)")
        let remote = directory.appendingPathComponent("remote")
        for (path, text) in files {
            let url = remote.appendingPathComponent(path)
            try manager.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
            try text.write(to: url, atomically: true, encoding: .utf8)
        }
        let client = try localShellClient(in: directory)
        let mirror = try RemoteMirror.prepare(
            for: RemoteProject(connection: client.connection, remoteRoot: remote.path),
            store: directory.appendingPathComponent("store"))
        let sync = RemoteSync(mirror: mirror, client: client)
        try await sync.pull()
        return (directory, remote, mirror, sync)
    }

    private func text(_ url: URL) throws -> String { try String(contentsOf: url, encoding: .utf8) }

    /// MAC-03: a reference update rewrote the mirror's chapter from the synced
    /// A while the device moved on to B. Neither upload path may replace B:
    /// `push` records a conflict, `uploadAddedFiles` refuses.
    func testReferenceUpdateUploadsNeverReplaceANewerDeviceEdit() async throws {
        let (directory, remote, mirror, sync) = try await localFixture("stale-ref", files: ["chap.tex": "A"])
        defer { try? FileManager.default.removeItem(at: directory) }
        try "newer-on-device".write(to: remote.appendingPathComponent("chap.tex"), atomically: true, encoding: .utf8)
        try "A-rewritten".write(to: mirror.root.appendingPathComponent("chap.tex"), atomically: true, encoding: .utf8)

        do {
            try await sync.uploadAddedFiles(["chap.tex"], overwritePaths: ["chap.tex"])
            XCTFail("a replace must be checked against the synced baseline, not a fresh probe")
        } catch {}
        XCTAssertEqual(try text(remote.appendingPathComponent("chap.tex")), "newer-on-device")

        let report = try await sync.push(only: ["chap.tex"])
        XCTAssertEqual(report.uploaded, [])
        XCTAssertEqual(report.conflicts, ["chap.tex"])
        XCTAssertEqual(try text(remote.appendingPathComponent("chap.tex")), "newer-on-device")
        XCTAssertEqual(try text(mirror.root.appendingPathComponent("chap.tex")), "A-rewritten")
    }

    /// The device copy still the synced one is replaced as before; a device
    /// file the mirror never synced is not.
    func testUploadAddedFilesReplacesTheSyncedDeviceCopyOnly() async throws {
        let (directory, remote, mirror, sync) = try await localFixture("replace-synced", files: ["fig.tex": "old"])
        defer { try? FileManager.default.removeItem(at: directory) }
        try "new".write(to: mirror.root.appendingPathComponent("fig.tex"), atomically: true, encoding: .utf8)
        try await sync.uploadAddedFiles(["fig.tex"], overwritePaths: ["fig.tex"])
        XCTAssertEqual(try text(remote.appendingPathComponent("fig.tex")), "new")

        try "device-only".write(to: remote.appendingPathComponent("late.tex"), atomically: true, encoding: .utf8)
        try "mine".write(to: mirror.root.appendingPathComponent("late.tex"), atomically: true, encoding: .utf8)
        do {
            try await sync.uploadAddedFiles(["late.tex"], overwritePaths: ["late.tex"])
            XCTFail("a device file never synced must not be replaced")
        } catch {}
        XCTAssertEqual(try text(remote.appendingPathComponent("late.tex")), "device-only")
    }

    /// Replace over SSH removes the mirror's destination: one with changes
    /// not on the device (an agent's edit not yet saved) is refused first.
    func testMoveWithReplaceKeepsUnsyncedLocalChangesAtTheDestination() async throws {
        let (directory, remote, mirror, sync) = try await localFixture(
            "move-replace", files: ["a/note.tex": "A", "b/note.tex": "B"])
        defer { try? FileManager.default.removeItem(at: directory) }
        let local = mirror.root.appendingPathComponent("b/note.tex")
        try "B-local-edit".write(to: local, atomically: true, encoding: .utf8)
        do {
            try await sync.moveRemoteItem(from: "a/note.tex", to: "b/note.tex", overwrite: true)
            XCTFail("the local change at the destination would be lost")
        } catch {}
        XCTAssertEqual(try text(local), "B-local-edit")
        XCTAssertEqual(try text(remote.appendingPathComponent("b/note.tex")), "B")
        XCTAssertEqual(try text(remote.appendingPathComponent("a/note.tex")), "A")

        try "B".write(to: local, atomically: true, encoding: .utf8)
        try await sync.moveRemoteItem(from: "a/note.tex", to: "b/note.tex", overwrite: true)
        XCTAssertEqual(try text(local), "A")
        XCTAssertEqual(try text(remote.appendingPathComponent("b/note.tex")), "A")
    }

    /// MAC-21: Clean failed both here and on the device. The surviving PDF
    /// keeps its baseline, so a later device rebuild is an ordinary download.
    func testFailedCleanKeepsTheBaselineOfAnOutputStillHere() async throws {
        let (directory, remote, mirror, sync) = try await localFixture("clean-kept", files: ["out/main.pdf": "P1"])
        defer {
            chmod(remote.appendingPathComponent("out").path, 0o755)
            try? FileManager.default.removeItem(at: directory)
        }
        XCTAssertEqual(chmod(remote.appendingPathComponent("out").path, 0o555), 0)
        if FileManager.default.isWritableFile(atPath: remote.appendingPathComponent("out").path) {
            throw XCTSkip("running as a user that ignores folder permissions")
        }
        let kept = try await sync.removeBuildOutputs(["out/main.pdf"])
        XCTAssertEqual(kept, ["out/main.pdf"])
        XCTAssertEqual(chmod(remote.appendingPathComponent("out").path, 0o755), 0)
        try "P2".write(to: remote.appendingPathComponent("out/main.pdf"), atomically: true, encoding: .utf8)
        let report = try await sync.pull()
        XCTAssertEqual(report.conflicts, [])
        XCTAssertEqual(report.downloaded, ["out/main.pdf"])
        XCTAssertEqual(try text(mirror.root.appendingPathComponent("out/main.pdf")), "P2")
    }

    /// Removed here, kept on the device: the record goes, and the device's
    /// copy is downloaded again. Removed on the device, kept here: the next
    /// pull finishes the removal instead of uploading the old output later.
    func testCleanBookkeepingFollowsWhatIsStillHere() async throws {
        let (directory, remote, mirror, sync) = try await localFixture(
            "clean-split", files: ["out/main.pdf": "P1", "main.log": "L1"])
        defer {
            chmod(remote.appendingPathComponent("out").path, 0o755)
            try? FileManager.default.removeItem(at: directory)
        }
        XCTAssertEqual(chmod(remote.appendingPathComponent("out").path, 0o555), 0)
        if FileManager.default.isWritableFile(atPath: remote.appendingPathComponent("out").path) {
            throw XCTSkip("running as a user that ignores folder permissions")
        }
        try FileManager.default.removeItem(at: mirror.root.appendingPathComponent("out/main.pdf"))
        let kept = try await sync.removeBuildOutputs(["out/main.pdf", "main.log"])
        XCTAssertEqual(kept, ["out/main.pdf"])
        XCTAssertEqual(chmod(remote.appendingPathComponent("out").path, 0o755), 0)
        let report = try await sync.pull()
        XCTAssertEqual(report.conflicts, [])
        XCTAssertEqual(report.downloaded, ["out/main.pdf"])
        XCTAssertEqual(report.deleted, ["main.log"])
        XCTAssertFalse(FileManager.default.fileExists(atPath: mirror.root.appendingPathComponent("main.log").path))
    }

    /// Rewrites `url` with `text` of the same size and puts its exact
    /// modification time back, as `cp -p`, `rsync -t` or a restore can.
    private func rewriteKeepingSizeAndDate(_ url: URL, _ text: String) throws {
        var info = stat()
        XCTAssertEqual(lstat(url.path, &info), 0)
        try text.write(to: url, atomically: false, encoding: .utf8)
        #if canImport(Darwin)
        var times = [info.st_atimespec, info.st_mtimespec]
        #else
        var times = [info.st_atim, info.st_mtim]
        #endif
        XCTAssertEqual(utimensat(AT_FDCWD, url.path, &times, 0), 0)
    }

    /// R5M-10: a mirror edit that keeps the size and the modification time
    /// is still uploaded by the next push: the local hash cache is keyed on
    /// inode and change time too.
    func testPushUploadsAnEditThatKeptSizeAndModificationDate() async throws {
        let (directory, remote, mirror, sync) = try await localFixture("push-stamp", files: ["main.tex": "base"])
        defer { try? FileManager.default.removeItem(at: directory) }
        let idle = try await sync.push()
        XCTAssertEqual(idle.uploaded, [], "this push caches the mirror's hash")
        try rewriteKeepingSizeAndDate(mirror.root.appendingPathComponent("main.tex"), "mine")
        let report = try await sync.push()
        XCTAssertEqual(report.uploaded, ["main.tex"])
        XCTAssertEqual(try text(remote.appendingPathComponent("main.tex")), "mine")
    }

    /// Both sides edited; the device then moves on again before the user
    /// settles the conflict. Returns the fixture with the conflict reported
    /// by `pull` (or `push`) and the device holding "device 2".
    private func staleConflictFixture(_ tag: String, foundBy push: Bool, deviceDeletes: Bool = false) async throws
        -> (directory: URL, remote: URL, mirror: RemoteMirror, sync: RemoteSync) {
        let fixture = try await localFixture(tag, files: ["main.tex": "base"])
        let device = fixture.remote.appendingPathComponent("main.tex")
        try "mine".write(to: fixture.mirror.root.appendingPathComponent("main.tex"), atomically: true, encoding: .utf8)
        if deviceDeletes {
            try FileManager.default.removeItem(at: device)
        } else {
            try "device 1".write(to: device, atomically: true, encoding: .utf8)
        }
        let conflicts = push ? try await fixture.sync.push().conflicts : try await fixture.sync.pull().conflicts
        XCTAssertEqual(conflicts, ["main.tex"])
        try "device 2".write(to: device, atomically: true, encoding: .utf8)
        return fixture
    }

    /// Keep mine replaces only what the device held when the conflict was
    /// reported: a device edit made since survives and the conflict stays,
    /// whether a pull or a push found it, or the device had deleted it.
    func testKeepLocalNeverReplacesADeviceEditMadeAfterTheConflictWasReported() async throws {
        for (tag, push, deletes) in [("pull", false, false), ("push", true, false), ("deleted", false, true)] {
            let (directory, remote, mirror, sync) = try await staleConflictFixture("keep-\(tag)", foundBy: push, deviceDeletes: deletes)
            defer { try? FileManager.default.removeItem(at: directory) }
            do {
                try await sync.resolve("main.tex", keepLocal: true)
                XCTFail("\(tag): keep mine replaced a device edit the user never saw")
            } catch {}
            XCTAssertEqual(try text(remote.appendingPathComponent("main.tex")), "device 2", tag)
            XCTAssertEqual(try text(mirror.root.appendingPathComponent("main.tex")), "mine", tag)
            let again = try await sync.push()
            XCTAssertEqual(again.conflicts, ["main.tex"], tag)
        }
    }

    /// Accepting the local draft takes the device copy the conflict
    /// reported as the baseline, so the next Save does not replace a device
    /// edit made since; it conflicts again.
    func testAcceptLocalTakesTheReportedDeviceCopyAsTheBaseline() async throws {
        for (tag, push) in [("pull", false), ("push", true)] {
            let (directory, remote, _, sync) = try await staleConflictFixture("accept-\(tag)", foundBy: push)
            defer { try? FileManager.default.removeItem(at: directory) }
            let remaining = try await sync.acceptLocalConflict("main.tex")
            XCTAssertEqual(remaining, [], tag)
            let saved = try await sync.push()
            XCTAssertEqual(saved.uploaded, [], tag)
            XCTAssertEqual(saved.conflicts, ["main.tex"], tag)
            XCTAssertEqual(try text(remote.appendingPathComponent("main.tex")), "device 2", tag)
        }
    }

    /// Without a newer device edit, settling still works as before.
    func testKeepLocalUploadsOverTheReportedDeviceCopy() async throws {
        let (directory, remote, _, sync) = try await localFixture("keep-current", files: ["main.tex": "base"])
        defer { try? FileManager.default.removeItem(at: directory) }
        try "device".write(to: remote.appendingPathComponent("main.tex"), atomically: true, encoding: .utf8)
        let mirror = sync.mirror
        try "mine".write(to: mirror.root.appendingPathComponent("main.tex"), atomically: true, encoding: .utf8)
        let clash = try await sync.pull()
        XCTAssertEqual(clash.conflicts, ["main.tex"])
        let remaining = try await sync.resolve("main.tex", keepLocal: true)
        XCTAssertEqual(remaining, [])
        XCTAssertEqual(try text(remote.appendingPathComponent("main.tex")), "mine")
    }

    /// R11M-34: a pull brings back a synced file whose local copy is gone,
    /// folder and all, but never replaces a link that took its place.
    func testPullRestoresASyncedFileWhoseLocalCopyIsGone() async throws {
        XCTAssertEqual(SyncPlanner.pull(remote: ["a": "1"], manifest: ["a": "1"], local: [:]).download, ["a"])
        let (directory, _, mirror, sync) = try await localFixture(
            "restore", files: ["main.tex": "main", "chapters/one.tex": "one", "linked.tex": "linked"])
        defer { try? FileManager.default.removeItem(at: directory) }
        let manager = FileManager.default
        try manager.removeItem(at: mirror.root.appendingPathComponent("chapters"))
        let link = mirror.root.appendingPathComponent("linked.tex")
        try manager.removeItem(at: link)
        try manager.createSymbolicLink(atPath: link.path, withDestinationPath: "main.tex")
        let report = try await sync.pull()
        XCTAssertEqual(report.downloaded, ["chapters/one.tex"])
        XCTAssertEqual(try text(mirror.root.appendingPathComponent("chapters/one.tex")), "one")
        XCTAssertEqual(try manager.destinationOfSymbolicLink(atPath: link.path), "main.tex")
    }

    /// R11M-32: an empty folder on the device appears in the mirror (so the
    /// workspace shows it), except in trees sync leaves out.
    func testPullCreatesEmptyDeviceFolders() async throws {
        let (directory, remote, mirror, sync) = try await localFixture("empty-dirs", files: ["main.tex": "main"])
        defer { try? FileManager.default.removeItem(at: directory) }
        let manager = FileManager.default
        for folder in ["figures/plots", "notes", ".git/objects", "node_modules/pkg"] {
            try manager.createDirectory(at: remote.appendingPathComponent(folder), withIntermediateDirectories: true)
        }
        let report = try await sync.pull()
        XCTAssertEqual(report.createdDirectories, ["figures", "figures/plots", "notes"])
        XCTAssertTrue(report.changedLocally)
        var isDirectory: ObjCBool = false
        XCTAssertTrue(manager.fileExists(atPath: mirror.root.appendingPathComponent("figures/plots").path, isDirectory: &isDirectory))
        XCTAssertTrue(isDirectory.boolValue)
        XCTAssertFalse(manager.fileExists(atPath: mirror.root.appendingPathComponent(".git").path))
        XCTAssertFalse(manager.fileExists(atPath: mirror.root.appendingPathComponent("node_modules").path))
        let again = try await sync.pull()
        XCTAssertEqual(again.createdDirectories, [])
        XCTAssertFalse(again.changedLocally)
    }

    /// R11M-34: Keep Mine on a file deleted here keeps it deleted; the
    /// device keeps its copy, and a pull does not bring it back.
    func testKeepMineOnAFileDeletedHereKeepsItDeleted() async throws {
        let (directory, remote, mirror, sync) = try await localFixture("keep-deleted", files: ["main.tex": "base"])
        defer { try? FileManager.default.removeItem(at: directory) }
        let local = mirror.root.appendingPathComponent("main.tex")
        try "device".write(to: remote.appendingPathComponent("main.tex"), atomically: true, encoding: .utf8)
        try "mine".write(to: local, atomically: true, encoding: .utf8)
        let clash = try await sync.pull()
        XCTAssertEqual(clash.conflicts, ["main.tex"])
        try FileManager.default.removeItem(at: local)
        let remaining = try await sync.acceptLocalConflict("main.tex")
        XCTAssertEqual(remaining, [])
        let report = try await sync.pull()
        XCTAssertEqual(report.downloaded, [])
        XCTAssertFalse(FileManager.default.fileExists(atPath: local.path))
        XCTAssertEqual(try text(remote.appendingPathComponent("main.tex")), "device")
    }

    /// R5M-02: `fetch` reports which file it renamed in at each output, so
    /// a failed build can tell its own PDF from one another program saved.
    func testFetchReportsTheFileItPlaced() async throws {
        let (directory, remote, mirror, sync) = try await localFixture("fetch-identity", files: ["main.tex": "doc"])
        defer { try? FileManager.default.removeItem(at: directory) }
        try "%PDF-device".write(to: remote.appendingPathComponent("main.pdf"), atomically: true, encoding: .utf8)
        let local = mirror.root.appendingPathComponent("main.pdf")
        try "%PDF-old".write(to: local, atomically: true, encoding: .utf8)
        let before = try XCTUnwrap(try FileStamp.of(local)).identity
        let fetched = try await sync.fetch(["main.pdf", "absent.aux"])
        XCTAssertEqual(Array(fetched.keys), ["main.pdf"])
        XCTAssertEqual(fetched["main.pdf"], try FileStamp.of(local)?.identity)
        XCTAssertNotEqual(fetched["main.pdf"], before)
        XCTAssertEqual(try text(local), "%PDF-device")
    }

    // MARK: - Live, against a real sshd (skipped unless configured)

    /// Configure with PITEX_TEST_SSH_DESTINATION (+ _PORT, _KEY,
    /// _KNOWN_HOSTS). The "remote" is expected to share this filesystem
    /// (localhost), so the test edits remote files directly.
    private func liveClient() throws -> SSHClient {
        let environment = ProcessInfo.processInfo.environment
        guard let destination = environment["PITEX_TEST_SSH_DESTINATION"] else {
            throw XCTSkip("PITEX_TEST_SSH_DESTINATION not set")
        }
        var extra: [String] = []
        if let key = environment["PITEX_TEST_SSH_KEY"] { extra += ["-i", key, "-o", "IdentitiesOnly=yes"] }
        if let known = environment["PITEX_TEST_SSH_KNOWN_HOSTS"] { extra += ["-o", "UserKnownHostsFile=\(known)"] }
        let port = environment["PITEX_TEST_SSH_PORT"].flatMap(Int.init)
        return SSHClient(connection: SSHConnection(name: "test", destination: destination, port: port),
                         extraArguments: extra)
    }

    func testLiveSyncRoundTrip() async throws {
        let client = try liveClient()
        let fileManager = FileManager.default
        let remote = fileManager.temporaryDirectory.appendingPathComponent("pitex-remote-\(UUID().uuidString)")
        let store = fileManager.temporaryDirectory.appendingPathComponent("pitex-store-\(UUID().uuidString)")
        defer { try? fileManager.removeItem(at: remote); try? fileManager.removeItem(at: store) }
        try fileManager.createDirectory(at: remote.appendingPathComponent("chapters/sub dir"), withIntermediateDirectories: true)
        try fileManager.createDirectory(at: remote.appendingPathComponent(".git"), withIntermediateDirectories: true)
        try "\\documentclass{article}\n\\input{chapters/one}\n".write(to: remote.appendingPathComponent("main.tex"), atomically: true, encoding: .utf8)
        try "한글 $x$\n".write(to: remote.appendingPathComponent("chapters/one.tex"), atomically: true, encoding: .utf8)
        try "it's \"quoted\"\n".write(to: remote.appendingPathComponent("chapters/sub dir/it's.md"), atomically: true, encoding: .utf8)
        try "secret".write(to: remote.appendingPathComponent(".git/config"), atomically: true, encoding: .utf8)

        let listing = try await client.listDirectory(remote.path)
        XCTAssertEqual(listing.folders, ["chapters"])
        XCTAssertEqual(listing.files, ["main.tex"])
        let chapters = try await client.listDirectory(remote.appendingPathComponent("chapters").path)
        XCTAssertEqual(chapters.folders, ["sub dir"])

        let mirror = try RemoteMirror.prepare(for: RemoteProject(connection: client.connection, remoteRoot: remote.path), store: store)
        let sync = RemoteSync(mirror: mirror, client: client)
        var report = try await sync.pull()
        XCTAssertEqual(Set(report.downloaded), ["main.tex", "chapters/one.tex", "chapters/sub dir/it's.md"])
        XCTAssertFalse(fileManager.fileExists(atPath: mirror.root.appendingPathComponent(".git/config").path))
        XCTAssertEqual(try String(contentsOf: mirror.root.appendingPathComponent("chapters/one.tex"), encoding: .utf8), "한글 $x$\n")

        // Local edit + new local file → uploaded.
        try "한글 $y$\n".write(to: mirror.root.appendingPathComponent("chapters/one.tex"), atomically: true, encoding: .utf8)
        try "new\n".write(to: mirror.root.appendingPathComponent("chapters/two.tex"), atomically: true, encoding: .utf8)
        report = try await sync.push()
        XCTAssertEqual(report.uploaded, ["chapters/one.tex", "chapters/two.tex"])
        XCTAssertEqual(try String(contentsOf: remote.appendingPathComponent("chapters/one.tex"), encoding: .utf8), "한글 $y$\n")
        let idle = try await sync.push()
        XCTAssertEqual(idle.uploaded, [], "nothing left to push")
        XCTAssertFalse(try fileManager.contentsOfDirectory(atPath: remote.path).contains { $0.hasPrefix(".pitex-upload") },
                       "the device-side staging directory is cleaned up")

        // Remote edit → pulled; remote delete → deleted locally.
        try "remote edit\n".write(to: remote.appendingPathComponent("main.tex"), atomically: true, encoding: .utf8)
        try fileManager.removeItem(at: remote.appendingPathComponent("chapters/two.tex"))
        report = try await sync.pull()
        XCTAssertEqual(report.downloaded, ["main.tex"])
        XCTAssertEqual(report.deleted, ["chapters/two.tex"])
        XCTAssertFalse(fileManager.fileExists(atPath: mirror.root.appendingPathComponent("chapters/two.tex").path))

        // Edited on both sides → conflict both ways, nothing overwritten.
        try "remote side\n".write(to: remote.appendingPathComponent("main.tex"), atomically: true, encoding: .utf8)
        try "local side\n".write(to: mirror.root.appendingPathComponent("main.tex"), atomically: true, encoding: .utf8)
        let pulled = try await sync.pull()
        let pushed = try await sync.push()
        XCTAssertEqual(pulled.conflicts, ["main.tex"])
        XCTAssertEqual(pushed.conflicts, ["main.tex"])
        XCTAssertEqual(try String(contentsOf: mirror.root.appendingPathComponent("main.tex"), encoding: .utf8), "local side\n")
        XCTAssertEqual(try String(contentsOf: remote.appendingPathComponent("main.tex"), encoding: .utf8), "remote side\n")

        // Resolving: keep mine uploads it; take remote replaces the local copy.
        try await sync.resolve("main.tex", keepLocal: true)
        XCTAssertEqual(try String(contentsOf: remote.appendingPathComponent("main.tex"), encoding: .utf8), "local side\n")
        try "remote again\n".write(to: remote.appendingPathComponent("main.tex"), atomically: true, encoding: .utf8)
        try "local again\n".write(to: mirror.root.appendingPathComponent("main.tex"), atomically: true, encoding: .utf8)
        let clash = try await sync.pull()
        XCTAssertEqual(clash.conflicts, ["main.tex"])
        try await sync.resolve("main.tex", keepLocal: false)
        XCTAssertEqual(try String(contentsOf: mirror.root.appendingPathComponent("main.tex"), encoding: .utf8), "remote again\n")

        // A fresh RemoteSync reloads the manifest from disk.
        let reopened = RemoteSync(mirror: mirror, client: client)
        let again = try await reopened.pull()
        XCTAssertEqual(again.downloaded, [])

        // Both sides arriving at the same text settles the conflict.
        try "remote 3\n".write(to: remote.appendingPathComponent("main.tex"), atomically: true, encoding: .utf8)
        try "local 3\n".write(to: mirror.root.appendingPathComponent("main.tex"), atomically: true, encoding: .utf8)
        let third = try await sync.pull()
        XCTAssertEqual(third.conflicts, ["main.tex"])
        try "remote 3\n".write(to: mirror.root.appendingPathComponent("main.tex"), atomically: true, encoding: .utf8)
        let settled = try await sync.pull()
        XCTAssertEqual(settled.conflicts, [])

        // A remote folder swapped for a symlink leading through an
        // unsearchable directory is not proof that its files are gone.
        let vault = fileManager.temporaryDirectory.appendingPathComponent("pitex-vault-\(UUID().uuidString)")
        defer { try? fileManager.setAttributes([.posixPermissions: 0o755], ofItemAtPath: vault.path); try? fileManager.removeItem(at: vault) }
        try fileManager.createDirectory(at: vault, withIntermediateDirectories: true)
        try fileManager.moveItem(at: remote.appendingPathComponent("chapters/sub dir"), to: vault.appendingPathComponent("inner"))
        try fileManager.createSymbolicLink(at: remote.appendingPathComponent("chapters/sub dir"), withDestinationURL: vault.appendingPathComponent("inner"))
        try fileManager.setAttributes([.posixPermissions: 0o000], ofItemAtPath: vault.path)
        let throughLink = try await sync.pull()
        try fileManager.setAttributes([.posixPermissions: 0o755], ofItemAtPath: vault.path)
        XCTAssertEqual(throughLink.deleted, [])
        XCTAssertTrue(fileManager.fileExists(atPath: mirror.root.appendingPathComponent("chapters/sub dir/it's.md").path))
        try fileManager.removeItem(at: remote.appendingPathComponent("chapters/sub dir"))
        try fileManager.moveItem(at: vault.appendingPathComponent("inner"), to: remote.appendingPathComponent("chapters/sub dir"))

        // An upload never writes through a symlinked remote folder.
        let elsewhere = fileManager.temporaryDirectory.appendingPathComponent("pitex-elsewhere-\(UUID().uuidString)")
        defer { try? fileManager.removeItem(at: elsewhere) }
        try fileManager.createDirectory(at: elsewhere, withIntermediateDirectories: true)
        try fileManager.createSymbolicLink(at: remote.appendingPathComponent("out"), withDestinationURL: elsewhere)
        try fileManager.createDirectory(at: mirror.root.appendingPathComponent("out"), withIntermediateDirectories: true)
        try "escape\n".write(to: mirror.root.appendingPathComponent("out/new.tex"), atomically: true, encoding: .utf8)
        do {
            try await sync.push()
            XCTFail("placing through a remote symlink must fail")
        } catch {}
        XCTAssertFalse(fileManager.fileExists(atPath: elsewhere.appendingPathComponent("new.tex").path))
        try fileManager.removeItem(at: mirror.root.appendingPathComponent("out"))
        try fileManager.removeItem(at: remote.appendingPathComponent("out"))

        // A file the listing cannot see (unsearchable directory) is not
        // taken for deleted, and "take remote" refuses to guess.
        let locked = remote.appendingPathComponent("chapters/sub dir")
        try fileManager.setAttributes([.posixPermissions: 0o000], ofItemAtPath: locked.path)
        let hidden = try await sync.pull()
        try fileManager.setAttributes([.posixPermissions: 0o755], ofItemAtPath: locked.path)
        XCTAssertEqual(hidden.deleted, [])
        XCTAssertTrue(fileManager.fileExists(atPath: mirror.root.appendingPathComponent("chapters/sub dir/it's.md").path))

        // A symlinked directory in the mirror never redirects a download.
        let outside = fileManager.temporaryDirectory.appendingPathComponent("pitex-outside-\(UUID().uuidString)")
        defer { try? fileManager.removeItem(at: outside) }
        try fileManager.createDirectory(at: outside, withIntermediateDirectories: true)
        try fileManager.createSymbolicLink(at: mirror.root.appendingPathComponent("figs"), withDestinationURL: outside)
        try fileManager.createDirectory(at: remote.appendingPathComponent("figs"), withIntermediateDirectories: true)
        try "plot".write(to: remote.appendingPathComponent("figs/plot.tex"), atomically: true, encoding: .utf8)
        do {
            try await sync.pull()
            XCTFail("placing through a symlinked directory must fail")
        } catch {}
        XCTAssertFalse(fileManager.fileExists(atPath: outside.appendingPathComponent("plot.tex").path))

        // Pushes wait at the app's write gate only around local commits.
        try fileManager.removeItem(at: mirror.root.appendingPathComponent("figs"))
        let gate = RecordingGate()
        let gated = RemoteSync(mirror: mirror, client: client, gate: gate)
        let gatedPull = try await gated.pull()
        XCTAssertEqual(gatedPull.downloaded, ["figs/plot.tex"])
        let events = await gate.events
        XCTAssertEqual(events, ["begin", "end"])
    }

    func testLiveConflictAcceptanceWaitsForExplicitSaveAndVerifiesRemoteBytes() async throws {
        let client = try liveClient()
        let manager = FileManager.default
        let remote = manager.temporaryDirectory.appendingPathComponent("pitex-remote-save-\(UUID().uuidString)")
        let store = manager.temporaryDirectory.appendingPathComponent("pitex-store-save-\(UUID().uuidString)")
        defer { try? manager.removeItem(at: remote); try? manager.removeItem(at: store) }
        try manager.createDirectory(at: remote, withIntermediateDirectories: true)
        let file = remote.appendingPathComponent("main.tex")
        try "initial\n".write(to: file, atomically: true, encoding: .utf8)
        let mirror = try RemoteMirror.prepare(for: RemoteProject(connection: client.connection, remoteRoot: remote.path), store: store)
        let sync = RemoteSync(mirror: mirror, client: client)
        try await sync.pull()
        let draft = "local draft 한글\n"
        try draft.write(to: mirror.root.appendingPathComponent("main.tex"), atomically: true, encoding: .utf8)
        try "remote edit\n".write(to: file, atomically: true, encoding: .utf8)
        let clash = try await sync.push()
        XCTAssertEqual(clash.conflicts, ["main.tex"])

        let remaining = try await sync.acceptLocalConflict("main.tex")
        XCTAssertEqual(remaining, [])
        XCTAssertEqual(try String(contentsOf: file, encoding: .utf8), "remote edit\n", "accepting the local draft must not upload it")
        XCTAssertEqual(try String(contentsOf: mirror.root.appendingPathComponent("main.tex"), encoding: .utf8), draft)
        let expected = ["main.tex": SHA256.hex(Data(draft.utf8))]
        for path in ["../escape.tex", ".git/config", ".pitex-live/main.tex"] {
            do {
                try await sync.acceptLocalConflict(path)
                XCTFail("an excluded or escaping source must not be accepted")
            } catch { }
            do {
                try await sync.verifyUploaded([path: expected["main.tex"]!])
                XCTFail("an excluded or escaping source must not be verified")
            } catch { }
        }
        do {
            try await sync.verifyUploaded(expected)
            XCTFail("an unpublished draft must fail verification")
        } catch { }

        // The accepted baseline survives reopening. A later remote change
        // still conflicts instead of being overwritten by the next Save.
        let reopened = RemoteSync(mirror: mirror, client: client)
        try "remote changed again\n".write(to: file, atomically: true, encoding: .utf8)
        let again = try await reopened.push()
        XCTAssertEqual(again.conflicts, ["main.tex"])
        try await reopened.acceptLocalConflict("main.tex")
        XCTAssertEqual(try String(contentsOf: file, encoding: .utf8), "remote changed again\n")
        let saved = try await reopened.push()
        XCTAssertEqual(saved.uploaded, ["main.tex"])
        try await reopened.verifyUploaded(expected)
        XCTAssertEqual(try String(contentsOf: file, encoding: .utf8), draft)

        try manager.removeItem(at: file)
        do {
            try await reopened.verifyUploaded(expected)
            XCTFail("a missing remote source must fail verification")
        } catch { }
        try await reopened.acceptLocalConflict("main.tex")
        XCTAssertFalse(manager.fileExists(atPath: file.path), "acceptance must not recreate the remote file")
        try await reopened.push()
        try await reopened.verifyUploaded(expected)
    }

    func testLiveRemoteBuildStreamsOutputAndFetchesArtifacts() async throws {
        let client = try liveClient()
        let fileManager = FileManager.default
        let remote = fileManager.temporaryDirectory.appendingPathComponent("pitex-remote-\(UUID().uuidString)")
        let store = fileManager.temporaryDirectory.appendingPathComponent("pitex-store-\(UUID().uuidString)")
        defer { try? fileManager.removeItem(at: remote); try? fileManager.removeItem(at: store) }
        try fileManager.createDirectory(at: remote.appendingPathComponent("src"), withIntermediateDirectories: true)
        try "doc".write(to: remote.appendingPathComponent("src/main.tex"), atomically: true, encoding: .utf8)
        let mirror = try RemoteMirror.prepare(for: RemoteProject(connection: client.connection, remoteRoot: remote.path), store: store)
        let sync = RemoteSync(mirror: mirror, client: client)
        try await sync.pull()
        let executor = RemoteBuildExecutor(sync: sync)
        await executor.setOutputs(["src/main.pdf", "src/main.log", "src/absent.aux"])
        // A stand-in "engine": prints, writes the outputs, exits 3.
        let script = #"printf 'pass %s\n' "$PWD"; echo warn >&2; printf '%%PDF-1.4' > main.pdf; echo log > main.log; exit 3"#
        let plan = try DirectCommandPlan(executable: "/bin/sh", arguments: ["-c", script], workingDirectory: .sourceDirectory)
        let request = BuildProcessRequest(
            buildID: try BuildID(rawValue: "b1"), stageIndex: 0, command: .direct(plan),
            projectRoot: mirror.root, sourceDirectory: mirror.root.appendingPathComponent("src"))
        let collected = Collected()
        let result = try await executor.execute(request) { output in await collected.append(output) }
        XCTAssertEqual(result.exitCode, 3)
        let text = await collected.text
        XCTAssertTrue(text.contains("pass \(remote.appendingPathComponent("src").resolvingSymlinksInPath().path)"), text)
        XCTAssertTrue(text.contains("warn"), text)
        XCTAssertEqual(try String(contentsOf: mirror.root.appendingPathComponent("src/main.pdf"), encoding: .utf8), "%PDF-1.4")
        let afterBuild = try await sync.push()
        XCTAssertEqual(afterBuild.uploaded, [], "fetched outputs are in the manifest, not pending uploads")
    }

    // MARK: - Live output setup (real sshd)

    /// A live build creates `.pitex-live/<job>` on the device with the
    /// nested tex-parent layout (paths with spaces included), the PDF
    /// downloads through explicit fetch, and ordinary sync never
    /// uploads, deletes or conflicts with the local live tree — even
    /// under a manifest entry written before the exclusion existed.
    func testLiveOutputTreeCreatedFetchedAndKeptOutOfSync() async throws {
        let client = try liveClient()
        let fileManager = FileManager.default
        let remote = fileManager.temporaryDirectory.appendingPathComponent("pitex-remote-\(UUID().uuidString)")
        let store = fileManager.temporaryDirectory.appendingPathComponent("pitex-store-\(UUID().uuidString)")
        defer { try? fileManager.removeItem(at: remote); try? fileManager.removeItem(at: store) }
        try fileManager.createDirectory(at: remote.appendingPathComponent("manuscript/chapters/inner part"), withIntermediateDirectories: true)
        try "doc".write(to: remote.appendingPathComponent("manuscript/main.tex"), atomically: true, encoding: .utf8)
        try "one".write(to: remote.appendingPathComponent("manuscript/chapters/one.tex"), atomically: true, encoding: .utf8)
        try "inner".write(to: remote.appendingPathComponent("manuscript/chapters/inner part/two.tex"), atomically: true, encoding: .utf8)
        try "asset".write(to: remote.appendingPathComponent("manuscript/logo.png"), atomically: true, encoding: .utf8)
        let mirror = try RemoteMirror.prepare(for: RemoteProject(connection: client.connection, remoteRoot: remote.path), store: store)
        let sync = RemoteSync(mirror: mirror, client: client)
        try await sync.pull()
        let executor = RemoteBuildExecutor(sync: sync)
        let pdf = ".pitex-live/manuscript/main/main.pdf"
        await executor.setOutputs([pdf], required: pdf)
        // A stand-in engine writing into the prepared output tree.
        let plan = try DirectCommandPlan(
            executable: "/bin/sh",
            arguments: ["-c", #"cd manuscript && printf '%%PDF-live' > ../.pitex-live/manuscript/main/main.pdf"#],
            workingDirectory: .projectRoot)
        let request = BuildProcessRequest(
            buildID: try BuildID(rawValue: "b1"), stageIndex: 0, command: .direct(plan),
            projectRoot: mirror.root, sourceDirectory: mirror.root.appendingPathComponent("manuscript"))
        let result = try await executor.execute(request) { _ in }
        XCTAssertEqual(result.exitCode, 0)
        XCTAssertEqual(try String(contentsOf: remote.appendingPathComponent(pdf), encoding: .utf8), "%PDF-live")
        XCTAssertEqual(try String(contentsOf: mirror.root.appendingPathComponent(pdf), encoding: .utf8), "%PDF-live",
                       "explicit fetch still downloads outputs under .pitex-live")
        for directory in ["manuscript", "manuscript/chapters", "manuscript/chapters/inner part",
                          "chapters", "chapters/inner part"] {
            XCTAssertTrue(
                fileManager.fileExists(atPath: remote.appendingPathComponent(".pitex-live/manuscript/main/\(directory)").path),
                "\(directory) is created for nested \\include aux files")
        }

        // A stale manifest entry from before `.pitex-live` was excluded
        // must not let sync delete, upload or conflict the local output.
        let manifestURL = mirror.directory.appendingPathComponent("manifest.json")
        var manifest = try JSONDecoder().decode([String: String].self, from: Data(contentsOf: manifestURL))
        manifest[pdf] = SHA256.hex(Data("stale".utf8))
        try JSONEncoder().encode(manifest).write(to: manifestURL)
        let pushed = try await sync.push()
        XCTAssertEqual(pushed.uploaded, [])
        XCTAssertFalse(fileManager.fileExists(atPath: remote.appendingPathComponent(".pitex-live-synced").path))
        XCTAssertEqual(try String(contentsOf: remote.appendingPathComponent(pdf), encoding: .utf8), "%PDF-live",
                       "the device copy is not synced either")
        let pulled = try await sync.pull()
        XCTAssertFalse(pulled.deleted.contains(pdf))
        XCTAssertFalse(pulled.conflicts.contains(pdf))
        XCTAssertTrue(fileManager.fileExists(atPath: mirror.root.appendingPathComponent(pdf).path))
        manifest = try JSONDecoder().decode([String: String].self, from: Data(contentsOf: manifestURL))
        XCTAssertNil(manifest[pdf], "the seeded entry is scrubbed out of planning")
    }

    /// `.pitex-live` swapped for a symlink into the sources aborts the
    /// stage before the compiler runs — the manual PDF behind it is
    /// never overwritten.
    func testLiveOutputRootRedirectRejected() async throws {
        let client = try liveClient()
        let fileManager = FileManager.default
        let remote = fileManager.temporaryDirectory.appendingPathComponent("pitex-remote-\(UUID().uuidString)")
        let store = fileManager.temporaryDirectory.appendingPathComponent("pitex-store-\(UUID().uuidString)")
        defer { try? fileManager.removeItem(at: remote); try? fileManager.removeItem(at: store) }
        try fileManager.createDirectory(at: remote.appendingPathComponent("manuscript"), withIntermediateDirectories: true)
        try "doc".write(to: remote.appendingPathComponent("manuscript/main.tex"), atomically: true, encoding: .utf8)
        try "%PDF-manual".write(to: remote.appendingPathComponent("manuscript/main.pdf"), atomically: true, encoding: .utf8)
        // `.pitex-live` resolves inside the project: containment alone
        // would let the "live" PDF overwrite the manual one.
        try fileManager.createSymbolicLink(at: remote.appendingPathComponent(".pitex-live"),
                                           withDestinationURL: remote.appendingPathComponent("manuscript"))
        let mirror = try RemoteMirror.prepare(for: RemoteProject(connection: client.connection, remoteRoot: remote.path), store: store)
        let sync = RemoteSync(mirror: mirror, client: client)
        try await sync.pull()
        let executor = RemoteBuildExecutor(sync: sync)
        let pdf = ".pitex-live/manuscript/main/main.pdf"
        await executor.setOutputs([pdf], required: pdf)
        let plan = try DirectCommandPlan(
            executable: "/bin/sh",
            arguments: ["-c", "printf x > .pitex-live/manuscript/main/main.pdf"],
            workingDirectory: .projectRoot)
        let request = BuildProcessRequest(
            buildID: try BuildID(rawValue: "b1"), stageIndex: 0, command: .direct(plan),
            projectRoot: mirror.root, sourceDirectory: mirror.root.appendingPathComponent("manuscript"))
        do {
            _ = try await executor.execute(request) { _ in }
            XCTFail("a redirected output root must fail before the compiler runs")
        } catch {}
        XCTAssertEqual(try String(contentsOf: remote.appendingPathComponent("manuscript/main.pdf"), encoding: .utf8),
                       "%PDF-manual", "the sentinel behind the symlink survives")
    }

    /// A symlink planted INSIDE the output tree (`…/main/chapters ->
    /// manuscript/chapters`) is refused the same way.
    func testLiveOutputChildRedirectRejected() async throws {
        let client = try liveClient()
        let fileManager = FileManager.default
        let remote = fileManager.temporaryDirectory.appendingPathComponent("pitex-remote-\(UUID().uuidString)")
        let store = fileManager.temporaryDirectory.appendingPathComponent("pitex-store-\(UUID().uuidString)")
        defer { try? fileManager.removeItem(at: remote); try? fileManager.removeItem(at: store) }
        try fileManager.createDirectory(at: remote.appendingPathComponent("manuscript/chapters"), withIntermediateDirectories: true)
        try fileManager.createDirectory(at: remote.appendingPathComponent(".pitex-live/manuscript/main"), withIntermediateDirectories: true)
        try "doc".write(to: remote.appendingPathComponent("manuscript/main.tex"), atomically: true, encoding: .utf8)
        try "one".write(to: remote.appendingPathComponent("manuscript/chapters/one.tex"), atomically: true, encoding: .utf8)
        try fileManager.createSymbolicLink(at: remote.appendingPathComponent(".pitex-live/manuscript/main/chapters"),
                                           withDestinationURL: remote.appendingPathComponent("manuscript/chapters"))
        let mirror = try RemoteMirror.prepare(for: RemoteProject(connection: client.connection, remoteRoot: remote.path), store: store)
        let sync = RemoteSync(mirror: mirror, client: client)
        try await sync.pull()
        let executor = RemoteBuildExecutor(sync: sync)
        let pdf = ".pitex-live/manuscript/main/main.pdf"
        await executor.setOutputs([pdf], required: pdf)
        let plan = try DirectCommandPlan(
            executable: "/bin/sh",
            arguments: ["-c", "printf x > .pitex-live/manuscript/main/chapters/escape.pdf"],
            workingDirectory: .projectRoot)
        let request = BuildProcessRequest(
            buildID: try BuildID(rawValue: "b1"), stageIndex: 0, command: .direct(plan),
            projectRoot: mirror.root, sourceDirectory: mirror.root.appendingPathComponent("manuscript"))
        do {
            _ = try await executor.execute(request) { _ in }
            XCTFail("a redirected output child must fail before the compiler runs")
        } catch {}
        XCTAssertFalse(fileManager.fileExists(atPath: remote.appendingPathComponent("manuscript/chapters/escape.pdf").path))
        XCTAssertEqual(try fileManager.contentsOfDirectory(atPath: remote.appendingPathComponent("manuscript/chapters").path),
                       ["one.tex"])
    }

    /// A cancel landing during output setup or while the engine is still
    /// mid-write never publishes a PDF — remotely or in the mirror.
    func testLiveCancelBeforeEngineWritesPublishesNothing() async throws {
        let client = try liveClient()
        let fileManager = FileManager.default
        let remote = fileManager.temporaryDirectory.appendingPathComponent("pitex-remote-\(UUID().uuidString)")
        let store = fileManager.temporaryDirectory.appendingPathComponent("pitex-store-\(UUID().uuidString)")
        defer { try? fileManager.removeItem(at: remote); try? fileManager.removeItem(at: store) }
        try fileManager.createDirectory(at: remote.appendingPathComponent("manuscript"), withIntermediateDirectories: true)
        try "doc".write(to: remote.appendingPathComponent("manuscript/main.tex"), atomically: true, encoding: .utf8)
        let mirror = try RemoteMirror.prepare(for: RemoteProject(connection: client.connection, remoteRoot: remote.path), store: store)
        let sync = RemoteSync(mirror: mirror, client: client)
        try await sync.pull()
        let executor = RemoteBuildExecutor(sync: sync)
        let pdf = ".pitex-live/manuscript/main/main.pdf"
        await executor.setOutputs([pdf], required: pdf)
        // The engine sleeps before writing: any cancel up to that point
        // (setup, spawn, or the write's countdown) leaves no artifact.
        let plan = try DirectCommandPlan(
            executable: "/bin/sh",
            arguments: ["-c", "sleep 5; printf '%%PDF-late' > .pitex-live/manuscript/main/main.pdf"],
            workingDirectory: .projectRoot)
        let request = BuildProcessRequest(
            buildID: try BuildID(rawValue: "b1"), stageIndex: 0, command: .direct(plan),
            projectRoot: mirror.root, sourceDirectory: mirror.root.appendingPathComponent("manuscript"))
        final class Done: @unchecked Sendable { var value = false }
        let done = Done()
        let runner = Task<Int32, Never> {
            let result = try? await executor.execute(request) { _ in }
            done.value = true
            return result?.exitCode ?? -1
        }
        while !done.value {
            await executor.cancel(buildID: request.buildID)
            await Task.yield()
        }
        let status = await runner.value
        XCTAssertEqual(status, 130)
        XCTAssertFalse(fileManager.fileExists(atPath: remote.appendingPathComponent(pdf).path),
                       "the remote compile never wrote its PDF")
        XCTAssertFalse(fileManager.fileExists(atPath: mirror.root.appendingPathComponent(pdf).path),
                       "nothing is fetched or published locally either")
    }

    /// The "Building on …" line is emitted inside the registered task, so
    /// a cancel issued by the output callback itself is already visible:
    /// no remote setup, no engine, no artifact.
    func testLiveCancelFromFirstOutputCallbackSkipsRemoteWork() async throws {
        let client = try liveClient()
        let fileManager = FileManager.default
        let remote = fileManager.temporaryDirectory.appendingPathComponent("pitex-remote-\(UUID().uuidString)")
        let store = fileManager.temporaryDirectory.appendingPathComponent("pitex-store-\(UUID().uuidString)")
        defer { try? fileManager.removeItem(at: remote); try? fileManager.removeItem(at: store) }
        try fileManager.createDirectory(at: remote.appendingPathComponent("manuscript"), withIntermediateDirectories: true)
        try "doc".write(to: remote.appendingPathComponent("manuscript/main.tex"), atomically: true, encoding: .utf8)
        let mirror = try RemoteMirror.prepare(for: RemoteProject(connection: client.connection, remoteRoot: remote.path), store: store)
        let sync = RemoteSync(mirror: mirror, client: client)
        try await sync.pull()
        let executor = RemoteBuildExecutor(sync: sync)
        let pdf = ".pitex-live/manuscript/main/main.pdf"
        await executor.setOutputs([pdf], required: pdf)
        let plan = try DirectCommandPlan(
            executable: "/bin/sh",
            arguments: ["-c", "printf '%%PDF-late' > .pitex-live/manuscript/main/main.pdf"],
            workingDirectory: .projectRoot)
        let request = BuildProcessRequest(
            buildID: try BuildID(rawValue: "b1"), stageIndex: 0, command: .direct(plan),
            projectRoot: mirror.root, sourceDirectory: mirror.root.appendingPathComponent("manuscript"))
        let result = try await executor.execute(request) { output in
            if output.channel == .system {
                await executor.cancel(buildID: request.buildID)
            }
        }
        XCTAssertEqual(result.exitCode, 130)
        XCTAssertFalse(fileManager.fileExists(atPath: remote.appendingPathComponent(".pitex-live").path),
                       "remote output setup never ran")
        XCTAssertFalse(fileManager.fileExists(atPath: mirror.root.appendingPathComponent(pdf).path))
    }

    /// A manual nested target (required PDF outside `.pitex-live`) runs
    /// with no output setup at all — the remote tree stays untouched.
    func testLiveManualNestedTargetRunsWithoutOutputSetup() async throws {
        let client = try liveClient()
        let fileManager = FileManager.default
        let remote = fileManager.temporaryDirectory.appendingPathComponent("pitex-remote-\(UUID().uuidString)")
        let store = fileManager.temporaryDirectory.appendingPathComponent("pitex-store-\(UUID().uuidString)")
        defer { try? fileManager.removeItem(at: remote); try? fileManager.removeItem(at: store) }
        try fileManager.createDirectory(at: remote.appendingPathComponent("manuscript"), withIntermediateDirectories: true)
        try "doc".write(to: remote.appendingPathComponent("manuscript/main.tex"), atomically: true, encoding: .utf8)
        let mirror = try RemoteMirror.prepare(for: RemoteProject(connection: client.connection, remoteRoot: remote.path), store: store)
        let sync = RemoteSync(mirror: mirror, client: client)
        try await sync.pull()
        let executor = RemoteBuildExecutor(sync: sync)
        await executor.setOutputs(["manuscript/main.pdf"], required: "manuscript/main.pdf")
        let plan = try DirectCommandPlan(
            executable: "/bin/sh",
            arguments: ["-c", "printf '%%PDF-manual' > main.pdf"],
            workingDirectory: .sourceDirectory)
        let request = BuildProcessRequest(
            buildID: try BuildID(rawValue: "b1"), stageIndex: 0, command: .direct(plan),
            projectRoot: mirror.root, sourceDirectory: mirror.root.appendingPathComponent("manuscript"))
        let result = try await executor.execute(request) { _ in }
        XCTAssertEqual(result.exitCode, 0)
        XCTAssertEqual(try String(contentsOf: mirror.root.appendingPathComponent("manuscript/main.pdf"), encoding: .utf8),
                       "%PDF-manual")
        XCTAssertFalse(fileManager.fileExists(atPath: remote.appendingPathComponent(".pitex-live").path),
                       "no live tree is prepared for a manual target")
    }

    /// `runGit` through the private sshd: a device repo reports its
    /// worktree status, and a plain folder is not a repo — a non-zero
    /// exit, not a thrown connection error.
    func testLiveRunGitStatusOnTheDevice() async throws {
        let client = try liveClient()
        let fileManager = FileManager.default
        let remote = fileManager.temporaryDirectory.appendingPathComponent("pitex-git-\(UUID().uuidString)")
        let plain = fileManager.temporaryDirectory.appendingPathComponent("pitex-plain-\(UUID().uuidString)")
        defer { try? fileManager.removeItem(at: remote); try? fileManager.removeItem(at: plain) }
        try fileManager.createDirectory(at: remote, withIntermediateDirectories: true)
        try fileManager.createDirectory(at: plain, withIntermediateDirectories: true)

        var result = try await client.runGit(["init"], in: remote.path)
        XCTAssertEqual(result.status, 0, result.stderrText)
        _ = try await client.runGit(["config", "user.name", "Pitex Test"], in: remote.path)
        _ = try await client.runGit(["config", "user.email", "pitex@test.local"], in: remote.path)
        try "one\n".write(to: remote.appendingPathComponent("tracked.tex"), atomically: true, encoding: .utf8)
        _ = try await client.runGit(["add", "tracked.tex"], in: remote.path)
        result = try await client.runGit(["commit", "-m", "init"], in: remote.path)
        XCTAssertEqual(result.status, 0, result.stderrText)
        try "two\n".write(to: remote.appendingPathComponent("tracked.tex"), atomically: true, encoding: .utf8)
        try "new\n".write(to: remote.appendingPathComponent("new.tex"), atomically: true, encoding: .utf8)

        result = try await client.runGit(GitSupport.topLevelArgs, in: remote.path)
        XCTAssertEqual(result.status, 0, result.stderrText)
        let toplevel = result.stdoutText.trimmingCharacters(in: .whitespacesAndNewlines)
        XCTAssertEqual(URL(fileURLWithPath: toplevel).resolvingSymlinksInPath().path,
                       remote.resolvingSymlinksInPath().path)

        result = try await client.runGit(GitSupport.statusArgs, in: remote.path)
        XCTAssertEqual(result.status, 0, result.stderrText)
        let parsed = GitSupport.parseStatus(result.stdoutText, root: toplevel)
        XCTAssertEqual(parsed.unstaged.map(\.path).sorted(), ["new.tex", "tracked.tex"])
        XCTAssertEqual(parsed.unstaged.first { $0.path == "tracked.tex" }?.kind, .modified)
        XCTAssertEqual(parsed.unstaged.first { $0.path == "new.tex" }?.kind, .untracked)

        result = try await client.runGit(GitSupport.topLevelArgs, in: plain.path)
        XCTAssertNotEqual(result.status, 0, "a plain folder is not a repository")
    }

    private actor Collected {
        var text = ""
        func append(_ output: BuildProcessOutput) { text += String(decoding: output.bytes, as: UTF8.self) }
    }
}
