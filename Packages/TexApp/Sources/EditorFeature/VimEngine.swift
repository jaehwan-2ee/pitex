import Foundation

// The Mac editor's Vim mode: a pure key → edit state machine. Positions are
// UTF-16 offsets; lines end at "\n", "\r\n", or a lone "\r", and a line's
// end is the offset before its terminator. Word, line and operator rules
// follow Vim's own (fwd_word, bck_word, end_word, the exclusive-motion exceptions).

public enum VimMode: Sendable, Equatable {
    case normal, insert, visual, visualLine

    public var label: String {
        switch self {
        case .normal: "NORMAL"
        case .insert: "INSERT"
        case .visual: "VISUAL"
        case .visualLine: "VISUAL LINE"
        }
    }
}

public enum VimKey: Sendable, Equatable {
    case character(Character)
    /// Esc or Ctrl+[.
    case escape
    case enter
    case backspace
    /// Ctrl+R.
    case redo
    /// Any other key (Tab, forward delete, other control keys): ignored outside insert mode.
    case other
}

public enum VimCommand: Sendable, Equatable {
    case save, close, saveAndClose
    /// `:q!`: close and discard this buffer's unsaved edits.
    case forceClose
    case undo(Int), redo(Int)
}

public struct VimEdit: Sendable, Equatable {
    public var range: NSRange
    public var replacement: String
}

public struct VimOutcome: Sendable, Equatable {
    public var edit: VimEdit?
    /// Selection after the edit; a caret (length 0) outside visual mode.
    public var selection: NSRange
    public var command: VimCommand?
    /// Insert mode: hand the key to the text view unchanged.
    public var passThrough = false
    /// The command would grow the text past `VimState.maxTextBytes`; nothing changed.
    public var refused = false
}

/// The unnamed register the editors of one workspace share.
public final class VimRegister {
    fileprivate var text = ""
    fileprivate var isLinewise = false

    public init() {}
}

public struct VimState: Sendable, Equatable {
    public private(set) var mode: VimMode = .normal
    /// The ex command typed after `:`; nil while the command line is closed.
    public private(set) var commandLine: String?
    /// Keys of an unfinished command, such as `2d`.
    public private(set) var pendingKeys = ""
    /// The unnamed register; linewise text ends with a line break.
    public var register = ""
    public var registerIsLinewise = false
    /// Largest text, in UTF-8 bytes, a counted put or replace may leave:
    /// the 32 MiB a project source may hold and still open. Checked before
    /// the replacement is built, so a huge count never allocates it.
    public var maxTextBytes = 32 * 1024 * 1024
    /// Tab stop width used to align vertical (`j`/`k`) motion columns.
    public var tabWidth = 8
    private var count: Int?
    private var operatorCount: Int?
    private var pendingOperator: Character?
    private var pendingPrefix: Character?
    private var anchor = 0
    private var head = 0
    private var lastSelection: NSRange?
    private var preferredColumn: Int?

    public init() {}

    public var status: String {
        if let commandLine { return ":" + commandLine }
        return pendingKeys.isEmpty ? mode.label : mode.label + "  " + pendingKeys
    }

    /// Where a normal-mode caret may sit: on a character, not past a non-empty line's end.
    public static func normalCaret(in text: NSString, at offset: Int) -> Int {
        VimText(text).normal(offset)
    }

    /// Handles `key` with the register shared by the workspace's editors in place of this one's own.
    public mutating func handle(_ key: VimKey, text: NSString, selection: NSRange, register shared: VimRegister) -> VimOutcome {
        register = shared.text
        registerIsLinewise = shared.isLinewise
        defer {
            shared.text = register
            shared.isLinewise = registerIsLinewise
        }
        return handle(key, text: text, selection: selection)
    }

