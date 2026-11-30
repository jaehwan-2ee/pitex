/// The editor color a token takes; whitespace and text share the body color.
public enum HighlightRole: UInt8, Sendable {
    case body, command, comment, brace, environment, math, punctuation
}

/// Lexer output for one UTF-16 text as maximal same-role runs, kept current
/// across edits by re-lexing only from before the edit to the first point
/// where the new lex provably continues exactly like the old one.
///
/// An anchor is a lexing step that follows a step containing a line break.
/// No step reads past the start of the next one except an unmatched math
/// opener, which reads to the end of the text. So lexing restarts at the
/// last anchor before the edit (and not after the first unmatched opener
/// when the edit could close it), and stops at an anchor past the edit where the old lex had an anchor.
/// The lexer's only state, the closers known to be missing, never changes
/// a token: a failed closer search covers every later search for that
/// closer. Anchors always start a run, so the runs are the same as a full
/// lex of the new text produces.
/// shortcut: text without line breaks has one anchor, its start, so every
/// update re-lexes all of it; add anchors elsewhere if such files matter.
public struct HighlightRuns: Equatable, Sendable {
    public struct Run: Equatable, Sendable {
        /// UTF-16 offset; the run ends where the next one starts.
        public var start: Int
        public var role: HighlightRole
        var isAnchor: Bool
    }
    public let dialect: TeXDialect
    public private(set) var runs: [Run] = []
    public private(set) var length: Int
    /// Starts of unmatched \(, \[, $ and $$.
    private var openers: [Int] = []

    public init(_ units: UnsafeBufferPointer<UInt16>, dialect: TeXDialect) {
        self.dialect = dialect
        length = units.count
        let lexed = Self.lex(units, from: 0, dialect: dialect) { _ in false }
        runs = lexed.runs
        openers = lexed.openers
    }

    /// Index of the run that contains UTF-16 `offset` (`offset < length`).
    public func runIndex(containing offset: Int) -> Int {
        var low = 0, high = runs.count
        while high - low > 1 {
            let mid = (low + high) / 2
            if runs[mid].start <= offset { low = mid } else { high = mid }
        }
        return low
    }

    /// Re-lexes after edits. The new text has `newLength` units and differs
    /// from the lexed one only in `[editStart, newLength - unchangedTail)`.
    /// `units(range)` returns the new text's units in `range`. Returns the
    /// new-text range whose runs were rebuilt.
    public mutating func update(editStart: Int, unchangedTail: Int, newLength: Int,
                                units: (Range<Int>) -> [UInt16]) -> Range<Int> {
        let delta = newLength - length
        let editEnd = newLength - unchangedTail
        precondition(editStart >= 0 && editStart <= editEnd && unchangedTail <= length - editStart,
                     "edit outside the lexed text")
        // Restart at the last anchor before the edit, not after an unmatched
        // opener: the steps before it read only unchanged units.
        var restart = 0
        if editStart > 0, !runs.isEmpty {
            var limit = editStart - 1
            // A pure insertion leaves the old search standing where the new
            // one leaves the edit, so the unit after it needs no check.
            let checked = length - unchangedTail == editStart ? editEnd : min(newLength, editEnd + 1)
            if let first = openers.first, first < limit, Self.mayClose(units(editStart - 1..<checked)) {
                limit = first
            }
            var index = runIndex(containing: max(limit, 0))
            while index > 0, !runs[index].isAnchor || runs[index].start > limit { index -= 1 }
            restart = runs[index].start
        }
        let firstReplaced = runs.isEmpty ? 0 : runIndex(containing: restart)
        let oldOpeners = openers.firstIndex { $0 >= restart } ?? openers.count
        func lex(to end: Int) -> (lexed: (runs: [Run], openers: [Int]), stop: Int) {
            var stop = length
            let lexed = units(restart..<end).withUnsafeBufferPointer { buffer in
                Self.lex(buffer, from: restart, dialect: dialect) { position in
                    guard position >= editEnd else { return false }
                    let old = position - delta
                    let index = runIndex(containing: old)
                    guard runs[index].start == old, runs[index].isAnchor else { return false }
                    stop = old
                    return true
                }
            }
            return (lexed, stop)
        }
        // Copying the rest of a long text costs more than lexing a line, so
        // lex a window past the edit first. A window that ends early can cut
        // a math region short: it counts only if it converged without an
        // unmatched opener.
        let window = min(newLength, editEnd + 65_536)
        var (lexed, stop) = lex(to: window)
        if window < newLength, stop == length || !lexed.openers.isEmpty {
            (lexed, stop) = lex(to: newLength)
        }
        let converged = stop < length
        let lastReplaced = converged ? runIndex(containing: stop) : runs.count
        for index in lastReplaced..<runs.count { runs[index].start += delta }
        runs.replaceSubrange(firstReplaced..<lastReplaced, with: lexed.runs)
        let keptOpeners = openers[oldOpeners...].firstIndex { $0 >= stop } ?? openers.count
        for index in keptOpeners..<openers.count { openers[index] += delta }
        openers.replaceSubrange(oldOpeners..<keptOpeners, with: lexed.openers)
        length = newLength
        return restart..<(converged ? stop + delta : newLength)
    }

    /// Whether an edit can match an unmatched opener before it. Closer
    /// searches step over `\` pairs in step with the lexer, and the old ones
    /// found no closer after the opener. With no `\` or `$` from the unit
    /// before the edit through the unit after it, a new search crosses the
    /// edit one unit at a time and rejoins the old one past it.
    private static func mayClose(_ units: [UInt16]) -> Bool {
        units.contains { $0 == 92 || $0 == 36 }
    }

    /// Lexes `units`, the text from UTF-16 offset `base` (an anchor), until
    /// the text ends or `converged(offset)` accepts an anchor.
    private static func lex(_ units: UnsafeBufferPointer<UInt16>, from base: Int, dialect: TeXDialect,
                            converged: (Int) -> Bool) -> (runs: [Run], openers: [Int]) {
        var runs: [Run] = []
        var openers: [Int] = []
        var anchor = true
        var scanned = 0
        DeterministicTeXLexer.scan(units, dialect: dialect, step: { index in
            if index > 0 {
                while scanned < index, units[scanned] != 10, units[scanned] != 13 { scanned += 1 }
                anchor = scanned < index
                scanned = index
                if anchor, converged(base + index) { return false }
            }
            return true
        }) { lexeme, start, end in
            let role: HighlightRole = switch lexeme {
            case .controlSequence: .command
            case .comment: .comment
            case .leftBrace, .rightBrace: .brace
            case .bibEntryMarker, .environmentName: .environment
            case .math: .math
            case .punctuation: .punctuation
            case .whitespace, .text: .body
            }
            if anchor || runs.last?.role != role {
                runs.append(Run(start: base + start, role: role, isAnchor: anchor))
                anchor = false
            }
            // A failed \( or \[ stays a control sequence; a matched $ … $
            // or $$ … $$ is longer than its delimiter.
            let unmatched = switch lexeme {
            case .controlSequence: end - start == 2 && (units[start + 1] == 40 || units[start + 1] == 91)
            case .math: end - start <= 2 && units[start] == 36
            default: false
            }
            if unmatched { openers.append(base + start) }
        }
        return (runs, openers)
    }
}
