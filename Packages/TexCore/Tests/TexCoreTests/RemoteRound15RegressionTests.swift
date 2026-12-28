import Foundation
@testable import RemoteCore
import XCTest
#if canImport(Darwin)
import Darwin
#elseif canImport(Glibc)
import Glibc
#endif

final class RemoteRound15RegressionTests: XCTestCase {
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
            base = URL(fileURLWithPath: String(cString: temporary)).appendingPathComponent("pitex-r15-\(UUID().uuidString)")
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

    // MARK: - New RemoteScripts syntax check

    func testNewRemoteScriptsAreValidSingleLineSh() throws {
        for script in [RemoteScripts.tarExistingOut, RemoteScripts.listAllDirectoryEntries] {
            XCTAssertFalse(script.contains("\n"), "csh login shells need single-line scripts")
            let process = Process()
            process.executableURL = URL(fileURLWithPath: "/bin/sh")
            process.arguments = ["-n", "-c", script]
            try process.run()
            process.waitUntilExit()
            XCTAssertEqual(process.terminationStatus, 0, script)
        }
    }

    // MARK: - R15M-26: Local delete + remote case rename & edit

    func testLocalDeletePlusRemoteCaseRenameAndEditProducesNoPhantomConflict() async throws {
        let fixture = try Fixture(foldsCase: true)
        defer { fixture.cleanup() }
        try put("v0\n", "main.tex", in: fixture.remote)
        _ = try await fixture.sync.pull()

        // Delete locally; rename and edit remotely.
        try FileManager.default.removeItem(at: fixture.mirror.root.appendingPathComponent("main.tex"))
        try FileManager.default.removeItem(at: fixture.remote.appendingPathComponent("main.tex"))
        try put("v1\n", "Main.tex", in: fixture.remote)

        let report = try await fixture.sync.pull()
        XCTAssertEqual(report.downloaded, ["Main.tex"])
        XCTAssertEqual(report.conflicts, [])
        XCTAssertEqual(readText("Main.tex", in: fixture.mirror.root), "v1\n")
    }

    // MARK: - R15M-27: Folder-only case rename

    func testDetectFolderCaseRenamesOrdersParentsBeforeChildrenAndRespectsFlags() {
        let pairs = RemoteSync.detectFolderCaseRenames(
            previousDirectories: ["chapters/sub", "chapters", "unchanged"],
            remoteDirectories: ["Chapters/Sub", "Chapters", "unchanged"],
            caseClashes: [],
            foldsCase: true
        )
        XCTAssertEqual(pairs.map(\.old), ["chapters", "chapters/sub"])
        XCTAssertEqual(pairs.map(\.new), ["Chapters", "Chapters/Sub"])

        XCTAssertTrue(RemoteSync.detectFolderCaseRenames(
            previousDirectories: ["chapters"],
            remoteDirectories: ["Chapters"],
            caseClashes: [],
            foldsCase: false
        ).isEmpty)

        XCTAssertTrue(RemoteSync.detectFolderCaseRenames(
            previousDirectories: ["chapters"],
            remoteDirectories: ["Chapters"],
            caseClashes: ["chapters/"],
            foldsCase: true
        ).isEmpty)
    }

    func testFolderOnlyCaseRenamePullsCleanlyWithoutReintroducingOldCase() async throws {
        let fixture = try Fixture(foldsCase: true)
        defer { fixture.cleanup() }
        try put("a\n", "chapters/a.tex", in: fixture.remote)
        _ = try await fixture.sync.pull()

        try FileManager.default.removeItem(at: fixture.remote.appendingPathComponent("chapters"))
        try put("b\n", "Chapters/b.tex", in: fixture.remote)

        let report = try await fixture.sync.pull()
        XCTAssertEqual(report.downloaded, ["Chapters/b.tex"])
        XCTAssertEqual(report.conflicts, [])
        XCTAssertEqual(readText("Chapters/b.tex", in: fixture.mirror.root), "b\n")
        let topEntries = try FileManager.default.contentsOfDirectory(atPath: fixture.mirror.root.path)
        XCTAssertTrue(topEntries.contains("Chapters"), "Mirror should hold device case 'Chapters', got \(topEntries)")
        XCTAssertFalse(topEntries.contains("chapters"), "Old case 'chapters' should not remain, got \(topEntries)")
    }

