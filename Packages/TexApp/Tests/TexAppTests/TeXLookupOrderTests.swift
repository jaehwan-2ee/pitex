import Foundation
import ProjectFeature
import XCTest

/// The lookup order every reference-following feature shares.
final class TeXLookupOrderTests: XCTestCase {
    private func firstExisting(_ candidates: [String], in inventory: Set<String>) -> String? {
        candidates.first { inventory.contains($0) }
    }

    /// MAC-25: graphicx tries each extension across every folder before the
    /// next extension, so `files/plot.pdf` wins over `plot.png` beside main.
    func testGraphicsTryEachExtensionAcrossEveryFolderFirst() {
        let candidates = TeXLookupOrder.graphicCandidates(
            "plot", mainDirectory: "", graphicsPaths: ["files/"], extensions: TeXLookupOrder.pdfTeXGraphicExtensions
        )
        XCTAssertEqual(Array(candidates.prefix(4)), ["plot.pdf", "files/plot.pdf", "plot.png", "files/plot.png"])
        XCTAssertEqual(firstExisting(candidates, in: ["plot.png", "files/plot.pdf"]), "files/plot.pdf")
        XCTAssertEqual(firstExisting(candidates, in: ["plot.pdf", "files/plot.png"]), "plot.pdf")
    }

    func testAnExplicitExtensionIsTriedAsWrittenFirst() {
        let candidates = TeXLookupOrder.graphicCandidates(
            "plot.png", mainDirectory: "paper", graphicsPaths: ["figs/"], extensions: TeXLookupOrder.pdfTeXGraphicExtensions
        )
        XCTAssertEqual(Array(candidates.prefix(3)), ["paper/plot.png", "paper/figs/plot.png", "paper/plot.png.pdf"])
        XCTAssertEqual(firstExisting(candidates, in: ["paper/plot.pdf", "paper/figs/plot.png"]), "paper/figs/plot.png")
    }

    /// XeLaTeX keeps PDF first but reads PostScript before MetaPost.
    func testEnginesKeepTheirOwnExtensionOrder() {
        XCTAssertEqual(TeXLookupOrder.pdfTeXGraphicExtensions.first, "pdf")
        XCTAssertEqual(TeXLookupOrder.xeTeXGraphicExtensions.first, "pdf")
        let xe = TeXLookupOrder.xeTeXGraphicExtensions
        XCTAssertLessThan(try XCTUnwrap(xe.firstIndex(of: "eps")), try XCTUnwrap(xe.firstIndex(of: "mps")))
        let pdf = TeXLookupOrder.pdfTeXGraphicExtensions
        XCTAssertLessThan(try XCTUnwrap(pdf.firstIndex(of: "mps")), try XCTUnwrap(pdf.firstIndex(of: "eps")))
    }

    /// TeX prefixes a `\graphicspath` entry to the name as written: an
    /// entry without its slash names a different file, and one that climbs
    /// above the project names nothing in it.
    func testGraphicsPathEntriesArePrefixedLiterally() {
        let candidates = TeXLookupOrder.graphicCandidates(
            "plot", mainDirectory: "", graphicsPaths: ["figs", "../outside/"], extensions: ["pdf"]
        )
        XCTAssertEqual(candidates, ["plot.pdf", "figsplot.pdf"])
    }

    /// MAC-23: `\input{old}` in `sub/body.tex` reads `old.tex` beside the
    /// main document, never `sub/old.tex`.
    func testInputResolvesAgainstTheMainDocumentsFolder() {
        let candidates = TeXLookupOrder.inputCandidates("old", mainDirectory: "")
        XCTAssertEqual(candidates, ["old.tex", "old"])
        XCTAssertEqual(firstExisting(candidates, in: ["old.tex", "sub/old.tex"]), "old.tex")
        XCTAssertEqual(TeXLookupOrder.inputCandidates("figure.tikz", mainDirectory: "paper"),
                       ["paper/figure.tikz.tex", "paper/figure.tikz"])
        XCTAssertEqual(TeXLookupOrder.inputCandidates("ch/one.tex", mainDirectory: "paper"), ["paper/ch/one.tex"])
        XCTAssertEqual(TeXLookupOrder.inputCandidates("../x", mainDirectory: "paper"), ["x.tex", "x"])
        XCTAssertEqual(TeXLookupOrder.inputCandidates("../x", mainDirectory: ""), [])
        XCTAssertEqual(TeXLookupOrder.inputCandidates("/etc/x", mainDirectory: ""), [])
    }

    func testGraphicCandidatesTrySearchPrefixesBeforeMainDirectory() {
        let candidates = TeXLookupOrder.graphicCandidates(
            "plot", mainDirectory: "", graphicsPaths: ["figs/"], extensions: ["pdf"], searchPrefixes: ["ch1/"]
        )
        XCTAssertEqual(candidates, ["ch1/plot.pdf", "plot.pdf", "figs/plot.pdf"])
    }
}
