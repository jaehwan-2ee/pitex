// Every TeX source scanner must agree with TeX, and so with each other, on
// where a line ends, which text TeX reads as literal characters and where a
// comment starts. ProjectFeature, EditorFeature and the Mac app reach this
// one copy through their LanguageCore edge.

/// Where TeX ends a line, which spans it reads verbatim and where a comment
/// starts, on UTF-8 bytes or UTF-16 units: every delimiter TeX looks for
/// is ASCII except a literal's own, which is compared as a whole scalar.
public enum TeXSourceScan {
    /// Environments whose body TeX (or a listing/code package) reads as
    /// literal text rather than normal LaTeX. Shared across every scanner
    /// (TODOs, language index, equation preview, prose, syntax, export, and
    /// reference updates).
    public static let verbatimEnvironments: Set<String> = [
        "verbatim", "verbatim*",
        "Verbatim", "Verbatim*", "BVerbatim", "BVerbatim*", "LVerbatim", "LVerbatim*", "SaveVerbatim", "VerbatimOut",
        "lstlisting", "lstlisting*",
        "minted", "minted*",
        "comment",
        "filecontents", "filecontents*",
        "alltt",
        "tcblisting", "tcblisting*", "tcbverbatimwrite",
        "luacode", "luacode*",
        "boxedverbatim", "verbatimtab", "spverbatim", "LTXexample", "codehigh", "demohigh",
    ]

    /// Display-level math environments (`math` is the one inline member).
    /// Shared across equation preview, prose scanning, and syntax indexing.
    public static let outerMathEnvironments: [String: Bool] = [
        "math": false, "displaymath": true,
        "equation": true, "equation*": true, "align": true, "align*": true,
        "gather": true, "gather*": true, "multline": true, "multline*": true,
        "flalign": true, "flalign*": true, "alignat": true, "alignat*": true,
        "eqnarray": true, "eqnarray*": true,
    ]

    /// Those that end only at the exact `\end{name}`: fancyvrb, listings,
    /// minted and filecontents print `\end {name}` as text.
    private static let exactEndEnvironments: Set<String> = [
        "Verbatim", "Verbatim*", "BVerbatim", "BVerbatim*", "LVerbatim", "LVerbatim*", "SaveVerbatim", "VerbatimOut",
        "lstlisting", "lstlisting*", "minted", "minted*", "filecontents", "filecontents*",
    ]

    /// Command names whose inline argument(s) `literalEnd` scans as literal text.
    public static let literalCommands: Set<String> = [
        "verb", "Verb", "lstinline", "mintinline", "mint", "SaveVerb", "url", "href", "path", "nolinkurl", "doi",
    ]

    /// True when the ASCII environment name at `range` is in `verbatimEnvironments`.
    @inlinable
    public static func isVerbatimEnvironment<C: RandomAccessCollection>(_ b: C, range: Range<Int>) -> Bool
    where C.Index == Int, C.Element: UnsignedInteger {
        switch range.count {
        case 5: return matches(b, range, "alltt")
        case 6: return matches(b, range, "minted")
        case 7: return matches(b, range, "comment") || matches(b, range, "minted*") || matches(b, range, "luacode")
        case 8: return matches(b, range, "verbatim") || matches(b, range, "Verbatim") || matches(b, range, "luacode*")
            || matches(b, range, "codehigh") || matches(b, range, "demohigh")
        case 9: return matches(b, range, "verbatim*") || matches(b, range, "Verbatim*")
            || matches(b, range, "BVerbatim") || matches(b, range, "LVerbatim")
        case 10: return matches(b, range, "lstlisting") || matches(b, range, "tcblisting")
            || matches(b, range, "BVerbatim*") || matches(b, range, "LVerbatim*")
            || matches(b, range, "spverbatim") || matches(b, range, "LTXexample")
        case 11: return matches(b, range, "lstlisting*") || matches(b, range, "tcblisting*")
            || matches(b, range, "VerbatimOut") || matches(b, range, "verbatimtab")
        case 12: return matches(b, range, "filecontents") || matches(b, range, "SaveVerbatim")
        case 13: return matches(b, range, "filecontents*") || matches(b, range, "boxedverbatim")
        case 16: return matches(b, range, "tcbverbatimwrite")
        default: return false
        }
    }

