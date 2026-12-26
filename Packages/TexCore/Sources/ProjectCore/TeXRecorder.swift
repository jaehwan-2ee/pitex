import Foundation

/// The files TeX read and wrote, resolved against each recorder PWD.
/// An SSH build can have the same PWD on both machines. Map its paths
/// onto the local working directory even when that name exists here.
public struct TeXRecorder: Sendable {
    public let inputs: [String]
    public let outputs: Set<String>

    public init(_ fls: String, workingDirectory: URL, projectRoot: URL? = nil, onDevice: Bool = false) {
        let local = URL(fileURLWithPath: workingDirectory.path, isDirectory: true)
        var directory = local
        var mapping: (device: String, mirror: URL)?
        var inputs: [String] = []
        var outputs = Set<String>()
        func resolve(_ raw: Substring) -> String {
            let path = String(raw)
            if let mapping, path.hasPrefix(mapping.device + "/") {
                return mapping.mirror.appendingPathComponent(String(path.dropFirst(mapping.device.count + 1))).standardizedFileURL.path
            }
            return URL(fileURLWithPath: path, relativeTo: directory).standardizedFileURL.path
        }
        for line in fls.split(whereSeparator: \.isNewline) {
            if line.hasPrefix("PWD ") {
                let pwd = URL(fileURLWithPath: String(line.dropFirst(4)), isDirectory: true).standardizedFileURL
                var isDirectory: ObjCBool = false
                if !onDevice, FileManager.default.fileExists(atPath: pwd.path, isDirectory: &isDirectory), isDirectory.boolValue {
                    (directory, mapping) = (pwd, nil)
                } else {
                    directory = local
                    mapping = (pwd.path, local)
                    // A nested main can read siblings by absolute device paths.
                    // Widen the mapping only by the same project-relative suffix.
                    if onDevice, let root = projectRoot, local.path.hasPrefix(root.path + "/") {
                        let suffix = String(local.path.dropFirst(root.path.count))
                        if pwd.path.hasSuffix(suffix), pwd.path.count > suffix.count {
                            mapping = (String(pwd.path.dropLast(suffix.count)), root)
                        }
                    }
                }
            } else if line.hasPrefix("INPUT ") {
                inputs.append(resolve(line.dropFirst(6)))
            } else if line.hasPrefix("OUTPUT ") {
                outputs.insert(resolve(line.dropFirst(7)))
            }
        }
        self.inputs = inputs
        self.outputs = outputs
    }
}
