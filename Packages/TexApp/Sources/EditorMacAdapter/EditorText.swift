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

/// What a typed delimiter or Backspace does instead of the default edit.
/// Mirrors Rust `editor_feature::auto_pair::PairAction`.
public enum PairAction: Equatable {
    /// Replace the selection with `open`, the selection, then `close`. The
    /// wrapped text stays selected; an empty selection leaves the caret
    /// between the pair.
    case surround(open: String, close: String)
    /// Move the caret past the next character instead of typing it.
    case typeOver
    /// A closer typed after a backslash, with the same escaped closer next
    /// (`\[x\‸\]` then `]`): drop the typed backslash and move the caret past
    /// the escaped closer that follows.
    case typeOverEscaped
    /// Delete the character before the caret and `after` UTF-16 units after it.
    case deletePair(after: Int)
}

/// A replacement and the selection to show after it.
public struct SelectionEdit: Equatable, Sendable {
    public var range: NSRange
    public var replacement: String
    public var selection: NSRange
}

/// One Format menu entry. `key` is the ⌘⇧ (Ctrl+Shift) letter.
public struct SurroundCommand: Sendable {
    public let title: String
    public let prefix: String
    public let suffix: String
    public let key: Character?

    public static let format: [SurroundCommand] = [
        SurroundCommand(title: "command.format_bold", prefix: "\\textbf{", suffix: "}", key: "b"),
        SurroundCommand(title: "command.format_italic", prefix: "\\textit{", suffix: "}", key: "i"),
        SurroundCommand(title: "command.format_emphasis", prefix: "\\emph{", suffix: "}", key: "e"),
        SurroundCommand(title: "command.format_typewriter", prefix: "\\texttt{", suffix: "}", key: nil),
        SurroundCommand(title: "command.format_underline", prefix: "\\underline{", suffix: "}", key: nil),
        SurroundCommand(title: "command.format_inline_math", prefix: "$", suffix: "$", key: "m"),
        SurroundCommand(title: "command.format_display_math", prefix: "\\[\n", suffix: "\n\\]", key: nil)
    ]
}

enum EditorText {
    /// Wraps the selection in `prefix`/`suffix` and keeps it selected; an
    /// empty selection leaves the caret between them. A selection already
    /// wrapped (from outside or inside) is unwrapped.
    static func surroundEdit(text: String, selection: NSRange, prefix: String, suffix: String) -> SelectionEdit {
        let nsText = text as NSString
        let start = min(max(selection.location, 0), nsText.length)
        let end = min(max(NSMaxRange(selection), start), nsText.length)
        let (prefixLength, suffixLength) = ((prefix as NSString).length, (suffix as NSString).length)
        let inner = nsText.substring(with: NSRange(location: start, length: end - start))
        if start >= prefixLength, end + suffixLength <= nsText.length,
           nsText.substring(with: NSRange(location: start - prefixLength, length: prefixLength)) == prefix,
           nsText.substring(with: NSRange(location: end, length: suffixLength)) == suffix,
           canUnwrap(inner, prefix: prefix, suffix: suffix) {
            let at = start - prefixLength
            return SelectionEdit(range: NSRange(location: at, length: end + suffixLength - at), replacement: inner,
                                 selection: NSRange(location: at, length: end - start))
        }
        let innerText = inner as NSString
        if innerText.length >= prefixLength + suffixLength, inner.hasPrefix(prefix), inner.hasSuffix(suffix) {
            let body = innerText.substring(with: NSRange(location: prefixLength,
                                                         length: innerText.length - prefixLength - suffixLength))
            if canUnwrap(body, prefix: prefix, suffix: suffix) {
                return SelectionEdit(range: NSRange(location: start, length: end - start), replacement: body,
                                     selection: NSRange(location: start, length: (body as NSString).length))
            }
        }
        return SelectionEdit(range: NSRange(location: start, length: end - start), replacement: prefix + inner + suffix,
                             selection: NSRange(location: start + prefixLength, length: end - start))
    }

