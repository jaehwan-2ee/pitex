import Foundation
@testable import RemoteCore
import XCTest

final class RemoteRound21RegressionTests: XCTestCase {
    private var base: URL!
    private var device: URL!
    private var mirror: RemoteMirror!
    private var client: SSHClient!
    private var sync: RemoteSync!
    /// While this file exists each upload fails: `before` it reaches the device, `cut` in the middle, on a
    /// `full` disk, or `after` the device stored it but before it can say so.
    private var broken: URL { base.appendingPathComponent("broken") }

    override func setUpWithError() throws {
        let fm = FileManager.default
        base = fm.temporaryDirectory.appendingPathComponent("pitex-r21-\(UUID().uuidString)")
        device = base.appendingPathComponent("device", isDirectory: true)
        try fm.createDirectory(at: device, withIntermediateDirectories: true)
        let ssh = base.appendingPathComponent("ssh")
        try """
        #!/bin/sh
        for argument do command=$argument; done
        case $command in *pitex-upload.lock*) case $(cat "\(broken.path)" 2>/dev/null) in
          before) exit 255 ;;
          cut) head -c 700 | /bin/sh -c "$command" >/dev/null 2>&1; exit 255 ;;
          full) echo "No space left on device" >&2; exit 5 ;;
          after) /bin/sh -c "$command" >/dev/null; exit 255 ;;
        esac ;; esac
        exec /bin/sh -c "$command"
        """.write(to: ssh, atomically: true, encoding: .utf8)
        try fm.setAttributes([.posixPermissions: 0o755], ofItemAtPath: ssh.path)
        let connection = SSHConnection(name: "device", destination: "device")
        client = SSHClient(connection: connection, sshExecutable: ssh, controlDirectory: nil)
        mirror = try RemoteMirror.prepare(
            for: RemoteProject(connection: connection, remoteRoot: device.path),
            store: base.appendingPathComponent("store", isDirectory: true))
        sync = RemoteSync(mirror: mirror, client: client)
    }

    override func tearDown() {
        try? FileManager.default.removeItem(at: base)
    }

    private func put(_ files: [String: String], in root: URL) throws {
        for (path, text) in files {
            let url = root.appendingPathComponent(path)
            try FileManager.default.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
            try text.write(to: url, atomically: true, encoding: .utf8)
        }
    }

    private func text(_ path: String, in root: URL) -> String? {
        try? String(contentsOf: root.appendingPathComponent(path), encoding: .utf8)
    }

    // MARK: - R21D-01

    /// Lists `entries` and counts the skips. On Darwin one after anything but a folder leaves out the
    /// contents of the folder listed next, which no enumerator does on Linux.
    private final class Enumerator: FileManager.DirectoryEnumerator {
        var entries: [URL]
        var skipped: [String] = []
        private var last: URL?
        init(_ entries: [URL]) { self.entries = entries; super.init() }
        override func nextObject() -> Any? {
            last = entries.isEmpty ? nil : entries.removeFirst()
            return last
        }
        override func skipDescendants() { if let last { skipped.append(last.lastPathComponent) } }
    }

    func testR21D01OnlyAFolderIsSkipped() throws {
        let fm = FileManager.default
        try put([".DS_Store": "finder", "node_modules/x.js": "x", "chapters/one.tex": "one"], in: base)
        try fm.createSymbolicLink(at: base.appendingPathComponent("link"), withDestinationURL: base.appendingPathComponent("chapters"))
        let entries = Enumerator([".DS_Store", "link", "gone", "node_modules"].map(base.appendingPathComponent))
        while let url = entries.nextObject() as? URL { entries.skipDescendants(of: url) }
        XCTAssertEqual(entries.skipped, ["node_modules"])
    }

    func testR21D01FinderFilesAndLinksHideNoFolderFromPush() async throws {
        let fm = FileManager.default
        // Whatever the order of the listing, some chapter folder follows a Finder file or a link.
        let folders = ["", "a/", "b/", "c/"]
        let chapters = folders.flatMap { folder in (1...3).map { "\(folder)part\($0)/one.tex" } }
        try put(Dictionary(uniqueKeysWithValues: chapters.map { ($0, "old") }), in: device)
        _ = try await sync.pull()
        try put(Dictionary(uniqueKeysWithValues: chapters.map { ($0, "NEW") }), in: mirror.root)
        try put(["outside/secret.tex": "secret"], in: base)
        for folder in folders {
            try put([folder + ".DS_Store": "finder", folder + ".git/config": "git", folder + "node_modules/pkg/index.js": "js"], in: mirror.root)
            try fm.createSymbolicLink(at: mirror.root.appendingPathComponent(folder + "link"),
                                      withDestinationURL: base.appendingPathComponent("outside"))
        }

        let report = try await sync.push()

        XCTAssertEqual(report.uploaded, chapters.sorted())
        for chapter in chapters { XCTAssertEqual(text(chapter, in: device), "NEW", chapter) }
        for folder in folders {
            for name in [".DS_Store", ".git", "node_modules", "link"] {
                XCTAssertFalse(fm.fileExists(atPath: device.appendingPathComponent(folder + name).path), folder + name)
            }
        }
    }

