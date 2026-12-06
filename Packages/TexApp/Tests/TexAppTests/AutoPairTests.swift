import EditorMacAdapter
import Foundation
import XCTest

/// Runs the shared `Fixtures/editor/auto-pair.json` cases — the Rust
/// `editor-feature` port runs the same file, so both editors pair alike.
final class AutoPairTests: XCTestCase {
    /// Text before the selection, the selection, and the text after it.
    private func split(_ marked: String) throws -> (String, String, String) {
        if let caret = marked.range(of: "\u{2038}") {
            return (String(marked[..<caret.lowerBound]), "", String(marked[caret.upperBound...]))
        }
        let open = try XCTUnwrap(marked.range(of: "«"))
        let close = try XCTUnwrap(marked.range(of: "»"))
        return (String(marked[..<open.lowerBound]), String(marked[open.upperBound..<close.lowerBound]),
                String(marked[close.upperBound...]))
    }

    private func apply(_ before: String, _ selected: String, _ after: String, _ action: PairAction) -> String {
        switch action {
        case let .surround(open, close):
            return before + open + (selected.isEmpty ? "\u{2038}" : "«\(selected)»") + close + after
        case .typeOver:
            return before + selected + String(after.prefix(1)) + "\u{2038}" + String(after.dropFirst())
        case .typeOverEscaped:
            return String(before.dropLast()) + String(after.prefix(2)) + "\u{2038}" + String(after.dropFirst(2))
        case let .deletePair(count):
            return String(before.dropLast()) + "\u{2038}" + String(after.dropFirst(count))
        }
    }

    func testSharedAutoPairCases() throws {
        let url = repositoryRoot.appendingPathComponent("Fixtures/editor/auto-pair.json")
        let fixture = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(contentsOf: url)) as? [String: Any])
        let cases = try XCTUnwrap(fixture["cases"] as? [[String: Any]])
        XCTAssertFalse(cases.isEmpty)
        for entry in cases {
            let name = try XCTUnwrap(entry["name"] as? String)
            let (before, selected, after) = try split(try XCTUnwrap(entry["before"] as? String))
            let input = try XCTUnwrap(entry["input"] as? String)
            let action = input == "backspace"
                ? EditorMacAdapter.backspacePairAction(before: before, after: after)
                : EditorMacAdapter.pairAction(before: before, selected: selected, after: after, typed: try XCTUnwrap(input.first))
            XCTAssertEqual(action.map { apply(before, selected, after, $0) }, entry["expected"] as? String, name)
        }
    }

    private var repositoryRoot: URL {
        var url = URL(fileURLWithPath: #filePath)
        for _ in 0..<5 { url.deleteLastPathComponent() }
        return url
    }
}
