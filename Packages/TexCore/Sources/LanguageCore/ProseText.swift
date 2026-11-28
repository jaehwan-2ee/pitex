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
    /// letter or digit.
    public static func wordCount(_ source: String) -> Int {
        let bytes = Array(source.utf8)
        return ranges(tokens: DeterministicTeXLexer.tokenize(source), source: source).reduce(0) { count, range in
            let text = String(decoding: bytes[range.utf8Offset..<range.endUTF8Offset], as: UTF8.self)
            return count + text.split(separator: "~").filter { $0.contains { $0.isLetter || $0.isNumber } }.count
        }
    }
}
