import Foundation
@testable import RemoteCore
import XCTest
#if canImport(Darwin)
import Darwin
#elseif canImport(Glibc)
import Glibc
#endif

final class RemoteRound6RegressionTests: XCTestCase {
    private struct Fixture {
        let base: URL
        let remote: URL
        let store: URL
        let mirror: RemoteMirror
        let sync: RemoteSync
        let offlineFlag: URL

        init() throws {
            let fm = FileManager.default
            base = fm.temporaryDirectory.appendingPathComponent("pitex-r6-\(UUID().uuidString)")
            remote = base.appendingPathComponent("remote", isDirectory: true)
            store = base.appendingPathComponent("store", isDirectory: true)
            offlineFlag = base.appendingPathComponent("offline")
            try fm.createDirectory(at: remote, withIntermediateDirectories: true)
            try fm.createDirectory(at: store, withIntermediateDirectories: true)

            let ssh = base.appendingPathComponent("fake-ssh.sh")
            let script = """
            #!/bin/sh
            if [ -f "\(offlineFlag.path)" ]; then
                echo "ssh: connect to host fixture port 22: Operation timed out" >&2
                exit 255
            fi
            while [ "$#" -gt 0 ]; do
                if [ "$1" = "--" ]; then shift; shift; break; fi
                shift
            done
            eval exec "$1"
            """
            try script.write(to: ssh, atomically: true, encoding: .utf8)
            try fm.setAttributes([.posixPermissions: 0o755], ofItemAtPath: ssh.path)

            let connection = SSHConnection(name: "fixture", destination: "fixture")
            let project = RemoteProject(connection: connection, remoteRoot: remote.path)
            mirror = try RemoteMirror.prepare(for: project, store: store)
            let client = SSHClient(connection: connection, sshExecutable: ssh, controlDirectory: nil)
            sync = RemoteSync(mirror: mirror, client: client)
        }

        func cleanup() {
            try? FileManager.default.removeItem(at: base)
        }
    }

    private func put(_ text: String, _ relativePath: String, in root: URL) throws {
        let url = root.appendingPathComponent(relativePath)
        try FileManager.default.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
        try text.write(to: url, atomically: true, encoding: .utf8)
    }

    private func readText(_ relativePath: String, in root: URL) -> String? {
        try? String(contentsOf: root.appendingPathComponent(relativePath), encoding: .utf8)
    }

    /// R6M-21: Build > Clean while the SSH device is unreachable still drops
    /// baselines for outputs already removed locally, so the next rebuild pulls
    /// cleanly without sync conflicts.
    func testCleanOfflineDropsLocalGoneBaselinesSoNextRebuildPullsCleanly() async throws {
        let fixture = try Fixture()
        defer { fixture.cleanup() }
        try put("main", "main.tex", in: fixture.remote)
        try put("aux1", "chapters/ch1.aux", in: fixture.remote)
        try put("gls1", "main.gls", in: fixture.remote)
        _ = try await fixture.sync.pull()

        try FileManager.default.removeItem(at: fixture.mirror.root.appendingPathComponent("chapters/ch1.aux"))
        try FileManager.default.removeItem(at: fixture.mirror.root.appendingPathComponent("main.gls"))
        try Data().write(to: fixture.offlineFlag)
        do {
            _ = try await fixture.sync.removeBuildOutputs(["chapters/ch1.aux", "main.gls"])
            XCTFail("expected offline SSH failure")
        } catch {}

        try FileManager.default.removeItem(at: fixture.offlineFlag)
        try put("aux2", "chapters/ch1.aux", in: fixture.remote)
        try put("gls2", "main.gls", in: fixture.remote)
        let pulled = try await fixture.sync.pull()
        XCTAssertEqual(pulled.conflicts, [])
        XCTAssertEqual(Set(pulled.downloaded), ["chapters/ch1.aux", "main.gls"])
    }

