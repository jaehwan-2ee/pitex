import Darwin
import BuildCore
import CryptoKit
import Foundation
import ProjectCore
import SyncTeXCore

enum SyncTeXSupportError: LocalizedError {
    case toolUnavailable
    case noBinding
    case noResult
    case staleResult
    case ambiguousResult
    case missingMetadata
    case budgetExceeded

    var errorDescription: String? {
        switch self {
        case .toolUnavailable: "The synctex command-line tool is not installed."
        case .noBinding: "SyncTeX metadata has not been captured for the latest build."
        case .noResult: "SyncTeX found no matching location."
        case .staleResult: "SyncTeX results no longer match the current PDF or source."
        case .ambiguousResult: "SyncTeX returned more than one exact match."
        case .missingMetadata: "The build did not produce a .synctex file next to the PDF."
        case .budgetExceeded: "SyncTeX metadata exceeded the safety limit."
        }
    }
}

struct SyncTeXBinding: Sendable, Equatable {
    let revision: SyncTeXRevision
    let outputHash: String
    let pdfURL: URL
    let projectRoot: URL
    /// Directory recorded relative inputs resolve against — the known
    /// main source's directory, never the (possibly `.pitex-live`) PDF
    /// folder. The synctex CLI runs with this as its working directory.
    let sourceRoot: URL
    let sourcePaths: [String: URL]
    /// Normalized `Input:` path → the spelling the engine recorded, which
    /// forward queries pass: the SyncTeX parser does not resolve `..`.
    let recordedInputs: [String: String]
    /// File stamps of every mapped source input at binding time so on-disk
    /// source edits invalidate stale SyncTeX navigation.
    let sourceStamps: [URL: [Int64]]

    init(
        revision: SyncTeXRevision,
        outputHash: String,
        pdfURL: URL,
        projectRoot: URL,
        sourceRoot: URL,
        sourcePaths: [String: URL],
        recordedInputs: [String: String] = [:],
        sourceStamps: [URL: [Int64]] = [:]
    ) {
        self.revision = revision
        self.outputHash = outputHash
        self.pdfURL = pdfURL
        self.projectRoot = projectRoot
        self.sourceRoot = sourceRoot
        self.sourcePaths = sourcePaths
        self.recordedInputs = recordedInputs
        self.sourceStamps = sourceStamps
    }
}

/// Persisted identities of PDF + SyncTeX companion pairs verified by a real
/// Pitex build. Allows valid slow conversions (e.g. XeLaTeX writing the PDF
/// more than two seconds after `.synctex.gz`) to pass usability checks across
/// app restarts without accepting mismatched collaborator files.
private enum SyncTeXVerifiedPairs {
    private static let key = "pitex.synctex.verifiedPairs"
    private static let lock = NSLock()
    private static let maxEntries = 128

    static func record(pdfURL: URL, outputHash: String, fingerprint: UInt64) {
        let path = pdfURL.resolvingSymlinksInPath().standardizedFileURL.path
        let pair = [outputHash, String(fingerprint, radix: 16)]
        lock.withLock {
            var stored = (UserDefaults.standard.dictionary(forKey: key) as? [String: [String]]) ?? [:]
            if stored.count >= maxEntries, stored[path] == nil {
                stored.removeAll(keepingCapacity: true)
            }
            stored[path] = pair
            UserDefaults.standard.set(stored, forKey: key)
        }
    }

    static func matches(pdfURL: URL, companionURL: URL) -> Bool {
        let path = pdfURL.resolvingSymlinksInPath().standardizedFileURL.path
        let expected: [String]? = lock.withLock {
            let stored = UserDefaults.standard.dictionary(forKey: key) as? [String: [String]]
            return stored?[path]
        }
        guard let expected, expected.count == 2,
              let pdfDigest = fileSHA256Hex(pdfURL), pdfDigest == expected[0],
              let syncDigest = fileSHA256Hex(companionURL),
              let fp = UInt64(syncDigest.prefix(16), radix: 16),
              String(fp, radix: 16) == expected[1] else {
            return false
        }
        return true
    }

