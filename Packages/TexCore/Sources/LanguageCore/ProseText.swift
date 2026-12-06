/// The text a reader sees — shared by the word count and the spell checker
/// so both skip the same markup. Rust twin: `language-core/src/prose.rs`.
public enum ProseText {
    private static let verbatimEnvironments: Set<String> = [
        "verbatim", "verbatim*", "Verbatim", "Verbatim*", "lstlisting", "minted", "comment",
    ]

    /// Commands whose first brace argument is a key, path or URL, not prose.
    private static func skipsArgument(_ name: String) -> Bool {
        ["label", "ref", "eqref", "autoref", "cref", "Cref", "pageref", "input", "include",
         "includeonly", "usepackage", "documentclass", "includegraphics", "url", "href",
         "vspace", "hspace"].contains(name)
            || name.hasPrefix("cite") || name.hasSuffix("cite") || name.hasPrefix("bibliography")
    }

    /// Which groups after a command are skipped.
    private enum Pending {
        case none
        /// `[…]` options, then one `{…}` key, across whitespace.
        case key
        /// `[…]` groups right after the command (`\\[2pt]`).
        case options
        /// Every `[…]` or `{…}` group right after `\begin{env}`.
        case arguments
    }

    /// Text tokens outside math, comments, control sequences, verbatim
    /// environments, `\verb`, the key argument (plus any `[…]` options)
    /// of `skipsArgument` commands, `\\[…]`, and the arguments of
    /// `\begin{env}`. When `\begin{document}` is present
    /// only the text between it and `\end{document}` counts.
    public static func ranges(tokens: [LanguageToken], source: String) -> [SourceRange] {
        let bytes = Array(source.utf8)
        var result: [SourceRange] = []
        var environmentCommand = ""
        var verbatim: String?
        var pending = Pending.none
        // Opening byte, closing byte and depth of the argument being skipped.
        var group: (open: UInt8, close: UInt8, depth: Int)?
        var skipUntil = 0
        tokens: for token in tokens {
            let start = token.range.utf8Offset
            let end = token.range.endUTF8Offset
            if start < skipUntil { continue }
            switch token.kind {
            case .environmentName(let name):
                if verbatim == nil, environmentCommand == "begin" {
                    if name == "document" {
                        result.removeAll()
                    } else if verbatimEnvironments.contains(name) {
                        verbatim = name
                    } else if end < bytes.count, bytes[end] == 125 {
                        skipUntil = end + 1
                        pending = .arguments
                    }
                } else if verbatim == nil, environmentCommand == "end", name == "document" {
                    break tokens
                } else if environmentCommand == "end", verbatim == name {
                    verbatim = nil
                }
                continue
            case .controlSequence(let name):
                environmentCommand = name == "begin" || name == "end" ? name : ""
            default:
                break
            }
            if verbatim != nil { continue }
            // An argument whose closing brace was eaten by a comment or not yet
            // typed must not hide the rest of the file.
            switch token.kind {
            case .comment(let text) where group.map({ text.utf8.contains($0.close) }) ?? false:
                group = nil
            case .whitespace(let text) where text.utf8.filter({ $0 == 10 }).count > 1:
                group = nil
            default:
                break
            }
            if let current = group {
                if case .leftBrace = token.kind, bytes[start] == current.open {
                    group?.depth += 1
                } else if case .rightBrace = token.kind, bytes[start] == current.close {
                    group = current.depth == 1 ? nil : (current.open, current.close, current.depth - 1)
                }
                continue
            }
            switch token.kind {
            case .controlSequence("verb"):
                pending = .none
                let at = end < bytes.count && bytes[end] == 42 ? end + 1 : end
                if at < bytes.count {
                    let delimiter = bytes[at]
                    skipUntil = bytes[(at + 1)...].firstIndex(of: delimiter).map { $0 + 1 } ?? bytes.count
                }
            case .controlSequence(let name):
                pending = skipsArgument(name) ? .key : name == "\\" ? .options : .none
            case .leftBrace where bytes[start] == 91 && pending != .none
                || bytes[start] == 123 && (pending == .key || pending == .arguments):
                let open = bytes[start]
                // `[…]` options come before the key, so keep waiting for it.
                if open == 123, pending == .key { pending = .none }
                group = (open, open == 123 ? 125 : 93, 1)
            case .whitespace where pending == .key:
                break
            case .text("*") where pending != .none:
                break
            case .text:
                pending = .none
                result.append(token.range)
            default:
                pending = .none
            }
        }
        return result
    }

