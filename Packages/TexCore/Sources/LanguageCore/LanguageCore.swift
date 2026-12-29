public enum LanguageCoreError: Error, Equatable, Sendable {
    case emptySourceIdentifier
    case invalidRange
    case staleResult(expected: SnapshotRevision, actual: SnapshotRevision)
}

public struct SourceRange: Hashable, Codable, Sendable {
    public let utf8Offset: Int
    public let utf8Length: Int

    public init(utf8Offset: Int, utf8Length: Int) throws {
        guard utf8Offset >= 0, utf8Length >= 0 else { throw LanguageCoreError.invalidRange }
        self.utf8Offset = utf8Offset
        self.utf8Length = utf8Length
    }

    private init(validatedUTF8Offset: Int, utf8Length: Int) {
        self.utf8Offset = validatedUTF8Offset
        self.utf8Length = utf8Length
    }

    public var endUTF8Offset: Int { utf8Offset + utf8Length }

    static func lexerRange(offset: Int, length: Int) -> Self {
        Self(validatedUTF8Offset: offset, utf8Length: length)
    }
}

public enum LanguageTokenKind: Hashable, Codable, Sendable {
    case controlSequence(String)
    case comment(String)
    case leftBrace
    case rightBrace
    case whitespace(String)
    case text(String)
    case bibEntryMarker
    case punctuation(String)
    /// The environment name inside \begin{…} / \end{…} (e.g. `document`).
    case environmentName(String)
    /// A complete math region: $…$, $$…$$, \(…\), or \[…\], delimiters included.
    case math(String)
}

public struct LanguageToken: Hashable, Codable, Sendable {
    public let kind: LanguageTokenKind
    public let range: SourceRange

    public init(kind: LanguageTokenKind, range: SourceRange) {
        self.kind = kind; self.range = range
    }
}

public enum TeXDialect: String, Codable, Sendable { case latex, bibtex }

public enum DeterministicTeXLexer {
    public static func tokenize(_ source: String, dialect: TeXDialect = .latex) -> [LanguageToken] {
        // Syntax delimiters are ASCII. Scan UTF-8 directly instead of
        // allocating a scalar array and a byte-offset array for every edit.
        let bytes = Array(source.utf8)
        var result: [LanguageToken] = []
        bytes.withUnsafeBufferPointer { units in
            func string(_ start: Int, _ end: Int) -> String {
                String(decoding: UnsafeBufferPointer(rebasing: units[start..<end]), as: UTF8.self)
            }
            scan(units, dialect: dialect, step: { _, _ in true }) { lexeme, start, end in
                let kind: LanguageTokenKind = switch lexeme {
                case .controlSequence: .controlSequence(string(start + 1, end))
                case .comment: .comment(string(start, end))
                case .leftBrace: .leftBrace
                case .rightBrace: .rightBrace
                case .whitespace: .whitespace(string(start, end))
                case .text: .text(string(start, end))
                case .bibEntryMarker: .bibEntryMarker
                case .punctuation: .punctuation(string(start, end))
                case .environmentName: .environmentName(string(start, end))
                case .math: .math(string(start, end))
                }
                result.append(LanguageToken(kind: kind, range: .lexerRange(offset: start, length: end - start)))
            }
        }
        return result
    }

    /// Single-pass comment removal and `\documentclass` detection using the
    /// lexer's exact tokenization rules, without allocating `[LanguageToken]`.
    public static func stripCommentsAndDetectDocumentClass(_ source: String) -> (commentFree: String, hasDocumentClass: Bool) {
        let docClass: StaticString = "documentclass"
        func run(_ buffer: UnsafeBufferPointer<UInt8>) -> (String, Bool) {
            var hasDocumentClass = false
            var output: [UInt8] = []
            var copied = 0
            var sawComment = false
            scan(buffer, dialect: .latex, step: { _, _ in true }) { lexeme, start, end in
                switch lexeme {
                case .comment:
                    if !sawComment {
                        output.reserveCapacity(buffer.count)
                        sawComment = true
                    }
                    if start > copied {
                        output.append(contentsOf: buffer[copied..<start])
                    }
                    copied = end
                case .controlSequence where !hasDocumentClass:
                    if end - start == docClass.utf8CodeUnitCount + 1 {
                        var matches = true
                        for i in 0..<docClass.utf8CodeUnitCount {
                            if buffer[start + 1 + i] != docClass.utf8Start[i] {
                                matches = false
                                break
                            }
                        }
                        if matches { hasDocumentClass = true }
                    }
                default:
                    break
                }
            }
            guard sawComment else { return (source, hasDocumentClass) }
            if copied < buffer.count {
                output.append(contentsOf: buffer[copied..<buffer.count])
            }
            return (String(decoding: output, as: UTF8.self), hasDocumentClass)
        }
        if let result = source.utf8.withContiguousStorageIfAvailable(run) {
            return result
        }
        return Array(source.utf8).withUnsafeBufferPointer(run)
    }

