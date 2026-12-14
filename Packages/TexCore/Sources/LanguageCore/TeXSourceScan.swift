// Every TeX source scanner must agree with TeX, and so with each other, on
// where a line ends, which text TeX reads as literal characters and where a
// comment starts. ProjectFeature, EditorFeature and the Mac app reach this
// one copy through their LanguageCore edge.

/// Where TeX ends a line, which spans it reads verbatim and where a comment
/// starts, on UTF-8 bytes or UTF-16 units: every delimiter TeX looks for
/// is ASCII except a literal's own, which is compared as a whole scalar.
public enum TeXSourceScan {
    /// The length of the line break at `i`: 2 for CRLF, 1 for a lone LF or
    /// a lone CR, 0 when `i` holds no line break.
    @inlinable
    public static func lineBreakLength<C: RandomAccessCollection>(_ b: C, at i: Int) -> Int
    where C.Index == Int, C.Element: UnsignedInteger {
        guard i >= b.startIndex, i < b.endIndex else { return 0 }
        switch b[i] {
        case 10: return 1
        case 13: return i + 1 < b.endIndex && b[i + 1] == 10 ? 2 : 1
        default: return 0
        }
    }

    /// The first line break at or after `i`, or the end of `b`.
    @inlinable
    public static func contentEnd<C: RandomAccessCollection>(_ b: C, from i: Int) -> Int
    where C.Index == Int, C.Element: UnsignedInteger {
        var end = i
        while end < b.endIndex, b[end] != 10, b[end] != 13 { end += 1 }
        return end
    }

    /// The `%` that starts the comment on the line from `i`, or the line's
    /// content end when it has none. A `%` after a backslash (`\%`) or inside
    /// a literal span (see `literalEnd`) is text.
    @inlinable
    public static func commentStart<C: RandomAccessCollection>(_ b: C, from i: Int) -> Int
    where C.Index == Int, C.Element: UnsignedInteger {
        var i = i
        while i < b.endIndex, lineBreakLength(b, at: i) == 0 {
            if b[i] == 37 { return i }
            guard b[i] == 92 else { i += 1; continue }
            let nameStart = i + 1
            var nameEnd = nameStart
            while nameEnd < b.endIndex, isLetter(b[nameEnd]) { nameEnd += 1 }
            if nameEnd > nameStart {
                i = literalEnd(b, name: nameStart..<nameEnd) ?? nameEnd
            } else {
                // A control symbol: the character after the backslash is
                // never a comment, but a line break still ends the line.
                i = lineBreakLength(b, at: nameStart) == 0 ? min(nameStart + 1, b.endIndex) : nameStart
            }
        }
        return i
    }

    /// For the control word whose letters are `name` (just after its
    /// backslash), the end of the literal text TeX reads after it: `\verb`
    /// and `\verb*` with a repeated delimiter, `\lstinline` with an optional
    /// `[...]` argument and a repeated delimiter or `{...}`. An unclosed
    /// literal runs to its line's end, as TeX stops it there. Nil for any
    /// other word, or when no delimiter follows on the line.
    @inlinable
    public static func literalEnd<C: RandomAccessCollection>(_ b: C, name: Range<Int>) -> Int?
    where C.Index == Int, C.Element: UnsignedInteger {
        var i = name.upperBound
        let close: C.Element
        if matches(b, name, "verb") {
            if i < b.endIndex, b[i] == 42 { i += 1 } // *
            guard i < b.endIndex, lineBreakLength(b, at: i) == 0 else { return nil }
            close = b[i]
        } else if matches(b, name, "lstinline") {
            func skipBlanks() { while i < b.endIndex, b[i] == 32 || b[i] == 9 { i += 1 } }
            skipBlanks()
            if i < b.endIndex, b[i] == 91 { // [
                var depth = 0
                i += 1
                while i < b.endIndex, depth > 0 || b[i] != 93 {
                    guard lineBreakLength(b, at: i) == 0 else { return nil }
                    if b[i] == 123 { depth += 1 } else if b[i] == 125, depth > 0 { depth -= 1 }
                    i += 1
                }
                guard i < b.endIndex else { return nil }
                i += 1
                skipBlanks()
            }
            guard i < b.endIndex, lineBreakLength(b, at: i) == 0 else { return nil }
            close = b[i] == 123 ? 125 : b[i]
        } else {
            return nil
        }
        // A non-ASCII delimiter is one scalar of several units; its first
        // unit (a UTF-8 lead byte or a high surrogate) never occurs inside
        // another scalar, so a match from there is a whole-scalar match.
        let open = i
        let width = scalarWidth(b, at: open)
        func closes(_ j: Int) -> Bool {
            b[j] == close && j + width <= b.endIndex && (1..<width).allSatisfy { b[j + $0] == b[open + $0] }
        }
        i += width
        while i < b.endIndex, !closes(i), lineBreakLength(b, at: i) == 0 { i += 1 }
        return i < b.endIndex && closes(i) ? i + width : i
    }

    /// The number of units of the scalar starting at `i`: UTF-8 when the
    /// units are bytes, UTF-16 otherwise.
    @usableFromInline
    static func scalarWidth<C: RandomAccessCollection>(_ b: C, at i: Int) -> Int
    where C.Index == Int, C.Element: UnsignedInteger {
        var end = i + 1
        if MemoryLayout<C.Element>.size == 1 {
            guard b[i] >= 0xC0 else { return 1 }
            while end < b.endIndex, end - i < 4, b[end] & 0xC0 == 0x80 { end += 1 }
        } else if b[i] & 0xFC00 == 0xD800, end < b.endIndex, b[end] & 0xFC00 == 0xDC00 {
            end += 1
        }
        return end - i
    }

    @usableFromInline
    static func isLetter<Unit: UnsignedInteger>(_ unit: Unit) -> Bool {
        (65...90).contains(unit) || (97...122).contains(unit)
    }

    @usableFromInline
    static func matches<C: RandomAccessCollection>(_ b: C, _ range: Range<Int>, _ word: StaticString) -> Bool
    where C.Index == Int, C.Element: UnsignedInteger {
        guard range.count == word.utf8CodeUnitCount else { return false }
        return (0..<range.count).allSatisfy { b[range.lowerBound + $0] == word.utf8Start[$0] }
    }
}
