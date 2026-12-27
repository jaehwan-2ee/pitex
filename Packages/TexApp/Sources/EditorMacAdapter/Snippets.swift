import EditorFeature
import Foundation
import LanguageCore

/// Tab after `trigger` replaces it with `body`.
public struct Snippet: Equatable, Sendable {
    public var trigger: String
    public var body: String

    public init(trigger: String, body: String) {
        self.trigger = trigger
        self.body = body
    }
}

/// One problem in the library text, at a 1-based line.
public struct SnippetLibraryError: Equatable, Sendable {
    public enum Kind: Sendable {
        case missingTrigger, invalidTrigger, duplicateTrigger, unterminated, strayText
    }

    public var line: Int
    public var kind: Kind
}

/// The user snippet library: `snippet <trigger>` … `endsnippet` blocks in
/// one text preference shared with the GTK app.
public enum SnippetLibrary {
    public static let preferenceKey = "pitex.pref.editor.snippets"

    public static let defaultText = """
    snippet frac
    \\frac{$1}{$2}$0
    endsnippet

    snippet eq
    \\begin{equation}
    \t$1
    \t\\label{eq:$2}
    \\end{equation}
    $0
    endsnippet

    snippet fig
    \\begin{figure}[${1:htbp}]
    \t\\centering
    \t\\includegraphics[width=${2:0.8}\\linewidth]{$3}
    \t\\caption{$4}
    \t\\label{fig:$5}
    \\end{figure}
    $0
    endsnippet

    snippet tab
    \\begin{table}[${1:htbp}]
    \t\\centering
    \t\\begin{tabular}{${2:ll}}
    \t\t$3
    \t\\end{tabular}
    \t\\caption{$4}
    \t\\label{tab:$5}
    \\end{table}
    $0
    endsnippet

    snippet itemize
    \\begin{itemize}
    \t\\item $1
    \\end{itemize}
    $0
    endsnippet

    snippet enum
    \\begin{enumerate}
    \t\\item $1
    \\end{enumerate}
    $0
    endsnippet

    snippet frame
    \\begin{frame}{${1:Title}}
    \t$2
    \\end{frame}
    $0
    endsnippet

    snippet sec
    \\section{$1}
    $0
    endsnippet

    """

    /// Blank lines and `#` comments between blocks are skipped. A bad block
    /// is reported and dropped; the blocks around it still load.
    public static func parse(_ text: String) -> (snippets: [Snippet], errors: [SnippetLibraryError]) {
        let lines = LineBlock.lines(text).map { String($0.body) }
        var snippets: [Snippet] = []
        var errors: [SnippetLibraryError] = []
        var index = 0
        while index < lines.count {
            let line = lines[index]
            let header = index + 1
            index += 1
            let trimmed = line.trimmingCharacters(in: .whitespaces)
            if trimmed.isEmpty || trimmed.hasPrefix("#") { continue }
            guard line == "snippet" || line.hasPrefix("snippet ") else {
                errors.append(SnippetLibraryError(line: header, kind: .strayText))
                continue
            }
            guard let end = lines[index...].firstIndex(where: { $0.trimmingCharacters(in: .whitespaces) == "endsnippet" }) else {
                errors.append(SnippetLibraryError(line: header, kind: .unterminated))
                break
            }
            let body = lines[index..<end].joined(separator: "\n")
            index = end + 1
            let trigger = line.dropFirst("snippet".count).trimmingCharacters(in: .whitespaces)
            if trigger.isEmpty {
                errors.append(SnippetLibraryError(line: header, kind: .missingTrigger))
            } else if !trigger.unicodeScalars.allSatisfy({ $0.isASCII && CharacterSet.alphanumerics.contains($0) }) {
                errors.append(SnippetLibraryError(line: header, kind: .invalidTrigger))
            } else if snippets.contains(where: { $0.trigger == trigger }) {
                errors.append(SnippetLibraryError(line: header, kind: .duplicateTrigger))
            } else {
                snippets.append(Snippet(trigger: trigger, body: body))
            }
        }
        return (snippets, errors)
    }
}

/// A snippet body with its tab stops resolved: `$1`, `${1}`, `${1:default}`
/// and `$0`. Any other `$` is literal TeX.
public struct SnippetText: Equatable, Sendable {
    public var text: String
    /// UTF-16 ranges in `text` in visit order: 1, 2, … and then 0, which is
    /// the end of `text` when the body has none.
    public var stops: [NSRange]