    private static func fileSHA256Hex(_ url: URL) -> String? {
        var hasher = SHA256()
        guard let read = try? FileChunks.read(url, { hasher.update(data: $0) }), read > 0 else { return nil }
        return hasher.finalize().map { String(format: "%02x", $0) }.joined()
    }
}

/// The companion file to use for `pdfURL`: skips empty or older plain
/// `.synctex` files so they cannot mask a valid `.synctex.gz`. Using one
/// selector for validation, fingerprinting and parsing keeps every path
/// aligned.
func synctexCompanionURL(for pdfURL: URL) -> URL {
    SyncTeXIndex.companionURL(for: pdfURL)
}

func synctexCompanionUsable(pdfURL: URL) -> Bool {
    let companion = synctexCompanionURL(for: pdfURL)
    let pdfDate = (try? pdfURL.resourceValues(forKeys: [.contentModificationDateKey]))?.contentModificationDate
    return synctexCompanionFileUsable(companion, pdfURL: pdfURL, pdfDate: pdfDate)
}

private func synctexCompanionFileUsable(_ url: URL, pdfURL: URL, pdfDate: Date?) -> Bool {
    let values = try? url.resourceValues(forKeys: [.fileSizeKey, .contentModificationDateKey, .isRegularFileKey])
    guard values?.isRegularFile == true, let size = values?.fileSize, size > 0 else { return false }
    if let pdfDate, let syncDate = values?.contentModificationDate,
       syncDate.addingTimeInterval(2) < pdfDate {
        guard SyncTeXVerifiedPairs.matches(pdfURL: pdfURL, companionURL: url) else {
            return false
        }
    }
    return SyncTeXIndex.companionHasInput(url)
}

