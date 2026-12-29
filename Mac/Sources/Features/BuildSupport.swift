import BuildCore
import BuildFeature
import DocumentSessionCore
import Foundation
import LanguageCore
import ProjectCore
import ProjectFeature
import SettingsFeature
import TexDomain

/// Streams build output through the portable POSIX ProcessRunner so the log
/// updates live and cancellation terminates the whole spawned process group.
actor StreamingBuildExecutor: BuildProcessExecuting {
    private var running: [BuildID: Task<BuildCore.ProcessResult, Error>] = [:]

    func execute(
        _ request: BuildProcessRequest,
        output: @escaping @Sendable (BuildProcessOutput) async -> Void
    ) async throws -> BuildProcessResult {
        let runner = ProcessRunner()
        let handler: ProcessRunner.OutputHandler = { chunk in
            await output(BuildProcessOutput(
                channel: chunk.channel == .standardOutput ? .standardOutput : .standardError,
                bytes: chunk.bytes
            ))
        }
        let task = Task<BuildCore.ProcessResult, Error> {
            switch request.command {
            case let .direct(plan):
                let environment = await Self.buildEnvironment(plan.environment)
                do {
                    return try await runner.run(
                        DirectCommandPlan(
                            executable: plan.executable, arguments: plan.arguments,
                            workingDirectory: plan.workingDirectory,
                            environment: environment
                        ),
                        projectRoot: request.projectRoot,
                        sourceDirectory: request.sourceDirectory,
                        outputHandler: handler
                    )
                } catch let ProcessRunnerError.spawnFailed(code) {
                    let searchPath = if case let .inherit(overrides) = environment { overrides["PATH"] ?? "" } else { "" }
                    throw BuildProcessExecutorError.engineLaunchFailed(plan, searchPath: searchPath, code: code)
                }
            case let .loginShell(plan):
                return try await runner.runLoginShell(
                    LoginShellCommandPlan(
                        shellExecutable: plan.shellExecutable, command: plan.command,
                        workingDirectory: plan.workingDirectory,
                        environment: await Self.buildEnvironment(
                            plan.environment.defaultingTeXPrintLine(environment: ProcessInfo.processInfo.environment)),
                        authority: plan.authority
                    ),
                    projectRoot: request.projectRoot,
                    sourceDirectory: request.sourceDirectory,
                    outputHandler: handler
                )
            }
        }
        running[request.buildID] = task
        defer { running[request.buildID] = nil }
        let result = try await task.value
        switch result.termination {
        case let .exited(code):
            return BuildProcessResult(exitCode: code)
        case let .signaled(signal):
            return BuildProcessResult(exitCode: 128 + signal)
        }
    }

    func cancel(buildID: BuildID) async {
        running[buildID]?.cancel()
    }

    /// Finder does not load shell profiles. Include the standard macOS TeX
    /// locations for both the engine and subprocesses such as xdvipdfmx/bibtex.
    /// The exact equation preview reuses it so both find the same engine.
    static func buildEnvironment(_ policy: EnvironmentPolicy) async -> EnvironmentPolicy {
        guard case var .inherit(overrides) = policy else { return policy }
        let path = overrides["PATH"] ?? ProcessInfo.processInfo.environment["PATH"]
            ?? "/usr/bin:/bin:/usr/sbin:/sbin"
        var buildPath = path + ":/Library/TeX/texbin:/opt/homebrew/bin:/usr/local/bin"
        if let directory = try? await nativeBiberDirectory(in: buildPath) {
            buildPath = directory + ":" + buildPath
        }
        overrides["PATH"] = buildPath
        return .inherit(overrides: overrides)
    }

    /// Some MacTeX Biber launchers invoke a removed lipo option before Perl
    /// starts. Use the installed binary's native slice in our cache; the TeX
    /// installation stays untouched, and an updated binary gets a new cache.
    private static func nativeBiberDirectory(in path: String) async throws -> String? {
        let files = FileManager.default
        guard let source = path.split(separator: ":").map({ URL(fileURLWithPath: String($0)).appendingPathComponent("biber") })
            .first(where: { files.isExecutableFile(atPath: $0.path) }) else { return nil }
        let handle = try FileHandle(forReadingFrom: source)
        defer { try? handle.close() }
        guard let header = try handle.read(upToCount: 4),
              header == Data([0xca, 0xfe, 0xba, 0xbe]) || header == Data([0xca, 0xfe, 0xba, 0xbf]) else { return nil }
        #if arch(arm64)
        let architecture = "arm64"
        #else
        let architecture = "x86_64"
        #endif
        let attributes = try files.attributesOfItem(atPath: source.path)
        let modified = (attributes[.modificationDate] as? Date)?.timeIntervalSince1970 ?? 0
        let size = (attributes[.size] as? NSNumber)?.int64Value ?? 0
        let directory = try files.url(for: .cachesDirectory, in: .userDomainMask, appropriateFor: nil, create: true)
            .appendingPathComponent("\(AppIdentity.current.appFolderName)/tex-tools/\(architecture)-\(size)-\(modified)", isDirectory: true)
        let destination = directory.appendingPathComponent("biber")
        if !files.isExecutableFile(atPath: destination.path) {
            try files.createDirectory(at: directory, withIntermediateDirectories: true)
            let temporary = directory.appendingPathComponent(UUID().uuidString)
            defer { try? files.removeItem(at: temporary) }
            let result = try await ProcessRunner().run(DirectCommandPlan(executable: "/usr/bin/lipo",
                arguments: [source.path, "-thin", architecture, "-output", temporary.path]),
                projectRoot: directory, timeout: .seconds(15))
            guard result.termination == .exited(code: 0) else { return nil }
            try files.setAttributes([.posixPermissions: 0o755], ofItemAtPath: temporary.path)
            if !files.fileExists(atPath: destination.path) { try files.moveItem(at: temporary, to: destination) }
        }
        return directory.path
    }
}

enum WorkspaceBuildError: LocalizedError {
    case noActiveDocument
    case buildAlreadyRunning
    case customShellNotAcknowledged
    case texToolchainUnavailable

    var errorDescription: String? {
        switch self {
        case .noActiveDocument: "Open a .tex source before building."
        case .buildAlreadyRunning: "A build is already running."
        case .customShellNotAcknowledged: "Approve the custom command's shell authority in Settings before building."
        case .texToolchainUnavailable: "No LaTeX toolchain was found (latexmk/pdflatex/xelatex/lualatex)."
        }
    }
}

/// Resolves ordinary TeX inclusion trees without executing TeX or guessing by
/// basename. The existing language parser excludes comments/verbatim examples.
struct TeXProjectResolver {
    struct RawLink: Sendable {
        let name: String
        let ext: String
    }

    struct FileInfo: Sendable {
        let snapshot: LanguageFileSnapshot
        let isMain: Bool
        let rootHint: String?
        let rawLinks: [RawLink]
        let graphics: [SubmissionBundle.Graphic]
        /// Every `\graphicspath` list the file sets, in source order.
        let graphicsPaths: [[String]]
        /// The list in force where the file ends, outside its groups.
        var graphicsPathAtEnd: SubmissionBundle.GraphicsPathInForce = .unknown
        /// What `\import`, `\subimport` and `\InputIfFileExists` read: they own a
        /// chapter as `\input` does (R11M-22). The submission reads them itself.
        var importLinks: [RawLink] = []
    }

    /// A parse of a file on disk, or, with `source`, of an open tab's
    /// unsaved text (it has no `stamp`, so it never matches a disk version).
    /// A disk parse is reused while the file keeps its `stamp`, taken before
    /// the read; one read while the stamp was recent also needs its text to
    /// hash to `unsettled`.
    struct DiskEntry: Sendable {
        let info: FileInfo
        var source: String? = nil
        var stamp: FileStamp? = nil
        var unsettled: DiskContentHash? = nil
    }

    private var infos: [URL: FileInfo] = [:]
    /// Caller-owned like `diskCache`: refreshBuildTarget keeps it across
    /// calls and drops it when the project inventory changes.
    var canonicalCache: [URL: URL] = [:]
    var activeText: (url: URL, text: String)? {
        didSet {
            if let old = oldValue { infos.removeValue(forKey: canonical(old.url)) }
            if let current = activeText { infos.removeValue(forKey: canonical(current.url)) }
        }
    }
    /// Unsaved text of other open tabs, by canonical URL — read like
    /// `activeText` instead of the file on disk.
    var bufferTexts: [URL: String] = [:] {
        didSet {
            if !oldValue.isEmpty || !bufferTexts.isEmpty {
                for key in oldValue.keys { infos.removeValue(forKey: key) }
                for key in bufferTexts.keys { infos.removeValue(forKey: key) }
            }
        }
    }

    /// Caller-owned cache of disk-parsed files that survives a single
    /// resolution: refreshBuildTarget hands it in and takes it back, so
    /// unchanged project files skip disk reads, parsing, and link scans.
    /// The activeText override is consulted first and never enters it.
    var diskCache: [URL: DiskEntry] = [:]

    mutating func canonical(_ url: URL) -> URL {
        if let cached = canonicalCache[url] { return cached }
        let resolved = url.resolvingSymlinksInPath().standardizedFileURL
        canonicalCache[url] = resolved
        canonicalCache[resolved] = resolved
        return resolved
    }

    private static func parseFileInfo(file: URL, text: String, verbatimEnvironments: Set<String> = []) -> FileInfo? {
        guard let parsed = try? LanguageFileSnapshot(sourceID: file.path, revision: 0, source: text, includeTokens: false)
        else { return nil }
        let (commentFree, hasDocumentClass) = DeterministicTeXLexer.stripCommentsAndDetectDocumentClass(text)
        let activeCode = SubmissionBundle.blankingLiteralsAndVerbatim(commentFree, verbatimEnvironments: verbatimEnvironments)
        let rootHint = (captures(rootHintRegex, in: text) + captures(subfilesClassRegex, in: activeCode)).first
        var rawLinks = parsed.includes.map { RawLink(name: $0.target, ext: "tex") }
        rawLinks += captures(subfileRegex, in: activeCode).map { RawLink(name: $0, ext: "tex") }
        for group in captures(bibliographyRegex, in: activeCode) {
            rawLinks += group.split(separator: ",").map {
                RawLink(name: String($0).trimmingCharacters(in: .whitespaces), ext: "bib")
            }
        }
        rawLinks += captures(addbibresourceRegex, in: activeCode).map { RawLink(name: $0, ext: "bib") }
        let graphics = SubmissionBundle.graphics(in: activeCode)
        let importLinks = SubmissionBundle.references(in: text, verbatimEnvironments: verbatimEnvironments)
            .imports.map { RawLink(name: $0.name, ext: "tex") }
            + captures(inputIfFileExistsRegex, in: activeCode).map { RawLink(name: $0, ext: "tex") }
        return FileInfo(
            snapshot: parsed,
            isMain: hasDocumentClass,
            rootHint: rootHint,
            rawLinks: rawLinks,
            graphics: graphics.references,
            graphicsPaths: graphics.graphicsPaths,
            graphicsPathAtEnd: graphics.atEnd,
            importLinks: importLinks
        )
    }

    /// The UTF-8 text of a regular file of at most `maxTextBytes`; a pipe
    /// or device put at the path is refused instead of read.
    private static func readUTF8(_ file: URL) -> String? {
        (try? RegularFile.read(file, maxBytes: WorkspaceModel.maxTextBytes)).flatMap { String(data: $0, encoding: .utf8) }
    }

