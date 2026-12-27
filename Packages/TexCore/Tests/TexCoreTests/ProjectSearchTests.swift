import ProjectCore
import XCTest

/// Ported to `Linux/crates/project-core/tests/search.rs` — keep both
/// suites aligned.
final class ProjectSearchTests: XCTestCase {
    private func opts(_ query: String, caseSensitive: Bool = false, wholeWord: Bool = false, regex: Bool = false) -> SearchOptions {
        SearchOptions(query: query, caseSensitive: caseSensitive, wholeWord: wholeWord, regex: regex)
    }

    private func ranges(_ text: String, _ options: SearchOptions) throws -> [[Int]] {
        try ProjectSearch.search(text, options: options).map { [$0.line, $0.range.lowerBound, $0.range.upperBound] }
    }

    func testLiteralMatchesEveryOccurrenceWithLineAndPreview() throws {
        let found = try ProjectSearch.search("foo bar foo", options: opts("foo"))
        XCTAssertEqual(found.count, 2)
        XCTAssertEqual(found[0].line, 1)
        XCTAssertEqual(found[0].range, 0..<3)
        XCTAssertEqual(found[1].line, 1)
        XCTAssertEqual(found[1].range, 8..<11)
        XCTAssertEqual(found[0].preview, "foo bar foo")
    }

    func testLiteralQueryEscapesRegexMetacharacters() throws {
        XCTAssertEqual(try ranges("a.b axb", opts("a.b")), [[1, 0, 3]])
        XCTAssertEqual(try ranges("f(x)", opts("(")), [[1, 1, 2]])
    }

    func testCaseSensitivityToggle() throws {
        XCTAssertEqual(try ranges("Foo foo FOO", opts("foo")).count, 3)
        XCTAssertEqual(try ranges("Foo foo FOO", opts("foo", caseSensitive: true)), [[1, 4, 7]])
    }

    func testWholeWordRejectsMatchesInsideWords() throws {
        XCTAssertEqual(
            try ranges("cat concat cat_ cats cat.", opts("cat", wholeWord: true)),
            [[1, 0, 3], [1, 21, 24]]
        )
    }

    func testWholeWordOnlyChecksWordCharacterEdges() throws {
        XCTAssertEqual(
            try ranges("\\section \\sections a\\section", opts("\\section", wholeWord: true)),
            [[1, 0, 8], [1, 20, 28]]
        )
    }

    /// R11M-27: a whole-word match that overlaps a rejected one is still
    /// found, on every search path, and Replace All reaches it.
    func testWholeWordFindsAMatchOverlappingARejectedOne() throws {
        for options in [opts("a-a", wholeWord: true), opts("a-a", caseSensitive: true, wholeWord: true),
                        opts("a.a", wholeWord: true, regex: true)] {
            XCTAssertEqual(try ranges("xa-a-a", options), [[1, 3, 6]], "\(options)")
            XCTAssertEqual(try ranges("é xa-a-a", options), [[1, 5, 8]], "\(options)")
            XCTAssertEqual(try ProjectSearch.replaceAll("xa-a-a", options: options, with: "b").text, "xa-b", "\(options)")
        }
        XCTAssertEqual(try ranges("11 1 1", opts("1 1", wholeWord: true)), [[1, 3, 6]])
        XCTAssertEqual(try ProjectSearch.replaceAll("11 1 1", options: opts("1 1", wholeWord: true), with: "2").count, 1)
    }

    func testMatchesReportTheirLineAndLinePreview() throws {
        let found = try ProjectSearch.search("alpha\nbeta\ngamma beta", options: opts("beta"))
        XCTAssertEqual(found[0].line, 2)
        XCTAssertEqual(found[0].range, 6..<10)
        XCTAssertEqual(found[0].preview, "beta")
        XCTAssertEqual(found[1].line, 3)
        XCTAssertEqual(found[1].range, 17..<21)
        XCTAssertEqual(found[1].preview, "gamma beta")
        XCTAssertEqual([found[0].column, found[1].column], [0, 6])
        let crlf = try ProjectSearch.search("a\r\nb\r\n", options: opts("b"))
        XCTAssertEqual(crlf[0].line, 2)
        XCTAssertEqual(crlf[0].preview, "b")
    }

    /// Hits number lines as TeX and the editor's jump do: LF, CRLF and a
    /// lone CR each end one line, on the ASCII, mixed UTF-8 and regex paths.
    func testHitLinesCountLoneCarriageReturns() throws {
        func places(_ text: String, _ options: SearchOptions) throws -> [[Int]] {
            try ProjectSearch.search(text, options: options).map { [$0.line, $0.column] }
        }
        for options in [opts("c"), opts("c", caseSensitive: true), opts("c", regex: true)] {
            XCTAssertEqual(try places("a\rb\nc\n", options), [[3, 0]])
            XCTAssertEqual(try places("é\rb\nc\n", options), [[3, 0]])
            XCTAssertEqual(try places("a\rb\rxc\r", options), [[3, 1]])
            XCTAssertEqual(try places("a\r\n\r\nc", options), [[3, 0]])
            XCTAssertEqual(try places("é\n\r\rc", options), [[4, 0]])
        }
        let hit = try XCTUnwrap(ProjectSearch.search("a\rb c\rd", options: opts("c")).first)
        XCTAssertEqual(hit.preview, "b c")
        // A match on the LF of a CRLF belongs to the line that CRLF ends.
        let lf = try XCTUnwrap(ProjectSearch.search("ab\r\nc", options: opts("\\n", regex: true)).first)
        XCTAssertEqual([lf.line, lf.column], [1, 3])
    }

