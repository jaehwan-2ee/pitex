import Foundation
import ProjectFeature
import XCTest

final class WorkspaceFileOperationsTests: XCTestCase {
    // MARK: - Empty directories in tree

    func testBuildProjectFileTreeIncludesEmptyDirectoriesAndPreservesFiles() {
        let tree = buildProjectFileTree(
            relativePaths: ["main.tex", "chapters/ch1.tex"],
            relativeDirectories: ["chapters", "figures", "appendix/drafts"]
        )
        XCTAssertEqual(tree.map(\.path), ["appendix", "chapters", "figures", "main.tex"])
        XCTAssertEqual(tree.map(\.isDirectory), [true, true, true, false])

        let appendix = tree[0]
        XCTAssertEqual(appendix.children?.map(\.path), ["appendix/drafts"])
        XCTAssertEqual(appendix.children?.first?.isDirectory, true)
        XCTAssertEqual(appendix.children?.first?.children, [])

        let chapters = tree[1]
        XCTAssertEqual(chapters.children?.map(\.path), ["chapters/ch1.tex"])

        let figures = tree[2]
        XCTAssertEqual(figures.children, [])
    }

    // MARK: - Path validation, duplicate naming, move validation

    func testPastedImageNameSkipsTakenNamesCaseInsensitively() {
        XCTAssertEqual(WorkspacePathRules.pastedImageName(existingNames: []), "pasted-1.png")
        XCTAssertEqual(WorkspacePathRules.pastedImageName(existingNames: ["pasted-1.png", "Pasted-2.PNG", "pasted-4.png"]),
                       "pasted-3.png")
    }

    func testValidateItemNameRejectsIllegalNames() {
        XCTAssertNil(WorkspacePathRules.validateItemName("intro.tex"))
        XCTAssertNil(WorkspacePathRules.validateItemName("Figure 1 (final).png"))
        XCTAssertNotNil(WorkspacePathRules.validateItemName(""))
        XCTAssertNotNil(WorkspacePathRules.validateItemName("   "))
        XCTAssertNotNil(WorkspacePathRules.validateItemName("."))
        XCTAssertNotNil(WorkspacePathRules.validateItemName(".."))
        XCTAssertNotNil(WorkspacePathRules.validateItemName("a/b.tex"))
        XCTAssertNotNil(WorkspacePathRules.validateItemName("a:b.tex"))
        XCTAssertNotNil(WorkspacePathRules.validateItemName("bad\u{0}name"))
    }

    func testDuplicateAndConflictNamingAvoidsCaseInsensitiveCollisions() {
        var existing: Set<String> = ["intro.tex", "Intro copy.tex", "chapters", "chapters copy"]
        XCTAssertEqual(
            WorkspacePathRules.duplicateName(for: "intro.tex", isDirectory: false, existingNames: existing),
            "intro copy 2.tex"
        )
        XCTAssertEqual(
            WorkspacePathRules.duplicateName(for: "chapters", isDirectory: true, existingNames: existing),
            "chapters copy 2"
        )
        existing.insert("plot.png")
        existing.insert("PLOT 2.png")
        XCTAssertEqual(
            WorkspacePathRules.uniqueConflictName(for: "plot.png", isDirectory: false, existingNames: existing),
            "plot 3.png"
        )
        XCTAssertEqual(
            WorkspacePathRules.duplicateName(for: ".latexmkrc", isDirectory: false, existingNames: [".latexmkrc"]),
            ".latexmkrc copy"
        )
    }

    func testCanMoveRejectsSelfDescendantAndSameParent() {
        XCTAssertFalse(WorkspacePathRules.canMove(sourcePath: "main.tex", intoDirectory: "", isDirectory: false))
        XCTAssertFalse(WorkspacePathRules.canMove(sourcePath: "chapters/ch1.tex", intoDirectory: "chapters", isDirectory: false))
        XCTAssertTrue(WorkspacePathRules.canMove(sourcePath: "chapters/ch1.tex", intoDirectory: "", isDirectory: false))
        XCTAssertTrue(WorkspacePathRules.canMove(sourcePath: "chapters/ch1.tex", intoDirectory: "appendix", isDirectory: false))

        XCTAssertFalse(WorkspacePathRules.canMove(sourcePath: "chapters", intoDirectory: "chapters", isDirectory: true))
        XCTAssertFalse(WorkspacePathRules.canMove(sourcePath: "chapters", intoDirectory: "chapters/sub", isDirectory: true))
        XCTAssertTrue(WorkspacePathRules.canMove(sourcePath: "chapters", intoDirectory: "chapters_backup", isDirectory: true))
    }