    /// The verbatim environments the declaration whose control word letters
    /// are `name` defines: `\lstnewenvironment{env}`,
    /// `\DefineVerbatimEnvironment{env}`, `\RecustomVerbatimEnvironment{env}`,
    /// `\newtcblisting[…]{env}`, `\renewtcblisting[…]{env}`,
    /// `\NewTCBListing[…]{env}`, `\RenewTCBListing[…]{env}`,
    /// `\ProvideTCBListing[…]{env}`, `\DeclareTCBListing[…]{env}`, and
    /// `\newminted[env]{lang}` (`env` and `env*`, or `langcode` and
    /// `langcode*` without the option). Empty for any other word.
    public static func verbatimDeclaration<C: RandomAccessCollection>(_ b: C, name: Range<Int>) -> [String]
    where C.Index == Int, C.Element: UnsignedInteger {
        let optional: Bool
        switch name.count {
        case 9 where matches(b, name, "newminted"): optional = true
        case 13 where matches(b, name, "newtcblisting") || matches(b, name, "NewTCBListing"): optional = true
        case 15 where matches(b, name, "renewtcblisting") || matches(b, name, "RenewTCBListing"): optional = true
        case 17 where matches(b, name, "DeclareTCBListing") || matches(b, name, "ProvideTCBListing"): optional = true
        case 17 where matches(b, name, "lstnewenvironment"): optional = false
        case 25 where matches(b, name, "DefineVerbatimEnvironment"): optional = false
        case 27 where matches(b, name, "RecustomVerbatimEnvironment"): optional = false
        default: return []
        }
        let end = min(b.endIndex, name.upperBound + 4096)
        var i = name.upperBound
        func skipBlanks() {
            var sawNewline = false
            while i < end {
                let c = b[i]
                if c == 32 || c == 9 {
                    i += 1
                } else if c == 37 {
                    i = min(end, contentEnd(b, from: i))
                } else if lineBreakLength(b, at: i) > 0 {
                    if sawNewline { break }
                    sawNewline = true
                    i += lineBreakLength(b, at: i)
                } else {
                    break
                }
            }
        }
        /// The trimmed text of the group `open … close` at `i`, moving past it.
        func group(_ open: UInt8, _ close: UInt8) -> String? {
            guard i < end, b[i] == open else { return nil }
            var depth = 0
            var j = i + 1
            while j < end, depth > 0 || b[j] != close {
                if b[j] == 92, j + 1 < end { j += 2; continue }
                if b[j] == 37 { j = min(end, contentEnd(b, from: j)); continue }
                if open == 91, b[j] == 123 { depth += 1 }
                else if open == 91, b[j] == 125, depth > 0 { depth -= 1 }
                else if open == 123, b[j] == 123 { depth += 1 }
                else if open == 123, b[j] == 125, depth > 0 { depth -= 1 }
                j += 1
            }
            guard j < end else { return nil }
            var lower = i + 1, upper = j
            while lower < upper, b[lower] == 32 || b[lower] == 9 || b[lower] == 10 || b[lower] == 13 { lower += 1 }
            while upper > lower, b[upper - 1] == 32 || b[upper - 1] == 9 || b[upper - 1] == 10 || b[upper - 1] == 13 { upper -= 1 }
            i = j + 1
            return MemoryLayout<C.Element>.size == 1
                ? String(decoding: b[lower..<upper].map { UInt8(truncatingIfNeeded: $0) }, as: UTF8.self)
                : String(decoding: b[lower..<upper].map { UInt16(truncatingIfNeeded: $0) }, as: UTF16.self)
        }
        skipBlanks()
        if matches(b, name, "newminted") {
            if let base = group(91, 93) { return base.isEmpty ? [] : [base, base + "*"] }
            guard let language = group(123, 125), !language.isEmpty else { return [] }
            return [language + "code", language + "code*"]
        }
        if optional {
            _ = group(91, 93)
            skipBlanks()
        }
        guard let env = group(123, 125), !env.isEmpty else { return [] }
        return [env]
    }

