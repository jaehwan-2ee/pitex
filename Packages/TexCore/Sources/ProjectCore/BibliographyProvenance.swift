import Foundation

/// Shared `.fdb_latexmk` and MD5 provenance checks for generated `.bbl` files.
/// Lives in `ProjectCore` so both `BuildFeature` (via `BuildCore`) and
/// `ProjectFeature` can verify `.bbl` provenance without a sideways dependency.
public enum BibliographyProvenance {
    public static let maxProvenanceBytes = 16 * 1024 * 1024

    /// Verifies that `bblName` (e.g. `main.bbl`) was produced by `bibtex` or
    /// `biber` according to `fdbText` (`.fdb_latexmk`), matches its recorded
    /// MD5, and has at least one `.bib` database that `resolveDatabase`
    /// accepts (inside the project root and present on disk).
    public static func isGeneratedBibliography(
        bblName: String,
        bblData: Data,
        fdbText: String,
        resolveDatabase: (String) -> Bool
    ) -> Bool {
        guard bblName.count > 4, bblName.lowercased().hasSuffix(".bbl") else { return false }
        let stem = String(bblName.dropLast(4))
        let bblDigest = md5Hex(bblData)

        for tool in ["bibtex", "biber"] {
            let rule = "\(tool) \(stem)"
            let headerPrefix = "[\"\(rule)\"] "
            let targetToken = " \"\(bblName)\" "
            let producerSuffix = " \"\(rule)\""
            var producing = false
            var database = false
            var output = false
            for rawLine in fdbText.split(whereSeparator: \.isNewline) {
                let line = String(rawLine)
                if line.hasPrefix("[") {
                    producing = line.hasPrefix(headerPrefix) && line.contains(targetToken) && line.hasSuffix(" 0")
                    continue
                }
                guard line.hasPrefix("  \"") else { continue }
                let rest = line.dropFirst(3)
                guard let split = rest.range(of: "\" ") else { continue }
                let path = String(rest[..<split.lowerBound])
                let record = String(rest[split.upperBound...])
                if producing, path.lowercased().hasSuffix(".bib") {
                    guard resolveDatabase(path) else { return false }
                    database = true
                }
                if path == bblName, record.hasSuffix(producerSuffix) {
                    let fields = record.split(whereSeparator: \.isWhitespace)
                    output = fields.count > 2 && fields[2].lowercased() == bblDigest
                }
            }
            if database && output {
                return true
            }
        }
        return false
    }

    private struct FDBEntry {
        let path: String
        let md5: String
        let producer: String
    }

    private struct FDBRule {
        let name: String
        let header: String
        var entries: [FDBEntry]
    }

