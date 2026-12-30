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
            if let buffer = await RecoveredBuffer(root: root, session: session) { buffers.append(buffer) }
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
        let copy = await RecoveredBuffer(root: directory, session: main)
        let recovered = try XCTUnwrap(copy)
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

extension BufferRecoveryTests {
    /// MAC-12: two windows can each hold a session of one file. A crash
    /// must leave both drafts, and each session's next record replaces
    /// only its own copy.
    func testTwoSessionsOfOneFileKeepACopyEach() async throws {
        let base = try temporaryDirectory("two-windows")
        defer { try? FileManager.default.removeItem(at: base) }
        let windowA = try session("main.tex", "saved"), windowB = try session("main.tex", "saved")
        try await edit(windowA, "Window A")
        try await edit(windowB, "Window B")
        var store: RecoveryStore? = try RecoveryStore(base: base)
        try await store?.record(await unsaved([windowA, windowB], in: root))
        try await edit(windowA, "Window A, later")
        try await store?.record(await unsaved([windowA, windowB], in: root))
        let copies = try FileManager.default.contentsOfDirectory(atPath: try XCTUnwrap(store?.directory).path)
            .filter { $0.hasSuffix(".json") }
        XCTAssertEqual(copies.count, 2)

        store = nil
        let orphans = RecoveryOrphans(base: base)
        XCTAssertEqual(Set(orphans.buffers.map(\.text)), ["Window A, later", "Window B"])
        XCTAssertEqual(Set(orphans.buffers.map(\.path)), ["main.tex"])
    }

    /// MAC-33: a draft that only changed "café" from U+00E9 to "e" + U+0301
    /// is unsaved: Swift's `==` calls the two equal, the bytes differ.
    func testANormalizationOnlyEditIsAnUnsavedDraftWithItsExactBytes() async throws {
        let base = try temporaryDirectory("nfd")
        defer { try? FileManager.default.removeItem(at: base) }
        let composed = "caf\u{E9}", decomposed = "cafe\u{301}"
        XCTAssertTrue(composed == decomposed)
        XCTAssertFalse(composed.sameUTF8(decomposed))
        XCTAssertTrue(decomposed.sameUTF8("cafe\u{301}"))

        let main = try session("main.tex", composed)
        try await edit(main, decomposed)
        let edited = await main.snapshot()
        XCTAssertEqual(edited.saveState, .dirty)
        var store: RecoveryStore? = try RecoveryStore(base: base)
        try await store?.record(await unsaved([main], in: root))
        store = nil
        let recovered = try XCTUnwrap(RecoveryOrphans(base: base).buffers.first)
        XCTAssertTrue(recovered.text.sameUTF8(decomposed))
        // The reopened file still holds the composed spelling: not restored yet.
        let reopened = try session("main.tex", composed)
        let reopenedText = await reopened.snapshot().text
        XCTAssertFalse(reopenedText.sameUTF8(recovered.text))
        _ = store
    }

    /// R6M-94: when a save commits while newer typing is already in the buffer,
    /// the recovery copy must be rewritten with the new diskBaselineHash even
    /// though the buffer's text hash did not change.
    func testRecoveryStoreRewritesCopyWhenDiskBaselineMovesWithoutTextChanging() async throws {
        let base = try temporaryDirectory("baseline-move")
        defer { try? FileManager.default.removeItem(at: base) }
        let main = try session("main.tex", "A")
        let revAB = try await main.apply(.replaceText("AB"), expectedRevision: 0)
        _ = try await main.apply(.replaceText("ABC"), expectedRevision: revAB.revision)

        var store: RecoveryStore? = try RecoveryStore(base: base)
        try await store?.record(await unsaved([main], in: root))
        _ = try await main.commitSave(writtenDiskHash: .hashing("AB"), writtenRevision: revAB.revision)
        try await store?.record(await unsaved([main], in: root))
        store = nil

        let recovered = try XCTUnwrap(RecoveryOrphans(base: base).buffers.first)
        XCTAssertEqual(recovered.text, "ABC")
        XCTAssertEqual(recovered.diskBaselineHash, .hashing("AB"))
        _ = store
    }

