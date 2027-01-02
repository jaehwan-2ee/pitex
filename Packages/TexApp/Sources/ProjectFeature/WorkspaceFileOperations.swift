import Foundation
import LanguageCore

public enum WorkspacePathRules {
    public static func validateItemName(_ name: String) -> String? {
        let trimmed = name.trimmingCharacters(in: .whitespacesAndNewlines)
        if trimmed.isEmpty { return "Name cannot be empty." }
        if name == "." || name == ".." { return "Name cannot be “.” or “..”." }
        if name.contains("/") || name.contains(":") { return "Name cannot contain “/” or “:”." }
        if name.unicodeScalars.contains(where: { CharacterSet.controlCharacters.contains($0) }) {
            return "Name cannot contain control characters."
        }
        return nil
    }

    public static func parentDirectory(of relativePath: String) -> String {
        guard let slash = relativePath.lastIndex(of: "/") else { return "" }
        return String(relativePath[..<slash])
    }

    public static func lastPathComponent(of relativePath: String) -> String {
        guard let slash = relativePath.lastIndex(of: "/") else { return relativePath }
        return String(relativePath[relativePath.index(after: slash)...])
    }

    /// Name for an image pasted into the editor: the first `pasted-N.png`
    /// not in `existingNames` (compared case-insensitively, as on APFS).
    /// Mirrors Rust `workspace_ops::pasted_image_name`.
    public static func pastedImageName(existingNames: Set<String>) -> String {
        let taken = Set(existingNames.map { $0.lowercased() })
        var index = 1
        while taken.contains("pasted-\(index).png") { index += 1 }
        return "pasted-\(index).png"
    }

    /// Whether TeX reads `name` as written in a command's argument: `%` starts
    /// a comment, `#` is a parameter, a brace ends or opens a group and `\` a
    /// command. `lost` holds what this command cannot read either.
    public static func isTeXArgument(_ name: String, lost: String = "") -> Bool {
        !name.unicodeScalars.contains { "%#{}\\\n\r".unicodeScalars.contains($0) || lost.unicodeScalars.contains($0) }
    }

    public static func join(directory: String, name: String) -> String {
        directory.isEmpty ? name : "\(directory)/\(name)"
    }

    public static func normalizedComponents(_ path: String) -> [String] {
        var out: [String] = []
        for part in path.split(separator: "/") {
            if part == "." { continue }
            if part == ".." {
                if !out.isEmpty { out.removeLast() }
            } else {
                out.append(String(part))
            }
        }
        return out
    }

    public static func relativePath(fromDirectory baseDirectory: String, to targetPath: String) -> String {
        let base = normalizedComponents(baseDirectory)
        let target = normalizedComponents(targetPath)
        var common = 0
        while common < base.count && common < target.count && base[common] == target[common] {
            common += 1
        }
        let ups = Array(repeating: "..", count: base.count - common)
        let remainder = target[common...]
        let combined = ups + remainder
        return combined.isEmpty ? "." : combined.joined(separator: "/")
    }

    public static func canMove(sourcePath: String, intoDirectory targetDirectory: String, isDirectory: Bool) -> Bool {
        guard !sourcePath.isEmpty else { return false }
        if parentDirectory(of: sourcePath) == targetDirectory { return false }
        if isDirectory, targetDirectory == sourcePath || targetDirectory.hasPrefix(sourcePath + "/") {
            return false
        }
        return true
    }

    /// Whether replacing `destinationPath` would take one of `sourcePaths` with it: the
    /// destination is a source, or a folder holding one. Names compare as APFS does by
    /// default: Unicode normalization always folded, case folded when `caseInsensitive`.
    public static func replacingEndangersSource(
        _ destinationPath: String, sourcePaths: [String], caseInsensitive: Bool = true
    ) -> Bool {
        func fold(_ path: String) -> String {
            caseInsensitive ? path.foldedFileName : path.precomposedStringWithCanonicalMapping
        }
        let destination = fold(destinationPath)
        return sourcePaths.map(fold).contains { $0 == destination || $0.hasPrefix(destination + "/") }
    }

    /// Whether `path` names one of `coveredPaths` or lies inside one of them.
    /// Names compare as APFS does: Unicode canonical normalization is folded,
    /// and letter case is folded when `caseInsensitive` is true.
    public static func isPath(
        _ path: String,
        coveredBy coveredPaths: [String],
        caseInsensitive: Bool = false
    ) -> Bool {
        func fold(_ raw: String) -> String {
            let clean = normalizedComponents(raw).joined(separator: "/")
            return caseInsensitive ? clean.foldedFileName : clean.precomposedStringWithCanonicalMapping
        }
        let target = fold(path)
        guard !target.isEmpty else { return false }
        return coveredPaths.contains { raw in
            let prefix = fold(raw)
            guard !prefix.isEmpty else { return false }
            return target == prefix || target.hasPrefix(prefix + "/")
        }
    }

    /// Where `path` is once the item at `oldPath` is at `newPath`, or nil when that move
    /// leaves it alone. Names compare as in `isPath`; what is below the item keeps its spelling.
    public static func movedPath(
        _ path: String, from oldPath: String, to newPath: String, caseInsensitive: Bool = false
    ) -> String? {
        guard isPath(path, coveredBy: [oldPath], caseInsensitive: caseInsensitive) else { return nil }
        let below = normalizedComponents(path).dropFirst(normalizedComponents(oldPath).count)
        return ([newPath] + below).joined(separator: "/")
    }

    public static func topLevelPaths(_ paths: [String]) -> [String] {
        let sorted = Array(Set(paths)).sorted()
        var result: [String] = []
        for path in sorted {
            if result.contains(where: { path.hasPrefix($0 + "/") }) { continue }
            result.append(path)
        }
        return result
    }

    public static func duplicateName(
        for name: String,
        isDirectory: Bool,
        existingNames: Set<String>,
        caseInsensitive: Bool = true
    ) -> String {
        let (stem, ext) = splitName(name, isDirectory: isDirectory)
        let taken = normalizedSet(existingNames, caseInsensitive: caseInsensitive)
        let first = "\(stem) copy\(ext)"
        if !taken.contains(normalize(first, caseInsensitive: caseInsensitive)) {
            return first
        }
        var index = 2
        while true {
            let candidate = "\(stem) copy \(index)\(ext)"
            if !taken.contains(normalize(candidate, caseInsensitive: caseInsensitive)) {
                return candidate
            }
            index += 1
        }
    }

    public static func uniqueConflictName(
        for name: String,
        isDirectory: Bool,
        existingNames: Set<String>,
        caseInsensitive: Bool = true
    ) -> String {
        let (stem, ext) = splitName(name, isDirectory: isDirectory)
        let taken = normalizedSet(existingNames, caseInsensitive: caseInsensitive)
        if !taken.contains(normalize(name, caseInsensitive: caseInsensitive)) {
            return name
        }
        var index = 2
        while true {
            let candidate = "\(stem) \(index)\(ext)"
            if !taken.contains(normalize(candidate, caseInsensitive: caseInsensitive)) {
                return candidate
            }
            index += 1
        }
    }

    public static func splitName(_ name: String, isDirectory: Bool) -> (stem: String, ext: String) {
        guard !isDirectory, let dot = name.lastIndex(of: "."), dot != name.startIndex else {
            return (name, "")
        }
        return (String(name[..<dot]), String(name[dot...]))
    }

    private static func normalize(_ value: String, caseInsensitive: Bool) -> String {
        caseInsensitive ? value.foldedFileName : value
    }

    private static func normalizedSet(_ values: Set<String>, caseInsensitive: Bool) -> Set<String> {
        caseInsensitive ? Set(values.map(\.foldedFileName)) : values
    }
}

public enum WorkspaceDropSnippet {
    private static let figureExtensions: Set<String> = [
        "png", "jpg", "jpeg", "pdf", "eps", "svg", "gif", "tif", "tiff", "bmp", "webp",
    ]
    private static let markdownImageExtensions: Set<String> = [
        "png", "jpg", "jpeg", "svg", "gif", "tif", "tiff", "bmp", "webp",
    ]

    /// The text a drop inserts, and the dropped files left out because TeX
    /// cannot read their names in a command's argument.
    public static func snippet(
        for targetRelativePaths: [String],
        baseDirectory: String,
        activeDocumentRelativePath: String? = nil,
        activeDocumentText: String = "",
        activeDocumentIsMarkdown: Bool = false,
        preferInclude: Bool = false
    ) -> (text: String?, leftOut: [String]) {
        let filtered = targetRelativePaths.filter { $0 != activeDocumentRelativePath }
        let usesBibLaTeX = activeDocumentText.contains("\\addbibresource")
            || activeDocumentText.contains("biblatex")
        var leftOut: [String] = []
        let lines = filtered.compactMap { target -> String? in
            let rel = WorkspacePathRules.relativePath(fromDirectory: baseDirectory, to: target)
            let ext = (target as NSString).pathExtension.lowercased()
            if activeDocumentIsMarkdown {
                let destination = markdownDestination(rel)
                if markdownImageExtensions.contains(ext) {
                    return "![](\(destination))"
                }
                let name = WorkspacePathRules.lastPathComponent(of: target)
                return "[\(name)](\(destination))"
            }
            // BibTeX splits the names at a comma and drops a space.
            guard WorkspacePathRules.isTeXArgument(rel, lost: ext == "bib" && !usesBibLaTeX ? ", " : "") else {
                leftOut.append(target)
                return nil
            }
            if ext == "tex" {
                let stem = stripExtension(rel, expected: "tex")
                return preferInclude ? "\\include{\(stem)}" : "\\input{\(stem)}"
            }
            if ext == "bib" {
                if usesBibLaTeX { return "\\addbibresource{\(rel)}" }
                let stem = stripExtension(rel, expected: "bib")
                return "\\bibliography{\(stem)}"
            }
            if figureExtensions.contains(ext) {
                return "\\includegraphics{\(rel)}"
            }
            return "\\input{\(rel)}"
        }
        // R10M-08: the document's own line break, not LF into a CRLF file.
        return (lines.isEmpty ? nil : lines.joined(separator: TeXSourceScan.lineBreak(in: activeDocumentText)), leftOut)
    }

    /// `path` as a Markdown link destination: a space ends a bare one and a
    /// parenthesis may close it, so such a name goes inside `<…>`, where `<`,
    /// `>` and `\` are escaped. The Rust twin is `markdown_destination`.
    private static func markdownDestination(_ path: String) -> String {
        guard path.contains(where: { $0.isWhitespace || "()<>".contains($0) }) else { return path }
        return "<" + path.map { "<>\\".contains($0) ? "\\\($0)" : String($0) }.joined() + ">"
    }

    private static func stripExtension(_ path: String, expected: String) -> String {
        let suffix = "." + expected
        if path.lowercased().hasSuffix(suffix) {
            return String(path.dropLast(suffix.count))
        }
        return path
    }
}

public struct TeXReferenceEdit: Equatable, Sendable {
    public let utf16Location: Int
    public let utf16Length: Int
    public let oldTarget: String
    public let newTarget: String
    public let line: Int

    public init(utf16Location: Int, utf16Length: Int, oldTarget: String, newTarget: String, line: Int) {
        self.utf16Location = utf16Location
        self.utf16Length = utf16Length
        self.oldTarget = oldTarget
        self.newTarget = newTarget
        self.line = line
    }
}

public struct TeXReferenceFileUpdate: Equatable, Sendable {
    public let fileRelativePath: String
    public let edits: [TeXReferenceEdit]
    public let updatedText: String

    public var replacementCount: Int { edits.count }

    public init(fileRelativePath: String, edits: [TeXReferenceEdit], updatedText: String) {
        self.fileRelativePath = fileRelativePath
        self.edits = edits
        self.updatedText = updatedText
    }
}

public enum TeXReferenceUpdater {
    private enum CommandKind: Equatable {
        case texInclude
        /// `\subfile{folder/name}` reads `\subimport{folder/}{name}`.
        case subfile
        /// Plain TeX's `\input name`, read beside the main source even in an `\import`ed file.
        case plainInput
        case texIncludeList
        case graphics
        case graphicsPath
        case bibliographyList
        case bibResource
        case directFile
        /// A pgfplots table, read beside the main source even in an `\import`ed file.
        case tableFile
        /// A direct file whose name ends at a space: fancyvrb, csvsimple and `\addplot file`.
        case unspacedFile
        /// csvsimple's ready-made tables, which read the name as a pgfkeys value.
        case csvTable
        case pdfInclude
        case importPair(isRelative: Bool)
        /// `\inputminted[…]{language}{file}`: a direct file in the second group.
        case mintedFile
        case svg
        /// `\usepackage` names `.sty` files; a comma list.
        case package
        case documentClass
        case bibliographyStyle
        /// `\addplot3+[…] table[…] {data.dat}`: the word after the options says what is read.
        case plot
        /// Key-value argument where `key=<path>` names a direct file (`\tcbinputlisting`, `\csvloop`).
        case keyValueFile(key: String, csv: Bool)

        /// What the command cannot read in a name on top of `isTeXArgument`'s:
        /// a comma splits a list (and ends a pgfkeys value), and BibTeX and `\usepackage` drop a space.
        var lost: String {
            switch self {
            case .bibliographyList, .package: ", "
            case .texIncludeList, .pdfInclude: ","
            case .csvTable: " ,="
            case .keyValueFile(_, let csv): csv ? " ,=" : ","
            case .bibliographyStyle, .unspacedFile: " "
            default: ""
            }
        }

        /// Whether LaTeX looks in an `\import`'s folder first. The others open the name as written.
        var followsImport: Bool {
            switch self {
            case .texInclude, .graphics, .directFile, .pdfInclude: true
            default: false
            }
        }
    }

    /// The Rust twin is `workspace_ops::file_command`: keep the two lists equal.
    private static let commands: [String: CommandKind] = [
        "input": .texInclude,
        "include": .texInclude,
        "includeonly": .texIncludeList,
        "subfile": .subfile,
        "subfileinclude": .subfile,
        "includegraphics": .graphics,
        "graphicspath": .graphicsPath,
        "bibliography": .bibliographyList,
        "addbibresource": .bibResource,
        "lstinputlisting": .directFile,
        "verbatiminput": .directFile,
        "VerbatimInput": .unspacedFile,
        "BVerbatimInput": .unspacedFile,
        "LVerbatimInput": .unspacedFile,
        "includepdf": .pdfInclude,
        "import": .importPair(isRelative: false),
        "includefrom": .importPair(isRelative: false),
        "inputfrom": .importPair(isRelative: false),
        "subimport": .importPair(isRelative: true),
        "subincludefrom": .importPair(isRelative: true),
        "subinputfrom": .importPair(isRelative: true),
        "inputminted": .mintedFile,
        "DTLloaddb": .mintedFile,
        "includesvg": .svg,
        "includestandalone": .texInclude,
        "InputIfFileExists": .texInclude,
        "IfFileExists": .texInclude,
        "loadglsentries": .texInclude,
        "externaldocument": .texInclude,
        "usepackage": .package,
        "RequirePackage": .package,
        "RequirePackageWithOptions": .package,
        "documentclass": .documentClass,
        "LoadClass": .documentClass,
        "LoadClassWithOptions": .documentClass,
        "bibliographystyle": .bibliographyStyle,
        "addplot": .plot,
        "pgfplotstableread": .tableFile,
        "pgfplotstabletypeset": .tableFile,
        "csvreader": .unspacedFile,
        "csvautotabular": .csvTable,
        "csvautolongtable": .csvTable,
        "csvautobooktabular": .csvTable,
        "csvautobooklongtable": .csvTable,
        "csvautotabularray": .csvTable,
        "csvautolongtabularray": .csvTable,
        "tcbinputlisting": .keyValueFile(key: "listing file", csv: false),
        "csvloop": .keyValueFile(key: "file", csv: true),
    ]
    private static let plotSources: [String: CommandKind] = [
        "table": .tableFile, "file": .unspacedFile, "graphics": .graphics,
    ]

    /// Other commands that read a file and may leave out its extension: `stillNaming` lists them, no edit changes them.
    private static let listedCommands: Set<String> = [
        "plotone", "plottwo", "plotfiddle", "epsfbox", "epsffile", "epsfig", "psfig", "pgfimage", "pgfdeclareimage",
    ]