    func testRegexModeMatchesAndExpandsCaptureGroups() throws {
        let re = opts("[a-z](\\d+)", regex: true)
        XCTAssertEqual(try ranges("x1 y22 z333", re), [[1, 0, 2], [1, 3, 6], [1, 7, 11]])
        let replaced = try ProjectSearch.replaceAll("x1 y22 z333", options: re, with: "$1-")
        XCTAssertEqual(replaced.text, "1- 22- 333-")
        XCTAssertEqual(replaced.count, 3)
    }

    /// MAC-19: Replace all stops once its output would pass the reader's
    /// limit, in literal and regex mode (captures included), instead of
    /// building a file the app cannot reopen. At the limit it still runs.
    func testReplaceAllRefusesOutputPastTheTextLimit() throws {
        // The reported case: 16,385 one-byte matches each become 2,048 bytes.
        let text = String(repeating: "a", count: 16_385)
        let wide = String(repeating: "b", count: 2_048)
        XCTAssertThrowsError(try ProjectSearch.replaceAll(text, options: opts("a"), with: wide)) {
            XCTAssertEqual($0 as? ProjectSearchError, .resultTooLarge)
        }
        let fitting = try ProjectSearch.replaceAll(text, options: opts("a"), with: String(repeating: "b", count: 2_047))
        XCTAssertLessThanOrEqual(fitting.text.utf8.count, ProjectSearch.maxTextBytes)
        XCTAssertEqual(fitting.count, 16_385)

        func replace(_ text: String, _ options: SearchOptions, _ template: String, max: Int) throws -> String {
            try ProjectSearch.replaceAll(text, options: options, with: template, maxBytes: max).text
        }
        XCTAssertEqual(try replace("x a x", opts("a"), "bb", max: 6), "x bb x")
        XCTAssertThrowsError(try replace("x a x", opts("a"), "bbb", max: 6))
        // Multi-byte text counts in UTF-8 bytes, not characters.
        XCTAssertThrowsError(try replace("a", opts("a"), "\u{D55C}\u{D55C}", max: 5))
        XCTAssertEqual(try replace("a", opts("a"), "\u{D55C}", max: 3), "\u{D55C}")
        // One match whose capture repeats in the template, and the text after the last match.
        let capture = opts("(a+)", regex: true)
        XCTAssertEqual(try replace("aaa-", capture, "$1$1", max: 7), "aaaaaa-")
        XCTAssertThrowsError(try replace("aaa-", capture, "$1$1$1", max: 9))
        XCTAssertThrowsError(try replace("aaa-", capture, "${1}${1}", max: 6))
        XCTAssertThrowsError(try replace("aaa-", capture, "$1-long-literal-tail", max: 12))

        // A preview of a huge expansion keeps its short excerpt.
        let big = String(repeating: "a", count: 1 << 16)
        let compiled = try XCTUnwrap(try ProjectSearch.compile(opts("(a+)", regex: true)))
        let preview = ProjectSearch.previewReplacements(big, query: compiled, with: String(repeating: "$1", count: 64), limit: 1)
        XCTAssertEqual(preview.count, 1)
        XCTAssertTrue(preview[0].after.hasSuffix("…"))
        XCTAssertLessThan(preview[0].after.utf8.count, 1_024)
    }

    /// Shared template rule (both ports): in regex mode `$N` and `${N}` insert
    /// group N, `$$` inserts `$`; every other character, `\` included, is
    /// literal. `$N` takes the longest digit run that names an existing group,
    /// so `$1st` is group 1 then `st`; a missing group inserts nothing.
    func testRegexReplacementTemplateKeepsBackslashesAndExpandsDollarGroups() throws {
        func rep(_ text: String, _ query: String, _ template: String) throws -> String {
            try ProjectSearch.replaceAll(text, options: opts(query, regex: true), with: template).text
        }
        let emph = "\\\\emph\\{([^}]*)\\}"
        XCTAssertEqual(try rep("\\emph{a} \\emph{b}", emph, "\\textit{$1}"), "\\textit{a} \\textit{b}")
        XCTAssertEqual(try rep("ab", "(a)(b)", "$1x"), "ax")
        XCTAssertEqual(try rep("ab", "(a)(b)", "$1st"), "ast")
        XCTAssertEqual(try rep("ab", "(a)(b)", "${1}x"), "ax")
        XCTAssertEqual(try rep("ab", "(a)(b)", "$12"), "a2")
        XCTAssertEqual(try rep("ab", "(a)(b)", "$3|${3}"), "|")
        XCTAssertEqual(try rep("ab", "(a)(b)", "$$1 $x $"), "$1 $x $")
        XCTAssertEqual(try rep("ab", "(a)(b)", "\\$2\\n"), "\\b\\n")
        XCTAssertEqual(try rep("ab", "(a)|(z)", "[$2]"), "[]b")
    }

    func testRegexAnchorsMatchBeforeCRLF() throws {
        let text = "foo\r\nbar foo\r\nfoo"
        XCTAssertEqual(try ranges(text, opts("foo$", regex: true)), [[1, 0, 3], [2, 9, 12], [3, 14, 17]])
        XCTAssertEqual(try ranges(text, opts("^bar", regex: true)), [[2, 5, 8]])
    }

