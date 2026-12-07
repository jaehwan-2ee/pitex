import Foundation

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
    /// already exists nothing is written.
    public func createProject(templatesRoot: URL, at folder: URL) throws -> URL {
        let files = try files(templatesRoot: templatesRoot)
        if let existing = files.first(where: {
            FileManager.default.fileExists(atPath: folder.appendingPathComponent($0.path).path)
        }) {
            throw CocoaError(.fileWriteFileExists, userInfo: [
                NSFilePathErrorKey: folder.appendingPathComponent(existing.path).path
            ])
        }
        for file in files {
            try Self.writeNew(file.data, to: folder.appendingPathComponent(file.path))
        }
        return folder.appendingPathComponent(files[0].path)
    }

    /// File → New Document → From Template: `main.tex` becomes the next free
    /// `untitled.tex` under `root`; each companion is written only when the
    /// project lacks it. Returns the written files, main first.
    public func addDocument(templatesRoot: URL, into root: URL) throws -> [URL] {
        let files = try files(templatesRoot: templatesRoot)
        let main = Self.untitledURL(in: root, fileExtension: "tex")
        try Self.writeNew(files[0].data, to: main)
        var written = [main]
        for file in files.dropFirst() {
            let url = root.appendingPathComponent(file.path)
            guard !FileManager.default.fileExists(atPath: url.path) else { continue }
            try Self.writeNew(file.data, to: url)
            written.append(url)
        }
        return written
    }

    /// `untitled.<ext>`, then `untitled-2.<ext>`… — the first free name.
    public static func untitledURL(in root: URL, fileExtension: String) -> URL {
        var index = 1
        var url = root.appendingPathComponent("untitled.\(fileExtension)")
        while FileManager.default.fileExists(atPath: url.path) {
            index += 1
            url = root.appendingPathComponent("untitled-\(index).\(fileExtension)")
        }
        return url
    }

    private static func writeNew(_ data: Data, to url: URL) throws {
        try FileManager.default.createDirectory(
            at: url.deletingLastPathComponent(), withIntermediateDirectories: true
        )
        try data.write(to: url, options: .withoutOverwriting)
    }
}
