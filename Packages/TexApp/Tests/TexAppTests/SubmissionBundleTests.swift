import Foundation
import ProjectFeature
import XCTest

final class SubmissionBundleTests: XCTestCase {
    /// (input, stripped) — the same table as submission_bundle.rs.
    private let stripCases: [(String, String)] = [
        ("a\n% whole line\nb\n", "a\nb\n"),
        ("a\n   \t% indented\nb\n", "a\nb\n"),
        ("a % trailing\n", "a %\n"),
        ("a%\nb\n", "a%\nb\n"),
        ("50\\% rise\n", "50\\% rise\n"),
        ("50\\% rise % note\n", "50\\% rise %\n"),
        ("a\\\\% even backslashes\n", "a\\\\%\n"),
        ("a\\\\\\% odd backslashes\n", "a\\\\\\% odd backslashes\n"),
        (
            "\\begin{verbatim}\n% kept\nx % kept\n\\end{verbatim} % dropped\n",
            "\\begin{verbatim}\n% kept\nx % kept\n\\end{verbatim} %\n"
        ),
        ("\\begin{verbatim*}\n% kept\n\\end{verbatim*}\n", "\\begin{verbatim*}\n% kept\n\\end{verbatim*}\n"),
        ("\\begin{Verbatim}[numbers=left]\n% kept\n\\end{Verbatim}\n", "\\begin{Verbatim}[numbers=left]\n% kept\n\\end{Verbatim}\n"),
        ("\\begin{lstlisting}[language=C]\nx %= 2;\n\\end{lstlisting}\n", "\\begin{lstlisting}[language=C]\nx %= 2;\n\\end{lstlisting}\n"),
        ("\\begin{minted}{python}\nprint('%d' % 1)\n\\end{minted}\n", "\\begin{minted}{python}\nprint('%d' % 1)\n\\end{minted}\n"),
        ("\\begin{comment}\n% kept\n\\end{comment}\n", "\\begin{comment}\n% kept\n\\end{comment}\n"),
        ("\\begin {verbatim}\n% kept\n\\end{verbatim}\n", "\\begin {verbatim}\n% kept\n\\end{verbatim}\n"),
        ("\\begin{verbatim}%x\\end{verbatim} % y\n", "\\begin{verbatim}%x\\end{verbatim} %\n"),
        ("\\begin{itemize} % note\n\\item a\n", "\\begin{itemize} %\n\\item a\n"),
        ("\\verb|a%b| c % d\n", "\\verb|a%b| c %\n"),
        ("\\verb*+%+ % d\n", "\\verb*+%+ %\n"),
        ("\\url{http://x.org/a%20b} % d\n", "\\url{http://x.org/a%20b} %\n"),
        ("\\href{http://x.org/a%20b}{link} % d\n", "\\href{http://x.org/a%20b}{link} %\n"),
        (
            "% !TeX program = xelatex\n%!TEX root = main.tex\n% private\n\\documentclass{article}\n% !TeX not at the top\n",
            "% !TeX program = xelatex\n%!TEX root = main.tex\n\\documentclass{article}\n"
        ),
        ("a % x\r\n% y\r\nb\r\n", "a %\r\nb\r\n"),
        ("a % no newline", "a %"),
        ("é % ü\n", "é %\n"),
        ("", ""),
    ]

    func testStripCommentsHandlesTeXEdgeCasesAndIsIdempotent() {
        for (input, expected) in stripCases {
            let stripped = SubmissionBundle.stripComments(input)
            XCTAssertEqual(stripped, expected, "input \(input.debugDescription)")
            XCTAssertEqual(SubmissionBundle.stripComments(stripped), stripped, "not idempotent: \(input.debugDescription)")
        }
    }

    private static let main = """
    % !TeX program = pdflatex
    \\documentclass{article}
    \\usepackage{graphicx,localpkg} % local package
    \\graphicspath{{figs/}}
    \\begin{document}
    \\input{sections/intro}
    \\includegraphics{plot}
    \\bibliography{refs}
    \\end{document}

    """

