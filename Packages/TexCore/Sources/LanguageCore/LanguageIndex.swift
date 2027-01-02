public enum CoordinateMapError: Error, Equatable, Sendable {
    case invalidUTF8Offset(Int)
    case invalidUTF16Offset(Int)
    case invalidPosition(TextPosition)
}

public struct TextPosition: Hashable, Codable, Sendable {
    public let line: Int
    public let column: Int

    public init(line: Int, column: Int) {
        self.line = line
        self.column = column
    }
}

public struct UnicodeCoordinateMap: Hashable, Codable, Sendable {
    private struct Boundary: Hashable, Codable, Sendable {
        let utf8: Int
        let utf16: Int
        let position: TextPosition
    }

    public let utf8Count: Int
    public let utf16Count: Int
    private let boundaries: [Boundary]

    public init(_ source: String) {
        var result: [Boundary] = []
        var utf8 = 0
        var utf16 = 0
        var line = 0
        var column = 0
        result.append(Boundary(utf8: 0, utf16: 0, position: TextPosition(line: 0, column: 0)))

        for character in source {
            let text = String(character)
            utf8 += text.utf8.count
            utf16 += text.utf16.count
            if text == "\r\n" {
                line += 1
                column = 0
            } else {
                for scalar in text.unicodeScalars {
                    if scalar == "\n" || scalar == "\r" {
                        line += 1
                        column = 0
                    } else {
                        column += scalar.utf16.count
                    }
                }
            }
            result.append(Boundary(utf8: utf8, utf16: utf16, position: TextPosition(line: line, column: column)))
        }
        self.utf8Count = utf8
        self.utf16Count = utf16
        self.boundaries = result
    }

    public func utf16Offset(forUTF8Offset offset: Int) throws -> Int {
        guard let boundary = boundaries.first(where: { $0.utf8 == offset }) else {
            throw CoordinateMapError.invalidUTF8Offset(offset)
        }
        return boundary.utf16
    }

    public func utf8Offset(forUTF16Offset offset: Int) throws -> Int {
        guard let boundary = boundaries.first(where: { $0.utf16 == offset }) else {
            throw CoordinateMapError.invalidUTF16Offset(offset)
        }
        return boundary.utf8
    }

    public func position(forUTF8Offset offset: Int) throws -> TextPosition {
        guard let boundary = boundaries.first(where: { $0.utf8 == offset }) else {
            throw CoordinateMapError.invalidUTF8Offset(offset)
        }
        return boundary.position
    }

    public func position(forUTF16Offset offset: Int) throws -> TextPosition {
        guard let boundary = boundaries.first(where: { $0.utf16 == offset }) else {
            throw CoordinateMapError.invalidUTF16Offset(offset)
        }
        return boundary.position
    }

    public func utf8Offset(for position: TextPosition) throws -> Int {
        guard position.line >= 0, position.column >= 0,
              let boundary = boundaries.first(where: { $0.position == position }) else {
            throw CoordinateMapError.invalidPosition(position)
        }
        return boundary.utf8
    }

    public func utf16Offset(for position: TextPosition) throws -> Int {
        guard position.line >= 0, position.column >= 0,
              let boundary = boundaries.first(where: { $0.position == position }) else {
            throw CoordinateMapError.invalidPosition(position)
        }
        return boundary.utf16
    }
}

public struct SourceLocation: Hashable, Codable, Sendable {
    public let sourceID: String
    public let range: SourceRange

    public init(sourceID: String, range: SourceRange) {
        self.sourceID = sourceID
        self.range = range
    }
}

public struct IncludeRecord: Hashable, Codable, Sendable {
    public let target: String
    public let range: SourceRange

    public init(target: String, range: SourceRange) throws {
        guard !target.isEmpty else { throw LanguageCoreError.emptySourceIdentifier }
        self.target = target
        self.range = range
    }
}

public struct BibTeXEntry: Hashable, Codable, Sendable {
    public let type: String
    public let key: String
    public let range: SourceRange
    public var title: String?
    public var author: String?
    public var year: String?
    /// `Family` or `Family et al.`, read while the author value still had
    /// its braces (`{World Health Organization}` is one name).
    public var authorShort: String?

    public init(
        type: String, key: String, range: SourceRange,
        title: String? = nil, author: String? = nil, year: String? = nil
    ) throws {
        guard !type.isEmpty, !key.isEmpty else { throw LanguageCoreError.emptySourceIdentifier }
        self.type = type
        self.key = key
        self.range = range
        self.title = title
        self.author = author
        self.year = year
    }

    /// Every whitespace-separated query word occurs, ignoring case, in the
    /// key, title, author or year.
    public func matches(_ query: String) -> Bool {
        let haystack = [key, title, author, year].compactMap { $0 }.map { $0.lowercased() }.joined(separator: "\n")
        return query.lowercased().split(whereSeparator: \.isWhitespace).allSatisfy { haystack.contains($0) }
    }
}

public enum LanguageDiagnostic: Hashable, Codable, Sendable {
    case malformedGroup(sourceID: String, command: String, range: SourceRange)
    case duplicateLabel(key: String, definitions: [SourceLocation])
    case duplicateCitation(key: String, definitions: [SourceLocation])
    case missingLabel(key: String, use: SourceLocation)
    case missingCitation(key: String, use: SourceLocation)
    case includeCycle([String])
}

public enum MinimapRangeKind: String, Hashable, Codable, Sendable {
    case outline
    case include
    case definition
    case use
    case bibliography
}

public struct MinimapRange: Hashable, Codable, Sendable {
    public let kind: MinimapRangeKind
    public let range: SourceRange

    public init(kind: MinimapRangeKind, range: SourceRange) {
        self.kind = kind
        self.range = range
    }
}

public enum CompletionKind: String, Hashable, Codable, Sendable {
    case command
    case label
    case citation
    case environment
    case file
    case package
}

public struct LanguageCompletion: Hashable, Codable, Sendable {
    public let text: String
    public let kind: CompletionKind
    public let detail: String?

    public init(text: String, kind: CompletionKind, detail: String? = nil) {
        self.text = text
        self.kind = kind
        self.detail = detail
    }
}

public struct LanguageFileSnapshot: Hashable, Codable, Sendable {
    public let revision: SnapshotRevision
    public let source: String
    public let dialect: TeXDialect
    public let tokens: [LanguageToken]
    public let outline: [OutlineRecord]
    public let includes: [IncludeRecord]
    public let references: [ReferenceRecord]
    public let bibliography: [BibTeXEntry]
    public let minimapRanges: [MinimapRange]
    public let diagnostics: [LanguageDiagnostic]
    /// `\\bibliography{…}` / `\\addbibresource{…}` targets as written.
    public let bibliographyResources: [String]
    /// The branches of each `\if…\else…\fi`: TeX runs one of them.
    public let conditionalBranches: [[SourceRange]]
    /// UTF-8 ranges skipped by TeX. Navigation still indexes their file links.
    public let inactiveBranches: [Range<Int>]
    /// Labels exist that no `\label{key}` in the text shows: a macro makes
    /// them from its arguments, or another document does (`xr`).
    public let definesHiddenLabels: Bool
    /// Where `\end{document}` or `\endinput` ends active text in this file.
    let documentEnd: Int?
    /// `\zlabel` keys, visible only to `\z*` reference commands.
    let zrefLabels: [ReferenceRecord]
    let definesHiddenZrefLabels: Bool
    let loadsBiblatex: Bool
    let bibtexBackend: Bool
    /// Biblatex `ids={…}` aliases declared in this `.bib` file.
    let entryAliases: [String]

    public var sourceID: String { revision.sourceID }
    public var coordinates: UnicodeCoordinateMap { UnicodeCoordinateMap(source) }

    public init(
        sourceID: String,
        revision: UInt64,
        source: String,
        dialect: TeXDialect = .latex,
        includeTokens: Bool = true
    ) throws {
        self.revision = try SnapshotRevision(sourceID: sourceID, revision: revision, source: source)
        self.source = source
        self.dialect = dialect
        self.tokens = includeTokens ? DeterministicTeXLexer.tokenize(source, dialect: dialect) : []
        let parsed = try LanguageParser.parse(sourceID: sourceID, source: source, dialect: dialect)
        self.outline = parsed.outline
        self.includes = parsed.includes
        self.references = parsed.references
        self.bibliography = parsed.bibliography
        self.diagnostics = parsed.diagnostics
        self.bibliographyResources = parsed.bibliographyResources
        self.conditionalBranches = parsed.conditionalBranches
        self.inactiveBranches = parsed.inactiveBranches
        self.definesHiddenLabels = parsed.definesHiddenLabels
        self.documentEnd = parsed.documentEnd
        self.zrefLabels = parsed.zrefLabels
        self.definesHiddenZrefLabels = parsed.definesHiddenZrefLabels
        self.loadsBiblatex = parsed.loadsBiblatex
        self.bibtexBackend = parsed.bibtexBackend
        self.entryAliases = parsed.entryAliases
        self.minimapRanges = parsed.minimap.sorted {
            ($0.range.utf8Offset, $0.range.utf8Length, $0.kind.rawValue) <
            ($1.range.utf8Offset, $1.range.utf8Length, $1.kind.rawValue)
        }
    }
}

public struct ProjectOutlineRecord: Hashable, Codable, Sendable {
    public let sourceID: String
    public let record: OutlineRecord

    public init(sourceID: String, record: OutlineRecord) {
        self.sourceID = sourceID
        self.record = record
    }
}

public struct ProjectLanguageIndex: Hashable, Codable, Sendable {
    public let snapshots: [String: LanguageFileSnapshot]