    /// R6M-22: When a multi-file uploadAddedFiles batch partially fails, files
    /// already stored on the device are not recorded in the manifest, so after
    /// local rollback the next pull downloads them back into the mirror.
    func testPartlyRefusedUploadAddedFilesDoesNotRecordStoredEntriesInManifest() async throws {
        let fixture = try Fixture()
        defer { fixture.cleanup() }
        try put("main", "main.tex", in: fixture.remote)
        _ = try await fixture.sync.pull()

        try put("device-b", "figs/b.png", in: fixture.remote)
        try put("dropped-a", "figs/a.png", in: fixture.mirror.root)
        try put("dropped-b", "figs/b.png", in: fixture.mirror.root)
        do {
            try await fixture.sync.uploadAddedFiles(["figs/a.png", "figs/b.png"], overwritePaths: ["figs/b.png"])
            XCTFail("expected conflict for figs/b.png")
        } catch {}

        try FileManager.default.removeItem(at: fixture.mirror.root.appendingPathComponent("figs/a.png"))
        try FileManager.default.removeItem(at: fixture.mirror.root.appendingPathComponent("figs/b.png"))

        let pulled = try await fixture.sync.pull()
        XCTAssertEqual(Set(pulled.downloaded), ["figs/a.png", "figs/b.png"])
        XCTAssertEqual(readText("figs/a.png", in: fixture.mirror.root), "dropped-a")
    }

    /// R6M-42: A single unreadable file on the device is skipped instead of
    /// failing the whole pull.
    func testUnreadableDeviceFileDoesNotFailPull() async throws {
        try XCTSkipIf(getuid() == 0, "root ignores file permissions")
        let fixture = try Fixture()
        defer { fixture.cleanup() }
        try put("main", "main.tex", in: fixture.remote)
        try put("secret", "notes/private.txt", in: fixture.remote)
        let privateURL = fixture.remote.appendingPathComponent("notes/private.txt")
        try FileManager.default.setAttributes([.posixPermissions: 0o000], ofItemAtPath: privateURL.path)
        defer { try? FileManager.default.setAttributes([.posixPermissions: 0o600], ofItemAtPath: privateURL.path) }

        let pulled = try await fixture.sync.pull()
        XCTAssertEqual(pulled.downloaded, ["main.tex"])
        XCTAssertEqual(readText("main.tex", in: fixture.mirror.root), "main")
    }

    /// R6M-43: When a synced file on the device is replaced by a folder of the
    /// same name, pull removes the untouched local file and downloads the new
    /// folder's contents cleanly.
    func testDeviceFileReplacedByFolderPullsCleanly() async throws {
        let fixture = try Fixture()
        defer { fixture.cleanup() }
        try put("main v1", "main.tex", in: fixture.remote)
        try put("old-file", "figs", in: fixture.remote)
        _ = try await fixture.sync.pull()

        try FileManager.default.removeItem(at: fixture.remote.appendingPathComponent("figs"))
        try put("plot1", "figs/plot.txt", in: fixture.remote)
        try put("main v2", "main.tex", in: fixture.remote)

        let pulled = try await fixture.sync.pull()
        XCTAssertEqual(pulled.conflicts, [])
        XCTAssertEqual(readText("figs/plot.txt", in: fixture.mirror.root), "plot1")
    }

    /// R6M-44: A device symlink fails upload cleanly without wedging conflicts
    /// on push or subsequent pull.
    func testDeviceSymlinkDoesNotWedgeConflictsOnPushOrPull() async throws {
        let fixture = try Fixture()
        defer { fixture.cleanup() }
        try put("main", "main.tex", in: fixture.remote)
        try put("bib1", "refs.bib", in: fixture.remote)
        _ = try await fixture.sync.pull()

        let shared = fixture.base.appendingPathComponent("shared.bib")
        try "shared-bib".write(to: shared, atomically: true, encoding: .utf8)
        try FileManager.default.removeItem(at: fixture.remote.appendingPathComponent("refs.bib"))
        try FileManager.default.createSymbolicLink(
            at: fixture.remote.appendingPathComponent("refs.bib"),
            withDestinationURL: shared
        )

        try put("bib2", "refs.bib", in: fixture.mirror.root)
        do {
            _ = try await fixture.sync.push()
            XCTFail("pushing over a device symlink must fail")
        } catch {}

        let pulled = try await fixture.sync.pull()
        XCTAssertEqual(pulled.conflicts, [])
    }

