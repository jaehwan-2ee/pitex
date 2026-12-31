import Foundation

/// The reference edits planned for `moves`, kept with the texts and the file
/// list they were planned on. When only some of the moves happen (a step
/// conflicts or fails), `restricted(to:)` plans those again from the same
/// baselines, so a skipped move never rewrites a reference.
public struct TeXReferencePlan: Sendable {
    public typealias Move = (oldPath: String, newPath: String, isDirectory: Bool)

    public let moves: [Move]
    public let updates: [TeXReferenceFileUpdate]
    /// The files, by their paths after the moves, with a reference that keeps
    /// the old name because TeX cannot read the new one there.
    public let unwritable: [String]
    private let ambiguous: [String]
    private let unresolved: [String]
    /// Files whose rewritten `\include` starts with `../`, which TeX refuses.
    public let outsideIncludes: [String]
    /// The lines, by the file's path after the moves, that still hold an old name.
    public let stillNaming: [(file: String, lines: [Int])]
    /// Source files that could not be read as UTF-8 and were left untouched.
    public let unreadable: [String]
    /// Path before the moves → the text each update was planned on.
    public let originals: [String: String]
    private let otherTexts: [String: String]
    private let existingPaths: Set<String>
    private let buildRootDirectory: String
    private let buildSourcePath: String?
    private let caseInsensitive: Bool

    /// Files that TeX reads and that may name others, but that no update edits.
    public static let listedExtensions: Set<String> = [
        "pdf_tex", "pdf_t", "eps_tex", "ps_tex", "pstex_t", "pgf", "clo", "ldf", "def", "cfg", "ltx", "inc", "tikzstyles",
    ]

    public static let empty = TeXReferencePlan(files: [:], moves: [], existingPaths: [], buildRootDirectory: "")

    public init(
        files: [String: String],
        moves: [Move],
        existingPaths: Set<String>,
        buildRootDirectory: String,
        buildSourcePath: String? = nil,
        caseInsensitive: Bool = false,
        unreadable: [String] = [],
        otherTexts: [String: String] = [:]
    ) {
        self.moves = moves
        self.originals = files
        self.existingPaths = existingPaths
        self.buildRootDirectory = buildRootDirectory
        self.buildSourcePath = buildSourcePath
        self.caseInsensitive = caseInsensitive
        self.unreadable = unreadable
        self.otherTexts = otherTexts
        (updates, unwritable, ambiguous, unresolved, outsideIncludes, stillNaming) = TeXReferenceUpdater.planUpdates(
            files: files,
            moves: moves,
            existingPaths: existingPaths,
            buildRootDirectory: buildRootDirectory,
            buildSourcePath: buildSourcePath,
            caseInsensitive: caseInsensitive,
            otherTexts: otherTexts
        )
    }

    /// What to tell the user about the references left unchanged.
    public var unwritableNotice: String? {
        var notices: [String] = []
        if !unwritable.isEmpty {
            notices.append("References in \(unwritable.joined(separator: ", ")) keep the old name: TeX cannot read the new one, which has %, #, a brace or a backslash, or a comma, a space or an = this command does not take.")
        }
        if !outsideIncludes.isEmpty {
            notices.append("Check \\include in \(outsideIncludes.joined(separator: ", ")): TeX refuses to write .aux files above the main document's folder, so \\include with ../ may fail to compile.")
        }
        if !ambiguous.isEmpty {
            notices.append("Check the references in \(ambiguous.joined(separator: ", ")). The papers that include them need different paths, so those references were left unchanged.")
        }
        if !unresolved.isEmpty {
            notices.append("Check the references in \(unresolved.joined(separator: ", ")). An \\import or \\subfile with a macro or a parameter in its path, or an \\input@path include, may read these files from another folder, where those references may not lead to the moved files.")
        }
        if !stillNaming.isEmpty {
            func list(_ items: [String], limit: Int) -> String {
                items.prefix(limit).joined(separator: ", ") + (items.count > limit ? " and \(items.count - limit) more" : "")
            }
            let places = stillNaming.map { place in
                "\(place.file) (\(place.lines.count == 1 ? "line" : "lines") \(list(place.lines.map(String.init), limit: 5)))"
            }
            notices.append("Check these places, which may still use the old name or path and were not changed: \(list(places, limit: 5)).")
        }
        if !unreadable.isEmpty {
            notices.append("Could not read non-UTF-8 files to update references: \(unreadable.joined(separator: ", ")).")
        }
        return notices.isEmpty ? nil : notices.joined(separator: " ")
    }

    /// The plan for `done`, the moves that actually happened, in order.
    public func restricted(to done: [Move]) -> TeXReferencePlan {
        let same = done.count == moves.count && zip(done, moves).allSatisfy {
            $0.oldPath == $1.oldPath && $0.newPath == $1.newPath && $0.isDirectory == $1.isDirectory
        }
        if same { return self }
        return TeXReferencePlan(
            files: originals,
            moves: done,
            existingPaths: existingPaths,
            buildRootDirectory: buildRootDirectory,
            buildSourcePath: buildSourcePath,
            caseInsensitive: caseInsensitive,
            unreadable: unreadable,
            otherTexts: otherTexts
        )
    }
}
