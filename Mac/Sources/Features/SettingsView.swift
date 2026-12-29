import AppKit
import AppPorts
import BuildCore
import CoreServices
import EditorMacAdapter
import RemoteCore
import SettingsFeature
import SwiftUI
import UniformTypeIdentifiers

enum ShippedAgentProvider: String, CaseIterable {
    case pi, claude, agy
    case appleFM = "apple-fm"

    static var selectableCases: [ShippedAgentProvider] {
        let canRunAppleFM: Bool
        if case .available = AppleFMRuntime.availability() {
            canRunAppleFM = true
        } else {
            canRunAppleFM = false
        }
        return allCases.filter { provider in
            provider != .appleFM || canRunAppleFM
        }
    }

    var label: LocalizedStringKey {
        switch self {
        case .pi: "settings.ai.backend_pi"
        case .claude: "settings.ai.backend_claude"
        case .agy: "settings.ai.backend_agy"
        case .appleFM: "settings.ai.backend_apple_fm"
        }
    }

    var bridgeAdapterID: String? {
        switch self {
        case .pi, .appleFM: nil
        case .claude, .agy: rawValue
        }
    }
}

/// Persists validated settings to UserDefaults. Secret material never lands
/// here — only the preference schema owned by SettingsFeature.
@MainActor
final class SettingsStore: ObservableObject {
    /// One store for every window, so a change made in one window's
    /// Settings reaches the others immediately.
    static let shared = SettingsStore()

    @Published private(set) var settings: PersistedSettings {
        didSet { persist() }
    }
    /// Shown in red on the Editor and Compile tabs.
    @Published private(set) var settingsError: String?
    /// The stored blob failed to decode: keep it on disk instead of letting
    /// the next change overwrite it with defaults.
    private var storedSettingsUnreadable = false
    @Published var customShellExecutable: String {
        didSet { store(customShellExecutable, forKey: "customShellExecutable") }
    }
    @Published var switchToPDFOnBuild: Bool {
        didSet { store(switchToPDFOnBuild, forKey: "pitex.pref.build.switchToPDFOnBuild") }
    }
    /// `pitex.pref.preview.separateWindow` — a project opens with its
    /// preview already in its own window. Off keeps the inline pane.
    @Published var previewInSeparateWindow: Bool {
        didSet { store(previewInSeparateWindow, forKey: "pitex.pref.preview.separateWindow") }
    }
    /// `pitex.pref.preview.invertPDF` — Dark PDF: the preview inverts page luma.
    @Published var invertPDF: Bool {
        didSet { store(invertPDF, forKey: "pitex.pref.preview.invertPDF") }
    }
    @Published var jumpToCursorAfterBuild: Bool {
        didSet { store(jumpToCursorAfterBuild, forKey: "pitex.pref.build.jumpToCursorAfterBuild") }
    }
    /// `pitex.pref.build.liveCompile*` — rebuild automatically once typing
    /// pauses. Live builds save open edited files first and write into the
    /// project's `.pitex-live/` directory, never the regular outputs.
    /// (Same key names on Linux/Windows.)
    static let liveCompileDelayRange = 200...10_000
    @Published var liveCompileEnabled: Bool {
        didSet { store(liveCompileEnabled, forKey: "pitex.pref.build.liveCompileEnabled") }
    }
    /// Idle milliseconds before a live build starts, clamped 200…10000.
    @Published var liveCompileDelayMilliseconds: Int {
        didSet {
            let clamped = min(max(liveCompileDelayMilliseconds, Self.liveCompileDelayRange.lowerBound),
                              Self.liveCompileDelayRange.upperBound)
            if clamped != liveCompileDelayMilliseconds { liveCompileDelayMilliseconds = clamped }
            store(liveCompileDelayMilliseconds,
                                      forKey: "pitex.pref.build.liveCompileDelayMilliseconds")
        }
    }
    /// SyncTeX moves the PDF to the caret after a successful live build.
    @Published var liveCompileFollowCursor: Bool {
        didSet { store(liveCompileFollowCursor, forKey: "pitex.pref.build.liveCompileFollowCursor") }
    }
    /// `pitex.pref.build.livePreviewBackend` — which engine produces the
    /// live editing preview: `embedded` (previews edits without saving
    /// source files) or `compiler` (the project toolchain compatibility
    /// path). Missing or unknown stored values resolve to `embedded`; a
    /// persisted `compiler` choice is kept. Manual Build still uses the
    /// selected project compiler either way. (Same key on Linux/Windows.)
    @Published var livePreviewBackend: String {
        didSet {
            let normalized = Self.livePreviewBackendValue(livePreviewBackend)
            if normalized != livePreviewBackend { livePreviewBackend = normalized }
            store(livePreviewBackend, forKey: "pitex.pref.build.livePreviewBackend")
        }
    }
    /// Legacy backup key, retained for compatibility. Launch always shows
    /// Open and does not use this value to reopen a saved workspace.
    @Published var restoreSession: Bool {
        didSet { store(restoreSession, forKey: "pitex.pref.editor.restoreSession") }
    }
    @Published var codeFolding: Bool {
        didSet { store(codeFolding, forKey: "pitex.pref.editor.codeFolding") }
    }
    @Published var vimMode: Bool {
        didSet { store(vimMode, forKey: "pitex.pref.editor.vimMode") }
    }
    @Published var minimap: Bool {
        didSet { store(minimap, forKey: "pitex.pref.editor.minimap") }
    }
    /// Optional LanguageTool grammar check, off by default.
    @Published var languageToolEnabled: Bool {
        didSet { store(languageToolEnabled, forKey: LanguageTool.enabledKey) }
    }
    /// LanguageTool server base URL (defaults to http://localhost:8081).
    @Published var languageToolURL: String {
        didSet { store(languageToolURL, forKey: LanguageTool.serverURLKey) }
    }
    @Published var spellCheck: Bool {
        didSet { store(spellCheck, forKey: "pitex.pref.editor.spellCheck") }
    }
    /// The user snippet library; only a changed library is stored.
    @Published var snippets: String {
        didSet {
            if snippets == SnippetLibrary.defaultText {
                store(nil, forKey: SnippetLibrary.preferenceKey)
            } else {
                store(snippets, forKey: SnippetLibrary.preferenceKey)
            }
        }
    }
    /// A spell-checker language code, or "" to identify the language automatically.
    @Published var spellCheckLanguage: String {
        didSet {
            store(spellCheckLanguage, forKey: "pitex.pref.editor.spellCheckLanguage")
            Self.applySpellCheckLanguage(spellCheckLanguage)
        }
    }

    /// NSSpellChecker's language is app-wide, so it follows the setting here
    /// rather than per text view.
    /// The language last given to the app-wide checker, shared by Settings
    /// and every editor so none of them holds a stale copy.
    private static var appliedSpellCheckLanguage: String?

    static func applySpellCheckLanguage(_ language: String) {
        guard language != appliedSpellCheckLanguage else { return }
        appliedSpellCheckLanguage = language
        let checker = NSSpellChecker.shared
        // A tag with no installed dictionary falls back to automatic detection.
        checker.automaticallyIdentifiesLanguages = language.isEmpty || !checker.setLanguage(language)
    }
    @Published var inverseSyncHighlight: Bool {
        didSet { store(inverseSyncHighlight, forKey: "pitex.pref.synctex.inverseHighlight") }
    }
    @Published var forwardSyncHighlight: Bool {
        didSet { store(forwardSyncHighlight, forKey: "pitex.pref.synctex.forwardHighlight") }
    }
    @Published var autoSave: Bool {
        didSet { store(autoSave, forKey: "pitex.pref.editor.autoSave") }
    }
    @Published var autoSaveDelay: Int {
        didSet { store(autoSaveDelay, forKey: "pitex.pref.editor.autoSaveDelay") }
    }
    @Published var confirmOverwrite: Bool {
        didSet { store(confirmOverwrite, forKey: "pitex.pref.editor.confirmOverwrite") }
    }
    @Published var chatHistoryLimit: Int {
        didSet { store(chatHistoryLimit, forKey: "ai.chatHistoryLimit") }
    }
    @Published var aiDefaultModel: String {
        didSet { store(aiDefaultModel, forKey: "ai.defaultModel") }
    }
    @Published var aiAttachDefault: Bool {
        didSet { store(aiAttachDefault, forKey: "ai.attachDefault") }
    }
    /// `ai.autocompletion` — the Copilot-style inline ghost-text toggle,
    /// default OFF: it spawns a pi subprocess, so opt-in (same key on
    /// Linux/Windows).
    @Published var aiAutocompletion: Bool {
        didSet { store(aiAutocompletion, forKey: "ai.autocompletion") }
    }
    /// `ai.autocompletionModel` — the pi `--model` pattern for inline
    /// completion; empty uses pi's default model.
    @Published var aiAutocompletionModel: String {
        didSet { store(aiAutocompletionModel, forKey: "ai.autocompletionModel") }
    }
    @Published var aiFontSize: Double {
        didSet { store(aiFontSize, forKey: "ai.fontSize") }
    }
    @Published private(set) var disabledBackends: [String] = []

    func setBackendDisabled(_ id: String, disabled: Bool) {
        let offered = Self.offeredBackends()
        let next = AssistantCatalog.DisabledBackends
            .parse(stored: disabledBackends, offered: offered)
            .toggled(id, disabled: disabled, offered: offered)
        guard next.ids != disabledBackends else { return }
        store(next.ids, forKey: "ai.disabledBackends")
        disabledBackends = next.ids
    }

    private static func offeredBackends() -> [AssistantCatalog.OfferedBackend] {
        ShippedAgentProvider.selectableCases.map {
            AssistantCatalog.OfferedBackend(id: $0.rawValue)
        }
    }

