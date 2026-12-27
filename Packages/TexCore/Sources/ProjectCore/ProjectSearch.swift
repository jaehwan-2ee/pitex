import Foundation
import TexDomain
#if canImport(Darwin)
import Darwin
#elseif canImport(Glibc)
import Glibc
#elseif canImport(Musl)
import Musl
#endif

/// Project-wide find/replace engine — ported to
/// `Linux/crates/project-core/src/search.rs`.
public struct SearchOptions: Hashable, Sendable {
    public var query: String
    public var caseSensitive: Bool
    public var wholeWord: Bool
    public var regex: Bool
    /// "Files to include" / "Files to exclude": comma-separated globs over
    /// the project-relative path, read through `ProjectSearch.PathFilter`.
    public var include: String
    public var exclude: String

    public init(
        query: String, caseSensitive: Bool = false, wholeWord: Bool = false, regex: Bool = false,
        include: String = "", exclude: String = ""
    ) {
        self.query = query
        self.caseSensitive = caseSensitive
        self.wholeWord = wholeWord
        self.regex = regex
        self.include = include
        self.exclude = exclude
    }
}

public struct SearchMatch: Hashable, Sendable {
    /// 1-based line of the match start.
    public let line: Int
    /// UTF-16 offset of the match start within its line.
    public let column: Int
    /// UTF-16 offsets into the whole text, like `NSString`.
    public let range: Range<Int>
    /// The line holding the match start, without its terminator.
    public let preview: String
}

/// One match's surroundings before and after replacing that match alone,
/// each cut to a one-line label.
public struct ReplacementPreview: Hashable, Sendable {
    public let before: String
    public let after: String
}

/// Every match in a text counted, with only the first `limit` kept as rows.
public struct SearchHits: Hashable, Sendable {
    /// All matches, including those past the limit.
    public let count: Int
    /// The first matches, at most the limit.
    public let matches: [SearchMatch]
    /// What `replaceAll` does to each kept match; empty without a replacement.
    public let replacements: [ReplacementPreview]
}

public enum ProjectSearchError: Error, Equatable, Sendable {
    case invalidPattern(String)
    /// Replacing would leave more than `ProjectSearch.maxTextBytes`; nothing was built past the limit.
    case resultTooLarge
}

public enum ProjectSearch {
    /// The most UTF-8 bytes a project source may hold and still open (the reader's limit).
    public static let maxTextBytes = 32 * 1024 * 1024

    /// Project search's file fields, compiled once per search. Each field is
    /// a comma-separated list of globs over the project-relative path,
    /// compared case-insensitively: `*` and `?` stay inside one folder and
    /// `**` crosses folders. A pattern matches a file when it matches the
    /// file's path or one of its folders, and a pattern without `/` also
    /// matches any single name, so `*.bib` and `old` apply at every depth.
    /// An empty include keeps every file. Ported to `PathFilter` in
    /// `Linux/crates/project-core/src/search.rs`.
    public struct PathFilter: Sendable {
        private let include: [[Character]]
        private let exclude: [[Character]]

        public init(_ options: SearchOptions) {
            include = Self.patterns(options.include)
            exclude = Self.patterns(options.exclude)
        }

        /// True when both fields are blank, so every file is kept.
        public var isEmpty: Bool { include.isEmpty && exclude.isEmpty }

        public func matches(_ relative: String) -> Bool {
            let path = Array(relative.lowercased())
            return (include.isEmpty || include.contains { Self.pathMatches($0, path) })
                && !exclude.contains { Self.pathMatches($0, path) }
        }

        private static func patterns(_ field: String) -> [[Character]] {
            field.split(separator: ",").compactMap { raw in
                var p = Substring(raw.trimmingCharacters(in: .whitespacesAndNewlines).replacingOccurrences(of: "\\", with: "/"))
                while p.hasPrefix("./") { p = p.dropFirst(2) }
                while p.hasPrefix("/") { p = p.dropFirst() }
                while p.hasSuffix("/") { p = p.dropLast() }
                return p.isEmpty ? nil : Array(p.lowercased())
            }
        }

        private static func pathMatches(_ pattern: [Character], _ path: [Character]) -> Bool {
            let anyName = !pattern.contains("/")
            // Only a literal folder keeps what is under it: `chapters/*` stays in `chapters`.
            let last = pattern.split(separator: "/", omittingEmptySubsequences: false).last ?? []
            let folderPrefix = !last.contains("*") && !last.contains("?")
            var nameStart = 0
            for end in 0...path.count where end == path.count || path[end] == "/" {
                let whole = (end == path.count || folderPrefix) && glob(pattern, path[..<end])
                if whole || (anyName && glob(pattern, path[nameStart..<end])) {
                    return true
                }
                nameStart = end + 1
            }
            return false
        }

        private static func glob(_ p: [Character], _ s: ArraySlice<Character>) -> Bool {
            var failed = [Bool](repeating: false, count: (p.count + 1) * (s.count + 1))
            return glob(p, s, 0, s.startIndex, &failed)
        }

        /// `failed` remembers each (pattern, text) position that cannot match, so a
        /// pattern with many `*` does not retry the same position.
        private static func glob(_ p: [Character], _ s: ArraySlice<Character>, _ pi: Int, _ si: Int, _ failed: inout [Bool]) -> Bool {
            let key = pi * (s.count + 1) + si - s.startIndex
            if failed[key] { return false }
            var matched = false
            if pi == p.count {
                matched = si == s.endIndex
            } else if p[pi] == "*", pi + 1 < p.count, p[pi + 1] == "*" {
                // `**/` may also match no folder at all.
                let folder = pi + 2 < p.count && p[pi + 2] == "/"
                var i = si
                while !matched, i <= s.endIndex {
                    if !folder || i == si || s[i - 1] == "/" { matched = glob(p, s, pi + (folder ? 3 : 2), i, &failed) }
                    i += 1
                }
            } else if p[pi] == "*" {
                var i = si
                while !matched, i <= s.endIndex, i == si || s[i - 1] != "/" {
                    matched = glob(p, s, pi + 1, i, &failed)
                    i += 1
                }
            } else if si < s.endIndex, p[pi] == "?" ? s[si] != "/" : s[si] == p[pi] {
                matched = glob(p, s, pi + 1, si + 1, &failed)
            }
            failed[key] = !matched
            return matched
        }
    }

