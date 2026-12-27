import Foundation
import ProjectCore
#if canImport(Darwin)
import Darwin
#elseif canImport(Glibc)
import Glibc
#endif

public struct PersistedDocument: Equatable, Sendable {
    public let text: String
    public let hash: DiskContentHash
    /// False when the file replacement succeeded on disk (the new bytes are
    /// live and the file itself was synced), but syncing the parent directory
    /// failed. The caller must still commit the new baseline so retries do not
    /// invent a conflict on the app's own write.
    public let directorySynchronized: Bool

    public init(
        text: String,
        hash: DiskContentHash? = nil,
        directorySynchronized: Bool = true
    ) {
        self.text = text
        self.hash = hash ?? .hashing(text)
        self.directorySynchronized = directorySynchronized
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
    public static let defaultMaxTextBytes = ProjectSearch.maxTextBytes
    public let maxTextBytes: Int
    private let directorySync: @Sendable (Int32) -> Int32

    public init(maxTextBytes: Int = defaultMaxTextBytes) {
        self.maxTextBytes = maxTextBytes
        self.directorySync = { fd in fsync(fd) == 0 ? 0 : errno }
    }

    internal init(
        maxTextBytes: Int = defaultMaxTextBytes,
        directorySync: @escaping @Sendable (Int32) -> Int32
    ) {
        self.maxTextBytes = maxTextBytes
        self.directorySync = directorySync
    }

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
        guard text.utf8.count <= maxTextBytes else {
            return .interruptedWrite(path: url.path)
        }
        // Write through a symlinked file (refs.bib -> ~/bib/library.bib): the rename below would replace the link.
        // A failure names the file the user opened, not the link's target.
        let isLink = (try? FileManager.default.destinationOfSymbolicLink(atPath: url.path)) != nil
        let destination = isLink ? url.resolvingSymlinksInPath() : url
        let parentURL = destination.deletingLastPathComponent()
        var folder = parentURL.path.withCString { open($0, O_RDONLY | O_DIRECTORY | O_CLOEXEC) }
        if folder < 0 && errno == ENOENT {
            if let expectedBaselineHash {
                return .staleBaseline(
                    DocumentPersistenceConflict(
                        expectedBaselineHash: expectedBaselineHash,
                        local: PersistedDocument(text: text),
                        observedDisk: nil
                    )
                )
            }
            do {
                try FileManager.default.createDirectory(at: parentURL, withIntermediateDirectories: true)
            } catch {
                return saveFailure(error, path: url.path)
            }
            folder = parentURL.path.withCString { open($0, O_RDONLY | O_DIRECTORY | O_CLOEXEC) }
        }
        guard folder >= 0 else { return saveFailure(POSIXPersistenceError(code: errno), path: url.path) }
        defer { _ = close(folder) }
        return save(
            text: text, in: folder, name: destination.lastPathComponent,
            expectedBaselineHash: expectedBaselineHash, reportedPath: url.path,
            allowReadOnlyFolderInPlace: true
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
            expectedBaselineHash: expectedBaselineHash, reportedPath: url.path,
            allowReadOnlyFolderInPlace: false
        )
    }

    /// Writes `name` inside the open folder `folder` through a temporary
    /// sibling and a rename, never following a link at `name`.
    private func save(
        text: String,
        in folder: Int32,
        name: String,
        expectedBaselineHash: DiskContentHash?,
        reportedPath: String,
        allowReadOnlyFolderInPlace: Bool
    ) -> DocumentSaveOutcome {
        guard text.utf8.count <= maxTextBytes else {
            return .interruptedWrite(path: reportedPath)
        }
        let local = PersistedDocument(text: text)
        // Fixed length, so a legal name of up to 255 bytes still leaves room for its sibling.
        let temporaryName = ".pitex-\(UUID().uuidString).tmp"
        var existing = stat()
        let exists = fstatat(folder, name, &existing, AT_SYMLINK_NOFOLLOW) == 0
        // A pipe, device, folder, or symlink put in the file's place is not a document to replace.
        if exists, existing.st_mode & S_IFMT != S_IFREG {
            return .interruptedWrite(path: reportedPath)
        }
        // The rename below needs only the folder's write permission; never replace a file the user cannot write.
        if exists, faccessat(folder, name, W_OK, 0) != 0 {
            return .permissionFailure(path: reportedPath)
        }
        // The mark that the file keeps counts too, or it could not be opened again.
        let bytes = Self.fileBytes(text, marked: exists && hasByteOrderMark(named: name, in: folder))
        guard bytes.count <= maxTextBytes else { return .interruptedWrite(path: reportedPath) }
        // Preserve inode identity for hard-linked files so sibling links stay in sync.
        if exists, existing.st_nlink > 1 {
            return saveInPlace(
                text: text, in: folder, name: name,
                expectedBaselineHash: expectedBaselineHash, reportedPath: reportedPath
            )
        }
        var ownsTemporaryFile = false

        defer {
            if ownsTemporaryFile {
                _ = unlinkat(folder, temporaryName, 0)
            }
        }

        do {
            let descriptor = openat(folder, temporaryName, O_WRONLY | O_CREAT | O_EXCL | O_NOFOLLOW | O_CLOEXEC, 0o666)
            if descriptor < 0 {
                let code = errno
                if allowReadOnlyFolderInPlace, exists, code == EACCES || code == EPERM {
                    return saveInPlace(
                        text: text, in: folder, name: name,
                        expectedBaselineHash: expectedBaselineHash, reportedPath: reportedPath
                    )
                }
                throw POSIXPersistenceError(code: code)
            }
            ownsTemporaryFile = true
            let handle = FileHandle(fileDescriptor: descriptor, closeOnDealloc: true)
            do {
                // Give the file the destination's mode and extended metadata so the rename
                // does not widen access or drop Finder tags, xattrs, ACLs or flags.
                if exists, fchmod(descriptor, existing.st_mode & 0o7777) != 0 {
                    throw POSIXPersistenceError(code: errno)
                }
                if exists {
                    copyPreservedMetadata(fromName: name, in: folder, to: descriptor, existingStat: existing)
                }
                try handle.write(contentsOf: bytes)
                try handle.synchronize()
                try handle.close()
            } catch {
                try? handle.close()
                throw error
            }

            let observedDisk = try readObservedDocument(named: name, in: folder)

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
            let directorySynchronized = synchronizeDirectory(folder)
            return .saved(
                PersistedDocument(
                    text: text,
                    hash: local.hash,
                    directorySynchronized: directorySynchronized
                )
            )
        } catch {
            return saveFailure(error, path: reportedPath)
        }
    }

