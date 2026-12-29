import Foundation

/// What the caret is completing — drives which candidate list the editor
/// shows. Mirrors `completion::CompletionContextKind` in the Rust
/// `language-core` port.
public enum CompletionContextKind: String, Hashable, Codable, Sendable {
    /// A `\command` prefix — candidates come from the built-in command list.
    case command
    /// Inside a `\cite{…}`-style group — candidates are project .bib keys.
    case citation
    /// Inside a `\ref{…}`-style group — candidates are project \label keys.
    case reference
    /// Inside `\begin{…}` or `\end{…}` — candidates are environment names.
    case environment
    /// Inside `\input{…}`-style groups — candidates are project .tex paths
    /// without the extension.
    case input
    /// Inside `\includegraphics{…}` — candidates are project image paths.
    case graphic
    /// Inside `\bibliography{…}` — candidates are .bib paths without the
    /// extension.
    case bibliography
    /// Inside `\addbibresource{…}` — candidates are .bib paths.
    case bibResource = "bibresource"
    /// Inside `\usepackage{…}` / `\RequirePackage{…}`.
    case package
    /// Inside `\documentclass{…}`.
    case documentClass = "documentclass"
}

/// A detected completion context at the caret.
public struct CompletionContext: Hashable, Codable, Sendable {
    public let kind: CompletionContextKind
    /// Text the chosen candidate replaces: for `.command` it includes the
    /// leading `\` (`\alp`), for group contexts it is the key fragment
    /// after `{` or the last `,` (`kn` in `\cite{a,kn`).
    public let prefix: String
    /// UTF-16 offset where `prefix` starts — the replacement range is
    /// `prefixUTF16Offset .. caretUTF16Offset`.
    public let prefixUTF16Offset: Int

    public init(kind: CompletionContextKind, prefix: String, prefixUTF16Offset: Int) {
        self.kind = kind
        self.prefix = prefix
        self.prefixUTF16Offset = prefixUTF16Offset
    }
}

/// Shared caret-context detection for command/citation/reference
/// completion — the same scan the Rust `CompletionContextDetector` runs so
/// both platforms trigger identical popups.
public enum CompletionContextDetector {
    /// Commands whose `{…}` argument holds citation keys. Broader than the
    /// outline parser's cite set so natbib/biblatex styles complete too.
    public static let citationCommands: Set<String> = [
        "cite", "citep", "citet", "citealt", "citealp", "citeauthor",
        "citeyear", "citeyearpar", "citepos", "nocite",
        "Citep", "Citet", "Citealt", "Citealp", "Citeauthor",
        "parencite", "Parencite", "textcite", "Textcite", "footcite",
        "autocite", "smartcite", "supercite",
        "Cite", "Autocite", "Smartcite", "fullcite", "footfullcite", "footcitetext",
        "citetitle", "citeurl", "citedate",
        "cites", "parencites", "textcites", "autocites", "footcites",
    ]

    /// Commands whose `{…}` argument holds a \label key.
    public static let referenceCommands: Set<String> = [
        "ref", "pageref", "autoref", "autopageref", "eqref", "nameref", "Nameref", "titleref",
        "subref", "subpageref", "fullref",
        "cref", "Cref", "cpageref", "Cpageref", "labelcref", "labelcpageref",
        "namecref", "nameCref", "lcnamecref", "namecrefs", "nameCrefs", "lcnamecrefs",
        "vref", "Vref", "vpageref", "Vpageref", "reftextfaraway",
        "zcref", "zcpageref", "zref", "zpageref",
        "fref", "Fref", "tref", "Tref", "pref", "Pref",
    ]

    /// Reference commands that take two `{…}` label arguments (`\crefrange{a}{b}`).
    public static let referenceRangeCommands: Set<String> = [
        "crefrange", "Crefrange", "cpagerefrange", "Cpagerefrange",
        "vrefrange", "Vrefrange", "vpagerefrange", "Vpagerefrange",
        "labelcrefrange", "labelcpagerefrange", "zcrefrange", "zcpagerefrange",
    ]

    /// Commands whose `{…}` argument names an environment.
    public static let environmentCommands: Set<String> = ["begin", "end"]

