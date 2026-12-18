/// A `% TODO:` or `% DONE:` marker inside a comment TeX reads as one.
public struct TodoComment: Hashable, Sendable {
    /// 1-based line, counted where TeX ends lines: LF, CRLF or a lone CR.
    public let line: Int
    public let done: Bool
    /// UTF-8 offsets into the scanned text: the `%` before the keyword,
    /// the keyword with its colon, and the rest of the line up to its line
    /// break.
    public let percent: Int
    public let keyword: Range<Int>
    public let tail: Range<Int>
    /// The tail without its leading spaces and tabs.
    public let text: String
}

/// What a sidebar row does to its marker's line.
public enum TodoEdit: Hashable, Sendable {
    case toggleDone
    case rename(String)
    case delete
}

/// Finds TODO markers where TeX sees a comment: a `%` that no backslash
/// escapes (`\%` is a percent sign, `\\%` a line break then a comment),
/// outside `\verb` and `\lstinline` text and verbatim environments. The sidebar lists these
/// and edits only these, so a percent sign in typeset text is never cut.
public enum TodoComments {
    /// Every marker in file order, at most one per line: the first `%` in
    /// a comment that `TODO:` or `DONE:` follows after spaces or tabs.
    public static func scan(_ source: String) -> [TodoComment] {
        if let result = source.utf8.withContiguousStorageIfAvailable(scan) {
            return result
        }
        return Array(source.utf8).withUnsafeBufferPointer(scan)
    }

    /// The change `edit` makes to the marker listed at `line` with `done`
    /// and `text`: the UTF-8 range of that whole line, its line break
    /// included, and what replaces it. Nil unless the line still holds that
    /// marker in a real comment; everything before the comment is kept.
    public static func edit(
        _ edit: TodoEdit, line: Int, done: Bool, text: String, in source: String
    ) -> (range: Range<Int>, replacement: String)? {
        guard let marker = scan(source).first(where: { $0.line == line }),
              marker.done == done, marker.text == text else { return nil }
        let bytes = Array(source.utf8)
        func string(_ range: Range<Int>) -> String { String(decoding: bytes[range], as: UTF8.self) }
        var start = marker.percent
        while start > 0, bytes[start - 1] != 10, bytes[start - 1] != 13 { start -= 1 }
        let end = marker.tail.upperBound + TeXSourceScan.lineBreakLength(bytes, at: marker.tail.upperBound)
        let terminator = string(marker.tail.upperBound..<end)
        let content: String
        switch edit {
        case .delete:
            var code = string(start..<marker.percent)
            if code.allSatisfy({ $0 == " " || $0 == "\t" }) {
                // Deleting a whole line between a lone CR and a following LF would merge
                // them into one CRLF break and swallow the empty line after the TODO.
                if start > 0, bytes[start - 1] == 13, end < bytes.count, bytes[end] == 10 {
                    return ((start - 1)..<end, "\r\n")
                }
                return (start..<end, "")
            }
            if code.last == " " || code.last == "\t" {
                while code.last == " " || code.last == "\t" { code.removeLast() }
            } else {
                // Code ending at the `%` must not gain the line break's space.
                code += "%"
            }
            content = code
        case .toggleDone:
            content = string(start..<marker.keyword.lowerBound) + (done ? "TODO:" : "DONE:")
                + string(marker.keyword.upperBound..<marker.tail.upperBound)
        case .rename(let text):
            content = string(start..<marker.tail.lowerBound) + (text.isEmpty ? "" : " " + text)
        }
        return (start..<end, content + terminator)
    }

    /// Appends `% TODO: ` at the end of `source`, keeping its line ending
    /// (CRLF, lone CR, or LF) and not adding an extra blank line when `source`
    /// already ends with a line break.
    public static func appendingTodo(to source: String) -> String {
        let lineEnding = TeXSourceScan.lineBreak(in: source)
        let lastByte = source.utf8.last
        let needsSeparator = lastByte != nil && lastByte != 10 && lastByte != 13
        return source + (needsSeparator ? lineEnding : "") + "% TODO: " + lineEnding
    }

    private static func scan(_ b: UnsafeBufferPointer<UInt8>) -> [TodoComment] {
        let count = b.count
        var items: [TodoComment] = []
        var line = 1
        var i = 0
        func isLetter(_ byte: UInt8) -> Bool { (byte >= 65 && byte <= 90) || (byte >= 97 && byte <= 122) }
        func isBlank(_ byte: UInt8) -> Bool { byte == 32 || byte == 9 }
        func equals(_ start: Int, _ end: Int, _ word: StaticString) -> Bool {
            guard end - start == word.utf8CodeUnitCount else { return false }
            return (0..<word.utf8CodeUnitCount).allSatisfy { b[start + $0] == word.utf8Start[$0] }
        }
        func string(_ start: Int, _ end: Int) -> String {
            String(decoding: UnsafeBufferPointer(rebasing: b[start..<end]), as: UTF8.self)
        }
        /// The first marker in the comment `start..<end`.
        func marker(_ start: Int, _ end: Int) -> TodoComment? {
            for percent in start..<end where b[percent] == 37 {
                var cursor = percent + 1
                while cursor < end, isBlank(b[cursor]) { cursor += 1 }
                guard cursor + 5 <= end, b[cursor + 4] == 58 else { continue }
                let done: Bool
                if equals(cursor, cursor + 4, "TODO") { done = false }
                else if equals(cursor, cursor + 4, "DONE") { done = true }
                else { continue }
                var body = cursor + 5
                while body < end, isBlank(b[body]) { body += 1 }
                return TodoComment(
                    line: line, done: done, percent: percent,
                    keyword: cursor..<cursor + 5, tail: cursor + 5..<end, text: string(body, end)
                )
            }
            return nil
        }

        while i < count {
            switch b[i] {
            case 10, 13:
                line += 1
                i += TeXSourceScan.lineBreakLength(b, at: i)
            case 37:
                let end = TeXSourceScan.contentEnd(b, from: i)
                if let item = marker(i, end) { items.append(item) }
                i = end
            case 92:
                i += 1
                guard i < count else { break }
                guard isLetter(b[i]) else {
                    // A control symbol: `\%`, `\\`, `\{`. A line break stays for the line count.
                    if TeXSourceScan.lineBreakLength(b, at: i) == 0 { i += 1 }
                    continue
                }
                let nameStart = i
                while i < count, isLetter(b[i]) { i += 1 }
                if let end = TeXSourceScan.literalEnd(b, name: nameStart..<i) {
                    i = end
                } else if equals(nameStart, i, "begin") {
                    var open = i
                    while open < count, isBlank(b[open]) { open += 1 }
                    guard open < count, b[open] == 123 else { continue }
                    var close = open + 1
                    while close < count, b[close] != 125, TeXSourceScan.lineBreakLength(b, at: close) == 0 { close += 1 }
                    guard close < count, b[close] == 125,
                          TeXSourceScan.verbatimEnvironments.contains(string(open + 1, close)) else { continue }
                    let marker = Array(("\\end{" + string(open + 1, close) + "}").utf8)
                    var j = close + 1
                    while j < count {
                        if b[j] == 13 || (b[j] == 10 && b[j - 1] != 13) { line += 1 }
                        if b[j] == 92, j + marker.count <= count,
                           (1..<marker.count).allSatisfy({ b[j + $0] == marker[$0] }) {
                            j += marker.count
                            break
                        }
                        j += 1
                    }
                    i = min(j, count)
                }
            default:
                i += 1
            }
        }
        return items
    }
}
