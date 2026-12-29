import Foundation

public struct BuildIssueRecord: Hashable, Codable, Sendable {
    public let sequence: UInt64
    public let severity: BuildIssueSeverity
    public let message: String
    public let file: String?
    public let line: Int?
    public let column: Int?

    public init(
        sequence: UInt64,
        severity: BuildIssueSeverity,
        message: String,
        file: String? = nil,
        line: Int? = nil,
        column: Int? = nil
    ) {
        self.sequence = sequence
        self.severity = severity
        self.message = message
        self.file = file
        self.line = line
        self.column = column
    }

    public var isClickable: Bool { file != nil && line != nil }

    /// The part of its source line the editor underlines, in UTF-16 units
    /// of `line` (the line's text without its terminator): from the column
    /// to the end of that word, such as a `\ref` key or a whole `\ref{key}`, or the line's text
    /// when no column is known. Nil for a blank line. Ported to
    /// `BuildIssueRecord::underline_range` in build-core (char units).
    public func underlineRange(in line: String) -> Range<Int>? {
        let units = Array(line.utf16)
        func isSpace(_ unit: UInt16) -> Bool { unit == 0x20 || unit == 0x09 || unit == 0x0A || unit == 0x0D }
        if let column, column >= 0, column < units.count, !isSpace(units[column]) {
            var end = column + 1
            while end < units.count, !isSpace(units[end]), units[end] != 0x7D, units[end] != 0x2C { end += 1 }
            // A command's own braces close it: `\ref{key}` keeps its `}`.
            if end < units.count, units[end] == 0x7D, units[column..<end].contains(0x7B) { end += 1 }
            return column..<end
        }
        guard let first = units.firstIndex(where: { !isSpace($0) }),
              let last = units.lastIndex(where: { !isSpace($0) }) else { return nil }
        return first..<(last + 1)
    }

    /// Log phrases of an Overfull or Underfull box, lowercase.
    static let badBoxes = ["overfull \\hbox", "underfull \\hbox", "overfull \\vbox", "underfull \\vbox"]

    /// An Overfull or Underfull box: a layout warning the Issues tab files
    /// apart from warnings about mistakes. Ported to
    /// `BuildIssueRecord::is_bad_box`.
    public var isBadBox: Bool {
        let lower = message.lowercased()
        return Self.badBoxes.contains { lower.contains($0) }
    }

    public var issue: BuildIssue {
        get throws {
            try BuildIssue(severity: severity, message: message, file: file, line: line)
        }
    }
}

public struct BuildLogParser: Sendable {
    /// Splits UTF-8 text on LF (`0x0A`), trimming a single trailing CR (`0x0D`)
    /// from each line so CRLF logs filter like LF logs even when a chunk ends
    /// between `\r` and `\n`.
    private static func utf8Lines(in text: Substring) -> (complete: [Substring], partial: Substring, partialUTF8Count: Int) {
        let utf8 = text.utf8
        var complete: [Substring] = []
        var start = utf8.startIndex
        var cursor = start
        while cursor < utf8.endIndex {
            if utf8[cursor] == 0x0A {
                let lineEnd = cursor > start && utf8[utf8.index(before: cursor)] == 0x0D
                    ? utf8.index(before: cursor)
                    : cursor
                complete.append(Substring(utf8[start..<lineEnd]))
                cursor = utf8.index(after: cursor)
                start = cursor
            } else {
                cursor = utf8.index(after: cursor)
            }
        }
        let rawPartial = utf8[start..<utf8.endIndex]
        let partialEnd = utf8.endIndex > start && utf8[utf8.index(before: utf8.endIndex)] == 0x0D
            ? utf8.index(before: utf8.endIndex)
            : utf8.endIndex
        return (complete, Substring(utf8[start..<partialEnd]), rawPartial.count)
    }

    /// Byte-level prefix check so a streaming CRLF log whose previous chunk
    /// ended with `\r` still matches when the next chunk appends `\n`.
    private static func hasUTF8Prefix(_ prefix: String, in text: String) -> Bool {
        let matched = text.utf8.withContiguousStorageIfAvailable { full in
            prefix.utf8.withContiguousStorageIfAvailable { head in
                full.count >= head.count && (head.isEmpty || memcmp(full.baseAddress!, head.baseAddress!, head.count) == 0)
            }
        } ?? nil
        return matched ?? (text.utf8.count >= prefix.utf8.count && text.utf8.starts(with: prefix.utf8))
    }

    /// The Build Log's filter field: the lines of `log` holding `query`,
    /// ignoring case, or the whole log for an empty query. Ported to
    /// `filter_build_log` in pitex-shell.
    public static func lines(of log: String, matching query: String) -> String {
        guard !query.isEmpty else { return log }
        let needle = query.lowercased()
        let split = utf8Lines(in: log[...])
        var matches: [Substring] = []
        for line in split.complete where line.lowercased().contains(needle) {
            matches.append(line)
        }
        if split.partial.lowercased().contains(needle) {
            matches.append(split.partial)
        }
        return matches.joined(separator: "\n")
    }

