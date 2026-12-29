import Foundation

/// Expands build-command placeholders against explicit values.
///
/// With `quotePaths` every substitution is a single-quoted POSIX word,
/// so a source named `it's main.tex` or a `.pitex-live` path survives
/// the login shell untouched — the earlier live path substituted
/// `{file}` raw, which broke the stock tectonic preset on any spaced
/// filename. Live builds always use this mode.
///
/// With `quotePaths` off, `{file}`/`{filename}` stay verbatim (the
/// long-standing manual-template behaviour, including a user-quoted
/// `"{file}"`), while `{outdir}` is still emitted quoted — it exists
/// only to name a possibly-spaced directory.
///
/// A placeholder the user already wrapped in matching quotes collapses
/// to the same quoted form rather than nesting — but only when the
/// emitted value is itself quoted: `"{outdir}"` becomes `'a b'`,
/// never `"'a b'"`; a raw-mode `"{file}"` keeps the user's quotes.
/// A quoted value inside a longer quoted word, as in `"{outdir}/main.pdf"`,
/// closes the user's quote and opens it again: `""'a b'"/main.pdf"`, one word.
public enum BuildCommandPlaceholders {

    /// Replace `{file}`, `{filename}` and `{outdir}` in `template`.
    ///
    /// One left-to-right pass over the ORIGINAL template: a substituted
    /// value is never rescanned, so a filename literally containing
    /// `{outdir}` or `{filename}` survives as data instead of being
    /// rewritten by a later pass.
    public static func expand(_ template: String, file: String, filename: String, outdir: String,
                              quotePaths: Bool = true) -> String {
        let values: [(token: [UInt8], value: String)] = [
            (Array("{file}".utf8), file), (Array("{filename}".utf8), filename), (Array("{outdir}".utf8), outdir),
        ]
        let quotes: Set<UInt8> = [UInt8(ascii: "'"), UInt8(ascii: "\"")]
        // Bytes, not Characters: a combining mark after a quote would hide it.
        let input = Array(template.utf8)
        var result: [UInt8] = []
        // The user's quote open at this place.
        var open: UInt8?
        // Each `$(…)`, `` `…` `` or command string around this place has quotes of its
        // own: the byte that closes it, the quote open around it, the command-string
        // quote (`'` or `"`) if it is a command string, and the command-line text
        // seen so far at the enclosing level.
        var nested: [(close: UInt8, around: UInt8?, commandQuote: UInt8?, before: [UInt8])] = []
        var before: [UInt8] = []
        var index = 0
        while index < input.count {
            let byte = input[index]
            let commandLayers = nested.compactMap(\.commandQuote)
            // The user's own quotes around exactly one placeholder.
            let wrapped = open == nil && quotes.contains(byte)
            if let (token, value) = values.first(where: { input[(index + (wrapped ? 1 : 0))...].starts(with: $0.token) }) {
                let quoted = quotePaths || token == Array("{outdir}".utf8)
                let end = index + token.count
                let innerWord = "'\(value.replacingOccurrences(of: "'", with: "'\\''"))'"
                if wrapped, quoted, end + 1 < input.count, input[end + 1] == byte {
                    result += encodeForCommandLayers(innerWord, layers: commandLayers)
                    before.append(UInt8(ascii: "x"))
                    index = end + 2
                    continue
                }
                if !wrapped {
                    if quoted {
                        let around = open.map { String(UnicodeScalar($0)) } ?? ""
                        let placed = around + innerWord + around
                        result += encodeForCommandLayers(placed, layers: commandLayers)
                    } else {
                        result += Array(value.utf8)
                    }
                    before.append(UInt8(ascii: "x"))
                    index = end
                    continue
                }
            }
            // Inside a single-quoted command string, an unescaped `'` always ends it.
            if let last = nested.last, last.commandQuote == UInt8(ascii: "'"), byte == UInt8(ascii: "'") {
                result.append(byte)
                index += 1
                open = last.around
                before = last.before
                before.append(UInt8(ascii: "x"))
                nested.removeLast()
                continue
            }
            result.append(byte)
            index += 1
            let next = index < input.count ? input[index] : nil
            if open == UInt8(ascii: "'"), byte != UInt8(ascii: "'") {
                // Nothing else counts between single quotes.
                before.append(byte)
            } else if byte == UInt8(ascii: "\\"), let next, quotes.contains(next) || "\\$`".utf8.contains(next) {
                // `\"` is a character, not a quote.
                result.append(next)
                index += 1
                before.append(byte)
                before.append(next)
            } else if byte == UInt8(ascii: "$"), next == UInt8(ascii: "(") {
                result.append(UInt8(ascii: "("))
                index += 1
                nested.append((UInt8(ascii: ")"), open, nil, before))
                open = nil
                before = []
            } else if byte == UInt8(ascii: "("), open == nil, !nested.isEmpty {
                nested.append((UInt8(ascii: ")"), nil, nil, before))
                before = []
            } else if open == nil, let last = nested.last, last.close == byte {
                open = last.around
                before = last.before
                before.append(UInt8(ascii: "x"))
                nested.removeLast()
            } else if byte == UInt8(ascii: "`") {
                nested.append((byte, open, nil, before))
                open = nil
                before = []
            } else if open == nil, quotes.contains(byte), opensCommandString(before[...], quote: byte) {
                nested.append((byte, nil, byte, before))
                before = []
            } else if open == byte {
                open = nil
                before.append(byte)
            } else if open == nil, quotes.contains(byte) {
                open = byte
                before.append(byte)
            } else {
                before.append(byte)
            }
        }
        return String(decoding: result, as: UTF8.self)
    }

