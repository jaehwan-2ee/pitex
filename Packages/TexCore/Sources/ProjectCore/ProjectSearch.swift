import Foundation

/// Project-wide find/replace engine — ported to
/// `Linux/crates/project-core/src/search.rs`.
public struct SearchOptions: Hashable, Sendable {
    public var query: String
    public var caseSensitive: Bool
    public var wholeWord: Bool
    public var regex: Bool

    public init(query: String, caseSensitive: Bool = false, wholeWord: Bool = false, regex: Bool = false) {
        self.query = query
        self.caseSensitive = caseSensitive
        self.wholeWord = wholeWord
        self.regex = regex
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

public enum ProjectSearchError: Error, Equatable, Sendable {
    case invalidPattern(String)
}

public enum ProjectSearch {
    public static func search(_ text: String, options: SearchOptions) throws -> [SearchMatch] {
        guard let regex = try compile(options) else { return [] }
        let ns = text as NSString
        var line = 1, lineStart = 0, scanned = 0
        var found: [SearchMatch] = []
        for result in reportable(regex, ns, wholeWord: options.wholeWord) {
            let range = result.range
            for index in scanned..<range.location where ns.character(at: index) == 0x0A {
                line += 1
                lineStart = index + 1
            }
            scanned = range.location
            let newline = ns.range(of: "\n", range: NSRange(location: lineStart, length: ns.length - lineStart))
            var preview = ns.substring(with: NSRange(
                location: lineStart,
                length: (newline.location == NSNotFound ? ns.length : newline.location) - lineStart
            ))
            while preview.hasSuffix("\r") { preview.removeLast() }
            found.append(SearchMatch(line: line, column: range.location - lineStart, range: range.location..<NSMaxRange(range), preview: preview))
        }
        return found
    }

    /// Regex mode expands `$1`-style groups; literal mode inserts `replacement` verbatim.
    public static func replaceAll(_ text: String, options: SearchOptions, with replacement: String) throws -> (text: String, count: Int) {
        guard let regex = try compile(options) else { return (text, 0) }
        let ns = text as NSString
        let template = options.regex ? replacement : NSRegularExpression.escapedTemplate(for: replacement)
        let output = NSMutableString(capacity: ns.length)
        var last = 0, count = 0
        for result in reportable(regex, ns, wholeWord: options.wholeWord) {
            output.append(ns.substring(with: NSRange(location: last, length: result.range.location - last)))
            output.append(regex.replacementString(for: result, in: text, offset: 0, template: template))
            last = NSMaxRange(result.range)
            count += 1
        }
        output.append(ns.substring(from: last))
        return (output as String, count)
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

    /// `nil` for an empty query, which finds nothing.
    private static func compile(_ options: SearchOptions) throws -> NSRegularExpression? {
        guard !options.query.isEmpty else { return nil }
        let pattern = options.regex ? options.query : NSRegularExpression.escapedPattern(for: options.query)
        var flags: NSRegularExpression.Options = [.anchorsMatchLines]
        if !options.caseSensitive { flags.insert(.caseInsensitive) }
        do {
            return try NSRegularExpression(pattern: pattern, options: flags)
        } catch {
            throw ProjectSearchError.invalidPattern(error.localizedDescription)
        }
    }

    /// Zero-length matches are dropped: they have nothing to show or replace.
    /// Whole word only checks an edge whose own character is a word character,
    /// so `\section` still matches after a space.
    private static func reportable(_ regex: NSRegularExpression, _ ns: NSString, wholeWord: Bool) -> [NSTextCheckingResult] {
        regex.matches(in: ns as String, range: NSRange(location: 0, length: ns.length)).filter { result in
            let range = result.range
            guard range.length > 0 else { return false }
            guard wholeWord else { return true }
            let startsWord = scalar(after: range.location, ns).map(isWord) ?? false
            let endsWord = scalar(before: NSMaxRange(range), ns).map(isWord) ?? false
            return !((startsWord && (scalar(before: range.location, ns).map(isWord) ?? false))
                || (endsWord && (scalar(after: NSMaxRange(range), ns).map(isWord) ?? false)))
        }
    }

    private static func isWord(_ scalar: Unicode.Scalar) -> Bool {
        scalar == "_" || scalar.properties.isAlphabetic || scalar.properties.numericType != nil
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
