private struct CompatCodingKey: CodingKey {
    let stringValue: String
    let intValue: Int?

    init?(stringValue: String) {
        self.stringValue = stringValue
        self.intValue = nil
    }

    init?(intValue: Int) {
        self.stringValue = String(intValue)
        self.intValue = intValue
    }

    init(_ name: String) {
        self.stringValue = name
        self.intValue = nil
    }
}

private extension KeyedDecodingContainer where Key == CompatCodingKey {
    func decodeCompat<T: Decodable>(_ type: T.Type, camel: String, snake: String) throws -> T {
        let camelKey = CompatCodingKey(camel)
        if contains(camelKey) {
            return try decode(type, forKey: camelKey)
        }
        let snakeKey = CompatCodingKey(snake)
        if contains(snakeKey) {
            return try decode(type, forKey: snakeKey)
        }
        return try decode(type, forKey: camelKey)
    }

    func decodeCompatIfPresent<T: Decodable>(_ type: T.Type, camel: String, snake: String) throws -> T? {
        let camelKey = CompatCodingKey(camel)
        if contains(camelKey) {
            return try decodeIfPresent(type, forKey: camelKey)
        }
        let snakeKey = CompatCodingKey(snake)
        if contains(snakeKey) {
            return try decodeIfPresent(type, forKey: snakeKey)
        }
        return nil
    }
}

public enum SettingsValidationError: Error, Equatable, Sendable {
    case editorFontSizeOutOfRange
    case editorTabWidthOutOfRange
    case emptyCustomShell
    case invalidCustomShell
}

public enum SettingsKey: String, CaseIterable, Codable, Sendable {
    case editor
    case build
    case pdf
    case diagnosticsConsent
    case project
}

public struct EditorPreferences: Codable, Equatable, Sendable {
    public let fontSize: UInt8
    public let tabWidth: UInt8
    public let wrapsLines: Bool
    public let completesDelimiters: Bool
    /// Tab and auto-indent insert spaces (to the next tab stop) instead of
    /// a tab character. Mirrors Rust `inserts_spaces`.
    public let insertsSpaces: Bool

    public init(
        fontSize: UInt8 = 14,
        tabWidth: UInt8 = 4,
        wrapsLines: Bool = true,
        completesDelimiters: Bool = true,
        insertsSpaces: Bool = true
    ) throws {
        guard (8...72).contains(fontSize) else {
            throw SettingsValidationError.editorFontSizeOutOfRange
        }
        guard (1...16).contains(tabWidth) else {
            throw SettingsValidationError.editorTabWidthOutOfRange
        }
        self.fontSize = fontSize
        self.tabWidth = tabWidth
        self.wrapsLines = wrapsLines
        self.completesDelimiters = completesDelimiters
        self.insertsSpaces = insertsSpaces
    }

    public static var safeDefaults: Self { try! Self() }

    /// Stored and imported blobs are clamped here, so a hand-edited or older
    /// value loads in range instead of failing the next validated edit.
    /// Accepts both macOS camelCase and Linux/Windows snake_case keys.
    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CompatCodingKey.self)
        try self.init(
            fontSize: min(max(try c.decodeCompat(UInt8.self, camel: "fontSize", snake: "font_size"), 8), 72),
            tabWidth: min(max(try c.decodeCompat(UInt8.self, camel: "tabWidth", snake: "tab_width"), 1), 16),
            wrapsLines: try c.decodeCompat(Bool.self, camel: "wrapsLines", snake: "wraps_lines"),
            completesDelimiters: try c.decodeCompat(Bool.self, camel: "completesDelimiters", snake: "completes_delimiters"),
            insertsSpaces: try c.decodeCompatIfPresent(Bool.self, camel: "insertsSpaces", snake: "inserts_spaces") ?? true
        )
    }

    public func with(
        fontSize: UInt8? = nil,
        tabWidth: UInt8? = nil,
        wrapsLines: Bool? = nil,
        completesDelimiters: Bool? = nil,
        insertsSpaces: Bool? = nil
    ) throws -> Self {
        try Self(
            fontSize: fontSize ?? self.fontSize,
            tabWidth: tabWidth ?? self.tabWidth,
            wrapsLines: wrapsLines ?? self.wrapsLines,
            completesDelimiters: completesDelimiters ?? self.completesDelimiters,
            insertsSpaces: insertsSpaces ?? self.insertsSpaces
        )
    }
}

public enum TeXEnginePreference: String, Codable, CaseIterable, Sendable {
    case pdfLaTeX
    case xeLaTeX
    case luaLaTeX
}

public enum ShellExecutionPreference: Codable, Equatable, Sendable {
    case disabled
    case custom(command: String)

    private enum CodingKeys: String, CodingKey {
        case disabled
        case custom
    }

    private enum CustomKeys: String, CodingKey {
        case command
    }