    @Published var agentProvider: String {
        didSet {
            let normalized = Self.agentProviderValue(agentProvider)
            if normalized != agentProvider {
                agentProvider = normalized
                return
            }
            if agentProvider == oldValue {
                return
            }
            store(agentProvider, forKey: "ai.agentProvider")
        }
    }
    static func agentProviderValue(_ stored: String?) -> String {
        // A retired direct "codex" or "grok" has no case and reads as "pi".
        guard let stored, let provider = ShippedAgentProvider(rawValue: stored) else {
            return "pi"
        }
        return provider.rawValue
    }
    @Published var defaultBuildCommand: String {
        didSet { store(defaultBuildCommand, forKey: "project.defaultBuildCommand") }
    }
    @Published var defaultCustomCommand: String {
        didSet { store(defaultCustomCommand, forKey: "project.defaultCustomCommand") }
    }
    /// `pitex.pref.update.autoInstall` — check GitHub Releases on launch and
    /// install a newer build without asking (same key on Linux/Windows).
    @Published var autoInstallUpdates: Bool {
        didSet { store(autoInstallUpdates, forKey: "pitex.pref.update.autoInstall") }
    }
    /// Render the Markdown preview on every edit — off keeps the last render.
    @Published var markdownLivePreview: Bool {
        didSet { store(markdownLivePreview, forKey: "pitex.pref.markdown.livePreview") }
    }
    /// Keep the editor and the Markdown preview scrolled to the same place.
    @Published var markdownSyncScroll: Bool {
        didSet { store(markdownSyncScroll, forKey: "pitex.pref.markdown.syncScroll") }
    }
    /// `system` | `light` | `dark` — unknown values resolve to `system`.
    @Published var markdownTheme: String {
        didSet { store(markdownTheme, forKey: "pitex.pref.markdown.theme") }
    }
    /// Preview root font size, clamped 10…28.
    @Published var markdownFontSize: Double {
        didSet { store(markdownFontSize, forKey: "pitex.pref.markdown.fontSize") }
    }
    /// `pitex.pref.equationPreview.*` — Overleaf-style equation hover/caret
    /// preview (same key names on Linux/Windows).
    @Published var equationPreviewEnabled: Bool {
        didSet { store(equationPreviewEnabled, forKey: "pitex.pref.equationPreview.enabled") }
    }
    @Published var equationPreviewWhileTyping: Bool {
        didSet { store(equationPreviewWhileTyping, forKey: "pitex.pref.equationPreview.whileTyping") }
    }
    /// `above` | `below` — unknown values resolve to `above`.
    @Published var equationPreviewPlacement: String {
        didSet {
            let normalized = Self.equationPreviewPlacementValue(equationPreviewPlacement)
            if normalized != equationPreviewPlacement { equationPreviewPlacement = normalized }
            store(equationPreviewPlacement, forKey: "pitex.pref.equationPreview.placement")
        }
    }
    /// `fast` | `fastWithTeXFallback` — unknown values resolve to `fast`.
    @Published var equationPreviewRenderer: String {
        didSet {
            let normalized = Self.equationPreviewRendererValue(equationPreviewRenderer)
            if normalized != equationPreviewRenderer { equationPreviewRenderer = normalized }
            store(equationPreviewRenderer, forKey: "pitex.pref.equationPreview.renderer")
        }
    }
    /// Debounce before the popover opens; values snap to 0/80/150 ms.
    @Published var equationPreviewDelayMilliseconds: Int {
        didSet {
            let snapped = Self.equationPreviewDelayValue(equationPreviewDelayMilliseconds)
            if snapped != equationPreviewDelayMilliseconds { equationPreviewDelayMilliseconds = snapped }
            store(equationPreviewDelayMilliseconds,
                                      forKey: "pitex.pref.equationPreview.delay")
        }
    }
    /// `pitex.pref.referenceHover.enabled` — previews of `\cite`, `\ref`,
    /// `\input` and `\includegraphics` targets on hover.
    @Published var referenceHoverEnabled: Bool {
        didSet { store(referenceHoverEnabled, forKey: "pitex.pref.referenceHover.enabled") }
    }
    /// Devices for "Open via SSH" (Settings → SSH).
    @Published var sshConnections: [SSHConnection] {
        didSet {
            if let data = try? JSONEncoder().encode(sshConnections) {
                store(data, forKey: "pitex.pref.ssh.connections")
            }
        }
    }
    /// The device "Open via SSH" preselects.
    @Published var lastSSHConnectionID: UUID? {
        didSet { store(lastSSHConnectionID?.uuidString, forKey: "pitex.pref.ssh.lastConnection") }
    }
    /// Settings → Keyboard Shortcuts; the menus read it live.
    @Published var keymap: Keymap {
        didSet { store(keymap.overrides, forKey: Keymap.preferenceKey) }
    }
    private static let settingsKey = "dev.pitex.settings"

    init() {
        settings = .safeDefaults
        customShellExecutable = "/bin/zsh"
        switchToPDFOnBuild = true
        previewInSeparateWindow = false
        invertPDF = false
        jumpToCursorAfterBuild = true
        liveCompileEnabled = false
        liveCompileDelayMilliseconds = 700
        liveCompileFollowCursor = false
        livePreviewBackend = "embedded"
        restoreSession = false
        codeFolding = true
        vimMode = false
        minimap = true
        languageToolEnabled = false
        languageToolURL = LanguageTool.defaultServerURL
        spellCheck = true
        spellCheckLanguage = ""
        snippets = SnippetLibrary.defaultText
        inverseSyncHighlight = false
        forwardSyncHighlight = false
        autoSave = false
        autoSaveDelay = 5
        confirmOverwrite = true
        chatHistoryLimit = 50
        aiDefaultModel = ""
        aiAttachDefault = true
        aiAutocompletion = false
        aiAutocompletionModel = ""
        aiFontSize = 13
        agentProvider = "pi"
        defaultBuildCommand = "xelatex -interaction=nonstopmode -synctex=1 {file}"
        defaultCustomCommand = ""
        autoInstallUpdates = false
        markdownLivePreview = true
        markdownSyncScroll = true
        markdownTheme = "system"
        markdownFontSize = 16
        equationPreviewEnabled = true
        equationPreviewWhileTyping = true
        equationPreviewPlacement = "above"
        equationPreviewRenderer = "fast"
        equationPreviewDelayMilliseconds = 80
        referenceHoverEnabled = true
        sshConnections = []
        lastSSHConnectionID = nil
        keymap = Keymap()
        reload()
    }

    /// Re-read every key from UserDefaults — used after a settings import
    /// wrote new values behind the store's back.
    func reload() {
        reloading = true
        defer { reloading = false }
        if let data = UserDefaults.standard.data(forKey: Self.settingsKey) {
            do {
                let decoded = try JSONDecoder().decode(PersistedSettings.self, from: data)
                storedSettingsUnreadable = false
                settingsError = nil
                settings = decoded
            } catch {
                storedSettingsUnreadable = true
                settingsError = String(localized: "settings.error.unreadable")
            }
        }
        let defaults = UserDefaults.standard
        customShellExecutable = defaults.string(forKey: "customShellExecutable") ?? "/bin/zsh"
        switchToPDFOnBuild = defaults.object(forKey: "pitex.pref.build.switchToPDFOnBuild") as? Bool ?? true
        previewInSeparateWindow = defaults.bool(forKey: "pitex.pref.preview.separateWindow")
        invertPDF = defaults.bool(forKey: "pitex.pref.preview.invertPDF")
        jumpToCursorAfterBuild = defaults.object(forKey: "pitex.pref.build.jumpToCursorAfterBuild") as? Bool ?? true
        liveCompileEnabled = defaults.bool(forKey: "pitex.pref.build.liveCompileEnabled")
        let liveDelay = defaults.object(forKey: "pitex.pref.build.liveCompileDelayMilliseconds") as? Int ?? 700
        liveCompileDelayMilliseconds = min(max(liveDelay, Self.liveCompileDelayRange.lowerBound),
                                           Self.liveCompileDelayRange.upperBound)
        liveCompileFollowCursor = defaults.bool(forKey: "pitex.pref.build.liveCompileFollowCursor")
        livePreviewBackend = Self.livePreviewBackendValue(defaults.string(forKey: "pitex.pref.build.livePreviewBackend"))
        restoreSession = defaults.object(forKey: "pitex.pref.editor.restoreSession") as? Bool ?? false
        codeFolding = defaults.object(forKey: "pitex.pref.editor.codeFolding") as? Bool ?? true
        vimMode = defaults.object(forKey: "pitex.pref.editor.vimMode") as? Bool ?? false
        minimap = defaults.object(forKey: "pitex.pref.editor.minimap") as? Bool ?? true
        languageToolEnabled = defaults.bool(forKey: LanguageTool.enabledKey)
        languageToolURL = defaults.string(forKey: LanguageTool.serverURLKey) ?? LanguageTool.defaultServerURL
        spellCheck = defaults.object(forKey: "pitex.pref.editor.spellCheck") as? Bool ?? true
        spellCheckLanguage = defaults.string(forKey: "pitex.pref.editor.spellCheckLanguage") ?? ""
        snippets = defaults.string(forKey: SnippetLibrary.preferenceKey) ?? SnippetLibrary.defaultText
        Self.applySpellCheckLanguage(spellCheckLanguage)
        inverseSyncHighlight = defaults.bool(forKey: "pitex.pref.synctex.inverseHighlight")
        forwardSyncHighlight = defaults.bool(forKey: "pitex.pref.synctex.forwardHighlight")
        autoSave = defaults.object(forKey: "pitex.pref.editor.autoSave") as? Bool ?? false
        autoSaveDelay = defaults.object(forKey: "pitex.pref.editor.autoSaveDelay") as? Int ?? 5
        confirmOverwrite = defaults.object(forKey: "pitex.pref.editor.confirmOverwrite") as? Bool ?? true
        chatHistoryLimit = defaults.object(forKey: "ai.chatHistoryLimit") as? Int ?? 50
        aiDefaultModel = defaults.string(forKey: "ai.defaultModel") ?? ""
        aiAttachDefault = defaults.object(forKey: "ai.attachDefault") as? Bool ?? true
        aiAutocompletion = defaults.object(forKey: "ai.autocompletion") as? Bool ?? false
        aiAutocompletionModel = defaults.string(forKey: "ai.autocompletionModel") ?? ""
        aiFontSize = min(max(defaults.object(forKey: "ai.fontSize") as? Double ?? 13, 10), 24)
        agentProvider = Self.agentProviderValue(defaults.string(forKey: "ai.agentProvider"))
        let storedDisabled = defaults.object(forKey: "ai.disabledBackends") == nil
            ? nil
            : defaults.stringArray(forKey: "ai.disabledBackends")
        disabledBackends = AssistantCatalog.DisabledBackends
            .parse(stored: storedDisabled, offered: Self.offeredBackends())
            .ids
        defaultBuildCommand = defaults.string(forKey: "project.defaultBuildCommand") ?? "xelatex -interaction=nonstopmode -synctex=1 {file}"
        defaultCustomCommand = defaults.string(forKey: "project.defaultCustomCommand") ?? ""
        autoInstallUpdates = defaults.bool(forKey: "pitex.pref.update.autoInstall")
        markdownLivePreview = defaults.object(forKey: "pitex.pref.markdown.livePreview") as? Bool ?? true
        markdownSyncScroll = defaults.object(forKey: "pitex.pref.markdown.syncScroll") as? Bool ?? true
        markdownTheme = Self.markdownThemeValue(defaults.string(forKey: "pitex.pref.markdown.theme"))
        markdownFontSize = min(max(defaults.object(forKey: "pitex.pref.markdown.fontSize") as? Double ?? 16, 10), 28)
        equationPreviewEnabled = defaults.object(forKey: "pitex.pref.equationPreview.enabled") as? Bool ?? true
        equationPreviewWhileTyping = defaults.object(forKey: "pitex.pref.equationPreview.whileTyping") as? Bool ?? true
        equationPreviewPlacement = Self.equationPreviewPlacementValue(defaults.string(forKey: "pitex.pref.equationPreview.placement"))
        equationPreviewRenderer = Self.equationPreviewRendererValue(defaults.string(forKey: "pitex.pref.equationPreview.renderer"))
        equationPreviewDelayMilliseconds = Self.equationPreviewDelayValue(defaults.object(forKey: "pitex.pref.equationPreview.delay") as? Int)
        referenceHoverEnabled = defaults.object(forKey: "pitex.pref.referenceHover.enabled") as? Bool ?? true
        let sshData: Data? = if let data = defaults.data(forKey: SettingsBackupCodec.sshConnectionsKey) {
            data
        } else if let array = defaults.array(forKey: SettingsBackupCodec.sshConnectionsKey),
                  JSONSerialization.isValidJSONObject(array) {
            try? JSONSerialization.data(withJSONObject: array)
        } else {
            nil
        }
        sshConnections = sshData
            .flatMap { try? JSONDecoder().decode([SSHConnection].self, from: $0) } ?? []
        lastSSHConnectionID = defaults.string(forKey: "pitex.pref.ssh.lastConnection").flatMap(UUID.init(uuidString:))
        keymap = Keymap(overrides: defaults.dictionary(forKey: Keymap.preferenceKey)?.compactMapValues { $0 as? String } ?? [:])
    }

