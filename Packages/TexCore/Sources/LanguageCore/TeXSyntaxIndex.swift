/// The editor color a token takes; whitespace and text share the body color.
public enum HighlightRole: UInt8, Sendable {
    case body, command, comment, brace, environment, math, punctuation
}

/// What the editor needs from the lexer for one UTF-16 text (colors, fold
/// commands, the prose the spell checker may mark), kept current across
/// edits by re-lexing only from before the edit to the first point where
/// the new lex provably continues exactly like the old one.
///
/// An anchor is a lexing step that follows a step containing a line break.
/// No step reads past the start of the next one except an unmatched math
/// opener or `\verb` delimiter search, which read on to the end of the text.
/// So lexing restarts at the last anchor before the edit (not after the
/// first unmatched opener when the edit could close it, nor inside a `\verb`
/// whose delimiter search the edit could change), and stops at an anchor
/// past the edit where the old lex had an anchor with the same prose state.
/// The lexer's own state, the closers known to be missing, never changes a
/// token: a failed closer search covers every later search for that closer.
/// Anchors always start a run, so every list is the same as a full lex of
/// the new text produces.
/// shortcut: text without line breaks has one anchor, its start, so every
/// update re-lexes all of it; add anchors elsewhere if such files matter.
public struct TeXSyntaxIndex: Equatable, Sendable {
    public struct Run: Equatable, Sendable {
        /// UTF-16 offset; the run ends where the next one starts.
        public var start: Int
        public var role: HighlightRole
        var isAnchor: Bool
    }

    /// A `\begin{name}`, `\end{name}` or sectioning command.
    public struct OutlineMark: Equatable, Sendable {
        public enum Kind: Equatable, Sendable {
            case begin(String), end(String)
            /// 0 for `\part` through 5 for `\paragraph`.
            case section(Int)
        }
        /// UTF-16 offset of the control sequence.
        public var start: Int
        public var kind: Kind

        public init(start: Int, kind: Kind) {
            self.start = start; self.kind = kind
        }
    }

    public let dialect: TeXDialect
    public private(set) var runs: [Run] = []
    public private(set) var length: Int
    public private(set) var outline: [OutlineMark] = []
    /// Starts of unmatched \(, \[, $ and $$.
    private var openers: [Int] = []
    /// Starts of `\verb` whose delimiter never comes.
    private var openVerbs: [Int] = []
    /// Text tokens `ProseText` keeps, before the document limits.
    private var proseTokens: [Range<Int>] = []
    /// Environment-name starts of `\begin{document}` and `\end{document}`
    /// outside verbatim text.
    private var documentBegins: [Int] = []
    private var documentEnds: [Int] = []
    /// Every anchor with the prose state the text before it leaves.
    private var anchors: [Anchor] = []

