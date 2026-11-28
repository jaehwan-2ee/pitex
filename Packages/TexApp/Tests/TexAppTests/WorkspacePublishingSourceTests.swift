import Foundation
import XCTest

final class WorkspacePublishingSourceTests: XCTestCase {
    /// Every acknowledged keystroke replaces WorkspaceModel.documentSnapshot.
    /// Publishing it re-rendered every view observing the workspace (sidebar,
    /// console, tabs, menus) per keystroke. Views read the save state, and
    /// only the Markdown preview observes the text.
    func testDocumentSnapshotIsNotPublishedToViews() throws {
        let model = try source("Mac/Sources/AppShell/PitexApp.swift")
        XCTAssertFalse(model.contains("@Published private(set) var documentSnapshot"))
        XCTAssertTrue(model.contains("@Published private(set) var documentSaveState"))
        let commands = try XCTUnwrap(model.components(separatedBy: "private struct WorkspaceCommandContent").last)
        XCTAssertFalse(commands.contains("documentSnapshot"))
        for view in ["Mac/Sources/Features/WorkspaceView.swift", "Mac/Sources/Features/Preview.swift"] {
            XCTAssertFalse(try source(view).contains("documentSnapshot"), view)
        }
        XCTAssertTrue(try source("Mac/Sources/Features/Preview.swift").contains("LiveTextObserver(live: workspace.liveText)"))
    }

    private func source(_ path: String) throws -> String {
        var url = URL(fileURLWithPath: #filePath)
        for _ in 0..<5 { url.deleteLastPathComponent() }
        return try String(contentsOf: url.appendingPathComponent(path), encoding: .utf8)
    }
}