    /// True when `<stem>.fdb_latexmk` beside `bbl` proves that `bbl` is still
    /// current for the current on-disk `sources` and `bibInputs`:
    /// - a succeeding `bibtex`/`biber` rule produced `bbl` with its current MD5,
    /// - every in-root input of that rule (including `.aux`/`.bcf` and `.bib`/`.bst`)
    ///   exists on disk with its recorded MD5,
    /// - a succeeding TeX rule in the same `.fdb_latexmk` matches `main`'s and
    ///   every recorded project source's current on-disk MD5 (and no unrecorded
    ///   source or bib input is newer than `bbl`).
    public static func isBibliographyCurrent(
        bbl: URL,
        main: URL,
        root: URL,
        sources: [URL],
        bibInputs: [URL]
    ) -> Bool {
        let fm = FileManager.default
        let bblStd = bbl.resolvingSymlinksInPath().standardizedFileURL
        let mainStd = main.resolvingSymlinksInPath().standardizedFileURL
        let rootStd = root.resolvingSymlinksInPath().standardizedFileURL
        let rootPrefix = rootStd.path.hasSuffix("/") ? rootStd.path : rootStd.path + "/"
        let bblDir = bblStd.deletingLastPathComponent()
        let mainDir = mainStd.deletingLastPathComponent()
        let bblName = bblStd.lastPathComponent
        guard bblName.count > 4, bblName.lowercased().hasSuffix(".bbl") else { return false }
        let stem = String(bblName.dropLast(4))

        let fdbURL = bblDir.appendingPathComponent("\(stem).fdb_latexmk")
        guard let fdbData = try? Data(contentsOf: fdbURL),
              fdbData.count <= maxProvenanceBytes,
              let fdbText = String(data: fdbData, encoding: .utf8),
              let bblData = try? Data(contentsOf: bblStd),
              bblData.count <= maxProvenanceBytes else {
            return false
        }
        let bblDigest = md5Hex(bblData)
        let bblMod = (try? fm.attributesOfItem(atPath: bblStd.path)[.modificationDate] as? Date) ?? .distantPast

        let rules = parseRules(fdbText)

        func insideRoot(_ url: URL) -> Bool {
            let resolved = url.resolvingSymlinksInPath().standardizedFileURL.path
            return resolved.hasPrefix(rootPrefix)
        }

        var md5Cache: [String: String?] = [:]
        func diskMD5(at url: URL) -> String? {
            let key = url.resolvingSymlinksInPath().standardizedFileURL.path
            if let cached = md5Cache[key] { return cached }
            guard let data = try? Data(contentsOf: URL(fileURLWithPath: key)),
                  data.count <= maxProvenanceBytes else {
                md5Cache[key] = nil
                return nil
            }
            let digest = md5Hex(data)
            md5Cache[key] = digest
            return digest
        }

        func resolveRecordedPath(_ raw: String) -> URL? {
            if raw.hasPrefix("/") {
                let candidate = URL(fileURLWithPath: raw).resolvingSymlinksInPath().standardizedFileURL
                if insideRoot(candidate), fm.isReadableFile(atPath: candidate.path) {
                    return candidate
                }
                return nil
            }
            for base in [bblDir, mainDir, rootStd] {
                let candidate = base.appendingPathComponent(raw).resolvingSymlinksInPath().standardizedFileURL
                if insideRoot(candidate), fm.isReadableFile(atPath: candidate.path) {
                    return candidate
                }
            }
            return nil
        }

        func pathMatches(_ recorded: String, url: URL) -> Bool {
            let resolved = url.resolvingSymlinksInPath().standardizedFileURL
            // A file that is here is that file: `a/text.tex` is not the `text.tex` beside main.
            if let local = resolveRecordedPath(recorded) { return local.path == resolved.path }
            let relToRoot = resolved.path.hasPrefix(rootPrefix) ? String(resolved.path.dropFirst(rootPrefix.count)) : nil
            let mainDirPrefix = mainDir.path.hasSuffix("/") ? mainDir.path : mainDir.path + "/"
            let relToMain = resolved.path.hasPrefix(mainDirPrefix) ? String(resolved.path.dropFirst(mainDirPrefix.count)) : nil
            let normalized = recorded.hasPrefix("./") ? String(recorded.dropFirst(2)) : recorded
            if let relToRoot, normalized == relToRoot || normalized.hasSuffix("/" + relToRoot) { return true }
            if let relToMain, normalized == relToMain || normalized.hasSuffix("/" + relToMain) { return true }
            return false
        }

        // 1. Find a succeeding bibtex/biber rule for this stem whose produced
        //    `.bbl` matches `bblDigest` (recorded with producer `rule.name` in
        //    the TeX rule or the bib rule itself).
        let allEntries = rules.flatMap(\.entries)
        let bibRules = rules.filter { rule in
            guard rule.header.hasSuffix(" 0") else { return false }
            let isBibRule = rule.name == "bibtex \(stem)" || rule.name == "biber \(stem)"
                || (rule.name.hasPrefix("bibtex ") && rule.name.hasSuffix("/\(stem)"))
                || (rule.name.hasPrefix("biber ") && rule.name.hasSuffix("/\(stem)"))
            guard isBibRule else { return false }
            return allEntries.contains { entry in
                entry.producer == rule.name
                    && entry.md5 == bblDigest
                    && (entry.path == bblName || entry.path.hasSuffix("/" + bblName))
            }
        }
        guard let bibRule = bibRules.first(where: { rule in
            var sawControlInput = false
            var matchedBibPaths = Set<String>()
            for entry in rule.entries where !entry.md5.isEmpty {
                let lower = entry.path.lowercased()
                // latexmk names the TeX rule that wrote these, never "".
                let control = lower.hasSuffix(".aux") || lower.hasSuffix(".bcf")
                guard control || entry.producer.isEmpty else { continue }
                if let local = resolveRecordedPath(entry.path) {
                    guard diskMD5(at: local) == entry.md5 else { return false }
                    if control { sawControlInput = true }
                    matchedBibPaths.insert(local.path)
                } else if !entry.path.hasPrefix("/") {
                    // Relative input missing locally: cannot verify.
                    return false
                }
            }
            guard sawControlInput else { return false }
            // Every known .bib/.bst input must either match a recorded MD5 in this rule
            // or not be newer than bbl.
            for bib in bibInputs {
                let resolved = bib.resolvingSymlinksInPath().standardizedFileURL
                if matchedBibPaths.contains(resolved.path) { continue }
                if let entry = rule.entries.first(where: { $0.producer.isEmpty && pathMatches($0.path, url: resolved) }) {
                    guard diskMD5(at: resolved) == entry.md5 else { return false }
                    continue
                }
                if let mod = try? fm.attributesOfItem(atPath: resolved.path)[.modificationDate] as? Date, mod > bblMod {
                    return false
                }
            }
            return true
        }) else {
            return false
        }
        _ = bibRule

        // 2. Verify a succeeding TeX rule in the same .fdb_latexmk proves the
        //    current TeX sources match what produced .aux/.bcf.
        let texRuleNames: Set<String> = ["pdflatex", "xelatex", "lualatex", "latex", "dvilualatex", "platex", "uplatex"]
        guard let mainDigest = diskMD5(at: mainStd) else { return false }
        let texRule = rules.first { rule in
            guard rule.header.hasSuffix(" 0"),
                  texRuleNames.contains(rule.name) || rule.name.hasPrefix("custom ") else { return false }
            return rule.entries.contains { entry in
                entry.producer.isEmpty && entry.md5 == mainDigest && pathMatches(entry.path, url: mainStd)
            }
        }
        guard let texRule else { return false }

        // Every source in `sources` must match its recorded MD5 in `texRule`,
        // or (if not recorded there) not be newer than `bbl`.
        for source in sources {
            let resolved = source.resolvingSymlinksInPath().standardizedFileURL
            if let entry = texRule.entries.first(where: { $0.producer.isEmpty && !($0.md5.isEmpty) && pathMatches($0.path, url: resolved) }) {
                guard diskMD5(at: resolved) == entry.md5 else { return false }
            } else if let mod = try? fm.attributesOfItem(atPath: resolved.path)[.modificationDate] as? Date, mod > bblMod {
                return false
            }
        }
        return true
    }

