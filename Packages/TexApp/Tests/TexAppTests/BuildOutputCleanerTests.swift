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

    /// R6M-18 & R14M-17: Clean preserves main.bbl unless `main.fdb_latexmk`
    /// proves a `bibtex`/`biber` rule produced its exact bytes, `main.blg` is
    /// at least as recent, and every recorded `.bib` exists inside `root`;
    /// preserves main.ind when no `.idx`/`.ilg` exists.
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

        // An unrelated .bib or .blg alone never removes a hand-edited main.bbl,
        // while main.idx allows main.ind to be cleaned.
        try Data("@book{unrelated,title={T}}\n".utf8).write(to: root.appendingPathComponent("unrelated.bib"))
        try Data("log\n".utf8).write(to: root.appendingPathComponent("main.blg"))
        try Data("x".utf8).write(to: root.appendingPathComponent("main.idx"))
        let withUnrelated = BuildOutputCleaner.targets(
            stem: "main", extensions: ["aux", "bbl", "blg", "fdb_latexmk", "idx", "ind", "ilg"],
            sources: ["main.tex", "unrelated.bib"]
        )
        XCTAssertFalse(
            BuildOutputCleaner.targets(
                stem: "main", extensions: ["aux", "bbl"], sources: ["main.tex", "unrelated.bib"], in: root
            ).contains("main.bbl")
        )
        XCTAssertEqual(BuildOutputCleaner.clean(withUnrelated, in: root), [])
        XCTAssertTrue(fm.fileExists(atPath: root.appendingPathComponent("main.bbl").path))
        XCTAssertFalse(fm.fileExists(atPath: root.appendingPathComponent("main.idx").path))
        XCTAssertFalse(fm.fileExists(atPath: root.appendingPathComponent("main.ind").path))
    }

    /// R14M-17 & R14L-09: verifies bibtex/biber provenance in `.fdb_latexmk`,
    /// pure-Swift MD5 (including RFC 1321 vectors and block boundaries), `.blg`
    /// freshness, sibling `../` `.bib` inside `root` vs escaping `../`, edited
    /// `.bib` files, and `remote: true` exclusion for SSH projects.
    func testCleanBibliographyProvenanceAndRemoteExclusion() throws {
        let fm = FileManager.default
        let base = fm.temporaryDirectory.appendingPathComponent("clean-prov-\(UUID().uuidString)")
        let root = base.appendingPathComponent("proj", isDirectory: true)
        let paper = root.appendingPathComponent("paper", isDirectory: true)
        let shared = root.appendingPathComponent("shared", isDirectory: true)
        try fm.createDirectory(at: paper, withIntermediateDirectories: true)
        try fm.createDirectory(at: shared, withIntermediateDirectories: true)
        defer { try? fm.removeItem(at: base) }

        let refsBib = shared.appendingPathComponent("refs.BIB")
        try Data("@article{k,title={T}}\n".utf8).write(to: refsBib)
        try Data("@article{out,title={O}}\n".utf8).write(to: base.appendingPathComponent("outside.bib"))

        // RFC 1321 MD5 test vectors (including 56/64/80-byte multi-block inputs).
        let rfcVectors: [(String, String)] = [
            ("", "d41d8cd98f00b204e9800998ecf8427e"),
            ("a", "0cc175b9c0f1b6a831c399e269772661"),
            ("abc", "900150983cd24fb0d6963f7d28e17f72"),
            ("message digest", "f96b697d7cb7938d525a2f31aaf161d0"),
            ("abcdefghijklmnopqrstuvwxyz", "c3fcd3d76192e4007dfb496cca67e13b"),
            ("ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789", "d174ab98d277d9f5a5611c2c9f419d9f"),
            (String(repeating: "1234567890", count: 8), "57edf4a22be3c955ac49da2e2107b67a"),
        ]

        func writeFdb(tool: String, bibPath: String, bblDigest: String, bblText: String, blgOffset: TimeInterval = 0) throws {
            let bbl = paper.appendingPathComponent("main.bbl")
            let blg = paper.appendingPathComponent("main.blg")
            let fdb = paper.appendingPathComponent("main.fdb_latexmk")
            try Data(bblText.utf8).write(to: bbl)
            try Data("log\n".utf8).write(to: blg)
            let now = Date()
            try fm.setAttributes([.modificationDate: now], ofItemAtPath: bbl.path)
            try fm.setAttributes([.modificationDate: now.addingTimeInterval(blgOffset)], ofItemAtPath: blg.path)
            let db = """
            # Fdb version 4
            ["\(tool) main"] 100 "main.aux" "main.bbl" "main" 100 0
              "\(bibPath)" 100 22 00000000000000000000000000000000 ""
              (generated)
              "main.bbl"
              "main.blg"
            ["pdflatex"] 100 "main.tex" "main.pdf" "main" 100 0
              "main.bbl" 100 \(bblText.utf8.count) \(bblDigest) "\(tool) main"
            """
            try Data(db.utf8).write(to: fdb)
        }

        // 1. Both bibtex and biber clean sibling `../shared/refs.BIB` when MD5 matches
        //    (even after refs.BIB is edited, per R14L-09), and preserve hand-edited `.bbl`.
        for tool in ["bibtex", "biber"] {
            for (text, md5) in rfcVectors {
                try writeFdb(tool: tool, bibPath: "../shared/refs.BIB", bblDigest: md5, bblText: text)
                // Edit refs.BIB after build: MD5 differs from .fdb_latexmk, file still exists.
                try Data("@article{k,title={Edited \(tool) \(text.count)}}\n".utf8).write(to: refsBib)
                XCTAssertTrue(BuildOutputCleaner.isGeneratedBibliography("paper/main.bbl", in: root), "\(tool) len=\(text.count)")
                let localTargets = BuildOutputCleaner.targets(
                    stem: "paper/main",
                    extensions: ["fdb_latexmk", "bbl", "blg", "aux"],
                    sources: ["paper/main.tex", "shared/refs.BIB"],
                    in: root,
                    remote: false
                )
                XCTAssertTrue(localTargets.contains("paper/main.bbl"), tool)
                let remoteTargets = BuildOutputCleaner.targets(
                    stem: "paper/main",
                    extensions: ["fdb_latexmk", "bbl", "blg", "aux"],
                    sources: ["paper/main.tex", "shared/refs.BIB"],
                    in: root,
                    remote: true
                )
                XCTAssertFalse(remoteTargets.contains("paper/main.bbl"), "SSH clean must never target .bbl")
                XCTAssertEqual(BuildOutputCleaner.clean(localTargets, in: root), [])
                XCTAssertFalse(fm.fileExists(atPath: paper.appendingPathComponent("main.bbl").path), "\(tool) len=\(text.count)")
            }

            // Hand-edited .bbl (mismatched MD5) must be preserved.
            try writeFdb(tool: tool, bibPath: "../shared/refs.BIB", bblDigest: "900150983cd24fb0d6963f7d28e17f72", bblText: "hand-edited")
            let targets = BuildOutputCleaner.targets(
                stem: "paper/main", extensions: ["fdb_latexmk", "bbl", "blg"], sources: ["paper/main.tex", "shared/refs.BIB"]
            )
            XCTAssertEqual(BuildOutputCleaner.clean(targets, in: root), [])
            XCTAssertTrue(fm.fileExists(atPath: paper.appendingPathComponent("main.bbl").path), "\(tool) hand-edited")

            // Older .blg than .bbl (even with matching MD5) must be preserved.
            try writeFdb(tool: tool, bibPath: "../shared/refs.BIB", bblDigest: "900150983cd24fb0d6963f7d28e17f72", bblText: "abc", blgOffset: -10)
            XCTAssertFalse(BuildOutputCleaner.isGeneratedBibliography("paper/main.bbl", in: root))
            XCTAssertEqual(BuildOutputCleaner.clean(targets, in: root), [])
            XCTAssertTrue(fm.fileExists(atPath: paper.appendingPathComponent("main.bbl").path), "\(tool) stale blg")
        }

        // 2. Escaping `../../outside.bib` outside `root` must be rejected.
        try writeFdb(tool: "bibtex", bibPath: "../../outside.bib", bblDigest: "900150983cd24fb0d6963f7d28e17f72", bblText: "abc")
        XCTAssertFalse(BuildOutputCleaner.isGeneratedBibliography("paper/main.bbl", in: root))

        // 3. Missing recorded `.bib` must be rejected.
        try writeFdb(tool: "bibtex", bibPath: "../shared/missing.bib", bblDigest: "900150983cd24fb0d6963f7d28e17f72", bblText: "abc")
        XCTAssertFalse(BuildOutputCleaner.isGeneratedBibliography("paper/main.bbl", in: root))
    }

    /// R15M-17: SSH Clean (`remote: true`) must exclude `.ind` alongside `.bbl`
    /// so hand-authored `stem.ind` is never deleted remotely, while local
    /// `targets(remote: false)` stays unchanged.
    func testRemoteCleanExcludesIndexFiles() {
        let localTargets = BuildOutputCleaner.targets(
            stem: "main",
            extensions: ["aux", "bbl", "ind", "idx", "ilg"],
            sources: ["main.tex"],
            remote: false
        )
        XCTAssertTrue(localTargets.contains("main.ind"))

        let remoteTargets = BuildOutputCleaner.targets(
            stem: "main",
            extensions: ["aux", "bbl", "ind", "idx", "ilg"],
            sources: ["main.tex"],
            remote: true
        )
        XCTAssertFalse(remoteTargets.contains("main.ind"))
        XCTAssertFalse(remoteTargets.contains("main.bbl"))
        XCTAssertTrue(remoteTargets.contains("main.aux"))
    }
}