    public mutating func handle(_ key: VimKey, text: NSString, selection: NSRange) -> VimOutcome {
        let t = VimText(text)
        let caret = min(max(selection.location, 0), t.length)
        if mode == .insert {
            guard key == .escape else { return VimOutcome(selection: selection, passThrough: true) }
            mode = .normal
            return finish(t, caret: caret > t.lineStart(caret) ? t.prev(caret) : caret)
        }
        if let line = commandLine {
            switch key {
            case .escape: commandLine = nil
            case .enter: commandLine = nil; return execute(line, t: t, caret: caret)
            case .backspace: commandLine = line.isEmpty ? nil : String(line.dropLast())
            case .character(let c): commandLine = line + String(c)
            case .redo, .other: break
            }
            return VimOutcome(selection: selection)
        }
        // A click or another outside move starts a fresh vertical column.
        if lastSelection != selection { preferredColumn = nil }
        if mode == .normal, selection.length > 0 {
            mode = .visual
        }
        if mode != .normal, lastSelection != selection {
            anchor = caret
            head = selection.length > 0 ? t.prev(NSMaxRange(selection)) : caret
        }
        let cursor = mode == .normal ? t.normal(caret) : head

        switch key {
        case .escape:
            let target = mode == .normal ? cursor : t.normal(head)
            mode = .normal
            return finish(t, caret: target)
        case .redo:
            guard mode == .normal else { return finish(t, caret: cursor) }
            return finish(t, caret: cursor, command: .redo(totalCount))
        case .enter, .backspace, .other:
            return finish(t, caret: cursor)
        case .character(let c):
            return dispatch(c, t: t, cursor: cursor)
        }
    }

    // MARK: - Dispatch

    private var totalCount: Int { min((operatorCount ?? 1) * (count ?? 1), 99_999) }
    private var hasCount: Bool { count != nil || operatorCount != nil }

    private mutating func dispatch(_ c: Character, t: VimText, cursor: Int) -> VimOutcome {
        if pendingPrefix == "r" {
            pendingPrefix = nil
            return replace(with: c, t: t, cursor: cursor)
        }
        if pendingPrefix == "g" {
            pendingPrefix = nil
            guard c == "g" else { return finish(t, caret: cursor) }
            return motionCommand("G", firstLine: true, t: t, cursor: cursor)
        }
        if let digit = c.wholeNumberValue, c.isASCII, digit > 0 || count != nil {
            count = min((count ?? 0) * 10 + digit, 99_999)
            pendingKeys.append(c)
            return VimOutcome(selection: currentSelection(t: t, cursor: cursor))
        }
        if c == "g" {
            pendingPrefix = c
            pendingKeys.append(c)
            return VimOutcome(selection: currentSelection(t: t, cursor: cursor))
        }
        if mode != .normal { return visualCommand(c, t: t) }
        if let op = pendingOperator {
            if c == op { return lineOperator(op, t: t, cursor: cursor) }
            return motionCommand(c, firstLine: false, t: t, cursor: cursor)
        }
        let n = totalCount
        switch c {
        case "d", "c", "y":
            pendingOperator = c
            operatorCount = count
            count = nil
            pendingKeys.append(c)
            return VimOutcome(selection: NSRange(location: cursor, length: 0))
        case "r":
            pendingPrefix = c
            pendingKeys.append(c)
            return VimOutcome(selection: NSRange(location: cursor, length: 0))
        case "x":
            return applyCharwise("d", from: cursor, to: t.forward(cursor, n, limit: t.lineEnd(cursor)), t: t)
        case "D", "C":
            guard let lineStart = t.lineDown(from: cursor, n - 1) else { return finish(t, caret: cursor) }
            return applyMotion(c == "D" ? "d" : "c", from: cursor, to: t.lineEnd(lineStart), t: t)
        case "p", "P":
            return put(after: c == "p", count: n, t: t, cursor: cursor)
        case "J":
            return join(lines: max(n, 2), t: t, cursor: cursor)
        case "i": return enterInsert(t, at: cursor)
        case "a": return enterInsert(t, at: t.atLineEnd(cursor) ? cursor : t.next(cursor))
        case "I": return enterInsert(t, at: t.firstNonBlank(cursor))
        case "A": return enterInsert(t, at: t.lineEnd(cursor))
        case "o", "O":
            let indent = t.string(t.lineStart(cursor), t.firstNonBlank(cursor))
            let lineBreak = t.lineBreak
            if c == "o" {
                let at = t.lineEnd(cursor)
                return enterInsert(t, at: at + lineBreak.utf16.count + indent.utf16.count,
                                   edit: VimEdit(range: NSRange(location: at, length: 0), replacement: lineBreak + indent))
            }
            let at = t.lineStart(cursor)
            return enterInsert(t, at: at + indent.utf16.count, edit: VimEdit(range: NSRange(location: at, length: 0), replacement: indent + lineBreak))
        case "v", "V":
            mode = c == "v" ? .visual : .visualLine
            anchor = cursor
            head = cursor
            return finish(t, caret: cursor)
        case "u":
            return finish(t, caret: cursor, command: .undo(n))
        case ":":
            resetPending()
            commandLine = ""
            return VimOutcome(selection: NSRange(location: cursor, length: 0))
        default:
            return motionCommand(c, firstLine: false, t: t, cursor: cursor)
        }
    }

