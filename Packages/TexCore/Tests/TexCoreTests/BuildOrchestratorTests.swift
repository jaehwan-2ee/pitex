import BuildCore
import Foundation
import ProjectCore
import XCTest

final class BuildOrchestratorTests: XCTestCase {
    func testSuccessfulMultiPassBuildRunsInOrderAndPublishesOrderedLogs() async throws {
        let fixture = try Fixture()
        let executor = FakeExecutor(behaviors: [
            .success(chunks: [chunk("first\n")], pdf: nil),
            .success(chunks: [chunk("second\n")], pdf: nil),
            .success(chunks: [chunk("third\n")], pdf: Data("%PDF-v1".utf8))
        ])
        let orchestrator = BuildOrchestrator(executor: executor)
        try await orchestrator.select(
            target: fixture.target,
            pipeline: .stages([.init(.pdflatex), .init(.bibtex), .init(.pdflatex)])
        )
        let events = EventRecorder()

        let outcome = try await orchestrator.build(id: try BuildID(rawValue: "multi")) {
            await events.append($0)
        }

        let executables = await executor.executables()
        let logSequences = await events.logSequences()
        let successfulPDF = await orchestrator.successfulPDF()
        XCTAssertEqual(executables, ["pdflatex", "bibtex", "pdflatex"])
        XCTAssertEqual(logSequences, [0, 1, 2])
        XCTAssertEqual(outcome.lifecycle.exitCode, 0)
        XCTAssertEqual(outcome.artifactDisposition, .replacedWithSuccessfulPDF)
        XCTAssertEqual(successfulPDF, Data("%PDF-v1".utf8))
    }

    func testToolMissingFailsClosedWithoutTryingAnotherStage() async throws {
        let fixture = try Fixture()
        let executor = FakeExecutor(behaviors: [.toolMissing("xelatex")])
        let orchestrator = BuildOrchestrator(executor: executor)
        try await orchestrator.select(
            target: fixture.target,
            pipeline: .stages([.init(.xelatex), .init(.pdflatex)])
        )

        await XCTAssertThrowsErrorAsync(
            try await orchestrator.build(id: try BuildID(rawValue: "missing"))
        ) { error in
            guard case BuildOrchestratorError.processError = error else {
                return XCTFail("Unexpected error: \(error)")
            }
        }
        let requestCount = await executor.requestCount()
        XCTAssertEqual(requestCount, 1)
    }

    /// No TeX on PATH: the build must end, failed, with a message that
    /// names the engine, where it was looked for and how to fix it.
    func testMissingEngineEndsTheBuildWithAnActionableMessage() async throws {
        let fixture = try Fixture()
        let orchestrator = BuildOrchestrator(executor: RunnerExecutor(searchPath: "/nonexistent-tex:/also-missing"))
        try await orchestrator.select(target: fixture.target, pipeline: .singlePass(.latexmkXeLaTeX))
        let events = EventRecorder()

        await XCTAssertThrowsErrorAsync(
            try await orchestrator.build(id: try BuildID(rawValue: "no-tex")) { await events.append($0) }
        ) { error in
            XCTAssertEqual(
                error.localizedDescription,
                "No TeX engine found: latexmk, which runs xelatex, is not in /nonexistent-tex, /also-missing. "
                    + "Install MacTeX (https://tug.org/mactex/), or put the engine's full path in the build command."
            )
        }
        let lifecycle = await orchestrator.lastOutcome()?.lifecycle
        guard case .failed = lifecycle else { return XCTFail("Unexpected lifecycle: \(String(describing: lifecycle))") }
        let current = await orchestrator.currentLifecycle()
        XCTAssertNil(current)
    }

    func testUnlaunchableAbsoluteEngineNamesThePath() throws {
        let unusable = FileManager.default.temporaryDirectory.appendingPathComponent("pdflatex-\(UUID().uuidString)")
        try Data().write(to: unusable)
        defer { try? FileManager.default.removeItem(at: unusable) }
        let fix = " Install MacTeX (https://tug.org/mactex/), or put the engine's full path in the build command."
        XCTAssertEqual(
            BuildProcessExecutorError.engineLaunchFailed(
                try DirectCommandPlan(executable: "/missing/pdflatex", arguments: []), searchPath: "", code: ENOENT
            ).localizedDescription,
            "/missing/pdflatex does not exist." + fix
        )
        XCTAssertEqual(
            BuildProcessExecutorError.engineLaunchFailed(
                try DirectCommandPlan(executable: unusable.path, arguments: []), searchPath: "", code: EACCES
            ).localizedDescription,
            "\(unusable.path) is not executable." + fix
        )
        XCTAssertEqual(
            BuildOrchestratorError.processFailed(stage: 0, exitCode: 127).localizedDescription,
            "Build failed (exit 127): a command in the build was not found. See the Build Log."
        )
        XCTAssertTrue(BuildOrchestratorError.processFailed(stage: 0, exitCode: 127).isCommandNotFound)
        XCTAssertFalse(BuildOrchestratorError.processFailed(stage: 0, exitCode: 1).isCommandNotFound)
    }

    func testParserHandlesEveryUTF8AndLineBoundarySplit() throws {
        let root = URL(fileURLWithPath: "/tmp/project")
        let bytes = Array("main.tex:12:4: warning: café 漢字\n".utf8)

        for split in 0...bytes.count {
            var parser = BuildLogParser(projectRoot: root)
            var issues = parser.consume(Data(bytes[..<split]), channel: .standardError)
            issues += parser.consume(Data(bytes[split...]), channel: .standardError)
            issues += parser.finish()
            XCTAssertEqual(issues.count, 1, "split \(split)")
            XCTAssertEqual(issues[0].message, "warning: café 漢字")
            XCTAssertEqual(issues[0].file, "main.tex")
            XCTAssertEqual(issues[0].line, 12)
            XCTAssertEqual(issues[0].column, 3)
            XCTAssertTrue(issues[0].isClickable)
        }
    }

    func testFileLineColumnConvertsFromOneBasedToZeroBased() {
        var parser = BuildLogParser(projectRoot: URL(fileURLWithPath: "/tmp/project"))
        var issues = parser.consume(
            "main.tex:1:1: Undefined control sequence.\nmain.tex:2:4: Undefined control sequence.\nmain.tex:3:0: warning: zero column\n",
            channel: .standardOutput
        )
        issues += parser.finish()
        XCTAssertEqual(issues.count, 3)
        XCTAssertEqual(issues[0].column, 0)
        XCTAssertEqual(issues[0].underlineRange(in: "\\badcmd ok"), 0..<7)
        XCTAssertEqual(issues[1].column, 3)
        XCTAssertEqual(issues[1].underlineRange(in: "ab \\badcmd ok"), 3..<10)
        XCTAssertNil(issues[2].column)
    }

    /// consume() must produce identical records whether the log arrives
    /// whole or chunked at any byte boundary — including splits inside a
    /// multi-byte UTF-8 sequence and between \r and \n.
    func testParserChunkBoundariesNeverChangeRecords() {
        let root = URL(fileURLWithPath: "/tmp/project")
        let log = "(./main.tex\n(./chapters/intro.tex\r\n"
            + "! Undefined control sequence.\r\nl.12 \\bad\r\n"
            + "Overfull \\hbox (12.0pt too wide) at lines 5--6\n"
            + "./main.tex:9:2: warning: café 한국어\n"
            + "Underfull \\vbox detected at line 3\r\n"
            + ")\n"
        var reference = BuildLogParser(projectRoot: root)
        var expected = reference.consume(Data(log.utf8), channel: .standardOutput)
        expected += reference.finish()

        let bytes = Array(log.utf8)
        for size in 1...64 {
            var parser = BuildLogParser(projectRoot: root)
            var issues: [BuildIssueRecord] = []
            var offset = 0
            while offset < bytes.count {
                let end = min(offset + size, bytes.count)
                issues += parser.consume(Data(bytes[offset..<end]), channel: .standardOutput)
                offset = end
            }
            issues += parser.finish()
            XCTAssertEqual(issues, expected, "chunk size \(size)")
        }
    }

    func testParserTracksNestedFilesClassicErrorsWarningsAndControlCharacters() {
        var parser = BuildLogParser(projectRoot: URL(fileURLWithPath: "/work/project"))
        var issues = parser.consume("(./main.tex\n(./chapters/one.tex\n! Undefined control sequence.\nl.27 \\bad\n)\nOverfull \\hbox (2.0pt too wide) at lines 40--41\nWarning--empty journal\u{1B}\n", channel: .standardOutput)
        issues += parser.finish()

        XCTAssertEqual(issues.map(\.severity), [.error, .warning, .warning])
        XCTAssertEqual(issues[0].file, "chapters/one.tex")
        XCTAssertEqual(issues[0].line, 27)
        XCTAssertEqual(issues[1].file, "main.tex")
        XCTAssertEqual(issues[1].line, 40)
        XCTAssertTrue(issues[2].message.contains("\\u{1B}"))
    }

    func testDuplicateIssuesAreEmittedOnce() async throws {
        let fixture = try Fixture()
        let line = chunk("main.tex:3: warning: duplicate\n", channel: .standardError)
        let executor = FakeExecutor(behaviors: [
            .success(chunks: [line, line], pdf: Data("%PDF-1".utf8))
        ])
        let orchestrator = BuildOrchestrator(executor: executor)
        try await orchestrator.select(target: fixture.target, pipeline: .singlePass(.pdflatex))
        let outcome = try await orchestrator.build(id: try BuildID(rawValue: "dedupe"))
        XCTAssertEqual(outcome.issues.count, 1)
    }

    func testCancellationWinsRaceAndProhibitsRemainingPasses() async throws {
        let fixture = try Fixture()
        let executor = FakeExecutor(behaviors: [
            .waitForCancellation(partialPDF: Data("partial".utf8)),
            .success(chunks: [], pdf: Data("must-not-run".utf8))
        ])
        let orchestrator = BuildOrchestrator(executor: executor)
        try await orchestrator.select(
            target: fixture.target,
            pipeline: .stages([.init(.pdflatex), .init(.pdflatex)])
        )
        let id = try BuildID(rawValue: "cancel")
        let task = Task { try await orchestrator.build(id: id) }
        await executor.waitUntilStarted()
        try await orchestrator.cancel(gracePeriodMilliseconds: 0)

        let outcome = try await task.value
        guard case .cancelled = outcome.lifecycle else {
            return XCTFail("Cancellation must win over the child result")
        }
        let requestCount = await executor.requestCount()
        XCTAssertEqual(requestCount, 1)
        XCTAssertFalse(FileManager.default.fileExists(atPath: fixture.outputURL.path))
    }

    /// A cancel from inside the `stageStarted` callback itself wins before
    /// the stage launches — the executor is never invoked at all.
    func testStageStartedCancellationPreventsExecutor() async throws {
        let fixture = try Fixture()
        let executor = FakeExecutor(behaviors: [
            .success(chunks: [], pdf: Data("must-not-run".utf8))
        ])
        let orchestrator = BuildOrchestrator(executor: executor)
        try await orchestrator.select(target: fixture.target, pipeline: .singlePass(.pdflatex))

        let outcome = try await orchestrator.build(id: try BuildID(rawValue: "stage-cancel")) { event in
            if case .stageStarted = event {
                try? await orchestrator.cancel(gracePeriodMilliseconds: 0)
            }
        }

        guard case .cancelled = outcome.lifecycle else {
            return XCTFail("A stageStarted cancel must win before the stage launches")
        }
        let requestCount = await executor.requestCount()
        XCTAssertEqual(requestCount, 0)
        XCTAssertFalse(FileManager.default.fileExists(atPath: fixture.outputURL.path))
    }

    func testPartialPDFCannotReplaceLastSuccessfulPDF() async throws {
        let fixture = try Fixture()
        let executor = FakeExecutor(behaviors: [
            .success(chunks: [], pdf: Data("%PDF-good".utf8)),
            .failure(exitCode: 1, chunks: [], partialPDF: Data("bad".utf8))
        ])
        let orchestrator = BuildOrchestrator(executor: executor)
        try await orchestrator.select(target: fixture.target, pipeline: .singlePass(.pdflatex))
        _ = try await orchestrator.build(id: try BuildID(rawValue: "good"))

        await XCTAssertThrowsErrorAsync(
            try await orchestrator.build(id: try BuildID(rawValue: "bad"))
        ) { error in
            XCTAssertEqual(error as? BuildOrchestratorError, .processFailed(stage: 0, exitCode: 1))
        }
        XCTAssertEqual(try Data(contentsOf: fixture.outputURL), Data("%PDF-good".utf8))
        let successfulPDF = await orchestrator.successfulPDF()
        let failedOutcome = await orchestrator.lastOutcome()
        XCTAssertEqual(successfulPDF, Data("%PDF-good".utf8))
        XCTAssertEqual(
            failedOutcome?.artifactDisposition,
            .preservedLastSuccessfulPDF(partialOutputWasDiscarded: true)
        )
    }

    /// MAC-04: a failed or cancelled build puts back the PDF it found on
    /// disk, not the bytes an earlier build of the same target produced.
    /// That holds for an annotated, a deleted and a replaced PDF over the cap.
    func testAFailedBuildRestoresThePDFAsThisBuildFoundIt() async throws {
        enum Change: CaseIterable { case annotated, deleted, overCap }
        let annotated = Data("%PDF-annotated".utf8)
        let secondRuns: [(String, FakeExecutor.Behavior)] = [
            ("missing", .toolMissing("pdflatex")),
            ("partial", .failure(exitCode: 1, chunks: [], partialPDF: Data("%PDF-partial".utf8))),
            ("cancel", .waitForCancellation(partialPDF: Data("%PDF-partial".utf8))),
        ]
        for (name, behavior) in secondRuns {
            for change in Change.allCases {
                let fixture = try Fixture()
                let executor = FakeExecutor(behaviors: [.success(chunks: [], pdf: Data("%PDF-original".utf8)), behavior])
                let orchestrator = BuildOrchestrator(executor: executor)
                try await orchestrator.select(target: fixture.target, pipeline: .singlePass(.pdflatex))
                _ = try await orchestrator.build(id: try BuildID(rawValue: "first"))
                switch change {
                case .annotated: try annotated.write(to: fixture.outputURL)
                case .deleted: try FileManager.default.removeItem(at: fixture.outputURL)
                case .overCap: try writeOversizedPDF(at: fixture.outputURL, head: Data("%PDF-big".utf8))
                }

                let second = Task { try await orchestrator.build(id: try BuildID(rawValue: "second")) }
                if case .waitForCancellation = behavior {
                    await executor.waitUntilStarted()
                    try await orchestrator.cancel(gracePeriodMilliseconds: 0)
                }
                _ = try? await second.value

                let label = "\(name), \(change)"
                switch change {
                case .annotated:
                    XCTAssertEqual(try Data(contentsOf: fixture.outputURL), annotated, label)
                case .deleted:
                    XCTAssertFalse(FileManager.default.fileExists(atPath: fixture.outputURL.path), label)
                case .overCap:
                    XCTAssertEqual(try head(of: fixture.outputURL), Data("%PDF-big".utf8), label)
                    XCTAssertEqual(try fileSize(fixture.outputURL), UInt64(BuildOrchestrator.maxBuildPDFBytes + 1), label)
                }
                XCTAssertEqual(try restoreFiles(next: fixture.outputURL), [], label)
                let successfulPDF = await orchestrator.successfulPDF()
                XCTAssertEqual(successfulPDF, Data("%PDF-original".utf8), label)
            }
        }
    }

    func testCustomLoginShellCommandIsAuthoritativeAndRunsExactlyOnce() async throws {
        let fixture = try Fixture()
        let authority = try ShellAuthority(
            source: .userConfiguration,
            approvedByUser: true,
            disclosure: "Test-approved custom build"
        )
        let command = try LoginShellCommandPlan(
            shellExecutable: "/bin/sh",
            command: "printf custom",
            authority: authority
        )
        let executor = FakeExecutor(behaviors: [
            .success(chunks: [], pdf: Data("%PDF-custom".utf8))
        ])
        let orchestrator = BuildOrchestrator(executor: executor)
        try await orchestrator.select(target: fixture.target, pipeline: .custom(command))

        _ = try await orchestrator.build(id: try BuildID(rawValue: "custom"))

        let requestCount = await executor.requestCount()
        let shellCommands = await executor.shellCommands()
        let executables = await executor.executables()
        XCTAssertEqual(requestCount, 1)
        XCTAssertEqual(shellCommands, ["printf custom"])
        XCTAssertEqual(executables, [])
    }

    func testCleanupOnlyRemovesDeclaredGeneratedChildren() async throws {
        let fixture = try Fixture(extraGenerated: ["main.aux", "build"])
        try Data("aux".utf8).write(to: fixture.root.appendingPathComponent("main.aux"))
        try FileManager.default.createDirectory(
            at: fixture.root.appendingPathComponent("build"),
            withIntermediateDirectories: false
        )
        let executor = FakeExecutor(behaviors: [])
        let orchestrator = BuildOrchestrator(executor: executor)
        try await orchestrator.select(target: fixture.target, pipeline: .singlePass(.pdflatex))

        let removed = try await orchestrator.cleanup(.removeKnownAuxiliaryFiles(["main.aux"]))
        XCTAssertEqual(removed, ["main.aux"])
        await XCTAssertThrowsErrorAsync(
            try await orchestrator.cleanup(.removeKnownAuxiliaryFiles(["main.tex"]))
        ) { error in
            XCTAssertEqual(error as? BuildOrchestratorError, .undeclaredGeneratedPath("main.tex"))
        }
        await XCTAssertThrowsErrorAsync(
            try await orchestrator.cleanup(.removeKnownAuxiliaryFiles(["../outside.aux"]))
        ) { error in
            XCTAssertEqual(error as? BuildOrchestratorError, .pathTraversal("../outside.aux"))
        }
        XCTAssertTrue(FileManager.default.fileExists(atPath: fixture.sourceURL.path))
    }

    func testTargetRejectsTraversalAbsolutePathsAndSourceContainingBuildDirectory() throws {
        let root = URL(fileURLWithPath: "/tmp/project")
        XCTAssertThrowsError(try BuildTarget(
            projectRoot: root,
            sourcePath: "../main.tex",
            outputPDFPath: "main.pdf",
            declaredGeneratedPaths: ["main.pdf"]
        ))
        XCTAssertThrowsError(try BuildTarget(
            projectRoot: root,
            sourcePath: "main.tex",
            outputPDFPath: "/tmp/main.pdf",
            declaredGeneratedPaths: ["/tmp/main.pdf"]
        ))
        XCTAssertThrowsError(try BuildTarget(
            projectRoot: root,
            sourcePath: "build/main.tex",
            outputPDFPath: "build/main.pdf",
            declaredGeneratedPaths: ["build", "build/main.pdf"],
            buildDirectoryPath: "build"
        ))
    }

    func testLiveTargetPassesRelativeOutputPathsToEveryTool() async throws {
        let fixture = try Fixture(liveSourcePath: "manuscript/main.tex")
        let executor = FakeExecutor(
            behaviors: [
                .success(chunks: [], pdf: nil),
                .success(chunks: [], pdf: nil),
                .success(chunks: [], pdf: Data("%PDF-1".utf8)),
            ],
            pdfPath: ".pitex-live/manuscript/main/main.pdf"
        )
        let orchestrator = BuildOrchestrator(executor: executor)
        try await orchestrator.select(
            target: fixture.target,
            pipeline: .stages([.init(.latexmk), .init(.pdflatex), .init(.bibtex)])
        )

        _ = try await orchestrator.build(id: try BuildID(rawValue: "live-args"))

        let arguments = await executor.directArguments()
        // latexmk -cd enters manuscript/, so -outdir climbs back out with
        // a relative path that also works on a remote host.
        XCTAssertEqual(arguments[0], [
            "-pdf", "-cd", "-synctex=1", "-interaction=nonstopmode",
            "-file-line-error", "-outdir=../.pitex-live/manuscript/main",
            "manuscript/main.tex",
        ])
        XCTAssertEqual(arguments[1], [
            "-synctex=1", "-interaction=nonstopmode", "-file-line-error",
            "-output-directory=.pitex-live/manuscript/main",
            "manuscript/main.tex",
        ])
        XCTAssertEqual(arguments[2], [".pitex-live/manuscript/main/main"])
    }

