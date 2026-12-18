import Foundation
import XCTest
@testable import BuildCore

final class WritingToolsTests: XCTestCase {
    func testChkTeXOutputBecomesIssuesWithZeroBasedColumns() {
        let output = """
        3:12:Warning:26:You ought to remove spaces in front of punctuation.
        7:1:Error:15:No match found for `{'.
        9:4:Message:2:Non-breaking space (`~') should have been used: see \\ref.
        not a chktex line

        """
        XCTAssertEqual(WritingTools.parseChkTeX(output, file: "chapters/a.tex", text: String(repeating: "twelve bytes\n", count: 9)), [
            BuildIssueRecord(sequence: 0, severity: .warning, message: "ChkTeX 26: You ought to remove spaces in front of punctuation.",
                             file: "chapters/a.tex", line: 3, column: 11),
            BuildIssueRecord(sequence: 1, severity: .error, message: "ChkTeX 15: No match found for `{'.",
                             file: "chapters/a.tex", line: 7, column: 0),
            BuildIssueRecord(sequence: 2, severity: .warning, message: "ChkTeX 2: Non-breaking space (`~') should have been used: see \\ref.",
                             file: "chapters/a.tex", line: 9, column: 3),
        ])
    }

    /// chktex and lacheck count LF-ended lines; issues name the TeX line
    /// (LF, CRLF and a lone CR each end one) that jumps and the gutter use.
    func testToolLinesBecomeTeXLinesInFilesWithLoneCarriageReturns() {
        let text = "a\rb\nc é x\r\nd\re f\n"
        let output = "2:5:Warning:1:x\n1:3:Warning:1:b\n3:1:Warning:1:d\n3:4:Warning:1:f\n9:1:Warning:1:past\n"
        XCTAssertEqual(WritingTools.parseChkTeX(output, file: "a.tex", text: text).map { [$0.line, $0.column] }, [
            [3, 3], [2, 0], [4, 0], [5, 1], [9, 0],
        ])
        let lacheck = "\"t.tex\", line 2: c\n\"t.tex\", line 3: d\n"
        XCTAssertEqual(WritingTools.parseLacheck(lacheck, file: "a.tex", checked: "t.tex", text: text).map(\.line), [3, 4])
    }

    func testLacheckKeepsOnlyTheCheckedFileIncludingWindowsPaths() {
        let checked = #"C:\Users\me\AppData\Local\Temp\pitex-tool-1\main.tex"#
        let output = "\"\(checked)\", line 3: perhaps you should insert a `~' before \"\\ref\"\r\n"
            + "\"chapter.tex\", line 5: Dots should be ellipsis \"...\"\r\n"
            + "\"\(checked)\", line 12: <- unmatched \"\\end{itemize}\": here\r\n"
        XCTAssertEqual(WritingTools.parseLacheck(output, file: "main.tex", checked: checked, text: String(repeating: "x\n", count: 20)), [
            BuildIssueRecord(sequence: 0, severity: .warning, message: "lacheck: perhaps you should insert a `~' before \"\\ref\"",
                             file: "main.tex", line: 3),
            BuildIssueRecord(sequence: 2, severity: .warning, message: "lacheck: <- unmatched \"\\end{itemize}\": here",
                             file: "main.tex", line: 12),
        ])
    }

    func testLintPrefersChkTeXAndRunsInTheDocumentFolder() async throws {
        try await withFixture { bin, document in
            try tool(bin, "chktex", "printf '2:5:Warning:1:in %s\\n' \"$(pwd)\"; exit 2")
            try tool(bin, "lacheck", "exit 1")
            let issues = try await WritingTools.lint(text: "a\nbbbbb\n", document: document, relativePath: "doc/main.tex",
                                                     environment: .replace(["PATH": bin.path]))
            let folder = document.deletingLastPathComponent().resolvingSymlinksInPath().path
            XCTAssertEqual(issues.count, 1)
            let issue = try XCTUnwrap(issues.first)
            XCTAssertTrue(issue.message == "ChkTeX 1: in \(folder)" || issue.message == "ChkTeX 1: in /private\(folder)", issue.message)
            XCTAssertEqual(issue.sequence, 0)
            XCTAssertEqual(issue.severity, .warning)
            XCTAssertEqual(issue.file, "doc/main.tex")
            XCTAssertEqual(issue.line, 2)
            XCTAssertEqual(issue.column, 4)
        }
    }