    /// Pre-compiled query reusable across all files in a project search.
    public struct CompiledQuery: @unchecked Sendable {
        fileprivate let options: SearchOptions
        fileprivate let regex: NSRegularExpression
        fileprivate let asciiNeedle: [UInt8]?
        fileprivate let asciiNeedleLower: [UInt8]?
        fileprivate let asciiStartsWord: Bool
        fileprivate let asciiEndsWord: Bool
    }

    /// Compiles `options` once for reuse across many files; returns `nil` for an
    /// empty query.
    public static func compile(_ options: SearchOptions) throws -> CompiledQuery? {
        guard let regex = try compileRegex(options) else { return nil }
        var asciiNeedle: [UInt8]?
        var asciiNeedleLower: [UInt8]?
        var asciiStartsWord = false
        var asciiEndsWord = false
        if !options.regex, options.query.utf8.allSatisfy({ $0 < 0x80 }) {
            let raw = Array(options.query.utf8)
            asciiNeedle = raw
            if !options.caseSensitive {
                asciiNeedleLower = raw.map(asciiLower)
            }
            if let first = raw.first { asciiStartsWord = isASCIIWord(first) }
            if let last = raw.last { asciiEndsWord = isASCIIWord(last) }
        }
        return CompiledQuery(
            options: options,
            regex: regex,
            asciiNeedle: asciiNeedle,
            asciiNeedleLower: asciiNeedleLower,
            asciiStartsWord: asciiStartsWord,
            asciiEndsWord: asciiEndsWord
        )
    }

    public static func search(_ text: String, options: SearchOptions) throws -> [SearchMatch] {
        guard let compiled = try compile(options) else { return [] }
        return search(text, query: compiled)
    }

    public static func search(_ text: String, query: CompiledQuery) -> [SearchMatch] {
        search(text, query: query, limit: .max).matches
    }

    /// One pass over `text`: counts every match, keeps rows and previews for
    /// the first `limit` only. A cancelled task gets what was found so far.
    public static func search(_ text: String, query: CompiledQuery, limit: Int, replacement: String? = nil) -> SearchHits {
        if let needle = query.asciiNeedle, !needle.isEmpty {
            let fast: (count: Int, matches: [SearchMatch])?? = text.utf8.withContiguousStorageIfAvailable { bytes in
                if query.options.caseSensitive {
                    return searchASCIICaseSensitive(bytes, needle: needle, query: query, limit: limit)
                }
                guard bytes.allSatisfy({ $0 < 0x80 }), let lower = query.asciiNeedleLower else {
                    return nil
                }
                return searchASCIICaseInsensitive(bytes, lowerNeedle: lower, query: query, limit: limit)
            }
            if let (count, matches) = fast ?? nil {
                let replacements = replacement.map { inserted in
                    matches.map { preview(text, $0.range, inserted: inserted) }
                } ?? []
                return SearchHits(count: count, matches: matches, replacements: replacements)
            }
        }
        return searchRegex(text, query: query, limit: limit, replacement: replacement)
    }

    /// Regex mode expands the template with `expand`; literal mode inserts `replacement` verbatim.
    /// Throws `resultTooLarge` as soon as the output would pass `maxBytes`
    /// UTF-8 bytes, so a file that could no longer be opened is never built.
    public static func replaceAll(
        _ text: String, options: SearchOptions, with replacement: String, maxBytes: Int = maxTextBytes
    ) throws -> (text: String, count: Int) {
        guard let regex = try compileRegex(options) else { return (text, 0) }
        let ns = text as NSString
        // A Swift string: appending to NSMutableString grows quadratically with non-ASCII text on Linux.
        var output = ""
        output.reserveCapacity(min(text.utf8.count, maxBytes))
        var last = 0, count = 0, bytes = 0, fits = true
        func append(_ piece: String) -> Bool {
            bytes += piece.utf8.count
            guard bytes <= maxBytes else { return false }
            output += piece
            return true
        }
        forEachReportable(regex, text, ns, wholeWord: options.wholeWord) { result in
            guard append(ns.substring(with: NSRange(location: last, length: result.range.location - last))) else {
                fits = false
                return false
            }
            let inserted = options.regex ? expand(replacement, result, ns, limit: maxBytes - bytes) : (text: replacement, complete: true)
            guard inserted.complete, append(inserted.text) else {
                fits = false
                return false
            }
            last = NSMaxRange(result.range)
            count += 1
            return true
        }
        guard fits, append(ns.substring(from: last)) else { throw ProjectSearchError.resultTooLarge }
        return (output, count)
    }

    /// What `replaceAll` does to each of the first `limit` matches that
    /// `search` reports, in the same order.
    public static func previewReplacements(_ text: String, query: CompiledQuery, with replacement: String, limit: Int) -> [ReplacementPreview] {
        search(text, query: query, limit: limit, replacement: replacement).replacements
    }

    /// The match at UTF-16 `range` and its surroundings, before and after
    /// putting `inserted` there.
    private static func preview(_ text: String, _ range: Range<Int>, inserted: String) -> ReplacementPreview {
        let start = text.utf16.index(text.startIndex, offsetBy: range.lowerBound)
        let end = text.utf16.index(start, offsetBy: range.count)
        let before = text.unicodeScalars[..<start], rest = text.unicodeScalars[end...]
        return ReplacementPreview(
            before: excerpt(before, String(text.unicodeScalars[start..<end]), rest),
            after: excerpt(before, inserted, rest)
        )
    }