    /// GAP-12: Stop on first error reaches the engines as an argv word:
    /// -halt-on-error for a direct engine, -latexoption for latexmk.
    func testHaltOnErrorReachesDirectEnginesAndTheDefaultLatexmkPreset() async throws {
        let fixture = try Fixture()
        let executor = FakeExecutor(behaviors: [
            .success(chunks: [], pdf: nil),
            .success(chunks: [], pdf: Data("%PDF-1".utf8)),
        ])
        let orchestrator = BuildOrchestrator(executor: executor)
        let options = EngineOptions(haltOnError: true)
        try await orchestrator.select(
            target: fixture.target,
            pipeline: .stages([.init(.xelatex, options: options), .init(.latexmkXeLaTeX, options: options)])
        )

        _ = try await orchestrator.build(id: try BuildID(rawValue: "option-args"))

        let arguments = await executor.directArguments()
        XCTAssertEqual(arguments[0], [
            "-synctex=1", "-interaction=nonstopmode", "-file-line-error", "-halt-on-error", "main.tex",
        ])
        XCTAssertEqual(arguments[1], [
            "-pdfxe", "-cd", "-synctex=1", "-interaction=nonstopmode", "-file-line-error",
            "-latexoption=-halt-on-error", "main.tex",
        ])
    }

    /// GAP-15: an issue underlines its word from the column (a `\ref` key up
    /// to the brace), or its line's text without the indentation when no
    /// column is known; a blank line gets none. Same table as
    /// `issues_underline_their_word_or_their_line` (Rust, char units).
    func testIssuesUnderlineTheirWordOrTheirLine() {
        func issue(_ column: Int?) -> BuildIssueRecord {
            BuildIssueRecord(sequence: 0, severity: .warning, message: "m", file: "main.tex", line: 1, column: column)
        }
        let line = "  See \\ref{sec:intro, sec:b} here.  "
        let key = line.distance(from: line.startIndex, to: line.range(of: "sec:intro")!.lowerBound)
        let trimmed = line.trimmingCharacters(in: .whitespaces).utf16.count + 2
        XCTAssertEqual(issue(key).underlineRange(in: line), key..<(key + "sec:intro".utf16.count))
        XCTAssertEqual(issue(nil).underlineRange(in: line), 2..<trimmed)
        XCTAssertEqual(issue(0).underlineRange(in: line), 2..<trimmed, "a column on a space falls back")
        XCTAssertEqual(issue(999).underlineRange(in: line), 2..<trimmed)
        XCTAssertNil(issue(nil).underlineRange(in: " \t "))
        XCTAssertEqual(issue(2).underlineRange(in: "😀x}"), 2..<3, "columns count UTF-16 units")
        XCTAssertEqual(issue(4).underlineRange(in: "See \\ref{alpha}."), 4..<15, "a command keeps its brace")
    }

    /// GAP-15: Overfull and Underfull boxes get their own Issues filter
    /// chip, and the Build Log filter keeps the matching lines.
    func testBadBoxesAndTheBuildLogFilter() {
        func issue(_ message: String) -> BuildIssueRecord {
            BuildIssueRecord(sequence: 0, severity: .warning, message: message)
        }
        XCTAssertTrue(issue("Overfull \\hbox (12.3pt too wide) in paragraph at lines 3--4").isBadBox)
        XCTAssertTrue(issue("Underfull \\vbox (badness 10000) has occurred while \\output is active").isBadBox)
        XCTAssertFalse(issue("Package natbib Warning: Citation `foo' undefined").isBadBox)
        XCTAssertFalse(issue("LaTeX Warning: Reference `sec:x' on page 1 undefined").isBadBox)
        // The log parser files a \vbox the same way it files a \hbox.
        var parser = BuildLogParser(projectRoot: URL(fileURLWithPath: "/work/project"))
        let parsed = parser.consume(Data("(./main.tex\nUnderfull \\vbox (badness 10000) has occurred while \\output is active\n)\n".utf8),
                                    channel: .standardOutput) + parser.finish()
        XCTAssertEqual(parsed.map(\.severity), [.warning])
        XCTAssertEqual(parsed.map(\.isBadBox), [true])

        let log = "This is pdfTeX\n! Undefined control sequence.\nl.4 First \\undefinedone\nOverfull \\hbox (1pt too wide)\n"
        XCTAssertEqual(BuildLogParser.lines(of: log, matching: ""), log)
        XCTAssertEqual(BuildLogParser.lines(of: log, matching: "undefined"), "! Undefined control sequence.\nl.4 First \\undefinedone")
        XCTAssertEqual(BuildLogParser.lines(of: log, matching: "HBOX"), "Overfull \\hbox (1pt too wide)")
        XCTAssertEqual(BuildLogParser.lines(of: log, matching: "absent"), "")
    }

    /// A growing log filtered piece by piece reads like the whole log filtered.
    func testIncrementalLogFilterMatchesAFullFilter() {
        var seed: UInt64 = 11
        func random(_ bound: Int) -> Int {
            seed = seed &* 6364136223846793005 &+ 1442695040888963407
            return Int((seed >> 33) % UInt64(bound))
        }
        let pieces = ["Warn", "warning", "\n", "x", "ok\n", "\n\n", "한 warn", "WARNing\n"]
        for _ in 0..<50 {
            var filter = BuildLogParser.Filter()
            var log = ""
            var query = "warn"
            for step in 0..<40 {
                if random(10) == 0 { log = String(log.suffix(random(log.count + 1))) }
                if step == 20 { query = "ok" }
                log += pieces[random(pieces.count)]
                XCTAssertEqual(filter.lines(of: log, matching: query), BuildLogParser.lines(of: log, matching: query), log)
                XCTAssertEqual(filter.lines(of: log, matching: ""), log)
            }
        }
    }

    /// GAP-10: magic comments pick the engine, the BibTeX, the spelling
    /// dictionary and shell escape; unknown values never reach a plan.
    func testMagicCommentsParseOnlyKnownValues() {
        let header = """
            % !TeX TS-program = XeLaTeX
            %!BIB program = upbibtex
            % !TEX spellcheck = en_GB
            % !TEX options = -synctex=1 --shell-escape
            % !TEX program = lualatex
            \\documentclass{article}
            """
        XCTAssertEqual(TeXMagicComments.parse(header), TeXMagicComments(
            engine: .latexmkXeLaTeX, bibProgram: "upbibtex", spellcheck: "en_GB", shellEscape: true))
        XCTAssertEqual(TeXMagicComments.parse("% !TEX program = pdflatex\n").engine, .latexmk)
        XCTAssertEqual(TeXMagicComments.parse("% !TEX program = rm -rf /\n% !BIB program = sh -c x\n% !TEX spellcheck = ../../x\n"),
                       TeXMagicComments())
        XCTAssertEqual(TeXMagicComments.parse("Text % !TEX program = xelatex\n"), TeXMagicComments(), "only a comment line counts")
        XCTAssertFalse(TeXMagicComments.parse("% !TEX options = -shell-restricted\n").shellEscape)
        // Only a space or a tab separates the key's words, and only a newline ends a line, on every platform.
        XCTAssertEqual(TeXMagicComments.parse("% !TEX\u{a0}program = xelatex\n"), TeXMagicComments())
        XCTAssertEqual(TeXMagicComments.parse("x\u{2028}% !TEX options = --shell-escape\n"), TeXMagicComments())
        XCTAssertNil(EngineOptions(bibProgram: "biber").bibProgram, "latexmk picks biber itself")
        XCTAssertNil(EngineOptions(bibProgram: "make").bibProgram)
        // The editor reads `% !TEX spellcheck` from the first 20 lines only.
        XCTAssertEqual(TeXMagicComments.parseHeader(String(repeating: "x\n", count: 19) + "% !TEX spellcheck = de\n").spellcheck, "de")
        XCTAssertNil(TeXMagicComments.parseHeader(String(repeating: "x\n", count: 20) + "% !TEX spellcheck = de\n").spellcheck)
        // A CRLF document counts lines the same way.
        XCTAssertEqual(TeXMagicComments.parseHeader(String(repeating: "x\r\n", count: 19) + "% !TEX spellcheck = de\r\n").spellcheck, "de")
        XCTAssertNil(TeXMagicComments.parseHeader(String(repeating: "x\r\n", count: 20) + "% !TEX spellcheck = de\r\n").spellcheck)
    }

    /// R11M-37: a lone CR ends a line, as TeX reads it, so a file saved
    /// with CR line breaks picks its engine too.
    func testMagicCommentsReadAFileWithCarriageReturnLineBreaks() {
        let header = "% !TeX program = lualatex\r% !BIB program = biber\r\\documentclass{article}\r"
        XCTAssertEqual(TeXMagicComments.parse(header), TeXMagicComments(engine: .latexmkLuaLaTeX, bibProgram: "biber"))
        XCTAssertEqual(TeXMagicComments.parseHeader(header).engine, .latexmkLuaLaTeX)
        XCTAssertEqual(TeXMagicComments.parseHeader(String(repeating: "x\r", count: 19) + "% !TEX spellcheck = de\r").spellcheck, "de")
        XCTAssertNil(TeXMagicComments.parseHeader(String(repeating: "x\r", count: 20) + "% !TEX spellcheck = de\r").spellcheck)
    }

    /// GAP-10: shell escape and the BibTeX program reach latexmk as argv words.
    func testShellEscapeAndBibProgramReachLatexmkAsArgvWords() async throws {
        let fixture = try Fixture()
        let executor = FakeExecutor(behaviors: [
            .success(chunks: [], pdf: nil),
            .success(chunks: [], pdf: Data("%PDF-1".utf8)),
        ])
        let orchestrator = BuildOrchestrator(executor: executor)
        let options = EngineOptions(shellEscape: true, bibProgram: "upbibtex")
        try await orchestrator.select(
            target: fixture.target,
            pipeline: .stages([.init(.pdflatex, options: options), .init(.latexmkXeLaTeX, options: options)])
        )

        _ = try await orchestrator.build(id: try BuildID(rawValue: "magic-args"))

        let arguments = await executor.directArguments()
        XCTAssertEqual(arguments[0], [
            "-synctex=1", "-interaction=nonstopmode", "-file-line-error", "-shell-escape", "main.tex",
        ])
        XCTAssertEqual(arguments[1], [
            "-pdfxe", "-cd", "-synctex=1", "-interaction=nonstopmode", "-file-line-error",
            "-latexoption=-shell-escape", "-e", "$bibtex=q/upbibtex %O %S/", "main.tex",
        ])
    }

    func testUnsetBuildDirectoryKeepsExistingArguments() async throws {
        let fixture = try Fixture()
        let executor = FakeExecutor(behaviors: [
            .success(chunks: [], pdf: nil),
            .success(chunks: [], pdf: nil),
            .success(chunks: [], pdf: Data("%PDF-1".utf8)),
        ])
        let orchestrator = BuildOrchestrator(executor: executor)
        try await orchestrator.select(
            target: fixture.target,
            pipeline: .stages([.init(.pdflatex), .init(.latexmk), .init(.bibtex)])
        )

        _ = try await orchestrator.build(id: try BuildID(rawValue: "plain-args"))

        let arguments = await executor.directArguments()
        XCTAssertEqual(arguments[0], [
            "-synctex=1", "-interaction=nonstopmode", "-file-line-error", "main.tex",
        ])
        XCTAssertEqual(arguments[1], [
            "-pdf", "-cd", "-synctex=1", "-interaction=nonstopmode",
            "-file-line-error", "main.tex",
        ])
        XCTAssertEqual(arguments[2], ["main"])
    }

    func testLiveBuildIsolatesOutputsAndMirrorsOnlyTeXSubdirectories() async throws {
        let fixture = try Fixture(liveSourcePath: "manuscript/main.tex")
        let fileManager = FileManager.default
        // A chapter that needs an aux directory under the output root.
        try fileManager.createDirectory(
            at: fixture.resolved("manuscript/chapters"),
            withIntermediateDirectories: true
        )
        try Data("chapter".utf8).write(to: fixture.resolved("manuscript/chapters/chapter.tex"))
        // Non-TeX content and a dependency cache must not be mirrored.
        try fileManager.createDirectory(
            at: fixture.resolved("manuscript/assets"),
            withIntermediateDirectories: true
        )
        try Data("png".utf8).write(to: fixture.resolved("manuscript/assets/logo.png"))
        try fileManager.createDirectory(
            at: fixture.resolved("node_modules/pkg"),
            withIntermediateDirectories: true
        )
        try Data("vendored".utf8).write(to: fixture.resolved("node_modules/pkg/x.tex"))
        // A manual PDF beside the source is left untouched.
        let manualPDF = fixture.resolved("manuscript/main.pdf")
        try Data("manual".utf8).write(to: manualPDF)

        let executor = FakeExecutor(
            behaviors: [.success(chunks: [], pdf: Data("%PDF-live".utf8))],
            pdfPath: ".pitex-live/manuscript/main/main.pdf"
        )
        let orchestrator = BuildOrchestrator(executor: executor)
        try await orchestrator.select(target: fixture.target, pipeline: .singlePass(.latexmk))

        let outcome = try await orchestrator.build(id: try BuildID(rawValue: "live"))

        XCTAssertEqual(outcome.artifactDisposition, .replacedWithSuccessfulPDF)
        let output = fixture.resolved(".pitex-live/manuscript/main")
        XCTAssertEqual(try Data(contentsOf: output.appendingPathComponent("main.pdf")), Data("%PDF-live".utf8))
        // Mirrored for latexmk's -cd view and for engines at the root.
        XCTAssertTrue(fileManager.fileExists(atPath: output.appendingPathComponent("chapters").path))
        XCTAssertTrue(fileManager.fileExists(atPath: output.appendingPathComponent("manuscript/chapters").path))
        XCTAssertFalse(fileManager.fileExists(atPath: output.appendingPathComponent("assets").path))
        XCTAssertFalse(fileManager.fileExists(atPath: output.appendingPathComponent("manuscript/assets").path))
        XCTAssertFalse(fileManager.fileExists(atPath: output.appendingPathComponent("node_modules").path))
        XCTAssertEqual(try Data(contentsOf: manualPDF), Data("manual".utf8))
        // Git never lists the live output, so a Commit that stages everything cannot sweep it in.
        func git(_ arguments: [String]) throws -> String {
            let process = Process()
            let pipe = Pipe()
            process.executableURL = URL(fileURLWithPath: "/usr/bin/env")
            process.arguments = ["git"] + arguments
            process.currentDirectoryURL = fixture.target.projectRoot
            process.standardOutput = pipe
            try process.run()
            let data = pipe.fileHandleForReading.readDataToEndOfFile()
            process.waitUntilExit()
            XCTAssertEqual(process.terminationStatus, 0)
            return String(decoding: data, as: UTF8.self)
        }
        _ = try git(["init", "-q"])
        let status = try git(["status", "--porcelain", "--untracked-files=all"])
        XCTAssertFalse(status.contains(".pitex-live"), status)
        XCTAssertTrue(status.contains("manuscript/main.tex"), status)
    }

    func testOutputChildSymlinkEscapeIsRejected() async throws {
        let fixture = try Fixture(liveSourcePath: "manuscript/main.tex")
        let fileManager = FileManager.default
        try fileManager.createDirectory(
            at: fixture.resolved("manuscript/chapters"),
            withIntermediateDirectories: true
        )
        try Data("chapter".utf8).write(to: fixture.resolved("manuscript/chapters/chapter.tex"))
        let output = fixture.resolved(".pitex-live/manuscript/main")
        try fileManager.createDirectory(at: output, withIntermediateDirectories: true)
        let escape = fileManager.temporaryDirectory
            .appendingPathComponent("escape-\(UUID().uuidString)")
        try fileManager.createDirectory(at: escape, withIntermediateDirectories: false)
        defer { try? fileManager.removeItem(at: escape) }
        try fileManager.createSymbolicLink(
            atPath: output.appendingPathComponent("chapters").path,
            withDestinationPath: escape.path
        )

        let executor = FakeExecutor(behaviors: [.success(chunks: [], pdf: Data("%PDF-1".utf8))])
        let orchestrator = BuildOrchestrator(executor: executor)
        try await orchestrator.select(target: fixture.target, pipeline: .singlePass(.pdflatex))

        await XCTAssertThrowsErrorAsync(
            try await orchestrator.build(id: try BuildID(rawValue: "escape"))
        ) { error in
            XCTAssertEqual(error as? BuildOrchestratorError, .pathTraversal("chapters"))
        }
        let requestCount = await executor.requestCount()
        XCTAssertEqual(requestCount, 0)
        XCTAssertEqual(try fileManager.contentsOfDirectory(atPath: escape.path), [])
    }

    func testOutputRootSymlinkRedirectIsRejectedAndManualPDFSurvives() async throws {
        let fixture = try Fixture(liveSourcePath: "manuscript/main.tex")
        let fileManager = FileManager.default
        let manualPDF = fixture.resolved("manuscript/main.pdf")
        try Data("manual".utf8).write(to: manualPDF)
        try fileManager.createDirectory(
            at: fixture.resolved(".pitex-live/manuscript"),
            withIntermediateDirectories: true
        )
        // An in-project redirect: .pitex-live/manuscript/main -> manuscript.
        try fileManager.createSymbolicLink(
            atPath: fixture.resolved(".pitex-live/manuscript/main").path,
            withDestinationPath: fixture.resolved("manuscript").path
        )

        let executor = FakeExecutor(behaviors: [.success(chunks: [], pdf: Data("%PDF-1".utf8))])
        let orchestrator = BuildOrchestrator(executor: executor)
        try await orchestrator.select(target: fixture.target, pipeline: .singlePass(.pdflatex))

        await XCTAssertThrowsErrorAsync(
            try await orchestrator.build(id: try BuildID(rawValue: "redirect"))
        ) { error in
            XCTAssertEqual(
                error as? BuildOrchestratorError,
                .pathTraversal(".pitex-live/manuscript/main")
            )
        }
        let requestCount = await executor.requestCount()
        XCTAssertEqual(requestCount, 0)
        XCTAssertEqual(try Data(contentsOf: manualPDF), Data("manual".utf8))
    }

    /// R12M-23: the folders an earlier build made keep their spelling when a
    /// source folder or the main file is renamed only in letter case.
    func testARenameInLetterCaseOnlyKeepsLiveBuildsWorking() async throws {
        let fixture = try Fixture(liveSourcePath: "main.tex")
        defer { try? FileManager.default.removeItem(at: fixture.root) }
        guard FileManager.default.fileExists(atPath: fixture.resolved("MAIN.tex").path) else { throw XCTSkip("the disk tells letter case apart") }
        try FileManager.default.createDirectory(at: fixture.resolved("Chapters"), withIntermediateDirectories: true)
        try Data("chapter".utf8).write(to: fixture.resolved("Chapters/one.tex"))
        func build(_ target: BuildTarget) async throws -> BuildArtifactDisposition {
            let orchestrator = BuildOrchestrator(executor: FakeExecutor(
                behaviors: [.success(chunks: [], pdf: Data("%PDF-live".utf8))], pdfPath: target.outputPDFPath
            ))
            try await orchestrator.select(target: target, pipeline: .singlePass(.latexmk))
            return try await orchestrator.build(id: try BuildID(rawValue: "case")).artifactDisposition
        }
        let first = try await build(fixture.target)
        XCTAssertEqual(first, .replacedWithSuccessfulPDF)
        XCTAssertEqual(rename(fixture.resolved("Chapters").path, fixture.resolved("chapters").path), 0)
        XCTAssertEqual(rename(fixture.resolved("main.tex").path, fixture.resolved("Main.tex").path), 0)
        let renamed = try await build(try BuildTarget.live(projectRoot: fixture.root, sourcePath: "Main.tex"))
        XCTAssertEqual(renamed, .replacedWithSuccessfulPDF)
    }