    public init(from decoder: Decoder) throws {
        if let single = try? decoder.singleValueContainer(),
           let raw = try? single.decode(String.self) {
            if raw == "disabled" {
                self = .disabled
                return
            }
            throw DecodingError.dataCorruptedError(
                in: single,
                debugDescription: "Unknown ShellExecutionPreference value: \(raw)"
            )
        }
        let c = try decoder.container(keyedBy: CodingKeys.self)
        if c.contains(.disabled) {
            self = .disabled
        } else if c.contains(.custom) {
            let nested = try c.nestedContainer(keyedBy: CustomKeys.self, forKey: .custom)
            self = .custom(command: try nested.decode(String.self, forKey: .command))
        } else {
            throw DecodingError.dataCorrupted(
                DecodingError.Context(
                    codingPath: decoder.codingPath,
                    debugDescription: "Expected 'disabled' or 'custom' in ShellExecutionPreference"
                )
            )
        }
    }

    public func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        switch self {
        case .disabled:
            _ = c.nestedContainer(keyedBy: CustomKeys.self, forKey: .disabled)
        case let .custom(command):
            var nested = c.nestedContainer(keyedBy: CustomKeys.self, forKey: .custom)
            try nested.encode(command, forKey: .command)
        }
    }
}

public struct BuildPreferences: Codable, Equatable, Sendable {
    public let engine: TeXEnginePreference
    public let stopsAfterFirstError: Bool
    public let shellExecution: ShellExecutionPreference
    public let customShellAcknowledged: Bool

    public init(
        engine: TeXEnginePreference = .pdfLaTeX,
        stopsAfterFirstError: Bool = false,
        shellExecution: ShellExecutionPreference = .disabled,
        customShellAcknowledged: Bool = false
    ) throws {
        if case let .custom(command) = shellExecution {
            guard !command.isEmpty else { throw SettingsValidationError.emptyCustomShell }
            guard !command.contains("\0") else { throw SettingsValidationError.invalidCustomShell }
        }
        self.engine = engine
        self.stopsAfterFirstError = stopsAfterFirstError
        self.shellExecution = shellExecution
        self.customShellAcknowledged = customShellAcknowledged
    }

    public static var safeDefaults: Self { try! Self() }

    /// Turns an unusable custom shell off (and unapproved) rather than
    /// rejecting the whole stored blob. A stored `maximumPasses` from older
    /// versions is ignored: latexmk decides the passes.
    /// Accepts both macOS camelCase and Linux/Windows snake_case keys.
    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CompatCodingKey.self)
        var shell = try c.decodeCompat(ShellExecutionPreference.self, camel: "shellExecution", snake: "shell_execution")
        var acknowledged = try c.decodeCompat(Bool.self, camel: "customShellAcknowledged", snake: "custom_shell_acknowledged")
        if case let .custom(command) = shell, command.isEmpty || command.contains("\0") {
            shell = .disabled
            acknowledged = false
        }
        try self.init(
            engine: try c.decode(TeXEnginePreference.self, forKey: CompatCodingKey("engine")),
            stopsAfterFirstError: try c.decodeCompat(Bool.self, camel: "stopsAfterFirstError", snake: "stops_after_first_error"),
            shellExecution: shell,
            customShellAcknowledged: acknowledged
        )
    }

    public func with(
        engine: TeXEnginePreference? = nil,
        stopsAfterFirstError: Bool? = nil,
        customShellAcknowledged: Bool? = nil
    ) throws -> Self {
        try Self(
            engine: engine ?? self.engine,
            stopsAfterFirstError: stopsAfterFirstError ?? self.stopsAfterFirstError,
            shellExecution: shellExecution,
            customShellAcknowledged: customShellAcknowledged ?? self.customShellAcknowledged
        )
    }

    public func selectingShellExecution(_ selection: ShellExecutionPreference) throws -> Self {
        try Self(
            engine: engine,
            stopsAfterFirstError: stopsAfterFirstError,
            shellExecution: selection,
            customShellAcknowledged: false
        )
    }

    /// A custom shell command that `BuildPreferences` rejects returns nil.
    /// The caller keeps the previous value instead of trapping.
    public func replacingCustomShell(command: String) -> BuildPreferences? {
        let execution: ShellExecutionPreference = command.isEmpty ? .disabled : .custom(command: command)
        return try? Self(
            engine: engine,
            stopsAfterFirstError: stopsAfterFirstError,
            shellExecution: execution,
            customShellAcknowledged: customShellAcknowledged
        )
    }

    /// The command a build runs: the build-command field, or the fallback
    /// command when that field is blank.
    public func buildCommand(field: String) -> String {
        guard field.allSatisfy(\.isWhitespace), case let .custom(command) = shellExecution else { return field }
        return command
    }

    /// The approval covers every custom command run through the login shell
    /// (the console build command and ⌃⌘B), not only the fallback command.
    public func acknowledgingCustomShell() throws -> Self {
        try with(customShellAcknowledged: true)
    }
}

public enum PDFPageLayout: String, Codable, CaseIterable, Sendable {
    case singlePage
    case continuous
    case twoUp
}

public struct PDFPreferences: Codable, Equatable, Sendable {
    public let autoReloadAfterBuild: Bool
    public let highlightsSyncLocation: Bool
    public let pageLayout: PDFPageLayout