    // MARK: - R21D-14

    /// A Finder drop with Replace as the app does it: `dropped` goes over the mirror's files, and what the device
    /// does not take is undone there. Returns the message.
    private func drop(_ dropped: [String: String], items: [String]) async throws -> String? {
        let sent = dropped.keys.sorted()
        let old = Dictionary(uniqueKeysWithValues: sent.compactMap { path in text(path, in: mirror.root).map { (path, $0) } })
        try put(dropped, in: mirror.root)
        do {
            try await sync.uploadAddedFiles(sent, overwritePaths: Set(old.keys))
            return nil
        } catch {
            let stored = Set((error as? RemotePartialUpload)?.stored ?? [])
            for path in RemoteSyncRules.notStored(of: sent, in: items, stored: stored) {
                try FileManager.default.removeItem(at: mirror.root.appendingPathComponent(path))
                if let text = old[path] { try put([path: text], in: mirror.root) }
            }
            return error.localizedDescription
        }
    }

    func testR21D14ARefusedFileLeavesTheOnesTheDeviceTook() async throws {
        try put(["ch/one.tex": "old one", "ch/two.tex": "old two", "ch/gone.tex": "old gone"], in: device)
        _ = try await sync.pull()
        try put(["ch/two.tex": "THEIRS"], in: device)
        try FileManager.default.removeItem(at: device.appendingPathComponent("ch/gone.tex"))

        let message = try await drop(["ch/one.tex": "NEW one", "ch/two.tex": "NEW two", "ch/gone.tex": "NEW gone", "ch/new.tex": "NEW"],
                                     items: ["ch/one.tex", "ch/two.tex", "ch/gone.tex", "ch/new.tex"])

        XCTAssertEqual(message, "Already exists or changed since the last sync on device: ch/gone.tex, ch/two.tex.")
        XCTAssertEqual(text("ch/one.tex", in: mirror.root), "NEW one")
        XCTAssertEqual(text("ch/new.tex", in: mirror.root), "NEW")
        XCTAssertEqual(text("ch/two.tex", in: mirror.root), "old two")
        // The manifest is saved: a relaunched app has nothing to upload or to ask about these files.
        let relaunched = RemoteSync(mirror: mirror, client: client)
        let pushed = try await relaunched.push()
        XCTAssertEqual(pushed, SyncReport())
        let pulled = try await relaunched.pull()
        XCTAssertEqual(pulled.downloaded, ["ch/two.tex"])
        XCTAssertEqual(pulled.deleted, ["ch/gone.tex"])
        XCTAssertEqual(pulled.conflicts, [])
        XCTAssertEqual(text("ch/one.tex", in: device), "NEW one")
    }

    /// Both groups are undone in the mirror, so the message names both.
    func testR21D14MessageNamesConflictsAndFailures() async throws {
        try put(["a.tex": "old a", "b.tex": "old b"], in: device)
        _ = try await sync.pull()
        try put(["a.tex": "THEIRS", "figs": "a file where the drop has a folder"], in: device)

        let message = try await drop(["a.tex": "NEW a", "b.tex": "NEW b", "figs/x.tex": "NEW x"], items: ["a.tex", "b.tex", "figs"])

        XCTAssertEqual(message, "Already exists or changed since the last sync on device: a.tex. Could not upload figs/x.tex to device.")
        XCTAssertFalse(FileManager.default.fileExists(atPath: mirror.root.appendingPathComponent("figs").path))
        XCTAssertEqual(text("a.tex", in: mirror.root), "old a")
        XCTAssertEqual(text("b.tex", in: mirror.root), "NEW b")
        let pulled = try await sync.pull()
        XCTAssertEqual(pulled.downloaded, ["a.tex", "figs"])
    }

    private func drop(_ dropped: [String: String], brokenOff how: String) async throws {
        try how.write(to: broken, atomically: true, encoding: .utf8)
        let old = dropped.keys.map { text($0, in: mirror.root) }
        let message = try await drop(dropped, items: dropped.keys.sorted())
        XCTAssertNotNil(message, how)
        XCTAssertEqual(dropped.keys.map { text($0, in: mirror.root) }, old, how)
        try FileManager.default.removeItem(at: broken)
    }

