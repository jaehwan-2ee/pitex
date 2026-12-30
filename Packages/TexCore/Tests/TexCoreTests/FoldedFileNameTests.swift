import RemoteCore
import TexDomain
import XCTest

final class FoldedFileNameTests: XCTestCase {
    /// R20D-03: names APFS takes for one that `lowercased()` keeps apart.
    static let pairs = [
        ("stra\u{DF}e.tex", "STRASSE.tex"), ("\u{FB01}g.tex", "fig.tex"),
        ("λόγος.tex", "λόγοσ.tex"), ("5\u{B5}m.tex", "5\u{3BC}m.tex"),
    ]

    func testNamesOneToAFoldingVolumeFoldAlike() {
        for (first, second) in Self.pairs + [
            ("Main.tex", "main.TEX"), ("Übung", "u\u{308}bung"), ("논문.TEX", "논문.tex".decomposedStringWithCanonicalMapping),
            ("STRA\u{1E9E}E", "strasse"), ("ΛΌΓΟΣ", "λόγος"), ("\u{212A}", "k"), ("\u{130}", "i\u{307}"),
            // The iota below is a letter once folded, so the accent has to be put before it first.
            ("\u{1FB3}\u{301}", "\u{1FB4}"), ("\u{13F8}", "\u{13F0}"),
        ] {
            XCTAssertEqual(first.foldedFileName, second.foldedFileName, "\(first) \(second)")
        }
    }

    func testDifferentNamesStayApart() {
        for (first, second) in [("ı.tex", "i.tex"), ("é.tex", "e.tex"), ("straße", "strase"), ("ø", "o"), ("²", "2"), ("논문", "논뭄")] {
            XCTAssertNotEqual(first.foldedFileName, second.foldedFileName, "\(first) \(second)")
        }
    }

    /// Whatever `lowercased()` took for one name is still one, and folding a path folds its parts.
    func testFoldingCoversLowercasingForEveryCasedLetter() {
        for value in Array(0x21...0x2FFF) + Array(0xA640...0xABFF) + Array(0xF900...0xFFFF) + Array(0x10000...0x1F000) {
            guard let scalar = Unicode.Scalar(UInt32(value)), scalar.properties.isCased || scalar.properties.changesWhenLowercased else { continue }
            let name = String(scalar), fold = name.foldedFileName
            XCTAssertEqual(name.lowercased().foldedFileName, fold, String(value, radix: 16))
            XCTAssertEqual(name.decomposedStringWithCanonicalMapping.foldedFileName, fold, String(value, radix: 16))
            XCTAssertEqual(fold.foldedFileName, fold, String(value, radix: 16))
            XCTAssertEqual("a/\(name)/b".foldedFileName, "a/\(fold)/b", String(value, radix: 16))
        }
    }

    func testDeviceNamesThatFoldAlikeClashOnlyOnAFoldingMirror() {
        for (first, second) in Self.pairs {
            for paths in [[first, second, "other.tex"], ["\(first)/a.tex", "\(second)/b.tex"], [first, "\(second)/b.tex"]] {
                let clashes = RemoteSyncRules.caseClashes(paths)
                XCTAssertEqual(paths.filter { RemoteSyncRules.isCaseClash($0, clashes) }, Array(paths.prefix(2)))
                XCTAssertEqual(RemoteSyncRules.caseClashes(paths, foldsCase: false), [], "a case-sensitive mirror holds both")
            }
        }
        XCTAssertEqual(RemoteSyncRules.caseClashes(["straße.tex", "strase.tex", "ıx.tex", "ix.tex"]), [])
    }
}
