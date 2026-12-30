import Foundation
import ProjectFeature
import XCTest

/// Round-5 macOS review: Replace never trashes a dragged item's own folder
/// (MAC-06), and a partial Undo rewrites only the references of the moves
/// that happened (MAC-05).
final class WorkspaceTransferRegressionTests: XCTestCase {
    private func plan(
        _ sources: [WorkspaceTransferSource],
        into directory: String,
        existing: Set<String>,
        caseInsensitive: Bool = true,
        protectedPaths: [String]? = nil,
        choice: WorkspaceConflictChoice
    ) -> WorkspaceTransferPlan {
        WorkspaceTransferPlanner.plan(
            sources: sources, destinationDirectory: directory, existingDestinationNames: existing,
            caseInsensitive: caseInsensitive, protectedPaths: protectedPaths
        ) { _ in choice }
    }

    /// MAC-06: `docs/docs` moved up onto the folder `docs` that holds it.
    func testReplaceIsSkippedForTheFolderHoldingTheSource() {
        let nested = WorkspaceTransferSource(sourcePath: "docs/docs", name: "docs", isDirectory: true)
        XCTAssertTrue(WorkspacePathRules.canMove(sourcePath: "docs/docs", intoDirectory: "", isDirectory: true))
        let replaced = plan([nested], into: "", existing: ["docs", "main.tex"], choice: .replace)
        XCTAssertEqual(replaced.items, [], "Replace would trash docs/docs with docs")
        XCTAssertFalse(replaced.cancelled)
        // Keep Both stays possible.
        let kept = plan([nested], into: "", existing: ["docs", "main.tex"], choice: .keepBoth)
        XCTAssertEqual(kept.items.map(\.destinationPath), ["docs 2"])
        // A deeper holder: `a/b/a` onto `a` from the root.
        let deeper = WorkspaceTransferSource(sourcePath: "a/b/a", name: "a", isDirectory: false)
        XCTAssertEqual(plan([deeper], into: "", existing: ["a"], choice: .replace).items, [])
    }

    /// Another dragged item inside the replaced folder is protected as well.
    func testReplaceIsSkippedWhenAnotherDraggedItemIsInside() {
        let sources = [
            WorkspaceTransferSource(sourcePath: "x/docs", name: "docs", isDirectory: true),
            WorkspaceTransferSource(sourcePath: "docs/a.tex", name: "a.tex", isDirectory: false),
        ]
        let result = plan(sources, into: "", existing: ["docs", "x"], choice: .replace)
        XCTAssertEqual(result.items.map(\.destinationPath), ["a.tex"])
        XCTAssertEqual(result.items.map(\.replacesExisting), [false])
    }

    /// An unrelated destination is still replaced.
    func testReplaceOfAnUnrelatedDestinationStillHappens() {
        let source = WorkspaceTransferSource(sourcePath: "sub/a.tex", name: "a.tex", isDirectory: false)
        let result = plan([source], into: "", existing: ["a.tex"], choice: .replace)
        XCTAssertEqual(result.items.map(\.destinationPath), ["a.tex"])
        XCTAssertEqual(result.items.map(\.replacesExisting), [true])
        XCTAssertFalse(WorkspacePathRules.replacingEndangersSource("doc", sourcePaths: ["docs/a.tex"]),
                       "a name prefix is not a folder")
    }

    /// APFS folds case (by default) and always Unicode normalization: `Docs`
    /// and `docs`, `é` precomposed and decomposed, name the same folder.
    func testHolderMatchesAcrossCaseAndUnicodeNormalization() {
        XCTAssertTrue(WorkspacePathRules.replacingEndangersSource("docs", sourcePaths: ["Docs/docs"]))
        XCTAssertFalse(WorkspacePathRules.replacingEndangersSource("docs", sourcePaths: ["Docs/docs"], caseInsensitive: false))
        let composed = "r\u{E9}sum\u{E9}", decomposed = "re\u{301}sume\u{301}"
        XCTAssertTrue(WorkspacePathRules.replacingEndangersSource(composed, sourcePaths: [decomposed + "/" + composed]))
        XCTAssertTrue(WorkspacePathRules.replacingEndangersSource(
            composed, sourcePaths: [decomposed + "/x"], caseInsensitive: false
        ))
        let source = WorkspaceTransferSource(sourcePath: "Docs/docs", name: "docs", isDirectory: true)
        XCTAssertEqual(plan([source], into: "", existing: ["Docs"], choice: .replace).items, [])
    }

