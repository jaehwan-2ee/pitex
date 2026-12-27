@_implementationOnly import CSyncTeX
import Foundation

public enum SyncTeXOpenResult: Sendable {
    case opened(SyncTeXIndex)
    case budgetExceeded
    case failed
}

/// A .synctex(.gz) parsed once and queried in process. Each query returns
/// exactly what `synctex view` / `synctex edit` print from
/// "SyncTeX result begin" through "SyncTeX result end", or "" when the CLI
/// prints no result block, so callers keep their CLI-output parsers.
public final class SyncTeXIndex: @unchecked Sendable {
    private let handle: OpaquePointer
    /// The C handle is not thread-safe; every query holds this lock.
    private let lock = NSLock()

    private enum RawOpenResult {
        case opened(OpaquePointer)
        case budgetExceeded
        case failed
    }

    private init(handle: OpaquePointer) {
        self.handle = handle
    }

    /// Parses the .synctex(.gz) next to the PDF at `outputURL`; nil when it
    /// is missing, unreadable, or refused by the parser budget.
    public convenience init?(outputURL: URL) {
        guard case .opened(let handle) = Self.openRaw(outputURL: outputURL) else { return nil }
        self.init(handle: handle)
    }

    /// Parses the .synctex(.gz) next to `outputURL`, distinguishing a parser
    /// safety-budget refusal from a missing or unreadable file. When a usable
    /// `.synctex.gz` is selected beside an empty or older plain `.synctex`,
    /// stages only `.synctex.gz` into a private temp directory so upstream's
    /// plain-first lookup cannot mask it.
    public static func open(outputURL: URL) -> SyncTeXOpenResult {
        switch openRaw(outputURL: outputURL) {
        case .opened(let handle): return .opened(SyncTeXIndex(handle: handle))
        case .budgetExceeded: return .budgetExceeded
        case .failed: return .failed
        }
    }

    private static func openRaw(outputURL: URL) -> RawOpenResult {
        let companion = companionURL(for: outputURL)
        let plain = outputURL.deletingPathExtension().appendingPathExtension("synctex")
        if companion.pathExtension == "gz", FileManager.default.fileExists(atPath: plain.path) {
            return openStagedGzip(companion)
        }
        return openDirect(outputURL)
    }

    /// Returns the preferred `.synctex` or `.synctex.gz` companion for `pdfURL`.
    /// Skips empty or unreadable plain `.synctex` files so they do not hide a
    /// valid `.synctex.gz`; when both are usable, prefers the newer one (and
    /// plain on a tie, matching upstream).
    public static func companionURL(for pdfURL: URL) -> URL {
        let plain = pdfURL.deletingPathExtension().appendingPathExtension("synctex")
        let gz = plain.appendingPathExtension("gz")
        let plainDate = usableDate(of: plain)
        let gzDate = usableDate(of: gz)
        switch (plainDate, gzDate) {
        case let (p?, g?):
            return g > p ? gz : plain
        case (_?, nil):
            return plain
        case (nil, _?):
            return gz
        case (nil, nil):
            let gzIsFile = (try? gz.resourceValues(forKeys: [.isRegularFileKey]))?.isRegularFile == true
            let plainIsFile = (try? plain.resourceValues(forKeys: [.isRegularFileKey]))?.isRegularFile == true
            return (gzIsFile || !plainIsFile) ? gz : plain
        }
    }

    /// Returns true when `url` starts with at least one non-empty `Input:` record.
    public static func companionHasInput(_ url: URL) -> Bool {
        let limit = 262_144
        let data: Data
        if url.pathExtension == "gz" {
            guard let decompressed = try? SyncTeXGzip.decompress(at: url, maxBytes: limit) else {
                return false
            }
            data = decompressed
        } else {
            guard let handle = try? FileHandle(forReadingFrom: url) else { return false }
            defer { try? handle.close() }
            guard let prefix = try? handle.read(upToCount: limit) else { return false }
            data = prefix
        }
        // When capped at `limit`, trim to the last newline so we never split a
        // multi-byte UTF-8 path or partial `Input:` line.
        let slice: Data
        if data.count == limit, let lastNewline = data.lastIndex(of: 0x0A) {
            slice = data[..<lastNewline]
        } else {
            slice = data
        }
        guard let text = String(data: slice, encoding: .utf8) else { return false }
        for line in text.split(separator: "\n", omittingEmptySubsequences: false) where line.hasPrefix("Input:") {
            let body = line.dropFirst("Input:".count)
            guard let separator = body.firstIndex(of: ":"),
                  Int(body[..<separator].trimmingCharacters(in: .whitespaces)) != nil else { continue }
            let recorded = body[body.index(after: separator)...].trimmingCharacters(in: .whitespaces)
            if !recorded.isEmpty { return true }
        }
        return false
    }

    private static func usableDate(of url: URL) -> Date? {
        let values = try? url.resourceValues(forKeys: [.fileSizeKey, .contentModificationDateKey, .isRegularFileKey])
        guard values?.isRegularFile == true, let size = values?.fileSize, size > 0, companionHasInput(url) else {
            return nil
        }
        return values?.contentModificationDate ?? .distantPast
    }

    private static func openDirect(_ outputURL: URL) -> RawOpenResult {
        var status: Int32 = Int32(PITEX_SYNCTEX_OPEN_FAILED)
        let raw = outputURL.withUnsafeFileSystemRepresentation { path in
            pitex_synctex_open_status(path, &status)
        }
        if let raw {
            return .opened(raw)
        }
        return status == Int32(PITEX_SYNCTEX_OPEN_BUDGET_EXCEEDED) ? .budgetExceeded : .failed
    }

    private static func openStagedGzip(_ gzURL: URL) -> RawOpenResult {
        let fm = FileManager.default
        let staging = fm.temporaryDirectory.appendingPathComponent("pitex-synctex-\(UUID().uuidString)", isDirectory: true)
        do {
            try fm.createDirectory(at: staging, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
        } catch {
            return .failed
        }
        defer { try? fm.removeItem(at: staging) }
        let stagedGz = staging.appendingPathComponent("document.synctex.gz")
        let stagedPDF = staging.appendingPathComponent("document.pdf")
        do {
            try fm.linkItem(at: gzURL, to: stagedGz)
        } catch {
            do {
                try fm.copyItem(at: gzURL, to: stagedGz)
            } catch {
                return .failed
            }
        }
        return openDirect(stagedPDF)
    }

    deinit { pitex_synctex_close(handle) }

    /// `synctex view -i line:column:input -o outputLabel`; nil only when out of memory.
    public func view(input: String, line: Int, column: Int, outputLabel: String) -> String? {
        lock.withLock {
            Self.take(pitex_synctex_view(handle, input, Int32(clamping: line), Int32(clamping: column), outputLabel))
        }
    }

    /// `synctex edit -o page:x:y:outputLabel`; nil only when out of memory.
    public func edit(page: Int, x: Double, y: Double, outputLabel: String) -> String? {
        lock.withLock { Self.take(pitex_synctex_edit(handle, Int32(clamping: page), x, y, outputLabel)) }
    }

    /// The `Input:tag:name` records the parse kept, one per line, so a caller
    /// needing the source table never decompresses the file again.
    public var inputLines: String {
        lock.withLock { Self.take(pitex_synctex_inputs(handle)) ?? "" }
    }

    private static func take(_ text: UnsafeMutablePointer<CChar>?) -> String? {
        guard let text else { return nil }
        defer { pitex_synctex_free_text(text) }
        return String(cString: text)
    }
}
