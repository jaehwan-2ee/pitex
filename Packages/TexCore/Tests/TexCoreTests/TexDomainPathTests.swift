import Foundation
import TexDomain
import XCTest

final class TexDomainPathTests: XCTestCase {
    func testNormalizedRelativePathAcceptsLegalMacOSNamesAndDescribesErrors() throws {
        for legal in [
            "Q:A.tex",
            "I:O notes.tex",
            "A:B test/chapter.tex",
            "sub\\name.tex",
            "\\leading.tex",
        ] {
            let path = try NormalizedRelativePath(rawValue: legal)
            XCTAssertEqual(path.rawValue, legal)
        }

        XCTAssertThrowsError(try NormalizedRelativePath(rawValue: "/abs.tex")) { error in
            XCTAssertEqual(error as? TexDomainValidationError, .absolutePath)
            XCTAssertFalse((error as? LocalizedError)?.errorDescription?.isEmpty ?? true)
        }
        XCTAssertThrowsError(try NormalizedRelativePath(rawValue: "../escape.tex")) { error in
            XCTAssertEqual(error as? TexDomainValidationError, .pathEscapesRoot)
            XCTAssertFalse((error as? LocalizedError)?.errorDescription?.isEmpty ?? true)
        }
        XCTAssertThrowsError(try NormalizedRelativePath(rawValue: "bad\0name.tex")) { error in
            XCTAssertEqual(error as? TexDomainValidationError, .invalidPathCharacter)
            XCTAssertFalse((error as? LocalizedError)?.errorDescription?.isEmpty ?? true)
        }
    }

    func testNormalizedRelativePathComparesAndHashesByExactUTF8Bytes() throws {
        let nfc = try NormalizedRelativePath(rawValue: "\u{00E9}.tex")
        let nfd = try NormalizedRelativePath(rawValue: "e\u{0301}.tex")

        XCTAssertTrue(nfc.rawValue == nfd.rawValue)
        XCTAssertNotEqual(nfc, nfd)
        XCTAssertEqual(Set([nfc, nfd]).count, 2)
    }
}
