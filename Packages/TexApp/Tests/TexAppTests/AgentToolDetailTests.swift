import AppPorts
import Foundation
import XCTest

/// The typed tool detail `AgentCoordinator` decodes from bridge events and
/// `AgentPanel` turns into card titles and badges.
final class AgentToolDetailTests: XCTestCase {
    private let root = URL(fileURLWithPath: "/p")

    private func phrase(_ phrase: AgentToolDetail.Phrase) -> String {
        switch phrase {
        case .ran: return "Ran %@"
        case .edited: return "Edited %@"
        case .wrote: return "Wrote %@"
        case .read: return "Read %@"
        case .lines: return "lines %@"
        case .searched: return "Searched %@"
        case .matches: return "%@ matches"
        case .fetched: return "Fetched %@"
        case .subagent: return "Subagent: %@"
        case .thought: return "Thinking"
        case .exit: return "exit %@"
        }
    }

    func testDecodesEveryKindAndBuildsItsTitle() throws {
        let shell = try XCTUnwrap(AgentToolDetail(["kind": "shell", "command": "latexmk -pdf main.tex", "exitCode": 1]))
        XCTAssertEqual(shell.title(fallback: "bash", root: root, phrase: phrase), "Ran latexmk -pdf main.tex")
        XCTAssertEqual(shell.badge(phrase: phrase), "exit 1")

        let edit = try XCTUnwrap(AgentToolDetail([
            "kind": "edit", "path": "/p/chapters/intro.tex", "oldText": "a", "newText": "b",
            "diff": "@@ -1,2 +1,3 @@\n a\n-b\n+B\n+C",
        ]))
        XCTAssertEqual(edit.title(fallback: "edit", root: root, phrase: phrase), "Edited chapters/intro.tex")
        XCTAssertEqual(edit.badge(phrase: phrase), "+2 -1")
        XCTAssertEqual(edit.openableURL(root: root)?.path, "/p/chapters/intro.tex")

        let read = try XCTUnwrap(AgentToolDetail(["kind": "read", "path": "/p/main.tex", "startLine": 10, "endLine": 40]))
        XCTAssertEqual(read.title(fallback: "read", root: root, phrase: phrase), "Read main.tex (lines 10-40)")

        let search = try XCTUnwrap(AgentToolDetail(["kind": "search", "query": "\\cite", "numMatches": 12]))
        XCTAssertEqual(search.title(fallback: "Grep", root: root, phrase: phrase), "Searched \"\\cite\" · 12 matches")

        let fetch = try XCTUnwrap(AgentToolDetail(["kind": "fetch", "url": "https://ctan.org/pkg/biblatex"]))
        XCTAssertEqual(fetch.title(fallback: "WebFetch", root: root, phrase: phrase), "Fetched ctan.org")

        let write = try XCTUnwrap(AgentToolDetail(["kind": "write", "path": "/p/refs.bib", "diff": "@@ -0,0 +1,1 @@\n+@a{b}"]))
        XCTAssertEqual(write.title(fallback: "write", root: root, phrase: phrase), "Wrote refs.bib")

        let other = try XCTUnwrap(AgentToolDetail(["kind": "other", "label": "TodoWrite"]))
        XCTAssertEqual(other.title(fallback: "TodoWrite", root: root, phrase: phrase), "TodoWrite")
        XCTAssertNil(AgentToolDetail(nil))
        XCTAssertNil(AgentToolDetail(["path": "/p/x"]))
    }

    func testOutsideTheProjectShowsTheFullPathAndCannotOpen() throws {
        let edit = try XCTUnwrap(AgentToolDetail(["kind": "edit", "path": "/etc/hosts"]))
        XCTAssertEqual(edit.title(fallback: "edit", root: root, phrase: phrase), "Edited /etc/hosts")
        XCTAssertNil(edit.openableURL(root: root))
        let shell = try XCTUnwrap(AgentToolDetail(["kind": "shell", "command": "ls", "exitCode": 0]))
        XCTAssertNil(shell.openableURL(root: root))
        XCTAssertNil(shell.badge(phrase: phrase))
    }

