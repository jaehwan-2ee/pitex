import Foundation
import LanguageCore
import ProjectCore
@testable import ProjectFeature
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
        ("\\lstinline|% TODO: PRINT| and \\label{after} % d\n", "\\lstinline|% TODO: PRINT| and \\label{after} %\n"),
        ("\\lstinline[style={a]b}] {%x} % d\n\\lstinline!%!% d\n", "\\lstinline[style={a]b}] {%x} %\n\\lstinline!%!%\n"),
        ("\\lstinline|%open\ra % x\r% y\rb", "\\lstinline|%open\ra %\rb"),
        ("\\lstinlinex % d\n", "\\lstinlinex %\n"),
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

    private func bytes(_ content: SubmissionBundle.BundleContent) -> Data {
        switch content {
        case let .data(data): data
        case let .file(url): (try? Data(contentsOf: url)) ?? Data()
        }
    }

    private func entries(_ list: [(path: String, content: SubmissionBundle.BundleContent)]) -> [String: String] {
        Dictionary(uniqueKeysWithValues: list.map { ($0.path, String(decoding: bytes($0.content), as: UTF8.self)) })
    }

    func testBundleEntriesStripEveryTeXFileAndKeepTheLayout() throws {
        let root = try fixture()
        let files = ["main.tex", "sections/intro.tex", "figs/plot.pdf", "localpkg.sty", "refs.bib", "../outside.tex"]
            .map { root.appendingPathComponent($0) }
        let main = root.appendingPathComponent("main.tex")
        let result = entries(try SubmissionBundle.bundleEntries(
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

    func testNonTeXFilesStayOnDiskUntilTheStageCopy() throws {
        let root = try fixture()
        let files = ["main.tex", "figs/plot.pdf"].map { root.appendingPathComponent($0) }
        let result = try SubmissionBundle.bundleEntries(
            root: root, main: root.appendingPathComponent("main.tex"), files: files, flattened: nil, bbl: nil
        )
        guard case let .file(url)? = result.first(where: { $0.path == "figs/plot.pdf" })?.content else {
            return XCTFail("a figure ships as a file entry")
        }
        XCTAssertEqual(try String(contentsOf: url, encoding: .utf8), "%PDF-1.4 plot")
        guard case .data? = result.first(where: { $0.path == "main.tex" })?.content else {
            return XCTFail("a TeX file ships as stripped data")
        }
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
        let result = entries(try SubmissionBundle.bundleEntries(root: root, main: main, files: files, flattened: flattened, bbl: nil))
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

        // A LaTeX run after the edit wrote current control files: they rebuild into staging without overwriting the project .bbl.
        try setModified(aux, 4)
        let rebuilt = try XCTUnwrap(try SubmissionBundle.bblURL(main: main, root: root, files: files, path: bin.path))
        XCTAssertNotEqual(rebuilt.path, live.path)
        XCTAssertTrue(try String(contentsOf: rebuilt, encoding: .utf8).contains("\\citation{new}"))
        XCTAssertEqual(try String(contentsOf: live, encoding: .utf8), "live")
        try? fm.removeItem(at: rebuilt.deletingLastPathComponent())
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
        let result = entries(try SubmissionBundle.bundleEntries(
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

        let result = entries(try SubmissionBundle.bundleEntries(root: root, main: main, files: files, flattened: nil, bbl: nil))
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

    // MARK: - Round-4 classes: tex-lookup-order, submission-completeness, temp-name-length

    func testEachFigureReadsTheGraphicspathInForceWhereItIsIncluded() {
        let source = """
        \\includegraphics{first}
        \\graphicspath{{A/}}
        \\includegraphics[width=1cm]{plot}
        \\graphicspath{{B/}{shared/}}
        \\includegraphics{plot}
        \\input{chapter}
        \\includegraphics{after}
        \\includegraphicsx{not}
        """
        let found = SubmissionBundle.graphics(in: source)
        XCTAssertEqual(found.references, [
            .init(name: "first", graphicsPath: .inherited),
            .init(name: "plot", graphicsPath: .declared(["A/"])),
            .init(name: "plot", graphicsPath: .declared(["B/", "shared/"])),
            .init(name: "after", graphicsPath: .unknown),
        ])
        XCTAssertEqual(found.graphicsPaths, [["A/"], ["B/", "shared/"]])
        // `\includegraphics` reads no source the way `\include` does.
        XCTAssertEqual(SubmissionBundle.graphics(in: "\\graphicspath{{A/}}\\includegraphics{x}").references,
                       [.init(name: "x", graphicsPath: .declared(["A/"]))])
        // A class or package may set the list: what follows it is unknown.
        for reader in ["\\documentclass{thesis}", "\\usepackage{figs}", "\\RequirePackage{figs}", "\\LoadClass{thesis}"] {
            XCTAssertEqual(SubmissionBundle.graphics(in: reader + "\n\\includegraphics{plot}").references,
                           [.init(name: "plot", graphicsPath: .unknown)], reader)
        }
    }

    /// Writes `files` under a fresh root and returns what `graphicFiles` picks
    /// for `name` with the main document at the root.
    private func graphicFiles(_ name: String, _ lists: [[String]], files: [String], links: [String: String] = [:]) throws -> [String] {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent("pitex-figures-\(UUID().uuidString)", isDirectory: true)
        addTeardownBlock { try? FileManager.default.removeItem(at: root) }
        for file in files {
            let url = root.appendingPathComponent(file)
            try FileManager.default.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
            try file.write(to: url, atomically: true, encoding: .utf8)
        }
        for (link, target) in links {
            try FileManager.default.createSymbolicLink(atPath: root.appendingPathComponent(link).path, withDestinationPath: target)
        }
        return SubmissionBundle.graphicFiles(name, mainDirectory: "", graphicsPaths: lists) {
            var isDirectory: ObjCBool = false
            return FileManager.default.fileExists(atPath: root.appendingPathComponent($0).path, isDirectory: &isDirectory)
                && !isDirectory.boolValue
        }
    }

    func testAFigureShipsTheFileTheCompilerReadsNotAnOlderOneBesideMain() throws {
        // MAC-25: an old plot.png beside main loses to files/plot.pdf.
        XCTAssertEqual(try graphicFiles("plot", [["files/"]], files: ["plot.png", "files/plot.pdf"]), ["files/plot.pdf"])
        // The reverse layout, and an explicit suffix.
        XCTAssertEqual(try graphicFiles("plot", [["files/"]], files: ["plot.pdf", "files/plot.png"]), ["plot.pdf"])
        XCTAssertEqual(try graphicFiles("plot.png", [["files/"]], files: ["plot.png", "files/plot.pdf"]), ["plot.png"])
        // pdfTeX and XeTeX order .ps and .eps differently: both files can be read, so both ship.
        XCTAssertEqual(try graphicFiles("plot", [[]], files: ["plot.eps", "plot.ps"]), ["plot.eps", "plot.ps"])
        // An entry is a prefix: `figs` without a slash names `figsplot.pdf`, as in TeX.
        XCTAssertEqual(try graphicFiles("plot", [["figs"]], files: ["figs/plot.pdf", "figsplot.pdf"]), ["figsplot.pdf"])
        // A linked figure keeps its own name; a candidate above the root is never tried.
        XCTAssertEqual(try graphicFiles("current", [[]], files: ["A/plot.pdf"], links: ["current.pdf": "A/plot.pdf"]), ["current.pdf"])
        XCTAssertEqual(try graphicFiles("../plot", [[]], files: []), [])
    }

    func testAFigureUnderSeveralPossibleListsShipsEachFileABuildCouldRead() throws {
        // MAC-26: two declarations reach two files of one name.
        XCTAssertEqual(try graphicFiles("plot", [["A/"], ["B/"]], files: ["A/plot.pdf", "B/plot.pdf"]), ["A/plot.pdf", "B/plot.pdf"])
        // A list that finds nothing adds nothing; a file found twice ships once.
        XCTAssertEqual(try graphicFiles("plot", [[], ["A/"], ["C/"]], files: ["A/plot.pdf"]), ["A/plot.pdf"])
        XCTAssertEqual(try graphicFiles("plot", [[], ["A/"]], files: ["plot.png", "A/plot.pdf"]), ["plot.png", "A/plot.pdf"])
    }

    func testExportRefusesABBLOlderThanALocalStyleOrClass() throws {
        // MAC-27: a citation moved into a style or class changes after BibTeX ran.
        for (name, text) in [("localpkg.sty", "\\newcommand\\paper{\\cite{other}}\n"), ("paper.cls", "\\LoadClass{article}\n")] {
            let root = try fixture()
            let fm = FileManager.default
            let main = root.appendingPathComponent("main.tex")
            let style = root.appendingPathComponent(name)
            let beside = root.appendingPathComponent("main.bbl")
            let live = root.appendingPathComponent(".pitex-live/main/main.bbl")
            let zip = root.appendingPathComponent("out.zip")
            try fm.createDirectory(at: live.deletingLastPathComponent(), withIntermediateDirectories: true)
            try "live".write(to: live, atomically: true, encoding: .utf8)
            try text.write(to: style, atomically: true, encoding: .utf8)
            try "previous archive".write(to: zip, atomically: true, encoding: .utf8)
            let saved = Date()
            func setModified(_ url: URL, _ offset: TimeInterval) throws {
                try fm.setAttributes([.modificationDate: saved.addingTimeInterval(offset)], ofItemAtPath: url.path)
            }
            let files = ["main.tex", "sections/intro.tex", "refs.bib", name].map { root.appendingPathComponent($0) }
            for url in files { try setModified(url, -100) }
            try setModified(beside, -60)
            try setModified(live, -30)
            try setModified(style, 0)
            XCTAssertThrowsError(try SubmissionBundle.export(
                root: root, main: main, files: files, missingFigures: [], destination: zip, path: "/nonexistent"
            ), name) { XCTAssertEqual(($0 as? SubmissionBundle.StaleBibliographyError)?.bbl, "main.bbl") }
            XCTAssertEqual(try String(contentsOf: zip, encoding: .utf8), "previous archive")
            // Either BBL is used once it is newer than the style.
            try setModified(beside, 1)
            XCTAssertEqual(try SubmissionBundle.bblURL(main: main, root: root, files: files, path: "")?.path, beside.path, name)
            try setModified(live, 2)
            XCTAssertEqual(try SubmissionBundle.bblURL(main: main, root: root, files: files, path: "")?.path, live.path, name)
            // A figure is no citation input: a newer one leaves the BBL in use.
            let figure = root.appendingPathComponent("figs/plot.pdf")
            try setModified(figure, 10)
            XCTAssertEqual(try SubmissionBundle.bblURL(main: main, root: root, files: files + [figure], path: "")?.path, live.path, name)
            // Nor is a generated figure source read with \input (Inkscape, matplotlib).
            let generated = ["figs/plot.pdf_tex", "figs/plot.pgf"].map { root.appendingPathComponent($0) }
            for url in generated {
                try "\\put(0,0){x}\n".write(to: url, atomically: true, encoding: .utf8)
                try setModified(url, 10)
            }
            XCTAssertEqual(try SubmissionBundle.bblURL(main: main, root: root, files: files + generated, path: "")?.path, live.path, name)
        }
    }

    func testExportFailsAndKeepsThePreviousZipWhenARequiredInputIsGone() throws {
        // MAC-29: the main file, a dependency, or a link's target vanished after discovery.
        for gone in ["main.tex", "sections/intro.tex", "localpkg.sty", "dangling.tex"] {
            let root = try fixture()
            let fm = FileManager.default
            let main = root.appendingPathComponent("main.tex")
            let zip = root.appendingPathComponent("out.zip")
            try "previous archive".write(to: zip, atomically: true, encoding: .utf8)
            try fm.createSymbolicLink(atPath: root.appendingPathComponent("dangling.tex").path, withDestinationPath: "vanished.tex")
            // The bibliography stays current; only the missing input fails the export.
            try fm.setAttributes([.modificationDate: Date().addingTimeInterval(60)], ofItemAtPath: root.appendingPathComponent("main.bbl").path)
            let files = ["main.tex", "sections/intro.tex", "figs/plot.pdf", "localpkg.sty", "refs.bib", "dangling.tex"]
                .map { root.appendingPathComponent($0) }
            if gone != "dangling.tex" { try fm.removeItem(at: root.appendingPathComponent(gone)) }
            XCTAssertThrowsError(try SubmissionBundle.export(
                root: root, main: main, files: files, missingFigures: [], destination: zip, path: "/nonexistent"
            ), gone) { error in
                XCTAssertEqual((error as? SubmissionBundle.UnreadableInputError)?.path, gone)
                XCTAssertTrue(error.localizedDescription.contains(gone), error.localizedDescription)
            }
            XCTAssertEqual(try String(contentsOf: zip, encoding: .utf8), "previous archive", gone)
        }
        // Main is read even when the caller's list leaves it out.
        let root = try fixture()
        try FileManager.default.removeItem(at: root.appendingPathComponent("main.tex"))
        XCTAssertThrowsError(try SubmissionBundle.bundleEntries(
            root: root, main: root.appendingPathComponent("main.tex"), files: [], flattened: nil, bbl: nil
        )) { XCTAssertEqual(($0 as? SubmissionBundle.UnreadableInputError)?.path, "main.tex") }
    }

    func testLinkedSourcesAndBibliographiesShipUnderTheNamesTeXOpens() throws {
        // MAC-28: `\input{chapter}` reads chapter.tex, a link to actual.tex; BibTeX opens link.bib.
        let base = FileManager.default.temporaryDirectory
            .appendingPathComponent("pitex-source-links-\(UUID().uuidString)", isDirectory: true)
        addTeardownBlock { try? FileManager.default.removeItem(at: base) }
        let fm = FileManager.default
        let root = base.appendingPathComponent("project", isDirectory: true)
        let main = root.appendingPathComponent("main.tex")
        try fm.createDirectory(at: root, withIntermediateDirectories: true)
        for (name, text) in [
            ("main.tex", "\\documentclass{article}\n\\begin{document}\n\\input{chapter}\n\\bibliography{link}\n\\end{document}\n"),
            ("actual.tex", "Important paragraph % note\n"),
            ("refs.bib", "@misc{k, title={K}}\n"),
        ] {
            try text.write(to: root.appendingPathComponent(name), atomically: true, encoding: .utf8)
        }
        try "OUTSIDE\n".write(to: base.appendingPathComponent("secret.tex"), atomically: true, encoding: .utf8)
        for (name, target) in [("chapter.tex", "actual.tex"), ("link.bib", "refs.bib"), ("leak.tex", "../secret.tex")] {
            try fm.createSymbolicLink(atPath: root.appendingPathComponent(name).path, withDestinationPath: target)
        }
        let files = ["main.tex", "chapter.tex", "link.bib", "leak.tex"].map { root.appendingPathComponent($0) }
        let result = entries(try SubmissionBundle.bundleEntries(root: root, main: main, files: files, flattened: nil, bbl: nil))
        XCTAssertEqual(result.keys.sorted(), ["chapter.tex", "link.bib", "main.tex"])
        XCTAssertEqual(result["chapter.tex"], "Important paragraph %\n")
        XCTAssertEqual(result["link.bib"], "@misc{k, title={K}}\n")

        // The flattener runs on the names the sources use: a stand-in that
        // prints the chapter it finds, so the check runs where TeX is missing.
        let tool = base.appendingPathComponent("bin/latexpand")
        try fm.createDirectory(at: tool.deletingLastPathComponent(), withIntermediateDirectories: true)
        try "#!/bin/sh\n/bin/cat chapter.tex\n".write(to: tool, atomically: true, encoding: .utf8)
        try fm.setAttributes([.posixPermissions: 0o755], ofItemAtPath: tool.path)
        XCTAssertEqual(
            SubmissionBundle.flatten(root: root, main: main, files: files, bbl: nil, path: tool.deletingLastPathComponent().path),
            "Important paragraph % note\n"
        )
        // A directive left naming the linked chapter keeps the sources unflattened.
        try "#!/bin/sh\nprintf '%s\\n' '\\input{chapter}'\n".write(to: tool, atomically: true, encoding: .utf8)
        XCTAssertNil(SubmissionBundle.flatten(root: root, main: main, files: files, bbl: nil, path: tool.deletingLastPathComponent().path))
    }

    #if os(macOS)
    func testExportToADestinationWithALongNameUsesAShortTemporaryName() throws {
        // temp-name-length: a 251-byte name plus the old prefix and suffix passed 255 bytes.
        let root = try fixture()
        let main = root.appendingPathComponent("main.tex")
        let zip = root.appendingPathComponent(String(repeating: "n", count: 247) + ".zip")
        let files = ["main.tex", "sections/intro.tex", "figs/plot.pdf", "localpkg.sty", "refs.bib"].map { root.appendingPathComponent($0) }
        _ = try SubmissionBundle.export(root: root, main: main, files: files, missingFigures: [], destination: zip, path: "/nonexistent")
        XCTAssertTrue(FileManager.default.fileExists(atPath: zip.path))
    }
    #endif

    // MARK: - Round-5 class: submission-fidelity

    /// Writes a fake `latexpand` that runs `script`, and returns its folder.
    private func fakeLatexpand(_ script: String, in root: URL) throws -> String {
        let tool = root.deletingLastPathComponent().appendingPathComponent("bin-\(UUID().uuidString)/latexpand")
        try FileManager.default.createDirectory(at: tool.deletingLastPathComponent(), withIntermediateDirectories: true)
        try "#!/bin/sh\n\(script)\n".write(to: tool, atomically: true, encoding: .utf8)
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: tool.path)
        return tool.deletingLastPathComponent().path
    }

    func testAGraphicspathSetInsideAGroupEndsWithTheGroup() {
        // MAC-15: after the group, `plot` is read under A again.
        let found = SubmissionBundle.graphics(in: "\\graphicspath{{A/}}{\\graphicspath{{B/}}\\includegraphics{plot}}\\includegraphics{plot}")
        XCTAssertEqual(found.references, [
            .init(name: "plot", graphicsPath: .declared(["B/"])),
            .init(name: "plot", graphicsPath: .declared(["A/"])),
        ])
        XCTAssertEqual(found.graphicsPaths, [["A/"], ["B/"]])
        XCTAssertEqual(found.atEnd, .declared(["A/"]))
        // An environment and \begingroup are groups too; an escaped brace is not.
        for (open, close) in [("\\begin{figure}", "\\end{figure}"), ("\\begingroup ", "\\endgroup "), ("\\bgroup ", "\\egroup ")] {
            let text = open + "\\graphicspath{{B/}}\\includegraphics{x}" + close + "\\includegraphics{y}"
            XCTAssertEqual(SubmissionBundle.graphics(in: text).references.map(\.graphicsPath), [.declared(["B/"]), .inherited], open)
            XCTAssertEqual(SubmissionBundle.graphics(in: text).atEnd, .inherited, open)
        }
        XCTAssertEqual(SubmissionBundle.graphics(in: "\\{\\graphicspath{{B/}}\\}\\includegraphics{x}").references.map(\.graphicsPath),
                       [.declared(["B/"])])
        // A brace printed by \verb opens nothing.
        XCTAssertEqual(SubmissionBundle.graphics(in: "\\verb|{|\\graphicspath{{B/}}\\includegraphics{x}").atEnd, .declared(["B/"]))
        // A group this file did not open, or one left open, leaves the list unknown.
        XCTAssertEqual(SubmissionBundle.graphics(in: "\\graphicspath{{B/}}\\end{figure}\\includegraphics{x}").references.map(\.graphicsPath),
                       [.unknown])
        XCTAssertEqual(SubmissionBundle.graphics(in: "\\begin{figure}\\graphicspath{{B/}}").atEnd, .unknown)
    }

    func testFilesAMainReadsInheritTheListWhereItsBodyEnds() {
        // R5M-11: \end{document} closes the body's group, but the chapters
        // read in the body saw the body's list, as TeX does.
        let preamble = "\\documentclass{article}\n\\graphicspath{{A/}}\n"
        XCTAssertEqual(SubmissionBundle.graphics(in: preamble + "\\begin{document}\n\\graphicspath{{B/}}\n\\end{document}\n").atEnd,
                       .declared(["B/"]))
        XCTAssertEqual(SubmissionBundle.graphics(in: "\\begin{document}\\graphicspath{{B/}}\\end {document}").atEnd, .declared(["B/"]))
        // A chapter read after the body's list may set its own: unknown, never the preamble's A.
        XCTAssertEqual(SubmissionBundle.graphics(in: preamble + "\\begin{document}\\graphicspath{{B/}}\\input{ch}\\end{document}").atEnd,
                       .unknown)
        // A list inside a figure in the body still ends with the figure.
        XCTAssertEqual(SubmissionBundle.graphics(
            in: "\\begin{document}\\graphicspath{{B/}}\\begin{figure}\\graphicspath{{C/}}\\end{figure}\\end{document}").atEnd,
            .declared(["B/"]))
        // \endgroup and \end{documentation} are not the body's end.
        XCTAssertEqual(SubmissionBundle.graphics(in: "\\begin{documentation}\\graphicspath{{B/}}\\end{documentation}").atEnd, .inherited)
    }

    func testReferencesListTheFilesAConditionalInputTests() {
        // MAC-13: the paper reads chap.tex only when it exists, so it must ship.
        for newline in ["\n", "\r\n", "\r"] {
            let source = [
                "\\InputIfFileExists{chap.tex}{}{FALLBACK}", "\\IfFileExists {data.csv}{\\relax}{}",
                "\\IfFileExists{#1.cfg}{}{}", "\\InputIfFileExists{\\jobname.cfg}{}{}", "% \\InputIfFileExists{commented}{}{}",
                "\\verb|\\InputIfFileExists{printed}{}{}| \\lstinline{\\import{shown/}{code}}",
            ].joined(separator: newline)
            let found = SubmissionBundle.references(in: source)
            XCTAssertEqual(found.conditionals, ["chap.tex", "data.csv"])
            XCTAssertEqual(found.imports.map(\.name), [])
        }
    }

    func testASourceThatIsNotUTF8ShipsByteForByte() throws {
        // MAC-16: a Latin-1 chapter keeps its é in both export modes.
        let root = try fixture()
        let main = root.appendingPathComponent("main.tex")
        let legacy = root.appendingPathComponent("legacy.tex")
        let bytes = Data([0x63, 0x61, 0x66, 0xE9, 0x20, 0x25, 0x20, 0x6E, 0x0A]) // "café % n\n" in Latin-1
        try bytes.write(to: legacy)
        let files = [main, legacy]
        let unflattened = try SubmissionBundle.bundleEntries(root: root, main: main, files: files, flattened: nil, bbl: nil)
        XCTAssertEqual(unflattened.first { $0.path == "legacy.tex" }.map { self.bytes($0.content) }, bytes)
        XCTAssertEqual(unflattened.first { $0.path == "main.tex" }.map { self.bytes($0.content) }, Data(SubmissionBundle.stripComments(Self.main).utf8))
        // A flattener given the chapter would decode it: it is not run.
        XCTAssertNil(SubmissionBundle.flatten(root: root, main: main, files: files, bbl: nil,
                                              path: try fakeLatexpand("/bin/cat legacy.tex", in: root)))
        // Nor is an output that is not UTF-8 taken, though every source is.
        XCTAssertNil(SubmissionBundle.flatten(root: root, main: main, files: [main], bbl: nil,
                                              path: try fakeLatexpand("printf 'caf\\351\\n'", in: root)))
        XCTAssertEqual(SubmissionBundle.flatten(root: root, main: main, files: [main], bbl: nil,
                                                path: try fakeLatexpand("printf 'caf\\303\\251\\n'", in: root)), "café\n")
    }

    func testABBLIsStaleWhenAnySourceThePaperReadsIsNewer() throws {
        // MAC-29: a citation edited in an included .tikz or .dtx file.
        for name in ["fig.tikz", "doc.dtx", "part.inc"] {
            let root = try fixture()
            let fm = FileManager.default
            let main = root.appendingPathComponent("main.tex")
            let source = root.appendingPathComponent(name)
            let beside = root.appendingPathComponent("main.bbl")
            try "\\cite{two}\n".write(to: source, atomically: true, encoding: .utf8)
            let now = Date()
            try fm.setAttributes([.modificationDate: now.addingTimeInterval(-100)], ofItemAtPath: main.path)
            try fm.setAttributes([.modificationDate: now.addingTimeInterval(-60)], ofItemAtPath: beside.path)
            try fm.setAttributes([.modificationDate: now], ofItemAtPath: source.path)
            XCTAssertThrowsError(try SubmissionBundle.bblURL(main: main, root: root, files: [main, source], path: "/nonexistent"), name) {
                XCTAssertEqual(($0 as? SubmissionBundle.StaleBibliographyError)?.bbl, "main.bbl", name)
            }
            try fm.setAttributes([.modificationDate: now.addingTimeInterval(1)], ofItemAtPath: beside.path)
            XCTAssertEqual(try SubmissionBundle.bblURL(main: main, root: root, files: [main, source], path: "")?.path, beside.path, name)
        }
    }

    func testExportFailsAndKeepsThePreviousZipWhenARequiredSourceIsAbsent() throws {
        // MAC-14: the resolver lists a required chapter it did not find where
        // TeX looks first; reading it fails the export in both modes.
        let root = try fixture()
        let main = root.appendingPathComponent("main.tex")
        let zip = root.appendingPathComponent("out.zip")
        try "previous archive".write(to: zip, atomically: true, encoding: .utf8)
        try FileManager.default.setAttributes([.modificationDate: Date().addingTimeInterval(60)],
                                              ofItemAtPath: root.appendingPathComponent("main.bbl").path)
        let files = ["main.tex", "sections/intro.tex", "chap.tex"].map { root.appendingPathComponent($0) }
        for path in ["/nonexistent", try fakeLatexpand("echo flattened", in: root)] {
            XCTAssertThrowsError(try SubmissionBundle.export(
                root: root, main: main, files: files, missingFigures: [], destination: zip, path: path
            ), path) { XCTAssertEqual(($0 as? SubmissionBundle.UnreadableInputError)?.path, "chap.tex", path) }
            XCTAssertEqual(try String(contentsOf: zip, encoding: .utf8), "previous archive", path)
        }
    }

    /// R5M-01: what a build's recorder says TeX read, the gate for failing an export.
    func testRecordedInputsResolveAgainstTheirWorkingDirectory() throws {
        let root = try fixture()
        let other = root.deletingLastPathComponent()
        let fls = "PWD \(root.path)\r\nINPUT ./chap.tex\r\nINPUT parts/../lost.tex\nOUTPUT main.pdf\n"
            + "INPUT /usr/share/texmf/tex/latex/base/article.cls\nPWD \(other.path)\nINPUT  spaced name.tex\nINPUTX odd.tex\n"
        XCTAssertEqual(SubmissionBundle.recordedInputs(fls, root: root), [
            root.appendingPathComponent("chap.tex").standardizedFileURL.path, root.appendingPathComponent("lost.tex").standardizedFileURL.path,
            "/usr/share/texmf/tex/latex/base/article.cls", other.appendingPathComponent(" spaced name.tex").standardizedFileURL.path,
        ])
        XCTAssertEqual(SubmissionBundle.recordedInputs("", root: root), [])
    }

    // MARK: - Round-6 fixes

    func testStripCommentsPreservesExpandedInlineLiteralsAndCodeEnvironments() {
        let cases: [(String, String)] = [
            ("\\mintinline{c}{printf(\"%d\")} after % drop\n", "\\mintinline{c}{printf(\"%d\")} after %\n"),
            ("\\Verb|50% off| after % drop\n", "\\Verb|50% off| after %\n"),
            ("\\path|a%b| after % drop\n", "\\path|a%b| after %\n"),
            ("\\path[draw] (a) -- (b); % drop\n", "\\path[draw] (a) -- (b); %\n"),
            ("\\path (a) -- (b); % TODO drop\n", "\\path (a) -- (b); %\n"),
            ("\\nolinkurl{a%b} \\nolinkurl|c%d| % drop\n", "\\nolinkurl{a%b} \\nolinkurl|c%d| %\n"),
            ("\\doi{10.1/a%3Cb} after % drop\n", "\\doi{10.1/a%3Cb} after %\n"),
            ("\\verb a%b  after % drop\n", "\\verb a%b  after %\n"),
            ("\\begin{luacode*}\ns = string.format(\"%d\", 3)\n\\end{luacode*} % drop\n",
             "\\begin{luacode*}\ns = string.format(\"%d\", 3)\n\\end{luacode*} %\n"),
            ("\\begin{filecontents*}[overwrite]{rates.csv}\n10%,20%\n\\end{filecontents*}\n",
             "\\begin{filecontents*}[overwrite]{rates.csv}\n10%,20%\n\\end{filecontents*}\n"),
            ("\\begin{tcblisting}{}\na % b\n\\end{tcblisting}\n",
             "\\begin{tcblisting}{}\na % b\n\\end{tcblisting}\n"),
        ]
        for (input, expected) in cases {
            let stripped = SubmissionBundle.stripComments(input)
            XCTAssertEqual(stripped, expected, input)
            XCTAssertEqual(SubmissionBundle.stripComments(stripped), stripped, input)
        }
    }

    func testFlattenRefusesIncludeonlyAndDirectivesInsideLiteralSpans() throws {
        let root = try fixture()
        let main = root.appendingPathComponent("main.tex")
        let ch1 = root.appendingPathComponent("sections/intro.tex")
        let bin = try fakeLatexpand("echo flattened", in: root)

        try "\\documentclass{article}\n\\includeonly{sections/intro}\n\\begin{document}\n\\include{sections/intro}\n\\end{document}\n"
            .write(to: main, atomically: true, encoding: .utf8)
        XCTAssertNil(SubmissionBundle.flatten(root: root, main: main, files: [main, ch1], bbl: nil, path: bin))

        try "\\begin{verbatim}\n\\input{sections/intro}\n\\end{verbatim}\n\\input{sections/intro}\n"
            .write(to: main, atomically: true, encoding: .utf8)
        XCTAssertNil(SubmissionBundle.flatten(root: root, main: main, files: [main, ch1], bbl: nil, path: bin))

        try "Example: \\verb|\\input{sections/intro}|\n\\input{sections/intro}\n"
            .write(to: main, atomically: true, encoding: .utf8)
        XCTAssertNil(SubmissionBundle.flatten(root: root, main: main, files: [main, ch1], bbl: nil, path: bin))
    }

    func testFlattenStagesFinalNewlineStripsCommentedBibAndSkipsExpandBBLForBiblatex() throws {
        let root = try fixture()
        let main = root.appendingPathComponent("main.tex")
        let a = root.appendingPathComponent("a.tex")
        let bbl = root.appendingPathComponent("main.bbl")

        // R6M-48: included file without trailing newline is staged with a trailing newline.
        try "\\input{a}\n\nSecond paragraph.\n".write(to: main, atomically: true, encoding: .utf8)
        try "First paragraph.".write(to: a, atomically: true, encoding: .utf8)
        let catA = try fakeLatexpand("/bin/cat a.tex", in: root)
        XCTAssertEqual(SubmissionBundle.flatten(root: root, main: main, files: [main, a], bbl: nil, path: catA), "First paragraph.\n")

        // R6M-50: commented \bibliography is stripped before latexpand --expand-bbl sees it.
        try "\\documentclass{article}\n\\begin{document}\n%\\bibliography{sample-base}\n\\bibliography{refs}\n\\end{document}\n"
            .write(to: main, atomically: true, encoding: .utf8)
        let catMain = try fakeLatexpand("/bin/cat main.tex", in: root)
        let stagedMain = try XCTUnwrap(SubmissionBundle.flatten(root: root, main: main, files: [main], bbl: bbl, path: catMain))
        XCTAssertFalse(stagedMain.contains("sample-base"))
        XCTAssertTrue(stagedMain.contains("\\bibliography{refs}"))

        // R6BM-06: biblatex .bbl is not passed to --expand-bbl.
        try "\\documentclass{article}\n\\usepackage[backend=biber]{biblatex}\n\\bibliography{refs}\n\\begin{document}\n\\printbibliography\n\\end{document}\n"
            .write(to: main, atomically: true, encoding: .utf8)
        try "% $ biblatex auxiliary file $\n\\refsection{0}\n".write(to: bbl, atomically: true, encoding: .utf8)
        let echoArgs = try fakeLatexpand("printf '%s\\n' \"$*\"", in: root)
        let args = try XCTUnwrap(SubmissionBundle.flatten(root: root, main: main, files: [main], bbl: bbl, path: echoArgs))
        XCTAssertFalse(args.contains("--expand-bbl"), args)
    }

    func testExportFailsWhenResolvedInputLiesOutsideProjectRoot() throws {
        let root = try fixture()
        let main = root.appendingPathComponent("main.tex")
        let outside = root.deletingLastPathComponent().appendingPathComponent("outside.tex")
        let zip = root.appendingPathComponent("out.zip")
        XCTAssertThrowsError(try SubmissionBundle.export(
            root: root, main: main, files: [main, outside], missingFigures: [], destination: zip, path: "/nonexistent"
        )) { error in
            XCTAssertEqual((error as? SubmissionBundle.OutsideRootInputError)?.paths, ["../outside.tex"])
        }
    }

    func testHandEditedBBLIsPreservedAndRebuiltBBLDoesNotOverwriteProject() throws {
        let root = try fixture()
        let fm = FileManager.default
        let main = root.appendingPathComponent("main.tex")
        let bib = root.appendingPathComponent("refs.bib")
        let bbl = root.appendingPathComponent("main.bbl")
        let blg = root.appendingPathComponent("main.blg")
        let aux = root.appendingPathComponent("main.aux")
        try "\\begin{thebibliography}{1}\n\\bibitem{k} HAND-EDITED.\n\\end{thebibliography}\n".write(to: bbl, atomically: true, encoding: .utf8)
        try "This is BibTeX, Version 0.99d\n".write(to: blg, atomically: true, encoding: .utf8)
        try "\\citation{k}\n\\gdef\\@abspage@last{1}\n".write(to: aux, atomically: true, encoding: .utf8)
        let bin = root.appendingPathComponent("bin")
        try fm.createDirectory(at: bin, withIntermediateDirectories: true)
        let bibtex = bin.appendingPathComponent("bibtex")
        try "#!/bin/sh\nprintf '%s\\n' 'REBUILT' > \"$1.bbl\"\n".write(to: bibtex, atomically: true, encoding: .utf8)
        try fm.setAttributes([.posixPermissions: 0o755], ofItemAtPath: bibtex.path)

        let now = Date()
        try fm.setAttributes([.modificationDate: now.addingTimeInterval(-40)], ofItemAtPath: bib.path)
        try fm.setAttributes([.modificationDate: now.addingTimeInterval(-30)], ofItemAtPath: blg.path)
        try fm.setAttributes([.modificationDate: now.addingTimeInterval(-20)], ofItemAtPath: bbl.path)
        try fm.setAttributes([.modificationDate: now.addingTimeInterval(-10)], ofItemAtPath: main.path)
        try fm.setAttributes([.modificationDate: now], ofItemAtPath: aux.path)

        let kept = try SubmissionBundle.bblURL(main: main, root: root, files: [main, bib], path: bin.path)
        XCTAssertEqual(kept?.path, bbl.path)
        XCTAssertTrue(try String(contentsOf: bbl, encoding: .utf8).contains("HAND-EDITED"))

        try fm.setAttributes([.modificationDate: now.addingTimeInterval(5)], ofItemAtPath: bib.path)
        let staged = try XCTUnwrap(try SubmissionBundle.bblURL(main: main, root: root, files: [main, bib], path: bin.path))
        XCTAssertNotEqual(staged.path, bbl.path)
        XCTAssertEqual(try String(contentsOf: staged, encoding: .utf8), "REBUILT\n")
        XCTAssertTrue(try String(contentsOf: bbl, encoding: .utf8).contains("HAND-EDITED"))
        try? fm.removeItem(at: staged.deletingLastPathComponent())
    }

    func testRecordedProjectInputsExtractsInRootInputsAndReportsMissing() throws {
        let root = try fixture()
        let py = root.appendingPathComponent("code/a.py")
        try FileManager.default.createDirectory(at: py.deletingLastPathComponent(), withIntermediateDirectories: true)
        try "print(1)\n".write(to: py, atomically: true, encoding: .utf8)
        let fls = """
        PWD \(root.path)
        INPUT ./main.tex
        INPUT ./code/a.py
        INPUT ./missing.pdf
        INPUT ./main.aux
        OUTPUT ./main.aux
        OUTPUT ./main.pdf
        INPUT /usr/share/texlive/article.cls
        """
        let result = SubmissionBundle.recordedProjectInputs(fls, root: root)
        XCTAssertEqual(result.inputs.map(\.lastPathComponent).sorted(), ["a.py", "main.tex"])
        XCTAssertEqual(result.missing.map(\.lastPathComponent), ["missing.pdf"])
    }

    // MARK: - Round-11 fixes

    /// R11M-05: only the newest recorder counts, and none older than a
    /// source: it may name a file the paper no longer reads.
    func testTheNewestRecorderCountsUnlessASourceChangedSince() throws {
        let root = try fixture()
        let final = root.appendingPathComponent("main.fls"), live = root.appendingPathComponent(".pitex-live/main/main.fls")
        let main = root.appendingPathComponent("main.tex")
        try FileManager.default.createDirectory(at: live.deletingLastPathComponent(), withIntermediateDirectories: true)
        for (url, age) in [(main, 300.0), (live, 200.0), (final, 100.0)] {
            try "x\n".write(to: url, atomically: true, encoding: .utf8)
            try FileManager.default.setAttributes([.modificationDate: Date(timeIntervalSinceNow: -age)], ofItemAtPath: url.path)
        }
        XCTAssertEqual(SubmissionBundle.newestRecorder([final, live], sources: [main]).recorder, final)
        XCTAssertEqual(SubmissionBundle.newestRecorder([live, final], sources: [main]).state, .used)
        try FileManager.default.setAttributes([.modificationDate: Date(timeIntervalSinceNow: -50)], ofItemAtPath: main.path)
        let stale = SubmissionBundle.newestRecorder([final, live], sources: [main])
        XCTAssertNil(stale.recorder)
        XCTAssertEqual(stale.state, .stale)
        let none = SubmissionBundle.newestRecorder([root.appendingPathComponent("gone.fls")], sources: [main])
        XCTAssertNil(none.recorder)
        XCTAssertEqual(none.state, .absent)
    }

    /// R11M-08: an SSH build's recorder names the device's folder; its paths
    /// move onto the project, and nothing outside the project is taken.
    func testARecorderFromTheBuildDeviceMovesOntoTheProject() throws {
        let root = try fixture()
        let device = "/pitex-no-such-device/home/me/paper"
        let fls = """
        PWD \(device)
        INPUT ./main.tex
        INPUT sections/intro.tex
        INPUT \(device)/figs/plot.pdf
        INPUT \(device)/../elsewhere.tex
        INPUT /usr/share/texlive/article.cls
        OUTPUT \(device)/main.aux
        INPUT \(device)/main.aux
        """
        let result = SubmissionBundle.recordedProjectInputs(fls, root: root)
        let prefix = root.resolvingSymlinksInPath().path + "/"
        XCTAssertEqual(result.inputs.map { String($0.path.dropFirst(prefix.count)) }.sorted(), ["figs/plot.pdf", "main.tex", "sections/intro.tex"])
        XCTAssertEqual(result.missing, [])
        XCTAssertTrue(SubmissionBundle.recordedInputs(fls, root: root).contains(root.appendingPathComponent("figs/plot.pdf").standardizedFileURL.path))
    }

    /// R11M-08: figures behind an overlay, pages, overpic and braced or
    /// quoted names, listings, glossary and data files are named.
    func testTheTextNamesEveryFileTheBuildReads() {
        let figures = SubmissionBundle.graphics(in: """
        \\includegraphics<2->[width=1cm]{plot}
        \\includepdf[pages=-]{appendix}
        \\begin{overpic}[width=5cm]{base}\\end{overpic}
        \\includegraphics{{fig.v1}.png}
        \\includegraphics{"my fig"}
        """).references.map(\.name)
        XCTAssertEqual(figures, ["plot", "appendix", "base", "{fig.v1}.png", "\"my fig\""])
        let found = SubmissionBundle.references(in: """
        \\lstinputlisting[language=Python]{code/a.py}
        \\verbatiminput{notes.txt}
        \\VerbatimInput{raw}
        \\inputminted[linenos]{python}{script.py}
        \\loadglsentries[main]{terms}
        \\pgfplotstabletypeset[col sep=comma]{data.csv}
        \\csvautotabular{table.csv}
        % \\lstinputlisting{commented.py}
        """)
        XCTAssertEqual(found.listings, ["code/a.py", "notes.txt", "raw", "script.py"])
        XCTAssertEqual(found.glossaries, ["terms"])
        XCTAssertEqual(found.data, ["data.csv", "table.csv"])
    }

    /// R11M-06: a `.tex` file the paper prints as a listing ships as its
    /// exact bytes, whether or not the paper was flattened.
    func testAListingShipsAsWrittenFlattenedOrNot() throws {
        let root = try fixture()
        let main = root.appendingPathComponent("main.tex")
        try "\\documentclass{article}\n\\usepackage{listings}\n\\begin{document}\n\\input{body}\n\\lstinputlisting{pitexdemo.tex}\n\\end{document}\n"
            .write(to: main, atomically: true, encoding: .utf8)
        try "Body % note\n".write(to: root.appendingPathComponent("body.tex"), atomically: true, encoding: .utf8)
        let demo = "x = 1 % keep this comment\n% whole line kept\n"
        try demo.write(to: root.appendingPathComponent("pitexdemo.tex"), atomically: true, encoding: .utf8)
        let files = ["main.tex", "body.tex", "pitexdemo.tex"].map { root.appendingPathComponent($0) }
        let listings = [root.appendingPathComponent("pitexdemo.tex")]
        let unflattened = entries(try SubmissionBundle.bundleEntries(root: root, main: main, files: files, flattened: nil, bbl: nil, listings: listings))
        XCTAssertEqual(unflattened["pitexdemo.tex"], demo)
        XCTAssertEqual(unflattened["body.tex"], "Body %\n")
        // latexpand inlines `\input` and leaves `\lstinputlisting` as it is.
        let path = try fakeLatexpand("/usr/bin/sed 's/\\\\input{body}/Body/' main.tex", in: root)
        let flattened = try XCTUnwrap(SubmissionBundle.flatten(root: root, main: main, files: files, bbl: nil, path: path))
        let bundled = entries(try SubmissionBundle.bundleEntries(root: root, main: main, files: files, flattened: flattened, bbl: nil, listings: listings))
        XCTAssertEqual(bundled.keys.sorted(), ["main.tex", "pitexdemo.tex"])
        XCTAssertEqual(bundled["pitexdemo.tex"], demo)
        // A paper that prints its own source: the flattened main ships, since `body.tex` is only in it.
        let itselfFiles = [main, root.appendingPathComponent("body.tex")]
        let itself = entries(try SubmissionBundle.bundleEntries(root: root, main: main, files: itselfFiles, flattened: flattened, bbl: nil, listings: [main]))
        XCTAssertEqual(itself, ["main.tex": SubmissionBundle.stripComments(flattened)])
    }

    /// R11M-07: listing environments the project declares keep their `%`
    /// lines in every file, and a `\url` argument keeps its `%` on the next line.
    func testDeclaredListingEnvironmentsAndMultilineURLsKeepTheirPercentLines() throws {
        XCTAssertEqual(SubmissionBundle.stripComments("See \\url{https://example.org/\nabc%20def} % note\n% gone\n"),
                       "See \\url{https://example.org/\nabc%20def} %\n")
        XCTAssertEqual(SubmissionBundle.stripComments("\\href{https://x.org/{a}\n%20b}{link} % note\n"),
                       "\\href{https://x.org/{a}\n%20b}{link} %\n")
        let root = try fixture()
        let main = root.appendingPathComponent("main.tex")
        try """
        \\documentclass{article}
        \\usepackage{listings,minted,fancyvrb}
        \\lstnewenvironment{matlab}{}{}
        \\newminted{python}{}
        \\newminted[pybox]{python}{}
        \\DefineVerbatimEnvironment{code}{Verbatim}{}
        \\begin{document}
        \\input{chapter}
        \\end{document}

        """.write(to: main, atomically: true, encoding: .utf8)
        try "\\newtcblisting[auto counter]{box}{}\n".write(to: root.appendingPathComponent("localpkg.sty"), atomically: true, encoding: .utf8)
        let bodies = ["matlab", "pythoncode", "pythoncode*", "pybox", "code", "box"].map {
            "\\begin{\($0)}\n% normalise the rows\nx = 1; % note\n\\end{\($0)}\n"
        }.joined()
        try (bodies + "% private\n").write(to: root.appendingPathComponent("chapter.tex"), atomically: true, encoding: .utf8)
        let files = ["main.tex", "chapter.tex", "localpkg.sty"].map { root.appendingPathComponent($0) }
        let result = entries(try SubmissionBundle.bundleEntries(root: root, main: main, files: files, flattened: nil, bbl: nil))
        XCTAssertEqual(result["chapter.tex"], bodies)
        let flattened = entries(try SubmissionBundle.bundleEntries(root: root, main: main, files: files, flattened: bodies, bbl: nil))
        XCTAssertEqual(flattened["main.tex"], bodies)
    }

    // MARK: - Round-12 fixes

    /// Writes `files` in order into a fresh project.
    private func project(_ files: [(String, String)]) throws -> URL {
        let root = FileManager.default.temporaryDirectory
            .appendingPathComponent("pitex-submission-\(UUID().uuidString)", isDirectory: true).resolvingSymlinksInPath()
        addTeardownBlock { try? FileManager.default.removeItem(at: root) }
        for (path, text) in files {
            let url = root.appendingPathComponent(path)
            try FileManager.default.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
            try text.write(to: url, atomically: true, encoding: .utf8)
        }
        return root
    }

    /// R12M-05: what BibTeX, makeindex and makeglossaries wrote and the build
    /// read ships beside `main`, also when a live build left it in its own
    /// folder; what TeX itself wrote stays out, and the paper's own `.bbl`
    /// keeps its own rules.
    func testWhatTheBuildReadFromBibTeXAndMakeindexShipsBesideMain() throws {
        for (paper, output) in [("", ""), ("paper/", "paper/"), ("", ".pitex-live/main/"), ("paper/", ".pitex-live/paper/main/")] {
            let tools = ["s.bbl", "main.ind", "main.gls", "main.acr", "main.nls"]
            let read = tools + ["main.bbl", "main.aux", "main.toc", "main.out", "main.idx"]
            let root = try project([(paper + "main.tex", "Text\n"), (paper + "refs.bib", "@misc{a}\n"), ("other/main.ind", "not read")]
                + read.map { (output + $0, $0 + "\n") })
            let built = output.isEmpty ? root : root.appendingPathComponent(output)
            let folder = paper.isEmpty ? root : root.appendingPathComponent(paper), main = folder.appendingPathComponent("main.tex")
            let fls = "PWD \(folder.path)\nINPUT ./main.tex\n" + read.map { "INPUT \(built.appendingPathComponent($0).path)\n" }.joined()
                + ["main.aux", "main.toc", "main.out", "main.idx"].map { "OUTPUT \(built.appendingPathComponent($0).path)\n" }.joined()
            let recorded = SubmissionBundle.recordedProjectInputs(fls, root: folder, recorder: built.appendingPathComponent("main.fls"))
            XCTAssertEqual(recorded.inputs.map(\.lastPathComponent).sorted(), (tools + ["main.tex"]).sorted(), output)
            let files = recorded.inputs + [folder.appendingPathComponent("refs.bib")]
            // makeindex runs after BibTeX: its output does not make the `.bbl` old.
            try FileManager.default.setAttributes([.modificationDate: Date(timeIntervalSinceNow: 60)],
                                                  ofItemAtPath: built.appendingPathComponent("main.ind").path)
            let bbl = try SubmissionBundle.bblURL(main: main, root: root, files: files, path: "/nonexistent")
            XCTAssertEqual(bbl?.path, built.appendingPathComponent("main.bbl").path)
            let bundle = entries(try SubmissionBundle.bundleEntries(root: root, main: main, files: files, flattened: nil, bbl: bbl))
            XCTAssertEqual(bundle.keys.sorted(), (tools + ["main.bbl", "main.tex", "refs.bib"]).sorted(), "main in \(paper), built in \(output)")
            XCTAssertEqual(bundle["s.bbl"], "s.bbl\n")
        }
    }

    /// R12M-05: multibib counts the entries of the main bibliography in
    /// `\bibliography`, so it stays a command; chapterbib reads a chapter's
    /// `.bbl` by the name of the file `\include` runs, so the chapters stay.
    func testFlatteningKeepsTheCommandsASecondBibliographyNeeds() throws {
        let list = "\\begin{thebibliography}{1}\n\\bibitem{a} A.\n\\end{thebibliography}\n"
        let root = try project([("main.tex", "\\bibliography{refs}\n\\include{c1}\n"), ("c1.tex", "One\n"), ("main.bbl", list), ("s.bbl", list), ("c1.bbl", list)])
        let main = root.appendingPathComponent("main.tex"), chapter = root.appendingPathComponent("c1.tex")
        let path = try fakeLatexpand("printf '%s\\n' \"$*\"", in: root)
        func flatten(_ others: [String]) -> String? {
            SubmissionBundle.flatten(root: root, main: main, files: [main, chapter] + others.map { root.appendingPathComponent($0) },
                                     bbl: root.appendingPathComponent("main.bbl"), path: path)
        }
        XCTAssertTrue(flatten([])?.contains("--expand-bbl") == true)
        XCTAssertEqual(flatten(["s.bbl"]), "--keep-comments -- main.tex\n")
        XCTAssertNil(flatten(["c1.bbl"]))
        // R12M-06: BibTeX puts an address on the line after its `\href`, where a `%` would look like a comment.
        try list.replacingOccurrences(of: " A.", with: " \\href\n  {http://x.y/a%20b} {A}.")
            .write(to: root.appendingPathComponent("main.bbl"), atomically: true, encoding: .utf8)
        XCTAssertEqual(flatten([]), "--keep-comments -- main.tex\n")
        try list.replacingOccurrences(of: " A.", with: " 5\\% A.%\n%Type = Misc").write(to: root.appendingPathComponent("main.bbl"), atomically: true, encoding: .utf8)
        XCTAssertTrue(flatten([])?.contains("--expand-bbl") == true)
    }

    /// R12M-05 / R14M-25: a chapter's bibliography is out of date whenever a
    /// relevant `.bib`/`.bst` changed after that `.bbl` itself was written, even
    /// if a later TeX run updated `main.fls` or `main.fdb_latexmk` without
    /// rerunning BibTeX. One that the build read and that is not here (an SSH
    /// live build) is reported.
    func testAnOutdatedOrAbsentSecondBibliographyIsNamed() throws {
        let root = try project([("main.tex", ""), ("refs.bib", ""), ("c1.bbl", ""), ("main.fls", ""), ("main.fdb_latexmk", ""), ("main.ind", "")])
        let recorder = root.appendingPathComponent("main.fls"), chapter = root.appendingPathComponent("c1.bbl")
        let files = ["main.tex", "refs.bib", "c1.bbl", "main.ind"].map { root.appendingPathComponent($0) }
        let gone = ["s.bbl", "notes.tex"].map { root.appendingPathComponent($0) }
        for (bibliography, build, latexmk, outdated) in [
            (400.0, 300.0, 300.0, [chapter]),
            (100.0, 300.0, 300.0, []),
            (400.0, 100.0, 300.0, [chapter]),
            (400.0, 300.0, 100.0, [chapter]),
        ] {
            for (name, age) in [("c1.bbl", bibliography), ("main.fls", build), ("main.fdb_latexmk", latexmk), ("refs.bib", 200), ("main.ind", 400)] {
                try FileManager.default.setAttributes([.modificationDate: Date(timeIntervalSinceNow: -age)], ofItemAtPath: root.appendingPathComponent(name).path)
            }
            let found = SubmissionBundle.unusableToolOutputs((Array(files.dropFirst(2)), gone), recorder: recorder, files: files)
            XCTAssertEqual(found.outdated, outdated, "\(bibliography) \(build) \(latexmk)")
            XCTAssertEqual(found.absent, [gone[0]])
        }
    }

    /// (declaration, whether a `%` may print after it) — the same table as
    /// submission_bundle.rs.
    private let percentDeclarations: [(String, Bool)] = [
        ("\\MakeShortVerb{\\|}", true),
        ("\\DeleteShortVerb\\|", true),
        ("\\DefineShortVerb[fontsize=\\small]{\\|}", true),
        ("\\lstMakeShortInline[columns=fixed]|", true),
        ("\\newmintinline{python}{}", true),
        ("\\newverbcommand{\\code}{}{}", true),
        ("\\newenvironment{code}{\\verbatim}{\\endverbatim}", true),
        ("\\newenvironment{code}{\\small\\alltt}{\\endalltt}", true),
        ("\\newenvironment{code}{\\VerbatimEnvironment\\begin{Verbatim}}{\\end{Verbatim}}", true),
        ("\\AtBeginDocument{\\catcode`\\%=12 }", true),
        ("\\catcode 37=12", true),
        ("\\catcode\"25 12", true),
        ("\\catcode037=12", true),
        ("\\catcode + '00045=12", true),
        ("\\catcode\"0025=12", true),
        ("\\catcode\\percentCode=12", true),
        ("\\catcode038=12", false),
        ("\\catcode'046=12", false),
        ("\\catcode\"026=12", false),
        // R14M-21: expl3/LuaTeX catcode primitives and split/macro-tailed \catcode literals.
        ("\\ExplSyntaxOn\\char_set_catcode_other:N \\%\\ExplSyntaxOff", true),
        ("\\ExplSyntaxOn\\char_set_catcode_other:n {37}\\ExplSyntaxOff", true),
        ("\\ExplSyntaxOn\\char_set_catcode:nn {37}{12}\\ExplSyntaxOff", true),
        ("\\cctab_begin:N \\c_other_cctab", true),
        ("\\catcodetable 1", true),
        ("\\catcode3%\n7=12", true),
        ("\\def\\seven{7}\\catcode3\\seven=12", true),
        ("\\catcode'4%\n5=12", true),
        ("\\catcode\"2%\n5=12", true),
        ("\\catcode'4\\five=12", true),
        ("\\catcode\"2\\five=12", true),
        ("% \\char_set_catcode_other:N \\%", false),
        ("\\verb|\\char_set_catcode_other:n {37}|", false),
        ("\\begin{verbatim}\n\\cctab_begin:N \\c_other_cctab\n\\end{verbatim}", false),
        ("\\@makeother\\%", true),
        ("\\def\\code{\\begingroup\\let\\do\\@makeother\\dospecials\\codeaux}", true),
        ("\\NewDocumentCommand{\\code}{O{x} v}{\\texttt{#2}}", true),
        ("\\DeclareTotalTCBox{\\code}{ s v }{}{#2}", true),
        ("% \\MakeShortVerb{\\|}", false),
        ("\\verb|\\MakeShortVerb|", false),
        ("\\begin{verbatim}\n\\MakeShortVerb{\\|}\n\\end{verbatim}", false),
        ("\\makeatletter\\renewcommand\\verbatim@font{\\small\\ttfamily}\\makeatother", false),
        ("\\NewDocumentCommand{\\code}{O{v} m}{value #2}", false),
        ("\\newcommand{\\cover}{\\catcode`\\@=11 \\verbatiminput{x}}", false),
    ]

    /// R12M-06: with a command in any file of the paper that lets a `%`
    /// print, every source ships byte for byte and none is flattened;
    /// without one, comments still go.
    func testNoCommentIsStrippedWhenAPercentMayPrint() throws {
        let sources = [
            "main.tex": "\\documentclass{article} % note\n\\usepackage{pitexdefs}\n\\input{defs}\n\\begin{document}\n\\input{ch}\n\\end{document}\n",
            "ch.tex": "Type |50 % done| and more. % note\n% whole line\n", "pitexdefs.sty": "\n", "defs.tex": "\n",
        ]
        for (declaration, prints) in percentDeclarations {
            for holder in ["pitexdefs.sty", "defs.tex"] {
                let sources = sources.merging([holder: declaration + "\n"], uniquingKeysWith: { $1 })
                let root = try project(sources.map { ($0.key, $0.value) })
                let main = root.appendingPathComponent("main.tex")
                let files = sources.keys.map { root.appendingPathComponent($0) }
                let flattened = SubmissionBundle.flatten(root: root, main: main, files: files, bbl: nil, path: try fakeLatexpand("echo Flat", in: root))
                XCTAssertEqual(flattened, prints ? nil : "Flat\n", "\(declaration) in \(holder)")
                let bundle = entries(try SubmissionBundle.bundleEntries(root: root, main: main, files: files, flattened: nil, bbl: nil))
                if prints {
                    XCTAssertEqual(bundle, sources, "\(declaration) in \(holder)")
                } else {
                    XCTAssertEqual(bundle["ch.tex"], "Type |50 %\n", "\(declaration) in \(holder)")
                }
            }
        }
        // A REVTeX bibliography changes catcodes for its own addresses only, and a Matplotlib figure inside each label.
        for (name, text) in [("list.bbl", "\\def\\x{\\catcode`\\%12\\relax}\n"), ("plot.pgf", "{\\catcode`\\%=\\active\\def%{\\%}50\\%}%\n")] {
            let root = try project([("main.tex", "Text % note\n\\input{\(name)}\n"), (name, text)])
            let main = root.appendingPathComponent("main.tex")
            let bundle = entries(try SubmissionBundle.bundleEntries(
                root: root, main: main, files: [main, root.appendingPathComponent(name)], flattened: nil, bbl: nil))
            XCTAssertEqual(bundle, ["main.tex": "Text %\n\\input{\(name)}\n", name: text])
        }
    }

    /// R12M-06: a copy of a style TeX's own tree has (algorithm2e, revtex)
    /// changes catcodes for its own use and keeps no comment in the bundle.
    func testACopyOfAPublicStyleDoesNotStopCommentStripping() throws {
        let root = try project([("main.tex", "Text % note\n"), ("public.sty", "\\def\\x{\\let\\do\\@makeother\\dospecials}\n"),
                                ("bin/kpsewhich", "#!/bin/sh\nfor name; do :; done\n[ \"$name\" = public.sty ]\n")])
        let tool = root.appendingPathComponent("bin/kpsewhich")
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: tool.path)
        let main = root.appendingPathComponent("main.tex"), files = [main, root.appendingPathComponent("public.sty")]
        func text(path: String) throws -> String? {
            entries(try SubmissionBundle.bundleEntries(root: root, main: main, files: files, flattened: nil, bbl: nil, path: path))["main.tex"]
        }
        XCTAssertEqual(try text(path: tool.deletingLastPathComponent().path), "Text %\n")
        XCTAssertEqual(try text(path: "/nonexistent"), "Text % note\n", "a style TeX does not know may be the paper's own")
    }

    /// R12M-24: the device's folder may exist on this Mac too; an SSH
    /// project's recorder still names the device's.
    func testARecorderFromTheDeviceMovesOntoTheProjectWhenItsFolderExistsHere() throws {
        let root = try fixture()
        let device = try project([("main.tex", "The other Mac's file\n"), ("sections/intro.tex", "x\n")])
        let fls = "PWD \(device.path)\nINPUT ./main.tex\nINPUT sections/intro.tex\nINPUT \(device.path)/figs/plot.pdf\nINPUT /usr/share/texlive/article.cls\n"
        let result = SubmissionBundle.recordedProjectInputs(fls, root: root, onDevice: true)
        let prefix = root.resolvingSymlinksInPath().path + "/"
        XCTAssertEqual(result.inputs.map { String($0.path.dropFirst(prefix.count)) }.sorted(), ["figs/plot.pdf", "main.tex", "sections/intro.tex"])
        XCTAssertTrue(SubmissionBundle.recordedInputs(fls, root: root, onDevice: true).contains(root.appendingPathComponent("main.tex").standardizedFileURL.path))
        // R21D-05: without a device it is a copy of a project that was built, whose original is still here.
        XCTAssertEqual(SubmissionBundle.recordedProjectInputs(fls, root: root).inputs, result.inputs)
    }

    /// R21D-05: a file outside the project that the paper reads by a relative path cannot ship, so the export
    /// must name it, also for a copy, an SSH project and a live build. TeX's own files have whole paths.
    func testARecorderTellsWhichOfThePapersFilesLieOutsideTheProject() throws {
        let base = try project([("orig/paper/main.tex", ""), ("orig/common/x.tex", ""), ("copy/main.tex", "")])
        let paper = base.appendingPathComponent("orig/paper"), copy = base.appendingPathComponent("copy")
        func outside(_ pwd: String, root: URL, main: URL? = nil, recorder: String = "main.fls", onDevice: Bool = false) -> [String] {
            let fls = "PWD \(pwd)\nINPUT /usr/share/texlive/article.cls\nINPUT main.tex\nOUTPUT main.pdf\nINPUT ../common/x.tex\nINPUT ./../common/x.tex\n"
                + "INPUT ../common/x.aux\nOUTPUT ../made.tex\nINPUT ../made.tex\nINPUT ../build/main.bbl\nINPUT ./gone.tex\nINPUT ../../plot.pdf\n"
            return SubmissionBundle.recordedOutsideInputs(
                fls, root: root, workingDirectory: main, recorder: (main ?? root).appendingPathComponent(recorder), onDevice: onDevice
            ).map(\.name)
        }
        let both = ["../common/x.tex", "../../plot.pdf"]
        XCTAssertEqual(outside(paper.path, root: paper), both)
        XCTAssertEqual(outside(paper.path, root: paper, recorder: ".pitex-live/main/main.fls"), both)
        XCTAssertEqual(outside(paper.path, root: copy), both, "a copy without the shared folder")
        XCTAssertEqual(outside("/pitex-no-such-device/paper", root: copy, onDevice: true), both)
        XCTAssertEqual(outside(paper.path, root: base.appendingPathComponent("orig"), main: paper), ["../../plot.pdf"], "the shared folder is in the project")
    }

    /// R12M-25: the data files and figures pgfplots and datatool read are
    /// named by the text; a table that holds its data names no file. The same
    /// table as submission_bundle.rs.
    func testTheTextNamesWhatPgfplotsAndDatatoolRead() {
        let cases: [(String, data: [String], figures: [String])] = [
            ("\\addplot table {data/x.dat};", ["data/x.dat"], []),
            ("\\addplot+[mark=none] table [x=x, y expr={\\thisrow{y}*2}]\n  {data/x.dat};", ["data/x.dat"], []),
            ("\\addplot +[red] plot[mark=none] table[row sep=newline] from {data/x.dat};", ["data/x.dat"], []),
            ("\\addplot3[nodes near coords={[yshift=1pt]\\pgfplotspointmeta}, % c\n  surf] file[skip first] {data/x.dat};", ["data/x.dat"], []),
            ("\\addplot graphics [xmin=0,xmax=1] {figs/bg};", [], ["figs/bg"]),
            ("\\addplot3+[red] graphics {figs/bg.pdf};", [], ["figs/bg.pdf"]),
            ("\\DTLloaddb[noheader,keys={a,b}]{d}{data/x.dat}", ["data/x.dat"], []),
            ("\\DTLloadrawdb{d}{data/x.dat}", ["data/x.dat"], []),
            ("\\addplot table {\nx y\n0 0\n1 1\n};", [], []),
            ("\\addplot table[row sep=\\\\] {x y\\\\ 0 0\\\\};", [], []),
            ("\\addplot table[x=a] {\\loaded};\\addplot coordinates {(0,0) (1,1)};\\addplot {x^2};", [], []),
        ]
        for (body, data, figures) in cases {
            XCTAssertEqual(SubmissionBundle.references(in: body).data, data, body)
            XCTAssertEqual(SubmissionBundle.graphics(in: body).references.map(\.name), figures, body)
        }
    }

    func testGraphicFilesSearchPrefixesWinOverRootFallback() {
        let found = SubmissionBundle.graphicFiles("plot", mainDirectory: "", graphicsPaths: [[]], searchPrefixes: ["ch1/"]) {
            ["plot.pdf", "ch1/plot.pdf"].contains($0)
        }
        XCTAssertEqual(found, ["ch1/plot.pdf"])
    }

    // MARK: - Round-14 fixes

    /// R14M-05: editing any recorded project source (.tex/.sty/.cls/.def/.cfg)
    /// invalidates the recorder even if static discovery never reached it.
    func testHasNewerRecordedSourceDetectsEditedMacroIncludedSources() throws {
        let root = try project([
            ("main.tex", "\\documentclass{article}\n"),
            ("sections/intro.tex", "Intro\n"),
            ("local.sty", "\\ProvidesPackage{local}\n"),
            ("paper.cls", "\\ProvidesClass{paper}\n"),
            ("macros.def", "\\def\\x{1}\n"),
            ("opts.cfg", "\\relax\n"),
            ("figs/plot.pdf", "%PDF-1.4\n"),
            ("main.fls", "PWD .\n"),
        ])
        let fm = FileManager.default
        let fls = root.appendingPathComponent("main.fls")
        let sourceNames = ["sections/intro.tex", "local.sty", "paper.cls", "macros.def", "opts.cfg"]
        let fig = root.appendingPathComponent("figs/plot.pdf")
        let allInputs = (sourceNames + ["main.tex", "figs/plot.pdf"]).map { root.appendingPathComponent($0) }
        func resetAges() throws {
            for url in allInputs {
                try fm.setAttributes([.modificationDate: Date(timeIntervalSinceNow: -200)], ofItemAtPath: url.path)
            }
            try fm.setAttributes([.modificationDate: Date(timeIntervalSinceNow: -100)], ofItemAtPath: fls.path)
        }
        try resetAges()
        XCTAssertFalse(SubmissionBundle.hasNewerRecordedSource(allInputs, than: fls))

        // A newer non-source figure alone does not invalidate the recorder.
        try fm.setAttributes([.modificationDate: Date(timeIntervalSinceNow: -10)], ofItemAtPath: fig.path)
        XCTAssertFalse(SubmissionBundle.hasNewerRecordedSource(allInputs, than: fls))

        for name in sourceNames {
            try resetAges()
            try fm.setAttributes([.modificationDate: Date(timeIntervalSinceNow: -10)], ofItemAtPath: root.appendingPathComponent(name).path)
            XCTAssertTrue(SubmissionBundle.hasNewerRecordedSource(allInputs, than: fls), name)
        }

        // A symlinked recorded source whose target was modified also marks it stale.
        try resetAges()
        let link = root.appendingPathComponent("linked-intro.tex")
        try fm.createSymbolicLink(atPath: link.path, withDestinationPath: "sections/intro.tex")
        try fm.setAttributes([.modificationDate: Date(timeIntervalSinceNow: -10)], ofItemAtPath: root.appendingPathComponent("sections/intro.tex").path)
        XCTAssertTrue(SubmissionBundle.hasNewerRecordedSource([link], than: fls))
    }

    /// R14M-18: a Biber `.bbl` ships only when its `.bcf` is complete, matches
    /// every `\refsection`/`\entry` pair, has no `*` wildcard, and covers every
    /// `\abx@aux@cite` — even when the `.bbl` itself is newer than every source.
    func testBiberBBLValidatesBCFAndAuxCitationsEvenWhenFresh() throws {
        let root = try project([
            ("main.tex", "\\documentclass{article}\n\\usepackage[backend=biber]{biblatex}\n\\addbibresource{refs.bib}\n\\begin{document}\\cite{b}\\printbibliography\\end{document}\n"),
            ("refs.bib", "@book{a,title={A}}\n@book{b,title={B}}\n"),
            ("main.blg", "INFO - This is Biber 2.19\n"),
        ])
        let fm = FileManager.default
        let main = root.appendingPathComponent("main.tex")
        let bib = root.appendingPathComponent("refs.bib")
        let bbl = root.appendingPathComponent("main.bbl")
        let blg = root.appendingPathComponent("main.blg")
        let aux = root.appendingPathComponent("main.aux")
        let bcf = root.appendingPathComponent("main.bcf")

        let bin = root.appendingPathComponent("bin")
        try fm.createDirectory(at: bin, withIntermediateDirectories: true)
        let fakeBiber = bin.appendingPathComponent("biber")
        try "#!/bin/sh\nprintf 'REBUILT_BIBER\\n' > \"$1.bbl\"\n".write(to: fakeBiber, atomically: true, encoding: .utf8)
        try fm.setAttributes([.posixPermissions: 0o755], ofItemAtPath: fakeBiber.path)

        func writeBiber(bcfText: String, auxText: String, bblText: String, freshBBL: Bool) throws {
            try bcfText.write(to: bcf, atomically: true, encoding: .utf8)
            try auxText.write(to: aux, atomically: true, encoding: .utf8)
            try bblText.write(to: bbl, atomically: true, encoding: .utf8)
            let now = Date()
            try fm.setAttributes([.modificationDate: now.addingTimeInterval(-60)], ofItemAtPath: bib.path)
            try fm.setAttributes([.modificationDate: now.addingTimeInterval(-50)], ofItemAtPath: blg.path)
            try fm.setAttributes([.modificationDate: now.addingTimeInterval(-40)], ofItemAtPath: main.path)
            try fm.setAttributes([.modificationDate: now.addingTimeInterval(-20)], ofItemAtPath: aux.path)
            try fm.setAttributes([.modificationDate: now.addingTimeInterval(-20)], ofItemAtPath: bcf.path)
            try fm.setAttributes([.modificationDate: now.addingTimeInterval(freshBBL ? -10 : -45)], ofItemAtPath: bbl.path)
        }

        let validBBL = "\\refsection{0}\n\\entry{a}{book}{}\n\\endrefsection\n"
        let validAux = "\\abx@aux@cite{0}{a}\n\\gdef\\@abspage@last{1}\n"
        let validBCF = "<bcf:controlfile><bcf:section number=\"0\"><bcf:citekey order=\"1\">a</bcf:citekey></bcf:section></bcf:controlfile>\n"

        // Matching Biber BBL ships directly (both fresh and hand-edited after .blg on prose edit).
        for fresh in [true, false] {
            try writeBiber(bcfText: validBCF, auxText: validAux, bblText: validBBL, freshBBL: fresh)
            let chosen = try SubmissionBundle.bblURL(main: main, root: root, files: [main, bib], path: bin.path)
            XCTAssertEqual(chosen?.path, bbl.path, "fresh=\(fresh)")
        }

        // Mismatched citations, wrong refsection, stale extra entry, wildcard, or truncated .bcf must rebuild — even when fresh!
        let staleCases: [(label: String, bcf: String, aux: String, bbl: String)] = [
            ("new-citation-b",
             "<bcf:controlfile><bcf:section number=\"0\"><bcf:citekey order=\"1\">b</bcf:citekey></bcf:section></bcf:controlfile>\n",
             "\\abx@aux@cite{0}{b}\n\\gdef\\@abspage@last{1}\n",
             validBBL),
            ("wrong-refsection",
             "<bcf:controlfile><bcf:section number=\"1\"><bcf:citekey order=\"1\">a</bcf:citekey></bcf:section></bcf:controlfile>\n",
             validAux,
             validBBL),
            ("removed-only-citation-a",
             "<bcf:controlfile><bcf:section number=\"0\"><bcf:citekey order=\"1\">b</bcf:citekey></bcf:section></bcf:controlfile>\n",
             "\\abx@aux@cite{0}{b}\n\\gdef\\@abspage@last{1}\n",
             "\\refsection{0}\n\\entry{a}{book}{}\n\\entry{b}{book}{}\n\\endrefsection\n"),
            ("removed-all-citations",
             "<bcf:controlfile><bcf:section number=\"0\"></bcf:section></bcf:controlfile>\n",
             "\\gdef\\@abspage@last{1}\n",
             validBBL),
            ("obsolete-extra-entry",
             validBCF,
             validAux,
             "\\refsection{0}\n\\entry{a}{book}{}\n\\entry{removed}{book}{}\n\\endrefsection\n"),
            ("wildcard-nocite",
             "<bcf:controlfile><bcf:section number=\"0\"><bcf:citekey order=\"1\">*</bcf:citekey></bcf:section></bcf:controlfile>\n",
             validAux,
             validBBL),
            ("truncated-bcf",
             "<bcf:controlfile><bcf:section number=\"0\"><bcf:citekey order=\"1\">a</bcf:citekey></bcf:section>",
             validAux,
             validBBL),
            ("aux-cite-missing-from-bbl",
             validBCF,
             "\\abx@aux@cite{0}{a}\n\\abx@aux@cite{0}{extra}\n\\gdef\\@abspage@last{1}\n",
             validBBL),
        ]
        for (label, bcfText, auxText, bblText) in staleCases {
            for fresh in [true, false] {
                try writeBiber(bcfText: bcfText, auxText: auxText, bblText: bblText, freshBBL: fresh)
                let rebuilt = try XCTUnwrap(try SubmissionBundle.bblURL(main: main, root: root, files: [main, bib], path: bin.path), "\(label) fresh=\(fresh)")
                XCTAssertNotEqual(rebuilt.path, bbl.path, "\(label) fresh=\(fresh)")
                XCTAssertEqual(try String(contentsOf: rebuilt, encoding: .utf8), "REBUILT_BIBER\n", "\(label) fresh=\(fresh)")
                try? fm.removeItem(at: rebuilt.deletingLastPathComponent())

                XCTAssertThrowsError(try SubmissionBundle.bblURL(main: main, root: root, files: [main, bib], path: "/nonexistent"), "\(label) fresh=\(fresh)") {
                    XCTAssertEqual(($0 as? SubmissionBundle.StaleBibliographyError)?.bbl, "main.bbl")
                }
            }
        }
    }

    /// R14M-18 regression: `biblatex` with `backend=bibtex` (which writes
    /// `\abx@aux@cite` with no `.bcf`) must not be classified as Biber, in
    /// either manual or `.pitex-live` layouts.
    func testBibLaTeXBackendBibTeXShipsDirectlyInManualAndLiveLayouts() throws {
        let fm = FileManager.default
        for live in [false, true] {
            let root = try project([
                ("main.tex", "\\documentclass{article}\n\\usepackage[backend=bibtex]{biblatex}\n\\addbibresource{refs.bib}\n\\begin{document}\\cite{a}\\printbibliography\\end{document}\n"),
                ("refs.bib", "@book{a,title={A}}\n"),
            ])
            let main = root.appendingPathComponent("main.tex")
            let bib = root.appendingPathComponent("refs.bib")
            let outDir = live ? root.appendingPathComponent(".pitex-live/main", isDirectory: true) : root
            try fm.createDirectory(at: outDir, withIntermediateDirectories: true)
            let aux = outDir.appendingPathComponent("main.aux")
            let bbl = outDir.appendingPathComponent("main.bbl")
            let blxBib = outDir.appendingPathComponent("main-blx.bib")
            let auxText = "\\relax\n\\bibstyle{biblatex}\n\\bibdata{main-blx,refs}\n\\citation{biblatex-control}\n\\citation{a}\n\\abx@aux@cite{0}{a}\n\\gdef\\@abspage@last{1}\n"
            let bblText = "\\refsection{0}\n  \\entry{a}{book}{}\n    \\field{title}{HandPatched}\n  \\endentry\n\\endrefsection\n"
            try auxText.write(to: aux, atomically: true, encoding: .utf8)
            try bblText.write(to: bbl, atomically: true, encoding: .utf8)
            try "@control{biblatex-control,}\n".write(to: blxBib, atomically: true, encoding: .utf8)

            let now = Date()
            try fm.setAttributes([.modificationDate: now.addingTimeInterval(-60)], ofItemAtPath: bib.path)
            try fm.setAttributes([.modificationDate: now.addingTimeInterval(-50)], ofItemAtPath: main.path)
            try fm.setAttributes([.modificationDate: now.addingTimeInterval(-20)], ofItemAtPath: aux.path)
            try fm.setAttributes([.modificationDate: now.addingTimeInterval(-10)], ofItemAtPath: bbl.path)

            // Ships project .bbl directly even with no .blg and no local bibtex on PATH.
            let chosen = try SubmissionBundle.bblURL(main: main, root: root, files: [main, bib], path: "/nonexistent")
            XCTAssertEqual(chosen?.standardizedFileURL, bbl.standardizedFileURL, "live=\(live)")
            XCTAssertTrue(try String(contentsOf: XCTUnwrap(chosen), encoding: .utf8).contains("HandPatched"), "live=\(live)")

            // Hand-edited non-fresh biblatex(backend=bibtex) also preserves edits on prose-only TeX changes.
            let blg = outDir.appendingPathComponent("main.blg")
            try "This is BibTeX, Version 0.99d\n".write(to: blg, atomically: true, encoding: .utf8)
            try fm.setAttributes([.modificationDate: now.addingTimeInterval(-45)], ofItemAtPath: blg.path)
            try fm.setAttributes([.modificationDate: now.addingTimeInterval(-40)], ofItemAtPath: bbl.path)
            try fm.setAttributes([.modificationDate: now.addingTimeInterval(-30)], ofItemAtPath: main.path)
            try fm.setAttributes([.modificationDate: now.addingTimeInterval(-20)], ofItemAtPath: aux.path)
            let kept = try SubmissionBundle.bblURL(main: main, root: root, files: [main, bib], path: "/nonexistent")
            XCTAssertEqual(kept?.standardizedFileURL, bbl.standardizedFileURL, "non-fresh live=\(live)")
        }
    }

    /// R14M-18 regression: fresh Biber builds using `\nocite{*}`, `crossref`,
    /// `related`, `@set`, `\keyalias`, or 0 citations ship cleanly without
    /// clobbering hand edits or requiring `.blg` / local `biber`.
    func testFreshBiberSupportsWildcardCrossrefRelatedSetAliasAndZeroCitations() throws {
        let fm = FileManager.default
        let cases: [(name: String, bcf: String, aux: String, bbl: String, testHandEdit: Bool)] = [
            (
                "nocite-star",
                "<bcf:controlfile><bcf:section number=\"0\"><bcf:citekey order=\"1\" nocite=\"1\">*</bcf:citekey></bcf:section></bcf:controlfile>\n",
                "\\abx@aux@nociteall\n\\gdef\\@abspage@last{1}\n",
                "\\refsection{0}\n  \\entry{a}{book}{}\n  \\endentry\n  \\entry{b}{book}{}\n  \\endentry\n\\endrefsection\n",
                true
            ),
            (
                "crossref",
                "<bcf:controlfile><bcf:section number=\"0\"><bcf:citekey order=\"1\">child</bcf:citekey></bcf:section></bcf:controlfile>\n",
                "\\abx@aux@cite{0}{child}\n\\gdef\\@abspage@last{1}\n",
                "\\refsection{0}\n  \\entry{child}{incollection}{}\n    \\strng{crossref}{parent}\n  \\endentry\n  \\entry{parent}{book}{}\n    \\true{crossrefsource}\n  \\endentry\n\\endrefsection\n",
                true
            ),
            (
                "related",
                "<bcf:controlfile><bcf:section number=\"0\"><bcf:citekey order=\"1\">a</bcf:citekey></bcf:section></bcf:controlfile>\n",
                "\\abx@aux@cite{0}{a}\n\\gdef\\@abspage@last{1}\n",
                "\\refsection{0}\n  \\entry{a}{book}{}\n    \\field{related}{clonehash}\n  \\endentry\n  \\entry{clonehash}{book}{skipbib=true,skipbiblist=true,skiplab=true}\n  \\endentry\n\\endrefsection\n",
                true
            ),
            (
                "entryset",
                "<bcf:controlfile><bcf:section number=\"0\"><bcf:citekey order=\"1\">myset</bcf:citekey></bcf:section></bcf:controlfile>\n",
                "\\abx@aux@cite{0}{myset}\n\\gdef\\@abspage@last{1}\n",
                "\\refsection{0}\n  \\entry{myset}{set}{}\n    \\set{s1,s2}\n  \\endentry\n  \\entry{s1}{book}{skipbib=true}\n    \\inset{myset}\n  \\endentry\n  \\entry{s2}{book}{skipbib=true}\n    \\inset{myset}\n  \\endentry\n\\endrefsection\n",
                true
            ),
            (
                "keyalias",
                "<bcf:controlfile><bcf:section number=\"0\"><bcf:citekey order=\"1\">realkey</bcf:citekey><bcf:citekey order=\"2\">oldalias</bcf:citekey></bcf:section></bcf:controlfile>\n",
                "\\abx@aux@cite{0}{realkey}\n\\gdef\\@abspage@last{1}\n",
                "\\refsection{0}\n  \\entry{realkey}{book}{}\n  \\endentry\n  \\keyalias{oldalias}{realkey}\n\\endrefsection\n",
                true
            ),
            (
                "zero-citations",
                "<bcf:controlfile><bcf:section number=\"0\">\n</bcf:section></bcf:controlfile>\n",
                "\\gdef\\@abspage@last{1}\n",
                "% $ biblatex auxiliary file $\n\\endinput\n",
                true
            ),
        ]

        for (name, bcfText, auxText, bblText, testHandEdit) in cases {
            let root = try project([
                ("main.tex", "\\documentclass{article}\n\\usepackage[backend=biber]{biblatex}\n\\addbibresource{refs.bib}\n\\begin{document}\\printbibliography\\end{document}\n"),
                ("refs.bib", "@book{a,title={A}}\n"),
            ])
            let main = root.appendingPathComponent("main.tex")
            let bib = root.appendingPathComponent("refs.bib")
            let aux = root.appendingPathComponent("main.aux")
            let bcf = root.appendingPathComponent("main.bcf")
            let bbl = root.appendingPathComponent("main.bbl")
            let blg = root.appendingPathComponent("main.blg")
            try auxText.write(to: aux, atomically: true, encoding: .utf8)
            try bcfText.write(to: bcf, atomically: true, encoding: .utf8)
            try bblText.write(to: bbl, atomically: true, encoding: .utf8)

            let now = Date()
            try fm.setAttributes([.modificationDate: now.addingTimeInterval(-60)], ofItemAtPath: bib.path)
            try fm.setAttributes([.modificationDate: now.addingTimeInterval(-50)], ofItemAtPath: main.path)
            try fm.setAttributes([.modificationDate: now.addingTimeInterval(-30)], ofItemAtPath: bbl.path)
            try fm.setAttributes([.modificationDate: now.addingTimeInterval(-20)], ofItemAtPath: aux.path)
            try fm.setAttributes([.modificationDate: now.addingTimeInterval(-20)], ofItemAtPath: bcf.path)

            // 1. Fresh tool-generated without .blg and without local biber on PATH.
            let noBlg = try SubmissionBundle.bblURL(main: main, root: root, files: [main, bib], path: "/nonexistent")
            XCTAssertEqual(noBlg?.standardizedFileURL, bbl.standardizedFileURL, "\(name) no-blg")

            // 2. Fresh tool-generated with .blg (blg >= bbl) and without local biber.
            try "INFO - This is Biber 2.19\n".write(to: blg, atomically: true, encoding: .utf8)
            try fm.setAttributes([.modificationDate: now.addingTimeInterval(-30)], ofItemAtPath: blg.path)
            let withBlg = try SubmissionBundle.bblURL(main: main, root: root, files: [main, bib], path: "/nonexistent")
            XCTAssertEqual(withBlg?.standardizedFileURL, bbl.standardizedFileURL, "\(name) with-blg")

            // 3. Fresh hand-edited (bbl > blg >= sources) preserves the hand edit without rebuilding.
            if testHandEdit {
                try fm.setAttributes([.modificationDate: now.addingTimeInterval(-10)], ofItemAtPath: bbl.path)
                let handEdited = try SubmissionBundle.bblURL(main: main, root: root, files: [main, bib], path: "/nonexistent")
                XCTAssertEqual(handEdited?.standardizedFileURL, bbl.standardizedFileURL, "\(name) hand-edited")
            }
        }
    }

    /// R14M-20: verbatim, comment, and declared verbatim environments never leak
    /// files in `references(in:)` or `graphics(in:)`, while preserving UTF-16 offsets.
    func testReferencesAndGraphicsIgnoreVerbatimAndCommentEnvironments() {
        let source = """
        \\documentclass{article}
        \\lstnewenvironment{mycode}{}{}
        \\graphicspath{{real/}}
        \\begin{document}
        % \\begin{verbatim}
        \\verb|\\begin{verbatim}|
        \\\\begin{verbatim}
        \\begin{comment}
        \\includegraphics{draft}
        \\graphicspath{{fake1/}}
        \\subimport{./}{draft}
        \\lstinputlisting{secret.py}
        \\usepackage{hiddenpkg}
        \\end{comment}
        \\begin{verbatim}
        \\includegraphics{verbfig}
        \\graphicspath{{fake2/}}
        \\addplot table {fake.dat};
        \\end{verbatim}
        \\begin{lstlisting}
        한글 😀 if (x % 2 == 0) {
            \\includegraphics{codefig}
        }
        \\end{lstlisting}
        \\begin{mycode}
        \\includegraphics{customfig}
        \\lstinputlisting{custom.py}
        \\end{mycode}
        \\includegraphics{realfig}
        \\lstinputlisting{real.py}
        \\end{document}
        """
        let refs = SubmissionBundle.references(in: source)
        XCTAssertEqual(refs.imports, [])
        XCTAssertEqual(refs.listings, ["real.py"])
        XCTAssertEqual(refs.styles.map(\.name), ["article"])
        XCTAssertEqual(refs.data, [])

        var offsets: [Int: SubmissionBundle.GraphicsPathInForce] = [:]
        let graphics = SubmissionBundle.graphics(in: source) { offsets[$0] = $1 }
        XCTAssertEqual(graphics.references, [.init(name: "realfig", graphicsPath: .declared(["real/"]))])
        XCTAssertEqual(graphics.graphicsPaths, [["real/"]])
        XCTAssertEqual(graphics.atEnd, .declared(["real/"]))

        let expectedOffset = (source as NSString).range(of: "\\includegraphics{realfig}").location
        XCTAssertEqual(offsets[expectedOffset], .declared(["real/"]))
        XCTAssertEqual(SubmissionBundle.blankingLiteralsAndVerbatim(source).utf16.count, source.utf16.count)
    }

    /// R17M-04: listings prints `\end {lstlisting}`, and the names after it.
    func testNamesPrintedAfterASpacedEndAreNoReferences() {
        let listing = "\\begin{lstlisting}\n\\end {lstlisting}\n\\lstinputlisting{notes.txt}\n\\end{lstlisting}\n"
        XCTAssertEqual(SubmissionBundle.references(in: listing + "\\lstinputlisting{real.py}\n").listings, ["real.py"])
        // The verbatim package ends at the spaced form.
        XCTAssertEqual(SubmissionBundle.references(in: "\\begin{verbatim}\nx\n\\end {verbatim}\n\\lstinputlisting{real.py}\n").listings, ["real.py"])
    }

    /// R14M-22: multi-line `\href[options]{url%...}{text}` skips the optional
    /// bracket group when tracking open braces across lines.
    func testStripCommentsPreservesMultilineHrefWithOptions() {
        let cases: [(String, String)] = [
            (
                "\\href[pdfnewwindow=true]{https://example.com/\na%20b}{Click here} % drop\n",
                "\\href[pdfnewwindow=true]{https://example.com/\na%20b}{Click here} %\n"
            ),
            (
                "\\href[opt={a]b}]{https://example.com/{x}\na%20b}{Click here} % drop\n",
                "\\href[opt={a]b}]{https://example.com/{x}\na%20b}{Click here} %\n"
            ),
            (
                "\\href[pdfnewwindow=true]{https://example.com/a%20b}\n{Click % drop\nhere}\n",
                "\\href[pdfnewwindow=true]{https://example.com/a%20b}\n{Click %\nhere}\n"
            ),
        ]
        for (input, expected) in cases {
            let stripped = SubmissionBundle.stripComments(input)
            XCTAssertEqual(stripped, expected, input)
            XCTAssertEqual(SubmissionBundle.stripComments(stripped), stripped, input)
        }
    }

    /// R14M-25: secondary `.bbl` provenance scopes by companion `.aux` `\bibdata`
    /// and catches missing `\citation` keys even when `.bbl` is newer than `.bib`.
    func testUnusableToolOutputsScopesByCompanionAuxAndChecksCitations() throws {
        let root = try project([
            ("main.tex", ""),
            ("main.bib", "@misc{m,title={M}}\n"),
            ("sec.bib", "@misc{a,title={A}}\n@misc{b,title={B}}\n"),
            ("s.aux", "\\bibdata{sec}\n\\citation{a}\n"),
            ("s.bbl", "\\begin{thebibliography}{1}\\bibitem{a}A\\end{thebibliography}\n"),
            ("main.fls", "PWD .\n"),
        ])
        let fm = FileManager.default
        let recorder = root.appendingPathComponent("main.fls")
        let sBBL = root.appendingPathComponent("s.bbl")
        let sAux = root.appendingPathComponent("s.aux")
        let mainBib = root.appendingPathComponent("main.bib")
        let secBib = root.appendingPathComponent("sec.bib")
        let files = ["main.tex", "main.bib", "sec.bib", "s.bbl"].map { root.appendingPathComponent($0) }

        // Editing unrelated main.bib does not invalidate s.bbl (whose s.aux declares \bibdata{sec}).
        try fm.setAttributes([.modificationDate: Date(timeIntervalSinceNow: -300)], ofItemAtPath: secBib.path)
        try fm.setAttributes([.modificationDate: Date(timeIntervalSinceNow: -200)], ofItemAtPath: sBBL.path)
        try fm.setAttributes([.modificationDate: Date(timeIntervalSinceNow: -100)], ofItemAtPath: mainBib.path)
        try fm.setAttributes([.modificationDate: Date(timeIntervalSinceNow: -50)], ofItemAtPath: recorder.path)
        XCTAssertEqual(SubmissionBundle.unusableToolOutputs(([sBBL], []), recorder: recorder, files: files).outdated, [])

        // Editing sec.bib invalidates s.bbl even when main.fls is newer.
        try fm.setAttributes([.modificationDate: Date(timeIntervalSinceNow: -100)], ofItemAtPath: secBib.path)
        XCTAssertEqual(SubmissionBundle.unusableToolOutputs(([sBBL], []), recorder: recorder, files: files).outdated, [sBBL])

        // Files created together in one batch (sub-second jitter with recorder >= .bib) stay usable.
        let batch = Date(timeIntervalSinceNow: -10)
        try fm.setAttributes([.modificationDate: batch], ofItemAtPath: sBBL.path)
        try fm.setAttributes([.modificationDate: batch.addingTimeInterval(0.01)], ofItemAtPath: secBib.path)
        try fm.setAttributes([.modificationDate: batch.addingTimeInterval(0.02)], ofItemAtPath: recorder.path)
        XCTAssertEqual(SubmissionBundle.unusableToolOutputs(([sBBL], []), recorder: recorder, files: files).outdated, [])

        // Adding a new citation to s.aux invalidates s.bbl even when s.bbl is newer than sec.bib.
        try fm.setAttributes([.modificationDate: Date(timeIntervalSinceNow: -300)], ofItemAtPath: secBib.path)
        try "\\bibdata{sec}\n\\citation{a,b}\n".write(to: sAux, atomically: true, encoding: .utf8)
        XCTAssertEqual(SubmissionBundle.unusableToolOutputs(([sBBL], []), recorder: recorder, files: files).outdated, [sBBL])
    }

    /// R14M-35: `\includegraphics` parses balanced `[...]` options (nested braces
    /// and brackets), multiple consecutive `[...][...]` options, pre- and
    /// post-option Beamer overlays, and comments inside options, with exact UTF-16 offsets.
    func testGraphicsParsesBalancedIncludeGraphicsOptionsOverlaysAndMultipleBrackets() {
        let source = """
        \\graphicspath{{figs/}}
        \\includegraphics[alt={a [b] c}]{plot1}
        \\includegraphics[alt={nested {deep [x]} y}]{plot2}
        \\includegraphics[width=0.5\\textwidth]<2->{plot3}
        \\includegraphics<2->[width=0.5\\textwidth]{plot4}
        \\includegraphics*[0,0][100,100]{plot5}
        \\includegraphics[0,0][100,100]<2->{plot6}
        \\includegraphics[opt=[a,b]]{plot7}
        \\includegraphics[
          width=0.5\\textwidth % range [0, 1]
        ]{plot8}
        \\includegraphicsx[width=1cm]{ignored1}
        \\\\includegraphics[width=1cm]{ignored2}
        """
        var offsets: [Int: SubmissionBundle.GraphicsPathInForce] = [:]
        let found = SubmissionBundle.graphics(in: source) { offsets[$0] = $1 }
        XCTAssertEqual(found.references.map(\.name), [
            "plot1", "plot2", "plot3", "plot4", "plot5", "plot6", "plot7", "plot8",
        ])
        XCTAssertEqual(found.references.map(\.graphicsPath), Array(repeating: .declared(["figs/"]), count: 8))
        let ns = source as NSString
        for name in ["plot1", "plot2", "plot3", "plot4", "plot5", "plot6", "plot7", "plot8"] {
            let nameRange = ns.range(of: "{\(name)}")
            let cmdRange = ns.range(of: "\\includegraphics", options: .backwards, range: NSRange(location: 0, length: nameRange.location))
            XCTAssertEqual(offsets[cmdRange.location], .declared(["figs/"]), name)
        }
    }

    /// R15M-14, R15M-15, R15M-48, R15M-76, R15M-85: `stripComments` backslash
    /// pairs, `\SaveVerb`/`\mint`/`\href` escaped braces, bare `\url` comment
    /// stripping, spaced `\end {verbatim}` vs `\end {lstlisting}`, and
    /// `.tikz`/`.ltx`/`.dtx` recorder source extensions.
    func testRound15StripCommentsAndRecorderExtensions() {
        // R15M-14: `\\` pair before `\url`, `\verb`, `\begin{verbatim}`.
        let lineBreakURL = #"Line 1\\\url{https://example.com/a%20b} % note"#
        XCTAssertEqual(SubmissionBundle.stripComments(lineBreakURL), #"Line 1\\\url{https://example.com/a%20b} %"#)

        let lineBreakVerb = #"Code:\\\verb|100%| % note"#
        XCTAssertEqual(SubmissionBundle.stripComments(lineBreakVerb), #"Code:\\\verb|100%| %"#)

        let lineBreakVerbatim = "Code:\\\\\\begin{verbatim}\n% keep\n100% ok\n\\end{verbatim}\n"
        XCTAssertEqual(SubmissionBundle.stripComments(lineBreakVerbatim), lineBreakVerbatim)

        // R15M-15: \SaveVerb, \mint, \href with escaped \}, \DeclareUrlCommand.
        XCTAssertEqual(SubmissionBundle.stripComments(#"\SaveVerb{v1}|100%| % note"#), #"\SaveVerb{v1}|100%| %"#)
        XCTAssertEqual(SubmissionBundle.stripComments(#"\mint{python}|x % 2| % note"#), #"\mint{python}|x % 2| %"#)
        XCTAssertEqual(
            SubmissionBundle.stripComments(#"\href{https://example.com/a\}b%20c}{ok} % note"#),
            #"\href{https://example.com/a\}b%20c}{ok} %"#
        )

        // R15M-48: bare \url before % or } strips comment.
        XCTAssertEqual(SubmissionBundle.stripComments(#"\let\oldurl\url % secret"#), #"\let\oldurl\url %"#)
        XCTAssertEqual(SubmissionBundle.stripComments(#"\newcommand{\myurl}{\url} % secret"#), #"\newcommand{\myurl}{\url} %"#)

        // R15M-76: spaced \end closes verbatim/comment, not lstlisting.
        let spacedVerbatim = "\\begin{verbatim}\n% inside\n\\end {verbatim}\n% outside\n"
        XCTAssertEqual(SubmissionBundle.stripComments(spacedVerbatim), "\\begin{verbatim}\n% inside\n\\end {verbatim}\n")
        let spacedListing = "\\begin{lstlisting}\n\\end {lstlisting}\n% still inside\n\\end{lstlisting}\n% outside\n"
        XCTAssertEqual(
            SubmissionBundle.stripComments(spacedListing),
            "\\begin{lstlisting}\n\\end {lstlisting}\n% still inside\n\\end{lstlisting}\n"
        )

        // R15M-85: tikz, ltx, dtx in recorderSourceExtensions.
        XCTAssertTrue(SubmissionBundle.recorderSourceExtensions.contains("tikz"))
        XCTAssertTrue(SubmissionBundle.recorderSourceExtensions.contains("ltx"))
        XCTAssertTrue(SubmissionBundle.recorderSourceExtensions.contains("dtx"))
    }

    /// R15M-16: secondary `.bbl` resolves `\bibdata` on disk and does not fall
    /// back to unrelated `main.bib`.
    func testRound15MultibibSecondaryBBLResolvesOnDiskWithoutMainBibFallback() throws {
        let fm = FileManager.default
        let root = fm.temporaryDirectory.appendingPathComponent("r15m16-\(UUID().uuidString)")
        defer { try? fm.removeItem(at: root) }
        try fm.createDirectory(at: root, withIntermediateDirectories: true)

        let mainBib = root.appendingPathComponent("main.bib")
        let secBib = root.appendingPathComponent("sec.bib")
        let secAux = root.appendingPathComponent("sec.aux")
        let secBBL = root.appendingPathComponent("sec.bbl")
        let recorder = root.appendingPathComponent("main.fls")
        try "@article{m,title={M}}\n".write(to: mainBib, atomically: true, encoding: .utf8)
        try "@article{s,title={S}}\n".write(to: secBib, atomically: true, encoding: .utf8)
        try "\\bibdata{sec}\n\\citation{s}\n".write(to: secAux, atomically: true, encoding: .utf8)
        try "\\bibitem{s} S\n".write(to: secBBL, atomically: true, encoding: .utf8)
        try "PWD \(root.path)\n".write(to: recorder, atomically: true, encoding: .utf8)

        // sec.bib is NOT in `files` (only main.bib is).
        let files = [root.appendingPathComponent("main.tex"), mainBib]
        try fm.setAttributes([.modificationDate: Date(timeIntervalSinceNow: -300)], ofItemAtPath: secBib.path)
        try fm.setAttributes([.modificationDate: Date(timeIntervalSinceNow: -200)], ofItemAtPath: secBBL.path)
        try fm.setAttributes([.modificationDate: Date(timeIntervalSinceNow: -100)], ofItemAtPath: mainBib.path)
        try fm.setAttributes([.modificationDate: Date(timeIntervalSinceNow: -50)], ofItemAtPath: recorder.path)

        // Editing only main.bib must NOT mark sec.bbl outdated.
        XCTAssertEqual(SubmissionBundle.unusableToolOutputs(([secBBL], []), recorder: recorder, files: files, root: root).outdated, [])

        // Editing sec.bib MUST mark sec.bbl outdated even though sec.bib is not in `files`.
        try fm.setAttributes([.modificationDate: Date(timeIntervalSinceNow: -100)], ofItemAtPath: secBib.path)
        XCTAssertEqual(SubmissionBundle.unusableToolOutputs(([secBBL], []), recorder: recorder, files: files, root: root).outdated, [secBBL])
    }

    // MARK: - Round-18 fixes

    /// R18M-12: LaTeX's own `verbatim` prints `\end {verbatim}`, so the `%`
    /// lines after it are text too, and latexpand must not expand a command there.
    func testPercentLinesAfterAPrintedSpacedEndStay() throws {
        let body = "\\end {verbatim}\nx = 5 % keep this\n% and this line\n\\input{ch}\n"
        let printed = "\\begin{verbatim}\n" + body + "\\end{verbatim}\n"
        XCTAssertEqual(SubmissionBundle.stripComments(printed + "After. % drop\n% drop\n"), printed + "After. %\n")
        // A listing on one line, a second environment, CRLF breaks and no end at all.
        let pair = "\\begin{verbatim}%a\\end {verbatim}%b\\end{verbatim} c % d\r\n\\begin{comment}\r\n% e\r\n\\end {comment}\r\n% f\r\n"
        XCTAssertEqual(SubmissionBundle.stripComments(pair),
                       "\\begin{verbatim}%a\\end {verbatim}%b\\end{verbatim} c %\r\n\\begin{comment}\r\n% e\r\n\\end {comment}\r\n")
        XCTAssertEqual(SubmissionBundle.stripComments("\\begin{verbatim}\n% open\n"), "\\begin{verbatim}\n% open\n")

        for (body, flattens) in [(printed, false), ("\\begin{lstlisting}\n\\end {lstlisting}\n\\input{ch}\n\\end{lstlisting}\n", false),
                                 ("\\begin{verbatim}\nx\n\\end {verbatim}\n\\input{ch}\n", true)] {
            let root = try project([("main.tex", body), ("ch.tex", "Chapter\n")])
            let files = ["main.tex", "ch.tex"].map { root.appendingPathComponent($0) }
            let flattened = SubmissionBundle.flatten(root: root, main: files[0], files: files, bbl: nil, path: try fakeLatexpand("echo Flat", in: root))
            XCTAssertEqual(flattened, flattens ? "Flat\n" : nil, body)
        }
    }

    /// R18M-05: what TeX surely never reads names no file, with the source's
    /// offsets; a doubtful range counts as read.
    func testUnreadRangesCoverOnlyWhatTheBuildNeverReads() {
        func unread(_ source: String, isMain: Bool = true, _ files: [String: SubmissionBundle.TestedFile] = [:]) -> [String] {
            let bytes = Array(source.utf8)
            return SubmissionBundle.unreadRanges(in: source, isMain: isMain, verbatimEnvironments: ["code"]) { files[$0] ?? .unknown }
                .map { String(decoding: bytes[$0], as: UTF8.self) }
        }
        func paper(_ body: String) -> String { "\\documentclass{article}\n\\begin{document}\n\(body)\n\\end{document}" }

        // After the document.
        XCTAssertEqual(unread(paper("é") + "\n\\input{notes}\n"), ["\n\\input{notes}\n"])
        XCTAssertEqual(unread(paper("x") + " % end\r\n\\input{notes}"), [" % end\r\n\\input{notes}"])
        XCTAssertEqual(unread(paper("x") + "\n\\iffalse a \\fi\n{\n" + paper("old")), ["\n\\iffalse a \\fi\n{\n" + paper("old")])
        XCTAssertEqual(unread(paper("\\newif\\ifdraft \\let\\ifa=\\iftrue \\ifdraft a\\else b\\fi $a \\iff b$ \\ifthenelse{a}{b}{c}")
                              + "\n\\input{notes}"), ["\n\\input{notes}"])
        XCTAssertEqual(unread(paper("x"), isMain: true), [])
        XCTAssertEqual(unread(paper("x") + "\n\\input{notes}\n", isMain: false), [], "only the main file ends the document")
        // An end that is printed, defined, or may not run ends nothing.
        for body in ["% \\end{document}\n", "\\begin{verbatim}\n\\end{document}\n\\end{verbatim}\n", "\\begin{code}\n\\end{document}\n\\end{code}\n",
                     "\\verb|\\end{document}|\n", "\\newcommand\\finish{\n\\end{document}\n}\n", "\\ifshort\n\\end{document}\n\\fi\n",
                     "\\csname ifshort\\endcsname\n\\end{document}\n\\fi\n", "\\begin{unknown}\n\\end{document}\n\\end{unknown}\n",
                     "|\\end{document}|\n", "\\string\\end{document} ends it.\n"] {
            XCTAssertEqual(unread(paper(body + "\\input{chapter}")), [], body)
        }
        XCTAssertEqual(unread("\\input{preamble}\n\\end{document}\n\\input{chapter}\n"), [], "no \\begin{document} here")

        // The branch a file test does not take.
        let test = "\\IfFileExists{final.tex}{\\input{final}} {\\input{draft}} \\input{both}\n"
        XCTAssertEqual(unread(test, isMain: false, ["final.tex": .found]), ["\\input{draft}"])
        XCTAssertEqual(unread(test, isMain: false, ["final.tex": .absent]), ["\\input{final}"])
        XCTAssertEqual(unread(test, isMain: false), [])
        let nested = "\\InputIfFileExists{a}{\\{ % }\n\\IfFileExists{b}{B}{C}}{D}"
        XCTAssertEqual(unread(nested, isMain: false, ["a": .absent, "b": .found]), ["\\{ % }\n\\IfFileExists{b}{B}{C}"])
        XCTAssertEqual(unread(nested, isMain: false, ["a": .found, "b": .absent]), ["B", "D"])
        // Printed or commented tests, names only TeX knows, and files the build makes.
        for source in ["\\verb|\\IfFileExists{a}{b}{c}|", "% \\IfFileExists{a}{b}{c}\n", "\\IfFileExists{a}\\yes{c}", "\\IfFileExists{a}{b}\n\n{c}",
                       "\\IfFileExists{#1}{b}{c}", "\\IfFileExists{\\jobname.x}{b}{c}", "\\IfFileExists{main.bbl}{b}{c}"] {
            XCTAssertEqual(unread(source, isMain: false, ["a": .found, "#1": .found, "\\jobname.x": .found, "main.bbl": .found]), [], source)
        }
        for source in ["\\begin{filecontents}{./a}\n", "\\newwrite\\w", "\\immediate\\write18{touch a}", "\\def\\input@path{{ch/}}"] {
            XCTAssertTrue(SubmissionBundle.mayMakeTestedFiles(source), source)
        }
        XCTAssertFalse(SubmissionBundle.mayMakeTestedFiles(paper("\\input{a}")))
    }

    /// R18M-07: a `]` in braces, or an escaped brace, ends no option.
    func testReferencesReadOptionsUpToTheirOwnBracket() throws {
        for options in ["caption={Interval [0, 1]}", "language={[LaTeX]TeX}", "caption={\\texttt{\\textbf{a [x]}}}", "caption={50\\% \\{x]\\}}",
                        "caption={a\\\\]}", "x={\n a[1] % note ]\n},\n y", "plain", ""] {
            func names(_ source: String) -> ([String], [String], [String], [String]) {
                let refs = SubmissionBundle.references(in: source + "\nText [a]{b} \\item[c]{d}\n")
                return (refs.listings, refs.glossaries, refs.data, refs.styles.map(\.name))
            }
            for command in ["\\lstinputlisting", "\\VerbatimInput", "\\BVerbatimInput*", "\\verbatiminput", "\\inputminted"] {
                let file = command == "\\inputminted" ? "{python}{f.txt}" : "{f.txt}"
                XCTAssertTrue(names("\(command)[\(options)]\(file)") == (["f.txt"], [], [], []), "\(command)[\(options)]")
            }
            XCTAssertTrue(names("\\loadglsentries[\(options)]{f}") == ([], ["f"], [], []), options)
            for command in ["\\pgfplotstabletypeset", "\\csvreader", "\\csvautotabular*", "\\DTLloaddb"] {
                let file = command == "\\DTLloaddb" ? "{db}{f.txt}" : "{f.txt}"
                XCTAssertTrue(names("\(command)[\(options)]\(file)") == ([], [], ["f.txt"], []), "\(command)[\(options)]")
            }
            XCTAssertTrue(names("\\usepackage[\(options)]{f}") == ([], [], [], ["f"]), options)
            // latexpand leaves the command, so its file must stay in the bundle.
            let root = try project([("main.tex", "\\loadglsentries[\(options)]{terms}\n"), ("terms.tex", "x\n")])
            let files = ["main.tex", "terms.tex"].map { root.appendingPathComponent($0) }
            XCTAssertNil(SubmissionBundle.flatten(root: root, main: files[0], files: files, bbl: nil, path: try fakeLatexpand("cat \"$3\"", in: root)), options)
        }
    }

    /// R18M-07: a tcolorbox listing also runs its body unless it says `listing only`;
    /// the scanners still take that body for printed text.
    func testExampleBodiesAreThoseTcolorboxRuns() {
        let declarations: [(String, [String: Bool])] = [
            ("\\newtcblisting{ex}{}", ["ex": true]),
            ("\\newtcblisting{ex}{colback=red}", ["ex": true]),
            ("\\newtcblisting[auto counter]{ex}[2][]{title={#2},listing only,#1}", ["ex": false]),
            ("\\DeclareTCBListing{ex}{ O{} m }{listing only}", ["ex": false]),
            ("\\NewTCBListing{ex}{ O{} m }{\n  title={A listing only #2}, #1}", ["ex": true]),
            ("\\renewtcblisting{ex}{listing only, listing side text}", ["ex": true]),
            ("\\newtcblisting{ex}{every box/.style={listing only}}", ["ex": true]),
            ("\\lstnewenvironment{ex}{}{}", [:]), ("\\newtcolorbox{ex}{}", [:]),
        ]
        for (source, expected) in declarations {
            XCTAssertEqual(SubmissionBundle.declaredExamples(in: source + "\n"), expected, source)
        }

        let examples = SubmissionBundle.tcolorboxExamples.merging(["ex": true, "only": false]) { $1 }
        func bodies(_ source: String) -> [String] {
            SubmissionBundle.exampleBodies(in: source, verbatimEnvironments: ["ex", "only", "code"], examples: examples)
        }
        XCTAssertEqual(bodies("é\\begin{tcblisting}{}\n\\input{a}\n\\end{tcblisting}\n\\begin{ex}\n\\input{b}\n\\end{ex}\n"),
                       ["{}\n\\input{a}\n", "\n\\input{b}\n"])
        XCTAssertEqual(bodies("\\begin{only}[listing and text]\n\\input{a}\n\\end{only}\n"), ["[listing and text]\n\\input{a}\n"])
        for source in ["\\begin{tcblisting}{listing only}\n\\input{a}\n\\end{tcblisting}\n", "\\begin{only}\n\\input{a}\n\\end{only}\n",
                       "\\begin{code}\n\\begin{ex}\n\\input{a}\n\\end{ex}\n\\end{code}\n", "% \\begin{ex}\n", "\\verb|\\begin{ex}|\n", "\\input{ex}\n"] {
            XCTAssertEqual(bodies(source), [], source)
        }
        let listing = "\\begin{tcblisting}{}\n\\lstinputlisting{a} % b\n\\end{tcblisting}\n"
        XCTAssertEqual(SubmissionBundle.references(in: listing).listings, [])
        XCTAssertEqual(SubmissionBundle.stripComments(listing), listing)
    }

    /// The modification times of `names`, oldest first, a minute apart.
    private func age(_ names: [String], in root: URL) throws {
        for (index, name) in names.enumerated() {
            try FileManager.default.setAttributes(
                [.modificationDate: Date(timeIntervalSinceNow: Double(index - names.count) * 60)],
                ofItemAtPath: root.appendingPathComponent(name).path
            )
        }
    }

    /// R18M-06: a key the style's log calls a setting has no entry to miss;
    /// any other cited key the `.bbl` lacks still makes it stale.
    func testControlEntriesAreNoMissingCitations() throws {
        let ieee = "This is BibTeX, Version 0.99d\nDatabase file #1: refs.bib\n** IEEEtran BST control entry \"ctl\" detected.\n"
        let revtex = "This is BibTeX, Version 0.99d\ncontrol{REVTEX42Control}, control.key{N/A}, control.author{N/A}, \n"
            + "control{ctl}, control.key{N/A}, control.author{08}, \n"
        let bbl = "\\begin{thebibliography}{1}\n\\bibitem{a} Corrected by hand.\n\\end{thebibliography}\n"
        for (log, cited, current) in [
            (ieee, "ctl", true), (revtex, "ctl", true), (revtex, "ctl,REVTEX42Control", true),
            (ieee, "ctl,b", false), (ieee, "b", false), ("This is BibTeX, Version 0.99d\n", "ctl", false),
            ("This is BibTeX, Version 0.99d\nWarning--I didn't find a database entry for \"ctl\"\n", "ctl", false),
            ("This is BibTeX, Version 0.99d\nWarning--control{ctl}, control.key{N/A}\n", "ctl", false), (nil, "ctl", false),
        ] as [(String?, String, Bool)] {
            let label = "\(cited) with \(log ?? "no log")"
            let aux = "\\relax\n\\citation{\(cited)}\n\\citation{a}\n\\bibstyle{IEEEtran}\n\\bibdata{refs}\n\\gdef \\@abspage@last{1}\n"
            let root = try project([("main.tex", "x\n"), ("refs.bib", "@misc{a}\n"), ("main.aux", aux), ("main.bbl", bbl), ("main.blg", log ?? ""),
                                    ("sec.aux", aux), ("sec.bbl", bbl), ("sec.blg", log ?? ""), ("main.fls", "PWD .\n")])
            if log == nil { for name in ["main.blg", "sec.blg"] { try FileManager.default.removeItem(at: root.appendingPathComponent(name)) } }
            // The log, then the edit by hand, then a new text and TeX run.
            try age(["refs.bib"] + (log == nil ? [] : ["main.blg", "sec.blg"]) + ["main.bbl", "sec.bbl", "main.tex", "main.aux", "sec.aux", "main.fls"], in: root)
            let files = ["main.tex", "refs.bib"].map { root.appendingPathComponent($0) }
            let shipped = try? SubmissionBundle.bblURL(main: files[0], root: root, files: files, path: "/nonexistent")
            XCTAssertEqual(shipped?.lastPathComponent, current ? "main.bbl" : nil, label)
            let second = root.appendingPathComponent("sec.bbl")
            let outdated = SubmissionBundle.unusableToolOutputs(([second], []), recorder: root.appendingPathComponent("main.fls"), files: files, root: root).outdated
            XCTAssertEqual(outdated, current ? [] : [second], label)
        }
    }

    /// R18M-14: only the database BibTeX read makes a chapter's `.bbl` old,
    /// not its namesake in another folder; in doubt either does.
    func testAChapterBibliographyIsAsOldAsTheDatabaseItRead() throws {
        let bbl = "\\begin{thebibliography}{1}\n\\bibitem{a} A.\n\\end{thebibliography}\n"
        let digest = BibliographyProvenance.md5Hex(Data(bbl.utf8))
        func rule(_ folder: String, reads: [String], md5: String, status: Int = 0) -> String {
            let job = folder + "chapters/one"
            return "# Fdb version 4\n[\"bibtex \(job)\"] 1 \"\(job).aux\" \"\(job).bbl\" \"\(job)\" 1 \(status)\n"
                + reads.map { "  \"\($0)\" 1 1 0 \"\"\n" }.joined()
                + "  \"\(job).aux\" 1 1 0 \"pdflatex\"\n[\"pdflatex\"] 1 \"main.tex\" \"main.pdf\" \"main\" 1 0\n"
                + "  \"\(job).bbl\" 1 \(bbl.utf8.count) \(md5) \"bibtex \(job)\"\n"
        }
        let main = "refs.bib", chapter = "chapters/refs.bib", live = ".pitex-live/main/"
        let style = "/usr/share/texlive/plain.bst"
        for (label, folder, aux, fdb, old) in [
            ("latexmk", "", "one.aux", rule("", reads: ["./refs.bib", style], md5: digest), [main]),
            ("latexmk, the chapter's own", "", "one.aux", rule("", reads: ["chapters/refs.bib", style], md5: digest), [chapter]),
            ("the live build", live, "one.aux", rule(live, reads: ["./refs.bib", style], md5: digest), [main]),
            ("by hand from the main folder", "", "chapters/one.aux", "", [main]),
            ("latexmk, then by hand", "", "chapters/one.aux", rule("", reads: ["chapters/refs.bib", style], md5: "0"), [main]),
            // One log line for two folders, a failed rule, a changed `.bbl`, another database: in doubt.
            ("no rule", "", "one.aux", "", [main, chapter]),
            ("a failed rule", "", "one.aux", rule("", reads: ["./refs.bib", style], md5: digest, status: 2), [main, chapter]),
            ("another output", "", "one.aux", rule("", reads: ["./refs.bib", style], md5: "0"), [main, chapter]),
            ("another database", "", "one.aux", rule("", reads: ["./other.bib", style], md5: digest), [main, chapter]),
            ("a database on the device", "", "one.aux", rule("", reads: ["/pitex-no-such-device/refs.bib", style], md5: digest), [main, chapter]),
        ] as [(String, String, String, String, [String])] {
            let job = folder + "chapters/one"
            let root = try project([
                ("main.tex", ""), (main, ""), (chapter, ""), (folder + "main.fls", ""), (folder + "main.fdb_latexmk", fdb), (job + ".bbl", bbl),
                (job + ".aux", "\\citation{a}\n\\bibstyle{plain}\n\\bibdata{refs}\n"),
                (job + ".blg", "This is BibTeX, Version 0.99d\nThe top-level auxiliary file: \(aux)\n"),
            ])
            let second = root.appendingPathComponent(job + ".bbl")
            for edited in [main, chapter] {
                try age([edited == main ? chapter : main, job + ".bbl", folder + "main.fls", folder + "main.fdb_latexmk", edited], in: root)
                let outdated = SubmissionBundle.unusableToolOutputs(
                    ([second], []), recorder: root.appendingPathComponent(folder + "main.fls"),
                    files: ["main.tex", main, chapter].map { root.appendingPathComponent($0) }, root: root, mainDirectory: root
                ).outdated
                XCTAssertEqual(outdated, old.contains(edited) ? [second] : [], "\(label), \(edited) edited")
            }
        }
    }

    /// R19M-01 & R19M-02: `\endinput` in conditionals or after text and non-main
    /// `\documentclass`/`\begin{document}` disable flattening, while lone
    /// top-level `\endinput` stays flattenable.
    func testRound19FlattenRefusesUnsafeEndInputAndNonMainDocumentClass() throws {
        let mainGuard = "\\documentclass{article}\n\\input{macros}\n\\begin{document}\nHi\n\\end{document}\n"
        for (label, files, shouldFlatten) in [
            ("include guard", ["main.tex": mainGuard, "macros.tex": "\\ifdefined\\loaded\\endinput\\fi\n\\def\\loaded{1}\n"], false),
            ("conditional endinput", ["main.tex": "\\documentclass{article}\n\\newif\\ifdraft\\draftfalse\n\\begin{document}\n\\input{app}\n\\end{document}\n",
                                      "app.tex": "A\n\\ifdraft\n\\endinput\n\\fi\nB\n"], false),
            ("endinput after text", ["main.tex": "\\documentclass{article}\n\\begin{document}\n\\input{one}\n\\end{document}\n",
                                     "one.tex": "Chapter one. \\endinput\nNotes.\n"], false),
            ("lone top-level endinput", ["main.tex": "\\documentclass{article}\n\\begin{document}\n\\input{one}\n\\end{document}\n",
                                         "one.tex": "Chapter one.\n\\endinput\nNotes.\n"], true),
            ("standalone sub-document", ["main.tex": "\\documentclass{article}\n\\usepackage{standalone}\n\\begin{document}\n\\input{plot}\n\\end{document}\n",
                                         "plot.tex": "\\documentclass{standalone}\n\\begin{document}\nPlot\n\\end{document}\n"], false),
            ("docmute sub-document", ["main.tex": "\\documentclass{article}\n\\usepackage{docmute}\n\\begin{document}\n\\input{sub}\n\\end{document}\n",
                                      "sub.tex": "\\documentclass{article}\n\\begin{document}\nSub\n\\end{document}\n"], false),
        ] as [(String, [String: String], Bool)] {
            let root = try project(files.map { ($0.key, $0.value) })
            let main = root.appendingPathComponent("main.tex")
            let urls = files.keys.map { root.appendingPathComponent($0) }
            let path = try fakeLatexpand("echo FLAT", in: root)
            let result = SubmissionBundle.flatten(root: root, main: main, files: urls, bbl: nil, path: path)
            XCTAssertEqual(result != nil, shouldFlatten, label)
        }
    }

    /// R19M-03 & R19M-07: join hazards (unspaced `%`, trailing control word,
    /// control word before `\input`) and Beamer `frame` / brace-unsafe `\input`
    /// disable flattening; empty input files stage with a newline; harmless
    /// `\resizebox{...}{!}{\input{table}}` and spaced comments stay flattenable.
    func testRound19FlattenGuardsJoinsFramesAndBracedInputsWithoutBlockingResizebox() throws {
        for (label, files, shouldFlatten) in [
            ("unspaced trailing percent", ["main.tex": "\\documentclass{article}\n\\begin{document}\nAccuracy is \\input{acc} on test.\n\\end{document}\n",
                                           "acc.tex": "93.2%"], false),
            ("trailing control word", ["main.tex": "\\documentclass{article}\n\\begin{document}\nBuilt with \\input{tool}\non Linux.\n\\end{document}\n",
                                       "tool.tex": "the \\TeX\n"], false),
            ("control word before input", ["main.tex": "\\documentclass{article}\n\\newif\\ifdraft\\draftfalse\n\\begin{document}\n\\ifdraft\\input{draft}\\else FINAL\\fi\n\\end{document}\n",
                                           "draft.tex": "DRAFT\n"], false),
            ("plain number control", ["main.tex": "\\documentclass{article}\n\\begin{document}\nWe ran \\input{n} trials.\n\\end{document}\n",
                                      "n.tex": "1024\n"], true),
            ("beamer frame input", ["main.tex": "\\documentclass{beamer}\n\\begin{document}\n\\begin{frame}{Code}\n\\input{code}\n\\end{frame}\n\\end{document}\n",
                                    "code.tex": "\\begin{lstlisting}\nx = 1;\n\\end{lstlisting}\n"], false),
            ("braced verb input", ["main.tex": "\\documentclass{article}\n\\begin{document}\n\\fbox{\\parbox{5cm}{\\input{code}}}\n\\end{document}\n",
                                   "code.tex": "Run \\verb|a_b| now.\n"], false),
            ("braced blank-line input", ["main.tex": "\\documentclass{article}\n\\begin{document}\n\\textbf{\\input{x}}\n\\end{document}\n",
                                         "x.tex": "First.\n\nSecond.\n"], false),
            ("resizebox table control", ["main.tex": "\\documentclass{article}\n\\usepackage{graphicx}\n\\begin{document}\n\\resizebox{0.5\\textwidth}{!}{\\input{table}}\n\\end{document}\n",
                                         "table.tex": "\\begin{tabular}{ll}\na & b \\\\\nc & d\n\\end{tabular}\n"], true),
        ] as [(String, [String: String], Bool)] {
            let root = try project(files.map { ($0.key, $0.value) })
            let main = root.appendingPathComponent("main.tex")
            let urls = files.keys.map { root.appendingPathComponent($0) }
            let path = try fakeLatexpand("echo FLAT", in: root)
            let result = SubmissionBundle.flatten(root: root, main: main, files: urls, bbl: nil, path: path)
            XCTAssertEqual(result != nil, shouldFlatten, label)
        }

        // Empty input file stages with a trailing newline so TeX keeps its paragraph break.
        let root = try project([
            ("main.tex", "\\documentclass{article}\n\\begin{document}\nA\n\\input{empty}\nB\n\\end{document}\n"),
            ("empty.tex", ""),
        ])
        let path = try fakeLatexpand("/usr/bin/wc -c < empty.tex", in: root)
        let stagedSize = SubmissionBundle.flatten(
            root: root,
            main: root.appendingPathComponent("main.tex"),
            files: ["main.tex", "empty.tex"].map { root.appendingPathComponent($0) },
            bbl: nil,
            path: path
        )?.trimmingCharacters(in: .whitespacesAndNewlines)
        XCTAssertEqual(stagedSize, "1")
    }

    /// R19M-04: conditional-name forms in the preamble do not prevent finding `\end{document}`.
    func testRound19DocumentEndHandlesConditionalNamesInPreamble() {
        for preamble in [
            "\\ifx\\ifpdf\\undefined\\newif\\ifpdf\\fi\n",
            "\\ifdefined\\ifpdf\\else\\newif\\ifpdf\\fi\n",
            "\\ifdef\\ifpdf{}{}\n",
            "\\expandafter\\let\\csname ifdraft\\endcsname\\iffalse\n",
        ] {
            let source = "\\documentclass{article}\n\(preamble)\\begin{document}\nPublic.\n\\end{document}\n\\includegraphics{secret}\n"
            let ranges = SubmissionBundle.unreadRanges(in: source, isMain: true) { _ in .unknown }
            XCTAssertFalse(ranges.isEmpty, preamble)
            let kept = String(decoding: Array(source.utf8)[..<ranges[0].lowerBound], as: UTF8.self)
            XCTAssertFalse(kept.contains("secret"), preamble)
        }
        // `\ifdefined` still opens a real conditional around the first `\end{document}` so `Rest.` stays active.
        let guarded = "\\documentclass{article}\n\\begin{document}\n\\ifdefined\\ifpdf\n\\end{document}\n\\fi\nRest.\n\\end{document}\nAfter.\n"
        let ranges = SubmissionBundle.unreadRanges(in: guarded, isMain: true) { _ in .unknown }
        XCTAssertEqual(ranges.count, 1)
        let kept = String(decoding: Array(guarded.utf8)[..<ranges[0].lowerBound], as: UTF8.self)
        XCTAssertTrue(kept.contains("Rest."), kept)
        XCTAssertFalse(kept.contains("After."), kept)
    }

    /// R19M-05 & R19M-09: `fontspec` `Path=` collects only referenced fonts (plus
    /// macro-containing `Path=` as unresolved), and `xr` `\externaldocument` finds `.aux` files.
    func testRound19FontspecReferencedFontsAndExternalDocuments() {
        let fontSource = """
        \\setmainfont{MyBody.otf}[Path=fonts/]
        \\setsansfont[Path=fonts/, Extension=.ttf, UprightFont=*-Regular, BoldFont=*-Bold]{MySans}
        \\defaultfontfeatures{Path=local/}
        \\setmonofont{MyMono.otf}
        \\newfontfamily\\macrofont[Path=\\fontdir/]{Dynamic.otf}
        % \\setmainfont{Ignored.otf}[Path=secret/]
        """
        let fonts = SubmissionBundle.fontspecFonts(in: fontSource)
        XCTAssertEqual(fonts.referenced, [
            ["fonts/MyBody.otf"],
            ["fonts/MySans-Regular.ttf", "fonts/MySans-Regular"],
            ["fonts/MySans-Bold.ttf", "fonts/MySans-Bold"],
            ["local/MyMono.otf"],
        ])
        XCTAssertEqual(fonts.unresolved, ["\\fontdir/"])
        XCTAssertFalse(fonts.beside.joined().contains { $0.hasPrefix("My") }, "\(fonts.beside)")

        let xrSource = """
        \\externaldocument{supp}
        \\externaldocument[S-]{sub/appendix}[https://example.org/appendix.pdf]
        \\zexternaldocument{zdoc.aux}
        \\externaldocument{\\macro}
        % \\externaldocument{commented}
        """
        XCTAssertEqual(SubmissionBundle.externalDocuments(in: xrSource), ["supp.aux", "sub/appendix.aux", "zdoc.aux"])
    }

    /// R21D-03: TeX opens a font file by its name beside the main file without a `Path=` too. A
    /// name nobody has there is a font of the system or of TeX, so it is not one that must exist.
    func testFontFilesNamedWithoutAPathAreLookedUpBesideMain() {
        let present: Set = ["Paper-Regular.otf", "Paper-Bold.otf", "Paper-SC.otf", "Other.ttc", "My Paper.TTF", "./fonts/Sub.otf", "Regular.otf", "note.otf"]
        for (source, expected) in [
            ("\\setmainfont{Paper-Regular.otf}[BoldFont = Paper-Bold.otf]", ["Paper-Bold.otf", "Paper-Regular.otf"]),
            ("\\setmainfont[Extension=.otf, UprightFont=*-Regular, BoldFont={*-Bold}, ItalicFont=*-Italic]{Paper}", ["Paper-Bold.otf", "Paper-Regular.otf"]),
            ("\\setmainfont{Paper}[%\n  UprightFont = *-Regular.otf, % a note\n  UprightFeatures={SmallCapsFont=*-SC.otf}]", ["Paper-Regular.otf", "Paper-SC.otf"]),
            ("\\newfontfamily\\x{Paper-Regular}[Extension=.otf, FontFace={bx}{n}{Paper-Bold}]", ["Paper-Bold.otf", "Paper-Regular.otf"]),
            ("\\defaultfontfeatures{Extension=.otf}\\setsansfont{Paper-Bold}", ["Paper-Bold.otf"]),
            ("\\defaultfontfeatures[Paper]{Extension=.otf,UprightFont=*-Regular}\\newfontface{\\x}{Paper}", ["Paper-Regular.otf"]),
            ("\\defaultfontfeatures+{Extension=.otf, BoldFont=*-Bold}\\setmainfont{Paper}", ["Paper-Bold.otf"]),
            ("\\setmainfont{Paper-Regular}\\font\\x=\"Paper-Bold\"\\font\\y=Other.ttc \\y", ["Other.ttc", "Paper-Bold.otf", "Paper-Regular.otf"]),
            ("\\setCJKmainfont[BoldFont=*-Bold.otf]{Paper}\\setmathrm{My Paper.TTF}", ["My Paper.TTF", "Paper-Bold.otf"]),
            ("\\font\\x=\"[Paper-Regular.otf]:mapping=tex-text;+smcp\" at 10pt", ["Paper-Regular.otf"]),
            ("\\font\\x=[Paper-Regular] at 10pt \\font\\y={file:Paper-Bold.otf:-liga}", ["Paper-Bold.otf", "Paper-Regular.otf"]),
            ("\\font\\x=file:Paper-Regular.otf at 11pt \\font\\y={Paper-Bold} at 9pt \\font\\z=file:Paper-SC at 9pt", ["Paper-Bold.otf", "Paper-Regular.otf", "Paper-SC.otf"]),
            ("\\font \\x = \"[./fonts/Sub.otf]/OT\"\\font\\y=\"[Other.ttc:1]\"", ["./fonts/Sub.otf", "Other.ttc"]),
            ("\\DeclareFontShape{TU}{p}{m}{n}{<->\"[Paper-Regular.otf]\"}{}", ["Paper-Regular.otf"]),
            // Fonts that are not here, macros, comments, and names in other places.
            ("\\setmainfont{Latin Modern Roman}\\setsansfont{lmroman10-regular.otf}\\font\\x=cmr10", []),
            ("\\newcommand\\f[1]{\\setmainfont{#1.otf}}\\setmainfont{\\dir/Paper-Regular.otf}% \\setmainfont{note.otf}", []),
            // A name in the text is no font, also behind a delimiter or a font switch.
            ("The file note.otf is here, \\verb|note.otf| too.", []),
            ("\\setmainfont{Arial}\\texttt{note.otf} We tried a, note.otf and\nnote.otf. {\\normalfont{note.otf} \\fontsize{9}{9}\\selectfont{a, note.otf}}", []),
            // The other arguments and commands that name a font.
            ("\\babelfont[greek]{rm}[Scale=1]{Paper-Regular.otf}\\setCJKfamilyfont{x}{Paper-Bold.otf}\\setboldmathrm{Paper-SC.otf}", ["Paper-Bold.otf", "Paper-Regular.otf", "Paper-SC.otf"]),
            ("\\IfFontExistsTF{Paper-Regular.otf}{a, note.otf}{}\\setmainfont{[Paper-Bold.otf]}", ["Paper-Bold.otf", "Paper-Regular.otf"]),
            // LuaLaTeX finds each of them by its name alone.
            ("\\setmainfont{Paper-Regular}[BoldFont=Paper-Bold, UprightFeatures={SmallCapsFont=Paper-SC}]", ["Paper-Bold.otf", "Paper-Regular.otf", "Paper-SC.otf"]),
        ] {
            let fonts = SubmissionBundle.fontspecFonts(in: source)
            let found = fonts.beside.compactMap { $0.first { present.contains($0) } }
            XCTAssertEqual(Set(found).sorted(), expected, "\(source): \(fonts.beside)")
            XCTAssertEqual(fonts.referenced, [], source)
            XCTAssertEqual(fonts.unresolved, [], source)
        }
        XCTAssertEqual(SubmissionBundle.fontspecFonts(in: "\\fontsize{10}{12}\\selectfont Text\n").beside, [])
        // One long name without a delimiter is read once.
        XCTAssertEqual(SubmissionBundle.fontspecFonts(in: "\\setmathrm{" + String(repeating: "word ", count: 100_000) + ".otf}").beside.count, 1)
        // A font named with a `Path=` and without one is two files.
        for source in ["\\setmainfont{Paper.otf}\\newfontfamily\\x{Paper.otf}[Path=fonts/]", "\\newfontfamily\\x[Path=fonts/]{Paper.otf}\\setmainfont{Paper.otf}"] {
            let fonts = SubmissionBundle.fontspecFonts(in: source)
            XCTAssertEqual(fonts.referenced, [["fonts/Paper.otf"]], source)
            XCTAssertEqual(fonts.beside, [["Paper.otf"]], source)
        }
    }

    /// R19M-06, R19M-08, R19M-42, R19L-40, MS-01: uninlined `.tex` files ship beside
    /// flattened `main.tex`, package verbatim `%` stays intact, comment-only included
    /// `.tex` emits `%\n`, `curve` skips `--expand-bbl`, and APFS case-colliding folders fail cleanly.
    func testRound19UninlinedTeXVerbatimCommentOnlyCurveAndCaseCollision() throws {
        // R19M-08: package listing environments keep `%`, while float `listing` still strips it.
        for env in ["boxedverbatim", "verbatimtab", "spverbatim", "LTXexample", "codehigh", "demohigh", "VerbatimOut", "tcbverbatimwrite"] {
            let src = "\\begin{\(env)}\nx = 10 % 3\n% whole line\n\\end{\(env)}\n% real\n"
            let stripped = SubmissionBundle.stripComments(src)
            XCTAssertTrue(stripped.contains("x = 10 % 3\n% whole line\n"), env)
            XCTAssertFalse(stripped.contains("% real"), env)
        }
        let floatListing = "\\begin{listing}\n% real comment\n\\caption{Hi}\n\\end{listing}\n"
        XCTAssertFalse(SubmissionBundle.stripComments(floatListing).contains("% real comment"))

        // R19M-06 & R19M-42: non-inlined `.tex` ships when flattened; comment-only included `.tex` becomes `%\n`.
        let root = try project([
            ("main.tex", "\\documentclass{article}\n\\begin{document}\n\\input{inlined}\n\\CatchFileDef{\\b}{caught.tex}{}\n\\end{document}\n"),
            ("inlined.tex", "Inlined\n"),
            ("caught.tex", "Caught % note\n"),
            ("note.tex", "% nothing yet\n"),
            ("empty.tex", ""),
        ])
        let main = root.appendingPathComponent("main.tex")
        let files = ["main.tex", "inlined.tex", "caught.tex", "note.tex", "empty.tex"].map { root.appendingPathComponent($0) }
        let flatResult = entries(try SubmissionBundle.bundleEntries(
            root: root, main: main, files: files, flattened: "\\documentclass{article}\n\\begin{document}\nInlined\n\\CatchFileDef{\\b}{caught.tex}{}\n\\end{document}\n", bbl: nil
        ))
        XCTAssertEqual(flatResult.keys.sorted(), ["caught.tex", "empty.tex", "main.tex", "note.tex"])
        XCTAssertEqual(flatResult["caught.tex"], "Caught %\n")
        XCTAssertEqual(flatResult["note.tex"], "%\n")
        XCTAssertEqual(flatResult["empty.tex"], "")

        // R19L-40: `curve` class (and local `\renewcommand\bibliography`) skips `--expand-bbl`.
        for (label, mainSrc) in [
            ("curve class", "\\documentclass{curve}\n\\begin{document}\n\\bibliography{refs}\n\\end{document}\n"),
            ("local redef", "\\documentclass{article}\n\\renewcommand{\\bibliography}[1]{}\n\\begin{document}\n\\bibliography{refs}\n\\end{document}\n"),
        ] {
            let r = try project([
                ("main.tex", mainSrc),
                ("main.bbl", "\\begin{thebibliography}{1}\n\\bibitem{k} K.\n\\end{thebibliography}\n"),
            ])
            let argsPath = try fakeLatexpand("printf '%s\\n' \"$*\"", in: r)
            let out = try XCTUnwrap(SubmissionBundle.flatten(
                root: r, main: r.appendingPathComponent("main.tex"),
                files: [r.appendingPathComponent("main.tex")],
                bbl: r.appendingPathComponent("main.bbl"),
                path: argsPath
            ))
            XCTAssertFalse(out.contains("--expand-bbl"), "\(label): \(out)")
        }

        // MS-01: APFS-safe case-colliding directory spelling detection and export refusal.
        XCTAssertEqual(
            SubmissionBundle.caseCollidingDirectorySpellings(in: ["Figs/a.pdf", "figs/b.pdf", "main.tex"]),
            [["Figs", "figs"]]
        )
        XCTAssertEqual(
            SubmissionBundle.caseCollidingDirectorySpellings(in: ["Figs/a.pdf", "Figs/b.pdf", "main.tex"]),
            []
        )
        let clashBase = FileManager.default.temporaryDirectory
            .resolvingSymlinksInPath()
            .appendingPathComponent("pitex-ms01-\(UUID().uuidString)", isDirectory: true)
        addTeardownBlock { try? FileManager.default.removeItem(at: clashBase) }
        let clashRoot = clashBase.appendingPathComponent("project", isDirectory: true)
        try FileManager.default.createDirectory(at: clashRoot.appendingPathComponent("Figs"), withIntermediateDirectories: true)
        try "\\documentclass{article}\n\\begin{document}\nHi\n\\end{document}\n"
            .write(to: clashRoot.appendingPathComponent("main.tex"), atomically: true, encoding: .utf8)
        try "%PDF-a".write(to: clashRoot.appendingPathComponent("Figs/a.pdf"), atomically: true, encoding: .utf8)
        try "%PDF-b".write(to: clashRoot.appendingPathComponent("Figs/b.pdf"), atomically: true, encoding: .utf8)
        // On case-sensitive filesystems (Linux), also create `figs/b.pdf` so both lexical paths exist.
        let lowerFig = clashRoot.appendingPathComponent("figs/b.pdf")
        if !FileManager.default.fileExists(atPath: lowerFig.path) {
            try FileManager.default.createDirectory(at: lowerFig.deletingLastPathComponent(), withIntermediateDirectories: true)
            try "%PDF-b".write(to: lowerFig, atomically: true, encoding: .utf8)
        }
        let zip = clashBase.appendingPathComponent("out.zip")
        XCTAssertThrowsError(try SubmissionBundle.export(
            root: clashRoot,
            main: clashRoot.appendingPathComponent("main.tex"),
            files: [
                clashRoot.appendingPathComponent("main.tex"),
                clashRoot.appendingPathComponent("Figs/a.pdf"),
                lowerFig,
            ],
            missingFigures: [],
            destination: zip,
            path: "/nonexistent"
        )) { error in
            XCTAssertEqual(error as? SubmissionBundle.CaseCollisionError, SubmissionBundle.CaseCollisionError(collisions: [["Figs", "figs"]]))
        }
    }

    func testRound19Stage3DynamicIncludeExclusionsUnicodeCollisionsAndJoinEdges() throws {
        // BLOCK-1 (R19M-25): standard non-label inputs, `\let\oldinput\input`, post-`\end{document}`,
        // unused reader macros, and cross-file custom verbatim blocks must NOT trigger fallback.
        let benignCases: [(String, [(String, Bool)])] = [
            ("glyphtounicode", [("\\documentclass{article}\n\\input{glyphtounicode}\n\\pdfgentounicode=1\n\\begin{document}\nSee \\ref{sec:typo}.\n\\end{document}\n", true)]),
            ("input_main_bbl", [("\\documentclass{article}\n\\begin{document}\n\\input{main.bbl}\nSee \\ref{sec:typo}.\n\\end{document}\n", true)]),
            ("input_jobname_bbl", [("\\documentclass{article}\n\\begin{document}\n\\input{\\jobname.bbl}\nSee \\ref{sec:typo}.\n\\end{document}\n", true)]),
            ("input_pdf_tex_and_pgf", [("\\documentclass{article}\n\\begin{document}\n\\input{diagram.pdf_tex}\n\\input{plot.pgf}\n\\input{fig.eps_tex}\n\\end{document}\n", true)]),
            ("let_oldinput_newline", [("\\documentclass{article}\n\\let\\oldinput\\input\n\\begin{document}\nSee \\ref{sec:typo}.\n\\end{document}\n", true)]),
            ("let_oldinput_eq_same_line", [("\\documentclass{article}\n\\let\\oldinput=\\input \\ifx\\input\\undefined\\fi \\string\\input \\noexpand\\input\n\\begin{document}\nSee \\ref{sec:typo}.\n\\end{document}\n", true)]),
            ("after_end_document", [("\\documentclass{article}\n\\begin{document}\nSee \\ref{sec:typo}.\n\\end{document}\n\\input{removed_chapter}\n", true)]),
            ("unused_newcommand_reader", [("\\documentclass{article}\n\\newcommand{\\chap}[1]{\\input{chapters/#1}}\n\\begin{document}\nSee \\ref{sec:typo}.\n\\end{document}\n", true)]),
            ("unused_newdocumentcommand_reader", [("\\documentclass{article}\n\\NewDocumentCommand{\\chap}{m}{\\input{chapters/#1}}\n\\begin{document}\nSee \\ref{sec:typo}.\n\\end{document}\n", true)]),
            ("optional_iffileexists", [("\\documentclass{article}\n\\begin{document}\n\\IfFileExists{opt.tex}{\\input{opt.tex}}{}\n\\end{document}\n", true)]),
            ("cross_file_custom_verbatim", [
                ("\\documentclass{article}\n\\input{preamble}\n\\begin{document}\n\\begin{mycode}\n\\input{fake_example}\n\\end{mycode}\n\\end{document}\n", true),
                ("\\DefineVerbatimEnvironment{mycode}{Verbatim}{}\n", false),
            ]),
        ]
        for (label, docs) in benignCases {
            let sources = docs.map { (text: $0.0, isMain: $0.1, inactiveBranches: [Range<Int>]()) }
            let result = SubmissionBundle.hasUnresolvedOrDynamicIncludes(sources: sources) { _, target in
                target == "preamble"
            }
            XCTAssertFalse(result, "benign case \(label) must keep isProject=true")
        }

        // BLOCK-1 positive cases: genuine dynamic/unresolved includes MUST return true.
        let dynamicCases: [(String, String)] = [
            ("invoked_newcommand_reader", "\\documentclass{article}\n\\newcommand{\\chap}[1]{\\input{chapters/#1}}\n\\begin{document}\n\\chap{intro}\n\\end{document}\n"),
            ("invoked_newdocumentcommand_reader", "\\documentclass{article}\n\\NewDocumentCommand{\\chap}{m}{\\input{chapters/#1}}\n\\begin{document}\n\\chap{intro}\n\\end{document}\n"),
            ("input_at_path", "\\documentclass{article}\n\\makeatletter\\def\\input@path{{sections/}}\\makeatother\n\\begin{document}\n\\input{intro}\n\\end{document}\n"),
            ("foreach_dynamic_input", "\\documentclass{article}\n\\begin{document}\n\\foreach \\x in {a,b}{\\input{\\x}}\n\\end{document}\n"),
            ("unresolved_subfileinclude", "\\documentclass{article}\n\\begin{document}\n\\subfileinclude{missing_chap}\n\\end{document}\n"),
        ]
        for (label, text) in dynamicCases {
            let result = SubmissionBundle.hasUnresolvedOrDynamicIncludes(
                sources: [(text: text, isMain: true, inactiveBranches: [])]
            ) { _, _ in false }
            XCTAssertTrue(result, "dynamic case \(label) must set isProject=false")
        }

        // DEF-1 (MS-01): Unicode NFC vs NFD directory spellings collide on APFS.
        let nfc = "Caf\u{00E9}/a.pdf"
        let nfd = "Cafe\u{0301}/b.pdf"
        let collisions = SubmissionBundle.caseCollidingDirectorySpellings(in: [nfc, nfd, "main.tex"])
        XCTAssertEqual(collisions.count, 1, "NFC/NFD collision must be detected: \(collisions)")
        XCTAssertEqual(collisions.first?.map { Array($0.utf8) }, [Array("Cafe\u{0301}".utf8), Array("Caf\u{00E9}".utf8)])
        XCTAssertEqual(SubmissionBundle.caseCollidingDirectorySpellings(in: ["Caf\u{00E9}/a.pdf", "Caf\u{00E9}/b.pdf"]), [])

        // R20D-03: so do spellings that only full case folding takes for one.
        for pair in [["Stra\u{00DF}e", "strasse"], ["\u{03BB}\u{03CC}\u{03B3}\u{03BF}\u{03C2}", "\u{03BB}\u{03CC}\u{03B3}\u{03BF}\u{03C3}"]] {
            XCTAssertEqual(SubmissionBundle.caseCollidingDirectorySpellings(in: pair.map { $0 + "/a.pdf" }), [pair])
        }

        // DEF-2 (R19M-03): remaining join-hazard edges disable flattening.
        func project(_ files: [(String, String)]) throws -> URL {
            let root = try fixture()
            for (rel, content) in files {
                let url = root.appendingPathComponent(rel)
                try FileManager.default.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
                try content.write(to: url, atomically: true, encoding: .utf8)
            }
            return root
        }
        let joinEdgeCases: [(String, [(String, String)])] = [
            ("comment_only_inline", [
                ("main.tex", "\\documentclass{article}\n\\begin{document}\nBefore\\input{part} after.\n\\end{document}\n"),
                ("part.tex", "% only comment\n"),
            ]),
            ("transitive_trailing_percent", [
                ("main.tex", "\\documentclass{article}\n\\begin{document}\nAccuracy is \\input{a} on the test set.\n\\end{document}\n"),
                ("a.tex", "\\input{b}\n"),
                ("b.tex", "93.2%"),
            ]),
            ("inline_empty", [
                ("main.tex", "\\documentclass{article}\n\\begin{document}\n\\everypar{[P]}Before \\input{empty} after.\n\\end{document}\n"),
                ("empty.tex", ""),
            ]),
            ("inline_leading_blank", [
                ("main.tex", "\\documentclass{article}\n\\begin{document}\nBefore \\input{lead} after.\n\\end{document}\n"),
                ("lead.tex", "\nHello.\n"),
            ]),
            ("braced_empty", [
                ("main.tex", "\\documentclass{article}\n\\begin{document}\n\\textbf{\\input{empty}}\n\\end{document}\n"),
                ("empty.tex", ""),
            ]),
        ]
        for (label, files) in joinEdgeCases {
            let root = try project(files)
            let bin = try fakeLatexpand("cat main.tex", in: root)
            let urls = files.map { root.appendingPathComponent($0.0) }
            XCTAssertNil(
                SubmissionBundle.flatten(root: root, main: urls[0], files: urls, bbl: nil, path: bin),
                "DEF-2 case \(label) must disable flattening"
            )
        }
    }

    // MARK: - Round-20 fixes

    /// The bundle of the `files` as `name: text`, folders as `name/`, and what `changed` told.
    private func bundle(_ files: [(String, String)], listings: [String] = [], in given: URL? = nil) throws -> (texts: [String: String], changes: SubmissionBundle.TextChanges) {
        let root = try given ?? project(files)
        var changes = SubmissionBundle.TextChanges()
        let list = try SubmissionBundle.bundleEntries(
            root: root, main: root.appendingPathComponent("main.tex"), files: files.map { root.appendingPathComponent($0.0) },
            flattened: nil, bbl: nil, listings: listings.map { root.appendingPathComponent($0) }, changed: { changes = $0 }
        )
        for case let .file(folder) in list.map(\.content) where folder.hasDirectoryPath {
            XCTAssertEqual((try? FileManager.default.contentsOfDirectory(atPath: folder.path)) ?? [], [])
            try? FileManager.default.removeItem(at: folder)
        }
        return (Dictionary(uniqueKeysWithValues: list.map {
            if case let .file(folder) = $0.content, folder.hasDirectoryPath { return ($0.path + "/", "") }
            return ($0.path, String(decoding: bytes($0.content), as: UTF8.self))
        }), changes)
    }

    /// R20D-04: what stands behind the `\end{document}` that ends the paper stays out, and nothing else.
    func testNoTextBehindTheEndOfThePaperShips() throws {
        let head = "\\documentclass{article}\n\\begin{document}\nText.\n"
        let end = "\\end{document}"
        for (source, shipped, told) in [
            (head + end + "\nReply to the referees\n", head + end + "\n", true),
            (head + end + " % note\r\n\\section{Old}\r\n", head + end + "\r\n", true),
            (head + "\\begin{verbatim}\n" + end + "\n\\end{verbatim}\n" + end + "\n\\input{old}\n", head + "\\begin{verbatim}\n" + end + "\n\\end{verbatim}\n" + end + "\n", true),
            // Nothing but comments behind it: they go as every comment does.
            (head + end + "\n% Local Variables:\n", head + end + "\n", false),
            (head + end + "\n", head + end + "\n", false),
            (head + end, head + end, false),
            // These do not end the paper.
            (head + "\\verb|" + end + "|\nMore.\n", nil, false),
            (head + "\\newcommand{\\stop}{\n" + end + "\n}\nMore.\n", nil, false),
            (head + "\\ifdraft\n" + end + "\n\\fi\nMore.\n" + end + "\n", nil, false),
            (head + "\\begin{sample}\n" + end + "\n\\end{sample}\nMore.\n", nil, false),
        ] as [(String, String?, Bool)] {
            let result = try bundle([("main.tex", source), ("ch.tex", head + end + "\nA chapter goes on\n")])
            XCTAssertEqual(result.texts["main.tex"], shipped ?? source, source)
            XCTAssertEqual(result.changes.cutAfterEnd, told, source)
            XCTAssertEqual(result.texts["ch.tex"], head + end + "\nA chapter goes on\n")
        }
        // A paper that prints its own source, and one whose `%` may print.
        let own = head + "\\lstinputlisting{main.tex}\n" + end + "\nBehind % note\n"
        XCTAssertEqual(try bundle([("main.tex", own)], listings: ["main.tex"]).texts["main.tex"], own)
        let percent = head + "{\\catcode`\\%=12 50% kept\n}\n" + end + "\n"
        XCTAssertEqual(try bundle([("main.tex", percent + "Behind\n")]).texts["main.tex"], percent)
    }

    /// R20D-04: where the end of the paper is in doubt the text behind it ships, and the report says so.
    func testTextThatStaysBehindTheEndIsReported() throws {
        let head = "\\documentclass{article}\n\\begin{document}\nText.\n"
        let end = "\\end{document}\n"
        for (source, kept) in [
            // TeX accepts a group that the body leaves open.
            (head + "{\\bf open\n" + end + "Old draft\n", true),
            (head + "{\\bf open\n" + end + "Old draft\n%" + end, true),
            (head + "{\\bf open\n" + end + "% Local Variables:\n\n", false),
            (head + "{\\bf open\n" + end, false),
            (head + end + "Cut\n", false),
            // An earlier `\end{document}` that does not end the paper.
            (head + "\\ifdraft\n" + end + "\\fi\nMore.\n" + end, false),
            (head + "{\\bf open\n" + end + "\\begin{verbatim}\n" + end + "\\end{verbatim}\nOld\n", true),
            ("A file without an end\n", false),
        ] {
            for flattened in [nil, source.replacingOccurrences(of: "Cut\n", with: "")] {
                let root = try project([("main.tex", source)])
                let main = root.appendingPathComponent("main.tex")
                var changes = SubmissionBundle.TextChanges()
                let list = try SubmissionBundle.bundleEntries(
                    root: root, main: main, files: [main], flattened: flattened, bbl: nil, changed: { changes = $0 }
                )
                XCTAssertEqual(changes.keptAfterEnd, kept, source)
                XCTAssertEqual(changes.cutAfterEnd, source.hasSuffix("Cut\n"), source)
                XCTAssertEqual(entries(list)["main.tex"]?.contains("Old"), kept, source)
            }
        }
        // Bytes that are not UTF-8 ship as they are.
        let root = try project([("main.tex", "")])
        let main = root.appendingPathComponent("main.tex")
        try Data((head + end).utf8 + [0xE9, 0x0A]).write(to: main)
        var changes = SubmissionBundle.TextChanges()
        _ = try SubmissionBundle.bundleEntries(root: root, main: main, files: [main], flattened: nil, bbl: nil, changed: { changes = $0 })
        XCTAssertTrue(changes.keptAfterEnd)
    }

    /// R20D-04: `\iffalse … \fi` ships without its text, so TeX reads what it read before,
    /// and stays as written where its end is in doubt.
    func testNoTextThatIffalseHidesShips() throws {
        let cases: [(source: String, shipped: String?)] = [
            ("a \\iffalse old claim \\fi b\n", "a \\iffalse\\fi b\n"),
            ("a\\iffalse old\\fi{}b\n", "a\\iffalse\\fi{}b\n"),
            ("a\n\\iffalse\n\nold % \\fi\n\n\\fi\nb\n", "a\n\\iffalse\\fi\nb\n"),
            ("\\iffalse old \\else live \\fi b\n", "\\iffalse\\else live \\fi b\n"),
            ("\\footnote{a\\iffalse {\\bf old} $x \\iff y$ \\{ \\fi}\n", "\\footnote{a\\iffalse\\fi}\n"),
            ("\\iffalse one \\fi \\iffalse two \\fi\n", "\\iffalse\\fi \\iffalse\\fi\n"),
            ("\\verb|\\iffalse| shown \\verb|\\fi| \\iffalse old \\fi\n", "\\verb|\\iffalse| shown \\verb|\\fi| \\iffalse\\fi\n"),
            ("\\iffalse \\ifnum1=1 a \\else b \\fi c \\fi\n", "\\iffalse\\fi\n"),
            ("\\iffalse \\csname fi\\endcsname c \\fi\n", "\\iffalse\\fi\n"),
            ("\\iffalse \\ifcustom a \\fi c \\fi\n", nil),
            ("{\\iffalse{\\fi a}\n", nil),
            ("\\expandafter\\iffalse a\\fi b\n", nil),
            ("\\iffalse\n\\begin{verbatim}\n\\fi\n\\end{verbatim}\n\\fi\n", nil),
            ("\\begin{verbatim}\n\\iffalse shown \\fi\n\\end{verbatim}\n", nil),
            ("\\begin{code}\n\\iffalse shown \\fi\n\\end{code}\n", nil),
            ("\\newcommand{\\hide}{\\iffalse}\\newcommand{\\shown}{\\fi}\n\\hide a \\fi b\n", nil),
            ("\\newif\\ifdraft\\let\\ifpaper\\iffalse \\ifpaper a \\fi\\ifdraft b \\fi\n", nil),
            ("\\makeatletter\\iffalse@x a \\fi b\\fi@x\\makeatother\n", nil),
            ("\\iffalse never closed\n", nil),
        ]
        for (source, shipped) in cases {
            for file in ["main.tex", "ch.tex"] {
                let other = file == "main.tex" ? "ch.tex" : "main.tex"
                let result = try bundle([(file, source), (other, "Text\n"), ("defs.sty", "\\lstnewenvironment{code}{}{}\n")])
                XCTAssertEqual(result.texts[file], SubmissionBundle.stripComments(shipped ?? source, verbatimEnvironments: ["code"]), source)
                XCTAssertEqual(result.changes.emptiedBlocks > 0, shipped != nil, source)
            }
        }
        XCTAssertEqual(try bundle([("main.tex", cases[5].source), ("ch.tex", cases[0].source)]).changes.emptiedBlocks, 3)
    }

    /// R20D-04: the flattener gets the same text, so an input that only hidden text
    /// names is no part of the paper, and the report counts the same.
    func testAFlattenedPaperHoldsNoUnreadText() throws {
        let files = [("main.tex", "\\begin{document}\n\\input{ch}\n\\end{document}\nBehind\n"),
                     ("ch.tex", "A \\iffalse \\input{old} hidden \\fi b\n"), ("old.tex", "Old\n")]
        let root = try project(files)
        let main = root.appendingPathComponent("main.tex"), urls = files.map { root.appendingPathComponent($0.0) }
        let flattened = try XCTUnwrap(SubmissionBundle.flatten(
            root: root, main: main, files: urls, bbl: nil, path: try fakeLatexpand("/usr/bin/sed 's/\\\\input{ch}/Ch/' main.tex; /bin/cat ch.tex", in: root)
        ))
        XCTAssertFalse(flattened.contains("Behind") || flattened.contains("hidden"), flattened)
        var changes = SubmissionBundle.TextChanges()
        let result = entries(try SubmissionBundle.bundleEntries(
            root: root, main: main, files: urls, flattened: flattened, bbl: nil, changed: { changes = $0 }))
        XCTAssertEqual(result.keys.sorted(), ["main.tex", "old.tex"], "only `ch` is in the flattened text")
        XCTAssertTrue(changes.cutAfterEnd)
        XCTAssertEqual(changes.emptiedBlocks, 1)
        XCTAssertEqual(changes.keptComments, 0)
    }

    /// R20D-15: comments in front of the place where the main file itself gives `%` a new
    /// meaning go; behind it, and wherever a macro or another file does it, they stay and count.
    func testCommentsBeforeAPercentChangeGoAndTheOthersCount() throws {
        let change = "\\catcode`\\%=12 50% kept\n\\catcode`\\%=14\n"
        let before = "% private\n\\iffalse old \\fi Text % note\n", stripped = "\\iffalse\\fi Text %\n"
        let result = try bundle([("main.tex", before + change + "More % last\n%\n"), ("ch.tex", "Ch % one\n% two\n")])
        XCTAssertEqual(result.texts, ["main.tex": stripped + change + "More % last\n%\n", "ch.tex": "Ch % one\n% two\n"])
        // Read as a comment, the printed `% kept` counts too.
        XCTAssertEqual(result.changes.keptComments, 4)
        XCTAssertEqual(try bundle([("main.tex", before + "\\MakeShortVerb{\\|} |50 % x|\n")]).texts["main.tex"], stripped + "\\MakeShortVerb{\\|} |50 % x|\n")

        let macro = "\\newcommand{\\pc}{\\catcode`\\%=12\\relax}\n"
        for files in [
            [("main.tex", before + macro + "More % last\n")],
            [("main.tex", before + "{\\catcode`\\%=12 50% kept}\n")],
            [("main.tex", before + "\\NewDocumentCommand{\\x}\n  % a listing\n  {v}{}\n\\x|50 % kept|\n" + change)],
            [("main.tex", before + "\\input{setup}\n" + change), ("setup.tex", change)],
            [("main.tex", before + "\\usepackage{setup}\n" + change), ("setup.sty", macro)],
        ] {
            let kept = try bundle(files)
            XCTAssertEqual(kept.texts, Dictionary(uniqueKeysWithValues: files), files[0].1)
            XCTAssertGreaterThanOrEqual(kept.changes.keptComments, 3, files[0].1)
        }
        // Behind the end of the paper nothing changes a meaning.
        XCTAssertEqual(try bundle([("main.tex", "\\begin{document}\nA % note\n\\end{document}\n" + change)]).texts["main.tex"],
                       "\\begin{document}\nA %\n\\end{document}\n")
    }

    /// R21D-02: TeX prints a `%` in these arguments, wherever they start and end; behind them,
    /// and in the arguments that only look alike, it still starts a comment.
    func testTextBehindAPrintedPercentStays() {
        let unclosed = String(repeating: "\\url{\n\\href[\n\\index{\n", count: 10_000)
        let cases: [(String, String)] = [
            ("\\bibitem{a} \\href\n  {https://x.org/?a=1%26b=2}\n  {A} % drop\n", "\\bibitem{a} \\href\n  {https://x.org/?a=1%26b=2}\n  {A} %\n"),
            ("\\href % drop\n% drop\n[page=2,\n pdfnewwindow] % drop\n{https://x.org/a%20b}{A}\n", "\\href %\n[page=2,\n pdfnewwindow] %\n{https://x.org/a%20b}{A}\n"),
            ("\\href{https://x.org/\\}%20b}{A} % drop\r\n", "\\href{https://x.org/\\}%20b}{A} %\r\n"),
            ("\\url\n{https://x.org/a%20b\n%20c} % drop\n", "\\url\n{https://x.org/a%20b\n%20c} %\n"),
            ("\\index{80% rule}\\glossary{5% off} text % drop\n", "\\index{80% rule}\\glossary{5% off} text %\n"),
            ("\\index[names]{100% {\\bf x}|see{y}}% drop\n", "\\index[names]{100% {\\bf x}|see{y}}%\n"),
            ("\\index{rule} text % drop }\n", "\\index{rule} text %\n"),
            ("\\psfrag{N 80% F}[l][l]{$N$ % drop\n}\n\\psfrag*{% x}{x}% drop\n", "\\psfrag{N 80% F}[l][l]{$N$ %\n}\n\\psfrag*{% x}{x}%\n"),
            ("\\hyperref{https://x.org/a%20b}{}{}{text % drop\n} % drop\n", "\\hyperref{https://x.org/a%20b}{}{}{text %\n} %\n"),
            ("\\hyperref[sec:a]{text % drop\n} % drop\n", "\\hyperref[sec:a]{text %\n} %\n"),
            ("\\path[draw] % drop\n  (0,0) node {a % drop\n};\n\\path\n  (0,0) -- (1,1); % drop\n", "\\path[draw] %\n  (0,0) node {a %\n};\n\\path\n  (0,0) -- (1,1); %\n"),
            // A blank line ends the paragraph, and with it an argument that is not closed.
            ("\\index{open\n\nnext} % drop\n\\indexes{a % drop\n}\n", "\\index{open\n\nnext} %\n\\indexes{a %\n}\n"),
            ("\\path\n {[draw] (0,0) -- (1,1) % drop\n };\n", "\\path\n {[draw] (0,0) -- (1,1) %\n };\n"),
            // A command that is being defined takes no argument there.
            ("\\renewcommand*\\index[1]{% drop\n x}\\def\\url#1{% drop\n#1}\\newcommand\n\\doi[1]{% drop\n#1}\n", "\\renewcommand*\\index[1]{%\n x}\\def\\url#1{%\n#1}\\newcommand\n\\doi[1]{%\n#1}\n"),
            ("\\let\\old=\\index\n{\\small % drop\n}\\let\\a\\b \\index{80% rule} % drop\n", "\\let\\old=\\index\n{\\small %\n}\\let\\a\\b \\index{80% rule} %\n"),
            (unclosed, unclosed),
        ]
        for (input, expected) in cases {
            let stripped = SubmissionBundle.stripComments(input)
            XCTAssertEqual(stripped, expected, String(input.prefix(200)))
            XCTAssertEqual(SubmissionBundle.stripComments(stripped), stripped, String(input.prefix(200)))
        }
        // Many comments that stay, and many options in one another, are read once.
        let long = "{\n" + String(repeating: "\\x{80% rule}\n", count: 100_000)
        XCTAssertEqual(SubmissionBundle.stripComments(long, kept: {}), long)
        let nested = String(repeating: "\\index[", count: 20_000) + "]"
        XCTAssertEqual(SubmissionBundle.stripComments(nested), nested)
    }

    /// R21D-02: a printed `%` hides no file named behind its argument on the same line.
    func testAScanSeesTheTextBehindAPrintedPercent() {
        for (source, seen) in [
            ("\\index{80% rule}\\input{ch}\n", "\\index{80      }\\input{ch}\n"),
            ("\\href\n  {https://x.org/a%20é\nb}{A}\\input{ch} % \\input{no}\n", "\\href\n  {https://x.org/a   é\nb}{A}\\input{ch} % \\input{no}\n"),
            ("\\section{A\\index{b % \\input{no}\n}}\n", "\\section{A\\index{b             \n}}\n"),
            ("\\verb|\\index{80% rule}| % \\index{80% rule}\n", nil),
        ] as [(String, String?)] {
            XCTAssertEqual(SubmissionBundle.blankingPrintedPercents(source), seen, source)
        }
    }

    /// R21D-02: a command nobody knows may print its `%` too. When the text lacks the brace that a
    /// comment closes, the comment stays and counts; comments of a text with even braces go.
    func testACommentThatHoldsAMissingBraceStays() throws {
        let macro = "\\newcommand{\\a}[1]{% old: \\b{#1}}\n  \\c{#1}% \\end{b}}\n\n  {\\d}%}\n}\n% \\begin{foo}{\n"
        let macroStripped = "\\newcommand{\\a}[1]{%\n  \\c{#1}%\n\n  {\\d}%\n}\n"
        for (source, shipped, kept) in [
            ("Private % note\n\\mycmd{80% rule} more\n% note }\n\nMore % } note\n", "Private %\n\\mycmd{80% rule} more\n% note }\n\nMore %\n", 2),
            ("{\\small\n\n\\mycmd{80% rule}\n} % note\n", "{\\small\n\n\\mycmd{80% rule}\n} %\n", 1),
            ("\\mycmd{a%20b}{%\n  text % note\n}\n", "\\mycmd{a%20b}{%\n  text %\n}\n", 1),
            ("\\mycmd{80% \\{rule\\}}\n\\{ % \\}\n", "\\mycmd{80% \\{rule\\}}\n\\{ %\n", 1),
            (macro, macroStripped, 0),
            // Removing a line with as many braces of each kind loses none.
            ("\\two{\n a\n% }{ note\n b\n}{c}\n", "\\two{\n a\n b\n}{c}\n", 0),
            ("\\mycmd{80% a}{b\n}\n", "\\mycmd{80% a}{b\n}\n", 1),
            // TeX may see a comment in an argument that another command has read, and in TikZ's `\path {`.
            ("\\section{A\\index{b % note\n}}\n", "\\section{A\\index{b % note\n}}\n", 1),
            ("\\footnote{\\url\n{https://x.org/% note\na\\%b\n%\nc}}\n", "\\footnote{\\url\n{https://x.org/% note\na\\%b\n%\nc}}\n", 1),
            ("\\path {(0,0) % note\n };\n", "\\path {(0,0) % note\n };\n", 1),
            ("\\index{80% rule\nb}{\\url{https://x.org/a%20b} \\index{80% rule}\n}\n", "\\index{80% rule\nb}{\\url{https://x.org/a%20b} \\index{80% rule}\n}\n", 0),
            ("\\{ {a} % } note\n\\verb|{| % } note\n{b \\{ % \\} note\n}\n", "\\{ {a} %\n\\verb|{| %\n{b \\{ %\n}\n", 0),
        ] {
            let result = try bundle([("main.tex", "\\input{ch}\n"), ("ch.tex", source)])
            XCTAssertEqual(result.texts["ch.tex"], shipped, source)
            XCTAssertEqual(result.changes.keptComments, kept, source)
        }
        // A commented-out bibliography is taken out before latexpand runs; the other comments of the file stay.
        let text = "\\mycmd{80% rule}\n%\\bibliography{old}\n\\bibliography{refs}\n"
        let root = try project([("main.tex", text), ("main.bbl", "\\begin{thebibliography}{1}\\end{thebibliography}\n")])
        let main = root.appendingPathComponent("main.tex")
        for (source, shipped, kept) in [
            (text, "\\mycmd{80% rule}\n\\bibliography{refs}\n", 1),
            ("{\\bf a % } \\bibliography{old}\n" + text, "{\\bf a %\n\\mycmd{80%\n\\bibliography{refs}\n", 0),
        ] {
            try Data(source.utf8).write(to: main)
            let flattened = try XCTUnwrap(SubmissionBundle.flatten(
                root: root, main: main, files: [main], bbl: root.appendingPathComponent("main.bbl"), path: try fakeLatexpand("/bin/cat main.tex", in: root)
            ))
            var changes = SubmissionBundle.TextChanges()
            let entries = try SubmissionBundle.bundleEntries(root: root, main: main, files: [main], flattened: flattened, bbl: nil, changed: { changes = $0 })
            XCTAssertEqual(entries.map { String(decoding: bytes($0.content), as: UTF8.self) }, [shipped])
            XCTAssertEqual(changes.keptComments, kept)
        }
    }

    /// R20D-17: `dir/../file` opens only where `dir` is, so the bundle holds it, empty.
    func testFoldersANamePassesThroughShipEmpty() throws {
        let files = [("main.tex", ""), ("runs/shared.dat", "Data\n"), ("other.dat", "Data\n")]
        func folders(_ main: String, recorder: String? = nil) throws -> [String] {
            let root = try project(files + [("main.tex", main), ("runs/a/unused.txt", "x"), ("my runs/b/unused.txt", "x"), ("empty/c.txt", "x")])
            try recorder?.write(to: root.appendingPathComponent("main.fls"), atomically: true, encoding: .utf8)
            return try bundle(files, in: root).texts.keys.filter { $0.hasSuffix("/") }.sorted()
        }
        XCTAssertEqual(try folders("\\input{runs/a/../shared.dat}\n"), ["runs/a/"])
        XCTAssertEqual(try folders("\\input runs/a/../shared.dat\n"), ["runs/a/"])
        XCTAssertEqual(try folders("\\input{\"./my runs//b/../../other.dat\"}\n"), ["my runs/b/"])
        XCTAssertEqual(try folders("\\graphicspath{{empty/../runs/a/../}}\n"), ["empty/", "runs/a/"])
        // The name a macro makes is in the recorder.
        let macro = "\\def\\r{runs/a}\\input{\\r/../shared.dat}\n"
        XCTAssertEqual(try folders(macro), [])
        XCTAssertEqual(try folders(macro, recorder: "PWD /x\nINPUT ./runs/a/../shared.dat\nINPUT empty/../gone.dat\nOUTPUT empty/../other.dat\n"), ["runs/a/"])
        for none in [
            "\\input{runs/shared.dat}\n",                 // no `..`
            "\\input{runs/../other.dat}\n",               // the folder is there through `runs/shared.dat`
            "\\input{runs/gone/../shared.dat}\n",         // nor does it exist here
            "\\input{/runs/a/../shared.dat}\n", "\\input{../outside/../x.dat}\n",
            "% \\input{runs/a/../shared.dat}\n", "\\verb|runs/a/../shared.dat|\n",
        ] {
            XCTAssertEqual(try folders(none), [], none)
        }
        XCTAssertEqual(try folders("\\input{runs/a/../../../x/../y.dat}\n"), ["runs/a/"], "nothing outside the bundle")

        // A folder in another spelling than a file's would refuse the export of a paper that works here.
        let root = try project(files + [("main.tex", "\\input{Runs/a/../shared.dat}\n"), ("runs/a/unused.txt", "x")])
        let upper = root.appendingPathComponent("Runs/a")
        // On case-sensitive file systems (Linux) the paper needs that folder.
        if !FileManager.default.fileExists(atPath: upper.path) {
            try FileManager.default.createDirectory(at: upper, withIntermediateDirectories: true)
        }
        XCTAssertEqual(try bundle(files, in: root).texts.keys.sorted(), ["main.tex", "other.dat", "runs/shared.dat"])
    }

    /// R20D-17: the archive holds the empty folder, and the report counts files.
    func testTheArchiveHoldsAnEmptyFolder() throws {
        #if os(macOS)
        let root = try project([("main.tex", "\\begin{document}\n\\input{runs/a/../shared.dat}\n\\end{document}\nBehind\n"),
                                ("runs/shared.dat", "Data\n"), ("runs/a/unused.txt", "x")])
        let out = try project([("keep", "")])
        let zip = out.appendingPathComponent("b.zip"), unzipped = out.appendingPathComponent("unzipped")
        let report = try SubmissionBundle.export(
            root: root, main: root.appendingPathComponent("main.tex"), files: ["main.tex", "runs/shared.dat"].map { root.appendingPathComponent($0) },
            missingFigures: [], destination: zip, path: "/nonexistent"
        )
        XCTAssertEqual(report.files, 2)
        XCTAssertTrue(report.text.cutAfterEnd)
        let ditto = try Process.run(URL(fileURLWithPath: "/usr/bin/ditto"), arguments: ["-x", "-k", zip.path, unzipped.path])
        ditto.waitUntilExit()
        XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: unzipped.appendingPathComponent("runs/a").path), [])
        XCTAssertEqual(try String(contentsOf: unzipped.appendingPathComponent("runs/a/../shared.dat"), encoding: .utf8), "Data\n")
        #endif
    }

    /// R20D-23: latexpand gets each `\input{…}` that a blank or a line end follows with
    /// `\detokenize{}` behind it, which keeps the space TeX makes there.
    func testTheSpaceAfterAnInputSurvivesFlattening() throws {
        let mark = "\\detokenize{}"
        for (line, staged) in [
            ("\\input{part}\n", "\\input{part}\(mark)\n"),
            ("  \\input{part}  \r\n", "  \\input{part}\(mark)  \r\n"),
            ("% whole line\n\\input{part} % note\n", "% whole line\n\\input{part}\(mark) % note\n"),
            ("Text \\input{part} and more\n", "Text \\input{part}\(mark) and more\n"),
            ("{\\small \\input{part}\n}\n", "{\\small \\input{part}\(mark)\n}\n"),
            // No space there, or one that latexpand keeps.
            ("\\input{part}% note\n", nil), ("\\input{part}.\n", nil), ("\\input part\n", nil), ("\\include{part}\n", nil),
            ("% \\input{part}\n", nil),
            // latexpand leaves this one in the text.
            ("\\input{symbols}\n", nil),
            // tabularray would make a row of it.
            ("\\begin{longtblr}{ll}\n\\input{part}\n\\end{longtblr}\n", nil),
        ] as [(String, String?)] {
            let root = try project([("main.tex", "\\input{part}\n\\begin{document}\n" + line + "\\end{document}\n"), ("part.tex", "Part\n")])
            let out = SubmissionBundle.flatten(
                root: root, main: root.appendingPathComponent("main.tex"), files: ["main.tex", "part.tex"].map { root.appendingPathComponent($0) },
                bbl: nil, path: try fakeLatexpand("/usr/bin/sed 's/input\\([ {]\\)part/XX\\1part/;s/include{/YY{/' main.tex", in: root)
            )
            XCTAssertEqual(out?.replacingOccurrences(of: "\\XX", with: "\\input").replacingOccurrences(of: "\\YY", with: "\\include"),
                           "\\input{part}\n\\begin{document}\n" + (staged ?? line) + "\\end{document}\n", line)
        }
    }

    /// R24D-02: `\iffalse \csname...\endcsname \ifmmode ... \fi` and `\unless\iftrue` strip cleanly,
    /// while `\unless\iffalse`, prefixed openers, and redefined openers stay safe.
    func testR24D02CsnameAndUnlessIftrueStripping() throws {
        // Vector B: `\iffalse` containing `\csname...\endcsname \ifmmode ... \fi` strips everything until the outer `\fi`.
        let vecB = "\\documentclass{article}\n\\begin{document}\nLIVEOUTSIDE\n\\iffalse \\csname small\\endcsname \\ifmmode x\\fi\nSECRET_AFTER_CSNAME_IF\n\\input{secret}\\fi\n\\end{document}\n"
        let resB = try bundle([("main.tex", vecB), ("secret.tex", "CONFIDENTIAL\n")])
        XCTAssertFalse(resB.texts["main.tex"]?.contains("SECRET_AFTER_CSNAME_IF") ?? true)
        XCTAssertFalse(resB.texts["main.tex"]?.contains("\\input{secret}") ?? true)
        XCTAssertTrue(resB.texts["main.tex"]?.contains("LIVEOUTSIDE") ?? false)
        XCTAssertEqual(resB.changes.emptiedBlocks, 1)

        // Vector C: `\unless\iftrue` (with or without comments) strips dead branch while keeping `\else` live.
        let vecC = "\\documentclass{article}\n\\begin{document}\n\\unless\\iftrue\nSECRET_UNLESS_DRAFT\n\\input{secret}\n\\else\n\\input{live}\n\\fi\n\\end{document}\n"
        let resC = try bundle([("main.tex", vecC), ("secret.tex", "CONFIDENTIAL\n"), ("live.tex", "LIVE\n")])
        XCTAssertFalse(resC.texts["main.tex"]?.contains("SECRET_UNLESS_DRAFT") ?? true)
        XCTAssertFalse(resC.texts["main.tex"]?.contains("\\input{secret}") ?? true)
        XCTAssertTrue(resC.texts["main.tex"]?.contains("\\input{live}") ?? false)
        XCTAssertEqual(resC.changes.emptiedBlocks, 1)

        let vecCComment = "\\unless % flip\n  \\iftrue\nSECRET_COMMENTED\n\\fi\n"
        let resCComment = try bundle([("main.tex", vecCComment)])
        XCTAssertFalse(resCComment.texts["main.tex"]?.contains("SECRET_COMMENTED") ?? true)
        XCTAssertEqual(resCComment.changes.emptiedBlocks, 1)

        // `\unless\iffalse` keeps its active branch intact.
        let vecCFalse = "\\unless\\iffalse\nLIVE_UNLESS_FALSE\n\\else\nELSE_BODY\n\\fi\n"
        let resCFalse = try bundle([("main.tex", vecCFalse)])
        XCTAssertTrue(resCFalse.texts["main.tex"]?.contains("LIVE_UNLESS_FALSE") ?? false)
        XCTAssertEqual(resCFalse.changes.emptiedBlocks, 0)

        // Safety guards: prefixed or redefined `\iftrue`/`\unless`/`\iffalse` stay untouched.
        for guarded in [
            "\\expandafter\\unless\\iftrue SECRET \\fi\n",
            "\\unless\\unless\\iftrue SECRET \\fi\n",
            "\\def\\iftrue{}\\unless\\iftrue SECRET \\fi\n",
            "\\let\\unless\\relax\\unless\\iftrue SECRET \\fi\n",
            "\\renewcommand{\\iftrue}{}\\unless\\iftrue SECRET \\fi\n",
            "\\def\\iffalse{}\\iffalse SECRET \\fi\n",
        ] {
            let res = try bundle([("main.tex", guarded)])
            XCTAssertTrue(res.texts["main.tex"]?.contains("SECRET") ?? false, guarded)
            XCTAssertEqual(res.changes.emptiedBlocks, 0, guarded)
        }
    }

    /// R25D-01: skipped `\iffalse` / `\unless\iftrue` branches containing `\let`, `\string`,
    /// `\ifx`, or `\ifdefined` before a conditional token count nested conditionals lexically,
    /// stripping confidential text/inputs without dropping live content.
    func testR25D01SkippedConditionalsCountNestedTokensLexically() throws {
        let skippedFixtures: [(name: String, block: String)] = [
            ("iffalse_let", "\\iffalse\n\\let\\foo\\iftrue\n\\fi\nSECRETTEXT\n\\input{secret}\n\\fi"),
            ("iffalse_string", "\\iffalse\n\\string\\iftrue\n\\fi\nSECRETTEXT\n\\input{secret}\n\\fi"),
            ("iffalse_ifx", "\\iffalse\n\\ifx\\foo\\iftrue\n\\fi\n\\fi\nSECRETTEXT\n\\input{secret}\n\\fi"),
            ("iffalse_ifdefined", "\\iffalse\n\\ifdefined\\iftrue\n\\fi\n\\fi\nSECRETTEXT\n\\input{secret}\n\\fi"),
            ("unless_iftrue_let", "\\unless\\iftrue\n\\let\\foo\\iftrue\n\\fi\nSECRETTEXT\n\\input{secret}\n\\fi"),
        ]
        for (name, block) in skippedFixtures {
            let main = "\\documentclass{article}\n\\begin{document}\nLIVEOUTSIDE\n\(block)\n\\end{document}\n"
            let res = try bundle([("main.tex", main), ("secret.tex", "CONFIDENTIAL\n")])
            let shipped = try XCTUnwrap(res.texts["main.tex"], name)
            XCTAssertFalse(shipped.contains("SECRETTEXT"), name)
            XCTAssertFalse(shipped.contains("\\input{secret}"), name)
            XCTAssertTrue(shipped.contains("LIVEOUTSIDE"), name)
            XCTAssertEqual(res.changes.emptiedBlocks, 1, name)
        }

        // `iffalse_let` with `\end{document}` inside the skipped branch must strip the dead block and keep live `\input{live}`.
        let endDocMain = """
        \\documentclass{article}
        \\begin{document}
        \\iffalse
        \\let\\foo\\iftrue
        \\fi
        \\end{document}
        \\fi
        \\input{live}
        \\end{document}

        """
        let endDocRes = try bundle([("main.tex", endDocMain), ("live.tex", "LIVE\n")])
        let endDocShipped = try XCTUnwrap(endDocRes.texts["main.tex"])
        XCTAssertTrue(endDocShipped.contains("\\input{live}"), endDocShipped)
        XCTAssertFalse(endDocShipped.contains("\\let\\foo\\iftrue"), endDocShipped)
        XCTAssertEqual(endDocRes.changes.emptiedBlocks, 1)

        // Active-mode controls: operand conditionals at top level must NOT strip following live sections/inputs.
        for control in [
            "\\documentclass{article}\n\\begin{document}\n\\let\\foo\\iftrue\n\\section{Live}\n\\input{live}\n\\end{document}\n",
            "\\documentclass{article}\n\\begin{document}\n\\ifx\\foo\\iftrue\n\\section{Live}\n\\input{live}\n\\fi\n\\end{document}\n",
            "\\documentclass{article}\n\\begin{document}\n\\string\\iftrue\n\\section{Live}\n\\input{live}\n\\end{document}\n",
            "\\documentclass{article}\n\\begin{document}\n\\ifdefined\\iftrue\n\\section{Live}\n\\input{live}\n\\fi\n\\end{document}\n",
            "\\documentclass{article}\n\\begin{document}\n\\expandafter\\let\\csname iffoo\\endcsname\\iffalse\n\\section{Live}\n\\input{live}\n\\end{document}\n",
        ] {
            let res = try bundle([("main.tex", control), ("live.tex", "LIVE\n")])
            let shipped = try XCTUnwrap(res.texts["main.tex"], control)
            XCTAssertTrue(shipped.contains("\\section{Live}"), control)
            XCTAssertTrue(shipped.contains("\\input{live}"), control)
            XCTAssertEqual(res.changes.emptiedBlocks, 0, control)
        }
    }

    /// R26D-03, R26D-04, R26D-05: SubmissionBundle stays in lockstep with `LanguageIndex.texConditionalPrimitives`,
    /// preserves live text across delimited/`@`-macro `\def`s and active `\else`/`\fi` operands,
    /// strips skipped branches containing all 8 added primitives, and matches real `pdflatex` output.
    func testR26D03_04_05SubmissionBundleParityAndLivePdflatex() throws {
        // R26D-05: prevent drift between `SubmissionBundle.primitiveConditionals` and `LanguageIndex.texConditionalPrimitives`.
        XCTAssertEqual(SubmissionBundle.primitiveConditionals, LanguageIndex.texConditionalPrimitives)
        XCTAssertEqual(SubmissionBundle.primitiveConditionals.count, 28)
        for prim in [
            "ifincsname", "ifpdfprimitive", "ifpdfabsnum", "ifpdfabsdim",
            "ifprimitive", "ifabsnum", "ifabsdim", "ifcondition",
        ] {
            XCTAssertTrue(SubmissionBundle.primitiveConditionals.contains(prim), prim)
        }

        // R26D-03: delimited `\def` and `@`-macro `\def` must NOT erase live text or drop live inputs.
        let delimMain = "\\documentclass{article}\n\\begin{document}\n\\def\\mya(\\iffalse){ok}LIVERESULTS\\input{live}\\def\\myb(\\fi){ok}\n\\end{document}\n"
        let delimRes = try bundle([("main.tex", delimMain), ("live.tex", "LIVEFILE\n")])
        let delimOut = try XCTUnwrap(delimRes.texts["main.tex"])
        XCTAssertEqual(delimRes.changes.emptiedBlocks, 0)
        XCTAssertTrue(delimOut.contains("LIVERESULTS"), delimOut)
        XCTAssertTrue(delimOut.contains("\\input{live}"), delimOut)

        let atMain = "\\documentclass{article}\n\\begin{document}\n\\makeatletter\n\\def\\my@hide{\\iffalse}\nLIVERESULTS\n\\input{live}\n\\def\\my@end{\\fi}\n\\makeatother\n\\end{document}\n"
        let atRes = try bundle([("main.tex", atMain), ("live.tex", "LIVEFILE\n")])
        let atOut = try XCTUnwrap(atRes.texts["main.tex"])
        XCTAssertEqual(atRes.changes.emptiedBlocks, 0)
        XCTAssertTrue(atOut.contains("LIVERESULTS"), atOut)
        XCTAssertTrue(atOut.contains("\\input{live}"), atOut)

        // R26D-03 defense-in-depth: `hidesSurely` directly rejects `\iffalse` / `\unless\iftrue` inside `\def`/`\gdef`/`\edef`/`\xdef` headers.
        for (src, opener) in [
            ("\\def\\mya(\\iffalse){ok}LIVERESULTS\\def\\myb(\\fi){ok}\n", "\\iffalse"),
            ("\\gdef\\mya(\\unless\\iftrue){ok}LIVERESULTS\\gdef\\myb(\\fi){ok}\n", "\\iftrue"),
            ("\\edef\\mya(\\{\\iffalse){ok}LIVERESULTS\\edef\\myb(\\fi){ok}\n", "\\iffalse"),
            ("\\xdef\\mya(% {\n\\iffalse){ok}LIVERESULTS\\xdef\\myb(\\fi){ok}\n", "\\iffalse"),
        ] {
            let raw = Array(src.utf8)
            let start = try XCTUnwrap(src.range(of: opener)).upperBound
            let end = try XCTUnwrap(src.range(of: "\\fi", range: start..<src.endIndex)).lowerBound
            let range = src.utf8.distance(from: src.startIndex, to: start)..<src.utf8.distance(from: src.startIndex, to: end)
            XCTAssertFalse(SubmissionBundle.hidesSurely(range, raw, code: raw), src)
        }
        // Control: `\let\mydef\def` before a real `\iffalse` still allows stripping.
        let letDefRes = try bundle([("main.tex", "\\let\\mydef\\def\n\\iffalse\nDEADSECRET\n\\fi\nLIVE\n")])
        XCTAssertEqual(letDefRes.changes.emptiedBlocks, 1)
        XCTAssertFalse(letDefRes.texts["main.tex"]?.contains("DEADSECRET") ?? true)
        XCTAssertTrue(letDefRes.texts["main.tex"]?.contains("LIVE") ?? false)

        // R26D-04: active `\let\myelse\else` and `\let\myfi\fi` preserve live text and do not break branches.
        let letElseMain = "\\documentclass{article}\n\\begin{document}\n\\iftrue\n\\let\\myelse\\else\nLIVERESULTS\n\\input{live}\n\\else\nDEADDRAFT\n\\input{secret}\n\\fi\n\\end{document}\n"
        let letElseRes = try bundle([("main.tex", letElseMain), ("live.tex", "LIVEFILE\n"), ("secret.tex", "SECRETFILE\n")])
        let letElseOut = try XCTUnwrap(letElseRes.texts["main.tex"])
        XCTAssertTrue(letElseOut.contains("LIVERESULTS"), letElseOut)
        XCTAssertTrue(letElseOut.contains("\\input{live}"), letElseOut)

        // R26D-05: all 8 newly added primitives inside `\iffalse` strip `SECRETTEXT` and preserve `LIVEAFTER`.
        for prim in [
            "ifincsname", "ifpdfprimitive", "ifpdfabsnum", "ifpdfabsdim",
            "ifprimitive", "ifabsnum", "ifabsdim", "ifcondition",
        ] {
            let main = "\\documentclass{article}\n\\begin{document}\nBEFORE\n\\iffalse\n\\let\\foo\\\(prim)\n\\fi\nSECRETTEXT\n\\input{secret}\n\\end{document}\n\\fi\nLIVEAFTER\n\\input{live}\n\\end{document}\n"
            let res = try bundle([("main.tex", main), ("secret.tex", "SECRETFILE\n"), ("live.tex", "LIVEFILE\n")])
            let shipped = try XCTUnwrap(res.texts["main.tex"], prim)
            XCTAssertEqual(res.changes.emptiedBlocks, 1, prim)
            XCTAssertFalse(shipped.contains("SECRETTEXT"), prim)
            XCTAssertFalse(shipped.contains("\\input{secret}"), prim)
            XCTAssertTrue(shipped.contains("BEFORE"), prim)
            XCTAssertTrue(shipped.contains("LIVEAFTER"), prim)
            XCTAssertTrue(shipped.contains("\\input{live}"), prim)
        }

        // Live `pdflatex` + `pdftotext` verification when both tools are installed on this host.
        let pdflatexURL = ["/usr/bin/pdflatex", "/Library/TeX/texbin/pdflatex"]
            .first { FileManager.default.isExecutableFile(atPath: $0) }
            .map { URL(fileURLWithPath: $0) }
        let pdftotextURL = ["/usr/bin/pdftotext", "/opt/homebrew/bin/pdftotext", "/usr/local/bin/pdftotext"]
            .first { FileManager.default.isExecutableFile(atPath: $0) }
            .map { URL(fileURLWithPath: $0) }
        if let pdflatexURL, let pdftotextURL {
            func compilePDF(_ files: [String: String]) throws -> String {
                let dir = try fixture()
                for (rel, content) in files {
                    let url = dir.appendingPathComponent(rel)
                    try FileManager.default.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
                    try content.write(to: url, atomically: true, encoding: .utf8)
                }
                let p = Process()
                p.executableURL = pdflatexURL
                p.arguments = ["-interaction=nonstopmode", "-halt-on-error", "main.tex"]
                p.currentDirectoryURL = dir
                p.standardOutput = Pipe()
                p.standardError = Pipe()
                try p.run()
                p.waitUntilExit()
                XCTAssertEqual(p.terminationStatus, 0, "pdflatex failed on \(files["main.tex"] ?? "")")
                let txt = Process()
                let out = Pipe()
                txt.executableURL = pdftotextURL
                txt.arguments = [dir.appendingPathComponent("main.pdf").path, "-"]
                txt.standardOutput = out
                txt.standardError = Pipe()
                try txt.run()
                let data = out.fileHandleForReading.readDataToEndOfFile()
                txt.waitUntilExit()
                return String(decoding: data, as: UTF8.self).split(whereSeparator: \.isWhitespace).joined(separator: " ")
            }

            // R26D-03 delimited + @-macro, R26D-04 active operands, and all 4 pdfTeX R26D-05 primitives compile identically to original.
            let liveCases: [(String, [(String, String)], String)] = [
                ("delim", [("main.tex", delimMain), ("live.tex", "LIVEFILE\n")], "LIVERESULTSLIVEFILE 1"),
                ("at_macro", [("main.tex", atMain), ("live.tex", "LIVEFILE\n")], "LIVERESULTS LIVEFILE 1"),
                ("let_else", [("main.tex", letElseMain), ("live.tex", "LIVEFILE\n"), ("secret.tex", "SECRETFILE\n")], "LIVERESULTS LIVEFILE 1"),
            ] + ["ifincsname", "ifpdfprimitive", "ifpdfabsnum", "ifpdfabsdim"].map { prim in
                (
                    prim,
                    [
                        ("main.tex", "\\documentclass{article}\n\\begin{document}\nBEFORE\n\\iffalse\n\\let\\foo\\\(prim)\n\\fi\nSECRETTEXT\n\\input{secret}\n\\end{document}\n\\fi\nLIVEAFTER\n\\input{live}\n\\end{document}\n"),
                        ("secret.tex", "SECRETFILE\n"),
                        ("live.tex", "LIVEFILE\n"),
                    ],
                    "BEFORE LIVEAFTER LIVEFILE 1"
                )
            }
            for (name, files, expectedText) in liveCases {
                let origMap = Dictionary(uniqueKeysWithValues: files)
                let origText = try compilePDF(origMap)
                XCTAssertEqual(origText, expectedText, "orig \(name)")
                let bundled = try bundle(files)
                let expText = try compilePDF(bundled.texts)
                XCTAssertEqual(expText, expectedText, "exported \(name)")
            }

            // Also verify `\ifprimitive`/`\ifabsnum`/`\ifabsdim`/`\ifcondition` against real `lualatex` when installed.
            if let lualatexURL = ["/usr/bin/lualatex", "/Library/TeX/texbin/lualatex"]
                .first(where: { FileManager.default.isExecutableFile(atPath: $0) })
                .map({ URL(fileURLWithPath: $0) })
            {
                func compileLuaPDF(_ files: [String: String]) throws -> String {
                    let dir = try fixture()
                    for (rel, content) in files {
                        let url = dir.appendingPathComponent(rel)
                        try FileManager.default.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
                        try content.write(to: url, atomically: true, encoding: .utf8)
                    }
                    let p = Process()
                    p.executableURL = lualatexURL
                    p.arguments = ["-interaction=nonstopmode", "-halt-on-error", "main.tex"]
                    p.currentDirectoryURL = dir
                    p.standardOutput = Pipe()
                    p.standardError = Pipe()
                    try p.run()
                    p.waitUntilExit()
                    XCTAssertEqual(p.terminationStatus, 0, "lualatex failed on \(files["main.tex"] ?? "")")
                    let txt = Process()
                    let out = Pipe()
                    txt.executableURL = pdftotextURL
                    txt.arguments = [dir.appendingPathComponent("main.pdf").path, "-"]
                    txt.standardOutput = out
                    txt.standardError = Pipe()
                    try txt.run()
                    let data = out.fileHandleForReading.readDataToEndOfFile()
                    txt.waitUntilExit()
                    return String(decoding: data, as: UTF8.self).split(whereSeparator: \.isWhitespace).joined(separator: " ")
                }

                for prim in ["ifprimitive", "ifabsnum", "ifabsdim", "ifcondition"] {
                    let files: [(String, String)] = [
                        ("main.tex", "\\documentclass{article}\n\\begin{document}\nBEFORE\n\\iffalse\n\\let\\foo\\\(prim)\n\\fi\nSECRETTEXT\n\\input{secret}\n\\end{document}\n\\fi\nLIVEAFTER\n\\input{live}\n\\end{document}\n"),
                        ("secret.tex", "SECRETFILE\n"),
                        ("live.tex", "LIVEFILE\n"),
                    ]
                    let origText = try compileLuaPDF(Dictionary(uniqueKeysWithValues: files))
                    XCTAssertEqual(origText, "BEFORE LIVEAFTER LIVEFILE 1", "orig lua \(prim)")
                    let bundled = try bundle(files)
                    let expText = try compileLuaPDF(bundled.texts)
                    XCTAssertEqual(expText, "BEFORE LIVEAFTER LIVEFILE 1", "exported lua \(prim)")
                }
            }
        }
    }
}