    public init(_ units: UnsafeBufferPointer<UInt16>, dialect: TeXDialect) {
        self.dialect = dialect
        length = units.count
        let lexed = Self.lex(units, from: 0, total: units.count, dialect: dialect, state: ProseState()) { _, _ in false }
        runs = lexed.runs
        outline = lexed.outline
        openers = lexed.openers
        openVerbs = lexed.openVerbs
        proseTokens = lexed.prose
        documentBegins = lexed.documentBegins
        documentEnds = lexed.documentEnds
        anchors = lexed.anchors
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

    /// The ranges `ProseText.ranges` reports, in UTF-16 offsets.
    public var proseRanges: [Range<Int>] {
        let window = proseWindow
        return proseTokens.filter { $0.lowerBound > window.lowerBound && $0.lowerBound < window.upperBound }
    }

    /// Whether `range` lies inside one prose range.
    public func isProse(_ range: Range<Int>) -> Bool {
        let window = proseWindow
        let index = Self.firstIndex(in: proseTokens, atOrAfter: range.lowerBound + 1, \.lowerBound) - 1
        guard index >= 0 else { return false }
        let token = proseTokens[index]
        return token.lowerBound > window.lowerBound && token.lowerBound < window.upperBound
            && range.upperBound <= token.upperBound
    }

    /// Prose starts after the last `\begin{document}` before the first
    /// `\end{document}`, and stops there.
    private var proseWindow: Range<Int> {
        let end = documentEnds.first ?? Int.max
        let begin = documentBegins.last { $0 < end } ?? -1
        return begin..<end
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
        // Restart at the last anchor before the edit whose earlier steps
        // read only unchanged units.
        var restart = 0
        var state = ProseState()
        if editStart > 0, !anchors.isEmpty {
            var limit = editStart - 1
            // A pure insertion leaves the old search standing where the new
            // one leaves the edit, so the unit after it needs no check.
            let checked = length - unchangedTail == editStart ? editEnd : min(newLength, editEnd + 1)
            if let first = openers.first, first < limit, Self.mayClose(units(editStart - 1..<checked)) {
                limit = first
            }
            if let first = openVerbs.first { limit = min(limit, first) }
            var index = Self.firstIndex(in: anchors, atOrAfter: limit + 1, \.start) - 1
            // A `\verb` delimiter search the edit could change: it read up to
            // the unit after the delimiter, which may pair with it.
            while index > 0, anchors[index].state.skip(from: anchors[index].start) >= editStart { index -= 1 }
            restart = anchors[index].start
            state = anchors[index].state
            state.skipUntil = state.skip(from: restart)
        }
        func lex(to end: Int) -> (lexed: Lexed, stop: Int) {
            var stop = length
            let lexed = units(restart..<end).withUnsafeBufferPointer { buffer in
                Self.lex(buffer, from: restart, total: newLength, dialect: dialect, state: state) { position, state in
                    guard position >= editEnd else { return false }
                    let old = position - delta
                    let index = Self.firstIndex(in: anchors, atOrAfter: old, \.start)
                    guard index < anchors.count, anchors[index].start == old,
                          anchors[index].state == state.stored(at: position) else { return false }
                    stop = old
                    return true
                }
            }
            return (lexed, stop)
        }
        // Copying the rest of a long text costs more than lexing a line, so
        // lex a window past the edit first. A window that ends early can cut
        // a math region or `\verb` search short: it counts only if it
        // converged without either left open.
        let window = min(newLength, editEnd + 65_536)
        var (lexed, stop) = lex(to: window)
        if window < newLength, stop == length || !lexed.openers.isEmpty || !lexed.openVerbs.isEmpty {
            (lexed, stop) = lex(to: newLength)
        }
        let converged = stop < length
        let firstRun = runs.isEmpty ? 0 : runIndex(containing: restart)
        let lastRun = converged ? runIndex(containing: stop) : runs.count
        for index in lastRun..<runs.count { runs[index].start += delta }
        runs.replaceSubrange(firstRun..<lastRun, with: lexed.runs)
        // Unconverged, everything from the restart on was replaced, including
        // the anchor an empty text keeps at its end.
        let end = converged ? stop : Int.max
        Self.splice(&outline, \.start, restart, end, delta, lexed.outline)
        Self.splice(&openers, \.self, restart, end, delta, lexed.openers)
        Self.splice(&openVerbs, \.self, restart, end, delta, lexed.openVerbs)
        Self.splice(&proseTokens, \.lowerBound, restart, end, delta, lexed.prose) { $0 = ($0.lowerBound + $1)..<($0.upperBound + $1) }
        Self.splice(&documentBegins, \.self, restart, end, delta, lexed.documentBegins)
        Self.splice(&documentEnds, \.self, restart, end, delta, lexed.documentEnds)
        Self.splice(&anchors, \.start, restart, end, delta, lexed.anchors)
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

    private static func firstIndex<T>(in items: [T], atOrAfter position: Int, _ key: KeyPath<T, Int>) -> Int {
        var low = 0, high = items.count
        while low < high {
            let mid = (low + high) / 2
            if items[mid][keyPath: key] < position { low = mid + 1 } else { high = mid }
        }
        return low
    }

    /// Replaces the items positioned in `restart..<stop` with `fresh` and
    /// moves the ones after by `delta`.
    private static func splice<T>(_ items: inout [T], _ key: WritableKeyPath<T, Int>, _ restart: Int, _ stop: Int,
                                  _ delta: Int, _ fresh: [T]) {
        let first = firstIndex(in: items, atOrAfter: restart, key)
        let last = firstIndex(in: items, atOrAfter: stop, key)
        if delta != 0 { for index in last..<items.count { items[index][keyPath: key] += delta } }
        items.replaceSubrange(first..<last, with: fresh)
    }

    private static func splice(_ items: inout [Range<Int>], _ key: KeyPath<Range<Int>, Int>, _ restart: Int, _ stop: Int,
                               _ delta: Int, _ fresh: [Range<Int>], move: (inout Range<Int>, Int) -> Void) {
        let first = firstIndex(in: items, atOrAfter: restart, key)
        let last = firstIndex(in: items, atOrAfter: stop, key)
        if delta != 0 { for index in last..<items.count { move(&items[index], delta) } }
        items.replaceSubrange(first..<last, with: fresh)
    }

    fileprivate struct Lexed {
        var runs: [Run] = []
        var outline: [OutlineMark] = []
        var openers: [Int] = []
        var openVerbs: [Int] = []
        var prose: [Range<Int>] = []
        var documentBegins: [Int] = []
        var documentEnds: [Int] = []
        var anchors: [Anchor] = []
    }

    private static let sectionLevels: [String: Int] = [
        "part": 0, "chapter": 1, "section": 2, "subsection": 3, "subsubsection": 4, "paragraph": 5,
    ]

    /// Lexes `units`, the text from UTF-16 offset `base` (an anchor whose
    /// prose state is `state`) in a text of `total` units, until the units
    /// end or `converged(offset, state)` accepts an anchor.
    private static func lex(_ units: UnsafeBufferPointer<UInt16>, from base: Int, total: Int, dialect: TeXDialect,
                            state initial: ProseState, converged: (Int, ProseState) -> Bool) -> Lexed {
        var out = Lexed()
        var prose = ProseScanner(units: units, base: base, total: total, state: initial)
        out.anchors.append(Anchor(start: base, state: initial.stored(at: base)))
        var anchor = true
        var scanned = 0
        var beginOrEnd: (start: Int, isBegin: Bool)?
        DeterministicTeXLexer.scan(units, dialect: dialect, step: { index in
            beginOrEnd = nil
            if index > 0 {
                while scanned < index, units[scanned] != 10, units[scanned] != 13 { scanned += 1 }
                anchor = scanned < index
                scanned = index
                if anchor {
                    if converged(base + index, prose.state) { return false }
                    out.anchors.append(Anchor(start: base + index, state: prose.state.stored(at: base + index)))
                }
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
            if anchor || out.runs.last?.role != role {
                out.runs.append(Run(start: base + start, role: role, isAnchor: anchor))
                anchor = false
            }
            var name = ""
            switch lexeme {
            case .controlSequence:
                name = prose.string(start + 1, end)
                // A failed \( or \[ stays a control sequence.
                if name == "(" || name == "[" { out.openers.append(base + start) }
                if name == "begin" || name == "end" {
                    beginOrEnd = (base + start, name == "begin")
                } else if let level = sectionLevels[name] {
                    out.outline.append(OutlineMark(start: base + start, kind: .section(level)))
                }
            case .environmentName:
                name = prose.string(start, end)
                if let command = beginOrEnd {
                    out.outline.append(OutlineMark(start: command.start, kind: command.isBegin ? .begin(name) : .end(name)))
                    beginOrEnd = nil
                }
            case .math:
                // A matched $ … $ or $$ … $$ is longer than its delimiter.
                if end - start <= 2, units[start] == 36 { out.openers.append(base + start) }
            default:
                break
            }
            prose.feed(lexeme, start, end, name: name, into: &out)
        }
        return out
    }
    /// If `utf16Offset` lies on or adjacent to a `\begin{name}` or `\end{name}`
    /// outside comments and verbatim text, returns the UTF-16 spans of the
    /// `(begin, end)` pair.
    public func matchingEnvironmentPair(
        in text: String,
        at utf16Offset: Int
    ) -> (Range<Int>, Range<Int>)? {
        guard !outline.isEmpty else { return nil }
        // Fast path: binary-search the outline mark at or immediately before
        // `utf16Offset` without copying the document.
        var lo = 0, hi = outline.count
        while lo < hi {
            let mid = (lo + hi) / 2
            if outline[mid].start <= utf16Offset { lo = mid + 1 } else { hi = mid }
        }
        guard lo > 0 else { return nil }
        let candidate = outline[lo - 1]
        let candidateIsBegin: Bool
        switch candidate.kind {
        case .begin: candidateIsBegin = true
        case .end: candidateIsBegin = false
        case .section: return nil
        }
        let utf16 = text.utf16
        guard let candidateSpan = Self.environmentCommandSpan(in: utf16, from: candidate.start, isBegin: candidateIsBegin),
              utf16Offset <= candidateSpan.upperBound else {
            return nil
        }

        var envs: [(span: Range<Int>, isBegin: Bool, name: String)] = []
        var inVerbatim: String?
        for mark in outline {
            let isBegin: Bool
            let name: String
            switch mark.kind {
            case .begin(let n): isBegin = true; name = n
            case .end(let n): isBegin = false; name = n
            case .section: continue
            }
            guard let span = Self.environmentCommandSpan(in: utf16, from: mark.start, isBegin: isBegin) else {
                continue
            }
            if let verb = inVerbatim {
                if !isBegin && name == verb {
                    inVerbatim = nil
                } else {
                    continue
                }
            } else if isBegin && (
                name == "verbatim" || name == "verbatim*" || name == "Verbatim" || name == "Verbatim*"
                    || name == "lstlisting" || name == "minted" || name == "comment"
            ) {
                inVerbatim = name
            }
            envs.append((span, isBegin, name))
        }
        guard let idx = envs.firstIndex(where: { $0.span.lowerBound <= utf16Offset && utf16Offset <= $0.span.upperBound }) else {
            return nil
        }
        let anchor = envs[idx]
        var depth = 1
        if anchor.isBegin {
            for entry in envs[(idx + 1)...] where entry.name == anchor.name {
                depth += entry.isBegin ? 1 : -1
                if depth == 0 { return (anchor.span, entry.span) }
            }
        } else {
            for entry in envs[..<idx].reversed() where entry.name == anchor.name {
                depth += entry.isBegin ? -1 : 1
                if depth == 0 { return (entry.span, anchor.span) }
            }
        }
        return nil
    }

    private static func environmentCommandSpan(
        in utf16: String.UTF16View,
        from start: Int,
        isBegin: Bool
    ) -> Range<Int>? {
        let cmdEnd = start + (isBegin ? 6 : 4)
        guard let idxStart = utf16.index(utf16.startIndex, offsetBy: cmdEnd, limitedBy: utf16.endIndex) else {
            return nil
        }
        var idx = idxStart
        var offset = cmdEnd
        while idx < utf16.endIndex {
            let u = utf16[idx]
            if u == 0x20 || u == 0x09 || u == 0x0D || u == 0x0A {
                idx = utf16.index(after: idx)
                offset += 1
            } else {
                break
            }
        }
        guard idx < utf16.endIndex, utf16[idx] == 0x7B else { return nil } // '{'
        idx = utf16.index(after: idx)
        offset += 1
        while idx < utf16.endIndex, utf16[idx] != 0x7D { // '}'
            if utf16[idx] == 0x0A { return nil }
            idx = utf16.index(after: idx)
            offset += 1
        }
        guard idx < utf16.endIndex, utf16[idx] == 0x7D else { return nil }
        return start..<(offset + 1)
    }
}

/// An anchor and the prose state there, with `skipUntil` stored relative
/// to the anchor so it survives edits before it.
struct Anchor: Equatable, Sendable {
    var start: Int
    var state: ProseState
}

/// `ProseText.ranges`' scanner state between tokens.
struct ProseState: Equatable, Sendable {
    enum Pending: Equatable, Sendable { case none, key, options, arguments }
    /// 1 after `\begin`, 2 after `\end`, 0 after any other command.
    var environmentCommand: UInt8 = 0
    var verbatim: String?
    var pending = Pending.none
    var group: Group?
    /// Live: absolute end of a `\verb` skip, `Int.max` when its delimiter
    /// never comes. Stored at an anchor: distance past it, or `Int.max`.
    var skipUntil = 0

    struct Group: Equatable, Sendable {
        var open: UInt16
        var close: UInt16
        var depth: Int
    }

    /// The live state as stored at the anchor `position`.
    func stored(at position: Int) -> ProseState {
        var copy = self
        copy.skipUntil = skipUntil == Int.max ? Int.max : max(skipUntil - position, 0)
        return copy
    }

    /// Absolute skip end of a state stored at `position`.
    func skip(from position: Int) -> Int {
        skipUntil == Int.max ? Int.max : position + skipUntil
    }
}

/// `ProseText.ranges` over lexemes as the lexer emits them, in UTF-16.
fileprivate struct ProseScanner {
    private static let verbatimEnvironments: Set<String> = [
        "verbatim", "verbatim*", "Verbatim", "Verbatim*", "lstlisting", "minted", "comment",
    ]

    private static func skipsArgument(_ name: String) -> Bool {
        ["label", "ref", "eqref", "autoref", "cref", "Cref", "pageref", "input", "include",
         "includeonly", "usepackage", "documentclass", "includegraphics", "url", "href",
         "vspace", "hspace"].contains(name)
            || name.hasPrefix("cite") || name.hasSuffix("cite") || name.hasPrefix("bibliography")
    }

    let units: UnsafeBufferPointer<UInt16>
    let base: Int
    let total: Int
    var state: ProseState

    init(units: UnsafeBufferPointer<UInt16>, base: Int, total: Int, state: ProseState) {
        self.units = units
        self.base = base
        self.total = total
        self.state = state
    }

    func string(_ start: Int, _ end: Int) -> String {
        String(decoding: UnsafeBufferPointer(rebasing: units[start..<end]), as: UTF16.self)
    }

    /// The unit at text offset `base + index`, or nil past the units held.
    private func unit(_ index: Int) -> UInt16? { index < units.count ? units[index] : nil }

    /// The first UTF-8 byte of the scalar at `index`: the String scanner
    /// compares `\verb` delimiters byte by byte.
    private func leadByte(_ index: Int) -> UInt8 {
        let unit = units[index]
        if unit < 0x80 { return UInt8(unit) }
        if unit < 0x800 { return UInt8(0xC0 | (unit >> 6)) }
        if unit & 0xFC00 == 0xD800, index + 1 < units.count, units[index + 1] & 0xFC00 == 0xDC00 {
            let scalar = 0x10000 + ((UInt32(unit) - 0xD800) << 10) + (UInt32(units[index + 1]) - 0xDC00)
            return UInt8(0xF0 | (scalar >> 18))
        }
        if unit & 0xF800 == 0xD800 { return 0xEF } // a lone surrogate reads as U+FFFD
        return UInt8(0xE0 | (unit >> 12))
    }

    private func afterScalar(_ index: Int) -> Int {
        units[index] & 0xFC00 == 0xD800 && index + 1 < units.count && units[index + 1] & 0xFC00 == 0xDC00
            ? index + 2 : index + 1
    }

    mutating func feed(_ lexeme: DeterministicTeXLexer.Lexeme, _ start: Int, _ end: Int, name: String,
                       into out: inout TeXSyntaxIndex.Lexed) {
        if base + start < state.skipUntil { return }
        switch lexeme {
        case .environmentName:
            if state.verbatim == nil, state.environmentCommand == 1 {
                if name == "document" {
                    out.documentBegins.append(base + start)
                } else if Self.verbatimEnvironments.contains(name) {
                    state.verbatim = name
                } else if unit(end) == 125 {
                    state.skipUntil = base + end + 1
                    state.pending = .arguments
                }
            } else if state.verbatim == nil, state.environmentCommand == 2, name == "document" {
                out.documentEnds.append(base + start)
            } else if state.environmentCommand == 2, state.verbatim == name {
                state.verbatim = nil
            }
            return
        case .controlSequence:
            state.environmentCommand = name == "begin" ? 1 : name == "end" ? 2 : 0
        default:
            break
        }
        if state.verbatim != nil { return }
        // An argument whose closing brace was eaten by a comment or not yet
        // typed must not hide the rest of the file.
        if let group = state.group, lexeme == .comment, units[start..<end].contains(group.close) {
            state.group = nil
        } else if lexeme == .whitespace, units[start..<end].lazy.filter({ $0 == 10 }).count > 1 {
            state.group = nil
        }
        if let current = state.group {
            if lexeme == .leftBrace, units[start] == current.open {
                state.group?.depth += 1
            } else if lexeme == .rightBrace, units[start] == current.close {
                state.group = current.depth == 1 ? nil : .init(open: current.open, close: current.close, depth: current.depth - 1)
            }
            return
        }
        switch lexeme {
        case .controlSequence where name == "verb":
            state.pending = .none
            let at = unit(end) == 42 ? end + 1 : end
            if at < units.count {
                let delimiter = leadByte(at)
                var scan = afterScalar(at)
                while scan < units.count, leadByte(scan) != delimiter { scan = afterScalar(scan) }
                if scan < units.count {
                    state.skipUntil = base + scan + 1
                } else {
                    state.skipUntil = Int.max
                    out.openVerbs.append(base + start)
                }
            } else if base + at < total {
                // The units held end before the delimiter: the window was short.
                state.skipUntil = Int.max
                out.openVerbs.append(base + start)
            }
        case .controlSequence:
            state.pending = Self.skipsArgument(name) ? .key : name == "\\" ? .options : .none
        case .leftBrace where units[start] == 91 && state.pending != .none
            || units[start] == 123 && (state.pending == .key || state.pending == .arguments):
            let open = units[start]
            // `[…]` options come before the key, so keep waiting for it.
            if open == 123, state.pending == .key { state.pending = .none }
            state.group = .init(open: open, close: open == 123 ? 125 : 93, depth: 1)
        case .whitespace where state.pending == .key:
            break
        case .text where end - start == 1 && units[start] == 42 && state.pending != .none:
            break
        case .text:
            state.pending = .none
            out.prose.append((base + start)..<(base + end))
        default:
            state.pending = .none
        }
    }
}
