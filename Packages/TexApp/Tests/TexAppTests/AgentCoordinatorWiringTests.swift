import AppPorts
import Foundation
import XCTest

/// `AgentCoordinator` and `AgentPanel` are app sources this package cannot link, so these read them.
final class AgentCoordinatorWiringTests: XCTestCase {
    /// R18M-11: switching console tabs, or a refused /compact, lost what was typed.
    func testTheDraftOutlivesThePanelAndIsClearedOnlyWhenTheSendIsAccepted() throws {
        let panel = try source("AgentPanel.swift"), coordinator = try source("AgentCoordinator.swift")
        XCTAssertTrue(coordinator.contains("@Published var draft = \"\""))
        XCTAssertFalse(panel.contains("@State private var draft ="))
        XCTAssertTrue(panel.contains("text: $coordinator.draft,"))
        try assertOrder(function("sendDraft", in: panel), [
            "guard coordinator.send(prompt: draft, now: now) else { return }", "draft = \"\"",
        ])

        let send = try function("send", in: coordinator)
        XCTAssertTrue(send.contains("-> Bool {"))
        try assertOrder(send, ["Wait for the reply to finish, then compact.", "return false", "let images = draftImages", "return true"])
    }

    /// R18M-11: a message refused later comes back once, before what was typed since.
    func testAReturnedMessageMergesOnce() {
        var draft = "typed since"
        var returned: String? = "sent"
        for _ in 0..<2 {
            if let text = returned { draft = AgentComposer.returned(text, to: draft) }
            returned = nil
        }
        XCTAssertEqual(draft, "sent\ntyped since")
        XCTAssertEqual(AgentComposer.returned("", to: draft), draft, "an image-only message brings no text")
    }

    /// R18M-24: images attached for one backend were dropped without a word by one that takes none.
    func testImagesAreCheckedBeforeTheDraftIsTakenAndAgainWhereTheMessageGoesOut() throws {
        let coordinator = try source("AgentCoordinator.swift")
        try assertOrder(function("send", in: coordinator), [
            "\"/clear\"", "guard draftImages.isEmpty || !capabilities.refusesImages else {", "return false", "draftImages = []",
        ])
        try assertOrder(function("dispatch", in: coordinator), [
            "await persistDirtySessions()", "guard images.isEmpty || !capabilities.refusesImages else {",
            "releasePending()", "refuse(trimmed, images: images, id: id)", "return", "process.send(.prompt(",
        ])
        // The last backend's answer says nothing about the next one.
        XCTAssertTrue(try function("forgetCapabilities", in: coordinator).contains("capabilities.reported = false"))
        try assertOrder(function("beginSwitch", in: coordinator), ["forgetCapabilities()", "restart()"])
        try assertOrder(function("selectModel", in: coordinator), ["forgetCapabilities()", "sendModelSettings(.setModel("])
        // Until it answers, an image message waits in the queue; an answer or a failure lets it go.
        try assertOrder(function("drainQueue", in: coordinator), ["!awaitingCapabilities || queue.items.first?.images.isEmpty != false,", "queue.takeNext()"])
        XCTAssertTrue(try function("send", in: coordinator).contains("case .send where awaitingCapabilities && process != nil && !images.isEmpty:"))
        try assertOrder(function("handleResponse", in: coordinator), [
            "if event.responseCommand == \"get_state\" { capabilitiesSettled() }", "capabilities = AgentCapabilities(state:", "capabilitiesSettled()",
        ])
        XCTAssertTrue(try source("PiRPC.swift").contains("var refusesImages: Bool { reported && !images }"))
        XCTAssertTrue(try source("AppleFMSession.swift").contains("AppleFMPromptBudget.fit(message, images: images,"))
    }

    /// R18M-25: after a crash or a restart the next turn also counted the time the agent was down.
    func testATurnCutOffByAnExitOrARestartLeavesNoStartTime() throws {
        let coordinator = try source("AgentCoordinator.swift")
        XCTAssertTrue(try function("finishTurnRows", in: coordinator).contains("turnStarted = nil"))
        for name in ["shutdown", "processDidExit"] {
            XCTAssertTrue(try function(name, in: coordinator).contains("finishTurnRows()"), name)
        }
        // pi's own retry goes on with the same turn, so its agent_end must not end the timing.
        let handle = try function("handle", in: coordinator)
        let retry = try XCTUnwrap(handle.range(of: "if AgentTurnError.willRetry(agentEnd: event.object) {"))
        let left = try XCTUnwrap(handle.range(of: "return", range: retry.upperBound..<handle.endIndex))
        XCTAssertFalse(handle[retry.upperBound..<left.lowerBound].contains("finishTurnRows"))
        XCTAssertTrue(handle.contains("if turnStarted == nil { turnStarted = Date() }"))
    }

    private func assertOrder(_ text: String, _ parts: [String], file: StaticString = #filePath, line: UInt = #line) throws {
        var rest = text[...]
        for part in parts {
            let hit = try XCTUnwrap(rest.range(of: part), "missing, or out of order: \(part)", file: file, line: line)
            rest = rest[hit.upperBound...]
        }
    }

    /// `name`'s declaration up to its closing brace, which is indented as the declaration is.
    private func function(_ name: String, in text: String) throws -> String {
        let start = try XCTUnwrap(text.range(of: "func \(name)("), name)
        let end = try XCTUnwrap(text.range(of: "\n    }\n", range: start.upperBound..<text.endIndex), name)
        return String(text[start.lowerBound..<end.lowerBound])
    }

    private func source(_ file: String) throws -> String {
        var url = URL(fileURLWithPath: #filePath)
        for _ in 0..<5 { url.deleteLastPathComponent() }
        return try String(contentsOf: url.appendingPathComponent("Mac/Sources/Features/\(file)"), encoding: .utf8)
    }
}
