import Foundation

/// A reference the user can add by identifier. Mirrors
/// `bibliography_import::ReferenceIdentifier` in the Rust `language-core`.
public enum ReferenceIdentifier: Hashable, Sendable {
    case doi(String)
    /// The arXiv id without its `vN` version suffix.
    case arxiv(String)
    /// The ISBN-10 or ISBN-13 digits, `X` uppercase.
    case isbn(String)

    /// A DOI (bare, `doi:` or a doi.org URL), an arXiv id (bare, `arXiv:`
    /// or an arxiv.org abs/pdf URL, new or old style) or an ISBN with a
    /// valid checksum; nil for anything else.
    public static func parse(_ input: String) -> ReferenceIdentifier? {
        let text = input.trimmingCharacters(in: .whitespacesAndNewlines)
        if let doi = capture(#"^(?:doi:|https?://(?:dx\.)?doi\.org/)?(10\.\d{4,9}/\S+)$"#, in: text) {
            return .doi(doi)
        }
        var arxiv = text
        if let prefix = arxiv.range(of: #"^https?://arxiv\.org/(abs|pdf)/"#, options: .regularExpression) {
            arxiv.removeSubrange(prefix)
            if arxiv.hasSuffix(".pdf") { arxiv.removeLast(4) }
        } else if let prefix = arxiv.range(of: "arXiv:", options: [.anchored, .caseInsensitive]) {
            arxiv.removeSubrange(prefix)
        }
        if let id = capture(#"^(\d{4}\.\d{4,5}|[a-z-]+(?:\.[A-Z]{2})?/\d{7})(?:v\d+)?$"#, in: arxiv) {
            return .arxiv(id)
        }
        var isbn = text
        if let prefix = isbn.range(of: #"^ISBN(-1[03])?:?"#, options: .regularExpression) { isbn.removeSubrange(prefix) }
        isbn = isbn.filter { $0 != " " && $0 != "-" }.uppercased()
        return isValidISBN(isbn) ? .isbn(isbn) : nil
    }

    /// The DOI the lookup resolves (arXiv ids through DataCite); nil for ISBNs.
    public var doi: String? {
        switch self {
        case .doi(let doi): doi
        case .arxiv(let id): "10.48550/arXiv." + id
        case .isbn: nil
        }
    }

    /// The URL that returns this reference's BibTeX (doi.org) or Open
    /// Library record, and the `Accept` header to send.
    public func request() -> (url: String, accept: String) {
        if case .isbn(let isbn) = self {
            return ("https://openlibrary.org/api/books?bibkeys=ISBN:\(isbn)&format=json&jscmd=data", "application/json")
        }
        return ("https://doi.org/" + (doi ?? ""), "application/x-bibtex")
    }

    private static func capture(_ pattern: String, in text: String) -> String? {
        guard let regex = try? NSRegularExpression(pattern: pattern),
              let match = regex.firstMatch(in: text, range: NSRange(text.startIndex..., in: text)),
              let range = Range(match.range(at: 1), in: text) else { return nil }
        return String(text[range])
    }

    private static func isValidISBN(_ isbn: String) -> Bool {
        let digits = isbn.map { $0 == "X" ? 10 : $0.isASCII ? $0.wholeNumberValue ?? -1 : -1 }
        switch digits.count {
        case 10:
            guard digits.dropLast().allSatisfy({ (0...9).contains($0) }), digits[9] >= 0 else { return false }
            return digits.enumerated().reduce(0) { $0 + (10 - $1.offset) * $1.element } % 11 == 0
        case 13:
            guard digits.allSatisfy({ (0...9).contains($0) }) else { return false }
            return digits.enumerated().reduce(0) { $0 + ($1.offset.isMultiple(of: 2) ? 1 : 3) * $1.element } % 10 == 0
        default:
            return false
        }
    }
}

/// Reference import (DOI, arXiv, ISBN, Zotero Better BibTeX) and
/// cite-command-aware insertion. Port of `bibliography_import.rs` in the
/// Rust `language-core` — keep both aligned.
public enum BibliographyImport {
    public static let zoteroProbeURL = "http://127.0.0.1:23119/better-bibtex/cayw?probe=true"
    public static let zoteroPickURL = "http://127.0.0.1:23119/better-bibtex/cayw?format=translate&translator=bibtex&minimize=true"

    /// The entry to append for a fetched reference, re-keyed
    /// `<family><year><titleword>` and kept clear of `existingKeys`; nil
    /// when the response holds no entry or record.
    public static func importedEntry(
        response: String, for id: ReferenceIdentifier, existingKeys: Set<String>
    ) -> (key: String, bibtex: String)? {
        let entry: (type: String, fields: [(name: String, value: String)])?
        if case .isbn(let isbn) = id {
            entry = openLibraryBook(response, isbn: isbn)
        } else {
            entry = bibTeXEntry(decodingEntities(response))
        }
        guard let entry else { return nil }
        func field(_ name: String) -> String? { entry.fields.first { $0.name == name }.map { plain($0.value) } }
        let key = uniqueKey(author: field("author"), year: field("year"), title: field("title"), existingKeys: existingKeys)
        let body = entry.fields.map { "\n  \($0.name) = \($0.value)" }.joined(separator: ",")
        return (key, "@\(entry.type){\(key),\(body)\n}")
    }

