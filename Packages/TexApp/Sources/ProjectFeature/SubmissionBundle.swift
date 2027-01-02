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
        public let text: TextChanges

        public init(files: Int, latexpand: Bool, missingFigures: [String], text: TextChanges = TextChanges()) {
            self.files = files
            self.latexpand = latexpand
            self.missingFigures = missingFigures
            self.text = text
        }
    }

    /// What the export did with the text of the sources, besides dropping comments.
    public struct TextChanges: Equatable, Sendable {
        /// Text behind the `\end{document}` that ends the paper stayed out.
        public var cutAfterEnd = false
        /// Text behind the last `\end{document}` ships: the scan is not sure that the paper ends there.
        public var keptAfterEnd = false
        /// The `\iffalse … \fi` blocks whose text stayed out.
        public var emptiedBlocks = 0
        /// Comments that ship, because taking them out could change the paper.
        public var keptComments = 0

        public init() {}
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

    /// Two or more archive entries spell the same directory differently in case
    /// (e.g. `Figs/a.pdf` and `figs/b.pdf`), which collapses on APFS and breaks
    /// the exported bundle on case-sensitive systems such as arXiv/Linux (MS-01).
    public struct CaseCollisionError: LocalizedError, Equatable {
        public let collisions: [[String]]
        public init(collisions: [[String]]) {
            self.collisions = collisions
        }
        public var errorDescription: String? {
            let pairs = collisions.map { $0.joined(separator: " vs ") }.joined(separator: "; ")
            return "Cannot export because the paper spells the same folder with different letter case (\(pairs)), which collapses on a case-insensitive filesystem. Use one consistent folder spelling and export again."
        }
    }

    /// Groups of distinct directory spellings in `paths` that collide under
    /// APFS case- and normalization-insensitive matching (e.g. `["Figs", "figs"]`
    /// or NFC vs NFD Unicode spellings).
    public static func caseCollidingDirectorySpellings(in paths: [String]) -> [[String]] {
        var byFolded: [String: [[UInt8]: String]] = [:]
        for path in paths {
            let parts = path.split(separator: "/")
            guard parts.count > 1 else { continue }
            var prefix = ""
            for dir in parts.dropLast() {
                prefix = prefix.isEmpty ? String(dir) : prefix + "/" + dir
                let folded = prefix.foldedFileName
                let rawBytes = Array(prefix.utf8)
                byFolded[folded, default: [:]][rawBytes] = prefix
            }
        }
        return byFolded.values
            .filter { $0.count > 1 }
            .map { $0.sorted { $0.key.lexicographicallyPrecedes($1.key) }.map(\.value) }
            .sorted {
                Array(($0.first ?? "").utf8).lexicographicallyPrecedes(Array(($1.first ?? "").utf8))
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
        let folders = recordedFolders(root: root, recorder: recorder)
        let jobDirectories = [workingDirectory ?? root, recorder?.deletingLastPathComponent()]
            .compactMap { $0?.resolvingSymlinksInPath().standardizedFileURL }
        let ownBBL = recorder.map { $0.deletingPathExtension().lastPathComponent + ".bbl" }
        var seen = Set<String>()
        var existing: [URL] = []
        var missing: [URL] = []
        for path in paths.inputs where !paths.outputs.contains(path) {
            let canonicalURL = recordedURL(path)
            guard folders.contains(where: { isInside(canonicalURL, directory: $0) }) else { continue }
            if canonicalURL.lastPathComponent == ownBBL,
               jobDirectories.contains(where: { $0.path == canonicalURL.deletingLastPathComponent().path }) { continue }
            guard !isGenerated(canonicalURL) else { continue }
            guard seen.insert(canonicalURL.path).inserted else { continue }
            if FileManager.default.isReadableFile(atPath: canonicalURL.path) {
                existing.append(canonicalURL)
            } else {
                missing.append(canonicalURL)
            }
        }
        return (existing, missing)
    }

    /// The files outside those folders that the run read by a relative name (`../common/x.tex`), which
    /// no bundle can hold, with that name. TeX names a file of its own tree by its whole path (R21D-05).
    public static func recordedOutsideInputs(
        _ fls: String, root: URL, workingDirectory: URL? = nil, recorder: URL? = nil, onDevice: Bool = false
    ) -> [(name: String, file: URL)] {
        let paths = TeXRecorder(fls, workingDirectory: workingDirectory ?? root, projectRoot: root, onDevice: onDevice)
        let folders = recordedFolders(root: root, recorder: recorder)
        let ownBBL = recorder.map { $0.deletingPathExtension().lastPathComponent + ".bbl" }
        var seen = Set<String>()
        return paths.relativeInputs.filter { !paths.outputs.contains($0.path) }.compactMap { input in
            let file = recordedURL(input.path)
            guard !folders.contains(where: { isInside(file, directory: $0) }), !isGenerated(file),
                  file.lastPathComponent != ownBBL, seen.insert(file.path).inserted else { return nil }
            return (input.name, file)
        }
    }

    private static func recordedFolders(root: URL, recorder: URL?) -> [URL] {
        [root, recorder?.deletingLastPathComponent()].compactMap { $0?.resolvingSymlinksInPath().standardizedFileURL }
    }

    /// A recorded path in its real folder, under its own name.
    private static func recordedURL(_ path: String) -> URL {
        let url = URL(fileURLWithPath: path)
        return url.deletingLastPathComponent().resolvingSymlinksInPath().standardizedFileURL
            .appendingPathComponent(url.lastPathComponent).standardizedFileURL
    }

    /// Whether `url` has the name of a file that TeX itself writes.
    private static func isGenerated(_ url: URL) -> Bool {
        let name = url.lastPathComponent.lowercased()
        return generatedRecorderExtensions.contains(url.pathExtension.lowercased()) || name.hasSuffix(".run.xml") || name.hasSuffix(".synctex.gz")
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
            // Names of conditionals that do not open a conditional here (R19M-04, port of Rust #328).
            + #"|(?:newif|string|meaning|noexpand)\s*\\[A-Za-z@]+"#
            + #"|let\s*(?:\\csname[^{}\r\n]*?\\endcsname|\\[A-Za-z@]+)(?:\s*=?\s*(?:\\csname[^{}\r\n]*?\\endcsname|\\[A-Za-z@]+))?"#
            + #"|if(?:un)?def(?:empty|void|macro|param|prefix|protected|ltxprotect|string|strequal|equal|counter|length|dimen)?\s*\\[A-Za-z@]+"#
            // `\ifdefined` and `\ifx` open one conditional while only naming their operand(s).
            + #"|(ifdefined)\s*\\[A-Za-z@]+"#
            + #"|(ifx)\s*(?:\\csname[^{}\r\n]*?\\endcsname|\\[A-Za-z@]+)(?:\s*(?:\\csname[^{}\r\n]*?\\endcsname|\\[A-Za-z@]+))?"#
            // `\ifthenelse{…}{…}{…}` and its like have no `\fi`; `\iff` is a symbol.
            + #"|(fi(?![A-Za-z@])|(?!iff(?![A-Za-z@])|ifthenelse(?![A-Za-z@])|iftoggle(?![A-Za-z@])|ifbool(?![A-Za-z@])|ifblank(?![A-Za-z@])|ifstrempty(?![A-Za-z@])|ifstrequal(?![A-Za-z@]))if[A-Za-z@]*+(?!\s*\{))|.)|([{}])"#,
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
            if let brace = group(7) {
                depth = max(depth + (brace == "{" ? 1 : -1), 0)
            } else if let word = group(4) ?? group(5) ?? group(6), depth == 0 || end != nil {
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

    /// `text` without what the build surely never reads (R20D-04): in the main
    /// file all behind the line of the `\end{document}` that ends it, and in any
    /// file what `\iffalse … \fi` hides.
    private static func readText(
        of text: String, isMain: Bool, verbatimEnvironments: Set<String>, changes: inout TextChanges
    ) -> String {
        emptyingFalseBlocks(
            in: isMain ? cuttingAfterEnd(text, verbatimEnvironments: verbatimEnvironments, changes: &changes) : text,
            verbatimEnvironments: verbatimEnvironments, changes: &changes
        )
    }

    private static func cuttingAfterEnd(
        _ text: String, verbatimEnvironments: Set<String>, changes: inout TextChanges
    ) -> String {
        guard let unread = unreadRanges(
            in: text, isMain: true, verbatimEnvironments: verbatimEnvironments, tested: { _ in .unknown }
        ).last else { return text }
        let bytes = Array(text.utf8)
        let tail = String(decoding: bytes[unread], as: UTF8.self)
        guard tail.contains(where: { !$0.isWhitespace }) else { return text }
        if stripComments(tail).contains(where: { !$0.isWhitespace && $0 != "%" }) { changes.cutAfterEnd = true }
        let lineEnd = TeXSourceScan.contentEnd(bytes, from: unread.lowerBound)
        let lineBreak = lineEnd..<lineEnd + TeXSourceScan.lineBreakLength(bytes, at: lineEnd)
        return String(decoding: bytes[..<unread.lowerBound] + bytes[lineBreak], as: UTF8.self)
    }

    private static let documentEndRegex = try? NSRegularExpression(pattern: #"\\end\s*\{document\}"#)

    /// Whether the main file `text`, as it ships, holds more than comments behind its last `\end{document}`.
    private static func holdsTextAfterEnd(_ text: String, verbatimEnvironments: Set<String>) -> Bool {
        let code = blankingLiteralsAndVerbatim(
            stripComments(text, verbatimEnvironments: verbatimEnvironments), verbatimEnvironments: verbatimEnvironments
        ) as NSString
        guard let end = documentEndRegex?.matches(in: code as String, range: NSRange(location: 0, length: code.length)).last else { return false }
        return code.substring(from: NSMaxRange(end.range)).contains { !$0.isWhitespace && $0 != "%" }
    }

    /// `text` with nothing between an `\iffalse` or `\unless\iftrue` and its `\fi` or `\else`.
    /// Both words stay: TeX then reads the same tokens, so no space and no paragraph changes.
    /// A block whose end is in doubt stays as written: an unknown conditional in it, braces
    /// that do not pair (`\iffalse{\fi`), a redefined opener, or an end that lies in printed text.
    private static func emptyingFalseBlocks(
        in text: String, verbatimEnvironments: Set<String>, changes: inout TextChanges
    ) -> String {
        guard let hidden = try? LanguageFileSnapshot(sourceID: "submission", revision: 0, source: text, includeTokens: false).inactiveBranches,
              !hidden.isEmpty
        else { return text }
        let original = Array(text.utf8)
        var bytes = original
        // The same offsets, without the printed text.
        let code = Array(blankingLiteralsAndVerbatim(text, verbatimEnvironments: verbatimEnvironments).utf8)
        for block in hidden.reversed() where hidesSurely(block, original, code: code) {
            bytes.removeSubrange(block)
            changes.emptiedBlocks += 1
        }
        return String(decoding: bytes, as: UTF8.self)
    }

    static var primitiveConditionals: Set<String> { LanguageIndex.texConditionalPrimitives }
    private static let conditionalPrefixOperators: Set<String> = [
        "expandafter", "noexpand", "meaning", "show", "aftergroup", "afterassignment",
    ]
    private static let conditionalRedefiners: Set<String> = [
        "let", "def", "gdef", "edef", "xdef", "newif", "renewcommand",
    ]

    static func hidesSurely(_ block: Range<Int>, _ bytes: [UInt8], code: [UInt8]) -> Bool {
        func isLetter(_ b: UInt8) -> Bool { (0x41...0x5A).contains(b) || (0x61...0x7A).contains(b) }
        func isSpace(_ b: UInt8) -> Bool { b == 0x20 || b == 0x09 || b == 0x0A || b == 0x0D }
        func wordEnd(_ start: Int) -> Int {
            var end = start
            while end < bytes.count, isLetter(bytes[end]) { end += 1 }
            return end
        }
        /// `@`, `_` and `:` are letters of a name in package code: `\fi@done`.
        func goesOn(_ end: Int) -> Bool { end < bytes.count && (bytes[end] == 0x40 || bytes[end] == 0x3A || bytes[end] == 0x5F) }
        func onlySpaceAndComments(from start: Int, to end: Int) -> Bool {
            var i = start
            while i < end {
                if bytes[i] == 0x25 { // '%'
                    i = TeXSourceScan.contentEnd(bytes, from: i)
                } else if isSpace(bytes[i]) {
                    i += 1
                } else {
                    return false
                }
            }
            return true
        }
        guard block.lowerBound <= block.upperBound,
              block.upperBound < code.count,
              code[block.upperBound] == 0x5C,
              !goesOn(block.lowerBound),
              !goesOn(wordEnd(block.upperBound + 1))
        else { return false }

        // Collect control words in `code[..<block.lowerBound]` outside `%` comments.
        var before: [(start: Int, end: Int, word: String)] = []
        var scan = 0
        while scan < block.lowerBound {
            if code[scan] == 0x25 { // '%'
                scan = TeXSourceScan.contentEnd(code, from: scan)
            } else if code[scan] == 0x5C { // '\'
                let wStart = scan + 1
                if wStart < block.lowerBound, isLetter(code[wStart]) || code[wStart] == 0x40 {
                    var wEnd = wStart
                    while wEnd < block.lowerBound, isLetter(code[wEnd]) || code[wEnd] == 0x40 { wEnd += 1 }
                    before.append((scan, wEnd, String(decoding: code[wStart..<wEnd], as: UTF8.self)))
                    scan = wEnd
                } else {
                    scan = min(scan + 2, block.lowerBound)
                }
            } else {
                scan += 1
            }
        }

        guard let last = before.last, last.end == block.lowerBound else { return false }
        let plainFalse = last.word == "iffalse"
        let openerIndex: Int
        if plainFalse {
            openerIndex = before.count - 1
        } else if last.word == "iftrue", before.count >= 2 {
            let prev = before[before.count - 2]
            guard prev.word == "unless", onlySpaceAndComments(from: prev.end, to: last.start) else { return false }
            openerIndex = before.count - 2
        } else {
            return false
        }

        // Prefix operators like `\expandafter\iffalse` or `\expandafter\unless\iftrue` act on the token after them.
        if openerIndex > 0 {
            let prev = before[openerIndex - 1]
            if onlySpaceAndComments(from: prev.end, to: before[openerIndex].start),
               conditionalPrefixOperators.contains(prev.word) || prev.word == "unless" {
                return false
            }
        }
        let defOperands: Set<String> = ["let", "ifx", "string", "meaning", "noexpand", "ifdefined"]
        func isNamedOperand(at index: Int) -> Bool {
            (index >= 1 && defOperands.contains(before[index - 1].word))
                || (index >= 2 && (before[index - 2].word == "let" || before[index - 2].word == "ifx"))
        }
        // Reject when the opener itself (`\iffalse`, or `\iftrue`/`\unless`) was redefined earlier.
        for i in 0..<openerIndex {
            guard conditionalRedefiners.contains(before[i].word), !isNamedOperand(at: i) else { continue }
            let target = before[i + 1].word
            if plainFalse ? target == "iffalse" : (target == "iftrue" || target == "unless") {
                return false
            }
        }
        // Reject when the opener lies inside a `\def`/`\gdef`/`\edef`/`\xdef` definition header
        // or parameter text (no unescaped `{` or `}` between the definition command and the opener).
        let defCommands: Set<String> = ["def", "gdef", "edef", "xdef"]
        for i in stride(from: openerIndex - 1, through: 0, by: -1) {
            guard defCommands.contains(before[i].word), !isNamedOperand(at: i) else { continue }
            var p = before[i].end
            let limit = before[openerIndex].start
            var sawBrace = false
            while p < limit {
                if code[p] == 0x25 { // '%'
                    p = TeXSourceScan.contentEnd(code, from: p)
                } else if code[p] == 0x5C { // '\'
                    p = min(p + 2, limit)
                } else if code[p] == 0x7B || code[p] == 0x7D { // '{' or '}'
                    sawBrace = true
                    break
                } else {
                    p += 1
                }
            }
            if !sawBrace { return false }
            break
        }

        var open = 0
        var braces = 0
        var blank = true
        var at = block.lowerBound
        while at < block.upperBound {
            blank = blank && isSpace(bytes[at])
            switch bytes[at] {
            case 0x25: at = TeXSourceScan.contentEnd(bytes, from: at) // '%'
            case 0x5C: // '\'
                let end = wordEnd(at + 1)
                let word = String(decoding: bytes[at + 1..<end], as: UTF8.self)
                if word == "fi" {
                    if goesOn(end) || open == 0 { return false }
                    open -= 1
                } else if word == "else" || word == "or" {
                    if goesOn(end) || open == 0 { return false }
                } else if primitiveConditionals.contains(word), !goesOn(end) {
                    open += 1
                } else if word.hasPrefix("if"), (word != "iff" && word != "ifthenelse") || goesOn(end) {
                    return false
                }
                at = max(end, at + 2)
            case 0x7B: braces += 1; at += 1
            case 0x7D: // '}'
                braces -= 1
                if braces < 0 { return false }
                at += 1
            default: at += 1
            }
        }
        return open == 0 && braces == 0 && !blank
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
        pattern: #"\\(?:lstinputlisting|verbatiminput\*?|[BL]?VerbatimInput\*?)(?:\s*\[[^\]]*\])?\s*\{([^}]+)\}|\\inputminted(?:\s*\[[^\]]*\])?\s*\{[^}]*\}\s*\{([^}]+)\}|\\tcbinputlisting(?:\s*\[[^\]]*\])?\s*\{[^}]*\blisting\s+file\s*=\s*(?:\{([^}]+)\}|([^,}\r\n]+))"#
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
        let listings = (listingRegex?.matches(in: stripped, range: full) ?? []).compactMap { match -> String? in
            for idx in [1, 2, 3, 4] where match.range(at: idx).location != NSNotFound {
                let value = group(match, idx)
                return value.isEmpty ? nil : value
            }
            return nil
        }
        let glossaries = (glossaryRegex?.matches(in: stripped, range: full) ?? []).map { group($0, 1) }
        let data = dataRegexes.flatMap { ($0?.matches(in: stripped, range: full) ?? []).map { group($0, 1) } }
        return (imports, styles, conditionals, listings, glossaries, data)
    }

    /// Local font files referenced via `fontspec` `Path=` options (R19M-05) or by file name.
    /// Only explicitly named font files (never whole directories) are listed.
    public struct FontspecFonts: Equatable, Sendable {
        /// Ordered relative candidate paths for each referenced font file.
        public let referenced: [[String]]
        /// Such candidates for the fonts named without a `Path=`: TeX looks beside the main file
        /// first, then in its own tree, so one that is not there is not missing (R21D-03).
        public let beside: [[String]]
        /// Macro-containing `Path=` or font names that cannot be resolved statically.
        public let unresolved: [String]
    }

    private static let fontspecCommandNames: Set<String> = [
        "setmainfont", "setsansfont", "setmonofont", "setromanfont", "setmathfont", "fontspec",
        "newfontfamily", "renewfontfamily", "providefontfamily",
        "newfontface", "renewfontface", "providefontface",
    ]
    private static let fontspecMacroCommandNames: Set<String> = [
        "newfontfamily", "renewfontfamily", "providefontfamily",
        "newfontface", "renewfontface", "providefontface",
    ]
    private static let fontspecExtensions: Set<String> = ["otf", "ttf", "ttc", "otc"]

    /// Font commands behind which a group is text, not a font.
    private static let fontSwitches: Set<String> = [
        "normalfont", "selectfont", "usefont", "fontsize", "fontfamily", "fontseries", "fontshape", "fontencoding",
    ]

    /// What a source has that names a font file, a `Path=` or a font of its own choice.
    private static let namesFontFileRegex = try? NSRegularExpression(
        pattern: #"[Pp]ath|\.(?:[Oo][Tt]|[Tt][Tt])[FfCc]|\\font\s*\\|\\(?:set|new)[a-zA-Z]*font"#
    )
    /// The font file of `\font`: `[name]`, `"name"`, `{name}` or `file:name`, which need no extension, or `name.otf`.
    private static let fontPrimitiveRegex = try? NSRegularExpression(
        pattern: #"\\font\s*\\(?:[a-zA-Z@]+|.)\s*=?[\s{"]*(?:(?:\[|(?<=[{"])(?:file:)?)([^\[\]{}:"\r\n]+)"#
            + #"|file:([^\s\[\]{}:"\\]+)|([^\s\[\]{}:"\\]+\.(?i:otf|ttf|ttc|otc))(?![a-zA-Z0-9]))"#
    )
    /// A font file by its name in an argument of a font command.
    private static let fontFileNameRegex = try? NSRegularExpression(
        pattern: #"(?<![^\[\]{}:"=,<>|\\\r\n])([^\[\]{}:"=,<>|\\\r\n]+\.(?i:otf|ttf|ttc|otc))(?![a-zA-Z0-9])"#
    )

    /// Parses `fontspec` font-loading commands and `\defaultfontfeatures` in
    /// `source` outside comments/verbatim to return only explicitly referenced
    /// local font files, by `Path=` or by their names, and any macro-containing `Path=` / names.
    public static func fontspecFonts(in source: String, verbatimEnvironments: Set<String> = []) -> FontspecFonts {
        guard namesFontFileRegex?.firstMatch(in: source, range: NSRange(location: 0, length: source.utf16.count)) != nil else {
            return FontspecFonts(referenced: [], beside: [], unresolved: [])
        }
        let cleaned = blankingLiteralsAndVerbatim(
            stripComments(source, verbatimEnvironments: verbatimEnvironments),
            verbatimEnvironments: verbatimEnvironments
        )
            .replacingOccurrences(of: "%\r\n", with: "\n")
            .replacingOccurrences(of: "%\n", with: "\n")
        let bytes = Array(cleaned.utf8)
        let n = bytes.count

        func skipBlanks(_ p: inout Int) {
            while p < n, [0x20, 0x09, 0x0A, 0x0D].contains(bytes[p]) { p += 1 }
        }
        func readGroup(_ p: inout Int, open: UInt8, close: UInt8) -> String? {
            var q = p
            skipBlanks(&q)
            guard q < n, bytes[q] == open else { return nil }
            q += 1
            let start = q
            var braceDepth = 0
            while q < n {
                let b = bytes[q]
                if b == 0x5C, q + 1 < n { q += 2; continue }
                if open == 0x7B {
                    if b == 0x7B { braceDepth += 1 }
                    else if b == 0x7D {
                        if braceDepth == 0 {
                            p = q + 1
                            return String(decoding: bytes[start..<q], as: UTF8.self)
                        }
                        braceDepth -= 1
                    }
                } else {
                    if b == 0x7B { braceDepth += 1 }
                    else if b == 0x7D, braceDepth > 0 { braceDepth -= 1 }
                    else if b == close, braceDepth == 0 {
                        p = q + 1
                        return String(decoding: bytes[start..<q], as: UTF8.self)
                    }
                }
                q += 1
            }
            return nil
        }
        func stripOuterBraces(_ raw: String) -> String {
            var s = raw.trimmingCharacters(in: .whitespacesAndNewlines)
            while s.hasPrefix("{"), s.hasSuffix("}"), s.count >= 2 {
                var depth = 0
                var wrapsAll = true
                let chars = Array(s)
                for idx in 0..<chars.count {
                    if chars[idx] == "{" { depth += 1 }
                    else if chars[idx] == "}" {
                        depth -= 1
                        if depth == 0 && idx < chars.count - 1 { wrapsAll = false; break }
                    }
                }
                if wrapsAll { s = String(s.dropFirst().dropLast()).trimmingCharacters(in: .whitespacesAndNewlines) }
                else { break }
            }
            return s
        }
        func parseOptions(_ raw: String) -> [(key: String, value: String)] {
            var items: [String] = []
            var current = ""
            var depth = 0
            for ch in raw {
                if ch == "{" { depth += 1; current.append(ch) }
                else if ch == "}" { depth = max(0, depth - 1); current.append(ch) }
                else if ch == "," && depth == 0 { items.append(current); current = "" }
                else { current.append(ch) }
            }
            if !current.isEmpty { items.append(current) }
            var pairs: [(String, String)] = []
            for item in items {
                guard let eq = item.firstIndex(of: "=") else { continue }
                let k = item[..<eq].trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
                let v = stripOuterBraces(String(item[item.index(after: eq)...]))
                if !k.isEmpty { pairs.append((k, v)) }
            }
            return pairs
        }

        var defaultPath: String? = nil
        var defaultExt: String? = nil
        var defaults = ""
        var referenced: [[String]] = []
        var beside: [[String]] = []
        var unresolved: [String] = []

        /// `name` as a file beside the main one, with each of `extensions` when it has none.
        func addBeside(_ name: String, extensions: [String]) {
            let name = name.trimmingCharacters(in: .whitespacesAndNewlines)
            guard !name.isEmpty, name.first != "/", !name.contains(where: { "#*\\".contains($0) }) else { return }
            let isFile = fontspecExtensions.contains((name as NSString).pathExtension.lowercased())
            let candidates = isFile ? [name] : extensions.map { name + $0 }
            if !candidates.isEmpty, !beside.contains(candidates) { beside.append(candidates) }
        }
        // LuaTeX finds a file by its name alone too.
        let anyExtension = [".otf", ".ttf", ".ttc", ".otc"]
        for match in fontPrimitiveRegex?.matches(in: cleaned, range: NSRange(location: 0, length: cleaned.utf16.count)) ?? [] {
            for range in (1...3).compactMap({ Range(match.range(at: $0), in: cleaned) }) {
                addBeside(String(cleaned[range]), extensions: anyExtension)
            }
        }
        func addFileNames(in argument: String) {
            for match in fontFileNameRegex?.matches(in: argument, range: NSRange(location: 0, length: argument.utf16.count)) ?? [] {
                if let range = Range(match.range(at: 1), in: argument) { addBeside(String(argument[range]), extensions: []) }
            }
        }

        var i = 0
        while i < n {
            guard bytes[i] == 0x5C else { i += 1; continue }
            var end = i + 1
            while end < n, (0x41...0x5A).contains(bytes[end]) || (0x61...0x7A).contains(bytes[end]) { end += 1 }
            guard end > i + 1 else { i = min(i + 2, n); continue }
            let cmd = String(decoding: bytes[(i + 1)..<end], as: UTF8.self)
            var p = end
            if p < n, bytes[p] == 0x2A || bytes[p] == 0x2B { p += 1 } // optional '*', or '+' of `\defaultfontfeatures+`

            if cmd == "defaultfontfeatures" {
                let targetFont = readGroup(&p, open: 0x5B, close: 0x5D)
                if let optsRaw = readGroup(&p, open: 0x7B, close: 0x7D) {
                    defaults += optsRaw + ","
                    // Only global `\defaultfontfeatures{...}` sets defaults for subsequent commands.
                    if targetFont == nil || targetFont?.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty == true {
                        for (k, v) in parseOptions(optsRaw) {
                            if k == "path" { defaultPath = v.isEmpty ? nil : v }
                            else if k == "extension" { defaultExt = v.isEmpty ? nil : v }
                        }
                    }
                    i = p
                    continue
                }
                i = end
                continue
            }

            // Others (`\setCJKmainfont`, `\setmathrm`) take the same arguments; only a file that is there counts for them.
            let isFontspec = fontspecCommandNames.contains(cmd)
            guard isFontspec || (cmd.contains("font") || cmd.contains("Font")) && !fontSwitches.contains(cmd)
                    || cmd.hasPrefix("setmath") || cmd.hasPrefix("setboldmath") else { i = end; continue }
            if fontspecMacroCommandNames.contains(cmd) || !isFontspec {
                skipBlanks(&p)
                if isFontspec, p < n, bytes[p] == 0x7B {
                    _ = readGroup(&p, open: 0x7B, close: 0x7D)
                } else if p < n, bytes[p] == 0x5C {
                    p += 1
                    while p < n, (0x41...0x5A).contains(bytes[p]) || (0x61...0x7A).contains(bytes[p]) || bytes[p] == 0x40 { p += 1 }
                }
            }
            let optsBefore = readGroup(&p, open: 0x5B, close: 0x5D)
            guard let fontArg = readGroup(&p, open: 0x7B, close: 0x7D) else { i = end; continue }
            let optsAfter = readGroup(&p, open: 0x5B, close: 0x5D)
            i = isFontspec ? p : end
            // The font may stand in a later argument: `\babelfont{rm}{name.otf}`, `\DeclareFontShape`.
            var laterArguments: [String] = []
            while !isFontspec, !cmd.hasPrefix("If"), let argument = readGroup(&p, open: 0x7B, close: 0x7D) ?? readGroup(&p, open: 0x5B, close: 0x5D) {
                laterArguments.append(argument)
            }

            let pairs = (optsBefore.map(parseOptions) ?? []) + (optsAfter.map(parseOptions) ?? [])
            var pathOpt = defaultPath
            var extOpt = defaultExt
            var hasUpright = false
            var variantValues: [String] = []
            for (k, v) in pairs {
                if k == "path" {
                    pathOpt = v.isEmpty ? nil : v
                } else if k == "extension" {
                    extOpt = v.isEmpty ? nil : v
                } else if k.hasSuffix("font"), k != "font", !v.isEmpty {
                    if k == "uprightfont" { hasUpright = true }
                    variantValues.append(v)
                }
            }
            // A default `Path=` holds for the commands of fontspec only.
            if (isFontspec ? pathOpt : pairs.first { $0.key == "path" }?.value) == nil {
                ([fontArg] + laterArguments).forEach(addFileNames)
            }
            guard let rawPath = pathOpt, !rawPath.isEmpty else {
                // Any word of the options may complete a file name: `*-Bold`, or a shape in `FontFace=`.
                let words = (defaults + (optsBefore ?? "") + "," + (optsAfter ?? "")).split { "{}[]=,".contains($0) }
                    .map { $0.trimmingCharacters(in: .whitespacesAndNewlines) }
                let family = stripOuterBraces(fontArg)
                let written = words.filter { $0.first == "." && fontspecExtensions.contains($0.dropFirst().lowercased()) }
                let extensions = written.isEmpty ? anyExtension : written
                addBeside(family, extensions: extensions)
                for word in words { addBeside(word.replacingOccurrences(of: "*", with: family), extensions: extensions) }
                continue
            }
            guard isFontspec else { continue }
            if rawPath.contains("\\") || rawPath.contains("#") {
                if !unresolved.contains(rawPath) { unresolved.append(rawPath) }
                continue
            }
            let isAbsolute = rawPath.hasPrefix("/") || rawPath.hasPrefix("~")
                || (rawPath.count >= 2 && rawPath[rawPath.index(after: rawPath.startIndex)] == ":")
            if isAbsolute { continue }

            let dir = rawPath.hasSuffix("/") ? rawPath : rawPath + "/"
            let baseName = stripOuterBraces(fontArg)
            var names: [String] = []
            if !hasUpright, !baseName.isEmpty { names.append(baseName) }
            for v in variantValues {
                let expanded = v.replacingOccurrences(of: "*", with: baseName)
                if !expanded.isEmpty, !names.contains(expanded) { names.append(expanded) }
            }
            for name in names {
                if name.contains("\\") || name.contains("#") {
                    let label = dir + name
                    if !unresolved.contains(label) { unresolved.append(label) }
                    continue
                }
                let extLower = (name as NSString).pathExtension.lowercased()
                let candidates: [String]
                if fontspecExtensions.contains(extLower) {
                    candidates = [dir + name]
                } else if let ext = extOpt, !ext.isEmpty, !ext.contains("\\"), !ext.contains("#") {
                    let dotExt = ext.hasPrefix(".") ? ext : "." + ext
                    candidates = [dir + name + dotExt, dir + name]
                } else {
                    candidates = [dir + name, dir + name + ".otf", dir + name + ".ttf", dir + name + ".ttc", dir + name + ".otc"]
                }
                referenced.append(candidates)
            }
        }
        return FontspecFonts(referenced: referenced, beside: beside, unresolved: unresolved)
    }

    /// `.aux` files referenced by `xr` / `xr-hyper` / `zref-xr`
    /// `\externaldocument`, `\externalcitedocument`, and `\zexternaldocument`
    /// outside comments and verbatim environments (R19M-09).
    public static func externalDocuments(in source: String, verbatimEnvironments: Set<String> = []) -> [String] {
        guard source.contains("externaldocument") || source.contains("externalcitedocument") else { return [] }
        let cleaned = blankingLiteralsAndVerbatim(
            stripComments(source, verbatimEnvironments: verbatimEnvironments),
            verbatimEnvironments: verbatimEnvironments
        )
        let bytes = Array(cleaned.utf8)
        let n = bytes.count
        var results: [String] = []

        func skipBlanks(_ p: inout Int) {
            while p < n, [0x20, 0x09, 0x0A, 0x0D].contains(bytes[p]) { p += 1 }
        }
        func skipBracket(_ p: inout Int) -> Bool {
            var q = p
            skipBlanks(&q)
            guard q < n, bytes[q] == 0x5B else { return false }
            guard let end = optionEnd(bytes, from: q) else { return false }
            p = end + 1
            return true
        }

        var i = 0
        while i < n {
            guard bytes[i] == 0x5C else { i += 1; continue }
            var end = i + 1
            while end < n, (0x41...0x5A).contains(bytes[end]) || (0x61...0x7A).contains(bytes[end]) { end += 1 }
            guard end > i + 1 else { i = min(i + 2, n); continue }
            let cmd = String(decoding: bytes[(i + 1)..<end], as: UTF8.self)
            guard cmd == "externaldocument" || cmd == "externalcitedocument" || cmd == "zexternaldocument" else {
                i = end
                continue
            }
            var p = end
            if p < n, bytes[p] == 0x2A { p += 1 }
            while skipBracket(&p) {}
            if let group = bracedGroup(bytes, from: p) {
                let raw = String(decoding: bytes[group], as: UTF8.self)
                    .trimmingCharacters(in: .whitespacesAndNewlines)
                if !raw.isEmpty, !raw.contains("\\"), !raw.contains("#"),
                   !(raw as NSString).isAbsolutePath {
                    let aux = raw.lowercased().hasSuffix(".aux") ? raw : raw + ".aux"
                    if !results.contains(aux) { results.append(aux) }
                }
                p = group.upperBound + 1
                _ = skipBracket(&p)
                i = p
            } else {
                i = end
            }
        }
        return results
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

    /// The UTF-16 offset of the first `\catcode` in `text` that may give `%` a new meaning.
    private static func percentCatcodeChange(_ text: String) -> Int? {
        guard text.contains("\\catcode") else { return nil }
        guard let catcodeRegex else { return 0 }
        let code = text as NSString
        return catcodeRegex.matches(in: text, range: NSRange(location: 0, length: code.length)).first { match in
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
        }?.range.location
    }

    /// A `%` between two texts on one line.
    private static let percentInLineRegex = try? NSRegularExpression(
        pattern: #"(?m)^[ \t]*(?:[^\\%\s]|\\.)(?:[^\\%\r\n]|\\.)*%[ \t]*\S"#
    )

    /// Whether some source among `files` may print a `%` this code would take
    /// for a comment, in its own text or in another file's. Then only TeX can
    /// tell which `%` starts a comment, and every source must ship as written.
    /// The result is the UTF-8 offset in `main`, cut after its end, up to which
    /// every comment still is one, or nil when nothing prints a `%`. It is 0
    /// unless only `main` changes the meaning, outside braces: a macro or
    /// another file may do so anywhere (R20D-15).
    /// A copy of a style TeX's own tree has says nothing about the paper: the
    /// styles of that tree change catcodes for their own use, as the `.bbl` of
    /// a REVTeX paper and each label of a Matplotlib `.pgf` figure do.
    private static func mayPrintPercent(
        _ files: [URL], main: URL, printed: Set<URL> = [], verbatimEnvironments: Set<String>, path: String
    ) -> Int? {
        let bodies = try? NSRegularExpression(pattern: #"\\begin\s*\{("#
            + verbatimEnvs.union(verbatimEnvironments).map(NSRegularExpression.escapedPattern).joined(separator: "|")
            + #")\}[\s\S]*?\\end\s*\{\1\}"#)
        func matches(_ regex: NSRegularExpression?, _ text: String) -> Bool {
            regex?.firstMatch(in: text, range: NSRange(location: 0, length: (text as NSString).length)) != nil
        }
        func changesPercent(_ text: String) -> Bool {
            let code = NSMutableString(string: stripComments(text, verbatimEnvironments: verbatimEnvironments))
            _ = bodies?.replaceMatches(in: code, range: NSRange(location: 0, length: code.length), withTemplate: "")
            let commands = blankingLiterals(code as String)
            return matches(printedPercentRegex, commands) || percentCatcodeChange(commands) != nil
        }
        let textless = citationFreeExtensions.union(["bib", "bst"])
        var inMain: Int?
        for url in files where !printed.contains(url) && !textless.contains(url.pathExtension.lowercased()) {
            guard let data = try? Data(contentsOf: url.resolvingSymlinksInPath()) else { continue }
            var text = String(decoding: data, as: UTF8.self)
            // Most sources name none of these at all.
            guard matches(printedPercentRegex, text) || text.contains("\\catcode"), changesPercent(text) else { continue }
            if url == main {
                var changes = TextChanges()
                text = cuttingAfterEnd(text, verbatimEnvironments: verbatimEnvironments, changes: &changes)
                guard changesPercent(text) else { continue }
                inMain = percentChange(in: text, verbatimEnvironments: verbatimEnvironments)
                    .flatMap { changesPercent(String(decoding: Array(text.utf8)[..<$0], as: UTF8.self)) ? nil : $0 } ?? 0
                continue
            }
            if ["sty", "cls"].contains(url.pathExtension.lowercased()), isInTeXTree(url.lastPathComponent, path: path) { continue }
            return 0
        }
        return inMain
    }

    /// The UTF-8 offset of the first command in `text` that may change what `%`
    /// means, or nil when it is not found or stands in braces, as in a macro.
    private static func percentChange(in text: String, verbatimEnvironments: Set<String>) -> Int? {
        var bytes = Array(blankingLiteralsAndVerbatim(text, verbatimEnvironments: verbatimEnvironments).utf8)
        // Same offsets: only the `%` of a comment stays.
        var at = 0
        while at < bytes.count {
            if bytes[at] == 0x25 {
                let end = TeXSourceScan.contentEnd(bytes, from: at)
                for i in at + 1..<max(end, at + 1) where bytes[i] < 0x80 { bytes[i] = 0x20 }
                at = end
            } else {
                at += bytes[at] == 0x5C ? 2 : 1
            }
        }
        let code = String(decoding: bytes, as: UTF8.self)
        let range = NSRange(location: 0, length: code.utf16.count)
        guard let first = [printedPercentRegex?.firstMatch(in: code, range: range)?.range.location, percentCatcodeChange(code)]
            .compactMap({ $0 }).min() else { return nil }
        let offset = (code as NSString).substring(to: first).utf8.count
        var braces = 0
        at = 0
        while at < offset {
            switch bytes[at] {
            case 0x5C: at += 1 // '\'
            case 0x7B: braces += 1
            case 0x7D: braces -= 1 // '}'
            default: break
            }
            at += 1
        }
        return braces == 0 ? offset : nil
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

    /// The commands whose first `{…}` TeX reads with a `%` as text: whether options may stand
    /// before it, and whether `\{` is no brace there. `\hyperref{URL}` is the form with four
    /// arguments. Only what the export cuts depends on them: a `\label` in such an argument still counts.
    private static let printedArguments: [String: (takesOptions: Bool, escapesBraces: Bool)] = [
        "url": (false, false), "nolinkurl": (false, false), "path": (false, false), "doi": (false, false),
        "href": (true, true), "hyperref": (false, true),
        "index": (true, false), "glossary": (false, false), "psfrag": (false, false),
    ]
    /// What takes the command behind it as a name to define, not one to run.
    private static let definingCommands: Set<String> = [
        "newcommand", "renewcommand", "providecommand", "DeclareRobustCommand", "def", "gdef", "edef", "xdef", "let",
    ]

    /// TeX-aware, idempotent comment stripper:
    /// - Keeps `%!TEX` / `% !TeX` magic comments at the top of the file.
    /// - Drops whole-line comments (including their line ending).
    /// - Replaces trailing `% text` with `%` (preserving end-of-line space suppression).
    /// - Honours odd/even backslashes before `%`.
    /// - Leaves verbatim/Verbatim/lstlisting/minted/comment environments and
    ///   `verbatimEnvironments`, `\verb`, `\lstinline`, and the literal argument of
    ///   `printedArguments`, also where it starts or runs on to later lines, untouched.
    /// - Calls `dropped` for each comment with text in it.
    /// - With `kept`, a comment that closes a brace the text leaves open stays, and `kept` is
    ///   called for it: an unknown command may print its `%` (R21D-02).
    /// - Calls both for text of a literal argument that TeX may take for a comment too, and
    ///   `printed` with the place of each such argument.
    public static func stripComments(
        _ source: String, verbatimEnvironments: Set<String> = [], dropped: (() -> Void)? = nil, kept: (() -> Void)? = nil,
        printed: ((Range<Int>) -> Void)? = nil
    ) -> String {
        let bytes = Array(source.utf8)
        let n = bytes.count
        var out: [UInt8] = []
        out.reserveCapacity(n)

        var i = 0
        var atTop = true
        // The verbatim body or literal argument to copy as it is, from its start on.
        var verbatim: Range<Int>? = nil
        // Whether TeX may see a comment in that argument: another command has read it, or it is TikZ's.
        var mayHoldComments = false
        // The braces the text leaves open, in all and in this paragraph, and whether one closes too many.
        var openBraces = 0
        var openInParagraph = 0
        var hasStrayBrace = false
        // Comments that close a brace of their paragraph: where they stood in `out`, and whether they
        // stand behind text and open as many, as the `80% a}{b` of two arguments does.
        var closing: [(at: Int, text: Range<Int>, isEven: Bool)] = []
        // Where a search for a closing brace or bracket failed, so that no text is searched twice.
        var unclosedBraces = Set<Int>()
        var unclosedOptionEnd = 0
        // The `]` found for a `[`, and for each `[` in between: they may be nested options.
        var optionEnds: [Int: Int] = [:]

        func hasText(_ range: Range<Int>) -> Bool {
            bytes[range].contains { $0 != 0x20 && $0 != 0x09 }
        }

        /// Whether the command at `start` is only named there, by a definition or a `\let`.
        func isBeingDefined(_ start: Int) -> Bool {
            var k = start
            func previousCommand() -> String? {
                while k > 0, [0x20, 0x09, 0x0A, 0x0D, 0x2A, 0x3D].contains(bytes[k - 1]) { k -= 1 } // blanks, '*' and '='
                let end = k
                while k > 0, (0x40...0x5A).contains(bytes[k - 1]) || (0x61...0x7A).contains(bytes[k - 1]) { k -= 1 }
                guard k > 0, k < end, bytes[k - 1] == 0x5C else { return nil }
                k -= 1
                return String(decoding: bytes[(k + 1)..<end], as: UTF8.self)
            }
            guard let previous = previousCommand() else { return false }
            return definingCommands.contains(previous) || previousCommand() == "let"
        }

        /// The `{…}` that TeX reads literally behind the command `name`, up to a blank line. In
        /// another command's argument an `\index` has a real comment there, which may stay too.
        func printedArgument(name: Range<Int>) -> Range<Int>? {
            let command = name.count <= 9 ? String(decoding: bytes[name], as: UTF8.self) : ""
            guard let (takesOptions, escapesBraces) = printedArguments[command] else { return nil }
            var k = name.upperBound
            /// Past blanks, comments and one line break.
            func skipBlanks() {
                var sawBreak = false
                while k < n {
                    let lineBreak = TeXSourceScan.lineBreakLength(bytes, at: k)
                    if bytes[k] == 0x25 {
                        k = TeXSourceScan.contentEnd(bytes, from: k)
                        k += TeXSourceScan.lineBreakLength(bytes, at: k)
                    } else if lineBreak > 0, !sawBreak {
                        sawBreak = true
                        k += lineBreak
                    } else if bytes[k] == 0x20 || bytes[k] == 0x09 {
                        k += 1
                    } else {
                        return
                    }
                }
            }
            func endsParagraph(_ at: Int) -> Bool {
                var next = at + TeXSourceScan.lineBreakLength(bytes, at: at)
                guard next > at else { return false }
                while next < n, bytes[next] == 0x20 || bytes[next] == 0x09 { next += 1 }
                return TeXSourceScan.lineBreakLength(bytes, at: next) > 0
            }
            if k < n, bytes[k] == 0x2A { k += 1 } // '*'
            if command == "path" { // TikZ's `\path` goes on in the next line
                while k < n, bytes[k] == 0x20 || bytes[k] == 0x09 { k += 1 }
            } else {
                skipBlanks()
            }
            if takesOptions, k < n, bytes[k] == 0x5B { // '['
                guard k >= unclosedOptionEnd else { return nil }
                if let end = optionEnds[k] {
                    k = end
                } else {
                    var depth = 0
                    var starts: [Int] = []
                    while k < n, depth > 0 || bytes[k] != 0x5D, !endsParagraph(k) {
                        if bytes[k] == 0x7B { depth += 1 } else if bytes[k] == 0x7D, depth > 0 { depth -= 1 }
                        if bytes[k] == 0x5B, depth == 0 { starts.append(k) }
                        k += 1
                    }
                    guard k < n, bytes[k] == 0x5D else { unclosedOptionEnd = k; return nil }
                    for start in starts { optionEnds[start] = k }
                }
                k += 1
                skipBlanks()
            }
            guard k < n, bytes[k] == 0x7B, !unclosedBraces.contains(k) else { return nil }
            let start = k
            var open: [Int] = []
            while k < n, !endsParagraph(k) {
                if escapesBraces, bytes[k] == 0x5C { k += 2; continue }
                if bytes[k] == 0x7B { open.append(k) } else if bytes[k] == 0x7D { open.removeLast() }
                k += 1
                if open.isEmpty { return start..<k }
            }
            unclosedBraces.formUnion(open)
            return nil
        }

        /// Whether the comment text closes a brace opened before it, and opens as many as it closes.
        func closesBrace(_ text: Range<Int>) -> (closes: Bool, isEven: Bool) {
            var depth = 0, closes = false
            var k = text.lowerBound
            while k < text.upperBound {
                if bytes[k] == 0x5C { k += 2; continue }
                if bytes[k] == 0x7B { depth += 1 } else if bytes[k] == 0x7D { depth -= 1 }
                if depth < 0 { closes = true }
                k += 1
            }
            return (closes, depth == 0)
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

            if verbatim == nil, atTop, isMagicComment(bytes[lineStart..<contentEnd]) {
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
                if let span = verbatim, p >= span.lowerBound {
                    let copied = min(contentEnd, span.upperBound)
                    if mayHoldComments, span.upperBound > contentEnd {
                        var percent = p
                        while percent < contentEnd, bytes[percent] != 0x25 { percent += bytes[percent] == 0x5C ? 2 : 1 }
                        if percent < contentEnd, hasText((percent + 1)..<contentEnd) {
                            dropped?()
                            kept?()
                        }
                    }
                    lineOut.append(contentsOf: bytes[p..<copied])
                    p = copied
                    if p == span.upperBound { verbatim = nil }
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
                        verbatim = nextPos..<(TeXSourceScan.verbatimEnd(bytes, name: name, from: nextPos)?.upperBound ?? n)
                        mayHoldComments = false
                        onlyWhitespaceBeforeComment = false
                        atTop = false
                        continue
                    }
                    // Check inline literal commands (\verb, \Verb, \SaveVerb, \lstinline, \mintinline, \mint, \url, \href, \path, \nolinkurl, \doi).
                    var nameEnd = p + 1
                    while nameEnd < contentEnd, (0x41...0x5A).contains(bytes[nameEnd]) || (0x61...0x7A).contains(bytes[nameEnd]) {
                        nameEnd += 1
                    }
                    let argument = printedArgument(name: (p + 1)..<nameEnd)
                    if let q = argument != nil ? nameEnd : literalSpanEnd(bytes, name: (p + 1)..<nameEnd, lineEnd: contentEnd),
                       !isBeingDefined(p) {
                        if let argument {
                            verbatim = argument
                            mayHoldComments = openBraces > 0 || bytes[(p + 1)..<nameEnd].elementsEqual("path".utf8)
                            printed?(argument)
                        }
                        lineOut.append(contentsOf: bytes[p..<q])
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
                    if p < contentEnd, bytes[p] == 0x25 || bytes[p] == 0x7B || bytes[p] == 0x7D {
                        lineOut.append(bytes[p])
                        p += 1
                    }
                    continue
                }

                if b == 0x25 { // '%'
                    if let dropped, hasText((p + 1)..<contentEnd) { dropped() }
                    if onlyWhitespaceBeforeComment {
                        dropWholeLine = true
                    } else {
                        lineOut.append(0x25) // keep '%' to preserve space suppression
                    }
                    if openInParagraph > 0 {
                        let (closes, isEven) = closesBrace((p + 1)..<contentEnd)
                        if closes {
                            closing.append(dropWholeLine ? (out.count, lineStart..<lineEnd, false)
                                : (out.count + lineOut.count, (p + 1)..<contentEnd, isEven))
                        }
                    }
                    break
                }

                if b == 0x7B {
                    openBraces += 1
                    openInParagraph += 1
                } else if b == 0x7D {
                    if openBraces == 0 { hasStrayBrace = true }
                    openBraces = max(openBraces - 1, 0)
                    openInParagraph = max(openInParagraph - 1, 0)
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
                if onlyWhitespaceBeforeComment { openInParagraph = 0 }
            }
            i = lineEnd
        }

        if let kept {
            // Text whose braces are even without its comments lost none with them.
            let stripped = out
            var copied = 0
            out.removeAll(keepingCapacity: true)
            for comment in closing where openBraces > 0 || hasStrayBrace || comment.isEven {
                out += stripped[copied..<comment.at] + bytes[comment.text]
                copied = comment.at
                kept()
            }
            out += stripped[copied...]
        }
        return String(decoding: out, as: UTF8.self)
    }

    /// `source` at the same offsets, blank from a `%` that a command prints to the end of its line or
    /// argument: a scan that takes the `%` for a comment then finds the files named behind the argument.
    /// Nil when there is none.
    public static func blankingPrintedPercents(_ source: String, verbatimEnvironments: Set<String> = []) -> String? {
        guard source.contains("%") else { return nil }
        var bytes = Array(source.utf8)
        var isChanged = false
        _ = stripComments(source, verbatimEnvironments: verbatimEnvironments, printed: { argument in
            var isBehindPercent = false
            for k in argument.dropLast() {
                if bytes[k] == 0x0A || bytes[k] == 0x0D { isBehindPercent = false }
                if bytes[k] == 0x25 { (isBehindPercent, isChanged) = (true, true) }
                // Multi-byte characters stay whole; none can start a command.
                if isBehindPercent, bytes[k] < 0x80 { bytes[k] = 0x20 }
            }
        })
        return isChanged ? String(decoding: bytes, as: UTF8.self) : nil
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

    private static let redefinesBibliographyRegex = try? NSRegularExpression(
        pattern: #"\\(?:[egx]?def|renewcommand\*?|DeclareRobustCommand\*?|(?:Renew|Declare)DocumentCommand|let|apptocmd|pretocmd|patchcmd)\s*\{?\s*\\bibliography(?![A-Za-z@])"#
    )
    private static let bibliographyRedefiningNames: Set<String> = [
        "curve", "multibbl", "bibunits", "chapterbib", "multibib",
    ]
    private static let standardSafeStyleFiles: Set<String> = [
        "article.cls", "report.cls", "book.cls", "beamer.cls", "standalone.cls", "minimal.cls",
        "graphicx.sty", "amsmath.sty", "amssymb.sty", "amsthm.sty", "hyperref.sty", "xcolor.sty",
        "fontspec.sty", "inputenc.sty", "fontenc.sty", "babel.sty", "geometry.sty", "listings.sty",
        "verbatim.sty", "natbib.sty", "cite.sty", "microtype.sty", "booktabs.sty", "url.sty",
        "tikz.sty", "pgfplots.sty", "siunitx.sty", "cleveref.sty", "subcaption.sty", "caption.sty",
        "enumitem.sty", "fancyhdr.sty", "setspace.sty", "float.sty", "multirow.sty", "tabularx.sty",
    ]

    /// True when any project source or loaded class/package redefines
    /// `\bibliography`, so `latexpand --expand-bbl` would bypass it (R19L-40).
    private static func redefinesBibliography(files: [URL], verbatimEnvironments: Set<String>, path: String) -> Bool {
        func textRedefines(_ text: String) -> Bool {
            guard text.contains("\\bibliography") else { return false }
            let clean = blankingLiteralsAndVerbatim(
                stripComments(text, verbatimEnvironments: verbatimEnvironments),
                verbatimEnvironments: verbatimEnvironments
            )
            return redefinesBibliographyRegex?.firstMatch(in: clean, range: NSRange(location: 0, length: (clean as NSString).length)) != nil
        }

        var externalStyles: [String] = []
        var seenExternal = Set<String>()
        for url in files where ["tex", "sty", "cls"].contains(url.pathExtension.lowercased()) {
            guard let data = try? Data(contentsOf: url.resolvingSymlinksInPath()),
                  let text = String(data: data, encoding: .utf8) else { continue }
            if textRedefines(text) { return true }
            let refs = references(in: text, verbatimEnvironments: verbatimEnvironments)
            for style in refs.styles where style.ext == "cls" || style.ext == "sty" {
                let base = (style.name as NSString).lastPathComponent
                let stem = base.lowercased().hasSuffix(".\(style.ext)") ? String(base.dropLast(style.ext.count + 1)) : base
                if bibliographyRedefiningNames.contains(stem.lowercased()) { return true }
                let fileName = base.lowercased().hasSuffix(".\(style.ext)") ? base : "\(base).\(style.ext)"
                if !standardSafeStyleFiles.contains(fileName.lowercased()),
                   !fileName.hasPrefix("-"),
                   seenExternal.insert(fileName).inserted {
                    externalStyles.append(fileName)
                }
            }
        }
        guard !externalStyles.isEmpty, let kpsewhich = executable("kpsewhich", path: path) else { return false }
        let process = Process()
        process.executableURL = kpsewhich
        process.arguments = ["-format=tex"] + externalStyles
        process.currentDirectoryURL = FileManager.default.temporaryDirectory
        process.standardInput = FileHandle.nullDevice
        let outPipe = Pipe()
        process.standardOutput = outPipe
        process.standardError = FileHandle.nullDevice
        guard (try? process.run()) != nil else { return false }
        let data = outPipe.fileHandleForReading.readDataToEndOfFile()
        process.waitUntilExit()
        for rawLine in String(decoding: data, as: UTF8.self).split(whereSeparator: \.isNewline) {
            let filePath = rawLine.trimmingCharacters(in: .whitespaces)
            guard !filePath.isEmpty,
                  let fileData = try? RegularFile.read(URL(fileURLWithPath: filePath), maxBytes: 1_048_576) else { continue }
            let text = String(decoding: fileData, as: UTF8.self)
            if textRedefines(text) { return true }
        }
        return false
    }

    /// True when any active source in `sources` has an include whose target
    /// cannot be statically resolved (e.g. invoked reader macro, `\input@path`,
    /// `\foreach`, unresolved `\import`/`\subfileinclude`), excluding TeX-tree,
    /// generated `.bbl`, and drawing wrapper inputs that hold no labels, as well
    /// as non-executing control-sequence references (`\let\oldinput\input`,
    /// `\ifx`, `\ifdefined`, `\string`, `\noexpand`) and text after `\end{document}`
    /// (R19M-25).
    public static func hasUnresolvedOrDynamicIncludes(
        sources: [(text: String, isMain: Bool, inactiveBranches: [Range<Int>])],
        resolves: (Int, String) -> Bool
    ) -> Bool {
        func stripInactive(_ text: String, branches: [Range<Int>]) -> String {
            guard !branches.isEmpty else { return text }
            var bytes = Array(text.utf8)
            for range in branches.reversed() where range.upperBound <= bytes.count {
                bytes.removeSubrange(range)
            }
            return String(decoding: bytes, as: UTF8.self)
        }

        // Collect project-wide custom verbatim declarations across active sources first.
        var declaredVerbatim: Set<String> = []
        let afterInactive = sources.map { stripInactive($0.text, branches: $0.inactiveBranches) }
        for text in afterInactive {
            let cleaned = blankingLiteralsAndVerbatim(stripComments(text))
            declaredVerbatim.formUnion(declaredVerbatimEnvironments(in: cleaned))
        }

        // Strip post-`\end{document}` ranges on main, then strip comments and verbatim spans.
        var activeTexts: [String] = []
        var optionals: [Set<String>] = []
        func stem(_ name: String) -> String {
            name.lowercased().hasSuffix(".tex") ? String(name.dropLast(4)) : name
        }
        for (idx, text) in afterInactive.enumerated() {
            var live = text
            let unread = unreadRanges(
                in: live,
                isMain: sources[idx].isMain,
                verbatimEnvironments: declaredVerbatim,
                tested: { _ in .unknown }
            )
            if !unread.isEmpty {
                var bytes = Array(live.utf8)
                for range in unread.reversed() where range.upperBound <= bytes.count {
                    bytes.removeSubrange(range)
                }
                live = String(decoding: bytes, as: UTF8.self)
            }
            let active = blankingLiteralsAndVerbatim(
                stripComments(live, verbatimEnvironments: declaredVerbatim),
                verbatimEnvironments: declaredVerbatim
            )
            activeTexts.append(active)
            optionals.append(Set(references(in: active, verbatimEnvironments: declaredVerbatim).conditionals.map(stem)))
        }

        // Mirrors Rust `holds_no_label`: TeX-tree helpers, generated `.bbl`, and drawing wrappers.
        func holdsNoLabel(_ target: String) -> Bool {
            let trimmed = target.trimmingCharacters(in: CharacterSet(charactersIn: "\""))
            let baseName = (trimmed as NSString).lastPathComponent.lowercased()
            return baseName.hasPrefix("glyphtounicode")
                || baseName.hasSuffix(".bbl")
                || baseName.hasSuffix(".pdf_tex")
                || baseName.hasSuffix(".pgf")
                || baseName.hasSuffix(".eps_tex")
                || baseName.hasSuffix(".pstex_t")
                || baseName.hasSuffix(".pspdftex")
        }

        func isWord(_ b: UInt8) -> Bool {
            (0x41...0x5A).contains(b) || (0x61...0x7A).contains(b) || b == 0x40
        }

        let macroDefCmds: Set<String> = [
            "newcommand", "renewcommand", "providecommand", "DeclareRobustCommand",
            "NewDocumentCommand", "RenewDocumentCommand", "ProvideDocumentCommand", "DeclareDocumentCommand",
            "def", "edef", "gdef", "xdef",
        ]
        let docCmds: Set<String> = [
            "NewDocumentCommand", "RenewDocumentCommand", "ProvideDocumentCommand", "DeclareDocumentCommand",
        ]
        let importCmds: Set<String> = [
            "import", "subimport", "includefrom", "subincludefrom", "inputfrom", "subinputfrom",
        ]
        let bracedIncludeCmds: Set<String> = ["include", "subfile", "subfileinclude"]
        let nameOnlyOneArg: Set<String> = [
            "newif", "string", "noexpand", "meaning", "show",
            "ifdef", "ifundef", "ifdefempty", "ifdefvoid", "ifdefmacro", "ifdefparam",
            "ifdefprefix", "ifdefprotected", "ifdefltxprotect", "ifdefstring", "ifdefstrequal",
            "ifdefequal", "ifdefcounter", "ifdeflength", "ifdefdimen",
        ]
        let noFiConditionals: Set<String> = [
            "iff", "ifthenelse", "iftoggle", "ifbool", "ifblank", "ifstrempty", "ifstrequal",
            "ifdef", "ifundef", "ifdefempty", "ifdefvoid", "ifdefmacro", "ifdefparam",
            "ifdefprefix", "ifdefprotected", "ifdefltxprotect", "ifdefstring", "ifdefstrequal",
            "ifdefequal", "ifdefcounter", "ifdeflength", "ifdefdimen",
        ]

        var invokedCommands: Set<String> = []
        var candidates: [(fileIndex: Int, target: String, enclosingMacro: String?)] = []

        for (fileIndex, active) in activeTexts.enumerated() {
            var code = Array(active.utf8)
            let n = code.count
            // Mask remaining trailing `%` comment characters so they never confuse token scanning.
            var k = 0
            while k < n {
                if code[k] == 0x25 {
                    let end = TeXSourceScan.contentEnd(code, from: k)
                    for j in k..<end where code[j] < 0x80 { code[j] = 0x20 }
                    k = end
                } else {
                    k += code[k] == 0x5C ? 2 : 1
                }
            }

            func skipHSpace(_ pos: Int) -> Int {
                var p = pos
                while p < n, code[p] == 0x20 || code[p] == 0x09 { p += 1 }
                return p
            }

            func skipSpaceNoBlank(_ pos: Int) -> Int {
                var p = pos
                var breaks = 0
                while p < n {
                    if code[p] == 0x20 || code[p] == 0x09 { p += 1; continue }
                    let br = TeXSourceScan.lineBreakLength(code, at: p)
                    if br > 0 {
                        breaks += 1
                        if breaks >= 2 { break }
                        p += br
                        continue
                    }
                    break
                }
                return p
            }

            func readBraced(_ pos: Int) -> (String, Int)? {
                let p = skipSpaceNoBlank(pos)
                guard p < n, code[p] == 0x7B else { return nil }
                var depth = 1
                var cur = p + 1
                while cur < n, depth > 0 {
                    if code[cur] == 0x5C { cur = min(cur + 2, n); continue }
                    if code[cur] == 0x7B { depth += 1 }
                    else if code[cur] == 0x7D { depth -= 1 }
                    cur += 1
                }
                guard depth == 0 else { return nil }
                let content = String(decoding: code[(p + 1)..<(cur - 1)], as: UTF8.self)
                    .trimmingCharacters(in: .whitespacesAndNewlines)
                return (content, cur)
            }

            func skipBracketed(_ pos: Int) -> Int {
                var p = skipSpaceNoBlank(pos)
                while p < n, code[p] == 0x5B {
                    var depth = 1
                    var brace = 0
                    p += 1
                    while p < n, depth > 0 {
                        if code[p] == 0x5C { p = min(p + 2, n); continue }
                        if code[p] == 0x7B { brace += 1 }
                        else if code[p] == 0x7D { brace = max(0, brace - 1) }
                        else if brace == 0 {
                            if code[p] == 0x5B { depth += 1 }
                            else if code[p] == 0x5D { depth -= 1 }
                        }
                        p += 1
                    }
                    p = skipSpaceNoBlank(p)
                }
                return p
            }

            /// Skips a single control sequence (or `\csname...\endcsname`) operand.
            func skipControlSequenceOperand(_ pos: Int) -> Int {
                var p = skipSpaceNoBlank(pos)
                while p + 12 <= n,
                      String(decoding: code[p..<(p + 12)], as: UTF8.self) == "\\expandafter",
                      (p + 12 == n || !isWord(code[p + 12])) {
                    p = skipSpaceNoBlank(p + 12)
                }
                guard p < n else { return p }
                if code[p] == 0x5C {
                    var e = p + 1
                    while e < n, isWord(code[e]) { e += 1 }
                    if e == p + 1 { return min(p + 2, n) }
                    let name = String(decoding: code[(p + 1)..<e], as: UTF8.self)
                    if name == "csname" {
                        let endToken = Array("\\endcsname".utf8)
                        var scan = e
                        while scan + endToken.count <= n {
                            if (0..<endToken.count).allSatisfy({ code[scan + $0] == endToken[$0] }),
                               (scan + endToken.count == n || !isWord(code[scan + endToken.count])) {
                                return scan + endToken.count
                            }
                            scan += 1
                        }
                        return n
                    }
                    return e
                }
                return p + 1
            }

            var braceDepth = 0
            var conditionals = 0
            var macroStack: [(depth: Int, name: String)] = []
            var pendingMacroBody: String? = nil
            var i = 0

            while i < n {
                let b = code[i]
                if b == 0x7B {
                    braceDepth += 1
                    if let name = pendingMacroBody {
                        macroStack.append((braceDepth, name))
                        pendingMacroBody = nil
                    }
                    i += 1
                    continue
                }
                if b == 0x7D {
                    if let top = macroStack.last, top.depth == braceDepth {
                        macroStack.removeLast()
                    }
                    braceDepth = max(0, braceDepth - 1)
                    i += 1
                    continue
                }
                guard b == 0x5C else { i += 1; continue }
                var end = i + 1
                while end < n, isWord(code[end]) { end += 1 }
                if end == i + 1 {
                    i = min(i + 2, n)
                    continue
                }
                let cmd = String(decoding: code[(i + 1)..<end], as: UTF8.self)
                let enclosing = macroStack.last?.name

                if cmd == "endinput", braceDepth == 0, conditionals == 0 {
                    break
                }

                if macroDefCmds.contains(cmd) {
                    var p = end
                    if p < n, code[p] == 0x2A { p += 1 } // optional `*`
                    p = skipSpaceNoBlank(p)
                    var defName: String? = nil
                    if p < n, code[p] == 0x7B {
                        if let (inside, next) = readBraced(p) {
                            let stripped = inside.hasPrefix("\\") ? String(inside.dropFirst()) : inside
                            if !stripped.isEmpty { defName = stripped }
                            p = next
                        }
                    } else if p < n, code[p] == 0x5C {
                        var e = p + 1
                        while e < n, isWord(code[e]) { e += 1 }
                        if e > p + 1 {
                            defName = String(decoding: code[(p + 1)..<e], as: UTF8.self)
                            p = e
                        }
                    }
                    if ["def", "edef", "gdef", "xdef"].contains(cmd) {
                        var breaks = 0
                        while p < n, code[p] != 0x7B {
                            let br = TeXSourceScan.lineBreakLength(code, at: p)
                            if br > 0 {
                                breaks += 1
                                if breaks >= 2 { break }
                                p += br
                                continue
                            }
                            if code[p] == 0x5C { p = min(p + 2, n); continue }
                            p += 1
                        }
                    } else {
                        p = skipBracketed(p)
                        if docCmds.contains(cmd), let (_, next) = readBraced(p) {
                            p = skipSpaceNoBlank(next)
                        }
                    }
                    if p < n, code[p] == 0x7B, let defName {
                        pendingMacroBody = defName
                    }
                    i = p
                    continue
                }

                if cmd == "let" {
                    var p = skipControlSequenceOperand(end)
                    p = skipSpaceNoBlank(p)
                    if p < n, code[p] == 0x3D { p += 1 } // optional `=`
                    p = skipControlSequenceOperand(p)
                    i = p
                    continue
                }
                if cmd == "ifx" {
                    conditionals += 1
                    var p = skipControlSequenceOperand(end)
                    p = skipControlSequenceOperand(p)
                    i = p
                    continue
                }
                if cmd == "ifdefined" {
                    conditionals += 1
                    i = skipControlSequenceOperand(end)
                    continue
                }
                if nameOnlyOneArg.contains(cmd) {
                    i = skipControlSequenceOperand(end)
                    continue
                }
                if cmd == "fi" {
                    conditionals = max(0, conditionals - 1)
                    i = end
                    continue
                }
                if cmd.hasPrefix("if"), !noFiConditionals.contains(cmd) {
                    let probe = skipHSpace(end)
                    if probe >= n || code[probe] != 0x7B {
                        conditionals += 1
                    }
                }

                if cmd != enclosing {
                    invokedCommands.insert(cmd)
                }

                if importCmds.contains(cmd) {
                    var p = end
                    if p < n, code[p] == 0x2A { p += 1 }
                    if let (dir, afterDir) = readBraced(p), let (name, afterName) = readBraced(afterDir) {
                        let target = dir.isEmpty || dir.hasSuffix("/") ? dir + name : dir + "/" + name
                        if !target.isEmpty {
                            candidates.append((fileIndex, target, enclosing))
                        }
                        i = afterName
                        continue
                    }
                    i = end
                    continue
                }

                if bracedIncludeCmds.contains(cmd) {
                    var p = end
                    if p < n, code[p] == 0x2A { p += 1 }
                    if let (target, after) = readBraced(p) {
                        if !target.isEmpty {
                            candidates.append((fileIndex, target, enclosing))
                        }
                        i = after
                        continue
                    }
                    i = end
                    continue
                }

                if cmd == "input" {
                    var p = end
                    if p < n, code[p] == 0x2A { p += 1 }
                    if let (target, after) = readBraced(p) {
                        if !target.isEmpty {
                            candidates.append((fileIndex, target, enclosing))
                        }
                        i = after
                        continue
                    }
                    // TeX primitive unbraced `\input filename`: must stay on the same line.
                    let afterSpace = skipHSpace(p)
                    if afterSpace < n,
                       code[afterSpace] != 0x0A,
                       code[afterSpace] != 0x0D,
                       code[afterSpace] != 0x25,
                       code[afterSpace] != 0x7B,
                       code[afterSpace] != 0x7D,
                       (afterSpace > p || code[afterSpace] == 0x5C) {
                        var cur = afterSpace
                        let target: String
                        if code[cur] == 0x22 {
                            cur += 1
                            let start = cur
                            while cur < n, code[cur] != 0x22, code[cur] != 0x0A, code[cur] != 0x0D { cur += 1 }
                            target = String(decoding: code[start..<cur], as: UTF8.self)
                            if cur < n, code[cur] == 0x22 { cur += 1 }
                        } else {
                            let start = cur
                            while cur < n,
                                  ![0x20, 0x09, 0x0A, 0x0D, 0x25, 0x7B, 0x7D].contains(code[cur]) {
                                cur += 1
                            }
                            target = String(decoding: code[start..<cur], as: UTF8.self)
                        }
                        if !target.isEmpty {
                            candidates.append((fileIndex, target, enclosing))
                            i = cur
                            continue
                        }
                    }
                    i = end
                    continue
                }

                i = end
            }
        }

        for (fileIndex, target, enclosingMacro) in candidates {
            if holdsNoLabel(target) { continue }
            let isDynamic = target.contains("\\") || target.contains("#")
            if isDynamic {
                if let macro = enclosingMacro {
                    if invokedCommands.contains(macro) { return true }
                } else {
                    return true
                }
                continue
            }
            if !optionals[fileIndex].contains(stem(target)), !resolves(fileIndex, target) {
                if let macro = enclosingMacro {
                    if invokedCommands.contains(macro) { return true }
                } else {
                    return true
                }
            }
        }
        return false
    }

    private struct StaticTeXInclude {
        let target: String
        /// The UTF-8 offset after the command and its argument.
        let end: Int
        /// `\input{…}` in the body, not in a tabularray table, which makes a row of any text after the last.
        let inRunningText: Bool
        let isInput: Bool
        let inBody: Bool
        let inFrame: Bool
        let braceDepth: Int
        let precededByControlWord: Bool
        let precededByInlineText: Bool
        let precededByNonSpaceInline: Bool
        let followedByJoinableContent: Bool
    }

    /// Scans active (comment- and verbatim-blanked) `text` for static `\input` /
    /// `\include` directives along with their join and nesting context (R19M-01/03/07).
    private static func scanStaticTeXIncludes(
        in text: String,
        isMain: Bool,
        verbatimEnvironments: Set<String>
    ) -> (includes: [StaticTeXInclude], unsafeEndInput: Bool, hasDocumentMarkers: Bool) {
        let bytes = Array(text.utf8)
        let n = bytes.count

        // Mask `%` comments so line-end checks see only active code, at the same offsets: one
        // that has its line to itself goes with the line break, as `stripComments` drops it.
        var code = Array(blankingLiteralsAndVerbatim(text, verbatimEnvironments: verbatimEnvironments).utf8)
        var k = 0
        var lineIsBlank = true
        while k < n {
            let lineBreak = TeXSourceScan.lineBreakLength(bytes, at: k)
            if code[k] == 0x25 {
                var end = TeXSourceScan.contentEnd(code, from: k)
                if lineIsBlank { end += TeXSourceScan.lineBreakLength(code, at: end) }
                for j in k..<end { code[j] = 0x20 }
                k = end
            } else if lineBreak > 0 {
                lineIsBlank = true
                k += lineBreak
            } else {
                if bytes[k] != 0x20, bytes[k] != 0x09 { lineIsBlank = false }
                k += code[k] == 0x5C && TeXSourceScan.lineBreakLength(code, at: k + 1) == 0 ? 2 : 1
            }
        }

        func isLetter(_ b: UInt8) -> Bool { (0x41...0x5A).contains(b) || (0x61...0x7A).contains(b) }
        func isWordChar(_ b: UInt8) -> Bool { isLetter(b) || b == 0x40 }
        func readBracedArg(from start: Int) -> (String, Int)? {
            var p = start
            while p < n, [0x20, 0x09, 0x0A, 0x0D].contains(code[p]) { p += 1 }
            guard p < n, code[p] == 0x7B else { return nil }
            p += 1
            let begin = p
            var depth = 1
            while p < n, depth > 0 {
                if code[p] == 0x5C { p += 2; continue }
                if code[p] == 0x7B { depth += 1 }
                else if code[p] == 0x7D {
                    depth -= 1
                    if depth == 0 {
                        var raw = String(decoding: code[begin..<p], as: UTF8.self)
                            .trimmingCharacters(in: .whitespacesAndNewlines)
                        if raw.hasPrefix("\""), raw.hasSuffix("\""), raw.count >= 2 {
                            raw = String(raw.dropFirst().dropLast())
                        }
                        return (raw, p + 1)
                    }
                }
                p += 1
            }
            return nil
        }
        func skipEnvName(from start: Int) -> (String, Int)? {
            var p = start
            while p < n, code[p] == 0x20 || code[p] == 0x09 { p += 1 }
            guard p < n, code[p] == 0x7B else { return nil }
            p += 1
            let begin = p
            while p < n, code[p] != 0x7D, code[p] != 0x0A, code[p] != 0x0D { p += 1 }
            guard p < n, code[p] == 0x7D else { return nil }
            return (String(decoding: code[begin..<p], as: UTF8.self).trimmingCharacters(in: .whitespaces), p + 1)
        }
        func followedByJoinable(after pos: Int) -> Bool {
            var p = pos
            var breaks = 0
            while p < n {
                if code[p] == 0x20 || code[p] == 0x09 { p += 1; continue }
                let br = TeXSourceScan.lineBreakLength(code, at: p)
                if br > 0 {
                    breaks += 1
                    if breaks >= 2 { return false } // blank line -> \par
                    p += br
                    continue
                }
                break
            }
            guard p < n else { return false }
            if code[p] == 0x7D { return false } // '}'
            if code[p] == 0x5C {
                var e = p + 1
                while e < n, isWordChar(code[e]) { e += 1 }
                let nextCmd = String(decoding: code[(p + 1)..<e], as: UTF8.self)
                if nextCmd == "par" { return false }
                if nextCmd == "end", let (env, _) = skipEnvName(from: e), env == "document" { return false }
            }
            return true
        }
        func precededByControlWord(before pos: Int) -> Bool {
            guard pos > 0, isWordChar(code[pos - 1]) else { return false }
            var q = pos - 1
            while q > 0, isWordChar(code[q - 1]) { q -= 1 }
            guard q > 0, code[q - 1] == 0x5C else { return false }
            // Odd run of backslashes means a real control word.
            var bs = 0
            var r = q - 1
            while true {
                bs += 1
                if r == 0 || code[r - 1] != 0x5C { break }
                r -= 1
            }
            return bs % 2 == 1
        }
        func precededByInlineText(before pos: Int) -> Bool {
            var q = pos
            while q > 0, code[q - 1] != 0x0A, code[q - 1] != 0x0D { q -= 1 }
            for idx in q..<pos {
                let b = code[idx]
                if b != 0x20 && b != 0x09 && b != 0x7B { return true }
            }
            return false
        }

        let noFiConditionals: Set<String> = [
            "iff", "ifthenelse", "iftoggle", "ifbool", "ifblank", "ifstrempty", "ifstrequal",
            "ifdef", "ifundef", "ifdefempty", "ifdefvoid", "ifdefmacro", "ifdefparam",
            "ifdefprefix", "ifdefprotected", "ifdefstring", "ifdefstrequal", "ifdefequal",
            "ifdefcounter", "ifdefdimen", "ifdeflength",
        ]
        var includes: [StaticTeXInclude] = []
        var unsafeEndInput = false
        var hasDocumentMarkers = false
        var inBody = !isMain
        var environments: [String] = []
        var braceDepth = 0
        var frameDepth = 0
        var conditionals = 0
        var i = 0

        while i < n {
            let b = code[i]
            if b == 0x7B { braceDepth += 1; i += 1; continue }
            if b == 0x7D { braceDepth = max(0, braceDepth - 1); i += 1; continue }
            guard b == 0x5C else { i += 1; continue }
            let cmdStart = i
            var end = i + 1
            while end < n, isWordChar(code[end]) { end += 1 }
            if end == i + 1 {
                i = min(i + 2, n)
                continue
            }
            let cmd = String(decoding: code[(i + 1)..<end], as: UTF8.self)
            var p = end

            if cmd == "documentclass" {
                hasDocumentMarkers = true
                i = end
                continue
            }
            if cmd == "begin", let (env, next) = skipEnvName(from: p) {
                if env == "document" {
                    hasDocumentMarkers = true
                    inBody = true
                } else if env == "frame" || env == "frame*" {
                    frameDepth += 1
                }
                environments.append(env)
                i = next
                continue
            }
            if cmd == "end", let (env, next) = skipEnvName(from: p) {
                if env == "frame" || env == "frame*" {
                    frameDepth = max(0, frameDepth - 1)
                }
                if let open = environments.lastIndex(of: env) { environments.removeSubrange(open...) }
                i = next
                continue
            }
            if cmd == "endinput" {
                // Lone start-of-line `\endinput` outside conditionals is handled by latexpand.
                var lineStart = cmdStart
                while lineStart > 0, code[lineStart - 1] != 0x0A, code[lineStart - 1] != 0x0D { lineStart -= 1 }
                let lineEnd = TeXSourceScan.contentEnd(code, from: end)
                let cleanBefore = code[lineStart..<cmdStart].allSatisfy { $0 == 0x20 || $0 == 0x09 }
                let cleanAfter = code[end..<lineEnd].allSatisfy { $0 == 0x20 || $0 == 0x09 }
                if cleanBefore && cleanAfter && conditionals == 0 {
                    break
                }
                unsafeEndInput = true
                i = end
                continue
            }
            if cmd == "newif" || cmd == "string" || cmd == "noexpand" {
                while p < n, code[p] == 0x20 || code[p] == 0x09 { p += 1 }
                if p < n, code[p] == 0x5C {
                    p += 1
                    while p < n, isWordChar(code[p]) { p += 1 }
                }
                i = p
                continue
            }
            if cmd == "let" {
                while p < n, code[p] == 0x20 || code[p] == 0x09 { p += 1 }
                if p < n, code[p] == 0x5C {
                    p += 1
                    while p < n, isWordChar(code[p]) { p += 1 }
                }
                while p < n, code[p] == 0x20 || code[p] == 0x09 || code[p] == 0x3D { p += 1 }
                if p < n, code[p] == 0x5C {
                    p += 1
                    while p < n, isWordChar(code[p]) { p += 1 }
                }
                i = p
                continue
            }
            if cmd == "ifdefined" || cmd == "ifx" {
                conditionals += 1
                let count = cmd == "ifx" ? 2 : 1
                for _ in 0..<count {
                    while p < n, code[p] == 0x20 || code[p] == 0x09 { p += 1 }
                    if p < n, code[p] == 0x5C {
                        p += 1
                        while p < n, isWordChar(code[p]) { p += 1 }
                    }
                }
                i = p
                continue
            }
            if cmd == "fi" {
                conditionals = max(0, conditionals - 1)
                i = end
                continue
            }
            if cmd.hasPrefix("if"), !noFiConditionals.contains(cmd) {
                var probe = end
                while probe < n, code[probe] == 0x20 || code[probe] == 0x09 { probe += 1 }
                if probe >= n || code[probe] != 0x7B {
                    conditionals += 1
                }
                i = end
                continue
            }
            if cmd == "input" || cmd == "include" {
                let isInput = cmd == "input"
                var target: String? = nil
                var after = end
                if let (arg, next) = readBracedArg(from: p) {
                    target = arg
                    after = next
                } else if isInput {
                    while p < n, code[p] == 0x20 || code[p] == 0x09 { p += 1 }
                    let begin = p
                    while p < n, ![0x20, 0x09, 0x0A, 0x0D, 0x25, 0x7B, 0x7D].contains(code[p]) { p += 1 }
                    if p > begin {
                        target = String(decoding: code[begin..<p], as: UTF8.self)
                        after = p
                    }
                }
                if let target, !target.isEmpty {
                    includes.append(StaticTeXInclude(
                        target: target,
                        end: after,
                        inRunningText: isInput && code[after - 1] == 0x7D && inBody
                            && !environments.contains { $0.hasSuffix("tblr") },
                        isInput: isInput,
                        inBody: inBody,
                        inFrame: frameDepth > 0,
                        braceDepth: braceDepth,
                        precededByControlWord: precededByControlWord(before: cmdStart),
                        precededByInlineText: precededByInlineText(before: cmdStart),
                        precededByNonSpaceInline: cmdStart > 0 && code[cmdStart - 1] != 0x20 && code[cmdStart - 1] != 0x09 && code[cmdStart - 1] != 0x0A && code[cmdStart - 1] != 0x0D && precededByInlineText(before: cmdStart),
                        followedByJoinableContent: followedByJoinable(after: after)
                    ))
                    i = after
                    continue
                }
            }
            i = end
        }
        return (includes, unsafeEndInput, hasDocumentMarkers)
    }

    /// Resolves a static `\input`/`\include` target relative to `mainDir` against `known` `.tex` URLs.
    private static func resolveStagedTeX(_ target: String, mainDir: URL, known: [String: URL]) -> URL? {
        guard !target.isEmpty, !target.contains("\\"), !target.contains("#") else { return nil }
        let candidates = target.lowercased().hasSuffix(".tex") ? [target] : [target + ".tex", target]
        for cand in candidates {
            let url = mainDir.appendingPathComponent(cand).standardizedFileURL
            if let hit = known[url.path] { return hit }
        }
        return nil
    }

    /// The non-main `.tex` URLs in `inRoot` that `latexpand` actually reaches and
    /// inlines via static `\input`/`\include` starting from `mainStd` (R19M-06).
    private static func inlinedTeXURLs(mainStd: URL, inRoot: [URL], verbatimEnvironments: Set<String>) -> Set<URL> {
        let mainDir = mainStd.deletingLastPathComponent()
        var byPath: [String: URL] = [:]
        for url in inRoot where url.pathExtension.lowercased() == "tex" {
            byPath[url.standardizedFileURL.path] = url.standardizedFileURL
        }
        var visited: Set<URL> = [mainStd]
        var inlined: Set<URL> = []
        var queue: [URL] = [mainStd]
        var cursor = 0
        while cursor < queue.count {
            let current = queue[cursor]
            cursor += 1
            guard let data = try? Data(contentsOf: current.resolvingSymlinksInPath()),
                  let text = String(data: data, encoding: .utf8) else { continue }
            var changes = TextChanges()
            let scan = scanStaticTeXIncludes(
                in: readText(of: text, isMain: current == mainStd, verbatimEnvironments: verbatimEnvironments, changes: &changes),
                isMain: current == mainStd, verbatimEnvironments: verbatimEnvironments
            )
            for inc in scan.includes {
                guard let resolved = resolveStagedTeX(inc.target, mainDir: mainDir, known: byPath) else { continue }
                if resolved != mainStd { inlined.insert(resolved) }
                if visited.insert(resolved).inserted { queue.append(resolved) }
            }
        }
        return inlined
    }

    /// True when `text` is empty or contains verbatim environments, inline
    /// literal commands, blank lines, or `\par` (unsafe to flatten inside
    /// braces, R19M-07).
    private static func containsBraceUnsafeContent(_ text: String, verbatimEnvironments: Set<String>) -> Bool {
        if text.isEmpty { return true }
        let stripped = stripComments(text, verbatimEnvironments: verbatimEnvironments)
        let bytes = Array(stripped.utf8)
        let n = bytes.count
        let inlineVerbCmds: Set<String> = ["verb", "Verb", "lstinline", "mintinline", "mint", "SaveVerb"]

        var i = 0
        // Start at 1 so a leading blank line (`\n...` or `   \n...`) also triggers `\par`.
        var consecutiveBreaks = 1
        while i < n {
            let br = TeXSourceScan.lineBreakLength(bytes, at: i)
            if br > 0 {
                consecutiveBreaks += 1
                if consecutiveBreaks >= 2 { return true }
                i += br
                continue
            }
            if bytes[i] == 0x20 || bytes[i] == 0x09 { i += 1; continue }
            consecutiveBreaks = 0
            if bytes[i] == 0x25 {
                i = TeXSourceScan.contentEnd(bytes, from: i)
                continue
            }
            guard bytes[i] == 0x5C else { i += 1; continue }
            var end = i + 1
            while end < n, (0x41...0x5A).contains(bytes[end]) || (0x61...0x7A).contains(bytes[end]) { end += 1 }
            if end == i + 1 { i = min(i + 2, n); continue }
            let cmd = String(decoding: bytes[(i + 1)..<end], as: UTF8.self)
            if cmd == "par" || inlineVerbCmds.contains(cmd) { return true }
            if cmd == "begin", end < n {
                var p = end
                while p < n, bytes[p] == 0x20 || bytes[p] == 0x09 { p += 1 }
                if p < n, bytes[p] == 0x7B {
                    let s = p + 1
                    var e = s
                    while e < n, bytes[e] != 0x7D, bytes[e] != 0x0A, bytes[e] != 0x0D { e += 1 }
                    if e < n, bytes[e] == 0x7D {
                        let env = String(decoding: bytes[s..<e], as: UTF8.self).trimmingCharacters(in: .whitespaces)
                        if verbatimEnvs.contains(env) || verbatimEnvironments.contains(env) { return true }
                    }
                }
            }
            i = end
        }
        return false
    }

    /// True when `stripped` starts with a blank line (only spaces/tabs before the first line break).
    private static func startsWithBlankLine(_ stripped: String) -> Bool {
        let bytes = Array(stripped.utf8)
        var i = 0
        while i < bytes.count, bytes[i] == 0x20 || bytes[i] == 0x09 { i += 1 }
        return i < bytes.count && (bytes[i] == 0x0A || bytes[i] == 0x0D)
    }

    /// True when `raw` is non-empty and stripping comments leaves only whitespace.
    private static func isCommentOnly(raw: String, stripped: String) -> Bool {
        !raw.isEmpty && stripped.utf8.allSatisfy { [0x20, 0x09, 0x0A, 0x0D].contains($0) }
    }

    /// Returns the static `\input` target if `bytes[0..<end]` ends with `\input{target}`
    /// or primitive `\input target` on its final line.
    private static func trailingStaticInputTarget(in bytes: [UInt8], end: Int) -> String? {
        guard end > 0 else { return nil }
        func hasInputPrefix(endingAt idx: Int) -> Bool {
            let token = Array("\\input".utf8)
            guard idx >= token.count else { return false }
            let start = idx - token.count
            guard (0..<token.count).allSatisfy({ bytes[start + $0] == token[$0] }) else { return false }
            var bs = 0
            var r = start
            while true {
                bs += 1
                if r == 0 || bytes[r - 1] != 0x5C { break }
                r -= 1
            }
            return bs % 2 == 1
        }
        if bytes[end - 1] == 0x7D {
            var q = end - 1
            while q > 0, bytes[q - 1] != 0x7B, bytes[q - 1] != 0x0A, bytes[q - 1] != 0x0D { q -= 1 }
            guard q > 0, bytes[q - 1] == 0x7B else { return nil }
            let target = String(decoding: bytes[q..<(end - 1)], as: UTF8.self).trimmingCharacters(in: .whitespaces)
            var cmdEnd = q - 1
            while cmdEnd > 0, bytes[cmdEnd - 1] == 0x20 || bytes[cmdEnd - 1] == 0x09 { cmdEnd -= 1 }
            if hasInputPrefix(endingAt: cmdEnd), !target.isEmpty { return target }
            return nil
        }
        var argStart = end
        while argStart > 0,
              ![0x20, 0x09, 0x0A, 0x0D, 0x25, 0x7B, 0x7D].contains(bytes[argStart - 1]) {
            argStart -= 1
        }
        guard argStart < end else { return nil }
        var cmdEnd = argStart
        while cmdEnd > 0, bytes[cmdEnd - 1] == 0x20 || bytes[cmdEnd - 1] == 0x09 { cmdEnd -= 1 }
        guard cmdEnd < argStart, hasInputPrefix(endingAt: cmdEnd) else { return nil }
        let target = String(decoding: bytes[argStart..<end], as: UTF8.self).trimmingCharacters(in: .whitespaces)
        return target.isEmpty ? nil : target
    }

    /// True when stripping comments leaves a file whose last line ends in an
    /// unspaced `%` (`93.2%`), a control word (`the \TeX`), or transitively
    /// a trailing `\input` whose target ends in such a hazard (R19M-03).
    /// Files ending in spaced comments (`Intro text % note`) stay safe.
    private static func endsWithJoinHazard(
        _ url: URL,
        texByPath: [String: (url: URL, rel: String, text: String, data: Data)],
        mainDir: URL,
        knownTexURLs: [String: URL],
        verbatimEnvironments: Set<String>,
        seen: inout Set<URL>
    ) -> Bool {
        guard seen.insert(url).inserted, let text = texByPath[url.path]?.text else { return false }
        let stripped = stripComments(text, verbatimEnvironments: verbatimEnvironments)
        let bytes = Array(stripped.utf8)
        var end = bytes.count
        // latexpand stops at a lone start-of-line `\endinput`, so nothing on or after it joins.
        var lineStart = 0
        while lineStart < end {
            let contentEnd = TeXSourceScan.contentEnd(bytes, from: lineStart)
            var p = lineStart
            while p < contentEnd, bytes[p] == 0x20 || bytes[p] == 0x09 { p += 1 }
            let endinputBytes = Array("\\endinput".utf8)
            if p + endinputBytes.count <= contentEnd,
               (0..<endinputBytes.count).allSatisfy({ bytes[p + $0] == endinputBytes[$0] }) {
                let after = p + endinputBytes.count
                if bytes[after..<contentEnd].allSatisfy({ $0 == 0x20 || $0 == 0x09 }) {
                    end = lineStart
                    break
                }
            }
            lineStart = contentEnd + TeXSourceScan.lineBreakLength(bytes, at: contentEnd)
        }
        // Trim at most one trailing line break; a blank line already ends the paragraph.
        if end >= 2, bytes[end - 2] == 0x0D, bytes[end - 1] == 0x0A { end -= 2 }
        else if end >= 1, bytes[end - 1] == 0x0A || bytes[end - 1] == 0x0D { end -= 1 }
        guard end > 0 else { return false }
        // If another line break sits immediately before, the file ends with a blank line.
        if bytes[end - 1] == 0x0A || bytes[end - 1] == 0x0D { return false }

        // Trim trailing horizontal spaces/tabs (spaces after a control word are also eaten by TeX).
        var p = end
        while p > 0, bytes[p - 1] == 0x20 || bytes[p - 1] == 0x09 { p -= 1 }
        guard p > 0 else { return false }

        // Case 1: unescaped `%` with NO whitespace before it (`93.2%`).
        if bytes[p - 1] == 0x25 {
            var bs = 0
            var q = p - 1
            while q > 0, bytes[q - 1] == 0x5C { bs += 1; q -= 1 }
            if bs % 2 == 0 {
                // Space or tab before `%` (`Intro text %`) already emits a space token.
                if p >= 2, bytes[p - 2] == 0x20 || bytes[p - 2] == 0x09 { return false }
                return true
            }
        }
        // Case 2: trailing control word (`the \TeX`).
        func isWordChar(_ b: UInt8) -> Bool {
            (0x41...0x5A).contains(b) || (0x61...0x7A).contains(b) || b == 0x40
        }
        if isWordChar(bytes[p - 1]) {
            var q = p - 1
            while q > 0, isWordChar(bytes[q - 1]) { q -= 1 }
            if q > 0, bytes[q - 1] == 0x5C {
                var bs = 0
                var r = q - 1
                while true {
                    bs += 1
                    if r == 0 || bytes[r - 1] != 0x5C { break }
                    r -= 1
                }
                if bs % 2 == 1 { return true }
            }
        }
        // Case 3: transitive trailing `\input{child}` (`a.tex = "\input{b}"`, `b.tex = "93.2%"`).
        if let child = trailingStaticInputTarget(in: bytes, end: p),
           let childURL = resolveStagedTeX(child, mainDir: mainDir, known: knownTexURLs) {
            return endsWithJoinHazard(
                childURL,
                texByPath: texByPath,
                mainDir: mainDir,
                knownTexURLs: knownTexURLs,
                verbatimEnvironments: verbatimEnvironments,
                seen: &seen
            )
        }
        return false
    }

    /// Runs `latexpand --keep-comments [--expand-bbl <bbl>] <main>` inside a
    /// private staging directory containing only validated in-root inputs, with
    /// `TEXINPUTS=.` so external files cannot be read. Returns `nil` when
    /// confinement cannot be guaranteed, `latexpand` is unavailable, a
    /// `.tex` source or the result is not UTF-8, a `%` may be printed text
    /// (`mayPrintPercent`), or the paper would still need one of the other
    /// `.tex` files, by its text or by its name. What the build never reads
    /// (`readText`) is not in the result.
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
        guard mayPrintPercent(inRoot, main: mainStd, verbatimEnvironments: environments, path: path) == nil else { return nil }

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

        var stagedTex: [(url: URL, rel: String, text: String, data: Data)] = []
        var texByPath: [String: (url: URL, rel: String, text: String, data: Data)] = [:]
        for url in inRoot where url.pathExtension.lowercased() == "tex" {
            guard url.path.hasPrefix(basePrefix) else { return nil }
            let rel = String(url.path.dropFirst(basePrefix.count))
            guard !rel.isEmpty, !rel.split(separator: "/").contains("..") else { return nil }
            // A source in another encoding ships byte for byte, unflattened.
            guard var data = try? Data(contentsOf: url), var text = String(data: data, encoding: .utf8) else { return nil }
            var changes = TextChanges()
            text = readText(of: text, isMain: url == mainStd, verbatimEnvironments: environments, changes: &changes)
            if text.utf8.count < data.count { data = Data(text.utf8) }
            let relDir = (rel as NSString).deletingLastPathComponent
            guard includesStayWithinBase(text, mainRelativeDir: mainRelDir, fileRelativeDir: relDir) else { return nil }
            guard !hasDirectiveInLiteralSpan(text, verbatimEnvironments: environments) else { return nil }
            let item = (url, rel, text, data)
            stagedTex.append(item)
            texByPath[url.standardizedFileURL.path] = item
        }

        // Only `.tex` files reachable via static `\input`/`\include` are inlined by latexpand (R19M-06).
        let mainDir = mainStd.deletingLastPathComponent()
        let knownTexURLs = Dictionary(uniqueKeysWithValues: stagedTex.map { ($0.url.standardizedFileURL.path, $0.url.standardizedFileURL) })
        let inlined = inlinedTeXURLs(mainStd: mainStd, inRoot: inRoot, verbatimEnvironments: environments)
        var scanCache: [String: (includes: [StaticTeXInclude], unsafeEndInput: Bool, hasDocumentMarkers: Bool)] = [:]
        for item in stagedTex where item.url == mainStd || inlined.contains(item.url) {
            let scan = scanStaticTeXIncludes(in: item.text, isMain: item.url == mainStd, verbatimEnvironments: environments)
            // R19M-01: `\endinput` inside a conditional or after text breaks latexpand.
            if scan.unsafeEndInput { return nil }
            // R19M-02: standalone/docmute non-main sources with `\documentclass` or `\begin{document}`.
            if item.url != mainStd && scan.hasDocumentMarkers { return nil }
            scanCache[item.url.standardizedFileURL.path] = scan
        }
        func subtreeHasBraceUnsafe(_ start: URL, seen: inout Set<URL>) -> Bool {
            guard seen.insert(start).inserted, let item = texByPath[start.path] else { return false }
            if containsBraceUnsafeContent(item.text, verbatimEnvironments: environments) { return true }
            for child in scanCache[start.path]?.includes ?? [] {
                guard let next = resolveStagedTeX(child.target, mainDir: mainDir, known: knownTexURLs) else { return true }
                if subtreeHasBraceUnsafe(next, seen: &seen) { return true }
            }
            return false
        }
        for item in stagedTex where item.url == mainStd || inlined.contains(item.url) {
            for inc in scanCache[item.url.standardizedFileURL.path]?.includes ?? [] {
                // R19M-07: `\input` inside Beamer `frame` or inside braces with verbatim/\verb/blank lines.
                if inc.inFrame { return nil }
                if inc.braceDepth > 0 {
                    guard let targetURL = resolveStagedTeX(inc.target, mainDir: mainDir, known: knownTexURLs) else { return nil }
                    var seen = Set<URL>()
                    if subtreeHasBraceUnsafe(targetURL, seen: &seen) { return nil }
                }
                if inc.isInput {
                    // R19M-03: control word directly before `\input` merges tokens (`\ifdraft\input{draft}`).
                    if inc.precededByControlWord { return nil }
                    if let targetURL = resolveStagedTeX(inc.target, mainDir: mainDir, known: knownTexURLs),
                       let targetItem = texByPath[targetURL.path] {
                        if inc.precededByInlineText {
                            if targetItem.text.isEmpty { return nil }
                            if let first = targetItem.text.utf8.first, first == 0x20 || first == 0x09 {
                                return nil
                            }
                            let strippedTarget = stripComments(targetItem.text, verbatimEnvironments: environments)
                            if startsWithBlankLine(strippedTarget) { return nil }
                            if inc.followedByJoinableContent && inc.precededByNonSpaceInline
                                && isCommentOnly(raw: targetItem.text, stripped: strippedTarget) {
                                return nil
                            }
                        }
                        if inc.inBody && inc.followedByJoinableContent {
                            var seenJoin = Set<URL>()
                            if endsWithJoinHazard(
                                targetURL,
                                texByPath: texByPath,
                                mainDir: mainDir,
                                knownTexURLs: knownTexURLs,
                                verbatimEnvironments: environments,
                                seen: &seenJoin
                            ) {
                                return nil
                            }
                        }
                    }
                }
            }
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
            // R19L-40: a class/package that redefines `\bibliography` (e.g. `curve`) needs the
            // `\bibliography` command preserved and `main.bbl` shipped beside `main.tex`.
            let bblText = String(decoding: bblData, as: UTF8.self)
            let inlines = otherBBLs.isEmpty
                && percentInLineRegex?.firstMatch(in: bblText, range: NSRange(location: 0, length: (bblText as NSString).length)) == nil
                && !redefinesBibliography(files: inRoot, verbatimEnvironments: environments, path: path)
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

        for (url, rel, original, originalData) in stagedTex {
            let target = stage.appendingPathComponent(rel)
            // R20D-23: TeX makes a space of the end of the file and another of the blank or line end after
            // `\input{…}`, which latexpand writes where TeX skips it: at the start of a line. Behind
            // `\detokenize{}`, which expands to nothing, it stays.
            var marked = Array(original.utf8)
            for inc in (scanCache[url.standardizedFileURL.path]?.includes ?? []).reversed()
            where inc.inRunningText && resolveStagedTeX(inc.target, mainDir: mainDir, known: knownTexURLs) != nil
                && (inc.end == marked.count || [0x20, 0x09, 0x0A, 0x0D].contains(marked[inc.end])) {
                marked.insert(contentsOf: "\\detokenize{}".utf8, at: inc.end)
            }
            let text = String(decoding: marked, as: UTF8.self)
            let rawData = marked.count == original.utf8.count ? originalData : Data(marked)
            var stagedData = rawData
            if stagedBBL != nil, hasCommentedBibliography(text) {
                // `bundleEntries` counts the comments that stay, unless they hold the command too.
                let stripped = stripComments(text, verbatimEnvironments: environments, kept: {})
                stagedData = Data((hasCommentedBibliography(stripped)
                    ? stripComments(text, verbatimEnvironments: environments) : stripped).utf8)
            }
            // R19M-03: TeX ends every input file with a line break, including an empty file.
            if rel != mainRel, stagedData.last != 0x0A, stagedData.last != 0x0D {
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
    /// stage copies straight from disk so figures never sit in memory. A
    /// folder that names only pass through (`passedFolders`) is a copy of an
    /// empty one, whose URL has a directory path.
    public enum BundleContent {
        case data(Data)
        case file(URL)

        var emptyFolder: URL? {
            guard case let .file(url) = self, url.hasDirectoryPath else { return nil }
            return url
        }
    }

    /// The folders that `name` enters and leaves again by `..`, relative to
    /// where it starts: `runs/a` for `runs/a/../data.dat`. The system opens
    /// such a file only when that folder exists (R20D-17).
    private static func passedFolders(_ name: String) -> [String] {
        guard !name.hasPrefix("/") else { return [] }
        var folders: [String] = []
        var at: [Substring] = []
        for part in name.split(separator: "/") where part != "." {
            if part == "..", let last = at.last, last != ".." {
                folders.append(at.joined(separator: "/"))
                at.removeLast()
            } else {
                at.append(part)
            }
        }
        return folders
    }

    /// The names with a `/../` that `source` writes out, whatever command reads
    /// them. A name may hold blanks in braces, and follows one in `\input a/../b`.
    private static func namesWithParent(in source: String, verbatimEnvironments: Set<String>) -> [String] {
        guard source.contains("/../") else { return [] }
        let code = blankingLiteralsAndVerbatim(
            stripComments(source, verbatimEnvironments: verbatimEnvironments), verbatimEnvironments: verbatimEnvironments
        )
        let marks = Set("{}[]\"\\%#,=\r\n".utf8)
        return code.utf8.split(whereSeparator: marks.contains).flatMap { part -> [String] in
            let name = String(decoding: part, as: UTF8.self).trimmingCharacters(in: .whitespaces)
            guard name.contains("/../"), let slash = name.firstIndex(of: "/") else { return [] }
            let blank = name[..<slash].lastIndex(where: \.isWhitespace)
            return [name] + (blank.map { [String(name[name.index(after: $0)...])] } ?? [])
        }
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
    /// `path`), but for `main` up to where that begins. Text the build never
    /// reads stays out as comments do, which `changed` tells. A folder that
    /// names only pass through (`dir/../file`) is an entry of its own. Throws
    /// `UnreadableInputError` when `main`, a file or `bbl`
    /// cannot be read, so no bundle lacks one.
    public static func bundleEntries(
        root: URL,
        main: URL,
        files: [URL],
        flattened: String?,
        bbl: URL?,
        listings: [URL] = [],
        path: String = "",
        changed: ((TextChanges) -> Void)? = nil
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
        let percentPrints = flattened == nil
            ? mayPrintPercent(inRoot, main: mainStd, printed: printed, verbatimEnvironments: environments, path: path) : nil
        // R19M-06: only `.tex` files actually inlined by `\input`/`\include` are omitted when flattened;
        // recorder-only `.tex` files read by other commands (`\includestandalone`, `\CatchFileDef`, etc.) ship beside `main`.
        let inlinedTeX = flattened != nil ? inlinedTeXURLs(mainStd: mainStd, inRoot: inRoot, verbatimEnvironments: environments) : []
        var changes = TextChanges()
        var map: [String: BundleContent] = [:]
        if let flattened, let rel = relativePath(for: mainStd) {
            map[rel] = .data(Data(stripComments(flattened, verbatimEnvironments: environments, kept: { changes.keptComments += 1 }).utf8))
        }

        for (std, place) in zip(inRoot, places) {
            guard let rel = relativePath(for: place) else { continue }
            // A listing is printed as written, so it is no TeX source here (R11M-06). A flattened
            // paper that prints itself still ships the flattened main: only that one has the chapters.
            let isTeX = std.pathExtension.lowercased() == "tex"
                && (!printed.contains(std) || (flattened != nil && std == mainStd))
            if flattened != nil && isTeX && (std == mainStd || inlinedTeX.contains(std)) {
                // `flatten` left the same text out.
                if let text = try? String(contentsOf: std.resolvingSymlinksInPath(), encoding: .utf8) {
                    _ = readText(of: text, isMain: std == mainStd, verbatimEnvironments: environments, changes: &changes)
                }
                continue
            }
            // A link ships under its own name with its target's bytes.
            let source = std.resolvingSymlinksInPath()
            guard (try? source.resourceValues(forKeys: [.isRegularFileKey]).isRegularFile) == true,
                  FileManager.default.isReadableFile(atPath: source.path) else { throw UnreadableInputError(path: rel) }
            if isTeX {
                guard let raw = try? Data(contentsOf: source) else { throw UnreadableInputError(path: rel) }
                // Text that is not UTF-8 (a Latin-1 chapter), or whose `%` may print, ships unchanged.
                map[rel] = .data(raw)
                var asWritten = String(decoding: raw, as: UTF8.self)
                if let text = String(data: raw, encoding: .utf8) {
                    let isMain = std == mainStd
                    let bytes = Array((isMain ? cuttingAfterEnd(text, verbatimEnvironments: environments, changes: &changes) : text).utf8)
                    let split = percentPrints.map { isMain ? $0 : 0 } ?? bytes.count
                    asWritten = String(decoding: bytes[split...], as: UTF8.self)
                    if split > 0 || bytes.count < text.utf8.count {
                        var stripped = stripComments(
                            emptyingFalseBlocks(
                                in: String(decoding: bytes[..<split], as: UTF8.self), verbatimEnvironments: environments, changes: &changes
                            ),
                            verbatimEnvironments: environments, kept: { changes.keptComments += 1 }
                        )
                        // R19M-42: a comment-only included `.tex` file must not become 0 bytes (TeX reads 0 bytes as `\par`).
                        if !isMain, stripped.isEmpty { stripped = "%\n" }
                        map[rel] = .data(Data((stripped + asWritten).utf8))
                    }
                }
                _ = stripComments(asWritten, verbatimEnvironments: environments, dropped: { changes.keptComments += 1 })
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

        // The names as written: in the texts that ship, and, for those a macro makes, in the last build's
        // recorders when the file ships under its own name.
        // shortcut: a name another folder is searched for (`\graphicspath`, `\import`) needs a recorder.
        var passing: [String] = []
        for (rel, content) in map {
            switch content {
            case let .data(data) where rel.lowercased().hasSuffix(".tex"):
                passing += namesWithParent(in: String(decoding: data, as: UTF8.self), verbatimEnvironments: environments)
            case let .file(url) where recorderSourceExtensions.contains(url.pathExtension.lowercased()) && !printed.contains(url):
                guard let data = try? Data(contentsOf: url) else { continue }
                passing += namesWithParent(in: String(decoding: data, as: UTF8.self), verbatimEnvironments: environments)
            default: continue
            }
        }
        let mainDir = mainStd.deletingLastPathComponent()
        let stem = mainStd.deletingPathExtension().lastPathComponent
        for folder in [mainDir, liveDirectory(main: mainStd, root: rootStd)] {
            let recorder = folder.appendingPathComponent(stem + ".fls")
            guard let data = try? RegularFile.read(recorder, maxBytes: BibliographyProvenance.maxProvenanceBytes) else { continue }
            passing += String(decoding: data, as: UTF8.self).split(whereSeparator: \.isNewline)
                .filter { $0.hasPrefix("INPUT ") && !$0.hasPrefix("INPUT /") && $0.contains("/../") }
                .map { $0.dropFirst(6).split(separator: "/").joined(separator: "/") }
                .filter { relativePath(for: mainDir.appendingPathComponent($0).standardizedFileURL).map { map[$0] != nil } ?? false }
        }
        var emptyFolder: URL?
        for name in Set(passing.flatMap(passedFolders)).sorted(by: >) {
            let folder = mainDir.appendingPathComponent(name).standardizedFileURL
            var isDirectory: ObjCBool = false
            guard let rel = relativePath(for: folder),
                  FileManager.default.fileExists(atPath: folder.path, isDirectory: &isDirectory), isDirectory.boolValue,
                  !leavesRoot(folder, root) else { continue }
            // Another entry holds it, or has its name in another spelling.
            let names = map.keys.map { $0 + "/." }
            guard !names.contains(where: { $0.hasPrefix(rel + "/") }),
                  caseCollidingDirectorySpellings(in: names + [rel + "/."]) == caseCollidingDirectorySpellings(in: names) else { continue }
            let empty = emptyFolder ?? FileManager.default.temporaryDirectory
                .appendingPathComponent("pitex-empty-\(UUID().uuidString)", isDirectory: true)
            if emptyFolder == nil { try FileManager.default.createDirectory(at: empty, withIntermediateDirectories: true) }
            emptyFolder = empty
            map[rel] = .file(empty)
        }

        if let rel = relativePath(for: mainStd), case let .data(data)? = map[rel] {
            changes.keptAfterEnd = holdsTextAfterEnd(String(decoding: data, as: UTF8.self), verbatimEnvironments: environments)
        }
        changed?(changes)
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
        // A paper that prints its own source needs that file as written.
        let printsItself = listings.contains { $0.resolvingSymlinksInPath().standardizedFileURL == main.resolvingSymlinksInPath().standardizedFileURL }
        let flattened = printsItself ? nil : flatten(root: root, main: main, files: files, bbl: bbl, path: path)
        var text = TextChanges()
        let entries = try bundleEntries(
            root: root, main: main, files: files, flattened: flattened, bbl: bbl, listings: listings, path: path, changed: { text = $0 }
        )
        let emptyFolders = entries.compactMap(\.content.emptyFolder)
        defer { if let folder = emptyFolders.first { try? FileManager.default.removeItem(at: folder) } }
        // MS-01: refuse case-colliding directory spellings before staging on APFS.
        let collisions = caseCollidingDirectorySpellings(in: entries.map(\.path))
        if !collisions.isEmpty {
            throw CaseCollisionError(collisions: collisions)
        }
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
            files: entries.count - emptyFolders.count,
            latexpand: flattened != nil,
            missingFigures: missingFigures + leaving.map { String($0.path.dropFirst(rootPrefix.count)) },
            text: text
        )
    }
}
