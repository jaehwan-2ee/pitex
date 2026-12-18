import Foundation

/// The reference edits planned for `moves`, kept with the texts and the file
/// list they were planned on. When only some of the moves happen (a step
/// conflicts or fails), `restricted(to:)` plans those again from the same
/// baselines, so a skipped move never rewrites a reference.
public struct TeXReferencePlan: Sendable {
    public typealias Move = (oldPath: String, newPath: String, isDirectory: Bool)

    public let moves: [Move]
    public let updates: [TeXReferenceFileUpdate]
    /// Path before the moves → the text each update was planned on.
    public let originals: [String: String]
    private let existingPaths: Set<String>
    private let buildRootDirectory: String
    private let buildSourcePath: String?

    public static let empty = TeXReferencePlan(files: [:], moves: [], existingPaths: [], buildRootDirectory: "")

    public init(
        files: [String: String],
        moves: [Move],
        existingPaths: Set<String>,
        buildRootDirectory: String,
        buildSourcePath: String? = nil
    ) {
        self.moves = moves
        self.originals = files
        self.existingPaths = existingPaths
        self.buildRootDirectory = buildRootDirectory
        self.buildSourcePath = buildSourcePath
        updates = moves.isEmpty ? [] : TeXReferenceUpdater.planUpdates(
            files: files,
            moves: moves,
            existingPaths: existingPaths,
            buildRootDirectory: buildRootDirectory,
            buildSourcePath: buildSourcePath
        )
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
            buildSourcePath: buildSourcePath
        )
    }
}