    /// Commands whose `{…}` argument names a file, package or class, and
    /// whether the argument is a comma list.
    public static let argumentCommands: [String: (kind: CompletionContextKind, list: Bool)] = [
        "input": (.input, false), "include": (.input, false), "subfile": (.input, false),
        "includeonly": (.input, true), "includegraphics": (.graphic, false),
        "bibliography": (.bibliography, true), "addbibresource": (.bibResource, false),
        "usepackage": (.package, true), "RequirePackage": (.package, true),
        "documentclass": (.documentClass, false),
    ]

    /// After an environment name is accepted in `\begin{name|`, the text
    /// that closes the group and the environment: `}`, an empty body line
    /// at the current indent, and `\end{name}`. Returns the UTF-16 range to
    /// replace (empty, at the caret), the insertion and the caret's new
    /// offset. Nil outside `\begin{…}`, when the group is already closed
    /// (renaming an existing environment keeps its own `\end`), or when the
    /// rest of the line holds anything but whitespace and pair closers
    /// (`\]`, `\)`, `$`, `)`, `]`).
    public static func environmentClosure(
        in source: String,
        caretUTF16Offset: Int
    ) -> (range: NSRange, text: String, caretUTF16Offset: Int)? {
        let units = source as NSString
        let caret = min(max(caretUTF16Offset, 0), units.length)
        guard let context = context(in: source, caretUTF16Offset: caret),
              context.kind == .environment, !context.prefix.isEmpty,
              commandName(before: context.prefixUTF16Offset - 1, units: units) == "begin" else { return nil }
        // Blanks and the closers auto-pairing leaves after the caret (`\[‸\]`) may follow.
        var rest = caret
        while rest < units.length {
            let unit = units.character(at: rest)
            if unit == 92, rest + 1 < units.length, [93, 41].contains(units.character(at: rest + 1)) {
                rest += 2
            } else if [32, 9, 36, 41, 93].contains(unit) {
                rest += 1
            } else {
                break
            }
        }
        guard rest == units.length || units.character(at: rest) == 10 || units.character(at: rest) == 13 else { return nil }
        var lineStart = context.prefixUTF16Offset
        while lineStart > 0, units.character(at: lineStart - 1) != 10, units.character(at: lineStart - 1) != 13 { lineStart -= 1 }
        var indentEnd = lineStart
        while indentEnd < units.length, units.character(at: indentEnd) == 32 || units.character(at: indentEnd) == 9 { indentEnd += 1 }
        let indent = units.substring(with: NSRange(location: lineStart, length: indentEnd - lineStart))
        let lineBreak = TeXSourceScan.lineBreak(in: source)
        let head = "}" + lineBreak + indent
        let text = head + lineBreak + indent + "\\end{" + context.prefix + "}"
        return (NSRange(location: caret, length: 0), text, caret + (head as NSString).length)
    }

    /// Detects the completion context at `caretUTF16Offset` in `source`.
    /// Returns nil in plain text, inside unrecognised `\cmd{…}` groups, and
    /// after an escaped `\\`. Only looks backwards from the caret, so an
    /// unclosed `\cite{` group still completes.
    public static func context(in source: String, caretUTF16Offset: Int) -> CompletionContext? {
        let units = source as NSString
        let caret = min(max(caretUTF16Offset, 0), units.length)

        // ── group contexts: `\cite{a,pre|` / `\ref{pre|` ──
        // The current key fragment is a run of key characters ending at the
        // caret; the group opener is the nearest `{` reachable over earlier
        // key characters, commas and whitespace.
        var index = caret
        while index > 0, isKeyChar(units.character(at: index - 1)) { index -= 1 }
        let prefixStart = index
        var scan = index
        while scan > 0,
              isKeyChar(units.character(at: scan - 1)) || units.character(at: scan - 1) == 44 || isWhitespace(units.character(at: scan - 1)) {
            scan -= 1
        }
        if scan > 0, units.character(at: scan - 1) == 123, precedingBackslashes(before: scan - 1, units: units).isMultiple(of: 2) {
            if let command = commandName(before: scan - 1, units: units) {
                let kind: CompletionContextKind? =
                    citationCommands.contains(command) ? .citation :
                    referenceCommands.contains(command) ? .reference :
                    environmentCommands.contains(command) && scan == prefixStart ? .environment :
                    argumentCommands[command].flatMap { $0.list || scan == prefixStart ? $0.kind : nil }
                if let kind {
                    let prefix = units.substring(with: NSRange(location: prefixStart, length: caret - prefixStart))
                    return CompletionContext(kind: kind, prefix: prefix, prefixUTF16Offset: prefixStart)
                }
            }
        }

        // ── command context: `\pre|` ──
        index = caret
        while index > 0, isLetter(units.character(at: index - 1)) { index -= 1 }
        if !precedingBackslashes(before: index, units: units).isMultiple(of: 2) {
            let prefix = units.substring(with: NSRange(location: index - 1, length: caret - index + 1))
            return CompletionContext(kind: .command, prefix: prefix, prefixUTF16Offset: index - 1)
        }
        return nil
    }