    public init(snapshots: [LanguageFileSnapshot] = []) throws {
        var result: [String: LanguageFileSnapshot] = [:]
        for snapshot in snapshots.sorted(by: { $0.sourceID < $1.sourceID }) {
            if let current = result[snapshot.sourceID], current.revision != snapshot.revision {
                throw LanguageCoreError.staleResult(expected: current.revision, actual: snapshot.revision)
            }
            result[snapshot.sourceID] = snapshot
        }
        self.snapshots = result
    }

    private init(validated snapshots: [String: LanguageFileSnapshot]) {
        self.snapshots = snapshots
    }

    public func replacing(_ snapshot: LanguageFileSnapshot) throws -> ProjectLanguageIndex {
        if let current = snapshots[snapshot.sourceID] {
            if current.revision == snapshot.revision { return self }
            guard snapshot.revision.revision > current.revision.revision else {
                throw LanguageCoreError.staleResult(expected: current.revision, actual: snapshot.revision)
            }
        }
        var result = snapshots
        result[snapshot.sourceID] = snapshot
        return ProjectLanguageIndex(validated: result)
    }

    public func snapshot(sourceID: String, revision: SnapshotRevision) throws -> LanguageFileSnapshot {
        guard let snapshot = snapshots[sourceID] else {
            throw LanguageCoreError.staleResult(expected: revision, actual: revision)
        }
        guard snapshot.revision == revision else {
            throw LanguageCoreError.staleResult(expected: snapshot.revision, actual: revision)
        }
        return snapshot
    }

    public var references: [(sourceID: String, record: ReferenceRecord)] {
        snapshots.keys.sorted().flatMap { sourceID in
            snapshots[sourceID]!.references.map { (sourceID, $0) }
        }
    }

    public var bibliography: [(sourceID: String, entry: BibTeXEntry)] {
        snapshots.keys.sorted().flatMap { sourceID in
            snapshots[sourceID]!.bibliography.map { (sourceID, $0) }
        }
    }

    public var diagnostics: [LanguageDiagnostic] {
        var result = snapshots.keys.sorted().flatMap { snapshots[$0]!.diagnostics }
        var labels: [String: [SourceLocation]] = [:]
        var citations: [String: [SourceLocation]] = [:]
        var labelUses: [(String, SourceLocation)] = []
        var citationUses: [(String, SourceLocation)] = []
        var zrefLabels: Set<String> = []
        let biber = snapshots.values.contains { $0.loadsBiblatex } && !snapshots.values.contains { $0.bibtexBackend }
        var exactCitationKeys: Set<String> = []
        var foldedBibKeys: [String: Set<String>] = [:]

        for sourceID in snapshots.keys.sorted() {
            let snapshot = snapshots[sourceID]!
            let activeLimit = snapshot.documentEnd
            func isActive(_ offset: Int) -> Bool {
                activeLimit.map { offset < $0 } ?? true
            }
            for record in snapshot.zrefLabels where isActive(record.range.utf8Offset) {
                zrefLabels.insert(record.key)
            }
            for record in snapshot.references where isActive(record.range.utf8Offset) {
                let location = SourceLocation(sourceID: sourceID, range: record.range)
                switch record.kind {
                case .label: labels[record.key, default: []].append(location)
                case .reference: labelUses.append((record.key, location))
                case .citation: citationUses.append((record.key, location))
                case .bibliographyEntry:
                    citations[record.key, default: []].append(location)
                    exactCitationKeys.insert(record.key)
                }
            }
            for entry in snapshot.bibliography {
                citations[entry.key, default: []].append(SourceLocation(sourceID: sourceID, range: entry.range))
                exactCitationKeys.insert(entry.key)
                if !biber {
                    foldedBibKeys[entry.key.lowercased(), default: []].insert(entry.key)
                }
            }
            if biber {
                exactCitationKeys.formUnion(snapshot.entryAliases)
            }
        }
        for key in labels.keys.sorted() where labels[key]!.count > 1 {
            let definitions = labels[key]!
            let clashing = definitions.filter { one in definitions.contains { $0 != one && !areAlternatives($0, one) } }
            if !clashing.isEmpty { result.append(.duplicateLabel(key: key, definitions: clashing)) }
        }
        for key in citations.keys.sorted() where citations[key]!.count > 1 {
            result.append(.duplicateCitation(key: key, definitions: citations[key]!))
        }
        // Labels that packages write to the .aux (lastpage) never appear in source.
        let packageLabels: Set<String> = ["LastPage", "LastPages", "VeryLastPage"]
        let hiddenLabels = snapshots.values.contains(where: \.definesHiddenLabels)
        let hiddenZrefLabels = snapshots.values.contains(where: \.definesHiddenZrefLabels)
        for (key, location) in labelUses.sorted(by: LanguageParser.keyLocationOrder) {
            let isZrefUse: () -> Bool = {
                guard hiddenZrefLabels || zrefLabels.contains(key),
                      let source = snapshots[location.sourceID]?.source else { return false }
                let bytes = Array(source.utf8)
                let off = location.range.utf8Offset
                return off + 1 < bytes.count && bytes[off] == 92 && bytes[off + 1] == 122
            }
            if !hiddenLabels && labels[key] == nil && !packageLabels.contains(key) && !isZrefUse() {
                result.append(.missingLabel(key: key, use: location))
            }
        }
        // A citation is only known missing when every bibliography the
        // project declares is in the index (one in TEXMF or a reference
        // manager's folder can hold any key), or, with none declared, when
        // \\bibitem entries are the bibliography.
        let bibliographyIDs = snapshots.values.filter { $0.dialect == .bibtex }.map(\.sourceID)
        let declared = snapshots.keys.sorted().flatMap { id in snapshots[id]!.bibliographyResources.map { (id, $0) } }
        let indexedBibliography = declared.allSatisfy { id, resource in
            let target = resource.hasSuffix(".bib") ? resource : resource + ".bib"
            let joined = Self.join(target, relativeTo: id, defaultExtension: "bib")
            return bibliographyIDs.contains { $0 == joined || $0 == target || $0.hasSuffix("/" + target) }
        }
        let canReportCitations = declared.isEmpty
            ? references.contains { $0.record.kind == .bibliographyEntry }
            : indexedBibliography
        var citedByCase: [String: Set<String>] = [:]
        if !biber {
            for (key, _) in citationUses {
                citedByCase[key.lowercased(), default: []].insert(key)
            }
        }
        for (key, location) in citationUses.sorted(by: LanguageParser.keyLocationOrder) where canReportCitations {
            if exactCitationKeys.contains(key) { continue }
            if !biber {
                let folded = key.lowercased()
                if foldedBibKeys[folded]?.count == 1, (citedByCase[folded]?.count ?? 0) <= 1 {
                    continue
                }
            }
            result.append(.missingCitation(key: key, use: location))
        }
        result.append(contentsOf: includeCycles().map(LanguageDiagnostic.includeCycle))
        return result
    }

    /// Whether TeX runs at most one of two definitions: they are in
    /// different branches of one conditional.
    private func areAlternatives(_ a: SourceLocation, _ b: SourceLocation) -> Bool {
        guard a.sourceID == b.sourceID, let snapshot = snapshots[a.sourceID] else { return false }
        return snapshot.conditionalBranches.contains { branches in
            func branch(_ location: SourceLocation) -> Int? {
                branches.firstIndex { $0.utf8Offset <= location.range.utf8Offset && location.range.utf8Offset < $0.endUTF8Offset }
            }
            guard let first = branch(a), let second = branch(b) else { return false }
            return first != second
        }
    }

    public func completions(prefix: String = "") -> [LanguageCompletion] {
        if prefix.hasPrefix("\\") {
            return LanguageIndex.commandCompletions(prefix: prefix)
        }
        var values: [LanguageCompletion] = []
        let normalized = prefix
        let labels = Set(references.filter { $0.record.kind == .label }.map { $0.record.key })
        let citations = Set(bibliography.map { $0.entry.key })
        values += labels.filter { $0.hasPrefix(normalized) }.map { LanguageCompletion(text: $0, kind: .label) }
        values += citations.filter { $0.hasPrefix(normalized) }.map { LanguageCompletion(text: $0, kind: .citation) }
        return values.sorted { ($0.text, $0.kind.rawValue) < ($1.text, $1.kind.rawValue) }
    }

    public func recursiveOutline(from sourceID: String) -> [ProjectOutlineRecord] {
        var result: [ProjectOutlineRecord] = []
        var active: Set<String> = []
        func visit(_ id: String) {
            guard let snapshot = snapshots[id], active.insert(id).inserted else { return }
            enum Event { case outline(OutlineRecord); case include(IncludeRecord) }
            var events = snapshot.outline.map(Event.outline) + snapshot.includes.map(Event.include)
            events.sort {
                func offset(_ event: Event) -> Int {
                    switch event { case .outline(let value): return value.range.utf8Offset; case .include(let value): return value.range.utf8Offset }
                }
                return offset($0) < offset($1)
            }
            for event in events {
                switch event {
                case .outline(let record): result.append(ProjectOutlineRecord(sourceID: id, record: record))
                case .include(let include): visit(resolve(include.target, from: id, root: sourceID))
                }
            }
            active.remove(id)
        }
        visit(sourceID)
        return result
    }

