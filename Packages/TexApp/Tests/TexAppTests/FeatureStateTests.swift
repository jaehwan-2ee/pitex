import BuildFeature
import EditorFeature
import PDFFeature
import ProjectFeature
import SettingsFeature
import SyncTeXCore
import XCTest

final class FeatureStateTests: XCTestCase {
    /// A SyncTeX jump answered from another build is stale, never a match.
    func testSyncTeXRecordsFromAnotherBuildAreStale() throws {
        let previous = try SyncTeXRevision(buildID: "build-1", fingerprint: 1)
        let current = try SyncTeXRevision(buildID: "build-2", fingerprint: 2)
        let tex = try NormalizedSourcePath("main.tex")
        let pdfPath = try NormalizedSourcePath("main.pdf")
        let line3 = try SourceLocation(path: tex, line: 3)
        let pdf = try PDFLocation(pdfPath: pdfPath, page: 1, point: SyncTeXCore.PDFPoint(x: 10, y: 20))
        let forward = ForwardSyncQuery(revision: current, source: line3, expectedPDF: pdfPath)
        let old = SyncTeXMatch(revision: previous, source: line3, pdf: pdf, exact: true)
        var state = PDFFeatureState()

        XCTAssertNil(state.verifyForward(forward, candidates: [old]))
        XCTAssertEqual(state.navigation, .stale(requested: current, available: [previous]))
        XCTAssertNil(state.verifyInverse(InverseSyncQuery(revision: current, pdf: pdf), candidates: [old]))
        XCTAssertEqual(state.navigation, .stale(requested: current, available: [previous]))

        // The current build has records, but the one for this line is old.
        let line9 = SyncTeXMatch(revision: current, source: try SourceLocation(path: tex, line: 9), pdf: pdf, exact: true)
        XCTAssertNil(state.verifyForward(forward, candidates: [old, line9]))
        XCTAssertEqual(state.navigation, .stale(requested: current, available: [previous, current]))

        let fresh = SyncTeXMatch(revision: current, source: line3, pdf: pdf, exact: true)
        XCTAssertEqual(state.verifyForward(forward, candidates: [old, fresh]), fresh)
        XCTAssertEqual(state.navigation, .matched(fresh))
    }

    func testSettingsSafeDefaultsAreConservative() {
        let settings = PersistedSettings.safeDefaults

        XCTAssertEqual(settings.editor, .safeDefaults)
        XCTAssertEqual(settings.build.shellExecution, .disabled)
        XCTAssertFalse(settings.build.customShellAcknowledged)
        XCTAssertEqual(settings.diagnosticsConsent.evidenceLogging, .notGranted)
        XCTAssertEqual(settings.diagnosticsConsent.debugLogging, .notGranted)
        XCTAssertFalse(settings.project.restoresLastProject)
        XCTAssertTrue(settings.project.autosavesDocuments)
    }

    func testInvalidPreferencesAreRejected() {
        XCTAssertThrowsError(try EditorPreferences(fontSize: 7)) { error in
            XCTAssertEqual(error as? SettingsValidationError, .editorFontSizeOutOfRange)
        }
        XCTAssertThrowsError(
            try BuildPreferences(shellExecution: .custom(command: "bad\0command"))
        ) { error in
            XCTAssertEqual(error as? SettingsValidationError, .invalidCustomShell)
        }
    }

    func testNulCustomShellKeepsThePreviousPreferences() throws {
        let current = try BuildPreferences(
            shellExecution: .custom(command: "latexmk"),
            customShellAcknowledged: true
        )
        XCTAssertNil(current.replacingCustomShell(command: "latex\0mk"))
        let cleared = try XCTUnwrap(current.replacingCustomShell(command: ""))
        XCTAssertEqual(cleared.shellExecution, .disabled)
        XCTAssertTrue(cleared.customShellAcknowledged)
        let renamed = try XCTUnwrap(current.replacingCustomShell(command: "xelatex"))
        XCTAssertEqual(renamed.shellExecution, .custom(command: "xelatex"))
        XCTAssertTrue(renamed.customShellAcknowledged)
    }