    /// `shown` between the end of `before`'s last line and the start of
    /// `rest`'s first one, as one bounded line: line breaks become `↵` and
    /// cut text `…`.
    private static func excerpt(_ before: Substring.UnicodeScalarView, _ shown: String, _ rest: Substring.UnicodeScalarView) -> String {
        let leadLimit = 26, bodyLimit = 200
        func isBreak(_ scalar: Unicode.Scalar) -> Bool { scalar == "\n" || scalar == "\r" }
        let lead = before.suffix(leadLimit + 1).reversed().prefix { !isBreak($0) }
        let body = Array(shown.unicodeScalars.prefix(bodyLimit + 1)) + rest.prefix(bodyLimit + 1).prefix { !isBreak($0) }
        var out = String.UnicodeScalarView()
        if lead.count > leadLimit { out.append("…") }
        var afterCR = false
        for scalar in lead.prefix(leadLimit).reversed().drop(while: \.properties.isWhitespace) + body.prefix(bodyLimit) {
            // One ↵ per line break, a CRLF included.
            if !isBreak(scalar) { out.append(scalar) } else if !(afterCR && scalar == "\n") { out.append("↵") }
            afterCR = scalar == "\r"
        }
        if body.count > bodyLimit { out.append("…") }
        return String(out)
    }

    /// The smallest UTF-16 range of `old` (and its replacement) that turns it
    /// into `new`, so an editor edit leaves the caret and folds outside it alone.
    /// Compares scalars, not `Character`s, which treat canonically equivalent
    /// spellings of different UTF-16 length as equal.
    public static func changedSpan(_ old: String, _ new: String) -> (range: Range<Int>, replacement: String) {
        let o = Array(old.unicodeScalars), n = Array(new.unicodeScalars)
        var prefix = 0
        while prefix < o.count, prefix < n.count, o[prefix] == n[prefix] { prefix += 1 }
        var suffix = 0
        while suffix < o.count - prefix, suffix < n.count - prefix, o[o.count - 1 - suffix] == n[n.count - 1 - suffix] {
            suffix += 1
        }
        func utf16(_ scalars: ArraySlice<Unicode.Scalar>) -> Int { scalars.reduce(0) { $0 + UTF16.width($1) } }
        let start = utf16(o[..<prefix])
        var replacement = String.UnicodeScalarView()
        replacement.append(contentsOf: n[prefix..<(n.count - suffix)])
        return (start..<(start + utf16(o[prefix..<(o.count - suffix)])), String(replacement))
    }

    /// `$N`/`${N}` insert group N and `$$` a `$`; everything else, `\` included,
    /// is literal. `$N` takes the longest digit run naming an existing group, like
    /// ICU; a missing group inserts nothing. Hand-written rather than an ICU
    /// template, where `\` escapes, to match the Rust port.
    /// `template` with its `$n`, `${n}` and `$$` filled in from `result`.
    /// Stops once the text passes `limit` UTF-8 bytes; `complete` is false then.
    private static func expand(
        _ template: String, _ result: NSTextCheckingResult, _ ns: NSString, limit: Int
    ) -> (text: String, complete: Bool) {
        let t = Array(template.utf16)
        func digit(_ i: Int) -> Int? { i < t.count && (0x30...0x39).contains(t[i]) ? Int(t[i] - 0x30) : nil }
        func group(_ n: Int) -> String {
            guard n < result.numberOfRanges, result.range(at: n).location != NSNotFound else { return "" }
            return ns.substring(with: result.range(at: n))
        }
        var out = "", bytes = 0, literal = 0, i = 0
        func add(_ piece: String) {
            bytes += piece.utf8.count
            out += piece
        }
        while i < t.count, bytes <= limit {
            guard t[i] == 0x24 else {
                i += 1
                continue
            }
            add(String(decoding: t[literal..<i], as: UTF16.self))
            i += 1
            if i < t.count, t[i] == 0x24 {
                add("$")
                i += 1
            } else if i < t.count, t[i] == 0x7B, digit(i + 1) != nil {
                var j = i + 1, n = 0
                while let d = digit(j) {
                    n = min(n, 1_000_000) * 10 + d
                    j += 1
                }
                if j < t.count, t[j] == 0x7D {
                    add(group(n))
                    i = j + 1
                } else {
                    add("$")
                }
            } else if let first = digit(i) {
                var n = first
                i += 1
                while let d = digit(i), n * 10 + d < result.numberOfRanges {
                    n = n * 10 + d
                    i += 1
                }
                add(group(n))
            } else {
                add("$")
            }
            literal = i
        }
        if bytes <= limit { add(String(decoding: t[literal...], as: UTF16.self)) }
        return (out, bytes <= limit)
    }

    /// `nil` for an empty query, which finds nothing.
    private static func compileRegex(_ options: SearchOptions) throws -> NSRegularExpression? {
        guard !options.query.isEmpty else { return nil }
        let pattern = options.regex ? options.query : NSRegularExpression.escapedPattern(for: options.query)
        var flags: NSRegularExpression.Options = [.anchorsMatchLines]
        if !options.caseSensitive { flags.insert(.caseInsensitive) }
        do {
            let regex = try NSRegularExpression(pattern: pattern, options: flags)
            guard !options.caseSensitive else { return regex }
            return try NSRegularExpression(pattern: foldingByCharacter(pattern), options: flags)
        } catch {
            throw ProjectSearchError.invalidPattern(error.localizedDescription)
        }
    }

