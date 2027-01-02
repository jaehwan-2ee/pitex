import Foundation

/// Multi-cursor caret set in UTF-16 offsets; mirrors `Linux/crates/editor-feature/src/multi_cursor.rs`.
/// Sorted, non-overlapping carets and selections. The primary range is the
/// most recently added one and mirrors the text view's own selection.
public struct CaretSet: Equatable {
    public struct Edit: Equatable {
        public let range: NSRange
        public let replacement: String

        public init(range: NSRange, replacement: String) {
            self.range = range
            self.replacement = replacement
        }
    }

    public enum Direction {
        case left, right
    }

    public private(set) var ranges: [NSRange]
    public private(set) var primaryIndex: Int

    public var primary: NSRange { ranges[primaryIndex] }
    public var isMulti: Bool { ranges.count > 1 }

    /// Sorts and merges `ranges`; `primaryIndex` indexes the input and follows its merged group.
    /// A caret touching a selection joins it; touching selections stay apart.
    public init(ranges: [NSRange], primaryIndex: Int) {
        precondition(ranges.indices.contains(primaryIndex), "a caret set needs its primary range")
        var merged: [NSRange] = []
        var mergedPrimary = 0
        let order = ranges.indices.sorted {
            (ranges[$0].location, NSMaxRange(ranges[$0])) < (ranges[$1].location, NSMaxRange(ranges[$1]))
        }
        for index in order {
            let range = ranges[index]
            if let last = merged.last, range.location < NSMaxRange(last)
                || (range.location == NSMaxRange(last) && (range.length == 0 || last.length == 0)) {
                merged[merged.count - 1].length = max(NSMaxRange(last), NSMaxRange(range)) - last.location
            } else {
                merged.append(range)
            }
            if index == primaryIndex { mergedPrimary = merged.count - 1 }
        }
        self.ranges = merged
        self.primaryIndex = mergedPrimary
    }

    public init(_ range: NSRange) {
        self.init(ranges: [range], primaryIndex: 0)
    }

    /// Adds a 0-length caret at `offset` (as primary), or removes it when it is
    /// already present among multiple carets.
    public func togglingCaret(at offset: Int) -> CaretSet {
        if ranges.count > 1,
           let pos = ranges.firstIndex(where: { $0.location == offset && $0.length == 0 }) {
            var remaining = ranges
            remaining.remove(at: pos)
            let primary = if primaryIndex == pos {
                min(pos, remaining.count - 1)
            } else if primaryIndex > pos {
                primaryIndex - 1
            } else {
                primaryIndex
            }
            return CaretSet(ranges: remaining, primaryIndex: primary)
        }
        return CaretSet(ranges: ranges + [NSRange(location: offset, length: 0)], primaryIndex: ranges.count)
    }

    /// An empty primary selects the word around it; otherwise adds the next
    /// case-sensitive occurrence of the primary's text after it, wrapping
    /// around and skipping occurrences that overlap a selection.
    public func addingNextOccurrence(in text: NSString) -> CaretSet {
        let primary = self.primary
        if primary.length == 0 {
            guard let word = Self.word(in: text, at: primary.location) else { return self }
            var ranges = self.ranges
            ranges[primaryIndex] = word
            return CaretSet(ranges: ranges, primaryIndex: primaryIndex)
        }
        let needle = text.substring(with: primary)
        let isFree = { (candidate: NSRange) in
            !ranges.contains { $0.length > 0 && candidate.location < NSMaxRange($0) && $0.location < NSMaxRange(candidate) }
        }
        // The first free occurrence starting in `start..<end`, overlapping ones included.
        func firstFree(from start: Int, before end: Int) -> NSRange? {
            var from = start
            while from < end {
                let match = text.range(of: needle, options: .literal, range: NSRange(location: from, length: text.length - from))
                guard match.location != NSNotFound, match.location < end else { return nil }
                if isFree(match) { return match }
                from = match.location + 1
            }
            return nil
        }
        // Forward from the primary, then once around from the top.
        guard let next = firstFree(from: NSMaxRange(primary), before: text.length)
                ?? firstFree(from: 0, before: NSMaxRange(primary)) else { return self }
        return CaretSet(ranges: ranges + [next], primaryIndex: ranges.count)
    }

    /// Every occurrence of the primary's text (or of the word around an empty
    /// primary) that does not overlap it or another chosen one; the primary
    /// itself is kept first and stays primary.
    public func selectingAllOccurrences(in text: NSString) -> CaretSet {
        var primary = self.primary
        if primary.length == 0 {
            guard let word = Self.word(in: text, at: primary.location) else { return self }
            primary = word
        }
        let found = Self.occurrences(of: text.substring(with: primary), in: text)
        var selected: [NSRange] = []
        for range in found
        where NSMaxRange(range) <= primary.location && range.location >= (selected.last.map(NSMaxRange) ?? 0) {
            selected.append(range)
        }
        let index = selected.count
        selected.append(primary)
        for range in found where range.location >= NSMaxRange(selected[selected.count - 1]) {
            selected.append(range)
        }
        return CaretSet(ranges: selected, primaryIndex: index)
    }

    /// The set after an input method replaced the primary with its marked
    /// text at `marked`: carets after the primary move with it.
    public func replacingPrimary(with marked: NSRange) -> CaretSet {
        let end = NSMaxRange(primary), shift = NSMaxRange(marked) - end
        var next = ranges.map { $0.location >= end ? NSRange(location: $0.location + shift, length: $0.length) : $0 }
        next[primaryIndex] = marked
        return CaretSet(ranges: next, primaryIndex: primaryIndex)
    }

