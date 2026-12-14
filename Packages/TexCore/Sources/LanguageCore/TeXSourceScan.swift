// One file, compiled into LanguageCore and, through a symlink, into
// ProjectFeature, whose approved target graph has no edge to LanguageCore.
// Every TeX source scanner must agree with TeX, and so with each other, on
// where a line ends and which text TeX reads as literal characters.

/// Where TeX ends a line and which spans it reads verbatim, on UTF-8 bytes.
enum TeXSourceScan {
    /// The length of the line break at `i`: 2 for CRLF, 1 for a lone LF or
    /// a lone CR, 0 when `i` holds no line break.
    static func lineBreakLength<C: RandomAccessCollection<UInt8>>(_ b: C, at i: Int) -> Int where C.Index == Int {
        guard i >= b.startIndex, i < b.endIndex else { return 0 }
        switch b[i] {
        case 10: return 1
        case 13: return i + 1 < b.endIndex && b[i + 1] == 10 ? 2 : 1
        default: return 0
        }
    }

    /// The first line break at or after `i`, or the end of `b`.
    static func contentEnd<C: RandomAccessCollection<UInt8>>(_ b: C, from i: Int) -> Int where C.Index == Int {
        var end = i
        while end < b.endIndex, b[end] != 10, b[end] != 13 { end += 1 }
        return end
    }

    /// For the control word whose letters are `name` (just after its
    /// backslash), the end of the literal text TeX reads after it: `\verb`
    /// and `\verb*` with a repeated delimiter, `\lstinline` with an optional
    /// `[...]` argument and a repeated delimiter or `{...}`. An unclosed
    /// literal runs to its line's end, as TeX stops it there. Nil for any
    /// other word, or when no delimiter follows on the line.
    static func literalEnd<C: RandomAccessCollection<UInt8>>(_ b: C, name: Range<Int>) -> Int? where C.Index == Int {
        var i = name.upperBound
        let close: UInt8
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
        i += 1
        while i < b.endIndex, b[i] != close, lineBreakLength(b, at: i) == 0 { i += 1 }
        return i < b.endIndex && b[i] == close ? i + 1 : i
    }

    private static func matches<C: RandomAccessCollection<UInt8>>(_ b: C, _ range: Range<Int>, _ word: StaticString) -> Bool where C.Index == Int {
        guard range.count == word.utf8CodeUnitCount else { return false }
        return (0..<range.count).allSatisfy { b[range.lowerBound + $0] == word.utf8Start[$0] }
    }
}
