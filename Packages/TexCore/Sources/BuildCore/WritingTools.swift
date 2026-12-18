import Foundation
import TexDomain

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
            return parseLacheck(run.output, file: relativePath, checked: run.file, text: text)
        }
    }

    /// `text`, the buffer of `document`, formatted by tex-fmt, else latexindent,
    /// with line endings normalized to match `text`'s own line ending.
    public static func format(text: String, document: URL, environment: EnvironmentPolicy) async throws -> String {
        let raw = try await run(formatters, text: text, document: document, environment: environment).output
        return normalizeLineEndings(raw, matching: text)
    }

    /// Rewrites every line break (`\r\n`, lone `\r`, or `\n`) in `output` to
    /// `source`'s first line break (`\r\n`, `\r`, or `\n`, defaulting to `\n`).
    public static func normalizeLineEndings(_ output: String, matching source: String) -> String {
        let target: [UInt8] = {
            let bytes = Array(source.utf8)
            var i = 0
            while i < bytes.count {
                if bytes[i] == 10 { return [10] }
                if bytes[i] == 13 { return i + 1 < bytes.count && bytes[i + 1] == 10 ? [13, 10] : [13] }
                i += 1
            }
            return [10]
        }()
        let inBytes = Array(output.utf8)
        var outBytes: [UInt8] = []
        outBytes.reserveCapacity(inBytes.count + 16)
        var i = 0
        while i < inBytes.count {
            let b = inBytes[i]
            if b == 13 {
                outBytes.append(contentsOf: target)
                i += (i + 1 < inBytes.count && inBytes[i + 1] == 10) ? 2 : 1
            } else if b == 10 {
                outBytes.append(contentsOf: target)
                i += 1
            } else {
                outBytes.append(b)
                i += 1
            }
        }
        return String(decoding: outBytes, as: UTF8.self)
    }

    /// The caret offset in `formatted` on the same line as `location` in
    /// `original`, column clamped to that line. Lines are TeX's (`TeXLineEnd`).
    public static func caretLocation(_ location: Int, in original: String, formatted: String) -> Int {
        let new = Array(formatted.utf16)
        let oldStarts = TeXLineEnd.lineStarts(original.utf16), newStarts = TeXLineEnd.lineStarts(new)
        let location = min(max(location, 0), original.utf16.count)
        let line = TeXLineEnd.lineIndex(at: location, in: oldStarts)
        guard line < newStarts.count else { return new.count }
        let start = newStarts[line]
        var end = start
        while end < new.count, !TeXLineEnd.isBreak(new[end]) { end += 1 }
        var offset = start + min(location - oldStarts[line], end - start)
        if offset > start, offset < new.count, UTF16.isTrailSurrogate(new[offset]) { offset -= 1 }
        return offset
    }

    /// chktex and lacheck read lines with fgets, so their line N ends at the
    /// Nth LF, while issues name TeX lines (`TeXLineEnd`) as every jump does.
    struct ToolLines {
        let text: String
        /// Where each LF-ended line starts, in UTF-16 units.
        let feedStarts: [Int]
        let texStarts: [Int]

        init(_ text: String) {
            self.text = text
            feedStarts = [0] + text.utf16.enumerated().compactMap { $1 == 10 ? $0 + 1 : nil }
            texStarts = TeXLineEnd.lineStarts(text.utf16)
        }

        /// The TeX line and UTF-16 column of a tool's 1-based `line` and
        /// 1-based byte `column`; a line past the text stays as the tool gave it.
        func place(line: Int, byteColumn column: Int) -> (line: Int, column: Int) {
            guard feedStarts.indices.contains(line - 1) else { return (line, 0) }
            var offset = feedStarts[line - 1], bytes = 0
            for scalar in text.unicodeScalars[String.Index(utf16Offset: offset, in: text)...] {
                guard scalar != "\n" else { break }
                bytes += UTF8.width(scalar)
                guard bytes < column else { break }
                offset += UTF16.width(scalar)
            }
            let texLine = TeXLineEnd.lineIndex(at: offset, in: texStarts)
            return (texLine + 1, offset - texStarts[texLine])
        }
    }

    /// chktex `-f "%l:%c:%k:%n:%m\n"` lines; the message may hold colons. Its
    /// line and one-based byte column become a TeX line and UTF-16 column of `text`.
    static func parseChkTeX(_ output: String, file: String, text: String) -> [BuildIssueRecord] {
        let lines = ToolLines(text)
        return output.split(whereSeparator: \.isNewline).enumerated().compactMap { index, line in
            let fields = line.split(separator: ":", maxSplits: 4, omittingEmptySubsequences: false)
            guard fields.count == 5, let number = Int(fields[0]), let column = Int(fields[1]) else { return nil }
            let place = lines.place(line: number, byteColumn: column)
            return BuildIssueRecord(sequence: UInt64(index), severity: fields[2] == "Error" ? .error : .warning,
                                    message: "ChkTeX \(fields[3]): \(fields[4])", file: file,
                                    line: place.line, column: place.column)
        }
    }

    /// lacheck `"file", line N: message` lines about `checked`; lines about
    /// files it followed through `\input` are dropped. Lines become TeX lines of `text`.
    static func parseLacheck(_ output: String, file: String, checked: String, text: String) -> [BuildIssueRecord] {
        let lines = ToolLines(text)
        let prefix = "\"\(checked)\", line "
        return output.split(whereSeparator: \.isNewline).enumerated().compactMap { index, line in
            guard line.hasPrefix(prefix) else { return nil }
            let rest = line.dropFirst(prefix.count)
            guard let colon = rest.firstIndex(of: ":"), let number = Int(rest[..<colon]) else { return nil }
            let message = rest[rest.index(after: colon)...].trimmingCharacters(in: .whitespaces)
            return BuildIssueRecord(sequence: UInt64(index), severity: .warning, message: "lacheck: \(message)",
                                    file: file, line: lines.place(line: number, byteColumn: 1).line)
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
