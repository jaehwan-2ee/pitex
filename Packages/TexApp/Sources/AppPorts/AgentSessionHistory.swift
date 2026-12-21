import Foundation

/// The history list's row model, shared with the GTK shell (`agent.rs`):
/// which backend owns a saved chat, how old it is, and the title search.
public enum AgentSessionHistory {
    /// Bridge mirrors are named `<backend>-<id>.jsonl`; any other file is pi's own.
    /// `codex` and `grok` are retired direct backends, recognised only so their old
    /// mirrors stay out of the history list instead of opening as pi sessions.
    public static func source(fileName: String) -> String {
        ["claude", "agy", "codex", "grok"].first { fileName.hasPrefix("\($0)-") } ?? "pi"
    }

    /// The chat a restart reopens: the live `sessionFile` when `backend` owns it and it was
    /// saved. Otherwise (another backend, nothing on disk yet) the restart opens a fresh chat.
    public static func reopenable(
        sessionFile: String?,
        backend: String,
        exists: (String) -> Bool = { FileManager.default.fileExists(atPath: $0) }
    ) -> String? {
        guard let path = sessionFile, !path.isEmpty,
              source(fileName: URL(fileURLWithPath: path).lastPathComponent) == backend,
              exists(path) else { return nil }
        return path
    }

    /// The row badge: product names, the same in every language.
    public static func sourceLabel(_ source: String) -> String {
        switch source {
        case "claude": "Claude Code"
        case "agy": "Antigravity"
        default: "pi"
        }
    }

    /// How a row's age reads: "Just now", "5 min ago", "3 h ago", "Yesterday", "4 days ago", then the date.
    public enum Age: Equatable, Sendable {
        case justNow
        case minutes(Int)
        case hours(Int)
        case yesterday
        case days(Int)
        case date
    }

    public static func age(of date: Date, now: Date) -> Age {
        let seconds = max(0, Int(now.timeIntervalSince(date)))
        switch seconds {
        case ..<60: return .justNow
        case ..<3_600: return .minutes(seconds / 60)
        case ..<86_400: return .hours(seconds / 3_600)
        case ..<172_800: return .yesterday
        case ..<604_800: return .days(seconds / 86_400)
        default: return .date
        }
    }

    /// Every word of `query` appears in the title, ignoring case.
    public static func matches(title: String, query: String) -> Bool {
        query.split(whereSeparator: \.isWhitespace).allSatisfy {
            title.range(of: $0, options: [.caseInsensitive, .diacriticInsensitive]) != nil
        }
    }

    /// Bounded, collision-free folder name for a project's saved sessions.
    /// Uses an ASCII prefix from the project folder name plus a 96-bit SHA-256
    /// digest of the standardized path so distinct projects never collide and
    /// long paths never exceed `NAME_MAX` (255 bytes).
    public static func sessionDirectoryName(for standardizedPath: String) -> String {
        let lastComponent = URL(fileURLWithPath: standardizedPath).lastPathComponent
        let sanitized = String(lastComponent.unicodeScalars.compactMap { scalar -> Character? in
            let v = scalar.value
            if (v >= 0x30 && v <= 0x39) || (v >= 0x41 && v <= 0x5A) || (v >= 0x61 && v <= 0x7A) {
                return Character(scalar)
            }
            return "-"
        })
        let trimmed = sanitized.trimmingCharacters(in: CharacterSet(charactersIn: "-"))
        let prefix = String((trimmed.isEmpty ? "project" : trimmed).prefix(48))
        let digest = sha256Hex(Data(standardizedPath.utf8)).prefix(24)
        return "\(prefix)-\(digest)"
    }

    /// The folder name releases up to 1.2.10 used (`-Users-me-Paper`), before `sessionDirectoryName`.
    public static func legacySessionDirectoryName(for standardizedPath: String) -> String {
        String(standardizedPath.map { $0.isLetter || $0.isNumber ? $0 : "-" })
    }

    /// The bridge's per-project map from a session file to its CLI conversation id.
    static let sessionIndexName = "codex-session-index.json"