    /// R11L-99: a shell card names the folder only when the command leaves the project folder.
    func testACommandNamesAFolderOtherThanTheProject() throws {
        func folder(_ cwd: String?, root: URL?) -> String? {
            var tool = AgentToolDetail(kind: .shell)
            tool.cwd = cwd
            return tool.otherFolder(root: root)
        }
        XCTAssertNil(folder(nil, root: root))
        for same in ["/p", "/p/", "/p/chapters/..", ".", "./"] { XCTAssertNil(folder(same, root: root), same) }
        for other in ["/", "/home/me", "/p/chapters", "/project", "chapters", ".."] { XCTAssertEqual(folder(other, root: root), other) }
        XCTAssertEqual(folder("/p", root: nil), "/p", "no project open: the folder is always named")

        let real = FileManager.default.temporaryDirectory.appendingPathComponent("pitex-cwd-\(UUID().uuidString)")
        let link = real.appendingPathExtension("link")
        try FileManager.default.createDirectory(at: real, withIntermediateDirectories: false)
        defer {
            try? FileManager.default.removeItem(at: link)
            try? FileManager.default.removeItem(at: real)
        }
        try FileManager.default.createSymbolicLink(at: link, withDestinationURL: real)
        XCTAssertNil(folder(real.path, root: link), "the same folder through a link")
    }

    func testAnUntypedUpdateNeverReplacesATypedKind() throws {
        var detail = try XCTUnwrap(AgentToolDetail(["kind": "edit", "path": "/p/a.tex"]))
        detail.merge(try XCTUnwrap(AgentToolDetail(["kind": "other", "label": "edit"])))
        XCTAssertEqual(detail.kind, .edit)
        XCTAssertNil(detail.label)
        detail.merge(try XCTUnwrap(AgentToolDetail(["kind": "edit", "diff": "@@ -1,1 +1,1 @@\n-a\n+b"])))
        XCTAssertEqual(detail.path, "/p/a.tex")
        XCTAssertEqual(detail.diff, "@@ -1,1 +1,1 @@\n-a\n+b")
    }

    func testStatusAndDiffCap() throws {
        XCTAssertEqual(AgentToolDetail.status("canceled"), .canceled)
        XCTAssertEqual(AgentToolDetail.status("completed"), .completed)
        XCTAssertNil(AgentToolDetail.status(nil))
        let huge = "@@ -1,1 +1,9000 @@\n" + String(repeating: "+line\n", count: 9_000)
        let capped = try XCTUnwrap(AgentToolDetail(["kind": "write", "diff": huge])?.diff)
        XCTAssertLessThanOrEqual(capped.utf16.count, AgentToolDetail.diffCap + 20)
        XCTAssertTrue(capped.hasSuffix("\\ diff truncated"))

        // R15M-40: CJK diff under 12,000 UTF-16 units (>12,000 UTF-8 bytes) stays intact.
        let cjkLine = "+" + String(repeating: "한", count: 80) + "\n"
        let cjkWithinCap = "@@ -1,1 +1,100 @@\n" + String(repeating: cjkLine, count: 100)
        XCTAssertGreaterThan(cjkWithinCap.utf8.count, AgentToolDetail.diffCap)
        XCTAssertLessThanOrEqual(cjkWithinCap.utf16.count, AgentToolDetail.diffCap)
        XCTAssertEqual(AgentToolDetail(["kind": "edit", "diff": cjkWithinCap])?.diff, cjkWithinCap)

        let cjkOverCap = "@@ -1,1 +1,200 @@\n" + String(repeating: cjkLine, count: 200)
        let cjkCapped = try XCTUnwrap(AgentToolDetail(["kind": "edit", "diff": cjkOverCap])?.diff)
        XCTAssertTrue(cjkCapped.hasSuffix("\\ diff truncated"))
        XCTAssertLessThanOrEqual(cjkCapped.utf16.count, AgentToolDetail.diffCap + 20)
    }

