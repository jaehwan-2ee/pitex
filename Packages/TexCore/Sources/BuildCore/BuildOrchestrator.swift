import Foundation
import ProjectCore

public enum BuildToolStage: String, CaseIterable, Codable, Sendable {
    case xelatex
    case pdflatex
    case lualatex
    case latexmk
    case latexmkXeLaTeX
    case latexmkLuaLaTeX
    case bibtex
    case makeindex
}

extension BuildToolStage {
    /// The engine stage of a stock console build command, or nil for a
    /// custom command.
    public static func forCommandPreset(_ command: String) -> BuildToolStage? {
        switch command {
        case "xelatex -interaction=nonstopmode -synctex=1 {file}": .latexmkXeLaTeX
        case "pdflatex -interaction=nonstopmode -synctex=1 {file}", "latexmk -pdf -interaction=nonstopmode -synctex=1 {file}": .latexmk
        case "lualatex -interaction=nonstopmode -synctex=1 {file}": .latexmkLuaLaTeX
        default: nil
        }
    }
}

/// The Settings → Compile switches that a preset build passes to its TeX run. Ported to
/// `EngineOptions` in `Linux/crates/build-core/src/lib.rs`.
public struct EngineOptions: Hashable, Codable, Sendable {
    /// Stop on first error: `-halt-on-error` instead of running on in
    /// nonstop mode.
    public var haltOnError: Bool
    /// `% !TEX options = --shell-escape`, once the user approved shell
    /// commands: `-shell-escape` for minted, svg and externalized TikZ.
    public var shellEscape: Bool
    /// `% !BIB program`: the BibTeX latexmk runs (`bibtex8`, `upbibtex`…).
    /// Only names from `TeXMagicComments.bibPrograms` reach the plan.
    public var bibProgram: String?

    public init(haltOnError: Bool = false, shellEscape: Bool = false, bibProgram: String? = nil) {
        self.haltOnError = haltOnError
        self.shellEscape = shellEscape
        // latexmk already picks biber from the document's .bcf.
        self.bibProgram = bibProgram.flatMap { TeXMagicComments.bibPrograms.contains($0) && $0 != "biber" ? $0 : nil }
    }
}

/// TeXShop-style magic comments on their own line of the main document:
/// `% !TEX program = xelatex` (also `TS-program`), `% !BIB program =
/// upbibtex`, `% !TEX spellcheck = en_GB` and `% !TEX options =
/// --shell-escape`. Keys ignore case. Values outside the known sets are
/// dropped, so a cloned repository cannot name an arbitrary program.
/// Ported to `TeXMagicComments` in `Linux/crates/build-core/src/lib.rs`.
public struct TeXMagicComments: Equatable, Sendable {
    public static let bibPrograms: Set<String> = ["bibtex", "bibtex8", "bibtexu", "pbibtex", "upbibtex", "biber"]

    /// The engine latexmk runs for presets and the engine setting.
    public var engine: BuildToolStage?
    public var bibProgram: String?
    /// A spelling dictionary tag such as `en_GB`.
    public var spellcheck: String?
    public var shellEscape = false

    public init(engine: BuildToolStage? = nil, bibProgram: String? = nil, spellcheck: String? = nil, shellEscape: Bool = false) {
        self.engine = engine
        self.bibProgram = bibProgram
        self.spellcheck = spellcheck
        self.shellEscape = shellEscape
    }

    // Only LF ends a line here; `parse` turns a lone CR into one first.
    private static let line = try! NSRegularExpression(
        pattern: #"(?im)^[ \t]*%[ \t]*![ \t]*(tex[ \t]+ts-program|tex[ \t]+program|bib[ \t]+program|tex[ \t]+spellcheck|tex[ \t]+options)[ \t]*=[ \t]*(.*?)[ \t\r]*$"#,
        options: .useUnixLineSeparators
    )

    /// Magic comments in the first 20 lines, where the editor looks for
    /// `% !TEX spellcheck` on every update without reading a whole book.
    public static func parseHeader(_ text: String) -> TeXMagicComments {
        // Counted in UTF-8: a CRLF is one Character and would never equal "\n".
        // LF, CRLF and a lone CR each end a line, as in the Rust port's `lines_with_breaks`.
        let utf8 = text.utf8
        var end = utf8.endIndex
        var lines = 0
        for index in utf8.indices where utf8[index] == 0x0A
            || (utf8[index] == 0x0D && (utf8.index(after: index) == utf8.endIndex || utf8[utf8.index(after: index)] != 0x0A)) {
            lines += 1
            if lines == 20 { end = index; break }
        }
        return parse(String(text[..<end]))
    }

    /// The first value of each key wins, like `% !TEX root`.
    public static func parse(_ text: String) -> TeXMagicComments {
        var result = TeXMagicComments()
        var seen: Set<String> = []
        let stripped = text.unicodeScalars.first == "\u{FEFF}"
            ? String(text.unicodeScalars.dropFirst())
            : text
        let text = stripped.replacingOccurrences(of: "\r", with: "\n")
        let source = text as NSString
        for match in line.matches(in: text, range: NSRange(location: 0, length: source.length)) {
            let key = source.substring(with: match.range(at: 1)).lowercased()
                .replacingOccurrences(of: "\t", with: " ").split(separator: " ").joined(separator: " ")
            let value = source.substring(with: match.range(at: 2))
            let name = key == "tex ts-program" ? "tex program" : key
            guard seen.insert(name).inserted else { continue }
            switch name {
            case "tex program":
                switch value.lowercased() {
                case "pdflatex", "latexmk": result.engine = .latexmk
                case "xelatex": result.engine = .latexmkXeLaTeX
                case "lualatex": result.engine = .latexmkLuaLaTeX
                default: break
                }
            case "bib program":
                let program = value.lowercased()
                if bibPrograms.contains(program) { result.bibProgram = program }
            case "tex spellcheck":
                if !value.isEmpty, value.count <= 32,
                   value.unicodeScalars.allSatisfy({ CharacterSet.alphanumerics.contains($0) || $0 == "_" || $0 == "-" }) {
                    result.spellcheck = value
                }
            default:
                result.shellEscape = value.split(whereSeparator: \.isWhitespace)
                    .contains { $0 == "-shell-escape" || $0 == "--shell-escape" }
            }
        }
        return result
    }
}

public struct BuildStagePlan: Hashable, Codable, Sendable {
    public let tool: BuildToolStage
    public let options: EngineOptions

    public init(_ tool: BuildToolStage, options: EngineOptions = EngineOptions()) {
        self.tool = tool
        self.options = options
    }
}

public enum BuildPipeline: Hashable, Codable, Sendable {
    case stages([BuildStagePlan])
    case custom(LoginShellCommandPlan)

    public static func singlePass(_ tool: BuildToolStage, options: EngineOptions = EngineOptions()) -> Self {
        .stages([BuildStagePlan(tool, options: options)])
    }
}

public struct BuildTarget: Hashable, Sendable {
    /// The live-build output root: every artifact of a live build sits
    /// under `.pitex-live/`, excluded from remote sync.
    public static let liveDirectoryName = ".pitex-live"

    public let projectRoot: URL
    public let sourcePath: String
    public let outputPDFPath: String
    public let declaredGeneratedPaths: Set<String>
    public let buildDirectoryPath: String?

    public init(
        projectRoot: URL,
        sourcePath: String,
        outputPDFPath: String,
        declaredGeneratedPaths: Set<String>,
        buildDirectoryPath: String? = nil
    ) throws {
        guard projectRoot.isFileURL, projectRoot.path.hasPrefix("/") else {
            throw BuildOrchestratorError.invalidProjectRoot
        }
        try Self.validateRelative(sourcePath)
        try Self.validateRelative(outputPDFPath)
        for path in declaredGeneratedPaths { try Self.validateRelative(path) }
        if let buildDirectoryPath { try Self.validateRelative(buildDirectoryPath) }
        guard sourcePath != outputPDFPath,
              declaredGeneratedPaths.contains(outputPDFPath) else {
            throw BuildOrchestratorError.undeclaredGeneratedPath(outputPDFPath)
        }
        if let buildDirectoryPath {
            guard declaredGeneratedPaths.contains(buildDirectoryPath) else {
                throw BuildOrchestratorError.undeclaredGeneratedPath(buildDirectoryPath)
            }
            let prefix = buildDirectoryPath + "/"
            guard sourcePath != buildDirectoryPath, !sourcePath.hasPrefix(prefix) else {
                throw BuildOrchestratorError.sourceDeletionRisk
            }
        }
        self.projectRoot = projectRoot.standardizedFileURL.resolvingSymlinksInPath()
        self.sourcePath = sourcePath
        self.outputPDFPath = outputPDFPath
        self.declaredGeneratedPaths = declaredGeneratedPaths
        self.buildDirectoryPath = buildDirectoryPath
    }

    /// The live-build layout: `.pitex-live/<source stem path>/<stem>.pdf` —
    /// `main.tex` targets `.pitex-live/main/main.pdf`,
    /// `manuscript/main.tex` targets `.pitex-live/manuscript/main/main.pdf`.
    public static func live(projectRoot: URL, sourcePath: String) throws -> BuildTarget {
        try validateRelative(sourcePath)
        let source = sourcePath as NSString
        let directory = source.deletingLastPathComponent
        let stem = (source.lastPathComponent as NSString).deletingPathExtension
        let job = directory.isEmpty ? stem : directory + "/" + stem
        let build = liveDirectoryName + "/" + job
        let pdf = build + "/" + stem + ".pdf"
        return try BuildTarget(
            projectRoot: projectRoot,
            sourcePath: sourcePath,
            outputPDFPath: pdf,
            declaredGeneratedPaths: [build, pdf],
            buildDirectoryPath: build
        )
    }

    fileprivate static func validateRelative(_ path: String) throws {
        guard !path.isEmpty,
              !path.hasPrefix("/"),
              !path.hasPrefix("~"),
              !path.contains("\\"),
              !path.unicodeScalars.contains(where: { $0.value == 0 }) else {
            throw BuildOrchestratorError.pathTraversal(path)
        }
        let components = path.split(separator: "/", omittingEmptySubsequences: false)
        guard components.allSatisfy({ !$0.isEmpty && $0 != "." && $0 != ".." }),
              !(components.first?.contains(":") ?? false) else {
            throw BuildOrchestratorError.pathTraversal(path)
        }
    }

    fileprivate func url(for relativePath: String) throws -> URL {
        try Self.validateRelative(relativePath)
        let candidate = projectRoot
            .appendingPathComponent(relativePath)
            .standardizedFileURL
            .resolvingSymlinksInPath()
        let prefix = projectRoot.path == "/" ? "/" : projectRoot.path + "/"
        guard candidate.path.hasPrefix(prefix) else {
            throw BuildOrchestratorError.pathTraversal(relativePath)
        }
        return candidate
    }
}

public struct BuildProcessRequest: Sendable {
    public enum Command: Sendable {
        case direct(DirectCommandPlan)
        case loginShell(LoginShellCommandPlan)
    }

    public let buildID: BuildID
    public let stageIndex: Int
    public let command: Command
    public let projectRoot: URL
    public let sourceDirectory: URL

