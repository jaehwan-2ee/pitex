import BuildCore
import Foundation
@testable import RemoteCore
import XCTest
#if canImport(Darwin)
import Darwin
#elseif canImport(Glibc)
import Glibc
#endif

/// R18M-09: `fetch` places no output over a file of the mirror that goes by another spelling.
final class RemoteRound18RegressionTests: XCTestCase {
    private struct Fixture {
        let base: URL
        let remote: URL
        let mirror: RemoteMirror
        let sync: RemoteSync

        init(foldsCase: Bool) throws {
            let fm = FileManager.default
            guard let temporary = realpath(fm.temporaryDirectory.path, nil) else { throw POSIXError(.ENOENT) }
            defer { free(temporary) }
            base = URL(fileURLWithPath: String(cString: temporary)).appendingPathComponent("pitex-r18-\(UUID().uuidString)")
            remote = base.appendingPathComponent("remote", isDirectory: true)
            let home = base.appendingPathComponent("home", isDirectory: true)
            for folder in [remote, home] { try fm.createDirectory(at: folder, withIntermediateDirectories: true) }
            let ssh = base.appendingPathComponent("fake-ssh.sh")
            try """
            #!/bin/sh
            export HOME=\(SSHClient.quote(home.path)) SHELL=/bin/bash
            for argument do command=$argument; done
            exec /bin/sh -c "exec $command"
            """.write(to: ssh, atomically: true, encoding: .utf8)
            try fm.setAttributes([.posixPermissions: 0o755], ofItemAtPath: ssh.path)
            let connection = SSHConnection(name: "lab", destination: "lab")
            mirror = try RemoteMirror.prepare(for: RemoteProject(connection: connection, remoteRoot: remote.path),
                                              store: base.appendingPathComponent("store"))
            sync = RemoteSync(mirror: mirror, client: SSHClient(connection: connection, sshExecutable: ssh, controlDirectory: nil),
                              foldsCase: foldsCase)
        }

        func cleanup() { try? FileManager.default.removeItem(at: base) }

        func put(_ text: String, _ path: String, in root: URL) throws {
            let url = root.appendingPathComponent(path)
            try FileManager.default.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
            // open(2) keeps the bytes of the name; `write(to:)` decomposes it on macOS.
            let descriptor = open(url.deletingLastPathComponent().path + "/" + (path as NSString).lastPathComponent, O_WRONLY | O_CREAT | O_TRUNC, 0o644)
            guard descriptor >= 0 else { throw POSIXError(.EIO) }
            defer { close(descriptor) }
            _ = text.withCString { write(descriptor, $0, strlen($0)) }
        }

        func names(in root: URL) throws -> Set<[UInt8]> {
            Set(try FileManager.default.contentsOfDirectory(atPath: root.path).map { Array($0.utf8) })
        }

        /// True on a volume that holds both spellings as one file, such as APFS.
        func merges(_ first: String, _ second: String) throws -> Bool {
            let probe = base.appendingPathComponent("probe", isDirectory: true)
            for name in [first, second] { try put("", name, in: probe) }
            return try names(in: probe).count == 1
        }
    }

    private func text(_ path: String, in root: URL) -> String? {
        try? String(contentsOf: root.appendingPathComponent(path), encoding: .utf8)
    }

    private func assertClash(_ paths: [String], _ fixture: Fixture, line: UInt = #line) async {
        do {
            _ = try await fixture.sync.fetch(paths)
            XCTFail("fetch must refuse \(paths)", line: line)
        } catch {
            XCTAssertTrue(error.localizedDescription.contains("letter case"), error.localizedDescription, line: line)
        }
    }

