@_implementationOnly import CSyncTeX
import Foundation

/// A .synctex(.gz) parsed once and queried in process. Each query returns
/// exactly what `synctex view` / `synctex edit` print from
/// "SyncTeX result begin" through "SyncTeX result end", or "" when the CLI
/// prints no result block, so callers keep their CLI-output parsers.
public final class SyncTeXIndex: @unchecked Sendable {
    private let handle: OpaquePointer
    /// The C handle is not thread-safe; every query holds this lock.
    private let lock = NSLock()

    /// Parses the .synctex(.gz) next to the PDF at `outputURL`; nil when it
    /// is missing or unreadable.
    public init?(outputURL: URL) {
        guard let handle = outputURL.withUnsafeFileSystemRepresentation({ pitex_synctex_open($0) }) else { return nil }
        self.handle = handle
    }

    deinit { pitex_synctex_close(handle) }

    /// `synctex view -i line:column:input -o outputLabel`; nil only when out of memory.
    public func view(input: String, line: Int, column: Int, outputLabel: String) -> String? {
        lock.withLock {
            Self.take(pitex_synctex_view(handle, input, Int32(clamping: line), Int32(clamping: column), outputLabel))
        }
    }

    /// `synctex edit -o page:x:y:outputLabel`; nil only when out of memory.
    public func edit(page: Int, x: Double, y: Double, outputLabel: String) -> String? {
        lock.withLock { Self.take(pitex_synctex_edit(handle, Int32(clamping: page), x, y, outputLabel)) }
    }

    /// The `Input:tag:name` records the parse kept, one per line, so a caller
    /// needing the source table never decompresses the file again.
    public var inputLines: String {
        lock.withLock { Self.take(pitex_synctex_inputs(handle)) ?? "" }
    }

    private static func take(_ text: UnsafeMutablePointer<CChar>?) -> String? {
        guard let text else { return nil }
        defer { pitex_synctex_free_text(text) }
        return String(cString: text)
    }
}