    func testRegexAnchorsMatchAtLineBoundaries() throws {
        XCTAssertEqual(try ranges("abc\nbeta\nb x", opts("^b\\w*$", regex: true)), [[2, 4, 8]])
    }

    func testInvalidRegexIsAnErrorForSearchAndReplace() {
        let re = opts("(", regex: true)
        XCTAssertThrowsError(try ProjectSearch.search("f(x)", options: re))
        XCTAssertThrowsError(try ProjectSearch.replaceAll("f(x)", options: re, with: "y"))
    }

    func testRangesAreUTF16OffsetsWithNonASCIIText() throws {
        let found = try ProjectSearch.search("é😀 foo\n😀foo", options: opts("foo"))
        XCTAssertEqual(found[0].line, 1)
        XCTAssertEqual(found[0].range, 4..<7)
        XCTAssertEqual(found[1].line, 2)
        XCTAssertEqual(found[1].range, 10..<13)
        XCTAssertEqual([found[0].column, found[1].column], [4, 2])
        XCTAssertEqual(found[1].preview, "😀foo")
        XCTAssertEqual(try ranges("ÄRGER ärger", opts("ärger")), [[1, 0, 5], [1, 6, 11]])
    }

    func testZeroLengthRegexMatchesAreSkippedAndDoNotLoop() throws {
        let star = opts("x*", regex: true)
        XCTAssertEqual(try ranges("abc", star), [])
        let unchanged = try ProjectSearch.replaceAll("abc", options: star, with: "-")
        XCTAssertEqual(unchanged.text, "abc")
        XCTAssertEqual(unchanged.count, 0)
        XCTAssertEqual(try ranges("a\nb", opts("^", regex: true)), [])
        let aStar = opts("a*", regex: true)
        XCTAssertEqual(try ranges("baaac", aStar), [[1, 1, 4]])
        let replaced = try ProjectSearch.replaceAll("baaac", options: aStar, with: "-")
        XCTAssertEqual(replaced.text, "b-c")
        XCTAssertEqual(replaced.count, 1)
    }

    func testLiteralModeInsertsTheReplacementVerbatim() throws {
        let replaced = try ProjectSearch.replaceAll("a a", options: opts("a"), with: "$1\\")
        XCTAssertEqual(replaced.text, "$1\\ $1\\")
        XCTAssertEqual(replaced.count, 2)
    }

    func testReplaceHonoursCaseAndWholeWord() throws {
        let both = try ProjectSearch.replaceAll("Foo foo", options: opts("foo"), with: "bar")
        XCTAssertEqual(both.text, "bar bar")
        XCTAssertEqual(both.count, 2)
        let whole = try ProjectSearch.replaceAll("cat concat", options: opts("cat", wholeWord: true), with: "dog")
        XCTAssertEqual(whole.text, "dog concat")
        XCTAssertEqual(whole.count, 1)
    }

    /// A preview shows the match as the whole text has it: across lines, with
    /// its groups expanded, and with the context a pattern needs.
    func testReplacementPreviewsComeFromTheWholeTextMatch() throws {
        func previews(_ text: String, _ options: SearchOptions, _ replacement: String, limit: Int = 10) throws -> [[String]] {
            let compiled = try XCTUnwrap(try ProjectSearch.compile(options))
            return ProjectSearch.previewReplacements(text, query: compiled, with: replacement, limit: limit)
                .map { [$0.before, $0.after] }
        }
        XCTAssertEqual(try previews("red\nblue\n", opts("red\\s+blue", regex: true), "green"), [["red↵blue", "green"]])
        XCTAssertEqual(
            try previews("a red\r\nblue b\r\nc", opts("(red)\\s+(blue)", regex: true), "$2 $1"),
            [["a red↵blue b", "a blue red b"]]
        )
        XCTAssertEqual(try previews("end\nnext\n", opts("end\\n", regex: true), ""), [["end↵next", "next"]])
        // A lone CR ends the excerpt's lines too, and a CRLF shows one ↵.
        XCTAssertEqual(try previews("x\ra red\r\nblue\rb", opts("red\\s+blue", regex: true), "g"), [["a red↵blue", "a g"]])
        XCTAssertEqual(try previews("x\rred\rblue\ry", opts("red\\s+blue", regex: true), "g"), [["red↵blue", "g"]])
        XCTAssertEqual(try previews("  é😀 한글 foo\r\n", opts("foo"), "bar"), [["é😀 한글 foo", "é😀 한글 bar"]])
        // Each row replaces its own match only; the literal `$1` stays.
        XCTAssertEqual(try previews("  a b a", opts("a"), "$1"), [["a b a", "$1 b a"], ["a b a", "a b $1"]])
        // A long line is cut around the match on both sides.
        let long = String(repeating: "a", count: 5000) + "X" + String(repeating: "b", count: 5000)
        func around(_ shown: String, _ tail: Int) -> String {
            "…" + String(repeating: "a", count: 26) + shown + String(repeating: "b", count: tail) + "…"
        }
        XCTAssertEqual(try previews(long, opts("x"), "yz"), [[around("X", 199), around("yz", 198)]])
        XCTAssertEqual(try previews("a a a", opts("a"), "b", limit: 2).count, 2)
    }