    func testABuildOutputNeverReplacesAFigureSpelledInAnotherCase() async throws {
        for foldsCase in [true, false] {
            let fixture = try Fixture(foldsCase: foldsCase)
            defer { fixture.cleanup() }
            try XCTSkipIf(try fixture.merges("Main.pdf", "main.pdf"), "this volume holds both spellings as one")
            try fixture.put("figure", "Main.pdf", in: fixture.remote)
            try fixture.put("figure", "Figs/a.pdf", in: fixture.remote)
            _ = try await fixture.sync.pull()
            try fixture.put("paper", "main.pdf", in: fixture.remote)
            try fixture.put("log", "main.log", in: fixture.remote)
            try fixture.put("paper", "figs/main.pdf", in: fixture.remote)
            if foldsCase {
                // Nothing of the batch is placed, also when only the folder is spelled otherwise.
                await assertClash(["main.log", "main.pdf"], fixture)
                await assertClash(["figs/main.pdf"], fixture)
                XCTAssertEqual(try fixture.names(in: fixture.mirror.root), [Array("Main.pdf".utf8), Array("Figs".utf8)])
                let report = try await fixture.sync.pull()
                XCTAssertEqual(report.caseClashes, ["Figs/a.pdf", "Main.pdf", "figs/main.pdf", "main.pdf"])
            } else {
                let fetched = try await fixture.sync.fetch(["main.log", "main.pdf", "figs/main.pdf"])
                XCTAssertEqual(fetched.keys.sorted(), ["figs/main.pdf", "main.log", "main.pdf"])
                XCTAssertEqual(text("main.pdf", in: fixture.mirror.root), "paper")
            }
            XCTAssertEqual(text("Main.pdf", in: fixture.mirror.root), "figure")
        }
    }

    /// The build says why: a stage that succeeded without its PDF fails.
    func testTheBuildReportsTheClash() async throws {
        let fixture = try Fixture(foldsCase: true)
        defer { fixture.cleanup() }
        try XCTSkipIf(try fixture.merges("Main.pdf", "main.pdf"), "this volume holds both spellings as one")
        try fixture.put("figure", "Main.pdf", in: fixture.remote)
        _ = try await fixture.sync.pull()
        let executor = RemoteBuildExecutor(sync: fixture.sync)
        await executor.setOutputs(["main.pdf"], required: "main.pdf")
        let request = BuildProcessRequest(
            buildID: try BuildID(rawValue: "b"), stageIndex: 0,
            command: .direct(try DirectCommandPlan(executable: "/bin/cp", arguments: ["Main.pdf", "main.pdf"])),
            projectRoot: fixture.mirror.root, sourceDirectory: fixture.mirror.root)
        do {
            _ = try await executor.execute(request) { _ in }
            XCTFail("the stage must fail")
        } catch let BuildProcessExecutorError.launchFailed(message) {
            XCTAssertTrue(message.contains("main.pdf differs only in letter case"), message)
        }
        XCTAssertEqual(text("Main.pdf", in: fixture.mirror.root), "figure")
    }

    func testAMissingSourceMapNeverRemovesAnotherFiles() async throws {
        let fixture = try Fixture(foldsCase: true)
        defer { fixture.cleanup() }
        try XCTSkipIf(try fixture.merges("Main.pdf", "main.pdf"), "this volume holds both spellings as one")
        try fixture.put("map", "Main.synctex.gz", in: fixture.remote)
        try fixture.put("paper", "main.pdf", in: fixture.remote)
        _ = try await fixture.sync.pull()
        await assertClash(["main.pdf", "main.synctex.gz"], fixture)
        XCTAssertEqual(text("Main.synctex.gz", in: fixture.mirror.root), "map")
        // An output that is neither here nor there is no clash.
        let fetched = try await fixture.sync.fetch(["main.pdf", "main.synctex", "main.log"])
        XCTAssertEqual(fetched.keys.sorted(), ["main.pdf"])
    }

