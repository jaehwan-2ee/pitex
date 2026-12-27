import Foundation
import ProjectCore
import TexDomain

/// The digest of a document's text. A leading UTF-8 byte order mark does not count: macOS 26 drops
/// it when it reads the text, and the store puts it back when it writes the file.
public struct DiskContentHash: RawRepresentable, Hashable, Codable, Sendable {
    static let byteOrderMark: [UInt8] = [0xEF, 0xBB, 0xBF]

    public let rawValue: UInt64

    public init(rawValue: UInt64) {
        self.rawValue = rawValue
    }

    public static func hashing(_ data: Data) -> Self {
        data.withUnsafeBytes { raw in
            var hash: UInt64 = 14_695_981_039_346_656_037
            for byte in raw.starts(with: byteOrderMark) ? raw.dropFirst(3) : raw[...] {
                hash ^= UInt64(byte)
                hash &*= 1_099_511_628_211
            }
            return Self(rawValue: hash)
        }
    }

    public static func hashing(_ text: String) -> Self {
        func hash(_ bytes: UnsafeBufferPointer<UInt8>) -> UInt64 {
            var hash: UInt64 = 14_695_981_039_346_656_037
            for byte in bytes.starts(with: byteOrderMark) ? bytes.dropFirst(3) : bytes[...] {
                hash ^= UInt64(byte)
                hash &*= 1_099_511_628_211
            }
            return hash
        }
        // Bridged strings iterate .utf8 by transcoding a byte at a time;
        // hashing the contiguous buffer gives the identical FNV-1a digest.
        if let value = text.utf8.withContiguousStorageIfAvailable({ hash($0) }) {
            return Self(rawValue: value)
        }
        var copy = text
        copy.makeContiguousUTF8()
        if let value = copy.utf8.withContiguousStorageIfAvailable({ hash($0) }) {
            return Self(rawValue: value)
        }
        var fallback: UInt64 = 14_695_981_039_346_656_037
        for byte in copy.utf8.starts(with: byteOrderMark) ? copy.utf8.dropFirst(3) : copy.utf8[...] {
            fallback ^= UInt64(byte)
            fallback &*= 1_099_511_628_211
        }
        return Self(rawValue: fallback)
    }
}

extension String {
    /// True when both hold the same UTF-8 bytes, which is what a file holds.
    /// `==` compares canonical equivalence, so "café" spelled with U+00E9
    /// equals one spelled "e" + U+0301 though the files differ.
    public func sameUTF8(_ other: String) -> Bool {
        utf8.elementsEqual(other.utf8)
    }
}

/// `observedDisk` is nil when the file was absent.
public enum DocumentConflict: Hashable, Codable, Sendable {
    case externalModification(
        baseline: DiskContentHash,
        observedDisk: DiskContentHash?
    )
    case saveCollision(
        baseline: DiskContentHash,
        observedDisk: DiskContentHash?
    )
}

extension DocumentConflict {
    /// The disk content a Keep Mine write expects to replace; nil expects no file.
    public var observedDisk: DiskContentHash? {
        switch self {
        case let .externalModification(_, observed), let .saveCollision(_, observed): observed
        }
    }
}

public enum DocumentSaveState: String, Codable, Sendable {
    case clean
    case dirty
    case conflicted
}

public struct DocumentSnapshot: Hashable, Codable, Sendable {
    public let documentID: StableDocumentID
    public let path: NormalizedRelativePath
    public let revision: UInt64
    public let text: String
    public let diskBaselineHash: DiskContentHash
    public let contentHash: DiskContentHash
    public let saveState: DocumentSaveState
    public let conflict: DocumentConflict?

    public init(
        documentID: StableDocumentID,
        path: NormalizedRelativePath,
        revision: UInt64,
        text: String,
        diskBaselineHash: DiskContentHash,
        contentHash: DiskContentHash,
        saveState: DocumentSaveState,
        conflict: DocumentConflict?
    ) {
        self.documentID = documentID
        self.path = path
        self.revision = revision
        self.text = text
        self.diskBaselineHash = diskBaselineHash
        self.contentHash = contentHash
        self.saveState = saveState
        self.conflict = conflict
    }
}

public enum DocumentMutation: Hashable, Sendable {
    case replaceText(String)
    /// A nil hash records that the file was absent.
    case recordExternalChange(observedDiskHash: DiskContentHash?)
    case recordSaveConflict(observedDiskHash: DiskContentHash?)
    case commitSave(writtenDiskHash: DiskContentHash)
    case resolveConflict(text: String, diskBaselineHash: DiskContentHash)
}

public enum DocumentSessionError: Error, Equatable, Sendable {
    case staleRevision(expected: UInt64, actual: UInt64)
    case savedContentHashMismatch(expected: DiskContentHash, written: DiskContentHash)
    case revisionExhausted
    case notTextNeutral
}