    private mutating func fileInfo(_ url: URL) -> FileInfo? {
        let file = canonical(url)
        if let cached = infos[file] { return cached }
        if let active = activeText, canonical(active.url) == file {
            guard let info = Self.parseFileInfo(file: file, text: active.text) else { return nil }
            infos[file] = info
            return info
        }
        if let text = bufferTexts[file] {
            // An unchanged draft is not parsed again on the next refresh.
            if let entry = diskCache[file], entry.source?.sameUTF8(text) == true {
                infos[file] = entry.info
                return entry.info
            }
            guard let info = Self.parseFileInfo(file: file, text: text) else { return nil }
            infos[file] = info
            diskCache[file] = DiskEntry(info: info, source: text)
            return info
        }
        let now = Date()
        guard let stamp = FileStamp.regularFile(file), stamp.size <= WorkspaceModel.maxTextBytes else { return nil }
        var read: String?
        if let entry = diskCache[file], entry.source == nil, entry.stamp == stamp {
            guard let expected = entry.unsettled else {
                infos[file] = entry.info
                return entry.info
            }
            read = Self.readUTF8(file)
            if let read, DiskContentHash.hashing(read) == expected {
                if !stamp.isRecent(now) { diskCache[file]?.unsettled = nil }
                infos[file] = entry.info
                return entry.info
            }
        }
        guard let text = read ?? Self.readUTF8(file), let info = Self.parseFileInfo(file: file, text: text) else { return nil }
        infos[file] = info
        // The stamp was taken before the read: a write since then changes it.
        diskCache[file] = DiskEntry(info: info, stamp: stamp, unsettled: stamp.isRecent(now) ? DiskContentHash.hashing(text) : nil)
        return info
    }

    /// A source the paper reads, also when it is not UTF-8: its commands
    /// are ASCII, and the file itself ships byte for byte.
    private mutating func sourceInfo(_ url: URL) -> FileInfo? {
        if let info = fileInfo(url) { return info }
        guard let data = try? RegularFile.read(canonical(url), maxBytes: WorkspaceModel.maxTextBytes) else { return nil }
        return Self.parseFileInfo(file: canonical(url), text: String(decoding: data, as: UTF8.self))
    }

    /// The main file's `\graphicspath` where its body ends, which the files
    /// it reads see unless they set their own.
    private mutating func mainGraphicsPath(_ main: URL) -> [String] {
        guard let info = fileInfo(main) else { return [] }
        return switch info.graphicsPathAtEnd {
        case let .declared(list): list
        case .inherited: []
        case .unknown: info.graphicsPaths.last ?? []
        }
    }

    private mutating func snapshot(_ url: URL) -> LanguageFileSnapshot? {
        fileInfo(url)?.snapshot
    }

    private static let rootHintRegex = try? NSRegularExpression(
        pattern: #"(?im)^\s*%\s*!\s*tex\s+root\s*=\s*(.+)$"#
    )
    private static let subfilesClassRegex = try? NSRegularExpression(
        pattern: #"\\documentclass\s*\[([^\]]+)\]\s*\{subfiles\}"#
    )
    private static let subfileRegex = try? NSRegularExpression(
        pattern: #"\\subfile(?:include)?\s*\{([^}]+)\}"#
    )
    private static let inputIfFileExistsRegex = try? NSRegularExpression(
        pattern: #"\\InputIfFileExists\*?\s*\{([^}]+)\}"#
    )
    private static let bibliographyRegex = try? NSRegularExpression(
        pattern: #"\\bibliography\s*\{([^}]+)\}"#
    )
    private static let addbibresourceRegex = try? NSRegularExpression(
        pattern: #"\\addbibresource(?:\s*\[[^\]]*\])?\s*\{([^}]+)\}"#
    )

    private static func captures(_ regex: NSRegularExpression?, in text: String) -> [String] {
        guard let regex else { return [] }
        return regex.matches(in: text, range: NSRange(location: 0, length: text.utf16.count)).map {
            (text as NSString).substring(with: $0.range(at: 1)).trimmingCharacters(in: .whitespacesAndNewlines)
        }
    }

    private static let texSuffixes: Set<String> = ["tex", "sty", "cls", "fd", "aux", "bbl", "def", "clo", "ldf"]

    private static func isReadableFile(_ url: URL) -> Bool {
        var isDirectory: ObjCBool = false
        return FileManager.default.fileExists(atPath: url.path, isDirectory: &isDirectory)
            && !isDirectory.boolValue
            && FileManager.default.isReadableFile(atPath: url.path)
    }

    private mutating func rootHint(_ url: URL) -> URL? {
        guard var hint = fileInfo(url)?.rootHint else { return nil }
        if hint.hasPrefix("\""), hint.hasSuffix("\"") { hint = String(hint.dropFirst().dropLast()) }
        let parent = url.deletingLastPathComponent()
        if Self.texSuffixes.contains((hint as NSString).pathExtension.lowercased()) {
            return canonical(parent.appendingPathComponent(hint))
        }
        let withTeX = parent.appendingPathComponent(hint + ".tex")
        let asWritten = parent.appendingPathComponent(hint)
        return canonical((Self.isReadableFile(withTeX) || !Self.isReadableFile(asWritten)) ? withTeX : asWritten)
    }

    private mutating func declaredRoot(_ url: URL) throws -> URL? {
        var file = canonical(url)
        var seen: Set<URL> = [file]
        var hasHint = false
        while let next = rootHint(file) {
            hasHint = true
            guard Self.isReadableFile(next) else { throw ResolutionError.invalidRoot }
            // R6BM-08: a file naming itself in `% !TeX root` declares itself the
            // root, not a cycle; its `\documentclass` may be in a file it reads (R12M-22).
            if next == file { return file }
            guard seen.insert(next).inserted else { throw ResolutionError.invalidRoot }
            file = next
        }
        return hasHint ? file : nil
    }

    private mutating func isMain(_ url: URL) -> Bool {
        guard url.pathExtension.lowercased() == "tex", let info = fileInfo(url) else { return false }
        return info.isMain
    }

    /// TeX resolves nested \input paths from the main document's working
    /// directory `base`. subfiles can additionally use local paths.
    private mutating func linkTarget(of name: String, ext: String, in file: URL, base: URL) -> URL? {
        namedTarget(name, ext: ext, in: [base, file.deletingLastPathComponent()]).map { canonical($0) }
    }

    /// The file a name written in the source opens: TeX drops the quotes of
    /// `"my fig"` and the braces of `{fig.v1}.png` (R11M-08).
    private static func fileName(_ name: String) -> String {
        name.filter { $0 != "\"" && $0 != "{" && $0 != "}" }
    }

    /// The first `name` in `directories`, under the name TeX opens it by: a
    /// link keeps its own name, which a submission must ship it under.
    private mutating func namedTarget(_ name: String, ext: String, in directories: [URL]) -> URL? {
        let name = Self.fileName(name)
        guard !name.isEmpty, !(name as NSString).isAbsolutePath else { return nil }
        let pathExt = (name as NSString).pathExtension.lowercased()
        let hasExt = ext.lowercased() == "tex" ? Self.texSuffixes.contains(pathExt) : pathExt == ext.lowercased()
        let names = hasExt ? [name] : [name + "." + ext, name]
        for path in names {
            for directory in directories {
                let candidate = directory.appendingPathComponent(path)
                guard Self.isReadableFile(candidate) else { continue }
                let lexical = candidate.standardizedFileURL
                // `..` after a linked folder leads elsewhere than its text says.
                return canonical(lexical) == canonical(candidate) ? lexical : canonical(candidate)
            }
        }
        return nil
    }

    /// `direct_links` — include/bibliography targets of one file, resolved
    /// against the main document's directory first, then the including
    /// file's. Only existing files are returned, canonicalized.
    private mutating func directLinks(of file: URL, base: URL, graphicsPath: [String]? = nil, main: URL? = nil) -> [URL] {
        guard let info = fileInfo(file) else { return [] }
        var targets: [URL] = []
        var seenTargets = Set<URL>()
        // shortcut: an import's name is looked up from main's and the file's folder, not
        // the import path; a `\subimport` whose name has folders of its own may be missed.
        for link in info.rawLinks + info.importLinks {
            if let target = linkTarget(of: link.name, ext: link.ext, in: file, base: base),
               seenTargets.insert(target).inserted { targets.append(target) }
        }
        if let graphicsPath {
            for graphic in info.graphics {
                if let target = self.graphic(graphic, in: file, base: base, mainGraphicsPath: graphicsPath, isMain: file == main),
                   seenTargets.insert(target).inserted { targets.append(target) }
            }
        }
        return targets
    }

