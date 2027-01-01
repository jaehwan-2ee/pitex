import Foundation
#if canImport(Darwin)
import Darwin
#elseif canImport(Glibc)
import Glibc
#endif

/// Syncs bundled agent skill folders into the user's skills directory using a
/// per-skill SHA-256 manifest so startup refreshes update unmodified bundled
/// files without clobbering user edits, user-added files, or user-owned skills.
public enum BundledSkillsSync {
    public static let manifestFileName = ".pitex-bundled-manifest.json"
    public static let legacyMarkerFileName = ".pitex-bundled-skill"

    private enum EntryKind {
        case missing
        case regular(mode: mode_t)
        case directory
        case other
    }

    private struct BundledFile {
        let sourceURL: URL
        let mode: mode_t
    }

    public static func install(from bundledDirectory: URL, to destinationDirectory: URL) throws {
        let fileManager = FileManager.default
        try fileManager.createDirectory(at: destinationDirectory, withIntermediateDirectories: true)
        let names = try fileManager.contentsOfDirectory(atPath: bundledDirectory.path).sorted()
        for name in names where !name.hasPrefix(".") {
            let source = bundledDirectory.appendingPathComponent(name, isDirectory: true)
            guard case .directory = entryKind(atPath: source.path) else { continue }

            let target = destinationDirectory.appendingPathComponent(name, isDirectory: true)
            switch entryKind(atPath: target.path) {
            case .missing:
                try syncSkill(from: source, to: target)
            case .directory:
                let manifestPath = target.appendingPathComponent(manifestFileName).path
                let legacyPath = target.appendingPathComponent(legacyMarkerFileName).path
                let isManaged = isRegularFile(atPath: manifestPath) || isRegularFile(atPath: legacyPath)
                guard isManaged else { continue }
                try syncSkill(from: source, to: target)
            case .regular, .other:
                continue
            }
        }
    }

    public static func syncSkill(from source: URL, to target: URL) throws {
        let fileManager = FileManager.default
        var bundledFiles: [String: BundledFile] = [:]
        try collectBundledFiles(in: source, prefix: "", into: &bundledFiles)

        switch entryKind(atPath: target.path) {
        case .missing:
            try fileManager.createDirectory(at: target, withIntermediateDirectories: true)
        case .directory:
            break
        case .regular, .other:
            return
        }

        let manifestURL = target.appendingPathComponent(manifestFileName)
        let prevManifest = readManifest(at: manifestURL)
        var newManifest: [String: String] = [:]

        for rel in bundledFiles.keys.sorted() {
            guard let bundled = bundledFiles[rel] else { continue }
            let srcData = try Data(contentsOf: bundled.sourceURL)
            let srcHash = AgentSessionHistory.sha256Hex(srcData)
            guard hasSafeAncestors(for: rel, under: target, requireExisting: false) else { continue }

            let destURL = resolvedURL(under: target, relativePath: rel)
            switch entryKind(atPath: destURL.path) {
            case .missing:
                do {
                    try fileManager.createDirectory(
                        at: destURL.deletingLastPathComponent(),
                        withIntermediateDirectories: true
                    )
                    try writeFileAtomically(srcData, to: destURL, sourceMode: bundled.mode)
                    newManifest[rel] = srcHash
                } catch {
                    continue
                }
            case .regular:
                guard let destData = try? Data(contentsOf: destURL) else {
                    if let prevHash = prevManifest[rel] {
                        newManifest[rel] = prevHash
                    }
                    continue
                }
                let destHash = AgentSessionHistory.sha256Hex(destData)
                if destHash == srcHash {
                    newManifest[rel] = srcHash
                } else if let prevHash = prevManifest[rel], prevHash == destHash {
                    do {
                        try writeFileAtomically(srcData, to: destURL, sourceMode: bundled.mode)
                        newManifest[rel] = srcHash
                    } catch {
                        newManifest[rel] = prevHash
                    }
                }
            case .directory, .other:
                continue
            }
        }

        for rel in prevManifest.keys.sorted() where bundledFiles[rel] == nil {
            guard let oldHash = prevManifest[rel],
                  let components = safeRelativeComponents(rel),
                  hasSafeAncestors(for: rel, under: target, requireExisting: true) else {
                continue
            }
            let obsoleteURL = resolvedURL(under: target, components: components)
            guard case .regular = entryKind(atPath: obsoleteURL.path),
                  let data = try? Data(contentsOf: obsoleteURL),
                  AgentSessionHistory.sha256Hex(data) == oldHash else {
                continue
            }
            do {
                try fileManager.removeItem(at: obsoleteURL)
                pruneEmptyParents(of: components, under: target)
            } catch {
                newManifest[rel] = oldHash
            }
        }

        let manifestKind = entryKind(atPath: manifestURL.path)
        let canWriteManifest: Bool
        switch manifestKind {
        case .missing, .regular:
            canWriteManifest = true
        case .directory, .other:
            canWriteManifest = false
        }
        if canWriteManifest,
           let encoded = try? JSONSerialization.data(
               withJSONObject: newManifest,
               options: [.prettyPrinted, .sortedKeys]
           ) {
            do {
                try encoded.write(to: manifestURL, options: .atomic)
                let legacyURL = target.appendingPathComponent(legacyMarkerFileName)
                if isRegularFile(atPath: legacyURL.path) {
                    try? fileManager.removeItem(at: legacyURL)
                }
            } catch {
                // Keep any existing legacy marker if the manifest cannot be written.
            }
        }
    }