    public init(
        buildID: BuildID,
        stageIndex: Int,
        command: Command,
        projectRoot: URL,
        sourceDirectory: URL
    ) {
        self.buildID = buildID
        self.stageIndex = stageIndex
        self.command = command
        self.projectRoot = projectRoot
        self.sourceDirectory = sourceDirectory
    }
}

public struct BuildProcessOutput: Sendable {
    public let channel: BuildLogChannel
    public let bytes: Data

    public init(channel: BuildLogChannel, bytes: Data) {
        self.channel = channel
        self.bytes = bytes
    }
}

public struct BuildProcessResult: Hashable, Sendable {
    public let exitCode: Int32
    /// The files an executor renamed into place at the build's outputs
    /// (a remote build's fetch), or nil when the commands themselves wrote
    /// the outputs here. After a failed build only these, or the file the
    /// build found, count as the build's own (MAC-04).
    public let placedOutputs: Set<FileIdentity>?

    public init(exitCode: Int32, placedOutputs: Set<FileIdentity>? = nil) {
        self.exitCode = exitCode
        self.placedOutputs = placedOutputs
    }
}

public protocol BuildProcessExecuting: Sendable {
    func execute(
        _ request: BuildProcessRequest,
        output: @escaping @Sendable (BuildProcessOutput) async -> Void
    ) async throws -> BuildProcessResult

    func cancel(buildID: BuildID) async
}

public enum BuildProcessExecutorError: Error, Equatable, Sendable {
    case toolNotFound(String)
    case launchFailed(String)

    /// A TeX tool that could not start: what was looked for and how to fix
    /// it. `searchPath` is the PATH a bare name was resolved against.
    public static func engineLaunchFailed(_ plan: DirectCommandPlan, searchPath: String, code: Int32) -> Self {
        // Presets run their engine through latexmk; name the engine the user picked too.
        let engine = plan.arguments.contains("-pdfxe") ? "xelatex"
            : plan.arguments.contains("-pdflua") ? "lualatex"
            : plan.arguments.contains("-pdf") ? "pdflatex" : nil
        let executable = plan.executable
        let tool = (executable as NSString).lastPathComponent == "latexmk" && engine != nil
            ? "\(executable), which runs \(engine!)," : executable
        let fix = "Install MacTeX (https://tug.org/mactex/), or put the engine's full path in the build command."
        let problem: String
        switch (executable.contains("/"), code) {
        case (true, ENOENT): problem = "\(executable) does not exist."
        case (true, EACCES): problem = "\(executable) is not executable."
        case (false, ENOENT), (false, EACCES):
            let folders = searchPath.split(separator: ":").joined(separator: ", ")
            problem = "No TeX engine found: \(tool) is not in \(folders)."
        default: problem = "\(executable) could not be started: \(String(cString: strerror(code)))."
        }
        return .launchFailed("\(problem) \(fix)")
    }
}

extension BuildProcessExecutorError: LocalizedError {
    public var errorDescription: String? {
        switch self {
        case let .toolNotFound(tool): "\(tool) was not found."
        case let .launchFailed(message): message
        }
    }
}

public enum BuildOrchestratorError: Error, Equatable, Sendable {
    case noSelection
    case buildAlreadyRunning
    case emptyPipeline
    case invalidProjectRoot
    case pathTraversal(String)
    case undeclaredGeneratedPath(String)
    case sourceDeletionRisk
    case processFailed(stage: Int, exitCode: Int32)
    case processError(String)
    case missingPDF
    case artifactRestorationFailed
    /// Another program put something else at the output while the build
    /// ran. It stays; `keptAs` names the PDF from before the build.
    case outputReplacedDuringBuild(path: String, keptAs: String?)
    /// latexmk cannot pass a main file named `-…` to its tools.
    case unsupportedMainName(String)
    case cancelled
    case noBuildRunning
}

extension BuildOrchestratorError {
    /// Exit 127: the shell's "command not found".
    public var isCommandNotFound: Bool {
        if case .processFailed(_, 127) = self { return true }
        return false
    }
}

extension BuildOrchestratorError: LocalizedError {
    public var errorDescription: String? {
        switch self {
        case .noSelection: "No build target is selected."
        case .buildAlreadyRunning: "A build is already running."
        case .emptyPipeline: "The build has no steps."
        case .invalidProjectRoot: "The project folder is not usable for building."
        case let .pathTraversal(path): "The build path \(path) leaves the project."
        case let .undeclaredGeneratedPath(path): "The build may not write \(path)."
        case .sourceDeletionRisk: "The build would overwrite or delete a source file."
        case .processFailed where isCommandNotFound: "Build failed (exit 127): a command in the build was not found. See the Build Log."
        case let .processFailed(_, exitCode): "Build failed (exit \(exitCode))."
        case let .processError(message): message
        case .missingPDF: "The build finished without producing a PDF."
        case .artifactRestorationFailed: "The previous PDF could not be restored after the failed build."
        case let .outputReplacedDuringBuild(path, keptAs):
            "The build did not finish, and another program replaced \(path) meanwhile. It was left as found"
                + (keptAs.map { "; the PDF from before the build is now \($0)." } ?? ".")
        case let .unsupportedMainName(name):
            "latexmk cannot build \(name): it passes the name to its tools, which read a leading \"-\" as an option. Rename the file, or set a build command."
        case .cancelled: "Build cancelled."
        case .noBuildRunning: "No build is running."
        }
    }
}

public enum BuildArtifactDisposition: Hashable, Codable, Sendable {
    case replacedWithSuccessfulPDF
    case preservedLastSuccessfulPDF(partialOutputWasDiscarded: Bool)
    case noPDF(partialOutputWasDiscarded: Bool)
}

public struct BuildOutcome: Hashable, Codable, Sendable {
    public let buildID: BuildID
    public let lifecycle: BuildLifecycle
    public let issues: [BuildIssueRecord]
    public let artifactDisposition: BuildArtifactDisposition
}

public enum BuildEvent: Sendable {
    case lifecycle(BuildLifecycle)
    case log(BuildLogEntry)
    case issue(BuildIssueRecord)
    /// All issues of the build so far: a later LaTeX run replaced some of them.
    case issuesReplaced([BuildIssueRecord])
    case stageStarted(index: Int, tool: BuildToolStage?)
}