    func testEmptyQueryFindsNothing() throws {
        XCTAssertEqual(try ranges("abc", opts("")), [])
        let unchanged = try ProjectSearch.replaceAll("abc", options: opts(""), with: "x")
        XCTAssertEqual(unchanged.text, "abc")
        XCTAssertEqual(unchanged.count, 0)
    }

    func testChangedSpanIsTheSmallestUTF16Edit() {
        func span(_ old: String, _ new: String) -> [String] {
            let result = ProjectSearch.changedSpan(old, new)
            return ["\(result.range.lowerBound)..<\(result.range.upperBound)", result.replacement]
        }
        XCTAssertEqual(span("é cat\nkeep\ncat end\n", "é dog\nkeep\ndog end\n"), ["2..<14", "dog\nkeep\ndog"])
        XCTAssertEqual(span("abc", "abc"), ["3..<3", ""])
        XCTAssertEqual(span("ab", "aXb"), ["1..<1", "X"])
        XCTAssertEqual(span("aa", "aaa"), ["2..<2", "a"])
        XCTAssertEqual(span("😀a😀", "😀b😀"), ["2..<3", "b"])
        XCTAssertEqual(span("e\u{301}", "\u{e9}"), ["0..<2", "\u{e9}"])
    }

    func testCompiledQueryAndFastPathsMatchReferenceRegex() throws {
        struct ExpectedMatch: Equatable {
            let line: Int
            let column: Int
            let range: Range<Int>
            let preview: String
        }
        // Reference implementation matching the pre-optimization NSRegularExpression behavior.
        func referenceSearch(_ text: String, _ options: SearchOptions) throws -> [ExpectedMatch] {
            guard !options.query.isEmpty else { return [] }
            let pattern = options.regex ? options.query : NSRegularExpression.escapedPattern(for: options.query)
            var flags: NSRegularExpression.Options = [.anchorsMatchLines]
            if !options.caseSensitive { flags.insert(.caseInsensitive) }
            let regex = try NSRegularExpression(pattern: pattern, options: flags)
            let ns = text as NSString
            func isWord(_ s: Unicode.Scalar) -> Bool {
                if s == "_" || s.properties.isAlphabetic || s.properties.numericType != nil {
                    return true
                }
                switch s.properties.generalCategory {
                case .nonspacingMark, .spacingMark, .enclosingMark:
                    return true
                default:
                    return false
                }
            }
            func before(_ loc: Int) -> Unicode.Scalar? {
                guard loc > 0 else { return nil }
                let start = loc >= 2 && UTF16.isTrailSurrogate(ns.character(at: loc - 1)) ? loc - 2 : loc - 1
                return ns.substring(with: NSRange(location: start, length: loc - start)).unicodeScalars.first
            }
            func after(_ loc: Int) -> Unicode.Scalar? {
                guard loc < ns.length else { return nil }
                let len = loc + 1 < ns.length && UTF16.isLeadSurrogate(ns.character(at: loc)) ? 2 : 1
                return ns.substring(with: NSRange(location: loc, length: len)).unicodeScalars.first
            }
            var line = 1, lineStart = 0, scanned = 0
            var found: [ExpectedMatch] = []
            // A rejected whole-word match resumes one character after its start (R11M-27).
            var start = 0
            while start <= ns.length, let result = regex.firstMatch(
                in: text, options: [.withTransparentBounds, .withoutAnchoringBounds],
                range: NSRange(location: start, length: ns.length - start)
            ) {
                let r = result.range
                start = NSMaxRange(r)
                guard r.length > 0 else { start += 1; continue }
                if options.wholeWord {
                    let sw = after(r.location).map(isWord) ?? false
                    let ew = before(NSMaxRange(r)).map(isWord) ?? false
                    if (sw && (before(r.location).map(isWord) ?? false)) || (ew && (after(NSMaxRange(r)).map(isWord) ?? false)) {
                        start = r.location + (UTF16.isLeadSurrogate(ns.character(at: r.location)) ? 2 : 1)
                        continue
                    }
                }
                // TeX lines: LF, CRLF and a lone CR each end one.
                for i in scanned..<r.location {
                    let unit = ns.character(at: i)
                    if unit == 0x0A || (unit == 0x0D && (i + 1 == ns.length || ns.character(at: i + 1) != 0x0A)) {
                        line += 1
                        lineStart = i + 1
                    }
                }
                scanned = r.location
                var end = lineStart
                while end < ns.length, ns.character(at: end) != 0x0A, ns.character(at: end) != 0x0D { end += 1 }
                let preview = ns.substring(with: NSRange(location: lineStart, length: end - lineStart))
                found.append(ExpectedMatch(line: line, column: r.location - lineStart, range: r.location..<NSMaxRange(r), preview: preview))
            }
            return found
        }

        let texts = [
            "foo FOO foo\r\nbar foo\r\r\n\\section{Intro} \\sections{More}\nxa-a-a a-a aaa",
            "é😀 foo\n😀foo écat caté 😀cat😀\n한글 section Section SECTION\n",
            "Kelvin \u{212A} and long \u{017F} and ÄRGER ärger",
            "single_line_no_newline_match_at_end_foo",
            "a\nb\na\nb\n",
            "foo\rbar foo\r\rfoo\r",
            "é foo\rfoo\r\nfoo\n\rfoo\r\n\r\nfoo",
            "a\r\nb\ra\nb\r\n",
            "cafe\u{0301} cafe foo\u{0301} foo",
        ]
        let queries: [SearchOptions] = [
            opts("foo"),
            opts("foo", caseSensitive: true),
            opts("foo", wholeWord: true),
            opts("foo", caseSensitive: true, wholeWord: true),
            opts("\\section"),
            opts("\\section", caseSensitive: true, wholeWord: true),
            opts("a-a", wholeWord: true),
            opts("a-a", caseSensitive: true, wholeWord: true),
            opts("aa"),
            opts("cat", caseSensitive: true, wholeWord: true),
            opts("cat", wholeWord: true),
            opts("k"),
            opts("s"),
            opts("a\nb"),
            opts("a\nb", caseSensitive: true),
            opts("\\n", regex: true),
            opts("\\r", regex: true),
            opts("^foo", regex: true),
            opts("section", caseSensitive: false),
            opts("\\\\section\\{[^}]+\\}", regex: true),
            opts("foo|bar", regex: true),
        ]

        for options in queries {
            let compiled = try XCTUnwrap(try ProjectSearch.compile(options))
            for text in texts {
                let expected = try referenceSearch(text, options)
                let actual = ProjectSearch.search(text, query: compiled).map {
                    ExpectedMatch(line: $0.line, column: $0.column, range: $0.range, preview: $0.preview)
                }
                XCTAssertEqual(actual, expected, "Diverged for query=\(options) on text=\(text.debugDescription)")
            }
        }
        XCTAssertNil(try ProjectSearch.compile(opts("")))
        XCTAssertThrowsError(try ProjectSearch.compile(opts("(", regex: true)))
    }

