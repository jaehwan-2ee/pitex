import Foundation
#if canImport(Darwin)
import Darwin
#elseif canImport(Glibc)
import Glibc
#endif

// Crash recovery for unsaved buffers. Each running process keeps a copy of
// every unsaved buffer in its own folder under the app's support directory
// and holds a lock on that folder; a folder whose lock can be taken was left
// by a process that ended without a clean exit. Same layout as the Rust
// `document_session_core::recovery`.

/// One unsaved buffer: the text and the disk hash it was based on.
public struct RecoveredBuffer: Codable, Equatable, Sendable {
    /// The project root the buffer belongs to.
    public let root: String
    /// Relative to `root`.
    public let path: String
    public let diskBaselineHash: DiskContentHash
    public let text: String
    /// The session's hash of `text`, so recording never hashes it again.
    /// Zero for a copy read back from disk, which is never recorded.
    private(set) var contentHash = DiskContentHash(rawValue: 0)
    /// The session the copy belongs to; nil for a copy read back from disk.
    private var sessionID: UUID?
    fileprivate(set) var file: URL?
    /// When the copy was written; the newest copy of a file comes first.
    public fileprivate(set) var modified: Date?

    private enum CodingKeys: String, CodingKey { case root, path, diskBaselineHash, text }

    /// The copy a session needs, or nil when it has nothing unsaved.
    public init?(root: URL, session: DocumentSession) async {
        let snapshot = await session.snapshot()
        guard snapshot.saveState != .clean else { return nil }
        self.root = root.standardizedFileURL.path
        path = snapshot.path.rawValue
        diskBaselineHash = snapshot.diskBaselineHash
        text = snapshot.text
        contentHash = snapshot.contentHash
        sessionID = session.instanceID
    }

    public var url: URL { URL(fileURLWithPath: root).appendingPathComponent(path) }

    /// One file per session: two windows with the same file open keep a
    /// copy each, and each session's next record replaces only its own.
    var fileName: String {
        String(format: "%016llx", DiskContentHash.hashing("\(root)\u{0}\(path)").rawValue)
            + "-\(sessionID?.uuidString ?? "").json"
    }

    /// The newest copy of every file that `isPlaced` cannot find: its text
    /// has no document to go back to (R20D-19). `buffers` are newest first.
    public static func unplaced(_ buffers: [RecoveredBuffer], isPlaced: (URL) -> Bool) -> [RecoveredBuffer] {
        var seen: Set<String> = []
        return buffers.filter { seen.insert($0.path).inserted && !isPlaced($0.url) }
    }

    /// Deletes this copy, after it was restored or saved elsewhere, or the user discarded it.
    public func discard() throws {
        guard let file else { return }
        do {
            try FileManager.default.removeItem(at: file)
        } catch CocoaError.fileNoSuchFile {}
    }
}

/// This process's recovery folder. An actor so the copies are encoded and
/// written off the main actor, one record at a time.
public actor RecoveryStore {
    private struct WrittenCopy: Equatable {
        let contentHash: DiskContentHash
        let diskBaselineHash: DiskContentHash
    }

    public nonisolated let directory: URL
    private var lock: Int32
    /// File name → content and baseline hashes last written there.
    private var written: [String: WrittenCopy] = [:]

    /// Creates and locks a new folder under `base`.
    public init(base: URL) throws {
        try Self.createPrivateDirectory(base)
        let nanos = Int(Date().timeIntervalSince1970 * 1e9) % 1_000_000_000
        directory = base.appendingPathComponent(String(format: "%d-%09d", getpid(), nanos))
        try Self.createPrivateDirectory(directory)
        // Locked under another name first: a scan never sees an unlocked `lock`.
        let pending = directory.appendingPathComponent("lock.pending")
        guard let lock = recoveryLock(pending, create: true) else {
            throw CocoaError(.fileWriteNoPermission)
        }
        guard rename(pending.path, directory.appendingPathComponent("lock").path) == 0 else {
            closeDescriptor(lock)
            throw CocoaError(.fileWriteUnknown)
        }
        self.lock = lock
    }

    deinit { if lock >= 0 { closeDescriptor(lock) } }

    /// Makes the folder hold exactly `buffers`: writes new or changed copies
    /// and deletes the ones no longer unsaved (saved, discarded or closed).
    public func record(_ buffers: [RecoveredBuffer]) throws {
        var failure: Error?
        var keep: [String: WrittenCopy] = [:]
        for buffer in buffers {
            let name = buffer.fileName
            let stamp = WrittenCopy(
                contentHash: buffer.contentHash,
                diskBaselineHash: buffer.diskBaselineHash
            )
            if written[name] != stamp {
                do {
                    try JSONEncoder().encode(buffer).write(to: directory.appendingPathComponent(name), options: .atomic)
                } catch {
                    failure = error
                    // The older copy stays until a newer one is written.
                    if let old = written[name] { keep[name] = old }
                    continue
                }
            }
            keep[name] = stamp
        }
        for name in written.keys where keep[name] == nil {
            do {
                try FileManager.default.removeItem(at: directory.appendingPathComponent(name))
            } catch CocoaError.fileNoSuchFile {
            } catch {
                failure = error
                keep[name] = WrittenCopy(
                    contentHash: DiskContentHash(rawValue: 0),
                    diskBaselineHash: DiskContentHash(rawValue: 0)
                ) // retried next time
            }
        }
        written = keep
        if let failure { throw failure }
    }

    /// Clean exit: nothing is left to recover.
    public func close() {
        // The copies go while the lock is held, so no scan can offer them.
        let files = (try? FileManager.default.contentsOfDirectory(at: directory, includingPropertiesForKeys: nil)) ?? []
        for file in files where file.lastPathComponent != "lock" {
            try? FileManager.default.removeItem(at: file)
        }
        if lock >= 0 { closeDescriptor(lock) }
        lock = -1
        try? FileManager.default.removeItem(at: directory)
    }

    static func createPrivateDirectory(_ url: URL) throws {
        try FileManager.default.createDirectory(at: url, withIntermediateDirectories: true,
                                                attributes: [.posixPermissions: 0o700])
    }
}