public actor BuildOrchestrator {
    public typealias EventHandler = @Sendable (BuildEvent) async -> Void

    private let executor: any BuildProcessExecuting
    private let fileManager: FileManager
    private var target: BuildTarget?
    private var pipeline: BuildPipeline?
    private var selectedOnDevice = false
    private var active: ActiveBuild?
    private var lastSuccessfulPDF: Data?
    private var lastSuccessfulPDFPath: URL?
    /// This machine's name, safe inside a file name and the same for the whole run.
    private static let backupHost: String = {
        var buffer = [CChar](repeating: 0, count: 256)
        let raw = gethostname(&buffer, buffer.count - 1) == 0
            ? buffer.withUnsafeBufferPointer { String(cString: $0.baseAddress!) } : ""
        let safe = String(String.UnicodeScalarView(raw.unicodeScalars.prefix(64).map { scalar in
            scalar.isASCII && (CharacterSet.alphanumerics.contains(scalar) || scalar == "." || scalar == "-") ? scalar : "_"
        }))
        return safe.isEmpty ? "host" : safe
    }()

    /// Outputs whose backup a failed restore left on disk, paired with the
    /// stamp of the broken target at the moment the restore failed (R6BM-05).
    private var unfinishedRestores: [URL: FileStamp?] = [:]
    private var mostRecentOutcome: BuildOutcome?
    private var logSequence: UInt64 = 0

    public init(
        executor: any BuildProcessExecuting,
        fileManager: FileManager = .default
    ) {
        self.executor = executor
        self.fileManager = fileManager
    }

    public func select(target: BuildTarget, pipeline: BuildPipeline, onDevice: Bool = false) throws {
        guard active == nil else { throw BuildOrchestratorError.buildAlreadyRunning }
        if case let .stages(stages) = pipeline {
            guard !stages.isEmpty else { throw BuildOrchestratorError.emptyPipeline }
        }
        self.target = target
        self.pipeline = pipeline
        self.selectedOnDevice = onDevice
    }

    public func selectedTarget() -> BuildTarget? { target }
    public func selectedPipeline() -> BuildPipeline? { pipeline }
    public func currentLifecycle() -> BuildLifecycle? { active?.lifecycle }
    public func successfulPDF() -> Data? { lastSuccessfulPDF }
    public func lastOutcome() -> BuildOutcome? { mostRecentOutcome }

    public func build(
        id: BuildID,
        eventHandler: @escaping EventHandler = { _ in }
    ) async throws -> BuildOutcome {
        guard active == nil else { throw BuildOrchestratorError.buildAlreadyRunning }
        guard let target, let pipeline else { throw BuildOrchestratorError.noSelection }

        let started = nowMilliseconds()
        active = ActiveBuild(
            id: id,
            lifecycle: .running(startedAtMilliseconds: started),
            cancellationRequested: false,
            parser: BuildLogParser(projectRoot: target.projectRoot),
            issues: [],
            issueKeys: [:],
            eventHandler: eventHandler,
            outputPDFName: (target.outputPDFPath as NSString).lastPathComponent,
            logDirectory: LogDirectory(projectRoot: target.projectRoot, current: target.projectRoot)
        )
        logSequence = 0
        await eventHandler(.lifecycle(.running(startedAtMilliseconds: started)))

        let source: URL, outputURL: URL
        do {
            source = try target.url(for: target.sourcePath)
            outputURL = try target.url(for: target.outputPDFPath)
        } catch {
            // A setup error still clears the active build before throwing.
            _ = await finish(
                id: id,
                lifecycle: BuildLifecycle.failed(
                    exitCode: nil,
                    finishedAtMilliseconds: nowMilliseconds()
                ),
                disposition: .noPDF(partialOutputWasDiscarded: false),
                eventHandler: eventHandler
            )
            throw error
        }
        var preexistingPDF: PDFSnapshot
        let preexistingSyncTeX: [CompanionSnapshot]
        do {
            removeAbandonedKeptPDFBackups(outputURL)
            try finishKeptPDFRestore(outputURL)
            // The file as this build finds it, not the last build's bytes:
            // the user may have annotated, replaced or deleted it since.
            preexistingPDF = try readBuildPDF(outputURL)
            try preserveKeptPDF(outputURL, &preexistingPDF)
            preexistingSyncTeX = snapshotSyncTeXCompanions(for: outputURL)
        } catch {
            let lifecycle = BuildLifecycle.failed(
                exitCode: nil,
                finishedAtMilliseconds: nowMilliseconds()
            )
            _ = await finish(
                id: id,
                lifecycle: lifecycle,
                disposition: .noPDF(partialOutputWasDiscarded: false),
                eventHandler: eventHandler
            )
            throw BuildOrchestratorError.processError(
                "Unable to preserve the existing PDF before building"
            )
        }
        defer {
            // Gone already when a restore moved it back into place.
            if let backup = preexistingPDF.backup { unlink(backup.path) }
            for case let kept? in preexistingSyncTeX.map(\.kept) { unlink(kept.copy.path) }
        }
        var stageFailure: BuildOrchestratorError?
        // R6BM-03: custom commands no longer claim unrelated new inodes;
        // provenance comes from same-inode, placedOutputs, or latexmk/TeX log.
        var ownership: OutputOwnership = .foundFile

        do {
            try prepareBuildDirectory(for: target)
            let stageSourceDir = try sourceDirectory(for: target)
            switch pipeline {
            case let .stages(stages):
                for (index, stage) in stages.enumerated() {
                    try ensureNotCancelled(id: id)
                    await eventHandler(.stageStarted(index: index, tool: stage.tool))
                    // The callback itself may cancel; never launch after it.
                    try ensureNotCancelled(id: id)
                    let plan = try commandPlan(for: stage.tool, options: stage.options, target: target)
                    let isLatexmk = stage.tool == .latexmk || stage.tool == .latexmkXeLaTeX || stage.tool == .latexmkLuaLaTeX
                    active?.currentStageIsLatexmk = isLatexmk
                    // R6M-26: latexmk runs with -cd in the main source's folder,
                    // so TeX reports log paths relative to stageSourceDir.
                    setLogDirectory(isLatexmk ? stageSourceDir : target.projectRoot, launchedFrom: target.projectRoot)
                    let request = BuildProcessRequest(
                        buildID: id,
                        stageIndex: index,
                        command: .direct(plan),
                        projectRoot: target.projectRoot,
                        sourceDirectory: stageSourceDir
                    )
                    let result = try await executor.execute(request) { output in
                        await self.receive(output, for: id, eventHandler: eventHandler)
                    }
                    ownership.add(result.placedOutputs)
                    try ensureNotCancelled(id: id)
                    guard result.exitCode == 0 else {
                        throw BuildOrchestratorError.processFailed(stage: index, exitCode: result.exitCode)
                    }
                }
            case let .custom(command):
                try ensureNotCancelled(id: id)
                await eventHandler(.stageStarted(index: 0, tool: nil))
                // The callback itself may cancel; never launch after it.
                try ensureNotCancelled(id: id)
                active?.currentStageIsLatexmk = false
                let customWorkingDir: URL = switch command.workingDirectory {
                case .projectRoot: target.projectRoot
                case .sourceDirectory: stageSourceDir
                case let .explicit(path):
                    path.hasPrefix("/") ? URL(fileURLWithPath: path, isDirectory: true)
                        : target.projectRoot.appendingPathComponent(path, isDirectory: true)
                }
                let known = LatexmkRun.workingDirectory(of: command.command, from: customWorkingDir)
                let directory = known ?? customWorkingDir
                setLogDirectory(directory, launchedFrom: directory, fixed: known != nil)
                let request = BuildProcessRequest(
                    buildID: id,
                    stageIndex: 0,
                    command: .loginShell(command),
                    projectRoot: target.projectRoot,
                    sourceDirectory: stageSourceDir
                )
                let result = try await executor.execute(request) { output in
                    await self.receive(output, for: id, eventHandler: eventHandler)
                }
                ownership.add(result.placedOutputs)
                try ensureNotCancelled(id: id)
                guard result.exitCode == 0 else {
                    throw BuildOrchestratorError.processFailed(stage: 0, exitCode: result.exitCode)
                }
            }
        } catch let error as BuildOrchestratorError {
            stageFailure = error
        } catch let error as BuildProcessExecutorError {
            stageFailure = .processError(error.localizedDescription)
        } catch {
            stageFailure = .processError(String(describing: error))
        }

        await flushParser(for: id, eventHandler: eventHandler)
        await readLogsOfSkippedTools(for: id, target: target, pipeline: pipeline, eventHandler: eventHandler)
        if active?.latexmkMovedOutput == true { ownership.noteLatexmkMovedOutput() }
        if active?.loggedOutputWritten == true { ownership.noteLoggedOutputWritten() }
        let cancelled = active?.cancellationRequested == true

        if cancelled {
            let disposition = try await restoreForBuild(
                id: id,
                previous: &preexistingPDF,
                syncTeX: preexistingSyncTeX,
                outputURL: outputURL,
                ownership: ownership,
                eventHandler: eventHandler
            )
            let lifecycle = BuildLifecycle.cancelled(finishedAtMilliseconds: nowMilliseconds())
            return await finish(id: id, lifecycle: lifecycle, disposition: disposition, eventHandler: eventHandler)
        }
        if stageFailure != nil {
            let disposition = try await restoreForBuild(
                id: id,
                previous: &preexistingPDF,
                syncTeX: preexistingSyncTeX,
                outputURL: outputURL,
                ownership: ownership,
                eventHandler: eventHandler
            )
            let lifecycle = BuildLifecycle.failed(exitCode: failureExitCode(stageFailure), finishedAtMilliseconds: nowMilliseconds())
            _ = await finish(id: id, lifecycle: lifecycle, disposition: disposition, eventHandler: eventHandler)
            throw stageFailure!
        }
        // R11M-09: TeX's "no pages", or a PDF it wrote elsewhere, with the
        // file from before the build still at the output is the old paper,
        // not this run's; a latexmk run with nothing to do keeps its PDF.
        let noPages = active?.noPages == true
        let reportedElsewhere = outputElsewhere(
            than: outputURL,
            found: preexistingPDF,
            source: source,
            target: target,
            pipeline: pipeline,
            onDevice: selectedOnDevice || ownership.isPlaced
        )
        if noPages || reportedElsewhere != nil {
            let outputExists = fileManager.fileExists(atPath: outputURL.path)
            let isUnchanged = preexistingPDF.exists ? unchanged(preexistingPDF, at: outputURL) : !outputExists
            if let reportedElsewhere, !outputExists || isUnchanged {
                let disposition = try await restoreForBuild(
                    id: id,
                    previous: &preexistingPDF,
                    syncTeX: preexistingSyncTeX,
                    outputURL: outputURL,
                    ownership: ownership,
                    eventHandler: eventHandler
                )
                let lifecycle = BuildLifecycle.failed(exitCode: nil, finishedAtMilliseconds: nowMilliseconds())
                _ = await finish(id: id, lifecycle: lifecycle, disposition: disposition, eventHandler: eventHandler)
                if reportedElsewhere == outputURL {
                    throw BuildOrchestratorError.processError("The build did not verify that \(target.outputPDFPath) is up to date.")
                }
                let root = target.projectRoot.standardizedFileURL.resolvingSymlinksInPath().path + "/"
                let shown = reportedElsewhere.path.hasPrefix(root) ? String(reportedElsewhere.path.dropFirst(root.count)) : reportedElsewhere.path
                throw BuildOrchestratorError.processError(
                    "Build succeeded, but output was written to \(shown) instead of \(target.outputPDFPath)."
                )
            }
            if noPages && isUnchanged {
                let disposition = try await restoreForBuild(
                    id: id,
                    previous: &preexistingPDF,
                    syncTeX: preexistingSyncTeX,
                    outputURL: outputURL,
                    ownership: ownership,
                    eventHandler: eventHandler
                )
                let lifecycle = BuildLifecycle.failed(exitCode: nil, finishedAtMilliseconds: nowMilliseconds())
                _ = await finish(id: id, lifecycle: lifecycle, disposition: disposition, eventHandler: eventHandler)
                throw BuildOrchestratorError.missingPDF
            }
        }
        // Above the cap the PDF stays on disk and no bytes are kept. An
        // empty or non-%PDF file is no PDF (MAC-23, R6M-84).
        guard let result = try? readBuildPDF(outputURL), hasPDFHeader(result, at: outputURL) else {
            let disposition = try await restoreForBuild(
                id: id,
                previous: &preexistingPDF,
                syncTeX: preexistingSyncTeX,
                outputURL: outputURL,
                ownership: ownership,
                eventHandler: eventHandler
            )
            let lifecycle = BuildLifecycle.failed(exitCode: nil, finishedAtMilliseconds: nowMilliseconds())
            _ = await finish(id: id, lifecycle: lifecycle, disposition: disposition, eventHandler: eventHandler)
            throw BuildOrchestratorError.missingPDF
        }

        // R11M-05: latexmk compared contents and ran nothing, so the recorder
        // still describes these sources; date it now so a source saved again
        // with the same text does not look newer to Export. With `$aux_dir`
        // the recorder is elsewhere, and the one beside the PDF is a leftover.
        let checked = active?.reportedOutputs.contains { $0.evidence == .checked(source) && $0.url == outputURL } == true
            || (active?.currentStageIsLatexmk == true && active?.pendingCheck == .checked(source))
        var customCommand: String?
        if case let .custom(plan) = pipeline { customCommand = plan.command }
        if checked, LatexmkRun.auxiliaryDirectory(command: customCommand, settingsIn: [target.projectRoot, source.deletingLastPathComponent()]) == nil {
            let recorder = outputURL.deletingPathExtension().appendingPathExtension("fls")
            if FileStamp.regularFile(recorder) != nil {
                try? fileManager.setAttributes([.modificationDate: Date()], ofItemAtPath: recorder.path)
            }
        }
        lastSuccessfulPDF = result.bytes
        lastSuccessfulPDFPath = outputURL
        let lifecycle = BuildLifecycle.succeeded(exitCode: 0, finishedAtMilliseconds: nowMilliseconds())
        return await finish(
            id: id,
            lifecycle: lifecycle,
            disposition: .replacedWithSuccessfulPDF,
            eventHandler: eventHandler
        )
    }

    public func cancel(
        gracePeriodMilliseconds: UInt64 = 1_000
    ) async throws {
        guard var active else { throw BuildOrchestratorError.noBuildRunning }
        guard !active.cancellationRequested else { return }
        _ = try BuildCancellation(
            requestedAtMilliseconds: nowMilliseconds(),
            gracePeriodMilliseconds: gracePeriodMilliseconds
        )
        active.cancellationRequested = true
        active.lifecycle = .cancelling
        self.active = active
        await active.eventHandler(.lifecycle(.cancelling))
        await executor.cancel(buildID: active.id)
    }

    @discardableResult
    public func cleanup(_ policy: CleanupPolicy) throws -> [String] {
        guard active == nil else { throw BuildOrchestratorError.buildAlreadyRunning }
        guard let target else { throw BuildOrchestratorError.noSelection }
        let candidates: Set<String>
        switch policy {
        case .preserveAll:
            return []
        case let .removeKnownAuxiliaryFiles(paths):
            candidates = paths
        case .removeBuildDirectory:
            guard let directory = target.buildDirectoryPath else { return [] }
            candidates = [directory]
        }

        var removed: [String] = []
        for path in candidates.sorted() {
            try BuildTarget.validateRelative(path)
            guard target.declaredGeneratedPaths.contains(path) else {
                throw BuildOrchestratorError.undeclaredGeneratedPath(path)
            }
            guard path != target.sourcePath, path != target.outputPDFPath else {
                if path == target.sourcePath { throw BuildOrchestratorError.sourceDeletionRisk }
                continue
            }
            let url = try target.url(for: path)
            if fileManager.fileExists(atPath: url.path) {
                try fileManager.removeItem(at: url)
                removed.append(path)
            }
        }
        return removed
    }

    private func receive(
        _ output: BuildProcessOutput,
        for id: BuildID,
        eventHandler: EventHandler
    ) async {
        guard self.active?.id == id else { return }
        let text = decodeStreamingUTF8(output.bytes, channel: output.channel)
        scanProvenance(output.bytes, channel: output.channel)
        let parsed = self.active?.parser.consume(output.bytes, channel: output.channel) ?? []
        let superseded = self.active?.parser.takeSuperseded() ?? []
        if !text.isEmpty {
            let log = BuildLogEntry(sequence: logSequence, channel: output.channel, text: text)
            logSequence += 1
            await eventHandler(.log(log))
        }
        await emit(parsed, superseding: superseded, for: id, eventHandler: eventHandler)
    }

    private func setLogDirectory(_ directory: URL, launchedFrom launch: URL, fixed: Bool = true) {
        active?.pendingCheck = nil
        active?.parser.setWorkingDirectory(directory, launchedFrom: launch, fixed: fixed)
        if let root = target?.projectRoot { active?.logDirectory = LogDirectory(projectRoot: root, current: directory, launch: launch, fixed: fixed) }
    }

    private func flushParser(for id: BuildID, eventHandler: EventHandler) async {
        guard self.active?.id == id else { return }
        for channel in [BuildLogChannel.standardOutput, .standardError, .system] {
            if let carry = self.active?.logUTF8Carry.removeValue(forKey: channel), !carry.isEmpty {
                let text = String(decoding: carry, as: UTF8.self)
                let log = BuildLogEntry(sequence: logSequence, channel: channel, text: text)
                logSequence += 1
                await eventHandler(.log(log))
            }
            if let tail = self.active?.provenanceBuffers.removeValue(forKey: channel), !tail.isEmpty {
                scanProvenanceLine(String(decoding: tail, as: UTF8.self))
            }
        }
        let parsed = self.active?.parser.finish() ?? []
        await emit(parsed, superseding: self.active?.parser.takeSuperseded() ?? [], for: id, eventHandler: eventHandler)
    }

    /// latexmk runs only the tools whose files changed. What the others said is
    /// in the logs of their last run, which describe the same sources (R12M-09).
    private func readLogsOfSkippedTools(for id: BuildID, target: BuildTarget, pipeline: BuildPipeline, eventHandler: EventHandler) async {
        guard let runs = active?.latexmkRuns, !runs.isEmpty, active?.cancellationRequested == false else { return }
        var command: String?
        if case let .custom(plan) = pipeline { command = plan.command }
        for run in runs {
            let auxiliary = LatexmkRun.auxiliaryDirectory(command: command, settingsIn: [run.directory, target.projectRoot])
            for log in run.logsOfSkippedTools(auxiliaryDirectory: auxiliary) {
                guard let read = FileStamp.readFollowingLinks(log, maxBytes: Self.maxBuildPDFBytes), let data = read.data else { continue }
                active?.parser.setWorkingDirectory(run.directory)
                await emit(active?.parser.readLogFile(data) ?? [], superseding: [], for: id, eventHandler: eventHandler)
            }
        }
    }

    /// The PDF the build wrote somewhere else than the output, when the one at
    /// the output is not its paper (R11M-09). A command may also build other
    /// documents and find this one up to date (R12M-08).
    private func outputElsewhere(
        than outputURL: URL,
        found: PDFSnapshot,
        source: URL,
        target: BuildTarget,
        pipeline: BuildPipeline,
        onDevice: Bool
    ) -> URL? {
        let output = outputURL.standardizedFileURL.resolvingSymlinksInPath()
        var elsewhere: URL?
        var unscopedWritten = false
        if let pending = active?.pendingCheck, pending == .unscoped { elsewhere = output }
        for report in active?.reportedOutputs ?? [] {
            let url = report.url
            if url == output, report.evidence == .written || report.evidence == .checked(source) { return nil }
            if url == output, report.evidence == .unscopedWritten { unscopedWritten = true }
            if elsewhere?.lastPathComponent != output.lastPathComponent { elsewhere = url }
        }
        if unscopedWritten { return output }
        guard let elsewhere, let current = FileStamp.regularFile(output) else { return elsewhere }
        // A newer timestamp than another paper's PDF says nothing about
        // whether this one includes the latest edits. An SSH build may not
        // even have fetched the other paper's PDF.
        if active?.lostPDF == true || hasNewerSource(
            than: current,
            output: output,
            source: source,
            target: target,
            pipeline: pipeline,
            onDevice: onDevice
        ) { return elsewhere }
        guard elsewhere != output, elsewhere.lastPathComponent == output.lastPathComponent,
              let other = FileStamp.regularFile(elsewhere) else { return nil }
        // Made from the other one, as `cp build/main.pdf main.pdf` does.
        if current.modified > other.modified { return nil }
        if let bytes = found.bytes, (try? Data(contentsOf: elsewhere)) == bytes { return nil }
        return elsewhere
    }

    /// Whether the main file, or a file the recorder beside the PDF (or in
    /// `$aux_dir`) lists as read, changed after the PDF was made. The
    /// document's own files such as `main.bbl` can be written again without a
    /// new PDF.
    private func hasNewerSource(
        than pdf: FileStamp,
        output: URL,
        source: URL,
        target: BuildTarget,
        pipeline: BuildPipeline,
        onDevice: Bool
    ) -> Bool {
        func canonicalPath(_ path: String) -> String {
            URL(fileURLWithPath: path).resolvingSymlinksInPath().standardizedFileURL.path
        }
        let sourceDir = source.deletingLastPathComponent()
        var customCommand: String?
        if case let .custom(plan) = pipeline { customCommand = plan.command }
        let auxDir = active?.latexmkRuns.last?.auxiliaryDirectory.flatMap({ $0.isEmpty ? nil : $0 })
            ?? LatexmkRun.auxiliaryDirectory(command: customCommand, settingsIn: [sourceDir, target.projectRoot])
                .flatMap({ $0.isEmpty ? nil : $0 })
        let flsName = output.deletingPathExtension().lastPathComponent + ".fls"
        var candidates: [URL] = []
        if let auxDir {
            if auxDir.hasPrefix("/") {
                candidates.append(URL(fileURLWithPath: auxDir, isDirectory: true).appendingPathComponent(flsName))
            } else {
                candidates.append(sourceDir.appendingPathComponent(auxDir, isDirectory: true).appendingPathComponent(flsName))
                candidates.append(target.projectRoot.appendingPathComponent(auxDir, isDirectory: true).appendingPathComponent(flsName))
            }
        }
        candidates.append(output.deletingPathExtension().appendingPathExtension("fls"))
        var seenCandidates = Set<String>()
        var recorder = ""
        var recorderURL: URL?
        for candidate in candidates {
            let standardized = candidate.standardizedFileURL
            guard seenCandidates.insert(standardized.path).inserted else { continue }
            if let text = try? String(contentsOf: standardized, encoding: .utf8) {
                recorder = text
                recorderURL = standardized
                break
            }
        }
        let paths = TeXRecorder(
            recorder,
            workingDirectory: sourceDir,
            projectRoot: target.projectRoot,
            onDevice: onDevice
        )
        var generated = Set(paths.outputs.map(canonicalPath))
        // BibTeX, makeindex and makeglossaries run separately from TeX.
        var generatedBases = [output.deletingPathExtension()]
        if let recorderURL { generatedBases.append(recorderURL.deletingPathExtension()) }
        for base in generatedBases {
            for ext in ["bbl", "ind", "gls", "acr", "nls"] {
                generated.insert(canonicalPath(base.appendingPathExtension(ext).path))
            }
        }
        let sources = Set(paths.inputs.map(canonicalPath))
            .subtracting(generated)
            .union([canonicalPath(source.path)])
        return sources.contains { (FileStamp.regularFile(URL(fileURLWithPath: $0))?.modified ?? .min) > pdf.modified }
    }

    /// R6M-66: carries an incomplete trailing UTF-8 sequence (1–3 bytes) into
    /// the next chunk on the same channel so multi-byte characters split across
    /// pipe reads never turn into U+FFFD in the Build Log.
    private func decodeStreamingUTF8(_ bytes: Data, channel: BuildLogChannel) -> String {
        guard var carry = active?.logUTF8Carry.removeValue(forKey: channel) else {
            return splitAndDecodeUTF8(bytes, channel: channel)
        }
        carry.append(bytes)
        return splitAndDecodeUTF8(carry, channel: channel)
    }

    private func splitAndDecodeUTF8(_ data: Data, channel: BuildLogChannel) -> String {
        let count = data.count
        guard count > 0 else { return "" }
        let start = data.startIndex
        let lastByte = data[data.index(start, offsetBy: count - 1)]
        if lastByte < 0x80 {
            return String(decoding: data, as: UTF8.self)
        }
        let minPos = max(0, count - 4)
        var pos = count - 1
        while pos > minPos && (data[data.index(start, offsetBy: pos)] & 0xC0) == 0x80 {
            pos -= 1
        }
        let lead = data[data.index(start, offsetBy: pos)]
        let expected: Int
        if (lead & 0xE0) == 0xC0 {
            expected = 2
        } else if (lead & 0xF0) == 0xE0 {
            expected = 3
        } else if (lead & 0xF8) == 0xF0 {
            expected = 4
        } else {
            return String(decoding: data, as: UTF8.self)
        }
        let available = count - pos
        if available < expected {
            let splitIndex = data.index(start, offsetBy: pos)
            active?.logUTF8Carry[channel] = Data(data[splitIndex...])
            return pos == 0 ? "" : String(decoding: data[..<splitIndex], as: UTF8.self)
        }
        return String(decoding: data, as: UTF8.self)
    }

    private func scanProvenance(_ bytes: Data, channel: BuildLogChannel) {
        var buffer = active?.provenanceBuffers.removeValue(forKey: channel) ?? Data()
        buffer.append(bytes)
        var start = buffer.startIndex
        while let newline = buffer[start...].firstIndex(of: 0x0A) {
            var lineData = buffer[start..<newline]
            if lineData.last == 0x0D { lineData = lineData.dropLast() }
            scanProvenanceLine(String(decoding: lineData, as: UTF8.self))
            start = buffer.index(after: newline)
        }
        if start > buffer.startIndex { buffer.removeSubrange(..<start) }
        if buffer.count <= 4096 {
            active?.provenanceBuffers[channel] = buffer
        }
    }

    private func scanProvenanceLine(_ line: String) {
        let trimmed = line.trimmingCharacters(in: .whitespaces)
        if trimmed.lowercased().contains("no pages of output.") { active?.noPages = true }
        if trimmed.hasSuffix("no output PDF file produced!") { active?.lostPDF = true }
        active?.logDirectory.read(line)
        guard let directory = active?.logDirectory else { return }
        let nothing = "Latexmk: Nothing to do for '"
        if trimmed.hasPrefix(nothing), trimmed.hasSuffix("'.") {
            let name = String(trimmed.dropFirst(nothing.count).dropLast(2))
            // A shell can silently cd to another paper with the same name.
            let scoped = directory.isKnown || name.hasPrefix("/")
            active?.pendingCheck = scoped ? .checked(directory.url(for: name).resolvingSymlinksInPath()) : .unscoped
            return
        }
        if trimmed.hasPrefix("Latexmk: This is Latexmk") || trimmed.hasPrefix("Latexmk: Changing directory")
            || trimmed.hasPrefix("Latexmk: Undoing directory") {
            active?.pendingCheck = nil
        }
        // Where TeX and latexmk say the PDF is (R11M-09).
        func report(_ name: Substring, evidence: OutputEvidence = .written) {
            // XeTeX names its `main.xdv`; the PDF made from it lies beside it.
            let path = ((name.trimmingCharacters(in: CharacterSet(charactersIn: "\" ")) as NSString).deletingPathExtension as NSString)
                .appendingPathExtension("pdf")
            if let path { active?.reportedOutputs.append((directory.url(for: path).resolvingSymlinksInPath(), evidence)) }
            active?.pendingCheck = nil
        }
        let written = "Output written on ", finished = "Latexmk: All targets ("
        if trimmed.hasPrefix(written), let end = trimmed.range(of: " (", options: .backwards) {
            let rawName = trimmed[..<end.lowerBound].dropFirst(written.count)
            let cleanName = rawName.trimmingCharacters(in: CharacterSet(charactersIn: "\" "))
            let scoped = directory.isKnown || cleanName.hasPrefix("/")
            let evidence: OutputEvidence = scoped ? .written : .unscopedWritten
            report(rawName, evidence: evidence)
            if !scoped {
                // Keep a following `Latexmk: All targets (...) are up-to-date`
                // from upgrading an unscoped relative write to `.written`.
                active?.pendingCheck = .unscopedWritten
            }
        } else if trimmed.hasPrefix(finished), let end = trimmed.range(of: ") are up-to-date") {
            // `main.pdf`, `aux/main.xdv main.pdf`, or `main.dvi main.ps main.pdf`.
            var name = trimmed[..<end.lowerBound].dropFirst(finished.count)
            var auxiliaryDirectory: String?
            if let intermediate = name.range(of: ".xdv ") {
                auxiliaryDirectory = (String(name[..<intermediate.lowerBound]) as NSString).deletingLastPathComponent
                name = name[intermediate.upperBound...]
            }
            for made in [".dvi ", ".ps "] {
                if let intermediate = name.range(of: made) { name = name[intermediate.upperBound...] }
            }
            report(name, evidence: active?.pendingCheck ?? .written)
            let run = LatexmkRun(directory: directory.current, pdfPath: String(name), auxiliaryDirectory: auxiliaryDirectory, shownLogs: active?.shownLogs ?? [])
            active?.latexmkRuns.append(run)
            active?.shownLogs = []
        }
        // The log of a tool whose output the build shows.
        for (sign, end) in [("Transcript written on ", "."), ("The top-level auxiliary file: ", ".aux"), ("INFO - Logfile is '", "'")]
        where trimmed.hasPrefix(sign) && trimmed.hasSuffix(end) {
            let name = (trimmed.dropFirst(sign.count).dropLast(end.count).trimmingCharacters(in: ["\""]) as NSString).lastPathComponent
            active?.shownLogs.insert(end == ".aux" ? name + ".blg" : name)
        }
        guard let outputName = active?.outputPDFName, !outputName.isEmpty else { return }
        func matchesOutput(_ raw: Substring) -> Bool {
            let trimmed = raw.trimmingCharacters(in: CharacterSet.whitespacesAndNewlines.union(CharacterSet(charactersIn: "'\"")))
            return trimmed == outputName || trimmed.hasSuffix("/" + outputName)
        }
        // R6M-17: latexmk with $aux_dir moves the PDF into place via rename
        // and logs "Latexmk: Moving 'aux/main.pdf' to 'main.pdf'".
        if active?.currentStageIsLatexmk == true,
           let moveRange = line.range(of: "Latexmk: Moving "),
           let toRange = line.range(of: " to ", range: moveRange.upperBound..<line.endIndex) {
            let destination = line[toRange.upperBound...]
            if matchesOutput(destination) {
                active?.latexmkMovedOutput = true
                active?.loggedOutputWritten = true
            }
        }
        // R6BM-04: TeX engines log "Output written on <path> (...)" when they
        // actually create/write the PDF.
        if let writtenRange = line.range(of: "Output written on ") {
            let rest = line[writtenRange.upperBound...]
            let target = rest.range(of: " (").map { rest[..<$0.lowerBound] } ?? rest
            let cleanTarget = target.trimmingCharacters(in: CharacterSet.whitespacesAndNewlines.union(CharacterSet(charactersIn: "'\"")))
            if matchesOutput(target), directory.isKnown || cleanTarget.hasPrefix("/") {
                active?.loggedOutputWritten = true
            }
        }
    }

    private func emit(
        _ records: [BuildIssueRecord],
        superseding superseded: Set<UInt64>,
        for id: BuildID,
        eventHandler: EventHandler
    ) async {
        // Mutating self.active in place keeps the issue list and key set
        // copy-on-write unique — a local copy per record made each append
        // O(issues) and a warning-heavy build quadratic.
        for record in records {
            guard self.active?.id == id else { return }
            let key = IssueKey(record)
            let isKnown = self.active?.issueKeys[key] != nil
            self.active?.issueKeys[key, default: []].insert(record.sequence)
            guard !isKnown else { continue }
            self.active?.issues.append(record)
            await eventHandler(.issue(record))
        }
        // An issue the later run reported again stays.
        guard !superseded.isEmpty, var keys = self.active?.issueKeys, self.active?.id == id else { return }
        for (key, sequences) in keys where !sequences.isDisjoint(with: superseded) {
            let remaining = sequences.subtracting(superseded)
            keys[key] = remaining.isEmpty ? nil : remaining
        }
        self.active?.issueKeys = keys
        let before = self.active?.issues ?? []
        let issues = before.filter { keys[IssueKey($0)] != nil }
        guard issues.count < before.count else { return }
        self.active?.issues = issues
        await eventHandler(.issuesReplaced(issues))
    }

    private func finish(
        id: BuildID,
        lifecycle: BuildLifecycle,
        disposition: BuildArtifactDisposition,
        eventHandler: EventHandler
    ) async -> BuildOutcome {
        let issues = active?.id == id ? active?.issues ?? [] : []
        active = nil
        let outcome = BuildOutcome(
            buildID: id,
            lifecycle: lifecycle,
            issues: issues,
            artifactDisposition: disposition
        )
        mostRecentOutcome = outcome
        await eventHandler(.lifecycle(lifecycle))
        return outcome
    }

    private func ensureNotCancelled(id: BuildID) throws {
        guard let active, active.id == id, !active.cancellationRequested else {
            throw BuildOrchestratorError.cancelled
        }
    }

    private func commandPlan(for tool: BuildToolStage, options: EngineOptions, target: BuildTarget) throws -> DirectCommandPlan {
        let engineFlags = (options.haltOnError ? ["-halt-on-error"] : []) + (options.shellEscape ? ["-shell-escape"] : [])
        let source = Self.pathArgument(target.sourcePath)
        let texEnvironment = EnvironmentPolicy.inherit(overrides: [EnvironmentPolicy.texPrintLine.name: EnvironmentPolicy.texPrintLine.width])
        switch tool {
        case .xelatex:
            return try DirectCommandPlan(executable: "xelatex", arguments: ["-synctex=1", "-interaction=nonstopmode", "-file-line-error"] + engineFlags + outputDirectoryArguments(for: target) + [source], environment: texEnvironment)
        case .pdflatex:
            return try DirectCommandPlan(executable: "pdflatex", arguments: ["-synctex=1", "-interaction=nonstopmode", "-file-line-error"] + engineFlags + outputDirectoryArguments(for: target) + [source], environment: texEnvironment)
        case .lualatex:
            return try DirectCommandPlan(executable: "lualatex", arguments: ["-synctex=1", "--interaction=nonstopmode", "--file-line-error"] + engineFlags + outputDirectoryArguments(for: target) + [source], environment: texEnvironment)
        case .latexmk, .latexmkXeLaTeX, .latexmkLuaLaTeX:
            // MAC-25: -cd, makeindex and bibtex each get the bare file name
            // from latexmk (4.83), so "./" cannot carry it through.
            let name = (target.sourcePath as NSString).lastPathComponent
            guard !name.hasPrefix("-") else { throw BuildOrchestratorError.unsupportedMainName(name) }
            let engine = tool == .latexmkXeLaTeX ? "-pdfxe" : (tool == .latexmkLuaLaTeX ? "-pdflua" : "-pdf")
            // latexmk passes -latexoption to every *latex run and reads
            // $bibtex from -e; all stay argv words, never shell text.
            let latexFlags = engineFlags.map { "-latexoption=\($0)" }
                // Checked again here: a decoded EngineOptions skips init's check, and
                // latexmk evaluates this as Perl.
                + (options.bibProgram.flatMap { TeXMagicComments.bibPrograms.contains($0) && $0 != "biber" ? ["-e", "$bibtex=q/\($0) %O %S/"] : nil } ?? [])
            // latexmk owns bibliography/index dependencies and reruns. -cd
            // keeps relative inputs and output files beside the main source,
            // even when the workspace contains a nested manuscript directory.
            // R6M-65: pass `source` (with `./` when a leading folder starts
            // with `-`) so latexmk never reads `-notes/main.tex` as an option.
            return try DirectCommandPlan(executable: "latexmk", arguments: [engine, "-cd", "-synctex=1", "-interaction=nonstopmode", "-file-line-error"] + latexFlags + outdirArguments(for: target) + [source], environment: texEnvironment)
        case .bibtex:
            return try DirectCommandPlan(executable: "bibtex", arguments: [Self.pathArgument(jobName(for: target))])
        case .makeindex:
            return try DirectCommandPlan(executable: "makeindex", arguments: [Self.pathArgument(jobName(for: target))])
        }
    }

    /// A relative path as one argv word that no tool reads as an option:
    /// `-draft.tex` goes as `./-draft.tex` (MAC-25).
    private static func pathArgument(_ path: String) -> String {
        path.hasPrefix("-") ? "./" + path : path
    }

    /// Engines run from the project root, where the build directory is
    /// already a usable relative path. Arguments stay relative so the
    /// identical plan can execute remotely under a different root.
    private func outputDirectoryArguments(for target: BuildTarget) -> [String] {
        guard let directory = target.buildDirectoryPath else { return [] }
        return ["-output-directory=\(directory)"]
    }

    /// latexmk's -cd changes into the source directory first, so -outdir
    /// must climb back out: one "../" per source-directory component.
    private func outdirArguments(for target: BuildTarget) -> [String] {
        guard let directory = target.buildDirectoryPath else { return [] }
        let depth = target.sourcePath.split(separator: "/").count - 1
        return ["-outdir=\(String(repeating: "../", count: depth))\(directory)"]
    }

    private func jobName(for target: BuildTarget) -> String {
        guard let directory = target.buildDirectoryPath else {
            return jobName(target.sourcePath)
        }
        let stem = ((target.sourcePath as NSString).lastPathComponent as NSString).deletingPathExtension
        return directory + "/" + stem
    }

    private func jobName(_ sourcePath: String) -> String {
        let source = sourcePath as NSString
        let directory = source.deletingLastPathComponent
        let base = source.lastPathComponent as NSString
        let stem = base.deletingPathExtension
        return directory.isEmpty ? stem : directory + "/" + stem
    }

    private func sourceDirectory(for target: BuildTarget) throws -> URL {
        let sourceURL = try target.url(for: target.sourcePath)
        return sourceURL.deletingLastPathComponent()
    }

    /// Creates the build directory and mirrors the source subdirectories a
    /// nested \include needs: TeX engines and latexmk 4.83 do not create
    /// nested directories inside -output-directory/-outdir, so a chapter
    /// aux fails to open without them. Engine stages run from the project
    /// root and latexmk's -cd runs from the source directory, so both
    /// relative views are mirrored.
    private func prepareBuildDirectory(for target: BuildTarget) throws {
        guard let directory = target.buildDirectoryPath else { return }
        // The lexical path, checked before target.url resolves it — a
        // symlinked output root must be caught before its resolved
        // destination is used.
        try requireUnredirected(
            target.projectRoot.appendingPathComponent(directory),
            relativePath: directory
        )
        let outputURL = try target.url(for: directory)
        try fileManager.createDirectory(at: outputURL, withIntermediateDirectories: true)
        // Keep live outputs out of Git, so a Commit that stages everything cannot sweep them in.
        if directory.hasPrefix(BuildTarget.liveDirectoryName + "/") {
            let ignore = target.projectRoot
                .appendingPathComponent(BuildTarget.liveDirectoryName)
                .appendingPathComponent(".gitignore")
            // withoutOverwriting (O_EXCL): never replaces a file and never writes through a symlink.
            try? Data("*\n".utf8).write(to: ignore, options: .withoutOverwriting)
        }
        try mirrorTeXSubdirectories(of: target.projectRoot, into: outputURL)
        let sourceURL = try sourceDirectory(for: target)
        if sourceURL.path != target.projectRoot.path {
            try mirrorTeXSubdirectories(of: sourceURL, into: outputURL)
        }
    }

    /// A prepared output path must be exactly where it claims: any symlink
    /// below the resolved project root — the output root or a mirrored
    /// child — redirects artifacts outside the live output tree or back
    /// into the source tree, and is rejected before anything is written.
    private func requireUnredirected(_ candidate: URL, relativePath: String) throws {
        // Each component by itself: a resolved path is spelled as the folder is
        // on disk, `Chapters` where the source now says `chapters` (R12M-23).
        var component = candidate.standardizedFileURL
        for _ in relativePath.split(separator: "/") {
            if (try? fileManager.attributesOfItem(atPath: component.path))?[.type] as? FileAttributeType == .typeSymbolicLink {
                throw BuildOrchestratorError.pathTraversal(relativePath)
            }
            component.deleteLastPathComponent()
        }
    }

    /// Dependency caches that never hold project TeX sources and are too
    /// large to scan on every build.
    private static let prunedSubdirectoryNames: Set<String> = [
        "node_modules", "__pycache__", "venv",
    ]

    /// Mirrors each directory that directly contains .tex files (with its
    /// ancestors) so chapter aux paths under the output directory exist.
    /// Hidden directories, directory symlinks, pruned dependency trees,
    /// and the output subtree itself are never entered.
    private func mirrorTeXSubdirectories(of root: URL, into outputURL: URL) throws {
        guard let enumerator = fileManager.enumerator(
            at: root,
            includingPropertiesForKeys: [.isDirectoryKey, .isSymbolicLinkKey],
            options: [.skipsHiddenFiles]
        ) else { return }
        // Darwin enumerates /var and /tmp roots as /private/..., while the
        // roots here come from resolvingSymlinksInPath, which strips /private.
        // Entered directories are never symlinks, so resolving only
        // normalizes that prefix.
        for case let url as URL in enumerator {
            let values = try url.resourceValues(forKeys: [.isDirectoryKey, .isSymbolicLinkKey])
            if values.isSymbolicLink == true {
                // Darwin's NSDirectoryEnumerator never descends into symlinks;
                // calling skipDescendants() on a non-directory entry skips the
                // remaining entries of its enclosing directory.
                if values.isDirectory == true {
                    enumerator.skipDescendants()
                }
                var targetIsDirectory: ObjCBool = false
                if fileManager.fileExists(atPath: url.path, isDirectory: &targetIsDirectory),
                   targetIsDirectory.boolValue,
                   !Self.prunedSubdirectoryNames.contains(url.lastPathComponent) {
                    let parent = url.deletingLastPathComponent().resolvingSymlinksInPath()
                    let parentPrefix = root.path + "/"
                    let relative: String?
                    if parent.path == root.path {
                        relative = url.lastPathComponent
                    } else if parent.path.hasPrefix(parentPrefix) {
                        relative = String(parent.path.dropFirst(parentPrefix.count)) + "/" + url.lastPathComponent
                    } else {
                        relative = nil
                    }
                    if let relative, !relative.isEmpty {
                        let destination = outputURL.appendingPathComponent(relative)
                        try requireUnredirected(destination, relativePath: relative)
                        try fileManager.createDirectory(at: destination, withIntermediateDirectories: true)
                    }
                }
                continue
            }
            if values.isDirectory == true {
                if url.resolvingSymlinksInPath().path == outputURL.path
                    || Self.prunedSubdirectoryNames.contains(url.lastPathComponent) {
                    enumerator.skipDescendants()
                }
                continue
            }
            let directory = url.deletingLastPathComponent().resolvingSymlinksInPath()
            guard url.pathExtension.lowercased() == "tex",
                  directory.path.hasPrefix(root.path + "/") else { continue }
            let relative = String(directory.path.dropFirst(root.path.count + 1))
            guard !relative.isEmpty else { continue }
            let destination = outputURL.appendingPathComponent(relative)
            try requireUnredirected(destination, relativePath: relative)
            try fileManager.createDirectory(at: destination, withIntermediateDirectories: true)
        }
    }

    /// PDFs larger than this are never read into memory: a build keeps them
    /// on disk and backs them up by file copy (the Rust `MAX_BUILD_PDF_BYTES`).
    public static let maxBuildPDFBytes = 50 * 1024 * 1024

    /// What the preview says instead of showing a PDF over the cap.
    public static func tooLargeToPreview(_ pdfName: String) -> String {
        "\(pdfName) is larger than \(maxBuildPDFBytes / (1024 * 1024)) MB, too large to preview."
    }

    /// The output PDF as a build found it: its bytes, or, above the cap, only
    /// its size and date plus a backup copy on disk.
    private struct PDFSnapshot {
        var bytes: Data?
        var keptOnDisk = false
        var backup: URL?
        /// The file the build found, which is the one it may write in place.
        var identity: FileIdentity?

        var exists: Bool { bytes != nil || keptOnDisk }
    }

    private func stamp(_ url: URL) throws -> FileStamp? {
        do { return try FileStamp.of(url) } catch { throw BuildOrchestratorError.artifactRestorationFailed }
    }

    private func readBuildPDF(_ url: URL) throws -> PDFSnapshot {
        guard fileManager.fileExists(atPath: url.path) else { return PDFSnapshot() }
        let identity = try stamp(url)?.identity
        let attributes = try fileManager.attributesOfItem(atPath: url.path)
        let size = (attributes[.size] as? NSNumber)?.uint64Value ?? 0
        if size > Self.maxBuildPDFBytes {
            return PDFSnapshot(keptOnDisk: true, identity: identity)
        }
        let data = try Data(contentsOf: url)
        if data.count > Self.maxBuildPDFBytes {
            return PDFSnapshot(keptOnDisk: true, identity: identity)
        }
        return PDFSnapshot(bytes: data, identity: identity)
    }

    private static let pdfHeader = Data("%PDF".utf8)

    private func hasPDFHeader(_ snapshot: PDFSnapshot, at url: URL) -> Bool {
        if let bytes = snapshot.bytes {
            return bytes.starts(with: Self.pdfHeader)
        }
        guard snapshot.keptOnDisk,
              let handle = try? FileHandle(forReadingFrom: url),
              let header = try? handle.read(upToCount: Self.pdfHeader.count) else {
            return false
        }
        try? handle.close()
        return header == Self.pdfHeader
    }

    private static let pdfEOF = Data("%%EOF".utf8)

    private func fileIsCompletePDF(_ url: URL) -> Bool {
        guard let handle = try? FileHandle(forReadingFrom: url) else { return false }
        defer { try? handle.close() }
        guard let header = try? handle.read(upToCount: Self.pdfHeader.count),
              header == Self.pdfHeader else {
            return false
        }
        guard let endOffset = try? handle.seekToEnd(), endOffset > UInt64(Self.pdfHeader.count) else {
            return false
        }
        let tailStart = endOffset > 1024 ? endOffset - 1024 : 0
        try? handle.seek(toOffset: tailStart)
        guard let tail = try? handle.readToEnd() else { return false }
        return tail.range(of: Self.pdfEOF) != nil
    }

    /// Snapshot of a SyncTeX companion file (`.synctex.gz` / `.synctex`) taken
    /// before a build so a failed or cancelled build restores it alongside the
    /// PDF (R6M-68).
    private struct CompanionSnapshot: Sendable {
        let url: URL
        var bytes: Data? = nil
        /// A file over the cap: a copy beside it, as for the PDF, and its
        /// stamp, which tells whether the build wrote it (R11M-38).
        var kept: (copy: URL, stamp: FileStamp)? = nil
        /// Nothing was there. A file that could not be read is left alone.
        var wasAbsent = false
    }

    private func snapshotSyncTeXCompanions(for outputURL: URL) -> [CompanionSnapshot] {
        let base = outputURL.deletingPathExtension()
        return ["synctex.gz", "synctex"].map { ext in
            let url = base.appendingPathExtension(ext)
            removeAbandonedKeptPDFBackups(url)
            if let read = FileStamp.readRegularFile(url), read.data.count <= Self.maxBuildPDFBytes {
                return CompanionSnapshot(url: url, bytes: read.data)
            }
            let found: FileStamp?
            do { found = try FileStamp.of(url) } catch { return CompanionSnapshot(url: url) }
            guard let stamp = found else { return CompanionSnapshot(url: url, wasAbsent: true) }
            let copy = Self.keptPDFBackup(url)
            unlink(copy.path)
            guard stamp.isRegularFile, (try? fileManager.copyItem(at: url, to: copy)) != nil else { return CompanionSnapshot(url: url) }
            return CompanionSnapshot(url: url, kept: (copy, stamp))
        }
    }

    private func restoreSyncTeXCompanions(_ snapshots: [CompanionSnapshot]) {
        for snapshot in snapshots {
            if let bytes = snapshot.bytes {
                if let current = FileStamp.readRegularFile(snapshot.url), current.data == bytes {
                    continue
                }
                if (try? bytes.write(to: snapshot.url, options: .atomic)) == nil {
                    _ = unlink(snapshot.url.path)
                }
            } else if let kept = snapshot.kept {
                if (try? FileStamp.of(snapshot.url)) != kept.stamp, rename(kept.copy.path, snapshot.url.path) != 0 {
                    _ = unlink(snapshot.url.path)
                }
            } else if snapshot.wasAbsent, let current = try? FileStamp.of(snapshot.url), current.isRegularFile {
                _ = unlink(snapshot.url.path)
            }
        }
    }

    /// A backup this orchestrator kept is a restore that never finished: the
    /// next build moves it back first, and fails while it cannot. If the user
    /// repaired or replaced the target since the failed restore (R6BM-05), the
    /// backup moves beside it instead of overwriting the repair.
    private func finishKeptPDFRestore(_ url: URL) throws {
        guard let failedStamp = unfinishedRestores[url] else { return }
        let backup = Self.keptPDFBackup(url)
        guard fileManager.fileExists(atPath: backup.path) else {
            unfinishedRestores.removeValue(forKey: url)
            return
        }
        let currentStamp = try stamp(url)
        if currentStamp == failedStamp {
            if rename(backup.path, url.path) != 0, fileManager.fileExists(atPath: backup.path) {
                throw BuildOrchestratorError.artifactRestorationFailed
            }
        } else {
            guard let copy = nextKeptBesideURL(for: url) else {
                throw BuildOrchestratorError.artifactRestorationFailed
            }
            do {
                try fileManager.moveItem(at: backup, to: copy)
            } catch {
                throw BuildOrchestratorError.artifactRestorationFailed
            }
        }
        unfinishedRestores.removeValue(forKey: url)
    }

    private func nextKeptBesideURL(for url: URL) -> URL? {
        let stem = url.deletingPathExtension().lastPathComponent
        let ext = url.pathExtension.isEmpty ? "" : "." + url.pathExtension
        let directory = url.deletingLastPathComponent()
        return (1...99).lazy
            .map { directory.appendingPathComponent("\(stem) (before failed build\($0 == 1 ? "" : " \($0)"))\(ext)") }
            .first { !self.fileManager.fileExists(atPath: $0.path) }
    }

    /// A build that died with its process left its backup behind: remove the
    /// ones whose process is gone. A live process's backup is a build in progress.
    private func removeAbandonedKeptPDFBackups(_ url: URL) {
        let directory = url.deletingLastPathComponent()
        // Only this machine's backups: on a shared or synced folder another
        // machine's build may be using its own, and its pid means nothing here.
        // shortcut: one pid space per machine name, so a backup written from another
        // pid namespace here looks abandoned; add a namespace tag if both build one project.
        let prefix = Self.keptPDFBackupPrefix(url)
        for name in (try? fileManager.contentsOfDirectory(atPath: directory.path)) ?? [] where name.hasPrefix(prefix) {
            guard let pid = pid_t(name.dropFirst(prefix.count)), pid > 0,
                  pid != ProcessInfo.processInfo.processIdentifier,
                  kill(pid, 0) == -1, errno == ESRCH
            else { continue }
            unlink(directory.appendingPathComponent(name).path)
        }
    }

    /// Where this process keeps its copy of a PDF over the cap during a build:
    /// named for the PDF, the machine and the process that wrote it.
    public static func keptPDFBackup(_ url: URL) -> URL {
        url.deletingLastPathComponent().appendingPathComponent(
            keptPDFBackupPrefix(url) + "\(ProcessInfo.processInfo.processIdentifier)"
        )
    }

    /// The PDF's name enters as a fixed-length hash (FNV-1a, the same in
    /// every process), so a backup of a PDF with a 255-byte name still fits
    /// the file system's name limit.
    private static func keptPDFBackupPrefix(_ url: URL) -> String {
        var hash: UInt64 = 0xcbf2_9ce4_8422_2325
        for byte in url.lastPathComponent.utf8 { hash = (hash ^ UInt64(byte)) &* 0x100_0000_01b3 }
        return ".pitex-restore-\(String(hash, radix: 16))-\(backupHost)-"
    }

    private func preserveKeptPDF(_ url: URL, _ snapshot: inout PDFSnapshot) throws {
        guard snapshot.keptOnDisk else { return }
        let backup = Self.keptPDFBackup(url)
        unlink(backup.path)
        do {
            try fileManager.copyItem(at: url, to: backup)
        } catch {
            unlink(backup.path)
            throw error
        }
        snapshot.backup = backup
    }

    /// What a failed or cancelled build leaves at its output (MAC-01, MAC-04,
    /// MAC-22). The build owns the file it found and what `ownership` adds.
    /// A folder, a link or a file another program saved over the output
    /// while the build ran is left as found and never deleted; the PDF from
    /// before the build is kept beside it.
    private func rollBack(
        _ previous: inout PDFSnapshot,
        syncTeX: [CompanionSnapshot],
        at url: URL,
        ownership: OutputOwnership
    ) throws -> BuildArtifactDisposition {
        func disposition(_ discarded: Bool) -> BuildArtifactDisposition {
            previous.exists || lastSuccessfulPDFPath == url
                ? .preservedLastSuccessfulPDF(partialOutputWasDiscarded: discarded)
                : .noPDF(partialOutputWasDiscarded: discarded)
        }
        guard let current = try stamp(url) else {
            if previous.exists { try putBack(&previous, at: url) }
            restoreSyncTeXCompanions(syncTeX)
            return disposition(previous.exists)
        }
        let currentIsPDF = current.isRegularFile && fileIsCompletePDF(url)
        guard current.isRegularFile,
              ownership.owns(current.identity, found: previous.identity, currentIsPDF: currentIsPDF) else {
            throw keepBeside(&previous, replacedAt: url)
        }
        if unchanged(previous, at: url) {
            restoreSyncTeXCompanions(syncTeX)
            return disposition(false)
        }
        try putBack(&previous, at: url)
        restoreSyncTeXCompanions(syncTeX)
        return disposition(true)
    }

    /// Puts the PDF from before the build back over the build's own file.
    /// shortcut: the identity check just before is not atomic with the
    /// rename; a save that lands in between is replaced. Use RENAME_SWAP
    /// (renamex_np) and check what was swapped out if that ever matters.
    private func putBack(_ previous: inout PDFSnapshot, at url: URL) throws {
        let failed: Bool
        if previous.keptOnDisk {
            failed = previous.backup.map { rename($0.path, url.path) != 0 } ?? true
            if !failed { previous.backup = nil }
        } else if let bytes = previous.bytes {
            failed = (try? bytes.write(to: url, options: .atomic)) == nil
        } else {
            // unlink never removes a folder that appeared meanwhile.
            failed = unlink(url.path) != 0 && errno != ENOENT
        }
        if failed { throw BuildOrchestratorError.artifactRestorationFailed }
    }

    /// The conflict: the output now holds something this build did not
    /// write. The PDF from before the build moves to a new name beside it.
    private func keepBeside(_ previous: inout PDFSnapshot, replacedAt url: URL) -> BuildOrchestratorError {
        guard previous.exists else { return .outputReplacedDuringBuild(path: url.lastPathComponent, keptAs: nil) }
        guard let copy = nextKeptBesideURL(for: url) else {
            return .artifactRestorationFailed
        }
        do {
            if let backup = previous.backup {
                try fileManager.moveItem(at: backup, to: copy)
            } else if let bytes = previous.bytes {
                try bytes.write(to: copy, options: .withoutOverwriting)
            }
        } catch {
            // shortcut: the hidden backup stays only until the next build of
            // this output; a move inside one folder failing is not expected.
            previous.backup = nil
            return .artifactRestorationFailed
        }
        previous.backup = nil
        return .outputReplacedDuringBuild(path: url.lastPathComponent, keptAs: copy.lastPathComponent)
    }

    /// Whether the output still holds the bytes the build found. A PDF over
    /// the cap is compared with its backup in bounded chunks, since size and
    /// date survive an in-place rewrite (MAC-22).
    private func unchanged(_ previous: PDFSnapshot, at url: URL) -> Bool {
        if let bytes = previous.bytes {
            return (try? readBuildPDF(url))?.bytes == bytes
        }
        guard let backup = previous.backup,
              let original = try? FileHandle(forReadingFrom: backup),
              let current = try? FileHandle(forReadingFrom: url) else { return false }
        defer { try? original.close(); try? current.close() }
        while true {
            guard let left = try? original.read(upToCount: 1 << 20) ?? Data(),
                  let right = try? current.read(upToCount: 1 << 20) ?? Data(),
                  left == right else { return false }
            if left.isEmpty { return true }
        }
    }

    private func restoreForBuild(
        id: BuildID,
        previous: inout PDFSnapshot,
        syncTeX: [CompanionSnapshot],
        outputURL: URL,
        ownership: OutputOwnership,
        eventHandler: EventHandler
    ) async throws -> BuildArtifactDisposition {
        do {
            return try rollBack(&previous, syncTeX: syncTeX, at: outputURL, ownership: ownership)
        } catch {
            // The restore failed: the backup may be the only copy left, so it stays.
            if previous.backup != nil { unfinishedRestores[outputURL] = try? FileStamp.of(outputURL) }
            previous.backup = nil
            let discarded = (error as? BuildOrchestratorError) == .artifactRestorationFailed
            let lifecycle = BuildLifecycle.failed(
                exitCode: nil,
                finishedAtMilliseconds: nowMilliseconds()
            )
            _ = await finish(
                id: id,
                lifecycle: lifecycle,
                disposition: previous.exists
                    ? .preservedLastSuccessfulPDF(partialOutputWasDiscarded: discarded)
                    : .noPDF(partialOutputWasDiscarded: discarded),
                eventHandler: eventHandler
            )
            throw error
        }
    }

    private func failureExitCode(_ error: BuildOrchestratorError?) -> Int32? {
        if case let .processFailed(_, exitCode) = error { return exitCode }
        return nil
    }

    private func nowMilliseconds() -> UInt64 {
        let milliseconds = Date().timeIntervalSince1970 * 1_000
        return milliseconds > 0 ? UInt64(milliseconds) : 0
    }

    private enum OutputEvidence: Equatable, Sendable {
        case written
        case checked(URL)
        case unscoped
        case unscopedWritten
    }

    private struct ActiveBuild: Sendable {
        let id: BuildID
        var lifecycle: BuildLifecycle
        var cancellationRequested: Bool
        var parser: BuildLogParser
        var issues: [BuildIssueRecord]
        /// Every record of an issue, by sequence: it stays while one of them holds.
        var issueKeys: [IssueKey: Set<UInt64>]
        let eventHandler: EventHandler
        let outputPDFName: String
        var logUTF8Carry: [BuildLogChannel: Data] = [:]
        var provenanceBuffers: [BuildLogChannel: Data] = [:]
        var currentStageIsLatexmk = false
        var latexmkMovedOutput = false
        var loggedOutputWritten = false
        /// Where the running stage's log names relative paths from.
        var logDirectory: LogDirectory
        /// TeX said it wrote no pages.
        var noPages = false
        /// A TeX run ended at a fatal error: a PDF this build did not touch may be the one it was to make.
        var lostPDF = false
        /// A no-work message identifies the source, the following targets line its PDF.
        var pendingCheck: OutputEvidence?
        var reportedOutputs: [(url: URL, evidence: OutputEvidence)] = []
        /// The documents latexmk finished, and the logs shown since the last one.
        var latexmkRuns: [LatexmkRun] = []
        var shownLogs: Set<String> = []
    }

    private struct IssueKey: Hashable, Sendable {
        let severity: BuildIssueSeverity
        let message: String
        let file: String?
        let line: Int?
        let column: Int?

        init(_ record: BuildIssueRecord) {
            severity = record.severity
            message = record.message
            file = record.file
            line = record.line
            column = record.column
        }
    }
}

