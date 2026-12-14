/// Bracket matching as TeX reads the source: a bracket in a comment or in
/// `\verb`/`\lstinline` text pairs only with brackets in the same span.
public enum TeXBrackets {
    private static let pairs: [UInt16: (open: UInt16, close: UInt16)] = [
        123: (123, 125), 125: (123, 125), 91: (91, 93), 93: (91, 93), 40: (40, 41), 41: (40, 41),
    ]

    /// The offset of the bracket that pairs with the `{`, `[`, `(` or closer
    /// at `anchor` in `units`, UTF-16 text that starts at a line start.
    /// Only that bracket pair counts. Nil when `anchor` holds no bracket or
    /// its partner is not in `units`.
    public static func partner(in units: [UInt16], at anchor: Int) -> Int? {
        guard anchor >= 0, anchor < units.count, let pair = pairs[units[anchor]] else { return nil }
        // Each bracket of the pair, with the start of the comment or literal
        // holding it, or nil in code.
        var brackets: [(offset: Int, span: Int?)] = []
        func note(_ range: Range<Int>, span: Int?) {
            for j in range where units[j] == pair.open || units[j] == pair.close { brackets.append((j, span)) }
        }
        var i = 0
        while i < units.count {
            if units[i] == 37 {
                let end = TeXSourceScan.contentEnd(units, from: i)
                note(i..<end, span: i)
                i = end
                continue
            }
            guard units[i] == 92 else {
                note(i..<(i + 1), span: nil)
                i += 1
                continue
            }
            var end = i + 1
            while end < units.count, TeXSourceScan.isLetter(units[end]) { end += 1 }
            if end > i + 1, let literal = TeXSourceScan.literalEnd(units, name: (i + 1)..<end) {
                note(end..<literal, span: i)
                i = literal
                continue
            }
            // `\%` and `\\` are skipped whole; `\{` keeps its brace, so
            // `\left\{` still pairs with `\right\}`.
            if end == i + 1, end < units.count, pairs[units[end]] == nil,
               TeXSourceScan.lineBreakLength(units, at: end) == 0 { end += 1 }
            i = end
        }
        guard let at = brackets.firstIndex(where: { $0.offset == anchor }) else { return nil }
        let span = brackets[at].span
        let forward = units[anchor] == pair.open
        let path = forward ? Array(brackets[at...]) : Array(brackets[...at].reversed())
        var depth = 0
        for bracket in path where bracket.span == span {
            depth += units[bracket.offset] == units[anchor] ? 1 : -1
            if depth == 0 { return bracket.offset }
        }
        return nil
    }
}