    /// Collects every file reachable from `main` for a submission bundle:
    /// included `.tex` files, `\includegraphics` figures (resolving
    /// `\graphicspath`), `.bib` files, and local `.sty`/`.cls`/`.bst` files
    /// referenced by the sources. Local styles and classes are sources too:
    /// their own dependencies are followed. A file a conditional input tests
    /// ships too, or the paper takes its other branch. A required source
    /// found neither in the project nor by TeX's own search fails the export
    /// by name when a build's `recorders` (`.fls`) show TeX read it there; one
    /// only the text names (`\iffalse`, a false `\ifdraft`) is reported missing.
    /// What the build surely never reads, as after `\end{document}`, names no
    /// file of the bundle (R18M-05); one its recorder lists ships all the same.
    /// Only the newest recorder counts, and none older than a source (R11M-05);
    /// `recorder` says which, and is `.stale` too when a `.bib` changed after a
    /// second bibliography was made. `listings` are the files the build prints.
    /// `onDevice` says that the builds run on an SSH project's device (R12M-24).
    /// `examples` follows the listings that also run their body (R18M-07); once a current
    /// recorder tells what they read, their text names nothing.
    mutating func submissionInputs(for main: URL, projectRoot: URL? = nil, recorders: [URL] = [], onDevice: Bool = false, examples followsExamples: Bool = true) -> (
        files: [URL], missingFigures: [String], listings: [URL], recorder: SubmissionBundle.RecorderState
    ) {
        struct Visit: Hashable { let file: URL, path: URL }
        let main = canonical(main)
        let base = main.deletingLastPathComponent()
        let root = projectRoot.map { canonical($0) } ?? base
        // Each source with the directories its names are looked up in. The
        // import package puts the import path first, then the importing
        // file's directories, so `directories[0]` is the path `\subimport`
        // extends.
        // `example` is the text of a listing in the file that the build also runs.
        var queue: [(file: URL, directories: [URL], example: String?)] = [(main, [base], nil)]
        var seen: Set<Visit> = [Visit(file: main, path: base)]
        var sources: [(file: URL, directories: [URL], info: FileInfo?, isExample: Bool)] = []
        var bibStyles: [URL] = []
        var tested: [URL] = []
        var listings: [URL] = []
        var absent: [URL] = []
        // The export ships the build's own `.bbl` beside main.
        let jobName = main.deletingPathExtension().lastPathComponent
        let bbl = jobName + ".bbl"
        func require(_ name: String, in directory: URL) {
            let name = Self.fileName(name)
            guard !name.isEmpty, !name.contains("#"), !name.contains("\\") else { return }
            let named = (name as NSString).pathExtension.isEmpty ? name + ".tex" : name
            let file = directory.appendingPathComponent(named).standardizedFileURL
            // A file of the TeX installation (`glyphtounicode`) is not the project's.
            guard named != bbl, !absent.contains(file), Self.kpsewhichLine(name.hasPrefix("-") ? "./" + name : name, from: base) == nil
            else { return }
            absent.append(file)
        }
        // Every list a file sets, and none: where a figure's own file does
        // not tell, any of them may be the one set last.
        var graphicsPaths: [[String]] = [[]]
        var declaredVerbatim = Set<String>()
        // R18M-07: the listings among them that may also run their body.
        var examples = SubmissionBundle.tcolorboxExamples
        // A source may make a file, or name more folders, for `\IfFileExists`.
        var makesFiles = false
        let rootPath = root.path == "/" ? "/" : root.path + "/"

        for _ in 0..<4 {
            seen = [Visit(file: main, path: base)]
            queue = [(main, [base], nil)]
            sources = []
            bibStyles = []
            tested = []
            listings = []
            absent = []
            graphicsPaths = [[]]
            var nextDeclaredVerbatim = declaredVerbatim
            let knewFiles = makesFiles
            let knewExamples = examples
            var cursor = 0

            while cursor < queue.count {
                let (file, directories, example) = queue[cursor]
                cursor += 1
                // The folder the file really lies in: a linked folder cannot nest names without end.
                let lookup = directories + [canonical(file).deletingLastPathComponent()]
                let original = example == nil ? sourceInfo(file) : Self.parseFileInfo(file: file, text: example ?? "")
                // Blank custom verbatim blocks before computing inactiveBranches
                // so `\iffalse` inside custom verbatim never drops active chapters,
                // and links inside custom verbatim never trigger missing warnings.
                var code = original?.snapshot.source ?? ""
                let baseText: String
                let baseInfo: FileInfo?
                if original != nil, !declaredVerbatim.isEmpty {
                    code = SubmissionBundle.stripComments(code, verbatimEnvironments: declaredVerbatim)
                    let blanked = SubmissionBundle.blankingLiteralsAndVerbatim(code, verbatimEnvironments: declaredVerbatim)
                    baseText = blanked
                    baseInfo = Self.parseFileInfo(file: file, text: blanked, verbatimEnvironments: declaredVerbatim)
                } else {
                    baseText = code
                    baseInfo = original
                }
                if let source = original?.snapshot.source, SubmissionBundle.mayMakeTestedFiles(source) { makesFiles = true }
                var parsed = baseInfo
                if let snapshot = baseInfo?.snapshot {
                    var bytes = Array(baseText.utf8)
                    // The same offsets, with the bodies of the listings.
                    var printed = Array(code.utf8)
                    for range in snapshot.inactiveBranches.reversed() {
                        bytes.removeSubrange(range)
                        printed.removeSubrange(range)
                    }
                    // R18M-05: nor does what TeX never reads name a file.
                    let unread = SubmissionBundle.unreadRanges(
                        in: String(decoding: bytes, as: UTF8.self), isMain: file == main && example == nil, verbatimEnvironments: declaredVerbatim
                    ) { name in
                        // The build makes the files of its own name.
                        guard ((name as NSString).lastPathComponent as NSString).deletingPathExtension != jobName else { return .unknown }
                        if let found = namedTarget(name, ext: "tex", in: directories) {
                            // A link out of the project ships under no name.
                            return canonical(found).path.hasPrefix(rootPath) ? .found : .unknown
                        }
                        // TeX's own tree may hold any other name, and the last build or an SSH device this one.
                        guard name.hasPrefix("./") || name.hasPrefix("../"), !makesFiles, !onDevice,
                              namedTarget(name, ext: "tex", in: lookup) == nil else { return .unknown }
                        return .absent
                    }
                    for range in unread.reversed() {
                        bytes.removeSubrange(range)
                        printed.removeSubrange(range)
                    }
                    if followsExamples {
                        for body in SubmissionBundle.exampleBodies(
                            in: String(decoding: printed, as: UTF8.self), verbatimEnvironments: declaredVerbatim, examples: examples
                        ) { queue.append((file, directories, body)) }
                    }
                    if !snapshot.inactiveBranches.isEmpty || !unread.isEmpty {
                        parsed = Self.parseFileInfo(file: file, text: String(decoding: bytes, as: UTF8.self), verbatimEnvironments: declaredVerbatim)
                    }
                }
                sources.append((file, directories, parsed, example != nil))
                guard let info = parsed else { continue }
                let declarations = SubmissionBundle.blankingLiteralsAndVerbatim(
                    SubmissionBundle.stripComments(info.snapshot.source, verbatimEnvironments: declaredVerbatim),
                    verbatimEnvironments: declaredVerbatim
                )
                nextDeclaredVerbatim.formUnion(SubmissionBundle.declaredVerbatimEnvironments(in: declarations))
                examples.merge(SubmissionBundle.declaredExamples(in: declarations)) { $0 || $1 }
                for gp in info.graphicsPaths where !graphicsPaths.contains(gp) {
                    graphicsPaths.append(gp)
                }
                func push(_ target: URL, _ directories: [URL]) {
                    if seen.insert(Visit(file: target, path: directories[0])).inserted { queue.append((target, directories, nil)) }
                }
                // The text just parsed: the file may have changed on disk since.
                let references = SubmissionBundle.references(in: info.snapshot.source, verbatimEnvironments: declaredVerbatim)
                // `\IfFileExists{x}{\input{x}}{...}` reads `x` only when it exists.
                func stem(_ name: String) -> String { name.lowercased().hasSuffix(".tex") ? String(name.dropLast(4)) : name }
                let optional = Set(references.conditionals.map(stem))
                let activeInputs = Set(info.rawLinks.filter { $0.ext == "tex" }.map(\.name))
                // Keep missing-name warnings for skipped links, without adding
                // existing files from those branches to the bundle.
                for link in baseInfo?.rawLinks ?? [] where link.ext == "tex" {
                    if let target = namedTarget(link.name, ext: "tex", in: lookup) {
                        if activeInputs.contains(link.name) { push(target, directories) }
                    } else if !optional.contains(stem(link.name)) {
                        require(link.name, in: directories[0])
                    }
                }
                for imported in references.imports {
                    let path = (imported.isRelative ? directories[0] : base).appendingPathComponent(imported.path, isDirectory: true)
                    guard let target = namedTarget(imported.name, ext: "tex", in: lookup) else {
                        if !optional.contains(stem(imported.name)) { require(imported.name, in: imported.isRelative ? directories[0] : base) }
                        continue
                    }
                    // TeX itself stops at 15 nested files.
                    if directories.count < 15 {
                        push(target, [canonical(path)] + directories)
                    }
                }
                for name in references.conditionals {
                    guard let target = namedTarget(name, ext: "tex", in: lookup) else { continue }
                    if BuildInputs.contains(target.path) || Self.texSuffixes.contains(target.pathExtension.lowercased()) {
                        push(target, directories)
                    } else {
                        tested.append(target)
                    }
                }
                for style in references.styles {
                    guard let target = namedTarget(style.name, ext: style.ext, in: lookup) else { continue }
                    if style.ext == "bst" { bibStyles.append(target) } else { push(target, directories) }
                }
                // R11M-06, R11M-08: what the build prints as written, glossary sources and data files.
                for name in references.listings {
                    if let target = namedTarget(name, ext: "tex", in: lookup) {
                        listings.append(target)
                        tested.append(target)
                    } else if !optional.contains(stem(name)) {
                        require(name, in: directories[0])
                    }
                }
                for name in references.glossaries {
                    if let target = namedTarget(name, ext: "tex", in: lookup) {
                        push(target, directories)
                    } else if !optional.contains(stem(name)) {
                        require(name, in: directories[0])
                    }
                }
                for name in references.data {
                    if let target = namedTarget(name, ext: (name as NSString).pathExtension, in: lookup) { tested.append(target) }
                }
            }

            if nextDeclaredVerbatim.isSubset(of: declaredVerbatim), makesFiles == knewFiles, examples == knewExamples {
                break
            }
            declaredVerbatim = nextDeclaredVerbatim
        }

        var files: [URL] = []
        var fileSet: Set<URL> = []
        var missing: [String] = []

        func push(_ url: URL) {
            if fileSet.insert(url).inserted { files.append(url) }
        }
        for source in sources { push(source.file) }
        bibStyles.forEach(push)
        tested.forEach(push)
        // What a build read fails the export when it is gone; a name only the
        // text holds may sit in a branch TeX skips, so it is only reported.
        // An older recorder than a source may name a file the paper no longer
        // reads, or miss one it now reads (R11M-05).
        var recorder = SubmissionBundle.newestRecorder(
            [main.deletingPathExtension().appendingPathExtension("fls")] + recorders, sources: sources.map { $0.file }
        )
        var read = Set<String>()
        var recorded: (inputs: [URL], missing: [URL]) = ([], [])
        if let url = recorder.recorder, let data = try? RegularFile.read(url, maxBytes: WorkspaceModel.maxTextBytes) {
            let fls = String(decoding: data, as: UTF8.self)
            let projectRecorded = SubmissionBundle.recordedProjectInputs(
                fls, root: root, workingDirectory: base, recorder: url, onDevice: onDevice
            )
            if SubmissionBundle.hasNewerRecordedSource(projectRecorded.inputs, than: url) {
                recorder = (nil, .stale)
            } else {
                for path in SubmissionBundle.recordedInputs(fls, root: root, workingDirectory: base, onDevice: onDevice) {
                    let file = URL(fileURLWithPath: path)
                    read.insert(canonical(file.deletingLastPathComponent()).appendingPathComponent(file.lastPathComponent).path)
                }
                recorded = projectRecorded
                recorded.inputs.removeAll { fileSet.contains($0) }
                recorded.inputs.forEach(push)
            }
        }
        if followsExamples, recorder.state == .used, sources.contains(where: { $0.isExample }) {
            return submissionInputs(for: main, projectRoot: projectRoot, recorders: recorders, onDevice: onDevice, examples: false)
        }
        for file in absent {
            if read.contains(file.path) {
                push(file)
            } else {
                let rel = file.path.hasPrefix(base.path + "/") ? String(file.path.dropFirst(base.path.count + 1)) : file.lastPathComponent
                if !missing.contains(rel) { missing.append(rel) }
            }
        }

        for (file, directories, parsed, isExample) in sources {
            guard let info = parsed else { continue }
            for link in info.rawLinks where link.ext != "tex" {
                if let target = namedTarget(link.name, ext: link.ext, in: [base, canonical(file).deletingLastPathComponent()]) {
                    push(target)
                }
            }
            // `\includegraphics{#1}` in a style defines a macro; it names no figure.
            let isStyle = ["sty", "cls"].contains(file.pathExtension.lowercased())
            for graphic in info.graphics {
                let lists: [[String]] = switch graphic.graphicsPath {
                case let .declared(list): [list]
                // TeX reads the main file first, with no list set.
                case .inherited where file == main && !isExample: [[]]
                case .inherited, .unknown: graphicsPaths
                }
                // R19M-24: search chapter folder only after main dir and `\graphicspath` entries fail.
                let targets = graphicFiles(
                    graphic.name,
                    base: base,
                    graphicsPaths: lists,
                    directories: directories,
                    fallbackDirectory: canonical(file).deletingLastPathComponent()
                )
                if !targets.isEmpty {
                    targets.forEach(push)
                } else if !missing.contains(graphic.name),
                          !(isStyle && (graphic.name.contains("#") || graphic.name.contains("\\"))) {
                    missing.append(graphic.name)
                }
            }
            // R19M-05: bundle only explicitly referenced local `fontspec` `Path=` font files.
            let fontspec = SubmissionBundle.fontspecFonts(in: info.snapshot.source, verbatimEnvironments: declaredVerbatim)
            for candidates in fontspec.referenced {
                var foundFont: URL? = nil
                for candidate in candidates {
                    if let target = namedTarget(candidate, ext: (candidate as NSString).pathExtension, in: [base]),
                       canonical(target).path.hasPrefix(rootPath) {
                        foundFont = target
                        break
                    }
                }
                if let foundFont {
                    push(foundFont)
                } else if let label = candidates.first, !missing.contains(label) {
                    missing.append(label)
                }
            }
            for unresolvedFont in fontspec.unresolved where !missing.contains(unresolvedFont) {
                missing.append(unresolvedFont)
            }
            // R19M-09: bundle `xr` `\externaldocument` `.aux` files (or report missing).
            let lookupDirs = directories + [canonical(file).deletingLastPathComponent()]
            for auxName in SubmissionBundle.externalDocuments(in: info.snapshot.source, verbatimEnvironments: declaredVerbatim) {
                if let target = namedTarget(auxName, ext: "aux", in: lookupDirs),
                   canonical(target).path.hasPrefix(rootPath) {
                    push(target)
                } else if !missing.contains(auxName) {
                    missing.append(auxName)
                }
            }
        }
        if let url = recorder.recorder {
            let unusable = SubmissionBundle.unusableToolOutputs(recorded, recorder: url, files: files, root: root, mainDirectory: base)
            // Only separately generated tool outputs can be rebuilt from
            // the bundle. A missing recorder-only input must fail export.
            recorded.missing.filter { !unusable.absent.contains($0) }.forEach(push)
            missing += unusable.absent.map(\.lastPathComponent).filter { !missing.contains($0) }
            if !unusable.outdated.isEmpty {
                files.removeAll { unusable.outdated.contains($0) }
                recorder.state = .stale
            }
        }
        return (files, missing, listings, recorder.state)
    }