    func testTopLevelPathsDropsDescendantsOfSelectedFolders() {
        let selected = ["chapters/sub/a.tex", "chapters", "chapters/ch1.tex", "chapters_2/b.tex", "main.tex"]
        XCTAssertEqual(
            WorkspacePathRules.topLevelPaths(selected),
            ["chapters", "chapters_2/b.tex", "main.tex"]
        )
    }

    func testRelativePathComputationAcrossSiblingAndNestedFolders() {
        XCTAssertEqual(WorkspacePathRules.relativePath(fromDirectory: "", to: "chapters/intro.tex"), "chapters/intro.tex")
        XCTAssertEqual(WorkspacePathRules.relativePath(fromDirectory: "paper", to: "paper/figures/a.png"), "figures/a.png")
        XCTAssertEqual(WorkspacePathRules.relativePath(fromDirectory: "paper/chapters", to: "paper/figures/a.png"), "../figures/a.png")
        XCTAssertEqual(WorkspacePathRules.relativePath(fromDirectory: "a/b", to: "c/d.tex"), "../../c/d.tex")
    }

    // MARK: - Editor drop snippets

    func testDropSnippetsProduceExpectedLaTeXAndMarkdownCommands() {
        XCTAssertEqual(
            WorkspaceDropSnippet.snippet(
                for: ["chapters/intro.tex"],
                baseDirectory: "",
                activeDocumentRelativePath: "main.tex"
            ),
            "\\input{chapters/intro}"
        )
        XCTAssertEqual(
            WorkspaceDropSnippet.snippet(
                for: ["chapters/intro.tex"],
                baseDirectory: "",
                activeDocumentRelativePath: "main.tex",
                preferInclude: true
            ),
            "\\include{chapters/intro}"
        )
        XCTAssertEqual(
            WorkspaceDropSnippet.snippet(
                for: ["figures/plot.pdf", "figures/photo.png"],
                baseDirectory: "paper",
                activeDocumentRelativePath: "paper/main.tex"
            ),
            "\\includegraphics{../figures/plot.pdf}\n\\includegraphics{../figures/photo.png}"
        )
        XCTAssertEqual(
            WorkspaceDropSnippet.snippet(
                for: ["refs/main.bib"],
                baseDirectory: "",
                activeDocumentRelativePath: "main.tex"
            ),
            "\\bibliography{refs/main}"
        )
        XCTAssertEqual(
            WorkspaceDropSnippet.snippet(
                for: ["refs/main.bib"],
                baseDirectory: "",
                activeDocumentRelativePath: "main.tex",
                activeDocumentText: "\\usepackage{biblatex}\n\\begin{document}"
            ),
            "\\addbibresource{refs/main.bib}"
        )
        // Dropping the active document onto itself produces nil.
        XCTAssertNil(
            WorkspaceDropSnippet.snippet(
                for: ["main.tex"],
                baseDirectory: "",
                activeDocumentRelativePath: "main.tex"
            )
        )
        // Markdown active document inserts markdown links/images.
        XCTAssertEqual(
            WorkspaceDropSnippet.snippet(
                for: ["figures/chart.png", "notes/ref.md"],
                baseDirectory: "docs",
                activeDocumentRelativePath: "docs/readme.md",
                activeDocumentIsMarkdown: true
            ),
            "![](../figures/chart.png)\n[ref.md](../notes/ref.md)"
        )
    }

    // MARK: - TeX reference updater