    private func includeCycles() -> [[String]] {
        var cycles: Set<[String]> = []
        var path: [String] = []
        var active: Set<String> = []
        func canonical(_ cycle: [String]) -> [String] {
            let body = Array(cycle.dropLast())
            guard !body.isEmpty else { return cycle }
            let rotations = body.indices.map { index in
                Array(body[index...]) + Array(body[..<index])
            }
            let best = rotations.min { $0.lexicographicallyPrecedes($1) }!
            return best + [best[0]]
        }
        func visit(_ id: String) {
            guard let snapshot = snapshots[id] else { return }
            let root = path.first ?? id
            if let index = path.firstIndex(of: id) {
                cycles.insert(canonical(Array(path[index...]) + [id]))
                return
            }
            guard active.insert(id).inserted else { return }
            path.append(id)
            for include in snapshot.includes.sorted(by: { ($0.range.utf8Offset, $0.target) < ($1.range.utf8Offset, $1.target) }) {
                visit(resolve(include.target, from: id, root: root))
            }
            path.removeLast()
            active.remove(id)
        }
        for id in snapshots.keys.sorted() { visit(id) }
        return cycles.sorted { $0.lexicographicallyPrecedes($1) }
    }

    /// TeX resolves `\\input` paths against the root document's directory;
    /// an include written relative to the including file is honoured when
    /// only that file exists in the index.
    func resolve(_ target: String, from sourceID: String, root: String) -> String {
        let fromRoot = Self.join(target, relativeTo: root)
        let fromIncluder = Self.join(target, relativeTo: sourceID)
        if snapshots[fromRoot] != nil { return fromRoot }
        if snapshots[fromIncluder] != nil { return fromIncluder }
        // TeX reads `name.tex` first and then `name` as written (`plot.tikz`).
        let hasExtension = (target.split(separator: "/").last ?? "").dropFirst().contains(".")
        return hasExtension ? Self.join(target, relativeTo: root, defaultExtension: nil) : fromRoot
    }

    static func join(_ target: String, relativeTo sourceID: String, defaultExtension: String? = "tex") -> String {
        var resolvedTarget = target
        if let defaultExtension, !resolvedTarget.hasSuffix("." + defaultExtension) { resolvedTarget += "." + defaultExtension }
        guard !resolvedTarget.hasPrefix("/") else { return resolvedTarget }
        let directory: String
        if let slash = sourceID.lastIndex(of: "/") {
            directory = String(sourceID[..<sourceID.index(after: slash)])
        } else {
            directory = ""
        }
        var components: [Substring] = []
        for component in (directory + resolvedTarget).split(separator: "/", omittingEmptySubsequences: false) {
            if component.isEmpty || component == "." { continue }
            if component == ".." {
                if !components.isEmpty { components.removeLast() }
            } else {
                components.append(component)
            }
        }
        let joined = components.map(String.init).joined(separator: "/")
        return directory.hasPrefix("/") ? "/" + joined : joined
    }
}

public enum LanguageIndex {
    /// Canonical TeX/e-TeX/pdfTeX/XeTeX/LuaTeX conditional primitives that TeX
    /// counts lexically even when skipping a false branch, regardless of preceding operands.
    public static let texConditionalPrimitives: Set<String> = [
        "if", "ifcat", "ifnum", "ifdim", "ifodd", "ifvmode", "ifhmode", "ifmmode",
        "ifinner", "ifvoid", "ifhbox", "ifvbox", "ifx", "ifeof", "iftrue",
        "iffalse", "ifcase", "ifdefined", "ifcsname", "iffontchar", "ifincsname",
        "ifpdfprimitive", "ifpdfabsnum", "ifpdfabsdim",
        "ifprimitive", "ifabsnum", "ifabsdim", "ifcondition",
    ]

    /// The `@entry` records of a .bib text — the sidebar and `\cite` key
    /// source, without tokenizing the file like `LanguageFileSnapshot`.
    public static func bibliographyEntries(in source: String) -> [BibTeXEntry] {
        (try? LanguageParser.parse(sourceID: "bibliography", source: source, dialect: .bibtex))?.bibliography ?? []
    }

    /// Built-in, symbol, package and project commands matching `prefix`
    /// (with or without its leading `\`), sorted, each with its `\`.
    public static func commandCompletions(
        prefix: String = "",
        vocabulary: CompletionVocabulary = CompletionVocabulary()
    ) -> [LanguageCompletion] {
        let normalized = prefix.hasPrefix("\\") ? String(prefix.dropFirst()) : prefix
        return CommandCatalogue.commands(for: vocabulary).filter { $0.hasPrefix(normalized) }.sorted().map {
            LanguageCompletion(text: "\\" + $0, kind: .command)
        }
    }
}

enum LanguageParser {
    struct Parsed {
        var outline: [OutlineRecord] = []
        var includes: [IncludeRecord] = []
        var references: [ReferenceRecord] = []
        var bibliography: [BibTeXEntry] = []
        var minimap: [MinimapRange] = []
        var diagnostics: [LanguageDiagnostic] = []
        var bibliographyResources: [String] = []
        var conditionalBranches: [[SourceRange]] = []
        var inactiveBranches: [Range<Int>] = []
        var definesHiddenLabels = false
        var documentEnd: Int?
        var zrefLabels: [ReferenceRecord] = []
        var definesHiddenZrefLabels = false
        var loadsBiblatex = false
        var bibtexBackend = false
        var entryAliases: [String] = []
    }

    private static let branchArgumentCommands: [(String, Int)] = [
        ("iftoggle", 1), ("nottoggle", 1), ("ifbool", 1), ("notbool", 1), ("ifboolexpr", 1),
        ("ifthenelse", 1), ("IfFileExists", 1), ("ifstrequal", 2),
    ]

    static let multiKeyReferenceCommands: Set<String> = [
        "cref", "Cref", "cpageref", "Cpageref", "labelcref", "labelcpageref",
        "namecref", "nameCref", "lcnamecref", "namecrefs", "nameCrefs", "lcnamecrefs",
        "zcref", "zcpageref",
    ]

    static func keyLocationOrder(_ lhs: (String, SourceLocation), _ rhs: (String, SourceLocation)) -> Bool {
        (lhs.0, lhs.1.sourceID, lhs.1.range.utf8Offset) < (rhs.0, rhs.1.sourceID, rhs.1.range.utf8Offset)
    }

    /// `readsInactive` also records what `\iffalse … \fi` hides from TeX.
    static func parse(sourceID: String, source: String, dialect: TeXDialect, readsInactive: Bool = false) throws -> Parsed {
        dialect == .bibtex ? try parseBibTeX(sourceID: sourceID, source: source)
            : try parseLaTeX(sourceID: sourceID, source: source, readsInactive: readsInactive)
    }

