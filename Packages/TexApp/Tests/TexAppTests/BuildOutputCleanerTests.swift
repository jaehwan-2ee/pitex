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

    /// MAC-05: a folder on the way to a target that became a link after the
    /// project was scanned leads outside the project. Clean leaves what it
    /// reaches alone, files and minted folders alike.
    func testCleanNeverReachesThroughALinkedFolder() throws {
        let fm = FileManager.default
        let base = fm.temporaryDirectory.appendingPathComponent("clean-\(UUID().uuidString)")
        defer { try? fm.removeItem(at: base) }
        let root = base.appendingPathComponent("project")
        let outside = base.appendingPathComponent("outside")
        try fm.createDirectory(at: root.appendingPathComponent("part"), withIntermediateDirectories: true)
        try fm.createDirectory(at: outside.appendingPathComponent("_minted-main"), withIntermediateDirectories: true)
        let outsideFiles = ["ch.aux", "main.aux", "main.pdf", "_minted-main/x.pygtex"]
        for path in outsideFiles { try Data("outside".utf8).write(to: outside.appendingPathComponent(path)) }
        try Data("x".utf8).write(to: root.appendingPathComponent("part/ch.tex"))
        try Data("x".utf8).write(to: root.appendingPathComponent("part/ch.aux"))
        let chapterTargets = BuildOutputCleaner.targets(stem: "main", extensions: ["pdf"], sources: ["part/ch.tex"])
        let paperTargets = BuildOutputCleaner.targets(stem: "paper/main", extensions: ["pdf", "aux"], sources: ["paper/main.tex"])

        try fm.removeItem(at: root.appendingPathComponent("part"))
        try fm.createSymbolicLink(at: root.appendingPathComponent("part"), withDestinationURL: outside)
        try fm.createSymbolicLink(at: root.appendingPathComponent("paper"), withDestinationURL: outside)
        XCTAssertEqual(BuildOutputCleaner.clean(chapterTargets + paperTargets + ["../outside/ch.aux"], in: root), [])

        for path in outsideFiles {
            XCTAssertEqual(try String(contentsOf: outside.appendingPathComponent(path), encoding: .utf8), "outside", path)
        }
    }

    /// MAC-07: an output that cannot be removed is reported, not counted as
    /// cleaned; once its folder is writable again Clean removes it.
    func testCleanReportsTheOutputsItCouldNotRemove() throws {
        try XCTSkipIf(getuid() == 0, "root removes files from a read-only folder")
        let fm = FileManager.default
        let root = fm.temporaryDirectory.appendingPathComponent("clean-\(UUID().uuidString)")
        let locked = root.appendingPathComponent("locked")
        try fm.createDirectory(at: locked.appendingPathComponent("_minted-main"), withIntermediateDirectories: true)
        defer {
            try? fm.setAttributes([.posixPermissions: 0o755], ofItemAtPath: locked.path)
            try? fm.removeItem(at: root)
        }
        for path in ["locked/main.pdf", "locked/_minted-main/x.pygtex", "main.aux"] {
            try Data("x".utf8).write(to: root.appendingPathComponent(path))
        }
        let targets = ["locked/main.pdf", "locked/_minted-main/", "main.aux", "locked/main.log"]
        try fm.setAttributes([.posixPermissions: 0o555], ofItemAtPath: locked.path)

        XCTAssertEqual(BuildOutputCleaner.clean(targets, in: root), ["locked/main.pdf", "locked/_minted-main/"])
        XCTAssertTrue(fm.fileExists(atPath: locked.appendingPathComponent("main.pdf").path))
        XCTAssertFalse(fm.fileExists(atPath: root.appendingPathComponent("main.aux").path))

        try fm.setAttributes([.posixPermissions: 0o755], ofItemAtPath: locked.path)
        XCTAssertEqual(BuildOutputCleaner.clean(targets, in: root), [])
        XCTAssertFalse(fm.fileExists(atPath: locked.appendingPathComponent("main.pdf").path))
        XCTAssertFalse(fm.fileExists(atPath: locked.appendingPathComponent("_minted-main").path))
    }
}
