@testable import DocumentSessionCore
import Foundation
#if canImport(Darwin)
import Darwin
#elseif canImport(Glibc)
import Glibc
#endif
import ProjectCore
import TexDomain
import XCTest

final class DocumentSessionPersistenceTests: XCTestCase {
    func testCanonicalProjectAndRelativePathAliasesCoalesce() async throws {
        let root = try makeTemporaryDirectory()
        defer { try? FileManager.default.removeItem(at: root) }
        let nested = root.appendingPathComponent("sources", isDirectory: true)
        try FileManager.default.createDirectory(at: nested, withIntermediateDirectories: true)

        let registry = DocumentSessionRegistry()
        let canonicalFile = ProjectFile(
            documentID: try StableDocumentID(rawValue: "main"),
            path: try NormalizedRelativePath(rawValue: "sources/main.tex")
        )
        let aliasedFile = ProjectFile(
            documentID: canonicalFile.documentID,
            path: try NormalizedRelativePath(rawValue: "sources/./draft/../main.tex")
        )

        let first = try await registry.open(
            projectRoot: root,
            file: canonicalFile,
            initialText: "first"
        )
        let second = try await registry.open(
            projectRoot: nested.appendingPathComponent(".."),
            file: aliasedFile,
            initialText: "ignored duplicate"
        )
        XCTAssertTrue(first === second)
        let openCount = await registry.count
        XCTAssertEqual(openCount, 1)
        let didClose = try await registry.close(projectRoot: root, session: first)
        XCTAssertTrue(didClose)

        let reopened = try await registry.open(
            projectRoot: root,
            file: canonicalFile,
            initialText: "reopened"
        )
        XCTAssertFalse(first === reopened)
        let reopenedSnapshot = await reopened.snapshot()
        XCTAssertEqual(reopenedSnapshot.text, "reopened")
        let staleClose = try await registry.close(projectRoot: root, session: first)
        XCTAssertFalse(staleClose)
        let registered = try await registry.session(
            projectRoot: root,
            path: canonicalFile.path
        )
        XCTAssertTrue(registered === reopened)
    }

    /// MAC-30: a superseded activation can leave a session in the registry
    /// that no tab claimed. Opening the file again after it changed on disk
    /// must show the current bytes, never the stale load as clean.
    func testReopeningARegisteredSessionTakesTheCurrentDiskText() async throws {
        let root = try makeTemporaryDirectory()
        defer { try? FileManager.default.removeItem(at: root) }
        let registry = DocumentSessionRegistry()
        let file = ProjectFile(
            documentID: try StableDocumentID(rawValue: "main"),
            path: try NormalizedRelativePath(rawValue: "main.tex")
        )
        let stale = try await registry.open(projectRoot: root, file: file, diskText: "stale load")
        let reopened = try await registry.open(projectRoot: root, file: file, diskText: "current disk")
        XCTAssertTrue(stale === reopened)
        var snapshot = await reopened.snapshot()
        XCTAssertEqual(snapshot.text, "current disk")
        XCTAssertEqual(snapshot.diskBaselineHash, .hashing("current disk"))
        XCTAssertEqual(snapshot.saveState, .clean)

        // Unchanged disk: nothing moves.
        let revision = snapshot.revision
        _ = try await registry.open(projectRoot: root, file: file, diskText: "current disk")
        snapshot = await reopened.snapshot()
        XCTAssertEqual(snapshot.revision, revision)

        // An edit is never replaced: the disk change becomes a conflict.
        try await reopened.apply(.replaceText("typed"), expectedRevision: snapshot.revision)
        _ = try await registry.open(projectRoot: root, file: file, diskText: "newer disk")
        snapshot = await reopened.snapshot()
        XCTAssertEqual(snapshot.text, "typed")
        XCTAssertEqual(snapshot.saveState, .conflicted)
        XCTAssertEqual(snapshot.conflict?.observedDisk, .hashing("newer disk"))

        // Normalization-only disk change on a clean session is a change.
        let other = ProjectFile(
            documentID: try StableDocumentID(rawValue: "other"),
            path: try NormalizedRelativePath(rawValue: "other.tex")
        )
        let composed = try await registry.open(projectRoot: root, file: other, diskText: "caf\u{E9}")
        _ = try await registry.open(projectRoot: root, file: other, diskText: "cafe\u{301}")
        let otherText = await composed.snapshot().text
        XCTAssertTrue(otherText.sameUTF8("cafe\u{301}"))
    }

    func testNonNativeMutationRequiresAndChecksExpectedRevision() async throws {
        let session = try makeSession(initialText: "zero")

        do {
            _ = try await session.apply(
                OriginatedDocumentMutation(
                    mutation: .replaceText("unversioned"),
                    origin: .aiProposal
                )
            )
            XCTFail("Expected revision metadata to be required")
        } catch {
            XCTAssertEqual(
                error as? OriginatedDocumentMutationError,
                .expectedRevisionRequired(origin: .aiProposal)
            )
        }

        _ = try await session.apply(
            OriginatedDocumentMutation(
                mutation: .replaceText("one"),
                origin: .textKit
            )
        )
        do {
            _ = try await session.apply(
                OriginatedDocumentMutation(
                    mutation: .replaceText("stale"),
                    origin: .recovery,
                    expectedRevision: 0
                )
            )
            XCTFail("Expected stale mutation rejection")
        } catch {
            XCTAssertEqual(
                error as? DocumentSessionError,
                .staleRevision(expected: 0, actual: 1)
            )
        }
        let snapshot = await session.snapshot()
        XCTAssertEqual(snapshot.text, "one")
        XCTAssertEqual(snapshot.contentHash, .hashing("one"))
    }

    func testExternalCollisionPreservesLocalAndObservedDiskContent() throws {
        let root = try makeTemporaryDirectory()
        defer { try? FileManager.default.removeItem(at: root) }
        let fileURL = root.appendingPathComponent("main.tex")
        try "baseline".write(to: fileURL, atomically: true, encoding: .utf8)
        let baselineHash = DiskContentHash.hashing("baseline")
        try "external edit".write(to: fileURL, atomically: true, encoding: .utf8)

        let outcome = FoundationAtomicDocumentStore().save(
            text: "local edit",
            to: fileURL,
            expectedBaselineHash: baselineHash
        )
        guard case let .staleBaseline(conflict) = outcome else {
            return XCTFail("Expected stale baseline, got \(outcome)")
        }
        XCTAssertEqual(conflict.local.text, "local edit")
        XCTAssertEqual(conflict.local.hash, .hashing("local edit"))
        XCTAssertEqual(conflict.observedDisk?.text, "external edit")
        XCTAssertEqual(conflict.observedDisk?.hash, .hashing("external edit"))
        XCTAssertEqual(try String(contentsOf: fileURL, encoding: .utf8), "external edit")
    }

