import Foundation

public enum TexDomainValidationError: Error, LocalizedError, Equatable, Sendable {
    case emptyIdentifier
    case identifierTooLong(maximum: Int)
    case invalidIdentifierCharacter
    case emptyPath
    case absolutePath
    case pathEscapesRoot
    case invalidPathCharacter
    case pathComponentTooLong(maximum: Int)

    public var errorDescription: String? {
        switch self {
        case .emptyIdentifier:
            return "The identifier must not be empty."
        case let .identifierTooLong(maximum):
            return "The identifier exceeds the maximum length of \(maximum) bytes."
        case .invalidIdentifierCharacter:
            return "The identifier contains an invalid character."
        case .emptyPath:
            return "The path must not be empty."
        case .absolutePath:
            return "The path must be relative to the project folder."
        case .pathEscapesRoot:
            return "The path escapes the project folder."
        case .invalidPathCharacter:
            return "The path contains an invalid character."
        case let .pathComponentTooLong(maximum):
            return "A path component exceeds the maximum length of \(maximum) bytes."
        }
    }
}

private func validateStableIdentifier(_ value: String) throws {
    guard !value.isEmpty else {
        throw TexDomainValidationError.emptyIdentifier
    }
    guard value.utf8.count <= 128 else {
        throw TexDomainValidationError.identifierTooLong(maximum: 128)
    }
    guard value.utf8.allSatisfy({ byte in
        (byte >= 48 && byte <= 57)
            || (byte >= 65 && byte <= 90)
            || (byte >= 97 && byte <= 122)
            || byte == 45
            || byte == 95
    }) else {
        throw TexDomainValidationError.invalidIdentifierCharacter
    }
}

public struct StableProjectID: Hashable, Codable, Sendable, Comparable {
    public let rawValue: String

    public init(rawValue: String) throws {
        try validateStableIdentifier(rawValue)
        self.rawValue = rawValue
    }

    public init(from decoder: any Decoder) throws {
        let container = try decoder.singleValueContainer()
        try self.init(rawValue: container.decode(String.self))
    }

    public func encode(to encoder: any Encoder) throws {
        var container = encoder.singleValueContainer()
        try container.encode(rawValue)
    }

    public static func < (lhs: Self, rhs: Self) -> Bool {
        lhs.rawValue < rhs.rawValue
    }
}

public struct StableDocumentID: Hashable, Codable, Sendable, Comparable {
    public let rawValue: String

    public init(rawValue: String) throws {
        try validateStableIdentifier(rawValue)
        self.rawValue = rawValue
    }

    public init(from decoder: any Decoder) throws {
        let container = try decoder.singleValueContainer()
        try self.init(rawValue: container.decode(String.self))
    }

    public func encode(to encoder: any Encoder) throws {
        var container = encoder.singleValueContainer()
        try container.encode(rawValue)
    }

    public static func < (lhs: Self, rhs: Self) -> Bool {
        lhs.rawValue < rhs.rawValue
    }
}

public struct NormalizedRelativePath: Hashable, Codable, Sendable, Comparable {
    public let rawValue: String

    public init(rawValue: String) throws {
        guard !rawValue.isEmpty else {
            throw TexDomainValidationError.emptyPath
        }
        guard !rawValue.hasPrefix("/") else {
            throw TexDomainValidationError.absolutePath
        }

        let originalComponents = rawValue.split(
            separator: "/",
            omittingEmptySubsequences: false
        )

        var normalizedComponents: [Substring] = []
        for component in originalComponents {
            if component.isEmpty || component == "." {
                continue
            }
            if component == ".." {
                guard !normalizedComponents.isEmpty else {
                    throw TexDomainValidationError.pathEscapesRoot
                }
                normalizedComponents.removeLast()
                continue
            }
            guard component.utf8.count <= 255 else {
                throw TexDomainValidationError.pathComponentTooLong(maximum: 255)
            }
            guard !component.contains("\0") else {
                throw TexDomainValidationError.invalidPathCharacter
            }
            normalizedComponents.append(component)
        }

        guard !normalizedComponents.isEmpty else {
            throw TexDomainValidationError.emptyPath
        }
        self.rawValue = normalizedComponents.joined(separator: "/")
    }

    public init(from decoder: any Decoder) throws {
        let container = try decoder.singleValueContainer()
        try self.init(rawValue: container.decode(String.self))
    }

    public func encode(to encoder: any Encoder) throws {
        var container = encoder.singleValueContainer()
        try container.encode(rawValue)
    }

    public static func == (lhs: Self, rhs: Self) -> Bool {
        lhs.rawValue.utf8.elementsEqual(rhs.rawValue.utf8)
    }

    public func hash(into hasher: inout Hasher) {
        var copy = rawValue
        copy.withUTF8 { buffer in
            hasher.combine(bytes: UnsafeRawBufferPointer(buffer))
        }
    }

    public static func < (lhs: Self, rhs: Self) -> Bool {
        lhs.rawValue.utf8.lexicographicallyPrecedes(rhs.rawValue.utf8)
    }
}

/// Cyclic pane-focus index math for F6 / Shift+F6 across visible workspace panes.
public enum PaneFocus {
    public static func next(current: Int?, count: Int, forward: Bool) -> Int? {
        guard count > 0 else { return nil }
        guard let current, (0 ..< count).contains(current) else {
            return forward ? 0 : count - 1
        }
        return (current + (forward ? 1 : count - 1)) % count
    }
}