    /// Where a cited key goes when the caret is inside a citation command,
    /// as a UTF-16 offset: the caret itself in the key group, the end of the
    /// key group when the caret is in an optional argument before it. nil
    /// anywhere else. Unlike `context`, any key text counts (`müller2020`,
    /// a comment line between keys); the search stays within the paragraph.
    public static func citationGroupCaret(in source: String, caretUTF16Offset: Int) -> Int? {
        let units = source as NSString
        let caret = min(max(caretUTF16Offset, 0), units.length)
        func unit(_ index: Int) -> unichar? { index >= 0 && index < units.length ? units.character(at: index) : nil }
        // The nearest `{` or `[` before the caret that nothing closes.
        var open = caret
        var closed = 0
        search: while true {
            open -= 1
            guard let current = unit(open) else { return nil }
            let escaped = unit(open - 1) == 92
            switch current {
            // A `where` clause guards only the pattern it follows.
            case 125 where !escaped: closed += 1
            case 123 where !escaped && closed > 0: closed -= 1
            case 123 where !escaped, 91 where !escaped && closed == 0: break search
            case 93 where !escaped && closed == 0: return nil
            case 10 where unit(open - 1) == 10 || (unit(open - 1) == 13 && unit(open - 2) == 10): return nil
            default: break
            }
        }
        guard let command = commandName(before: open, units: units), citationCommands.contains(command) else { return nil }
        var target = caret
        if unit(open) == 91 {
            // Past this and any further optional argument, to the `}` of the key group.
            // LaTeX closes `[…]` at the first `]` outside `{…}` groups (nested `[` does not nest).
            func commentEnd(_ start: Int) -> Int {
                var i = start
                while let u = unit(i), u != 10, u != 13 { i += 1 }
                return i
            }
            func next(_ wanted: unichar, from start: Int) -> Int? {
                var i = start
                var braceDepth = 0
                while i < units.length {
                    let u = units.character(at: i)
                    if u == 92 {
                        i += 2
                        continue
                    }
                    if u == 37 {
                        i = commentEnd(i)
                        continue
                    }
                    if u == 123 { braceDepth += 1 }
                    else if u == 125, braceDepth > 0 { braceDepth -= 1 }
                    else if u == wanted, braceDepth == 0 { return i }
                    i += 1
                }
                return nil
            }
            while true {
                guard let bracket = next(93, from: target) else { return nil }
                target = bracket + 1
                while let u = unit(target), isWhitespace(u) || u == 37 { target = u == 37 ? commentEnd(target) : target + 1 }
                if unit(target) == 91 {
                    target += 1
                    continue
                }
                guard unit(target) == 123 else { return nil }
                break
            }
            guard let close = next(125, from: target + 1) else { return nil }
            target = close
        }
        return target
    }

