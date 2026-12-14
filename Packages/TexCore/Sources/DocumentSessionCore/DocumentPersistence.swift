import Foundation
#if canImport(Darwin)
import Darwin
#elseif canImport(Glibc)
import Glibc
#endif

public struct PersistedDocument: Equatable, Sendable {
    public let text: String
    public let hash: DiskContentHash

    public init(text: String, hash: DiskContentHash? = nil) {
        self.text = text
        self.hash = hash ?? .hashing(text)
    }
}

public struct DocumentPersistenceConflict: Equatable, Sendable {
    public let expectedBaselineHash: DiskContentHash?
    public let local: PersistedDocument
    public let observedDisk: PersistedDocument?

    public init(
        expectedBaselineHash: DiskContentHash?,
        local: PersistedDocument,
        observedDisk: PersistedDocument?
    ) {
        self.expectedBaselineHash = expectedBaselineHash
        self.local = local
        self.observedDisk = observedDisk
    }
}

public enum DocumentLoadOutcome: Equatable, Sendable {
    case loaded(PersistedDocument)
    case externalConflict(DocumentPersistenceConflict)
    case permissionFailure(path: String)
    case interruptedWrite(path: String)
}

public enum DocumentSaveOutcome: Equatable, Sendable {
    case saved(PersistedDocument)
    case staleBaseline(DocumentPersistenceConflict)
    case permissionFailure(path: String)
    case interruptedWrite(path: String)
}

public protocol DocumentPersistenceStore: Sendable {
    func load(
        from url: URL,
        expectedBaselineHash: DiskContentHash?
    ) -> DocumentLoadOutcome

    func save(
        text: String,
        to url: URL,
        expectedBaselineHash: DiskContentHash?
    ) -> DocumentSaveOutcome
}

public struct FoundationAtomicDocumentStore: DocumentPersistenceStore, Sendable {
    public init() {}

    public func load(
        from url: URL,
        expectedBaselineHash: DiskContentHash? = nil
    ) -> DocumentLoadOutcome {
        do {
            let disk = try readDocument(at: url)
            if let expectedBaselineHash, disk.hash != expectedBaselineHash {
                return .externalConflict(
                    DocumentPersistenceConflict(
                        expectedBaselineHash: expectedBaselineHash,
                        local: disk,
                        observedDisk: disk
                    )
                )
            }
            return .loaded(disk)
        } catch {
            return loadFailure(error, path: url.path)
        }
    }

    public func save(
        text: String,
        to url: URL,
        expectedBaselineHash: DiskContentHash?
    ) -> DocumentSaveOutcome {
        // Write through a symlinked file (refs.bib -> ~/bib/library.bib): the rename below would replace the link.
        // A failure names the file the user opened, not the link's target.
        let isLink = (try? FileManager.default.destinationOfSymbolicLink(atPath: url.path)) != nil
        let destination = isLink ? url.resolvingSymlinksInPath() : url
        let folder = destination.deletingLastPathComponent().path.withCString { open($0, O_RDONLY | O_DIRECTORY | O_CLOEXEC) }
        guard folder >= 0 else { return saveFailure(POSIXPersistenceError(code: errno), path: url.path) }
        defer { _ = close(folder) }
        return save(
            text: text, in: folder, name: destination.lastPathComponent,
            expectedBaselineHash: expectedBaselineHash, reportedPath: url.path
        )
    }

    /// Saves an edit made across the project (Replace All, TODO and label
    /// edits, reference updates) only where it stays inside `root`: nil,
    /// with nothing written, when `url` or a folder on its way leads outside
    /// `root` now, or a folder on the way turns into a link before the write.
    /// A link to a file inside the project writes that file.
    public func save(
        text: String,
        to url: URL,
        expectedBaselineHash: DiskContentHash?,
        inside root: URL
    ) -> DocumentSaveOutcome? {
        guard let relative = ProjectContainment.resolvedRelativePath(of: url, in: root),
              let parent = ProjectContainment.openParent(of: relative, in: root) else { return nil }
        var info = stat()
        if fstatat(parent.descriptor, parent.name, &info, AT_SYMLINK_NOFOLLOW) == 0, info.st_mode & S_IFMT == S_IFLNK {
            return nil
        }
        return save(
            text: text, in: parent.descriptor, name: parent.name,
            expectedBaselineHash: expectedBaselineHash, reportedPath: url.path
        )
    }

