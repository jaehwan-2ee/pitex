import BuildFeature
import Foundation
import XCTest

final class BuildOutputCleanerTests: XCTestCase {
    /// R04: a directory or link that merely carries an output name is the
    /// user's. Clean removes only regular output files.
    func testCleanRemovesOutputFilesButNeverADirectoryOrLink() throws {
        let fm = FileManager.default
        let root = fm.temporaryDirectory.appendingPathComponent("clean-\(UUID().uuidString)")
        try fm.createDirectory(at: root.appendingPathComponent("paper.out"), withIntermediateDirectories: true)
        defer { try? fm.removeItem(at: root) }
        let notes = root.appendingPathComponent("paper.out/notes.txt")
        try Data("hand-written".utf8).write(to: notes)
        try Data("aux".utf8).write(to: root.appendingPathComponent("paper.aux"))
        let figure = root.appendingPathComponent("figure.pdf")
        try Data("figure".utf8).write(to: figure)
        try fm.createSymbolicLink(at: root.appendingPathComponent("paper.pdf"), withDestinationURL: figure)

        BuildOutputCleaner.clean(["paper.aux", "paper.out", "paper.pdf", "paper.log"], in: root)

        XCTAssertFalse(fm.fileExists(atPath: root.appendingPathComponent("paper.aux").path))
        XCTAssertEqual(try String(contentsOf: notes, encoding: .utf8), "hand-written")
        XCTAssertNotNil(try? fm.destinationOfSymbolicLink(atPath: root.appendingPathComponent("paper.pdf").path))
        XCTAssertEqual(try String(contentsOf: figure, encoding: .utf8), "figure")
    }

    /// GAP-12: Clean also removes the .aux of included chapters, glossary
    /// files and minted's cache, and nothing a user wrote.
    func testCleanRemovesIncludedAuxGlossariesAndMintedButKeepsSources() throws {
        let fm = FileManager.default
        let root = fm.temporaryDirectory.appendingPathComponent("clean-\(UUID().uuidString)")
        defer { try? fm.removeItem(at: root) }
        let generated = ["thesis/main.pdf", "thesis/main.aux", "thesis/main.gls", "thesis/main.acn", "thesis/main.nlo",
                         "thesis/chapters/ch1.aux", "thesis/_minted-main/x.pygtex", "thesis/_minted/y.pygtex"]
        let kept = ["thesis/main.tex", "thesis/chapters/ch1.tex", "thesis/figures/plot.pdf", "thesis/notes.aux.txt",
                    "thesis/other.aux", "thesis/main.ist", "thesis/메모.md"]
        for path in generated + kept {
            let url = root.appendingPathComponent(path)
            try fm.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
            try Data("x".utf8).write(to: url)
        }
        let targets = BuildOutputCleaner.targets(
            stem: "thesis/main", extensions: ["pdf", "aux", "log"],
            sources: ["thesis/main.tex", "thesis/chapters/ch1.tex", "thesis/refs.bib", "thesis/메모.md", "thesis/.tex"]
        )
        XCTAssertTrue(targets.contains("thesis/_minted-main/"))
        XCTAssertEqual(targets.filter { $0 == "thesis/main.aux" }.count, 1)
        XCTAssertFalse(targets.contains("thesis/.aux"))

        BuildOutputCleaner.clean(targets, in: root)

        for path in generated {
            XCTAssertFalse(fm.fileExists(atPath: root.appendingPathComponent(path).path), path)
        }
        XCTAssertFalse(fm.fileExists(atPath: root.appendingPathComponent("thesis/_minted-main").path))
        for path in kept {
            XCTAssertTrue(fm.fileExists(atPath: root.appendingPathComponent(path).path), path)
        }
    }
}
