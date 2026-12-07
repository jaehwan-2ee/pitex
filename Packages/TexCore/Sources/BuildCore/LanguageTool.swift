import Foundation

/// Optional LanguageTool grammar checker (`/v2/check`). Off by default;
/// defaults to a local server (`http://localhost:8081`).
public enum LanguageTool {
    public static let enabledKey = "pitex.pref.editor.languageToolEnabled"
    public static let serverURLKey = "pitex.pref.editor.languageToolURL"
    public static let defaultServerURL = "http://localhost:8081"
    public static let timeoutSeconds: TimeInterval = 30

    public enum Failure: Error, Equatable, Sendable {
        case disabled
        case invalidURL(String)
        case httpStatus(Int, String)
        case transport(String)
        case badResponse(String)
    }

    /// Maps the spell-check language preference ("" or e.g. `en_US`) to a
    /// LanguageTool `language` parameter (`auto` or `en-US`).
    public static func languageCode(from spellCheckLanguage: String) -> String {
        let trimmed = spellCheckLanguage.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return "auto" }
        return trimmed.replacingOccurrences(of: "_", with: "-")
    }

    /// Builds `<serverURL>/v2/check`, rejecting non-http(s), malformed, or
    /// query/fragment-bearing URLs.
    public static func endpointURL(from serverURL: String) throws -> URL {
        var trimmed = serverURL.trimmingCharacters(in: .whitespacesAndNewlines)
        while trimmed.hasSuffix("/") { trimmed.removeLast() }
        guard !trimmed.isEmpty,
              !trimmed.contains("?"), !trimmed.contains("#"),
              let url = URL(string: trimmed + "/v2/check"),
              let scheme = url.scheme?.lowercased(),
              (scheme == "http" || scheme == "https"),
              let host = url.host, !host.isEmpty else {
            throw Failure.invalidURL(serverURL)
        }
        return url
    }

    /// Builds LanguageTool's `data` JSON annotation partitioning `source` into
    /// `{"text": ...}` for each UTF-8 byte range in `proseRanges` and
    /// `{"markup": ...}` for everything else. Concatenating every fragment
    /// reproduces `source` byte-for-byte, so match UTF-16 offsets map directly
    /// back to `source`.
    public static func annotationJSON(source: String, proseRanges: [Range<Int>]) throws -> String {
        let bytes = Array(source.utf8)
        let total = bytes.count
        let slice: (Int, Int) -> String = { start, end in
            String(decoding: bytes[start..<end], as: UTF8.self)
        }
        var items: [[String: String]] = []
        var cursor = 0
        for range in proseRanges {
            let start = min(max(range.lowerBound, cursor), total)
            let end = min(max(range.upperBound, start), total)
            if start > cursor {
                items.append(["markup": slice(cursor, start)])
            }
            if end > start {
                items.append(["text": slice(start, end)])
            }
            cursor = end
        }
        if cursor < total {
            items.append(["markup": slice(cursor, total)])
        }
        let data = try JSONSerialization.data(withJSONObject: ["annotation": items], options: [])
        return String(decoding: data, as: UTF8.self)
    }

    /// Builds the `application/x-www-form-urlencoded` POST body.
    public static func formBody(language: String, annotationJSON: String) -> Data {
        let body = "language=\(percentEncode(language))&data=\(percentEncode(annotationJSON))"
        return Data(body.utf8)
    }

    /// Parses a LanguageTool `/v2/check` JSON response into `BuildIssueRecord`
    /// warnings with 1-based line and 0-based UTF-16 column in `source`.
    public static func parseResponse(_ data: Data, source: String, file: String) throws -> [BuildIssueRecord] {
        struct Response: Decodable {
            struct Match: Decodable {
                struct Replacement: Decodable { let value: String }
                let message: String
                let offset: Int
                let length: Int?
                let replacements: [Replacement]?
            }
            let matches: [Match]
        }
        let decoded: Response
        do {
            decoded = try JSONDecoder().decode(Response.self, from: data)
        } catch {
            throw Failure.badResponse(error.localizedDescription)
        }
        let lineIndex = UTF16LineIndex(source: source)
        return decoded.matches.enumerated().map { index, match in
            let (line, column) = lineIndex.lineAndColumn(utf16Offset: match.offset)
            let suggestions = (match.replacements ?? []).map(\.value).filter { !$0.isEmpty }.prefix(3)
            let detail = suggestions.isEmpty
                ? match.message
                : "\(match.message) → \(suggestions.joined(separator: ", "))"
            return BuildIssueRecord(
                sequence: UInt64(index),
                severity: .warning,
                message: "LanguageTool: \(detail)",
                file: file,
                line: line,
                column: column
            )
        }
    }

    /// 1-based line and 0-based UTF-16 column for `utf16Offset` in `source`.
    public static func lineAndColumn(utf16Offset: Int, in source: String) -> (line: Int, column: Int) {
        let target = max(utf16Offset, 0)
        var line = 1
        var column = 0
        var count = 0
        for unit in source.utf16 {
            if count == target { break }
            if unit == 0x0A {
                line += 1
                column = 0
            } else {
                column += 1
            }
            count += 1
        }
        return (line, column)
    }

    private struct UTF16LineIndex {
        let lineStarts: [Int]
        let totalUTF16: Int

        init(source: String) {
            var starts: [Int] = [0]
            var offset = 0
            for unit in source.utf16 {
                offset += 1
                if unit == 0x0A {
                    starts.append(offset)
                }
            }
            self.lineStarts = starts
            self.totalUTF16 = offset
        }

        func lineAndColumn(utf16Offset: Int) -> (line: Int, column: Int) {
            let target = min(max(utf16Offset, 0), totalUTF16)
            var lo = 0
            var hi = lineStarts.count - 1
            while lo < hi {
                let mid = (lo + hi + 1) / 2
                if lineStarts[mid] <= target {
                    lo = mid
                } else {
                    hi = mid - 1
                }
            }
            return (lo + 1, target - lineStarts[lo])
        }
    }

    private static func percentEncode(_ string: String) -> String {
        var out = ""
        out.reserveCapacity(string.utf8.count)
        for byte in string.utf8 {
            let unreserved = (0x41...0x5A).contains(byte)
                || (0x61...0x7A).contains(byte)
                || (0x30...0x39).contains(byte)
                || byte == 0x2D || byte == 0x2E || byte == 0x5F || byte == 0x7E
            if unreserved {
                out.append(Character(UnicodeScalar(byte)))
            } else {
                out.append(String(format: "%%%02X", byte))
            }
        }
        return out
    }
}