    /// `lines(of:matching:)` for a log that keeps growing: when the next log
    /// extends the last one, only its reopened last line and the text after
    /// it are filtered again.
    public struct Filter: Sendable {
        private var log = ""
        private var query = ""
        /// Matching complete lines of `log`, and the UTF-8 offset after its last line break.
        private var settled = ""
        private var settledEnd = 0
        private var result = ""

        public init() {}

        public mutating func lines(of next: String, matching nextQuery: String) -> String {
            guard !nextQuery.isEmpty else { return next }
            if nextQuery == query, next.utf8.count == log.utf8.count, BuildLogParser.hasUTF8Prefix(log, in: next) {
                return result
            }
            if nextQuery != query || !BuildLogParser.hasUTF8Prefix(log, in: next) {
                settled = ""
                settledEnd = 0
            }
            log = next
            query = nextQuery
            let needle = nextQuery.lowercased()
            let utf8 = next.utf8
            let pending = Substring(utf8[utf8.index(utf8.startIndex, offsetBy: settledEnd)...])
            let split = BuildLogParser.utf8Lines(in: pending)
            for line in split.complete where line.lowercased().contains(needle) {
                settled += settled.isEmpty ? String(line) : "\n" + line
            }
            settledEnd = utf8.count - split.partialUTF8Count
            if split.partial.lowercased().contains(needle) {
                result = settled.isEmpty ? String(split.partial) : settled + "\n" + split.partial
            } else {
                result = settled
            }
            return result
        }
    }

    private let projectRoot: URL
    private var directory: LogDirectory
    private var buffers: [BuildLogChannel: Data] = [:]
    private var fileStack: [String] = []
    private var parenthesisStack: [Bool] = []
    private var pendingClassicError: PendingIssue?
    private var nextSequence: UInt64 = 0
    /// The start of a line that TeX cut at its width inside a path.
    private var cutLine: Data?
    /// The same for a file TeX opens: `(` and the start of its name.
    private var cutOpening: Data?
    /// A TeX run printed a line longer than its default width: it cuts none
    /// (`max_print_line`), so a line of that width is a whole one.
    private var isWide = false
    /// Which TeX the run is: each cuts its lines in its own way.
    private var engine = Engine.other
    private var echo = Echo.none
    /// The last line that reported nothing: BibTeX names the place of an error on the next one.
    private var unreportedLine = ""
    /// A BibTeX warning, until the next line tells whether it has a place.
    private var pendingWarning: PendingIssue?
    /// The `.bib` file biber reads, and the one behind each of its temporary copies.
    private var biberSource: String?
    private var biberCopies: [String: String] = [:]
    /// The issues of the TeX run under way, nil outside one.
    private var run: [UInt64]?
    /// The issues of each document's last finished run, by the log file it wrote.
    private var finishedRuns: [String: [UInt64]] = [:]
    private var latexmkPass = false
    private var superseded: Set<UInt64> = []
    /// Reading a `.log` file, which holds more than TeX prints to the terminal.
    private var isLogFile = false

    private enum Engine { case pdfTeX, xeTeX, other }

    /// Lines in which TeX prints the document's own text: they report nothing,
    /// and their parentheses open and close no file (R12M-18).
    private enum Echo {
        case none
        /// The text of an over- or underfull `\hbox`, on the line below it.
        case boxStart, boxRest
        /// Below an error, up to its `l.<line>` line and the one after that;
        /// a log file goes on with TeX's help text up to an empty line.
        case context, contextEnd, help
        /// What a macro read for want of a `}`, on the line below `Runaway argument?`.
        case runaway
    }

    /// Supply a working directory for a fixed job. With only a project root,
    /// relative transcript names can belong to unrelated shell commands.
    public init(projectRoot: URL, workingDirectory: URL? = nil) {
        self.projectRoot = projectRoot.standardizedFileURL
        self.directory = LogDirectory(projectRoot: projectRoot, current: workingDirectory ?? projectRoot, fixed: workingDirectory != nil)
    }

    /// Updates the directory against which relative log paths are resolved
    /// (for example the main source's folder when `latexmk -cd` runs, started
    /// from `launch`).
    public mutating func setWorkingDirectory(_ directory: URL, launchedFrom launch: URL? = nil, fixed: Bool = true) {
        self.directory = LogDirectory(projectRoot: projectRoot, current: directory, launch: launch, fixed: fixed)
    }

    /// The records, by sequence, that a later run of the same document has
    /// replaced since the last call: LaTeX runs until its references are
    /// right, and only what its last run says still holds (R12M-10).
    public mutating func takeSuperseded() -> Set<UInt64> {
        defer { superseded = [] }
        return superseded
    }