    // MARK: - R15M-51: replacedOutputs + remote case-only rename & rebuild

    func testReplacedOutputsMigratesBeforePlanningOnCaseRename() async throws {
        let fixture = try Fixture(foldsCase: true)
        defer { fixture.cleanup() }
        try put("v1\n", "main.pdf", in: fixture.remote)
        _ = try await fixture.sync.pull()

        // Remote build updates main.pdf -> v2; fetch records replacedOutputs["main.pdf"] = (before: v1, placed: v2).
        try put("v2\n", "main.pdf", in: fixture.remote)
        _ = try await fixture.sync.fetch(["main.pdf"])

        // Failed local build rolls main.pdf back to v1.
        try put("v1\n", "main.pdf", in: fixture.mirror.root)

        // Remote renames main.pdf -> Main.pdf and rebuilds to v3.
        try FileManager.default.removeItem(at: fixture.remote.appendingPathComponent("main.pdf"))
        try put("v3\n", "Main.pdf", in: fixture.remote)

        // On case-sensitive Linux filesystems, hard-link Main.pdf to main.pdf in
        // the mirror so `isSameFile("main.pdf", "Main.pdf")` behaves like APFS.
        let mirrorOld = fixture.mirror.root.appendingPathComponent("main.pdf")
        let mirrorNew = fixture.mirror.root.appendingPathComponent("Main.pdf")
        if !FileManager.default.fileExists(atPath: mirrorNew.path) {
            XCTAssertEqual(link(mirrorOld.path, mirrorNew.path), 0)
        }

        let report = try await fixture.sync.pull()
        XCTAssertEqual(report.conflicts, [])
        XCTAssertEqual(report.downloaded, ["Main.pdf"])
        XCTAssertEqual(readText("Main.pdf", in: fixture.mirror.root), "v3\n")
    }

    // MARK: - R15M-52: validateSaveAs dotfiles, broken symlinks, and foldsCase == false NFC/NFD

    func testValidateSaveAsRejectsDotfilesBrokenSymlinksAndCaseSensitiveNFCNFD() async throws {
        let fixture = try Fixture(foldsCase: true)
        defer { fixture.cleanup() }
        try put("secret\n", ".hidden.tex", in: fixture.remote)
        try put("draft\n", ".drafts/a.tex", in: fixture.remote)
        try FileManager.default.createSymbolicLink(
            atPath: fixture.remote.appendingPathComponent("Broken.tex").path,
            withDestinationPath: "/nonexistent/pitex-r15-target"
        )
        _ = try await fixture.sync.pull()

        for colliding in [".Hidden.tex", ".Drafts/new.tex", "broken.tex"] {
            do {
                try await fixture.sync.validateSaveAs(colliding, byteCount: 16)
                XCTFail("Expected Save As clash rejection for \(colliding)")
            } catch SSHError.remote {}
        }

        // Case-sensitive volume (`foldsCase: false`) must still reject unpulled
        // NFC/NFD collisions while allowing distinct ASCII case.
        let csFixture = try Fixture(foldsCase: false)
        defer { csFixture.cleanup() }
        let nfc = "caf\u{00E9}.tex"
        let nfd = "cafe\u{0301}.tex"
        try put("nfc\n", nfc, in: csFixture.remote)

        do {
            try await csFixture.sync.validateSaveAs(nfd, byteCount: 16)
            XCTFail("Expected NFC/NFD collision rejection on foldsCase: false")
        } catch SSHError.remote {}

        let remoteIsCaseSensitive = !FileManager.default.fileExists(
            atPath: csFixture.remote.appendingPathComponent("CAF\u{00C9}.tex").path
        )
        if remoteIsCaseSensitive {
            try await csFixture.sync.validateSaveAs("CAF\u{00C9}.tex", byteCount: 16)
        }
    }