/// A document latexmk finished: it prints `All targets (main.pdf) are
/// up-to-date` after it built one, and after it found nothing to do.
struct LatexmkRun: Sendable {
    let directory: URL
    let pdfPath: String
    /// Where XeLaTeX's `.xdv` is, which is with the logs.
    let auxiliaryDirectory: String?
    /// The names of the logs whose tools ran in this build.
    let shownLogs: Set<String>

    /// TeX toolchain executables that cannot change the parent shell's cwd.
    private static let fixedWorkingDirectoryTools: Set<String> = [
        "latexmk",
        "pdflatex", "xelatex", "lualatex", "latex",
        "pdftex", "xetex", "luatex", "tex",
        "platex", "uplatex", "ptex", "uptex", "dvilualatex", "tectonic",
        "bibtex", "bibtex8", "bibtexu", "pbibtex", "upbibtex", "biber",
        "makeindex", "mendex", "upmendex", "xindex",
        "makeglossaries", "makeglossaries-lite",
        "dvips", "dvipdfmx", "ps2pdf",
    ]

    private enum CommandSeparator { case and, semicolon }

    /// Tokenizes a single-line simple command chain separated only by `&&` or `;`,
    /// supporting POSIX single- and double-quoted words while rejecting shell
    /// metacharacters outside single quotes and `$`/backtick/backslash inside
    /// double quotes. Returns `nil` for arbitrary shell code.
    private static func tokenizeSimpleChain(_ command: String) -> [(words: [String], separatorAfter: CommandSeparator?)]? {
        var result: [(words: [String], separatorAfter: CommandSeparator?)] = []
        var i = command.startIndex
        let end = command.endIndex

        func skipHorizontalSpace() {
            while i < end, command[i] == " " || command[i] == "\t" {
                i = command.index(after: i)
            }
        }

        func isSafeUnquoted(_ ch: Character) -> Bool {
            guard ch.unicodeScalars.count == 1, let scalar = ch.unicodeScalars.first else {
                // Non-ASCII combining sequence (e.g. NFD filename): safe unquoted
                // as long as no scalar is ASCII control/whitespace/metacharacter.
                return !ch.unicodeScalars.isEmpty && ch.unicodeScalars.allSatisfy {
                    $0.value >= 0x80
                        && !CharacterSet.whitespacesAndNewlines.contains($0)
                        && !CharacterSet.controlCharacters.contains($0)
                }
            }
            let v = scalar.value
            if v < 0x80 {
                return (0x30...0x39).contains(v) // 0-9
                    || (0x41...0x5A).contains(v) // A-Z
                    || (0x61...0x7A).contains(v) // a-z
                    || v == 0x5F // _
                    || v == 0x2E // .
                    || v == 0x2F // /
                    || v == 0x3D // =
                    || v == 0x2B // +
                    || v == 0x2D // -
                    || v == 0x3A // :
                    || v == 0x2C // ,
                    || v == 0x40 // @
            }
            return !CharacterSet.whitespacesAndNewlines.contains(scalar)
                && !CharacterSet.controlCharacters.contains(scalar)
        }

        while true {
            skipHorizontalSpace()
            if i == end { break }
            var words: [String] = []
            var separator: CommandSeparator?
            while i < end {
                skipHorizontalSpace()
                if i == end { break }
                let ch = command[i]
                if ch == ";" {
                    let next = command.index(after: i)
                    if next < end, command[next] == ";" { return nil }
                    separator = .semicolon
                    i = next
                    break
                }
                if ch == "&" {
                    let next = command.index(after: i)
                    guard next < end, command[next] == "&" else { return nil }
                    let after = command.index(after: next)
                    if after < end, command[after] == "&" { return nil }
                    separator = .and
                    i = after
                    break
                }
                var word = ""
                var hadPiece = false
                while i < end {
                    let c = command[i]
                    if c == " " || c == "\t" || c == ";" || c == "&" { break }
                    if c == "'" {
                        i = command.index(after: i)
                        while i < end, command[i] != "'" {
                            if command[i].unicodeScalars.contains(where: { $0.value == 0 || $0 == "\n" || $0 == "\r" }) {
                                return nil
                            }
                            word.append(command[i])
                            i = command.index(after: i)
                        }
                        guard i < end else { return nil }
                        i = command.index(after: i)
                        hadPiece = true
                    } else if c == "\"" {
                        i = command.index(after: i)
                        while i < end, command[i] != "\"" {
                            let inner = command[i]
                            if inner == "$" || inner == "`" || inner == "\\"
                                || inner.unicodeScalars.contains(where: { $0.value == 0 || $0 == "\n" || $0 == "\r" }) {
                                return nil
                            }
                            word.append(inner)
                            i = command.index(after: i)
                        }
                        guard i < end else { return nil }
                        i = command.index(after: i)
                        hadPiece = true
                    } else if c == "\\" {
                        // Allow POSIX `\'` (from BuildCommandPlaceholders) and `\ ` outside quotes.
                        let next = command.index(after: i)
                        guard next < end, command[next] == "'" || command[next] == " " else { return nil }
                        word.append(command[next])
                        i = command.index(after: next)
                        hadPiece = true
                    } else if isSafeUnquoted(c) {
                        word.append(c)
                        i = command.index(after: i)
                        hadPiece = true
                    } else {
                        return nil
                    }
                }
                guard hadPiece else { return nil }
                words.append(word)
            }
            guard !words.isEmpty else { return nil }
            result.append((words, separator))
            if separator == nil { break }
        }
        guard !result.isEmpty, result.last?.separatorAfter == nil else { return nil }
        return result
    }

