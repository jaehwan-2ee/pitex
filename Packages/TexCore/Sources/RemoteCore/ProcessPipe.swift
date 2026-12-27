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
///
/// `timeout` bounds inactivity, not the whole run: it restarts whenever
/// bytes move on a pipe or through the files the child reads or writes
/// directly, so a long transfer survives and a stalled command dies.
enum ProcessPipe {
    static let drainLimit: DispatchTimeInterval = .seconds(2)
    /// Bound on login-profile output before `stdoutMarker` so a runaway banner
    /// cannot exhaust memory.
    static let defaultMaxPreMarkerBytes = 1_048_576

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
        var cut = false
        var preMarkerOverflow = false
        var exited = false
        var finished = false
        var lastActivity = DispatchTime.now()
        var filePositions: [Int64] = []
        var watchdog: DispatchWorkItem?
        let readers = ReaderStop()

        func touch() { withLock { $0.lastActivity = .now() } }

        func withLock<T>(_ body: (Box) -> T) -> T {
            lock.lock(); defer { lock.unlock() }
            return body(self)
        }
    }

    /// A process that gets `arguments` byte for byte. On a Mac Foundation
    /// decomposes them, and `논문` then names no folder on a Linux device
    /// (R12M-14). So a shell gets the command line in ASCII and becomes it.
    private static func makeProcess(_ executable: URL, _ arguments: [String]) -> Process {
        let process = Process()
        process.executableURL = executable
        process.arguments = arguments
        let command = ([executable.path] + arguments).map(SSHClient.quote).joined(separator: " ")
        guard command.utf8.contains(where: { $0 >= 0x80 }) else { return process }
        let ascii = command.utf8.map { byte in
            byte < 0x80 && byte != UInt8(ascii: "\\") ? String(UnicodeScalar(byte)) : String(format: "\\0%03o", Int(byte))
        }
        process.executableURL = URL(fileURLWithPath: "/bin/sh")
        process.arguments = ["-c", #"eval "exec $(printf %b "$0")""#, ascii.joined()]
        return process
    }

    static func run(
        executable: URL,
        arguments: [String],
        input: Data?,
        inputFile: URL? = nil,
        outputFile: URL?,
        currentDirectory: URL? = nil,
        environment: [String: String] = [:],
        timeout: TimeInterval? = nil,
        maxStdoutBytes: Int? = nil,
        stdoutMarker: Data? = nil,
        maxPreMarkerBytes: Int = defaultMaxPreMarkerBytes
    ) async throws -> SSHCommandResult {
        _ = ignoreSigpipe
        let box = Box()
        return try await withTaskCancellationHandler {
            try await withCheckedThrowingContinuation { (continuation: CheckedContinuation<SSHCommandResult, Error>) in
                DispatchQueue.global(qos: .userInitiated).async {
                    let process = makeProcess(executable, arguments)
                    if let currentDirectory { process.currentDirectoryURL = currentDirectory }
                    if !environment.isEmpty {
                        process.environment = ProcessInfo.processInfo.environment.merging(environment) { $1 }
                    }
                    let stderr = Pipe()
                    var stdout: Pipe?
                    var outputHandle: FileHandle?
                    if let outputFile {
                        _ = FileManager.default.createFile(atPath: outputFile.path, contents: nil)
                        guard let handle = try? FileHandle(forWritingTo: outputFile) else {
                            continuation.resume(throwing: SSHError.remote(status: -1, message: "Cannot write \(outputFile.path)."))
                            return
                        }
                        outputHandle = handle
                        process.standardOutput = handle
                    } else {
                        let pipe = Pipe()
                        stdout = pipe
                        process.standardOutput = pipe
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
                        box.withLock { box in
                            box.exited = true
                            box.watchdog?.cancel()
                            box.watchdog = nil
                        }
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
                    if let timeout, timeout > 0 {
                        // The child reads `inputFile` and writes `outputFile`
                        // itself: their shared offsets are its progress.
                        let files = [inputHandle, outputHandle].compactMap { $0?.fileDescriptor }
                        box.withLock { box in
                            guard !box.exited, !box.finished, !box.cancelled else { return }
                            box.filePositions = files.map { Int64(lseek($0, 0, SEEK_CUR)) }
                            box.lastActivity = .now()
                            armWatchdog(box, timeout: timeout, files: files, after: timeout)
                        }
                    }
                    // Not waited for: once the child is gone the write ends
                    // with EPIPE, unless another process holds the pipe
                    // without reading, which must not hold the result.
                    if let input, let stdin {
                        DispatchQueue.global().async {
                            var offset = 0
                            while offset < input.count {
                                let end = min(offset + 65_536, input.count)
                                guard (try? stdin.fileHandleForWriting.write(contentsOf: input[offset..<end])) != nil else { break }
                                box.touch()
                                offset = end
                            }
                            try? stdin.fileHandleForWriting.close()
                        }
                    }
                    if let stdout {
                        group.enter()
                        DispatchQueue.global().async {
                            let data = readAll(stdout, box, limit: maxStdoutBytes,
                                               after: stdoutMarker, maxPreMarkerBytes: maxPreMarkerBytes)
                            box.withLock { $0.output = data }
                            group.leave()
                        }
                    }
                    group.enter()
                    DispatchQueue.global().async {
                        let data = readAll(stderr, box)
                        box.withLock { $0.error = data }
                        group.leave()
                    }
                    group.wait()
                    process.terminationHandler = nil
                    box.withLock { box in
                        box.finished = true
                        box.process = nil
                        box.watchdog?.cancel()
                        box.watchdog = nil
                    }
                    try? stdout?.fileHandleForReading.close()
                    try? stderr.fileHandleForReading.close()
                    try? outputHandle?.close()
                    try? inputHandle?.close()
                    let (output, error, cancelled, timedOut, cut, preMarkerOverflow) = box.withLock {
                        ($0.output, $0.error, $0.cancelled, $0.timedOut, $0.cut, $0.preMarkerOverflow)
                    }
                    if cancelled {
                        continuation.resume(throwing: SSHError.cancelled)
                    } else if timedOut {
                        continuation.resume(throwing: SSHError.timedOut)
                    } else if preMarkerOverflow {
                        continuation.resume(throwing: SSHError.remote(
                            status: -1,
                            message: "The remote login shell printed too much output before starting the command."))
                    } else {
                        continuation.resume(returning: SSHCommandResult(
                            status: process.terminationStatus, standardOutput: output, standardError: error,
                            truncated: cut))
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
        let process = makeProcess(executable, arguments)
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
            defer {
                process.terminationHandler = nil
                box.withLock { $0.process = nil }
                try? stdout.fileHandleForReading.close()
                try? stderr.fileHandleForReading.close()
            }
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

    /// Reads to the end of `pipe`. When `marker` is given, bytes up through
    /// `marker` are dropped (bounded by `maxPreMarkerBytes`) and `limit`
    /// counts only bytes after `marker`. With `limit`, stops once that many
    /// bytes are in, keeps exactly `limit` and terminates the child.
    private static func readAll(
        _ pipe: Pipe,
        _ box: Box,
        limit: Int? = nil,
        after marker: Data? = nil,
        maxPreMarkerBytes: Int = defaultMaxPreMarkerBytes
    ) -> Data {
        guard let marker, !marker.isEmpty else {
            var data = Data()
            while let chunk = box.readers.read(pipe.fileHandleForReading.fileDescriptor) {
                box.touch()
                data.append(chunk)
                if let limit, data.count >= limit {
                    data.removeLast(data.count - limit)
                    box.withLock { box in
                        box.cut = true
                        terminate(box)
                    }
                    box.readers.stop()
                    break
                }
            }
            return data
        }
        var pending = Data()
        var discarded = 0
        var foundMarker = false
        var data = Data()
        let keep = marker.count - 1
        while let chunk = box.readers.read(pipe.fileHandleForReading.fileDescriptor) {
            box.touch()
            if !foundMarker {
                pending.append(chunk)
                if let range = pending.range(of: marker) {
                    let bannerBytes = discarded + (range.lowerBound - pending.startIndex)
                    if bannerBytes > maxPreMarkerBytes {
                        box.withLock { box in
                            box.preMarkerOverflow = true
                            terminate(box)
                        }
                        box.readers.stop()
                        return Data()
                    }
                    foundMarker = true
                    data = Data(pending[range.upperBound...])
                    pending.removeAll(keepingCapacity: false)
                    if let limit, data.count >= limit {
                        data.removeLast(data.count - limit)
                        box.withLock { box in
                            box.cut = true
                            terminate(box)
                        }
                        box.readers.stop()
                        break
                    }
                } else {
                    if pending.count > keep {
                        let drop = pending.count - keep
                        discarded += drop
                        pending = Data(pending.suffix(keep))
                    }
                    if discarded > maxPreMarkerBytes {
                        box.withLock { box in
                            box.preMarkerOverflow = true
                            terminate(box)
                        }
                        box.readers.stop()
                        return Data()
                    }
                }
            } else {
                data.append(chunk)
                if let limit, data.count >= limit {
                    data.removeLast(data.count - limit)
                    box.withLock { box in
                        box.cut = true
                        terminate(box)
                    }
                    box.readers.stop()
                    break
                }
            }
        }
        return data
    }

    /// Checks `timeout` seconds from now whether anything moved since the
    /// last check; ends the child if not, else checks again when the quiet
    /// stretch could have reached `timeout`. Called with the box locked.
    private static func armWatchdog(_ box: Box, timeout: TimeInterval, files: [Int32], after delay: TimeInterval) {
        let item = DispatchWorkItem {
            let expired: Bool = box.withLock { box in
                guard !box.exited, !box.finished, !box.cancelled, !box.cut, !box.preMarkerOverflow else { return false }
                let positions = files.map { Int64(lseek($0, 0, SEEK_CUR)) }
                if positions != box.filePositions {
                    box.filePositions = positions
                    box.lastActivity = .now()
                }
                let idle = Double(DispatchTime.now().uptimeNanoseconds &- box.lastActivity.uptimeNanoseconds) / 1e9
                if idle < timeout {
                    armWatchdog(box, timeout: timeout, files: files, after: timeout - idle)
                    return false
                }
                box.timedOut = true
                terminate(box)
                return true
            }
            if expired { box.readers.stop() }
        }
        box.watchdog = item
        DispatchQueue.global().asyncAfter(deadline: .now() + delay, execute: item)
    }

    /// SIGTERM, then SIGKILL 250 ms later if the child is still there.
    /// Called with the box locked.
    private static func terminate(_ box: Box) {
        guard let process = box.process, process.isRunning else { return }
        process.terminate()
        let pid = process.processIdentifier
        guard pid > 0 else { return }
        DispatchQueue.global().asyncAfter(deadline: .now() + .milliseconds(250)) {
            box.withLock { box in
                if box.process?.isRunning == true { _ = kill(pid, SIGKILL) }
            }
        }
    }
}