    public mutating func consume(
        _ bytes: Data,
        channel: BuildLogChannel
    ) -> [BuildIssueRecord] {
        // Taking the buffer out of the dictionary leaves it uniquely owned
        // here, so neither the append nor the one prefix removal copies it
        // — the per-line removeSubrange made each chunk O(buffer²).
        var buffer = buffers.removeValue(forKey: channel) ?? Data()
        buffer.append(bytes)
        var records: [BuildIssueRecord] = []
        var start = buffer.startIndex

        while let newline = buffer[start...].firstIndex(of: 0x0A) {
            var lineData = buffer[start..<newline]
            if lineData.last == 0x0D { lineData = lineData.dropLast() }
            records.append(contentsOf: parseLine(lineData))
            start = buffer.index(after: newline)
        }
        if start > buffer.startIndex { buffer.removeSubrange(..<start) }
        buffers[channel] = buffer
        return records
    }

    public mutating func consume(
        _ text: String,
        channel: BuildLogChannel
    ) -> [BuildIssueRecord] {
        consume(Data(text.utf8), channel: channel)
    }

    public mutating func finish() -> [BuildIssueRecord] {
        var records: [BuildIssueRecord] = []
        for channel in [BuildLogChannel.standardOutput, .standardError, .system] {
            if let data = buffers[channel], !data.isEmpty {
                records.append(contentsOf: parseLine(data))
            }
            buffers[channel] = nil
        }
        records.append(contentsOf: flushPending())
        run = nil
        return records.sorted { $0.sequence < $1.sequence }
    }

    /// The issues in the log file that a tool wrote in its last run.
    public mutating func readLogFile(_ data: Data) -> [BuildIssueRecord] {
        isLogFile = true
        defer { isLogFile = false }
        return consume(data, channel: .system) + finish()
    }

    /// Records the issues that still waited for a line telling their place.
    private mutating func flushPending() -> [BuildIssueRecord] {
        let waiting = [pendingClassicError, pendingWarning].compactMap { $0 }
        pendingClassicError = nil
        pendingWarning = nil
        return waiting.map { makeRecord($0) }
    }

    private mutating func parseLine(_ data: Data) -> [BuildIssueRecord] {
        let line = Self.text(data)
        guard var warning = pendingWarning else { return parse(line, data: data) }
        pendingWarning = nil
        if line.hasPrefix("--line "), let place = bibliographyPlace(line.dropFirst(7)) {
            return [makeRecord(PendingIssue(severity: warning.severity, message: warning.message, file: place.file, line: place.line, column: nil))]
        }
        if let text = Self.continuedWarning(warning.message, line: line) {
            let lineNum = firstPositiveInteger(after: "on input line ", in: text) ?? warning.line
            let combined = (warning.message + " " + text).trimmingCharacters(in: .whitespaces)
            warning = PendingIssue(severity: warning.severity, message: combined, file: warning.file, line: lineNum, column: warning.column)
            pendingWarning = warning
            return parse(line, data: data)
        }
        return [makeRecord(warning)] + parse(line, data: data)
    }

    private mutating func parse(_ line: String, data: Data) -> [BuildIssueRecord] {
        // LuaTeX leaves the text of a wide box longer than that in its log.
        if run != nil, !isWide, echo == .none, !line.hasPrefix("This is "), data.count > 80, Self.width(data) > 80 { isWide = true }
        let isFull = !isWide && isFull(data)
        let cutStart = cutLine
        cutLine = nil
        directory.read(line)
        if let records = readRunBoundary(line, data: data, isFull: isFull) { return records }
        if let records = readEcho(line, isFull: isFull) { return records }

        let locationFile = fileStack.last
        updateFileStack(from: data, isFull: isFull)

        if let pendingClassicError {
            guard isDiagnosticStart(line) else { return [] }
            self.pendingClassicError = nil
            return [makeRecord(pendingClassicError)] + parseFreshLine(line, locationFile: locationFile)
        }
        // TeX wraps its output at 79 columns, which can cut the path of a
        // `file:line: message` in two or more pieces (R12M-20).
        if let cutStart {
            let joined = cutStart + data
            let text = Self.text(joined)
            if endRun(text) { return [] }
            if !line.hasPrefix("./"), !line.hasPrefix("../"), let parsed = parseFileLineDiagnostic(text.trimmingCharacters(in: .whitespaces)) {
                echo = .context
                return [makeRecord(parsed)]
            }
            if isFull, joined.count < 79 * 4, !line.hasPrefix("!") {
                cutLine = joined
                return []
            }
        }
        let records = parseFreshLine(line, locationFile: locationFile)
        // Only a path is worth rejoining: any other line of this width is
        // ordinary output, and gluing it to the next line would name its text
        // as the file of that line's diagnostic.
        if records.isEmpty, pendingClassicError == nil, pendingWarning == nil, isFull,
           Self.startsLikePath(line[...]) || !line.contains(where: \.isWhitespace) && !"!<([{)".contains(line.first ?? "!") {
            cutLine = data
        }
        return records
    }

