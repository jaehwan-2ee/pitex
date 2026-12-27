import AppPorts
import XCTest

/// The history row model — the same cases as the Linux `agent.rs` tests.
final class AgentSessionHistoryTests: XCTestCase {
    func testTheBadgeComesFromTheFilePrefix() {
        XCTAssertEqual(AgentSessionHistory.source(fileName: "claude-0b1c.jsonl"), "claude")
        XCTAssertEqual(AgentSessionHistory.source(fileName: "agy-x.jsonl"), "agy")
        // Retired direct backends: recognised so their old mirrors stay hidden, never opened as pi.
        XCTAssertEqual(AgentSessionHistory.source(fileName: "codex-x.jsonl"), "codex")
        XCTAssertEqual(AgentSessionHistory.source(fileName: "grok-x.jsonl"), "grok")
        XCTAssertEqual(AgentSessionHistory.source(fileName: "2026-11-20T10-00-00_abc.jsonl"), "pi")
        XCTAssertEqual(AgentSessionHistory.source(fileName: "claudette.jsonl"), "pi")
        XCTAssertEqual(AgentSessionHistory.sourceLabel("claude"), "Claude Code")
        XCTAssertEqual(AgentSessionHistory.sourceLabel("agy"), "Antigravity")
        XCTAssertEqual(AgentSessionHistory.sourceLabel("pi"), "pi")
    }

    func testARestartReopensOnlyASavedChatOfTheSameBackend() {
        let saved: (String) -> Bool = { $0 != "/s/claude-new.jsonl" }
        XCTAssertEqual(AgentSessionHistory.reopenable(sessionFile: "/s/claude-a.jsonl", backend: "claude", exists: saved), "/s/claude-a.jsonl")
        XCTAssertEqual(AgentSessionHistory.reopenable(sessionFile: "/s/2026_abc.jsonl", backend: "pi", exists: saved), "/s/2026_abc.jsonl")
        XCTAssertNil(AgentSessionHistory.reopenable(sessionFile: "/s/claude-a.jsonl", backend: "agy", exists: saved), "another backend")
        XCTAssertNil(AgentSessionHistory.reopenable(sessionFile: "/s/claude-new.jsonl", backend: "claude", exists: saved), "nothing on disk yet")
        XCTAssertNil(AgentSessionHistory.reopenable(sessionFile: nil, backend: "claude", exists: saved))
        XCTAssertNil(AgentSessionHistory.reopenable(sessionFile: "", backend: "pi", exists: saved))
    }

    func testRelativeAge() {
        let now = Date(timeIntervalSince1970: 1_800_000_000)
        func ago(_ seconds: TimeInterval) -> AgentSessionHistory.Age {
            AgentSessionHistory.age(of: now.addingTimeInterval(-seconds), now: now)
        }
        XCTAssertEqual(ago(20), .justNow)
        XCTAssertEqual(ago(-9), .justNow, "a clock a little ahead is still now")
        XCTAssertEqual(ago(5 * 60), .minutes(5))
        XCTAssertEqual(ago(3 * 3_600 + 59), .hours(3))
        XCTAssertEqual(ago(30 * 3_600), .yesterday)
        XCTAssertEqual(ago(4 * 86_400), .days(4))
        XCTAssertEqual(ago(40 * 86_400), .date)
    }

    func testSearchMatchesEveryWordIgnoringCase() {
        XCTAssertTrue(AgentSessionHistory.matches(title: "Fix the Bibliography", query: "bib fix"))
        XCTAssertTrue(AgentSessionHistory.matches(title: "anything", query: "  "))
        XCTAssertFalse(AgentSessionHistory.matches(title: "Fix the intro", query: "bib"))
        XCTAssertTrue(AgentSessionHistory.matches(title: "한글 질문", query: "질문"))
    }

    func testSessionDirectoryNamesAvoidCollisionsAndStayUnderNameMax() {
        let punctuationVariants = [
            "/Users/me/Papers/thesis-v2",
            "/Users/me/Papers/thesis_v2",
            "/Users/me/Papers/thesis v2",
            "/Users/me/Papers/thesis.v2",
            "/Users/me/Papers/thesis/v2",
        ]
        let names = Set(punctuationVariants.map(AgentSessionHistory.sessionDirectoryName(for:)))
        XCTAssertEqual(names.count, punctuationVariants.count)

        let deepPath = "/" + Array(repeating: String(repeating: "a", count: 70), count: 4).joined(separator: "/")
        let deepName = AgentSessionHistory.sessionDirectoryName(for: deepPath)
        XCTAssertLessThanOrEqual(deepName.utf8.count, 255)
        XCTAssertFalse(deepName.isEmpty)
    }