    private func fixture() throws -> URL {
        let base = FileManager.default.temporaryDirectory
            .appendingPathComponent("pitex-submission-\(UUID().uuidString)", isDirectory: true)
        addTeardownBlock { try? FileManager.default.removeItem(at: base) }
        let root = base.appendingPathComponent("project", isDirectory: true)
        for (path, text) in [
            ("main.tex", Self.main),
            ("sections/intro.tex", "Intro text % private note\n"),
            ("figs/plot.pdf", "%PDF-1.4 plot"),
            ("localpkg.sty", "% package comment\n"),
            ("refs.bib", "@misc{k, title={K}}\n"),
            ("../outside.tex", "outside\n"),
            // Build output comes after every source it reads.
            ("main.bbl", "\\begin{thebibliography}{1}\n\\bibitem{k} K.\n\\end{thebibliography}\n"),
        ] {
            let url = root.appendingPathComponent(path)
            try FileManager.default.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
            try text.write(to: url, atomically: true, encoding: .utf8)
        }
        return root
    }

    private func entries(_ list: [(path: String, data: Data)]) -> [String: String] {
        Dictionary(uniqueKeysWithValues: list.map { ($0.path, String(decoding: $0.data, as: UTF8.self)) })
    }

    func testBundleEntriesStripEveryTeXFileAndKeepTheLayout() throws {
        let root = try fixture()
        let files = ["main.tex", "sections/intro.tex", "figs/plot.pdf", "localpkg.sty", "refs.bib", "../outside.tex"]
            .map { root.appendingPathComponent($0) }
        let main = root.appendingPathComponent("main.tex")
        let result = entries(SubmissionBundle.bundleEntries(
            root: root, main: main, files: files, flattened: nil, bbl: try SubmissionBundle.bblURL(main: main, root: root, files: files, path: "")
        ))
        XCTAssertEqual(
            result.keys.sorted(),
            ["figs/plot.pdf", "localpkg.sty", "main.bbl", "main.tex", "refs.bib", "sections/intro.tex"]
        )
        XCTAssertEqual(result["main.tex"], SubmissionBundle.stripComments(Self.main))
        XCTAssertEqual(result["sections/intro.tex"], "Intro text %\n")
        XCTAssertEqual(result["localpkg.sty"], "% package comment\n")
    }

    func testBBLComesFromTheBuildOutput() throws {
        let root = try fixture()
        let main = root.appendingPathComponent("main.tex")
        XCTAssertEqual(try SubmissionBundle.bblURL(main: main, root: root, files: [], path: "")?.lastPathComponent, "main.bbl")
        try FileManager.default.removeItem(at: root.appendingPathComponent("main.bbl"))
        XCTAssertNil(try SubmissionBundle.bblURL(main: main, root: root, files: [], path: ""))
        let live = root.appendingPathComponent(".pitex-live/main/main.bbl")
        try FileManager.default.createDirectory(at: live.deletingLastPathComponent(), withIntermediateDirectories: true)
        try "live".write(to: live, atomically: true, encoding: .utf8)
        XCTAssertEqual(try SubmissionBundle.bblURL(main: main, root: root, files: [], path: "")?.path, live.path)
    }

    func testLatexpandFlattensIntoOneStrippedMainFile() throws {
        let root = try fixture()
        let main = root.appendingPathComponent("main.tex")
        let path = ProcessInfo.processInfo.environment["PATH"] ?? "/usr/bin:/bin"
        let files = ["main.tex", "sections/intro.tex", "figs/plot.pdf"].map { root.appendingPathComponent($0) }
        guard let flattened = SubmissionBundle.flatten(
            root: root, main: main, files: files, bbl: try SubmissionBundle.bblURL(main: main, root: root, files: files, path: path), path: path
        ) else { throw XCTSkip("latexpand is not installed") }
        let result = entries(SubmissionBundle.bundleEntries(root: root, main: main, files: files, flattened: flattened, bbl: nil))
        XCTAssertEqual(result.keys.sorted(), ["figs/plot.pdf", "main.tex"])
        let text = try XCTUnwrap(result["main.tex"])
        XCTAssertTrue(text.hasPrefix("% !TeX program = pdflatex\n"), text)
        XCTAssertTrue(text.contains("Intro text %\n"), text)
        XCTAssertTrue(text.contains("\\bibitem{k}"), text)
        XCTAssertFalse(text.contains("private note") || text.contains("local package"), text)
        XCTAssertNil(SubmissionBundle.flatten(root: root, main: main, files: files, bbl: nil, path: "/nonexistent"))
    }

