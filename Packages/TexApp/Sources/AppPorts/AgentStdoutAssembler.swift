import Foundation

/// One stdout line of the agent, or the notice that a line passed the cap and was discarded.
public enum AgentStdoutLine: Equatable, Sendable {
    case line(Data)
    case tooLong
}

public struct AgentStdoutAssembler: Equatable, Sendable {
    /// Comfortably above 8 × 5 MiB base64 image attachments plus JSON framing; the GTK shell's cap.
    public static let defaultMaxLineBytes = 64 * 1024 * 1024

    public let maxLineBytes: Int
    public private(set) var buffered = Data()
    private var skippingToNewline = false

    public init(maxLineBytes: Int = defaultMaxLineBytes) {
        self.maxLineBytes = maxLineBytes
    }

    /// A line past the cap is reported once, as soon as it is known, and discarded through its newline.
    public mutating func append(_ chunk: Data) -> [AgentStdoutLine] {
        var lines: [AgentStdoutLine] = []
        var index = chunk.startIndex
        while index < chunk.endIndex {
            if skippingToNewline {
                guard let newline = chunk[index...].firstIndex(of: 0x0a) else { break }
                skippingToNewline = false
                index = chunk.index(after: newline)
                continue
            }
            guard let newline = chunk[index...].firstIndex(of: 0x0a) else {
                buffered.append(chunk[index...])
                if buffered.count > maxLineBytes {
                    buffered = Data()
                    skippingToNewline = true
                    lines.append(.tooLong)
                }
                break
            }
            buffered.append(chunk[index..<newline])
            index = chunk.index(after: newline)
            if buffered.count > maxLineBytes {
                buffered = Data()
                lines.append(.tooLong)
                continue
            }
            var line = buffered
            buffered.removeAll(keepingCapacity: true)
            if line.last == 0x0d { line.removeLast() }
            if !line.isEmpty { lines.append(.line(line)) }
        }
        return lines
    }
}
