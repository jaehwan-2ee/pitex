import Foundation

/// Quick Open's file filter — ported to
/// `Linux/crates/project-core/src/quick_open.rs`.
public enum QuickOpen {
    /// `candidates` (relative `/` paths) holding the query, spaces removed,
    /// as a case-insensitive subsequence: basename substring matches
    /// first, then path substring matches, then the rest; shorter paths
    /// first within a tier. An empty query lists every candidate sorted.
    /// Composed and decomposed names compare equal; results keep their own spelling.
    public static func filter(query: String, candidates: [String]) -> [String] {
        let needle = query.precomposedStringWithCanonicalMapping.lowercased().filter { $0 != " " }
        guard !needle.isEmpty else { return candidates.sorted() }
        let scalars = Array(needle.unicodeScalars)
        return candidates.compactMap { path -> (tier: Int, path: String)? in
            let lower = path.precomposedStringWithCanonicalMapping.lowercased()
            let base = lower.lastIndex(of: "/").map { lower[lower.index(after: $0)...] } ?? lower[...]
            if base.contains(needle) { return (0, path) }
            if lower.contains(needle) { return (1, path) }
            var matched = 0
            for scalar in lower.unicodeScalars where matched < scalars.count && scalar == scalars[matched] { matched += 1 }
            return matched == scalars.count ? (2, path) : nil
        }
        .sorted { ($0.tier, $0.path.unicodeScalars.count, $0.path) < ($1.tier, $1.path.unicodeScalars.count, $1.path) }
        .map(\.path)
    }
}