    /// Command name ending just before `brace` (the `{` index), skipping
    /// trailing whitespace, `*`, and `[…]` optional args. Returns nil when
    /// the text before the brace is not a `\name` sequence.
    private static func commandName(before brace: Int, units: NSString) -> String? {
        var index = blanksStart(before: brace, units: units)
        while index > 0 {
            if units.character(at: index - 1) == 93 {
                // `]` — walk back over the balanced `[…]` optional arg.
                var depth = 1
                var cursor = index - 1
                while cursor > 0 {
                    cursor -= 1
                    if units.character(at: cursor) == 93 { depth += 1 } else if units.character(at: cursor) == 91 {
                        depth -= 1
                        if depth == 0 { break }
                    }
                }
                guard depth == 0 else { break }
                index = blanksStart(before: cursor, units: units)
                continue
            }
            if units.character(at: index - 1) == 42 {
                index -= 1
                while index > 0, isWhitespace(units.character(at: index - 1)) { index -= 1 }
                continue
            }
            break
        }
        let nameEnd = index
        while index > 0, isLetter(units.character(at: index - 1)) { index -= 1 }
        guard index < nameEnd, !precedingBackslashes(before: index, units: units).isMultiple(of: 2) else { return nil }
        return units.substring(with: NSRange(location: index, length: nameEnd - index))
    }

    private static func precedingBackslashes(before index: Int, units: NSString) -> Int {
        var count = 0
        while index - count > 0, units.character(at: index - count - 1) == 92 { count += 1 }
        return count
    }

    /// Where the blanks, and the comments that end the lines among them, before `index` start.
    private static func blanksStart(before index: Int, units: NSString) -> Int {
        var index = index
        while index > 0, isWhitespace(units.character(at: index - 1)) {
            index -= 1
            guard units.character(at: index) == 10 || units.character(at: index) == 13 else { continue }
            var lineStart = index
            while lineStart > 0, units.character(at: lineStart - 1) != 10, units.character(at: lineStart - 1) != 13 { lineStart -= 1 }
            let line = units.substring(with: NSRange(location: lineStart, length: index - lineStart))
            index = lineStart + TeXSourceScan.commentStart(Array(line.utf16), from: 0)
        }
        return index
    }

    /// Letters, digits and the punctuation a BibTeX/label key or an
    /// environment name (`align*`) may contain.
    private static func isKeyChar(_ unit: UInt16) -> Bool {
        isLetter(unit) || unit == 42
            || (unit >= 48 && unit <= 57)
            || unit == 58 || unit == 95 || unit == 45 || unit == 46 || unit == 47
    }

    private static func isLetter(_ unit: UInt16) -> Bool {
        (unit >= 65 && unit <= 90) || (unit >= 97 && unit <= 122)
    }

    private static func isWhitespace(_ unit: UInt16) -> Bool {
        unit == 32 || unit == 9 || unit == 10 || unit == 13
    }
}

extension LanguageIndex {
    /// Project-wide candidates for a detected context: command contexts
    /// filter the built-in command list; citation/reference contexts filter
    /// the supplied project key sets (every project .bib key / \label), a
    /// citation also by its `bibliography` entry's words after the key
    /// matches, with `completionDetail` / `labelDetails` as details; file
    /// contexts filter `projectFiles`, '/'-separated paths relative to the
    /// build root's directory. Deterministically ordered like
    /// `ProjectLanguageIndex.completions`.
    public static func completions(
        for context: CompletionContext,
        labels: Set<String>,
        citationKeys: Set<String>,
        vocabulary: CompletionVocabulary = CompletionVocabulary(),
        projectFiles: [String] = [],
        bibliography: [BibTeXEntry] = [],
        labelDetails: [String: String] = [:]
    ) -> [LanguageCompletion] {
        switch context.kind {
        case .command:
            return commandCompletions(prefix: context.prefix, vocabulary: vocabulary)
        case .environment:
            return CommandCatalogue.environments(for: vocabulary)
                .filter { $0.hasPrefix(context.prefix) }
                .sorted()
                .map { LanguageCompletion(text: $0, kind: .environment) }
        case .citation:
            let entries = Dictionary(bibliography.map { ($0.key, $0) }, uniquingKeysWith: { first, _ in first })
            let byKey = citationKeys.filter { $0.hasPrefix(context.prefix) }.sorted()
            let byEntry = context.prefix.isEmpty ? [] : citationKeys
                .filter { !$0.hasPrefix(context.prefix) && entries[$0]?.matches(context.prefix) == true }
                .sorted()
            return (byKey + byEntry).map {
                LanguageCompletion(text: $0, kind: .citation, detail: entries[$0]?.completionDetail)
            }
        case .reference:
            return labels
                .filter { $0.hasPrefix(context.prefix) }
                .sorted()
                .map { LanguageCompletion(text: $0, kind: .label, detail: labelDetails[$0]) }
        case .input:
            return fileCompletions(prefix: context.prefix, files: projectFiles, extensions: ["tex"], stripExtension: true)
        case .graphic:
            return fileCompletions(
                prefix: context.prefix, files: projectFiles,
                extensions: ["png", "jpg", "jpeg", "pdf", "eps"], stripExtension: false
            )
        case .bibliography:
            return fileCompletions(prefix: context.prefix, files: projectFiles, extensions: ["bib"], stripExtension: true)
        case .bibResource:
            return fileCompletions(prefix: context.prefix, files: projectFiles, extensions: ["bib"], stripExtension: false)
        case .package:
            return nameCompletions(prefix: context.prefix, names: CommandCatalogue.packageNames())
        case .documentClass:
            return nameCompletions(prefix: context.prefix, names: CommandCatalogue.classNames())
        }
    }

