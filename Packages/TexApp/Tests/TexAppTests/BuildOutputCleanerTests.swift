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
        let generated = ["thesis/main.pdf", "thesis/main.aux", "thesis/main.acn", "thesis/main.nlo",
                         "thesis/chapters/ch1.aux", "thesis/_minted-main/x.pygtex", "thesis/_minted/y.pygtex"]
        let kept = ["thesis/main.tex", "thesis/chapters/ch1.tex", "thesis/figures/plot.pdf", "thesis/notes.aux.txt",
                    "thesis/other.aux", "thesis/main.ist", "thesis/main.gls", "thesis/메모.md"]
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
    /// preserves main.ind without makeindex's log, `.idx` or not (R18M-01).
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
        // nor main.idx a hand-edited main.ind.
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
        XCTAssertTrue(fm.fileExists(atPath: root.appendingPathComponent("main.ind").path))
    }

    /// makeindex's log of a run that wrote `lines` lines.
    private func makeindexLog(_ output: String, _ log: String, lines: Int = 2) -> String {
        """
        This is makeindex, version 2.17 [TeX Live 2023] (kpathsea + Thai support).
        Scanning input file main.idx....done (2 entries accepted, 0 rejected).
        Sorting entries....done (2 comparisons).
        Generating output file \(output)....done (\(lines) lines written, 0 warnings).
        Output written in \(output).
        Transcript written in \(log).

        """
    }

    private func mendexLog(_ output: String, _ log: String) -> String {
        """
        This is upmendex version 1.07 [ICU 74.2] (TeX Live 2023).
        Scanning input file main.idx....done (2 entries accepted, 0 rejected).
        Making index file....done.
        0 warnings, written in \(log).
        Output written in \(output).

        """
    }

    private func xindyLog(_ output: String, end: String = "Forming letter-groups:\nLetter-group: \"t\" -> \"T\"") -> String {
        """
        ;; This logfile was generated automatically by `xindy'
        ;; at 28.12.2026  16:26:10
        ;; Indexstyle: "/tmp/VJUl6oEZWz", Rawindex: "/tmp/xQbjQbpKbf", Output: "\(output)"


        Building indexentry-tree:
        Hierdepth of index is :TREE

        \(end)
        """
    }

    /// Writes `stem.ext` and its log at the given times, cleans, and says
    /// whether the output is still there.
    private func outputSurvivesClean(
        _ target: String, log: String?, text: String = "one\ntwo\n", written: TimeInterval = 0, logged: TimeInterval = 0,
        prepare: (URL) throws -> Void = { _ in }
    ) throws -> Bool {
        let fm = FileManager.default
        let root = fm.temporaryDirectory.appendingPathComponent("clean-index-\(UUID().uuidString)")
        defer { try? fm.removeItem(at: root) }
        let output = root.appendingPathComponent(target)
        try fm.createDirectory(at: output.deletingLastPathComponent(), withIntermediateDirectories: true)
        try Data(text.utf8).write(to: output)
        let start = Date(timeIntervalSince1970: 1_800_000_000)
        try fm.setAttributes([.modificationDate: start.addingTimeInterval(written)], ofItemAtPath: output.path)
        let logExtension = ["ind": "ilg", "nls": "ilg", "gls": "glg", "acr": "alg"][output.pathExtension]!
        let logURL = output.deletingPathExtension().appendingPathExtension(logExtension)
        if let log {
            try Data(log.utf8).write(to: logURL)
            try fm.setAttributes([.modificationDate: start.addingTimeInterval(logged)], ofItemAtPath: logURL.path)
        }
        try prepare(root)
        let stem = (target as NSString).deletingPathExtension
        let targets = BuildOutputCleaner.targets(stem: stem, extensions: ["idx", "ind", "ilg"], sources: [stem + ".tex"], in: root)
        XCTAssertTrue(targets.contains(target))
        XCTAssertEqual(BuildOutputCleaner.clean(targets, in: root), [])
        XCTAssertNil(try? fm.attributesOfItem(atPath: logURL.path), "the log itself is always an output")
        return (try? fm.attributesOfItem(atPath: output.path)) != nil
    }

    /// R18M-01: an index, glossary, acronym list or nomenclature goes when
    /// the log of the tool that wrote it, in each tool's own words, names it.
    func testCleanRemovesIndexesTheirToolsWrote() throws {
        for (ext, log) in [("ind", "ilg"), ("gls", "glg"), ("acr", "alg"), ("nls", "ilg")] {
            for stem in ["main", "my paper", "논문", "it's v1.2"] {
                let (name, logName) = ("\(stem).\(ext)", "\(stem).\(log)")
                // Tools write both files within one tick of a coarse clock.
                XCTAssertFalse(try outputSurvivesClean(name, log: makeindexLog(name, logName)), name)
                XCTAssertFalse(try outputSurvivesClean(name, log: makeindexLog("./\(name)", logName), logged: 1), name)
                XCTAssertFalse(try outputSurvivesClean(name, log: mendexLog(name, logName)), name)
                XCTAssertFalse(try outputSurvivesClean(name, log: xindyLog(name)), name)
                // Run beside the document, or from the project root.
                for folder in ["", "sub dir/"] {
                    XCTAssertFalse(try outputSurvivesClean("sub dir/\(name)", log: makeindexLog(folder + name, folder + logName)), folder + name)
                    XCTAssertFalse(try outputSurvivesClean("sub dir/\(name)", log: xindyLog(folder + name)), folder + name)
                }
            }
        }
        // makeindex breaks the line before the count when it warns.
        let warned = makeindexLog("main.ind", "main.ilg").replacingOccurrences(
            of: "main.ind....done", with: "main.ind....\n## Warning (input = main.idx, line = 1; output = main.ind, line = 3):\n   -- Unmatched range opening operator (.\ndone")
        XCTAssertFalse(try outputSurvivesClean("main.ind", log: warned))
        // A Mac folder may hold the name decomposed.
        XCTAssertFalse(try outputSurvivesClean("논문.gls", log: makeindexLog("논문.gls".decomposedStringWithCanonicalMapping, "논문.glg")))
    }

    /// R18M-01: anything else with such a name may be the author's: written
    /// by hand, corrected after the run, or named by no log.
    func testCleanKeepsIndexesNoLogVouchesFor() throws {
        for (ext, log) in [("ind", "ilg"), ("gls", "glg"), ("acr", "alg"), ("nls", "ilg")] {
            let (name, logName) = ("main.\(ext)", "main.\(log)")
            let kept: [(String, String?, TimeInterval)] = [
                ("no log", nil, 0),
                ("empty log", "", 0),
                ("edited after the run", makeindexLog(name, logName), 1),
                ("edited after the run", xindyLog(name), 1),
                ("lines added at the same time", makeindexLog(name, logName, lines: 1), 0),
                ("another file", makeindexLog("other-\(name)", logName), 0),
                ("another file", makeindexLog("\(name).bak", logName), 0),
                ("another file", mendexLog("\(name).bak", logName), 0),
                ("another file", xindyLog("other-\(name)"), 0),
                ("another folder", makeindexLog("old/\(name)", logName), 0),
                ("another folder", xindyLog("old/\(name)"), 0),
                ("another log", makeindexLog(name, "other-\(logName)"), 0),
                ("named in passing", "Output written in \(name).\nstopped\nhere\n", 0),
                ("nothing written", "This is makeindex\nScanning\nNothing written in \(name).\nTranscript written in \(logName).\n", 0),
                ("failed", xindyLog(name, end: "ERROR: Opening file \"\(name)\" failed!"), 0),
                ("failed", xindyLog(name, end: "Forming letter-groups:\nERROR: Opening file \"\(name)\" failed!"), 0),
                ("failed", xindyLog(name, end: ""), 0),
            ]
            for (why, text, written) in kept {
                XCTAssertTrue(try outputSurvivesClean(name, log: text, written: written), "\(name): \(why)")
            }
        }
        // An index and a nomenclature share one log: only the last one is named.
        XCTAssertTrue(try outputSurvivesClean("main.ind", log: makeindexLog("main.nls", "main.ilg")))
        XCTAssertTrue(try outputSurvivesClean("main.nls", log: makeindexLog("main.ind", "main.ilg")))
    }

    /// R18M-01: neither a link with the output's name nor a link in place of
    /// its log counts.
    func testCleanKeepsLinkedIndexesAndDoesNotTrustALinkedLog() throws {
        let fm = FileManager.default
        let root = fm.temporaryDirectory.appendingPathComponent("clean-index-\(UUID().uuidString)")
        try fm.createDirectory(at: root, withIntermediateDirectories: true)
        defer { try? fm.removeItem(at: root) }
        func put(_ text: String, _ name: String) throws { try Data(text.utf8).write(to: root.appendingPathComponent(name)) }
        try put("one\ntwo\n", "shared.txt")
        try put("one\ntwo\n", "main.gls")
        try put(makeindexLog("main.gls", "main.glg"), "real.log")
        try put(makeindexLog("main.acr", "main.alg"), "main.alg")
        try fm.createSymbolicLink(at: root.appendingPathComponent("main.glg"), withDestinationURL: root.appendingPathComponent("real.log"))
        try fm.createSymbolicLink(at: root.appendingPathComponent("main.acr"), withDestinationURL: root.appendingPathComponent("shared.txt"))

        XCTAssertEqual(BuildOutputCleaner.clean(["main.gls", "main.acr"], in: root), [])
        XCTAssertTrue(fm.fileExists(atPath: root.appendingPathComponent("main.gls").path))
        XCTAssertNotNil(try? fm.destinationOfSymbolicLink(atPath: root.appendingPathComponent("main.acr").path))
        XCTAssertTrue(fm.fileExists(atPath: root.appendingPathComponent("shared.txt").path))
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
        // R18M-01: the device's logs are not read, so nothing vouches for these.
        for name in ["main.gls", "main.acr", "main.nls"] {
            XCTAssertTrue(localTargets.contains(name))
            XCTAssertFalse(remoteTargets.contains(name))
        }
        XCTAssertTrue(remoteTargets.contains("main.glo"))
        XCTAssertFalse(remoteTargets.contains("main.bbl"))
        XCTAssertTrue(remoteTargets.contains("main.aux"))
    }

    /// R18M-03: Clean empties the compiler preview's folder of this main,
    /// nested chapters included, and keeps those of the other mains, one of
    /// which may be inside it.
    func testCleanRemovesOnlyThisMainsLiveOutput() throws {
        let fm = FileManager.default
        let root = fm.temporaryDirectory.appendingPathComponent("clean-live-\(UUID().uuidString)")
        let outside = fm.temporaryDirectory.appendingPathComponent("clean-live-outside-\(UUID().uuidString)")
        defer { try? fm.removeItem(at: root); try? fm.removeItem(at: outside) }
        let removed = [".pitex-live/Paper/Paper.aux", ".pitex-live/Paper/Paper.bbl", ".pitex-live/Paper/chapters/ch1.aux"]
        let kept = [".pitex-live/.gitignore", ".pitex-live/Paper/메모/main/main.pdf", ".pitex-live/other/other.aux", "Paper.tex", "Paper/메모/main.tex"]
        for path in removed + kept {
            let url = root.appendingPathComponent(path)
            try fm.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
            try Data("x".utf8).write(to: url)
        }
        let others = [".pitex-live/Paper", ".pitex-live/paper/메모/main".decomposedStringWithCanonicalMapping, ".pitex-live/other"]
        XCTAssertEqual(BuildOutputCleaner.clean([".pitex-live/Paper/"], in: root, keeping: others), [])
        for path in removed { XCTAssertFalse(fm.fileExists(atPath: root.appendingPathComponent(path).path), path) }
        for path in kept { XCTAssertTrue(fm.fileExists(atPath: root.appendingPathComponent(path).path), path) }

        // With no other main inside, the whole folder goes.
        XCTAssertEqual(BuildOutputCleaner.clean([".pitex-live/Paper/"], in: root, keeping: [".pitex-live/Paper", ".pitex-live/other"]), [])
        XCTAssertFalse(fm.fileExists(atPath: root.appendingPathComponent(".pitex-live/Paper").path))

        // A linked live folder leads elsewhere.
        try fm.moveItem(at: root.appendingPathComponent(".pitex-live"), to: outside)
        try fm.createSymbolicLink(at: root.appendingPathComponent(".pitex-live"), withDestinationURL: outside)
        XCTAssertEqual(BuildOutputCleaner.clean([".pitex-live/other/"], in: root), [])
        XCTAssertTrue(fm.fileExists(atPath: outside.appendingPathComponent("other/other.aux").path))

        // The device never hears of the live folder.
        for remote in [false, true] {
            XCTAssertFalse(BuildOutputCleaner.targets(stem: "Paper", extensions: ["aux"], sources: ["Paper.tex"], remote: remote)
                .contains { $0.hasPrefix(".pitex-live") })
        }
    }
}
