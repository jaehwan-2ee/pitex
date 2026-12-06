/// Go to Definition and Rename Label: the reference-like token at a caret,
/// where it is defined, and label renames. Ported to
/// `Linux/crates/language-core/src/navigation.rs` — keep both in step.
public enum ReferenceTokenKind: String, Hashable, Codable, Sendable {
    case label, reference, citation, include, bibliography, graphic

    init?(command: String) {
        switch command {
        case "label": self = .label
        case "input", "include", "subfile": self = .include
        case "bibliography", "addbibresource": self = .bibliography
        case "includegraphics": self = .graphic
        default:
            if CompletionContextDetector.referenceCommands.contains(command) {
                self = .reference
            } else if CompletionContextDetector.citationCommands.contains(command) {
                self = .citation
            } else {
                return nil
            }
        }
    }

    /// Kinds whose argument is a comma-separated key list.
    var isList: Bool { self == .reference || self == .citation || self == .bibliography }
}

public struct ReferenceToken: Hashable, Codable, Sendable {
    public let kind: ReferenceTokenKind
    public let key: String
    /// UTF-8 span of the key alone.
    public let range: SourceRange
    /// The command name without its backslash (`eqref`).
    public let command: String

    /// The token whose command name or `{…}` argument holds the caret at
    /// `utf8Offset`. In a key list only the key under the caret counts, so
    /// a caret on a comma or on whitespace gives nil.
    public static func at(source: String, utf8Offset offset: Int) -> ReferenceToken? {
        let bytes = Array(source.utf8)
        guard offset >= 0, offset <= bytes.count else { return nil }
        let window = scanWindow(bytes, around: offset)
        var lineStart = offset
        while lineStart > window.lowerBound, !isNewline(bytes[lineStart - 1]) { lineStart -= 1 }
        if (lineStart..<offset).contains(where: { bytes[$0] == 37 && !isEscaped(bytes, $0) }) { return nil }
        var start = min(offset, bytes.count - 1)
        while start >= window.lowerBound {
            defer { start -= 1 }
            guard bytes[start] == 92, !isEscaped(bytes, start),
                  let command = Command(bytes, at: start, limit: window.upperBound) else { continue }
            if offset <= command.nameEnd { return command.token(command.spans.first) }
            if offset >= command.open, offset <= command.close + 1 {
                // A caret on either brace reads as touching the key beside it.
                let caret = min(max(offset, command.open + 1), command.close)
                return command.token(command.spans.first { $0.start <= caret && caret <= $0.end })
            }
        }
        return nil
    }

    /// The keys of the command at `commandRange` (a parser
    /// `ReferenceRecord`/`IncludeRecord` range covering `\cmd[..]{a, b}`),
    /// with their exact UTF-8 spans, in order.
    public static func keySpans(source: String, commandRange: SourceRange) -> [(key: String, range: SourceRange)] {
        let bytes = Array(source.utf8)
        guard commandRange.endUTF8Offset <= bytes.count,
              let command = Command(bytes, at: commandRange.utf8Offset, limit: commandRange.endUTF8Offset) else { return [] }
        return command.spans.map { ($0.key, SourceRange.lexerRange(offset: $0.start, length: $0.end - $0.start)) }
    }

    /// At most 1024 bytes each way, never across a blank line.
    private static func scanWindow(_ bytes: [UInt8], around offset: Int) -> Range<Int> {
        var low = offset
        var blank = false
        while low > max(0, offset - 1024) {
            let byte = bytes[low - 1]
            if byte == 13, low < bytes.count, bytes[low] == 10 {
                low -= 1
                continue
            }
            if isNewline(byte) {
                if blank { break }
                blank = true
            } else if byte != 32, byte != 9 {
                blank = false
            }
            low -= 1
        }
        var high = offset
        blank = false
        while high < min(bytes.count, offset + 1024) {
            let byte = bytes[high]
            if byte == 13, high + 1 < bytes.count, bytes[high + 1] == 10 {
                high += 1
                continue
            }
            if isNewline(byte) {
                if blank { break }
                blank = true
            } else if byte != 32, byte != 9 {
                blank = false
            }
            high += 1
        }
        return low..<high
    }

    /// An odd run of backslashes before `index` escapes it.
    private static func isEscaped(_ bytes: [UInt8], _ index: Int) -> Bool {
        var count = 0
        while index - count > 0, bytes[index - count - 1] == 92 { count += 1 }
        return count % 2 == 1
    }