    /// `pattern` with each letter and character escape written as a set, which
    /// ICU compares one character at a time, as the Rust port does. ICU folds a
    /// run of letters as a whole, where `ß` equals `ss` and `ﬁ` equals `fi`:
    /// replacing every `ß` would also cut `\documentclass` apart.
    ///
    /// Tracks ICU `(?x)` / `(?-x)` / `(?x:…)` free-spacing `#…\n` comments,
    /// arbitrarily nested `[…]` character classes (including POSIX `[:…:]` and
    /// `\Q…\E` inside `[…]`), and `\0` octal / hex / named / `\Q…\E` literals.
    private static func foldingByCharacter(_ pattern: String) -> String {
        let s = Array(pattern.unicodeScalars)
        var out = ""
        out.reserveCapacity(pattern.utf8.count)
        var i = 0
        var freeSpacing = false
        var groupFreeSpacing: [Bool] = []

        func isLineBreak(_ c: Unicode.Scalar) -> Bool {
            c == "\n" || c == "\r" || c == "\u{0085}" || c == "\u{2028}" || c == "\u{2029}"
        }
        func isHex(_ c: Unicode.Scalar) -> Bool {
            (0x30...0x39).contains(c.value) || (0x41...0x46).contains(c.value) || (0x61...0x66).contains(c.value)
        }
        func isOctal(_ c: Unicode.Scalar) -> Bool {
            (0x30...0x37).contains(c.value)
        }
        func isASCIILetter(_ c: Unicode.Scalar) -> Bool {
            (0x41...0x5A).contains(c.value) || (0x61...0x7A).contains(c.value)
        }
        func appendSlice(_ range: Range<Int>) {
            out.unicodeScalars.append(contentsOf: s[range])
        }
        func wrapSingle(_ range: Range<Int>) {
            // No text holds the lone surrogate: with it ICU keeps the set of
            // a letter without other case ('ﬁ') a set.
            out.append("[")
            out.unicodeScalars.append(contentsOf: s[range])
            out.append("\\x{D800}]")
        }
        func applyFlags(_ range: Range<Int>) {
            var negate = false
            for c in s[range] {
                if c == "-" { negate = true }
                else if c == "x" { freeSpacing = !negate }
            }
        }
        func scanTo(_ target: Unicode.Scalar, from start: Int) -> Int {
            var j = start
            while j < s.count, s[j] != target { j += 1 }
            return j < s.count ? j + 1 : s.count
        }
        func scanQuoteEnd(from start: Int) -> Int {
            var j = start
            while j < s.count {
                if s[j] == "\\", j + 1 < s.count, s[j + 1] == "E" { return j }
                j += 1
            }
            return s.count
        }

        while i < s.count {
            let c = s[i]
            if freeSpacing, c == "#" {
                let start = i
                while i < s.count, !isLineBreak(s[i]) { i += 1 }
                if i < s.count { i += 1 }
                appendSlice(start..<i)
                continue
            }
            if c == "[" {
                let classStart = i
                var depth = 1
                var negated = false
                var hasNested = false
                var bodyElements = 0
                func skipClassIgnorables() {
                    while i < s.count {
                        if freeSpacing, s[i].properties.isPatternWhitespace {
                            i += 1
                            continue
                        }
                        if freeSpacing, s[i] == "#" {
                            while i < s.count, !isLineBreak(s[i]) { i += 1 }
                            if i < s.count { i += 1 }
                            continue
                        }
                        if s[i] == "\\", i + 3 < s.count,
                           s[i + 1] == "Q", s[i + 2] == "\\", s[i + 3] == "E" {
                            i += 4
                            continue
                        }
                        break
                    }
                }
                i += 1
                skipClassIgnorables()
                if i < s.count, s[i] == "^" {
                    negated = true
                    i += 1
                    skipClassIgnorables()
                }
                if i < s.count, s[i] == "]" {
                    bodyElements += 1
                    i += 1
                }
                while i < s.count, depth > 0 {
                    if freeSpacing, s[i].properties.isPatternWhitespace {
                        i += 1
                        continue
                    }
                    if freeSpacing, s[i] == "#" {
                        while i < s.count, !isLineBreak(s[i]) { i += 1 }
                        if i < s.count { i += 1 }
                        continue
                    }
                    if s[i] == "\\" {
                        let start = i
                        if i + 1 < s.count, s[i + 1] == "Q" {
                            let bodyStart = i + 2
                            let end = scanQuoteEnd(from: bodyStart)
                            let count = end - bodyStart
                            if depth == 1 { bodyElements += count }
                            i = end < s.count ? end + 2 : s.count
                        } else if i + 1 < s.count, s[i + 1] == "c" {
                            if depth == 1 { bodyElements += 1 }
                            i = min(i + 3, s.count)
                        } else if i + 1 < s.count, s[i + 1] == "p" || s[i + 1] == "P" {
                            if depth == 1 { hasNested = true }
                            if i + 2 < s.count, s[i + 2] == "{" {
                                i = scanTo("}", from: i + 3)
                            } else {
                                i = min(i + 3, s.count)
                            }
                        } else if i + 1 < s.count, s[i + 1] == "N" || s[i + 1] == "x",
                                  i + 2 < s.count, s[i + 2] == "{" {
                            if depth == 1 { bodyElements += 1 }
                            i = scanTo("}", from: i + 3)
                        } else if i + 1 < s.count, s[i + 1] == "x",
                                  i + 2 < s.count, isHex(s[i + 2]) {
                            if depth == 1 { bodyElements += 1 }
                            var end = i + 3
                            if end < s.count, isHex(s[end]) { end += 1 }
                            i = end
                        } else if i + 1 < s.count, s[i + 1] == "u",
                                  i + 6 <= s.count, s[(i + 2)..<(i + 6)].allSatisfy(isHex) {
                            if depth == 1 { bodyElements += 1 }
                            i += 6
                        } else if i + 1 < s.count, s[i + 1] == "U",
                                  i + 10 <= s.count, s[(i + 2)..<(i + 10)].allSatisfy(isHex) {
                            if depth == 1 { bodyElements += 1 }
                            i += 10
                        } else if i + 1 < s.count, s[i + 1] == "0",
                                  i + 2 < s.count, isOctal(s[i + 2]) {
                            if depth == 1 { bodyElements += 1 }
                            let maxDigits = s[i + 2].value <= 0x33 ? 3 : 2
                            var end = i + 3
                            while end < s.count, end - (i + 2) < maxDigits, isOctal(s[end]) { end += 1 }
                            i = end
                        } else {
                            if depth == 1 { bodyElements += 1 }
                            i = min(start + 2, s.count)
                        }
                        continue
                    }
                    if s[i] == "[" {
                        hasNested = true
                        if i + 1 < s.count, s[i + 1] == ":" {
                            var j = i + 2
                            while j + 1 < s.count, !(s[j] == ":" && s[j + 1] == "]") { j += 1 }
                            i = j + 1 < s.count ? j + 2 : s.count
                            continue
                        }
                        depth += 1
                        i += 1
                        skipClassIgnorables()
                        if i < s.count, s[i] == "^" {
                            i += 1
                            skipClassIgnorables()
                        }
                        if i < s.count, s[i] == "]" { i += 1 }
                        continue
                    }
                    if s[i] == "]" {
                        depth -= 1
                        i += 1
                        continue
                    }
                    if depth == 1 { bodyElements += 1 }
                    i += 1
                }
                if depth == 0, !negated, !hasNested, bodyElements == 1,
                   i > classStart + 1, s[i - 1] == "]" {
                    appendSlice(classStart..<(i - 1))
                    out.append("\\x{D800}]")
                } else {
                    appendSlice(classStart..<i)
                }
                continue
            }
            if c == "\\" {
                guard i + 1 < s.count else {
                    out.append("\\")
                    i += 1
                    continue
                }
                let next = s[i + 1]
                switch next {
                case "Q":
                    let bodyStart = i + 2
                    let bodyEnd = scanQuoteEnd(from: bodyStart)
                    let after = bodyEnd < s.count ? bodyEnd + 2 : s.count
                    if bodyStart == bodyEnd {
                        appendSlice(i..<after)
                    } else {
                        // Hex escapes keep regex punctuation and spaces literal even under (?x).
                        for scalar in s[bodyStart..<bodyEnd] {
                            out += "[\\x{\(String(scalar.value, radix: 16))}\\x{D800}]"
                        }
                    }
                    i = after
                case "0":
                    if i + 2 < s.count, isOctal(s[i + 2]) {
                        // ICU octal escapes cap at 0377: 1..3 digits when starting with 0-3, 1..2 with 4-7.
                        let maxDigits = s[i + 2].value <= 0x33 ? 3 : 2
                        var end = i + 3
                        while end < s.count, end - (i + 2) < maxDigits, isOctal(s[end]) { end += 1 }
                        wrapSingle(i..<end)
                        i = end
                    } else {
                        appendSlice(i..<(i + 2))
                        i += 2
                    }
                case "x":
                    if i + 2 < s.count, s[i + 2] == "{" {
                        let end = scanTo("}", from: i + 3)
                        wrapSingle(i..<end)
                        i = end
                    } else if i + 2 < s.count, isHex(s[i + 2]) {
                        var end = i + 3
                        if end < s.count, isHex(s[end]) { end += 1 }
                        wrapSingle(i..<end)
                        i = end
                    } else {
                        appendSlice(i..<(i + 2))
                        i += 2
                    }
                case "N":
                    if i + 2 < s.count, s[i + 2] == "{" {
                        let end = scanTo("}", from: i + 3)
                        wrapSingle(i..<end)
                        i = end
                    } else {
                        appendSlice(i..<(i + 2))
                        i += 2
                    }
                case "u":
                    if i + 6 <= s.count, s[(i + 2)..<(i + 6)].allSatisfy(isHex) {
                        wrapSingle(i..<(i + 6))
                        i += 6
                    } else {
                        appendSlice(i..<(i + 2))
                        i += 2
                    }
                case "U":
                    if i + 10 <= s.count, s[(i + 2)..<(i + 10)].allSatisfy(isHex) {
                        wrapSingle(i..<(i + 10))
                        i += 10
                    } else {
                        appendSlice(i..<(i + 2))
                        i += 2
                    }
                case "p", "P":
                    if i + 2 < s.count, s[i + 2] == "{" {
                        let end = scanTo("}", from: i + 3)
                        appendSlice(i..<end)
                        i = end
                    } else {
                        let end = min(i + 3, s.count)
                        appendSlice(i..<end)
                        i = end
                    }
                case "k":
                    if i + 2 < s.count, s[i + 2] == "<" {
                        let end = scanTo(">", from: i + 3)
                        appendSlice(i..<end)
                        i = end
                    } else {
                        appendSlice(i..<(i + 2))
                        i += 2
                    }
                case "c":
                    let end = min(i + 3, s.count)
                    appendSlice(i..<end)
                    i = end
                default:
                    if !next.isASCII && (next.properties.changesWhenCaseMapped || next.properties.changesWhenCaseFolded) {
                        wrapSingle(i..<(i + 2))
                    } else {
                        appendSlice(i..<(i + 2))
                    }
                    i += 2
                }
                continue
            }
            if c == "(" {
                if i + 1 < s.count, s[i + 1] == "?" {
                    if i + 2 < s.count, s[i + 2] == "#" {
                        let end = scanTo(")", from: i + 3)
                        appendSlice(i..<end)
                        i = end
                        continue
                    }
                    if i + 3 < s.count, s[i + 2] == "<", s[i + 3] != "=", s[i + 3] != "!" {
                        groupFreeSpacing.append(freeSpacing)
                        let end = scanTo(">", from: i + 3)
                        appendSlice(i..<end)
                        i = end
                        continue
                    }
                    if i + 2 < s.count, isASCIILetter(s[i + 2]) || s[i + 2] == "-" {
                        var j = i + 2
                        while j < s.count, isASCIILetter(s[j]) || s[j] == "-" { j += 1 }
                        if j < s.count, s[j] == ")" {
                            applyFlags((i + 2)..<j)
                            appendSlice(i..<(j + 1))
                            i = j + 1
                            continue
                        }
                        if j < s.count, s[j] == ":" {
                            groupFreeSpacing.append(freeSpacing)
                            applyFlags((i + 2)..<j)
                            appendSlice(i..<(j + 1))
                            i = j + 1
                            continue
                        }
                    }
                    groupFreeSpacing.append(freeSpacing)
                    appendSlice(i..<(i + 2))
                    i += 2
                    continue
                }
                groupFreeSpacing.append(freeSpacing)
                out.append("(")
                i += 1
                continue
            }
            if c == ")" {
                if let saved = groupFreeSpacing.popLast() { freeSpacing = saved }
                out.append(")")
                i += 1
                continue
            }
            if c.properties.changesWhenCaseMapped || c.properties.changesWhenCaseFolded {
                wrapSingle(i..<(i + 1))
            } else {
                out.unicodeScalars.append(c)
            }
            i += 1
        }
        return out
    }