/// Runs the `synctex` command-line tool and normalizes its raw output into the
/// strict record shape SyncTeXQueryParser validates. Raw CLI output carries
/// extra fields and no binding metadata, so normalization:
///   - drops every field outside the parser's allowed key set,
///   - injects the queried values (Input/Line/Column for view, Page/x/y for
///     edit, Output for both) when a result block omits them,
///   - prepends `SyncTeX Version:` and `SyncTeX Fingerprint:` headers derived
///     from the .synctex file bytes, so any rebuild changes the fingerprint and
///     stale results fail closed.
actor SyncTeXRunner {
    private let runner = ProcessRunner()
    private var toolPath: String?
    private var digestCache: [URL: (stamp: [Int64], digest: String)] = [:]
    /// The bound .synctex parsed in process. Queries without a matching one
    /// (its parse failed) run the synctex CLI.
    private var parsed: (pdfURL: URL, fingerprint: UInt64, index: SyncTeXIndex)?

    /// Fields the normalized record format admits. Everything else in raw
    /// synctex output (Offset, Context, before/offset/kern/glue lines, Post x/y)
    /// is dropped before parsing.
    private static let allowedFields: Set<String> = [
        "Input", "Line", "Column", "Output", "Page", "x", "y", "h", "v", "W", "H",
    ]
    private static let fieldOrder = ["Input", "Line", "Column", "Output", "Page", "x", "y", "h", "v", "W", "H"]

    /// `mainRelativePath` is the project-relative main source the build
    /// ran on — the known anchor the mapper uses instead of the PDF's
    /// folder (a live build's output hides under `.pitex-live`).
    /// `displayedPDF` is the bytes on screen; a PDF on disk that differs
    /// (rewritten after the build captured it) is refused.
    /// `bufferValidatedSources` names open editor buffers whose freshness is
    /// validated by live content hash (e.g. embedded preview's
    /// `embeddedPreviewSourcesMatch()`) instead of on-disk `sourceStamps`, so
    /// saving an already-previewed dirty buffer does not falsely invalidate
    /// SyncTeX when atomic save changes the file's inode and size.
    func refreshBinding(projectRoot: URL, pdfURL: URL, buildID: String,
                        mainRelativePath: String, displayedPDF: Data? = nil,
                        bufferValidatedSources: Set<URL> = [],
                        isEmbeddedPreview: Bool = false) async throws -> SyncTeXBinding {
        // synctex reports canonicalized paths (e.g. /private/tmp/... for a
        // project opened as /tmp/...), so the binding stores resolved URLs and
        // every query path is formed against the resolved root.
        let root = projectRoot.resolvingSymlinksInPath().standardizedFileURL
        let pdf = pdfURL.resolvingSymlinksInPath().standardizedFileURL
        // Restoring/re-entering an existing PDF must never promote a stale
        // companion that failed usability validation.
        if !isEmbeddedPreview, buildID == "existing-pdf", !synctexCompanionUsable(pdfURL: pdf) {
            throw SyncTeXSupportError.staleResult
        }
        digestCache.removeAll(keepingCapacity: true)
        let outputHash = try fileDigest(pdf)
        if let displayedPDF, Self.hexDigest(displayedPDF) != outputHash { throw SyncTeXQueryError.staleResult }
        let fingerprint = try syncTeXFingerprint(pdfURL: pdf)
        // Parse once per build. A failed parse, or a .synctex rewritten
        // during it, keeps no index: queries then run the CLI — except when
        // CSyncTeX refused the file for exceeding its safety budget, which
        // fails closed without falling back to the unbounded CLI. Held in a
        // local: another refresh may replace `parsed` while this one awaits.
        let index: SyncTeXIndex?
        switch SyncTeXIndex.open(outputURL: pdf) {
        case .opened(let opened):
            index = (try? syncTeXFingerprint(pdfURL: pdf)) == fingerprint ? opened : nil
        case .budgetExceeded:
            parsed = nil
            throw SyncTeXSupportError.budgetExceeded
        case .failed:
            index = nil
        }
        parsed = index.map { (pdf, fingerprint, $0) }
        if index == nil { _ = try await resolvedTool() }
        // Input tag 1 records the original main source. Its absolute path
        // on the build device minus the known project-relative main
        // reveals the remote project root; a relative recording means the
        // build ran here and inputs are already local anchors.
        let inputs = try Self.parseValidInputs(index?.inputLines ?? Self.inputLines(of: pdf))
        let recordedRoot = (inputs.first { $0.tag == 1 }?.path.value).flatMap {
            SyncTeXSourceMapper.recordedProjectRoot(originalMain: $0, mainRelative: mainRelativePath)
        }
        let skippedStamps = bufferValidatedSources.map { $0.resolvingSymlinksInPath().standardizedFileURL }
        var sourcePaths: [String: URL] = [:]
        var recordedInputs: [String: String] = [:]
        var sourceStamps: [URL: [Int64]] = [:]
        for input in inputs {
            let path = input.path.value
            guard let relative = SyncTeXSourceMapper.projectRelativePath(
                recordedPath: path,
                projectRoot: root.path,
                mainRelative: mainRelativePath,
                recordedRoot: recordedRoot
            ) else { continue }
            let mapped = root.appendingPathComponent(relative)
                .resolvingSymlinksInPath().standardizedFileURL
            guard mapped.path.hasPrefix(root.path + "/"),
                  FileManager.default.isReadableFile(atPath: mapped.path) else { continue }
            sourcePaths[path] = mapped
            if recordedInputs[path] == nil { recordedInputs[path] = input.recordedPath }
            if !skippedStamps.contains(where: { Self.sameFile($0, mapped) }),
               sourceStamps[mapped] == nil, let stamp = try? Self.fileStamp(mapped) {
                sourceStamps[mapped] = stamp
            }
        }
        if !isEmbeddedPreview, buildID != "existing-pdf" {
            SyncTeXVerifiedPairs.record(pdfURL: pdf, outputHash: outputHash, fingerprint: fingerprint)
        }
        return SyncTeXBinding(
            revision: try SyncTeXRevision(buildID: buildID, fingerprint: fingerprint),
            outputHash: outputHash,
            pdfURL: pdf,
            projectRoot: root,
            // Same anchor the mapper uses: the directory of the known
            // main source (project root when the main sits at top level).
            sourceRoot: root.appendingPathComponent(
                (mainRelativePath as NSString).deletingLastPathComponent
            ).standardizedFileURL,
            sourcePaths: sourcePaths,
            recordedInputs: recordedInputs,
            sourceStamps: sourceStamps
        )
    }

    func forward(
        binding: SyncTeXBinding,
        sourceURL: URL,
        line: Int,
        column: Int
    ) async throws -> SyncTeXQueryCandidate {
        let resolvedSource = sourceURL.resolvingSymlinksInPath().standardizedFileURL
        try validate(binding)
        // Require a mapped input with the same file identity; never fall back
        // to an unmapped path that upstream SyncTeX could match by basename.
        guard let matchedInput = binding.sourcePaths.first(where: { Self.sameFile($0.value, resolvedSource) }) else {
            throw SyncTeXSupportError.noResult
        }
        let inputPath = binding.recordedInputs[matchedInput.key] ?? matchedInput.key
        let canonicalSource = matchedInput.value
        let output = try await synctexOutput(
            binding: binding,
            arguments: ["view", "-i", "\(line):\(column):\(inputPath)", "-o", binding.pdfURL.path]
        ) { $0.view(input: inputPath, line: line, column: column, outputLabel: binding.pdfURL.path) }
        try validate(binding)
        let normalized = Self.normalize(
            output,
            queryFields: [
                "Input": canonicalSource.path,
                "Line": "\(line)",
                "Column": "\(column)",
                "Output": Self.outputIdentity(binding),
            ],
            binding: binding
        )
        let document = try SyncTeXQueryParser.parse(
            normalized,
            projectRoot: binding.projectRoot.path,
            binding: try SyncTeXOutputBinding(
                revision: binding.revision,
                outputHash: binding.outputHash
            )
        )
        let sourcePath = try NormalizedSourcePath(
            String(canonicalSource.path.dropPrefix(binding.projectRoot.path + "/"))
        )
        let pdfPath = try NormalizedSourcePath(Self.outputIdentity(binding))
        return try ExactSyncTeXQuerySelector.forward(
            Array(document.candidates.prefix(1)),
            query: ForwardSyncQuery(
                revision: binding.revision,
                source: SourceLocation(path: sourcePath, line: line, column: column),
                expectedPDF: pdfPath
            ),
            outputHash: binding.outputHash
        )
    }

    func inverse(
        binding: SyncTeXBinding,
        page: Int,
        point: SyncTeXCore.PDFPoint
    ) async throws -> SyncTeXQueryCandidate {
        try validate(binding)
        let output = try await synctexOutput(
            binding: binding,
            arguments: ["edit", "-o", "\(page):\(point.x):\(point.y):\(binding.pdfURL.path)"]
        ) { $0.edit(page: page, x: point.x, y: point.y, outputLabel: binding.pdfURL.path) }
        try validate(binding)
        let normalized = Self.normalize(
            output,
            queryFields: [
                // `synctex edit` reports Column:-1 (whole line); the normalized
                // format requires a nonnegative column.
                "Column": "0",
                "Page": "\(page)",
                "x": "\(point.x)",
                "y": "\(point.y)",
                "h": "\(point.x)",
                "v": "\(point.y)",
                "W": "0",
                "H": "0",
                "Output": Self.outputIdentity(binding),
            ],
            binding: binding
        )
        let document = try SyncTeXQueryParser.parse(
            normalized,
            projectRoot: binding.projectRoot.path,
            binding: try SyncTeXOutputBinding(
                revision: binding.revision,
                outputHash: binding.outputHash
            )
        )
        let pdfPath = try NormalizedSourcePath(Self.outputIdentity(binding))
        return try ExactSyncTeXQuerySelector.inverse(
            Array(document.candidates.prefix(1)),
            query: InverseSyncQuery(
                revision: binding.revision,
                pdf: PDFLocation(pdfPath: pdfPath, page: page, point: point)
            ),
            outputHash: binding.outputHash,
            coordinateEpsilon: 2
        )
    }

    /// The stdout of `synctex <arguments>`, answered by `inProcess` from the
    /// binding's parsed index when there is one.
    private func synctexOutput(
        binding: SyncTeXBinding,
        arguments: [String],
        inProcess: (SyncTeXIndex) -> String?
    ) async throws -> String {
        if let parsed, parsed.pdfURL == binding.pdfURL, parsed.fingerprint == binding.revision.fingerprint,
           let output = inProcess(parsed.index) {
            return output
        }
        let synctex = try await resolvedTool()
        let result = try await runner.run(
            try DirectCommandPlan(
                executable: synctex,
                arguments: arguments,
                // Recorded relative inputs resolve against the known
                // source directory, not the PDF's (hidden live) folder.
                workingDirectory: .explicit(binding.sourceRoot.path)
            ),
            projectRoot: binding.projectRoot,
            timeout: .seconds(15)
        )
        return String(decoding: result.standardOutput, as: UTF8.self)
    }

    /// Maximum decompressed SyncTeX metadata size accepted when reading from
    /// disk (matches CSyncTeX `READ_BUDGET_MAX` and Rust `MAX_SYNCTEX_BYTES`).
    private static let maxMetadataBytes = 64 * 1024 * 1024

    /// The `Input:` lines of the .synctex(.gz) next to `pdf`, read from disk —
    /// only when the in-process parse failed and left no index to ask.
    private static func inputLines(of pdf: URL) throws -> String {
        let metadata = metadataURL(pdf)
        if metadata.pathExtension == "gz" {
            let data: Data
            do {
                data = try SyncTeXGzip.decompress(at: metadata, maxBytes: Self.maxMetadataBytes + 1)
            } catch {
                throw SyncTeXSupportError.missingMetadata
            }
            guard data.count <= Self.maxMetadataBytes else {
                throw SyncTeXSupportError.budgetExceeded
            }
            return inputLines(data)
        }
        if let size = (try? metadata.resourceValues(forKeys: [.fileSizeKey]))?.fileSize,
           size > Self.maxMetadataBytes {
            throw SyncTeXSupportError.budgetExceeded
        }
        var data = Data()
        try FileChunks.read(metadata) { chunk in
            guard data.count + chunk.count <= Self.maxMetadataBytes else {
                throw SyncTeXSupportError.budgetExceeded
            }
            data.append(chunk)
        }
        return inputLines(data)
    }

    /// Parses `Input:` lines tolerantly for `refreshBinding`: a single empty,
    /// duplicate, or malformed `Input:` record is skipped instead of disabling
    /// SyncTeX for the whole document, while zero valid inputs fails closed.
    private static func parseValidInputs(_ text: String) throws -> [SyncTeXInput] {
        var inputs: [SyncTeXInput] = []
        var seenTags: Set<Int> = []
        for rawLine in text.split(separator: "\n", omittingEmptySubsequences: false) where rawLine.hasPrefix("Input:") {
            let body = rawLine.dropFirst("Input:".count)
            guard let separator = body.firstIndex(of: ":"),
                  let tag = Int(body[..<separator]),
                  tag >= 0,
                  !seenTags.contains(tag) else { continue }
            let rawPath = String(body[body.index(after: separator)...]).trimmingCharacters(in: .whitespacesAndNewlines)
            guard let normalized = try? NormalizedSourcePath(preservingRelativeParents: rawPath),
                  let input = try? SyncTeXInput(tag: tag, path: normalized, recordedPath: rawPath) else { continue }
            seenTags.insert(tag)
            inputs.append(input)
        }
        guard !inputs.isEmpty else { throw SyncTeXSupportError.missingMetadata }
        return inputs.sorted { $0.tag < $1.tag }
    }

    /// The file synctex itself reads: the plain .synctex when present, else
    /// the .gz (upstream's open order), so the fingerprint, the parsed index
    /// and the CLI all describe the same file.
    private static func metadataURL(_ pdf: URL) -> URL {
        synctexCompanionURL(for: pdf)
    }

    /// The `Input:` lines of a decompressed .synctex file, joined by \n —
    /// a byte scan so refreshBinding never decodes or splits the whole
    /// metadata blob (tens of MB for a thesis) just to filter it.
    /// Equivalent to decoding the data, splitting on \n and keeping the
    /// lines starting with "Input:" (the prefix is ASCII, and \n can never
    /// sit inside a multi-byte UTF-8 sequence, so per-line decoding is
    /// identical to decoding the whole file first).
    static func inputLines(_ metadata: Data) -> String {
        var lines: [String] = []
        var start = metadata.startIndex
        while start < metadata.endIndex {
            let end = metadata[start...].firstIndex(of: 0x0A) ?? metadata.endIndex
            if metadata[start...].starts(with: "Input:".utf8) {
                lines.append(String(decoding: metadata[start..<end], as: UTF8.self))
            }
            start = metadata.index(after: end)
        }
        return lines.joined(separator: "\n")
    }

    /// The bound PDF as the strict parser admits it: its project-relative
    /// path, or — for an editing preview in its private session directory
    /// outside the project — its file name. The output hash and .synctex
    /// fingerprint still pin the exact artifact; any other Output fails.
    private static func outputIdentity(_ binding: SyncTeXBinding) -> String {
        let prefix = binding.projectRoot.path + "/"
        let path = binding.pdfURL.path
        return path.hasPrefix(prefix) ? String(path.dropFirst(prefix.count)) : binding.pdfURL.lastPathComponent
    }

    /// Collapses raw `synctex` output to the normalized record shape. Fields not
    /// in `allowedFields` are dropped; missing fields are filled from the query.
    private static func normalize(
        _ raw: String,
        queryFields: [String: String],
        binding: SyncTeXBinding
    ) -> String {
        var normalized = "SyncTeX Version:1\nSyncTeX Fingerprint:\(binding.revision.fingerprint)\n"
        var inBlock = false
        var fields: [String: String] = [:]

        func flushBlock() {
            guard !fields.isEmpty else { return }
            var merged = queryFields
            for (key, value) in fields { merged[key] = value }
            normalized += "SyncTeX result begin\n"
            for key in Self.fieldOrder {
                if let value = merged[key] { normalized += "\(key):\(value)\n" }
            }
            normalized += "SyncTeX result end\n"
        }

        for rawLine in raw.split(separator: "\n", omittingEmptySubsequences: false) {
            let line = rawLine.hasSuffix("\r") ? String(rawLine.dropLast()) : String(rawLine)
            if line == "SyncTeX result begin" {
                inBlock = true
                fields = [:]
                continue
            }
            if line == "SyncTeX result end" {
                if inBlock { flushBlock() }
                inBlock = false
                continue
            }
            guard inBlock, let separator = line.firstIndex(of: ":") else { continue }
            let key = String(line[..<separator])
            var value = String(line[line.index(after: separator)...])
            // The CLI encloses all ranked hits in one begin/end pair. Each
            // repeated Output starts another hit; keep that ranking instead
            // of overwriting the best hit with the last one.
            if key == "Output", fields["Output"] != nil {
                flushBlock()
                fields = [:]
            }
            // `synctex` emits Column:-1 for whole-line hits; the normalized
            // format requires nonnegative values, so the query fallback wins.
            if key == "Column", value.hasPrefix("-") { continue }
            // Foundation shortens /private/tmp to /tmp even when resolving
            // symlinks. Normalize CLI paths exactly like the binding root.
            // Leave invalid paths intact for the strict parser to reject.
            if (key == "Input" || key == "Output"), !value.contains("\\"), !value.contains("\0") {
                if key == "Input" {
                    let path = (try? NormalizedSourcePath(preservingRelativeParents: value).value) ?? value
                    // An input the mapper could not anchor stays raw — the
                    // strict selector rejects it rather than following a
                    // fabricated path under the hidden .pitex-live output.
                    if let mapped = binding.sourcePaths[path] { value = mapped.path }
                } else {
                    // Output names the PDF itself; resolving it against its
                    // own directory is correct even under .pitex-live.
                    value = URL(fileNamed: value, from: binding.pdfURL.deletingLastPathComponent())
                        .resolvingSymlinksInPath().standardizedFileURL.path
                    if value == binding.pdfURL.path { value = Self.outputIdentity(binding) }
                }
            }
            if Self.allowedFields.contains(key) { fields[key] = value }
        }
        return normalized
    }

    private func validate(_ binding: SyncTeXBinding) throws {
        guard try syncTeXFingerprint(pdfURL: binding.pdfURL) == binding.revision.fingerprint,
              try fileDigest(binding.pdfURL) == binding.outputHash
        else { throw SyncTeXQueryError.staleResult }
        for (url, expectedStamp) in binding.sourceStamps {
            guard let currentStamp = try? Self.fileStamp(url), currentStamp == expectedStamp else {
                throw SyncTeXQueryError.staleResult
            }
        }
    }

    private static func sameFile(_ lhs: URL, _ rhs: URL) -> Bool {
        if lhs == rhs { return true }
        var a = stat()
        var b = stat()
        guard stat(lhs.path, &a) == 0, stat(rhs.path, &b) == 0 else { return false }
        return a.st_dev == b.st_dev && a.st_ino == b.st_ino
    }

    /// Fingerprint derived from the .synctex file sitting next to the PDF so
    /// every rebuild invalidates previous bindings deterministically.
    private func fileDigest(_ url: URL) throws -> String {
        let before = try Self.fileStamp(url)
        if let cached = digestCache[url], cached.stamp == before { return cached.digest }
        // Read in chunks: an uncompressed .synctex of a long paper can be far larger than its PDF.
        var hasher = SHA256()
        guard try FileChunks.read(url, { hasher.update(data: $0) }) > 0 else { throw SyncTeXSupportError.missingMetadata }
        let digest = hasher.finalize().map { String(format: "%02x", $0) }.joined()
        guard try Self.fileStamp(url) == before else { throw SyncTeXQueryError.staleResult }
        digestCache[url] = (before, digest)
        return digest
    }

    private static func hexDigest(_ data: Data) -> String {
        SHA256.hash(data: data).map { String(format: "%02x", $0) }.joined()
    }

    private static func fileStamp(_ url: URL) throws -> [Int64] {
        var info = stat()
        guard stat(url.path, &info) == 0 else { throw SyncTeXSupportError.missingMetadata }
        return [Int64(info.st_dev), Int64(truncatingIfNeeded: info.st_ino), info.st_size,
                Int64(info.st_mtimespec.tv_sec), Int64(info.st_mtimespec.tv_nsec),
                Int64(info.st_ctimespec.tv_sec), Int64(info.st_ctimespec.tv_nsec)]
    }

    private func syncTeXFingerprint(pdfURL: URL) throws -> UInt64 {
        guard let digest = try? fileDigest(Self.metadataURL(pdfURL)), let value = UInt64(digest.prefix(16), radix: 16)
        else { throw SyncTeXSupportError.missingMetadata }
        return value
    }

    private func resolvedTool() async throws -> String {
        if let toolPath { return toolPath }
        for candidate in ["/Library/TeX/texbin/synctex", "/usr/local/bin/synctex", "/opt/homebrew/bin/synctex", "/usr/bin/synctex"] {
            if FileManager.default.isExecutableFile(atPath: candidate) {
                toolPath = candidate
                return candidate
            }
        }
        let probe = try await runner.run(
            try DirectCommandPlan(executable: "/usr/bin/env", arguments: ["synctex", "--version"]),
            projectRoot: URL(fileURLWithPath: "/tmp"),
            timeout: .seconds(10)
        )
        if case .exited(let code) = probe.termination, code == 0 {
            toolPath = "synctex"
            return "synctex"
        }
        throw SyncTeXSupportError.toolUnavailable
    }
}

private extension String {
    /// Returns the receiver without `prefix`, or unchanged when the prefix is absent.
    func dropPrefix(_ prefix: String) -> Substring {
        hasPrefix(prefix) ? dropFirst(prefix.count) : self[...]
    }
}