    /// Writes `name` inside the open folder `folder` through a temporary
    /// sibling and a rename, never following a link at `name`.
    private func save(
        text: String,
        in folder: Int32,
        name: String,
        expectedBaselineHash: DiskContentHash?,
        reportedPath: String
    ) -> DocumentSaveOutcome {
        let local = PersistedDocument(text: text)
        // Fixed length, so a legal name of up to 255 bytes still leaves room for its sibling.
        let temporaryName = ".pitex-\(UUID().uuidString).tmp"
        var existing = stat()
        let exists = fstatat(folder, name, &existing, AT_SYMLINK_NOFOLLOW) == 0
        // The rename below needs only the folder's write permission; never replace a file the user cannot write.
        if exists, faccessat(folder, name, W_OK, 0) != 0 {
            return .permissionFailure(path: reportedPath)
        }
        // A pipe, device or folder put in the file's place is not a document to replace.
        if exists, existing.st_mode & S_IFMT != S_IFREG {
            return .interruptedWrite(path: reportedPath)
        }
        var ownsTemporaryFile = false

        defer {
            if ownsTemporaryFile {
                _ = unlinkat(folder, temporaryName, 0)
            }
        }

        do {
            let descriptor = openat(folder, temporaryName, O_WRONLY | O_CREAT | O_EXCL | O_NOFOLLOW | O_CLOEXEC, 0o666)
            guard descriptor >= 0 else { throw POSIXPersistenceError(code: errno) }
            ownsTemporaryFile = true
            let handle = FileHandle(fileDescriptor: descriptor, closeOnDealloc: true)
            do {
                // Give the file the destination's mode so the rename
                // does not widen a private file's access or drop executable bits.
                if exists, fchmod(descriptor, existing.st_mode & 0o7777) != 0 {
                    throw POSIXPersistenceError(code: errno)
                }
                try handle.write(contentsOf: Data(text.utf8))
                try handle.synchronize()
                try handle.close()
            } catch {
                try? handle.close()
                throw error
            }

            let observedDisk = try readDocument(named: name, in: folder)

            guard observedDisk?.hash == expectedBaselineHash,
                  (observedDisk != nil) == (expectedBaselineHash != nil) else {
                return .staleBaseline(
                    DocumentPersistenceConflict(
                        expectedBaselineHash: expectedBaselineHash,
                        local: local,
                        observedDisk: observedDisk
                    )
                )
            }

            guard renameat(folder, temporaryName, folder, name) == 0 else {
                throw POSIXPersistenceError(code: errno)
            }
            ownsTemporaryFile = false
            try synchronizeDirectory(folder)
            return .saved(local)
        } catch {
            return saveFailure(error, path: reportedPath)
        }
    }

    /// The document at `name` in `folder`, or nil when there is none.
    private func readDocument(named name: String, in folder: Int32) throws -> PersistedDocument? {
        guard let data = try RegularFile.read(named: name, in: folder) else { return nil }
        guard let text = String(data: data, encoding: .utf8) else {
            throw PersistenceInternalError.invalidUTF8
        }
        return PersistedDocument(text: text)
    }

    private func readDocument(at url: URL) throws -> PersistedDocument {
        let data = try RegularFile.read(url)
        guard let text = String(data: data, encoding: .utf8) else {
            throw PersistenceInternalError.invalidUTF8
        }
        return PersistedDocument(text: text)
    }

    private func synchronizeDirectory(_ descriptor: Int32) throws {
        guard fsync(descriptor) == 0 else {
            let code = errno
            #if canImport(Darwin)
            if code == EINVAL || code == ENOTSUP { return }
            #elseif canImport(Glibc)
            if code == EINVAL || code == EOPNOTSUPP || code == EROFS { return }
            #endif
            throw POSIXPersistenceError(code: code)
        }
    }

    private func loadFailure(_ error: any Error, path: String) -> DocumentLoadOutcome {
        if isPermissionFailure(error) {
            return .permissionFailure(path: path)
        }
        return .interruptedWrite(path: path)
    }