    func testSessionTitleHandlesImageOnlyTurnsAndFiltersForeignProjects() {
        let imageThenText = """
        {"type":"session","version":1,"cwd":"/tmp/project-a"}
        {"type":"message","message":{"role":"user","content":[{"type":"text","text":"<editor-context>\\nfile: main.tex\\n</editor-context>\\n"}]}}
        {"type":"message","message":{"role":"user","content":[{"type":"text","text":"<editor-context>\\nfile: main.tex\\n</editor-context>\\nFix equation 2"}]}}
        """
        XCTAssertEqual(
            AgentSessionHistory.sessionTitle(fromJSONLHead: imageThenText, expectedProjectPath: "/tmp/project-a"),
            "Fix equation 2"
        )
        XCTAssertNil(
            AgentSessionHistory.sessionTitle(fromJSONLHead: imageThenText, expectedProjectPath: "/tmp/project-b")
        )

        let imageOnly = """
        {"type":"session","version":1,"cwd":"/tmp/project-a"}
        {"type":"message","message":{"role":"user","content":[{"type":"text","text":"<editor-context>\\nfile: main.tex\\n</editor-context>\\n"}]}}
        """
        XCTAssertEqual(
            AgentSessionHistory.sessionTitle(fromJSONLHead: imageOnly, expectedProjectPath: "/tmp/project-a"),
            "Image message"
        )
    }