    func testChangingCustomShellRequiresFreshAcknowledgement() throws {
        var build = try BuildPreferences().selectingShellExecution(.custom(command: "latexmk main.tex"))
        XCTAssertFalse(build.customShellAcknowledged)

        build = try build.acknowledgingCustomShell()
        XCTAssertTrue(build.customShellAcknowledged)

        build = try build.selectingShellExecution(.custom(command: "xelatex main.tex"))
        XCTAssertFalse(build.customShellAcknowledged)
    }

    func testShellApprovalHoldsWithoutAFallbackCommand() throws {
        let approved = try BuildPreferences().acknowledgingCustomShell()
        XCTAssertEqual(approved.shellExecution, .disabled)
        XCTAssertTrue(approved.customShellAcknowledged)

        let withFallback = try XCTUnwrap(approved.replacingCustomShell(command: "latexmk"))
        XCTAssertTrue(withFallback.customShellAcknowledged)
    }

    func testBuildCommandFallsBackOnlyWhenTheFieldIsBlank() throws {
        XCTAssertEqual(BuildPreferences.safeDefaults.buildCommand(field: " "), " ")
        let fallback = try BuildPreferences().selectingShellExecution(.custom(command: "make"))
        XCTAssertEqual(fallback.buildCommand(field: " \n"), "make")
        XCTAssertEqual(fallback.buildCommand(field: "xelatex {file}"), "xelatex {file}")
    }

    func testProjectPermissionFailureCanRecoverByRequestingAgain() {
        var state = ProjectFeatureState()
        state.beginPermissionRequest()
        state.denyPermission(reason: "User declined")

        guard case let .failed(.permissionDenied(reason)) = state.openState else {
            return XCTFail("Expected a permission failure")
        }
        XCTAssertEqual(reason, "User declined")

        state.beginPermissionRequest()
        guard case .awaitingPermission = state.openState else {
            return XCTFail("Expected permission retry to return to awaiting state")
        }
        guard case .requesting = state.permission else {
            return XCTFail("Expected permission retry to be active")
        }
    }

    func testEditorRejectsInvalidPresentationThenAcceptsCorrectedSelection() throws {
        let outside = try EditorSelection(
            ranges: [try EditorTextRange(location: 5, length: 1)],
            primaryRangeIndex: 0
        )
        XCTAssertThrowsError(
            try EditorPresentationSnapshot(
                documentRevision: 1,
                utf16Length: 5,
                selection: outside,
                markedText: nil
            )
        ) { error in
            XCTAssertEqual(error as? EditorFeatureError, .selectionOutsideDocument)
        }

        let corrected = try EditorSelection(
            ranges: [try EditorTextRange(location: 5, length: 0)],
            primaryRangeIndex: 0
        )
        let presentation = try EditorPresentationSnapshot(
            documentRevision: 1,
            utf16Length: 5,
            selection: corrected,
            markedText: nil
        )
        XCTAssertEqual(presentation.selection, corrected)
    }

    func testBuildCustomShellFailureRecoversOnlyAfterExplicitAcknowledgement() throws {
        var state = BuildFeatureState()
        XCTAssertThrowsError(try state.resolvedCommand(input: "main.tex")) { error in
            XCTAssertEqual(error as? BuildFeatureError, .noCommandSelected)
        }

        state.select(.customShellAwaitingAcknowledgement(PendingCustomShellCommand(
            shellExecutable: "/bin/sh",
            command: "latexmk main.tex",
            source: .userConfiguration,
            disclosure: "Runs this command through the configured login shell."
        )))
        XCTAssertThrowsError(try state.resolvedCommand(input: "main.tex")) { error in
            XCTAssertEqual(error as? BuildFeatureError, .customShellAuthorityNotAcknowledged)
        }

        try state.acknowledgeCustomShellAuthority()
        guard case .loginShell = try state.resolvedCommand(input: "main.tex") else {
            return XCTFail("Expected an authorized login-shell command")
        }

        state.select(.customShellAwaitingAcknowledgement(PendingCustomShellCommand(
            shellExecutable: "/bin/sh",
            command: "xelatex main.tex",
            source: .userConfiguration,
            disclosure: "Runs the changed command through the configured login shell."
        )))
        XCTAssertThrowsError(try state.resolvedCommand(input: "main.tex")) { error in
            XCTAssertEqual(error as? BuildFeatureError, .customShellAuthorityNotAcknowledged)
        }
    }