    func testReferenceUpdaterRewritesIncludesGraphicsAndBibWhileIgnoringCommentsAndVerbatim() {
        let mainTex = """
        \\documentclass{article}
        \\begin{document}
        % \\input{chapters/intro}
        \\input{chapters/intro}
        \\include{./chapters/intro.tex}
        \\subfile{chapters/intro}
        \\begin{verbatim}
        \\input{chapters/intro}
        \\end{verbatim}
        \\verb|\\input{chapters/intro}|
        \\verb*|\\input{chapters/intro}|
        \\input{chapters/intro2}
        \\end{document}
        """
        let updates = TeXReferenceUpdater.planUpdates(
            files: ["main.tex": mainTex],
            oldPath: "chapters/intro.tex",
            newPath: "sections/overview.tex",
            isDirectory: false,
            buildRootDirectory: ""
        )
        XCTAssertEqual(updates.count, 1)
        XCTAssertEqual(updates[0].fileRelativePath, "main.tex")
        XCTAssertEqual(updates[0].replacementCount, 3)
        let expected = """
        \\documentclass{article}
        \\begin{document}
        % \\input{chapters/intro}
        \\input{sections/overview}
        \\include{./sections/overview.tex}
        \\subfile{sections/overview}
        \\begin{verbatim}
        \\input{chapters/intro}
        \\end{verbatim}
        \\verb|\\input{chapters/intro}|
        \\verb*|\\input{chapters/intro}|
        \\input{chapters/intro2}
        \\end{document}
        """
        XCTAssertEqual(updates[0].updatedText, expected)
    }

    func testReferenceUpdaterRewritesNonTexInputsLikeTikz() {
        let mainTex = "\\input{figures/diagram.tikz}\n"
        let updates = TeXReferenceUpdater.planUpdates(
            files: ["main.tex": mainTex],
            oldPath: "figures/diagram.tikz",
            newPath: "figures/chart.tikz",
            isDirectory: false,
            buildRootDirectory: ""
        )
        XCTAssertEqual(updates.count, 1)
        XCTAssertEqual(updates[0].updatedText, "\\input{figures/chart.tikz}\n")
    }

    func testReferenceUpdaterHandlesFolderRenameBibliographyAndGraphics() {
        let mainTex = """
        \\includegraphics[width=0.8\\textwidth]{figs/plot.png}
        \\includegraphics{figs/diagram}
        \\bibliography{refs/core, refs/extra}
        \\addbibresource[location=local]{refs/core.bib}
        """
        let folderUpdates = TeXReferenceUpdater.planUpdates(
            files: ["main.tex": mainTex],
            oldPath: "figs",
            newPath: "assets/figures",
            isDirectory: true,
            buildRootDirectory: ""
        )
        XCTAssertEqual(folderUpdates.count, 1)
        XCTAssertEqual(folderUpdates[0].replacementCount, 2)
        XCTAssertTrue(folderUpdates[0].updatedText.contains("\\includegraphics[width=0.8\\textwidth]{assets/figures/plot.png}"))
        XCTAssertTrue(folderUpdates[0].updatedText.contains("\\includegraphics{assets/figures/diagram}"))

        let bibUpdates = TeXReferenceUpdater.planUpdates(
            files: ["main.tex": mainTex],
            oldPath: "refs/core.bib",
            newPath: "refs/primary.bib",
            isDirectory: false,
            buildRootDirectory: ""
        )
        XCTAssertEqual(bibUpdates.count, 1)
        XCTAssertEqual(bibUpdates[0].replacementCount, 2)
        XCTAssertTrue(bibUpdates[0].updatedText.contains("\\bibliography{refs/primary, refs/extra}"))
        XCTAssertTrue(bibUpdates[0].updatedText.contains("\\addbibresource[location=local]{refs/primary.bib}"))
    }

    func testReferenceUpdaterResolvesRelativeToNonRootBuildDirectory() {
        let paperMain = "\\input{chapters/ch1}\n"
        let updates = TeXReferenceUpdater.planUpdates(
            files: ["paper/main.tex": paperMain],
            oldPath: "paper/chapters/ch1.tex",
            newPath: "paper/chapters/background.tex",
            isDirectory: false,
            buildRootDirectory: "paper"
        )
        XCTAssertEqual(updates.count, 1)
        XCTAssertEqual(updates[0].updatedText, "\\input{chapters/background}\n")
    }

