import LanguageCore
import XCTest

/// The shared primitive every TeX source scanner uses for line ends,
/// literal spans and comment starts.
final class TeXSourceScanTests: XCTestCase {
    /// `commentStart` from offset 0 on UTF-8 bytes and on UTF-16 units; the
    /// two must agree for ASCII text.
    private func commentStart(_ line: String) -> Int {
        let bytes = TeXSourceScan.commentStart(Array(line.utf8), from: 0)
        XCTAssertEqual(TeXSourceScan.commentStart(Array(line.utf16), from: 0), bytes, line)
        return bytes
    }

    func testCommentStartsAtTheFirstPercentTeXReads() {
        XCTAssertEqual(commentStart("a % c"), 2)
        XCTAssertEqual(commentStart("%"), 0)
        XCTAssertEqual(commentStart("no comment"), 10)
        XCTAssertEqual(commentStart("50\\% off % real"), 9)
        XCTAssertEqual(commentStart("\\\\% after a line break command"), 2)
    }

    func testPercentInsideALiteralIsText() {
        XCTAssertEqual(commentStart("\\verb|%| % c"), 9)
        XCTAssertEqual(commentStart("\\verb*+%+%c"), 9)
        XCTAssertEqual(commentStart("\\lstinline{%} %c"), 14)
        XCTAssertEqual(commentStart("\\lstinline[style={a]b}]!%! %c"), 27)
        // A word that only starts like `verb` reads no literal.
        XCTAssertEqual(commentStart("\\verbatimfont|%|"), 14)
    }

    func testTikZPathIsNotALiteral() {
        /// The comment is the last `%` in every line below.
        func lastPercent(_ text: String) -> Int { Array(text.utf8).lastIndex(of: 37)! }
        for tikz in ["\\path[draw] (a) -- (b); % TODO note", "\\path (a) -- (b); %c", "\\path -- (b); %c", "\\path+(1,0); %c",
                     "\\path<2> (a); %c", "\\path\\foo; %c", "\\path; %c", "\\path coordinate (a); %c", "\\path 1; %c",
                     "\\path % note", "\\path%abc"] {
            XCTAssertEqual(commentStart(tikz), lastPercent(tikz), tikz)
        }
        // url's `\path` keeps its delimiter, so a `%` inside it is text.
        for url in ["\\path{a%b} %c", "\\path|a%b| %c", "\\path%a%b %c"] {
            XCTAssertEqual(commentStart(url), lastPercent(url), url)
        }
    }

    func testCommentSearchStopsAtEveryLineEnd() {
        for terminator in ["\n", "\r", "\r\n"] {
            XCTAssertEqual(commentStart("ab\(terminator)% c"), 2, terminator.debugDescription)
            // An unclosed literal stops at its line's end too.
            XCTAssertEqual(commentStart("\\verb|x\(terminator)|%"), 7, terminator.debugDescription)
            // So does a backslash just before the line break.
            XCTAssertEqual(commentStart("a\\\(terminator)%"), 2, terminator.debugDescription)
        }
        XCTAssertEqual(commentStart("ends in \\"), 9)
    }

    func testLiteralEndOnBothEncodings() {
        func end(_ text: String) -> Int? {
            let name = 1..<(1 + text.dropFirst().prefix { $0.isLetter }.count)
            let bytes = TeXSourceScan.literalEnd(Array(text.utf8), name: name)
            XCTAssertEqual(TeXSourceScan.literalEnd(Array(text.utf16), name: name), bytes, text)
            return bytes
        }
        XCTAssertEqual(end("\\verb|a|b"), 8)
        XCTAssertEqual(end("\\verb|a\rb|"), 7)
        XCTAssertEqual(end("\\verb\n|a|"), nil)
        XCTAssertEqual(end("\\lstinline  [x] {a}b"), 19)
        XCTAssertEqual(end("\\lstinline[x\n]{a}"), nil)
        XCTAssertEqual(end("\\ref|a|"), nil)
    }

    /// A non-ASCII delimiter closes only at the same scalar, on both
    /// encodings: not at another scalar that shares its first byte (`°`
    /// after `§`) or its high surrogate (`😁` after `😀`).
    func testANonASCIIDelimiterClosesAtTheSameScalarOnly() {
        func literal(_ text: String) -> String? {
            let name = 1..<(1 + text.dropFirst().prefix { $0.isASCII && $0.isLetter }.count)
            let utf8 = Array(text.utf8), utf16 = Array(text.utf16)
            let bytes = TeXSourceScan.literalEnd(utf8, name: name).map { String(decoding: utf8[..<$0], as: UTF8.self) }
            let units = TeXSourceScan.literalEnd(utf16, name: name).map { String(decoding: utf16[..<$0], as: UTF16.self) }
            XCTAssertEqual(bytes, units, text)
            return bytes
        }
        XCTAssertEqual(literal("\\verb§a°b§c"), "\\verb§a°b§")
        XCTAssertEqual(literal("\\verb😀a😁b😀c"), "\\verb😀a😁b😀")
        XCTAssertEqual(literal("\\lstinline é%xé %c"), "\\lstinline é%xé")
        XCTAssertEqual(literal("\\verb*한x"), "\\verb*한x")
        XCTAssertEqual(literal("\\verb§a°\nb§"), "\\verb§a°")
    }