    /// R20D-03: APFS folds `ß` to `ss` too, so the drop asks first and Replace never takes the source's own folder.
    func testFullCaseFoldingDecidesConflictsAndHolders() {
        let source = WorkspaceTransferSource(sourcePath: "sub/STRASSE.tex", name: "STRASSE.tex", isDirectory: false)
        let kept = plan([source], into: "", existing: ["straße.tex"], choice: .keepBoth)
        XCTAssertEqual(kept.items.map(\.destinationPath), ["STRASSE 2.tex"])
        let sensitive = plan([source], into: "", existing: ["straße.tex"], caseInsensitive: false, choice: .cancel)
        XCTAssertEqual(sensitive.items.map(\.destinationPath), ["STRASSE.tex"])
        let nested = WorkspaceTransferSource(sourcePath: "straße/STRASSE", name: "STRASSE", isDirectory: true)
        XCTAssertEqual(plan([nested], into: "", existing: ["straße"], choice: .replace).items, [])
        XCTAssertTrue(WorkspacePathRules.isPath("λόγος/a.tex", coveredBy: ["ΛΌΓΟΣ"], caseInsensitive: true))
        XCTAssertFalse(WorkspacePathRules.isPath("λόγος/a.tex", coveredBy: ["ΛΌΓΟΣ"]))
    }

    /// A Finder drop names its sources by absolute path: the caller passes them
    /// in project terms, and those are what Replace protects.
    func testProtectedPathsCoverFinderDropsFromInsideTheProject() {
        let source = WorkspaceTransferSource(sourcePath: "/Users/me/paper/docs/docs", name: "docs", isDirectory: true)
        let unprotected = plan([source], into: "", existing: ["docs"], choice: .replace)
        XCTAssertEqual(unprotected.items.map(\.replacesExisting), [true], "absolute paths never match a project path")
        let protected = plan([source], into: "", existing: ["docs"], protectedPaths: ["docs/docs"], choice: .replace)
        XCTAssertEqual(protected.items, [])
    }

    /// MAC-05: a and b moved into sub, b's old name reused at the root, then
    /// Undo: only sub/a → a happens, so only the a reference may revert.
    func testPartialUndoRewritesOnlyTheReferencesOfMovesThatHappened() {
        let files = ["main.tex": "\\input{sub/a} \\input{sub/b}"]
        let undoSteps: [TeXReferencePlan.Move] = [("sub/b.tex", "b.tex", false), ("sub/a.tex", "a.tex", false)]
        let existing: Set<String> = ["main.tex", "sub/a.tex", "sub/b.tex", "b.tex"]
        let full = TeXReferencePlan(files: files, moves: undoSteps, existingPaths: existing, buildRootDirectory: "")
        XCTAssertEqual(full.updates.map(\.updatedText), ["\\input{a} \\input{b}"])

        let partial = full.restricted(to: [("sub/a.tex", "a.tex", false)])
        XCTAssertEqual(partial.updates.map(\.updatedText), ["\\input{a} \\input{sub/b}"])
        XCTAssertEqual(partial.originals, files, "the subset is planned on the same baselines")

        XCTAssertEqual(full.restricted(to: undoSteps).updates, full.updates)
        XCTAssertEqual(full.restricted(to: []).updates, [])
    }

