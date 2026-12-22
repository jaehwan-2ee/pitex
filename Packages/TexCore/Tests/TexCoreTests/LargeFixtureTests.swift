import Foundation
import LanguageCore
import XCTest

final class LargeFixtureTests: XCTestCase {
    private var fixtureURL: URL {
        repositoryRoot.appendingPathComponent("Fixtures/projects/large/main.tex")
    }

    func testLargeFixtureHasDeterministicOriginalStressCharacteristics() throws {
        let bytes = try Data(contentsOf: fixtureURL)
        let source = try XCTUnwrap(String(data: bytes, encoding: .utf8))

        XCTAssertGreaterThanOrEqual(bytes.count, 1_048_576)
        XCTAssertTrue(source.contains("한국어"))
        XCTAssertTrue(source.contains("日本語"))
        XCTAssertTrue(source.contains("👩🏽‍💻"))
        XCTAssertTrue(source.contains("e\u{301}"))
        XCTAssertTrue(source.contains("\\begin{verbatim}"))
        XCTAssertTrue(source.contains("% block 0699"))
        XCTAssertGreaterThanOrEqual(source.components(separatedBy: "\\section{").count - 1, 700)
        XCTAssertGreaterThanOrEqual(source.components(separatedBy: "\\label{").count - 1, 700)
        XCTAssertGreaterThanOrEqual(source.components(separatedBy: "\\ref{").count - 1, 700)
        XCTAssertGreaterThan(
            try XCTUnwrap(source.split(separator: "\n").map { $0.utf8.count }.max()),
            1_000
        )
    }

    func testLexerIndexRevisionReplacementAndCoordinatesAreDeterministicAndBounded() throws {
        let source = try String(contentsOf: fixtureURL, encoding: .utf8)

        let firstTokens = DeterministicTeXLexer.tokenize(source)
        let secondTokens = DeterministicTeXLexer.tokenize(source)
        XCTAssertEqual(firstTokens, secondTokens)
        XCTAssertGreaterThan(firstTokens.count, 5_000)
        XCTAssertLessThan(firstTokens.count, source.utf8.count)
        XCTAssertEqual(firstTokens.last?.range.endUTF8Offset, source.utf8.count)
        XCTAssertTrue(firstTokens.allSatisfy { $0.range.endUTF8Offset <= source.utf8.count })

        let initial = try LanguageFileSnapshot(sourceID: "large/main.tex", revision: 1, source: source)
        XCTAssertGreaterThanOrEqual(initial.outline.count, 1_400)
        XCTAssertGreaterThanOrEqual(initial.references.filter { $0.kind == .label }.count, 1_400)
        XCTAssertGreaterThanOrEqual(initial.references.filter { $0.kind == .reference }.count, 1_400)
        XCTAssertLessThan(initial.tokens.count + initial.outline.count + initial.references.count, source.utf8.count)

        let index = try ProjectLanguageIndex(snapshots: [initial])
        let replacementSource = source.replacingOccurrences(of: "unique-block-0699", with: "unique-block-0699-revised")
        let replacement = try LanguageFileSnapshot(sourceID: "large/main.tex", revision: 2, source: replacementSource)
        let replaced = try index.replacing(replacement)
        XCTAssertEqual(replaced.snapshots.count, 1)
        XCTAssertEqual(replaced.snapshots["large/main.tex"]?.revision.revision, 2)
        XCTAssertTrue(replaced.snapshots["large/main.tex"]?.source.contains("0699-revised") == true)
        XCTAssertThrowsError(try replaced.replacing(initial))

        let sentinel = try XCTUnwrap(source.range(of: "[0699:한:日:👩🏽‍💻:e\u{301}]"))
        let sentinelUTF8 = source[..<sentinel.lowerBound].utf8.count
        let map = UnicodeCoordinateMap(source)
        let position = try map.position(forUTF8Offset: sentinelUTF8)
        XCTAssertEqual(try map.utf8Offset(for: position), sentinelUTF8)
        XCTAssertEqual(try map.utf16Offset(forUTF8Offset: sentinelUTF8), source[..<sentinel.lowerBound].utf16.count)
        XCTAssertEqual(map.utf8Count, source.utf8.count)
        XCTAssertEqual(map.utf16Count, source.utf16.count)
    }


    func testLexerKeepsScalarEscapesAndUnfinishedMathBounded() {
        let tokens = DeterministicTeXLexer.tokenize("\\é \\👩🏽‍💻")
        XCTAssertEqual(tokens.map(\.range.utf8Offset), [0, 3, 4, 9])
        XCTAssertEqual(tokens.map(\.range.utf8Length), [3, 1, 5, 11])
        XCTAssertEqual(tokens[0].kind, .controlSequence("é"))
        XCTAssertEqual(tokens[2].kind, .controlSequence("👩"))
        let unfinished = String(repeating: "\\(\n", count: 10_000)
        let pending = DeterministicTeXLexer.tokenize(unfinished)
        XCTAssertEqual(pending.count, 20_000)
        XCTAssertEqual(pending.last?.range.endUTF8Offset, unfinished.utf8.count)
        let closed = DeterministicTeXLexer.tokenize(unfinished + "\\)")
        XCTAssertEqual(closed.count, 1)
        XCTAssertEqual(closed.first?.kind, .math(unfinished + "\\)"))
    }