    private mutating func visualCommand(_ c: Character, t: VimText) -> VimOutcome {
        let low = min(anchor, head), high = max(anchor, head)
        switch c {
        case "v", "V":
            let target: VimMode = c == "v" ? .visual : .visualLine
            if mode == target {
                mode = .normal
                return finish(t, caret: t.normal(head))
            }
            mode = target
            return finish(t, caret: head)
        case "d", "x", "c", "y":
            let op: Character = c == "x" ? "d" : c
            let wasLinewise = mode == .visualLine
            mode = .normal
            if wasLinewise { return applyLinewise(op, low: low, high: high, caret: low, t: t) }
            return applyCharwise(op, from: low, to: min(t.next(high), t.length), t: t)
        case "J":
            mode = .normal
            return join(lines: max(t.newlines(t.lineStart(low), high) + 1, 2), t: t, cursor: low)
        default:
            return motionCommand(c, firstLine: false, t: t, cursor: head)
        }
    }

    // MARK: - Motions

    private struct Motion {
        var target: Int
        var linewise = false
        var inclusive = false
    }

    /// `firstLine`: the `gg` form of `G`.
    private mutating func motionCommand(_ c: Character, firstLine: Bool, t: VimText, cursor: Int) -> VimOutcome {
        guard let motion = motion(c, firstLine: firstLine, t: t, from: cursor) else {
            return finish(t, caret: mode == .normal ? cursor : head, keepColumn: c == "j" || c == "k")
        }
        let keepColumn = pendingOperator == nil && (c == "j" || c == "k" || c == "$")
        if mode != .normal {
            head = motion.target
            return finish(t, caret: head, keepColumn: keepColumn)
        }
        guard let op = pendingOperator else {
            return finish(t, caret: t.normal(motion.target), keepColumn: keepColumn)
        }
        if motion.linewise {
            return applyLinewise(op, low: min(cursor, motion.target), high: max(cursor, motion.target),
                                 caret: op == "y" ? min(cursor, motion.target) : cursor, t: t)
        }
        var low = min(cursor, motion.target)
        var high = max(cursor, motion.target)
        if motion.inclusive {
            // The end of an empty line has no character to include.
            high = t.atLineEnd(high) ? high : t.next(high)
        } else if high == t.lineStart(high), t.lineStart(low) != high {
            // Vim's exclusive-motion rule: an end in column 0 moves to the
            // previous line's end, and the motion turns linewise when it
            // starts at or before the first non-blank.
            if low <= t.firstNonBlank(low) {
                return applyLinewise(op, low: low, high: high - 1, caret: low, t: t)
            }
            high = t.lineEnd(high - 1)
        }
        low = min(low, high)
        return applyMotion(op, from: low, to: high, t: t)
    }

    private mutating func motion(_ c: Character, firstLine: Bool, t: VimText, from p: Int) -> Motion? {
        let n = totalCount
        let operating = pendingOperator != nil
        switch c {
        case "h":
            let start = t.lineStart(p)
            guard p > start else { return pendingOperator == "c" ? Motion(target: p) : nil }
            var q = p
            for _ in 0..<n {
                guard q > start else { break }
                q = t.prev(q)
            }
            return Motion(target: q)
        case "l":
            guard !t.atLineEnd(p) else { return pendingOperator == "c" ? Motion(target: p) : nil }
            let end = t.lineEnd(p)
            let limit = operating || mode != .normal ? end : t.prev(end)
            return Motion(target: t.forward(p, n, limit: limit))
        case "j", "k":
            guard let start = c == "j" ? t.lineDown(from: p, n) : t.lineUp(from: p, n) else { return nil }
            let width = max(tabWidth, 1)
            let column = preferredColumn ?? t.displayColumn(of: p, tabWidth: width)
            preferredColumn = column
            let landing = t.offset(forDisplayColumn: column, onLineStartingAt: start, tabWidth: width)
            // A selection may end on a shorter line's break, as in Vim.
            return Motion(target: mode == .normal ? t.normal(landing) : landing, linewise: true)
        case "w", "e":
            var target: Int
            var inclusive = c == "e"
            if c == "w", pendingOperator == "c", t.cls(p) != 0 {
                target = t.endWord(from: p, count: n, stop: true)
                inclusive = true
            } else if c == "w" {
                target = t.forwardWord(from: p, count: n, stopAtLineEnd: operating)
            } else {
                target = t.endWord(from: p, count: n, stop: false)
            }
            if target > p, t.atLineEnd(target), target > t.lineStart(target) {
                target = t.prev(target)
                inclusive = true
            }
            return Motion(target: target, inclusive: inclusive)
        case "b":
            return Motion(target: t.backwardWord(from: p, count: n))
        case "0":
            return Motion(target: t.lineStart(p))
        case "^":
            return Motion(target: t.firstNonBlank(p))
        case "$":
            guard let start = t.lineDown(from: p, n - 1) else { return nil }
            preferredColumn = .max
            let end = t.lineEnd(start)
            if mode != .normal { return Motion(target: end) }
            return Motion(target: t.normal(end), inclusive: true)
        case "G":
            let line = hasCount ? n - 1 : (firstLine ? 0 : .max)
            return Motion(target: t.firstNonBlank(t.lineStart(ofLine: line)), linewise: true)
        default:
            return nil
        }
    }