    /// The saved-sessions folder of the project at `standardizedPath` under `base`. A folder
    /// still under the legacy name moves to the current one, or merges into it when the current
    /// one exists too, so earlier chats stay listed. A move that fails is tried again next time.
    public static func sessionDirectory(
        for standardizedPath: String, in base: URL, fileManager: FileManager = .default
    ) -> URL {
        let directory = base.appendingPathComponent(sessionDirectoryName(for: standardizedPath), isDirectory: true)
        let legacy = base.appendingPathComponent(legacySessionDirectoryName(for: standardizedPath), isDirectory: true)
        if legacy != directory, fileManager.fileExists(atPath: legacy.path) {
            if fileManager.fileExists(atPath: directory.path)
                || (try? fileManager.moveItem(at: legacy, to: directory)) == nil {
                mergeLegacySessions(from: legacy, into: directory, fileManager: fileManager)
            }
        }
        dropDuplicateMirrors(in: directory, fileManager: fileManager)
        return directory
    }

    /// Moves each legacy chat the current folder lacks, adds the legacy index entries the current
    /// index lacks, and removes the legacy folder once nothing is left in it.
    private static func mergeLegacySessions(from legacy: URL, into directory: URL, fileManager: FileManager) {
        guard (try? fileManager.createDirectory(at: directory, withIntermediateDirectories: true)) != nil else { return }
        let names = (try? fileManager.contentsOfDirectory(atPath: legacy.path)) ?? []
        for name in names where name.hasSuffix(".jsonl") {
            let target = directory.appendingPathComponent(name)
            if !fileManager.fileExists(atPath: target.path) {
                try? fileManager.moveItem(at: legacy.appendingPathComponent(name), to: target)
            }
        }
        mergeLegacyIndex(from: legacy, into: directory, fileManager: fileManager)
        if let rest = try? fileManager.contentsOfDirectory(atPath: legacy.path), rest.isEmpty {
            try? fileManager.removeItem(at: legacy)
        }
    }

    private static func loadIndex(_ url: URL, fileManager: FileManager) -> [String: Any]? {
        guard let data = fileManager.contents(atPath: url.path),
              let object = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
              object["version"] as? Int == 1, object["sessions"] is [String: Any] else { return nil }
        return object
    }

    private static func writeIndex(_ index: [String: Any], to url: URL) -> Bool {
        guard let data = try? JSONSerialization.data(
            withJSONObject: index, options: [.prettyPrinted, .sortedKeys, .withoutEscapingSlashes]
        ) else { return false }
        return (try? data.write(to: url, options: .atomic)) != nil
    }

    /// An index file that cannot be read, or the current one that cannot be parsed, stays as it is.
    private static func mergeLegacyIndex(from legacy: URL, into directory: URL, fileManager: FileManager) {
        let legacyFile = legacy.appendingPathComponent(sessionIndexName)
        let currentFile = directory.appendingPathComponent(sessionIndexName)
        guard let old = loadIndex(legacyFile, fileManager: fileManager) else { return }
        var index: [String: Any] = ["version": 1, "sessions": [String: Any]()]
        if fileManager.fileExists(atPath: currentFile.path) {
            guard let current = loadIndex(currentFile, fileManager: fileManager) else { return }
            index = current
        }
        var sessions = index["sessions"] as? [String: Any] ?? [:]
        let known = Set(sessions.keys.map { URL(fileURLWithPath: $0).lastPathComponent })
        let missing = (old["sessions"] as? [String: Any] ?? [:])
            .filter { !known.contains(URL(fileURLWithPath: $0.key).lastPathComponent) }
        if !missing.isEmpty {
            sessions.merge(missing) { current, _ in current }
            index["sessions"] = sessions
            guard writeIndex(index, to: currentFile) else { return }
        }
        try? fileManager.removeItem(at: legacyFile)
    }

