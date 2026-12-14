import BuildFeature
import Foundation
import XCTest

/// R5M-06, R5M-08: a process that exited is read to its end, but a job it
/// left holding the pipe does not hold the reader past the deadline.
final class PipeDrainTests: XCTestCase {
    private func run(_ script: String) throws -> (process: Process, output: Pipe) {
        let process = Process()
        process.executableURL = URL(fileURLWithPath: "/bin/sh")
        process.arguments = ["-c", script]
        let output = Pipe()
        process.standardOutput = output
        try process.run()
        return (process, output)
    }

    func testABackgroundJobHoldingThePipeEndsTheReadAtTheDeadline() throws {
        let (process, output) = try run("sleep 30 & echo $!; echo done")
        // Not waitUntilExit: Linux Foundation waits for the pipe as well.
        Thread.sleep(forTimeInterval: 0.3)
        let start = ContinuousClock.now
        let data = PipeDrain.drain(output.fileHandleForReading.fileDescriptor, until: start + .milliseconds(500))
        let elapsed = ContinuousClock.now - start
        let lines = String(decoding: data, as: UTF8.self).split(separator: "\n")
        if let pid = lines.first.flatMap({ Int32($0) }) { kill(pid, SIGKILL) }
        process.waitUntilExit()
        XCTAssertEqual(lines.last, "done")
        XCTAssertGreaterThanOrEqual(elapsed, .milliseconds(400))
        XCTAssertLessThan(elapsed, .seconds(5))
    }

    func testOutputPastThePipeBufferIsReadWholeWhileTheWriterRuns() throws {
        let (process, output) = try run("head -c 300000 /dev/zero; printf end")
        let data = PipeDrain.drain(output.fileHandleForReading.fileDescriptor, until: .now + .seconds(20))
        process.waitUntilExit()
        XCTAssertEqual(data.count, 300_003)
        XCTAssertEqual(data.suffix(3), Data("end".utf8))
    }

    func testAPastDeadlineStillTakesWhatIsThere() throws {
        let (process, output) = try run("echo ready; sleep 30")
        defer { process.terminate() }
        Thread.sleep(forTimeInterval: 0.3)
        let data = PipeDrain.drain(output.fileHandleForReading.fileDescriptor, until: .now - .seconds(1))
        XCTAssertEqual(String(decoding: data, as: UTF8.self), "ready\n")
    }
}