    // MARK: - Operators

    private mutating func lineOperator(_ op: Character, t: VimText, cursor: Int) -> VimOutcome {
        guard let last = t.lineDown(from: cursor, totalCount - 1) else { return finish(t, caret: cursor) }
        return applyLinewise(op, low: cursor, high: last, caret: cursor, t: t)
    }

    private mutating func applyLinewise(_ op: Character, low: Int, high: Int, caret: Int, t: VimText) -> VimOutcome {
        let first = t.lineStart(low)
        let lastEnd = t.lineEnd(high)
        register = t.string(first, lastEnd) + t.lineBreak
        registerIsLinewise = true
        switch op {
        case "y":
            return finish(t, caret: t.normal(caret))
        case "c":
            return enterInsert(t, at: first, edit: VimEdit(range: NSRange(location: first, length: lastEnd - first), replacement: ""))
        default:
            let range: NSRange
            let landing: Int
            if lastEnd < t.length {
                range = NSRange(location: first, length: t.nextLineStart(lastEnd) - first)
                landing = first
            } else if first > 0 {
                let previousEnd = t.lineEnd(first - 1)
                range = NSRange(location: previousEnd, length: t.length - previousEnd)
                landing = t.lineStart(first - 1)
            } else {
                range = NSRange(location: 0, length: t.length)
                landing = 0
            }
            let edit = VimEdit(range: range, replacement: "")
            return finish(t, caret: t.applying(edit).firstNonBlank(landing), edit: edit)
        }
    }

    /// A charwise motion under an operator. Vim's `d` takes whole lines when
    /// the motion crosses one and would leave nothing but blanks.
    private mutating func applyMotion(_ op: Character, from low: Int, to high: Int, t: VimText) -> VimOutcome {
        if op == "d", t.lineStart(low) != t.lineStart(high), low <= t.firstNonBlank(low),
           t.string(high, t.lineEnd(high)).allSatisfy({ $0 == " " || $0 == "\t" }) {
            return applyLinewise(op, low: low, high: high, caret: low, t: t)
        }
        return applyCharwise(op, from: low, to: high, t: t)
    }

    private mutating func applyCharwise(_ op: Character, from low: Int, to high: Int, t: VimText) -> VimOutcome {
        let range = NSRange(location: low, length: max(high - low, 0))
        if range.length > 0 {
            register = t.s.substring(with: range)
            registerIsLinewise = false
        }
        switch op {
        case "y":
            return finish(t, caret: t.normal(low))
        case "c":
            return enterInsert(t, at: low, edit: range.length > 0 ? VimEdit(range: range, replacement: "") : nil)
        default:
            guard range.length > 0 else { return finish(t, caret: t.normal(low)) }
            let edit = VimEdit(range: range, replacement: "")
            return finish(t, caret: t.applying(edit).normal(low), edit: edit)
        }
    }

