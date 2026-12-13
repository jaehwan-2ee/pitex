import Foundation

public enum FileChunks {
    /// Calls `body` with the file's bytes in order, `chunkSize` at a time,
    /// so a large .synctex is never held whole. Returns the byte count.
    @discardableResult
    public static func read(_ url: URL, chunkSize: Int = 1 << 20, _ body: (Data) throws -> Void) throws -> Int {
        let handle = try FileHandle(forReadingFrom: url)
        defer { try? handle.close() }
        var length = 0
        while let chunk = try handle.read(upToCount: chunkSize), !chunk.isEmpty {
            try body(chunk)
            length += chunk.count
        }
        return length
    }
}