    func testAtomicSuccessfulSaveReloadsExactContentAndHash() throws {
        let root = try makeTemporaryDirectory()
        defer { try? FileManager.default.removeItem(at: root) }
        let fileURL = root.appendingPathComponent("main.tex")
        try "baseline".write(to: fileURL, atomically: true, encoding: .utf8)
        let store = FoundationAtomicDocumentStore()

        let save = store.save(
            text: "saved π content",
            to: fileURL,
            expectedBaselineHash: .hashing("baseline")
        )
        XCTAssertEqual(
            save,
            .saved(PersistedDocument(text: "saved π content"))
        )
        XCTAssertEqual(
            store.load(from: fileURL, expectedBaselineHash: .hashing("saved π content")),
            .loaded(PersistedDocument(text: "saved π content"))
        )
        XCTAssertEqual(try Data(contentsOf: fileURL), Data("saved π content".utf8))
    }

    func testSaveThroughASymlinkWritesTheTargetAndKeepsTheLink() throws {
        let root = try makeTemporaryDirectory()
        defer { try? FileManager.default.removeItem(at: root) }
        let shared = root.appendingPathComponent("shared", isDirectory: true)
        try FileManager.default.createDirectory(at: shared, withIntermediateDirectories: true)
        let target = shared.appendingPathComponent("library.bib")
        let link = root.appendingPathComponent("refs.bib")
        try "baseline".write(to: target, atomically: true, encoding: .utf8)
        try FileManager.default.createSymbolicLink(atPath: link.path, withDestinationPath: "shared/library.bib")

        let save = FoundationAtomicDocumentStore().save(text: "edit", to: link, expectedBaselineHash: .hashing("baseline"))

        XCTAssertEqual(save, .saved(PersistedDocument(text: "edit")))
        XCTAssertEqual(try FileManager.default.destinationOfSymbolicLink(atPath: link.path), "shared/library.bib")
        XCTAssertEqual(try String(contentsOf: target, encoding: .utf8), "edit")
        for folder in [root, shared] {
            let names = try FileManager.default.contentsOfDirectory(atPath: folder.path)
            XCTAssertFalse(names.contains { $0.hasSuffix(".tmp") }, "\(names)")
        }
    }

    func testAFailedSaveThroughASymlinkNamesTheFileTheUserOpened() throws {
        let root = try makeTemporaryDirectory()
        defer { try? FileManager.default.removeItem(at: root) }
        let target = root.appendingPathComponent("library.bib")
        let link = root.appendingPathComponent("refs.bib")
        try "baseline".write(to: target, atomically: true, encoding: .utf8)
        try FileManager.default.setAttributes([.posixPermissions: 0o444], ofItemAtPath: target.path)
        try FileManager.default.createSymbolicLink(atPath: link.path, withDestinationPath: "library.bib")
        try XCTSkipIf(FileManager.default.isWritableFile(atPath: target.path), "running as root")

        let save = FoundationAtomicDocumentStore().save(text: "edit", to: link, expectedBaselineHash: .hashing("baseline"))

        XCTAssertEqual(save, .permissionFailure(path: link.path))
        XCTAssertEqual(try String(contentsOf: target, encoding: .utf8), "baseline")
        XCTAssertEqual(try FileManager.default.destinationOfSymbolicLink(atPath: link.path), "library.bib")
    }

    func testSaveKeepsTheOriginalFileMode() throws {
        let root = try makeTemporaryDirectory()
        defer { try? FileManager.default.removeItem(at: root) }
        for mode in [0o600, 0o755] {
            let fileURL = root.appendingPathComponent("main-\(String(mode, radix: 8)).tex")
            try "baseline".write(to: fileURL, atomically: true, encoding: .utf8)
            try FileManager.default.setAttributes([.posixPermissions: mode], ofItemAtPath: fileURL.path)

            let save = FoundationAtomicDocumentStore().save(
                text: "edit",
                to: fileURL,
                expectedBaselineHash: .hashing("baseline")
            )

            XCTAssertEqual(save, .saved(PersistedDocument(text: "edit")))
            let attributes = try FileManager.default.attributesOfItem(atPath: fileURL.path)
            XCTAssertEqual((attributes[.posixPermissions] as? NSNumber)?.intValue, mode)
        }
    }

    func testStaleNonUTF8DiskFileRemovesOnlyItsTemporaryFileAndCanBeReplaced() throws {
        let root = try makeTemporaryDirectory()
        defer { try? FileManager.default.removeItem(at: root) }
        let fileURL = root.appendingPathComponent("main.tex")
        let unrelated = root.appendingPathComponent("keep.tmp")
        let latin1 = Data([99, 97, 102, 233, 10])
        try latin1.write(to: fileURL)
        try "unrelated".write(to: unrelated, atomically: true, encoding: .utf8)

        let store = FoundationAtomicDocumentStore()
        let outcome = store.save(
            text: "local",
            to: fileURL,
            expectedBaselineHash: DiskContentHash(rawValue: 1)
        )
        guard case let .staleBaseline(conflict) = outcome else {
            return XCTFail("Expected stale baseline for non-UTF-8 disk file, got \(outcome)")
        }
        XCTAssertEqual(conflict.observedDisk?.hash, DiskContentHash.hashing(latin1))
        XCTAssertEqual(try Data(contentsOf: fileURL), latin1)
        XCTAssertEqual(try String(contentsOf: unrelated, encoding: .utf8), "unrelated")
        let names = try FileManager.default.contentsOfDirectory(atPath: root.path)
        XCTAssertEqual(Set(names), Set(["main.tex", "keep.tmp"]))

        let replaced = store.save(
            text: "local",
            to: fileURL,
            expectedBaselineHash: conflict.observedDisk?.hash
        )
        XCTAssertEqual(replaced, .saved(PersistedDocument(text: "local")))
        XCTAssertEqual(try String(contentsOf: fileURL, encoding: .utf8), "local")
    }

    func testWrongBaselineNeverOverwritesOrLosesEitherVersion() throws {
        let root = try makeTemporaryDirectory()
        defer { try? FileManager.default.removeItem(at: root) }
        let fileURL = root.appendingPathComponent("chapter.tex")
        try "disk truth".write(to: fileURL, atomically: true, encoding: .utf8)

        let outcome = FoundationAtomicDocumentStore().save(
            text: "valuable local work",
            to: fileURL,
            expectedBaselineHash: .hashing("old baseline")
        )
        guard case let .staleBaseline(conflict) = outcome else {
            return XCTFail("Expected stale baseline, got \(outcome)")
        }
        XCTAssertEqual(conflict.local.text, "valuable local work")
        XCTAssertEqual(conflict.local.hash, .hashing("valuable local work"))
        XCTAssertEqual(conflict.observedDisk?.text, "disk truth")
        XCTAssertEqual(conflict.observedDisk?.hash, .hashing("disk truth"))
        XCTAssertEqual(try String(contentsOf: fileURL, encoding: .utf8), "disk truth")
    }