    func testFileFieldsKeepIncludedGlobsAndDropExcludedOnes() {
        let paths = ["main.tex", "refs.bib", "chapters/intro.tex", "chapters/old/draft.tex", "old/main.tex", "style/My.STY"]
        func keeps(_ include: String, _ exclude: String) -> [String] {
            let filter = ProjectSearch.PathFilter(SearchOptions(query: "x", include: include, exclude: exclude))
            return paths.filter(filter.matches)
        }
        XCTAssertEqual(keeps("", ""), paths)
        // `*` stays in one folder; a name pattern applies at every depth.
        XCTAssertEqual(keeps("*.tex", ""), ["main.tex", "chapters/intro.tex", "chapters/old/draft.tex", "old/main.tex"])
        XCTAssertEqual(keeps("chapters/*.tex", ""), ["chapters/intro.tex"])
        // `**` crosses folders, including none; a folder keeps what is under it.
        XCTAssertEqual(keeps("chapters/**/*.tex", ""), ["chapters/intro.tex", "chapters/old/draft.tex"])
        XCTAssertEqual(keeps("./chapters/", ""), ["chapters/intro.tex", "chapters/old/draft.tex"])
        XCTAssertEqual(keeps("chapters\\old", ""), ["chapters/old/draft.tex"])
        XCTAssertEqual(keeps("chapters/*", ""), ["chapters/intro.tex"])
        // Excludes win, lists are comma-separated, and case is ignored.
        XCTAssertEqual(keeps("", "old, *.bib"), ["main.tex", "chapters/intro.tex", "style/My.STY"])
        XCTAssertEqual(keeps("*.sty , refs.???", ""), ["refs.bib", "style/My.STY"])
        XCTAssertEqual(keeps("?ain.tex", "old/**"), ["main.tex"])
        // Many `*` over a long name must not retry the same position.
        func matches(_ include: String, _ path: String) -> Bool {
            ProjectSearch.PathFilter(SearchOptions(query: "x", include: include)).matches(path)
        }
        let long = String(repeating: "a", count: 60) + ".tex"
        XCTAssertFalse(matches(String(repeating: "*a", count: 20) + "b.tex", long))
        XCTAssertTrue(matches(String(repeating: "*a", count: 20) + ".tex", long))
        XCTAssertTrue(matches(String(repeating: "**/", count: 20) + "*.tex", String(repeating: "d/", count: 20) + "x.tex"))
    }

    /// A dense line far past the row cap is counted whole but keeps only the
    /// capped rows and previews, on every matcher path (MAC-21).
    func testLimitedSearchCountsEveryMatchAndKeepsOnlyTheLimit() throws {
        let ascii = String(repeating: "a", count: 1 << 20)
        let unicode = "é" + String(repeating: "a", count: 1 << 20)
        let cases: [(String, SearchOptions)] = [
            (ascii, opts(".", regex: true)),
            (ascii, opts("a", caseSensitive: true)),
            (ascii, opts("A")),
            (unicode, opts("A")),
            (unicode, opts("a", caseSensitive: true)),
        ]
        for (text, options) in cases {
            let compiled = try XCTUnwrap(try ProjectSearch.compile(options))
            let hits = ProjectSearch.search(text, query: compiled, limit: 2000, replacement: "x")
            let offset = text.hasPrefix("é") ? 1 : 0
            XCTAssertEqual(hits.count, 1 << 20, "\(options)")
            XCTAssertEqual(hits.matches.count, 2000, "\(options)")
            XCTAssertEqual(hits.replacements.count, 2000, "\(options)")
            XCTAssertEqual(hits.matches.last?.range, (1999 + offset)..<(2000 + offset), "\(options)")
            XCTAssertEqual(hits.matches.last?.line, 1)
            let replaced = try ProjectSearch.replaceAll(text, options: options, with: "x")
            XCTAssertEqual(replaced.count, hits.count, "\(options)")
            XCTAssertEqual(replaced.text, (offset == 1 ? "é" : "") + String(repeating: "x", count: 1 << 20), "\(options)")
        }
    }

