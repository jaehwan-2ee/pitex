import Foundation

/// The files TeX read and wrote, resolved against each recorder PWD.
/// An SSH build can have the same PWD on both machines. Map its paths
/// onto the local working directory even when that name exists here.
public struct TeXRecorder: Sendable {
    public let inputs: [String]
    public let outputs: Set<String>

    public init(_ fls: String, workingDirectory: URL, onDevice: Bool = false) {
        let local = URL(fileURLWithPath: workingDirectory.path, isDirectory: true)
        var directory = local
        var device: String?
        var inputs: [String] = []
        var outputs = Set<String>()
        func resolve(_ raw: Substring) -> String {
            let path = String(raw)
            if let device, path.hasPrefix(device + "/") {
                return local.appendingPathComponent(String(path.dropFirst(device.count + 1))).standardizedFileURL.path
            }
            return URL(fileURLWithPath: path, relativeTo: directory).standardizedFileURL.path
        }
        for line in fls.split(whereSeparator: \.isNewline) {
            if line.hasPrefix("PWD ") {
                let pwd = URL(fileURLWithPath: String(line.dropFirst(4)), isDirectory: true).standardizedFileURL
                var isDirectory: ObjCBool = false
                if !onDevice, FileManager.default.fileExists(atPath: pwd.path, isDirectory: &isDirectory), isDirectory.boolValue {
                    (directory, device) = (pwd, nil)
                } else {
                    (directory, device) = (local, pwd.path)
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
