import Foundation

/// The line region where a document changed since the agent session was last given it,
/// so a follow-up prompt carries only that region.
public enum AgentContextDelta {
    /// The one region where `new` differs from `old`: its first line (1-based), how many old
    /// lines it replaces, and its new text. Nil when that region is over half of `new`.
    public static func changedLines(old: String, new: String) -> (first: Int, removed: Int, text: String)? {
        // Scalars, not Characters: "\r\n" is one Character and would never split.
        let oldLines = old.unicodeScalars.split(separator: "\n", omittingEmptySubsequences: false)
        let lines = new.unicodeScalars.split(separator: "\n", omittingEmptySubsequences: false)
        let shorter = min(oldLines.count, lines.count)
        var prefix = 0
        while prefix < shorter, oldLines[prefix].elementsEqual(lines[prefix]) { prefix += 1 }
        var suffix = 0
        while suffix < shorter - prefix,
              oldLines[oldLines.count - 1 - suffix].elementsEqual(lines[lines.count - 1 - suffix]) {
            suffix += 1
        }
        let text = lines[prefix..<(lines.count - suffix)].map { String($0) }.joined(separator: "\n")
        guard text.utf8.count * 2 <= new.utf8.count else { return nil }
        return (prefix + 1, oldLines.count - prefix - suffix, text)
    }
}