    /// R6M-37: orphaned buffers from multiple crashed projects are grouped by
    /// root in deterministic order so callers can offer every project.
    func testRecoveryOrphansGroupsBuffersByProjectRoot() async throws {
        let base = try temporaryDirectory("multi-root")
        defer { try? FileManager.default.removeItem(at: base) }
        let alphaRoot = URL(fileURLWithPath: "/projects/alpha-paper")
        let betaRoot = URL(fileURLWithPath: "/projects/beta-thesis")
        let alpha = try session("main.tex", "saved")
        let beta = try session("main.tex", "saved")
        try await edit(alpha, "alpha draft")
        try await edit(beta, "beta draft")

        var store: RecoveryStore? = try RecoveryStore(base: base)
        var buffers: [RecoveredBuffer] = []
        if let a = await RecoveredBuffer(root: alphaRoot, session: alpha) { buffers.append(a) }
        if let b = await RecoveredBuffer(root: betaRoot, session: beta) { buffers.append(b) }
        try await store?.record(buffers)
        store = nil

        let orphans = RecoveryOrphans(base: base)
        XCTAssertEqual(orphans.buffersByRoot.map(\.root), [alphaRoot.path, betaRoot.path])
        XCTAssertEqual(orphans.buffersByRoot.map { $0.buffers.map(\.text) }, [["alpha draft"], ["beta draft"]])
        _ = store
    }
}

extension BufferRecoveryTests {
    /// R7M-25: after one project was handled the other projects are still
    /// offered, and the handled project's copies stay on disk.
    func testRemovingAHandledRootKeepsTheOtherProjectsOffered() async throws {
        let base = try temporaryDirectory("two-roots")
        defer { try? FileManager.default.removeItem(at: base) }
        let other = URL(fileURLWithPath: "/projects/thesis")
        let paper = try session("main.tex", "saved"), thesis = try session("intro.tex", "saved")
        try await edit(paper, "paper draft")
        try await edit(thesis, "thesis draft")
        var store: RecoveryStore? = try RecoveryStore(base: base)
        try await store?.record(await unsaved([paper], in: root) + unsaved([thesis], in: other))
        store = nil

        var orphans: RecoveryOrphans? = RecoveryOrphans(base: base)
        XCTAssertEqual(orphans?.buffersByRoot.map(\.root), [root.path, other.path])
        orphans?.removeRoot(root.path)
        XCTAssertEqual(orphans?.buffersByRoot.map(\.root), [other.path])
        XCTAssertEqual(orphans?.buffers.map(\.text), ["thesis draft"])
        orphans = nil
        XCTAssertEqual(RecoveryOrphans(base: base).buffers.count, 2)
        _ = store
    }

    /// R20D-19: a draft whose file is gone is named, newest copy only, and
    /// its copy stays on disk until it is discarded.
    func testDraftsWithoutAFileAreNamedAndKept() async throws {
        let base = try temporaryDirectory("unplaced"), project = try temporaryDirectory("project")
        defer { for url in [base, project] { try? FileManager.default.removeItem(at: url) } }
        try Data("saved".utf8).write(to: project.appendingPathComponent("main.tex"))
        for text in ["older draft", "newer draft"] {
            var store: RecoveryStore? = try RecoveryStore(base: base)
            let main = try session("main.tex", "saved"), part = try session("part.tex", "saved")
            try await edit(main, text)
            try await edit(part, text)
            try await store?.record(await unsaved([main, part], in: project))
            store = nil
            try await Task.sleep(for: .milliseconds(20))
        }
        let exists = { (url: URL) in FileManager.default.fileExists(atPath: url.path) }
        let found = RecoveryOrphans(base: base).buffers
        XCTAssertEqual(found.count, 4)
        let gone = RecoveredBuffer.unplaced(found, isPlaced: exists)
        XCTAssertEqual(gone.map(\.path), ["part.tex"])
        XCTAssertEqual(gone.map(\.text), ["newer draft"])
        XCTAssertEqual(RecoveryOrphans(base: base).buffers.count, 4)
        try gone.first?.discard()
        XCTAssertEqual(RecoveredBuffer.unplaced(RecoveryOrphans(base: base).buffers, isPlaced: exists).map(\.text), ["older draft"])
        // The whole folder is gone.
        try FileManager.default.removeItem(at: project)
        XCTAssertEqual(RecoveredBuffer.unplaced(RecoveryOrphans(base: base).buffers, isPlaced: exists).map(\.path), ["main.tex", "part.tex"])
    }

    func testReplacedFilesNeverOverwriteEachOther() throws {
        let base = try temporaryDirectory("replaced")
        defer { try? FileManager.default.removeItem(at: base) }
        let first = try ReplacedFiles.keep(Data("one".utf8), path: "a/main.tex", in: base)
        let second = try ReplacedFiles.keep(Data("two".utf8), path: "a/main.tex", in: base)
        XCTAssertEqual(try Data(contentsOf: first), Data("one".utf8))
        XCTAssertEqual(try Data(contentsOf: second), Data("two".utf8))
        XCTAssertEqual(first.lastPathComponent, "main.tex")
    }
}