    private static func isNewline(_ byte: UInt8) -> Bool { byte == 10 || byte == 13 }

    private static func isWhitespace(_ byte: UInt8) -> Bool { byte == 32 || byte == 9 || isNewline(byte) }

    /// `\name*[…]{…}` of a navigable command, parsed like the outline
    /// parser does: `*` right after the name, then `[…]` and `{` after
    /// optional whitespace.
    private struct Command {
        let kind: ReferenceTokenKind
        let name: String
        let nameEnd: Int
        /// Indices of the argument's `{` and matching `}`.
        let open: Int
        let close: Int
        /// Whitespace-trimmed keys, empty ones dropped.
        let spans: [(key: String, start: Int, end: Int)]

        init?(_ bytes: [UInt8], at backslash: Int, limit: Int) {
            guard backslash < limit, bytes[backslash] == 92 else { return nil }
            var index = backslash + 1
            while index < limit, (bytes[index] >= 65 && bytes[index] <= 90) || (bytes[index] >= 97 && bytes[index] <= 122) { index += 1 }
            let name = String(decoding: bytes[(backslash + 1)..<index], as: UTF8.self)
            guard let kind = ReferenceTokenKind(command: name) else { return nil }
            nameEnd = index
            if index < limit, bytes[index] == 42 { index += 1 }
            while true {
                var cursor = index
                while cursor < limit, ReferenceToken.isWhitespace(bytes[cursor]) { cursor += 1 }
                guard cursor < limit, bytes[cursor] == 91 else { break }
                var depth = 0
                while cursor < limit {
                    if bytes[cursor] == 92 { cursor += 2; continue }
                    if bytes[cursor] == 91 { depth += 1 }
                    if bytes[cursor] == 93 {
                        depth -= 1
                        if depth == 0 { break }
                    }
                    cursor += 1
                }
                guard cursor < limit else { return nil }
                index = cursor + 1
            }
            while index < limit, ReferenceToken.isWhitespace(bytes[index]) { index += 1 }
            guard index < limit, bytes[index] == 123 else { return nil }
            open = index
            var depth = 0
            var close: Int?
            while index < limit {
                if bytes[index] == 92 { index += 2; continue }
                if bytes[index] == 37 {
                    while index < limit, !ReferenceToken.isNewline(bytes[index]) { index += 1 }
                    continue
                }
                if bytes[index] == 123 { depth += 1 }
                if bytes[index] == 125 {
                    depth -= 1
                    if depth == 0 { close = index; break }
                }
                index += 1
            }
            guard let close else { return nil }
            self.close = close
            // Comments count as whitespace, like the parser's keys.
            var found: [(key: String, start: Int, end: Int)] = []
            var current: (start: Int, end: Int)?
            func flush() {
                if let piece = current {
                    found.append((String(decoding: bytes[piece.start..<piece.end], as: UTF8.self), piece.start, piece.end))
                }
                current = nil
            }
            var cursor = open + 1
            while cursor < close {
                let byte = bytes[cursor]
                if byte == 44, kind.isList {
                    flush()
                    cursor += 1
                } else if byte == 37 {
                    while cursor < close, !ReferenceToken.isNewline(bytes[cursor]) { cursor += 1 }
                } else if ReferenceToken.isWhitespace(byte) {
                    cursor += 1
                } else {
                    let width = byte == 92 ? min(2, close - cursor) : 1
                    current = (current?.start ?? cursor, cursor + width)
                    cursor += width
                }
            }
            flush()
            spans = found
            self.kind = kind
            self.name = name
        }

        func token(_ span: (key: String, start: Int, end: Int)?) -> ReferenceToken? {
            span.map {
                ReferenceToken(
                    kind: kind, key: $0.key,
                    range: .lexerRange(offset: $0.start, length: $0.end - $0.start), command: name
                )
            }
        }
    }
}