    /// A forward move whose second item failed: the reference to the item that
    /// stayed keeps its old text, planned on the inventory before the move.
    func testPartialMoveKeepsTheReferenceOfTheItemThatStayed() {
        let files = ["main.tex": "\\input{a}\n\\includegraphics{fig}\n"]
        let moves: [TeXReferencePlan.Move] = [("a.tex", "sub/a.tex", false), ("fig.png", "sub/fig.png", false)]
        let full = TeXReferencePlan(
            files: files, moves: moves, existingPaths: ["main.tex", "a.tex", "fig.png"], buildRootDirectory: ""
        )
        XCTAssertEqual(full.updates.map(\.updatedText), ["\\input{sub/a}\n\\includegraphics{sub/fig}\n"])
        let partial = full.restricted(to: [("a.tex", "sub/a.tex", false)])
        XCTAssertEqual(partial.updates.map(\.updatedText), ["\\input{sub/a}\n\\includegraphics{fig}\n"])
    }

    /// R6M-15: Keep Both must not take the name of another dragged item, and
    /// Replace must never overwrite a destination reserved by an earlier item.
    func testKeepBothAvoidsSiblingDraggedNamesAndReplaceRefusesReservedNames() {
        let sources = [
            WorkspaceTransferSource(sourcePath: "a/x.tex", name: "x.tex", isDirectory: false),
            WorkspaceTransferSource(sourcePath: "b/x 2.tex", name: "x 2.tex", isDirectory: false),
        ]
        var prompts: [String] = []
        let plan = WorkspaceTransferPlanner.plan(
            sources: sources, destinationDirectory: "dest", existingDestinationNames: ["x.tex"]
        ) { name in
            prompts.append(name)
            return prompts.count == 1 ? .keepBoth : .replace
        }
        XCTAssertEqual(prompts, ["x.tex"])
        XCTAssertEqual(plan.items.map(\.destinationPath), ["dest/x 3.tex", "dest/x 2.tex"])
        XCTAssertEqual(plan.items.map(\.replacesExisting), [false, false])

        let duplicate = [
            WorkspaceTransferSource(sourcePath: "a/x.tex", name: "x.tex", isDirectory: false),
            WorkspaceTransferSource(sourcePath: "b/x.tex", name: "x.tex", isDirectory: false),
        ]
        let dupPlan = WorkspaceTransferPlanner.plan(
            sources: duplicate, destinationDirectory: "dest", existingDestinationNames: []
        ) { _ in .replace }
        XCTAssertEqual(dupPlan.items.map(\.sourcePath), ["a/x.tex"])
    }