    func testCommitSaveAtCurrentRevisionBehavesLikeCommitMutation() async throws {
        let session = try makeSession(initialText: "base")
        let edited = try await session.apply(.replaceText("edit"), expectedRevision: 0)

        let committed = try await session.commitSave(
            writtenDiskHash: .hashing("edit"),
            writtenRevision: edited.revision
        )
        XCTAssertEqual(committed.revision, edited.revision + 1)
        XCTAssertEqual(committed.saveState, .clean)
        XCTAssertEqual(committed.diskBaselineHash, .hashing("edit"))
        XCTAssertNil(committed.conflict)

        do {
            _ = try await session.commitSave(
                writtenDiskHash: .hashing("not the content"),
                writtenRevision: committed.revision
            )
            XCTFail("Expected a saved-content hash mismatch")
        } catch {
            XCTAssertEqual(
                error as? DocumentSessionError,
                .savedContentHashMismatch(
                    expected: .hashing("edit"),
                    written: .hashing("not the content")
                )
            )
        }
    }

    func testCommitSaveAfterInterleavedEditMovesBaselineAndStaysDirty() async throws {
        let session = try makeSession(initialText: "v0")
        // Revision 1's text is what the in-flight write put on disk.
        let written = try await session.apply(.replaceText("v1"), expectedRevision: 0)
        // A keystroke lands while the file is still being written.
        let edited = try await session.apply(
            .replaceText("v2"),
            expectedRevision: written.revision
        )

        let committed = try await session.commitSave(
            writtenDiskHash: .hashing(written.text),
            writtenRevision: written.revision
        )
        XCTAssertEqual(committed.revision, edited.revision + 1)
        XCTAssertEqual(committed.diskBaselineHash, .hashing("v1"))
        XCTAssertEqual(committed.contentHash, .hashing("v2"))
        XCTAssertEqual(committed.text, "v2")
        XCTAssertEqual(committed.saveState, .dirty)
        XCTAssertNil(committed.conflict)
    }

    func testCommitSaveLosesToAConflictRecordedMidWrite() async throws {
        let session = try makeSession(initialText: "base")
        let written = try await session.apply(.replaceText("edit"), expectedRevision: 0)
        let observed = DiskContentHash.hashing("external")
        let conflicted = try await session.apply(
            .recordExternalChange(observedDiskHash: observed),
            expectedRevision: written.revision
        )

        let committed = try await session.commitSave(
            writtenDiskHash: .hashing(written.text),
            writtenRevision: written.revision
        )
        // Everything untouched: no baseline move, no revision bump.
        XCTAssertEqual(committed, conflicted)
        XCTAssertEqual(committed.saveState, .conflicted)
        XCTAssertEqual(committed.diskBaselineHash, .hashing("base"))
    }

    func testCommitSaveWithFutureRevisionThrows() async throws {
        let session = try makeSession(initialText: "base")
        let snapshot = await session.snapshot()
        do {
            _ = try await session.commitSave(
                writtenDiskHash: .hashing("base"),
                writtenRevision: snapshot.revision + 1
            )
            XCTFail("Expected a stale revision error")
        } catch {
            XCTAssertEqual(
                error as? DocumentSessionError,
                .staleRevision(expected: 1, actual: 0)
            )
        }
    }

    func testApplyTextNeutralAppliesConflictsAtTheCurrentRevision() async throws {
        let session = try makeSession(initialText: "base")
        _ = try await session.apply(.replaceText("edit"), expectedRevision: 0)
        // A second edit lands between the caller's snapshot and the
        // conflict record — expectedRevision-based apply would throw here.
        _ = try await session.apply(.replaceText("edit again"), expectedRevision: 1)
        let observed = DiskContentHash.hashing("external")

        let conflicted = try await session.applyTextNeutral(
            .recordExternalChange(observedDiskHash: observed)
        )
        let twin = try makeSession(initialText: "base")
        _ = try await twin.apply(.replaceText("edit"), expectedRevision: 0)
        _ = try await twin.apply(.replaceText("edit again"), expectedRevision: 1)
        let expected = try await twin.apply(
            .recordExternalChange(observedDiskHash: observed),
            expectedRevision: 2
        )
        XCTAssertEqual(conflicted, expected)
        XCTAssertEqual(conflicted.saveState, .conflicted)

        for mutation in [
            DocumentMutation.replaceText("x"),
            .commitSave(writtenDiskHash: .hashing("x")),
            .resolveConflict(text: "x", diskBaselineHash: .hashing("x"))
        ] {
            do {
                _ = try await session.applyTextNeutral(mutation)
                XCTFail("Expected notTextNeutral for \(mutation)")
            } catch {
                XCTAssertEqual(error as? DocumentSessionError, .notTextNeutral)
            }
        }
    }

    /// The race the async save pipeline hits at session level: a dirty
    /// session's revision-R text is written to disk, a keystroke lands
    /// before the commit, and the commit must still move the baseline —
    /// otherwise the next save and the file watcher both invent conflicts.
    func testInterleavedEditDuringWriteKeepsBaselineConsistent() async throws {
        let root = try makeTemporaryDirectory()
        defer { try? FileManager.default.removeItem(at: root) }
        let fileURL = root.appendingPathComponent("main.tex")
        try "v0".write(to: fileURL, atomically: true, encoding: .utf8)
        let session = try makeSession(initialText: "v0")
        let store = FoundationAtomicDocumentStore()

        let written = try await session.apply(.replaceText("v1"), expectedRevision: 0)
        guard case .saved = store.save(
            text: written.text,
            to: fileURL,
            expectedBaselineHash: written.diskBaselineHash
        ) else {
            return XCTFail("Expected the revision-1 write to succeed")
        }

        _ = try await session.apply(.replaceText("v2"), expectedRevision: written.revision)
        let committed = try await session.commitSave(
            writtenDiskHash: .hashing(written.text),
            writtenRevision: written.revision
        )
        XCTAssertNil(committed.conflict)
        XCTAssertEqual(committed.diskBaselineHash, .hashing("v1"))
        XCTAssertEqual(committed.saveState, .dirty)

        // The follow-up save must see disk == baseline — no false conflict.
        let resave = store.save(
            text: committed.text,
            to: fileURL,
            expectedBaselineHash: committed.diskBaselineHash
        )
        guard case .saved = resave else {
            return XCTFail("Expected a clean re-save, got \(resave)")
        }
    }

    /// The write serializer's shape, exercised without AppKit: each
    /// enqueued write awaits the previous task (commit included), then
    /// re-reads the session before touching disk.
    func testSerializedWritesLeaveNewestTextOnDisk() async throws {
        let root = try makeTemporaryDirectory()
        defer { try? FileManager.default.removeItem(at: root) }
        let fileURL = root.appendingPathComponent("main.tex")
        try "v0".write(to: fileURL, atomically: true, encoding: .utf8)
        let session = try makeSession(initialText: "v0")
        let store = FoundationAtomicDocumentStore()

        var queue: Task<Void, Never>?
        func enqueue() {
            let previous = queue
            queue = Task {
                await previous?.value
                let snapshot = await session.snapshot()
                guard snapshot.saveState == .dirty else { return }
                if case let .saved(document) = store.save(
                    text: snapshot.text,
                    to: fileURL,
                    expectedBaselineHash: snapshot.diskBaselineHash
                ) {
                    _ = try? await session.commitSave(
                        writtenDiskHash: document.hash,
                        writtenRevision: snapshot.revision
                    )
                }
            }
        }

        _ = try await session.apply(.replaceText("v1"), expectedRevision: 0)
        enqueue()
        // The edit may race the first write's commit; retry on a stale
        // base until it lands (staleRevision is the only possible error).
        var applied = false
        for _ in 0 ..< 100 where !applied {
            let current = await session.snapshot()
            applied = (try? await session.apply(
                .replaceText("v2"),
                expectedRevision: current.revision
            )) != nil
        }
        XCTAssertTrue(applied)
        enqueue()
        await queue?.value

        XCTAssertEqual(try String(contentsOf: fileURL, encoding: .utf8), "v2")
        let snapshot = await session.snapshot()
        XCTAssertEqual(snapshot.diskBaselineHash, .hashing("v2"))
        XCTAssertEqual(snapshot.saveState, .clean)
    }