    private mutating func put(after: Bool, count: Int, t: VimText, cursor: Int) -> VimOutcome {
        guard !register.isEmpty else { return finish(t, caret: cursor) }
        // A yank in another file may carry other line breaks; Vim puts this file's own.
        let register = t.withOwnLineBreaks(register)
        let (added, overflow) = register.utf8.count.multipliedReportingOverflow(by: count)
        guard !overflow, fits(t, adding: added) else { return refuse(t, caret: cursor) }
        let text = String(repeating: register, count: count)
        if registerIsLinewise {
            let end = t.lineEnd(cursor)
            let edit: VimEdit
            let landing: Int
            if !after {
                landing = t.lineStart(cursor)
                edit = VimEdit(range: NSRange(location: landing, length: 0), replacement: text)
            } else if end < t.length {
                landing = t.nextLineStart(end)
                edit = VimEdit(range: NSRange(location: landing, length: 0), replacement: text)
            } else {
                // The register's final break (one Character, "\n" or "\r\n") moves before it.
                let lineBreak = String(text.last!)
                landing = end + lineBreak.utf16.count
                edit = VimEdit(range: NSRange(location: end, length: 0), replacement: lineBreak + String(text.dropLast()))
            }
            return finish(t, caret: t.applying(edit).firstNonBlank(landing), edit: edit)
        }
        let at = after && !t.atLineEnd(cursor) ? t.next(cursor) : cursor
        let edit = VimEdit(range: NSRange(location: at, length: 0), replacement: text)
        let applied = t.applying(edit)
        // By code unit: "\r\n" is one Character, so a Character search misses it on Darwin.
        let caret = text.utf16.contains(where: { $0 == 10 || $0 == 13 }) ? at : applied.prev(at + text.utf16.count)
        return finish(t, caret: applied.normal(caret), edit: edit)
    }

    private mutating func join(lines: Int, t: VimText, cursor: Int) -> VimOutcome {
        let first = t.lineStart(cursor)
        guard let last = t.lineDown(from: first, lines - 1) else { return finish(t, caret: cursor) }
        var result = t.string(first, t.lineEnd(first))
        var joinPoint = 0
        var start = first
        while start < last {
            start = t.nextLineStart(start)
            let part = t.string(t.firstNonBlank(start), t.lineEnd(start))
            joinPoint = result.utf16.count
            let previous = result.unicodeScalars.last
            if !part.isEmpty, !part.hasPrefix(")"), !result.isEmpty, previous != " ", previous != "\t" {
                result += " "
            }
            result += part
        }
        let edit = VimEdit(range: NSRange(location: first, length: t.lineEnd(last) - first), replacement: result)
        return finish(t, caret: t.applying(edit).normal(first + joinPoint), edit: edit)
    }

    private mutating func replace(with c: Character, t: VimText, cursor: Int) -> VimOutcome {
        let n = totalCount
        var end = cursor
        for _ in 0..<n {
            guard !t.atLineEnd(end) else { return finish(t, caret: cursor) }
            end = t.next(end)
        }
        let range = NSRange(location: cursor, length: end - cursor)
        guard fits(t, adding: String(c).utf8.count * n, removing: range) else { return refuse(t, caret: cursor) }
        let edit = VimEdit(range: range, replacement: String(repeating: String(c), count: n))
        return finish(t, caret: cursor + (n - 1) * String(c).utf16.count, edit: edit)
    }

    /// Whether replacing `removing` with `adding` UTF-8 bytes keeps the text within `maxTextBytes`.
    private func fits(_ t: VimText, adding: Int, removing: NSRange = NSRange(location: 0, length: 0)) -> Bool {
        let kept = t.s.lengthOfBytes(using: String.Encoding.utf8.rawValue)
            - t.s.substring(with: removing).utf8.count
        let (total, overflow) = kept.addingReportingOverflow(adding)
        return !overflow && total <= maxTextBytes
    }

    private mutating func refuse(_ t: VimText, caret: Int) -> VimOutcome {
        var outcome = finish(t, caret: caret)
        outcome.refused = true
        return outcome
    }

    private mutating func execute(_ line: String, t: VimText, caret: Int) -> VimOutcome {
        let command = line.trimmingCharacters(in: .whitespaces)
        let here = NSRange(location: caret, length: 0)
        switch command {
        case "w": return VimOutcome(selection: here, command: .save)
        case "q": return VimOutcome(selection: here, command: .close)
        case "q!": return VimOutcome(selection: here, command: .forceClose)
        case "wq", "x": return VimOutcome(selection: here, command: .saveAndClose)
        default:
            guard let number = Int(command), number >= 0 else { return VimOutcome(selection: here) }
            return finish(t, caret: t.firstNonBlank(t.lineStart(ofLine: max(number - 1, 0))))
        }
    }

    // MARK: - State

    private mutating func enterInsert(_ t: VimText, at offset: Int, edit: VimEdit? = nil) -> VimOutcome {
        mode = .insert
        return finish(t, caret: offset, edit: edit)
    }

    private mutating func resetPending() {
        count = nil
        operatorCount = nil
        pendingOperator = nil
        pendingPrefix = nil
        pendingKeys = ""
    }

