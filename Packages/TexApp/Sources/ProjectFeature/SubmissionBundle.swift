import DocumentSessionCore
import Foundation
import LanguageCore
import ProjectCore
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

    /// Project source extensions whose edits invalidate a `.fls` recorder even
    /// when TeX reached the file only through macro expansion.
    public static let recorderSourceExtensions: Set<String> = [
        "tex", "sty", "cls", "def", "cfg", "clo", "ldf", "fd", "tikz", "ltx", "dtx",
    ]

    /// The newest of `recorders` there is, unless a file of `sources`
    /// changed after it.
    public static func newestRecorder(_ recorders: [URL], sources: [URL]) -> (recorder: URL?, state: RecorderState) {
        let dated = recorders.compactMap { url in modified(url).map { (url: url, date: $0) } }
        guard let newest = dated.max(by: { $0.date < $1.date }) else { return (nil, .absent) }
        if let newestSource = sources.compactMap(modified).max(), newestSource > newest.date { return (nil, .stale) }
        return (newest.url, .used)
    }

    /// True when any recorded project source in `inputs` changed after `recorder`.
    public static func hasNewerRecordedSource(_ inputs: [URL], than recorder: URL) -> Bool {
        guard let recorderDate = modified(recorder) else { return true }
        return inputs.contains { url in
            recorderSourceExtensions.contains(url.pathExtension.lowercased())
                && (modified(url).map { $0 > recorderDate } ?? false)
        }
    }

    /// The project files under `root`, or beside the `recorder` itself (a live
    /// build's folder), that this TeX recorder (`.fls`) lists as `INPUT`,
    /// excluding files written as `OUTPUT`, standard generated auxiliary files
    /// and the paper's own `.bbl`, which `bblURL` picks.
    public static func recordedProjectInputs(
        _ fls: String, root: URL, workingDirectory: URL? = nil, recorder: URL? = nil, onDevice: Bool = false
    ) -> (inputs: [URL], missing: [URL]) {
        let paths = TeXRecorder(fls, workingDirectory: workingDirectory ?? root, projectRoot: root, onDevice: onDevice)
        let folders = [root, recorder?.deletingLastPathComponent()].compactMap { $0?.resolvingSymlinksInPath().standardizedFileURL }
        let jobDirectories = [workingDirectory ?? root, recorder?.deletingLastPathComponent()]
            .compactMap { $0?.resolvingSymlinksInPath().standardizedFileURL }
        let ownBBL = recorder.map { $0.deletingPathExtension().lastPathComponent + ".bbl" }
        var seen = Set<String>()
        var existing: [URL] = []
        var missing: [URL] = []
        for path in paths.inputs where !paths.outputs.contains(path) {
            let url = URL(fileURLWithPath: path)
            let resolvedParent = url.deletingLastPathComponent().resolvingSymlinksInPath().standardizedFileURL
            let canonicalURL = resolvedParent.appendingPathComponent(url.lastPathComponent).standardizedFileURL
            guard folders.contains(where: { isInside(canonicalURL, directory: $0) }) else { continue }
            if canonicalURL.lastPathComponent == ownBBL, jobDirectories.contains(where: { $0.path == resolvedParent.path }) { continue }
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
    /// it, a device's moved onto `root`.
    public static func recordedInputs(_ fls: String, root: URL, workingDirectory: URL? = nil, onDevice: Bool = false) -> Set<String> {
        Set(TeXRecorder(fls, workingDirectory: workingDirectory ?? root, projectRoot: root, onDevice: onDevice).inputs)
    }

    private static let auxBibDataRegex = try? NSRegularExpression(pattern: #"\\bibdata\{([^}]+)\}"#)
    private static let auxBibStyleRegex = try? NSRegularExpression(pattern: #"\\bibstyle\{([^}]+)\}"#)
    private static let auxCitationRegex = try? NSRegularExpression(pattern: #"\\citation\{([^}]+)\}"#)
    private static let auxAbxCiteRegex = try? NSRegularExpression(pattern: #"\\abx@aux@cite\{(\d+)\}\{([^}]+)\}"#)

    /// What the bundle cannot take from `read`, the files only the
    /// `recorder` names: a tool's output that is not here (an SSH live build
    /// does not fetch every one), and a secondary bibliography (multibib,
    /// chapterbib) whose relevant `.bib`/`.bst` sources changed after the
    /// `.bbl` itself was written or whose companion `.aux` names citations
    /// missing from that `.bbl`. `mainDirectory` is the main file's folder,
    /// where the build ran, beside the `recorder` unless given.
    public static func unusableToolOutputs(
        _ read: (inputs: [URL], missing: [URL]), recorder: URL, files: [URL], root: URL? = nil, mainDirectory: URL? = nil
    ) -> (absent: [URL], outdated: [URL]) {
        let absent = read.missing.filter { toolOutputExtensions.contains($0.pathExtension.lowercased()) }
        let bibFiles = files.filter { $0.pathExtension.lowercased() == "bib" }
        let bstFiles = files.filter { $0.pathExtension.lowercased() == "bst" }
        let fdb = recorder.deletingPathExtension().appendingPathExtension("fdb_latexmk")
        let built = [recorder, fdb].compactMap(modified).max() ?? .distantPast
        let resolvedRoot = root?.resolvingSymlinksInPath().standardizedFileURL
        let recorderDir = recorder.deletingLastPathComponent().resolvingSymlinksInPath().standardizedFileURL
        let mainDir = mainDirectory?.resolvingSymlinksInPath().standardizedFileURL ?? recorderDir
        let outdated = read.inputs.filter { bbl in
            guard bbl.pathExtension.lowercased() == "bbl" else { return false }
            let searchDirs = [bbl.deletingLastPathComponent().resolvingSymlinksInPath().standardizedFileURL, recorderDir, resolvedRoot]
                .compactMap { $0 }
            return isSecondaryBBLOutdated(
                bbl, built: built, bibFiles: bibFiles, bstFiles: bstFiles, searchDirs: searchDirs, root: resolvedRoot,
                recorded: BibliographyProvenance.bibtexInputs(of: bbl, fdb: fdb, mainDirectory: mainDir), mainDirectory: mainDir
            )
        }
        return (absent, outdated)
    }

    /// The log BibTeX wrote with `bbl`, unless it lies outside `root` or is no log's size.
    private static func bibtexLog(of bbl: URL, root: URL?) -> String? {
        let log = bbl.deletingPathExtension().appendingPathExtension("blg").resolvingSymlinksInPath().standardizedFileURL
        if let root, !isInside(log, directory: root) { return nil }
        return (try? RegularFile.read(log, maxBytes: BibliographyProvenance.maxProvenanceBytes)).map { String(decoding: $0, as: UTF8.self) }
    }

    private static let controlEntryRegex = try? NSRegularExpression(
        pattern: #"(?m)^(?:\*\* IEEEtran BST control entry "([^"\r\n]+)" detected\.|control\{([^{}\s]+)\}, control\.key\{)"#
    )

    /// The cited keys that are settings of the bibliography style, by what the
    /// style wrote to BibTeX's `log`: IEEEtran's `\bstctlcite` and REVTeX's
    /// own print no entry, so the `.bbl` does not name them (R18M-06).
    private static func controlKeys(in log: String?) -> Set<String> {
        guard let log, let controlEntryRegex else { return [] }
        let ns = log as NSString
        return Set(controlEntryRegex.matches(in: log, range: NSRange(location: 0, length: ns.length)).map { match in
            ns.substring(with: match.range(at: match.range(at: 1).location == NSNotFound ? 2 : 1))
        })
    }

    private static let topLevelAuxRegex = try? NSRegularExpression(pattern: #"(?m)^The top-level auxiliary file: ([^\r\n]+)"#)

    /// The one folder of `directories` where BibTeX ran for `bbl`, by the
    /// `.aux` its `log` names. Nil when that leaves a doubt: latexmk names
    /// `one.aux` for `chapters/one` too, but has BibTeX search the main folder first.
    private static func bibtexDirectory(of bbl: URL, log: String?, mainDirectory: URL, directories: [URL]) -> URL? {
        guard let log, let match = topLevelAuxRegex?.firstMatch(in: log, range: NSRange(location: 0, length: log.utf16.count)) else { return nil }
        let name = (log as NSString).substring(with: match.range(at: 1)).trimmingCharacters(in: .whitespaces)
        let aux = bbl.deletingPathExtension().appendingPathExtension("aux").resolvingSymlinksInPath().standardizedFileURL
        guard !name.hasPrefix("/"), name.contains("/") || aux.deletingLastPathComponent().path == mainDirectory.path else { return nil }
        let ran = Set(directories.filter {
            $0.appendingPathComponent(name).resolvingSymlinksInPath().standardizedFileURL.path == aux.path
        }.map(\.path))
        return ran.count == 1 ? ran.first.map { URL(fileURLWithPath: $0, isDirectory: true) } : nil
    }

    private static func isSecondaryBBLOutdated(
        _ bbl: URL, built: Date, bibFiles: [URL], bstFiles: [URL], searchDirs: [URL], root: URL?,
        recorded: [String]?, mainDirectory: URL
    ) -> Bool {
        let stem = bbl.deletingPathExtension()
        let auxURL = stem.appendingPathExtension("aux")
        let aux = try? String(contentsOf: auxURL, encoding: .utf8)

        func captureLists(_ regex: NSRegularExpression?, in text: String) -> [String] {
            guard let regex else { return [] }
            let ns = text as NSString
            return regex.matches(in: text, range: NSRange(location: 0, length: ns.length)).flatMap { match in
                ns.substring(with: match.range(at: 1))
                    .split(separator: ",")
                    .map { $0.trimmingCharacters(in: .whitespacesAndNewlines) }
                    .filter { !$0.isEmpty }
            }
        }

        func matching(_ candidates: [URL], names: [String], ext: String) -> [URL] {
            guard !names.isEmpty else { return candidates }
            let normalized = names.map { name -> String in
                let lower = name.lowercased()
                return lower.hasSuffix(".\(ext)") ? lower : "\(lower).\(ext)"
            }
            var matched = candidates.filter { url in
                let lowerPath = url.standardizedFileURL.path.lowercased()
                let lowerName = url.lastPathComponent.lowercased()
                return normalized.contains { name in
                    name.contains("/") ? lowerPath.hasSuffix("/" + name) : lowerName == name
                }
            }
            var seen = Set(matched.map { $0.resolvingSymlinksInPath().standardizedFileURL.path })
            for name in names {
                let withExt = name.lowercased().hasSuffix(".\(ext)") ? name : "\(name).\(ext)"
                for dir in searchDirs {
                    let candidate = dir.appendingPathComponent(withExt).resolvingSymlinksInPath().standardizedFileURL
                    if let root, !isInside(candidate, directory: root) { continue }
                    if FileManager.default.isReadableFile(atPath: candidate.path),
                       seen.insert(candidate.path).inserted {
                        matched.append(candidate)
                        break
                    }
                }
            }
            return matched
        }

        let declaredBibs = aux.map { captureLists(auxBibDataRegex, in: $0) } ?? []
        let declaredBsts = aux.map { captureLists(auxBibStyleRegex, in: $0) } ?? []
        let log = bibtexLog(of: bbl, root: root)
        let ranIn = bibtexDirectory(of: bbl, log: log, mainDirectory: mainDirectory, directories: searchDirs + [mainDirectory])
        /// `name` from `folder` under its own name, when the project has it.
        func inProject(_ name: String, from folder: URL) -> URL? {
            let file = (name.hasPrefix("/") ? URL(fileURLWithPath: name) : folder.appendingPathComponent(name)).standardizedFileURL
            guard FileManager.default.isReadableFile(atPath: file.path), root.map({ isInside(file, directory: $0) }) ?? true else { return nil }
            return file
        }
        // The files BibTeX read, not their namesakes in other folders (R18M-14).
        // shortcut: a `BIBINPUTS` set by hand may put another folder first; only latexmk's rule tells.
        func relevant(_ candidates: [URL], names: [String], ext: String) -> [URL] {
            guard !names.isEmpty else { return candidates }
            let files = names.map { $0.lowercased().hasSuffix(".\(ext)") ? $0 : "\($0).\(ext)" }
            let read = files.compactMap { file in
                recorded?.first {
                    // A database that is gone, or on an SSH device, tells nothing; a style may be TeX's own.
                    ($0 == file || $0.hasSuffix("/" + file)) && (ext == "bst" || inProject($0, from: mainDirectory) != nil)
                }
            }
            if read.count == files.count { return read.compactMap { inProject($0, from: mainDirectory) } }
            return zip(names, files).flatMap { name, file in
                ranIn.flatMap { inProject(file, from: $0) }.map { [$0] } ?? matching(candidates, names: [name], ext: ext)
            }
        }
        let relevantEntries = relevant(bibFiles, names: declaredBibs, ext: "bib")
            + relevant(bstFiles, names: declaredBsts, ext: "bst")
        let bblMod = modified(bbl) ?? .distantPast
        // Files written together in one checkout, copy, or test fixture can
        // differ by a few milliseconds regardless of creation order; still
        // flag any source newer than the recorder/fdb or strictly newer than
        // the secondary `.bbl` itself (R14M-25).
        if let newestEntry = relevantEntries.compactMap(modified).max(),
           newestEntry > bblMod,
           newestEntry > built || newestEntry.timeIntervalSince(bblMod) > 0.5 {
            return true
        }
        guard let aux else { return false }
        guard let bblData = try? Data(contentsOf: bbl) else { return true }
        let bblText = String(decoding: bblData, as: UTF8.self)
        let control = controlKeys(in: log)
        for key in captureLists(auxCitationRegex, in: aux) where key != "*" && !control.contains(key) {
            if !bblText.contains("{\(key)}") { return true }
        }
        if let auxAbxCiteRegex {
            let ns = aux as NSString
            for match in auxAbxCiteRegex.matches(in: aux, range: NSRange(location: 0, length: ns.length)) {
                let key = ns.substring(with: match.range(at: 2))
                if !bblText.contains("\\entry{\(key)}") { return true }
            }
        }
        return false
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

    /// `\includepdf`, an `overpic` environment and `\addplot graphics` read a
    /// figure; `\includegraphics` is scanned with balanced options and overlays
    /// by `scanIncludeGraphics`. A name may hold a braced part (`{fig.v1}.png`).
    private static let otherGraphicsRegex = try? NSRegularExpression(
        pattern: #"(?:\\includepdf|\\begin\s*\{overpic\}|"# + addplot
            + #"graphics)"# + plotOptions + #"\s*\{((?:[^{}]|\{[^{}]*\})+)\}"#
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

    /// Scans `\includegraphics` (optional `*`, interleaved balanced `[...]`
    /// option groups and `<...>` Beamer overlays, `{name}`) in `source`,
    /// returning UTF-16 command offsets and trimmed figure names.
    private static func scanIncludeGraphics(in source: String) -> [(Int, String)] {
        let units = Array(source.utf16)
        let n = units.count
        var results: [(Int, String)] = []
        let target: [UInt16] = Array("includegraphics".utf16)

        func isLetter(_ u: UInt16) -> Bool { (65...90).contains(u) || (97...122).contains(u) }
        func isSpace(_ u: UInt16) -> Bool { u == 32 || u == 9 || u == 10 || u == 13 }

        func skipSpaceAndComments(_ pos: Int) -> Int {
            var p = pos
            while p < n {
                if isSpace(units[p]) {
                    p += 1
                } else if units[p] == 37 { // '%'
                    p = TeXSourceScan.contentEnd(units, from: p)
                } else {
                    break
                }
            }
            return p
        }

        func skipOneBracketGroup(from start: Int) -> Int? {
            var p = skipSpaceAndComments(start)
            guard p < n, units[p] == 91 else { return nil } // '['
            p += 1
            var braceDepth = 0
            var bracketDepth = 1
            while p < n, bracketDepth > 0 {
                let u = units[p]
                if u == 92 { // '\'
                    p = min(p + 2, n)
                    continue
                }
                if u == 37 { // '%'
                    p = TeXSourceScan.contentEnd(units, from: p)
                    continue
                }
                if u == 123 { // '{'
                    braceDepth += 1
                } else if u == 125 { // '}'
                    if braceDepth > 0 {
                        braceDepth -= 1
                    } else {
                        return nil
                    }
                } else if braceDepth == 0 {
                    if u == 91 { bracketDepth += 1 }
                    else if u == 93 { bracketDepth -= 1 }
                }
                p += 1
            }
            return bracketDepth == 0 ? p : nil
        }

        func skipOverlay(from start: Int) -> Int? {
            var p = skipSpaceAndComments(start)
            guard p < n, units[p] == 60 else { return nil } // '<'
            let lineEnd = TeXSourceScan.contentEnd(units, from: p)
            p += 1
            while p < lineEnd {
                if units[p] == 62 { return p + 1 } // '>'
                p += 1
            }
            return nil
        }

        func parseBraced(from start: Int) -> (String, Int)? {
            var p = skipSpaceAndComments(start)
            guard p < n, units[p] == 123 else { return nil } // '{'
            p += 1
            let contentStart = p
            var depth = 1
            while p < n, depth > 0 {
                let u = units[p]
                if u == 92 { // '\'
                    p = min(p + 2, n)
                    continue
                }
                if u == 37 { // '%'
                    p = TeXSourceScan.contentEnd(units, from: p)
                    continue
                }
                if u == 123 { depth += 1 }
                else if u == 125 { depth -= 1 }
                p += 1
            }
            guard depth == 0 else { return nil }
            let raw = String(decoding: units[contentStart..<(p - 1)], as: UTF16.self)
                .trimmingCharacters(in: .whitespacesAndNewlines)
            return raw.isEmpty ? nil : (raw, p)
        }

        var i = 0
        while i < n {
            let u = units[i]
            if u == 37 { // '%'
                i = TeXSourceScan.contentEnd(units, from: i)
                continue
            }
            guard u == 92 else { i += 1; continue } // '\'
            let cmdStart = i
            i += 1
            guard i < n else { break }
            let nameStart = i
            if isLetter(units[i]) {
                while i < n, isLetter(units[i]) { i += 1 }
            } else {
                if TeXSourceScan.lineBreakLength(units, at: i) == 0 { i += 1 }
                continue
            }
            guard i - nameStart == target.count,
                  (0..<target.count).allSatisfy({ units[nameStart + $0] == target[$0] }) else {
                continue
            }
            var after = i
            let starPos = skipSpaceAndComments(after)
            if starPos < n, units[starPos] == 42 { after = starPos + 1 } // optional '*'
            while true {
                if let next = skipOneBracketGroup(from: after) {
                    after = next
                } else if let next = skipOverlay(from: after) {
                    after = next
                } else {
                    break
                }
            }
            if let (name, end) = parseBraced(from: after) {
                results.append((cmdStart, name))
                i = end
            }
        }
        return results
    }

    /// The figures comment-free `source` includes, in source order, each
    /// `\graphicspath` list it sets, and the list in force where it ends,
    /// which the files it reads inherit: for a main file, where its body
    /// ends, before `\end{document}` closes the body's group. A list set
    /// inside any other group (braces, an environment) ends with it.
    public static func graphics(in source: String, atCommand: ((Int, GraphicsPathInForce) -> Void)? = nil) -> (
        references: [Graphic], graphicsPaths: [[String]], atEnd: GraphicsPathInForce
    ) {
        enum Event { case figure(String), list([String]), readsFile, open, close(endsDocument: Bool) }
        let source = blankingLiteralsAndVerbatim(source)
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
        let events = scanIncludeGraphics(in: source).map { ($0.0, Event.figure($0.1)) }
            + matches(otherGraphicsRegex).map { ($0.range.location, Event.figure(group($0))) }
            + lists.map { ($0.match.range.location, Event.list($0.paths)) }
            + matches(readsFileRegex).map { ($0.range.location, Event.readsFile) }
            + groups
        var inForce = GraphicsPathInForce.inherited
        var outer: [GraphicsPathInForce] = []
        var bodyEnd: GraphicsPathInForce?
        var references: [Graphic] = []
        for (offset, event) in events.sorted(by: { $0.0 < $1.0 }) {
            switch event {
            case let .figure(name):
                atCommand?(offset, inForce)
                references.append(Graphic(name: name, graphicsPath: inForce))
            case let .list(paths): inForce = .declared(paths)
            case .readsFile:
                atCommand?(offset, inForce)
                inForce = .unknown
            case .open: outer.append(inForce)
            case let .close(endsDocument):
                if endsDocument, bodyEnd == nil { bodyEnd = inForce }
                // A group this file did not open began in another file.
                inForce = outer.popLast() ?? .unknown
            }
        }
        return (references, lists.map(\.paths), bodyEnd ?? (outer.isEmpty ? inForce : .unknown))
    }

    /// `text` with inline literal command arguments and verbatim/comment
    /// environment blocks blanked to spaces, preserving line breaks and UTF-8 /
    /// UTF-16 offsets so no command shown there names a file or alters groups.
    /// `body` gets the UTF-8 range each such environment prints, with its options.
    public static func blankingLiteralsAndVerbatim(
        _ text: String, verbatimEnvironments: Set<String> = [], body: ((_ environment: String, Range<Int>) -> Void)? = nil
    ) -> String {
        var bytes = Array(text.utf8)
        let n = bytes.count
        var declared = verbatimEnvironments
        let beginBytes = Array("begin".utf8)

        func blank(_ range: Range<Int>) {
            // Multi-byte UTF-8 sequences stay whole, keeping UTF-8 and UTF-16 offsets identical;
            // no non-ASCII byte can start or participate in a TeX command or delimiter.
            for k in range where bytes[k] < 0x80 && bytes[k] != 0x0A && bytes[k] != 0x0D {
                bytes[k] = 0x20
            }
        }

        func matchEnv(at pos: Int, keyword: [UInt8], limit: Int) -> (name: String, end: Int)? {
            var p = pos
            guard p < limit, bytes[p] == 0x5C else { return nil } // '\'
            p += 1
            guard p + keyword.count <= limit else { return nil }
            for k in 0..<keyword.count where bytes[p + k] != keyword[k] { return nil }
            p += keyword.count
            if p < limit, (0x41...0x5A).contains(bytes[p]) || (0x61...0x7A).contains(bytes[p]) { return nil }
            while p < limit, bytes[p] == 0x20 || bytes[p] == 0x09 { p += 1 }
            guard p < limit, bytes[p] == 0x7B else { return nil } // '{'
            p += 1
            let nameStart = p
            while p < limit, bytes[p] != 0x7D, bytes[p] != 0x0A, bytes[p] != 0x0D { p += 1 }
            guard p < limit, bytes[p] == 0x7D else { return nil } // '}'
            let name = String(decoding: bytes[nameStart..<p], as: UTF8.self)
                .trimmingCharacters(in: .whitespaces)
            return (name, p + 1)
        }

        var i = 0
        lines: while i < n {
            let contentEnd = TeXSourceScan.contentEnd(bytes, from: i)
            let lineEnd = contentEnd + TeXSourceScan.lineBreakLength(bytes, at: contentEnd)
            var p = i
            while p < contentEnd {
                if bytes[p] == 0x25 { // '%'
                    break
                }
                guard bytes[p] == 0x5C else { p += 1; continue } // '\'
                var nameEnd = p + 1
                while nameEnd < contentEnd, (0x41...0x5A).contains(bytes[nameEnd]) || (0x61...0x7A).contains(bytes[nameEnd]) {
                    nameEnd += 1
                }
                if nameEnd == p + 1 {
                    p = min(p + 2, contentEnd)
                    continue
                }
                let nameRange = (p + 1)..<nameEnd
                if let (env, nextPos) = matchEnv(at: p, keyword: beginBytes, limit: contentEnd),
                   verbatimEnvs.contains(env) || declared.contains(env) {
                    let end = TeXSourceScan.verbatimEnd(bytes, name: env, from: nextPos) ?? n..<n
                    body?(env, nextPos..<end.lowerBound)
                    i = end.upperBound
                    blank(p..<i)
                    continue lines
                }
                let added = TeXSourceScan.verbatimDeclaration(bytes, name: nameRange)
                if !added.isEmpty { declared.formUnion(added) }
                if let literalEnd = literalSpanEnd(bytes, name: nameRange, lineEnd: contentEnd) {
                    blank(nameEnd..<literalEnd)
                    p = literalEnd
                    continue
                }
                p = nameEnd
            }
            i = lineEnd
        }
        return String(decoding: bytes, as: UTF8.self)
    }

    /// What the export knows of a file that `\IfFileExists{name}` tests.
    public enum TestedFile: Equatable, Sendable {
        /// TeX finds it, and the bundle ships it.
        case found
        /// TeX looks for it nowhere else, and no source makes it.
        case absent
        case unknown
    }

    /// Whether `source` may write a file its paper then tests, or have
    /// `\IfFileExists` look in more folders: an absent file proves nothing then.
    public static func mayMakeTestedFiles(_ source: String) -> Bool {
        ["filecontents", "\\openout", "\\newwrite", "\\write18", "\\newoutputstream", "ShellEscape", "VerbatimOut", "verbatimwrite", "input@path"]
            .contains { source.contains($0) }
    }

    private static let fileTestRegex = try? NSRegularExpression(pattern: #"\\(?:Input)?IfFileExists\*?\s*\{([^{}]*)\}"#)

    /// The UTF-8 ranges of `source`, in order and apart, that the build surely
    /// never reads (R18M-05): the branch of `\IfFileExists{name}{yes}{no}`
    /// that `tested` rules out, and in the main file all after the
    /// `\end{document}` that ends it.
    public static func unreadRanges(
        in source: String, isMain: Bool, verbatimEnvironments: Set<String> = [], tested: (String) -> TestedFile
    ) -> [Range<Int>] {
        guard source.contains("IfFileExists") || isMain else { return [] }
        var code = Array(blankingLiteralsAndVerbatim(source, verbatimEnvironments: verbatimEnvironments).utf8)
        var at = 0
        while at < code.count {
            if code[at] == 0x25 { // '%'
                let end = TeXSourceScan.contentEnd(code, from: at)
                for i in at..<end where code[i] < 0x80 { code[i] = 0x20 }
                at = end
            } else {
                at += code[at] == 0x5C ? 2 : 1 // '\'
            }
        }
        var ranges: [Range<Int>] = []
        let text = String(decoding: code, as: UTF8.self)
        for match in fileTestRegex?.matches(in: text, range: NSRange(location: 0, length: text.utf16.count)) ?? [] {
            guard let range = Range(match.range, in: text), let name = Range(match.range(at: 1), in: text) else { continue }
            let file = text[name].trimmingCharacters(in: .whitespacesAndNewlines)
            // A build makes such a file: `\IfFileExists{main.bbl}{…}{\bibliography{refs}}` reads both.
            let ext = (file as NSString).pathExtension.lowercased()
            guard !file.isEmpty, !file.contains("#"), !file.contains("\\"),
                  !generatedRecorderExtensions.contains(ext), !toolOutputExtensions.contains(ext) else { continue }
            let answer = tested(file)
            guard answer != .unknown,
                  let yes = bracedGroup(code, from: text.utf8.distance(from: text.startIndex, to: range.upperBound)) else { continue }
            if answer == .absent {
                ranges.append(yes)
            } else if let no = bracedGroup(code, from: yes.upperBound + 1) {
                ranges.append(no)
            }
        }
        if isMain, let end = documentEnd(code) { ranges.append(end..<code.count) }
        // A test inside a branch that is not read either lies in its range.
        var apart: [Range<Int>] = []
        for range in ranges.sorted(by: { $0.lowerBound < $1.lowerBound }) where !range.isEmpty {
            if let last = apart.last, range.lowerBound < last.upperBound {
                apart[apart.count - 1] = last.lowerBound..<max(last.upperBound, range.upperBound)
            } else {
                apart.append(range)
            }
        }
        return apart
    }

    /// What the `{…}` after `start`, past blanks but no empty line, holds.
    private static func bracedGroup(_ code: [UInt8], from start: Int) -> Range<Int>? {
        var open = start
        var breaks = 0
        while open < code.count, breaks < 2, [0x20, 0x09, 0x0A, 0x0D].contains(code[open]) {
            let lineBreak = TeXSourceScan.lineBreakLength(code, at: open)
            breaks += lineBreak > 0 ? 1 : 0
            open += max(lineBreak, 1)
        }
        guard breaks < 2, open < code.count, code[open] == 0x7B else { return nil } // '{'
        var depth = 0
        var at = open
        while at < code.count {
            switch code[at] {
            case 0x5C: at += 1 // '\'
            case 0x7B: depth += 1
            case 0x7D: // '}'
                depth -= 1
                if depth == 0 { return open + 1..<at }
            default: break
            }
            at += 1
        }
        return nil
    }

    private static let documentMarkRegex = try? NSRegularExpression(
        pattern: #"\\(?:(begin|end)[ \t]*\{([^{}\r\n]*)\}([ \t]*(?=[\r\n]|\z))?"#
            // Names of conditionals that do not run here.
            + #"|(?:newif|string|noexpand)\s*\\[A-Za-z@]+|let\s*\\[A-Za-z@]+\s*=?\s*(?:\\[A-Za-z@]+)?"#
            // `\ifthenelse{…}{…}{…}` and its like have no `\fi`; `\iff` is a symbol.
            + #"|(fi(?![A-Za-z@])|(?!iff(?![A-Za-z@]))if[A-Za-z@]*+(?!\s*\{))|.)|([{}])"#,
        options: .dotMatchesLineSeparators
    )

    /// The offset after the `\end{document}` that surely ends the comment-free
    /// `code`: outside braces, conditionals and every other environment, with
    /// nothing after it on its line and no `\fi` later that closes a
    /// conditional around it. Nil when in doubt, as after printed text this
    /// scan does not know.
    private static func documentEnd(_ code: [UInt8]) -> Int? {
        let text = String(decoding: code, as: UTF8.self)
        let ns = text as NSString
        var depth = 0, conditionals = 0
        var open: [String] = []
        var end: Int?
        for match in documentMarkRegex?.matches(in: text, range: NSRange(location: 0, length: ns.length)) ?? [] {
            func group(_ index: Int) -> String? {
                match.range(at: index).location == NSNotFound ? nil : ns.substring(with: match.range(at: index))
            }
            if let brace = group(5) {
                depth = max(depth + (brace == "{" ? 1 : -1), 0)
            } else if let word = group(4), depth == 0 || end != nil {
                conditionals += word == "fi" ? -1 : 1
                if conditionals < 0 {
                    if end != nil { return nil }
                    conditionals = 0
                }
            } else if end == nil, depth == 0, let name = group(2) {
                if group(1) == "begin" {
                    open.append(name)
                } else if name != "document" {
                    if let last = open.lastIndex(of: name) { open.removeSubrange(last...) }
                } else if open == ["document"], conditionals == 0, group(3) != nil {
                    end = ns.substring(to: NSMaxRange(match.range(at: 2)) + 1).utf8.count
                }
            }
        }
        return end
    }

    /// tcolorbox's own listing environments: they typeset their body too.
    public static let tcolorboxExamples = ["tcblisting": true, "tcblisting*": true]

    /// The tcolorbox listings that `text`, without comments and printed text,
    /// declares, and whether each runs its body: tcolorbox does unless the
    /// options say `listing only`.
    /// shortcut: a style or `\tcbset` that says it is not followed, so such a body still names files.
    public static func declaredExamples(in text: String) -> [String: Bool] {
        let bytes = Array(text.utf8)
        var found: [String: Bool] = [:]
        for match in exampleDeclarationRegex?.matches(in: text, range: NSRange(location: 0, length: text.utf16.count)) ?? [] {
            guard let word = Range(match.range(at: 1), in: text) else { continue }
            let start = text.utf8.distance(from: text.startIndex, to: word.lowerBound)
            let end = text.utf8.distance(from: text.startIndex, to: word.upperBound)
            guard let name = TeXSourceScan.verbatimDeclaration(bytes, name: start..<end).first else { continue }
            var at = end
            if let options = optionGroup(bytes, from: at), bytes[options.lowerBound - 1] == 0x5B { at = options.upperBound + 1 }
            guard let nameGroup = bracedGroup(bytes, from: at) else { continue }
            found[name] = (runsExample(bytes, optionsFrom: nameGroup.upperBound + 1) ?? true) || found[name] == true
        }
        return found
    }

    /// The bodies in `text` that the listings of `examples` also run, each
    /// apart: one that only prints after all, by a style, hides nothing of another.
    public static func exampleBodies(in text: String, verbatimEnvironments: Set<String>, examples: [String: Bool]) -> [String] {
        guard examples.keys.contains(where: text.contains) else { return [] }
        let bytes = Array(text.utf8)
        var bodies: [String] = []
        _ = blankingLiteralsAndVerbatim(text, verbatimEnvironments: verbatimEnvironments) { environment, range in
            guard let runs = examples[environment], runsExample(bytes, optionsFrom: range.lowerBound) ?? runs else { return }
            bodies.append(String(decoding: bytes[range], as: UTF8.self))
        }
        return bodies
    }

    private static let exampleDeclarationRegex = try? NSRegularExpression(
        pattern: #"\\((?:re)?newtcblisting|(?:New|Renew|Provide|Declare)TCBListing)(?![A-Za-z])"#
    )
    private static let exampleModeRegex = try? NSRegularExpression(
        pattern: #"(?:^|,)\s*(?:(listing\s+only)|text\s+only|(?:listing|text)\s+(?:and|side|outside|above\*?)\s+(?:listing|text))\s*(?=,|$)"#
    )

    /// Whether the options in the groups at `start` make tcolorbox run the
    /// listing's body, or nil when they do not say. A brace group in them is a value.
    private static func runsExample(_ code: [UInt8], optionsFrom start: Int) -> Bool? {
        var at = start
        var runs: Bool?
        while let options = optionGroup(code, from: at) {
            var depth = 0
            let keys = String(decoding: code[options].filter { byte in
                if byte == 0x7B { depth += 1 } else if byte == 0x7D { depth -= 1; return false }
                return depth == 0
            }, as: UTF8.self)
            for mode in exampleModeRegex?.matches(in: keys, range: NSRange(location: 0, length: keys.utf16.count)) ?? [] {
                runs = mode.range(at: 1).location == NSNotFound || runs == true
            }
            at = options.upperBound + 1
        }
        return runs
    }

    /// What the `{…}` or `[…]` after `start` holds. A `]` in braces ends no option.
    private static func optionGroup(_ code: [UInt8], from start: Int) -> Range<Int>? {
        if let group = bracedGroup(code, from: start) { return group }
        var open = start
        while open < code.count, code[open] == 0x20 || code[open] == 0x09 { open += 1 }
        guard open < code.count, code[open] == 0x5B else { return nil } // '['
        return optionEnd(code, from: open).map { open + 1..<$0 }
    }

    /// The first `]` after the `[` at `open` that is outside braces.
    private static func optionEnd(_ code: [UInt8], from open: Int) -> Int? {
        var depth = 0
        var at = open + 1
        while at < code.count {
            switch code[at] {
            case 0x5C: at += 1 // '\'
            case 0x7B: depth += 1
            case 0x7D: // '}'
                depth -= 1
                if depth < 0 { return nil }
            case 0x5D where depth == 0: return at
            default: break
            }
            at += 1
        }
        return nil
    }

    private static let optionedCommandRegex = try? NSRegularExpression(
        pattern: #"\\(?:lstinputlisting|(?:verbatim|[BL]?Verbatim)[iI]nput|inputminted|loadglsentries|pgfplotstable(?:typeset|read)|csv(?:autotabular|reader)|DTLload(?:raw)?db|usepackage|RequirePackage(?:WithOptions)?|documentclass|LoadClass(?:WithOptions)?)\*?\s*\["#
    )

    /// `text` with the brackets and escaped characters blanked inside the
    /// `[options]` of the commands `references` reads, so that its patterns
    /// see where the options really end (R18M-07): `[caption={array[i]}]`.
    private static func blankingOptionBrackets(_ text: String) -> String {
        var bytes = Array(text.utf8)
        for match in optionedCommandRegex?.matches(in: text, range: NSRange(location: 0, length: text.utf16.count)) ?? [] {
            guard let range = Range(match.range, in: text) else { continue }
            let open = text.utf8.distance(from: text.startIndex, to: range.upperBound) - 1
            guard let end = optionEnd(bytes, from: open) else { continue }
            var at = open + 1
            while at < end {
                if bytes[at] == 0x5C, at + 1 < end, [0x5B, 0x5C, 0x5D, 0x7B, 0x7D].contains(bytes[at + 1]) {
                    (bytes[at], bytes[at + 1]) = (0x20, 0x20)
                    at += 1
                } else if bytes[at] == 0x5B || bytes[at] == 0x5D {
                    bytes[at] = 0x20
                }
                at += 1
            }
        }
        return String(decoding: bytes, as: UTF8.self)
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

    /// The end of an inline literal command's argument on the current line.
    static func literalSpanEnd(_ bytes: [UInt8], name: Range<Int>, lineEnd: Int) -> Int? {
        TeXSourceScan.literalEnd(bytes, name: name)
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
        #"\\DTLload(?:raw)?db(?:\s*\[[^\]]*\])?\s*\{[^{}]*\}\s*\{([^{}]+)\}"#,
    ].map { try? NSRegularExpression(pattern: $0) }

    /// The imports, the `.sty`/`.cls`/`.bst` names, the literal names a
    /// conditional input tests, the listings, glossary files and data files
    /// written in `source`.
    public static func references(in source: String, verbatimEnvironments: Set<String> = []) -> (
        imports: [Import], styles: [(name: String, ext: String)], conditionals: [String],
        listings: [String], glossaries: [String], data: [String]
    ) {
        // A list may break its lines with `%`, which `stripComments` keeps.
        let stripped = blankingOptionBrackets(blankingLiteralsAndVerbatim(
            stripComments(source, verbatimEnvironments: verbatimEnvironments),
            verbatimEnvironments: verbatimEnvironments
        )
            .replacingOccurrences(of: "%\r\n", with: "\n").replacingOccurrences(of: "%\n", with: "\n"))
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

    static let verbatimEnvs: Set<String> = TeXSourceScan.verbatimEnvironments

    /// The verbatim environments `text` declares, delegating to
    /// `TeXSourceScan.verbatimDeclaration` so multi-line declarations and
    /// `\NewTCBListing` / `\renewtcblisting` stay in sync across scanners.
    public static func declaredVerbatimEnvironments(in text: String) -> Set<String> {
        let bytes = Array(text.utf8)
        var names = Set<String>()
        var i = 0
        while i < bytes.count {
            if bytes[i] == 0x25 {
                i = TeXSourceScan.contentEnd(bytes, from: i)
                continue
            }
            guard bytes[i] == 0x5C else { i += 1; continue }
            var end = i + 1
            while end < bytes.count, (0x41...0x5A).contains(bytes[end]) || (0x61...0x7A).contains(bytes[end]) { end += 1 }
            if end > i + 1 {
                names.formUnion(TeXSourceScan.verbatimDeclaration(bytes, name: (i + 1)..<end))
                i = end
            } else {
                i = min(end + 1, bytes.count)
            }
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
    /// `\endverbatim` in a definition), and a new catcode for `%` (R12M-06).
    private static let printedPercentRegex = try? NSRegularExpression(
        pattern: #"\\(?:(?:Make|Delete|Define|Undefine)ShortVerb|lst(?:Make|Delete)ShortInline|newmint(?:inline)?|(?:new|renew|provide)verbcommand|DeclareUrlCommand|end(?:verbatim|Verbatim|alltt)|VerbatimEnvironment|dospecials|@sanitize)(?:[^a-zA-Z@]|$)"#
            + #"|\\(?:char_set_catcode|cctab_)|\\(?:init|save|luatex)?catcodetable(?:[^a-zA-Z@]|$)"#
            + #"|\\@makeother\s*\{?\s*\\%"#
            + #"|\\(?:New|Renew|Provide|Declare)(?:DocumentCommand|DocumentEnvironment|(?:Total)?TCBox)\s*(?:\[[^\]]*\]\s*)?\{?\s*\\?[^\s{}\[\\]+\s*\}?\s*\{(?:[^{}v]|\{(?:[^{}]|\{[^{}]*\})*\})*v"#
    )

    /// A TeX character number can be decimal, octal, hexadecimal or a
    /// backtick character constant. Macro-expanded or line-continued numbers are unknown.
    private static let catcodeRegex = try? NSRegularExpression(
        pattern: #"\\catcode(?![a-zA-Z@])\s*(?:\+\s*)*(?:([0-9]+)|'([0-7]+)|"([0-9A-F]+)|`\\?([^\r\n]))?"#
    )

    private static func mayChangePercentCatcode(_ text: String) -> Bool {
        guard text.contains("\\catcode") else { return false }
        guard let catcodeRegex else { return true }
        let code = text as NSString
        return catcodeRegex.matches(in: text, range: NSRange(location: 0, length: code.length)).contains { match in
            for (group, radix) in [(1, 10), (2, 8), (3, 16)] where match.range(at: group).location != NSNotFound {
                let range = match.range(at: group)
                let after = NSMaxRange(range)
                if after < code.length {
                    let next = code.character(at: after)
                    if next == 0x5C || next == 0x25 { return true } // '\' or '%'
                }
                guard let number = Int(code.substring(with: range), radix: radix) else { return true }
                return number == 37
            }
            guard match.range(at: 4).location != NSNotFound else { return true }
            let character = code.substring(with: match.range(at: 4))
            return character == "%" || character == "^"
        }
    }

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
            guard matches(printedPercentRegex, text) || text.contains("\\catcode") else { continue }
            let code = NSMutableString(string: stripComments(text, verbatimEnvironments: verbatimEnvironments))
            _ = bodies?.replaceMatches(in: code, range: NSRange(location: 0, length: code.length), withTemplate: "")
            let commands = blankingLiterals(code as String)
            guard matches(printedPercentRegex, commands) || mayChangePercentCatcode(commands) else { continue }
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
        // The `\end{name}` of the verbatim environment being copied.
        var verbatimEnd: Range<Int>? = nil
        // The `{` a URL-like argument left open at the end of an earlier line.
        var braceDepth = 0

        /// The braces a `\url{`-like argument from `name` leaves open at `end`.
        func openBraces(name: Range<Int>, end: Int) -> Int {
            let cmd = String(decoding: bytes[name], as: UTF8.self)
            guard ["url", "nolinkurl", "path", "href", "doi"].contains(cmd) else { return 0 }
            var k = name.upperBound
            while k < end, bytes[k] == 0x20 || bytes[k] == 0x09 { k += 1 }
            if cmd == "href", k < end, bytes[k] == 0x5B { // optional [...]
                var bracketBraceDepth = 0
                k += 1
                while k < end, bracketBraceDepth > 0 || bytes[k] != 0x5D {
                    if bytes[k] == 0x7B { bracketBraceDepth += 1 }
                    else if bytes[k] == 0x7D, bracketBraceDepth > 0 { bracketBraceDepth -= 1 }
                    k += 1
                }
                guard k < end else { return 0 }
                k += 1
                while k < end, bytes[k] == 0x20 || bytes[k] == 0x09 { k += 1 }
            }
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
                if let end = verbatimEnd {
                    let copied = p < end.lowerBound ? min(contentEnd, end.lowerBound) : end.upperBound
                    lineOut.append(contentsOf: bytes[p..<copied])
                    p = copied
                    if p == end.upperBound { verbatimEnd = nil }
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
                        verbatimEnd = TeXSourceScan.verbatimEnd(bytes, name: name, from: nextPos) ?? n..<n
                        onlyWhitespaceBeforeComment = false
                        atTop = false
                        continue
                    }
                    // Check inline literal commands (\verb, \Verb, \SaveVerb, \lstinline, \mintinline, \mint, \url, \href, \path, \nolinkurl, \doi).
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
                    // Consume `\\` as a pair so `\\\url{...}` leaves the third `\`
                    // for the command that follows (R15M-14).
                    if p + 1 < contentEnd, bytes[p + 1] == 0x5C {
                        lineOut.append(0x5C)
                        lineOut.append(0x5C)
                        p += 2
                        onlyWhitespaceBeforeComment = false
                        atTop = false
                        continue
                    }
                    lineOut.append(0x5C)
                    p += 1
                    onlyWhitespaceBeforeComment = false
                    atTop = false
                    if p < contentEnd, bytes[p] == 0x25 {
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
        guard let newest = candidates.first else { return nil }
        let newestTeX = sources.compactMap(modified).max()
        let newestBib = bibInputs.compactMap(modified).max()
        let fresh = modified(newest).map { $0 >= newestInput } ?? false
        if canShipBBL(
            newest,
            main: mainStd,
            root: rootStd,
            sources: sources,
            bibInputs: bibInputs,
            newestTeX: newestTeX,
            newestBib: newestBib,
            fresh: fresh
        ) {
            return newest
        }
        guard let staged = rebuildBBL(newest, mainDirectory: mainStd.deletingLastPathComponent(), newestTeX: newestTeX, path: path) else {
            throw StaleBibliographyError(bbl: beside.lastPathComponent)
        }
        return staged
    }

    private struct BiberCitation: Hashable {
        let section: String
        let key: String
    }

    private static let bcfSectionRegex = try? NSRegularExpression(
        pattern: #"<bcf:section\s+number="(\d+)"[^>]*>([\s\S]*?)</bcf:section>"#
    )
    private static let bcfCitekeyRegex = try? NSRegularExpression(
        pattern: #"<bcf:citekey\b[^>]*>([^<]+)</bcf:citekey>"#
    )

    /// True when `bbl` can ship as-is without rebuilding:
    /// - Non-Biber (plain BibTeX and `biblatex` with `backend=bibtex`, which
    ///   has no `.bcf`) fresh `.bbl` ships directly.
    /// - Biber (`.bcf` exists) requires a current finished `.aux` and complete
    ///   `.bcf` (`</bcf:controlfile>`) whose `(section, citekey)` set matches
    ///   the `.bbl` (handling `crossref`/`xref`/`related`/`@set` auxiliary
    ///   entries, `\keyalias`, 0-citation builds, and `\nocite{*}` when Biber
    ///   already ran after all sources or `.blg` is absent on a fresh build)
    ///   and covers every `\abx@aux@cite{sec}{key}` in the `.aux` files.
    /// - A non-fresh `.bbl` must also have been hand-edited after its `.blg`,
    ///   have no newer `.bib`/`.bst`, and have a current finished `.aux`.
    private static func canShipBBL(
        _ bbl: URL,
        main: URL,
        root: URL,
        sources: [URL],
        bibInputs: [URL],
        newestTeX: Date?,
        newestBib: Date?,
        fresh: Bool
    ) -> Bool {
        let stem = bbl.deletingPathExtension()
        let auxURL = stem.appendingPathExtension("aux")
        let bcfURL = stem.appendingPathExtension("bcf")
        let blgURL = stem.appendingPathExtension("blg")
        let aux = try? String(contentsOf: auxURL, encoding: .utf8)
        let biber = FileManager.default.fileExists(atPath: bcfURL.path)
        if fresh && !biber {
            return true
        }
        let bblMod = modified(bbl)
        let blgMod = modified(blgURL)
        let fdbCurrent = !fresh && BibliographyProvenance.isBibliographyCurrent(
            bbl: bbl, main: main, root: root, sources: sources, bibInputs: bibInputs
        )
        if !fresh && !fdbCurrent {
            guard let bblMod, let blgMod, bblMod > blgMod else { return false }
            if let newestBib, newestBib > bblMod { return false }
            if let newestTeX, (modified(auxURL) ?? .distantPast) < newestTeX { return false }
        }
        guard let aux, aux.contains("\\@abspage@last") else { return false }
        if fdbCurrent && !biber {
            return true
        }
        var auxTexts = [aux]
        for rawLine in aux.split(whereSeparator: \.isNewline) {
            let line = String(rawLine)
            guard line.hasPrefix("\\@input{"), line.hasSuffix("}") else { continue }
            let chapter = String(line.dropFirst("\\@input{".count).dropLast())
            guard let chapAux = try? String(contentsOf: bbl.deletingLastPathComponent().appendingPathComponent(chapter), encoding: .utf8) else {
                return false
            }
            auxTexts.append(chapAux)
        }
        let combinedAux = auxTexts.joined(separator: "\n")
        guard let bblData = try? Data(contentsOf: bbl) else { return false }
        let bblText = String(decoding: bblData, as: UTF8.self)
        if biber {
            if !fdbCurrent, let newestTeX,
               (modified(auxURL) ?? .distantPast) < newestTeX || (modified(bcfURL) ?? .distantPast) < newestTeX {
                return false
            }
            guard let bcf = try? String(contentsOf: bcfURL, encoding: .utf8) else { return false }
            let newestInput = [newestTeX, newestBib].compactMap { $0 }.max()
            let allowWildcard = fdbCurrent || (fresh && (blgMod == nil || newestInput == nil || blgMod! >= newestInput!))
            return biberCitationsMatch(bcf: bcf, aux: combinedAux, bbl: bblText, allowWildcard: allowWildcard)
        }
        guard let citeRegex = auxCitationRegex else { return false }
        let isBibLaTeXBBL = bblText.contains("\\entry{")
        let control = controlKeys(in: bibtexLog(of: bbl, root: root))
        let nsAux = combinedAux as NSString
        for match in citeRegex.matches(in: combinedAux, range: NSRange(location: 0, length: nsAux.length)) {
            let keys = nsAux.substring(with: match.range(at: 1)).split(separator: ",")
                .map { $0.trimmingCharacters(in: .whitespacesAndNewlines) }
            for key in keys where !key.isEmpty {
                if key == "*" { return false }
                if (isBibLaTeXBBL && key == "biblatex-control") || control.contains(key) { continue }
                if !bblText.contains("{\(key)}") { return false }
            }
        }
        return true
    }

    /// Biber scopes keys by refsection. Wildcard (`\nocite{*}`) is accepted
    /// only when `allowWildcard` is true (fresh build whose Biber run is not
    /// older than the sources); otherwise Biber resolves it in staging.
    static func biberCitationsMatch(bcf: String, aux: String, bbl: String, allowWildcard: Bool = false) -> Bool {
        guard bcf.trimmingCharacters(in: .whitespacesAndNewlines).hasSuffix("</bcf:controlfile>") else {
            return false
        }
        var available = Set<BiberCitation>()
        var intrinsicAuxiliary = Set<BiberCitation>()
        var linkedTargets: [BiberCitation: [String]] = [:]
        var aliases: [BiberCitation: String] = [:]
        var section: String? = nil
        var currentEntry: BiberCitation? = nil

        func bracedArg(in line: String, after prefix: String) -> String? {
            guard line.hasPrefix(prefix), line.hasSuffix("}") else { return nil }
            let start = line.index(line.startIndex, offsetBy: prefix.count)
            let end = line.index(before: line.endIndex)
            return start <= end ? String(line[start..<end]) : nil
        }

        for rawLine in bbl.split(whereSeparator: \.isNewline) {
            let line = rawLine.trimmingCharacters(in: .whitespaces)
            if let number = bracedArg(in: line, after: "\\refsection{") {
                section = number
                currentEntry = nil
            } else if line.hasPrefix("\\endrefsection") {
                section = nil
                currentEntry = nil
            } else if line.hasPrefix("\\endentry") {
                currentEntry = nil
            } else if let number = section, line.hasPrefix("\\entry{") {
                let rest = line.dropFirst("\\entry{".count)
                if let closeKey = rest.firstIndex(of: "}") {
                    let key = String(rest[..<closeKey])
                    let entry = BiberCitation(section: number, key: key)
                    available.insert(entry)
                    currentEntry = entry
                    let afterKey = rest[rest.index(after: closeKey)...]
                    if let closeType = afterKey.firstIndex(of: "}") {
                        let options = afterKey[afterKey.index(after: closeType)...]
                        if options.contains("skipbib=true") || options.contains("dataonly=true") {
                            intrinsicAuxiliary.insert(entry)
                        }
                    }
                }
            } else if let number = section, line.hasPrefix("\\keyalias{"), line.hasSuffix("}") {
                let rest = line.dropFirst("\\keyalias{".count).dropLast()
                if let sep = rest.range(of: "}{") {
                    let alias = String(rest[..<sep.lowerBound])
                    let target = String(rest[sep.upperBound...])
                    if !alias.isEmpty && !target.isEmpty {
                        aliases[BiberCitation(section: number, key: alias)] = target
                    }
                }
            } else if let number = section, let entry = currentEntry {
                if line == "\\true{crossrefsource}" || line == "\\true{xrefsource}" {
                    intrinsicAuxiliary.insert(entry)
                } else if let parent = bracedArg(in: line, after: "\\inset{") {
                    intrinsicAuxiliary.insert(entry)
                    linkedTargets[BiberCitation(section: number, key: parent), default: []].append(entry.key)
                } else if let target = bracedArg(in: line, after: "\\strng{crossref}{")
                    ?? bracedArg(in: line, after: "\\field{crossref}{")
                    ?? bracedArg(in: line, after: "\\strng{xref}{")
                    ?? bracedArg(in: line, after: "\\field{xref}{") {
                    linkedTargets[entry, default: []].append(target)
                } else if let list = bracedArg(in: line, after: "\\field{related}{")
                    ?? bracedArg(in: line, after: "\\set{") {
                    for key in list.split(separator: ",").map({ $0.trimmingCharacters(in: .whitespaces) }) where !key.isEmpty {
                        linkedTargets[entry, default: []].append(key)
                    }
                }
            }
        }

        func canonical(_ cite: BiberCitation) -> BiberCitation {
            if let target = aliases[cite] {
                return BiberCitation(section: cite.section, key: target)
            }
            return cite
        }

        guard let citeRegex = auxAbxCiteRegex, let sectionRegex = bcfSectionRegex, let keyRegex = bcfCitekeyRegex else {
            return false
        }
        let nsAux = aux as NSString
        for match in citeRegex.matches(in: aux, range: NSRange(location: 0, length: nsAux.length)) {
            let entry = canonical(BiberCitation(
                section: nsAux.substring(with: match.range(at: 1)),
                key: nsAux.substring(with: match.range(at: 2))
            ))
            if !available.contains(entry) { return false }
        }
        let nsBcf = bcf as NSString
        var requested = Set<BiberCitation>()
        var wildcardSections = Set<String>()
        var checked = 0
        for group in sectionRegex.matches(in: bcf, range: NSRange(location: 0, length: nsBcf.length)) {
            let number = nsBcf.substring(with: group.range(at: 1))
            let body = nsBcf.substring(with: group.range(at: 2))
            let nsBody = body as NSString
            for found in keyRegex.matches(in: body, range: NSRange(location: 0, length: nsBody.length)) {
                let key = nsBody.substring(with: found.range(at: 1)).trimmingCharacters(in: .whitespacesAndNewlines)
                checked += 1
                if key == "*" {
                    guard allowWildcard else { return false }
                    wildcardSections.insert(number)
                    continue
                }
                requested.insert(canonical(BiberCitation(section: number, key: key)))
            }
        }
        var totalCitekeys = 0
        var searchStart = bcf.startIndex
        while let range = bcf.range(of: "<bcf:citekey", range: searchStart..<bcf.endIndex) {
            totalCitekeys += 1
            searchStart = range.upperBound
        }
        guard checked == totalCitekeys else { return false }
        guard requested.isSubset(of: available) else { return false }

        var allowed = requested
        var queue = Array(requested)
        while let item = queue.popLast() {
            for targetKey in linkedTargets[item] ?? [] {
                let target = canonical(BiberCitation(section: item.section, key: targetKey))
                if allowed.insert(target).inserted { queue.append(target) }
            }
        }
        let requestedSections = Set(requested.map(\.section))
        for entry in available {
            if allowed.contains(entry) || wildcardSections.contains(entry.section) { continue }
            if intrinsicAuxiliary.contains(entry) && requestedSections.contains(entry.section) { continue }
            return false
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
            let bblDir = bbl.deletingLastPathComponent()
            if tool == "bibtex", bblDir.standardizedFileURL != mainDirectory.standardizedFileURL {
                let existing = env["BIBINPUTS"] ?? ""
                env["BIBINPUTS"] = ".:\(bblDir.path):\(existing)"
            }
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
        let stripped = blankingOptionBrackets(stripComments(text)) as NSString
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
        let beginBytes = Array("begin".utf8)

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

        lines: while i < n {
            let contentEnd = TeXSourceScan.contentEnd(bytes, from: i)
            let lineEnd = contentEnd + TeXSourceScan.lineBreakLength(bytes, at: contentEnd)
            var p = i
            while p < contentEnd {
                if bytes[p] == 0x25 { break } // comment
                if bytes[p] == 0x5C {
                    if let (name, nextPos) = matchEnv(at: p, keyword: beginBytes),
                       verbatimEnvs.contains(name) || verbatimEnvironments.contains(name) {
                        let end = TeXSourceScan.verbatimEnd(bytes, name: name, from: nextPos) ?? n..<n
                        if containsDirective(bytes[nextPos..<end.lowerBound]) { return true }
                        i = end.upperBound
                        continue lines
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