    private static func searchRegex(_ text: String, query: CompiledQuery, limit: Int, replacement: String?) -> SearchHits {
        let ns = text as NSString
        let ascii: SearchHits?? = text.utf8.withContiguousStorageIfAvailable { bytes -> SearchHits? in
            guard bytes.allSatisfy({ $0 < 0x80 }), let base = bytes.baseAddress else { return nil }
            var line = 1, lineStart = 0, scanned = 0
            var cachedLineStart = -1, cachedPreview = ""
            return collectRegex(text, ns, query: query, limit: limit, replacement: replacement) { location in
                advanceASCIILines(base: base, count: bytes.count, from: &scanned, to: location, line: &line, lineStart: &lineStart)
                let preview = asciiLinePreview(bytes: bytes, base: base, lineStart: lineStart,
                                               cachedLineStart: &cachedLineStart, cachedPreview: &cachedPreview)
                return (line, lineStart, preview)
            }
        }
        if let hits = ascii ?? nil { return hits }

        var line = 1, lineStart = 0, scanned = 0
        var cachedLineStart = -1, cachedPreview = ""
        let breaks = CharacterSet(charactersIn: "\r\n")
        func nextBreak(from start: Int, to end: Int) -> Int? {
            let found = ns.rangeOfCharacter(from: breaks, options: .literal, range: NSRange(location: start, length: end - start))
            return found.location == NSNotFound ? nil : found.location
        }
        return collectRegex(text, ns, query: query, limit: limit, replacement: replacement) { location in
            while scanned < location, let at = nextBreak(from: scanned, to: location) {
                let next = at + 1 < ns.length ? ns.character(at: at + 1) : nil
                if TeXLineEnd.isLast(ns.character(at: at), next: next) {
                    line += 1
                    lineStart = at + 1
                }
                scanned = at + 1
            }
            scanned = max(scanned, location)
            if lineStart != cachedLineStart {
                let end = nextBreak(from: lineStart, to: ns.length) ?? ns.length
                cachedLineStart = lineStart
                cachedPreview = ns.substring(with: NSRange(location: lineStart, length: end - lineStart))
            }
            return (line, lineStart, cachedPreview)
        }
    }