    // MARK: - R15M-53: Synced untouched file replaced by empty remote directory

    func testPullReplacesUntouchedFileWithEmptyRemoteDirectoryAndProtectsEditedFile() async throws {
        let fixture = try Fixture()
        defer { fixture.cleanup() }
        try put("original\n", "notes", in: fixture.remote)
        try put("keep\n", "edited", in: fixture.remote)
        _ = try await fixture.sync.pull()

        // Replace untouched `notes` with an empty directory on remote.
        try FileManager.default.removeItem(at: fixture.remote.appendingPathComponent("notes"))
        try FileManager.default.createDirectory(at: fixture.remote.appendingPathComponent("notes"), withIntermediateDirectories: true)

        let report = try await fixture.sync.pull()
        XCTAssertTrue(report.deleted.contains("notes"))
        XCTAssertTrue(report.createdDirectories.contains("notes"))
        var isDir: ObjCBool = false
        XCTAssertTrue(FileManager.default.fileExists(atPath: fixture.mirror.root.appendingPathComponent("notes").path, isDirectory: &isDir))
        XCTAssertTrue(isDir.boolValue)

        // Locally edited file `edited` must NOT be deleted when replaced by an empty remote directory.
        try put("local edit\n", "edited", in: fixture.mirror.root)
        try FileManager.default.removeItem(at: fixture.remote.appendingPathComponent("edited"))
        try FileManager.default.createDirectory(at: fixture.remote.appendingPathComponent("edited"), withIntermediateDirectories: true)

        do {
            _ = try await fixture.sync.pull()
            XCTFail("Pull must fail rather than delete a locally edited file blocked by an empty remote directory")
        } catch SSHError.remote {}
        XCTAssertEqual(readText("edited", in: fixture.mirror.root), "local edit\n")
    }

    // MARK: - R15M-54: pull() includes remoteDirectories in caseClashes

    func testPullIncludesEmptyRemoteDirectoriesInCaseClashes() async throws {
        // Pure rule check runs on every host (including case-insensitive APFS).
        let ruleClashes = RemoteSyncRules.caseClashes(
            ["main.tex", "notes", "Notes/", "Drafts/", "drafts/"],
            foldsCase: true
        )
        XCTAssertTrue(RemoteSyncRules.isCaseClash("notes", ruleClashes, foldsCase: true))
        XCTAssertTrue(RemoteSyncRules.isCaseClash("Notes/", ruleClashes, foldsCase: true))
        XCTAssertTrue(RemoteSyncRules.isCaseClash("Drafts/", ruleClashes, foldsCase: true))
        XCTAssertTrue(RemoteSyncRules.isCaseClash("drafts/", ruleClashes, foldsCase: true))
        XCTAssertFalse(RemoteSyncRules.isCaseClash("main.tex", ruleClashes, foldsCase: true))

        let fixture = try Fixture(foldsCase: true)
        defer { fixture.cleanup() }
        try put("doc\n", "main.tex", in: fixture.remote)
        try put("file\n", "notes", in: fixture.remote)
        // Skip before creating colliding directory names on case-insensitive APFS,
        // where creating `Notes/` beside file `notes` throws EEXIST.
        try XCTSkipIf(
            FileManager.default.fileExists(atPath: fixture.remote.appendingPathComponent("Notes").path),
            "Host filesystem cannot hold distinct-case remote entries"
        )
        try FileManager.default.createDirectory(at: fixture.remote.appendingPathComponent("Notes"), withIntermediateDirectories: true)
        try FileManager.default.createDirectory(at: fixture.remote.appendingPathComponent("Drafts"), withIntermediateDirectories: true)
        try FileManager.default.createDirectory(at: fixture.remote.appendingPathComponent("drafts"), withIntermediateDirectories: true)

        let remoteEntries = try FileManager.default.contentsOfDirectory(atPath: fixture.remote.path)
        try XCTSkipUnless(remoteEntries.contains("Drafts") && remoteEntries.contains("drafts") && remoteEntries.contains("Notes") && remoteEntries.contains("notes"),
                          "Host filesystem cannot hold distinct-case remote entries")

        let report = try await fixture.sync.pull()
        XCTAssertEqual(report.downloaded, ["main.tex"])
        XCTAssertEqual(report.caseClashes, ["Drafts", "Notes", "drafts", "notes"])
    }