    /// Resolves this caret set against active IME marked text at `marked` in a
    /// buffer of UTF-16 `length`, returning `nil` if `marked` or any resulting
    /// range falls outside `0...length`.
    public func resolvingMarkedPrimary(_ marked: NSRange, inLength length: Int) -> CaretSet? {
        guard length >= 0,
              marked.location != NSNotFound,
              marked.location >= 0,
              marked.length >= 0,
              marked.location <= length,
              marked.length <= length - marked.location else {
            return nil
        }
        let resolved = replacingPrimary(with: marked)
        guard resolved.ranges.allSatisfy({
            $0.location >= 0 && $0.length >= 0 && $0.location <= length && $0.length <= length - $0.location
        }) else {
            return nil
        }
        return resolved
    }

    public func inserting(_ string: String) -> (edits: [Edit], carets: CaretSet) {
        replacingEach(with: string) { $0 }
    }

    public func deletingBackward(in text: NSString) -> (edits: [Edit], carets: CaretSet) {
        replacingEach(with: "") { range in
            guard range.length == 0, range.location > 0 else { return range }
            let start = text.rangeOfComposedCharacterSequence(at: range.location - 1).location
            return Self.wholeLineBreaks(NSRange(location: start, length: range.location - start), in: text)
        }
    }

    public func deletingForward(in text: NSString) -> (edits: [Edit], carets: CaretSet) {
        replacingEach(with: "") { range in
            guard range.length == 0, range.location < text.length else { return range }
            let end = NSMaxRange(text.rangeOfComposedCharacterSequence(at: range.location))
            return Self.wholeLineBreaks(NSRange(location: range.location, length: end - range.location), in: text)
        }
    }

    /// Whether `offset` falls between the `\r` and `\n` of one line break.
    private static func splitsLineBreak(_ offset: Int, in text: NSString) -> Bool {
        offset > 0 && offset < text.length && text.character(at: offset - 1) == 13 && text.character(at: offset) == 10
    }

    /// `range` grown so neither end splits a `\r\n`.
    private static func wholeLineBreaks(_ range: NSRange, in text: NSString) -> NSRange {
        let start = splitsLineBreak(range.location, in: text) ? range.location - 1 : range.location
        let end = splitsLineBreak(NSMaxRange(range), in: text) ? NSMaxRange(range) + 1 : NSMaxRange(range)
        return NSRange(location: start, length: end - start)
    }

    /// Collapses selections onto the side moved toward, else steps one composed character.
    public func moving(_ direction: Direction, in text: NSString) -> CaretSet {
        let moved = ranges.map { range -> NSRange in
            var at = switch (direction, range.length == 0) {
            case (.left, true) where range.location > 0:
                text.rangeOfComposedCharacterSequence(at: range.location - 1).location
            case (.right, true) where range.location < text.length:
                NSMaxRange(text.rangeOfComposedCharacterSequence(at: range.location))
            case (.left, _): range.location
            case (.right, _): NSMaxRange(range)
            }
            if range.length == 0, Self.splitsLineBreak(at, in: text) { at += direction == .left ? -1 : 1 }
            return NSRange(location: at, length: 0)
        }
        return CaretSet(ranges: moved, primaryIndex: primaryIndex)
    }

    /// Replaces `target(range)` with `string` for every range. Targets that
    /// overlap (two carets around one `\r\n`) merge. Edits come back last
    /// first so each applies without shifting the ones still to come.
    private func replacingEach(with string: String, _ target: (NSRange) -> NSRange) -> (edits: [Edit], carets: CaretSet) {
        var targets: [NSRange] = []
        var primary = 0
        for (index, range) in ranges.enumerated() {
            let next = target(range)
            if let last = targets.last, next.location < NSMaxRange(last) {
                targets[targets.count - 1].length = max(NSMaxRange(last), NSMaxRange(next)) - last.location
            } else {
                targets.append(next)
            }
            if index == primaryIndex { primary = targets.count - 1 }
        }
        let inserted = (string as NSString).length
        var shift = 0
        var edits: [Edit] = []
        var carets: [NSRange] = []
        for target in targets {
            carets.append(NSRange(location: target.location + shift + inserted, length: 0))
            shift += inserted - target.length
            if target.length > 0 || inserted > 0 { edits.append(Edit(range: target, replacement: string)) }
        }
        return (edits.reversed(), CaretSet(ranges: carets, primaryIndex: primary))
    }

    private static func word(in text: NSString, at offset: Int) -> NSRange? {
        func isWord(_ range: NSRange) -> Bool {
            guard let scalar = text.substring(with: range).unicodeScalars.first else { return false }
            return scalar == "_" || CharacterSet.alphanumerics.contains(scalar)
        }
        var start = min(max(offset, 0), text.length)
        var end = start
        while start > 0 {
            let previous = text.rangeOfComposedCharacterSequence(at: start - 1)
            guard isWord(previous) else { break }
            start = previous.location
        }
        while end < text.length {
            let next = text.rangeOfComposedCharacterSequence(at: end)
            guard isWord(next) else { break }
            end = NSMaxRange(next)
        }
        return end > start ? NSRange(location: start, length: end - start) : nil
    }

    /// Every occurrence of `needle`, overlapping ones included.
    private static func occurrences(of needle: String, in text: NSString) -> [NSRange] {
        var found: [NSRange] = []
        var from = 0
        while from < text.length {
            let match = text.range(of: needle, options: .literal, range: NSRange(location: from, length: text.length - from))
            guard match.location != NSNotFound else { break }
            found.append(match)
            from = match.location + 1
        }
        return found
    }
}