    /// Missing or unknown `pitex.pref.markdown.theme` resolves to `system`.
    static func markdownThemeValue(_ stored: String?) -> String {
        switch stored {
        case "light", "dark": stored!
        default: "system"
        }
    }

    /// Missing or unknown placement resolves to `above`.
    static func equationPreviewPlacementValue(_ stored: String?) -> String {
        stored == "below" ? "below" : "above"
    }

    /// Missing or unknown renderer resolves to `fast`.
    static func equationPreviewRendererValue(_ stored: String?) -> String {
        stored == "fastWithTeXFallback" ? "fastWithTeXFallback" : "fast"
    }

    /// Only the persisted presets 0/80/150 survive; anything else (absurd or
    /// non-preset) falls back to 80 — mirrors the engine's allowedDelays.
    static func equationPreviewDelayValue(_ stored: Int?) -> Int {
        guard let stored, [0, 80, 150].contains(stored) else { return 80 }
        return stored
    }

    /// Missing or unknown `pitex.pref.build.livePreviewBackend` resolves to
    /// `embedded`; a persisted `compiler` choice is kept.
    static func livePreviewBackendValue(_ stored: String?) -> String {
        stored == "compiler" ? "compiler" : "embedded"
    }

    func update(_ transform: (PersistedSettings) throws -> PersistedSettings) rethrows {
        settings = try transform(settings)
    }

    /// A rejected value keeps the previous settings and shows settingsError.
    func updateBuild(_ transform: (PersistedSettings) throws -> BuildPreferences) {
        let current = settings
        do {
            settings = PersistedSettings(
                editor: current.editor,
                build: try transform(current),
                pdf: current.pdf,
                diagnosticsConsent: current.diagnosticsConsent,
                project: current.project
            )
            if !storedSettingsUnreadable { settingsError = nil }
        } catch {
            settingsError = String(localized: "settings.error.not_saved")
        }
    }

    /// A rejected value keeps the previous settings and shows settingsError.
    func updateEditor(_ transform: (PersistedSettings) throws -> EditorPreferences) {
        let current = settings
        do {
            settings = PersistedSettings(
                editor: try transform(current),
                build: current.build,
                pdf: current.pdf,
                diagnosticsConsent: current.diagnosticsConsent,
                project: current.project
            )
            if !storedSettingsUnreadable { settingsError = nil }
        } catch {
            settingsError = String(localized: "settings.error.not_saved")
        }
    }

    /// True while `reload` assigns what it read: nothing is written back, so
    /// a launch stores no default the user never set.
    private var reloading = false

    /// Writes one preference unless `reload` is assigning it; nil removes it.
    private func store(_ value: Any?, forKey key: String) {
        guard !reloading else { return }
        if let value { UserDefaults.standard.set(value, forKey: key) } else { UserDefaults.standard.removeObject(forKey: key) }
    }

    private func persist() {
        guard !storedSettingsUnreadable, !reloading else { return }
        if let data = try? JSONEncoder().encode(settings) {
            UserDefaults.standard.set(data, forKey: Self.settingsKey)
        }
    }
}

/// Command presets matching the reference editor's Compile preferences —
/// each writes into the build-command field as a runnable shell line.
/// A computed property keeps the non-Sendable LocalizedStringKey out of
/// shared global state (Swift 6 concurrency).
private var buildCommandPresets: [(label: LocalizedStringKey, command: String)] {
    [
        ("preset.pdflatex", "pdflatex -interaction=nonstopmode -synctex=1 {file}"),
        ("preset.xelatex", "xelatex -interaction=nonstopmode -synctex=1 {file}"),
        ("preset.lualatex", "lualatex -interaction=nonstopmode -synctex=1 {file}"),
        ("preset.latexmk", "latexmk -pdf -interaction=nonstopmode -synctex=1 {file}"),
        ("preset.tectonic", "tectonic --synctex {file}"),
    ]
}

/// The four settings panes, mirroring the reference editor's capsule tab
/// strip (icon + label segments in one rounded capsule, centred with
/// comfortable spacing above the content).
private enum SettingsTab: String, CaseIterable, Identifiable {
    case compile
    case markdown
    case editor
    case shortcuts
    case appearance
    case ai
    case ssh
    case general

    var id: Self { self }

    var titleKey: LocalizedStringKey {
        switch self {
        case .compile: "settings.tab.compile"
        case .markdown: "settings.tab.markdown"
        case .editor: "settings.tab.editor"
        case .shortcuts: "settings.tab.shortcuts"
        case .appearance: "settings.tab.appearance"
        case .ai: "settings.tab.ai"
        case .ssh: "settings.tab.ssh"
        case .general: "settings.tab.general"
        }
    }

    var systemImage: String {
        switch self {
        case .compile: "hammer"
        case .markdown: "doc.richtext"
        case .editor: "textformat"
        case .shortcuts: "keyboard"
        case .appearance: "paintpalette"
        case .ai: "wand.and.stars"
        case .ssh: "network"
        case .general: "gearshape"
        }
    }
}

struct SettingsView: View {
    @ObservedObject var store: SettingsStore
    @ObservedObject var workspace: WorkspaceModel
    @Environment(\.dismiss) private var dismiss
    @StateObject private var appearance = AppearanceSettings.shared
    @ObservedObject private var updates = UpdateChecker.shared
    @State private var selectedTab: SettingsTab = .compile
    @State private var piInstallInFlight = false
    @State private var piInstallMessage: String?
    @State private var piInstallIsError = false
    @State private var piSettingsError: String?
    @State private var skills: [PiSkill] = []
    @State private var skillSource = ""
    @State private var skillInstallInFlight = false
    @State private var skillMessage: String?
    @State private var skillIsError = false
    @State private var settingsTransferMessage: String?
    @State private var settingsTransferIsError = false

    var body: some View {
        VStack(spacing: 0) {
            capsuleTabBar
                .padding(.top, 18)
                .padding(.bottom, 10)

            Group {
                switch selectedTab {
                case .compile: compileTab
                case .markdown: markdownTab
                case .editor: editorTab
                case .shortcuts: ShortcutsSettingsPane(store: store)
                case .appearance: appearanceTab
                case .ai: aiTab
                case .ssh: SSHSettingsPane(store: store)
                case .general: generalTab
                }
            }

            Divider()
            HStack {
                Spacer()
                Button("settings.done") { dismiss() }
                    .keyboardShortcut(.defaultAction)
            }
            .padding(12)
        }
        // Wide enough for all eight tabs on one line in every locale
        // (Russian and Vietnamese titles are the longest).
        .frame(minWidth: 1020, minHeight: 560)
    }

    /// Segmented capsule strip matching the reference settings window.
    private var capsuleTabBar: some View {
        HStack(spacing: 2) {
            ForEach(SettingsTab.allCases) { tab in
                Button {
                    selectedTab = tab
                } label: {
                    Label(tab.titleKey, systemImage: tab.systemImage)
                        .font(.callout)
                        .padding(.horizontal, 12)
                        .padding(.vertical, 6)
                        .frame(minWidth: 76)
                        .background(
                            selectedTab == tab
                                ? AnyShapeStyle(.selection)
                                : AnyShapeStyle(.clear),
                            in: Capsule()
                        )
                        .contentShape(Capsule())
                }
                .buttonStyle(.plain)
                .accessibilityIdentifier("pitex.settings.tab.\(tab.rawValue)")
            }
        }
        .padding(3)
        .background(.quaternary, in: Capsule())
        // Never squeeze titles onto two lines — the sheet widens instead.
        .fixedSize()
        .frame(maxWidth: .infinity)
    }

