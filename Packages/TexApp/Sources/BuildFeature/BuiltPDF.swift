import DocumentSessionCore
import Foundation

/// A PDF a build wrote, with the main source that produced it. A PDF is
/// shown, named or bound to SyncTeX only for that main: two independent
/// mains in one project never stand in for each other.
public struct BuiltPDF: Equatable, Sendable {
    /// Project-relative artifact path (it may hide under `.pitex-live`).
    public let path: String
    /// Project-relative main source the build ran on.
    public let source: String

    public init(path: String, source: String) {
        self.path = path
        self.source = source
    }

    /// This PDF's path when it was built from `source`, else nil. Paths
    /// compare by their bytes: two names that differ only in Unicode
    /// normalization are two files on a byte-preserving file system.
    public func path(for source: String?) -> String? {
        guard let source, self.source.sameUTF8(source) else { return nil }
        return path
    }

    /// Paths that may hold `source`'s PDF, most likely first: its own
    /// latest build, then its live output, then the PDF beside it.
    /// Another main's latest build is never one of them.
    public static func previewCandidates(for source: String, latest: BuiltPDF?, livePath: String) -> [String] {
        var candidates: [String] = []
        for path in [latest?.path(for: source), livePath, (source as NSString).deletingPathExtension + ".pdf"] {
            if let path, !candidates.contains(where: { $0.sameUTF8(path) }) { candidates.append(path) }
        }
        return candidates
    }
}
