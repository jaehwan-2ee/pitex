import AppPorts
import BuildCore
import DocumentSessionCore
import Foundation

#if canImport(FoundationModels)
import FoundationModels
#endif

enum AppleFMRuntime {
    static func availability() -> AppleFMAvailability {
        #if canImport(FoundationModels)
        if #available(macOS 26.0, *) {
            return AppleFMFoundationProbe.availability()
        }
        #endif
        return .unavailable(.unsupportedSystem)
    }
}

/// Event vocabulary matches `PitexAgent/bridge`, adapted from T3 Code v0.1.4 (MIT).
final class AppleFMSession: AgentSession, @unchecked Sendable {
    let events: AsyncStream<PiRPCEvent>
    private let continuation: AsyncStream<PiRPCEvent>.Continuation
    private let root: URL
    private let contextTokens: Int
    private let instructions: String
    private let lock = NSLock()
    private var alive = true
    private var generation = 0
    private var turnToken = 0
    private var turn: Task<Void, Never>?
    private var cursor = AppleFMStreamCursor()
    /// What "Always allow" covers in this chat (`AppleFMTools.grantKey`).
    private var granted: Set<String> = []
    private var waiters: [String: CheckedContinuation<AppleFMApprovalDecision, Never>] = [:]
    private var command: Task<BuildCore.ProcessResult, Error>?
    private var estimatedTokens = 0
    private var latestSnapshotBytes = 0
    private let models = AppleFMModelStore()

    init(workingDirectory: URL, contextTokens: Int, instructions: String) {
        self.root = workingDirectory
        self.contextTokens = contextTokens
        self.instructions = instructions
        var captured: AsyncStream<PiRPCEvent>.Continuation!
        events = AsyncStream { captured = $0 }
        continuation = captured
    }

    var isRunning: Bool {
        lock.lock()
        defer { lock.unlock() }
        return alive
    }

    func send(_ command: PiRPCCommand, id: String?) throws {
        guard isRunning else { throw PiAgentProcessError.notRunning }
        switch command {
        case let .prompt(message, images, _):
            beginPrompt(message, images: images, id: id)
        case .abort:
            cancelTurn()
            emit(AppleFMEvents.response(command: "abort", id: id, success: true))
        case let .approvalResponse(approvalID, answer):
            resume(id: approvalID, decision: AppleFMApprovalDecision(wire: answer.decision))
            emit(AppleFMEvents.response(command: "approval_response", id: id, success: true))
        case .getState:
            emit(AppleFMEvents.state(contextTokens: contextTokens, id: id))
        case .getAvailableModels:
            emit(AppleFMEvents.models(contextTokens: contextTokens, id: id))
        case .getAvailableThinkingLevels:
            emit(AppleFMEvents.thinkingLevels(id: id))
        case .getSessionStats:
            emit(AppleFMEvents.sessionStats(totalTokens: tokenEstimate(), contextTokens: contextTokens, id: id))
        case .getCommands:
            emit(AppleFMEvents.commands(id: id))
        case let .setModel(provider, modelID):
            emit(AppleFMEvents.setModel(provider: provider, modelID: modelID, contextTokens: contextTokens, id: id))
        case let .setThinkingLevel(level):
            emit(AppleFMEvents.setThinkingLevel(level, id: id))
        case .setMode:
            // Apple FM reports no modes, so its picker never shows.
            emit(AppleFMEvents.response(command: "set_mode", id: id, success: false))
        case .newSession:
            cancelTurn()
            forgetGrants()
            resetUsage()
            models.reset()
            emit(AppleFMEvents.response(command: "new_session", id: id, success: true))
        case .switchSession:
            emit(AppleFMEvents.response(
                command: "switch_session",
                id: id,
                success: true,
                data: .object(["cancelled": .bool(true)])
            ))
        case .getMessages:
            emit(AppleFMEvents.response(
                command: "get_messages",
                id: id,
                success: true,
                data: .object(["messages": .array([])])
            ))
        case .refreshSessions:
            // Apple FM keeps no sessions of its own to import.
            emit(AppleFMEvents.response(command: "refresh_sessions", id: id, success: true))
        case .forkSession:
            // No fork capability: the panel forks by quoting the chat into a new one.
            emit(AppleFMEvents.response(command: "fork_session", id: id, success: false, error: "Apple Foundation Models cannot fork chats."))
        case .compact:
            // The panel offers /compact for pi only.
            emit(AppleFMEvents.response(command: "compact", id: id, success: false, error: "Apple Foundation Models cannot compact chats."))
        case .rewind:
            // No rewind capability, so the panel never offers it.
            emit(AppleFMEvents.response(command: "rewind", id: id, success: false, error: "Apple Foundation Models cannot rewind chats."))
        case .steer, .extensionUICancelled:
            emit(AppleFMEvents.response(command: "extension_ui_response", id: id, success: true))
        }
    }