    func testSessionTitleReadsAFileInChunksAndStopsAtTheFirstPrompt() throws {
        let directory = FileManager.default.temporaryDirectory
            .appendingPathComponent("pitex-title-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: directory) }
        func title(of lines: [String], project: String? = "/tmp/project-a", chunkSize: Int = 7) throws -> String? {
            let url = directory.appendingPathComponent("\(UUID().uuidString).jsonl")
            try Data(lines.joined(separator: "\n").utf8).write(to: url)
            let handle = try FileHandle(forReadingFrom: url)
            defer { try? handle.close() }
            return AgentSessionHistory.sessionTitle(reading: handle, expectedProjectPath: project, chunkSize: chunkSize)
        }
        let header = #"{"type":"session","cwd":"/tmp/project-a"}"#
        let image = #"{"type":"message","message":{"role":"user","content":[{"type":"text","text":"<editor-context>\nx\n</editor-context>\n"}]}}"#
        let prompt = #"{"type":"message","message":{"role":"user","content":"Fix équation 2"}}"#
        // Lines longer than a chunk, a multi-byte title across chunk edges, and no final newline.
        XCTAssertEqual(try title(of: [header, image, prompt]), "Fix équation 2")
        XCTAssertEqual(try title(of: [header, image]), "Image message")
        XCTAssertNil(try title(of: [header, prompt], project: "/tmp/project-b"))
        // The first prompt decides: later lines, even broken ones, are never reached.
        XCTAssertEqual(try title(of: [header, prompt, "{not json"]), "Fix équation 2")
        // Only the first `maxLines` lines count.
        let url = directory.appendingPathComponent("long.jsonl")
        try Data(([header] + Array(repeating: #"{"type":"note"}"#, count: 50) + [prompt]).joined(separator: "\n").utf8).write(to: url)
        let handle = try FileHandle(forReadingFrom: url)
        defer { try? handle.close() }
        XCTAssertNil(AgentSessionHistory.sessionTitle(reading: handle, expectedProjectPath: nil, maxLines: 20))
        try handle.seek(toOffset: 0)
        XCTAssertEqual(AgentSessionHistory.sessionTitle(reading: handle, expectedProjectPath: nil), "Fix équation 2")
    }

    func testSessionTitleFindsAFirstPromptCarryingALargeInlineImage() throws {
        let url = FileManager.default.temporaryDirectory.appendingPathComponent("pitex-title-\(UUID().uuidString).jsonl")
        defer { try? FileManager.default.removeItem(at: url) }
        let header = #"{"type":"session","cwd":"/tmp/project-a"}"#
        func first(imageBytes: Int, maxLineBytes: Int = AgentStdoutAssembler.defaultMaxLineBytes) throws -> String? {
            let blob = String(repeating: "A", count: imageBytes)
            let message = #"{"type":"message","message":{"role":"user","content":[{"type":"image","data":"\#(blob)"},{"type":"text","text":"What is this?"}]}}"#
            try Data([header, message].joined(separator: "\n").utf8).write(to: url)
            let handle = try FileHandle(forReadingFrom: url)
            defer { try? handle.close() }
            return AgentSessionHistory.sessionTitle(reading: handle, expectedProjectPath: "/tmp/project-a", maxLineBytes: maxLineBytes)
        }
        XCTAssertEqual(try first(imageBytes: 300 * 1024), "What is this?")
        XCTAssertEqual(try first(imageBytes: 650 * 1024), "What is this?")
        XCTAssertEqual(try first(imageBytes: 7 * 1024 * 1024), "What is this?")
        // A line over the cap is skipped, so that chat has no title.
        XCTAssertNil(try first(imageBytes: 4096, maxLineBytes: 1024))
    }

    func testAChatFolderUnderTheLegacyNameMovesToTheCurrentOneOnce() throws {
        let base = FileManager.default.temporaryDirectory
            .appendingPathComponent("pitex-sessions-\(UUID().uuidString)", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: base) }
        let fileManager = FileManager.default
        let project = "/Users/me/My Paper"
        XCTAssertEqual(AgentSessionHistory.legacySessionDirectoryName(for: project), "-Users-me-My-Paper")

        let legacy = base.appendingPathComponent("-Users-me-My-Paper", isDirectory: true)
        try fileManager.createDirectory(at: legacy, withIntermediateDirectories: true)
        try Data("chat".utf8).write(to: legacy.appendingPathComponent("a.jsonl"))
        let current = AgentSessionHistory.sessionDirectory(for: project, in: base)
        XCTAssertEqual(current.lastPathComponent, AgentSessionHistory.sessionDirectoryName(for: project))
        XCTAssertEqual(try String(contentsOf: current.appendingPathComponent("a.jsonl"), encoding: .utf8), "chat")
        XCTAssertFalse(fileManager.fileExists(atPath: legacy.path))
    }

    func testLegacyChatsMergeIntoACurrentFolderThatAlreadyExists() throws {
        let base = FileManager.default.temporaryDirectory
            .appendingPathComponent("pitex-sessions-\(UUID().uuidString)", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: base) }
        let fileManager = FileManager.default
        let project = "/Users/me/My Paper"
        let legacy = base.appendingPathComponent("-Users-me-My-Paper", isDirectory: true)
        let current = base.appendingPathComponent(AgentSessionHistory.sessionDirectoryName(for: project), isDirectory: true)
        try fileManager.createDirectory(at: legacy, withIntermediateDirectories: true)
        try fileManager.createDirectory(at: current, withIntermediateDirectories: true)
        try Data("old-b".utf8).write(to: legacy.appendingPathComponent("b.jsonl"))
        try Data("old-shared".utf8).write(to: legacy.appendingPathComponent("shared.jsonl"))
        try Data("new-shared".utf8).write(to: current.appendingPathComponent("shared.jsonl"))
        func index(_ sessions: [String: String]) throws -> Data {
            try JSONSerialization.data(withJSONObject: [
                "version": 1,
                "sessions": sessions.mapValues { ["threadId": $0, "updatedAt": "2026-01-01T00:00:00Z"] },
            ])
        }
        func threads(in directory: URL) throws -> [String: String] {
            let data = try Data(contentsOf: directory.appendingPathComponent("codex-session-index.json"))
            let object = try XCTUnwrap(JSONSerialization.jsonObject(with: data) as? [String: Any])
            let sessions = try XCTUnwrap(object["sessions"] as? [String: [String: Any]])
            return sessions.compactMapValues { $0["threadId"] as? String }
        }
        try index(["claude-a.jsonl": "t-legacy-a", "/old/Paper/claude-c.jsonl": "t-legacy-c", "claude-n.jsonl": "t-legacy-n"])
            .write(to: legacy.appendingPathComponent("codex-session-index.json"))
        try index(["claude-n.jsonl": "t-new-n"]).write(to: current.appendingPathComponent("codex-session-index.json"))

        XCTAssertEqual(AgentSessionHistory.sessionDirectory(for: project, in: base), current)
        XCTAssertEqual(try String(contentsOf: current.appendingPathComponent("b.jsonl"), encoding: .utf8), "old-b")
        XCTAssertEqual(try String(contentsOf: current.appendingPathComponent("shared.jsonl"), encoding: .utf8), "new-shared")
        XCTAssertEqual(try threads(in: current), [
            "claude-a.jsonl": "t-legacy-a", "/old/Paper/claude-c.jsonl": "t-legacy-c", "claude-n.jsonl": "t-new-n",
        ])
        // The conflicting chat stays behind, so the legacy folder stays; nothing more moves.
        XCTAssertEqual(try fileManager.contentsOfDirectory(atPath: legacy.path), ["shared.jsonl"])

        try fileManager.removeItem(at: legacy.appendingPathComponent("shared.jsonl"))
        XCTAssertEqual(AgentSessionHistory.sessionDirectory(for: project, in: base), current)
        XCTAssertFalse(fileManager.fileExists(atPath: legacy.path))
    }

    func testALegacyChatReplacesTheBareMirrorOfItsThread() throws {
        let base = FileManager.default.temporaryDirectory
            .appendingPathComponent("pitex-sessions-\(UUID().uuidString)", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: base) }
        let fileManager = FileManager.default
        let project = "/Users/me/Paper"
        let legacy = base.appendingPathComponent("-Users-me-Paper", isDirectory: true)
        let current = base.appendingPathComponent(AgentSessionHistory.sessionDirectoryName(for: project), isDirectory: true)
        try fileManager.createDirectory(at: legacy, withIntermediateDirectories: true)
        try fileManager.createDirectory(at: current, withIntermediateDirectories: true)
        try Data("transcript".utf8).write(to: legacy.appendingPathComponent("claude-u1.jsonl"))
        try Data("prelude".utf8).write(to: current.appendingPathComponent("claude-t1.jsonl"))
        try Data("other prelude".utf8).write(to: current.appendingPathComponent("agy-t2.jsonl"))
        func index(_ sessions: [String: String]) throws -> Data {
            try JSONSerialization.data(withJSONObject: [
                "version": 1,
                "sessions": sessions.mapValues { ["threadId": $0, "updatedAt": "2026-01-01T00:00:00Z"] },
            ])
        }
        try index(["claude-u1.jsonl": "t1"]).write(to: legacy.appendingPathComponent("codex-session-index.json"))
        try index(["claude-t1.jsonl": "t1", "agy-t2.jsonl": "t2"])
            .write(to: current.appendingPathComponent("codex-session-index.json"))

        XCTAssertEqual(AgentSessionHistory.sessionDirectory(for: project, in: base), current)

        let data = try Data(contentsOf: current.appendingPathComponent("codex-session-index.json"))
        let object = try XCTUnwrap(JSONSerialization.jsonObject(with: data) as? [String: Any])
        let sessions = try XCTUnwrap(object["sessions"] as? [String: [String: Any]])
        XCTAssertEqual(sessions.compactMapValues { $0["threadId"] as? String }, ["claude-u1.jsonl": "t1", "agy-t2.jsonl": "t2"])
        XCTAssertEqual(
            Set(try fileManager.contentsOfDirectory(atPath: current.path)),
            ["claude-u1.jsonl", "agy-t2.jsonl", "codex-session-index.json"]
        )
        XCTAssertEqual(try String(contentsOf: current.appendingPathComponent("claude-u1.jsonl"), encoding: .utf8), "transcript")
        XCTAssertFalse(fileManager.fileExists(atPath: legacy.path))
    }

    /// R10M-07: duplicates 1.2.13 already merged (no legacy folder left) are removed too;
    /// R10L-03: a mirror stays when the chat file of its thread is not on disk.
    func testADuplicateMirrorAlreadyMergedIsRemovedOnlyWhenItsChatIsOnDisk() throws {
        let base = FileManager.default.temporaryDirectory
            .appendingPathComponent("pitex-sessions-\(UUID().uuidString)", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: base) }
        let fileManager = FileManager.default
        let project = "/Users/me/Paper"
        let current = base.appendingPathComponent(AgentSessionHistory.sessionDirectoryName(for: project), isDirectory: true)
        try fileManager.createDirectory(at: current, withIntermediateDirectories: true)
        for name in ["claude-u1.jsonl", "claude-t1.jsonl", "agy-t2.jsonl", "claude-t3.jsonl"] {
            try Data(name.utf8).write(to: current.appendingPathComponent(name))
        }
        let threads = ["claude-u1.jsonl": "t1", "claude-t1.jsonl": "t1", "agy-t2.jsonl": "t2",
                       "claude-u3.jsonl": "t3", "claude-t3.jsonl": "t3"]
        try JSONSerialization.data(withJSONObject: [
            "version": 1,
            "sessions": threads.mapValues { ["threadId": $0, "updatedAt": "2026-01-01T00:00:00Z"] },
        ]).write(to: current.appendingPathComponent("codex-session-index.json"))

        XCTAssertEqual(AgentSessionHistory.sessionDirectory(for: project, in: base), current)

        let data = try Data(contentsOf: current.appendingPathComponent("codex-session-index.json"))
        let object = try XCTUnwrap(JSONSerialization.jsonObject(with: data) as? [String: Any])
        let sessions = try XCTUnwrap(object["sessions"] as? [String: [String: Any]])
        var expected = threads
        expected["claude-t1.jsonl"] = nil
        XCTAssertEqual(sessions.compactMapValues { $0["threadId"] as? String }, expected)
        XCTAssertEqual(
            Set(try fileManager.contentsOfDirectory(atPath: current.path)),
            ["claude-u1.jsonl", "agy-t2.jsonl", "claude-t3.jsonl", "codex-session-index.json"]
        )
    }