    /// A token kind without its text, which `scan` does not build.
    enum Lexeme {
        case controlSequence, comment, leftBrace, rightBrace, whitespace, text, bibEntryMarker, punctuation, environmentName, math
    }

    /// The lexer over UTF-8 bytes or UTF-16 units: `emit` gets each token as
    /// unit offsets into `units`; a control sequence's name follows its `\`. `step` runs before every lexing step (a
    /// position no token straddles) with the verbatim environments the text so far declares, starting from
    /// `declared`, and stops the scan by returning false. A verbatim environment's body and its `\end{…}` are
    /// one step.
    static func scan<Unit: FixedWidthInteger & UnsignedInteger>(
        _ units: UnsafeBufferPointer<Unit>, dialect: TeXDialect, declared initial: [String] = [],
        step: (Int, [String]) -> Bool, emit: (Lexeme, Int, Int) -> Void
    ) {
        let count = units.count
        var declared = initial
        func isDeclared(_ range: Range<Int>) -> Bool {
            declared.contains { name in
                Unit.bitWidth == 8
                    ? name.utf8.elementsEqual(units[range]) { Unit($0) == $1 }
                    : name.utf16.elementsEqual(units[range]) { Unit($0) == $1 }
            }
        }
        /// The `\end`, its `{` and its `}` of the first `\end{name}` (blanks
        /// allowed before the `{`) at or after `from`.
        func verbatimEnd(from: Int, name: Range<Int>) -> (end: Int, open: Int, close: Int)? {
            let length = name.count
            var p = from
            while p + 5 + length < count {
                if units[p] == 92, units[p + 1] == 101, units[p + 2] == 110, units[p + 3] == 100 {
                    var q = p + 4
                    while q < count, units[q] == 32 || units[q] == 9 { q += 1 }
                    if q + length + 1 < count, units[q] == 123, units[q + length + 1] == 125,
                       (0..<length).allSatisfy({ units[q + 1 + $0] == units[name.lowerBound + $0] }) {
                        return (p, q, q + length + 1)
                    }
                }
                p += 1
            }
            return nil
        }
        /// Whether the control sequence in `start..<end` is `\` + ASCII `name`.
        func isName(_ start: Int, _ end: Int, _ name: StaticString) -> Bool {
            guard end - start == name.utf8CodeUnitCount + 1 else { return false }
            return (0..<name.utf8CodeUnitCount).allSatisfy { units[start + 1 + $0] == name.utf8Start[$0] }
        }
        /// The offset just past the scalar starting at `index`.
        func afterScalar(_ index: Int) -> Int {
            var next = index + 1
            if Unit.bitWidth == 8 {
                while next < count, units[next] & 0xC0 == 0x80 { next += 1 }
            } else if units[index] & 0xFC00 == 0xD800, next < count, units[next] & 0xFC00 == 0xDC00 {
                next += 1
            }
            return next
        }
        func isLetter(_ byte: Unit) -> Bool {
            (byte >= 65 && byte <= 90) || (byte >= 97 && byte <= 122)
        }
        func isWhitespace(_ byte: Unit) -> Bool {
            byte == 32 || byte == 9 || byte == 13 || byte == 10
        }
        func isBibPunctuation(_ byte: Unit) -> Bool {
            byte == 44 || byte == 61 || byte == 40 || byte == 41 || byte == 35 || byte == 34
        }
        // A failed search proves this closer is absent from the remainder.
        // Repeated unfinished \( / \[ must not rescan the suffix quadratically.
        var missingMathClosers = Set<Unit>()

        var index = 0
        while index < count, step(index, declared) {
            let start = index
            let byte = units[index]
            if byte == 37 {
                index += 1
                while index < count, units[index] != 10, units[index] != 13 { index += 1 }
                emit(.comment, start, index)
            } else if byte == 92 {
                index += 1
                if index < count {
                    if isLetter(units[index]) {
                        while index < count, isLetter(units[index]) { index += 1 }
                    } else {
                        index = afterScalar(index)
                    }
                }
                if isName(start, index, "(") || isName(start, index, "[") {
                    // Display math \( … \) / \[ … \]: scan for the matching
                    // closer, skipping escaped characters.
                    let closer: Unit = units[start + 1] == 40 ? 41 : 93
                    var scan = missingMathClosers.contains(closer) ? count : index
                    var closed = false
                    while scan < count {
                        if units[scan] == 92, scan + 1 < count {
                            if units[scan + 1] == closer { closed = true; scan += 2; break }
                            scan = afterScalar(scan + 1)
                            continue
                        }
                        if units[scan] == 37 {
                            while scan < count, units[scan] != 10, units[scan] != 13 { scan += 1 }
                            continue
                        }
                        scan += 1
                    }
                    if closed {
                        emit(.math, start, scan)
                        index = scan
                    } else {
                        missingMathClosers.insert(closer)
                        emit(.controlSequence, start, index)
                    }
                } else {
                    emit(.controlSequence, start, index)
                    if dialect == .latex {
                        for name in TeXSourceScan.verbatimDeclaration(units, name: (start + 1)..<index)
                        where !declared.contains(name) {
                            declared.append(name)
                        }
                    }
                    if let end = TeXSourceScan.literalEnd(units, name: (start + 1)..<index) {
                        // `\verb|…|`, `\lstinline{…}`: TeX reads the span as
                        // characters, so a `%`, `$` or `{` in it is text.
                        emit(.text, index, end)
                        index = end
                    } else if dialect == .latex, isName(start, index, "begin") || isName(start, index, "end") {
                        // \begin{env} / \end{env}: the name inside the braces
                        // gets its own token so the highlighter can paint it
                        // with the environment color like the reference editor.
                        var probe = index
                        while probe < count, units[probe] == 32 || units[probe] == 9 { probe += 1 }
                        if probe < count, units[probe] == 123 {
                            if probe > index {
                                emit(.whitespace, index, probe)
                            }
                            emit(.leftBrace, probe, probe + 1)
                            var cursor = probe + 1
                            while cursor < count,
                                  units[cursor] != 125,
                                  units[cursor] != 10,
                                  units[cursor] != 13 { cursor += 1 }
                            if cursor > probe + 1 {
                                emit(.environmentName, probe + 1, cursor)
                            }
                            let name = (probe + 1)..<cursor
                            if isName(start, index, "begin"), cursor < count, units[cursor] == 125, !name.isEmpty,
                               TeXSourceScan.isVerbatimEnvironment(units, range: name) || isDeclared(name) {
                                // TeX prints the body: it is one text token up
                                // to `\end{name}`, or to the end of the text.
                                emit(.rightBrace, cursor, cursor + 1)
                                let body = cursor + 1
                                guard let end = verbatimEnd(from: body, name: name) else {
                                    if count > body { emit(.text, body, count) }
                                    index = count
                                    continue
                                }
                                if end.end > body { emit(.text, body, end.end) }
                                emit(.controlSequence, end.end, end.end + 4)
                                if end.open > end.end + 4 { emit(.whitespace, end.end + 4, end.open) }
                                emit(.leftBrace, end.open, end.open + 1)
                                emit(.environmentName, end.open + 1, end.close)
                                emit(.rightBrace, end.close, end.close + 1)
                                index = end.close + 1
                            } else {
                                // The closing brace is emitted by the main loop.
                                index = cursor
                            }
                        }
                    }
                }
            } else if byte == 36 {
                // Inline/display math $…$ / $$…$$. An unmatched opening
                // delimiter emits only the delimiter itself as math so the
                // rest of the file keeps its normal coloring.
                let isDouble = index + 1 < count && units[index + 1] == 36
                index += isDouble ? 2 : 1
                var scan = index
                var end = -1
                while scan < count {
                    if units[scan] == 92 {
                        scan = scan + 1 < count ? afterScalar(scan + 1) : count
                        continue
                    }
                    if units[scan] == 37 {
                        while scan < count, units[scan] != 10, units[scan] != 13 { scan += 1 }
                        continue
                    }
                    if units[scan] == 36 {
                        if isDouble {
                            if scan + 1 < count, units[scan + 1] == 36 { end = scan + 2; break }
                            scan += 1; continue
                        }
                        end = scan + 1; break
                    }
                    scan += 1
                }
                if end > 0 {
                    emit(.math, start, end)
                    index = end
                } else {
                    emit(.math, start, index)
                }
            } else if byte == 123 || byte == 91 || (dialect == .latex && byte == 40) {
                index += 1; emit(.leftBrace, start, index)
            } else if byte == 125 || byte == 93 || (dialect == .latex && byte == 41) {
                index += 1; emit(.rightBrace, start, index)
            } else if isWhitespace(byte) {
                index += 1
                while index < count, isWhitespace(units[index]) { index += 1 }
                emit(.whitespace, start, index)
            } else if dialect == .bibtex, byte == 64 {
                index += 1; emit(.bibEntryMarker, start, index)
            } else if dialect == .bibtex, isBibPunctuation(byte) {
                index += 1; emit(.punctuation, start, index)
            } else {
                index += 1
                while index < count {
                    let next = units[index]
                    if next == 37 || next == 92 || next == 123 || next == 125 || next == 91 || next == 93 || next == 36 || isWhitespace(next) { break }
                    if dialect == .bibtex, next == 64 || isBibPunctuation(next) { break }
                    if dialect == .latex, next == 40 || next == 41 { break }
                    index += 1
                }
                emit(.text, start, index)
            }
        }
    }
}