    /// The limited pass keeps exactly the first rows the full search reports,
    /// and literal previews match the ones the same query gives as a regex.
    func testLimitedSearchIsAPrefixOfTheFullSearch() throws {
        let texts = [
            "foo FOO foo\r\nbar foo\r\r\n\\section{Intro} \\sections{More}\nfoo",
            "é😀 foo\n😀foo écat caté 😀cat😀\n한글 Foo fOO\n",
            "e\u{301}foo \u{e9}foo foo",
        ]
        let queries = [opts("foo"), opts("foo", caseSensitive: true), opts("foo", wholeWord: true), opts("f(o)o", regex: true)]
        for options in queries {
            let compiled = try XCTUnwrap(try ProjectSearch.compile(options))
            for text in texts {
                let all = ProjectSearch.search(text, query: compiled)
                for limit in [0, 1, 2, all.count, all.count + 5] {
                    let hits = ProjectSearch.search(text, query: compiled, limit: limit, replacement: "<x>")
                    XCTAssertEqual(hits.count, all.count)
                    XCTAssertEqual(hits.matches, Array(all.prefix(limit)), "\(options) \(text.debugDescription)")
                    XCTAssertEqual(hits.replacements.count, hits.matches.count)
                    XCTAssertEqual(ProjectSearch.search(text, query: compiled, limit: limit).replacements, [])
                    guard !options.regex else { continue }
                    var asRegex = options
                    asRegex.query = NSRegularExpression.escapedPattern(for: options.query)
                    asRegex.regex = true
                    let regex = try XCTUnwrap(try ProjectSearch.compile(asRegex))
                    XCTAssertEqual(
                        hits.replacements,
                        ProjectSearch.search(text, query: regex, limit: limit, replacement: "<x>").replacements
                    )
                }
            }
        }
    }