    private static func parseLaTeX(sourceID: String, source: String, readsInactive: Bool) throws -> Parsed {
        let bytes = Array(source.utf8)
        var result = Parsed()
        var index = 0
        var verbatimNames = TeXSourceScan.verbatimEnvironments
        var printedLabels = printedLabelEnvironments
        // (start, end) of a verbatim body after the options of its `\begin`.
        var verbatimBody: (start: Int, end: Int)?
        // The open conditionals: their finished branches and where the current one starts.
        var conditionals: [(branches: [SourceRange], start: Int, isTrue: Bool)] = []
        // Parse a skipped branch separately so its declarations cannot affect live diagnostics.
        var inactive: (end: Int, before: Parsed, verbatim: Set<String>, printed: Set<String>, braces: Int)?
        var braces = 0
        var environments = 0
        var document: (braces: Int, conditionals: Int)?
        // Macro definitions: their bodies are not document content.
        let definitionCommands: Set<String> = [
            "newcommand", "renewcommand", "providecommand", "DeclareRobustCommand",
            "NewDocumentCommand", "RenewDocumentCommand", "ProvideDocumentCommand", "DeclareDocumentCommand",
            "newenvironment", "renewenvironment", "NewDocumentEnvironment", "RenewDocumentEnvironment",
            "def", "gdef", "edef", "xdef", "let",
        ]
        let sectioning: [String: (OutlineKind, Int)] = [
            "part": (.part, 0), "chapter": (.chapter, 1), "section": (.section, 2),
            "subsection": (.subsection, 3), "subsubsection": (.subsubsection, 4), "paragraph": (.paragraph, 5),
        ]
        var negatedTest = -1
        while index < bytes.count || inactive != nil {
            if let skipped = inactive, index >= skipped.end {
                // Files named there stay in the project; nothing else counts.
                let links = result.includes
                result = skipped.before
                result.includes.append(contentsOf: links)
                verbatimNames = skipped.verbatim
                printedLabels = skipped.printed
                braces = skipped.braces
                index = skipped.end
                inactive = nil
                verbatimBody = nil
            }
            if let body = verbatimBody, index >= body.start {
                verbatimBody = nil
                if index < body.end {
                    index = body.end
                    continue
                }
            }
            guard index < bytes.count else { break }
            if bytes[index] == 37 {
                index = TeXSourceScan.contentEnd(bytes, from: index)
                continue
            }
            guard bytes[index] == 92 else {
                if bytes[index] == 123 { braces += 1 }
                else if bytes[index] == 125 { braces -= 1 }
                index += 1
                continue
            }
            let commandStart = index
            index += 1
            guard index < bytes.count else { continue }
            let nameStart = index
            if isLetter(bytes[index]) {
                while index < bytes.count, isLetter(bytes[index]) { index += 1 }
            } else {
                index += 1
            }
            let command = text(bytes, nameStart, index)
            if let end = TeXSourceScan.literalEnd(bytes, name: nameStart..<index) {
                index = end
                continue
            }
            verbatimNames.formUnion(TeXSourceScan.verbatimDeclaration(bytes, name: nameStart..<index))
            if definitionCommands.contains(command), !isOperand(bytes, at: commandStart) {
                index = skipDefinition(command: command, after: index, bytes: bytes)
                if !result.definesHiddenLabels { result.definesHiddenLabels = makesLabel(Array(bytes[commandStart..<index]), printed: printedLabels) }
                continue
            }
            if command == "end", inactive == nil {
                if let env = group(after: index, bytes: bytes) {
                    let envName = trimmed(groupText(bytes, env.contentStart, env.contentEnd))
                    if envName == "document", environments == 0,
                       let doc = document, doc.braces == braces, doc.conditionals == conditionals.count {
                        result.documentEnd = result.documentEnd ?? commandStart
                    } else {
                        environments -= 1
                    }
                    index = env.end
                }
                continue
            }
            if command == "endinput", inactive == nil, conditionals.isEmpty, braces == 0 {
                result.documentEnd = result.documentEnd ?? commandStart
                continue
            }
            if command == "hyperref" {
                // `\hyperref[label]{text}` names its label in the optional
                // argument; the text is document content and is scanned on.
                var open = index
                while open < bytes.count, isWhitespace(bytes[open]) { open += 1 }
                let end = skipOptionalArguments(after: index, bytes: bytes)
                guard end > index else { continue }
                let key = trimmed(groupText(bytes, open + 1, end - 1))
                if !key.isEmpty, !key.contains("#"), !key.contains("\\") {
                    let range = try SourceRange(utf8Offset: commandStart, utf8Length: end - commandStart)
                    result.references.append(try ReferenceRecord(kind: .reference, key: key, range: range))
                    result.minimap.append(MinimapRange(kind: .use, range: range))
                }
                index = end
                continue
            }
            let rangeCommand = CompletionContextDetector.referenceRangeCommands.contains(command)
            let referenceCommand = rangeCommand || CompletionContextDetector.referenceCommands.contains(command)
            let citationCommand = CompletionContextDetector.citationCommands.contains(command)
            guard sectioning[command] != nil || referenceCommand || citationCommand
                    || ["include", "input", "subfile", "label", "linelabel", "nllabel", "zlabel", "bibitem", "begin", "bibliography", "addbibresource"]
                        .contains(command) else {
                if inactive == nil, command == "unless", !isOperand(bytes, at: commandStart) {
                    // e-TeX's `\unless` turns the next test around; comments may stand between.
                    negatedTest = index
                    while negatedTest < bytes.count, isWhitespace(bytes[negatedTest]) || bytes[negatedTest] == 37 {
                        negatedTest = bytes[negatedTest] == 37 ? TeXSourceScan.contentEnd(bytes, from: negatedTest) : negatedTest + 1
                    }
                } else if inactive == nil, opensConditional(bytes, name: nameStart..<index) {
                    let negated = commandStart == negatedTest
                    negatedTest = -1
                    let staticResult = staticConditional(bytes, command: command, after: index)
                        .map { (truth: negated ? !$0.truth : $0.truth, bodyStart: $0.bodyStart) }
                    if let staticResult, !staticResult.truth,
                       !readsInactive, let end = inactiveEnd(bytes, from: staticResult.bodyStart) {
                        if end > staticResult.bodyStart {
                            result.inactiveBranches.append(staticResult.bodyStart..<end)
                            inactive = (end, result, verbatimNames, printedLabels, braces)
                            result = Parsed()
                        }
                        index = staticResult.bodyStart
                    } else if let staticResult, staticResult.truth {
                        index = staticResult.bodyStart
                    }
                    conditionals.append(([], index, isTrue: staticResult?.truth == true))
                } else if inactive == nil, ["else", "or", "fi"].contains(command), !isOperand(bytes, at: commandStart), let last = conditionals.indices.last {
                    let start = conditionals[last].start
                    conditionals[last].branches.append(try SourceRange(utf8Offset: start, utf8Length: commandStart - start))
                    conditionals[last].start = index
                    if command == "else", conditionals[last].isTrue, !readsInactive,
                       let end = inactiveEnd(bytes, from: index, stopAtElse: false) {
                        if end > index {
                            result.inactiveBranches.append(index..<end)
                            inactive = (end, result, verbatimNames, printedLabels, braces)
                            result = Parsed()
                        }
                    } else if command == "fi", let branches = conditionals.popLast()?.branches, branches.count > 1 {
                        result.conditionalBranches.append(branches)
                    }
                } else if let (_, before) = branchArgumentCommands.first(where: { $0.0 == command }) {
                    var groups: [SourceRange] = []
                    var next = index
                    while groups.count < before + 2 {
                        while next < bytes.count, isWhitespace(bytes[next]) || bytes[next] == 37 {
                            next = bytes[next] == 37 ? TeXSourceScan.contentEnd(bytes, from: next) : next + 1
                        }
                        guard let g = group(after: next, bytes: bytes) else { break }
                        groups.append(try SourceRange(utf8Offset: g.contentStart, utf8Length: g.contentEnd - g.contentStart))
                        next = g.end
                    }
                    if groups.count == before + 2 {
                        result.conditionalBranches.append(Array(groups.dropFirst(before)))
                    }
                } else if command == "usepackage" || command == "RequirePackage" {
                    let optionsEnd = skipOptionalArguments(after: index, bytes: bytes)
                    let packages = group(after: optionsEnd, bytes: bytes).map { groupText(bytes, $0.contentStart, $0.contentEnd) } ?? ""
                    if packages.split(separator: ",").contains(where: { trimmed(String($0)).hasPrefix("biblatex") }) {
                        result.loadsBiblatex = true
                        let options = groupText(bytes, index, optionsEnd).filter { !$0.isWhitespace }
                        if options.contains("backend=bibtex") { result.bibtexBackend = true }
                    }
                } else if command == "newlist", let name = group(after: index, bytes: bytes) {
                    printedLabels.insert(trimmed(groupText(bytes, name.contentStart, name.contentEnd)))
                } else if labelMakers.contains(command) || boxDeclarations.contains(command)
                            && makesLabel(Array(bytes[index..<skipDefinition(command: nil, after: index, bytes: bytes)]), printed: printedLabels) {
                    result.definesHiddenLabels = true
                }
                // `\lstinputlisting[label=lst:a]{…}`: a `label=` option defines a label.
                if labelOptionCommands.contains(command) {
                    _ = try collectOptionLabels(bytes, from: index < bytes.count && bytes[index] == 42 ? index + 1 : index, to: bytes.count, record: true, into: &result)
                }
                continue
            }
            if index < bytes.count, bytes[index] == 42 { index += 1 }
            index = skipOptionalArguments(after: index, bytes: bytes)
            guard let group = group(after: index, bytes: bytes) else {
                // Plain TeX brace-less `\input chapters/intro` (terminated by whitespace, `%`, `\`, `{`, `}`).
                if command == "input" {
                    var argStart = index
                    while argStart < bytes.count, bytes[argStart] == 32 || bytes[argStart] == 9 { argStart += 1 }
                    var argEnd = argStart
                    while argEnd < bytes.count,
                          !isWhitespace(bytes[argEnd]),
                          bytes[argEnd] != 37, bytes[argEnd] != 92, bytes[argEnd] != 123, bytes[argEnd] != 125 {
                        argEnd += 1
                    }
                    if argEnd > argStart {
                        let target = text(bytes, argStart, argEnd)
                        let commandRange = try SourceRange(utf8Offset: commandStart, utf8Length: argEnd - commandStart)
                        result.includes.append(try IncludeRecord(target: target, range: commandRange))
                        result.minimap.append(MinimapRange(kind: .include, range: commandRange))
                        index = argEnd
                        continue
                    }
                }
                let range = try SourceRange(utf8Offset: commandStart, utf8Length: index - commandStart)
                result.diagnostics.append(.malformedGroup(sourceID: sourceID, command: command, range: range))
                continue
            }
            let value = trimmed(groupText(bytes, group.contentStart, group.contentEnd))
            index = group.end
            // `\crefrange{a}{b}`: both labels are references.
            var secondValue: String?
            if rangeCommand, let second = self.group(after: index, bytes: bytes) {
                secondValue = trimmed(groupText(bytes, second.contentStart, second.contentEnd))
                index = second.end
            }
            let commandRange = try SourceRange(utf8Offset: commandStart, utf8Length: index - commandStart)
            if value.isEmpty {
                result.diagnostics.append(.malformedGroup(sourceID: sourceID, command: command, range: commandRange))
                continue
            }
            // Keys built from macro parameters or expansions (`#1`, `\thesection`)
            // are only known after expansion.
            func isValidKey(_ candidate: String) -> Bool {
                !candidate.isEmpty && candidate != "*" && !candidate.contains("#") && !candidate.contains("\\")
            }
            let splitKeys = value.split(separator: ",").map { trimmed(String($0)) }.filter(isValidKey)
            if let (kind, depth) = sectioning[command] {
                let title = trimmed(withoutLabels(value))
                if !title.isEmpty {
                    result.outline.append(try OutlineRecord(kind: kind, title: title, range: commandRange, depth: depth))
                    result.minimap.append(MinimapRange(kind: .outline, range: commandRange))
                }
                // `\\section{Intro\\label{sec:intro}}`: the title may hold labels.
                index = group.contentStart
                braces += 1
                continue
            }
            if referenceCommand || citationCommand {
                let refKeys: [String]
                if citationCommand || multiKeyReferenceCommands.contains(command) {
                    refKeys = splitKeys
                } else if rangeCommand {
                    refKeys = ([value] + (secondValue.map { [$0] } ?? [])).filter(isValidKey)
                } else {
                    refKeys = isValidKey(value) ? [value] : []
                }
                for key in refKeys {
                    result.references.append(try ReferenceRecord(kind: citationCommand ? .citation : .reference, key: key, range: commandRange))
                }
                result.minimap.append(MinimapRange(kind: .use, range: commandRange))
                continue
            }
            let singleKey = isValidKey(value)
            switch command {
            case "include" where !value.contains("\\"), "input" where !value.contains("\\"),
                 "subfile" where !value.contains("\\"):
                result.includes.append(try IncludeRecord(target: value, range: commandRange))
                result.minimap.append(MinimapRange(kind: .include, range: commandRange))
            case "zlabel" where singleKey:
                result.zrefLabels.append(try ReferenceRecord(kind: .label, key: value, range: commandRange))
            case "label" where singleKey, "linelabel" where singleKey, "nllabel" where singleKey:
                result.references.append(try ReferenceRecord(kind: .label, key: value, range: commandRange))
                result.minimap.append(MinimapRange(kind: .definition, range: commandRange))
            case "label" where value.contains("#"), "linelabel" where value.contains("#"), "nllabel" where value.contains("#"):
                // The body of a definition the parser does not know (`\newcommandx`).
                result.definesHiddenLabels = true
            case "zlabel" where value.contains("#"):
                result.definesHiddenZrefLabels = true
            case "bibitem" where singleKey:
                result.references.append(try ReferenceRecord(kind: .bibliographyEntry, key: value, range: commandRange))
                result.minimap.append(MinimapRange(kind: .definition, range: commandRange))
            case "bibliography", "addbibresource":
                if command == "addbibresource" { result.loadsBiblatex = true }
                result.bibliographyResources += splitKeys
            case "begin":
                let isVerbatim = verbatimNames.contains(value)
                // listings and fancyvrb take an option only on the `\begin` line: a `[` on the next one is printed.
                var probe = index
                while probe < bytes.count, bytes[probe] == 32 || bytes[probe] == 9 { probe += 1 }
                let sameLine = probe < bytes.count && bytes[probe] == 91
                let optionsEnd: Int
                if isVerbatim && !sameLine {
                    optionsEnd = index
                } else {
                    optionsEnd = try collectOptionLabels(bytes, from: index, to: bytes.count, record: !printedLabels.contains(value), sameLineOnly: isVerbatim, into: &result)
                }
                if inactive == nil, !isVerbatim {
                    if value == "document", document == nil {
                        document = (braces, conditionals.count)
                        environments = 0
                    } else {
                        environments += 1
                    }
                }
                if isVerbatim {
                    let endRange = TeXSourceScan.verbatimEnd(bytes, name: value, from: optionsEnd)
                    verbatimBody = (optionsEnd, endRange?.upperBound ?? bytes.count)
                }
            default: break
            }
        }
        return result
    }

