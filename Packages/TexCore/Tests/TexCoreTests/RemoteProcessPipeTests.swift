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
}