    /// Every newline becomes `lineBreak` (the document's) followed by
    /// `indent`, so a block keeps the caret line's indentation.
    public static func parse(_ body: String, indent: String, lineBreak: String = "\n") -> SnippetText {
        let units = Array(body.replacingOccurrences(of: "\n", with: lineBreak + indent).utf16)
        var output: [UInt16] = []
        var found: [Int: NSRange] = [:]
        var index = 0
        func isDigit(_ unit: UInt16) -> Bool { (0x30...0x39).contains(unit) }
        func number(at start: Int) -> (value: Int, end: Int)? {
            var end = start
            while end < units.count, isDigit(units[end]) { end += 1 }
            guard end > start, let value = Int(String(decoding: units[start..<end], as: UTF16.self)) else { return nil }
            return (value, end)
        }
        while index < units.count {
            guard units[index] == 0x24 else { // $
                output.append(units[index])
                index += 1
                continue
            }
            var stop: (number: Int, text: ArraySlice<UInt16>, end: Int)?
            if let (value, end) = number(at: index + 1) {
                stop = (value, [], end)
            } else if index + 1 < units.count, units[index + 1] == 0x7B, let (value, end) = number(at: index + 2), end < units.count {
                if units[end] == 0x7D {
                    stop = (value, [], end + 1)
                } else if units[end] == 0x3A { // ${n:default}, braces inside the default balanced
                    var depth = 0
                    var close = end + 1
                    while close < units.count, !(units[close] == 0x7D && depth == 0) {
                        if units[close] == 0x7B { depth += 1 } else if units[close] == 0x7D { depth -= 1 }
                        close += 1
                    }
                    if close < units.count { stop = (value, units[(end + 1)..<close], close + 1) }
                }
            }
            guard let stop else {
                output.append(units[index])
                index += 1
                continue
            }
            if let existing = found[stop.number] {
                if stop.text.isEmpty {
                    output.append(contentsOf: output[existing.location..<(existing.location + existing.length)])
                } else {
                    output.append(contentsOf: stop.text)
                }
            } else {
                found[stop.number] = NSRange(location: output.count, length: stop.text.count)
                output.append(contentsOf: stop.text)
            }
            index = stop.end
        }
        let final = found.removeValue(forKey: 0) ?? NSRange(location: output.count, length: 0)
        let stops = found.keys.sorted().compactMap { found[$0] } + [final]
        return SnippetText(text: String(decoding: output, as: UTF16.self), stops: stops)
    }

    /// Tab at `caret`: the trigger word before it (ASCII letters and
    /// digits, not a `\command`) and the parsed snippet that replaces it,
    /// with stops offset into the document.
    public static func expansion(text: String, caret: Int, snippets: [Snippet]) -> (range: NSRange, text: String, stops: [NSRange])? {
        let nsText = text as NSString
        guard caret > 0, caret <= nsText.length else { return nil }
        var start = caret
        while start > 0, let scalar = Unicode.Scalar(nsText.character(at: start - 1)), scalar.isASCII,
              CharacterSet.alphanumerics.contains(scalar) { start -= 1 }
        guard start < caret else { return nil }
        if start > 0 {
            let prev = nsText.character(at: start - 1)
            if prev == 0x5C { return nil }
            let scalar: Unicode.Scalar?
            if UTF16.isTrailSurrogate(prev), start >= 2 {
                let lead = nsText.character(at: start - 2)
                scalar = UTF16.isLeadSurrogate(lead)
                    ? UTF16.decode(UTF16.EncodedScalar([lead, prev]))
                    : nil
            } else {
                scalar = Unicode.Scalar(prev)
            }
            if let scalar, isLatinLetterOrCombiningMark(scalar) {
                return nil
            }
        }
        let word = nsText.substring(with: NSRange(location: start, length: caret - start))
        guard let snippet = snippets.first(where: { $0.trigger == word }) else { return nil }
        let lineStart = nsText.lineRange(for: NSRange(location: start, length: 0)).location
        let indent = nsText.substring(with: NSRange(location: lineStart, length: start - lineStart))
            .prefix { $0 == " " || $0 == "\t" }
        let parsed = parse(snippet.body, indent: String(indent), lineBreak: TeXSourceScan.lineBreak(in: text))
        return (NSRange(location: start, length: caret - start), parsed.text,
                parsed.stops.map { NSRange(location: $0.location + start, length: $0.length) })
    }

    private static func isLatinLetterOrCombiningMark(_ scalar: Unicode.Scalar) -> Bool {
        switch scalar.properties.generalCategory {
        case .nonspacingMark, .spacingMark, .enclosingMark:
            return true
        default:
            break
        }
        guard scalar.properties.isAlphabetic else { return false }
        let v = scalar.value
        return (0x00C0...0x02AF).contains(v)
            || (0x1D00...0x1DBF).contains(v)
            || (0x1E00...0x1EFF).contains(v)
            || (0x2C60...0x2C7F).contains(v)
            || (0xA720...0xA7FF).contains(v)
            || (0xAB30...0xAB6F).contains(v)
            || (0x10780...0x107BF).contains(v)
            || (0x1DF00...0x1DFFF).contains(v)
    }
}

