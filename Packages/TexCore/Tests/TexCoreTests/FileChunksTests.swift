import Foundation
import SyncTeXCore
import XCTest
#if canImport(CryptoKit)
import CryptoKit
#endif

final class FileChunksTests: XCTestCase {
    /// MAC-08: a file past one chunk arrives whole and in order at any chunk
    /// size, an empty file has no bytes, and on macOS the chunked SHA-256
    /// SyncTeX binds with equals a one-shot SHA-256 of the file.
    func testChunksCoverTheFileInOrderAndHashLikeOneRead() throws {
        let url = FileManager.default.temporaryDirectory.appendingPathComponent("chunks-\(UUID().uuidString).synctex")
        defer { try? FileManager.default.removeItem(at: url) }
        let bytes = Data((0..<(3 * (1 << 20) + 17)).map { UInt8(truncatingIfNeeded: $0 &* 31 &+ $0 >> 9) })
        try bytes.write(to: url)

        for size in [1 << 20, 4093, bytes.count] {
            var joined = Data()
            var calls = 0
            XCTAssertEqual(try FileChunks.read(url, chunkSize: size) { joined.append($0); calls += 1 }, bytes.count)
            XCTAssertEqual(joined, bytes, "chunk size \(size)")
            XCTAssertEqual(calls, (bytes.count + size - 1) / size, "chunk size \(size)")
        }
        #if canImport(CryptoKit)
        var hasher = SHA256()
        try FileChunks.read(url) { hasher.update(data: $0) }
        XCTAssertEqual(hasher.finalize().map { String(format: "%02x", $0) }.joined(),
                       SHA256.hash(data: bytes).map { String(format: "%02x", $0) }.joined())
        #endif

        try Data().write(to: url)
        XCTAssertEqual(try FileChunks.read(url) { _ in XCTFail("an empty file has no chunk") }, 0)
    }
}