    // MARK: - R15M-55: fetch() fails on unreadable output even when another optional output is absent

    func testFetchFailsOnUnreadableOutputWhenAnotherOptionalOutputIsAbsent() async throws {
        try XCTSkipIf(getuid() == 0, "root ignores file permissions")
        let fixture = try Fixture()
        defer { fixture.cleanup() }
        try put("%PDF\n", "main.pdf", in: fixture.remote)
        try put("synctex\n", "main.synctex.gz", in: fixture.remote)
        let unreadable = fixture.remote.appendingPathComponent("main.synctex.gz")
        try FileManager.default.setAttributes([.posixPermissions: 0o000], ofItemAtPath: unreadable.path)
        defer { try? FileManager.default.setAttributes([.posixPermissions: 0o644], ofItemAtPath: unreadable.path) }

        do {
            _ = try await fixture.sync.fetch(["main.pdf", "main.synctex.gz", "absent.log"])
            XCTFail("fetch() must fail when an existing requested file is unreadable, even if another optional file is absent")
        } catch SSHError.remote {}

        // When all requested optional files are genuinely absent, fetch() returns empty without error.
        let empty = try await fixture.sync.fetch(["absent1.aux", "absent2.log"])
        XCTAssertTrue(empty.isEmpty)
    }

    // MARK: - R15M-56: caseClashes / isCaseClash preserves case when foldsCase == false

    func testCaseClashesPreservesCaseWhenFoldsCaseIsFalse() async throws {
        let nfc = "caf\u{00E9}.tex"
        let nfd = "cafe\u{0301}.tex"
        let upper = "CAF\u{00C9}.tex"
        let clashes = RemoteSyncRules.caseClashes([nfc, nfd, upper], foldsCase: false)
        XCTAssertTrue(RemoteSyncRules.isCaseClash(nfc, clashes, foldsCase: false))
        XCTAssertTrue(RemoteSyncRules.isCaseClash(nfd, clashes, foldsCase: false))
        XCTAssertFalse(RemoteSyncRules.isCaseClash(upper, clashes, foldsCase: false))

        let fixture = try Fixture(foldsCase: false)
        defer { fixture.cleanup() }
        try put("doc\n", "main.tex", in: fixture.remote)
        try put("nfc\n", nfc, in: fixture.remote)
        try put("nfd\n", nfd, in: fixture.remote)
        try put("upper\n", upper, in: fixture.remote)
        let remoteEntries = try FileManager.default.contentsOfDirectory(atPath: fixture.remote.path)
        try XCTSkipUnless(remoteEntries.count == 4, "Host filesystem collapsed NFC/NFD or case")

        let report = try await fixture.sync.pull()
        XCTAssertEqual(report.downloaded.sorted(), [upper, "main.tex"].sorted())
        XCTAssertEqual(report.caseClashes, [nfc])
        XCTAssertEqual(readText(upper, in: fixture.mirror.root), "upper\n")
    }

    // MARK: - R15M-58: ProcessPipe watchdog cancelled on clean exit during drainLimit