/// The stops of an expanded snippet while Tab walks them.
public struct SnippetSession: Equatable, Sendable {
    public private(set) var stops: [NSRange]
    public private(set) var index = 0

    public init(stops: [NSRange]) {
        self.stops = stops
    }

    public var current: NSRange { stops[index] }
    /// The last stop is `$0`; selecting it ends the session.
    public var isFinished: Bool { index == stops.count - 1 }

    /// An edit inside the current stop grows or shrinks it and shifts the
    /// stops after it. Any other edit ends the session (false).
    public mutating func noteEdit(_ range: NSRange, replacementLength: Int) -> Bool {
        let stop = current
        guard range.location >= stop.location, NSMaxRange(range) <= NSMaxRange(stop) else { return false }
        let delta = replacementLength - range.length
        stops = stops.enumerated().map { offset, other in
            if offset == index { return NSRange(location: other.location, length: other.length + delta) }
            return other.location >= NSMaxRange(stop) ? NSRange(location: other.location + delta, length: other.length) : other
        }
        return true
    }

    /// Tab (+1) or Shift+Tab (-1): the stop to select next.
    public mutating func move(_ step: Int) -> NSRange {
        index = min(max(index + step, 0), stops.count - 1)
        return current
    }

    /// Whether `selection` is still inside the expanded snippet.
    public func contains(_ selection: NSRange) -> Bool {
        let start = stops.map(\.location).min() ?? 0
        let end = stops.map(NSMaxRange).max() ?? 0
        return selection.location >= start && NSMaxRange(selection) <= end
    }
}

/// Insert → Table… and Insert → Figure… text.
public enum InsertSnippet {
    public static func table(rows: Int, columns: Int, alignment: Character, booktabs: Bool, caption: String, label: String) -> String {
        let row = "\t\t" + String(repeating: "& ", count: max(columns, 1) - 1) + "\\\\"
        var lines = ["\\begin{table}[htbp]", "\t\\centering",
                     "\t\\begin{tabular}{\(String(repeating: alignment, count: max(columns, 1)))}"]
        if booktabs { lines.append("\t\t\\toprule") }
        for number in 0..<max(rows, 1) {
            lines.append(row)
            if booktabs, number == 0, rows > 1 { lines.append("\t\t\\midrule") }
        }
        if booktabs { lines.append("\t\t\\bottomrule") }
        lines.append("\t\\end{tabular}")
        return (lines + captionAndLabel(caption, label) + ["\\end{table}", ""]).joined(separator: "\n")
    }

    private static let unsafeTeXArgumentScalars: Set<Unicode.Scalar> = [
        "%", "#", "{", "}", "\\", "\n", "\r"
    ]

    /// True when `value` contains characters that break or comment out a raw TeX argument.
    public static func containsUnsafeTeXArgumentCharacters(_ value: String) -> Bool {
        value.unicodeScalars.contains { unsafeTeXArgumentScalars.contains($0) }
    }

    private static func stripUnsafeTeXArgumentCharacters(_ value: String) -> String {
        String(value.unicodeScalars.filter { !unsafeTeXArgumentScalars.contains($0) })
    }

    /// `path` is relative to the active document's directory.
    public static func figure(path: String, width: Double, caption: String, label: String, placement: String) -> String {
        var fraction = String(format: "%.2f", width)
        while fraction.hasSuffix("0") { fraction.removeLast() }
        if fraction.hasSuffix(".") { fraction.removeLast() }
        let safePath = stripUnsafeTeXArgumentCharacters(path)
        let safeLabel = stripUnsafeTeXArgumentCharacters(label)
        let safePlacement = stripUnsafeTeXArgumentCharacters(placement)
            .replacingOccurrences(of: "[", with: "")
            .replacingOccurrences(of: "]", with: "")
        let lines = [safePlacement.isEmpty ? "\\begin{figure}" : "\\begin{figure}[\(safePlacement)]", "\t\\centering",
                     "\t\\includegraphics[width=\(fraction)\\linewidth]{\(safePath)}"]
        return (lines + captionAndLabel(caption, safeLabel) + ["\\end{figure}", ""]).joined(separator: "\n")
    }

    /// Whether a `\usepackage` outside a comment loads booktabs.
    public static func loadsBooktabs(_ text: String) -> Bool {
        LineBlock.lines(text).contains { line in
            let code = TeXCode.beforeComment(line.body)
            guard let use = code.range(of: "\\usepackage") else { return false }
            return code[use.upperBound...].contains("booktabs")
        }
    }

    private static func captionAndLabel(_ caption: String, _ label: String) -> [String] {
        (caption.isEmpty ? [] : ["\t\\caption{\(caption)}"]) + (label.isEmpty ? [] : ["\t\\label{\(label)}"])
    }
}