    /// Words in `ranges`: runs split at `~` (a typeset space) that hold a
    /// letter or digit. Streams through `DeterministicTeXLexer.scan` directly
    /// so counting a multi-megabyte document allocates no `[LanguageToken]`.
    /// `\input`/`\include` names before `\begin{document}`. Those files hold
    /// macros, not prose, so the project word count leaves them out.
    /// Mirrors Rust `ProseText::preamble_inputs`.
    public static func preambleInputs(_ source: String) -> [String] {
        var names: [String] = []
        for line in source.split(omittingEmptySubsequences: false, whereSeparator: \.isNewline) {
            let code = uncommented(line)
            if code.contains("\\begin{document}") { break }
            var rest = code
            while let at = rest.firstIndex(of: "\\") {
                rest = rest[rest.index(after: at)...]
                let tail: Substring
                if rest.hasPrefix("input") { tail = rest.dropFirst(5) }
                else if rest.hasPrefix("include") { tail = rest.dropFirst(7) }
                else { continue }
                let group = tail.drop(while: \.isWhitespace)
                guard group.first == "{", let close = group.firstIndex(of: "}") else { continue }
                let arg = group[group.index(after: group.startIndex)..<close].trimmingCharacters(in: .whitespaces)
                if !arg.isEmpty { names.append(arg) }
            }
        }
        return names
    }

    /// `line` up to its first unescaped `%`.
    private static func uncommented(_ line: Substring) -> Substring {
        var index = line.startIndex
        while index < line.endIndex {
            switch line[index] {
            case "\\":
                index = line.index(after: index)
                if index < line.endIndex { index = line.index(after: index) }
            case "%": return line[..<index]
            default: index = line.index(after: index)
            }
        }
        return line
    }

