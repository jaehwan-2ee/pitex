import Foundation

/// Edits that rewrite every line of a block of whole lines (Toggle Line
/// Comment, Tab and Shift+Tab on a selection). Lines end where TeX ends
/// them, at LF, CRLF or a lone CR, and each keeps its own terminator.
public enum LineBlock {
    /// `text` cut into physical lines; the last one has an empty terminator
    /// when `text` does not end with one.
    public static func lines(_ text: String) -> [(body: Substring, terminator: Substring)] {
        var lines: [(body: Substring, terminator: Substring)] = []
        let scalars = text.unicodeScalars
        var start = scalars.startIndex, index = start
        while index < scalars.endIndex {
            let scalar = scalars[index]
            guard scalar == "\n" || scalar == "\r" else {
                index = scalars.index(after: index)
                continue
            }
            var end = scalars.index(after: index)
            if scalar == "\r", end < scalars.endIndex, scalars[end] == "\n" { end = scalars.index(after: end) }
            lines.append((text[start..<index], text[index..<end]))
            start = end
            index = end
        }
        if start < scalars.endIndex { lines.append((text[start...], text[text.endIndex...])) }
        return lines
    }

    /// Comments every non-blank line with a leading `%`, or, when each one
    /// already starts with `%` after its indent, removes that `%` and nothing
    /// else, so toggling twice gives back the same text.
    public static func toggledComment(_ block: String) -> String {
        let lines = lines(block)
        func blank(_ body: Substring) -> Bool { body.trimmingCharacters(in: .whitespaces).isEmpty }
        let content = lines.map(\.body).filter { !blank($0) }
        let uncomment = !content.isEmpty && content.allSatisfy { $0.trimmingCharacters(in: .whitespaces).hasPrefix("%") }
        return lines.map { body, terminator -> String in
            guard !blank(body) else { return String(body + terminator) }
            guard uncomment else { return "%" + body + terminator }
            var line = body
            if let percent = line.firstIndex(of: "%") { line.remove(at: percent) }
            return String(line + terminator)
        }.joined()
    }

    /// Indents each non-empty line by `unit`, or outdents it by one leading
    /// tab, else up to `tabWidth` leading spaces.
    public static func shifted(_ block: String, outdent: Bool, unit: String, tabWidth: Int) -> String {
        lines(block).map { body, terminator -> String in
            guard !body.isEmpty else { return String(terminator) }
            guard outdent else { return unit + body + terminator }
            if body.hasPrefix("\t") { return String(body.dropFirst() + terminator) }
            return String(body.dropFirst(body.prefix(max(tabWidth, 1)).prefix { $0 == " " }.count) + terminator)
        }.joined()
    }
}