extension ProjectLanguageIndex {
    /// Where `token` (read in `sourceID`) is defined: a reference's first
    /// `\label`, a citation's first BibTeX entry else `\bibitem`, an
    /// include's resolved file and a bibliography's `.bib` (both at offset
    /// 0, even when that file is not indexed). Labels and graphics have no
    /// definition here; the shells resolve graphics against `\graphicspath`.
    public func definition(of token: ReferenceToken, from sourceID: String, root: String) -> SourceLocation? {
        let start = SourceRange.lexerRange(offset: 0, length: 0)
        switch token.kind {
        case .reference:
            return references.first { $0.record.kind == .label && $0.record.key == token.key }
                .map { SourceLocation(sourceID: $0.sourceID, range: $0.record.range) }
        case .citation:
            if let entry = bibliography.first(where: { $0.entry.key == token.key }) {
                return SourceLocation(sourceID: entry.sourceID, range: entry.entry.range)
            }
            return references.first { $0.record.kind == .bibliographyEntry && $0.record.key == token.key }
                .map { SourceLocation(sourceID: $0.sourceID, range: $0.record.range) }
        case .include:
            return SourceLocation(sourceID: resolve(token.key, from: sourceID, root: root), range: start)
        case .bibliography:
            return SourceLocation(sourceID: Self.join(token.key, relativeTo: root, defaultExtension: "bib"), range: start)
        case .label, .graphic:
            return nil
        }
    }

    /// The first `\label{key}` and a one-line description of what it
    /// labels: its line without the label; a bare `\begin{…}[…]` line (or
    /// nothing) takes the next non-empty line too. Whitespace collapsed,
    /// cut at 80 characters.
    public func labelContext(key: String) -> (location: SourceLocation, context: String)? {
        guard let label = references.first(where: { $0.record.kind == .label && $0.record.key == key }),
              let source = snapshots[label.sourceID]?.source else { return nil }
        let bytes = Array(source.utf8)
        func text(_ range: Range<Int>) -> String {
            String(decoding: bytes[range], as: UTF8.self).trimmingWhitespace()
        }
        let range = label.record.range
        var lineStart = range.utf8Offset
        while lineStart > 0, bytes[lineStart - 1] != 10, bytes[lineStart - 1] != 13 { lineStart -= 1 }
        var cursor = range.endUTF8Offset
        while cursor < bytes.count, bytes[cursor] != 10, bytes[cursor] != 13 { cursor += 1 }
        var context = String(decoding: bytes[lineStart..<range.utf8Offset] + bytes[range.endUTF8Offset..<cursor], as: UTF8.self)
            .trimmingWhitespace()
        if context.isEmpty || context.isBareBegin {
            while cursor < bytes.count {
                while cursor < bytes.count, bytes[cursor] == 10 || bytes[cursor] == 13 { cursor += 1 }
                let next = cursor
                while cursor < bytes.count, bytes[cursor] != 10, bytes[cursor] != 13 { cursor += 1 }
                let line = text(next..<cursor)
                if !line.isEmpty {
                    context += " " + line
                    break
                }
            }
        }
        context = context.split(whereSeparator: \.isWhitespace).joined(separator: " ")
        if context.count > 80 { context = String(context.prefix(80)) + "…" }
        return (SourceLocation(sourceID: label.sourceID, range: range), context)
    }

    /// Renames every `\label{old}` and reference to it in one LaTeX file.
    /// Citations, comments and verbatim keep `old`; `count` is the number
    /// of keys replaced.
    public static func renameLabel(in source: String, from old: String, to new: String) -> (text: String, count: Int) {
        guard let snapshot = try? LanguageFileSnapshot(sourceID: "rename", revision: 0, source: source, includeTokens: false) else {
            return (source, 0)
        }
        var starts = Set<Int>()
        for record in snapshot.references where (record.kind == .label || record.kind == .reference) && record.key == old {
            for span in ReferenceToken.keySpans(source: source, commandRange: record.range) where span.key == old {
                starts.insert(span.range.utf8Offset)
            }
        }
        var bytes = Array(source.utf8)
        let length = old.utf8.count
        for start in starts.sorted(by: >) {
            bytes.replaceSubrange(start..<(start + length), with: new.utf8)
        }
        return (String(decoding: bytes, as: UTF8.self), starts.count)
    }

    /// Non-empty, without whitespace or any of `{ } , % \ #`.
    public static func isValidLabel(_ name: String) -> Bool {
        !name.isEmpty && !name.unicodeScalars.contains { $0.properties.isWhitespace || "{},%\\#".unicodeScalars.contains($0) }
    }
}

private extension String {
    func trimmingWhitespace() -> String {
        String(drop(while: \.isWhitespace).reversed().drop(while: \.isWhitespace).reversed())
    }

    /// Only `\begin{…}`, optionally followed by one `[…]`.
    var isBareBegin: Bool {
        guard hasPrefix("\\begin{"), let close = firstIndex(of: "}") else { return false }
        let rest = self[index(after: close)...]
        return rest.isEmpty || (rest.first == "[" && rest.last == "]" && !rest.dropFirst().dropLast().contains("]"))
    }
}