    /// Returns the range `(start..<end)` of the first `\end{name}` (or `\end {name}`
    /// where the environment allows it) at or after `start` in `b`.
    /// LaTeX's own `verbatim` prints `\end {name}`; the verbatim package ends there, and then an
    /// exact `\end{name}` without a `\begin{name}` before it does not compile. So that one wins.
    /// shortcut: a `verbatim` that prints two such examples ends at the first one; look for the
    /// package in the preamble if a document does that.
    public static func verbatimEnd<C: RandomAccessCollection>(
        _ b: C,
        name: String,
        from start: Int
    ) -> Range<Int>?
    where C.Index == Int, C.Element: UnsignedInteger {
        let nameBytes = Array(name.utf8)
        let n = nameBytes.count
        let allowSpaceBeforeBrace = !exactEndEnvironments.contains(name)
        /// The end of `{name}` after the control word that ends at `i`, blanks before it allowed.
        func group(after i: Int) -> (open: Int, end: Int)? {
            var k = i
            while k < b.endIndex, b[k] == 32 || b[k] == 9 { k += 1 }
            guard k + 2 + n <= b.endIndex, b[k] == 123, b[k + 1 + n] == 125,
                  (0..<n).allSatisfy({ b[k + 1 + $0] == C.Element(nameBytes[$0]) }) else { return nil }
            return (k, k + 2 + n)
        }
        var spaced: Range<Int>?
        var j = start
        while j + 6 + n <= b.endIndex {
            if b[j] == 92 {
                if matches(b, j + 1..<j + 4, "end"), let found = group(after: j + 4) {
                    if found.open == j + 4 { return j..<found.end }
                    if allowSpaceBeforeBrace, spaced == nil { spaced = j..<found.end }
                } else if spaced != nil, j + 6 <= b.endIndex, matches(b, j + 1..<j + 6, "begin"), group(after: j + 6) != nil {
                    return spaced
                }
            }
            j += 1
        }
        return spaced
    }

    /// The document's first line break (`"\r\n"`, `"\r"`, or `"\n"`),
    /// defaulting to `"\n"` when the text has none.
    public static func lineBreak(in source: String) -> String {
        let bytes = source.utf8
        var i = bytes.startIndex
        while i < bytes.endIndex {
            let b = bytes[i]
            if b == 10 { return "\n" }
            if b == 13 {
                let next = bytes.index(after: i)
                return next < bytes.endIndex && bytes[next] == 10 ? "\r\n" : "\r"
            }
            i = bytes.index(after: i)
        }
        return "\n"
    }

