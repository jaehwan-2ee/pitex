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

    /// The files a TeX run read, as absolute standardized paths, from its
    /// recorder file (`.fls`, which latexmk writes by default): each
    /// `INPUT` line, relative ones resolved against the `PWD` line before it.
    public static func recordedInputs(_ fls: String) -> Set<String> {
        var directory = URL(fileURLWithPath: "/", isDirectory: true)
        var inputs = Set<String>()
        for line in fls.split(whereSeparator: \.isNewline) {
            if line.hasPrefix("PWD ") {
                directory = URL(fileURLWithPath: String(line.dropFirst(4)), isDirectory: true)
            } else if line.hasPrefix("INPUT ") {
                inputs.insert(URL(fileURLWithPath: String(line.dropFirst(6)), relativeTo: directory).standardizedFileURL.path)
            }
        }
        return inputs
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

    private static let includegraphicsRegex = try? NSRegularExpression(pattern: #"\\includegraphics\*?(?:\s*\[[^\]]*\])?\s*\{([^}]+)\}"#)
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

    /// `text` with the printed text of `\verb` and `\lstinline` blanked, so
    /// a command shown there names no file. Lengths and line breaks stay.
    static func blankingLiterals(_ text: String) -> String {
        var bytes = Array(text.utf8)
        var i = 0
        while i < bytes.count {
            guard bytes[i] == 0x5C else { i += 1; continue } // '\'
            var end = i + 1
            while end < bytes.count, (0x41...0x5A).contains(bytes[end]) || (0x61...0x7A).contains(bytes[end]) { end += 1 }
            guard let literalEnd = TeXSourceScan.literalEnd(bytes, name: (i + 1)..<end) else {
                i = max(end, i + 2)
                continue
            }
            // Multi-byte characters stay whole; none can start a command.
            for k in end..<literalEnd where bytes[k] < 0x80 && bytes[k] != 0x0A && bytes[k] != 0x0D { bytes[k] = 0x20 }
            i = literalEnd
        }
        return String(decoding: bytes, as: UTF8.self)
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
        exists: (String) -> Bool
    ) -> [String] {
        var found: [String] = []
        for list in graphicsPaths {
            for extensions in [TeXLookupOrder.pdfTeXGraphicExtensions, TeXLookupOrder.xeTeXGraphicExtensions] {
                let candidates = TeXLookupOrder.graphicCandidates(
                    name, mainDirectory: mainDirectory, graphicsPaths: list, extensions: extensions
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

    /// The imports, the `.sty`/`.cls`/`.bst` names, and the literal names a
    /// conditional input tests, written in `source`.
    public static func references(in source: String) -> (
        imports: [Import], styles: [(name: String, ext: String)], conditionals: [String]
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
        return (imports, styles, conditionals)
    }

    private static let verbatimEnvs: Set<String> = [
        "verbatim", "verbatim*", "Verbatim", "Verbatim*", "lstlisting", "minted", "comment",
    ]

    /// TeX-aware, idempotent comment stripper:
    /// - Keeps `%!TEX` / `% !TeX` magic comments at the top of the file.
    /// - Drops whole-line comments (including their line ending).
    /// - Replaces trailing `% text` with `%` (preserving end-of-line space suppression).
    /// - Honours odd/even backslashes before `%`.
    /// - Leaves verbatim/Verbatim/lstlisting/minted/comment environments, `\verb`, `\lstinline`,
    ///   and the URL argument of `\url`/`\href` untouched.
    public static func stripComments(_ source: String) -> String {
        let bytes = Array(source.utf8)
        let n = bytes.count
        var out: [UInt8] = []
        out.reserveCapacity(n)

        var i = 0
        var atTop = true
        var verbatimEnd: [UInt8]? = nil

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
        let urlBytes = Array("url".utf8)
        let hrefBytes = Array("href".utf8)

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
                       verbatimEnvs.contains(name) {
                        lineOut.append(contentsOf: bytes[p..<nextPos])
                        p = nextPos
                        verbatimEnd = Array(name.utf8)
                        onlyWhitespaceBeforeComment = false
                        atTop = false
                        continue
                    }
                    // Check \verb, \verb* and \lstinline: their text is printed as is.
                    var nameEnd = p + 1
                    while nameEnd < contentEnd, (0x41...0x5A).contains(bytes[nameEnd]) || (0x61...0x7A).contains(bytes[nameEnd]) {
                        nameEnd += 1
                    }
                    if let q = TeXSourceScan.literalEnd(bytes, name: (p + 1)..<nameEnd) {
                        lineOut.append(contentsOf: bytes[p..<q])
                        p = q
                        onlyWhitespaceBeforeComment = false
                        atTop = false
                        continue
                    }
                    // Check \url{...} or \href{...}
                    var matchedUrl = false
                    for cmd in [urlBytes, hrefBytes] {
                        if p + 1 + cmd.count < contentEnd,
                           bytes[(p + 1)..<(p + 1 + cmd.count)].elementsEqual(cmd) {
                            var q = p + 1 + cmd.count
                            if q < contentEnd, bytes[q] == 0x7B { // '{'
                                var depth = 0
                                while q < contentEnd {
                                    if bytes[q] == 0x5C, q + 1 < contentEnd {
                                        q += 2
                                        continue
                                    }
                                    if bytes[q] == 0x7B { depth += 1 }
                                    else if bytes[q] == 0x7D {
                                        depth -= 1
                                        if depth == 0 { q += 1; break }
                                    }
                                    q += 1
                                }
                                lineOut.append(contentsOf: bytes[p..<q])
                                p = q
                                onlyWhitespaceBeforeComment = false
                                atTop = false
                                matchedUrl = true
                                break
                            }
                        }
                    }
                    if matchedUrl { continue }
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
        let mainDir = mainStd.deletingLastPathComponent().path
        var live = rootStd.appendingPathComponent(".pitex-live", isDirectory: true)
        if mainDir.hasPrefix(rootPrefix) {
            let relDir = String(mainDir.dropFirst(rootPrefix.count))
            if !relDir.isEmpty {
                live = live.appendingPathComponent(relDir, isDirectory: true)
            }
        }
        live = live.appendingPathComponent(stem, isDirectory: true).appendingPathComponent("\(stem).bbl")
        let candidates = [beside, live].filter(insideRoot)
            .sorted { (modified($0) ?? .distantPast) > (modified($1) ?? .distantPast) }
        let inputs = [main] + files.filter { !citationFreeExtensions.contains($0.pathExtension.lowercased()) }
        let sources = inputs.filter { !["bib", "bst"].contains($0.pathExtension.lowercased()) }
        guard let newestInput = inputs.compactMap(modified).max() else { return candidates.first }
        if let fresh = candidates.first(where: { modified($0).map { $0 >= newestInput } ?? false }) { return fresh }
        guard let newest = candidates.first else { return nil }
        guard rebuildBBL(newest, mainDirectory: mainStd.deletingLastPathComponent(), newestTeX: sources.compactMap(modified).max(), path: path) else {
            throw StaleBibliographyError(bbl: beside.lastPathComponent)
        }
        return newest
    }

    /// What the paper reads that holds no citation: every other input in
    /// the resolved graph counts, whatever its extension.
    private static let citationFreeExtensions = figureExtensions.union(["pdf_tex", "pgf"])

    /// Reruns the program that wrote `bbl` (its `.blg` names it) on the last
    /// build's output beside it. Works in a private directory and replaces
    /// `bbl` only on success, since a failing BibTeX leaves a partial file.
    /// False when the program is neither plain BibTeX nor Biber, whose options
    /// are unknown, when the last build did not finish or predates `newestTeX`,
    /// the newest source, whose citations it then may lack, or when the run fails.
    private static func rebuildBBL(_ bbl: URL, mainDirectory: URL, newestTeX: Date?, path: String) -> Bool {
        let fm = FileManager.default
        let stem = bbl.deletingPathExtension()
        guard let log = try? Data(contentsOf: stem.appendingPathExtension("blg")) else { return false }
        let firstLine = String(decoding: log.prefix { $0 != 0x0A && $0 != 0x0D }, as: UTF8.self)
        let tool: String, input: String
        if firstLine.hasPrefix("This is BibTeX,") {
            (tool, input) = ("bibtex", "aux")
        } else if firstLine.contains("This is Biber") {
            (tool, input) = ("biber", "bcf")
        } else {
            return false
        }
        // Without the end marker the run stopped early, so citations may be missing.
        guard let exe = executable(tool, path: path),
              let aux = try? String(contentsOf: stem.appendingPathExtension("aux"), encoding: .utf8),
              aux.contains("\\@abspage@last") else { return false }
        if let newestTeX, (modified(stem.appendingPathExtension(input)) ?? .distantPast) < newestTeX { return false }
        let stage = fm.temporaryDirectory.appendingPathComponent("pitex-bbl-\(UUID().uuidString)", isDirectory: true)
        let job = stage.appendingPathComponent("main")
        do {
            try fm.createDirectory(at: stage, withIntermediateDirectories: false, attributes: [.posixPermissions: 0o700])
            defer { try? fm.removeItem(at: stage) }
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
            guard process.terminationStatus == 0 else { return false }
            try Data(contentsOf: job.appendingPathExtension("bbl")).write(to: bbl, options: .atomic)
            return true
        } catch {
            return false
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
        let pattern = #"\\(?:(?:sub)?(?:import|includefrom|inputfrom)\*?\s*\{[^}]*\}|(?:input|include|subfile|InputIfFileExists|IfFileExists)\b)\s*(?:\{([^}]*)\}|([^\s{}%\\]+))"#
        guard let directive = try? NSRegularExpression(pattern: pattern) else { return true }
        let stripped = stripComments(text) as NSString
        return directive.matches(in: stripped as String, range: NSRange(location: 0, length: stripped.length)).contains { match in
            let range = match.range(at: 1).location == NSNotFound ? match.range(at: 2) : match.range(at: 1)
            let target = stripped.substring(with: range).trimmingCharacters(in: .whitespacesAndNewlines)
            let name = (target as NSString).lastPathComponent.lowercased()
            return sources.contains(name + ".tex") || sources.contains(name)
        }
    }

    /// Returns true when every TeX file-inclusion directive in `text` (ignoring
    /// comments) resolves statically within the archive base from `mainRelativeDir`
    /// (the `latexpand` working directory) and `fileRelativeDir`, and is one
    /// `latexpand` expands like TeX.
    private static func includesStayWithinBase(_ text: String, mainRelativeDir: String, fileRelativeDir: String) -> Bool {
        let stripped = stripComments(text)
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
            // latexpand searches only the import path, not the directories
            // the import package falls back to.
            case "import", "includefrom", "inputfrom", "subimport", "subincludefrom", "subinputfrom":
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
    /// `.tex` source or the result is not UTF-8, or the result would still
    /// need one of the other `.tex` files.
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

        var baseDir = mainStd.deletingLastPathComponent()
        for url in inRoot {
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

        var stagedTex: [(rel: String, data: Data)] = []
        for url in inRoot where url.pathExtension.lowercased() == "tex" {
            guard url.path.hasPrefix(basePrefix) else { return nil }
            let rel = String(url.path.dropFirst(basePrefix.count))
            guard !rel.isEmpty, !rel.split(separator: "/").contains("..") else { return nil }
            // A source in another encoding ships byte for byte, unflattened.
            guard let data = try? Data(contentsOf: url), let text = String(data: data, encoding: .utf8) else { return nil }
            let relDir = (rel as NSString).deletingLastPathComponent
            guard includesStayWithinBase(text, mainRelativeDir: mainRelDir, fileRelativeDir: relDir) else { return nil }
            stagedTex.append((rel, data))
        }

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

        for (rel, data) in stagedTex {
            let target = stage.appendingPathComponent(rel)
            do {
                try fm.createDirectory(at: target.deletingLastPathComponent(), withIntermediateDirectories: true)
                try data.write(to: target)
            } catch {
                return nil
            }
        }

        var stagedBBL: URL?
        if let bbl {
            let bblStd = bbl.resolvingSymlinksInPath().standardizedFileURL
            guard bblStd.path.hasPrefix(rootPrefix), let bblData = try? Data(contentsOf: bblStd) else {
                return nil
            }
            let target = stage.appendingPathComponent("__pitex_staged.bbl")
            do {
                try bblData.write(to: target)
                stagedBBL = target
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

    /// Assembles relative archive paths and contents for the bundle.
    /// Each file ships under the path it is given, which for a linked figure
    /// is the name the sources use, with its target's bytes. Files whose path
    /// or target lies outside `root` are skipped; when a nested manuscript
    /// references project assets in parent directories (e.g. `../plot.pdf`),
    /// the archive base widens to their common ancestor inside `root`. TeX
    /// files are comment-stripped, unless they are not UTF-8, which ship as
    /// they are; when `flattened` is provided, only `main` is emitted as
    /// `.tex` (stripped). Throws `UnreadableInputError` when
    /// `main`, a file or `bbl` cannot be read, so no bundle lacks one.
    public static func bundleEntries(
        root: URL,
        main: URL,
        files: [URL],
        flattened: String?,
        bbl: URL?
    ) throws -> [(path: String, data: Data)] {
        let rootStd = root.resolvingSymlinksInPath().standardizedFileURL
        let mainStd = main.resolvingSymlinksInPath().standardizedFileURL
        let rootPrefix = rootStd.path.hasSuffix("/") ? rootStd.path : rootStd.path + "/"
        guard mainStd.path.hasPrefix(rootPrefix) else { throw UnreadableInputError(path: main.lastPathComponent) }

        var inRoot = files
            .map(\.standardizedFileURL)
            .filter { $0.path.hasPrefix(rootPrefix) && !leavesRoot($0, root) }
        if !inRoot.contains(mainStd) { inRoot.append(mainStd) }

        var baseDir = mainStd.deletingLastPathComponent()
        for url in inRoot {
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

        var map: [String: Data] = [:]
        if let flattened, let rel = relativePath(for: mainStd) {
            map[rel] = Data(stripComments(flattened).utf8)
        }

        for std in inRoot {
            guard let rel = relativePath(for: std) else { continue }
            let ext = std.pathExtension.lowercased()
            if flattened != nil && ext == "tex" {
                continue
            }
            guard let raw = try? Data(contentsOf: std) else { throw UnreadableInputError(path: rel) }
            // Text that is not UTF-8 (a Latin-1 chapter) ships unchanged.
            if ext == "tex", let text = String(data: raw, encoding: .utf8) {
                map[rel] = Data(stripComments(text).utf8)
            } else {
                map[rel] = raw
            }
        }

        if let bbl {
            let bblStd = bbl.resolvingSymlinksInPath().standardizedFileURL
            if bblStd.path.hasPrefix(rootPrefix) {
                let bblTarget = mainStd
                    .deletingLastPathComponent()
                    .appendingPathComponent(mainStd.deletingPathExtension().lastPathComponent + ".bbl")
                guard let data = try? Data(contentsOf: bblStd) else {
                    throw UnreadableInputError(path: relativePath(for: bblTarget) ?? bblTarget.lastPathComponent)
                }
                if let rel = relativePath(for: bblTarget) {
                    map[rel] = data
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
        path: String
    ) throws -> Report {
        let bbl = try bblURL(main: main, root: root, files: files, path: path)
        let flattened = flatten(root: root, main: main, files: files, bbl: bbl, path: path)
        let entries = try bundleEntries(root: root, main: main, files: files, flattened: flattened, bbl: bbl)
        // A link inside the root to a file outside it is left out of the bundle.
        let rootStd = root.resolvingSymlinksInPath().standardizedFileURL
        let rootPrefix = rootStd.path.hasSuffix("/") ? rootStd.path : rootStd.path + "/"
        let leaving = files.map(\.standardizedFileURL).filter { $0.path.hasPrefix(rootPrefix) && leavesRoot($0, root) }

        let fm = FileManager.default
        let stage = fm.temporaryDirectory.appendingPathComponent("pitex-bundle-\(UUID().uuidString)", isDirectory: true)
        try fm.createDirectory(at: stage, withIntermediateDirectories: true)
        defer { try? fm.removeItem(at: stage) }

        for (rel, data) in entries {
            let target = stage.appendingPathComponent(rel)
            try fm.createDirectory(at: target.deletingLastPathComponent(), withIntermediateDirectories: true)
            try data.write(to: target)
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