    /// Checked in-place write for hard-linked files and writable files in
    /// read-only folders. Verifies the baseline before modifying a single byte.
    private func saveInPlace(
        text: String,
        in folder: Int32,
        name: String,
        expectedBaselineHash: DiskContentHash?,
        reportedPath: String
    ) -> DocumentSaveOutcome {
        let local = PersistedDocument(text: text)
        do {
            let descriptor = openat(folder, name, O_RDWR | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC)
            guard descriptor >= 0 else { throw POSIXPersistenceError(code: errno) }
            defer { _ = close(descriptor) }

            let currentData = try RegularFile.readDescriptor(descriptor)
            let observedHash = DiskContentHash.hashing(currentData)
            let observedText = String(data: currentData, encoding: .utf8)
                ?? String(decoding: currentData, as: UTF8.self)
            let observedDisk = PersistedDocument(text: observedText, hash: observedHash)

            guard expectedBaselineHash == observedHash else {
                return .staleBaseline(
                    DocumentPersistenceConflict(
                        expectedBaselineHash: expectedBaselineHash,
                        local: local,
                        observedDisk: observedDisk
                    )
                )
            }

            let bytes = Array(Self.fileBytes(text, marked: currentData.starts(with: DiskContentHash.byteOrderMark)))
            do {
                try Self.overwrite(descriptor, with: bytes)
            } catch {
                // A full disk must not leave the new text's start over the old text. The
                // truncation frees what the new bytes took, so the old ones fit again.
                _ = ftruncate(descriptor, off_t(currentData.count))
                try? Self.overwrite(descriptor, with: Array(currentData))
                throw error
            }
            return .saved(local)
        } catch {
            return saveFailure(error, path: reportedPath)
        }
    }

    private static func overwrite(_ descriptor: Int32, with bytes: [UInt8]) throws {
        guard lseek(descriptor, 0, SEEK_SET) == 0 else { throw POSIXPersistenceError(code: errno) }
        var offset = 0
        while offset < bytes.count {
            let written = bytes.withUnsafeBytes { raw in
                systemWrite(descriptor, raw.baseAddress!.advanced(by: offset), bytes.count - offset)
            }
            if written < 0 {
                if errno == EINTR { continue }
                throw POSIXPersistenceError(code: errno)
            }
            offset += written
        }
        guard ftruncate(descriptor, off_t(bytes.count)) == 0 else { throw POSIXPersistenceError(code: errno) }
        if fsync(descriptor) != 0 {
            let code = errno
            #if canImport(Darwin)
            if code != EINVAL && code != ENOTSUP { throw POSIXPersistenceError(code: code) }
            #elseif canImport(Glibc)
            if code != EINVAL && code != EOPNOTSUPP && code != EROFS { throw POSIXPersistenceError(code: code) }
            #endif
        }
    }

    /// `text` as the file holds it: a byte order mark that reading left out of the text stays in the file.
    private static func fileBytes(_ text: String, marked: Bool) -> Data {
        let mark = DiskContentHash.byteOrderMark
        return Data(marked && !text.utf8.starts(with: mark) ? mark : []) + Data(text.utf8)
    }

