import DocumentSessionCore
import Foundation
import LanguageCore
#if canImport(Darwin)
import Darwin
#elseif canImport(Glibc)
import Glibc
#endif

/// Export Submission Bundle: TeX-aware comment stripping, optional `latexpand`
/// flattening, bundle entry assembly, and zip creation via `/usr/bin/ditto`.
public enum SubmissionBundle {
    public struct Report: Equatable, Sendable {
        public let files: Int
        public let latexpand: Bool
        public let missingFigures: [String]

        public init(files: Int, latexpand: Bool, missingFigures: [String]) {
            self.files = files
            self.latexpand = latexpand
            self.missingFigures = missingFigures
        }
    }

    /// The `.bbl` is older than the bibliography and could not be rebuilt.
    public struct StaleBibliographyError: Error, Equatable {
        public let bbl: String
    }

    /// A file the paper reads could not be read, so the bundle would lack it.
    public struct UnreadableInputError: LocalizedError, Equatable {
        public let path: String
        public var errorDescription: String? { "\(path) could not be read." }
    }

    /// A file the paper reads lies outside the opened project folder and cannot be bundled.
    public struct OutsideRootInputError: LocalizedError, Equatable {
        public let paths: [String]
        public var errorDescription: String? {
            "Cannot export because the paper reads file(s) outside the project folder: \(paths.joined(separator: ", "))."
        }
    }

    /// What TeX itself writes, and the index and bibliography logs.
    private static let generatedRecorderExtensions: Set<String> = [
        "aux", "log", "fls", "fdb_latexmk", "toc", "lof", "lot", "out", "nav", "snm", "vrb",
        "bcf", "blg", "idx", "ilg", "glo", "glg", "acn", "alg",
        "synctex", "xdv", "dvi",
    ]
    /// What BibTeX, makeindex and makeglossaries write for TeX to read: a
    /// bundle typeset without those programs needs it (R12M-05).
    private static let toolOutputExtensions: Set<String> = ["bbl", "ind", "gls", "acr", "nls"]

    /// What the export took from the last build's recorder (`.fls`).
    public enum RecorderState: Equatable, Sendable {
        /// The newest recorder is not older than any source: what it read ships.
        case used
        /// A source changed after the newest recorder, which may name a file
        /// the paper no longer reads or miss one it now reads: only the files
        /// the sources name ship (R11M-05).
        case stale
        /// No recorder: never built, cleaned, or a build command that writes
        /// none. Only the files the sources name ship (R11M-08).
        case absent
    }

    /// The newest of `recorders` there is, unless a file of `sources`
    /// changed after it.
    public static func newestRecorder(_ recorders: [URL], sources: [URL]) -> (recorder: URL?, state: RecorderState) {
        let dated = recorders.compactMap { url in modified(url).map { (url: url, date: $0) } }
        guard let newest = dated.max(by: { $0.date < $1.date }) else { return (nil, .absent) }
        if let newestSource = sources.compactMap(modified).max(), newestSource > newest.date { return (nil, .stale) }
        return (newest.url, .used)
    }

    /// The `INPUT` and `OUTPUT` paths of a recorder, absolute and
    /// standardized, relative ones resolved against the `PWD` line before
    /// them. A `PWD` that is no folder here, or any when the project's builds
    /// run `onDevice` (SSH; the same path may exist here too, R12M-24), is the
    /// device's, where the build ran in the folder `root` mirrors: its paths
    /// move onto `root` (R11M-08).
    private static func recorderPaths(_ fls: String, root: URL, onDevice: Bool) -> (inputs: [String], outputs: Set<String>) {
        let local = URL(fileURLWithPath: root.path, isDirectory: true)
        var directory = URL(fileURLWithPath: "/", isDirectory: true)
        var device: String?
        var inputs: [String] = []
        var outputs = Set<String>()
        func resolve(_ raw: Substring) -> String {
            let path = String(raw)
            if let device, path.hasPrefix(device + "/") {
                return local.appendingPathComponent(String(path.dropFirst(device.count + 1))).standardizedFileURL.path
            }
            return URL(fileURLWithPath: path, relativeTo: directory).standardizedFileURL.path
        }
        for line in fls.split(whereSeparator: \.isNewline) {
            if line.hasPrefix("PWD ") {
                let pwd = URL(fileURLWithPath: String(line.dropFirst(4)), isDirectory: true).standardizedFileURL
                var isDirectory: ObjCBool = false
                if !onDevice, FileManager.default.fileExists(atPath: pwd.path, isDirectory: &isDirectory), isDirectory.boolValue {
                    (directory, device) = (pwd, nil)
                } else {
                    (directory, device) = (local, pwd.path)
                }
            } else if line.hasPrefix("INPUT ") {
                inputs.append(resolve(line.dropFirst(6)))
            } else if line.hasPrefix("OUTPUT ") {
                outputs.insert(resolve(line.dropFirst(7)))
            }
        }
        return (inputs, outputs)
    }

    /// The project files under `root`, or beside the `recorder` itself (a live
    /// build's folder), that this TeX recorder (`.fls`) lists as `INPUT`,
    /// excluding files written as `OUTPUT`, standard generated auxiliary files
    /// and the paper's own `.bbl`, which `bblURL` picks.
    public static func recordedProjectInputs(
        _ fls: String, root: URL, recorder: URL? = nil, onDevice: Bool = false
    ) -> (inputs: [URL], missing: [URL]) {
        let (rawInputs, outputs) = recorderPaths(fls, root: root, onDevice: onDevice)
        let folders = [root, recorder?.deletingLastPathComponent()].compactMap { $0?.resolvingSymlinksInPath().standardizedFileURL }
        let ownBBL = recorder.map { $0.deletingPathExtension().lastPathComponent + ".bbl" }
        var seen = Set<String>()
        var existing: [URL] = []
        var missing: [URL] = []
        for path in rawInputs where !outputs.contains(path) {
            let url = URL(fileURLWithPath: path)
            let resolvedParent = url.deletingLastPathComponent().resolvingSymlinksInPath().standardizedFileURL
            let canonicalURL = resolvedParent.appendingPathComponent(url.lastPathComponent).standardizedFileURL
            guard folders.contains(where: { isInside(canonicalURL, directory: $0) }) else { continue }
            if canonicalURL.lastPathComponent == ownBBL, folders.contains(where: { $0.path == resolvedParent.path }) { continue }
            let lower = canonicalURL.lastPathComponent.lowercased()
            let ext = canonicalURL.pathExtension.lowercased()
            if generatedRecorderExtensions.contains(ext) || lower.hasSuffix(".run.xml") || lower.hasSuffix(".synctex.gz") {
                continue
            }
            guard seen.insert(canonicalURL.path).inserted else { continue }
            if FileManager.default.isReadableFile(atPath: canonicalURL.path) {
                existing.append(canonicalURL)
            } else {
                missing.append(canonicalURL)
            }
        }
        return (existing, missing)
    }

    /// The files a TeX run read, as absolute standardized paths, from its
    /// recorder file (`.fls`, which latexmk writes by default): each
    /// `INPUT` line, relative ones resolved against the `PWD` line before
    /// it, a device's moved onto `root` (see `recorderPaths`).
    public static func recordedInputs(_ fls: String, root: URL, onDevice: Bool = false) -> Set<String> {
        Set(recorderPaths(fls, root: root, onDevice: onDevice).inputs)
    }

    /// What the bundle cannot take from `read`, the files only the
    /// `recorder` names: a tool's output that is not here (an SSH live build
    /// does not fetch every one), and a bibliography (multibib, chapterbib)
    /// whose `.bib` or `.bst` in `files` changed after both BibTeX and the
    /// build behind the `recorder` ran, so it holds the old entries. A latexmk
    /// that needed no TeX run writes only its `.fdb_latexmk`.
    public static func unusableToolOutputs(
        _ read: (inputs: [URL], missing: [URL]), recorder: URL, files: [URL]
    ) -> (absent: [URL], outdated: [URL]) {
        let absent = read.missing.filter { toolOutputExtensions.contains($0.pathExtension.lowercased()) }
        let entries = files.filter { ["bib", "bst"].contains($0.pathExtension.lowercased()) }.compactMap(modified).max()
        let built = [recorder, recorder.deletingPathExtension().appendingPathExtension("fdb_latexmk")].compactMap(modified).max()
        guard let entries, entries > built ?? .distantPast else { return (absent, []) }
        return (absent, read.inputs.filter {
            $0.pathExtension.lowercased() == "bbl" && entries > modified($0) ?? .distantPast
        })
    }

    /// The `\graphicspath` list in force where a figure is included, as far
    /// as its own file tells (graphicx keeps one list, set by any file).
    public enum GraphicsPathInForce: Equatable, Sendable {
        /// The file set none and read no other file before: the list in
        /// force where the file began.
        case inherited
        /// The file set this list and read no other file since.
        case declared([String])
        /// The file read another file since, which may have set one.
        case unknown
    }

    /// One `\includegraphics{name}` and the `\graphicspath` in force there.
    public struct Graphic: Equatable, Sendable {
        public let name: String
        public let graphicsPath: GraphicsPathInForce

        public init(name: String, graphicsPath: GraphicsPathInForce) {
            self.name = name
            self.graphicsPath = graphicsPath
        }
    }

    /// The start of a pgfplots `\addplot`, `\addplot+` or `\addplot3` up to
    /// the keyword (`table`, `file`, `graphics`), with its options.
    private static let addplot = #"\\addplot3?\s*\+?"# + plotOptions + #"\s*(?:plot"# + plotOptions + #"\s*)?"#
    private static let plotOptions = #"(?:\s*\[(?:[^\[\]{}]|\{(?:[^{}]|\{[^{}]*\})*\}|\[[^\[\]]*\])*\])?"#

