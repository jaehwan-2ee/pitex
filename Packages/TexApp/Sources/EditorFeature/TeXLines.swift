import TexDomain

/// Line numbers as TeX, SyncTeX and the language index count them: a line
/// ends at LF, CRLF or a lone CR, each one break (`TeXLineEnd`). Works on
/// UTF-8 bytes and on UTF-16 units alike, so offsets come back in the units
/// given.
public struct TeXLines: Sendable {
    /// Where each line starts, the first at 0.
    public let starts: [Int]

    public init<Units: Sequence>(_ units: Units) where Units.Element: BinaryInteger {
        starts = TeXLineEnd.lineStarts(units)
    }

    /// The 1-based line holding `offset`.
    public func line(at offset: Int) -> Int {
        TeXLineEnd.lineIndex(at: offset, in: starts) + 1
    }

    /// Where 1-based `line` starts; past the last line, where the last starts.
    public func start(ofLine line: Int) -> Int {
        starts[min(max(line, 1), starts.count) - 1]
    }
}