    func testFlattenKeepsTeXSourcesThatLatexpandLeavesReferenced() throws {
        let path = ProcessInfo.processInfo.environment["PATH"] ?? "/usr/bin:/bin"
        for (body, others) in [
            ("\\subfile{sections/chapter}", ["sections/chapter.tex": "\\documentclass[../main]{subfiles}\n"]),
            ("\\input{one} \\input{two}", ["one.tex": "One\n", "two.tex": "Two\n"]),
            ("\\import{parts/}{one}", ["parts/one.tex": "One\n"]),
            ("\\usepackage{outer}", ["outer.sty": "\\input{macros}\n", "macros.tex": "% macros\n"]),
        ] {
            let root = FileManager.default.temporaryDirectory
                .appendingPathComponent("pitex-leftover-\(UUID().uuidString)", isDirectory: true)
            addTeardownBlock { try? FileManager.default.removeItem(at: root) }
            var files: [URL] = []
            for (name, text) in others.merging(["main.tex": body + "\n"], uniquingKeysWith: { $1 }) {
                let url = root.appendingPathComponent(name)
                try FileManager.default.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
                try text.write(to: url, atomically: true, encoding: .utf8)
                files.append(url)
            }
            XCTAssertNil(
                SubmissionBundle.flatten(root: root, main: root.appendingPathComponent("main.tex"), files: files, bbl: nil, path: path),
                body
            )
        }
    }