    private static func collectBundledFiles(
        in directory: URL,
        prefix: String,
        into out: inout [String: BundledFile]
    ) throws {
        let entries = try FileManager.default.contentsOfDirectory(atPath: directory.path).sorted()
        for name in entries {
            if name == manifestFileName || name == legacyMarkerFileName { continue }
            let childURL = directory.appendingPathComponent(name)
            let relativePath = prefix.isEmpty ? name : "\(prefix)/\(name)"
            switch entryKind(atPath: childURL.path) {
            case .directory:
                try collectBundledFiles(in: childURL, prefix: relativePath, into: &out)
            case .regular(let mode):
                out[relativePath] = BundledFile(sourceURL: childURL, mode: mode)
            case .missing, .other:
                continue
            }
        }
    }

    private static func entryKind(atPath path: String) -> EntryKind {
        var info = stat()
        guard lstat(path, &info) == 0 else {
            return errno == ENOENT ? .missing : .other
        }
        switch info.st_mode & S_IFMT {
        case S_IFREG: return .regular(mode: info.st_mode)
        case S_IFDIR: return .directory
        default: return .other
        }
    }

    private static func isRegularFile(atPath path: String) -> Bool {
        if case .regular = entryKind(atPath: path) { return true }
        return false
    }

    private static func readManifest(at url: URL) -> [String: String] {
        guard isRegularFile(atPath: url.path),
              let data = try? Data(contentsOf: url),
              let object = try? JSONSerialization.jsonObject(with: data) as? [String: String] else {
            return [:]
        }
        return object
    }

    private static func safeRelativeComponents(_ relativePath: String) -> [String]? {
        guard !relativePath.isEmpty, !relativePath.hasPrefix("/") else { return nil }
        let components = relativePath.split(separator: "/", omittingEmptySubsequences: false).map(String.init)
        guard !components.isEmpty else { return nil }
        for component in components {
            if component.isEmpty || component == "." || component == ".." {
                return nil
            }
        }
        if components.count == 1 && (components[0] == manifestFileName || components[0] == legacyMarkerFileName) {
            return nil
        }
        return components
    }

    private static func hasSafeAncestors(
        for relativePath: String,
        under root: URL,
        requireExisting: Bool
    ) -> Bool {
        guard let components = safeRelativeComponents(relativePath) else { return false }
        var current = root
        for component in components.dropLast() {
            current.appendPathComponent(component, isDirectory: true)
            switch entryKind(atPath: current.path) {
            case .directory:
                continue
            case .missing:
                if requireExisting { return false }
            case .regular, .other:
                return false
            }
        }
        return true
    }

    private static func resolvedURL(under root: URL, relativePath: String) -> URL {
        let components = relativePath.split(separator: "/").map(String.init)
        return resolvedURL(under: root, components: components)
    }

    private static func resolvedURL(under root: URL, components: [String]) -> URL {
        components.reduce(root) { url, component in
            url.appendingPathComponent(component, isDirectory: false)
        }
    }

    private static func writeFileAtomically(_ data: Data, to destination: URL, sourceMode: mode_t) throws {
        try data.write(to: destination, options: .atomic)
        if (sourceMode & 0o111) != 0 {
            _ = chmod(destination.path, (sourceMode & 0o777) | 0o200)
        }
    }

    private static func pruneEmptyParents(of components: [String], under root: URL) {
        guard components.count > 1 else { return }
        for depth in stride(from: components.count - 1, through: 1, by: -1) {
            let dirURL = resolvedURL(under: root, components: Array(components.prefix(depth)))
            guard case .directory = entryKind(atPath: dirURL.path) else { break }
            if rmdir(dirURL.path) != 0 { break }
        }
    }
}