    private static func knownFixedTool(for words: [String]) -> String? {
        guard let first = words.first, !first.isEmpty, !first.hasPrefix("-"), !first.contains("=") else { return nil }
        if first.contains("/"), !first.hasPrefix("/") { return nil }
        let tool = (first as NSString).lastPathComponent
        guard fixedWorkingDirectoryTools.contains(tool) else { return nil }
        if tool == "latexmk", words.dropFirst().contains(where: { $0 == "-e" || $0.hasPrefix("-e=") }) {
            return nil
        }
        return tool
    }

    /// A simple invocation or `&&`/`;` chain of TeX/BibTeX/Biber/makeindex/latexmk
    /// commands (or a single `cd <dir> && latexmk ...`) has a known working
    /// directory. Do not guess the cwd of arbitrary shell code.
    static func workingDirectory(of command: String, from launch: URL) -> URL? {
        guard let commands = tokenizeSimpleChain(command) else { return nil }
        if commands.count == 2,
           commands[0].separatorAfter == .and,
           commands[0].words.count == 2,
           commands[0].words[0] == "cd",
           knownFixedTool(for: commands[1].words) == "latexmk" {
            let path = commands[0].words[1]
            guard !path.isEmpty, !path.hasPrefix("-") else { return nil }
            return (path.hasPrefix("/") ? URL(fileURLWithPath: path, isDirectory: true)
                    : launch.appendingPathComponent(path, isDirectory: true)).standardizedFileURL
        }
        guard commands.allSatisfy({ knownFixedTool(for: $0.words) != nil }) else { return nil }
        return launch
    }

