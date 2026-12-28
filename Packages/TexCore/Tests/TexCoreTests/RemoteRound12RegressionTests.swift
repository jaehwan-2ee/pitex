import BuildCore
import Foundation
@testable import RemoteCore
import XCTest
#if canImport(Darwin)
import Darwin
#elseif canImport(Glibc)
import Glibc
#endif

final class RemoteRound12RegressionTests: XCTestCase {
    /// A device folder on this machine: `ssh` runs every command with the
    /// local sh, as a device user whose home is `home`. `shims` is on the
    /// device's PATH before the system folders.
    private struct Fixture {
        let base: URL
        let remote: URL
        let home: URL
        let shims: URL
        let mirror: RemoteMirror
        let client: SSHClient
        let sync: RemoteSync

        init() throws {
            let fm = FileManager.default
            // As Git prints it: `resolvingSymlinksInPath` drops macOS's /private.
            guard let temporary = realpath(fm.temporaryDirectory.path, nil) else { throw POSIXError(.ENOENT) }
            defer { free(temporary) }
            base = URL(fileURLWithPath: String(cString: temporary)).appendingPathComponent("pitex-r12-\(UUID().uuidString)")
            remote = base.appendingPathComponent("remote", isDirectory: true)
            home = base.appendingPathComponent("home", isDirectory: true)
            shims = base.appendingPathComponent("shims", isDirectory: true)
            for folder in [remote, home, shims] { try fm.createDirectory(at: folder, withIntermediateDirectories: true) }
            let ssh = base.appendingPathComponent("fake-ssh.sh")
            try Self.writeExecutable("""
            #!/bin/sh
            export HOME=\(SSHClient.quote(home.path)) SHELL=/bin/bash GIT_CONFIG_NOSYSTEM=1
            export PATH=\(SSHClient.quote(shims.path)):$PATH
            unset GIT_SSH GIT_SSH_COMMAND GIT_SSH_VARIANT GIT_CONFIG_GLOBAL
            for argument do command=$argument; done
            exec /bin/sh -c "exec $command"
            """, to: ssh)
            let connection = SSHConnection(name: "lab", destination: "lab")
            client = SSHClient(connection: connection, sshExecutable: ssh, controlDirectory: nil)
            mirror = try RemoteMirror.prepare(for: RemoteProject(connection: connection, remoteRoot: remote.path),
                                              store: base.appendingPathComponent("store"))
            sync = RemoteSync(mirror: mirror, client: client)
        }

        /// The engine of the next app launch on the same mirror.
        func relaunched() -> RemoteSync { RemoteSync(mirror: mirror, client: client) }

        func cleanup() { try? FileManager.default.removeItem(at: base) }

