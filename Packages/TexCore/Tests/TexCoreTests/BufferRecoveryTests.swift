import DocumentSessionCore
import Foundation
import ProjectCore
import TexDomain
import XCTest

final class BufferRecoveryTests: XCTestCase {
    private let root = URL(fileURLWithPath: "/projects/paper")

    private func temporaryDirectory(_ tag: String) throws -> URL {
        let url = FileManager.default.temporaryDirectory
            .appendingPathComponent("pitex-recovery-\(tag)-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: url, withIntermediateDirectories: true)
        return url
    }

    private func session(_ path: String, _ text: String) throws -> DocumentSession {
        DocumentSession(
            file: ProjectFile(documentID: try StableDocumentID(rawValue: String(path.dropLast(4))),
                              path: try NormalizedRelativePath(rawValue: path)),
            initialText: text)
    }

    private func edit(_ session: DocumentSession, _ text: String) async throws {
        let revision = await session.snapshot().revision
        try await session.apply(.replaceText(text), expectedRevision: revision)
    }

    private func unsaved(_ sessions: [DocumentSession], in root: URL) async -> [RecoveredBuffer] {
        var buffers: [RecoveredBuffer] = []
        for session in sessions {
            if let buffer = RecoveredBuffer(root: root, snapshot: await session.snapshot()) { buffers.append(buffer) }
        }
        return buffers
    }

    func testACrashLeavesTheUnsavedBuffersAndNothingElse() async throws {
        let base = try temporaryDirectory("crash")
        defer { try? FileManager.default.removeItem(at: base) }
        let main = try session("main.tex", "saved"), intro = try session("intro.tex", "saved")
        let notes = try session("notes.tex", "saved")
        var store: RecoveryStore? = try RecoveryStore(base: base)
        try await edit(main, "first draft")
        try await edit(intro, "intro draft")
        try await store?.record(await unsaved([main, intro, notes], in: root))
        try await edit(main, "second draft")
        // intro is saved: its copy goes.
        let saved = await intro.snapshot()
        try await intro.apply(.commitSave(writtenDiskHash: saved.contentHash), expectedRevision: saved.revision)
        try await store?.record(await unsaved([main, intro, notes], in: root))
        // A live process's copies are not offered.
        XCTAssertEqual(RecoveryOrphans(base: base).buffers, [])

        store = nil // the process dies: its lock goes with it
        var orphans: RecoveryOrphans? = RecoveryOrphans(base: base)
        XCTAssertEqual(orphans?.buffers.map(\.path), ["main.tex"])
        XCTAssertEqual(orphans?.buffers.map(\.text), ["second draft"])
        XCTAssertEqual(orphans?.buffers.first?.url, root.appendingPathComponent("main.tex"))
        XCTAssertEqual(orphans?.buffers.first?.diskBaselineHash, .hashing("saved"))
        // A second instance cannot take the same copies while they are offered.
        XCTAssertEqual(RecoveryOrphans(base: base).buffers, [])
        orphans = nil
        // Declined, not discarded: offered again next time.
        XCTAssertEqual(RecoveryOrphans(base: base).buffers.count, 1)
    }

    func testDiscardingEveryCopyRemovesTheFolder() async throws {
        let base = try temporaryDirectory("discard")
        defer { try? FileManager.default.removeItem(at: base) }
        let main = try session("main.tex", "saved")
        try await edit(main, "draft")
        var store: RecoveryStore? = try RecoveryStore(base: base)
        try await store?.record(await unsaved([main], in: root))
        store = nil
        var orphans: RecoveryOrphans? = RecoveryOrphans(base: base)
        for buffer in orphans?.buffers ?? [] { try buffer.discard() }
        orphans = nil
        XCTAssertEqual(RecoveryOrphans(base: base).buffers, [])
        XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: base.path), [])
        _ = store
        _ = orphans
    }

    func testACrashBeforeTheLockIsRenamedLeavesNothingBehind() async throws {
        let base = try temporaryDirectory("pending")
        defer { try? FileManager.default.removeItem(at: base) }
        let stale = base.appendingPathComponent("4242-000000001")
        try FileManager.default.createDirectory(at: stale, withIntermediateDirectories: true)
        FileManager.default.createFile(atPath: stale.appendingPathComponent("lock.pending").path, contents: Data())
        try FileManager.default.setAttributes([.modificationDate: Date().addingTimeInterval(-120)],
                                              ofItemAtPath: stale.appendingPathComponent("lock.pending").path)
        // Just created: it may be a live process that has not locked it yet.
        let starting = base.appendingPathComponent("4243-000000002")
        try FileManager.default.createDirectory(at: starting, withIntermediateDirectories: true)
        FileManager.default.createFile(atPath: starting.appendingPathComponent("lock.pending").path, contents: Data())
        let live = try RecoveryStore(base: base)

        var orphans: RecoveryOrphans? = RecoveryOrphans(base: base, own: live.directory)
        XCTAssertEqual(orphans?.buffers, [])
        orphans = nil

        XCTAssertFalse(FileManager.default.fileExists(atPath: stale.path))
        XCTAssertTrue(FileManager.default.fileExists(atPath: starting.appendingPathComponent("lock.pending").path))
        XCTAssertTrue(FileManager.default.fileExists(atPath: live.directory.path))
        await live.close()
        _ = orphans
    }

    func testACleanExitAndADiscardLeaveNothing() async throws {
        let base = try temporaryDirectory("clean")
        defer { try? FileManager.default.removeItem(at: base) }
        let main = try session("main.tex", "saved")
        try await edit(main, "draft")
        var store: RecoveryStore? = try RecoveryStore(base: base)
        try await store?.record(await unsaved([main], in: root))
        // Closing the tab with Don't Save: the buffer is no longer open.
        try await store?.record([])
        store = nil
        XCTAssertEqual(RecoveryOrphans(base: base).buffers, [])

        let clean = try RecoveryStore(base: base)
        try await clean.record(await unsaved([main], in: root))
        await clean.close()
        XCTAssertEqual(RecoveryOrphans(base: base).buffers, [])
        XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: base.path), [])
        _ = store
    }

    /// The 5 s timer must cost nothing for a buffer that did not change:
    /// its copy is not written again. A copy is never written after close.
    func testAnUnchangedBufferIsNotWrittenAgainAndCloseIsFinal() async throws {
        let base = try temporaryDirectory("unchanged")
        defer { try? FileManager.default.removeItem(at: base) }
        let main = try session("main.tex", "saved")
        try await edit(main, "draft")
        let store = try RecoveryStore(base: base)
        try await store.record(await unsaved([main], in: root))
        let copies = try FileManager.default.contentsOfDirectory(at: store.directory, includingPropertiesForKeys: nil)
            .filter { $0.pathExtension == "json" }
        XCTAssertEqual(copies.count, 1)
        try FileManager.default.removeItem(at: copies[0])
        try await store.record(await unsaved([main], in: root))
        XCTAssertFalse(FileManager.default.fileExists(atPath: copies[0].path))
        try await edit(main, "second draft")
        try await store.record(await unsaved([main], in: root))
        XCTAssertTrue(FileManager.default.fileExists(atPath: copies[0].path))

        await store.close()
        // Edited, so the record below does try to write its copy.
        try await edit(main, "third draft")
        try? await store.record(await unsaved([main], in: root))
        XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: base.path), [])
    }

    func testARestoredBufferSavesOnlyOverTheDiskTextItWasBasedOn() async throws {
        let directory = try temporaryDirectory("restore")
        defer { try? FileManager.default.removeItem(at: directory) }
        let url = directory.appendingPathComponent("main.tex")
        try "saved".write(to: url, atomically: true, encoding: .utf8)
        let main = try session("main.tex", "saved")
        try await edit(main, "draft")
        let edited = await main.snapshot()
        let recovered = try XCTUnwrap(RecoveredBuffer(root: directory, snapshot: edited))
        // The file changed on disk after the crash.
        try "changed elsewhere".write(to: url, atomically: true, encoding: .utf8)
        let reopened = try session("main.tex", "changed elsewhere")
        let revision = await reopened.snapshot().revision
        let restored = try await reopened.apply(
            .resolveConflict(text: recovered.text, diskBaselineHash: recovered.diskBaselineHash),
            expectedRevision: revision)
        XCTAssertEqual(restored.text, "draft")
        XCTAssertEqual(restored.saveState, .dirty)
        let outcome = FoundationAtomicDocumentStore().save(
            text: restored.text, to: url, expectedBaselineHash: restored.diskBaselineHash)
        guard case .staleBaseline = outcome else { return XCTFail("\(outcome)") }
        XCTAssertEqual(try String(contentsOf: url, encoding: .utf8), "changed elsewhere")
    }
}

extension BufferRecoveryTests {
    func testTheNewestCopyOfAFileComesFirst() async throws {
        let base = try temporaryDirectory("duplicates")
        defer { try? FileManager.default.removeItem(at: base) }
        for text in ["older draft", "newer draft"] {
            let main = try session("main.tex", "saved")
            try await edit(main, text)
            let store = try RecoveryStore(base: base)
            try await store.record(await unsaved([main], in: root))
            try await Task.sleep(nanoseconds: 20_000_000)
        }
        XCTAssertEqual(RecoveryOrphans(base: base).buffers.map(\.text), ["newer draft", "older draft"])
    }
}
