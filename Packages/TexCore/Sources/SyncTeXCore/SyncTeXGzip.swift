@_implementationOnly import CSyncTeX
import Foundation

public enum SyncTeXGzip {
    public enum Failure: Error, Equatable, Sendable {
        case openFailed
        case notGzip
        case corruptStream
    }

    /// Decompresses a gzip file in process via zlib, failing closed on plain
    /// (non-gzip) or corrupt streams to match `/usr/bin/gzip -dc`.
    /// When `maxBytes` is set, stops cleanly once that many uncompressed bytes
    /// have been read.
    public static func decompress(at url: URL, maxBytes: Int? = nil) throws -> Data {
        if let maxBytes, maxBytes <= 0 { return Data() }
        let limit = maxBytes.map { size_t($0) } ?? 0
        var bytes: UnsafeMutablePointer<CChar>?
        var length: size_t = 0
        let status = url.withUnsafeFileSystemRepresentation { path -> Int32 in
            guard let path else { return Int32(PITEX_GUNZIP_OPEN_FAILED) }
            return pitex_synctex_gunzip(path, limit, &bytes, &length)
        }
        defer {
            if let bytes { pitex_synctex_free_text(bytes) }
        }
        switch Int(status) {
        case Int(PITEX_GUNZIP_OK):
            guard let bytes, length > 0 else { return Data() }
            return Data(bytes: bytes, count: length)
        case Int(PITEX_GUNZIP_OPEN_FAILED):
            throw Failure.openFailed
        case Int(PITEX_GUNZIP_NOT_GZIP):
            throw Failure.notGzip
        default:
            throw Failure.corruptStream
        }
    }
}
