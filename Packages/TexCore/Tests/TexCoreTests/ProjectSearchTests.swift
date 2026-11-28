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

    func testRegexModeMatchesAndExpandsCaptureGroups() throws {
        let re = opts("[a-z](\\d+)", regex: true)
        XCTAssertEqual(try ranges("x1 y22 z333", re), [[1, 0, 2], [1, 3, 6], [1, 7, 11]])
        let replaced = try ProjectSearch.replaceAll("x1 y22 z333", options: re, with: "$1-")
        XCTAssertEqual(replaced.text, "1- 22- 333-")
        XCTAssertEqual(replaced.count, 3)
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
}