    func testProcessPipeWatchdogDoesNotFireAfterCleanExitDuringDrain() async throws {
        #if os(Linux)
        // On Linux, corelibs-foundation delays terminationHandler until grandchildren close sockets;
        // verify fast clean exit with short timeout does not spuriously time out.
        let result = try await ProcessPipe.run(
            executable: URL(fileURLWithPath: "/bin/sh"),
            arguments: ["-c", "printf ok"],
            input: nil,
            outputFile: nil,
            timeout: 0.3
        )
        XCTAssertEqual(result.status, 0)
        XCTAssertEqual(result.standardOutput, Data("ok".utf8))
        #else
        // Child exits 0 immediately while backgrounded descendant holds stdout open past timeout (0.4s < drainLimit 2s).
        let result = try await ProcessPipe.run(
            executable: URL(fileURLWithPath: "/bin/sh"),
            arguments: ["-c", "sleep 3 & printf ok"],
            input: nil,
            outputFile: nil,
            timeout: 0.4
        )
        XCTAssertEqual(result.status, 0)
        XCTAssertEqual(result.standardOutput, Data("ok".utf8))
        #endif
    }

    // MARK: - R15M-59: knownDeviceDirs committed only in commitLocally

    func testFailedPullDoesNotOrphanDeletedEmptyDirectory() async throws {
        let marker = FileManager.default.temporaryDirectory.appendingPathComponent("pitex-r15-fail-once-\(UUID().uuidString)")
        defer { try? FileManager.default.removeItem(at: marker) }
        let fixture = try Fixture(sshBody: { _, home in
            """
            #!/bin/sh
            export HOME=\(SSHClient.quote(home.path)) SHELL=/bin/bash GIT_CONFIG_NOSYSTEM=1
            unset GIT_SSH GIT_SSH_COMMAND GIT_SSH_VARIANT GIT_CONFIG_GLOBAL
            for argument do command=$argument; done
            case "$command" in
              *"tar -cf - --null -T -"*)
                if [ -f \(SSHClient.quote(marker.path)) ]; then
                  rm -f \(SSHClient.quote(marker.path))
                  echo "simulated transfer drop" >&2
                  exit 255
                fi
                ;;
            esac
            exec /bin/sh -c "exec $command"
            """
        })
        defer { fixture.cleanup() }

        try put("v1\n", "main.tex", in: fixture.remote)
        try FileManager.default.createDirectory(at: fixture.remote.appendingPathComponent("old_empty"), withIntermediateDirectories: true)
        _ = try await fixture.sync.pull()
        XCTAssertTrue(FileManager.default.fileExists(atPath: fixture.mirror.root.appendingPathComponent("old_empty").path))

        // Delete old_empty and modify main.tex on remote; fail the first pull during download.
        try FileManager.default.removeItem(at: fixture.remote.appendingPathComponent("old_empty"))
        try put("v2\n", "main.tex", in: fixture.remote)
        try Data().write(to: marker)

        do {
            _ = try await fixture.sync.pull()
            XCTFail("Expected simulated download failure")
        } catch SSHError.connection {}

        // Retry pull succeeds and removes the deleted empty directory.
        let retry = try await fixture.sync.pull()
        XCTAssertEqual(retry.downloaded, ["main.tex"])
        XCTAssertEqual(retry.removedDirectories, ["old_empty"])
        XCTAssertFalse(FileManager.default.fileExists(atPath: fixture.mirror.root.appendingPathComponent("old_empty").path))
    }

    // MARK: - R16M-02: a local file that cannot be read is no free place for a download

