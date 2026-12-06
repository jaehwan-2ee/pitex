public enum SettingsValidationError: Error, Equatable, Sendable {
    case editorFontSizeOutOfRange
    case editorTabWidthOutOfRange
    case buildPassLimitOutOfRange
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
    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        try self.init(
            fontSize: min(max(try c.decode(UInt8.self, forKey: .fontSize), 8), 72),
            tabWidth: min(max(try c.decode(UInt8.self, forKey: .tabWidth), 1), 16),
            wrapsLines: try c.decode(Bool.self, forKey: .wrapsLines),
            completesDelimiters: try c.decode(Bool.self, forKey: .completesDelimiters),
            insertsSpaces: try c.decodeIfPresent(Bool.self, forKey: .insertsSpaces) ?? true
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
}

public struct BuildPreferences: Codable, Equatable, Sendable {
    public let engine: TeXEnginePreference
    public let maximumPasses: UInt8
    public let stopsAfterFirstError: Bool
    public let shellExecution: ShellExecutionPreference
    public let customShellAcknowledged: Bool

    public init(
        engine: TeXEnginePreference = .pdfLaTeX,
        maximumPasses: UInt8 = 3,
        stopsAfterFirstError: Bool = false,
        shellExecution: ShellExecutionPreference = .disabled,
        customShellAcknowledged: Bool = false
    ) throws {
        guard (1...10).contains(maximumPasses) else {
            throw SettingsValidationError.buildPassLimitOutOfRange
        }
        if case let .custom(command) = shellExecution {
            guard !command.isEmpty else { throw SettingsValidationError.emptyCustomShell }
            guard !command.contains("\0") else { throw SettingsValidationError.invalidCustomShell }
        }
        self.engine = engine
        self.maximumPasses = maximumPasses
        self.stopsAfterFirstError = stopsAfterFirstError
        self.shellExecution = shellExecution
        self.customShellAcknowledged = customShellAcknowledged
    }

    public static var safeDefaults: Self { try! Self() }

    /// Clamps the pass limit and turns an unusable custom shell off (and
    /// unapproved) rather than rejecting the whole stored blob.
    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        var shell = try c.decode(ShellExecutionPreference.self, forKey: .shellExecution)
        var acknowledged = try c.decode(Bool.self, forKey: .customShellAcknowledged)
        if case let .custom(command) = shell, command.isEmpty || command.contains("\0") {
            shell = .disabled
            acknowledged = false
        }
        try self.init(
            engine: try c.decode(TeXEnginePreference.self, forKey: .engine),
            maximumPasses: min(max(try c.decode(UInt8.self, forKey: .maximumPasses), 1), 10),
            stopsAfterFirstError: try c.decode(Bool.self, forKey: .stopsAfterFirstError),
            shellExecution: shell,
            customShellAcknowledged: acknowledged
        )
    }

    public func with(
        engine: TeXEnginePreference? = nil,
        maximumPasses: UInt8? = nil,
        stopsAfterFirstError: Bool? = nil,
        customShellAcknowledged: Bool? = nil
    ) throws -> Self {
        try Self(
            engine: engine ?? self.engine,
            maximumPasses: maximumPasses ?? self.maximumPasses,
            stopsAfterFirstError: stopsAfterFirstError ?? self.stopsAfterFirstError,
            shellExecution: shellExecution,
            customShellAcknowledged: customShellAcknowledged ?? self.customShellAcknowledged
        )
    }

    public func selectingShellExecution(_ selection: ShellExecutionPreference) throws -> Self {
        try Self(
            engine: engine,
            maximumPasses: maximumPasses,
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
            maximumPasses: maximumPasses,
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