    func terminate() {
        lock.lock()
        alive = false
        lock.unlock()
        cancelTurn()
        continuation.finish()
    }

    private func beginPrompt(_ message: String, images: [AgentImage], id: String?) {
        if turnIsActive() {
            emit(AppleFMEvents.response(
                command: "prompt",
                id: id,
                success: false,
                error: "Apple Foundation Models are still replying. Wait for this reply to finish, then send the next prompt."
            ))
            return
        }
        switch AppleFMPromptBudget.fit(message, images: images, contextTokens: contextTokens) {
        case .rejected(let error):
            emit(AppleFMEvents.response(command: "prompt", id: id, success: false, error: error))
        case .ready(let text):
            emit(AppleFMEvents.response(command: "prompt", id: id, success: true))
            startTurn(text)
        case .trimmed(let text):
            emit(AppleFMEvents.response(command: "prompt", id: id, success: true))
            emit(AppleFMEvents.notify(AppleFMPromptBudget.trimmedNotice))
            startTurn(text)
        }
    }

    private func startTurn(_ text: String) {
        lock.lock()
        generation += 1
        let token = generation
        let previous = turn
        turnToken = token
        turn = Task { [weak self] in
            await previous?.value
            await self?.runTurn(text, token: token)
        }
        lock.unlock()
    }