    private func hasByteOrderMark(named name: String, in folder: Int32) -> Bool {
        let descriptor = openat(folder, name, O_RDONLY | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC)
        guard descriptor >= 0 else { return false }
        defer { _ = close(descriptor) }
        var head = [UInt8](repeating: 0, count: DiskContentHash.byteOrderMark.count)
        return read(descriptor, &head, head.count) == head.count && head == DiskContentHash.byteOrderMark
    }

    private func copyPreservedMetadata(
        fromName name: String,
        in folder: Int32,
        to destinationFD: Int32,
        existingStat: stat
    ) {
        let sourceFD = openat(folder, name, O_RDONLY | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC)
        guard sourceFD >= 0 else { return }
        defer { _ = close(sourceFD) }
        var info = stat()
        guard fstat(sourceFD, &info) == 0, info.st_mode & S_IFMT == S_IFREG else { return }
        #if canImport(Darwin)
        _ = fcopyfile(sourceFD, destinationFD, nil, copyfile_flags_t(COPYFILE_XATTR | COPYFILE_ACL))
        let copyableFlags = existingStat.st_flags & ~UInt32(UF_IMMUTABLE | SF_IMMUTABLE | UF_APPEND | SF_APPEND)
        if copyableFlags != 0 {
            _ = fchflags(destinationFD, copyableFlags)
        }
        #elseif canImport(Glibc)
        let listSize = linux_flistxattr(sourceFD, nil, 0)
        guard listSize > 0 else { return }
        var nameBuffer = [CChar](repeating: 0, count: listSize)
        let actualListSize = linux_flistxattr(sourceFD, &nameBuffer, listSize)
        guard actualListSize > 0 else { return }
        var start = 0
        while start < actualListSize {
            var end = start
            while end < actualListSize && nameBuffer[end] != 0 { end += 1 }
            if end > start {
                nameBuffer.withUnsafeBufferPointer { ptr in
                    let attrName = ptr.baseAddress!.advanced(by: start)
                    let valueSize = linux_fgetxattr(sourceFD, attrName, nil, 0)
                    if valueSize >= 0 {
                        var valueBuffer = [UInt8](repeating: 0, count: max(valueSize, 1))
                        let readSize = linux_fgetxattr(sourceFD, attrName, &valueBuffer, valueSize)
                        if readSize >= 0 {
                            _ = linux_fsetxattr(destinationFD, attrName, valueBuffer, readSize, 0)
                        }
                    }
                }
            }
            start = end + 1
        }
        #endif
    }

    /// The document at `name` in `folder`, or nil when there is none.
    /// Compares raw bytes so non-UTF-8 disk files surface as a stale baseline
    /// with their exact raw-byte hash rather than an I/O failure.
    private func readObservedDocument(named name: String, in folder: Int32) throws -> PersistedDocument? {
        guard let data = try RegularFile.read(named: name, in: folder) else { return nil }
        let hash = DiskContentHash.hashing(data)
        let text = String(data: data, encoding: .utf8) ?? String(decoding: data, as: UTF8.self)
        return PersistedDocument(text: text, hash: hash)
    }

    private func readDocument(at url: URL) throws -> PersistedDocument {
        let data = try RegularFile.read(url)
        guard let text = String(data: data, encoding: .utf8) else {
            throw PersistenceInternalError.invalidUTF8
        }
        return PersistedDocument(text: text)
    }

    private func synchronizeDirectory(_ descriptor: Int32) -> Bool {
        let code = directorySync(descriptor)
        guard code != 0 else { return true }
        #if canImport(Darwin)
        if code == EINVAL || code == ENOTSUP { return true }
        #elseif canImport(Glibc)
        if code == EINVAL || code == EOPNOTSUPP || code == EROFS { return true }
        #endif
        return false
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
        return try readDescriptor(descriptor, maxBytes: maxBytes)
    }

    internal static func readDescriptor(_ descriptor: Int32, maxBytes: Int = .max) throws -> Data {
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

/// `write(2)` wrapper for checked in-place saves.
private func systemWrite(_ descriptor: Int32, _ buffer: UnsafeRawPointer?, _ count: Int) -> Int {
    write(descriptor, buffer, count)
}

#if canImport(Glibc)
@_silgen_name("flistxattr")
private func linux_flistxattr(_ fd: Int32, _ list: UnsafeMutablePointer<CChar>?, _ size: Int) -> Int

@_silgen_name("fgetxattr")
private func linux_fgetxattr(_ fd: Int32, _ name: UnsafePointer<CChar>, _ value: UnsafeMutableRawPointer?, _ size: Int) -> Int

@_silgen_name("fsetxattr")
private func linux_fsetxattr(_ fd: Int32, _ name: UnsafePointer<CChar>, _ value: UnsafeRawPointer?, _ size: Int, _ flags: Int32) -> Int32
#endif

private struct POSIXPersistenceError: Error, Sendable {
    let code: Int32
}

private enum PersistenceInternalError: Error, Sendable {
    case invalidUTF8
}