    func testBuildDirectorySetupFailureClearsActiveForRetry() async throws {
        let fixture = try Fixture(liveSourcePath: "manuscript/main.tex")
        // A regular file where a directory must be created.
        try Data("blocker".utf8).write(to: fixture.resolved(".pitex-live"))

        let executor = FakeExecutor(
            behaviors: [.success(chunks: [], pdf: Data("%PDF-1".utf8))],
            pdfPath: ".pitex-live/manuscript/main/main.pdf"
        )
        let orchestrator = BuildOrchestrator(executor: executor)
        try await orchestrator.select(target: fixture.target, pipeline: .singlePass(.pdflatex))

        await XCTAssertThrowsErrorAsync(
            try await orchestrator.build(id: try BuildID(rawValue: "blocked"))
        )
        let failedOutcome = await orchestrator.lastOutcome()
        XCTAssertEqual(failedOutcome?.artifactDisposition, .noPDF(partialOutputWasDiscarded: false))

        try FileManager.default.removeItem(at: fixture.resolved(".pitex-live"))
        let outcome = try await orchestrator.build(id: try BuildID(rawValue: "retry"))
        XCTAssertEqual(outcome.artifactDisposition, .replacedWithSuccessfulPDF)
    }

    func testAPDFOverTheCapStaysOnDiskAndTheBuildSucceeds() async throws {
        let fixture = try Fixture()
        try writeOversizedPDF(at: fixture.outputURL)
        let orchestrator = BuildOrchestrator(executor: FakeExecutor(behaviors: [.success(chunks: [], pdf: nil)]))
        try await orchestrator.select(target: fixture.target, pipeline: .singlePass(.pdflatex))

        let outcome = try await orchestrator.build(id: try BuildID(rawValue: "huge"))

        XCTAssertEqual(outcome.lifecycle.exitCode, 0)
        XCTAssertEqual(try fileSize(fixture.outputURL), UInt64(BuildOrchestrator.maxBuildPDFBytes + 1))
        let successfulPDF = await orchestrator.successfulPDF()
        // MAC-08: no bytes for an over-cap PDF, which is what sends the preview to the size note.
        XCTAssertNil(successfulPDF)
        XCTAssertEqual(BuildOrchestrator.tooLargeToPreview("main.pdf"), "main.pdf is larger than 50 MB, too large to preview.")
        XCTAssertEqual(try restoreFiles(next: fixture.outputURL), [])
    }

    func testAFailedBuildRestoresAPDFOverTheCap() async throws {
        let fixture = try Fixture()
        try writeOversizedPDF(at: fixture.outputURL, head: Data("ORIGINAL".utf8))
        let orchestrator = BuildOrchestrator(executor: FakeExecutor(behaviors: [
            .failure(exitCode: 1, chunks: [], partialPDF: Data("replaced".utf8))
        ]))
        try await orchestrator.select(target: fixture.target, pipeline: .singlePass(.pdflatex))

        await XCTAssertThrowsErrorAsync(try await orchestrator.build(id: try BuildID(rawValue: "huge-restore")))

        let restored = try FileHandle(forReadingFrom: fixture.outputURL)
        defer { try? restored.close() }
        XCTAssertEqual(try restored.read(upToCount: 8), Data("ORIGINAL".utf8))
        XCTAssertEqual(try fileSize(fixture.outputURL), UInt64(BuildOrchestrator.maxBuildPDFBytes + 1))
        XCTAssertEqual(try restoreFiles(next: fixture.outputURL), [])
    }

    func testAFailedBuildLeavesAPDFOverTheCapOnDisk() async throws {
        let fixture = try Fixture()
        try writeOversizedPDF(at: fixture.outputURL)
        let orchestrator = BuildOrchestrator(executor: FakeExecutor(behaviors: [
            .failure(exitCode: 1, chunks: [], partialPDF: nil)
        ]))
        try await orchestrator.select(target: fixture.target, pipeline: .singlePass(.pdflatex))

        await XCTAssertThrowsErrorAsync(try await orchestrator.build(id: try BuildID(rawValue: "huge-fail")))

        XCTAssertEqual(try fileSize(fixture.outputURL), UInt64(BuildOrchestrator.maxBuildPDFBytes + 1))
        XCTAssertEqual(try restoreFiles(next: fixture.outputURL), [])
    }

    /// MAC-10 class: a PDF whose name is near the 255-byte limit still gets
    /// its backup, and a failed build puts it back, over the cap or under it.
    func testAFailedBuildRestoresAPDFWithALongName() async throws {
        let stem = String(repeating: "a", count: 251)
        for oversized in [true, false] {
            let fixture = try Fixture()
            try Data("source".utf8).write(to: fixture.root.appendingPathComponent("\(stem).tex"))
            let target = try BuildTarget(
                projectRoot: fixture.root,
                sourcePath: "\(stem).tex",
                outputPDFPath: "\(stem).pdf",
                declaredGeneratedPaths: ["\(stem).pdf"]
            )
            let output = target.projectRoot.appendingPathComponent("\(stem).pdf")
            if oversized {
                try writeOversizedPDF(at: output, head: Data("ORIGINAL".utf8))
            } else {
                try Data("ORIGINAL".utf8).write(to: output)
            }
            let orchestrator = BuildOrchestrator(executor: FakeExecutor(behaviors: [
                .failure(exitCode: 1, chunks: [], partialPDF: nil)
            ]))
            try await orchestrator.select(target: target, pipeline: .singlePass(.pdflatex))

            await XCTAssertThrowsErrorAsync(try await orchestrator.build(id: try BuildID(rawValue: "long")) { event in
                guard case .stageStarted = event else { return }
                try? Data("replaced".utf8).write(to: output)
            }) { XCTAssertEqual($0 as? BuildOrchestratorError, .processFailed(stage: 0, exitCode: 1)) }

            XCTAssertEqual(try head(of: output), Data("ORIGINAL".utf8), "oversized: \(oversized)")
            XCTAssertEqual(try restoreFiles(next: output), [], "oversized: \(oversized)")
        }
    }