    private static func fileCompletions(
        prefix: String,
        files: [String],
        extensions: Set<String>,
        stripExtension: Bool
    ) -> [LanguageCompletion] {
        Set(files.compactMap { path -> String? in
            // TeX appends a lowercase .tex/.bib to a stripped name; graphicx
            // also declares the uppercase image extensions.
            guard let dot = path.lastIndex(of: ".") else { return nil }
            let suffix = String(path[path.index(after: dot)...])
            guard extensions.contains(stripExtension ? suffix : suffix.lowercased()) else { return nil }
            return stripExtension ? String(path[..<dot]) : path
        })
        .filter { $0.hasPrefix(prefix) }
        .sorted()
        .map { LanguageCompletion(text: $0, kind: .file) }
    }

    private static func nameCompletions(prefix: String, names: Set<String>) -> [LanguageCompletion] {
        names.filter { $0.hasPrefix(prefix) }.sorted().map { LanguageCompletion(text: $0, kind: .package) }
    }
}

extension BibTeXEntry {
    /// `Family` or `Family et al.` for a BibTeX author list: names are split
    /// at ` and `, the family is what precedes a comma or else the last word,
    /// a tie (`D.~E.~Knuth`) separates words like a space while `\~n` is an
    /// accent, and a brace group is one word (`{World Health Organization}`).
    static func authorShort(_ authors: String) -> String? {
        // The first name's words, and where its comma fell.
        var words: [String] = []
        var word = ""
        var comma: Int?
        var depth = 0
        var previous: Character = " "
        var braced = false
        var more = false
        scan: for character in authors + " " {
            let escaped = previous == "\\"
            previous = character
            switch character {
            case "{" where !escaped:
                depth += 1
                braced = true
            case "}" where !escaped:
                depth = max(depth - 1, 0)
            case "," where depth == 0:
                if !word.isEmpty { words.append(word); word = "" }
                if comma == nil { comma = words.count }
                braced = false
            case _ where depth == 0 && (character.isWhitespace || (character == "~" && !escaped)):
                if word == "and", !braced {
                    more = true
                    break scan
                }
                if !word.isEmpty { words.append(word); word = "" }
                braced = false
            default:
                word.append(character)
            }
        }
        // A brace group may wrap across lines in the .bib file.
        let family = (comma.map { words[..<$0].joined(separator: " ") } ?? words.last ?? "")
            .split(whereSeparator: \.isWhitespace).joined(separator: " ")
        return family.isEmpty ? nil : family + (more ? " et al." : "")
    }
}

extension BibTeXEntry {
    /// `<title> — <authors> (<year>)` from the pieces present, where authors
    /// is the first author's family name plus " et al." when there are more,
    /// cut at 80 characters.
    public var completionDetail: String? {
        let authors = authorShort ?? author.flatMap(Self.authorShort)
        let year = self.year.flatMap { $0.isEmpty ? nil : "(\($0))" }
        let byline = [authors, year].compactMap { $0 }.joined(separator: " ")
        let title = self.title?.filter { $0 != "{" && $0 != "}" } ?? ""
        let detail = [title, byline].filter { !$0.isEmpty }.joined(separator: " — ")
        guard !detail.isEmpty else { return nil }
        return detail.count > 80 ? String(detail.prefix(80)) + "…" : detail
    }
}
