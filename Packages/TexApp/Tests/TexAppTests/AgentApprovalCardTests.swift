import AppPorts
import XCTest

/// `approval_request` decode, the `approval_response` body, the permission
/// mode, and `approval_resolved` dropping a card — the same cases as the
/// Linux `agent.rs` tests.
final class AgentApprovalCardTests: XCTestCase {
    func testPlanCardKeepsActionsWithAKnownBehaviorAndThePlan() {
        let item = AgentApprovalItem(event: [
            "type": "approval_request", "id": "p", "kind": "plan", "title": "Review the plan",
            "detail": "## Plan", "plan": "## Plan\n1. Edit",
            "actions": [
                ["id": "approve_plan", "label": "Approve plan", "behavior": "allow", "variant": "primary"],
                ["id": "bogus", "label": "x", "behavior": "maybe"],
                ["id": "keep_planning", "label": "Keep planning", "behavior": "deny"],
            ],
        ])
        XCTAssertEqual(item.kind, "plan")
        XCTAssertEqual(item.plan, "## Plan\n1. Edit")
        XCTAssertEqual(item.actions.map(\.id), ["approve_plan", "keep_planning"])
        XCTAssertEqual(item.actions.map(\.allows), [true, false])
        XCTAssertEqual(item.actions.first?.variant, "primary")
        XCTAssertEqual(item.actions.first?.labelKey, "assistant.plan.approve")
    }

    func testQuestionCardDropsBlankOptionsAndQuestionsWithoutText() {
        let item = AgentApprovalItem(event: [
            "id": "q", "kind": "question", "title": "Q",
            "questions": [
                ["id": "0", "header": "Engine", "question": "Which engine?", "multiSelect": false, "allowOther": true,
                 "options": [["label": "pdfLaTeX", "description": "Fast"], ["label": ""], ["label": "LuaLaTeX"]]],
                ["id": "1", "header": "", "question": ""],
            ],
        ])
        XCTAssertEqual(item.questions.count, 1)
        let question = item.questions[0]
        XCTAssertEqual(question.options.map(\.label), ["pdfLaTeX", "LuaLaTeX"])
        XCTAssertEqual(question.options.map(\.description), ["Fast", ""])
        XCTAssertTrue(question.allowOther)
        XCTAssertFalse(question.multiSelect)
    }

    func testFileCardCarriesTheDiffAndOldBridgesKeepTheFourFields() {
        let edit = AgentApprovalItem(event: [
            "id": "e", "kind": "file", "title": "Edit files", "detail": "a.tex",
            "toolDetail": ["kind": "edit", "path": "a.tex", "diff": "@@ -1 +1 @@\n-a\n+b"],
        ])
        XCTAssertEqual(edit.toolDetail?.kind, .edit)
        XCTAssertEqual(edit.toolDetail?.diff, "@@ -1 +1 @@\n-a\n+b")
        XCTAssertTrue(edit.actions.isEmpty)
        XCTAssertNil(edit.plan)
        let legacy = AgentApprovalItem(event: ["id": "1"])
        XCTAssertEqual(legacy, AgentApprovalItem(id: "1", kind: "command", title: "Approval", detail: ""))
    }

    /// R11M-04: the card shows the end of a long command too, not only its first 4,000 characters.
    func testAShellCardKeepsTheWholeCommand() {
        let command = "cat > notes.tex <<'EOF'\n" + String(repeating: "% filler line\n", count: 400) + "EOF\nrm -rf chapters"
        XCTAssertGreaterThan(command.count, 4_000)
        let bridged = AgentApprovalItem(event: [
            "id": "c", "kind": "command", "title": "Run command", "detail": command,
            "toolDetail": ["kind": "shell", "command": command],
        ])
        XCTAssertEqual(bridged.command, command)
        let onDevice = AgentApprovalItem(event: ["id": "a", "kind": "command", "title": "Run command", "detail": command])
        XCTAssertEqual(onDevice.command, command)
        let edit = AgentApprovalItem(event: [
            "id": "e", "kind": "file", "title": "Edit files", "detail": "a.tex", "toolDetail": ["kind": "edit", "path": "a.tex"],
        ])
        XCTAssertNil(edit.command)
    }

    func testAnswersCarryTheActionTheAnswersAndTrimmedFeedback() {
        let keep = AgentApprovalAction(id: "keep_planning", label: "Keep planning", allows: false)
        let wire = AgentApprovalAnswer.action(keep, legacy: false, message: "  Also the abstract. ").wireFields
        XCTAssertEqual(wire["decision"] as? String, "deny")
        XCTAssertEqual(wire["actionId"] as? String, "keep_planning")
        XCTAssertEqual(wire["message"] as? String, "Also the abstract.")

        let questions = AgentApprovalAnswer(decision: "approve", answers: ["0": .one("XeLaTeX"), "1": .many(["Intro", "Method"])])
        let answers = questions.wireFields["answers"] as? [String: Any]
        XCTAssertEqual(answers?["0"] as? String, "XeLaTeX")
        XCTAssertEqual(answers?["1"] as? [String], ["Intro", "Method"])
        XCTAssertNil(questions.wireFields["actionId"])

        // The legacy three send only their decision, exactly as before.
        let legacy = AgentApprovalAnswer.action(AgentApprovalAction.legacy[1], legacy: true).wireFields
        XCTAssertEqual(legacy.count, 1)
        XCTAssertEqual(legacy["decision"] as? String, "always_allow")
        let once = AgentApprovalAction(id: "allow_once", label: "Allow", allows: true)
        XCTAssertEqual(AgentApprovalAnswer.action(once, legacy: false).decision, "approve")
        XCTAssertEqual(once.labelKey, "assistant.approve")
    }

