import BuildFeature
import Foundation
import XCTest

final class BuildInputsTests: XCTestCase {
    /// Owner report: in an SSH project, Save on notes.md uploaded it and then
    /// started the LaTeX compiler.
    func testSavingNonTeXFilesDoesNotBuild() {
        for plain in ["notes.md", "README.MD", "notes.txt", "data.json"] {
            XCTAssertFalse(BuildInputs.saveStartsBuild(activePath: plain, dirtyPaths: [plain]), plain)
        }
    }

    func testSavingABuildInputBuilds() {
        XCTAssertTrue(BuildInputs.saveStartsBuild(activePath: "main.tex", dirtyPaths: []))
        XCTAssertTrue(BuildInputs.saveStartsBuild(activePath: "chapters/intro.tex", dirtyPaths: ["chapters/intro.tex"]))
        XCTAssertTrue(BuildInputs.saveStartsBuild(activePath: "refs.bib", dirtyPaths: ["refs.bib"]))
        // Save writes every dirty session; an unsaved chapter .tex goes too.
        XCTAssertTrue(BuildInputs.saveStartsBuild(activePath: "notes.md", dirtyPaths: ["chapters/intro.tex", "notes.md"]))
    }

    /// MAC-35: `\input{figure.tikz}` reads a source the editor opens, so its
    /// edits schedule a preview, travel as overrides and build on Save.
    func testATikZSourceIsABuildInput() {
        for path in ["figure.tikz", "figures/Plot.TIKZ"] {
            XCTAssertTrue(BuildInputs.contains(path), path)
            XCTAssertTrue(BuildInputs.saveStartsBuild(activePath: path, dirtyPaths: [path]), path)
        }
        XCTAssertTrue(BuildInputs.saveStartsBuild(activePath: "notes.md", dirtyPaths: ["figure.tikz", "notes.md"]))
        XCTAssertFalse(BuildInputs.contains("figure.tikz.txt"))
    }

    /// Every source type the editor opens that TeX reads is a build input;
    /// the rest of the editable types (notes, data) are not.
    func testEditableTeXSourcesAreBuildInputs() {
        for ext in ["tex", "bib", "sty", "cls", "bst", "tikz"] {
            XCTAssertTrue(BuildInputs.contains("x.\(ext)"), ext)
        }
        for ext in ["md", "markdown", "txt", "csv"] {
            XCTAssertFalse(BuildInputs.contains("x.\(ext)"), ext)
        }
    }
}