    /// 1.2.11 to 1.2.13 mirrored chats Pitex had started as bare `<prefix>-<threadId>.jsonl`
    /// files, and 1.2.13 merged the legacy chats next to them (R10M-07). A mirror whose thread
    /// another indexed chat holds on disk is a duplicate: it and its entry go, so the chat is
    /// listed once. Without that chat file the mirror is the only copy and stays (R10L-03).
    private static func dropDuplicateMirrors(in directory: URL, fileManager: FileManager) {
        let file = directory.appendingPathComponent(sessionIndexName)
        guard var index = loadIndex(file, fileManager: fileManager),
              var sessions = index["sessions"] as? [String: Any] else { return }
        func thread(_ record: Any) -> String? {
            ((record as? [String: Any])?["threadId"] as? String).flatMap { $0.isEmpty ? nil : $0 }
        }
        var replaced: [String: String] = [:]  // mirror file name → its thread
        for (key, record) in sessions {
            let name = URL(fileURLWithPath: key).lastPathComponent
            guard let thread = thread(record) else { continue }
            let mirror = "\(source(fileName: name))-\(thread).jsonl"
            if mirror != name, fileManager.fileExists(atPath: directory.appendingPathComponent(name).path) {
                replaced[mirror] = thread
            }
        }
        var dropped: [String] = []
        for (key, record) in sessions {
            let name = URL(fileURLWithPath: key).lastPathComponent
            guard let mirrorThread = replaced[name], thread(record) == mirrorThread else { continue }
            sessions[key] = nil
            dropped.append(name)
        }
        guard !dropped.isEmpty else { return }
        index["sessions"] = sessions
        guard writeIndex(index, to: file) else { return }
        for name in dropped { try? fileManager.removeItem(at: directory.appendingPathComponent(name)) }
    }

    /// Extracts a session's display title from the head of a `.jsonl` transcript.
    /// - Rejects sessions whose header `cwd` belongs to another project when `expectedProjectPath` is provided.
    /// - Continues scanning past image-only / empty user prompts for the first non-empty text,
    ///   and falls back to `"Image message"` if all user turns were image-only.
    public static func sessionTitle(
        fromJSONLHead head: String,
        expectedProjectPath: String? = nil
    ) -> String? {
        var scan = TitleScan(expectedProjectPath: expectedProjectPath)
        for line in head.split(separator: "\n") {
            if let verdict = scan.feed(Data(line.utf8)) { return verdict.title }
        }
        return scan.fallback
    }

    /// `sessionTitle(fromJSONLHead:)` for a file, reading `chunkSize` bytes at a time and
    /// stopping at the first line that decides the title, so a long transcript is not loaded.
    /// Only the first `maxLines` lines count, and a line may run up to `maxLineBytes`, because
    /// pi stores a first message's images inline. A longer line is skipped.
    public static func sessionTitle(
        reading handle: FileHandle,
        expectedProjectPath: String? = nil,
        maxLines: Int = 128,
        maxLineBytes: Int = AgentStdoutAssembler.defaultMaxLineBytes,
        chunkSize: Int = 16 * 1024
    ) -> String? {
        var scan = TitleScan(expectedProjectPath: expectedProjectPath)
        var assembler = AgentStdoutAssembler(maxLineBytes: maxLineBytes)
        var seen = 0
        while seen < maxLines, let chunk = try? handle.read(upToCount: chunkSize), !chunk.isEmpty {
            for item in assembler.append(chunk) {
                seen += 1
                if case .line(let line) = item, let verdict = scan.feed(line) { return verdict.title }
                if seen == maxLines { return scan.fallback }
            }
        }
        // A last line without a newline.
        if seen < maxLines, let verdict = scan.feed(assembler.buffered) { return verdict.title }
        return scan.fallback
    }

    /// Reads JSONL lines until one decides the title or shows another project's transcript.
    private struct TitleScan {
        enum Verdict {
            case title(String)
            case otherProject

            var title: String? {
                if case .title(let text) = self { text } else { nil }
            }
        }

        let expectedCanonical: String?
        var sawUserMessage = false

        init(expectedProjectPath: String?) {
            expectedCanonical = expectedProjectPath.map(AgentSessionHistory.canonicalPath)
        }

        var fallback: String? { sawUserMessage ? "Image message" : nil }

        /// Set once `line` settles it; nil means keep reading.
        mutating func feed(_ line: Data) -> Verdict? {
            guard let entry = try? JSONSerialization.jsonObject(with: line) as? [String: Any],
                  let type = entry["type"] as? String else { return nil }
            if type == "session",
               let expectedCanonical,
               let cwd = entry["cwd"] as? String, !cwd.isEmpty {
                return AgentSessionHistory.canonicalPath(cwd) == expectedCanonical ? nil : .otherProject
            }
            guard type == "message",
                  let message = entry["message"] as? [String: Any],
                  message["role"] as? String == "user" else { return nil }
            sawUserMessage = true
            let title = AgentSessionHistory.userPromptText(message)
            return title.isEmpty ? nil : .title(String(title.prefix(120)))
        }
    }

