import BuildCore
import Foundation
#if canImport(Darwin)
import Darwin
#elseif canImport(Glibc)
import Glibc
#endif

/// Minimal subprocess plumbing for ssh/tar with stdin — BuildCore's
/// ProcessRunner has no stdin, which uploads and file lists need. Input,
/// stdout and stderr are pumped on separate threads so a large transfer
/// can never deadlock on a full pipe; task cancellation terminates the
/// child. A process that outlives the child and holds its stdout or stderr
/// (ssh's ControlMaster, a backgrounded command) gets `drainLimit` after
/// the child exits; then the readers stop, as they do at once on cancel.
enum ProcessPipe {
    static let drainLimit: DispatchTimeInterval = .seconds(2)

    /// Writing to a pipe whose reader exited raises SIGPIPE, which would
    /// kill the app; ignore it so the write fails with EPIPE instead.
    private static let ignoreSigpipe: Void = { signal(SIGPIPE, SIG_IGN) }()

    private final class Box: @unchecked Sendable {
        let lock = NSLock()
        var output = Data()
        var error = Data()
        var process: Process?
        var cancelled = false
        var timedOut = false
        let readers = ReaderStop()

        func withLock<T>(_ body: (Box) -> T) -> T {
            lock.lock(); defer { lock.unlock() }
            return body(self)
        }
    }

