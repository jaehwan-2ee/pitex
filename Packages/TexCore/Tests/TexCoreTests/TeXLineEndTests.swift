import TexDomain
import XCTest

final class TeXLineEndTests: XCTestCase {
    func testLineFeedsCRLFsAndLoneCarriageReturnsEachEndOneLine() {
        XCTAssertEqual(TeXLineEnd.lineStarts("".utf16), [0])
        XCTAssertEqual(TeXLineEnd.lineStarts("a\rb\nc\n".utf16), [0, 2, 4, 6])
        XCTAssertEqual(TeXLineEnd.lineStarts("a\r\n\r\nb".utf8), [0, 3, 5])
        XCTAssertEqual(TeXLineEnd.lineStarts("\n\r\r\n".utf16), [0, 1, 2, 4])
        XCTAssertEqual(TeXLineEnd.lineStarts("é\rb".utf8), [0, 3])
        XCTAssertEqual(TeXLineEnd.lineIndex(at: 3, in: [0, 2, 4, 6]), 1)
        XCTAssertEqual(TeXLineEnd.lineIndex(at: 99, in: [0, 2, 4, 6]), 3)
    }

    /// The incremental update gives the starts a full scan of the new text
    /// gives, for random edits of texts that mix LF, CR and CRLF, including
    /// edits that join or split a CRLF at either edge.
    func testUpdatedLineStartsMatchAFullScanAfterEveryEdit() {
        var random = SystemRandomNumberGenerator()
        let alphabet: [UInt16] = [97, 10, 13]
        func text(_ count: Int) -> [UInt16] { (0..<count).map { _ in alphabet.randomElement(using: &random)! } }
        for _ in 0..<5000 {
            let old = text(Int.random(in: 0...12, using: &random))
            let start = Int.random(in: 0...old.count, using: &random)
            let end = Int.random(in: start...old.count, using: &random)
            let new = Array(old[..<start]) + text(Int.random(in: 0...4, using: &random)) + Array(old[end...])
            let tail = old.count - end
            let updated = TeXLineEnd.updatedLineStarts(
                TeXLineEnd.lineStarts(old), oldLength: old.count, editStart: start, unchangedTail: tail,
                newLength: new.count, units: { Array(new[$0]) }
            )
            XCTAssertEqual(updated, TeXLineEnd.lineStarts(new), "\(old) -> \(new) at \(start), tail \(tail)")
        }
    }
}
