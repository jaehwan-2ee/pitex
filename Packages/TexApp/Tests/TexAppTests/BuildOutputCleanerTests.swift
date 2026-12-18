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
    /// reaches alone, files and minted folders alike, and still removes the
    /// .aux of a chapter in a real folder.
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
        try fm.createDirectory(at: root.appendingPathComponent("real/deep"), withIntermediateDirectories: true)
        try Data("x".utf8).write(to: root.appendingPathComponent("real/deep/ch2.tex"))
        try Data("x".utf8).write(to: root.appendingPathComponent("real/deep/ch2.aux"))
        let chapterTargets = BuildOutputCleaner.targets(
            stem: "main", extensions: ["pdf"], sources: ["part/ch.tex", "real/deep/ch2.tex"]
        )
        let paperTargets = BuildOutputCleaner.targets(stem: "paper/main", extensions: ["pdf", "aux"], sources: ["paper/main.tex"])

        try fm.removeItem(at: root.appendingPathComponent("part"))
        try fm.createSymbolicLink(at: root.appendingPathComponent("part"), withDestinationURL: outside)
        try fm.createSymbolicLink(at: root.appendingPathComponent("paper"), withDestinationURL: outside)
        XCTAssertEqual(BuildOutputCleaner.clean(chapterTargets + paperTargets + ["../outside/ch.aux"], in: root), [])

        for path in outsideFiles {
            XCTAssertEqual(try String(contentsOf: outside.appendingPathComponent(path), encoding: .utf8), "outside", path)
        }
        XCTAssertFalse(fm.fileExists(atPath: root.appendingPathComponent("real/deep/ch2.aux").path))
        XCTAssertTrue(fm.fileExists(atPath: root.appendingPathComponent("real/deep/ch2.tex").path))
    }

    /// MAC-07: an output Clean cannot even look at, in a folder it may list
    /// but not search or in a project root it cannot open, is reported too.
    /// A project root that no longer exists has nothing left to clean.
    func testCleanReportsOutputsItCannotReach() throws {
        try XCTSkipIf(getuid() == 0, "root searches any folder")
        let fm = FileManager.default
        let root = fm.temporaryDirectory.appendingPathComponent("clean-\(UUID().uuidString)")
        let hidden = root.appendingPathComponent("hidden")
        try fm.createDirectory(at: hidden, withIntermediateDirectories: true)
        defer {
            try? fm.setAttributes([.posixPermissions: 0o755], ofItemAtPath: root.path)
            try? fm.setAttributes([.posixPermissions: 0o755], ofItemAtPath: hidden.path)
            try? fm.removeItem(at: root)
        }
        try Data("x".utf8).write(to: hidden.appendingPathComponent("main.pdf"))
        try Data("x".utf8).write(to: root.appendingPathComponent("main.aux"))

        try fm.setAttributes([.posixPermissions: 0o444], ofItemAtPath: hidden.path)
        XCTAssertEqual(BuildOutputCleaner.clean(["hidden/main.pdf", "main.aux"], in: root), ["hidden/main.pdf"])
        try fm.setAttributes([.posixPermissions: 0o755], ofItemAtPath: hidden.path)
        XCTAssertTrue(fm.fileExists(atPath: hidden.appendingPathComponent("main.pdf").path))

        try fm.setAttributes([.posixPermissions: 0o311], ofItemAtPath: root.path)
        XCTAssertEqual(BuildOutputCleaner.clean(["hidden/main.pdf", "main.log"], in: root), ["hidden/main.pdf", "main.log"])
        try fm.setAttributes([.posixPermissions: 0o755], ofItemAtPath: root.path)
        XCTAssertTrue(fm.fileExists(atPath: hidden.appendingPathComponent("main.pdf").path))

        XCTAssertEqual(BuildOutputCleaner.clean(["main.pdf"], in: root.appendingPathComponent("gone")), [])
    }

    /// MAC-07: a folder on the way that Clean cannot open (no read
    /// permission, one or two levels down) is reported for every target under
    /// it; a missing folder, a linked folder or a file where a folder would be
    /// holds no output of this project and is not reported.
    func testCleanReportsTargetsUnderAFolderItCannotOpen() throws {
        try XCTSkipIf(getuid() == 0, "root opens any folder")
        let fm = FileManager.default
        let root = fm.temporaryDirectory.appendingPathComponent("clean-\(UUID().uuidString)")
        let closed = root.appendingPathComponent("closed")
        let outside = fm.temporaryDirectory.appendingPathComponent("clean-outside-\(UUID().uuidString)")
        try fm.createDirectory(at: closed.appendingPathComponent("chapters"), withIntermediateDirectories: true)
        try fm.createDirectory(at: outside, withIntermediateDirectories: true)
        defer {
            try? fm.setAttributes([.posixPermissions: 0o755], ofItemAtPath: closed.path)
            try? fm.removeItem(at: root)
            try? fm.removeItem(at: outside)
        }
        for path in ["closed/main.pdf", "closed/chapters/ch1.aux", "main.aux"] {
            try Data("x".utf8).write(to: root.appendingPathComponent(path))
        }
        try Data("theirs".utf8).write(to: outside.appendingPathComponent("main.pdf"))
        try fm.createSymbolicLink(at: root.appendingPathComponent("linked"), withDestinationURL: outside)
        try Data("plain".utf8).write(to: root.appendingPathComponent("plain"))
        try fm.setAttributes([.posixPermissions: 0o311], ofItemAtPath: closed.path)

        let targets = ["closed/main.pdf", "closed/chapters/ch1.aux", "main.aux", "gone/main.pdf", "linked/main.pdf", "plain/main.pdf"]
        XCTAssertEqual(BuildOutputCleaner.clean(targets, in: root), ["closed/main.pdf", "closed/chapters/ch1.aux"])
        XCTAssertFalse(fm.fileExists(atPath: root.appendingPathComponent("main.aux").path))
        XCTAssertEqual(try String(contentsOf: outside.appendingPathComponent("main.pdf"), encoding: .utf8), "theirs")

        try fm.setAttributes([.posixPermissions: 0o755], ofItemAtPath: closed.path)
        XCTAssertEqual(BuildOutputCleaner.clean(targets, in: root), [])
        XCTAssertFalse(fm.fileExists(atPath: closed.appendingPathComponent("chapters/ch1.aux").path))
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

    /// R6M-18: Clean preserves main.bbl when no .bib source exists to rebuild
    /// it, and preserves main.ind when no .idx/.ilg exists, while removing
    /// both when their sources are present.
    func testCleanPreservesNonRegenerableBblAndInd() throws {
        let fm = FileManager.default
        let root = fm.temporaryDirectory.appendingPathComponent("clean-bbl-\(UUID().uuidString)")
        try fm.createDirectory(at: root, withIntermediateDirectories: true)
        defer { try? fm.removeItem(at: root) }

        for name in ["main.tex", "main.aux", "main.bbl", "main.ind"] {
            try Data("x".utf8).write(to: root.appendingPathComponent(name))
        }
        let withoutBib = BuildOutputCleaner.targets(
            stem: "main", extensions: ["aux", "bbl", "idx", "ind", "ilg"],
            sources: ["main.tex"]
        )
        XCTAssertFalse(withoutBib.contains("main.bbl"))
        XCTAssertEqual(BuildOutputCleaner.clean(withoutBib, in: root), [])
        XCTAssertFalse(fm.fileExists(atPath: root.appendingPathComponent("main.aux").path))
        XCTAssertTrue(fm.fileExists(atPath: root.appendingPathComponent("main.bbl").path))
        XCTAssertTrue(fm.fileExists(atPath: root.appendingPathComponent("main.ind").path))

        // With refs.bib and main.idx present, both main.bbl and main.ind are cleaned.
        try Data("x".utf8).write(to: root.appendingPathComponent("refs.bib"))
        try Data("x".utf8).write(to: root.appendingPathComponent("main.idx"))
        let withSources = BuildOutputCleaner.targets(
            stem: "main", extensions: ["aux", "bbl", "idx", "ind", "ilg"],
            sources: ["main.tex", "refs.bib"]
        )
        XCTAssertTrue(withSources.contains("main.bbl"))
        XCTAssertEqual(BuildOutputCleaner.clean(withSources, in: root), [])
        XCTAssertFalse(fm.fileExists(atPath: root.appendingPathComponent("main.bbl").path))
        XCTAssertFalse(fm.fileExists(atPath: root.appendingPathComponent("main.idx").path))
        XCTAssertFalse(fm.fileExists(atPath: root.appendingPathComponent("main.ind").path))
    }
}