    /// Encodes an already-quoted inner shell expression through each enclosing
    /// command-string layer from innermost to outermost so every shell layer
    /// delivers the literal value as one word.
    private static func encodeForCommandLayers(_ value: String, layers: [UInt8]) -> [UInt8] {
        var encoded = value
        for quote in layers.reversed() {
            if quote == UInt8(ascii: "'") {
                encoded = encoded.replacingOccurrences(of: "'", with: "'\\''")
            } else if quote == UInt8(ascii: "\"") {
                var escaped = ""
                escaped.reserveCapacity(encoded.utf8.count)
                for scalar in encoded.unicodeScalars {
                    if scalar == "\\" || scalar == "\"" || scalar == "$" || scalar == "`" {
                        escaped.append("\\")
                    }
                    escaped.unicodeScalars.append(scalar)
                }
                encoded = escaped
            }
        }
        return Array(encoded.utf8)
    }

    /// Whether `quote` (`"` or `'`) after `before` opens a command string for
    /// another shell (`bash -lc "…"`, `bash -c '…'`, `"bash" -c "…"`,
    /// `env A=1 "bash" -c "…"`, `eval '…'`, `script -qec "…"`,
    /// `nix-shell --run "…"`, or latexmk's `-pdflatex="…"`). Ported from
    /// `command_string_shell` in `Linux/crates/pitex-shell/src/model.rs`.
    private static func opensCommandString(_ before: ArraySlice<UInt8>, quote: UInt8) -> Bool {
        let prefixes: Set<String> = [
            "env", "exec", "command", "nohup", "nice", "time", "timeout",
            "sudo", "stdbuf", "{", "!", "if", "then", "else", "do", "while",
        ]
        let shells: Set<String> = ["sh", "bash", "dash", "zsh", "ksh", "fish", "script", "su"]
        let text = String(decoding: before, as: UTF8.self)
        var words: [(text: String, isQuoted: Bool)] = []
        var start = 0
        var word: (text: String, isQuoted: Bool)?
        var open: Character?
        var idx = text.startIndex
        while idx < text.endIndex {
            let ch = text[idx]
            let nextIdx = text.index(after: idx)
            if ch == "\\", open != "'", nextIdx < text.endIndex {
                let next = text[nextIdx]
                if next == " " || next == "\n" || next == "\\" || next == "'" || next == "\"" {
                    idx = text.index(after: nextIdx)
                    if next != "\n" {
                        var current = word ?? ("", false)
                        current.text.append(next)
                        word = current
                    }
                    continue
                }
            }
            idx = nextIdx
            if open == ch {
                open = nil
            } else if open == nil, ch == "'" || ch == "\"" {
                open = ch
                var current = word ?? ("", false)
                current.isQuoted = true
                word = current
            } else if open == nil, ch == " " || ch == "\t" {
                if let current = word { words.append(current); word = nil }
            } else if open == nil, ";|&(\n".contains(ch), !(ch == "&" && word?.text.hasSuffix(">") == true) {
                if let current = word { words.append(current); word = nil }
                start = words.count
            } else {
                var current = word ?? ("", false)
                current.text.append(ch)
                current.isQuoted = current.isQuoted && (open != nil || ch != "/")
                word = current
            }
        }
        if let current = word {
            let lower = current.text.lowercased()
            return lower.hasPrefix("-") && lower.hasSuffix("latex=")
        }
        guard let last = words.popLast()?.text.lowercased() else { return false }
        if ["eval", "--run", "--command"].contains(last) { return true }
        let isFlag = last.hasPrefix("-") && last.hasSuffix("c") && last.utf8.count <= 5
            && last.dropFirst().utf8.allSatisfy { (UInt8(ascii: "a")...UInt8(ascii: "z")).contains($0) }
        guard isFlag else { return false }
        for at in stride(from: words.count - 1, through: 0, by: -1) {
            let (rawWord, isQuoted) = words[at]
            let name = String(rawWord.split(separator: "/").last ?? Substring(rawWord)).lowercased()
            guard shells.contains(name) else { continue }
            if quote == UInt8(ascii: "'"), at < start { continue }
            if isQuoted {
                if at < start { continue }
                let first = words[start..<at].first { $0.text.hasPrefix("-") || !$0.text.contains("=") }
                if let first, !prefixes.contains(first.text) { continue }
                let options = Array(words[(at + 1)...])
                let hasScript = options.indices.contains { n in
                    let takesValue = n > 0 && (options[n - 1].text.hasPrefix("--")
                        || options[n - 1].text.hasSuffix("o") || options[n - 1].text.hasSuffix("O"))
                    let firstChar = options[n].text.first
                    let isOptionOrVar = firstChar == "-" || firstChar == "+" || firstChar == "$"
                    return !isOptionOrVar && !takesValue
                }
                if hasScript { continue }
            }
            return true
        }
        return false
    }
}