    private func saveFailure(_ error: any Error, path: String) -> DocumentSaveOutcome {
        if isPermissionFailure(error) {
            return .permissionFailure(path: path)
        }
        return .interruptedWrite(path: path)
    }

    private func isPermissionFailure(_ error: any Error) -> Bool {
        let code: Int32
        if let posixError = error as? POSIXPersistenceError {
            code = posixError.code
        } else if case let .system(readCode)? = error as? RegularFile.ReadError {
            code = readCode
        } else {
            let cocoaError = error as NSError
            if cocoaError.domain == NSPOSIXErrorDomain {
                code = Int32(cocoaError.code)
            } else if cocoaError.domain == NSCocoaErrorDomain,
                      cocoaError.code == CocoaError.Code.fileReadNoPermission.rawValue
                        || cocoaError.code == CocoaError.Code.fileWriteNoPermission.rawValue {
                return true
            } else {
                return false
            }
        }
        return code == EACCES || code == EPERM || code == EROFS
    }
}

/// Reads a file the user can replace at any time without ever blocking:
/// a pipe, socket, device or folder put at the path is refused before it is
/// opened, and the descriptor is opened nonblocking and checked again, so a
/// swap between the check and the open cannot stall a save or a reload.
public enum RegularFile {
    public enum ReadError: Error, Equatable, Sendable {
        case notRegularFile
        case tooLarge
        case system(Int32)
    }

    /// The bytes at `url`, following links. Throws `.tooLarge` past `maxBytes`.
    public static func read(_ url: URL, maxBytes: Int = .max) throws -> Data {
        var info = stat()
        guard stat(url.path, &info) == 0 else { throw ReadError.system(errno) }
        guard info.st_mode & S_IFMT == S_IFREG else { throw ReadError.notRegularFile }
        let descriptor = open(url.path, O_RDONLY | O_NONBLOCK | O_CLOEXEC)
        guard descriptor >= 0 else { throw ReadError.system(errno) }
        return try readOpened(descriptor, maxBytes: maxBytes)
    }

    /// The bytes of `name` in the open folder `folder`, never following a
    /// link at `name`; nil when nothing is there.
    public static func read(named name: String, in folder: Int32, maxBytes: Int = .max) throws -> Data? {
        var info = stat()
        guard fstatat(folder, name, &info, AT_SYMLINK_NOFOLLOW) == 0 else {
            if errno == ENOENT { return nil }
            throw ReadError.system(errno)
        }
        guard info.st_mode & S_IFMT == S_IFREG else { throw ReadError.notRegularFile }
        let descriptor = openat(folder, name, O_RDONLY | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC)
        guard descriptor >= 0 else {
            if errno == ENOENT { return nil }
            throw ReadError.system(errno)
        }
        return try readOpened(descriptor, maxBytes: maxBytes)
    }

    private static func readOpened(_ descriptor: Int32, maxBytes: Int) throws -> Data {
        defer { _ = close(descriptor) }
        var info = stat()
        guard fstat(descriptor, &info) == 0 else { throw ReadError.system(errno) }
        guard info.st_mode & S_IFMT == S_IFREG else { throw ReadError.notRegularFile }
        guard Int64(info.st_size) <= Int64(maxBytes) else { throw ReadError.tooLarge }
        var data = Data()
        var buffer = [UInt8](repeating: 0, count: 1 << 16)
        while true {
            let count = buffer.withUnsafeMutableBytes { systemRead(descriptor, $0.baseAddress, $0.count) }
            if count < 0 {
                if errno == EINTR { continue }
                throw ReadError.system(errno)
            }
            if count == 0 { return data }
            // The file can grow after the fstat above.
            guard data.count + count <= maxBytes else { throw ReadError.tooLarge }
            data.append(contentsOf: buffer[0..<count])
        }
    }
}

/// `read(2)`, which `RegularFile.read` hides inside the enum.
private func systemRead(_ descriptor: Int32, _ buffer: UnsafeMutableRawPointer?, _ count: Int) -> Int {
    read(descriptor, buffer, count)
}

private struct POSIXPersistenceError: Error, Sendable {
    let code: Int32
}

private enum PersistenceInternalError: Error, Sendable {
    case invalidUTF8
}