    func testProjectTreeKeepsAllFileTypesInTheirDirectories() {
        let directories = ["1_icml2026", "2_nips2026", "3_arxiv", "4_journal"]
        let paths = directories.flatMap { directory in
            ["tex", "bib", "pdf", "md"].map { "\(directory)/manuscript.\($0)" }
        } + ["README.md", "4_journal/figures/plot.pdf"]
        let tree = buildProjectFileTree(relativePaths: paths)
        XCTAssertEqual(tree.map(\.path), directories + ["README.md"])
        for (index, directory) in directories.enumerated() {
            let folder = tree[index]
            XCTAssertTrue(folder.isDirectory)
            let leaves = (folder.children ?? []).filter { !$0.isDirectory }
            XCTAssertEqual(leaves.map(\.path), ["bib", "md", "pdf", "tex"].map { "\(directory)/manuscript.\($0)" })
            for leaf in leaves {
                XCTAssertNil(leaf.children)
                XCTAssertEqual(leaf.name, (leaf.path as NSString).lastPathComponent)
            }
        }
        let figures = tree[3].children?.first
        XCTAssertEqual(figures?.path, "4_journal/figures")
        XCTAssertEqual(figures?.children?.first?.path, "4_journal/figures/plot.pdf")
    }

    /// R7M-28: a wide folder builds once per entry; a folder and a file may
    /// share a name; explicit and implied folders merge; order is natural.
    func testProjectTreeMergesFoldersAndOrdersAWideFolderNaturally() {
        let wide = (0..<5_000).map { "figures/f\($0).pdf" }
        let tree = buildProjectFileTree(relativePaths: wide + ["notes", "notes/a.tex", "main.tex"],
                                        relativeDirectories: ["figures", "empty", "notes"])
        XCTAssertEqual(tree.map(\.path), ["empty", "figures", "notes", "main.tex", "notes"])
        XCTAssertEqual(tree.map(\.isDirectory), [true, true, true, false, false])
        XCTAssertEqual(tree[0].children, [])
        let leaves = tree[1].children ?? []
        XCTAssertEqual(leaves.count, 5_000)
        XCTAssertEqual(leaves.prefix(3).map(\.name), ["f0.pdf", "f1.pdf", "f2.pdf"])
        XCTAssertEqual(leaves.last?.path, "figures/f4999.pdf")
        XCTAssertEqual(tree[2].children?.map(\.path), ["notes/a.tex"])
    }
    func testDocumentProjectScopesNestedDependenciesAndSeparatesOnlyItsPDF() {
        let paths = ["paper/main.tex", "paper/intro.tex", "paper/deep.tex", "paper/refs.bib",
                     "paper/chart.pdf", "paper/main.pdf", "other/main.tex", "other/main.pdf", "notes.md"]
        let links = ["paper/main.tex": ["paper/intro.tex", "paper/refs.bib"],
                     "paper/intro.tex": ["paper/deep.tex", "paper/chart.pdf"],
                     "paper/deep.tex": ["paper/main.tex"]]
        let project = buildDocumentProject(main: "paper/main.tex", paths: paths, dependencies: links)
        XCTAssertEqual(project.tree.map(\.path), ["paper/main.tex"])
        XCTAssertEqual(project.tree[0].name, "main.tex (paper)")
        let children = project.tree[0].children ?? []
        XCTAssertEqual(children.map(\.path), ["paper/intro.tex", "paper/refs.bib"])
        XCTAssertEqual(children[0].children?.map(\.path), ["paper/deep.tex", "paper/chart.pdf"])
        XCTAssertNil(children[0].children?[0].children)
        XCTAssertEqual(project.outputs.map(\.path), ["paper/main.pdf"])
        let markdown = buildDocumentProject(main: "notes.md", paths: paths, dependencies: [:])
        XCTAssertEqual(markdown.tree.map(\.path), ["notes.md"])
        XCTAssertNil(markdown.tree[0].children)
        XCTAssertTrue(markdown.outputs.isEmpty)
    }

}