    private func currentSelection(t: VimText, cursor: Int) -> NSRange {
        switch mode {
        case .visual:
            let low = min(anchor, head), high = max(anchor, head)
            return NSRange(location: low, length: min(t.next(high), t.length) - low)
        case .visualLine:
            let first = t.lineStart(min(anchor, head))
            let end = t.lineEnd(max(anchor, head))
            return NSRange(location: first, length: t.nextLineStart(end) - first)
        default:
            return NSRange(location: cursor, length: 0)
        }
    }

    private mutating func finish(_ t: VimText, caret: Int, edit: VimEdit? = nil, command: VimCommand? = nil,
                                 keepColumn: Bool = false) -> VimOutcome {
        resetPending()
        if !keepColumn { preferredColumn = nil }
        if mode == .visual || mode == .visualLine { head = caret }
        let selection = currentSelection(t: t, cursor: caret)
        lastSelection = selection
        return VimOutcome(edit: edit, selection: selection, command: command)
    }
}

// MARK: - Text model

struct VimText {
    let s: NSString
    let length: Int

    init(_ s: NSString) {
        self.s = s
        length = s.length
    }

    func applying(_ edit: VimEdit) -> VimText {
        VimText(s.replacingCharacters(in: edit.range, with: edit.replacement) as NSString)
    }

    func string(_ from: Int, _ to: Int) -> String {
        s.substring(with: NSRange(location: from, length: max(to - from, 0)))
    }

    /// The line terminator or the end of text: Vim's NUL position.
    func atLineEnd(_ i: Int) -> Bool {
        i >= length || s.character(at: i) == 0x0A || s.character(at: i) == 0x0D
    }

    private func isCRLF(_ i: Int) -> Bool {
        i + 1 < length && s.character(at: i) == 0x0D && s.character(at: i + 1) == 0x0A
    }

    /// The text's line break, taken from its first line; "\n" when it has none.
    var lineBreak: String {
        let end = lineEnd(0)
        guard end < length else { return "\n" }
        if isCRLF(end) { return "\r\n" }
        return s.character(at: end) == 0x0D ? "\r" : "\n"
    }

    /// A one-line file has no breaks of its own and takes `text` as it is.
    func withOwnLineBreaks(_ text: String) -> String {
        guard lineEnd(0) < length else { return text }
        let lines = text.replacingOccurrences(of: "\r\n", with: "\n").replacingOccurrences(of: "\r", with: "\n")
        return lineBreak == "\n" ? lines : lines.replacingOccurrences(of: "\n", with: lineBreak)
    }

    func lineStart(_ i: Int) -> Int {
        var j = min(max(i, 0), length)
        if j > 0, j < length, s.character(at: j - 1) == 0x0D, s.character(at: j) == 0x0A {
            j -= 1
        }
        while j > 0 {
            let prev = s.character(at: j - 1)
            if prev == 0x0A || prev == 0x0D { break }
            j -= 1
        }
        return j
    }

    /// End of the line's content: its "\n", its "\r" (lone or CRLF), or the end of text.
    func lineEnd(_ i: Int) -> Int {
        var j = min(max(i, 0), length)
        if j > 0, j < length, s.character(at: j - 1) == 0x0D, s.character(at: j) == 0x0A {
            return j - 1
        }
        while j < length {
            let c = s.character(at: j)
            if c == 0x0A || c == 0x0D { break }
            j += 1
        }
        return j
    }

    /// Start of the following line, past the whole terminator; the end of text on the last line.
    func nextLineStart(_ i: Int) -> Int {
        let end = lineEnd(i)
        return end >= length ? length : end + (isCRLF(end) ? 2 : 1)
    }

    func next(_ i: Int) -> Int {
        if i >= length { return length }
        return isCRLF(i) ? i + 2 : NSMaxRange(s.rangeOfComposedCharacterSequence(at: i))
    }

    func prev(_ i: Int) -> Int {
        if i <= 0 { return 0 }
        let j = min(i, length)
        return j >= 2 && isCRLF(j - 2) ? j - 2 : s.rangeOfComposedCharacterSequence(at: j - 1).location
    }

    func forward(_ i: Int, _ n: Int, limit: Int) -> Int {
        var j = i
        for _ in 0..<n {
            guard j < limit else { break }
            j = next(j)
        }
        return min(j, max(limit, i))
    }