    /// The `.bib` and `.bst` files, as latexmk names them from `mainDirectory`,
    /// that the BibTeX rule of `fdb` (`.fdb_latexmk`) which wrote `bbl` read.
    /// Nil when no succeeding rule recorded the `bbl` as it is now.
    public static func bibtexInputs(of bbl: URL, fdb: URL, mainDirectory: URL) -> [String]? {
        func file(_ path: String) -> String {
            (path.hasPrefix("/") ? URL(fileURLWithPath: path) : mainDirectory.appendingPathComponent(path))
                .resolvingSymlinksInPath().standardizedFileURL.path
        }
        guard let fdbData = try? Data(contentsOf: fdb), fdbData.count <= maxProvenanceBytes,
              let bblData = try? Data(contentsOf: bbl), bblData.count <= maxProvenanceBytes else { return nil }
        let digest = md5Hex(bblData)
        let target = file(bbl.path)
        let rules = parseRules(String(decoding: fdbData, as: UTF8.self))
        let written = Set(rules.flatMap(\.entries).filter { $0.md5 == digest && file($0.path) == target }.map(\.producer))
        let rule = rules.first { $0.name.hasPrefix("bibtex ") && $0.header.hasSuffix(" 0") && written.contains($0.name) }
        return rule?.entries.map(\.path).filter { [".bib", ".bst"].contains($0.suffix(4).lowercased()) }
    }