/// Unsaved buffers left by processes that ended without a clean exit. The
/// folders stay locked while this is alive, so a second instance cannot
/// offer the same buffers; releasing it removes the folders it emptied.
public final class RecoveryOrphans {
    private var locks: [(URL, Int32)] = []
    public private(set) var buffers: [RecoveredBuffer] = []

    /// `own`: this process's folder, never an orphan even where a second
    /// lock from the same process succeeds (flock emulated on NFS).
    public init(base: URL, own: URL? = nil) {
        let manager = FileManager.default
        guard let directories = try? manager.contentsOfDirectory(at: base, includingPropertiesForKeys: nil) else { return }
        for directory in directories where directory.standardizedFileURL != own?.standardizedFileURL {
            // `lock.pending` alone and old: the process died before renaming it, so the folder holds
            // no copies. A fresh one may belong to a process that has opened but not yet locked it.
            let pending = directory.appendingPathComponent("lock.pending")
            let pendingDate = (try? manager.attributesOfItem(atPath: pending.path))?[.modificationDate] as? Date
            let stalePending = pendingDate.map { Date().timeIntervalSince($0) > 60 } ?? false
            guard let lock = recoveryLock(directory.appendingPathComponent("lock"), create: false)
                ?? (stalePending ? recoveryLock(pending, create: false) : nil) else { continue }
            for file in (try? manager.contentsOfDirectory(at: directory, includingPropertiesForKeys: nil)) ?? []
            where file.pathExtension == "json" {
                guard let data = try? Data(contentsOf: file),
                      var buffer = try? JSONDecoder().decode(RecoveredBuffer.self, from: data) else { continue }
                buffer.file = file
                buffer.modified = (try? manager.attributesOfItem(atPath: file.path))?[.modificationDate] as? Date
                buffers.append(buffer)
            }
            locks.append((directory, lock))
        }
        buffers.sort {
            ($0.root, $0.path) != ($1.root, $1.path)
                ? ($0.root, $0.path) < ($1.root, $1.path)
                : ($0.modified ?? .distantPast) > ($1.modified ?? .distantPast)
        }
    }

    /// The orphaned buffers grouped by project root, preserving each root's
    /// sorted buffer order so callers can offer every project instead of only the first.
    public var buffersByRoot: [(root: String, buffers: [RecoveredBuffer])] {
        var grouped: [(root: String, buffers: [RecoveredBuffer])] = []
        for buffer in buffers {
            if let lastIndex = grouped.indices.last, grouped[lastIndex].root == buffer.root {
                grouped[lastIndex].buffers.append(buffer)
            } else {
                grouped.append((root: buffer.root, buffers: [buffer]))
            }
        }
        return grouped
    }

    /// Takes `root` out of the offer once it was handled; its copies stay on
    /// disk (and locked) until discarded or this object goes.
    public func removeRoot(_ root: String) {
        buffers.removeAll { $0.root == root }
    }

    deinit {
        let manager = FileManager.default
        for (directory, lock) in locks {
            let files = (try? manager.contentsOfDirectory(at: directory, includingPropertiesForKeys: nil)) ?? []
            closeDescriptor(lock)
            // Only the lock and leftover temporary writes remain.
            if !files.contains(where: { $0.pathExtension == "json" }) {
                try? manager.removeItem(at: directory)
            }
        }
    }
}

/// The lock a live process holds on its folder; nil when someone holds it.
private func recoveryLock(_ url: URL, create: Bool) -> Int32? {
    // Not inherited: a helper that outlives a crashed app must not keep
    // its folder looking alive.
    let fd = open(url.path, O_RDWR | O_CLOEXEC | (create ? O_CREAT : 0), 0o600)
    guard fd >= 0 else { return nil }
    guard flock(fd, LOCK_EX | LOCK_NB) == 0 else {
        closeDescriptor(fd)
        return nil
    }
    return fd
}

/// `close(2)`, which `RecoveryStore.close()` shadows inside the actor.
private func closeDescriptor(_ fd: Int32) {
    _ = close(fd)
}

/// Copies of files a Git action replaced although the user had changed them
/// (R20D-02). Each lies under its own name in a dated folder.
/// shortcut: they are never deleted; add a limit when their size matters.
public enum ReplacedFiles {
    public static func keep(_ data: Data, path: String, in base: URL) throws -> URL {
        let date = DateFormatter()
        date.locale = Locale(identifier: "en_US_POSIX")
        date.dateFormat = "yyyy-MM-dd HH.mm.ss"
        let folder = base.appendingPathComponent("\(date.string(from: Date())) \(UUID().uuidString.prefix(8))")
        try RecoveryStore.createPrivateDirectory(folder)
        let copy = folder.appendingPathComponent((path as NSString).lastPathComponent)
        try data.write(to: copy, options: .atomic)
        return copy
    }
}