    /// Where TeX finds `\includegraphics{name}` written in `file` (Go to
    /// Definition): under the `\graphicspath` in force at its first use
    /// there, else the main document's where it ends.
    mutating func graphic(_ name: String, in file: URL, main: URL) -> URL? {
        let main = canonical(main)
        let file = canonical(file)
        let graphic = fileInfo(file)?.graphics.first { $0.name == name }
            ?? SubmissionBundle.Graphic(name: name, graphicsPath: .unknown)
        return self.graphic(graphic, in: file, base: main.deletingLastPathComponent(),
                            mainGraphicsPath: mainGraphicsPath(main), isMain: file == main)
    }

    /// The one file a figure opens to: TeX's first candidate under the list
    /// its file sets, else under `mainGraphicsPath`, the main file's at its end.
    private mutating func graphic(
        _ graphic: SubmissionBundle.Graphic, in file: URL, base: URL, mainGraphicsPath: [String], isMain: Bool
    ) -> URL? {
        let list = switch graphic.graphicsPath {
        case let .declared(declared): declared
        case .inherited where isMain: [String]()
        case .inherited, .unknown: mainGraphicsPath
        }
        // R19M-24: search chapter folder only after main dir and `\graphicspath` entries fail.
        return graphicFiles(graphic.name, base: base, graphicsPaths: [list],
                            directories: [], fallbackDirectory: file.deletingLastPathComponent()).first.map { canonical($0) }
    }

    /// The files TeX may read for `\includegraphics{name}` with the main
    /// document in `base`, in TeX's order (`TeXLookupOrder`), under the name it
    /// reads them by: a link keeps its own name, which a flattened paper
    /// still uses. `directories` (import paths) are passed via `searchPrefixes`
    /// so they are searched before `base` and `\graphicspath` entries;
    /// `fallbackDirectory` (the chapter's own folder) is checked only after
    /// main dir and `\graphicspath` entries fail (R19M-24).
    private func graphicFiles(
        _ name: String, base: URL, graphicsPaths: [[String]], directories: [URL], fallbackDirectory: URL? = nil
    ) -> [URL] {
        func relativePrefix(_ directory: URL) -> String {
            let from = base.standardizedFileURL.pathComponents
            let to = directory.standardizedFileURL.pathComponents
            let common = zip(from, to).prefix { $0 == $1 }.count
            return (Array(repeating: "..", count: from.count - common) + to.dropFirst(common)).map { $0 + "/" }.joined()
        }
        let prefixes = directories.filter { $0.standardizedFileURL != base.standardizedFileURL }.map(relativePrefix)
        var seen = Set<String>()
        let unique = prefixes.filter { seen.insert($0).inserted }
        let mainDirPath = String(base.standardizedFileURL.path.dropFirst())
        let fileName = Self.fileName(name)
        // Paths relative to `/`, the root TeXLookupOrder keeps candidates under.
        let primary = SubmissionBundle.graphicFiles(
            fileName,
            mainDirectory: mainDirPath,
            graphicsPaths: graphicsPaths,
            searchPrefixes: unique,
            exists: { Self.isReadableFile(URL(fileURLWithPath: "/" + $0)) }
        ).map { URL(fileURLWithPath: "/" + $0) }
        if !primary.isEmpty { return primary }
        guard let fallback = fallbackDirectory?.standardizedFileURL,
              fallback != base.standardizedFileURL,
              !directories.contains(where: { $0.standardizedFileURL == fallback }) else {
            return primary
        }
        return SubmissionBundle.graphicFiles(
            fileName,
            mainDirectory: String(fallback.path.dropFirst()),
            graphicsPaths: [[]],
            searchPrefixes: [],
            exists: { Self.isReadableFile(URL(fileURLWithPath: "/" + $0)) }
        ).map { URL(fileURLWithPath: "/" + $0) }
    }

    mutating func documentProject(active: URL?, main: URL?, root: URL?, files: [URL]) -> DocumentProject {
        guard let active, let root else { return DocumentProject() }
        let markdown = ["md", "markdown"].contains(active.pathExtension.lowercased())
        let main = canonical(markdown ? active : (main ?? active))
        let base = main.deletingLastPathComponent()
        let rootPath = canonical(root).path
        let prefix = rootPath == "/" ? "/" : rootPath + "/"
        func relative(_ canonicalURL: URL) -> String? {
            let path = canonicalURL.path
            return path.hasPrefix(prefix) ? String(path.dropFirst(prefix.count)) : nil
        }
        guard let mainPath = relative(main) else { return DocumentProject() }
        let canonicalFiles = files.map { canonical($0) }
        let paths = canonicalFiles.compactMap(relative)
        let available = Set(canonicalFiles)
        var links: [String: [String]] = [:]
        var seen = Set<URL>()
        var pending = [main]
        let graphicsPath = mainGraphicsPath(main)
        while let file = pending.popLast() {
            guard seen.insert(file).inserted, file.pathExtension.lowercased() == "tex",
                  let path = relative(file) else { continue }
            let children = directLinks(of: file, base: base, graphicsPath: graphicsPath, main: main)
                .filter { available.contains($0) }
            links[path] = children.compactMap(relative)
            pending.append(contentsOf: children)
        }
        return buildDocumentProject(main: mainPath, paths: paths, dependencies: links)
    }

    /// `direct_dependencies` — the main document's own bibliography and
    /// included files, one level only; the sidebar nests these under it.
    mutating func directDependencies(main: URL) -> [URL] {
        let file = canonical(main)
        guard file.pathExtension.lowercased() == "tex" else { return [] }
        return directLinks(of: file, base: file.deletingLastPathComponent())
    }

    /// Citation keys follow this manuscript's resources, including shared
    /// references reached through included chapters. Undeclared .bib files
    /// fall back to this manuscript's directory only.
    mutating func bibliographyFiles(main: URL?, files: [URL]) -> [URL] {
        let linked = main.map { linkedBibliographyFiles(of: $0) } ?? []
        if !linked.isEmpty { return linked }
        return files.filter { $0.pathExtension.lowercased() == "bib"
            && (main == nil || $0.deletingLastPathComponent() == main?.deletingLastPathComponent()) }
    }

    /// The existing .bib files that `main` and its includes name in
    /// `\bibliography`/`\addbibresource`, by path.
    mutating func linkedBibliographyFiles(of main: URL) -> [URL] {
        dependencies(of: main).filter { $0.pathExtension.lowercased() == "bib" }.sorted { $0.path < $1.path }
    }

    /// What TeX's own search says about a declared .bib the project lacks.
    enum TeXLibrary {
        /// TeX finds no file of that name: the import may create it beside main.
        case missing
        /// The user's own file elsewhere (TEXMFHOME, BIBINPUTS), symlinks
        /// resolved so a write never replaces a link by a copy.
        case own(URL)
        /// A file outside the user's trees: TeX Live and MiKTeX carry
        /// `sample.bib`, `xampl.bib` and more, which are not the user's to
        /// write and which a file of that name beside main would hide.
        case shipped
    }

    /// What TeX's search from `directory` says about `name`. `.missing` also
    /// without a TeX installation or an answer within two seconds.
    static func kpsewhich(_ name: String, from directory: URL) -> TeXLibrary {
        // A name from the document is never read as an option.
        guard let hit = kpsewhichLine(name.hasPrefix("-") ? "./" + name : name, from: directory) else { return .missing }
        let found = URL(fileURLWithPath: hit, relativeTo: directory).standardizedFileURL
        let resolved = found.resolvingSymlinksInPath()
        guard FileManager.default.isReadableFile(atPath: resolved.path) else { return .missing }
        var roots = [kpsewhichLine("-var-value=TEXMFHOME", from: directory)].compactMap { $0 }
        for variable in ["BIBINPUTS", "TEXBIB"] {
            for entry in (ProcessInfo.processInfo.environment[variable] ?? "").split(separator: ":") {
                // kpathsea expands a leading `!!`, `~` and `$HOME` itself.
                var entry = String(entry)
                while entry.hasPrefix("!!") { entry.removeFirst(2) }
                if let prefix = ["~", "$HOME", "${HOME}"].first(where: { entry == $0 || entry.hasPrefix($0 + "/") }) {
                    entry = NSHomeDirectory() + entry.dropFirst(prefix.count)
                }
                roots.append(entry)
            }
        }
        let own = roots.map { URL(fileURLWithPath: $0, relativeTo: directory).standardizedFileURL }.contains { root in
            found.path.hasPrefix(root.path + "/") || resolved.path.hasPrefix(root.resolvingSymlinksInPath().path + "/")
        }
        return own ? .own(resolved) : .shipped
    }

    /// The first line `kpsewhich argument` prints when run in `directory`.
    private static func kpsewhichLine(_ argument: String, from directory: URL) -> String? {
        let path = (ProcessInfo.processInfo.environment["PATH"] ?? "/usr/bin:/bin") + ":/Library/TeX/texbin:/opt/homebrew/bin:/usr/local/bin"
        guard let tool = path.split(separator: ":").map({ URL(fileURLWithPath: String($0)).appendingPathComponent("kpsewhich") })
            .first(where: { FileManager.default.isExecutableFile(atPath: $0.path) }) else { return nil }
        let process = Process()
        process.executableURL = tool
        process.arguments = [argument]
        process.currentDirectoryURL = directory
        let output = Pipe()
        process.standardOutput = output
        process.standardError = FileHandle.nullDevice
        guard (try? process.run()) != nil else { return nil }
        // An mktex* helper it started may hold the pipe: two seconds in all.
        let data = PipeDrain.drain(output.fileHandleForReading.fileDescriptor, until: .now + .seconds(2))
        if process.isRunning { process.terminate() }
        process.waitUntilExit()
        let line = String(decoding: data, as: UTF8.self).split(separator: "\n").first.map { $0.trimmingCharacters(in: .whitespaces) }
        return line?.isEmpty == false ? line : nil
    }