    func firstNonBlank(_ i: Int) -> Int {
        var j = lineStart(i)
        while j < length, s.character(at: j) == 0x20 || s.character(at: j) == 0x09 { j += 1 }
        return j
    }

    func normal(_ i: Int) -> Int {
        let j = min(max(i, 0), length)
        return atLineEnd(j) && j > lineStart(j) ? prev(j) : j
    }

    func lineEmpty(_ i: Int) -> Bool { atLineEnd(i) && i == lineStart(i) }

    func newlines(_ from: Int, _ to: Int) -> Int {
        let stop = max(from, min(to, length))
        var count = 0
        var j = from
        while j < stop {
            let c = s.character(at: j)
            if c == 0x0A {
                count += 1
                j += 1
            } else if c == 0x0D {
                count += 1
                j += (j + 1 < stop && s.character(at: j + 1) == 0x0A) ? 2 : 1
            } else {
                j += 1
            }
        }
        return count
    }

    /// Screen column of `offset` on its line, accounting for tabs and wide glyphs.
    func displayColumn(of offset: Int, tabWidth: Int) -> Int {
        let start = lineStart(offset)
        let target = min(max(offset, start), lineEnd(start))
        var col = 0
        var pos = start
        while pos < target {
            let nextPos = next(pos)
            if s.character(at: pos) == 0x09 {
                col += tabWidth - (col % tabWidth)
            } else {
                col += Self.cellWidth(of: string(pos, nextPos))
            }
            pos = nextPos
        }
        return col
    }

    /// UTF-16 offset on the line starting at `start` for screen column `targetCol`.
    func offset(forDisplayColumn targetCol: Int, onLineStartingAt start: Int, tabWidth: Int) -> Int {
        let end = lineEnd(start)
        if targetCol == .max { return end }
        var col = 0
        var pos = start
        while pos < end {
            let nextPos = next(pos)
            let width = s.character(at: pos) == 0x09
                ? tabWidth - (col % tabWidth)
                : Self.cellWidth(of: string(pos, nextPos))
            if col + width > targetCol { return pos }
            col += width
            pos = nextPos
        }
        return end
    }

    private static func cellWidth(of cluster: String) -> Int {
        guard let first = cluster.unicodeScalars.first else { return 0 }
        let v = first.value
        if v < 0x80 { return v >= 0x20 && v != 0x7F ? 1 : 0 }
        if cluster.unicodeScalars.contains("\u{FE0F}") || first.properties.isEmojiPresentation {
            return 2
        }
        return isWideScalar(v) ? 2 : 1
    }

    private static func isWideScalar(_ v: UInt32) -> Bool {
        (0x1100...0x115F).contains(v)
            || v == 0x2329 || v == 0x232A
            || (0x2E80...0x303E).contains(v)
            || (0x3041...0x33FF).contains(v)
            || (0x3400...0x4DBF).contains(v)
            || (0x4E00...0xA4CF).contains(v)
            || (0xA960...0xA97C).contains(v)
            || (0xAC00...0xD7A3).contains(v)
            || (0xF900...0xFAFF).contains(v)
            || (0xFE10...0xFE19).contains(v)
            || (0xFE30...0xFE6F).contains(v)
            || (0xFF00...0xFF60).contains(v)
            || (0xFFE0...0xFFE6).contains(v)
            || (0x20000...0x2FFFD).contains(v)
            || (0x30000...0x3FFFD).contains(v)
    }

    /// Start of 0-based `line`, clamped to the last line.
    func lineStart(ofLine line: Int) -> Int {
        var start = 0, current = 0
        while current < line {
            guard lineEnd(start) < length else { break }
            start = nextLineStart(start)
            current += 1
        }
        return start
    }

    /// Vim's cursor_down: nil on the last line (for n > 0), else at most `n` lines down.
    func lineDown(from i: Int, _ n: Int) -> Int? {
        var start = lineStart(i)
        if n > 0, lineEnd(start) >= length { return nil }
        for _ in 0..<max(n, 0) {
            guard lineEnd(start) < length else { break }
            start = nextLineStart(start)
        }
        return start
    }

    func lineUp(from i: Int, _ n: Int) -> Int? {
        var start = lineStart(i)
        if n > 0, start == 0 { return nil }
        for _ in 0..<max(n, 0) {
            guard start > 0 else { break }
            start = lineStart(start - 1)
        }
        return start
    }