    private static func parseBibTeX(sourceID: String, source: String) throws -> Parsed {
        let bytes = Array(source.utf8)
        var result = Parsed()
        var index = 0
        while index < bytes.count {
            if bytes[index] == 37 {
                while index < bytes.count, bytes[index] != 10, bytes[index] != 13 { index += 1 }
                continue
            }
            guard bytes[index] == 64 else { index += 1; continue }
            let start = index
            index += 1
            let typeStart = index
            while index < bytes.count, isLetter(bytes[index]) { index += 1 }
            let type = text(bytes, typeStart, index).lowercased()
            while index < bytes.count, isWhitespace(bytes[index]) { index += 1 }
            guard !type.isEmpty, index < bytes.count, bytes[index] == 123 || bytes[index] == 40 else {
                let range = try SourceRange(utf8Offset: start, utf8Length: index - start)
                result.diagnostics.append(.malformedGroup(sourceID: sourceID, command: "@" + type, range: range))
                continue
            }
            let opening = bytes[index]
            let closing: UInt8 = opening == 123 ? 125 : 41
            index += 1
            if ["comment", "preamble", "string"].contains(type) {
                index = balancedEnd(bytes, from: index, opening: opening, closing: closing, allowQuotes: type != "comment") ?? bytes.count
                continue
            }
            let keyStart = index
            while index < bytes.count, bytes[index] != 44, bytes[index] != closing { index += 1 }
            let key = trimmed(text(bytes, keyStart, index))
            guard !key.isEmpty, index < bytes.count, bytes[index] == 44 else {
                let range = try SourceRange(utf8Offset: start, utf8Length: index - start)
                result.diagnostics.append(.malformedGroup(sourceID: sourceID, command: "@" + type, range: range))
                continue
            }
            let end = balancedEnd(bytes, from: index + 1, opening: opening, closing: closing)
            // An unclosed entry is usually the one being typed: it stays
            // listed with a diagnostic, but ends at the next line starting
            // with `@` so the entries after it keep their own fields.
            let stop = end.map { $0 - 1 } ?? ((index + 1)..<bytes.count).first {
                bytes[$0] == 64 && (bytes[$0 - 1] == 10 || bytes[$0 - 1] == 13)
            } ?? bytes.count
            let range = try SourceRange(utf8Offset: start, utf8Length: (end ?? stop) - start)
            let fields = bibTeXFields(bytes, from: index + 1, stop: stop)
            if let ids = fields.ids {
                result.entryAliases.append(contentsOf: ids.split(separator: ",").map { trimmed(String($0)) }.filter { !$0.isEmpty })
            }
            var entry = try BibTeXEntry(
                type: type, key: key, range: range, title: fields.title, author: fields.author, year: fields.year
            )
            entry.authorShort = fields.authorShort
            result.bibliography.append(entry)
            guard let end else {
                result.diagnostics.append(.malformedGroup(sourceID: sourceID, command: "@" + type, range: range))
                index = stop
                continue
            }
            result.minimap.append(MinimapRange(kind: .bibliography, range: range))
            index = end
        }
        return result
    }

    /// End of a macro definition: the defined name (`\\name` or `{…}`),
    /// `\\def` parameter text, and the arguments `command` takes (exact counts
    /// for standard definition commands so a following group is not eaten).
    private static func skipDefinition(command: String?, after start: Int, bytes: [UInt8]) -> Int {
        // E.g. `\def@foo` or `\let@bar`: `command` was only a prefix of a
        // `@`-containing control word, not a definition command itself.
        if command != nil, start < bytes.count, bytes[start] == 64 { // '@'
            return start
        }
        func isDefinitionNameByte(_ b: UInt8) -> Bool {
            isLetter(b) || b == 64 || b == 95 || b == 58 // `@`, `_`, `:`
        }
        func skipSpaceAndComments(from pos: Int) -> Int {
            var p = pos
            while p < bytes.count {
                if isWhitespace(bytes[p]) {
                    p += 1
                } else if bytes[p] == 37 { // '%'
                    p = TeXSourceScan.contentEnd(bytes, from: p)
                } else {
                    break
                }
            }
            return p
        }
        var index = skipSpaceAndComments(from: start)
        if index < bytes.count, bytes[index] == 42 {
            index = skipSpaceAndComments(from: index + 1)
        }
        if index < bytes.count, bytes[index] == 123, let name = group(after: index, bytes: bytes) {
            index = name.end
        } else if index < bytes.count, bytes[index] == 92 {
            index += 1
            if index < bytes.count, isDefinitionNameByte(bytes[index]) {
                while index < bytes.count, isDefinitionNameByte(bytes[index]) { index += 1 }
            } else if index < bytes.count {
                index += 1
            }
        }
        let maxOptions: Int
        let maxBodies: Int
        let allowParamText: Bool
        switch command {
        case "newcommand", "renewcommand", "providecommand", "DeclareRobustCommand":
            (maxOptions, maxBodies, allowParamText) = (2, 1, false)
        case "newenvironment", "renewenvironment":
            (maxOptions, maxBodies, allowParamText) = (2, 2, false)
        case "NewDocumentCommand", "RenewDocumentCommand", "ProvideDocumentCommand", "DeclareDocumentCommand":
            (maxOptions, maxBodies, allowParamText) = (0, 2, false)
        case "NewDocumentEnvironment", "RenewDocumentEnvironment":
            (maxOptions, maxBodies, allowParamText) = (0, 3, false)
        case "def", "gdef", "edef", "xdef":
            (maxOptions, maxBodies, allowParamText) = (0, 1, true)
        case "let":
            return index
        default:
            (maxOptions, maxBodies, allowParamText) = (Int.max, Int.max, false)
        }
        if allowParamText {
            // TeX `\def`/`\gdef`/`\edef`/`\xdef` parameter text: scan arbitrary parameter
            // tokens (delimiters, `#1`, escaped tokens `\{`/`\iffalse`, and `%` comments)
            // up to the opening `{` of the replacement body without over-consuming past
            // an unclosed `\def\foo` across a bare newline or closing `}`.
            var scan = index
            while scan < bytes.count {
                let b = bytes[scan]
                if b == 123 { // '{'
                    guard let body = group(after: scan, bytes: bytes) else { return index }
                    return body.end
                }
                if b == 125 { // '}'
                    return index
                }
                if b == 37 { // '%' comments eat the line break too
                    let end = TeXSourceScan.contentEnd(bytes, from: scan)
                    scan = end + TeXSourceScan.lineBreakLength(bytes, at: end)
                    continue
                }
                if b == 10 || b == 13 { // single non-blank line break directly before `{`
                    var probe = scan + TeXSourceScan.lineBreakLength(bytes, at: scan)
                    while true {
                        while probe < bytes.count, bytes[probe] == 32 || bytes[probe] == 9 {
                            probe += 1
                        }
                        if probe < bytes.count, bytes[probe] == 37 { // '%' comment line bridges to next line
                            let end = TeXSourceScan.contentEnd(bytes, from: probe)
                            let lb = TeXSourceScan.lineBreakLength(bytes, at: end)
                            probe = end + lb
                            if lb > 0 { continue }
                        }
                        break
                    }
                    if probe < bytes.count, bytes[probe] == 123, let body = group(after: probe, bytes: bytes) {
                        return body.end
                    }
                    return index
                }
                if b == 92 { // '\'
                    scan += 1
                    guard scan < bytes.count, bytes[scan] != 10, bytes[scan] != 13 else { return index }
                    if isDefinitionNameByte(bytes[scan]) {
                        while scan < bytes.count, isDefinitionNameByte(bytes[scan]) { scan += 1 }
                    } else {
                        scan += 1
                    }
                    continue
                }
                scan += 1
            }
            return index
        }
        var optionsSeen = 0
        var bodiesSeen = 0
        while bodiesSeen < maxBodies {
            let cursor = skipSpaceAndComments(from: index)
            guard cursor < bytes.count else { return cursor }
            switch bytes[cursor] {
            case 91 where (bodiesSeen == 0 || command == nil) && optionsSeen < maxOptions:
                var scan = cursor
                var depth = 0
                while scan < bytes.count {
                    if bytes[scan] == 92 { scan += 2; continue }
                    if bytes[scan] == 91 { depth += 1 }
                    if bytes[scan] == 93 {
                        depth -= 1
                        if depth == 0 { break }
                    }
                    scan += 1
                }
                guard scan < bytes.count else { return index }
                index = scan + 1
                optionsSeen += 1
            case 123:
                guard let body = group(after: cursor, bytes: bytes) else { return index }
                index = body.end
                bodiesSeen += 1
            default:
                return index
            }
        }
        return index
    }

