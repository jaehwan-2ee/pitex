import Foundation

/// Parses and validates terminal OSC 7 current-working-directory reports
/// (e.g. `file://hostname/Users/me/project` or plain local paths), rejecting
/// remote hostnames, non-file URLs, and nonexistent directories.
public enum TerminalPathResolver {
    public static func defaultLocalHostNames() -> Set<String> {
        let full = ProcessInfo.processInfo.hostName.lowercased()
        var names: Set<String> = ["", "localhost"]
        if !full.isEmpty {
            names.insert(full)
            if let short = full.split(separator: ".").first {
                names.insert(String(short))
            }
        }
        return names
    }

    public static func defaultIsDirectory(_ path: String) -> Bool {
        var isDir: ObjCBool = false
        return FileManager.default.fileExists(atPath: path, isDirectory: &isDir) && isDir.boolValue
    }

    public static func resolveOSC7Directory(
        _ raw: String?,
        fallback: URL?,
        localHostNames: Set<String> = defaultLocalHostNames(),
        isDirectory: (String) -> Bool = defaultIsDirectory
    ) -> URL? {
        guard let trimmed = raw?.trimmingCharacters(in: .whitespacesAndNewlines),
              !trimmed.isEmpty else {
            return fallback
        }

        let candidatePath: String
        if trimmed.lowercased().hasPrefix("file:") {
            guard let url = URL(string: trimmed),
                  url.scheme?.lowercased() == "file" else {
                return fallback
            }
            if let host = url.host?.lowercased(), !host.isEmpty,
               !localHostNames.contains(host) {
                return fallback
            }
            candidatePath = url.path
        } else if trimmed.contains("://") {
            return fallback
        } else if trimmed.hasPrefix("/") {
            candidatePath = trimmed
        } else {
            return fallback
        }

        guard candidatePath.hasPrefix("/"), isDirectory(candidatePath) else {
            return fallback
        }
        return URL(fileURLWithPath: candidatePath, isDirectory: true)
    }
}

/// Respawn guard for the embedded terminal shell: stops rapid crash loops after
/// one retry, while resetting once a shell has stayed up for a clean run.
public struct TerminalRespawnPolicy: Sendable {
    public let cleanRunThreshold: TimeInterval
    public private(set) var attemptedRespawn = false
    private var startedAt: TimeInterval?

    public init(cleanRunThreshold: TimeInterval = 2.0) {
        self.cleanRunThreshold = cleanRunThreshold
    }

    public mutating func recordStart(at now: TimeInterval) {
        startedAt = now
    }

    public mutating func resetForExplicitAction() {
        attemptedRespawn = false
    }

    public mutating func shouldAutoRespawn(terminatedAt now: TimeInterval) -> Bool {
        let wasCleanRun = startedAt.map { (now - $0) >= cleanRunThreshold } ?? false
        startedAt = nil
        if wasCleanRun {
            attemptedRespawn = false
            return true
        }
        guard !attemptedRespawn else { return false }
        attemptedRespawn = true
        return true
    }
}

/// Classifies URLs delivered to the app by Launch Services (`application(_:open:)`
/// and SwiftUI `.onOpenURL`) so non-file URLs such as `pitex://...` are never
/// routed through document/project file-opening paths.
public enum IncomingURLRoute: Equatable, Sendable {
    case file(URL)
    case unsupported(URL, reason: String)

    public static func classify(_ url: URL) -> IncomingURLRoute {
        if url.isFileURL {
            return .file(url.standardizedFileURL)
        }
        let scheme = url.scheme?.lowercased() ?? ""
        if scheme == "pitex" {
            return .unsupported(url, reason: "Unsupported Pitex link: \(url.absoluteString)")
        }
        return .unsupported(
            url,
            reason: "Unsupported URL scheme: \(scheme.isEmpty ? url.absoluteString : scheme)"
        )
    }
}