public enum OutlineKind: String, Codable, Sendable { case part, chapter, section, subsection, subsubsection, paragraph, bibliography }

public struct OutlineRecord: Hashable, Codable, Sendable {
    public let kind: OutlineKind
    public let title: String
    public let range: SourceRange
    public let depth: Int

    public init(kind: OutlineKind, title: String, range: SourceRange, depth: Int) throws {
        guard !title.isEmpty, depth >= 0 else { throw LanguageCoreError.invalidRange }
        self.kind = kind; self.title = title; self.range = range; self.depth = depth
    }
}

public enum ReferenceKind: String, Codable, Sendable { case label, reference, citation, bibliographyEntry }

public struct ReferenceRecord: Hashable, Codable, Sendable {
    public let kind: ReferenceKind
    public let key: String
    public let range: SourceRange

    public init(kind: ReferenceKind, key: String, range: SourceRange) throws {
        guard !key.isEmpty else { throw LanguageCoreError.emptySourceIdentifier }
        self.kind = kind; self.key = key; self.range = range
    }
}

public struct SnapshotRevision: Hashable, Codable, Sendable, Comparable {
    public let sourceID: String
    public let revision: UInt64
    public let contentFingerprint: UInt64

    public init(sourceID: String, revision: UInt64, source: String) throws {
        guard !sourceID.isEmpty else { throw LanguageCoreError.emptySourceIdentifier }
        self.sourceID = sourceID; self.revision = revision
        var hash: UInt64 = 14_695_981_039_346_656_037
        for byte in source.utf8 { hash ^= UInt64(byte); hash &*= 1_099_511_628_211 }
        self.contentFingerprint = hash
    }

    public static func < (lhs: Self, rhs: Self) -> Bool {
        (lhs.sourceID, lhs.revision, lhs.contentFingerprint) < (rhs.sourceID, rhs.revision, rhs.contentFingerprint)
    }
}

public struct RevisionBound<Value: Hashable & Codable & Sendable>: Hashable, Codable, Sendable {
    public let revision: SnapshotRevision
    public let value: Value

    public init(revision: SnapshotRevision, value: Value) {
        self.revision = revision; self.value = value
    }

    public func value(for current: SnapshotRevision) throws -> Value {
        guard revision == current else { throw LanguageCoreError.staleResult(expected: current, actual: revision) }
        return value
    }
}
