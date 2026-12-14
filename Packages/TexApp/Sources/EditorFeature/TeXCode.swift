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
    /// closes its matching `\begin` and anything left open inside it.
    public static func innermostEnvironment(_ text: String) -> String? {
        let b = Array(text.utf8)
        var open: [String] = []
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
}
