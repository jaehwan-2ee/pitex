import Foundation
import XCTest

/// `WorkspaceModel` is an app source this package cannot link, so this reads it.
final class RecoveredDraftWiringTests: XCTestCase {
    /// R20D-19: a recovered text saved into an SSH project stayed in the local
    /// copy only, and a name the device refuses was taken.
    func testADraftSavedIntoAnSSHProjectIsCheckedAndUploaded() throws {
        var url = URL(fileURLWithPath: #filePath)
        for _ in 0..<5 { url.deleteLastPathComponent() }
        let app = try String(contentsOf: url.appendingPathComponent("Mac/Sources/AppShell/PitexApp.swift"), encoding: .utf8)
        let start = try XCTUnwrap(app.range(of: "func saveUnplacedDrafts("))
        let end = try XCTUnwrap(app.range(of: "\n    }\n", range: start.upperBound..<app.endIndex))
        var rest = app[start.upperBound..<end.lowerBound]
        for part in [
            "panel.runModal()", "if let current, let path {", "validateSaveAs(path.rawValue, byteCount: draft.text.utf8.count)",
            "saveAsDocument(text: draft.text, to: url)", "} catch {", "continue", "draft.discard()",
            "if let current { await uploadSavedAs(path.rawValue, text: draft.text, in: current) }",
        ] {
            let hit = try XCTUnwrap(rest.range(of: part), "missing, or out of order: \(part)")
            rest = rest[hit.upperBound...]
        }
    }
}
