import AppKit
import AppPorts
import AppShell
import BuildCore
import BuildFeature
import Combine
import Darwin
import DocumentSessionCore
import EditorFeature
import EditorMacAdapter
import Foundation
import GitCore
import LanguageCore
import MacPlatform
import ProjectCore
import ProjectFeature
import QuickLookThumbnailing
import RemoteCore
import SettingsFeature
import SyncTeXCore
import SwiftUI
import TexDomain
import UniformTypeIdentifiers

enum WorkspacePhase {
    case noProject
    case loading(URL)
    case ready
    case failed(String)
}

enum WorkspaceBuildState: Equatable {
    case unavailable(String)
    case building
    case succeeded(pdf: Data, log: String)
    case failed(String)
}

enum WorkspaceSyncTeXState: Equatable {
    case unavailable(String)
    case current
    case stale(String)
    case ambiguous(String)
}

/// The File → New Document formats — the three text types the editor
/// activates directly. `untitled` names each new file per extension;
/// only LaTeX starts from a template.
enum NewDocumentFormat {
    case latex, bibtex, markdown

    var fileExtension: String {
        switch self {
        case .latex: "tex"
        case .bibtex: "bib"
        case .markdown: "md"
        }
    }
    /// Initial file contents — the .tex template is byte-identical to
    /// what `createDocument` has always written.
    var initialText: String {
        switch self {
        case .latex: "\\documentclass{article}\n\\begin{document}\n\n\\end{document}\n"
        case .bibtex, .markdown: ""
        }
    }
    /// Shared `.strings` key for the menu label.
    var titleKey: LocalizedStringKey {
        switch self {
        case .latex: "command.new_latex"
        case .bibtex: "command.new_bibtex"
        case .markdown: "command.new_markdown"
        }
    }
    var menuIdentifier: String {
        switch self {
        case .latex: "pitex.command.new.latex"
        case .bibtex: "pitex.command.new.bibtex"
        case .markdown: "pitex.command.new.markdown"
        }
    }
}

/// What a content change, an atomic replace, a touch or a chmod moves — and what an access-time or extended-attribute update does NOT:
/// (device, inode, size, mtime in ns, mode). A read of the watched file raises an attribute event whose tuple is unchanged.
private struct WatchedFileState: Equatable {
    let device: dev_t
    let inode: ino_t
    let size: off_t
    let mtimeSeconds: Int
    let mtimeNanoseconds: Int
    let mode: mode_t
    /// nil when the path cannot be stat'ed (deleted / unreadable): such an event is processed as before.
    init?(path: String) {
        var info = stat()
        guard stat(path, &info) == 0 else { return nil }
        device = info.st_dev; inode = info.st_ino; size = info.st_size
        mtimeSeconds = info.st_mtimespec.tv_sec; mtimeNanoseconds = info.st_mtimespec.tv_nsec; mode = info.st_mode
    }
}

/// Bytes + identity of the last PDF a build or the embedded editing
/// preview published. Kept separately from `buildState` so building/
/// failure/cancel states can change around it without the preview
/// unmounting.
struct RetainedPDF: Equatable {
    /// PDF bytes as published — the preview renders these, not whatever
    /// a later failed build may have left on disk.
    var data: Data
    /// Project-relative build output (may live under `.pitex-live`), or
    /// the absolute path of an editing-preview artifact in its session
    /// directory — resolve it with `fileURL(projectRoot:)`.
    var artifactPath: String
    /// Project-relative main source the build resolved — the identity
    /// that decides whether a target switch invalidates this output.
    var sourceTarget: String
    /// An embedded-engine editing preview, never final compiler output.
    var isEmbeddedPreview = false

    /// Manual Build output: neither an editing preview nor a live
    /// compiler build under `.pitex-live`.
    var isFinalOutput: Bool {
        !isEmbeddedPreview && !artifactPath.hasPrefix(BuildTarget.liveDirectoryName + "/")
    }

    func fileURL(projectRoot: URL) -> URL {
        artifactPath.hasPrefix("/")
            ? URL(fileURLWithPath: artifactPath)
            : projectRoot.appendingPathComponent(artifactPath)
    }
}

/// Bottom console tabs: Assistant | Git Integration | Issues | Terminal |
/// Build Log. The assistant lives here (not in the inspector) so the PDF
/// preview and the assistant can be visible at the same time.
enum ConsoleSection: String, CaseIterable, Identifiable {
    case assistant
    case git
    case issues
    case terminal
    case log
    var id: Self { self }
}

/// Upper sidebar sections: Outline | Labels | BibTeX.
enum SidebarSection: String, CaseIterable, Identifiable {
    case outline
    case labels
    case bibtex
    var id: Self { self }
}

/// One row in the project outline: a sectioning command in the root
/// document or a file it includes.
struct DocumentOutlineItem: Identifiable, Hashable, Sendable {
    let id: String
    let title: String
    let level: Int
    let line: Int
    /// The file the heading is in (nil: the active document).
    var file: URL? = nil
}

/// One \label{…} entry in the project (or the active document).
struct DocumentLabelItem: Identifiable, Hashable, Sendable {
    let id: String
    let name: String
    let line: Int
    /// The file the label is in (nil: the active document).
    var file: URL? = nil
}

/// One @entry{key,…} row collected from the project's .bib files.
struct BibliographyItem: Identifiable, Hashable, Sendable {
    let id: String
    let entry: BibTeXEntry
    /// Project-relative path for display.
    let file: String
    let url: URL
    /// 1-based line of the entry's `@`.
    let line: Int
}

/// One `% TODO:`/`% DONE:` comment collected from the project's .tex files.
struct DocumentTodoItem: Identifiable, Hashable, Sendable {
    var id: String { "\(url.path)#\(line)" }
    /// Project-relative path (like `BibliographyItem.file`).
    let file: String
    let url: URL
    /// 1-based line of the comment.
    let line: Int
    let text: String
    let done: Bool
}

/// The navigation sheet a workspace shows: Quick Open (⌘P), Go to Line
/// (⌘L), Go to Symbol (⇧⌘O) or Rename Label (F2) for the key it holds.
enum NavigationPrompt: Identifiable, Hashable {
    case quickOpen
    case goToLine
    case goToSymbol
    case renameLabel(String)
    var id: Self { self }
}

/// One Quick Open file or Go to Symbol heading/label row. `file` nil is the
/// active document; `line` nil opens the file where it was left.
struct NavigationItem: Identifiable, Hashable {
    let id: String
    let title: String
    var detail = ""
    var indent = 0
    let file: URL?
    var line: Int?
}

actor NativeDocumentSessionPort: AppPorts.DocumentSessionPort {
    let session: DocumentSessionCore.DocumentSession
    private let didChange: @MainActor @Sendable (DocumentSessionCore.DocumentSnapshot) -> Void

    init(
        session: DocumentSessionCore.DocumentSession,
        didChange: @escaping @MainActor @Sendable (DocumentSessionCore.DocumentSnapshot) -> Void
    ) {
        self.session = session
        self.didChange = didChange
    }

    func snapshot() async -> AppPorts.DocumentSnapshot {
        let snapshot = await session.snapshot()
        return AppPorts.DocumentSnapshot(revision: snapshot.revision, text: snapshot.text)
    }

    func submit(_ mutation: AppPorts.DocumentMutation) async throws -> AppPorts.DocumentMutationResult {
        let current = await session.snapshot()
        guard mutation.baseRevision == current.revision else {
            return .rejected(current: .init(revision: current.revision, text: current.text))
        }
        let source = current.text as NSString
        let range = NSRange(location: mutation.range.location, length: mutation.range.length)
        guard range.location >= 0,
              range.length >= 0,
              range.location <= source.length,
              range.length <= source.length - range.location else {
            return .rejected(current: .init(revision: current.revision, text: current.text))
        }
        // replacingCharacters bridges an NSString; making the result a
        // native string keeps equality and hashing off the slow foreign path.
        var replacement = source.replacingCharacters(in: range, with: mutation.replacement)
        replacement.makeContiguousUTF8()
        do {
            let updated = try await session.apply(
                .replaceText(replacement),
                expectedRevision: mutation.baseRevision
            )
            await didChange(updated)
            return .applied(.init(revision: updated.revision, text: updated.text))
        } catch let error as DocumentSessionError {
            switch error {
            case .staleRevision:
                let latest = await session.snapshot()
                return .rejected(current: .init(revision: latest.revision, text: latest.text))
            default:
                throw error
            }
        }
    }
}

/// Listing of one opened folder. `limited` means a bound stopped the walk.
struct ProjectFileScan: Sendable {
    var files: [URL]
    var directories: [URL] = []
    var limited: Bool
}

/// One file's project-search hits.
struct ProjectSearchFile: Identifiable, Hashable, Sendable {
    let url: URL
    /// Every hit in the file, including those past the row cap.
    let count: Int
    /// The first hits, as many as the scan's row budget kept.
    let matches: [SearchMatch]
    /// What Replace all does to each kept match.
    /// Empty unless the scan was given a replacement.
    let replacements: [ReplacementPreview]
    /// The hash of the text the scan searched when it previewed a
    /// replacement: Replace all rewrites only these bytes.
    let baseline: DiskContentHash?
    var id: URL { url }

    /// Rows built for the result list, like the GTK port; Replace all still
    /// covers every hit.
    static let rowCap = 2000
}

@MainActor
final class WorkspaceModel: ObservableObject {
    @Published internal(set) var phase: WorkspacePhase = .noProject
    @Published private(set) var projectURL: URL? {
        didSet {
            window?.title = projectURL?.lastPathComponent ?? AppIdentity.current.appName
            rebuildProjectTree()
            syncWindowCloseDelegate()
        }
    }
    @Published internal(set) var projectFiles: [URL] = [] {
        didSet { rebuildProjectTree() }
    }
    /// Set only through `setProjectInventory`, so a rescan rebuilds the tree once.
    @Published private(set) var projectDirectories: [URL] = []
    /// Non-fatal status or unavailability notice from Workspace file actions.
    @Published var workspaceOperationNotice: String?
    /// Current Vim mode / command-line status when Vim mode is enabled.
    @Published var vimStatus: String?
    /// The Vim register this project's editors share.
    private(set) var vimRegister = VimRegister()
    /// Progress or result of a reference import, shown in the BibTeX pane.
    @Published var bibliographyNote: String?
    @Published var showingAddReference = false
    /// A Better BibTeX pick waits up to 600 s for the user; one at a time.
    /// Teardown clears it, so the next project can pick while an old one waits.
    private var zoteroPick: UUID?
    /// Tools/check-multifile-project.py holds reference-import replies here.
    var fetchReference: @Sendable (_ address: String, _ accept: String?, _ timeout: TimeInterval) async throws -> String = {
        try await WorkspaceModel.fetchReferenceText($0, accept: $1, timeout: $2)
    }
    /// Relative paths the Workspace outline should reveal and select after a file op.
    @Published var workspaceSelectRequest: [String]?
    /// Folders renamed or moved since the outline last rebuilt, so it keeps
    /// them expanded under their new paths.
    var workspaceFolderMoves: [(from: String, to: String)] = []
    /// Dedicated UndoManager for Workspace sidebar file operations (separate from editor text undo).
    /// Explicit per-operation grouping prevents async file operations from coalescing into one undo step.
    let workspaceUndoManager: UndoManager = {
        let manager = UndoManager()
        manager.groupsByEvent = false
        return manager
    }()
    /// Serializes async Workspace undo/redo steps so rapid Cmd+Z/Shift+Cmd+Z never race.
    var workspaceUndoQueue: Task<Void, Never>?
    /// Projects a drag-in copy is still writing into off the main actor.
    var externalCopyRoots: Set<URL> = []
    /// The folder walk stopped early. The sidebar says the listing is incomplete.
    @Published internal(set) var projectScanLimited = false
    @Published internal(set) var openDocuments: [URL] = []
    /// Project-relative paths of open documents whose text is not saved
    /// (dirty or conflicted) — the tab bar's unsaved dots.
    @Published private(set) var unsavedPaths: Set<String> = []
    /// Tabs closed with ⌘W or ×, newest last, for Reopen Closed Tab.
    @Published private var closedDocuments: [URL] = []
    /// Per-document caret + scroll position restored on re-activation —
    /// the editor's scroll view is rebuilt on each mount, so positions are
    /// snapshotted here. Keyed by the standardized URL like pendingWrites.
    var editorViewStates: [URL: EditorMacAdapter.ViewState] = [:]
    /// Editors of background tabs, keyed by their session. Returning to a
    /// tab reuses its editor, so undo history and folds survive the switch
    /// and the document is not loaded into a new text view. A moved or
    /// closed session leaves the registry and its editor goes with it.
    private var backgroundEditors: [ObjectIdentifier: AppEnvironment] = [:]
    /// In-memory pane preferences follow document lifetime, not SwiftUI mounts.
    let paneLayout = WorkspacePaneLayoutState()
    @Published internal(set) var activeDocumentURL: URL? {
        willSet { paneLayout.activate(newValue) }
        didSet { if activeDocumentURL != oldValue { dismissLineBlame() } }
    }
    /// Editor↔preview scroll channel for the Markdown web view — created
    /// once per workspace so the editor and inspector sides meet.
    let markdownScrollSync = MarkdownScrollSync()
    @Published internal(set) var environment: AppEnvironment? {
        didSet { observeEditorSelection() }
    }
    /// The split editor's passive pane: which document it shows (rules in
    /// `EditorSplit`), its editor and its highlighter. Nil while unsplit.
    struct SplitPane {
        var split: EditorSplit
        var environment: AppEnvironment
        var highlighter: SyntaxHighlighter
    }
    @Published private(set) var splitPane: SplitPane?
    /// Editors left to right: the focused one and, while split, the passive one.
    var editorPanes: [EditorMacAdapter] {
        guard let focused = environment?.editor else { return [] }
        guard let pane = splitPane else { return [focused] }
        return pane.split.focusRight ? [pane.environment.editor, focused] : [focused, pane.environment.editor]
    }
    /// Replaced on every acknowledged keystroke, so not @Published: views
    /// observe `documentSaveState`, and the Markdown preview `liveText`.
    internal(set) var documentSnapshot: DocumentSessionCore.DocumentSnapshot? {
        didSet {
            if documentSaveState != documentSnapshot?.saveState { documentSaveState = documentSnapshot?.saveState }
            if documentSnapshot?.saveState != .clean { dismissLineBlame() }
            scheduleConflictCount(documentChanged: documentSnapshot?.documentID != oldValue?.documentID)
            if let documentSnapshot { noteSaveState(documentSnapshot) }
            if activeDocumentIsMarkdown {
                liveText.text = documentSnapshot?.text ?? ""
            } else if !liveText.text.isEmpty {
                liveText.text = ""
            }
            scheduleStructureRefresh()
            scheduleAutosave()
            noteLiveCompileEdit(oldValue: oldValue)
            // R10M-04: an edit of `% !TEX program` changes the previews' engine.
            if let documentSnapshot, let oldValue, documentSnapshot.documentID == oldValue.documentID,
               documentSnapshot.contentHash != oldValue.contentHash,
               TeXMagicComments.parseHeader(documentSnapshot.text).engine
                != TeXMagicComments.parseHeader(oldValue.text).engine {
                refreshEquationPreviewProfile()
            }
        }
    }
    /// The active document's save state; nil while no document is open.
    @Published private(set) var documentSaveState: DocumentSaveState?
    let liveText = LiveDocumentText()
    @Published var buildLogText = ""
    /// Buffered build-log chunks; flushed into buildLogText on a ~100 ms
    /// cadence by BuildSupport.scheduleLogFlush.
    var pendingLogText = ""
    /// Issue records buffered the same way — appended to buildIssues in the
    /// same flush so a warning-heavy run publishes once per batch.
    var pendingBuildIssues: [BuildIssueRecord] = []
    var logFlushScheduled = false
    @Published var buildIssues: [BuildIssueRecord] = []
    @Published internal(set) var buildState: WorkspaceBuildState = .unavailable(
        "No build target has been configured for this project."
    )
    @Published private(set) var syncTeXState: WorkspaceSyncTeXState = .unavailable(
        "SyncTeX is unavailable until a successful build produces matching metadata."
    )

    func markSyncTeXStale(_ reason: String) {
        // @Published publishes equal values too; this runs per keystroke.
        guard syncTeXBinding != nil, syncTeXState != .stale(reason) else { return }
        syncTeXState = .stale(reason)
    }
    @Published var showingSettings = false

    private var documentLoadGeneration = UUID()
    /// Identity of the mounted project — bumped by `close()`, which every
    /// `open` passes through, so a reopen of the same path still fails a
    /// previous build run's captured context.
    var projectGeneration = UUID() {
        didSet {
            cancelGitRequests()
            cancelProjectReplace()
        }
    }
    var gitRefreshInFlight = false
    let gitRuntime = GitPanelRuntime()
    @Published private(set) var wordCount = 0
    /// Prose words in the active document's whole project (its main file and
    /// every `\input`/`\include` below it); nil for a single-file document.
    @Published private(set) var projectWordCount: Int?
    /// The status bar's caret position and selection size. Its own object, so
    /// a caret move redraws only the status bar, not the workspace views.
    let caret = CaretStatusModel()
    private var selectionWordsTask: Task<Void, Never>?

    final class CaretStatusModel: ObservableObject {
        @Published fileprivate(set) var status: CaretStatus?
    }

    struct CaretStatus: Equatable {
        /// 1-based line and column; the column counts Unicode scalars.
        var line: Int
        var column: Int
        /// Prose words in the selection, 0 without one.
        var selectedWords: Int
    }
    let registry = DocumentSessionRegistry()
    let settings = SettingsStore.shared
    /// Local builds, or the device's while a remote project is open.
    let buildExecutor: WorkspaceBuildExecutor
    let buildOrchestrator: BuildOrchestrator
    /// Set while the project is a folder on another device (Open via SSH).
    @Published var remote: RemoteWorkspace? {
        didSet {
            // Update native text in place: SwiftUI's subtitle transition
            // overlaps short Syncing → Synced changes.
            syncWindowCloseDelegate()
            let subtitle = remote?.statusText ?? ""
            if window?.subtitle != subtitle { window?.subtitle = subtitle }
            // SSH editing previews run against the local mirror.
            scheduleAutosave()
            syncLiveScheduler()
        }
    }
    @Published var showingOpenViaSSH = false
    @Published var navigationPrompt: NavigationPrompt?
    /// Go to Definition's and Rename Label's outcome, shown in the editor
    /// footer for a few seconds.
    @Published private(set) var navigationNote: String?
    private var navigationNoteTask: Task<Void, Never>?
    /// Manual remote saves are serialized; local disk writes never upload.
    var manualRemoteSaveTask: Task<String?, Never>?
    /// Local compiler previews pause while an explicit SSH save commits sources.
    var remoteSavesInFlight = 0
    var activeBuildTask: Task<Void, Never>?
    var remoteSavedEditRevision: UInt64 = 0
    var remoteSavedBuildTarget: URL?
    @Published private(set) var isClosing = false
    private var closeTask: Task<UUID?, Never>?
    private var terminationFrozen = false
    /// Cancel pressed before the orchestrator started (a remote build
    /// uploads the edits first).
    var buildCancelRequested = false
    /// Live-compile debounce state machine (BuildFeature): the workspace
    /// feeds it millisecond timestamps and performs the `LiveRequest`s it
    /// returns. Timer/dispatch glue lives in `BuildSupport`.
    var liveScheduler = LiveCompileScheduler()
    /// Token of the run currently holding the build slot, matched by
    /// `cancelScheduledRun` — the scheduler can only cancel the run it
    /// thinks is active.
    var activeRunToken: LiveRunToken?
    /// Debounce Task armed at `liveScheduler.pendingDeadline`.
    var liveCompileTask: Task<Void, Never>?
    /// Embedded editing-preview session (`EmbeddedPreview.swift`): streams
    /// buffer updates independently of the build slot; its progress is
    /// `embeddedPreviewStatus`, never `buildState`.
    let embeddedPreview = EmbeddedPreviewState()
    var synctexRecoveryArmed = false
    var synctexRecoveryAttempted = false
    @Published var embeddedPreviewStatus: EmbeddedPreviewStatus = .off
    /// Settings/import → scheduler sync (enable flag and delay changes).
    private var liveSettingsObserver: AnyCancellable?
    let syncTeXRunner = SyncTeXRunner()
    /// The focused pane's highlighter; it trades places with the passive pane's on a focus swap.
    private(set) var highlighter = SyntaxHighlighter()
    private(set) var agent: AgentCoordinator?
    /// The Copilot-style inline completion session — a dedicated pi
    /// subprocess that never touches the chat transcript. Created per
    /// project like `agent` and shut down in `close()`.
    private(set) var completion: GhostCompletionCoordinator?
    /// Overleaf-style equation hover/caret preview — created with the
    /// project like `completion`, rebound per editor, shut down in `close()`.
    private(set) var equationPreview: EquationPreviewController?
    private(set) var syncTeXBinding: SyncTeXBinding?
    /// Epoch for SyncTeX work: bumped at every build start and at every
    /// workspace/target switch so an in-flight refresh or query belonging
    /// to an older build can never attach its result.
    var syncTeXEpoch = UUID()
    /// The last PDF a build actually produced — bytes for the preview, the
    /// project-relative artifact path (which may hide under `.pitex-live`),
    /// and the main source that produced it. Retained across building/
    /// failure/cancel/off so the preview never unmounts mid-typing;
    /// cleared on workspace close or a different resolved build target.
    /// Chapters sharing the same main keep it.
    @Published internal(set) var retainedPDF: RetainedPDF?
    var activeBuildID: BuildID?
    /// The PDF the most recent successful build produced, with its main.
    internal(set) var latestBuiltPDF: BuiltPDF?
    /// `latestBuiltPDF`'s project-relative path while its main is the
    /// current build target; surfaced to the agent as preview context.
    var latestBuiltPDFName: String? { latestBuiltPDF?.path(for: buildSourceRelativePath()) }
    /// Bottom console tab (Assistant / Terminal / Issues / Build Log).
    @Published var consoleSection: ConsoleSection = .assistant
    /// Left sidebar tab (Outline / Labels / BibTeX).
    @Published var sidebarSection: SidebarSection = .outline
    /// Lower sidebar tab — published so ⌘⇧F can select Search.
    @Published var navigatorSection: ProjectNavigatorSection = .workspace
    /// Bumped by ⌘⇧F; the Search page focuses its query field on change.
    @Published private(set) var projectSearchFocusRequest = 0
    /// Last finished project search: its options and the files with hits.
    @Published private(set) var projectSearchOptions: SearchOptions?
    @Published private(set) var projectSearchResults: [ProjectSearchFile] = []
    @Published private(set) var projectSearchInvalid = false
    /// What a shown Replace all preview lets confirmation do.
    struct ProjectReplacePreview: Equatable {
        let options: SearchOptions
        let replacement: String
        /// The files confirmation may write; nothing outside them is touched.
        let approved: [URL]
        /// The text each approved file had when previewed: a file that
        /// differs at confirmation is skipped, never rewritten.
        let baselines: [URL: DiskContentHash]
        /// Open files with unsaved changes (not the active editor) it skips.
        let skipped: Set<URL>
        /// Files that lead outside the project through a link: never written.
        let outside: Set<URL>
    }
    /// The preview waiting for confirmation.
    @Published private(set) var projectReplacePreview: ProjectReplacePreview?
    /// Bumped by every preview request and cancel: a scan finishing after
    /// a newer one, or after a cancel, publishes nothing.
    private var projectReplaceRequest: UInt64 = 0
    /// The last Replace all summary, kept until the query changes.
    @Published var projectSearchNote: String?
    /// Options of the newest search or preview; an older scan finishing
    /// later is dropped unless it ran with the same options.
    private var projectSearchRequest: SearchOptions?
    @Published var sidebarVisible = true
    @Published var bottomPanelVisible = false
    @Published var inspectorVisible = true
    /// File pinned as the build target; nil means "build the active document".
    @Published var pinnedBuildTarget: URL?
    @Published internal(set) var automaticBuildTarget: URL?
    /// Sidebar file tree, rebuilt only when its inputs change — computing it
    /// in the view body re-sorted the whole tree on every keystroke.
    @Published internal(set) var projectTree: [ProjectFileNode] = []
    @Published internal(set) var documentProject = DocumentProject()
    private(set) var projectFileNames: [String: String] = [:]
    /// Each in-project file with its project-relative path, in `projectFiles`
    /// order. Built with the tree so mentions, the agent context and Quick
    /// Open do not standardize every URL again on each use.
    private(set) var projectRelativeFiles: [(url: URL, path: String)] = [] {
        didSet { quickOpenItems = nil }
    }
    /// Quick Open's rows for a query, kept while the file list stands so a
    /// publish during a build or sync does not filter and sort again.
    private var quickOpenItems: (query: String, items: [NavigationItem])?
    @Published internal(set) var buildTargetMessage: String?

    /// Parsed-file cache handed to each refreshBuildTarget resolver so a
    /// document activation doesn't re-read and re-parse every project
    /// .tex file. Keyed on FileStamp; cleared with the workspace.
    private var resolverDiskCache: [URL: TeXProjectResolver.DiskEntry] = [:]
    /// The latest `refreshEquationPreviewProfile()` call; an older one that finishes later is dropped.
    var equationProfileRequest = 0
    /// The retained PDF's stamp when a restore found it unchanged and still
    /// could not bind SyncTeX to it.
    private var unboundRetainedPDFStamp: (path: String, stamp: FileStamp)?
    private var syncTeXBindingFailure: (epoch: UUID, reason: String)?
    /// Symlink-resolved URLs the resolver computed, kept across
    /// refreshBuildTarget calls; dropped whenever the inventory changes.
    private var resolverCanonicalCache: [URL: URL] = [:]
    private var projectFilesByResolvedURL: [URL: URL]?
    /// Recently opened documents/projects, shown in the tab bar's + menu.
    @Published private(set) var recentDocuments: [URL] = []
    /// Suppresses `persistCommands()` while loading or resetting project commands.
    private var isLoadingProjectCommands = false
    /// Build command shown in the console bar, remembered per project.
    @Published var buildCommandText = "xelatex -interaction=nonstopmode -synctex=1 {file}" {
        didSet {
            if !isLoadingProjectCommands { persistCommands() }
            // A different command means different flags/outputs — live
            // work compiled under the old one is dead.
            performLiveRequests(liveScheduler.invalidate())
            // The exact equation preview follows the project's engine.
            refreshEquationPreviewProfile()
        }
    }
    /// Free-form terminal command run with ⌃⌘B, remembered per project.
    @Published var customCommandText = "" {
        didSet {
            if !isLoadingProjectCommands { persistCommands() }
        }
    }
    /// Accumulated terminal output shown in the console's Terminal tab.
    /// Live handle to the embedded SwiftTerm shell in the console's Terminal
    /// tab; status notices and saved commands are pushed into it.
    let terminalSession = TerminalSession()
    /// Document-structure data for the sidebar tabs, recomputed on each
    /// snapshot/file-list change.
    @Published private(set) var outlineItems: [DocumentOutlineItem] = []
    @Published private(set) var labelItems: [DocumentLabelItem] = []
    @Published private(set) var bibliographyItems: [BibliographyItem] = []
    @Published private(set) var todoItems: [DocumentTodoItem] = []
    /// Git Integration panel — driven by `WorkspaceModel+Git.swift`; nil
    /// until the first refresh reports whether the project is a repository.
    @Published internal(set) var gitStatus: GitStatus?
    @Published internal(set) var gitCommits: [GitCommit] = []
    @Published internal(set) var gitBranches: [String] = []
    @Published internal(set) var gitStashes: [GitStashEntry] = []
    @Published internal(set) var activeLineBlame: String?
    @Published internal(set) var mergeConflictCount = 0
    @Published var gitCommitMessage = ""
    @Published internal(set) var gitBusy = false
    /// Separate spinner for `suggestCommitMessage` — a pi subprocess, not
    /// a git op, so pull/push stay enabled while it runs.
    @Published internal(set) var gitSuggestBusy = false
    @Published internal(set) var gitError: String?
    /// Accept Ours/Theirs waits for this question (R20D-02).
    @Published var gitReplacePrompt: GitReplacePrompt?
    /// Commit rows expanded in the graph → their `git show --name-status`
    /// file lists, fetched lazily and cached per hash.
    @Published internal(set) var gitExpandedCommits: Set<String> = []
    @Published internal(set) var gitCommitFiles: [String: [GitCommitFile]] = [:]
    @Published internal(set) var gitCommitFilesBusy: Set<String> = []
    /// Commit diff covering the editor area (VSCode Source Control style).
    /// While set, the PDF inspector is hidden and its toggles disabled.
    @Published internal(set) var gitDiff: GitDiffSession?
    /// Committed HEAD text for the active document (for editor gutter markers).
    @Published internal(set) var activeGitHeadText: String?
    /// Project-wide \label keys and .bib citation keys feeding the editor's
    /// native completion. Rebuilt on the structure-refresh cadence through
    /// stat-keyed caches — never reparsed per keystroke.
    @Published private(set) var projectLabels: Set<String> = []
    @Published private(set) var citationKeys: Set<String> = []
    /// Undefined references and citations, duplicate labels and bib keys,
    /// and include cycles from the project index — kept apart from
    /// `buildIssues`, which a build clears.
    @Published private(set) var staticIssues: [BuildIssueRecord] = []
    /// ChkTeX/lacheck results, listed last; the next lint run replaces them.
    @Published private(set) var lintIssues: [BuildIssueRecord] = []
    private var lintTask: Task<Void, Never>?
    private var formatTask: Task<Void, Never>?
    /// Optional LanguageTool grammar matches; replaced on each grammar check.
    @Published private(set) var grammarIssues: [BuildIssueRecord] = []
    private var grammarTask: Task<Void, Never>?
    private var bibtexSnapshotCache: [URL: (stamp: FileStamp, snapshot: LanguageFileSnapshot)] = [:]
    /// Monotonic counters so late off-actor structure or TODO scans never overwrite newer state.
    private var structureGeneration: UInt64 = 0
    private var todoGeneration: UInt64 = 0
    /// The last index covered a build root's tree, not the active file alone.
    private var indexedAsProject = false
    /// `\bibitem` keys from the last index.
    private var indexedBibitems: [String] = []
    /// The last structure refresh's index, its root ID and each label's
    /// context, kept for Go to Definition, Rename Label, completion and hover.
    private var languageIndex: (index: ProjectLanguageIndex, root: String, labelDetails: [String: String])?

    /// Build issues followed by static ones, lint results, and grammar matches.
    var allIssues: [BuildIssueRecord] { buildIssues + staticIssues + lintIssues + grammarIssues }

    /// Resolves a build/lint issue's relative path to the canonical project
    /// relative path (matching APFS case-mismatched spellings and symlinks).
    private func canonicalRelativePath(for issueFile: String, root: URL) -> String? {
        let url = root.appendingPathComponent(issueFile).standardizedFileURL
        if let matched = matchingProjectFile(for: url),
           let rel = try? Self.relativePath(for: matched, root: root).rawValue {
            return rel
        }
        if let active = activeDocumentURL?.standardizedFileURL {
            if url == active {
                return try? Self.relativePath(for: active, root: root).rawValue
            }
            var targetStat = stat()
            var activeStat = stat()
            if stat(url.path, &targetStat) == 0, stat(active.path, &activeStat) == 0,
               targetStat.st_dev == activeStat.st_dev, targetStat.st_ino == activeStat.st_ino {
                return try? Self.relativePath(for: active, root: root).rawValue
            }
        }
        return nil
    }

    /// A document's issues that name a line, for the editor's gutter dots and underlines.
    func issues(for url: URL?) -> [BuildIssueRecord] {
        guard let url, let root = projectURL,
              let path = try? Self.relativePath(for: url, root: root).rawValue else { return [] }
        var resolvedCache: [String: String] = [:]
        return allIssues.filter { issue in
            guard (issue.line ?? 0) > 0, let file = issue.file else { return false }
            if file == path { return true }
            let canonical = resolvedCache[file] ?? {
                let found = canonicalRelativePath(for: file, root: root) ?? file
                resolvedCache[file] = found
                return found
            }()
            return canonical == path
        }
    }
    /// Why AI inline completion stopped for this document, shown in the
    /// editor footer; nil while it can run.
    @Published var inlineCompletionNotice: String?
    /// Project macros, environments and packages (every project .tex plus
    /// the active buffer) — feeds command and environment candidates.
    private(set) var projectVocabulary = CompletionVocabulary()

    var capabilityBroker: (any FileCapabilityBroker)?
    var capabilityLease: FileAccessLease?
    var registeredSessions: [DocumentSessionCore.DocumentSession] = [] {
        // A closed or moved session's background editor goes with it.
        didSet {
            guard !backgroundEditors.isEmpty else { return }
            let live = Set(registeredSessions.map(ObjectIdentifier.init))
            for (key, closed) in backgroundEditors where !live.contains(key) {
                backgroundEditors[key] = nil
                // Out of the scroll view it was last mounted in, which SwiftUI
                // may release later than the tab: the text goes with the tab.
                closed.editor.textView.removeFromSuperview()
            }
        }
    }
    /// A rename, a move or its undo is under way. The editor takes no input and a save asked for
    /// from outside waits, so nothing is typed into or written from a session that is about to move.
    @Published private(set) var fileOperationsInFlight = 0
    private var fileOperationWaiters: [CheckedContinuation<Void, Never>] = []
    /// Tools/check-workspace-sidebar.py answers the unsaved-changes prompt here; nil shows the alert.
    var saveChangesChoice: (([String]) -> LocalCloseChoice)?
    /// Tools/check-workspace-sidebar.py acts in the middle of a move: "moved" once the file is at its
    /// new path, "rebinding" just before its tab is rebound.
    var fileOperationProbe: ((String) async -> Void)?
    /// Tools/check-multifile-project.py holds a watcher's disk read here, after it read `url`.
    var diskReadProbe: ((URL) async -> Void)?
    /// Tools/check-multifile-project.py holds a build here, just before it saves open documents.
    var buildSaveProbe: (() async -> Void)?
    /// Tools/check-multifile-project.py receives save and document failures here; nil shows the alert.
    var failureAlertProbe: ((String) -> Void)?
    private var fileWatchers: [URL: DispatchSourceFileSystemObject] = [:]
    /// The file state at the last PROCESSED event (and at watcher start) per watched URL — see `fileChangedOnDisk`.
    private var watchedFileStates: [URL: WatchedFileState] = [:]
    private var pendingDiskChecks: [URL: Task<Void, Never>] = [:]
    /// The newest disk check of each file; an older one whose read finishes
    /// later applies nothing (MAC-10).
    private var diskReads: [URL: UUID] = [:]
    /// Newest queued write per document; the next write chains onto it so
    /// a file's saves can never overlap or reorder. A finished write leaves
    /// unless a newer one replaced it, so its snapshot text is not retained.
    private var pendingWrites: [URL: Task<SessionWriteResult, Never>] = [:]
    /// Documents whose write task is still held; Tools/check-multifile-project.py
    /// checks that it drains.
    var heldWriteCount: Int { pendingWrites.count }
    /// Writes queued or in flight — quit and teardown drain them first.
    private var pendingWriteCount = 0

    func waitForPendingWrite(for url: URL) async {
        _ = await pendingWrites[url.standardizedFileURL]?.value
    }
    /// Hash of the text the newest write puts on disk, recorded before the
    /// write starts so `processDiskChange` can tell our own rename from an
    /// external edit. Cleared when the document closes.
    var lastOwnWrite: [URL: DiskContentHash] = [:]
    private var selectionObserver: NSObjectProtocol?

    init() {
        let executor = WorkspaceBuildExecutor()
        buildExecutor = executor
        buildOrchestrator = BuildOrchestrator(executor: executor)
        // objectWillChange fires inside the setter, so the sync is deferred
        // one hop to read the stored value — covers Settings edits and
        // settings imports (reload()) alike.
        liveSettingsObserver = settings.objectWillChange.sink { [weak self] _ in
            Task { @MainActor in
                guard let self else { return }
                self.syncLiveScheduler()
                // R10M-04: the engine setting and the fallback command pick the exact preview's engine.
                self.refreshEquationPreviewProfile()
                // A new completion model clears its "off" notice at once.
                self.completion?.followModel(self.settings.aiAutocompletionModel.trimmingCharacters(in: .whitespacesAndNewlines))
            }
        }
        loadRecents()
    }

    var hasProject: Bool { projectURL != nil }

    // MARK: - Window routing

    /// The window hosting this workspace — set by `WorkspaceWindow` so a
    /// Finder open routed here can bring it forward.
    private var windowCloseDelegate: SaveChangesCloseGate?
    var isPromptingSave: Bool { windowCloseDelegate?.isPrompting ?? false }
    weak var window: NSWindow? {
        didSet {
            // Weak + non-published: publish the attachment so the menu's
            // Close gate re-evaluates — deferred one actor turn because
            // WindowReader calls this inside SwiftUI's view update.
            if oldValue !== window {
                windowCloseDelegate?.restore()
                windowCloseDelegate = nil
                syncWindowCloseDelegate()
                Task { @MainActor [weak self] in self?.objectWillChange.send() }
            }
            window?.title = projectURL?.lastPathComponent ?? AppIdentity.current.appName
            window?.subtitle = remote?.statusText ?? ""
            // Startup always presents Open; native restoration must not
            // recreate a workspace from a previously closed window.
            window?.isRestorable = false
            // A routed open may have asked for fronting before the native
            // window existed — finish the job on attachment.
            if presentOnAttach, window != nil { present() }
        }
    }
    private func syncWindowCloseDelegate() {
        guard let window, hasProject else {
            windowCloseDelegate?.restore()
            windowCloseDelegate = nil
            return
        }
        guard windowCloseDelegate == nil else { return }
        let gate = SaveChangesCloseGate(
            shouldPrompt: { [weak self] in self?.hasProject == true },
            allowsImmediateClose: { PitexAppDelegate.terminationIsInFlight },
            confirm: { [weak self] in
                guard let self else { return false }
                return await self.close() != nil
            }
        )
        gate.attach(to: window)
        windowCloseDelegate = gate
    }

    /// Set by `present()` while no NSWindow is attached yet (a window just
    /// created by `openWindow(value:)`); consumed by the assignment above.
    private var presentOnAttach = false

    /// Brings this workspace's window and the app forward. An open event
    /// can arrive while the app is inactive — ordering a window front
    /// alone then leaves it behind the frontmost app until a Dock click.
    func present() {
        guard let window else {
            presentOnAttach = true
            return
        }
        presentOnAttach = false
        NSApp.unhide(nil)
        NSApp.activate()
        if window.isMiniaturized { window.deminiaturize(nil) }
        window.makeKeyAndOrderFront(nil)
    }

    /// True when `url` is this window's project folder or lies inside it.
    func owns(_ url: URL) -> Bool {
        guard let root = projectURL?.standardizedFileURL.path else { return false }
        let path = url.standardizedFileURL.path
        return path == root || path.hasPrefix(root.hasSuffix("/") ? root : root + "/")
    }

    /// An empty window (nothing open, nothing loading, not claimed by an
    /// open that has not started loading) takes the next open.
    var acceptsNewProject: Bool {
        if case .loading = phase { return false }
        return !hasProject && !openClaimed
    }

    /// Set by `claimAndOpen` until its open reaches `.loading`.
    private var openClaimed = false
    /// R6BM-51: minted on every `open(_:)` before awaiting `close()` so two
    /// concurrent opens joining one close never interleave publication.
    private var openRequestID: UUID?
    /// R6BM-50: bumped on every folder scan and inventory mutation so an older
    /// detached scan never overwrites a newer listing or drops a just-created file.
    private var folderScanGeneration: UInt64 = 0
    private var inventoryWalk: Task<Void, Never>?
    private var inventoryWalkAgain = false

    /// Opens `url` here, claiming the window at once: a batch of routed
    /// opens delivered together cannot pick this window again before its
    /// open has begun loading.
    func claimAndOpen(_ url: URL) {
        openClaimed = true
        Task { await open(url) }
    }

    /// This window's unsaved buffers, for the crash-recovery copies.
    func unsavedBuffers() async -> [RecoveredBuffer] {
        guard let root = projectURL else { return [] }
        var buffers: [RecoveredBuffer] = []
        for session in registeredSessions {
            if let buffer = await RecoveredBuffer(root: root, session: session) {
                buffers.append(buffer)
            }
        }
        return buffers
    }

    /// The buffers the last `restore` found no file for (R20D-19).
    private var unplacedDrafts: [RecoveredBuffer] = []

    private var unplacedDraftsNotice: String? {
        unplacedDrafts.isEmpty ? nil : String(format: String(localized: "recovery.unplaced_notice"),
                                              unplacedDrafts.map(\.path).joined(separator: ", "))
    }

    /// Opens the buffers' project and puts each recovered text back as an
    /// unsaved edit; returns the ones restored. The baseline is the disk
    /// text each copy was based on, so a file changed since then saves as a
    /// conflict instead of being overwritten. Copies whose file is gone are
    /// named in the sidebar's notice, never in a dialog: `saveUnplacedDrafts` asks.
    func restore(_ buffers: [RecoveredBuffer]) async -> [RecoveredBuffer] {
        unplacedDrafts = []
        guard let first = buffers.first else { return [] }
        await open(URL(fileURLWithPath: first.root))
        var isReady = false
        if case .ready = phase { isReady = true }
        // A project that did not open (its device is offline) can still hold the file.
        unplacedDrafts = RecoveredBuffer.unplaced(buffers) {
            isReady ? matchingProjectFile(for: $0) != nil : FileManager.default.fileExists(atPath: $0.path)
        }
        if let note = unplacedDraftsNotice {
            workspaceOperationNotice = [workspaceOperationNotice, note].compactMap { $0 }.joined(separator: " ")
        }
        guard isReady, let root = projectURL else { return [] }
        let generation = projectGeneration
        var restored: [RecoveredBuffer] = []
        var seen: Set<String> = []
        // Newest first: older copies of a file stay on disk for later.
        for buffer in buffers where seen.insert(buffer.path).inserted {
            // By the file itself: a copy made below a mirror's root names it from its own folder.
            guard let url = matchingProjectFile(for: buffer.url),
                  let path = try? Self.relativePath(for: url, root: root) else { continue }
            if url != activeDocumentURL { await activateDocument(url) }
            guard activeDocumentURL == url, projectURL == root,
                  let session = registeredSessions.first(where: { $0.path == path }) else { continue }
            let current = await session.snapshot()
            // Bytes, not `==`: a draft that only changed Unicode normalization is still unsaved.
            guard !current.text.sameUTF8(buffer.text) else {
                restored.append(buffer) // the disk already holds it
                continue
            }
            // Edited here since it opened: never replace that typing.
            guard current.saveState == .clean else { continue }
            guard let updated = try? await session.apply(
                .resolveConflict(text: buffer.text, diskBaselineHash: buffer.diskBaselineHash),
                expectedRevision: current.revision
            ) else { continue }
            publishSessionSnapshot(updated, from: generation)
            await refreshEditors(showing: url)
            restored.append(buffer)
        }
        return restored
    }

    /// Asks where to save each text `restore` found no file for. Only a text
    /// that was saved leaves the recovery folder; the others are offered again.
    func saveUnplacedDrafts() async {
        guard let first = unplacedDrafts.first else { return }
        let alert = NSAlert()
        alert.messageText = String(localized: "recovery.unplaced_title")
        alert.informativeText = String(format: String(localized: "recovery.unplaced_detail"),
                                       first.root, unplacedDrafts.map(\.path).joined(separator: "\n"))
        alert.addButton(withTitle: String(localized: "command.save_as"))
        alert.addButton(withTitle: String(localized: "recovery.later"))
        guard alert.runModal() == .alertFirstButtonReturn else { return }
        let shownNotice = unplacedDraftsNotice
        for draft in unplacedDrafts {
            let panel = NSSavePanel()
            panel.message = draft.url.path
            panel.nameFieldStringValue = draft.url.lastPathComponent
            if remote == nil, let projectURL { panel.directoryURL = projectURL }
            guard panel.runModal() == .OK, let url = panel.url else { continue }
            let current = remote
            let path = projectURL.flatMap { Self.saveAsRelativePath(for: url, root: $0) }
            do {
                // As in `saveAs`: a file in an SSH project must also reach the device.
                if let current, let path {
                    try await current.sync.validateSaveAs(path.rawValue, byteCount: draft.text.utf8.count)
                    guard remote?.instanceID == current.instanceID else { return }
                }
                await MirrorWrites.shared.enter()
                defer { MirrorWrites.shared.leave() }
                try Self.saveAsDocument(text: draft.text, to: url)
            } catch {
                NSAlert(error: error).runModal()
                continue
            }
            try? draft.discard()
            unplacedDrafts.removeAll { $0 == draft }
            if let path {
                await rescanProjectNow()
                if let current { await uploadSavedAs(path.rawValue, text: draft.text, in: current) }
            }
        }
        if workspaceOperationNotice == shownNotice { workspaceOperationNotice = unplacedDraftsNotice }
    }

    /// Resolves `url` against `projectFiles` by exact match first, then by
    /// canonical symlink/filesystem identity (R6BM-53) so a normalizing volume
    /// returning NFD spellings still matches an NFC URL.
    func matchingProjectFile(for url: URL) -> URL? {
        let standardized = url.standardizedFileURL
        if projectFiles.contains(standardized) { return standardized }
        let resolved = standardized.resolvingSymlinksInPath()
        if let exact = projectFile(resolvedTo: resolved) { return exact }
        var targetStat = stat()
        guard stat(standardized.path, &targetStat) == 0 else { return nil }
        return projectFiles.first { candidate in
            var candidateStat = stat()
            return stat(candidate.path, &candidateStat) == 0
                && candidateStat.st_dev == targetStat.st_dev
                && candidateStat.st_ino == targetStat.st_ino
        }
    }

    /// Reconciles open tab URLs and `activeDocumentURL` against a fresh
    /// `projectFiles` inventory so normalizing volumes do not drop renamed tabs.
    private func reconcileOpenURLsWithInventory() {
        var remapped: [URL] = []
        for url in openDocuments {
            let canonical = matchingProjectFile(for: url) ?? url
            if !remapped.contains(canonical) { remapped.append(canonical) }
        }
        if remapped != openDocuments { openDocuments = remapped }
        if let active = activeDocumentURL, !projectFiles.contains(active),
           let canonical = matchingProjectFile(for: active) {
            activeDocumentURL = canonical
        }
    }

    /// Brings this window forward and shows `url` — a file of its project
    /// activates like a sidebar click; a folder just focuses the window.
    func reveal(_ url: URL) {
        present()
        let url = url.standardizedFileURL
        if let match = matchingProjectFile(for: url) {
            Task { await activateDocument(match) }
        } else if owns(url), Self.isSourceFile(url) {
            // R6M-89: a file created inside the open project outside the app
            // belongs to this window — rescan and activate instead of re-rooting.
            Task { @MainActor in
                await rescanProjectNow()
                if let match = matchingProjectFile(for: url) {
                    await activateDocument(match)
                }
            }
        } else if Self.isSourceFile(url) {
            Task { await open(url) }
        }
    }
    var canSave: Bool {
        guard !isClosing, capabilityLease?.access == .readWrite,
              let snapshot = documentSnapshot, snapshot.saveState != .conflicted else { return false }
        // A clean mirror may contain Assistant/disk edits not uploaded yet;
        // pending keystrokes in the editor buffer may not have flushed yet.
        return remote != nil || snapshot.saveState == .dirty || environment?.editor.hasPendingChanges == true
    }
    var saveUnavailableReason: String? {
        guard let snapshot = documentSnapshot else { return "No document is open." }
        if snapshot.saveState == .conflicted {
            return "The file changed on disk. Resolve the conflict before saving."
        }
        if snapshot.saveState == .clean && remote == nil && environment?.editor.hasPendingChanges != true {
            return "The document has no unsaved changes."
        }
        if capabilityLease?.access != .readWrite { return "This project was opened read-only." }
        return nil
    }
    var buildUnavailableReason: String? {
        if isBuilding || canBuild { return nil }
        if let buildTargetMessage { return buildTargetMessage }
        if case let .unavailable(reason) = buildState { return reason }
        return "Open a project with a .tex source before building."
    }
    var canBuild: Bool {
        // A newly edited root directive is resolved again when Build is
        // pressed, so an unresolved target must not leave this button stuck.
        if case .ready = phase { return true }
        return false
    }

    func presentOpenPanel() {
        let panel = NSOpenPanel()
        panel.title = String(localized: "workspace.open_panel_title")
        panel.prompt = String(localized: "workspace.open")
        panel.canChooseDirectories = true
        panel.canChooseFiles = true
        panel.allowsMultipleSelection = false
        panel.allowedContentTypes = ["tex", "bib", "md", "markdown"]
            .compactMap { UTType(filenameExtension: $0) }
        guard panel.runModal() == .OK, let url = panel.url else { return }
        WorkspaceWindows.route(url, from: self)
    }

    // MARK: - Detached preview

    /// The popped-out preview's window while `previewDetached` — a plain
    /// NSWindow (not a scene), so it never registers as a workspace and
    /// keeps rendering this model's retainedPDF/SyncTeX state.
    private(set) var detachedPreviewWindow: NSWindow?
    /// Held strongly while the window lives — NSWindow.delegate is weak.
    private var detachedPreviewDelegate: DetachedPreviewWindowDelegate?
    /// While true the inspector column renders nothing: the detached
    /// window is the pane's single renderer.
    @Published private(set) var previewDetached = false

    /// Moves the preview pane into its own window over the same model —
    /// build output, SyncTeX forward/inverse and markdown all keep working
    /// because the detached `Preview` observes this same instance.
    func detachPreview() {
        guard detachedPreviewWindow == nil else { return }
        let delegate = DetachedPreviewWindowDelegate(workspace: self)
        let window = DetachedPreviewWindow(
            contentRect: NSRect(x: 0, y: 0, width: 560, height: 760),
            styleMask: [.titled, .closable, .miniaturizable, .resizable],
            backing: .buffered, defer: false
        )
        window.isReleasedWhenClosed = false
        window.contentMinSize = NSSize(width: 320, height: 360)
        window.title = String(localized: "preview.title")
        window.delegate = delegate
        // Publishes the owning workspace to focused-scene commands as a
        // fallback; the key-window lookup in AppCommands is what routes
        // them for this plain NSWindow today.
        window.contentView = NSHostingView(
            rootView: Preview(workspace: self, detached: true).focusedSceneObject(self)
        )
        detachedPreviewWindow = window
        detachedPreviewDelegate = delegate
        previewDetached = true
        window.makeKeyAndOrderFront(nil)
    }

    /// Returns the preview to the inspector — also ⌘W's behaviour while
    /// the detached window is key, so the shortcut can't kill the project.
    func attachPreview() {
        closeDetachedPreview()
    }

    /// The detached window closed (its traffic-light button) — the pane
    /// reattaches in the inspector.
    func detachedPreviewDidClose(_ window: NSWindow) {
        guard window === detachedPreviewWindow else { return }
        detachedPreviewWindow = nil
        detachedPreviewDelegate = nil
        previewDetached = false
        // The closed window can outlive this call through AppKit — drop
        // its view so it can't retain the preview's workspace/observers.
        window.delegate = nil
        window.contentView = nil
    }

    /// Tears the detached window down; idempotent — the window cannot
    /// outlive the model it renders (also runs on workspace close()).
    private func closeDetachedPreview() {
        let window = detachedPreviewWindow
        detachedPreviewWindow = nil
        detachedPreviewDelegate = nil
        previewDetached = false
        // Cleared before close() so windowWillClose's callback no-ops and
        // a retained window can't keep the preview's observers alive.
        window?.delegate = nil
        window?.contentView = nil
        window?.close()
    }

    /// Sidebar/footer/menu inspector toggle: while the pane lives in its
    /// own window the toggle reattaches it — flipping a hidden inline
    /// pane would do nothing the user can see.
    func toggleInspectorPane() {
        if previewDetached { attachPreview() } else { inspectorVisible.toggle() }
    }

    /// File → Close / ⌘W. While the detached preview is key it only
    /// reattaches the pane. Otherwise it closes the active tab (else, while
    /// the tab bar is showing, a tab whose file left the project); with no
    /// tab to close it closes the project, and an empty window closes itself.
    func performCloseCommand() {
        // The error page hides the tab bar, so there the key leaves the project.
        let leftoverTab: URL? = if case .ready = phase { openDocuments.first } else { nil }
        if let detached = detachedPreviewWindow, detached === NSApp.keyWindow {
            attachPreview()
        } else if let url = activeDocumentURL ?? leftoverTab {
            Task { await closeDocument(url) }
        } else {
            performCloseProjectCommand()
        }
    }

    /// File → Close Project / ⇧⌘W.
    func performCloseProjectCommand() {
        if hasProject {
            Task { await close() }
        } else {
            window?.performClose(nil)
        }
    }

    /// ⇧⌘] / ⇧⌘[ — the next or previous tab, wrapping around.
    func activateAdjacentDocument(offset: Int) {
        guard let url = Self.adjacentDocument(in: openDocuments, from: activeDocumentURL, offset: offset) else { return }
        Task { await activateDocument(url) }
    }

    nonisolated static func adjacentDocument(in open: [URL], from active: URL?, offset: Int) -> URL? {
        guard let active, let index = open.firstIndex(of: active), open.count > 1 else { return nil }
        return open[((index + offset) % open.count + open.count) % open.count]
    }

    /// ⇧⌘T — reopens the most recently closed tab that still exists.
    func reopenClosedDocument() {
        while let url = closedDocuments.popLast() {
            guard projectFiles.contains(url), !openDocuments.contains(url) else { continue }
            Task { await activateDocument(url) }
            return
        }
    }

    var canReopenClosedDocument: Bool { !closedDocuments.isEmpty }

    func isUnsaved(_ url: URL) -> Bool {
        guard let root = projectURL, let path = try? Self.relativePath(for: url, root: root) else { return false }
        return unsavedPaths.contains(path.rawValue)
    }

    func noteSaveState(_ snapshot: DocumentSessionCore.DocumentSnapshot) {
        let path = snapshot.path.rawValue
        if snapshot.saveState == .clean {
            if unsavedPaths.contains(path) { unsavedPaths.remove(path) }
        } else if !unsavedPaths.contains(path) {
            unsavedPaths.insert(path)
        }
        // Prune autosave timers for sessions that were replaced or closed (R6M-62).
        let liveIDs = Set(registeredSessions.map(\.instanceID))
        for key in autosaveTasks.keys where !liveIDs.contains(key) {
            autosaveTasks.removeValue(forKey: key)?.cancel()
        }
        autosaveFailedContent = autosaveFailedContent.filter { liveIDs.contains($0.key) }
        // If a carried/moved dirty session has no autosave timer yet, arm one.
        if snapshot.saveState == .dirty,
           let session = registeredSessions.first(where: { $0.path == snapshot.path }),
           autosaveTasks[session.instanceID] == nil {
            scheduleAutosave(for: session, snapshot: snapshot)
        }
    }

    /// A moved file's session left `path`: its dot goes with it.
    func forgetSaveState(ofPath path: String) {
        if unsavedPaths.contains(path) { unsavedPaths.remove(path) }
    }

    // MARK: - Recents & file operations

    private static let recentsKey = "pitex.pref.workspace.recentDocuments"

    private func recordRecent(_ url: URL) {
        recentDocuments.removeAll { $0 == url }
        recentDocuments.insert(url, at: 0)
        if recentDocuments.count > 10 { recentDocuments = Array(recentDocuments.prefix(10)) }
        UserDefaults.standard.set(recentDocuments.map(\.path), forKey: Self.recentsKey)
    }

    func loadRecents() {
        recentDocuments = (UserDefaults.standard.stringArray(forKey: Self.recentsKey) ?? [])
            .map { URL(fileURLWithPath: $0) }
    }

    func clearRecents() {
        recentDocuments = []
        UserDefaults.standard.removeObject(forKey: Self.recentsKey)
    }

    /// File → New: creates an untitled document inside the open project
    /// and opens it — `untitled.<ext>` in the format's own sequence, so
    /// .bib/.md don't share the .tex counter. Without a project this is a
    /// no-op.
    func createDocument(_ format: NewDocumentFormat = .latex) async {
        guard !isClosing, let root = projectURL, ensureWritableProject() else { return }
        // Name choice and write as one step against a remote sync commit.
        await MirrorWrites.shared.enter()
        let url = ProjectTemplate.untitledURL(in: root, fileExtension: format.fileExtension)
        // Expects no file: one that appeared at the chosen name since is never replaced.
        let saved = FoundationAtomicDocumentStore().save(text: format.initialText, to: url, expectedBaselineHash: nil, inside: root)
        let written = Result {
            guard case .saved? = saved else { throw CocoaError(.fileWriteUnknown, userInfo: [NSFilePathErrorKey: url.path]) }
        }
        MirrorWrites.shared.leave()
        do {
            try written.get()
            if !projectFiles.contains(url) {
                folderScanGeneration &+= 1
                projectFiles.append(url)
                projectFiles.sort { $0.path.localizedStandardCompare($1.path) == .orderedAscending }
            }
            await activateDocument(url)
        } catch {
            showDocumentFailure(String(localized: "document.create_failed"), error)
        }
    }

    /// The bundled `Templates` folder resource (one folder per template).
    private static var templatesRoot: URL? {
        Bundle.main.resourceURL?.appendingPathComponent("Templates", isDirectory: true)
    }

    /// File → New Document → From Template: the template's main file as the
    /// next untitled .tex plus the companions the project lacks; the rescan
    /// lists new folders such as `chapters/`.
    func createDocument(from template: ProjectTemplate) async {
        guard !isClosing, let root = projectURL, let templates = Self.templatesRoot, ensureWritableProject() else { return }
        await MirrorWrites.shared.enter()
        let written = Result { try template.addDocument(templatesRoot: templates, into: root) }
        MirrorWrites.shared.leave()
        do {
            let urls = try written.get()
            await rescanProjectNow()
            await activateDocument(urls[0])
        } catch {
            showDocumentFailure(String(localized: "document.create_failed"), error)
        }
    }

    /// File → New Project from Template: a save panel names the new folder;
    /// the template is written there and opened as the project, `main.tex`
    /// active.
    func presentNewProject(from template: ProjectTemplate) {
        guard let templates = Self.templatesRoot else { return }
        let panel = NSSavePanel()
        panel.title = String(localized: "command.new_project_from_template")
        panel.nameFieldStringValue = template.rawValue
        panel.canCreateDirectories = true
        guard panel.runModal() == .OK, let folder = panel.url else { return }
        do {
            _ = try template.createProject(templatesRoot: templates, at: folder)
            WorkspaceWindows.route(folder, from: self, asNewProject: true)
        } catch {
            NSAlert(error: error).runModal()
        }
    }

    /// File → Save As…: writes the active document to a chosen path. When the
    /// destination lives inside the project it becomes the active document,
    /// and on SSH it alone is uploaded: the original keeps its text on the
    /// device and its unsaved edits in its tab (R12M-01).
    func saveAs() async {
        guard !isClosing, documentSnapshot != nil else { return }
        let context = projectGeneration
        // Save As copies the document it was chosen for, even if another tab is shown by the time the panel closes.
        let origin = RequestOrigin(generation: context, snapshot: documentSnapshot)
        let editor = environment?.editor
        await editor?.flushPendingChanges()
        guard origin.matches(generation: projectGeneration, snapshot: documentSnapshot), !isClosing else { return }
        let panel = NSSavePanel()
        panel.nameFieldStringValue = activeDocumentURL?.lastPathComponent ?? "document.tex"
        panel.allowedContentTypes = ["tex", "bib", "md", "markdown"]
            .compactMap { UTType(filenameExtension: $0) }
        guard panel.runModal() == .OK, let url = panel.url else { return }
        await editor?.flushPendingChanges()
        guard origin.matches(generation: projectGeneration, snapshot: documentSnapshot), !isClosing,
              var snapshot = documentSnapshot else { return }
        let current = remote
        var path = projectURL.flatMap { Self.saveAsRelativePath(for: url, root: $0) }
        // On a case-insensitive local volume (APFS), saving `main.tex` as `Main.tex`
        // targets the active file itself and must go through `persistDirtySessions`.
        // On SSH, keep the chosen spelling so `validateSaveAs` rejects case clashes.
        if current == nil, let root = projectURL, let candidate = path,
           candidate != snapshot.path,
           Self.saveAsTargetsPath(candidate.rawValue, matching: snapshot.path.rawValue, root: root) {
            path = snapshot.path
        }
        let targetURL = (projectURL != nil && path != nil)
            ? projectURL!.appendingPathComponent(path!.rawValue).standardizedFileURL
            : url
        if path != nil, capabilityLease?.access != .readWrite {
            showSaveFailure(Self.readOnlyProblem(targetURL.path))
            return
        }
        if let current {
            guard let path else {
                showRemoteSaveFailure("Choose a destination inside the SSH project.")
                return
            }
            do {
                try await current.sync.validateSaveAs(path.rawValue, byteCount: snapshot.text.utf8.count)
            } catch {
                if projectGeneration == context { showRemoteSaveFailure(error.localizedDescription) }
                return
            }
            await editor?.flushPendingChanges()
            guard origin.matches(generation: projectGeneration, snapshot: documentSnapshot), !isClosing,
                  let refreshed = documentSnapshot else { return }
            if refreshed.text.utf8.count >= RemoteSyncRules.maximumFileSize {
                showRemoteSaveFailure("Cannot save \(path.rawValue) to \(current.deviceName). Choose a regular file smaller than 50 MB outside excluded folders.")
                return
            }
            snapshot = refreshed
        }
        if let path {
            if path == snapshot.path {
                if let problem = await persistDirtySessions(onlyPaths: [snapshot.path.rawValue]) {
                    showSaveFailure(problem)
                } else if let current {
                    guard projectGeneration == context, !isClosing else { return }
                    if let savedText = try? Self.readExactUTF8BytesPreservingBOM(targetURL) {
                        snapshot = Self.snapshotWithText(savedText, from: snapshot)
                    }
                    await uploadSavedAs(path.rawValue, text: snapshot.text, in: current)
                } else if projectGeneration == context {
                    refreshGit()
                    equationPreview?.refreshExternalFiles()
                }
                return
            }
            if let root = projectURL {
                guard await confirmAndCloseSaveAsTarget(path, excluding: snapshot.path, root: root, context: context) else { return }
                await editor?.flushPendingChanges()
                guard origin.matches(generation: projectGeneration, snapshot: documentSnapshot), !isClosing,
                      let refreshed = documentSnapshot else { return }
                if let current, refreshed.text.utf8.count >= RemoteSyncRules.maximumFileSize {
                    showRemoteSaveFailure("Cannot save \(path.rawValue) to \(current.deviceName). Choose a regular file smaller than 50 MB outside excluded folders.")
                    return
                }
                snapshot = refreshed
            }
        }
        do {
            await MirrorWrites.shared.enter()
            guard projectGeneration == context, !isClosing else {
                MirrorWrites.shared.leave()
                return
            }
            let written: Result<Void, Error>
            var existingInfo = stat()
            if path == nil && lstat(targetURL.path, &existingInfo) != 0 && errno == ENOENT {
                written = Result { try snapshot.text.write(to: targetURL, atomically: true, encoding: .utf8) }
            } else {
                written = Result { try Self.saveAsDocument(text: snapshot.text, to: targetURL) }
            }
            let persistedText: String? = (try? written.get()) != nil && path != nil && current != nil
                ? (try? Self.readExactUTF8BytesPreservingBOM(targetURL))
                : nil
            MirrorWrites.shared.leave()
            try written.get()
            if let persistedText {
                snapshot = Self.snapshotWithText(persistedText, from: snapshot)
            }
            if let path {
                if matchingProjectFile(for: targetURL) == nil {
                    folderScanGeneration &+= 1
                    projectFiles.append(targetURL)
                    projectFiles.sort { $0.path.localizedStandardCompare($1.path) == .orderedAscending }
                }
                await activateDocument(targetURL)
                if let current {
                    await uploadSavedAs(path.rawValue, text: snapshot.text, in: current)
                } else if projectGeneration == context {
                    refreshGit()
                }
            }
        } catch {
            guard projectGeneration == context else { return }
            showDocumentFailure(String(format: String(localized: "document.save_as_failed"), targetURL.lastPathComponent), error)
        }
    }

    /// Resolves symlinks on the project root and destination parent directory
    /// without resolving a symlinked leaf file itself, so Save As inside a
    /// symlinked project path succeeds while preserving symlink-file targets.
    private nonisolated static func saveAsRelativePath(for url: URL, root: URL) -> NormalizedRelativePath? {
        if let direct = try? relativePath(for: url, root: root) { return direct }
        let standardized = url.standardizedFileURL
        let parent = standardized.deletingLastPathComponent().resolvingSymlinksInPath().standardizedFileURL
        let candidate = parent.appendingPathComponent(standardized.lastPathComponent).standardizedFileURL
        return try? relativePath(for: candidate, root: root.resolvingSymlinksInPath().standardizedFileURL)
    }

    /// True when two project-relative file paths refer to the same file on the
    /// project volume (Unicode normalization and volume case-folding aware).
    private nonisolated static func saveAsTargetsPath(_ candidate: String, matching target: String, root: URL) -> Bool {
        let volumeCaseSensitive = (try? root.resolvingSymlinksInPath()
            .resourceValues(forKeys: [.volumeSupportsCaseSensitiveNamesKey]))?
            .volumeSupportsCaseSensitiveNames
        let caseInsensitive = volumeCaseSensitive == false
        if WorkspacePathRules.isPath(candidate, coveredBy: [target], caseInsensitive: caseInsensitive),
           WorkspacePathRules.isPath(target, coveredBy: [candidate], caseInsensitive: caseInsensitive) {
            return true
        }
        let candidateComponents = WorkspacePathRules.normalizedComponents(candidate)
        let targetComponents = WorkspacePathRules.normalizedComponents(target)
        guard !candidateComponents.isEmpty, !targetComponents.isEmpty else { return false }
        let candidateURL = candidateComponents.reduce(root) { $0.appendingPathComponent($1) }
        let targetURL = targetComponents.reduce(root) { $0.appendingPathComponent($1) }
        // In-project leaf symlinks resolve to the same target file identity.
        if let resolvedCandidate = try? FileStamp.of(candidateURL, followingLinks: true),
           let resolvedTarget = try? FileStamp.of(targetURL, followingLinks: true),
           resolvedCandidate.identity == resolvedTarget.identity {
            return true
        }
        guard candidateComponents.count == targetComponents.count else { return false }
        guard let candidateStamp = try? FileStamp.of(candidateURL, followingLinks: false),
              let targetStamp = try? FileStamp.of(targetURL, followingLinks: false),
              candidateStamp.identity == targetStamp.identity,
              let candidateParent = try? FileStamp.of(candidateURL.deletingLastPathComponent(), followingLinks: false),
              let targetParent = try? FileStamp.of(targetURL.deletingLastPathComponent(), followingLinks: false),
              candidateParent.identity == targetParent.identity else { return false }
        let candidateName = candidateURL.lastPathComponent.precomposedStringWithCanonicalMapping
        let targetName = targetURL.lastPathComponent.precomposedStringWithCanonicalMapping
        return volumeCaseSensitive == true
            ? candidateName == targetName
            : candidateName.compare(targetName, options: .caseInsensitive) == .orderedSame
    }

    /// Prompts and closes any other open document at the Save As destination
    /// before overwriting it on disk. Never closes `sourcePath` or the active tab.
    private func confirmAndCloseSaveAsTarget(
        _ path: NormalizedRelativePath,
        excluding sourcePath: NormalizedRelativePath,
        root: URL,
        context: UUID
    ) async -> Bool {
        var affected: [URL] = []
        var seen: Set<URL> = []
        for url in openDocuments {
            guard url.standardizedFileURL != activeDocumentURL?.standardizedFileURL,
                  let rel = Self.saveAsRelativePath(for: url, root: root),
                  rel != sourcePath,
                  !Self.saveAsTargetsPath(rel.rawValue, matching: sourcePath.rawValue, root: root),
                  Self.saveAsTargetsPath(rel.rawValue, matching: path.rawValue, root: root) else { continue }
            let standardized = url.standardizedFileURL
            if seen.insert(standardized).inserted { affected.append(url) }
        }
        for session in registeredSessions {
            let rel = session.path
            guard rel != sourcePath,
                  !Self.saveAsTargetsPath(rel.rawValue, matching: sourcePath.rawValue, root: root),
                  Self.saveAsTargetsPath(rel.rawValue, matching: path.rawValue, root: root) else { continue }
            let url = root.appendingPathComponent(rel.rawValue).standardizedFileURL
            guard url != activeDocumentURL?.standardizedFileURL else { continue }
            if seen.insert(url).inserted { affected.append(url) }
        }
        guard !affected.isEmpty else { return true }
        await flushEditors()
        guard projectGeneration == context, projectURL == root, !isClosing else { return false }
        // Refuse Save As over another open tab with unsaved changes or a conflict:
        // offering Save/Keep Mine here would immediately overwrite the just-saved file.
        for session in registeredSessions {
            let s = await session.snapshot()
            guard s.path != sourcePath,
                  !Self.saveAsTargetsPath(s.path.rawValue, matching: sourcePath.rawValue, root: root),
                  Self.saveAsTargetsPath(s.path.rawValue, matching: path.rawValue, root: root) else { continue }
            if s.saveState != .clean {
                let message = "The file \(s.path.rawValue) has unsaved changes. Save or close it before replacing it."
                if remote != nil {
                    showRemoteSaveFailure(message)
                } else {
                    showSaveFailure(message)
                }
                return false
            }
        }
        guard projectGeneration == context, projectURL == root, !isClosing else {
            resumeAutosaves()
            return false
        }
        for url in affected {
            guard url.standardizedFileURL != activeDocumentURL?.standardizedFileURL else { continue }
            retireSession(for: url)
            await closePanes(showing: url)
            stopWatcher(for: url)
            await waitForPendingWrite(for: url)
            lastOwnWrite[url.standardizedFileURL] = nil
            let rel = Self.saveAsRelativePath(for: url, root: root)
            if let index = registeredSessions.firstIndex(where: { session in
                guard let rel else { return false }
                return session.path == rel
            }) {
                let session = registeredSessions.remove(at: index)
                autosaveTasks.removeValue(forKey: session.instanceID)?.cancel()
                session.retire()
                _ = try? await registry.close(projectRoot: root, session: session)
                BufferRecovery.record()
            }
            openDocuments.removeAll { $0.standardizedFileURL == url.standardizedFileURL }
            if let rel { forgetSaveState(ofPath: rel.rawValue) }
            requestEmbeddedPreviewFlush()
            editorViewStates.removeValue(forKey: url.standardizedFileURL)
            paneLayout.remove(url)
        }
        resumeAutosaves()
        return true
    }

    private nonisolated static func saveAsDocument(text: String, to url: URL) throws {
        let store = FoundationAtomicDocumentStore()
        let isLink = (try? FileManager.default.destinationOfSymbolicLink(atPath: url.path)) != nil
        let target = isLink ? url.resolvingSymlinksInPath() : url
        let expectedBaseline = (try? RegularFile.read(target)).map { DiskContentHash.hashing($0) }
        switch store.save(text: text, to: url, expectedBaselineHash: expectedBaseline) {
        case .saved:
            return
        case let .permissionFailure(path):
            throw CocoaError(.fileWriteNoPermission, userInfo: [NSFilePathErrorKey: path])
        case .staleBaseline:
            throw NSError(
                domain: NSCocoaErrorDomain,
                code: CocoaError.fileWriteUnknown.rawValue,
                userInfo: [
                    NSFilePathErrorKey: url.path,
                    NSLocalizedDescriptionKey: "The file \(url.lastPathComponent) changed on disk while saving.",
                ]
            )
        case let .interruptedWrite(path):
            throw WorkspaceOpenError.saveInterrupted(path)
        }
    }

    private nonisolated static func snapshotWithText(
        _ text: String,
        from snapshot: DocumentSessionCore.DocumentSnapshot
    ) -> DocumentSessionCore.DocumentSnapshot {
        DocumentSessionCore.DocumentSnapshot(
            documentID: snapshot.documentID,
            path: snapshot.path,
            revision: snapshot.revision,
            text: text,
            diskBaselineHash: snapshot.diskBaselineHash,
            contentHash: .hashing(text),
            saveState: snapshot.saveState,
            conflict: snapshot.conflict
        )
    }

    /// The editor an edit command changes; none while a commit diff covers it, so no hidden document is edited.
    var editableTextView: NSTextView? {
        guard gitDiff == nil, let textView = environment?.editor.textView,
              textView.isEditable, !textView.hasMarkedText() else { return nil }
        return textView
    }

    /// Enables the edit commands of the menus.
    var canEditActiveDocument: Bool { documentSaveState != nil && gitDiff == nil }

    /// Edit → Toggle Line Comment: inserts or removes a leading % on every
    /// line covered by the selection.
    func toggleLineComment() {
        guard let textView = editableTextView else { return }
        let edit = EditorMacAdapter.lineCommentEdit(
            text: textView.string,
            selection: textView.selectedRange()
        )
        guard textView.shouldChangeText(in: edit.range, replacementString: edit.replacement) else { return }
        textView.replaceCharacters(in: edit.range, with: edit.replacement)
        textView.didChangeText()
    }

    /// Edit ▸ Toggle Fold — the keyboard path to the gutter's triangles.
    func toggleFoldAtCaret() {
        (environment?.editor.textView.layoutManager?.delegate as? FoldEngine)?.toggleAtCaret()
    }

    /// View ▸ Focus Next/Previous Pane (F6/⇧F6): sidebar, editor, console,
    /// PDF, in screen order, skipping hidden panes.
    func focusPane(forward: Bool) {
        guard let window, let root = window.contentView else { return }
        func find(_ id: String, in view: NSView) -> NSView? {
            if view.identifier?.rawValue == id { return view }
            for child in view.subviews { if let hit = find(id, in: child) { return hit } }
            return nil
        }
        func firstFocusable(in view: NSView) -> NSView? {
            if view.acceptsFirstResponder, !view.isHiddenOrHasHiddenAncestor, view.canBecomeKeyView { return view }
            for child in view.subviews { if let hit = firstFocusable(in: child) { return hit } }
            return nil
        }
        let editor = environment?.editor.textView
        let centerPane: (root: NSView, target: NSView?)? = gitDiff != nil
            ? find("pitex.pane.diff", in: root).map { (root: $0, target: (firstFocusable(in: $0) ?? $0) as NSView?) }
            : editor.map { (root: $0 as NSView, target: $0 as NSView?) }
        let panes: [(root: NSView, target: NSView?)] = [
            find("pitex.pane.sidebar", in: root).map { ($0, firstFocusable(in: $0)) },
            centerPane,
            find("pitex.pane.console", in: root).map { ($0, firstFocusable(in: $0)) },
            find("pitex.pane.inspector", in: root).map { ($0, firstFocusable(in: $0)) },
        ].compactMap { $0 }.filter { $0.target != nil && $0.root.window === window && !$0.root.isHiddenOrHasHiddenAncestor }
        let responder = window.firstResponder as? NSView
        let current = panes.firstIndex { pane in responder.map { $0 === pane.root || $0.isDescendant(of: pane.root) } ?? false }
        guard let index = PaneFocus.next(current: current, count: panes.count, forward: forward),
              let target = panes[index].target else { return }
        window.makeFirstResponder(target)
    }

    /// View → Fold All / Unfold All; a no-op while code folding is off.
    func setAllFolded(_ folded: Bool) {
        (environment?.editor.textView.layoutManager?.delegate as? FoldEngine)?.setAllFolded(folded)
    }

    /// Format menu: wraps the selection in `prefix`/`suffix` (or unwraps it
    /// when it is already wrapped) as one undo step.
    func surroundSelection(prefix: String, suffix: String) {
        guard let textView = editableTextView else { return }
        let edit = EditorMacAdapter.surroundEdit(
            text: textView.string, selection: textView.selectedRange(), prefix: prefix, suffix: suffix
        )
        guard textView.shouldChangeText(in: edit.range, replacementString: edit.replacement) else { return }
        textView.replaceCharacters(in: edit.range, with: edit.replacement)
        textView.didChangeText()
        textView.setSelectedRange(edit.selection)
        textView.scrollRangeToVisible(edit.selection)
    }

    /// Format → Wrap in Environment…: asks for the name, then wraps the
    /// selection in `\begin{name}` … `\end{name}`.
    func wrapInEnvironment() {
        guard editableTextView != nil else { return }
        let alert = NSAlert()
        alert.messageText = String(localized: "command.format_environment_name")
        alert.addButton(withTitle: String(localized: "command.format_wrap"))
        alert.addButton(withTitle: String(localized: "workspace.prompt_cancel"))
        let field = NSTextField(frame: NSRect(x: 0, y: 0, width: 260, height: 24))
        field.stringValue = "itemize"
        alert.accessoryView = field
        alert.window.initialFirstResponder = field
        guard alert.runModal() == .alertFirstButtonReturn else { return }
        let name = field.stringValue.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !name.isEmpty else { return }
        surroundSelection(prefix: "\\begin{\(name)}\n", suffix: "\n\\end{\(name)}")
    }

    var canFormatActiveDocument: Bool {
        guard canEditActiveDocument,
              let ext = activeDocumentURL?.pathExtension.lowercased() else { return false }
        return ext == "tex" || ext == "sty" || ext == "cls"
    }

    /// The active document's text for a checker, with the origin its
    /// result must still match when it arrives.
    private struct CheckedText {
        let origin: RequestOrigin
        let text: String
        let contentHash: DiskContentHash
    }

    /// Reads the active document's session after the editor's pending
    /// edits reach it; nil once the project or the document changed.
    private func activeCheckedText() async -> CheckedText? {
        let generation = projectGeneration
        guard let document = documentSnapshot?.documentID else { return nil }
        await flushEditors()
        guard projectGeneration == generation,
              let session = registeredSessions.first(where: { $0.documentID == document }) else { return nil }
        let snapshot = await session.snapshot()
        guard projectGeneration == generation else { return nil }
        return CheckedText(
            origin: RequestOrigin(generation: generation, snapshot: snapshot),
            text: snapshot.text,
            contentHash: snapshot.contentHash
        )
    }

    /// A checker's positions apply only to the text it checked: false once
    /// the project closed or the document was edited, true across tab switches.
    private func stillHolds(_ checked: CheckedText) async -> Bool {
        guard let session = registeredSessions.first(where: { $0.documentID == checked.origin.document }) else { return false }
        let snapshot = await session.snapshot()
        return checked.origin.matches(generation: projectGeneration, snapshot: snapshot)
            && snapshot.contentHash == checked.contentHash
    }

    /// Build → Check with ChkTeX: lints the active buffer off the main actor.
    func lintActiveDocument() {
        guard let url = activeDocumentURL,
              let root = projectURL,
              let relative = try? Self.relativePath(for: url, root: root).rawValue else { return }
        let generation = projectGeneration
        lintTask?.cancel()
        lintTask = Task { @MainActor [weak self] in
            guard let checked = await self?.activeCheckedText() else { return }
            let env = await StreamingBuildExecutor.buildEnvironment(.inherit(overrides: [:]))
            do {
                let issues = try await WritingTools.lint(
                    text: checked.text,
                    document: url,
                    relativePath: relative,
                    environment: env
                )
                guard let self, !Task.isCancelled, await self.stillHolds(checked), !Task.isCancelled else { return }
                self.lintIssues = issues
                self.consoleSection = .issues
                self.bottomPanelVisible = true
            } catch is CancellationError {
                return
            } catch let failure as WritingTools.Failure {
                guard let self, !Task.isCancelled, self.projectGeneration == generation else { return }
                self.presentWritingToolAlert(failure, missingKey: "tools.lint_missing")
            } catch {
                guard let self, !Task.isCancelled, self.projectGeneration == generation else { return }
                self.presentWritingToolAlert(
                    .failed(tool: "chktex", detail: error.localizedDescription),
                    missingKey: "tools.lint_missing"
                )
            }
        }
    }

    /// Edit → Format Document: formats the active .tex/.sty/.cls buffer with
    /// tex-fmt or latexindent and applies the result as one undo step.
    func formatActiveDocument() {
        guard canFormatActiveDocument,
              let textView = environment?.editor.textView,
              let url = activeDocumentURL else { return }
        let source = textView.string
        let origin = RequestOrigin(generation: projectGeneration, snapshot: documentSnapshot)
        formatTask?.cancel()
        formatTask = Task { @MainActor [weak self] in
            let env = await StreamingBuildExecutor.buildEnvironment(.inherit(overrides: [:]))
            do {
                let formatted = try await WritingTools.format(text: source, document: url, environment: env)
                guard let self,
                      !Task.isCancelled,
                      origin.isCurrent(generation: self.projectGeneration, snapshot: self.documentSnapshot),
                      self.activeDocumentURL == url,
                      let textView = self.editableTextView,
                      textView.string.utf8.elementsEqual(source.utf8),
                      formatted != source else { return }
                let caret = WritingTools.caretLocation(textView.selectedRange().location, in: source, formatted: formatted)
                let fullRange = NSRange(location: 0, length: (textView.string as NSString).length)
                guard textView.shouldChangeText(in: fullRange, replacementString: formatted) else { return }
                textView.replaceCharacters(in: fullRange, with: formatted)
                textView.didChangeText()
                let caretRange = NSRange(location: caret, length: 0)
                textView.setSelectedRange(caretRange)
                textView.scrollRangeToVisible(caretRange)
            } catch is CancellationError {
                return
            } catch let failure as WritingTools.Failure {
                guard let self, !Task.isCancelled, origin.generation == self.projectGeneration else { return }
                self.presentWritingToolAlert(failure, missingKey: "tools.format_missing")
            } catch {
                guard let self, !Task.isCancelled, origin.generation == self.projectGeneration else { return }
                self.presentWritingToolAlert(
                    .failed(tool: "tex-fmt", detail: error.localizedDescription),
                    missingKey: "tools.format_missing"
                )
            }
        }
    }

    private func presentWritingToolAlert(_ failure: WritingTools.Failure, missingKey: String) {
        let alert = NSAlert()
        switch failure {
        case .notInstalled:
            alert.alertStyle = .informational
            alert.messageText = Bundle.main.localizedString(forKey: missingKey, value: nil, table: nil)
        case let .timedOut(tool):
            alert.alertStyle = .warning
            alert.messageText = String(format: String(localized: "tools.timed_out"), tool)
        case let .failed(tool, detail):
            alert.alertStyle = .warning
            alert.messageText = String(format: String(localized: "tools.failed"), tool, detail)
        }
        alert.runModal()
    }

    var canCheckGrammar: Bool {
        documentSaveState != nil && UserDefaults.standard.bool(forKey: LanguageTool.enabledKey)
    }

    /// Edit → Check Grammar: sends prose/markup annotations to the configured
    /// LanguageTool server off the main actor and displays matches in Issues.
    func checkGrammar() {
        let defaults = UserDefaults.standard
        guard defaults.bool(forKey: LanguageTool.enabledKey) else {
            presentGrammarAlert(.disabled)
            return
        }
        guard let url = activeDocumentURL,
              let root = projectURL,
              let relative = try? Self.relativePath(for: url, root: root).rawValue else { return }
        let generation = projectGeneration
        let serverURL = defaults.string(forKey: LanguageTool.serverURLKey) ?? LanguageTool.defaultServerURL
        let lang = LanguageTool.languageCode(from: defaults.string(forKey: "pitex.pref.editor.spellCheckLanguage") ?? "")
        grammarTask?.cancel()
        grammarTask = Task { @MainActor [weak self] in
            guard let checked = await self?.activeCheckedText() else { return }
            let source = checked.text
            do {
                let endpoint = try LanguageTool.endpointURL(from: serverURL)
                let body = try await Task.detached(priority: .userInitiated) {
                    let tokens = DeterministicTeXLexer.tokenize(source)
                    let ranges = ProseText.ranges(tokens: tokens, source: source).map { $0.utf8Offset..<$0.endUTF8Offset }
                    let annotation = try LanguageTool.annotationJSON(source: source, proseRanges: ranges)
                    return LanguageTool.formBody(language: lang, annotationJSON: annotation)
                }.value
                try Task.checkCancellation()
                var request = URLRequest(url: endpoint)
                request.httpMethod = "POST"
                request.timeoutInterval = LanguageTool.timeoutSeconds
                request.setValue("application/x-www-form-urlencoded; charset=utf-8", forHTTPHeaderField: "Content-Type")
                request.httpBody = body
                let (data, response) = try await URLSession.shared.data(for: request)
                if let http = response as? HTTPURLResponse, http.statusCode != 200 {
                    let snippet = String(decoding: data, as: UTF8.self)
                        .trimmingCharacters(in: .whitespacesAndNewlines)
                        .prefix(160)
                    throw LanguageTool.Failure.httpStatus(http.statusCode, String(snippet))
                }
                let issues = try await Task.detached(priority: .userInitiated) {
                    try LanguageTool.parseResponse(data, source: source, file: relative)
                }.value
                guard let self, !Task.isCancelled, await self.stillHolds(checked), !Task.isCancelled else { return }
                self.grammarIssues = issues
                self.consoleSection = .issues
                self.bottomPanelVisible = true
            } catch is CancellationError {
                return
            } catch let failure as LanguageTool.Failure {
                guard let self, !Task.isCancelled, self.projectGeneration == generation else { return }
                self.presentGrammarAlert(failure)
            } catch {
                guard let self, !Task.isCancelled, self.projectGeneration == generation else { return }
                self.presentGrammarAlert(.transport(error.localizedDescription))
            }
        }
    }

    private func presentGrammarAlert(_ failure: LanguageTool.Failure) {
        let alert = NSAlert()
        switch failure {
        case .disabled:
            alert.alertStyle = .informational
            alert.messageText = String(localized: "tools.grammar_disabled")
        case let .invalidURL(url):
            alert.alertStyle = .warning
            alert.messageText = String(format: String(localized: "tools.grammar_invalid_url"), url)
        case let .httpStatus(code, detail):
            alert.alertStyle = .warning
            alert.messageText = String(format: String(localized: "tools.grammar_http"), String(code), detail)
        case let .transport(detail), let .badResponse(detail):
            alert.alertStyle = .warning
            alert.messageText = String(format: String(localized: "tools.grammar_failed"), detail)
        }
        alert.runModal()
    }

    /// R6M-05: defense-in-depth clamp so opening a single file never widens
    /// the project root up to the home folder, a whole drive (R12M-56) or the
    /// filesystem root.
    private nonisolated static func clampedProjectRoot(resolved: URL, selectedFile: URL) -> URL {
        let resolvedDir = resolved.standardizedFileURL
        let selectedDir = selectedFile.deletingLastPathComponent().standardizedFileURL
        if resolvedDir == selectedDir { return resolvedDir }
        let home = FileManager.default.homeDirectoryForCurrentUser.standardizedFileURL
        let resolvedPath = resolvedDir.path
        if resolvedPath == "/" || resolvedPath == home.path || home.path.hasPrefix(resolvedPath + "/")
            || !resolvedPath.hasPrefix(home.path + "/") && FileStamp.crossesVolumeRoot(from: resolvedDir, to: resolvedDir) {
            return selectedDir
        }
        return resolvedDir
    }

    func open(_ selectedURL: URL) async {
        // R6BM-51: allocate an open request ID before awaiting `close()` so
        // concurrent opens joining one close never interleave state publication.
        let requestID = UUID()
        openRequestID = requestID
        let closed = await close()
        // `.loading` holds the window from here on; no suspension in between.
        openClaimed = false
        guard openRequestID == requestID,
              let generation = closed,
              documentLoadGeneration == generation else { return }
        func ownsOpen() -> Bool {
            openRequestID == requestID && documentLoadGeneration == generation
        }
        phase = .loading(selectedURL)
        // A remote project's mirror is refreshed from the device before any
        // file is read; an unreachable device with nothing cached fails here.
        guard await beginRemoteSession(for: selectedURL), ownsOpen() else { return }
        // A file or folder inside a mirror opens the whole mirror: the device's paths start at its root.
        let mirrored = remote?.sync.mirror.project(for: selectedURL)
        do {
            let (root, files, directories, scanLimited, initialURL, initialText, initialDiskCache) = try await Task.detached(priority: .userInitiated) {
                let values = try selectedURL.resourceValues(forKeys: [.isDirectoryKey])
                let isDirectory = values.isDirectory == true
                // Standardize so symlinked roots (/tmp → /private/tmp) canonicalize
                // identically to document paths in SyncTeX/path containment checks.
                var resolver = TeXProjectResolver()
                let root = mirrored?.root ?? (isDirectory
                    ? selectedURL.standardizedFileURL
                    : Self.clampedProjectRoot(resolved: resolver.projectRoot(for: selectedURL), selectedFile: selectedURL))
                let scan = try Self.discoverTexFiles(root: root, selected: mirrored?.selected ?? selectedURL, isDirectory: isDirectory)
                let files = scan.files
                let initialURL: URL
                if isDirectory {
                    // The mirror's selected subfolder, when it is not the root, has the document first.
                    let below = mirrored.map { mirrored in
                        files.filter { $0.standardizedFileURL.path.hasPrefix(mirrored.selected.path + "/") }
                    } ?? files
                    guard let first = resolver.initialDocument(in: below) ?? resolver.initialDocument(in: files) else {
                        throw scan.limited ? WorkspaceOpenError.folderTooLarge : WorkspaceOpenError.noTexSources
                    }
                    initialURL = first
                } else {
                    initialURL = mirrored?.selected ?? selectedURL.standardizedFileURL
                }

                // NSOpenPanel grants immediate access. AppShell's broker then owns the durable lease.
                let initialText = try Self.readExactUTF8(initialURL)
                return (root, files, scan.directories, scan.limited, initialURL, initialText, resolver.diskCache)
            }.value
            guard ownsOpen() else { return }
            let relativePath = try Self.relativePath(for: initialURL, root: root)
            let file = ProjectFile(
                documentID: try StableDocumentID(rawValue: Self.documentID(for: relativePath.rawValue)),
                path: relativePath
            )
            let session = try await registry.open(projectRoot: root, file: file, diskText: initialText)
            guard ownsOpen() else {
                session.retire()
                _ = try? await registry.close(projectRoot: root, session: session)
                return
            }
            let appEnvironment = try await AppShell.make(documentSession: sessionPort(session, url: initialURL))
            guard ownsOpen() else {
                session.retire()
                _ = try? await registry.close(projectRoot: root, session: session)
                return
            }
            let capability: FileCapability
            do {
                capability = try await appEnvironment.files.issueCapability(
                    for: selectedURL,
                    access: .readWrite
                )
            } catch {
                capability = try await appEnvironment.files.issueCapability(
                    for: selectedURL,
                    access: .readOnly
                )
            }
            let lease = try await appEnvironment.files.beginAccess(to: capability)
            guard ownsOpen() else {
                try? await appEnvironment.files.endAccess(lease)
                session.retire()
                _ = try? await registry.close(projectRoot: root, session: session)
                return
            }
            let verifiedText = try await Task.detached(priority: .userInitiated) {
                try Self.readExactUTF8(initialURL)
            }.value
            let snapshot = await session.snapshot()
            guard ownsOpen() else {
                try? await appEnvironment.files.endAccess(lease)
                session.retire()
                _ = try? await registry.close(projectRoot: root, session: session)
                return
            }
            guard verifiedText.sameUTF8(initialText) else {
                try? await appEnvironment.files.endAccess(lease)
                session.retire()
                _ = try? await registry.close(projectRoot: root, session: session)
                throw WorkspaceOpenError.changedWhileOpening
            }

            folderScanGeneration &+= 1
            projectURL = root
            terminalSession.setProject(root)
            projectScanLimited = scanLimited
            setProjectInventory(files: files, directories: directories)
            resolverDiskCache = initialDiskCache
            registeredSessions = [session]
            capabilityBroker = appEnvironment.files
            capabilityLease = lease
            loadProjectCommands(root: root)
            refreshGit()

            // Created before `environment` publishes so no body re-evaluation
            // can build the editor with a permanently-nil `completion:` — a
            // struct input evaluated once per makeNSView pass.
            let completion = GhostCompletionCoordinator()
            completion.contextProvider = { [weak self] in
                self?.completionContext() ?? GhostCompletionCoordinator.Context()
            }
            completion.onUnavailable = { [weak self] reason in
                self?.inlineCompletionNotice = reason
            }
            completion.attach(to: appEnvironment.editor)
            self.completion = completion
            let equationPreview = EquationPreviewController()
            equationPreview.workspace = EquationPreviewController.Workspace(
                openText: { [weak self] url in await self?.openDocumentText(url) },
                projectRoot: root,
                referencePreview: { [weak self] text, offset in await self?.referencePreview(in: text, at: offset) }
            )
            self.equationPreview = equationPreview

            environment = appEnvironment
            activeDocumentURL = initialURL
            refreshActiveGitHead()
            openDocuments = [initialURL]
            documentSnapshot = snapshot
            equationPreview.setDocument(initialURL)
            refreshBuildTarget()
            buildState = .unavailable("No build has run yet for this project.")
            syncTeXState = .unavailable(
                "SyncTeX is unavailable until a successful build produces matching metadata."
            )

            let coordinator = AgentCoordinator()
            coordinator.contextProvider = { [weak self] in self?.agentContext() ?? AgentContextSnapshot() }
            coordinator.projectRoot = { [weak self] in self?.projectURL }
            // Only a file of this project activates; opening anything else
            // would reload the workspace and stop the agent.
            coordinator.openFile = { [weak self] url, line in
                // The agent may report /private/tmp/... for a project opened as /tmp/..., or a Korean
                // name composed where the disk has it decomposed (R12M-43).
                guard let self, let file = self.matchingProjectFile(for: url) else { return }
                Task {
                    await self.activateDocument(file)
                    // A newer load can overtake this one: jump only in the file asked for.
                    if let line, self.activeDocumentURL == file { self.jumpTo(line: line) }
                }
            }
            coordinator.persistDirtySessions = { [weak self] in
                guard let self else { return "The workspace is not available." }
                return await self.persistDirtySessions()
            }
            coordinator.agentActivityDidFinish = { [weak self] written, mayHaveChangedFiles in
                guard let self, let root = self.projectURL else { return }
                await self.refreshAfterAgentActivity(
                    changed: written.compactMap { Self.projectRelativePath(agentPath: $0, root: root) },
                    mayHaveChangedFiles: mayHaveChangedFiles
                )
            }
            coordinator.attachActiveDocument = settings.aiAttachDefault
            coordinator.preferredModelID = settings.aiDefaultModel
            coordinator.historyLimit = settings.chatHistoryLimit
            agent = coordinator
            highlighter.attach(to: appEnvironment.editor, fileExtension: initialURL.pathExtension)
            attachCompletion(to: appEnvironment.editor)
            startWatcher(for: initialURL)
            // The pi subprocess stays unspawned until the Assistant panel
            // first appears (AgentPanel's .task calls prepare()).
            phase = .ready
            if settings.previewInSeparateWindow { detachPreview() }
            syncLiveScheduler()
            await restoreBuiltPreview()
            recordRecent(selectedURL)
        } catch {
            guard ownsOpen() else { return }
            guard let closedGeneration = await close(),
                  openRequestID == requestID,
                  documentLoadGeneration == closedGeneration else { return }
            phase = .failed(error.localizedDescription)
        }
    }

    func activateDocument(_ url: URL) async {
        guard let root = projectURL,
              // The tab of a file that vanished from disk still opens its buffer.
              let url = matchingProjectFile(for: url) ?? (openDocuments.contains(url) ? url : nil) else { return }
        let activation = EditorSplit.activation(of: url, active: activeDocumentURL, split: splitPane?.split)
        guard activation != .none else { return }
        // Activating a real document dismisses a commit-diff overlay —
        // the user asked to see the document, not the diff.
        gitDiff = nil
        if activation == .swap { return await focusPassivePane() }
        // Keep the workspace mounted when switching sources: a loading phase
        // destroys the split view and PDF view, losing their size and position.
        let generation = UUID()
        documentLoadGeneration = generation
        do {
            let relativePath = try Self.relativePath(for: url, root: root)
            let session: DocumentSessionCore.DocumentSession
            if let registered = registeredSessions.first(where: { $0.path == relativePath }) {
                // An open tab keeps its buffer even when its file went
                // missing or unreadable; a file replaced while its watcher
                // was detached is reconciled like any other disk change.
                session = registered
                let baseline = await registered.snapshot().diskBaselineHash
                let disk = try? await Task.detached(priority: .userInitiated) {
                    DiskContentHash.hashing(try Self.readExactUTF8(url))
                }.value
                guard documentLoadGeneration == generation, projectURL == root else { return }
                if let disk, disk != baseline { await processDiskChange(url) }
            } else {
                let text = try await Task.detached(priority: .userInitiated) {
                    try Self.readExactUTF8(url)
                }.value
                guard documentLoadGeneration == generation, projectURL == root else { return }
                let file = ProjectFile(
                    documentID: try StableDocumentID(rawValue: Self.documentID(for: relativePath.rawValue)),
                    path: relativePath
                )
                // A session an earlier, superseded activation registered is
                // brought up to this disk text instead of showing what it read.
                session = try await registry.open(projectRoot: root, file: file, diskText: text)
            }
            guard documentLoadGeneration == generation, projectURL == root else { return }
            let newlyRegistered = !registeredSessions.contains(where: { $0 === session })
            if newlyRegistered {
                registeredSessions.append(session)
                // A clean open changes the all-open-source identity the
                // SyncTeX check binds against: flush so a valid `idle`
                // reply can rebind it. No edit revision bump — an open is
                // not an edit and must never lift the final-build floor.
                requestEmbeddedPreviewFlush()
            }
            let reused = backgroundEditors.removeValue(forKey: ObjectIdentifier(session))
            let appEnvironment: AppEnvironment
            if let reused {
                appEnvironment = reused
            } else {
                appEnvironment = try await AppShell.make(documentSession: sessionPort(session, url: url))
            }
            // A background tab's editor missed disk and agent changes.
            if let reused { await reused.editor.refreshFromSession() }
            let snapshot = await session.snapshot()
            guard documentLoadGeneration == generation, projectURL == root else {
                if let reused { backgroundEditors[ObjectIdentifier(session)] = reused }
                return
            }
            // Snapshot the outgoing editor before the swap: its scroll view is
            // rebuilt on the next mount. The editor itself waits in the background.
            if let outgoing = activeDocumentURL, let outgoingEnvironment = environment {
                editorViewStates[outgoing.standardizedFileURL] = outgoingEnvironment.editor.viewState
                if let outgoingPath = try? Self.relativePath(for: outgoing, root: root),
                   let outgoingSession = registeredSessions.first(where: { $0.path == outgoingPath }),
                   outgoingSession !== session {
                    backgroundEditors[ObjectIdentifier(outgoingSession)] = outgoingEnvironment
                }
            }
            // The tab commands replace the focused editor; typing continues in the new one.
            if let outgoing = environment?.editor.textView, outgoing.window?.firstResponder === outgoing {
                appEnvironment.editor.focusWhenMounted()
            }
            environment = appEnvironment
            // A file operation locks only the editor shown when it started; a
            // background editor coming back takes the lock state of now.
            appEnvironment.editor.textView.isEditable = fileOperationsInFlight == 0 && !isClosing
            activeDocumentURL = url
            refreshActiveGitHead()
            if !openDocuments.contains(url) { openDocuments.append(url) }
            if let state = editorViewStates[url.standardizedFileURL] {
                appEnvironment.editor.applyViewState(state)
            }
            documentSnapshot = snapshot
            refreshBuildTarget()
            completion?.attach(to: appEnvironment.editor)
            equationPreview?.setDocument(url)
            highlighter.attach(to: appEnvironment.editor, fileExtension: url.pathExtension)
            attachCompletion(to: appEnvironment.editor)
            startWatcher(for: url)
            phase = .ready
            await restoreBuiltPreview()
        } catch {
            guard documentLoadGeneration == generation, projectURL == root else { return }
            // Another tab failing to open leaves the shown document as it is.
            guard environment != nil else {
                phase = .failed(error.localizedDescription)
                return
            }
            showDocumentFailure(String(format: String(localized: "document.open_failed"), url.lastPathComponent), error)
        }
    }

    /// A failure of one document, as a sheet over the workspace it leaves in place.
    private func showDocumentFailure(_ title: String, _ error: Error) {
        if let failureAlertProbe { return failureAlertProbe(title) }
        let alert = NSAlert()
        alert.alertStyle = .warning
        alert.messageText = title
        alert.informativeText = error.localizedDescription
        if let window { alert.beginSheetModal(for: window) } else { alert.runModal() }
    }

    /// The port of an editor showing `url`, in either pane: its edits publish
    /// the snapshot while `url` is focused and reach the other pane when both
    /// panes show `url`.
    private func sessionPort(_ session: DocumentSessionCore.DocumentSession, url: URL) -> NativeDocumentSessionPort {
        NativeDocumentSessionPort(session: session) { [weak self] snapshot in
            guard let self, activeDocumentURL == url else { return }
            documentSnapshot = snapshot
            if splitPane?.split.other == url { Task { await self.refreshEditors(showing: url) } }
        }
    }

    /// Every pane showing `url` re-reads its session; the pane whose own edit
    /// made the change finds nothing new.
    func refreshEditors(showing url: URL) async {
        let url = url.standardizedFileURL
        var editors: [EditorMacAdapter] = []
        if activeDocumentURL?.standardizedFileURL == url, let editor = environment?.editor { editors.append(editor) }
        if let pane = splitPane, pane.split.other.standardizedFileURL == url { editors.append(pane.environment.editor) }
        for editor in editors { await editor.refreshFromSession() }
    }

    func flushEditors() async {
        for editor in editorPanes { await editor.flushPendingChanges() }
    }

    /// View → Split Editor: the focused document opens in a second pane on
    /// the right with its own editor, focus staying left; again closes it.
    func toggleSplitEditor() async {
        guard let split = EditorSplit.toggled(splitPane?.split, active: activeDocumentURL) else {
            return dropSplitPane()
        }
        guard let root = projectURL,
              let path = try? Self.relativePath(for: split.other, root: root),
              let session = registeredSessions.first(where: { $0.path == path }),
              let pane = try? await AppShell.make(documentSession: sessionPort(session, url: split.other)),
              projectURL == root, splitPane == nil, activeDocumentURL == split.other else { return }
        if let focused = environment?.editor { pane.editor.applyViewState(focused.viewState) }
        let highlighter = SyntaxHighlighter()
        highlighter.attach(to: pane.editor, fileExtension: split.other.pathExtension)
        focusOnClick(pane.editor)
        splitPane = SplitPane(split: split, environment: pane, highlighter: highlighter)
    }

    /// Ends the split; the focused pane stays as the single pane.
    func dropSplitPane() {
        guard let pane = splitPane else { return }
        editorViewStates[pane.split.other.standardizedFileURL] = pane.environment.editor.viewState
        pane.highlighter.detach()
        splitPane = nil
    }

    /// Closing `url` closes every pane that shows it.
    func closePanes(showing url: URL) async {
        switch EditorSplit.closing(url, active: activeDocumentURL, split: splitPane?.split) {
        case .keep: break
        case .dropPassive: dropSplitPane()
        case .promotePassive: await takePassivePane(leaving: nil)
        }
    }

    /// A click into the passive pane's text view moves focus there.
    private func focusOnClick(_ editor: EditorMacAdapter) {
        editor.onBecomeFirstResponder = { [weak self, weak editor] in
            Task { @MainActor in
                guard let self, let editor, self.splitPane?.environment.editor === editor else { return }
                await self.focusPassivePane()
            }
        }
    }

    /// Focus moves to the passive pane and the focused editor takes its place.
    /// Both stay mounted, so neither loses folds, scroll or undo.
    func focusPassivePane() async {
        guard let pane = splitPane, let active = activeDocumentURL, let focused = environment else { return }
        await takePassivePane(leaving: SplitPane(
            split: pane.split.swapped(active: active), environment: focused, highlighter: highlighter
        ))
    }

    /// Makes the passive pane's editor the focused one. `next` becomes the
    /// passive pane; nil ends the split and drops the focused editor.
    private func takePassivePane(leaving next: SplitPane?) async {
        guard let pane = splitPane, let root = projectURL,
              let path = try? Self.relativePath(for: pane.split.other, root: root),
              let session = registeredSessions.first(where: { $0.path == path }) else { return }
        let generation = UUID()
        documentLoadGeneration = generation
        let snapshot = await session.snapshot()
        guard documentLoadGeneration == generation,
              splitPane?.environment.editor === pane.environment.editor else { return }
        let outgoing = environment?.editor
        let incoming = pane.environment.editor
        if next == nil { highlighter.detach() }
        highlighter = pane.highlighter
        environment = pane.environment
        // Both panes sit in one layout: keep it instead of restoring the incoming document's widths.
        paneLayout.remove(pane.split.other)
        activeDocumentURL = pane.split.other
        splitPane = next
        refreshActiveGitHead()
        incoming.onBecomeFirstResponder = nil
        if let next { focusOnClick(next.environment.editor) }
        // Typing must never land in the passive pane.
        if let outgoing, let window = outgoing.textView.window, window.firstResponder === outgoing.textView {
            window.makeFirstResponder(incoming.textView)
        }
        documentSnapshot = snapshot
        refreshBuildTarget()
        completion?.attach(to: incoming)
        equationPreview?.setDocument(pane.split.other)
        attachCompletion(to: incoming)
        await restoreBuiltPreview()
    }

    /// Debounced auto-save: when enabled in Settings → Editor, a dirty
    /// document is written to disk after the configured idle delay. Each new
    /// snapshot resets its own document's timer so saves never interrupt
    /// typing; switching tabs leaves the other tabs' timers running (MAC-32).
    private var autosaveTasks: [UUID: Task<Void, Never>] = [:]
    /// Content each session last failed to write. Autosave waits for the
    /// next edit instead of retrying the same failure every few seconds.
    private var autosaveFailedContent: [UUID: DiskContentHash] = [:]
    /// Documents whose save-failure sheet is on screen, so repeated
    /// failures do not queue a stack of identical sheets.
    private var saveFailureSheets: Set<URL> = []

    /// Documents a close under way leaves unsaved: a write queued before the answer skips them. They
    /// retire only when the close goes through, so one the user backs out of leaves them savable.
    var discardedSessions: Set<UUID> = []

    /// The user backed out of a close after answering Don't Save for some documents: they save again.
    func resumeAutosaves() {
        discardedSessions = []
        for session in registeredSessions { rescheduleAutosave(for: session) }
    }

    private func scheduleAutosave() {
        guard let snapshot = documentSnapshot,
              let session = registeredSessions.first(where: { $0.path == snapshot.path }) else { return }
        scheduleAutosave(for: session, snapshot: snapshot)
    }

    /// Cancels `oldSession`'s autosave task (if any) and schedules a fresh one
    /// for `session` when a moved draft is carried across paths (R6M-62).
    func rescheduleAutosave(
        for session: DocumentSessionCore.DocumentSession,
        replacing oldSession: DocumentSessionCore.DocumentSession? = nil
    ) {
        if let oldSession {
            autosaveTasks.removeValue(forKey: oldSession.instanceID)?.cancel()
        }
        Task { @MainActor [weak self] in
            let snap = await session.snapshot()
            self?.scheduleAutosave(for: session, snapshot: snap)
        }
    }

    func cancelAutosave(for session: DocumentSessionCore.DocumentSession) {
        autosaveTasks.removeValue(forKey: session.instanceID)?.cancel()
    }

    private func scheduleAutosave(
        for session: DocumentSessionCore.DocumentSession,
        snapshot: DocumentSessionCore.DocumentSnapshot
    ) {
        let key = session.instanceID
        autosaveTasks.removeValue(forKey: key)?.cancel()
        guard remote == nil, settings.autoSave,
              snapshot.saveState == .dirty,
              autosaveFailedContent[key] != snapshot.contentHash,
              !session.isRetired,
              registeredSessions.contains(where: { $0 === session }),
              capabilityLease?.access == .readWrite else { return }
        let delay = max(settings.autoSaveDelay, 1)
        let project = projectGeneration
        autosaveTasks[key] = Task { @MainActor [weak self] in
            try? await Task.sleep(for: .seconds(delay))
            guard !Task.isCancelled, let self else { return }
            self.autosaveTasks[key] = nil
            guard self.remote == nil, self.settings.autoSave else { return }
            await self.saveLocalDocument(session, project: project)
        }
    }

    /// True while document writes are queued or in flight — app
    /// termination waits for them via `waitForPendingWrites`.
    var hasPendingWrites: Bool { pendingWriteCount > 0 }

    /// Resolves after every queued/running write finished (its session
    /// commit included), so quit and workspace teardown never cut a save.
    func waitForPendingWrites() async {
        while pendingWriteCount > 0 {
            for pending in pendingWrites.values { _ = await pending.value }
        }
    }

    /// What one serialized session write did, plus the session snapshot
    /// after its commit/conflict was applied.
    private struct SessionWriteResult: Sendable {
        enum Kind: Sendable {
            /// The session moved on while the write queued (already clean,
            /// conflict resolved, …) — nothing was written.
            case skipped
            case saved
            case saveConflict
            case permissionFailure(path: String)
            case interruptedWrite(path: String)
        }
        let kind: Kind
        let snapshot: DocumentSessionCore.DocumentSnapshot
    }

    /// Serializes writes to `url`: the new write awaits the previous one
    /// (commit included), then re-reads the session — anything snapshotted
    /// before the wait is stale. The atomic write itself runs off the main
    /// actor; committing by written revision keeps edits that landed
    /// mid-write from breaking the baseline, and a mid-write conflict is
    /// still recorded through `applyTextNeutral`. `resolvesConflict`
    /// marks a keep-mine write so its commit clears the conflict it was
    /// issued to resolve instead of losing to it. A failed write restores
    /// the previous `lastOwnWrite` entry — the disk never held its hash.
    private func enqueueSessionWrite(
        url: URL,
        session: DocumentSessionCore.DocumentSession,
        shouldWrite: @escaping @Sendable (DocumentSessionCore.DocumentSnapshot) -> Bool,
        baseline: @escaping @Sendable (DocumentSessionCore.DocumentSnapshot) -> DiskContentHash?,
        resolvesConflict: Bool = false
    ) -> Task<SessionWriteResult, Never> {
        guard !session.isRetired,
              registeredSessions.contains(where: { $0 === session }) else {
            return Task { @MainActor in
                SessionWriteResult(kind: .skipped, snapshot: await session.snapshot())
            }
        }
        let url = url.standardizedFileURL
        let previous = pendingWrites[url]
        pendingWriteCount += 1
        let task = Task { @MainActor [weak self] in
            defer { self?.pendingWriteCount -= 1 }
            _ = await previous?.value
            // A remote project's sync never replaces this file between the
            // disk check below and the rename.
            await MirrorWrites.shared.enter()
            defer { MirrorWrites.shared.leave() }
            var snapshot = await session.snapshot()
            guard !session.isRetired,
                  self?.registeredSessions.contains(where: { $0 === session }) == true,
                  self?.isClosing != true || self?.discardedSessions.contains(session.instanceID) != true,
                  shouldWrite(snapshot) else {
                return SessionWriteResult(kind: .skipped, snapshot: snapshot)
            }
            // Every write funnels through here (Save All, build, close, Keep Mine), so read-only access is enforced once.
            guard self?.capabilityLease?.access == .readWrite else {
                return SessionWriteResult(kind: .permissionFailure(path: url.path), snapshot: snapshot)
            }
            let text = snapshot.text
            let expectedBaseline = baseline(snapshot)
            let previousOwnWrite = self?.lastOwnWrite[url]
            self?.lastOwnWrite[url] = .hashing(text)
            let outcome = await Task.detached(priority: .userInitiated) {
                FoundationAtomicDocumentStore().save(
                    text: text,
                    to: url,
                    expectedBaselineHash: expectedBaseline
                )
            }.value
            switch outcome {
            case let .saved(document):
                if let committed = try? await session.commitSave(
                    writtenDiskHash: document.hash,
                    writtenRevision: snapshot.revision,
                    resolving: resolvesConflict ? snapshot.conflict : nil
                ) {
                    snapshot = committed
                } else {
                    snapshot = await session.snapshot()
                }
                // The helper falls back to disk for saved buffers.
                self?.requestEmbeddedPreviewFlush()
                BufferRecovery.record()
                return SessionWriteResult(kind: .saved, snapshot: snapshot)
            case let .staleBaseline(conflict):
                self?.lastOwnWrite[url] = previousOwnWrite
                if let conflicted = try? await session.applyTextNeutral(
                    .recordSaveConflict(observedDiskHash: conflict.observedDisk?.hash)
                ) {
                    snapshot = conflicted
                } else {
                    snapshot = await session.snapshot()
                }
                return SessionWriteResult(kind: .saveConflict, snapshot: snapshot)
            case let .permissionFailure(path):
                self?.lastOwnWrite[url] = previousOwnWrite
                return SessionWriteResult(
                    kind: .permissionFailure(path: path),
                    snapshot: snapshot
                )
            case let .interruptedWrite(path):
                self?.lastOwnWrite[url] = previousOwnWrite
                return SessionWriteResult(
                    kind: .interruptedWrite(path: path),
                    snapshot: snapshot
                )
            }
        }
        pendingWrites[url] = task
        // Save All and close write background tabs too; their dots follow.
        // Re-read: edits typed while the write ran keep the tab unsaved.
        let generation = projectGeneration
        Task { @MainActor [weak self] in
            _ = await task.value
            if self?.pendingWrites[url] == task { self?.pendingWrites[url] = nil }
            let snapshot = await session.snapshot()
            if self?.projectGeneration == generation { self?.noteSaveState(snapshot) }
        }
        return task
    }

    func save() async {
        guard canSave else { return }
        await environment?.editor.flushPendingChanges()
        guard !isClosing, capabilityLease?.access == .readWrite else { return }
        if remote != nil {
            if let problem = await saveRemoteSources(build: await saveStartsBuild()) {
                showRemoteSaveFailure(problem)
            }
        } else if let snapshot = documentSnapshot,
                  let session = registeredSessions.first(where: { $0.path == snapshot.path }) {
            // Taken before any wait: a tab switch while a file operation
            // runs must not turn Save of this tab into a save of another.
            await saveLocalDocument(session, project: projectGeneration)
        }
    }

    func saveAll() async {
        guard !isClosing else { return }
        await flushEditors()
        if remote != nil {
            if let problem = await saveRemoteSources(build: await saveStartsBuild()) {
                showRemoteSaveFailure(problem)
            }
        } else if let problem = await persistDirtySessions() {
            showSaveFailure(problem)
        }
    }

    /// A failed save keeps the workspace and its unsaved text on screen; the error page is only for opening.
    /// `document` is the file that failed, nil for the active one; Save As
    /// is offered only while that file is the active one, since it saves the active editor.
    func showSaveFailure(_ problem: String, document: URL? = nil) {
        if let failureAlertProbe { return failureAlertProbe(problem) }
        let failed = document ?? activeDocumentURL
        let offerSaveAs = failed.map { url in
            url == activeDocumentURL && (
                (FileManager.default.fileExists(atPath: url.path) && !FileManager.default.isWritableFile(atPath: url.path))
                || !FileManager.default.isWritableFile(atPath: url.deletingLastPathComponent().path)
            )
        } ?? false
        let alert = SaveFailureAlert.make(
            title: String(localized: "save.failed_title"),
            detail: problem,
            saveAsTitle: offerSaveAs ? String(localized: "command.save_as") : nil,
            dismissTitle: String(localized: "save.failed_dismiss")
        )
        let finish: (NSApplication.ModalResponse) -> Void = { [weak self] response in
            guard SaveFailureAlert.wantsSaveAs(alert, response: response) else { return }
            Task { await self?.saveAs() }
        }
        guard let window else { return finish(alert.runModal()) }
        if let failed {
            guard saveFailureSheets.insert(failed).inserted else { return }
        }
        alert.beginSheetModal(for: window) { [weak self] response in
            if let failed { self?.saveFailureSheets.remove(failed) }
            finish(response)
        }
    }

    private static func readOnlyProblem(_ path: String) -> String {
        String(format: String(localized: "save.read_only_detail"), (path as NSString).lastPathComponent)
    }

    /// Remote Save uploads, then builds only when it commits a TeX build
    /// input; saving notes.md alone just uploads it.
    private func saveStartsBuild() async -> Bool {
        var dirty: [String] = []
        for session in registeredSessions where await session.snapshot().saveState == .dirty {
            dirty.append(session.path.rawValue)
        }
        return BuildInputs.saveStartsBuild(activePath: documentSnapshot?.path.rawValue, dirtyPaths: dirty)
    }

    /// Writes `session` of the project `project`, both taken before the
    /// wait for a running file operation; afterwards the file is wherever
    /// that session now is, whichever tab is shown. A session the operation
    /// replaced or closed, or a closed project, saves nothing.
    private func saveLocalDocument(_ session: DocumentSessionCore.DocumentSession, project: UUID) async {
        await waitForFileOperations()
        guard projectGeneration == project, !isClosing, capabilityLease?.access == .readWrite,
              let root = projectURL,
              registeredSessions.contains(where: { $0 === session }) else { return }
        let url = root.appendingPathComponent(session.path.rawValue)
        let generation = projectGeneration
        let result = await enqueueSessionWrite(
            url: url,
            session: session,
            shouldWrite: { $0.saveState == .dirty },
            baseline: { $0.diskBaselineHash }
        ).value
        // The write queued and ran off the main actor: the workspace may
        // have switched documents or closed in between. The editor follows
        // only if it still shows this document; a failure is reported while
        // the document is still open in this project, whichever tab is shown.
        guard projectGeneration == generation, registeredSessions.contains(where: { $0 === session }) else { return }
        switch result.kind {
        case .permissionFailure, .interruptedWrite:
            autosaveFailedContent[session.instanceID] = result.snapshot.contentHash
        default:
            autosaveFailedContent[session.instanceID] = nil
        }
        publishSessionSnapshot(result.snapshot, from: generation)
        switch result.kind {
        case .saved:
            refreshGit()
            // The saved file may feed the math context (\input/\usepackage).
            equationPreview?.refreshExternalFiles()
        case .saveConflict:
            syncTeXState = .stale("The source changed on disk; SyncTeX locations may be stale.")
        case .skipped:
            break
        case let .permissionFailure(path):
            showSaveFailure(Self.readOnlyProblem(path), document: url)
        case let .interruptedWrite(path):
            showSaveFailure(WorkspaceOpenError.saveInterrupted(path).localizedDescription, document: url)
        }
    }

    /// Resolves an external-change conflict by adopting either the disk content
    /// or the in-memory content. Both versions are preserved through the
    /// session's revision history; nothing is silently dropped.
    func resolveConflict(useDiskVersion: Bool, url: URL? = nil, allowDiscardUnreadable: Bool = false) async {
        guard let root = projectURL, let url = url ?? activeDocumentURL,
              let path = try? Self.relativePath(for: url, root: root),
              let session = registeredSessions.first(where: { $0.path == path }),
              await session.snapshot().saveState == .conflicted else { return }
        let generation = projectGeneration
        do {
            if useDiskVersion {
                // Writes queued for this file land first so the adopted
                // text is what the disk actually holds afterwards.
                _ = await pendingWrites[url.standardizedFileURL]?.value
                let diskText: String
                do {
                    diskText = try Self.readExactUTF8(url)
                } catch {
                    // R6M-23: when the disk side is missing or unreadable, allow
                    // discarding the conflicted buffer instead of trapping close.
                    guard projectGeneration == generation else { return }
                    let discard: Bool
                    if allowDiscardUnreadable {
                        discard = true
                    } else {
                        let alert = NSAlert()
                        alert.alertStyle = .warning
                        alert.messageText = "\(url.lastPathComponent) is missing or unreadable on disk."
                        alert.informativeText = "Discard your unsaved changes and clear the conflict?"
                        alert.addButton(withTitle: "Discard Changes")
                        alert.addButton(withTitle: String(localized: "close.cancel"))
                        discard = alert.runModal() == .alertFirstButtonReturn
                    }
                    guard discard, projectGeneration == generation else { return }
                    let current = await session.snapshot()
                    guard projectGeneration == generation, current.saveState == .conflicted else { return }
                    if let updated = try? await session.apply(
                        .resolveConflict(text: "", diskBaselineHash: .hashing("")),
                        expectedRevision: current.revision
                    ), projectGeneration == generation {
                        lastOwnWrite[url.standardizedFileURL] = nil
                        publishSessionSnapshot(updated, from: generation)
                        await refreshEditors(showing: url)
                    }
                    return
                }
                let current = await session.snapshot()
                guard projectGeneration == generation,
                      current.saveState == .conflicted else { return }
                let updated = try await session.apply(
                    .resolveConflict(text: diskText, diskBaselineHash: .hashing(diskText)),
                    expectedRevision: current.revision
                )
                guard projectGeneration == generation else { return }
                // The adopted disk content is the baseline now; the
                // own-write record no longer describes the file.
                lastOwnWrite[url.standardizedFileURL] = nil
                publishSessionSnapshot(updated, from: generation)
                await refreshEditors(showing: url)
            } else {
                let result = await enqueueSessionWrite(
                    url: url,
                    session: session,
                    shouldWrite: { $0.saveState == .conflicted },
                    baseline: { snapshot in
                        guard let conflict = snapshot.conflict else { return snapshot.diskBaselineHash }
                        return conflict.observedDisk
                    },
                    resolvesConflict: true
                ).value
                guard projectGeneration == generation else { return }
                switch result.kind {
                case .saved, .skipped:
                    publishSessionSnapshot(result.snapshot, from: generation)
                case let .permissionFailure(path):
                    showSaveFailure(Self.readOnlyProblem(path), document: url)
                case .saveConflict, .interruptedWrite:
                    showSaveFailure("The conflicted file \(url.lastPathComponent) could not be written to disk.", document: url)
                }
            }
        } catch {
            guard projectGeneration == generation else { return }
            showSaveFailure("The conflict in \(url.lastPathComponent) could not be resolved: \(error.localizedDescription)", document: url)
        }
    }

    /// Every save refuses a conflicted file, so close and quit ask which version wins first.
    /// Returns true when no conflict remains and the close may continue.
    func resolveConflictsBeforeClose(matching url: URL?, insideFileOperation: Bool = false) async -> Bool {
        if !insideFileOperation { await waitForFileOperations() }
        guard let root = projectURL else { return true }
        let generation = documentLoadGeneration
        await flushEditors()
        var states: [DocumentSaveState] = []
        var conflicted: [URL] = []
        for session in registeredSessions {
            let snapshot = await session.snapshot()
            if let url {
                guard (try? Self.relativePath(for: url, root: root)) == snapshot.path else { continue }
            }
            states.append(snapshot.saveState)
            if snapshot.saveState == .conflicted {
                conflicted.append(root.appendingPathComponent(snapshot.path.rawValue))
            }
        }
        let choice = conflicted.isEmpty ? nil : promptConflictChoice(names: conflicted.map(\.lastPathComponent))
        guard projectURL == root, documentLoadGeneration == generation else { return false }
        let useDiskVersion: Bool
        switch conflictCloseAction(saveStates: states, choice: choice) {
        case .proceed: return true
        case .stayOpen: return false
        case .keepMine: useDiskVersion = false
        case .useExternal: useDiskVersion = true
        }
        for fileURL in conflicted {
            await resolveConflict(useDiskVersion: useDiskVersion, url: fileURL, allowDiscardUnreadable: true)
        }
        // A file this close settled that stays conflicted keeps it open; resolveConflict reported why.
        // Another tab's conflict waits for that tab's own close.
        for session in registeredSessions {
            let snapshot = await session.snapshot()
            if let url, (try? Self.relativePath(for: url, root: root)) != snapshot.path { continue }
            if snapshot.saveState == .conflicted { return false }
        }
        return projectURL == root && documentLoadGeneration == generation
    }

    private func promptConflictChoice(names: [String]) -> LocalCloseChoice {
        let message = names.count == 1
            ? String(format: String(localized: "close.conflict_one"), names[0])
            : String(format: String(localized: "close.conflict_many"), names.count)
        let detail = (names.count == 1 ? "" : names.joined(separator: "\n") + "\n\n")
            + String(localized: "close.conflict_detail")
        return SaveChangesAlert.choose(
            message: message,
            detail: detail,
            saveTitle: String(localized: "conflict.keep_mine"),
            dontSaveTitle: String(localized: "conflict.use_external"),
            cancelTitle: String(localized: "close.cancel")
        )
    }

    /// Save, Don't Save, or Cancel for unsaved local text.
    /// Remote projects keep their own forced save. Returns true when the close may continue.
    func confirmLocalClose(
        matching url: URL?,
        insideFileOperation: Bool = false,
        resetDiscarded: Bool = true
    ) async -> Bool {
        // Before the unsaved paths are collected: a move would change them under the prompt.
        if !insideFileOperation { await waitForFileOperations() }
        guard remote == nil, let root = projectURL else { return true }
        let generation = documentLoadGeneration
        if resetDiscarded { discardedSessions = [] }
        await flushEditors()
        guard projectURL == root, documentLoadGeneration == generation else { return false }
        var unsaved: [(path: String, name: String, state: DocumentSaveState)] = []
        for session in registeredSessions {
            let snapshot = await session.snapshot()
            if let url {
                guard (try? Self.relativePath(for: url, root: root)) == snapshot.path else { continue }
            }
            guard snapshot.saveState != .clean else { continue }
            let raw = snapshot.path.rawValue
            unsaved.append((raw, URL(fileURLWithPath: raw).lastPathComponent, snapshot.saveState))
        }
        let choice = unsaved.isEmpty ? nil : promptSaveChanges(names: unsaved.map(\.name))
        guard projectURL == root, documentLoadGeneration == generation else { return false }
        switch localCloseAction(saveStates: unsaved.map(\.state), choice: choice) {
        case .stayOpen:
            return false
        case .closeWithoutSaving:
            // R6BM-48: no in-flight or queued autosave may still write them to disk.
            let discardPaths = Set(unsaved.map(\.path))
            for session in registeredSessions where discardPaths.contains(session.path.rawValue) {
                cancelAutosave(for: session)
                discardedSessions.insert(session.instanceID)
            }
            return true
        case .saveThenClose:
            // Input stays frozen from here until the caller freezes it for teardown, with no
            // suspension in between, so nothing typed after the save can be torn down unsaved.
            isClosing = true
            defer { isClosing = false }
            await flushEditors()
            let paths = Set(unsaved.map(\.path))
            if let problem = await persistDirtySessions(onlyPaths: paths, insideFileOperation: insideFileOperation) {
                if projectURL == root { showSaveFailure(problem) }
                return false
            }
            // Text that reached the editor while the write ran is newer than the disk: keep it open.
            await flushEditors()
            for session in registeredSessions where paths.contains(session.path.rawValue) {
                if await session.snapshot().saveState != .clean { return false }
            }
            return projectURL == root && documentLoadGeneration == generation
        }
    }

    private func promptSaveChanges(names: [String]) -> LocalCloseChoice {
        if let saveChangesChoice { return saveChangesChoice(names) }
        let message: String
        let detail: String
        if names.count == 1 {
            message = String(format: String(localized: "close.unsaved_one"), names[0])
            detail = String(localized: "close.unsaved_detail")
        } else {
            message = String(format: String(localized: "close.unsaved_many"), names.count)
            detail = names.joined(separator: "\n") + "\n\n" + String(localized: "close.unsaved_detail")
        }
        return SaveChangesAlert.choose(
            message: message,
            detail: detail,
            saveTitle: String(localized: "close.save"),
            dontSaveTitle: String(localized: "close.dont_save"),
            cancelTitle: String(localized: "close.cancel")
        )
    }

    /// R12M-31: before an SSH project may close without uploading, its
    /// unsaved text goes to the local copy, where the next Save uploads it
    /// from. While that fails the window stays open, and a quit with it, so
    /// the text and its recovery copy remain.
    private func mayCloseWithoutUploading(problem: String) async -> Bool {
        await flushEditors()
        if let unsaved = await persistDirtySessions() {
            showSaveFailure(unsaved)
            return false
        }
        return confirmCloseWithoutUploading(problem: problem)
    }

    /// R6M-27: when an SSH device is unreachable on close/quit, let the user
    /// bypass the failed upload instead of trapping the window open. Non-active
    /// / headless invocations keep the workspace open without blocking on modal UI.
    private func confirmCloseWithoutUploading(problem: String) -> Bool {
        guard NSApp.isActive else { return false }
        let alert = NSAlert()
        alert.alertStyle = .warning
        alert.messageText = String(localized: "remote.save_failed_title", defaultValue: "Could Not Upload Changes")
        alert.informativeText = "\(problem)\n\nYou can keep the window open to retry later, or close without uploading your local edits."
        alert.addButton(withTitle: "Keep Open")
        alert.addButton(withTitle: "Close Without Uploading")
        return alert.runModal() == .alertSecondButtonReturn
    }

    /// Vim's `:q!` in `editor`: closes its document without asking, saving or uploading. While the
    /// other pane shows the same document only this pane ends, and the edits stay in that one.
    func forceQuit(_ editor: EditorMacAdapter) async {
        if editor === splitPane?.environment.editor { await focusPassivePane() }
        guard editor === environment?.editor, !isClosing, let url = activeDocumentURL else { return }
        guard EditorSplit.forceQuitEndsPaneOnly(active: url, split: splitPane?.split) else {
            return await closeDocument(url, discardingEdits: true)
        }
        await flushEditors()
        await takePassivePane(leaving: nil)
        await refreshEditors(showing: url)
    }

    /// `discardingEdits` drops this document's unsaved text and leaves its file as it is on disk; a
    /// normal close asks (local) or saves and uploads (SSH).
    func closeDocument(_ url: URL, discardingEdits: Bool = false) async {
        guard let root = projectURL, !isClosing else { return }
        var discarded: DocumentSessionCore.DocumentSession?
        if discardingEdits {
            // A file a running rename moves stays open under its new name.
            await waitForFileOperations()
            guard projectURL == root, !isClosing, openDocuments.contains(url),
                  let path = try? Self.relativePath(for: url, root: root) else { return }
            // Out of the list at once: no queued write lands, and a save of the other tabs
            // already under way neither writes this text nor fails over it.
            if let index = registeredSessions.firstIndex(where: { $0.path == path }) {
                let session = registeredSessions.remove(at: index)
                session.retire()
                cancelAutosave(for: session)
                discarded = session
            }
        } else {
            guard await resolveConflictsBeforeClose(matching: url), projectURL == root, !isClosing else { return }
            if remote == nil {
                guard await confirmLocalClose(matching: url) else { return }
                guard projectURL == root, !isClosing else { return }
                retireSession(for: url)
            }
        }
        let context = projectGeneration
        let savingRemote = remote != nil && !discardingEdits
        isClosing = true
        defer { isClosing = false }
        if savingRemote {
            if let problem = await agent?.stopForRemoteClose() {
                if await !mayCloseWithoutUploading(problem: problem) {
                    return
                }
            } else if let problem = await saveRemoteSources() {
                if await !mayCloseWithoutUploading(problem: problem) {
                    return
                }
            }
        }
        guard projectGeneration == context, projectURL == root else { return }
        await closePanes(showing: url)
        stopWatcher(for: url)
        // Writes queued for this file land before its session goes away.
        _ = await pendingWrites[url.standardizedFileURL]?.value
        lastOwnWrite[url.standardizedFileURL] = nil
        if let index = registeredSessions.firstIndex(where: { session in
            guard let path = try? Self.relativePath(for: url, root: root) else { return false }
            return session.path == path
        }) {
            let session = registeredSessions.remove(at: index)
            autosaveTasks.removeValue(forKey: session.instanceID)?.cancel()
            session.retire()
            _ = try? await registry.close(projectRoot: root, session: session)
            BufferRecovery.record()
        } else if let discarded {
            _ = try? await registry.close(projectRoot: root, session: discarded)
            BufferRecovery.record()
        }
        openDocuments.removeAll { $0 == url }
        closedDocuments.removeAll { $0 == url }
        closedDocuments.append(url)
        if let path = try? Self.relativePath(for: url, root: root) { unsavedPaths.remove(path.rawValue) }
        // Its unsaved override (if any) ends; TeX reads the disk again.
        requestEmbeddedPreviewFlush()
        editorViewStates.removeValue(forKey: url.standardizedFileURL)
        paneLayout.remove(url)
        if activeDocumentURL == url {
            if let next = openDocuments.first(where: { projectFiles.contains($0) }) ?? openDocuments.first {
                activeDocumentURL = nil
                await activateDocument(next)
            } else {
                environment = nil
                activeDocumentURL = nil
                documentSnapshot = nil
                documentProject = DocumentProject()
            }
        }
    }

    /// The document closes for certain: a write still queued for it must not land.
    func retireSession(for url: URL) {
        guard let root = projectURL, let path = try? Self.relativePath(for: url, root: root) else { return }
        registeredSessions.first { $0.path == path }?.retire()
    }

    /// Quit prepares every remote workspace before any window is torn down.
    /// A failure in one workspace leaves all others available for retry.
    func prepareForTermination(keepFrozen: Bool = false) async -> Bool {
        if let closeTask { return await closeTask.value != nil }
        guard !isClosing else { return false }
        guard await resolveConflictsBeforeClose(matching: nil), !isClosing else { return false }
        guard remote != nil, projectURL != nil else {
            guard await confirmLocalClose(matching: nil) else { return false }
            // Text typed while another window prepares would never be saved.
            isClosing = true
            await waitForPendingWrites()
            terminationFrozen = keepFrozen
            if !keepFrozen { isClosing = false }
            return true
        }
        isClosing = true
        var succeeded = false
        defer { if !keepFrozen || !succeeded { isClosing = false } }
        if let problem = await agent?.stopForRemoteClose() {
            if await !mayCloseWithoutUploading(problem: problem) {
                return false
            }
        } else if let problem = await saveRemoteSources() {
            if await !mayCloseWithoutUploading(problem: problem) {
                return false
            }
        }
        succeeded = true
        terminationFrozen = keepFrozen
        return true
    }

    func cancelTerminationPreparation() {
        guard terminationFrozen else { return }
        terminationFrozen = false
        isClosing = false
        resumeAutosaves()
    }

    @discardableResult
    func close() async -> UUID? {
        if let closeTask { return await closeTask.value }
        guard !isClosing else { return nil }
        guard await resolveConflictsBeforeClose(matching: nil), !isClosing else { return nil }
        if remote == nil {
            guard await confirmLocalClose(matching: nil) else { return nil }
            guard !isClosing else { return nil }
            registeredSessions.forEach { $0.retire() }
        }
        isClosing = true
        let task = Task { @MainActor in
            defer { self.isClosing = false; self.closeTask = nil }
            if self.remote != nil, self.projectURL != nil {
                if let problem = await self.agent?.stopForRemoteClose() {
                    if await !self.mayCloseWithoutUploading(problem: problem) {
                        return nil as UUID?
                    }
                } else if let problem = await self.saveRemoteSources() {
                    if await !self.mayCloseWithoutUploading(problem: problem) {
                        return nil as UUID?
                    }
                }
            }
            return await self.tearDownWorkspace()
        }
        closeTask = task
        return await task.value
    }

    private func tearDownWorkspace() async -> UUID {
        autosaveTasks.values.forEach { $0.cancel() }
        autosaveTasks.removeAll()
        // R6M-34: cancel any running build so it cannot continue writing into
        // or publishing state for a closing workspace.
        await cancelBuild()
        activeBuildTask = nil
        let generation = UUID()
        documentLoadGeneration = generation
        projectGeneration = UUID()
        wordCount = 0
        isLoadingProjectCommands = true
        customCommandText = settings.defaultCustomCommand
        isLoadingProjectCommands = false
        // Live compile belonged to the closing context: stop the debounce
        // and retire live work — a running manual build keeps ownership.
        liveCompileTask?.cancel()
        liveCompileTask = nil
        performLiveRequests(liveScheduler.invalidate())
        synctexRecoveryArmed = false
        synctexRecoveryAttempted = false
        stopEmbeddedPreview(resetContext: true)
        // The popped-out preview renders this workspace's retained PDF —
        // it must not outlive the project it belongs to.
        closeDetachedPreview()
        for url in fileWatchers.keys { stopWatcher(for: url) }
        watchedFileStates.removeAll()
        for task in pendingDiskChecks.values { task.cancel() }
        pendingDiskChecks.removeAll()
        diskReads.removeAll()
        // In-flight saves finish before their sessions are torn down, and a
        // remote project uploads them before its mirror is let go.
        await waitForPendingWrites()
        pendingWrites.removeAll()
        lastOwnWrite.removeAll()
        await endRemoteSession()
        agent?.shutdown()
        agent?.stopConfigWatcher()
        completion?.shutdown()
        equationPreview?.shutdown()
        equationPreview = nil
        highlighter.detach()
        dropSplitPane()
        let brokerToClose = capabilityBroker
        let leaseToClose = capabilityLease
        let root = projectURL
        let sessions = registeredSessions
        sessions.forEach { $0.retire() }
        environment = nil
        backgroundEditors = [:]
        capabilityBroker = nil
        capabilityLease = nil
        registeredSessions.removeAll()
        folderScanGeneration &+= 1
        projectURL = nil
        terminalSession.setProject(nil)
        workspaceFolderMoves.removeAll()
        projectScanLimited = false
        setProjectInventory(files: [], directories: [])
        workspaceOperationNotice = nil
        workspaceSelectRequest = nil
        workspaceUndoManager.removeAllActions()
        openDocuments = []
        unsavedPaths = []
        closedDocuments = []
        editorViewStates.removeAll()
        vimRegister = VimRegister()
        activeDocumentURL = nil
        paneLayout.reset()
        documentSnapshot = nil
        agent = nil
        completion = nil
        latestBuiltPDF = nil
        retainedPDF = nil
        syncTeXBinding = nil
        // Retire in-flight SyncTeX refreshes/queries with the workspace.
        syncTeXEpoch = UUID()
        pinnedBuildTarget = nil
        automaticBuildTarget = nil
        documentProject = DocumentProject()
        projectWordCount = nil
        buildTargetMessage = nil
        consoleSection = .assistant
        outlineItems = []
        labelItems = []
        languageIndex = nil
        // A finished or still-buffered build's log and issues name this
        // project's files; the next project in the window never built.
        buildLogText = ""
        pendingLogText = ""
        buildIssues = []
        pendingBuildIssues = []
        staticIssues = []
        lintIssues = []
        lintTask?.cancel()
        lintTask = nil
        formatTask?.cancel()
        formatTask = nil
        grammarIssues = []
        grammarTask?.cancel()
        grammarTask = nil
        bibtexSnapshotCache = [:]
        // A pending import's reply is dropped (`owns`); its note and
        // Zotero slot go with the project.
        bibliographyNote = nil
        zoteroPick = nil
        structureGeneration &+= 1
        todoGeneration &+= 1
        bibliographyItems = []
        todoItems = []
        gitStatus = nil
        activeGitHeadText = nil
        gitStashes = []
        activeLineBlame = nil
        gitCommits = []
        gitBranches = []
        gitCommitMessage = ""
        gitSuggestBusy = false
        gitError = nil
        gitExpandedCommits = []
        gitCommitFiles = [:]
        gitCommitFilesBusy = []
        gitDiff = nil
        bibliographyCache = nil
        todoCache.removeAll()
        projectLabels = []
        citationKeys = []
        projectVocabulary = CompletionVocabulary()
        projectLabelCache = [:]
        resolverDiskCache = [:]
        structureTask?.cancel()
        structureTask = nil
        conflictCountTask?.cancel()
        conflictCountTask = nil
        phase = .noProject
        if let root {
            for session in sessions {
                _ = try? await registry.close(projectRoot: root, session: session)
            }
        }
        if let brokerToClose, let leaseToClose {
            try? await brokerToClose.endAccess(leaseToClose)
        }
        BufferRecovery.record()
        return generation
    }

    /// Reveals the assistant tab in the bottom console; used by the toolbar
    /// wand button and Edit → Send Selection to AI Assistant.
    func revealAssistant() {
        bottomPanelVisible = true
        consoleSection = .assistant
    }

    /// Wand-button toggle: hides the console when the assistant tab is the
    /// one already showing, otherwise reveals it on the assistant tab.
    func toggleAssistant() {
        if bottomPanelVisible && consoleSection == .assistant {
            bottomPanelVisible = false
        } else {
            revealAssistant()
        }
    }

    /// Sends the current editor selection to the assistant composer so the
    /// user can ask about it directly (Edit → Send Selection to AI Assistant).
    func sendSelectionToAssistant() {
        guard let range = environment?.editor.selectedRange, range.length > 0,
              let text = documentSnapshot?.text,
              range.location + range.length <= (text as NSString).length else { return }
        let selection = (text as NSString).substring(with: range)
        revealAssistant()
        agent?.insertIntoComposer("```\n\(selection)\n```\n")
    }

    /// Watches the editor's selection changes and mirrors the dragged range
    /// into the assistant's selection-attachment chip — the agent always
    /// knows what the user is pointing at, like the reference IDE's
    /// selection-to-chat flow.
    private func observeEditorSelection() {
        if let selectionObserver { NotificationCenter.default.removeObserver(selectionObserver) }
        selectionObserver = nil
        agent?.updateSelectionAttachment(nil)
        guard let textView = environment?.editor.textView else { return }
        selectionObserver = NotificationCenter.default.addObserver(
            forName: NSTextView.didChangeSelectionNotification,
            object: textView,
            queue: .main
        ) { [weak self] _ in
            Task { @MainActor [weak self] in
                self?.syncSelectionAttachment()
                self?.syncCaretStatus()
            }
        }
        syncCaretStatus()
    }

    private func syncCaretStatus() {
        selectionWordsTask?.cancel()
        guard let textView = environment?.editor.textView else {
            caret.status = nil
            return
        }
        let text = textView.string as NSString
        let range = textView.selectedRange()
        guard NSMaxRange(range) <= text.length else { return }
        let (line, offset) = EditorContainerView.Coordinator.lineAndColumn(for: range.location, in: textView)
        let column = text.substring(with: NSRange(location: range.location - offset, length: offset)).unicodeScalars.count + 1
        // The selection keeps its last count until the debounced recount lands.
        let previousWords = range.length == 0 ? 0 : caret.status?.selectedWords ?? 0
        let status = CaretStatus(line: line, column: column, selectedWords: previousWords)
        if caret.status != status { caret.status = status }
        guard range.length > 0 else { return }
        let selected = text.substring(with: range)
        let markdown = activeDocumentIsMarkdown
        selectionWordsTask = Task { @MainActor [weak self] in
            try? await Task.sleep(for: .milliseconds(120))
            guard !Task.isCancelled else { return }
            let words = await Task.detached(priority: .userInitiated) { Self.countWords(selected, markdown: markdown) }.value
            guard !Task.isCancelled, let self else { return }
            self.caret.status?.selectedWords = words
        }
    }

    nonisolated static func countWords(_ text: String, markdown: Bool) -> Int {
        markdown ? text.split(whereSeparator: \.isWhitespace).count : ProseText.wordCount(text)
    }

    private func syncSelectionAttachment() {
        guard let agent else { return }
        // The live text view, like syncCaretStatus: the published snapshot
        // trails edits, and its offsets need not match this selection.
        let textView = environment?.editor.textView
        let range = textView?.selectedRange() ?? NSRange(location: 0, length: 0)
        guard let textView, range.length > 0, NSMaxRange(range) <= (textView.string as NSString).length else {
            agent.updateSelectionAttachment(nil)
            return
        }
        let selected = (textView.string as NSString).substring(with: range)
        // Two lookups in the cached line starts; the end is exclusive, so a
        // selection ending just after a newline reaches the next line.
        let startLine = EditorContainerView.Coordinator.lineAndColumn(for: range.location, in: textView).0
        let endLine = EditorContainerView.Coordinator.lineAndColumn(for: NSMaxRange(range), in: textView).0
        let path = documentSnapshot?.path.rawValue ?? activeDocumentURL?.lastPathComponent ?? "document"
        agent.updateSelectionAttachment(AgentSelectionAttachment(
            path: path, startLine: startLine, endLine: endLine, text: selected
        ))
    }

    /// The fire-time gates for inline completion — setting toggle, .tex
    /// extension, project root for the subprocess cwd, and the file name
    /// that lands in the prompt header.
    private func completionContext() -> GhostCompletionCoordinator.Context {
        var context = GhostCompletionCoordinator.Context()
        context.projectRoot = projectURL
        context.enabled = settings.aiAutocompletion
        context.model = settings.aiAutocompletionModel.trimmingCharacters(in: .whitespacesAndNewlines)
        context.isTeX = activeDocumentURL?.pathExtension.lowercased() == "tex"
        context.fileName = documentSnapshot?.path.rawValue
            ?? activeDocumentURL?.lastPathComponent
            ?? "document.tex"
        return context
    }

    /// The live context folded into every agent prompt: which document is
    /// open, its text, the selection, the project file list, and the most
    /// recently built PDF preview.
    private func agentContext() -> AgentContextSnapshot {
        var context = AgentContextSnapshot()
        context.projectRoot = projectURL
        context.activePath = documentSnapshot?.path.rawValue
        context.activeText = documentSnapshot?.text
        if let text = documentSnapshot?.text,
           let range = environment?.editor.selectedRange,
           range.length > 0,
           range.location + range.length <= (text as NSString).length {
            context.selectionText = (text as NSString).substring(with: range)
        }
        context.projectFiles = projectRelativeFiles.map(\.path)
        // A success of the previous target is not this target's PDF.
        if case let .succeeded(pdf, _) = buildState, let path = latestBuiltPDFName {
            context.pdfData = pdf
            context.pdfPath = path
        }
        return context
    }

    // MARK: - SyncTeX

    /// `sourceRelativePath` is the project-relative main the build ran
    /// on — the SyncTeX mapper anchors recorded inputs on it, never on
    /// the (possibly hidden `.pitex-live`) PDF folder.
    func refreshSyncTeXBinding(pdfURL: URL, sourceRelativePath: String) async {
        guard let root = projectURL else {
            syncTeXState = .unavailable("SyncTeX is unavailable until a successful build produces matching metadata.")
            return
        }
        let context = projectGeneration
        let epoch = syncTeXEpoch
        do {
            let embeddedContext = embeddedPreviewSyncTeXBindingContext(for: pdfURL)
            let binding = try await syncTeXRunner.refreshBinding(
                projectRoot: root,
                pdfURL: pdfURL,
                // A restored/existing PDF has no build identifier; the
                // .synctex fingerprint still keeps stale results failing closed.
                buildID: embeddedContext.isEmbeddedPreview
                    ? "embedded-preview"
                    : (activeBuildID?.rawValue ?? "existing-pdf"),
                mainRelativePath: sourceRelativePath,
                displayedPDF: retainedPDF?.data,
                bufferValidatedSources: embeddedContext.bufferValidatedSources,
                isEmbeddedPreview: embeddedContext.isEmbeddedPreview
            )
            // The await may have raced a build start, workspace switch or
            // target change — this binding belongs to the older context.
            guard syncTeXEpoch == epoch,
                  projectGeneration == context,
                  projectURL == root else { return }
            syncTeXBinding = binding
            syncTeXBindingFailure = nil
            syncTeXState = .current
        } catch {
            guard syncTeXEpoch == epoch,
                  projectGeneration == context,
                  projectURL == root else { return }
            syncTeXBinding = nil
            let reason = (error as? SyncTeXSupportError) == .budgetExceeded
                ? error.localizedDescription : "SyncTeX metadata could not be loaded for this build."
            syncTeXBindingFailure = (epoch, reason)
            syncTeXState = .unavailable(reason)
        }
    }

    /// Why the current build's metadata did not bind, so that a click which
    /// finds no binding can say it again.
    private var currentSyncTeXBindingFailure: String? {
        syncTeXBindingFailure.flatMap { $0.epoch == syncTeXEpoch ? $0.reason : nil }
    }

    /// Lazily binds SyncTeX to the PDF on disk so Cmd-click navigation works
    /// for documents rendered before this session as well as fresh builds.
    private func ensureSyncTeXBinding() async {
        guard !isBuilding else { return }
        await restoreBuiltPreview()
    }

    /// Reopen the main document's PDF, including when a chapter or .bib file
    /// was opened first. Switching within that document keeps its preview.
    private func restoreBuiltPreview() async {
        guard !isBuilding, let root = projectURL, let source = buildSourceURL(),
              let relative = try? Self.relativePath(for: source, root: root).rawValue else { return }
        let context = projectGeneration
        let epoch = syncTeXEpoch
        // An editing preview is session-owned (its artifacts may already be
        // released) — it is never re-read as a project build output.
        if let retained = retainedPDF, retained.isEmbeddedPreview, retained.sourceTarget == relative { return }
        let keepRetained = retainedPDF?.sourceTarget == relative
        // Already bound to the retained output: every Cmd-click lands here,
        // and query-time validation still fails closed if the PDF changed.
        if keepRetained, let retained = retainedPDF, let binding = syncTeXBinding,
           binding.pdfURL == root.appendingPathComponent(retained.artifactPath)
               .resolvingSymlinksInPath().standardizedFileURL { return }
        // No binding came of the retained PDF last time and the file has not
        // changed since: a tab switch does not read up to 50 MiB again.
        let retainedStamp = keepRetained ? retainedPDF.flatMap { FileStamp.regularFile(root.appendingPathComponent($0.artifactPath)) } : nil
        if let retainedStamp, let checked = unboundRetainedPDFStamp,
           checked.path == retainedPDF?.artifactPath, checked.stamp == retainedStamp { return }
        let names: [String]
        var usableNames: [String] = []
        if keepRetained, let retained = retainedPDF {
            names = [retained.artifactPath]
        } else {
            let candidates = BuiltPDF.previewCandidates(
                for: relative, latest: latestBuiltPDF, livePath: Self.livePDFPath(forSourcePath: relative), in: root)
            usableNames = candidates.filter {
                synctexCompanionUsable(pdfURL: root.appendingPathComponent($0))
            }
            names = usableNames + candidates.filter { !usableNames.contains($0) }
        }
        var chosen: (name: String, data: Data)?
        var oversizedCandidate: String?
        for candidate in names {
            let url = root.appendingPathComponent(candidate)
            // A FIFO or device swapped in at the path is refused, never waited on.
            do {
                let bytes = try await Task.detached(priority: .userInitiated) {
                    try RegularFile.read(url, maxBytes: Self.maxPreviewPDFBytes)
                }.value
                guard bytes.starts(with: Data("%PDF".utf8)) else { continue }
                chosen = (candidate, bytes)
                break
            } catch RegularFile.ReadError.tooLarge {
                // R6BM-19: a regular %PDF over the preview cap stops candidate
                // fallback so an older live PDF never masquerades as the latest build.
                if Self.isOversizedRegularPDF(url) {
                    oversizedCandidate = candidate
                    break
                }
            } catch {
                continue
            }
        }
        // R10M-05: a target switch, a build or a project change during the
        // read owns the preview now; this PDF belongs to the old state.
        guard projectGeneration == context, projectURL == root, syncTeXEpoch == epoch, !isBuilding,
              buildSourceURL() == source else { return }
        if let oversizedCandidate {
            latestBuiltPDF = BuiltPDF(path: oversizedCandidate, source: relative)
            retainedPDF = nil
            syncTeXBinding = nil
            buildState = .unavailable("The built PDF exceeds the preview size limit (\(Self.maxPreviewPDFBytes / (1024 * 1024)) MB).")
            syncTeXState = .unavailable("SyncTeX is unavailable for a PDF that exceeds the preview size limit.")
            return
        }
        guard let (name, data) = chosen else {
            if latestBuiltPDFName == nil {
                syncTeXBinding = nil
                buildState = .unavailable("Build the main document to create its PDF preview.")
                syncTeXState = .unavailable("SyncTeX requires a completed build of the main document.")
            }
            return
        }
        let pdf = root.appendingPathComponent(name)
        if let retained = retainedPDF, retained.artifactPath == name {
            guard data == retained.data else {
                // A failed/cancelled build may have left a torn artifact at
                // this path — it is not the retained output, and its partial
                // metadata must not lazily bind to the last good PDF.
                syncTeXBinding = nil
                syncTeXState = .unavailable("SyncTeX is unavailable until a successful build produces matching metadata.")
                return
            }
            if syncTeXBinding != nil { return }
        } else {
            retainedPDF = RetainedPDF(data: data, artifactPath: name, sourceTarget: relative)
            latestBuiltPDF = BuiltPDF(path: name, source: relative)
            buildState = .succeeded(pdf: data, log: buildLogText)
        }
        let usable = usableNames.contains(name)
        if usable || keepRetained {
            await refreshSyncTeXBinding(pdfURL: pdf, sourceRelativePath: relative)
        }
        // A stamp from within the file system's timestamp resolution may hide a later write.
        if keepRetained, syncTeXBinding == nil, let retainedStamp, !retainedStamp.isRecent(Date()) {
            unboundRetainedPDFStamp = (name, retainedStamp)
        } else {
            unboundRetainedPDFStamp = nil
        }
        if !usable && !keepRetained {
            armSynctexRecovery()
        }
    }

    private func armSynctexRecovery() {
        guard !synctexRecoveryArmed, !synctexRecoveryAttempted else { return }
        synctexRecoveryAttempted = true
        synctexRecoveryArmed = true
        requestEmbeddedPreviewFlush()
    }

    func invalidateSyncTeXForBuild() {
        invalidateSyncTeX(reason: "SyncTeX will be refreshed after the build completes.")
    }

    /// Bumping the epoch retires any in-flight refresh or query along with
    /// the published binding — a late result from the build or preview
    /// that just superseded this state attaches to nothing.
    func invalidateSyncTeX(reason: String) {
        syncTeXEpoch = UUID()
        syncTeXBinding = nil
        syncTeXState = .unavailable(reason)
    }

    /// Forward sync: editor selection → PDF highlight.
    func syncForward() async {
        guard let text = documentSnapshot?.text,
              let editor = environment?.editor else {
            syncTeXState = .unavailable("SyncTeX requires a completed build.")
            return
        }
        let cursor = min(editor.selectedRange.location, (text as NSString).length)
        let position = Self.lineAndColumn(in: text, at: cursor)
        await syncForward(line: position.line, column: position.column)
    }

    /// The 1-based line and the UTF-16 column of `offset` in `text`, with
    /// lines ending at LF, CRLF or a lone CR, as TeX ends them.
    /// 1-based line and UTF-16 column of `utf8Offset` in `source`, whose `lines` count UTF-8.
    nonisolated static func lineAndColumn(in source: String, utf8Offset: Int, lines: TeXLines) -> (line: Int, column: Int) {
        let line = lines.line(at: utf8Offset)
        let start = lines.start(ofLine: line)
        let prefix = source.utf8.dropFirst(start).prefix(max(0, utf8Offset - start))
        return (line, String(decoding: prefix, as: UTF8.self).utf16.count)
    }

    nonisolated static func lineAndColumn(in text: String, at offset: Int) -> (line: Int, column: Int) {
        let lines = LineBlock.lines((text as NSString).substring(to: offset))
        let current = lines.last.flatMap { $0.terminator.isEmpty ? $0.body : nil }
        return (lines.count + (current == nil ? 1 : 0), current.map { (String($0) as NSString).length } ?? 0)
    }

    /// Non-blocking check that an oversized path is a regular `%PDF` file.
    private nonisolated static func isOversizedRegularPDF(_ url: URL) -> Bool {
        var info = stat()
        guard stat(url.path, &info) == 0, info.st_mode & S_IFMT == S_IFREG else { return false }
        let fd = Darwin.open(url.path, O_RDONLY | O_NONBLOCK | O_CLOEXEC)
        guard fd >= 0 else { return false }
        defer { _ = Darwin.close(fd) }
        guard fstat(fd, &info) == 0, info.st_mode & S_IFMT == S_IFREG else { return false }
        var header = [UInt8](repeating: 0, count: 4)
        let count = Darwin.read(fd, &header, 4)
        return count == 4 && header == [0x25, 0x50, 0x44, 0x46]
    }

    /// R6BM-20: when live compile is off and the preview is a final build PDF,
    /// unsaved edits in any bound TeX source make SyncTeX line numbers stale.
    private func unsavedSyncTeXRefusal() async -> String? {
        guard retainedPDF?.isEmbeddedPreview != true, !settings.liveCompileEnabled else { return nil }
        let reason = "The source has unsaved edits since the last build; save and rebuild to refresh SyncTeX."
        if environment?.editor.hasPendingChanges == true,
           let ext = activeDocumentURL?.pathExtension.lowercased(),
           ext != "md" && ext != "markdown" {
            return reason
        }
        for session in registeredSessions {
            let ext = (session.path.rawValue as NSString).pathExtension.lowercased()
            if ext == "md" || ext == "markdown" { continue }
            let snap = await session.snapshot()
            if snap.saveState != .clean {
                return reason
            }
        }
        return nil
    }

    /// Forward sync at an explicit position — used by the editor's
    /// Cmd-click gesture (the reference editor's Ctrl-click equivalent).
    func syncForward(line: Int, column: Int) async {
        // The position is in this document: a tab switch while the binding
        // loads must not look it up in another file.
        let requested = activeDocumentURL
        await ensureSyncTeXBinding()
        if let refusal = await embeddedPreviewSyncTeXRefusal() {
            syncTeXState = .stale(refusal)
            return
        }
        if let refusal = await unsavedSyncTeXRefusal() {
            syncTeXState = .stale(refusal)
            return
        }
        guard activeDocumentURL == requested else { return }
        guard let binding = syncTeXBinding,
              let url = requested else {
            syncTeXState = .unavailable(currentSyncTeXBindingFailure ?? "SyncTeX requires a completed build.")
            return
        }
        let epoch = syncTeXEpoch
        let context = projectGeneration
        do {
            let match = try await syncTeXRunner.forward(
                binding: binding,
                sourceURL: url,
                line: line,
                column: column
            )
            // The query may have raced a build start or binding refresh —
            // its hit belongs to the older PDF and must not highlight.
            guard syncTeXEpoch == epoch,
                  projectGeneration == context,
                  syncTeXBinding == binding else { return }
            NotificationCenter.default.post(
                name: .syncTeXHighlightRequested,
                object: self,
                userInfo: [
                    "page": match.pdf.page,
                    "x": match.h,
                    "y": match.v,
                    "width": match.width,
                    "height": match.height,
                ]
            )
            // While detached, the destination lives in the popped-out
            // window — restore and raise it (without stealing editor
            // key) so the highlight is actually visible.
            if let detached = detachedPreviewWindow {
                if detached.isMiniaturized { detached.deminiaturize(nil) }
                detached.orderFront(nil)
            }
        } catch let error as SyncTeXQueryError {
            // A stale query's failure must not overwrite a newer
            // binding's status.
            guard syncTeXEpoch == epoch,
                  projectGeneration == context,
                  syncTeXBinding == binding else { return }
            switch error {
            case .staleResult: syncTeXState = .stale("SyncTeX results no longer match the current PDF.")
            case .ambiguousMatch(let count): syncTeXState = .ambiguous("\(count) matches; the source is ambiguous.")
            case .noMatch: syncTeXState = .stale("No SyncTeX location matched the cursor position.")
            default: syncTeXState = .stale("SyncTeX output could not be parsed.")
            }
        } catch {
            guard syncTeXEpoch == epoch,
                  projectGeneration == context,
                  syncTeXBinding == binding else { return }
            syncTeXState = .stale("SyncTeX lookup failed.")
        }
    }

    /// Inverse sync: PDF click → editor position.
    func syncInverse(page: Int, point: SyncTeXCore.PDFPoint) async {
        await ensureSyncTeXBinding()
        if let refusal = await embeddedPreviewSyncTeXRefusal() {
            syncTeXState = .stale(refusal)
            return
        }
        if let refusal = await unsavedSyncTeXRefusal() {
            syncTeXState = .stale(refusal)
            return
        }
        guard let binding = syncTeXBinding, let root = projectURL else {
            NSLog("[SyncTeX] inverse dropped: no binding/root")
            if let reason = currentSyncTeXBindingFailure { syncTeXState = .unavailable(reason) }
            return
        }
        let epoch = syncTeXEpoch
        let context = projectGeneration
        do {
            let match = try await syncTeXRunner.inverse(binding: binding, page: page, point: point)
            // Inverse jumps mutate the editor — verify this result still
            // belongs to the binding and workspace it was issued under.
            guard syncTeXEpoch == epoch,
                  projectGeneration == context,
                  projectURL == root,
                  syncTeXBinding == binding else { return }
            NSLog("[SyncTeX] inverse page=\(page) x=\(point.x) y=\(point.y) -> \(match.source.path.value):\(match.source.line)")
            let fileURL = root.appendingPathComponent(match.source.path.value).standardizedFileURL
            let resolved = fileURL.resolvingSymlinksInPath()
            if projectFile(resolvedTo: resolved) == nil {
                folderScanGeneration &+= 1
                projectFiles.append(fileURL)
                projectFiles.sort { $0.path.localizedStandardCompare($1.path) == .orderedAscending }
            }
            if resolved != activeDocumentURL?.resolvingSymlinksInPath() {
                await activateDocument(fileURL)
            }
            // activateDocument may have raced a workspace switch — the
            // same path can be open under a different context, and this
            // result must not jump in it.
            guard syncTeXEpoch == epoch,
                  projectGeneration == context,
                  projectURL == root,
                  syncTeXBinding == binding,
                  resolved == activeDocumentURL?.resolvingSymlinksInPath() else { return }
            // The click may have come from the detached preview window —
            // the target editor must come forward (de-miniaturized) to
            // receive the jump and focus. No-op when already key.
            present()
            jumpTo(line: match.source.line, column: match.source.column, highlight: settings.inverseSyncHighlight)
        } catch let error as SyncTeXQueryError {
            NSLog("[SyncTeX] inverse error: \(error)")
            guard syncTeXEpoch == epoch,
                  projectGeneration == context,
                  projectURL == root,
                  syncTeXBinding == binding else { return }
            switch error {
            case .staleResult: syncTeXState = .stale("SyncTeX results no longer match the current PDF.")
            case .ambiguousMatch(let count): syncTeXState = .ambiguous("\(count) matches; the PDF position is ambiguous.")
            case .noMatch: break
            default: break
            }
        } catch {
            NSLog("[SyncTeX] inverse error: \(error)")
        }
    }

    func jumpTo(line: Int, column: Int = 0, highlight: Bool = false) {
        guard let editor = environment?.editor else { return }
        // The live text view is authoritative — documentSnapshot trails edits
        // made since the last flush, which would misplace the caret.
        guard let storage = editor.textView.textStorage else { return }
        let nsText = storage.string as NSString
        // Every line number (search hits, issues, Go to Line, SyncTeX, the
        // gutter and folds) counts TeX lines (`TeXLineEnd`): LF, CRLF, lone CR.
        let starts = EditorAnalysis.shared(for: storage).lineStarts
        let lineIndex = min(max(line, 1), starts.count) - 1
        let location = starts[lineIndex]
        var contentsEnd = location
        while contentsEnd < nsText.length, !TeXLineEnd.isBreak(nsText.character(at: contentsEnd)) { contentsEnd += 1 }
        let target = location + min(max(column, 0), contentsEnd - location)
        if let folds = editor.textView.layoutManager?.delegate as? FoldEngine {
            for region in folds.regions where region.folded && region.hiddenLineRange.contains(lineIndex) {
                folds.unfold(atLine: region.headerLine)
            }
        }
        editor.revealSelection(NSRange(location: target, length: 0), highlight: highlight)
    }

    // MARK: - External change monitoring

    func startWatcher(for url: URL) {
        stopWatcher(for: url)
        let descriptor = Darwin.open(url.path, O_EVTONLY)
        guard descriptor >= 0 else { return watchFolder(for: url) }
        let source = DispatchSource.makeFileSystemObjectSource(
            fileDescriptor: descriptor,
            eventMask: [.write, .delete, .rename, .attrib],
            queue: .main
        )
        source.setEventHandler { [weak self, weak source] in
            let attributeOnly = source?.data == .attrib
            Task { @MainActor in self?.fileChangedOnDisk(url, attributeOnly: attributeOnly) }
        }
        source.setCancelHandler { Darwin.close(descriptor) }
        source.resume()
        fileWatchers[url] = source
        watchedFileStates[url] = WatchedFileState(path: url.path)
    }

    /// A missing file has no descriptor to watch: walk up to the nearest
    /// existing ancestor folder until the parent/file returns, then re-arm.
    private func watchFolder(for url: URL) {
        var folder = url.deletingLastPathComponent().standardizedFileURL
        var descriptor: Int32 = -1
        while descriptor < 0 {
            descriptor = Darwin.open(folder.path, O_EVTONLY)
            if descriptor >= 0 { break }
            let parent = folder.deletingLastPathComponent().standardizedFileURL
            if parent.path == folder.path { return }
            folder = parent
        }
        let watchedFolder = folder
        let source = DispatchSource.makeFileSystemObjectSource(
            fileDescriptor: descriptor,
            eventMask: [.write, .rename, .delete],
            queue: .main
        )
        source.setEventHandler { [weak self, weak source] in
            Task { @MainActor in
                guard let self, let source, self.fileWatchers[url] as AnyObject? === source as AnyObject else { return }
                if FileManager.default.fileExists(atPath: url.path) {
                    self.fileChangedOnDisk(url, attributeOnly: false)
                } else if watchedFolder != url.deletingLastPathComponent().standardizedFileURL,
                          FileManager.default.fileExists(atPath: url.deletingLastPathComponent().path) {
                    self.startWatcher(for: url)
                } else if !FileManager.default.fileExists(atPath: watchedFolder.path) {
                    self.startWatcher(for: url)
                }
            }
        }
        source.setCancelHandler { Darwin.close(descriptor) }
        source.resume()
        fileWatchers[url] = source
        watchedFileStates[url] = WatchedFileState(path: url.path)
    }

    /// R6M-29: when a local window becomes key, reconcile open sessions against
    /// disk and re-arm any watcher whose parent folder was replaced while inactive.
    func reconcileLocalSessionsOnActivate() {
        guard remote == nil, let root = projectURL, !isClosing else { return }
        let urls = registeredSessions.map { root.appendingPathComponent($0.path.rawValue).standardizedFileURL }
        guard !urls.isEmpty else { return }
        let generation = projectGeneration
        Task { @MainActor [weak self] in
            guard let self, self.projectGeneration == generation else { return }
            for url in urls {
                guard self.projectGeneration == generation else { return }
                // Same file at the path, unchanged since the watcher last saw it: its
                // descriptor still watches the path and there is nothing to read.
                if self.fileWatchers[url] != nil, let known = self.watchedFileStates[url],
                   WatchedFileState(path: url.path) == known { continue }
                self.startWatcher(for: url)
                await self.processDiskChange(url)
            }
        }
    }

    func stopWatcher(for url: URL) {
        fileWatchers.removeValue(forKey: url)?.cancel()
        watchedFileStates[url] = nil
    }

    private func fileChangedOnDisk(_ url: URL, attributeOnly: Bool) {
        // An attribute-only event (a read's access time, an extended attribute) for a file whose (device, inode, size, mtime, mode) is what it was at the
        // last processed event is not a change. Processing it re-reads the file, and that read raises the next such event: an endless ~150 ms loop
        // (each pass also re-requests an embedded-preview flush and refreshes git). Write/delete/rename events are never filtered; a failed stat is processed.
        if attributeOnly, let known = watchedFileStates[url], WatchedFileState(path: url.path) == known { return }
        watchedFileStates[url] = WatchedFileState(path: url.path)
        // Coalesce write bursts (the agent's edit tool may write several
        // times in quick succession) so the session compares against the
        // final on-disk content once, not every intermediate state.
        pendingDiskChecks[url]?.cancel()
        pendingDiskChecks[url] = Task { @MainActor in
            try? await Task.sleep(for: .milliseconds(120))
            guard !Task.isCancelled else { return }
            await processDiskChange(url)
            // A newer event or a close replaced this check while it read.
            guard !Task.isCancelled else { return }
            pendingDiskChecks[url] = nil
            refreshGit()
        }
        // The watcher fd is invalidated by rename/delete; re-arm it, on the
        // folder while nothing is at the path.
        startWatcher(for: url)
    }

    /// Applies the on-disk state of `url` to its document session. A clean
    /// session (no unsaved edits) adopts the disk content directly so
    /// agent-made edits surface in the editor without a conflict round-trip;
    /// a dirty session keeps its edits and flags a conflict instead.
    private func processDiskChange(_ url: URL) async {
        let generation = projectGeneration
        guard let root = projectURL,
              let session = registeredSessions.first(where: { session in
                  guard let path = try? Self.relativePath(for: url, root: root) else { return false }
                  return session.path == path
              }) else { return }
        // Any observed change of an open file (edit, replace, delete): the
        // helper re-stats what TeX read from disk on every update. A source
        // (`BuildInputs`) is in the flush key through its content
        // hash, so its change shows there; any other open file TeX may read
        // (a .md) is not, so its event forces the flush.
        requestEmbeddedPreviewFlush(force: !BuildInputs.contains(url.path))
        let read = UUID()
        diskReads[url] = read
        // A newer check of this file, a close or a replaced session took over
        // while this one waited: what it read is not the file's state now.
        func stillOwns() -> Bool {
            projectGeneration == generation && diskReads[url] == read && registeredSessions.contains { $0 === session }
        }
        let before = await session.snapshot()
        enum DiskReadResult: Sendable {
            case utf8(String, DiskContentHash)
            case unreadable(DiskContentHash?)
        }
        // Hoisted: a trailing closure can't sit inside a guard condition.
        let disk = await Task.detached(priority: .userInitiated) { () -> DiskReadResult in
            do {
                let text = try Self.readExactUTF8(url)
                return .utf8(text, DiskContentHash.hashing(text))
            } catch {
                // R6M-23: hash raw file bytes when the file exists on disk
                // but is not valid UTF-8, so Keep Mine can still detect changes.
                if FileManager.default.fileExists(atPath: url.path) {
                    let rawHash = (try? RegularFile.read(url, maxBytes: WorkspaceModel.maxTextBytes))
                        .map { DiskContentHash.hashing($0) }
                    return .unreadable(rawHash ?? .hashing(""))
                }
                return .unreadable(nil)
            }
        }.value
        await diskReadProbe?(url)
        guard stillOwns() else { return }
        let snapshot = await session.snapshot()
        guard stillOwns() else { return }
        // An edit or a save landed while the file was read: read it again
        // against that state rather than apply an older read over it.
        guard snapshot.revision == before.revision else { return await processDiskChange(url) }
        guard case let .utf8(diskText, observedHash) = disk else {
            // Deleted or unreadable: never replace content with nothing. Flag
            // a conflict only when unsaved in-memory edits are at stake. A
            // deletion is recorded as absent so Keep Mine can recreate the file.
            let observed: DiskContentHash?
            if case let .unreadable(hash) = disk { observed = hash } else { observed = nil }
            if snapshot.saveState != .clean, snapshot.conflict == nil,
               let updated = try? await session.applyTextNeutral(
                   .recordExternalChange(observedDiskHash: observed)
               ), stillOwns() {
                publishSessionSnapshot(updated, from: generation)
            }
            return
        }
        // Our own write put exactly this on disk — its session commit owns
        // the baseline, so it is not an external change. Anything else means
        // the disk moved past that write: drop the record so a later file
        // matching it byte-for-byte registers as external again.
        guard observedHash != lastOwnWrite[url.standardizedFileURL] else { return }
        if pendingWrites[url.standardizedFileURL] == nil && observedHash != snapshot.diskBaselineHash {
            lastOwnWrite[url.standardizedFileURL] = nil
        }
        guard observedHash != snapshot.diskBaselineHash, snapshot.conflict == nil else { return }
        // "Confirm before overwriting external changes" off → adopt the disk
        // version even over unsaved in-memory edits; on → flag a conflict.
        let adoptDisk = snapshot.saveState == .clean || !settings.confirmOverwrite
        if adoptDisk {
            if let updated = try? await session.apply(
                .resolveConflict(text: diskText, diskBaselineHash: observedHash),
                expectedRevision: snapshot.revision
            ), stillOwns() {
                // Background tabs have no documentSnapshot; their dot follows here.
                publishSessionSnapshot(updated, from: generation)
                if updated.contentHash != snapshot.contentHash { noteBackgroundInputEdit(session.path.rawValue) }
                await refreshEditors(showing: url)
            }
        } else if let updated = try? await session.applyTextNeutral(
            .recordExternalChange(observedDiskHash: observedHash)
        ), stillOwns() {
            publishSessionSnapshot(updated, from: generation)
        }
        guard stillOwns() else { return }
        diskReads[url] = nil
        // The flush requested at entry may have run before the adoption above
        // changed this session's hash (a non-active source raises no edit): ask
        // again so a changed hash reaches the helper. Unchanged — it is skipped.
        requestEmbeddedPreviewFlush()
        // A watched non-active file's labels/citations changed on disk too —
        // the stat key in the structure caches picks it up on this pass.
        scheduleStructureRefresh()
    }

    /// Records a session's new state, and shows it when its document is
    /// the active one of the project the request began in: relative paths
    /// repeat across projects, so the path alone does not say whose it is.
    /// Never replaces the shown snapshot with an older revision.
    private func publishSessionSnapshot(_ updated: DocumentSessionCore.DocumentSnapshot, from generation: UUID) {
        guard projectGeneration == generation else { return }
        noteSaveState(updated)
        guard RequestOrigin(generation: generation, snapshot: updated)
            .matches(generation: projectGeneration, snapshot: documentSnapshot),
              updated.revision >= documentSnapshot?.revision ?? 0 else { return }
        documentSnapshot = updated
    }

    // MARK: - Agent integration

    /// Persists every dirty open document so the agent's file tools observe
    /// the same content the editor shows. Returns a user-facing problem when
    /// a document cannot be persisted (e.g. unresolved conflict).
    @discardableResult
    /// Runs a rename, a move or its undo; see `fileOperationsInFlight`.
    func withFileOperation<T: Sendable>(_ operation: () async -> T) async -> T {
        fileOperationsInFlight += 1
        // At once: SwiftUI applies `.disabled` only on its next pass.
        environment?.editor.textView.isEditable = false
        let result = await operation()
        fileOperationsInFlight -= 1
        if fileOperationsInFlight == 0 {
            environment?.editor.textView.isEditable = !isClosing
            fileOperationWaiters.forEach { $0.resume() }
            fileOperationWaiters.removeAll()
        }
        return result
    }

    /// A save or a close from outside a running file operation starts after it, at the paths the
    /// files then have. The operation's own calls pass `insideFileOperation`.
    func waitForFileOperations() async {
        while fileOperationsInFlight > 0 {
            await withCheckedContinuation { fileOperationWaiters.append($0) }
        }
    }

    func persistDirtySessions(onlyPaths: Set<String>? = nil, insideFileOperation: Bool = false) async -> String? {
        if !insideFileOperation { await waitForFileOperations() }
        guard let root = projectURL else { return nil }
        let generation = documentLoadGeneration
        let project = projectGeneration
        var savedAny = false
        var problems: [String] = []
        func publishActiveAndFlush() async {
            if let snapshot = documentSnapshot, documentLoadGeneration == generation,
               let session = registeredSessions.first(where: { $0.path == snapshot.path }) {
                publishSessionSnapshot(await session.snapshot(), from: project)
            }
            if savedAny { requestEmbeddedPreviewFlush() }
        }
        for session in registeredSessions {
            let sessionSnapshot = await session.snapshot()
            if let onlyPaths, !onlyPaths.contains(sessionSnapshot.path.rawValue) { continue }
            if sessionSnapshot.saveState == .conflicted {
                problems.append("The file \(sessionSnapshot.path.rawValue) has an unresolved external-change conflict. Resolve it before saving.")
                continue
            }
            guard sessionSnapshot.saveState == .dirty else { continue }
            let fileURL = root.appendingPathComponent(sessionSnapshot.path.rawValue)
            let result = await enqueueSessionWrite(
                url: fileURL,
                session: session,
                shouldWrite: { $0.saveState == .dirty },
                baseline: { $0.diskBaselineHash }
            ).value
            if case .saved = result.kind { savedAny = true }
            switch result.kind {
            case .saved, .skipped:
                // A conflict recorded while the write was queued blocks
                // the run the same way the pre-check above does.
                if result.snapshot.saveState == .conflicted {
                    problems.append("The file \(result.snapshot.path.rawValue) has an unresolved external-change conflict. Resolve it before saving.")
                }
            case .saveConflict:
                problems.append("The file \(result.snapshot.path.rawValue) changed on disk while saving. Resolve the conflict first.")
            case let .permissionFailure(path):
                problems.append(Self.readOnlyProblem(path))
            case .interruptedWrite:
                problems.append("The file \(result.snapshot.path.rawValue) could not be saved to disk.")
            }
        }
        await publishActiveAndFlush()
        return problems.isEmpty ? nil : problems.joined(separator: "\n")
    }

    /// After an agent run completes: adopt its edits into any session whose
    /// disk file changed while clean, and pick up source files the agent
    /// created so they appear in the project outline. `changed` names the
    /// project files the agent's edit and write tools or a pull changed.
    func refreshAfterAgentActivity(changed: [String] = [], mayHaveChangedFiles: Bool = true) async {
        // A turn that ran no tool able to write left the project as it was.
        guard mayHaveChangedFiles, let root = projectURL else { return }
        for session in registeredSessions {
            let url = root.appendingPathComponent(session.path.rawValue)
            await processDiskChange(url)
        }
        // A changed file no tab holds counts as an edit (open ones were
        // counted above), so the preview carrying it rises above a final
        // build's floor. Only these: a read-only turn keeps the final PDF.
        let open = Set(registeredSessions.map(\.path.rawValue))
        for path in Set(changed) where !open.contains(path) { noteBackgroundInputEdit(path) }
        // The walk leaves the main actor: it runs after every agent turn and pull.
        await refreshInventory()
        // R6M-100: refresh outline, labels, BibTeX, TODOs, and completion keys
        // even when only unopened files were modified.
        scheduleStructureRefresh()
        // The agent's tools (or a remote pull) may have rewritten project
        // files no editor has open — inputs the preview engine reads from
        // disk.
        requestEmbeddedPreviewFlush(force: true)
    }

    // MARK: - Sidebar structure

    /// Debounced like the syntax highlighter: parsing outline/labels is
    /// O(document) and bibliography reads hit disk, so neither belongs on
    /// the per-keystroke path.
    private var structureTask: Task<Void, Never>?
    private var conflictCountTask: Task<Void, Never>?

    /// Counts the active document's conflict blocks off the main actor, once
    /// typing pauses; a count for an older revision or document is dropped.
    private func scheduleConflictCount(documentChanged: Bool) {
        conflictCountTask?.cancel()
        // Another document's count is never shown while this one's is pending.
        if documentChanged, mergeConflictCount != 0 { mergeConflictCount = 0 }
        guard let snapshot = documentSnapshot else { return }
        let origin = RequestOrigin(generation: projectGeneration, snapshot: snapshot)
        conflictCountTask = Task { @MainActor [weak self] in
            if !documentChanged { try? await Task.sleep(for: EditorTiming.analysisDebounce) }
            guard !Task.isCancelled else { return }
            let count = await Task.detached(priority: .utility) { GitSupport.findConflictBlocks(snapshot.text).count }.value
            guard let self, !Task.isCancelled,
                  origin.isCurrent(generation: projectGeneration, snapshot: documentSnapshot) else { return }
            if mergeConflictCount != count { mergeConflictCount = count }
        }
    }

    func scheduleStructureRefresh() {
        structureTask?.cancel()
        structureTask = Task { @MainActor [weak self] in
            try? await Task.sleep(for: EditorTiming.analysisDebounce)
            guard !Task.isCancelled else { return }
            self?.refreshStructure()
        }
    }

    /// Rebuilds the Outline / Labels / BibTeX / TODOs sidebar data from the
    /// active document text, the project's .bib files, and its .tex files.
    private func refreshStructure() {
        structureGeneration &+= 1
        todoGeneration &+= 1
        let myStructureGen = structureGeneration
        let myTodoGen = todoGeneration
        let myProjectGen = projectGeneration
        let snapshot = documentSnapshot
        let root = projectURL
        let text = snapshot?.text ?? ""
        let markdown = activeDocumentIsMarkdown
        let activeRevision = snapshot?.revision ?? 0
        // The active .tex document's TODOs parse off-actor with the rest of
        // the structure data; refreshTodos stores them under the revision key.
        let activeTodo = activeDocumentURL.flatMap { url in
            url.pathExtension.lowercased() == "tex"
                ? (url, (try? Self.relativePath(for: url, root: root ?? url.deletingLastPathComponent()).rawValue)
                    ?? url.lastPathComponent)
                : nil
        }
        let active = activeDocumentURL
        let files = projectFiles
        let bibliographyMain = buildSourceURL() ?? active
        let buildMain = automaticBuildTarget
        let diskCache = resolverDiskCache
        let cachedBibliographyKey = bibliographyCache?.key
        let indexMain = buildSourceURL()
        let sessions = registeredSessions
        let bibtexCache = bibtexSnapshotCache
        let existingTodoCache = todoCache
        let existingLabelCache = projectLabelCache
        Task { @MainActor [weak self] in
            // Dirty non-active buffers feed the language index, which is built
            // off-actor with the disk reads.
            let buffers = await Self.unsavedTexts(of: sessions, root: root, except: snapshot?.documentID)
            let (count, projectCount, disk) = await Task.detached(priority: .userInitiated) {
                let wordCount = Self.countWords(text, markdown: markdown)
                let activeTodoItems = activeTodo.map { Self.parseTodos(text, file: $0.1, url: $0.0) }
                let disk = Self.readProjectDisk(
                    active: active, activeText: snapshot == nil ? nil : text, activeRevision: activeRevision,
                    activeTodoItems: activeTodoItems, bibliographyMain: bibliographyMain,
                    indexMain: indexMain, buildMain: buildMain, root: root, files: files, diskCache: diskCache,
                    bufferTexts: buffers, bibtexCache: bibtexCache, cachedBibliographyKey: cachedBibliographyKey,
                    todoCache: existingTodoCache, labelCache: existingLabelCache
                )
                return (wordCount, markdown ? nil : disk.projectWordCount, disk)
            }.value
            guard let self, projectGeneration == myProjectGen, projectURL == root else { return }
            // Parses check their own text or file date, so a superseded pass
            // still spares the next one from parsing an unchanged draft again.
            resolverDiskCache.merge(disk.diskCache) { _, parsed in parsed }
            guard structureGeneration == myStructureGen,
                  projectFiles == files,
                  buildSourceURL() == indexMain,
                  documentSnapshot?.documentID == snapshot?.documentID,
                  documentSnapshot?.revision == snapshot?.revision else { return }
            bibtexSnapshotCache = disk.bibtexCache
            if wordCount != count { wordCount = count }
            if projectWordCount != projectCount { projectWordCount = projectCount }
            // Outline, labels, TODOs, and completion keys all arrive prebuilt
            // from the detached pass so main-actor application only assigns state.
            refreshBibliography(disk, resolverInputsCurrent: automaticBuildTarget == buildMain && projectFiles == files)
            if todoGeneration == myTodoGen {
                refreshTodos(precomputed: disk.todos)
            }
            refreshCompletionKeys(disk: disk)
        }
    }

    /// The unsaved text of every open document but `active`, by canonical file.
    nonisolated private static func unsavedTexts(
        of sessions: [DocumentSessionCore.DocumentSession], root: URL?, except active: StableDocumentID?
    ) async -> [URL: String] {
        guard let root else { return [:] }
        var buffers: [URL: String] = [:]
        for session in sessions {
            let open = await session.snapshot()
            guard open.saveState != .clean, open.documentID != active else { continue }
            let url = root.appendingPathComponent(open.path.rawValue)
            buffers[url.resolvingSymlinksInPath().standardizedFileURL] = open.text
        }
        return buffers
    }

    private struct IndexedStructure: Sendable {
        var index: ProjectLanguageIndex
        var root: String
        var isProject: Bool
        var bibitems: [String]
        var outline: [DocumentOutlineItem]
        var labels: [DocumentLabelItem]
        var labelDetails: [String: String]
        var issues: [BuildIssueRecord]
    }

    private struct TodoCacheEntry: Sendable {
        let key: String
        let items: [DocumentTodoItem]
    }

    private struct TodoScanResult: Sendable {
        var items: [DocumentTodoItem]
        var cache: [URL: TodoCacheEntry]
    }

    private struct ProjectLabelCacheEntry: Sendable {
        let key: FileStamp
        let labels: Set<String>
        let vocabulary: CompletionVocabulary
    }

    private struct ProjectLabelScanResult: Sendable {
        var scannedLabels: Set<String>
        var vocabulary: CompletionVocabulary
        var cache: [URL: ProjectLabelCacheEntry]
    }

    /// What a structure refresh needs from disk. On a 2,000-file project the
    /// stats, parses, TODO scans, and label scans all run off the main actor.
    private struct ProjectDisk: Sendable {
        var project: DocumentProject
        var projectWordCount: Int?
        var diskCache: [URL: TeXProjectResolver.DiskEntry]
        var bibliographyKey: [String]
        /// nil when `bibliographyKey` matches the cached parse.
        var bibliography: [BibliographyItem]?
        /// The entries of each .bib with unsaved edits in a background tab.
        var unsavedBibliographies: [(url: URL, items: [BibliographyItem])]
        /// The settled disk version of every project .tex file.
        var stamps: [URL: FileStamp]
        var indexedStructure: IndexedStructure?
        var bibtexCache: [URL: (stamp: FileStamp, snapshot: LanguageFileSnapshot)]
        var todos: TodoScanResult
        var projectLabels: ProjectLabelScanResult
    }

    nonisolated private static func readProjectDisk(
        active: URL?, activeText: String?, activeRevision: UInt64, activeTodoItems: [DocumentTodoItem]?,
        bibliographyMain: URL?, indexMain: URL?, buildMain: URL?, root: URL?,
        files: [URL], diskCache: [URL: TeXProjectResolver.DiskEntry],
        bufferTexts: [URL: String], bibtexCache: [URL: (stamp: FileStamp, snapshot: LanguageFileSnapshot)],
        cachedBibliographyKey: [String]?,
        todoCache: [URL: TodoCacheEntry],
        labelCache: [URL: ProjectLabelCacheEntry]
    ) -> ProjectDisk {
        var resolver = TeXProjectResolver()
        resolver.diskCache = diskCache
        if let active, let activeText { resolver.activeText = (active, activeText) }
        let bibFiles = resolver.bibliographyFiles(main: bibliographyMain, files: files)
        let project = resolver.documentProject(active: active, main: buildMain, root: root, files: files)
        resolver.bufferTexts = bufferTexts
        var bibtexCache = bibtexCache
        let indexed = resolver.languageIndex(main: indexMain, active: active, bibliographies: bibFiles,
                                             bibtexCache: &bibtexCache)
        let indexedStructure = buildIndexedStructure(indexed, projectURL: root)
        // An unsettled .bib gets a key of its own, so it is parsed again.
        let key = bibFiles.map { "\($0.path)#\(modificationTime($0).map { "\($0)" } ?? UUID().uuidString)" }
        let tex = files.filter { $0.pathExtension.lowercased() == "tex" }
        let stamps = settledStamps(tex)
        let todos = scanTodos(
            texFiles: tex, active: active, activeText: activeText, activeRevision: activeRevision,
            activeItems: activeTodoItems, stamps: stamps, root: root,
            resolver: &resolver, existingCache: todoCache
        )
        let labels = scanProjectLabels(
            texFiles: tex, active: active, activeText: activeText, stamps: stamps,
            resolver: &resolver, existingCache: labelCache
        )
        let projectWordCount = resolver.projectWordCount(main: indexMain, active: active)
        return ProjectDisk(
            project: project, projectWordCount: projectWordCount, diskCache: resolver.diskCache, bibliographyKey: key,
            bibliography: key == cachedBibliographyKey ? nil : parseBibliography(files: bibFiles, root: root),
            unsavedBibliographies: bibFiles.compactMap { file in
                bufferTexts[resolver.canonical(file)].map { (url: file, items: parseBibliographyItems(in: $0, url: file, root: root)) }
            },
            stamps: stamps, indexedStructure: indexedStructure, bibtexCache: bibtexCache,
            todos: todos, projectLabels: labels
        )
    }

    /// The file's modification as `stat` tells it (device, inode, size, both
    /// times: a `FileStamp`), or nil while it is so recent that a write in the same clock
    /// tick could leave it as it is: nothing keyed on it is kept (MAC-28).
    nonisolated private static func modificationTime(_ file: URL) -> FileStamp? {
        guard let stamp = FileStamp.regularFile(file), !stamp.isRecent(Date()) else { return nil }
        return stamp
    }

    nonisolated private static func settledStamps(_ files: [URL]) -> [URL: FileStamp] {
        Dictionary(files.compactMap { file in modificationTime(file).map { (file, $0) } }, uniquingKeysWith: { first, _ in first })
    }

    /// A resolver parse of `file` still true of the disk version `stamp`.
    nonisolated private static func settledParse(
        _ file: URL, stamp: FileStamp?, resolver: inout TeXProjectResolver
    ) -> LanguageFileSnapshot? {
        guard let stamp, let entry = resolver.diskCache[resolver.canonical(file)],
              entry.source == nil, entry.unsettled == nil, entry.stamp == stamp else { return nil }
        return entry.info.snapshot
    }

    nonisolated private static func scanTodos(
        texFiles: [URL], active: URL?, activeText: String?, activeRevision: UInt64,
        activeItems: [DocumentTodoItem]?, stamps: [URL: FileStamp], root: URL?,
        resolver: inout TeXProjectResolver, existingCache: [URL: TodoCacheEntry]
    ) -> TodoScanResult {
        var cache = existingCache
        var items: [DocumentTodoItem] = []
        for file in texFiles {
            let isActive = file == active
            if !isActive, !resolver.bufferTexts.isEmpty, let text = resolver.bufferTexts[resolver.canonical(file)] {
                // Unsaved edits in a background tab: neither the disk nor a parse of it has them.
                items.append(contentsOf: parseTodos(text, file: todoFileName(file, root: root), url: file))
                continue
            }
            // Taken before the read below; an unsettled file is read and not kept.
            let stamp = stamps[file]
            let key = isActive ? "r\(activeRevision)" : stamp.map { "s\($0)" }
            if let entry = cache[file], entry.key == key {
                items.append(contentsOf: entry.items)
                continue
            }
            let name = todoFileName(file, root: root)
            let parsed: [DocumentTodoItem]
            if isActive {
                parsed = activeItems ?? activeText.map { parseTodos($0, file: name, url: file) } ?? []
            } else {
                let text = settledParse(file, stamp: stamp, resolver: &resolver)?.source ?? (try? readExactUTF8(file))
                parsed = text.map { parseTodos($0, file: name, url: file) } ?? []
            }
            cache[file] = key.map { TodoCacheEntry(key: $0, items: parsed) }
            items.append(contentsOf: parsed)
        }
        let alive = Set(texFiles)
        cache = cache.filter { alive.contains($0.key) }
        return TodoScanResult(items: items, cache: cache)
    }

    nonisolated private static func todoFileName(_ file: URL, root: URL?) -> String {
        (try? relativePath(for: file, root: root ?? file.deletingLastPathComponent()).rawValue) ?? file.lastPathComponent
    }

    nonisolated private static func scanProjectLabels(
        texFiles: [URL], active: URL?, activeText: String?, stamps: [URL: FileStamp],
        resolver: inout TeXProjectResolver, existingCache: [URL: ProjectLabelCacheEntry]
    ) -> ProjectLabelScanResult {
        let activePath = active?.standardizedFileURL.path
        let files = texFiles.filter { $0.standardizedFileURL.path != activePath }
        var cache = existingCache
        var labels = Set<String>()
        var vocabulary = CompletionVocabulary()
        for file in files {
            let stamp = stamps[file]
            if let entry = cache[file], stamp != nil, entry.key == stamp {
                labels.formUnion(entry.labels)
                vocabulary.formUnion(entry.vocabulary)
                continue
            }
            let parsedLabels: Set<String>
            let sourceText: String?
            if let cached = settledParse(file, stamp: stamp, resolver: &resolver) {
                parsedLabels = Set(cached.references.filter { $0.kind == .label }.map(\.key))
                sourceText = cached.source
            } else if let text = try? readExactUTF8(file) {
                // The parser's labels, so comments and verbatim stay out.
                parsedLabels = (try? LanguageFileSnapshot(sourceID: "labels", revision: 0, source: text, includeTokens: false))
                    .map { Set($0.references.filter { $0.kind == .label }.map(\.key)) } ?? []
                sourceText = text
            } else {
                parsedLabels = []
                sourceText = nil
            }
            let scanned = sourceText.map(CompletionVocabulary.scan) ?? CompletionVocabulary()
            cache[file] = stamp.map { ProjectLabelCacheEntry(key: $0, labels: parsedLabels, vocabulary: scanned) }
            labels.formUnion(parsedLabels)
            vocabulary.formUnion(scanned)
        }
        if active?.pathExtension.lowercased() == "tex", let activeText {
            vocabulary.formUnion(CompletionVocabulary.scan(activeText))
        }
        let alive = Set(files)
        cache = cache.filter { alive.contains($0.key) }
        return ProjectLabelScanResult(scannedLabels: labels, vocabulary: vocabulary, cache: cache)
    }

    /// Completion key sets: labels are the index's (the build root's tree,
    /// unsaved buffers included); with the active file indexed alone, the
    /// lexed labels of every other project .tex (stat-cached) join them.
    /// Citations are the keys of `bibliographyItems`, which already read an
    /// open .bib from its buffer, plus `\bibitem` keys.
    private func refreshCompletionKeys(disk: ProjectDisk) {
        let (scanned, vocabulary) = cachedProjectLabels(from: disk.projectLabels)
        var labels = Set(labelItems.map(\.name))
        if !indexedAsProject { labels.formUnion(scanned) }
        if projectLabels != labels { projectLabels = labels }
        projectVocabulary = vocabulary

        let citations = Set(bibliographyItems.map(\.entry.key)).union(indexedBibitems)
        if citationKeys != citations { citationKeys = citations }
    }

    /// mtime-keyed per-file label cache on the same contract as
    /// `todoCache` — populated off the main actor in `readProjectDisk`.
    private var projectLabelCache: [URL: ProjectLabelCacheEntry] = [:]

    private func cachedProjectLabels(from scanned: ProjectLabelScanResult) -> (Set<String>, CompletionVocabulary) {
        projectLabelCache = scanned.cache
        return (scanned.scannedLabels, scanned.vocabulary)
    }

    /// The editor's completion source: shared context detection plus the
    /// project-wide key sets. Reattached per adapter because each document
    /// activation builds a new EditorMacAdapter.
    private func attachCompletion(to editor: EditorMacAdapter) {
        editor.completionSource = { [weak self] text, caretUTF16Offset in
            self?.editorCompletions(in: text, caretUTF16Offset: caretUTF16Offset)
        }
        editor.completionClosure = { text, caretUTF16Offset in
            CompletionContextDetector.environmentClosure(in: text, caretUTF16Offset: caretUTF16Offset)
        }
    }

    /// Detects the caret's completion context in shared LanguageCore and
    /// maps the project key sets into native candidates. The returned
    /// UTF-16 range covers only the current prefix/token, so the popup
    /// inserts the missing tail rather than re-typing the whole command.
    /// A known context with zero matches still returns its range with an
    /// empty list — distinct from "no context" so the adapter never falls
    /// back to dictionary words inside a `\command`, \cite or \ref token.
    func editorCompletions(
        in text: String,
        caretUTF16Offset: Int
    ) -> (range: NSRange, candidates: [EditorMacAdapter.CompletionCandidate])? {
        guard let context = CompletionContextDetector.context(
            in: text,
            caretUTF16Offset: caretUTF16Offset
        ) else { return nil }
        // shortcut: files outside the build root's directory are left out rather than offered as `../` paths.
        let takesFile = [.input, .graphic, .bibliography, .bibResource].contains(context.kind)
        let base = takesFile ? buildSourceURL()?.deletingLastPathComponent() ?? projectURL : nil
        // Neither the active document nor the root may include itself.
        let own = Set([activeDocumentURL, buildSourceURL()].compactMap { $0?.standardizedFileURL })
        let files = base.map { base in
            projectFiles.filter { !own.contains($0.standardizedFileURL) }
                .compactMap { try? Self.relativePath(for: $0, root: base).rawValue }
        } ?? []
        let items = LanguageIndex.completions(
            for: context,
            labels: projectLabels,
            citationKeys: citationKeys,
            vocabulary: projectVocabulary,
            projectFiles: files,
            bibliography: bibliographyItems.map(\.entry),
            labelDetails: languageIndex?.labelDetails ?? [:]
        )
        return (
            NSRange(
                location: context.prefixUTF16Offset,
                length: max(0, caretUTF16Offset - context.prefixUTF16Offset)
            ),
            items.map { EditorMacAdapter.CompletionCandidate(text: $0.text, detail: $0.detail) }
        )
    }

    /// Builds the outline, labels and static issues from the project language
    /// index off the main actor. Index IDs are canonical paths; rows carry the
    /// project's own URL form so a click activates the file like a tab.
    nonisolated private static func buildIndexedStructure(
        _ indexed: (index: ProjectLanguageIndex, root: String, isProject: Bool)?,
        projectURL: URL?
    ) -> IndexedStructure? {
        guard let indexed, let projectURL else { return nil }
        let index = indexed.index
        let bibitems = index.references.filter { $0.record.kind == .bibliographyEntry }.map(\.record.key)
        let rootPrefix = projectURL.resolvingSymlinksInPath().standardizedFileURL.path + "/"
        func relative(_ id: String) -> String? { id.hasPrefix(rootPrefix) ? String(id.dropFirst(rootPrefix.count)) : nil }
        func url(_ id: String) -> URL { relative(id).map { projectURL.appendingPathComponent($0) } ?? URL(fileURLWithPath: id) }
        // UTF-8 offsets of line starts per indexed file, built once off the main actor.
        let lineStarts: [String: TeXLines] = index.snapshots.mapValues { TeXLines($0.source.utf8) }
        // 1-based line and UTF-16 column of a UTF-8 offset in an indexed file.
        func position(_ id: String, _ utf8Offset: Int) -> (line: Int, column: Int) {
            guard let source = index.snapshots[id]?.source, let lines = lineStarts[id] else { return (1, 0) }
            return Self.lineAndColumn(in: source, utf8Offset: utf8Offset, lines: lines)
        }

        let outline = index.recursiveOutline(from: indexed.root).map { item in
            DocumentOutlineItem(
                id: "\(item.sourceID)#\(item.record.range.utf8Offset)", title: item.record.title,
                level: item.record.depth, line: position(item.sourceID, item.record.range.utf8Offset).line,
                file: url(item.sourceID))
        }
        let labels = index.references.filter { $0.record.kind == .label }.map { item in
            DocumentLabelItem(
                id: "\(item.sourceID)#\(item.record.range.utf8Offset)", name: item.record.key,
                line: position(item.sourceID, item.record.range.utf8Offset).line, file: url(item.sourceID))
        }
        let labelDetails = index.labelContexts().compactMapValues { $0.context.isEmpty ? nil : $0.context }
        var issues: [BuildIssueRecord] = []
        func add(_ key: String, _ argument: String, sourceID: String, utf8Offset: Int?) {
            let place = utf8Offset.map { position(sourceID, $0) }
            issues.append(BuildIssueRecord(
                sequence: UInt64(issues.count), severity: .warning,
                message: String(format: String(localized: String.LocalizationValue(key)), argument),
                file: relative(sourceID), line: place?.line, column: place?.column))
        }
        for diagnostic in index.diagnostics {
            switch diagnostic {
            // Indexed alone, the active file cannot see labels and
            // bibliographies elsewhere in the project.
            case let .missingLabel(key, use) where indexed.isProject:
                add("issues.undefined_reference", key, sourceID: use.sourceID, utf8Offset: use.range.utf8Offset)
            case let .missingCitation(key, use) where indexed.isProject:
                add("issues.undefined_citation", key, sourceID: use.sourceID, utf8Offset: use.range.utf8Offset)
            case .missingLabel, .missingCitation:
                continue
            case let .duplicateLabel(key, definitions):
                for definition in definitions {
                    add("issues.duplicate_label", key, sourceID: definition.sourceID, utf8Offset: definition.range.utf8Offset)
                }
            case let .duplicateCitation(key, definitions):
                for definition in definitions {
                    add("issues.duplicate_citation", key, sourceID: definition.sourceID, utf8Offset: definition.range.utf8Offset)
                }
            case let .includeCycle(cycle):
                guard let first = cycle.first else { continue }
                add("issues.include_cycle", cycle.map { relative($0) ?? $0 }.joined(separator: " → "),
                    sourceID: first, utf8Offset: nil)
            case .malformedGroup:
                continue
            }
        }
        return IndexedStructure(
            index: index,
            root: indexed.root,
            isProject: indexed.isProject,
            bibitems: bibitems,
            outline: outline,
            labels: labels,
            labelDetails: labelDetails,
            issues: issues
        )
    }

    private func applyLanguageIndex(_ indexed: IndexedStructure?) {
        indexedAsProject = indexed?.isProject ?? false
        languageIndex = indexed.map { ($0.index, $0.root, $0.labelDetails) }
        indexedBibitems = indexed?.bibitems ?? []
        guard let indexed else {
            if !outlineItems.isEmpty { outlineItems = [] }
            if !labelItems.isEmpty { labelItems = [] }
            if !staticIssues.isEmpty { staticIssues = [] }
            return
        }
        if outlineItems != indexed.outline { outlineItems = indexed.outline }
        if labelItems != indexed.labels { labelItems = indexed.labels }
        if staticIssues != indexed.issues { staticIssues = indexed.issues }
    }

    /// Opens `file` (when it is not the active document) and moves the
    /// caret to `line`/`column` — outline, label and issue clicks.
    func reveal(file: URL?, line: Int, column: Int = 0) async {
        if let file, file.standardizedFileURL != activeDocumentURL?.standardizedFileURL {
            await activateDocument(file)
            guard activeDocumentURL?.standardizedFileURL == file.standardizedFileURL else { return }
        }
        jumpTo(line: line, column: column)
    }

    func open(_ issue: BuildIssueRecord) async {
        guard let file = issue.file, let root = projectURL else { return }
        await reveal(file: root.appendingPathComponent(file), line: issue.line ?? 1, column: issue.column ?? 0)
    }

    /// Next/Previous Issue: the nearest clickable issue after (before) the
    /// caret in the active document; past its last (first) one, the first
    /// (last) issue of the next (previous) file in list order, wrapping.
    /// Files are taken in the order they first appear, so a file whose
    /// issues are split by another file's (main, chapter, main) still hands
    /// over to that file.
    func goToIssue(forward: Bool) async {
        // Only issues that can be opened: a file outside the project's file
        // list would never activate, and stepping would stall on it.
        guard let root = projectURL else { return }
        var resolvedCache: [String: String?] = [:]
        func canonicalFile(for file: String) -> String? {
            if let cached = resolvedCache[file] { return cached }
            let found = canonicalRelativePath(for: file, root: root)
            resolvedCache[file] = found
            return found
        }
        var issues: [BuildIssueRecord] = []
        for issue in allIssues where issue.isClickable {
            guard let file = issue.file, let canonical = canonicalFile(for: file) else { continue }
            if canonical == file {
                issues.append(issue)
            } else {
                issues.append(BuildIssueRecord(
                    sequence: issue.sequence,
                    severity: issue.severity,
                    message: issue.message,
                    file: canonical,
                    line: issue.line,
                    column: issue.column
                ))
            }
        }
        guard !issues.isEmpty else { return }
        let active = activeDocumentURL.flatMap { try? Self.relativePath(for: $0, root: root).rawValue }
        var caret = (0, 0)
        var activeLineCount: Int?
        if let textView = environment?.editor.textView {
            let text = textView.string
            caret = Self.lineAndColumn(in: text, at: min(textView.selectedRange().location, (text as NSString).length))
            if let storage = textView.textStorage {
                activeLineCount = EditorAnalysis.shared(for: storage).lineStarts.count
            }
        }
        if let target = Self.issueStep(issues, active: active, caret: caret, activeLineCount: activeLineCount, forward: forward) {
            await open(target)
        }
    }

    /// The issue Next/Previous Issue moves to from `caret` (1-based line,
    /// UTF-16 column) in the file `active`; see `goToIssue`.
    static func issueStep(
        _ issues: [BuildIssueRecord],
        active: String?,
        caret: (Int, Int),
        activeLineCount: Int? = nil,
        forward: Bool
    ) -> BuildIssueRecord? {
        var files: [String?] = []
        for issue in issues where !files.contains(issue.file) { files.append(issue.file) }
        func place(_ issue: BuildIssueRecord, clampedTo maxLine: Int? = nil) -> (Int, Int) {
            let line = issue.line ?? 0
            if let maxLine, line > maxLine {
                let clampedLine = max(maxLine, 1)
                return (clampedLine, caret.0 == clampedLine ? caret.1 : 0)
            }
            return (line, issue.column ?? 0)
        }
        func before(_ a: BuildIssueRecord, _ b: BuildIssueRecord) -> Bool { place(a) < place(b) }
        let current = files.firstIndex { $0 == active }
        if let current {
            let here = issues.filter { $0.file == files[current] }
            let nearest = forward
                ? here.filter { place($0, clampedTo: activeLineCount) > caret }.min(by: before)
                : here.filter { place($0, clampedTo: activeLineCount) < caret }.max(by: before)
            if let nearest { return nearest }
        }
        guard !files.isEmpty else { return nil }
        let next: Int
        switch (current, forward) {
        case let (index?, true): next = (index + 1) % files.count
        case let (index?, false): next = (index + files.count - 1) % files.count
        case (nil, true): next = 0
        case (nil, false): next = files.count - 1
        }
        let candidates = issues.filter { $0.file == files[next] }
        return forward ? candidates.min(by: before) : candidates.max(by: before)
    }

    /// .bib items come from disk, not the editor buffer: re-parse only when
    /// the file list or a .bib modification date changes instead of reading
    /// every .bib on each document snapshot.
    private var bibliographyCache: (key: [String], items: [BibliographyItem])?

    private func refreshBibliography(_ disk: ProjectDisk, resolverInputsCurrent: Bool) {
        // refreshBuildTarget may have set a newer project while the read ran.
        if resolverInputsCurrent {
            if documentProject != disk.project { documentProject = disk.project }
            resolverDiskCache = disk.diskCache
        }
        applyLanguageIndex(disk.indexedStructure)
        if let items = disk.bibliography { bibliographyCache = (disk.bibliographyKey, items) }
        // A newer refresh already replaced the cache this result was read against.
        guard let cache = bibliographyCache, cache.key == disk.bibliographyKey else { return }
        // An open .bib lists its buffer entries (unsaved edits, current
        // lines) in place of its disk entries.
        var items = cache.items
        var buffers = disk.unsavedBibliographies
        if let url = activeDocumentURL, url.pathExtension.lowercased() == "bib", let text = documentSnapshot?.text {
            buffers.append((url, Self.parseBibliographyItems(in: text, url: url, root: projectURL)))
        }
        for buffer in buffers {
            // Resolve symlinks like the Linux shell, once per .bib file.
            let target = buffer.url.resolvingSymlinksInPath()
            let files = Set(items.map(\.url)).filter { $0.resolvingSymlinksInPath() == target }
            let isBuffer = { (item: BibliographyItem) in files.contains(item.url) }
            let index = items.firstIndex(where: isBuffer) ?? items.count
            items.removeAll(where: isBuffer)
            items.insert(contentsOf: buffer.items, at: index)
        }
        if bibliographyItems != items { bibliographyItems = items }
    }

    /// The active file's todos parse from the live snapshot (keyed by
    /// revision) while the rest keep mtime-keyed disk parses, populated off
    /// the main actor by `scanTodos`.
    private var todoCache: [URL: TodoCacheEntry] = [:]

    private func refreshTodos(precomputed: TodoScanResult) {
        todoCache = precomputed.cache
        if todoItems != precomputed.items { todoItems = precomputed.items }
    }

    private func refreshTodosFromDisk() async {
        todoGeneration &+= 1
        let myTodoGen = todoGeneration
        let myProjectGen = projectGeneration
        let root = projectURL
        let active = activeDocumentURL
        let docID = documentSnapshot?.documentID
        let activeText = documentSnapshot?.text
        let revision = documentSnapshot?.revision ?? 0
        let files = projectFiles
        let texFiles = files.filter { $0.pathExtension.lowercased() == "tex" }
        let diskCache = resolverDiskCache
        let existingCache = todoCache
        let buffers = await Self.unsavedTexts(of: registeredSessions, root: root, except: docID)
        let scanned = await Task.detached(priority: .userInitiated) {
            var resolver = TeXProjectResolver()
            resolver.diskCache = diskCache
            resolver.bufferTexts = buffers
            return Self.scanTodos(
                texFiles: texFiles, active: active, activeText: activeText, activeRevision: revision,
                activeItems: nil, stamps: Self.settledStamps(texFiles), root: root, resolver: &resolver, existingCache: existingCache
            )
        }.value
        guard projectGeneration == myProjectGen,
              todoGeneration == myTodoGen,
              projectURL == root,
              projectFiles == files,
              activeDocumentURL == active,
              documentSnapshot?.documentID == docID,
              documentSnapshot?.revision == revision else { return }
        refreshTodos(precomputed: scanned)
    }

    // MARK: - TODO sidebar

    /// Sidebar `+` — inserts `% TODO: ` at the caret of the active .tex
    /// document (through the text view so undo and the session see it), or
    /// appends it to the build target when the active file isn't a source.
    var canAddTodo: Bool {
        if activeDocumentURL?.pathExtension.lowercased() == "tex" { return gitDiff == nil }
        return buildSourceURL()?.pathExtension.lowercased() == "tex"
    }

    func addTodo() {
        if activeDocumentURL?.pathExtension.lowercased() == "tex" {
            guard let textView = editableTextView else { return }
            let marker = "% TODO: "
            // At the start of a selection, which stays in the document.
            let caret = NSRange(location: textView.selectedRange().location, length: 0)
            guard textView.shouldChangeText(in: caret, replacementString: marker) else { return }
            textView.replaceCharacters(in: caret, with: marker)
            textView.didChangeText()
            textView.setSelectedRange(NSRange(location: caret.location + marker.utf16.count, length: 0))
            return
        }
        guard let target = buildSourceURL(),
              target.pathExtension.lowercased() == "tex" else { return }
        Task { await appendTodoComment(to: target) }
    }

    /// Replaces `range` (the selection by default) with `text` as one
    /// undoable edit in the visible, editable editor and focuses it. False
    /// when there is none (no document, read-only, a commit diff covering
    /// it) so callers can fall back instead of editing a hidden document.
    @discardableResult func insertAtCaret(_ text: String, replacing range: NSRange? = nil) -> Bool {
        guard gitDiff == nil, !isClosing, activeDocumentURL != nil, let textView = environment?.editor.textView,
              textView.isEditable, !textView.hasMarkedText() else { return false }
        let range = range ?? textView.selectedRange()
        guard textView.shouldChangeText(in: range, replacementString: text) else { return false }
        textView.replaceCharacters(in: range, with: text)
        textView.didChangeText()
        textView.window?.makeFirstResponder(textView)
        return true
    }

    /// Cites `keys` at the caret of the editable active .tex document with
    /// the project's cite command, joining an open `\cite{…}` group.
    @discardableResult func insertCitation(_ keys: [String]) -> Bool {
        guard activeDocumentURL?.pathExtension.lowercased() == "tex",
              let textView = environment?.editor.textView else { return false }
        let edit = BibliographyImport.citationInsertion(
            source: textView.string, caretUTF16Offset: textView.selectedRange().location,
            keys: keys, packages: projectVocabulary.packages
        )
        return insertAtCaret(edit.text, replacing: edit.range)
    }

    /// Insert → Table…: TeXstudio's tabular wizard; the table goes in at the caret.
    func insertTable() {
        guard gitDiff == nil,
              let textView = environment?.editor.textView,
              textView.isEditable,
              !textView.hasMarkedText() else { return }
        let form = InsertTableForm()
        let booktabsLoaded = InsertSnippet.loadsBooktabs(textView.string)
        guard Self.runInsertForm(title: "command.insert_table", InsertTableView(form: form, booktabsLoaded: booktabsLoaded))
        else { return }
        let table = InsertSnippet.table(rows: form.rows, columns: form.columns, alignment: form.alignment,
                                        booktabs: form.booktabs,
                                        caption: form.caption.trimmingCharacters(in: .whitespacesAndNewlines),
                                        label: form.label.trimmingCharacters(in: .whitespacesAndNewlines))
        insertAtCaret(TeXSourceScan.matchingLineBreaks(table, in: textView.string))
    }

    /// Insert → Figure…: an image chosen inside the project, linked
    /// relative to the resolved build target's folder (or the active
    /// document's folder for standalone files).
    func insertFigure() {
        guard gitDiff == nil,
              let textView = environment?.editor.textView,
              textView.isEditable,
              !textView.hasMarkedText(),
              let root = projectURL, let document = activeDocumentURL,
              let documentPath = try? Self.relativePath(for: document, root: root) else { return }
        let baseDocument = buildSourceURL() ?? document
        let basePath = (try? Self.relativePath(for: baseDocument, root: root)) ?? documentPath
        let baseDirectory = WorkspacePathRules.parentDirectory(of: basePath.rawValue)
        let form = InsertFigureForm()
        let choose: @MainActor () -> Void = {
            let panel = NSOpenPanel()
            panel.directoryURL = root
            panel.allowedContentTypes = [.image, .pdf]
            guard panel.runModal() == .OK, let url = panel.url else { return }
            guard let image = try? Self.relativePath(for: url.standardizedFileURL, root: root) else { return NSSound.beep() }
            form.path = WorkspacePathRules.relativePath(fromDirectory: baseDirectory, to: image.rawValue)
        }
        guard Self.runInsertForm(title: "command.insert_figure", InsertFigureView(form: form, choose: choose)) else { return }
        let path = form.path.trimmingCharacters(in: .whitespacesAndNewlines)
        let caption = form.caption.trimmingCharacters(in: .whitespacesAndNewlines)
        let label = form.label.trimmingCharacters(in: .whitespacesAndNewlines)
        let placement = form.placement.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !path.isEmpty else { return }
        if InsertSnippet.containsUnsafeTeXArgumentCharacters(path)
            || InsertSnippet.containsUnsafeTeXArgumentCharacters(label)
            || InsertSnippet.containsUnsafeTeXArgumentCharacters(placement) {
            NSSound.beep()
            showNavigationNote("Figure path, label, or placement contains TeX-unsafe characters (%, #, {, }, \\, or newline).")
            return
        }
        let figure = InsertSnippet.figure(path: path, width: form.width, caption: caption, label: label, placement: placement)
        insertAtCaret(TeXSourceScan.matchingLineBreaks(figure, in: textView.string))
    }

    private static func runInsertForm(title: String, _ form: some View) -> Bool {
        let alert = NSAlert()
        alert.messageText = String(localized: String.LocalizationValue(title))
        alert.addButton(withTitle: String(localized: "insert.insert"))
        alert.addButton(withTitle: String(localized: "workspace.prompt_cancel"))
        let host = NSHostingView(rootView: form)
        host.frame.size = host.fittingSize
        alert.accessoryView = host
        return alert.runModal() == .alertFirstButtonReturn
    }

    /// BibTeX row: cites the key at the caret of an editable .tex document;
    /// otherwise, or when `open` is set, shows the entry's line in its .bib
    /// file.
    func activateBibliographyItem(_ item: BibliographyItem, open: Bool) async {
        if !open, insertCitation([item.entry.key]) {
            return
        }
        if item.url != activeDocumentURL {
            await activateDocument(item.url)
        }
        guard item.url == activeDocumentURL else { return }
        jumpTo(line: item.line, column: 0)
    }

    // MARK: - Reference import

    /// "Add Reference from DOI, arXiv or ISBN…" opens the identifier sheet.
    func presentAddReference() {
        guard beginReferenceImport() != nil else { return }
        showingAddReference = true
    }

    /// Fetches `id`'s BibTeX, appends it to the project's .bib and cites it.
    /// An entry already carrying the same DOI in any linked .bib is cited
    /// without a request.
    func importReference(_ id: ReferenceIdentifier) {
        guard let origin = beginReferenceImport() else { return }
        bibliographyNote = String(localized: "bibimport.fetching")
        Task { @MainActor in
            guard let target = await bibliographyImportTarget(), owns(origin) else { return }
            let bibs = [await bibliographyText(target.url)] + (await otherBibliographyTexts(target))
            guard owns(origin) else { return }
            if let doi = id.doi, let key = bibs.lazy.compactMap({ BibliographyImport.keyForDOI(bib: $0, doi: doi) }).first {
                citeImported([key], note: nil, created: nil, origin: origin)
                return
            }
            let request = id.request()
            let response: Result<String, Error>
            do {
                response = .success(try await fetchReference(request.url, request.accept, 20))
            } catch {
                response = .failure(error)
            }
            do {
                let response = try response.get()
                // Read again: they may have changed while the request ran.
                let others = await otherBibliographyTexts(target)
                guard owns(origin) else { return }
                let outcome = try await mutateBibliography(at: target.url, origin: origin) { currentBib in
                    guard let imported = BibliographyImport.importing(
                        response: response, for: id, into: currentBib, others: others
                    ) else {
                        throw URLError(.cannotParseResponse)
                    }
                    return (updated: imported.bib, result: (key: imported.key, added: imported.added))
                }
                guard owns(origin) else { return }
                let note: String? = outcome.result.added
                    ? String(format: String(localized: "bibimport.added"), outcome.result.key, target.url.lastPathComponent)
                    : nil
                citeImported([outcome.result.key], note: note,
                             created: outcome.created.map { (url: $0, declared: target.declared) }, origin: origin)
            } catch {
                guard owns(origin) else { return }
                bibliographyNote = String(format: String(localized: "bibimport.failed"), error.localizedDescription)
            }
        }
    }

    /// "Insert Citation from Zotero…": Better BibTeX's picker. Picked entries
    /// the project lacks are appended to its .bib, then every pick is cited.
    func insertCitationFromZotero() {
        guard let origin = beginReferenceImport() else { return }
        // The picker may have opened behind other windows.
        bibliographyNote = String(localized: "bibimport.zotero_waiting")
        guard zoteroPick == nil else { return }
        let ticket = UUID()
        zoteroPick = ticket
        Task { @MainActor in
            defer { if zoteroPick == ticket { zoteroPick = nil } }
            let initialMain = buildSourceURL()
            guard let target = await bibliographyImportTarget(), owns(origin) else { return }
            let probe = try? await fetchReference(BibliographyImport.zoteroProbeURL, nil, 3)
            guard owns(origin), buildSourceURL() == initialMain else { return }
            guard probe?.trimmingCharacters(in: .whitespacesAndNewlines) == "ready" else {
                bibliographyNote = String(localized: "bibimport.zotero_not_running")
                return
            }
            do {
                let picked = try await fetchReference(BibliographyImport.zoteroPickURL, nil, 600)
                guard owns(origin), buildSourceURL() == initialMain else { return }
                bibliographyNote = nil
                present()
                let others = await otherBibliographyTexts(target)
                guard owns(origin), buildSourceURL() == initialMain else { return }
                let outcome = try await mutateBibliography(at: target.url, origin: origin) { currentBib in
                    let merged = BibliographyImport.mergingZotero(bibtex: picked, into: currentBib, others: others)
                    return (updated: merged.bib, result: (keys: merged.keys, addedCount: merged.addedCount))
                }
                guard owns(origin), buildSourceURL() == initialMain else { return }
                // An empty pick is Zotero's cancel.
                guard !outcome.result.keys.isEmpty else { return }
                citeImported(outcome.result.keys, note: String(
                    format: String(localized: "bibimport.zotero_added"), String(outcome.result.keys.count), target.url.lastPathComponent
                ), created: outcome.created.map { (url: $0, declared: target.declared) }, origin: origin)
            } catch {
                guard owns(origin) else { return }
                bibliographyNote = String(format: String(localized: "bibimport.failed"), error.localizedDescription)
            }
        }
    }

    /// Shows the BibTeX pane, where import notes appear. Imports cite into
    /// the active .tex document, so without one they stop here.
    private func beginReferenceImport() -> ReferenceImportOrigin? {
        sidebarVisible = true
        sidebarSection = .bibtex
        guard let document = activeDocumentURL, document.pathExtension.lowercased() == "tex" else {
            bibliographyNote = String(localized: "bibimport.no_tex")
            return nil
        }
        return ReferenceImportOrigin(generation: projectGeneration, document: document)
    }

    /// The project and .tex document an import started from. Its reply
    /// writes only into that project and cites only into that document.
    private struct ReferenceImportOrigin {
        let generation: UUID
        let document: URL
    }

    /// False once the import's project closed, even if the same folder reopened.
    private func owns(_ origin: ReferenceImportOrigin) -> Bool {
        projectGeneration == origin.generation
    }

    /// Cites `keys` and shows `note`, naming a .bib the import just
    /// `created`, with the preamble hint unless the document declares it.
    private func citeImported(
        _ keys: [String], note: String?, created: (url: URL, declared: Bool)?, origin: ReferenceImportOrigin
    ) {
        var parts = [note]
        if let created {
            let name = created.url.lastPathComponent
            parts.append(created.declared
                ? String(format: String(localized: "bibimport.created_declared_bib"), name)
                : String(format: String(localized: "bibimport.created_bib"), name, name))
        }
        // The user may have switched documents while the reply was pending.
        if activeDocumentURL != origin.document {
            parts.append(String(format: String(localized: "bibimport.document_changed"), origin.document.lastPathComponent))
        } else if !insertCitation(keys) {
            parts.append(String(localized: "bibimport.no_tex"))
        }
        let text = parts.compactMap { $0 }.joined(separator: " ")
        bibliographyNote = text.isEmpty ? nil : text
    }

    /// The .bib an import into the root document `main` writes to.
    private struct BibliographyImportTarget {
        let main: URL
        let url: URL
        let declared: Bool
    }

    /// Where imported references go and whether the root document declares
    /// that file (`BibliographyImport.importTarget`): an existing linked
    /// .bib, else the first declared one (where TeX finds it, when the
    /// project does not have it), else `references.bib` beside it.
    private func bibliographyImportTarget() async -> BibliographyImportTarget? {
        guard let main = buildSourceURL() ?? activeDocumentURL else { return nil }
        let current = await bibliographyResolver()
        return await Task.detached(priority: .userInitiated) {
            var resolver = current
            let linked = resolver.linkedBibliographyFiles(of: main)
            var declared = resolver.firstDeclaredBibliography(of: main)
            // A declared file the project lacks may be one TeX finds on
            // BIBINPUTS: a new file beside main would hide it from BibTeX.
            let directory = main.deletingLastPathComponent().standardizedFileURL
            if linked.isEmpty, let missing = declared, !FileManager.default.fileExists(atPath: missing.path),
               missing.path.hasPrefix(directory.path + "/") {
                switch TeXProjectResolver.kpsewhich(String(missing.path.dropFirst(directory.path.count + 1)), from: directory) {
                case .missing: break
                case .own(let library): declared = library
                case .shipped: declared = nil
                }
            }
            let target = BibliographyImport.importTarget(main: main, linked: linked, declared: declared)
            return BibliographyImportTarget(main: main, url: target.url, declared: target.declared)
        }.value
    }

    /// The current texts of the other .bib files `target.main` links. BibTeX
    /// reads them with the target, so an import must not repeat their keys.
    private func otherBibliographyTexts(_ target: BibliographyImportTarget) async -> [String] {
        let current = await bibliographyResolver()
        let linked = await Task.detached(priority: .userInitiated) {
            var resolver = current
            return resolver.linkedBibliographyFiles(of: target.main)
        }.value
        var texts: [String] = []
        for url in linked where url.resolvingSymlinksInPath() != target.url.resolvingSymlinksInPath() {
            texts.append(await bibliographyText(url))
        }
        return texts
    }

    /// A resolver that reads unsaved text, as the sidebar does.
    private func bibliographyResolver() async -> TeXProjectResolver {
        let active = activeDocumentURL.flatMap { url in documentSnapshot.map { (url, $0.text) } }
        var buffers: [URL: String] = [:]
        if let root = projectURL {
            for session in registeredSessions {
                let open = await session.snapshot()
                guard open.saveState != .clean, open.documentID != documentSnapshot?.documentID else { continue }
                buffers[root.appendingPathComponent(open.path.rawValue).resolvingSymlinksInPath().standardizedFileURL] = open.text
            }
        }
        var resolver = TeXProjectResolver()
        resolver.diskCache = resolverDiskCache
        if let active { resolver.activeText = active }
        resolver.bufferTexts = buffers
        return resolver
    }

    /// `url`'s current text: the editor or unsaved buffer, else disk, as
    /// `mutateBibliography` reads it ("" when missing). Only keys and DOIs are
    /// read from it, so a .bib in another encoding counts too.
    private func bibliographyText(_ url: URL) async -> String {
        if isActiveDocument(url), let textView = environment?.editor.textView { return textView.string }
        if let open = await registeredSession(for: url)?.snapshot(), open.saveState != .clean { return open.text }
        return (try? RegularFile.read(url, maxBytes: Self.maxTextBytes)).map { String(decoding: $0, as: UTF8.self) } ?? ""
    }

    /// The open session for `url`, by project path or by the file it
    /// resolves to: the import target is canonical, while a symlinked .bib's
    /// tab is registered under the link.
    private func registeredSession(for url: URL) -> DocumentSessionCore.DocumentSession? {
        guard let root = projectURL else { return nil }
        let relative = try? Self.relativePath(for: url, root: root)
        let resolved = url.resolvingSymlinksInPath()
        return registeredSessions.first {
            $0.path == relative || root.appendingPathComponent($0.path.rawValue).resolvingSymlinksInPath() == resolved
        }
    }

    private final class BibliographyMutationBox<Value>: @unchecked Sendable {
        var value: Value?
        var error: Error?
    }

    /// Applies `transform` to `url`'s authoritative snapshot (active editor,
    /// dirty buffer, or disk under the `MirrorWrites` write gate) so concurrent
    /// imports deduplicate and disambiguate against the exact bytes being written.
    private func mutateBibliography<T: Sendable>(
        at url: URL,
        origin: ReferenceImportOrigin,
        transform: @escaping @Sendable (String) throws -> (updated: String, result: T)
    ) async throws -> (result: T, created: URL?) {
        let failure = CocoaError(.fileWriteUnknown, userInfo: [NSFilePathErrorKey: url.path])
        if isActiveDocument(url), let textView = environment?.editor.textView {
            let current = textView.string
            let (updated, result) = try transform(current)
            if updated != current {
                let nsCurrent = current as NSString
                if updated.hasPrefix(current) {
                    let tail = (updated as NSString).substring(from: nsCurrent.length)
                    guard insertAtCaret(tail, replacing: NSRange(location: nsCurrent.length, length: 0)) else { throw failure }
                } else {
                    guard insertAtCaret(updated, replacing: NSRange(location: 0, length: nsCurrent.length)) else { throw failure }
                }
            }
            return (result, nil)
        }
        if let session = registeredSession(for: url) {
            let snapshot = await session.snapshot()
            guard owns(origin) else { throw CancellationError() }
            if snapshot.saveState != .clean {
                let (updated, result) = try transform(snapshot.text)
                if updated != snapshot.text {
                    guard snapshot.saveState == .dirty, (try? await session.apply(
                        .replaceText(updated), expectedRevision: snapshot.revision
                    )) != nil else { throw failure }
                    // A background tab: its later save is an own write, which counts no edit (MAC-27).
                    noteBackgroundInputEdit(session.path.rawValue)
                    // R10M-06: the other split pane may show this file.
                    await refreshEditors(showing: url)
                    scheduleStructureRefresh()
                }
                return (result, nil)
            }
        }
        let exists = FileManager.default.fileExists(atPath: url.path)
        let root = projectURL.flatMap { project in (try? Self.relativePath(for: url, root: project)).map { _ in project } }
        if exists, root != nil {
            let box = BibliographyMutationBox<T>()
            let outcome = await transformFileOnDisk(url) { diskText in
                do {
                    let (updated, result) = try transform(diskText)
                    box.value = result
                    return updated == diskText ? nil : (updated, 1)
                } catch {
                    box.error = error
                    throw error
                }
            }
            if let error = box.error { throw error }
            switch outcome {
            case .saved:
                guard let result = box.value else { throw failure }
                // Not awaited: the citation goes in now, the upload may wait for a running build.
                Task { await uploadDiskEdits([url]) }
                scheduleStructureRefresh()
                return (result, nil)
            case .unchanged:
                guard let result = box.value else { throw failure }
                return (result, nil)
            default:
                throw failure
            }
        }
        // A new file in the project, or a shared .bib outside it that no session tracks.
        if root != nil, !ensureWritableProject() {
            throw CocoaError(.fileWriteNoPermission, userInfo: [NSFilePathErrorKey: url.path])
        }
        await MirrorWrites.shared.enter()
        guard owns(origin) else {
            MirrorWrites.shared.leave()
            throw CancellationError()
        }
        // Read under the gate, with no suspension before the write, and write
        // against the bytes read: another import into the same shared .bib,
        // or any other change since, fails this one instead of being lost (MAC-11).
        let disk = Result { FileManager.default.fileExists(atPath: url.path) ? try Self.readExactUTF8(url) : nil }
        let transformed: Result<(updated: String, result: T), Error>?
        let written: DocumentSaveOutcome?
        switch disk {
        case let .success(diskText):
            let current = diskText ?? ""
            let attempt = Result { try transform(current) }
            transformed = attempt
            if case let .success(change) = attempt {
                if change.updated == current {
                    written = .saved(PersistedDocument(text: current, hash: DiskContentHash.hashing(current)))
                } else {
                    let baseline = diskText.map(DiskContentHash.hashing)
                    if let root {
                        // Written only where it stays inside the project.
                        written = FoundationAtomicDocumentStore().save(text: change.updated, to: url, expectedBaselineHash: baseline, inside: root)
                    } else {
                        written = FoundationAtomicDocumentStore().save(text: change.updated, to: url, expectedBaselineHash: baseline)
                    }
                }
            } else {
                written = nil
            }
        case .failure:
            transformed = nil
            written = nil
        }
        MirrorWrites.shared.leave()
        if case let .failure(error)? = transformed { throw error }
        guard case .saved? = written, case let .success(diskText) = disk, case let .success(change)? = transformed else { throw failure }
        let wroteDisk = change.updated != (diskText ?? "")
        if wroteDisk {
            if let root, let path = try? Self.relativePath(for: url, root: root) { noteBackgroundInputEdit(path.rawValue) }
            Task { await uploadDiskEdits([url]) }
            if diskText != nil { scheduleStructureRefresh() } else { await rescanProjectNow() }
        }
        return (change.result, (wroteDisk && diskText == nil) ? url : nil)
    }

    /// GETs `address` for a reference import like the Linux `curl -f
    /// --max-time --max-filesize` call: a status outside 2xx throws,
    /// `timeout` caps the whole request, and so does a body over
    /// `BibliographyImport.maxResponseBytes`.
    nonisolated private static func fetchReferenceText(
        _ address: String, accept: String?, timeout: TimeInterval
    ) async throws -> String {
        guard let url = URL(string: address) else { throw URLError(.badURL) }
        var request = URLRequest(url: url, timeoutInterval: timeout)
        let version = Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String ?? "0"
        request.setValue("Pitex/" + version, forHTTPHeaderField: "User-Agent")
        request.setValue(accept, forHTTPHeaderField: "Accept")
        let configuration = URLSessionConfiguration.default
        configuration.timeoutIntervalForResource = timeout
        let session = URLSession(configuration: configuration)
        defer { session.finishTasksAndInvalidate() }
        let (bytes, response) = try await session.bytes(for: request)
        if let status = (response as? HTTPURLResponse)?.statusCode, !(200..<300).contains(status) {
            throw URLError(.badServerResponse, userInfo: [
                NSLocalizedDescriptionKey: "HTTP \(status) \(HTTPURLResponse.localizedString(forStatusCode: status))",
            ])
        }
        let limit = BibliographyImport.maxResponseBytes
        let tooLarge = URLError(.dataLengthExceedsMaximum, userInfo: [
            NSLocalizedDescriptionKey: "The response is larger than \(limit) bytes.",
        ])
        guard response.expectedContentLength <= Int64(limit) else { throw tooLarge }
        var data = Data()
        for try await byte in bytes {
            guard data.count < limit else { throw tooLarge }
            data.append(byte)
        }
        return String(decoding: data, as: UTF8.self)
    }

    /// Click-to-jump: activate the item's file when needed, then land the
    /// caret on the comment's line (the inverse-SyncTeX two-step).
    func openTodo(_ item: DocumentTodoItem) async {
        if item.url != activeDocumentURL {
            await activateDocument(item.url)
        }
        guard item.url == activeDocumentURL else { return }
        jumpTo(line: item.line, column: 0)
    }

    func toggleTodo(_ item: DocumentTodoItem) { editTodo(item, .toggleDone) }
    func removeTodo(_ item: DocumentTodoItem) { editTodo(item, .delete) }

    /// True once the row's comment carries `text`; on false a note says
    /// why, so the sidebar keeps the proposed text in its field.
    func renameTodo(_ item: DocumentTodoItem, to text: String) async -> Bool {
        if isActiveDocument(item.url) { return editActiveTodo(item, .rename(text)) }
        return await editTodoOnDisk(item, edit: .rename(text))
    }

    /// The active document is edited through the live text view so revision
    /// tracking stays consistent; every other file goes through the disk
    /// path, which refuses while a registered session is dirty for it.
    /// A line that no longer holds the listed item is left alone.
    private func editTodo(_ item: DocumentTodoItem, _ edit: TodoEdit) {
        if isActiveDocument(item.url) {
            _ = editActiveTodo(item, edit)
            return
        }
        Task { await editTodoOnDisk(item, edit: edit) }
    }

    private func editActiveTodo(_ item: DocumentTodoItem, _ edit: TodoEdit) -> Bool {
        guard let textView = environment?.editor.textView else { return false }
        let text = textView.string
        guard let change = TodoComments.edit(edit, line: item.line, done: item.done, text: item.text, in: text) else {
            showNavigationNote(String(format: String(localized: "todos.stale"), item.file))
            Task { await refreshTodosFromDisk() }
            return false
        }
        let utf8 = text.utf8
        let range = NSRange(
            utf8.index(utf8.startIndex, offsetBy: change.range.lowerBound)..<utf8.index(utf8.startIndex, offsetBy: change.range.upperBound),
            in: text
        )
        guard textView.shouldChangeText(in: range, replacementString: change.replacement) else { return false }
        textView.replaceCharacters(in: range, with: change.replacement)
        textView.didChangeText()
        return true
    }

    /// What `transformFileOnDisk` did with a non-active file.
    private enum DiskTransform: Equatable, Sendable {
        /// Written; `count` is what the transform reported changing.
        case saved(count: Int)
        /// A registered session holds unsaved edits: never written.
        case dirty
        /// The transform left the file as it was.
        case unchanged
        /// The file no longer holds the text the user approved: never written.
        case changed
        /// The file, or a folder on its way, now leads outside the project: never written.
        case outsideProject
        /// The file could not be read, or the save did not land.
        case failed
        /// The result would pass the reader's limit and could not be opened again: never written.
        case tooLarge
        /// The project was opened without write access: never written.
        case readOnly
    }

    /// Rewrites a non-active file off the main actor: reads disk, applies
    /// `transform` (`nil` leaves the file alone, else the new text and how
    /// many changes it made), saves atomically inside the project root
    /// against the bytes read, then adopts the new bytes through
    /// `processDiskChange` exactly like an external edit. With `expected`,
    /// only those bytes are rewritten. A dirty registered session refuses
    /// the write rather than clobbering unsaved work.
    private func transformFileOnDisk(
        _ url: URL, expected: DiskContentHash? = nil,
        _ transform: @escaping @Sendable (String) throws -> (text: String, count: Int)?
    ) async -> DiskTransform {
        guard let root = projectURL, (try? Self.relativePath(for: url, root: root)) != nil else { return .failed }
        guard capabilityLease?.access == .readWrite else { return .readOnly }
        let generation = projectGeneration
        // Read-check-write as one step against a remote sync commit.
        await MirrorWrites.shared.enter()
        defer { MirrorWrites.shared.leave() }
        // A close while this waited retired the project: write nothing for it.
        guard projectGeneration == generation else { return .failed }
        if await !sessionsAreClean(for: url) { return .dirty }
        guard projectGeneration == generation else { return .failed }
        let result = await Task.detached(priority: .userInitiated) { () -> DiskTransform in
            guard ProjectContainment.resolvedRelativePath(of: url, in: root) != nil else { return .outsideProject }
            guard let diskText = try? WorkspaceModel.readExactUTF8(url) else { return .failed }
            let baseline = DiskContentHash.hashing(diskText)
            if let expected, baseline != expected { return .changed }
            let transformed: (text: String, count: Int)?
            do { transformed = try transform(diskText) } catch ProjectSearchError.resultTooLarge { return .tooLarge } catch { return .failed }
            guard let updated = transformed else { return .unchanged }
            // Past the reader's limit the file could not be opened again: keep the original.
            guard updated.text.utf8.count <= WorkspaceModel.maxTextBytes else { return .tooLarge }
            switch FoundationAtomicDocumentStore().save(text: updated.text, to: url, expectedBaselineHash: baseline, inside: root) {
            case .saved?: return .saved(count: updated.count)
            case .staleBaseline?: return .changed
            case nil: return .outsideProject
            case .permissionFailure?, .interruptedWrite?: return .failed
            }
        }.value
        if case .saved = result, projectGeneration == generation {
            // A tab holding the file adopts the write below, which counts it;
            // a file no tab holds is counted here.
            if let path = try? Self.relativePath(for: url, root: root), !registeredSessions.contains(where: { $0.path == path }) {
                noteBackgroundInputEdit(path.rawValue)
            }
            await processDiskChange(url)
        }
        return result
    }

    /// The warning for files a Rename Label or Replace all could not
    /// change, by project-relative path: unreadable or unsaved, changed
    /// since they were read (`changedFormat` says when), or leading outside
    /// the project.
    private func writeProblemNote(failed: [URL], changed: [URL], changedFormat: String, outside: [URL], tooLarge: [URL] = []) -> String? {
        func names(_ urls: [URL]) -> String {
            urls.map { url in
                projectURL.flatMap { try? Self.relativePath(for: url, root: $0).rawValue } ?? url.path
            }.joined(separator: ", ")
        }
        let notes = [
            failed.isEmpty ? nil : String(format: String(localized: "project.write_failed"), names(failed)),
            changed.isEmpty ? nil : String(format: changedFormat, names(changed)),
            outside.isEmpty ? nil : String(format: String(localized: "project.write_outside"), names(outside)),
            tooLarge.isEmpty ? nil : String(format: String(localized: "project.write_too_large"), names(tooLarge)),
        ].compactMap { $0 }
        return notes.isEmpty ? nil : notes.joined(separator: "\n")
    }

    /// Why a sidebar disk edit of `file` changed nothing; nil once saved.
    private func todoProblem(_ result: DiskTransform, file: String) -> String? {
        switch result {
        case .saved: nil
        case .unchanged, .changed: String(format: String(localized: "todos.stale"), file)
        case .dirty: String(format: String(localized: "todos.dirty"), file)
        case .outsideProject: String(format: String(localized: "project.write_outside"), file)
        case .failed: String(format: String(localized: "project.write_failed"), file)
        case .tooLarge: String(format: String(localized: "project.write_too_large"), file)
        case .readOnly: String(localized: "project.read_only")
        }
    }

    /// Rewrites a comment line in a non-active file; true once written.
    private func editTodoOnDisk(_ item: DocumentTodoItem, edit: TodoEdit) async -> Bool {
        let generation = projectGeneration
        let result = await transformFileOnDisk(item.url) { diskText in
            guard let change = TodoComments.edit(edit, line: item.line, done: item.done, text: item.text, in: diskText) else {
                return nil
            }
            var bytes = Array(diskText.utf8)
            bytes.replaceSubrange(change.range, with: Array(change.replacement.utf8))
            return (String(decoding: bytes, as: UTF8.self), 1)
        }
        // The project closed meanwhile: nothing to report or upload in the next one.
        guard projectGeneration == generation else { return false }
        if let problem = todoProblem(result, file: item.file) { showNavigationNote(problem) }
        if result != .readOnly { await refreshTodosFromDisk() }
        guard case .saved = result else { return false }
        await uploadDiskEdits([item.url])
        return true
    }

    /// `addTodo`'s fallback — appends `% TODO: ` at the end of the build
    /// target under the same session-clean rules as `editTodoOnDisk`.
    private func appendTodoComment(to url: URL) async {
        let generation = projectGeneration
        let result = await transformFileOnDisk(url) { diskText in
            (TodoComments.appendingTodo(to: diskText), 1)
        }
        guard projectGeneration == generation else { return }
        let file = projectURL.flatMap { try? Self.relativePath(for: url, root: $0).rawValue } ?? url.lastPathComponent
        if let problem = todoProblem(result, file: file) { showNavigationNote(problem) }
        if case .saved = result { await refreshTodosFromDisk(); await uploadDiskEdits([url]) }
    }

    /// On SSH, uploads exactly the files a disk-only edit wrote: nothing marks
    /// them unsaved, so no Save would. Other pending mirror changes stay local,
    /// and a running remote build finishes reading its sources first.
    @discardableResult
    private func uploadDiskEdits(_ urls: [URL]) async -> String? {
        guard remote != nil, let root = projectURL else { return nil }
        let paths = Set(urls.compactMap { try? Self.relativePath(for: $0, root: root).rawValue })
        guard !paths.isEmpty else { return nil }
        await activeBuildTask?.value
        return await pushRemote(only: paths)
    }

    // MARK: - Navigation

    /// Quick Open's project files, or Go to Symbol's headings then labels,
    /// matching `query`.
    func navigationItems(_ prompt: NavigationPrompt, query: String) -> [NavigationItem] {
        switch prompt {
        case .quickOpen:
            if let quickOpenItems, quickOpenItems.query == query { return quickOpenItems.items }
            var files: [String: URL] = [:]
            for (url, path) in projectRelativeFiles where Self.isSourceFile(url) { files[path] = url }
            let items = QuickOpen.filter(query: query, candidates: Array(files.keys)).map {
                NavigationItem(id: $0, title: $0, file: files[$0])
            }
            quickOpenItems = (query, items)
            return items
        case .goToSymbol:
            let activeName = activeDocumentURL?.lastPathComponent ?? ""
            let top = outlineItems.map(\.level).min() ?? 0
            let rows = outlineItems.map {
                NavigationItem(id: "outline:" + $0.id, title: $0.title, detail: "\($0.file?.lastPathComponent ?? activeName):\($0.line)",
                               indent: $0.level - top, file: $0.file, line: $0.line)
            } + labelItems.map {
                NavigationItem(id: "label:" + $0.id, title: $0.name, detail: "\($0.file?.lastPathComponent ?? activeName):\($0.line)",
                               file: $0.file, line: $0.line)
            }
            let needle = query.lowercased()
            return needle.isEmpty ? rows : rows.filter { $0.title.lowercased().contains(needle) }
        case .goToLine, .renameLabel:
            return []
        }
    }

    func acceptNavigationItem(_ item: NavigationItem) {
        navigationPrompt = nil
        Task {
            if let line = item.line {
                await reveal(file: item.file, line: line)
            } else if let file = item.file {
                await activateDocument(file)
                // The picked file takes the keyboard and keeps the view it was left with.
                if activeDocumentURL?.standardizedFileURL == file.standardizedFileURL { environment?.editor.focus() }
            }
        }
    }

    /// Go to Line's `N` or `N:C`, both 1-based; false for anything else.
    func goToLine(_ input: String) -> Bool {
        let parts = input.trimmingCharacters(in: .whitespaces).split(separator: ":", omittingEmptySubsequences: false)
        guard parts.count <= 2, let line = Int(parts[0]), line > 0,
              let column = parts.count == 2 ? Int(parts[1]) : 1, column > 0 else { return false }
        navigationPrompt = nil
        jumpTo(line: line, column: column - 1)
        return true
    }

    /// F12: the label, bibliography entry or file the token at the caret
    /// names; a graphic opens in its default app.
    func goToDefinition() async {
        guard let token = referenceTokenAtCaret(), let active = activeDocumentURL, let root = projectURL else { return }
        let missing = String(format: String(localized: "navigation.no_definition"), token.key)
        // The default app of a script or an app bundle runs it, so only
        // project file types and the other text files TeX inputs leave the editor.
        func isOpenable(_ url: URL) -> Bool {
            let type = url.pathExtension.lowercased()
            return Self.projectFileExtensions.contains(type)
                || ["ltx", "def", "cfg", "clo", "dtx", "pgf", "pdf_tex", "mps", "ps"].contains(type)
        }
        if token.kind == .graphic {
            guard let url = resolveGraphic(token.key, in: active), isOpenable(url) else { return showNavigationNote(missing) }
            NSWorkspace.shared.open(url)
            return
        }
        guard let indexed = languageIndex,
              let location = indexed.index.definition(
                of: token, from: active.resolvingSymlinksInPath().standardizedFileURL.path, root: indexed.root)
        else { return showNavigationNote(missing) }
        // Index IDs are canonical paths; open the project's own URL for the file.
        let prefix = root.resolvingSymlinksInPath().standardizedFileURL.path + "/"
        var url = location.sourceID.hasPrefix(prefix)
            ? root.appendingPathComponent(String(location.sourceID.dropFirst(prefix.count)))
            : URL(fileURLWithPath: location.sourceID)
        var isDirectory: ObjCBool = false
        // TeX reads `name.tex` first unless the name ends in one of its own
        // suffixes (kpathsea's list); an unindexed file (e.g. when indexed
        // alone) may still carry a dotted stem like `sections/3.1`. The
        // name may also be a folder, whose URL ends in a slash.
        let withTeX = url.deletingLastPathComponent().appendingPathComponent(url.lastPathComponent + ".tex", isDirectory: false)
        let asWritten = ["tex", "sty", "cls", "fd", "aux", "bbl", "def", "clo", "ldf"].contains(url.pathExtension)
        if !asWritten, FileManager.default.fileExists(atPath: withTeX.path, isDirectory: &isDirectory), !isDirectory.boolValue { url = withTeX }
        guard FileManager.default.fileExists(atPath: url.path, isDirectory: &isDirectory), !isDirectory.boolValue else {
            return showNavigationNote(missing)
        }
        // Project sources open in the editor, other documents in their default app.
        guard isActiveDocument(url) || (projectFiles.contains(url) && Self.isSourceFile(url)) else {
            if isOpenable(url) { NSWorkspace.shared.open(url) } else { showNavigationNote(missing) }
            return
        }
        let source = indexed.index.snapshots[location.sourceID]?.source ?? ""
        let place = Self.lineAndColumn(in: source, utf8Offset: location.range.utf8Offset, lines: TeXLines(source.utf8))
        await reveal(file: isActiveDocument(url) ? nil : url, line: place.line, column: place.column)
    }

    /// F2 and F12 belong to the focused view: the editor runs `command`;
    /// anything else (the Workspace tree renames a file, the terminal reads
    /// the key) gets the key event that the menu shortcut took.
    func routeEditorKey(_ key: Int, to command: () -> Void) {
        // A responder that does not take the key passes it up to the window,
        // which offers it to the menu again: without this the app never returns.
        guard !routingEditorKey else { return }
        if let event = NSApp.currentEvent, event.type == .keyDown,
           event.charactersIgnoringModifiers?.unicodeScalars.first?.value == UInt32(key),
           let responder = NSApp.keyWindow?.firstResponder, responder !== environment?.editor.textView {
            routingEditorKey = true
            defer { routingEditorKey = false }
            responder.keyDown(with: event)
        } else {
            command()
        }
    }
    private var routingEditorKey = false

    /// The Rename Label request still wanted; replaced by a newer request
    /// or a dismissed prompt so an older scan edits nothing.
    private var renameLabelRequest: UUID?

    /// The Rename Label prompt closed: a request still scanning stops.
    func cancelRenameLabel() {
        renameLabelRequest = nil
    }

    /// F2: asks for a new name for the `\label` or reference at the caret.
    func beginRenameLabel() {
        guard let token = referenceTokenAtCaret(), token.kind == .label || token.kind == .reference else { return }
        if let problem = renameLabelOriginProblem() { return showNavigationNote(problem) }
        navigationPrompt = .renameLabel(token.key)
    }

    /// Why a rename cannot begin in the active document, nil when it can: only .tex files are
    /// rewritten, so the label or reference at the caret elsewhere would keep the old name.
    private func renameLabelOriginProblem() -> String? {
        guard let active = activeDocumentURL, !ProjectLanguageIndex.canRenameLabels(in: active) else { return nil }
        return String(format: String(localized: "navigation.rename_not_tex"), active.lastPathComponent)
    }

    /// Renames label `old` in every project .tex file: the active document
    /// key by key as one undo step, the others on disk. Nothing changes
    /// while a file that uses the label has unsaved edits in another tab.
    /// Returns the problem to show in the prompt, nil once renamed.
    func renameLabel(_ old: String, to new: String) async -> String? {
        if let problem = renameLabelOriginProblem() { return problem }
        guard ProjectLanguageIndex.isValidLabel(new) else { return String(localized: "navigation.rename_invalid") }
        guard new != old else { navigationPrompt = nil; return nil }
        guard !projectLabels.contains(new) else { return String(format: String(localized: "navigation.rename_exists"), new) }
        guard let root = projectURL else { return nil }
        let request = UUID()
        renameLabelRequest = request
        let origin = RequestOrigin(generation: projectGeneration, snapshot: documentSnapshot)
        var unsaved: [String: String] = [:]
        for session in registeredSessions {
            let snapshot = await session.snapshot()
            if snapshot.saveState != .clean { unsaved[session.path.rawValue] = snapshot.text }
        }
        let others = projectFiles.filter { ProjectLanguageIndex.canRenameLabels(in: $0) && !isActiveDocument($0) }
        let unsavedTexts = unsaved
        let scan = await Task.detached(priority: .userInitiated) { () -> (affected: [(url: URL, dirty: Bool, baseline: DiskContentHash)], unreadable: [URL]) in
            var affected: [(url: URL, dirty: Bool, baseline: DiskContentHash)] = []
            var unreadable: [URL] = []
            for url in others {
                let dirtyText = (try? WorkspaceModel.relativePath(for: url, root: root).rawValue).flatMap { unsavedTexts[$0] }
                let text: String
                if let dirtyText {
                    text = dirtyText
                } else {
                    do {
                        text = try WorkspaceModel.readExactUTF8(url)
                    } catch {
                        unreadable.append(url)
                        continue
                    }
                }
                if ProjectLanguageIndex.renameLabel(in: text, from: old, to: new).count > 0 {
                    affected.append((url, dirtyText != nil, .hashing(text)))
                }
            }
            return (affected, unreadable)
        }.value
        // Edits are made against the current text, so an edit since is fine;
        // another project or document, or a prompt closed meanwhile, is not.
        guard renameLabelRequest == request,
              origin.matches(generation: projectGeneration, snapshot: documentSnapshot) else { return nil }
        if !scan.unreadable.isEmpty {
            let names = scan.unreadable.prefix(3).map(\.lastPathComponent).joined(separator: ", ")
            let extra = scan.unreadable.count > 3 ? " (+\(scan.unreadable.count - 3) more)" : ""
            return "Cannot rename label because \(scan.unreadable.count == 1 ? "a file" : "\(scan.unreadable.count) files") could not be read as UTF-8: \(names)\(extra)."
        }
        let affected = scan.affected
        if let blocked = affected.first(where: { $0.dirty }) {
            return String(format: String(localized: "navigation.rename_dirty"), blocked.url.lastPathComponent)
        }
        // Renaming only the active file would leave the label half renamed.
        if !affected.isEmpty, capabilityLease?.access != .readWrite { return String(localized: "project.read_only") }
        navigationPrompt = nil
        renameLabelRequest = nil
        var count = 0, files = 0
        if let textView = environment?.editor.textView, activeDocumentURL?.pathExtension.lowercased() == "tex" {
            // One edit per key: the caret, folds and marks between keys stay put.
            let text = textView.string
            var index = text.utf8.startIndex, offset = 0
            let ranges = ProjectLanguageIndex.labelKeyRanges(in: text, key: old).map { range -> NSValue in
                index = text.utf8.index(index, offsetBy: range.utf8Offset - offset)
                offset = range.utf8Offset
                return NSValue(range: NSRange(index..<text.utf8.index(index, offsetBy: range.utf8Length), in: text))
            }
            if !ranges.isEmpty,
               textView.shouldChangeText(inRanges: ranges, replacementStrings: Array(repeating: new, count: ranges.count)) {
                for range in ranges.reversed() { textView.replaceCharacters(in: range.rangeValue, with: new) }
                textView.didChangeText()
                count += ranges.count
                files += 1
            }
        }
        // A file that changed or became unsaved since the scan is skipped and named.
        var written: [URL] = [], failed: [URL] = [], changed: [URL] = [], outside: [URL] = [], tooLarge: [URL] = []
        let generation = projectGeneration
        for file in affected {
            guard projectGeneration == generation else { return nil }
            switch await transformFileOnDisk(file.url, expected: file.baseline, { text in
                let renamed = ProjectLanguageIndex.renameLabel(in: text, from: old, to: new)
                return renamed.count > 0 ? (renamed.text, renamed.count) : nil
            }) {
            case .saved(let replaced):
                count += replaced
                files += 1
                written.append(file.url)
            case .failed, .readOnly:
                failed.append(file.url)
            case .tooLarge:
                tooLarge.append(file.url)
            case .dirty, .changed, .unchanged:
                changed.append(file.url)
            case .outsideProject:
                outside.append(file.url)
            }
        }
        guard projectGeneration == generation else { return nil }
        var note = String(format: String(localized: "navigation.renamed"), "\(count)", "\(files)")
        if let problem = writeProblemNote(
            failed: failed, changed: changed, changedFormat: String(localized: "navigation.rename_changed"), outside: outside,
            tooLarge: tooLarge
        ) {
            note += "\n" + problem
        }
        if let failure = await uploadDiskEdits(written) {
            note += "\n" + String(format: String(localized: "remote.build.upload_failed"), failure)
        }
        showNavigationNote(note)
        return nil
    }

    /// The file `\includegraphics{name}` in `file` loads, found like the build does.
    private func resolveGraphic(_ name: String, in file: URL) -> URL? {
        var resolver = TeXProjectResolver()
        resolver.diskCache = resolverDiskCache
        if let text = environment?.editor.textView.string { resolver.activeText = (file, text) }
        return resolver.graphic(name, in: file, main: buildSourceURL() ?? file)
    }

    /// What hovering the reference key at `utf16Offset` of the active
    /// document's `text` shows: a citation's entry, a label's context and
    /// place, an included file's path and first heading, a graphic's
    /// thumbnail and path. Nil for anything else.
    func referencePreview(in text: String, at utf16Offset: Int) async -> ReferencePreview? {
        let string = text as NSString
        guard utf16Offset <= string.length, let active = activeDocumentURL,
              let token = ReferenceToken.at(source: text, utf8Offset: string.substring(to: utf16Offset).utf8.count)
        else { return nil }
        let start = String(decoding: text.utf8.prefix(token.range.utf8Offset), as: UTF8.self).utf16.count
        let range = NSRange(location: start, length: token.key.utf16.count)
        // A caret just after the group still names its key; a pointer there is on other text.
        guard utf16Offset <= NSMaxRange(range) else { return nil }
        let rootPrefix = (projectURL?.resolvingSymlinksInPath().standardizedFileURL.path ?? "") + "/"
        func shown(_ path: String) -> String { path.hasPrefix(rootPrefix) ? String(path.dropFirst(rootPrefix.count)) : path }
        // The popover clips; a long title or author list is cut.
        func lines(_ values: [String?]) -> String {
            values.compactMap { $0 }.map { $0.count > 100 ? String($0.prefix(100)) + "…" : $0 }.joined(separator: "\n")
        }
        switch token.kind {
        case .citation:
            guard let item = bibliographyItems.first(where: { $0.entry.key == token.key }) else { return nil }
            let entry = item.entry
            return ReferencePreview(range: range, text: lines([entry.key, entry.title, entry.author, entry.year, item.url.lastPathComponent]))
        case .reference:
            guard let label = labelItems.first(where: { $0.name == token.key }) else { return nil }
            let place = "\((label.file ?? active).lastPathComponent):\(label.line)"
            return ReferencePreview(range: range, text: lines([label.name, languageIndex?.labelDetails[label.name], place]))
        case .include:
            guard let indexed = languageIndex,
                  let id = indexed.index.definition(
                    of: token, from: active.resolvingSymlinksInPath().standardizedFileURL.path, root: indexed.root)?.sourceID,
                  FileManager.default.fileExists(atPath: id) else { return nil }
            return ReferencePreview(range: range, text: lines([shown(id), indexed.index.snapshots[id]?.outline.first?.title]))
        case .graphic:
            guard let url = resolveGraphic(token.key, in: active) else { return nil }
            let scale = environment?.editor.textView.window?.backingScaleFactor ?? 2
            let thumbnail = await Task.detached(priority: .userInitiated) {
                let request = QLThumbnailGenerator.Request(
                    fileAt: url, size: CGSize(width: 240, height: 180), scale: scale, representationTypes: .thumbnail)
                return (try? await QLThumbnailGenerator.shared.generateBestRepresentation(for: request))
                    .map { CroppedImage(image: $0.cgImage) }
            }.value
            return ReferencePreview(range: range, text: shown(url.path), image: thumbnail?.image, scale: scale)
        case .label, .bibliography:
            return nil
        }
    }

    /// The reference-like token at the caret of the live editor text.
    private func referenceTokenAtCaret() -> ReferenceToken? {
        guard let textView = environment?.editor.textView else { return nil }
        let text = textView.string as NSString
        let caret = min(textView.selectedRange().location, text.length)
        return ReferenceToken.at(source: textView.string, utf8Offset: text.substring(to: caret).utf8.count)
    }

    private func showNavigationNote(_ note: String) {
        navigationNote = note
        navigationNoteTask?.cancel()
        navigationNoteTask = Task { [weak self] in
            try? await Task.sleep(for: .seconds(4))
            guard !Task.isCancelled else { return }
            self?.navigationNote = nil
        }
    }

    // MARK: - Project search

    /// ⌘⇧F — the sidebar's Search page with its query focused.
    func showProjectSearch() {
        sidebarVisible = true
        navigatorSection = .search
        projectSearchFocusRequest += 1
    }

    /// Same file as the active editor, however the path is spelled.
    private func isActiveDocument(_ url: URL) -> Bool {
        activeDocumentURL?.resolvingSymlinksInPath() == url.resolvingSymlinksInPath()
    }

    /// Searches every source file off the main actor; open documents
    /// contribute their live text. A `replacement` is previewed on the same text.
    private func scanProject(
        _ options: SearchOptions, with replacement: String?
    ) async -> Result<(files: [ProjectSearchFile], unreadable: [URL]), Error> {
        var dirtyByRelative: [String: String] = [:]
        for session in registeredSessions {
            if Task.isCancelled { return .success(([], [])) }
            let snapshot = await session.snapshot()
            if snapshot.saveState != .clean {
                dirtyByRelative[session.path.rawValue] = snapshot.text
            }
        }
        let root = projectURL
        let fileFilter = ProjectSearch.PathFilter(options)
        let sourceFiles = projectFiles.filter { url in
            guard Self.isSourceFile(url) else { return false }
            guard !fileFilter.isEmpty, let root, let relative = try? Self.relativePath(for: url, root: root) else { return true }
            return fileFilter.matches(relative.rawValue)
        }
        let activeURL = activeDocumentURL
        let activeText = environment?.editor.textView.string
        let overrides = dirtyByRelative
        if Task.isCancelled { return .success(([], [])) }
        let candidates = sourceFiles
        let task = Task.detached(priority: .userInitiated) { () -> Result<(files: [ProjectSearchFile], unreadable: [URL]), Error> in
            // An alias and its target are one file: preview and rewrite it once.
            var destinations: Set<URL> = []
            let sourceFiles = candidates.filter { destinations.insert($0.resolvingSymlinksInPath()).inserted }
            let compiled: ProjectSearch.CompiledQuery
            do {
                guard let q = try ProjectSearch.compile(options) else { return .success(([], [])) }
                compiled = q
            } catch {
                return .failure(error)
            }
            let activeStandardized = activeURL?.standardizedFileURL
            let activeResolved = activeURL?.resolvingSymlinksInPath().standardizedFileURL
            let activeIdentity: (dev: dev_t, ino: ino_t)? = activeURL.flatMap { url in
                var st = stat()
                return stat(url.path, &st) == 0 ? (st.st_dev, st.st_ino) : nil
            }
            @Sendable func isActive(_ url: URL) -> Bool {
                let standardized = url.standardizedFileURL
                if standardized == activeStandardized || standardized == activeResolved { return true }
                guard let activeIdentity else { return false }
                var st = stat()
                return stat(url.path, &st) == 0 && st.st_dev == activeIdentity.dev && st.st_ino == activeIdentity.ino
            }
            @Sendable func searchSlice(_ slice: ArraySlice<URL>) -> (files: [ProjectSearchFile], unreadable: [URL]) {
                var results: [ProjectSearchFile] = []
                var unreadable: [URL] = []
                var rows = ProjectSearchFile.rowCap
                for url in slice {
                    if Task.isCancelled { return (results, unreadable) }
                    let text: String
                    if let activeText, isActive(url) {
                        text = activeText
                    } else if let root, let relative = try? WorkspaceModel.relativePath(for: url, root: root),
                              let dirty = overrides[relative.rawValue] {
                        text = dirty
                    } else {
                        do {
                            text = try WorkspaceModel.readExactUTF8(url)
                        } catch {
                            unreadable.append(url)
                            continue
                        }
                    }
                    // A file past the row budget still counts, so Replace all and the totals cover it.
                    let hits = ProjectSearch.search(text, query: compiled, limit: rows, replacement: replacement)
                    if hits.count > 0 {
                        rows -= hits.matches.count
                        results.append(ProjectSearchFile(
                            url: url, count: hits.count, matches: hits.matches, replacements: hits.replacements,
                            baseline: replacement == nil ? nil : .hashing(text)
                        ))
                    }
                }
                return (results, unreadable)
            }
            guard sourceFiles.count >= 16 else {
                return .success(searchSlice(sourceFiles[...]))
            }
            let workers = min(max(ProcessInfo.processInfo.activeProcessorCount, 1), min(8, sourceFiles.count))
            let chunkSize = (sourceFiles.count + workers - 1) / workers
            let ordered = await withTaskGroup(of: (Int, [ProjectSearchFile], [URL]).self) { group in
                for chunkIndex in 0..<workers {
                    let start = chunkIndex * chunkSize
                    guard start < sourceFiles.count else { break }
                    let end = min(start + chunkSize, sourceFiles.count)
                    let slice = sourceFiles[start..<end]
                    group.addTask {
                        let out = searchSlice(slice)
                        return (chunkIndex, out.files, out.unreadable)
                    }
                }
                var buckets = Array(repeating: [ProjectSearchFile](), count: workers)
                var unreadableBuckets = Array(repeating: [URL](), count: workers)
                for await (index, found, bad) in group {
                    buckets[index] = found
                    unreadableBuckets[index] = bad
                }
                return (files: buckets.flatMap { $0 }, unreadable: unreadableBuckets.flatMap { $0 })
            }
            return .success(ordered)
        }
        return await withTaskCancellationHandler {
            await task.value
        } onCancel: {
            task.cancel()
        }
    }

    private func applyProjectSearch(
        _ options: SearchOptions, _ result: Result<(files: [ProjectSearchFile], unreadable: [URL]), Error>
    ) {
        let payload = try? result.get()
        let matches = payload?.files ?? []
        let unreadable = payload?.unreadable ?? []
        let invalid = payload == nil
        if projectSearchOptions != options { projectSearchOptions = options }
        if projectSearchResults != matches { projectSearchResults = matches }
        if projectSearchInvalid != invalid { projectSearchInvalid = invalid }
        if !unreadable.isEmpty {
            let names = unreadable.prefix(3).map(\.lastPathComponent).joined(separator: ", ")
            let extra = unreadable.count > 3 ? " (+\(unreadable.count - 3) more)" : ""
            projectSearchNote = "Skipped \(unreadable.count) unreadable file\(unreadable.count == 1 ? "" : "s"): \(names)\(extra)."
        }
    }

    /// A search with the options already shown keeps a pending preview, so
    /// the debounced search landing after Replace All does not cancel it.
    func searchProject(_ options: SearchOptions) async {
        projectSearchRequest = options
        // Write only changes: each publish re-renders the workspace, which
        // can close an open completion popup.
        if options != projectSearchOptions, projectReplacePreview != nil { projectReplacePreview = nil }
        guard !options.query.isEmpty else {
            if projectSearchOptions != nil { projectSearchOptions = nil }
            if !projectSearchResults.isEmpty { projectSearchResults = [] }
            if projectSearchInvalid { projectSearchInvalid = false }
            return
        }
        let replacement = projectReplacePreview
        let result = await scanProject(options, with: replacement?.replacement)
        guard !Task.isCancelled, projectSearchRequest == options else { return }
        // A preview that appeared during the scan brought its own results.
        guard projectReplacePreview == nil || projectReplacePreview == replacement else { return }
        applyProjectSearch(options, result)
    }

    /// Replace all, step one: search with exactly these options and show
    /// every hit with its replacement plus the files that will be skipped.
    func previewProjectReplace(_ options: SearchOptions, with replacement: String) async {
        projectSearchNote = nil
        projectSearchRequest = options
        cancelProjectReplace()
        let request = projectReplaceRequest
        guard !options.query.isEmpty else { return }
        let result = await scanProject(options, with: replacement)
        guard !Task.isCancelled, projectSearchRequest == options, projectReplaceRequest == request else { return }
        let found = (try? result.get().files) ?? []
        guard let root = projectURL else { return }
        var skipped: Set<URL> = [], outside: Set<URL> = []
        for file in found {
            if ProjectContainment.resolvedRelativePath(of: file.url, in: root) == nil {
                outside.insert(file.url)
            } else if !isActiveDocument(file.url), await !sessionsAreClean(for: file.url) {
                skipped.insert(file.url)
            }
        }
        guard projectSearchRequest == options, projectReplaceRequest == request else { return }
        // Published with the preview, so no other search replaces these rows between.
        applyProjectSearch(options, result)
        guard !found.isEmpty else { return }
        let approved = found.filter { !skipped.contains($0.url) && !outside.contains($0.url) }
        projectReplacePreview = ProjectReplacePreview(
            options: options, replacement: replacement, approved: approved.map(\.url),
            baselines: Dictionary(approved.compactMap { file in file.baseline.map { (file.url, $0) } }, uniquingKeysWith: { first, _ in first }),
            skipped: skipped, outside: outside
        )
    }

    /// Drops the shown preview and any still being scanned.
    func cancelProjectReplace() {
        projectReplaceRequest &+= 1
        if projectReplacePreview != nil { projectReplacePreview = nil }
    }

    /// Replace all, step two, limited to the files the preview approved and
    /// to the text each had then: a file changed since is skipped and named.
    /// The active document changes through its text view (one undo step),
    /// every other file through `transformFileOnDisk`, which skips sessions
    /// that became unsaved and files that now lead outside the project.
    func confirmProjectReplace() async {
        guard let preview = projectReplacePreview, let root = projectURL else { return }
        cancelProjectReplace()
        let options = preview.options, replacement = preview.replacement
        if capabilityLease?.access != .readWrite, preview.approved.contains(where: { !isActiveDocument($0) }) {
            // Changing only the active file would leave the project half replaced.
            projectSearchNote = String(localized: "project.read_only")
            return
        }
        var files = 0, matches = 0, skipped = preview.skipped.count, written: [URL] = []
        var failed: [URL] = [], changed: [URL] = [], tooLarge: [URL] = [], outside = Array(preview.outside)
        var destinations: Set<String> = []
        let generation = projectGeneration
        for url in preview.approved {
            // The project closed during an earlier write: report nothing into the next one.
            guard projectGeneration == generation else { return }
            guard let destination = ProjectContainment.resolvedRelativePath(of: url, in: root) else {
                outside.append(url)
                continue
            }
            guard destinations.insert(destination).inserted else { continue }
            if isActiveDocument(url) {
                guard let textView = environment?.editor.textView else { continue }
                let text = textView.string
                guard DiskContentHash.hashing(text) == preview.baselines[url] else {
                    changed.append(url)
                    continue
                }
                // Off the main actor: a large file's rewrite and diff would stall typing.
                let job = Task.detached(priority: .userInitiated) { () throws -> (span: (range: Range<Int>, replacement: String), count: Int)? in
                    let replaced = try ProjectSearch.replaceAll(text, options: options, with: replacement)
                    guard replaced.count > 0 else { return nil }
                    return (ProjectSearch.changedSpan(text, replaced.text), replaced.count)
                }
                let edit: (span: (range: Range<Int>, replacement: String), count: Int)?
                do { edit = try await job.value } catch {
                    // Too large to open again once saved: the document stays as it was.
                    failed.append(url)
                    continue
                }
                guard projectGeneration == generation else { return }
                guard let edit else { continue }
                // An edit typed meanwhile, or a tab switch, invalidates the span.
                guard isActiveDocument(url), environment?.editor.textView === textView, DiskContentHash.hashing(textView.string) == preview.baselines[url] else {
                    changed.append(url)
                    continue
                }
                let range = NSRange(edit.span.range)
                guard textView.shouldChangeText(in: range, replacementString: edit.span.replacement) else { continue }
                textView.replaceCharacters(in: range, with: edit.span.replacement)
                textView.didChangeText()
                files += 1
                matches += edit.count
                continue
            }
            guard let baseline = preview.baselines[url] else { changed.append(url); continue }
            switch await transformFileOnDisk(url, expected: baseline, { diskText in
                // Throws past the reader's limit: the file is named as not changed.
                let replaced = try ProjectSearch.replaceAll(diskText, options: options, with: replacement)
                return replaced.count > 0 ? (replaced.text, replaced.count) : nil
            }) {
            case .saved(let count):
                files += 1
                matches += count
                written.append(url)
            case .dirty:
                skipped += 1
            case .changed:
                changed.append(url)
            case .outsideProject:
                outside.append(url)
            case .failed, .readOnly:
                failed.append(url)
            case .tooLarge:
                tooLarge.append(url)
            case .unchanged:
                break
            }
        }
        guard projectGeneration == generation else { return }
        var note = String(format: String(localized: "search.project.replaced"), matches, files)
        if skipped > 0 {
            note += "\n" + String(format: String(localized: "search.project.skipped"), skipped)
        }
        if let problem = writeProblemNote(
            failed: failed, changed: changed, changedFormat: String(localized: "search.project.changed"), outside: outside,
            tooLarge: tooLarge
        ) {
            note += "\n" + problem
        }
        if let failure = await uploadDiskEdits(written) {
            note += "\n" + String(format: String(localized: "remote.build.upload_failed"), failure)
        }
        await refreshTodosFromDisk()
        // A query typed during the writes owns the list now; don't overwrite it.
        guard projectSearchRequest == options else { projectSearchNote = note; return }
        await searchProject(options)
        projectSearchNote = note
    }

    /// Click-to-jump: activate the hit's file when needed, then put the
    /// caret on the match.
    func openSearchMatch(_ url: URL, _ match: SearchMatch) async {
        if !isActiveDocument(url) {
            await activateDocument(url)
        }
        guard isActiveDocument(url) else { return }
        jumpTo(line: match.line, column: match.column)
    }

    /// True when no registered session holds unsaved edits for the file
    /// `url` names, however a session spells its path (an alias included).
    private func sessionsAreClean(for url: URL) async -> Bool {
        guard let root = projectURL else { return true }
        let destination = url.resolvingSymlinksInPath()
        for session in registeredSessions
        where root.appendingPathComponent(session.path.rawValue).resolvingSymlinksInPath() == destination {
            if await session.snapshot().saveState != .clean { return false }
        }
        return true
    }

    func fileDisplayName(_ url: URL) -> String {
        guard let root = projectURL, let path = try? Self.relativePath(for: url, root: root) else {
            return url.lastPathComponent
        }
        return projectFileNames[path.rawValue] ?? url.lastPathComponent
    }

    /// The first project file whose symlink-resolved URL is `resolved`.
    /// The map is built on the first lookup after an inventory change, so
    /// jumps and lookups stop resolving every project file each time.
    func projectFile(resolvedTo resolved: URL) -> URL? {
        if projectFilesByResolvedURL == nil {
            var map: [URL: URL] = [:]
            for file in projectFiles where map[file.resolvingSymlinksInPath()] == nil {
                map[file.resolvingSymlinksInPath()] = file
            }
            projectFilesByResolvedURL = map
        }
        return projectFilesByResolvedURL?[resolved]
    }

    /// Re-walks the project off the main actor and replaces the inventory.
    /// One walk runs at a time; a caller that arrives mid-walk waits for a
    /// walk that starts after it asked, so no caller (a move rebinding its
    /// tab, say) resumes on an inventory older than its own change.
    func refreshInventory() async {
        if let running = inventoryWalk {
            inventoryWalkAgain = true
            return await running.value
        }
        let walk = Task { @MainActor [weak self] in
            guard let self else { return }
            repeat {
                self.inventoryWalkAgain = false
                guard let root = self.projectURL else { break }
                // R6BM-50: a file appended or a project opened mid-walk bumps
                // the generation; the stale result is dropped and walked again.
                self.folderScanGeneration &+= 1
                let scanGeneration = self.folderScanGeneration
                let discovered = await Task.detached(priority: .utility) {
                    try? Self.discoverTexFiles(root: root, selected: root, isDirectory: true)
                }.value
                guard self.projectURL == root else { break }
                guard self.folderScanGeneration == scanGeneration else {
                    self.inventoryWalkAgain = true
                    continue
                }
                guard let discovered else { continue }
                // R6M-100: deleted or renamed files leave the sidebar too.
                self.projectScanLimited = discovered.limited
                self.setProjectInventory(files: discovered.files, directories: discovered.directories)
                self.reconcileOpenURLsWithInventory()
                self.refreshBuildTarget()
            } while self.inventoryWalkAgain
            self.inventoryWalk = nil
        }
        inventoryWalk = walk
        await walk.value
    }

    /// Replaces the inventory with one tree rebuild.
    func setProjectInventory(files: [URL], directories: [URL]) {
        projectDirectories = directories
        projectFiles = files
    }

    private func rebuildProjectTree() {
        let prefix: String? = projectURL.map { root in
            let rootPath = root.standardizedFileURL.path
            return rootPath == "/" ? "/" : rootPath + "/"
        }
        func relative(_ url: URL) -> String? {
            guard let prefix else { return nil }
            let path = url.standardizedFileURL.path
            guard path.hasPrefix(prefix) else { return nil }
            return String(path.dropFirst(prefix.count))
        }
        var relativeFiles: [(url: URL, path: String)] = []
        let paths = projectFiles.map { url in
            guard let path = relative(url) else { return url.lastPathComponent }
            if let normalized = try? NormalizedRelativePath(rawValue: path) {
                relativeFiles.append((url, normalized.rawValue))
            }
            return path
        }
        let directories = projectDirectories.map { relative($0) ?? $0.lastPathComponent }
        projectRelativeFiles = relativeFiles
        projectFilesByResolvedURL = nil
        resolverCanonicalCache = [:]
        projectFileNames = projectFileLabels(paths)
        projectTree = buildProjectFileTree(relativePaths: paths, relativeDirectories: directories)
    }

    /// Re-enumerates the project tree (sidebar rescan button).
    func rescanProject() {
        Task { @MainActor [weak self] in
            await self?.rescanProjectNow()
        }
    }

    func rescanProjectNow() async {
        guard let root = projectURL else { return }
        await refreshInventory()
        guard projectURL == root else { return }
        refreshStructure()
        // Explicit rescan: re-stat unopened inputs too.
        requestEmbeddedPreviewFlush(force: true)
    }


    /// One item per `% TODO:`/`% DONE:` comment TeX reads as a comment,
    /// in file order like the reference editor's checklist.
    nonisolated static func parseTodos(_ text: String, file: String, url: URL) -> [DocumentTodoItem] {
        TodoComments.scan(text).map { DocumentTodoItem(file: file, url: url, line: $0.line, text: $0.text, done: $0.done) }
    }

    nonisolated static func parseBibliography(files: [URL], root: URL?) -> [BibliographyItem] {
        var items: [BibliographyItem] = []
        for file in files {
            guard let data = try? RegularFile.read(file, maxBytes: Self.maxTextBytes),
                  // Latin-1 decodes any bytes, so a non-UTF-8 .bib still yields its ASCII keys.
                  let text = String(data: data, encoding: .utf8) ?? String(data: data, encoding: .isoLatin1) else { continue }
            items += parseBibliographyItems(in: text, url: file, root: root)
        }
        return items
    }

    nonisolated static func parseBibliographyItems(in text: String, url: URL, root: URL?) -> [BibliographyItem] {
        let name = (try? relativePath(for: url, root: root ?? url.deletingLastPathComponent()).rawValue) ?? url.lastPathComponent
        let lines = TeXLines(text.utf8)
        return LanguageIndex.bibliographyEntries(in: text).map { entry in
            let offset = entry.range.utf8Offset
            return BibliographyItem(id: "\(url.path)#\(offset)", entry: entry, file: name, url: url, line: lines.line(at: offset))
        }
    }

    // MARK: - Build target & console commands

    /// Toggles the build-target pin on the active document (File → Pin/Unpin).
    func togglePinnedBuildTarget() {
        guard let url = activeDocumentURL, url.pathExtension.lowercased() == "tex" else { return }
        setPinnedBuildTarget(pinnedBuildTarget == url ? nil : url)
    }

    /// Pins `url` as the project's main build target (or clears the pin when nil).
    func setPinnedBuildTarget(_ url: URL?) {
        if let url, url.pathExtension.lowercased() != "tex" { return }
        let normalized = url?.standardizedFileURL
        guard pinnedBuildTarget != normalized else { return }
        // An editing preview on screen comes back after the stop below; read before the refresh can clear the retained PDF.
        let restartPreview = embeddedPreviewComesBack
        let previousTarget = buildSourceURL()
        pinnedBuildTarget = normalized
        refreshBuildTarget()
        // The outline and static issues follow the build root.
        scheduleStructureRefresh()
        // Pin/unpin switches the build context: live work for the old
        // target is dead, and its retained preview is not this target's.
        performLiveRequests(liveScheduler.invalidate(clearQueuedManual: false))
        if restartPreview { embeddedPreview.restartAfterTargetChange = true }
        retireEmbeddedPreviewForTargetChange()
        retainedPDF = nil
        if buildSourceURL() != previousTarget {
            syncTeXBinding = nil
            syncTeXState = .unavailable("Build the selected target to enable SyncTeX.")
        }
        syncTeXEpoch = UUID()
        Task { await restoreBuiltPreview() }
    }

    /// Persists the console command fields per project root so each project
    /// keeps its own build/custom commands like texspark does.
    private func loadProjectCommands(root: URL) {
        isLoadingProjectCommands = true
        defer { isLoadingProjectCommands = false }
        let key = "commands.\(root.standardizedFileURL.path)"
        let stored = UserDefaults.standard.dictionary(forKey: key)
        buildCommandText = stored?["build"] as? String ?? settings.defaultBuildCommand
        customCommandText = stored?["custom"] as? String ?? settings.defaultCustomCommand
    }

    func persistCommands() {
        guard let root = projectURL else { return }
        UserDefaults.standard.set(
            ["build": buildCommandText, "custom": customCommandText],
            forKey: "commands.\(root.standardizedFileURL.path)"
        )
    }

    /// Re-reads the active document from disk (editor toolbar reload button).
    /// Clean sessions adopt the disk bytes; dirty sessions surface a conflict.
    func reloadActiveDocumentFromDisk() async {
        guard let url = activeDocumentURL else { return }
        await processDiskChange(url)
    }

    /// Footer path label: the active document's project-relative path, like
    /// the reference editor's bottom-left path chip.
    var activeDocumentRelativePath: String? {
        guard let url = activeDocumentURL, let root = projectURL else { return nil }
        return try? Self.relativePath(for: url, root: root).rawValue
    }

    /// Re-runs the syntax highlighter after appearance changes.
    func rehighlight() {
        highlighter.highlightNow()
        splitPane?.highlighter.highlightNow()
    }

    /// Runs the configured custom command (⌃⌘B) in the console's interactive
    /// terminal so the user sees live output — the reference editor's
    /// behaviour of running saved commands in the embedded shell.
    func runCustomCommand() async {
        let template = customCommandText.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !template.isEmpty else { return }
        guard settings.settings.build.customShellAcknowledged else {
            terminalSession.feed("\u{001B}[33mEnable shell commands in Settings → Compile first.\u{001B}[0m\r\n")
            consoleSection = .terminal
            bottomPanelVisible = true
            return
        }
        terminalSession.send(substituteCommandPlaceholders(template))
        consoleSection = .terminal
        bottomPanelVisible = true
    }

    /// Sends a line to the interactive terminal — kept for programmatic
    /// callers; the terminal itself already handles direct typing.
    func runTerminalInput(_ command: String) {
        let trimmed = command.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return }
        terminalSession.send(trimmed)
        consoleSection = .terminal
        bottomPanelVisible = true
    }

    /// Expands {file} / {filename} / {outdir} against the current build
    /// source. {file}/{filename} stay raw for compatibility with manual
    /// templates (a user-quoted `"{file}"` keeps its quotes); {outdir}
    /// becomes a single-quoted POSIX word and an already-quoted
    /// `"{outdir}"`/`'{outdir}'` collapses to it rather than nesting.
    /// One pass over the original template — a substituted value is
    /// never rescanned.
    func substituteCommandPlaceholders(_ template: String, outputDirectory: String = ".") -> String {
        let relative = buildSourceRelativePath() ?? "main.tex"
        let stem = (relative as NSString).deletingPathExtension
        return BuildCommandPlaceholders.expand(
            template, file: relative, filename: stem,
            outdir: outputDirectory, quotePaths: false
        )
    }

    /// Chapters and bibliography files share their owning main document.
    func buildSourceURL() -> URL? { pinnedBuildTarget ?? automaticBuildTarget }

    /// File → Export Submission Bundle…: flattens (when `latexpand` is installed),
    /// strips comments, collects figures/styles/bbl, and writes a zip archive.
    func exportSubmissionBundle() {
        guard projectURL != nil, buildSourceURL() != nil else { return }
        Task { @MainActor in
            var hasUnsaved = false
            for session in registeredSessions {
                if await session.snapshot().saveState != .clean {
                    hasUnsaved = true
                    break
                }
            }
            if hasUnsaved {
                let prompt = NSAlert()
                prompt.alertStyle = .informational
                prompt.messageText = String(localized: "submission.unsaved_title")
                prompt.informativeText = String(localized: "submission.unsaved_detail")
                prompt.addButton(withTitle: String(localized: "submission.save_and_export"))
                prompt.addButton(withTitle: String(localized: "workspace.prompt_cancel"))
                guard prompt.runModal() == .alertFirstButtonReturn else { return }
                if let problem = await persistDirtySessions() {
                    let alert = NSAlert()
                    alert.alertStyle = .warning
                    alert.messageText = String(format: String(localized: "submission.failed"), problem)
                    alert.runModal()
                    return
                }
                refreshBuildTarget()
            }
            guard let root = projectURL, let main = buildSourceURL() else { return }
            let panel = NSSavePanel()
            panel.title = String(localized: "command.export_submission_bundle")
            panel.allowedContentTypes = [.zip]
            panel.nameFieldStringValue = main.deletingPathExtension().lastPathComponent + ".zip"
            panel.directoryURL = root
            guard panel.runModal() == .OK, let destination = panel.url else { return }
            let env = await StreamingBuildExecutor.buildEnvironment(.inherit(overrides: [:]))
            let pathEnv: String
            if case let .inherit(overrides) = env, let p = overrides["PATH"] {
                pathEnv = p
            } else {
                pathEnv = ProcessInfo.processInfo.environment["PATH"] ?? "/usr/bin:/bin"
            }
            // The live preview's recorder, beside the final build's that the resolver reads.
            let liveRecorder = (try? Self.relativePath(for: main, root: root)).map {
                root.appendingPathComponent(Self.livePDFPath(forSourcePath: $0.rawValue)).deletingPathExtension().appendingPathExtension("fls")
            }
            // R12M-24: an SSH project's builds run on the device, whose folders may exist here too.
            let onDevice = remote != nil
            do {
                let (report, recorder) = try await Task.detached(priority: .userInitiated) {
                    var resolver = TeXProjectResolver()
                    let found = resolver.submissionInputs(for: main, projectRoot: root, recorders: liveRecorder.map { [$0] } ?? [], onDevice: onDevice)
                    let report = try SubmissionBundle.export(
                        root: root,
                        main: main,
                        files: found.files,
                        missingFigures: found.missingFigures,
                        destination: destination,
                        path: pathEnv,
                        listings: found.listings
                    )
                    return (report, found.recorder)
                }.value
                let alert = NSAlert()
                let key = report.latexpand ? "submission.exported_flattened" : "submission.exported"
                alert.messageText = String(
                    format: Bundle.main.localizedString(forKey: key, value: nil, table: nil),
                    String(report.files),
                    destination.lastPathComponent
                )
                var notes: [String] = []
                if !report.missingFigures.isEmpty {
                    notes.append(String(
                        format: String(localized: "submission.missing_figures"),
                        report.missingFigures.joined(separator: ", ")
                    ))
                }
                // R11M-05, R11M-08: say when the build's file list could not help.
                switch recorder {
                case .stale: notes.append(String(localized: "submission.recorder_stale"))
                case .absent: notes.append(String(localized: "submission.recorder_absent"))
                case .used: break
                }
                // R20D-15: the reader may not expect any comment in the archive.
                if report.text.keptComments > 0 {
                    notes.append(String(format: String(localized: "submission.comments_kept"), String(report.text.keptComments)))
                }
                if report.text.keptAfterEnd { notes.append(String(localized: "submission.text_after_end_kept")) }
                alert.alertStyle = notes.isEmpty ? .informational : .warning
                // R20D-04: what the paper does not print stayed out.
                if report.text.cutAfterEnd { notes.append(String(localized: "submission.text_after_end")) }
                if report.text.emptiedBlocks > 0 {
                    notes.append(String(format: String(localized: "submission.hidden_blocks"), String(report.text.emptiedBlocks)))
                }
                if !notes.isEmpty { alert.informativeText = notes.joined(separator: "\n\n") }
                alert.runModal()
            } catch {
                let alert = NSAlert()
                alert.alertStyle = .warning
                let detail = (error as? SubmissionBundle.StaleBibliographyError).map {
                    String(format: String(localized: "submission.stale_bibliography"), $0.bbl)
                } ?? (error as? SubmissionBundle.UnreadableInputError).map {
                    String(format: String(localized: "submission.unreadable_input"), $0.path)
                } ?? error.localizedDescription
                alert.messageText = String(format: String(localized: "submission.failed"), detail)
                alert.runModal()
            }
        }
    }

    func refreshBuildTarget() {
        let previousTarget = buildSourceURL()
        var resolver = TeXProjectResolver()
        resolver.diskCache = resolverDiskCache
        resolver.canonicalCache = resolverCanonicalCache
        if let url = activeDocumentURL, let text = documentSnapshot?.text {
            resolver.activeText = (url, text)
        }
        do {
            automaticBuildTarget = try resolver.resolve(active: activeDocumentURL, files: projectFiles,
                                                        preferred: automaticBuildTarget)
            buildTargetMessage = automaticBuildTarget == nil
                ? "No main TeX document was found. Open the project folder or set % !TeX root in the chapter." : nil
        } catch {
            automaticBuildTarget = nil
            buildTargetMessage = error.localizedDescription
        }
        let project = resolver.documentProject(active: activeDocumentURL, main: automaticBuildTarget,
                                               root: projectURL, files: projectFiles)
        if documentProject != project { documentProject = project }
        resolverDiskCache = resolver.diskCache
        resolverCanonicalCache = resolver.canonicalCache
        // Only a change of the resolved target retires live work — tab
        // switches inside the same document keep pending edits alive.
        if buildSourceURL() != previousTarget {
            performLiveRequests(liveScheduler.invalidate(clearQueuedManual: false))
            retireEmbeddedPreviewForTargetChange()
            // A different main means the retained PDF and any SyncTeX
            // binding/refresh belong to the previous target.
            retainedPDF = nil
            syncTeXBinding = nil
            syncTeXEpoch = UUID()
        }
        // Equation-preview context and exact preamble start at the main file.
        equationPreview?.setRootFile(buildSourceURL())
        refreshEquationPreviewProfile()
    }

    /// Unsaved text of an open document — the equation preview reads
    /// included definitions from buffers before disk.
    func openDocumentText(_ url: URL) async -> String? {
        guard let root = projectURL, let relative = try? Self.relativePath(for: url, root: root),
              let session = registeredSessions.first(where: { $0.path == relative }) else { return nil }
        return await session.snapshot().text
    }

    func buildSourceRelativePath() -> String? {
        guard let root = projectURL, let url = buildSourceURL() else { return nil }
        return try? Self.relativePath(for: url, root: root).rawValue
    }

    /// Build → Clean: removes generated artifacts for the current target.
    func cleanBuildArtifacts() {
        guard let root = projectURL, let relative = buildSourceRelativePath(), ensureWritableProject() else { return }
        let stem = (relative as NSString).deletingPathExtension
        let sources = projectFiles.compactMap { try? Self.relativePath(for: $0, root: root).rawValue }
        let targets = BuildOutputCleaner.targets(
            stem: stem,
            extensions: Self.generatedOutputExtensions,
            sources: sources,
            in: root,
            remote: remote != nil
        )
        var failed = BuildOutputCleaner.clean(targets, in: root)
        // R18M-03: the compiler preview's own auxiliaries, always on this Mac;
        // a stale .aux or .bbl there fails every later live build. The folder
        // is never in `targets`, which the device also gets.
        if liveScheduler.active == nil {
            let liveFolder = { (Self.livePDFPath(forSourcePath: $0) as NSString).deletingLastPathComponent }
            failed += BuildOutputCleaner.clean(
                [liveFolder(relative) + "/"], in: root,
                keeping: sources.filter { $0.lowercased().hasSuffix(".tex") }.map(liveFolder)
            )
        } else {
            terminalSession.feed("\u{001B}[33mkept the live preview files: a build is running. Clean again when it ends.\u{001B}[0m\r\n")
        }
        if let sync = remote?.sync {
            Task {
                do {
                    let kept = try await sync.removeBuildOutputs(targets)
                    if !kept.isEmpty {
                        terminalSession.feed("\u{001B}[33mcould not remove on the device: \(kept.joined(separator: ", "))\u{001B}[0m\r\n")
                    }
                } catch {
                    terminalSession.feed("\u{001B}[33mcould not clean on the device: \(error.localizedDescription)\u{001B}[0m\r\n")
                }
            }
        }
        // A PDF that could not be removed is still the latest build.
        if !failed.contains("\(stem).pdf") {
            if latestBuiltPDF?.path(for: relative) != nil { latestBuiltPDF = nil }
            // The binding's PDF and .synctex are gone; an editing preview's live in its session.
            if retainedPDF?.isEmbeddedPreview != true {
                invalidateSyncTeX(reason: "SyncTeX requires a completed build of the main document.")
            }
        }
        if failed.isEmpty {
            terminalSession.feed("\u{001B}[90mcleaned generated files for \(stem)\u{001B}[0m\r\n")
        } else {
            terminalSession.feed("\u{001B}[33mcould not remove: \(failed.joined(separator: ", "))\u{001B}[0m\r\n")
        }
        consoleSection = .terminal
        bottomPanelVisible = true
    }

    // MARK: - Helpers

    /// `discoverTexFiles`' whitelist — sources plus the figure formats the
    /// project tree lists. Build artifacts (aux/log/out/…/synctex.gz) stay
    /// hidden by omission; .pdf stays in because papers use PDF figures.
    nonisolated static let projectFileExtensions: Set<String> = [
        "tex", "bib", "md", "markdown", "sty", "cls", "bst", "tikz", "txt", "csv",
        "png", "jpg", "jpeg", "pdf", "eps", "svg", "gif", "tif", "tiff", "bmp", "webp",
    ]

    /// Extensionless or dot-named build and editor config files. The tree
    /// lists them and the editor opens them; other dot entries stay hidden.
    /// Linux and Windows keep the same list in `PROJECT_CONFIG_FILE_NAMES`.
    nonisolated static let projectConfigFileNames: Set<String> = [
        ".latexmkrc", "latexmkrc", ".gitignore", ".chktexrc", ".bibtoolrsc",
    ]

    /// Text files the editor can activate — figure rows open externally.
    nonisolated static func isSourceFile(_ url: URL) -> Bool {
        projectConfigFileNames.contains(url.lastPathComponent)
            || ["tex", "bib", "md", "markdown", "sty", "cls", "bst", "tikz", "txt"].contains(url.pathExtension.lowercased())
    }

    /// `.md` / `.markdown` get the live preview instead of the PDF column.
    nonisolated static func isMarkdown(_ url: URL) -> Bool {
        ["md", "markdown"].contains(url.pathExtension.lowercased())
    }

    var activeDocumentIsMarkdown: Bool {
        activeDocumentURL.map(Self.isMarkdown) ?? false
    }

    /// `FolderScanLimits` is the only copy of these numbers. Linux and
    /// Windows compile that file into the same constants.
    nonisolated static let maxScanEntries = FolderScanLimits.maxScanEntries
    nonisolated static let maxScanDirectories = FolderScanLimits.maxScanDirectories
    nonisolated static let maxListedSources = FolderScanLimits.maxListedSources
    nonisolated static let maxListedFigures = FolderScanLimits.maxListedFigures
    /// One limit for what the editor reads and what Replace All may write.
    nonisolated static let maxTextBytes = ProjectSearch.maxTextBytes
    nonisolated static let maxPreviewPDFBytes = BuildOrchestrator.maxBuildPDFBytes  // the size note names this cap
    nonisolated static let prunedDirectoryNames: Set<String> = ["node_modules", "__pycache__", "venv", ".venv"]

    nonisolated static func discoverTexFiles(
        root: URL,
        selected: URL,
        isDirectory: Bool
    ) throws -> ProjectFileScan {
        // A single-file open treats the file's directory as the project so
        // sibling .tex/.bib sources appear alongside it (matching how the
        // reference editor lists project files).
        let scanRoot = root.standardizedFileURL
        var rootInfo = stat()
        guard stat(scanRoot.path, &rootInfo) == 0 else { throw WorkspaceOpenError.unreadableProject }
        if let denied = PlatformPortError.projectDirectoryAccessError(at: scanRoot) {
            throw denied
        }
        var seenDirectories: Set<String> = ["\(rootInfo.st_dev):\(rootInfo.st_ino)"]
        let rootListing = RootListingFailure(scanRoot)
        guard let enumerator = FileManager.default.enumerator(
            at: scanRoot,
            includingPropertiesForKeys: [.isRegularFileKey, .isDirectoryKey, .isSymbolicLinkKey, .isPackageKey],
            options: [.skipsPackageDescendants],
            errorHandler: { failedURL, _ in
                rootListing.note(failedURL)
            }
        ) else { throw WorkspaceOpenError.unreadableProject }
        if rootListing.failed {
            throw PlatformPortError.accessDenied(scanRoot)
        }
        var files: [URL] = []
        var discoveredDirectories: [URL] = []
        var seenFiles = Set<URL>()
        var entries = 0
        var directories = 1
        var sources = 0
        var figures = 0
        var limited = false
        let keys: Set<URLResourceKey> = [.isRegularFileKey, .isDirectoryKey, .isSymbolicLinkKey, .isPackageKey, .isHiddenKey]
        while let url = enumerator.nextObject() as? URL {
            if rootListing.failed {
                throw PlatformPortError.accessDenied(scanRoot)
            }
            entries += 1
            if entries > Self.maxScanEntries {
                limited = true
                break
            }
            let values = try? url.resourceValues(forKeys: keys)
            // Hidden entries (a dot name or the Finder's hidden flag, such as
            // ~/Library) stay hidden except the config files TeX tools read.
            let name = url.lastPathComponent
            if name.hasPrefix(".") || values?.isHidden == true,
               !(Self.projectConfigFileNames.contains(name) && values?.isDirectory == false) {
                if values?.isDirectory != false { enumerator.skipDescendants() }
                continue
            }
            if values?.isSymbolicLink == true {
                enumerator.skipDescendants()
                var info = stat()
                if stat(url.path, &info) == 0, (info.st_mode & S_IFMT) == S_IFREG {
                    Self.recordDiscovered(
                        url, files: &files, seenFiles: &seenFiles,
                        sources: &sources, figures: &figures, limited: &limited
                    )
                }
                continue
            }
            if values?.isDirectory == true {
                if values?.isPackage == true || Self.prunedDirectoryNames.contains(url.lastPathComponent.lowercased()) {
                    enumerator.skipDescendants()
                    continue
                }
                var info = stat()
                if lstat(url.path, &info) != 0 || info.st_dev != rootInfo.st_dev {
                    enumerator.skipDescendants()
                    continue
                }
                if !seenDirectories.insert("\(info.st_dev):\(info.st_ino)").inserted {
                    enumerator.skipDescendants()
                    continue
                }
                directories += 1
                if directories > Self.maxScanDirectories {
                    limited = true
                    enumerator.skipDescendants()
                    break
                }
                discoveredDirectories.append(url.standardizedFileURL)
                continue
            }
            guard values?.isRegularFile == true else { continue }
            Self.recordDiscovered(
                url, files: &files, seenFiles: &seenFiles,
                sources: &sources, figures: &figures, limited: &limited
            )
        }
        if rootListing.failed {
            throw PlatformPortError.accessDenied(scanRoot)
        }
        if !isDirectory {
            let sel = selected.standardizedFileURL
            if !files.contains(sel) { files.append(sel) }
        }
        files.sort { $0.path.localizedStandardCompare($1.path) == .orderedAscending }
        discoveredDirectories.sort { $0.path.localizedStandardCompare($1.path) == .orderedAscending }
        return ProjectFileScan(files: files, directories: discoveredDirectories, limited: limited)
    }

    nonisolated private static func recordDiscovered(
        _ url: URL,
        files: inout [URL],
        seenFiles: inout Set<URL>,
        sources: inout Int,
        figures: inout Int,
        limited: inout Bool
    ) {
        let ext = url.pathExtension.lowercased()
        guard projectFileExtensions.contains(ext) || projectConfigFileNames.contains(url.lastPathComponent) else { return }
        let source = isSourceFile(url)
        if source {
            if sources >= maxListedSources {
                limited = true
                return
            }
        } else if figures >= maxListedFigures {
            limited = true
            return
        }
        let standardized = url.standardizedFileURL
        if seenFiles.insert(standardized).inserted {
            files.append(standardized)
            if source { sources += 1 } else { figures += 1 }
        }
    }

    /// A project file as the agent names it (absolute, maybe through
    /// /private for a project opened as /tmp, or relative to the project),
    /// relative to `root`; nil outside it.
    nonisolated static func projectRelativePath(agentPath path: String, root: URL) -> String? {
        let url = path.hasPrefix("/") ? URL(fileURLWithPath: path) : root.appendingPathComponent(path)
        let relative = (try? relativePath(for: url, root: root))
            ?? (try? relativePath(for: url.resolvingSymlinksInPath(), root: root.resolvingSymlinksInPath()))
        return relative?.rawValue
    }

    nonisolated static func relativePath(for url: URL, root: URL) throws -> NormalizedRelativePath {
        let rootPath = root.standardizedFileURL.path
        let filePath = url.standardizedFileURL.path
        let prefix = rootPath == "/" ? "/" : rootPath + "/"
        guard filePath.hasPrefix(prefix) else { throw WorkspaceOpenError.outsideProject }
        return try NormalizedRelativePath(rawValue: String(filePath.dropFirst(prefix.count)))
    }

    nonisolated static func readExactUTF8(_ url: URL) throws -> String {
        // A pipe or device put at the path fails here instead of blocking the read.
        guard let data = try? RegularFile.read(url, maxBytes: Self.maxTextBytes) else {
            throw WorkspaceOpenError.unreadableProject
        }
        guard let text = String(data: data, encoding: .utf8) else {
            throw WorkspaceOpenError.invalidUTF8
        }
        return text
    }

    /// Reads UTF-8 text from `url` while preserving any leading UTF-8 BOM
    /// (macOS 26 `String(data:encoding:.utf8)` strips U+FEFF, whereas
    /// `RemoteSync.push` hashes the raw on-disk bytes).
    private nonisolated static func readExactUTF8BytesPreservingBOM(_ url: URL) throws -> String {
        guard let data = try? RegularFile.read(url, maxBytes: Self.maxTextBytes) else {
            throw WorkspaceOpenError.unreadableProject
        }
        guard let text = String(data: data, encoding: .utf8) else {
            throw WorkspaceOpenError.invalidUTF8
        }
        if data.starts(with: [0xEF, 0xBB, 0xBF]), !text.utf8.starts(with: [0xEF, 0xBB, 0xBF]) {
            return "\u{FEFF}" + text
        }
        return text
    }

    static func documentID(for path: String) -> String {
        var hash: UInt64 = 14_695_981_039_346_656_037
        for byte in path.utf8 {
            hash ^= UInt64(byte)
            hash &*= 1_099_511_628_211
        }
        return "document-" + String(hash, radix: 16)
    }

    /// Monotonic uptime in milliseconds — the scheduler's caller-owned
    /// clock. Not wall time: a clock adjustment must never move a deadline
    /// backwards into a UInt64 underflow or fire the debounce early.
    nonisolated static func nowMs() -> UInt64 {
        UInt64(ProcessInfo.processInfo.systemUptime * 1_000)
    }
}

extension Notification.Name {
    // syncTeXHighlightRequested lives in Preview.swift next
    // to its observer.
    static let syncTeXInverseRequested = Notification.Name("pitex.syncTeXInverse")
}

private final class RootListingFailure: @unchecked Sendable {
    let rootPath: String
    var failed = false

    init(_ root: URL) {
        rootPath = root.standardizedFileURL.path
    }

    func note(_ url: URL) -> Bool {
        if url.standardizedFileURL.path == rootPath {
            failed = true
            return false
        }
        return true
    }
}

private enum WorkspaceOpenError: LocalizedError {
    case noTexSources
    case folderTooLarge
    case unreadableProject
    case invalidUTF8
    case outsideProject
    case changedWhileOpening
    case saveInterrupted(String)

    var errorDescription: String? {
        switch self {
        case .noTexSources: "The selected project contains no .tex source files."
        case .folderTooLarge: "This folder is too large to open. Open a smaller folder."
        case .unreadableProject: "The selected project could not be enumerated."
        case .invalidUTF8: "The selected source is not valid UTF-8."
        case .outsideProject: "The selected source is outside the project root."
        case .changedWhileOpening: "The source changed while it was opening. Open it again to avoid losing changes."
        case let .saveInterrupted(path): "The atomic save did not complete: \(path)"
        }
    }
}

struct AppCommands: Commands {
    /// Menu commands act on the key window's workspace; with no window
    /// focused they fall back to an empty model, so only Open stays live.
    /// Resolve the workspace from the native key window — including
    /// detached previews — FIRST: the focused scene can lag focus changes.
    @FocusedObject private var focusedWorkspace: WorkspaceModel?
    private var workspace: WorkspaceModel {
        let key = NSApp.keyWindow
        return WorkspaceWindows.workspace(for: key?.sheetParent ?? key)
            ?? focusedWorkspace
            ?? WorkspaceWindows.unfocused
    }

    var body: some Commands {
        // Observe the resolved model so project, phase, and preview
        // changes update command availability.
        WorkspaceCommandContent(target: workspace)
    }
}

/// The command body proper, observing the wrapper's resolved workspace.
/// Item actions still resolve the key window's workspace at fire time —
/// a stale focus snapshot must never aim ⌘W at the wrong project.
private struct WorkspaceCommandContent: Commands {
    @ObservedObject var target: WorkspaceModel
    @ObservedObject var settings = SettingsStore.shared
    @AppStorage(LanguageTool.enabledKey) private var languageToolEnabled = false
    private var workspace: WorkspaceModel {
        let key = NSApp.keyWindow
        return WorkspaceWindows.workspace(for: key?.sheetParent ?? key) ?? target
    }
    private func shortcut(_ id: String) -> KeyShortcut? { settings.keymap.shortcut(for: id) }

    var body: some Commands {
        CommandGroup(replacing: .newItem) {
            // ⌘N lives only in this File-menu copy — the toolbar's shared
            // submenu takes no shortcut so the key equivalent registers
            // once. `workspace` resolves the key window's model when the
            // item fires, not when this body is built.
            NewDocumentMenu(latexShortcut: shortcut("newdoc")?.swiftUI,
                            creationEnabled: workspace.hasProject,
                            onTemplate: { template in Task { await workspace.createDocument(from: template) } }) { format in
                Task { await workspace.createDocument(format) }
            }
            Menu("command.new_project_from_template") {
                ForEach(ProjectTemplate.allCases, id: \.self) { template in
                    Button(LocalizedStringKey(template.titleKey)) { workspace.presentNewProject(from: template) }
                }
            }
            Button("command.open") { workspace.presentOpenPanel() }
                .keyboardShortcut(shortcut("open"))
                .accessibilityIdentifier("pitex.command.open")
            if !workspace.recentDocuments.isEmpty {
                Menu("command.open_recent") {
                    ForEach(workspace.recentDocuments, id: \.self) { url in
                        Button(WorkspaceModel.recentTitle(for: url)) { WorkspaceWindows.route(url, from: workspace) }
                    }
                    Divider()
                    Button("command.clear_recents") { workspace.clearRecents() }
                }
            }
            Button("command.open_via_ssh") { workspace.presentOpenViaSSH() }
                .accessibilityIdentifier("pitex.command.openViaSSH")
            Button("command.quick_open") { workspace.navigationPrompt = .quickOpen }
                .keyboardShortcut(shortcut("quickopen"))
                .disabled(!workspace.hasProject)
            Divider()
            Button("command.pin_build_target") { workspace.togglePinnedBuildTarget() }
                .keyboardShortcut(shortcut("pintarget"))
                .disabled(workspace.activeDocumentURL == nil)
            Divider()
            // Closes the active tab, else the project; an empty window
            // closes itself. While the detached preview is key it reattaches only.
            Button("command.close") { workspace.performCloseCommand() }
                .keyboardShortcut(shortcut("close"))
                .disabled(workspace.window == nil && workspace.detachedPreviewWindow == nil)
            Button("command.close_project") { workspace.performCloseProjectCommand() }
                .keyboardShortcut(shortcut("closeproject"))
                .disabled(!workspace.hasProject)
            Button("command.clear_session") { Task { await workspace.close() } }
                .disabled(!workspace.hasProject)
            Divider()
            Button("command.next_tab") { workspace.activateAdjacentDocument(offset: 1) }
                .keyboardShortcut(shortcut("nexttab"))
                .disabled(workspace.openDocuments.count < 2)
            Button("command.previous_tab") { workspace.activateAdjacentDocument(offset: -1) }
                .keyboardShortcut(shortcut("previoustab"))
                .disabled(workspace.openDocuments.count < 2)
            Button("command.reopen_closed_tab") { workspace.reopenClosedDocument() }
                .keyboardShortcut(shortcut("reopentab"))
                .disabled(!workspace.canReopenClosedDocument)
        }
        CommandGroup(replacing: .saveItem) {
            Button("editor.save") { Task { await workspace.save() } }
                .keyboardShortcut(shortcut("save"))
                .disabled(!workspace.canSave)
            Button("command.save_as") { Task { await workspace.saveAs() } }
                .keyboardShortcut(shortcut("saveas"))
                .disabled(workspace.documentSaveState == nil)
            Button("command.save_all") { Task { await workspace.saveAll() } }
                .keyboardShortcut(shortcut("saveall"))
                .disabled(!workspace.hasProject)
            Divider()
            Button("command.export_submission_bundle") { workspace.exportSubmissionBundle() }
                .disabled(!workspace.hasProject || workspace.buildSourceURL() == nil)
        }
        CommandGroup(after: .textEditing) {
            Divider()
            Button("command.toggle_comment") { workspace.toggleLineComment() }
                .keyboardShortcut(shortcut("comment"))
                .disabled(!workspace.canEditActiveDocument)
            Button("command.toggle_fold") { workspace.toggleFoldAtCaret() }
                .keyboardShortcut("[", modifiers: [.command, .option])
                .disabled(workspace.documentSaveState == nil)
            Button("command.add_next_occurrence") {
                NotificationCenter.default.post(name: .pitexAddNextOccurrence, object: nil)
            }
            .keyboardShortcut(shortcut("addnextoccurrence"))
            .disabled(workspace.documentSaveState == nil)
            Button("command.select_all_occurrences") {
                NotificationCenter.default.post(name: .pitexSelectAllOccurrences, object: nil)
            }
            .keyboardShortcut(shortcut("selectalloccurrences"))
            .disabled(workspace.documentSaveState == nil)
            Button("command.format_document") { workspace.formatActiveDocument() }
                .keyboardShortcut("f", modifiers: [.shift, .option])
                .disabled(!workspace.canFormatActiveDocument)
            Button("command.check_grammar") { workspace.checkGrammar() }
                .disabled(workspace.documentSaveState == nil || !languageToolEnabled)
            Divider()
            Button("command.go_to_line") { workspace.navigationPrompt = .goToLine }
                .keyboardShortcut("l")
                .disabled(workspace.environment == nil)
            Button("command.go_to_symbol") { workspace.navigationPrompt = .goToSymbol }
                .keyboardShortcut(shortcut("gotosymbol"))
                .disabled(!workspace.hasProject)
            Button("command.go_to_definition") {
                workspace.routeEditorKey(NSF12FunctionKey) { Task { await workspace.goToDefinition() } }
            }
                .keyboardShortcut(KeyEquivalent(Character(UnicodeScalar(NSF12FunctionKey)!)), modifiers: [])
                .disabled(workspace.environment == nil)
            Button("command.rename_label") { workspace.routeEditorKey(NSF2FunctionKey) { workspace.beginRenameLabel() } }
                .keyboardShortcut(KeyEquivalent(Character(UnicodeScalar(NSF2FunctionKey)!)), modifiers: [])
                .disabled(workspace.environment == nil)
            Divider()
            Button("command.zotero_cite") { workspace.insertCitationFromZotero() }
                .disabled(!workspace.hasProject)
            Button("command.add_reference") { workspace.presentAddReference() }
                .disabled(!workspace.hasProject)
            Divider()
            Button("command.send_selection_ai") { workspace.sendSelectionToAssistant() }
                .keyboardShortcut(shortcut("sendsel"))
                .disabled(workspace.environment == nil || workspace.agent == nil)
        }
        CommandMenu("command.format_menu") {
            ForEach(SurroundCommand.format, id: \.title) { command in
                Button(LocalizedStringKey(command.title)) {
                    workspace.surroundSelection(prefix: command.prefix, suffix: command.suffix)
                }
                .keyboardShortcut(command.key.map { KeyboardShortcut(KeyEquivalent($0), modifiers: [.command, .shift]) })
                .disabled(!workspace.canEditActiveDocument)
            }
            Divider()
            Button("command.format_environment") { workspace.wrapInEnvironment() }
                .disabled(!workspace.canEditActiveDocument)
        }
        CommandMenu("command.insert_menu") {
            Button("command.insert_table") { workspace.insertTable() }
                .disabled(workspace.documentSaveState == nil)
            Button("command.insert_figure") { workspace.insertFigure() }
                .disabled(workspace.documentSaveState == nil)
        }
        CommandMenu("command.build_menu") {
            Button("command.build") { Task { await workspace.startBuild() } }
                .keyboardShortcut(shortcut("build"))
                .disabled(!workspace.canBuild || workspace.isBuilding)
            Button("command.cancel_build") { Task { await workspace.cancelBuild() } }
                .keyboardShortcut(shortcut("cancelbuild"))
                .disabled(!workspace.isBuilding)
            Button("command.clean") { workspace.cleanBuildArtifacts() }
                .disabled(!workspace.hasProject || workspace.capabilityLease?.access != .readWrite)
            Divider()
            Button("command.run_custom") { Task { await workspace.runCustomCommand() } }
                .keyboardShortcut(shortcut("runcustom"))
                .disabled(!workspace.hasProject)
            Divider()
            Button("command.sync_forward") { Task { await workspace.syncForward() } }
                .keyboardShortcut(shortcut("syncforward"))
                .disabled(workspace.syncTeXBinding == nil)
            Divider()
            Button("command.check_chktex") { workspace.lintActiveDocument() }
                .disabled(workspace.documentSaveState == nil)
            Button("command.next_issue") { Task { await workspace.goToIssue(forward: true) } }
                .keyboardShortcut(shortcut("nextissue"))
                .disabled(!workspace.allIssues.contains(where: \.isClickable))
            Button("command.previous_issue") { Task { await workspace.goToIssue(forward: false) } }
                .keyboardShortcut(shortcut("previousissue"))
                .disabled(!workspace.allIssues.contains(where: \.isClickable))
            Divider()
            // Compiles only the equation at the caret/pointer, with the
            // project's engine — the fast preview never runs TeX.
            Button("command.exact_equation_preview") { workspace.equationPreview?.requestExact() }
                .keyboardShortcut(shortcut("exactequation"))
                .disabled(workspace.equationPreview == nil)
        }
        CommandMenu("command.view") {
            Button("command.toggle_inspector") { workspace.toggleInspectorPane() }
                .keyboardShortcut(shortcut("inspector"))
                .disabled(!workspace.hasProject || workspace.gitDiff != nil)
            Button("command.toggle_bottom") { workspace.bottomPanelVisible.toggle() }
                .keyboardShortcut(shortcut("bottompanel"))
                .disabled(!workspace.hasProject)
            Button("command.toggle_sidebar") { workspace.sidebarVisible.toggle() }
                .keyboardShortcut(shortcut("sidebar"))
                .disabled(!workspace.hasProject)
            Button("command.find_in_project") { workspace.showProjectSearch() }
                .keyboardShortcut(shortcut("projectfind"))
                .disabled(!workspace.hasProject)
            Divider()
            Button("command.focus_next_pane") { workspace.focusPane(forward: true) }
                .keyboardShortcut(KeyEquivalent(Character(UnicodeScalar(NSF6FunctionKey)!)), modifiers: [])
                .disabled(!workspace.hasProject)
            Button("command.focus_previous_pane") { workspace.focusPane(forward: false) }
                .keyboardShortcut(KeyEquivalent(Character(UnicodeScalar(NSF6FunctionKey)!)), modifiers: [.shift])
                .disabled(!workspace.hasProject)
            Divider()
            Button("command.fold_all") { workspace.setAllFolded(true) }
                .keyboardShortcut(shortcut("foldall"))
                .disabled(workspace.environment == nil)
            Button("command.unfold_all") { workspace.setAllFolded(false) }
                .keyboardShortcut(shortcut("unfoldall"))
                .disabled(workspace.environment == nil)
            Button("command.split_editor") { Task { await workspace.toggleSplitEditor() } }
                .keyboardShortcut(shortcut("spliteditor"))
                .disabled(workspace.activeDocumentURL == nil)
        }
        CommandGroup(replacing: .appSettings) {
            Button("command.settings") { WorkspaceWindows.presentSettings(from: workspace) }
                .keyboardShortcut(shortcut("settings"))
        }
    }
}

final class PitexAppDelegate: NSObject, NSApplicationDelegate {
    @MainActor static var terminationIsInFlight = false
    @MainActor private var terminationInFlight = false
    /// LaunchServices caches the Dock/Finder icon keyed by the app bundle's
    /// modification date — a drag-copied update preserves it, so a new icon
    /// can stay invisible. Bump the bundle's mtime once per app version.
    /// Let macOS render the bundle icon so its Dock appearance stays consistent.
    private func refreshBundleIconCache() {
        let defaults = UserDefaults.standard
        let version = Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String ?? ""
        guard defaults.string(forKey: "iconRefreshVersion") != version else { return }
        let now = Date()
        for url in [Bundle.main.bundleURL, Bundle.main.bundleURL.appendingPathComponent("Contents")] {
            try? FileManager.default.setAttributes([.modificationDate: now], ofItemAtPath: url.path)
        }
        defaults.set(version, forKey: "iconRefreshVersion")
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        refreshBundleIconCache()
        MainActor.assumeIsolated { BufferRecovery.start() }
        // The Pitex Agent installs itself into the app's own support folder
        // on first launch (and refreshes its bundled skills on every launch)
        // — no install button required.
        Task {
            await PiRuntimeInstaller.ensureInstalled()
            await MainActor.run { WorkspaceWindows.live.forEach { $0.agent?.resumeIfWanted() } }
        }
        // Auto-update: sweep abandoned staging leftovers, then check+install on
        // launch when the preference allows it.
        Task { @MainActor in
            UpdateChecker.shared.sweepAbandonedStages()
            if SettingsStore.shared.autoInstallUpdates {
                await UpdateChecker.shared.autoUpdate()
            }
        }
    }

    /// Finder / Open With / `open -a`: each URL goes to the window whose
    /// project contains it, else an empty window, else a new window.
    /// Warm opens are claimed by an open scene and arrive through the
    /// root view's `onOpenURL`; this delegate remains the fallback for
    /// opens delivered before a scene exists (app launch).
    func application(_ application: NSApplication, open urls: [URL]) {
        // Activation is cooperative — request it inside the incoming
        // open-event handler, against the delivered user request.
        NSApp.activate()
        Task { @MainActor in
            urls.forEach { WorkspaceWindows.route($0) }
        }
    }

    func applicationShouldOpenUntitledFile(_ sender: NSApplication) -> Bool { false }

    /// Starting last-window termination while the save alert is modal leaves Cancel inside terminateLater.
    @MainActor
    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool {
        !terminationInFlight && !WorkspaceWindows.live.contains { $0.isPromptingSave }
    }

    /// Quit asks before dropping unsaved local text, and waits for a save that is already queued.
    @MainActor
    func applicationShouldTerminate(_ sender: NSApplication) -> NSApplication.TerminateReply {
        guard !terminationInFlight else { return .terminateLater }
        terminationInFlight = true
        Self.terminationIsInFlight = true
        Task { @MainActor in
            defer {
                self.terminationInFlight = false
                Self.terminationIsInFlight = false
            }
            var prepared: [WorkspaceModel] = []
            for workspace in WorkspaceWindows.live {
                if await workspace.prepareForTermination(keepFrozen: true) == false {
                    prepared.forEach { $0.cancelTerminationPreparation() }
                    // The update's relaunch belonged to this quit.
                    UpdateRelaunch.requested = false
                    NSApp.reply(toApplicationShouldTerminate: false)
                    return
                }
                prepared.append(workspace)
            }
            // Every window's buffers were saved or discarded.
            await BufferRecovery.close()
            NSApp.reply(toApplicationShouldTerminate: true)
        }
        return .terminateLater
    }

    func applicationWillTerminate(_ notification: Notification) {
        // Preview helpers die with their process groups now — a Task may
        // never run once termination proceeds.
        MainActor.assumeIsolated {
            for workspace in WorkspaceWindows.live {
                workspace.terminateEmbeddedPreviewNow()
                workspace.agent?.shutdown()
            }
            UpdateChecker.shared.cleanupForQuit()
            UpdateRelaunch.startIfRequested()
        }
    }
}

/// Crash recovery for unsaved buffers (`RecoveryStore`): a copy of every
/// window's unsaved buffers, and the offer to restore what a process that
/// ended without a clean exit left behind.
@MainActor
enum BufferRecovery {
    private static var store: RecoveryStore?
    private static var timer: Timer?
    /// Found at launch; offered in the first empty window.
    private static var orphans: RecoveryOrphans?
    /// The newest record; each one runs after the previous finishes, so an
    /// older buffer list never lands after a newer one.
    private static var lastRecord: Task<Bool, Never>?

    /// Machine-local app support, never next to the user's files (a
    /// mirror's sync would upload them).
    static var base: URL {
        (FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask).first
            ?? FileManager.default.homeDirectoryForCurrentUser.appendingPathComponent("Library/Application Support"))
            .appendingPathComponent(AppIdentity.current.appFolderName)
            .appendingPathComponent("Recovery")
    }

    private static var started = false

    /// Idempotent: the first window can appear before the app delegate's
    /// launch callback.
    static func start() {
        guard !started else { return }
        started = true
        do {
            store = try RecoveryStore(base: base)
        } catch {
            NSLog("Pitex: no crash recovery (\(base.path)): \(error)")
        }
        let found = RecoveryOrphans(base: base, own: store?.directory)
        if !found.buffers.isEmpty { orphans = found }
        timer = Timer.scheduledTimer(withTimeInterval: 5, repeats: true) { _ in
            MainActor.assumeIsolated { record() }
        }
    }

    /// Makes the copies match every window's unsaved buffers now.
    static func record() {
        Task { await recordNow() }
    }

    /// False when there is no store or a copy could not be written.
    @discardableResult
    static func recordNow() async -> Bool {
        let previous = lastRecord
        let task = Task { @MainActor () -> Bool in
            _ = await previous?.value
            guard store != nil else { return false }
            var buffers: [RecoveredBuffer] = []
            for workspace in WorkspaceWindows.live {
                buffers += await workspace.unsavedBuffers()
            }
            do {
                try await store?.record(buffers)
                return store != nil
            } catch {
                NSLog("Pitex: could not keep a recovery copy: \(error)")
                return false
            }
        }
        lastRecord = task
        return await task.value
    }

    /// Every buffer was saved or discarded: nothing is left to recover.
    /// Waits for a record already running, so none lands after the folder goes.
    static func close() async {
        timer?.invalidate()
        timer = nil
        let closing = store
        store = nil
        await closing?.close()
    }

    /// Asks whether to restore each crashed project's unsaved buffers
    /// into `workspace`, an empty window, advancing past any root that
    /// cannot be opened while keeping its copies on disk (R6M-37).
    static func offer(in workspace: WorkspaceModel) {
        start()
        guard let found = orphans, !found.buffersByRoot.isEmpty else { return }
        orphans = nil
        let groups = found.buffersByRoot
        // Out of the appearing view's update.
        Task { @MainActor in
            for group in groups {
                let root = group.root
                let buffers = group.buffers
                let alert = NSAlert()
                alert.messageText = String(localized: "recovery.title")
                alert.informativeText = String(format: String(localized: "recovery.detail"),
                                               root, buffers.map(\.path).joined(separator: "\n"))
                alert.addButton(withTitle: String(localized: "recovery.restore"))
                alert.addButton(withTitle: String(localized: "recovery.discard"))
                alert.addButton(withTitle: String(localized: "recovery.later"))
                switch alert.runModal() {
                case .alertFirstButtonReturn:
                    // This root and the rest wait for the next empty window.
                    guard workspace.acceptsNewProject else { return keepForNextWindow(found) }
                    let restored = await workspace.restore(buffers)
                    found.removeRoot(root)
                    // This process's own copies first, then the crashed ones can go.
                    if !restored.isEmpty, await recordNow() {
                        for buffer in restored { try? buffer.discard() }
                    }
                    await workspace.saveUnplacedDrafts()
                    // Root could not be opened: keep its copies on disk and offer the next root.
                    if workspace.acceptsNewProject { continue }
                    return keepForNextWindow(found)
                case .alertSecondButtonReturn:
                    for buffer in buffers { try? buffer.discard() }
                default:
                    break
                }
                found.removeRoot(root)
            }
        }
    }

    /// Projects not handled yet are offered again in the next empty window.
    private static func keepForNextWindow(_ found: RecoveryOrphans) {
        if !found.buffers.isEmpty { orphans = found }
    }
}

@main
struct PitexApp: App {
    @NSApplicationDelegateAdaptor(PitexAppDelegate.self) private var appDelegate

    var body: some Scene {
        // One WorkspaceModel per window, so each window owns its own
        // adapter.textView (an NSTextView can only live in one scroll view).
        // Opens route through WorkspaceWindows: a file outside every open
        // project gets a new window, like VS Code.
        WindowGroup("\(AppIdentity.current.appName)", id: "workspace", for: WindowOpenRequest.self) { $request in
            WorkspaceWindow(initialURL: request?.url)
        }
        // Value-based WindowGroups otherwise persist their open request
        // URL and reopen it on the next launch, independently of recents.
        .restorationBehavior(.disabled)
        // Opens route through WorkspaceWindows: an open scene claims the
        // event via the view-level handlesExternalEvents below, and on a
        // cold open SwiftUI may create a scene for the delivered file.
        .commands { AppCommands() }
    }
}

/// A new window's initial file. The id keeps SwiftUI from reusing an older
/// window that was opened with the same URL but now shows something else.
struct WindowOpenRequest: Codable, Hashable {
    var id = UUID()
    var url: URL
}

private struct WorkspaceWindow: View {
    let initialURL: URL?
    @StateObject private var workspace = WorkspaceModel()
    @Environment(\.openWindow) private var openWindow

    var body: some View {
        WorkspaceView(workspace: workspace)
            .disabled(workspace.isClosing)
            .frame(minWidth: 980, minHeight: 620)
            .background(WindowReader { workspace.window = $0 })
            .focusedSceneObject(workspace)
            // A Finder / Open With / `open -a` event while the app runs is
            // claimed by an already-open scene ("*" always matches), then
            // delivered here as a URL and routed like an in-app open.
            .handlesExternalEvents(preferring: ["*"], allowing: ["*"])
            .onOpenURL { url in
                // Requested inside the incoming open-event handler — the
                // event can arrive while the app is inactive.
                NSApp.activate()
                Task { @MainActor in WorkspaceWindows.route(url, from: workspace) }
            }
            .sheet(isPresented: $workspace.showingSettings) {
                SettingsView(store: workspace.settings, workspace: workspace)
            }
            .sheet(isPresented: $workspace.showingOpenViaSSH) {
                OpenViaSSHSheet(workspace: workspace, store: workspace.settings)
            }
            .sheet(item: $workspace.navigationPrompt) { prompt in
                NavigationSheet(workspace: workspace, prompt: prompt)
            }
            .sheet(isPresented: $workspace.showingAddReference) {
                AddReferenceSheet(workspace: workspace)
            }
            // Coming back to a remote project's window picks up edits made
            // on the device meanwhile.
            .onReceive(NotificationCenter.default.publisher(for: NSWindow.didBecomeKeyNotification)) { note in
                if let window = workspace.window, (note.object as? NSWindow) === window {
                    workspace.pullRemoteIfStale()
                    workspace.reconcileLocalSessionsOnActivate()
                }
            }
            .onAppear {
                WorkspaceWindows.register(workspace, openWindow: openWindow)
                // A window created for a routed open must come forward
                // even if the app was backgrounded when the event arrived.
                if initialURL != nil { workspace.present() }
                if let url = initialURL ?? WorkspaceWindows.takePending() {
                    workspace.claimAndOpen(url)
                } else {
                    BufferRecovery.offer(in: workspace)
                }
                // Opens that arrived together before any window existed each
                // get their own window now that one can be created.
                WorkspaceWindows.routePending()
            }
            .onDisappear { Task { await workspace.close() } }
    }
}

/// Every open window's workspace, and the VS Code-style open routing.
@MainActor
enum WorkspaceWindows {
    private struct Entry { weak var workspace: WorkspaceModel? }
    private static var entries: [Entry] = []
    private static var openWindow: OpenWindowAction?
    /// Finder opens that arrived before the first window appeared.
    private static var pending: [URL] = []
    /// Menu target while no window is focused — never shown.
    static let unfocused = WorkspaceModel()

    static var live: [WorkspaceModel] { entries.compactMap { $0.workspace } }

    /// The workspace that owns `window` — its own hosting window or the
    /// detached preview window. Lets menu commands reach the right model
    /// while a non-scene window (the detached preview) is key.
    static func workspace(for window: NSWindow?) -> WorkspaceModel? {
        guard let window else { return nil }
        return live.first { $0.window === window || $0.detachedPreviewWindow === window }
    }

    /// App-menu Settings…/⌘,. The sheet lives on a scene window. A
    /// workspace already showing its sheet is reused and fronted — one
    /// Settings UI app-wide, and in-progress field edits are kept.
    /// Otherwise the requested window is the owner; a resolution that
    /// landed on the windowless `unfocused` model (no key window, e.g.
    /// everything minimized) borrows the first live workspace. The owner
    /// is unhidden/deminiaturized/fronted so the sheet is on screen.
    static func presentSettings(from workspace: WorkspaceModel) {
        let owner = live.first(where: { $0.showingSettings && $0.window != nil })
            ?? (workspace.window != nil ? workspace : (live.first ?? workspace))
        owner.present()
        owner.showingSettings = true
    }

    static func register(_ workspace: WorkspaceModel, openWindow: OpenWindowAction?) {
        entries.removeAll { $0.workspace == nil || $0.workspace === workspace }
        entries.append(Entry(workspace: workspace))
        if let openWindow { self.openWindow = openWindow }
    }

    static func takePending() -> URL? {
        pending.isEmpty ? nil : pending.removeFirst()
    }

    /// Routes every open still waiting for a window.
    static func routePending() {
        guard openWindow != nil else { return }
        let waiting = pending
        pending.removeAll()
        waiting.forEach { route($0) }
    }

    /// The window whose project contains `url` shows it; otherwise the
    /// requesting window if it is empty, then any empty window, then a new
    /// window.
    static func route(_ url: URL, from origin: WorkspaceModel? = nil, asNewProject: Bool = false) {
        guard case let .file(fileURL) = IncomingURLRoute.classify(url) else { return }
        let url = fileURL.standardizedFileURL
        let windows = live
        // The requesting window first; `unfocused` is not a window.
        let candidates = (origin.map { [$0] } ?? []) + windows
        if !asNewProject, let owner = windows.first(where: { $0.owns(url) }) {
            owner.reveal(url)
        } else if let empty = candidates.first(where: { candidate in
            candidate.acceptsNewProject && windows.contains { $0 === candidate }
        }) {
            // The event can arrive while the app is inactive — present()
            // activates it and fronts the window.
            empty.present()
            empty.claimAndOpen(url)
        } else if let openWindow {
            NSApp.activate()
            openWindow(value: WindowOpenRequest(url: url))
        } else {
            pending.append(url)
        }
    }
}

/// The detached preview is an auxiliary window: it accepts key focus
/// while an editor window remains main.
private final class DetachedPreviewWindow: NSWindow {
    override var canBecomeMain: Bool { false }
}

/// Reports the detached preview window's close to its workspace — a
/// plain NSWindow has no scene machinery to route it through.
private final class DetachedPreviewWindowDelegate: NSObject, NSWindowDelegate {
    weak var workspace: WorkspaceModel?
    init(workspace: WorkspaceModel) { self.workspace = workspace }
    func windowWillClose(_ notification: Notification) {
        guard let window = notification.object as? NSWindow else { return }
        workspace?.detachedPreviewDidClose(window)
    }
}

/// Hands the hosting NSWindow to SwiftUI content once it is attached.
private struct WindowReader: NSViewRepresentable {
    let onWindow: (NSWindow) -> Void

    func makeNSView(context: Context) -> NSView { WindowReaderView(onWindow: onWindow) }
    func updateNSView(_ nsView: NSView, context: Context) {}

    private final class WindowReaderView: NSView {
        let onWindow: (NSWindow) -> Void
        init(onWindow: @escaping (NSWindow) -> Void) {
            self.onWindow = onWindow
            super.init(frame: .zero)
        }
        required init?(coder: NSCoder) { nil }
        override func viewDidMoveToWindow() {
            super.viewDidMoveToWindow()
            if let window { onWindow(window) }
        }
    }
}

/// Insert → Table… fields, read after the alert closes.
@MainActor
private final class InsertTableForm: ObservableObject {
    @Published var rows = 3
    @Published var columns = 3
    @Published var alignment: Character = "c"
    @Published var booktabs = true
    @Published var caption = ""
    @Published var label = ""
}

private struct InsertTableView: View {
    @ObservedObject var form: InsertTableForm
    let booktabsLoaded: Bool

    var body: some View {
        Form {
            Stepper(value: $form.rows, in: 1...100) { LabeledContent("insert.rows", value: "\(form.rows)") }
            Stepper(value: $form.columns, in: 1...26) { LabeledContent("insert.columns", value: "\(form.columns)") }
            Picker("insert.alignment", selection: $form.alignment) {
                Text("insert.align_left").tag(Character("l"))
                Text("insert.align_center").tag(Character("c"))
                Text("insert.align_right").tag(Character("r"))
            }
            Toggle("insert.booktabs", isOn: $form.booktabs)
            Text("insert.booktabs_hint")
                .font(.caption)
                .foregroundStyle(.secondary)
                .opacity(form.booktabs && !booktabsLoaded ? 1 : 0)
            TextField("insert.caption", text: $form.caption)
            TextField("insert.label", text: $form.label)
        }
        .frame(width: 340)
    }
}

/// Insert → Figure… fields, read after the alert closes.
@MainActor
private final class InsertFigureForm: ObservableObject {
    @Published var path = ""
    @Published var width = 0.8
    @Published var caption = ""
    @Published var label = ""
    @Published var placement = "htbp"
}

private struct InsertFigureView: View {
    @ObservedObject var form: InsertFigureForm
    let choose: () -> Void

    var body: some View {
        Form {
            LabeledContent("insert.image") {
                HStack {
                    Text(form.path.isEmpty ? "—" : form.path).lineLimit(1).truncationMode(.middle)
                    Button("insert.choose", action: choose)
                }
            }
            LabeledContent("insert.width") {
                HStack {
                    Slider(value: $form.width, in: 0.1...1, step: 0.05)
                    Text(String(format: "%.2f", form.width)).monospacedDigit()
                }
            }
            TextField("insert.caption", text: $form.caption)
            TextField("insert.label", text: $form.label)
            TextField("insert.placement", text: $form.placement)
        }
        .frame(width: 380)
    }
}