    func testChkTeXColumnsLandOnTheFlaggedCharacter() async throws {
        try await withFixture { bin, document in
            // Reports each space before `\ref` as chktex does: one-based bytes
            // after expanding tabs to 8-column stops.
            try tool(bin, "chktex", #"""
            LC_ALL=C; export LC_ALL
            for file; do :; done
            expand "$file" | awk '{ print NR ":" index($0, " \\ref") ":Warning:2:Non-breaking space" }'
            exit 2
            """#)
            let text = "Figure \\ref{a}\r\né Figure \\ref{a}\n한글 Figure \\ref{a}\n😀 Figure \\ref{a}\n\tFigure \\ref{a}\né\tFigure \\ref{a}\n"
            let issues = try await WritingTools.lint(text: text, document: document, relativePath: "main.tex",
                                                     environment: .replace(["PATH": bin.path]))
            XCTAssertEqual(issues.map(\.line), [1, 2, 3, 4, 5, 6])
            // UTF-16 units: the emoji takes two.
            XCTAssertEqual(issues.map(\.column), [6, 8, 9, 9, 7, 8])
        }
    }

    func testLintFallsBackToLacheckOnTheBufferText() async throws {
        try await withFixture { bin, document in
            // Reports the scratch copy's second line, proving it holds the unsaved buffer.
            try tool(bin, "lacheck", "printf '\"%s\", line 2: %s\\n' \"$1\" \"$(sed -n 2p \"$1\")\"")
            // lacheck warns about tabs, so it must see them.
            let issues = try await WritingTools.lint(text: "saved\nunsaved\tedit\n", document: document, relativePath: "main.tex",
                                                     environment: .replace(["PATH": bin.path]))
            XCTAssertEqual(issues.map(\.message), ["lacheck: unsaved\tedit"])
        }
    }

    func testMissingToolsAndFailuresAreReported() async throws {
        try await withFixture { bin, document in
            do {
                _ = try await WritingTools.lint(text: "", document: document, relativePath: "main.tex",
                                                environment: .replace(["PATH": bin.path]))
                XCTFail("no linter is installed")
            } catch let failure as WritingTools.Failure {
                XCTAssertEqual(failure, .notInstalled)
            }
            try tool(bin, "latexindent", "echo 'YAML broken' >&2; exit 255")
            do {
                _ = try await WritingTools.format(text: "x", document: document, environment: .replace(["PATH": bin.path]))
                XCTFail("latexindent failed")
            } catch let failure as WritingTools.Failure {
                XCTAssertEqual(failure, .failed(tool: "latexindent", detail: "YAML broken"))
            }
        }
    }

    func testFormatPrefersTexFmtThenLatexindentWithScratchLog() async throws {
        try await withFixture { bin, document in
            // latexindent must keep its indent.log out of the project: -c names the scratch folder.
            try tool(bin, "latexindent", "[ \"$1\" = -c ] && [ -d \"$2\" ] && tr a-z A-Z < \"$3\"")
            let indented = try await WritingTools.format(text: "abc\n", document: document, environment: .replace(["PATH": bin.path]))
            XCTAssertEqual(indented, "ABC\n")
            try tool(bin, "tex-fmt", "[ \"$1\" = --print ] && sed 's/^/fmt:/' \"$2\"")
            let formatted = try await WritingTools.format(text: "abc\n", document: document, environment: .replace(["PATH": bin.path]))
            XCTAssertEqual(formatted, "fmt:abc\n")
            XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: document.deletingLastPathComponent().path), ["main.tex"])
        }
    }

    func testCaretKeepsItsLineAcrossFormatting() {
        let original = "a\n  \\item long line\nend"
        let formatted = "a\n\t\\item\nend"
        let caret = (original as NSString).range(of: "line").location
        XCTAssertEqual(WritingTools.caretLocation(caret, in: original, formatted: formatted), (formatted as NSString).range(of: "\nend").location)
        XCTAssertEqual(WritingTools.caretLocation(3, in: original, formatted: formatted), 3)
        XCTAssertEqual(WritingTools.caretLocation(original.utf16.count, in: original, formatted: "a"), 1)
        // A lone CR ends a line in either text, and a CRLF is one break.
        XCTAssertEqual(WritingTools.caretLocation(3, in: "a\rbc\rd", formatted: "a\r\nbc\nd"), 4)
        XCTAssertEqual(WritingTools.caretLocation(6, in: "a\rbc\rde", formatted: "a\nb\rd"), 5)
    }

    func testNormalizeLineEndingsPreservesSourceTerminator() {
        let crlfSource = "\\begin{itemize}\r\n\\item a\r\n\\end{itemize}\r\n"
        let mixedOutput = "\\begin{itemize}\r\n\t\\item a\n\\end{itemize}\n"
        XCTAssertEqual(
            WritingTools.normalizeLineEndings(mixedOutput, matching: crlfSource),
            "\\begin{itemize}\r\n\t\\item a\r\n\\end{itemize}\r\n"
        )
        XCTAssertEqual(WritingTools.normalizeLineEndings("a\nb\n", matching: "x\ry\r"), "a\rb\r")
        XCTAssertEqual(WritingTools.normalizeLineEndings("a\r\nb\r\n", matching: "x\ny\n"), "a\nb\n")
    }
}

private func tool(_ bin: URL, _ name: String, _ body: String) throws {
    let url = bin.appendingPathComponent(name)
    // The fake's own PATH: the tool search PATH holds only `bin`.
    try "#!/bin/sh\nPATH=/usr/bin:/bin\n\(body)\n".write(to: url, atomically: true, encoding: .utf8)
    try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: url.path)
}

/// An empty bin folder for fake tools and `doc/main.tex` in a project folder.
private func withFixture(_ body: (URL, URL) async throws -> Void) async throws {
    let root = FileManager.default.temporaryDirectory.appendingPathComponent("WritingToolsTests-\(UUID().uuidString)")
    defer { try? FileManager.default.removeItem(at: root) }
    let bin = root.appendingPathComponent("bin"), doc = root.appendingPathComponent("doc")
    try FileManager.default.createDirectory(at: bin, withIntermediateDirectories: true)
    try FileManager.default.createDirectory(at: doc, withIntermediateDirectories: true)
    let document = doc.appendingPathComponent("main.tex")
    try "on disk\n".write(to: document, atomically: true, encoding: .utf8)
    try await body(bin, document)
}