    /// `text`, written with LF breaks, with the line break of `source` it goes into.
    public static func matchingLineBreaks(_ text: String, in source: String) -> String {
        let lineBreak = lineBreak(in: source)
        return lineBreak == "\n" ? text : text.replacingOccurrences(of: "\n", with: lineBreak)
    }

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
    /// backslash), the end of the literal text TeX reads after it:
    /// `\verb`/`\verb*` (with optional blanks before the delimiter),
    /// `\Verb`/`\Verb*` (fancyvrb, optional `[...]`), `\lstinline` (optional
    /// `[...]`), `\mintinline` (optional `*`, optional `[...]`, `{lang}`),
    /// `\url`, `\path`, `\nolinkurl`, `\doi`, and `\href`'s first (URL)
    /// argument (optional `[...]`). An unclosed literal runs to its line's
    /// end, as TeX stops it there. Nil for any other word, or when no
    /// delimiter follows on the line.
    @inlinable
    public static func literalEnd<C: RandomAccessCollection>(_ b: C, name: Range<Int>) -> Int?
    where C.Index == Int, C.Element: UnsignedInteger {
        var i = name.upperBound
        func skipBlanks() { while i < b.endIndex, b[i] == 32 || b[i] == 9 { i += 1 } }
        func skipBracketGroup() -> Bool {
            guard i < b.endIndex, b[i] == 91 else { return true }
            var depth = 0
            i += 1
            while i < b.endIndex, depth > 0 || b[i] != 93 {
                guard lineBreakLength(b, at: i) == 0 else { return false }
                if b[i] == 123 { depth += 1 } else if b[i] == 125, depth > 0 { depth -= 1 }
                i += 1
            }
            guard i < b.endIndex else { return false }
            i += 1
            return true
        }
        func scanBracedGroup(escapeBraces: Bool = false) -> Int {
            var depth = 1
            i += 1
            while i < b.endIndex, depth > 0, lineBreakLength(b, at: i) == 0 {
                if escapeBraces, b[i] == 92, i + 1 < b.endIndex, lineBreakLength(b, at: i + 1) == 0 {
                    i += 2
                    continue
                }
                if b[i] == 123 { depth += 1 } else if b[i] == 125 { depth -= 1 }
                i += 1
            }
            return i
        }
        func scanDelimited() -> Int {
            // A non-ASCII delimiter is one scalar of several units; its first
            // unit (a UTF-8 lead byte or a high surrogate) never occurs inside
            // another scalar, so a match from there is a whole-scalar match.
            let open = i
            let close = b[open]
            let width = scalarWidth(b, at: open)
            func closes(_ j: Int) -> Bool {
                b[j] == close && j + width <= b.endIndex && (1..<width).allSatisfy { b[j + $0] == b[open + $0] }
            }
            i += width
            while i < b.endIndex, !closes(i), lineBreakLength(b, at: i) == 0 { i += 1 }
            return i < b.endIndex && closes(i) ? i + width : i
        }
        /// TikZ's `\path` starts with options, a coordinate, a step, an overlay spec, a
        /// keyword or a comment; url's takes a delimiter. A `%` is url's `\path%abc%` only
        /// with a closing `%` on the line, and not a spaced comment (`\path % note`).
        func isUrlPathDelimiter() -> Bool {
            let delimiter = b[i]
            if delimiter == 37 {
                var end = i + 1
                while end < b.endIndex, lineBreakLength(b, at: end) == 0, b[end] != 37 { end += 1 }
                guard end < b.endIndex, lineBreakLength(b, at: end) == 0 else { return false }
                let spaced = i > name.upperBound && i + 1 < b.endIndex && (b[i + 1] == 32 || b[i + 1] == 9)
                return !spaced
            }
            return ![91, 40, 45, 43, 60, 92, 59, 125].contains(delimiter) && !(48...57).contains(delimiter)
        }
        func scanBracedOrDelimited(allowLetterDelimiter: Bool) -> Int? {
            guard i < b.endIndex, lineBreakLength(b, at: i) == 0 else { return nil }
            if b[i] == 123 { return scanBracedGroup() }
            if !allowLetterDelimiter, isLetter(b[i]) { return nil }
            return scanDelimited()
        }

        if matches(b, name, "verb") {
            skipBlanks()
            if i < b.endIndex, b[i] == 42 { i += 1 } // *
            guard i < b.endIndex, lineBreakLength(b, at: i) == 0 else { return nil }
            return scanDelimited()
        } else if matches(b, name, "Verb") {
            skipBlanks()
            if i < b.endIndex, b[i] == 42 { i += 1; skipBlanks() }
            guard skipBracketGroup() else { return nil }
            skipBlanks()
            return scanBracedOrDelimited(allowLetterDelimiter: true)
        } else if matches(b, name, "SaveVerb") {
            skipBlanks()
            guard skipBracketGroup() else { return nil }
            skipBlanks()
            guard i < b.endIndex, b[i] == 123 else { return nil }
            i = scanBracedGroup()
            skipBlanks()
            return scanBracedOrDelimited(allowLetterDelimiter: true)
        } else if matches(b, name, "lstinline") {
            skipBlanks()
            guard skipBracketGroup() else { return nil }
            skipBlanks()
            return scanBracedOrDelimited(allowLetterDelimiter: true)
        } else if matches(b, name, "mintinline") || matches(b, name, "mint") {
            skipBlanks()
            if i < b.endIndex, b[i] == 42 { i += 1; skipBlanks() }
            guard skipBracketGroup() else { return nil }
            skipBlanks()
            guard i < b.endIndex, b[i] == 123 else { return nil }
            i = scanBracedGroup()
            skipBlanks()
            return scanBracedOrDelimited(allowLetterDelimiter: true)
        } else if matches(b, name, "url") || matches(b, name, "path")
                    || matches(b, name, "nolinkurl") || matches(b, name, "doi") {
            skipBlanks()
            if i < b.endIndex, lineBreakLength(b, at: i) == 0, !isUrlPathDelimiter() {
                return nil
            }
            return scanBracedOrDelimited(allowLetterDelimiter: false)
        } else if matches(b, name, "href") {
            skipBlanks()
            guard skipBracketGroup() else { return nil }
            skipBlanks()
            guard i < b.endIndex, b[i] == 123 else { return nil }
            return scanBracedGroup(escapeBraces: true)
        } else {
            return nil
        }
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
