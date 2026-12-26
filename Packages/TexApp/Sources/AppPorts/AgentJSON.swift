import Foundation

/// JSONL decoding helpers for the agent RPC stream and saved session files.
public enum AgentJSON {
    public enum DecodeResult {
        case object([String: Any])
        /// Blank or non-JSON stdout line (does not begin with `{`).
        case ignored
        /// Line began with `{` (an RPC JSON object) but could not be decoded even after surrogate repair.
        case failed(String)
    }

    /// Replaces unpaired UTF-16 surrogate escapes (`\uD800`–`\uDFFF` not forming a valid
    /// high+low pair) inside JSON string literals with `\uFFFD`, leaving valid surrogate
    /// pairs, escaped backslashes (`\\ud83d`), and non-string bytes untouched.
    /// Zero-copy fast path when no lone surrogate escape is present.
    public static func repairUnpairedSurrogates(_ data: Data) -> Data {
        let count = data.count
        guard count >= 6 else { return data }
        var repaired: [UInt8]?
        data.withUnsafeBytes { raw in
            guard let base = raw.bindMemory(to: UInt8.self).baseAddress else { return }
            var inString = false
            var index = 0
            while index < count {
                let byte = base[index]
                if !inString {
                    if byte == 0x22 { inString = true }
                    index += 1
                    continue
                }
                if byte == 0x22 {
                    inString = false
                    index += 1
                    continue
                }
                if byte != 0x5c {
                    index += 1
                    continue
                }
                guard index + 1 < count else { break }
                if base[index + 1] != 0x75 {
                    // Any non-\u escape (including \\ and \") consumes two bytes so \\ud83d stays literal.
                    index += 2
                    continue
                }
                guard let unit = hex4(base, at: index + 2, count: count) else {
                    index += 2
                    continue
                }
                if unit >= 0xD800 && unit <= 0xDBFF {
                    if index + 11 < count,
                       base[index + 6] == 0x5c, base[index + 7] == 0x75,
                       let low = hex4(base, at: index + 8, count: count),
                       low >= 0xDC00 && low <= 0xDFFF {
                        index += 12
                        continue
                    }
                    if repaired == nil {
                        repaired = Array(UnsafeBufferPointer(start: base, count: count))
                    }
                    writeReplacement(&repaired!, at: index)
                    index += 6
                } else if unit >= 0xDC00 && unit <= 0xDFFF {
                    if repaired == nil {
                        repaired = Array(UnsafeBufferPointer(start: base, count: count))
                    }
                    writeReplacement(&repaired!, at: index)
                    index += 6
                } else {
                    index += 6
                }
            }
        }
        return repaired.map { Data($0) } ?? data
    }

    /// Decodes a JSON object from raw bytes, repairing lone UTF-16 surrogate escapes first.
    public static func decodeObject(_ line: Data) -> [String: Any]? {
        guard !line.isEmpty else { return nil }
        let repaired = repairUnpairedSurrogates(line)
        return (try? JSONSerialization.jsonObject(with: repaired)) as? [String: Any]
    }

    /// Decodes one stdout JSONL line from the agent subprocess, distinguishing ignored
    /// non-JSON noise from corrupted JSON object frames that must be surfaced to the host.
    public static func decodeLine(_ line: Data) -> DecodeResult {
        guard let first = line.first(where: { $0 != 0x20 && $0 != 0x09 && $0 != 0x0d }) else {
            return .ignored
        }
        guard first == 0x7b else { return .ignored }
        let repaired = repairUnpairedSurrogates(line)
        do {
            guard let object = try JSONSerialization.jsonObject(with: repaired) as? [String: Any] else {
                return .failed("expected a JSON object")
            }
            return .object(object)
        } catch {
            return .failed(error.localizedDescription)
        }
    }

    private static func hex4(_ base: UnsafePointer<UInt8>, at offset: Int, count: Int) -> UInt16? {
        guard offset + 3 < count,
              let d0 = hexNibble(base[offset]),
              let d1 = hexNibble(base[offset + 1]),
              let d2 = hexNibble(base[offset + 2]),
              let d3 = hexNibble(base[offset + 3]) else { return nil }
        return (d0 << 12) | (d1 << 8) | (d2 << 4) | d3
    }

    private static func hexNibble(_ byte: UInt8) -> UInt16? {
        switch byte {
        case 0x30...0x39: return UInt16(byte - 0x30)
        case 0x41...0x46: return UInt16(byte - 0x41 + 10)
        case 0x61...0x66: return UInt16(byte - 0x61 + 10)
        default: return nil
        }
    }

    private static func writeReplacement(_ bytes: inout [UInt8], at offset: Int) {
        // Exact 6-byte replacement: \uFFFD
        bytes[offset] = 0x5c
        bytes[offset + 1] = 0x75
        bytes[offset + 2] = 0x46
        bytes[offset + 3] = 0x46
        bytes[offset + 4] = 0x46
        bytes[offset + 5] = 0x44
    }
}