    /// A keep-mine write that lands after an interleaved edit must still
    /// clear the conflict it was issued to resolve — that conflict is the
    /// session's own, not a different one that should win.
    func testCommitSaveResolvingSameConflictWithInterleavedEdit() async throws {
        let session = try makeSession(initialText: "base")
        _ = try await session.apply(.replaceText("mine"), expectedRevision: 0)
        let conflicted = try await session.apply(
            .recordExternalChange(observedDiskHash: .hashing("external")),
            expectedRevision: 1
        )
        let conflict = try XCTUnwrap(conflicted.conflict)
        // A keystroke lands while the keep-mine write is still in flight.
        _ = try await session.apply(
            .replaceText("mine plus typing"),
            expectedRevision: conflicted.revision
        )

        let committed = try await session.commitSave(
            writtenDiskHash: .hashing("mine"),
            writtenRevision: conflicted.revision,
            resolving: conflict
        )
        XCTAssertNil(committed.conflict)
        XCTAssertEqual(committed.diskBaselineHash, .hashing("mine"))
        XCTAssertEqual(committed.text, "mine plus typing")
        XCTAssertEqual(committed.saveState, .dirty)
        XCTAssertEqual(committed.revision, conflicted.revision + 2)
    }

    /// A conflict recorded after the resolving write started is a
    /// different conflict: it still wins and leaves the session untouched.
    func testCommitSaveResolvingLosesToADifferentConflict() async throws {
        let session = try makeSession(initialText: "base")
        _ = try await session.apply(.replaceText("mine"), expectedRevision: 0)
        let conflicted = try await session.apply(
            .recordExternalChange(observedDiskHash: .hashing("external")),
            expectedRevision: 1
        )
        let conflict = try XCTUnwrap(conflicted.conflict)
        // Mid-write: another resolution lands, then a fresh conflict.
        _ = try await session.apply(
            .resolveConflict(text: "adopted", diskBaselineHash: .hashing("external")),
            expectedRevision: conflicted.revision
        )
        let reconflicted = try await session.apply(
            .recordExternalChange(observedDiskHash: .hashing("external-2")),
            expectedRevision: conflicted.revision + 1
        )

        let committed = try await session.commitSave(
            writtenDiskHash: .hashing("mine"),
            writtenRevision: conflicted.revision,
            resolving: conflict
        )
        XCTAssertEqual(committed, reconflicted)
        XCTAssertEqual(committed.saveState, .conflicted)
        XCTAssertEqual(committed.diskBaselineHash, .hashing("external"))
    }

    /// R05: Keep Mine after the file was deleted externally recreates it
    /// with the editor's text instead of failing on every retry.
    func testKeepMineRecreatesAnExternallyDeletedFile() async throws {
        let root = try makeTemporaryDirectory()
        defer { try? FileManager.default.removeItem(at: root) }
        let fileURL = root.appendingPathComponent("main.tex")
        try Data("base".utf8).write(to: fileURL)
        let session = try makeSession(initialText: "base")
        _ = try await session.apply(.replaceText("mine"), expectedRevision: 0)
        try FileManager.default.removeItem(at: fileURL)
        _ = try await session.applyTextNeutral(.recordExternalChange(observedDiskHash: nil))

        let snapshot = await session.snapshot()
        let conflict = try XCTUnwrap(snapshot.conflict)
        let outcome = FoundationAtomicDocumentStore().save(
            text: snapshot.text,
            to: fileURL,
            expectedBaselineHash: conflict.observedDisk
        )

        XCTAssertEqual(outcome, .saved(PersistedDocument(text: "mine")))
        XCTAssertEqual(try String(contentsOf: fileURL, encoding: .utf8), "mine")
    }

    /// An empty file that is present stays distinct from a deleted one:
    /// Keep Mine replaces it, and a later deletion is still caught.
    func testKeepMineOverAnEmptyFileRequiresItToStillExist() async throws {
        let root = try makeTemporaryDirectory()
        defer { try? FileManager.default.removeItem(at: root) }
        let fileURL = root.appendingPathComponent("main.tex")
        try Data().write(to: fileURL)
        let session = try makeSession(initialText: "base")
        _ = try await session.apply(.replaceText("mine"), expectedRevision: 0)
        _ = try await session.applyTextNeutral(.recordExternalChange(observedDiskHash: .hashing("")))
        let conflictSnapshot = await session.snapshot()
        let conflict = try XCTUnwrap(conflictSnapshot.conflict)
        let store = FoundationAtomicDocumentStore()

        try FileManager.default.removeItem(at: fileURL)
        guard case .staleBaseline = store.save(text: "mine", to: fileURL, expectedBaselineHash: conflict.observedDisk) else {
            return XCTFail("a deletion after the empty file was observed must collide")
        }
        try Data().write(to: fileURL)
        XCTAssertEqual(
            store.save(text: "mine", to: fileURL, expectedBaselineHash: conflict.observedDisk),
            .saved(PersistedDocument(text: "mine"))
        )
    }

    /// R05: the disk moved from B to C while the conflict was showing. The
    /// failed Keep Mine records C, so the next Keep Mine replaces C.
    func testKeepMineRetryTargetsTheLatestObservedDisk() async throws {
        let root = try makeTemporaryDirectory()
        defer { try? FileManager.default.removeItem(at: root) }
        let fileURL = root.appendingPathComponent("main.tex")
        try Data("B".utf8).write(to: fileURL)
        let session = try makeSession(initialText: "base")
        _ = try await session.apply(.replaceText("mine"), expectedRevision: 0)
        _ = try await session.applyTextNeutral(.recordExternalChange(observedDiskHash: .hashing("B")))
        try Data("C".utf8).write(to: fileURL)
        let store = FoundationAtomicDocumentStore()

        let firstSnapshot = await session.snapshot()
        let first = try XCTUnwrap(firstSnapshot.conflict)
        guard case let .staleBaseline(collision) = store.save(text: "mine", to: fileURL, expectedBaselineHash: first.observedDisk) else {
            return XCTFail("Keep Mine against B must collide with C")
        }
        _ = try await session.applyTextNeutral(
            .recordSaveConflict(observedDiskHash: try XCTUnwrap(collision.observedDisk).hash)
        )

        let retrySnapshot = await session.snapshot()
        let retry = try XCTUnwrap(retrySnapshot.conflict)
        XCTAssertEqual(
            store.save(text: "mine", to: fileURL, expectedBaselineHash: retry.observedDisk),
            .saved(PersistedDocument(text: "mine"))
        )
    }