    public init(
        autoReloadAfterBuild: Bool = true,
        highlightsSyncLocation: Bool = true,
        pageLayout: PDFPageLayout = .continuous
    ) {
        self.autoReloadAfterBuild = autoReloadAfterBuild
        self.highlightsSyncLocation = highlightsSyncLocation
        self.pageLayout = pageLayout
    }

    public static let safeDefaults = Self()

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CompatCodingKey.self)
        self.init(
            autoReloadAfterBuild: try c.decodeCompat(Bool.self, camel: "autoReloadAfterBuild", snake: "auto_reload_after_build"),
            highlightsSyncLocation: try c.decodeCompat(Bool.self, camel: "highlightsSyncLocation", snake: "highlights_sync_location"),
            pageLayout: try c.decodeCompat(PDFPageLayout.self, camel: "pageLayout", snake: "page_layout")
        )
    }
}

public enum ConsentPreference: String, Codable, CaseIterable, Sendable {
    case notGranted
    case granted
}

public struct DiagnosticsConsentPreferences: Codable, Equatable, Sendable {
    public let evidenceLogging: ConsentPreference
    public let debugLogging: ConsentPreference

    public init(
        evidenceLogging: ConsentPreference = .notGranted,
        debugLogging: ConsentPreference = .notGranted
    ) {
        self.evidenceLogging = evidenceLogging
        self.debugLogging = debugLogging
    }

    public static let safeDefaults = Self()

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CompatCodingKey.self)
        self.init(
            evidenceLogging: try c.decodeCompat(ConsentPreference.self, camel: "evidenceLogging", snake: "evidence_logging"),
            debugLogging: try c.decodeCompat(ConsentPreference.self, camel: "debugLogging", snake: "debug_logging")
        )
    }
}

public enum RootFileBehavior: String, Codable, CaseIterable, Sendable {
    case askEveryTime
    case useLastSuccessful
    case discoverFromDocument
}

public struct ProjectPreferences: Codable, Equatable, Sendable {
    public let restoresLastProject: Bool
    public let autosavesDocuments: Bool
    public let rootFileBehavior: RootFileBehavior

    public init(
        restoresLastProject: Bool = false,
        autosavesDocuments: Bool = true,
        rootFileBehavior: RootFileBehavior = .askEveryTime
    ) {
        self.restoresLastProject = restoresLastProject
        self.autosavesDocuments = autosavesDocuments
        self.rootFileBehavior = rootFileBehavior
    }

    public static let safeDefaults = Self()

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CompatCodingKey.self)
        self.init(
            restoresLastProject: try c.decodeCompat(Bool.self, camel: "restoresLastProject", snake: "restores_last_project"),
            autosavesDocuments: try c.decodeCompat(Bool.self, camel: "autosavesDocuments", snake: "autosaves_documents"),
            rootFileBehavior: try c.decodeCompat(RootFileBehavior.self, camel: "rootFileBehavior", snake: "root_file_behavior")
        )
    }
}

public struct PersistedSettings: Codable, Equatable, Sendable {
    public let editor: EditorPreferences
    public let build: BuildPreferences
    public let pdf: PDFPreferences
    public let diagnosticsConsent: DiagnosticsConsentPreferences
    public let project: ProjectPreferences

    public init(
        editor: EditorPreferences = .safeDefaults,
        build: BuildPreferences = .safeDefaults,
        pdf: PDFPreferences = .safeDefaults,
        diagnosticsConsent: DiagnosticsConsentPreferences = .safeDefaults,
        project: ProjectPreferences = .safeDefaults
    ) {
        self.editor = editor
        self.build = build
        self.pdf = pdf
        self.diagnosticsConsent = diagnosticsConsent
        self.project = project
    }

    public static let safeDefaults = Self()

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CompatCodingKey.self)
        self.init(
            editor: try c.decode(EditorPreferences.self, forKey: CompatCodingKey("editor")),
            build: try c.decode(BuildPreferences.self, forKey: CompatCodingKey("build")),
            pdf: try c.decode(PDFPreferences.self, forKey: CompatCodingKey("pdf")),
            diagnosticsConsent: try c.decodeCompat(
                DiagnosticsConsentPreferences.self,
                camel: "diagnosticsConsent",
                snake: "diagnostics_consent"
            ),
            project: try c.decode(ProjectPreferences.self, forKey: CompatCodingKey("project"))
        )
    }
}

public enum CapabilityAvailability: Equatable, Sendable {
    case available
    case unavailable(reason: String)
}

public struct SettingsRuntimeStatus: Equatable, Sendable {
    public let buildCapability: CapabilityAvailability
    public let pdfCapability: CapabilityAvailability

    public init(
        buildCapability: CapabilityAvailability,
        pdfCapability: CapabilityAvailability
    ) {
        self.buildCapability = buildCapability
        self.pdfCapability = pdfCapability
    }
}

public struct SettingsState: Equatable, Sendable {
    public let preferences: PersistedSettings
    public let runtime: SettingsRuntimeStatus

    public init(preferences: PersistedSettings, runtime: SettingsRuntimeStatus) {
        self.preferences = preferences
        self.runtime = runtime
    }
}