public actor DocumentSession {
    public nonisolated let documentID: StableDocumentID
    public nonisolated let path: NormalizedRelativePath
    /// This session object, apart from any other session of the same file
    /// (two windows can each open one); names its crash-recovery copy.
    public nonisolated let instanceID = UUID()
    private nonisolated let retiredFlag = RetirementFlag()

    /// Marks this session as permanently closed or discarded so queued or
    /// in-flight writes (e.g. Save All racing Don't Save) never write it.
    public nonisolated func retire() {
        retiredFlag.retire()
    }

    /// True once `retire()` has been called (including via `DocumentSessionRegistry.close`).
    public nonisolated var isRetired: Bool {
        retiredFlag.isRetired
    }

    private var revision: UInt64
    private var text: String
    private var diskBaselineHash: DiskContentHash
    private var conflict: DocumentConflict?
    /// Cached hash of `text`; recomputed only where `text` is assigned so
    /// snapshot() stops re-hashing the whole document per call.
    private var contentHash: DiskContentHash

    public init(
        file: ProjectFile,
        initialText: String,
        diskBaselineHash: DiskContentHash? = nil
    ) {
        self.documentID = file.documentID
        self.path = file.path
        self.revision = 0
        self.text = initialText
        self.diskBaselineHash = diskBaselineHash ?? .hashing(initialText)
        self.contentHash = .hashing(initialText)
        self.conflict = nil
    }

    public func snapshot() -> DocumentSnapshot {
        makeSnapshot()
    }

    @discardableResult
    public func apply(
        _ mutation: DocumentMutation,
        expectedRevision: UInt64
    ) throws -> DocumentSnapshot {
        guard expectedRevision == revision else {
            throw DocumentSessionError.staleRevision(
                expected: expectedRevision,
                actual: revision
            )
        }
        guard revision < UInt64.max else {
            throw DocumentSessionError.revisionExhausted
        }

        switch mutation {
        case let .replaceText(replacement):
            text = replacement
            contentHash = .hashing(replacement)

        case let .recordExternalChange(observedDiskHash):
            if let observedDiskHash, observedDiskHash == contentHash {
                diskBaselineHash = observedDiskHash
                conflict = nil
            } else if observedDiskHash != diskBaselineHash && conflict == nil {
                conflict = .externalModification(
                    baseline: diskBaselineHash,
                    observedDisk: observedDiskHash
                )
            }

        case let .recordSaveConflict(observedDiskHash):
            switch conflict {
            case nil:
                conflict = .saveCollision(
                    baseline: diskBaselineHash,
                    observedDisk: observedDiskHash
                )
            // A Keep Mine write collided again: the disk moved on, so the next one targets what it holds now.
            case let .externalModification(baseline, _):
                conflict = .externalModification(baseline: baseline, observedDisk: observedDiskHash)
            case let .saveCollision(baseline, _):
                conflict = .saveCollision(baseline: baseline, observedDisk: observedDiskHash)
            }

        case let .commitSave(writtenDiskHash):
            let currentHash = contentHash
            guard writtenDiskHash == currentHash else {
                throw DocumentSessionError.savedContentHashMismatch(
                    expected: currentHash,
                    written: writtenDiskHash
                )
            }
            diskBaselineHash = writtenDiskHash
            conflict = nil

        case let .resolveConflict(resolvedText, newDiskBaselineHash):
            text = resolvedText
            contentHash = .hashing(resolvedText)
            diskBaselineHash = newDiskBaselineHash
            conflict = nil
        }

        revision += 1
        return makeSnapshot()
    }

    /// Commits a finished disk write at the session's current revision —
    /// the atomic form of `.commitSave` for writes issued off the main
    /// actor, where edits may land between the write and its commit.
    /// `writtenRevision` is the revision whose text was written to disk:
    /// equal to `revision` behaves exactly like applying `.commitSave`;
    /// lower means the disk holds that revision's text, so its hash
    /// becomes the baseline while the current text stays untouched;
    /// higher is a programmer error. A conflict recorded meanwhile wins
    /// over the commit and leaves the session untouched — unless it is
    /// the conflict named by `resolving`, the very conflict a keep-mine
    /// write resolves, which is cleared along with the baseline move.
    @discardableResult
    public func commitSave(
        writtenDiskHash: DiskContentHash,
        writtenRevision: UInt64,
        resolving conflict: DocumentConflict? = nil
    ) throws -> DocumentSnapshot {
        guard writtenRevision <= revision else {
            throw DocumentSessionError.staleRevision(
                expected: writtenRevision,
                actual: revision
            )
        }
        if writtenRevision == revision {
            return try apply(
                .commitSave(writtenDiskHash: writtenDiskHash),
                expectedRevision: revision
            )
        }
        if let existing = self.conflict, existing != conflict, existing.observedDisk != writtenDiskHash {
            return makeSnapshot()
        }
        guard revision < UInt64.max else {
            throw DocumentSessionError.revisionExhausted
        }
        diskBaselineHash = writtenDiskHash
        self.conflict = nil
        revision += 1
        return makeSnapshot()
    }

    /// Applies a mutation that cannot change the document's text or disk
    /// baseline at whatever revision the session is on — the atomic form
    /// of `apply(mutation, expectedRevision: revision)` for the async
    /// save pipeline, where recording a conflict must not fail just
    /// because an edit landed mid-write.
    @discardableResult
    public func applyTextNeutral(
        _ mutation: DocumentMutation
    ) throws -> DocumentSnapshot {
        switch mutation {
        case .recordExternalChange, .recordSaveConflict:
            return try apply(mutation, expectedRevision: revision)
        case .replaceText, .commitSave, .resolveConflict:
            throw DocumentSessionError.notTextNeutral
        }
    }

    private func makeSnapshot() -> DocumentSnapshot {
        let contentHash = self.contentHash
        let saveState: DocumentSaveState
        if conflict != nil {
            saveState = .conflicted
        } else if contentHash != diskBaselineHash {
            saveState = .dirty
        } else {
            saveState = .clean
        }
        return DocumentSnapshot(
            documentID: documentID,
            path: path,
            revision: revision,
            text: text,
            diskBaselineHash: diskBaselineHash,
            contentHash: contentHash,
            saveState: saveState,
            conflict: conflict
        )
    }
}

private final class RetirementFlag: @unchecked Sendable {
    private let lock = NSLock()
    private var retired = false

    func retire() {
        lock.lock()
        retired = true
        lock.unlock()
    }

    var isRetired: Bool {
        lock.lock()
        defer { lock.unlock() }
        return retired
    }
}
