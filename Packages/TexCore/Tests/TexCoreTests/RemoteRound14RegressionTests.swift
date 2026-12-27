import Foundation
import GitCore
@testable import RemoteCore
import XCTest
#if canImport(Darwin)
import Darwin
#elseif canImport(Glibc)
import Glibc
#endif

final class RemoteRound14RegressionTests: XCTestCase {
    private struct Fixture {
        let base: URL
        let remote: URL
        let home: URL
        let mirror: RemoteMirror
        let client: SSHClient
        let sync: RemoteSync

        init(foldsCase: Bool = false, sshBody: ((URL, URL) -> String)? = nil) throws {
            let fm = FileManager.default
            guard let temporary = realpath(fm.temporaryDirectory.path, nil) else { throw POSIXError(.ENOENT) }
            defer { free(temporary) }
            base = URL(fileURLWithPath: String(cString: temporary)).appendingPathComponent("pitex-r14-\(UUID().uuidString)")
            remote = base.appendingPathComponent("remote", isDirectory: true)
            home = base.appendingPathComponent("home", isDirectory: true)
            for folder in [remote, home] { try fm.createDirectory(at: folder, withIntermediateDirectories: true) }
            let ssh = base.appendingPathComponent("fake-ssh.sh")
            let body = sshBody?(remote, home) ?? """
            #!/bin/sh
            export HOME=\(SSHClient.quote(home.path)) SHELL=/bin/bash GIT_CONFIG_NOSYSTEM=1
            unset GIT_SSH GIT_SSH_COMMAND GIT_SSH_VARIANT GIT_CONFIG_GLOBAL
            for argument do command=$argument; done
            exec /bin/sh -c "exec $command"
            """
            try Self.writeExecutable(body, to: ssh)
            let connection = SSHConnection(name: "lab", destination: "lab")
            client = SSHClient(connection: connection, sshExecutable: ssh, controlDirectory: nil)
            mirror = try RemoteMirror.prepare(for: RemoteProject(connection: connection, remoteRoot: remote.path),
                                              store: base.appendingPathComponent("store"))
            sync = RemoteSync(mirror: mirror, client: client, foldsCase: foldsCase)
        }

        func relaunched(foldsCase: Bool = false) -> RemoteSync {
            RemoteSync(mirror: mirror, client: client, foldsCase: foldsCase)
        }

        func cleanup() { try? FileManager.default.removeItem(at: base) }

