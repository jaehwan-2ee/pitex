import Foundation

public struct LineCommentEdit: Equatable {
    public var range: NSRange
    public var replacement: String
}

public struct LineIndentEdit: Equatable {
    public var range: NSRange
    public var replacement: String
    public var selection: NSRange
}

enum EditorText {
    static func lineCommentEdit(text: String, selection: NSRange) -> LineCommentEdit {
        let nsText = text as NSString
        let location = min(max(selection.location, 0), nsText.length)
        let length = min(max(selection.length, 0), nsText.length - location)
        let lineRange = nsText.lineRange(for: NSRange(location: location, length: length))
        let block = nsText.substring(with: lineRange)
        let lines = block.components(separatedBy: "\n")
        let contentLines = lines.filter { !$0.trimmingCharacters(in: .whitespaces).isEmpty }
        let allCommented = !contentLines.isEmpty && contentLines.allSatisfy {
            $0.trimmingCharacters(in: .whitespaces).hasPrefix("%")
        }
        let transformed = lines.map { line -> String in
            guard !line.trimmingCharacters(in: .whitespaces).isEmpty else { return line }
            if allCommented {
                guard let percentIndex = line.firstIndex(of: "%") else { return line }
                var result = line
                result.remove(at: percentIndex)
                if result.first == " " { result.removeFirst() }
                return result
            }
            return "%" + line
        }.joined(separator: "\n")
        return LineCommentEdit(range: lineRange, replacement: transformed)
    }

    /// What Tab types at a caret preceded by `lineBeforeCaret`: a tab, or
    /// spaces up to the next multiple of `tabWidth` columns (a tab already
    /// on the line counts to its stop), as GtkSourceView does.
    static func tabInsertion(lineBeforeCaret: String, tabWidth: Int, insertsSpaces: Bool) -> String {
        guard insertsSpaces else { return "\t" }
        let width = max(tabWidth, 1)
        let column = lineBeforeCaret.reduce(0) { column, character in
            character == "\t" ? (column / width + 1) * width : column + 1
        }
        return String(repeating: " ", count: width - column % width)
    }

    /// What Return types: a newline plus the leading whitespace of the
    /// caret's line up to the caret (auto-indent, as GtkSourceView does).
    static func newlineInsertion(lineBeforeCaret: String) -> String {
        "\n" + lineBeforeCaret.prefix { $0 == " " || $0 == "\t" }
    }

    /// Indents (or outdents) every line touched by `selection` by one tab,
    /// or `tabWidth` spaces when `insertsSpaces`. Outdent removes one leading
    /// tab, else up to `tabWidth` leading spaces.
    static func lineIndentEdit(text: String, selection: NSRange, outdent: Bool, tabWidth: Int = 4,
                               insertsSpaces: Bool = false) -> LineIndentEdit {
        let unit = insertsSpaces ? String(repeating: " ", count: max(tabWidth, 1)) : "\t"
        let nsText = text as NSString
        let location = min(max(selection.location, 0), nsText.length)
        let length = min(max(selection.length, 0), nsText.length - location)
        let clamped = NSRange(location: location, length: length)
        let lineRange = nsText.lineRange(for: clamped)
        let replacement = nsText.substring(with: lineRange).components(separatedBy: "\n").map { line -> String in
            guard !line.trimmingCharacters(in: .newlines).isEmpty else { return line }
            guard outdent else { return unit + line }
            if line.hasPrefix("\t") { return String(line.dropFirst()) }
            return String(line.dropFirst(line.prefix(max(tabWidth, 1)).prefix { $0 == " " }.count))
        }.joined(separator: "\n")
        let newLength = (replacement as NSString).length
        // A multi-line selection becomes the whole shifted block so Tab can repeat.
        if nsText.rangeOfCharacter(from: .newlines, options: [], range: clamped).location != NSNotFound {
            return LineIndentEdit(range: lineRange, replacement: replacement,
                                  selection: NSRange(location: lineRange.location, length: newLength))
        }
        let delta = newLength - lineRange.length
        let start = max(lineRange.location, location + delta)
        let end = max(lineRange.location, NSMaxRange(clamped) + delta)
        return LineIndentEdit(range: lineRange, replacement: replacement,
                              selection: NSRange(location: start, length: end - start))
    }

    static func clampedCharacterRange(start: Int, end: Int, limit: Int) -> NSRange? {
        guard limit >= 0 else { return nil }
        let lower = min(max(start, 0), limit)
        let upper = min(max(end, 0), limit)
        guard upper > lower else { return nil }
        return NSRange(location: lower, length: upper - lower)
    }
}

extension NSString {
    /// A native UTF-8 copy of this string. `makeContiguousUTF8()` on a
    /// bridged text-storage string transcodes one unit at a time (about
    /// 18 ms per MB); one bulk UTF-16 copy and decode costs about 1 ms per MB.
    public func nativeCopy() -> String {
        let count = length
        guard count > 0 else { return "" }
        let units = UnsafeMutableBufferPointer<unichar>.allocate(capacity: count)
        defer { units.deallocate() }
        getCharacters(units.baseAddress!, range: NSRange(location: 0, length: count))
        return String(decoding: units, as: UTF16.self)
    }
}