    /// A restore that fails keeps its backup, and the next build moves it
    /// back before it backs anything up.
    func testABuildFinishesARestoreThatNeverFinished() async throws {
        let fixture = try Fixture()
        let output = fixture.outputURL
        try writeOversizedPDF(at: output, head: Data("ORIGINAL".utf8))
        let orchestrator = BuildOrchestrator(executor: FakeExecutor(behaviors: [
            .failure(exitCode: 1, chunks: [], partialPDF: nil),
            .failure(exitCode: 1, chunks: [], partialPDF: Data("replaced".utf8)),
        ]))
        try await orchestrator.select(target: fixture.target, pipeline: .singlePass(.pdflatex))

        // The engine rewrites the PDF in place, then its folder turns read-only,
        // so the backup cannot be renamed back.
        let folder = output.deletingLastPathComponent()
        await XCTAssertThrowsErrorAsync(try await orchestrator.build(id: try BuildID(rawValue: "blocked")) { event in
            guard case .stageStarted = event else { return }
            try? Data("replaced".utf8).write(to: output)
            try? FileManager.default.setAttributes([.posixPermissions: 0o555], ofItemAtPath: folder.path)
        }) { XCTAssertEqual($0 as? BuildOrchestratorError, .artifactRestorationFailed) }
        let backup = folder.appendingPathComponent(try XCTUnwrap(try restoreFiles(next: output).first))
        XCTAssertEqual(try head(of: backup), Data("ORIGINAL".utf8))

        // Still blocked: the build fails before it touches the backup.
        await XCTAssertThrowsErrorAsync(try await orchestrator.build(id: try BuildID(rawValue: "still-blocked")))
        XCTAssertEqual(try head(of: backup), Data("ORIGINAL".utf8))

        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: folder.path)
        await XCTAssertThrowsErrorAsync(try await orchestrator.build(id: try BuildID(rawValue: "unblocked")))
        XCTAssertEqual(try head(of: output), Data("ORIGINAL".utf8))
        XCTAssertEqual(try fileSize(output), UInt64(BuildOrchestrator.maxBuildPDFBytes + 1))
        XCTAssertEqual(try restoreFiles(next: output), [])
    }

    /// MAC-01, MAC-04: while a build runs, something other than the build
    /// replaces its output: a folder holding notes, a link to a file
    /// elsewhere, or a PDF another program saved atomically. When the build
    /// fails or is cancelled the replacement stays exactly as it is, the PDF
    /// from before the build is kept beside it, and the error says so. The
    /// same holds for an executor that renames its own outputs into place
    /// (a remote build, R5M-02): only what it placed is its own.
    func testAReplacementTheBuildDidNotWriteSurvivesAFailedBuild() async throws {
        enum Replacement: CaseIterable { case folder, link, savedPDF }
        enum Run: CaseIterable { case failure, cancel }
        let original = Data("%PDF-original".utf8)
        let edited = Data("%PDF-edited-by-other".utf8)
        for replacement in Replacement.allCases {
            for oversized in [false, true] {
                for (run, writes) in Run.allCases.flatMap({ run in [FakeExecutor.Writes.inPlace, .placed].map { (run, $0) } }) {
                    let label = "\(replacement), oversized: \(oversized), \(run), \(writes)"
                    let fixture = try Fixture()
                    defer { try? FileManager.default.removeItem(at: fixture.root) }
                    let output = fixture.outputURL
                    if oversized { try writeOversizedPDF(at: output, head: original) } else { try original.write(to: output) }
                    let elsewhere = fixture.root.appendingPathComponent("elsewhere.pdf")
                    try Data("elsewhere".utf8).write(to: elsewhere)
                    let replace: @Sendable () -> Void = {
                        let moved = fixture.root.appendingPathComponent("moved-away.pdf")
                        switch replacement {
                        case .folder:
                            try? FileManager.default.moveItem(at: output, to: moved)
                            try? FileManager.default.createDirectory(at: output, withIntermediateDirectories: false)
                            try? Data("notes".utf8).write(to: output.appendingPathComponent("notes.txt"))
                        case .link:
                            try? FileManager.default.moveItem(at: output, to: moved)
                            try? FileManager.default.createSymbolicLink(at: output, withDestinationURL: elsewhere)
                        case .savedPDF:
                            // A safe save: a new file renamed over the old one.
                            try? edited.write(to: output, options: .atomic)
                        }
                    }
                    let executor = FakeExecutor(behaviors: [
                        run == .failure ? .failure(exitCode: 1, chunks: [], partialPDF: nil) : .waitForCancellation(partialPDF: nil),
                    ], writes: writes)
                    let orchestrator = BuildOrchestrator(executor: executor)
                    try await orchestrator.select(target: fixture.target, pipeline: .singlePass(.pdflatex))

                    let build = Task {
                        try await orchestrator.build(id: try BuildID(rawValue: "replaced")) { event in
                            guard run == .failure, case .stageStarted = event else { return }
                            replace()
                        }
                    }
                    if run == .cancel {
                        await executor.waitUntilStarted()
                        replace()
                        try await orchestrator.cancel(gracePeriodMilliseconds: 0)
                    }
                    await XCTAssertThrowsErrorAsync(try await build.value) {
                        XCTAssertEqual(
                            $0 as? BuildOrchestratorError,
                            .outputReplacedDuringBuild(path: "main.pdf", keptAs: "main (before failed build).pdf"),
                            label
                        )
                    }

                    switch replacement {
                    case .folder:
                        XCTAssertEqual(try Data(contentsOf: output.appendingPathComponent("notes.txt")), Data("notes".utf8), label)
                    case .link:
                        XCTAssertEqual(try FileManager.default.destinationOfSymbolicLink(atPath: output.path), elsewhere.path, label)
                    case .savedPDF:
                        XCTAssertEqual(try Data(contentsOf: output), edited, label)
                    }
                    XCTAssertEqual(try Data(contentsOf: elsewhere), Data("elsewhere".utf8), label)
                    let kept = fixture.root.appendingPathComponent("main (before failed build).pdf")
                    XCTAssertEqual(try head(of: kept), original.prefix(8), label)
                    XCTAssertEqual(try fileSize(kept), oversized ? UInt64(BuildOrchestrator.maxBuildPDFBytes + 1) : UInt64(original.count), label)
                    XCTAssertEqual(try restoreFiles(next: output), [], label)
                }
            }
        }
    }

    /// An executor that renames its outputs into place (a remote build's
    /// fetch) still has its partial PDF discarded, not kept as a conflict.
    func testAnExecutorThatRenamesItsOutputStillHasItsPartialPDFDiscarded() async throws {
        let fixture = try Fixture()
        try Data("%PDF-original".utf8).write(to: fixture.outputURL)
        let orchestrator = BuildOrchestrator(executor: FakeExecutor(
            behaviors: [.failure(exitCode: 1, chunks: [], partialPDF: Data("%PDF-partial".utf8))],
            writes: .placed
        ))
        try await orchestrator.select(target: fixture.target, pipeline: .singlePass(.pdflatex))

        await XCTAssertThrowsErrorAsync(try await orchestrator.build(id: try BuildID(rawValue: "renamed"))) {
            XCTAssertEqual($0 as? BuildOrchestratorError, .processFailed(stage: 0, exitCode: 1))
        }
        XCTAssertEqual(try Data(contentsOf: fixture.outputURL), Data("%PDF-original".utf8))
        XCTAssertFalse(FileManager.default.fileExists(atPath: fixture.root.appendingPathComponent("main (before failed build).pdf").path))
    }

    /// R5M-02: with no PDF before the build, a file another program saves
    /// at the output while a remote build runs is not the build's: it was
    /// not placed by the executor, so it stays.
    func testAFileAnotherProgramCreatedDuringARemoteBuildSurvives() async throws {
        let fixture = try Fixture()
        defer { try? FileManager.default.removeItem(at: fixture.root) }
        let saved = Data("%PDF-1.4\n%saved-by-other\n%%EOF\n".utf8)
        let orchestrator = BuildOrchestrator(executor: FakeExecutor(
            behaviors: [.failure(exitCode: 1, chunks: [], partialPDF: nil)], writes: .placed
        ))
        try await orchestrator.select(target: fixture.target, pipeline: .singlePass(.pdflatex))

        await XCTAssertThrowsErrorAsync(try await orchestrator.build(id: try BuildID(rawValue: "created")) { event in
            guard case .stageStarted = event else { return }
            try? saved.write(to: fixture.outputURL, options: .atomic)
        }) {
            XCTAssertEqual($0 as? BuildOrchestratorError, .outputReplacedDuringBuild(path: "main.pdf", keptAs: nil))
        }
        XCTAssertEqual(try Data(contentsOf: fixture.outputURL), saved)
    }

    /// R6BM-03: when a custom command fails and an unknown new inode sits at
    /// the output (for example another app saved atomically), rollback keeps
    /// both versions instead of reverting the other writer's PDF.
    func testACustomCommandPreservesAnotherWritersReplacedPDF() async throws {
        let fixture = try Fixture()
        defer { try? FileManager.default.removeItem(at: fixture.root) }
        try Data("%PDF-original".utf8).write(to: fixture.outputURL)
        let command = try LoginShellCommandPlan(
            shellExecutable: "/bin/sh",
            command: "make",
            authority: try ShellAuthority(source: .userConfiguration, approvedByUser: true, disclosure: "Test-approved custom build")
        )
        let orchestrator = BuildOrchestrator(executor: FakeExecutor(
            behaviors: [.failure(exitCode: 2, chunks: [], partialPDF: Data("%PDF-edited-by-other".utf8))], writes: .renamed
        ))
        try await orchestrator.select(target: fixture.target, pipeline: .custom(command))

        await XCTAssertThrowsErrorAsync(try await orchestrator.build(id: try BuildID(rawValue: "custom-renamed"))) {
            XCTAssertEqual(
                $0 as? BuildOrchestratorError,
                .outputReplacedDuringBuild(path: "main.pdf", keptAs: "main (before failed build).pdf")
            )
        }
        XCTAssertEqual(try Data(contentsOf: fixture.outputURL), Data("%PDF-edited-by-other".utf8))
        XCTAssertEqual(
            try Data(contentsOf: fixture.root.appendingPathComponent("main (before failed build).pdf")),
            Data("%PDF-original".utf8)
        )
    }

    /// The engines' own rule is unchanged: a preset build's tools rewrite
    /// the PDF in place, so a renamed-in file is another program's.
    func testAPresetBuildStillKeepsARenamedInPDFAsAnotherPrograms() async throws {
        let fixture = try Fixture()
        defer { try? FileManager.default.removeItem(at: fixture.root) }
        try Data("%PDF-original".utf8).write(to: fixture.outputURL)
        let orchestrator = BuildOrchestrator(executor: FakeExecutor(
            behaviors: [.failure(exitCode: 1, chunks: [], partialPDF: Data("%PDF-renamed".utf8))], writes: .renamed
        ))
        try await orchestrator.select(target: fixture.target, pipeline: .singlePass(.pdflatex))

        await XCTAssertThrowsErrorAsync(try await orchestrator.build(id: try BuildID(rawValue: "preset-renamed"))) {
            XCTAssertEqual($0 as? BuildOrchestratorError, .outputReplacedDuringBuild(path: "main.pdf", keptAs: "main (before failed build).pdf"))
        }
        XCTAssertEqual(try Data(contentsOf: fixture.outputURL), Data("%PDF-renamed".utf8))
    }

    /// MAC-22: the build rewrites the start of a PDF over the cap in place
    /// and puts its size and date back. The failed build still restores
    /// the exact bytes it found.
    func testAFailedBuildRestoresAPDFOverTheCapThatKeptItsSizeAndDate() async throws {
        for cancel in [false, true] {
            let fixture = try Fixture()
            defer { try? FileManager.default.removeItem(at: fixture.root) }
            let output = fixture.outputURL
            try writeOversizedPDF(at: output, head: Data("%PDF-original".utf8))
            let date = Date(timeIntervalSince1970: 1_700_000_000)
            try FileManager.default.setAttributes([.modificationDate: date], ofItemAtPath: output.path)
            let corrupt: @Sendable () -> Void = {
                let handle = try? FileHandle(forUpdating: output)
                try? handle?.write(contentsOf: Data("BAD!".utf8))
                try? handle?.close()
                try? FileManager.default.setAttributes([.modificationDate: date], ofItemAtPath: output.path)
            }
            let executor = FakeExecutor(behaviors: [
                cancel ? .waitForCancellation(partialPDF: nil) : .failure(exitCode: 1, chunks: [], partialPDF: nil),
            ])
            let orchestrator = BuildOrchestrator(executor: executor)
            try await orchestrator.select(target: fixture.target, pipeline: .singlePass(.pdflatex))

            let build = Task {
                try await orchestrator.build(id: try BuildID(rawValue: "same-size")) { event in
                    guard !cancel, case .stageStarted = event else { return }
                    corrupt()
                }
            }
            if cancel {
                await executor.waitUntilStarted()
                corrupt()
                try await orchestrator.cancel(gracePeriodMilliseconds: 0)
            }
            let outcome = try? await build.value

            XCTAssertEqual(try head(of: output), Data("%PDF-ori".utf8), "cancel: \(cancel)")
            XCTAssertEqual(try fileSize(output), UInt64(BuildOrchestrator.maxBuildPDFBytes + 1))
            XCTAssertEqual(try restoreFiles(next: output), [])
            if cancel {
                XCTAssertEqual(outcome?.artifactDisposition, .preservedLastSuccessfulPDF(partialOutputWasDiscarded: true))
            }
        }
    }

    /// MAC-23: a command that empties the PDF and exits 0 has failed. The
    /// PDF the build found stays, on disk and in memory; with none before,
    /// the empty file goes.
    func testAnEmptyPDFIsAFailedBuild() async throws {
        let fixture = try Fixture()
        let executor = FakeExecutor(behaviors: [
            .success(chunks: [], pdf: Data("%PDF-good".utf8)),
            .success(chunks: [], pdf: Data()),
        ])
        let orchestrator = BuildOrchestrator(executor: executor)
        try await orchestrator.select(target: fixture.target, pipeline: .singlePass(.pdflatex))
        _ = try await orchestrator.build(id: try BuildID(rawValue: "good"))

        await XCTAssertThrowsErrorAsync(try await orchestrator.build(id: try BuildID(rawValue: "empty"))) {
            XCTAssertEqual($0 as? BuildOrchestratorError, .missingPDF)
        }
        XCTAssertEqual(try Data(contentsOf: fixture.outputURL), Data("%PDF-good".utf8))
        let kept = await orchestrator.successfulPDF()
        XCTAssertEqual(kept, Data("%PDF-good".utf8))
        let outcome = await orchestrator.lastOutcome()
        XCTAssertEqual(outcome?.artifactDisposition, .preservedLastSuccessfulPDF(partialOutputWasDiscarded: true))

        let fresh = try Fixture()
        let first = BuildOrchestrator(executor: FakeExecutor(behaviors: [.success(chunks: [], pdf: Data())]))
        try await first.select(target: fresh.target, pipeline: .singlePass(.pdflatex))
        await XCTAssertThrowsErrorAsync(try await first.build(id: try BuildID(rawValue: "first-empty"))) {
            XCTAssertEqual($0 as? BuildOrchestratorError, .missingPDF)
        }
        XCTAssertFalse(FileManager.default.fileExists(atPath: fresh.outputURL.path))
        let firstOutcome = await first.lastOutcome()
        XCTAssertEqual(firstOutcome?.artifactDisposition, .noPDF(partialOutputWasDiscarded: true))
    }

    /// MAC-25: a main file named `-draft.tex` reaches every direct tool as
    /// a path. latexmk, which hands its tools the bare name, is refused
    /// before anything runs, at the top level and in a subfolder.
    func testALeadingHyphenMainReachesEveryToolAsAPath() async throws {
        let fixture = try Fixture()
        try Data("source".utf8).write(to: fixture.root.appendingPathComponent("-draft.tex"))
        let target = try BuildTarget(
            projectRoot: fixture.root, sourcePath: "-draft.tex",
            outputPDFPath: "-draft.pdf", declaredGeneratedPaths: ["-draft.pdf"]
        )
        let executor = FakeExecutor(
            behaviors: [.success(chunks: [], pdf: nil), .success(chunks: [], pdf: nil), .success(chunks: [], pdf: nil),
                        .success(chunks: [], pdf: Data("%PDF".utf8))],
            pdfPath: "-draft.pdf"
        )
        let orchestrator = BuildOrchestrator(executor: executor)
        try await orchestrator.select(target: target, pipeline: .stages([.init(.pdflatex), .init(.bibtex), .init(.makeindex), .init(.lualatex)]))
        _ = try await orchestrator.build(id: try BuildID(rawValue: "hyphen"))
        let arguments = await executor.directArguments()
        XCTAssertEqual(arguments.map { $0.last }, ["./-draft.tex", "./-draft", "./-draft", "./-draft.tex"])

        let live = try Fixture(liveSourcePath: "-draft.tex")
        let liveExecutor = FakeExecutor(behaviors: [.success(chunks: [], pdf: Data("%PDF".utf8))], pdfPath: live.target.outputPDFPath)
        let liveOrchestrator = BuildOrchestrator(executor: liveExecutor)
        try await liveOrchestrator.select(target: live.target, pipeline: .singlePass(.xelatex))
        _ = try await liveOrchestrator.build(id: try BuildID(rawValue: "live-hyphen"))
        let liveArguments = await liveExecutor.directArguments()
        XCTAssertEqual(liveArguments.first?.suffix(2), ["-output-directory=.pitex-live/-draft", "./-draft.tex"])

        for source in ["-draft.tex", "chapters/-draft.tex"] {
            let nested = try Fixture(liveSourcePath: source)
            let refused = FakeExecutor(behaviors: [])
            let latexmk = BuildOrchestrator(executor: refused)
            try await latexmk.select(target: nested.target, pipeline: .singlePass(.latexmk))
            await XCTAssertThrowsErrorAsync(try await latexmk.build(id: try BuildID(rawValue: "latexmk-hyphen"))) {
                XCTAssertEqual($0 as? BuildOrchestratorError, .unsupportedMainName("-draft.tex"), source)
            }
            let count = await refused.requestCount()
            XCTAssertEqual(count, 0, source)
        }
    }

    /// MAC-25 with the installed engine: pdfLaTeX typesets `-draft.tex`.
    func testPdfLaTeXTypesetsALeadingHyphenMain() async throws {
        let searchPath = "/Library/TeX/texbin:/usr/local/bin:/opt/homebrew/bin:/usr/bin:/bin"
        guard searchPath.split(separator: ":").contains(where: {
            FileManager.default.isExecutableFile(atPath: "\($0)/pdflatex")
        }) else { throw XCTSkip("pdflatex is not installed") }
        let fixture = try Fixture()
        defer { try? FileManager.default.removeItem(at: fixture.root) }
        try Data("\\documentclass{article}\\begin{document}Draft\\end{document}\n".utf8)
            .write(to: fixture.root.appendingPathComponent("-draft.tex"))
        let target = try BuildTarget(
            projectRoot: fixture.root, sourcePath: "-draft.tex",
            outputPDFPath: "-draft.pdf", declaredGeneratedPaths: ["-draft.pdf"]
        )
        let orchestrator = BuildOrchestrator(executor: RunnerExecutor(searchPath: searchPath))
        try await orchestrator.select(target: target, pipeline: .singlePass(.pdflatex))

        let outcome = try await orchestrator.build(id: try BuildID(rawValue: "real-hyphen"))

        XCTAssertEqual(outcome.lifecycle.exitCode, 0)
        let pdf = await orchestrator.successfulPDF()
        XCTAssertEqual(pdf?.prefix(5), Data("%PDF-".utf8))
    }

    /// A file at the backup's name that this orchestrator did not keep (a
    /// crashed process with the same pid left it) never replaces the output.
    func testABackupTheOrchestratorDidNotKeepIsLeftAlone() async throws {
        let fixture = try Fixture()
        try Data("GOOD".utf8).write(to: fixture.outputURL)
        try Data("STALE".utf8).write(to: BuildOrchestrator.keptPDFBackup(fixture.outputURL))
        let orchestrator = BuildOrchestrator(executor: FakeExecutor(behaviors: [
            .failure(exitCode: 1, chunks: [], partialPDF: nil)
        ]))
        try await orchestrator.select(target: fixture.target, pipeline: .singlePass(.pdflatex))

        await XCTAssertThrowsErrorAsync(try await orchestrator.build(id: try BuildID(rawValue: "stale")))

        XCTAssertEqual(try Data(contentsOf: fixture.outputURL), Data("GOOD".utf8))
    }

    /// A build that died with its process left its hidden backup behind. The
    /// next build removes it. It leaves alone the backup of a process that
    /// is still running (a build in progress) and any backup that does not
    /// carry this machine's name: on a shared or synced folder another
    /// machine's build may be using it, and its pid means nothing here.
    func testABuildRemovesTheBackupADeadProcessLeft() async throws {
        let fixture = try Fixture()
        let directory = fixture.outputURL.deletingLastPathComponent()
        let own = BuildOrchestrator.keptPDFBackup(fixture.outputURL).lastPathComponent
        let stem = String(own.dropLast("\(ProcessInfo.processInfo.processIdentifier)".count))
        let dead = Process()
        dead.executableURL = URL(fileURLWithPath: "/bin/sh")
        dead.arguments = ["-c", "exit 0"]
        try dead.run()
        dead.waitUntilExit()
        let abandoned = "\(stem)\(dead.processIdentifier)"
        let inProgress = "\(stem)\(getppid())"
        let tag = ".pitex-restore-"
        let named = tag + own.dropFirst(tag.count).prefix { $0 != "-" } + "-"
        let elsewhere = "\(named)another-machine-\(dead.processIdentifier)"
        let unnamed = "\(named)\(dead.processIdentifier)"
        for name in [abandoned, inProgress, elsewhere] {
            try Data(name.utf8).write(to: directory.appendingPathComponent(name))
        }
        // The same file as the abandoned one until backups carry the machine's name.
        try Data(unnamed.utf8).write(to: directory.appendingPathComponent(unnamed))
        let orchestrator = BuildOrchestrator(executor: FakeExecutor(behaviors: [
            .success(chunks: [], pdf: Data("%PDF-1".utf8))
        ]))
        try await orchestrator.select(target: fixture.target, pipeline: .singlePass(.pdflatex))

        _ = try await orchestrator.build(id: try BuildID(rawValue: "sweep"))

        XCTAssertEqual(try restoreFiles(next: fixture.outputURL).sorted(), [inProgress, elsewhere, unnamed].sorted())
    }

    func testTheBuildLogStopsAtTheCapAndDropsTheRest() {
        var log = ""
        BuildLogCap.append("hello", to: &log, limit: 32)
        XCTAssertEqual(log, "hello")
        BuildLogCap.append("éééééééééé", to: &log, limit: 12)
        XCTAssertTrue(log.contains("[build log truncated]"))
        XCTAssertLessThanOrEqual(log.utf8.count, 12 + "\n[build log truncated]\n".utf8.count)
        let stopped = log
        BuildLogCap.append("more", to: &log, limit: 12)
        XCTAssertEqual(log, stopped)
    }

    /// The cut never splits a scalar, and the bytes a scalar cut leaves
    /// under the cap never take a second chunk or a second mark.
    func testATruncatedBuildLogNeverGrowsAgain() {
        let mark = "\n[build log truncated]\n"
        let limit = 5 + mark.utf8.count + 5
        var log = ""
        BuildLogCap.append("hello", to: &log, limit: limit)
        BuildLogCap.append(String(repeating: "한", count: 20), to: &log, limit: limit)
        XCTAssertEqual(log, "hello한" + mark)
        BuildLogCap.append("y", to: &log, limit: limit)
        BuildLogCap.append(String(repeating: "z", count: 40), to: &log, limit: limit)
        XCTAssertEqual(log, "hello한" + mark)
    }

    /// The console appends what a flush added and replaces the text only for
    /// another log. Compared as bytes: "\r" then "\n" is an append too.
    func testTheLogViewAppendsAChunkAndReplacesAnotherLog() {
        XCTAssertEqual(BuildLogCap.appended(to: "", in: "first\n"), "first\n")
        XCTAssertEqual(BuildLogCap.appended(to: "first\n", in: "first\nsecond 한\n"), "second 한\n")
        XCTAssertEqual(BuildLogCap.appended(to: "a한", in: "a한b"), "b")
        XCTAssertEqual(BuildLogCap.appended(to: "progress\r", in: "progress\r\nnext"), "\nnext")
        XCTAssertEqual(BuildLogCap.appended(to: "same", in: "same"), "")
        XCTAssertNil(BuildLogCap.appended(to: "old build\n", in: "new build\nmore"))
        XCTAssertNil(BuildLogCap.appended(to: "longer log", in: "long"))
    }

    /// A "\r" kept just before the mark joins its "\n" into one Character;
    /// the log is full all the same.
    func testATruncatedBuildLogEndingInACarriageReturnNeverGrowsAgain() {
        let mark = "\n[build log truncated]\n"
        let limit = 5 + mark.utf8.count + 5
        var log = "hello"
        BuildLogCap.append("ab\r" + String(repeating: "한", count: 20), to: &log, limit: limit)
        XCTAssertEqual(Array(log.utf8), Array(("helloab\r" + mark).utf8))
        BuildLogCap.append("y", to: &log, limit: limit)
        BuildLogCap.append(String(repeating: "z", count: 40), to: &log, limit: limit)
        XCTAssertEqual(Array(log.utf8), Array(("helloab\r" + mark).utf8))
    }

    /// R6M-17: latexmk with $aux_dir moves aux/main.pdf to main.pdf (new inode)
    /// and logs "Latexmk: Moving 'aux/main.pdf' to 'main.pdf'". A failed run
    /// rolls back cleanly without creating "(before failed build)" copies.
    func testLatexmkMovingPDFWithAuxDirRollsBackWithoutFalseConflict() async throws {
        let fixture = try Fixture()
        defer { try? FileManager.default.removeItem(at: fixture.root) }
        try Data("%PDF-original".utf8).write(to: fixture.outputURL)
        let moveLog = chunk("Latexmk: Moving 'aux/main.pdf' to 'main.pdf'\n")
        let orchestrator = BuildOrchestrator(executor: FakeExecutor(
            behaviors: [.failure(exitCode: 12, chunks: [moveLog], partialPDF: Data("%PDF-failed".utf8))],
            writes: .renamed
        ))
        try await orchestrator.select(target: fixture.target, pipeline: .singlePass(.latexmk))

        await XCTAssertThrowsErrorAsync(try await orchestrator.build(id: try BuildID(rawValue: "auxdir"))) {
            XCTAssertEqual($0 as? BuildOrchestratorError, .processFailed(stage: 0, exitCode: 12))
        }
        XCTAssertEqual(try Data(contentsOf: fixture.outputURL), Data("%PDF-original".utf8))
        XCTAssertFalse(FileManager.default.fileExists(atPath: fixture.root.appendingPathComponent("main (before failed build).pdf").path))
    }

    /// R6M-26: latexmk -cd runs in the main source's subfolder, so relative
    /// paths in the log must resolve against that subfolder before becoming
    /// project-relative.
    func testLogParserResolvesRelativePathsAgainstWorkingDirectory() throws {
        let root = URL(fileURLWithPath: "/repo", isDirectory: true)
        var parser = BuildLogParser(projectRoot: root, workingDirectory: root.appendingPathComponent("paper", isDirectory: true))
        let fileLine = parser.consume("./sections/intro.tex:3: Undefined control sequence.\n", channel: .standardOutput)
        XCTAssertEqual(fileLine.first?.file, "paper/sections/intro.tex")
        XCTAssertEqual(fileLine.first?.line, 3)

        let stacked = parser.consume("(./sections/body.tex\n! Missing $ inserted.\nl.7 x_1\nOverfull \\hbox (2pt too wide) in paragraph at lines 9--10\n)\n", channel: .standardOutput)
        XCTAssertEqual(stacked.count, 2)
        XCTAssertEqual(stacked[0].file, "paper/sections/body.tex")
        XCTAssertEqual(stacked[0].line, 7)
        XCTAssertEqual(stacked[1].file, "paper/sections/body.tex")
        XCTAssertEqual(stacked[1].line, 9)
    }

    /// R12M-10, 11, 18, 19 and 20: logs of the real tools, read in one piece
    /// and in small chunks, and with the lines cut as each TeX cuts them. The
    /// Rust `build-core` reads the same `Fixtures/build-log/cases.json`.
    func testLogsOfTheRealToolsLeaveTheRightIssues() throws {
        struct Cases: Decodable {
            struct Case: Decodable {
                let name: String, log: String, issues: [Issue]
                let file: String?, wraps: Bool?
            }
            struct Issue: Decodable, Equatable {
                var severity: String, message: String, file: String?, line: Int?
                init(_ record: BuildIssueRecord) {
                    (severity, message, file, line) = (record.severity.rawValue, record.message, record.file, record.line)
                }
                init(from decoder: any Decoder) throws {
                    var fields = try decoder.unkeyedContainer()
                    severity = try fields.decode(String.self)
                    message = try fields.decode(String.self)
                    file = try fields.decodeIfPresent(String.self)
                    line = try fields.decodeIfPresent(Int.self)
                }
            }
            let cases: [Case]
        }
        var root = URL(fileURLWithPath: #filePath)
        for _ in 0..<5 { root.deleteLastPathComponent() }
        let data = try Data(contentsOf: root.appendingPathComponent("Fixtures/build-log/cases.json"))
        for test in try JSONDecoder().decode(Cases.self, from: data).cases {
            func issues(_ log: Data, chunk: Int) -> [Cases.Issue] {
                let directory = URL(fileURLWithPath: "/work/project")
                var parser = BuildLogParser(projectRoot: directory, workingDirectory: directory)
                var records: [BuildIssueRecord] = []
                if test.file != nil {
                    records = parser.readLogFile(log)
                } else {
                    for start in stride(from: 0, to: log.count, by: chunk) {
                        records += parser.consume(log[start..<min(start + chunk, log.count)], channel: .standardOutput)
                    }
                    records += parser.finish()
                }
                let superseded = parser.takeSuperseded()
                var seen: [Cases.Issue] = []
                for record in records where !superseded.contains(record.sequence) && !seen.contains(Cases.Issue(record)) {
                    seen.append(Cases.Issue(record))
                }
                return seen
            }
            let log = Data(test.log.utf8)
            for chunk in [log.count, 1, 61] { XCTAssertEqual(issues(log, chunk: chunk), test.issues, "\(test.name), chunks of \(chunk)") }
            guard test.wraps == true else { continue }
            for tex in ["pdfTeX", "XeTeX", "LuaTeX"] {
                let log = test.log.replacingOccurrences(of: "This is pdfTeX", with: "This is \(tex)")
                let cut = log.split(separator: "\n", omittingEmptySubsequences: false).map { line -> Data in
                    if line.hasPrefix("This is ") { return Data(line.utf8) }
                    var pieces = [Data()]
                    var width = 0
                    for scalar in line.unicodeScalars {
                        let bytes = Array(String(scalar).utf8)
                        // pdfTeX counts bytes and cuts between any two, XeTeX counts characters, LuaTeX bytes of whole characters.
                        for part in tex == "pdfTeX" ? bytes.map({ [$0] }) : [bytes] {
                            let step = tex == "XeTeX" ? 1 : part.count
                            if width + step > 79 { pieces.append(Data()); width = 0 }
                            pieces[pieces.count - 1].append(contentsOf: part)
                            width += step
                        }
                    }
                    return Data(pieces.joined(separator: Data("\n".utf8)))
                }
                // The end of a message on the next line stays there.
                let places = issues(Data(cut.joined(separator: Data("\n".utf8))), chunk: 61).map { "\($0.severity) \($0.file ?? "-"):\($0.line ?? 0)" }
                XCTAssertEqual(places, test.issues.map { "\($0.severity) \($0.file ?? "-"):\($0.line ?? 0)" }, "\(test.name), cut by \(tex)")
            }
        }
    }

    /// R11M-25: a warning that ends "on input line N" links to that line.
    func testWarningOnInputLineCarriesItsLine() {
        let root = URL(fileURLWithPath: "/repo", isDirectory: true)
        var parser = BuildLogParser(projectRoot: root)
        let records = parser.consume(
            "(./main.tex\nLaTeX Warning: Reference `missing' on page 1 undefined on input line 3.\n)\n",
            channel: .standardOutput
        )
        XCTAssertEqual(records.count, 1)
        XCTAssertEqual(records.first?.file, "main.tex")
        XCTAssertEqual(records.first?.line, 3)
    }

    /// R11M-25: TeX runs with a wide `max_print_line`, so a long
    /// `file:line:` error is never wrapped at 79 columns; on SSH the
    /// override travels with the command.
    func testTeXRunsWithAWideMaxPrintLine() async throws {
        let fixture = try Fixture()
        defer { try? FileManager.default.removeItem(at: fixture.root) }
        for tool in [BuildToolStage.pdflatex, .xelatex, .lualatex, .latexmk, .latexmkXeLaTeX, .latexmkLuaLaTeX] {
            let executor = FakeExecutor(behaviors: [.success(chunks: [], pdf: Data("%PDF-ok".utf8))])
            let orchestrator = BuildOrchestrator(executor: executor)
            try await orchestrator.select(target: fixture.target, pipeline: .singlePass(tool))
            _ = try await orchestrator.build(id: try BuildID(rawValue: "print-line"))
            let environment = await executor.directEnvironments().first
            guard case let .inherit(overrides)? = environment else { return XCTFail("\(tool): \(String(describing: environment))") }
            XCTAssertEqual(overrides["max_print_line"], "10000", "\(tool)")
        }
    }

    /// R18M-19: at the wide width a custom command runs with, pdfTeX keeps
    /// "on input line N" in the warning's line; at its default of 79 columns
    /// the number is lost, and no two lines are joined by guess.
    func testLongReferenceAndCitationWarningsKeepTheirLines() {
        func warnings(_ log: String) -> [BuildIssueRecord] {
            var parser = BuildLogParser(projectRoot: URL(fileURLWithPath: "/repo", isDirectory: true))
            return parser.consume(log, channel: .standardOutput)
        }
        let wide = warnings("""
        (./main.tex
        LaTeX Warning: Reference `fig:architecture-overview' on page 1 undefined on input line 3.

        LaTeX Warning: Citation `vaswani2017attention-is-all-you-need' on page 1 undefined on input line 4.

        )

        """)
        XCTAssertEqual(wide.map(\.line), [3, 4])
        XCTAssertEqual(wide.map(\.file), ["main.tex", "main.tex"])
        let wrapped = warnings("""
        (./main.tex
        LaTeX Warning: Reference `fig:architecture-overview' on page 1 undefined on inp
        ut line 3.

        )

        """)
        XCTAssertEqual(wrapped.map(\.line), [nil])
    }

    /// R18M-19: the user's own command gets the wide width by default; one set
    /// in the app's environment, by the shell's profile or in the command wins.
    func testCustomCommandDefaultsMaxPrintLine() async throws {
        let empty = EnvironmentPolicy.inherit(overrides: [:])
        XCTAssertEqual(empty.defaultingTeXPrintLine(environment: [:]), .inherit(overrides: ["max_print_line": "10000"]))
        XCTAssertEqual(empty.defaultingTeXPrintLine(environment: ["max_print_line": "120"]), empty)
        let own = EnvironmentPolicy.inherit(overrides: ["max_print_line": "90", "PATH": "/bin"])
        XCTAssertEqual(own.defaultingTeXPrintLine(environment: [:]), own)
        XCTAssertEqual(EnvironmentPolicy.replace([:]).defaultingTeXPrintLine(environment: [:]), .replace([:]))

        let fixture = try Fixture()
        defer { try? FileManager.default.removeItem(at: fixture.root) }
        func width(profile: String, _ command: String) async throws -> String {
            try Data(profile.utf8).write(to: fixture.root.appendingPathComponent(".profile"))
            let policy = EnvironmentPolicy.inherit(overrides: ["HOME": fixture.root.path]).defaultingTeXPrintLine(environment: [:])
            let result = try await ProcessRunner().runLoginShell(
                LoginShellCommandPlan(shellExecutable: "/bin/sh", command: command, environment: policy,
                                      authority: ShellAuthority(source: .userConfiguration, approvedByUser: true, disclosure: "test")),
                projectRoot: fixture.root)
            return String(decoding: result.standardOutput, as: UTF8.self)
        }
        let show = #"/bin/sh -c 'printf %s "$max_print_line"'"#
        let plain = try await width(profile: "", show)
        XCTAssertEqual(plain, "10000")
        let profile = try await width(profile: "export max_print_line=200\n", show)
        XCTAssertEqual(profile, "200")
        let command = try await width(profile: "export max_print_line=200\n", "max_print_line=79 " + show)
        XCTAssertEqual(command, "79")
    }

    /// R6M-65: a main inside a folder whose name starts with `-` reaches
    /// latexmk with a leading `./` so latexmk never reads it as an option.
    func testLeadingHyphenFolderReachesLatexmkAsRelativePath() async throws {
        let fixture = try Fixture(liveSourcePath: "-notes/main.tex")
        defer { try? FileManager.default.removeItem(at: fixture.root) }
        let executor = FakeExecutor(behaviors: [.success(chunks: [], pdf: Data("%PDF-ok".utf8))], pdfPath: fixture.target.outputPDFPath)
        let orchestrator = BuildOrchestrator(executor: executor)
        try await orchestrator.select(target: fixture.target, pipeline: .singlePass(.latexmk))
        _ = try await orchestrator.build(id: try BuildID(rawValue: "hyphen-dir"))
        let args = await executor.directArguments().first ?? []
        XCTAssertEqual(args.last, "./-notes/main.tex")
    }

    /// R6M-66: multi-byte UTF-8 characters split across pipe read chunks must
    /// not produce U+FFFD in the emitted Build Log entries.
    func testMultiByteUTF8SplitAcrossLogChunksHasNoReplacementChar() async throws {
        let fixture = try Fixture()
        defer { try? FileManager.default.removeItem(at: fixture.root) }
        let korean = Data("가나다라마바사\n".utf8)
        let part1 = BuildProcessOutput(channel: .standardOutput, bytes: Data(korean.prefix(4)))
        let part2 = BuildProcessOutput(channel: .standardOutput, bytes: Data(korean.dropFirst(4)))
        let orchestrator = BuildOrchestrator(executor: FakeExecutor(
            behaviors: [.success(chunks: [part1, part2], pdf: Data("%PDF-ok".utf8))]
        ))
        try await orchestrator.select(target: fixture.target, pipeline: .singlePass(.pdflatex))
        let events = EventRecorder()
        _ = try await orchestrator.build(id: try BuildID(rawValue: "utf8")) { await events.append($0) }
        let joined = await events.joinedLog()
        XCTAssertEqual(joined, "가나다라마바사\n")
        XCTAssertFalse(joined.contains("\u{FFFD}"))
    }

    /// R6M-68: a failed build rolls back the SyncTeX companion alongside the PDF
    /// so the restored PDF never binds to the failed build's .synctex.gz.
    func testFailedBuildRestoresSyncTeXCompanionAlongsidePDF() async throws {
        let fixture = try Fixture()
        defer { try? FileManager.default.removeItem(at: fixture.root) }
        let synctexURL = fixture.root.appendingPathComponent("main.synctex.gz")
        try Data("%PDF-good".utf8).write(to: fixture.outputURL)
        try Data("synctex-v1".utf8).write(to: synctexURL)

        let orchestrator = BuildOrchestrator(executor: FakeExecutor(
            behaviors: [.failure(exitCode: 12, chunks: [], partialPDF: Data("%PDF-bad".utf8))]
        ))
        try await orchestrator.select(target: fixture.target, pipeline: .singlePass(.pdflatex))
        await XCTAssertThrowsErrorAsync(try await orchestrator.build(id: try BuildID(rawValue: "synctex-rb")) { event in
            guard case .stageStarted = event else { return }
            try? Data("synctex-v2-failed".utf8).write(to: synctexURL)
        }) {
            XCTAssertEqual($0 as? BuildOrchestratorError, .processFailed(stage: 0, exitCode: 12))
        }
        XCTAssertEqual(try Data(contentsOf: fixture.outputURL), Data("%PDF-good".utf8))
        XCTAssertEqual(try Data(contentsOf: synctexURL), Data("synctex-v1".utf8))
    }

    /// R11M-09: TeX wrote no pages and the PDF is the one from before the
    /// build, so the build has no PDF; latexmk finding nothing to do keeps it.
    func testNoPagesWithTheOldPDFIsNoPDFButNothingToDoIsASuccess() async throws {
        let fixture = try Fixture()
        defer { try? FileManager.default.removeItem(at: fixture.root) }
        let executor = FakeExecutor(behaviors: [
            .success(chunks: [], pdf: Data("%PDF-old".utf8)),
            .success(chunks: [chunk("No pages of output.\nTranscript written on main.log.\n")], pdf: nil),
            .success(chunks: [chunk("Latexmk: Nothing to do for 'main.tex'.\nLatexmk: All targets (main.pdf) are up-to-date\n")], pdf: nil),
        ])
        let orchestrator = BuildOrchestrator(executor: executor)
        try await orchestrator.select(target: fixture.target, pipeline: .singlePass(.latexmk))
        _ = try await orchestrator.build(id: try BuildID(rawValue: "old"))

        await XCTAssertThrowsErrorAsync(try await orchestrator.build(id: try BuildID(rawValue: "no-pages"))) {
            XCTAssertEqual($0 as? BuildOrchestratorError, .missingPDF)
        }
        XCTAssertEqual(try Data(contentsOf: fixture.outputURL), Data("%PDF-old".utf8))

        let outcome = try await orchestrator.build(id: try BuildID(rawValue: "up-to-date"))
        XCTAssertEqual(outcome.lifecycle.exitCode, 0)
    }

    /// R11M-05: latexmk with nothing to do dates the recorder, so a source
    /// saved again with the same text does not make Export call it stale;
    /// with `$aux_dir` the one beside the PDF is a leftover and stays as it is.
    func testLatexmkWithNothingToDoDatesTheRecorder() async throws {
        let home = FileManager.default.temporaryDirectory.appendingPathComponent("pitex-home-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: home, withIntermediateDirectories: true)
        let previous = ["HOME", "XDG_CONFIG_HOME"].map { ($0, ProcessInfo.processInfo.environment[$0]) }
        setenv("HOME", home.path, 1)
        unsetenv("XDG_CONFIG_HOME")
        defer {
            for (name, value) in previous { if let value { setenv(name, value, 1) } else { unsetenv(name) } }
            try? FileManager.default.removeItem(at: home)
        }
        for settings in [nil, "project", "home"] as [String?] {
            let fixture = try Fixture()
            defer { try? FileManager.default.removeItem(at: fixture.root) }
            let auxDir = settings != nil
            let recorder = fixture.root.appendingPathComponent("main.fls")
            let old = Date(timeIntervalSinceNow: -3600)
            try Data("PWD /x\n".utf8).write(to: recorder)
            try FileManager.default.setAttributes([.modificationDate: old], ofItemAtPath: recorder.path)
            if auxDir {
                try Data("$aux_dir = 'aux'; # build files\n".utf8)
                    .write(to: (settings == "home" ? home : fixture.root).appendingPathComponent(".latexmkrc"))
            }
            try Data("%PDF-old".utf8).write(to: fixture.outputURL)
            let orchestrator = BuildOrchestrator(executor: FakeExecutor(behaviors: [
                .success(chunks: [chunk("Latexmk: Nothing to do for 'main.tex'.\n")], pdf: nil),
            ]))
            try await orchestrator.select(target: fixture.target, pipeline: .singlePass(.latexmk))
            _ = try await orchestrator.build(id: try BuildID(rawValue: "up-to-date"))
            let dated = try XCTUnwrap(FileManager.default.attributesOfItem(atPath: recorder.path)[.modificationDate] as? Date)
            XCTAssertEqual(dated > Date(timeIntervalSinceNow: -60), !auxDir, "aux_dir in \(settings ?? "no settings file")")
        }
    }

    /// R11M-09: a PDF written to another folder (`$out_dir`) is not this
    /// build's output: the build fails naming where it went, whether or not
    /// an old PDF is at the output.
    func testAPDFWrittenElsewhereFailsTheBuild() async throws {
        for hasOldPDF in [true, false] {
            let fixture = try Fixture()
            defer { try? FileManager.default.removeItem(at: fixture.root) }
            if hasOldPDF { try Data("%PDF-old".utf8).write(to: fixture.outputURL) }
            let elsewhere = fixture.resolved("build/main.pdf")
            try FileManager.default.createDirectory(at: elsewhere.deletingLastPathComponent(), withIntermediateDirectories: true)
            try Data("%PDF-new".utf8).write(to: elsewhere)
            let orchestrator = BuildOrchestrator(executor: FakeExecutor(behaviors: [
                .success(chunks: [chunk("Output written on build/main.pdf (1 page, 8 bytes).\n")], pdf: nil),
            ]))
            try await orchestrator.select(target: fixture.target, pipeline: .singlePass(.latexmk))
            await XCTAssertThrowsErrorAsync(try await orchestrator.build(id: try BuildID(rawValue: "outdir"))) {
                XCTAssertEqual($0 as? BuildOrchestratorError,
                               .processError("Build succeeded, but output was written to build/main.pdf instead of main.pdf."), "old PDF \(hasOldPDF)")
            }
            XCTAssertEqual(try? Data(contentsOf: fixture.outputURL), hasOldPDF ? Data("%PDF-old".utf8) : nil)
        }
        // XeLaTeX reports its `.xdv`: beside the output it is this build's, in another folder it is not.
        for (reported, elsewhere) in [("main.xdv", false), ("build/main.xdv", true)] {
            let fixture = try Fixture()
            defer { try? FileManager.default.removeItem(at: fixture.root) }
            try Data("%PDF-same".utf8).write(to: fixture.outputURL)
            let xdv = fixture.resolved(reported)
            try FileManager.default.createDirectory(at: xdv.deletingLastPathComponent(), withIntermediateDirectories: true)
            try Data("xdv".utf8).write(to: xdv)
            if elsewhere { try Data("%PDF-new".utf8).write(to: xdv.deletingPathExtension().appendingPathExtension("pdf")) }
            let orchestrator = BuildOrchestrator(executor: FakeExecutor(behaviors: [
                .success(chunks: [chunk("Output written on \(reported) (1 page, 8 bytes).\n")], pdf: elsewhere ? nil : Data("%PDF-same".utf8)),
            ]))
            try await orchestrator.select(target: fixture.target, pipeline: .singlePass(.latexmkXeLaTeX))
            let failure: BuildOrchestratorError?
            do { _ = try await orchestrator.build(id: try BuildID(rawValue: "xdv")); failure = nil } catch { failure = error as? BuildOrchestratorError }
            XCTAssertEqual(failure, elsewhere
                ? .processError("Build succeeded, but output was written to build/main.pdf instead of main.pdf.") : nil, reported)
        }
    }

    /// R12M-08: a command may build several documents, and find this one up to
    /// date. Only a PDF older than its own sources is the wrong paper.
    func testABuildOfAnotherDocumentKeepsAnUpToDatePDF() async throws {
        let nothingToDo = "Latexmk: Nothing to do for 'main.tex'.\nLatexmk: All targets (%@) are up-to-date\n"
        func upToDate(_ pdf: String) -> String { nothingToDo.replacingOccurrences(of: "%@", with: pdf) }
        // Files with their age in seconds; the source is 100 and its PDF 50 seconds old.
        for (name, folder, files, log, elsewhere) in [
            ("another document was built", "", ["supplement.pdf": 0], "Output written on supplement.pdf (1 page, 8 bytes).\n", nil),
            ("both are up to date", "", ["supplement.pdf": 40], upToDate("main.pdf") + upToDate("supplement.pdf"), nil),
            ("latexmk -cd names the folder", "sub/", ["main.pdf": 500],
             "Latexmk: Changing directory to 'sub/'\n" + upToDate("main.pdf") + "Latexmk: Undoing directory change\n", nil),
            ("the command changed to the folder", "sub/", ["main.pdf": 500], upToDate("main.pdf"), nil),
            ("copied from the build folder", "", ["build/main.pdf": 50], upToDate("build/main.pdf"), nil),
            ("the source is newer than the PDF", "", ["main.tex": 10, "paper.pdf": 0], "Output written on paper.pdf (1 page, 8 bytes).\n", "paper.pdf"),
            ("the other PDF was not fetched", "", ["main.tex": 10],
             "Latexmk: Nothing to do for 'other.tex'.\nLatexmk: All targets (other.pdf) are up-to-date\n", "other.pdf"),
            ("this document died without a PDF", "", ["supplement.pdf": 0],
             "!  ==> Fatal error occurred, no output PDF file produced!\nOutput written on supplement.pdf (1 page, 8 bytes).\n", "supplement.pdf"),
            ("a chapter is newer than the PDF", "", ["main.fls": 50, "ch/a.tex": 10, "paper.pdf": 0], "Output written on paper.pdf (1 page, 8 bytes).\n", "paper.pdf"),
            ("the new PDF went to another folder", "", ["main.tex": 10, "build/main.pdf": 0], "Output written on build/main.pdf (1 page, 8 bytes).\n", "build/main.pdf"),
        ] as [(String, String, [String: Double], String, String?)] {
            let root = FileManager.default.temporaryDirectory.appendingPathComponent("BuildOrchestratorTests-\(UUID().uuidString)")
            defer { try? FileManager.default.removeItem(at: root) }
            let now = Date()
            for (path, age) in [folder + "main.tex": 100, folder + "main.pdf": 50].merging(files, uniquingKeysWith: { $1 }) {
                let url = root.appendingPathComponent(path)
                try FileManager.default.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
                let text = path.hasSuffix(".fls") ? "PWD /x\nINPUT ch/a.tex\nOUTPUT main.pdf\n" : path.hasSuffix("main.pdf") && elsewhere == nil && folder.isEmpty ? "%PDF-main" : "%PDF-\(path)"
                try Data(text.utf8).write(to: url)
                try FileManager.default.setAttributes([.modificationDate: now.addingTimeInterval(-age)], ofItemAtPath: url.path)
            }
            let target = try BuildTarget(projectRoot: root, sourcePath: folder + "main.tex", outputPDFPath: folder + "main.pdf", declaredGeneratedPaths: [folder + "main.pdf"])
            let orchestrator = BuildOrchestrator(executor: FakeExecutor(behaviors: [.success(chunks: [chunk(log)], pdf: nil)]))
            let authority = try ShellAuthority(source: .userConfiguration, approvedByUser: true, disclosure: "Test-approved custom build")
            try await orchestrator.select(target: target, pipeline: .custom(try LoginShellCommandPlan(shellExecutable: "/bin/sh", command: "make", authority: authority)))
            let failure: BuildOrchestratorError?
            do { _ = try await orchestrator.build(id: try BuildID(rawValue: "two")); failure = nil }
            catch let error as BuildOrchestratorError { failure = error }
            XCTAssertEqual(failure, elsewhere.map { .processError("Build succeeded, but output was written to \($0) instead of main.pdf.") }, name)
        }
    }

    func testUnrelatedLatexmkCheckCannotRefreshAnotherPapersRecorder() async throws {
        let fm = FileManager.default
        for (source, pdf) in [("supplement.tex", "supplement.pdf"), ("other/main.tex", "other/main.pdf")] {
            let fixture = try Fixture()
            defer { try? fm.removeItem(at: fixture.root) }
            let recorder = fixture.resolved("main.fls")
            let old = Date(timeIntervalSince1970: 1_700_000_000)
            try fm.createDirectory(at: fixture.resolved("other"), withIntermediateDirectories: true)
            for (path, text) in [
                "main.fls": "PWD \(fixture.root.path)\nINPUT main.tex\nINPUT removed-notes.tex\nOUTPUT main.pdf\n",
                "removed-notes.tex": "private draft", "main.pdf": "%PDF-draft", source: "other", pdf: "%PDF-other"
            ] {
                let file = fixture.resolved(path)
                try Data(text.utf8).write(to: file)
                let date = path == pdf ? old.addingTimeInterval(-60) : old
                try fm.setAttributes([.modificationDate: date], ofItemAtPath: file.path)
            }
            let change = source.hasPrefix("other/") ? "Latexmk: Changing directory to 'other/'\n" : ""
            let log = change + "Latexmk: Nothing to do for '\((source as NSString).lastPathComponent)'.\n"
                + "Latexmk: All targets (\((pdf as NSString).lastPathComponent)) are up-to-date\n"
            for edited in [false, true] {
                try fm.setAttributes([.modificationDate: old.addingTimeInterval(edited ? 10 : -10)], ofItemAtPath: fixture.sourceURL.path)
                let orchestrator = BuildOrchestrator(executor: FakeExecutor(behaviors: [.success(chunks: [chunk(log)], pdf: nil)]))
                let authority = try ShellAuthority(source: .userConfiguration, approvedByUser: true, disclosure: "Test custom build")
                try await orchestrator.select(target: fixture.target,
                    pipeline: .custom(try LoginShellCommandPlan(shellExecutable: "/bin/sh", command: "make", authority: authority)))
                let failure: BuildOrchestratorError?
                do { _ = try await orchestrator.build(id: try BuildID(rawValue: "other")); failure = nil }
                catch let error as BuildOrchestratorError { failure = error }
                XCTAssertEqual(failure, edited ? .processError("Build succeeded, but output was written to \(pdf) instead of main.pdf.") : nil)
                XCTAssertEqual(try fm.attributesOfItem(atPath: recorder.path)[.modificationDate] as? Date, old)
            }
        }
    }

    func testRecorderFreshnessUsesWorkingDirectoryAndOutputRoles() async throws {
        for (input, generated) in [("ch/main.tex", false), ("main.bib", false), ("part.tex", false), ("../main.bbl", true), ("generated.tex", true)] {
            let fixture = try Fixture()
            let fm = FileManager.default
            defer { try? fm.removeItem(at: fixture.root) }
            let cwd = fixture.resolved("source")
            try fm.createDirectory(at: cwd.appendingPathComponent("ch"), withIntermediateDirectories: true)
            let recorder = "PWD \(cwd.path)\nINPUT \(input)\nOUTPUT ../main.pdf\nOUTPUT ./generated.tex\n"
            try Data(recorder.utf8).write(to: fixture.resolved("main.fls"))
            try Data("%PDF-old".utf8).write(to: fixture.outputURL)
            try Data("%PDF-new".utf8).write(to: fixture.resolved("paper.pdf"))
            try Data("changed".utf8).write(to: cwd.appendingPathComponent(input))
            try fm.setAttributes([.modificationDate: Date(timeIntervalSinceNow: -100)], ofItemAtPath: fixture.sourceURL.path)
            try fm.setAttributes([.modificationDate: Date(timeIntervalSinceNow: -50)], ofItemAtPath: fixture.outputURL.path)
            let log = "Output written on paper.pdf (1 page, 8 bytes).\n"
            let orchestrator = BuildOrchestrator(executor: FakeExecutor(behaviors: [.success(chunks: [chunk(log)], pdf: nil)]))
            try await orchestrator.select(target: fixture.target, pipeline: .singlePass(.pdflatex))
            let failure: BuildOrchestratorError?
            do { _ = try await orchestrator.build(id: try BuildID(rawValue: "freshness")); failure = nil }
            catch let error as BuildOrchestratorError { failure = error }
            XCTAssertEqual(failure, generated ? nil : .processError("Build succeeded, but output was written to paper.pdf instead of main.pdf."), input)
        }
    }

    func testOnlyIdentifiedNoWorkRunsMayRefreshARecorder() async throws {
        let fm = FileManager.default
        let log = "Latexmk: Nothing to do for 'main.tex'.\n\nLatexmk: All targets (main.pdf) are up-to-date\n"
        let authority = try ShellAuthority(source: .userConfiguration, approvedByUser: true, disclosure: "Test custom build")
        for custom in [true, false] {
            let fixture = try Fixture()
            defer { try? fm.removeItem(at: fixture.root) }
            let old = Date(timeIntervalSince1970: 1_700_000_000)
            let recorder = fixture.resolved("main.fls")
            try Data("INPUT main.tex\n".utf8).write(to: recorder)
            try Data("%PDF-old".utf8).write(to: fixture.outputURL)
            for file in [recorder, fixture.outputURL] {
                try fm.setAttributes([.modificationDate: old], ofItemAtPath: file.path)
            }
            let orchestrator = BuildOrchestrator(executor: FakeExecutor(behaviors: [.success(chunks: [chunk(log)], pdf: nil)]))
            let command = try LoginShellCommandPlan(shellExecutable: "/bin/sh", command: "(cd other && latexmk main.tex)", authority: authority)
            try await orchestrator.select(target: fixture.target, pipeline: custom ? .custom(command) : .singlePass(.latexmk))
            do {
                _ = try await orchestrator.build(id: try BuildID(rawValue: "checked"))
                XCTAssertFalse(custom)
            } catch BuildOrchestratorError.processError {
                XCTAssertTrue(custom)
            }
            let modified = try XCTUnwrap(fm.attributesOfItem(atPath: recorder.path)[.modificationDate] as? Date)
            XCTAssertEqual(modified > old, !custom)
        }
    }

    /// R12M-09: latexmk does not run a tool whose files did not change; its last
    /// log says what is still wrong. The log of another state of the sources is
    /// not read, and one whose tool ran is not read twice.
    func testLogsOfToolsLatexmkSkippedKeepTheirIssues() async throws {
        let citation = "LaTeX Warning: Citation `k' on page 1 undefined on input line 3."
        let nothingToDo = "Latexmk: Nothing to do for 'main.tex'.\nLatexmk: All targets (main.pdf) are up-to-date\n"
        let blg = "This is BibTeX, Version 0.99d (TeX Live 2023/Debian)\nRepeated entry---line 2 of file refs.bib\n(There was 1 error message)\n"
        let both = ["Repeated entry", "(There was 1 error message)", citation]
        for (name, folder, sourceSize, stage, log, expected) in [
            ("nothing to do", "", 6, .latexmk, nothingToDo, both),
            ("the logs lie in $aux_dir", "aux/", 6, .latexmk, nothingToDo, both),
            ("XeLaTeX names the folder of the logs", "aux/", 6, .latexmkXeLaTeX,
             "Latexmk: All targets (aux/main.xdv main.pdf) are up-to-date\n", both),
            ("BibTeX was skipped", "", 6, .latexmk,
             "This is pdfTeX, Version 3.14 (TeX Live 2023)\n(./main.tex)\nTranscript written on main.log.\nLatexmk: All targets (main.pdf) are up-to-date\n", Array(both.prefix(2))),
            ("latexmk went by way of DVI", "", 6, .latexmk, nothingToDo.replacingOccurrences(of: "(main.pdf)", with: "(main.dvi main.ps main.pdf)"), both),
            ("logs of other sources", "", 7, .latexmk, nothingToDo, []),
        ] as [(String, String, Int, BuildToolStage, String, [String])] {
            let fixture = try Fixture()
            defer { try? FileManager.default.removeItem(at: fixture.root) }
            try Data("%PDF-old".utf8).write(to: fixture.outputURL)
            if !folder.isEmpty { try Data("$aux_dir = 'aux';\n".utf8).write(to: fixture.root.appendingPathComponent(".latexmkrc")) }
            let logs = fixture.root.appendingPathComponent(folder)
            try FileManager.default.createDirectory(at: logs, withIntermediateDirectories: true)
            for (file, text) in [
                "main.fdb_latexmk": """
                # Fdb version 4
                ["bibtex \(folder)main"] 1766560000 "\(folder)main.aux" "\(folder)main.bbl" "\(folder)main" 1766560000 0
                  "\(folder)main.aux" 1766560000 90 c0ffee "pdflatex"
                  (generated)
                  "\(folder)main.bbl"
                  "\(folder)main.blg"
                ["pdflatex"] 1766560000 "main.tex" "main.pdf" "main" 1766560000 0
                  "main.tex" 1766560000 \(sourceSize) c0ffee ""
                  (generated)
                  "\(folder)main.aux"
                  "\(folder)main.log"

                """,
                "main.log": "This is pdfTeX, Version 3.14 (TeX Live 2023)\n(./main.tex\nPackage: natbib 2010/09/13 (error messages)\n\n\(citation)\n\n)\n",
                "main.blg": blg,
            ] { try Data(text.utf8).write(to: logs.appendingPathComponent(file)) }
            let orchestrator = BuildOrchestrator(executor: FakeExecutor(behaviors: [.success(chunks: [chunk(log)], pdf: nil)]))
            try await orchestrator.select(target: fixture.target, pipeline: .singlePass(stage))
            let outcome = try await orchestrator.build(id: try BuildID(rawValue: "again"))
            XCTAssertEqual(outcome.issues.map(\.message), expected, name)
            XCTAssertEqual(outcome.issues.map(\.file), expected.map { $0 == citation ? "main.tex" : $0 == both[0] ? "refs.bib" : nil }, name)
        }
    }

    /// R12M-09: `cd sub && latexmk main.tex` finds nothing to do for the paper in
    /// `sub`; the logs of another `main.tex`, in the project folder, are not its.
    func testLogsOfAnotherPaperAreNotRead() async throws {
        let fixture = try Fixture()
        defer { try? FileManager.default.removeItem(at: fixture.root) }
        for (folder, line) in [("", 3), ("sub/", 5)] {
            let directory = fixture.root.appendingPathComponent(folder)
            try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
            for (file, text) in [
                "main.tex": "source", "main.pdf": "%PDF-\(line)",
                "main.fdb_latexmk": "# Fdb version 4\n[\"pdflatex\"] 0 \"main.tex\" \"main.pdf\" \"main\" 0 0\n  \"main.tex\" 0 6 c0ffee \"\"\n  (generated)\n  \"main.log\"\n",
                "main.log": "This is pdfTeX, Version 3.14 (TeX Live 2023)\n(./main.tex\n\nLaTeX Warning: Reference `r' on page 1 undefined on input line \(line).\n\n)\n",
            ] { try Data(text.utf8).write(to: directory.appendingPathComponent(file)) }
            // Both papers were built before.
            let pdf = directory.appendingPathComponent("main.pdf").path
            try FileManager.default.setAttributes([.modificationDate: Date(timeIntervalSinceNow: -3600)], ofItemAtPath: pdf)
        }
        let target = try BuildTarget(projectRoot: fixture.root, sourcePath: "sub/main.tex", outputPDFPath: "sub/main.pdf", declaredGeneratedPaths: ["sub/main.pdf"])
        let log = chunk("Latexmk: Nothing to do for 'main.tex'.\nLatexmk: All targets (main.pdf) are up-to-date\n")
        let orchestrator = BuildOrchestrator(executor: FakeExecutor(behaviors: [.success(chunks: [log], pdf: nil)]))
        let authority = try ShellAuthority(source: .userConfiguration, approvedByUser: true, disclosure: "Test-approved custom build")
        let command = try LoginShellCommandPlan(shellExecutable: "/bin/sh", command: "cd sub && latexmk -pdf main.tex", authority: authority)
        try await orchestrator.select(target: target, pipeline: .custom(command))
        let outcome = try await orchestrator.build(id: try BuildID(rawValue: "sub"))
        XCTAssertEqual(outcome.issues.map { "\($0.file ?? "-"):\($0.line ?? 0)" }, ["sub/main.tex:5"])
    }

    func testShellRunsWithUnqualifiedTranscriptNamesKeepEarlierWarnings() async throws {
        let fixture = try Fixture()
        defer { try? FileManager.default.removeItem(at: fixture.root) }
        let first = "This is pdfTeX, Version 3.14\n(./main.tex\nLaTeX Warning: Missing reference on input line 7.\n)\nTranscript written on main.log.\n"
        let second = "This is pdfTeX, Version 3.14\n(./main.tex)\nTranscript written on main.log.\n"
        let authority = try ShellAuthority(source: .userConfiguration, approvedByUser: true, disclosure: "Test custom build")
        let command = try LoginShellCommandPlan(shellExecutable: "/bin/sh", command: "(cd a && pdflatex main); (cd b && pdflatex main)", authority: authority)
        let executor = FakeExecutor(behaviors: [.success(chunks: [chunk(first), chunk(second)], pdf: Data("%PDF-new".utf8))])
        let orchestrator = BuildOrchestrator(executor: executor)
        try await orchestrator.select(target: fixture.target, pipeline: .custom(command))
        let events = EventRecorder()
        let outcome = try await orchestrator.build(id: try BuildID(rawValue: "papers")) { await events.append($0) }
        XCTAssertEqual(outcome.issues.map(\.line), [7])
        let shown = await events.shownIssues()
        XCTAssertEqual(shown, outcome.issues)

        var shell = BuildLogParser(projectRoot: fixture.root)
        let warnings = shell.consume(first + second, channel: .standardOutput) + shell.finish()
        XCTAssertEqual(warnings.map(\.line), [7])
        XCTAssertTrue(shell.takeSuperseded().isEmpty)

        var parser = BuildLogParser(projectRoot: fixture.root)
        let log = "Latexmk: This is Latexmk\nRun number 1 of rule 'pdflatex'\n" + first
            + "Run number 2 of rule 'pdflatex'\n" + second
        let issues = parser.consume(log, channel: .standardOutput) + parser.finish()
        XCTAssertEqual(issues.map(\.line), [7])
        XCTAssertEqual(parser.takeSuperseded(), Set(issues.map(\.sequence)))
    }

    /// R12M-10: the build ends with what the last run of the document said, and
    /// the window that follows the events shows the same.
    func testIssuesOfAnEarlierRunAreReplaced() async throws {
        let fixture = try Fixture()
        defer { try? FileManager.default.removeItem(at: fixture.root) }
        func run(_ lines: [Int]) -> BuildProcessOutput {
            chunk("This is pdfTeX, Version 3.14 (TeX Live 2023)\n(./main.tex\n\n"
                + lines.map { "LaTeX Warning: Reference `r\($0)' on page 1 undefined on input line \($0).\n\n" }.joined()
                + ")\nTranscript written on main.log.\n")
        }
        let orchestrator = BuildOrchestrator(executor: FakeExecutor(behaviors: [
            .success(chunks: [run([3, 4, 5]), chunk("This is BibTeX, Version 0.99d\nWarning--empty year in k\n(There was 1 warning)\n"), run([4, 9])],
                     pdf: Data("%PDF-new".utf8)),
        ]))
        try await orchestrator.select(target: fixture.target, pipeline: .singlePass(.latexmk))
        let recorder = EventRecorder()
        let outcome = try await orchestrator.build(id: try BuildID(rawValue: "runs"), eventHandler: { await recorder.append($0) })
        XCTAssertEqual(outcome.issues.map(\.line), [4, nil, 9])
        let shown = await recorder.shownIssues()
        XCTAssertEqual(shown, outcome.issues)
    }

    /// R11M-09 with the installed latexmk: a LuaLaTeX run that prints no
    /// page and a `.latexmkrc` `$out_dir` both leave the old PDF in place,
    /// and neither build succeeds on it.
    func testRealLatexmkWithoutANewPDFFails() async throws {
        let searchPath = "/Library/TeX/texbin:/usr/local/bin:/opt/homebrew/bin:/usr/bin:/bin"
        for tool in ["latexmk", "lualatex", "pdflatex"] where !searchPath.split(separator: ":").contains(where: {
            FileManager.default.isExecutableFile(atPath: "\($0)/\(tool)")
        }) { throw XCTSkip("\(tool) is not installed") }
        let paper = "\\documentclass{article}\\begin{document}Paper\\end{document}\n"
        for (name, stage, second, rc) in [
            ("zero pages", BuildToolStage.latexmkLuaLaTeX, "\\documentclass{article}\\begin{document}\\end{document}\n", nil),
            ("out_dir", BuildToolStage.latexmk, paper.replacingOccurrences(of: "Paper", with: "Revised"), "$out_dir = 'build';\n"),
        ] as [(String, BuildToolStage, String, String?)] {
            let fixture = try Fixture()
            defer { try? FileManager.default.removeItem(at: fixture.root) }
            try Data(paper.utf8).write(to: fixture.sourceURL)
            let orchestrator = BuildOrchestrator(executor: RunnerExecutor(searchPath: searchPath))
            try await orchestrator.select(target: fixture.target, pipeline: .singlePass(stage))
            _ = try await orchestrator.build(id: try BuildID(rawValue: "first"))
            let old = try Data(contentsOf: fixture.outputURL)
            if let rc { try Data(rc.utf8).write(to: fixture.root.appendingPathComponent(".latexmkrc")) }
            try Data(second.utf8).write(to: fixture.sourceURL)
            do {
                _ = try await orchestrator.build(id: try BuildID(rawValue: "second"))
                XCTFail("\(name): the build succeeded on the old PDF")
            } catch {}
            XCTAssertEqual(try Data(contentsOf: fixture.outputURL), old, name)
            // Building again without a change: latexmk has nothing to do.
            if rc == nil {
                try Data(paper.utf8).write(to: fixture.sourceURL)
                _ = try await orchestrator.build(id: try BuildID(rawValue: "third"))
                let outcome = try await orchestrator.build(id: try BuildID(rawValue: "unchanged"))
                XCTAssertEqual(outcome.lifecycle.exitCode, 0, name)
            }
        }
    }

    /// R11M-38: a SyncTeX file too large to keep in memory is left as the
    /// build found it when the build fails, not deleted as if it had been absent.
    func testFailedBuildLeavesASyncTeXCompanionOverTheCapInPlace() async throws {
        let fixture = try Fixture()
        defer { try? FileManager.default.removeItem(at: fixture.root) }
        let synctexURL = fixture.root.appendingPathComponent("main.synctex.gz")
        try Data("%PDF-good".utf8).write(to: fixture.outputURL)
        let size = UInt64(BuildOrchestrator.maxBuildPDFBytes + 1)
        XCTAssertTrue(FileManager.default.createFile(atPath: synctexURL.path, contents: nil))
        let handle = try FileHandle(forWritingTo: synctexURL)
        try handle.truncate(atOffset: size)
        try handle.close()

        // The second run leaves the file alone; the first replaces it, and the old PDF needs the old one.
        for behavior in [FakeExecutor.Behavior.failureWritingSyncTeX(Data("bad".utf8)),
                         .failure(exitCode: 12, chunks: [], partialPDF: Data("%PDF-bad".utf8))] {
            let orchestrator = BuildOrchestrator(executor: FakeExecutor(behaviors: [behavior]))
            try await orchestrator.select(target: fixture.target, pipeline: .singlePass(.pdflatex))
            await XCTAssertThrowsErrorAsync(try await orchestrator.build(id: try BuildID(rawValue: "synctex-large"))) {
                XCTAssertEqual($0 as? BuildOrchestratorError, .processFailed(stage: 0, exitCode: 12))
            }
            XCTAssertEqual(try Data(contentsOf: fixture.outputURL), Data("%PDF-good".utf8))
            let attributes = try FileManager.default.attributesOfItem(atPath: synctexURL.path)
            XCTAssertEqual((attributes[.size] as? NSNumber)?.uint64Value, size)
        }
        XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: fixture.root.path).filter { $0.hasPrefix(".pitex-") }, [])
    }

    /// R6M-84: a non-empty file without a %PDF header is rejected as missingPDF
    /// even when the build command exited 0.
    func testNonPDFOutputWithExitZeroIsRejectedAsMissingPDF() async throws {
        let fixture = try Fixture()
        defer { try? FileManager.default.removeItem(at: fixture.root) }
        try Data("%PDF-good".utf8).write(to: fixture.outputURL)
        let orchestrator = BuildOrchestrator(executor: FakeExecutor(
            behaviors: [.success(chunks: [], pdf: Data("\n".utf8))]
        ))
        try await orchestrator.select(target: fixture.target, pipeline: .singlePass(.pdflatex))
        await XCTAssertThrowsErrorAsync(try await orchestrator.build(id: try BuildID(rawValue: "one-byte"))) {
            XCTAssertEqual($0 as? BuildOrchestratorError, .missingPDF)
        }
        XCTAssertEqual(try Data(contentsOf: fixture.outputURL), Data("%PDF-good".utf8))
    }

    /// R6BM-04: when no PDF existed before a preset build, a valid PDF copied
    /// into place by another program while the build fails without writing a
    /// PDF must not be unlinked.
    func testFailedFirstPresetBuildDoesNotDeleteConcurrentlySuppliedPDF() async throws {
        let fixture = try Fixture()
        defer { try? FileManager.default.removeItem(at: fixture.root) }
        let saved = Data("%PDF-1.4\n%saved-by-other\n%%EOF\n".utf8)
        let orchestrator = BuildOrchestrator(executor: FakeExecutor(
            behaviors: [.failure(exitCode: 1, chunks: [], partialPDF: nil)]
        ))
        try await orchestrator.select(target: fixture.target, pipeline: .singlePass(.latexmk))
        await XCTAssertThrowsErrorAsync(try await orchestrator.build(id: try BuildID(rawValue: "first-race")) { event in
            guard case .stageStarted = event else { return }
            try? saved.write(to: fixture.outputURL, options: .atomic)
        }) {
            XCTAssertEqual($0 as? BuildOrchestratorError, .outputReplacedDuringBuild(path: "main.pdf", keptAs: nil))
        }
        XCTAssertEqual(try Data(contentsOf: fixture.outputURL), saved)
    }

    /// R6BM-05: after an unfinished oversized restore (e.g. read-only folder),
    /// if the user repairs main.pdf before the next build, finishing the
    /// restore moves the old backup beside the repair instead of overwriting it.
    func testUnfinishedRestoreDoesNotOverwriteLaterUserRepair() async throws {
        try XCTSkipIf(getuid() == 0, "root ignores directory write bits")
        let fixture = try Fixture()
        defer {
            try? FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: fixture.root.path)
            try? FileManager.default.removeItem(at: fixture.root)
        }
        let output = fixture.outputURL
        try writeOversizedPDF(at: output, head: Data("%PDF-original".utf8))
        let orchestrator = BuildOrchestrator(executor: FakeExecutor(behaviors: [
            .failure(exitCode: 1, chunks: [], partialPDF: nil),
            .failure(exitCode: 1, chunks: [], partialPDF: nil),
        ]))
        try await orchestrator.select(target: fixture.target, pipeline: .singlePass(.pdflatex))

        let folder = output.deletingLastPathComponent()
        await XCTAssertThrowsErrorAsync(try await orchestrator.build(id: try BuildID(rawValue: "blocked")) { event in
            guard case .stageStarted = event else { return }
            try? Data("truncated".utf8).write(to: output)
            try? FileManager.default.setAttributes([.posixPermissions: 0o555], ofItemAtPath: folder.path)
        }) { XCTAssertEqual($0 as? BuildOrchestratorError, .artifactRestorationFailed) }

        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: folder.path)
        try Data("%PDF-repaired".utf8).write(to: output, options: .atomic)

        await XCTAssertThrowsErrorAsync(try await orchestrator.build(id: try BuildID(rawValue: "after-repair"))) {
            XCTAssertEqual($0 as? BuildOrchestratorError, .processFailed(stage: 0, exitCode: 1))
        }
        XCTAssertEqual(try Data(contentsOf: output), Data("%PDF-repaired".utf8))
        let kept = folder.appendingPathComponent("main (before failed build).pdf")
        XCTAssertEqual(try head(of: kept), Data("%PDF-ori".utf8))
        XCTAssertEqual(try restoreFiles(next: output), [])
    }

    /// R14M-04: a relative `Latexmk: Changing directory to 'sub/'` from an
    /// unscoped custom shell command must never flip `LogDirectory.isKnown`
    /// to true, validate a stale PDF, or refresh the recorder mtime; an
    /// absolute path inside the project does identify the folder, while an
    /// absolute path outside the project does not.
    func testRelativeChangingDirectoryNeverFlipsIsKnownForUnscopedShell() async throws {
        let fm = FileManager.default
        let authority = try ShellAuthority(source: .userConfiguration, approvedByUser: true, disclosure: "Test custom build")

        func runCase(changePath: String, expectedError: String?) async throws {
            let root = fm.temporaryDirectory.appendingPathComponent("BuildOrchestratorTests-r14m04-\(UUID().uuidString)")
            defer { try? fm.removeItem(at: root) }
            let sub = root.appendingPathComponent("sub", isDirectory: true)
            try fm.createDirectory(at: sub, withIntermediateDirectories: true)
            let old = Date(timeIntervalSince1970: 1_700_000_000)
            let mainURL = sub.appendingPathComponent("main.tex")
            let pdfURL = sub.appendingPathComponent("main.pdf")
            let flsURL = sub.appendingPathComponent("main.fls")
            try Data("\\documentclass{article}\\begin{document}Edited\\end{document}\n".utf8).write(to: mainURL)
            try Data("%PDF-old\n%%EOF\n".utf8).write(to: pdfURL)
            try Data("PWD \(sub.path)\nINPUT main.tex\nINPUT removed-notes.tex\nOUTPUT main.pdf\n".utf8).write(to: flsURL)
            try fm.setAttributes([.modificationDate: old], ofItemAtPath: pdfURL.path)
            try fm.setAttributes([.modificationDate: old], ofItemAtPath: flsURL.path)
            try fm.setAttributes([.modificationDate: Date()], ofItemAtPath: mainURL.path)

            let target = try BuildTarget(
                projectRoot: root,
                sourcePath: "sub/main.tex",
                outputPDFPath: "sub/main.pdf",
                declaredGeneratedPaths: ["sub/main.pdf", "sub/main.fls"]
            )
            let log = "Latexmk: This is Latexmk\n"
                + "Latexmk: Changing directory to '\(changePath)'\n"
                + "Latexmk: Nothing to do for 'main.tex'.\n"
                + "Latexmk: All targets (main.pdf) are up-to-date\n"
                + "Latexmk: Undoing directory change\n"
            let plan = try LoginShellCommandPlan(
                shellExecutable: "/bin/sh",
                command: "(cd other && latexmk -pdf -cd sub/main.tex)",
                authority: authority
            )
            let orchestrator = BuildOrchestrator(executor: FakeExecutor(behaviors: [.success(chunks: [chunk(log)], pdf: nil)]))
            try await orchestrator.select(target: target, pipeline: .custom(plan))
            if let expectedError {
                await XCTAssertThrowsErrorAsync(try await orchestrator.build(id: try BuildID(rawValue: "unscoped"))) {
                    XCTAssertEqual($0 as? BuildOrchestratorError, .processError(expectedError))
                }
                let modified = try XCTUnwrap(fm.attributesOfItem(atPath: flsURL.path)[.modificationDate] as? Date)
                XCTAssertEqual(modified, old, "unscoped check must not refresh .fls for \(changePath)")
            } else {
                let outcome = try await orchestrator.build(id: try BuildID(rawValue: "abs-inside"))
                XCTAssertEqual(outcome.lifecycle.exitCode, 0)
                let modified = try XCTUnwrap(fm.attributesOfItem(atPath: flsURL.path)[.modificationDate] as? Date)
                XCTAssertGreaterThan(modified, old, "absolute path inside project should verify and refresh .fls")
            }
        }

        try await runCase(changePath: "sub/", expectedError: "The build did not verify that sub/main.pdf is up to date.")
        try await runCase(changePath: "/srv/other-project/sub/", expectedError: "Build succeeded, but output was written to main.pdf instead of sub/main.pdf.")
        let absRoot = fm.temporaryDirectory.appendingPathComponent("BuildOrchestratorTests-r14m04-abs-\(UUID().uuidString)")
        defer { try? fm.removeItem(at: absRoot) }
        let absSub = absRoot.appendingPathComponent("sub", isDirectory: true)
        try fm.createDirectory(at: absSub, withIntermediateDirectories: true)
        let old = Date(timeIntervalSince1970: 1_700_000_000)
        try Data("source".utf8).write(to: absSub.appendingPathComponent("main.tex"))
        try Data("%PDF-old\n%%EOF\n".utf8).write(to: absSub.appendingPathComponent("main.pdf"))
        try Data("PWD \(absSub.path)\nINPUT main.tex\nOUTPUT main.pdf\n".utf8).write(to: absSub.appendingPathComponent("main.fls"))
        try fm.setAttributes([.modificationDate: old], ofItemAtPath: absSub.appendingPathComponent("main.pdf").path)
        try fm.setAttributes([.modificationDate: old], ofItemAtPath: absSub.appendingPathComponent("main.fls").path)
        let absTarget = try BuildTarget(
            projectRoot: absRoot,
            sourcePath: "sub/main.tex",
            outputPDFPath: "sub/main.pdf",
            declaredGeneratedPaths: ["sub/main.pdf", "sub/main.fls"]
        )
        let absLog = "Latexmk: This is Latexmk\n"
            + "Latexmk: Changing directory to '\(absSub.resolvingSymlinksInPath().path)/'\n"
            + "Latexmk: Nothing to do for 'main.tex'.\n"
            + "Latexmk: All targets (main.pdf) are up-to-date\n"
            + "Latexmk: Undoing directory change\n"
        let absPlan = try LoginShellCommandPlan(
            shellExecutable: "/bin/sh",
            command: "(cd other && latexmk -pdf -cd sub/main.tex)",
            authority: authority
        )
        let absOrch = BuildOrchestrator(executor: FakeExecutor(behaviors: [.success(chunks: [chunk(absLog)], pdf: nil)]))
        try await absOrch.select(target: absTarget, pipeline: .custom(absPlan))
        let absOutcome = try await absOrch.build(id: try BuildID(rawValue: "abs-inside"))
        XCTAssertEqual(absOutcome.lifecycle.exitCode, 0)
        let absModified = try XCTUnwrap(fm.attributesOfItem(atPath: absSub.appendingPathComponent("main.fls").path)[.modificationDate] as? Date)
        XCTAssertGreaterThan(absModified, old)
    }

    /// R14M-16: simple POSIX single- and double-quoted custom latexmk commands
    /// (including `{outdir}` and apostrophe escapes) keep `fixed = true`, while
    /// shell metacharacters outside single quotes and `$`/backtick/backslash
    /// inside double quotes stay unscoped (`fixed = false`).
    func testQuotedCustomLatexmkCommandsKeepFixedWorkingDirectory() async throws {
        let fm = FileManager.default
        let authority = try ShellAuthority(source: .userConfiguration, approvedByUser: true, disclosure: "Test custom build")

        let accepted: [(String, Bool)] = [
            ("latexmk -pdf -outdir='.' main.tex", false),
            ("latexmk -pdf -outdir='.pitex-live/main' 'main.tex'", true),
            ("latexmk -pdf \"main.tex\"", false),
            ("latexmk -pdf -outdir='.pitex-live/main' 'it'\\''s main.tex'", false),
            ("/usr/bin/latexmk -pdf -outdir='.' 'main.tex'", false),
        ]
        for (command, live) in accepted {
            let root = fm.temporaryDirectory.appendingPathComponent("BuildOrchestratorTests-r14m16-\(UUID().uuidString)")
            defer { try? fm.removeItem(at: root) }
            try fm.createDirectory(at: root, withIntermediateDirectories: true)
            let mainURL = root.appendingPathComponent("main.tex")
            try Data("source".utf8).write(to: mainURL)
            let target: BuildTarget = live
                ? try BuildTarget.live(projectRoot: root, sourcePath: "main.tex")
                : try BuildTarget(projectRoot: root, sourcePath: "main.tex", outputPDFPath: "main.pdf",
                                  declaredGeneratedPaths: ["main.pdf", "main.fls"])
            let pdfURL = root.appendingPathComponent(target.outputPDFPath)
            let flsURL = pdfURL.deletingPathExtension().appendingPathExtension("fls")
            try fm.createDirectory(at: pdfURL.deletingLastPathComponent(), withIntermediateDirectories: true)
            let old = Date(timeIntervalSince1970: 1_700_000_000)
            try Data("%PDF-old\n%%EOF\n".utf8).write(to: pdfURL)
            try Data("PWD \(root.path)\nINPUT main.tex\nOUTPUT \(target.outputPDFPath)\n".utf8).write(to: flsURL)
            try fm.setAttributes([.modificationDate: old], ofItemAtPath: pdfURL.path)
            try fm.setAttributes([.modificationDate: old], ofItemAtPath: flsURL.path)
            try fm.setAttributes([.modificationDate: Date()], ofItemAtPath: mainURL.path)

            let log = "Latexmk: Nothing to do for 'main.tex'.\nLatexmk: All targets (\(target.outputPDFPath)) are up-to-date\n"
            let plan = try LoginShellCommandPlan(shellExecutable: "/bin/sh", command: command, authority: authority)
            let orch = BuildOrchestrator(executor: FakeExecutor(behaviors: [.success(chunks: [chunk(log)], pdf: nil)]))
            try await orch.select(target: target, pipeline: .custom(plan))
            let outcome = try await orch.build(id: try BuildID(rawValue: "quoted"))
            XCTAssertEqual(outcome.lifecycle.exitCode, 0, command)
            let modified = try XCTUnwrap(fm.attributesOfItem(atPath: flsURL.path)[.modificationDate] as? Date)
            XCTAssertGreaterThan(modified, old, command)
        }

        let rejected = [
            "latexmk -pdf \"$FILE\"",
            "latexmk -pdf \"`echo main.tex`\"",
            "latexmk -pdf \"main\\.tex\"",
            "latexmk -pdf $(echo main.tex)",
            "latexmk -pdf main.tex > out.log",
            "latexmk -pdf main.tex | tee out.log",
            "latexmk -e 'chdir \"other\"' main.tex",
            "(cd other && latexmk -pdf main.tex)",
            "cd other && pdflatex main.tex",
        ]
        for command in rejected {
            let fixture = try Fixture(extraGenerated: ["main.fls"])
            defer { try? fm.removeItem(at: fixture.root) }
            let old = Date(timeIntervalSince1970: 1_700_000_000)
            let flsURL = fixture.resolved("main.fls")
            try Data("%PDF-old\n%%EOF\n".utf8).write(to: fixture.outputURL)
            try Data("PWD \(fixture.root.path)\nINPUT main.tex\nOUTPUT main.pdf\n".utf8).write(to: flsURL)
            try fm.setAttributes([.modificationDate: old], ofItemAtPath: fixture.outputURL.path)
            try fm.setAttributes([.modificationDate: old], ofItemAtPath: flsURL.path)
            try fm.setAttributes([.modificationDate: Date()], ofItemAtPath: fixture.sourceURL.path)

            let log = "Latexmk: Nothing to do for 'main.tex'.\nLatexmk: All targets (main.pdf) are up-to-date\n"
            let plan = try LoginShellCommandPlan(shellExecutable: "/bin/sh", command: command, authority: authority)
            let orch = BuildOrchestrator(executor: FakeExecutor(behaviors: [.success(chunks: [chunk(log)], pdf: nil)]))
            try await orch.select(target: fixture.target, pipeline: .custom(plan))
            await XCTAssertThrowsErrorAsync(try await orch.build(id: try BuildID(rawValue: "rejected"))) {
                XCTAssertEqual($0 as? BuildOrchestratorError,
                               .processError("The build did not verify that main.pdf is up to date."), command)
            }
            let modified = try XCTUnwrap(fm.attributesOfItem(atPath: flsURL.path)[.modificationDate] as? Date)
            XCTAssertEqual(modified, old, command)
        }
    }

    /// R14M-50: simple `&&`/`;` chains of TeX/BibTeX/Biber/makeindex/latexmk
    /// commands clear resolved pass-1 warnings on pass 2, while commands that
    /// may change directory (`cd other && pdflatex ...`, subshells, `pushd`)
    /// stay unscoped and preserve earlier warnings.
    func testSimpleTexCommandChainsClearResolvedPassOneWarnings() async throws {
        let fm = FileManager.default
        let authority = try ShellAuthority(source: .userConfiguration, approvedByUser: true, disclosure: "Test custom build")
        let pass1 = "This is pdfTeX, Version 3.14\n(./main.tex\nLaTeX Warning: Reference `sec:end' on page 1 undefined on input line 3.\n)\nTranscript written on main.log.\n"
        let pass2 = "This is pdfTeX, Version 3.14\n(./main.tex)\nTranscript written on main.log.\n"

        for command in [
            "pdflatex -interaction=nonstopmode main.tex && pdflatex -interaction=nonstopmode main.tex",
            "pdflatex main.tex && bibtex main && pdflatex main.tex && pdflatex main.tex",
            "xelatex \"main.tex\"; biber 'main'; makeindex main; xelatex \"main.tex\"",
        ] {
            let fixture = try Fixture()
            defer { try? fm.removeItem(at: fixture.root) }
            let plan = try LoginShellCommandPlan(shellExecutable: "/bin/sh", command: command, authority: authority)
            let orch = BuildOrchestrator(executor: FakeExecutor(behaviors: [
                .success(chunks: [chunk(pass1), chunk(pass2)], pdf: Data("%PDF-new".utf8)),
            ]))
            try await orch.select(target: fixture.target, pipeline: .custom(plan))
            let events = EventRecorder()
            let outcome = try await orch.build(id: try BuildID(rawValue: "chain")) { await events.append($0) }
            XCTAssertTrue(outcome.issues.isEmpty, "resolved pass-1 warning should clear for \(command)")
            let shown = await events.shownIssues()
            XCTAssertEqual(shown, outcome.issues, command)
        }

        for command in [
            "cd other && pdflatex main.tex && pdflatex main.tex",
            "(cd other && pdflatex main.tex) && pdflatex main.tex",
            "pushd other && pdflatex main.tex",
        ] {
            let fixture = try Fixture()
            defer { try? fm.removeItem(at: fixture.root) }
            let plan = try LoginShellCommandPlan(shellExecutable: "/bin/sh", command: command, authority: authority)
            let orch = BuildOrchestrator(executor: FakeExecutor(behaviors: [
                .success(chunks: [chunk(pass1), chunk(pass2)], pdf: Data("%PDF-new".utf8)),
            ]))
            try await orch.select(target: fixture.target, pipeline: .custom(plan))
            let outcome = try await orch.build(id: try BuildID(rawValue: "unscoped-chain"))
            XCTAssertEqual(outcome.issues.map(\.line), [3], "unscoped command must keep pass-1 warning: \(command)")
        }
    }

    /// R14M-51: `BuildLogParser.lines(of:matching:)` and incremental `Filter`
    /// split CRLF (`\r\n`) logs properly, including chunks split between `\r`
    /// and `\n`.
    func testBuildLogFilterSplitsCRLFAndStreamingCRLFChunks() {
        let crlfLog = "Line 1 normal\r\nLine 2 error here\r\nLine 3 normal\r\n"
        XCTAssertEqual(BuildLogParser.lines(of: crlfLog, matching: "error"), "Line 2 error here")
        XCTAssertEqual(BuildLogParser.lines(of: crlfLog, matching: ""), crlfLog)

        var filter = BuildLogParser.Filter()
        XCTAssertEqual(filter.lines(of: crlfLog, matching: "error"), "Line 2 error here")

        // Streaming chunks split right between `\r` and `\n`.
        var streaming = BuildLogParser.Filter()
        let chunks = ["Line 1 normal\r", "\nLine 2 err", "or here\r", "\nLine 3 normal\r", "\nLine 4 ERROR\r\n"]
        var built = ""
        for piece in chunks {
            built += piece
            XCTAssertEqual(
                streaming.lines(of: built, matching: "error"),
                BuildLogParser.lines(of: built, matching: "error"),
                built.debugDescription
            )
        }
        XCTAssertEqual(streaming.lines(of: built, matching: "error"), "Line 2 error here\nLine 4 ERROR")

        // Randomized incremental invariant across LF, CRLF, lone CR, and UTF-8.
        var seed: UInt64 = 97
        func random(_ bound: Int) -> Int {
            seed = seed &* 6364136223846793005 &+ 1442695040888963407
            return Int((seed >> 33) % UInt64(bound))
        }
        let pieces = ["Warn", "warning", "\r", "\n", "\r\n", "ok\r\n", "한 warn\r", "ERROR\r\n"]
        for _ in 0..<40 {
            var inc = BuildLogParser.Filter()
            var log = ""
            var query = "warn"
            for step in 0..<35 {
                if random(10) == 0 { log = String(log.suffix(random(log.count + 1))) }
                if step == 18 { query = "error" }
                log += pieces[random(pieces.count)]
                XCTAssertEqual(inc.lines(of: log, matching: query), BuildLogParser.lines(of: log, matching: query), log.debugDescription)
            }
        }
    }

    /// R14M-23: `hasNewerSource` canonicalizes symlinked recorder paths, checks
    /// `$aux_dir` for `.fls`, and maps SSH sibling inputs via `projectRoot`.
    func testHasNewerSourceHandlesSymlinksAuxDirAndSSHSiblings() async throws {
        let fm = FileManager.default
        let base = fm.temporaryDirectory.appendingPathComponent("BuildOrchestratorTests-r14m23-\(UUID().uuidString)")
        defer { try? fm.removeItem(at: base) }
        try fm.createDirectory(at: base, withIntermediateDirectories: true)
        let old = Date(timeIntervalSinceNow: -100)
        let mid = Date(timeIntervalSinceNow: -50)
        let now = Date()

        // P3a: symlinked project root in `.fls` PWD with newer same-stem `main.bbl`.
        do {
            let realProj = base.appendingPathComponent("real", isDirectory: true)
            let linkProj = base.appendingPathComponent("link", isDirectory: true)
            try fm.createDirectory(at: realProj, withIntermediateDirectories: true)
            try fm.createSymbolicLink(at: linkProj, withDestinationURL: realProj)
            try Data("\\documentclass{article}\n".utf8).write(to: realProj.appendingPathComponent("main.tex"))
            try Data("%PDF-1.4\n%%EOF\n".utf8).write(to: realProj.appendingPathComponent("main.pdf"))
            try Data("%PDF-1.4\n%%EOF\n".utf8).write(to: realProj.appendingPathComponent("paper.pdf"))
            try Data("\\begin{thebibliography}{1}\\end{thebibliography}\n".utf8).write(to: realProj.appendingPathComponent("main.bbl"))
            try Data("PWD \(linkProj.path)\nINPUT main.tex\nINPUT main.bbl\nOUTPUT main.pdf\n".utf8)
                .write(to: realProj.appendingPathComponent("main.fls"))
            try fm.setAttributes([.modificationDate: old], ofItemAtPath: realProj.appendingPathComponent("main.tex").path)
            try fm.setAttributes([.modificationDate: mid], ofItemAtPath: realProj.appendingPathComponent("main.pdf").path)
            try fm.setAttributes([.modificationDate: now], ofItemAtPath: realProj.appendingPathComponent("main.bbl").path)

            let target = try BuildTarget(projectRoot: linkProj, sourcePath: "main.tex", outputPDFPath: "main.pdf",
                                         declaredGeneratedPaths: ["main.pdf", "main.fls"])
            let orch = BuildOrchestrator(executor: FakeExecutor(behaviors: [
                .success(chunks: [chunk("Output written on paper.pdf (1 page, 8 bytes).\n")], pdf: nil),
            ]))
            try await orch.select(target: target, pipeline: .singlePass(.pdflatex))
            let outcome = try await orch.build(id: try BuildID(rawValue: "p3a"))
            XCTAssertEqual(outcome.lifecycle.exitCode, 0)
        }

        // P3b: `$aux_dir = 'aux'` with `aux/main.fls` listing edited `ch1.tex`.
        do {
            let proj = base.appendingPathComponent("auxdir", isDirectory: true)
            let aux = proj.appendingPathComponent("aux", isDirectory: true)
            try fm.createDirectory(at: aux, withIntermediateDirectories: true)
            try Data("$aux_dir = 'aux';\n".utf8).write(to: proj.appendingPathComponent(".latexmkrc"))
            try Data("\\documentclass{article}\n".utf8).write(to: proj.appendingPathComponent("main.tex"))
            try Data("Edited chapter\n".utf8).write(to: proj.appendingPathComponent("ch1.tex"))
            try Data("%PDF-old\n%%EOF\n".utf8).write(to: proj.appendingPathComponent("main.pdf"))
            try Data("%PDF-other\n%%EOF\n".utf8).write(to: proj.appendingPathComponent("paper.pdf"))
            try Data("PWD \(proj.path)\nINPUT main.tex\nINPUT ch1.tex\nOUTPUT main.pdf\n".utf8)
                .write(to: aux.appendingPathComponent("main.fls"))
            try fm.setAttributes([.modificationDate: old], ofItemAtPath: proj.appendingPathComponent("main.tex").path)
            try fm.setAttributes([.modificationDate: mid], ofItemAtPath: proj.appendingPathComponent("main.pdf").path)
            try fm.setAttributes([.modificationDate: now], ofItemAtPath: proj.appendingPathComponent("ch1.tex").path)

            let target = try BuildTarget(projectRoot: proj, sourcePath: "main.tex", outputPDFPath: "main.pdf",
                                         declaredGeneratedPaths: ["main.pdf"])
            let orch = BuildOrchestrator(executor: FakeExecutor(behaviors: [
                .success(chunks: [chunk("Output written on paper.pdf (1 page, 8 bytes).\n")], pdf: nil),
            ]))
            try await orch.select(target: target, pipeline: .singlePass(.latexmk))
            await XCTAssertThrowsErrorAsync(try await orch.build(id: try BuildID(rawValue: "p3b"))) {
                XCTAssertEqual($0 as? BuildOrchestratorError,
                               .processError("Build succeeded, but output was written to paper.pdf instead of main.pdf."))
            }
        }

        // P3c: SSH sibling input `/device/common/ch1.tex` (both with non-existent device path
        // and when the device path also exists locally with `placedOutputs` / `onDevice: true`).
        for collideLocally in [false, true] {
            let proj = base.appendingPathComponent("ssh-\(collideLocally)", isDirectory: true)
            let paper = proj.appendingPathComponent("paper", isDirectory: true)
            let common = proj.appendingPathComponent("common", isDirectory: true)
            let deviceRoot = base.appendingPathComponent("device-collision-\(collideLocally)", isDirectory: true)
            let devicePaper = deviceRoot.appendingPathComponent("paper", isDirectory: true)
            try fm.createDirectory(at: paper, withIntermediateDirectories: true)
            try fm.createDirectory(at: common, withIntermediateDirectories: true)
            if collideLocally {
                try fm.createDirectory(at: devicePaper, withIntermediateDirectories: true)
            }
            let devicePrefix = collideLocally ? deviceRoot.path : "/device"
            try Data("\\documentclass{article}\n".utf8).write(to: paper.appendingPathComponent("main.tex"))
            try Data("Edited shared\n".utf8).write(to: common.appendingPathComponent("ch1.tex"))
            try Data("%PDF-old\n%%EOF\n".utf8).write(to: paper.appendingPathComponent("main.pdf"))
            try Data("%PDF-other\n%%EOF\n".utf8).write(to: paper.appendingPathComponent("paper.pdf"))
            try Data("PWD \(devicePrefix)/paper\nINPUT main.tex\nINPUT \(devicePrefix)/common/ch1.tex\nOUTPUT main.pdf\n".utf8)
                .write(to: paper.appendingPathComponent("main.fls"))
            try fm.setAttributes([.modificationDate: old], ofItemAtPath: paper.appendingPathComponent("main.tex").path)
            try fm.setAttributes([.modificationDate: mid], ofItemAtPath: paper.appendingPathComponent("main.pdf").path)
            try fm.setAttributes([.modificationDate: now], ofItemAtPath: common.appendingPathComponent("ch1.tex").path)

            let target = try BuildTarget(projectRoot: proj, sourcePath: "paper/main.tex", outputPDFPath: "paper/main.pdf",
                                         declaredGeneratedPaths: ["paper/main.pdf"])
            let executor = FakeExecutor(
                behaviors: [.success(chunks: [chunk("Output written on paper.pdf (1 page, 8 bytes).\n")], pdf: nil)],
                pdfPath: "paper/main.pdf",
                writes: collideLocally ? .placed : .inPlace
            )
            let orch = BuildOrchestrator(executor: executor)
            try await orch.select(target: target, pipeline: .singlePass(.pdflatex))
            await XCTAssertThrowsErrorAsync(try await orch.build(id: try BuildID(rawValue: "p3c"))) {
                XCTAssertEqual($0 as? BuildOrchestratorError,
                               .processError("Build succeeded, but output was written to paper.pdf instead of paper/main.pdf."))
            }
        }
    }

    /// R14M-24: `TeXRecorder` canonicalizes symlinked `projectRoot` /
    /// `workingDirectory` and anchors project-root device `PWD` at `root`
    /// without doubling nested target prefixes (`paper/paper/main.tex`).
    func testTeXRecorderCanonicalizesSymlinkedRootAndProjectRootDevicePWD() throws {
        let fm = FileManager.default
        let base = fm.temporaryDirectory.appendingPathComponent("TeXRecorderTests-r14m24-\(UUID().uuidString)")
        defer { try? fm.removeItem(at: base) }
        let realMirror = base.appendingPathComponent("real_mirror", isDirectory: true)
        let linkMirror = base.appendingPathComponent("link_mirror", isDirectory: true)
        try fm.createDirectory(at: realMirror.appendingPathComponent("paper"), withIntermediateDirectories: true)
        try fm.createDirectory(at: realMirror.appendingPathComponent("shared"), withIntermediateDirectories: true)
        try fm.createSymbolicLink(at: linkMirror, withDestinationURL: realMirror)

        let workingDir = linkMirror.appendingPathComponent("paper").resolvingSymlinksInPath().standardizedFileURL
        let canonicalMirror = realMirror.resolvingSymlinksInPath().standardizedFileURL

        // Symlinked projectRoot + nested device PWD maps sibling inputs to real mirror.
        let nestedFls = """
        PWD /srv/proj/paper
        INPUT /srv/proj/shared/defs.tex
        INPUT /srv/proj/paper/main.tex
        """
        let nested = TeXRecorder(nestedFls, workingDirectory: workingDir, projectRoot: linkMirror, onDevice: true)
        XCTAssertEqual(nested.inputs, [
            canonicalMirror.appendingPathComponent("shared/defs.tex").path,
            canonicalMirror.appendingPathComponent("paper/main.tex").path,
        ])

        // Device PWD at remote project root with absolute inputs does not double `paper/`.
        let rootAbsFls = """
        PWD /srv/proj
        INPUT /srv/proj/shared/defs.tex
        INPUT /srv/proj/paper/main.tex
        """
        let rootAbs = TeXRecorder(rootAbsFls, workingDirectory: workingDir, projectRoot: linkMirror, onDevice: true)
        XCTAssertEqual(rootAbs.inputs, [
            canonicalMirror.appendingPathComponent("shared/defs.tex").path,
            canonicalMirror.appendingPathComponent("paper/main.tex").path,
        ])

        // Device PWD at remote project root with relative inputs anchors at root without doubling.
        let rootRelFls = """
        PWD /srv/proj
        INPUT paper/main.tex
        INPUT ./paper/sec1.tex
        INPUT shared/defs.tex
        OUTPUT paper/main.pdf
        """
        let rootRel = TeXRecorder(rootRelFls, workingDirectory: workingDir, projectRoot: linkMirror, onDevice: true)
        XCTAssertEqual(rootRel.inputs, [
            canonicalMirror.appendingPathComponent("paper/main.tex").path,
            canonicalMirror.appendingPathComponent("paper/sec1.tex").path,
            canonicalMirror.appendingPathComponent("shared/defs.tex").path,
        ])
        XCTAssertEqual(rootRel.outputs, [canonicalMirror.appendingPathComponent("paper/main.pdf").path])
    }
}

