import AppPorts
import XCTest

final class AgentStdoutAssemblerTests: XCTestCase {
    func testCompleteLineAtTheCapIsDelivered() {
        var assembler = AgentStdoutAssembler(maxLineBytes: 4)
        let lines = assembler.append(Data("abcd\n".utf8))
        XCTAssertEqual(lines, [.line(Data("abcd".utf8))])
        XCTAssertTrue(assembler.buffered.isEmpty)
    }

    func testUnterminatedBytesPastTheCapAreReportedOnceAndDroppedUntilTheNextLine() {
        var assembler = AgentStdoutAssembler(maxLineBytes: 8)
        XCTAssertEqual(assembler.append(Data(repeating: UInt8(ascii: "x"), count: 20)), [.tooLong])
        XCTAssertEqual(assembler.append(Data(repeating: UInt8(ascii: "x"), count: 20)), [])
        XCTAssertTrue(assembler.buffered.isEmpty)

        let lines = assembler.append(Data("tail\n{\"ok\":1}\n".utf8))
        XCTAssertEqual(lines, [.line(Data("{\"ok\":1}".utf8))])
        XCTAssertTrue(assembler.buffered.isEmpty)
    }

    func testACompleteLineLongerThanTheCapIsReportedAndTheNextLineIsKept() {
        var assembler = AgentStdoutAssembler(maxLineBytes: 4)
        XCTAssertEqual(
            assembler.append(Data("{\"ok\":1}\nok\n".utf8)),
            [.tooLong, .line(Data("ok".utf8))]
        )
    }

    func testOverflowInsideOneChunkReportsThatLineAndKeepsTheNext() {
        var assembler = AgentStdoutAssembler(maxLineBytes: 4)
        let lines = assembler.append(Data("abcde\nok\n".utf8))
        XCTAssertEqual(lines, [.tooLong, .line(Data("ok".utf8))])
    }

    func testCarriageReturnBeforeNewlineIsNotPartOfTheLine() {
        var assembler = AgentStdoutAssembler(maxLineBytes: 8)
        XCTAssertEqual(assembler.append(Data("ab\r\n".utf8)), [.line(Data("ab".utf8))])
    }

    func testAnImageCarryingAgentEndFitsUnderTheProductionCap() {
        var assembler = AgentStdoutAssembler()
        let line = Data(repeating: UInt8(ascii: "x"), count: 8 * 7 * 1024 * 1024)
        var lines: [AgentStdoutLine] = []
        for start in stride(from: 0, to: line.count, by: 1 << 20) {
            lines += assembler.append(line[start..<min(start + (1 << 20), line.count)])
        }
        lines += assembler.append(Data("\n".utf8))
        XCTAssertEqual(lines, [.line(line)])
    }

    func testProductionCapIsSixtyFourMebibytes() {
        XCTAssertEqual(AgentStdoutAssembler.defaultMaxLineBytes, 64 * 1024 * 1024)
        XCTAssertEqual(AgentStdoutAssembler().maxLineBytes, 64 * 1024 * 1024)
    }
}
