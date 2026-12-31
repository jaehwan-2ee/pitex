import Foundation

extension URL {
    /// The file `name` means to a program running in `directory`. A URL takes the empty
    /// part in `runs//../data` for a folder that `..` leaves, so a run of slashes becomes one.
    public init(fileNamed name: String, from directory: URL) {
        let name = name.contains("//") ? name.replacingOccurrences(of: "/{2,}", with: "/", options: .regularExpression) : name
        self.init(fileURLWithPath: name, relativeTo: directory)
    }
}

/// The files TeX read and wrote, resolved against each recorder PWD.
/// An SSH build can have the same PWD on both machines. Map its paths
/// onto the local working directory even when that name exists here.
/// A copied project keeps the recorder of the original, which may still
/// be on this Mac: its paths move onto the copy too (R21D-05).
public struct TeXRecorder: Sendable {
    public let inputs: [String]
    public let outputs: Set<String>
    /// The inputs that the recorder names by a relative path, with that name.
    public let relativeInputs: [(name: String, path: String)]

    public init(_ fls: String, workingDirectory: URL, projectRoot: URL? = nil, onDevice: Bool = false) {
        let local = URL(fileURLWithPath: workingDirectory.path, isDirectory: true)
            .resolvingSymlinksInPath().standardizedFileURL
        let root = projectRoot.map {
            URL(fileURLWithPath: $0.path, isDirectory: true)
                .resolvingSymlinksInPath().standardizedFileURL
        }
        var sections: [(pwd: Substring?, entries: [(isInput: Bool, path: Substring)])] = [(nil, [])]
        for line in fls.split(whereSeparator: \.isNewline) {
            if line.hasPrefix("PWD ") {
                sections.append((line.dropFirst(4), []))
            } else if line.hasPrefix("INPUT ") {
                sections[sections.count - 1].entries.append((true, line.dropFirst(6)))
            } else if line.hasPrefix("OUTPUT ") {
                sections[sections.count - 1].entries.append((false, line.dropFirst(7)))
            }
        }
        // The build ran for this folder when it started there, or read or wrote a file of it from elsewhere.
        let isOwnRun = !onDevice && sections.contains { section in
            guard let pwd = section.pwd else { return false }
            let folder = URL(fileURLWithPath: String(pwd), isDirectory: true)
            return Self.isSameFolder(folder, local) || section.entries.contains {
                Self.isSameFolder(URL(fileNamed: String($0.path), from: folder).standardizedFileURL.deletingLastPathComponent(), local)
            }
        }
        let nestedSuffix: (withSlash: String, relative: String)? = {
            guard let root else { return nil }
            let rootPrefix = root.path == "/" ? "/" : root.path + "/"
            guard local.path.hasPrefix(rootPrefix), local.path.count > rootPrefix.count else { return nil }
            let relative = String(local.path.dropFirst(rootPrefix.count))
            return ("/" + relative, relative)
        }()
        var inputs: [String] = []
        var outputs = Set<String>()
        var relativeInputs: [(name: String, path: String)] = []
        var copied: (device: String, mirror: URL)?
        for section in sections {
            var directory = local
            var mapping: (device: String, mirror: URL)?
            // The recorded folder of a copy's original: what lies outside the original is not part of the copy.
            var original: URL?
            if let rawPWD = section.pwd {
                let pwd = URL(fileURLWithPath: String(rawPWD), isDirectory: true).standardizedFileURL
                var isDirectory: ObjCBool = false
                let isHere = !onDevice && FileManager.default.fileExists(atPath: pwd.path, isDirectory: &isDirectory) && isDirectory.boolValue
                if isHere, isOwnRun {
                    directory = [local, root].compactMap { $0 }.first { Self.isSameFolder(pwd, $0) }
                        ?? pwd.resolvingSymlinksInPath().standardizedFileURL
                    mapping = (pwd.path, directory)
                } else {
                    directory = local
                    original = isHere ? pwd : nil
                    mapping = pwd.path == "/" ? nil : (pwd.path, local)
                    if let root, let suffix = nestedSuffix {
                        if Self.referencesNestedTarget(section.entries, pwd: pwd.path, suffixRelative: suffix.relative) {
                            // A remote build run from the project root records paths
                            // relative to the root rather than the nested target folder.
                            directory = root
                            mapping = pwd.path == "/" ? nil : (pwd.path, root)
                        } else if pwd.path.hasSuffix(suffix.withSlash), pwd.path.count > suffix.withSlash.count {
                            // A nested main can read siblings by absolute device paths.
                            // Widen the mapping only by the same project-relative suffix.
                            mapping = (String(pwd.path.dropLast(suffix.withSlash.count)), root)
                        }
                    }
                    if original != nil {
                        // A tool may have run in a subfolder of the original after TeX.
                        if let copied, pwd.path.hasPrefix(copied.device + "/") { mapping = copied }
                        copied = mapping
                    }
                }
            }
            func resolve(_ raw: Substring) -> String {
                var path = String(raw)
                if let original { path = URL(fileNamed: path, from: original).standardizedFileURL.path }
                if let mapping, path.hasPrefix(mapping.device + "/") {
                    return mapping.mirror.appendingPathComponent(String(path.dropFirst(mapping.device.count + 1))).standardizedFileURL.path
                }
                return URL(fileNamed: path, from: directory).standardizedFileURL.path
            }
            for entry in section.entries {
                let resolved = resolve(entry.path)
                if entry.isInput {
                    inputs.append(resolved)
                    if !entry.path.hasPrefix("/") { relativeInputs.append((String(entry.path), resolved)) }
                } else {
                    outputs.insert(resolved)
                }
            }
        }
        self.inputs = inputs
        self.outputs = outputs
        self.relativeInputs = relativeInputs
    }

    /// The same folder on disk, also through a link or in another letter case.
    private static func isSameFolder(_ lhs: URL, _ rhs: URL) -> Bool {
        var a = stat(), b = stat()
        return stat(lhs.path, &a) == 0 && stat(rhs.path, &b) == 0 && a.st_dev == b.st_dev && a.st_ino == b.st_ino
    }

    private static func referencesNestedTarget(
        _ entries: [(isInput: Bool, path: Substring)],
        pwd: String,
        suffixRelative: String
    ) -> Bool {
        let below = (pwd == "/" ? "" : pwd) + "/"
        let names = entries.lazy.filter(\.isInput).compactMap { entry -> Substring? in
            var path = entry.path
            if path.hasPrefix("/") {
                guard path.hasPrefix(below) else { return nil }
                path = path.dropFirst(below.count)
            }
            while path.hasPrefix("./") { path = path.dropFirst(2) }
            return path
        }
        let isNested = { (path: Substring) in path.hasPrefix(suffixRelative + "/") }
        // `…/paper` is the main's folder or a project of that name. Only the main source,
        // which TeX opens first after a preamble format, tells: `paper/chapter` can also be `paper/paper/chapter`.
        return pwd.hasSuffix("/" + suffixRelative) ? names.first { !$0.hasSuffix(".fmt") }.map(isNested) ?? false : names.contains(where: isNested)
    }
}