    func testPullKeepsAnUnreadableLocalFileAsAConflict() async throws {
        try XCTSkipIf(getuid() == 0, "root ignores file permissions")
        let fixture = try Fixture()
        defer { fixture.cleanup() }
        try put("doc\n", "main.tex", in: fixture.remote)
        _ = try await fixture.sync.pull()

        try put("unpublished draft\n", "draft.tex", in: fixture.mirror.root)
        let draft = fixture.mirror.root.appendingPathComponent("draft.tex")
        try FileManager.default.setAttributes([.posixPermissions: 0o000], ofItemAtPath: draft.path)
        try put("from device\n", "draft.tex", in: fixture.remote)

        let report = try await fixture.sync.pull()
        try FileManager.default.setAttributes([.posixPermissions: 0o600], ofItemAtPath: draft.path)
        XCTAssertEqual(report.downloaded, [])
        XCTAssertEqual(report.conflicts, ["draft.tex"])
        XCTAssertEqual(readText("draft.tex", in: fixture.mirror.root), "unpublished draft\n")
    }

    // MARK: - R16M-08: a source map the build no longer writes leaves the mirror with the new PDF

    func testFetchDropsASourceMapTheDeviceNoLongerHas() async throws {
        let fixture = try Fixture()
        defer { fixture.cleanup() }
        for name in ["main.pdf", "main.synctex.gz", "main.log"] { try put("old\n", name, in: fixture.remote) }
        _ = try await fixture.sync.pull()

        try put("new\n", "main.pdf", in: fixture.remote)
        for name in ["main.synctex.gz", "main.log"] {
            try FileManager.default.removeItem(at: fixture.remote.appendingPathComponent(name))
        }
        let fetched = try await fixture.sync.fetch(["main.pdf", "main.synctex.gz", "main.synctex", "main.log"])
        XCTAssertEqual(Array(fetched.keys), ["main.pdf"])
        XCTAssertEqual(readText("main.pdf", in: fixture.mirror.root), "new\n")
        XCTAssertNil(readText("main.synctex.gz", in: fixture.mirror.root))
        XCTAssertEqual(readText("main.log", in: fixture.mirror.root), "old\n", "only source maps are dropped")

        // A failed build's rollback puts the old map back here: it must not travel to the device.
        try put("old\n", "main.synctex.gz", in: fixture.mirror.root)
        let pushed = try await fixture.sync.push()
        XCTAssertEqual(pushed.uploaded, [])
        XCTAssertEqual(pushed.conflicts, [])
        XCTAssertNil(readText("main.synctex.gz", in: fixture.remote))
    }

    /// R17M-12: `fetch` removed the map here, so one the device makes later is no conflict.
    func testPullTakesASourceMapTheDeviceMakesAgain() async throws {
        let fixture = try Fixture()
        defer { fixture.cleanup() }
        for name in ["main.pdf", "main.synctex.gz", "ch.tex"] { try put("old\n", name, in: fixture.remote) }
        _ = try await fixture.sync.pull()
        try FileManager.default.removeItem(at: fixture.remote.appendingPathComponent("main.synctex.gz"))
        _ = try await fixture.sync.fetch(["main.pdf", "main.synctex.gz"])

        try put("new\n", "main.synctex.gz", in: fixture.remote)
        // A source deleted here and changed there still is one.
        try FileManager.default.removeItem(at: fixture.mirror.root.appendingPathComponent("ch.tex"))
        try put("new\n", "ch.tex", in: fixture.remote)
        let report = try await fixture.sync.pull()
        XCTAssertEqual(report.conflicts, ["ch.tex"])
        XCTAssertEqual(readText("main.synctex.gz", in: fixture.mirror.root), "new\n")
    }