    /// TeX reads the text of `\\verb` and `\\lstinline` as characters, so
    /// the lexer gives it as one text token: a `%` there starts no comment,
    /// and the rest of the line keeps its tokens.
    func testLexerReadsALiteralAsOneTextToken() {
        func kinds(_ source: String) -> [LanguageTokenKind] {
            DeterministicTeXLexer.tokenize(source).map(\.kind).filter { $0 != .whitespace(" ") }
        }
        XCTAssertEqual(kinds("\\verb|50%| of \\cite{x}"), [
            .controlSequence("verb"), .text("|50%|"), .text("of"),
            .controlSequence("cite"), .leftBrace, .text("x"), .rightBrace,
        ])
        XCTAssertEqual(kinds("\\verb*+$x{+"), [.controlSequence("verb"), .text("*+$x{+")])
        XCTAssertEqual(kinds("\\lstinline [k={a}] {%}%c"),
                       [.controlSequence("lstinline"), .text(" [k={a}] {%}"), .comment("%c")])
        XCTAssertEqual(kinds("\\verb😀%😁😀%c"), [.controlSequence("verb"), .text("😀%😁😀"), .comment("%c")])
        // An unclosed literal stops at its line's end; the next line lexes as usual.
        for terminator in ["\n", "\r", "\r\n"] {
            XCTAssertEqual(kinds("\\verb|5%" + terminator + "%c"),
                           [.controlSequence("verb"), .text("|5%"), .whitespace(terminator), .comment("%c")],
                           terminator.debugDescription)
        }
        // Words that only start like a literal command, and escaped ones, read no literal.
        XCTAssertEqual(kinds("\\verbatimfont|%|"), [.controlSequence("verbatimfont"), .text("|"), .comment("%|")])
        XCTAssertEqual(kinds("\\\\verb|%|"), [.controlSequence("\\"), .text("verb|"), .comment("%|")])
        XCTAssertEqual(kinds("\\verb"), [.controlSequence("verb")])
    }

    /// Comment stripping, which the build resolver reads includes from,
    /// keeps a literal `%` and everything after it on the line.
    func testCommentStrippingKeepsTheLineAfterALiteralPercent() {
        let source = "\\verb|%| \\input{a} % \\input{b}\n\\lstinline{%}\\bibliography{refs}"
        XCTAssertEqual(DeterministicTeXLexer.stripCommentsAndDetectDocumentClass(source).commentFree,
                       "\\verb|%| \\input{a} \n\\lstinline{%}\\bibliography{refs}")
    }

    /// R11M-14, R11M-26: TeX prints a listing's body, also of an environment
    /// the file declares as one, so the lexer gives it as one text token up
    /// to its `\end`; one that never ends runs to the end of the text.
    func testLexerReadsAListingBodyAsOneTextToken() {
        func kinds(_ source: String) -> [LanguageTokenKind] {
            DeterministicTeXLexer.tokenize(source).map(\.kind)
        }
        let listing: [LanguageTokenKind] = [.leftBrace, .environmentName("lstlisting"), .rightBrace]
        XCTAssertEqual(kinds("\\begin{lstlisting}[label=a]\n$ % \\end {x}\n\\end {lstlisting}$y$"),
                       [.controlSequence("begin")] + listing + [.text("[label=a]\n$ % \\end {x}\n"),
                        .controlSequence("end"), .whitespace(" ")] + listing + [.math("$y$")])
        XCTAssertEqual(kinds("\\begin{verbatim}%\n"), [.controlSequence("begin"), .leftBrace, .environmentName("verbatim"),
                                                      .rightBrace, .text("%\n")])
        for (declaration, env) in [("\\lstnewenvironment{code}{}{}", "code"), ("\\DefineVerbatimEnvironment {code}{Verbatim}{}", "code"),
                                   ("\\RecustomVerbatimEnvironment{code}{Verbatim}{}", "code"), ("\\newtcblisting[auto]{code}{}", "code"),
                                   ("\\DeclareTCBListing{code}{}{}", "code"), ("\\newminted[code]{python}{}", "code*"),
                                   ("\\newminted{py}{}", "pycode")] {
            let tokens = DeterministicTeXLexer.tokenize(declaration + "\n\\begin{\(env)}$%\\end{\(env)}")
            XCTAssertEqual(tokens.suffix(9).map(\.kind), [.controlSequence("begin"), .leftBrace, .environmentName(env), .rightBrace,
                                                          .text("$%"), .controlSequence("end"), .leftBrace, .environmentName(env), .rightBrace],
                           declaration)
        }
        // Before its declaration an environment is not a listing.
        XCTAssertTrue(kinds("\\begin{code}$x$\\end{code}\\lstnewenvironment{code}{}{}").contains(.math("$x$")))
    }

    /// R11M-26: comment stripping keeps a listing's body, and a
    /// `\documentclass` printed there makes no main file.
    func testCommentStrippingKeepsAListingBodyAndSeesNoDocumentClassThere() {
        let source = "\\chapter{How to}\n\\begin{verbatim}\n\\documentclass{article} % shown\n\\end{verbatim}\n"
            + "% \\input{hidden}\n\\begin{lstlisting}\n% printed\n\\end{lstlisting}"
        let result = DeterministicTeXLexer.stripCommentsAndDetectDocumentClass(source)
        XCTAssertFalse(result.hasDocumentClass)
        XCTAssertEqual(result.commentFree, "\\chapter{How to}\n\\begin{verbatim}\n\\documentclass{article} % shown\n\\end{verbatim}\n"
            + "\n\\begin{lstlisting}\n% printed\n\\end{lstlisting}")
    }

    private var repositoryRoot: URL {
        var url = URL(fileURLWithPath: #filePath)
        for _ in 0..<5 { url.deleteLastPathComponent() }
        return url
    }
}