    /// The logs of the tools latexmk did not run, as its database names them.
    /// None when the database is one of other sources: a leftover beside the
    /// PDF, or a copy the SSH device did not refresh.
    func logsOfSkippedTools(auxiliaryDirectory configured: String?) -> [URL] {
        let pdf = pdfPath as NSString
        let name = ((pdf.lastPathComponent as NSString).deletingPathExtension as NSString).appendingPathExtension("fdb_latexmk") ?? ""
        func url(_ path: String) -> URL {
            path.hasPrefix("/") ? URL(fileURLWithPath: path) : directory.appendingPathComponent(path)
        }
        let folder = auxiliaryDirectory ?? configured ?? pdf.deletingLastPathComponent
        guard let database = try? String(contentsOf: url((folder as NSString).appendingPathComponent(name)), encoding: .utf8) else { return [] }
        var logs: [URL] = []
        for line in database.split(whereSeparator: \.isNewline) where line.hasPrefix("  \"") {
            // `  "ch/a.tex" <time> <size> <md5> "<rule that makes it>"`, or `  "main.log"` alone for a file a rule made.
            let parts = line.split(separator: "\"", omittingEmptySubsequences: false)
            guard parts.count >= 3 else { continue }
            let path = String(parts[1])
            if parts.count == 3 {
                if path.hasSuffix(".log") || path.hasSuffix(".blg"), !shownLogs.contains((path as NSString).lastPathComponent) { logs.append(url(path)) }
            } else if parts[3].isEmpty, !path.hasPrefix("/"),
                      let size = parts[2].split(separator: " ").dropFirst().first.flatMap({ Int64($0) }),
                      let stamp = FileStamp.regularFile(url(path)), stamp.size != size {
                return []
            }
        }
        // BibTeX and biber ran before the last LaTeX run.
        return logs.filter { $0.pathExtension == "blg" } + logs.filter { $0.pathExtension == "log" }
    }