    func testFlattenChecksTheOutputOfASuccessfulFlattener() throws {
        let root = try fixture()
        let main = root.appendingPathComponent("main.tex")
        let files = ["main.tex", "sections/intro.tex"].map { root.appendingPathComponent($0) }
        // Stands in for latexpand, so the check also runs where TeX is missing.
        let tool = root.appendingPathComponent("bin/latexpand")
        try FileManager.default.createDirectory(at: tool.deletingLastPathComponent(), withIntermediateDirectories: true)
        for (output, flattens) in [("\\subfile{sections/intro}", false), ("\\input{glyphtounicode} Intro text", true)] {
            try "#!/bin/sh\nprintf '%s\\n' '\(output)'\n".write(to: tool, atomically: true, encoding: .utf8)
            try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: tool.path)
            let flattened = SubmissionBundle.flatten(
                root: root, main: main, files: files, bbl: nil, path: tool.deletingLastPathComponent().path
            )
            XCTAssertEqual(flattened, flattens ? output + "\n" : nil)
        }
    }

    func testExportRefusesABBLOlderThanItsBibliography() throws {
        let root = try fixture()
        let main = root.appendingPathComponent("main.tex")
        let bib = root.appendingPathComponent("refs.bib")
        let beside = root.appendingPathComponent("main.bbl")
        let live = root.appendingPathComponent(".pitex-live/main/main.bbl")
        let zip = root.appendingPathComponent("out.zip")
        try FileManager.default.createDirectory(at: live.deletingLastPathComponent(), withIntermediateDirectories: true)
        try "live".write(to: live, atomically: true, encoding: .utf8)
        try "previous archive".write(to: zip, atomically: true, encoding: .utf8)
        let saved = Date()
        func setModified(_ url: URL, _ offset: TimeInterval) throws {
            try FileManager.default.setAttributes([.modificationDate: saved.addingTimeInterval(offset)], ofItemAtPath: url.path)
        }
        try setModified(bib, 0)
        try setModified(beside, -60)
        try setModified(live, -30)
        XCTAssertThrowsError(try SubmissionBundle.export(
            root: root, main: main, files: [main, bib], missingFigures: [], destination: zip, path: "/nonexistent"
        )) { XCTAssertTrue($0 is SubmissionBundle.StaleBibliographyError, "\($0)") }
        XCTAssertEqual(try String(contentsOf: zip, encoding: .utf8), "previous archive")

        // A live build newer than the bibliography is used over the stale one.
        try setModified(live, 1)
        XCTAssertEqual(try SubmissionBundle.bblURL(main: main, root: root, files: [main, bib], path: "")?.path, live.path)
    }

    func testExportRebuildsAStaleBBLWithTheProgramThatWroteIt() throws {
        let root = try fixture()
        let main = root.appendingPathComponent("main.tex")
        let bib = root.appendingPathComponent("refs.bib")
        let bbl = root.appendingPathComponent("main.bbl")
        let stale = try String(contentsOf: bbl, encoding: .utf8)
        func write(_ name: String, _ text: String) throws {
            try text.write(to: root.appendingPathComponent(name), atomically: true, encoding: .utf8)
        }
        // Stands in for BibTeX, so the recovery also runs where TeX is missing:
        // the .bbl shows the flattened .aux and the .bib it was run beside.
        let bin = root.appendingPathComponent("bin")
        try FileManager.default.createDirectory(at: bin, withIntermediateDirectories: true)
        func install(exit status: Int) throws {
            let tool = bin.appendingPathComponent("bibtex")
            try "#!/bin/sh\n/bin/cat \"$1.aux\" refs.bib > \"$1.bbl\"\nexit \(status)\n".write(to: tool, atomically: true, encoding: .utf8)
            try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: tool.path)
        }
        func rebuilt() throws -> String? {
            try FileManager.default.setAttributes([.modificationDate: Date().addingTimeInterval(-60)], ofItemAtPath: bbl.path)
            return try SubmissionBundle.bblURL(main: main, root: root, files: [main, bib], path: bin.path)
                .map { try String(contentsOf: $0, encoding: .utf8) }
        }
        let aux = "\\relax\n\\@input{sections/intro.aux}\n"
        try write("sections/intro.aux", "\\citation{k}\n")
        try write("refs.bib", "Corrected")

        for (log, aux, status) in [
            ("This is upBibTeX, Version 0.99d", aux + "\\gdef \\@abspage@last{1}\n", 0), // options unknown
            ("This is BibTeX, Version 0.99d", aux, 0), // unfinished build
            ("This is BibTeX, Version 0.99d", aux + "\\gdef \\@abspage@last{1}\n", 2), // BibTeX fails
        ] {
            try write("main.blg", log + "\n")
            try write("main.aux", aux)
            try install(exit: status)
            XCTAssertThrowsError(try rebuilt(), log) {
                XCTAssertEqual(($0 as? SubmissionBundle.StaleBibliographyError)?.bbl, "main.bbl")
            }
            XCTAssertEqual(try String(contentsOf: bbl, encoding: .utf8), stale)
        }
        try install(exit: 0)
        let text = try XCTUnwrap(try rebuilt())
        XCTAssertTrue(text.contains("\\citation{k}") && text.contains("Corrected"), text)
    }

    func testExportTakesTheCitationSetOfTheCurrentSources() throws {
        let root = try fixture()
        let fm = FileManager.default
        let main = root.appendingPathComponent("main.tex")
        let chapter = root.appendingPathComponent("sections/intro.tex")
        let bib = root.appendingPathComponent("refs.bib")
        let beside = root.appendingPathComponent("main.bbl")
        let live = root.appendingPathComponent(".pitex-live/main/main.bbl")
        let aux = live.deletingPathExtension().appendingPathExtension("aux")
        try fm.createDirectory(at: live.deletingLastPathComponent(), withIntermediateDirectories: true)
        try "live".write(to: live, atomically: true, encoding: .utf8)
        try "This is BibTeX, Version 0.99d\n".write(to: live.deletingPathExtension().appendingPathExtension("blg"), atomically: true, encoding: .utf8)
        try "\\citation{new}\n\\gdef \\@abspage@last{1}\n".write(to: aux, atomically: true, encoding: .utf8)
        // Stands in for BibTeX: the .bbl shows the .aux it was run on.
        let bin = root.appendingPathComponent("bin")
        try fm.createDirectory(at: bin, withIntermediateDirectories: true)
        let tool = bin.appendingPathComponent("bibtex")
        try "#!/bin/sh\n/bin/cat \"$1.aux\" > \"$1.bbl\"\n".write(to: tool, atomically: true, encoding: .utf8)
        try fm.setAttributes([.posixPermissions: 0o755], ofItemAtPath: tool.path)
        let saved = Date()
        func setModified(_ url: URL, _ offset: TimeInterval) throws {
            try fm.setAttributes([.modificationDate: saved.addingTimeInterval(offset)], ofItemAtPath: url.path)
        }
        for url in [main, chapter, bib] { try setModified(url, 0) }
        let files = [main, chapter, bib]

        // Two outputs newer than every source: the newest wins.
        try setModified(beside, 1)
        try setModified(aux, 2)
        try setModified(live, 2)
        XCTAssertEqual(try SubmissionBundle.bblURL(main: main, root: root, files: files, path: bin.path)?.path, live.path)

        // Only a chapter's citation changed: the control files predate it, so they cannot certify a rebuild.
        try setModified(chapter, 3)
        XCTAssertThrowsError(try SubmissionBundle.bblURL(main: main, root: root, files: files, path: bin.path)) {
            XCTAssertEqual(($0 as? SubmissionBundle.StaleBibliographyError)?.bbl, "main.bbl")
        }
        XCTAssertEqual(try String(contentsOf: live, encoding: .utf8), "live")

        // A LaTeX run after the edit wrote current control files: they rebuild the newest .bbl.
        try setModified(aux, 4)
        let rebuilt = try XCTUnwrap(try SubmissionBundle.bblURL(main: main, root: root, files: files, path: bin.path))
        XCTAssertEqual(rebuilt.path, live.path)
        XCTAssertTrue(try String(contentsOf: live, encoding: .utf8).contains("\\citation{new}"))
    }

    func testReferencesReadImportsAndListsBrokenByComments() {
        for newline in ["\n", "\r\n"] {
            let source = [
                "\\usepackage[%", "  draft]%", "  {% local", "  first,% note, with } and {", "  second%", "}",
                "% \\usepackage{third}",
                "\\LoadClass{base}", "\\bibliographystyle{own}",
                "\\import{parts/}{one}", "\\subimport*{deep}{two} \\subincludefrom{}{three}",
                "% \\import{parts/}{commented}", "\\importance{x}{y}",
            ].joined(separator: newline)
            let found = SubmissionBundle.references(in: source)
            XCTAssertEqual(found.styles.map { "\($0.name).\($0.ext)" }, ["first.sty", "second.sty", "base.cls", "own.bst"])
            XCTAssertEqual(found.imports.map(\.name), ["parts/one", "deep/two", "three"])
            XCTAssertEqual(found.imports.map(\.path), ["parts/", "deep", ""])
            XCTAssertEqual(found.imports.map(\.isRelative), [false, true, true])
        }
    }

    func testFlattenRefusesOutsideIncludes() throws {
        let base = FileManager.default.temporaryDirectory
            .appendingPathComponent("pitex-outside-\(UUID().uuidString)", isDirectory: true)
        addTeardownBlock { try? FileManager.default.removeItem(at: base) }
        let root = base.appendingPathComponent("project", isDirectory: true)
        let secret = base.appendingPathComponent("secret.tex")
        let main = root.appendingPathComponent("main.tex")
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
        try "TOP SECRET\n".write(to: secret, atomically: true, encoding: .utf8)
        try "\\documentclass{article}\n\\begin{document}\n\\input{../secret}\n\\end{document}\n"
            .write(to: main, atomically: true, encoding: .utf8)
        let path = ProcessInfo.processInfo.environment["PATH"] ?? "/usr/bin:/bin"
        XCTAssertNil(SubmissionBundle.flatten(root: root, main: main, files: [main], bbl: nil, path: path))
    }

    func testNestedManuscriptKeepsParentProjectGraphics() throws {
        let base = FileManager.default.temporaryDirectory
            .appendingPathComponent("pitex-nested-\(UUID().uuidString)", isDirectory: true)
        addTeardownBlock { try? FileManager.default.removeItem(at: base) }
        let root = base.appendingPathComponent("project", isDirectory: true)
        let main = root.appendingPathComponent("paper/main.tex")
        let plot = root.appendingPathComponent("plot.pdf")
        let outside = base.appendingPathComponent("outside.pdf")
        for (url, body) in [
            (main, "\\documentclass{article}\n\\begin{document}\n\\includegraphics{../plot.pdf}\n\\end{document}\n"),
            (plot, "%PDF-1.4 root plot"),
            (outside, "outside"),
        ] {
            try FileManager.default.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
            try body.write(to: url, atomically: true, encoding: .utf8)
        }
        let result = entries(SubmissionBundle.bundleEntries(
            root: root, main: main, files: [main, plot, outside], flattened: nil, bbl: nil
        ))
        XCTAssertEqual(result.keys.sorted(), ["paper/main.tex", "plot.pdf"])
        XCTAssertEqual(result["plot.pdf"], "%PDF-1.4 root plot")
    }

    func testLinkedFiguresShipUnderTheNamesTheSourcesUse() throws {
        let base = FileManager.default.temporaryDirectory
            .appendingPathComponent("pitex-links-\(UUID().uuidString)", isDirectory: true)
        addTeardownBlock { try? FileManager.default.removeItem(at: base) }
        let fm = FileManager.default
        let root = base.appendingPathComponent("project", isDirectory: true)
        let main = root.appendingPathComponent("main.tex")
        try fm.createDirectory(at: root.appendingPathComponent("A"), withIntermediateDirectories: true)
        try "\\documentclass{article}\n".write(to: main, atomically: true, encoding: .utf8)
        try "%PDF-1.4 A plot".write(to: root.appendingPathComponent("A/plot.pdf"), atomically: true, encoding: .utf8)
        try "OUTSIDE".write(to: base.appendingPathComponent("outside.pdf"), atomically: true, encoding: .utf8)
        // Two aliases of one in-root figure, and one link that leaves the root.
        for (name, target) in [("current.pdf", "A/plot.pdf"), ("again.pdf", "A/plot.pdf"), ("leak.pdf", "../outside.pdf")] {
            try fm.createSymbolicLink(atPath: root.appendingPathComponent(name).path, withDestinationPath: target)
        }
        let files = [main] + ["current.pdf", "again.pdf", "A/plot.pdf", "leak.pdf"].map { root.appendingPathComponent($0) }

        let result = entries(SubmissionBundle.bundleEntries(root: root, main: main, files: files, flattened: nil, bbl: nil))
        XCTAssertEqual(result.keys.sorted(), ["A/plot.pdf", "again.pdf", "current.pdf", "main.tex"])
        XCTAssertEqual(result["current.pdf"], "%PDF-1.4 A plot")
        XCTAssertEqual(result["again.pdf"], "%PDF-1.4 A plot")
        XCTAssertFalse(result.values.contains("OUTSIDE"))

        #if os(macOS)
        let zip = base.appendingPathComponent("out.zip")
        let report = try SubmissionBundle.export(
            root: root, main: main, files: files, missingFigures: [], destination: zip, path: "/nonexistent"
        )
        XCTAssertEqual(report.missingFigures, ["leak.pdf"])
        let unzipped = base.appendingPathComponent("unzipped")
        let ditto = try Process.run(URL(fileURLWithPath: "/usr/bin/ditto"), arguments: ["-x", "-k", zip.path, unzipped.path])
        ditto.waitUntilExit()
        let current = unzipped.appendingPathComponent("current.pdf")
        XCTAssertNil(try? fm.destinationOfSymbolicLink(atPath: current.path), "a link must ship as a regular file")
        XCTAssertEqual(try String(contentsOf: current, encoding: .utf8), "%PDF-1.4 A plot")
        XCTAssertFalse(fm.fileExists(atPath: unzipped.appendingPathComponent("leak.pdf").path))
        #endif
    }
}