    private func runTurn(_ text: String, token: Int) async {
        defer { clearTurn(token) }
        guard owns(token) else { return }
        #if canImport(FoundationModels)
        if #available(macOS 26.0, *) {
            await AppleFMGeneration.run(
                text: text,
                instructions: instructions,
                root: root,
                store: models,
                host: self,
                token: token
            )
            return
        }
        #endif
        closeTurn(
            stopReason: "error",
            errorMessage: AppleFMUnavailableReason.unsupportedSystem.message,
            token: token
        )
    }

    fileprivate func emit(eventsFrom produced: [AppleFMJSON]) {
        for event in produced {
            emit(event)
        }
    }

    fileprivate func emit(_ json: AppleFMJSON) {
        guard let event = AppleFMPayload.event(json) else { return }
        continuation.yield(event)
    }

    fileprivate func currentGeneration() -> Int {
        lock.lock()
        defer { lock.unlock() }
        return generation
    }

    fileprivate func emitDuringTurn(_ json: AppleFMJSON, token: Int) {
        guard owns(token) else { return }
        emit(json)
    }

    fileprivate func consume(snapshot: String, token: Int) {
        lock.lock()
        let produced: [AppleFMJSON]?
        if generation == token {
            latestSnapshotBytes = snapshot.utf8.count
            produced = cursor.consume(snapshot: snapshot)
        } else {
            produced = nil
        }
        lock.unlock()
        if let produced { emit(eventsFrom: produced) }
    }

    fileprivate func closeTurn(stopReason: String, errorMessage: String?, token: Int) {
        lock.lock()
        let produced: [AppleFMJSON]?
        if generation == token {
            produced = cursor.close(stopReason: stopReason, errorMessage: errorMessage)
        } else {
            produced = nil
        }
        lock.unlock()
        if let produced { emit(eventsFrom: produced) }
    }

    fileprivate func latestBytes() -> Int {
        lock.lock()
        defer { lock.unlock() }
        return latestSnapshotBytes
    }

    fileprivate func addTokens(_ count: Int) {
        lock.lock()
        estimatedTokens += count
        lock.unlock()
    }

    fileprivate func grants() -> Set<String> {
        lock.lock()
        defer { lock.unlock() }
        return granted
    }

    /// A grant of a turn that New chat ended is not the new chat's.
    fileprivate func grant(_ key: String, token: Int) {
        lock.lock()
        if generation == token { granted.insert(key) }
        lock.unlock()
    }

    private func forgetGrants() {
        lock.lock()
        granted = []
        lock.unlock()
    }

    fileprivate func resetUsage() {
        lock.lock()
        estimatedTokens = 0
        latestSnapshotBytes = 0
        lock.unlock()
    }

    fileprivate func requestApproval(
        id: String,
        kind: String,
        title: String,
        detail: String,
        token: Int
    ) async -> AppleFMApprovalDecision {
        await withTaskCancellationHandler {
            await withCheckedContinuation { continuation in
                lock.lock()
                guard alive, generation == token, !Task.isCancelled else {
                    lock.unlock()
                    continuation.resume(returning: .deny)
                    return
                }
                waiters[id] = continuation
                lock.unlock()
                emitDuringTurn(
                    AppleFMEvents.approval(id: id, kind: kind, title: title, detail: detail),
                    token: token
                )
            }
        } onCancel: {
            self.resume(id: id, decision: .deny)
        }
    }

    func track(command run: Task<BuildCore.ProcessResult, Error>?, token: Int? = nil) {
        lock.lock()
        let cancelled = token.map { generation != $0 || !alive } ?? !alive
        if cancelled {
            command = nil
            lock.unlock()
            run?.cancel()
            return
        }
        command = run
        lock.unlock()
    }

    private func resume(id: String, decision: AppleFMApprovalDecision) {
        lock.lock()
        let waiter = waiters.removeValue(forKey: id)
        lock.unlock()
        waiter?.resume(returning: decision)
    }

    private func cancelTurn() {
        lock.lock()
        generation += 1
        let task = turn
        let pending = waiters
        waiters = [:]
        let process = command
        command = nil
        let produced = cursor.opened
            ? cursor.close(stopReason: "error", errorMessage: "The turn was cancelled.")
            : []
        lock.unlock()
        task?.cancel()
        process?.cancel()
        for waiter in pending.values {
            waiter.resume(returning: .deny)
        }
        emit(eventsFrom: produced)
    }

    private func turnIsActive() -> Bool {
        lock.lock()
        defer { lock.unlock() }
        return turn != nil && generation == turnToken
    }

    private func clearTurn(_ token: Int) {
        lock.lock()
        if turnToken == token {
            turn = nil
            turnToken = 0
        }
        lock.unlock()
    }

    fileprivate func activeTurnToken() -> Int? {
        lock.lock()
        defer { lock.unlock() }
        guard alive, turn != nil, generation == turnToken else { return nil }
        return turnToken
    }

    fileprivate func ownsTurn(_ token: Int) -> Bool {
        owns(token)
    }

    private func owns(_ token: Int) -> Bool {
        lock.lock()
        defer { lock.unlock() }
        return alive && generation == token && turnToken == token
    }

    private func tokenEstimate() -> Int {
        lock.lock()
        defer { lock.unlock() }
        return estimatedTokens
    }
}

/// Holds the framework session behind a box so this type stays available on macOS 15.
final class AppleFMModelStore: @unchecked Sendable {
    private let lock = NSLock()
    private var needsReset = false
    fileprivate var boxed: AnyObject?

    func reset() {
        lock.lock()
        needsReset = true
        lock.unlock()
    }

    fileprivate func consumeReset() -> Bool {
        lock.lock()
        defer { lock.unlock() }
        let value = needsReset
        needsReset = false
        return value
    }
}

enum AppleFMPayload {
    static func event(_ json: AppleFMJSON) -> PiRPCEvent? {
        guard let dictionary = object(json) as? [String: Any] else { return nil }
        return PiRPCEvent(dictionary)
    }

    static func object(_ json: AppleFMJSON) -> Any {
        switch json {
        case .string(let value):
            return value
        case .int(let value):
            return value
        case .double(let value):
            return value
        case .bool(let value):
            return value
        case .object(let fields):
            let result = NSMutableDictionary()
            for (key, value) in fields {
                result[key] = object(value)
            }
            return result
        case .array(let values):
            let result = NSMutableArray()
            for value in values {
                result.add(object(value))
            }
            return result
        }
    }
}

