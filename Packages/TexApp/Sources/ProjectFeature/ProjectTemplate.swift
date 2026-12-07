import Foundation
#if canImport(Darwin)
import Darwin
#elseif canImport(Glibc)
import Glibc
#endif

/// The built-in document/project templates: each is the folder
/// `Mac/Resources/Templates/<id>/`, shipped as a bundle folder resource and
/// `include_str!`ed by pitex-shell (`templates.rs`). `main.tex` is the root.
public enum ProjectTemplate: String, CaseIterable, Sendable {
    case article, ieee, acm, beamer, thesis

    /// Shared `.strings` key for the menu label.
    public var titleKey: String { "template.\(rawValue)" }

    /// Every file of the template as (relative path, contents), `main.tex`
    /// first and the rest in path order.
    public func files(templatesRoot: URL) throws -> [(path: String, data: Data)] {
        let folder = templatesRoot.appendingPathComponent(rawValue, isDirectory: true)
        var files: [(path: String, data: Data)] = []
        for path in try FileManager.default.subpathsOfDirectory(atPath: folder.path).sorted() {
            if path.split(separator: "/").contains(where: { $0.hasPrefix(".") }) { continue }
            let url = folder.appendingPathComponent(path)
            var isDirectory: ObjCBool = false
            guard FileManager.default.fileExists(atPath: url.path, isDirectory: &isDirectory),
                  !isDirectory.boolValue else { continue }
            files.append((path, try Data(contentsOf: url)))
        }
        guard let main = files.firstIndex(where: { $0.path == "main.tex" }) else {
            throw CocoaError(.fileReadNoSuchFile, userInfo: [
                NSFilePathErrorKey: folder.appendingPathComponent("main.tex").path
            ])
        }
        files.insert(files.remove(at: main), at: 0)
        return files
    }

    /// File → New Project from Template: writes every file under `folder`
    /// (created when missing) and returns its `main.tex`. When any of them
    /// already exists, a parent escapes `folder`, or a write fails, nothing
    /// created by this attempt is left behind.
    public func createProject(templatesRoot: URL, at folder: URL) throws -> URL {
        let fm = FileManager.default
        let files = try files(templatesRoot: templatesRoot)
        var createdFiles: [URL] = []
        var createdDirs: [URL] = []

        func rollback() {
            for file in createdFiles.reversed() {
                try? fm.removeItem(at: file)
            }
            for dir in createdDirs.reversed() {
                _ = rmdir(dir.path)
            }
        }

        var isDir: ObjCBool = false
        if fm.fileExists(atPath: folder.path, isDirectory: &isDir) {
            guard isDir.boolValue else {
                throw CocoaError(.fileWriteFileExists, userInfo: [NSFilePathErrorKey: folder.path])
            }
            let canonicalRoot = folder.resolvingSymlinksInPath().standardizedFileURL
            for file in files {
                try Self.validateParentChain(root: folder, canonicalRoot: canonicalRoot, relativePath: file.path)
                let target = folder.appendingPathComponent(file.path)
                if Self.entryExists(at: target) {
                    throw CocoaError(.fileWriteFileExists, userInfo: [NSFilePathErrorKey: target.path])
                }
            }
        }

        do {
            try Self.ensureDirectoryTracked(folder, createdDirs: &createdDirs)
            let canonicalRoot = folder.resolvingSymlinksInPath().standardizedFileURL
            for file in files {
                try Self.writeInRoot(
                    canonicalRoot: canonicalRoot,
                    relativePath: file.path,
                    data: file.data,
                    createdFiles: &createdFiles,
                    createdDirs: &createdDirs
                )
            }
            return folder.appendingPathComponent(files[0].path)
        } catch {
            rollback()
            throw error
        }
    }

    /// File → New Document → From Template: `main.tex` becomes the next free
    /// `untitled.tex` under `root`; each companion is written only when the
    /// project lacks it. Returns the written files, main first.
    public func addDocument(templatesRoot: URL, into root: URL) throws -> [URL] {
        let fm = FileManager.default
        var isDir: ObjCBool = false
        guard fm.fileExists(atPath: root.path, isDirectory: &isDir), isDir.boolValue else {
            throw CocoaError(.fileNoSuchFile, userInfo: [NSFilePathErrorKey: root.path])
        }
        let canonicalRoot = root.resolvingSymlinksInPath().standardizedFileURL
        let files = try files(templatesRoot: templatesRoot)
        let main = Self.untitledURL(in: root, fileExtension: "tex")
        var companions: [(path: String, data: Data)] = []
        for file in files.dropFirst() {
            try Self.validateParentChain(root: root, canonicalRoot: canonicalRoot, relativePath: file.path)
            let url = root.appendingPathComponent(file.path)
            if !Self.entryExists(at: url) {
                companions.append(file)
            }
        }

        var createdFiles: [URL] = []
        var createdDirs: [URL] = []
        do {
            try Self.writeInRoot(
                canonicalRoot: canonicalRoot,
                relativePath: main.lastPathComponent,
                data: files[0].data,
                createdFiles: &createdFiles,
                createdDirs: &createdDirs
            )
            var written = [main]
            for file in companions {
                try Self.writeInRoot(
                    canonicalRoot: canonicalRoot,
                    relativePath: file.path,
                    data: file.data,
                    createdFiles: &createdFiles,
                    createdDirs: &createdDirs
                )
                written.append(root.appendingPathComponent(file.path))
            }
            return written
        } catch {
            for file in createdFiles.reversed() {
                try? fm.removeItem(at: file)
            }
            for dir in createdDirs.reversed() {
                _ = rmdir(dir.path)
            }
            throw error
        }
    }