    /// `\includegraphics` (with a beamer overlay `<2->`), `\includepdf`, an
    /// `overpic` environment and `\addplot graphics` read a figure; a name may
    /// hold a braced part (`{fig.v1}.png`).
    private static let includegraphicsRegex = try? NSRegularExpression(
        pattern: #"(?:\\includegraphics\*?(?:\s*<[^>]*>)?|\\includepdf|\\begin\s*\{overpic\}|"# + addplot
            + #"graphics)(?:\s*\[[^\]]*\])?\s*\{((?:[^{}]|\{[^{}]*\})+)\}"#
    )
    private static let graphicspathRegex = try? NSRegularExpression(pattern: #"\\graphicspath\s*\{((?:\s*\{[^}]*\}\s*)*)\}"#)
    private static let bracedPathRegex = try? NSRegularExpression(pattern: #"\{([^}]+)\}"#)
    /// A class or package read here may set a list too (a thesis class often does).
    private static let readsFileRegex = try? NSRegularExpression(
        pattern: #"\\(?:input|include|subfile|(?:sub)?(?:import|includefrom|inputfrom)|documentclass|usepackage|RequirePackage(?:WithOptions)?|LoadClass(?:WithOptions)?)\b"#
    )

    /// `\begin`, `\begingroup`, `\bgroup` or `{` opens a group and its
    /// closer ends it; an escaped character (`\{`) is neither.
    private static let groupRegex = try? NSRegularExpression(
        pattern: #"\\(begin(?:group)?|bgroup)(?![a-zA-Z])|\\(end(?:group)?|egroup)(?![a-zA-Z])|\\.|(\{)|(\})"#
    )
    /// What follows the `\end` of `\end{document}`.
    private static let documentNameRegex = try? NSRegularExpression(pattern: #"\s*\{\s*document\s*\}"#)

    /// The figures comment-free `source` includes, in source order, each
    /// `\graphicspath` list it sets, and the list in force where it ends,
    /// which the files it reads inherit: for a main file, where its body
    /// ends, before `\end{document}` closes the body's group. A list set
    /// inside any other group (braces, an environment) ends with it.
    public static func graphics(in source: String) -> (
        references: [Graphic], graphicsPaths: [[String]], atEnd: GraphicsPathInForce
    ) {
        enum Event { case figure(String), list([String]), readsFile, open, close(endsDocument: Bool) }
        let source = blankingLiterals(source)
        let text = source as NSString
        let full = NSRange(location: 0, length: text.length)
        func matches(_ regex: NSRegularExpression?, in range: NSRange = full) -> [NSTextCheckingResult] {
            regex?.matches(in: source, range: range) ?? []
        }
        func group(_ match: NSTextCheckingResult) -> String {
            text.substring(with: match.range(at: 1)).trimmingCharacters(in: .whitespacesAndNewlines)
        }
        let lists = matches(graphicspathRegex).map { (match: $0, paths: matches(bracedPathRegex, in: $0.range(at: 1)).map(group)) }
        let groups: [(Int, Event)] = matches(groupRegex).compactMap { match in
            if match.range(at: 1).location != NSNotFound || match.range(at: 3).location != NSNotFound {
                return (match.range.location, .open)
            }
            if match.range(at: 4).location != NSNotFound { return (match.range.location, .close(endsDocument: false)) }
            if match.range(at: 2).location != NSNotFound {
                let rest = NSRange(location: NSMaxRange(match.range), length: text.length - NSMaxRange(match.range))
                let endsDocument = text.substring(with: match.range(at: 2)) == "end"
                    && documentNameRegex?.firstMatch(in: source, options: .anchored, range: rest) != nil
                return (match.range.location, .close(endsDocument: endsDocument))
            }
            return nil
        }
        let events = matches(includegraphicsRegex).map { ($0.range.location, Event.figure(group($0))) }
            + lists.map { ($0.match.range.location, Event.list($0.paths)) }
            + matches(readsFileRegex).map { ($0.range.location, Event.readsFile) }
            + groups
        var inForce = GraphicsPathInForce.inherited
        var outer: [GraphicsPathInForce] = []
        var bodyEnd: GraphicsPathInForce?
        var references: [Graphic] = []
        for (_, event) in events.sorted(by: { $0.0 < $1.0 }) {
            switch event {
            case let .figure(name): references.append(Graphic(name: name, graphicsPath: inForce))
            case let .list(paths): inForce = .declared(paths)
            case .readsFile: inForce = .unknown
            case .open: outer.append(inForce)
            case let .close(endsDocument):
                if endsDocument, bodyEnd == nil { bodyEnd = inForce }
                // A group this file did not open began in another file.
                inForce = outer.popLast() ?? .unknown
            }
        }
        return (references, lists.map(\.paths), bodyEnd ?? (outer.isEmpty ? inForce : .unknown))
    }

    /// `text` with the printed text of inline literal commands blanked, so
    /// a command shown there names no file. Lengths and line breaks stay.
    static func blankingLiterals(_ text: String) -> String {
        var bytes = Array(text.utf8)
        var i = 0
        while i < bytes.count {
            guard bytes[i] == 0x5C else { i += 1; continue } // '\'
            var end = i + 1
            while end < bytes.count, (0x41...0x5A).contains(bytes[end]) || (0x61...0x7A).contains(bytes[end]) { end += 1 }
            let lineEnd = TeXSourceScan.contentEnd(bytes, from: i)
            guard let literalEnd = literalSpanEnd(bytes, name: (i + 1)..<end, lineEnd: lineEnd) else {
                i = max(end, i + 2)
                continue
            }
            // Multi-byte characters stay whole; none can start a command.
            for k in end..<literalEnd where bytes[k] < 0x80 && bytes[k] != 0x0A && bytes[k] != 0x0D { bytes[k] = 0x20 }
            i = literalEnd
        }
        return String(decoding: bytes, as: UTF8.self)
    }

    /// The end of an inline literal command's argument on the current line,
    /// combining `TeXSourceScan.literalEnd` with `\Verb`, `\mintinline`, `\path`,
    /// `\nolinkurl`, `\doi`, `\url`, and the URL argument of `\href`.
    static func literalSpanEnd(_ bytes: [UInt8], name: Range<Int>, lineEnd: Int) -> Int? {
        if let end = TeXSourceScan.literalEnd(bytes, name: name) {
            return end
        }
        guard !name.isEmpty else { return nil }
        let cmd = String(decoding: bytes[name], as: UTF8.self)
        var i = name.upperBound

        func skipBlanks() {
            while i < lineEnd, bytes[i] == 0x20 || bytes[i] == 0x09 { i += 1 }
        }
        func skipBracketGroup() -> Bool {
            guard i < lineEnd, bytes[i] == 0x5B else { return true } // '['
            var depth = 0
            i += 1
            while i < lineEnd, depth > 0 || bytes[i] != 0x5D {
                if bytes[i] == 0x7B { depth += 1 }
                else if bytes[i] == 0x7D, depth > 0 { depth -= 1 }
                i += 1
            }
            guard i < lineEnd else { return false }
            i += 1
            return true
        }
        func scanBracedGroup() -> Int? {
            guard i < lineEnd, bytes[i] == 0x7B else { return nil } // '{'
            var depth = 0
            while i < lineEnd {
                if bytes[i] == 0x5C, i + 1 < lineEnd {
                    i += 2
                    continue
                }
                if bytes[i] == 0x7B { depth += 1 }
                else if bytes[i] == 0x7D {
                    depth -= 1
                    if depth == 0 { return i + 1 }
                }
                i += 1
            }
            return lineEnd
        }
        func scanDelimited(allowBraces: Bool) -> Int? {
            guard i < lineEnd else { return nil }
            if allowBraces, bytes[i] == 0x7B {
                return scanBracedGroup()
            }
            let open = i
            var width = 1
            if bytes[open] >= 0xC0 {
                while open + width < lineEnd, width < 4, bytes[open + width] & 0xC0 == 0x80 { width += 1 }
            }
            i += width
            while i < lineEnd {
                if i + width <= lineEnd, bytes[i..<(i + width)].elementsEqual(bytes[open..<(open + width)]) {
                    return i + width
                }
                i += 1
            }
            return lineEnd
        }

        switch cmd {
        case "Verb":
            if i < lineEnd, bytes[i] == 0x2A { i += 1 } // '*'
            skipBlanks()
            guard skipBracketGroup() else { return nil }
            skipBlanks()
            return scanDelimited(allowBraces: false)
        case "mintinline":
            if i < lineEnd, bytes[i] == 0x2A { i += 1 } // '*'
            skipBlanks()
            guard skipBracketGroup() else { return nil }
            skipBlanks()
            guard let afterLang = scanBracedGroup() else { return nil }
            i = afterLang
            skipBlanks()
            return scanDelimited(allowBraces: true)
        case "url", "nolinkurl":
            return scanDelimited(allowBraces: true)
        case "doi", "href":
            return scanBracedGroup()
        default:
            return nil
        }
    }

    /// The files `\includegraphics{name}` can read, relative to the same root
    /// as `mainDirectory`: under each `\graphicspath` list that may be in
    /// force, the first candidate `exists` accepts in pdfTeX's and in XeTeX's
    /// order. Neither the engine nor the list is known for certain here, so
    /// every file a build could read ships.
    public static func graphicFiles(
        _ name: String,
        mainDirectory: String,
        graphicsPaths: [[String]],
        searchPrefixes: [String] = [],
        exists: (String) -> Bool
    ) -> [String] {
        var found: [String] = []
        for list in graphicsPaths {
            for extensions in [TeXLookupOrder.pdfTeXGraphicExtensions, TeXLookupOrder.xeTeXGraphicExtensions] {
                let candidates = TeXLookupOrder.graphicCandidates(
                    name, mainDirectory: mainDirectory, graphicsPaths: list, extensions: extensions, searchPrefixes: searchPrefixes
                )
                if let file = candidates.first(where: exists), !found.contains(file) { found.append(file) }
            }
        }
        return found
    }

    /// A file that the import package reads: `name` includes `path`, which
    /// extends the current import path when `isRelative` (`\subimport`).
    public struct Import: Equatable, Sendable {
        public let isRelative: Bool
        public let path: String
        public let name: String
    }

    private static let importRegex = try? NSRegularExpression(
        pattern: #"\\(sub)?(?:import|includefrom|inputfrom)\b\*?\s*\{([^}]*)\}\s*\{([^}]+)\}"#
    )
    private static let styleRegexes: [(NSRegularExpression?, String)] = [
        (try? NSRegularExpression(pattern: #"\\(?:usepackage|RequirePackage(?:WithOptions)?)(?:\s*\[[^\]]*\])?\s*\{([^}]+)\}"#), "sty"),
        (try? NSRegularExpression(pattern: #"\\(?:documentclass|LoadClass(?:WithOptions)?)(?:\s*\[[^\]]*\])?\s*\{([^}]+)\}"#), "cls"),
        (try? NSRegularExpression(pattern: #"\\bibliographystyle\s*\{([^}]+)\}"#), "bst"),
    ]

    /// `\InputIfFileExists{name}` and `\IfFileExists{name}`: the paper
    /// takes another branch when `name` is not shipped.
    private static let conditionalRegex = try? NSRegularExpression(
        pattern: #"\\(?:InputIfFileExists|IfFileExists)\*?\s*\{([^}]+)\}"#
    )

    /// Files the build prints as written: listings and verbatim inputs.
    private static let listingRegex = try? NSRegularExpression(
        pattern: #"\\(?:lstinputlisting|verbatiminput\*?|[BL]?VerbatimInput\*?)(?:\s*\[[^\]]*\])?\s*\{([^}]+)\}|\\inputminted(?:\s*\[[^\]]*\])?\s*\{[^}]*\}\s*\{([^}]+)\}"#
    )
    /// A glossary file glossaries reads as TeX input.
    private static let glossaryRegex = try? NSRegularExpression(
        pattern: #"\\loadglsentries(?:\s*\[[^\]]*\])?\s*\{([^}]+)\}"#
    )
    /// Data files pgfplotstable, csvsimple, pgfplots and datatool read. A
    /// `\addplot table` with a line break or a `\` in its braces holds the
    /// data itself, or a macro (R12M-25).
    private static let dataRegexes = [
        #"\\(?:pgfplotstable(?:typeset|read)|csv(?:autotabular|reader))\*?(?:\s*\[[^\]]*\])?\s*\{([^}]+)\}"#,
        addplot + #"(?:table|file)"# + plotOptions + #"\s*(?:from\s*)?\{([^{}\\\r\n]+)\}"#,
        #"\\DTLload(?:raw)?db"# + plotOptions + #"\s*\{[^{}]*\}\s*\{([^{}]+)\}"#,
    ].map { try? NSRegularExpression(pattern: $0) }

    /// The imports, the `.sty`/`.cls`/`.bst` names, the literal names a
    /// conditional input tests, the listings, glossary files and data files
    /// written in `source`.
    public static func references(in source: String) -> (
        imports: [Import], styles: [(name: String, ext: String)], conditionals: [String],
        listings: [String], glossaries: [String], data: [String]
    ) {
        // A list may break its lines with `%`, which `stripComments` keeps.
        let stripped = blankingLiterals(stripComments(source))
            .replacingOccurrences(of: "%\r\n", with: "\n").replacingOccurrences(of: "%\n", with: "\n")
        let text = stripped as NSString
        let full = NSRange(location: 0, length: text.length)
        func group(_ match: NSTextCheckingResult, _ index: Int) -> String {
            text.substring(with: match.range(at: index)).trimmingCharacters(in: .whitespacesAndNewlines)
        }
        let imports = (importRegex?.matches(in: stripped, range: full) ?? []).map { match in
            let path = group(match, 2)
            let file = group(match, 3)
            let name = path.isEmpty || path.hasSuffix("/") ? path + file : path + "/" + file
            return Import(isRelative: match.range(at: 1).location != NSNotFound, path: path, name: name)
        }
        let styles = styleRegexes.flatMap { regex, ext in
            (regex?.matches(in: stripped, range: full) ?? []).flatMap { match in
                group(match, 1).split(separator: ",")
                    .map { (name: $0.trimmingCharacters(in: .whitespacesAndNewlines), ext: ext) }
            }
        }
        // `#1` or `\jobname` is only known after expansion.
        let conditionals = (conditionalRegex?.matches(in: stripped, range: full) ?? []).map { group($0, 1) }
            .filter { !$0.isEmpty && !$0.contains("#") && !$0.contains("\\") }
        let listings = (listingRegex?.matches(in: stripped, range: full) ?? []).map { match in
            group(match, match.range(at: 1).location == NSNotFound ? 2 : 1)
        }
        let glossaries = (glossaryRegex?.matches(in: stripped, range: full) ?? []).map { group($0, 1) }
        let data = dataRegexes.flatMap { ($0?.matches(in: stripped, range: full) ?? []).map { group($0, 1) } }
        return (imports, styles, conditionals, listings, glossaries, data)
    }

    static let verbatimEnvs: Set<String> = [
        "verbatim", "verbatim*", "Verbatim", "Verbatim*", "BVerbatim", "BVerbatim*", "LVerbatim", "LVerbatim*",
        "SaveVerbatim", "lstlisting", "lstlisting*", "minted", "comment",
        "luacode", "luacode*", "filecontents", "filecontents*", "tcblisting", "tcblisting*", "alltt",
    ]

    private static let verbatimDeclarationRegex = try? NSRegularExpression(
        pattern: #"\\(?:lstnewenvironment|DefineVerbatimEnvironment|RecustomVerbatimEnvironment|newtcblisting|DeclareTCBListing)\s*(?:\[[^\]]*\])?\s*\{\s*([^{}\s]+)\s*\}"#
    )
    private static let newmintedRegex = try? NSRegularExpression(
        pattern: #"\\newminted\s*(?:\[\s*([^\]]*?)\s*\])?\s*\{\s*([^{}\s]+)\s*\}"#
    )

    /// The verbatim environments `text` declares, as the Rust port's
    /// `verbatim_declaration` reads them: `\lstnewenvironment{name}`,
    /// fancyvrb's and tcolorbox's, and `\newminted[name]{lang}` (`name`, or
    /// `langcode`, each with its starred form).
    static func declaredVerbatimEnvironments(in text: String) -> Set<String> {
        let full = NSRange(location: 0, length: (text as NSString).length)
        func group(_ match: NSTextCheckingResult, _ index: Int) -> String? {
            match.range(at: index).location == NSNotFound ? nil : (text as NSString).substring(with: match.range(at: index))
        }
        var names = Set((verbatimDeclarationRegex?.matches(in: text, range: full) ?? []).compactMap { group($0, 1) })
        for match in newmintedRegex?.matches(in: text, range: full) ?? [] {
            let name = group(match, 1).flatMap { $0.isEmpty ? nil : $0 } ?? (group(match, 2) ?? "") + "code"
            names.formUnion([name, name + "*"])
        }
        return names
    }

    /// The verbatim environments the project's sources and local styles
    /// declare, so a body in another file keeps its `%` lines (R11M-07).
    private static func declaredVerbatimEnvironments(in files: [URL]) -> Set<String> {
        var names = Set<String>()
        for url in files where ["tex", "sty", "cls"].contains(url.pathExtension.lowercased()) {
            guard let data = try? Data(contentsOf: url.resolvingSymlinksInPath()) else { continue }
            names.formUnion(declaredVerbatimEnvironments(in: String(decoding: data, as: UTF8.self)))
        }
        return names
    }

    /// What may make a `%` print where `stripComments` sees a comment: a
    /// short verbatim character (shortvrb, fancyvrb, listings), a command or
    /// environment that reads verbatim text (minted, newverbs, a `v` argument,
    /// `\endverbatim` in a definition), and a new catcode for `%` (R12M-06). The
    /// same list as `submission.rs`.
    private static let printedPercentRegex = try? NSRegularExpression(
        pattern: #"\\(?:(?:Make|Delete|Define|Undefine)ShortVerb|lst(?:Make|Delete)ShortInline|newmint(?:inline)?|(?:new|renew|provide)verbcommand|end(?:verbatim|Verbatim|alltt)|VerbatimEnvironment|dospecials|@sanitize)(?:[^a-zA-Z@]|$)"#
            + #"|\\catcode\s*(?:`\\?%|37(?:[^0-9]|$)|"25(?:[^0-9A-F]|$)|'45(?:[^0-7]|$))|\\@makeother\s*\{?\s*\\%"#
            + #"|\\(?:New|Renew|Provide|Declare)(?:DocumentCommand|DocumentEnvironment|(?:Total)?TCBox)\s*(?:\[[^\]]*\]\s*)?\{?\s*\\?[^\s{}\[\\]+\s*\}?\s*\{(?:[^{}v]|\{(?:[^{}]|\{[^{}]*\})*\})*v"#
    )

    /// A `%` between two texts on one line.
    private static let percentInLineRegex = try? NSRegularExpression(
        pattern: #"(?m)^[ \t]*(?:[^\\%\s]|\\.)(?:[^\\%\r\n]|\\.)*%[ \t]*\S"#
    )

    /// Whether some source among `files` may print a `%` this code would take
    /// for a comment, in its own text or in another file's. Then only TeX can
    /// tell which `%` starts a comment, and every source must ship as written.
    /// A copy of a style TeX's own tree has says nothing about the paper: the
    /// styles of that tree change catcodes for their own use, as the `.bbl` of
    /// a REVTeX paper and each label of a Matplotlib `.pgf` figure do.
    private static func mayPrintPercent(_ files: [URL], printed: Set<URL> = [], verbatimEnvironments: Set<String>, path: String) -> Bool {
        let bodies = try? NSRegularExpression(pattern: #"\\begin\s*\{("#
            + verbatimEnvs.union(verbatimEnvironments).map(NSRegularExpression.escapedPattern).joined(separator: "|")
            + #")\}[\s\S]*?\\end\s*\{\1\}"#)
        func matches(_ regex: NSRegularExpression?, _ text: String) -> Bool {
            regex?.firstMatch(in: text, range: NSRange(location: 0, length: (text as NSString).length)) != nil
        }
        let textless = citationFreeExtensions.union(["bib", "bst"])
        for url in files where !printed.contains(url) && !textless.contains(url.pathExtension.lowercased()) {
            guard let data = try? Data(contentsOf: url.resolvingSymlinksInPath()) else { continue }
            let text = String(decoding: data, as: UTF8.self)
            // Most sources name none of these at all.
            guard matches(printedPercentRegex, text) else { continue }
            let code = NSMutableString(string: stripComments(text, verbatimEnvironments: verbatimEnvironments))
            _ = bodies?.replaceMatches(in: code, range: NSRange(location: 0, length: code.length), withTemplate: "")
            guard matches(printedPercentRegex, blankingLiterals(code as String)) else { continue }
            if ["sty", "cls"].contains(url.pathExtension.lowercased()), isInTeXTree(url.lastPathComponent, path: path) { continue }
            return true
        }
        return false
    }

    /// Whether TeX's own tree has `name`; the search does not start in the project.
    /// shortcut: a personal style also installed under TEXMFHOME counts as TeX's.
    private static func isInTeXTree(_ name: String, path: String) -> Bool {
        guard let kpsewhich = executable("kpsewhich", path: path) else { return false }
        let process = Process()
        process.executableURL = kpsewhich
        process.arguments = ["-format=tex", "--", name]
        process.currentDirectoryURL = FileManager.default.temporaryDirectory
        process.standardInput = FileHandle.nullDevice
        process.standardOutput = FileHandle.nullDevice
        process.standardError = FileHandle.nullDevice
        guard (try? process.run()) != nil else { return false }
        process.waitUntilExit()
        return process.terminationStatus == 0
    }

    /// TeX-aware, idempotent comment stripper:
    /// - Keeps `%!TEX` / `% !TeX` magic comments at the top of the file.
    /// - Drops whole-line comments (including their line ending).
    /// - Replaces trailing `% text` with `%` (preserving end-of-line space suppression).
    /// - Honours odd/even backslashes before `%`.
    /// - Leaves verbatim/Verbatim/lstlisting/minted/comment environments and
    ///   `verbatimEnvironments`, `\verb`, `\lstinline`, and the URL argument
    ///   of `\url`/`\href`, also where its braces run on to later lines, untouched.
    public static func stripComments(_ source: String, verbatimEnvironments: Set<String> = []) -> String {
        let bytes = Array(source.utf8)
        let n = bytes.count
        var out: [UInt8] = []
        out.reserveCapacity(n)

        var i = 0
        var atTop = true
        var verbatimEnd: [UInt8]? = nil
        // The `{` a URL-like argument left open at the end of an earlier line.
        var braceDepth = 0

        /// The braces a `\url{`-like argument from `name` leaves open at `end`.
        func openBraces(name: Range<Int>, end: Int) -> Int {
            guard ["url", "nolinkurl", "path", "href", "doi"].contains(String(decoding: bytes[name], as: UTF8.self)) else { return 0 }
            var k = name.upperBound
            while k < end, bytes[k] == 0x20 || bytes[k] == 0x09 { k += 1 }
            guard k < end, bytes[k] == 0x7B else { return 0 }
            var depth = 0
            while k < end {
                if bytes[k] == 0x5C { k += 2; continue }
                if bytes[k] == 0x7B { depth += 1 } else if bytes[k] == 0x7D { depth -= 1 }
                k += 1
            }
            return max(depth, 0)
        }

        func matchEnvCommand(at pos: Int, keyword: [UInt8]) -> (name: String, end: Int)? {
            var p = pos
            guard p < n, bytes[p] == 0x5C else { return nil } // '\'
            p += 1
            guard p + keyword.count <= n else { return nil }
            for k in 0..<keyword.count where bytes[p + k] != keyword[k] { return nil }
            p += keyword.count
            while p < n, bytes[p] == 0x20 || bytes[p] == 0x09 { p += 1 }
            guard p < n, bytes[p] == 0x7B else { return nil } // '{'
            p += 1
            let nameStart = p
            while p < n, bytes[p] != 0x7D, bytes[p] != 0x0A, bytes[p] != 0x0D { p += 1 }
            guard p < n, bytes[p] == 0x7D else { return nil } // '}'
            let name = String(decoding: bytes[nameStart..<p], as: UTF8.self)
            return (name, p + 1)
        }

        func isMagicComment(_ line: ArraySlice<UInt8>) -> Bool {
            var p = line.startIndex
            while p < line.endIndex, line[p] == 0x20 || line[p] == 0x09 { p += 1 }
            guard p < line.endIndex, line[p] == 0x25 else { return false } // '%'
            p += 1
            while p < line.endIndex, line[p] == 0x20 || line[p] == 0x09 { p += 1 }
            let prefix = "!tex"
            var q = p
            for ch in prefix.utf8 {
                guard q < line.endIndex else { return false }
                let b = line[q]
                let lower = (0x41...0x5A).contains(b) ? b + 32 : b
                if lower != ch { return false }
                q += 1
            }
            return true
        }

        let beginBytes = Array("begin".utf8)
        let endBytes = Array("end".utf8)

        while i < n {
            // Find current line bounds [lineStart, contentEnd) and line ending [contentEnd, lineEnd).
            let lineStart = i
            let contentEnd = TeXSourceScan.contentEnd(bytes, from: i)
            let lineEnd = contentEnd + TeXSourceScan.lineBreakLength(bytes, at: contentEnd)

            if verbatimEnd == nil, atTop, isMagicComment(bytes[lineStart..<contentEnd]) {
                out.append(contentsOf: bytes[lineStart..<lineEnd])
                i = lineEnd
                continue
            }

            // Scan line character by character.
            var p = lineStart
            var lineOut: [UInt8] = []
            var onlyWhitespaceBeforeComment = true
            var dropWholeLine = false

            if braceDepth > 0, verbatimEnd == nil {
                while p < contentEnd, braceDepth > 0 {
                    if bytes[p] == 0x5C, p + 1 < contentEnd {
                        lineOut.append(contentsOf: bytes[p...(p + 1)])
                        p += 2
                        continue
                    }
                    if bytes[p] == 0x7B { braceDepth += 1 } else if bytes[p] == 0x7D { braceDepth -= 1 }
                    lineOut.append(bytes[p])
                    p += 1
                }
                onlyWhitespaceBeforeComment = false
            }

            while p < contentEnd {
                if let targetEnd = verbatimEnd {
                    if let (name, nextPos) = matchEnvCommand(at: p, keyword: endBytes),
                       Array(name.utf8) == targetEnd {
                        lineOut.append(contentsOf: bytes[p..<nextPos])
                        p = nextPos
                        verbatimEnd = nil
                        onlyWhitespaceBeforeComment = false
                        continue
                    }
                    lineOut.append(bytes[p])
                    p += 1
                    onlyWhitespaceBeforeComment = false
                    continue
                }

                let b = bytes[p]
                if b == 0x5C { // '\'
                    // Check \begin{verbatim...}
                    if let (name, nextPos) = matchEnvCommand(at: p, keyword: beginBytes),
                       verbatimEnvs.contains(name) || verbatimEnvironments.contains(name) {
                        lineOut.append(contentsOf: bytes[p..<nextPos])
                        p = nextPos
                        verbatimEnd = Array(name.utf8)
                        onlyWhitespaceBeforeComment = false
                        atTop = false
                        continue
                    }
                    // Check inline literal commands (\verb, \Verb, \lstinline, \mintinline, \url, \href, \path, \nolinkurl, \doi).
                    var nameEnd = p + 1
                    while nameEnd < contentEnd, (0x41...0x5A).contains(bytes[nameEnd]) || (0x61...0x7A).contains(bytes[nameEnd]) {
                        nameEnd += 1
                    }
                    if let q = literalSpanEnd(bytes, name: (p + 1)..<nameEnd, lineEnd: contentEnd) {
                        lineOut.append(contentsOf: bytes[p..<q])
                        if q == contentEnd { braceDepth = openBraces(name: (p + 1)..<nameEnd, end: q) }
                        p = q
                        onlyWhitespaceBeforeComment = false
                        atTop = false
                        continue
                    }
                    // Count consecutive backslashes.
                    var runEnd = p
                    while runEnd < contentEnd, bytes[runEnd] == 0x5C { runEnd += 1 }
                    let count = runEnd - p
                    lineOut.append(contentsOf: bytes[p..<runEnd])
                    p = runEnd
                    onlyWhitespaceBeforeComment = false
                    atTop = false
                    // Odd backslash count escapes the following '%' (or any char).
                    if count % 2 == 1, p < contentEnd, bytes[p] == 0x25 {
                        lineOut.append(bytes[p])
                        p += 1
                    }
                    continue
                }

                if b == 0x25 { // '%'
                    if onlyWhitespaceBeforeComment {
                        dropWholeLine = true
                    } else {
                        lineOut.append(0x25) // keep '%' to preserve space suppression
                    }
                    break
                }

                if b != 0x20 && b != 0x09 {
                    onlyWhitespaceBeforeComment = false
                    atTop = false
                }
                lineOut.append(b)
                p += 1
            }

            if !dropWholeLine {
                out.append(contentsOf: lineOut)
                out.append(contentsOf: bytes[contentEnd..<lineEnd])
            }
            i = lineEnd
        }

        return String(decoding: out, as: UTF8.self)
    }

    /// The folder the live preview's build of `main` writes to:
    /// `.pitex-live/<rel-dir>/<stem>`. Both URLs are standardized.
    private static func liveDirectory(main: URL, root: URL) -> URL {
        var live = root.appendingPathComponent(".pitex-live", isDirectory: true)
        let mainDir = main.deletingLastPathComponent().path
        let rootPrefix = root.path.hasSuffix("/") ? root.path : root.path + "/"
        if mainDir.hasPrefix(rootPrefix) {
            live = live.appendingPathComponent(String(mainDir.dropFirst(rootPrefix.count)), isDirectory: true)
        }
        return live.appendingPathComponent(main.deletingPathExtension().lastPathComponent, isDirectory: true)
    }

    /// Where `file` lies for the paper: what a live build left in its own
    /// folder is read beside `main` by a plain TeX run (R12M-05).
    private static func place(of file: URL, main: URL, root: URL) -> URL {
        let live = liveDirectory(main: main, root: root)
        guard isInside(file, directory: live) else { return file }
        return main.deletingLastPathComponent().appendingPathComponent(String(file.path.dropFirst(live.path.count + 1)))
    }

    /// Finds the newest `<stem>.bbl` next to `main` or in
    /// `.pitex-live/<rel-dir>/<stem>/<stem>.bbl` that is not older than
    /// `main` or any input in `files` that can change it: any source the
    /// paper reads (`.tex`, `.tikz`, `.dtx`, a style or class) can hold a
    /// citation, a `.bib` or `.bst` the entries. Figures and generated figure
    /// sources (`.pdf_tex`, `.pgf`) cannot.
    /// When every candidate is, rebuilds the newest: its references would
    /// silently replace the edited ones, and latexmk keeps it when only the
    /// `.bib`'s time changed.
    public static func bblURL(main: URL, root: URL, files: [URL], path: String) throws -> URL? {
        let mainStd = main.resolvingSymlinksInPath().standardizedFileURL
        let rootStd = root.resolvingSymlinksInPath().standardizedFileURL
        let rootPrefix = rootStd.path.hasSuffix("/") ? rootStd.path : rootStd.path + "/"
        func insideRoot(_ url: URL) -> Bool {
            guard FileManager.default.isReadableFile(atPath: url.path) else { return false }
            let resolved = url.resolvingSymlinksInPath().standardizedFileURL.path
            return resolved.hasPrefix(rootPrefix)
        }
        let stem = mainStd.deletingPathExtension().lastPathComponent
        let beside = mainStd.deletingLastPathComponent().appendingPathComponent("\(stem).bbl")
        let live = liveDirectory(main: mainStd, root: rootStd).appendingPathComponent("\(stem).bbl")
        let candidates = [beside, live].filter(insideRoot)
            .sorted { (modified($0) ?? .distantPast) > (modified($1) ?? .distantPast) }
        let inputs = [main] + files.filter { !citationFreeExtensions.contains($0.pathExtension.lowercased()) }
        let sources = inputs.filter { !["bib", "bst"].contains($0.pathExtension.lowercased()) }
        let bibInputs = inputs.filter { ["bib", "bst"].contains($0.pathExtension.lowercased()) }
        guard let newestInput = inputs.compactMap(modified).max() else { return candidates.first }
        if let fresh = candidates.first(where: { modified($0).map { $0 >= newestInput } ?? false }) { return fresh }
        guard let newest = candidates.first else { return nil }
        let newestTeX = sources.compactMap(modified).max()
        let newestBib = bibInputs.compactMap(modified).max()
        if isHandEditedAndCurrent(newest, newestTeX: newestTeX, newestBib: newestBib) {
            return newest
        }
        guard let staged = rebuildBBL(newest, mainDirectory: mainStd.deletingLastPathComponent(), newestTeX: newestTeX, path: path) else {
            throw StaleBibliographyError(bbl: beside.lastPathComponent)
        }
        return staged
    }

    /// True when `bbl` was hand-edited after the `.blg` that produced it, no
    /// `.bib`/`.bst` changed since, the last LaTeX run finished after `newestTeX`,
    /// and every `\citation` in its `.aux` is already defined in `bbl`.
    private static func isHandEditedAndCurrent(_ bbl: URL, newestTeX: Date?, newestBib: Date?) -> Bool {
        let stem = bbl.deletingPathExtension()
        guard let bblMod = modified(bbl),
              let blgMod = modified(stem.appendingPathExtension("blg")),
              bblMod > blgMod else { return false }
        if let newestBib, newestBib > bblMod { return false }
        guard let auxURL = Optional(stem.appendingPathExtension("aux")),
              let aux = try? String(contentsOf: auxURL, encoding: .utf8),
              aux.contains("\\@abspage@last") else { return false }
        if let newestTeX, (modified(auxURL) ?? .distantPast) < newestTeX { return false }
        guard let bblText = try? String(contentsOf: bbl, encoding: .utf8) else { return false }
        var auxTexts = [aux]
        for line in aux.components(separatedBy: .newlines) where line.hasPrefix("\\@input{") && line.hasSuffix("}") {
            let chapter = String(line.dropFirst("\\@input{".count).dropLast())
            guard let chapAux = try? String(contentsOf: bbl.deletingLastPathComponent().appendingPathComponent(chapter), encoding: .utf8) else {
                return false
            }
            auxTexts.append(chapAux)
        }
        let combinedAux = auxTexts.joined(separator: "\n")
        guard let citeRegex = try? NSRegularExpression(pattern: #"\\citation\{([^}]+)\}"#) else { return false }
        let nsAux = combinedAux as NSString
        for match in citeRegex.matches(in: combinedAux, range: NSRange(location: 0, length: nsAux.length)) {
            let keys = nsAux.substring(with: match.range(at: 1)).split(separator: ",")
                .map { $0.trimmingCharacters(in: .whitespacesAndNewlines) }
            for key in keys where !key.isEmpty && key != "*" {
                if !bblText.contains("{\(key)}") { return false }
            }
        }
        return true
    }

    private static func isStagedBBL(_ url: URL) -> Bool {
        let tempRoot = FileManager.default.temporaryDirectory.resolvingSymlinksInPath().standardizedFileURL.path
        let prefix = tempRoot.hasSuffix("/") ? tempRoot : tempRoot + "/"
        let std = url.resolvingSymlinksInPath().standardizedFileURL
        guard std.path.hasPrefix(prefix) else { return false }
        return std.deletingLastPathComponent().lastPathComponent.hasPrefix("pitex-bbl-")
    }

    /// What the paper reads that holds no citation: every other input in
    /// the resolved graph counts, whatever its extension. A tool's output is
    /// written from the sources, often after the `.bbl`.
    private static let citationFreeExtensions = figureExtensions.union(["pdf_tex", "pgf"]).union(toolOutputExtensions)

    /// Reruns the program that wrote `bbl` (its `.blg` names it) on the last
    /// build's output beside it. Works in a private staging directory and returns
    /// the staged `.bbl` URL without modifying the project's `.bbl` on disk.
    /// Nil when the program is neither plain BibTeX nor Biber, whose options
    /// are unknown, when the last build did not finish or predates `newestTeX`,
    /// the newest source, whose citations it then may lack, or when the run fails.
    private static func rebuildBBL(_ bbl: URL, mainDirectory: URL, newestTeX: Date?, path: String) -> URL? {
        let fm = FileManager.default
        let stem = bbl.deletingPathExtension()
        guard let log = try? Data(contentsOf: stem.appendingPathExtension("blg")) else { return nil }
        let firstLine = String(decoding: log.prefix { $0 != 0x0A && $0 != 0x0D }, as: UTF8.self)
        let tool: String, input: String
        if firstLine.hasPrefix("This is BibTeX,") {
            (tool, input) = ("bibtex", "aux")
        } else if firstLine.contains("This is Biber") {
            (tool, input) = ("biber", "bcf")
        } else {
            return nil
        }
        // Without the end marker the run stopped early, so citations may be missing.
        guard let exe = executable(tool, path: path),
              let aux = try? String(contentsOf: stem.appendingPathExtension("aux"), encoding: .utf8),
              aux.contains("\\@abspage@last") else { return nil }
        if let newestTeX, (modified(stem.appendingPathExtension(input)) ?? .distantPast) < newestTeX { return nil }
        let stage = fm.temporaryDirectory.appendingPathComponent("pitex-bbl-\(UUID().uuidString)", isDirectory: true)
        let job = stage.appendingPathComponent("main")
        var keepStage = false
        do {
            try fm.createDirectory(at: stage, withIntermediateDirectories: false, attributes: [.posixPermissions: 0o700])
            defer { if !keepStage { try? fm.removeItem(at: stage) } }
            if tool == "bibtex" {
                // The chapters' .aux names are relative to the output directory,
                // the .bib names to the main file's, where BibTeX runs.
                let flat = try aux.components(separatedBy: .newlines).map { line in
                    guard line.hasPrefix("\\@input{"), line.hasSuffix("}") else { return line }
                    let chapter = String(line.dropFirst("\\@input{".count).dropLast())
                    return try String(contentsOf: bbl.deletingLastPathComponent().appendingPathComponent(chapter), encoding: .utf8)
                }
                try flat.joined(separator: "\n").write(to: job.appendingPathExtension(input), atomically: false, encoding: .utf8)
            } else {
                try fm.copyItem(at: stem.appendingPathExtension(input), to: job.appendingPathExtension(input))
            }
            let process = Process()
            process.executableURL = exe
            process.arguments = [job.path]
            process.currentDirectoryURL = mainDirectory
            var env = ProcessInfo.processInfo.environment
            env["PATH"] = path
            env["openout_any"] = "a" // BibTeX refuses absolute outputs otherwise
            process.environment = env
            process.standardInput = FileHandle.nullDevice
            process.standardOutput = FileHandle.nullDevice
            process.standardError = FileHandle.nullDevice
            try process.run()
            process.waitUntilExit()
            guard process.terminationStatus == 0 else { return nil }
            let rebuiltBBL = job.appendingPathExtension("bbl")
            guard fm.isReadableFile(atPath: rebuiltBBL.path) else { return nil }
            keepStage = true
            return rebuiltBBL
        } catch {
            return nil
        }
    }

    /// What `\includegraphics` reads; a figure holds no citation and no
    /// `.tex` file name.
    private static let figureExtensions = Set(
        (TeXLookupOrder.pdfTeXGraphicExtensions + TeXLookupOrder.xeTeXGraphicExtensions).map { $0.lowercased() } + ["svg"]
    )

    /// A file under `root` by name whose target is outside it: it ships
    /// under no name. A missing file does not leave; reading it fails.
    private static func leavesRoot(_ url: URL, _ root: URL) -> Bool {
        FileManager.default.fileExists(atPath: url.path) && ProjectContainment.resolvedRelativePath(of: url, in: root) == nil
    }

    private static func modified(_ url: URL) -> Date? {
        // A fresh URL: resource values are cached on the instance.
        let file = URL(fileURLWithPath: url.resolvingSymlinksInPath().path)
        return try? file.resourceValues(forKeys: [.contentModificationDateKey]).contentModificationDate
    }

    private static func executable(_ name: String, path: String) -> URL? {
        path.split(separator: ":")
            .map { URL(fileURLWithPath: String($0)).appendingPathComponent(name) }
            .first { FileManager.default.isExecutableFile(atPath: $0.path) }
    }

    /// Whether an inclusion directive left in `text` names one of `sources`
    /// (lowercased file names). Matching by file name alone errs towards true,
    /// which only costs the flattening.
    private static func includesAny(_ text: String, sources: Set<String>) -> Bool {
        let pattern = #"\\(?:(?:sub)?(?:import|includefrom|inputfrom)\*?\s*\{[^}]*\}|loadglsentries(?:\s*\[[^\]]*\])?|(?:input|include|subfile|InputIfFileExists|IfFileExists)\b)\s*(?:\{([^}]*)\}|([^\s{}%\\]+))"#
        guard let directive = try? NSRegularExpression(pattern: pattern) else { return true }
        let stripped = stripComments(text) as NSString
        return directive.matches(in: stripped as String, range: NSRange(location: 0, length: stripped.length)).contains { match in
            let range = match.range(at: 1).location == NSNotFound ? match.range(at: 2) : match.range(at: 1)
            let target = stripped.substring(with: range).trimmingCharacters(in: .whitespacesAndNewlines)
            let name = (target as NSString).lastPathComponent.lowercased()
            return sources.contains(name + ".tex") || sources.contains(name)
        }
    }

    private static let literalDirectiveRegex = try? NSRegularExpression(
        pattern: #"\\(?:input|include|subfile|bibliography|(?:sub)?(?:import|includefrom|inputfrom))(?![a-zA-Z])"#
    )
    private static let biblatexPackageRegex = try? NSRegularExpression(
        pattern: #"\\(?:usepackage|RequirePackage)(?:\s*\[[^\]]*\])?\s*\{[^}]*\bbiblatex\b[^}]*\}|\\(?:addbibresource|printbibliography)(?![a-zA-Z])"#
    )

    /// True when `text` contains an inclusion or bibliography directive inside a
    /// verbatim environment or inline literal span, where `latexpand` would
    /// erroneously expand it.
    private static func hasDirectiveInLiteralSpan(_ text: String, verbatimEnvironments: Set<String>) -> Bool {
        let bytes = Array(text.utf8)
        let n = bytes.count
        var i = 0
        var verbatimEnd: [UInt8]? = nil
        let beginBytes = Array("begin".utf8)
        let endBytes = Array("end".utf8)

        func containsDirective(_ slice: ArraySlice<UInt8>) -> Bool {
            let s = String(decoding: slice, as: UTF8.self)
            return literalDirectiveRegex?.firstMatch(in: s, range: NSRange(location: 0, length: (s as NSString).length)) != nil
        }

        func matchEnv(at pos: Int, keyword: [UInt8]) -> (name: String, end: Int)? {
            var p = pos
            guard p < n, bytes[p] == 0x5C else { return nil }
            p += 1
            guard p + keyword.count <= n else { return nil }
            for k in 0..<keyword.count where bytes[p + k] != keyword[k] { return nil }
            p += keyword.count
            while p < n, bytes[p] == 0x20 || bytes[p] == 0x09 { p += 1 }
            guard p < n, bytes[p] == 0x7B else { return nil }
            p += 1
            let start = p
            while p < n, bytes[p] != 0x7D, bytes[p] != 0x0A, bytes[p] != 0x0D { p += 1 }
            guard p < n, bytes[p] == 0x7D else { return nil }
            return (String(decoding: bytes[start..<p], as: UTF8.self), p + 1)
        }

        while i < n {
            let contentEnd = TeXSourceScan.contentEnd(bytes, from: i)
            let lineEnd = contentEnd + TeXSourceScan.lineBreakLength(bytes, at: contentEnd)
            var p = i
            while p < contentEnd {
                if let targetEnd = verbatimEnd {
                    if let (name, nextPos) = matchEnv(at: p, keyword: endBytes), Array(name.utf8) == targetEnd {
                        p = nextPos
                        verbatimEnd = nil
                        continue
                    }
                    let spanStart = p
                    while p < contentEnd {
                        if bytes[p] == 0x5C, let (name, _) = matchEnv(at: p, keyword: endBytes), Array(name.utf8) == targetEnd {
                            break
                        }
                        p += 1
                    }
                    if containsDirective(bytes[spanStart..<p]) { return true }
                    continue
                }
                if bytes[p] == 0x25 { break } // comment
                if bytes[p] == 0x5C {
                    if let (name, nextPos) = matchEnv(at: p, keyword: beginBytes),
                       verbatimEnvs.contains(name) || verbatimEnvironments.contains(name) {
                        verbatimEnd = Array(name.utf8)
                        p = nextPos
                        continue
                    }
                    var nameEnd = p + 1
                    while nameEnd < contentEnd, (0x41...0x5A).contains(bytes[nameEnd]) || (0x61...0x7A).contains(bytes[nameEnd]) {
                        nameEnd += 1
                    }
                    if let q = literalSpanEnd(bytes, name: (p + 1)..<nameEnd, lineEnd: contentEnd) {
                        if containsDirective(bytes[nameEnd..<q]) { return true }
                        p = q
                        continue
                    }
                    p = max(nameEnd, p + 2)
                    continue
                }
                p += 1
            }
            i = lineEnd
        }
        return false
    }

    /// True when `text` has a `\bibliography` command inside a TeX comment, which
    /// `latexpand --keep-comments --expand-bbl` would expand into active TeX.
    private static func hasCommentedBibliography(_ text: String) -> Bool {
        let bytes = Array(text.utf8)
        let n = bytes.count
        var i = 0
        while i < n {
            let contentEnd = TeXSourceScan.contentEnd(bytes, from: i)
            let lineEnd = contentEnd + TeXSourceScan.lineBreakLength(bytes, at: contentEnd)
            let commentPos = TeXSourceScan.commentStart(bytes, from: i)
            if commentPos < contentEnd {
                let comment = String(decoding: bytes[commentPos..<contentEnd], as: UTF8.self)
                if comment.contains("\\bibliography") { return true }
            }
            i = lineEnd
        }
        return false
    }

    /// True when the `.bbl` or any source uses biblatex (whose `.bbl` is auxiliary
    /// control data, not a `thebibliography` environment that `--expand-bbl` can inline).
    private static func isBibLaTeX(bblData: Data, sources: [(rel: String, text: String)]) -> Bool {
        let bblText = String(decoding: bblData, as: UTF8.self)
        if bblText.contains("biblatex auxiliary file") || bblText.contains("\\refsection") || bblText.contains("\\datalist") {
            return true
        }
        for (_, text) in sources {
            let clean = blankingLiterals(stripComments(text))
            if biblatexPackageRegex?.firstMatch(in: clean, range: NSRange(location: 0, length: (clean as NSString).length)) != nil {
                return true
            }
        }
        return false
    }

    /// Returns true when every TeX file-inclusion directive in `text` (ignoring
    /// comments) resolves statically within the archive base from `mainRelativeDir`
    /// (the `latexpand` working directory) and `fileRelativeDir`, and is one
    /// `latexpand` expands like TeX.
    private static func includesStayWithinBase(_ text: String, mainRelativeDir: String, fileRelativeDir: String) -> Bool {
        let stripped = blankingLiterals(stripComments(text))
        let bytes = Array(stripped.utf8)
        let len = bytes.count
        var i = 0

        func readBraced(_ start: Int) -> (String, Int)? {
            var p = start
            while p < len && (bytes[p] == 0x20 || bytes[p] == 0x09 || bytes[p] == 0x0A || bytes[p] == 0x0D) {
                p += 1
            }
            guard p < len, bytes[p] == 0x7B else { return nil } // '{'
            p += 1
            let begin = p
            var depth = 1
            while p < len && depth > 0 {
                switch bytes[p] {
                case 0x5C: // '\\'
                    p += 2
                case 0x7B: // '{'
                    depth += 1
                    p += 1
                case 0x7D: // '}'
                    depth -= 1
                    if depth == 0 {
                        let s = String(decoding: bytes[begin..<p], as: UTF8.self)
                            .trimmingCharacters(in: .whitespacesAndNewlines)
                        return (s, p + 1)
                    }
                    p += 1
                default:
                    p += 1
                }
            }
            return nil
        }

        let mainDepth = mainRelativeDir.split(separator: "/").filter { !$0.isEmpty && $0 != "." }.count
        let fileDepth = fileRelativeDir.split(separator: "/").filter { !$0.isEmpty && $0 != "." }.count
        func isSafeTarget(_ raw: String, startDepth: Int) -> Bool {
            let target = raw.trimmingCharacters(in: .whitespacesAndNewlines)
            if target.isEmpty { return true }
            if target.hasPrefix("/") || target.hasPrefix("\\")
                || target.contains("\\") || target.contains("#") || target.contains("\"") {
                return false
            }
            if target.count >= 2 {
                let idx = target.index(after: target.startIndex)
                if target[idx] == ":" { return false }
            }
            var depth = startDepth
            for part in target.split(separator: "/") {
                if part == "." || part.isEmpty { continue }
                if part == ".." {
                    depth -= 1
                    if depth < 0 { return false }
                } else {
                    depth += 1
                }
            }
            return true
        }

        while i < len {
            guard bytes[i] == 0x5C else { i += 1; continue } // '\\'
            let start = i + 1
            var end = start
            while end < len && ((bytes[end] >= 0x41 && bytes[end] <= 0x5A) || (bytes[end] >= 0x61 && bytes[end] <= 0x7A)) {
                end += 1
            }
            if end == start {
                i = min(start + 1, len)
                continue
            }
            let cmd = String(decoding: bytes[start..<end], as: UTF8.self)
            var p = end
            if p < len && bytes[p] == 0x2A { p += 1 } // '*'
            switch cmd {
            case "input":
                if let (arg, next) = readBraced(p) {
                    guard isSafeTarget(arg, startDepth: mainDepth) else { return false }
                    i = next
                } else {
                    while p < len && (bytes[p] == 0x20 || bytes[p] == 0x09) { p += 1 }
                    let begin = p
                    while p < len && bytes[p] != 0x20 && bytes[p] != 0x09 && bytes[p] != 0x0A && bytes[p] != 0x0D && bytes[p] != 0x25 {
                        p += 1
                    }
                    if p > begin {
                        let arg = String(decoding: bytes[begin..<p], as: UTF8.self)
                        guard isSafeTarget(arg, startDepth: mainDepth) else { return false }
                    }
                    i = p
                }
            case "include", "InputIfFileExists", "IfFileExists":
                if let (arg, next) = readBraced(p) {
                    guard isSafeTarget(arg, startDepth: mainDepth) else { return false }
                    i = next
                } else {
                    i = end
                }
            case "subfile":
                if let (arg, next) = readBraced(p) {
                    guard isSafeTarget(arg, startDepth: min(mainDepth, fileDepth)) else { return false }
                    i = next
                } else {
                    i = end
                }
            // latexpand expands every \include, ignoring \includeonly, and
            // searches only the import path rather than the import package's fallbacks.
            case "includeonly", "import", "includefrom", "inputfrom", "subimport", "subincludefrom", "subinputfrom":
                return false
            default:
                i = end
            }
        }
        return true
    }

    /// Runs `latexpand --keep-comments [--expand-bbl <bbl>] <main>` inside a
    /// private staging directory containing only validated in-root inputs, with
    /// `TEXINPUTS=.` so external files cannot be read. Returns `nil` when
    /// confinement cannot be guaranteed, `latexpand` is unavailable, a
    /// `.tex` source or the result is not UTF-8, a `%` may be printed text
    /// (`mayPrintPercent`), or the paper would still need one of the other
    /// `.tex` files, by its text or by its name.
    public static func flatten(root: URL, main: URL, files: [URL], bbl: URL?, path: String) -> String? {
        let fm = FileManager.default
        guard let exe = executable("latexpand", path: path) else { return nil }

        let rootStd = root.resolvingSymlinksInPath().standardizedFileURL
        let mainStd = main.resolvingSymlinksInPath().standardizedFileURL
        let rootPrefix = rootStd.path.hasSuffix("/") ? rootStd.path : rootStd.path + "/"
        guard mainStd.path.hasPrefix(rootPrefix) else { return nil }

        // Each file under the name the sources use, with its target's bytes.
        var inRoot = files
            .map(\.standardizedFileURL)
            .filter { $0.path.hasPrefix(rootPrefix) && !leavesRoot($0, root) }
        if !inRoot.contains(mainStd) {
            inRoot.append(mainStd)
        }
        let environments = declaredVerbatimEnvironments(in: inRoot)
        guard !mayPrintPercent(inRoot, verbatimEnvironments: environments, path: path) else { return nil }

        let places = inRoot.map { place(of: $0, main: mainStd, root: rootStd) }
        var baseDir = mainStd.deletingLastPathComponent()
        for url in places {
            while !isInside(url, directory: baseDir) {
                let parent = baseDir.deletingLastPathComponent()
                if !isInside(parent, directory: rootStd) && parent.path != rootStd.path {
                    baseDir = rootStd
                    break
                }
                baseDir = parent
            }
        }
        let basePrefix = baseDir.path.hasSuffix("/") ? baseDir.path : baseDir.path + "/"

        guard mainStd.path.hasPrefix(basePrefix) else { return nil }
        let mainRel = String(mainStd.path.dropFirst(basePrefix.count))
        let mainRelDir = (mainRel as NSString).deletingLastPathComponent
        let mainName = mainStd.lastPathComponent

        var stagedTex: [(rel: String, text: String, data: Data)] = []
        for url in inRoot where url.pathExtension.lowercased() == "tex" {
            guard url.path.hasPrefix(basePrefix) else { return nil }
            let rel = String(url.path.dropFirst(basePrefix.count))
            guard !rel.isEmpty, !rel.split(separator: "/").contains("..") else { return nil }
            // A source in another encoding ships byte for byte, unflattened.
            guard let data = try? Data(contentsOf: url), let text = String(data: data, encoding: .utf8) else { return nil }
            let relDir = (rel as NSString).deletingLastPathComponent
            guard includesStayWithinBase(text, mainRelativeDir: mainRelDir, fileRelativeDir: relDir) else { return nil }
            guard !hasDirectiveInLiteralSpan(text, verbatimEnvironments: environments) else { return nil }
            stagedTex.append((rel, text, data))
        }

        // chapterbib reads a chapter's own `.bbl` by the name of the file
        // `\include` runs, and a flattened paper runs none.
        let otherBBLs = places.filter { $0.pathExtension.lowercased() == "bbl" }.map { $0.deletingPathExtension().path }
            .filter { $0 != mainStd.deletingPathExtension().path }
        guard !stagedTex.contains(where: { otherBBLs.contains(basePrefix + ($0.rel as NSString).deletingPathExtension) }) else { return nil }

        let stage = fm.temporaryDirectory.appendingPathComponent("pitex-flatten-\(UUID().uuidString)", isDirectory: true)
        do {
            try fm.createDirectory(
                at: stage,
                withIntermediateDirectories: false,
                attributes: [.posixPermissions: 0o700]
            )
        } catch {
            return nil
        }
        defer { try? fm.removeItem(at: stage) }

        var stagedBBL: URL?
        if let bbl {
            let bblStd = bbl.resolvingSymlinksInPath().standardizedFileURL
            guard (bblStd.path.hasPrefix(rootPrefix) || isStagedBBL(bblStd)),
                  let bblData = try? Data(contentsOf: bblStd) else {
                return nil
            }
            // multibib counts the entries of the main bibliography in `\bibliography` itself.
            // A `.bbl` with a `%` inside a line (an address: BibTeX may put it on the line after
            // its `\href`) is not stripped with the flattened text either (R12M-06).
            let bblText = String(decoding: bblData, as: UTF8.self)
            let inlines = otherBBLs.isEmpty
                && percentInLineRegex?.firstMatch(in: bblText, range: NSRange(location: 0, length: (bblText as NSString).length)) == nil
            if inlines, !isBibLaTeX(bblData: bblData, sources: stagedTex.map { ($0.rel, $0.text) }) {
                let target = stage.appendingPathComponent("__pitex_staged.bbl")
                do {
                    try bblData.write(to: target)
                    stagedBBL = target
                } catch {
                    return nil
                }
            }
        }

        for (rel, text, rawData) in stagedTex {
            let target = stage.appendingPathComponent(rel)
            var stagedData = (stagedBBL != nil && hasCommentedBibliography(text))
                ? Data(stripComments(text, verbatimEnvironments: environments).utf8)
                : rawData
            if rel != mainRel, !stagedData.isEmpty, stagedData.last != 0x0A, stagedData.last != 0x0D {
                stagedData.append(0x0A)
            }
            do {
                try fm.createDirectory(at: target.deletingLastPathComponent(), withIntermediateDirectories: true)
                try stagedData.write(to: target)
            } catch {
                return nil
            }
        }

        let process = Process()
        process.executableURL = exe
        var args = ["--keep-comments"]
        if let stagedBBL {
            args.append(contentsOf: ["--expand-bbl", stagedBBL.path])
        }
        args.append(contentsOf: ["--", mainName])
        process.arguments = args
        process.currentDirectoryURL = mainRelDir.isEmpty ? stage : stage.appendingPathComponent(mainRelDir, isDirectory: true)
        var env = ProcessInfo.processInfo.environment
        env["PATH"] = path
        env["TEXINPUTS"] = "."
        process.environment = env

        let outPipe = Pipe()
        process.standardOutput = outPipe
        process.standardError = FileHandle.nullDevice
        process.standardInput = FileHandle.nullDevice
        do {
            try process.run()
        } catch {
            return nil
        }
        let data = outPipe.fileHandleForReading.readDataToEndOfFile()
        process.waitUntilExit()
        guard process.terminationStatus == 0 else { return nil }
        guard let flattened = String(data: data, encoding: .utf8) else { return nil }
        let sources = Set(stagedTex.filter { $0.rel != mainRel }.map { ($0.rel as NSString).lastPathComponent.lowercased() })
        if sources.isEmpty { return flattened }
        if includesAny(flattened, sources: sources) { return nil }
        // Styles and `\input` files of other types ship as they are, so the
        // `.tex` files they read must ship too.
        for url in inRoot
        where !(["tex", "bib", "bst"] + figureExtensions).contains(url.pathExtension.lowercased()) {
            if let data = try? Data(contentsOf: url),
               includesAny(String(decoding: data, as: UTF8.self), sources: sources) { return nil }
        }
        return flattened
    }

    /// What an archive path holds: transformed text, or a source file the
    /// stage copies straight from disk so figures never sit in memory.
    public enum BundleContent {
        case data(Data)
        case file(URL)
    }

    /// Assembles relative archive paths and contents for the bundle.
    /// Each file ships under the path it is given, which for a linked figure
    /// is the name the sources use, with its target's bytes. Files whose path
    /// or target lies outside `root` are skipped; when a nested manuscript
    /// references project assets in parent directories (e.g. `../plot.pdf`),
    /// the archive base widens to their common ancestor inside `root`. TeX
    /// files are comment-stripped, unless they are not UTF-8, which ship as
    /// they are; when `flattened` is provided, only `main` is emitted as
    /// `.tex` (stripped). A file of `listings`, which the build prints, ships
    /// as written, whatever its suffix, and so does every source when a `%`
    /// may be printed text (`mayPrintPercent`, which asks the `kpsewhich` on
    /// `path`). Throws `UnreadableInputError` when `main`, a file or `bbl`
    /// cannot be read, so no bundle lacks one.
    public static func bundleEntries(
        root: URL,
        main: URL,
        files: [URL],
        flattened: String?,
        bbl: URL?,
        listings: [URL] = [],
        path: String = ""
    ) throws -> [(path: String, content: BundleContent)] {
        let rootStd = root.resolvingSymlinksInPath().standardizedFileURL
        let mainStd = main.resolvingSymlinksInPath().standardizedFileURL
        let rootPrefix = rootStd.path.hasSuffix("/") ? rootStd.path : rootStd.path + "/"
        guard mainStd.path.hasPrefix(rootPrefix) else { throw UnreadableInputError(path: main.lastPathComponent) }

        var inRoot = files
            .map(\.standardizedFileURL)
            .filter { $0.path.hasPrefix(rootPrefix) && !leavesRoot($0, root) }
        if !inRoot.contains(mainStd) { inRoot.append(mainStd) }

        let places = inRoot.map { place(of: $0, main: mainStd, root: rootStd) }
        var baseDir = mainStd.deletingLastPathComponent()
        for url in places {
            while !isInside(url, directory: baseDir) {
                let parent = baseDir.deletingLastPathComponent()
                if !isInside(parent, directory: rootStd) && parent.path != rootStd.path {
                    baseDir = rootStd
                    break
                }
                baseDir = parent
            }
        }
        let basePrefix = baseDir.path.hasSuffix("/") ? baseDir.path : baseDir.path + "/"

        func relativePath(for url: URL) -> String? {
            guard url.path.hasPrefix(basePrefix) else { return nil }
            let rel = String(url.path.dropFirst(basePrefix.count))
            guard !rel.isEmpty, !rel.split(separator: "/").contains("..") else { return nil }
            return rel
        }

        let environments = declaredVerbatimEnvironments(in: inRoot)
        let printed = Set(listings.map(\.standardizedFileURL))
        let asWritten = flattened == nil && mayPrintPercent(inRoot, printed: printed, verbatimEnvironments: environments, path: path)
        var map: [String: BundleContent] = [:]
        if let flattened, let rel = relativePath(for: mainStd) {
            map[rel] = .data(Data(stripComments(flattened, verbatimEnvironments: environments).utf8))
        }

        for (std, place) in zip(inRoot, places) {
            guard let rel = relativePath(for: place) else { continue }
            // A listing is printed as written, so it is no TeX source here (R11M-06). A flattened
            // paper that prints itself still ships the flattened main: only that one has the chapters.
            let isTeX = std.pathExtension.lowercased() == "tex"
                && (!printed.contains(std) || (flattened != nil && std == mainStd))
            if flattened != nil && isTeX {
                continue
            }
            // A link ships under its own name with its target's bytes.
            let source = std.resolvingSymlinksInPath()
            guard (try? source.resourceValues(forKeys: [.isRegularFileKey]).isRegularFile) == true,
                  FileManager.default.isReadableFile(atPath: source.path) else { throw UnreadableInputError(path: rel) }
            if isTeX {
                guard let raw = try? Data(contentsOf: source) else { throw UnreadableInputError(path: rel) }
                // Text that is not UTF-8 (a Latin-1 chapter), or whose `%` may print, ships unchanged.
                if !asWritten, let text = String(data: raw, encoding: .utf8) {
                    map[rel] = .data(Data(stripComments(text, verbatimEnvironments: environments).utf8))
                } else {
                    map[rel] = .data(raw)
                }
            } else {
                map[rel] = .file(source)
            }
        }

        if let bbl {
            let bblStd = bbl.resolvingSymlinksInPath().standardizedFileURL
            if bblStd.path.hasPrefix(rootPrefix) || isStagedBBL(bblStd) {
                let bblTarget = mainStd
                    .deletingLastPathComponent()
                    .appendingPathComponent(mainStd.deletingPathExtension().lastPathComponent + ".bbl")
                guard let data = try? Data(contentsOf: bblStd) else {
                    throw UnreadableInputError(path: relativePath(for: bblTarget) ?? bblTarget.lastPathComponent)
                }
                if let rel = relativePath(for: bblTarget) {
                    map[rel] = .data(data)
                }
            }
        }

        return map.keys.sorted().map { ($0, map[$0]!) }
    }

    private static func isInside(_ url: URL, directory: URL) -> Bool {
        let dir = directory.standardizedFileURL.path
        let prefix = dir.hasSuffix("/") ? dir : dir + "/"
        return url.standardizedFileURL.path.hasPrefix(prefix)
    }

    /// Stages the bundle in a temp directory and creates a zip at `destination`
    /// using `/usr/bin/ditto -c -k`.
    public static func export(
        root: URL,
        main: URL,
        files: [URL],
        missingFigures: [String],
        destination: URL,
        path: String,
        listings: [URL] = []
    ) throws -> Report {
        let rootStd = root.resolvingSymlinksInPath().standardizedFileURL
        let rootPrefix = rootStd.path.hasSuffix("/") ? rootStd.path : rootStd.path + "/"
        let outside = files.map(\.standardizedFileURL).filter { !$0.path.hasPrefix(rootPrefix) }
        if !outside.isEmpty {
            let names = outside.map { url -> String in
                let from = rootStd.pathComponents
                let to = url.pathComponents
                let common = zip(from, to).prefix { $0 == $1 }.count
                return (Array(repeating: "..", count: from.count - common) + to.dropFirst(common)).joined(separator: "/")
            }
            throw OutsideRootInputError(paths: names)
        }
        let bbl = try bblURL(main: main, root: root, files: files, path: path)
        defer {
            if let bbl, isStagedBBL(bbl) {
                try? FileManager.default.removeItem(at: bbl.deletingLastPathComponent())
            }
        }
        let flattened = flatten(root: root, main: main, files: files, bbl: bbl, path: path)
        let entries = try bundleEntries(root: root, main: main, files: files, flattened: flattened, bbl: bbl, listings: listings, path: path)
        // A link inside the root to a file outside it is left out of the bundle.
        let leaving = files.map(\.standardizedFileURL).filter { $0.path.hasPrefix(rootPrefix) && leavesRoot($0, root) }

        let fm = FileManager.default
        let stage = fm.temporaryDirectory.appendingPathComponent("pitex-bundle-\(UUID().uuidString)", isDirectory: true)
        try fm.createDirectory(at: stage, withIntermediateDirectories: true)
        defer { try? fm.removeItem(at: stage) }

        for (rel, content) in entries {
            let target = stage.appendingPathComponent(rel)
            try fm.createDirectory(at: target.deletingLastPathComponent(), withIntermediateDirectories: true)
            switch content {
            case let .data(data): try data.write(to: target)
            case let .file(source):
                // Two spellings of one name (case, Unicode form) meet on a
                // case-insensitive stage; the later copy wins, as a write does.
                if fm.fileExists(atPath: target.path) { try fm.removeItem(at: target) }
                try fm.copyItem(at: source, to: target)
            }
        }

        let tempZip = destination
            .deletingLastPathComponent()
            .appendingPathComponent(".pitex-\(UUID().uuidString).tmp")
        defer { try? fm.removeItem(at: tempZip) }

        let process = Process()
        process.executableURL = URL(fileURLWithPath: "/usr/bin/ditto")
        process.arguments = ["-c", "-k", "--norsrc", stage.path, tempZip.path]
        let errPipe = Pipe()
        process.standardError = errPipe
        process.standardInput = FileHandle.nullDevice
        try process.run()
        let errData = errPipe.fileHandleForReading.readDataToEndOfFile()
        process.waitUntilExit()
        guard process.terminationStatus == 0 else {
            let msg = String(decoding: errData, as: UTF8.self).trimmingCharacters(in: .whitespacesAndNewlines)
            throw NSError(
                domain: "PitexSubmissionBundle",
                code: Int(process.terminationStatus),
                userInfo: [NSLocalizedDescriptionKey: msg.isEmpty ? "ditto exited with \(process.terminationStatus)" : msg]
            )
        }
        guard rename(tempZip.path, destination.path) == 0 else {
            let code = errno
            throw NSError(
                domain: NSPOSIXErrorDomain,
                code: Int(code),
                userInfo: [NSLocalizedDescriptionKey: String(cString: strerror(code))]
            )
        }
        return Report(
            files: entries.count,
            latexpand: flattened != nil,
            missingFigures: missingFigures + leaving.map { String($0.path.dropFirst(rootPrefix.count)) }
        )
    }
}