    /// Unwrapping `\textbf{a} and \textbf{b}`, `$a$ and $b$`, or `\[\na\n\] and \[\nb\n\]` would break both groups.
    private static func canUnwrap(_ body: String, prefix: String, suffix: String) -> Bool {
        var depth = 0
        for unit in body.utf16 {
            if unit == 0x7B { depth += 1 } else if unit == 0x7D { depth -= 1 }
            if depth < 0 { return false }
        }
        guard depth == 0 else { return false }
        if prefix == suffix {
            return prefix.isEmpty || !body.contains(prefix)
        }
        if suffix != "}", !prefix.isEmpty, !suffix.isEmpty {
            let units = Array(body.utf16)
            let pUnits = Array(prefix.utf16)
            let sUnits = Array(suffix.utf16)
            var pairDepth = 0
            var i = 0
            while i < units.count {
                if i + pUnits.count <= units.count, units[i..<(i + pUnits.count)].elementsEqual(pUnits) {
                    pairDepth += 1
                    i += pUnits.count
                } else if i + sUnits.count <= units.count, units[i..<(i + sUnits.count)].elementsEqual(sUnits) {
                    pairDepth -= 1
                    if pairDepth < 0 { return false }
                    i += sUnits.count
                } else {
                    i += 1
                }
            }
            return pairDepth == 0
        }
        return true
    }

    private static let listEnvironments: Set<String> = ["itemize", "enumerate", "description"]

    /// Return after `\item` on a line inside an itemize, enumerate or
    /// description continues the list with the same indentation; on an
    /// empty `\item` it clears the marker instead and adds no line, which
    /// ends the list (LaTeX Workshop). Nil = plain newline.
    static func listItemNewline(text: String, caret: Int) -> SelectionEdit? {
        let nsText = text as NSString
        guard caret >= 0, caret <= nsText.length else { return nil }
        var lineStart = 0, lineEnd = 0
        nsText.getLineStart(&lineStart, end: nil, contentsEnd: &lineEnd, for: NSRange(location: caret, length: 0))
        var markerStart = lineStart
        while markerStart < lineEnd, [0x20, 0x09].contains(nsText.character(at: markerStart)) { markerStart += 1 }
        let markerEnd = markerStart + 5
        guard markerEnd <= caret, nsText.substring(with: NSRange(location: markerStart, length: 5)) == "\\item",
              markerEnd == lineEnd || !(0x41...0x5A ~= nsText.character(at: markerEnd) || 0x61...0x7A ~= nsText.character(at: markerEnd)),
              let environment = innermostEnvironment(nsText, before: caret), listEnvironments.contains(environment)
        else { return nil }
        let rest = nsText.substring(with: NSRange(location: markerEnd, length: lineEnd - markerEnd))
        if rest.trimmingCharacters(in: .whitespaces).isEmpty {
            return SelectionEdit(range: NSRange(location: markerStart, length: lineEnd - markerStart), replacement: "",
                                 selection: NSRange(location: markerStart, length: 0))
        }
        let insert = "\n" + nsText.substring(with: NSRange(location: lineStart, length: markerStart - lineStart)) + "\\item "
        let caretAfter = caret + (insert as NSString).length
        return SelectionEdit(range: NSRange(location: caret, length: 0), replacement: insert,
                             selection: NSRange(location: caretAfter, length: 0))
    }

