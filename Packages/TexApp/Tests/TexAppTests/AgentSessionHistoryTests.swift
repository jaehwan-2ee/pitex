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
        // Nothing past `limit` counts.
        let url = directory.appendingPathComponent("long.jsonl")
        try Data(([header] + Array(repeating: #"{"type":"note"}"#, count: 50) + [prompt]).joined(separator: "\n").utf8).write(to: url)
        let handle = try FileHandle(forReadingFrom: url)
        defer { try? handle.close() }
        XCTAssertNil(AgentSessionHistory.sessionTitle(reading: handle, expectedProjectPath: nil, limit: 100))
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

        // A folder that already exists wins; a leftover legacy folder is not merged or removed.
        try fileManager.createDirectory(at: legacy, withIntermediateDirectories: true)
        try Data("old".utf8).write(to: legacy.appendingPathComponent("b.jsonl"))
        XCTAssertEqual(AgentSessionHistory.sessionDirectory(for: project, in: base), current)
        XCTAssertTrue(fileManager.fileExists(atPath: legacy.appendingPathComponent("b.jsonl").path))
        XCTAssertFalse(fileManager.fileExists(atPath: current.appendingPathComponent("b.jsonl").path))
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
}