    func testExtendedLiteralCommandsAndSpacedVerb() {
        XCTAssertEqual(commentStart("\\verb |%| % c"), 10)
        XCTAssertEqual(commentStart("\\Verb|%| % c"), 9)
        XCTAssertEqual(commentStart("\\Verb*+%+ % c"), 10)
        XCTAssertEqual(commentStart("\\mintinline{latex}|%| % c"), 22)
        XCTAssertEqual(commentStart("\\mintinline[fontsize=\\small]{latex}|%| % c"), 39)
        XCTAssertEqual(commentStart("\\url{https://example.org/a%20b} % c"), 32)
        XCTAssertEqual(commentStart("\\href{https://example.org/a%20b}{text} % c"), 39)
        XCTAssertEqual(commentStart("\\path{a%b} % c"), 11)
        XCTAssertEqual(commentStart("\\nolinkurl{a%b} % c"), 16)
        XCTAssertEqual(commentStart("\\doi{10.1000/a%20b} % c"), 20)
        XCTAssertTrue(TeXSourceScan.verbatimEnvironments.contains("alltt"))
        XCTAssertTrue(TeXSourceScan.verbatimEnvironments.contains("tcblisting"))
        XCTAssertTrue(TeXSourceScan.verbatimEnvironments.contains("luacode"))
        for env in ["VerbatimOut", "tcbverbatimwrite", "boxedverbatim", "verbatimtab", "spverbatim", "LTXexample", "codehigh", "demohigh"] {
            XCTAssertTrue(TeXSourceScan.verbatimEnvironments.contains(env), env)
            let bytes = Array(env.utf8)
            XCTAssertTrue(TeXSourceScan.isVerbatimEnvironment(bytes, range: 0..<bytes.count), env)
            let units = Array(env.utf16)
            XCTAssertTrue(TeXSourceScan.isVerbatimEnvironment(units, range: 0..<units.count), env)
        }
        XCTAssertFalse(TeXSourceScan.verbatimEnvironments.contains("listing"))
        let listingBytes = Array("listing".utf8)
        XCTAssertFalse(TeXSourceScan.isVerbatimEnvironment(listingBytes, range: 0..<listingBytes.count))
    }

    /// R16M-06: listings, fancyvrb, minted and filecontents print `\end {name}`; the verbatim
    /// package and tcolorbox end there.
    func testASpacedEndClosesOnlyTheEnvironmentsThatReadIt() throws {
        for (name, spaced) in [
            ("verbatim", true), ("verbatim*", true), ("comment", true), ("tcblisting", true), ("mybox", true),
            ("lstlisting", false), ("Verbatim", false), ("BVerbatim*", false), ("minted", false), ("filecontents*", false),
        ] {
            let text = "a\n\\end {\(name)}\nb\n\\begin{\(name)}\nc\n\\end{\(name)}\nd"
            let found = try XCTUnwrap(TeXSourceScan.verbatimEnd(Array(text.utf8), name: name, from: 0), name)
            let end = spaced ? "\\end {\(name)}" : "\\end{\(name)}"
            XCTAssertEqual(String(decoding: Array(text.utf8)[found], as: UTF8.self), end)
        }
        // R17M-09: LaTeX's own verbatim prints the spaced form; where the package ends at it, this does not compile.
        let printed = Array("a\n\\end {verbatim}\nb\n\\end{verbatim}\nc".utf8)
        XCTAssertEqual(String(decoding: printed[try XCTUnwrap(TeXSourceScan.verbatimEnd(printed, name: "verbatim", from: 0))], as: UTF8.self),
                       "\\end{verbatim}")
        let source = "\\begin{lstlisting}\n\\end {lstlisting}\n\\ref{a} 100%\n\\end{lstlisting}\n\\label{a}\\ref{a}\n"
        let renamed = ProjectLanguageIndex.renameLabel(in: source, from: "a", to: "b")
        XCTAssertEqual(renamed.text, source.replacingOccurrences(of: "\\label{a}\\ref{a}", with: "\\label{b}\\ref{b}"))
    }
}
