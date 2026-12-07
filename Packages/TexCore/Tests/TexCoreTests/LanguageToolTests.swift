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

    func testEndpointAndLanguageCodeValidation() throws {
        XCTAssertEqual(LanguageTool.languageCode(from: ""), "auto")
        XCTAssertEqual(LanguageTool.languageCode(from: "en_US"), "en-US")
        XCTAssertEqual(try LanguageTool.endpointURL(from: "http://localhost:8081/").absoluteString,
                       "http://localhost:8081/v2/check")
        XCTAssertThrowsError(try LanguageTool.endpointURL(from: "ftp://example.com"))
        XCTAssertThrowsError(try LanguageTool.endpointURL(from: ""))
    }
}