    /// R14M-06: case-differing Replace on APFS (moving `a/Foo.tex` over open `b/foo.tex`,
    /// or replacing a folder with different letter case) must match the open document's path.
    func testPathCoverageMatchesCaseAndUnicodeEquivalenceAndDirectoryPrefixes() {
        let transferPlan = plan(
            [WorkspaceTransferSource(sourcePath: "a/Foo.tex", name: "Foo.tex", isDirectory: false)],
            into: "b",
            existing: ["foo.tex"],
            caseInsensitive: true,
            choice: .replace
        )
        XCTAssertEqual(transferPlan.items.count, 1)
        let replaceDest = transferPlan.items[0].destinationPath
        XCTAssertEqual(replaceDest, "b/Foo.tex")
        XCTAssertTrue(transferPlan.items[0].replacesExisting)

        XCTAssertTrue(WorkspacePathRules.isPath("b/foo.tex", coveredBy: [replaceDest], caseInsensitive: true))
        XCTAssertFalse(WorkspacePathRules.isPath("b/foo.tex", coveredBy: [replaceDest], caseInsensitive: false))
        XCTAssertTrue(WorkspacePathRules.isPath("b/Foo.tex", coveredBy: [replaceDest], caseInsensitive: false))

        // Directory prefix containment across case differences and trailing slashes.
        XCTAssertTrue(WorkspacePathRules.isPath("b/sub/nested/ch1.tex", coveredBy: ["b/Sub"], caseInsensitive: true))
        XCTAssertTrue(WorkspacePathRules.isPath("b/Sub/ch1.tex", coveredBy: ["B/sub/"], caseInsensitive: true))
        XCTAssertFalse(WorkspacePathRules.isPath("b/sub/nested/ch1.tex", coveredBy: ["b/Sub"], caseInsensitive: false))
        XCTAssertFalse(WorkspacePathRules.isPath("b/sub2/ch1.tex", coveredBy: ["b/Sub"], caseInsensitive: true))
        XCTAssertFalse(WorkspacePathRules.isPath("a/Foo.tex", coveredBy: [replaceDest], caseInsensitive: true))

        // Unicode canonical equivalence (NFC vs NFD) and clean component normalization.
        let nfc = "b/caf\u{E9}.tex"
        let nfd = "b/cafe\u{301}.tex"
        XCTAssertTrue(WorkspacePathRules.isPath(nfc, coveredBy: [nfd], caseInsensitive: true))
        XCTAssertTrue(WorkspacePathRules.isPath(nfc, coveredBy: [nfd], caseInsensitive: false))
        XCTAssertTrue(WorkspacePathRules.isPath("caf\u{E9}/ch1.tex", coveredBy: ["cafe\u{301}"], caseInsensitive: false))
        XCTAssertTrue(WorkspacePathRules.isPath("b/./foo.tex", coveredBy: ["b/Foo.tex"], caseInsensitive: true))

        // Empty paths never match.
        XCTAssertFalse(WorkspacePathRules.isPath("", coveredBy: ["b"], caseInsensitive: true))
        XCTAssertFalse(WorkspacePathRules.isPath("b/foo.tex", coveredBy: [""], caseInsensitive: true))
    }

    /// R20D-01: a document opened as `sec/a.tex` follows its folder, which is spelled `Sec` by now.
    func testMovedPathComparesNamesAsTheVolumeDoes() {
        func moved(_ path: String, _ from: String, _ to: String, caseInsensitive: Bool = true) -> String? {
            WorkspacePathRules.movedPath(path, from: from, to: to, caseInsensitive: caseInsensitive)
        }
        XCTAssertEqual(moved("sec/a.tex", "Sec", "chapters"), "chapters/a.tex")
        XCTAssertEqual(moved("sec/a.tex", "sec/A.tex", "sec/b.tex"), "sec/b.tex")
        XCTAssertEqual(moved("sec/Sub/a.tex", "SEC", "other/Sec"), "other/Sec/Sub/a.tex")
        // A rename that changes only the case, and one back to the name the document was opened with.
        XCTAssertEqual(moved("sec/a.tex", "sec", "Sec"), "Sec/a.tex")
        XCTAssertEqual(moved("sec/a.tex", "Sec", "sec"), "sec/a.tex")

        // On a case-sensitive volume `sec` and `Sec` are two folders.
        XCTAssertNil(moved("sec/a.tex", "Sec", "chapters", caseInsensitive: false))
        XCTAssertEqual(moved("sec/a.tex", "sec", "chapters", caseInsensitive: false), "chapters/a.tex")

        // Whole names only.
        XCTAssertNil(moved("section/a.tex", "sec", "chapters"))
        XCTAssertNil(moved("sec/a.tex.bak", "sec/a.tex", "sec/b.tex"))
        XCTAssertNil(moved("other/sec/a.tex", "sec", "chapters"))

        // Both Unicode forms are one name on every volume, and they differ in length.
        for caseInsensitive in [true, false] {
            XCTAssertEqual(moved("caf\u{E9}/a.tex", "cafe\u{301}", "bar", caseInsensitive: caseInsensitive), "bar/a.tex")
            XCTAssertEqual(moved("cafe\u{301}/a.tex", "caf\u{E9}", "bar", caseInsensitive: caseInsensitive), "bar/a.tex")
        }
    }
}