/// A sparse file one byte over the in-memory PDF cap.
private func writeOversizedPDF(at url: URL, head: Data = Data("%PDF-1.7\n".utf8)) throws {
    try head.write(to: url)
    let handle = try FileHandle(forWritingTo: url)
    defer { try? handle.close() }
    try handle.truncate(atOffset: UInt64(BuildOrchestrator.maxBuildPDFBytes + 1))
}

private func head(of url: URL) throws -> Data? {
    let handle = try FileHandle(forReadingFrom: url)
    defer { try? handle.close() }
    return try handle.read(upToCount: 8)
}

private func fileSize(_ url: URL) throws -> UInt64 {
    try XCTUnwrap((try FileManager.default.attributesOfItem(atPath: url.path)[.size] as? NSNumber)?.uint64Value)
}

private func restoreFiles(next output: URL) throws -> [String] {
    try FileManager.default.contentsOfDirectory(atPath: output.deletingLastPathComponent().path)
        .filter { $0.contains("pitex-restore") }
}

/// The macOS executor's launch path: the real runner, an engine-less PATH,
/// a spawn failure reported as the engine message, and the output streamed.
private struct RunnerExecutor: BuildProcessExecuting {
    let searchPath: String

    func execute(
        _ request: BuildProcessRequest,
        output: @escaping @Sendable (BuildProcessOutput) async -> Void
    ) async throws -> BuildProcessResult {
        guard case let .direct(plan) = request.command else { throw BuildProcessExecutorError.launchFailed("direct only") }
        do {
            let result = try await ProcessRunner().run(
                DirectCommandPlan(
                    executable: plan.executable, arguments: plan.arguments,
                    workingDirectory: plan.workingDirectory,
                    environment: .inherit(overrides: ["PATH": searchPath])
                ),
                projectRoot: request.projectRoot,
                sourceDirectory: request.sourceDirectory,
                outputHandler: { chunk in
                    await output(BuildProcessOutput(
                        channel: chunk.channel == .standardOutput ? .standardOutput : .standardError, bytes: chunk.bytes))
                }
            )
            guard case let .exited(code) = result.termination else { return BuildProcessResult(exitCode: 1) }
            return BuildProcessResult(exitCode: code)
        } catch let ProcessRunnerError.spawnFailed(code) {
            throw BuildProcessExecutorError.engineLaunchFailed(plan, searchPath: searchPath, code: code)
        }
    }