    /// R6M-71: Replace-by-move refuses to overwrite an unreadable device file
    /// whose hash cannot be verified.
    func testMoveOverwriteRefusesUnreadableDeviceDestination() async throws {
        try XCTSkipIf(getuid() == 0, "root ignores file permissions")
        let fixture = try Fixture()
        defer { fixture.cleanup() }
        try put("old-a", "a.tex", in: fixture.remote)
        try put("sub-a", "sub/a.tex", in: fixture.remote)
        _ = try await fixture.sync.pull()

        try put("DEVICE NEWER", "a.tex", in: fixture.remote)
        let dest = fixture.remote.appendingPathComponent("a.tex")
        try FileManager.default.setAttributes([.posixPermissions: 0o000], ofItemAtPath: dest.path)
        defer { try? FileManager.default.setAttributes([.posixPermissions: 0o600], ofItemAtPath: dest.path) }

        do {
            try await fixture.sync.moveRemoteItem(from: "sub/a.tex", to: "a.tex", overwrite: true)
            XCTFail("overwrite must refuse unreadable destination")
        } catch {}

        try FileManager.default.setAttributes([.posixPermissions: 0o600], ofItemAtPath: dest.path)
        XCTAssertEqual(readText("a.tex", in: fixture.remote), "DEVICE NEWER")
    }

    /// R6M-102: Uploading a file preserves the existing device file's POSIX
    /// permission bits (e.g. group-writable 0664).
    func testUploadPreservesDeviceFilePermissions() async throws {
        let fixture = try Fixture()
        defer { fixture.cleanup() }
        try put("v1", "shared.tex", in: fixture.remote)
        let remoteURL = fixture.remote.appendingPathComponent("shared.tex")
        try FileManager.default.setAttributes([.posixPermissions: 0o664], ofItemAtPath: remoteURL.path)
        _ = try await fixture.sync.pull()

        try put("v2", "shared.tex", in: fixture.mirror.root)
        let mirrorURL = fixture.mirror.root.appendingPathComponent("shared.tex")
        try FileManager.default.setAttributes([.posixPermissions: 0o644], ofItemAtPath: mirrorURL.path)

        let pushed = try await fixture.sync.push()
        XCTAssertEqual(pushed.uploaded, ["shared.tex"])
        let mode = (try FileManager.default.attributesOfItem(atPath: remoteURL.path)[.posixPermissions] as? NSNumber)?.intValue
        XCTAssertEqual(mode, 0o664)
    }

    /// R6BM-01: Taking a remote deletion refuses to recursively erase a local
    /// folder that replaced the deleted file.
    func testTakeRemoteDeletionRefusesToEraseReplacementFolder() async throws {
        let fixture = try Fixture()
        defer { fixture.cleanup() }
        try put("ch1", "chapter.tex", in: fixture.remote)
        _ = try await fixture.sync.pull()

        try FileManager.default.removeItem(at: fixture.remote.appendingPathComponent("chapter.tex"))
        try FileManager.default.removeItem(at: fixture.mirror.root.appendingPathComponent("chapter.tex"))
        try put("draft", "chapter.tex/draft.tex", in: fixture.mirror.root)

        let pulled = try await fixture.sync.pull()
        XCTAssertEqual(pulled.conflicts, ["chapter.tex"])
        do {
            _ = try await fixture.sync.resolve("chapter.tex", keepLocal: false)
            XCTFail("Take Remote must refuse to erase a replacement folder")
        } catch {}
        XCTAssertEqual(readText("chapter.tex/draft.tex", in: fixture.mirror.root), "draft")
    }

    /// R6BM-11: A device FIFO does not block pull or push, and command timeouts
    /// terminate hung remote commands.
    func testDeviceFIFODoesNotStallPullOrPushAndCommandTimeoutBoundsHangs() async throws {
        let fixture = try Fixture()
        defer { fixture.cleanup() }
        try put("ch1", "chapter.tex", in: fixture.remote)
        _ = try await fixture.sync.pull()

        let remoteURL = fixture.remote.appendingPathComponent("chapter.tex")
        try FileManager.default.removeItem(at: remoteURL)
        XCTAssertEqual(mkfifo(remoteURL.path, 0o644), 0)

        let pullStart = ContinuousClock.now
        let pulled = try await fixture.sync.pull()
        XCTAssertLessThan(pullStart.duration(to: .now), .seconds(2))
        XCTAssertEqual(pulled.deleted, [])

        try put("local edit", "chapter.tex", in: fixture.mirror.root)
        let pushStart = ContinuousClock.now
        do {
            _ = try await fixture.sync.push()
            XCTFail("push over a device FIFO must fail")
        } catch {}
        XCTAssertLessThan(pushStart.duration(to: .now), .seconds(2))

        let timeoutStart = ContinuousClock.now
        do {
            _ = try await fixture.sync.client.run("exec /bin/sleep 30", timeout: 0.3)
            XCTFail("expected command timeout")
        } catch {}
        XCTAssertLessThan(timeoutStart.duration(to: .now), .seconds(3))
    }