    /// R12M-07: with case ignored `ß` is no `ss` and `ﬁ` no `fi`, whatever
    /// the mode. Search, count, preview and replace agree, and every pair of
    /// letters that differ in case alone still matches. The hits are the Rust port's.
    func testIgnoredCaseComparesOneCharacterAtATime() throws {
        let text = "\\documentclass{article}\nDie Straße, STRASSE und STRAẞE. Dass ﬁnal fine. σοφός ΣΟΦΟΣ Kelvin \u{212A} İi ıI ŉ ʼn\n"
        func hits(_ query: String, wholeWord: Bool = false, regex: Bool = false) throws -> [String] {
            let options = opts(query, wholeWord: wholeWord, regex: regex)
            let compiled = try XCTUnwrap(try ProjectSearch.compile(options))
            let found = ProjectSearch.search(text, query: compiled, limit: .max, replacement: "<>")
            let matches = found.matches.map { (text as NSString).substring(with: NSRange($0.range)) }
            let replaced = try ProjectSearch.replaceAll(text, options: options, with: "<>")
            XCTAssertEqual([found.count, found.replacements.count, replaced.count], [Int](repeating: matches.count, count: 3), query)
            XCTAssertEqual(replaced.text.components(separatedBy: "<>").count - 1, matches.count, query)
            return matches
        }
        for regex in [false, true] {
            XCTAssertEqual(try hits("ß", regex: regex), ["ß", "ẞ"])
            XCTAssertEqual(try hits("ẞ", regex: regex), ["ß", "ẞ"])
            XCTAssertEqual(try hits("ss", regex: regex), ["ss", "SS", "ss"])
            XCTAssertEqual(try hits("straße", regex: regex), ["Straße", "STRAẞE"])
            XCTAssertEqual(try hits("strasse", wholeWord: true, regex: regex), ["STRASSE"])
            XCTAssertEqual(try hits("fi", regex: regex), ["fi"])
            XCTAssertEqual(try hits("ﬁ", regex: regex), ["ﬁ"])
            XCTAssertEqual(try hits("ŉ", regex: regex), ["ŉ"])
            XCTAssertEqual(try hits("σοφοσ", regex: regex), ["ΣΟΦΟΣ"])
            XCTAssertEqual(try hits("Σ", regex: regex), ["σ", "ς", "Σ", "Σ"])
            XCTAssertEqual(try hits("k", regex: regex), ["K", "\u{212A}"])
            XCTAssertEqual(try hits("ı", regex: regex), ["ı"])
            XCTAssertEqual(try hits("İ", regex: regex), ["İ"])
        }
        XCTAssertEqual(try ProjectSearch.replaceAll(text, options: opts("ß"), with: "{\\ss}").text.prefix(23), "\\documentclass{article}\n".prefix(23))
        XCTAssertEqual(try hits("stra(ß|ss)e", regex: true), ["Straße", "STRASSE", "STRAẞE"])
        XCTAssertEqual(try hits(#"\\document(?<kind>cla[sß]+)"#, regex: true), ["\\documentclass"])
        XCTAssertEqual(try hits(#"(?i)\bda[^a-r\]]s\b|\Qfine\E|\x53TRA\u1E9E\p{Lu}"#, regex: true), ["Straße", "STRAẞE", "Dass", "fine"])
    }

    func testQuotedAndNamedLiteralsUseSingleCharacterCaseFolding() throws {
        let text = #"\documentclass ß ẞ ﬁ file. [ß] SS"#
        for query in ["ß", #"\Qß\E"#, #"\x{df}"#, #"\N{LATIN SMALL LETTER SHARP S}"#] {
            let options = opts(query, regex: true)
            let result = try ProjectSearch.replaceAll(text, options: options, with: "@")
            XCTAssertEqual(result.text, #"\documentclass @ @ ﬁ file. [@] SS"#, query)
            XCTAssertEqual(try ProjectSearch.search(text, options: options).count, 3, query)
        }
        for (query, expected) in [
            (#"\Qﬁ\E"#, #"\documentclass ß ẞ @ file. [ß] SS"#),
            (#"\Q[ß]\E"#, #"\documentclass ß ẞ ﬁ file. @ SS"#),
            (#"\QSS"#, #"\documentcla@ ß ẞ ﬁ file. [ß] @"#),
        ] {
            XCTAssertEqual(try ProjectSearch.replaceAll(text, options: opts(query, regex: true), with: "@").text, expected)
        }
    }

    /// A cancelled search stops inside the file instead of scanning it all.
    func testCancelledSearchStopsWithinALargeFile() async throws {
        let text = String(repeating: "ab\n", count: 200_000)
        for options in [opts("a", caseSensitive: true), opts("A"), opts("a|b", regex: true)] {
            let compiled = try XCTUnwrap(try ProjectSearch.compile(options))
            let hits = await Task { () -> SearchHits in
                withUnsafeCurrentTask { $0?.cancel() }
                return ProjectSearch.search(text, query: compiled, limit: 10)
            }.value
            XCTAssertLessThan(hits.count, 200_000, "\(options)")
            XCTAssertEqual(ProjectSearch.search(text, query: compiled, limit: 10).count, options.regex ? 400_000 : 200_000)
        }
    }

    func testCancelledBacktrackingRegexStopsBeforeMatching() async throws {
        let evilLine = String(repeating: "a ", count: 28) + "!"
        let text = Array(repeating: evilLine, count: 60).joined(separator: "\n")
        let compiled = try XCTUnwrap(try ProjectSearch.compile(opts("^(\\w+\\s?)+$", regex: true)))
        let start = Date()
        let task = Task.detached {
            ProjectSearch.search(text, query: compiled, limit: 10)
        }
        try await Task.sleep(for: .milliseconds(100))
        task.cancel()
        _ = await task.value
        XCTAssertLessThan(Date().timeIntervalSince(start), 2.0)
    }

    /// R14M-36: `foldingByCharacter` tracks `(?x)`/`(?-x)`/`(?x:...)` comments,
    /// arbitrary `[...]` character-class nesting (including POSIX and `\Q...\E`
    /// inside `[...]`), and `\0` octal escapes.
    func testFoldingByCharacterHandlesFreeSpacingCommentsNestedClassesAndOctalEscapes() throws {
        // 1. (?x) free-spacing comments containing \Q, [, or (?< must not truncate or corrupt patterns.
        XCTAssertEqual(try ranges("foobar", opts("(?x)foo # \\Q\nbar", regex: true)), [[1, 0, 6]])
        XCTAssertEqual(try ranges("foo", opts("(?x)foo # \\Q\nbar", regex: true)), [])
        XCTAssertEqual(try ranges("foo\\documentclass", opts("(?x)foo # \\Q\nß", regex: true)), [])
        XCTAssertEqual(try ranges("fooß", opts("(?x)foo # \\Q\nß", regex: true)), [[1, 0, 4]])
        XCTAssertEqual(try ranges("foo\\documentclass", opts("(?x)foo # [\nß # ]", regex: true)), [])
        XCTAssertEqual(try ranges("foobar]", opts("(?x)foo # [\nbar]", regex: true)), [[1, 0, 7]])
        XCTAssertEqual(try ranges("foobar", opts("(?x)foo # (?<\nbar", regex: true)), [[1, 0, 6]])
        XCTAssertEqual(try ranges("foobar", opts("(?x)\n# match word\nfoo\n# another \\Q comment\nbar", regex: true)), [[1, 0, 6]])
        // Scoped (?x:...) and (?-x) / (?imxs-x:...) restore outer free-spacing state properly.
        XCTAssertEqual(try ranges("foobar # baz", opts("(?x:foo # \\Q\nbar) # baz", regex: true)), [[1, 0, 12]])
        XCTAssertEqual(try ranges("foo # barbaz", opts("(?x)foo(?imxs-x: # bar) # \\Q\nbaz", regex: true)), [[1, 0, 12]])
        XCTAssertEqual(try ranges("foo bar", opts("(?x)foo(?-x) bar", regex: true)), [[1, 0, 7]])
        XCTAssertEqual(try ranges("b", opts("(?x)[a # ]\n b]", regex: true)), [[1, 0, 1]])
        XCTAssertEqual(try ranges("# foo", opts("(?x)\\Q# foo\\E", regex: true)), [[1, 0, 5]])

        // 2. Character classes: \Q...\E inside [...], nested POSIX/ICU sets, and leading ].
        XCTAssertEqual(try ranges("D800\\x{}", opts(#"[\Q]a\E]"#, regex: true)), [])
        XCTAssertEqual(try ranges("]a x", opts(#"[\Q]a\E]"#, regex: true)), [[1, 0, 1], [1, 1, 2]])
        XCTAssertEqual(try ranges("]FOO", opts(#"[\Q]\E]\Qfoo\E"#, regex: true)), [[1, 0, 4]])
        XCTAssertEqual(try ranges("m", opts(#"[[[a-z]]]"#, regex: true)), [[1, 0, 1]])
        XCTAssertEqual(try ranges("ss", opts(#"[[[a-zß]]&&[ß]]"#, regex: true)), [])
        XCTAssertEqual(try ranges("ß", opts(#"[[[a-zß]]&&[ß]]"#, regex: true)), [[1, 0, 1]])
        XCTAssertEqual(try ranges("a", opts(#"[[:alpha:]a]"#, regex: true)), [[1, 0, 1]])
        XCTAssertEqual(try ranges("c", opts(#"[a[b]c]"#, regex: true)), [[1, 0, 1]])
        XCTAssertEqual(try ranges("]", opts(#"[]a-z]"#, regex: true)), [[1, 0, 1]])
        XCTAssertEqual(try ranges("b", opts(#"[^]a]"#, regex: true)), [[1, 0, 1]])

        // 3. Octal escapes (\0337 = ß, \0141 = a, \0400 = space + '0', \03377 = ß + '7').
        XCTAssertEqual(try ranges(#"ß ẞ ss \documentclass"#, opts(#"\0337"#, regex: true)), [[1, 0, 1], [1, 2, 3]])
        XCTAssertEqual(
            try ProjectSearch.replaceAll(#"ß ss \documentclass"#, options: opts(#"\0337"#, regex: true), with: "@").text,
            #"@ ss \documentclass"#
        )
        XCTAssertEqual(try ranges("A a", opts(#"\0141"#, regex: true)), [[1, 0, 1], [1, 2, 3]])
        XCTAssertEqual(try ranges(" 0", opts(#"\0400"#, regex: true)), [[1, 0, 2]])
        XCTAssertEqual(try ranges("ß7 ss7", opts(#"\03377"#, regex: true)), [[1, 0, 2]])

        // 4. Empty \Q\E, \Q\Q\E, \p{L}, and expanding Unicode scalars.
        XCTAssertEqual(try ranges("aaab", opts(#"a\Q\E+b"#, regex: true)), [[1, 0, 4]])
        XCTAssertEqual(try ranges(#"\Q"#, opts(#"\Q\Q\E"#, regex: true)), [[1, 0, 2]])
        XCTAssertEqual(try ranges("hello 123", opts(#"\p{L}+"#, regex: true)), [[1, 0, 5]])
        for (scalar, expanded) in [
            ("ß", "ss"), ("ẞ", "ss"), ("ﬁ", "fi"), ("ﬀ", "ff"), ("ﬂ", "fl"),
            ("ﬃ", "ffi"), ("ﬄ", "ffl"), ("ﬅ", "st"), ("ﬆ", "st"),
            ("\u{0149}", "\u{02BC}n"), ("\u{01F0}", "j\u{030C}"), ("\u{1E96}", "h\u{0331}"),
            ("\u{0390}", "\u{03B9}\u{0308}\u{0301}"), ("\u{0130}", "i\u{0307}"),
        ] {
            XCTAssertEqual(try ranges(expanded, opts(scalar, regex: true)), [], "\(scalar) must not fold to \(expanded)")
        }
    }

    /// R14M-41: Whole Word search and Replace All treat Unicode combining
    /// marks (nonspacing, spacing, enclosing) as word characters so NFD text
    /// is never split between a base letter and its combining mark.
    func testWholeWordDoesNotSplitNFDCombiningMarks() throws {
        for caseSensitive in [true, false] {
            for regex in [false, true] {
                let options = opts("cafe", caseSensitive: caseSensitive, wholeWord: true, regex: regex)
                // Nonspacing mark (U+0301 COMBINING ACUTE ACCENT)
                XCTAssertEqual(try ranges("cafe\u{0301} cafe", options), [[1, 6, 10]], "\(options)")
                let replaced = try ProjectSearch.replaceAll("cafe\u{0301} cafe", options: options, with: "bar")
                XCTAssertEqual(replaced.text, "cafe\u{0301} bar", "\(options)")
                XCTAssertEqual(replaced.count, 1, "\(options)")
                // Leading combining mark attached to prior letter
                XCTAssertEqual(try ranges("e\u{0301}cafe cafe", options), [[1, 7, 11]], "\(options)")
                // Spacing mark (U+093E DEVANAGARI VOWEL SIGN AA) and enclosing mark (U+20DD)
                XCTAssertEqual(try ranges("cafe\u{093E} cafe\u{20DD} cafe", options), [[1, 12, 16]], "\(options)")
            }
        }
        // An NFD whole-word query must also respect trailing letters or extra combining marks.
        let nfdQuery = opts("cafe\u{0301}", wholeWord: true)
        XCTAssertEqual(try ranges("cafe\u{0301}s cafe\u{0301}\u{0323} cafe\u{0301} ok", nfdQuery), [[1, 14, 19]])
    }
}
