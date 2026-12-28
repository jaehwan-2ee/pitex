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
        // own: the byte that closes it and the quote open around it.
        var nested: [(close: UInt8, around: UInt8?)] = []
        var index = 0
        while index < input.count {
            let byte = input[index]
            // The user's own quotes around exactly one placeholder.
            let wrapped = open == nil && quotes.contains(byte)
            if let (token, value) = values.first(where: { input[(index + (wrapped ? 1 : 0))...].starts(with: $0.token) }) {
                let quoted = quotePaths || token == Array("{outdir}".utf8)
                let end = index + token.count
                let word = Array("'\(value.replacingOccurrences(of: "'", with: "'\\''"))'".utf8)
                if wrapped, quoted, end + 1 < input.count, input[end + 1] == byte {
                    result += word
                    index = end + 2
                    continue
                }
                if !wrapped {
                    let around = open.map { [$0] } ?? []
                    result += quoted ? around + word + around : Array(value.utf8)
                    index = end
                    continue
                }
            }
            result.append(byte)
            index += 1
            let next = index < input.count ? input[index] : nil
            if open == UInt8(ascii: "'"), byte != UInt8(ascii: "'") {
                // Nothing else counts between single quotes.
            } else if byte == UInt8(ascii: "\\"), let next, quotes.contains(next) || "\\$`".utf8.contains(next) {
                // `\"` is a character, not a quote.
                result.append(next)
                index += 1
            } else if byte == UInt8(ascii: "$"), next == UInt8(ascii: "(") {
                result.append(UInt8(ascii: "("))
                index += 1
                nested.append((UInt8(ascii: ")"), open))
                open = nil
            } else if byte == UInt8(ascii: "("), open == nil, !nested.isEmpty {
                nested.append((UInt8(ascii: ")"), nil))
            } else if open == nil, let last = nested.last, last.close == byte {
                open = last.around
                nested.removeLast()
            } else if byte == UInt8(ascii: "`") {
                nested.append((byte, open))
                open = nil
            } else if byte == UInt8(ascii: "\""), open == nil, opensCommandString(input[..<(index - 1)]) {
                nested.append((byte, nil))
            } else if open == byte {
                open = nil
            } else if open == nil, quotes.contains(byte) {
                open = byte
            }
        }
        return String(decoding: result, as: UTF8.self)
    }

    /// Whether a double quote after `before` holds a command line for another
    /// shell, which needs the value's quotes as they are: `bash -lc "…"`,
    /// `script -qec "…"`, `nix-shell --run "…"`, `eval "…"` or latexmk's `-pdflatex="…"`. Ported from `opens_command_string`
    /// in `Linux/crates/pitex-shell/src/model.rs`.
    private static func opensCommandString(_ before: ArraySlice<UInt8>) -> Bool {
        let text = String(decoding: before, as: UTF8.self).lowercased()
        let words = text.split(whereSeparator: \.isWhitespace)
        guard let last = words.last else { return false }
        if text.hasSuffix("latex=") { return last.hasPrefix("-") }
        guard text.last?.isWhitespace == true else { return false }
        if ["eval", "--run", "--command"].contains(last) { return true }
        let isFlag = last.hasPrefix("-") && last.hasSuffix("c") && last.utf8.count <= 5
            && last.dropFirst().utf8.allSatisfy { (UInt8(ascii: "a")...UInt8(ascii: "z")).contains($0) }
        return isFlag && words.dropLast().contains { word in
            ["sh", "bash", "dash", "zsh", "ksh", "fish", "script", "su"].contains(word.split(separator: "/").last ?? "")
        }
    }
}
