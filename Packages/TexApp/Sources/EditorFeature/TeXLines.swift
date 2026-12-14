/// Line numbers as TeX, SyncTeX and the language index count them: a line
/// ends at LF, CRLF or a lone CR, each one break. Works on UTF-8 bytes and
/// on UTF-16 units alike, so offsets come back in the units given.
public struct TeXLines: Sendable {
    /// Where each line starts, the first at 0.
    public let starts: [Int]

    public init<Units: Sequence>(_ units: Units) where Units.Element: BinaryInteger {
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
        self.starts = starts
    }

    /// The 1-based line holding `offset`.
    public func line(at offset: Int) -> Int {
        var low = 0, high = starts.count - 1
        while low < high {
            let middle = (low + high + 1) / 2
            if starts[middle] <= offset { low = middle } else { high = middle - 1 }
        }
        return low + 1
    }

    /// Where 1-based `line` starts; past the last line, where the last starts.
    public func start(ofLine line: Int) -> Int {
        starts[min(max(line, 1), starts.count) - 1]
    }
}
