import Foundation
import LanguageCore
import XCTest

final class TeXSyntaxIndexTests: XCTestCase {
    private var repositoryRoot: URL {
        var url = URL(fileURLWithPath: #filePath)
        for _ in 0..<5 { url.deleteLastPathComponent() }
        return url
    }

    /// Every TeX and BibTeX source under Fixtures/, read the way the editor shows it.
    private func fixtures() throws -> [(name: String, text: String, dialect: TeXDialect)] {
        let root = repositoryRoot.appendingPathComponent("Fixtures")
        let files = FileManager.default.enumerator(at: root, includingPropertiesForKeys: nil)!
            .compactMap { $0 as? URL }
            .filter { ["tex", "bib"].contains($0.pathExtension) }
            .sorted { $0.path < $1.path }
        XCTAssertGreaterThan(files.count, 30)
        return try files.map { url in
            (String(url.path.dropFirst(root.path.count + 1)), try String(contentsOf: url, encoding: .utf8),
             url.pathExtension == "bib" ? .bibtex : .latex)
        }
    }

    private func lexed(_ units: [UInt16], _ dialect: TeXDialect) -> TeXSyntaxIndex {
        units.withUnsafeBufferPointer { TeXSyntaxIndex($0, dialect: dialect) }
    }

    private func roles(_ runs: TeXSyntaxIndex) -> [HighlightRole] {
        var roles: [HighlightRole] = []
        roles.reserveCapacity(runs.length)
        for (index, run) in runs.runs.enumerated() {
            let end = index + 1 < runs.runs.count ? runs.runs[index + 1].start : runs.length
            roles.append(contentsOf: repeatElement(run.role, count: end - run.start))
        }
        return roles
    }

    /// The v1.2.1 highlighter's color for each token kind.
    private func role(_ kind: LanguageTokenKind) -> HighlightRole {
        switch kind {
        case .controlSequence: .command
        case .comment: .comment
        case .leftBrace, .rightBrace: .brace
        case .bibEntryMarker, .environmentName: .environment
        case .math: .math
        case .punctuation: .punctuation
        case .whitespace, .text: .body
        }
    }

    /// The colors the String (UTF-8) lexer gives every UTF-16 unit.
    private func stringLexerRoles(_ text: String, _ dialect: TeXDialect) -> [HighlightRole] {
        var utf16ByUTF8 = [Int](repeating: 0, count: text.utf8.count + 1)
        var utf8 = 0, utf16 = 0
        for scalar in text.unicodeScalars {
            utf8 += scalar.utf8.count
            utf16 += scalar.utf16.count
            utf16ByUTF8[utf8] = utf16
        }
        var roles = [HighlightRole](repeating: .body, count: utf16)
        for token in DeterministicTeXLexer.tokenize(text, dialect: dialect) {
            let start = token.range.utf8Offset == 0 ? 0 : utf16ByUTF8[token.range.utf8Offset]
            for index in start..<utf16ByUTF8[token.range.endUTF8Offset] { roles[index] = role(token.kind) }
        }
        return roles
    }

    /// UTF-16 offset of every UTF-8 offset at a scalar boundary.
    private func utf16Offsets(_ text: String) -> [Int] {
        var map = [Int](repeating: 0, count: text.utf8.count + 1)
        var utf8 = 0, utf16 = 0
        for scalar in text.unicodeScalars {
            utf8 += scalar.utf8.count
            utf16 += scalar.utf16.count
            map[utf8] = utf16
        }
        return map
    }

    /// The fold commands the v1.2.1 FoldEngine read from String tokens.
    private func stringLexerOutline(_ text: String) -> [TeXSyntaxIndex.OutlineMark] {
        let levels = ["part": 0, "chapter": 1, "section": 2, "subsection": 3, "subsubsection": 4, "paragraph": 5]
        let map = utf16Offsets(text)
        let tokens = DeterministicTeXLexer.tokenize(text)
        var marks: [TeXSyntaxIndex.OutlineMark] = []
        for (i, token) in tokens.enumerated() {
            guard case let .controlSequence(name) = token.kind else { continue }
            let start = map[token.range.utf8Offset]
            if name == "begin" || name == "end" {
                var j = i + 1
                lookahead: while j < tokens.count, j < i + 4 {
                    switch tokens[j].kind {
                    case let .environmentName(env):
                        marks.append(.init(start: start, kind: name == "begin" ? .begin(env) : .end(env)))
                        break lookahead
                    case .whitespace, .leftBrace: j += 1
                    default: break lookahead
                    }
                }
            } else if let level = levels[name] {
                marks.append(.init(start: start, kind: .section(level)))
            }
        }
        return marks
    }

    /// `ProseText.ranges` in UTF-16 offsets.
    private func stringProse(_ text: String) -> [Range<Int>] {
        let map = utf16Offsets(text)
        return ProseText.ranges(tokens: DeterministicTeXLexer.tokenize(text), source: text)
            .map { map[$0.utf8Offset]..<map[$0.endUTF8Offset] }
    }

    func testRunsMatchTheStringLexerOnEveryFixture() throws {
        for fixture in try fixtures() {
            let runs = lexed(Array(fixture.text.utf16), fixture.dialect)
            XCTAssertEqual(runs.length, fixture.text.utf16.count)
            XCTAssertTrue(roles(runs) == stringLexerRoles(fixture.text, fixture.dialect), fixture.name)
            if fixture.dialect == .latex {
                XCTAssertEqual(runs.outline, stringLexerOutline(fixture.text), fixture.name)
                XCTAssertEqual(runs.proseRanges, stringProse(fixture.text), fixture.name)
            }
        }
    }

    /// Seeded random edits on every fixture: after each batch the updated
    /// runs equal a full lex of the new text, and they color every unit as
    /// the String lexer does.
    func testIncrementalUpdatesEqualAFullLexUnderRandomEdits() throws {
        struct SeededRNG: RandomNumberGenerator {
            var state: UInt64
            mutating func next() -> UInt64 {
                state &+= 0x9E3779B97F4A7C15
                var z = state
                z = (z ^ (z >> 30)) &* 0xBF58476D1CE4E5B9
                z = (z ^ (z >> 27)) &* 0x94D049BB133111EB
                return z ^ (z >> 31)
            }
        }
        let snippets = ["x", "한", "👩🏽‍💻", "e\u{301}", "\\cmd", "{", "}", "$", "$$", "\\(", "\\)", "\\[", "\\]",
                        "%", "% note\n", "\n", "\r\n", "\n\n  ", "\t", "\\begin{itemize}", "\\end{x}", "\\begin  {a b}\n",
                        "\\", "\\$", "\\\\", "@article{k,", "=", "\"", "(", ")", "#", ",\n", "\\section{T}\n", "",
                        "\\verb|x|", "\\verb", "|", "\\verb*!a", "\\verb§a°%§", "\\verb😀%😁", "😀", "\\lstinline|y", "\\lstinline[k]{z}", "\r", "\\begin{verbatim}", "\\end{verbatim}", "\\begin{document}",
                        "\\begin{lstlisting}", "\\end{lstlisting}", "\\lstnewenvironment{x}{}{}\n", "\\begin{x}", "\\newminted[a b]{c}",
                        "\\end{document}", "\\label{", "\\cite[p]{k}", "*", "\\\\[2pt]", "\\begin{table}[h]", "\\subsection{S}"]
        var rng = SeededRNG(state: 0x5EED)
        var checkedRounds = 0
        for fixture in try fixtures() {
            var text = Array(fixture.text.utf16)
            var runs = lexed(text, fixture.dialect)
            let rounds = text.count > 200_000 ? 60 : 150
            for round in 0..<rounds {
                var editStart = Int.max, unchangedTail = Int.max
                for _ in 0..<Int.random(in: 1...3, using: &rng) {
                    // A cluster near earlier edits half the time, so edits interact.
                    var location = editStart != Int.max && Bool.random(using: &rng)
                        ? min(text.count, editStart + Int.random(in: 0...80, using: &rng))
                        : Int.random(in: 0...text.count, using: &rng)
                    // Near the end now and then, where a closer matches an earlier opener.
                    if Int.random(in: 0..<8, using: &rng) == 0 { location = max(0, text.count - Int.random(in: 0...20, using: &rng)) }
                    while location > 0, location < text.count, UTF16.isTrailSurrogate(text[location]) { location -= 1 }
                    var end = min(text.count, location + Int.random(in: 0...40, using: &rng))
                    while end < text.count, UTF16.isTrailSurrogate(text[end]) { end += 1 }
                    let insert = Array(snippets[Int.random(in: 0..<snippets.count, using: &rng)].utf16)
                    text.replaceSubrange(location..<end, with: insert)
                    editStart = min(editStart, location)
                    unchangedTail = min(unchangedTail, text.count - location - insert.count)
                }
                let rebuilt = runs.update(editStart: editStart, unchangedTail: unchangedTail, newLength: text.count) {
                    Array(text[$0])
                }
                XCTAssertLessThanOrEqual(rebuilt.lowerBound, editStart, "\(fixture.name) round \(round)")
                XCTAssertGreaterThanOrEqual(rebuilt.upperBound, text.count - unchangedTail, "\(fixture.name) round \(round)")
                let full = lexed(text, fixture.dialect)
                guard runs == full else {
                    let index = runs.runs.indices.first { $0 >= full.runs.count || runs.runs[$0] != full.runs[$0] } ?? runs.runs.count
                    return XCTFail("\(fixture.name) round \(round): run \(index) differs from a full lex")
                }
                if round % (text.count > 200_000 ? 25 : 5) == 0 {
                    let string = String(decoding: text, as: UTF16.self)
                    XCTAssertTrue(roles(runs) == stringLexerRoles(string, fixture.dialect), "\(fixture.name) round \(round)")
                    if fixture.dialect == .latex {
                        XCTAssertEqual(runs.outline, stringLexerOutline(string), "\(fixture.name) round \(round)")
                        XCTAssertEqual(runs.proseRanges, stringProse(string), "\(fixture.name) round \(round)")
                    }
                }
                checkedRounds += 1
            }
        }
        XCTAssertGreaterThan(checkedRounds, 4_000)
    }

    /// One keystroke in the 2 MB fixture re-lexes about a line, not the document.
    func testOneCharacterEditRelexesOnlyNearTheEdit() throws {
        let source = try String(contentsOf: repositoryRoot.appendingPathComponent("Fixtures/projects/large/main.tex"), encoding: .utf8)
        var text = Array(source.utf16)
        var runs = lexed(text, .latex)
        for location in stride(from: 1_000, to: text.count, by: text.count / 7) {
            text.insert(120, at: location)
            let rebuilt = runs.update(editStart: location, unchangedTail: text.count - location - 1, newLength: text.count) {
                Array(text[$0])
            }
            XCTAssertLessThan(rebuilt.count, 4_096, "edit at \(location) re-lexed \(rebuilt)")
        }
        XCTAssertEqual(runs, lexed(text, .latex))
    }

    /// Classic Mac files break lines with CR alone.
    func testCarriageReturnsBreakLinesToo() {
        var text = Array(String(repeating: "\\section{a} text % c\r", count: 5_000).utf16)
        var runs = lexed(text, .latex)
        let middle = text.count / 2
        text.insert(120, at: middle)
        let rebuilt = runs.update(editStart: middle, unchangedTail: text.count - middle - 1, newLength: text.count) {
            Array(text[$0])
        }
        XCTAssertLessThan(rebuilt.count, 100)
        XCTAssertEqual(runs, lexed(text, .latex))
    }

    /// The first lex after an edit covers a window past it; an opener whose
    /// closer lies beyond that window must not count as unmatched.
    func testAnOpenerClosedBeyondTheLexWindowIsMath() {
        let filler = String(repeating: "word \\cmd text\n", count: 8_000)
        for (opener, closer) in [("$", "$"), ("\\(", "\\)"), ("\\[", "\\]"), ("$$", "$$")] {
            var text = Array("a b\n\(filler)\(closer) tail\n".utf16)
            var runs = lexed(text, .latex)
            let insert = Array(opener.utf16)
            text.insert(contentsOf: insert, at: 2)
            _ = runs.update(editStart: 2, unchangedTail: text.count - 2 - insert.count, newLength: text.count) {
                Array(text[$0])
            }
            XCTAssertEqual(runs, lexed(text, .latex), opener)
            XCTAssertEqual(runs.runs[runs.runIndex(containing: 100_000)].role, .math, opener)
        }
    }

    /// A literal whose line runs past the first lex window is re-lexed in
    /// full, so its skip ends where a full lex ends it.
    func testALiteralWhoseLineOutrunsTheLexWindowMatchesAFullLex() {
        let filler = String(repeating: "word ", count: 20_000)
        for (literal, close) in [("\\verb|", "|"), ("\\lstinline{", "}"), ("\\verb|", "")] {
            var text = Array("a b\n\(literal)\(filler)\(close) tail words\nnext".utf16)
            var runs = lexed(text, .latex)
            text.insert(120, at: 1)
            _ = runs.update(editStart: 1, unchangedTail: text.count - 2, newLength: text.count) { Array(text[$0]) }
            XCTAssertEqual(runs, lexed(text, .latex), literal + close)
            XCTAssertEqual(runs.proseRanges, stringProse(String(decoding: text, as: UTF16.self)), literal + close)
        }
    }

    /// The UTF-16 index colors literals as the UTF-8 lexer does, also when
    /// a delimiter is one scalar of several units.
    func testLiteralsColorAsTheStringLexerOnBothEncodings() {
        for text in ["\\verb|50%| of $x$ \\cite{k}", "\\verb§a°%§ $x$ %c", "\\verb😀%😁$😀 $x$ %c",
                     "\\lstinline[k]{%}{x}", "\\verb*+%\r$x$", "\\verb😀%😁\n%c"] {
            let runs = lexed(Array(text.utf16), .latex)
            XCTAssertTrue(roles(runs) == stringLexerRoles(text, .latex), text)
            XCTAssertEqual(runs.proseRanges, stringProse(text), text)
        }
    }

    /// R11M-14: a listing's body is printed text, so a `$` there opens no
    /// math and the folds and prose after it stand, also in an environment
    /// the file declares as a listing.
    func testADollarInsideAListingLeavesTheFoldsAndProseAfterIt() {
        for (declaration, env) in [("", "lstlisting"), ("\\lstnewenvironment{code}{}{}\n", "code"),
                                   ("\\newminted[py]{python}{}\n", "py*")] {
            let text = declaration + "\\begin{document}\n\\section{Intro}\n\\begin{figure}\n\\begin{\(env)}[label=x]\n"
                + "echo $HOME % kept\n\\end{\(env)}\n\\end{figure}\nAfter $x + y$ prose words.\n\\end{document}\n"
            let index = lexed(Array(text.utf16), .latex)
            XCTAssertEqual(index.outline.map(\.kind), [.begin("document"), .section(2), .begin("figure"), .begin(env), .end(env),
                                                     .end("figure"), .end("document")], env)
            XCTAssertEqual(index.outline, stringLexerOutline(text), env)
            XCTAssertTrue(roles(index) == stringLexerRoles(text, .latex), env)
            let units = Array(text.utf16)
            XCTAssertEqual(index.proseRanges.suffix(3).map { String(decoding: units[$0], as: UTF16.self) },
                           ["After", "prose", "words."], env)
        }
    }

    func testInlineListingsAreNotProseAndAnUnclosedVerbEndsAtItsLine() {
        for terminator in ["\n", "\r", "\r\n"] {
            let text = "Before \\lstinline|code| \\lstinline[x]{more} middle \\verb|unclosed" + terminator + "next"
            let runs = lexed(Array(text.utf16), .latex)
            XCTAssertEqual(runs.proseRanges, stringProse(text), terminator.debugDescription)
            XCTAssertEqual(runs.proseRanges.map { String(decoding: Array(text.utf16)[$0], as: UTF16.self) },
                           ["Before", "middle", "next"], terminator.debugDescription)
        }
    }

    /// R12M-55: the spell checker marked the pieces of an accented word. A
    /// piece is what pdfTeX prints inside a longer word.
    func testPiecesOfAnAccentedWordAreNotProseToSpellCheck() throws {
        let cases: [(line: String, words: [String])] = [
            (#"Schr\"odinger"#, []),
            (#"G\'erard"#, []),
            (#"Fran\c{c}ois"#, []),
            (#"Fran\c cois"#, []),
            (#"Fran{\c c}ois"#, []),
            (#"Fran{\c{c}}ois"#, []),
            (#"Erd\H os"#, []),
            (#"Schr{\"o}dinger"#, []),
            (#"Schr\"{o}dinger"#, []),
            (#"na\"\i ve"#, []),
            (#"na{\"\i}ve"#, []),
            (#"\'Ecole normale"#, ["normale"]),
            (#"{\v S}koda auto"#, ["auto"]),
            (#"Dvo\v{r}\'ak"#, []),
            (#"\emph{caf\'e} plain"#, ["plain"]),
            (#"plain \'etude, plain"#, ["plain", "plain"]),
            (#"\`a la carte"#, ["la", "carte"]),
            (#"line\\ next"#, ["line", "next"]),
            (#"line\\"plain""#, ["line", "plain"]),
            (#"\emph{word}plain"#, ["word", "plain"]),
            (#"one {two} three"#, ["one", "two", "three"]),
        ]
        let word = try NSRegularExpression(pattern: "(?<![\\\\A-Za-z])[A-Za-z]{2,}")
        for (line, words) in cases {
            let text = "\\begin{document}\n가 𝄞 " + line + "\n\\end{document}\n"
            let units = Array(text.utf16)
            let index = lexed(units, .latex)
            let body = (text as NSString).range(of: line)
            let checked = word.matches(in: text, range: body)
                .filter { index.isProse(Range($0.range)!) { Array(units[$0]) } }
                .map { (text as NSString).substring(with: $0.range) }
            XCTAssertEqual(checked, words, line)
        }
    }

    /// An environment name ends at a lone CR as at LF, so neither pairs.
    func testAnEnvironmentNameEndsAtACarriageReturn() {
        for terminator in ["\n", "\r"] {
            let text = "\\begin{a" + terminator + "}\\end{a" + terminator + "}"
            XCTAssertNil(lexed(Array(text.utf16), .latex).matchingEnvironmentPair(in: text, at: 0), terminator.debugDescription)
        }
    }

    /// An unmatched opener early in the text must not make every later
    /// edit re-lex from it, unless the edit could close it.
    func testEditsThatCannotCloseAnEarlierOpenerStayLocal() {
        let filler = String(repeating: "word \\cmd text\n", count: 8_000)
        for opener in ["$", "$$", "\\(", "\\["] {
            var text = Array("\(opener) stray\n\(filler)".utf16)
            var runs = lexed(text, .latex)
            for (offset, insert) in [(100_000, "x"), (100_010, "x y\n"), (100_020, "\\)"), (100_030, "$")] {
                let units = Array(insert.utf16)
                text.insert(contentsOf: units, at: offset)
                let rebuilt = runs.update(editStart: offset, unchangedTail: text.count - offset - units.count,
                                          newLength: text.count) { Array(text[$0]) }
                XCTAssertEqual(runs, lexed(text, .latex), "\(opener) \(insert)")
                if !insert.contains(where: { "\\$)]".contains($0) }) {
                    XCTAssertLessThan(rebuilt.count, 4_096, "\(opener) \(insert) re-lexed \(rebuilt)")
                }
            }
        }
    }

    /// An unmatched opener reads to the end of the text, so closing it later
    /// recolors everything after it.
    func testClosingAnUnmatchedOpenerRecolorsTheRest() {
        for (opener, closer) in [("$", "$"), ("\\(", "\\)"), ("\\[", "\\]"), ("$$", "$$")] {
            var text = Array("a \(opener)b\n\\cmd c\n% d\n\\cmd e\n".utf16)
            var runs = lexed(text, .latex)
            let location = text.count - 2
            text.insert(contentsOf: Array(closer.utf16), at: location)
            _ = runs.update(editStart: location, unchangedTail: 2, newLength: text.count) { Array(text[$0]) }
            XCTAssertEqual(runs, lexed(text, .latex), opener)
            XCTAssertEqual(runs.runs[runs.runIndex(containing: 8)].role, .math, opener)
        }
    }

    func testMatchingEnvironmentPairHandlesNestingCommentsVerbatimAndOrphans() {
        let text = [
            "\\begin{itemize}",
            "  % \\begin{itemize}",
            "  \\begin{itemize}",
            "    \\item inner",
            "  \\end{itemize}",
            "  \\begin{verbatim}",
            "    \\end{itemize}",
            "  \\end{verbatim}",
            "\\end{itemize}",
            "\\begin {align}",
            "  x = 1",
            "\\end{align}",
            "\\begin{orphan}",
        ].joined(separator: "\n") + "\n"
        let index = lexed(Array(text.utf16), .latex)
        let ns = text as NSString

        let outerBegin = 0..<"\\begin{itemize}".utf16.count
        let outerEndStart = ns.range(of: "\\end{itemize}", options: .backwards).location
        let outerEnd = outerEndStart..<(outerEndStart + "\\end{itemize}".utf16.count)

        XCTAssertEqual(index.matchingEnvironmentPair(in: text, at: outerBegin.lowerBound)?.0, outerBegin)
        XCTAssertEqual(index.matchingEnvironmentPair(in: text, at: outerBegin.lowerBound)?.1, outerEnd)
        XCTAssertEqual(index.matchingEnvironmentPair(in: text, at: outerBegin.upperBound)?.1, outerEnd)
        XCTAssertEqual(index.matchingEnvironmentPair(in: text, at: outerEnd.lowerBound + 3)?.0, outerBegin)

        let innerBeginStart = ns.range(of: "  \\begin{itemize}").location + 2
        let innerBegin = innerBeginStart..<(innerBeginStart + "\\begin{itemize}".utf16.count)
        let innerEndStart = ns.range(of: "  \\end{itemize}").location + 2
        let innerEnd = innerEndStart..<(innerEndStart + "\\end{itemize}".utf16.count)
        XCTAssertEqual(index.matchingEnvironmentPair(in: text, at: innerBegin.lowerBound + 2)?.1, innerEnd)
        XCTAssertEqual(index.matchingEnvironmentPair(in: text, at: innerEnd.upperBound)?.0, innerBegin)

        let commentPos = ns.range(of: "% \\begin{itemize}").location + 4
        XCTAssertNil(index.matchingEnvironmentPair(in: text, at: commentPos))
        let verbEndPos = ns.range(of: "    \\end{itemize}").location + 6
        XCTAssertNil(index.matchingEnvironmentPair(in: text, at: verbEndPos))

        let alignBeginStart = ns.range(of: "\\begin {align}").location
        let alignBegin = alignBeginStart..<(alignBeginStart + "\\begin {align}".utf16.count)
        let alignEndStart = ns.range(of: "\\end{align}").location
        let alignEnd = alignEndStart..<(alignEndStart + "\\end{align}".utf16.count)
        XCTAssertEqual(index.matchingEnvironmentPair(in: text, at: alignBegin.lowerBound + 2)?.1, alignEnd)

        let orphanPos = ns.range(of: "\\begin{orphan}").location + 2
        XCTAssertNil(index.matchingEnvironmentPair(in: text, at: orphanPos))
        let plainPos = ns.range(of: "inner").location
        XCTAssertNil(index.matchingEnvironmentPair(in: text, at: plainPos))
    }

    /// R14M-38: custom verbatim environments declared by `\lstnewenvironment`,
    /// `\newminted`, `\DefineVerbatimEnvironment`, and `\newtcblisting` are
    /// excluded from `TeXSyntaxIndex.proseRanges` and `isProse`, including
    /// same-line declarations and incremental edits.
    func testCustomDeclaredVerbatimEnvironmentsAreExcludedFromProseRanges() {
        let text = """
        \\documentclass{article}
        \\lstnewenvironment{mycode}{}{}
        \\newminted{python}
        \\DefineVerbatimEnvironment{myverb}{Verbatim}{}
        \\newtcblisting{mybox}{}
        \\begin{document}
        Hello world.
        \\begin{mycode}
        int foo_bar_baz = 42;
        \\end{mycode}
        \\begin{pythoncode}
        def calc_eigenvals(mat_x): return mat_x
        \\end{pythoncode}
        \\begin{myverb}
        raw_verbatim_identifier_xyz
        \\end{myverb}
        \\begin{mybox}
        tcb_listing_code
        \\end{mybox}
        \\end{document}
        """
        let units = Array(text.utf16)
        let index = lexed(units, .latex)
        XCTAssertEqual(index.proseRanges, stringProse(text))
        XCTAssertEqual(index.proseRanges.map { String(decoding: units[$0], as: UTF16.self) }, ["Hello", "world."])
        let ns = text as NSString
        for ident in ["foo_bar_baz", "calc_eigenvals", "raw_verbatim_identifier_xyz", "tcb_listing_code"] {
            let range = Range(ns.range(of: ident))!
            XCTAssertFalse(index.isProse(range) { Array(units[$0]) }, ident)
        }

        // Same-line declaration before `\begin{inlinecode}` must take effect immediately.
        let sameLine = "\\lstnewenvironment{inlinecode}{}{}\\begin{document}One \\begin{inlinecode}skip_ident\\end{inlinecode} two\\end{document}"
        let sameUnits = Array(sameLine.utf16)
        let sameIndex = lexed(sameUnits, .latex)
        XCTAssertEqual(sameIndex.proseRanges, stringProse(sameLine))
        XCTAssertEqual(sameIndex.proseRanges.map { String(decoding: sameUnits[$0], as: UTF16.self) }, ["One", "two"])

        // Incremental addition and removal of a verbatim declaration updates proseRanges identically to a full lex.
        let base = "\n\\begin{document}\nHello\n\\begin{mycode}\ncode_word\n\\end{mycode}\n\\end{document}\n"
        var buf = Array(base.utf16)
        var inc = lexed(buf, .latex)
        let decl = Array("\\lstnewenvironment{mycode}{}{}".utf16)
        buf.insert(contentsOf: decl, at: 0)
        _ = inc.update(editStart: 0, unchangedTail: base.utf16.count, newLength: buf.count) { Array(buf[$0]) }
        XCTAssertEqual(inc, lexed(buf, .latex))
        XCTAssertEqual(inc.proseRanges.map { String(decoding: buf[$0], as: UTF16.self) }, ["Hello"])

        buf.removeSubrange(0..<decl.count)
        _ = inc.update(editStart: 0, unchangedTail: base.utf16.count, newLength: buf.count) { Array(buf[$0]) }
        XCTAssertEqual(inc, lexed(buf, .latex))
        XCTAssertEqual(inc.proseRanges.map { String(decoding: buf[$0], as: UTF16.self) }, ["Hello", "code_word"])
    }
}