    /// A name that only the device changed is no clash; an edit made here is still kept.
    func testAnOutputRespelledOnTheDeviceIsStillFetched() async throws {
        let fixture = try Fixture(foldsCase: true)
        defer { fixture.cleanup() }
        try fixture.put("old", "Main.pdf", in: fixture.remote)
        _ = try await fixture.sync.pull()
        let old = fixture.remote.appendingPathComponent("Main.pdf").path
        XCTAssertEqual(rename(old, fixture.remote.path + "/main.pdf"), 0)
        try fixture.put("new", "main.pdf", in: fixture.remote)
        // Twice: a volume may keep the old spelling of the file it replaced.
        for round in ["new", "newer"] {
            try fixture.put(round, "main.pdf", in: fixture.remote)
            let fetched = try await fixture.sync.fetch(["main.pdf"])
            XCTAssertEqual(fetched.keys.sorted(), ["main.pdf"])
            XCTAssertEqual(text("main.pdf", in: fixture.mirror.root), round)
        }

        let edited = try Fixture(foldsCase: true)
        defer { edited.cleanup() }
        try edited.put("paper", "main.pdf", in: edited.remote)
        try edited.put("my figure", "Main.pdf", in: edited.mirror.root)
        await assertClash(["main.pdf"], edited)
        XCTAssertEqual(text("Main.pdf", in: edited.mirror.root), "my figure")
        XCTAssertEqual(try edited.names(in: edited.mirror.root), [Array("Main.pdf".utf8)])
    }

    /// main.tex renamed to Main.tex: the device keeps the old main.pdf beside the new Main.pdf, and the
    /// copy here is only the earlier build's. One changed here since is kept.
    func testACaseRenamedDocumentStillFetchesItsBuild() async throws {
        for editedHere in [false, true] {
            let fixture = try Fixture(foldsCase: true)
            defer { fixture.cleanup() }
            try fixture.put("source", "main.tex", in: fixture.remote)
            _ = try await fixture.sync.pull()
            for name in ["main.pdf", "main.log"] { try fixture.put("old", name, in: fixture.remote) }
            _ = try await fixture.sync.fetch(["main.pdf", "main.log"])
            try await fixture.sync.moveRemoteItem(from: "main.tex", to: "Main.tex")
            for name in ["Main.pdf", "Main.log"] { try fixture.put("new", name, in: fixture.remote) }
            if editedHere {
                try fixture.put("mine", "main.pdf", in: fixture.mirror.root)
                do {
                    _ = try await fixture.sync.fetch(["Main.pdf", "Main.log"])
                    XCTFail("fetch must keep the file changed here")
                } catch {}
                XCTAssertEqual(text("main.pdf", in: fixture.mirror.root), "mine")
                continue
            }
            // Built again, and by a new engine: the next launch of the app.
            for build in ["new", "newer"] {
                try fixture.put(build, "Main.pdf", in: fixture.remote)
                let fetched = try await fixture.sync.fetch(["Main.pdf", "Main.log"])
                XCTAssertEqual(fetched.keys.sorted(), ["Main.log", "Main.pdf"])
                XCTAssertEqual(text("Main.pdf", in: fixture.mirror.root), build)
            }
            let relaunched = RemoteSync(mirror: fixture.mirror, client: fixture.sync.client, foldsCase: true)
            try fixture.put("newest", "Main.pdf", in: fixture.remote)
            let fetched = try await relaunched.fetch(["Main.pdf"])
            XCTAssertEqual(fetched.keys.sorted(), ["Main.pdf"])
        }
    }

    /// Two device names that differ in Unicode form are two files on every volume there, and one
    /// `String` here; one name in the other form here is the same file.
    func testUnicodeFormsAreComparedAsBytes() async throws {
        let composed = "caf\u{e9}.pdf", decomposed = "cafe\u{301}.pdf"
        for foldsCase in [true, false] {
            let single = try Fixture(foldsCase: foldsCase)
            defer { single.cleanup() }
            try single.put("one", composed, in: single.remote)
            try single.put("older", decomposed, in: single.mirror.root)
            let fetched = try await single.sync.fetch([composed])
            XCTAssertEqual(fetched.count, 1)
            XCTAssertEqual(try single.names(in: single.mirror.root).count, 1)
            XCTAssertEqual(text(composed, in: single.mirror.root) ?? text(decomposed, in: single.mirror.root), "one")

            let twins = try Fixture(foldsCase: foldsCase)
            defer { twins.cleanup() }
            try XCTSkipIf(try twins.merges(composed, decomposed), "this volume holds both spellings as one")
            try twins.put("figure", composed, in: twins.remote)
            _ = try await twins.sync.pull()
            try twins.put("paper", decomposed, in: twins.remote)
            await assertClash([decomposed], twins)
            XCTAssertEqual(text(composed, in: twins.mirror.root), "figure")
        }
    }
}