    /// R09: rename needs only the folder's write permission, so a save
    /// could replace a file the user cannot write. It must refuse instead.
    func testSaveRefusesToReplaceAReadOnlyFile() throws {
        let root = try makeTemporaryDirectory()
        defer {
            try? FileManager.default.setAttributes([.posixPermissions: 0o644], ofItemAtPath: root.appendingPathComponent("main.tex").path)
            try? FileManager.default.removeItem(at: root)
        }
        let fileURL = root.appendingPathComponent("main.tex")
        try Data("original".utf8).write(to: fileURL)
        try FileManager.default.setAttributes([.posixPermissions: 0o444], ofItemAtPath: fileURL.path)

        let outcome = FoundationAtomicDocumentStore().save(
            text: "draft",
            to: fileURL,
            expectedBaselineHash: .hashing("original")
        )

        XCTAssertEqual(outcome, .permissionFailure(path: fileURL.path))
        XCTAssertEqual(try String(contentsOf: fileURL, encoding: .utf8), "original")
    }

    func testSaveWorksForNamesUpToTheFileSystemLimit() throws {
        let root = try makeTemporaryDirectory()
        defer { try? FileManager.default.removeItem(at: root) }
        let store = FoundationAtomicDocumentStore()
        var names: [String] = []
        for length in [184, 224, 255] {
            names.append(String(repeating: "a", count: length - 4) + ".tex")
            names.append(String(repeating: "π", count: (length - 4) / 2) + String(repeating: "b", count: length % 2) + ".tex")
        }

        for name in names {
            XCTAssert([184, 224, 255].contains(name.utf8.count), "\(name.utf8.count)")
            let fileURL = root.appendingPathComponent(name)
            try "baseline".write(to: fileURL, atomically: false, encoding: .utf8)

            XCTAssertEqual(
                store.save(text: "edit", to: fileURL, expectedBaselineHash: .hashing("baseline")),
                .saved(PersistedDocument(text: "edit")), "\(name.utf8.count) bytes"
            )
            XCTAssertEqual(
                store.save(text: "second", to: fileURL, expectedBaselineHash: .hashing("edit"), inside: root),
                .saved(PersistedDocument(text: "second")), "\(name.utf8.count) bytes inside root"
            )
            guard case .staleBaseline = store.save(text: "late", to: fileURL, expectedBaselineHash: .hashing("edit")) else {
                return XCTFail("Expected stale baseline for \(name.utf8.count) bytes")
            }
            XCTAssertEqual(try String(contentsOf: fileURL, encoding: .utf8), "second")
        }

        let longest = String(repeating: "c", count: 251) + ".bib"
        let target = root.appendingPathComponent(longest)
        let link = root.appendingPathComponent(String(repeating: "d", count: 251) + ".bib")
        try "baseline".write(to: target, atomically: false, encoding: .utf8)
        try FileManager.default.createSymbolicLink(atPath: link.path, withDestinationPath: longest)
        XCTAssertEqual(
            store.save(text: "linked", to: link, expectedBaselineHash: .hashing("baseline")),
            .saved(PersistedDocument(text: "linked"))
        )
        XCTAssertEqual(try String(contentsOf: target, encoding: .utf8), "linked")
        XCTAssertEqual(try FileManager.default.destinationOfSymbolicLink(atPath: link.path), longest)

        let remaining = try FileManager.default.contentsOfDirectory(atPath: root.path)
        XCTAssertEqual(Set(remaining), Set(names + [longest, link.lastPathComponent]))
    }