    /// `locate` gives the line, line start and line preview of a UTF-16
    /// offset; it is asked about kept matches only, in increasing order.
    private static func collectRegex(
        _ text: String,
        _ ns: NSString,
        query: CompiledQuery,
        limit: Int,
        replacement: String?,
        locate: (Int) -> (line: Int, lineStart: Int, preview: String)
    ) -> SearchHits {
        var count = 0
        var found: [SearchMatch] = []
        var replacements: [ReplacementPreview] = []
        forEachReportable(query.regex, text, ns, wholeWord: query.options.wholeWord) { result in
            if count & 0x3FF == 0, Task.isCancelled { return false }
            count += 1
            guard found.count < limit else { return true }
            let range = result.range
            let (line, lineStart, preview) = locate(range.location)
            found.append(SearchMatch(
                line: line,
                column: range.location - lineStart,
                range: range.location..<NSMaxRange(range),
                preview: preview
            ))
            if let replacement {
                // The preview shows a short excerpt: expand only that much of a huge capture.
                let inserted = query.options.regex ? expand(replacement, result, ns, limit: 4096).text : replacement
                replacements.append(self.preview(text, found[found.count - 1].range, inserted: inserted))
            }
            return true
        }
        return SearchHits(count: count, matches: found, replacements: replacements)
    }

