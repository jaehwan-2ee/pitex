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
            ).text,
            "\\input{chapters/intro}"
        )
        XCTAssertEqual(
            WorkspaceDropSnippet.snippet(
                for: ["chapters/intro.tex"],
                baseDirectory: "",
                activeDocumentRelativePath: "main.tex",
                preferInclude: true
            ).text,
            "\\include{chapters/intro}"
        )
        XCTAssertEqual(
            WorkspaceDropSnippet.snippet(
                for: ["figures/plot.pdf", "figures/photo.png"],
                baseDirectory: "paper",
                activeDocumentRelativePath: "paper/main.tex"
            ).text,
            "\\includegraphics{../figures/plot.pdf}\n\\includegraphics{../figures/photo.png}"
        )
        // R10M-08: a CRLF document gets CRLF between the dropped lines.
        XCTAssertEqual(
            WorkspaceDropSnippet.snippet(
                for: ["figures/plot.pdf", "figures/photo.png"],
                baseDirectory: "paper",
                activeDocumentRelativePath: "paper/main.tex",
                activeDocumentText: "\\documentclass{article}\r\n"
            ).text,
            "\\includegraphics{../figures/plot.pdf}\r\n\\includegraphics{../figures/photo.png}"
        )
        XCTAssertEqual(
            WorkspaceDropSnippet.snippet(
                for: ["refs/main.bib"],
                baseDirectory: "",
                activeDocumentRelativePath: "main.tex"
            ).text,
            "\\bibliography{refs/main}"
        )
        XCTAssertEqual(
            WorkspaceDropSnippet.snippet(
                for: ["refs/main.bib"],
                baseDirectory: "",
                activeDocumentRelativePath: "main.tex",
                activeDocumentText: "\\usepackage{biblatex}\n\\begin{document}"
            ).text,
            "\\addbibresource{refs/main.bib}"
        )
        // Dropping the active document onto itself produces nil.
        XCTAssertNil(
            WorkspaceDropSnippet.snippet(
                for: ["main.tex"],
                baseDirectory: "",
                activeDocumentRelativePath: "main.tex"
            ).text
        )
        // Markdown active document inserts markdown links/images.
        XCTAssertEqual(
            WorkspaceDropSnippet.snippet(
                for: ["figures/chart.png", "notes/ref.md"],
                baseDirectory: "docs",
                activeDocumentRelativePath: "docs/readme.md",
                activeDocumentIsMarkdown: true
            ).text,
            "![](../figures/chart.png)\n[ref.md](../notes/ref.md)"
        )
    }

    // MARK: - TeX reference updater

    private func plan(
        _ files: [String: String],
        _ oldPath: String,
        _ newPath: String,
        isDirectory: Bool = false,
        existing: Set<String>,
        buildRoot: String = ""
    ) -> [TeXReferenceFileUpdate] {
        TeXReferenceUpdater.planUpdates(
            files: files, moves: [(oldPath, newPath, isDirectory)], existingPaths: existing, buildRootDirectory: buildRoot
        ).updates
    }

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
        let updates = plan(
            ["main.tex": mainTex], "chapters/intro.tex", "sections/overview.tex",
            existing: ["main.tex", "chapters/intro.tex", "chapters/intro2.tex"]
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

    func testReferenceUpdaterLeavesInlineListingsAloneAndCountsTeXLines() {
        let mainTex = "\\lstinline|\\input{old}| \\input{old}\r"
            + "\\lstinline[language={[LaTeX]TeX}]{\\input{old}} % \\input{old}\r\n"
            + "\\lstinline !\\input{old}! \\verb+\\input{old}+\n"
            + "\\lstinline|\\input{old}\r"
            + "\\lstinlinex\\input{old}"
        let updates = plan(["main.tex": mainTex], "old.tex", "new.tex", existing: ["main.tex", "old.tex"])
        XCTAssertEqual(updates.count, 1)
        XCTAssertEqual(updates[0].edits.map(\.line), [1, 5])
        XCTAssertEqual(updates[0].updatedText, mainTex
            .replacingOccurrences(of: "| \\input{old}\r", with: "| \\input{new}\r")
            .replacingOccurrences(of: "\\lstinlinex\\input{old}", with: "\\lstinlinex\\input{new}"))
    }

    func testReferenceUpdaterRewritesNonTexInputsLikeTikz() {
        let mainTex = "\\input{figures/diagram.tikz}\n"
        let updates = plan(["main.tex": mainTex], "figures/diagram.tikz", "figures/chart.tikz", existing: ["main.tex"])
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
        let existing: Set<String> = ["main.tex", "figs/plot.png", "figs/diagram.pdf", "refs/core.bib", "refs/extra.bib"]
        let folderUpdates = plan(["main.tex": mainTex], "figs", "assets/figures", isDirectory: true, existing: existing)
        XCTAssertEqual(folderUpdates.count, 1)
        XCTAssertEqual(folderUpdates[0].replacementCount, 2)
        XCTAssertTrue(folderUpdates[0].updatedText.contains("\\includegraphics[width=0.8\\textwidth]{assets/figures/plot.png}"))
        XCTAssertTrue(folderUpdates[0].updatedText.contains("\\includegraphics{assets/figures/diagram}"))

        let bibUpdates = plan(["main.tex": mainTex], "refs/core.bib", "refs/primary.bib", existing: existing)
        XCTAssertEqual(bibUpdates.count, 1)
        XCTAssertEqual(bibUpdates[0].replacementCount, 2)
        XCTAssertTrue(bibUpdates[0].updatedText.contains("\\bibliography{refs/primary, refs/extra}"))
        XCTAssertTrue(bibUpdates[0].updatedText.contains("\\addbibresource[location=local]{refs/primary.bib}"))
    }

    // A folder move follows files inside it that the sidebar inventory does not list.
    func testReferenceUpdaterFolderMoveRewritesUnlistedFilesInside() {
        let mainTex = """
        \\input{figs/plot.pgf}
        \\input{figs/drawing.pdf_tex}
        \\includegraphics{figs/d.ps}
        \\includegraphics{figs/a.png}
        \\input{other/x.pgf}
        """
        let updates = plan(["main.tex": mainTex], "figs", "assets", isDirectory: true, existing: ["main.tex", "figs/a.png"])
        XCTAssertEqual(updates.first?.updatedText, """
        \\input{assets/plot.pgf}
        \\input{assets/drawing.pdf_tex}
        \\includegraphics{assets/d.ps}
        \\includegraphics{assets/a.png}
        \\input{other/x.pgf}
        """)
    }

    func testReferenceUpdaterResolvesRelativeToNonRootBuildDirectory() {
        let paperMain = "\\input{chapters/ch1}\n"
        let updates = plan(
            ["paper/main.tex": paperMain], "paper/chapters/ch1.tex", "paper/chapters/background.tex",
            existing: ["paper/main.tex"], buildRoot: "paper"
        )
        XCTAssertEqual(updates.count, 1)
        XCTAssertEqual(updates[0].updatedText, "\\input{chapters/background}\n")
    }

    func testReferenceUpdaterMatchesExtensionlessGraphicsOnlyForGraphicsFiles() {
        let mainTex = "\\input{plot}\n\\includegraphics{plot}\n\\includegraphics{data}\n"
        func plan(_ oldPath: String, _ newPath: String) -> String? {
            self.plan(["main.tex": mainTex], oldPath, newPath, existing: ["main.tex", "data.csv"]).first?.updatedText
        }
        XCTAssertEqual(plan("plot.tex", "chart.tex"), "\\input{chart}\n\\includegraphics{plot}\n\\includegraphics{data}\n")
        XCTAssertNil(plan("data.csv", "table.csv"))
        XCTAssertEqual(plan("plot.pdf", "chart.pdf"), "\\input{plot}\n\\includegraphics{chart}\n\\includegraphics{data}\n")
        XCTAssertEqual(plan("plot.PNG", "chart.png"), "\\input{plot}\n\\includegraphics{chart}\n\\includegraphics{data}\n")
    }

    func testReferenceUpdaterIgnoresTargetsAboveTheProject() {
        let local = plan(["main.tex": "\\input{../plot}\n\\input{plot}\n"], "plot.tex", "chart.tex", existing: ["main.tex"])
        XCTAssertEqual(local.first?.updatedText, "\\input{../plot}\n\\input{chart}\n")
        XCTAssertEqual(local.first?.replacementCount, 1)

        let nested = plan(
            ["build/main.tex": "\\input{../fig}\n\\input{../../fig}\n"], "fig.tex", "figure.tex",
            existing: ["build/main.tex"], buildRoot: "build"
        )
        XCTAssertEqual(nested.first?.updatedText, "\\input{../figure}\n\\input{../../fig}\n")

        let folder = plan(
            ["build/main.tex": "\\includegraphics{../figs/a.png}\n\\includegraphics{../../figs/a.png}\n"], "figs", "assets",
            isDirectory: true, existing: ["build/main.tex", "figs/a.png"], buildRoot: "build"
        )
        XCTAssertEqual(folder.first?.updatedText, "\\includegraphics{../assets/a.png}\n\\includegraphics{../../figs/a.png}\n")
    }

    // MAC-23: TeX reads `\input{old}` from the main document's folder, so moving a
    // same-named file beside the including file changes nothing the paper reads.
    func testReferenceUpdaterLeavesAShadowedInputAlone() {
        let files = ["main.tex": "\\input{sub/body}\n", "sub/body.tex": "\\input{old}\n"]
        let existing: Set<String> = ["main.tex", "sub/body.tex", "old.tex", "sub/old.tex"]
        XCTAssertEqual(plan(files, "sub/old.tex", "sub/new.tex", existing: existing), [])
        XCTAssertEqual(plan(files, "old.tex", "new.tex", existing: existing).map(\.updatedText), ["\\input{new}\n"])
        // Without a root `old.tex` the nested one is still not what TeX reads.
        XCTAssertEqual(plan(files, "sub/old.tex", "sub/new.tex", existing: ["main.tex", "sub/body.tex", "sub/old.tex"]), [])
    }

    // MAC-23: an extensionless figure follows only the file both engines would pick.
    func testReferenceUpdaterFollowsTheFigureTheCompilerPicks() {
        let files = ["main.tex": "\\includegraphics{plot}\n"]
        let both: Set<String> = ["main.tex", "plot.pdf", "plot.png"]
        XCTAssertEqual(plan(files, "plot.png", "chart.png", existing: both), [])
        XCTAssertEqual(plan(files, "plot.pdf", "chart.pdf", existing: both).first?.updatedText, "\\includegraphics{chart}\n")
        // The new bare name would read another file, so the extension is written out.
        XCTAssertEqual(
            plan(files, "plot.png", "chart.png", existing: ["main.tex", "plot.png", "chart.pdf"]).first?.updatedText,
            "\\includegraphics{chart.png}\n"
        )
        // A `\graphicspath` entry holding `plot.pdf` wins over `plot.png` beside the main document.
        let withPath = ["main.tex": "\\graphicspath{{figs/}}\n\\includegraphics{plot}\n"]
        XCTAssertEqual(plan(withPath, "plot.png", "chart.png", existing: ["main.tex", "plot.png", "figs/plot.pdf"]), [])
        XCTAssertEqual(
            plan(withPath, "plot.png", "chart.png", existing: ["main.tex", "plot.png"]).first?.updatedText,
            "\\graphicspath{{figs/}}\n\\includegraphics{chart}\n"
        )
    }

    // MAC-24: one call plans every move in order, each result feeding the next.
    func testReferenceUpdaterFollowsChainedMovesInOneCall() {
        let files = ["main.tex": "\\input{a}\n\\input{b}\n\\includegraphics{figs/p}\n"]
        let existing: Set<String> = ["main.tex", "a.tex", "b.tex", "figs/p.png"]
        let updates = TeXReferenceUpdater.planUpdates(
            files: files,
            moves: [
                ("a.tex", "tmp.tex", false), ("b.tex", "a.tex", false), ("tmp.tex", "b.tex", false),
                ("figs", "assets", true), ("assets/p.png", "assets/q.png", false),
            ],
            existingPaths: existing,
            buildRootDirectory: ""
        ).updates
        XCTAssertEqual(updates.map(\.updatedText), ["\\input{b}\n\\input{a}\n\\includegraphics{assets/q}\n"])
        XCTAssertEqual(updates.first?.edits.map(\.oldTarget), ["a", "b", "figs/p"])
    }

    // MAC-24: moving many figures plans once and touches only the files that name them.
    func testReferenceUpdaterPlansManyMovesTogether() {
        let names = (0..<64).map { "fig\($0).png" }
        var files = ["main.tex": "\\includegraphics{fig7}\n"]
        for index in 0..<50 { files["ch\(index).tex"] = String(repeating: "text \\input{other}\n", count: 200) }
        let updates = TeXReferenceUpdater.planUpdates(
            files: files,
            moves: names.map { ($0, "figures/" + $0, false) },
            existingPaths: Set(names + Array(files.keys)),
            buildRootDirectory: ""
        ).updates
        XCTAssertEqual(updates.map(\.fileRelativePath), ["main.tex"])
        XCTAssertEqual(updates.first?.updatedText, "\\includegraphics{figures/fig7}\n")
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

    // MARK: - Round-6 reference updater fixes

    func testReferenceUpdaterTracksBuildRootWhenMainMovesWithItsChapters() {
        let mainTex = "\\documentclass{article}\n\\begin{document}\n\\input{chapters/intro}\n\\include{chapters/method}\n\\end{document}\n"
        let existing: Set<String> = ["main.tex", "chapters/intro.tex", "chapters/method.tex"]
        let together = TeXReferencePlan(
            files: ["main.tex": mainTex],
            moves: [("chapters", "src/chapters", true), ("main.tex", "src/main.tex", false)],
            existingPaths: existing,
            buildRootDirectory: "",
            buildSourcePath: "main.tex"
        )
        XCTAssertEqual(together.updates, [])

        let folderMoved = TeXReferencePlan(
            files: ["paper/main.tex": mainTex],
            moves: [("paper", "archive/paper", true)],
            existingPaths: ["paper/main.tex", "paper/chapters/intro.tex", "paper/chapters/method.tex"],
            buildRootDirectory: "paper",
            buildSourcePath: "paper/main.tex"
        )
        XCTAssertEqual(folderMoved.updates, [])

        let mainAlone = TeXReferencePlan(
            files: ["main.tex": "\\documentclass{article}\n\\begin{document}\n\\input{chapters/intro}\n\\end{document}\n"],
            moves: [("main.tex", "src/main.tex", false)],
            existingPaths: ["main.tex", "chapters/intro.tex"],
            buildRootDirectory: "",
            buildSourcePath: "main.tex"
        )
        XCTAssertEqual(mainAlone.updates.first?.updatedText, "\\documentclass{article}\n\\begin{document}\n\\input{../chapters/intro}\n\\end{document}\n")
    }

    func testReferenceUpdaterIsolatesIndependentDocumentsInSeparateFolders() {
        let files = [
            "paper/main.tex": "\\documentclass{article}\n\\input{sections/intro}\n\\includegraphics{figures/arch}\n",
            "slides/main.tex": "\\documentclass{beamer}\n\\input{sections/intro}\n\\includegraphics{figures/arch}\n",
        ]
        let existing: Set<String> = [
            "paper/main.tex", "paper/sections/intro.tex", "paper/figures/arch.pdf",
            "slides/main.tex", "slides/sections/intro.tex", "slides/figures/arch.pdf",
        ]
        let updates = TeXReferenceUpdater.planUpdates(
            files: files,
            moves: [("paper/sections/intro.tex", "paper/sections/introduction.tex", false)],
            existingPaths: existing,
            buildRootDirectory: "paper",
            buildSourcePath: "paper/main.tex"
        ).updates
        XCTAssertEqual(updates.map(\.fileRelativePath), ["paper/main.tex"])
        XCTAssertEqual(updates.first?.updatedText, "\\documentclass{article}\n\\input{sections/introduction}\n\\includegraphics{figures/arch}\n")
    }

    func testGraphicsPathFollowsTheOwningPaperAndTheDeclarationAtEachFigure() {
        let main = #"\documentclass{article}\graphicspath{{a/}}\includegraphics{fig}\input{chapter}"#
        let other = #"\documentclass{article}\graphicspath{{b/}}\includegraphics{fig}\input{other-chapter}"#
        let figure = #"\includegraphics{fig}"#
        let files = ["main.tex": main, "other.tex": other, "chapter.tex": figure, "other-chapter.tex": figure]
        for images in [["a/fig.pdf"], ["a/fig.pdf", "b/fig.pdf"]] {
            let plan = TeXReferencePlan(
                files: files, moves: [("a/fig.pdf", "a/chart.pdf", false)],
                existingPaths: Set(files.keys).union(images), buildRootDirectory: "", buildSourcePath: "main.tex"
            )
            XCTAssertEqual(plan.updates.map(\.fileRelativePath), ["chapter.tex", "main.tex"])
            XCTAssertEqual(plan.updates.map(\.updatedText), [#"\includegraphics{chart}"#, main.replacingOccurrences(of: "{fig}", with: "{chart}")])
        }
        let declarations = #"\graphicspath{{a/}}\includegraphics{fig}{\graphicspath{{b/}}\includegraphics{fig}}\includegraphics{fig}"#
        let plan = TeXReferencePlan(
            files: ["main.tex": declarations], moves: [("a/fig.pdf", "a/chart.pdf", false)],
            existingPaths: ["main.tex", "a/fig.pdf", "b/fig.pdf"], buildRootDirectory: "", buildSourcePath: "main.tex"
        )
        XCTAssertEqual(plan.updates.first?.updatedText, #"\graphicspath{{a/}}\includegraphics{chart}{\graphicspath{{b/}}\includegraphics{fig}}\includegraphics{chart}"#)
    }

    func testSharedChapterReportsConflictingFigureLookups() {
        let files = [
            "main.tex": #"\documentclass{article}\graphicspath{{a/}}\input{shared}"#,
            "other.tex": #"\documentclass{article}\graphicspath{{b/}}\input{shared}"#,
            "shared.tex": #"\includegraphics{fig}"#,
        ]
        let plan = TeXReferencePlan(
            files: files, moves: [("a/fig.pdf", "a/chart.pdf", false)],
            existingPaths: Set(files.keys).union(["a/fig.pdf", "b/fig.pdf"]), buildRootDirectory: "", buildSourcePath: "main.tex"
        )
        XCTAssertEqual(plan.updates, [])
        XCTAssertTrue(plan.unwritableNotice?.contains("shared.tex") == true)
    }

    func testEachPaperCanLoadItsGraphicsPathFromAnInput() {
        let files = [
            "main.tex": #"\documentclass{article}\input{first}\includegraphics{fig}"#,
            "other.tex": #"\documentclass{article}\input{second}\includegraphics{fig}"#,
            "first.tex": #"\graphicspath{{a/}}"#,
            "second.tex": #"\graphicspath{{b/}}"#,
        ]
        let updates = plan(files, "a/fig.pdf", "a/chart.pdf", existing: Set(files.keys).union(["a/fig.pdf", "b/fig.pdf"]))
        XCTAssertEqual(updates.map(\.fileRelativePath), ["main.tex"])
        XCTAssertEqual(updates.first?.updatedText, #"\documentclass{article}\input{first}\includegraphics{chart}"#)
    }

    func testReferenceUpdaterRewritesIncludeonlyGraphicspathListingsPdfImportAndMagicRoot() {
        let files = [
            "main.tex": """
            \\includeonly{chapters/intro, chapters/method}
            \\graphicspath{{figs/}{other/}}
            \\begin{document}
            \\include{chapters/intro}
            \\lstinputlisting[language=Python]{code.py}
            \\verbatiminput{notes.txt}
            \\includepdf[pages=-]{appendix}
            \\import{ch/}{two}
            \\end{document}
            """,
            "chap.tex": "% !TEX root = main.tex\nBODY\n",
        ]
        let existing: Set<String> = [
            "main.tex", "chap.tex", "chapters/intro.tex", "chapters/method.tex",
            "figs/plot.pdf", "code.py", "notes.txt", "appendix.pdf", "ch/two.tex",
        ]
        let updates = TeXReferenceUpdater.planUpdates(
            files: files,
            moves: [
                ("chapters/intro.tex", "chapters/background.tex", false),
                ("figs", "figures", true),
                ("code.py", "src/code.py", false),
                ("notes.txt", "docs/notes.txt", false),
                ("appendix.pdf", "pdf/appendix.pdf", false),
                ("ch", "parts", true),
                ("main.tex", "thesis.tex", false),
            ],
            existingPaths: existing,
            buildRootDirectory: "",
            buildSourcePath: "main.tex"
        ).updates
        let mainOut = updates.first { $0.fileRelativePath == "main.tex" }?.updatedText ?? ""
        XCTAssertTrue(mainOut.contains("\\includeonly{chapters/background, chapters/method}"), mainOut)
        XCTAssertTrue(mainOut.contains("\\graphicspath{{figures/}{other/}}"), mainOut)
        XCTAssertTrue(mainOut.contains("\\include{chapters/background}"), mainOut)
        XCTAssertTrue(mainOut.contains("\\lstinputlisting[language=Python]{src/code.py}"), mainOut)
        XCTAssertTrue(mainOut.contains("\\verbatiminput{docs/notes.txt}"), mainOut)
        XCTAssertTrue(mainOut.contains("\\includepdf[pages=-]{pdf/appendix}"), mainOut)
        XCTAssertTrue(mainOut.contains("\\import{parts/}{two}"), mainOut)
        XCTAssertEqual(updates.first { $0.fileRelativePath == "chap.tex" }?.updatedText, "% !TEX root = thesis.tex\nBODY\n")
    }

    /// R11M-15: a bare name found through `\\graphicspath` follows a rename
    /// that keeps the file in that folder; a folder rename changes only the
    /// `\\graphicspath` entry, and a name that reads another file stays.
    func testReferenceUpdaterRenamesAFigureFoundThroughTheGraphicsPath() {
        let files = [
            "main.tex": "\\graphicspath{{figs/}}\n\\includegraphics{plot}\n\\input{chapters/one}\n",
            "chapters/one.tex": "\\includegraphics[width=1cm]{plot.pdf}\n",
        ]
        let existing: Set<String> = ["main.tex", "chapters/one.tex", "figs/plot.pdf"]
        XCTAssertEqual(plan(files, "figs/plot.pdf", "figs/chart.pdf", existing: existing).map(\.updatedText), [
            "\\includegraphics[width=1cm]{chart.pdf}\n",
            "\\graphicspath{{figs/}}\n\\includegraphics{chart}\n\\input{chapters/one}\n",
        ])
        XCTAssertEqual(plan(files, "figs", "images", isDirectory: true, existing: existing).map(\.updatedText), [
            "\\graphicspath{{images/}}\n\\includegraphics{plot}\n\\input{chapters/one}\n",
        ])
        XCTAssertEqual(plan(files, "figs/plot.pdf", "figs/chart.pdf", existing: existing.union(["plot.pdf"])), [])
    }

    /// R11M-15: the other ways a paper reads a file follow a folder rename too.
    func testReferenceUpdaterFollowsAFolderRenameThroughEveryInputCommand() {
        let main = """
        \\usepackage[opt]{amsmath, figs/style}
        \\bibliographystyle{figs/natbib2}
        \\includesvg[width=1cm]{figs/diagram}
        \\inputminted[linenos]{python}{figs/code.py}
        \\includegraphics<2->[width=1cm]{figs/slide}
        \\includestandalone[mode=buildnew]{figs/tikz}
        \\InputIfFileExists{figs/extra}{}{}
        \\input figs/body
        \\input{"figs/my notes"}

        """
        let existing: Set<String> = [
            "main.tex", "figs/style.sty", "figs/natbib2.bst", "figs/diagram.svg", "figs/code.py", "figs/slide.png",
            "figs/tikz.tex", "figs/extra.tex", "figs/body.tex", "figs/my notes.tex",
        ]
        let updates = plan(["main.tex": main], "figs", "images", isDirectory: true, existing: existing)
        XCTAssertEqual(updates.first?.updatedText, main.replacingOccurrences(of: "figs/", with: "images/"))
        XCTAssertEqual(updates.first?.replacementCount, 9)
        // A renamed file keeps the extension implied where TeX adds it.
        XCTAssertEqual(plan(["main.tex": main], "figs/style.sty", "figs/look.sty", existing: existing).first?.updatedText,
                       main.replacingOccurrences(of: "figs/style}", with: "figs/look}"))
        XCTAssertEqual(plan(["main.tex": main], "figs/diagram.svg", "figs/chart.svg", existing: existing).first?.updatedText,
                       main.replacingOccurrences(of: "figs/diagram}", with: "figs/chart}"))
    }

    /// R11M-14: an environment the file declares as a listing prints its
    /// body, so a rename leaves the `\\input` shown there alone.
    func testReferenceUpdaterLeavesADeclaredListingAlone() {
        let main = "\\lstnewenvironment{code}{}{}\n\\begin{code}\n\\input{old}\n\\end{code}\n\\input{old}\n"
        XCTAssertEqual(plan(["main.tex": main], "old.tex", "new.tex", existing: ["main.tex", "old.tex"]).first?.updatedText,
                       "\\lstnewenvironment{code}{}{}\n\\begin{code}\n\\input{old}\n\\end{code}\n\\input{new}\n")
    }

    func testReferenceUpdaterRefusesTeXUnsafeNamesAndDropsDisplacedFiles() {
        XCTAssertEqual(
            plan(["main.tex": "\\input{results}\\input{other}\n"], "results.tex", "results 100%.tex", existing: ["main.tex", "results.tex", "other.tex"]),
            []
        )
        XCTAssertEqual(
            plan(["main.tex": "\\input{results}\n"], "results.tex", "res}ults.tex", existing: ["main.tex", "results.tex"]),
            []
        )
        XCTAssertEqual(
            plan(["main.tex": "\\bibliography{refs}\n"], "refs.bib", "refs,old.bib", existing: ["main.tex", "refs.bib"]),
            []
        )

        let displaced = TeXReferenceUpdater.planUpdates(
            files: ["a/x.tex": "A \\input{a/y}\n", "z/x.tex": "Z \\input{a/y}\n"],
            moves: [("a/x.tex", "z/x.tex", false), ("a/y.tex", "z/y.tex", false)],
            existingPaths: ["a/x.tex", "a/y.tex", "z/x.tex"],
            buildRootDirectory: ""
        ).updates
        XCTAssertEqual(displaced.map(\.fileRelativePath), ["a/x.tex"])
        XCTAssertEqual(displaced.first?.updatedText, "A \\input{z/y}\n")
    }

    // MARK: - Round 12

    /// R12M-26, R12M-27, R12M-28, R12L-10: the cases the Rust twin runs too.
    func testSharedReferenceUpdateCases() throws {
        let url = repositoryRoot.appendingPathComponent("Fixtures/editor/reference-updates.json")
        let fixture = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(contentsOf: url)) as? [String: Any])
        let cases = try XCTUnwrap(fixture["cases"] as? [[String: Any]])
        XCTAssertFalse(cases.isEmpty)
        for entry in cases {
            let name = try XCTUnwrap(entry["name"] as? String)
            let source = try XCTUnwrap(entry["source"] as? String)
            let move = try XCTUnwrap(entry["move"] as? [String])
            let files = entry["files"] as? [String] ?? [move[0]]
            let plan = TeXReferencePlan(
                files: ["main.tex": source],
                moves: [(move[0], move[1], !files.contains(move[0]))],
                existingPaths: Set(files + ["main.tex"]),
                buildRootDirectory: "",
                buildSourcePath: "main.tex"
            )
            XCTAssertEqual(plan.updates.first?.updatedText ?? source, entry["expected"] as? String ?? source, name)
            XCTAssertEqual(plan.unwritable, entry["unwritable"] as? Bool == true ? ["main.tex"] : [], name)
        }
    }

    /// R12M-26: the notice names a file by its path after the moves, and only for the moves that happened.
    func testAReferenceTeXCannotWriteIsReported() {
        let plan = TeXReferencePlan(
            files: ["ch/one.tex": "\\bibliography{refs}\n", "two.tex": "\\input{part}\n"],
            moves: [("refs.bib", "my refs.bib", false), ("ch", "parts", true), ("part.tex", "50% part.tex", false)],
            existingPaths: ["ch/one.tex", "two.tex", "refs.bib", "part.tex"],
            buildRootDirectory: ""
        )
        XCTAssertEqual(plan.updates, [])
        XCTAssertEqual(plan.unwritable, ["parts/one.tex", "two.tex"])
        XCTAssertEqual(plan.unwritableNotice?.hasPrefix("References in parts/one.tex, two.tex keep the old name: TeX cannot read the new one"), true)
        let done = plan.restricted(to: [("ch", "parts", true)])
        XCTAssertEqual(done.unwritable, [])
        XCTAssertNil(done.unwritableNotice)
    }

    /// R12M-58: a volume that folds case finds the file by another spelling, so the
    /// reference follows the move; elsewhere the two spellings are two files.
    func testReferenceUpdaterFollowsAnotherLetterCaseWhereTheVolumeDoes() {
        func plan(
            _ files: [String: String], _ move: TeXReferencePlan.Move, existing: Set<String>, folds: Bool
        ) -> [String] {
            TeXReferencePlan(
                files: files, moves: [move], existingPaths: existing.union(files.keys), buildRootDirectory: "", caseInsensitive: folds
            ).updates.map(\.updatedText)
        }
        let main = "\\graphicspath{{Figures/}}\n\\includegraphics{Figures/Plot}\n\\includegraphics{PLOT.pdf}\n\\input{Chapters/Intro}\n\\bibliography{Refs}\n"
        let files = ["main.tex": main, "chapters/intro.tex": "\\input{Chapters/more}\n"]
        let existing: Set<String> = ["figures/plot.pdf", "chapters/more.tex", "refs.bib"]
        let cases: [(TeXReferencePlan.Move, [String])] = [
            (("figures/plot.pdf", "figures/results.pdf", false),
             [main.replacingOccurrences(of: "Figures/Plot", with: "figures/results").replacingOccurrences(of: "PLOT", with: "results")]),
            (("figures", "figs", true),
             [main.replacingOccurrences(of: "{Figures/}", with: "{figs/}").replacingOccurrences(of: "Figures/Plot", with: "figs/plot")]),
            (("chapters/intro.tex", "chapters/first.tex", false), [main.replacingOccurrences(of: "Chapters/Intro", with: "chapters/first")]),
            (("chapters", "parts", true),
             ["\\input{parts/more}\n", main.replacingOccurrences(of: "Chapters/Intro", with: "parts/intro")]),
            (("refs.bib", "library.bib", false), [main.replacingOccurrences(of: "{Refs}", with: "{library}")]),
        ]
        for (move, expected) in cases {
            XCTAssertEqual(plan(files, move, existing: existing, folds: true), expected, move.oldPath)
            XCTAssertEqual(plan(files, move, existing: existing, folds: false), [], move.oldPath)
        }
        XCTAssertEqual(
            plan(["main.tex": "\\import{Chapters/}{Intro}\n"], ("chapters/intro.tex", "chapters/first.tex", false),
                 existing: ["chapters/intro.tex"], folds: true),
            ["\\import{Chapters/}{first}\n"]
        )
        // Two files that differ only in case, where the volume tells them apart.
        XCTAssertEqual(
            plan(["main.tex": "\\input{Intro}\n\\input{intro}\n"], ("intro.tex", "first.tex", false),
                 existing: ["Intro.tex", "intro.tex"], folds: false),
            ["\\input{Intro}\n\\input{first}\n"]
        )
        // A case-only rename still offers the new spelling, which a Linux build needs.
        for folds in [true, false] {
            XCTAssertEqual(
                plan(["main.tex": "\\input{intro}\n"], ("intro.tex", "Intro.tex", false), existing: ["intro.tex"], folds: folds),
                ["\\input{Intro}\n"]
            )
        }
        // A chapter a main in another folder reads by another spelling is read from that main's folder.
        XCTAssertEqual(
            plan(["paper/main.tex": "\\documentclass{article}\n\\input Chapters/one\n", "paper/chapters/one.tex": "\\input{figs/a}\n"],
                 ("paper/figs/a.tex", "paper/figs/b.tex", false), existing: ["paper/figs/a.tex"], folds: true),
            ["\\input{figs/b}\n"]
        )
        // A paper that moves with everything it reads needs no edit, however its names are spelled.
        XCTAssertEqual(
            plan(["paper/main.tex": "\\documentclass{article}\n\\input{Body}\n\\includegraphics{Figs/A}\n"],
                 ("paper", "drafts/paper", true), existing: ["paper/body.tex", "paper/figs/a.pdf"], folds: true),
            []
        )
    }

    /// R12M-29: a drop leaves out a file whose name TeX cannot read, and names it.
    func testADropLeavesOutAFileWhoseNameTeXCannotRead() {
        let dropped = ["growth 50%.png", "refs,2026.bib", "my refs.bib", "notes#1.tex", "growth 50.png"]
        let plain = WorkspaceDropSnippet.snippet(for: dropped, baseDirectory: "")
        XCTAssertEqual(plain.text, "\\includegraphics{growth 50.png}")
        XCTAssertEqual(plain.leftOut, Array(dropped[..<4]))
        // biblatex reads one resource per command, with its comma or space.
        let biblatex = WorkspaceDropSnippet.snippet(for: dropped, baseDirectory: "", activeDocumentText: "\\usepackage{biblatex}\n")
        XCTAssertEqual(biblatex.text, "\\addbibresource{refs,2026.bib}\n\\addbibresource{my refs.bib}\n\\includegraphics{growth 50.png}")
        XCTAssertEqual(biblatex.leftOut, ["growth 50%.png", "notes#1.tex"])
        let none = WorkspaceDropSnippet.snippet(for: ["growth 50%.png"], baseDirectory: "")
        XCTAssertNil(none.text)
        XCTAssertEqual(none.leftOut, ["growth 50%.png"])
    }

    /// R12M-30: a target with a space or a parenthesis goes inside `<…>`.
    func testAMarkdownDropWrapsATargetWithSpacesOrParenthesesInAngleBrackets() {
        let dropped = ["Screenshot 2026-12-24 at 2.03.04\u{202F}PM.png", "plan (v2).txt", "a<b>.png", "a\\(1).png", "growth 50%.png", "figs/plot.png"]
        let snippet = WorkspaceDropSnippet.snippet(for: dropped, baseDirectory: "", activeDocumentIsMarkdown: true)
        XCTAssertEqual(snippet.text, """
        ![](<Screenshot 2026-12-24 at 2.03.04\u{202F}PM.png>)
        [plan (v2).txt](<plan (v2).txt>)
        ![](<a\\<b\\>.png>)
        ![](<a\\\\(1).png>)
        ![](<growth 50%.png>)
        ![](figs/plot.png)
        """)
        XCTAssertEqual(snippet.leftOut, [])
    }

    // MARK: - Round 14

    /// R14M-35: `\graphicspath` updates keep working on nested option brackets,
    /// Beamer overlays after options, and multiple optional bracket groups.
    func testGraphicsPathUpdatesNestedOptionBracketsOverlaysAndMultipleOptions() {
        let cases: [(String, String)] = [
            ("nested option brackets", """
            \\documentclass{article}
            \\usepackage{graphicx}
            \\graphicspath{{figs/}}
            \\begin{document}
            \\includegraphics[alt={a [b] c}]{plot}
            \\end{document}
            """),
            ("beamer overlay after options", """
            \\documentclass{beamer}
            \\usepackage{graphicx}
            \\graphicspath{{figs/}}
            \\begin{document}
            \\includegraphics[width=0.5\\textwidth]<2->{plot}
            \\end{document}
            """),
            ("multiple optional arguments", """
            \\documentclass{article}
            \\usepackage{graphicx}
            \\graphicspath{{figs/}}
            \\begin{document}
            \\includegraphics[0,0][100,100]{plot}
            \\end{document}
            """),
        ]
        for (name, source) in cases {
            let plan = TeXReferencePlan(
                files: ["main.tex": source],
                moves: [("figs/plot.png", "figs/chart.png", false)],
                existingPaths: ["main.tex", "figs/plot.png"],
                buildRootDirectory: "",
                buildSourcePath: "main.tex"
            )
            XCTAssertEqual(plan.updates.count, 1, name)
            XCTAssertEqual(plan.updates.first?.updatedText, source.replacingOccurrences(of: "{plot}", with: "{chart}"), name)
            XCTAssertNil(plan.unwritableNotice, name)
        }
    }

    /// R14M-35: verbatim environments (built-in and declared) never leak `%`, unbalanced
    /// braces, `\graphicspath`, or `\documentclass` into reference planning.
    func testReferenceUpdaterIgnoresVerbatimGraphicsPathCommentsAndDocumentClass() {
        let listingMain = """
        \\documentclass{article}
        \\usepackage{graphicx}
        \\graphicspath{{old/}}
        \\graphicspath{{new/}}
        \\begin{document}
        \\begin{lstlisting}
        if (x % 2 == 0) {
            return 1;
        }
        \\end{lstlisting}
        \\includegraphics{plot}
        \\end{document}
        """
        let listingPlan = TeXReferencePlan(
            files: ["main.tex": listingMain],
            moves: [("new/plot.png", "new/renamed.png", false)],
            existingPaths: ["main.tex", "old/plot.png", "new/plot.png"],
            buildRootDirectory: "",
            buildSourcePath: "main.tex"
        )
        XCTAssertEqual(listingPlan.updates.first?.updatedText, listingMain.replacingOccurrences(of: "{plot}", with: "{renamed}"))

        let verbatimGP = [
            "main.tex": """
            \\documentclass{article}
            \\usepackage{graphicx}
            \\graphicspath{{real/}}
            \\lstnewenvironment{code}{}{}
            \\begin{document}
            \\begin{verbatim}
            \\graphicspath{{fake/}}
            \\end{verbatim}
            \\begin{code}
            \\graphicspath{{fake/}}
            \\end{code}
            \\input{ch}
            \\end{document}
            """,
            "ch.tex": "\\includegraphics{plot}\n",
        ]
        let gpPlan = TeXReferencePlan(
            files: verbatimGP,
            moves: [("real/plot.png", "real/moved.png", false)],
            existingPaths: ["main.tex", "ch.tex", "fake/plot.png", "real/plot.png"],
            buildRootDirectory: "",
            buildSourcePath: "main.tex"
        )
        XCTAssertEqual(gpPlan.updates.map(\.fileRelativePath), ["ch.tex"])
        XCTAssertEqual(gpPlan.updates.first?.updatedText, "\\includegraphics{moved}\n")

        let verbatimDocClass = [
            "paper/main.tex": "\\documentclass{article}\n\\begin{document}\n\\input{../chapters/ch1}\n\\end{document}\n",
            "chapters/ch1.tex": "\\begin{verbatim}\n\\documentclass{article}\n\\end{verbatim}\n\\includegraphics{fig}\n",
        ]
        let ownerPlan = TeXReferencePlan(
            files: verbatimDocClass,
            moves: [("paper/fig.png", "paper/fig2.png", false)],
            existingPaths: ["paper/main.tex", "chapters/ch1.tex", "paper/fig.png"],
            buildRootDirectory: "paper",
            buildSourcePath: "paper/main.tex"
        )
        XCTAssertEqual(ownerPlan.updates.map(\.fileRelativePath), ["chapters/ch1.tex"])
        XCTAssertEqual(
            ownerPlan.updates.first?.updatedText,
            "\\begin{verbatim}\n\\documentclass{article}\n\\end{verbatim}\n\\includegraphics{fig2}\n"
        )
    }

    /// R14M-35: shared chapters included by multiple papers check every owner (combining
    /// `reachableFrom` and `% !TeX root`) across all reference types.
    func testSharedChapterRefusesAmbiguousUpdatesAcrossAllCommandsAndExplicitRoot() {
        let sharedInputFiles = [
            "paper1/main.tex": "\\documentclass{article}\n\\begin{document}\n\\input{../shared/ch}\n\\end{document}\n",
            "paper2/main.tex": "\\documentclass{article}\n\\begin{document}\n\\input{../shared/ch}\n\\end{document}\n",
            "shared/ch.tex": "\\input{data}\n\\graphicspath{{figs/}}\n\\import{sec/}{part}\n",
        ]
        let sharedExisting: Set<String> = [
            "paper1/main.tex", "paper2/main.tex", "shared/ch.tex",
            "paper1/data.tex", "paper2/data.tex",
            "paper1/figs/a.png", "paper2/figs/a.png",
            "paper1/sec/part.tex", "paper2/sec/part.tex",
        ]
        for move: TeXReferencePlan.Move in [
            ("paper1/data.tex", "paper1/results.tex", false),
            ("paper1/figs", "paper1/images", true),
            ("paper1/sec/part.tex", "paper1/sec/section.tex", false),
        ] {
            let plan = TeXReferencePlan(
                files: sharedInputFiles,
                moves: [move],
                existingPaths: sharedExisting,
                buildRootDirectory: "paper1",
                buildSourcePath: "paper1/main.tex"
            )
            XCTAssertEqual(plan.updates, [], move.oldPath)
            XCTAssertTrue(plan.unwritableNotice?.contains("Check the references in shared/ch.tex") == true, move.oldPath)
        }

        // `% !TeX root = ../paper1/main.tex` must not hide paper2 which also includes shared/ch.tex.
        let explicitRootFiles = [
            "paper1/main.tex": "\\documentclass{article}\n\\graphicspath{{figs1/}}\n\\begin{document}\n\\input{../shared/ch}\n\\end{document}\n",
            "paper2/main.tex": "\\documentclass{article}\n\\graphicspath{{figs2/}}\n\\begin{document}\n\\input{../shared/ch}\n\\end{document}\n",
            "shared/ch.tex": "% !TeX root = ../paper1/main.tex\n\\includegraphics{fig}\n",
        ]
        let explicitPlan = TeXReferencePlan(
            files: explicitRootFiles,
            moves: [("paper1/figs1/fig.png", "paper1/figs1/chart.png", false)],
            existingPaths: ["paper1/main.tex", "paper2/main.tex", "shared/ch.tex", "paper1/figs1/fig.png", "paper2/figs2/fig.png"],
            buildRootDirectory: "paper1",
            buildSourcePath: "paper1/main.tex"
        )
        XCTAssertEqual(explicitPlan.updates, [])
        XCTAssertTrue(explicitPlan.unwritableNotice?.contains("shared/ch.tex") == true)

        // When every owning paper agrees on the exact rewrite, the shared chapter still updates cleanly.
        let agreedFiles = [
            "paper1/main.tex": "\\documentclass{article}\n\\begin{document}\n\\input{../shared/ch}\n\\end{document}\n",
            "paper2/main.tex": "\\documentclass{article}\n\\begin{document}\n\\input{../shared/ch}\n\\end{document}\n",
            "shared/ch.tex": "\\input{../common/defs}\n",
        ]
        let agreedPlan = TeXReferencePlan(
            files: agreedFiles,
            moves: [("common/defs.tex", "common/macros.tex", false)],
            existingPaths: ["paper1/main.tex", "paper2/main.tex", "shared/ch.tex", "common/defs.tex"],
            buildRootDirectory: "paper1",
            buildSourcePath: "paper1/main.tex"
        )
        XCTAssertEqual(agreedPlan.updates.map(\.fileRelativePath), ["shared/ch.tex"])
        XCTAssertEqual(agreedPlan.updates.first?.updatedText, "\\input{../common/macros}\n")
        XCTAssertNil(agreedPlan.unwritableNotice)
    }

    /// R14M-37 (#308 parity): unbraced `\input` skips blanks and `%` comments across at most
    /// one line break and leaves macro-built or comment-joined names untouched.
    func testBareInputSkipsCommentsAndMacroExpandedNames() {
        let body = "\\def\\suffix{B}\n\\input intro\\suffix\n\\input intro\\relaxed\n"
            + "\\input intro% note\n\\suffix\n\\input intro% note\n B\n\\input\n\nintro\n"
            + "\\input\nintro\n\\input% 한글\r\n  intro\\relax\n\\input intro% note\n\\end{document}\n"
        let expected = "\\def\\suffix{B}\n\\input intro\\suffix\n\\input intro\\relaxed\n"
            + "\\input intro% note\n\\suffix\n\\input intro% note\n B\n\\input\n\nintro\n"
            + "\\input\nmoved\n\\input% 한글\r\n  moved\\relax\n\\input moved% note\n\\end{document}\n"
        let files = ["main.tex": "\\documentclass{article}\n" + body, "intro.tex": "short", "introB.tex": "expanded"]
        let plan = TeXReferencePlan(
            files: files,
            moves: [("intro.tex", "moved.tex", false)],
            existingPaths: Set(files.keys),
            buildRootDirectory: "",
            buildSourcePath: "main.tex"
        )
        XCTAssertEqual(plan.updates.count, 1)
        XCTAssertEqual(plan.updates.first?.updatedText, "\\documentclass{article}\n" + expected)
    }

    /// R14M-37: `%` comments inside optional `[...]` arguments and `{...}` groups do not
    /// prematurely close options or groups on `]` or `}`.
    func testReferenceUpdaterSkipsCommentsInsideOptionalArgumentsAndGroups() {
        let source = """
        \\documentclass{article}
        \\graphicspath{
          {figs/} % primary }
          {extra/}
        }
        \\begin{document}
        \\includegraphics[
          width=0.5\\textwidth % range [0, 1]
        ]{figs/plot}
        \\includegraphics[
          width=0.5\\textwidth % range [0, 1]
        ] % trailing ]
        {plot}
        \\bibliography{
          refs/core, % primary }
          refs/extra
        }
        \\end{document}
        """
        let existing: Set<String> = ["main.tex", "figs/plot.png", "refs/core.bib", "refs/extra.bib"]
        let plotPlan = TeXReferencePlan(
            files: ["main.tex": source],
            moves: [("figs/plot.png", "figs/chart.png", false)],
            existingPaths: existing,
            buildRootDirectory: "",
            buildSourcePath: "main.tex"
        )
        XCTAssertEqual(plotPlan.updates.count, 1)
        XCTAssertEqual(
            plotPlan.updates.first?.updatedText,
            source
                .replacingOccurrences(of: "{figs/plot}", with: "{figs/chart}")
                .replacingOccurrences(of: "{plot}", with: "{chart}")
        )

        let bibPlan = TeXReferencePlan(
            files: ["main.tex": source],
            moves: [("refs/extra.bib", "refs/more.bib", false)],
            existingPaths: existing,
            buildRootDirectory: "",
            buildSourcePath: "main.tex"
        )
        XCTAssertEqual(bibPlan.updates.count, 1)
        XCTAssertEqual(bibPlan.updates.first?.updatedText, source.replacingOccurrences(of: "refs/extra", with: "refs/more"))
    }

    /// R15M-18 & R15M-61: Comment-joined list tokens stay untouched, escaped `\%` does not
    /// swallow later entries, and leading/trailing `%` comments inside `{...}` still rewrite.
    func testReferenceUpdaterCommentJoinedTokensEscapedPercentAndInnerComments() {
        let source = """
        \\documentclass{article}
        \\graphicspath{{% lead\nfigs/ % trail\n}}
        \\begin{document}
        \\bibliography{refs% split\n2}
        \\bibliography{a\\%b, refs}
        \\includegraphics{% lead\nfigs/plot % trail\n}
        \\input{% lead\nch1 % trail\n}
        \\end{document}
        """
        let existing: Set<String> = ["main.tex", "refs.bib", "refs2.bib", "figs/plot.pdf", "ch1.tex"]

        let bibPlan = TeXReferencePlan(
            files: ["main.tex": source],
            moves: [("refs.bib", "sources.bib", false)],
            existingPaths: existing,
            buildRootDirectory: "",
            buildSourcePath: "main.tex"
        )
        XCTAssertEqual(bibPlan.updates.count, 1)
        let bibUpdated = bibPlan.updates[0].updatedText
        XCTAssertTrue(bibUpdated.contains("\\bibliography{refs% split\n2}"), "comment-joined token must stay untouched")
        XCTAssertTrue(bibUpdated.contains("\\bibliography{a\\%b, sources}"), "entry after \\% must still update")

        let plotPlan = TeXReferencePlan(
            files: ["main.tex": source],
            moves: [("figs/plot.pdf", "figs/chart.pdf", false)],
            existingPaths: existing,
            buildRootDirectory: "",
            buildSourcePath: "main.tex"
        )
        XCTAssertEqual(plotPlan.updates.count, 1)
        XCTAssertTrue(plotPlan.updates[0].updatedText.contains("{% lead\nfigs/chart % trail\n}"))

        let chPlan = TeXReferencePlan(
            files: ["main.tex": source],
            moves: [("ch1.tex", "intro.tex", false)],
            existingPaths: existing,
            buildRootDirectory: "",
            buildSourcePath: "main.tex"
        )
        XCTAssertEqual(chPlan.updates.count, 1)
        XCTAssertTrue(chPlan.updates[0].updatedText.contains("\\input{% lead\nintro % trail\n}"))

        let dirPlan = TeXReferencePlan(
            files: ["main.tex": source],
            moves: [("figs", "images", true)],
            existingPaths: existing,
            buildRootDirectory: "",
            buildSourcePath: "main.tex"
        )
        XCTAssertEqual(dirPlan.updates.count, 1)
        XCTAssertTrue(dirPlan.updates[0].updatedText.contains("\\graphicspath{{% lead\nimages/ % trail\n}}"))
    }

    /// R15M-22: `isDisplaced` folds case on case-insensitive volumes and catches file-replacing-directory.
    func testReferenceUpdaterDisplacedCaseInsensitiveAndFileReplacingDirectory() {
        let files = [
            "main.tex": "\\documentclass{article}\n\\begin{document}\n\\input{b/foo}\n\\end{document}\n",
            "a/Foo.tex": "new\n",
            "b/foo.tex": "\\input{a/Foo}\n",
        ]
        let plan = TeXReferencePlan(
            files: files,
            moves: [("a/Foo.tex", "b/Foo.tex", false)],
            existingPaths: Set(files.keys),
            buildRootDirectory: "",
            buildSourcePath: "main.tex",
            caseInsensitive: true
        )
        XCTAssertFalse(plan.updates.map(\.fileRelativePath).contains("b/foo.tex"))

        let dirFiles = [
            "main.tex": "\\documentclass{article}\n\\begin{document}\n\\input{b/sub/old}\n\\end{document}\n",
            "a/sub": "file\n",
            "b/sub/old.tex": "\\input{a/sub}\n",
        ]
        let dirPlan = TeXReferencePlan(
            files: dirFiles,
            moves: [("a/sub", "b/sub", false)],
            existingPaths: Set(dirFiles.keys),
            buildRootDirectory: "",
            buildSourcePath: "main.tex",
            caseInsensitive: false
        )
        XCTAssertFalse(dirPlan.updates.map(\.fileRelativePath).contains("b/sub/old.tex"))
    }

    /// R15M-60: `\import` family, multi-comment bare `\input`, and nested-bracket `\documentclass`
    /// are traced in `computeOwningRoots`.
    func testReferenceUpdaterOwningRootsTracesImportAndNestedDocumentClass() {
        let files = [
            "paper1/main.tex": "\\documentclass[a4paper, extra={a [b]}]{article}\n\\begin{document}\n\\input{../shared/ch}\n\\end{document}\n",
            "paper2/main.tex": "\\documentclass{article}\n\\begin{document}\n\\import{../shared/}{ch}\n\\end{document}\n",
            "shared/ch.tex": "\\includegraphics{figs/plot}\n",
            "paper1/figs/plot.pdf": "",
        ]
        let plan = TeXReferencePlan(
            files: files,
            moves: [("paper1/figs/plot.pdf", "paper1/figs/chart.pdf", false)],
            existingPaths: Set(files.keys),
            buildRootDirectory: "paper1",
            buildSourcePath: "paper1/main.tex"
        )
        XCTAssertTrue(plan.updates.isEmpty, "shared chapter owned by two papers must not be silently rewritten")
        XCTAssertNotNil(plan.unwritableNotice)
    }

    /// R15M-87: `\graphicspath` rewrites handle `./` prefix and project-root `\graphicspath{{../}}`.
    func testReferenceUpdaterGraphicsPathDotSlashAndProjectRoot() {
        let dotSlashFiles = [
            "main.tex": "\\documentclass{article}\n\\graphicspath{{figs/}}\n\\begin{document}\n\\includegraphics{./plot}\n\\end{document}\n",
            "figs/plot.pdf": "",
        ]
        let dotSlashPlan = TeXReferencePlan(
            files: dotSlashFiles,
            moves: [("figs/plot.pdf", "figs/chart.pdf", false)],
            existingPaths: Set(dotSlashFiles.keys),
            buildRootDirectory: "",
            buildSourcePath: "main.tex"
        )
        XCTAssertEqual(dotSlashPlan.updates.count, 1)
        XCTAssertTrue(dotSlashPlan.updates[0].updatedText.contains("\\includegraphics{./chart}"))

        let rootFiles = [
            "paper/main.tex": "\\documentclass{article}\n\\graphicspath{{../}}\n\\begin{document}\n\\includegraphics{plot}\n\\end{document}\n",
            "plot.pdf": "",
        ]
        let rootPlan = TeXReferencePlan(
            files: rootFiles,
            moves: [("plot.pdf", "chart.pdf", false)],
            existingPaths: Set(rootFiles.keys),
            buildRootDirectory: "paper",
            buildSourcePath: "paper/main.tex"
        )
        XCTAssertEqual(rootPlan.updates.count, 1)
        XCTAssertTrue(rootPlan.updates[0].updatedText.contains("\\includegraphics{chart}"))
    }

    /// R16M-05, R16M-11: names inside an `\import`ed chapter are read from the import folder first and
    /// beside the main source next. The folder follows a chapter that leaves it, with those names.
    func testReferenceUpdaterReadsAnImportedChaptersNamesFromItsFolder() {
        func plan(_ files: [String: String], _ from: String, _ to: String, main: String = "paper/main.tex") -> [String: String] {
            let plan = TeXReferencePlan(
                files: files, moves: [(from, to, false)], existingPaths: Set(files.keys),
                buildRootDirectory: WorkspacePathRules.parentDirectory(of: main), buildSourcePath: main
            )
            XCTAssertNil(plan.unwritableNotice, "\(from) to \(to)")
            return Dictionary(uniqueKeysWithValues: plan.updates.map { ($0.fileRelativePath, $0.updatedText) })
        }
        func main(_ body: String) -> String { "\\documentclass{article}\n\\begin{document}\n\(body)\n\\end{document}\n" }
        let files = [
            "paper/main.tex": main("\\import{../shared/}{ch}"),
            "shared/ch.tex": "\\input{detail} \\includegraphics{plot}\n",
            "shared/detail.tex": "Shared\n",
            "shared/plot.pdf": "",
        ]
        var namesake = files
        namesake["paper/detail.tex"] = "Unrelated\n"

        // Rename a file the chapter reads, with and without a namesake beside the main source.
        for files in [files, namesake] {
            XCTAssertEqual(plan(files, "shared/detail.tex", "shared/renamed.tex"),
                           ["shared/ch.tex": "\\input{renamed} \\includegraphics{plot}\n"])
        }
        XCTAssertEqual(plan(files, "shared/plot.pdf", "shared/figure.pdf"),
                       ["shared/ch.tex": "\\input{detail} \\includegraphics{figure}\n"])
        XCTAssertEqual(plan(namesake, "paper/detail.tex", "paper/renamed.tex"), [:])
        // With no such file in the import folder, the one beside the main source is read.
        var beside = namesake
        beside["shared/detail.tex"] = nil
        XCTAssertEqual(plan(beside, "paper/detail.tex", "paper/renamed.tex"),
                       ["shared/ch.tex": "\\input{renamed} \\includegraphics{plot}\n"])

        // The chapter leaves the folder: both arguments and its own names follow.
        XCTAssertEqual(plan(namesake, "shared/ch.tex", "elsewhere/ch.tex"), [
            "paper/main.tex": main("\\import{../elsewhere/}{ch}"),
            "shared/ch.tex": "\\input{../shared/detail} \\includegraphics{../shared/plot}\n",
        ])
        // Below the folder, the folder stays, and so do the names.
        XCTAssertEqual(plan(namesake, "shared/ch.tex", "shared/sub/ch.tex"),
                       ["paper/main.tex": main("\\import{../shared/}{sub/ch}")])

        // Two papers that read the chapter's names in different ways: nothing is edited, with a notice.
        var two = namesake
        two["other/main.tex"] = main("\\input{../shared/ch}")
        two["other/detail.tex"] = "Other\n"
        let disputed = TeXReferencePlan(
            files: two, moves: [("shared/detail.tex", "shared/renamed.tex", false)], existingPaths: Set(two.keys),
            buildRootDirectory: "paper", buildSourcePath: "paper/main.tex"
        )
        XCTAssertTrue(disputed.updates.isEmpty)
        XCTAssertNotNil(disputed.unwritableNotice)
    }

    /// What the import folder does not cover, checked against pdfTeX.
    func testReferenceUpdaterLimitsAnImportFolderToWhatLaTeXReadsThere() {
        func plan(_ files: [String: String], _ from: String, _ to: String, caseInsensitive: Bool = false) -> (updates: [String: String], notice: String?) {
            let plan = TeXReferencePlan(
                files: files, moves: [(from, to, false)], existingPaths: Set(files.keys),
                buildRootDirectory: "", buildSourcePath: "main.tex", caseInsensitive: caseInsensitive
            )
            return (Dictionary(uniqueKeysWithValues: plan.updates.map { ($0.fileRelativePath, $0.updatedText) }), plan.unwritableNotice)
        }
        func project(_ chapter: String, _ others: [String: String], main: String = "\\import{shared/}{ch}", preamble: String = "") -> [String: String] {
            others.merging(["main.tex": "\\documentclass{article}\(preamble)\n\\begin{document}\n\(main)\n\\end{document}\n", "shared/ch.tex": chapter]) { $1 }
        }

        // BibTeX, pgfplots, csvsimple and fancyvrb read beside the main source only.
        for (command, name) in [("\\bibliography{refs}", "refs.bib"), ("\\pgfplotstabletypeset{data.txt}", "data.txt"),
                                ("\\csvautotabular{data.txt}", "data.txt"), ("\\VerbatimInput{data.txt}", "data.txt")] {
            let files = project(command, [name: "", "shared/" + name: ""])
            let new = (name as NSString).pathExtension == "bib" ? "new.bib" : "new.txt"
            XCTAssertEqual(plan(files, "shared/" + name, "shared/" + new).updates, [:], command)
            XCTAssertEqual(plan(files, name, new).updates.keys.sorted(), ["shared/ch.tex"], command)
        }

        // `\graphicspath` starts at the main source; one inside the chapter replaces the import folder.
        func preamble(_ figure: String) -> [String: String] {
            project("\\includegraphics{plot}", [figure: ""], preamble: "\\graphicspath{{figs/}}")
        }
        XCTAssertEqual(plan(preamble("figs/plot.pdf"), "figs/plot.pdf", "figs/new.pdf").updates, ["shared/ch.tex": "\\includegraphics{new}"])
        XCTAssertEqual(plan(preamble("shared/figs/plot.pdf"), "shared/figs/plot.pdf", "shared/figs/new.pdf").updates, [:])
        let own = project("\\graphicspath{{figs/}}\\includegraphics{plot}", ["figs/plot.pdf": "", "shared/plot.pdf": ""])
        XCTAssertEqual(plan(own, "shared/plot.pdf", "shared/new.pdf").updates, [:])
        let deeper = project("\\graphicspath{{figs/}}\\input{b}", [
            "shared/b.tex": "\\input{c}\\includegraphics{plot}", "shared/c.tex": "", "figs/plot.pdf": "", "shared/plot.pdf": "",
        ])
        XCTAssertEqual(plan(deeper, "shared/plot.pdf", "shared/new.pdf").updates, [:])
        XCTAssertEqual(plan(own, "figs/plot.pdf", "figs/new.pdf").updates,
                       ["shared/ch.tex": "\\graphicspath{{figs/}}\\includegraphics{new}"])

        // Two chapters of one folder share a file; when one leaves, they read its names in different ways.
        let shared = project("\\input{detail}", ["shared/b.tex": "\\input{detail}", "shared/detail.tex": "\\input{deep}", "shared/deep.tex": ""],
                             main: "\\import{shared/}{ch}\\import{shared/}{b}")
        for chapter in ["ch", "b"] {
            let left = plan(shared, "shared/\(chapter).tex", "elsewhere/\(chapter).tex")
            XCTAssertNil(left.updates["shared/detail.tex"], chapter)
            XCTAssertNotNil(left.notice, chapter)
        }

        // A name read beside the main source must not land on another file in the import folder.
        let taken = plan(project("\\input{other}", ["other.tex": "", "shared/detail.tex": ""]), "other.tex", "detail.tex")
        XCTAssertEqual(taken.updates, [:])
        XCTAssertNotNil(taken.notice)

        // The same when the chapter moves beside a file of that name.
        let captured = plan(project("\\input{other}", ["other.tex": "", "elsewhere/other.tex": ""]), "shared/ch.tex", "elsewhere/ch.tex")
        XCTAssertNil(captured.updates["shared/ch.tex"])
        XCTAssertNotNil(captured.notice)

        // `\subimport` starts at the import folder, also in a chapter below it.
        let nested = project("\\subimport{inner/}{d}", ["shared/inner/d.tex": "\\input{e}", "shared/inner/e.tex": ""])
        XCTAssertEqual(plan(nested, "shared/ch.tex", "shared/sub/ch.tex").updates.keys.sorted(), ["main.tex"])
        XCTAssertEqual(plan(nested, "shared/ch.tex", "elsewhere/ch.tex").updates["shared/ch.tex"], "\\subimport{../shared/inner/}{d}")

        // With an empty folder the names follow the main source.
        let empty = project("", ["ch.tex": "\\input{detail}", "detail.tex": ""], main: "\\import{}{ch}")
        XCTAssertEqual(plan(empty, "main.tex", "paper/main.tex").updates["ch.tex"], "\\input{../detail}")

        // A folder named in another case is still the chapter's folder where case is folded.
        let cased = project("", ["shared/parts/ch.tex": "\\input{detail}", "shared/detail.tex": "", "z.tex": ""], main: "\\import{Shared/}{parts/ch}")
        XCTAssertEqual(plan(cased, "z.tex", "y.tex", caseInsensitive: true).updates, [:])
    }

    /// R17M-06, R17M-07, R17M-08: the order in which pdfTeX looks for a name inside an `\import`.
    func testReferenceUpdaterFollowsTheLookupOrderInsideImports() {
        func updates(_ files: [String: String], _ from: String, _ to: String) -> [String: String] {
            let plan = TeXReferencePlan(files: files, moves: [(from, to, false)], existingPaths: Set(files.keys),
                                        buildRootDirectory: "", buildSourcePath: "main.tex")
            XCTAssertNil(plan.unwritableNotice, "\(from) to \(to)")
            return Dictionary(uniqueKeysWithValues: plan.updates.map { ($0.fileRelativePath, $0.updatedText) })
        }
        let main = "\\documentclass{article}\n\\begin{document}\n\\import{shared/}{ch}\n\\end{document}\n"
        // Plain TeX's `\input name` never looks in the import folder.
        let plain = ["main.tex": main, "shared/ch.tex": "\\input detail\n", "detail.tex": "", "shared/detail.tex": ""]
        XCTAssertEqual(updates(plain, "shared/detail.tex", "shared/new.tex"), [:])
        XCTAssertEqual(updates(plain, "detail.tex", "new.tex"), ["shared/ch.tex": "\\input new\n"])
        // A PDF beside the main source comes before a PNG in the import folder.
        let figure = ["main.tex": main, "shared/ch.tex": "\\includegraphics{plot}\n", "plot.pdf": "", "shared/plot.png": ""]
        XCTAssertEqual(updates(figure, "shared/plot.png", "shared/new.png"), [:])
        XCTAssertEqual(updates(figure, "plot.pdf", "new.pdf"), ["shared/ch.tex": "\\includegraphics{new}\n"])
        // A nested import looks in the outer folder before the main source's.
        let nested = ["main.tex": main, "shared/ch.tex": "\\subimport{inner/}{deep}\n", "shared/inner/deep.tex": "\\input{detail}\n",
                      "detail.tex": "", "shared/detail.tex": ""]
        XCTAssertEqual(updates(nested, "detail.tex", "new.tex"), [:])
        XCTAssertEqual(updates(nested, "shared/detail.tex", "shared/new.tex"), ["shared/inner/deep.tex": "\\input{new}\n"])
        // Two chapters that import each other end the walk.
        let circle = ["main.tex": main, "shared/ch.tex": "\\import{other/}{ch}\n", "other/ch.tex": "\\import{shared/}{ch}\\input{detail}\n", "other/detail.tex": ""]
        XCTAssertEqual(updates(circle, "other/detail.tex", "other/new.tex"), ["other/ch.tex": "\\import{shared/}{ch}\\input{new}\n"])
    }

    /// R17M-08: a moved outer import folder is not taken for the folder of a name read beside the main source.
    func testReferenceUpdaterFollowsAMovedOuterImportFolder() {
        let main = "\\documentclass{article}\n\\begin{document}\n\\import{chapters/}{ch}\n\\end{document}\n"
        let files = ["main.tex": main, "chapters/ch.tex": "\\subimport{../diagrams/}{flow}\n",
                     "diagrams/flow.tex": "\\input{chapters/labels}\n", "chapters/labels.tex": ""]
        let plan = TeXReferencePlan(files: files, moves: [("chapters", "sections", true)], existingPaths: Set(files.keys),
                                    buildRootDirectory: "", buildSourcePath: "main.tex")
        XCTAssertEqual(Dictionary(uniqueKeysWithValues: plan.updates.map { ($0.fileRelativePath, $0.updatedText) }),
                       ["main.tex": main.replacingOccurrences(of: "chapters/", with: "sections/"),
                        "diagrams/flow.tex": "\\input{sections/labels}\n"])
    }

    /// R18M-10: `\subfile{chapters/ch}` reads the chapter as `\subimport{chapters/}{ch}` does. Checked against pdfTeX.
    func testReferenceUpdaterReadsASubfilesNamesBesideIt() {
        func plan(_ chapter: String, _ others: [String], _ from: String, _ to: String, preamble: String = "", isDirectory: Bool = false,
                  caseInsensitive: Bool = false) -> [String: String] {
            var files = ["main.tex": "\\documentclass{article}\n\\usepackage{graphicx,subfiles}\n\(preamble)\\begin{document}\n\\subfile{chapters/ch}\n\\end{document}\n",
                         "chapters/ch.tex": "\\documentclass[../main]{subfiles}\n\\begin{document}\n\(chapter)\n\\end{document}\n"]
            for path in others where path.hasSuffix(".tex") { files[path] = "" }
            let plan = TeXReferencePlan(files: files, moves: [(from, to, isDirectory)], existingPaths: Set(files.keys).union(others),
                                        buildRootDirectory: "", buildSourcePath: "main.tex", caseInsensitive: caseInsensitive)
            XCTAssertNil(plan.unwritableNotice, "\(chapter): \(from) to \(to)")
            return Dictionary(uniqueKeysWithValues: plan.updates.map { ($0.fileRelativePath, $0.edits.map(\.newTarget).joined(separator: " ")) })
        }
        for fold in [false, true] {
            XCTAssertEqual(plan("\\includegraphics{plot}", ["chapters/plot.pdf"], "chapters/plot.pdf", "chapters/new.pdf", caseInsensitive: fold), ["chapters/ch.tex": "new"])
            XCTAssertEqual(plan("\\input{part}", ["chapters/part.tex"], "chapters/part.tex", "chapters/new.tex", caseInsensitive: fold), ["chapters/ch.tex": "new"])
            XCTAssertEqual(plan("\\includegraphics{../figs/plot}", ["figs/plot.pdf"], "figs/plot.pdf", "figs/new.pdf", caseInsensitive: fold), ["chapters/ch.tex": "../figs/new"])
            // The chapter's folder always follows the chapter (including its subfiles main option).
            XCTAssertEqual(plan("\\includegraphics{../figs/plot}", ["figs/plot.pdf"], "chapters/ch.tex", "chapters/one/ch.tex", caseInsensitive: fold),
                           ["main.tex": "chapters/one/ch", "chapters/ch.tex": "../../main ../../figs/plot"])
            XCTAssertEqual(plan("\\includegraphics{plot}", ["chapters/plot.pdf"], "chapters", "text", isDirectory: true, caseInsensitive: fold), ["main.tex": "text/ch"])
        }
        // Names from the main source still work, unless the chapter's folder has the file.
        XCTAssertEqual(plan("\\includegraphics{figs/plot}", ["figs/plot.pdf"], "figs/plot.pdf", "figs/new.pdf"), ["chapters/ch.tex": "figs/new"])
        XCTAssertEqual(plan("\\includegraphics{plot}", ["plot.pdf", "chapters/plot.pdf"], "plot.pdf", "new.pdf"), [:])
        // subfiles reads `\bibliography` and `\graphicspath` from the chapter's folder.
        XCTAssertEqual(plan("\\bibliography{refs}", ["chapters/refs.bib", "refs.bib"], "chapters/refs.bib", "chapters/new.bib"), ["chapters/ch.tex": "new"])
        XCTAssertEqual(plan("\\bibliography{refs}", ["chapters/refs.bib", "refs.bib"], "refs.bib", "new.bib"), [:])
        let own = "\\graphicspath{{../figs/}}\\includegraphics{plot}"
        XCTAssertEqual(plan(own, ["figs/plot.pdf"], "figs/plot.pdf", "figs/new.pdf"), ["chapters/ch.tex": "new"])
        XCTAssertEqual(plan(own, ["figs/plot.pdf"], "figs", "images", isDirectory: true), ["chapters/ch.tex": "../images/"])
        XCTAssertEqual(plan("\\includegraphics{plot}", ["figs/plot.pdf"], "figs/plot.pdf", "figs/new.pdf", preamble: "\\graphicspath{{figs/}}\n"), ["chapters/ch.tex": "new"])
    }

    /// R18M-10: a subfile names its own subfiles from its folder, and papers that share one must agree.
    func testReferenceUpdaterFollowsNestedAndSharedSubfiles() {
        func plan(_ files: [String: String], _ from: String, _ to: String) -> (updates: [String: String], notice: String?) {
            let plan = TeXReferencePlan(files: files, moves: [(from, to, false)], existingPaths: Set(files.keys),
                                        buildRootDirectory: "", buildSourcePath: "main.tex")
            return (Dictionary(uniqueKeysWithValues: plan.updates.map { ($0.fileRelativePath, $0.updatedText) }), plan.unwritableNotice)
        }
        let main = "\\documentclass{article}\n\\begin{document}\n\\subfile{chapters/ch}\n\\end{document}\n"
        let nested = ["main.tex": main, "chapters/ch.tex": "\\subfile{sections/one}\n", "chapters/sections/one.tex": "\\input{data}\n", "chapters/sections/data.tex": ""]
        XCTAssertEqual(plan(nested, "chapters/sections/data.tex", "chapters/sections/new.tex").updates, ["chapters/sections/one.tex": "\\input{new}\n"])
        XCTAssertEqual(plan(nested, "chapters/sections/one.tex", "chapters/two.tex").updates,
                       ["chapters/ch.tex": "\\subfile{two}\n", "chapters/sections/one.tex": "\\input{sections/data}\n"])

        // One paper reads the chapter with `\subfile`, the other with `\input`: they need different names.
        let shared = ["main.tex": main, "other.tex": main.replacingOccurrences(of: "subfile", with: "input"),
                      "chapters/ch.tex": "\\input{part}\n", "chapters/part.tex": "", "part.tex": ""]
        let disputed = plan(shared, "chapters/part.tex", "chapters/new.tex")
        XCTAssertEqual(disputed.updates, [:])
        XCTAssertEqual(disputed.notice?.hasPrefix("Check the references in chapters/ch.tex. The papers"), true)

        // Many chapters that read the same files: each folder is another way to them.
        var book = ["main.tex": "\\documentclass{article}\n\\begin{document}\n" + (0..<80).map { "\\subfile{c\($0)/text}\n" }.joined() + "\\end{document}\n"]
        for index in 0..<80 { book["c\(index)/text.tex"] = "\\input{../shared/a}\\input{../shared/b}\n" }
        book["shared/a.tex"] = "\\input{../shared/b}\n"
        book["shared/b.tex"] = ""
        let renamed = plan(book, "shared/b.tex", "shared/new.tex")
        XCTAssertEqual(renamed.updates.count, 81)
        XCTAssertEqual(renamed.updates["shared/a.tex"], "\\input{../shared/new}\n")
        XCTAssertNil(renamed.notice)
    }

    /// R18M-10: an import with a macro or `#1` in its path is not evaluated; what it may read is named instead.
    func testReferenceUpdaterReportsImportsWithMacrosInTheirPath() {
        func plan(_ files: [String: String], _ from: String, _ to: String, isDirectory: Bool = false) -> (updates: [String: String], notice: String?) {
            let plan = TeXReferencePlan(files: files, moves: [(from, to, isDirectory)], existingPaths: Set(files.keys).union([from]),
                                        buildRootDirectory: "", buildSourcePath: "main.tex")
            return (Dictionary(uniqueKeysWithValues: plan.updates.map { ($0.fileRelativePath, $0.updatedText) }), plan.unwritableNotice)
        }
        func project(_ definition: String, _ chapter: String) -> [String: String] {
            ["main.tex": "\\documentclass{article}\n\(definition)\n\\begin{document}\n\\chap{intro}\n\\input{plain}\n\\end{document}\n",
             "chapters/intro/text.tex": chapter, "plain.tex": "\\input{figs/a}\n", "figs/a.tex": "", "notes.tex": "\\input{b}\n"]
        }
        let definitions = ["\\newcommand{\\chap}[1]{\\subimport{chapters/#1/}{text}}", "\\newcommand{\\chap}[1]{\\import{./chapters/#1}{text.tex}}",
                           "\\newcommand{\\chap}[1]{\\subfile{chapters/#1/text}}", "\\newcommand{\\chap}[1]{\\import{\\folder/#1/}{text}}",
                           "\\newcommand{\\chap}[1]{\\import{#1/}{text}}"]
        for definition in definitions {
            let figure = plan(project(definition, "\\includegraphics{plot}\n"), "chapters/intro/plot.pdf", "chapters/intro/new.pdf")
            XCTAssertEqual(figure.updates, [:], definition)
            XCTAssertEqual(figure.notice?.hasPrefix("Check the references in chapters/intro/text.tex. An \\import or \\subfile"), true, definition)
            // The import itself no longer finds a chapter that moved.
            let chapter = plan(project(definition, ""), "chapters/intro/text.tex", "chapters/start/text.tex")
            XCTAssertEqual(chapter.notice?.contains("Check the references in main.tex. An \\import or \\subfile"), true, definition)
            // A name both folders agree on is changed; files the import does not read say nothing.
            let fromMain = plan(project(definition, "\\input{figs/a}\n"), "figs/a.tex", "figs/new.tex")
            XCTAssertEqual(fromMain.updates, ["plain.tex": "\\input{figs/new}\n", "chapters/intro/text.tex": "\\input{figs/new}\n"], definition)
            XCTAssertNil(fromMain.notice, definition)
            XCTAssertNil(plan(project(definition, "\\includegraphics{plot}\n"), "chapters/intro/unused.pdf", "chapters/intro/new.pdf").notice, definition)
            XCTAssertNil(plan(project(definition, ""), "notes.tex", "ideas.tex").notice, definition)
        }
        // A chapter that a written import reads is changed for that one, and named.
        let both = ["main.tex": "\\documentclass{article}\n\\newcommand{\\chap}[1]{\\import{ch/}{#1}}\n\\begin{document}\n\\import{ch/}{methods/body}\n\\end{document}\n",
                    "ch/methods/body.tex": "\\includegraphics{figs/plot}\n"]
        let traced = plan(both, "ch/figs/plot.pdf", "ch/figs/new.pdf")
        XCTAssertEqual(traced.updates, ["ch/methods/body.tex": "\\includegraphics{figs/new}\n"])
        XCTAssertEqual(traced.notice?.hasPrefix("Check the references in ch/methods/body.tex."), true)
        // `{#1}{#2}` fits every file, so one that the main source reads itself is not suspected.
        let open = project("\\newcommand{\\chap}[2]{\\subimport{#1/}{#2}}", "")
        let plain = plan(open, "plain.tex", "text.tex")
        XCTAssertEqual(plain.updates.keys.sorted(), ["main.tex"])
        XCTAssertNil(plain.notice)
    }

    /// R18M-10: `\InputIfFileExists` in a subfile passes the chapter's folder on, as `\input` does.
    func testReferenceUpdaterFollowsInputIfFileExists() {
        let files = ["main.tex": "\\documentclass{article}\n\\begin{document}\n\\subfile{chapters/ch}\n\\end{document}\n",
                     "chapters/ch.tex": "\\InputIfFileExists{part}{}{}\n", "chapters/part.tex": "\\input{detail}\n", "chapters/detail.tex": ""]
        let plan = TeXReferencePlan(files: files, moves: [("chapters/detail.tex", "chapters/new.tex", false)], existingPaths: Set(files.keys),
                                    buildRootDirectory: "", buildSourcePath: "main.tex")
        XCTAssertEqual(plan.updates.map(\.updatedText), ["\\input{new}\n"])
        XCTAssertNil(plan.unwritableNotice)
    }

    /// R17M-08: notes that import their prerequisites reach the first ones along 3^14 paths; the walk still ends.
    func testReferenceUpdaterPlansNotesThatImportSharedNotes() {
        var files = ["main.tex": "\\documentclass{article}\n\\begin{document}\n\\import{n15a/}{note}\n\\end{document}\n"]
        for layer in 1...15 {
            for name in ["a", "b", "c"] {
                files["n\(layer)\(name)/note.tex"] = layer == 1 ? "\\includegraphics{fig\(name)}\n"
                    : ["a", "b", "c"].map { "\\subimport{../n\(layer - 1)\($0)/}{note}\n" }.joined()
            }
        }
        let plan = TeXReferencePlan(files: files, moves: [("n1a/figa.pdf", "n1a/plot.pdf", false)],
                                    existingPaths: Set(files.keys).union(["n1a/figa.pdf"]),
                                    buildRootDirectory: "", buildSourcePath: "main.tex")
        XCTAssertEqual(plan.updates.map(\.updatedText), ["\\includegraphics{plot}\n"])
        XCTAssertNil(plan.unwritableNotice)
    }

    /// R17M-09: LaTeX's own verbatim prints `\end {verbatim}` and what follows it.
    func testReferenceUpdaterLeavesAPrintedSpacedEndAlone() {
        func source(_ last: String) -> String {
            "\\documentclass{article}\n\\begin{document}\n\\begin{verbatim}\n\\end {verbatim}\n\\input{body}\n\\end{verbatim}\n\(last)\n\\end{document}\n"
        }
        let files = ["main.tex": source("\\input{body}"), "body.tex": ""]
        let plan = TeXReferencePlan(files: files, moves: [("body.tex", "new.tex", false)], existingPaths: Set(files.keys),
                                    buildRootDirectory: "", buildSourcePath: "main.tex")
        XCTAssertEqual(plan.updates.map(\.updatedText), [source("\\input{new}")])
    }

    /// R16M-12: `\end {verbatim}` ends the environment for the include walk and for the edits, while
    /// listings prints it.
    func testReferenceUpdaterEndsVerbatimAtASpacedEnd() {
        for (env, end, expected) in [
            ("verbatim", "\\end {verbatim}", "\\input{new}"),
            ("lstlisting", "\\end {lstlisting}\n\\input{body}\n\\end{lstlisting}", "\\input{new}"),
        ] {
            func source(_ last: String) -> String {
                "\\documentclass{article}\n\\begin{document}\n\\begin{\(env)}\n\\input{body}\n\(end)\n\(last)\n\\end{document}\n"
            }
            let files = ["main.tex": source("\\input{body}"), "body.tex": "\\input{inner}\n", "inner.tex": "Text\n"]
            func updates(_ from: String, _ to: String) -> [String] {
                TeXReferencePlan(files: files, moves: [(from, to, false)], existingPaths: Set(files.keys),
                                 buildRootDirectory: "", buildSourcePath: "main.tex").updates.map(\.updatedText)
            }
            XCTAssertEqual(updates("body.tex", "new.tex"), [source(expected)], env)
            XCTAssertEqual(updates("inner.tex", "new.tex"), ["\\input{new}\n"], env)
        }
    }

    /// A name read beside the main source may lead to the moved file itself from the import folder too.
    /// That is no other file taking the name, so the reference is updated without a notice.
    func testReferenceUpdaterMovesAFileThatTheImportFolderAlsoReaches() {
        for dir in ["paper/", ""] {
            let up = dir.isEmpty ? "" : "../"
            func main(_ body: String, _ preamble: String = "") -> String {
                "\\documentclass{article}\(preamble)\n\\begin{document}\n\(body)\n\\end{document}\n"
            }
            func check(_ files: [String: String], _ from: String, _ to: String, _ expected: [String: String], line: UInt = #line) {
                let plan = TeXReferencePlan(files: files, moves: [(from, to, false)], existingPaths: Set(files.keys),
                                            buildRootDirectory: WorkspacePathRules.parentDirectory(of: dir + "main.tex"),
                                            buildSourcePath: dir + "main.tex")
                XCTAssertEqual(Dictionary(uniqueKeysWithValues: plan.updates.map { ($0.fileRelativePath, $0.updatedText) }), expected, line: line)
                XCTAssertNil(plan.unwritableNotice, line: line)
            }
            let files = [dir + "main.tex": main("\\import{\(up)shared/}{ch}"), "shared/ch.tex": "\\input{detail}\n", dir + "detail.tex": ""]
            for folder in ["other", "shared"] {
                check(files, dir + "detail.tex", folder + "/new.tex", ["shared/ch.tex": "\\input{\(up)\(folder)/new}\n"])
            }
            // The main source moves beside the chapter, and the chapter beside the main source.
            check(files, dir + "main.tex", "shared/main.tex",
                  [dir + "main.tex": main("\\import{}{ch}"), "shared/ch.tex": "\\input{../\(dir)detail}\n"])
            check(files, "shared/ch.tex", dir + "ch.tex", [dir + "main.tex": main("\\import{}{ch}")])

            let figures = [dir + "main.tex": main("\\import{\(up)shared/}{ch}", "\\graphicspath{{\(up)figs/}}"),
                           "shared/ch.tex": "\\includegraphics{plot}\n", "figs/plot.pdf": ""]
            check(figures, "figs/plot.pdf", "other/plot.pdf", ["shared/ch.tex": "\\includegraphics{../other/plot}\n"])
        }
    }

    /// R19M-10, 12, 13, 14, 15, 16, 17, 18, 37, 38: Round-19 rename/move regressions.
    func testR19RenameMoveRegressions() {
        // R19M-10: preamble file holding `\documentclass` without `\begin{document}` inherits main's root.
        let preambleFiles = [
            "main.tex": "\\input{setup/preamble}\n\\begin{document}\nHi\n\\end{document}\n",
            "setup/preamble.tex": "\\documentclass{article}\n\\usepackage{setup/mine}\n\\input{setup/macros}\n\\graphicspath{{figs/}}\n",
            "setup/macros.tex": "\\newcommand{\\x}{1}\n",
            "setup/mine.sty": "",
        ]
        let p10 = TeXReferencePlan(
            files: preambleFiles,
            moves: [("setup/macros.tex", "setup/commands.tex", false)],
            existingPaths: Set(preambleFiles.keys).union(["figs/logo.pdf"]),
            buildRootDirectory: "", buildSourcePath: "main.tex"
        )
        XCTAssertTrue(p10.updates.contains { $0.fileRelativePath == "setup/preamble.tex" && $0.updatedText.contains("\\input{setup/commands}") })

        // R19M-12 & R19M-13: post-move active `\graphicspath` verification & shadowed figure detection.
        let p12 = TeXReferencePlan(
            files: ["main.tex": "\\documentclass{article}\n\\usepackage{graphicx}\n\\begin{document}\n\\includegraphics{graph}\n\\graphicspath{{figs/}}\n\\includegraphics{plot}\n\\end{document}\n"],
            moves: [("graph.pdf", "figs/graph.pdf", false)],
            existingPaths: ["main.tex", "graph.pdf", "figs/plot.pdf"],
            buildRootDirectory: "", buildSourcePath: "main.tex"
        )
        XCTAssertTrue(p12.updates.contains { $0.updatedText.contains("\\includegraphics{figs/graph}") })

        let p13 = TeXReferencePlan(
            files: ["main.tex": "\\documentclass{article}\n\\usepackage{graphicx}\n\\graphicspath{{figs/}}\n\\begin{document}\n\\includegraphics{plot}\n\\end{document}\n"],
            moves: [("old/plot.pdf", "plot.pdf", false)],
            existingPaths: ["main.tex", "figs/plot.pdf", "old/plot.pdf"],
            buildRootDirectory: "", buildSourcePath: "main.tex"
        )
        XCTAssertTrue(p13.updates.contains { $0.updatedText.contains("\\includegraphics{figs/plot}") })

        // R19M-14: `\import` lookup order (import dir -> import+`\graphicspath` -> `\graphicspath` -> main dir).
        let p14 = TeXReferencePlan(
            files: [
                "main.tex": "\\documentclass{article}\n\\usepackage{graphicx,import}\n\\graphicspath{{figs/}}\n\\begin{document}\n\\import{ch/}{one}\n\\end{document}\n",
                "ch/one.tex": "\\includegraphics{plot}\n",
            ],
            moves: [("plot.pdf", "plot-old.pdf", false)],
            existingPaths: ["main.tex", "ch/one.tex", "figs/plot.pdf", "plot.pdf"],
            buildRootDirectory: "", buildSourcePath: "main.tex"
        )
        XCTAssertTrue(p14.updates.isEmpty)
        XCTAssertNil(p14.unwritableNotice)

        // R19M-14 case 2 (BLOCK-1): moving an imported chapter out of `ch/` that holds `ch/figs/plot.pdf`
        // preserves `ch/figs/plot.pdf` instead of silently switching to root `figs/plot.pdf`.
        let p14Move = TeXReferencePlan(
            files: [
                "main.tex": "\\documentclass{article}\n\\usepackage{graphicx,import}\n\\graphicspath{{figs/}}\n\\begin{document}\n\\import{ch/}{one}\n\\end{document}\n",
                "ch/one.tex": "Chapter \\includegraphics{plot}\n",
            ],
            moves: [("ch/one.tex", "parts/one.tex", false)],
            existingPaths: ["main.tex", "ch/one.tex", "ch/figs/plot.pdf", "figs/plot.pdf"],
            buildRootDirectory: "", buildSourcePath: "main.tex"
        )
        XCTAssertTrue(p14Move.updates.contains { $0.fileRelativePath == "ch/one.tex" && $0.updatedText.contains("\\includegraphics{ch/figs/plot}") })
        XCTAssertNil(p14Move.unwritableNotice)

        // R19M-15: shadowed `\graphicspath` rename rewrites to direct path `figs/new`; truly unrewritable rename emits notice.
        let p15 = TeXReferencePlan(
            files: ["main.tex": "\\documentclass{article}\n\\usepackage{graphicx}\n\\graphicspath{{figs/}}\n\\begin{document}\n\\includegraphics{old}\n\\end{document}\n"],
            moves: [("figs/old.pdf", "figs/new.pdf", false)],
            existingPaths: ["main.tex", "figs/old.pdf", "new.pdf"],
            buildRootDirectory: "", buildSourcePath: "main.tex"
        )
        XCTAssertTrue(p15.updates.contains { $0.updatedText.contains("\\includegraphics{figs/new}") })
        let p15Unwritable = TeXReferencePlan(
            files: ["main.tex": "\\documentclass{article}\n\\usepackage{graphicx}\n\\graphicspath{{figs/}}\n\\begin{document}\n\\includegraphics{old}\n\\end{document}\n"],
            moves: [("figs/old.pdf", "figs/bad%name.pdf", false)],
            existingPaths: ["main.tex", "figs/old.pdf"],
            buildRootDirectory: "", buildSourcePath: "main.tex"
        )
        XCTAssertTrue(p15Unwritable.updates.isEmpty)
        XCTAssertNotNil(p15Unwritable.unwritableNotice)

        // R19M-16: `\documentclass[../main.tex]{subfiles}` rewrites main path and warns on unsafe option chars.
        let p16 = TeXReferencePlan(
            files: [
                "main.tex": "\\documentclass{article}\n\\usepackage{subfiles}\n\\begin{document}\n\\subfile{chapters/one}\n\\end{document}\n",
                "chapters/one.tex": "\\documentclass[../main.tex]{subfiles}\n\\begin{document}\nHi\n\\end{document}\n",
            ],
            moves: [("main.tex", "thesis.tex", false)],
            existingPaths: ["main.tex", "chapters/one.tex"],
            buildRootDirectory: "", buildSourcePath: "main.tex"
        )
        XCTAssertTrue(p16.updates.contains { $0.fileRelativePath == "chapters/one.tex" && $0.updatedText.contains("\\documentclass[../thesis.tex]{subfiles}") })
        let p16Unsafe = TeXReferencePlan(
            files: [
                "main.tex": "\\documentclass{article}\n\\usepackage{subfiles}\n\\begin{document}\n\\subfile{chapters/one}\n\\end{document}\n",
                "chapters/one.tex": "\\documentclass[../main.tex]{subfiles}\n\\begin{document}\nHi\n\\end{document}\n",
            ],
            moves: [("main.tex", "my thesis.tex", false)],
            existingPaths: ["main.tex", "chapters/one.tex"],
            buildRootDirectory: "", buildSourcePath: "main.tex"
        )
        XCTAssertNotNil(p16Unsafe.unwritableNotice)

        // R19M-17: rewritten `\include{../...}` emits dedicated notice.
        let p17 = TeXReferencePlan(
            files: [
                "main.tex": "\\documentclass{article}\n\\begin{document}\n\\include{chapters/two}\n\\end{document}\n",
                "chapters/two.tex": "Two\n",
            ],
            moves: [("main.tex", "paper/main.tex", false)],
            existingPaths: ["main.tex", "chapters/two.tex"],
            buildRootDirectory: "", buildSourcePath: "main.tex"
        )
        XCTAssertEqual(p17.outsideIncludes, ["paper/main.tex"])
        XCTAssertNotNil(p17.unwritableNotice)

        // R19M-18: newly supported commands.
        let p18 = TeXReferencePlan(
            files: [
                "main.tex": "\\documentclass{article}\n\\RequirePackageWithOptions{mypkg}\n\\begin{document}\n"
                    + "\\BVerbatimInput{code/a.txt}\n\\LVerbatimInput{code/a.txt}\n"
                    + "\\begin{overpic}[width=2cm]{figs/plot}\\end{overpic}\n"
                    + "\\DTLloaddb{d}{data/t.csv}\n"
                    + "\\tcbinputlisting{listing file=code/ex.tex, listing only}\n"
                    + "\\csvloop{file=data/t.csv, command=\\name}\n"
                    + "\\subfileinclude{chapters/one}\n"
                    + "\\externaldocument{supp}\n\\end{document}\n",
                "chapters/one.tex": "\\documentclass[../main]{subfiles}\n\\begin{document}Hi\\end{document}\n",
                "supp.tex": "",
            ],
            moves: [
                ("mypkg.sty", "ourpkg.sty", false),
                ("code", "src", true),
                ("figs", "images", true),
                ("data", "tables", true),
                ("chapters/one.tex", "chapters/two.tex", false),
                ("supp.tex", "appendix.tex", false),
            ],
            existingPaths: ["main.tex", "mypkg.sty", "code/a.txt", "code/ex.tex", "figs/plot.pdf", "data/t.csv", "chapters/one.tex", "supp.tex"],
            buildRootDirectory: "", buildSourcePath: "main.tex"
        )
        let main18 = p18.updates.first { $0.fileRelativePath == "main.tex" }?.updatedText ?? ""
        XCTAssertTrue(main18.contains("\\RequirePackageWithOptions{ourpkg}"))
        XCTAssertTrue(main18.contains("\\BVerbatimInput{src/a.txt}"))
        XCTAssertTrue(main18.contains("\\LVerbatimInput{src/a.txt}"))
        XCTAssertTrue(main18.contains("\\begin{overpic}[width=2cm]{images/plot}"))
        XCTAssertTrue(main18.contains("\\DTLloaddb{d}{tables/t.csv}"))
        XCTAssertTrue(main18.contains("\\tcbinputlisting{listing file=src/ex.tex, listing only}"))
        XCTAssertTrue(main18.contains("\\csvloop{file=tables/t.csv, command=\\name}"))
        XCTAssertTrue(main18.contains("\\subfileinclude{chapters/two}"))
        XCTAssertTrue(main18.contains("\\externaldocument{appendix}"))

        // R19M-37: unresolved `\input@path` include sharing basename with moved file emits notice.
        let p37 = TeXReferencePlan(
            files: [
                "main.tex": "\\documentclass{article}\n\\def\\input@path{{chapters/}}\n\\begin{document}\n\\input{one}\n\\end{document}\n",
                "chapters/one.tex": "\\input{near}\n",
                "chapters/near.tex": "Near\n",
            ],
            moves: [("chapters/near.tex", "chapters/next.tex", false)],
            existingPaths: ["main.tex", "chapters/one.tex", "chapters/near.tex"],
            buildRootDirectory: "", buildSourcePath: "main.tex"
        )
        XCTAssertNotNil(p37.unwritableNotice)

        // R19M-38: unreadable non-UTF-8 files are surfaced in notice.
        let p38 = TeXReferencePlan(
            files: ["main.tex": "\\documentclass{article}\n\\begin{document}\nHi\n\\end{document}\n"],
            moves: [("figs", "images", true)],
            existingPaths: ["main.tex", "figs/plot.pdf"],
            buildRootDirectory: "", buildSourcePath: "main.tex",
            unreadable: ["latin1.tex"]
        )
        XCTAssertTrue(p38.unwritableNotice?.contains("latin1.tex") == true)
    }

    /// R20D-13: TeX reads what a class names from the paper's folder, wherever the class is.
    func testReferenceUpdaterNeverTakesAClassForAPaper() {
        func edits(_ files: [String: String], _ from: String, _ to: String, main: String = "main.tex") -> [String: [String]] {
            let plan = TeXReferencePlan(
                files: files, moves: [(from, to, false)], existingPaths: Set(files.keys).union(["logo.png", "b/logo.png"]),
                buildRootDirectory: WorkspacePathRules.parentDirectory(of: main), buildSourcePath: main
            )
            return Dictionary(uniqueKeysWithValues: plan.updates.map { ($0.fileRelativePath, $0.edits.map(\.newTarget)) })
        }
        let paper = "\\documentclass{local}\n\\begin{document}\nText.\n\\end{document}\n"
        let logo = "\\RequirePackage{graphicx}\\AtBeginDocument{\\includegraphics{logo}}\n"
        for text in ["\\ProvidesClass{local}\\def\\x{Put \\begin{document} after the title}\n",
                     "\\NeedsTeXFormat{LaTeX2e}\\def\\x{Write \\documentclass{name} and \\begin{document}}\n"] {
            XCTAssertEqual(edits(["main.tex": paper, "local.cls": text + logo], "local.cls", "sty/local.cls"), ["main.tex": ["sty/local"]], text)
            // Its figure is found from the paper, so moving the figure still updates the class.
            XCTAssertEqual(edits(["main.tex": paper, "local.cls": text + logo], "logo.png", "img/logo.png"), ["local.cls": ["img/logo"]], text)
            // The class of a paper that is not the build target.
            XCTAssertEqual(edits(["a/main.tex": "", "b/main.tex": paper, "b/local.cls": text + logo], "b/local.cls", "b/sty/local.cls", main: "a/main.tex"), ["b/main.tex": ["sty/local"]], text)
        }
        XCTAssertEqual(edits(["main.tex": "\\input{style}" + paper, "style.tex": "\\ProvidesPackage{style}\\def\\x{\\begin{document}}\n" + logo],
                             "style.tex", "sty/style.tex"), ["main.tex": ["sty/style"]])

        // These are papers of their own: their figures are looked for from their own folder.
        for text in ["\\NeedsTeXFormat{LaTeX2e}\n\\documentclass{article}\n\\begin{document}\n",
                     "\\NeedsTeXFormat{LaTeX2e}\n\\input{preamble}\n\\begin{document}\n",
                     "\\begin{filecontents}{own.cls}\n\\ProvidesClass{own}\n\\end{filecontents}\n\\input{preamble}\n\\begin{document}\n"] {
            XCTAssertEqual(edits(["main.tex": paper, "talk.tex": text + "\\includegraphics{logo}\n\\end{document}\n"], "talk.tex", "talks/talk.tex"),
                           ["talk.tex": ["../logo"]], text)
        }
    }

    /// R20D-14: `\plotone` is no command the update knows, so the rename has to say where the old name stays.
    func testRenameNoticeNamesAPictureOfAnUnknownCommand() {
        let plan = TeXReferencePlan(
            files: ["main.tex": "\\documentclass{aastex}\n\\begin{document}\n\\plotone{img/a.png}\n\\end{document}\n"],
            moves: [("img/a.png", "pictures/a.png", false)], existingPaths: ["main.tex", "img/a.png"],
            buildRootDirectory: "", buildSourcePath: "main.tex"
        )
        XCTAssertEqual(plan.updates, [])
        XCTAssertEqual(plan.unwritableNotice?.contains("main.tex (line 3)"), true)
    }

    /// The lines that keep an old name after moves of a paper with `body` on line 4, as `file:line`.
    private func stillNaming(
        _ body: String, preamble: String = "", _ moves: [(String, String, Bool)], existing: Set<String> = ["img/a.png", "img/b.png"],
        files: [String: String] = [:], other: [String: String] = [:], caseInsensitive: Bool = false
    ) -> [String] {
        let main = "\\documentclass{article}\n\(preamble)\n\\begin{document}\n\(body)\n\\end{document}\n"
        let files = files.merging(["main.tex": main]) { $1 }
        return TeXReferencePlan(
            files: files, moves: moves.map { ($0.0, $0.1, $0.2) }, existingPaths: existing.union(files.keys).union(other.keys),
            buildRootDirectory: "", buildSourcePath: "main.tex", caseInsensitive: caseInsensitive, otherTexts: other
        ).stillNaming.flatMap { place in place.lines.map { "\(place.file):\($0)" } }
    }

    /// A name that no edit reaches is listed, not changed.
    func testReferencePlanListsNamesOfUnknownCommands() {
        let rename = [("img/a.png", "pictures/a.png", false)], folder = [("img", "pictures", true)]
        for body in ["\\plotone{img/a.png}", "\\plotone{img/a}", "\\plottwo{img/a}{img/b}", "\\epsfbox{./img/a.png}", "\\epsfbox img/a.png",
                     "\\pgfimage[width=2cm]{img/a}", "\\psfig{file=img/a.png,width=2cm}", "\\mbox{\\fig{0.5}{img/a.png}}", "\\fig[img/a.png]",
                     "\\plotone{\"img/a.png\"}"] {
            XCTAssertEqual(stillNaming(body, rename), ["main.tex:4"], body)
            XCTAssertEqual(stillNaming(body, folder), ["main.tex:4"], body)
        }
        // A name without its folder: a `\graphicspath` entry, an own macro, a name on the top level.
        XCTAssertEqual(stillNaming("\\plotone{a}", preamble: "\\graphicspath{{img/}}", rename), ["main.tex:4"])
        XCTAssertEqual(stillNaming("\\fig{a}", preamble: "\\newcommand{\\fig}[1]{\\includegraphics{img/#1}}", rename), ["main.tex:4"])
        XCTAssertEqual(stillNaming("\\fig{a}", preamble: "\\def\\fig#1{\\plotone{img/#1}}", rename), ["main.tex:4"])
        XCTAssertEqual(stillNaming("\\fig{a}", preamble: "\\def\\fig#1{\\big{#1}}\\def\\big#1{\\plotone{img/#1}}", rename), ["main.tex:4"])
        XCTAssertEqual(stillNaming("\\fig{a.png}", preamble: "\\newcommand{\\fig}[1]{\\includegraphics{img/#1}}", rename, existing: ["img/a.png", "a.png"]), ["main.tex:4"])
        XCTAssertEqual(stillNaming("\\plotone{f1}", [("f1.eps", "f2.eps", false)], existing: ["f1.eps"]), ["main.tex:4"])
        // A folder kept in a macro, or completed by one.
        XCTAssertEqual(stillNaming("\\includegraphics{\\figs/a.png}", preamble: "\\newcommand\\figs{img}", rename), ["main.tex:4"])
        XCTAssertEqual(stillNaming("\\includegraphics{\\figs a}", preamble: "\\newcommand{\\figs}{img/}", rename), ["main.tex:4"])
        XCTAssertEqual(stillNaming("\\includegraphics{\\figs/a.png}", preamble: "\\newcommand\\figs{img}", folder), ["main.tex:2"])
        XCTAssertEqual(stillNaming("\\fig{a}", preamble: "\\newcommand{\\fig}[1]{\\includegraphics{img/#1}}", folder), ["main.tex:2"])
        XCTAssertEqual(stillNaming("\\includegraphics{img/fig-\\n.png}", [("img/fig-1.png", "img/x.png", false)], existing: ["img/fig-1.png"]), ["main.tex:4"])
        // A name with a space in it.
        XCTAssertEqual(stillNaming("\\plotone{img/my fig.png}", [("img/my fig.png", "img/new.png", false)], existing: ["img/my fig.png"]), ["main.tex:4"])
        XCTAssertEqual(stillNaming("\\includegraphics{\\figs/my fig}", [("img/my fig.png", "img/new.png", false)], existing: ["img/my fig.png"]), ["main.tex:4"])
        XCTAssertEqual(stillNaming("\\plotone{caf\u{E9}.png}", [("cafe\u{301}.png", "bar.png", false)], existing: ["cafe\u{301}.png"]), ["main.tex:4"])

        // Files that no update edits, in the folder of their figure or read from the paper's.
        XCTAssertEqual(stillNaming("\\input{img/a.pdf_tex}", [("img/a.pdf", "img/b.pdf", false)], existing: ["img/a.pdf"],
                                   other: ["img/a.pdf_tex": "%% a.pdf\n\\put(0,0){\\includegraphics[page=1]{a.pdf}}\n"]), ["img/a.pdf_tex:2"])
        XCTAssertEqual(stillNaming("", rename, other: ["own.clo": "\\def\\logo{\\includegraphics{img/a}}\n"]), ["own.clo:1"])
        // The paper finds the figure through `\graphicspath`, not beside the .pdf_tex that moves with it.
        let both = [("img/p.pdf", "figs/p.pdf", false), ("img/p.pdf_tex", "figs/p.pdf_tex", false)]
        let drawing = ["img/p.pdf_tex": "{\\includegraphics[page=1]{p.pdf}}\n"]
        XCTAssertEqual(stillNaming("\\input{img/p.pdf_tex}", preamble: "\\graphicspath{{img/}}", both, existing: ["img/p.pdf"], other: drawing), ["figs/p.pdf_tex:1"])
        XCTAssertEqual(stillNaming("\\input{img/p.pdf_tex}", preamble: "\\graphicspath{{img/}{figs/}}", both, existing: ["img/p.pdf"], other: drawing), [])
        XCTAssertEqual(stillNaming("\\input{img/p.pdf_tex}", preamble: "\\graphicspath{{img/}}", [("img", "figs", true)], existing: ["img/p.pdf"], other: drawing), [])
        XCTAssertEqual(stillNaming("\\import{img/}{p.pdf_tex}", both, existing: ["img/p.pdf"], other: drawing), [])
        // Several files at once, each by its own name.
        XCTAssertEqual(stillNaming("\\plotone{img/a}\n\\plotone{img/b}\n\\plotone{img/c}",
                                   [("img/a.png", "x.png", false), ("img/b.png", "img/y.png", false)], existing: ["img/a.png", "img/b.png", "img/c.png"]),
                       ["main.tex:4", "main.tex:5"])
    }

    func testReferencePlanListsNoOtherNames() {
        let rename = [("img/a.png", "pictures/a.png", false)], folder = [("img", "pictures", true)]
        for body in ["\\plotone{bigimg/a.png}", "\\plotone{img/a.pngx}", "\\plotone{img/aa.png}", "\\plotone{img/a-b}", "\\plotone{img/b.png}",
                     "\\plotone{https://example.org/img/a.png}",
                     "% \\plotone{img/a.png}", "\\verb|img/a.png|", "\\begin{verbatim}\nimg/a.png\n\\end{verbatim}",
                     "\\includegraphics{img/a.png}", "\\begin{overpic}{img/a.png}\\end{overpic}",
                     "A word a, $\\mathbf{a}/\\hat{a}$, \\textbf{a}, \\section{a}, \\label{img/a}, \\ref{img/a}, $\\alpha/a$."] {
            XCTAssertEqual(stillNaming(body, rename), [], body)
        }
        XCTAssertEqual(stillNaming("\\pic{see a here}{img/b}", preamble: "\\newcommand{\\pic}[2]{#1 \\includegraphics{#2}}", rename), [])
        // The name still finds the file: a folder that `\graphicspath` lists too, a folder whose entry the
        // update changes, a rename of the case alone where the volume folds it, a file moved with its reader.
        XCTAssertEqual(stillNaming("\\plotone{a.png}", preamble: "\\graphicspath{{img/}{pictures/}}", rename), [])
        XCTAssertEqual(stillNaming("\\plotone{a.png}", preamble: "\\graphicspath{{img/}}", folder), [])
        XCTAssertEqual(stillNaming("\\plotone{img/a.png}", [("img/a.png", "img/A.png", false)], caseInsensitive: true), [])
        XCTAssertEqual(stillNaming("\\plotone{img/a.png}", [("img/a.png", "img/A.png", false)]), ["main.tex:4"])
        XCTAssertEqual(stillNaming("\\import{img/}{a.pdf_tex}", folder, existing: ["img/a.pdf"],
                                   other: ["img/a.pdf_tex": "\\includegraphics{a.pdf}"]), [])
        XCTAssertEqual(stillNaming("", [("b/img/a.png", "b/x.png", false)], existing: ["a/img/a.png", "b/img/a.png"],
                                   other: ["a/own.clo": "\\includegraphics{img/a}"]), [])
        // The name is another file's.
        XCTAssertEqual(stillNaming("\\plotone{a.png}", rename, existing: ["img/a.png", "a.png"]), [])
        // A moved file nothing names.
        XCTAssertEqual(stillNaming("Text.", rename), [])
    }

    /// R21D-07: no figure moves, but each name in the main file now starts from another folder.
    func testMovedMainFileListsTheNamesItLeft() {
        let main = [("main.tex", "src/main.tex", false)], files: Set = ["img/a.png", "img/b.png", "top.png", "data/run.csv"]
        for body in ["\\plotone{img/a.png}", "\\plotone{img/a}", "\\plotone{top}", "\\plottwo{img/x}{img/a}", "\\psfig{file=img/a.png,width=2cm}", "\\epsfbox{./img/a.png}",
                     "\\epsfbox img/a.png", "\\FigureFile(80mm,50mm){img/a.png}", "\\mbox{\\fig{0.5}{img/a.png}}", "\\special{psfile=img/a.png hscale=50}", "\\load{data/run.csv}",
                     "\\includegraphics{img/fig-\\n}"] {
            XCTAssertEqual(stillNaming(body, main, existing: files), ["src/main.tex:4"], body)
        }
        // A command or a folder of the paper: only where it names the folder.
        XCTAssertEqual(stillNaming("\\get{part}", preamble: "\\newcommand{\\get}[1]{\\input{#1}}", main, files: ["part.tex": ""]), ["src/main.tex:4"])
        for preamble in ["\\newcommand{\\fig}[1]{\\includegraphics{img/#1}}", "\\newcommand{\\figs}{img}", "\\def\\figs{img/}", "\\newcommand\\figs{./img}"] {
            XCTAssertEqual(stillNaming("\\fig{a}\\includegraphics{\\figs/a.png}", preamble: preamble, main), ["src/main.tex:2"], preamble)
        }
        XCTAssertEqual(stillNaming("\\input{ch/one}", preamble: "\\def\\figs{img}", main, files: ["ch/one.tex": "\\includegraphics{{\\figs}/a}"]), ["src/main.tex:2"])
        // A chapter that stays, a file that no edit reaches, and a chapter that leaves its `\\import` folder.
        XCTAssertEqual(stillNaming("\\input{ch/one}", main, files: ["ch/one.tex": "\\plotone{img/a}\n"]), ["ch/one.tex:1"])
        XCTAssertEqual(stillNaming("", main, other: ["own.clo": "\\def\\logo{\\includegraphics{img/a}}\n"]), ["own.clo:1"])
        XCTAssertEqual(stillNaming("\\import{ch/}{one}", [("ch/one.tex", "parts/one.tex", false)], existing: ["ch/img/c.png"], files: ["ch/one.tex": "\\plotone{img/c}\n"]),
                       ["parts/one.tex:1"])
        // The macro prints another argument, or the same one too, and hands the name to a command as well.
        for macro in ["\\newcommand{\\panel}[2]{\\begin{overpic}{#1}\\put(5,5){\\textbf{#2}}\\end{overpic}}", "\\newcommand{\\panel}[2]{\\attachfile{#1}\\texttt{#1}}",
                      "\\def\\panel#1#2{\\special{psfile=#1}\\textit{#2}}", "\\newcommand{\\both}[2]{\\adjustimage{}{#1}\\emph{#2}}\\newcommand{\\panel}[2]{\\both{#1}{#2}}"] {
            XCTAssertEqual(stillNaming("\\panel{img/a.png}{(a)}", preamble: macro, main), ["src/main.tex:4"], macro)
        }
        // A file of another kind is not what the name read; the project's copy of a file that TeX may have too counts.
        XCTAssertEqual(stillNaming("\\plotone{top}", main, existing: files, files: ["src/top.tex": ""]), ["src/main.tex:4"])
        XCTAssertEqual(stillNaming("\\plotone{example-image}", main, existing: ["example-image.png"]), ["src/main.tex:4"])
        // These look in no `\\graphicspath`.
        for body in ["\\pgfimage[width=2cm]{img/a}", "\\pgfdeclareimage{logo}{img/a}", "\\epsfbox{img/a.png}", "\\epsffile{img/a.png}", "\\pgfimage{img/\\n}"] {
            XCTAssertEqual(stillNaming(body, preamble: "\\graphicspath{{./}}", main), ["src/main.tex:4"], body)
        }
        XCTAssertEqual(stillNaming("\\pic{img/a}", preamble: "\\graphicspath{{./}}\\newcommand{\\pic}[2][1cm]{\\pgfimage[width=#1]{#2}}", main), ["src/main.tex:4"])
        XCTAssertEqual(stillNaming("\\load{part.tex}\\plotone{top}", preamble: "\\graphicspath{{./}}", main, existing: files, files: ["part.tex": ""]), ["src/main.tex:4"])
    }

    func testMovedMainFileListsNoOtherNames() {
        let main = [("main.tex", "src/main.tex", false)], files: Set = ["img/a.png", "img/b.png", "top.png", "data/run.csv"]
        for body in ["\\includegraphics{img/a}", "\\plotone{img/missing.png}", "\\plotone{example-image-a}", "\\url{img/a.png}", "\\href{https://example.org/img/a.png}{a}",
                     "\\label{img/a}\\ref{img/a}\\cite{img/a}", "% \\plotone{img/a.png}", "\\verb|img/a.png|", "\\begin{verbatim}\nimg/a.png\n\\end{verbatim}",
                     "The script reads data/run.csv, top.png, and img/ here.", "\\begin{itemize}\\item data/run.csv has it.\\end{itemize}", "\\texttt{img/a.png} and \\emph{top.png}",
                     "\\footnote{Drawn from data/run.csv in img/.}", "$\\mathbf{a}/\\hat{b}$ \\section{top} \\textbf{img}"] {
            XCTAssertEqual(stillNaming(body, main, existing: files), [], body)
        }
        for macro in ["{\\texttt{#1}}", "{\\texttt{#1}\\index{#1}\\label{#1}}", "{\\mono{#1}}\\newcommand{\\mono}[1]{\\texttt{#1}}"] {
            XCTAssertEqual(stillNaming("\\code{img/a.png}", preamble: "\\newcommand{\\code}[1]" + macro, main), [], macro)
        }
        // A word that is a folder's name too, in a macro that starts no path.
        XCTAssertEqual(stillNaming("\\appendixname~A", preamble: "\\renewcommand{\\appendixname}{Appendix}", main, existing: ["Appendix/a.tex"]), [])
        // Still found: in a `\\graphicspath` folder, beside the renamed main file, or moved along with it.
        XCTAssertEqual(stillNaming("\\plotone{a}", preamble: "\\graphicspath{{img/}}", main), [])
        XCTAssertEqual(stillNaming("\\plotone{img/a}", [("main.tex", "paper.tex", false)]), [])
        for preamble in ["\\usepackage{epsfig}", "\\newcommand{\\epsfbox}[1]{\\includegraphics{#1}}"] {
            XCTAssertEqual(stillNaming("\\epsfbox{img/a.png}", preamble: preamble + "\\graphicspath{{./}}", main), [], preamble)
        }
        // Another file of the project, or a folder, with that name: it is found.
        XCTAssertEqual(stillNaming("\\plotone{img/a}\\fig{a}", preamble: "\\newcommand{\\fig}[1]{\\includegraphics{img/#1}}", main, existing: files.union(["src/img/a.png"])), [])
        XCTAssertEqual(stillNaming("\\plotone{img/a}\\load{img/}", preamble: "\\def\\figs{img}", main + [("img", "src/img", true)]), [])
        let paper = "\\documentclass{article}\n\\def\\figs{img}\n\\begin{document}\n\\plotone{img/a}\n\\end{document}\n"
        XCTAssertEqual(TeXReferencePlan(files: ["p/main.tex": paper], moves: [("p", "old/p", true)], existingPaths: ["p/main.tex", "p/img/a.png"],
                                        buildRootDirectory: "p", buildSourcePath: "p/main.tex").unwritableNotice, nil)
    }

    /// The list is short, and what is on it is only listed.
    func testReferencePlanNoticeNamesPlacesAndEditsNone() {
        var files = ["main.tex": "\\documentclass{article}\n\\begin{document}\n" + String(repeating: "\\plotone{img/a}\n", count: 9) + "\\end{document}\n"]
        for number in 1...7 { files["ch\(number).tex"] = "\\plotone{img/a}\n" }
        let plan = TeXReferencePlan(
            files: files, moves: [("img/a.png", "img/b.png", false)], existingPaths: Set(files.keys).union(["img/a.png", "a.clo"]),
            buildRootDirectory: "", buildSourcePath: "main.tex", otherTexts: ["a.clo": "\\includegraphics{img/a.png}"]
        )
        XCTAssertEqual(plan.updates, [])
        XCTAssertEqual(plan.unreadable, [])
        XCTAssertEqual(plan.unwritableNotice, "Check these places, which may still use the old name or path and were not changed: ch1.tex (line 1), "
            + "ch2.tex (line 1), ch3.tex (line 1), ch4.tex (line 1), ch5.tex (line 1) and 4 more.")
        XCTAssertEqual(plan.stillNaming.last { $0.file == "main.tex" }?.lines, Array(3...11))
        XCTAssertNil(plan.restricted(to: []).unwritableNotice)
    }

    // MARK: - R23D-04: Escaped underscores (`\_` and `\string_`)

    func testReferenceUpdaterRewritesEscapedUnderscoresPreservingStyle() {
        let cases: [(written: String, move: (String, String, Bool), existing: Set<String>, expected: String)] = [
            // Root-level renames with `\_`, `\string_`, and `\string _`.
            ("\\includegraphics{top\\_k.png}", ("top_k.png", "new_name.png", false), ["top_k.png"], "\\includegraphics{new\\_name.png}"),
            ("\\includegraphics{top\\string_k.png}", ("top_k.png", "new_name.png", false), ["top_k.png"], "\\includegraphics{new\\string_name.png}"),
            ("\\includegraphics{top\\string _k.png}", ("top_k.png", "new_name.png", false), ["top_k.png"], "\\includegraphics{new\\string_name.png}"),
            // Root-level rename to a name without underscores.
            ("\\includegraphics{top\\_k.png}", ("top_k.png", "clean.png", false), ["top_k.png"], "\\includegraphics{clean.png}"),
            ("\\includegraphics{top\\string_k.png}", ("top_k.png", "clean.png", false), ["top_k.png"], "\\includegraphics{clean.png}"),
            // Leading underscore filename.
            ("\\includegraphics{\\_lead.png}", ("_lead.png", "_next.png", false), ["_lead.png"], "\\includegraphics{\\_next.png}"),
            // Folder move `pic` -> `figures/pic` preserves escape style.
            ("\\includegraphics[width=2cm]{pic/top\\_k.png}", ("pic", "figures/pic", true), ["pic/top_k.png"], "\\includegraphics[width=2cm]{figures/pic/top\\_k.png}"),
            ("\\includegraphics{pic/top\\string_k.png}", ("pic", "figures/pic", true), ["pic/top_k.png"], "\\includegraphics{figures/pic/top\\string_k.png}"),
            ("\\includegraphics{pic/top\\string _k.png}", ("pic", "figures/pic", true), ["pic/top_k.png"], "\\includegraphics{figures/pic/top\\string_k.png}"),
            ("\\includegraphics{pic/top\\_k}", ("pic", "figures/pic", true), ["pic/top_k.png"], "\\includegraphics{figures/pic/top\\_k}"),
            // Destination folder itself contains `_`.
            ("\\includegraphics{pic/top\\_k.png}", ("pic", "my_figs/pic", true), ["pic/top_k.png"], "\\includegraphics{my\\_figs/pic/top\\_k.png}"),
            ("\\includegraphics{pic/top\\string_k.png}", ("pic", "my_figs/pic", true), ["pic/top_k.png"], "\\includegraphics{my\\string_figs/pic/top\\string_k.png}"),
            ("\\includegraphics{pic/top_k.png}", ("pic", "my_figs/pic", true), ["pic/top_k.png"], "\\includegraphics{my_figs/pic/top_k.png}"),
            // Source folder itself contains `_` and is escaped in the reference.
            ("\\includegraphics{my\\_figs/top\\_k.png}", ("my_figs", "new_figs", true), ["my_figs/top_k.png"], "\\includegraphics{new\\_figs/top\\_k.png}"),
            ("\\includegraphics{my\\string_figs/top\\string_k.png}", ("my_figs", "new_figs", true), ["my_figs/top_k.png"], "\\includegraphics{new\\string_figs/top\\string_k.png}"),
        ]

        for entry in cases {
            let main = "\\documentclass{article}\n\\usepackage{graphicx}\n\\begin{document}\n\(entry.written)\n\\end{document}\n"
            let expected = "\\documentclass{article}\n\\usepackage{graphicx}\n\\begin{document}\n\(entry.expected)\n\\end{document}\n"
            let plan = TeXReferenceUpdater.planUpdates(
                files: ["main.tex": main],
                moves: [(oldPath: entry.move.0, newPath: entry.move.1, isDirectory: entry.move.2)],
                existingPaths: entry.existing.union(["main.tex"]),
                buildRootDirectory: "",
                buildSourcePath: "main.tex"
            )
            XCTAssertEqual(plan.updates.count, 1, "expected rewrite for \(entry.written) -> \(entry.move)")
            XCTAssertEqual(plan.updates.first?.updatedText, expected, "mismatch for \(entry.written)")
            XCTAssertTrue(plan.stillNaming.isEmpty, "unexpected stillNaming for \(entry.written): \(plan.stillNaming)")
        }

        // `\input` with `\_` is traced as a child and both parent and child are updated cleanly.
        let main = "\\documentclass{article}\n\\usepackage{graphicx}\n\\begin{document}\n\\input{sec/chap\\_1}\n\\end{document}\n"
        let chap = "\\includegraphics{pic/top\\_k.png}\n"
        let multi = TeXReferenceUpdater.planUpdates(
            files: ["main.tex": main, "sec/chap_1.tex": chap],
            moves: [
                (oldPath: "sec", newPath: "chapters/sec", isDirectory: true),
                (oldPath: "pic", newPath: "figures/pic", isDirectory: true),
            ],
            existingPaths: ["main.tex", "sec/chap_1.tex", "pic/top_k.png"],
            buildRootDirectory: "",
            buildSourcePath: "main.tex"
        )
        XCTAssertTrue(multi.stillNaming.isEmpty, "unexpected stillNaming: \(multi.stillNaming)")
        let byFile = Dictionary(uniqueKeysWithValues: multi.updates.map { ($0.fileRelativePath, $0.updatedText) })
        XCTAssertTrue(byFile["main.tex"]?.contains("\\input{chapters/sec/chap\\_1}") == true, "\(byFile)")
        XCTAssertTrue(byFile["sec/chap_1.tex"]?.contains("\\includegraphics{figures/pic/top\\_k.png}") == true, "\(byFile)")
    }

    func testReferenceUpdaterNeverRewritesPathsWithOtherMacrosAndListsWhenApplicable() {
        let folderMove = (oldPath: "pic", newPath: "figures/pic", isDirectory: true)
        let fileMove = (oldPath: "pic/top_k.png", newPath: "figures/top_k.png", isDirectory: false)
        let rootMove = (oldPath: "top_k.png", newPath: "new_name.png", isDirectory: false)

        let cases: [(body: String, move: (oldPath: String, newPath: String, isDirectory: Bool), existing: Set<String>, expectedListed: [String])] = [
            // Path continuing with another macro: never rewritten, listed when folder/prefix matches.
            ("\\includegraphics{pic/top\\mycmd.png}", folderMove, ["pic/top_k.png"], ["main.tex:4"]),
            ("\\includegraphics{pic/top\\mycmd.png}", fileMove, ["pic/top_k.png"], ["main.tex:4"]),
            ("\\includegraphics{pic/top\\_k\\foo.png}", folderMove, ["pic/top_k.png"], ["main.tex:4"]),
            ("\\includegraphics{pic/top\\_k\\foo.png}", fileMove, ["pic/top_k.png"], ["main.tex:4"]),
            ("\\includegraphics{pic/top\\string_k\\foo.png}", folderMove, ["pic/top_k.png"], ["main.tex:4"]),
            ("\\includegraphics{pic/top\\\\_k.png}", folderMove, ["pic/top_k.png"], ["main.tex:4"]),
            ("\\newcommand{\\fig}[1]{\\includegraphics{pic/top\\_#1.png}}", folderMove, ["pic/top_k.png"], ["main.tex:4"]),
            // Root-level path continuing with another macro: never rewritten.
            ("\\includegraphics{top\\foo_k.png}", rootMove, ["top_k.png"], []),
            // Path prefixed by a macro + escaped underscore filename: never rewritten, listed.
            ("\\includegraphics{\\figdir/top\\_k.png}", fileMove, ["pic/top_k.png"], ["main.tex:4"]),
            ("\\includegraphics{\\figdir/top\\_k.png}", rootMove, ["top_k.png"], ["main.tex:4"]),
            // Unknown command with escaped underscore (root and folder): never rewritten, listed.
            ("\\plotone{top\\_k.png}", rootMove, ["top_k.png"], ["main.tex:4"]),
            ("\\plotone{top\\string_k.png}", rootMove, ["top_k.png"], ["main.tex:4"]),
            ("\\plotone{pic/top\\_k.png}", folderMove, ["pic/top_k.png"], ["main.tex:4"]),
            ("\\plotone{pic/top\\string_k.png}", folderMove, ["pic/top_k.png"], ["main.tex:4"]),
            ("\\plotone{\\_lead.png}", ("_lead.png", "_next.png", false), ["_lead.png"], ["main.tex:4"]),
        ]

        for entry in cases {
            let main = "\\documentclass{article}\n\\usepackage{graphicx}\n\\begin{document}\n\(entry.body)\n\\end{document}\n"
            let plan = TeXReferenceUpdater.planUpdates(
                files: ["main.tex": main],
                moves: [entry.move],
                existingPaths: entry.existing.union(["main.tex"]),
                buildRootDirectory: "",
                buildSourcePath: "main.tex"
            )
            XCTAssertTrue(plan.updates.isEmpty, "must never rewrite \(entry.body): \(plan.updates)")
            let places = plan.stillNaming.flatMap { place in place.lines.map { "\(place.file):\($0)" } }
            XCTAssertEqual(places, entry.expectedListed, "stillNaming mismatch for \(entry.body)")
        }
    }

    func testReferenceUpdaterHandlesEscapedUnderscoresOnCaseInsensitiveVolume() {
        let main = "\\documentclass{article}\n\\usepackage{graphicx}\n\\begin{document}\n"
            + "\\includegraphics{Pic/Top\\_K.png}\n"
            + "\\includegraphics{Pic/Top\\string_K.png}\n"
            + "\\end{document}\n"

        // Folder move on case-insensitive volume.
        let folderPlan = TeXReferenceUpdater.planUpdates(
            files: ["main.tex": main],
            moves: [(oldPath: "pic", newPath: "figures/pic", isDirectory: true)],
            existingPaths: ["main.tex", "pic/top_k.png"],
            buildRootDirectory: "",
            buildSourcePath: "main.tex",
            caseInsensitive: true
        )
        XCTAssertEqual(folderPlan.updates.count, 1)
        XCTAssertTrue(folderPlan.updates[0].updatedText.contains("\\includegraphics{figures/pic/top\\_k.png}"))
        XCTAssertTrue(folderPlan.updates[0].updatedText.contains("\\includegraphics{figures/pic/top\\string_k.png}"))
        XCTAssertTrue(folderPlan.stillNaming.isEmpty)

        // File rename on case-insensitive volume.
        let filePlan = TeXReferenceUpdater.planUpdates(
            files: ["main.tex": main],
            moves: [(oldPath: "pic/top_k.png", newPath: "pic/new_name.png", isDirectory: false)],
            existingPaths: ["main.tex", "pic/top_k.png"],
            buildRootDirectory: "",
            buildSourcePath: "main.tex",
            caseInsensitive: true
        )
        XCTAssertEqual(filePlan.updates.count, 1)
        XCTAssertTrue(filePlan.updates[0].updatedText.contains("\\includegraphics{pic/new\\_name.png}"))
        XCTAssertTrue(filePlan.updates[0].updatedText.contains("\\includegraphics{pic/new\\string_name.png}"))
        XCTAssertTrue(filePlan.stillNaming.isEmpty)

        // Case-only rename on case-insensitive volume: exact on-disk spelling updates, mismatched-case spelling stays.
        let exactMain = "\\includegraphics{top\\_k.png}\n"
        let exactPlan = TeXReferenceUpdater.planUpdates(
            files: ["main.tex": exactMain],
            moves: [(oldPath: "top_k.png", newPath: "TOP_K.png", isDirectory: false)],
            existingPaths: ["main.tex", "top_k.png"],
            buildRootDirectory: "",
            caseInsensitive: true
        )
        XCTAssertEqual(exactPlan.updates.first?.updatedText, "\\includegraphics{TOP\\_K.png}\n")

        let looseMain = "\\includegraphics{Top\\_K.png}\n"
        let loosePlan = TeXReferenceUpdater.planUpdates(
            files: ["main.tex": looseMain],
            moves: [(oldPath: "top_k.png", newPath: "TOP_K.png", isDirectory: false)],
            existingPaths: ["main.tex", "top_k.png"],
            buildRootDirectory: "",
            caseInsensitive: true
        )
        XCTAssertTrue(loosePlan.updates.isEmpty)
        XCTAssertTrue(loosePlan.stillNaming.isEmpty)
    }

    private var repositoryRoot: URL {
        var url = URL(fileURLWithPath: #filePath)
        for _ in 0..<5 { url.deleteLastPathComponent() }
        return url
    }
}