    func testLegacyIndexWithoutACurrentOneIsCopiedAndAnUnreadableCurrentOneIsKept() throws {
        let base = FileManager.default.temporaryDirectory
            .appendingPathComponent("pitex-sessions-\(UUID().uuidString)", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: base) }
        let fileManager = FileManager.default
        let project = "/Users/me/My Paper"
        let legacy = base.appendingPathComponent("-Users-me-My-Paper", isDirectory: true)
        let current = base.appendingPathComponent(AgentSessionHistory.sessionDirectoryName(for: project), isDirectory: true)
        try fileManager.createDirectory(at: legacy, withIntermediateDirectories: true)
        try fileManager.createDirectory(at: current, withIntermediateDirectories: true)
        let legacyIndex = Data(#"{"version":1,"sessions":{"claude-a.jsonl":{"threadId":"t1","updatedAt":"x"}}}"#.utf8)
        try legacyIndex.write(to: legacy.appendingPathComponent("codex-session-index.json"))

        _ = AgentSessionHistory.sessionDirectory(for: project, in: base)
        let copied = try String(contentsOf: current.appendingPathComponent("codex-session-index.json"), encoding: .utf8)
        XCTAssertTrue(copied.contains("t1"))
        XCTAssertFalse(fileManager.fileExists(atPath: legacy.path))

        try fileManager.createDirectory(at: legacy, withIntermediateDirectories: true)
        try legacyIndex.write(to: legacy.appendingPathComponent("codex-session-index.json"))
        try Data("{broken".utf8).write(to: current.appendingPathComponent("codex-session-index.json"))
        _ = AgentSessionHistory.sessionDirectory(for: project, in: base)
        XCTAssertEqual(try String(contentsOf: current.appendingPathComponent("codex-session-index.json"), encoding: .utf8), "{broken")
        XCTAssertTrue(fileManager.fileExists(atPath: legacy.appendingPathComponent("codex-session-index.json").path))
    }

