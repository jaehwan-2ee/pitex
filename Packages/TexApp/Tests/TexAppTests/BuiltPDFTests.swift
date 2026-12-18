import BuildFeature
import XCTest

/// MAC-17: a PDF is only ever presented for the main that produced it.
final class BuiltPDFTests: XCTestCase {
    private func live(_ source: String) -> String {
        ".pitex-live/\((source as NSString).deletingPathExtension)/x.pdf"
    }

    func testAnotherMainsLatestBuildIsNeverACandidate() {
        let latest = BuiltPDF(path: "a.pdf", source: "a.tex")
        let candidates = BuiltPDF.previewCandidates(for: "b.tex", latest: latest, livePath: live("b.tex"))
        XCTAssertEqual(candidates, [live("b.tex"), "b.pdf"])
        XCTAssertNil(latest.path(for: "b.tex"))
        XCTAssertNil(latest.path(for: nil))
    }

    func testOwnLatestBuildComesFirstWithoutDuplicates() {
        let latest = BuiltPDF(path: "out/a.pdf", source: "a.tex")
        XCTAssertEqual(BuiltPDF.previewCandidates(for: "a.tex", latest: latest, livePath: live("a.tex")),
                       ["out/a.pdf", live("a.tex"), "a.pdf"])
        let beside = BuiltPDF(path: "a.pdf", source: "a.tex")
        XCTAssertEqual(BuiltPDF.previewCandidates(for: "a.tex", latest: beside, livePath: live("a.tex")),
                       ["a.pdf", live("a.tex")])
    }

    /// Names that differ only in normalization or case are other files on a
    /// byte-preserving, case-sensitive file system: never matched as one.
    func testSourcesCompareByBytes() {
        let composed = "caf\u{E9}.tex", decomposed = "cafe\u{301}.tex"
        let latest = BuiltPDF(path: "caf\u{E9}.pdf", source: composed)
        XCTAssertEqual(latest.path(for: composed), "caf\u{E9}.pdf")
        XCTAssertNil(latest.path(for: decomposed))
        XCTAssertNil(latest.path(for: "CAF\u{C9}.tex"))
        XCTAssertFalse(BuiltPDF.previewCandidates(for: decomposed, latest: latest, livePath: live(decomposed))
            .contains { $0.utf8.elementsEqual("caf\u{E9}.pdf".utf8) })
    }

    func testNestedMainLooksBesideItself() {
        XCTAssertEqual(BuiltPDF.previewCandidates(for: "paper/main.tex", latest: nil, livePath: live("paper/main.tex")),
                       [live("paper/main.tex"), "paper/main.pdf"])
    }

    /// R6M-69: on reopen (latest == nil), a newer manual main.pdf ranks ahead
    /// of an older compiler-live PDF, while a newer live PDF still wins.
    func testFreshnessOrdersNewerManualPDFAheadOfOlderLivePDF() throws {
        let fm = FileManager.default
        let root = fm.temporaryDirectory.appendingPathComponent("builtpdf-\(UUID().uuidString)")
        try fm.createDirectory(at: root.appendingPathComponent(".pitex-live/main"), withIntermediateDirectories: true)
        defer { try? fm.removeItem(at: root) }

        let liveRel = ".pitex-live/main/main.pdf"
        let manualRel = "main.pdf"
        let liveURL = root.appendingPathComponent(liveRel)
        let manualURL = root.appendingPathComponent(manualRel)
        try Data("%PDF-live".utf8).write(to: liveURL)
        try Data("%PDF-manual".utf8).write(to: manualURL)

        let older = Date(timeIntervalSince1970: 1_700_000_000)
        let newer = Date(timeIntervalSince1970: 1_700_000_100)
        try fm.setAttributes([.modificationDate: older], ofItemAtPath: liveURL.path)
        try fm.setAttributes([.modificationDate: newer], ofItemAtPath: manualURL.path)

        XCTAssertEqual(
            BuiltPDF.previewCandidates(for: "main.tex", latest: nil, livePath: liveRel, in: root),
            [manualRel, liveRel]
        )

        // When the live PDF is newer, it still comes first.
        try fm.setAttributes([.modificationDate: newer], ofItemAtPath: liveURL.path)
        try fm.setAttributes([.modificationDate: older], ofItemAtPath: manualURL.path)
        XCTAssertEqual(
            BuiltPDF.previewCandidates(for: "main.tex", latest: nil, livePath: liveRel, in: root),
            [liveRel, manualRel]
        )
    }
}