    func testReferenceUpdaterMatchesExtensionlessGraphicsOnlyForGraphicsFiles() {
        let mainTex = "\\input{plot}\n\\includegraphics{plot}\n\\includegraphics{data}\n"
        func plan(_ oldPath: String, _ newPath: String) -> String? {
            TeXReferenceUpdater.planUpdates(
                files: ["main.tex": mainTex], oldPath: oldPath, newPath: newPath,
                isDirectory: false, buildRootDirectory: ""
            ).first?.updatedText
        }
        XCTAssertEqual(plan("plot.tex", "chart.tex"), "\\input{chart}\n\\includegraphics{plot}\n\\includegraphics{data}\n")
        XCTAssertNil(plan("data.csv", "table.csv"))
        XCTAssertEqual(plan("plot.pdf", "chart.pdf"), "\\input{plot}\n\\includegraphics{chart}\n\\includegraphics{data}\n")
        XCTAssertEqual(plan("plot.PNG", "chart.png"), "\\input{plot}\n\\includegraphics{chart}\n\\includegraphics{data}\n")
    }

    func testReferenceUpdaterIgnoresTargetsAboveTheProject() {
        let local = TeXReferenceUpdater.planUpdates(
            files: ["main.tex": "\\input{../plot}\n\\input{plot}\n"],
            oldPath: "plot.tex", newPath: "chart.tex", isDirectory: false, buildRootDirectory: ""
        )
        XCTAssertEqual(local.first?.updatedText, "\\input{../plot}\n\\input{chart}\n")
        XCTAssertEqual(local.first?.replacementCount, 1)

        let nested = TeXReferenceUpdater.planUpdates(
            files: ["build/main.tex": "\\input{../fig}\n\\input{../../fig}\n"],
            oldPath: "fig.tex", newPath: "figure.tex", isDirectory: false, buildRootDirectory: "build"
        )
        XCTAssertEqual(nested.first?.updatedText, "\\input{../figure}\n\\input{../../fig}\n")

        let folder = TeXReferenceUpdater.planUpdates(
            files: ["build/main.tex": "\\includegraphics{../figs/a.png}\n\\includegraphics{../../figs/a.png}\n"],
            oldPath: "figs", newPath: "assets", isDirectory: true, buildRootDirectory: "build"
        )
        XCTAssertEqual(folder.first?.updatedText, "\\includegraphics{../assets/a.png}\n\\includegraphics{../../figs/a.png}\n")
    }

    // MARK: - Conflict planning

    func testTransferPlannerHandlesKeepBothReplaceSkipAndCancel() {
        let sources = [
            WorkspaceTransferSource(sourcePath: "/ext/a.tex", name: "a.tex", isDirectory: false),
            WorkspaceTransferSource(sourcePath: "/ext/b.tex", name: "b.tex", isDirectory: false),
        ]
        let existing: Set<String> = ["a.tex"]

        let keepBoth = WorkspaceTransferPlanner.plan(
            sources: sources,
            destinationDirectory: "",
            existingDestinationNames: existing
        ) { _ in .keepBoth }
        XCTAssertEqual(keepBoth.items.map(\.destinationPath), ["a 2.tex", "b.tex"])
        XCTAssertEqual(keepBoth.items.map(\.replacesExisting), [false, false])
        XCTAssertFalse(keepBoth.cancelled)

        let replace = WorkspaceTransferPlanner.plan(
            sources: sources,
            destinationDirectory: "",
            existingDestinationNames: existing
        ) { _ in .replace }
        XCTAssertEqual(replace.items.map(\.destinationPath), ["a.tex", "b.tex"])
        XCTAssertEqual(replace.items.map(\.replacesExisting), [true, false])

        let skip = WorkspaceTransferPlanner.plan(
            sources: sources,
            destinationDirectory: "",
            existingDestinationNames: existing
        ) { _ in .skip }
        XCTAssertEqual(skip.items.map(\.destinationPath), ["b.tex"])

        let cancel = WorkspaceTransferPlanner.plan(
            sources: sources,
            destinationDirectory: "",
            existingDestinationNames: existing
        ) { _ in .cancel }
        XCTAssertTrue(cancel.cancelled)
        XCTAssertTrue(cancel.items.isEmpty)
    }
}
