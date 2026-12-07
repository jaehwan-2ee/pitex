import Foundation

/// The build log shown in the console keeps its first 4 MiB; a runaway
/// `\message` loop must not grow one string (and its layout) without bound.
/// Same rule as the Rust `append_build_log`.
public enum BuildLogCap {
    public static let maxBytes = 4 * 1024 * 1024
    public static let mark = "\n[build log truncated]\n"

    /// Whether `log` ends with the mark. Compared as bytes: after a "\r" the
    /// mark's "\n" is half of one Character, which `hasSuffix` does not match.
    public static func isTruncated(_ log: String) -> Bool {
        log.utf8.suffix(mark.utf8.count).elementsEqual(mark.utf8)
    }

    /// The chunk `log` adds after `shown`, or nil when `log` is another log
    /// (a new build, a filter) and must replace what a view shows.
    public static func appended(to shown: String, in log: String) -> String? {
        // memcmp: the generic prefix scan costs milliseconds on a 4 MiB log.
        let grown = log.utf8.withContiguousStorageIfAvailable { new in
            shown.utf8.withContiguousStorageIfAvailable { old in
                new.count >= old.count && (old.isEmpty || memcmp(new.baseAddress!, old.baseAddress!, old.count) == 0)
            }
        } ?? nil
        guard grown ?? (log.utf8.count >= shown.utf8.count && log.utf8.starts(with: shown.utf8)) else { return nil }
        return String(decoding: log.utf8.dropFirst(shown.utf8.count), as: UTF8.self)
    }

    /// Appends `text` to `log` until `log` holds `limit` UTF-8 bytes, then
    /// ends it with a truncation line and drops everything after.
    public static func append(_ text: String, to log: inout String, limit: Int = maxBytes) {
        // A scalar cut can stop a few bytes short of the cap: the mark ends it.
        guard log.utf8.count < limit, !isTruncated(log) else { return }
        let room = limit - log.utf8.count
        guard text.utf8.count > room else {
            log += text
            return
        }
        var kept = text.utf8.prefix(max(0, room - mark.utf8.count))
        // Never split a scalar.
        while String(kept) == nil { kept = kept.dropLast() }
        log += String(kept)! + mark
    }
}