    // MARK: - Compile

    private var compileTab: some View {
        Form {
            if let settingsError = store.settingsError {
                Section {
                    Text(verbatim: settingsError)
                        .font(.caption)
                        .foregroundStyle(Color.red)
                        .textSelection(.enabled)
                }
            }
            Section("settings.compile.presets") {
                HStack(spacing: 8) {
                    ForEach(buildCommandPresets, id: \.command) { preset in
                        Button(preset.label) { applyPreset(preset.command) }
                    }
                }
            }
            Section("settings.compile.commands") {
                LabeledContent("settings.compile.build_command") {
                    TextField("xelatex -interaction=nonstopmode -synctex=1 {file}", text: buildCommandTextBinding)
                        .textFieldStyle(.roundedBorder)
                }
                LabeledContent("settings.compile.custom_command") {
                    TextField("make", text: customCommandTextBinding)
                        .textFieldStyle(.roundedBorder)
                }
                Text("settings.compile.commands_note")
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
            Section("settings.compile.behavior") {
                Toggle("settings.compile.switch_pdf", isOn: $store.switchToPDFOnBuild)
                Toggle("settings.compile.preview_window", isOn: $store.previewInSeparateWindow)
                Picker("settings.pdf.page_layout", selection: layoutBinding) {
                    Text("settings.pdf.layout.single_page").tag(PDFPageLayout.singlePage)
                    Text("settings.pdf.layout.continuous").tag(PDFPageLayout.continuous)
                    Text("settings.pdf.layout.two_up").tag(PDFPageLayout.twoUp)
                }
                .accessibilityIdentifier("pitex.settings.pdf.pageLayout")
                Toggle("settings.compile.jump_cursor", isOn: $store.jumpToCursorAfterBuild)
                Toggle("settings.compile.stop_error", isOn: stopOnErrorBinding)
            }
            Section("settings.compile.live") {
                Toggle("settings.compile.live_auto", isOn: $store.liveCompileEnabled)
                LabeledContent("settings.compile.live_delay") {
                    TextField("700", value: $store.liveCompileDelayMilliseconds, format: .number)
                        .textFieldStyle(.roundedBorder)
                        .frame(width: 90)
                        .disabled(!store.liveCompileEnabled)
                }
                Text("settings.compile.live_delay_note")
                    .font(.caption)
                    .foregroundStyle(.secondary)
                Toggle("settings.compile.live_follow", isOn: $store.liveCompileFollowCursor)
                    .disabled(!store.liveCompileEnabled)
                LabeledContent("settings.compile.live_backend") {
                    Picker("", selection: $store.livePreviewBackend) {
                        Text("settings.compile.live_backend.embedded").tag("embedded")
                        Text("settings.compile.live_backend.compiler").tag("compiler")
                    }
                    .labelsHidden()
                    .accessibilityIdentifier("settings.compile.live_backend")
                    .fixedSize()
                }
                Text("settings.compile.live_backend.note")
                    .font(.caption)
                    .foregroundStyle(.secondary)
                // The auto-save warning only applies to the compiler path;
                // the embedded engine typesets in-memory buffers.
                Text(store.livePreviewBackend == "embedded"
                     ? LocalizedStringKey("settings.compile.live_auto_note_embedded")
                     : workspace.remote != nil
                     ? LocalizedStringKey("settings.compile.live_auto_note_remote_compiler")
                     : LocalizedStringKey("settings.compile.live_auto_note"))
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
            Section("settings.compile.shell") {
                LabeledContent("settings.compile.shell_path") {
                    DraftField(title: "/bin/zsh", value: $store.customShellExecutable)
                        .textFieldStyle(.roundedBorder)
                }
                Toggle("settings.compile.shell_ack", isOn: shellAckBinding)
                TextField("settings.compile.fallback_command", text: customCommandBinding)
                    .textFieldStyle(.roundedBorder)
                    .help("settings.compile.fallback_help")
            }
            Section {
                Button("settings.compile.make_default_editor") {
                    DefaultEditorRegistration.registerAsDefault()
                }
                Text("settings.compile.make_default_note")
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
        }
        .formStyle(.grouped)
        .padding(8)
    }

    // MARK: - Markdown

    /// Live preview, Sync scrolling, Preview theme, Preview font size —
    /// the same four rows and order as the Linux Markdown page.
    private var markdownTab: some View {
        Form {
            Section {
                Toggle("settings.markdown.live_preview", isOn: $store.markdownLivePreview)
                Text("settings.markdown.live_preview_note")
                    .font(.caption)
                    .foregroundStyle(.secondary)
                Toggle("settings.markdown.sync_scroll", isOn: $store.markdownSyncScroll)
                Text("settings.markdown.sync_scroll_note")
                    .font(.caption)
                    .foregroundStyle(.secondary)
                LabeledContent("settings.markdown.theme") {
                    Picker("", selection: $store.markdownTheme) {
                        Text("settings.markdown.theme.system").tag("system")
                        Text("settings.markdown.theme.light").tag("light")
                        Text("settings.markdown.theme.dark").tag("dark")
                    }
                    .labelsHidden()
                    .fixedSize()
                }
                Stepper(
                    "\(String(localized: "settings.markdown.font_size")): \(Int(store.markdownFontSize))",
                    value: $store.markdownFontSize,
                    in: 10...28
                )
            }
            Section {
                Button("settings.markdown.make_default_editor") {
                    DefaultEditorRegistration.registerAsDefault(markdown: true)
                }
                Text("settings.markdown.make_default_note")
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
        }
        .formStyle(.grouped)
        .padding(8)
    }

    // MARK: - Editor

    private var editorTab: some View {
        Form {
            if let settingsError = store.settingsError {
                Section {
                    Text(verbatim: settingsError)
                        .font(.caption)
                        .foregroundStyle(Color.red)
                        .textSelection(.enabled)
                }
            }
            Section("settings.editor.autosave") {
                Toggle("settings.editor.autosave", isOn: $store.autoSave)
                    .disabled(workspace.remote != nil)
                Text("remote.autosave.unsupported")
                    .font(.caption)
                    .foregroundStyle(.secondary)
                LabeledContent("settings.editor.autosave_delay") {
                    Picker("", selection: $store.autoSaveDelay) {
                        Text("settings.editor.delay_2").tag(2)
                        Text("settings.editor.delay_5").tag(5)
                        Text("settings.editor.delay_10").tag(10)
                    }
                    .labelsHidden()
                    .fixedSize()
                    .disabled(!store.autoSave || workspace.remote != nil)
                }
            }
            Section("settings.editor.editing") {
                Toggle("settings.editor.confirm_overwrite", isOn: $store.confirmOverwrite)
                Toggle("settings.editor.autocomplete", isOn: completesDelimitersBinding)
                Toggle("settings.editor.folding", isOn: $store.codeFolding)
                Toggle("settings.editor.vim_mode", isOn: $store.vimMode)
                    .help("settings.editor.vim_mode_d")
                Toggle("settings.editor.spellcheck", isOn: $store.spellCheck)
                Picker("settings.editor.spellcheck_language", selection: $store.spellCheckLanguage) {
                    Text("settings.editor.spellcheck_automatic").tag("")
                    ForEach(spellCheckLanguages, id: \.self) { code in
                        Text(Locale.current.localizedString(forIdentifier: code) ?? code).tag(code)
                    }
                }
                .disabled(!store.spellCheck)
                Toggle("settings.editor.minimap", isOn: $store.minimap)
                Toggle("settings.editor.languagetool", isOn: $store.languageToolEnabled)
                    .accessibilityIdentifier("pitex.settings.languageTool.enabled")
                DraftField(title: "settings.editor.languagetool_url", value: $store.languageToolURL)
                    .disabled(!store.languageToolEnabled)
                    .accessibilityIdentifier("pitex.settings.languageTool.url")
                Text("settings.editor.languagetool_hint")
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
            Section("settings.editor.snippets") {
                DraftField(value: $store.snippets, multiline: true)
                    .font(.system(.body, design: .monospaced))
                    .frame(minHeight: 180)
                    .accessibilityIdentifier("pitex.settings.snippets")
                Text("settings.editor.snippets_hint")
                    .font(.caption)
                    .foregroundStyle(.secondary)
                ForEach(Array(SnippetLibrary.parse(store.snippets).errors.enumerated()), id: \.offset) { _, error in
                    Text(Self.snippetErrorText(error))
                        .font(.caption)
                        .foregroundStyle(.red)
                }
            }
            Section("settings.editor.session") {
                Stepper(
                    String(format: String(localized: "settings.editor.tab_width"), store.settings.editor.tabWidth),
                    value: tabWidthBinding,
                    in: 1...16
                )
                Toggle("settings.editor.wrap", isOn: wrapBinding)
                Toggle("settings.editor.insert_spaces", isOn: insertsSpacesBinding)
            }
            Section("settings.editor.equation_preview.title") {
                Toggle("settings.editor.equation_preview.enabled", isOn: $store.equationPreviewEnabled)
                    .accessibilityIdentifier("pitex.settings.equationPreview.enabled")
                Toggle("settings.editor.equation_preview.while_typing", isOn: $store.equationPreviewWhileTyping)
                    .accessibilityIdentifier("pitex.settings.equationPreview.whileTyping")
                    .disabled(!store.equationPreviewEnabled)
                LabeledContent("settings.editor.equation_preview.placement") {
                    Picker("", selection: $store.equationPreviewPlacement) {
                        Text("settings.editor.equation_preview.placement.above").tag("above")
                        Text("settings.editor.equation_preview.placement.below").tag("below")
                    }
                    .labelsHidden()
                    .fixedSize()
                }
                .disabled(!store.equationPreviewEnabled)
                LabeledContent("settings.editor.equation_preview.renderer") {
                    Picker("", selection: $store.equationPreviewRenderer) {
                        Text("settings.editor.equation_preview.renderer.fast").tag("fast")
                        Text("settings.editor.equation_preview.renderer.fast_tex").tag("fastWithTeXFallback")
                    }
                    .labelsHidden()
                    .fixedSize()
                }
                .disabled(!store.equationPreviewEnabled)
                LabeledContent("settings.editor.equation_preview.delay") {
                    Picker("", selection: $store.equationPreviewDelayMilliseconds) {
                        Text("settings.editor.equation_preview.delay.instant").tag(0)
                        Text("settings.editor.equation_preview.delay.80").tag(80)
                        Text("settings.editor.equation_preview.delay.150").tag(150)
                    }
                    .labelsHidden()
                    .fixedSize()
                }
                .disabled(!store.equationPreviewEnabled)
                Text("settings.editor.equation_preview.footnote")
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
            Section {
                Toggle("settings.reference_hover", isOn: $store.referenceHoverEnabled)
                    .accessibilityIdentifier("pitex.settings.referenceHover")
            }
            Section("SyncTeX") {
                Toggle("settings.synctex.inverse_highlight", isOn: $store.inverseSyncHighlight)
                    .accessibilityIdentifier("pitex.settings.synctex.inverseHighlight")
                Toggle("settings.synctex.forward_highlight", isOn: $store.forwardSyncHighlight)
                    .accessibilityIdentifier("pitex.settings.synctex.forwardHighlight")
                Text("settings.synctex.highlight_note")
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
        }
        .formStyle(.grouped)
        .padding(8)
    }

    // MARK: - Appearance

    private var appearanceTab: some View {
        Form {
            Section("settings.appearance.theme") {
                LabeledContent("settings.appearance.theme") {
                    Picker("", selection: presetBinding) {
                        ForEach(AppearanceThemePreset.allCases) { preset in
                            Text(preset.title).tag(Optional(preset))
                        }
                    }
                    .labelsHidden()
                    .fixedSize()
                }
                LabeledContent("settings.appearance.language") {
                    Picker("", selection: $appearance.language) {
                        Text("settings.appearance.language_system").tag(AppearanceSettings.AppLanguage.system)
                        Text(verbatim: "English").tag(AppearanceSettings.AppLanguage.en)
                        Text(verbatim: "한국어").tag(AppearanceSettings.AppLanguage.ko)
                        Text(verbatim: "日本語").tag(AppearanceSettings.AppLanguage.ja)
                        Text(verbatim: "Tiếng Việt").tag(AppearanceSettings.AppLanguage.vi)
                        Text(verbatim: "Русский").tag(AppearanceSettings.AppLanguage.ru)
                        Text(verbatim: "简体中文").tag(AppearanceSettings.AppLanguage.zhHans)
                        Text(verbatim: "Español").tag(AppearanceSettings.AppLanguage.es)
                    }
                    .labelsHidden()
                    .fixedSize()
                }
                if appearance.languageRestartPending {
                    Text("settings.appearance.language_restart")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }
            }
            Section("settings.appearance.font") {
                LabeledContent("settings.appearance.family") {
                    FontFamilyPicker(selection: $appearance.fontFamily)
                }
                LabeledContent("settings.appearance.size") {
                    HStack {
                        Slider(value: $appearance.fontSize, in: 9...24, step: 1)
                        Text("\(Int(appearance.fontSize)) pt")
                            .monospacedDigit()
                            .frame(width: 44, alignment: .trailing)
                    }
                }
                Toggle("settings.appearance.terminal_font_custom", isOn: terminalFontCustomBinding)
                LabeledContent("settings.appearance.terminal_font_family") {
                    FontFamilyPicker(selection: $appearance.terminalFontFamily)
                }
                .disabled(appearance.terminalFontFamily.isEmpty)
                LabeledContent("settings.appearance.terminal_font") {
                    HStack {
                        Slider(value: $appearance.terminalFontSize, in: 9...24, step: 1)
                        Text("\(Int(appearance.terminalFontSize)) pt")
                            .monospacedDigit()
                            .frame(width: 44, alignment: .trailing)
                    }
                }
                .disabled(appearance.terminalFontFamily.isEmpty)
                SyntaxPreview()
            }
            Section("settings.appearance.colors") {
                ForEach(AppearanceColorRole.allCases) { role in
                    LabeledContent(role.titleKey) {
                        HStack {
                            Text(role.detailKey)
                                .font(.caption)
                                .foregroundStyle(.secondary)
                            Spacer()
                            ColorWellButton(
                                color: appearance.color(for: role),
                                onChange: { appearance.setColor($0, for: role) }
                            )
                        }
                    }
                }
            }
        }
        .formStyle(.grouped)
        .padding(8)
    }

    // MARK: - AI

    private var agentBackendNote: LocalizedStringKey {
        if store.agentProvider == ShippedAgentProvider.appleFM.rawValue, appleFMMenuReason == nil {
            return "settings.ai.backend_apple_fm_note"
        }
        return "settings.ai.backend_note"
    }

    private var appleFMMenuReason: String? {
        if case .unavailable(let reason) = AppleFMRuntime.availability() {
            return reason.message
        }
        return nil
    }

    /// Provider authentication uses pi's own terminal flows; configuration
    /// shortcuts open the app-local settings.json and models.json files.
    private var aiTab: some View {
        Form {
            Section("settings.ai.agent") {
                Text("settings.ai.backend")
                    .accessibilityIdentifier("pitex.settings.ai.backend")
                ForEach(ShippedAgentProvider.selectableCases, id: \.rawValue) { provider in
                    Toggle(provider.label, isOn: Binding(
                        get: { !store.disabledBackends.contains(provider.rawValue) },
                        set: { on in store.setBackendDisabled(provider.rawValue, disabled: !on) }
                    ))
                }
                Text(agentBackendNote)
                    .font(.caption)
                    .foregroundStyle(.secondary)
                if let reason = appleFMMenuReason {
                    Text(reason)
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }
                LabeledContent("settings.ai.location") {
                    Text(PiPaths.runtimeDirectory.path)
                        .font(.caption)
                        .foregroundStyle(.secondary)
                        .textSelection(.enabled)
                        .lineLimit(1)
                        .truncationMode(.middle)
                }
                Toggle("settings.ai.attach_default", isOn: $store.aiAttachDefault)
                Toggle("settings.ai.autocompletion", isOn: aiAutocompletionBinding)
                TextField(
                    "settings.ai.autocompletion_model",
                    text: $store.aiAutocompletionModel,
                    prompt: Text("settings.ai.autocompletion_model_placeholder"))
                    .accessibilityIdentifier("pitex.settings.ai.autocompletionModel")
                LabeledContent("settings.ai.font_size") {
                    HStack {
                        Slider(value: $store.aiFontSize, in: 10...24, step: 1)
                            .frame(maxWidth: 180)
                            .accessibilityLabel("settings.ai.font_size")
                            .accessibilityIdentifier("pitex.settings.ai.fontSize")
                        Text("\(Int(store.aiFontSize)) pt")
                            .monospacedDigit()
                            .frame(width: 45, alignment: .trailing)
                    }
                }
                Text("settings.ai.font_preview")
                    .font(.system(size: store.aiFontSize))
                    .foregroundStyle(.secondary)
                HStack {
                    Button("settings.ai.setup_providers") {
                        performAgentSettingsAction { try await PiRuntimeInstaller.openAuthenticationInTerminal() }
                    }
                    .disabled(!PiExecutableLocator.appLocalRuntimeInstalled)
                    Button("settings.ai.logout") {
                        performAgentSettingsAction { try await PiRuntimeInstaller.openAuthenticationInTerminal(logout: true) }
                    }
                    .disabled(!PiExecutableLocator.appLocalRuntimeInstalled)
                    .accessibilityIdentifier("pitex.settings.ai.logout")
                    Button("settings.ai.custom_provider") {
                        performAgentSettingsAction { try PiPaths.openConfiguration(customProvider: true) }
                    }
                    .accessibilityIdentifier("pitex.settings.ai.customProvider")
                    Button("settings.ai.update_agent") {
                        installPiRuntime(latest: true)
                    }
                    .disabled(piInstallInFlight || skillInstallInFlight)
                    .accessibilityIdentifier("pitex.settings.ai.updateAgent")
                }
                Button("settings.ai.open_config") {
                    performAgentSettingsAction { try PiPaths.openConfiguration() }
                }
                if let piSettingsError {
                    Text(piSettingsError)
                        .font(.caption)
                        .foregroundStyle(.red)
                        .textSelection(.enabled)
                }
            }
            Section {
                HStack(spacing: 8) {
                    Button(PiExecutableLocator.appLocalRuntimeInstalled
                           ? "settings.ai.reinstall_runtime"
                           : "settings.ai.install_runtime") {
                        installPiRuntime()
                    }
                    .disabled(piInstallInFlight || skillInstallInFlight)
                    if piInstallInFlight {
                        ProgressView()
                            .controlSize(.small)
                    }
                }
                if let piInstallMessage {
                    Text(piInstallMessage)
                        .font(.caption)
                        .foregroundStyle(piInstallIsError ? .red : .secondary)
                        .textSelection(.enabled)
                }
                Text("settings.ai.runtime_note")
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
            skillsSection
        }
        .formStyle(.grouped)
        .padding(8)
        .onAppear { refreshSkills() }
    }

    /// Skills pi discovers under `<agent dir>/skills/<name>/SKILL.md`.
    /// Bundled skills are mirrored from the app bundle on every install and
    /// cannot be removed here; anything else was installed by `pi install`
    /// and gets a remove button plus the install row below.
    private var skillsSection: some View {
        Section("settings.ai.skills") {
            if skills.isEmpty {
                Text("settings.ai.no_skills")
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
            ForEach(skills) { skill in
                HStack {
                    VStack(alignment: .leading, spacing: 2) {
                        Text(verbatim: skill.name)
                        if !skill.subtitle.isEmpty {
                            Text(verbatim: skill.subtitle)
                                .font(.caption)
                                .foregroundStyle(.secondary)
                                .lineLimit(2)
                        }
                    }
                    Spacer()
                    if !skill.bundled {
                        Button("settings.ai.remove") {
                            removeSkill(skill)
                        }
                        .accessibilityIdentifier("pitex.settings.ai.removeSkill.\(skill.name)")
                    }
                }
            }
            HStack(spacing: 8) {
                TextField("settings.ai.install_skill", text: $skillSource)
                    .textFieldStyle(.roundedBorder)
                    .disabled(skillInstallInFlight || piInstallInFlight)
                    .accessibilityIdentifier("pitex.settings.ai.skillSource")
                Button("settings.ai.install") {
                    installSkill()
                }
                .disabled(skillInstallInFlight || piInstallInFlight
                          || skillSource.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
                          || !PiExecutableLocator.appLocalRuntimeInstalled)
                .accessibilityIdentifier("pitex.settings.ai.installSkill")
                if skillInstallInFlight {
                    ProgressView()
                        .controlSize(.small)
                }
            }
            if let skillMessage {
                Text(skillMessage)
                    .font(.caption)
                    .foregroundStyle(skillIsError ? .red : .secondary)
                    .textSelection(.enabled)
            }
        }
    }

    private func refreshSkills() {
        skills = Self.loadSkills()
    }

    private func installSkill() {
        let source = skillSource.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !source.isEmpty else { return }
        skillInstallInFlight = true
        skillIsError = false
        skillMessage = String(localized: "settings.ai.skill_installing")
        Task {
            do {
                try await PiRuntimeInstaller.installSkill(source: source)
                skillMessage = String(localized: "settings.ai.skill_installed")
                skillIsError = false
                skillSource = ""
            } catch {
                skillMessage = String(format: String(localized: "settings.ai.skill_failed"), error.localizedDescription)
                skillIsError = true
            }
            skillInstallInFlight = false
            refreshSkills()
        }
    }

    private func removeSkill(_ skill: PiSkill) {
        try? FileManager.default.removeItem(at: skill.directory)
        refreshSkills()
    }

    /// One installed skill directory (`SKILL.md` frontmatter supplies the
    /// display name/description; the directory name is the fallback).
    struct PiSkill: Identifiable {
        var name: String
        var description: String
        var bundled: Bool
        var directory: URL

        var id: String { directory.path }

        var subtitle: String {
            bundled ? String(localized: "settings.ai.builtin") : description
        }
    }

    /// Skill directory names shipped inside the app bundle — the same set
    /// `PiRuntimeInstaller.installBundledSkills` copies (no remove button).
    private static let bundledSkills: Set<String> = [
        "citation-management", "scientific-writing", "submission-preflight",
        "humanizer", "latex-compile", "latex-doctor", "scispace", "texlive-runtime-installer",
    ]

    private static func loadSkills() -> [PiSkill] {
        let fileManager = FileManager.default
        let root = PiPaths.skillsDirectory
        let names = (try? fileManager.contentsOfDirectory(atPath: root.path)) ?? []
        return names.filter { !$0.hasPrefix(".") }.sorted().compactMap { name in
            let directory = root.appendingPathComponent(name, isDirectory: true)
            let manifest = directory.appendingPathComponent("SKILL.md")
            guard fileManager.fileExists(atPath: manifest.path) else { return nil }
            let (skillName, description) = skillFrontmatter(manifest)
            return PiSkill(
                name: skillName ?? name,
                description: description,
                bundled: bundledSkills.contains(name),
                directory: directory
            )
        }
    }

    /// `name:`/`description:` from a `SKILL.md` YAML frontmatter block — a
    /// simple line parse (no YAML dependency): `description: |` block
    /// scalars take their first indented line.
    private static func skillFrontmatter(_ url: URL) -> (name: String?, description: String) {
        guard let text = try? String(contentsOf: url, encoding: .utf8) else { return (nil, "") }
        var name: String?
        var description = ""
        var inside = false
        var blockScalar = false
        for line in text.components(separatedBy: .newlines) {
            let trimmed = line.trimmingCharacters(in: .whitespaces)
            if trimmed == "---" {
                if inside { break }
                inside = true
                continue
            }
            guard inside else { continue }
            if blockScalar {
                if line.hasPrefix(" ") || line.hasPrefix("\t"), !trimmed.isEmpty {
                    description = trimmed
                }
                blockScalar = false
                continue
            }
            if trimmed.hasPrefix("name:") {
                name = trimmed.dropFirst(5).trimmingCharacters(in: .whitespaces)
                    .trimmingCharacters(in: CharacterSet(charactersIn: "\"'"))
            } else if trimmed.hasPrefix("description:") {
                let value = trimmed.dropFirst(12).trimmingCharacters(in: .whitespaces)
                if value == "|" || value == ">" {
                    blockScalar = true
                } else {
                    description = value.trimmingCharacters(in: CharacterSet(charactersIn: "\"'"))
                }
            }
        }
        return (name, description)
    }

    /// General pane — mirrors the GTK settings page: settings backup
    /// (export/import for syncing several Macs/PCs) plus the update
    /// controls: current version, a check button, an install button that
    /// appears when a newer release exists, and the auto-install
    /// preference (same UserDefaults key the Linux and Windows shells read).
    private var generalTab: some View {
        Form {
            Section("settings.general.section") {
                HStack(spacing: 12) {
                    Button("settings.general.export") { exportSettings() }
                        .accessibilityIdentifier("pitex.settings.general.export")
                    Button("settings.general.import") { importSettings() }
                        .accessibilityIdentifier("pitex.settings.general.import")
                }
                Text("settings.general.note")
                    .font(.caption)
                    .foregroundStyle(.secondary)
                if let settingsTransferMessage {
                    Text(verbatim: settingsTransferMessage)
                        .font(.caption)
                        .foregroundStyle(settingsTransferIsError ? Color.red : Color.secondary)
                        .textSelection(.enabled)
                }
            }
            Section("settings.updates.section") {
                LabeledContent("settings.updates.current_version") {
                    Text(updates.currentVersion)
                        .monospacedDigit()
                }
                HStack {
                    Button("settings.updates.check") {
                        Task { await updates.check() }
                    }
                    .disabled(updates.phase == .checking || updates.phase == .downloading
                              || updates.phase == .installing)
                    .accessibilityIdentifier("pitex.settings.updates.check")
                    if updates.phase == .checking {
                        ProgressView()
                            .controlSize(.small)
                    }
                }
                if let tag = updates.availableTag {
                    HStack {
                        Button {
                            Task { await updates.downloadAndInstall() }
                        } label: {
                            Text(String(format: String(localized: "settings.updates.install_version"), tag))
                        }
                        .disabled(updates.phase == .checking || updates.phase == .downloading || updates.phase == .installing)
                        .accessibilityIdentifier("pitex.settings.updates.install")
                    }
                }
                if updates.phase == .downloading || updates.phase == .installing {
                    Button("Cancel") {
                        updates.cancel()
                    }
                    .accessibilityIdentifier("pitex.settings.updates.cancel")
                }
                if !updates.detail.isEmpty {
                    Text(updates.detail)
                        .font(.caption)
                        .foregroundStyle(updates.phase == .failed ? Color.red : Color.secondary)
                }
                Toggle("settings.updates.auto_install", isOn: $store.autoInstallUpdates)
                    .accessibilityIdentifier("pitex.settings.updates.autoInstall")
            }
        }
        .formStyle(.grouped)
        .padding(8)
    }

    /// "설정보내기" — write every backupable preference to a JSON file.
    private func exportSettings() {
        let panel = NSSavePanel()
        panel.nameFieldStringValue = "pitex-settings.json"
        panel.allowedContentTypes = [.json]
        guard panel.runModal() == .OK, let url = panel.url else { return }
        do {
            try SettingsBackup.export().write(to: url)
            settingsTransferMessage = String(localized: "settings.general.exported")
            settingsTransferIsError = false
        } catch {
            settingsTransferMessage = error.localizedDescription
            settingsTransferIsError = true
        }
    }

    /// "설정 불러오기" — merge a backup file into UserDefaults and reload
    /// the live stores so the open window reflects it.
    private func importSettings() {
        let panel = NSOpenPanel()
        panel.allowedContentTypes = [.json]
        panel.allowsMultipleSelection = false
        guard panel.runModal() == .OK, let url = panel.url else { return }
        do {
            let result = try SettingsBackup.importData(Data(contentsOf: url))
            store.reload()
            AppearanceSettings.shared.reload()
            var message = String(
                format: String(localized: "settings.general.imported"), "\(result.applied)")
            if !result.skippedKeys.isEmpty {
                message += " (skipped incompatible: \(result.skippedKeys.joined(separator: ", ")))"
            }
            settingsTransferMessage = message
            settingsTransferIsError = false
        } catch {
            settingsTransferMessage = error.localizedDescription
            settingsTransferIsError = true
        }
    }

    private func performAgentSettingsAction(_ action: @escaping @MainActor () async throws -> Void) {
        Task {
            do {
                try await action()
                piSettingsError = nil
            } catch {
                piSettingsError = error.localizedDescription
            }
        }
    }

    private func installPiRuntime(latest: Bool = false) {
        guard !piInstallInFlight else { return }
        let workspaces = WorkspaceWindows.live.contains(where: { $0 === workspace })
            ? WorkspaceWindows.live
            : [workspace] + WorkspaceWindows.live
        if latest && workspaces.contains(where: { $0.agent?.isRunning == true }) {
            piInstallMessage = String(localized: "settings.ai.update_busy")
            piInstallIsError = false
            return
        }
        piInstallInFlight = true
        piInstallMessage = latest ? String(localized: "settings.ai.updating_agent") : nil
        piInstallIsError = false
        if latest {
            for ws in workspaces { ws.agent?.shutdown() }
        }
        Task {
            do {
                try await PiRuntimeInstaller.install(latest: latest)
                piInstallMessage = latest
                    ? String(format: String(localized: "settings.ai.agent_updated"), PiRuntimeInstaller.installedVersion() ?? "")
                    : PiPaths.runtimeExecutable.path
                piInstallIsError = false
                refreshSkills()
            } catch {
                piInstallMessage = error.localizedDescription
                piInstallIsError = true
            }
            piInstallInFlight = false
            for ws in workspaces { ws.agent?.resumeIfWanted(reconnect: latest) }
        }
    }

    /// Theme picker binding: shows the preset matching the stored palette, or
    /// "Custom" once any swatch has been changed away from a preset.
    private var presetBinding: Binding<AppearanceThemePreset?> {
        Binding(
            get: { appearance.matchingPreset },
            set: { preset in
                if let preset { appearance.applyPreset(preset) }
            }
        )
    }

    /// Custom-terminal-font switch: on seeds the family from the editor
    /// font, off clears it so the terminal follows the editor again.
    private var terminalFontCustomBinding: Binding<Bool> {
        Binding(
            get: { !appearance.terminalFontFamily.isEmpty },
            set: { on in
                if on {
                    // Seed with the editor font; when the editor uses the
                    // system default (empty family) fall back to the named
                    // system fixed-pitch family — writing "" here would just
                    // read back as "off" and the toggle could never engage.
                    let family = appearance.fontFamily.isEmpty
                        ? (NSFont.userFixedPitchFont(ofSize: appearance.fontSize)?.familyName ?? "Menlo")
                        : appearance.fontFamily
                    appearance.setTerminalFont(family: family, size: appearance.fontSize)
                } else {
                    appearance.terminalFontFamily = ""
                }
            }
        )
    }

    /// Presets write to the open project's command field, falling back to the
    /// default for future projects.
    private func applyPreset(_ command: String) {
        if workspace.hasProject {
            workspace.buildCommandText = command
        } else {
            store.defaultBuildCommand = command
        }
    }

    /// Turning the toggle off hides the visible ghost immediately and stops
    /// further requests (the coordinator re-checks the store at fire time).
    private var aiAutocompletionBinding: Binding<Bool> {
        Binding(
            get: { store.aiAutocompletion },
            set: { newValue in
                store.aiAutocompletion = newValue
                if !newValue { workspace.completion?.dismiss() }
            }
        )
    }

    private var buildCommandTextBinding: Binding<String> {
        Binding(
            get: { workspace.hasProject ? workspace.buildCommandText : store.defaultBuildCommand },
            set: { newValue in
                if workspace.hasProject {
                    workspace.buildCommandText = newValue
                } else {
                    store.defaultBuildCommand = newValue
                }
            }
        )
    }

    private var customCommandTextBinding: Binding<String> {
        Binding(
            get: { workspace.hasProject ? workspace.customCommandText : store.defaultCustomCommand },
            set: { newValue in
                if workspace.hasProject {
                    workspace.customCommandText = newValue
                } else {
                    store.defaultCustomCommand = newValue
                }
            }
        )
    }

    static func snippetErrorText(_ error: SnippetLibraryError) -> String {
        let reason = switch error.kind {
        case .missingTrigger: String(localized: "settings.editor.snippet_error.missing_trigger")
        case .invalidTrigger: String(localized: "settings.editor.snippet_error.invalid_trigger")
        case .duplicateTrigger: String(localized: "settings.editor.snippet_error.duplicate_trigger")
        case .unterminated: String(localized: "settings.editor.snippet_error.unterminated")
        case .strayText: String(localized: "settings.editor.snippet_error.stray_text")
        }
        return String(format: String(localized: "settings.editor.snippet_error"), String(error.line), reason)
    }

    /// The stored code stays selectable when its dictionary is gone, like Linux.
    private var spellCheckLanguages: [String] {
        let available = NSSpellChecker.shared.availableLanguages
        let stored = store.spellCheckLanguage
        return stored.isEmpty || available.contains(stored) ? available : available + [stored]
    }

    private var completesDelimitersBinding: Binding<Bool> {
        Binding(
            get: { store.settings.editor.completesDelimiters },
            set: { newValue in
                store.updateEditor { try $0.editor.with(completesDelimiters: newValue) }
            }
        )
    }

    private var stopOnErrorBinding: Binding<Bool> {
        Binding(
            get: { store.settings.build.stopsAfterFirstError },
            set: { newValue in
                store.updateBuild { try $0.build.with(stopsAfterFirstError: newValue) }
            }
        )
    }

    private var customCommandBinding: Binding<String> {
        Binding(
            get: {
                if case let .custom(command) = store.settings.build.shellExecution { return command }
                return ""
            },
            set: { newValue in
                guard let updated = store.settings.build.replacingCustomShell(command: newValue) else { return }
                store.updateBuild { _ in updated }
            }
        )
    }

    private var shellAckBinding: Binding<Bool> {
        Binding(
            get: { store.settings.build.customShellAcknowledged },
            set: { newValue in
                store.updateBuild { try $0.build.with(customShellAcknowledged: newValue) }
            }
        )
    }

    private var tabWidthBinding: Binding<Int> {
        Binding(
            get: { Int(store.settings.editor.tabWidth) },
            set: { newValue in
                store.updateEditor { try $0.editor.with(tabWidth: UInt8(clamping: newValue)) }
            }
        )
    }

    private var insertsSpacesBinding: Binding<Bool> {
        Binding(
            get: { store.settings.editor.insertsSpaces },
            set: { newValue in
                store.updateEditor { try $0.editor.with(insertsSpaces: newValue) }
            }
        )
    }

    private var wrapBinding: Binding<Bool> {
        Binding(
            get: { store.settings.editor.wrapsLines },
            set: { newValue in
                store.updateEditor { try $0.editor.with(wrapsLines: newValue) }
            }
        )
    }

    private var layoutBinding: Binding<PDFPageLayout> {
        Binding(
            get: { store.settings.pdf.pageLayout },
            set: { newValue in
                store.update { _ in PersistedSettings(
                    editor: store.settings.editor,
                    build: store.settings.build,
                    pdf: PDFPreferences(
                        autoReloadAfterBuild: store.settings.pdf.autoReloadAfterBuild,
                        highlightsSyncLocation: store.settings.pdf.highlightsSyncLocation,
                        pageLayout: newValue
                    ),
                    diagnosticsConsent: store.settings.diagnosticsConsent,
                    project: store.settings.project
                ) }
            }
        )
    }
}

/// Font-family chooser for the Appearance tab: a filterable popup listing the
/// fixed-pitch fonts first, then all installed families.
/// Edits a copy of a store string and commits it on Return, on focus loss,
/// or half a second after typing stops in the multi-line editor, so a
/// keystroke does not publish the shared store to every window and write
/// the whole value to UserDefaults.
private struct DraftField: View {
    var title: LocalizedStringKey = ""
    @Binding var value: String
    var multiline = false
    @State private var draft: String?
    @State private var commitTask: Task<Void, Never>?
    @FocusState private var focused: Bool

    var body: some View {
        let text = Binding(get: { draft ?? value }, set: { draft = $0; scheduleCommit() })
        Group {
            if multiline {
                TextEditor(text: text)
            } else {
                TextField(title, text: text).onSubmit(commit)
            }
        }
        .focused($focused)
        .onChange(of: focused) { _, isFocused in if !isFocused { commit() } }
        .onDisappear(perform: commit)
    }

    private func scheduleCommit() {
        guard multiline else { return }
        commitTask?.cancel()
        commitTask = Task { @MainActor in
            try? await Task.sleep(for: .milliseconds(500))
            guard !Task.isCancelled else { return }
            commit()
        }
    }

    private func commit() {
        commitTask?.cancel()
        commitTask = nil
        if let draft, draft != value { value = draft }
        draft = nil
    }
}

private struct FontFamilyPicker: View {
    @Binding var selection: String
    @State private var filter = ""

    /// Sorted once per process: the installed family list doesn't change
    /// during a session and sorting per body eval ran on every keystroke of
    /// the filter field.
    private static let sortedFamilies = NSFontManager.shared.availableFontFamilies.sorted()

    private var families: [String] {
        if filter.isEmpty { return Self.sortedFamilies }
        return Self.sortedFamilies.filter { $0.localizedCaseInsensitiveContains(filter) }
    }

    var body: some View {
        Menu {
            TextField("settings.appearance.filter", text: $filter)
                .textFieldStyle(.roundedBorder)
                .padding(.horizontal, 8)
            Divider()
            Button("settings.appearance.system_default") { selection = "" }
            Divider()
            ForEach(families, id: \.self) { family in
                Button(family) { selection = family }
            }
        } label: {
            HStack {
                Text(selection.isEmpty ? String(localized: "settings.appearance.system_default") : selection)
                    .lineLimit(1)
                Image(systemName: "chevron.up.chevron.down")
                    .font(.caption2)
                    .foregroundStyle(.secondary)
            }
            .frame(width: 220, alignment: .leading)
        }
        .menuStyle(.borderlessButton)
        .fixedSize()
    }
}

/// Static TeX sample rendered with the live theme colors so the Appearance
/// tab doubles as the reference editor's syntax preview.
private struct SyntaxPreview: View {
    @ObservedObject private var appearance = AppearanceSettings.shared

    var body: some View {
        VStack(alignment: .leading, spacing: 2) {
            styled("\\documentclass{article}", [.commands, .bodyText])
            styled("% A comment", [.comments])
            styled("\\begin{equation}", [.environments])
            styled("  E = mc^2", [.math])
            styled("\\end{equation}", [.environments])
            styled("Body text with \\textbf{braces}.", [.bodyText, .commands, .braces])
        }
        .font(Font(appearance.editorFont))
        .padding(10)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(Color(appearance.color(for: .editorBackground)))
        .clipShape(RoundedRectangle(cornerRadius: 6))
        .overlay(
            RoundedRectangle(cornerRadius: 6)
                .strokeBorder(Color.secondary.opacity(0.3), lineWidth: 1)
        )
    }

    /// Each segment is (text, role); colored runs joined without separators.
    private func styled(_ text: String, _ roles: [AppearanceColorRole]) -> some View {
        let words = text.split(separator: " ", omittingEmptySubsequences: false)
        var runs = Text("")
        for (index, word) in words.enumerated() {
            let role = roles[min(index, roles.count - 1)]
            runs = runs + Text(index == 0 ? String(word) : " \(word)")
                .foregroundColor(Color(appearance.color(for: role)))
        }
        return runs
    }
}

/// NSColorWell wrapped for SwiftUI — AppKit owns the color panel.
private struct ColorWellButton: NSViewRepresentable {
    let color: NSColor
    let onChange: (NSColor) -> Void

    func makeNSView(context: Context) -> NSColorWell {
        let well = NSColorWell()
        well.color = color
        well.target = context.coordinator
        well.action = #selector(Coordinator.colorChanged(_:))
        return well
    }

    func updateNSView(_ well: NSColorWell, context: Context) {
        if well.color != color { well.color = color }
        context.coordinator.onChange = onChange
    }

    func makeCoordinator() -> Coordinator { Coordinator(onChange: onChange) }

    final class Coordinator: NSObject {
        var onChange: (NSColor) -> Void
        init(onChange: @escaping (NSColor) -> Void) { self.onChange = onChange }
        @objc func colorChanged(_ sender: NSColorWell) { onChange(sender.color) }
    }
}

/// Settings export/import — a flat `preferences` map of the same keys the
/// Linux shell stores in `~/.config/pitex/preferences.json`, so a backup
/// file moves between macOS and Linux/Windows unchanged. The Pitex Agent
/// section's keys (`ai.*`) and session state (`pitex.pref.workspace.*`,
/// per-project command paths, internal bookkeeping) stay out: auth and
/// the agent runtime are per-machine, not user preferences.
enum SettingsBackup {
    struct ImportResult: Equatable {
        let applied: Int
        let skippedKeys: [String]
    }

    static func includes(_ key: String) -> Bool {
        SettingsBackupCodec.includes(key)
    }

    /// `{format, version, preferences:{key: value}}` — Data values (such as
    /// `dev.pitex.settings` and `pitex.pref.ssh.connections`) become embedded
    /// JSON values so the file is portable.
    static func export() throws -> Data {
        let identifier = Bundle.main.bundleIdentifier ?? "dev.pitex"
        let domain = UserDefaults.standard.persistentDomain(forName: identifier) ?? [:]
        return try SettingsBackupCodec.export(domain: domain)
    }

    /// Merge a backup file (the envelope above, or a bare key→value map
    /// like Linux's `preferences.json`) into UserDefaults. Validates every
    /// key before writing any key so invalid nested nulls or corrupt data
    /// never partially mutate UserDefaults or raise an ObjC exception.
    @discardableResult
    static func importData(_ data: Data) throws -> ImportResult {
        let plan = try SettingsBackupCodec.prepareImport(data) { key, encoded in
            if key == SettingsBackupCodec.sshConnectionsKey {
                return (try? JSONDecoder().decode([SSHConnection].self, from: encoded)) != nil
            }
            return true
        }
        let defaults = UserDefaults.standard
        for (key, value) in plan.values {
            defaults.set(value, forKey: key)
        }
        return ImportResult(applied: plan.values.count, skippedKeys: plan.skippedKeys)
    }
}

/// One-click "register as default editor" — sets Launch Services'
/// editor-role handler for the content types the app declares (read from
/// the bundle's own document types so the list never drifts from
/// Info.plist). The TeX Compile tab's button claims everything except
/// Markdown; the Markdown tab's button claims Markdown alone.
enum DefaultEditorRegistration {
    private static let markdownType = "net.daringfireball.markdown"

    static func registerAsDefault(markdown: Bool = false) {
        guard let bundleID = Bundle.main.bundleIdentifier else { return }
        let documentTypes = Bundle.main.object(
            forInfoDictionaryKey: "CFBundleDocumentTypes"
        ) as? [[String: Any]] ?? []
        let contentTypes = documentTypes.flatMap {
            $0["LSItemContentTypes"] as? [String] ?? []
        }.filter { ($0 == markdownType) == markdown }
        for contentType in contentTypes {
            LSSetDefaultRoleHandlerForContentType(
                contentType as CFString, .editor, bundleID as CFString
            )
        }
        if let type = UTType(filenameExtension: markdown ? "md" : "tex") {
            NSWorkspace.shared.setDefaultApplication(
                at: Bundle.main.bundleURL, toOpen: type
            ) { _ in }
        }
    }
}

extension KeyShortcut {
    var swiftUI: KeyboardShortcut {
        var mods: EventModifiers = []
        if modifiers.contains(.command) { mods.insert(.command) }
        if modifiers.contains(.control) { mods.insert(.control) }
        if modifiers.contains(.option) { mods.insert(.option) }
        if modifiers.contains(.shift) { mods.insert(.shift) }
        return KeyboardShortcut(KeyEquivalent(character), modifiers: mods)
    }
}

extension View {
    func keyboardShortcut(_ shortcut: KeyShortcut?) -> some View {
        self.keyboardShortcut(shortcut?.swiftUI)
    }
}

/// Settings → Keyboard Shortcuts: one row per `Keymap.commands` entry.
/// Clicking a shortcut records the next chord (Esc cancels, Backspace or
/// Delete unbinds); every change updates `store.keymap` and the menus live.
private struct ShortcutsSettingsPane: View {
    @ObservedObject var store: SettingsStore
    @State private var recordingID: String?
    @State private var movedNote: (id: String, text: String)?
    @State private var keyMonitor: Any?

    var body: some View {
        Form {
            Section {
                ForEach(Keymap.commands, id: \.id) { command in
                    HStack(spacing: 10) {
                        VStack(alignment: .leading, spacing: 2) {
                            Text(LocalizedStringKey(command.titleKey))
                            if movedNote?.id == command.id, let note = movedNote?.text {
                                Text(note)
                                    .font(.caption)
                                    .foregroundStyle(.secondary)
                            }
                        }
                        Spacer()
                        Button {
                            toggleRecording(command.id)
                        } label: {
                            Text(buttonLabel(for: command.id))
                                .monospacedDigit()
                                .frame(minWidth: 84)
                        }
                        .buttonStyle(.bordered)
                        .tint(recordingID == command.id ? .accentColor : nil)
                        .accessibilityIdentifier("pitex.settings.shortcuts.row.\(command.id)")

                        let overridden = store.keymap.isOverridden(command.id)
                        Button {
                            stopRecording()
                            let lost = store.keymap.reset(command.id)
                            updateMovedNote(for: command.id, displaced: lost)
                        } label: {
                            Image(systemName: "arrow.uturn.backward")
                        }
                        .buttonStyle(.borderless)
                        .help("settings.shortcuts.reset")
                        .opacity(overridden ? 1 : 0)
                        .disabled(!overridden)
                    }
                }
            } header: {
                Text("settings.tab.shortcuts")
            } footer: {
                Text("settings.shortcuts.note")
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }

            Section {
                HStack {
                    Spacer()
                    Button("settings.shortcuts.reset_all") {
                        stopRecording()
                        store.keymap.resetAll()
                        movedNote = nil
                    }
                    .disabled(store.keymap.overrides.isEmpty)
                    .accessibilityIdentifier("pitex.settings.shortcuts.resetAll")
                }
            }
        }
        .formStyle(.grouped)
        .padding(8)
        .onDisappear { stopRecording() }
    }

    private func buttonLabel(for id: String) -> String {
        if recordingID == id {
            return NSLocalizedString("settings.shortcuts.record", comment: "")
        }
        if let shortcut = store.keymap.shortcut(for: id) {
            return shortcut.symbols
        }
        return NSLocalizedString("settings.shortcuts.none", comment: "")
    }

    private func toggleRecording(_ id: String) {
        if recordingID == id {
            stopRecording()
            return
        }
        stopRecording()
        recordingID = id
        movedNote = nil
        let targetWindow = NSApp.keyWindow
        keyMonitor = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { event in
            if let targetWindow, event.window !== targetWindow {
                stopRecording()
                return event
            }
            handleRecordedKey(event, for: id)
            return nil
        }
    }

    private func stopRecording() {
        recordingID = nil
        if let monitor = keyMonitor {
            NSEvent.removeMonitor(monitor)
            keyMonitor = nil
        }
    }

    private func handleRecordedKey(_ event: NSEvent, for id: String) {
        let flags = event.modifierFlags.intersection([.command, .control, .option, .shift])
        // Esc cancels; Backspace (51) or Forward Delete (117) unbinds.
        if flags.isEmpty && event.keyCode == 53 {
            stopRecording()
            return
        }
        if flags.isEmpty && (event.keyCode == 51 || event.keyCode == 117) {
            stopRecording()
            store.keymap.unbind(id)
            movedNote = nil
            return
        }
        var mods: KeyShortcut.Modifiers = []
        if flags.contains(.command) { mods.insert(.command) }
        if flags.contains(.control) { mods.insert(.control) }
        if flags.contains(.option) { mods.insert(.option) }
        if flags.contains(.shift) { mods.insert(.shift) }
        // characters(byApplyingModifiers: []) strips Shift too, so Cmd+Shift+]
        // records as cmd+shift+] instead of cmd+shift+}.
        guard let character = event.characters(byApplyingModifiers: [])?.first
                ?? event.charactersIgnoringModifiers?.first,
              let shortcut = KeyShortcut(modifiers: mods, character: character) else {
            return
        }
        stopRecording()
        if let fixed = Keymap.fixedCommand(holding: shortcut) {
            let format = NSLocalizedString("settings.shortcuts.reserved", comment: "")
            movedNote = (id, String(format: format, NSLocalizedString(fixed, comment: "")))
            return
        }
        let lost = store.keymap.assign(shortcut, to: id)
        updateMovedNote(for: id, displaced: lost)
    }

    private func updateMovedNote(for id: String, displaced: [String]) {
        let titles = displaced.compactMap { lostID in
            Keymap.commands.first { $0.id == lostID }.map { NSLocalizedString($0.titleKey, comment: "") }
        }
        if titles.isEmpty {
            movedNote = nil
        } else {
            let format = NSLocalizedString("settings.shortcuts.moved", comment: "")
            movedNote = (id, String(format: format, titles.joined(separator: ", ")))
        }
    }
}
