import Foundation

#if canImport(Darwin)
import Darwin
#elseif canImport(Glibc)
import Glibc
#endif

/// Which file sits at a path: a file renamed or saved over it has another inode.
public struct FileIdentity: Hashable, Sendable {
    public let device: UInt64
    public let inode: UInt64

    public init(device: UInt64, inode: UInt64) {
        self.device = device
        self.inode = inode
    }
}

/// One version of the entry at a path, as `lstat` or `fstat` tells it. A
/// rewrite that keeps the size and puts the modification time back still
/// moves the change time, and a file put in its place has another inode.
public struct FileStamp: Hashable, Sendable {
    public let identity: FileIdentity
    public let isRegularFile: Bool
    public let size: Int64
    /// Nanoseconds since 1970 (clamped on overflow for dates outside 1677–2262).
    public let modified: Int64
    /// Nanoseconds since 1970 (clamped on overflow for dates outside 1677–2262).
    public let changed: Int64
    private let modifiedTime: TimeSpec
    private let changedTime: TimeSpec

    private struct TimeSpec: Hashable, Comparable, Sendable {
        let seconds: Int64
        let nanoseconds: Int64

        static func < (lhs: Self, rhs: Self) -> Bool {
            lhs.seconds != rhs.seconds ? lhs.seconds < rhs.seconds : lhs.nanoseconds < rhs.nanoseconds
        }

        var clampedNanoseconds: Int64 {
            let (scaled, mulOverflow) = seconds.multipliedReportingOverflow(by: 1_000_000_000)
            if mulOverflow { return seconds < 0 ? .min : .max }
            let (total, addOverflow) = scaled.addingReportingOverflow(nanoseconds)
            if addOverflow { return nanoseconds < 0 ? .min : .max }
            return total
        }
    }

    init(_ info: stat) {
        identity = FileIdentity(device: UInt64(truncatingIfNeeded: info.st_dev), inode: UInt64(truncatingIfNeeded: info.st_ino))
        isRegularFile = info.st_mode & S_IFMT == S_IFREG
        size = Int64(info.st_size)
        #if canImport(Darwin)
        let mod = TimeSpec(seconds: Int64(info.st_mtimespec.tv_sec), nanoseconds: Int64(info.st_mtimespec.tv_nsec))
        let chg = TimeSpec(seconds: Int64(info.st_ctimespec.tv_sec), nanoseconds: Int64(info.st_ctimespec.tv_nsec))
        #else
        let mod = TimeSpec(seconds: Int64(info.st_mtim.tv_sec), nanoseconds: Int64(info.st_mtim.tv_nsec))
        let chg = TimeSpec(seconds: Int64(info.st_ctim.tv_sec), nanoseconds: Int64(info.st_ctim.tv_nsec))
        #endif
        modifiedTime = mod
        changedTime = chg
        modified = mod.clampedNanoseconds
        changed = chg.clampedNanoseconds
    }

    /// The entry at `url` itself, a link not followed unless
    /// `followingLinks`; nil when nothing is there. Throws the `errno` of
    /// any other failure.
    public static func of(_ url: URL, followingLinks: Bool = false) throws -> FileStamp? {
        var info = stat()
        guard (followingLinks ? stat(url.path, &info) : lstat(url.path, &info)) == 0 else {
            if errno == ENOENT || errno == ENOTDIR { return nil }
            throw POSIXError(POSIXErrorCode(rawValue: errno) ?? .EIO)
        }
        return FileStamp(info)
    }

    /// The stamp of the regular file `url` names, links followed; nil for
    /// anything else.
    public static func regularFile(_ url: URL) -> FileStamp? {
        guard let stamp = try? of(url, followingLinks: true), stamp.isRegularFile else { return nil }
        return stamp
    }

    /// Whether a volume is mounted at `folder`, or at a folder on the way up to
    /// it from `inner`: a drive, a network share. Links are followed.
    public static func crossesVolumeRoot(from inner: URL, to folder: URL) -> Bool {
        var current = inner
        while current.path.count >= folder.path.count, current.path != "/" {
            let parent = current.deletingLastPathComponent()
            guard let here = try? of(current, followingLinks: true), let above = try? of(parent, followingLinks: true) else { return false }
            if here.identity.device != above.identity.device { return true }
            current = parent
        }
        return false
    }

    /// Changed so shortly before `now` that a write in the same clock tick
    /// (a second on HFS+ or a network volume) can leave the stamp as it is,
    /// so nothing should be kept on its word yet.
    public func isRecent(_ now: Date) -> Bool {
        let cutoff = now.timeIntervalSince1970 - 2
        guard cutoff.isFinite else { return false }
        let whole = floor(cutoff)
        guard whole >= Double(Int64.min), whole < Double(Int64.max) else {
            return whole < 0
        }
        let threshold = TimeSpec(seconds: Int64(whole), nanoseconds: Int64((cutoff - whole) * 1_000_000_000))
        return max(modifiedTime, changedTime) > threshold
    }

    /// The bytes of the regular file at `url` and the stamp of the version
    /// read, taken before reading. Never follows a link at `url` and never
    /// blocks: a pipe or device swapped in after a check is refused. nil
    /// for anything but a readable regular file.
    public static func readRegularFile(_ url: URL) -> (data: Data, stamp: FileStamp)? {
        let descriptor = open(url.path, O_RDONLY | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC)
        guard descriptor >= 0 else { return nil }
        return readOpened(descriptor, maxBytes: .max)
    }

    /// The stamp of the file `url` names, links followed, taken before
    /// reading, and its bytes when it is a readable regular file of at most
    /// `maxBytes`. Never blocks: a pipe or device there is not read. nil
    /// when nothing is there.
    public static func readFollowingLinks(_ url: URL, maxBytes: Int) -> (stamp: FileStamp, data: Data?)? {
        guard let stamp = try? of(url, followingLinks: true) else { return nil }
        guard stamp.isRegularFile, stamp.size <= maxBytes else { return (stamp, nil) }
        let descriptor = open(url.path, O_RDONLY | O_NONBLOCK | O_CLOEXEC)
        guard descriptor >= 0 else { return (stamp, nil) }
        return (stamp, readOpened(descriptor, maxBytes: maxBytes)?.data)
    }

    /// Reads and closes `descriptor`; nil unless it is a regular file of at
    /// most `maxBytes`, also while it is read.
    private static func readOpened(_ descriptor: Int32, maxBytes: Int) -> (data: Data, stamp: FileStamp)? {
        defer { _ = close(descriptor) }
        var info = stat()
        guard fstat(descriptor, &info) == 0, info.st_mode & S_IFMT == S_IFREG, Int64(info.st_size) <= Int64(maxBytes) else {
            return nil
        }
        var data = Data()
        var buffer = [UInt8](repeating: 0, count: 1 << 16)
        while true {
            let count = buffer.withUnsafeMutableBytes { read(descriptor, $0.baseAddress, $0.count) }
            if count < 0 {
                if errno == EINTR { continue }
                return nil
            }
            if count == 0 { return (data, FileStamp(info)) }
            guard data.count + count <= maxBytes else { return nil }
            data.append(contentsOf: buffer[0..<count])
        }
    }
}