    /// A heading title without the `\\label{…}` it may carry.
    private static func withoutLabels(_ title: String) -> String {
        var result = title
        while let start = result.range(of: "\\label{") {
            var depth = 1
            var end = start.upperBound
            while end < result.endIndex, depth > 0 {
                if result[end] == "{" { depth += 1 } else if result[end] == "}" { depth -= 1 }
                end = result.index(after: end)
            }
            result.removeSubrange(start.lowerBound..<end)
        }
        return result
    }

    /// Commands whose `label=` option is a `\label`. Any other command's is
    /// not: TikZ prints the one of `\node[label=above:A]`.
    private static let labelOptionCommands: Set<String> = [
        "lstinputlisting", "LTXinputExample", "tcbox", "tcbitem", "tcbincludegraphics", "ctable", "frame",
    ]

    /// Environments whose `label=` option is no `\label`: enumitem's item marks
    /// (`\begin{itemize}[label=--]`), the frame titles of fancyvrb and minted, and
    /// TikZ pictures. Any other name may be a listing, a box or a theorem, whose
    /// environments a paper names itself, often in another file.
    private static let printedLabelEnvironments: Set<String> = [
        "itemize", "itemize*", "enumerate", "enumerate*", "description", "description*", "tasks",
        "Verbatim", "Verbatim*", "BVerbatim", "LVerbatim", "minted",
        "tikzpicture", "scope", "tikzcd", "circuitikz", "forest", "axis", "semilogxaxis", "semilogyaxis",
        "loglogaxis", "polaraxis", "ternaryaxis", "smithchart", "groupplot",
    ]

    /// Commands after which a `\ref` may name a label the sources never show:
    /// tcolorbox's theorems build theirs from an argument, `xr` reads another document's.
    private static let labelMakers: Set<String> = [
        "externaldocument", "externalcitedocument", "zexternaldocument",
        "newtcbtheorem", "renewtcbtheorem", "NewTcbTheorem", "RenewTcbTheorem", "ProvideTcbTheorem", "DeclareTcbTheorem",
    ]

    /// Declarations of boxes and listings, whose options may hold `label=#2`.
    private static let boxDeclarations: Set<String> = [
        "lstnewenvironment", "newtcolorbox", "renewtcolorbox", "newtcblisting", "renewtcblisting", "newtcbox", "renewtcbox",
        "NewTColorBox", "RenewTColorBox", "ProvideTColorBox", "DeclareTColorBox",
        "NewTCBListing", "RenewTCBListing", "ProvideTCBListing", "DeclareTCBListing",
    ]

    /// Whether the text of a definition holds a command or an option that makes a label.
    /// The options of a `printed` environment or of `\node` hold none, as in document text.
    private static func makesLabel(_ definition: [UInt8], printed: Set<String>) -> Bool {
        var index = 0, printedEnd = 0
        while index < definition.count {
            let start = index
            while index < definition.count, isLetter(definition[index]) { index += 1 }
            guard index > start else { index += 1; continue }
            let isCommand = start > 0 && definition[start - 1] == 92
            let word = text(definition, start, index)
            if isCommand, ["label", "newlabel", "externaldocument"].contains(word) { return true }
            if !isCommand, word == "label" {
                while index < definition.count, isWhitespace(definition[index]) { index += 1 }
                if start >= printedEnd, index < definition.count, definition[index] == 61 { return true }
            } else if isCommand, word == "begin", let name = group(after: index, bytes: definition) {
                if printed.contains(trimmed(groupText(definition, name.contentStart, name.contentEnd))) {
                    printedEnd = max(printedEnd, skipOptionalArguments(after: name.end, bytes: definition))
                }
            } else if !isCommand || !labelOptionCommands.contains(word) {
                printedEnd = max(printedEnd, skipOptionalArguments(after: index, bytes: definition))
            }
        }
        return false
    }

    /// Whether the control word at `name` is a conditional token that a `\fi`
    /// ends. `\iff` is a relation; a word before two groups
    /// (`\ifthenelse{…}{…}{…}`) and etoolbox's `\ifdefempty\x{…}{…}` take
    /// arguments. In doubt this says no: a block that ends too early hides less.
    private static func isConditional(_ bytes: [UInt8], name: Range<Int>) -> Bool {
        guard name.count > 1, bytes[name.lowerBound] == 105, bytes[name.lowerBound + 1] == 102 else { return false }
        let word = text(bytes, name.lowerBound, name.upperBound)
        if LanguageIndex.texConditionalPrimitives.contains(word) { return true }
        if word == "iff" || word == "ifundef" || word.hasPrefix("ifdef") && word != "ifdefined" { return false }
        var next = name.upperBound
        while next < bytes.count, isWhitespace(bytes[next]) { next += 1 }
        if next < bytes.count, bytes[next] == 123 {
            guard let first = group(after: next, bytes: bytes), group(after: first.end, bytes: bytes) == nil else { return false }
        }
        return true
    }

    /// Whether the control word at `name` starts an active conditional that a
    /// `\fi` ends, excluding tokens only named as operands (`\let\foo\iftrue`).
    private static func opensConditional(_ bytes: [UInt8], name: Range<Int>) -> Bool {
        isConditional(bytes, name: name) && !isOperand(bytes, at: name.lowerBound - 1)
    }

    /// Evaluates statically known TeX conditionals: `\iffalse`, `\iftrue`,
    /// `\if0…` / `\if11` / `\if00`, and literal integer `\ifnum` (`0=1`, `1=1`,
    /// `1<2`, …). Returns `(truth, bodyStart)` or `nil` when dynamic.
    private static func staticConditional(_ bytes: [UInt8], command: String, after index: Int) -> (truth: Bool, bodyStart: Int)? {
        if command == "iffalse" { return (false, index) }
        if command == "iftrue" { return (true, index) }
        if command == "if" {
            var cursor = index
            while cursor < bytes.count, bytes[cursor] == 32 || bytes[cursor] == 9 { cursor += 1 }
            guard cursor < bytes.count else { return nil }
            let first = bytes[cursor]
            let afterFirst = cursor + 1
            guard afterFirst < bytes.count else { return nil }
            let next = bytes[afterFirst]
            if first == 48 {
                if next == 48 { return (true, afterFirst + 1) }
                if isWhitespace(next) || (49...57).contains(next) || isLetter(next) || next == 123 {
                    return (false, afterFirst)
                }
            } else if first == 49, next == 49 {
                return (true, afterFirst + 1)
            }
            return nil
        }
        guard command == "ifnum" else { return nil }
        var cursor = index
        func skipSpaces() {
            while cursor < bytes.count, bytes[cursor] == 32 || bytes[cursor] == 9 { cursor += 1 }
        }
        func readInt() -> Int? {
            skipSpaces()
            var negative = false
            if cursor < bytes.count, bytes[cursor] == 45 { negative = true; cursor += 1 }
            let start = cursor
            var value = 0
            while cursor < bytes.count, (48...57).contains(bytes[cursor]) {
                let digit = Int(bytes[cursor] - 48)
                guard value <= (Int.max - digit) / 10 else { return nil }
                value = value * 10 + digit
                cursor += 1
            }
            guard cursor > start else { return nil }
            return negative ? -value : value
        }
        guard let lhs = readInt() else { return nil }
        skipSpaces()
        guard cursor < bytes.count, [60, 61, 62].contains(bytes[cursor]) else { return nil }
        let op = bytes[cursor]
        cursor += 1
        guard let rhs = readInt() else { return nil }
        // A `#1` parameter, or a comment, after which the digits may go on.
        if cursor < bytes.count, [35, 37].contains(bytes[cursor]) { return nil }
        if cursor < bytes.count, bytes[cursor] == 92 {
            // TeX expands what follows a number: a macro there can add digits.
            var end = cursor + 1
            while end < bytes.count, isLetter(bytes[end]) { end += 1 }
            guard ["relax", "else", "or", "fi"].contains(text(bytes, cursor + 1, end)) else { return nil }
        }
        if cursor < bytes.count, bytes[cursor] == 32 || bytes[cursor] == 9 { cursor += 1 }
        let truth = op == 61 ? lhs == rhs : op == 60 ? lhs < rhs : lhs > rhs
        return (truth, cursor)
    }

