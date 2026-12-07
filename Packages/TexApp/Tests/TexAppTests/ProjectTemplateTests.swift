import Foundation
import ProjectFeature
import XCTest

/// The built-in templates read from the repository copy of
/// `Mac/Resources/Templates`, the folder the app bundle ships.
final class ProjectTemplateTests: XCTestCase {
    private var templatesRoot: URL {
        URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent().deletingLastPathComponent()
            .deletingLastPathComponent().deletingLastPathComponent()
            .deletingLastPathComponent()
            .appendingPathComponent("Mac/Resources/Templates", isDirectory: true)
    }

    private func temporaryDirectory() throws -> URL {
        let url = FileManager.default.temporaryDirectory
            .appendingPathComponent("pitex-template-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: url, withIntermediateDirectories: true)
        addTeardownBlock { try? FileManager.default.removeItem(at: url) }
        return url
    }

    private func text(_ url: URL) throws -> String { try String(contentsOf: url, encoding: .utf8) }

    func testEveryTemplateHasACompilableMainFile() throws {
        XCTAssertEqual(ProjectTemplate.allCases.map(\.rawValue), ["article", "ieee", "acm", "beamer", "thesis"])
        let folders = try FileManager.default.contentsOfDirectory(atPath: templatesRoot.path).sorted()
        XCTAssertEqual(folders, ProjectTemplate.allCases.map(\.rawValue).sorted())
        for template in ProjectTemplate.allCases {
            let files = try template.files(templatesRoot: templatesRoot)
            XCTAssertEqual(files.first?.path, "main.tex", template.rawValue)
            let main = String(decoding: files[0].data, as: UTF8.self)
            XCTAssertTrue(main.contains("\\documentclass"), template.rawValue)
            XCTAssertTrue(main.contains("\\begin{document}"), template.rawValue)
            if main.contains("\\bibliography{refs}") {
                XCTAssertTrue(files.contains { $0.path == "refs.bib" }, template.rawValue)
            }
        }
        XCTAssertEqual(
            try ProjectTemplate.thesis.files(templatesRoot: templatesRoot).map(\.path),
            ["main.tex", "chapters/conclusion.tex", "chapters/introduction.tex", "refs.bib"]
        )
    }

    func testCreateProjectWritesEveryFileAndNeverOverwrites() throws {
        let base = try temporaryDirectory()
        let folder = base.appendingPathComponent("paper", isDirectory: true)
        let main = try ProjectTemplate.thesis.createProject(templatesRoot: templatesRoot, at: folder)
        XCTAssertEqual(main.standardizedFileURL, folder.appendingPathComponent("main.tex").standardizedFileURL)
        for file in try ProjectTemplate.thesis.files(templatesRoot: templatesRoot) {
            XCTAssertEqual(try Data(contentsOf: folder.appendingPathComponent(file.path)), file.data, file.path)
        }

        try "% mine\n".write(to: folder.appendingPathComponent("refs.bib"), atomically: true, encoding: .utf8)
        XCTAssertThrowsError(try ProjectTemplate.thesis.createProject(templatesRoot: templatesRoot, at: folder))
        XCTAssertEqual(try text(folder.appendingPathComponent("refs.bib")), "% mine\n")

        // One conflicting file blocks the whole write.
        let partial = base.appendingPathComponent("partial", isDirectory: true)
        try FileManager.default.createDirectory(at: partial, withIntermediateDirectories: true)
        try "keep\n".write(to: partial.appendingPathComponent("main.tex"), atomically: true, encoding: .utf8)
        XCTAssertThrowsError(try ProjectTemplate.ieee.createProject(templatesRoot: templatesRoot, at: partial))
        XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: partial.path), ["main.tex"])
        XCTAssertEqual(try text(partial.appendingPathComponent("main.tex")), "keep\n")
    }

    func testAddDocumentWritesUntitledMainAndOnlyMissingCompanions() throws {
        let root = try temporaryDirectory()
        try "existing\n".write(to: root.appendingPathComponent("untitled.tex"), atomically: true, encoding: .utf8)
        try "% my references\n".write(to: root.appendingPathComponent("refs.bib"), atomically: true, encoding: .utf8)

        let written = try ProjectTemplate.thesis.addDocument(templatesRoot: templatesRoot, into: root)
        XCTAssertEqual(written.map(\.lastPathComponent), ["untitled-2.tex", "conclusion.tex", "introduction.tex"])
        let files = try ProjectTemplate.thesis.files(templatesRoot: templatesRoot)
        XCTAssertEqual(try Data(contentsOf: written[0]), files[0].data)
        XCTAssertEqual(try text(root.appendingPathComponent("untitled.tex")), "existing\n")
        XCTAssertEqual(try text(root.appendingPathComponent("refs.bib")), "% my references\n")
        XCTAssertTrue(FileManager.default.fileExists(atPath: root.appendingPathComponent("chapters/introduction.tex").path))
    }

    func testTemplateRejectsSymlinkedParentOutsideProject() throws {
        let base = try temporaryDirectory()
        let shared = base.appendingPathComponent("shared", isDirectory: true)
        try FileManager.default.createDirectory(at: shared, withIntermediateDirectories: true)

        let projectAdd = base.appendingPathComponent("project-add", isDirectory: true)
        try FileManager.default.createDirectory(at: projectAdd, withIntermediateDirectories: true)
        try FileManager.default.createSymbolicLink(
            at: projectAdd.appendingPathComponent("chapters"),
            withDestinationURL: shared
        )
        XCTAssertThrowsError(try ProjectTemplate.thesis.addDocument(templatesRoot: templatesRoot, into: projectAdd))
        XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: shared.path), [])
        XCTAssertFalse(FileManager.default.fileExists(atPath: projectAdd.appendingPathComponent("untitled.tex").path))

        let projectCreate = base.appendingPathComponent("project-create", isDirectory: true)
        try FileManager.default.createDirectory(at: projectCreate, withIntermediateDirectories: true)
        try FileManager.default.createSymbolicLink(
            at: projectCreate.appendingPathComponent("chapters"),
            withDestinationURL: shared
        )
        XCTAssertThrowsError(try ProjectTemplate.thesis.createProject(templatesRoot: templatesRoot, at: projectCreate))
        XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: shared.path), [])
        XCTAssertFalse(FileManager.default.fileExists(atPath: projectCreate.appendingPathComponent("main.tex").path))
    }

    func testFailedCreateProjectLeavesNoPartialFiles() throws {
        let base = try temporaryDirectory()
        let folder = base.appendingPathComponent("obstructed", isDirectory: true)
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        try "ordinary file\n".write(to: folder.appendingPathComponent("chapters"), atomically: true, encoding: .utf8)

        XCTAssertThrowsError(try ProjectTemplate.thesis.createProject(templatesRoot: templatesRoot, at: folder))
        XCTAssertFalse(FileManager.default.fileExists(atPath: folder.appendingPathComponent("main.tex").path))
        XCTAssertEqual(try text(folder.appendingPathComponent("chapters")), "ordinary file\n")

        try FileManager.default.removeItem(at: folder.appendingPathComponent("chapters"))
        let main = try ProjectTemplate.thesis.createProject(templatesRoot: templatesRoot, at: folder)
        XCTAssertEqual(main.standardizedFileURL, folder.appendingPathComponent("main.tex").standardizedFileURL)
    }

    func testCreateProjectRollsBackCreatedFilesOnMidwayWriteError() throws {
        let base = try temporaryDirectory()
        let folder = base.appendingPathComponent("readonly-subdir", isDirectory: true)
        let chapters = folder.appendingPathComponent("chapters", isDirectory: true)
        try FileManager.default.createDirectory(at: chapters, withIntermediateDirectories: true)
        try FileManager.default.setAttributes([.posixPermissions: 0o500], ofItemAtPath: chapters.path)
        defer { try? FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: chapters.path) }

        XCTAssertThrowsError(try ProjectTemplate.thesis.createProject(templatesRoot: templatesRoot, at: folder))
        XCTAssertFalse(FileManager.default.fileExists(atPath: folder.appendingPathComponent("main.tex").path))
        XCTAssertFalse(FileManager.default.fileExists(atPath: folder.appendingPathComponent("refs.bib").path))
    }
}
