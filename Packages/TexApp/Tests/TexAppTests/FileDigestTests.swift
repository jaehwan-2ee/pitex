#if os(macOS)
import CryptoKit
import Foundation
import MacPlatform
import XCTest

final class FileDigestTests: XCTestCase {
    /// MAC-08: the chunked digest equals a one-shot SHA-256 for a file past
    /// one chunk, whatever the chunk size, and an empty file has none.
    func testChunkedDigestEqualsAOneShotSHA256() throws {
        let url = FileManager.default.temporaryDirectory.appendingPathComponent("digest-\(UUID().uuidString).synctex")
        defer { try? FileManager.default.removeItem(at: url) }
        let bytes = Data((0..<(3 * (1 << 20) + 17)).map { UInt8(truncatingIfNeeded: $0 &* 31 &+ $0 >> 9) })
        try bytes.write(to: url)
        let expected = SHA256.hash(data: bytes).map { String(format: "%02x", $0) }.joined()

        XCTAssertEqual(try FileDigest.sha256Hex(of: url), expected)
        XCTAssertEqual(try FileDigest.sha256Hex(of: url, chunkSize: 4093), expected)
        XCTAssertEqual(try FileDigest.sha256Hex(of: url, chunkSize: bytes.count), expected)

        try Data().write(to: url)
        XCTAssertNil(try FileDigest.sha256Hex(of: url))
    }
}
#endif