/// The project tools Apple Foundation Models calls once approved: a read
/// that never waits on a pipe, a write against what the model last read
/// there, and a shell command whose run time and output are bounded.
final class AppleFMProjectTools: @unchecked Sendable {
    private enum SeenFile {
        case complete(DiskContentHash)
        case truncated
    }

    static let outputLimit = 4_000
    let root: URL
    private let lock = NSLock()
    /// Path → whether the model read/wrote the full file (with its hash) or only a truncated prefix.
    private var seen: [String: SeenFile] = [:]

    init(root: URL) {
        self.root = root
    }

    private func recordSeen(_ relative: String, _ state: SeenFile) {
        lock.lock()
        seen[relative] = state
        lock.unlock()
    }

    private func seenState(_ relative: String) -> SeenFile? {
        lock.lock()
        defer { lock.unlock() }
        return seen[relative]
    }

    func read(_ path: String) -> (String, Bool) {
        guard let relative = AppleFMPaths.relative(path) else {
            return ("The path must stay inside the project.", true)
        }
        // A pipe or device at the path is refused, never waited on.
        guard let data = try? RegularFile.read(root.appendingPathComponent(relative), maxBytes: WorkspaceModel.maxTextBytes),
              let text = String(data: data, encoding: .utf8) else {
            return ("Could not read \(relative) as UTF-8 text.", true)
        }
        let limit = 8_000
        if text.utf8.count <= limit {
            recordSeen(relative, .complete(.hashing(text)))
            return (text, false)
        }
        recordSeen(relative, .truncated)
        let prefix = AppleFMTools.utf8Prefix(text, maxBytes: limit)
        return (prefix + "\n…(truncated)", false)
    }

    /// Replaces the file only while it still holds what the model last read
    /// in full there (or, for one it never read, while there is none), so an
    /// edit made meanwhile or a truncated read can never silently drop data.
    func write(_ path: String, contents: String, isCancelled: () -> Bool = { false }) -> (String, Bool) {
        guard let relative = AppleFMPaths.relative(path) else {
            return ("The path must stay inside the project.", true)
        }
        if contents.utf8.count > 256_000 {
            return ("The file is larger than Apple Foundation Models will write in one call.", true)
        }
        let expectedBaseline: DiskContentHash?
        switch seenState(relative) {
        case .truncated:
            return ("\(relative) was truncated when read; whole-file writes are disabled to avoid losing the rest of the file.", true)
        case .complete(let hash):
            expectedBaseline = hash
        case nil:
            expectedBaseline = nil
        }
        if isCancelled() {
            return ("The turn was cancelled.", true)
        }
        let url = root.appendingPathComponent(relative)
        try? FileManager.default.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
        if isCancelled() {
            return ("The turn was cancelled.", true)
        }
        switch FoundationAtomicDocumentStore().save(text: contents, to: url, expectedBaselineHash: expectedBaseline, inside: root) {
        case .saved?:
            recordSeen(relative, .complete(.hashing(contents)))
            return ("Wrote \(relative).", false)
        case .staleBaseline?:
            return ("\(relative) changed since it was last read, or was never read. Read it again before writing.", true)
        case .permissionFailure?, .interruptedWrite?, nil:
            return ("Could not write \(relative).", true)
        }
    }

