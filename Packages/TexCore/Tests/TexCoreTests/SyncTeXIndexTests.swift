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

    func testMissingSyncTeXFileYieldsNil() {
        let pdf = FileManager.default.temporaryDirectory
            .appendingPathComponent(UUID().uuidString).appendingPathComponent("main.pdf")
        XCTAssertNil(SyncTeXIndex(outputURL: pdf))
    }
}