        static func writeExecutable(_ text: String, to url: URL) throws {
            try text.write(to: url, atomically: true, encoding: .utf8)
            try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: url.path)
        }
    }

    // Names as given, byte for byte: FileManager decomposes them on macOS.

    private func makeFolder(_ path: String, in root: URL) throws {
        var folder = root.path
        for component in path.split(separator: "/") {
            folder += "/" + component
            guard mkdir(folder, 0o755) == 0 || errno == EEXIST else { throw POSIXError(.init(rawValue: errno) ?? .EIO) }
        }
    }

    private func put(_ text: String, _ path: String, in root: URL) throws {
        if let slash = path.lastIndex(of: "/") { try makeFolder(String(path[..<slash]), in: root) }
        let descriptor = open(root.path + "/" + path, O_WRONLY | O_CREAT | O_TRUNC, 0o644)
        guard descriptor >= 0 else { throw POSIXError(.init(rawValue: errno) ?? .EIO) }
        let handle = FileHandle(fileDescriptor: descriptor, closeOnDealloc: true)
        try handle.write(contentsOf: Data(text.utf8))
        try handle.close()
    }

    private func readText(_ path: String, in root: URL) -> String? {
        (try? Data(contentsOf: root.appendingPathComponent(path))).map { String(decoding: $0, as: UTF8.self) }
    }

    /// The bytes of the names in `root`/`path`, sorted.
    private func names(_ path: String = "", in root: URL) throws -> [[UInt8]] {
        try FileManager.default.contentsOfDirectory(atPath: path.isEmpty ? root.path : root.path + "/" + path)
            .map { Array($0.utf8) }.sorted { $0.lexicographicallyPrecedes($1) }
    }

    private func isFolder(_ path: String, in root: URL) -> Bool {
        var info = stat()
        return lstat(root.path + "/" + path, &info) == 0 && info.st_mode & S_IFMT == S_IFDIR
    }

    @discardableResult
    private func git(_ arguments: [String], in folder: URL) throws -> Int32 {
        let process = Process()
        process.executableURL = URL(fileURLWithPath: "/usr/bin/git")
        process.arguments = ["-c", "user.name=a", "-c", "user.email=a@b"] + arguments
        process.currentDirectoryURL = folder
        process.standardError = FileHandle.nullDevice
        try process.run()
        process.waitUntilExit()
        return process.terminationStatus
    }

    private func build(_ fixture: Fixture, sync: RemoteSync, command: BuildProcessRequest.Command, folder: String = "",
                       outputs: [String], required: String) async throws -> BuildProcessResult {
        let executor = RemoteBuildExecutor(sync: sync)
        await executor.setOutputs(outputs, required: required)
        let root = fixture.mirror.root
        return try await executor.execute(BuildProcessRequest(
            buildID: try BuildID(rawValue: "b"), stageIndex: 0, command: command, projectRoot: root,
            sourceDirectory: folder.isEmpty ? root : URL(fileURLWithPath: root.path + "/" + folder, isDirectory: true)
        )) { _ in }
    }

    private func shell(_ script: String) throws -> BuildProcessRequest.Command {
        .direct(try DirectCommandPlan(executable: "/bin/sh", arguments: ["-c", script]))
    }

    // MARK: - The device's login shell and Git

    /// R18M-19: a custom command on the device gets TeX's wide log width
    /// unless the login shell there, or the command, sets one. A direct
    /// command keeps the width its plan carries.
    func testACustomCommandOnTheDeviceDefaultsMaxPrintLine() async throws {
        let fixture = try Fixture()
        defer { fixture.cleanup() }
        let authority = try ShellAuthority(source: .userConfiguration, approvedByUser: true, disclosure: "test")
        let show = #"printf %s "$max_print_line" > "it's.pdf""#
        func width(profile: String, _ command: BuildProcessRequest.Command) async throws -> String? {
            try Data(profile.utf8).write(to: fixture.home.appendingPathComponent(".bash_profile"))
            let result = try await build(fixture, sync: fixture.sync, command: command, outputs: ["it's.pdf"], required: "it's.pdf")
            XCTAssertEqual(result.exitCode, 0)
            return readText("it's.pdf", in: fixture.mirror.root)
        }
        func custom(_ command: String) throws -> BuildProcessRequest.Command {
            .loginShell(try LoginShellCommandPlan(shellExecutable: "/bin/zsh", command: command, authority: authority))
        }
        let own = "export max_print_line=200\n"
        let plain = try await width(profile: "", custom(show))
        XCTAssertEqual(plain, "10000")
        let profile = try await width(profile: own, custom(show))
        XCTAssertEqual(profile, "200")
        let command = try await width(profile: own, custom("max_print_line=79; " + show))
        XCTAssertEqual(command, "79")
        let direct = try await width(profile: own, shell(show))
        XCTAssertEqual(direct, "200")
    }

    /// R12M-12: a login profile that prints (`module load` on a cluster),
    /// with or without a final newline, adds nothing to what Git sends
    /// back: the Git pane's frames, a file's HEAD bytes for the gutter, a
    /// diff cut at its limit, and `which`.
    func testALoginProfileThatPrintsLeavesGitOutputAlone() async throws {
        let fixture = try Fixture()
        defer { fixture.cleanup() }
        let bytes = Data("line\r\n\0binary".utf8) + Data([0xff]) + Data("\nno final newline".utf8)
        try bytes.write(to: fixture.remote.appendingPathComponent("data.bin"))
        for arguments in [["init", "-q"], ["add", "data.bin"], ["commit", "-q", "-m", "x"]] {
            XCTAssertEqual(try git(arguments, in: fixture.remote), 0)
        }
        for profile in ["", "echo 'Welcome to cluster login01'\n", "printf 'quota 42%%'\n"] {
            try put(profile, ".bash_profile", in: fixture.home)
            let frames = try await fixture.sync.readGitState(in: fixture.remote.path)
            XCTAssertEqual(frames.map(\.status), [0, 0, 0], profile)
            XCTAssertEqual(frames.first?.stdoutText, fixture.remote.path + "\n", profile)
            let head = try await fixture.sync.runGit(["show", "HEAD:./data.bin"], in: fixture.remote.path)
            XCTAssertEqual(head.status, 0, head.stderrText)
            XCTAssertEqual(head.standardOutput, bytes, profile)
            let cut = try await fixture.sync.runGit(["show", "HEAD:./data.bin"], in: fixture.remote.path, maxStdoutBytes: 4)
            XCTAssertTrue(cut.truncated, profile)
            XCTAssertEqual(cut.standardOutput, bytes.prefix(4), profile)
            let tool = try await fixture.client.which("git")
            XCTAssertEqual(tool?.hasPrefix("/"), true, profile)
            XCTAssertEqual(tool?.hasSuffix("/git"), true, profile)
        }
        let nowhere = try await fixture.sync.runGit(["status"], in: fixture.remote.path + "/missing")
        XCTAssertEqual(nowhere.status, 127)
    }

    /// R12M-13: Git on the device reaches its remote with the ssh command
    /// git itself would use there: `GIT_SSH_COMMAND`, else `core.sshCommand`
    /// (a deploy key), else `GIT_SSH`, else `ssh`. It stays in batch mode,
    /// in the words of that command: plink stops at `-o`, and a "simple"
    /// ssh takes the host and the command only.
    func testGitOnTheDeviceUsesTheSSHCommandGitWouldPick() async throws {
        let fixture = try Fixture()
        defer { fixture.cleanup() }
        let bin = fixture.base.appendingPathComponent("bin dir"), log = fixture.base.appendingPathComponent("ssh.log")
        try makeFolder("bin dir", in: fixture.base)
        for name in ["ssh", "deploy-ssh", "env-ssh", "plain ssh", "plink"] {
            try Fixture.writeExecutable("""
            #!/bin/sh
            line="${0##*/}"
            for a do line="$line|$a"; done
            printf '%s\\n' "$line" >> \(SSHClient.quote(log.path))
            exit 1
            """, to: bin.appendingPathComponent(name))
        }
        try git(["init", "-q"], in: fixture.remote)
        try git(["remote", "add", "origin", "git@example.invalid:me/paper.git"], in: fixture.remote)
        let quoted = SSHClient.quote(bin.path), path = "export PATH=\(quoted):$PATH\n"
        let batch = "|-o|BatchMode=yes|"
        let cases: [(profile: String, config: [String: String], start: String, options: String?)] = [
            (path + "export GIT_SSH_COMMAND=\"\(quoted)/env-ssh -F '/k/a b'\"\n", ["core.sshCommand": "false"], "env-ssh|-F|/k/a b|", batch),
            (path, ["core.sshCommand": "\(quoted)/deploy-ssh -i '/k/my key'"], "deploy-ssh|-i|/k/my key|", batch),
            (path + "export GIT_SSH=\(SSHClient.quote(bin.path + "/plain ssh"))\n", [:], "plain ssh|", batch),
            (path, [:], "ssh|", batch),
            (path, ["core.sshCommand": "\"\(bin.path)/plink\" -i /k/key.ppk"], "plink|-i|/k/key.ppk|", "|-batch|"),
            (path + "export GIT_SSH=\(SSHClient.quote(bin.path + "/plink"))\n", [:], "plink|", "|-batch|"),
            (path, ["core.sshCommand": "deploy-ssh", "ssh.variant": "simple"], "deploy-ssh|", nil),
        ]
        for (profile, config, start, options) in cases {
            try? FileManager.default.removeItem(at: log)
            try put(profile, ".bash_profile", in: fixture.home)
            for key in ["core.sshCommand", "ssh.variant"] {
                try git(config[key].map { ["config", key, $0] } ?? ["config", "--unset-all", key], in: fixture.remote)
            }
            let result = try await fixture.sync.runGit(["ls-remote", "origin"], in: fixture.remote.path)
            XCTAssertNotEqual(result.status, 0)
            let used = readText("ssh.log", in: fixture.base) ?? ""
            let end = "|git@example.invalid|git-upload-pack 'me/paper.git'"
            XCTAssertTrue(used.split(separator: "\n").contains { line in
                line.hasPrefix(start) && line.hasSuffix(end) && options.map(line.contains) ?? (line == start + end.dropFirst())
            }, "expected \(start)…\(options ?? "")…\(end) in \(used)")
        }
    }

    // MARK: - ssh itself

    /// R12M-32: a host whose config entry starts tmux (`RemoteCommand`)
    /// still runs Pitex's commands: the real ssh gets past its option check
    /// and reaches the (failing) proxy, so nothing leaves this machine.
    func testAHostWithARemoteCommandStillRunsCommands() async throws {
        let ssh = URL(fileURLWithPath: "/usr/bin/ssh")
        try XCTSkipUnless(FileManager.default.isExecutableFile(atPath: ssh.path), "no ssh")
        let fixture = try Fixture()
        defer { fixture.cleanup() }
        let config = fixture.base.appendingPathComponent("config")
        try "Host lab\n  ProxyCommand false\n  RequestTTY yes\n  RemoteCommand tmux new -A -s main\n"
            .write(to: config, atomically: true, encoding: .utf8)
        let client = SSHClient(connection: fixture.client.connection, sshExecutable: ssh, controlDirectory: nil,
                               extraArguments: ["-F", config.path])
        do {
            _ = try await client.check()
            XCTFail("the proxy fails")
        } catch {
            XCTAssertFalse(error.localizedDescription.contains("Cannot execute command-line and remote command"), "\(error)")
        }
        XCTAssertTrue(try client.interactiveShellCommand(in: "/srv").hasPrefix("ssh -t -o RemoteCommand=none "))
    }

    /// R12M-33: what comes last on stderr is why a command failed: not the
    /// first line of a changed host key's warning box or of a login
    /// banner, and not tar's closing summary.
    func testAFailureNamesItsReason() async throws {
        let fixture = try Fixture()
        defer { fixture.cleanup() }
        let banner = """
        ***************************************************
        *  University cluster. Authorised use only.        *
        ***************************************************

        """
        let changedKey = """
        @@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@
        @    WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED!     @
        @@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@
        IT IS POSSIBLE THAT SOMEONE IS DOING SOMETHING NASTY!
        Offending ED25519 key in /home/me/.ssh/known_hosts:3
        Host key verification failed.\r\n
        """
        let cases = [
            (255, changedKey, "Could not connect over SSH: Host key verification failed."),
            (255, banner + "alice@lab: Permission denied (publickey).\n", "Could not connect over SSH: alice@lab: Permission denied (publickey)."),
            (255, "ssh: connect to host lab port 22: Connection refused\n", "Could not connect over SSH: ssh: connect to host lab port 22: Connection refused"),
            (2, banner + "sh: 1: cd: can't cd to /home/alice\n", "sh: 1: cd: can't cd to /home/alice"),
            (2, "tar: a.tex: Cannot open: Permission denied\ntar: Exiting with failure status due to previous errors\n", "tar: a.tex: Cannot open: Permission denied"),
            (1, "tar: a.tex: Permission denied\ntar: Error exit delayed from previous errors.\n", "tar: a.tex: Permission denied"),
        ]
        for (index, (status, stderr, reason)) in cases.enumerated() {
            try put(stderr, "stderr-\(index)", in: fixture.base)
            let ssh = fixture.base.appendingPathComponent("ssh-\(index)")
            try Fixture.writeExecutable("#!/bin/sh\ncat \(SSHClient.quote(fixture.base.path))/stderr-\(index) >&2\nexit \(status)\n", to: ssh)
            let client = SSHClient(connection: fixture.client.connection, sshExecutable: ssh, controlDirectory: nil)
            do {
                _ = try await client.check()
                XCTFail("\(reason) expected")
            } catch {
                XCTAssertEqual(error.localizedDescription, reason)
            }
        }
    }

    // MARK: - Pull

    /// Puts `shim` before the device's `tool`: it runs when the tool is
    /// handed `ckpt.tmp`, then the real tool does.
    private func shim(_ tool: String, _ shim: String, in fixture: Fixture) throws {
        let paths = ["/usr/bin/", "/bin/"].map { $0 + tool }
        // macOS has only shasum, which reads the same arguments with `-a 256`.
        let real = paths.first(where: FileManager.default.isExecutableFile) ?? "/usr/bin/shasum -a 256"
        try Fixture.writeExecutable("#!/bin/sh\ncase \" $* \" in *ckpt.tmp*) \(shim) ;; esac\nexec \(real) \"$@\"\n",
                                    to: fixture.shims.appendingPathComponent(tool))
    }

    /// R12M-35: a temporary file a job on the device removes while the
    /// device lists or hashes the folder is absent; the rest of the pull
    /// goes on, and a synced file that went the same way goes here too.
    func testAFileThatVanishesWhileTheDeviceListsItIsAbsent() async throws {
        for tool in ["stat", "sha256sum"] {
            let fixture = try Fixture()
            defer { fixture.cleanup() }
            for name in ["main.tex", "a.tex", "ckpt.tmp"] { try put(name, name, in: fixture.remote) }
            _ = try await fixture.sync.pull()
            for name in ["main.tex", "a.tex", "ckpt.tmp"] { try put(name + " again", name, in: fixture.remote) }
            try shim(tool, "rm -f \(SSHClient.quote(fixture.remote.path + "/ckpt.tmp"))", in: fixture)
            let report = try await fixture.sync.pull()
            XCTAssertEqual(report.downloaded, ["a.tex", "main.tex"], tool)
            XCTAssertEqual(report.deleted, ["ckpt.tmp"], tool)
            XCTAssertEqual(report.conflicts, [], tool)
        }
    }

    func testFailedMetadataOrHashReadCannotLeaveASurvivingFileSynced() async throws {
        for tool in ["find", "stat", "sha256sum"] {
            let fixture = try Fixture()
            defer { fixture.cleanup() }
            try put("v1", "main.tex", in: fixture.remote)
            try await fixture.sync.pull()
            try put("updated", "main.tex", in: fixture.remote)
            let executable = fixture.shims.appendingPathComponent(tool)
            let script = tool == "stat" ? """
            case " $* " in *main.tex*) echo 'stat: Input/output error' >&2; exit 1 ;; esac
            exec /usr/bin/stat "$@"
            """ : "exit 1"
            try Fixture.writeExecutable("#!/bin/sh\n" + script, to: executable)
            do {
                try await fixture.sync.pull()
                XCTFail("A failed \(tool) must not mark the old mirror synced")
            } catch SSHError.remote {}
            XCTAssertEqual(readText("main.tex", in: fixture.mirror.root), "v1")
            try FileManager.default.removeItem(at: executable)
            let retry = try await fixture.sync.pull()
            XCTAssertEqual(retry.downloaded, ["main.tex"])
            XCTAssertEqual(readText("main.tex", in: fixture.mirror.root), "updated")
        }
    }

    /// R12M-35: a listing that failed for another reason still fails the
    /// pull, and nothing here goes.
    func testAListingThatFailsStillFailsThePull() async throws {
        let fixture = try Fixture()
        defer { fixture.cleanup() }
        for name in ["main.tex", "ckpt.tmp"] { try put(name, name, in: fixture.remote) }
        _ = try await fixture.sync.pull()
        try put("v2", "main.tex", in: fixture.remote)
        try Fixture.writeExecutable("#!/bin/sh\nexit 126\n", to: fixture.shims.appendingPathComponent("xargs"))
        do {
            _ = try await fixture.sync.pull()
            XCTFail("the listing failed")
        } catch {}
        try FileManager.default.removeItem(at: fixture.shims.appendingPathComponent("xargs"))
        try FileManager.default.moveItem(at: fixture.remote, to: fixture.base.appendingPathComponent("moved"))
        do {
            _ = try await fixture.sync.pull()
            XCTFail("the device's folder is gone")
        } catch {}
        XCTAssertEqual(readText("main.tex", in: fixture.mirror.root), "main.tex")
        XCTAssertEqual(readText("ckpt.tmp", in: fixture.mirror.root), "ckpt.tmp")
    }

    func testSaveAsRejectsUnsupportedDestinationsBeforeWriting() async throws {
        let fixture = try Fixture()
        defer { fixture.cleanup() }
        let root = fixture.mirror.root
        try makeFolder("dir", in: root)
        try FileManager.default.createSymbolicLink(at: root.appendingPathComponent("link"), withDestinationURL: fixture.remote)
        for path in ["../new.tex", "venv/new.tex", ".git/config", "dir", "link", "link/new.tex", "bad\nname.tex"] {
            do {
                try await fixture.sync.validateSaveAs(path, byteCount: 10)
                XCTFail("Unsupported destination \(path)")
            } catch SSHError.remote {}
        }
        do {
            try await fixture.sync.validateSaveAs("large.tex", byteCount: RemoteSyncRules.maximumFileSize)
            XCTFail("Too large to sync")
        } catch SSHError.remote {}
        try await fixture.sync.validateSaveAs("dir/new.tex", byteCount: 10)
    }

    func testSaveAsVerifiesOnlyTheChosenFileAndSurfacesConflictsAndOmissions() async throws {
        let fixture = try Fixture()
        defer { fixture.cleanup() }
        let sync = fixture.sync, root = fixture.mirror.root
        try put("original", "main.tex", in: fixture.remote)
        try await sync.pull()
        try put("device edit", "main.tex", in: fixture.remote)
        try put("unsaved", "main.tex", in: root)
        let conflict = try await sync.push(only: ["main.tex"])
        do {
            try await sync.verifySavedAs("main.tex", text: "unsaved", report: conflict)
            XCTFail("A conflict cannot finish Save As")
        } catch SSHError.remote(status: 2, message: _) {}
        try put("copy", "new.tex", in: root)
        let report = try await sync.push(only: ["new.tex"])
        XCTAssertEqual(report.conflicts, ["main.tex"])
        try await sync.verifySavedAs("new.tex", text: "copy", report: report)
        XCTAssertEqual(readText("main.tex", in: fixture.remote), "device edit")
        XCTAssertEqual(readText("new.tex", in: fixture.remote), "copy")
        try put("another edit", "new.tex", in: fixture.remote)
        for path in ["new.tex", "missing.tex"] {
            let omitted = try await sync.push(only: [path])
            XCTAssertTrue(omitted.uploaded.isEmpty)
            do {
                try await sync.verifySavedAs(path, text: "copy", report: omitted)
                XCTFail("Save As must verify the device bytes even when the upload was skipped")
            } catch SSHError.remote(status: -1, message: _) {}
        }
    }

    /// R12M-36: an empty folder the device removed or renamed leaves the
    /// mirror too, nested ones and ones that held files included, after a
    /// relaunch as well. A folder made only here, or one that holds a file
    /// here, stays.
    func testAnEmptyFolderGoneOnTheDeviceGoesHereToo() async throws {
        let fixture = try Fixture()
        defer { fixture.cleanup() }
        let fm = FileManager.default, root = fixture.mirror.root
        try put("doc", "main.tex", in: fixture.remote)
        try put("png", "plots/a.png", in: fixture.remote)
        for folder in ["figs/old", "data", "notes", "later"] { try makeFolder(folder, in: fixture.remote) }
        _ = try await fixture.sync.pull()
        XCTAssertTrue(isFolder("figs/old", in: root) && isFolder("data", in: root) && isFolder("notes", in: root))
        try makeFolder("mine", in: root)
        try put("mine\n", "notes/draft.tex", in: root)
        try fm.removeItem(at: fixture.remote.appendingPathComponent("figs"))
        try fm.removeItem(at: fixture.remote.appendingPathComponent("notes"))
        try fm.moveItem(at: fixture.remote.appendingPathComponent("data"), to: fixture.remote.appendingPathComponent("data2"))
        try fm.moveItem(at: fixture.remote.appendingPathComponent("plots"), to: fixture.remote.appendingPathComponent("graphs"))
        let report = try await fixture.sync.pull()
        XCTAssertEqual(report.conflicts, [])
        XCTAssertEqual(report.removedDirectories.sorted(), ["data", "figs", "figs/old", "plots"])
        XCTAssertEqual(try fm.contentsOfDirectory(atPath: root.path).sorted(), ["data2", "graphs", "later", "main.tex", "mine", "notes"])
        XCTAssertEqual(readText("notes/draft.tex", in: root), "mine\n")
        XCTAssertEqual(readText("graphs/a.png", in: root), "png")
        try await fixture.sync.createRemoteDirectory("figs")
        XCTAssertTrue(isFolder("figs", in: fixture.remote))

        for folder in ["later", "figs"] { try fm.removeItem(at: fixture.remote.appendingPathComponent(folder)) }
        let relaunched = fixture.relaunched()
        let next = try await relaunched.pull()
        XCTAssertEqual(next.removedDirectories.sorted(), ["figs", "later"])
        XCTAssertTrue(next.changedLocally)
        XCTAssertTrue(isFolder("mine", in: root))
        XCTAssertFalse(isFolder("later", in: root))

        // One that a Save made there, renamed before the next listing.
        try put("one", "chapters/one.tex", in: root)
        _ = try await relaunched.push()
        try fm.moveItem(at: fixture.remote.appendingPathComponent("chapters"), to: fixture.remote.appendingPathComponent("parts"))
        let renamed = try await relaunched.pull()
        XCTAssertEqual(renamed.removedDirectories, ["chapters"])
        XCTAssertEqual(readText("parts/one.tex", in: root), "one")
    }

    // MARK: - Device builds

    /// R12M-37: a failed device build leaves its partial PDF on the device
    /// and its rollback puts the PDF from before it back here. That copy is
    /// no edit: Save does not upload it over the device's newer one, not
    /// after a relaunch either, and the device's next build downloads
    /// without a conflict. A PDF replaced by hand goes up.
    func testAnOutputPutBackAfterAFailedBuildIsNotAnEdit() async throws {
        let fixture = try Fixture()
        defer { fixture.cleanup() }
        let root = fixture.mirror.root
        try put("doc", "main.tex", in: fixture.remote)
        try put("%PDF-first", "main.pdf", in: fixture.remote)
        _ = try await fixture.sync.pull()
        let result = try await build(fixture, sync: fixture.sync,
                                     command: shell("printf '%s' '%PDF-second, partial' > main.pdf; exit 1"),
                                     outputs: ["main.pdf"], required: "main.pdf")
        XCTAssertEqual(result.exitCode, 1)
        XCTAssertEqual(readText("main.pdf", in: root), "%PDF-second, partial")
        // What the build's rollback does after the failed stage.
        try put("%PDF-first", "main.pdf", in: root)
        for sync in [fixture.sync, fixture.relaunched()] {
            let saved = try await sync.push()
            XCTAssertEqual(saved.uploaded, [])
            XCTAssertEqual(readText("main.pdf", in: fixture.remote), "%PDF-second, partial")
            let pulled = try await sync.pull()
            XCTAssertEqual(pulled.downloaded, [], "the last good PDF stays here")
        }
        let sync = fixture.relaunched()
        try put("%PDF-third, built in a terminal there", "main.pdf", in: fixture.remote)
        let report = try await sync.pull()
        XCTAssertEqual(report.conflicts, [])
        XCTAssertEqual(report.downloaded, ["main.pdf"])
        try put("%PDF-replaced by hand", "main.pdf", in: root)
        let replaced = try await sync.push()
        XCTAssertEqual(replaced.uploaded, ["main.pdf"])
        XCTAssertEqual(readText("main.pdf", in: fixture.remote), "%PDF-replaced by hand")
    }

    /// A bibliography corrected by hand again, after a device build wrote
    /// over the correction, is an edit like any other: only the PDF and its
    /// SyncTeX data are ever put back by a build.
    func testACorrectionMadeAgainAfterADeviceBuildIsUploaded() async throws {
        let fixture = try Fixture()
        defer { fixture.cleanup() }
        try put("doc", "main.tex", in: fixture.remote)
        try put("Smith, corrected", "main.bbl", in: fixture.remote)
        _ = try await fixture.sync.pull()
        let result = try await build(fixture, sync: fixture.sync,
                                     command: shell("printf '%s' '%PDF-new' > main.pdf; printf 'Smth, regenerated' > main.bbl"),
                                     outputs: ["main.pdf", "main.bbl"], required: "main.pdf")
        XCTAssertEqual(result.exitCode, 0)
        XCTAssertEqual(readText("main.bbl", in: fixture.mirror.root), "Smth, regenerated")
        try put("Smith, corrected", "main.bbl", in: fixture.mirror.root)
        let saved = try await fixture.sync.push()
        XCTAssertEqual(saved.uploaded, ["main.bbl"])
        XCTAssertEqual(readText("main.bbl", in: fixture.remote), "Smith, corrected")
    }

    // MARK: - Unicode normalization (R12M-14)

    private let nfc = "논문".precomposedStringWithCanonicalMapping
    private let nfd = "논문".decomposedStringWithCanonicalMapping

    /// Folders and files get the device's names byte for byte, whichever
    /// form those have (on macOS `FileManager.createDirectory` stored every
    /// folder decomposed), and so do entries made or renamed from here.
    func testTheMirrorStoresTheDeviceSpellingOfNames() async throws {
        let fixture = try Fixture()
        defer { fixture.cleanup() }
        let accent = "Übung", decomposed = accent.decomposedStringWithCanonicalMapping
        try put("doc", "\(nfc)/\(accent).tex", in: fixture.remote)
        try put("doc", "\(decomposed)/a.tex", in: fixture.remote)
        try makeFolder("empty/그림", in: fixture.remote)
        _ = try await fixture.sync.pull()
        try await fixture.sync.createRemoteDirectory("empty/자료")
        try await fixture.sync.createRemoteFile("empty/메모.tex", content: Data())
        try await fixture.sync.duplicateRemoteItem(from: nfc, to: "사본")
        try await fixture.sync.moveRemoteItem(from: "empty/자료", to: "표")
        for folder in ["", nfc, decomposed, "empty", "사본"] {
            XCTAssertEqual(try names(folder, in: fixture.mirror.root), try names(folder, in: fixture.remote), folder)
        }
        XCTAssertTrue(try names(in: fixture.remote).contains(Array("표".utf8)))
    }

    /// A mirror an older version made, with decomposed names, takes the
    /// device's at the first pull after a launch, unsaved uploads included.
    func testAnOlderMirrorTakesTheDeviceSpellingOnce() async throws {
        let fixture = try Fixture()
        defer { fixture.cleanup() }
        let root = fixture.mirror.root
        try put("doc", "\(nfc)/서론/main.tex", in: fixture.remote)
        try put("doc", "\(nfc)/장.tex", in: fixture.remote)
        _ = try await fixture.sync.pull()
        func decompose() throws {
            for (folder, name) in [("\(nfc)/", "서론"), ("\(nfc)/", "장.tex"), ("", nfc)] {
                let path = root.path + "/" + folder
                // Through another name, as a Mac volume holds both as one.
                XCTAssertEqual(rename(path + name, path + "between"), 0)
                XCTAssertEqual(rename(path + "between", path + name.decomposedStringWithCanonicalMapping), 0)
            }
        }
        try decompose()
        try put("edited", "\(nfd)/\("서론".decomposedStringWithCanonicalMapping)/main.tex", in: root)
        let sync = fixture.relaunched()
        let report = try await sync.pull()
        XCTAssertEqual(report.downloaded, [])
        XCTAssertEqual(report.conflicts, [])
        XCTAssertEqual(try names(in: root), [Array(nfc.utf8)])
        XCTAssertEqual(try names(nfc, in: root), try names(nfc, in: fixture.remote))
        XCTAssertEqual(readText("\(nfc)/서론/main.tex", in: root), "edited")
        // Later pulls leave the names alone: open documents hold them.
        try decompose()
        _ = try await sync.pull()
        XCTAssertEqual(try names(in: root), [Array(nfd.utf8)])
    }

    /// With a decomposed folder and file here, the build, Git, the file
    /// check, rename and move name the device's folder and file.
    func testADecomposedMirrorWorksOnTheDeviceNames() async throws {
        let fixture = try Fixture()
        defer { fixture.cleanup() }
        let root = fixture.mirror.root
        let source = "장.tex", decomposed = source.decomposedStringWithCanonicalMapping
        try put("doc", "\(nfc)/\(source)", in: fixture.remote)
        for arguments in [["init", "-q"], ["add", "."], ["commit", "-q", "-m", "x"]] {
            XCTAssertEqual(try git(arguments, in: fixture.remote), 0)
        }
        _ = try await fixture.sync.pull()
        XCTAssertEqual(rename("\(root.path)/\(nfc)/\(source)", "\(root.path)/\(nfc)/between"), 0)
        XCTAssertEqual(rename("\(root.path)/\(nfc)/between", "\(root.path)/\(nfc)/\(decomposed)"), 0)
        XCTAssertEqual(rename("\(root.path)/\(nfc)", "\(root.path)/between"), 0)
        XCTAssertEqual(rename("\(root.path)/between", "\(root.path)/\(nfd)"), 0)

        let folder = URL(fileURLWithPath: "\(root.path)/\(nfd)", isDirectory: true)
        XCTAssertEqual(fixture.sync.remotePath(for: folder).map { Array($0.utf8) }, Array("\(fixture.remote.path)/\(nfc)".utf8))
        XCTAssertEqual(fixture.sync.remotePath(for: folder.appendingPathComponent(decomposed)).map { Array($0.utf8) },
                       Array("\(fixture.remote.path)/\(nfc)/\(source)".utf8))
        let head = try await fixture.sync.runGit(["show", "HEAD:./\(source)"], in: XCTUnwrap(fixture.sync.remotePath(for: folder)))
        XCTAssertEqual(head.stdoutText, "doc")
        let found = try await fixture.sync.remoteEntriesExist([nfd, "\(nfd)/\(decomposed)", "\(nfd)/none.tex"])
        XCTAssertEqual(found, [nfc, "\(nfc)/\(source)"])

        // A stand-in engine that opens its argument and writes beside it.
        try Fixture.writeExecutable("""
        #!/bin/sh
        [ -f "$1" ] || { echo "$1 not found" >&2; exit 2; }
        printf '%s' "%PDF $1" > "${1%.tex}.pdf"
        """, to: fixture.base.appendingPathComponent("engine"))
        let engine = fixture.base.path + "/engine"
        let stem = "\(nfd)/" + (decomposed as NSString).deletingPathExtension
        let authority = try ShellAuthority(source: .userConfiguration, approvedByUser: true, disclosure: "test")
        let commands: [BuildProcessRequest.Command] = [
            .direct(try DirectCommandPlan(executable: engine, arguments: ["\(stem).tex"])),
            .loginShell(try LoginShellCommandPlan(shellExecutable: "/bin/sh", command: "'\(engine)' '\(stem).tex' && cd '\(nfd)'",
                                                  authority: authority)),
        ]
        for command in commands {
            try? FileManager.default.removeItem(at: fixture.remote.appendingPathComponent("\(nfc)/장.pdf"))
            let result = try await build(fixture, sync: fixture.sync, command: command, folder: nfd,
                                         outputs: ["\(stem).pdf"], required: "\(stem).pdf")
            XCTAssertEqual(result.exitCode, 0)
            XCTAssertEqual(readText("\(nfd)/장.pdf", in: root), "%PDF \(nfc)/\(source)")
        }

        try await fixture.sync.moveRemoteItem(from: "\(nfd)/\(decomposed)", to: decomposed)
        XCTAssertTrue(try names(in: fixture.remote).contains(Array(source.utf8)))
        try await fixture.sync.moveRemoteItem(from: nfd, to: "paper")
        XCTAssertTrue(isFolder("paper", in: fixture.remote))
        XCTAssertTrue(isFolder("paper", in: root))
    }

    /// Two device names that differ only in normalization are one name on a
    /// Mac and one `String` in Swift: neither is taken for the other. They
    /// stay out of the mirror and are reported; everything else syncs.
    func testDeviceNamesThatDifferOnlyInNormalizationAreLeftAlone() async throws {
        let fixture = try Fixture()
        defer { fixture.cleanup() }
        let file = "장.tex", twin = file.decomposedStringWithCanonicalMapping
        // Another case is another name on a volume that tells them apart.
        XCTAssertEqual(RemoteSyncRules.caseClashes(["Main.tex", "main.tex"], foldsCase: false), [])
        XCTAssertEqual(RemoteSyncRules.caseClashes(["Main.tex", "main.tex"]), ["main.tex"])
        XCTAssertTrue(RemoteSyncRules.isCaseClash(file, RemoteSyncRules.caseClashes([file, twin], foldsCase: false)))

        try put("doc", "main.tex", in: fixture.remote)
        try put("one", file, in: fixture.remote)
        try put("two", twin, in: fixture.remote)
        try XCTSkipIf(try names(in: fixture.remote).count == 2, "this volume holds both spellings as one")
        try put("a", "\(nfc)/a.tex", in: fixture.remote)
        try put("b", "\(nfd)/b.tex", in: fixture.remote)
        let report = try await fixture.sync.pull()
        XCTAssertEqual(report.downloaded, ["main.tex"])
        XCTAssertEqual(report.caseClashes, [file, "\(nfc)/a.tex", "\(nfc)/b.tex"].sorted())
        XCTAssertEqual(try names(in: fixture.mirror.root).filter { $0 != Array(nfc.utf8) && $0 != Array(nfd.utf8) }, [Array("main.tex".utf8)])
        XCTAssertEqual(readText(file, in: fixture.remote), "one")
        XCTAssertEqual(readText(twin, in: fixture.remote), "two")
    }

    /// A folder and a file whose Unicode form alone changed on the device
    /// (`convmv`) are the ones synced before: an edit here goes into them,
    /// not into a conflict and a second folder beside them.
    func testANameRespelledOnTheDeviceTakesTheNextEdit() async throws {
        let fixture = try Fixture()
        defer { fixture.cleanup() }
        let file = "장.tex", decomposed = file.decomposedStringWithCanonicalMapping
        try put("a", "\(nfd)/main.tex", in: fixture.remote)
        try put("b", decomposed, in: fixture.remote)
        _ = try await fixture.sync.pull()
        for (old, new) in [(nfd, nfc), (decomposed, file)] {
            XCTAssertEqual(rename(fixture.remote.path + "/" + old, fixture.remote.path + "/" + new), 0)
        }
        let device = [Array(nfc.utf8), Array(file.utf8)].sorted { $0.lexicographicallyPrecedes($1) }
        try XCTSkipIf(try names(in: fixture.remote) != device, "this volume holds both spellings as one")
        _ = try await fixture.sync.pull()
        try put("a2", "\(nfd)/main.tex", in: fixture.mirror.root)
        try put("b2", decomposed, in: fixture.mirror.root)
        let report = try await fixture.sync.push()
        XCTAssertEqual(report.conflicts, [])
        XCTAssertEqual(report.uploaded, ["\(nfc)/main.tex", file].sorted())
        XCTAssertEqual(try names(in: fixture.remote), device)
        XCTAssertEqual(readText("\(nfc)/main.tex", in: fixture.remote), "a2")
        XCTAssertEqual(readText(file, in: fixture.remote), "b2")

        // Renamed again, and the file edited here is gone there: the one
        // conflict makes no folder under the old name either.
        XCTAssertEqual(rename(fixture.remote.path + "/" + nfc, fixture.remote.path + "/" + nfd), 0)
        XCTAssertEqual(unlink(fixture.remote.path + "/" + nfd + "/main.tex"), 0)
        try put("a3", "\(nfd)/main.tex", in: fixture.mirror.root)
        _ = try await fixture.sync.pull()
        let last = try await fixture.sync.push()
        XCTAssertEqual(last.conflicts, ["\(nfd)/main.tex"])
        XCTAssertEqual(try names(in: fixture.remote), [Array(nfd.utf8), Array(file.utf8)])
        XCTAssertEqual(readText("\(nfd)/main.tex", in: fixture.mirror.root), "a3")
    }
}
