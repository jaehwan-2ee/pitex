/// Where TeX ends a line: at LF, at CRLF and at a lone CR, each one break.
/// Every line number the app shows or jumps to counts lines this way:
/// search hits, issues, the editor's gutter and caret, Go to Line, SyncTeX.
/// Works on UTF-8 bytes and UTF-16 units alike; offsets come back in the
/// units given.
public enum TeXLineEnd {
    /// True when `unit`, followed by `next` (nil at the end of the text),
    /// is the last unit of a line break, so the next line starts right
    /// after it: every LF, and a CR that no LF follows.
    @inlinable
    public static func isLast(_ unit: UInt16, next: UInt16?) -> Bool {
        unit == 10 || (unit == 13 && next != 10)
    }

    /// True for CR and LF, the units a line's content stops at.
    @inlinable
    public static func isBreak(_ unit: UInt16) -> Bool {
        unit == 10 || unit == 13
    }

    /// Where each line of `units` starts, the first at 0.
    public static func lineStarts<Units: Sequence>(_ units: Units) -> [Int] where Units.Element: BinaryInteger {
        var starts = [0]
        var offset = 0
        var afterCR = false
        for unit in units {
            offset += 1
            if unit == 13 {
                starts.append(offset)
            } else if unit == 10 {
                // The LF of a CRLF ends the same line as its CR.
                if afterCR { starts[starts.count - 1] = offset } else { starts.append(offset) }
            }
            afterCR = unit == 13
        }
        return starts
    }

    /// The 0-based index of the line holding `offset` in `starts`.
    public static func lineIndex(at offset: Int, in starts: [Int]) -> Int {
        var low = 0, high = starts.count - 1
        while low < high {
            let middle = (low + high + 1) / 2
            if starts[middle] <= offset { low = middle } else { high = middle - 1 }
        }
        return low
    }

    /// `starts` of a text after an edit replaced its units from `editStart`
    /// up to the last `unchangedTail` ones, taking it from `oldLength` units
    /// to `newLength`. `units` reads a range of the new text. Only the edit
    /// and the unit on each side of it are read again: a CR before the edit
    /// and an LF after it may join into one CRLF break, or come apart.
    public static func updatedLineStarts(
        _ starts: [Int], oldLength: Int, editStart: Int, unchangedTail: Int, newLength: Int,
        units: (Range<Int>) -> [UInt16]
    ) -> [Int] {
        let low = max(editStart - 1, 0)
        let oldHigh = min(oldLength - unchangedTail + 1, oldLength)
        let newHigh = min(newLength - unchangedTail + 1, newLength)
        let kept = lineIndex(at: low, in: starts) + 1
        let moved = lineIndex(at: oldHigh, in: starts) + 1
        let window = low < newHigh ? units(low..<min(newHigh + 1, newLength)) : []
        var updated = Array(starts[..<kept])
        for offset in 0..<max(newHigh - low, 0)
        where isLast(window[offset], next: offset + 1 < window.count ? window[offset + 1] : nil) {
            updated.append(low + offset + 1)
        }
        let delta = newLength - oldLength
        updated.append(contentsOf: starts[moved...].lazy.map { $0 + delta })
        return updated
    }
}