    /// The folder `command`, a latexmk settings file in `directories` or one of
    /// the user's own keeps the auxiliary files in; nil when none sets one.
    static func auxiliaryDirectory(command: String? = nil, settingsIn directories: [URL?]) -> String? {
        if let command, let option = command.range(of: #"-aux-?dir(ectory)?=("[^"]*"|'[^']*'|\S+)"#, options: .regularExpression) {
            return command[option].drop { $0 != "=" }.dropFirst().trimmingCharacters(in: CharacterSet(charactersIn: "\"'"))
        }
        let environment = ProcessInfo.processInfo.environment
        let home = URL(fileURLWithPath: environment["HOME"] ?? NSHomeDirectory(), isDirectory: true)
        let config = environment["XDG_CONFIG_HOME"].map { URL(fileURLWithPath: $0, isDirectory: true) } ?? home.appendingPathComponent(".config")
        for directory in directories.compactMap({ $0 }) + [home, config.appendingPathComponent("latexmk")] {
            for name in [".latexmkrc", "latexmkrc"] {
                guard let text = try? String(contentsOf: directory.appendingPathComponent(name), encoding: .utf8) else { continue }
                for line in text.split(whereSeparator: \.isNewline) {
                    let code = line.split(separator: "#", maxSplits: 1, omittingEmptySubsequences: false).first ?? ""
                    guard let setting = code.range(of: "$aux_dir") else { continue }
                    return code[setting.upperBound...].prefix { $0 != ";" }.trimmingCharacters(in: CharacterSet(charactersIn: " \t='\""))
                }
            }
        }
        return nil
    }
}

