import Foundation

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
        caseInsensitive ? value.lowercased() : value
    }

    private static func normalizedSet(_ values: Set<String>, caseInsensitive: Bool) -> Set<String> {
        caseInsensitive ? Set(values.map { $0.lowercased() }) : values
    }
}

public enum WorkspaceDropSnippet {
    private static let figureExtensions: Set<String> = [
        "png", "jpg", "jpeg", "pdf", "eps", "svg", "gif", "tif", "tiff", "bmp", "webp",
    ]
    private static let markdownImageExtensions: Set<String> = [
        "png", "jpg", "jpeg", "svg", "gif", "tif", "tiff", "bmp", "webp",
    ]

    public static func snippet(
        for targetRelativePaths: [String],
        baseDirectory: String,
        activeDocumentRelativePath: String? = nil,
        activeDocumentText: String = "",
        activeDocumentIsMarkdown: Bool = false,
        preferInclude: Bool = false
    ) -> String? {
        let filtered = targetRelativePaths.filter { $0 != activeDocumentRelativePath }
        guard !filtered.isEmpty else { return nil }
        let usesBibLaTeX = activeDocumentText.contains("\\addbibresource")
            || activeDocumentText.contains("biblatex")
        let lines = filtered.map { target -> String in
            let rel = WorkspacePathRules.relativePath(fromDirectory: baseDirectory, to: target)
            let ext = (target as NSString).pathExtension.lowercased()
            if activeDocumentIsMarkdown {
                if markdownImageExtensions.contains(ext) {
                    return "![](\(rel))"
                }
                let name = WorkspacePathRules.lastPathComponent(of: target)
                return "[\(name)](\(rel))"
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
        return lines.joined(separator: "\n")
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
    private enum CommandKind {
        case texInclude
        case graphics
        case bibliographyList
        case bibResource
    }

    private static let commands: [String: CommandKind] = [
        "input": .texInclude,
        "include": .texInclude,
        "subfile": .texInclude,
        "includegraphics": .graphics,
        "bibliography": .bibliographyList,
        "addbibresource": .bibResource,
    ]

    private static let verbatimEnvironments: Set<String> = [
        "verbatim", "verbatim*", "Verbatim", "Verbatim*", "BVerbatim", "LVerbatim",
        "lstlisting", "lstlisting*", "minted", "comment",
    ]

    public static func planUpdates(
        files: [String: String],
        oldPath: String,
        newPath: String,
        isDirectory: Bool,
        buildRootDirectory: String
    ) -> [TeXReferenceFileUpdate] {
        guard oldPath != newPath else { return [] }
        var updates: [TeXReferenceFileUpdate] = []
        for filePath in files.keys.sorted() {
            guard let text = files[filePath] else { continue }
            let fileDir = WorkspacePathRules.parentDirectory(of: filePath)
            let edits = findEdits(
                in: text,
                fileDirectory: fileDir,
                buildRootDirectory: buildRootDirectory,
                oldPath: oldPath,
                newPath: newPath,
                isDirectory: isDirectory
            )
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
        return updates
    }

    private static func findEdits(
        in source: String,
        fileDirectory: String,
        buildRootDirectory: String,
        oldPath: String,
        newPath: String,
        isDirectory: Bool
    ) -> [TeXReferenceEdit] {
        let bytes = Array(source.utf8)
        var edits: [TeXReferenceEdit] = []
        var index = 0
        var line = 1

        func advance(to target: Int) {
            while index < target {
                if bytes[index] == 10 { line += 1 }
                index += 1
            }
        }

        while index < bytes.count {
            let byte = bytes[index]
            if byte == 10 {
                line += 1
                index += 1
                continue
            }
            if byte == 37 { // %
                while index < bytes.count, bytes[index] != 10, bytes[index] != 13 { index += 1 }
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
                if bytes[index] == 10 { line += 1 }
                index += 1
                continue
            }
            let command = String(decoding: bytes[nameStart..<index], as: UTF8.self)
            if command == "verb" {
                if index < bytes.count, bytes[index] == 42 { index += 1 }
                if index < bytes.count {
                    let delim = bytes[index]
                    index += 1
                    while index < bytes.count, bytes[index] != delim, bytes[index] != 10, bytes[index] != 13 {
                        index += 1
                    }
                    if index < bytes.count, bytes[index] == delim { index += 1 }
                }
                continue
            }
            if command == "begin" {
                if let group = parseGroup(after: index, bytes: bytes) {
                    let env = String(decoding: bytes[group.contentStart..<group.contentEnd], as: UTF8.self)
                        .trimmingCharacters(in: .whitespacesAndNewlines)
                    advance(to: group.end)
                    if verbatimEnvironments.contains(env) {
                        let endMarker = Array(("\\end{" + env + "}").utf8)
                        if let found = findSubsequence(endMarker, in: bytes, from: index) {
                            advance(to: found + endMarker.count)
                        } else {
                            advance(to: bytes.count)
                        }
                    }
                }
                continue
            }
            guard let kind = commands[command] else { continue }
            let commandLine = line
            if index < bytes.count, bytes[index] == 42 { index += 1 } // optional *
            let afterOptions = skipOptionalArguments(after: index, bytes: bytes)
            advance(to: afterOptions)
            guard let group = parseGroup(after: index, bytes: bytes) else { continue }

            let contentStart = group.contentStart
            let contentEnd = group.contentEnd
            let rawContent = String(decoding: bytes[contentStart..<contentEnd], as: UTF8.self)

            if kind == .bibliographyList {
                var tokenStart = contentStart
                var cursor = contentStart
                while cursor <= contentEnd {
                    if cursor == contentEnd || bytes[cursor] == 44 {
                        var trimStart = tokenStart
                        var trimEnd = cursor
                        while trimStart < trimEnd, isWhitespace(bytes[trimStart]) { trimStart += 1 }
                        while trimEnd > trimStart, isWhitespace(bytes[trimEnd - 1]) { trimEnd -= 1 }
                        if trimStart < trimEnd {
                            let target = String(decoding: bytes[trimStart..<trimEnd], as: UTF8.self)
                            if let replacement = rewriteTarget(
                                target, kind: kind,
                                buildRootDirectory: buildRootDirectory,
                                fileDirectory: fileDirectory,
                                oldPath: oldPath, newPath: newPath, isDirectory: isDirectory
                            ), replacement != target {
                                let utf16Start = utf16Offset(in: source, utf8Offset: trimStart)
                                let utf16End = utf16Offset(in: source, utf8Offset: trimEnd)
                                edits.append(TeXReferenceEdit(
                                    utf16Location: utf16Start,
                                    utf16Length: utf16End - utf16Start,
                                    oldTarget: target,
                                    newTarget: replacement,
                                    line: commandLine
                                ))
                            }
                        }
                        tokenStart = cursor + 1
                    }
                    cursor += 1
                }
            } else {
                var trimStart = contentStart
                var trimEnd = contentEnd
                while trimStart < trimEnd, isWhitespace(bytes[trimStart]) { trimStart += 1 }
                while trimEnd > trimStart, isWhitespace(bytes[trimEnd - 1]) { trimEnd -= 1 }
                if trimStart < trimEnd, !rawContent.contains("\\") {
                    let target = String(decoding: bytes[trimStart..<trimEnd], as: UTF8.self)
                    if let replacement = rewriteTarget(
                        target, kind: kind,
                        buildRootDirectory: buildRootDirectory,
                        fileDirectory: fileDirectory,
                        oldPath: oldPath, newPath: newPath, isDirectory: isDirectory
                    ), replacement != target {
                        let utf16Start = utf16Offset(in: source, utf8Offset: trimStart)
                        let utf16End = utf16Offset(in: source, utf8Offset: trimEnd)
                        edits.append(TeXReferenceEdit(
                            utf16Location: utf16Start,
                            utf16Length: utf16End - utf16Start,
                            oldTarget: target,
                            newTarget: replacement,
                            line: commandLine
                        ))
                    }
                }
            }
            advance(to: group.end)
        }
        return edits
    }

    private static func rewriteTarget(
        _ target: String,
        kind: CommandKind,
        buildRootDirectory: String,
        fileDirectory: String,
        oldPath: String,
        newPath: String,
        isDirectory: Bool
    ) -> String? {
        guard !target.isEmpty, !target.hasPrefix("/") else { return nil }
        let hasDotSlash = target.hasPrefix("./")
        let bases = buildRootDirectory == fileDirectory ? [buildRootDirectory] : [buildRootDirectory, fileDirectory]

        switch kind {
        case .texInclude:
            return rewriteWithDefaultExtension(
                target, defaultExt: "tex", hasDotSlash: hasDotSlash, bases: bases,
                oldPath: oldPath, newPath: newPath, isDirectory: isDirectory
            )
        case .bibliographyList, .bibResource:
            return rewriteWithDefaultExtension(
                target, defaultExt: "bib", hasDotSlash: hasDotSlash, bases: bases,
                oldPath: oldPath, newPath: newPath, isDirectory: isDirectory
            )
        case .graphics:
            let oldExt = (oldPath as NSString).pathExtension
            let hasExt = !(target as NSString).pathExtension.isEmpty
            for base in bases {
                guard let resolved = resolve(target, relativeTo: base) else { continue }
                if isDirectory {
                    if resolved.hasPrefix(oldPath + "/") {
                        let suffix = String(resolved.dropFirst(oldPath.count + 1))
                        let updatedFull = newPath + "/" + suffix
                        return formatReplacement(updatedFull, relativeTo: base, dotSlash: hasDotSlash)
                    }
                } else {
                    let oldStem = oldExt.isEmpty ? oldPath : String(oldPath.dropLast(oldExt.count + 1))
                    if resolved == oldPath {
                        return formatReplacement(newPath, relativeTo: base, dotSlash: hasDotSlash)
                    }
                    if !hasExt && resolved == oldStem && graphicsExtensions.contains(oldExt.lowercased()) {
                        let newExt = (newPath as NSString).pathExtension
                        let newStem = newExt.isEmpty ? newPath : String(newPath.dropLast(newExt.count + 1))
                        return formatReplacement(newStem, relativeTo: base, dotSlash: hasDotSlash)
                    }
                }
            }
            return nil
        }
    }

    private static func rewriteWithDefaultExtension(
        _ target: String,
        defaultExt: String,
        hasDotSlash: Bool,
        bases: [String],
        oldPath: String,
        newPath: String,
        isDirectory: Bool
    ) -> String? {
        let dotExt = "." + defaultExt
        let hadDefaultExt = target.lowercased().hasSuffix(dotExt)
        let candidates: [(path: String, stripDefaultExt: Bool)] = hadDefaultExt
            ? [(target, false)]
            : [(target, false), (target + dotExt, true)]
        for base in bases {
            for candidate in candidates {
                guard let resolved = resolve(candidate.path, relativeTo: base) else { continue }
                if isDirectory {
                    guard resolved.hasPrefix(oldPath + "/") else { continue }
                    let suffix = String(resolved.dropFirst(oldPath.count + 1))
                    let updatedFull = newPath + "/" + suffix
                    let formatted = formatReplacement(updatedFull, relativeTo: base, dotSlash: hasDotSlash)
                    if candidate.stripDefaultExt && formatted.lowercased().hasSuffix(dotExt) {
                        return String(formatted.dropLast(dotExt.count))
                    }
                    return formatted
                } else if resolved == oldPath {
                    let formatted = formatReplacement(newPath, relativeTo: base, dotSlash: hasDotSlash)
                    if candidate.stripDefaultExt && formatted.lowercased().hasSuffix(dotExt) {
                        return String(formatted.dropLast(dotExt.count))
                    }
                    return formatted
                }
            }
        }
        return nil
    }

    /// Extensions graphicx tries for an extensionless `\includegraphics` target.
    private static let graphicsExtensions: Set<String> = [
        "pdf", "png", "jpg", "jpeg", "mps", "jbig2", "jb2", "eps", "ps", "bmp",
    ]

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

    private static func isLetter(_ byte: UInt8) -> Bool {
        (byte >= 65 && byte <= 90) || (byte >= 97 && byte <= 122)
    }

    private static func isWhitespace(_ byte: UInt8) -> Bool {
        byte == 32 || byte == 9 || byte == 10 || byte == 13
    }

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

    private static func parseGroup(after start: Int, bytes: [UInt8]) -> (contentStart: Int, contentEnd: Int, end: Int)? {
        var index = start
        while index < bytes.count, isWhitespace(bytes[index]) { index += 1 }
        guard index < bytes.count, bytes[index] == 123 else { return nil }
        let contentStart = index + 1
        var depth = 1
        index = contentStart
        while index < bytes.count, depth > 0 {
            if bytes[index] == 92 { index += 2; continue }
            if bytes[index] == 123 { depth += 1 }
            else if bytes[index] == 125 { depth -= 1 }
            index += 1
        }
        guard depth == 0 else { return nil }
        return (contentStart, index - 1, index)
    }

    private static func findSubsequence(_ needle: [UInt8], in haystack: [UInt8], from start: Int) -> Int? {
        guard !needle.isEmpty, start + needle.count <= haystack.count else { return nil }
        for i in start...(haystack.count - needle.count) {
            if haystack[i..<(i + needle.count)].elementsEqual(needle) { return i }
        }
        return nil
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
        resolveConflict: (String) -> WorkspaceConflictChoice
    ) -> WorkspaceTransferPlan {
        var taken = existingDestinationNames
        var takenNormalized = Set(caseInsensitive ? taken.map { $0.lowercased() } : Array(taken))
        var planned: [WorkspaceTransferPlan.Item] = []

        for source in sources {
            let key = caseInsensitive ? source.name.lowercased() : source.name
            if takenNormalized.contains(key) {
                switch resolveConflict(source.name) {
                case .keepBoth:
                    let unique = WorkspacePathRules.uniqueConflictName(
                        for: source.name,
                        isDirectory: source.isDirectory,
                        existingNames: taken,
                        caseInsensitive: caseInsensitive
                    )
                    taken.insert(unique)
                    takenNormalized.insert(caseInsensitive ? unique.lowercased() : unique)
                    planned.append(.init(
                        sourcePath: source.sourcePath,
                        destinationPath: WorkspacePathRules.join(directory: destinationDirectory, name: unique),
                        isDirectory: source.isDirectory,
                        replacesExisting: false
                    ))
                case .replace:
                    planned.append(.init(
                        sourcePath: source.sourcePath,
                        destinationPath: WorkspacePathRules.join(directory: destinationDirectory, name: source.name),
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
