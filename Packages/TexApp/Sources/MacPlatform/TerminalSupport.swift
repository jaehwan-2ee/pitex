import Foundation

/// Parses and validates terminal OSC 7 current-working-directory reports
/// (e.g. `file://hostname/Users/me/project` or plain local paths), rejecting
/// remote hostnames, non-file URLs, and nonexistent directories.
public enum TerminalPathResolver {
    private final class HostNameCache: @unchecked Sendable {
        private let lock = NSLock()
        private var cached: Set<String>?
        private var warming = false

        func warm() {
            lock.lock()
            let shouldStart = cached == nil && !warming
            if shouldStart { warming = true }
            lock.unlock()
            guard shouldStart else { return }
            DispatchQueue.global(qos: .utility).async { [self] in
                let names = TerminalPathResolver.defaultLocalHostNames()
                self.lock.lock()
                self.cached = names
                self.warming = false
                self.lock.unlock()
            }
        }

        func current() -> Set<String> {
            lock.lock()
            let existing = cached
            let shouldStart = existing == nil && !warming
            if shouldStart { warming = true }
            lock.unlock()
            if let existing { return existing }
            if shouldStart {
                DispatchQueue.global(qos: .utility).async { [self] in
                    let names = TerminalPathResolver.defaultLocalHostNames()
                    self.lock.lock()
                    self.cached = names
                    self.warming = false
                    self.lock.unlock()
                }
            }
            return ["", "localhost"]
        }
    }

    private static let hostNameCache = HostNameCache()

    /// Starts resolving `ProcessInfo.processInfo.hostName` off the main thread.
    public static func warmLocalHostNames() {
        hostNameCache.warm()
    }

    /// Returns cached local host names without blocking the caller on DNS.
    public static func cachedLocalHostNames() -> Set<String> {
        hostNameCache.current()
    }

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

/// The variables of the embedded terminal's shell.
public enum TerminalEnvironment {
    /// `inherited` as an xterm in Pitex. An app opened from Finder has no
    /// locale, and without one `ls` prints a Korean file name as `???`, so it
    /// gets the UTF-8 locale of the system language (with that language's
    /// main region where macOS has none for the user's), else `en_US.UTF-8`.
    /// A locale the user has set stays.
    public static func variables(
        from inherited: [String: String],
        language: String? = Locale.preferredLanguages.first,
        isDirectory: (String) -> Bool = TerminalPathResolver.defaultIsDirectory
    ) -> [String: String] {
        var variables = inherited
        variables["TERM"] = "xterm-256color"
        variables["COLORTERM"] = "truecolor"
        variables["TERM_PROGRAM"] = "Pitex"
        // POSIX reads an empty one as unset.
        if ["LC_ALL", "LC_CTYPE", "LANG"].allSatisfy({ inherited[$0]?.isEmpty ?? true }) {
            let system = Locale.Language(identifier: language ?? "en-US")
            let main = Locale.Language(languageCode: system.languageCode, script: system.script)
            variables["LANG"] = [system, Locale.Language(identifier: main.maximalIdentifier)]
                .compactMap { language in
                    guard let code = language.languageCode, let region = language.region else { return nil }
                    return "\(code.identifier)_\(region.identifier).UTF-8"
                }
                .first { isDirectory("/usr/share/locale/" + $0) } ?? "en_US.UTF-8"
        }
        return variables
    }
}

/// Sanitizes pasted clipboard text before sending it to the terminal PTY.
public enum TerminalPasteSanitizer {
    /// Normalizes CRLF/LF to CR and, in bracketed-paste mode, strips C0 control
    /// characters (including ESC, which could inject `ESC [201~` to break out of
    /// bracketed paste) while preserving tab and Enter, matching Rust `#295`.
    public static func sanitize(_ text: String, bracketedPasteMode: Bool) -> String {
        let normalized = text
            .replacingOccurrences(of: "\r\n", with: "\n")
            .replacingOccurrences(of: "\n", with: "\r")
        guard bracketedPasteMode else { return normalized }
        return String(normalized.unicodeScalars.filter { scalar in
            scalar.value >= 0x20 || scalar.value == 0x09 || scalar.value == 0x0D
        })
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