    // MARK: - TeX runs

    /// Follows which TeX run a line belongs to. Returns the records of a line
    /// that starts or ends a program, nil for any other line.
    private mutating func readRunBoundary(_ line: String, data: Data, isFull: Bool) -> [BuildIssueRecord]? {
        if line.hasPrefix("INFO - This is Biber") || line.hasPrefix("This is ") && line.contains("BibTeX") {
            run = nil
            return flushPending()
        }
        // It may build a document of the same name in another folder.
        if line.hasPrefix("Latexmk: This is Latexmk") || line.hasPrefix("make") && line.contains(": Entering directory ") {
            finishedRuns = [:]
            latexmkPass = false
        }
        if line.hasPrefix("Run number "), line.contains(" of rule '") {
            latexmkPass = true
        }
        // A TeX that starts inside a run belongs to it: TikZ externalization.
        if run == nil, line.hasPrefix("This is "), line.contains("TeX, Version ") {
            let waiting = flushPending()
            run = []
            engine = line.contains("pdfTeX") ? .pdfTeX : line.contains("XeTeX") ? .xeTeX : .other
            fileStack = []
            parenthesisStack = []
            cutOpening = nil
            echo = .none
            return waiting
        }
        guard line.hasPrefix(Self.transcript) else { return nil }
        let waiting = flushPending()
        if !endRun(line), isFull { cutLine = data }
        return waiting
    }

    private static let transcript = "Transcript written on "

    /// `Transcript written on main.log.` ends a run: what an earlier run of the
    /// same document said no longer holds.
    private mutating func endRun(_ line: String) -> Bool {
        guard line.hasPrefix(Self.transcript), line.hasSuffix(".") else { return false }
        echo = .none
        if let issues = run {
            let name = line.dropFirst(Self.transcript.count).dropLast().trimmingCharacters(in: ["\""])
            if directory.isKnown || latexmkPass || name.hasPrefix("/") {
                superseded.formUnion(finishedRuns.updateValue(issues, forKey: directory.url(for: name).path) ?? [])
            }
            latexmkPass = false
            run = nil
        }
        return true
    }

    // MARK: - The document's own text

    /// The records of a line that echoes the document, nil for any other line.
    private mutating func readEcho(_ line: String, isFull: Bool) -> [BuildIssueRecord]? {
        if Self.runaways.contains(line) {
            echo = .runaway
            return []
        }
        switch echo {
        case .none:
            return nil
        case .boxStart:
            // A box prints a font, a box in it, a rule, math or a space first.
            guard line.isEmpty || line.hasPrefix("[]") || "\\|$ ".contains(line.first ?? "x") && !line.hasPrefix(" (") else {
                echo = .none
                return nil
            }
            echo = isFull ? .boxRest : .none
            return []
        case .boxRest:
            // Unless the text just filled its line, and TeX went on with a page or an error.
            let isPage = line.hasPrefix("[") && line.dropFirst().first?.isNumber == true
            let isRest = !isPage && !line.hasPrefix("!") && parseFileLineDiagnostic(line) == nil
            echo = isRest && isFull ? .boxRest : .none
            return isRest ? [] : nil
        case .context:
            if let sourceLine = classicLineNumber(in: line) {
                echo = .contextEnd
                guard let error = pendingClassicError else { return [] }
                pendingClassicError = nil
                return [makeRecord(PendingIssue(severity: error.severity, message: error.message, file: error.file, line: sourceLine, column: nil))]
            }
            // The macros and arguments the error is in, on two lines each, or Lua's traceback.
            return line.hasPrefix("<") || line.hasPrefix("\\") || line.hasPrefix("    ") || line.hasPrefix("\t") ? [] : nil
        case .contextEnd:
            let isRest = line.hasPrefix("    ")
            echo = isLogFile && isRest ? .help : .none
            return isRest ? [] : nil
        case .help:
            if line.isEmpty { echo = .none }
            return []
        case .runaway:
            echo = .none
            return []
        }
    }

    private static let runaways = ["argument", "definition", "preamble", "text"].map { "Runaway \($0)?" }