    /// R6BM-12: When a mirror folder is spelled in NFD while the byte-sensitive
    /// device holds NFC, edits, new siblings, and conflict resolution target
    /// the original NFC device folder instead of splitting into two folders.
    func testNormalizedMirrorFolderTranslatesToExactDeviceSpelling() async throws {
        let fixture = try Fixture()
        defer { fixture.cleanup() }
        let nfc = "장"
        let nfd = nfc.decomposedStringWithCanonicalMapping
        try XCTSkipIf(Array(nfc.utf8) == Array(nfd.utf8), "NFC and NFD must differ")

        try put("chapter v1\n", "\(nfc)/one.tex", in: fixture.remote)
        _ = try await fixture.sync.pull()

        try FileManager.default.moveItem(
            at: fixture.mirror.root.appendingPathComponent(nfc),
            to: fixture.mirror.root.appendingPathComponent(nfd)
        )
        try put("chapter v2\n", "\(nfd)/one.tex", in: fixture.mirror.root)
        try put("sibling\n", "\(nfd)/two.tex", in: fixture.mirror.root)

        let pushed = try await fixture.sync.push()
        XCTAssertEqual(pushed.conflicts, [])
        let remoteEntries = try FileManager.default.contentsOfDirectory(atPath: fixture.remote.path)
        XCTAssertEqual(remoteEntries, [nfc])
        XCTAssertEqual(readText("\(nfc)/one.tex", in: fixture.remote), "chapter v2\n")
        XCTAssertEqual(readText("\(nfc)/two.tex", in: fixture.remote), "sibling\n")

        try put("device v3\n", "\(nfc)/one.tex", in: fixture.remote)
        try put("local v3\n", "\(nfd)/one.tex", in: fixture.mirror.root)
        let clash = try await fixture.sync.pull()
        XCTAssertEqual(clash.conflicts.count, 1)
        let remaining = try await fixture.sync.resolve("\(nfd)/one.tex", keepLocal: false)
        XCTAssertEqual(remaining, [])
        XCTAssertEqual(readText("\(nfd)/one.tex", in: fixture.mirror.root), "device v3\n")
    }

    /// R6BM-57: Oversized drops (>= 50 MB) are rejected before upload, and
    /// streaming SHA-256 matches one-shot hashing across block boundaries.
    func testOversizedDropRejectedBeforeUploadAndStreamingSHA256Matches() async throws {
        let fixture = try Fixture()
        defer { fixture.cleanup() }
        try put("main", "main.tex", in: fixture.remote)
        _ = try await fixture.sync.pull()

        let bigURL = fixture.mirror.root.appendingPathComponent("big.bin")
        let fd = open(bigURL.path, O_CREAT | O_WRONLY | O_TRUNC, 0o644)
        XCTAssertGreaterThanOrEqual(fd, 0)
        XCTAssertEqual(ftruncate(fd, off_t(RemoteSyncRules.maximumFileSize)), 0)
        close(fd)

        do {
            try await fixture.sync.uploadAddedFiles(["big.bin"])
            XCTFail("oversized drop must be rejected")
        } catch {}
        XCTAssertFalse(FileManager.default.fileExists(atPath: fixture.remote.appendingPathComponent("big.bin").path))

        for size in [0, 55, 56, 64, 65_536, 131_079] {
            let data = Data((0..<size).map { UInt8(($0 * 31 + 7) & 0xff) })
            let file = fixture.base.appendingPathComponent("sha-\(size).bin")
            try data.write(to: file)
            XCTAssertEqual(SHA256.hex(ofFile: file), SHA256.hex(data), "size \(size)")
        }
    }
}
