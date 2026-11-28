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
}