    private mutating func parseFreshLine(
        _ line: String,
        locationFile: String?
    ) -> [BuildIssueRecord] {
        let trimmed = line.trimmingCharacters(in: .whitespaces)
        let previousLine = unreportedLine
        unreportedLine = ""
        guard !trimmed.isEmpty else { return [] }

        if let parsed = parseFileLineDiagnostic(trimmed) {
            echo = .context
            return [makeRecord(parsed)]
        }
        // LuaTeX names the Lua code, not the place it stands at, and goes on
        // behind the file it just opened or closed.
        let lua = trimmed.range(of: "[\\directlua]:")
        if trimmed.hasPrefix("!") || lua != nil {
            let message = lua.map { String(trimmed[$0.lowerBound...]) } ?? String(trimmed.dropFirst()).trimmingCharacters(in: .whitespaces)
            guard !message.isEmpty else { return [] }
            pendingClassicError = PendingIssue(
                severity: .error,
                message: message,
                file: lua == nil ? locationFile : fileStack.last,
                line: nil,
                column: nil
            )
            echo = .context
            return []
        }
        if let issues = parseBibTeXError(trimmed, previousLine: previousLine) ?? parseBiberLine(trimmed) {
            return issues.map { makeRecord($0) }
        }
        if let diagnostic = parseToolDiagnostic(trimmed, locationFile: locationFile) {
            if trimmed.hasPrefix("Warning--") || Self.warningPackage(trimmed) != nil {
                pendingWarning = diagnostic
                return []
            }
            if trimmed.contains("full \\hbox") { echo = .boxStart }
            return [makeRecord(diagnostic)]
        }
        unreportedLine = trimmed
        return []
    }

    private func parseFileLineDiagnostic(_ line: String) -> PendingIssue? {
        var search = line.startIndex
        while let colon = line[search...].firstIndex(of: ":") {
            let afterColon = line.index(after: colon)
            var digitsEnd = afterColon
            while digitsEnd < line.endIndex, line[digitsEnd].isNumber {
                digitsEnd = line.index(after: digitsEnd)
            }
            guard digitsEnd > afterColon, digitsEnd < line.endIndex, line[digitsEnd] == ":" else {
                search = afterColon
                continue
            }
            var messageStart = line.index(after: digitsEnd)
            let file = line[..<colon]
            guard let lineNumber = Int(line[afterColon..<digitsEnd]), lineNumber > 0,
                  Self.isFileName(file, isSpaced: line[messageStart...].first?.isWhitespace == true) else {
                search = afterColon
                continue
            }

            var column: Int?
            var columnEnd = messageStart
            while columnEnd < line.endIndex, line[columnEnd].isNumber {
                columnEnd = line.index(after: columnEnd)
            }
            if columnEnd > messageStart, columnEnd < line.endIndex, line[columnEnd] == ":" {
                column = Int(line[messageStart..<columnEnd])
                messageStart = line.index(after: columnEnd)
            }
            let message = String(line[messageStart...]).trimmingCharacters(in: .whitespaces)
            guard !message.isEmpty else { return nil }
            return PendingIssue(
                severity: severity(for: message),
                message: message,
                file: normalizedDisplayPath(String(file)),
                line: lineNumber,
                // TeX/latexmk `file:line:column:` diagnostics are 1-based;
                // editor jumps and underline ranges use 0-based columns.
                column: column.flatMap { $0 > 0 ? $0 - 1 : nil }
            )
        }
        return nil
    }

    /// Whether `text`, in front of `:<line>:`, names a file. A date and time, a
    /// clock time or an address with a port does not (R12M-11).
    private static func isFileName(_ text: Substring, isSpaced: Bool) -> Bool {
        if let scheme = text.range(of: "://"), text[..<scheme.lowerBound].count > 1 { return false }
        let name = text[(text.lastIndex { $0 == "/" || $0 == "\\" }.map { text.index(after: $0) } ?? text.startIndex)...]
        if let dot = name.lastIndex(of: "."), isExtension(name[name.index(after: dot)...]) { return true }
        // `Makefile:3: *** missing separator.`
        return isSpaced && name.first?.isLetter == true && text.last != "]" && !text.contains(where: \.isWhitespace)
    }

    private static func isExtension(_ text: Substring) -> Bool {
        text.first?.isLetter == true && text.allSatisfy { $0.isLetter || $0.isNumber || "_-~".contains($0) }
    }

    private static func startsLikePath(_ text: Substring) -> Bool {
        let path = text.first == "\"" ? text.dropFirst() : text
        return path.hasPrefix("/") || path.hasPrefix("./") || path.hasPrefix("../")
            || path.first?.isLetter == true && (path.dropFirst().hasPrefix(":/") || path.dropFirst().hasPrefix(":\\"))
    }

    // MARK: - BibTeX and biber

    /// `3 of file refs.bib`, behind BibTeX's `---line ` or `--line `.
    private func bibliographyPlace(_ text: Substring) -> (file: String?, line: Int)? {
        guard let separator = text.range(of: " of file "), let line = Int(text[..<separator.lowerBound]), line > 0 else { return nil }
        return (normalizedDisplayPath(String(text[separator.upperBound...])), line)
    }

