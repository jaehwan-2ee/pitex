import BuildCore
import LanguageCore
import XCTest

final class LanguageToolTests: XCTestCase {
    func testAnnotationPreservesExactSourceOffsets() throws {
        let source = "\\documentclass{article}\n\\begin{document}\nHello \\textbf{wrld} and $x+y$.\n\\end{document}\n"
        let tokens = DeterministicTeXLexer.tokenize(source)
        let ranges = ProseText.ranges(tokens: tokens, source: source).map { $0.utf8Offset..<$0.endUTF8Offset }
        let json = try LanguageTool.annotationJSON(source: source, proseRanges: ranges)
        let object = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(json.utf8)) as? [String: Any])
        let items = try XCTUnwrap(object["annotation"] as? [[String: String]])
        let reconstructed = items.compactMap { $0["text"] ?? $0["markup"] }.joined()
        XCTAssertEqual(reconstructed, source)
        XCTAssertTrue(items.contains { $0["text"]?.contains("wrld") == true })
        XCTAssertTrue(items.contains { $0["markup"]?.contains("\\textbf{") == true })
    }

    func testParseResponseMapsOffsetsAndSuggestionsToIssues() throws {
        let source = "First line\nSecond 한글 wrld.\n"
        let wrldUTF16 = (source as NSString).range(of: "wrld").location
        let json = """
        {
          "matches": [
            {
              "message": "Possible spelling mistake found.",
              "offset": \(wrldUTF16),
              "length": 4,
              "replacements": [{"value": "world"}, {"value": "wild"}, {"value": "weld"}, {"value": "extra"}]
            }
          ]
        }
        """
        let issues = try LanguageTool.parseResponse(Data(json.utf8), source: source, file: "main.tex")
        XCTAssertEqual(issues.count, 1)
        XCTAssertEqual(issues[0].severity, .warning)
        XCTAssertEqual(issues[0].file, "main.tex")
        XCTAssertEqual(issues[0].line, 2)
        XCTAssertEqual(issues[0].column, 10)
        XCTAssertEqual(issues[0].message, "LanguageTool: Possible spelling mistake found. → world, wild, weld")
    }

    func testParseResponseMatchesLineAndColumnAcrossEdgeCasesAndLargeDocument() throws {
        let edgeSource = "😀 teh\nSecond line\n"
        let edgeOffsets = [-5, 0, 3, 6, 7, 19, 999]
        let edgeMatches = edgeOffsets.map { ["message": "m", "offset": $0, "length": 1] as [String: Any] }
        let edgeData = try JSONSerialization.data(withJSONObject: ["matches": edgeMatches], options: [])
        let edgeIssues = try LanguageTool.parseResponse(edgeData, source: edgeSource, file: "edge.tex")
        for (offset, issue) in zip(edgeOffsets, edgeIssues) {
            let expected = LanguageTool.lineAndColumn(utf16Offset: offset, in: edgeSource)
            XCTAssertEqual(issue.line, expected.line, "offset \(offset)")
            XCTAssertEqual(issue.column, expected.column, "offset \(offset)")
        }

        let line = String(repeating: "a", count: 79) + "\n"
        let largeSource = String(repeating: line, count: 5000)
        let total = largeSource.utf16.count
        let largeMatches: [[String: Any]] = (0..<400).map { i in
            ["message": "Typo", "offset": (i * total) / 400 + 5, "length": 4]
        }
        let largeData = try JSONSerialization.data(withJSONObject: ["matches": largeMatches], options: [])
        let largeIssues = try LanguageTool.parseResponse(largeData, source: largeSource, file: "large.tex")
        XCTAssertEqual(largeIssues.count, 400)
        XCTAssertEqual(largeIssues[0].line, 1)
        XCTAssertEqual(largeIssues[0].column, 5)
        XCTAssertEqual(largeIssues[399].line, 4988)
        XCTAssertEqual(largeIssues[399].column, 45)
    }

    func testIssueLinesCountLoneCarriageReturnsLikeTeX() throws {
        for source in ["a\rb\nc wrld\n", "a\r\nb\r\nc wrld", "a\r\rc wrld"] {
            let offset = (source as NSString).range(of: "wrld").location
            let json = #"{"matches": [{"message": "m", "offset": \#(offset), "length": 4}]}"#
            let issues = try LanguageTool.parseResponse(Data(json.utf8), source: source, file: "cr.tex")
            XCTAssertEqual(issues.map(\.line), [3], source.debugDescription)
            XCTAssertEqual(issues.map(\.column), [2], source.debugDescription)
            XCTAssertEqual(LanguageTool.lineAndColumn(utf16Offset: offset, in: source).line, 3)
        }
    }

    func testEndpointAndLanguageCodeValidation() throws {
        XCTAssertEqual(LanguageTool.languageCode(from: ""), "auto")
        XCTAssertEqual(LanguageTool.languageCode(from: "en_US"), "en-US")
        XCTAssertEqual(try LanguageTool.endpointURL(from: "http://localhost:8081/").absoluteString,
                       "http://localhost:8081/v2/check")
        XCTAssertThrowsError(try LanguageTool.endpointURL(from: "ftp://example.com"))
        XCTAssertThrowsError(try LanguageTool.endpointURL(from: ""))
    }

    func testAnnotationPreservesWordSpacingAndMarkupSpacingForLanguageTool() throws {
        let source = "\\documentclass{article}\n\\begin{document}\nThis are a simple test sentence. \\emph{Good} work.\n\\end{document}\n"
        let tokens = DeterministicTeXLexer.tokenize(source)
        let ranges = ProseText.ranges(tokens: tokens, source: source).map { $0.utf8Offset..<$0.endUTF8Offset }
        let json = try LanguageTool.annotationJSON(source: source, proseRanges: ranges)
        let object = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(json.utf8)) as? [String: Any])
        let items = try XCTUnwrap(object["annotation"] as? [[String: String]])
        let reconstructed = items.compactMap { $0["text"] ?? $0["markup"] }.joined()
        XCTAssertEqual(reconstructed, source)
        let checked = items.compactMap { $0["text"] ?? $0["interpretAs"] }.joined()
        XCTAssertTrue(checked.contains("This are a simple test sentence."), checked)
        XCTAssertTrue(checked.contains("sentence. Good work."), checked)
    }
}