    /// Index of the first unescaped `%` in `bytes[lineStart..<lineEnd]`, or `lineEnd`.
    private static func lineCodeEnd(_ bytes: [UInt8], lineStart: Int, lineEnd: Int) -> Int {
        var i = lineStart
        while i < lineEnd {
            if bytes[i] == 37 { return i }
            if bytes[i] == 92 {
                i += 1
                if i < lineEnd {
                    if isLetter(bytes[i]) || bytes[i] == 64 {
                        while i < lineEnd, isLetter(bytes[i]) || bytes[i] == 64 { i += 1 }
                    } else {
                        i += 1
                    }
                }
            } else {
                i += 1
            }
        }
        return lineEnd
    }

    /// Skips ASCII whitespace, optional `=` bytes (outside comments), and preceding-line `%` comments backwards from `pos`.
    private static func skipBackwardSpaceAndComments(
        _ bytes: [UInt8], before pos: Int, skipEquals: Bool = false
    ) -> (index: Int, skippedEquals: Bool) {
        var end = pos
        var skippedEquals = false
        while end > 0 {
            var crossedLine = false
            while end > 0, isWhitespace(bytes[end - 1]) {
                if bytes[end - 1] == 10 || bytes[end - 1] == 13 { crossedLine = true }
                end -= 1
            }
            if crossedLine, end > 0 {
                var lineStart = end
                while lineStart > 0, bytes[lineStart - 1] != 10, bytes[lineStart - 1] != 13 {
                    lineStart -= 1
                }
                let codeEnd = lineCodeEnd(bytes, lineStart: lineStart, lineEnd: end)
                if codeEnd < end {
                    end = codeEnd
                    continue
                }
            }
            if skipEquals, end > 0, bytes[end - 1] == 61 {
                end -= 1
                skippedEquals = true
                continue
            }
            break
        }
        return (end, skippedEquals)
    }

    /// Reads the control word (`\[A-Za-z@]+`, with an odd backslash run) immediately ending at `end`.
    private static func precedingControlWord(_ bytes: [UInt8], endingAt end: Int) -> (start: Int, name: String)? {
        var word = end
        while word > 0, isLetter(bytes[word - 1]) || bytes[word - 1] == 64 { word -= 1 }
        guard word > 0, word < end, bytes[word - 1] == 92 else { return nil }
        var slashes = 0
        var s = word
        while s > 0, bytes[s - 1] == 92 { slashes += 1; s -= 1 }
        guard slashes % 2 == 1 else { return nil }
        return (word - 1, text(bytes, word, end))
    }

    /// Whether the `\endcsname` at `endcsnameStart` closes a `\csname...\endcsname`
    /// that is itself preceded (skipping whitespace, `%` comments, and optional
    /// `\expandafter` tokens) by `\let` or `\ifx`.
    private static func csnameIsLetOrIfxOperand(_ bytes: [UInt8], endcsnameStart: Int) -> Bool {
        let limit = max(0, endcsnameStart - 4096)
        var depth = 0
        var csnameStart: Int?
        var segEnd = endcsnameStart
        while segEnd > limit {
            var lineStart = segEnd
            while lineStart > 0, bytes[lineStart - 1] != 10, bytes[lineStart - 1] != 13 {
                lineStart -= 1
            }
            let codeEnd = lineCodeEnd(bytes, lineStart: lineStart, lineEnd: segEnd)
            var tokens: [(start: Int, isOpen: Bool)] = []
            var p = lineStart
            while p < codeEnd {
                if bytes[p] == 92 {
                    let cmdStart = p
                    p += 1
                    if p < codeEnd {
                        if isLetter(bytes[p]) || bytes[p] == 64 {
                            let wStart = p
                            while p < codeEnd, isLetter(bytes[p]) || bytes[p] == 64 { p += 1 }
                            let len = p - wStart
                            if len == 6, TeXSourceScan.matches(bytes, wStart..<p, "csname") {
                                tokens.append((cmdStart, true))
                            } else if len == 9, TeXSourceScan.matches(bytes, wStart..<p, "endcsname") {
                                tokens.append((cmdStart, false))
                            }
                        } else {
                            p += 1
                        }
                    }
                } else {
                    p += 1
                }
            }
            for token in tokens.reversed() {
                if token.isOpen {
                    if depth == 0 {
                        csnameStart = token.start
                        break
                    }
                    depth -= 1
                } else {
                    depth += 1
                }
            }
            if csnameStart != nil { break }
            segEnd = lineStart
            while segEnd > limit, bytes[segEnd - 1] == 10 || bytes[segEnd - 1] == 13 {
                segEnd -= 1
            }
        }
        guard var cursor = csnameStart else { return false }
        while true {
            cursor = skipBackwardSpaceAndComments(bytes, before: cursor).index
            guard let prev = precedingControlWord(bytes, endingAt: cursor) else { return false }
            if prev.name == "expandafter" {
                cursor = prev.start
                continue
            }
            return prev.name == "let" || prev.name == "ifx"
        }
    }

    /// Whether the control word at `start` is only named there, not run:
    /// `\newif\ifdraft`, `\let\ifdraft\iffalse`, `\let\a=\else`, `\futurelet\a\b\else`,
    /// `\ifx\ifdraft\iftrue`, `\string\else`, `\meaning\else`, `\noexpand\else`,
    /// or `\expandafter\let\csname iffoo\endcsname\iffalse`.
    private static func isOperand(_ bytes: [UInt8], at start: Int) -> Bool {
        var end = start
        var sawExpandafter = false
        var sawEqualsAtFirst = false
        for distance in 1...3 {
            let skipped = skipBackwardSpaceAndComments(bytes, before: end, skipEquals: distance == 1)
            end = skipped.index
            if distance == 1 { sawEqualsAtFirst = skipped.skippedEquals }
            guard let prev = precedingControlWord(bytes, endingAt: end) else { return false }
            if distance == 3 {
                return prev.name == "futurelet" && !sawEqualsAtFirst
            }
            switch prev.name {
            case "let":
                return distance == 1 ? !sawEqualsAtFirst : true
            case "ifx":
                return !sawEqualsAtFirst
            case "futurelet":
                return distance == 1 && !sawEqualsAtFirst
            case "newif", "ifdefined", "string", "meaning", "noexpand":
                return distance == 1 && !sawEqualsAtFirst
            case "endcsname":
                return (distance == 1 || sawExpandafter) && csnameIsLetOrIfxOperand(bytes, endcsnameStart: prev.start)
            default:
                if distance == 1, prev.name == "expandafter" { sawExpandafter = true }
                end = prev.start
            }
        }
        return false
    }

    /// Where a skipped branch starting at `start` ends: at its `\else` (when
    /// `stopAtElse` is true) or `\fi`. Nil without a matching `\fi`: a stray
    /// conditional hides nothing. TeX looks at control words alone here, in
    /// verbatim text too.
    private static func inactiveEnd(_ bytes: [UInt8], from start: Int, stopAtElse: Bool = true) -> Int? {
        var depth = 0
        var alternative: Int?
        var index = start
        while index < bytes.count {
            if bytes[index] == 37 { index = TeXSourceScan.contentEnd(bytes, from: index); continue }
            index += 1
            guard bytes[index - 1] == 92 else { continue }
            let nameStart = index
            while index < bytes.count, isLetter(bytes[index]) { index += 1 }
            let name = nameStart..<index
            if name.isEmpty {
                index += 1
            } else if TeXSourceScan.matches(bytes, name, "fi") {
                if depth == 0 { return alternative ?? nameStart - 1 }
                depth -= 1
            } else if stopAtElse, depth == 0, alternative == nil, TeXSourceScan.matches(bytes, name, "else") {
                alternative = nameStart - 1
            } else if LanguageIndex.texConditionalPrimitives.contains(text(bytes, name.lowerBound, name.upperBound)) || opensConditional(bytes, name: name) {
                depth += 1
            }
        }
        return nil
    }

