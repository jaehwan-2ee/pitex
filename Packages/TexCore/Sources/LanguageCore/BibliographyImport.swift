import Foundation

/// A reference the user can add by identifier. Mirrors
/// `bibliography_import::ReferenceIdentifier` in the Rust `language-core`.
public enum ReferenceIdentifier: Hashable, Sendable {
    case doi(String)
    /// The arXiv id without its `vN` version suffix.
    case arxiv(String)
    /// The ISBN-10 or ISBN-13 digits, `X` uppercase.
    case isbn(String)

    /// A DOI (bare, `doi:` in any case or a doi.org URL), an arXiv id
    /// (bare, `arXiv:` or an arxiv.org abs/pdf URL, new or old style) or an
    /// ISBN with a valid checksum; nil for anything else. URLs may omit the
    /// scheme and carry `www.`.
    public static func parse(_ input: String) -> ReferenceIdentifier? {
        let text = input.trimmingCharacters(in: .whitespacesAndNewlines)
        if let doi = capture(#"^(?i:doi:\s*|(?:https?://)?(?:dx\.|www\.)?doi\.org/)?(10\.[0-9]{4,9}/\S+)$"#, in: text) {
            // A copied link is already percent-encoded; `request` encodes once.
            let isURL = text.range(of: #"^(?:https?://)?(?:dx\.|www\.)?doi\.org/"#, options: [.regularExpression, .caseInsensitive]) != nil
            return .doi(isURL ? doi.removingPercentEncoding ?? doi : doi)
        }
        var arxiv = text
        if let prefix = arxiv.range(
            of: #"^(?:https?://)?(?:www\.)?arxiv\.org/(abs|pdf)/"#, options: [.regularExpression, .caseInsensitive]
        ) {
            arxiv.removeSubrange(prefix)
            if arxiv.lowercased().hasSuffix(".pdf") { arxiv.removeLast(4) }
        } else if let prefix = arxiv.range(of: "arXiv:", options: [.anchored, .caseInsensitive]) {
            arxiv.removeSubrange(prefix)
        }
        if let id = capture(#"^([0-9]{4}\.[0-9]{4,5}|[a-z-]+(?:\.[A-Z]{2})?/[0-9]{7})(?:v[0-9]+)?$"#, in: arxiv) {
            return .arxiv(id)
        }
        var isbn = text
        if let prefix = isbn.range(of: #"^ISBN(-1[03])?:?"#, options: [.regularExpression, .caseInsensitive]) { isbn.removeSubrange(prefix) }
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

    /// The URL that returns this reference's BibTeX (doi.org, the DOI's
    /// UTF-8 bytes outside RFC 3986 unreserved characters and `/`
    /// percent-encoded) or Open Library record, and the `Accept` header.
    public func request() -> (url: String, accept: String) {
        if case .isbn(let isbn) = self {
            return ("https://openlibrary.org/api/books?bibkeys=ISBN:\(isbn)&format=json&jscmd=data", "application/json")
        }
        let allowed = CharacterSet(charactersIn: "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-._~/")
        return ("https://doi.org/" + ((doi ?? "").addingPercentEncoding(withAllowedCharacters: allowed) ?? ""), "application/x-bibtex")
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
    /// The largest lookup or Zotero response accepted, in bytes.
    public static let maxResponseBytes = 2_000_000
    /// Fields that hold links or paths: entities are decoded but `&` stays bare.
    private static let verbatimFields: Set<String> = ["url", "doi", "eprint", "file"]

    /// Where imported references go, and whether the document declares that
    /// file: the first `linked` .bib by path, else the first `declared` one
    /// (created on import), else `references.bib` beside `main`, which the
    /// document does not name yet.
    public static func importTarget(main: URL, linked: [URL], declared: URL?) -> (url: URL, declared: Bool) {
        if let url = linked.min(by: { $0.path < $1.path }) ?? declared { return (url, true) }
        return (main.deletingLastPathComponent().appendingPathComponent("references.bib"), false)
    }

    /// The entry to append for a fetched reference, re-keyed
    /// `<family><year><titleword>` and kept clear of `existingKeys`; nil
    /// when the response holds no entry or record.
    public static func importedEntry(
        response: String, for id: ReferenceIdentifier, existingKeys: Set<String>
    ) -> (key: String, bibtex: String)? {
        let entry: (type: String, fields: [(name: String, value: String)])?
        if case .isbn(let isbn) = id {
            entry = openLibraryBook(response, isbn: isbn)
        } else if response.trimmingCharacters(in: .whitespacesAndNewlines).hasPrefix("{") {
            entry = cslJSONEntry(response)
        } else {
            entry = bibTeXEntry(response).map { entry in
                let fields: [(name: String, value: String)] = entry.fields.compactMap { field in
                    let decoded = decodeFieldValue(field.value)
                    if verbatimFields.contains(field.name) {
                        return (field.name, decoded)
                    }
                    let formatted = convertPairedHTMLTags(escapingSpecials(decoded))
                    if field.name == "author" || field.name == "editor" {
                        guard let cleaned = cleanNameListField(formatted) else { return nil }
                        return (field.name, cleaned)
                    }
                    return (field.name, formatted)
                }
                return (entry.type, fields)
            }
        }
        guard let entry else { return nil }
        func field(_ name: String) -> String? { entry.fields.first { $0.name == name }.map { plain($0.value) } }
        let key = uniqueKey(author: field("author"), year: field("year"), title: field("title"), existingKeys: existingKeys)
        let body = entry.fields.map { "\n  \($0.name) = \($0.value)" }.joined(separator: ",")
        return (key, "@\(entry.type){\(key),\(body)\n}")
    }

    /// The keys of every entry in a Better BibTeX pick, in order, and the
    /// source text of the entries to append. Keys are compared
    /// case-insensitively against `existingKeys` and across the pick itself;
    /// distinct entries within the same pick that collide on a key are
    /// disambiguated so BibTeX never receives a repeated entry.
    public static func zoteroEntries(bibtex: String, existingKeys: Set<String>) -> (keys: [String], newEntries: [String]) {
        zoteroEntries(bibtex: bibtex, existing: existingKeys.map { ($0, nil) })
    }

    /// An entry whose DOI `existing` holds is that work, under any key. One
    /// whose key belongs to a work with another DOI is a different work and
    /// gets a new key; without two DOIs to compare, the key is that work.
    private static func zoteroEntries(
        bibtex: String, existing: [(key: String, doi: String?)]
    ) -> (keys: [String], newEntries: [String]) {
        let byKey = Dictionary(grouping: existing) { asciiLowercased($0.key) }
        let byDOI = Dictionary(existing.compactMap { entry in entry.doi.map { ($0, entry.key) } }, uniquingKeysWith: { first, _ in first })
        var seenLower = Set(byKey.keys)
        var addedTexts = Set<String>()
        var keys: [String] = []
        var newEntries: [String] = []
        for (entry, raw) in entriesWithText(in: bibtex) {
            let sameKey = byKey[asciiLowercased(entry.key)] ?? []
            let doi = fieldDOI(raw)
            let sameDOI = doi.flatMap { doi in sameKey.first { $0.doi == doi }?.key ?? byDOI[doi] }
            if let known = sameDOI ?? sameKey.first(where: { doi == nil || $0.doi == nil })?.key {
                if !keys.contains(known) { keys.append(known) }
                continue
            }
            guard addedTexts.insert(raw.trimmingCharacters(in: .whitespacesAndNewlines)).inserted else { continue }
            let unique = disambiguateKey(entry.key, existingLower: seenLower)
            let added = unique == entry.key ? raw : replacingEntryKey(in: raw, oldKey: entry.key, newKey: unique)
            seenLower.insert(asciiLowercased(unique))
            addedTexts.insert(added.trimmingCharacters(in: .whitespacesAndNewlines))
            keys.append(unique)
            newEntries.append(added)
        }
        return (keys, newEntries)
    }

    /// Resolves a fetched DOI/arXiv/ISBN response against the `.bib` it goes
    /// into and the `others` the document reads with it: returns the existing
    /// key if `id.doi` is in any of them, else assigns a key that is
    /// case-insensitively unique across all of them and appends to `bib`.
    public static func importing(
        response: String, for id: ReferenceIdentifier, into bib: String, others: [String] = []
    ) -> (key: String, bib: String, added: Bool)? {
        let bibs = [bib] + others
        if let doi = id.doi, let existing = bibs.lazy.compactMap({ keyForDOI(bib: $0, doi: doi) }).first {
            return (existing, bib, false)
        }
        let existingKeys = Set(bibs.flatMap { LanguageIndex.bibliographyEntries(in: $0) }.map(\.key))
        guard let imported = importedEntry(response: response, for: id, existingKeys: existingKeys) else {
            return nil
        }
        return (imported.key, appending([imported.bibtex], to: bib), true)
    }

    /// Merges a Better BibTeX pick into `bib`, deduplicating and
    /// disambiguating against its entries and those of the `others` the
    /// document reads with it.
    public static func mergingZotero(
        bibtex: String, into bib: String, others: [String] = []
    ) -> (keys: [String], bib: String, addedCount: Int) {
        let existing = ([bib] + others).flatMap(entriesWithText).map { (key: $0.entry.key, doi: fieldDOI($0.text)) }
        let picked = zoteroEntries(bibtex: bibtex, existing: existing)
        guard !picked.newEntries.isEmpty else {
            return (picked.keys, bib, 0)
        }
        return (picked.keys, appending(picked.newEntries, to: bib), picked.newEntries.count)
    }

    /// The key of the first entry in `bib` whose `doi` field is `doi`,
    /// ignoring ASCII case — importing a reference already there just cites it.
    public static func keyForDOI(bib: String, doi: String) -> String? {
        entriesWithText(in: bib).first { fieldDOI($0.text) == asciiLowercased(doi) }?.entry.key
    }

    /// `bib` with `entries` appended, one blank line between entries, in
    /// `bib`'s line ending (CRLF when it has any).
    public static func appending(_ entries: [String], to bib: String) -> String {
        let separator = bib.isEmpty ? "" : bib.utf8.last == UInt8(ascii: "\n") ? "\n" : "\n\n"
        var tail = (separator + entries.joined(separator: "\n\n") + "\n").replacingOccurrences(of: "\r\n", with: "\n")
        if bib.contains("\r\n") { tail = tail.replacingOccurrences(of: "\n", with: "\r\n") }
        return bib + tail
    }

    /// The edit that cites `keys` at the caret: inside a cite command the
    /// keys join its list (at the caret in the key group, at the group's end
    /// from an optional argument), never deleting typed text (commas added
    /// as needed), so a citation never nests; elsewhere a new `\autocite`
    /// (biblatex), `\citep` (natbib) or `\cite` is inserted.
    public static func citationInsertion(
        source: String, caretUTF16Offset: Int, keys: [String], packages: Set<String>
    ) -> (range: NSRange, text: String) {
        let units = source as NSString
        var seen = Set<String>()
        let unique = keys.filter { seen.insert($0).inserted }
        guard let caret = CompletionContextDetector.citationGroupCaret(in: source, caretUTF16Offset: caretUTF16Offset) else {
            let joined = unique.joined(separator: ",")
            let command = packages.contains("biblatex") ? "autocite" : packages.contains("natbib") ? "citep" : "cite"
            return (NSRange(location: min(max(caretUTF16Offset, 0), units.length), length: 0), "\\\(command){\(joined)}")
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
        func isKeyEnd(_ unit: unichar) -> Bool { isSpace(unit) || unit == 123 || unit == 125 || unit == 44 }
        // Never split a key in half: add after the key the caret is in.
        var insertAt = caret
        if insertAt > open, insertAt < close, !isKeyEnd(units.character(at: insertAt - 1)) {
            while insertAt < close, !isKeyEnd(units.character(at: insertAt)) { insertAt += 1 }
        }
        var before = insertAt
        while before > 0, isSpace(units.character(at: before - 1)) { before -= 1 }
        var after = insertAt
        while after < units.length, isSpace(units.character(at: after)) { after += 1 }
        let lead = before > 0 && ![123, 44].contains(units.character(at: before - 1)) ? "," : ""
        let trail = after < units.length && ![125, 44].contains(units.character(at: after)) ? "," : ""
        return (NSRange(location: insertAt, length: 0), lead + joined + trail)
    }

    // MARK: - Parsing

    /// HTML entities Crossref emits, decoded once (`&amp;` last).
    private static func decodingEntities(_ text: String) -> String {
        var decoded = text
        for (entity, character) in [("&lt;", "<"), ("&gt;", ">"), ("&quot;", "\""), ("&#39;", "'"), ("&amp;", "&")] {
            decoded = decoded.replacingOccurrences(of: entity, with: character)
        }
        return decoded
    }

    /// Decode HTML entities inside a parsed BibTeX field value, switching
    /// `"…"` segments to `{…}` when decoding introduces an unescaped `"`.
    private static func decodeFieldValue(_ value: String) -> String {
        guard value.contains("&") else { return value }
        let scalars = Array(value.unicodeScalars)
        var result = ""
        var i = 0
        var braceDepth = 0
        while i < scalars.count {
            if scalars[i] == "\\", i + 1 < scalars.count, scalars[i + 1] == "\\" || scalars[i + 1] == "\"" {
                result.unicodeScalars.append(scalars[i])
                result.unicodeScalars.append(scalars[i + 1])
                i += 2
                continue
            }
            if scalars[i] == "\"", braceDepth == 0 {
                var j = i + 1
                var innerDepth = 0
                while j < scalars.count {
                    if scalars[j] == "\\", j + 1 < scalars.count { j += 2; continue }
                    if scalars[j] == "{" { innerDepth += 1 }
                    else if scalars[j] == "}", innerDepth > 0 { innerDepth -= 1 }
                    else if scalars[j] == "\"", innerDepth == 0 { break }
                    j += 1
                }
                if j < scalars.count {
                    let inner = decodingEntities(string(scalars[(i + 1)..<j]))
                    if inner.contains("\"") {
                        result.append("{")
                        result.append(inner)
                        result.append("}")
                    } else {
                        result.append("\"")
                        result.append(inner)
                        result.append("\"")
                    }
                    i = j + 1
                    continue
                }
            }
            if scalars[i] == "{" { braceDepth += 1 }
            else if scalars[i] == "}", braceDepth > 0 { braceDepth -= 1 }
            let start = i
            i += 1
            while i < scalars.count, scalars[i] != "\\", scalars[i] != "{", scalars[i] != "}",
                  !(scalars[i] == "\"" && braceDepth == 0) {
                i += 1
            }
            result.append(decodingEntities(string(scalars[start..<i])))
        }
        return result
    }

    /// Every bare `&`, `%` and (inside `{…}` or `"…"`) `#` with TeX's backslash
    /// before it, counting consecutive preceding backslashes by parity.
    private static func escapingSpecials(_ value: String) -> String {
        var result = ""
        var braceDepth = 0
        var quoted = false
        var backslashes = 0
        for character in value {
            let escaped = backslashes % 2 == 1
            if !escaped {
                if character == "\"", braceDepth == 0 {
                    quoted.toggle()
                } else if character == "{" {
                    braceDepth += 1
                } else if character == "}", braceDepth > 0 {
                    braceDepth -= 1
                } else if character == "&" || character == "%" || (character == "#" && (quoted || braceDepth > 0)) {
                    result.append("\\")
                }
            }
            result.append(character)
            backslashes = character == "\\" ? backslashes + 1 : 0
        }
        return result
    }

    /// The type and `name = value` fields of the first real `@type{key, …}`
    /// (or `@type(key, …)`) entry, skipping `@string`, `@preamble`, and
    /// `@comment` blocks. Values keep their delimiters. Fields that are empty,
    /// whose name is not `[A-Za-z][A-Za-z0-9_:-]*` or whose value has
    /// unbalanced braces are dropped; nil unless the entry closes cleanly.
    private static func bibTeXEntry(_ text: String) -> (type: String, fields: [(name: String, value: String)])? {
        let scalars = Array(text.unicodeScalars)
        var cursor = 0
        while cursor < scalars.count {
            if scalars[cursor] == "%" {
                while cursor < scalars.count, scalars[cursor] != "\n", scalars[cursor] != "\r" { cursor += 1 }
                continue
            }
            guard scalars[cursor] == "@" else {
                cursor += 1
                continue
            }
            var index = cursor + 1
            let typeStart = index
            while index < scalars.count, scalars[index].properties.isAlphabetic, scalars[index].isASCII { index += 1 }
            let type = string(scalars[typeStart..<index]).lowercased()
            while index < scalars.count, scalars[index].properties.isWhitespace { index += 1 }
            guard !type.isEmpty, index < scalars.count, scalars[index] == "{" || scalars[index] == "(" else {
                cursor = index
                continue
            }
            let opening = scalars[index]
            let closing: Unicode.Scalar = opening == "{" ? "}" : ")"
            if ["string", "preamble", "comment"].contains(type) {
                guard let after = balancedBlockEnd(
                    scalars, from: index + 1, opening: opening, closing: closing, allowQuotes: type != "comment"
                ) else {
                    return nil
                }
                cursor = after
                continue
            }
            guard let comma = scalars[index...].firstIndex(where: { $0 == "," || $0 == closing }), scalars[comma] == "," else {
                return nil
            }
            var segments: [ArraySlice<Unicode.Scalar>] = []
            var braceDepth = 0
            var parenDepth = 0
            var quoted = false
            var start = comma + 1
            index = start
            scan: while index < scalars.count {
                switch scalars[index] {
                case "\\":
                    index += 1
                case "\"" where braceDepth == 0:
                    quoted.toggle()
                case "{":
                    braceDepth += 1
                case "}":
                    if !quoted, opening == "{", braceDepth == 0 { break scan }
                    if braceDepth > 0 { braceDepth -= 1 }
                case "(" where !quoted && opening == "(" && braceDepth == 0:
                    parenDepth += 1
                case ")" where !quoted && opening == "(" && braceDepth == 0:
                    if parenDepth == 0 { break scan }
                    parenDepth -= 1
                case "," where braceDepth == 0 && parenDepth == 0 && !quoted:
                    segments.append(scalars[start..<index])
                    start = index + 1
                default:
                    break
                }
                index += 1
            }
            guard index < scalars.count else { return nil }
            segments.append(scalars[start..<index])
            let fields = segments.compactMap { segment -> (name: String, value: String)? in
                guard let equals = segment.firstIndex(of: "=") else { return nil }
                let name = string(segment[..<equals]).trimmingCharacters(in: .whitespacesAndNewlines)
                let value = string(segment[(equals + 1)...]).trimmingCharacters(in: .whitespacesAndNewlines)
                let inner = value.count >= 2 && ((value.hasPrefix("{") && value.hasSuffix("}")) || (value.hasPrefix("\"") && value.hasSuffix("\"")))
                    ? String(value.dropFirst().dropLast()) : value
                guard isFieldName(name), hasBalancedBraces(value),
                      !inner.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { return nil }
                // A bare word is a macro to BibTeX, which drops the field when it
                // is undefined (Crossref sends `month=July`).
                let macroOrNumber = value.utf8.allSatisfy { (48...57).contains($0) } || monthMacros.contains(value.lowercased())
                return (name.lowercased(), inner.count == value.count && !macroOrNumber ? "{\(value)}" : value)
            }
            return (type, fields)
        }
        return nil
    }

    /// Index just past the matching `closing` delimiter (`}` or `)`) of a
    /// skipped `@string`/`@preamble`/`@comment` block starting at `start`
    /// (immediately after `opening`), respecting escapes, quoted strings, and
    /// nested `{…}` / `(…)` groups.
    private static func balancedBlockEnd(
        _ scalars: [Unicode.Scalar],
        from start: Int,
        opening: Unicode.Scalar,
        closing: Unicode.Scalar,
        allowQuotes: Bool = true
    ) -> Int? {
        var braceDepth = 0
        var parenDepth = 0
        var quoted = false
        var index = start
        while index < scalars.count {
            switch scalars[index] {
            case "\\":
                index = min(index + 2, scalars.count)
                continue
            case "\"" where allowQuotes && braceDepth == 0:
                quoted.toggle()
            case "{":
                braceDepth += 1
            case "}":
                if !quoted, opening == "{", braceDepth == 0 { return index + 1 }
                if braceDepth > 0 { braceDepth -= 1 }
            case "(" where !quoted && opening == "(" && braceDepth == 0:
                parenDepth += 1
            case ")" where !quoted && opening == "(" && braceDepth == 0:
                if parenDepth == 0 { return index + 1 }
                parenDepth -= 1
            default:
                break
            }
            index += 1
        }
        return nil
    }

    private static let monthMacros: Set<String> = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"]

    /// `[A-Za-z][A-Za-z0-9_:-]*`.
    private static func isFieldName(_ name: String) -> Bool {
        guard let first = name.unicodeScalars.first, first.isASCII, first.properties.isAlphabetic else { return false }
        return name.unicodeScalars.allSatisfy {
            $0.isASCII && ($0.properties.isAlphabetic || ("0"..."9").contains($0) || "_:-".unicodeScalars.contains($0))
        }
    }

    private static func hasBalancedBraces(_ value: String) -> Bool {
        var depth = 0
        for scalar in value.unicodeScalars {
            if scalar == "{" { depth += 1 }
            if scalar == "}" { depth -= 1 }
            if depth < 0 { return false }
        }
        return depth == 0
    }

    /// Parses a CSL-JSON object (e.g. `Accept: application/vnd.citationstyles.csl+json`
    /// fallback when doi.org BibTeX omits title/author) into BibTeX fields.
    private static func cslJSONEntry(_ response: String) -> (type: String, fields: [(name: String, value: String)])? {
        guard let record = try? JSONSerialization.jsonObject(with: Data(response.utf8)) as? [String: Any] else { return nil }
        let rawTitle = (record["title"] as? String)
            ?? (record["title"] as? [Any])?.compactMap({ $0 as? String }).first
        guard let rawTitle, !rawTitle.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { return nil }
        let cslType = (record["type"] as? String ?? "").lowercased()
        let bibType: String
        switch cslType {
        case "article-journal", "article-magazine", "article-newspaper", "article": bibType = "article"
        case "book", "monograph": bibType = "book"
        case "paper-conference": bibType = "inproceedings"
        case "chapter": bibType = "incollection"
        case "thesis": bibType = "phdthesis"
        case "report": bibType = "techreport"
        default: bibType = "misc"
        }
        func formatAuthor(_ obj: [String: Any]) -> String? {
            if let literal = obj["literal"] as? String, !literal.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                return "{\(literal.trimmingCharacters(in: .whitespacesAndNewlines))}"
            }
            let family = (obj["family"] as? String ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
            let given = (obj["given"] as? String ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
            if !family.isEmpty && !given.isEmpty { return "\(family), \(given)" }
            if !family.isEmpty { return family }
            if !given.isEmpty { return given }
            return nil
        }
        let authors = (record["author"] as? [[String: Any]] ?? []).compactMap(formatAuthor).joined(separator: " and ")
        let container = (record["container-title"] as? String)
            ?? (record["container-title"] as? [Any])?.compactMap({ $0 as? String }).first
        let year: String? = ((record["issued"] as? [String: Any])?["date-parts"] as? [[Any]])?.first?.first.map { "\($0)" }
        let volume = record["volume"].flatMap { $0 is NSNull ? nil : "\($0)" }
        let number = record["issue"].flatMap { $0 is NSNull ? nil : "\($0)" }
        let pages = record["page"] as? String
        let doi = record["DOI"] as? String
        let url = record["URL"] as? String
        let rawFields: [(String, String?)] = [
            ("author", authors.isEmpty ? nil : authors),
            ("title", rawTitle),
            (bibType == "inproceedings" || bibType == "incollection" ? "booktitle" : "journal", container),
            ("year", year),
            ("volume", volume),
            ("number", number),
            ("pages", pages),
            ("doi", doi),
            ("url", url),
        ]
        let fields: [(name: String, value: String)] = rawFields.compactMap { name, val in
            guard let val = val?.trimmingCharacters(in: .whitespacesAndNewlines), !val.isEmpty else { return nil }
            let decoded = decodingEntities(val)
            let formatted = verbatimFields.contains(name) ? decoded : convertPairedHTMLTags(escapingSpecials(decoded))
            return (name, "{\(formatted)}")
        }
        guard !fields.isEmpty else { return nil }
        return (type: bibType, fields: fields)
    }

    /// An Open Library `jscmd=data` record as `@book` fields, values braced
    /// and TeX-escaped; nil when the record for `isbn` is missing.
    private static func openLibraryBook(_ response: String, isbn: String) -> (type: String, fields: [(name: String, value: String)])? {
        guard let json = try? JSONSerialization.jsonObject(with: Data(response.utf8)) as? [String: Any],
              let record = json["ISBN:" + isbn] as? [String: Any] else { return nil }
        func names(_ key: String) -> [String] {
            (record[key] as? [Any] ?? []).compactMap { ($0 as? [String: Any])?["name"] as? String }
        }
        let year = (record["publish_date"] as? String).flatMap { date in
            date.range(of: #"[0-9]{4}"#, options: .regularExpression).map { String(date[$0]) }
        }
        let values: [(String, String?)] = [
            ("title", record["title"] as? String),
            ("author", names("authors").joined(separator: " and ")),
            ("publisher", names("publishers").first),
            ("year", year),
            ("isbn", isbn),
        ]
        let fields = values.compactMap { name, value -> (name: String, value: String)? in
            guard let value, !value.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { return nil }
            return (name, "{" + value.reduce(into: "") { escaped, character in
                if "&%$#_{}".contains(character) { escaped.append("\\") }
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
        let existingLower = Set(existingKeys.map(asciiLowercased))
        return disambiguateKey(key, existingLower: existingLower)
    }

    private static func disambiguateKey(_ base: String, existingLower: Set<String>) -> String {
        let baseLower = asciiLowercased(base)
        guard existingLower.contains(baseLower) else { return base }
        if let letter = "abcdefghijklmnopqrstuvwxyz".first(where: { !existingLower.contains(baseLower + String($0)) }) {
            return base + String(letter)
        }
        var number = 2
        while existingLower.contains(baseLower + String(number)) { number += 1 }
        return base + String(number)
    }

    private static func replacingEntryKey(in raw: String, oldKey: String, newKey: String) -> String {
        guard let open = raw.firstIndex(where: { $0 == "{" || $0 == "(" }),
              let comma = raw[open...].firstIndex(of: ","),
              let keyRange = raw.range(of: oldKey, range: raw.index(after: open)..<comma) else {
            return raw
        }
        var updated = raw
        updated.replaceSubrange(keyRange, with: newKey)
        return updated
    }

    /// Lowercase ASCII letters of `text` with diacritics folded (`Ö` → `o`).
    private static func asciiLetters<S: StringProtocol>(_ text: S) -> String {
        String(String.UnicodeScalarView(String(text).decomposedStringWithCanonicalMapping.unicodeScalars.filter {
            $0.isASCII && $0.properties.isAlphabetic
        })).lowercased()
    }

    private static func asciiLowercased(_ text: String) -> String {
        String(decoding: text.utf8.map { (65...90).contains($0) ? $0 + 32 : $0 }, as: UTF8.self)
    }

    /// Converts paired HTML formatting tags (`<i>…</i>`, `<em>…</em>`,
    /// `<b>…</b>`, `<strong>…</strong>`, `<sub>…</sub>`, `<sup>…</sup>`,
    /// `<sc>…</sc>`, `<scp>…</scp>`) to TeX equivalents. Unpaired tags such
    /// as a lone `<b>` are left untouched.
    private static func convertPairedHTMLTags(_ value: String) -> String {
        guard value.contains("<") else { return value }
        let mappings: [(tag: String, command: String)] = [
            ("i", "\\textit"), ("em", "\\textit"),
            ("b", "\\textbf"), ("strong", "\\textbf"),
            ("sub", "\\textsubscript"), ("sup", "\\textsuperscript"),
            ("scp", "\\textsc"), ("sc", "\\textsc"),
        ]
        var result = value
        for (tag, command) in mappings {
            let pattern = "(?is)<\(tag)>([\\s\\S]*?)</\(tag)>"
            guard let regex = try? NSRegularExpression(pattern: pattern) else { continue }
            while true {
                let ns = result as NSString
                guard let match = regex.firstMatch(in: result, range: NSRange(location: 0, length: ns.length)),
                      let fullRange = Range(match.range, in: result),
                      let innerRange = Range(match.range(at: 1), in: result) else { break }
                let inner = String(result[innerRange])
                result.replaceSubrange(fullRange, with: "\(command){\(inner)}")
            }
        }
        return result
    }

    /// Drops empty names around BibTeX `and` separators in `author`/`editor`
    /// fields (e.g. `{ and Prusti, T.}` -> `{Prusti, T.}`). Returns nil when
    /// no usable name remains.
    private static func cleanNameListField(_ value: String) -> String? {
        let trimmedValue = value.trimmingCharacters(in: .whitespacesAndNewlines)
        let delim: (String, String)?
        let inner: String
        if trimmedValue.count >= 2 && trimmedValue.hasPrefix("{") && trimmedValue.hasSuffix("}") {
            delim = ("{", "}")
            inner = String(trimmedValue.dropFirst().dropLast())
        } else if trimmedValue.count >= 2 && trimmedValue.hasPrefix("\"") && trimmedValue.hasSuffix("\"") {
            delim = ("\"", "\"")
            inner = String(trimmedValue.dropFirst().dropLast())
        } else {
            delim = nil
            inner = trimmedValue
        }
        let parts = splitBibTeXNames(inner).map { $0.trimmingCharacters(in: .whitespacesAndNewlines) }
            .filter { part in
                part.contains { $0.isLetter || $0.isNumber }
            }
        guard !parts.isEmpty else { return nil }
        let joined = parts.joined(separator: " and ")
        return delim.map { $0.0 + joined + $0.1 } ?? joined
    }

    /// Splits a BibTeX name list on top-level `and` keywords (case-insensitive,
    /// separated from surrounding tokens by whitespace or string boundaries).
    private static func splitBibTeXNames(_ text: String) -> [String] {
        let bytes = Array(text.utf8)
        var parts: [String] = []
        var start = 0
        var i = 0
        var depth = 0
        func isSpace(_ b: UInt8) -> Bool { b == 32 || b == 9 || b == 10 || b == 13 }
        while i < bytes.count {
            if bytes[i] == 92, i + 1 < bytes.count { i += 2; continue }
            if bytes[i] == 123 { depth += 1; i += 1; continue }
            if bytes[i] == 125 { depth = max(0, depth - 1); i += 1; continue }
            if depth == 0, i + 3 <= bytes.count,
               (bytes[i] == 97 || bytes[i] == 65),
               (bytes[i + 1] == 110 || bytes[i + 1] == 78),
               (bytes[i + 2] == 100 || bytes[i + 2] == 68) {
                let leftOK = i == 0 || isSpace(bytes[i - 1])
                let rightOK = i + 3 == bytes.count || isSpace(bytes[i + 3])
                if leftOK && rightOK {
                    parts.append(String(decoding: bytes[start..<i], as: UTF8.self))
                    start = i + 3
                    i += 3
                    continue
                }
            }
            i += 1
        }
        parts.append(String(decoding: bytes[start..<bytes.count], as: UTF8.self))
        return parts
    }

    /// A field value without its braces, quotes, and TeX formatting command
    /// names (`\textit{Gaia}` -> `Gaia`) for citation-key generation.
    private static func plain(_ value: String) -> String {
        var stripped = value
        for cmd in ["\\textit", "\\textbf", "\\textsubscript", "\\textsuperscript", "\\textsc", "\\emph"] {
            stripped = stripped.replacingOccurrences(of: cmd, with: "")
        }
        return stripped.filter { $0 != "{" && $0 != "}" && $0 != "\"" }
    }

    /// The DOI in the `doi` field of an entry's `text`, in ASCII lowercase,
    /// without a `https://doi.org/` and without the backslashes some
    /// exporters put before `_`, `%` or `&`.
    private static func fieldDOI(_ text: String) -> String? {
        guard let field = bibTeXEntry(text)?.fields.first(where: { $0.name == "doi" }) else { return nil }
        let value = plain(field.value).replacingOccurrences(of: "\\", with: "")
        return asciiLowercased(ReferenceIdentifier.parse(value)?.doi ?? value)
    }

    private static func entriesWithText(in bib: String) -> [(entry: BibTeXEntry, text: String)] {
        let bytes = Array(bib.utf8)
        return LanguageIndex.bibliographyEntries(in: bib).map { entry in
            let start = entry.range.utf8Offset
            return (entry, String(decoding: bytes[start..<start + entry.range.utf8Length], as: UTF8.self))
        }
    }

    private static func string(_ scalars: ArraySlice<Unicode.Scalar>) -> String {
        String(String.UnicodeScalarView(scalars))
    }
}
