import Foundation

/// External writing tools: ChkTeX/lacheck lint and tex-fmt/latexindent
/// formatting. They run only when installed on the build PATH, never
/// bundled. Each reads a scratch copy of the buffer (ProcessRunner has no
/// stdin) from the document's folder, so project rc files still apply.
public enum WritingTools {
    public enum Failure: Error, Equatable, Sendable {
        /// None of the candidate tools is on PATH.
        case notInstalled
        case timedOut(tool: String)
        /// `tool` exited with an unexpected status; `detail` is its stderr.
        case failed(tool: String, detail: String)
    }

    struct Tool: Sendable {
        let name: String
        /// chktex exits 2 or 3 after printing warnings or errors.
        let successStatuses: Set<Int32>
        let arguments: @Sendable (_ file: String, _ scratch: String) -> [String]
    }

    static let chktex = Tool(name: "chktex", successStatuses: [0, 2, 3]) { file, _ in
        ["-q", "-I0", "-f", "%l:%c:%k:%n:%m\n", file]
    }
    static let lacheck = Tool(name: "lacheck", successStatuses: [0]) { file, _ in [file] }
    /// latexindent writes indent.log into its `-c` folder, never the project.
    static let formatters = [
        Tool(name: "tex-fmt", successStatuses: [0]) { file, _ in ["--print", file] },
        Tool(name: "latexindent", successStatuses: [0]) { file, scratch in ["-c", scratch, file] },
    ]
    static let timeout: Duration = .seconds(20)

    /// Lints `text`, the buffer of `document`, with chktex, else lacheck.
    /// Issues name `relativePath`.
    public static func lint(text: String, document: URL, relativePath: String, environment: EnvironmentPolicy) async throws -> [BuildIssueRecord] {
        do {
            // chktex expands tabs to its TabSize before it counts columns, and
            // only 1.7.7+ can override that. One space per tab keeps its columns
            // the buffer's bytes. lacheck warns about tabs, so it gets the text as is.
            let spaced = text.replacingOccurrences(of: "\t", with: " ", options: .literal)
            let run = try await self.run([chktex], text: spaced, document: document, environment: environment)
            return parseChkTeX(run.output, file: relativePath, text: text)
        } catch Failure.notInstalled {
            let run = try await self.run([lacheck], text: text, document: document, environment: environment)
            return parseLacheck(run.output, file: relativePath, checked: run.file)
        }
    }

    /// `text`, the buffer of `document`, formatted by tex-fmt, else latexindent.
    public static func format(text: String, document: URL, environment: EnvironmentPolicy) async throws -> String {
        try await run(formatters, text: text, document: document, environment: environment).output
    }

    /// The caret offset in `formatted` on the same line as `location` in
    /// `original`, column clamped to that line.
    public static func caretLocation(_ location: Int, in original: String, formatted: String) -> Int {
        let old = original as NSString, new = formatted as NSString
        let location = min(max(location, 0), old.length)
        let oldStart = old.lineRange(for: NSRange(location: location, length: 0)).location
        let line = old.substring(to: oldStart).utf16.count(where: { $0 == 10 })
        var start = 0
        for _ in 0..<line {
            let newline = new.range(of: "\n", range: NSRange(location: start, length: new.length - start))
            guard newline.location != NSNotFound else { return new.length }
            start = NSMaxRange(newline)
        }
        var end = start
        new.getLineStart(nil, end: nil, contentsEnd: &end, for: NSRange(location: start, length: 0))
        var offset = start + min(location - oldStart, end - start)
        if offset > start, offset < new.length, (0xDC00...0xDFFF).contains(new.character(at: offset)) {
            offset -= 1
        }
        return offset
    }

    /// chktex `-f "%l:%c:%k:%n:%m\n"` lines; the message may hold colons. Its
    /// one-based byte columns become UTF-16 offsets in the lines of `text`.
    static func parseChkTeX(_ output: String, file: String, text: String) -> [BuildIssueRecord] {
        // Scalars, not Characters: "\r\n" is one Character.
        let lines = text.unicodeScalars.split(separator: "\n", omittingEmptySubsequences: false)
        return output.split(whereSeparator: \.isNewline).enumerated().compactMap { index, line in
            let fields = line.split(separator: ":", maxSplits: 4, omittingEmptySubsequences: false)
            guard fields.count == 5, let number = Int(fields[0]), let column = Int(fields[1]) else { return nil }
            var bytes = 0, offset = 0
            if lines.indices.contains(number - 1) {
                for scalar in lines[number - 1] {
                    bytes += UTF8.width(scalar)
                    guard bytes < column else { break }
                    offset += UTF16.width(scalar)
                }
            }
            return BuildIssueRecord(sequence: UInt64(index), severity: fields[2] == "Error" ? .error : .warning,
                                    message: "ChkTeX \(fields[3]): \(fields[4])", file: file,
                                    line: number, column: offset)
        }
    }

    /// lacheck `"file", line N: message` lines about `checked`; lines about
    /// files it followed through `\input` are dropped.
    static func parseLacheck(_ output: String, file: String, checked: String) -> [BuildIssueRecord] {
        let prefix = "\"\(checked)\", line "
        return output.split(whereSeparator: \.isNewline).enumerated().compactMap { index, line in
            guard line.hasPrefix(prefix) else { return nil }
            let rest = line.dropFirst(prefix.count)
            guard let colon = rest.firstIndex(of: ":"), let number = Int(rest[..<colon]) else { return nil }
            let message = rest[rest.index(after: colon)...].trimmingCharacters(in: .whitespaces)
            return BuildIssueRecord(sequence: UInt64(index), severity: .warning, message: "lacheck: \(message)",
                                    file: file, line: number)
        }
    }

    /// Runs the first installed tool on a scratch copy of `text`.
    private static func run(_ tools: [Tool], text: String, document: URL, environment: EnvironmentPolicy) async throws -> (output: String, file: String) {
        let files = FileManager.default
        let scratch = files.temporaryDirectory.appendingPathComponent("pitex-tool-\(UUID().uuidString)", isDirectory: true)
        try files.createDirectory(
            at: scratch,
            withIntermediateDirectories: false,
            attributes: [.posixPermissions: 0o700]
        )
        defer { try? files.removeItem(at: scratch) }
        let file = scratch.appendingPathComponent(document.lastPathComponent)
        try Data(text.utf8).write(to: file)
        for tool in tools {
            let plan = try DirectCommandPlan(executable: tool.name, arguments: tool.arguments(file.path, scratch.path),
                                             environment: environment)
            let result: ProcessResult
            do {
                result = try await ProcessRunner().run(plan, projectRoot: document.deletingLastPathComponent(), timeout: timeout)
            } catch ProcessRunnerError.spawnFailed {
                continue
            }
            switch result.stopReason {
            case .cancelled: throw CancellationError()
            case .timedOut: throw Failure.timedOut(tool: tool.name)
            case .completed: break
            }
            guard case let .exited(code) = result.termination, tool.successStatuses.contains(code) else {
                let detail = String(decoding: result.standardError, as: UTF8.self).trimmingCharacters(in: .whitespacesAndNewlines)
                throw Failure.failed(tool: tool.name, detail: detail.isEmpty ? "\(result.termination)" : detail)
            }
            return (String(decoding: result.standardOutput, as: UTF8.self), file.path)
        }
        throw Failure.notInstalled
    }
}