    func testAuthConfigFingerprintIgnoresOAuthTokenRefreshButDetectsLoginChanges() {
        let before = Data(#"{"anthropic":{"type":"oauth","access":"tok1","refresh":"ref1","expires":100}}"#.utf8)
        let refreshed = Data(#"{"anthropic":{"type":"oauth","access":"tok2","refresh":"ref2","expires":999}}"#.utf8)
        let loggedOut = Data(#"{}"#.utf8)
        let apiKeyA = Data(#"{"openai":{"type":"api_key","key":"sk-1"}}"#.utf8)
        let apiKeyB = Data(#"{"openai":{"type":"api_key","key":"sk-2"}}"#.utf8)

        XCTAssertEqual(
            AgentSessionHistory.authConfigFingerprint(before),
            AgentSessionHistory.authConfigFingerprint(refreshed)
        )
        XCTAssertNotEqual(
            AgentSessionHistory.authConfigFingerprint(before),
            AgentSessionHistory.authConfigFingerprint(loggedOut)
        )
        XCTAssertNotEqual(
            AgentSessionHistory.authConfigFingerprint(apiKeyA),
            AgentSessionHistory.authConfigFingerprint(apiKeyB)
        )
    }

    func testUserPromptTextUsesLastClosingEnvelopeTag() {
        let enveloped = """
        <editor-context>
        Document mentions literal tag:
        </editor-context>
        Rest of attached document
        </editor-context>

        Actual user question
        """
        XCTAssertEqual(
            AgentSessionHistory.userPromptText(["content": enveloped]),
            "Actual user question"
        )
    }
}
