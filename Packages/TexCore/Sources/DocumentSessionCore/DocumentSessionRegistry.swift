import Foundation
import ProjectCore
import TexDomain

public enum DocumentMutationOrigin: String, Codable, Sendable {
    case textKit
    case externalDisk
    case aiProposal
    case recovery
}

public struct OriginatedDocumentMutation: Sendable {
    public let mutation: DocumentMutation
    public let origin: DocumentMutationOrigin
    public let expectedRevision: UInt64?

    public init(
        mutation: DocumentMutation,
        origin: DocumentMutationOrigin,
        expectedRevision: UInt64? = nil
    ) {
        self.mutation = mutation
        self.origin = origin
        self.expectedRevision = expectedRevision
    }
}

public enum OriginatedDocumentMutationError: Error, Equatable, Sendable {
    case expectedRevisionRequired(origin: DocumentMutationOrigin)
}

public extension DocumentSession {
    @discardableResult
    func apply(_ originatedMutation: OriginatedDocumentMutation) throws -> DocumentSnapshot {
        let revision: UInt64
        if let expectedRevision = originatedMutation.expectedRevision {
            revision = expectedRevision
        } else {
            guard originatedMutation.origin == .textKit else {
                throw OriginatedDocumentMutationError.expectedRevisionRequired(
                    origin: originatedMutation.origin
                )
            }
            revision = snapshot().revision
        }
        return try apply(originatedMutation.mutation, expectedRevision: revision)
    }
}

public enum DocumentSessionRegistryError: Error, Equatable, Sendable {
    case projectRootMustBeFileURL
    case documentIdentityMismatch(
        path: NormalizedRelativePath,
        existing: StableDocumentID,
        requested: StableDocumentID
    )
}

public actor DocumentSessionRegistry {
    private struct Key: Hashable, Sendable {
        let canonicalProjectRoot: String
        let path: NormalizedRelativePath

        static func == (lhs: Self, rhs: Self) -> Bool {
            lhs.canonicalProjectRoot.utf8.elementsEqual(rhs.canonicalProjectRoot.utf8)
                && lhs.path == rhs.path
        }

        func hash(into hasher: inout Hasher) {
            var rootCopy = canonicalProjectRoot
            rootCopy.withUTF8 { buffer in
                hasher.combine(bytes: UnsafeRawBufferPointer(buffer))
            }
            hasher.combine(path)
        }
    }

    private var sessions: [Key: DocumentSession] = [:]

    public init() {}

    public func open(
        projectRoot: URL,
        file: ProjectFile,
        initialText: String,
        diskBaselineHash: DiskContentHash? = nil
    ) throws -> DocumentSession {
        let key = try makeKey(projectRoot: projectRoot, path: file.path)
        if let existing = sessions[key] {
            guard existing.documentID == file.documentID else {
                throw DocumentSessionRegistryError.documentIdentityMismatch(
                    path: file.path,
                    existing: existing.documentID,
                    requested: file.documentID
                )
            }
            return existing
        }

        let session = DocumentSession(
            file: file,
            initialText: initialText,
            diskBaselineHash: diskBaselineHash
        )
        sessions[key] = session
        return session
    }

    /// The session of a file just read from disk as `diskText`. A session
    /// already registered for it (one a superseded activation left behind,
    /// say) is brought up to that text first: a clean one shows it, an
    /// edited one records it as an external change.
    public func open(
        projectRoot: URL,
        file: ProjectFile,
        diskText: String
    ) async throws -> DocumentSession {
        let session = try open(projectRoot: projectRoot, file: file, initialText: diskText)
        let disk = DiskContentHash.hashing(diskText)
        let current = await session.snapshot()
        guard current.diskBaselineHash != disk else { return session }
        if current.saveState == .clean,
           (try? await session.apply(.resolveConflict(text: diskText, diskBaselineHash: disk), expectedRevision: current.revision)) != nil {
            return session
        }
        // Edited, or edited while this ran: keep the edit and flag the disk change.
        try await session.applyTextNeutral(.recordExternalChange(observedDiskHash: disk))
        return session
    }

    @discardableResult
    public func close(projectRoot: URL, session: DocumentSession) throws -> Bool {
        let key = try makeKey(projectRoot: projectRoot, path: session.path)
        guard let registered = sessions[key], registered === session else {
            return false
        }
        sessions.removeValue(forKey: key)
        session.retire()
        return true
    }

    public func contains(projectRoot: URL, session: DocumentSession) throws -> Bool {
        let key = try makeKey(projectRoot: projectRoot, path: session.path)
        return sessions[key] === session
    }

    public func session(
        projectRoot: URL,
        path: NormalizedRelativePath
    ) throws -> DocumentSession? {
        sessions[try makeKey(projectRoot: projectRoot, path: path)]
    }

    public var count: Int {
        sessions.count
    }

    private func makeKey(
        projectRoot: URL,
        path: NormalizedRelativePath
    ) throws -> Key {
        guard projectRoot.isFileURL else {
            throw DocumentSessionRegistryError.projectRootMustBeFileURL
        }
        let canonicalRoot = projectRoot
            .standardizedFileURL
            .resolvingSymlinksInPath()
            .path
        return Key(canonicalProjectRoot: canonicalRoot, path: path)
    }
}
