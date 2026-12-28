import Foundation
import SyncTeXCore
import XCTest

/// Replays Fixtures/synctex/corpus/*/golden.txt, the stdout `synctex view` /
/// `synctex edit` printed for each recorded query, against the in-process index.
final class SyncTeXIndexTests: XCTestCase {
    func testQueriesMatchRecordedCLIOutputByteForByte() throws {
        var repository = URL(fileURLWithPath: #filePath)
        for _ in 0..<5 { repository.deleteLastPathComponent() }
        // PITEX_SYNCTEX_CORPUS replays goldens this host's CLI wrote (Tools/synctex-corpus.py --out).
        let corpus = ProcessInfo.processInfo.environment["PITEX_SYNCTEX_CORPUS"].map { URL(fileURLWithPath: $0) }
            ?? repository.appendingPathComponent("Fixtures/synctex/corpus")
        let documents = try FileManager.default.contentsOfDirectory(atPath: corpus.path).sorted().filter {
            FileManager.default.fileExists(atPath: corpus.appendingPathComponent($0).appendingPathComponent("golden.txt").path)
        }
        var queries = 0
        for document in documents {
            let directory = corpus.appendingPathComponent(document)
            let lines = try Data(contentsOf: directory.appendingPathComponent("golden.txt"))
                .split(separator: 0x0A, omittingEmptySubsequences: false)
                .map { String(decoding: $0, as: UTF8.self) }
            guard lines.count >= 3, lines[0] == "pitex-synctex-golden 1", lines[1].hasPrefix("output "), lines.last == "" else {
                XCTFail("\(document): malformed golden.txt header or missing final newline")
                continue
            }
            let label = String(lines[1].dropFirst("output ".count))
            let index = try XCTUnwrap(SyncTeXIndex(outputURL: directory.appendingPathComponent("main.pdf")), document)
            var records: [(query: String, expected: String)] = []
            for line in lines[2..<(lines.count - 1)] {
                if line.hasPrefix("@") {
                    records.append((line, ""))
                } else if records.isEmpty {
                    XCTFail("\(document): output before the first query")
                } else {
                    records[records.count - 1].expected += line + "\n"
                }
            }
            for (query, expected) in records {
                let fields = query.split(separator: " ", maxSplits: 3, omittingEmptySubsequences: false).map(String.init)
                guard fields.count == 4 else { XCTFail("\(document): malformed query \(query)"); continue }
                let actual: String?
                switch fields[0] {
                case "@view":
                    actual = index.view(input: fields[3], line: try XCTUnwrap(Int(fields[1])),
                                        column: try XCTUnwrap(Int(fields[2])), outputLabel: label)
                case "@edit":
                    actual = index.edit(page: try XCTUnwrap(Int(fields[1])), x: try XCTUnwrap(Double(fields[2])),
                                        y: try XCTUnwrap(Double(fields[3])), outputLabel: label)
                default:
                    XCTFail("\(document): unknown query \(query)")
                    continue
                }
                // Bytes, not String ==, which equates NFC and NFD paths.
                XCTAssertTrue(actual?.utf8.elementsEqual(expected.utf8) == true,
                              "\(document) \(query):\n\(actual ?? "nil")!=\n\(expected)")
                queries += 1
            }
        }
        XCTAssertGreaterThan(queries, 0, "no golden queries under \(corpus.path)")
        print("SyncTeXIndex golden corpus: \(queries) queries across \(documents.count) documents")
    }

    /// A ref first in a sheet was a use-after-free in the parser (the app
    /// would crash), so did a ref last in the last sheet; an empty Input name
    /// was a heap over-read.
    func testCorruptMetadataIsAnsweredWithoutCrashing() throws {
        var fixtures = URL(fileURLWithPath: #filePath)
        for _ in 0..<5 { fixtures.deleteLastPathComponent() }
        fixtures.appendPathComponent("Fixtures/synctex/corrupt")
        for (document, input) in [("ref-first-in-sheet", "./main.tex"), ("ref-last-in-sheet", "./main.tex"), ("empty-input-name", "other.tex")] {
            let pdf = fixtures.appendingPathComponent(document).appendingPathComponent("main.pdf")
            let index = try XCTUnwrap(SyncTeXIndex(outputURL: pdf), document)
            for page in 0..<3 {
                for (x, y) in [(0.0, 0.0), (5.0, 5.0), (50.0, 90.0)] {
                    XCTAssertNotNil(index.edit(page: page, x: x, y: y, outputLabel: "main.pdf"))
                }
            }
            for line in 0..<4 {
                XCTAssertNotNil(index.view(input: input, line: line, column: 0, outputLabel: "main.pdf"))
            }
        }
    }

    /// Cyclic form refs once grew the parser to 33 GB; the open now fails
    /// fast (the allocation budget), and the app falls back to the CLI.
    func testRunawayFormExpansionFailsFast() {
        var pdf = URL(fileURLWithPath: #filePath)
        for _ in 0..<5 { pdf.deleteLastPathComponent() }
        pdf.appendPathComponent("Fixtures/synctex/corrupt/cyclic-form-ref/main.pdf")
        let started = Date()
        XCTAssertNil(SyncTeXIndex(outputURL: pdf))
        XCTAssertLessThan(Date().timeIntervalSince(started), 10)
    }

    /// A refused allocation mid-parse once hit an unchecked upstream handle.
    func testRefusedAllocationMidParseDoesNotCrash() {
        var pdf = URL(fileURLWithPath: #filePath)
        for _ in 0..<5 { pdf.deleteLastPathComponent() }
        pdf.appendPathComponent("Fixtures/synctex/corrupt/dense-hboxes/main.pdf")
        if let index = SyncTeXIndex(outputURL: pdf) {
            XCTAssertNotNil(index.edit(page: 1, x: 100, y: 100, outputLabel: "main.pdf"))
        }
    }

    /// The binding reads its source table from the parsed index instead of
    /// decompressing the .synctex.gz a second time; it must see the same inputs.
    func testInputLinesMatchTheDecompressedInputRecords() throws {
        var corpus = URL(fileURLWithPath: #filePath)
        for _ in 0..<5 { corpus.deleteLastPathComponent() }
        corpus.appendPathComponent("Fixtures/synctex/corpus")
        let documents = try FileManager.default.contentsOfDirectory(atPath: corpus.path).sorted()
        XCTAssertFalse(documents.isEmpty)
        for document in documents {
            let pdf = corpus.appendingPathComponent(document).appendingPathComponent("main.pdf")
            let gz = pdf.deletingPathExtension().appendingPathExtension("synctex.gz")
            let decompressed = String(decoding: try SyncTeXGzip.decompress(at: gz), as: UTF8.self)
            let recorded = decompressed.split(separator: "\n").filter { $0.hasPrefix("Input:") }.joined(separator: "\n")
            let index = try XCTUnwrap(SyncTeXIndex(outputURL: pdf), document)
            XCTAssertEqual(try SyncTeXTextParser.parse(index.inputLines).inputs,
                           try SyncTeXTextParser.parse(recorded).inputs, document)
        }
    }

    /// R11M-13: TeX records `\\input{../sections/intro}` with its `..`, which
    /// the SyncTeX parser does not resolve: the input keeps that spelling
    /// beside the cleaned path, and a forward query finds it only by it.
    func testAnInputReachedThroughDotDotKeepsTheSpellingQueriesNeed() throws {
        var corpus = URL(fileURLWithPath: #filePath)
        for _ in 0..<5 { corpus.deleteLastPathComponent() }
        corpus.appendPathComponent("Fixtures/synctex/corpus/inputs")
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: directory) }
        let pdf = directory.appendingPathComponent("main.pdf")
        let recorded = "/tmp/pitex-synctex-corpus/inputs/./manuscript/../sections/intro.tex"
        let synctex = String(decoding: try SyncTeXGzip.decompress(at: corpus.appendingPathComponent("main.synctex.gz")), as: UTF8.self)
            .replacingOccurrences(of: "Input:12:/tmp/pitex-synctex-corpus/inputs/./sections/intro.tex", with: "Input:12:" + recorded)
        try Data(synctex.utf8).write(to: directory.appendingPathComponent("main.synctex"))
        let index = try XCTUnwrap(SyncTeXIndex(outputURL: pdf))
        let input = try XCTUnwrap(try SyncTeXTextParser.parse(index.inputLines).inputs.first { $0.tag == 12 })
        XCTAssertEqual(input.path.value, "/tmp/pitex-synctex-corpus/inputs/sections/intro.tex")
        XCTAssertEqual(input.recordedPath, recorded)
        XCTAssertEqual(index.view(input: input.path.value, line: 1, column: 0, outputLabel: "main.pdf"), "")
        XCTAssertTrue(index.view(input: input.recordedPath, line: 1, column: 0, outputLabel: "main.pdf")?.contains("Page:1") == true)
    }

    func testMissingSyncTeXFileYieldsNil() {
        let pdf = FileManager.default.temporaryDirectory
            .appendingPathComponent(UUID().uuidString).appendingPathComponent("main.pdf")
        XCTAssertNil(SyncTeXIndex(outputURL: pdf))
    }

    func testGzipDecompressMatchesGzipCLIAndFailsClosed() throws {
        var repository = URL(fileURLWithPath: #filePath)
        for _ in 0..<5 { repository.deleteLastPathComponent() }
        let gz = repository.appendingPathComponent("Fixtures/synctex/corpus/math-tables/main.synctex.gz")

        // Parity with `gzip -dc` on a real corpus fixture.
        let cli = Process()
        cli.executableURL = URL(fileURLWithPath: "/usr/bin/env")
        cli.arguments = ["gzip", "-dc", gz.path]
        let pipe = Pipe()
        cli.standardOutput = pipe
        try cli.run()
        let expected = pipe.fileHandleForReading.readDataToEndOfFile()
        cli.waitUntilExit()
        XCTAssertEqual(cli.terminationStatus, 0)

        let full = try SyncTeXGzip.decompress(at: gz)
        XCTAssertEqual(full, expected)

        let prefix = try SyncTeXGzip.decompress(at: gz, maxBytes: 128)
        XCTAssertEqual(prefix, expected.prefix(128))
        XCTAssertEqual(try SyncTeXGzip.decompress(at: gz, maxBytes: 0), Data())

        let tempDir = FileManager.default.temporaryDirectory.appendingPathComponent("synctex-gzip-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: tempDir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: tempDir) }

        // Plain (non-gzip) file must be rejected, not passed through transparently.
        let plain = tempDir.appendingPathComponent("fake.synctex.gz")
        try Data("SyncTeX Version:1\nInput:1:main.tex\n".utf8).write(to: plain)
        XCTAssertThrowsError(try SyncTeXGzip.decompress(at: plain)) { error in
            XCTAssertEqual(error as? SyncTeXGzip.Failure, .notGzip)
        }

        // Truncated gzip file must fail closed on full decompression.
        let rawGz = try Data(contentsOf: gz)
        let truncated = tempDir.appendingPathComponent("truncated.synctex.gz")
        try rawGz.prefix(max(12, rawGz.count / 2)).write(to: truncated)
        XCTAssertThrowsError(try SyncTeXGzip.decompress(at: truncated)) { error in
            XCTAssertEqual(error as? SyncTeXGzip.Failure, .corruptStream)
        }

        // Corrupt gzip payload bytes must fail closed.
        var corrupted = rawGz
        if corrupted.count > 20 {
            corrupted[16] ^= 0xFF
            corrupted[17] ^= 0xFF
        }
        let corruptURL = tempDir.appendingPathComponent("corrupt.synctex.gz")
        try corrupted.write(to: corruptURL)
        XCTAssertThrowsError(try SyncTeXGzip.decompress(at: corruptURL)) { error in
            XCTAssertEqual(error as? SyncTeXGzip.Failure, .corruptStream)
        }

        // Missing file fails cleanly.
        XCTAssertThrowsError(try SyncTeXGzip.decompress(at: tempDir.appendingPathComponent("missing.gz"))) { error in
            XCTAssertEqual(error as? SyncTeXGzip.Failure, .openFailed)
        }
    }

    /// R14L-11: Crafted gzip ISIZE trailers (a tiny gzip of 16 MiB trailing
    /// newlines, or a spoofed 4 GiB trailer) must not blow past the runaway
    /// allocation budget.
    func testCraftedGzipIsizeTrailerStaysWithinRunawayBudget() throws {
        var repository = URL(fileURLWithPath: #filePath)
        for _ in 0..<5 { repository.deleteLastPathComponent() }
        let cyclic = try Data(contentsOf: repository.appendingPathComponent("Fixtures/synctex/corrupt/cyclic-form-ref/main.synctex"))

        let tempDir = FileManager.default.temporaryDirectory.appendingPathComponent("synctex-isize-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: tempDir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: tempDir) }

        func gzipBytes(_ input: Data) throws -> Data {
            let cli = Process()
            cli.executableURL = URL(fileURLWithPath: "/usr/bin/env")
            cli.arguments = ["gzip", "-c"]
            let stdinPipe = Pipe()
            let stdoutPipe = Pipe()
            cli.standardInput = stdinPipe
            cli.standardOutput = stdoutPipe
            try cli.run()
            DispatchQueue.global().async {
                stdinPipe.fileHandleForWriting.write(input)
                try? stdinPipe.fileHandleForWriting.close()
            }
            let output = stdoutPipe.fileHandleForReading.readDataToEndOfFile()
            cli.waitUntilExit()
            XCTAssertEqual(cli.terminationStatus, 0)
            return output
        }

        // Case 1: Valid RFC 1952 gzip with 16 MiB of trailing newlines (~16.5 KiB on disk, 16 MiB ISIZE).
        var padded = cyclic
        padded.append(Data(repeating: 0x0A, count: 16 * 1024 * 1024))
        let paddedGz = try gzipBytes(padded)
        XCTAssertLessThan(paddedGz.count, 64 * 1024)
        let paddedPDF = tempDir.appendingPathComponent("padded.pdf")
        try Data("%PDF-1.4\n".utf8).write(to: paddedPDF)
        try paddedGz.write(to: tempDir.appendingPathComponent("padded.synctex.gz"))

        let startedPadded = Date()
        XCTAssertNil(SyncTeXIndex(outputURL: paddedPDF))
        XCTAssertLessThan(Date().timeIntervalSince(startedPadded), 5)

        // Case 2: Spoofed 4 GiB ISIZE trailer (0xFFFFFFFF).
        var spoofedGz = try gzipBytes(cyclic)
        XCTAssertGreaterThanOrEqual(spoofedGz.count, 18)
        for offset in 1...4 {
            spoofedGz[spoofedGz.count - offset] = 0xFF
        }
        let spoofedPDF = tempDir.appendingPathComponent("spoofed.pdf")
        try Data("%PDF-1.4\n".utf8).write(to: spoofedPDF)
        try spoofedGz.write(to: tempDir.appendingPathComponent("spoofed.synctex.gz"))

        let startedSpoofed = Date()
        XCTAssertNil(SyncTeXIndex(outputURL: spoofedPDF))
        XCTAssertLessThan(Date().timeIntervalSince(startedSpoofed), 5)

        #if os(Linux)
        let status = try String(contentsOfFile: "/proc/self/status", encoding: .utf8)
        if let line = status.split(separator: "\n").first(where: { $0.hasPrefix("VmHWM:") }),
           let peakKiB = Int(line.dropFirst("VmHWM:".count).trimmingCharacters(in: .whitespaces).replacingOccurrences(of: " kB", with: "")) {
            XCTAssertLessThan(peakKiB, 256 * 1024, "peak RSS \(peakKiB) KiB exceeded 256 MiB ceiling")
        }
        #endif
    }

    /// R14W-17: Multi-byte UTF-8 CJK/Hangul output stems (odd number of 3-byte
    /// characters ending in 0x80..0xBF before `.pdf`) must strip `.pdf` cleanly
    /// and open `<stem>.synctex.gz`.
    func testUTF8CJKOutputFilenamesStripExtensionAndQueryCleanly() throws {
        var repository = URL(fileURLWithPath: #filePath)
        for _ in 0..<5 { repository.deleteLastPathComponent() }
        let gz = repository.appendingPathComponent("Fixtures/synctex/corpus/xelatex-unicode/main.synctex.gz")
        let gzData = try Data(contentsOf: gz)

        let tempDir = FileManager.default.temporaryDirectory.appendingPathComponent("synctex-utf8-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: tempDir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: tempDir) }

        for stem in ["한", "논문서", "論文集"] {
            let pdf = tempDir.appendingPathComponent("\(stem).pdf")
            try Data("%PDF-1.4\n".utf8).write(to: pdf)
            try gzData.write(to: tempDir.appendingPathComponent("\(stem).synctex.gz"))
            let index = try XCTUnwrap(SyncTeXIndex(outputURL: pdf), stem)
            XCTAssertTrue(index.inputLines.contains("Input:"), stem)
            XCTAssertNotNil(index.edit(page: 1, x: 150, y: 150, outputLabel: "\(stem).pdf"), stem)
        }
    }

    /// R15L-01: Budget-exceeded refusals must be distinguishable from missing
    /// or unreadable files so callers can refuse CLI fallback.
    func testOpenStatusDistinguishesBudgetExceededFromFailed() throws {
        var repository = URL(fileURLWithPath: #filePath)
        for _ in 0..<5 { repository.deleteLastPathComponent() }
        let cyclicPDF = repository.appendingPathComponent("Fixtures/synctex/corrupt/cyclic-form-ref/main.pdf")
        guard case .budgetExceeded = SyncTeXIndex.open(outputURL: cyclicPDF) else {
            return XCTFail("Expected .budgetExceeded for cyclic-form-ref")
        }

        let missingPDF = FileManager.default.temporaryDirectory
            .appendingPathComponent("missing-\(UUID().uuidString)/main.pdf")
        guard case .failed = SyncTeXIndex.open(outputURL: missingPDF) else {
            return XCTFail("Expected .failed for missing file")
        }
    }

    /// R15M-44: Valid repetitive documents that compress beyond 16x (e.g. 60-90x)
    /// must open in-process within BUDGET_MAX.
    func testHighCompressionRepetitiveSyncTeXOpensInProcess() throws {
        let tempDir = FileManager.default.temporaryDirectory.appendingPathComponent("synctex-ratio-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: tempDir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: tempDir) }

        var content = """
            SyncTeX Version:1
            Input:1:./main.tex
            Output:pdf
            Magnification:1000
            Unit:1
            X Offset:0
            Y Offset:0
            Content:
            !100
            {1
            [1,1:4736286,4736286:26607616,39321600,0
            """
        content += "\n"
        // Vary coordinates every 20 cells (like a repetitive table) so gzip ratio
        // sits around 40-80x (above the old 16x cap, below the 128x read cap).
        for rowIndex in 0..<30_000 {
            let group = rowIndex / 20
            let v = 4_736_286 + group * 100
            let line = 10 + (group % 90)
            content += "(1,\(line):4736286,\(v):26607616,655360,0\nx1,\(line):4736286,\(v)\n)\n"
        }
        content += "]\n}\n!10\nPostamble:\nCount:30000\n!10\nPost scriptum:\n"

        let rawData = Data(content.utf8)
        let cli = Process()
        cli.executableURL = URL(fileURLWithPath: "/usr/bin/env")
        cli.arguments = ["gzip", "-c"]
        let stdinPipe = Pipe()
        let stdoutPipe = Pipe()
        cli.standardInput = stdinPipe
        cli.standardOutput = stdoutPipe
        try cli.run()
        DispatchQueue.global().async {
            stdinPipe.fileHandleForWriting.write(rawData)
            try? stdinPipe.fileHandleForWriting.close()
        }
        let gzData = stdoutPipe.fileHandleForReading.readDataToEndOfFile()
        cli.waitUntilExit()
        XCTAssertEqual(cli.terminationStatus, 0)
        XCTAssertGreaterThan(rawData.count / max(1, gzData.count), 32, "fixture should compress >32x")

        let pdf = tempDir.appendingPathComponent("table.pdf")
        try Data("%PDF-1.4\n".utf8).write(to: pdf)
        try gzData.write(to: tempDir.appendingPathComponent("table.synctex.gz"))

        guard case .opened(let index) = SyncTeXIndex.open(outputURL: pdf) else {
            return XCTFail("Expected repetitive high-ratio .synctex.gz to open in-process")
        }
        XCTAssertTrue(index.inputLines.contains("./main.tex"))
    }

    /// R18M-08: a long document with dense math needs more than 128 MiB of
    /// parser nodes (a 579-page one 138 MB). It opens, while a cyclic file of
    /// the same size still spends the whole budget and is refused.
    func testDenseMetadataOpensWhileARunawayOfThatSizeIsRefused() throws {
        var repository = URL(fileURLWithPath: #filePath)
        for _ in 0..<5 { repository.deleteLastPathComponent() }
        let tempDir = FileManager.default.temporaryDirectory.appendingPathComponent("synctex-dense-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: tempDir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: tempDir) }

        let dense = tempDir.appendingPathComponent("dense.synctex")
        try Data("""
            SyncTeX Version:1
            Input:1:./main.tex
            Output:pdf
            Magnification:1000
            Unit:1
            X Offset:0
            Y Offset:0
            Content:
            !100
            {1
            [1,1:4736286,4736286:26607616,39321600,0

            """.utf8).write(to: dense)
        let handle = try FileHandle(forWritingTo: dense)
        try handle.seekToEnd()
        let row = "(1,7:4736286,5736286:26607616,655360,0\nx1,7:4736286,5736286\n)\n"
        let rows = Data(String(repeating: row, count: 10_000).utf8)
        for _ in 0..<28 { try handle.write(contentsOf: rows) }
        try handle.write(contentsOf: Data((row.replacingOccurrences(of: "1,7:", with: "1,9:") + "]\n}1\n!10\nPostamble:\nCount:1\n!10\nPost scriptum:\n").utf8))
        try handle.close()
        guard case .opened(let index) = SyncTeXIndex.open(outputURL: tempDir.appendingPathComponent("dense.pdf")) else {
            return XCTFail("Expected dense metadata to open in process")
        }
        XCTAssertTrue(index.view(input: "./main.tex", line: 9, column: 0, outputLabel: "dense.pdf")?.contains("Page:1") == true)

        let runaway = tempDir.appendingPathComponent("runaway.synctex")
        try FileManager.default.copyItem(
            at: repository.appendingPathComponent("Fixtures/synctex/corrupt/cyclic-form-ref/main.synctex"), to: runaway)
        let padding = try FileHandle(forWritingTo: runaway)
        try padding.seekToEnd()
        try padding.write(contentsOf: Data(repeating: 0x0A, count: 24 << 20))
        try padding.close()
        guard case .budgetExceeded = SyncTeXIndex.open(outputURL: tempDir.appendingPathComponent("runaway.pdf")) else {
            return XCTFail("Expected .budgetExceeded for the runaway")
        }
    }

    /// R15M-01: Deeply nested boxes must not overflow the stack during inverse queries.
    func testDeeplyNestedBoxesDoNotOverflowStackOnInverseQuery() throws {
        let tempDir = FileManager.default.temporaryDirectory.appendingPathComponent("synctex-depth-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: tempDir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: tempDir) }

        let depth = 25_000
        var content = """
            SyncTeX Version:1
            Input:1:./main.tex
            Output:pdf
            Magnification:1000
            Unit:1
            X Offset:0
            Y Offset:0
            Content:
            !100
            {1
            """
        content += "\n"
        content += String(repeating: "[1,1:100,100:500,500,0\n", count: depth)
        content += "x1,1:100,100\n"
        content += String(repeating: "]\n", count: depth)
        content += "}\n!10\nPostamble:\nCount:1\n!10\nPost scriptum:\n"

        let pdf = tempDir.appendingPathComponent("deep.pdf")
        try Data("%PDF-1.4\n".utf8).write(to: pdf)
        try Data(content.utf8).write(to: tempDir.appendingPathComponent("deep.synctex"))

        let index = try XCTUnwrap(SyncTeXIndex(outputURL: pdf))
        let result = index.edit(page: 1, x: 1, y: 1, outputLabel: "deep.pdf")
        XCTAssertNotNil(result)
    }

    /// R15M-46: An empty or older plain `.synctex` must not mask a valid `.synctex.gz`.
    func testEmptyOrOlderPlainSyncTeXDoesNotMaskValidGzip() throws {
        var repository = URL(fileURLWithPath: #filePath)
        for _ in 0..<5 { repository.deleteLastPathComponent() }
        let gzFixture = try Data(contentsOf: repository.appendingPathComponent("Fixtures/synctex/corpus/math-tables/main.synctex.gz"))

        let tempDir = FileManager.default.temporaryDirectory.appendingPathComponent("synctex-mask-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: tempDir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: tempDir) }

        let pdf = tempDir.appendingPathComponent("main.pdf")
        let plain = tempDir.appendingPathComponent("main.synctex")
        let gz = tempDir.appendingPathComponent("main.synctex.gz")
        try Data("%PDF-1.4\n".utf8).write(to: pdf)
        try gzFixture.write(to: gz)

        // Case 1: 0-byte plain .synctex beside valid .synctex.gz.
        try Data().write(to: plain)
        XCTAssertEqual(SyncTeXIndex.companionURL(for: pdf), gz)
        let openedOverEmpty = try XCTUnwrap(SyncTeXIndex(outputURL: pdf))
        XCTAssertTrue(openedOverEmpty.inputLines.contains("Input:"))

        // Case 2: Valid but older plain .synctex beside newer valid .synctex.gz.
        let plainText = """
            SyncTeX Version:1
            Input:1:./old.tex
            Output:pdf
            Magnification:1000
            Unit:1
            X Offset:0
            Y Offset:0
            Content:
            !10
            {1
            }
            !10
            Postamble:
            Count:0
            !10
            Post scriptum:
            """
        try Data(plainText.utf8).write(to: plain)
        let olderDate = Date().addingTimeInterval(-60)
        let newerDate = Date()
        try FileManager.default.setAttributes([.modificationDate: olderDate], ofItemAtPath: plain.path)
        try FileManager.default.setAttributes([.modificationDate: newerDate], ofItemAtPath: gz.path)

        XCTAssertEqual(SyncTeXIndex.companionURL(for: pdf), gz)
        let openedOverOlder = try XCTUnwrap(SyncTeXIndex(outputURL: pdf))
        XCTAssertFalse(openedOverOlder.inputLines.contains("./old.tex"))

        // Case 3: Newer valid plain .synctex wins over older .synctex.gz.
        try FileManager.default.setAttributes([.modificationDate: newerDate.addingTimeInterval(10)], ofItemAtPath: plain.path)
        XCTAssertEqual(SyncTeXIndex.companionURL(for: pdf), plain)
        let openedPlain = try XCTUnwrap(SyncTeXIndex(outputURL: pdf))
        XCTAssertTrue(openedPlain.inputLines.contains("./old.tex"))
    }
}