    /// A drop that never changed the device costs nothing later: it can be repeated, and an edit goes up.
    func testR21D14ADropThatBreaksOffBeforeTheDeviceChangesLeavesTheFilesInSync() async throws {
        for how in ["before", "cut", "full"] {
            let paths = ["again", "edited", "pulled", "relaunched"].map { "\(how)/\($0).tex" }
            try put(Dictionary(uniqueKeysWithValues: paths.map { ($0, "old") }), in: device)
            _ = try await sync.pull()
            for path in paths { try await drop([path: "NEW"], brokenOff: how) }
            XCTAssertEqual(paths.map { text($0, in: device) }, paths.map { _ in "old" }, how)

            let message = try await drop([paths[0]: "NEW"], items: [paths[0]])
            XCTAssertNil(message, how)
            XCTAssertEqual(text(paths[0], in: device), "NEW", how)

            try put([paths[1]: "old, edited"], in: mirror.root)
            let pushed = try await sync.push()
            XCTAssertEqual(pushed.uploaded, [paths[1]], how)
            XCTAssertEqual(pushed.conflicts, [], how)

            try await drop([paths[2]: "NEW"], brokenOff: how)
            let pulled = try await sync.pull()
            XCTAssertEqual(pulled, SyncReport(), how)
            try put([paths[2]: "old, edited"], in: mirror.root)
            let later = try await sync.push()
            XCTAssertEqual(later.uploaded, [paths[2]], how)

            try await drop([paths[3]: "NEW"], brokenOff: how)
            sync = RemoteSync(mirror: mirror, client: client)
            let relaunched = try await sync.pull()
            XCTAssertEqual(relaunched, SyncReport(), how)
        }
    }

    /// The device took the drop but could not say so: the old text put back here is no longer in the
    /// Trash, so neither a pull nor an upload may take it for an unchanged copy.
    func testR21D14ADropTheDeviceTookWithoutSayingSoNeverCostsTheOldText() async throws {
        let paths = ["pulled", "pushed", "edited", "again", "other", "moved", "copied", "relaunched"].map { "\($0).tex" }
        /// The file is a conflict with both texts intact.
        func asks(_ path: String, _ report: SyncReport, here: String = "old", line: UInt = #line) {
            XCTAssertEqual(report.conflicts, [path], line: line)
            XCTAssertFalse(report.downloaded.contains(path), line: line)
            XCTAssertEqual(text(path, in: mirror.root), here, line: line)
            XCTAssertEqual(text(path, in: device), "NEW", line: line)
        }
        for path in paths {
            try put([path: "old"], in: device)
            _ = try await sync.pull()
            try await drop([path: "NEW", "new-" + path: "NEW"], brokenOff: "after")
            XCTAssertEqual(text(path, in: device), "NEW")
            var path = path, report = SyncReport()
            switch path {
            case "pulled.tex":
                report = try await sync.pull()
                XCTAssertEqual(report.downloaded, ["new-pulled.tex"])
                asks(path, report)
            case "pushed.tex":
                report = try await sync.push()
                asks(path, report)
            case "edited.tex":
                try put([path: "old, edited"], in: mirror.root)
                report = try await sync.push()
                asks(path, report, here: "old, edited")
            case "again.tex":
                let message = try await drop([path: "NEW"], items: [path])
                XCTAssertNil(message)
                XCTAssertEqual(text(path, in: mirror.root), "NEW")
                report = try await sync.pull()
                XCTAssertEqual(report.conflicts, [])
            case "other.tex":
                let message = try await drop([path: "OTHER"], items: [path])
                XCTAssertEqual(message, "Already exists or changed since the last sync on device: other.tex.")
                report = try await sync.pull()
                asks(path, report)
            case "moved.tex":
                try await sync.moveRemoteItem(from: path, to: "ch/moved.tex")
                path = "ch/moved.tex"
                report = try await sync.pull()
                asks(path, report)
            case "copied.tex":
                try await sync.duplicateRemoteItem(from: path, to: "copy.tex")
                report = try await sync.pull()
                XCTAssertEqual(report.conflicts, ["copied.tex", "copy.tex"])
                XCTAssertEqual(text("copy.tex", in: mirror.root), "old")
                _ = try await sync.resolve("copy.tex", keepLocal: true)
                report.conflicts.removeLast()
                asks(path, report)
            default:
                sync = RemoteSync(mirror: mirror, client: client)
                report = try await sync.pull()
                asks(path, report)
            }
            for conflict in report.conflicts { _ = try await sync.resolve(conflict, keepLocal: true) }
            XCTAssertEqual(text(path, in: device), text(path, in: mirror.root))
            _ = try await sync.pull()
            let settled = try await sync.push()
            XCTAssertEqual(settled, SyncReport())
        }
    }