    /// Only edit and write calls name a changed file: a read-only turn
    /// changes none, so the preview stays below a final build.
    func testWrittenPathComesFromEditAndWriteCallsOnly() {
        func detail(_ kind: String, _ path: String? = nil) -> AgentToolDetail? {
            AgentToolDetail(["kind": kind, "path": path as Any].compactMapValues { $0 is String ? $0 : nil })
        }
        let args: [String: Any] = ["path": "chap2.tex"]
        XCTAssertEqual(AgentToolDetail.writtenPath(toolName: "edit", args: args, detail: nil), "chap2.tex")
        XCTAssertEqual(AgentToolDetail.writtenPath(toolName: "write_file", args: args, detail: detail("other")), "chap2.tex")
        XCTAssertEqual(AgentToolDetail.writtenPath(toolName: "x", args: nil, detail: detail("write", "/p/a.tex")), "/p/a.tex")
        XCTAssertEqual(AgentToolDetail.writtenPath(toolName: "x", args: args, detail: detail("edit")), "chap2.tex")
        XCTAssertNil(AgentToolDetail.writtenPath(toolName: "edit", args: args, detail: detail("read", "chap2.tex")))
        XCTAssertNil(AgentToolDetail.writtenPath(toolName: "read", args: args, detail: nil))
        XCTAssertNil(AgentToolDetail.writtenPath(toolName: "bash", args: ["command": "sed -i s/a/b/ x.tex"], detail: detail("shell")))
        XCTAssertNil(AgentToolDetail.writtenPath(toolName: "write", args: ["path": ""], detail: nil))
    }

    /// A turn of reads leaves the project and its preview alone; a shell or unknown tool may not.
    func testOnlyKnownReadOnlyToolsLeaveFilesAlone() {
        func detail(_ kind: String) -> AgentToolDetail? { AgentToolDetail(["kind": kind]) }
        for kind in ["read", "search", "fetch", "think"] {
            XCTAssertFalse(AgentToolDetail.mayChangeFiles(toolName: "x", detail: detail(kind)), kind)
        }
        for kind in ["shell", "edit", "write", "other", "sub_agent"] {
            XCTAssertTrue(AgentToolDetail.mayChangeFiles(toolName: "x", detail: detail(kind)), kind)
        }
        for name in ["read", "grep", "find", "ls"] {
            XCTAssertFalse(AgentToolDetail.mayChangeFiles(toolName: name, detail: nil), name)
        }
        for name in ["bash", "edit", "write", "mcp__host__sync"] {
            XCTAssertTrue(AgentToolDetail.mayChangeFiles(toolName: name, detail: nil), name)
        }
    }

    /// R19M-39: CRLF diffs count added/removed lines and truncate at byte 0x0A.
    func testCRLFDiffCountsAndTruncation() {
        let crlfDiff = "@@ -1,3 +1,3 @@\r\n-old1\r\n+new1\r\n-old2\r\n+new2\r\n-old3\r\n+new3\r\n"
        let detail = AgentToolDetail(["kind": "edit", "diff": crlfDiff])
        XCTAssertEqual(detail?.diffCounts.added, 3)
        XCTAssertEqual(detail?.diffCounts.removed, 3)

        let longBody = (1...600).map { "+line-\($0)-" + String(repeating: "x", count: 40) }.joined(separator: "\r\n")
        let longDiff = "@@ -1,600 +1,600 @@\r\n" + longBody + "\r\n"
        let truncated = AgentToolDetail(["kind": "edit", "diff": longDiff])?.diff ?? ""
        XCTAssertTrue(truncated.hasSuffix("\n\\ diff truncated"))
        XCTAssertGreaterThan(truncated.utf8.split(separator: 0x0A).count, 10)
    }
}
