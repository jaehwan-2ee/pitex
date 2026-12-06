/// The build log shown in the console keeps its first 4 MiB; a runaway
/// `\message` loop must not grow one string (and its layout) without bound.
/// Same rule as the Rust `append_build_log`.
public enum BuildLogCap {
    public static let maxBytes = 4 * 1024 * 1024
    public static let mark = "\n[build log truncated]\n"

    /// Appends `text` to `log` until `log` holds `limit` UTF-8 bytes, then
    /// ends it with a truncation line and drops everything after.
    public static func append(_ text: String, to log: inout String, limit: Int = maxBytes) {
        // A scalar cut can stop a few bytes short of the cap: the mark ends it.
        guard log.utf8.count < limit, !log.hasSuffix(mark) else { return }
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