    /// The first `\bibliography`/`\addbibresource` file `main` or its
    /// includes name, where the build looks for it first (`.bib` added unless
    /// it already ends in `.bib`), whether or not it exists yet.
    mutating func firstDeclaredBibliography(of main: URL) -> URL? {
        let main = canonical(main)
        let base = main.deletingLastPathComponent()
        var seen = Set<URL>()
        var pending = [main]
        while let file = pending.popLast() {
            guard seen.insert(file).inserted, file.pathExtension.lowercased() == "tex",
                  let info = fileInfo(file) else { continue }
            if let link = info.rawLinks.first(where: { $0.ext == "bib" }) {
                // `\jobname` and other macros name no file the app can create.
                guard !link.name.contains("\\"), !link.name.contains("#") else { return nil }
                let name = (link.name as NSString).pathExtension.lowercased() == "bib" ? link.name : link.name + ".bib"
                return URL(fileURLWithPath: name, relativeTo: base).standardizedFileURL
            }
            pending.append(contentsOf: directLinks(of: file, base: base).reversed())
        }
        return nil
    }

    /// The language index behind the outline, labels and static
    /// diagnostics: `main` and every .tex file it includes, plus
    /// `bibliographies` parsed as BibTeX. When there is no main, or the
    /// active .tex file is outside its tree, the active file alone is
    /// indexed (`isProject` false: references to other files cannot be
    /// checked). `bibtexCache` keeps .bib parses across refreshes the way
    /// `diskCache` keeps LaTeX ones.
    mutating func languageIndex(
        main: URL?,
        active: URL?,
        bibliographies: [URL],
        bibtexCache: inout [URL: (stamp: FileStamp, snapshot: LanguageFileSnapshot)]
    ) -> (index: ProjectLanguageIndex, root: String, isProject: Bool)? {
        let activeFile = active.map { canonical($0) }.flatMap { $0.pathExtension.lowercased() == "tex" ? $0 : nil }
        var root = main.map { canonical($0) }
        var files = root.map { dependencies(of: $0).filter { $0.pathExtension.lowercased() == "tex" } } ?? []
        var isProject = true
        if let activeFile, !files.contains(activeFile) {
            root = activeFile
            files = [activeFile]
            isProject = false
        }
        guard let root else { return nil }
        var snapshots = files.sorted { $0.path < $1.path }.compactMap { snapshot($0) }
        for bib in Set(bibliographies.map { canonical($0) }).sorted(by: { $0.path < $1.path }) {
            if let text = activeText.flatMap({ canonical($0.url) == bib ? $0.text : nil }) ?? bufferTexts[bib] {
                if let parsed = try? LanguageFileSnapshot(sourceID: bib.path, revision: 0, source: text, dialect: .bibtex, includeTokens: false) {
                    snapshots.append(parsed)
                }
                continue
            }
            // Taken before the read, so a write during it changes the stamp.
            guard let stamp = FileStamp.regularFile(bib), stamp.size <= WorkspaceModel.maxTextBytes else { continue }
            if let entry = bibtexCache[bib], entry.stamp == stamp {
                snapshots.append(entry.snapshot)
                continue
            }
            guard let text = Self.readUTF8(bib),
                  let parsed = try? LanguageFileSnapshot(sourceID: bib.path, revision: 0, source: text, dialect: .bibtex, includeTokens: false)
            else { continue }
            // A stamp from the current clock tick may not move on the next write.
            bibtexCache[bib] = stamp.isRecent(Date()) ? nil : (stamp, parsed)
            snapshots.append(parsed)
        }
        guard let index = try? ProjectLanguageIndex(snapshots: snapshots) else { return nil }
        // R19M-25: when any include in the root tree cannot be statically resolved
        // (macro-driven includes, `\input@path`, `\foreach`, unresolved `\import`, etc.),
        // mark `isProject` false so missing-label/citation diagnostics are suppressed
        // without touching `PitexApp.swift`.
        if isProject, hasUnresolvedOrDynamicIncludes(in: files, main: root) {
            isProject = false
        }
        return (index, root.path, isProject)
    }

    private static let dynamicIncludeRegex = try? NSRegularExpression(
        pattern: #"\\(?:(?:sub)?(?:import|includefrom|inputfrom)\*?\s*\{([^}]*)\}\s*\{([^}]*)\}|(?:input|include|subfile|subfileinclude)\b\*?\s*(?:\{([^}]*)\}|([^\s{}%]+)))"#
    )
    private static let macroDefRegex = try? NSRegularExpression(
        pattern: #"\\(?:(?:re)?newcommand|providecommand|DeclareRobustCommand|(?:New|Renew|Provide|Declare)DocumentCommand|[egx]?def)\b\*?\s*(?:\{\s*)?\\([A-Za-z@]+)(?:\s*\})?(?:\s*\[(?:[^\[\]{}]|\{[^{}]*\})*\])*"#
    )

    /// True when any `.tex` file in `files` has an active include whose target
    /// cannot be statically resolved (e.g. via `\input@path`, a invoked reader
    /// macro, `\foreach`, or macro-containing `\import`) (R19M-25).
    private mutating func hasUnresolvedOrDynamicIncludes(in files: [URL], main: URL) -> Bool {
        let base = main.deletingLastPathComponent()
        var activeTexts: [(file: URL, text: String)] = []
        for file in files {
            guard let info = fileInfo(file) else { continue }
            var bytes = Array(info.snapshot.source.utf8)
            for range in info.snapshot.inactiveBranches.reversed() where range.upperBound <= bytes.count {
                bytes.removeSubrange(range)
            }
            let active = SubmissionBundle.blankingLiteralsAndVerbatim(
                SubmissionBundle.stripComments(String(decoding: bytes, as: UTF8.self))
            )
            activeTexts.append((file, active))
        }
        let allActive = activeTexts.map(\.text).joined(separator: "\n")

        func enclosingMacroName(in text: String, at offset: Int) -> String? {
            guard let macroDefRegex = Self.macroDefRegex else { return nil }
            let bytes = Array(text.utf8)
            let prefix = String(decoding: bytes.prefix(offset), as: UTF8.self)
            let ns = prefix as NSString
            var holder: String? = nil
            for match in macroDefRegex.matches(in: prefix, range: NSRange(location: 0, length: ns.length)) {
                let name = ns.substring(with: match.range(at: 1))
                var p = prefix.utf8.distance(from: prefix.startIndex, to: Range(match.range, in: prefix)!.upperBound)
                while p < bytes.count, bytes[p] != 0x7B { p += 1 }
                guard p < bytes.count, bytes[p] == 0x7B else { continue }
                let bodyStart = p + 1
                var depth = 1
                p += 1
                while p < bytes.count, depth > 0 {
                    if bytes[p] == 0x5C { p += 2; continue }
                    if bytes[p] == 0x7B { depth += 1 }
                    else if bytes[p] == 0x7D { depth -= 1 }
                    p += 1
                }
                if depth == 0, offset >= bodyStart, offset < p {
                    holder = name
                }
            }
            return holder
        }

        func macroIsInvoked(_ name: String) -> Bool {
            guard let useRegex = try? NSRegularExpression(pattern: #"\\"# + NSRegularExpression.escapedPattern(for: name) + #"(?![A-Za-z@])"#) else {
                return true
            }
            let defHead = #"\\(?:(?:re)?newcommand|providecommand|DeclareRobustCommand|(?:New|Renew|Provide|Declare)DocumentCommand|[egx]?def)\b\*?\s*(?:\{\s*)?\\"#
                + NSRegularExpression.escapedPattern(for: name) + #"(?![A-Za-z@])"#
            let defRegex = try? NSRegularExpression(pattern: defHead)
            let ns = allActive as NSString
            let full = NSRange(location: 0, length: ns.length)
            let defCount = defRegex?.numberOfMatches(in: allActive, range: full) ?? 0
            let useCount = useRegex.numberOfMatches(in: allActive, range: full)
            return useCount > defCount
        }

        func stem(_ name: String) -> String {
            name.lowercased().hasSuffix(".tex") ? String(name.dropLast(4)) : name
        }

        for (file, active) in activeTexts {
            guard let dynamicIncludeRegex = Self.dynamicIncludeRegex else { continue }
            let optional = Set(SubmissionBundle.references(in: active).conditionals.map(stem))
            let ns = active as NSString
            for match in dynamicIncludeRegex.matches(in: active, range: NSRange(location: 0, length: ns.length)) {
                let rawRange = Range(match.range, in: active)!
                let offset = active.utf8.distance(from: active.startIndex, to: rawRange.lowerBound)
                let target: String
                if match.range(at: 1).location != NSNotFound {
                    let dir = ns.substring(with: match.range(at: 1)).trimmingCharacters(in: .whitespacesAndNewlines)
                    let name = ns.substring(with: match.range(at: 2)).trimmingCharacters(in: .whitespacesAndNewlines)
                    target = dir.isEmpty || dir.hasSuffix("/") ? dir + name : dir + "/" + name
                } else {
                    let idx = match.range(at: 3).location != NSNotFound ? 3 : 4
                    target = ns.substring(with: match.range(at: idx)).trimmingCharacters(in: .whitespacesAndNewlines)
                }
                guard !target.isEmpty else { continue }
                if target.contains("\\") || target.contains("#") {
                    if let macro = enclosingMacroName(in: active, at: offset) {
                        if macroIsInvoked(macro) { return true }
                    } else {
                        return true
                    }
                    continue
                }
                if !optional.contains(stem(target)), linkTarget(of: target, ext: "tex", in: file, base: base) == nil {
                    return true
                }
            }
        }
        return false
    }

    /// Prose words over `main` (else `active`) and the .tex files it reaches
    /// without going through a file it inputs before `\begin{document}`,
    /// or nil when fewer than two are reached or `active` is not one of
    /// them. Open buffers stand in for their files. Mirrors Rust
    /// `refresh_project_word_count`.
    /// shortcut: recounts every file on each structure pass; cache the count per snapshot if large theses get slow.
    mutating func projectWordCount(main: URL?, active: URL?) -> Int? {
        guard let active = active.map({ canonical($0) }) else { return nil }
        let main = main.map { canonical($0) } ?? active
        let base = main.deletingLastPathComponent()
        var seen = Set(ProseText.preambleInputs(snapshot(main)?.source ?? "").compactMap { name in
            linkTarget(of: name, ext: "tex", in: main, base: base)
        })
        var counted: [URL] = []
        var pending = [main]
        while let file = pending.popLast() {
            guard file.pathExtension.lowercased() == "tex", seen.insert(file).inserted else { continue }
            counted.append(file)
            pending.append(contentsOf: directLinks(of: file, base: base))
        }
        guard counted.count > 1, counted.contains(active) else { return nil }
        return counted.reduce(0) { total, file in total + (snapshot(file).map { ProseText.wordCount($0.source) } ?? 0) }
    }

    private mutating func dependencies(of main: URL) -> Set<URL> {
        let base = main.deletingLastPathComponent()
        var visited = Set<URL>()
        var pending = [canonical(main)]
        while let file = pending.popLast() {
            guard visited.insert(file).inserted, file.pathExtension.lowercased() == "tex" else { continue }
            pending.append(contentsOf: directLinks(of: file, base: base))
        }
        return visited
    }

    mutating func resolve(active: URL?, files: [URL], preferred: URL? = nil) throws -> URL? {
        if let active, let declared = try declaredRoot(active) { return declared }
        if let active, isMain(active) { return canonical(active) }
        let mains = files.filter { isMain($0) }.map { canonical($0) }
        let activeCanonical = active.map { canonical($0) }
        if let active, let activeCanonical, active.pathExtension.lowercased() == "bbl",
           let main = mains.first(where: { $0.deletingPathExtension() == activeCanonical.deletingPathExtension() }) { return main }
        let owners = activeCanonical.map { file in mains.filter { dependencies(of: $0).contains(file) } } ?? []
        if let preferred {
            let preferredCanonical = canonical(preferred)
            if owners.contains(preferredCanonical) { return preferredCanonical }
        }
        if owners.count == 1 { return owners[0] }
        if owners.isEmpty, mains.count == 1 { return mains[0] }
        if mains.count > 1 { throw ResolutionError.ambiguous }
        return nil
    }