    /// Runs `line` with zsh in the project for up to 30 seconds and returns
    /// the first `outputLimit` bytes it printed. `track` holds the run while
    /// it lasts, so aborting the turn cancels it.
    func command(_ line: String, track: @Sendable (Task<BuildCore.ProcessResult, Error>?) -> Void) async -> (String, Bool) {
        let trimmed = line.trimmingCharacters(in: .whitespacesAndNewlines)
        if trimmed.isEmpty { return ("The command was empty.", true) }
        let output = OutputPrefix()
        let root = self.root
        let run = Task {
            try await ProcessRunner().run(
                DirectCommandPlan(executable: "/bin/zsh", arguments: ["-c", trimmed]),
                projectRoot: root, timeout: .seconds(30), outputHandler: { await output.append($0.bytes) }
            )
        }
        track(run)
        defer { track(nil) }
        let result: BuildCore.ProcessResult
        do {
            result = try await withTaskCancellationHandler { try await run.value } onCancel: { run.cancel() }
        } catch {
            return ("Could not run the command.", true)
        }
        switch result.stopReason {
        case .cancelled: return ("The turn was cancelled.", true)
        case .timedOut: return ("The command ran longer than 30 seconds and was stopped.", true)
        case .completed: break
        }
        let text = String(decoding: await output.data, as: UTF8.self)
        switch result.termination {
        case .exited(code: 0): return (text.isEmpty ? "The command finished." : text, false)
        case let .exited(code): return (text.isEmpty ? "The command exited with status \(code)." : text, true)
        case let .signaled(signal): return (text.isEmpty ? "The command was stopped by signal \(signal)." : text, true)
        }
    }

    /// The first `outputLimit` bytes of stdout and stderr, in the order printed.
    private actor OutputPrefix {
        private(set) var data = Data()
        func append(_ bytes: Data) {
            if data.count < AppleFMProjectTools.outputLimit { data.append(bytes.prefix(AppleFMProjectTools.outputLimit - data.count)) }
        }
    }
}

#if canImport(FoundationModels)
@available(macOS 26.0, *)
enum AppleFMFoundationProbe {
    static func availability() -> AppleFMAvailability {
        let model = SystemLanguageModel.default
        switch model.availability {
        case .available:
            return .available(contextTokens: AppleFMCatalog.defaultContextTokens)
        case .unavailable(.deviceNotEligible):
            return .unavailable(.deviceNotEligible)
        case .unavailable(.appleIntelligenceNotEnabled):
            return .unavailable(.appleIntelligenceNotEnabled)
        case .unavailable(.modelNotReady):
            return .unavailable(.modelNotReady)
        case .unavailable:
            return .unavailable(.unknown)
        }
    }
}

@available(macOS 26.0, *)
enum AppleFMGeneration {
    static func run(
        text: String,
        instructions: String,
        root: URL,
        store: AppleFMModelStore,
        host: AppleFMSession,
        token: Int
    ) async {
        let broker = AppleFMWork(root: root, host: host)
        let box: AppleFMModelBox
        if store.consumeReset() || store.boxed as? AppleFMModelBox == nil {
            box = AppleFMModelBox()
            store.boxed = box
        } else {
            box = store.boxed as! AppleFMModelBox
        }
        if box.session == nil {
            box.session = LanguageModelSession(
                tools: [
                    AppleFMReadTool(broker: broker),
                    AppleFMWriteTool(broker: broker),
                    AppleFMCommandTool(broker: broker),
                ],
                instructions: instructions
            )
        }
        guard let session = box.session else { return }
        do {
            let stream = session.streamResponse(to: Prompt(text))
            for try await partial in stream {
                if Task.isCancelled || !host.ownsTurn(token) { break }
                host.consume(snapshot: partial.content, token: token)
            }
            if Task.isCancelled {
                host.closeTurn(stopReason: "error", errorMessage: "The turn was cancelled.", token: token)
            } else {
                host.addTokens(max((text.utf8.count + host.latestBytes()) / 4, 1))
                host.closeTurn(stopReason: "stop", errorMessage: nil, token: token)
            }
        } catch is CancellationError {
            host.closeTurn(stopReason: "error", errorMessage: "The turn was cancelled.", token: token)
        } catch let error as LanguageModelSession.GenerationError {
            if case .exceededContextWindowSize = error {
                box.session = nil
                store.reset()
                host.resetUsage()
            }
            host.closeTurn(stopReason: "error", errorMessage: error.localizedDescription, token: token)
        } catch {
            host.closeTurn(stopReason: "error", errorMessage: error.localizedDescription, token: token)
        }
    }
}

@available(macOS 26.0, *)
private final class AppleFMModelBox: @unchecked Sendable {
    var session: LanguageModelSession?
}

@available(macOS 26.0, *)
final class AppleFMWork: @unchecked Sendable {
    let root: URL
    private let tools: AppleFMProjectTools
    private weak var host: AppleFMSession?