    /// R17M-14: a link made here is kept when the device gets a file of its name; either answer settles it.
    func testPullReportsADeviceFileOverALocalLink() async throws {
        for keep in [true, false] {
            let fixture = try Fixture()
            defer { fixture.cleanup() }
            try put("text\n", "main.tex", in: fixture.remote)
            _ = try await fixture.sync.pull()
            let link = fixture.mirror.root.appendingPathComponent("alias.tex")
            try FileManager.default.createSymbolicLink(atPath: link.path, withDestinationPath: "main.tex")
            try put("device\n", "alias.tex", in: fixture.remote)
            func target() -> String? { try? FileManager.default.destinationOfSymbolicLink(atPath: link.path) }
            let report = try await fixture.sync.pull()
            XCTAssertEqual(report.conflicts, ["alias.tex"])
            XCTAssertEqual(target(), "main.tex")

            let left = keep ? try await fixture.sync.acceptLocalConflict("alias.tex") : try await fixture.sync.resolve("alias.tex", keepLocal: false)
            XCTAssertEqual(left, [])
            let next = try await fixture.sync.pull()
            XCTAssertEqual(next.conflicts, [])
            XCTAssertEqual(target(), keep ? "main.tex" : nil)
            XCTAssertEqual(readText("alias.tex", in: fixture.mirror.root), keep ? "text\n" : "device\n")
        }
    }

    /// R17M-13: a duplicate made on the device can be newer than the mirror's; the pull that
    /// `duplicateWorkspaceItems` runs next brings that text without a conflict.
    func testPullAfterADuplicateBringsTheDevicesText() async throws {
        let fixture = try Fixture()
        defer { fixture.cleanup() }
        try put("old\n", "main.tex", in: fixture.remote)
        _ = try await fixture.sync.pull()
        try put("newer on the device\n", "main.tex", in: fixture.remote)
        try await fixture.sync.duplicateRemoteItem(from: "main.tex", to: "main copy.tex")
        let report = try await fixture.sync.pull()
        XCTAssertEqual(report.conflicts, [])
        for name in ["main.tex", "main copy.tex"] {
            XCTAssertEqual(readText(name, in: fixture.mirror.root), "newer on the device\n", name)
        }
    }

    // MARK: - R16M-09: a synced folder replaced by a file

    func testPullReplacesAnUntouchedFolderWithADeviceFileAndProtectsLocalWork() async throws {
        let fixture = try Fixture()
        defer { fixture.cleanup() }
        try put("a\n", "nested/sub/a.tex", in: fixture.remote)
        try put("b\n", "nested/b.tex", in: fixture.remote)
        try FileManager.default.createDirectory(at: fixture.remote.appendingPathComponent("empty"), withIntermediateDirectories: true)
        _ = try await fixture.sync.pull()

        for name in ["nested", "empty"] {
            try FileManager.default.removeItem(at: fixture.remote.appendingPathComponent(name))
            try put("file now\n", name, in: fixture.remote)
        }
        let report = try await fixture.sync.pull()
        XCTAssertEqual(report.downloaded.sorted(), ["empty", "nested"])
        XCTAssertEqual(report.conflicts, [])
        for name in ["nested", "empty"] { XCTAssertEqual(readText(name, in: fixture.mirror.root), "file now\n") }
        let again = try await fixture.sync.pull()
        XCTAssertEqual(again.downloaded, [])

        // An edited file, or one that only this Mac has, keeps its folder.
        for (folder, mine) in [("edited", "edited/c.tex"), ("mixed", "mixed/mine.tex")] {
            try put("c\n", folder + "/c.tex", in: fixture.remote)
            _ = try await fixture.sync.pull()
            try put("local work\n", mine, in: fixture.mirror.root)
            try FileManager.default.removeItem(at: fixture.remote.appendingPathComponent(folder))
            try put("file now\n", folder, in: fixture.remote)
            do {
                _ = try await fixture.sync.pull()
                XCTFail("\(folder) holds local work, so the pull must report it")
            } catch SSHError.remote {}
            XCTAssertEqual(readText(mine, in: fixture.mirror.root), "local work\n")
            try FileManager.default.removeItem(at: fixture.remote.appendingPathComponent(folder))
            try FileManager.default.removeItem(at: fixture.mirror.root.appendingPathComponent(folder))
            _ = try? await fixture.sync.pull()
        }
    }
}