    mutating func initialDocument(in files: [URL]) -> URL? {
        let mains = files.filter { isMain($0) }
        // The last-ditch fallback stays textual — .tex first like before,
        // then the first other source the editor opens; figures share the
        // project list but never open in the editor.
        return mains.first { $0.lastPathComponent.lowercased() == "main.tex" }
            ?? mains.first
            ?? files.first { $0.pathExtension.lowercased() == "tex" }
            // A lone `.gitignore` does not make a folder a document.
            ?? files.first {
                WorkspaceModel.isSourceFile($0) && !WorkspaceModel.projectConfigFileNames.contains($0.lastPathComponent)
            }
    }

    /// Dependencies of `main` kept at their lexical paths (without following
    /// symlink targets outside the tree) so root widening never escapes through
    /// a symlinked input or folder.
    private mutating func lexicalDependencies(of main: URL) -> Set<URL> {
        let base = main.deletingLastPathComponent().standardizedFileURL
        var visited = Set<URL>()
        var visitedCanonical = Set<URL>()
        var pending = [main.standardizedFileURL]
        while let file = pending.popLast() {
            let canon = canonical(file)
            guard visitedCanonical.insert(canon).inserted,
                  file.pathExtension.lowercased() == "tex",
                  let info = fileInfo(file) else { continue }
            visited.insert(file)
            for link in info.rawLinks {
                guard let target = namedTarget(link.name, ext: link.ext, in: [base, file.deletingLastPathComponent()]) else { continue }
                if (try? target.resourceValues(forKeys: [.isSymbolicLinkKey]))?.isSymbolicLink == true { continue }
                visited.insert(target)
                if target.pathExtension.lowercased() == "tex" {
                    pending.append(target)
                }
            }
        }
        return visited
    }

    /// Opening a chapter directly still opens its owning project. Parent
    /// directories are inspected shallowly and only a proven include edge or
    /// explicit root directive can expand the workspace beyond that directory.
    mutating func projectRoot(for selected: URL) -> URL {
        let selectedDir = selected.deletingLastPathComponent().standardizedFileURL
        let home = canonical(FileManager.default.homeDirectoryForCurrentUser)
        var main = (try? declaredRoot(selected)) ?? (isMain(selected) ? canonical(selected) : nil)
        var directory = selectedDir
        if main == nil {
            while directory.path != "/" {
                let canonicalDir = canonical(directory)
                if canonicalDir == home && directory != selectedDir { break }
                let files = (try? FileManager.default.contentsOfDirectory(at: directory, includingPropertiesForKeys: nil,
                    options: [.skipsHiddenFiles, .skipsPackageDescendants])) ?? []
                let owners = files.filter { isMain($0) && dependencies(of: $0).contains(canonical(selected)) }
                if let owner = owners.first { main = owner; break }
                if canonicalDir == home
                    || FileManager.default.fileExists(atPath: directory.appendingPathComponent(".git").path) { break }
                directory.deleteLastPathComponent()
            }
        }
        guard let main else { return selectedDir }
        let canonicalMain = canonical(main)
        var root = canonicalMain.deletingLastPathComponent()
        let homePrefix = home.path == "/" ? "/" : home.path + "/"
        let insideHome = root.path.hasPrefix(homePrefix) || root.path == home.path
        let selectedLexical = canonical(selectedDir).appendingPathComponent(selected.lastPathComponent).standardizedFileURL
        for file in lexicalDependencies(of: canonicalMain).union([selectedLexical]) {
            var candidate = root
            while !file.path.hasPrefix(candidate.path == "/" ? "/" : candidate.path + "/"), candidate.path != "/" {
                candidate.deleteLastPathComponent()
            }
            if candidate.path == root.path { continue }
            // A drive holds more than this paper, as the home folder does (R12M-56).
            if candidate.path == "/" || insideHome && !candidate.path.hasPrefix(homePrefix)
                || !candidate.path.hasPrefix(homePrefix) && FileStamp.crossesVolumeRoot(from: root, to: candidate) {
                // The opened file is always inside, in its own folder if need be.
                if file == selectedLexical { return selectedDir }
                continue
            }
            root = candidate
        }
        return root
    }

    enum ResolutionError: LocalizedError {
        case invalidRoot, ambiguous
        var errorDescription: String? {
            switch self {
            case .invalidRoot: "The TeX root directive points to a missing file or forms a cycle. Check % !TeX root."
            case .ambiguous: "More than one main TeX document uses this file. Open the intended main document and pin it as the build target."
            }
        }
    }
}

extension WorkspaceModel {
    /// The latexmk stage of Settings → Compile → engine, used when the
    /// console command and its Settings fallback are blank.
    var engineSettingStage: BuildToolStage {
        switch settings.settings.build.engine {
        case .pdfLaTeX: .latexmk
        case .xeLaTeX: .latexmkXeLaTeX
        case .luaLaTeX: .latexmkLuaLaTeX
        }
    }

    /// R10M-04: the engine the build runs for the current target, for the
    /// exact equation preview and the editing preview — the main file's
    /// `% !TEX program` counts as it does in runBuild.
    func previewEngineProfile() async -> ExactEquationProfile? {
        var header = ""
        if let main = buildSourceURL() {
            if let text = await openDocumentText(main) {
                header = text
            } else {
                header = await Task.detached(priority: .utility) {
                    // parseHeader reads the first 20 lines only.
                    guard let handle = try? FileHandle(forReadingFrom: main) else { return "" }
                    defer { try? handle.close() }
                    let data = (try? handle.read(upToCount: 16_384)) ?? Data()
                    return String(decoding: data, as: UTF8.self)
                }.value
            }
        }
        return ExactEquationProfile.resolve(
            buildCommand: settings.settings.build.buildCommand(field: buildCommandText),
            documentEngine: TeXMagicComments.parseHeader(header).engine,
            engineSetting: engineSettingStage
        )
    }

    /// Hands the exact equation preview the build's engine; the latest call wins.
    func refreshEquationPreviewProfile() {
        guard let preview = equationPreview else { return }
        equationProfileRequest &+= 1
        let request = equationProfileRequest
        Task { @MainActor [weak self] in
            guard let self else { return }
            let profile = await previewEngineProfile()
            guard equationProfileRequest == request, equationPreview === preview else { return }
            preview.setExactProfile(profile)
        }
    }

    static let generatedOutputExtensions = [
        "pdf", "aux", "log", "out", "synctex.gz", "synctex", "fdb_latexmk", "fls",
        "toc", "bbl", "blg", "bcf", "run.xml", "idx", "ind", "ilg", "nav",
        "snm", "vrb", "xdv", "lof", "lot",
    ]

    /// Builds the active document with the configured engine. The request
    /// goes through the live-compile scheduler — manual work never
    /// overlaps a live run, it queues behind its cancellation instead.
    func startBuild() async {
        guard !isClosing else { return }
        let target = buildSourceURL()
        if remote != nil {
            if let problem = await saveRemoteSources(build: true) { showRemoteSaveFailure(problem) }
            return
        }
        await requestFinalBuild(target: target)
    }

    /// Schedules a final build after explicit remote save already uploaded.
    /// The main is taken now: the run builds it even if another main is
    /// activated while it waits or saves.
    func requestFinalBuild(target requestedTarget: URL? = nil) async {
        let context = projectGeneration
        let editor = environment?.editor
        let target = requestedTarget ?? buildSourceURL()
        await editor?.flushPendingChanges()
        guard projectGeneration == context, environment?.editor === editor else { return }
        let requests = liveScheduler.requestManual(target: target)
        // R6M-34: if a prior manual run still holds the slot across a project
        // switch, surface the busy state so Cancel is reachable.
        if liveScheduler.active != nil {
            if case .building = buildState {} else { buildState = .building }
        }
        performLiveRequests(requests)
    }

    func cancelBuild() async {
        // A remote build may still be uploading, with nothing running yet
        // for the orchestrator to cancel.
        if isBuilding { buildCancelRequested = true }
        try? await buildOrchestrator.cancel()
    }

    var isBuilding: Bool {
        if case .building = buildState { return true }
        return liveScheduler.active != nil
    }

    // MARK: - Live-compile scheduling

    /// `.pitex-live/<source stem>/<basename>.pdf` — the live build's
    /// private output path for a project-relative source, never beside
    /// the source (and hidden, so it stays out of the project tree).
    static func livePDFPath(forSourcePath relative: String) -> String {
        let stem = (relative as NSString).deletingPathExtension
        let base = ((relative as NSString).lastPathComponent as NSString).deletingPathExtension
        return ".pitex-live/\(stem)/\(base).pdf"
    }

    /// The console's tectonic preset — it has no engine stage but honours
    /// `--outdir`, so a live build rewrites it rather than demanding
    /// `{outdir}` from a built-in command line.
    static let tectonicPreset = "tectonic --synctex {file}"

    /// Scheduler → world: perform every emitted request. Starts run on
    /// their own Task so a dispatch inside `completed` never nests the
    /// next build inside the finishing one; the slot is already reserved
    /// inside the scheduler either way. Also re-arms the debounce — every
    /// scheduler mutation can move the pending deadline.
    func performLiveRequests(_ requests: [LiveRequest]) {
        for request in requests {
            switch request {
            case let .cancel(token):
                Task { await cancelScheduledRun(token) }
            case let .startLive(token, _), let .startManual(token):
                activeBuildTask = Task { await runBuild(token: token) }
            }
        }
        armLiveCompileTimer()
    }

    /// `documentSnapshot` didSet hook: a snapshot that changed the
    /// document's bytes counts as an edit. A save-only revision bump (same
    /// contentHash) and a document switch (different documentID) are not
    /// edits — a pending live edit survives its save and tab hops. Only
    /// TeX-relevant sources schedule; a Markdown edit in the same project
    /// cannot move the compiled PDF.
    func noteLiveCompileEdit(oldValue: DocumentSessionCore.DocumentSnapshot?) {
        guard let snapshot = documentSnapshot,
              oldValue?.documentID == snapshot.documentID,
              oldValue?.contentHash != snapshot.contentHash,
              BuildInputs.contains(snapshot.path.rawValue) else { return }
        noteEmbeddedPreviewEdit()
        let staleReason = "Source changed since the last build. Rebuild to refresh SyncTeX."
        if !liveScheduler.enabled, syncTeXState != .stale(staleReason), let binding = syncTeXBinding, let root = projectURL {
            let edited = root.appendingPathComponent(snapshot.path.rawValue).standardizedFileURL
            if binding.sourcePaths.values.contains(where: { $0.standardizedFileURL == edited }) {
                markSyncTeXStale(staleReason)
            }
        }
        // Power state can change between edits; the next deadline uses it.
        liveScheduler.setDelay(liveCompileDelayMs)
        performLiveRequests(liveScheduler.noteEdit(nowMs: Self.nowMs()))
    }

    /// Low Power Mode or serious thermal pressure: previews back off.
    var isLowPower: Bool {
        let info = ProcessInfo.processInfo
        return info.isLowPowerModeEnabled || [.serious, .critical].contains(info.thermalState)
    }

    private var liveCompileDelayMs: UInt64 {
        LiveCompileScheduler.effectiveDelayMs(
            configured: UInt64(clamping: settings.liveCompileDelayMilliseconds), lowPower: isLowPower)
    }

