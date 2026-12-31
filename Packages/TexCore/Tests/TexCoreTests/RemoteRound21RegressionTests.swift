import Foundation
@testable import RemoteCore
import XCTest

final class RemoteRound21RegressionTests: XCTestCase {
    private var base: URL!
    private var device: URL!
    private var mirror: RemoteMirror!
    private var client: SSHClient!
    private var sync: RemoteSync!

    override func setUpWithError() throws {
        let fm = FileManager.default
        base = fm.temporaryDirectory.appendingPathComponent("pitex-r21-\(UUID().uuidString)")
        device = base.appendingPathComponent("device", isDirectory: true)
        try fm.createDirectory(at: device, withIntermediateDirectories: true)
        let ssh = base.appendingPathComponent("ssh")
        try """
        #!/bin/sh
        for argument do command=$argument; done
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
        try put([".git/config": "git", "node_modules/pkg/index.js": "js", "outside/secret.tex": "secret"], in: base)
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
}
