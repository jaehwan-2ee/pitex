import Foundation

/// The words of a TeX source that may name a moved file, whatever command they belong to.
/// `source` has its comments and verbatim text blank.
struct TeXNameScan {
    struct Name {
        let text: String
        let utf16Offset: Int
        let line: Int
        /// The command whose argument holds the word.
        let command: String?
        /// A macro or a parameter stands right before it, or right after it: `\figs/a.png`, `img/#1`.
        let followsMacro: Bool
        let precedesMacro: Bool
        /// It is all of an argument, a list item or a key's value, not one word of a text.
        let isWhole: Bool
        /// The command right before a word that stands in no argument of it: `\epsfbox img/a.png`.
        let precedingCommand: String?
        /// It stands in braces or brackets.
        let isInGroup: Bool
        /// The macro whose definition it stands in.
        let definedMacro: String?
    }

    /// The names to look for, in lower case when the volume folds it.
    struct Wanted {
        let caseInsensitive: Bool
        private let names: Set<String>
        /// The first byte and the length of each name: nearly every word of a text fails here.
        private let shapes: [Bool]
        /// Folders that matter only when a macro completes the path: `img/fig-\n.png`.
        private let folders: Set<String>
        /// A name that holds a space or another character that ends a word.
        fileprivate let hasOddNames: Bool

        init(names: Set<String>, folders: Set<String>, caseInsensitive: Bool) {
            self.names = names
            self.folders = folders
            self.caseInsensitive = caseInsensitive
            var shapes = [Bool](repeating: false, count: 1 << 16)
            for name in names { if let first = name.utf8.first { shapes[Self.shape(first, name.utf8.count)] = true } }
            self.shapes = shapes
            hasOddNames = names.contains { $0.utf8.contains { TeXNameScan.endsWord[Int($0)] } }
        }

        private static func shape(_ first: UInt8, _ length: Int) -> Int {
            let lower = (65...90).contains(first) ? first + 32 : first
            return Int(lower) << 8 | min(length, 255)
        }

        /// Whether a part of the path at `range` is one of the names.
        fileprivate func matches(_ bytes: UnsafeBufferPointer<UInt8>, _ range: Range<Int>, precedesMacro: Bool) -> Bool {
            var start = range.lowerBound, isASCII = true
            for index in range.lowerBound...range.upperBound {
                guard index == range.upperBound || bytes[index] == 47 else {
                    if bytes[index] >= 128 { isASCII = false }
                    continue
                }
                if index > start, precedesMacro || !isASCII || shapes[Self.shape(bytes[start], index - start)] {
                    var name = String(decoding: bytes[start..<index], as: UTF8.self)
                    if caseInsensitive { name = name.lowercased() }
                    if names.contains(name) || (precedesMacro && folders.contains(name)) { return true }
                }
                start = index + 1
                isASCII = true
            }
            return false
        }
    }

    static let definitions: Set<String> = [
        "def", "gdef", "edef", "xdef", "newcommand", "renewcommand", "providecommand", "DeclareRobustCommand",
        "NewDocumentCommand", "RenewDocumentCommand", "ProvideDocumentCommand", "DeclareDocumentCommand",
    ]
    fileprivate static let endsWord: [Bool] = (0..<256).map { $0 <= 32 || "{}[](),;=\"'`%$&~^<>|:!?*#\\".utf8.contains(UInt8($0)) }

    /// Byte length of a TeX underscore escape (`\_` or `\string` + spaces/tabs + `_`) at `index`,
    /// or `0` when `bytes[index]` does not start one.
    static func underscoreEscapeLength(_ bytes: UnsafeBufferPointer<UInt8>, at index: Int) -> Int {
        guard index + 1 < bytes.count, bytes[index] == 92 else { return 0 } // \
        if bytes[index + 1] == 95 { return 2 } // \_
        guard index + 7 < bytes.count,
              bytes[index + 1] == 115, bytes[index + 2] == 116, bytes[index + 3] == 114,
              bytes[index + 4] == 105, bytes[index + 5] == 110, bytes[index + 6] == 103 else { return 0 } // string
        var cursor = index + 7
        while cursor < bytes.count, bytes[cursor] == 32 || bytes[cursor] == 9 { cursor += 1 }
        return cursor < bytes.count && bytes[cursor] == 95 ? (cursor + 1) - index : 0
    }

