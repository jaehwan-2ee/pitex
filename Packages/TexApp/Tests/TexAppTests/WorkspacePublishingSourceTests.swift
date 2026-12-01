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

    /// A typing pause refreshes the sidebar. Stating every project .tex/.bib,
    /// walking the include graph and parsing .bib files cost ~30 ms per pause
    /// on main for a 2,000-file project, so they run in the detached task.
    func testStructureRefreshReadsDiskOffTheMainActor() throws {
        let model = try source("Mac/Sources/AppShell/PitexApp.swift")
        for main in ["private func cachedProjectLabels(", "private func refreshTodos(", "private func refreshBibliography(", "private func applyLanguageIndex("] {
            let mainBody = try body(of: main, in: model)
            XCTAssertFalse(mainBody.contains("resourceValues("), main)
            XCTAssertFalse(mainBody.contains("TeXProjectResolver()"), main)
            XCTAssertFalse(mainBody.contains("parseBibliography("), main)
            XCTAssertFalse(mainBody.contains("readExactUTF8("), main)
            XCTAssertFalse(mainBody.contains("LanguageFileSnapshot("), main)
            XCTAssertFalse(mainBody.contains("lineStarts"), main)
        }
        let openBody = try body(of: "func open(_ selectedURL: URL) async", in: model)
        XCTAssertTrue(openBody.contains("resolverDiskCache ="), "open must preserve resolver.diskCache from the detached scan")
        let refresh = try body(of: "private func refreshStructure()", in: model)
        let detached = try XCTUnwrap(refresh.components(separatedBy: "Task.detached").last?
            .components(separatedBy: "}.value").first)
        XCTAssertTrue(detached.contains("readProjectDisk("), "disk work must run inside Task.detached")
        let disk = try body(of: "static func readProjectDisk(", in: model)
        for call in ["TeXProjectResolver()", "parseBibliography(", "modificationTime(", "scanTodos(", "scanProjectLabels(", "buildIndexedStructure("] {
            XCTAssertTrue(disk.contains(call), call)
        }
    }

    /// refreshBuildTarget (a build, a remote save, a pin toggle) can set a newer
    /// documentProject while the detached read runs; the late result must not
    /// revert it to the tree of the build target captured at the pause.
    func testStaleDiskReadDoesNotRevertDocumentProject() throws {
        let model = try source("Mac/Sources/AppShell/PitexApp.swift")
        let refresh = try body(of: "private func refreshStructure()", in: model)
        let apply = try XCTUnwrap(refresh.components(separatedBy: "}.value").last)
        XCTAssertTrue(apply.contains("automaticBuildTarget == buildMain"), "apply must check the captured build target")
        XCTAssertTrue(apply.contains("projectFiles == files"), "apply must check the captured project files")
        let bibliography = try body(of: "private func refreshBibliography(", in: model)
        let assign = try XCTUnwrap(bibliography.range(of: "documentProject = disk.project"))
        XCTAssertNotNil(bibliography[..<assign.lowerBound].range(of: "if resolverInputsCurrent"))
    }

    /// Source from `signature` to the end of that member (its closing brace at member indent).
    private func body(of signature: String, in source: String) throws -> String {
        let start = try XCTUnwrap(source.range(of: signature), signature)
        let rest = source[start.upperBound...]
        let end = rest.range(of: "\n    }\n")?.lowerBound ?? rest.endIndex
        return String(rest[..<end])
    }

    private func source(_ path: String) throws -> String {
        var url = URL(fileURLWithPath: #filePath)
        for _ in 0..<5 { url.deleteLastPathComponent() }
        return try String(contentsOf: url.appendingPathComponent(path), encoding: .utf8)
    }
}