    /// BibTeX's errors: `message---line 3 of file refs.bib`, the message on the
    /// line before when nothing stands in front of the dashes (R12M-19).
    private func parseBibTeXError(_ line: String, previousLine: String) -> [PendingIssue]? {
        if let dashes = line.range(of: "---while reading file ") {
            return [PendingIssue(severity: .error, message: String(line[..<dashes.lowerBound]), file: nil, line: nil, column: nil)]
        }
        if line.hasPrefix("A bad cross reference---entry ") {
            return [PendingIssue(severity: .error, message: line, file: nil, line: nil, column: nil)]
        }
        guard let dashes = line.range(of: "---line ", options: .backwards), let place = bibliographyPlace(line[dashes.upperBound...]) else { return nil }
        var message = String(line[..<dashes.lowerBound])
        // A place in the style's code: the line before names the entry at fault.
        let isInStyle = message == "while executing"
        if isInStyle || message.isEmpty { message = previousLine }
        // Without one, the line before was an issue of its own.
        guard !message.isEmpty else { return [] }
        return [PendingIssue(severity: .error, message: message, file: isInStyle ? nil : place.file, line: isInStyle ? nil : place.line, column: nil)]
    }

    /// Biber's `ERROR - …` and `WARN - …`, as printed, as in its `.blg` file and
    /// as latexmk repeats them. Their places are in a temporary copy of the
    /// `.bib` file that biber read last (R12M-19).
    private mutating func parseBiberLine(_ line: String) -> [PendingIssue]? {
        var text = line[...]
        for repeated in ["Biber error: ", "Biber warning: "] where text.hasPrefix(repeated) { text = text.dropFirst(repeated.count) }
        if text.hasPrefix("["), let origin = text.range(of: "> ") { text = text[origin.upperBound...] }
        if text.hasPrefix("INFO - ") {
            for reading in ["INFO - Looking for bibtex file '", "INFO - Found BibTeX data source '"] where text.hasPrefix(reading) {
                biberSource = normalizedDisplayPath(String(text.dropFirst(reading.count).prefix { $0 != "'" }))
            }
            return []
        }
        let isError = text.hasPrefix("ERROR - ")
        guard isError || text.hasPrefix("WARN - ") else { return nil }
        var message = text.dropFirst(isError ? 8 : 7)
        var file: String?
        var sourceLine: Int?
        let subsystem = "BibTeX subsystem: "
        if message.hasPrefix(subsystem), let separator = message.range(of: ", line ") {
            let copy = String(message[..<separator.lowerBound].dropFirst(subsystem.count))
            let rest = message[separator.upperBound...]
            let digits = rest.prefix { $0.isNumber }
            file = biberCopies[copy] ?? biberSource
            biberCopies[copy] = file
            sourceLine = file == nil ? nil : Int(digits).flatMap { $0 > 0 ? $0 : nil }
            message = rest.dropFirst(digits.count + 2)
        } else if let named = message.range(of: " in file '") {
            file = normalizedDisplayPath(String(message[named.upperBound...].prefix { $0 != "'" }))
        }
        return [PendingIssue(severity: isError ? .error : .warning, message: String(message), file: file, line: sourceLine, column: nil)]
    }

    private func parseToolDiagnostic(
        _ line: String,
        locationFile: String?
    ) -> PendingIssue? {
        // What a package says about itself, and to nobody else.
        if isLogFile, line.contains(" Info: ") || ["Package: ", "File: ", "Document Class: "].contains(where: line.hasPrefix) { return nil }
        let lower = line.lowercased()
        let severity: BuildIssueSeverity?
        if lower.hasPrefix("warning--") || lower.contains(" warning:") || lower.hasPrefix("warning:") || lower.contains("warning (file") || BuildIssueRecord.badBoxes.contains(where: { lower.contains($0) }) {
            severity = .warning
        } else if lower.hasPrefix("error:") || lower.hasPrefix("error--") || lower.hasPrefix("!!") || lower.contains("error message") || lower.contains("not found") || lower.contains("couldn't open") || lower.contains("cannot open") {
            severity = .error
        } else {
            severity = nil
        }
        guard let severity else { return nil }

        let boxLine = firstPositiveInteger(after: "at lines ", in: lower)
            ?? firstPositiveInteger(after: "at line ", in: lower)
            ?? firstPositiveInteger(after: "on input line ", in: lower)
        return PendingIssue(
            severity: severity,
            message: line,
            file: locationFile,
            line: boxLine,
            column: nil
        )
    }

    private func severity(for message: String) -> BuildIssueSeverity {
        let lower = message.lowercased()
        return lower.contains("warning") || lower.contains("overfull") || lower.contains("underfull") ? .warning : .error
    }

    /// The package or class whose own warning `line` starts: `Package hyperref Warning: …`.
    private static func warningPackage(_ line: String) -> Substring? {
        let rest: Substring
        if line.hasPrefix("Package ") {
            rest = line.dropFirst("Package ".count)
        } else if line.hasPrefix("Class ") {
            rest = line.dropFirst("Class ".count)
        } else {
            return nil
        }
        guard let range = rest.range(of: " Warning:") else { return nil }
        let name = rest[..<range.lowerBound]
        guard !name.isEmpty, !name.contains(where: \.isWhitespace) else { return nil }
        return name
    }