    private(set) var names: [Name] = []
    /// The macros the source defines whose text gives a parameter to a command, with that command,
    /// and whether the parameter is only a part of the name: `img/#1`.
    private(set) var calls: [(macro: String, command: String, isPart: Bool)] = []
    /// The macros that a slash follows, as if they name a folder: `\figs/a.png`, `{\figs}/a.png`.
    private(set) var folderMacros: Set<String> = []

    init(_ source: String, for wanted: Wanted) {
        var source = source
        source.withUTF8 { bytes in Self.endsWord.withUnsafeBufferPointer { scan(bytes, endsWord: $0, for: wanted) } }
    }

    private mutating func scan(_ bytes: UnsafeBufferPointer<UInt8>, endsWord: UnsafeBufferPointer<Bool>, for wanted: Wanted) {
        /// A command by the place of its name: most of them never matter.
        struct Command { let name: Range<Int>; let defines: Bool }
        struct Group {
            let command: Command?
            let isOption: Bool
            let defining: Range<Int>?
            let macro: Range<Int>?
            /// The first macro in it: what `\newcommand{\name}` defines.
            var first: Range<Int>?
        }
        var groups: [Group] = []
        /// The command the next group belongs to, the macro it defines, and the macro whose text this is.
        var command: Command?, defining: Range<Int>?, macro: Range<Int>?
        var index = 0, line = 1
        /// How many more UTF-8 bytes than UTF-16 units lie before `index`.
        var surplus = 0
        /// Where text right behind a macro starts.
        var macroEnd = -1

        func text(_ range: Range<Int>) -> String { String(decoding: bytes[range], as: UTF8.self) }
        func open(isOption: Bool) {
            groups.append(Group(command: command, isOption: isOption, defining: defining, macro: macro))
            if let defining, !isOption, command?.defines == true { macro = defining }
            command = nil
            defining = nil
        }
        func close() {
            guard let group = groups.popLast() else { return }
            command = group.command
            defining = group.defining ?? (group.isOption ? nil : group.first)
            macro = group.macro
        }
        func note(_ range: Range<Int>, surplus: Int, hasUnderscoreEscape: Bool = false) {
            let precedesMacro = range.upperBound < bytes.count && (bytes[range.upperBound] == 92 || bytes[range.upperBound] == 35)
            let decodedText: String
            if hasUnderscoreEscape {
                let raw = text(range)
                guard let (decoded, _) = TeXReferenceUpdater.decodeTeXUnderscores(raw) else { return }
                var copy = decoded
                let matched = copy.withUTF8 { wanted.matches($0, 0..<$0.count, precedesMacro: precedesMacro) }
                guard matched else { return }
                decodedText = decoded
            } else {
                guard wanted.matches(bytes, range, precedesMacro: precedesMacro) else { return }
                decodedText = text(range)
            }
            var before = range.lowerBound - 1, after = range.upperBound
            while before > 0, bytes[before] <= 32 { before -= 1 }
            while after < bytes.count, bytes[after] <= 32 { after += 1 }
            let follows = macroEnd == range.lowerBound
            let isWhole = (follows || (before >= 0 && "{[,=\"".utf8.contains(bytes[before]))) && (after == bytes.count || "}],\"".utf8.contains(bytes[after]))
            names.append(Name(
                text: decodedText, utf16Offset: range.lowerBound - surplus, line: line, command: (groups.last?.command?.name).map(text),
                followsMacro: follows, precedesMacro: precedesMacro, isWhole: isWhole,
                precedingCommand: follows ? (command?.name).map(text) : nil, isInGroup: !groups.isEmpty,
                definedMacro: macro.map(text)
            ))
        }
        /// The rest of an argument as one name, for a name with a space in it.
        func noteRest(from first: Int) {
            guard wanted.hasOddNames else { return }
            var start = first, end = first, hasEscape = false
            while end < bytes.count, bytes[end] != 123, bytes[end] != 125, bytes[end] != 37 {
                if bytes[end] == 92 {
                    let len = Self.underscoreEscapeLength(bytes, at: end)
                    guard len > 0 else { break }
                    hasEscape = true
                    end += len
                    continue
                }
                end += 1
            }
            guard end < bytes.count, bytes[end] == 125 else { return }
            while start < end, bytes[start] <= 32 || bytes[start] == 34 { start += 1 }
            while end > start, bytes[end - 1] <= 32 || bytes[end - 1] == 34 { end -= 1 }
            if bytes[start..<end].contains(where: { endsWord[Int($0)] }) { note(start..<end, surplus: surplus, hasUnderscoreEscape: hasEscape) }
        }

        while index < bytes.count {
            let byte = bytes[index]
            let startEscape = byte == 92 ? Self.underscoreEscapeLength(bytes, at: index) : 0
            guard endsWord[Int(byte)] && startEscape == 0 else {
                let start = index, before = surplus
                var end = index + startEscape, isASCII = true, hasEscape = startEscape > 0
                while end < bytes.count {
                    if !endsWord[Int(bytes[end])] {
                        if bytes[end] >= 128 { isASCII = false }
                        end += 1
                    } else if bytes[end] == 92 {
                        let len = Self.underscoreEscapeLength(bytes, at: end)
                        guard len > 0 else { break }
                        hasEscape = true
                        end += len
                    } else {
                        break
                    }
                }
                if !isASCII { for byte in bytes[start..<end] where byte >= 128 { surplus += byte < 192 ? 1 : byte >= 240 ? -1 : 0 } }
                index = end
                // The full stop of a sentence.
                while end > start, bytes[end - 1] == 46 { end -= 1 }
                if end > start { note(start..<end, surplus: before, hasUnderscoreEscape: hasEscape) }
                command = nil
                continue
            }
            switch byte {
            case 10: line += 1
            case 13: if index + 1 == bytes.count || bytes[index + 1] != 10 { line += 1 }
            case 92: // \
                let start = index + 1
                index = start
                while index < bytes.count, bytes[index] == 64 || (65...90).contains(bytes[index] & 0xDF) { index += 1 }
                guard index > start else { // a control symbol, but not a line break
                    if index < bytes.count, bytes[index] > 32, bytes[index] < 128 { index += 1 }
                    continue
                }
                let name = start..<index
                if groups.last?.first == nil, !groups.isEmpty { groups[groups.count - 1].first = name }
                if command?.defines == true, defining == nil {
                    defining = name
                } else {
                    // `\def`, `\gdef` or a long name.
                    let mayDefine = name.count > 9 || (name.count < 5 && bytes[index - 1] == 102)
                    command = Command(name: name, defines: mayDefine && Self.definitions.contains(text(name)))
                    defining = nil
                }
                while index < bytes.count, bytes[index] == 32 { index += 1 }
                macroEnd = index
                var next = index
                while next < bytes.count, bytes[next] == 125 { next += 1 }
                if next < bytes.count, bytes[next] == 47 { folderMacros.insert(text(name)) }
                if !groups.isEmpty { noteRest(from: index) }
                continue
            case 35: // #
                let isPart = index > 0 && !endsWord[Int(bytes[index - 1])] || macroEnd == index
                while index < bytes.count, bytes[index] == 35 { index += 1 }
                if index < bytes.count, (49...57).contains(bytes[index]) { index += 1 }
                macroEnd = index
                if !groups.isEmpty { noteRest(from: index) }
                if let macro, let command = groups.last?.command { calls.append((text(macro), text(command.name), isPart)) }
                continue
            case 123: // {
                open(isOption: false)
                noteRest(from: index + 1)
            case 125: // }
                while groups.last?.isOption == true { close() }
                close()
            case 91 where command != nil: open(isOption: true) // [
            case 93 where groups.last?.isOption == true: close() // ]
            case 9, 32, 42, 61: break // blanks, * and =
            default: command = nil
            }
            index += 1
        }
    }
}