    /// A user message as typed: prose prompts carry the `<editor-context>` envelope in front.
    public static func userPromptText(_ message: [String: Any]) -> String {
        let raw = message["content"] as? String
            ?? (message["content"] as? [[String: Any]] ?? [])
                .compactMap { $0["text"] as? String }
                .joined(separator: "\n")
        guard raw.hasPrefix("<editor-context>"),
              let end = raw.range(of: "\n</editor-context>\n") else {
            return raw.trimmingCharacters(in: .whitespacesAndNewlines)
        }
        return raw[end.upperBound...].trimmingCharacters(in: .whitespacesAndNewlines)
    }

    /// Structural fingerprint of `auth.json` for config-change watching:
    /// captures logged-in provider keys and non-OAuth credentials while ignoring
    /// OAuth access/refresh/expires token rotation so background token refreshes
    /// do not restart running agent turns. Returns nil if unparseable.
    public static func authConfigFingerprint(_ data: Data) -> String? {
        guard let object = try? JSONSerialization.jsonObject(with: data) as? [String: Any] else {
            return nil
        }
        var parts: [String] = []
        for provider in object.keys.sorted() {
            if let cred = object[provider] as? [String: Any],
               (cred["type"] as? String) == "oauth" {
                parts.append("\(provider)=oauth")
            } else if let encoded = try? JSONSerialization.data(
                withJSONObject: [provider: object[provider] ?? NSNull()],
                options: [.sortedKeys]
            ) {
                parts.append(sha256Hex(encoded))
            } else {
                parts.append("\(provider)=other")
            }
        }
        return parts.joined(separator: "|")
    }

    private static func canonicalPath(_ path: String) -> String {
        URL(fileURLWithPath: path).resolvingSymlinksInPath().standardizedFileURL.path
    }

    /// Pure-Swift SHA-256 (FIPS 180-4) so `AppPorts` stays Foundation-only across macOS and Linux.
    private static func sha256Hex(_ input: Data) -> String {
        let k: [UInt32] = [
            0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
            0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
            0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
            0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
            0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
            0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
            0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
            0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
        ]
        var h: [UInt32] = [
            0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
            0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
        ]
        var bytes = [UInt8](input)
        let bitLen = UInt64(bytes.count) &* 8
        bytes.append(0x80)
        while bytes.count % 64 != 56 { bytes.append(0) }
        for shift in stride(from: 56, through: 0, by: -8) {
            bytes.append(UInt8((bitLen >> shift) & 0xff))
        }
        var w = [UInt32](repeating: 0, count: 64)
        for chunkStart in stride(from: 0, to: bytes.count, by: 64) {
            for i in 0..<16 {
                let b = chunkStart + i * 4
                w[i] = (UInt32(bytes[b]) << 24) | (UInt32(bytes[b + 1]) << 16)
                    | (UInt32(bytes[b + 2]) << 8) | UInt32(bytes[b + 3])
            }
            for i in 16..<64 {
                let s0 = ror(w[i - 15], 7) ^ ror(w[i - 15], 18) ^ (w[i - 15] >> 3)
                let s1 = ror(w[i - 2], 17) ^ ror(w[i - 2], 19) ^ (w[i - 2] >> 10)
                w[i] = w[i - 16] &+ s0 &+ w[i - 7] &+ s1
            }
            var a = h[0], b = h[1], c = h[2], d = h[3], e = h[4], f = h[5], g = h[6], hh = h[7]
            for i in 0..<64 {
                let s1 = ror(e, 6) ^ ror(e, 11) ^ ror(e, 25)
                let ch = (e & f) ^ ((~e) & g)
                let t1 = hh &+ s1 &+ ch &+ k[i] &+ w[i]
                let s0 = ror(a, 2) ^ ror(a, 13) ^ ror(a, 22)
                let maj = (a & b) ^ (a & c) ^ (b & c)
                let t2 = s0 &+ maj
                hh = g; g = f; f = e; e = d &+ t1
                d = c; c = b; b = a; a = t1 &+ t2
            }
            h[0] &+= a; h[1] &+= b; h[2] &+= c; h[3] &+= d
            h[4] &+= e; h[5] &+= f; h[6] &+= g; h[7] &+= hh
        }
        return h.map { String(format: "%08x", $0) }.joined()
    }

    private static func ror(_ value: UInt32, _ bits: UInt32) -> UInt32 {
        (value >> bits) | (value << (32 - bits))
    }
}