    /// Settings/toolbar → scheduler: compiler previews run on this Mac,
    /// including against an SSH project's local mirror.
    /// Toggle-off cancels live work through the normal request path.
    func syncLiveScheduler() {
        liveScheduler.setDelay(liveCompileDelayMs)
        // The embedded editing preview replaces the compiler live path for
        // projects; manual builds keep using requestManual().
        let enabled = settings.liveCompileEnabled && !embeddedPreviewEnabled
            && remoteSavesInFlight == 0 && !isClosing
        let resumed = enabled && !liveScheduler.enabled
        performLiveRequests(liveScheduler.setEnabled(enabled))
        // Backend changes and the end of an SSH save must preview a draft
        // already waiting in the editor, even without another keystroke.
        if resumed, let snapshot = documentSnapshot, snapshot.saveState == .dirty,
           BuildInputs.contains(snapshot.path.rawValue) {
            performLiveRequests(liveScheduler.noteEdit(nowMs: Self.nowMs()))
        }
        syncEmbeddedPreview()
    }

    /// Re-arms the coalescing Task at the scheduler's pending deadline.
    /// Re-read for settings changes; further edits keep the existing window.
    /// While a run holds the slot its completion dispatches a due pending
    /// edit itself — arming here would only refire empty polls at 0 ms.
    func armLiveCompileTimer() {
        liveCompileTask?.cancel()
        liveCompileTask = nil
        guard liveScheduler.active == nil,
              let deadline = liveScheduler.pendingDeadline else { return }
        let now = Self.nowMs()
        let wait = deadline > now ? deadline - now : 0
        liveCompileTask = Task { @MainActor [weak self] in
            try? await Task.sleep(for: .milliseconds(wait))
            guard let self, !Task.isCancelled else { return }
            self.fireLivePoll()
        }
    }

    /// Debounce fired: poll with the real clock and the editor's IME flag.
    /// Composition keeps the edit pending — retry shortly instead of
    /// dropping it. A run holding the slot needs no timer: its completion
    /// dispatches the pending edit.
    private func fireLivePoll() {
        let composing = environment?.editor.hasMarkedText ?? false
        performLiveRequests(liveScheduler.poll(nowMs: Self.nowMs(), composing: composing))
        guard composing,
              liveScheduler.active == nil,
              liveScheduler.pendingDeadline != nil else { return }
        liveCompileTask?.cancel()
        liveCompileTask = Task { @MainActor [weak self] in
            try? await Task.sleep(for: .milliseconds(300))
            guard let self, !Task.isCancelled else { return }
            self.fireLivePoll()
        }
    }

    /// `.cancel(token)` — always for the live run holding the slot; the
    /// scheduler never cancels manual work. A start whose Task has not
    /// begun already fails its `acceptsActiveResult` guard inside
    /// `runBuild` and completes itself, freeing the slot for queued work.
    private func cancelScheduledRun(_ token: LiveRunToken) async {
        guard activeRunToken == token else { return }
        buildCancelRequested = true
        try? await buildOrchestrator.cancel()
    }

    /// `completed(token)` — the contract's once-per-started-run call: it
    /// frees the slot, classifies the run and dispatches whatever queued
    /// behind it (queued manual first, then a live edit whose deadline
    /// already elapsed — no second debounce after completion).
    private func finishScheduledRun(_ token: LiveRunToken) {
        let composing = environment?.editor.hasMarkedText ?? false
        let (status, requests) = liveScheduler.completed(
            token: token, nowMs: Self.nowMs(), composing: composing
        )
        // A stale completion owns nothing — a newer run may already hold
        // the slot and its build id; touch no state and dispatch nothing.
        guard status != .stale else { return }
        if activeRunToken == token { activeRunToken = nil }
        // The slot is free now — nil the id before any dispatched start
        // assigns its own.
        activeBuildID = nil
        if liveScheduler.active == nil {
            objectWillChange.send()
        }
        if status != .current(token), liveScheduler.active == nil, isBuilding {
            // Superseded with no follow-up dispatched — drop the busy
            // state this run set without publishing its artifacts.
            buildState = .unavailable("The build was superseded by newer input.")
        }
        performLiveRequests(requests)
    }

    /// The run still owns this workspace's slot and context: same mounted
    /// project (a close/reopen reusing the path fails it), same root, and
    /// the scheduler still accepts its results. Ordinary edits queue a
    /// follow-up without retiring this run's output.
    private func runStillCurrent(_ token: LiveRunToken, context: UUID, root: URL) -> Bool {
        projectGeneration == context
            && projectURL == root
            && liveScheduler.acceptsActiveResult(token)
    }