    private static func searchASCIICaseSensitive(
        _ bytes: UnsafeBufferPointer<UInt8>,
        needle: [UInt8],
        query: CompiledQuery,
        limit: Int
    ) -> (count: Int, matches: [SearchMatch]) {
        let n = bytes.count, m = needle.count
        guard m > 0, m <= n, let base = bytes.baseAddress else { return (0, []) }
        let firstByte = Int32(needle[0])
        let wholeWord = query.options.wholeWord
        let lastStart = n - m
        var cursor = 0
        var line = 1, lineStartByte = 0, lineStartUTF16 = 0
        var scannedByte = 0, scannedUTF16 = 0
        var cachedLineStart = -1, cachedPreview = ""
        var count = 0
        var found: [SearchMatch] = []

        needle.withUnsafeBufferPointer { needleBuf in
            let needleBase = needleBuf.baseAddress!
            while cursor <= lastStart {
                guard let hit = memchr(base + cursor, firstByte, lastStart - cursor + 1) else { break }
                let pos = UnsafeRawPointer(hit) - UnsafeRawPointer(base)
                if m == 1 || memcmp(base + pos + 1, needleBase + 1, m - 1) == 0 {
                    let end = pos + m
                    let accepted = !wholeWord || matchesWholeWordUTF8(bytes, start: pos, end: end,
                                                                      startsWord: query.asciiStartsWord,
                                                                      endsWord: query.asciiEndsWord)
                    if accepted {
                        if count & 0x3FF == 0, Task.isCancelled { break }
                        count += 1
                        if found.count < limit {
                            var i = scannedByte
                            while i < pos {
                                let b = base[i]
                                if b < 0x80 {
                                    scannedUTF16 += 1
                                    if TeXLineEnd.isLast(UInt16(b), next: i + 1 < n ? UInt16(base[i + 1]) : nil) {
                                        line += 1
                                        lineStartByte = i + 1
                                        lineStartUTF16 = scannedUTF16
                                    }
                                } else if b >= 0xF0 {
                                    scannedUTF16 += 2
                                } else if b >= 0xC0 {
                                    scannedUTF16 += 1
                                }
                                i += 1
                            }
                            scannedByte = pos
                            let preview = asciiLinePreview(bytes: bytes, base: base, lineStart: lineStartByte,
                                                           cachedLineStart: &cachedLineStart, cachedPreview: &cachedPreview)
                            found.append(SearchMatch(
                                line: line,
                                column: scannedUTF16 - lineStartUTF16,
                                range: scannedUTF16..<(scannedUTF16 + m),
                                preview: preview
                            ))
                        }
                    }
                    // A match overlapping a rejected one may still be a whole word.
                    cursor = accepted ? end : pos + 1
                } else {
                    cursor = pos + 1
                }
            }
        }
        return (count, found)
    }

    private static func searchASCIICaseInsensitive(
        _ bytes: UnsafeBufferPointer<UInt8>,
        lowerNeedle: [UInt8],
        query: CompiledQuery,
        limit: Int
    ) -> (count: Int, matches: [SearchMatch]) {
        let n = bytes.count, m = lowerNeedle.count
        guard m > 0, m <= n, let base = bytes.baseAddress else { return (0, []) }
        let firstLower = lowerNeedle[0]
        let firstIsAlpha = firstLower >= 0x61 && firstLower <= 0x7A
        let wholeWord = query.options.wholeWord
        let lastStart = n - m
        var cursor = 0
        var line = 1, lineStart = 0, scanned = 0
        var cachedLineStart = -1, cachedPreview = ""
        var count = 0
        var found: [SearchMatch] = []

        lowerNeedle.withUnsafeBufferPointer { needleBuf in
            let needleBase = needleBuf.baseAddress!
            while cursor <= lastStart {
                let pos: Int
                if firstIsAlpha {
                    var p = cursor
                    while p <= lastStart && (base[p] | 0x20) != firstLower { p += 1 }
                    if p > lastStart { break }
                    pos = p
                } else {
                    guard let hit = memchr(base + cursor, Int32(firstLower), lastStart - cursor + 1) else { break }
                    pos = UnsafeRawPointer(hit) - UnsafeRawPointer(base)
                }
                var matched = true
                var k = 1
                while k < m {
                    if asciiLower(base[pos + k]) != needleBase[k] {
                        matched = false
                        break
                    }
                    k += 1
                }
                if matched {
                    let end = pos + m
                    let accepted = !wholeWord || matchesWholeWordASCII(bytes, start: pos, end: end,
                                                                       startsWord: query.asciiStartsWord,
                                                                       endsWord: query.asciiEndsWord)
                    if accepted {
                        if count & 0x3FF == 0, Task.isCancelled { break }
                        count += 1
                        if found.count < limit {
                            advanceASCIILines(base: base, count: n, from: &scanned, to: pos, line: &line, lineStart: &lineStart)
                            let preview = asciiLinePreview(bytes: bytes, base: base, lineStart: lineStart,
                                                           cachedLineStart: &cachedLineStart, cachedPreview: &cachedPreview)
                            found.append(SearchMatch(
                                line: line,
                                column: pos - lineStart,
                                range: pos..<end,
                                preview: preview
                            ))
                        }
                    }
                    // A match overlapping a rejected one may still be a whole word.
                    cursor = accepted ? end : pos + 1
                } else {
                    cursor = pos + 1
                }
            }
        }
        return (count, found)
    }

    /// Counts the lines TeX ends (`TeXLineEnd`) between `scanned` and `target`.
    @inline(__always)
    private static func advanceASCIILines(
        base: UnsafePointer<UInt8>,
        count: Int,
        from scanned: inout Int,
        to target: Int,
        line: inout Int,
        lineStart: inout Int
    ) {
        while scanned < target {
            if TeXLineEnd.isLast(UInt16(base[scanned]), next: scanned + 1 < count ? UInt16(base[scanned + 1]) : nil) {
                line += 1
                lineStart = scanned + 1
            }
            scanned += 1
        }
    }

    @inline(__always)
    private static func asciiLinePreview(
        bytes: UnsafeBufferPointer<UInt8>,
        base: UnsafePointer<UInt8>,
        lineStart: Int,
        cachedLineStart: inout Int,
        cachedPreview: inout String
    ) -> String {
        if lineStart == cachedLineStart { return cachedPreview }
        var lineEnd = lineStart
        while lineEnd < bytes.count, !TeXLineEnd.isBreak(UInt16(base[lineEnd])) { lineEnd += 1 }
        let preview = String(decoding: bytes[lineStart..<lineEnd], as: UTF8.self)
        cachedLineStart = lineStart
        cachedPreview = preview
        return preview
    }

    @inline(__always)
    private static func asciiLower(_ b: UInt8) -> UInt8 {
        (b >= 0x41 && b <= 0x5A) ? (b | 0x20) : b
    }

