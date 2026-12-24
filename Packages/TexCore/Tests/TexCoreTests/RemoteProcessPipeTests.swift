import Foundation
@testable import RemoteCore
import XCTest

/// swift-corelibs-foundation learns that a child exited only when every
/// holder of a socket the child inherits has closed it, so on Linux a
/// backgrounded grandchild delays `terminationHandler` itself (measured:
/// `sh -c 'sleep 3 &'` reports its exit after 3 s). Darwin's Process
/// watches the pid, which is the platform these bounds are for.
private let linuxExitDetection = "corelibs Process reports a child's exit only once its grandchildren close an inherited socket"

private actor RemotePipeOutput {
    var stdout = Data()
    var stderr = Data()

    func append(_ bytes: Data, isError: Bool) {
        if isError { stderr.append(bytes) } else { stdout.append(bytes) }
    }
}

final class RemoteProcessPipeTests: XCTestCase {
    /// R12M-14: a Mac hands `Process.arguments` over decomposed.
    func testArgumentsArriveByteForByte() async throws {
        let sent = ["논문/장 1.tex".precomposedStringWithCanonicalMapping, "논문".decomposedStringWithCanonicalMapping,
                    #"É ' "$HOME" `x` \n \0101 %s\#n"#, "", "plain", "끝\n"]
        let sh = URL(fileURLWithPath: "/bin/sh"), script = #"printf '%s\000' "$@""#
        let expected = Data(sent.map { $0 + "\0" }.joined().utf8)
        let result = try await ProcessPipe.run(executable: sh, arguments: ["-c", script, "x"] + sent, input: nil, outputFile: nil)
        XCTAssertEqual(result.standardOutput, expected)
        let output = RemotePipeOutput()
        let status = try await ProcessPipe.stream(executable: sh, arguments: ["-c", script, "x"] + sent) { bytes, isError in
            await output.append(bytes, isError: isError)
        }
        let streamed = await output.stdout
        XCTAssertEqual(status, 0)
        XCTAssertEqual(streamed, expected)
    }

    func testRapidExitStreamsDeliverBothPipesAndStatus() async throws {
        try await withThrowingTaskGroup(of: Void.self) { group in
            for index in 0..<40 {
                group.addTask {
                    let output = RemotePipeOutput()
                    let status = try await ProcessPipe.stream(
                        executable: URL(fileURLWithPath: "/bin/sh"),
                        arguments: ["-c", "printf out; printf err >&2; exit \(index % 5)"]
                    ) { bytes, isError in await output.append(bytes, isError: isError) }
                    let stdout = await output.stdout
                    let stderr = await output.stderr
                    XCTAssertEqual(status, Int32(index % 5))
                    XCTAssertEqual(stdout, Data("out".utf8))
                    XCTAssertEqual(stderr, Data("err".utf8))
                }
            }
            try await group.waitForAll()
        }
    }

    func testRunDrainsLargeInputAndStderrBeforeReturning() async throws {
        let input = Data(repeating: 0x61, count: 1_048_576)
        let result = try await ProcessPipe.run(
            executable: URL(fileURLWithPath: "/bin/sh"),
            arguments: ["-c", "head -c 1048576 /dev/zero >&2; cat"],
            input: input, outputFile: nil
        )
        XCTAssertEqual(result.status, 0)
        XCTAssertEqual(result.standardOutput, input)
        XCTAssertEqual(result.standardError.count, 1_048_576)
    }

    func testCancellationWaitsForStreamExit() async throws {
        let output = RemotePipeOutput()
        let task = Task {
            try await ProcessPipe.stream(
                executable: URL(fileURLWithPath: "/bin/sh"),
                arguments: ["-c", "printf ready; exec /bin/sleep 30"]
            ) { bytes, isError in await output.append(bytes, isError: isError) }
        }
        let deadline = ContinuousClock.now + .seconds(5)
        while await output.stdout.isEmpty {
            guard ContinuousClock.now < deadline else {
                task.cancel()
                XCTFail("the child did not start")
                return
            }
            try await Task.sleep(for: .milliseconds(10))
        }
        let started = ContinuousClock.now
        task.cancel()
        do {
            _ = try await task.value
            XCTFail("a cancelled stream must report cancellation")
        } catch SSHError.cancelled { }
        XCTAssertLessThan(started.duration(to: .now), .seconds(2))
    }

    /// R5M-07: a process that outlives the child and keeps its stdout and
    /// stderr open (ssh's ControlMaster, a backgrounded command) holds the
    /// result only for the drain limit after the child exits. What the
    /// child wrote is still delivered.
    func testALingeringPipeHolderDoesNotHoldTheResult() async throws {
        #if os(Linux)
        throw XCTSkip(linuxExitDetection)
        #endif
        let lingering = "sleep 10 & printf out; printf err >&2"
        let started = ContinuousClock.now
        let result = try await ProcessPipe.run(
            executable: URL(fileURLWithPath: "/bin/sh"), arguments: ["-c", lingering], input: Data("x".utf8), outputFile: nil)
        XCTAssertEqual(result.status, 0)
        XCTAssertEqual(result.standardOutput, Data("out".utf8))
        XCTAssertEqual(result.standardError, Data("err".utf8))

        let file = FileManager.default.temporaryDirectory.appendingPathComponent("pitex-pipe-\(UUID().uuidString)")
        defer { try? FileManager.default.removeItem(at: file) }
        let toFile = try await ProcessPipe.run(
            executable: URL(fileURLWithPath: "/bin/sh"), arguments: ["-c", lingering], input: nil, outputFile: file)
        XCTAssertEqual(toFile.standardError, Data("err".utf8))
        XCTAssertEqual(try Data(contentsOf: file), Data("out".utf8))

        let output = RemotePipeOutput()
        let status = try await ProcessPipe.stream(
            executable: URL(fileURLWithPath: "/bin/sh"), arguments: ["-c", lingering + "; exit 3"]
        ) { bytes, isError in await output.append(bytes, isError: isError) }
        XCTAssertEqual(status, 3)
        let streamed = await output.stdout
        XCTAssertEqual(streamed, Data("out".utf8))
        XCTAssertLessThan(started.duration(to: .now), .seconds(9), "three runs, each bounded by the drain limit")
    }

    /// Cancelling stops the readers at once, even while another process
    /// still holds the pipes.
    func testCancelReturnsWhileAnotherProcessHoldsThePipes() async throws {
        let script = "sleep 10 & printf ready; exec /bin/sleep 10"
        #if os(Linux)
        let modes = [true] // run waits for the exit itself: see `linuxExitDetection`
        #else
        let modes = [false, true]
        #endif
        for stream in modes {
            let output = RemotePipeOutput()
            let ready = FileManager.default.temporaryDirectory.appendingPathComponent("pitex-ready-\(UUID().uuidString)")
            defer { try? FileManager.default.removeItem(at: ready) }
            let task = Task {
                if stream {
                    _ = try await ProcessPipe.stream(executable: URL(fileURLWithPath: "/bin/sh"), arguments: ["-c", script]) {
                        bytes, isError in await output.append(bytes, isError: isError)
                    }
                } else {
                    _ = try await ProcessPipe.run(executable: URL(fileURLWithPath: "/bin/sh"),
                                                  arguments: ["-c", ": > \(ready.path); " + script], input: nil, outputFile: nil)
                }
            }
            let deadline = ContinuousClock.now + .seconds(5)
            while !(stream ? !(await output.stdout.isEmpty) : FileManager.default.fileExists(atPath: ready.path)) {
                guard ContinuousClock.now < deadline else { task.cancel(); return XCTFail("the child did not start") }
                try await Task.sleep(for: .milliseconds(10))
            }
            let cancelled = ContinuousClock.now
            task.cancel()
            do {
                try await task.value
                XCTFail("a cancelled run must report cancellation")
            } catch SSHError.cancelled {}
            XCTAssertLessThan(cancelled.duration(to: .now), .seconds(2), "stream: \(stream)")
        }
    }

    func testFailedLaunchDoesNotWaitForAnExitNotification() async throws {
        let missing = URL(fileURLWithPath: "/private/tmp/pitex-no-executable-\(UUID().uuidString)")
        do {
            _ = try await ProcessPipe.stream(executable: missing, arguments: []) { _, _ in }
            XCTFail("a missing executable must fail")
        } catch SSHError.connection { }
        do {
            _ = try await ProcessPipe.run(executable: missing, arguments: [], input: nil, outputFile: nil)
            XCTFail("a missing executable must fail")
        } catch SSHError.connection { }
    }

    // MARK: - Inactivity timeout

    private let steady = "for i in 1 2 3 4 5 6 7 8 9 10; do printf x; sleep 0.1; done"

    /// R7M-01: the deadline is for silence, not for the whole run. A
    /// command that outlasts it while output keeps arriving finishes; one
    /// that goes quiet is ended.
    func testTimeoutBoundsSilenceNotTheWholeRun() async throws {
        let sh = URL(fileURLWithPath: "/bin/sh")
        let started = ContinuousClock.now
        let steadyRun = try await ProcessPipe.run(executable: sh, arguments: ["-c", steady], input: nil,
                                                  outputFile: nil, timeout: 0.6)
        XCTAssertEqual(steadyRun.standardOutput, Data(repeating: UInt8(ascii: "x"), count: 10))
        XCTAssertGreaterThan(started.duration(to: .now), .milliseconds(900), "the run outlasted the timeout")

        let quietStarted = ContinuousClock.now
        do {
            _ = try await ProcessPipe.run(executable: sh, arguments: ["-c", "printf x; exec sleep 30"], input: nil,
                                          outputFile: nil, timeout: 0.4)
            XCTFail("a silent command must time out")
        } catch SSHError.timedOut {}
        XCTAssertLessThan(quietStarted.duration(to: .now), .seconds(3))
    }

    /// R7M-01: bytes the child streams into `outputFile` or reads from
    /// `inputFile` never pass through our pipes, yet they are progress too.
    func testFileTransfersCountAsActivity() async throws {
        let sh = URL(fileURLWithPath: "/bin/sh")
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent("pitex-pipe-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: directory) }

        let output = directory.appendingPathComponent("out")
        _ = try await ProcessPipe.run(executable: sh, arguments: ["-c", steady], input: nil, outputFile: output, timeout: 0.6)
        XCTAssertEqual(try Data(contentsOf: output).count, 10)

        let input = directory.appendingPathComponent("in")
        try Data(repeating: UInt8(ascii: "y"), count: 64).write(to: input)
        // One byte per round, so the shared file offset moves only a little at a time.
        let slowReader = "for i in 1 2 3 4 5 6 7 8 9 10; do dd bs=1 count=1 of=/dev/null 2>/dev/null; sleep 0.1; done"
        let result = try await ProcessPipe.run(executable: sh, arguments: ["-c", slowReader], input: nil,
                                               inputFile: input, outputFile: nil, timeout: 0.6)
        XCTAssertEqual(result.status, 0)

        let stalled = ContinuousClock.now
        do {
            _ = try await ProcessPipe.run(executable: sh, arguments: ["-c", "exec sleep 30"], input: nil,
                                          inputFile: input, outputFile: output, timeout: 0.4)
            XCTFail("a command that moves no byte must time out")
        } catch SSHError.timedOut {}
        XCTAssertLessThan(stalled.duration(to: .now), .seconds(3))
    }

    /// R7M-10: a run that only needs the first bytes stops reading and ends
    /// the child once it has them.
    func testMaxStdoutBytesCutsOutputAndEndsTheChild() async throws {
        let sh = URL(fileURLWithPath: "/bin/sh")
        let started = ContinuousClock.now
        let flood = try await ProcessPipe.run(executable: sh, arguments: ["-c", "exec yes"], input: nil,
                                              outputFile: nil, maxStdoutBytes: 1_000)
        XCTAssertEqual(flood.standardOutput.count, 1_000)
        XCTAssertNotEqual(flood.status, 0, "the child was terminated")

        let stalled = try await ProcessPipe.run(executable: sh, arguments: ["-c", "printf abcd; exec sleep 30"], input: nil,
                                                outputFile: nil, maxStdoutBytes: 4)
        XCTAssertEqual(stalled.standardOutput, Data("abcd".utf8))
        XCTAssertLessThan(started.duration(to: .now), .seconds(5))

        let small = try await ProcessPipe.run(executable: sh, arguments: ["-c", "printf abc; exit 3"], input: nil,
                                              outputFile: nil, maxStdoutBytes: 100)
        XCTAssertEqual(small.standardOutput, Data("abc".utf8))
        XCTAssertEqual(small.status, 3, "output under the cap is untouched")
    }
}