    init(root: URL, host: AppleFMSession) {
        self.root = root
        tools = AppleFMProjectTools(root: root)
        self.host = host
    }

    func run(name: String, arguments: [String: String]) async -> String {
        guard let host else { return "The assistant session is gone." }
        guard !Task.isCancelled, let token = host.activeTurnToken() else {
            return "The turn was cancelled."
        }
        let callID = UUID().uuidString
        host.emitDuringTurn(AppleFMEvents.toolStart(id: callID, name: name, arguments: arguments), token: token)
        let permission = AppleFMTools.permission(for: name, arguments: arguments, granted: host.grants())
        switch permission {
        case .refuse:
            let text = "That tool is not available in Apple Foundation Models."
            host.emitDuringTurn(AppleFMEvents.toolEnd(id: callID, text: text, isError: true), token: token)
            return text
        case .allow:
            return await perform(name: name, arguments: arguments, callID: callID, host: host, token: token)
        case .ask(let kind, let title):
            let detail = arguments["command"] ?? arguments["path"] ?? ""
            let decision = await host.requestApproval(
                id: callID,
                kind: kind,
                title: title,
                detail: detail,
                token: token
            )
            if Task.isCancelled || decision == .deny || !host.ownsTurn(token) {
                let text = decision == .deny ? "The user denied this action." : "The turn was cancelled."
                host.emitDuringTurn(AppleFMEvents.toolEnd(id: callID, text: text, isError: true), token: token)
                return text
            }
            if decision == .alwaysAllow, let key = AppleFMTools.grantKey(for: name, arguments: arguments) {
                host.grant(key, token: token)
            }
            return await perform(name: name, arguments: arguments, callID: callID, host: host, token: token)
        }
    }

    private func perform(
        name: String,
        arguments: [String: String],
        callID: String,
        host: AppleFMSession,
        token: Int
    ) async -> String {
        guard !Task.isCancelled, host.ownsTurn(token) else {
            let text = "The turn was cancelled."
            host.emitDuringTurn(AppleFMEvents.toolEnd(id: callID, text: text, isError: true), token: token)
            return text
        }
        let outcome: (String, Bool)
        switch name {
        case AppleFMTools.read:
            outcome = tools.read(arguments["path"] ?? "")
        case AppleFMTools.write:
            outcome = tools.write(
                arguments["path"] ?? "",
                contents: arguments["contents"] ?? "",
                isCancelled: { Task.isCancelled || !host.ownsTurn(token) }
            )
        case AppleFMTools.run:
            outcome = await tools.command(arguments["command"] ?? "") { host.track(command: $0, token: token) }
        default:
            outcome = ("That tool is not available in Apple Foundation Models.", true)
        }
        host.emitDuringTurn(AppleFMEvents.toolEnd(id: callID, text: outcome.0, isError: outcome.1), token: token)
        return outcome.0
    }
}

@available(macOS 26.0, *)
struct AppleFMReadTool: Tool {
    let broker: AppleFMWork
    let name = "read_file"
    let description = "Read a UTF-8 text file in the project."

    @Generable
    struct Arguments {
        var path: String
    }

    func call(arguments: Arguments) async throws -> String {
        await broker.run(name: name, arguments: ["path": arguments.path])
    }
}

@available(macOS 26.0, *)
struct AppleFMWriteTool: Tool {
    let broker: AppleFMWork
    let name = "write_file"
    let description = "Replace a UTF-8 text file in the project. Ask before writing."

    @Generable
    struct Arguments {
        var path: String
        var contents: String
    }

    func call(arguments: Arguments) async throws -> String {
        await broker.run(name: name, arguments: ["path": arguments.path, "contents": arguments.contents])
    }
}

@available(macOS 26.0, *)
struct AppleFMCommandTool: Tool {
    let broker: AppleFMWork
    let name = "run_command"
    let description = "Run a shell command in the project directory. Ask before running."

    @Generable
    struct Arguments {
        var command: String
    }

    func call(arguments: Arguments) async throws -> String {
        await broker.run(name: name, arguments: ["command": arguments.command])
    }
}
#endif
