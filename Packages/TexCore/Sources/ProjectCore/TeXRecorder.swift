import Foundation

/// The files TeX read and wrote, resolved against each recorder PWD.
/// An SSH build can have the same PWD on both machines. Map its paths
/// onto the local working directory even when that name exists here.
public struct TeXRecorder: Sendable {
    public let inputs: [String]
    public let outputs: Set<String>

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
        let nestedSuffix: (withSlash: String, relative: String)? = {
            guard let root else { return nil }
            let rootPrefix = root.path == "/" ? "/" : root.path + "/"
            guard local.path.hasPrefix(rootPrefix), local.path.count > rootPrefix.count else { return nil }
            let relative = String(local.path.dropFirst(rootPrefix.count))
            return ("/" + relative, relative)
        }()
        var inputs: [String] = []
        var outputs = Set<String>()
        for section in sections {
            var directory = local
            var mapping: (device: String, mirror: URL)?
            if let rawPWD = section.pwd {
                let pwd = URL(fileURLWithPath: String(rawPWD), isDirectory: true).standardizedFileURL
                var isDirectory: ObjCBool = false
                if !onDevice, FileManager.default.fileExists(atPath: pwd.path, isDirectory: &isDirectory), isDirectory.boolValue {
                    (directory, mapping) = (pwd.resolvingSymlinksInPath().standardizedFileURL, nil)
                } else {
                    directory = local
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
                }
            }
            func resolve(_ raw: Substring) -> String {
                let path = String(raw)
                if let mapping, path.hasPrefix(mapping.device + "/") {
                    return mapping.mirror.appendingPathComponent(String(path.dropFirst(mapping.device.count + 1))).standardizedFileURL.path
                }
                return URL(fileURLWithPath: path, relativeTo: directory).standardizedFileURL.path
            }
            for entry in section.entries {
                let resolved = resolve(entry.path)
                if entry.isInput {
                    inputs.append(resolved)
                } else {
                    outputs.insert(resolved)
                }
            }
        }
        self.inputs = inputs
        self.outputs = outputs
    }

    private static func referencesNestedTarget(
        _ entries: [(isInput: Bool, path: Substring)],
        pwd: String,
        suffixRelative: String
    ) -> Bool {
        let relativePrefix = suffixRelative + "/"
        let absolutePrefix = (pwd == "/" ? "" : pwd) + "/" + relativePrefix
        return entries.contains { entry in
            guard entry.isInput else { return false }
            var path = entry.path
            if path.hasPrefix("/") {
                return path.hasPrefix(absolutePrefix)
            }
            while path.hasPrefix("./") {
                path = path.dropFirst(2)
            }
            return path.hasPrefix(relativePrefix)
        }
    }
}