    /// The keys of every entry in a Better BibTeX pick, in order, and the
    /// source text of the entries whose key is not in `existingKeys`.
    public static func zoteroEntries(bibtex: String, existingKeys: Set<String>) -> (keys: [String], newEntries: [String]) {
        let bytes = Array(bibtex.utf8)
        let entries = LanguageIndex.bibliographyEntries(in: bibtex)
        let newEntries = entries.filter { !existingKeys.contains($0.key) }.map { entryText(bytes, $0) }
        return (entries.map(\.key), newEntries)
    }

    /// The key of the first entry in `bib` whose `doi` field is `doi`,
    /// ignoring case — importing a reference already there just cites it.
    public static func keyForDOI(bib: String, doi: String) -> String? {
        let bytes = Array(bib.utf8)
        return LanguageIndex.bibliographyEntries(in: bib).first { entry in
            bibTeXEntry(entryText(bytes, entry))?.fields.contains {
                $0.name == "doi" && plain($0.value).lowercased() == doi.lowercased()
            } == true
        }?.key
    }

    /// `bib` with `entries` appended, one blank line between entries.
    public static func appending(_ entries: [String], to bib: String) -> String {
        let separator = bib.isEmpty ? "" : bib.hasSuffix("\n") ? "\n" : "\n\n"
        return bib + separator + entries.joined(separator: "\n\n") + "\n"
    }

    /// The edit that cites `keys` at the caret: inside a `\cite{…}`-style
    /// group the keys go in at the caret, never deleting typed text (commas
    /// added as needed), so a citation never nests; elsewhere a new `\autocite`
    /// (biblatex), `\citep` (natbib) or `\cite` is inserted.
    public static func citationInsertion(
        source: String, caretUTF16Offset: Int, keys: [String], packages: Set<String>
    ) -> (range: NSRange, text: String) {
        let units = source as NSString
        let caret = min(max(caretUTF16Offset, 0), units.length)
        var seen = Set<String>()
        let unique = keys.filter { seen.insert($0).inserted }
        guard let context = CompletionContextDetector.context(in: source, caretUTF16Offset: caret),
              context.kind == .citation else {
            let joined = unique.joined(separator: ",")
            let command = packages.contains("biblatex") ? "autocite" : packages.contains("natbib") ? "citep" : "cite"
            return (NSRange(location: caret, length: 0), "\\\(command){\(joined)}")
        }
        // Keys already in the group (from its `{` to its `}`) are not cited twice.
        var open = caret
        while open > 0, units.character(at: open - 1) != 123 { open -= 1 }
        var close = caret
        while close < units.length, units.character(at: close) != 125 { close += 1 }
        let present = Set(units.substring(with: NSRange(location: open, length: close - open))
            .split(separator: ",", omittingEmptySubsequences: false)
            .map { $0.trimmingCharacters(in: .whitespacesAndNewlines) })
        let fresh = unique.filter { !present.contains($0) }
        guard !fresh.isEmpty else { return (NSRange(location: caret, length: 0), "") }
        let joined = fresh.joined(separator: ",")
        func isSpace(_ unit: unichar) -> Bool { unit == 32 || unit == 9 || unit == 10 || unit == 13 }
        var before = caret
        while before > 0, isSpace(units.character(at: before - 1)) { before -= 1 }
        var after = caret
        while after < units.length, isSpace(units.character(at: after)) { after += 1 }
        let lead = before > 0 && ![123, 44].contains(units.character(at: before - 1)) ? "," : ""
        let trail = after < units.length && ![125, 44].contains(units.character(at: after)) ? "," : ""
        return (NSRange(location: caret, length: 0), lead + joined + trail)
    }

    // MARK: - Parsing

    /// HTML entities Crossref emits, decoded once (`&amp;` last), then every
    /// bare `&` escaped for TeX.
    private static func decodingEntities(_ text: String) -> String {
        var decoded = text
        for (entity, character) in [("&lt;", "<"), ("&gt;", ">"), ("&quot;", "\""), ("&#39;", "'"), ("&amp;", "&")] {
            decoded = decoded.replacingOccurrences(of: entity, with: character)
        }
        var result = ""
        var previous: Character?
        for character in decoded {
            if character == "&", previous != "\\" { result.append("\\") }
            result.append(character)
            previous = character
        }
        return result
    }