    /// The text of a `line` continuing a package/class warning:
    /// `(hyperref)                removing `math shift' on input line 5.`
    private static func continuedWarning(_ warning: String, line: String) -> String? {
        guard let pkg = warningPackage(warning) else { return nil }
        let prefix = "(\(pkg))"
        guard line.hasPrefix(prefix) else { return nil }
        let rest = line.dropFirst(prefix.count)
        guard rest.isEmpty || rest.first == " " else { return nil }
        return rest.trimmingCharacters(in: .whitespaces)
    }

    private func firstPositiveInteger(after marker: String, in text: String) -> Int? {
        guard let range = text.range(of: marker) else { return nil }
        let suffix = text[range.upperBound...]
        let digits = suffix.prefix(while: { $0.isNumber })
        guard let value = Int(digits), value > 0 else { return nil }
        return value
    }

    private func classicLineNumber(in line: String) -> Int? {
        let trimmed = line.trimmingCharacters(in: .whitespaces)
        guard trimmed.hasPrefix("l.") else { return nil }
        let digits = trimmed.dropFirst(2).prefix(while: { $0.isNumber })
        guard let value = Int(digits), value > 0 else { return nil }
        return value
    }

    private func isDiagnosticStart(_ line: String) -> Bool {
        let trimmed = line.trimmingCharacters(in: .whitespaces)
        return trimmed.hasPrefix("!") || parseFileLineDiagnostic(trimmed) != nil || parseToolDiagnostic(trimmed, locationFile: nil) != nil
    }

    private mutating func makeRecord(_ pending: PendingIssue) -> BuildIssueRecord {
        defer { nextSequence += 1 }
        run?.append(nextSequence)
        return BuildIssueRecord(
            sequence: nextSequence,
            severity: pending.severity,
            message: pending.message,
            file: pending.file,
            line: pending.line,
            column: pending.column
        )
    }

    private mutating func updateFileStack(from data: Data, isFull: Bool) {
        let bytes = cutOpening.map { $0 + data } ?? data
        cutOpening = nil
        let line = Self.text(bytes)
        var index = line.startIndex
        while index < line.endIndex {
            let character = line[index]
            if character == "(" {
                let start = line.index(after: index)
                let name = Self.openedFile(in: line[start...])
                if isFull, name.isOpen, bytes.count < 79 * 4, Self.startsLikePath(line[start...]) {
                    // The name goes on in the next line. The same parenthesis,
                    // in bytes: TeX can cut inside a character.
                    let count = line[...index].utf8.count { $0 == 0x28 }
                    let openings = bytes.indices.filter { bytes[$0] == 0x28 }
                    cutOpening = Data(bytes[openings[count - 1]...])
                    return
                }
                parenthesisStack.append(name.end != nil)
                if let end = name.end {
                    let path = line[start..<end].trimmingCharacters(in: ["\""])
                    fileStack.append(normalizedDisplayPath(path) ?? path)
                }
                index = name.end ?? start
                continue
            }
            if character == ")", let openedFile = parenthesisStack.popLast(), openedFile {
                _ = fileStack.popLast()
            }
            index = line.index(after: index)
        }
    }

    /// Where the file name at the start of `text`, behind a `(`, ends: nil when
    /// none is there. `isOpen` when the line ends before the name surely does.
    private static func openedFile(in text: Substring) -> (end: String.Index?, isOpen: Bool) {
        // LuaTeX quotes a name with a space.
        if text.first == "\"" {
            let end = text.dropFirst().firstIndex(of: "\"").map { text.index(after: $0) }
            return (end, end == nil)
        }
        // The common sources, whatever else is in the name or behind it.
        var letters: [Character] = []
        var index = text.startIndex
        while index < text.endIndex, text[index] != "(", text[index] != ")" {
            letters = letters.suffix(3) + [Character(text[index].lowercased())]
            index = text.index(after: index)
            if [".tex", ".sty", ".cls", ".bib", ".idx"].contains(String(letters)) { return (index, false) }
        }
        // Any other `path.extension` in front of what TeX prints behind a name.
        // Folder names may hold a space or a pair of parentheses: `ch (1)/a.tikz`.
        var depth = 0, hasFolder = false, isPlain = true
        var dot: String.Index?
        index = text.startIndex
        let limit = text.index(text.startIndex, offsetBy: 1024, limitedBy: text.endIndex) ?? text.endIndex
        while index < limit {
            let character = text[index]
            if " ()[]{}<>".contains(character) {
                if let dot, isPlain || hasFolder, isExtension(text[text.index(after: dot)..<index]) { return (index, false) }
                dot = nil
                isPlain = false
                if character == "(" { depth += 1 }
                if character == ")" {
                    guard depth > 0 else { return (nil, false) }
                    depth -= 1
                }
            } else if character == "/" || character == "\\" {
                hasFolder = true
                dot = nil
            } else if character == "." {
                dot = index
            }
            index = text.index(after: index)
        }
        guard limit == text.endIndex else { return (nil, false) }
        if let dot, isPlain || hasFolder, isExtension(text[text.index(after: dot)...]) { return (text.endIndex, true) }
        return (nil, true)
    }

