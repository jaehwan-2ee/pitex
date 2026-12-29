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

    private struct QuoteLevel {
        /// The quote open in this shell's text (`'` or `"`).
        var open: UInt8?
        /// Enclosing outer layers (`'`, `"`, or `` ` ``), outermost first.
        var layers: [UInt8]
        /// Command-line bytes seen so far as this shell sees them.
        var before: [UInt8]

        /// `value` as one literal word (or part of an open quoted word) for
        /// this shell that survives every enclosing shell layer unchanged.
        func place(_ value: String) -> [UInt8] {
            let word = "'\(value.replacingOccurrences(of: "'", with: "'\\''"))'"
            var text: String
            if let q = open {
                let marker = String(UnicodeScalar(q))
                text = marker + word + marker
            } else {
                text = word
            }
            for quote in layers.reversed() {
                if quote == UInt8(ascii: "'") {
                    text = text.replacingOccurrences(of: "'", with: "'\\''")
                } else {
                    var escaped = ""
                    escaped.reserveCapacity(text.utf8.count)
                    for scalar in text.unicodeScalars {
                        if scalar == "\\" || scalar == "$" || scalar == "`"
                            || (scalar == "\"" && quote == UInt8(ascii: "\"")) {
                            escaped.append("\\")
                        }
                        escaped.unicodeScalars.append(scalar)
                    }
                    text = escaped
                }
            }
            return Array(text.utf8)
        }
    }

    /// Replace `{file}`, `{filename}` and `{outdir}` in `template`.
    ///
    /// One left-to-right pass over the ORIGINAL template: a substituted
    /// value is never rescanned, so a filename literally containing
    /// `{outdir}` or `{filename}` survives as data instead of being
    /// rewritten by a later pass. Ported from Rust `#328`
    /// `substitute_placeholders_for_source` in `Linux/crates/pitex-shell/src/model.rs`.
    public static func expand(_ template: String, file: String, filename: String, outdir: String,
                              quotePaths: Bool = true) -> String {
        let keys: [(token: [UInt8], value: String, alwaysQuote: Bool)] = [
            (Array("{filename}".utf8), filename, false),
            (Array("{outdir}".utf8), outdir, true),
            (Array("{file}".utf8), file, false),
        ]
        let quotes: [UInt8] = [UInt8(ascii: "\""), UInt8(ascii: "'")]
        // Bytes, not Characters: a combining mark after a quote would hide it.
        let input = Array(template.utf8)
        var result: [UInt8] = []
        result.reserveCapacity(input.count)
        var level = QuoteLevel(open: nil, layers: [], before: [])
        // What each command substitution or command string is inside:
        // the closing byte, whether an outer shell runs it, and the level to restore.
        var around: [(close: UInt8, byOuter: Bool, level: QuoteLevel)] = []
        var index = 0
        while index < input.count {
            let rest = input[index...]
            var matched = false
            // Wrapped placeholder: `"{file}"` or `'{file}'` when no quote is open
            // and the placeholder is emitted quoted.
            if level.open == nil {
                for quote in quotes {
                    for entry in keys where quotePaths || entry.alwaysQuote {
                        let spanLen = entry.token.count + 2
                        if rest.count >= spanLen,
                           rest[rest.startIndex] == quote,
                           rest[rest.index(rest.startIndex, offsetBy: spanLen - 1)] == quote,
                           rest[rest.index(after: rest.startIndex)...].starts(with: entry.token) {
                            result += level.place(entry.value)
                            level.before.append(UInt8(ascii: "x"))
                            index += spanLen
                            matched = true
                            break
                        }
                    }
                    if matched { break }
                }
            }
            if matched { continue }

            for entry in keys {
                if rest.starts(with: entry.token) {
                    if quotePaths || entry.alwaysQuote {
                        result += level.place(entry.value)
                    } else {
                        result += Array(entry.value.utf8)
                    }
                    level.before.append(UInt8(ascii: "x"))
                    index += entry.token.count
                    matched = true
                    break
                }
            }
            if matched { continue }

            // An outer shell ends its string whatever quote is open inside.
            if let n = around.lastIndex(where: { $0.close != UInt8(ascii: ")") || $0.byOuter }),
               !level.layers.isEmpty {
                let close = around[n].close
                let outerLayers = level.layers.dropLast()
                let end = nextUnit(in: rest, layers: outerLayers)
                if close != UInt8(ascii: ")"),
                   let end, end.byte == close,
                   let inner = nextUnit(in: rest, layers: level.layers[...]),
                   inner.byte == end.byte, inner.length == end.length {
                    result += input[index..<(index + end.length)]
                    index += end.length
                    level = around[n].level
                    around.removeSubrange(n...)
                    level.before.append(UInt8(ascii: "x"))
                    continue
                }
            }

            guard let unit = nextUnit(in: rest, layers: level.layers[...]) else { break }
            let ch = unit.byte
            let length = unit.length
            let next = nextUnit(in: input[(index + length)...], layers: level.layers[...])

            if ch == UInt8(ascii: "`") || (ch == UInt8(ascii: "$") && next?.byte == UInt8(ascii: "(")) {
                // The outermost shell that reads it between double quotes runs it.
                var outerMatch: Int?
                for n in level.layers.indices {
                    let layerQuote = level.layers[n]
                    guard layerQuote == UInt8(ascii: "\"") else { continue }
                    if let seen = nextUnit(in: rest, layers: level.layers[..<n]),
                       seen.byte == ch,
                       let atLayer = nextUnit(in: rest, layers: level.layers[...n]),
                       seen.byte == atLayer.byte, seen.length == atLayer.length {
                        outerMatch = n
                        break
                    }
                }
                let runsHere = level.open != UInt8(ascii: "'")
                if outerMatch != nil || runsHere {
                    var inside = QuoteLevel(open: nil, layers: level.layers, before: [])
                    if let n = outerMatch {
                        inside.layers = Array(level.layers[..<n])
                    }
                    var stepLen = length
                    if ch == UInt8(ascii: "$") {
                        stepLen += next?.length ?? 0
                    } else {
                        inside.layers.append(UInt8(ascii: "`"))
                    }
                    result += input[index..<(index + stepLen)]
                    index += stepLen
                    let close = ch == UInt8(ascii: "$") ? UInt8(ascii: ")") : UInt8(ascii: "`")
                    around.append((close: close, byOuter: outerMatch != nil, level: level))
                    level = inside
                    continue
                }
            }

            result += input[index..<(index + length)]
            index += length

            if level.open == UInt8(ascii: "'"), ch != UInt8(ascii: "'") {
                // Nothing else counts between single quotes.
            } else if ch == UInt8(ascii: "\\"),
                      let next,
                      next.byte == UInt8(ascii: "\\")
                          || next.byte == UInt8(ascii: "$")
                          || next.byte == UInt8(ascii: "`")
                          || quotes.contains(next.byte),
                      !closesOuterString(
                          in: input[index...],
                          around: around,
                          layers: level.layers
                      ) {
                // `\"` is a character, not a quote — unless `next` actually
                // terminates an enclosing outer command string (e.g. trailing
                // `\` before `'` in `bash -c 'echo \'`).
                result += input[index..<(index + next.length)]
                index += next.length
                level.before.append(ch)
                level.before.append(next.byte)
                continue
            } else if ch == UInt8(ascii: "("), level.open == nil, !around.isEmpty {
                let inside = QuoteLevel(open: nil, layers: level.layers, before: [])
                around.append((close: UInt8(ascii: ")"), byOuter: false, level: level))
                level = inside
                continue
            } else if level.open == nil, ch == UInt8(ascii: ")"), around.last?.close == UInt8(ascii: ")") {
                if let outer = around.popLast() {
                    level = outer.level
                }
                level.before.append(UInt8(ascii: "x"))
                continue
            } else if level.open == ch {
                level.open = nil
            } else if level.open == nil, quotes.contains(ch) {
                if opensCommandString(level.before[...], quote: ch) {
                    var layers = level.layers
                    layers.append(ch)
                    let inside = QuoteLevel(open: nil, layers: layers, before: [])
                    around.append((close: ch, byOuter: false, level: level))
                    level = inside
                    continue
                }
                level.open = ch
            }
            level.before.append(ch)
        }
        return String(decoding: result, as: UTF8.self)
    }

    /// True when the next unit in `rest` terminates an enclosing outer command
    /// string (`'` or `"`) rather than belonging to the current inner shell.
    private static func closesOuterString(
        in rest: ArraySlice<UInt8>,
        around: [(close: UInt8, byOuter: Bool, level: QuoteLevel)],
        layers: [UInt8]
    ) -> Bool {
        guard let n = around.lastIndex(where: { $0.close != UInt8(ascii: ")") || $0.byOuter }),
              !layers.isEmpty else { return false }
        let close = around[n].close
        guard close != UInt8(ascii: ")"),
              let end = nextUnit(in: rest, layers: layers.dropLast()),
              end.byte == close,
              let inner = nextUnit(in: rest, layers: layers[...]) else { return false }
        return inner.byte == end.byte && inner.length == end.length
    }

    /// The first byte of `input` as seen by a shell inside `layers`, and how
    /// many raw bytes it consumes: e.g. inside `"..."`, `\"` is seen as `"`
    /// (2 bytes); inside `'...'`, `'\''` and `'"'"'` are seen as `'` (4 and 5 bytes).
    private static func nextUnit(in input: ArraySlice<UInt8>, layers: ArraySlice<UInt8>) -> (byte: UInt8, length: Int)? {
        guard let quote = layers.last else {
            guard let first = input.first else { return nil }
            return (first, 1)
        }
        let outer = layers.dropLast()
        let escapes: [[UInt8]]
        if quote == UInt8(ascii: "'") {
            escapes = [
                Array("'\\''".utf8),
                Array("'\"'\"'".utf8),
            ]
        } else if quote == UInt8(ascii: "\"") {
            escapes = [
                Array("\\\"".utf8),
                Array("\\$".utf8),
                Array("\\`".utf8),
                Array("\\\\".utf8),
            ]
        } else {
            // Backtick layer `` `...` ``
            escapes = [
                Array("\\$".utf8),
                Array("\\`".utf8),
                Array("\\\\".utf8),
            ]
        }
        for escape in escapes {
            var consumed = 0
            var ok = true
            for wanted in escape {
                if let unit = nextUnit(in: input.dropFirst(consumed), layers: outer), unit.byte == wanted {
                    consumed += unit.length
                } else {
                    ok = false
                    break
                }
            }
            if ok, let last = escape.last {
                return (last, consumed)
            }
        }
        return nextUnit(in: input, layers: outer)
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
