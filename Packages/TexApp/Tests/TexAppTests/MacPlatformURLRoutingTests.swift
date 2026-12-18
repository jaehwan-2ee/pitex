import Foundation
import MacPlatform
import XCTest

final class MacPlatformURLRoutingTests: XCTestCase {
    func testIncomingURLRouteClassifiesFileURLAndRejectsPitexLinks() {
        let fileURL = URL(fileURLWithPath: "/tmp/paper/main.tex")
        XCTAssertEqual(IncomingURLRoute.classify(fileURL), .file(fileURL.standardizedFileURL))

        let callbackURL = URL(string: "pitex://callback?state=abc")!
        if case let .unsupported(url, reason) = IncomingURLRoute.classify(callbackURL) {
            XCTAssertEqual(url, callbackURL)
            XCTAssertTrue(reason.contains("Pitex link"))
        } else {
            XCTFail("Expected pitex:// URL to be classified as unsupported, not file")
        }

        let webURL = URL(string: "https://example.com/doc.tex")!
        if case .unsupported = IncomingURLRoute.classify(webURL) {
            // Expected
        } else {
            XCTFail("Expected non-file URL to be classified as unsupported")
        }
    }
}