/// Which file at the output after a failed build is the build's own,
/// besides the one it found.
private struct OutputOwnership {
    enum Mode {
        /// Local builds own the inode they found, a new inode proven moved by
        /// latexmk (R6M-17), or (when no PDF existed before) proven run output
        /// or non-PDF partial bytes — never an unclaimed valid PDF (R6BM-03,
        /// R6BM-04).
        case foundFile
        /// What the executor renamed into place (remote fetch), and nothing else.
        case placed(Set<FileIdentity>)
    }

    var mode: Mode
    var latexmkMovedOutput = false
    var loggedOutputWritten = false

    static var foundFile: Self { Self(mode: .foundFile) }

    var isPlaced: Bool {
        if case .placed = mode { return true }
        return false
    }

    mutating func add(_ placed: Set<FileIdentity>?) {
        guard let placed else { return }
        if case let .placed(earlier) = mode {
            mode = .placed(earlier.union(placed))
        } else {
            mode = .placed(placed)
        }
    }

    mutating func noteLatexmkMovedOutput() {
        latexmkMovedOutput = true
        loggedOutputWritten = true
    }

    mutating func noteLoggedOutputWritten() {
        loggedOutputWritten = true
    }

    func owns(_ current: FileIdentity, found: FileIdentity?, currentIsPDF: Bool) -> Bool {
        if current == found { return true }
        switch mode {
        case .foundFile:
            if latexmkMovedOutput { return true }
            if found == nil { return loggedOutputWritten || !currentIsPDF }
            return false
        case let .placed(placed):
            return placed.contains(current)
        }
    }
}