    /// The innermost `\begin{…}` still open before `end`, skipping `%`
    /// comments; an `\end` closes its matching `\begin` and anything left open inside it.
    private static func innermostEnvironment(_ text: NSString, before end: Int) -> String? {
        var open: [String] = []
        var index = 0
        while index < end {
            switch text.character(at: index) {
            case 0x25: // %
                while index < end, text.character(at: index) != 0x0A { index += 1 }
            case 0x5C: // backslash
                let tail = NSRange(location: index + 1, length: end - index - 1)
                let begin = text.range(of: "begin{", options: .anchored, range: tail)
                let group = begin.location != NSNotFound ? begin : text.range(of: "end{", options: .anchored, range: tail)
                if group.location != NSNotFound {
                    let nameRange = NSRange(location: NSMaxRange(group), length: end - NSMaxRange(group))
                    let close = text.rangeOfCharacter(from: CharacterSet(charactersIn: "}\n"), options: [], range: nameRange)
                    if close.location != NSNotFound, text.character(at: close.location) == 0x7D {
                        let name = text.substring(with: NSRange(location: nameRange.location, length: close.location - nameRange.location))
                        if begin.location != NSNotFound {
                            open.append(name)
                        } else if let match = open.lastIndex(of: name) {
                            open.removeSubrange(match...)
                        }
                        index = close.location + 1
                        continue
                    }
                }
                // Skips the escaped character, so `\%` starts no comment.
                index += 2
            default:
                index += 1
            }
        }
        return open.last
    }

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

    /// Auto-closing of `{}`, `[]`, `()`, `$$`, `\(\)`, `\[\]` and `\{\}`
    /// for typing `typed` over `selected`, or nil to type it normally.
    /// `before` and `after` are the caret line's text around the selection.
    /// Mirrors Rust `editor_feature::auto_pair::typed`; both run
    /// `Fixtures/editor/auto-pair.json`.
    static func pairAction(before: String, selected: String, after: String, typed: Character) -> PairAction? {
        let escaped = endsEscaped(before)
        if !selected.isEmpty {
            guard !escaped, let close = closer(for: typed, escaped: false) else { return nil }
            return .surround(open: String(typed), close: close)
        }
        if "}])".contains(typed), !escaped, after.first == typed { return .typeOver }
        if typed == "$", !escaped, after.first == "$" {
            // The next `$` closes this formula only when the line's `$` balance;
            // otherwise it opens another one and this `$` is typed.
            return unescapedDollars(before) % 2 == 1 && unescapedDollars(after) % 2 == 1 ? .typeOver : nil
        }
        if "}])".contains(typed), escaped, after.hasPrefix("\\" + String(typed)) { return .typeOverEscaped }
        // `\begin{` is closed with its `\end{…}` by environment completion.
        if typed == "{", before.hasSuffix("\\begin") { return nil }
        // shortcut: inline math is counted on the caret line only; upgrade if `$…$` spanning lines matters.
        if typed == "$", unescapedDollars(before) % 2 == 1 { return nil }
        guard let close = closer(for: typed, escaped: escaped), pairs(before: after) else { return nil }
        return .surround(open: String(typed), close: close)
    }

    /// Backspace with an empty selection: removes an empty pair, else nil.
    static func backspacePairAction(before: String, after: String) -> PairAction? {
        guard let open = before.last,
              let close = closer(for: open, escaped: endsEscaped(String(before.dropLast()))),
              after.hasPrefix(close) else { return nil }
        return .deletePair(after: close.utf16.count)
    }

    private static func closer(for open: Character, escaped: Bool) -> String? {
        switch (open, escaped) {
        case ("{", false): "}"
        case ("[", false): "]"
        case ("(", false): ")"
        case ("$", false): "$"
        case ("{", true): "\\}"
        case ("[", true): "\\]"
        case ("(", true): "\\)"
        default: nil
        }
    }

    /// A pair opens only before whitespace, the line end, or a closer.
    private static func pairs(before after: String) -> Bool {
        guard let next = after.first else { return true }
        return next.isWhitespace || ")]}$,.;:".contains(next)
            || ["\\)", "\\]", "\\}"].contains { after.hasPrefix($0) }
    }

    /// An odd run of backslashes escapes the next character.
    private static func endsEscaped(_ text: String) -> Bool {
        text.reversed().prefix { $0 == "\\" }.count % 2 == 1
    }

    private static func unescapedDollars(_ text: String) -> Int {
        var count = 0, backslashes = 0
        for character in text {
            if character == "$", backslashes % 2 == 0 { count += 1 }
            backslashes = character == "\\" ? backslashes + 1 : 0
        }
        return count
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
