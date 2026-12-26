import LanguageCore

/// Source questions the editor asks, answered as TeX reads the text: lines
/// end at LF, CRLF or a lone CR, `\%` is text, and `\verb`/`\lstinline`
/// text is literal.
public enum TeXCode {
    /// `line` up to the `%` that starts its comment.
    public static func beforeComment(_ line: Substring) -> Substring {
        let bytes = Array(line.utf8)
        return line[..<line.utf8.index(line.startIndex, offsetBy: TeXSourceScan.commentStart(bytes, from: 0))]
    }

    /// The innermost `\begin{…}` still open at the end of `text`; an `\end`
    /// closes its matching `\begin` and anything left open inside it. Verbatim
    /// environments (built-in and declared) skip to their matching `\end{…}`
    /// or EOF so literal `\begin`/`\end` markers in their body are ignored.
    public static func innermostEnvironment(_ text: String) -> String? {
        let b = Array(text.utf8)
        var open: [String] = []
        var verbatimNames = TeXSourceScan.verbatimEnvironments
        var i = 0
        while i < b.count {
            switch b[i] {
            case 37: // %
                i = TeXSourceScan.contentEnd(b, from: i)
            case 92: // backslash
                let nameStart = i + 1
                var nameEnd = nameStart
                while nameEnd < b.count, (65...90).contains(b[nameEnd]) || (97...122).contains(b[nameEnd]) { nameEnd += 1 }
                guard nameEnd > nameStart else {
                    // A control symbol such as `\%`; a line break after the backslash stays.
                    i = TeXSourceScan.lineBreakLength(b, at: nameStart) == 0 ? nameStart + 1 : nameStart
                    continue
                }
                verbatimNames.formUnion(TeXSourceScan.verbatimDeclaration(b, name: nameStart..<nameEnd))
                if let end = TeXSourceScan.literalEnd(b, name: nameStart..<nameEnd) {
                    i = end
                    continue
                }
                i = nameEnd
                let word = String(decoding: b[nameStart..<nameEnd], as: UTF8.self)
                guard word == "begin" || word == "end", nameEnd < b.count, b[nameEnd] == 123 else { continue }
                var close = nameEnd + 1
                while close < b.count, b[close] != 125, TeXSourceScan.lineBreakLength(b, at: close) == 0 { close += 1 }
                guard close < b.count, b[close] == 125 else { continue }
                let name = String(decoding: b[(nameEnd + 1)..<close], as: UTF8.self)
                if word == "begin" {
                    open.append(name)
                    if verbatimNames.contains(name) {
                        let marker = Array(("\\end{" + name + "}").utf8)
                        if let end = find(marker, in: b, from: close + 1) {
                            open.removeLast()
                            i = end + marker.count
                        } else {
                            i = b.count
                        }
                        continue
                    }
                } else if let match = open.lastIndex(of: name) {
                    open.removeSubrange(match...)
                }
                i = close + 1
            default:
                i += 1
            }
        }
        return open.last
    }

    private static func find(_ needle: [UInt8], in bytes: [UInt8], from start: Int) -> Int? {
        guard !needle.isEmpty, start + needle.count <= bytes.count else { return nil }
        let last = bytes.count - needle.count
        for index in start...last {
            var matched = true
            for offset in 0..<needle.count where bytes[index + offset] != needle[offset] {
                matched = false
                break
            }
            if matched { return index }
        }
        return nil
    }
}
