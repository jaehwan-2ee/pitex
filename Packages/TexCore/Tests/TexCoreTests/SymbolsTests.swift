import LanguageCore
import XCTest

/// Ported to `Linux/crates/language-core/tests/completion.rs` — keep both
/// suites aligned.
final class SymbolsTests: XCTestCase {
    func testEveryCategoryHasSymbolsInCatalogueOrder() {
        for category in SymbolCategory.allCases {
            let rows = TexSymbolCatalogue.symbols(in: category)
            XCTAssertFalse(rows.isEmpty, "\(category) must not be empty")
            XCTAssertTrue(rows.allSatisfy { $0.category == category })
            XCTAssertTrue(rows.allSatisfy { !$0.glyph.isEmpty })
            XCTAssertTrue(rows.allSatisfy { !$0.command.isEmpty })
        }
    }

    func testCatalogueContainsRequiredGroupsAndCommands() {
        let commands = Set(TexSymbolCatalogue.symbols.map { $0.command })
        for required in [
            "\\alpha", "\\Omega", "\\leq", "\\in", "\\times", "\\sum", "\\int",
            "\\rightarrow", "\\Rightarrow", "\\langle", "\\infty", "\\partial",
            "\\S", "\\ulcorner", "\\digamma", "\\boxplus", "\\leqslant",
            "\\dashrightarrow",
        ] {
            XCTAssertTrue(commands.contains(required), "missing \(required)")
        }
    }

    /// R12M-53: a glyph inserts the command that prints it. The pairs are what
    /// unicode-math typesets; only `ϕ` and `φ` were swapped.
    func testGreekVariantsInsertTheCommandThatPrintsThem() {
        let commands = Dictionary(TexSymbolCatalogue.symbols.map { ($0.glyph, $0.command) }, uniquingKeysWith: { first, _ in first })
        for (glyph, command) in [
            ("\u{3D5}", "\\phi"), ("\u{3C6}", "\\varphi"), ("\u{3F5}", "\\epsilon"), ("\u{3B5}", "\\varepsilon"),
            ("\u{3B8}", "\\theta"), ("\u{3D1}", "\\vartheta"), ("\u{3C1}", "\\rho"), ("\u{3F1}", "\\varrho"),
            ("\u{3C0}", "\\pi"), ("\u{3D6}", "\\varpi"), ("\u{3C3}", "\\sigma"), ("\u{3C2}", "\\varsigma"),
        ] {
            XCTAssertEqual(commands[glyph], command)
        }
    }

    func testSymbolCategoryTitleKeysAreStable() {
        XCTAssertEqual(SymbolCategory.greekLetters.titleKey, "editor.symbol_cat_greek")
        XCTAssertEqual(SymbolCategory.amsArrows.titleKey, "editor.symbol_cat_ams_arrows")
        XCTAssertEqual(SymbolCategory.allCases.count, 14)
    }
}