        static func writeExecutable(_ text: String, to url: URL) throws {
            try text.write(to: url, atomically: true, encoding: .utf8)
            try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: url.path)
        }
    }

    private func put(_ text: String, _ path: String, in root: URL) throws {
        let url = root.appendingPathComponent(path)
        try FileManager.default.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
        try text.write(to: url, atomically: true, encoding: .utf8)
    }

    private func readText(_ path: String, in root: URL) -> String? {
        try? String(contentsOf: root.appendingPathComponent(path), encoding: .utf8)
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

    // MARK: - R14M-08: SSH Save As case-collision and unpulled-conflict validation

    func testValidateSaveAsRejectsCaseCollisionsOnCaseFoldingVolume() async throws {
        let fixture = try Fixture(foldsCase: true)
        defer { fixture.cleanup() }
        try put("original\n", "main.tex", in: fixture.remote)
        try put("ch1\n", "chapters/one.tex", in: fixture.remote)
        try FileManager.default.createDirectory(at: fixture.remote.appendingPathComponent("notes"), withIntermediateDirectories: true)
        _ = try await fixture.sync.pull()

        // Create unpulled entries on remote too.
        try put("fresh\n", "unpulled.tex", in: fixture.remote)
        try FileManager.default.createDirectory(at: fixture.remote.appendingPathComponent("UnpulledDir"), withIntermediateDirectories: true)

        for colliding in ["Main.tex", "MAIN.TEX", "Chapters/new.tex", "Notes", "Main.tex/sub.tex",
                          "UNPULLED.TEX", "unpulleddir/a.tex"] {
            do {
                try await fixture.sync.validateSaveAs(colliding, byteCount: 16)
                XCTFail("Expected case-collision rejection for \(colliding)")
            } catch SSHError.remote {}
        }

        // Exact matching spellings and non-colliding new names succeed.
        for allowed in ["main.tex", "chapters/new.tex", "notes/draft.tex", "brand_new.tex"] {
            try await fixture.sync.validateSaveAs(allowed, byteCount: 16)
        }

        // On a case-sensitive volume (`foldsCase: false`), distinct-case names are allowed
        // when the remote filesystem itself is case-sensitive; on a case-insensitive remote
        // (such as local APFS during macOS tests), probing `Main.tex` sees `main.tex` as an
        // existing untracked file and rejects with conflict status 2 rather than a case clash.
        let caseSensitive = fixture.relaunched(foldsCase: false)
        let remoteIsCaseSensitive = !FileManager.default.fileExists(
            atPath: fixture.remote.appendingPathComponent("Main.tex").path
        )
        if remoteIsCaseSensitive {
            try await caseSensitive.validateSaveAs("Main.tex", byteCount: 16)
        } else {
            do {
                try await caseSensitive.validateSaveAs("Main.tex", byteCount: 16)
                XCTFail("Expected conflict status 2 when case-insensitive remote already holds main.tex")
            } catch let SSHError.remote(status, _) {
                XCTAssertEqual(status, 2)
            }
        }
    }

    func testValidateSaveAsRejectsUnpulledRemoteConflictBeforeLocalWrite() async throws {
        let fixture = try Fixture()
        defer { fixture.cleanup() }
        try put("v1\n", "main.tex", in: fixture.remote)
        try put("gone\n", "removed.tex", in: fixture.remote)
        try put("target\n", "linked.tex", in: fixture.remote)
        _ = try await fixture.sync.pull()

        // Remote edited, remote deleted, remote created unpulled, remote replaced with symlink.
        try put("v2\n", "main.tex", in: fixture.remote)
        try FileManager.default.removeItem(at: fixture.remote.appendingPathComponent("removed.tex"))
        try put("surprise\n", "surprise.tex", in: fixture.remote)
        try FileManager.default.removeItem(at: fixture.remote.appendingPathComponent("linked.tex"))
        try FileManager.default.createSymbolicLink(
            at: fixture.remote.appendingPathComponent("linked.tex"),
            withDestinationURL: fixture.remote.appendingPathComponent("main.tex")
        )

        for conflictPath in ["main.tex", "removed.tex", "surprise.tex"] {
            do {
                try await fixture.sync.validateSaveAs(conflictPath, byteCount: 10)
                XCTFail("Expected conflict status 2 for \(conflictPath)")
            } catch let SSHError.remote(status, _) {
                XCTAssertEqual(status, 2, conflictPath)
            }
        }
        do {
            try await fixture.sync.validateSaveAs("linked.tex", byteCount: 10)
            XCTFail("Expected unavailable rejection for remote symlink")
        } catch SSHError.remote {}

        // After pulling, main.tex matches manifest again and Save As is allowed.
        _ = try await fixture.sync.pull()
        try await fixture.sync.validateSaveAs("main.tex", byteCount: 10)
    }

    // MARK: - R14M-26: runAfterLogin stdout cap after loginReady marker

    func testRunAfterLoginCountsMaxStdoutBytesOnlyAfterLoginReadyMarker() async throws {
        let fixture = try Fixture()
        defer { fixture.cleanup() }
        try put("old\n", "big.tex", in: fixture.remote)
        for args in [["init", "-q", "-b", "main"], ["add", "big.tex"], ["commit", "-q", "-m", "init"]] {
            XCTAssertEqual(try git(args, in: fixture.remote), 0)
        }
        let bigBody = String(repeating: String(repeating: "a", count: 100) + "\n", count: 200)
        try put(bigBody, "big.tex", in: fixture.remote)

        let banner = String(repeating: "Welcome to cluster login!\n", count: 80) // > 2 KB
        try put("printf '%s' \(SSHClient.quote(banner))\n", ".bash_profile", in: fixture.home)

        let cap = 4_096
        let res = try await fixture.sync.runGit(
            ["diff", "--no-color", "--no-ext-diff", "--unified=100000", "--", ":(literal)big.tex"],
            in: fixture.remote.path,
            timeout: 30,
            maxStdoutBytes: cap + 1
        )
        XCTAssertTrue(res.truncated)
        XCTAssertEqual(res.standardOutput.count, cap + 1)
        XCTAssertFalse(res.stdoutText.contains("Welcome to cluster"))
        let (_, truncated) = GitSupport.truncateUTF8ToLineBoundary(res.standardOutput, maxBytes: cap)
        XCTAssertTrue(truncated)

        // Output that fits under the cap returns intact with truncated == false.
        let small = try await fixture.sync.runGit(["rev-parse", "--abbrev-ref", "HEAD"],
                                                  in: fixture.remote.path, timeout: 30, maxStdoutBytes: 1_024)
        XCTAssertEqual(small.status, 0)
        XCTAssertFalse(small.truncated)
        XCTAssertEqual(small.stdoutText, "main\n")
    }

    func testProcessPipeMarkerHandlesSplitReadsAndBoundsRunawayBanner() async throws {
        let sh = URL(fileURLWithPath: "/bin/sh")
        let marker = Data("READY-MARKER\n".utf8)
        // Marker split across separate writes after a banner longer than maxStdoutBytes.
        let split = try await ProcessPipe.run(
            executable: sh,
            arguments: ["-c", "printf '01234567890123456789READY-'; sleep 0.05; printf 'MARKER\\npayload99999'"],
            input: nil,
            outputFile: nil,
            timeout: 10,
            maxStdoutBytes: 7,
            stdoutMarker: marker,
            maxPreMarkerBytes: 128
        )
        XCTAssertTrue(split.truncated)
        XCTAssertEqual(split.standardOutput, Data("payload".utf8))

        // Runaway banner exceeding maxPreMarkerBytes fails promptly without OOM.
        let started = ContinuousClock.now
        do {
            _ = try await ProcessPipe.run(
                executable: sh,
                arguments: ["-c", "exec yes"],
                input: nil,
                outputFile: nil,
                timeout: 10,
                maxStdoutBytes: 64,
                stdoutMarker: marker,
                maxPreMarkerBytes: 256
            )
            XCTFail("A runaway banner before the marker must fail")
        } catch SSHError.remote {}
        XCTAssertLessThan(started.duration(to: .now), .seconds(5))
    }

    // MARK: - R14M-31: partial/torn downloads, remote tar exit, blocked empty dirs

    func testPullFailsWhenRemoteTarExitsNonZeroOrProducesEmptyArchive() async throws {
        try XCTSkipIf(getuid() == 0, "root ignores file permissions")
        for allFail in [false, true] {
            let blockedName = allFail ? "only.tex" : "b.tex"
            let fixture = try Fixture(sshBody: { remote, home in
                let target = remote.appendingPathComponent(blockedName).path
                return """
                #!/bin/sh
                export HOME=\(SSHClient.quote(home.path)) SHELL=/bin/bash
                for argument do command=$argument; done
                case "$command" in
                  *"tar -cf - --null -T -"*)
                    chmod 000 \(SSHClient.quote(target))
                    /bin/sh -c "$command"
                    rc=$?
                    chmod 644 \(SSHClient.quote(target))
                    exit $rc
                    ;;
                  *)
                    exec /bin/sh -c "exec $command"
                    ;;
                esac
                """
            })
            defer { fixture.cleanup() }
            if !allFail { try put("A\n", "a.tex", in: fixture.remote) }
            try put("B\n", blockedName, in: fixture.remote)

            do {
                _ = try await fixture.sync.pull()
                XCTFail("Remote tar exit non-zero must fail pull (allFail=\(allFail))")
            } catch SSHError.remote {}
        }
    }

    func testPullFailsOnFirstPullTornFileAndRetriesCleanly() async throws {
        var tearURL: URL!
        let fixture = try Fixture(sshBody: { remote, home in
            let tear = remote.deletingLastPathComponent().appendingPathComponent("tear")
            tearURL = tear
            let mainFile = remote.appendingPathComponent("main.tex").path
            return """
            #!/bin/sh
            export HOME=\(SSHClient.quote(home.path)) SHELL=/bin/bash
            for argument do command=$argument; done
            case "$command" in
              *"tar -cf - --null -T -"*)
                if [ -f \(SSHClient.quote(tear.path)) ]; then
                  rm -f \(SSHClient.quote(tear.path))
                  printf torn > \(SSHClient.quote(mainFile))
                fi
                ;;
            esac
            exec /bin/sh -c "exec $command"
            """
        })
        defer { fixture.cleanup() }
        try put("initial", "main.tex", in: fixture.remote)
        try put("other", "other.tex", in: fixture.remote)
        try Data().write(to: tearURL)

        do {
            _ = try await fixture.sync.pull()
            XCTFail("Torn file on first pull must throw")
        } catch SSHError.remote {}
        XCTAssertNil(readText("main.tex", in: fixture.mirror.root))

        let retry = try await fixture.sync.pull()
        XCTAssertEqual(retry.downloaded, ["main.tex"])
        XCTAssertEqual(readText("main.tex", in: fixture.mirror.root), "torn")
        XCTAssertEqual(readText("other.tex", in: fixture.mirror.root), "other")
    }

    func testPullFailsWhenEmptyDeviceDirectoryIsBlockedByLocalFile() async throws {
        let fixture = try Fixture()
        defer { fixture.cleanup() }
        try FileManager.default.createDirectory(at: fixture.remote.appendingPathComponent("notes"), withIntermediateDirectories: true)
        try put("draft", "notes", in: fixture.mirror.root)

        do {
            _ = try await fixture.sync.pull()
            XCTFail("Blocked empty device directory must fail pull")
        } catch SSHError.remote {}
        XCTAssertEqual(readText("notes", in: fixture.mirror.root), "draft")

        try FileManager.default.removeItem(at: fixture.mirror.root.appendingPathComponent("notes"))
        let recovered = try await fixture.sync.pull()
        XCTAssertEqual(recovered.createdDirectories, ["notes"])
    }

    func testDownloadRejectsCorruptArchiveAndUnreadableOnlyFetchTarget() async throws {
        let corruptFixture = try Fixture(sshBody: { _, home in
            """
            #!/bin/sh
            export HOME=\(SSHClient.quote(home.path)) SHELL=/bin/bash
            for argument do command=$argument; done
            case "$command" in
              *"tar -cf - --null -T -"*)
                printf 'not-a-valid-tar-archive'
                exit 0
                ;;
              *)
                exec /bin/sh -c "exec $command"
                ;;
            esac
            """
        })
        defer { corruptFixture.cleanup() }
        try put("doc", "main.tex", in: corruptFixture.remote)
        do {
            _ = try await corruptFixture.sync.pull()
            XCTFail("Corrupt tar archive must fail unpack")
        } catch SSHError.remote {}
        do {
            _ = try await corruptFixture.sync.fetch(["main.tex"])
            XCTFail("Corrupt tar archive must fail fetch")
        } catch SSHError.remote {}

        try XCTSkipIf(getuid() == 0, "root ignores file permissions")
        let unreadableFixture = try Fixture()
        defer { unreadableFixture.cleanup() }
        try put("%PDF", "main.pdf", in: unreadableFixture.remote)
        let pdf = unreadableFixture.remote.appendingPathComponent("main.pdf")
        try FileManager.default.setAttributes([.posixPermissions: 0o000], ofItemAtPath: pdf.path)
        defer { try? FileManager.default.setAttributes([.posixPermissions: 0o644], ofItemAtPath: pdf.path) }
        do {
            _ = try await unreadableFixture.sync.fetch(["main.pdf"])
            XCTFail("Unreadable single fetch output must fail")
        } catch SSHError.remote {}
    }

    // MARK: - R14M-32: GNU sha256sum backslash escaping and missing-entry probing

    func testParseHashesUnescapesBackslashPathsAndDropsUnsafeEscapes() {
        let hash = String(repeating: "a", count: 64)
        let output = [
            "\\\(hash)  ./fig\\\\1.tex",
            "\\\(hash) *./sub/a\\\\\\\\b.tex",
            "\\\(hash)  ./weird\\nname.tex",
            "\\\(hash)  ./weird\\rname.tex",
            "\\\(hash)  ./bad\\x.tex",
            "\\\(hash)  ./dangling\\",
        ].joined(separator: "\n")
        XCTAssertEqual(RemoteScripts.parseHashes(output), [
            "fig\\1.tex": hash,
            "sub/a\\\\b.tex": hash,
        ])
    }

    func testPullDownloadsBackslashFilenameAndFailsOnNewUnreadableFile() async throws {
        let fixture = try Fixture()
        defer { fixture.cleanup() }
        try put("hello\n", "main.tex", in: fixture.remote)
        try put("backslash content\n", "fig\\1.tex", in: fixture.remote)

        let report = try await fixture.sync.pull()
        XCTAssertEqual(report.downloaded, ["fig\\1.tex", "main.tex"])
        XCTAssertEqual(readText("fig\\1.tex", in: fixture.mirror.root), "backslash content\n")

        try XCTSkipIf(getuid() == 0, "root ignores file permissions")
        try put("secret\n", "secret.tex", in: fixture.remote)
        let secret = fixture.remote.appendingPathComponent("secret.tex")
        try FileManager.default.setAttributes([.posixPermissions: 0o000], ofItemAtPath: secret.path)
        defer { try? FileManager.default.setAttributes([.posixPermissions: 0o644], ofItemAtPath: secret.path) }

        do {
            _ = try await fixture.sync.pull()
            XCTFail("A new unreadable remote file must fail the pull")
        } catch SSHError.remote {}
    }

    // MARK: - R14M-33: case-only remote rename reconciliation on case-folding volumes

    func testDetectCaseRenamesReconcilesSingleFileRenamesWithoutSpuriousOrDoubleConflicts() {
        let h1 = String(repeating: "1", count: 64)
        let h2 = String(repeating: "2", count: 64)
        let hLocal = String(repeating: "3", count: 64)

        func planAfterReconcile(
            remote: [String: String],
            manifest: [String: String],
            local: [String: String],
            foldsCase: Bool = true,
            sameLocalFile: (String, String) -> Bool = { _, _ in true }
        ) -> SyncPlanner.PullPlan {
            let clashes = RemoteSyncRules.caseClashes(remote.keys, foldsCase: foldsCase)
            let pairs = RemoteSync.detectCaseRenames(
                remote: remote, manifest: manifest, caseClashes: clashes,
                foldsCase: foldsCase, sameLocalFile: sameLocalFile
            )
            var plannedManifest = manifest
            for (old, new) in pairs {
                plannedManifest[new] = plannedManifest.removeValue(forKey: old)
            }
            return SyncPlanner.pull(remote: remote, manifest: plannedManifest, local: local)
        }

        // Untouched local + remote rename + remote edit -> clean download, zero conflicts.
        let untouchedEdited = planAfterReconcile(
            remote: ["Main.tex": h2],
            manifest: ["main.tex": h1],
            local: ["Main.tex": h1, "main.tex": h1]
        )
        XCTAssertEqual(untouchedEdited.download, ["Main.tex"])
        XCTAssertEqual(untouchedEdited.delete, [])
        XCTAssertEqual(untouchedEdited.conflicts, [])

        // Locally edited + remote rename (no remote edit) -> zero conflicts, local edit kept.
        let localEdited = planAfterReconcile(
            remote: ["Main.tex": h1],
            manifest: ["main.tex": h1],
            local: ["Main.tex": hLocal, "main.tex": hLocal]
        )
        XCTAssertEqual(localEdited.download, [])
        XCTAssertEqual(localEdited.delete, [])
        XCTAssertEqual(localEdited.conflicts, [])

        // Both edited + remote rename -> single conflict on new spelling only.
        let bothEdited = planAfterReconcile(
            remote: ["Main.tex": h2],
            manifest: ["main.tex": h1],
            local: ["Main.tex": hLocal, "main.tex": hLocal]
        )
        XCTAssertEqual(bothEdited.download, [])
        XCTAssertEqual(bothEdited.delete, [])
        XCTAssertEqual(bothEdited.conflicts, ["Main.tex"])

        // Distinct inodes or case-sensitive volume or case-clashing remote -> not paired.
        XCTAssertTrue(RemoteSync.detectCaseRenames(
            remote: ["Main.tex": h2], manifest: ["main.tex": h1], caseClashes: [],
            foldsCase: true, sameLocalFile: { _, _ in false }
        ).isEmpty)
        XCTAssertTrue(RemoteSync.detectCaseRenames(
            remote: ["Main.tex": h2], manifest: ["main.tex": h1], caseClashes: [],
            foldsCase: false, sameLocalFile: { _, _ in true }
        ).isEmpty)
        XCTAssertTrue(RemoteSync.detectCaseRenames(
            remote: ["Main.tex": h2, "main.tex": h1], manifest: ["main.tex": h1],
            caseClashes: RemoteSyncRules.caseClashes(["Main.tex", "main.tex"], foldsCase: true),
            foldsCase: true, sameLocalFile: { _, _ in true }
        ).isEmpty)
    }

    func testPullReconcilesRemoteCaseOnlyRenameEndToEnd() async throws {
        // Scenario A: untouched local + remote rename + remote edit -> clean download.
        do {
            let fixture = try Fixture(foldsCase: true)
            defer { fixture.cleanup() }
            try put("v1", "main.tex", in: fixture.remote)
            _ = try await fixture.sync.pull()

            // Hardlink simulates a case-folding volume resolving both spellings to one inode.
            let oldLocal = fixture.mirror.root.appendingPathComponent("main.tex").path
            let newLocal = fixture.mirror.root.appendingPathComponent("Main.tex").path
            if !FileManager.default.fileExists(atPath: newLocal) {
                XCTAssertEqual(link(oldLocal, newLocal), 0)
            }
            try FileManager.default.moveItem(
                at: fixture.remote.appendingPathComponent("main.tex"),
                to: fixture.remote.appendingPathComponent("Main.tex")
            )
            try put("v2", "Main.tex", in: fixture.remote)

            let pulled = try await fixture.sync.pull()
            XCTAssertEqual(pulled.conflicts, [])
            XCTAssertEqual(pulled.deleted, [])
            XCTAssertEqual(pulled.downloaded, ["Main.tex"])
            XCTAssertEqual(readText("Main.tex", in: fixture.mirror.root), "v2")
            XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: fixture.mirror.root.path), ["Main.tex"])
        }

        // Scenario B: locally edited + remote rename (no edit) -> zero conflict, push updates Main.tex.
        do {
            let fixture = try Fixture(foldsCase: true)
            defer { fixture.cleanup() }
            try put("v1", "main.tex", in: fixture.remote)
            _ = try await fixture.sync.pull()

            try put("mine", "main.tex", in: fixture.mirror.root)
            let oldLocal = fixture.mirror.root.appendingPathComponent("main.tex").path
            let newLocal = fixture.mirror.root.appendingPathComponent("Main.tex").path
            if !FileManager.default.fileExists(atPath: newLocal) {
                XCTAssertEqual(link(oldLocal, newLocal), 0)
            }
            try FileManager.default.moveItem(
                at: fixture.remote.appendingPathComponent("main.tex"),
                to: fixture.remote.appendingPathComponent("Main.tex")
            )

            let pulled = try await fixture.sync.pull()
            XCTAssertEqual(pulled.conflicts, [])
            XCTAssertEqual(pulled.deleted, [])
            XCTAssertEqual(readText("Main.tex", in: fixture.mirror.root), "mine")
            XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: fixture.mirror.root.path), ["Main.tex"])

            let pushed = try await fixture.sync.push()
            XCTAssertEqual(pushed.conflicts, [])
            XCTAssertEqual(pushed.uploaded, ["Main.tex"])
            XCTAssertEqual(readText("Main.tex", in: fixture.remote), "mine")
            XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: fixture.remote.path), ["Main.tex"])
        }

        // Scenario C: locally edited + remote rename + remote edit -> single conflict on Main.tex only.
        do {
            let fixture = try Fixture(foldsCase: true)
            defer { fixture.cleanup() }
            try put("v1", "main.tex", in: fixture.remote)
            _ = try await fixture.sync.pull()

            try put("mine", "main.tex", in: fixture.mirror.root)
            let oldLocal = fixture.mirror.root.appendingPathComponent("main.tex").path
            let newLocal = fixture.mirror.root.appendingPathComponent("Main.tex").path
            if !FileManager.default.fileExists(atPath: newLocal) {
                XCTAssertEqual(link(oldLocal, newLocal), 0)
            }
            try FileManager.default.moveItem(
                at: fixture.remote.appendingPathComponent("main.tex"),
                to: fixture.remote.appendingPathComponent("Main.tex")
            )
            try put("theirs", "Main.tex", in: fixture.remote)

            let pulled = try await fixture.sync.pull()
            XCTAssertEqual(pulled.conflicts, ["Main.tex"])
            XCTAssertEqual(pulled.deleted, [])
            XCTAssertEqual(readText("Main.tex", in: fixture.mirror.root), "mine")

            let remaining = try await fixture.sync.resolve("Main.tex", keepLocal: true)
            XCTAssertEqual(remaining, [])
            XCTAssertEqual(readText("Main.tex", in: fixture.remote), "mine")
        }
    }

    // MARK: - R14M-34: dedicated replaced-outputs.json written before manifest.json

    func testReplacedOutputsSurvivesCorruptHashCacheAndFailsClosedWhenDamagedOrUnwritable() async throws {
        // 1. Corrupt hash-cache.json does not lose replacedOutputs.
        do {
            let fixture = try Fixture()
            defer { fixture.cleanup() }
            try put("%PDF-good", "main.pdf", in: fixture.remote)
            _ = try await fixture.sync.pull()
            try put("%PDF-partial", "main.pdf", in: fixture.remote)
            _ = try await fixture.sync.fetch(["main.pdf"])
            try put("%PDF-good", "main.pdf", in: fixture.mirror.root)

            XCTAssertTrue(FileManager.default.fileExists(atPath: fixture.mirror.replacedOutputsURL.path))
            try Data("{corrupt".utf8).write(to: fixture.mirror.hashCacheURL)

            let reopened = fixture.relaunched()
            let pulled = try await reopened.pull()
            XCTAssertEqual(pulled.conflicts, [])
            XCTAssertEqual(pulled.downloaded, [])
            let pushed = try await reopened.push()
            XCTAssertEqual(pushed.uploaded, [])
            XCTAssertEqual(readText("main.pdf", in: fixture.remote), "%PDF-partial")
        }

        // 2. Corrupt replaced-outputs.json drops restorable outputs from manifest so differing PDF conflicts instead of overwriting.
        do {
            let fixture = try Fixture()
            defer { fixture.cleanup() }
            try put("doc", "main.tex", in: fixture.remote)
            try put("%PDF-good", "main.pdf", in: fixture.remote)
            _ = try await fixture.sync.pull()
            try put("%PDF-partial", "main.pdf", in: fixture.remote)
            _ = try await fixture.sync.fetch(["main.pdf"])
            try put("%PDF-good", "main.pdf", in: fixture.mirror.root)

            try Data("{".utf8).write(to: fixture.mirror.replacedOutputsURL)

            let reopened = fixture.relaunched()
            let pulled = try await reopened.pull()
            XCTAssertEqual(pulled.conflicts, ["main.pdf"])
            let pushed = try await reopened.push()
            XCTAssertEqual(pushed.uploaded, [])
            XCTAssertEqual(readText("main.pdf", in: fixture.remote), "%PDF-partial")
            XCTAssertEqual(readText("main.pdf", in: fixture.mirror.root), "%PDF-good")
        }

        // 3. Failed write of replaced-outputs.json fails fetch before manifest.json is updated.
        do {
            let fixture = try Fixture()
            defer { fixture.cleanup() }
            try put("%PDF-good", "main.pdf", in: fixture.remote)
            _ = try await fixture.sync.pull()

            // Block writing replaced-outputs.json with a directory.
            try FileManager.default.createDirectory(
                at: fixture.mirror.replacedOutputsURL.appendingPathComponent("blocker"),
                withIntermediateDirectories: true
            )
            try put("%PDF-partial", "main.pdf", in: fixture.remote)
            do {
                _ = try await fixture.sync.fetch(["main.pdf"])
                XCTFail("Unwritable replaced-outputs.json must fail fetch instead of swallowing error")
            } catch {}

            try put("%PDF-good", "main.pdf", in: fixture.mirror.root)
            try FileManager.default.removeItem(at: fixture.mirror.replacedOutputsURL)

            let reopened = fixture.relaunched()
            let pushed = try await reopened.push()
            XCTAssertEqual(pushed.uploaded, [])
            XCTAssertEqual(readText("main.pdf", in: fixture.remote), "%PDF-partial")
        }

        // 4. Legacy mirror (no replaced-outputs.json) with corrupt hash-cache.json fails closed on PDFs.
        do {
            let fixture = try Fixture()
            defer { fixture.cleanup() }
            try put("%PDF-good", "main.pdf", in: fixture.remote)
            _ = try await fixture.sync.pull()
            try put("%PDF-partial", "main.pdf", in: fixture.remote)
            _ = try await fixture.sync.fetch(["main.pdf"])
            try put("%PDF-good", "main.pdf", in: fixture.mirror.root)

            try FileManager.default.removeItem(at: fixture.mirror.replacedOutputsURL)
            try Data("{".utf8).write(to: fixture.mirror.hashCacheURL)

            let reopened = fixture.relaunched()
            let pulled = try await reopened.pull()
            XCTAssertEqual(pulled.conflicts, ["main.pdf"])
            let pushed = try await reopened.push()
            XCTAssertEqual(pushed.uploaded, [])
            XCTAssertEqual(readText("main.pdf", in: fixture.remote), "%PDF-partial")
        }
    }
}