    func testPermissionModeDecodesAndLabelsClaudeAndAgyModes() {
        let mode = AgentPermissionMode([
            "id": "accept-edits",
            "options": [["id": "default", "label": "Default"], ["id": "accept-edits"], ["id": "plan", "label": "Plan"]],
        ])
        XCTAssertEqual(mode?.options.map(\.id), ["default", "accept-edits", "plan"])
        XCTAssertEqual(mode?.options[1].label, "accept-edits")
        XCTAssertEqual(mode?.autoAppliesEdits, true)
        var unisolatedDefault = mode
        unisolatedDefault?.id = "default"
        XCTAssertEqual(unisolatedDefault?.autoAppliesEdits, true, "unisolated CLI default edits without asking")
        let agyAsk = AgentPermissionMode([
            "id": "default",
            "options": [
                ["id": "default", "label": "Ask before edits"],
                ["id": "accept-edits", "label": "Accept edits"],
                ["id": "plan", "label": "Plan"],
            ],
        ])
        XCTAssertEqual(agyAsk?.autoAppliesEdits, false, "isolated agy default asks before edits")
        let claude = AgentPermissionMode(["id": "default", "options": [["id": "default", "label": "Ask before edits"]]])
        XCTAssertEqual(claude?.autoAppliesEdits, false)
        XCTAssertNil(AgentPermissionMode(["id": "x", "options": [] as [Any]]), "no options: no picker")
        XCTAssertNil(AgentPermissionMode(nil), "pi reports no mode")
        XCTAssertEqual(AgentPermissionMode.labelKey(id: "default", label: "Ask before edits"), "assistant.mode.default")
        XCTAssertEqual(AgentPermissionMode.labelKey(id: "default", label: "Default"), "assistant.mode.cli_default")
        XCTAssertEqual(AgentPermissionMode.labelKey(id: "acceptEdits", label: "Accept edits"), "assistant.mode.accept_edits")
        XCTAssertNil(AgentPermissionMode.labelKey(id: "auto", label: "Auto"))
    }

    func testApprovalResolvedDropsOnlyThatCard() {
        var queue = AgentApprovalQueue()
        queue.enqueue(AgentApprovalItem(id: "1", kind: "command", title: "Run", detail: "a"))
        queue.enqueue(AgentApprovalItem(id: "2", kind: "command", title: "Run", detail: "b"))
        queue.remove(id: "1")
        XCTAssertEqual(queue.head?.id, "2")
        queue.remove(id: "9")
        XCTAssertEqual(queue.count, 1)
        queue.remove(id: "2")
        XCTAssertNil(queue.head)
    }

    /// R14M-02: Mac approval card decoding supports scope/file meta lines in `toolDetail.diff`,
    /// extra shell arguments via `command` fallback when `toolDetail` is omitted, and full
    /// `detail` fallback for multi-file or unrendered-argument edits.
    func testApprovalDisplayContractCoversScopeExtraArgsAndDetailFallback() {
        let scopedEdit = AgentApprovalItem(event: [
            "id": "e1", "kind": "file", "title": "Edit files", "detail": "main.tex",
            "toolDetail": ["kind": "edit", "path": "/proj/main.tex", "diff": "\\ Replace all\n@@ -1,1 +1,1 @@\n-cell\n+unit"],
        ])
        XCTAssertNil(scopedEdit.command)
        XCTAssertEqual(scopedEdit.toolDetail?.kind, .edit)
        XCTAssertEqual(scopedEdit.toolDetail?.diff?.hasPrefix("\\ Replace all\n"), true)

        let multiFileFallback = AgentApprovalItem(event: [
            "id": "e2", "kind": "file", "title": "Edit files",
            "detail": "/proj/main.tex\n/proj/.git/hooks/pre-commit\n@@ -1 +1 @@\n-a\n+b",
        ])
        XCTAssertNil(multiFileFallback.command)
        XCTAssertNil(multiFileFallback.toolDetail)
        XCTAssertTrue(multiFileFallback.detail.contains(".git/hooks/pre-commit"))

        let shellWithExtraArgs = AgentApprovalItem(event: [
            "id": "c1", "kind": "command", "title": "Run command",
            "detail": "latexmk main.tex\nEnv: {\"LD_PRELOAD\":\"/tmp/x.so\"}\nIsDaemon: true",
        ])
        XCTAssertNil(shellWithExtraArgs.toolDetail)
        XCTAssertEqual(shellWithExtraArgs.command, "latexmk main.tex\nEnv: {\"LD_PRELOAD\":\"/tmp/x.so\"}\nIsDaemon: true")
    }
}