    /// Vim's cls(): 0 blank or line end, 1 punctuation, 2 word character. Hangul syllables,
    /// hiragana, katakana and Han are each a word of their own; Jamo and halfwidth kana are not.
    func cls(_ i: Int) -> Int {
        guard i < length else { return 0 }
        let c = s.character(at: i)
        if c == 0x20 || c == 0x09 || c == 0x0A || c == 0x0D { return 0 }
        if c < 0x80 {
            let isWord = (c >= 0x30 && c <= 0x39) || (c >= 0x41 && c <= 0x5A) || (c >= 0x61 && c <= 0x7A) || c == 0x5F
            return isWord ? 2 : 1
        }
        if UTF16.isLeadSurrogate(c) || UTF16.isTrailSurrogate(c) {
            guard let scalar = string(i, min(i + 2, length)).unicodeScalars.first else { return 1 }
            switch scalar.value {
            case 0x20000...0x2A6DF, 0x2A700...0x2B81F, 0x2F800...0x2FA1F: return 0x4E00
            default:
                if scalar.properties.isEmojiPresentation { return 3 }
                return scalar.properties.isAlphabetic || scalar.properties.numericType != nil ? 2 : 1
            }
        }
        guard let scalar = Unicode.Scalar(c) else { return 1 }
        if scalar.properties.isWhitespace { return 0 }
        switch c {
        case 0x3001...0x3020: return 1
        case 0x3040...0x309F: return 0x3040
        case 0x30A0...0x30FF: return 0x30A0
        case 0x3300...0x9FFF, 0xF900...0xFAFF: return 0x4E00
        case 0xAC00...0xD7A3: return 0xAC00
        default: break
        }
        if scalar.properties.isEmojiPresentation { return 3 }
        return scalar.properties.isAlphabetic || scalar.properties.numericType != nil ? 2 : 1
    }

    /// Vim's inc(): -1 at the end of text, 1 onto the next line, 2 onto a line end, else 0.
    func inc(_ p: inout Int) -> Int {
        if p < length, !atLineEnd(p) {
            p = next(p)
            return atLineEnd(p) ? 2 : 0
        }
        guard p < length else { return -1 }
        p = nextLineStart(p)
        return 1
    }

    /// Vim's dec(): -1 at the start, 1 onto the previous line's end, else 0.
    func dec(_ p: inout Int) -> Int {
        if p > 0, s.character(at: p - 1) != 0x0A, s.character(at: p - 1) != 0x0D {
            p = prev(p)
            return 0
        }
        guard p > 0 else { return -1 }
        p = lineEnd(p - 1)
        return 1
    }

    func forwardWord(from start: Int, count: Int, stopAtLineEnd eol: Bool) -> Int {
        var p = start
        for remaining in stride(from: count - 1, through: 0, by: -1) {
            let startClass = cls(p)
            let lastLine = lineEnd(p) >= length
            var step = inc(&p)
            if step == -1 || (step >= 1 && lastLine) { return p }
            if step >= 1 && eol && remaining == 0 { return p }
            if startClass != 0 {
                while cls(p) == startClass {
                    step = inc(&p)
                    if step == -1 || (step >= 1 && eol && remaining == 0) { return p }
                }
            }
            while cls(p) == 0 {
                if lineEmpty(p) { break }
                step = inc(&p)
                if step == -1 || (step >= 1 && eol && remaining == 0) { return p }
            }
        }
        return p
    }

    func backwardWord(from start: Int, count: Int) -> Int {
        var p = start
        words: for _ in 0..<count {
            if dec(&p) == -1 { return p }
            while cls(p) == 0 {
                if lineEmpty(p) { continue words }
                if dec(&p) == -1 { return p }
            }
            let wordClass = cls(p)
            while cls(p) == wordClass {
                if dec(&p) == -1 { return p }
            }
            _ = inc(&p)
        }
        return p
    }

    /// `stop`: an `e` that starts on a word's last character stays there (the `cw` rule).
    func endWord(from start: Int, count: Int, stop: Bool) -> Int {
        var p = start
        var stop = stop
        for _ in 0..<count {
            let startClass = cls(p)
            if inc(&p) == -1 { return p }
            if cls(p) == startClass && startClass != 0 {
                while cls(p) == startClass {
                    if inc(&p) == -1 { return p }
                }
            } else if !stop || startClass == 0 {
                while cls(p) == 0 {
                    if inc(&p) == -1 { return p }
                }
                let wordClass = cls(p)
                while cls(p) == wordClass {
                    if inc(&p) == -1 { return p }
                }
            }
            _ = dec(&p)
            stop = false
        }
        return p
    }
}
