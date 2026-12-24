import Foundation
#if canImport(Darwin)
import Darwin
#elseif canImport(Glibc)
import Glibc
#elseif canImport(Musl)
import Musl
#endif

/// Where a project path leads on disk at the moment of an operation. Every
/// change the app makes to a project file (a write, a removal, a move) asks
/// here right before it acts, so a folder or file that became a link after
/// the project was scanned or a preview was shown cannot lead it outside.
public enum ProjectContainment {
    /// The path of `url` relative to `root`, with every link on the way and
    /// the file itself resolved now; nil when it leads outside `root`. A
    /// missing file is resolved through its folder.
    public static func resolvedRelativePath(of url: URL, in root: URL) -> String? {
        guard let rootPath = resolve(root.path) else { return nil }
        let path = url.standardizedFileURL.path
        let target: String
        if let resolved = resolve(path) {
            target = resolved
        } else {
            guard let folder = resolve((path as NSString).deletingLastPathComponent) else { return nil }
            target = (folder as NSString).appendingPathComponent((path as NSString).lastPathComponent)
        }
        let prefix = rootPath == "/" ? "/" : rootPath + "/"
        guard target.hasPrefix(prefix), target.count > prefix.count else { return nil }
        return String(target.dropFirst(prefix.count))
    }

    /// Opens the folder that holds `relativePath` under `root`, opening each
    /// folder on the way without following a link. Nil when one is a link,
    /// is missing or is not a folder, cannot be opened, or the path is
    /// absolute or climbs with `..`. The last component is not examined.
    public static func openParent(of relativePath: String, in root: URL) -> ContainedParent? {
        try? lookUpParent(of: relativePath, in: root).get()
    }

    /// `openParent`, saying why it found no folder: `.absent` when there is
    /// no contained folder at that path (a folder on the way is missing, a
    /// link or not a folder, or the path is absolute or climbs with `..`),
    /// `.unopenable` when a folder is there but could not be opened.
    public static func lookUpParent(of relativePath: String, in root: URL) -> Result<ContainedParent, ParentLookupFailure> {
        var components = relativePath.split(separator: "/").map(String.init)
        guard !relativePath.hasPrefix("/"), let name = components.popLast(),
              !(components + [name]).contains(where: { $0 == "." || $0 == ".." }) else { return .failure(.absent) }
        var descriptor = open(root.path, O_RDONLY | O_DIRECTORY | O_CLOEXEC)
        for component in components where descriptor >= 0 {
            let next = openat(descriptor, component, O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC)
            close(descriptor)
            descriptor = next
        }
        guard descriptor >= 0 else {
            // O_NOFOLLOW refuses a link with ELOOP, O_DIRECTORY a file with ENOTDIR.
            return .failure([ENOENT, ENOTDIR, ELOOP].contains(errno) ? .absent : .unopenable(errno: errno))
        }
        return .success(ContainedParent(descriptor: descriptor, name: name))
    }

    /// Renames the entry `from` to `to`, never over an item already there, a
    /// link included. SMB, NFS and FAT have no exclusive rename (`exclusive`
    /// answers ENOTSUP or EINVAL), so there the new name is looked up first.
    /// shortcut: an item that appears between the two calls is replaced;
    /// drop the look-up if these file systems gain RENAME_EXCL.
    public static func rename(
        _ from: ContainedParent, to: ContainedParent,
        exclusive: (ContainedParent, ContainedParent) -> Int32 = exclusiveRename
    ) throws {
        var failure = exclusive(from, to)
        if failure == ENOTSUP || failure == EINVAL {
            var existing = stat()
            if fstatat(to.descriptor, to.name, &existing, AT_SYMLINK_NOFOLLOW) == 0 {
                failure = EEXIST
            } else if errno != ENOENT {
                failure = errno
            } else {
                failure = renameat(from.descriptor, from.name, to.descriptor, to.name) == 0 ? 0 : errno
            }
        }
        guard failure == 0 else { throw NSError(domain: NSPOSIXErrorDomain, code: Int(failure)) }
    }

    /// The system's exclusive rename: 0, or the `errno` it failed with.
    public static func exclusiveRename(_ from: ContainedParent, _ to: ContainedParent) -> Int32 {
        #if canImport(Darwin)
        renameatx_np(from.descriptor, from.name, to.descriptor, to.name, UInt32(RENAME_EXCL)) == 0 ? 0 : errno
        #else
        ENOTSUP
        #endif
    }

    private static func resolve(_ path: String) -> String? {
        guard let resolved = realpath(path, nil) else { return nil }
        defer { free(resolved) }
        return String(cString: resolved)
    }
}

public enum ParentLookupFailure: Error, Equatable, Sendable {
    case absent
    case unopenable(errno: Int32)
}

/// An open folder inside a project and the name of one entry in it. Act on
/// the entry with the `*at` calls (`fstatat`, `openat`, `unlinkat`,
/// `renameat`) relative to `descriptor`, never by path. Closed on release.
public final class ContainedParent: Sendable {
    public let descriptor: Int32
    public let name: String

    fileprivate init(descriptor: Int32, name: String) {
        self.descriptor = descriptor
        self.name = name
    }

    deinit { close(descriptor) }
}