    /// One scheduled run. The slot was reserved before this Task ran, so
    /// every early failure completes the token — dirty open documents are
    /// saved first so the compiler sees what the editor shows.
    private func runBuild(token: LiveRunToken) async {
        // The scheduler may have superseded this start before the Task ran
        // (manual request, toggle-off, invalidation): complete immediately
        // so queued work dispatches; a token that is not ours is left alone.
        guard liveScheduler.acceptsActiveResult(token) else {
            if liveScheduler.active == token { finishScheduledRun(token) }
            return
        }
        let live = token.kind == .live
        let remoteBuild = remote != nil && !live
        guard case .ready = phase, let root = projectURL else {
            finishScheduledRun(token)
            return
        }
        // Captured before the FIRST await: a close/reopen reusing the same
        // path bumps the generation and fails every later check below.
        let context = projectGeneration
        activeRunToken = token
        buildCancelRequested = false
        // Mark building before any await so Cancel covers the save/prep
        // phase too, not just the compiler run itself.
        buildState = .building
        buildLogText = ""
        pendingLogText = ""
        pendingBuildIssues = []
        buildIssues = []
        // An editing preview's binding lives in its own session directory,
        // which this build never writes — it stays usable meanwhile.
        if retainedPDF?.isEmbeddedPreview != true { invalidateSyncTeXForBuild() }
        guard let buildID = try? BuildID(rawValue: "build-\(UUID().uuidString.lowercased())") else {
            buildState = .failed("The build could not be started.")
            finishScheduledRun(token)
            return
        }
        activeBuildID = buildID
        let executor = buildExecutor
        defer { Task { await executor.releaseLocalBuild(buildID) } }
        if live {
            await buildExecutor.useLocal(for: buildID)
            guard runStillCurrent(token, context: context, root: root), !buildCancelRequested else {
                finishScheduledRun(token)
                return
            }
        }
        // Every edit noted so far — queued ones included — is part of what
        // a manual build compiles: previews without a newer edit never
        // replace its PDF.
        // Manual SSH builds consume the explicitly uploaded revision. Live
        // compiler previews persist only this Mac's mirror and never upload.
        // Read before the save: an edit acknowledged while it is under way
        // may miss the written text, so it must stay above the floor.
        let savedEditRevision = embeddedPreview.ledger.editRevision
        await buildSaveProbe?()
        if !remoteBuild, let problem = await persistDirtySessions() {
            if runStillCurrent(token, context: context, root: root) {
                buildState = .failed(problem)
            }
            finishScheduledRun(token)
            return
        }
        guard runStillCurrent(token, context: context, root: root) else {
            finishScheduledRun(token)
            return
        }
        refreshBuildTarget()
        // A manual run builds the main it was asked for; activating another
        // main during the save does not redirect it.
        guard case .ready = phase,
              let sourceURL = remoteBuild ? (token.target ?? remoteSavedBuildTarget) : (token.target ?? buildSourceURL()) else {
            let reason = buildTargetMessage ?? WorkspaceBuildError.noActiveDocument.localizedDescription
            // Every UI side effect sits inside the context check: a manual
            // run retired by a workspace close must not open panels in the
            // new project any more than it may write the error state.
            if runStillCurrent(token, context: context, root: root) {
                buildState = .failed(reason)
                buildLogText = reason
                if !live {
                    consoleSection = .log
                    bottomPanelVisible = true
                }
            }
            finishScheduledRun(token)
            return
        }
        if !live, sourceURL == buildSourceURL() {
            noteEmbeddedFinalBuildStarted(revision: remote != nil ? remoteSavedEditRevision : savedEditRevision)
        }
        if sourceURL != activeDocumentURL,
           !registeredSessions.contains(where: { session in
               (try? Self.relativePath(for: sourceURL, root: root)) == session.path
           }) {
            // The main file has no session yet; open one so its disk
            // baseline is tracked like every other open document.
            if let text = try? Self.readExactUTF8(sourceURL),
               let relative = try? Self.relativePath(for: sourceURL, root: root),
               let file = try? ProjectFile(
                   documentID: StableDocumentID(rawValue: Self.documentID(for: relative.rawValue)),
                   path: relative
               ),
               // A session still in the registry is reconciled with this read.
               let session = try? await registry.open(projectRoot: root, file: file, diskText: text),
               runStillCurrent(token, context: context, root: root) {
                registeredSessions.append(session)
                startWatcher(for: sourceURL)
            }
        }
        guard runStillCurrent(token, context: context, root: root) else {
            finishScheduledRun(token)
            return
        }
        guard let sourceSession = registeredSessions.first(where: { session in
            (try? Self.relativePath(for: sourceURL, root: root)) == session.path
        }) else {
            if runStillCurrent(token, context: context, root: root) {
                buildState = .unavailable(WorkspaceBuildError.noActiveDocument.localizedDescription)
            }
            finishScheduledRun(token)
            return
        }
        let snapshot = await sourceSession.snapshot()
        guard runStillCurrent(token, context: context, root: root) else {
            finishScheduledRun(token)
            return
        }

        let relativeSource = snapshot.path.rawValue
        let stem = (relativeSource as NSString).deletingPathExtension
        var generated = Set<String>()
        let outputPDF: String
        var buildDirectory: String?
        if live {
            // Live products stay out of the project outputs. The directory
            // is declared too, so the backend may create/clean it whole.
            outputPDF = Self.livePDFPath(forSourcePath: relativeSource)
            let directory = (outputPDF as NSString).deletingLastPathComponent
            let base = ((relativeSource as NSString).lastPathComponent as NSString).deletingPathExtension
            buildDirectory = directory
            generated.insert(directory)
            for ext in Self.generatedOutputExtensions {
                generated.insert("\(directory)/\(base).\(ext)")
            }
        } else {
            outputPDF = "\(stem).pdf"
            for ext in Self.generatedOutputExtensions {
                generated.insert("\(stem).\(ext)")
            }
        }

        guard let target = try? BuildTarget(
            projectRoot: root,
            sourcePath: relativeSource,
            outputPDFPath: outputPDF,
            declaredGeneratedPaths: generated,
            buildDirectoryPath: buildDirectory
        ) else {
            if runStillCurrent(token, context: context, root: root) {
                buildState = .failed("The build target could not be constructed for \(relativeSource).")
            }
            finishScheduledRun(token)
            return
        }

        let buildPreferences = settings.settings.build
        // The main document's magic comments pick the engine and switches
        // for presets and the engine setting; a custom command is the user's.
        let magic = TeXMagicComments.parseHeader(snapshot.text)
        // Shell escape runs whatever the document asks, so a cloned
        // project gets it only once the user approved shell commands.
        let shellEscape = magic.shellEscape && buildPreferences.customShellAcknowledged
        let shellEscapeNotice = magic.shellEscape && !shellEscape
            ? String(localized: "build.shell_escape_needs_approval") + "\n" : ""
        if !shellEscapeNotice.isEmpty { buildLogText = shellEscapeNotice }
        let engineOptions = EngineOptions(
            haltOnError: buildPreferences.stopsAfterFirstError,
            shellEscape: shellEscape,
            bibProgram: magic.bibProgram
        )
        let pipeline: BuildPipeline
        // The console's build-command field (or, when it is blank, the
        // Settings fallback command) drives the build: known presets map onto
        // the direct engine stages, anything else runs through a login shell
        // (which requires the custom-shell acknowledgement).
        let commandText = buildPreferences.buildCommand(field: buildCommandText)
            .trimmingCharacters(in: .whitespacesAndNewlines)
        if let stage = BuildToolStage.forCommandPreset(commandText) {
            pipeline = .singlePass(magic.engine ?? stage, options: engineOptions)
        } else if !commandText.isEmpty {
            guard buildPreferences.customShellAcknowledged else {
                if runStillCurrent(token, context: context, root: root) {
                    buildState = .failed(WorkspaceBuildError.customShellNotAcknowledged.localizedDescription)
                }
                finishScheduledRun(token)
                return
            }
            let template: String
            if live {
                if commandText == Self.tectonicPreset {
                    template = "tectonic --synctex --outdir {outdir} {file}"
                } else {
                    // A custom command that cannot place its outputs would
                    // write beside the source — refuse it for live builds.
                    guard commandText.contains("{outdir}") else {
                        if runStillCurrent(token, context: context, root: root) {
                            buildState = .failed("Live compile needs an {outdir} placeholder in a custom build command so its output stays in the live folder. Add {outdir} or choose a preset.")
                        }
                        finishScheduledRun(token)
                        return
                    }
                    template = commandText
                }
            } else {
                template = commandText
            }
            // {outdir} maps the run's own output folder — the source
            // directory for a manual build, .pitex-live/… for a live one.
            // R6M-49: the stock tectonic preset always quotes `{file}` so
            // spaces and shell metacharacters survive the login shell.
            let outdir = buildDirectory ?? (stem as NSString).deletingLastPathComponent
            let command = BuildCommandPlaceholders.expand(
                template,
                file: relativeSource,
                filename: stem,
                outdir: outdir.isEmpty ? "." : outdir,
                quotePaths: live || commandText == Self.tectonicPreset
            )
            guard let plan = try? LoginShellCommandPlan(
                shellExecutable: settings.customShellExecutable,
                command: command,
                workingDirectory: .projectRoot,
                authority: try ShellAuthority(
                    source: .userConfiguration,
                    approvedByUser: true,
                    disclosure: "User-configured build command executed via a login shell."
                )
            ) else {
                if runStillCurrent(token, context: context, root: root) {
                    buildState = .failed("The configured build command is not valid.")
                }
                finishScheduledRun(token)
                return
            }
            pipeline = .custom(plan)
        } else {
            pipeline = .singlePass(magic.engine ?? engineSettingStage, options: engineOptions)
        }

        do {
            try await buildOrchestrator.select(target: target, pipeline: pipeline)
        } catch {
            if runStillCurrent(token, context: context, root: root) {
                buildState = .failed("The build could not be configured: \(error.localizedDescription)")
            }
            finishScheduledRun(token)
            return
        }

        // Explicit saves already committed the remote sources; configure
        // the outputs the device executor brings back afterwards.
        if remoteBuild {
            // Only files are fetched back — the declared directory entry
            // exists for BuildTarget validation, not for download.
            let fetchOutputs = generated.filter { $0 != buildDirectory }.sorted()
            if let problem = await prepareRemoteBuild(outputs: fetchOutputs, required: outputPDF) {
                if runStillCurrent(token, context: context, root: root) {
                    buildState = .failed(problem)
                    buildLogText = problem
                    if !live {
                        consoleSection = .log
                        bottomPanelVisible = true
                    }
                }
                finishScheduledRun(token)
                return
            }
            guard !buildCancelRequested,
                  runStillCurrent(token, context: context, root: root) else {
                if buildCancelRequested,
                   runStillCurrent(token, context: context, root: root) {
                    buildState = .failed("Build cancelled.")
                }
                finishScheduledRun(token)
                return
            }
        }

        // A superseded or cancelled token must not launch a process —
        // this gates the save/prep phase for local runs the way the
        // remote branch already gates post-upload.
        guard runStillCurrent(token, context: context, root: root),
              !buildCancelRequested else {
            if buildCancelRequested,
               runStillCurrent(token, context: context, root: root) {
                buildState = .failed("Build cancelled.")
            }
            finishScheduledRun(token)
            return
        }

        let orchestrator = buildOrchestrator
        do {
            let outcome = try await orchestrator.build(id: buildID) { [weak self] event in
                await self?.handleBuildEvent(event, token: token, buildID: buildID, context: context, root: root)
            }
            flushBuildLog(for: token, context: context, root: root)
            // An accepted run may publish an intermediate PDF with newer
            // edits pending. Cancelled/retired runs never land artifacts;
            // the queued run starts only after this one finishes publishing.
            switch outcome.lifecycle {
            case .succeeded:
                guard runStillCurrent(token, context: context, root: root) else { break }
                let kept = await orchestrator.successfulPDF()
                // The await may have raced cancellation or a context change —
                // verify ownership again before publishing this run's PDF.
                guard runStillCurrent(token, context: context, root: root) else { break }
                latestBuiltPDF = BuiltPDF(path: outputPDF, source: relativeSource)
                // R6M-69, R6BM-19: a newer manual build supersedes any older
                // compiler-live PDF for this main so reopen/tab-switch never
                // falls back to stale live output.
                if !live {
                    let staleLive = Self.livePDFPath(forSourcePath: relativeSource)
                    let staleStem = (staleLive as NSString).deletingPathExtension
                    // Its recorder too, or Export reads files the paper no longer has (R11M-05).
                    BuildOutputCleaner.clean([staleLive, "\(staleStem).synctex.gz", "\(staleStem).synctex", "\(staleStem).fls"], in: root)
                }
                // nil above the in-memory cap: the PDF stays on disk, unread.
                guard let pdfData = kept else {
                    // An older PDF is not left on screen as this build's.
                    if sourceURL == buildSourceURL() && (live || !keepEmbeddedPreviewOverFinalBuild()) { retainedPDF = nil }
                    buildState = .unavailable(BuildOrchestrator.tooLargeToPreview(outputPDF) + " Open it in another PDF viewer.")
                    if !live { rescanProject() }
                    break
                }
                buildState = .succeeded(pdf: pdfData, log: buildLogText)
                // Bytes + artifact + source identity survive the next
                // build's status churn — this is what the preview retains.
                // An editing preview already showing an edit made after
                // this manual build started stays on screen instead.
                let matchesPreviewTarget = sourceURL == buildSourceURL()
                if remoteBuild, matchesPreviewTarget {
                    // A target toggle may have reset the preview ledger while
                    // the device built. Restore the uploaded revision floor.
                    noteEmbeddedFinalBuildStarted(revision: remoteSavedEditRevision)
                }
                if matchesPreviewTarget && (live || !keepEmbeddedPreviewOverFinalBuild()) {
                    retainedPDF = RetainedPDF(
                        data: pdfData, artifactPath: outputPDF,
                        sourceTarget: relativeSource
                    )
                    let pdfURL = root.appendingPathComponent(outputPDF).standardizedFileURL
                    await refreshSyncTeXBinding(pdfURL: pdfURL, sourceRelativePath: relativeSource)
                }
                guard runStillCurrent(token, context: context, root: root) else { break }
                // Live outputs hide under .pitex-live — rescanning the
                // whole project on every debounced success is wasted work.
                if !live { rescanProject() }
                if live {
                    if settings.liveCompileFollowCursor {
                        await syncForward()
                    }
                } else {
                    if settings.switchToPDFOnBuild {
                        inspectorVisible = true
                    }
                    if settings.jumpToCursorAfterBuild {
                        await syncForward()
                    }
                }
            case .cancelled:
                if runStillCurrent(token, context: context, root: root) {
                    buildState = .failed("Build cancelled.")
                }
            case let .failed(exitCode, _):
                if runStillCurrent(token, context: context, root: root) {
                    buildState = .failed("Build failed\(exitCode.map { " (exit \($0))" } ?? "").")
                }
            case .queued, .running, .cancelling:
                if runStillCurrent(token, context: context, root: root) {
                    buildState = .failed("The build ended in an unexpected state.")
                }
            }
        } catch {
            flushBuildLog(for: token, context: context, root: root)
            if runStillCurrent(token, context: context, root: root) {
                buildState = .failed(error.localizedDescription)
                // Nothing ran (no TeX engine) or the shell could not find
                // the command (exit 127, whose message points at the log):
                // open the log instead of leaving the build silent.
                let commandMissing = (error as? BuildOrchestratorError)?.isCommandNotFound == true
                if !live, buildLogText == shellEscapeNotice || commandMissing {
                    consoleSection = .log
                    bottomPanelVisible = true
                }
            }
        }
        finishScheduledRun(token)
    }

    /// End of run: publish the buffered tail only while the run's output
    /// is still accepted in its project; a superseded run's leftovers are
    /// dropped, not flushed into the next run's or project's log.
    private func flushBuildLog(for token: LiveRunToken, context: UUID, root: URL) {
        if runStillCurrent(token, context: context, root: root) {
            flushBuildLog()
        } else {
            pendingLogText = ""
            pendingBuildIssues = []
            logFlushScheduled = false
        }
    }

    /// Log chunks and issue records accumulate here and flush on a ~100 ms
    /// cadence — appending each chunk straight into the @Published log
    /// re-rendered the whole console per chunk, O(log²) per build. Storage
    /// lives on WorkspaceModel (extensions can't hold stored properties).
    /// The captured build ID keeps a flush queued by a previous build from
    /// appending into the new build's log.
    private func scheduleLogFlush() {
        guard !logFlushScheduled else { return }
        logFlushScheduled = true
        let buildID = activeBuildID
        let token = activeRunToken
        Task { @MainActor [weak self] in
            try? await Task.sleep(for: .milliseconds(100))
            guard let self else { return }
            if self.activeBuildID != buildID {
                // This task still owns the flag — a build that started
                // meanwhile must be able to schedule its own flush.
                self.logFlushScheduled = false
                if !self.pendingLogText.isEmpty || !self.pendingBuildIssues.isEmpty {
                    self.scheduleLogFlush()
                }
                return
            }
            // A run superseded during the 100 ms window loses its tail too.
            guard let token, self.liveScheduler.acceptsActiveResult(token) else {
                self.logFlushScheduled = false
                self.pendingLogText = ""
                self.pendingBuildIssues = []
                return
            }
            self.flushBuildLog()
        }
    }

    private func flushBuildLog() {
        logFlushScheduled = false
        if !pendingLogText.isEmpty {
            buildLogText += pendingLogText
            pendingLogText = ""
        }
        if !pendingBuildIssues.isEmpty {
            buildIssues.append(contentsOf: pendingBuildIssues)
            pendingBuildIssues = []
        }
    }

    /// Streams one build event into the buffered log/issues — only while
    /// its run still owns the slot in its project: a superseded live run's
    /// late output, or a manual run outliving its closed project, must not
    /// surface under a newer build or project.
    private func handleBuildEvent(
        _ event: BuildEvent, token: LiveRunToken, buildID: BuildID, context: UUID, root: URL
    ) async {
        guard activeBuildID == buildID, runStillCurrent(token, context: context, root: root) else { return }
        switch event {
        case let .log(entry):
            // The flushed log may already end with the mark; pending is empty then.
            let room = BuildLogCap.isTruncated(buildLogText) ? 0 : max(0, BuildLogCap.maxBytes - buildLogText.utf8.count)
            BuildLogCap.append(entry.text, to: &pendingLogText, limit: room)
            scheduleLogFlush()
        case let .issue(record):
            pendingBuildIssues.append(record)
            scheduleLogFlush()
        case let .issuesReplaced(issues):
            // R12M-10: what an earlier LaTeX run said and the last one did not.
            pendingBuildIssues = []
            buildIssues = issues
        case .lifecycle, .stageStarted:
            break
        }
    }
}