    @inline(__always)
    private static func isASCIIWord(_ b: UInt8) -> Bool {
        (b >= 0x61 && b <= 0x7A) || (b >= 0x41 && b <= 0x5A) || (b >= 0x30 && b <= 0x39) || b == 0x5F
    }

    @inline(__always)
    private static func matchesWholeWordASCII(
        _ bytes: UnsafeBufferPointer<UInt8>,
        start: Int,
        end: Int,
        startsWord: Bool,
        endsWord: Bool
    ) -> Bool {
        if startsWord, start > 0, isASCIIWord(bytes[start - 1]) { return false }
        if endsWord, end < bytes.count, isASCIIWord(bytes[end]) { return false }
        return true
    }

    private static func matchesWholeWordUTF8(
        _ bytes: UnsafeBufferPointer<UInt8>,
        start: Int,
        end: Int,
        startsWord: Bool,
        endsWord: Bool
    ) -> Bool {
        if startsWord, start > 0 {
            let prev = bytes[start - 1]
            if prev < 0x80 {
                if isASCIIWord(prev) { return false }
            } else if let s = utf8ScalarBefore(start, in: bytes), isWord(s) {
                return false
            }
        }
        if endsWord, end < bytes.count {
            let next = bytes[end]
            if next < 0x80 {
                if isASCIIWord(next) { return false }
            } else if let s = utf8ScalarAfter(end, in: bytes), isWord(s) {
                return false
            }
        }
        return true
    }

    private static func utf8ScalarBefore(_ offset: Int, in bytes: UnsafeBufferPointer<UInt8>) -> Unicode.Scalar? {
        var start = offset - 1
        while start > 0 && (bytes[start] & 0xC0) == 0x80 { start -= 1 }
        return String(decoding: bytes[start..<offset], as: UTF8.self).unicodeScalars.first
    }

    private static func utf8ScalarAfter(_ offset: Int, in bytes: UnsafeBufferPointer<UInt8>) -> Unicode.Scalar? {
        let first = bytes[offset]
        let len: Int
        if first >= 0xF0 { len = 4 }
        else if first >= 0xE0 { len = 3 }
        else if first >= 0xC0 { len = 2 }
        else { return nil }
        return String(decoding: bytes[offset..<min(offset + len, bytes.count)], as: UTF8.self).unicodeScalars.first
    }

    /// Calls `body` with each match in order until it returns false, without
    /// collecting them. Zero-length matches are dropped: they have nothing to
    /// show or replace. Whole word only checks an edge whose own character is
    /// a word character, so `\section` still matches after a space. After a
    /// rejected match the search resumes inside it where a word can start, so
    /// a whole word that overlaps it is still found.
    private static func forEachReportable(
        _ regex: NSRegularExpression, _ text: String, _ ns: NSString, wholeWord: Bool,
        _ body: (NSTextCheckingResult) -> Bool
    ) {
        var start = 0
        // Transparent bounds: a resumed search still sees the text before it.
        let options: NSRegularExpression.MatchingOptions = [.reportProgress, .withTransparentBounds, .withoutAnchoringBounds]
        // Foundation on Linux declares the block escaping; it is not kept.
        withoutActuallyEscaping(body) { body in
            while start <= ns.length {
                var resume: Int?
                regex.enumerateMatches(in: text, options: options, range: NSRange(location: start, length: ns.length - start)) { result, flags, stop in
                    if flags.contains(.progress) {
                        if Task.isCancelled { stop.pointee = true }
                        return
                    }
                    if Task.isCancelled { stop.pointee = true; return }
                    guard let result, result.range.length > 0 else { return }
                    if wholeWord {
                        let range = result.range
                        let startsWord = scalar(after: range.location, ns).map(isWord) ?? false
                        let endsWord = scalar(before: NSMaxRange(range), ns).map(isWord) ?? false
                        if (startsWord && (scalar(before: range.location, ns).map(isWord) ?? false))
                            || (endsWord && (scalar(after: NSMaxRange(range), ns).map(isWord) ?? false)) {
                            // A new enumeration costs far more than the next match of this one.
                            resume = wordStart(inside: range, ns)
                            if resume != nil { stop.pointee = true }
                            return
                        }
                    }
                    if !body(result) { stop.pointee = true }
                }
                guard let next = resume else { return }
                start = next
            }
        }
    }

    /// The first offset inside `range`, past its start, that is not in the middle of a word: a match
    /// that starts anywhere before it is rejected too.
    private static func wordStart(inside range: NSRange, _ ns: NSString) -> Int? {
        var at = range.location
        while let previous = scalar(after: at, ns) {
            at += UTF16.width(previous)
            guard at < NSMaxRange(range) else { return nil }
            if !isWord(previous) || !(scalar(after: at, ns).map(isWord) ?? false) { return at }
        }
        return nil
    }

    private static func isWord(_ scalar: Unicode.Scalar) -> Bool {
        if scalar == "_" || scalar.properties.isAlphabetic || scalar.properties.numericType != nil {
            return true
        }
        switch scalar.properties.generalCategory {
        case .nonspacingMark, .spacingMark, .enclosingMark:
            return true
        default:
            return false
        }
    }

    private static func scalar(before location: Int, _ ns: NSString) -> Unicode.Scalar? {
        guard location > 0 else { return nil }
        let start = location >= 2 && UTF16.isTrailSurrogate(ns.character(at: location - 1)) ? location - 2 : location - 1
        return ns.substring(with: NSRange(location: start, length: location - start)).unicodeScalars.first
    }

    private static func scalar(after location: Int, _ ns: NSString) -> Unicode.Scalar? {
        guard location < ns.length else { return nil }
        let length = location + 1 < ns.length && UTF16.isLeadSurrogate(ns.character(at: location)) ? 2 : 1
        return ns.substring(with: NSRange(location: location, length: length)).unicodeScalars.first
    }
}