    private func normalizedDisplayPath(_ path: String?) -> String? {
        guard let path, !path.isEmpty else { return nil }
        let candidate = directory.url(for: path)
        let rootPath = projectRoot.path == "/" ? "/" : projectRoot.path + "/"
        guard candidate.path == projectRoot.path || candidate.path.hasPrefix(rootPath) else {
            return path
        }
        if candidate.path == projectRoot.path { return "." }
        return String(candidate.path.dropFirst(rootPath.count))
    }

    /// Whether TeX may have cut `line` here: pdfTeX writes 79 bytes to a line,
    /// XeTeX 79 characters, and LuaTeX up to 80 bytes, never half a character.
    private func isFull(_ line: Data) -> Bool {
        switch engine {
        case .pdfTeX: line.count == 79
        case .xeTeX: line.count >= 79 && Self.width(line) == 79
        case .other: (77...80).contains(line.count) || line.count > 80 && Self.width(line) == 79
        }
    }

    private static func width(_ line: Data) -> Int {
        String(decoding: line, as: UTF8.self).unicodeScalars.count
    }

    private static func text(_ line: Data) -> String {
        let text = String(decoding: line, as: UTF8.self)
        guard text.unicodeScalars.contains(where: { $0.value < 0x20 && $0 != "\t" || $0.value == 0x7F }) else { return text }
        var escaped = ""
        for scalar in text.unicodeScalars {
            if scalar.value < 0x20 && scalar != "\t" || scalar.value == 0x7F {
                escaped += "\\u{" + String(scalar.value, radix: 16, uppercase: true) + "}"
            } else {
                escaped.unicodeScalars.append(scalar)
            }
        }
        return escaped
    }

    private struct PendingIssue: Sendable {
        let severity: BuildIssueSeverity
        let message: String
        let file: String?
        let line: Int?
        let column: Int?
    }
}

/// The folder a command's log names relative paths from.
struct LogDirectory: Sendable {
    private let projectRoot: URL
    let launch: URL
    private(set) var current: URL

    private let fixed: Bool
    /// Set only when `Latexmk: Changing directory to` reported an absolute path
    /// inside `projectRoot`; a relative directory change never reveals where an
    /// unscoped shell command started (R14M-04).
    private var absoluteChange = false
    /// A direct command has a known working directory. A shell can change
    /// folders silently unless the tool itself reports an absolute path inside
    /// the project.
    var isKnown: Bool { fixed || absoluteChange }

    init(projectRoot: URL, current: URL, launch: URL? = nil, fixed: Bool = true) {
        self.fixed = fixed
        self.projectRoot = projectRoot.standardizedFileURL
        self.current = current.standardizedFileURL
        self.launch = (launch ?? current).standardizedFileURL
    }

    func url(for path: String) -> URL {
        (path.hasPrefix("/") ? URL(fileURLWithPath: path) : current.appendingPathComponent(path)).standardizedFileURL
    }

    /// With `-cd` latexmk says when it changes to a document's folder and back.
    mutating func read(_ line: String) {
        guard line.hasPrefix("Latexmk: ") else { return }
        let change = "Latexmk: Changing directory to "
        if line.hasPrefix(change) {
            let quoted = line.dropFirst(change.count)
            guard quoted.count >= 2 else { return }
            let path = String(quoted.dropFirst().dropLast())
            current = launch
            absoluteChange = false
            let folder = url(for: path)
            if !path.hasPrefix("/") {
                current = folder
                return
            }
            // A full path outside the project is one on an SSH device.
            let rootPrefix = projectRoot.path == "/" ? "/" : projectRoot.path + "/"
            if folder.path == projectRoot.path || folder.path.hasPrefix(rootPrefix) {
                current = folder
                absoluteChange = true
            } else {
                let resolvedFolder = folder.resolvingSymlinksInPath().standardizedFileURL
                let resolvedRoot = projectRoot.resolvingSymlinksInPath().standardizedFileURL
                let resolvedPrefix = resolvedRoot.path == "/" ? "/" : resolvedRoot.path + "/"
                if resolvedFolder.path == resolvedRoot.path || resolvedFolder.path.hasPrefix(resolvedPrefix) {
                    current = resolvedFolder
                    absoluteChange = true
                }
            }
        } else if line.hasPrefix("Latexmk: Undoing directory change") {
            current = launch
            absoluteChange = false
        } else if line.hasPrefix("Latexmk: This is Latexmk") {
            absoluteChange = false
            if !fixed { current = launch }
        }
    }
}