    public static func wordCount(_ source: String) -> Int {
        func run(_ bytes: UnsafeBufferPointer<UInt8>) -> Int {
            let count = bytes.count
            func equals(_ start: Int, _ end: Int, _ lit: StaticString) -> Bool {
                guard end - start == lit.utf8CodeUnitCount else { return false }
                for i in 0..<lit.utf8CodeUnitCount where bytes[start + i] != lit.utf8Start[i] { return false }
                return true
            }
            func hasPrefix(_ start: Int, _ end: Int, _ lit: StaticString) -> Bool {
                guard end - start >= lit.utf8CodeUnitCount else { return false }
                for i in 0..<lit.utf8CodeUnitCount where bytes[start + i] != lit.utf8Start[i] { return false }
                return true
            }
            func hasSuffix(_ start: Int, _ end: Int, _ lit: StaticString) -> Bool {
                let n = lit.utf8CodeUnitCount
                guard end - start >= n else { return false }
                let base = end - n
                for i in 0..<n where bytes[base + i] != lit.utf8Start[i] { return false }
                return true
            }
            func isVerbatimEnv(_ start: Int, _ end: Int) -> Bool {
                equals(start, end, "verbatim") || equals(start, end, "verbatim*")
                    || equals(start, end, "Verbatim") || equals(start, end, "Verbatim*")
                    || equals(start, end, "lstlisting") || equals(start, end, "minted")
                    || equals(start, end, "comment")
            }
            func skipsArg(_ start: Int, _ end: Int) -> Bool {
                if hasPrefix(start, end, "cite") || hasSuffix(start, end, "cite")
                    || hasPrefix(start, end, "bibliography") {
                    return true
                }
                switch end - start {
                case 3: return equals(start, end, "ref") || equals(start, end, "url")
                case 4: return equals(start, end, "cref") || equals(start, end, "Cref") || equals(start, end, "href")
                case 5: return equals(start, end, "label") || equals(start, end, "eqref") || equals(start, end, "input")
                case 6: return equals(start, end, "vspace") || equals(start, end, "hspace")
                case 7: return equals(start, end, "autoref") || equals(start, end, "pageref") || equals(start, end, "include")
                case 10: return equals(start, end, "usepackage")
                case 11: return equals(start, end, "includeonly")
                case 13: return equals(start, end, "documentclass")
                case 15: return equals(start, end, "includegraphics")
                default: return false
                }
            }
            func countWords(in start: Int, _ end: Int) -> Int {
                var words = 0
                var segStart = start
                var i = start
                func finishSegment(_ segEnd: Int) {
                    guard segEnd > segStart else { return }
                    var hasNonASCII = false
                    var hasASCIIWord = false
                    for j in segStart..<segEnd {
                        let b = bytes[j]
                        if b >= 0x80 {
                            hasNonASCII = true
                            break
                        }
                        if (b >= 65 && b <= 90) || (b >= 97 && b <= 122) || (b >= 48 && b <= 57) {
                            hasASCIIWord = true
                        }
                    }
                    if !hasNonASCII {
                        if hasASCIIWord { words += 1 }
                    } else {
                        let slice = String(decoding: UnsafeBufferPointer(rebasing: bytes[segStart..<segEnd]), as: UTF8.self)
                        if slice.contains(where: { $0.isLetter || $0.isNumber }) { words += 1 }
                    }
                }
                while i < end {
                    if bytes[i] == 0x7E { // '~'
                        finishSegment(i)
                        segStart = i + 1
                    }
                    i += 1
                }
                finishSegment(end)
                return words
            }

            enum EnvCmd { case none, begin, end }
            var total = 0
            var envCmd = EnvCmd.none
            var verbatimRange: (start: Int, end: Int)?
            var pending = Pending.none
            var group: (open: UInt8, close: UInt8, depth: Int)?
            var skipUntil = 0
            var stopped = false

            DeterministicTeXLexer.scan(bytes, dialect: .latex, step: { _ in !stopped }) { lexeme, start, end in
                guard !stopped, start >= skipUntil else { return }
                switch lexeme {
                case .environmentName:
                    if verbatimRange == nil, envCmd == .begin {
                        if equals(start, end, "document") {
                            total = 0
                        } else if isVerbatimEnv(start, end) {
                            verbatimRange = (start, end)
                        } else if end < count, bytes[end] == 125 {
                            skipUntil = end + 1
                            pending = .arguments
                        }
                    } else if verbatimRange == nil, envCmd == .end, equals(start, end, "document") {
                        stopped = true
                    } else if envCmd == .end, let v = verbatimRange,
                              end - start == v.end - v.start,
                              (0..<(end - start)).allSatisfy({ bytes[start + $0] == bytes[v.start + $0] }) {
                        verbatimRange = nil
                    }
                    return
                case .controlSequence:
                    let nameStart = start + 1
                    if equals(nameStart, end, "begin") { envCmd = .begin }
                    else if equals(nameStart, end, "end") { envCmd = .end }
                    else { envCmd = .none }
                default:
                    break
                }
                if verbatimRange != nil { return }
                if let current = group {
                    switch lexeme {
                    case .comment:
                        for j in start..<end where bytes[j] == current.close {
                            group = nil
                            break
                        }
                    case .whitespace:
                        var newlines = 0
                        for j in start..<end where bytes[j] == 10 {
                            newlines += 1
                            if newlines > 1 { group = nil; break }
                        }
                    default:
                        break
                    }
                }
                if let current = group {
                    if lexeme == .leftBrace, bytes[start] == current.open {
                        group?.depth += 1
                    } else if lexeme == .rightBrace, bytes[start] == current.close {
                        group = current.depth == 1 ? nil : (current.open, current.close, current.depth - 1)
                    }
                    return
                }
                switch lexeme {
                case .controlSequence where equals(start + 1, end, "verb"):
                    pending = .none
                    let at = end < count && bytes[end] == 42 ? end + 1 : end
                    if at < count {
                        let delimiter = bytes[at]
                        var scan = at + 1
                        while scan < count, bytes[scan] != delimiter { scan += 1 }
                        skipUntil = scan < count ? scan + 1 : count
                    }
                case .controlSequence:
                    let nameStart = start + 1
                    if skipsArg(nameStart, end) {
                        pending = .key
                    } else if end - nameStart == 1, bytes[nameStart] == 92 {
                        pending = .options
                    } else {
                        pending = .none
                    }
                case .leftBrace where (bytes[start] == 91 && pending != .none)
                    || (bytes[start] == 123 && (pending == .key || pending == .arguments)):
                    let open = bytes[start]
                    if open == 123, pending == .key { pending = .none }
                    group = (open, open == 123 ? 125 : 93, 1)
                case .whitespace where pending == .key:
                    break
                case .text where pending != .none && end - start == 1 && bytes[start] == 42:
                    break
                case .text:
                    pending = .none
                    total += countWords(in: start, end)
                default:
                    pending = .none
                }
            }
            return total
        }
        if let result = source.utf8.withContiguousStorageIfAvailable(run) {
            return result
        }
        return Array(source.utf8).withUnsafeBufferPointer(run)
    }
}