    static func run(
        executable: URL,
        arguments: [String],
        input: Data?,
        inputFile: URL? = nil,
        outputFile: URL?,
        currentDirectory: URL? = nil,
        environment: [String: String] = [:],
        timeout: TimeInterval? = nil
    ) async throws -> SSHCommandResult {
        _ = ignoreSigpipe
        let box = Box()
        return try await withTaskCancellationHandler {
            try await withCheckedThrowingContinuation { (continuation: CheckedContinuation<SSHCommandResult, Error>) in
                DispatchQueue.global(qos: .userInitiated).async {
                    let process = Process()
                    process.executableURL = executable
                    process.arguments = arguments
                    if let currentDirectory { process.currentDirectoryURL = currentDirectory }
                    if !environment.isEmpty {
                        process.environment = ProcessInfo.processInfo.environment.merging(environment) { $1 }
                    }
                    let stdout = Pipe(), stderr = Pipe()
                    var outputHandle: FileHandle?
                    if let outputFile {
                        FileManager.default.createFile(atPath: outputFile.path, contents: nil)
                        guard let handle = try? FileHandle(forWritingTo: outputFile) else {
                            continuation.resume(throwing: SSHError.remote(status: -1, message: "Cannot write \(outputFile.path)."))
                            return
                        }
                        outputHandle = handle
                        process.standardOutput = handle
                    } else {
                        process.standardOutput = stdout
                    }
                    process.standardError = stderr
                    var inputHandle: FileHandle?
                    let stdin: Pipe?
                    if let inputFile {
                        guard let handle = try? FileHandle(forReadingFrom: inputFile) else {
                            try? outputHandle?.close()
                            continuation.resume(throwing: SSHError.remote(status: -1, message: "Cannot read \(inputFile.path)."))
                            return
                        }
                        inputHandle = handle
                        stdin = nil
                        process.standardInput = handle
                    } else {
                        stdin = input == nil ? nil : Pipe()
                        process.standardInput = stdin ?? FileHandle.nullDevice
                    }
                    // Install exit observation before launch. Foundation's
                    // waitUntilExit can miss a fast child's exit when called
                    // later from another thread after its pipes drained.
                    let group = DispatchGroup()
                    group.enter()
                    process.terminationHandler = { _ in
                        stopReading(box.readers)
                        group.leave()
                    }
                    let started: Bool = box.withLock { box in
                        guard !box.cancelled else { return false }
                        box.process = process
                        do { try process.run(); return true } catch { return false }
                    }
                    guard started else {
                        process.terminationHandler = nil
                        group.leave()
                        try? outputHandle?.close()
                        try? inputHandle?.close()
                        continuation.resume(throwing: box.withLock { $0.cancelled } ? SSHError.cancelled
                                            : SSHError.connection("\(executable.path) could not be started."))
                        return
                    }
                    let timeoutItem: DispatchWorkItem?
                    if let timeout, timeout > 0 {
                        let item = DispatchWorkItem {
                            box.withLock { box in
                                guard !box.cancelled else { return }
                                box.timedOut = true
                                if let process = box.process, process.isRunning {
                                    process.terminate()
                                    let pid = process.processIdentifier
                                    if pid > 0 {
                                        DispatchQueue.global().asyncAfter(deadline: .now() + .milliseconds(250)) {
                                            box.withLock { box in
                                                if box.process?.isRunning == true {
                                                    _ = kill(pid, SIGKILL)
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            box.readers.stop()
                        }
                        timeoutItem = item
                        DispatchQueue.global().asyncAfter(deadline: .now() + timeout, execute: item)
                    } else {
                        timeoutItem = nil
                    }
                    // Not waited for: once the child is gone the write ends
                    // with EPIPE, unless another process holds the pipe
                    // without reading, which must not hold the result.
                    if let input, let stdin {
                        DispatchQueue.global().async {
                            try? stdin.fileHandleForWriting.write(contentsOf: input)
                            try? stdin.fileHandleForWriting.close()
                        }
                    }
                    if outputHandle == nil {
                        group.enter()
                        DispatchQueue.global().async {
                            let data = readAll(stdout, box.readers)
                            box.withLock { $0.output = data }
                            group.leave()
                        }
                    }
                    group.enter()
                    DispatchQueue.global().async {
                        let data = readAll(stderr, box.readers)
                        box.withLock { $0.error = data }
                        group.leave()
                    }
                    group.wait()
                    timeoutItem?.cancel()
                    try? outputHandle?.close()
                    try? inputHandle?.close()
                    let (output, error, cancelled, timedOut) = box.withLock { ($0.output, $0.error, $0.cancelled, $0.timedOut) }
                    if cancelled {
                        continuation.resume(throwing: SSHError.cancelled)
                    } else if timedOut {
                        continuation.resume(throwing: SSHError.remote(status: -1, message: "The remote command timed out."))
                    } else {
                        continuation.resume(returning: SSHCommandResult(
                            status: process.terminationStatus, standardOutput: output, standardError: error))
                    }
                }
            }
        } onCancel: {
            cancel(box)
        }
    }

    /// Runs to completion, handing each stdout (`false`) / stderr (`true`)
    /// chunk to `output` in arrival order.
    static func stream(
        executable: URL,
        arguments: [String],
        output: @escaping @Sendable (Data, Bool) async -> Void
    ) async throws -> Int32 {
        _ = ignoreSigpipe
        let box = Box()
        let (chunks, sink) = AsyncStream<(Data, Bool)>.makeStream()
        let process = Process()
        process.executableURL = executable
        process.arguments = arguments
        let stdout = Pipe(), stderr = Pipe()
        process.standardOutput = stdout
        process.standardError = stderr
        process.standardInput = FileHandle.nullDevice
        let group = DispatchGroup()
        group.enter()
        process.terminationHandler = { _ in
            stopReading(box.readers)
            group.leave()
        }
        let started: Bool = box.withLock { box in
            box.process = process
            do { try process.run(); return true } catch { return false }
        }
        guard started else {
            process.terminationHandler = nil
            group.leave()
            throw SSHError.connection("\(executable.path) could not be started.")
        }
        for (pipe, isError) in [(stdout, false), (stderr, true)] {
            group.enter()
            DispatchQueue.global().async {
                while let data = box.readers.read(pipe.fileHandleForReading.fileDescriptor) {
                    sink.yield((data, isError))
                }
                group.leave()
            }
        }
        group.notify(queue: DispatchQueue.global()) {
            sink.finish()
        }
        return try await withTaskCancellationHandler {
            for await (data, isError) in chunks {
                await output(data, isError)
            }
            if box.withLock({ $0.cancelled }) { throw SSHError.cancelled }
            return process.terminationStatus
        } onCancel: {
            cancel(box)
        }
    }

    private static func cancel(_ box: Box) {
        box.withLock { box in
            box.cancelled = true
            if box.process?.isRunning == true { box.process?.terminate() }
        }
        box.readers.stop()
    }

    /// The child exited: what it wrote is in the pipe now; give any other
    /// holder `drainLimit` to finish.
    private static func stopReading(_ readers: ReaderStop) {
        DispatchQueue.global().asyncAfter(deadline: .now() + drainLimit) { readers.stop() }
    }

    private static func readAll(_ pipe: Pipe, _ readers: ReaderStop) -> Data {
        var data = Data()
        while let chunk = readers.read(pipe.fileHandleForReading.fileDescriptor) { data.append(chunk) }
        return data
    }
}
