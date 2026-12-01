import Foundation
@testable import RemoteCore
import XCTest

final class RemoteWorkspaceFileOpsTests: XCTestCase {
    private func runScript(_ script: String, arguments: [String], input: Data = Data()) throws -> (status: Int32, stdout: String) {
        let process = Process()
        process.executableURL = URL(fileURLWithPath: ProcessInfo.processInfo.environment["PITEX_TEST_SH"] ?? "/bin/sh")
        process.arguments = ["-c", script, "pitex"] + arguments
        let stdin = Pipe(), stdout = Pipe()
        process.standardInput = stdin
        process.standardOutput = stdout
        process.standardError = FileHandle.nullDevice
        try process.run()
        stdin.fileHandleForWriting.write(input)
        try stdin.fileHandleForWriting.close()
        let data = stdout.fileHandleForReading.readDataToEndOfFile()
        process.waitUntilExit()
        return (process.terminationStatus, String(decoding: data, as: UTF8.self))
    }

    func testNewRemoteWorkspaceScriptsAreValidSingleLineSh() throws {
        for script in [
            RemoteScripts.createDirectory,
            RemoteScripts.moveItem,
            RemoteScripts.copyItem,
            RemoteScripts.entriesExist,
        ] {
            XCTAssertFalse(script.contains("\n"), "csh login shells need single-line scripts")
            let process = Process()
            process.executableURL = URL(fileURLWithPath: "/bin/sh")
            process.arguments = ["-n", "-c", script]
            try process.run()
            process.waitUntilExit()
            XCTAssertEqual(process.terminationStatus, 0, script)
        }
    }

    func testRemoteCreateMoveCopyAndExistsScriptsEnforceNoClobberSafety() throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent("pitex-remops-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: root) }

        // Create directory succeeds once, then refuses duplicate.
        let mk1 = try runScript(RemoteScripts.createDirectory, arguments: [root.path, "chapters/drafts"])
        XCTAssertEqual(mk1.status, 0)
        XCTAssertEqual(mk1.stdout.trimmingCharacters(in: .whitespacesAndNewlines), "OK")

        let mk2 = try runScript(RemoteScripts.createDirectory, arguments: [root.path, "chapters/drafts"])
        XCTAssertEqual(mk2.status, 2)
        XCTAssertEqual(mk2.stdout.trimmingCharacters(in: .whitespacesAndNewlines), "EXISTS")

        // Create two files to test move no-clobber vs explicit overwrite.
        let aURL = root.appendingPathComponent("chapters/a.tex")
        let bURL = root.appendingPathComponent("chapters/b.tex")
        try "alpha".write(to: aURL, atomically: true, encoding: .utf8)
        try "beta".write(to: bURL, atomically: true, encoding: .utf8)

        let mvClash = try runScript(RemoteScripts.moveItem, arguments: [root.path, "chapters/a.tex", "chapters/b.tex", "0"])
        XCTAssertEqual(mvClash.status, 2)
        XCTAssertEqual(mvClash.stdout.trimmingCharacters(in: .whitespacesAndNewlines), "EXISTS")
        XCTAssertEqual(try String(contentsOf: bURL, encoding: .utf8), "beta", "no-clobber must leave destination intact")

        // Duplicate succeeds and refuses second write to same destination.
        let cp1 = try runScript(RemoteScripts.copyItem, arguments: [root.path, "chapters/a.tex", "chapters/a copy.tex"])
        XCTAssertEqual(cp1.status, 0)
        XCTAssertEqual(try String(contentsOf: root.appendingPathComponent("chapters/a copy.tex"), encoding: .utf8), "alpha")

        let cp2 = try runScript(RemoteScripts.copyItem, arguments: [root.path, "chapters/a.tex", "chapters/a copy.tex"])
        XCTAssertEqual(cp2.status, 2)
        XCTAssertEqual(cp2.stdout.trimmingCharacters(in: .whitespacesAndNewlines), "EXISTS")

        // Move with explicit overwrite replaces file, and move to new path succeeds.
        let mvOverwrite = try runScript(RemoteScripts.moveItem, arguments: [root.path, "chapters/a.tex", "chapters/b.tex", "1"])
        XCTAssertEqual(mvOverwrite.status, 0)
        XCTAssertEqual(try String(contentsOf: bURL, encoding: .utf8), "alpha")
        XCTAssertFalse(FileManager.default.fileExists(atPath: aURL.path))

        // Overwrite must still refuse replacing a directory.
        let mvOntoDir = try runScript(RemoteScripts.moveItem, arguments: [root.path, "chapters/b.tex", "chapters/drafts", "1"])
        XCTAssertEqual(mvOntoDir.status, 2)
        XCTAssertEqual(mvOntoDir.stdout.trimmingCharacters(in: .whitespacesAndNewlines), "EXISTS")

        // entriesExist detects both files and directories.
        let probe = try runScript(
            RemoteScripts.entriesExist,
            arguments: [root.path],
            input: Data("chapters/b.tex\nchapters/drafts\nmissing.tex\n".utf8)
        )
        XCTAssertEqual(probe.status, 0)
        XCTAssertEqual(RemoteScripts.parseEntriesExist(probe.stdout), ["chapters/b.tex", "chapters/drafts"])
    }

    func testInteractiveShellCommandQuotesRemoteDirectoryAndOptions() throws {
        let client = SSHClient(
            connection: SSHConnection(name: "lab", destination: "lab.example", user: "alice", port: 2222),
            controlDirectory: nil
        )
        let cmd = try client.interactiveShellCommand(in: "/home/alice/my paper's")
        XCTAssertTrue(cmd.hasPrefix("ssh "))
        XCTAssertTrue(cmd.contains("-l 'alice'"))
        XCTAssertTrue(cmd.contains("-p 2222"))
        XCTAssertTrue(cmd.contains("-t"))
        XCTAssertTrue(cmd.contains("-- 'lab.example'"))
        XCTAssertTrue(cmd.contains("/bin/sh"))
        XCTAssertTrue(cmd.contains("my paper"))
    }

    func testRemappedKeysDropsOverwrittenDestinationBeforeRemappingSource() {
        let initial = [
            "sub/b.tex": "source-hash",
            "b.tex": "stale-dest-hash",
            "other.tex": "other-hash",
        ]
        for _ in 0..<20 {
            let remapped = RemoteSync.remappedKeys(initial, from: "sub/b.tex", to: "b.tex")
            XCTAssertEqual(remapped["b.tex"], "source-hash")
            XCTAssertEqual(remapped["other.tex"], "other-hash")
            XCTAssertNil(remapped["sub/b.tex"])
        }
    }
}
