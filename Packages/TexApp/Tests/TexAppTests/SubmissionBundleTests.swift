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
            ("main.bbl", "\\begin{thebibliography}{1}\n\\bibitem{k} K.\n\\end{thebibliography}\n"),
            ("../outside.tex", "outside\n"),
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
            root: root, main: main, files: files, flattened: nil, bbl: try SubmissionBundle.bblURL(main: main, root: root, files: files)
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
        XCTAssertEqual(try SubmissionBundle.bblURL(main: main, root: root, files: [])?.lastPathComponent, "main.bbl")
        try FileManager.default.removeItem(at: root.appendingPathComponent("main.bbl"))
        XCTAssertNil(try SubmissionBundle.bblURL(main: main, root: root, files: []))
        let live = root.appendingPathComponent(".pitex-live/main/main.bbl")
        try FileManager.default.createDirectory(at: live.deletingLastPathComponent(), withIntermediateDirectories: true)
        try "live".write(to: live, atomically: true, encoding: .utf8)
        XCTAssertEqual(try SubmissionBundle.bblURL(main: main, root: root, files: [])?.path, live.path)
    }

    func testLatexpandFlattensIntoOneStrippedMainFile() throws {
        let root = try fixture()
        let main = root.appendingPathComponent("main.tex")
        let path = ProcessInfo.processInfo.environment["PATH"] ?? "/usr/bin:/bin"
        let files = ["main.tex", "sections/intro.tex", "figs/plot.pdf"].map { root.appendingPathComponent($0) }
        guard let flattened = SubmissionBundle.flatten(
            root: root, main: main, files: files, bbl: try SubmissionBundle.bblURL(main: main, root: root, files: files), path: path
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
        XCTAssertEqual(try SubmissionBundle.bblURL(main: main, root: root, files: [main, bib])?.path, live.path)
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
}