    func cancel(buildID: BuildID) async {}
}

private struct Fixture {
    let root: URL
    let sourceURL: URL
    let outputURL: URL
    let target: BuildTarget

    init(extraGenerated: Set<String> = []) throws {
        root = FileManager.default.temporaryDirectory
            .appendingPathComponent("BuildOrchestratorTests-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: false)
        sourceURL = root.appendingPathComponent("main.tex")
        outputURL = root.appendingPathComponent("main.pdf")
        try Data("source".utf8).write(to: sourceURL)
        target = try BuildTarget(
            projectRoot: root,
            sourcePath: "main.tex",
            outputPDFPath: "main.pdf",
            declaredGeneratedPaths: extraGenerated.union(["main.pdf"]),
            buildDirectoryPath: extraGenerated.contains("build") ? "build" : nil
        )
    }

    /// A nested-source project built into `.pitex-live/`.
    init(liveSourcePath: String) throws {
        root = FileManager.default.temporaryDirectory
            .appendingPathComponent("BuildOrchestratorTests-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: false)
        sourceURL = root.appendingPathComponent(liveSourcePath)
        try FileManager.default.createDirectory(
            at: sourceURL.deletingLastPathComponent(),
            withIntermediateDirectories: true
        )
        try Data("source".utf8).write(to: sourceURL)
        target = try BuildTarget.live(projectRoot: root, sourcePath: liveSourcePath)
        outputURL = target.projectRoot.appendingPathComponent(target.outputPDFPath)
    }

    /// Paths resolved the way `BuildTarget` sees them (project root has
    /// symlinks resolved at initialization).
    func resolved(_ relativePath: String) -> URL {
        target.projectRoot.appendingPathComponent(relativePath)
    }
}

private actor FakeExecutor: BuildProcessExecuting {
    enum Behavior: Sendable {
        case success(chunks: [BuildProcessOutput], pdf: Data?)
        case failure(exitCode: Int32, chunks: [BuildProcessOutput], partialPDF: Data?)
        /// A failed run that also replaces `main.synctex.gz`, as TeX does.
        case failureWritingSyncTeX(Data)
        case toolMissing(String)
        case waitForCancellation(partialPDF: Data?)
    }

    private var behaviors: [Behavior]
    private var requests: [BuildProcessRequest] = []
    private var pending: CheckedContinuation<BuildProcessResult, any Error>?
    private var pendingRequest: BuildProcessRequest?
    private var pendingPartialPDF: Data?
    private var startedWaiters: [CheckedContinuation<Void, Never>] = []
    private let pdfPath: String
    /// How the fake writes its PDF: in place, as TeX engines and latexmk
    /// do; renamed in by the command itself (a custom build's `mv`); or
    /// renamed in and reported, as a remote build's fetch does.
    enum Writes: Sendable { case inPlace, renamed, placed }
    private let writes: Writes

    init(behaviors: [Behavior], pdfPath: String = "main.pdf", writes: Writes = .inPlace) {
        self.behaviors = behaviors
        self.pdfPath = pdfPath
        self.writes = writes
    }

    private func result(_ exitCode: Int32, wrote: FileIdentity?) -> BuildProcessResult {
        BuildProcessResult(exitCode: exitCode, placedOutputs: writes == .placed ? Set([wrote].compactMap { $0 }) : nil)
    }

    func execute(
        _ request: BuildProcessRequest,
        output: @escaping @Sendable (BuildProcessOutput) async -> Void
    ) async throws -> BuildProcessResult {
        requests.append(request)
        guard !behaviors.isEmpty else { throw BuildProcessExecutorError.launchFailed("unexpected request") }
        let behavior = behaviors.removeFirst()
        switch behavior {
        case let .success(chunks, pdf):
            for chunk in chunks { await output(chunk) }
            return result(0, wrote: try write(pdf, for: request))
        case let .failure(exitCode, chunks, partialPDF):
            for chunk in chunks { await output(chunk) }
            return result(exitCode, wrote: try write(partialPDF, for: request))
        case let .failureWritingSyncTeX(data):
            try data.write(to: request.projectRoot.appendingPathComponent("main.synctex.gz"), options: .atomic)
            return result(12, wrote: try write(Data("%PDF-bad".utf8), for: request))
        case let .toolMissing(tool):
            throw BuildProcessExecutorError.toolNotFound(tool)
        case let .waitForCancellation(partialPDF):
            pendingRequest = request
            pendingPartialPDF = partialPDF
            let waiters = startedWaiters
            startedWaiters.removeAll()
            for waiter in waiters { waiter.resume() }
            return try await withCheckedThrowingContinuation { continuation in
                pending = continuation
            }
        }
    }

    func cancel(buildID: BuildID) async {
        guard let pendingRequest, pendingRequest.buildID == buildID, let pending else { return }
        let wrote = try? write(pendingPartialPDF, for: pendingRequest)
        self.pending = nil
        self.pendingRequest = nil
        pendingPartialPDF = nil
        pending.resume(returning: result(0, wrote: wrote ?? nil))
    }

    func waitUntilStarted() async {
        if pendingRequest != nil { return }
        await withCheckedContinuation { continuation in
            startedWaiters.append(continuation)
        }
    }

    func requestCount() -> Int { requests.count }

    func executables() -> [String] {
        requests.compactMap {
            if case let .direct(plan) = $0.command { return plan.executable }
            return nil
        }
    }

    func directArguments() -> [[String]] {
        requests.compactMap {
            if case let .direct(plan) = $0.command { return plan.arguments }
            return nil
        }
    }

    func directEnvironments() -> [EnvironmentPolicy] {
        requests.compactMap {
            if case let .direct(plan) = $0.command { return plan.environment }
            return nil
        }
    }

    func shellCommands() -> [String] {
        requests.compactMap {
            if case let .loginShell(plan) = $0.command { return plan.command }
            return nil
        }
    }

    private func write(_ data: Data?, for request: BuildProcessRequest) throws -> FileIdentity? {
        guard let data else { return nil }
        let url = request.projectRoot.appendingPathComponent(pdfPath)
        try FileManager.default.createDirectory(
            at: url.deletingLastPathComponent(),
            withIntermediateDirectories: true
        )
        // In place, as pdfTeX, LuaTeX and xdvipdfmx (through latexmk 4.83)
        // write it, or renamed into place.
        try data.write(to: url, options: writes == .inPlace ? [] : .atomic)
        return try FileStamp.of(url)?.identity
    }
}

private actor EventRecorder {
    private var events: [BuildEvent] = []
    func append(_ event: BuildEvent) { events.append(event) }
    /// The issues a window that follows the events ends with.
    func shownIssues() -> [BuildIssueRecord] {
        events.reduce(into: []) { shown, event in
            if case let .issue(issue) = event { shown.append(issue) }
            if case let .issuesReplaced(issues) = event { shown = issues }
        }
    }
    func logSequences() -> [UInt64] {
        events.compactMap {
            if case let .log(entry) = $0 { return entry.sequence }
            return nil
        }
    }
    func joinedLog() -> String {
        events.compactMap {
            if case let .log(entry) = $0 { return entry.text }
            return nil
        }.joined()
    }
}

private func chunk(
    _ text: String,
    channel: BuildLogChannel = .standardOutput
) -> BuildProcessOutput {
    BuildProcessOutput(channel: channel, bytes: Data(text.utf8))
}

private extension BuildLifecycle {
    var exitCode: Int32? {
        if case let .succeeded(exitCode, _) = self { return exitCode }
        return nil
    }
}

private func XCTAssertThrowsErrorAsync<T>(
    _ expression: @autoclosure () async throws -> T,
    _ errorHandler: (any Error) -> Void = { _ in }
) async {
    do {
        _ = try await expression()
        XCTFail("Expected expression to throw")
    } catch {
        errorHandler(error)
    }
}