    /// Commands that print or log their argument, with every `\text…`: a file's name there is only a word.
    private static let printingCommands: Set<String> = ["emph", "url", "nolinkurl", "path", "index", "ProvidesFile", "ProvidesExplFile"]

    private static let verbatimEnvironments: Set<String> = TeXSourceScan.verbatimEnvironments

    private static let graphicspathRegex = try? NSRegularExpression(
        pattern: #"\\graphicspath\s*\{((?:\s*\{[^}]*\}\s*)*)\}"#
    )
    private static let bracedPathRegex = try? NSRegularExpression(pattern: #"\{([^}]+)\}"#)
    private static let readsFileRegex = try? NSRegularExpression(
        pattern: #"\\(?:input|include|subfile|(?:sub)?(?:import|includefrom|inputfrom)|documentclass|usepackage|RequirePackage(?:WithOptions)?|LoadClass(?:WithOptions)?)\b"#
    )
    private static let groupRegex = try? NSRegularExpression(
        pattern: #"\\(begin(?:group)?|bgroup)(?![a-zA-Z])|\\(end(?:group)?|egroup)(?![a-zA-Z])|\\.|(\{)|(\})"#
    )

    private struct Paper {
        let root: String?
        /// The list when this paper reads the file. Nil when another input may have changed it.
        let inherited: [String]?
        /// The `\import`s in effect, the innermost first: LaTeX looks in each folder before the main's.
        var imports: [Imported] = []
        /// The subfiles package makes `\graphicspath` start at the innermost import folder.
        var graphicsFollowImport = false
    }

    /// An `\import` in effect: the folder a file's own names are read from before the main's,
    /// and the file it names there.
    private struct Imported: Hashable {
        let folder: String
        let file: String
        /// False once a `\graphicspath` below the `\import` replaced the folder for figures.
        var figures = true
        /// Read by `\subfile`, which names no folder of its own: it is always the file's.
        var isSubfile = false
    }

    /// An `\import` or `\subfile` whose path holds a macro or `#1`, and a file it may read.
    private struct UnresolvedImport {
        let source: String
        let root: String?
        let target: String
    }

    /// A `.tex` input as `computeOwningRoots` follows it; `target` includes an `\import`'s folder.
    private struct Input {
        enum Command: Equatable { case input, plainInput, subfile, importPair(isRelative: Bool, folder: String) }
        let offset: Int
        let command: Command
        let target: String
        /// The target holds a macro or a parameter.
        var isUnresolved: Bool { target.contains { "#\\".contains($0) } }
    }

    /// Where one paper looks for a file's own names, before the first move and after each.
    private struct Reader: Hashable {
        let root: String?
        let inherited: [String]?
        let mainDirs: [String]
        let importFolders: [[String]]
        /// Those of them that `\includegraphics` looks in.
        let figureFolders: [[String]]
        /// The subfiles package reads `\bibliography`'s names, and `\graphicspath` too when it
        /// was loaded after graphicx, from the innermost import folder.
        let bibliographyFollowsImport: Bool
        let graphicsFollowImport: Bool
        /// None of its folders moves, or is one that a folder moves onto.
        let staysPut: Bool
    }

    private struct FigureLookup: Hashable {
        let step: Int
        let exact: Bool
        let own: String?
        let imported: [String]
        let hasImport: Bool
        let lists: [[String]]
    }

    private struct FigurePaths {
        let source: String
        let lists: [[String]]
        private let transitions: [(offset: Int, state: SubmissionBundle.GraphicsPathInForce)]

        init(_ text: String) {
            let cleanSource = TeXReferenceUpdater.blankingNonCode(text)
            enum Event { case list([String]), readsFile, open, close }
            let ns = cleanSource as NSString
            let full = NSRange(location: 0, length: ns.length)
            func matches(_ regex: NSRegularExpression?, in range: NSRange = full) -> [NSTextCheckingResult] {
                regex?.matches(in: cleanSource, range: range) ?? []
            }
            func group(_ match: NSTextCheckingResult) -> String {
                let raw = ns.substring(with: match.range(at: 1)).trimmingCharacters(in: .whitespacesAndNewlines)
                return TeXReferenceUpdater.decodeTeXUnderscores(raw)?.decoded ?? raw
            }
            let parsedLists = matches(TeXReferenceUpdater.graphicspathRegex).map {
                (match: $0, paths: matches(TeXReferenceUpdater.bracedPathRegex, in: $0.range(at: 1)).map(group))
            }
            let groups: [(Int, Event)] = matches(TeXReferenceUpdater.groupRegex).compactMap { match in
                if match.range(at: 1).location != NSNotFound || match.range(at: 3).location != NSNotFound {
                    return (match.range.location, .open)
                }
                if match.range(at: 2).location != NSNotFound || match.range(at: 4).location != NSNotFound {
                    return (match.range.location, .close)
                }
                return nil
            }
            let events = parsedLists.map { ($0.match.range.location, Event.list($0.paths)) }
                + matches(TeXReferenceUpdater.readsFileRegex).map { ($0.range.location, Event.readsFile) }
                + groups
            var inForce = SubmissionBundle.GraphicsPathInForce.inherited
            var outer: [SubmissionBundle.GraphicsPathInForce] = []
            var transitions: [(offset: Int, state: SubmissionBundle.GraphicsPathInForce)] = []
            for (offset, event) in events.sorted(by: { $0.0 < $1.0 }) {
                switch event {
                case let .list(paths):
                    inForce = .declared(paths)
                    transitions.append((offset, inForce))
                case .readsFile:
                    inForce = .unknown
                    transitions.append((offset, inForce))
                case .open:
                    outer.append(inForce)
                case .close:
                    inForce = outer.popLast() ?? .unknown
                    transitions.append((offset, inForce))
                }
            }
            self.source = cleanSource
            self.lists = parsedLists.map(\.paths)
            self.transitions = transitions
        }

        /// The `\graphicspath` state in force just before `utf16Offset`.
        func state(at utf16Offset: Int) -> SubmissionBundle.GraphicsPathInForce {
            var low = 0
            var high = transitions.count
            while low < high {
                let mid = low + (high - low) / 2
                if transitions[mid].offset < utf16Offset {
                    low = mid + 1
                } else {
                    high = mid
                }
            }
            return low > 0 ? transitions[low - 1].state : .inherited
        }
    }

    /// Returns `text` with `%` comments, inline literal arguments, and verbatim
    /// environments (built-in and declared) blanked to spaces while preserving
    /// line breaks and exact UTF-16 offsets.
    private static func blankingNonCode(_ text: String) -> String {
        var units = Array(text.utf16)
        var declaredVerbatim: Set<String> = []
        var i = 0

        func blank(_ range: Range<Int>) {
            for k in range where units[k] != 10 && units[k] != 13 {
                units[k] = 32
            }
        }

        while i < units.count {
            let u = units[i]
            if u == 37 { // %
                let end = TeXSourceScan.contentEnd(units, from: i)
                blank(i..<end)
                i = end + TeXSourceScan.lineBreakLength(units, at: end)
                continue
            }
            guard u == 92 else { // \
                i += 1
                continue
            }
            let cmdStart = i + 1
            guard cmdStart < units.count else { break }
            if !isLetter(units[cmdStart]) {
                i = TeXSourceScan.lineBreakLength(units, at: cmdStart) == 0 ? cmdStart + 1 : cmdStart
                continue
            }
            var cmdEnd = cmdStart
            while cmdEnd < units.count, isLetter(units[cmdEnd]) { cmdEnd += 1 }
            if let litEnd = TeXSourceScan.literalEnd(units, name: cmdStart..<cmdEnd) {
                blank(cmdEnd..<litEnd)
                i = litEnd
                continue
            }
            declaredVerbatim.formUnion(TeXSourceScan.verbatimDeclaration(units, name: cmdStart..<cmdEnd))
            if cmdEnd - cmdStart == 5 && units[cmdStart..<cmdEnd].elementsEqual([98, 101, 103, 105, 110]) { // begin
                var cursor = cmdEnd
                while cursor < units.count {
                    let c = units[cursor]
                    if c == 32 || c == 9 || c == 10 || c == 13 {
                        cursor += 1
                    } else if c == 37 {
                        let end = TeXSourceScan.contentEnd(units, from: cursor)
                        blank(cursor..<end)
                        cursor = end + TeXSourceScan.lineBreakLength(units, at: end)
                    } else {
                        break
                    }
                }
                if cursor < units.count, units[cursor] == 123 { // {
                    let envStart = cursor + 1
                    var envEnd = envStart
                    while envEnd < units.count, units[envEnd] != 125, units[envEnd] != 123 { envEnd += 1 }
                    if envEnd < units.count, units[envEnd] == 125 {
                        let env = String(decoding: units[envStart..<envEnd], as: UTF16.self)
                            .trimmingCharacters(in: .whitespacesAndNewlines)
                        if verbatimEnvironments.contains(env) || declaredVerbatim.contains(env) {
                            let blockEnd = TeXSourceScan.verbatimEnd(units, name: env, from: envEnd + 1)?.upperBound ?? units.count
                            blank(i..<blockEnd)
                            i = blockEnd
                            continue
                        }
                    }
                }
            }
            i = cmdEnd
        }
        return String(decoding: units, as: UTF16.self)
    }

    /// The reference edits for `moves`, applied in order: each file is
    /// scanned once and each reference followed through every move.
    /// `existingPaths` lists the project's files before the first move. A
    /// reference is changed only when every file a build could read for it,
    /// in the compiler's lookup order from the owning document's folder,
    /// is one being moved (or the build root itself moved), and the new text
    /// reads the same moved files afterwards. `unwritable` lists the files,
    /// by their paths after the moves, with a reference left at the old name
    /// because TeX cannot read the new one there. `ambiguous` and `unresolved`
    /// list those whose papers, or an import with a macro in its path, may need
    /// other names. `caseInsensitive` says that the volume finds `figs/plot.pdf`
    /// by `Figs/Plot.pdf`. `stillNaming` lists the lines of `files` and `otherTexts`
    /// (read for this list alone) with an old name no edit changes: one an unknown
    /// command reads, or one made with a macro.
    public static func planUpdates(
        files: [String: String],
        moves: [(oldPath: String, newPath: String, isDirectory: Bool)],
        existingPaths: Set<String>,
        buildRootDirectory: String,
        buildSourcePath: String? = nil,
        caseInsensitive: Bool = false,
        otherTexts: [String: String] = [:]
    ) -> (
        updates: [TeXReferenceFileUpdate], unwritable: [String], ambiguous: [String], unresolved: [String], outsideIncludes: [String],
        stillNaming: [(file: String, lines: [Int])]
    ) {
        let moves = moves.filter { $0.oldPath != $0.newPath }
        guard !moves.isEmpty else { return ([], [], [], [], [], []) }
        var existing = existingPaths
        for (step, move) in moves.enumerated() where !move.isDirectory {
            if let original = originalPath(of: move.oldPath, before: step, moves: moves, folding: false) { existing.insert(original) }
        }
        /// Each project file's own spelling by its folded one, on a volume that folds case.
        let spellings = caseInsensitive
            ? Dictionary((Array(existing) + files.keys).map { ($0.lowercased(), $0) }, uniquingKeysWith: { first, _ in first })
            : [:]
        var foundUnwritable = false
        let hasGraphicsPaths = files.values.contains { $0.contains("\\graphicspath") }
        let graphics = hasGraphicsPaths ? files.mapValues(FigurePaths.init) : [:]
        let (ownerMap, guessedMap, unresolvedImports, tracedFiles, stripped) = computeOwningRoots(
            files: files,
            graphics: graphics,
            existing: existing,
            spellings: spellings,
            defaultBuildRoot: buildRootDirectory,
            buildSourcePath: buildSourcePath
        )
        var lists: [String?: [[String]]] = [:]
        for (file, paths) in graphics where !paths.lists.isEmpty {
            for owner in (ownerMap[file] ?? []) + (guessedMap[file] ?? []) {
                let rootDir = owner.root.map(WorkspacePathRules.parentDirectory) ?? buildRootDirectory
                for list in paths.lists.map({ rootedGraphicsPath($0, in: owner, rootDir: rootDir) })
                where !lists[owner.root, default: [[]]].contains(list) {
                    lists[owner.root, default: [[]]].append(list)
                }
            }
        }

        func folded(_ path: String) -> String { caseInsensitive ? path.lowercased() : path }
        /// The project file `path` names once the first `step` moves are done, spelled
        /// as it is on disk; with `exact`, only when `path` is spelled that way.
        func file(at path: String, before step: Int, exact: Bool = false) -> String? {
            guard caseInsensitive, !exact else {
                let original = originalPath(of: path, before: step, moves: moves, folding: false)
                return original.map(existing.contains) == true ? path : nil
            }
            guard let original = originalPath(of: path, before: step, moves: moves, folding: true),
                  let spelled = spellings[original.lowercased()], existing.contains(spelled) else { return nil }
            return moves[..<step].reduce(spelled) { moved($0, by: $1, folding: false) ?? $0 }
        }
        /// Each path a file has before, between or after the moves, whole and without its
        /// extensions, to skip the folders that hold no figure of a name.
        var figureStems: Set<String> = []
        for path in existing {
            var stages = [path]
            for move in moves {
                if let next = moved(stages[stages.count - 1], by: move, folding: caseInsensitive) { stages.append(next) }
            }
            for var stem in stages {
                figureStems.insert(folded(stem))
                while let dot = stem.lastIndex(of: "."), !stem[dot...].contains("/") {
                    stem = String(stem[..<dot])
                    figureStems.insert(folded(stem))
                }
            }
        }
        let movedNames = moves.flatMap { move in
            [move.oldPath, move.newPath].map { (name: folded(WorkspacePathRules.lastPathComponent(of: $0)), isDirectory: move.isDirectory) }
        }
        /// Basenames (with and without `.tex`) of files in `existing` affected by `moves`,
        /// used to warn when an unresolved include (e.g. via `\input@path`) shares a name.
        var movedFileBasenames: Set<String> = []
        /// The files that move, by their name and by their name without its extension.
        var movedFiles: [String: [(old: String, new: String)]] = [:]
        for path in existing {
            let finalPath = moves.reduce(path) { moved($0, by: $1, folding: caseInsensitive) ?? $0 }
            if finalPath != path {
                let base = folded(WorkspacePathRules.lastPathComponent(of: path))
                movedFileBasenames.insert(base)
                if base.hasSuffix(".tex") { movedFileBasenames.insert(String(base.dropLast(4))) }
                for name in Set([base, (base as NSString).deletingPathExtension]) { movedFiles[name, default: []].append((path, finalPath)) }
            }
        }
        /// Directories that exist on disk before each step (derived from `existing` + `moves`),
        /// so `..` traversal through a non-existent `\graphicspath` directory is rejected as TeX does.
        /// Moving a file out of a directory leaves the directory itself on disk; only a directory move
        /// relocates the directory.
        var initialDirs: Set<String> = [""]
        for orig in existing {
            var d = WorkspacePathRules.parentDirectory(of: orig)
            while !d.isEmpty {
                if !initialDirs.insert(folded(d)).inserted { break }
                d = WorkspacePathRules.parentDirectory(of: d)
            }
        }
        var dirsByStep: [Set<String>] = [initialDirs]
        var curDirs = initialDirs
        for move in moves {
            var nextDirs: Set<String> = [""]
            for d in curDirs where !d.isEmpty {
                if move.isDirectory, let movedDir = moved(d, by: move, folding: caseInsensitive) {
                    nextDirs.insert(folded(movedDir))
                } else {
                    nextDirs.insert(d)
                }
            }
            var destParent = WorkspacePathRules.parentDirectory(of: move.newPath)
            while !destParent.isEmpty {
                if !nextDirs.insert(folded(destParent)).inserted { break }
                destParent = WorkspacePathRules.parentDirectory(of: destParent)
            }
            if move.isDirectory {
                nextDirs.insert(folded(move.newPath))
            }
            curDirs = nextDirs
            dirsByStep.append(curDirs)
        }
        /// Whether a move can change what `target` reads from folders that stay where they are:
        /// it names the moved file, or goes through the moved folder.
        func concernsMoves(_ target: String) -> Bool {
            let parts = folded(target).split(separator: "/").map { $0.trimmingCharacters(in: .whitespaces) }
            guard let last = parts.last else { return false }
            return movedNames.contains { $0.isDirectory ? parts.contains($0.name) : $0.name.hasPrefix(last) }
        }
        func baseDirsThroughMoves(rootFile: String?, rootDir: String) -> [String] {
            var dirs: [String] = []
            dirs.reserveCapacity(moves.count + 1)
            if var file = rootFile, !file.isEmpty {
                dirs.append(WorkspacePathRules.parentDirectory(of: file))
                for move in moves {
                    file = moved(file, by: move, folding: false) ?? file
                    dirs.append(WorkspacePathRules.parentDirectory(of: file))
                }
            } else {
                var dir = rootDir
                dirs.append(dir)
                for move in moves {
                    if !dir.isEmpty {
                        dir = moved(dir, by: move, folding: false) ?? dir
                    }
                    dirs.append(dir)
                }
            }
            return dirs
        }
        /// An `\import`'s folder after each move, as `rewriteImport` writes it: it stays while
        /// the imported file is below it and follows a file that leaves.
        func importFolders(_ imported: Imported) -> [String] {
            var (folder, file) = (imported.folder, imported.file)
            return [folder] + moves.map { move in
                file = moved(file, by: move, folding: caseInsensitive) ?? file
                if imported.isSubfile { return WorkspacePathRules.parentDirectory(of: file) }
                folder = moved(folder, by: move, folding: caseInsensitive) ?? folder
                return folder.isEmpty || folded(file).hasPrefix(folded(folder + "/")) ? folder : WorkspacePathRules.parentDirectory(of: file)
            }
        }
        /// What a figure's name can read, known by the paths it stands for: a file that many
        /// chapters read is asked about from each of their folders.
        var figureLookups: [FigureLookup: [String]] = [:]
        func lookup(_ target: String, _ kind: CommandKind, before step: Int, baseDir: String, exact: Bool, graphicsPaths: [[String]], folders: [String] = []) -> [String] {
            let onDisk = { file(at: $0, before: step, exact: exact) }
            func first(_ names: [String]) -> [String] {
                names.lazy.compactMap { resolve($0, relativeTo: baseDir) }.compactMap(onDisk).first.map { [$0] } ?? []
            }
            switch kind {
            case .texInclude, .subfile, .plainInput, .texIncludeList:
                return TeXLookupOrder.inputCandidates(target, mainDirectory: baseDir).lazy.compactMap(onDisk).first.map { [$0] } ?? []
            case .bibliographyList, .bibResource:
                return first(kind == .bibResource || target.hasSuffix(".bib") ? [target] : [target + ".bib", target])
            case .graphics:
                func stem(_ name: String, _ directory: String) -> String? {
                    resolve(name, relativeTo: directory).flatMap { figureStems.contains(folded($0)) ? $0 : nil }
                }
                let hasDotDot = target.hasPrefix("..") || target.contains("/..")
                let validDirs = dirsByStep[step]
                func dirExists(_ entry: String) -> Bool {
                    guard hasDotDot, !entry.isEmpty else { return true }
                    let trimmed = entry.hasSuffix("/") ? String(entry.dropLast()) : entry
                    guard let resolved = resolve(trimmed, relativeTo: baseDir) else { return false }
                    return validDirs.contains(folded(resolved))
                }
                let own = stem(target, baseDir)
                let imported = folders.compactMap { folder in stem(target, folder).map { (folder: folder, stem: $0) } }
                let lists = graphicsPaths.map { list in
                    list.compactMap { entry -> (entry: String, stem: String)? in
                        guard dirExists(entry), let s = stem(entry + target, baseDir) else { return nil }
                        return (entry: entry, stem: s)
                    }
                }
                guard own != nil || !imported.isEmpty || lists.contains(where: { !$0.isEmpty }) else { return [] }
                let importedListStems = folders.flatMap { folder in
                    graphicsPaths.flatMap { list in list.compactMap { entry in stem(entry + target, folder) } }
                }
                let key = FigureLookup(step: step, exact: exact, own: own, imported: imported.map(\.stem) + importedListStems, hasImport: !folders.isEmpty, lists: lists.map { $0.map(\.stem) })
                if let known = figureLookups[key] { return known }
                let searchPrefixes = folders.map { folder -> String in
                    if folder == baseDir { return "" }
                    let rel = WorkspacePathRules.relativePath(fromDirectory: baseDir, to: folder)
                    return rel == "." ? "" : rel + "/"
                }
                // Once `graphics.sty` resolves a figure via `\graphicspath` (relative to
                // `baseDir`), `pdftex.def` calls `\IfFileExists` which `import.sty`
                // redirects through `\input@path` (the active import folder(s)) first.
                let rawFound = SubmissionBundle.graphicFiles(
                    target, mainDirectory: baseDir, graphicsPaths: lists.map { $0.map(\.entry) },
                    searchPrefixes: searchPrefixes,
                    exists: { onDisk($0) != nil }
                ).compactMap(onDisk)
                let found: [String] = rawFound.map { matched in
                    guard !folders.isEmpty else { return matched }
                    let relToMain = baseDir.isEmpty ? matched : WorkspacePathRules.relativePath(fromDirectory: baseDir, to: matched)
                    guard !relToMain.hasPrefix(".."),
                          !searchPrefixes.contains(where: { !$0.isEmpty && relToMain.hasPrefix($0) }) else {
                        return matched
                    }
                    for folder in folders {
                        if let redirected = resolve(relToMain, relativeTo: folder).flatMap(onDisk) {
                            return redirected
                        }
                    }
                    return matched
                }
                figureLookups[key] = found
                return found
            case .directFile, .tableFile, .unspacedFile, .csvTable, .mintedFile, .keyValueFile:
                return first([target])
            case .package:
                return first([target + ".sty"])
            case .documentClass:
                return first([target + ".cls"])
            case .bibliographyStyle:
                return first([target + ".bst"])
            case .pdfInclude, .svg:
                let ext = kind == .svg ? ".svg" : ".pdf"
                return first(target.lowercased().hasSuffix(ext) ? [target] : [target + ext, target])
            case .graphicsPath, .importPair, .plot:
                return []
            }
        }
        func reads(_ target: String, _ kind: CommandKind, before step: Int, baseDir: String, exact: Bool = false, paths: [[String]]) -> [String] {
            let found = lookup(target, kind, before: step, baseDir: baseDir, exact: exact, graphicsPaths: paths)
            guard found.isEmpty else { return found }
            // The inventory leaves out files the sidebar does not list (.pgf, .pdf_tex,
            // hidden, past the scan caps). Inside a moved folder such a file is read
            // by the name as written, as a moved file is.
            guard let direct = resolve(target, relativeTo: baseDir),
                  let original = originalPath(of: direct, before: step, moves: moves, folding: caseInsensitive && !exact),
                  moves.contains(where: { $0.isDirectory && folded(original).hasPrefix(folded($0.oldPath + "/")) }) else { return [] }
            return [direct]
        }
        var foundUnresolvedInclude = false
        func rewrite(_ target: String, _ kind: CommandKind, baseDirs: [String], paths: [[String]] = [[]], graphicsBaseDirs: [String]? = nil) -> String? {
            // Table data written in place holds line breaks; it names no file.
            guard !target.isEmpty, !target.hasPrefix("/"), !target.contains(where: \.isNewline) else { return nil }
            var current = target
            var direct = resolve(current, relativeTo: baseDirs[0])
            if direct == nil, kind != .graphics { return nil }
            if [.texInclude, .plainInput, .subfile, .texIncludeList].contains(kind),
               reads(target, kind, before: 0, baseDir: baseDirs[0], paths: paths).isEmpty,
               movedFileBasenames.contains(folded(WorkspacePathRules.lastPathComponent(of: target))) {
                foundUnresolvedInclude = true
                return nil
            }
            var finalAfter: [String]?
            for (step, move) in moves.enumerated() {
                let baseBefore = baseDirs[step]
                let baseAfter = baseDirs[step + 1]
                let baseChanged = baseBefore != baseAfter
                if !baseChanged {
                    // Only the name as written, or it plus the extension TeX adds, can be rewritten,
                    // or a figure's name under a `\graphicspath` folder: the moved file's own, or one through the moved folder.
                    let old = folded(move.oldPath)
                    let matchesDirect = direct.map { name -> Bool in
                        let fn = folded(name)
                        return move.isDirectory ? fn.hasPrefix(old + "/") : old == fn || old.hasPrefix(fn + ".")
                    } ?? false
                    if !matchesDirect {
                        guard kind == .graphics else { continue }
                        let (own, figure) = (WorkspacePathRules.lastPathComponent(of: old), "/" + folded(current))
                        guard move.isDirectory ? figure.contains("/" + own + "/")
                                  : own.hasPrefix(WorkspacePathRules.lastPathComponent(of: figure)) else { continue }
                    }
                }
                let before = reads(current, kind, before: step, baseDir: baseBefore, paths: paths)
                guard !before.isEmpty else { continue }
                let after: [String]
                if baseChanged {
                    after = before.map { moved($0, by: move, folding: caseInsensitive) ?? $0 }
                } else {
                    let mapped = before.compactMap { moved($0, by: move, folding: caseInsensitive) }
                    guard mapped.count == before.count else { continue }
                    after = mapped
                }
                guard let file = before.first else { continue }
                var choices: [String] = []
                if let d = direct, folded(file) == folded(d) {
                    choices = [after[0]]
                } else if let d = direct, folded(file).hasPrefix(folded(d)), case let added = String(file.dropFirst(d.count)), added.hasPrefix(".") {
                    // TeX added `added` to the name as written; keep it implied when the new name has it too.
                    if after[0].lowercased().hasSuffix(added.lowercased()) { choices.append(String(after[0].dropLast(added.count))) }
                    choices.append(after[0])
                } else if baseChanged {
                    continue
                }
                let dotSlash = current.hasPrefix("./")
                var names = choices.map { formatReplacement($0, relativeTo: baseAfter, dotSlash: dotSlash) }
                if choices.isEmpty, kind == .graphics {
                    var needle = current
                    while needle.hasPrefix("./") { needle.removeFirst(2) }
                    if !needle.isEmpty {
                        let match: (folder: String, added: Substring)?
                        if let found = file.range(of: "/" + needle, options: caseInsensitive ? [.backwards, .caseInsensitive] : .backwards) {
                            match = (String(file[..<found.lowerBound]), file[found.upperBound...])
                        } else if folded(file).hasPrefix(folded(needle)) {
                            match = ("", file.dropFirst(needle.count))
                        } else {
                            match = nil
                        }
                        if let match,
                           match.added.isEmpty || (match.added.hasPrefix(".") && !match.added.contains("/")),
                           match.folder.isEmpty || moved(match.folder, by: move, folding: caseInsensitive) == nil {
                            // Found through a `\graphicspath` folder: the new name from that folder, which is right
                            // for every document with the entry. It may leave the folder (`../img/plot`, R12M-27).
                            // shortcut: TeX then goes through the folder, and git keeps no empty one; name the file
                            // from the main document's folder if the last figure leaves.
                            let renamed = formatReplacement(after[0], relativeTo: match.folder, dotSlash: dotSlash)
                            if !match.added.isEmpty, renamed.lowercased().hasSuffix(match.added.lowercased()) {
                                names.append(String(renamed.dropLast(match.added.count)))
                            }
                            names.append(renamed)
                        }
                    }
                }
                if let next = names.first(where: { reads($0, kind, before: step + 1, baseDir: baseAfter, paths: paths) == after }) {
                    current = next
                    direct = resolve(next, relativeTo: baseAfter) ?? after[0]
                    finalAfter = after
                }
            }
            if kind == .graphics {
                let gpBaseDirs = graphicsBaseDirs ?? baseDirs
                let pathsAfter: [[String]] = paths.map { list in
                    list.map { rewriteDirectory($0, baseDirs: gpBaseDirs) ?? $0 }
                }
                let exact = caseInsensitive && !lookup(target, kind, before: 0, baseDir: baseDirs[0], exact: true, graphicsPaths: paths).isEmpty
                var perListExpected: [(listIndex: Int, expected: [String])] = []
                for i in paths.indices {
                    let b = reads(target, kind, before: 0, baseDir: baseDirs[0], paths: [paths[i]])
                    if !b.isEmpty {
                        let exp = b.map { moves.reduce($0) { moved($0, by: $1, folding: caseInsensitive) ?? $0 } }
                        perListExpected.append((i, exp))
                    }
                }
                func preservesAll(_ candidate: String) -> Bool {
                    perListExpected.allSatisfy { pair in
                        reads(candidate, kind, before: moves.count, baseDir: baseDirs[moves.count], exact: exact, paths: [pathsAfter[pair.listIndex]]) == pair.expected
                    }
                }
                if !perListExpected.isEmpty {
                    let lostChars = target.contains(" ") ? kind.lost.filter { $0 != " " } : kind.lost
                    if current != target && preservesAll(target) {
                        return nil
                    }
                    if !preservesAll(current) || (current != target && !isTeXArgument(current, lost: lostChars)) {
                        // Try direct path from the post-move main directory (with and without implied extension).
                        let expFile = perListExpected[0].expected[0]
                        let dotSlash = target.hasPrefix("./")
                        let fullRel = formatReplacement(expFile, relativeTo: baseDirs[moves.count], dotSlash: dotSlash)
                        var candidates: [String] = []
                        if let dot = fullRel.lastIndex(of: "."), !fullRel[dot...].contains("/") {
                            let withoutExt = String(fullRel[..<dot])
                            if !target.lowercased().hasSuffix(fullRel[dot...].lowercased()) {
                                candidates.append(withoutExt)
                            }
                        }
                        candidates.append(fullRel)
                        if let best = candidates.first(where: { preservesAll($0) && WorkspacePathRules.isTeXArgument($0, lost: lostChars) }) {
                            current = best
                        } else {
                            foundUnwritable = true
                            return nil
                        }
                    }
                    guard current != target else { return nil }
                    guard isTeXArgument(current, lost: lostChars) else { return nil }
                    return current
                }
            }
            guard current != target else { return nil }
            // A reference spelled as on disk stays so after a case-only rename.
            let exact = caseInsensitive && !lookup(target, kind, before: 0, baseDir: baseDirs[0], exact: true, graphicsPaths: paths).isEmpty
            if let finalAfter, reads(target, kind, before: moves.count, baseDir: baseDirs[moves.count], exact: exact, paths: paths) == finalAfter {
                return nil
            }
            // A space in the old name was read: biblatex's `\bibliography` keeps one.
            guard isTeXArgument(current, lost: target.contains(" ") ? kind.lost.filter { $0 != " " } : kind.lost) else { return nil }
            return current
        }
        /// `WorkspacePathRules.isTeXArgument`, noting a name that TeX cannot read.
        func isTeXArgument(_ name: String, lost: String = "") -> Bool {
            let readable = WorkspacePathRules.isTeXArgument(name, lost: lost)
            if !readable { foundUnwritable = true }
            return readable
        }
        func rewriteDirectory(_ entry: String, baseDirs: [String]) -> String? {
            guard !entry.isEmpty, !entry.hasPrefix("/") else { return nil }
            let hadSlash = entry.hasSuffix("/")
            let dotSlash = entry.hasPrefix("./")
            let trimmed = hadSlash ? String(entry.dropLast()) : entry
            guard var dir = resolve(trimmed, relativeTo: baseDirs[0]) else { return nil }
            var changed = false
            for (step, move) in moves.enumerated() {
                if let nextDir = moved(dir, by: move, folding: caseInsensitive) {
                    dir = nextDir
                    changed = true
                } else if baseDirs[step] != baseDirs[step + 1] {
                    changed = true
                }
            }
            guard changed else { return nil }
            var formatted = formatReplacement(dir, relativeTo: baseDirs[moves.count], dotSlash: dotSlash)
            if formatted == "." {
                formatted = dotSlash ? "./" : ""
            } else if hadSlash && !formatted.hasSuffix("/") {
                formatted += "/"
            }
            guard formatted != entry, isTeXArgument(formatted) else { return nil }
            return formatted
        }
        func rewriteImport(dirEntry: String, fileEntry: String, baseDirs: [String]) -> (dir: String?, file: String?) {
            guard !fileEntry.isEmpty, !dirEntry.hasPrefix("/"), !fileEntry.hasPrefix("/") else { return (nil, nil) }
            let newDir = rewriteDirectory(dirEntry, baseDirs: baseDirs)
            let dirPrefix = dirEntry.isEmpty || dirEntry.hasSuffix("/") ? dirEntry : dirEntry + "/"
            let combined = dirPrefix + fileEntry
            // Also check if the file itself was renamed inside the same (or moved) directory.
            if let newCombined = rewrite(combined, .texInclude, baseDirs: baseDirs) {
                let effectiveDir = newDir ?? dirEntry
                let effectivePrefix = effectiveDir.isEmpty || effectiveDir.hasSuffix("/") ? effectiveDir : effectiveDir + "/"
                if effectivePrefix.isEmpty {
                    let f = newCombined == fileEntry ? nil : newCombined
                    return (newDir, f)
                } else if folded(newCombined).hasPrefix(folded(effectivePrefix)) {
                    let tail = String(newCombined.dropFirst(effectivePrefix.count))
                    if !tail.isEmpty {
                        return (newDir, tail == fileEntry ? nil : tail)
                    }
                } else {
                    // Only the file left the folder: both arguments follow it.
                    let folder = WorkspacePathRules.parentDirectory(of: newCombined)
                    let file = WorkspacePathRules.lastPathComponent(of: newCombined)
                    return (folder.isEmpty ? "" : folder + "/", file == fileEntry ? nil : file)
                }
            }
            return (newDir, nil)
        }
        func rewriteMagicRoot(_ target: String, filePath: String) -> String? {
            guard !target.isEmpty, !target.hasPrefix("/") else { return nil }
            let fileDirs = baseDirsThroughMoves(rootFile: filePath, rootDir: WorkspacePathRules.parentDirectory(of: filePath))
            let candidates = TeXLookupOrder.inputCandidates(target, mainDirectory: fileDirs[0])
            guard var resolved = candidates.lazy.compactMap({ file(at: $0, before: 0) }).first
                ?? resolve(target, relativeTo: fileDirs[0]) else { return nil }
            let hadTexSuffix = target.lowercased().hasSuffix(".tex")
            let dotSlash = target.hasPrefix("./")
            var touched = false
            for (step, move) in moves.enumerated() {
                if let next = moved(resolved, by: move, folding: caseInsensitive) {
                    resolved = next
                    touched = true
                } else if fileDirs[step] != fileDirs[step + 1] {
                    touched = true
                }
            }
            guard touched else { return nil }
            var rel = formatReplacement(resolved, relativeTo: fileDirs[moves.count], dotSlash: dotSlash)
            if !hadTexSuffix, rel.lowercased().hasSuffix(".tex") {
                rel = String(rel.dropLast(4))
            }
            guard rel != target, !rel.contains("\n"), !rel.contains("\r") else { return nil }
            return rel
        }

        /// The folders that move, by their paths before the first move.
        let movedFolders = moves.enumerated().compactMap { step, move in
            move.isDirectory ? originalPath(of: move.oldPath, before: step, moves: moves, folding: caseInsensitive) : nil
        }
        func isInMovedFolder(_ path: String) -> Bool { WorkspacePathRules.isPath(path, coveredBy: movedFolders, caseInsensitive: caseInsensitive) }
        func afterMoves(_ path: String) -> String { moves.reduce(path) { moved($0, by: $1, folding: caseInsensitive) ?? $0 } }
        let readings = Array(ownerMap.values.joined()) + guessedMap.values.joined()
        /// Whether a folder that names start from is another one after the moves: then a name
        /// can lose a file that stays where it is, so every file of the project is looked for.
        let basesMove = Set(readings.map(\.root)).contains { root in
            let dirs = baseDirsThroughMoves(rootFile: root, rootDir: buildRootDirectory)
            return dirs[0] != dirs[moves.count]
        } || readings.contains { $0.imports.contains { importFolders($0)[moves.count] != $0.folder } }
        var wantedNames = Set(movedFiles.keys).union(movedFolders.map { folded(WorkspacePathRules.lastPathComponent(of: $0)) })
        if basesMove {
            for path in figureStems.union(dirsByStep[0]) { wantedNames.insert(WorkspacePathRules.lastPathComponent(of: path)) }
        }
        let wanted = TeXNameScan.Wanted(
            names: wantedNames,
            folders: Set(movedFiles.values.joined().map { folded(WorkspacePathRules.lastPathComponent(of: WorkspacePathRules.parentDirectory(of: $0.old))) }),
            caseInsensitive: caseInsensitive
        )
        // A plot saved as .pgf is long and names little: only a text with a name in it is worth blanking.
        let otherScans = otherTexts.mapValues { text in
            let scan = TeXNameScan(text, for: wanted)
            return scan.names.isEmpty ? scan : TeXNameScan(blankingNonCode(text), for: wanted)
        }
        let scans = stripped.mapValues { TeXNameScan($0, for: wanted) }.merging(otherScans) { tex, _ in tex }
        /// The commands that read a file, with the project's own macros that hand them a name,
        /// and those of the macros that put a folder in front of it.
        var fileCommands = Set(commands.keys).union(listedCommands)
        let calls = scans.values.flatMap(\.calls)
        var completing = Set(calls.filter(\.isPart).map(\.macro))
        func addCallers(to known: inout Set<String>) {
            while case let more = calls.filter({ known.contains($0.command) && !known.contains($0.macro) }), !more.isEmpty {
                known.formUnion(more.map(\.macro))
            }
        }
        addCallers(to: &fileCommands)
        addCallers(to: &completing)
        /// The project's own macros that hand their parameters only to commands that `accepts` takes, or to such macros.
        func macros(handingOnlyTo accepts: (String) -> Bool) -> Set<String> {
            let handed = Dictionary(grouping: calls, by: \.macro)
            var found: Set<String> = []
            while case let more = handed.filter({ macro, calls in
                !found.contains(macro) && calls.allSatisfy { accepts($0.command) || found.contains($0.command) }
            }), !more.isEmpty {
                found.formUnion(more.keys)
            }
            return found
        }
        /// Whether `command` takes a key, not a file: `\label{sec/intro}`.
        func takesKey(_ command: String) -> Bool {
            command != "href" && command.hasSuffix("ref") || command.contains("label") || command.contains("cite")
        }
        func prints(_ command: String) -> Bool { command.hasPrefix("text") || printingCommands.contains(command) }
        /// The project's own macros that only print: `\newcommand{\code}[1]{\texttt{#1}}`.
        let printing = macros { prints($0) || takesKey($0) }.subtracting(fileCommands)
        /// Commands that look for their figure in no `\graphicspath` folder; `\epsfbox` does with the epsfig package,
        /// and the project may define its own.
        var unlisted: Set<String> = ["pgfimage", "pgfdeclareimage"]
        if !stripped.values.contains(where: { $0.contains("epsfig") }) { unlisted.formUnion(["epsfbox", "epsffile"]) }
        unlisted.subtract(calls.map(\.macro))
        unlisted.formUnion(macros(handingOnlyTo: unlisted.contains))
        let folderMacros = scans.values.reduce(into: Set<String>()) { $0.formUnion($1.folderMacros) }
        /// `isListed` is a `\graphicspath` folder: only a figure is read from it.
        typealias Base = (before: String, after: String, isListed: Bool)
        /// The file that `name` reads from the first of `folders` that has one, with the extensions TeX adds.
        func fileNamed(_ name: String, in folders: [String], before step: Int) -> String? {
            for folder in folders {
                guard let path = resolve(name, relativeTo: folder), !path.isEmpty else { continue }
                if let found = file(at: path, before: step) { return found }
                for ext in ["tex", "bib"] + TeXLookupOrder.pdfTeXGraphicExtensions + ["ps"] {
                    if let found = file(at: "\(path).\(ext)", before: step) { return found }
                }
            }
            return nil
        }
        /// Whether `name` stands for a file or folder that is not found by it after the moves.
        /// `isEdited` says that the plan already follows the commands it knows in this file.
        func isLeftBehind(_ name: TeXNameScan.Name, readers: [[Base]], isEdited: Bool) -> Bool {
            let command = name.command ?? ""
            let isKnown = isEdited && commands[command] != nil
            guard !takesKey(command) else { return false }
            let isAbsolute = name.text.hasPrefix("/")
            guard name.followsMacro || !isAbsolute else { return false }
            let parts = folded(name.text).split(separator: "/").map(String.init).filter { $0 != "." && $0 != ".." }
            guard let last = parts.last else { return false }
            func endsWithName(_ path: String) -> Bool {
                let whole = folded(path).split(separator: "/").map(String.init)
                return whole.count >= parts.count && whole.suffix(parts.count).dropLast().elementsEqual(parts.dropLast())
                    && (whole[whole.count - 1] == last || (whole[whole.count - 1] as NSString).deletingPathExtension == last)
            }

            // A folder: `img/`, `img/#1`, or the whole text of a macro.
            let hasSlash = name.text.dropFirst(isAbsolute ? 1 : 0).contains("/")
            if hasSlash ? name.text.hasSuffix("/") || name.precedesMacro : TeXNameScan.definitions.contains(command) {
                let folder = hasSlash ? String(name.text[..<(name.text.lastIndex(of: "/") ?? name.text.endIndex)]) : name.text
                if name.followsMacro {
                    if hasSlash, name.text.hasSuffix("/"), movedFolders.contains(where: endsWithName) { return true }
                } else {
                    let start = folded(String(name.text.dropFirst(folder.count + 1)))
                    for bases in readers {
                        for base in bases {
                            guard let path = resolve(folder, relativeTo: base.before), !path.isEmpty else { continue }
                            let now = resolve(folder, relativeTo: base.after).map(folded)
                            if isInMovedFolder(path) {
                                if now != folded(afterMoves(path)) { return true }
                            } else if !start.isEmpty, movedFiles.values.joined().contains(where: {
                                folded(WorkspacePathRules.parentDirectory(of: $0.old)) == folded(path)
                                    && folded(WorkspacePathRules.lastPathComponent(of: $0.old)).hasPrefix(start)
                                    && !(folded(WorkspacePathRules.parentDirectory(of: $0.new)) == now
                                        && folded(WorkspacePathRules.lastPathComponent(of: $0.new)).hasPrefix(start))
                            }) {
                                return true
                            }
                        }
                    }
                }
            }
            guard !name.precedesMacro, let candidates = movedFiles[last] else { return false }

            let hasExtension = candidates.contains { folded(WorkspacePathRules.lastPathComponent(of: $0.old)) == last }
            let readsFile = name.isWhole && fileCommands.contains(command)
            if !name.followsMacro, !completing.contains(command) {
                // `\mathbf{a}` is no `a.png`.
                guard hasExtension || parts.count > 1 || readsFile else { return false }
                var isFound = false
                for (index, bases) in readers.enumerated() {
                    // The folders around a text whose papers are not known: only for what no paper finds.
                    if !isEdited, isFound, index == readers.count - 1 { break }
                    guard let read = fileNamed(name.text, in: bases.map(\.before), before: 0) else { continue }
                    isFound = true
                    let after = fileNamed(name.text, in: bases.map(\.after), before: moves.count)
                    if !isKnown, after.map(folded) != folded(afterMoves(read)) { return true }
                }
                // The plan decides about the commands it knows, but a macro may name their folder.
                guard !isFound, !isKnown || commands[command] == .graphics else { return false }
            }
            // Another place names the folder: `\figs/a.png` in a moved folder stays right once `\figs` is.
            guard hasExtension || readsFile else { return false }
            return candidates.contains { file in
                guard endsWithName(file.old) else { return false }
                let folder = file.old.split(separator: "/").dropLast(parts.count).joined(separator: "/")
                return !(isInMovedFolder(folder) && endsWithName(file.new))
            }
        }
        /// Whether the main document (or an import) left the file or folder that `name` read, which may have stayed, and
        /// finds none now: each name starts from another folder. Only an argument counts, as any file of the project may
        /// be named here.
        /// shortcut: the TeX tree is not asked. A name that the project has a file for is listed even when TeX has its own
        /// (`example-image`): the paper read the project's, and TeX may not have one. Ask kpsewhich if that is a nuisance.
        func isCutOff(_ name: TeXNameScan.Name, readers: [[Base]], isEdited: Bool) -> Bool {
            let command = name.precedingCommand ?? name.command ?? ""
            guard !name.text.hasPrefix("/"), !takesKey(command), !prints(command), !printing.contains(command) else { return false }
            if name.followsMacro {
                // `\epsfbox img/a.png`; in `\figs a.png` the macro names a folder.
                guard name.precedingCommand != nil, fileCommands.contains(command) else { return false }
            } else {
                guard name.isInGroup, name.isWhole || name.precedesMacro || command == "special" else { return false }
            }
            let readers = unlisted.contains(command) ? readers.map { $0.filter { !$0.isListed } } : readers
            // A folder: `img/`, `img/#1`, or the whole text of a macro.
            var folder: String?
            if name.text.hasSuffix("/") || name.precedesMacro {
                folder = name.text.lastIndex(of: "/").map { String(name.text[..<$0]) }
            } else if TeXNameScan.definitions.contains(command),
                      name.text.contains("/") || name.definedMacro.map(folderMacros.contains) != false {
                // `\newcommand{\figs}{img}` is a folder once `\figs/a.png` uses it, `\appendixname{Appendix}` a word.
                folder = name.text
            }
            if let folder {
                for bases in readers {
                    func isFolder(from side: KeyPath<Base, String>, before step: Int) -> Bool {
                        bases.contains { resolve(folder, relativeTo: $0[keyPath: side]).map { !$0.isEmpty && dirsByStep[step].contains(folded($0)) } == true }
                    }
                    if isFolder(from: \.before, before: 0), !isFolder(from: \.after, before: moves.count) { return true }
                }
            }
            // The plan decides about the commands it knows, and another place names the folder for `completing`.
            guard !name.precedesMacro, !(isEdited && commands[command] != nil), !completing.contains(command) else { return false }
            func isFigure(_ path: String) -> Bool { TeXLookupOrder.xeTeXGraphicExtensions.contains((path as NSString).pathExtension) }
            var isFound = false
            for (index, bases) in readers.enumerated() {
                // As in `isLeftBehind`, the folders around the text count only for what no paper finds.
                if !isEdited, isFound, index == readers.count - 1 { break }
                func file(in side: KeyPath<Base, String>, before step: Int) -> String? {
                    if let own = fileNamed(name.text, in: bases.filter { !$0.isListed }.map { $0[keyPath: side] }, before: step) { return own }
                    return fileNamed(name.text, in: bases.filter(\.isListed).map { $0[keyPath: side] }, before: step).flatMap { isFigure($0) ? $0 : nil }
                }
                guard let read = file(in: \.before, before: 0) else { continue }
                isFound = true
                // `\mathbf{a}` is no `a.png`.
                guard name.text.contains("/") || folded(WorkspacePathRules.lastPathComponent(of: read)) == folded(name.text)
                    || fileCommands.contains(command) else { return false }
                // `\plotone{model}` read `model.pdf`, not the `model.tex` of the new folder.
                guard let now = file(in: \.after, before: moves.count), isFigure(now) == isFigure(read) else { return true }
            }
            return false
        }
        func linesStillNaming(_ file: String, edits: [TeXReferenceEdit] = [], readers: [[Base]], isEdited: Bool) -> [Int] {
            guard let scan = scans[file] else { return [] }
            var lines: [Int] = []
            let haveMoved = readers.contains { $0.contains { $0.before != $0.after } }
            let edited = Set(edits.lazy.flatMap { $0.utf16Location..<$0.utf16Location + max($0.utf16Length, 1) })
            for name in scan.names where lines.last != name.line && !edited.contains(name.utf16Offset)
                && (isLeftBehind(name, readers: readers, isEdited: isEdited) || haveMoved && isCutOff(name, readers: readers, isEdited: isEdited)) {
                lines.append(name.line)
            }
            return lines
        }

        /// The folders that the `\graphicspath` lists of the paper at `root` name.
        func listedFolders(_ root: String?, mainDirs: [String]) -> [Base] {
            (lists[root] ?? []).joined().compactMap { entry in
                guard let before = resolve(entry, relativeTo: mainDirs[0]),
                      let after = resolve(rewriteDirectory(entry, baseDirs: mainDirs) ?? entry, relativeTo: mainDirs[moves.count]) else { return nil }
                return (before, after, true)
            }
        }

        var stillNaming: [(file: String, lines: [Int])] = []
        var updates: [TeXReferenceFileUpdate] = []
        var unwritable: [String] = []
        var ambiguous: [String] = []
        var unresolved: Set<String> = []
        var outsideIncludes: [String] = []
        for filePath in files.keys.sorted() {
            guard !isDisplaced(filePath, by: moves, caseInsensitive: caseInsensitive) else { continue }
            guard let text = files[filePath], let owners = ownerMap[filePath] else { continue }
            var readers: [Reader] = []
            var known: Set<Reader> = []
            var certain = 0
            for (index, paper) in (owners + (guessedMap[filePath] ?? [])).enumerated() {
                let mainDirs = baseDirsThroughMoves(rootFile: paper.root, rootDir: buildRootDirectory)
                let folders = paper.imports.map(importFolders)
                let reader = Reader(
                    root: paper.root, inherited: paper.inherited,
                    mainDirs: mainDirs,
                    importFolders: folders,
                    figureFolders: paper.imports.filter(\.figures).map(importFolders),
                    bibliographyFollowsImport: paper.imports.contains(where: \.isSubfile),
                    graphicsFollowImport: paper.graphicsFollowImport,
                    staysPut: (folders + [mainDirs]).allSatisfy { dirs in
                        dirs.allSatisfy { $0 == dirs[0] }
                            && !moves.contains { $0.isDirectory && folded(dirs[0] + "/").hasPrefix(folded($0.newPath + "/")) }
                    }
                )
                if known.insert(reader).inserted { readers.append(reader) }
                if index < owners.count { certain = readers.count }
            }
            guard let first = readers.first else { continue }
            foundUnwritable = false
            foundUnresolvedInclude = false
            var foundAmbiguity = false
            var foundUnresolved = false
            var foundOutsideInclude = false
            let isTraced = tracedFiles.contains(filePath)
            /// Whether every reader proposes what the first one does. Those after `certain` only may read the
            /// file: one that differs is named in the notice, and stops the edit only when no traced input reads the file.
            func agree(_ matchesFirst: (Reader) -> Bool) -> Bool {
                for (index, reader) in readers.enumerated().dropFirst() {
                    let unwritableBefore = foundUnwritable
                    let same = matchesFirst(reader)
                    guard index >= certain else {
                        if same { continue }
                        foundAmbiguity = true
                        return false
                    }
                    if same, foundUnwritable == unwritableBefore { continue }
                    foundUnwritable = unwritableBefore
                    foundUnresolved = true
                    if !isTraced { return false }
                }
                return true
            }
            let edits = findEdits(
                in: text,
                rewrite: { target, kind, start in
                    // A `\graphicspath` entry can lead into a moved folder that the name does not show.
                    let concerned = concernsMoves(target) || (kind == .graphics && hasGraphicsPaths && moves.contains { $0.isDirectory })
                    func proposal(for reader: Reader) -> String? {
                        guard concerned || !reader.staysPut else { return nil }
                        let innermost = reader.importFolders.first ?? reader.mainDirs
                        if kind == .subfile || (kind == .bibliographyList && reader.bibliographyFollowsImport) {
                            return rewrite(target, kind, baseDirs: innermost)
                        }
                        var paths: [[String]] = [[]]
                        var folders = kind.followsImport ? reader.importFolders : []
                        if kind == .graphics {
                            folders = reader.figureFolders
                            switch graphics[filePath]?.state(at: utf16Offset(in: text, utf8Offset: start)) ?? .inherited {
                            case let .declared(list) where reader.graphicsFollowImport:
                                folders = [innermost] + list.filter { $0.hasSuffix("/") }.compactMap { entry in
                                    guard var folder = resolve(entry, relativeTo: innermost[0]) else { return nil }
                                    return [folder] + moves.map { move in
                                        folder = moved(folder, by: move, folding: caseInsensitive) ?? folder
                                        return folder
                                    }
                                }
                            case let .declared(list):
                                paths = [list]
                                folders = []
                            case .inherited: paths = reader.inherited.map { [$0] } ?? lists[reader.root] ?? [[]]
                            case .unknown: paths = lists[reader.root] ?? [[]]
                            }
                        }
                        guard !folders.isEmpty else { return rewrite(target, kind, baseDirs: reader.mainDirs, paths: paths) }
                        /// What LaTeX reads `name` as after `step` moves: a figure in any folder with one
                        /// extension before the next one, anything else in the first folder that has it.
                        func found(_ name: String, _ step: Int) -> [String] {
                            if kind == .graphics {
                                let files = lookup(name, kind, before: step, baseDir: reader.mainDirs[step], exact: false,
                                                   graphicsPaths: paths, folders: folders.map { $0[step] })
                                if !files.isEmpty { return files }
                            }
                            // A file that is here goes before one that `reads` only supposes in a moved folder.
                            let onDisk = (folders + [reader.mainDirs]).lazy
                                .map { lookup(name, kind, before: step, baseDir: $0[step], exact: false, graphicsPaths: $0 == reader.mainDirs ? paths : [[]]) }
                                .first { !$0.isEmpty }
                            if let onDisk { return onDisk }
                            return (folders + [reader.mainDirs]).lazy
                                .map { reads(name, kind, before: step, baseDir: $0[step], paths: $0 == reader.mainDirs ? paths : [[]]) }
                                .first { !$0.isEmpty } ?? []
                        }
                        let read = found(target, 0)
                        let expected = read.map { file in folded(moves.reduce(file) { moved($0, by: $1, folding: caseInsensitive) ?? $0 }) }
                        // If the name already resolves to the exact moved/unchanged figure under post-move lookup, keep it.
                        if kind == .graphics, !expected.isEmpty,
                           found(target, moves.count).map(folded) == expected,
                           read.allSatisfy({ moved($0, by: moves[0], folding: caseInsensitive) == nil }) || moves.count > 1 {
                            if moves.allSatisfy({ move in read.allSatisfy({ moved($0, by: move, folding: caseInsensitive) == nil }) }) {
                                return nil
                            }
                        }
                        // `\graphicspath` folders start at the main source, so none apply in an import folder.
                        let folder = folders.first { !read.isEmpty && reads(target, kind, before: 0, baseDir: $0[0], paths: [[]]) == read }
                        let next = rewrite(target, kind, baseDirs: folder ?? reader.mainDirs, paths: folder == nil ? paths : [[]])
                        // Another file must not take the name in a folder that LaTeX looks in first,
                        // and moving an imported chapter away from its `ch/figs/` must keep the same figure.
                        if !expected.isEmpty, found(next ?? target, moves.count).map(folded) != expected {
                            if kind == .graphics, let expFile = read.first.map({ moves.reduce($0) { moved($0, by: $1, folding: caseInsensitive) ?? $0 } }) {
                                let dotSlash = target.hasPrefix("./")
                                let fullRel = formatReplacement(expFile, relativeTo: reader.mainDirs[moves.count], dotSlash: dotSlash)
                                var candidates: [String] = []
                                if let dot = fullRel.lastIndex(of: "."), !fullRel[dot...].contains("/") {
                                    let withoutExt = String(fullRel[..<dot])
                                    if !target.lowercased().hasSuffix(fullRel[dot...].lowercased()) {
                                        candidates.append(withoutExt)
                                    }
                                }
                                candidates.append(fullRel)
                                let lostChars = target.contains(" ") ? kind.lost.filter { $0 != " " } : kind.lost
                                if let best = candidates.first(where: {
                                    found($0, moves.count).map(folded) == expected && WorkspacePathRules.isTeXArgument($0, lost: lostChars)
                                }) {
                                    return best == target ? nil : best
                                }
                            }
                            foundUnwritable = true
                            return nil
                        }
                        return next
                    }
                    let firstProposal = proposal(for: first)
                    return agree { proposal(for: $0) == firstProposal } ? firstProposal : nil
                },
                rewriteDirectory: { entry in
                    let concerned = concernsMoves(entry)
                    func proposal(for reader: Reader) -> String? {
                        guard concerned || !reader.staysPut else { return nil }
                        return rewriteDirectory(entry, baseDirs: reader.graphicsFollowImport ? reader.importFolders.first ?? reader.mainDirs : reader.mainDirs)
                    }
                    let firstProposal = proposal(for: first)
                    return agree { proposal(for: $0) == firstProposal } ? firstProposal : nil
                },
                rewriteImport: { dirEntry, fileEntry, isRelative in
                    // `\subimport` starts at the import folder in effect, not at this file's own.
                    let concerned = concernsMoves(dirEntry + "/" + fileEntry)
                    func proposal(for reader: Reader) -> (dir: String?, file: String?) {
                        guard concerned || !reader.staysPut else { return (nil, nil) }
                        return rewriteImport(dirEntry: dirEntry, fileEntry: fileEntry,
                                             baseDirs: isRelative ? reader.importFolders.first ?? reader.mainDirs : reader.mainDirs)
                    }
                    let firstProposal = proposal(for: first)
                    return agree { proposal(for: $0) == firstProposal } ? firstProposal : (nil, nil)
                },
                rewriteMagicRoot: { target in rewriteMagicRoot(target, filePath: filePath) },
                rewriteSubfilesOption: { target in
                    guard let replacement = rewriteMagicRoot(target, filePath: filePath), replacement != target else { return nil }
                    let lost = target.contains(" ") ? ",]" : ",] "
                    guard isTeXArgument(replacement, lost: lost) else { return nil }
                    return replacement
                },
                onOutsideInclude: { foundOutsideInclude = true }
            )
            if foundUnresolvedInclude { foundUnresolved = true }
            if foundUnwritable || foundAmbiguity || foundUnresolved || foundOutsideInclude {
                let path = moves.reduce(filePath) { moved($0, by: $1, folding: false) ?? $0 }
                if foundUnwritable { unwritable.append(path) }
                if foundAmbiguity { ambiguous.append(path) }
                if foundUnresolved { unresolved.insert(path) }
                if foundOutsideInclude { outsideIncludes.append(path) }
            }
            var searched: [[Base]] = []
            if scans[filePath]?.names.isEmpty == false {
                for reader in readers {
                    let bases: [Base] = (reader.importFolders + [reader.mainDirs]).map { ($0[0], $0[moves.count], false) }
                    searched.append(bases + listedFolders(reader.root, mainDirs: reader.mainDirs))
                }
            }
            let named = linesStillNaming(filePath, edits: edits, readers: searched, isEdited: true)
            if !named.isEmpty { stillNaming.append((moves.reduce(filePath) { moved($0, by: $1, folding: false) ?? $0 }, named)) }
            guard !edits.isEmpty else { continue }
            let ns = NSMutableString(string: text)
            for edit in edits.sorted(by: { $0.utf16Location > $1.utf16Location }) {
                ns.replaceCharacters(in: NSRange(location: edit.utf16Location, length: edit.utf16Length), with: edit.newTarget)
            }
            updates.append(TeXReferenceFileUpdate(
                fileRelativePath: filePath,
                edits: edits,
                updatedText: ns as String
            ))
        }
        // The import itself: its path no longer leads from the main source to the chapter.
        for unread in unresolvedImports where !isDisplaced(unread.source, by: moves, caseInsensitive: caseInsensitive) {
            let rootDirs = baseDirsThroughMoves(rootFile: unread.root, rootDir: buildRootDirectory)
            let target = moves.reduce(unread.target) { moved($0, by: $1, folding: caseInsensitive) ?? $0 }
            if WorkspacePathRules.relativePath(fromDirectory: rootDirs[0], to: unread.target)
                != WorkspacePathRules.relativePath(fromDirectory: rootDirs[moves.count], to: target) {
                unresolved.insert(moves.reduce(unread.source) { moved($0, by: $1, folding: caseInsensitive) ?? $0 })
            }
        }
        // Any paper may read these: each looks in its own folder and its `\graphicspath`.
        let papers = Set(lists.keys).union([buildSourcePath]).map { root -> [Base] in
            let mainDirs = baseDirsThroughMoves(rootFile: root, rootDir: buildRootDirectory)
            return [(mainDirs[0], mainDirs[moves.count], false)] + listedFolders(root, mainDirs: mainDirs)
        }
        for filePath in otherTexts.keys.sorted() where files[filePath] == nil && !isDisplaced(filePath, by: moves, caseInsensitive: caseInsensitive) {
            // What no paper finds there may come from `\import`: the file's own folder and those above it.
            let now = moves.reduce(filePath) { moved($0, by: $1, folding: false) ?? $0 }
            var bases: [Base] = [(WorkspacePathRules.parentDirectory(of: filePath), WorkspacePathRules.parentDirectory(of: now), false)]
            while let folder = bases.last?.before, !folder.isEmpty {
                let above = WorkspacePathRules.parentDirectory(of: folder)
                bases.append((above, afterMoves(above), false))
            }
            let named = linesStillNaming(filePath, readers: papers + [bases], isEdited: false)
            if !named.isEmpty { stillNaming.append((now, named)) }
        }
        return (updates, unwritable, ambiguous, unresolved.sorted(), outsideIncludes, stillNaming)
    }

    /// `list` as the main document in `rootDir` would write it: under subfiles its entries
    /// start at the innermost import folder, which is searched too.
    private static func rootedGraphicsPath(_ list: [String], in paper: Paper, rootDir: String) -> [String] {
        guard paper.graphicsFollowImport, let folder = paper.imports.first?.folder else { return list }
        return ([""] + list.filter { $0.hasSuffix("/") }).compactMap { entry in
            resolve(entry, relativeTo: folder).map { WorkspacePathRules.relativePath(fromDirectory: rootDir, to: $0) + "/" }
        }
    }

    /// True when `filePath` is overwritten by one of `moves` without moving away first.
    private static func isDisplaced(
        _ filePath: String,
        by moves: [(oldPath: String, newPath: String, isDirectory: Bool)],
        caseInsensitive: Bool
    ) -> Bool {
        var current = filePath
        for move in moves {
            if let next = moved(current, by: move, folding: caseInsensitive) {
                current = next
            } else if WorkspacePathRules.isPath(current, coveredBy: [move.newPath], caseInsensitive: caseInsensitive) {
                return true
            }
        }
        return false
    }

    private static func firstDocumentClass(in stripped: String) -> String? {
        let bytes = Array(stripped.utf8)
        let needle: [UInt8] = Array("\\documentclass".utf8)
        var i = 0
        while i + needle.count <= bytes.count {
            if bytes[i] == 92 {
                if bytes[i..<(i + needle.count)].elementsEqual(needle) {
                    let after = i + needle.count
                    if after >= bytes.count || !isLetter(bytes[after]) {
                        let groupStart = skipOptionalArguments(after: after, bytes: bytes)
                        let trimmedStart = skipWhitespaceAndComments(after: groupStart, bytes: bytes)
                        if let group = parseGroup(after: trimmedStart, bytes: bytes) {
                            return String(decoding: bytes[group.contentStart..<group.contentEnd], as: UTF8.self)
                                .trimmingCharacters(in: .whitespacesAndNewlines)
                        }
                    }
                }
                i += 2
                continue
            }
            i += 1
        }
        return nil
    }

    /// A shared chapter may inherit a different graphics path in each paper.
    /// `guessed` holds the papers that may read a file through an import whose path
    /// has a macro or a parameter in it; `traced` the files a paper reads by their written names.
    private static func computeOwningRoots(
        files: [String: String],
        graphics: [String: FigurePaths],
        existing: Set<String>,
        spellings: [String: String],
        defaultBuildRoot: String,
        buildSourcePath: String?
    ) -> (owners: [String: [Paper]], guessed: [String: [Paper]], unresolved: [UnresolvedImport], traced: Set<String>, stripped: [String: String]) {
        /// `path` spelled as its file is, on a volume that folds case.
        func spelled(_ path: String) -> String { spellings[path.lowercased()] ?? path }
        var standaloneRoots: Set<String> = []
        var documentFiles: Set<String> = []
        var packages: Set<String> = []
        var explicitRoot: [String: String] = [:]
        var strippedByFile: [String: String] = [:]
        for (path, text) in files {
            if let magicTarget = parseMagicRoot(in: text) {
                let dir = WorkspacePathRules.parentDirectory(of: path)
                let candidates = TeXLookupOrder.inputCandidates(magicTarget, mainDirectory: dir).map(spelled)
                if let resolved = candidates.first(where: { existing.contains($0) || files[$0] != nil })
                    ?? resolve(magicTarget, relativeTo: dir) {
                    explicitRoot[path] = resolved
                }
            }
            let stripped = graphics[path]?.source ?? blankingNonCode(text)
            strippedByFile[path] = stripped
            let cls = firstDocumentClass(in: stripped)
            // A class or package is never a document, whatever its message texts say. `\NeedsTeXFormat` alone does
            // not make one: a paper may start with it. A class a paper writes with `filecontents` is blank here.
            if ["cls", "sty"].contains((path as NSString).pathExtension.lowercased()) {
                packages.insert(path)
                continue
            }
            if let cls, cls != "subfiles" {
                standaloneRoots.insert(path)
            }
            if cls != "subfiles", stripped.contains("\\begin{document}") {
                if cls == nil, ["Class", "Package", "ExplClass", "ExplPackage"].contains(where: { stripped.contains("\\Provides\($0)") }) {
                    packages.insert(path)
                } else {
                    documentFiles.insert(path)
                }
            }
        }

        // BFS from each standalone root (and buildSourcePath) to map included chapters to their root.
        // Trace files with `\begin{document}` first so a preamble file holding `\documentclass`
        // without `\begin{document}` inherits the main document's readers instead of becoming its own root.
        var reachableFrom: [String: [Paper]] = [:]
        var primaryRoots: [String] = []
        if let buildSourcePath, !buildSourcePath.isEmpty, files[buildSourcePath] != nil {
            primaryRoots.append(buildSourcePath)
        }
        for root in documentFiles.sorted() where !primaryRoots.contains(root) {
            primaryRoots.append(root)
        }
        var inputs: [String: [Input]] = [:]
        func inputsOf(_ path: String) -> [Input] {
            if let known = inputs[path] { return known }
            let found = strippedByFile[path].map(Self.inputs) ?? []
            inputs[path] = found
            return found
        }
        /// Adds to `papers` each file that `root` reads from `start` on.
        func trace(
            _ start: (String, [String]?, [Imported]), root: String?,
            visited: inout [String: [[Imported]: Set<[String]?>]], into papers: inout [String: [Paper]]
        ) {
            let rootDir = root.map(WorkspacePathRules.parentDirectory) ?? defaultBuildRoot
            let subfilesReadsGraphicsPath = root.flatMap { strippedByFile[$0] }.map(loadsGraphicsBeforeSubfiles) ?? true
            var queue = [start]
            while let (current, inherited, imports) = queue.popLast() {
                let paper = Paper(root: root, inherited: inherited, imports: imports,
                                  graphicsFollowImport: subfilesReadsGraphicsPath && imports.contains(where: \.isSubfile))
                papers[current, default: []].append(paper)
                for input in inputsOf(current) where !input.isUnresolved {
                    // `import` looks in its folder first, then in the outer ones and beside the main source.
                    var searchDirs = imports.map(\.folder) + [rootDir]
                    var folder: String?
                    var next = imports
                    switch input.command {
                    case .input: break
                    case .plainInput: searchDirs = [rootDir]
                    case .subfile: searchDirs = [searchDirs[0]]
                    case let .importPair(isRelative, dir):
                        searchDirs = [isRelative ? searchDirs[0] : rootDir]
                        // With no folder named, the one in effect stays: the outer import's or the main source's.
                        if dir.isEmpty { if !isRelative { next = [] } } else { folder = resolve(dir, relativeTo: searchDirs[0]) }
                    }
                    guard let candidate = searchDirs.lazy.flatMap({ TeXLookupOrder.inputCandidates(input.target, mainDirectory: $0) })
                        .map(spelled).first(where: { files[$0] != nil }) else { continue }
                    let isSubfile = input.command == .subfile
                    if isSubfile { folder = WorkspacePathRules.parentDirectory(of: candidate) }
                    let paths: [String]?
                    switch graphics[current]?.state(at: input.offset) ?? .inherited {
                    case .inherited: paths = inherited
                    case let .declared(list):
                        paths = rootedGraphicsPath(list, in: paper, rootDir: rootDir)
                        for index in next.indices { next[index].figures = false }
                    case .unknown: paths = nil
                    }
                    // A folder searched already adds nothing further out; this also ends a circle of imports.
                    if let folder {
                        next = [Imported(folder: folder, file: candidate, isSubfile: isSubfile)] + next.filter { $0.folder != folder }
                    }
                    // shortcut: chapters that import each other's shared files reach one file through very many
                    // lists; after 64 only the innermost folder counts. Raise it if a paper needs the outer ones.
                    if visited[candidate, default: [:]].count >= 64 { next = Array(next.prefix(1)) }
                    if visited[candidate, default: [:]][next, default: []].insert(paths).inserted {
                        queue.append((candidate, paths, next))
                    }
                }
            }
        }
        for root in primaryRoots {
            var visited: [String: [[Imported]: Set<[String]?>]] = [root: [[]: [[]]]]
            trace((root, [], []), root: root, visited: &visited, into: &reachableFrom)
        }
        for root in standaloneRoots.sorted() where reachableFrom[root] == nil {
            var visited: [String: [[Imported]: Set<[String]?>]] = [root: [[]: [[]]]]
            trace((root, [], []), root: root, visited: &visited, into: &reachableFrom)
        }

        // An import with a macro or `#1` in its path: each file that fits it may be read from its own folder.
        var guessed: [String: [Paper]] = [:]
        var unresolved: [UnresolvedImport] = []
        var guessVisited: [String?: [String: [[Imported]: Set<[String]?>]]] = [:]
        let names = files.keys.sorted().map { (path: $0, folded: $0.precomposedStringWithCanonicalMapping.lowercased()) }
        for (source, _) in names {
            var seen: Set<String> = []
            for input in inputsOf(source) where input.isUnresolved && input.command != .input && input.command != .plainInput {
                guard seen.insert(input.target).inserted, let pattern = UnresolvedPath(input.target) else { continue }
                var roots: [String?] = []
                for paper in reachableFrom[source] ?? [] where !roots.contains(paper.root) { roots.append(paper.root) }
                if roots.isEmpty { roots = [buildSourcePath] }
                for (path, name) in names where path != source && !standaloneRoots.contains(path)
                    && (pattern.hasName || reachableFrom[path] == nil) && pattern.matches(name) {
                    var folder = WorkspacePathRules.parentDirectory(of: path)
                    if case let .importPair(_, dir) = input.command {
                        // `{#1/}{tex/body}`: the import's folder is above the file's.
                        let tail = input.target.dropFirst(dir.count).drop { $0 == "/" }
                        for _ in tail.filter({ $0 == "/" }) { folder = WorkspacePathRules.parentDirectory(of: folder) }
                    }
                    let start = (path, [String]?.none, [Imported(folder: folder, file: path, isSubfile: input.command == .subfile)])
                    for root in roots where root != path {
                        unresolved.append(UnresolvedImport(source: source, root: root, target: path))
                        if guessVisited[root, default: [:]][path, default: [:]][start.2, default: []].insert(nil).inserted {
                            trace(start, root: root, visited: &guessVisited[root, default: [:]], into: &guessed)
                        }
                    }
                }
            }
        }

        var result: [String: [Paper]] = [:]
        for path in files.keys {
            if let root = explicitRoot[path] {
                var owners = reachableFrom[path] ?? []
                if !owners.contains(where: { $0.root == root }) {
                    owners.insert(Paper(root: root, inherited: nil), at: 0)
                }
                result[path] = owners
            } else if standaloneRoots.contains(path) {
                if !documentFiles.contains(path), let owners = reachableFrom[path],
                   owners.contains(where: { $0.root != path }) {
                    result[path] = owners
                } else {
                    result[path] = [Paper(root: path, inherited: [])]
                }
            } else if let owners = reachableFrom[path] {
                result[path] = owners
            } else if documentFiles.contains(path) {
                result[path] = [Paper(root: path, inherited: [])]
            } else if !defaultBuildRoot.isEmpty,
                      path != defaultBuildRoot,
                      !path.hasPrefix(defaultBuildRoot + "/") {
                // Another paper's class reads its files from that paper's folder.
                let folder = WorkspacePathRules.parentDirectory(of: path)
                let beside = packages.contains(path)
                    ? standaloneRoots.union(documentFiles).sorted().filter { WorkspacePathRules.parentDirectory(of: $0) == folder } : []
                result[path] = beside.isEmpty ? [Paper(root: path, inherited: [])] : beside.map { Paper(root: $0, inherited: nil) }
            } else {
                result[path] = [Paper(root: buildSourcePath, inherited: nil)]
            }
        }
        return (result, guessed, unresolved, Set(reachableFrom.keys), strippedByFile)
    }

    private static let inputRegex = try? NSRegularExpression(
        pattern: #"\\(?:input|include|InputIfFileExists|(subfile(?:include)?))\*?\s*\{([^}]+)\}|\\((?:sub)?(?:import|includefrom|inputfrom))\*?\s*\{([^}]*)\}\s*\{([^}]+)\}|\\input(?:[ \t]+(?:\r\n|\r|\n)(?:[ \t]+(?:\r\n|\r|\n))*[ \t]*|[ \t]+|(?:\r\n|\r|\n)(?:[ \t]+(?:\r\n|\r|\n))*[ \t]*)((?:"[^"\r\n]*"|[^\s{}%\\"])+)"#
    )

    /// The inputs of a source whose comments and verbatim text are blank.
    private static func inputs(in stripped: String) -> [Input] {
        let ns = stripped as NSString
        return (inputRegex?.matches(in: stripped, range: NSRange(location: 0, length: ns.length)) ?? []).compactMap { match in
            func group(_ index: Int) -> String? {
                let range = match.range(at: index)
                return range.location == NSNotFound ? nil : ns.substring(with: range).trimmingCharacters(in: .whitespacesAndNewlines)
            }
            func name(_ target: String) -> String { target.replacingOccurrences(of: "\"", with: "") }
            let offset = match.range.location
            if let command = group(3), let rawFolder = group(4), let rawFile = group(5) {
                let folder = decodeTeXUnderscores(rawFolder)?.decoded ?? rawFolder
                let file = decodeTeXUnderscores(rawFile)?.decoded ?? rawFile
                return Input(offset: offset, command: .importPair(isRelative: command.hasPrefix("sub"), folder: folder),
                             target: (folder.isEmpty || folder.hasSuffix("/") ? folder : folder + "/") + file)
            }
            if let target = group(2) {
                let cleaned = name(target)
                let decoded = decodeTeXUnderscores(cleaned)?.decoded ?? cleaned
                return Input(offset: offset, command: group(1) == nil ? .input : .subfile, target: decoded)
            }
            guard let target = group(6) else { return nil }
            let afterMatch = NSMaxRange(match.range)
            if afterMatch < ns.length, ns.character(at: afterMatch) == 92 { // \
                var wordEnd = afterMatch + 1
                while wordEnd < ns.length, isLetter(ns.character(at: wordEnd)) { wordEnd += 1 }
                let control = ns.substring(with: NSRange(location: afterMatch + 1, length: wordEnd - (afterMatch + 1)))
                guard ["relax", "par", "end", "input"].contains(control) else { return nil }
            }
            return Input(offset: offset, command: .plainInput, target: name(target))
        }
    }

    /// The path of an import with macros or parameters in it, each of which stands for any text.
    private struct UnresolvedPath {
        private let regex: NSRegularExpression
        private let tail: String
        /// False for `\import{#1}{#2}`, which fits every file.
        let hasName: Bool

        init?(_ target: String) {
            var path = target.precomposedStringWithCanonicalMapping.lowercased()
                .replacingOccurrences(of: #"\\[a-z@]+[ \t]*|#+[1-9]"#, with: "\u{0}", options: .regularExpression)
            while path.hasPrefix("./") || path.hasPrefix("../") { path = String(path.drop { $0 == "." }.dropFirst()) }
            if !path.hasSuffix(".tex") { path += ".tex" }
            let parts = path.components(separatedBy: "\u{0}")
            guard parts.count > 1, let tail = parts.last,
                  let regex = try? NSRegularExpression(
                    pattern: "(?:^|/)" + parts.map(NSRegularExpression.escapedPattern).joined(separator: ".*") + "$",
                    options: .dotMatchesLineSeparators
                  ) else { return nil }
            self.regex = regex
            self.tail = tail
            hasName = path.dropLast(4).contains { $0.isLetter || $0.isNumber }
        }

        /// `path` in lower case and composed.
        func matches(_ path: String) -> Bool {
            path.hasSuffix(tail) && regex.firstMatch(in: path, range: NSRange(location: 0, length: path.utf16.count)) != nil
        }
    }

    private static let loadedPackagesRegex = try? NSRegularExpression(
        pattern: #"\\(?:usepackage|RequirePackage)(?:\s*\[[^\]]*\])?\s*\{([^}]*)\}"#
    )

    /// subfiles changes `\graphicspath` only when graphicx was there before it, as its manual asks.
    private static func loadsGraphicsBeforeSubfiles(_ stripped: String) -> Bool {
        let ns = stripped as NSString
        let packages = (loadedPackagesRegex?.matches(in: stripped, range: NSRange(location: 0, length: ns.length)) ?? []).flatMap {
            ns.substring(with: $0.range(at: 1)).components(separatedBy: ",").map { $0.trimmingCharacters(in: .whitespacesAndNewlines) }
        }
        let graphics = ["graphicx", "graphics", "tikz", "pgfplots"]
        guard let subfiles = packages.firstIndex(of: "subfiles"), let first = packages.firstIndex(where: graphics.contains) else { return true }
        return first < subfiles
    }

    private static func parseMagicRoot(in source: String) -> String? {
        let bytes = Array(source.utf8)
        var i = 0
        var linesChecked = 0
        while i < bytes.count && linesChecked < 20 {
            let contentEnd = TeXSourceScan.contentEnd(bytes, from: i)
            let lineEnd = contentEnd + TeXSourceScan.lineBreakLength(bytes, at: contentEnd)
            if let parsed = parseMagicRootLine(bytes, start: i, end: contentEnd) {
                return String(decoding: bytes[parsed.start..<parsed.end], as: UTF8.self)
            }
            linesChecked += 1
            i = lineEnd
        }
        return nil
    }

    private static func parseMagicRootLine(_ bytes: [UInt8], start: Int, end: Int) -> (start: Int, end: Int)? {
        var p = start
        while p < end, bytes[p] == 32 || bytes[p] == 9 { p += 1 }
        guard p < end, bytes[p] == 37 else { return nil } // '%'
        p += 1
        while p < end, bytes[p] == 32 || bytes[p] == 9 { p += 1 }
        func matchCI(_ word: String) -> Bool {
            let utf8 = Array(word.utf8)
            guard p + utf8.count <= end else { return false }
            for k in 0..<utf8.count {
                let b = bytes[p + k]
                let lower = (65...90).contains(b) ? b + 32 : b
                if lower != utf8[k] { return false }
            }
            p += utf8.count
            return true
        }
        guard matchCI("!tex") else { return nil }
        let afterTex = p
        while p < end, bytes[p] == 32 || bytes[p] == 9 { p += 1 }
        guard p > afterTex, matchCI("root") else { return nil }
        while p < end, bytes[p] == 32 || bytes[p] == 9 { p += 1 }
        guard p < end, bytes[p] == 61 else { return nil } // '='
        p += 1
        while p < end, bytes[p] == 32 || bytes[p] == 9 { p += 1 }
        let valStart = p
        var valEnd = end
        while valEnd > valStart, bytes[valEnd - 1] == 32 || bytes[valEnd - 1] == 9 { valEnd -= 1 }
        guard valStart < valEnd else { return nil }
        return (valStart, valEnd)
    }

    /// Where `path` is moved to by `move`, or nil when the move leaves it alone.
    /// `folding` finds the old path in another letter case too.
    private static func moved(
        _ path: String, by move: (oldPath: String, newPath: String, isDirectory: Bool), folding: Bool
    ) -> String? {
        if path == move.oldPath { return move.newPath }
        if move.isDirectory, path.hasPrefix(move.oldPath + "/") { return move.newPath + path.dropFirst(move.oldPath.count) }
        let tail = path.dropFirst(move.oldPath.count)
        guard folding, tail.isEmpty || (move.isDirectory && tail.hasPrefix("/")),
              path.dropLast(tail.count).lowercased() == move.oldPath.lowercased() else { return nil }
        return move.newPath + tail
    }

    /// The path, before any of `moves`, of what is at `path` once the
    /// first `step` moves are done; nil when one of them emptied that path.
    private static func originalPath(
        of path: String,
        before step: Int,
        moves: [(oldPath: String, newPath: String, isDirectory: Bool)],
        folding: Bool
    ) -> String? {
        var path = path
        for move in moves[..<step].reversed() {
            if let back = moved(path, by: (move.newPath, move.oldPath, move.isDirectory), folding: folding) {
                path = back
            } else if moved(path, by: move, folding: folding) != nil {
                return nil
            }
        }
        return path
    }

    private static func findEdits(
        in source: String,
        rewrite: (String, CommandKind, Int) -> String?,
        rewriteDirectory: (String) -> String?,
        rewriteImport: (String, String, Bool) -> (dir: String?, file: String?),
        rewriteMagicRoot: (String) -> String?,
        rewriteSubfilesOption: (String) -> String?,
        onOutsideInclude: () -> Void
    ) -> [TeXReferenceEdit] {
        let bytes = Array(source.utf8)
        var edits: [TeXReferenceEdit] = []
        var index = 0
        var line = 1
        var declaredVerbatim: Set<String> = []

        func advance(to target: Int) {
            while index < target {
                if bytes[index] == 13 || (bytes[index] == 10 && (index == 0 || bytes[index - 1] != 13)) { line += 1 }
                index += 1
            }
        }

        func appendEdit(start: Int, end: Int, oldTarget: String, newTarget: String, at lineNumber: Int) {
            let utf16Start = utf16Offset(in: source, utf8Offset: start)
            let utf16End = utf16Offset(in: source, utf8Offset: end)
            edits.append(TeXReferenceEdit(
                utf16Location: utf16Start,
                utf16Length: utf16End - utf16Start,
                oldTarget: oldTarget,
                newTarget: newTarget,
                line: lineNumber
            ))
        }

        func rewriteEscaped(_ raw: String, _ transform: (String) -> String?) -> String? {
            guard let (decoded, escape) = decodeTeXUnderscores(raw),
                  let replacement = transform(decoded) else { return nil }
            let formatted = encodeTeXUnderscores(replacement, escape: escape)
            return formatted != raw ? formatted : nil
        }

        while index < bytes.count {
            let byte = bytes[index]
            if byte == 10 || byte == 13 {
                line += 1
                index += TeXSourceScan.lineBreakLength(bytes, at: index)
                continue
            }
            if byte == 37 { // %
                let commentEnd = TeXSourceScan.contentEnd(bytes, from: index)
                if let rootRange = parseMagicRootLine(bytes, start: index, end: commentEnd) {
                    let target = String(decoding: bytes[rootRange.start..<rootRange.end], as: UTF8.self)
                    if let replacement = rewriteMagicRoot(target), replacement != target {
                        appendEdit(start: rootRange.start, end: rootRange.end, oldTarget: target, newTarget: replacement, at: line)
                    }
                }
                index = commentEnd
                continue
            }
            guard byte == 92 else { // \
                index += 1
                continue
            }
            index += 1
            guard index < bytes.count else { break }
            let nameStart = index
            if isLetter(bytes[index]) {
                while index < bytes.count, isLetter(bytes[index]) { index += 1 }
            } else {
                // A control symbol; a line break after the backslash stays for the line count.
                if TeXSourceScan.lineBreakLength(bytes, at: index) == 0 { index += 1 }
                continue
            }
            let lineContentEnd = TeXSourceScan.contentEnd(bytes, from: index)
            if let end = SubmissionBundle.literalSpanEnd(bytes, name: nameStart..<index, lineEnd: lineContentEnd) {
                index = end
                continue
            }
            let command = String(decoding: bytes[nameStart..<index], as: UTF8.self)
            declaredVerbatim.formUnion(TeXSourceScan.verbatimDeclaration(bytes, name: nameStart..<index))
            if command == "begin" {
                let beginLine = line
                if let group = parseGroup(after: index, bytes: bytes) {
                    let env = String(decoding: bytes[group.contentStart..<group.contentEnd], as: UTF8.self)
                        .trimmingCharacters(in: .whitespacesAndNewlines)
                    advance(to: group.end)
                    if verbatimEnvironments.contains(env) || declaredVerbatim.contains(env) {
                        advance(to: TeXSourceScan.verbatimEnd(bytes, name: env, from: index)?.upperBound ?? bytes.count)
                    } else if env == "overpic" {
                        let afterOpt = skipOptionalArguments(after: index, bytes: bytes)
                        if let fileGroup = parseGroup(after: afterOpt, bytes: bytes),
                           var (trimStart, trimEnd) = trimTeXArgument(from: fileGroup.contentStart, to: fileGroup.contentEnd, bytes: bytes) {
                            if trimEnd - trimStart >= 2, bytes[trimStart] == 34, bytes[trimEnd - 1] == 34 {
                                trimStart += 1
                                trimEnd -= 1
                            }
                            if trimStart < trimEnd {
                                let target = String(decoding: bytes[trimStart..<trimEnd], as: UTF8.self)
                                if let replacement = rewriteEscaped(target, { rewrite($0, .graphics, nameStart - 1) }) {
                                    appendEdit(start: trimStart, end: trimEnd, oldTarget: target, newTarget: replacement, at: beginLine)
                                }
                            }
                        }
                    }
                }
                continue
            }
            guard var kind = commands[command] else { continue }
            let commandLine = line
            // `index` stays behind the command's name: its options may hold commands too.
            var after = index
            if kind == .plot {
                guard let plotted = plotSource(after: index, bytes: bytes) else { continue }
                (kind, after) = plotted
            }
            if after < bytes.count, bytes[after] == 42 { after += 1 } // optional *
            let optionsStart = after
            while true {
                var next = skipOptionalArguments(after: after, bytes: bytes)
                // Beamer's `\includegraphics<2->[…]{…}`: an overlay spec around the options.
                if command == "includegraphics" { next = skipOverlay(after: next, bytes: bytes) }
                if next == after { break }
                after = next
            }
            let optionsEnd = after
            let inputStart = command == "input" ? inputArgumentStart(bytes, from: after) : after
            let parsedGroup: (contentStart: Int, contentEnd: Int, end: Int)? = if command == "input" {
                inputStart < bytes.count && bytes[inputStart] == 123 ? parseGroup(after: inputStart, bytes: bytes) : nil
            } else {
                parseGroup(after: after, bytes: bytes)
            }
            guard var group = parsedGroup else {
                // Plain TeX `\input figs/body`: the name runs to a blank, `%`, `\`, `{` or `}`; quotes keep blanks.
                guard command == "input" else { continue }
                let start = inputStart
                var end = start
                var quoted = false
                while end < bytes.count, ![10, 13, 37, 92, 123, 125].contains(bytes[end]) {
                    if bytes[end] == 34 { quoted.toggle() }
                    if !quoted, isWhitespace(bytes[end]) { break }
                    end += 1
                }
                guard end > start else { continue }
                // A comment can join the prefix to a suffix on the next line. Never rewrite just the literal part of a name.
                let next = (end < bytes.count && bytes[end] == 37) ? inputArgumentStart(bytes, from: end) : end
                if next < bytes.count {
                    let b = bytes[next]
                    if b == 92 { // \
                        var wordEnd = next + 1
                        while wordEnd < bytes.count, isLetter(bytes[wordEnd]) { wordEnd += 1 }
                        let control = String(decoding: bytes[(next + 1)..<wordEnd], as: UTF8.self)
                        guard ["relax", "par", "end", "input"].contains(control) else { continue }
                    } else if b != 123 && b != 125 && !isWhitespace(b) {
                        continue
                    }
                }
                let written = String(decoding: bytes[start..<end], as: UTF8.self)
                let target = written.replacingOccurrences(of: "\"", with: "")
                if var replacement = rewrite(target, .plainInput, nameStart - 1), replacement != target {
                    // A space ends the name here, and pdfTeX reads no new accent or Hangul: braces keep both.
                    let ascii = { (name: String) in name.utf8.allSatisfy { $0 < 128 } }
                    if replacement.contains(" ") || (ascii(target) && !ascii(replacement)) {
                        replacement = "{\(replacement)}"
                    } else if target != written {
                        replacement = "\"\(replacement)\""
                    }
                    appendEdit(start: start, end: end, oldTarget: target, newTarget: replacement, at: commandLine)
                }
                continue
            }
            if kind == .mintedFile {
                guard let file = parseGroup(after: group.end, bytes: bytes) else { continue }
                group = file
            }

            let contentStart = group.contentStart
            let contentEnd = group.contentEnd

            switch kind {
            case .bibliographyList, .texIncludeList, .package:
                var tokenStart = contentStart
                var cursor = contentStart
                while cursor <= contentEnd {
                    if cursor < contentEnd, bytes[cursor] == 92 {
                        cursor = min(cursor + 2, contentEnd)
                        continue
                    }
                    if cursor < contentEnd, bytes[cursor] == 37 {
                        cursor = min(TeXSourceScan.contentEnd(bytes, from: cursor), contentEnd)
                        cursor = min(cursor + TeXSourceScan.lineBreakLength(bytes, at: cursor), contentEnd)
                        continue
                    }
                    if cursor == contentEnd || bytes[cursor] == 44 {
                        if let (trimStart, trimEnd) = trimTeXArgument(from: tokenStart, to: cursor, bytes: bytes) {
                            let target = String(decoding: bytes[trimStart..<trimEnd], as: UTF8.self)
                            if let replacement = rewriteEscaped(target, { rewrite($0, kind, nameStart - 1) }) {
                                appendEdit(start: trimStart, end: trimEnd, oldTarget: target, newTarget: replacement, at: commandLine)
                            }
                        }
                        tokenStart = cursor + 1
                    }
                    cursor += 1
                }

            case .graphicsPath:
                var cursor = contentStart
                while cursor < contentEnd {
                    cursor = min(skipWhitespaceAndComments(after: cursor, bytes: bytes), contentEnd)
                    guard cursor < contentEnd, bytes[cursor] == 123,
                          let inner = parseGroup(after: cursor, bytes: bytes),
                          inner.end <= contentEnd else { break }
                    if let (trimStart, trimEnd) = trimTeXArgument(from: inner.contentStart, to: inner.contentEnd, bytes: bytes) {
                        let entry = String(decoding: bytes[trimStart..<trimEnd], as: UTF8.self)
                        if let replacement = rewriteEscaped(entry, rewriteDirectory) {
                            appendEdit(start: trimStart, end: trimEnd, oldTarget: entry, newTarget: replacement, at: commandLine)
                        }
                    }
                    cursor = inner.end
                }

            case let .importPair(isRelative):
                guard let secondGroup = parseGroup(after: group.end, bytes: bytes) else { continue }
                let dirSpan: (start: Int, end: Int)?
                if skipWhitespaceAndComments(after: contentStart, bytes: bytes) >= contentEnd {
                    dirSpan = (contentStart, contentStart)
                } else {
                    dirSpan = trimTeXArgument(from: contentStart, to: contentEnd, bytes: bytes)
                }
                guard let dirSpan,
                      let fileSpan = trimTeXArgument(from: secondGroup.contentStart, to: secondGroup.contentEnd, bytes: bytes) else {
                    continue
                }
                let dirEntry = String(decoding: bytes[dirSpan.start..<dirSpan.end], as: UTF8.self)
                let fileEntry = String(decoding: bytes[fileSpan.start..<fileSpan.end], as: UTF8.self)
                if let (decodedDir, dirEscape) = decodeTeXUnderscores(dirEntry),
                   let (decodedFile, fileEscape) = decodeTeXUnderscores(fileEntry) {
                    let rewritten = rewriteImport(decodedDir, decodedFile, isRelative)
                    if let newDir = rewritten.dir {
                        let formattedDir = encodeTeXUnderscores(newDir, escape: dirEscape)
                        if formattedDir != dirEntry {
                            appendEdit(start: dirSpan.start, end: dirSpan.end, oldTarget: dirEntry, newTarget: formattedDir, at: commandLine)
                        }
                    }
                    if let newFile = rewritten.file {
                        let formattedFile = encodeTeXUnderscores(newFile, escape: fileEscape)
                        if formattedFile != fileEntry {
                            appendEdit(start: fileSpan.start, end: fileSpan.end, oldTarget: fileEntry, newTarget: formattedFile, at: commandLine)
                        }
                    }
                }

            case .texInclude, .subfile, .plainInput, .graphics, .bibResource, .directFile, .tableFile, .unspacedFile, .csvTable, .pdfInclude, .mintedFile, .svg,
                 .documentClass, .bibliographyStyle:
                guard var (trimStart, trimEnd) = trimTeXArgument(from: contentStart, to: contentEnd, bytes: bytes) else { continue }
                // `\input{"my file"}`: TeX reads the name between the quotes.
                if trimEnd - trimStart >= 2, bytes[trimStart] == 34, bytes[trimEnd - 1] == 34 {
                    trimStart += 1
                    trimEnd -= 1
                }
                if trimStart < trimEnd {
                    let target = String(decoding: bytes[trimStart..<trimEnd], as: UTF8.self)
                    // `\documentclass[../main.tex]{subfiles}`: rewrite the main file path in the option.
                    if command == "documentclass", target == "subfiles", optionsEnd > optionsStart {
                        let optOpen = skipWhitespaceAndComments(after: optionsStart, bytes: bytes)
                        if optOpen < optionsEnd, bytes[optOpen] == 91 {
                            var optClose = optionsEnd - 1
                            while optClose > optOpen, bytes[optClose] != 93 { optClose -= 1 }
                            if optClose > optOpen,
                               var (optTrimStart, optTrimEnd) = trimTeXArgument(from: optOpen + 1, to: optClose, bytes: bytes) {
                                if optTrimEnd - optTrimStart >= 2, bytes[optTrimStart] == 34, bytes[optTrimEnd - 1] == 34 {
                                    optTrimStart += 1
                                    optTrimEnd -= 1
                                }
                                if optTrimStart < optTrimEnd {
                                    let optTarget = String(decoding: bytes[optTrimStart..<optTrimEnd], as: UTF8.self)
                                    if let replacement = rewriteEscaped(optTarget, rewriteSubfilesOption) {
                                        appendEdit(start: optTrimStart, end: optTrimEnd, oldTarget: optTarget, newTarget: replacement, at: commandLine)
                                    }
                                }
                            }
                        }
                    }
                    guard let (decoded, escape) = decodeTeXUnderscores(target) else { continue }
                    if kind == .graphics, let (stem, rest) = bracedStem(decoded) {
                        if let replacement = rewrite(stem + rest, kind, nameStart - 1) {
                            let end = rest.isEmpty ? replacement.endIndex : replacement.lastIndex(of: ".") ?? replacement.endIndex
                            let formatted = "{\(encodeTeXUnderscores(String(replacement[..<end]), escape: escape))}\(encodeTeXUnderscores(String(replacement[end...]), escape: escape))"
                            if formatted != target {
                                appendEdit(
                                    start: trimStart, end: trimEnd, oldTarget: target,
                                    newTarget: formatted, at: commandLine
                                )
                            }
                        }
                        continue
                    }
                    if let replacement = rewrite(decoded, kind, nameStart - 1) {
                        let formatted = encodeTeXUnderscores(replacement, escape: escape)
                        if formatted != target {
                            if command == "include", replacement.hasPrefix("../"), !decoded.hasPrefix("../") {
                                onOutsideInclude()
                            }
                            appendEdit(start: trimStart, end: trimEnd, oldTarget: target, newTarget: formatted, at: commandLine)
                        }
                    }
                }

            case let .keyValueFile(keyName, _):
                var entryStart = contentStart
                var cursor = contentStart
                var depth = 0
                while cursor <= contentEnd {
                    if cursor < contentEnd {
                        if bytes[cursor] == 92 { cursor = min(cursor + 2, contentEnd); continue }
                        if bytes[cursor] == 37 {
                            cursor = min(TeXSourceScan.contentEnd(bytes, from: cursor), contentEnd)
                            cursor = min(cursor + TeXSourceScan.lineBreakLength(bytes, at: cursor), contentEnd)
                            continue
                        }
                        if bytes[cursor] == 123 { depth += 1; cursor += 1; continue }
                        if bytes[cursor] == 125 { depth = max(0, depth - 1); cursor += 1; continue }
                    }
                    if cursor == contentEnd || (depth == 0 && bytes[cursor] == 44) {
                        var eq: Int?
                        var k = entryStart
                        var d = 0
                        while k < cursor, eq == nil {
                            if bytes[k] == 92 { k = min(k + 2, cursor); continue }
                            if bytes[k] == 123 { d += 1 }
                            else if bytes[k] == 125 { d = max(0, d - 1) }
                            else if bytes[k] == 61, d == 0 { eq = k }
                            k += 1
                        }
                        if let eq,
                           let (keyStart, keyEnd) = trimTeXArgument(from: entryStart, to: eq, bytes: bytes),
                           String(decoding: bytes[keyStart..<keyEnd], as: UTF8.self) == keyName,
                           var (valStart, valEnd) = trimTeXArgument(from: eq + 1, to: cursor, bytes: bytes) {
                            if valEnd - valStart >= 2,
                               (bytes[valStart] == 123 && bytes[valEnd - 1] == 125)
                                || (bytes[valStart] == 34 && bytes[valEnd - 1] == 34) {
                                valStart += 1
                                valEnd -= 1
                            }
                            if valStart < valEnd {
                                let target = String(decoding: bytes[valStart..<valEnd], as: UTF8.self)
                                if let replacement = rewriteEscaped(target, { rewrite($0, kind, nameStart - 1) }) {
                                    appendEdit(start: valStart, end: valEnd, oldTarget: target, newTarget: replacement, at: commandLine)
                                }
                            }
                        }
                        entryStart = cursor + 1
                    }
                    cursor += 1
                }

            case .plot:
                continue
            }
        }
        return edits
    }

    /// Decodes TeX underscore escapes (`\_` and `\string_`) in a path argument.
    /// Returns `nil` if `raw` contains any other backslash/macro sequence so
    /// callers never rewrite paths with unknown macros. Also returns the escape
    /// sequence used (if any) so rewrites preserve it.
    static func decodeTeXUnderscores(_ raw: String) -> (decoded: String, escape: String?)? {
        guard raw.contains("\\") else { return (raw, nil) }
        var out = ""
        out.reserveCapacity(raw.count)
        var style: String?
        var rest = raw[...]
        while let slash = rest.firstIndex(of: "\\") {
            out.append(contentsOf: rest[..<slash])
            let after = rest[rest.index(after: slash)...]
            if after.hasPrefix("_") {
                out.append("_")
                if style == nil { style = "\\_" }
                rest = after.dropFirst()
            } else if after.hasPrefix("string") {
                let afterString = after.dropFirst(6)
                let trimmed = afterString.drop { $0 == " " || $0 == "\t" }
                if trimmed.hasPrefix("_") {
                    out.append("_")
                    style = "\\string_"
                    rest = trimmed.dropFirst()
                } else {
                    return nil
                }
            } else {
                return nil
            }
        }
        out.append(contentsOf: rest)
        return (out, style)
    }

    private static func encodeTeXUnderscores(_ path: String, escape: String?) -> String {
        guard let escape else { return path }
        return path.replacingOccurrences(of: "_", with: escape)
    }

    /// The project-relative path `target` names from `baseDirectory`, or nil when it climbs above the project.
    private static func resolve(_ target: String, relativeTo baseDirectory: String) -> String? {
        let combined = baseDirectory.isEmpty ? target : baseDirectory + "/" + target
        var out: [Substring] = []
        for part in combined.split(separator: "/") where part != "." {
            if part == ".." {
                guard !out.isEmpty else { return nil }
                out.removeLast()
            } else {
                out.append(part)
            }
        }
        return out.joined(separator: "/")
    }

    private static func formatReplacement(_ fullPath: String, relativeTo baseDirectory: String, dotSlash: Bool) -> String {
        let rel = WorkspacePathRules.relativePath(fromDirectory: baseDirectory, to: fullPath)
        if dotSlash && !rel.hasPrefix("../") && !rel.hasPrefix("./") {
            return "./" + rel
        }
        return rel
    }

    private static func utf16Offset(in source: String, utf8Offset: Int) -> Int {
        let index = source.utf8.index(source.startIndex, offsetBy: utf8Offset)
        return source.utf16.distance(from: source.startIndex, to: index)
    }

    private static func isLetter<Unit: UnsignedInteger>(_ unit: Unit) -> Bool {
        (unit >= 65 && unit <= 90) || (unit >= 97 && unit <= 122)
    }

    private static func isWhitespace(_ byte: UInt8) -> Bool {
        byte == 32 || byte == 9 || byte == 10 || byte == 13
    }

    /// `{fig.v1}.pdf`, which keeps a dotted figure name whole: the name in
    /// the braces and the extension after them.
    private static func bracedStem(_ name: String) -> (stem: String, rest: String)? {
        guard name.hasPrefix("{"), let close = name.firstIndex(of: "}") else { return nil }
        let stem = name[name.index(after: name.startIndex)..<close]
        let rest = name[name.index(after: close)...]
        guard !stem.contains("{"), !rest.contains(where: { "{}".contains($0) }), rest.isEmpty || rest.hasPrefix(".") else { return nil }
        return (String(stem), String(rest))
    }

    /// Mirrors Rust `workspace_ops::input_argument_start`: skips spaces, tabs,
    /// and `%` comments across at most one blank-free line break.
    private static func inputArgumentStart(_ bytes: [UInt8], from at: Int) -> Int {
        var cursor = at
        var nextLine = false
        while cursor < bytes.count {
            while cursor < bytes.count, bytes[cursor] == 32 || bytes[cursor] == 9 { cursor += 1 }
            if cursor < bytes.count, bytes[cursor] == 37 { // %
                cursor = TeXSourceScan.contentEnd(bytes, from: cursor)
            } else if nextLine {
                break
            }
            let lineBreak = TeXSourceScan.lineBreakLength(bytes, at: cursor)
            guard lineBreak > 0 else { break }
            cursor += lineBreak
            nextLine = true
        }
        return cursor
    }

    /// Trims leading and trailing ASCII whitespace and `%` comments inside
    /// `start..<end`. Returns `nil` when empty or when a `%` comment joins
    /// tokens across lines (e.g. `refs%\n2`), leaving comment-joined names
    /// untouched. Escaped `\%` is skipped as part of the token.
    private static func trimTeXArgument(from start: Int, to end: Int, bytes: [UInt8]) -> (start: Int, end: Int)? {
        let trimStart = min(skipWhitespaceAndComments(after: start, bytes: bytes), end)
        guard trimStart < end else { return nil }
        var scan = trimStart
        var pct: Int?
        while scan < end {
            if bytes[scan] == 92 {
                scan = min(scan + 2, end)
                continue
            }
            if bytes[scan] == 37 {
                pct = scan
                break
            }
            scan += 1
        }
        var trimEnd: Int
        if let pct {
            guard skipWhitespaceAndComments(after: pct, bytes: bytes) >= end else { return nil }
            trimEnd = pct
        } else {
            trimEnd = end
        }
        while trimEnd > trimStart, isWhitespace(bytes[trimEnd - 1]) { trimEnd -= 1 }
        guard trimStart < trimEnd else { return nil }
        return (trimStart, trimEnd)
    }

    private static func skipWhitespaceAndComments(after start: Int, bytes: [UInt8]) -> Int {
        var cursor = start
        while cursor < bytes.count {
            if isWhitespace(bytes[cursor]) {
                cursor += 1
            } else if bytes[cursor] == 37 { // %
                cursor = TeXSourceScan.contentEnd(bytes, from: cursor)
                cursor += TeXSourceScan.lineBreakLength(bytes, at: cursor)
            } else {
                break
            }
        }
        return cursor
    }

    /// What the word after `\addplot3+[…]` reads as a file, and where that word ends.
    private static func plotSource(after start: Int, bytes: [UInt8]) -> (kind: CommandKind, end: Int)? {
        var cursor = start
        if cursor < bytes.count, bytes[cursor] == 51 { cursor += 1 }
        cursor = skipWhitespaceAndComments(after: cursor, bytes: bytes)
        if cursor < bytes.count, bytes[cursor] == 43 { cursor += 1 }
        cursor = skipOptionalArguments(after: cursor, bytes: bytes)
        cursor = skipWhitespaceAndComments(after: cursor, bytes: bytes)
        let word = cursor
        while cursor < bytes.count, isLetter(bytes[cursor]) { cursor += 1 }
        return plotSources[String(decoding: bytes[word..<cursor], as: UTF8.self)].map { ($0, cursor) }
    }

    /// Past the options `[…]`: each ends at the first `]` outside braces, as TeX reads `[alt={a [b] c}]`.
    private static func skipOptionalArguments(after start: Int, bytes: [UInt8]) -> Int {
        var index = start
        while true {
            var cursor = skipWhitespaceAndComments(after: index, bytes: bytes)
            guard cursor < bytes.count, bytes[cursor] == 91 else { return index }
            cursor += 1
            var depth = 0
            while cursor < bytes.count, depth > 0 || bytes[cursor] != 93 {
                if bytes[cursor] == 37 { // % comment through end of line
                    cursor = TeXSourceScan.contentEnd(bytes, from: cursor)
                    cursor += TeXSourceScan.lineBreakLength(bytes, at: cursor)
                    continue
                }
                if bytes[cursor] == 92 {
                    cursor += 1
                    if cursor < bytes.count { cursor += 1 }
                    continue
                }
                if bytes[cursor] == 123 { depth += 1 }
                else if bytes[cursor] == 125 {
                    depth -= 1
                    if depth < 0 { return index }
                }
                cursor += 1
            }
            guard cursor < bytes.count else { return index }
            index = cursor + 1
        }
    }

    /// Past a Beamer overlay spec `<…>` on its line after optional whitespace, or `start`.
    private static func skipOverlay(after start: Int, bytes: [UInt8]) -> Int {
        let cursor = skipWhitespaceAndComments(after: start, bytes: bytes)
        guard cursor < bytes.count, bytes[cursor] == 60,
              let close = bytes[cursor..<TeXSourceScan.contentEnd(bytes, from: cursor)].firstIndex(of: 62) else { return start }
        return close + 1
    }

    private static func parseGroup(after start: Int, bytes: [UInt8]) -> (contentStart: Int, contentEnd: Int, end: Int)? {
        var index = skipWhitespaceAndComments(after: start, bytes: bytes)
        guard index < bytes.count, bytes[index] == 123 else { return nil }
        let contentStart = index + 1
        var depth = 1
        index = contentStart
        while index < bytes.count, depth > 0 {
            if bytes[index] == 37 { // % comment through end of line
                index = TeXSourceScan.contentEnd(bytes, from: index)
                index += TeXSourceScan.lineBreakLength(bytes, at: index)
                continue
            }
            if bytes[index] == 92 {
                index += 1
                if index < bytes.count { index += 1 }
                continue
            }
            if bytes[index] == 123 { depth += 1 }
            else if bytes[index] == 125 { depth -= 1 }
            index += 1
        }
        guard depth == 0 else { return nil }
        return (contentStart, index - 1, index)
    }
}

public enum WorkspaceConflictChoice: Equatable, Sendable {
    case keepBoth
    case replace
    case skip
    case cancel
}

public struct WorkspaceTransferSource: Equatable, Sendable {
    public let sourcePath: String
    public let name: String
    public let isDirectory: Bool

    public init(sourcePath: String, name: String, isDirectory: Bool) {
        self.sourcePath = sourcePath
        self.name = name
        self.isDirectory = isDirectory
    }
}

public struct WorkspaceTransferPlan: Equatable, Sendable {
    public struct Item: Equatable, Sendable {
        public let sourcePath: String
        public let destinationPath: String
        public let isDirectory: Bool
        public let replacesExisting: Bool

        public init(sourcePath: String, destinationPath: String, isDirectory: Bool, replacesExisting: Bool) {
            self.sourcePath = sourcePath
            self.destinationPath = destinationPath
            self.isDirectory = isDirectory
            self.replacesExisting = replacesExisting
        }
    }

    public let items: [Item]
    public let cancelled: Bool

    public init(items: [Item], cancelled: Bool) {
        self.items = items
        self.cancelled = cancelled
    }
}

public enum WorkspaceTransferPlanner {
    public static func plan(
        sources: [WorkspaceTransferSource],
        destinationDirectory: String,
        existingDestinationNames: Set<String>,
        caseInsensitive: Bool = true,
        protectedPaths: [String]? = nil,
        resolveConflict: (String) -> WorkspaceConflictChoice
    ) -> WorkspaceTransferPlan {
        // Replace never takes a source with it (`docs/docs` dropped on the folder `docs`
        // holding it): such a conflict is skipped. `protectedPaths` are the sources in the
        // destination's terms when `sourcePath` is not (a Finder drop from inside the project).
        let protected = protectedPaths ?? sources.map(\.sourcePath)
        var taken = existingDestinationNames
        var takenNormalized = Set(caseInsensitive ? taken.map(\.foldedFileName) : Array(taken))
        var reservedByTransfer = Set<String>()
        var planned: [WorkspaceTransferPlan.Item] = []

        for (index, source) in sources.enumerated() {
            let key = caseInsensitive ? source.name.foldedFileName : source.name
            if takenNormalized.contains(key) {
                switch resolveConflict(source.name) {
                case .keepBoth:
                    let remainingNames = Set(sources[(index + 1)...].map(\.name))
                    let unique = WorkspacePathRules.uniqueConflictName(
                        for: source.name,
                        isDirectory: source.isDirectory,
                        existingNames: taken.union(remainingNames),
                        caseInsensitive: caseInsensitive
                    )
                    let uniqueKey = caseInsensitive ? unique.foldedFileName : unique
                    taken.insert(unique)
                    takenNormalized.insert(uniqueKey)
                    reservedByTransfer.insert(uniqueKey)
                    planned.append(.init(
                        sourcePath: source.sourcePath,
                        destinationPath: WorkspacePathRules.join(directory: destinationDirectory, name: unique),
                        isDirectory: source.isDirectory,
                        replacesExisting: false
                    ))
                case .replace:
                    let destination = WorkspacePathRules.join(directory: destinationDirectory, name: source.name)
                    if reservedByTransfer.contains(key) || WorkspacePathRules.replacingEndangersSource(
                        destination, sourcePaths: protected, caseInsensitive: caseInsensitive
                    ) { continue }
                    reservedByTransfer.insert(key)
                    planned.append(.init(
                        sourcePath: source.sourcePath,
                        destinationPath: destination,
                        isDirectory: source.isDirectory,
                        replacesExisting: true
                    ))
                case .skip:
                    continue
                case .cancel:
                    return WorkspaceTransferPlan(items: [], cancelled: true)
                }
            } else {
                taken.insert(source.name)
                takenNormalized.insert(key)
                reservedByTransfer.insert(key)
                planned.append(.init(
                    sourcePath: source.sourcePath,
                    destinationPath: WorkspacePathRules.join(directory: destinationDirectory, name: source.name),
                    isDirectory: source.isDirectory,
                    replacesExisting: false
                ))
            }
        }
        return WorkspaceTransferPlan(items: planned, cancelled: false)
    }
}