    /// Settled by an upload, the file is in sync for good: a relaunched app sends the next edit.
    func testR21D14AFileUploadedAfterABrokenDropIsSyncedAfterARelaunch() async throws {
        try put(["one.tex": "old", "two.tex": "old"], in: device)
        _ = try await sync.pull()
        try await drop(["one.tex": "NEW", "two.tex": "NEW"], brokenOff: "before")
        let message = try await drop(["one.tex": "NEW"], items: ["one.tex"])
        XCTAssertNil(message)
        let settled = try await sync.push(only: ["two.tex"])
        XCTAssertEqual(settled, SyncReport())

        sync = RemoteSync(mirror: mirror, client: client)
        try put(["one.tex": "NEW, edited", "two.tex": "old, edited"], in: mirror.root)
        let pushed = try await sync.push()

        XCTAssertEqual(pushed.uploaded, ["one.tex", "two.tex"])
        XCTAssertEqual(pushed.conflicts, [])
    }

    /// An output that a failed build put back here stands for the device's newer one, also after a broken drop.
    func testR21D14ABrokenDropSendsNoOutputThatAFailedBuildPutBack() async throws {
        try put(["main.pdf": "old output"], in: device)
        _ = try await sync.pull()
        try put(["main.pdf": "new output"], in: device)
        _ = try await sync.fetch(["main.pdf"])
        try put(["main.pdf": "old output"], in: mirror.root)
        try await drop(["main.pdf": "DROPPED"], brokenOff: "before")

        let pushed = try await sync.push()

        XCTAssertEqual(pushed, SyncReport())
        XCTAssertEqual(text("main.pdf", in: device), "new output")
    }

    /// Such a conflict has no baseline. Once the device deletes its file, Keep Mine must still settle it.
    func testR21D14AConflictWithoutABaselineSeesTheDeviceDeleteItsFile() async throws {
        try put(["main.tex": "main"], in: device)
        _ = try await sync.pull()
        try put(["one.tex": "MINE"], in: mirror.root)
        try put(["one.tex": "THEIRS"], in: device)
        let clash = try await sync.pull()
        XCTAssertEqual(clash.conflicts, ["one.tex"])
        try FileManager.default.removeItem(at: device.appendingPathComponent("one.tex"))
        _ = try await sync.pull()

        let left = try await sync.resolve("one.tex", keepLocal: true)

        XCTAssertEqual(left, [])
        XCTAssertEqual(text("one.tex", in: device), "MINE")
    }

    func testR21D14OnlyWhatTheDeviceLacksIsUndone() {
        func undone(_ sent: [String], _ items: [String], stored: Set<String>) -> [String] {
            RemoteSyncRules.notStored(of: sent, in: items, stored: stored)
        }
        // `new` is a dropped folder in `ch`, which holds other files of the project.
        let folder = ["ch/new/empty", "ch/new/a/x.tex", "ch/new/a/y.tex", "ch/new/b/z.tex"]
        XCTAssertEqual(undone(folder, ["ch/new"], stored: Set(folder)), [])
        XCTAssertEqual(undone(folder, ["ch/new"], stored: []), ["ch/new"])
        XCTAssertEqual(undone(folder, ["ch/new"], stored: ["ch/new/a/x.tex"]), ["ch/new/empty", "ch/new/a/y.tex", "ch/new/b"])
        XCTAssertEqual(undone(folder, ["ch/new"], stored: ["ch/new/empty"]), ["ch/new/a", "ch/new/b"])
        XCTAssertEqual(undone(folder + ["ch/new.tex"], ["ch/new", "ch/new.tex"], stored: ["ch/new.tex"]), ["ch/new"])
        XCTAssertEqual(undone(["x/y.tex", "z.tex"], ["x", "z.tex"], stored: ["z.tex"]), ["x"])
        // One name in two Unicode forms is one path; a path outside the items is left alone.
        let name = "ch/\u{C7A5}/x.tex"
        XCTAssertEqual(undone([name, "ch/\u{C7A5}/y.tex"], ["ch/\u{C7A5}".decomposedStringWithCanonicalMapping],
                              stored: [name.decomposedStringWithCanonicalMapping]), ["ch/\u{C7A5}/y.tex"])
        XCTAssertEqual(undone(["ch/other.tex"], ["ch/new"], stored: []), [])
    }
}