    /// Records the `label=key` (or `label={key}`) entry of each `[…]` group
    /// in `start..<limit` (`\begin{lstlisting}[label=lst:a]`) as a label whose
    /// range is the key when `record` is true. Returns the byte offset just
    /// past the last consumed `[…]` group.
    private static func collectOptionLabels(_ bytes: [UInt8], from start: Int, to limit: Int, record: Bool, sameLineOnly: Bool = false, into result: inout Parsed) throws -> Int {
        var cursor = start
        while true {
            var open = cursor
            while open < limit, sameLineOnly ? (bytes[open] == 32 || bytes[open] == 9) : isWhitespace(bytes[open]) { open += 1 }
            guard open < limit, bytes[open] == 91 else { break }
            var p = open + 1, brackets = 1, braces = 0
            var close: Int?
            while p < limit {
                switch bytes[p] {
                case 92 where p + 1 < limit: p += 2; continue
                case 37: p = TeXSourceScan.contentEnd(bytes, from: p); continue
                case 123: braces += 1
                case 125: braces = max(braces - 1, 0)
                case 91 where braces == 0: brackets += 1
                case 93 where braces == 0:
                    brackets -= 1
                    if brackets == 0 { close = p }
                default: break
                }
                if close != nil { break }
                p += 1
            }
            guard let close else { break }
            if record {
                // Top-level comma-separated `key = value` entries.
                var entryStart = open + 1, q = open + 1, depth = 0
                while q <= close {
                    if q < close {
                        if bytes[q] == 92, q + 1 < close { q += 2; continue }
                        if bytes[q] == 37 { q = min(TeXSourceScan.contentEnd(bytes, from: q), close); continue }
                        if bytes[q] == 123 { depth += 1; q += 1; continue }
                        if bytes[q] == 125 { depth = max(depth - 1, 0); q += 1; continue }
                    }
                    if q == close || (depth == 0 && bytes[q] == 44) {
                        var equals: Int?
                        var k = entryStart, d = 0
                        while k < q, equals == nil {
                            switch bytes[k] {
                            case 92 where k + 1 < q: k += 1
                            case 123: d += 1
                            case 125: d = max(d - 1, 0)
                            case 61 where d == 0: equals = k
                            default: break
                            }
                            k += 1
                        }
                        if let equals, trimmed(text(bytes, entryStart, equals)) == "label" {
                            var lower = equals + 1, upper = q
                            func trim() {
                                while lower < upper, isWhitespace(bytes[lower]) { lower += 1 }
                                while upper > lower, isWhitespace(bytes[upper - 1]) { upper -= 1 }
                            }
                            trim()
                            if upper - lower >= 2, bytes[lower] == 123, bytes[upper - 1] == 125 {
                                lower += 1
                                upper -= 1
                                trim()
                            }
                            let key = text(bytes, lower, upper)
                            // tabularray's `label=none` makes no label.
                            if key != "none", key.contains(where: { $0.isLetter || $0.isNumber }),
                               !key.contains(where: { "#\\,$".contains($0) || $0.isWhitespace }) {
                                let range = try SourceRange(utf8Offset: lower, utf8Length: upper - lower)
                                result.references.append(try ReferenceRecord(kind: .label, key: key, range: range))
                                result.minimap.append(MinimapRange(kind: .definition, range: range))
                            }
                        }
                        entryStart = q + 1
                    }
                    q += 1
                }
            }
            cursor = close + 1
        }
        return cursor
    }

    /// Skips `[…]` optional arguments (and whitespace before each), so
    /// `\\section[Short]{Long}` and `\\cite[p.~5]{key}` reach their group.
    private static func skipOptionalArguments(after start: Int, bytes: [UInt8]) -> Int {
        var index = start
        while true {
            var cursor = index
            while cursor < bytes.count, isWhitespace(bytes[cursor]) { cursor += 1 }
            guard cursor < bytes.count, bytes[cursor] == 91 else { return index }
            var depth = 0
            while cursor < bytes.count {
                if bytes[cursor] == 92 { cursor += 2; continue }
                if bytes[cursor] == 91 { depth += 1 }
                if bytes[cursor] == 93 {
                    depth -= 1
                    if depth == 0 { break }
                }
                cursor += 1
            }
            guard cursor < bytes.count else { return index }
            index = cursor + 1
        }
    }

    /// `(title, author, year, authorShort, ids)` from the `name = value` list of
    /// one entry body. Values may be `{…}`, `"…"`, bare, or `#`-joined; braces
    /// are dropped and whitespace collapsed for display. Macros stay unexpanded.
    private static func bibTeXFields(
        _ bytes: [UInt8], from start: Int, stop: Int
    ) -> (title: String?, author: String?, year: String?, authorShort: String?, ids: String?) {
        var fields: [String: String] = [:]
        var authorShort: String?
        var index = start
        while true {
            while index < stop, isWhitespace(bytes[index]) || bytes[index] == 44 || bytes[index] == 37 {
                if bytes[index] == 37 {
                    while index < stop, bytes[index] != 10, bytes[index] != 13 { index += 1 }
                } else {
                    index += 1
                }
            }
            let nameStart = index
            while index < stop, !isWhitespace(bytes[index]), bytes[index] != 61, bytes[index] != 44 { index += 1 }
            let name = text(bytes, nameStart, index).lowercased()
            while index < stop, isWhitespace(bytes[index]) { index += 1 }
            guard !name.isEmpty, index < stop, bytes[index] == 61 else { break }
            index += 1
            var value = ""
            while true {
                while index < stop, isWhitespace(bytes[index]) { index += 1 }
                let partStart = index
                if index < stop, bytes[index] == 123 || bytes[index] == 34 {
                    let quoted = bytes[index] == 34
                    var depth = 0
                    var closed = false
                    while index < stop {
                        let byte = bytes[index]
                        if byte == 92 { index = min(index + 2, stop); continue }
                        index += 1
                        if byte == 123 { depth += 1 } else if byte == 125 { depth = max(0, depth - 1) }
                        let closes = quoted ? byte == 34 && depth == 0 && index - 1 > partStart : byte == 125 && depth == 0
                        if closes { closed = true; break }
                    }
                    value += text(bytes, partStart + 1, closed ? index - 1 : index)
                } else {
                    while index < stop, !isWhitespace(bytes[index]), bytes[index] != 44, bytes[index] != 35 { index += 1 }
                    value += text(bytes, partStart, index)
                }
                while index < stop, isWhitespace(bytes[index]) { index += 1 }
                if index < stop, bytes[index] == 35 { index += 1; continue }
                break
            }
            guard ["title", "author", "year", "ids"].contains(name), fields[name] == nil else { continue }
            if name == "author" { authorShort = BibTeXEntry.authorShort(value) }
            let cleaned = value.filter { $0 != "{" && $0 != "}" }.split(whereSeparator: \.isWhitespace).joined(separator: " ")
            if !cleaned.isEmpty { fields[name] = cleaned }
        }
        return (fields["title"], fields["author"], fields["year"], authorShort, fields["ids"])
    }

    private static func group(after start: Int, bytes: [UInt8]) -> (contentStart: Int, contentEnd: Int, end: Int)? {
        var index = start
        while index < bytes.count, isWhitespace(bytes[index]) { index += 1 }
        guard index < bytes.count, bytes[index] == 123 else { return nil }
        let contentStart = index + 1
        var depth = 1
        index += 1
        while index < bytes.count {
            if bytes[index] == 92 { index += min(2, bytes.count - index); continue }
            if bytes[index] == 37 {
                while index < bytes.count, bytes[index] != 10, bytes[index] != 13 { index += 1 }
                continue
            }
            if bytes[index] == 123 { depth += 1 }
            if bytes[index] == 125 {
                depth -= 1
                if depth == 0 { return (contentStart, index, index + 1) }
            }
            index += 1
        }
        return nil
    }

    private static func balancedEnd(
        _ bytes: [UInt8], from start: Int, opening: UInt8, closing: UInt8, allowQuotes: Bool = true
    ) -> Int? {
        let braceDelimited = opening == 123
        let baseBraceDepth = braceDelimited ? 1 : 0
        var braceDepth = baseBraceDepth
        var parenDepth = braceDelimited ? 0 : 1
        var quoted = false
        var index = start
        while index < bytes.count {
            let byte = bytes[index]
            if byte == 92 { index += min(2, bytes.count - index); continue }
            if allowQuotes, byte == 34, braceDepth == baseBraceDepth {
                quoted.toggle()
                index += 1
                continue
            }
            if !quoted, braceDepth == baseBraceDepth, byte == 37 {
                while index < bytes.count, bytes[index] != 10, bytes[index] != 13 { index += 1 }
                continue
            }
            if byte == 123 {
                braceDepth += 1
            } else if byte == 125 {
                if quoted {
                    if braceDepth > baseBraceDepth { braceDepth -= 1 }
                } else {
                    if braceDepth > 0 { braceDepth -= 1 }
                    if braceDelimited, braceDepth == 0 { return index + 1 }
                }
            } else if !braceDelimited, !quoted, braceDepth == 0 {
                if byte == opening {
                    parenDepth += 1
                } else if byte == closing {
                    parenDepth -= 1
                    if parenDepth == 0 { return index + 1 }
                }
            }
            index += 1
        }
        return nil
    }

    private static func find(_ needle: [UInt8], in bytes: [UInt8], from start: Int) -> Int? {
        guard !needle.isEmpty, start <= bytes.count - min(bytes.count, needle.count) else { return nil }
        if needle.count > bytes.count { return nil }
        for index in start...(bytes.count - needle.count) where Array(bytes[index..<(index + needle.count)]) == needle { return index }
        return nil
    }

    private static func text(_ bytes: [UInt8], _ start: Int, _ end: Int) -> String {
        String(decoding: bytes[start..<end], as: UTF8.self)
    }

    private static func groupText(_ bytes: [UInt8], _ start: Int, _ end: Int) -> String {
        var content: [UInt8] = []
        var index = start
        while index < end {
            if bytes[index] == 92, index + 1 < end {
                content.append(bytes[index])
                content.append(bytes[index + 1])
                index += 2
            } else if bytes[index] == 37 {
                while index < end, bytes[index] != 10, bytes[index] != 13 { index += 1 }
            } else {
                content.append(bytes[index])
                index += 1
            }
        }
        return String(decoding: content, as: UTF8.self)
    }

    private static func trimmed(_ value: String) -> String {
        let leading = value.drop(while: { $0.isWhitespace })
        return String(leading.reversed().drop(while: { $0.isWhitespace }).reversed())
    }

    private static func isLetter(_ byte: UInt8) -> Bool {
        (byte >= 65 && byte <= 90) || (byte >= 97 && byte <= 122)
    }

    private static func isWhitespace(_ byte: UInt8) -> Bool {
        byte == 32 || byte == 9 || byte == 10 || byte == 13
    }
}
