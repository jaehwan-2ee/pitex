extension AgentToolDetail {
    /// The file an edit or write tool call changes, as the agent names it
    /// (absolute, or relative to the project it runs in): from a typed edit
    /// or write card, or from pi's untyped edit and write tools, its path,
    /// else the call's `path` argument. nil for every other tool, a shell
    /// command included.
    public static func writtenPath(toolName: String, args: [String: Any]?, detail: AgentToolDetail?) -> String? {
        let writes: Bool
        if let detail, detail.kind != .other, detail.kind != .subAgent {
            writes = detail.kind == .edit || detail.kind == .write
        } else {
            writes = ["edit", "write", "write_file"].contains(toolName)
        }
        guard writes, let path = detail?.path ?? args?["path"] as? String, !path.isEmpty else { return nil }
        return path
    }

    /// Whether a tool call may have changed project files. False only for calls known to read:
    /// a typed read, search, fetch or think card, or one of pi's untyped read-only tools. A
    /// shell command, an edit or write and every tool not known to read count as writers.
    public static func mayChangeFiles(toolName: String, detail: AgentToolDetail?) -> Bool {
        if let detail, detail.kind != .other, detail.kind != .subAgent {
            return ![Kind.read, .search, .fetch, .think].contains(detail.kind)
        }
        return !["read", "grep", "find", "ls"].contains(toolName)
    }
}
