#if os(macOS)
import CryptoKit
import Foundation

public enum FileDigest {
    /// The SHA-256 of the file at `url` as lowercase hex, read `chunkSize`
    /// bytes at a time so a large .synctex is never held whole. Nil for an
    /// empty file.
    public static func sha256Hex(of url: URL, chunkSize: Int = 1 << 20) throws -> String? {
        let handle = try FileHandle(forReadingFrom: url)
        defer { try? handle.close() }
        var hasher = SHA256()
        var length = 0
        while let chunk = try handle.read(upToCount: chunkSize), !chunk.isEmpty {
            hasher.update(data: chunk)
            length += chunk.count
        }
        guard length > 0 else { return nil }
        return hasher.finalize().map { String(format: "%02x", $0) }.joined()
    }
}
#endif