    /// MAC-09: a pipe put where a document was must fail Save and reload
    /// at once and stay a pipe; a blocking open would hold the mirror's
    /// write gate until something wrote to it.
    func testSaveAndLoadRefuseAPipeWithoutWaitingForAWriter() throws {
        let root = try makeTemporaryDirectory()
        defer { try? FileManager.default.removeItem(at: root) }
        let fifo = root.appendingPathComponent("main.tex")
        XCTAssertEqual(mkfifo(fifo.path, 0o644), 0)
        let store = FoundationAtomicDocumentStore()

        XCTAssertEqual(
            finishesPromptly(unblocking: fifo) { store.save(text: "draft", to: fifo, expectedBaselineHash: .hashing("original")) },
            .interruptedWrite(path: fifo.path)
        )
        XCTAssertEqual(
            finishesPromptly(unblocking: fifo) { store.save(text: "draft", to: fifo, expectedBaselineHash: .hashing("original"), inside: root) },
            .interruptedWrite(path: fifo.path)
        )
        XCTAssertEqual(
            finishesPromptly(unblocking: fifo) { store.load(from: fifo, expectedBaselineHash: nil) },
            .interruptedWrite(path: fifo.path)
        )
        let link = root.appendingPathComponent("link.tex")
        try FileManager.default.createSymbolicLink(at: link, withDestinationURL: fifo)
        XCTAssertEqual(
            finishesPromptly(unblocking: fifo) { store.save(text: "draft", to: link, expectedBaselineHash: .hashing("original")) },
            .interruptedWrite(path: link.path)
        )
        var info = stat()
        XCTAssertEqual(lstat(fifo.path, &info), 0)
        XCTAssertEqual(info.st_mode & S_IFMT, S_IFIFO)
        XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: root.path).sorted(), ["link.tex", "main.tex"])
    }

    func testRegularFileReadRefusesEverythingButARegularFile() throws {
        let root = try makeTemporaryDirectory()
        defer { try? FileManager.default.removeItem(at: root) }
        let file = root.appendingPathComponent("refs.bib")
        try Data("@misc{a}".utf8).write(to: file)
        let fifo = root.appendingPathComponent("pipe.bib")
        XCTAssertEqual(mkfifo(fifo.path, 0o644), 0)
        let linkToFifo = root.appendingPathComponent("link.bib")
        try FileManager.default.createSymbolicLink(at: linkToFifo, withDestinationURL: fifo)
        let linkToFile = root.appendingPathComponent("alias.bib")
        try FileManager.default.createSymbolicLink(at: linkToFile, withDestinationURL: file)

        XCTAssertEqual(try RegularFile.read(file), Data("@misc{a}".utf8))
        XCTAssertEqual(try RegularFile.read(linkToFile), Data("@misc{a}".utf8))
        for refused in [fifo, linkToFifo, root] {
            XCTAssertThrowsError(try finishesPromptly(unblocking: fifo) { Result { try RegularFile.read(refused) } }?.get()) {
                XCTAssertEqual($0 as? RegularFile.ReadError, .notRegularFile, refused.lastPathComponent)
            }
        }
        XCTAssertThrowsError(try RegularFile.read(file, maxBytes: 7)) {
            XCTAssertEqual($0 as? RegularFile.ReadError, .tooLarge)
        }
        XCTAssertEqual(try RegularFile.read(file, maxBytes: 8).count, 8)
        XCTAssertThrowsError(try RegularFile.read(root.appendingPathComponent("missing.bib"))) {
            XCTAssertEqual($0 as? RegularFile.ReadError, .system(ENOENT))
        }

        let folder = open(root.path, O_RDONLY | O_DIRECTORY)
        defer { close(folder) }
        XCTAssertEqual(try RegularFile.read(named: "refs.bib", in: folder), Data("@misc{a}".utf8))
        XCTAssertNil(try RegularFile.read(named: "missing.bib", in: folder))
        // A link is never followed by name, even to a regular file.
        XCTAssertThrowsError(try RegularFile.read(named: "alias.bib", in: folder)) {
            XCTAssertEqual($0 as? RegularFile.ReadError, .notRegularFile)
        }
        XCTAssertThrowsError(try finishesPromptly(unblocking: fifo) { Result { try RegularFile.read(named: "pipe.bib", in: folder) } }?.get()) {
            XCTAssertEqual($0 as? RegularFile.ReadError, .notRegularFile)
        }
    }

    /// Runs `body` on a thread and fails the test if it takes over two
    /// seconds, then opens `fifo` for writing so a blocked reader returns.
    private func finishesPromptly<T>(unblocking fifo: URL, _ body: @escaping @Sendable () -> T) -> T? {
        let box = ResultBox<T>()
        let done = DispatchSemaphore(value: 0)
        Thread {
            box.value = body()
            done.signal()
        }.start()
        if done.wait(timeout: .now() + 2) == .timedOut {
            XCTFail("Blocked on \(fifo.lastPathComponent)")
            let writer = open(fifo.path, O_WRONLY | O_NONBLOCK)
            if writer >= 0 { close(writer) }
            done.wait()
        }
        return box.value
    }

    func testKeepMineRecreatesMissingParentFolder() throws {
        let root = try makeTemporaryDirectory()
        defer { try? FileManager.default.removeItem(at: root) }
        let nested = root.appendingPathComponent("chapters/intro.tex")
        let store = FoundationAtomicDocumentStore()

        guard case let .staleBaseline(conflict) = store.save(
            text: "mine",
            to: nested,
            expectedBaselineHash: .hashing("previous")
        ) else {
            return XCTFail("Expected staleBaseline when parent folder disappeared")
        }
        XCTAssertNil(conflict.observedDisk)

        let outcome = store.save(text: "mine", to: nested, expectedBaselineHash: nil)
        XCTAssertEqual(outcome, .saved(PersistedDocument(text: "mine")))
        XCTAssertEqual(try String(contentsOf: nested, encoding: .utf8), "mine")
    }

    /// R11M-10: a file that starts with a byte order mark is saved without a false conflict, and keeps
    /// the mark. macOS 26 leaves the mark out of the text it reads and macOS 15 keeps it.
    func testAByteOrderMarkIsNoConflictAndStaysInTheFile() async throws {
        let mark: [UInt8] = [0xEF, 0xBB, 0xBF]
        for (reader, prefix) in [("dropped", ""), ("kept", "\u{FEFF}")] {
            for hardLinked in [false, true] {
                let root = try makeTemporaryDirectory()
                defer { try? FileManager.default.removeItem(at: root) }
                let url = root.appendingPathComponent("main.tex")
                try Data(mark + Array("one\n".utf8)).write(to: url)
                if hardLinked { try FileManager.default.linkItem(at: url, to: root.appendingPathComponent("link.tex")) }
                let registry = DocumentSessionRegistry()
                let file = ProjectFile(
                    documentID: try StableDocumentID(rawValue: "main"), path: try NormalizedRelativePath(rawValue: "main.tex")
                )
                let session = try await registry.open(projectRoot: root, file: file, diskText: prefix + "one\n")
                var snapshot = await session.snapshot()
                for text in ["two\n", "three\n"] {
                    snapshot = try await session.apply(.replaceText(prefix + text), expectedRevision: snapshot.revision)
                    guard case let .saved(document) = FoundationAtomicDocumentStore().save(
                        text: snapshot.text, to: url, expectedBaselineHash: snapshot.diskBaselineHash
                    ) else { return XCTFail("the mark \(reader) by the reader, hard link \(hardLinked): false conflict") }
                    snapshot = try await session.apply(.commitSave(writtenDiskHash: document.hash), expectedRevision: snapshot.revision)
                    XCTAssertEqual(snapshot.saveState, .clean)
                    XCTAssertEqual([UInt8](try Data(contentsOf: url)), mark + Array(text.utf8), reader)
                }
                // An edit made by another program is still a conflict.
                try Data(mark + Array("other\n".utf8)).write(to: url)
                guard case .staleBaseline = FoundationAtomicDocumentStore().save(
                    text: "four\n", to: url, expectedBaselineHash: snapshot.diskBaselineHash
                ) else { return XCTFail("the outside edit was overwritten") }
            }
        }
    }

    func testSavePreservesHardLinkedSiblingAndInode() throws {
        let root = try makeTemporaryDirectory()
        defer { try? FileManager.default.removeItem(at: root) }
        let shared = root.appendingPathComponent("library.bib")
        let linked = root.appendingPathComponent("refs.bib")
        try "@book{a}\n".write(to: shared, atomically: true, encoding: .utf8)
        XCTAssertEqual(link(shared.path, linked.path), 0)

        var before = stat()
        XCTAssertEqual(stat(linked.path, &before), 0)
        XCTAssertEqual(before.st_nlink, 2)

        let store = FoundationAtomicDocumentStore()
        guard case .staleBaseline = store.save(
            text: "wrong",
            to: linked,
            expectedBaselineHash: .hashing("stale")
        ) else {
            return XCTFail("Hard-linked save must still check baseline")
        }
        XCTAssertEqual(try String(contentsOf: shared, encoding: .utf8), "@book{a}\n")

        let outcome = store.save(
            text: "@book{a}\n@book{b}\n",
            to: linked,
            expectedBaselineHash: .hashing("@book{a}\n")
        )
        XCTAssertEqual(outcome, .saved(PersistedDocument(text: "@book{a}\n@book{b}\n")))

        var after = stat()
        XCTAssertEqual(stat(linked.path, &after), 0)
        XCTAssertEqual(after.st_ino, before.st_ino)
        XCTAssertEqual(after.st_nlink, 2)
        XCTAssertEqual(try String(contentsOf: shared, encoding: .utf8), "@book{a}\n@book{b}\n")
    }

    func testSaveInReadOnlyFolderReturnsPermissionFailureWithoutModifyingDisk() throws {
        let root = try makeTemporaryDirectory()
        let folder = root.appendingPathComponent("shared", isDirectory: true)
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        let readOnlyFile = folder.appendingPathComponent("readonly.tex")
        let missingFile = folder.appendingPathComponent("new.tex")
        try "old\n".write(to: readOnlyFile, atomically: true, encoding: .utf8)
        XCTAssertEqual(chmod(readOnlyFile.path, 0o444), 0)
        XCTAssertEqual(chmod(folder.path, 0o555), 0)
        defer {
            _ = chmod(folder.path, 0o755)
            _ = chmod(readOnlyFile.path, 0o644)
            try? FileManager.default.removeItem(at: root)
        }
        try XCTSkipIf(FileManager.default.isWritableFile(atPath: folder.path), "running as root")

        let store = FoundationAtomicDocumentStore()
        XCTAssertEqual(
            store.save(text: "updated\n", to: readOnlyFile, expectedBaselineHash: .hashing("old\n")),
            .permissionFailure(path: readOnlyFile.path)
        )
        XCTAssertEqual(try String(contentsOf: readOnlyFile, encoding: .utf8), "old\n")

        XCTAssertEqual(
            store.save(text: "created\n", to: missingFile, expectedBaselineHash: nil),
            .permissionFailure(path: missingFile.path)
        )
        XCTAssertFalse(FileManager.default.fileExists(atPath: missingFile.path))
    }

    /// R14M-39: a writable existing regular file inside a read-only folder falls back
    /// to checked in-place writing, preserving baseline verification, inode, and BOM.
    func testSaveWritableFileInReadOnlyFolderUsesCheckedInPlaceWrite() throws {
        let root = try makeTemporaryDirectory()
        let folder = root.appendingPathComponent("shared", isDirectory: true)
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        let fileURL = folder.appendingPathComponent("main.tex")
        let bomURL = folder.appendingPathComponent("bom.tex")
        let mark = DiskContentHash.byteOrderMark
        try "old\n".write(to: fileURL, atomically: true, encoding: .utf8)
        try Data(mark + Array("v1\n".utf8)).write(to: bomURL)
        XCTAssertEqual(chmod(fileURL.path, 0o644), 0)
        XCTAssertEqual(chmod(bomURL.path, 0o644), 0)
        XCTAssertEqual(chmod(folder.path, 0o555), 0)
        defer {
            _ = chmod(folder.path, 0o755)
            try? FileManager.default.removeItem(at: root)
        }
        try XCTSkipIf(FileManager.default.isWritableFile(atPath: folder.path), "running as root")

        var before = stat()
        XCTAssertEqual(stat(fileURL.path, &before), 0)

        let store = FoundationAtomicDocumentStore()
        guard case .staleBaseline = store.save(
            text: "wrong\n",
            to: fileURL,
            expectedBaselineHash: .hashing("stale\n")
        ) else {
            return XCTFail("Expected staleBaseline before modifying a writable file in a read-only folder")
        }
        XCTAssertEqual(try String(contentsOf: fileURL, encoding: .utf8), "old\n")

        XCTAssertEqual(
            store.save(text: "updated\n", to: fileURL, expectedBaselineHash: .hashing("old\n")),
            .saved(PersistedDocument(text: "updated\n"))
        )
        XCTAssertEqual(try String(contentsOf: fileURL, encoding: .utf8), "updated\n")
        var after = stat()
        XCTAssertEqual(stat(fileURL.path, &after), 0)
        XCTAssertEqual(after.st_ino, before.st_ino)

        XCTAssertEqual(
            store.save(text: "v2\n", to: bomURL, expectedBaselineHash: .hashing("v1\n")),
            .saved(PersistedDocument(text: "v2\n"))
        )
        XCTAssertEqual([UInt8](try Data(contentsOf: bomURL)), mark + Array("v2\n".utf8))

        // Background cross-project saves (`inside: root`) still require a writable
        // containing folder so locked directories are not silently mutated in place.
        XCTAssertEqual(
            store.save(text: "batch\n", to: fileURL, expectedBaselineHash: .hashing("updated\n"), inside: root),
            .permissionFailure(path: fileURL.path)
        )
        XCTAssertEqual(try String(contentsOf: fileURL, encoding: .utf8), "updated\n")
    }

    func testSaveRefusesOversizedDocumentPastReaderLimit() throws {
        let root = try makeTemporaryDirectory()
        defer { try? FileManager.default.removeItem(at: root) }
        let fileURL = root.appendingPathComponent("big.tex")
        try "small".write(to: fileURL, atomically: true, encoding: .utf8)

        let store = FoundationAtomicDocumentStore(maxTextBytes: 10)
        XCTAssertEqual(
            store.save(text: "12345678901", to: fileURL, expectedBaselineHash: .hashing("small")),
            .interruptedWrite(path: fileURL.path)
        )
        XCTAssertEqual(try String(contentsOf: fileURL, encoding: .utf8), "small")
        XCTAssertEqual(
            store.save(text: "1234567890", to: fileURL, expectedBaselineHash: .hashing("small")),
            .saved(PersistedDocument(text: "1234567890"))
        )
        XCTAssertEqual(FoundationAtomicDocumentStore().maxTextBytes, ProjectSearch.maxTextBytes)
    }

    func testRecordExternalChangeMatchingContentHashLeavesSessionClean() async throws {
        let session = try makeSession(initialText: "A")
        let dirty = try await session.apply(.replaceText("B"), expectedRevision: 0)
        XCTAssertEqual(dirty.saveState, .dirty)

        let reconciled = try await session.applyTextNeutral(
            .recordExternalChange(observedDiskHash: .hashing("B"))
        )
        XCTAssertEqual(reconciled.saveState, .clean)
        XCTAssertNil(reconciled.conflict)
        XCTAssertEqual(reconciled.diskBaselineHash, .hashing("B"))

        _ = try await session.apply(.replaceText("C"), expectedRevision: reconciled.revision)
        let conflicted = try await session.applyTextNeutral(
            .recordExternalChange(observedDiskHash: .hashing("D"))
        )
        XCTAssertEqual(conflicted.saveState, .conflicted)
        let cleared = try await session.applyTextNeutral(
            .recordExternalChange(observedDiskHash: .hashing("C"))
        )
        XCTAssertEqual(cleared.saveState, .clean)
        XCTAssertNil(cleared.conflict)
    }

    func testDistinctUnicodeNormalizationPathsKeepSeparateSessions() async throws {
        let root = try makeTemporaryDirectory()
        defer { try? FileManager.default.removeItem(at: root) }
        let registry = DocumentSessionRegistry()
        let nfc = ProjectFile(
            documentID: try StableDocumentID(rawValue: "nfc"),
            path: try NormalizedRelativePath(rawValue: "\u{00E9}.tex")
        )
        let nfd = ProjectFile(
            documentID: try StableDocumentID(rawValue: "nfd"),
            path: try NormalizedRelativePath(rawValue: "e\u{0301}.tex")
        )

        let first = try await registry.open(projectRoot: root, file: nfc, initialText: "NFC")
        let second = try await registry.open(projectRoot: root, file: nfd, initialText: "NFD")
        XCTAssertFalse(first === second)
        let firstText = await first.snapshot().text
        let secondText = await second.snapshot().text
        XCTAssertEqual(firstText, "NFC")
        XCTAssertEqual(secondText, "NFD")
    }

    func testRegistryCloseRetiresSessionAndDropsMembership() async throws {
        let root = try makeTemporaryDirectory()
        defer { try? FileManager.default.removeItem(at: root) }
        let registry = DocumentSessionRegistry()
        let file = ProjectFile(
            documentID: try StableDocumentID(rawValue: "main"),
            path: try NormalizedRelativePath(rawValue: "main.tex")
        )

        let session = try await registry.open(projectRoot: root, file: file, initialText: "draft")
        XCTAssertFalse(session.isRetired)
        let containedBefore = try await registry.contains(projectRoot: root, session: session)
        XCTAssertTrue(containedBefore)

        let closed = try await registry.close(projectRoot: root, session: session)
        XCTAssertTrue(closed)
        XCTAssertTrue(session.isRetired)
        let containedAfter = try await registry.contains(projectRoot: root, session: session)
        XCTAssertFalse(containedAfter)
    }

    func testDirectorySyncFailureAfterRenameStillCommitsBaseline() throws {
        let root = try makeTemporaryDirectory()
        defer { try? FileManager.default.removeItem(at: root) }
        let fileURL = root.appendingPathComponent("main.tex")
        try "v0".write(to: fileURL, atomically: true, encoding: .utf8)

        let store = FoundationAtomicDocumentStore(directorySync: { _ in EIO })
        let outcome = store.save(text: "v1", to: fileURL, expectedBaselineHash: .hashing("v0"))
        XCTAssertEqual(
            outcome,
            .saved(PersistedDocument(text: "v1", directorySynchronized: false))
        )
        XCTAssertEqual(try String(contentsOf: fileURL, encoding: .utf8), "v1")

        let retry = store.save(text: "v2", to: fileURL, expectedBaselineHash: .hashing("v1"))
        XCTAssertEqual(
            retry,
            .saved(PersistedDocument(text: "v2", directorySynchronized: false))
        )
    }

    /// R15M-23: When an external-change conflict observed the exact hash our own
    /// in-flight save just wrote, `commitSave` clears that conflict and advances baseline.
    func testCommitSaveClearsConflictMatchingWrittenDiskHash() async throws {
        let session = try makeSession(initialText: "v0\n")
        let rev1 = try await session.apply(.replaceText("v1\n"), expectedRevision: 0)
        _ = try await session.apply(.replaceText("v2\n"), expectedRevision: rev1.revision)
        let conflicted = try await session.applyTextNeutral(
            .recordExternalChange(observedDiskHash: .hashing("v1\n"))
        )
        XCTAssertEqual(conflicted.saveState, .conflicted)

        let committed = try await session.commitSave(
            writtenDiskHash: .hashing("v1\n"),
            writtenRevision: rev1.revision
        )
        XCTAssertEqual(committed.saveState, .dirty)
        XCTAssertNil(committed.conflict)
        XCTAssertEqual(committed.diskBaselineHash, .hashing("v1\n"))
        XCTAssertEqual(committed.text, "v2\n")
    }

    /// R15M-63: A dangling symlink is not reported as a read-only permission failure.
    func testSaveOverDanglingSymlinkDoesNotReportPermissionFailure() throws {
        let root = try makeTemporaryDirectory()
        defer { try? FileManager.default.removeItem(at: root) }
        let linkURL = root.appendingPathComponent("dangling.tex")
        try FileManager.default.createSymbolicLink(
            atPath: linkURL.path,
            withDestinationPath: root.appendingPathComponent("missing.tex").path
        )
        let store = FoundationAtomicDocumentStore()
        let outcome = store.save(text: "hello\n", to: linkURL, expectedBaselineHash: nil)
        XCTAssertEqual(outcome, .interruptedWrite(path: linkURL.path))

        // Direct contained save over a dangling symlink inside root returns nil (rejected as link).
        let danglingInside = root.appendingPathComponent("dangling2.tex")
        try FileManager.default.createSymbolicLink(
            atPath: danglingInside.path,
            withDestinationPath: "/nonexistent/outside.tex"
        )
        XCTAssertNil(store.save(text: "hello\n", to: danglingInside, expectedBaselineHash: nil, inside: root))
    }

    private func makeTemporaryDirectory() throws -> URL {
        let url = FileManager.default.temporaryDirectory
            .appendingPathComponent("texspark-tests-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: url, withIntermediateDirectories: true)
        return url
    }

    private func makeSession(initialText: String) throws -> DocumentSession {
        DocumentSession(
            file: ProjectFile(
                documentID: try StableDocumentID(rawValue: "main"),
                path: try NormalizedRelativePath(rawValue: "main.tex")
            ),
            initialText: initialText
        )
    }

    /// R16M-01: an in-place write that fails partway (here at a file size limit) puts the old bytes back.
    func testFailedInPlaceSaveRestoresTheOldBytes() throws {
        let root = try makeTemporaryDirectory()
        defer { try? FileManager.default.removeItem(at: root) }
        let url = root.appendingPathComponent("main.tex")
        let sibling = root.appendingPathComponent("link.tex")
        let old = String(repeating: "a", count: 768)
        try Data(old.utf8).write(to: url)
        try FileManager.default.linkItem(at: url, to: sibling)

        #if canImport(Glibc)
        let fileSize = __rlimit_resource_t(RLIMIT_FSIZE.rawValue)
        #else
        let fileSize = RLIMIT_FSIZE
        #endif
        var saved = rlimit()
        XCTAssertEqual(getrlimit(fileSize, &saved), 0)
        let handler = signal(SIGXFSZ, SIG_IGN)
        var small = saved
        small.rlim_cur = 1024
        XCTAssertEqual(setrlimit(fileSize, &small), 0)
        let outcome = FoundationAtomicDocumentStore().save(
            text: String(repeating: "b", count: 2048), to: url, expectedBaselineHash: .hashing(old)
        )
        XCTAssertEqual(setrlimit(fileSize, &saved), 0)
        signal(SIGXFSZ, handler)

        if case .saved = outcome { XCTFail("the write went past the limit") }
        XCTAssertEqual(try Data(contentsOf: url), Data(old.utf8))
        XCTAssertEqual(try Data(contentsOf: sibling), Data(old.utf8))
        // The file is still the version the editor knows, so a retry is no conflict.
        XCTAssertEqual(
            FoundationAtomicDocumentStore().save(text: "new\n", to: url, expectedBaselineHash: .hashing(old)),
            .saved(PersistedDocument(text: "new\n"))
        )
    }

    /// R16M-16: the byte order mark that a file keeps counts toward the size that can be opened again.
    func testSaveCountsTheKeptByteOrderMarkTowardTheLimit() throws {
        let mark = Data(DiskContentHash.byteOrderMark)
        for hardLinked in [false, true] {
            let root = try makeTemporaryDirectory()
            defer { try? FileManager.default.removeItem(at: root) }
            let url = root.appendingPathComponent("big.tex")
            try (mark + Data("small".utf8)).write(to: url)
            if hardLinked { try FileManager.default.linkItem(at: url, to: root.appendingPathComponent("link.tex")) }

            let store = FoundationAtomicDocumentStore(maxTextBytes: 10)
            XCTAssertEqual(
                store.save(text: "12345678", to: url, expectedBaselineHash: .hashing("small")),
                .interruptedWrite(path: url.path)
            )
            XCTAssertEqual(try Data(contentsOf: url), mark + Data("small".utf8))
            XCTAssertEqual(
                store.save(text: "1234567", to: url, expectedBaselineHash: .hashing("small")),
                .saved(PersistedDocument(text: "1234567"))
            )
            XCTAssertEqual(try Data(contentsOf: url).count, 10)
        }
    }
}

private final class ResultBox<T>: @unchecked Sendable {
    var value: T?
}