    private static func parseRules(_ fdbText: String) -> [FDBRule] {
        var rules: [FDBRule] = []
        for rawLine in fdbText.split(whereSeparator: \.isNewline) {
            let line = String(rawLine)
            if line.hasPrefix("[\"") {
                let rest = line.dropFirst(2)
                guard let endQuote = rest.range(of: "\"]") else { continue }
                let name = String(rest[..<endQuote.lowerBound])
                rules.append(FDBRule(name: name, header: line, entries: []))
                continue
            }
            guard !rules.isEmpty, line.hasPrefix("  \"") else { continue }
            let rest = line.dropFirst(3)
            guard let split = rest.range(of: "\" ") else { continue }
            let path = String(rest[..<split.lowerBound])
            let record = String(rest[split.upperBound...])
            let fields = record.split(whereSeparator: \.isWhitespace)
            guard fields.count >= 3 else { continue }
            let md5 = String(fields[2]).lowercased()
            let producer: String
            if let firstQuote = record.firstIndex(of: "\""),
               let lastQuote = record.lastIndex(of: "\""),
               firstQuote < lastQuote {
                producer = String(record[record.index(after: firstQuote)..<lastQuote])
            } else {
                producer = ""
            }
            rules[rules.count - 1].entries.append(FDBEntry(path: path, md5: md5, producer: producer))
        }
        return rules
    }

    /// Pure-Swift RFC 1321 MD5 (matches latexmk's Perl Digest::MD5 hex output
    /// without adding CryptoKit or CommonCrypto dependencies).
    public static func md5Hex(_ data: Data) -> String {
        let shifts: [UInt32] = [
            7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22,
            5,  9, 14, 20, 5,  9, 14, 20, 5,  9, 14, 20, 5,  9, 14, 20,
            4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23,
            6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
        ]
        let table: [UInt32] = [
            0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613, 0xfd469501,
            0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193, 0xa679438e, 0x49b40821,
            0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d, 0x02441453, 0xd8a1e681, 0xe7d3fbc8,
            0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed, 0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a,
            0xfffa3942, 0x8771f681, 0x6d9d6122, 0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70,
            0x289b7ec6, 0xeaa127fa, 0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665,
            0xf4292244, 0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
            0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb, 0xeb86d391,
        ]
        var bytes = [UInt8](data)
        let bitLength = UInt64(bytes.count) &* 8
        bytes.append(0x80)
        while bytes.count % 64 != 56 { bytes.append(0) }
        for shift in stride(from: 0, to: 64, by: 8) {
            bytes.append(UInt8(truncatingIfNeeded: bitLength >> shift))
        }
        var a0: UInt32 = 0x67452301
        var b0: UInt32 = 0xefcdab89
        var c0: UInt32 = 0x98badcfe
        var d0: UInt32 = 0x10325476
        var words = [UInt32](repeating: 0, count: 16)
        for offset in stride(from: 0, to: bytes.count, by: 64) {
            for w in 0..<16 {
                let i = offset + w * 4
                words[w] = UInt32(bytes[i])
                    | (UInt32(bytes[i + 1]) << 8)
                    | (UInt32(bytes[i + 2]) << 16)
                    | (UInt32(bytes[i + 3]) << 24)
            }
            var a = a0, b = b0, c = c0, d = d0
            for i in 0..<64 {
                let f: UInt32
                let g: Int
                switch i {
                case 0..<16:
                    f = (b & c) | (~b & d)
                    g = i
                case 16..<32:
                    f = (d & b) | (~d & c)
                    g = (5 * i + 1) & 15
                case 32..<48:
                    f = b ^ c ^ d
                    g = (3 * i + 5) & 15
                default:
                    f = c ^ (b | ~d)
                    g = (7 * i) & 15
                }
                let sum = a &+ f &+ table[i] &+ words[g]
                let s = shifts[i]
                let rotated = (sum << s) | (sum >> (32 - s))
                a = d
                d = c
                c = b
                b = b &+ rotated
            }
            a0 &+= a
            b0 &+= b
            c0 &+= c
            d0 &+= d
        }
        let hex: [UInt8] = Array("0123456789abcdef".utf8)
        var out = [UInt8]()
        out.reserveCapacity(32)
        for word in [a0, b0, c0, d0] {
            for shift in stride(from: 0, to: 32, by: 8) {
                let byte = Int((word >> shift) & 0xff)
                out.append(hex[byte >> 4])
                out.append(hex[byte & 0x0f])
            }
        }
        return String(decoding: out, as: UTF8.self)
    }
}