    /// The type and non-empty `name = value` fields of the first
    /// `@type{key, …}` entry; values keep their delimiters.
    private static func bibTeXEntry(_ text: String) -> (type: String, fields: [(name: String, value: String)])? {
        let scalars = Array(text.unicodeScalars)
        guard var index = scalars.firstIndex(of: "@") else { return nil }
        index += 1
        let typeStart = index
        while index < scalars.count, scalars[index].properties.isAlphabetic, scalars[index].isASCII { index += 1 }
        let type = string(scalars[typeStart..<index]).lowercased()
        while index < scalars.count, scalars[index].properties.isWhitespace { index += 1 }
        guard !type.isEmpty, index < scalars.count, scalars[index] == "{",
              let comma = scalars[index...].firstIndex(where: { $0 == "," || $0 == "}" }), scalars[comma] == "," else { return nil }
        var segments: [ArraySlice<Unicode.Scalar>] = []
        var depth = 0
        var quoted = false
        var start = comma + 1
        index = start
        scan: while index < scalars.count {
            switch scalars[index] {
            case "\\": index += 1
            case "\"" where depth == 0: quoted.toggle()
            case "{" where !quoted: depth += 1
            case "}" where !quoted:
                if depth == 0 { break scan }
                depth -= 1
            case "," where depth == 0 && !quoted:
                segments.append(scalars[start..<index])
                start = index + 1
            default: break
            }
            index += 1
        }
        segments.append(scalars[start..<min(index, scalars.count)])
        let fields = segments.compactMap { segment -> (name: String, value: String)? in
            guard let equals = segment.firstIndex(of: "=") else { return nil }
            let name = string(segment[..<equals]).trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
            let value = string(segment[(equals + 1)...]).trimmingCharacters(in: .whitespacesAndNewlines)
            let inner = (value.hasPrefix("{") && value.hasSuffix("}")) || (value.hasPrefix("\"") && value.hasSuffix("\""))
                ? String(value.dropFirst().dropLast()) : value
            guard !name.isEmpty, !inner.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { return nil }
            return (name, value)
        }
        return (type, fields)
    }

    /// An Open Library `jscmd=data` record as `@book` fields, values braced
    /// and TeX-escaped; nil when the record for `isbn` is missing.
    private static func openLibraryBook(_ response: String, isbn: String) -> (type: String, fields: [(name: String, value: String)])? {
        guard let json = try? JSONSerialization.jsonObject(with: Data(response.utf8)) as? [String: Any],
              let record = json["ISBN:" + isbn] as? [String: Any] else { return nil }
        let authors = (record["authors"] as? [[String: Any]] ?? []).compactMap { $0["name"] as? String }
        let year = (record["publish_date"] as? String).flatMap { date in
            date.range(of: #"\d{4}"#, options: .regularExpression).map { String(date[$0]) }
        }
        let values: [(String, String?)] = [
            ("title", record["title"] as? String),
            ("author", authors.isEmpty ? nil : authors.joined(separator: " and ")),
            ("publisher", (record["publishers"] as? [[String: Any]])?.first?["name"] as? String),
            ("year", year),
            ("isbn", isbn),
        ]
        let fields = values.compactMap { name, value -> (name: String, value: String)? in
            guard let value, !value.isEmpty else { return nil }
            return (name, "{" + value.reduce(into: "") { escaped, character in
                if "&%$#_".contains(character) { escaped.append("\\") }
                escaped.append(character)
            } + "}")
        }
        return ("book", fields)
    }

    // MARK: - Keys

    private static let titleStopWords: Set<String> = ["a", "an", "the", "on", "of", "in", "for", "and", "to"]

    /// `<family><year><titleword>` (or `ref`), then the first of `a`…`z`,
    /// `2`, `3`, … that makes it unused.
    private static func uniqueKey(author: String?, year: String?, title: String?, existingKeys: Set<String>) -> String {
        var key = ""
        if let first = author?.components(separatedBy: " and ").first {
            key += asciiLetters(first.firstIndex(of: ",").map { first[..<$0] }
                ?? first.split(whereSeparator: \.isWhitespace).last ?? "")
        }
        key += (year ?? "").filter { $0.isASCII && $0.isNumber }
        key += title?.split(whereSeparator: \.isWhitespace).lazy.map(asciiLetters)
            .first { !$0.isEmpty && !titleStopWords.contains($0) } ?? ""
        if key.isEmpty { key = "ref" }
        guard existingKeys.contains(key) else { return key }
        if let letter = "abcdefghijklmnopqrstuvwxyz".first(where: { !existingKeys.contains(key + String($0)) }) {
            return key + String(letter)
        }
        var number = 2
        while existingKeys.contains(key + String(number)) { number += 1 }
        return key + String(number)
    }

    /// Lowercase ASCII letters of `text` with diacritics folded (`Ö` → `o`).
    private static func asciiLetters<S: StringProtocol>(_ text: S) -> String {
        String(String.UnicodeScalarView(String(text).decomposedStringWithCanonicalMapping.unicodeScalars.filter {
            $0.isASCII && $0.properties.isAlphabetic
        })).lowercased()
    }

    /// A field value without its braces and quotes.
    private static func plain(_ value: String) -> String {
        value.filter { $0 != "{" && $0 != "}" && $0 != "\"" }
    }

    private static func entryText(_ bytes: [UInt8], _ entry: BibTeXEntry) -> String {
        String(decoding: bytes[entry.range.utf8Offset..<entry.range.utf8Offset + entry.range.utf8Length], as: UTF8.self)
    }

    private static func string(_ scalars: ArraySlice<Unicode.Scalar>) -> String {
        String(String.UnicodeScalarView(scalars))
    }
}