    /// `untitled.<ext>`, then `untitled-2.<ext>`… — the first free name.
    public static func untitledURL(in root: URL, fileExtension: String) -> URL {
        var index = 1
        var url = root.appendingPathComponent("untitled.\(fileExtension)")
        while entryExists(at: url) {
            index += 1
            url = root.appendingPathComponent("untitled-\(index).\(fileExtension)")
        }
        return url
    }

    private static func entryExists(at url: URL) -> Bool {
        (try? FileManager.default.attributesOfItem(atPath: url.path)) != nil
    }

    private static func isInside(_ path: URL, root: URL) -> Bool {
        let p = path.standardizedFileURL.path
        let r = root.standardizedFileURL.path
        if p == r { return true }
        let prefix = r.hasSuffix("/") ? r : r + "/"
        return p.hasPrefix(prefix)
    }

    private static func ensureDirectoryTracked(_ dir: URL, createdDirs: inout [URL]) throws {
        let fm = FileManager.default
        var isDir: ObjCBool = false
        if fm.fileExists(atPath: dir.path, isDirectory: &isDir) {
            if isDir.boolValue { return }
            throw CocoaError(.fileWriteFileExists, userInfo: [NSFilePathErrorKey: dir.path])
        }
        var missing: [URL] = []
        var cursor = dir.standardizedFileURL
        while !fm.fileExists(atPath: cursor.path) {
            missing.append(cursor)
            let parent = cursor.deletingLastPathComponent()
            if parent.path == cursor.path { break }
            cursor = parent
        }
        for path in missing.reversed() {
            try fm.createDirectory(at: path, withIntermediateDirectories: false)
            createdDirs.append(path)
        }
    }

    private static func validateParentChain(root: URL, canonicalRoot: URL, relativePath: String) throws {
        let fm = FileManager.default
        let parts = relativePath.split(separator: "/").map(String.init)
        guard parts.count > 1 else { return }
        var cursor = root
        for component in parts.dropLast() {
            guard !component.isEmpty, component != ".", component != ".." else {
                throw CocoaError(.fileWriteInvalidFileName, userInfo: [NSFilePathErrorKey: relativePath])
            }
            cursor = cursor.appendingPathComponent(component)
            guard let attrs = try? fm.attributesOfItem(atPath: cursor.path) else {
                break
            }
            let type = attrs[.type] as? FileAttributeType
            if type == .typeSymbolicLink {
                let resolved = cursor.resolvingSymlinksInPath().standardizedFileURL
                var isDir: ObjCBool = false
                guard fm.fileExists(atPath: resolved.path, isDirectory: &isDir),
                      isDir.boolValue,
                      isInside(resolved, root: canonicalRoot) else {
                    throw CocoaError(.fileWriteNoPermission, userInfo: [NSFilePathErrorKey: cursor.path])
                }
            } else if type != .typeDirectory {
                throw CocoaError(.fileWriteFileExists, userInfo: [NSFilePathErrorKey: cursor.path])
            }
        }
    }

    private static func writeInRoot(
        canonicalRoot: URL,
        relativePath: String,
        data: Data,
        createdFiles: inout [URL],
        createdDirs: inout [URL]
    ) throws {
        let fm = FileManager.default
        let parts = relativePath.split(separator: "/").map(String.init)
        guard let fileName = parts.last, !fileName.isEmpty, fileName != ".", fileName != ".." else {
            throw CocoaError(.fileWriteInvalidFileName, userInfo: [NSFilePathErrorKey: relativePath])
        }
        var dir = canonicalRoot
        for component in parts.dropLast() {
            guard !component.isEmpty, component != ".", component != ".." else {
                throw CocoaError(.fileWriteInvalidFileName, userInfo: [NSFilePathErrorKey: relativePath])
            }
            dir = dir.appendingPathComponent(component)
            if let attrs = try? fm.attributesOfItem(atPath: dir.path) {
                let type = attrs[.type] as? FileAttributeType
                if type == .typeSymbolicLink {
                    let resolved = dir.resolvingSymlinksInPath().standardizedFileURL
                    var isDir: ObjCBool = false
                    guard fm.fileExists(atPath: resolved.path, isDirectory: &isDir),
                          isDir.boolValue,
                          isInside(resolved, root: canonicalRoot) else {
                        throw CocoaError(.fileWriteNoPermission, userInfo: [NSFilePathErrorKey: dir.path])
                    }
                    dir = resolved
                } else if type != .typeDirectory {
                    throw CocoaError(.fileWriteFileExists, userInfo: [NSFilePathErrorKey: dir.path])
                }
            } else {
                try fm.createDirectory(at: dir, withIntermediateDirectories: false)
                createdDirs.append(dir)
            }
        }
        let target = dir.appendingPathComponent(fileName)
        try data.write(to: target, options: .withoutOverwriting)
        createdFiles.append(target)
    }
}
