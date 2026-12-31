//! Port of `WorkspaceModel` (`Mac/Sources/AppShell/PitexApp.swift`) and the
//! build methods of `BuildSupport.swift`. All mutation happens on the UI
//! thread (mirroring `@MainActor`); long-running work — builds, SyncTeX
//! queries — runs on background threads and reports back through
//! `WorkspaceMessage` on the channel installed with `set_event_sink`.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::sync::Arc;

use app_ports::FileCapabilityBroker;
#[cfg(unix)]
use linux_platform::LinuxFileCapabilityBroker as PlatformFileCapabilityBroker;
#[cfg(windows)]
use windows_platform::WindowsFileCapabilityBroker as PlatformFileCapabilityBroker;
use build_core::{
    BuildEvent, BuildID, BuildIssueRecord, BuildIssueSeverity, BuildLifecycle, BuildOrchestrator, BuildOutcome,
    BuildPipeline, BuildTarget, BuildToolStage, LoginShellCommandPlan, ShellAuthority,
    ShellAuthoritySource, StreamingBuildExecutor, WorkingDirectoryPolicy,
};
use build_core::writing_tools::WritingToolFailure;
use build_feature::live::{
    LiveCompileScheduler, LiveCompletion, LiveRequest, LiveRunKind, LiveRunToken,
};
use document_session_core::{
    utf16_to_byte, AtomicDocumentStore, DiskContentHash, DocumentConflict, DocumentMutation, DocumentSaveOutcome,
    DocumentSaveState, DocumentSession, DocumentSessionRegistry,
    DocumentSnapshot, DocumentText,
};
use git_core::{GitCommit, GitStatus};
use language_core::{
    BibTeXEntry, BibliographyImport, LanguageDiagnostic, LanguageFileSnapshot, LanguageIndex,
    ProjectLanguageIndex, ReferenceKind, ReferenceToken, ReferenceTokenKind, SourceLocation, TeXDialect,
};
use project_core::search::{CompiledSearch, InvalidPattern, PathFilter, ReplacementPreview, SearchMatch, SearchOptions};
use project_core::ProjectFile;
use tex_domain::NormalizedRelativePath;
use settings_feature::TeXEnginePreference;
use synctex_core::{PDFPoint, SyncTeXQueryCandidate};
use tex_domain::StableDocumentID;

use crate::settings::SettingsStore;
use crate::synctex::{SyncTeXBinding, SyncTeXRunner};

/// `WorkspaceBuildExecutor` (RemoteSupport.swift) — routes each build to
/// this computer or, while a remote project is open, to the device. The
/// model and its `BuildOrchestrator` hold clones sharing one state, so the
/// session can swap executors without touching the orchestrator.
#[derive(Clone)]
pub struct WorkspaceBuildExecutor {
    shared: Arc<WorkspaceExecutorShared>,
}

struct WorkspaceExecutorShared {
    local: StreamingBuildExecutor,
    remote: std::sync::Mutex<Option<Arc<remote_core::RemoteBuildExecutor>>>,
}

impl WorkspaceBuildExecutor {
    pub fn new() -> Self {
        Self {
            shared: Arc::new(WorkspaceExecutorShared {
                local: StreamingBuildExecutor::default(),
                remote: std::sync::Mutex::new(None),
            }),
        }
    }

    /// `use(_:)` — installs the remote executor for the open session.
    pub fn use_remote(&self, remote: Option<Arc<remote_core::RemoteBuildExecutor>>) {
        *self
            .shared
            .remote
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = remote;
    }

    fn remote(&self) -> Option<Arc<remote_core::RemoteBuildExecutor>> {
        self.shared
            .remote
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

impl Default for WorkspaceBuildExecutor {
    fn default() -> Self {
        Self::new()
    }
}

impl build_core::BuildProcessExecuting for WorkspaceBuildExecutor {
    fn execute(
        &self,
        request: &build_core::BuildProcessRequest,
        output: &mut (dyn FnMut(build_core::BuildProcessOutput) + Send),
    ) -> Result<build_core::BuildProcessResult, build_core::BuildProcessExecutorError> {
        if let Some(remote) = self.remote() {
            return remote.execute(request, output);
        }
        self.shared.local.execute(request, output)
    }

    fn cancel(&self, build_id: &build_core::BuildID) {
        if let Some(remote) = self.remote() {
            remote.cancel(build_id);
        }
        self.shared.local.cancel(build_id);
    }
}

// ─── State enums (verbatim port) ────────────────────────────────────────────

#[derive(Debug, Clone)]
pub enum WorkspacePhase {
    NoProject,
    Loading(PathBuf),
    Ready,
    Failed(String),
}

#[derive(Debug, Clone)]
pub enum WorkspaceBuildState {
    Unavailable(String),
    Building,
    Succeeded { pdf: Arc<[u8]>, log: String, hash: u64 },
    Failed(String),
}

#[derive(Debug, Clone)]
pub enum WorkspaceSyncTeXState {
    Unavailable(String),
    Current,
    Stale(String),
    Ambiguous(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConsoleSection {
    Assistant,
    Git,
    Issues,
    Terminal,
    Log,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SidebarSection {
    Outline,
    Labels,
    BibTeX,
}

/// `NewDocumentFormat` — the File → New Document formats: the three text
/// types the editor activates directly. `untitled` names each new file
/// per extension; only LaTeX starts from a template.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NewDocumentFormat {
    Latex,
    Bibtex,
    Markdown,
}
impl NewDocumentFormat {
    pub const ALL: [Self; 3] = [Self::Latex, Self::Bibtex, Self::Markdown];
    pub fn extension(self) -> &'static str {
        match self {
            Self::Latex => "tex",
            Self::Bibtex => "bib",
            Self::Markdown => "md",
        }
    }
    /// `win.` action name for this format's menu item — `newdoc` keeps
    /// the Ctrl+N binding, so it stays the LaTeX case.
    pub fn action_name(self) -> &'static str {
        match self {
            Self::Latex => "newdoc",
            Self::Bibtex => "newbib",
            Self::Markdown => "newmd",
        }
    }
    /// Shared `.strings` key for the menu label.
    pub fn label_key(self) -> &'static str {
        match self {
            Self::Latex => "command.new_latex",
            Self::Bibtex => "command.new_bibtex",
            Self::Markdown => "command.new_markdown",
        }
    }
    /// Initial file contents — the .tex template is byte-identical to
    /// what `create_document` has always written.
    pub fn initial_text(self) -> &'static str {
        match self {
            Self::Latex => {
                "\\documentclass{article}\n\\begin{document}\n\n\\end{document}\n"
            }
            Self::Bibtex | Self::Markdown => "",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct DocumentOutlineItem {
    pub title: String,
    pub level: usize,
    /// Canonical path of the file the heading is in.
    pub file: PathBuf,
    /// 1-based.
    pub line: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct DocumentLabelItem {
    pub name: String,
    /// Canonical path of the file the `\label` is in.
    pub file: PathBuf,
    /// 1-based.
    pub line: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct BibliographyItem {
    pub entry: BibTeXEntry,
    /// Project-relative path for display.
    pub file: String,
    pub url: PathBuf,
    /// 1-based line of the entry's `@`.
    pub line: usize,
}

/// The suffixes kpathsea reads as written for the `tex` format.
const TEX_SUFFIXES: [&str; 9] = ["tex", "sty", "cls", "fd", "aux", "bbl", "def", "clo", "ldf"];

/// What Go to Definition hands to the system's default app: the Mac
/// app's `projectFileExtensions` and the other text files TeX inputs.
const OPENABLE_EXTENSIONS: [&str; 30] = [
    "tex", "bib", "md", "markdown", "sty", "cls", "bst", "tikz", "txt", "csv", "png", "jpg", "jpeg", "pdf", "eps",
    "svg", "gif", "tif", "tiff", "bmp", "webp", "ltx", "def", "cfg", "clo", "dtx", "pgf", "pdf_tex", "mps", "ps",
];

/// Where Go to Definition leads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Definition {
    /// A source position: 1-based line and char column.
    Source(PathBuf, usize, usize),
    /// A graphic, which opens in the system's default app.
    External(PathBuf),
    /// The key has no target.
    Missing(String),
}

/// What hovering a reference key shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReferencePreview {
    /// UTF-8 span of the key in the hovered text.
    pub range: std::ops::Range<usize>,
    /// Lines joined with `\n`; a graphic's caption.
    pub text: String,
    /// The graphic to show as a thumbnail.
    pub graphic: Option<PathBuf>,
}

/// Why Rename Label changed nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RenameError {
    Invalid,
    Exists(String),
    /// An open file other than the active one uses the label and has
    /// unsaved changes.
    Dirty(PathBuf),
    /// The project was opened read-only.
    ReadOnly,
}

/// The last project index with each source ID's file, the root's ID and
/// each label's non-empty context.
struct RetainedIndex {
    index: ProjectLanguageIndex,
    files: HashMap<String, PathBuf>,
    root: String,
    label_details: BTreeMap<String, String>,
}

impl RetainedIndex {
    /// The file a source ID names, indexed or not.
    fn file(&self, source_id: &str) -> PathBuf {
        self.files.get(source_id).cloned().unwrap_or_else(|| {
            // `index_source_id` roots Windows paths as `/C:/…`.
            PathBuf::from(source_id.strip_prefix('/').filter(|rest| rest.get(1..2) == Some(":")).unwrap_or(source_id))
        })
    }
}

/// `DocumentTodoItem` — one `% TODO:`/`% DONE:` comment collected from the
/// project's .tex files.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct DocumentTodoItem {
    /// Project-relative path (like `BibliographyItem.file`).
    pub file: String,
    pub url: PathBuf,
    /// 1-based line of the comment.
    pub line: usize,
    pub text: String,
    pub done: bool,
}

/// `TodoLineEdit` — what a todo-row mutation does to its comment line.
#[derive(Debug, Clone)]
pub enum TodoLineEdit {
    ToggleDone,
    Rename(String),
    Delete,
}

/// What a todo-row action did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TodoEditOutcome {
    /// Active document: apply this (UTF-16 range, replacement) through the
    /// editor buffer as one user action.
    Buffer(std::ops::Range<usize>, String),
    /// Written to disk.
    Saved,
    /// The row no longer matches its line: nothing was written.
    Stale,
    /// An open tab holds unsaved changes: nothing was written.
    Dirty,
    /// The file could not be read, or the save did not land.
    Failed,
    /// The project was opened read-only: nothing was written.
    ReadOnly,
}

impl From<DiskTransform> for TodoEditOutcome {
    fn from(outcome: DiskTransform) -> Self {
        match outcome {
            DiskTransform::Saved => Self::Saved,
            DiskTransform::Dirty => Self::Dirty,
            DiskTransform::Unchanged => Self::Stale,
            DiskTransform::Failed | DiskTransform::Outside => Self::Failed,
            DiskTransform::ReadOnly => Self::ReadOnly,
        }
    }
}

/// What `transform_file_on_disk` did with a non-active file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DiskTransform {
    Saved,
    /// An open session holds unsaved changes: never written.
    Dirty,
    /// The transform left the file as it was.
    Unchanged,
    /// The file could not be read, or the save did not land.
    Failed,
    /// The project was opened read-only: never written.
    ReadOnly,
    /// The path leads out of the project, through a link or a linked
    /// folder put in place since the file was listed: never written.
    Outside,
}

/// What a file's cached TODO rows were parsed from.
#[derive(PartialEq)]
enum TodoSource {
    /// An open tab's text; equal text gives equal rows.
    Live(DocumentText),
    /// The file on disk at this stamp (mtime, size, and on Unix inode/ctime).
    Disk(Option<FileStamp>),
}

/// One file's project-search hits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectSearchFile {
    pub url: PathBuf,
    /// The hits the list can show: across all files at most
    /// `PROJECT_SEARCH_ROW_CAP`.
    pub matches: Vec<SearchMatch>,
    /// Every hit in the file, shown or not.
    pub total: usize,
    /// The searched text, which Replace all must still find.
    pub text_hash: DiskContentHash,
    /// What Replace all does to each match, for the rows the list shows.
    /// Empty unless the search was given a replacement.
    pub replacements: Vec<ReplacementPreview>,
}

/// Result rows the Search page shows; Replace all still covers every hit.
pub const PROJECT_SEARCH_ROW_CAP: usize = 2000;

/// Outcome of a project-wide Replace all.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProjectReplace {
    /// UTF-16 ranges of the active document (ascending) and their
    /// replacements, applied through the editor as one undoable edit.
    pub active_edits: Vec<(std::ops::Range<usize>, String)>,
    pub files: usize,
    pub matches: usize,
    /// Open files with unsaved changes that are not the active editor.
    pub skipped: Vec<PathBuf>,
    /// Files that needed the change but could not be read or saved.
    pub failed: Vec<PathBuf>,
    /// Files whose text changed after the preview, left alone.
    pub changed: Vec<PathBuf>,
}

/// What a project-wide rewrite makes of one file's disk text.
pub enum Rewrite {
    /// The text is not the one the rewrite was planned from.
    Changed,
    Unchanged,
    /// The new text and how many places it changed.
    Write(String, usize),
}

/// Why Replace all wrote nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReplaceError {
    InvalidPattern(InvalidPattern),
    /// The project was opened read-only.
    ReadOnly,
}

/// What every project-wide write answers in a project opened read-only.
pub const READ_ONLY_PROJECT: &str = "This project was opened read-only.";

#[derive(Debug)]
pub enum WorkspaceOpenError {
    NoTexSources,
    /// The walk stopped before it found a source file.
    FolderTooLarge,
    UnreadableProject,
    /// The directory exists and this process cannot list it.
    AccessDenied(String),
    InvalidUtf8,
    /// Valid UTF-8 holding a NUL, which the editor cannot show.
    UnsupportedText,
    /// A file name a session cannot key exactly: not valid Unicode.
    UnsupportedFileName,
    OutsideProject,
    ChangedWhileOpening,
    SavePermissionDenied(String),
    SaveLocked(String),
    SaveInterrupted(String),
    /// Over `MAX_TEXT_BYTES`: nothing written, the draft kept.
    SaveTooLarge(String),
}
impl std::fmt::Display for WorkspaceOpenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoTexSources => {
                write!(f, "The selected project contains no .tex source files.")
            }
            Self::FolderTooLarge => {
                write!(f, "This folder is too large to open. Open a smaller folder.")
            }
            Self::UnreadableProject => {
                write!(f, "The selected project could not be enumerated.")
            }
            Self::AccessDenied(path) => write!(
                f,
                "Pitex cannot access {path}. Choose the folder again with Open."
            ),
            Self::InvalidUtf8 => write!(f, "The selected source is not valid UTF-8."),
            Self::UnsupportedText => write!(
                f,
                "The selected source contains NUL bytes, so Pitex cannot edit it as text."
            ),
            Self::UnsupportedFileName => write!(
                f,
                "The selected file name is not valid Unicode. Rename the file to open it in Pitex."
            ),
            Self::OutsideProject => {
                write!(f, "The selected source is outside the project root.")
            }
            Self::ChangedWhileOpening => write!(
                f,
                "The source changed while it was opening. Open it again to avoid losing changes."
            ),
            Self::SavePermissionDenied(path) => write!(
                f,
                "The source could not be saved because access was denied: {path}"
            ),
            Self::SaveLocked(path) => write!(
                f,
                "The source could not be saved because another program is using it: {path}"
            ),
            Self::SaveInterrupted(path) => {
                write!(f, "The atomic save did not complete: {path}")
            }
            Self::SaveTooLarge(path) => write!(
                f,
                "{path} was not saved: it would be larger than 32 MB, which Pitex cannot open again. Your text stays in the editor."
            ),
        }
    }
}
impl std::error::Error for WorkspaceOpenError {}

enum WorkspaceBuildError {
    NoActiveDocument,
    /// Kept for parity with `WorkspaceBuildError.buildAlreadyRunning` —
    /// `startBuild` now refuses re-entry silently like the Swift version.
    #[allow(dead_code)]
    BuildAlreadyRunning,
    CustomShellNotAcknowledged,
}
impl std::fmt::Display for WorkspaceBuildError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoActiveDocument => {
                write!(f, "No build target has been configured for this project.")
            }
            Self::BuildAlreadyRunning => write!(f, "A build is already running."),
            Self::CustomShellNotAcknowledged => write!(
                f,
                "Enable shell commands in Settings → Compile to run a custom build command."
            ),
        }
    }
}

/// Messages produced on background threads; the GTK layer drains them on the
/// main loop and calls the matching `apply_*` method.
pub enum WorkspaceMessage {
    /// An off-main save of the session at `path` finished.
    SaveFinished { path: NormalizedRelativePath, result: SaveResult },
    PdfLoaded { hash: u64, info: Option<crate::pdf::PdfInfo> },
    PdfRendered { key: u64, raster: crate::pdf::RenderedPage },
    /// The links of one page of the document `hash`, found when it was first rendered.
    PdfPageLinks { hash: u64, page: usize, links: Vec<crate::pdf::PdfLink> },
    PdfSelected { key: u64, id: u64, selection: crate::pdf::SelectedText },
    PdfFound { id: u64, matches: Vec<crate::pdf::PdfMatch> },
    /// Streamed log/issue output — stamped with the owning build so a
    /// superseded run cannot write into a newer run's console.
    BuildEvent { build: BuildID, event: BuildEvent },
    BuildFinished {
        build: BuildID,
        outcome: Result<BuildOutcome, String>,
        output_pdf: String,
    },
    ForwardResult {
        request: u64,
        root: PathBuf,
        pdf: PathBuf,
        result: Result<SyncTeXQueryCandidate, String>,
    },
    InverseResult {
        request: u64,
        root: PathBuf,
        pdf: PathBuf,
        result: Result<SyncTeXQueryCandidate, String>,
    },
    BindingRefreshed {
        id: u64,
        root: PathBuf,
        pdf: PathBuf,
        result: Result<SyncTeXBinding, String>,
    },
    /// A watched file changed on disk (debounce handled by the UI monitor).
    DiskChanged(PathBuf),
    /// An `open` finished; `generation` names the request so a closed or
    /// superseded open cannot land.
    OpenFinished { generation: u64, result: Result<OpenedProject, OpenFailure> },
    /// An explicit Save finished uploading the locally persisted sources.
    RemoteSaveFinished { root: PathBuf, result: Result<Vec<String>, String> },
    /// A remote upload worker finished — the new conflict list or the
    /// failure. `root` identifies the mirror so a stale result cannot
    /// land on a session opened after it.
    RemotePushFinished {
        root: PathBuf,
        result: Result<Vec<String>, String>,
    },
    /// A `pullRemote` worker finished — conflicts plus whether the local
    /// tree changed (sessions then adopt the new bytes like a disk edit).
    RemotePullFinished {
        root: PathBuf,
        result: Result<remote_core::SyncReport, String>,
    },
    /// `resolveRemoteConflict` finished — the remaining conflict paths.
    RemoteResolveFinished {
        root: PathBuf,
        keep_local: bool,
        result: Result<Vec<String>, String>,
    },
    /// `prepareRemoteBuild` failed — the build stops before the executor
    /// ran (upload error, or files changed on both sides). `build` keeps a
    /// stale failure from cancelling a newer run's state.
    RemoteBuildPrepFailed { build: BuildID, problem: String },
    /// Build → Clean could not remove the outputs on the device at `root`.
    RemoteCleanFailed { root: PathBuf, problem: String },
    /// `generation` and `root` identify the request; `finish_activate`
    /// drops a result a later selection or a workspace close superseded.
    ActivateFinished { generation: u64, root: PathBuf, result: Result<ActivatedDocument, String> },
    AgentActivityFinished,
    /// The project walk after agent activity or a pull finished; `None`
    /// when the folder could not be read.
    AgentFilesScanned { root: PathBuf, scan: Option<ProjectFileScan> },
    /// Git Integration refresh — `Ok(None)` means the project is not a
    /// repository; `Err` means git could not run or refused the repository.
    GitRefreshed {
        context: crate::git::GitWorkspaceContext,
        request: u64,
        result: Result<Option<GitRefresh>, String>,
    },
    /// A git mutating op finished — `error` is its stderr on failure;
    /// `clear_commit` empties the message box on success.
    GitOpFinished {
        context: crate::git::GitWorkspaceContext,
        error: Option<String>,
        clear_commit: bool,
    },
    /// Accept Ours/Theirs would replace text the user wrote: ask first.
    GitResolveConfirm {
        context: crate::git::GitWorkspaceContext,
        change: git_core::GitChange,
        ours: bool,
        snapshot: crate::git::GitRowSnapshot,
    },
    /// Where a confirmed Accept Ours/Theirs kept the text it replaced.
    GitReplacedKept(PathBuf),
    /// Accept Ours/Theirs recorded a submodule's commit; its folder still
    /// holds the files it had.
    GitSubmoduleChosen(String),
    /// `suggestCommitMessage()` — the one-shot `pi --print` run returned a
    /// drafted message (Ok) or an error string for the panel's error line.
    GitSuggestFinished {
        context: crate::git::GitWorkspaceContext,
        result: Result<String, String>,
    },
    /// `git_latexdiff` finished — the marked-up PDF, or why there is none.
    GitLatexdiffFinished {
        context: crate::git::GitWorkspaceContext,
        result: Result<PathBuf, crate::git::LatexdiffError>,
    },
    /// `openGitDiff`/`openGitWorkingDiff` — the diff payload arrived; `id`
    /// is the stale-result token matching `GitDiff.id`, `root` the repo
    /// the command ran in.
    GitDiffLoaded {
        context: crate::git::GitWorkspaceContext,
        id: u64,
        root: String,
        result: Result<Arc<git_core::GitDiffContent>, String>,
    },
    /// `toggleGitCommit`'s `commit_files_args` result for one graph row.
    GitCommitFilesLoaded {
        context: crate::git::GitWorkspaceContext,
        hash: String,
        root: String,
        files: Result<Vec<git_core::GitCommitFile>, String>,
    },
    /// `refresh_active_git_head` — committed `HEAD` text for the active
    /// document, used to draw live gutter diff markers.
    GitHeadLoaded {
        path: PathBuf,
        request: u64,
        /// `Ok(None)`: the file is not in HEAD. `Err`: the read failed.
        text: Result<Option<String>, String>,
    },
    /// Background `git_core::gutter_diff` finished for `generation`.
    GitGutterDiffComputed {
        generation: u64,
        marks: std::collections::BTreeMap<usize, git_core::GitGutterMark>,
    },
    /// `blame_line` — blame annotation for the active caret line.
    GitBlameLoaded {
        path: PathBuf,
        request: u64,
        text: Option<String>,
    },
    /// Check with ChkTeX finished for the project at `root`.
    LintFinished { root: PathBuf, generation: u64, result: Result<Vec<BuildIssueRecord>, WritingToolFailure> },
    /// Format Document finished for `url`, whose buffer held `source`.
    FormatFinished { url: PathBuf, source: String, result: Result<String, WritingToolFailure> },
    /// Optional LanguageTool grammar check finished for the project at `root`.
    GrammarFinished {
        root: PathBuf,
        generation: u64,
        result: Result<Vec<BuildIssueRecord>, build_core::language_tool::LanguageToolFailure>,
    },
    /// File → Export Submission Bundle… finished.
    SubmissionExportFinished {
        destination: PathBuf,
        result: Result<crate::submission::ExportReport, crate::submission::ExportError>,
    },
    /// Output of the embedded editing-preview helper for session
    /// `session` (stale sessions are ignored on apply).
    EmbeddedPreview {
        session: u64,
        event: crate::embedded_preview::PreviewEvent,
    },
}

/// One `refreshGit()` payload — status + branches + log collected off-thread.
pub struct GitRefresh {
    pub status: Arc<GitStatus>,
    /// None preserves the history already displayed on an unchanged poll.
    pub commits: Option<Vec<GitCommit>>,
    pub branches: Option<Vec<String>>,
    pub stashes: Vec<git_core::GitStashEntry>,
}

/// `GitDiffSession` — a diff covering the editor area. `sections` stays
/// `None` while the worker runs; `error` carries a failed git call.
pub struct GitDiff {
    /// Stale-result token — the dispatch drops payloads for older ids.
    pub id: u64,
    pub source: GitDiffSource,
    /// `file != nil` → single-file session (the header shows its badge +
    /// path instead of the "N files" caption).
    pub file: Option<git_core::GitCommitFile>,
    pub sections: Option<Arc<git_core::GitDiffContent>>,
    pub error: Option<String>,
}

/// What a `GitDiff` session is looking at (`GitDiffSession.Source`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitDiffSource {
    Commit(git_core::GitCommit),
    WorkingTree { staged: bool },
}
/// What one serialized session write did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SaveResult {
    /// The session moved on while the write waited (already clean, or no
    /// longer conflicted) — nothing was written.
    Skipped,
    Saved,
    /// The disk no longer held the expected baseline; a save conflict was
    /// recorded on the session.
    Conflict,
    PermissionFailure(String),
    Locked(String),
    InterruptedWrite(String),
    /// Over `MAX_TEXT_BYTES`; nothing was written.
    TooLarge(String),
    /// The write landed but the session refused the commit.
    CommitFailed(String),
}

impl SaveResult {
    /// What to tell the user when the text of `session` did not reach its file.
    fn problem(self, session: &DocumentSession) -> Option<String> {
        let path = session.path().raw_value();
        match self {
            Self::Saved | Self::Skipped => {
                (session.snapshot().save_state == DocumentSaveState::Conflicted).then(|| {
                    format!("The file {path} has an unresolved external-change conflict. Resolve it before saving.")
                })
            }
            Self::Conflict => Some(format!("The file {path} changed on disk while saving. Resolve the conflict first.")),
            Self::PermissionFailure(_) | Self::InterruptedWrite(_) => Some(format!("The file {path} could not be saved.")),
            Self::Locked(path) => Some(WorkspaceOpenError::SaveLocked(path).to_string()),
            Self::TooLarge(_) => Some(WorkspaceOpenError::SaveTooLarge(path.to_string()).to_string()),
            Self::CommitFailed(error) => Some(error),
        }
    }
}

/// A save on a worker thread, for a copy that must not start before it ends.
struct SaveUnderWay {
    /// `None`: an upload, which can hold any file of the project.
    path: Option<NormalizedRelativePath>,
    /// The files left in conflict, or why the save failed.
    outcome: std::sync::mpsc::Receiver<Result<Vec<String>, String>>,
}

/// The in-flight build's identity — the worker's `BuildID` plus the
/// live scheduler token that reserved the slot. `live` is `Some` for
/// live runs and carries the isolated `.pitex-live` output context.
#[derive(Debug, Clone)]
pub struct ActiveRun {
    pub build: BuildID,
    pub token: LiveRunToken,
    pub live: Option<LiveRunContext>,
    /// Project-relative source the run compiles — recorded at start so a
    /// published artifact stays pinned to the target it came from even
    /// if the active document moves mid-build.
    pub source: String,
}

/// The last build artifact accepted for the viewer — independent of the
/// latest run's status, so a failed, superseded or cancelled run never
/// blanks the last good PDF. Retired when the workspace or the build
/// target changes; a chapter switch under the same main keeps it.
#[derive(Debug, Clone)]
pub struct RetainedPdf {
    /// Project-relative artifact path (`.pitex-live/main/main.pdf` or
    /// `main.pdf`) — also the fetch/download handle.
    pub artifact: String,
    /// Project-relative build source this artifact came from.
    pub source: String,
    /// Bytes + precomputed hash the viewer renders.
    pub pdf: Arc<[u8]>,
    pub hash: u64,
}

/// Isolated-output context of a live run — project-root-relative
/// `.pitex-live/<source stem>` directory and everything the target
/// declaration and `{outdir}` substitution need.
#[derive(Debug, Clone)]
pub struct LiveRunContext {
    /// `source_path` of the resolved build target, e.g. `manuscript/main.tex`.
    pub source_relative: String,
    /// `.pitex-live/manuscript/main` — `BuildTarget::build_directory_path`.
    pub output_directory: String,
    /// `.pitex-live/manuscript/main/main.pdf` — the required output.
    pub output_pdf: String,
}

impl LiveRunContext {
    /// File stem of the source — the basename of every generated artifact.
    pub fn basename(&self) -> String {
        Path::new(&self.source_relative)
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "document".into())
    }
}

impl LiveRunContext {
    /// `.pitex-live/<relative source stem>/<basename>.pdf` — the shared
    /// contract with the backend (`set_outputs` derives the device-side
    /// directory from the required PDF path).
    pub fn for_source(relative_source: &str) -> Self {
        let stem = Path::new(relative_source)
            .with_extension("")
            .to_string_lossy()
            .into_owned();
        let base = Path::new(&stem)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "document".into());
        let output_directory = format!(".pitex-live/{stem}");
        Self {
            source_relative: relative_source.to_string(),
            output_pdf: format!("{output_directory}/{base}.pdf"),
            output_directory,
        }
    }
}

/// One checker's runs (ChkTeX or LanguageTool). A reply counts only for
/// the text it checked, and its issues only while that text stands (LX-25).
#[derive(Default)]
struct CheckerRuns {
    generation: u64,
    /// The newest run: the file and the hash of the text it was sent.
    pending: Option<(NormalizedRelativePath, DiskContentHash)>,
    /// The file and text revision the shown issues were checked against.
    shown: Option<(NormalizedRelativePath, u64)>,
}

impl CheckerRuns {
    fn start(&mut self, path: &NormalizedRelativePath, text: &str) -> u64 {
        self.generation = self.generation.wrapping_add(1);
        self.pending = Some((path.clone(), DiskContentHash::hashing(text)));
        self.generation
    }

    /// A late reply of any run so far is dropped.
    fn retire(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.pending = None;
        self.shown = None;
    }
}

/// Per-file write serialization for off-main saves, plus own-write
/// recognition for the file watcher — the macOS `pendingWrites` chain and
/// `lastOwnWrite`. Shared between the model and its save workers.
#[derive(Default)]
struct SessionWrites {
    locks: std::sync::Mutex<HashMap<NormalizedRelativePath, Arc<std::sync::Mutex<()>>>>,
    /// Hash of the bytes each file's newest successful write put on disk,
    /// and the session that wrote them: only that session may take the
    /// write's echo for its own (LX-21).
    own: std::sync::Mutex<OwnWrites>,
}

type OwnWrites = HashMap<NormalizedRelativePath, (document_session_core::SessionRef, DiskContentHash)>;

impl SessionWrites {
    fn own(&self) -> std::sync::MutexGuard<'_, OwnWrites> {
        self.own.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Held while the file at `path` is written.
    fn lock_of(&self, path: &NormalizedRelativePath) -> Arc<std::sync::Mutex<()>> {
        let mut locks = self.locks.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        locks.entry(path.clone()).or_default().clone()
    }

    /// Writes `session` to `url` once the file's previous write — commit
    /// included — has finished. The session is read after waiting, so a
    /// queued save always writes the newest text with the baseline the
    /// previous write left; the commit goes by the revision written, so
    /// typing during the write cannot turn into a false conflict.
    /// `resolving` is the keep-mine path: it writes a conflicted session
    /// against the observed disk hash and clears that conflict.
    fn write(&self, session: &DocumentSession, url: &Path, resolving: bool) -> SaveResult {
        let lock = self.lock_of(session.path());
        let _serialized = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        // A remote project's sync never replaces this file between the
        // disk check and the rename — the gate ticket makes the
        // check-and-write one step (`MirrorWrites` in RemoteSupport.swift).
        let _write_gate = remote_core::MirrorWrites::shared().ticket();
        let snapshot = session.snapshot();
        let wanted = if resolving {
            DocumentSaveState::Conflicted
        } else {
            DocumentSaveState::Dirty
        };
        if snapshot.save_state != wanted {
            return SaveResult::Skipped;
        }
        let baseline = match (&snapshot.conflict, resolving) {
            (
                Some(
                    DocumentConflict::ExternalModification { observed_disk, .. }
                    | DocumentConflict::SaveCollision { observed_disk, .. },
                ),
                true,
            ) => *observed_disk,
            _ => Some(snapshot.disk_baseline_hash),
        };
        // Recorded before the rename so the watcher event it causes is
        // recognized; restored if the disk never received these bytes.
        let previous_own = self.own().insert(session.path().clone(), (session.downgrade(), snapshot.content_hash()));
        let restore_own = || {
            let mut own = self.own();
            match previous_own.clone() {
                Some(record) => own.insert(session.path().clone(), record),
                None => own.remove(session.path()),
            };
        };
        match AtomicDocumentStore::new().save(&snapshot.text, url, baseline) {
            DocumentSaveOutcome::Saved(document) => {
                let resolving = if resolving { snapshot.conflict } else { None };
                match session.commit_written_save(&document, snapshot.revision, resolving) {
                    Ok(_) => SaveResult::Saved,
                    Err(e) => SaveResult::CommitFailed(e.to_string()),
                }
            }
            DocumentSaveOutcome::StaleBaseline(conflict) => {
                restore_own();
                let _ = session.apply_text_neutral(DocumentMutation::RecordSaveConflict {
                    observed_disk_hash: conflict.observed_disk.map(|d| d.hash),
                });
                SaveResult::Conflict
            }
            DocumentSaveOutcome::PermissionFailure { path } => {
                restore_own();
                SaveResult::PermissionFailure(path)
            }
            DocumentSaveOutcome::Locked { path } => {
                restore_own();
                SaveResult::Locked(path)
            }
            DocumentSaveOutcome::InterruptedWrite { path } => {
                restore_own();
                SaveResult::InterruptedWrite(path)
            }
            DocumentSaveOutcome::TooLarge { path } => {
                restore_own();
                SaveResult::TooLarge(path)
            }
        }
    }
}

impl std::fmt::Debug for WorkspaceMessage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::SaveFinished { path, result } => write!(f, "SaveFinished({}, {result:?})", path.raw_value()),
            Self::PdfLoaded { .. } => write!(f, "PdfLoaded"),
            Self::PdfRendered { .. } => write!(f, "PdfRendered"),
            Self::PdfPageLinks { .. } => write!(f, "PdfPageLinks"),
            Self::PdfSelected { .. } => write!(f, "PdfSelected"),
            Self::PdfFound { .. } => write!(f, "PdfFound"),
            Self::BuildEvent { .. } => write!(f, "BuildEvent"),
            Self::BuildFinished { .. } => write!(f, "BuildFinished"),
            Self::ForwardResult { .. } => write!(f, "ForwardResult"),
            Self::InverseResult { .. } => write!(f, "InverseResult"),
            Self::BindingRefreshed { .. } => write!(f, "BindingRefreshed"),
            Self::DiskChanged(p) => write!(f, "DiskChanged({p:?})"),
            Self::OpenFinished { .. } => write!(f, "OpenFinished"),
            Self::RemoteSaveFinished { .. } => write!(f, "RemoteSaveFinished"),
            Self::RemotePushFinished { .. } => write!(f, "RemotePushFinished"),
            Self::RemotePullFinished { .. } => write!(f, "RemotePullFinished"),
            Self::RemoteResolveFinished { .. } => write!(f, "RemoteResolveFinished"),
            Self::RemoteBuildPrepFailed { .. } => write!(f, "RemoteBuildPrepFailed"),
            Self::RemoteCleanFailed { .. } => write!(f, "RemoteCleanFailed"),
            Self::ActivateFinished { .. } => write!(f, "ActivateFinished"),
            Self::AgentActivityFinished => write!(f, "AgentActivityFinished"),
            Self::AgentFilesScanned { .. } => write!(f, "AgentFilesScanned"),
            Self::GitRefreshed { .. } => write!(f, "GitRefreshed"),
            Self::GitOpFinished { .. } => write!(f, "GitOpFinished"),
            Self::GitResolveConfirm { .. } => write!(f, "GitResolveConfirm"),
            Self::GitReplacedKept(path) => write!(f, "GitReplacedKept({path:?})"),
            Self::GitSubmoduleChosen(path) => write!(f, "GitSubmoduleChosen({path:?})"),
            Self::GitSuggestFinished { .. } => write!(f, "GitSuggestFinished"),
            Self::GitLatexdiffFinished { .. } => write!(f, "GitLatexdiffFinished"),
            Self::GitDiffLoaded { .. } => write!(f, "GitDiffLoaded"),
            Self::GitHeadLoaded { .. } => write!(f, "GitHeadLoaded"),
            Self::GitGutterDiffComputed { .. } => write!(f, "GitGutterDiffComputed"),
            Self::GitBlameLoaded { .. } => write!(f, "GitBlameLoaded"),
            Self::GitCommitFilesLoaded { .. } => write!(f, "GitCommitFilesLoaded"),
            Self::LintFinished { result, .. } => write!(f, "LintFinished({result:?})"),
            Self::FormatFinished { result, .. } => write!(f, "FormatFinished({result:?})"),
            Self::GrammarFinished { result, .. } => write!(f, "GrammarFinished({result:?})"),
            Self::SubmissionExportFinished { result, .. } => write!(f, "SubmissionExportFinished({result:?})"),
            Self::EmbeddedPreview { session, event } => write!(f, "EmbeddedPreview({session}, {event:?})"),
        }
    }
}

/// Why `open` failed. `RemoteOpen` carries the device name and error
/// separately so the dispatch can format `remote.error.open` with the
/// window's language.
pub enum OpenFailure {
    Error(String),
    RemoteOpen { device: String, error: String },
}
impl From<WorkspaceOpenError> for OpenFailure {
    fn from(e: WorkspaceOpenError) -> Self {
        Self::Error(e.to_string())
    }
}

/// Listing of one opened folder. `limited` means a bound stopped the walk
/// or the sidebar list, so the UI can say the listing is incomplete.
pub struct ProjectFileScan {
    pub files: Vec<PathBuf>,
    pub directories: Vec<PathBuf>,
    pub limited: bool,
}

/// `FolderScanLimits.swift` is the only copy of the walk caps. macOS
/// reads those static lets; Linux and Windows compile the same literals
/// into the constants below. 50,000 names and 2,000 directories stop a
/// Downloads-sized tree. 2,000 sources and 2,000 figures still cover a
/// large book (hundreds of chapters and figures; aux files count as
/// names but are not listed). Past these the listing is incomplete.
const FOLDER_SCAN_LIMITS_SWIFT: &str =
    include_str!("../../../../Mac/Sources/AppShell/FolderScanLimits.swift");

const fn folder_scan_limit(name: &[u8]) -> usize {
    const PREFIX: &[u8] = b"static let ";
    let src = FOLDER_SCAN_LIMITS_SWIFT.as_bytes();
    let mut i = 0;
    while i + PREFIX.len() + name.len() + 3 < src.len() {
        let mut matched = true;
        let mut j = 0;
        while j < PREFIX.len() {
            if src[i + j] != PREFIX[j] {
                matched = false;
                break;
            }
            j += 1;
        }
        if matched {
            j = 0;
            while j < name.len() {
                if src[i + PREFIX.len() + j] != name[j] {
                    matched = false;
                    break;
                }
                j += 1;
            }
        }
        if matched {
            let start = i + PREFIX.len() + name.len();
            if src[start] == b' ' && src[start + 1] == b'=' && src[start + 2] == b' ' {
                let mut k = start + 3;
                let mut value: usize = 0;
                let mut digits: usize = 0;
                while k < src.len() {
                    let byte = src[k];
                    if byte == b'_' {
                        k += 1;
                        continue;
                    }
                    if byte < b'0' || byte > b'9' {
                        break;
                    }
                    value = value * 10 + (byte - b'0') as usize;
                    digits += 1;
                    k += 1;
                }
                if digits > 0 {
                    return value;
                }
            }
        }
        i += 1;
    }
    0
}

pub const MAX_SCAN_ENTRIES: usize = folder_scan_limit(b"maxScanEntries");
pub const MAX_SCAN_DIRECTORIES: usize = folder_scan_limit(b"maxScanDirectories");
pub const MAX_LISTED_SOURCES: usize = folder_scan_limit(b"maxListedSources");
pub const MAX_LISTED_FIGURES: usize = folder_scan_limit(b"maxListedFigures");
// Agreed caps. Changing `FolderScanLimits.swift` without updating these
// fails the build, so the three platforms cannot drift apart.
const _: () = assert!(MAX_SCAN_ENTRIES == 50_000);
const _: () = assert!(MAX_SCAN_DIRECTORIES == 2_000);
const _: () = assert!(MAX_LISTED_SOURCES == 2_000);
const _: () = assert!(MAX_LISTED_FIGURES == 2_000);
/// The store writes no document it could not read back (LX-26).
pub const MAX_TEXT_BYTES: u64 = document_session_core::MAX_DOCUMENT_BYTES;
pub const MAX_PREVIEW_PDF_BYTES: u64 = 50 * 1024 * 1024;

/// Payload for `open` completed off-thread. Everything expensive —
/// build-target resolution (lexes every project file), bibliography
/// parsing, the built-PDF read — is computed on the worker so the main
/// thread only applies results; a synchronous `apply_open` froze the UI
/// for the whole scan while holding `state.borrow_mut()`.
pub struct OpenedProject {
    pub root: PathBuf,
    pub selected: PathBuf,
    pub files: Vec<PathBuf>,
    pub directories: Vec<PathBuf>,
    /// The walk hit a bound. The sidebar says the listing is incomplete.
    pub scan_limited: bool,
    pub initial_url: PathBuf,
    pub session: DocumentSession,
    /// Main-document resolution for the initially selected file.
    pub resolution: (Result<Option<PathBuf>, ResolutionError>, project_feature::DocumentProject),
    pub bibliography_items: Vec<BibliographyItem>,
    pub bibliography_cache_key: Option<BibliographyCacheKey>,
    /// Project-wide `\label` scan — seeded into `label_scan_cache` so the
    /// first `refresh_structure` never re-reads the tree on the main thread.
    pub label_scan: LabelScanCache,
    /// Warmed snapshot cache from the worker, avoiding a duplicate full parse
    /// on the main thread during `apply_open`.
    pub resolver: TeXProjectResolver,
    /// Bytes of the resolved main's PDF when it exists on disk.
    pub built_pdf: Option<Vec<u8>>,
    /// `beginRemoteSession`'s workspace — `Some` when `selected` lies in
    /// a remote mirror and the device answered (or a cache exists).
    pub remote: Option<Box<crate::remote::RemoteWorkspace>>,
}
/// Payload for `activate` completed off-thread — same off-thread contract
/// as `OpenedProject`.
pub struct ActivatedDocument {
    pub url: PathBuf,
    pub session: DocumentSession,
    pub resolution: (Result<Option<PathBuf>, ResolutionError>, project_feature::DocumentProject),
    /// `None` when the linked `.bib` files and their disk stamps did not change.
    pub bibliography: Option<(Vec<BibliographyItem>, Option<BibliographyCacheKey>)>,
    /// Incremental `\label` + vocabulary updates for files whose mtime changed
    /// since the cached scan.
    pub label_scan: LabelScanCache,
    pub resolver: TeXProjectResolver,
    pub built_pdf: Option<Vec<u8>>,
}

/// mtime-keyed per-file `\label` and completion-vocabulary scan —
/// populated off-thread on open/activate, incrementally maintained by
/// `refresh_project_labels`.
pub type LabelScanCache = HashMap<
    PathBuf,
    (
        Option<std::time::SystemTime>,
        Vec<String>,
        language_core::CompletionVocabulary,
    ),
>;

/// Project identity plus file metadata; unchanged bibliographies need no reads.
type BibliographyCacheKey = (
    Option<PathBuf>,
    Vec<(PathBuf, Option<FileStamp>)>,
);

/// How `refresh_structure_with` should handle `bibliography_disk`.
enum BibliographyUpdate {
    /// Re-check linked `.bib` files and `document_project` on the main thread.
    Refresh,
    /// Worker already verified `.bib` stamps and computed `document_project`.
    Unchanged,
    /// Worker parsed fresh items along with the stamp key taken before reading.
    Parsed(Vec<BibliographyItem>, Option<BibliographyCacheKey>),
}

// ─── TeXProjectResolver (BuildSupport.swift port) ────────────────────────────

/// Resolves ordinary TeX inclusion trees without executing TeX or guessing by
/// basename. The existing language parser excludes comments/verbatim examples.
/// Directives and resource commands extracted once when a file snapshot is
/// parsed, so `is_main`, `direct_links` and `document_project` never allocate
/// the full token stream or re-strip comments across repeated walks.
#[derive(Default)]
struct SnapshotScan {
    has_documentclass: bool,
    extra_links: Vec<(String, &'static str)>,
    /// `(is_sub, dir, name)` from `\import`/`\subimport`/`\includefrom`/`\inputfrom`.
    import_links: Vec<(bool, String, String)>,
    /// The `.tex` inputs the parser does not record (brace-less `\input`,
    /// `\InputIfFileExists`, the `\import` family as `dir/name`): offset,
    /// name, and whether it is relative to the reading file's folder.
    tex_inputs: Vec<(usize, String, bool)>,
    /// Every `\graphicspath` directory, from all declarations.
    graphics_paths: Vec<String>,
    /// Each `\graphicspath` declaration in source order, at its offset.
    graphics_path_decls: Vec<(usize, Vec<String>)>,
    /// Each figure with the `graphics_path_decls` index in force before it
    /// here; `None` when no declaration precedes it in this file.
    graphics: Vec<(String, Option<usize>)>,
}

/// Lexer-equivalent single-pass scan over TeX source: checks for a top-level
/// `\documentclass` control sequence and optionally produces a comment-stripped
/// copy (matching `DeterministicTeXLexer` comment/math rules without allocating
/// tokens).
fn scan_tex_directives(source: &str, need_stripped: bool) -> (bool, String) {
    let bytes = source.as_bytes();
    let is_letter = |b: u8| b.is_ascii_alphabetic();
    let mut stripped = if need_stripped { String::with_capacity(source.len()) } else { String::new() };
    let mut kept = 0usize;
    let mut has_documentclass = false;
    let mut missing_math_closers = [false; 2]; // 0 = ')', 1 = ']'
    let mut missing_dollar = [false; 2]; // 0 = '$', 1 = "$$"
    let mut index = 0usize;
    while index < bytes.len() {
        let start = index;
        let byte = bytes[index];
        if byte == b'%' {
            index += 1;
            while index < bytes.len() && bytes[index] != b'\n' && bytes[index] != b'\r' {
                index += 1;
            }
            if need_stripped {
                stripped.push_str(&source[kept..start]);
                kept = index;
            }
        } else if byte == b'\\' {
            index += 1;
            if index < bytes.len() {
                if is_letter(bytes[index]) {
                    while index < bytes.len() && is_letter(bytes[index]) {
                        index += 1;
                    }
                } else {
                    index += 1;
                    while index < bytes.len() && bytes[index] & 0xC0 == 0x80 {
                        index += 1;
                    }
                }
            }
            let name = &source[start + 1..index];
            if let Some(end) = language_core::inline_literal_end(source, start) {
                index = end;
            } else if name == "(" || name == "[" {
                let (closer, slot) = if name == "(" { (b')', 0) } else { (b']', 1) };
                if !missing_math_closers[slot] {
                    let mut scan = index;
                    let mut closed = false;
                    while scan < bytes.len() {
                        if bytes[scan] == b'\\' && scan + 1 < bytes.len() {
                            if bytes[scan + 1] == closer {
                                closed = true;
                                scan += 2;
                                break;
                            }
                            scan += 2;
                            while scan < bytes.len() && bytes[scan] & 0xC0 == 0x80 {
                                scan += 1;
                            }
                            continue;
                        }
                        scan += 1;
                    }
                    if closed {
                        index = scan;
                    } else {
                        missing_math_closers[slot] = true;
                    }
                }
            } else if name == "begin" || name == "end" {
                let mut probe = index;
                while probe < bytes.len() && (bytes[probe] == b' ' || bytes[probe] == b'\t') {
                    probe += 1;
                }
                if probe < bytes.len() && bytes[probe] == b'{' {
                    let mut cursor = probe + 1;
                    while cursor < bytes.len()
                        && bytes[cursor] != b'}'
                        && bytes[cursor] != b'\n'
                        && bytes[cursor] != b'\r'
                    {
                        cursor += 1;
                    }
                    index = cursor;
                }
            } else if name == "documentclass" {
                has_documentclass = true;
                if !need_stripped {
                    return (true, stripped);
                }
            }
        } else if byte == b'$' {
            let is_double = index + 1 < bytes.len() && bytes[index + 1] == b'$';
            let slot = usize::from(is_double);
            index += if is_double { 2 } else { 1 };
            if !missing_dollar[slot] {
                let mut scan = index;
                let mut end = None;
                while scan < bytes.len() {
                    if bytes[scan] == b'\\' {
                        scan += 2;
                        while scan < bytes.len() && bytes[scan] & 0xC0 == 0x80 {
                            scan += 1;
                        }
                        continue;
                    }
                    if bytes[scan] == b'$' {
                        if is_double {
                            if scan + 1 < bytes.len() && bytes[scan + 1] == b'$' {
                                end = Some(scan + 2);
                                break;
                            }
                            scan += 1;
                        } else {
                            end = Some(scan + 1);
                            break;
                        }
                    } else {
                        scan += 1;
                    }
                }
                if let Some(end) = end {
                    index = end;
                } else {
                    missing_dollar[slot] = true;
                }
            }
        } else {
            index += 1;
        }
    }
    if need_stripped {
        stripped.push_str(&source[kept..]);
    }
    (has_documentclass, stripped)
}

/// What a submission bundle of one main document holds, as
/// `TeXProjectResolver::submission_inputs` finds it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SubmissionInputs {
    /// Every file to ship, by the path the build reads it at: its lookup
    /// directory joined with the name as written.
    pub files: Vec<PathBuf>,
    /// The files of `files` TeX reads as input: `main`, what it includes, and
    /// local packages and classes.
    pub sources: Vec<PathBuf>,
    /// The files of `files` the build prints as written (`\verbatiminput`,
    /// `\lstinputlisting`, `\inputminted`): they ship byte for byte,
    /// whatever their suffix, and flattening never drops them.
    pub listings: Vec<PathBuf>,
    /// `.tex` files of `files` only the build's recorder names (a macro-built
    /// `\input` path): flattening cannot inline them, so they ship as
    /// members of their own, still without comments.
    pub unflattened: Vec<PathBuf>,
    pub missing_figures: Vec<String>,
    /// Inputs no project directory has, as written, except those an
    /// `\IfFileExists` lets be absent; TeX may still find them in its tree.
    pub missing_inputs: Vec<String>,
    /// Reads whose file the sources alone do not tell (`\input{\dir/x}`), as
    /// written, and frames of an `\animategraphics` that are not there.
    pub unresolved: Vec<String>,
    /// Sources that hold a NUL, are unreadable or too large: what they read is
    /// unknown, so no bundle of them is complete.
    pub unreadable_sources: Vec<PathBuf>,
}

/// An optional `[…]` whose values may hold escaped characters, three levels
/// of braces and one of brackets.
macro_rules! plot_options {
    () => {
        r"(?:\s*\[(?:\\(?s:.)|[^\[\]{}\\]|\{(?:\\(?s:.)|[^{}\\]|\{(?:\\(?s:.)|[^{}\\]|\{(?:\\(?s:.)|[^{}\\])*\})*\})*\}|\[[^\[\]]*\])*\])?"
    };
}

/// `plot_options!`, or up to the first `]` where its nesting is too deep.
macro_rules! listing_options {
    () => {
        concat!(r"(?:", plot_options!(), r"|\s*\[[^\]]*\])")
    };
}

/// Optional Beamer `<...>` overlay spec and `[...]` options (with nested
/// braces or one level of nested brackets, e.g. `alt={a [b] c}`).
macro_rules! figure_options {
    () => {
        concat!(r"(?:\s*<[^>]*>)?", plot_options!(), r"(?:\s*<[^>]*>)?")
    };
}

/// The start of a pgfplots `\addplot`, `\addplot+` or `\addplot3` up to the
/// keyword (`table`, `file`, `graphics`), with its options.
macro_rules! addplot {
    () => {
        concat!(r"\\addplot3?\s*\+?", plot_options!(), r"\s*(?:plot", plot_options!(), r"\s*)?")
    };
}

/// etoolbox's other tests, which take their branches as arguments and end
/// without a `\fi`. A paper may give a real conditional one of these names.
const ETOOLBOX_TESTS: &[&str] = &[
    "ifboolexpe", "ifboolexpr", "ifcscounter", "ifcsdef", "ifcsdimen", "ifcsempty",
    "ifcsequal", "ifcslength", "ifcsltxprotect", "ifcsmacro", "ifcsparam", "ifcsprefix", "ifcsprotected",
    "ifcsstrequal", "ifcsstring", "ifcsundef", "ifcsvoid", "ifdef", "ifdefcounter", "ifdefdimen", "ifdefempty",
    "ifdefequal", "ifdeflength", "ifdefltxprotect", "ifdefmacro", "ifdefparam", "ifdefprefix", "ifdefprotected",
    "ifdefstrequal", "ifdefstring", "ifdefvoid", "ifdimcomp", "ifdimequal", "ifdimgreater", "ifdimless",
    "ifinlist", "ifinlistcs", "ifltxcounter", "ifnumcomp", "ifnumequal", "ifnumgreater", "ifnumless", "ifnumodd",
    "ifpatchable", "ifrmnum", "ifundef",
];

#[derive(Clone)]
pub struct TeXProjectResolver {
    /// Parsed files with the disk stamp taken before the read (`None` for
    /// `open_texts`), so a long-lived resolver can keep unchanged ones and
    /// share them cheaply with background activation workers.
    snapshots: HashMap<
        PathBuf,
        (
            Option<FileStamp>,
            std::sync::Arc<LanguageFileSnapshot>,
            std::sync::Arc<SnapshotScan>,
        ),
    >,
    /// Unsaved text of open documents by canonical path, so freshly typed
    /// directives resolve before the session is persisted.
    pub open_texts: HashMap<PathBuf, String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolutionError {
    InvalidRoot,
    Ambiguous,
}
impl std::fmt::Display for ResolutionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidRoot => write!(
                f,
                "The TeX root directive points to a missing file or forms a cycle. Check % !TeX root."
            ),
            Self::Ambiguous => write!(
                f,
                "More than one main TeX document uses this file. Open the intended main document and pin it as the build target."
            ),
        }
    }
}
impl std::error::Error for ResolutionError {}

impl TeXProjectResolver {
    pub fn new() -> Self {
        Self {
            snapshots: HashMap::new(),
            open_texts: HashMap::new(),
        }
    }

    /// Clones only the `Arc`-backed disk snapshot cache without deep-copying
    /// `open_texts` (which the worker immediately replaces via `reuse_unchanged`).
    fn clone_snapshots(&self) -> Self {
        Self {
            snapshots: self.snapshots.clone(),
            open_texts: HashMap::new(),
        }
    }

    fn canonical(url: &Path) -> PathBuf {
        DiskProbes::canonical(url, || standardize(url.to_path_buf()))
    }

    fn dialect_for(url: &Path) -> TeXDialect {
        if url
            .extension()
            .map(|e| e.eq_ignore_ascii_case("bib"))
            .unwrap_or(false)
        {
            TeXDialect::Bibtex
        } else {
            TeXDialect::Latex
        }
    }

    fn snapshot_entry(
        &mut self,
        url: &Path,
    ) -> Option<&(
        Option<FileStamp>,
        std::sync::Arc<LanguageFileSnapshot>,
        std::sync::Arc<SnapshotScan>,
    )> {
        let file = Self::canonical(url);
        if self.snapshots.contains_key(&file) {
            return self.snapshots.get(&file);
        }
        let open = self.open_texts.get(&file);
        let stamp = if open.is_some() { None } else { file_stamp(&file) };
        let disk_text;
        let text: &str = match open {
            Some(s) => s.as_str(),
            None => {
                disk_text = read_text_capped(&file)?;
                &disk_text
            }
        };
        let dialect = Self::dialect_for(&file);
        let parsed = LanguageFileSnapshot::parse_structure(
            &index_source_id(&file),
            0,
            text,
            dialect,
        )
        .ok()?;
        let scan = if dialect == TeXDialect::Latex {
            Self::build_snapshot_scan(&parsed.source)
        } else {
            SnapshotScan::default()
        };
        self.snapshots.insert(
            file.clone(),
            (stamp, std::sync::Arc::new(parsed), std::sync::Arc::new(scan)),
        );
        self.snapshots.get(&file)
    }

    fn snapshot(&mut self, url: &Path) -> Option<&LanguageFileSnapshot> {
        self.snapshot_entry(url).map(|(_, s, _)| s.as_ref())
    }

    fn build_snapshot_scan(source: &str) -> SnapshotScan {
        Self::build_snapshot_scan_with(source, &[])
    }

    fn blank_inert_with_custom_verbatim(source: &str, extra_verbatim: &[String]) -> String {
        if extra_verbatim.is_empty() {
            return language_core::blank_inert(source);
        }
        let mut prefix = String::new();
        for env in extra_verbatim {
            if !env.is_empty() && !env.contains(['{', '}', '\n', '\r']) {
                prefix.push_str("\\lstnewenvironment{");
                prefix.push_str(env);
                prefix.push_str("}{}{}\n");
            }
        }
        if prefix.is_empty() {
            return language_core::blank_inert(source);
        }
        let mut combined = String::with_capacity(prefix.len() + source.len());
        combined.push_str(&prefix);
        combined.push_str(source);
        let blanked = language_core::blank_inert(&combined);
        blanked[prefix.len()..].to_string()
    }

    /// The environments `stripped` declares that print their body; those that
    /// may also run it are added to `examples`.
    fn custom_verbatim_envs(stripped: &str, examples: &mut Vec<String>) -> Vec<String> {
        let mut envs = Vec::new();
        for env in Self::captures(
            r"\\(?:lstnewenvironment|DefineVerbatimEnvironment|RecustomVerbatimEnvironment)\s*\{([^}]+)\}",
            stripped,
        ) {
            if !env.is_empty() && !env.contains(['{', '}', '\n', '\r']) && !envs.contains(&env) {
                envs.push(env);
            }
        }
        for (at, env) in Self::captures_at(
            concat!(r"\\(?:(?:re)?newtcblisting|(?:New|Renew|Provide|Declare)TCBListing)", plot_options!(), r"\s*\{([^}]+)\}"),
            stripped,
        ) {
            if !env.is_empty()
                && !env.contains(['{', '}', '\n', '\r'])
                && !envs.contains(&env)
            {
                let kind = if Self::tcb_only_prints(stripped, at, &env) { &mut envs } else { &mut *examples };
                if !kind.contains(&env) {
                    kind.push(env);
                }
            }
        }
        thread_local! {
            static MINTED_RE: regex::Regex = regex::Regex::new(
                r"\\newminted(?:\s*\[([^\]]*)\])?\s*\{([^}]+)\}"
            ).unwrap();
        }
        MINTED_RE.with(|re| {
            for cap in re.captures_iter(stripped) {
                let base = cap
                    .get(1)
                    .map(|m| m.as_str().trim())
                    .filter(|s| !s.is_empty())
                    .map(String::from)
                    .unwrap_or_else(|| format!("{}code", cap[2].trim()));
                for candidate in [base.clone(), format!("{base}*")] {
                    if !candidate.is_empty()
                        && !candidate.contains(['{', '}', '\n', '\r'])
                        && !envs.contains(&candidate)
                    {
                        envs.push(candidate);
                    }
                }
            }
        });
        envs
    }

    /// Whether the tcolorbox listing `env` declared at `at` says `listing only`:
    /// the default, `listing and text`, also runs the body (R17L-08).
    fn tcb_only_prints(stripped: &str, at: usize, env: &str) -> bool {
        let name = format!("{{{env}}}");
        let mut next = stripped[at..].find(&name).map_or(stripped.len(), |n| at + n + name.len());
        loop {
            // `[number][default]`, then `{arguments}` and `{options}`.
            let open = stripped.len() - stripped[next..].trim_start().len();
            if stripped[open..].starts_with('[') {
                let mut depth = 0i32;
                let end = stripped[open..].find(|c| {
                    depth += (c == '{') as i32 - (c == '}') as i32;
                    c == ']' && depth <= 0
                });
                next = end.map_or(stripped.len(), |n| open + n + 1);
            } else if let Some((inner, after)) = Self::group_at(stripped, open) {
                if stripped[inner].contains("listing only") {
                    return true;
                }
                next = after;
            } else {
                return false;
            }
        }
    }

    fn build_snapshot_scan_with(source: &str, extra_verbatim: &[String]) -> SnapshotScan {
        let need_subfile = source.contains("\\subfile");
        let need_bib = source.contains("\\bibliography");
        let need_addbib = source.contains("\\addbibresource");
        let need_graphicspath = source.contains("\\graphicspath");
        let need_graphics = source.contains("\\includegraphics");
        let need_import = ["\\import", "\\subimport", "includefrom", "inputfrom"]
            .iter()
            .any(|command| source.contains(command));
        let need_input_if = source.contains("\\InputIfFileExists");
        // Only the brace-less `\input name` form is scanned here; the parser
        // reads `\input{name}`.
        let need_plain_input = source
            .match_indices("\\input")
            .any(|(at, m)| matches!(source.as_bytes().get(at + m.len()), Some(b' ' | b'\t')));
        let need_stripped = need_subfile
            || need_bib
            || need_addbib
            || need_graphicspath
            || need_graphics
            || need_import
            || need_input_if
            || need_plain_input;
        if !need_stripped {
            return SnapshotScan {
                has_documentclass: Self::declares_documentclass(source),
                ..Default::default()
            };
        }
        // Printed text runs nothing: `\lstinline|\subfile{a}|` names no file.
        let stripped = Self::blank_inert_with_custom_verbatim(source, extra_verbatim);
        let mut scan = SnapshotScan {
            has_documentclass: source.contains("\\documentclass") && scan_tex_directives(&stripped, false).0,
            ..Default::default()
        };
        if need_subfile {
            scan.extra_links.extend(
                Self::captures(r"\\subfile\s*\{([^}]+)\}", &stripped)
                    .into_iter()
                    .map(|m| (m, "tex")),
            );
        }
        let mut inputs = Vec::new();
        if need_input_if {
            inputs.extend(Self::captures_at(r"\\InputIfFileExists\s*\{([^}]+)\}", &stripped));
        }
        if need_plain_input {
            inputs.extend(Self::captures_at(r#"\\input[ \t]+((?:"[^"\r\n]*"|[^\s{}%\\"])+)"#, &stripped));
        }
        for (at, name) in inputs {
            scan.tex_inputs.push((at, name.clone(), false));
            scan.extra_links.push((name, "tex"));
        }
        if need_import {
            for (at, is_sub, dir, name) in Self::import_captures(&stripped) {
                scan.tex_inputs.push((at, Path::new(&dir).join(&name).to_string_lossy().into_owned(), is_sub));
                scan.import_links.push((is_sub, dir, name));
            }
        }
        if need_bib {
            for group in Self::captures(r"\\bibliography\s*\{([^}]+)\}", &stripped) {
                scan.extra_links.extend(
                    group
                        .split(',')
                        .map(|s| (s.trim().to_string(), "bib")),
                );
            }
        }
        if need_addbib {
            scan.extra_links.extend(
                Self::captures(r"\\addbibresource(?:\s*\[[^\]]*\])?\s*\{([^}]+)\}", &stripped)
                    .into_iter()
                    .map(|m| (m, "bib")),
            );
        }
        if need_graphicspath {
            scan.graphics_path_decls = Self::graphic_path_decls(&stripped);
            scan.graphics_paths = scan.graphics_path_decls.iter().flat_map(|(_, d)| d.clone()).collect();
        }
        if need_graphics {
            scan.graphics = Self::balanced_arg_captures_at(
                concat!(r"\\includegraphics\*?", figure_options!()),
                &stripped,
            )
            .into_iter()
            .map(|(at, name)| (name, Self::scope_at(&scan.graphics_path_decls, at)))
            .collect();
        }
        scan
    }

    /// Whether TeX runs a `\documentclass` of `source`: printed text such as
    /// `\begin{lstlisting}\documentclass{article}\end{lstlisting}` declares
    /// nothing. The first occurrence decides it with a lexer pass over the
    /// lines up to it, so a main file does not pay for the whole text.
    fn declares_documentclass(source: &str) -> bool {
        let Some(at) = source.find("\\documentclass") else {
            return false;
        };
        let line_end = source[at..].find('\n').map_or(source.len(), |n| at + n);
        scan_tex_directives(&language_core::blank_inert(&source[..line_end]), false).0
            || scan_tex_directives(&language_core::blank_inert(source), false).0
    }

    /// Captures `(start_offset, trimmed_group_body)` for every command matching
    /// `prefix_pattern` followed by a balanced `{...}` group.
    fn balanced_arg_captures_at(prefix_pattern: &'static str, text: &str) -> Vec<(usize, String)> {
        thread_local! {
            static CACHE: RefCell<HashMap<&'static str, regex::Regex>> =
                RefCell::new(HashMap::new());
        }
        CACHE.with(|cache| {
            let mut cache = cache.borrow_mut();
            let re = cache
                .entry(prefix_pattern)
                .or_insert_with(|| regex::Regex::new(prefix_pattern).unwrap());
            re.find_iter(text)
                .filter_map(|m| {
                    let (inner, _) = Self::group_at(text, m.end())?;
                    let body = text[inner].trim();
                    (!body.is_empty()).then(|| (m.start(), body.to_string()))
                })
                .collect()
        })
    }

    fn import_captures(text: &str) -> Vec<(usize, bool, String, String)> {
        thread_local! {
            static IMPORT_RE: regex::Regex = regex::Regex::new(
                r"\\(sub)?(?:import|includefrom|inputfrom)\b\*?\s*\{([^}]*)\}\s*\{([^}]+)\}"
            ).unwrap();
        }
        IMPORT_RE.with(|re| {
            re.captures_iter(text)
                .map(|c| {
                    let at = c.get(0).map_or(0, |m| m.start());
                    (at, c.get(1).is_some(), c[2].trim().to_string(), c[3].trim().to_string())
                })
                .collect()
        })
    }

    /// Keeps the disk parses whose file stamp is unchanged and the open
    /// parses whose text is unchanged, and installs `open_texts` — a
    /// debounced refresh re-parses only the files that changed.
    fn reuse_unchanged(&mut self, open_texts: HashMap<PathBuf, String>) {
        self.snapshots.retain(|file, (stamp, parsed, _)| match open_texts.get(file) {
            Some(text) => stamp.is_none() && parsed.source == *text,
            None => stamp.is_some() && *stamp == file_stamp(file),
        });
        self.open_texts = open_texts;
    }

    /// `captures` — every regex group-1 match, whitespace-trimmed.
    /// Patterns compile once per thread — `root_hint` calls this per file,
    /// so per-call `Regex::new` was O(files) compiles per resolve.
    fn captures(pattern: &'static str, text: &str) -> Vec<String> {
        Self::captures_at(pattern, text).into_iter().map(|(_, m)| m).collect()
    }

    /// `captures`, each with the offset of its whole match.
    fn captures_at(pattern: &'static str, text: &str) -> Vec<(usize, String)> {
        thread_local! {
            static CACHE: RefCell<HashMap<&'static str, regex::Regex>> =
                RefCell::new(HashMap::new());
        }
        CACHE.with(|cache| {
            let mut cache = cache.borrow_mut();
            let re = cache
                .entry(pattern)
                .or_insert_with(|| regex::Regex::new(pattern).unwrap());
            re.captures_iter(text)
                .filter_map(|c| Some((c.get(0)?.start(), c.get(1)?.as_str().trim().to_string())))
                .collect()
        })
    }

    fn root_hint(&mut self, url: &Path) -> Option<PathBuf> {
        let raw_source = self.snapshot(url)?.source.clone();
        let source = raw_source.strip_prefix('\u{feff}').unwrap_or(&raw_source);
        let mut hints =
            Self::captures(r"(?im)^\s*%\s*!\s*tex\s+root\s*=\s*(.+)$", source);
        hints.extend(Self::captures(
            r"\\documentclass\s*\[([^\]]+)\]\s*\{subfiles\}",
            source,
        ));
        let mut hint = hints.into_iter().next()?;
        if hint.len() >= 2 && hint.starts_with('"') && hint.ends_with('"') {
            hint = hint[1..hint.len() - 1].to_string();
        }
        let parent = url.parent()?;
        let has_tex_suffix = Path::new(&hint)
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| TEX_SUFFIXES.iter().any(|s| e.eq_ignore_ascii_case(s)));
        if has_tex_suffix {
            return Some(Self::canonical(&parent.join(&hint)));
        }
        let with_tex = parent.join(format!("{hint}.tex"));
        let as_written = parent.join(&hint);
        if is_readable_file(&with_tex) || !is_readable_file(&as_written) {
            Some(Self::canonical(&with_tex))
        } else {
            Some(Self::canonical(&as_written))
        }
    }

    fn declared_root(&mut self, url: &Path) -> Result<Option<PathBuf>, ResolutionError> {
        let mut file = Self::canonical(url);
        let mut seen: HashSet<PathBuf> = [file.clone()].into_iter().collect();
        let mut has_hint = false;
        while let Some(next) = self.root_hint(&file) {
            has_hint = true;
            if !is_readable_file(&next) {
                return Err(ResolutionError::InvalidRoot);
            }
            // A file whose `% !TeX root` names itself declares itself as root.
            if next == file {
                break;
            }
            if !seen.insert(next.clone()) {
                return Err(ResolutionError::InvalidRoot);
            }
            file = next;
        }
        Ok(has_hint.then_some(file))
    }

    fn is_main(&mut self, url: &Path) -> bool {
        if url
            .extension()
            .map(|e| !e.eq_ignore_ascii_case("tex"))
            .unwrap_or(true)
        {
            return false;
        }
        self.snapshot_entry(url)
            .map(|(_, _, scan)| scan.has_documentclass)
            .unwrap_or(false)
    }

    /// `directLinks` — include/bibliography targets of one file, resolved
    /// against the main document's directory first, then the including
    /// file's. Only existing files are returned, canonicalized.
    fn direct_links(&mut self, file: &Path, base: &Path, graphics_paths: Option<&[String]>) -> Vec<PathBuf> {
        self.direct_links_in(file, base, base, graphics_paths)
            .into_iter()
            .map(|(target, _)| target)
            .collect()
    }

    /// Like `direct_links`, returning `(canonical_target, import_dir)` so
    /// nested `\subimport` chains resolve relative to their enclosing import
    /// directory.
    fn direct_links_in(
        &mut self,
        file: &Path,
        base: &Path,
        current_import_dir: &Path,
        graphics_paths: Option<&[String]>,
    ) -> Vec<(PathBuf, PathBuf)> {
        let Some((_, parsed, scan)) = self.snapshot_entry(file) else {
            return Vec::new();
        };
        let mut links: Vec<(String, &'static str)> = parsed
            .includes
            .iter()
            .map(|i| (i.target.clone(), "tex"))
            .chain(scan.extra_links.iter().cloned())
            .collect();
        let import_links = scan.import_links.clone();
        let mut targets: Vec<(PathBuf, PathBuf)> = Vec::new();
        let lookup = [current_import_dir, base, file.parent().unwrap_or(base)];
        for (name, ext) in links.drain(..) {
            if let Some(target) = Self::named_target(&lookup, &name, ext) {
                if !targets.iter().any(|(t, _)| t == &target) {
                    targets.push((target, current_import_dir.to_path_buf()));
                }
            }
        }
        for (is_sub, dir, name) in import_links {
            let from = if is_sub { current_import_dir } else { base };
            let joined = Path::new(&dir).join(&name).to_string_lossy().into_owned();
            if let Some((origin, target)) = Self::named_target_with_origin(&[from, base], &joined, "tex") {
                let next_dir = lexical(&origin.join(&dir));
                if !targets.iter().any(|(t, _)| t == &target) {
                    targets.push((target, next_dir));
                }
            }
        }
        if let Some(graphics_paths) = graphics_paths {
            let Some((_, _, scan)) = self.snapshot_entry(file) else {
                return targets;
            };
            if !scan.graphics.is_empty() {
                let mut directories = vec![
                    current_import_dir.to_path_buf(),
                    base.to_path_buf(),
                    file.parent().unwrap_or(base).to_path_buf(),
                ];
                directories.extend(graphics_paths.iter().map(|p| base.join(p)));
                directories.extend(scan.graphics_paths.iter().map(|p| base.join(p)));
                for (name, _) in &scan.graphics {
                    if let Some(target) = Self::graphic_target(&directories, name) {
                        if !targets.iter().any(|(t, _)| t == &target) {
                            targets.push((target, current_import_dir.to_path_buf()));
                        }
                    }
                }
            }
        }
        targets
    }

    /// Collects every file reachable from `main` for a submission bundle:
    /// included `.tex` files (`\InputIfFileExists` ones too), files
    /// `\IfFileExists` tests, `\includegraphics`, `\includepdf` and
    /// `\includesvg` figures (resolving `\graphicspath`), listings the build
    /// reads verbatim, `.bib` files, and local `.sty`/`.cls`/`.bst` files
    /// referenced by the sources. Local styles and classes are sources too:
    /// their own dependencies are followed. Each file is named the way the
    /// build reads it, so a link keeps its own name.
    pub fn submission_inputs(&mut self, main: &Path) -> SubmissionInputs {
        self.submission_inputs_in(main.parent().unwrap_or(Path::new(".")), main)
    }

    /// `submission_inputs` for the project folder `root`: a file outside it
    /// does not ship.
    pub fn submission_inputs_in(&mut self, root: &Path, main: &Path) -> SubmissionInputs {
        let root = &Self::canonical(root);
        let (first, discovered) = self.submission_inputs_pass(root, main, &[], &[]);
        if discovered.0.is_empty() && discovered.1.is_empty() {
            return first;
        }
        // R15L-12: re-scan with all custom verbatim declarations collected
        // across main, styles, and chapters so no file leaks from a custom
        // verbatim environment declared in another file.
        self.submission_inputs_pass(root, main, &discovered.0, &discovered.1).0
    }

    fn submission_inputs_pass(
        &mut self,
        root: &Path,
        main: &Path,
        seeded_verbatim: &[String],
        seeded_examples: &[String],
    ) -> (SubmissionInputs, (Vec<String>, Vec<String>)) {
        let main = Self::canonical(main);
        let base = main.parent().unwrap_or(Path::new(".")).to_path_buf();
        let import = regex::Regex::new(
            r"\\(sub)?(?:import|includefrom|inputfrom)\b\*?\s*\{([^}]*)\}\s*\{([^}]+)\}",
        )
        .unwrap();
        let conditional = regex::Regex::new(r"\\(Input)?IfFileExists\s*\{([^}]*)\}").unwrap();
        // The primitive `\input name`; the parser reads only `\input{name}`.
        // A quoted part may hold spaces: `\input "space here.tex"`.
        let plain_input =
            regex::Regex::new(r#"\\input[ \t]+((?:"[^"\r\n]*"|[^\s{}%\\"])+)"#).unwrap();
        // Each source with the directories its names are looked up in. The
        // import package puts the import path first, then the importing
        // file's directories, so `dirs[0]` is the path `\subimport` extends.
        // A `tcblisting` body the build may run is a source of its own, with the
        // index of the one that shows it, so what it shows changes nothing there.
        let mut queue = vec![(main.clone(), vec![base.clone()], None::<(usize, String)>)];
        let mut seen = HashSet::from([(main.clone(), Self::canonical(&base))]);
        let mut sources: Vec<(PathBuf, Vec<PathBuf>, std::sync::Arc<SnapshotScan>, usize)> = Vec::new();
        // Every name a source is read by: two links to one file are two inputs.
        let mut source_names = vec![main.clone()];
        let mut checked: Vec<PathBuf> = Vec::new();
        let mut listings: Vec<PathBuf> = Vec::new();
        let mut bib_styles: Vec<PathBuf> = Vec::new();
        // Each `\graphicspath` declaration with the index of its source.
        let mut graphics_scopes: Vec<(usize, Vec<String>)> = Vec::new();
        let mut missing_inputs: Vec<String> = Vec::new();
        // The `\include` names `\includeonly` lets run, once main sets it.
        let mut includeonly: Option<Vec<String>> = None;
        let mut unreadable_sources: Vec<PathBuf> = Vec::new();
        let mut custom_verbatim: Vec<String> = seeded_verbatim.to_vec();
        let mut examples: Vec<String> = seeded_examples.to_vec();
        let mut example_bodies = String::new();
        // Pages `\includepdf`/`\includesvg` and `overpic` environments read,
        // looked up like figures: (index into `sources`, name, graphics scope,
        // optional extension — `None` uses `find_graphic`, and what `unresolved`
        // says when there is no such file — `None` reports a missing figure).
        let mut page_figures: Vec<(usize, String, Option<usize>, Option<&'static str>, Option<String>)> = Vec::new();
        let frames = regex::Regex::new(concat!(
            r"\\animategraphics", figure_options!(), r"\s*\{[^{}]*\}\s*\{([^{}]*)\}\s*\{([^{}]*)\}\s*\{([^{}]*)\}"
        ))
        .unwrap();
        let frame_step = regex::Regex::new(r"\bevery\s*=\s*\{?(\d+)").unwrap();
        // `\includestandalone` reads the source, or its built image in these
        // modes: (index into `sources`, name, graphics scope, source found).
        let standalone_mode = regex::Regex::new(
            r"\\(?:(?:usepackage|RequirePackage|includestandalone)\s*\[|standaloneconfig\s*\{|PassOptionsToPackage\s*\{)[^\[\]{}]*\bmode\s*=\s*\{?\s*(?:image|build)",
        )
        .unwrap();
        let mut standalones: Vec<(usize, String, Option<usize>, bool)> = Vec::new();
        let mut standalone_images = false;
        // Reads whose file only a build can name, each with the macro that holds
        // it and whether a style or class has it. The texts have the same mark.
        let mut dynamic: Vec<(String, Option<String>, bool)> = Vec::new();
        let mut texts: Vec<(String, bool)> = Vec::new();

        // `\jobname` is the main file's name. The paper's own `.bbl` stays as
        // written: the export picks and refreshes that one itself.
        let job = main.file_stem().unwrap_or_default().to_string_lossy().into_owned();
        let in_job = |name: &str| {
            if name.contains("\\jobname.bbl") { name.to_string() } else { name.replace("\\jobname", &job) }
        };

        while let Some((file, dirs, shown)) = queue.pop() {
            let mut lookup = dirs.clone();
            lookup.extend(file.parent().map(Path::to_path_buf));
            let Some((parsed, scan)) = self
                .snapshot_entry(&file)
                .map(|(_, parsed, scan)| (parsed.clone(), scan.clone()))
                .or_else(|| {
                    // A source in another encoding still names its files in ASCII.
                    let bytes = read_bytes_capped(&file, MAX_TEXT_BYTES).filter(|bytes| !bytes.contains(&0))?;
                    let text = source_text(bytes);
                    let parsed =
                        LanguageFileSnapshot::parse_structure(&index_source_id(&file), 0, &text, TeXDialect::Latex).ok()?;
                    let scan = Self::build_snapshot_scan(&parsed.source);
                    Some((std::sync::Arc::new(parsed), std::sync::Arc::new(scan)))
                })
            else {
                if !unreadable_sources.contains(&file) {
                    unreadable_sources.push(file);
                }
                continue;
            };
            let (parsed, scan) = match &shown {
                None => (parsed, scan),
                Some((_, body)) => {
                    let id = index_source_id(&file);
                    let Ok(parsed) = LanguageFileSnapshot::parse_structure(&id, 0, body, TeXDialect::Latex) else {
                        continue;
                    };
                    let scan = Self::build_snapshot_scan(&parsed.source);
                    (std::sync::Arc::new(parsed), std::sync::Arc::new(scan))
                }
            };
            // Navigation keeps all links; export scans only the active text
            // so existing private files inside `\iffalse ... \fi` never enter
            // the bundle or `latexpand` staging directory (R14L-04).
            let mut inactive = parsed.inactive_branches.clone();
            inactive.extend(Self::unread_ranges(
                &Self::blank_inert_with_custom_verbatim(
                    &Self::blank_inactive(&parsed.source, &inactive),
                    seeded_verbatim,
                ),
                &dirs,
                &lookup,
                root,
                file == main && shown.is_none(),
            ));
            let active_source = Self::blank_inactive(&parsed.source, &inactive);
            let active_scan = if inactive.is_empty() && seeded_verbatim.is_empty() {
                scan
            } else {
                std::sync::Arc::new(Self::build_snapshot_scan_with(&active_source, seeded_verbatim))
            };
            let is_style =
                file.extension().is_some_and(|e| e.eq_ignore_ascii_case("sty") || e.eq_ignore_ascii_case("cls"));
            let index = sources.len();
            let owner = shown.as_ref().map_or(index, |(owner, _)| *owner);
            sources.push((file.clone(), dirs.clone(), active_scan.clone(), owner));
            for (at, mut body) in Self::running_listings(&active_source, seeded_verbatim) {
                if let Some(scope) = Self::scope_at(&active_scan.graphics_path_decls, at) {
                    let paths = active_scan.graphics_path_decls[scope].1.join("}{");
                    body.insert_str(0, &format!("\\graphicspath{{{{{paths}}}}}\n"));
                }
                queue.push((file.clone(), dirs.clone(), Some((index, body))));
            }
            graphics_scopes.extend(
                active_scan
                    .graphics_path_decls
                    .iter()
                    .map(|(_, decl)| (owner, decl.clone())),
            );
            let mut push = |target: PathBuf, dirs: Vec<PathBuf>| {
                if !source_names.contains(&target) {
                    source_names.push(target.clone());
                }
                if seen.insert((Self::canonical(&target), Self::canonical(&dirs[0]))) {
                    queue.push((target, dirs, None));
                }
            };
            // The commands the build runs, at their offsets: no comment,
            // verbatim body, inline literal argument, or inactive `\iffalse`
            // branch names an exported file.
            let stripped = Self::blank_inert_with_custom_verbatim(&active_source, seeded_verbatim);
            if shown.is_none() {
                for env in Self::custom_verbatim_envs(&stripped, &mut examples) {
                    if !custom_verbatim.contains(&env) {
                        custom_verbatim.push(env);
                    }
                }
            }
            if includeonly.is_none() && shown.is_none() {
                includeonly = Self::captures(r"\\includeonly\s*\{([^}]*)\}", &stripped).pop().map(|list| {
                    list.split(',').map(Self::include_name).collect()
                });
            }
            // Where a use may not run, so the file it names may be absent.
            let mut unsure = Self::conditional_ranges(&stripped, &lookup);
            for env in seeded_examples {
                let end = format!("\\end{{{env}}}");
                for (at, _) in stripped.match_indices(&format!("{{{env}}}")) {
                    if !stripped[..at].trim_end_matches([' ', '\t']).ends_with("\\begin") {
                        continue;
                    }
                    let body = at..stripped[at..].find(&end).map_or(stripped.len(), |n| at + n);
                    example_bodies.push_str(&stripped[body.clone()]);
                    unsure.push(body);
                }
            }
            // A tcolorbox style or `\tcbset` may still make a listing only print.
            if shown.is_some() {
                unsure.push(0..stripped.len());
            }
            let runs = |at: usize| !unsure.iter().any(|r| r.contains(&at));
            let in_inactive = |at: usize| {
                inactive.iter().any(|r| {
                    let s = r.utf8_offset.max(0) as usize;
                    let e = r.end_utf8_offset().max(0) as usize;
                    at >= s && at < e
                })
            };
            // A file `\IfFileExists` tests may be absent on purpose.
            for found in conditional.captures_iter(&stripped) {
                if let Some(target) = Self::find_named(&lookup, &in_job(found[2].trim()), "tex") {
                    if found.get(1).is_some() {
                        push(target, dirs.clone());
                    } else {
                        checked.push(target);
                    }
                }
            }
            // A name built from a macro is only known after expansion.
            let is_absent = |name: &str| !name.contains(['#', '\\']);
            // Each use as (name, lookup directories, whether it must exist).
            let source = parsed.source.as_str();
            let mut required: Vec<(String, Vec<PathBuf>, bool)> = parsed
                .includes
                .iter()
                .filter_map(|inc| {
                    let at = inc.range.utf8_offset.max(0) as usize;
                    if in_inactive(at) || stripped.as_bytes().get(at) != Some(&b'\\') {
                        return None;
                    }
                    // `\includeonly` skips every other `\include`.
                    let skipped = source[at..].strip_prefix("\\include").is_some_and(|rest| {
                        !rest.starts_with(|c: char| c.is_ascii_alphabetic())
                            && includeonly
                                .as_ref()
                                .is_some_and(|only: &Vec<String>| !only.contains(&Self::include_name(&inc.target)))
                    });
                    Some((inc.target.clone(), dirs.clone(), runs(at) && !skipped))
                })
                .collect();
            // `\subfileinclude` runs `\include`, which `\includeonly` can skip.
            required.extend(
                Self::captures_at(r"\\subfileinclude\s*\{([^}]+)\}", &stripped)
                    .into_iter()
                    .map(|(at, name)| (name, dirs.clone(), runs(at) && includeonly.is_none())),
            );
            // standalone reads its files as graphicx does, so on `\graphicspath` too.
            let graphic_dirs: Vec<PathBuf> = lookup
                .iter()
                .cloned()
                .chain(graphics_scopes.iter().flat_map(|(_, paths)| paths).map(|path| base.join(path)))
                .collect();
            standalone_images |= standalone_mode.is_match(&stripped);
            for (at, name) in
                Self::balanced_arg_captures_at(concat!(r"\\includestandalone", figure_options!()), &stripped)
            {
                let found = Self::find_named(&graphic_dirs, &name, "tex");
                if found.is_some() || is_absent(&name) {
                    let scope = Self::scope_at(&active_scan.graphics_path_decls, at);
                    standalones.push((index, name, scope, found.is_some()));
                }
                if let Some(target) = found {
                    push(target, dirs.clone());
                }
            }
            for found in frames.captures_iter(&stripped) {
                let at = found.get(0).map_or(0, |m| m.start());
                let (name, first, last) = (found[1].trim(), found[2].trim(), found[3].trim());
                let scope = Self::scope_at(&active_scan.graphics_path_decls, at);
                // One file with a page per frame wins over numbered files.
                if Self::find_graphic(&graphic_dirs, name).is_some() {
                    page_figures.push((index, name.to_string(), scope, None, None));
                    continue;
                }
                let label = format!("\\animategraphics{{{name}}}{{{first}}}{{{last}}}");
                let step = frame_step.captures(&found[0]).and_then(|step| step[1].parse().ok()).unwrap_or(1).max(1);
                match (first.parse::<usize>(), last.parse::<usize>()) {
                    (Ok(from), Ok(to)) if is_absent(name) && from.abs_diff(to) < 10_000 => {
                        // The smaller number gives the leading zeros.
                        let width = if from > to { last.len() } else { first.len() };
                        for offset in (0..=from.abs_diff(to)).step_by(step) {
                            let frame = if from > to { from - offset } else { from + offset };
                            let label = Some(if runs(at) { label.clone() } else { String::new() });
                            page_figures.push((index, format!("{name}{frame:0width$}"), scope, None, label));
                        }
                    }
                    _ if runs(at) => dynamic.push((label, Self::enclosing_macro(&stripped, at), is_style)),
                    _ => {}
                }
            }
            // animate's timeline names files of its own.
            for (at, name) in Self::captures_at(
                r"\\(?:animategraphics|begin\s*\{animateinline\})\s*\[(?:[^\[\]{}]|\{[^{}]*\})*?\btimeline\s*=\s*\{?([^,\[\]{}]+)",
                &stripped,
            ) {
                let plain = in_job(&name);
                let ext = Path::new(&plain).extension().and_then(|e| e.to_str()).unwrap_or("");
                if let Some(target) = Self::find_named(&lookup, &plain, ext) {
                    checked.push(target);
                } else if runs(at) {
                    dynamic.push((format!("timeline={name}"), Self::enclosing_macro(&stripped, at), is_style));
                }
            }
            for (at, label, names) in Self::dynamic_readers(&stripped) {
                let ext = if Self::reads_database(&label) { "bib" } else { "tex" };
                let targets: Option<Vec<PathBuf>> =
                    names.iter().map(|name| Self::find_named(&lookup, &in_job(name), ext)).collect();
                if let Some(targets) = targets {
                    // The parser names no `\input{\jobname-x}`, so follow it here.
                    if ["\\input{", "\\include{"].iter().any(|command| label.starts_with(command)) {
                        targets.into_iter().for_each(|target| push(target, dirs.clone()));
                    } else {
                        checked.extend(targets);
                    }
                } else if runs(at) {
                    dynamic.push((label, Self::enclosing_macro(&stripped, at), is_style));
                }
            }
            let subfiles = Self::captures_at(r"\\subfile\s*\{([^}]+)\}", &stripped);
            let glsentries = Self::captures_at(r"\\loadglsentries(?:\s*\[[^\]]*\])?\s*\{([^}]+)\}", &stripped);
            let plain = plain_input
                .captures_iter(&stripped)
                .filter_map(|found| Some((found.get(0)?.start(), found.get(1)?.as_str().to_string())));
            required.extend(
                subfiles
                    .into_iter()
                    .chain(glsentries)
                    .chain(plain)
                    .map(|(at, name)| (name, dirs.clone(), runs(at))),
            );
            for found in import.captures_iter(&stripped) {
                let (path, name) = (in_job(found[2].trim()), found[3].trim());
                let path = Path::new(&path);
                let from = if found.get(1).is_some() { &dirs[0] } else { &base };
                // TeX itself stops at 15 nested files.
                if dirs.len() < 15 {
                    let path_dir = lexical(&from.join(path));
                    let dirs = std::iter::once(path_dir)
                        .chain(dirs.iter().cloned())
                        .collect();
                    let at = found.get(0).map_or(0, |m| m.start());
                    required.push((path.join(name).to_string_lossy().into_owned(), dirs, runs(at)));
                }
            }
            for (name, dirs, must) in required {
                if let Some(target) = Self::find_named(&lookup, &in_job(&name), "tex") {
                    push(target, dirs);
                } else if must && is_absent(&name) {
                    let name = Self::tex_file_name(&name);
                    if !missing_inputs.contains(&name) {
                        missing_inputs.push(name);
                    }
                }
            }
            // Files the build reads verbatim. `\IfFileExists` opens them, so a
            // name without a TeX suffix is tried with `.tex` first; minted
            // hands the name to Pygments as written.
            for (pattern, ext) in [
                (concat!(r"\\lstinputlisting", listing_options!(), r"\s*\{([^}]+)\}"), "tex"),
                (concat!(r"\\(?:verbatiminput|[BL]?VerbatimInput)\*?", listing_options!(), r"\s*\{([^}]+)\}"), "tex"),
                (concat!(r"\\inputminted", listing_options!(), r"\s*\{[^}]*\}\s*\{([^}]+)\}"), ""),
            ] {
                for (at, name) in Self::captures_at(pattern, &stripped) {
                    let ext = if ext.is_empty() {
                        Path::new(&name).extension().and_then(|e| e.to_str()).unwrap_or("")
                    } else {
                        ext
                    };
                    if let Some(target) = Self::find_named(&lookup, &in_job(&name), ext) {
                        listings.push(target.clone());
                        checked.push(target);
                    } else if runs(at) && is_absent(&name) {
                        let name = Self::tex_file_name(&name);
                        if !missing_inputs.contains(&name) {
                            missing_inputs.push(name);
                        }
                    }
                }
            }
            // A local biblatex style: `style=foo` loads foo.bbx and foo.cbx.
            // One TeX's tree has is not a project file, so none is missing.
            for options in Self::captures(r"\\usepackage\s*\[([^\]]*)\]\s*\{biblatex\}", &stripped) {
                for option in options.split(',') {
                    let Some((key, style)) = option.split_once('=') else { continue };
                    let exts: &[&str] = match key.trim() {
                        "style" => &["bbx", "cbx"],
                        "bibstyle" => &["bbx"],
                        "citestyle" => &["cbx"],
                        _ => continue,
                    };
                    for ext in exts {
                        checked.extend(Self::find_named(&lookup, &format!("{}.{ext}", style.trim()), ext));
                    }
                }
            }
            for (pattern, ext) in [
                (concat!(r"\\includepdf", figure_options!()), Some("pdf")),
                (concat!(r"\\includesvg", figure_options!()), Some("svg")),
                (concat!(r"\\begin\s*\{overpic\}", figure_options!()), None),
                (concat!(addplot!(), "graphics", figure_options!()), None),
            ] {
                page_figures.extend(Self::balanced_arg_captures_at(pattern, &stripped).into_iter().map(|(at, name)| {
                    (index, name, Self::scope_at(&active_scan.graphics_path_decls, at), ext, None)
                }));
            }
            // Data files read by pgfplotstable, csvsimple, pgfplots and
            // datatool commands. An `\addplot table` with a line break or a
            // `\` in its braces holds the data itself, or a macro (R12M-25).
            for pattern in [
                r"\\pgfplotstable(?:typeset|read)\*?(?:\s*\[[^\]]*\])?\s*\{([^}]+)\}",
                r"\\csv(?:autotabular|reader)\*?(?:\s*\[[^\]]*\])?\s*\{([^}]+)\}",
                concat!(addplot!(), "(?:table|file)", plot_options!(), r"\s*(?:from\s*)?\{([^{}\\\r\n]+)\}"),
                concat!(r"\\DTLload(?:raw)?db", plot_options!(), r"\s*\{[^{}]*\}\s*\{([^{}]+)\}"),
            ] {
                for name in Self::captures(pattern, &stripped) {
                    let ext = Path::new(&name).extension().and_then(|e| e.to_str()).unwrap_or("");
                    if let Some(target) = Self::find_named(&lookup, &name, ext) {
                        checked.push(target);
                    }
                }
            }
            for (pattern, ext) in [
                (r"\\(?:usepackage|RequirePackage(?:WithOptions)?)(?:\s*\[[^\]]*\])?\s*\{([^}]+)\}", "sty"),
                (r"\\(?:documentclass|LoadClass(?:WithOptions)?)(?:\s*\[[^\]]*\])?\s*\{([^}]+)\}", "cls"),
                (r"\\bibliographystyle\s*\{([^}]+)\}", "bst"),
            ] {
                for group in Self::captures(pattern, &stripped) {
                    for name in group.split(',').map(str::trim) {
                        let Some(target) = Self::find_named(&lookup, name, ext) else {
                            continue;
                        };
                        if ext == "bst" {
                            bib_styles.push(target);
                        } else {
                            push(target, dirs.clone());
                        }
                    }
                }
            }
            texts.push((stripped, is_style));
        }
        for (index, name, scope, found) in standalones {
            if !found || standalone_images {
                page_figures.push((index, name, scope, None, found.then(String::new)));
            }
        }
        let aliases: Vec<(String, String)> = {
            let copy = regex::Regex::new(r"\\let\s*\\([A-Za-z@]+)\s*=?\s*\\([A-Za-z@]+)").unwrap();
            texts
                .iter()
                .flat_map(|(text, _)| copy.captures_iter(text).map(|c| (c[1].to_string(), c[2].to_string())))
                .collect()
        };
        // A macro no source uses, itself or by a `\let` copy, reads nothing.
        // A package reads its own parts in TeX's tree this way (`\input{size1\@ptsize.clo}`), so in a style only a
        // name with a folder, or a macro the paper itself uses, is the project's.
        let mut unresolved: Vec<String> = Vec::new();
        for (label, holder, in_style) in dynamic {
            let own = !in_style || label.contains('/') && !label.contains('@');
            let used = holder.map_or(own, |name| {
                let mut names = vec![name];
                let mut next = 0;
                while let Some(name) = names.get(next).cloned() {
                    if texts.iter().any(|(text, is_style)| (own || !is_style) && Self::uses_macro(text, &name)) {
                        return true;
                    }
                    for (alias, target) in &aliases {
                        if *target == name && !names.contains(alias) {
                            names.push(alias.clone());
                        }
                    }
                    next += 1;
                }
                false
            });
            if used && !unresolved.contains(&label) {
                unresolved.push(label);
            }
        }

        let mut files: Vec<PathBuf> = Vec::new();
        let mut file_set: HashSet<PathBuf> = HashSet::new();
        let mut missing_figures: Vec<String> = Vec::new();
        let mut push_file = |p: PathBuf| {
            if file_set.insert(p.clone()) {
                files.push(p);
            }
        };
        source_names
            .iter()
            .cloned()
            .chain(bib_styles)
            .chain(checked)
            .for_each(&mut push_file);

        // The `\graphicspath` in force where a figure is read: the one before
        // it in its own file, unless an input between them set another, so
        // each declaration of another file is tried too. With none before
        // it, the order of expansion decides, so each one is tried: every
        // file a build could pick ships.
        let unscoped = Vec::new();
        for (index, (file, dirs, scan, owner)) in sources.iter().enumerate() {
            let parent = file.parent().unwrap_or(&base);
            for (name, ext) in &scan.extra_links {
                if !ext.eq_ignore_ascii_case("tex") {
                    if let Some(target) = Self::find_named(&[base.as_path(), parent], name, ext) {
                        push_file(target);
                    }
                }
            }
            // `\includegraphics{#1}` in a style defines a macro; it names no figure.
            let is_style = file
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("sty") || e.eq_ignore_ascii_case("cls"));
            let figures = scan.graphics.iter().map(|(name, scope)| (name, *scope, None, None)).chain(
                page_figures
                    .iter()
                    .filter(|(source, ..)| *source == index)
                    .map(|(_, name, scope, ext, label)| (name, *scope, *ext, label.as_ref())),
            );
            for (name, scope, ext, label) in figures {
                let find = |directories: &[PathBuf]| match ext {
                    Some(ext) => Self::find_named(directories, name, ext),
                    None => Self::find_graphic(directories, name),
                };
                let mut scopes: Vec<&Vec<String>> = match scope {
                    Some(own) => std::iter::once(&scan.graphics_path_decls[own].1)
                        .chain(graphics_scopes.iter().filter(|(source, _)| source != owner).map(|(_, d)| d))
                        .collect(),
                    None => graphics_scopes.iter().map(|(_, d)| d).collect(),
                };
                if scopes.is_empty() {
                    scopes.push(&unscoped);
                }
                let mut found = false;
                for scope in scopes {
                    let directories: Vec<PathBuf> =
                        dirs.iter().cloned().chain(scope.iter().map(|p| base.join(p))).collect();
                    if let Some(target) = find(&directories) {
                        push_file(target);
                        found = true;
                    }
                }
                // The including file's own directory is not on graphicx's
                // path: a last resort only when the build's path has nothing,
                // so a namesake there with an earlier suffix never wins.
                if !found {
                    if let Some(target) = find(&[parent.to_path_buf()]) {
                        push_file(target);
                        found = true;
                    }
                }
                if let Some(label) = label {
                    if !found && !label.is_empty() && !unresolved.contains(label) {
                        unresolved.push(label.clone());
                    }
                } else if !found
                    && *owner == index
                    && !missing_figures.contains(name)
                    && !example_bodies.contains(&format!("{{{name}}}"))
                    && !(is_style && name.contains(['#', '\\']))
                {
                    missing_figures.push(name.clone());
                }
            }
        }

        (
            SubmissionInputs {
                files,
                sources: source_names,
                listings,
                unflattened: Vec::new(),
                missing_figures,
                missing_inputs,
                unresolved,
                unreadable_sources,
            },
            (custom_verbatim, examples),
        )
    }

    /// The first readable `name` in `directories`, canonical, trying the
    /// image extensions the build accepts, in order and each across every
    /// directory, unless `name` already ends in one.
    fn graphic_target(directories: &[PathBuf], name: &str) -> Option<PathBuf> {
        Self::find_graphic(directories, name).map(|p| Self::canonical(&p))
    }

    /// `graphic_target`, named the way the build reads it.
    fn find_graphic(directories: &[PathBuf], name: &str) -> Option<PathBuf> {
        const EXTS: [&str; 12] = [
            "pdf", "png", "jpg", "jpeg", "eps", "svg",
            "PDF", "PNG", "JPG", "JPEG", "EPS", "SVG",
        ];
        // TeX drops quotes (`"my fig"`) and inner braces (`{fig.v1}.png`)
        // when resolving graphic filenames.
        let clean = Self::tex_graphic_name(name);
        if clean.is_empty() {
            return None;
        }
        let known = Path::new(&clean)
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| EXTS.iter().any(|ext| e.eq_ignore_ascii_case(ext)));
        let names: Vec<String> = if known {
            vec![clean]
        } else {
            EXTS.iter()
                .map(|ext| format!("{clean}.{ext}"))
                .chain(std::iter::once(clean.clone()))
                .collect()
        };
        // graphicx tries each suffix across the whole search path before the next one.
        names.iter().flat_map(|name| directories.iter().map(move |dir| dir.join(name)))
            .find(|p| is_readable_file(p))
            .map(|p| Self::read_as(&p))
    }

    fn tex_graphic_name(name: &str) -> String {
        name.trim().replace(['"', '{', '}'], "")
    }

    /// `found`, a joined lookup path, with `.` and `..` resolved by name
    /// unless a `..` after a link leads elsewhere: then the file itself.
    fn read_as(found: &Path) -> PathBuf {
        let named = lexical(found);
        if found
            .components()
            .any(|c| c == std::path::Component::ParentDir)
            && Self::canonical(&named) != Self::canonical(found)
        {
            return Self::canonical(found);
        }
        named
    }

    /// The canonical file `name` in `file` names. TeX resolves nested \input
    /// paths from the main document's working directory `base`; subfiles can
    /// also use local paths.
    fn link_target(file: &Path, base: &Path, name: &str, ext: &str) -> Option<PathBuf> {
        Self::named_target(&[base, file.parent().unwrap_or(base)], name, ext)
    }

    /// Replaces inactive `\iffalse ... \fi` spans with spaces (preserving line
    /// breaks) so byte offsets stay aligned while export scans ignore them.
    fn blank_inactive<'a>(
        source: &'a str,
        ranges: &[language_core::SourceRange],
    ) -> std::borrow::Cow<'a, str> {
        if ranges.is_empty() {
            return std::borrow::Cow::Borrowed(source);
        }
        let mut bytes = source.as_bytes().to_vec();
        for range in ranges {
            let start = (range.utf8_offset.max(0) as usize).min(bytes.len());
            let end = (range.end_utf8_offset().max(0) as usize).min(bytes.len());
            if start < end {
                for b in &mut bytes[start..end] {
                    if !matches!(*b, b'\n' | b'\r') {
                        *b = b' ';
                    }
                }
            }
        }
        std::borrow::Cow::Owned(
            String::from_utf8(bytes)
                .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned()),
        )
    }

    /// The canonical first `name` in `directories`. Unless `name` already ends
    /// in a known suffix for `ext` (kpathsea's TeX suffixes for `"tex"`, or
    /// `.ext` otherwise), tries `name.ext` before `name` so dotted stems like
    /// `sections/3.1` find `sections/3.1.tex` while `figs/plot.tikz` still
    /// resolves.
    fn named_target<P: AsRef<Path>>(directories: &[P], name: &str, ext: &str) -> Option<PathBuf> {
        Self::find_named(directories, name, ext).map(|p| Self::canonical(&p))
    }

    /// Like `named_target`, also returning the directory from `directories`
    /// that actually resolved `name`.
    fn named_target_with_origin<P: AsRef<Path>>(
        directories: &[P],
        name: &str,
        ext: &str,
    ) -> Option<(PathBuf, PathBuf)> {
        Self::find_named_with_origin(directories, name, ext)
            .map(|(origin, found)| (origin, Self::canonical(&found)))
    }

    /// `named_target`, named the way the build reads it.
    fn find_named<P: AsRef<Path>>(directories: &[P], name: &str, ext: &str) -> Option<PathBuf> {
        Self::find_named_with_origin(directories, name, ext).map(|(_, found)| found)
    }

    fn find_named_with_origin<P: AsRef<Path>>(
        directories: &[P],
        name: &str,
        ext: &str,
    ) -> Option<(PathBuf, PathBuf)> {
        let name = &Self::tex_file_name(name);
        let raw = Path::new(name);
        if name.is_empty()
            || raw.is_absolute()
            || raw.has_root()
            || matches!(raw.components().next(), Some(std::path::Component::Prefix(_)))
        {
            return None;
        }
        let has_ext = raw
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| {
                if ext.eq_ignore_ascii_case("tex") {
                    TEX_SUFFIXES.iter().any(|s| e.eq_ignore_ascii_case(s))
                } else {
                    e.eq_ignore_ascii_case(ext)
                }
            });
        let names: Vec<String> = if has_ext {
            vec![name.to_string()]
        } else {
            vec![format!("{name}.{ext}"), name.to_string()]
        };
        names
            .iter()
            .flat_map(|name| {
                directories
                    .iter()
                    .map(move |dir| (dir.as_ref().to_path_buf(), dir.as_ref().join(name)))
            })
            .find(|(_, p)| is_readable_file(p))
            .map(|(origin, p)| (origin, Self::read_as(&p)))
    }

    /// An `\include` name as `\includeonly` compares it.
    fn include_name(name: &str) -> String {
        let name = Self::tex_file_name(name.trim());
        name.strip_suffix(".tex").unwrap_or(&name).to_string()
    }

    /// The ranges of the blanked `source` the build of this project never
    /// reads: the `no` branch of `\IfFileExists{f}{yes}{no}` when TeX finds
    /// `f` in `dirs`, the folders it searches (never the including file's own
    /// one), the `yes` branch when `f` is a `./` or `../` name absent from
    /// `lookup`, those folders and the file's own one, where `\subfile` looks,
    /// and in the main file all after the `\end{document}` that ends it.
    fn unread_ranges(source: &str, dirs: &[PathBuf], lookup: &[PathBuf], root: &Path, is_main: bool) -> Vec<language_core::SourceRange> {
        let mut ranges = Vec::new();
        for (at, name) in Self::captures_at(r"\\(?:Input)?IfFileExists\s*\{([^}]*)\}", source) {
            // A link may lead out of the project; then the file does not ship.
            let found = Self::find_named(dirs, &name, "tex");
            let ships = found.as_ref().is_some_and(|found| Self::canonical(found).starts_with(root));
            let absent = Self::find_named(lookup, &name, "tex").is_none()
                && (name.starts_with("./") || name.starts_with("../"))
                && !name.contains(['#', '\\']);
            if !ships && !absent {
                continue;
            }
            let after = source[at..].find('}').map_or(source.len(), |n| at + n + 1);
            let Some((yes, after)) = Self::group_at(source, after) else { continue };
            ranges.extend(if absent { Some(yes) } else { Self::group_at(source, after).map(|(no, _)| no) });
        }
        if is_main {
            ranges.extend(Self::document_end(source).map(|end| end..source.len()));
        }
        ranges
            .into_iter()
            .filter_map(|r| language_core::SourceRange::new(r.start as i64, r.len() as i64).ok())
            .filter(|r| r.utf8_length > 0)
            .collect()
    }

    /// The body of each `tcblisting` in `source` that may also run, with the
    /// offset of its `\begin`. Only `listing only` just prints it.
    fn running_listings(source: &str, extra_verbatim: &[String]) -> Vec<(usize, String)> {
        const END: &str = "\\end{tcblisting}";
        let mut bodies = Vec::new();
        if !source.contains("{tcblisting}") {
            return bodies;
        }
        let begin = regex::Regex::new(r"\\begin[ \t]*\{tcblisting\}").unwrap();
        // The text since the last listing: does it print or comment out this one?
        let mut from = 0;
        for found in begin.find_iter(source) {
            if found.start() < from {
                continue;
            }
            let before = format!("{}\\begin", &source[from..found.start()]);
            if !Self::blank_inert_with_custom_verbatim(&before, extra_verbatim).ends_with("\\begin") {
                continue;
            }
            let end = source[found.end()..].find(END).map_or(source.len(), |n| found.end() + n);
            from = (end + END.len()).min(source.len());
            let inside = &source[found.end()..end];
            let blanked = language_core::blank_inert(inside);
            if let Some((options, body)) = Self::group_at(&blanked, 0) {
                if !blanked[options].contains("listing only") {
                    bodies.push((found.start(), inside[body..].to_string()));
                }
            }
        }
        bodies
    }

    /// The commands of the blanked `source` that read a file whose name holds a
    /// macro or an argument, each as (offset, command and names, files).
    fn dynamic_readers(source: &str) -> Vec<(usize, String, Vec<String>)> {
        thread_local! {
            static READERS: Vec<(regex::Regex, usize, bool)> = [
                (r"\\(?:input|include|subfile|subfileinclude)\b", 1, false),
                (r"\\(?:sub)?(?:import|includefrom|inputfrom)\b\*?", 2, false),
                (
                    concat!(
                        r"\\(?:loadglsentries|lstinputlisting|includestandalone|(?:verbatiminput|[BL]?VerbatimInput)\*?)",
                        listing_options!()
                    ),
                    1,
                    false,
                ),
                (concat!(r"\\inputminted", listing_options!(), r"\s*\{[^{}]*\}"), 1, false),
                (r"\\(?:bibliography\b|addbibresource\b(?:\s*\[[^\]]*\])?)", 1, false),
                (r"\\(?:pgfplotstable(?:typeset|read)|csv(?:autotabular|reader))\*?(?:\s*\[[^\]]*\])?", 1, true),
                (concat!(addplot!(), "(?:table|file)", plot_options!(), r"(?:\s*from)?"), 1, true),
                (concat!(r"\\DTLload(?:raw)?db", plot_options!(), r"\s*\{[^{}]*\}"), 1, true),
            ]
            .into_iter()
            .map(|(pattern, groups, data)| (regex::Regex::new(pattern).unwrap(), groups, data))
            .collect();
            // The primitive: `\input\file`, `\input \dir/a`.
            static PLAIN: regex::Regex =
                regex::Regex::new(r#"\\input((?:[ \t]+[^\s{}%"]|[\\#])[^\s{}%"]*)"#).unwrap();
        }
        let is_dynamic = |name: &str| name.contains(['#', '\\']);
        let mut reads = Vec::new();
        READERS.with(|readers| {
            for (reader, groups, data) in readers {
                for found in reader.find_iter(source) {
                    let word = found.as_str()[1..].find(|c: char| !c.is_ascii_alphabetic()).map_or(found.len(), |n| n + 1);
                    let mut label = found.as_str()[..word].to_string();
                    let (mut end, mut names) = (found.end(), String::new());
                    for _ in 0..*groups {
                        let Some((inner, after)) = Self::group_at(source, end) else { break };
                        names.push_str(source[inner.clone()].trim());
                        label.push_str(&format!("{{{}}}", source[inner].trim()));
                        end = after;
                    }
                    // These also take the data itself, or a table a macro holds.
                    let is_path = !names.contains("\\\\")
                        && !names.contains(char::is_whitespace)
                        && names.contains(['/', '.', '#']);
                    if is_dynamic(&names) && (!data || is_path) {
                        // An `\import` folder ends in `/`; `\bibliography` takes a list.
                        let files = if Self::reads_database(&label) {
                            names.split(',').map(|name| name.trim().to_string()).collect()
                        } else {
                            vec![names]
                        };
                        reads.push((found.start(), label, files));
                    }
                }
            }
        });
        PLAIN.with(|plain| {
            for found in plain.captures_iter(source) {
                let at = found.get(0).map_or(0, |m| m.start());
                if is_dynamic(&found[1]) && !Self::is_only_named(source, at) {
                    reads.push((at, format!("\\input {}", found[1].trim()), vec![found[1].trim().to_string()]));
                }
            }
        });
        reads
    }

    /// Whether `label`, one of `unresolved`, reads a bibliography database.
    pub(crate) fn reads_database(label: &str) -> bool {
        label.starts_with("\\bibliography{") || label.starts_with("\\addbibresource{")
    }

    /// Whether the control word at `at` is only defined, copied or compared there.
    fn is_only_named(source: &str, at: usize) -> bool {
        thread_local! {
            static NAMES: regex::Regex = regex::Regex::new(
                r"\\(?:(?:let|ifx)\s*(?:\\[A-Za-z@]+\s*=?)?|[egx]?def|(?:re)?newcommand\*?|providecommand\*?|DeclareRobustCommand\*?|(?:New|Renew|Provide|Declare)DocumentCommand|string|noexpand)\s*\{?\s*$"
            ).unwrap();
        }
        let line = source[..at].rfind('\n').map_or(0, |n| n + 1);
        NAMES.with(|names| names.is_match(&source[line..at]))
    }

    /// The macro whose definition holds the offset `at`.
    fn enclosing_macro(source: &str, at: usize) -> Option<String> {
        thread_local! {
            static DEFINITION: regex::Regex = regex::Regex::new(
                r"\\(?:(?:re)?newcommand|providecommand|DeclareRobustCommand|((?:New|Renew|Provide|Declare)DocumentCommand)|([egx]?def))\b\*?\s*(?:\{\s*)?\\([A-Za-z@]+)(?:\s*\})?(?:\s*\[(?:[^\[\]{}]|\{[^{}]*\})*\])*"
            ).unwrap();
        }
        DEFINITION.with(|definition| {
            let mut holder = None;
            for found in definition.captures_iter(&source[..at]) {
                let mut open = found.get(0).map_or(0, |m| m.end());
                // The body follows a `\def`'s argument text or a `{specification}`.
                if found.get(2).is_some() {
                    open += source[open..].find('{').unwrap_or(0);
                } else if found.get(1).is_some() {
                    open = Self::group_at(source, open).map_or(open, |(_, after)| after);
                }
                if Self::group_at(source, open).is_some_and(|(body, _)| body.contains(&at)) {
                    holder = Some(found[3].to_string());
                }
            }
            holder
        })
    }

    /// Whether `source` runs the macro `name` anywhere.
    fn uses_macro(source: &str, name: &str) -> bool {
        source.match_indices(&format!("\\{name}")).any(|(at, word)| {
            !source[at + word.len()..].starts_with(|c: char| c.is_ascii_alphabetic() || c == '@')
                && !Self::is_only_named(source, at)
        })
    }

    /// The offset after the `\end{document}` that ends the blanked `source`.
    /// The first that surely runs: outside braces, conditionals and other
    /// environments, with nothing after it on its line. Else the last one
    /// outside braces, so that an early end inside a conditional hides
    /// nothing; none when the braces do not balance, as after printed text
    /// the scan does not know.
    fn document_end(source: &str) -> Option<usize> {
        // `\let`, `\ifdefined`, `\ifx` and etoolbox's `\ifdef` only name the
        // conditional after them: it opens nothing.
        let mark = regex::Regex::new(concat!(
            r"^\\(?:(begin|end)\s*\{([^{}]*)\}|newif\s*\\[A-Za-z@]+",
            r"|let\s*(?:\\csname[^{}\r\n]*?\\endcsname|\\[A-Za-z@]+)(?:\s*=?\s*\\(?:if|fi)[A-Za-z@]*)?",
            r"|if(?:un)?def(?:empty|void|macro|param|prefix|protected|ltxprotect|string|strequal|equal|counter|length|dimen)?\s*\\if[A-Za-z@]*",
            r"|(ifdefined)\s*\\[A-Za-z@]+",
            r"|(ifx)\s*(?:\\csname[^{}\r\n]*?\\endcsname|\\[A-Za-z@]+)(?:\s*\\(?:if|fi)[A-Za-z@]*)?",
            r"|([A-Za-z@]+))",
        ))
        .unwrap();
        // What etoolbox's tests take: names, then groups. A conditional of the
        // same name, which a local package may declare, has none after it.
        let branches = regex::Regex::new(
            r"^(?:\s*\\[A-Za-z@]+)*\s*\{(?:\\(?s:.)|[^{}\\]|\{(?:\\(?s:.)|[^{}\\]|\{(?:\\(?s:.)|[^{}\\])*\})*\})*\}\s*\{"
        )
        .unwrap();
        let bytes = source.as_bytes();
        let (mut depth, mut begun, mut end, mut at) = (0usize, false, None, 0);
        // Conditionals open here, and the environments outside them.
        let (mut ifs, mut open) = (0usize, Vec::new());
        while at < bytes.len() {
            match bytes[at] {
                b'\\' => {
                    if let Some(found) = mark.captures(&source[at..]).filter(|_| depth == 0) {
                        at += found[0].len();
                        let name = found.get(2).map_or("", |name| name.as_str());
                        match found.get(1).map(|word| word.as_str()) {
                            Some("begin") => {
                                begun |= name == "document";
                                if ifs == 0 {
                                    open.push(name);
                                }
                            }
                            Some(_) => {
                                if name == "document" && begun {
                                    end = Some(at);
                                    let rest = source[at..].split(['\n', '\r']).next().unwrap_or("");
                                    if ifs == 0 && open == ["document"] && rest.trim().is_empty() {
                                        return end;
                                    }
                                }
                                // The paper itself stays open: this end was printed or may not run.
                                if ifs == 0 && open != ["document"] && open.last() == Some(&name) {
                                    open.pop();
                                }
                            }
                            None => match found.get(3).or(found.get(4)).or(found.get(5)).map_or("", |word| word.as_str()) {
                                "fi" => ifs = ifs.saturating_sub(1),
                                // `\iff` is a symbol, `\ifthenelse{…}{…}{…}` has no `\fi`.
                                word if (matches!(
                                    word,
                                    "iff" | "ifthenelse" | "iftoggle" | "ifbool" | "ifblank" | "ifstrempty" | "ifstrequal"
                                ) || ETOOLBOX_TESTS.contains(&word) && branches.is_match(&source[at..]))
                                    && !source.match_indices(&format!("\\{word}")).any(|(at, _)| {
                                        let before = source[..at].trim_end();
                                        before.ends_with("\\newif") || before.ends_with("\\let")
                                    }) => {}
                                word if word.starts_with("if") => ifs += 1,
                                _ => {}
                            },
                        }
                        continue;
                    }
                    at += 1; // an escaped `\{`, or the second `\` of a line break
                }
                b'{' => depth += 1,
                b'}' => depth = depth.saturating_sub(1),
                _ => {}
            }
            at += 1;
        }
        end.filter(|_| depth == 0)
    }

    /// The ranges of the blanked `source` whose commands may not run: an
    /// `\iffalse` branch, and each branch of `\IfFileExists{f}{yes}{no}` and
    /// `\InputIfFileExists` but `yes` when `f` is a project file (one
    /// found only in TeX's tree is not known here).
    ///
    /// shortcut: a conditional is any control word that starts with `if`
    /// but `\ifthenelse`; `\newif\ifdraft` counts as one. Upgrade to a
    /// real conditional tracker if a paper trips on it.
    fn conditional_ranges<P: AsRef<Path>>(source: &str, lookup: &[P]) -> Vec<std::ops::Range<usize>> {
        let mut ranges = Vec::new();
        for (at, name) in Self::captures_at(r"\\(?:Input)?IfFileExists\s*\{([^}]*)\}", source) {
            let after = source[at..].find('}').map_or(source.len(), |n| at + n + 1);
            let Some((yes, after)) = Self::group_at(source, after) else { continue };
            let no = Self::group_at(source, after).map(|(no, _)| no);
            if Self::find_named(lookup, &name, "tex").is_none() {
                ranges.push(yes);
            }
            ranges.extend(no);
        }
        let words = regex::Regex::new(r"\\([A-Za-z]+)").unwrap();
        for start in words.find_iter(source).filter(|m| m.as_str() == "\\iffalse").map(|m| m.start()) {
            let mut depth = 0usize;
            let mut end = source.len();
            for word in words.captures_iter(&source[start + 8..]) {
                let (whole, name) = (word.get(0).unwrap(), &word[1]);
                match name {
                    "fi" | "else" | "or" if depth == 0 => {
                        end = start + 8 + whole.start();
                        break;
                    }
                    "fi" => depth -= 1,
                    _ if name.starts_with("if") && name != "ifthenelse" => depth += 1,
                    _ => {}
                }
            }
            ranges.push(start..end);
        }
        ranges
    }

    /// The `{…}` group at `at` past blanks: its inside and the offset after it.
    fn group_at(source: &str, at: usize) -> Option<(std::ops::Range<usize>, usize)> {
        let bytes = source.as_bytes();
        let open = at + bytes[at..].iter().position(|b| !b.is_ascii_whitespace())?;
        if bytes[open] != b'{' {
            return None;
        }
        let mut depth = 0usize;
        let mut p = open;
        while p < bytes.len() {
            match bytes[p] {
                b'\\' => p += 1,
                b'{' => depth += 1,
                b'}' => {
                    depth -= 1;
                    if depth == 0 {
                        return Some((open + 1..p, p + 1));
                    }
                }
                _ => {}
            }
            p += 1;
        }
        None
    }

    /// The file a TeX name reads: TeX drops its quotes, which only let a
    /// space into the name (`"space here".tex`).
    pub(crate) fn tex_file_name(name: &str) -> String {
        name.replace('"', "")
    }

    /// Each `\graphicspath` declaration of `source` with its offset.
    fn graphic_path_decls(source: &str) -> Vec<(usize, Vec<String>)> {
        Self::captures_at(r"\\graphicspath\s*\{((?:\s*\{[^}]*\}\s*)*)\}", source)
            .into_iter()
            .map(|(at, group)| (at, Self::captures(r"\{([^}]+)\}", &group)))
            .collect()
    }

    /// The index of the last of `decls` before `at`: the one in force there
    /// when nothing between them sets another.
    fn scope_at(decls: &[(usize, Vec<String>)], at: usize) -> Option<usize> {
        decls.iter().rposition(|(decl, _)| *decl < at)
    }

    pub fn document_project(&mut self, active: Option<&Path>, main: Option<&Path>, root: Option<&Path>, files: &[PathBuf]) -> project_feature::DocumentProject {
        let (Some(active), Some(root)) = (active, root) else { return Default::default() };
        let markdown = active.extension().map(|e| e.eq_ignore_ascii_case("md") || e.eq_ignore_ascii_case("markdown")).unwrap_or(false);
        let main = Self::canonical(if markdown { active } else { main.unwrap_or(active) });
        let base = main.parent().unwrap_or(root);
        let relative = |p: &Path| p.strip_prefix(root).ok().map(|p| p.to_string_lossy().replace('\\', "/"));
        let Some(main_path) = relative(&main) else { return Default::default() };
        let paths: Vec<_> = files.iter().filter_map(|p| relative(p)).collect();
        // Avoid calling `std::fs::canonicalize` on every project file on every
        // switch/refresh; match direct paths first and lazily canonicalize
        // `files` only if a resolved link target misses (e.g. a symlinked file).
        let canon_root = Self::canonical(root);
        let available_direct: HashSet<&Path> = files.iter().map(PathBuf::as_path).collect();
        let mut available_canon: Option<HashSet<PathBuf>> = None;
        let mut is_available = |p: &Path| -> bool {
            if available_direct.contains(p) {
                return true;
            }
            if let Ok(rel) = p.strip_prefix(&canon_root) {
                if available_direct.contains(root.join(rel).as_path()) {
                    return true;
                }
            }
            available_canon
                .get_or_insert_with(|| files.iter().map(|f| Self::canonical(f)).collect())
                .contains(p)
        };
        let graphics_paths = self
            .snapshot_entry(&main)
            .map(|(_, _, scan)| scan.graphics_paths.clone())
            .unwrap_or_default();
        let mut links = HashMap::new();
        let mut seen = HashSet::new();
        let mut pending = vec![main.clone()];
        while let Some(file) = pending.pop() {
            if !seen.insert(file.clone()) || !file.extension().map(|e| e.eq_ignore_ascii_case("tex")).unwrap_or(false) { continue; }
            let Some(path) = relative(&file) else { continue };
            let children: Vec<_> = self.direct_links(&file, base, Some(&graphics_paths)).into_iter()
                .filter(|p| is_available(p)).collect();
            links.insert(path, children.iter().filter_map(|p| relative(p)).collect());
            pending.extend(children);
        }
        project_feature::build_document_project(&main_path, &paths, &links)
    }

    /// `directDependencies` — the main document's own bibliography and
    /// included files, one level only; the sidebar nests these under it.
    pub fn direct_dependencies(&mut self, main: &Path) -> Vec<PathBuf> {
        let file = Self::canonical(main);
        if file
            .extension()
            .map(|e| !e.eq_ignore_ascii_case("tex"))
            .unwrap_or(true)
        {
            return Vec::new();
        }
        let base = file.parent().map(Path::to_path_buf).unwrap_or_default();
        self.direct_links(&file, &base, None)
    }

    pub fn bibliography_files(&mut self, main: Option<&Path>, files: &[PathBuf]) -> Vec<PathBuf> {
        let dependencies = main.map(|m| self.dependencies(m)).unwrap_or_default();
        Self::linked_bibliography(main, &dependencies, files)
    }

    /// The .bib files among `main`'s `dependencies`, else those beside it.
    fn linked_bibliography(main: Option<&Path>, dependencies: &HashSet<PathBuf>, files: &[PathBuf]) -> Vec<PathBuf> {
        let mut linked: Vec<_> = dependencies.iter()
            .filter(|p| p.extension().map(|e| e.eq_ignore_ascii_case("bib")).unwrap_or(false)).cloned().collect();
        if !linked.is_empty() { linked.sort(); return linked; }
        files.iter().filter(|p| p.extension().map(|e| e.eq_ignore_ascii_case("bib")).unwrap_or(false)
            && main.map(|m| m.parent() == p.parent()).unwrap_or(true)).cloned().collect()
    }

    /// The first `\bibliography`/`\addbibresource` file `main` or its
    /// includes name, where the build looks for it first (`.bib` added unless
    /// it already ends in `.bib`), whether or not it exists yet.
    fn first_declared_bibliography(&mut self, main: &Path) -> Option<PathBuf> {
        let main = Self::canonical(main);
        let base = main.parent()?.to_path_buf();
        let mut seen = HashSet::new();
        let mut pending = vec![main];
        while let Some(file) = pending.pop() {
            if !seen.insert(file.clone()) || !file.extension().is_some_and(|e| e.eq_ignore_ascii_case("tex")) {
                continue;
            }
            let Some((_, _, scan)) = self.snapshot_entry(&file) else { continue };
            if let Some((name, _)) = scan.extra_links.iter().find(|(_, ext)| *ext == "bib") {
                // `\jobname` and other macros name no file the app can create.
                if name.contains(['\\', '#']) {
                    return None;
                }
                let path = if Path::new(name).extension().is_some_and(|e| e.eq_ignore_ascii_case("bib")) {
                    name.clone()
                } else {
                    format!("{name}.bib")
                };
                return Some(base.join(path));
            }
            pending.extend(self.direct_links(&file, &base, None).into_iter().rev());
        }
        None
    }

    fn dependencies(&mut self, main: &Path) -> HashSet<PathBuf> {
        const MAX_IMPORT_DEPTH: usize = 15;
        let base = main.parent().map(Path::to_path_buf).unwrap_or_default();
        let mut visited = HashSet::new();
        let mut seen_states = HashSet::new();
        let mut pending = vec![(Self::canonical(main), base.clone(), 0usize)];
        while let Some((file, import_dir, depth)) = pending.pop() {
            visited.insert(file.clone());
            if !seen_states.insert((file.clone(), Self::canonical(&import_dir))) {
                continue;
            }
            if file
                .extension()
                .map(|e| !e.eq_ignore_ascii_case("tex"))
                .unwrap_or(true)
            {
                continue;
            }
            for (target, next_dir) in self.direct_links_in(&file, &base, &import_dir, None) {
                let next_depth = if next_dir != import_dir { depth + 1 } else { depth };
                if next_depth <= MAX_IMPORT_DEPTH {
                    pending.push((target, next_dir, next_depth));
                }
            }
        }
        visited
    }

    pub fn resolve(
        &mut self,
        active: Option<&Path>,
        files: &[PathBuf],
        preferred: Option<&Path>,
    ) -> Result<Option<PathBuf>, ResolutionError> {
        if let Some(active) = active {
            if let Some(declared) = self.declared_root(active)? {
                return Ok(Some(declared));
            }
            if self.is_main(active) {
                return Ok(Some(Self::canonical(active)));
            }
        }
        let mut mains = Vec::new();
        for file in files {
            if self.is_main(file) {
                mains.push(Self::canonical(file));
            }
        }
        if let Some(active) = active {
            if active
                .extension()
                .map(|e| e.eq_ignore_ascii_case("bbl"))
                .unwrap_or(false)
            {
                let stem = Self::canonical(active).with_extension("");
                if let Some(main) = mains.iter().find(|m| m.with_extension("") == stem) {
                    return Ok(Some(main.clone()));
                }
            }
        }
        let mut owners = Vec::new();
        if let Some(file) = active {
            let canon = Self::canonical(file);
            for main in &mains {
                if self.dependencies(main).contains(&canon) {
                    owners.push(main.clone());
                }
            }
        }
        if let Some(preferred) = preferred {
            let canon = Self::canonical(preferred);
            if owners.contains(&canon) {
                return Ok(Some(canon));
            }
        }
        if owners.len() == 1 {
            return Ok(Some(owners[0].clone()));
        }
        if owners.is_empty() && mains.len() == 1 {
            return Ok(Some(mains[0].clone()));
        }
        if mains.len() > 1 {
            return Err(ResolutionError::Ambiguous);
        }
        Ok(None)
    }

    pub fn initial_document(&mut self, files: &[PathBuf]) -> Option<PathBuf> {
        let mut mains = Vec::new();
        for file in files {
            if self.is_main(file) {
                mains.push(file.clone());
            }
        }
        mains
            .iter()
            .find(|m| {
                m.file_name()
                    .map(|n| n.to_string_lossy().eq_ignore_ascii_case("main.tex"))
                    .unwrap_or(false)
            })
            .cloned()
            .or_else(|| mains.into_iter().next())
            // The last-ditch fallback stays textual — .tex first like
            // before, then the first other source the editor opens; figures
            // share the project list but never open in the editor.
            .or_else(|| files.iter().find(|f| WorkspaceModel::is_tex(f)).cloned())
            .or_else(|| {
                // A lone `.gitignore` does not make a folder a document.
                files
                    .iter()
                    .find(|f| {
                        WorkspaceModel::is_source_file(f)
                            && !f.file_name().is_some_and(is_project_config_name)
                    })
                    .cloned()
            })
    }

    /// Opening a chapter directly still opens its owning project. Parent
    /// directories are inspected shallowly and only a proven include edge or
    /// explicit root directive can expand the workspace beyond that directory.
    pub fn project_root(&mut self, selected: &Path) -> PathBuf {
        let mut main = self
            .declared_root(selected)
            .ok()
            .flatten()
            .or_else(|| {
                if self.is_main(selected) {
                    Some(Self::canonical(selected))
                } else {
                    None
                }
            });
        let mut directory = selected
            .parent()
            .map(|p| standardize(p.to_path_buf()))
            .unwrap_or_default();
        if main.is_none() {
            let canon_selected = Self::canonical(selected);
            while directory != Path::new("/") {
                let files: Vec<PathBuf> = std::fs::read_dir(&directory)
                    .map(|rd| {
                        rd.flatten()
                            .map(|e| e.path())
                            .filter(|p| {
                                !p.file_name()
                                    .map(|n| n.to_string_lossy().starts_with('.'))
                                    .unwrap_or(false)
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                let mut owner = None;
                for file in files {
                    if self.is_main(&file) && self.dependencies(&file).contains(&canon_selected) {
                        owner = Some(file);
                        break;
                    }
                }
                if let Some(owner) = owner {
                    main = Some(Self::canonical(&owner));
                    break;
                }
                let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("/nonexistent"));
                if directory == home || directory.join(".git").exists() {
                    break;
                }
                if !directory.pop() {
                    break;
                }
            }
        }
        let Some(main) = main else {
            return selected
                .parent()
                .map(|p| standardize(p.to_path_buf()))
                .unwrap_or_default();
        };
        // The home folder and what is above it are nobody's paper, and neither
        // is a whole drive (R12W-05).
        let home = dirs::home_dir().map(standardize);
        let paper = Self::canonical(&main).parent().map(Path::to_path_buf).unwrap_or_default();
        let too_wide = |folder: &Path| {
            folder == Path::new("/")
                || home.as_ref().is_some_and(|home| home.starts_with(folder))
                || !home.as_ref().is_some_and(|home| folder.starts_with(home))
                    && paper.ancestors().take_while(|inner| inner.starts_with(folder)).any(is_volume_root)
        };
        let covering = |root: &Path, file: &Path| {
            root.ancestors().find(|folder| file.starts_with(folder)).map(Path::to_path_buf).unwrap_or_default()
        };
        let mut root = paper.clone();
        for file in self.named_dependencies(&main) {
            let wider = covering(&root, &file);
            if wider == root || !too_wide(&wider) {
                root = wider;
            }
        }
        // The opened file is always inside, in its own folder if need be. One
        // opened through a link has its real name in the project, and a folder
        // over that and the paper holds files of neither.
        let file = Self::canonical(selected);
        let wider = covering(&root, &file);
        match file.parent() {
            Some(own) if too_wide(&wider) || (wider != root && selected.is_symlink()) => own.to_path_buf(),
            _ => wider,
        }
    }

    /// What `main` reads, by the paths its folder has them under: a chapter
    /// or bibliography that is a link stays where the link is.
    fn named_dependencies(&mut self, main: &Path) -> Vec<PathBuf> {
        let main = Self::canonical(main);
        let base = main.parent().map(Path::to_path_buf).unwrap_or_default();
        let mut named = Vec::new();
        for file in self.dependencies(&main) {
            let Some((_, parsed, scan)) = self.snapshot_entry(&file) else { continue };
            let names: Vec<(String, &'static str)> = parsed
                .includes
                .iter()
                .map(|include| (include.target.clone(), "tex"))
                .chain(scan.extra_links.iter().cloned())
                .chain(scan.import_links.iter().map(|(_, dir, name)| {
                    (Path::new(dir).join(name).to_string_lossy().into_owned(), "tex")
                }))
                .collect();
            let own = file.parent().filter(|own| own.starts_with(&base)).unwrap_or(&base);
            named.extend(
                names.iter().filter_map(|(name, ext)| Self::find_named(&[&base, own], name, ext)).map(|path| lexical(&path)),
            );
        }
        named
    }
}

/// The identity the PDF viewer keys a document by.
pub(crate) fn pdf_identity(bytes: &[u8]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut h);
    h.finish()
}

/// Whether a volume is mounted at `folder`: `D:\`, `\\server\share`, a USB drive.
#[cfg(unix)]
fn is_volume_root(folder: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let device = |path: &Path| std::fs::metadata(path).ok().map(|m| m.dev());
    folder.parent().map_or(true, |parent| device(folder) != device(parent))
}

#[cfg(not(unix))]
fn is_volume_root(folder: &Path) -> bool {
    folder.parent().is_none()
}

fn is_readable_file(path: &Path) -> bool {
    DiskProbes::readable(path, || open_regular_file(path).is_ok())
}

/// Which paths exist and what they resolve to, kept while a project's file
/// list stays the same. Inside `DiskProbes::reuse`, the project resolver
/// answers from here, so a typing pause that changes no include resolves
/// every link without touching the disk. Outside it every probe goes to disk.
#[derive(Default)]
struct DiskProbes {
    key: Option<(PathBuf, u64)>,
    active: bool,
    readable: HashMap<PathBuf, bool>,
    canonical: HashMap<PathBuf, PathBuf>,
}

thread_local! {
    static DISK_PROBES: RefCell<DiskProbes> = RefCell::new(DiskProbes::default());
}

impl DiskProbes {
    /// Runs `work` with the probes of `root` at `files_revision`; a new key
    /// forgets every earlier answer.
    fn reuse<R>(root: &Path, files_revision: u64, work: impl FnOnce() -> R) -> R {
        let was_active = DISK_PROBES.with(|probes| {
            let mut probes = probes.borrow_mut();
            let key = (root.to_path_buf(), files_revision);
            if probes.key.as_ref() != Some(&key) {
                probes.readable.clear();
                probes.canonical.clear();
                probes.key = Some(key);
            }
            std::mem::replace(&mut probes.active, true)
        });
        let result = work();
        DISK_PROBES.with(|probes| probes.borrow_mut().active = was_active);
        result
    }

    fn readable(path: &Path, probe: impl FnOnce() -> bool) -> bool {
        Self::remembered(path, |p| &mut p.readable, probe)
    }

    fn canonical(path: &Path, probe: impl FnOnce() -> PathBuf) -> PathBuf {
        Self::remembered(path, |p| &mut p.canonical, probe)
    }

    fn remembered<V: Clone>(
        path: &Path,
        map: impl Fn(&mut DiskProbes) -> &mut HashMap<PathBuf, V>,
        probe: impl FnOnce() -> V,
    ) -> V {
        let known = DISK_PROBES.with(|probes| {
            let mut probes = probes.borrow_mut();
            if !probes.active {
                return Err(false);
            }
            map(&mut probes).get(path).cloned().ok_or(true)
        });
        match known {
            Ok(value) => value,
            Err(remember) => {
                let value = probe();
                if remember {
                    DISK_PROBES.with(|probes| {
                        map(&mut probes.borrow_mut()).insert(path.to_path_buf(), value.clone());
                    });
                }
                value
            }
        }
    }
}

pub(crate) use document_session_core::open_regular_file;

/// `path` with `.` and `..` resolved by its components alone, so a link in
/// it keeps its name.
fn lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                if !out.pop() {
                    out.push("..");
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Modification time, size, and (on Unix) inode + ctime — catches both
/// same-tick rewrites and timestamp-preserving copies/restores.
type FileStamp = (std::time::SystemTime, u64, u64, i64, i64);

fn file_stamp(path: &Path) -> Option<FileStamp> {
    let metadata = std::fs::metadata(path).ok()?;
    let modified = metadata.modified().ok()?;
    let len = metadata.len();
    #[cfg(unix)]
    let (ino, ctime, ctime_nsec) = {
        use std::os::unix::fs::MetadataExt;
        (metadata.ino(), metadata.ctime(), metadata.ctime_nsec())
    };
    #[cfg(not(unix))]
    let (ino, ctime, ctime_nsec) = (0, 0, 0);
    Some((modified, len, ino, ctime, ctime_nsec))
}

/// `FileStamp` settled past the 2 s FAT mtime-tick window.
type SettledStamp = FileStamp;

/// The stamp the agent refresh compares to skip an unchanged open file, or
/// `None` while the last change is under 2 s old: a same-size rewrite in
/// the same timestamp tick (2 s on FAT) would repeat it.
fn settled_stamp(path: &Path) -> Option<SettledStamp> {
    let metadata = std::fs::metadata(path).ok()?;
    let modified = metadata.modified().ok()?;
    let len = metadata.len();
    #[cfg(unix)]
    let (inode, changed) = {
        use std::os::unix::fs::MetadataExt;
        let changed = std::time::UNIX_EPOCH
            + std::time::Duration::new(u64::try_from(metadata.ctime()).ok()?, metadata.ctime_nsec() as u32);
        ((metadata.ino(), metadata.ctime(), metadata.ctime_nsec()), changed)
    };
    #[cfg(not(unix))]
    let (inode, changed) = ((0, 0, 0), modified);
    let changed = changed.max(modified);
    changed.elapsed().ok().filter(|age| *age > std::time::Duration::from_secs(2))?;
    Some((modified, len, inode.0, inode.1, inode.2))
}

/// `ProjectLanguageIndex` source ID: '/'-separated with empty segments
/// collapsed, the spelling the index itself gives a joined include target.
/// Always rooted (`/C:/…` on Windows), so the index takes an ID used as an
/// include target as absolute.
fn index_source_id(path: &Path) -> String {
    let raw = path.to_string_lossy().replace('\\', "/");
    format!("/{}", raw.split('/').filter(|c| !c.is_empty()).collect::<Vec<_>>().join("/"))
}

/// Where a build command's template is, for the values placed into it.
struct QuoteLevel<'a> {
    /// The shell that reads this text.
    shell: &'a str,
    /// The quote open in this text.
    open: Option<char>,
    /// The quotes this text is in, outermost first, each with the shell that
    /// reads it: `bash -c "…"` is a text of its own inside a `"`.
    layers: Vec<(char, &'a str)>,
    /// The text so far, as `shell` sees it.
    before: String,
}

impl QuoteLevel<'_> {
    /// `value` as one literal word (or a part of the open one) for `shell`
    /// that also gets through every shell around it unchanged.
    fn place(&self, value: &str) -> String {
        use crate::compat::WindowsShell;
        let mut text = match self.open {
            Some(quote) => WorkspaceModel::shell_quote_inside(self.shell, quote, value),
            // The `"` of a cmd.exe string do not get through WSL: only where needed.
            None if self.shell == "cmd" && value.chars().all(|c| c.is_alphanumeric() || "/._-+:@".contains(c)) => value.to_string(),
            None => WorkspaceModel::shell_quote(self.shell, value),
        };
        let dialect = |shell| crate::compat::windows_shell(Some(shell));
        let is_powershell = |shell| dialect(shell) == WindowsShell::PowerShell;
        if !is_powershell(self.shell) && self.layers.iter().any(|(_, shell)| is_powershell(shell)) {
            // Windows PowerShell drops a `"` inside an argument.
            text = text.replace("'\"'\"'", "'\\''");
        }
        for &(quote, shell) in self.layers.iter().rev() {
            text = match (dialect(shell), quote) {
                (WindowsShell::Cmd, _) => text,
                (WindowsShell::PowerShell, _) => WorkspaceModel::shell_quote_inside(shell, quote, &text),
                (_, '\'') => text.replace('\'', "'\\''"),
                _ => {
                    let mut escaped = String::with_capacity(text.len());
                    for ch in text.chars() {
                        if matches!(ch, '\\' | '$' | '`')
                            || ch == '"' && matches!(quote, '"' | QUOTED_BACKQUOTE)
                        {
                            escaped.push('\\');
                        }
                        escaped.push(ch);
                    }
                    escaped
                }
            };
        }
        text
    }
}

/// The layer of a backquote inside double quotes, which also takes `\"`.
const QUOTED_BACKQUOTE: char = '\u{1}';

/// The quotes of `shell` and its escape character.
fn quote_rules(shell: &str) -> (&'static [char], Option<char>) {
    match crate::compat::windows_shell(Some(shell)) {
        crate::compat::WindowsShell::Cmd => (&['"'], None),
        crate::compat::WindowsShell::PowerShell => (&['"', '\''], Some('`')),
        _ => (&['"', '\''], Some('\\')),
    }
}

/// The first character of `text` for a shell inside `layers`, and the bytes it
/// takes: in `sh -c "x \"a\""` the inner shell sees `\"` as `"`.
fn next_unit(text: &str, layers: &[(char, &str)]) -> Option<(char, usize)> {
    use crate::compat::WindowsShell;
    let Some((&(quote, shell), outer)) = layers.split_last() else {
        return text.chars().next().map(|ch| (ch, ch.len_utf8()));
    };
    // Each stands for its last character.
    let escapes: &[&str] = match (crate::compat::windows_shell(Some(shell)), quote) {
        (WindowsShell::Cmd, _) => &[],
        (WindowsShell::PowerShell, '"') => &["`\"", "`$", "``", "\"\""],
        (WindowsShell::PowerShell, _) => &["''"],
        // The usual ways to write a `'` in a single-quoted string.
        (_, '\'') => &["'\\''", "'\"'\"'"],
        (_, '"' | QUOTED_BACKQUOTE) => &["\\\"", "\\$", "\\`", "\\\\"],
        _ => &["\\$", "\\`", "\\\\"],
    };
    for escape in escapes {
        let mut length = 0;
        let is_here = escape.chars().all(|wanted| match next_unit(&text[length..], outer) {
            Some((ch, bytes)) if ch == wanted => {
                length += bytes;
                true
            }
            _ => false,
        });
        if is_here {
            return escape.chars().last().map(|ch| (ch, length));
        }
    }
    next_unit(text, outer)
}

// ─── WorkspaceModel ─────────────────────────────────────────────────────────

pub struct WorkspaceModel {
    pub phase: WorkspacePhase,
    pub project_url: Option<PathBuf>,
    pub project_files: Vec<PathBuf>,
    pub project_dirs: Vec<PathBuf>,
    /// `discover_tex_files` stopped early. The project list is incomplete.
    pub project_scan_limited: bool,
    pub document_project: project_feature::DocumentProject,
    /// Relative dir paths the user collapsed in the project tree. Entries
    /// for dirs that disappear on rescan are simply ignored.
    pub collapsed_project_dirs: std::collections::HashSet<String>,
    pub open_documents: Vec<PathBuf>,
    pub active_document_url: Option<PathBuf>,
    pub document_snapshot: Option<DocumentSnapshot>,
    pub build_log_text: String,
    pub build_issues: Vec<BuildIssueRecord>,
    /// Project index diagnostics, listed after `build_issues` (which every
    /// build replaces).
    pub static_issues: Vec<BuildIssueRecord>,
    /// ChkTeX/lacheck results, listed last; the next lint run replaces them.
    pub lint_issues: Vec<BuildIssueRecord>,
    lint_runs: CheckerRuns,
    /// Optional LanguageTool grammar matches, listed last; replaced on each run.
    pub grammar_issues: Vec<BuildIssueRecord>,
    grammar_runs: CheckerRuns,
    pub build_state: WorkspaceBuildState,
    pub synctex_state: WorkspaceSyncTeXState,
    pub showing_settings: bool,

    pub registry: std::sync::Arc<DocumentSessionRegistry>,
    pub build_orchestrator: Arc<BuildOrchestrator<WorkspaceBuildExecutor>>,
    /// Shares the executor inside `build_orchestrator` — `use_remote`
    /// switches routing without rebuilding the orchestrator.
    pub workspace_executor: WorkspaceBuildExecutor,
    /// `remote` — the SSH session while a remote (mirrored) project is
    /// open (`RemoteWorkspace` in RemoteSupport.swift).
    pub remote: Option<crate::remote::RemoteWorkspace>,
    remote_saved_edit_revision: Option<u64>,
    pub(crate) remote_saved_build_source: Option<PathBuf>,
    remote_saved_magic: Option<build_core::TeXMagicComments>,
    /// SSH mirror paths written by disk-only edits and not yet uploaded.
    pending_disk_uploads: HashSet<PathBuf>,
    /// Mirror paths written by Save As that must be verified on the device
    /// via `RemoteSync::verify_saved_as` once uploaded (R14L-16).
    pending_save_as_verifications: HashMap<PathBuf, Vec<u8>>,
    /// `buildCancelRequested` — Cancel pressed while a remote build was
    /// still in its upload/prep phase (nothing to cancel yet). Shared
    /// with the build thread so the flag lands mid-upload.
    pub build_cancel_requested: Arc<std::sync::atomic::AtomicBool>,
    pub synctex_runner: Arc<SyncTeXRunner>,
    pub registered_sessions: Vec<DocumentSession>,
    /// The in-flight build, if any — its `BuildID` plus the scheduler
    /// token that reserved it. Every `BuildEvent`/`BuildFinished` message
    /// is gated against `run.build` so stale results cannot touch a newer
    /// run's state.
    pub active_run: Option<ActiveRun>,
    /// Runs invalidated by a context switch while still in flight — their
    /// completions must still reach the scheduler (frees the slot) even
    /// though their results must never publish.
    orphaned_runs: Vec<ActiveRun>,
    /// Live-compile debounce/cancellation state machine — pure; the UI
    /// drives it with a GLib timer and build completions.
    pub live: LiveCompileScheduler,
    /// Embedded editing preview (TeXpresso-derived helper). Streams
    /// buffer updates independently of the build slot above; its progress
    /// is `embedded.status`, never `build_state`.
    pub embedded: crate::embedded_preview::EmbeddedPreview,
    synctex_recovery_armed: bool,
    /// `(path, content hash)` of the committed text the last live note
    /// recorded. Save/snapshot republishes carry the same hash — only a
    /// real text change may queue a live build.
    live_edit_signature: Option<(NormalizedRelativePath, u64)>,
    /// `(resolved build source, command)` captured when the pending edit
    /// was noted — a target or command change before the timer fires
    /// re-arms the edit against the new context instead of building the
    /// stale one.
    live_context_key: Option<(Option<PathBuf>, String)>,
    /// `hasMarkedText` last seen by the UI — gates `completed()`'s
    /// pending dispatch the same way `poll()` does.
    pub live_composing: Cell<bool>,
    /// Millisecond clock shared by every scheduler call — the UI installs
    /// `glib::monotonic_time`; tests inject a cell.
    live_now: std::rc::Rc<dyn Fn() -> u64>,
    /// Battery saver is on (the UI installs the platform probe); previews
    /// then floor their windows at `REMOTE_MIN_DELAY_MS`.
    low_power: std::rc::Rc<dyn Fn() -> bool>,
    /// The last artifact accepted for the viewer — carries its own
    /// bytes/hash/source identity so a failed or superseded run never
    /// blanks the preview. `latest_built_pdf_name` mirrors
    /// `retained.artifact` and stays the fetch/display handle.
    pub retained_pdf: Option<RetainedPdf>,
    /// The bytes of a just-built PDF over the orchestrator's in-memory cap,
    /// read by the build worker for the run that publishes them.
    built_pdf_over_cap: Arc<std::sync::Mutex<Option<(BuildID, Arc<[u8]>)>>>,
    pub latest_built_pdf_name: Option<String>,
    pub synctex_binding: Option<SyncTeXBinding>,
    /// Stamps issued `refreshBinding` calls — a build start or context
    /// switch bumps it, so a late `BindingRefreshed` for an old
    /// artifact/workspace is dropped instead of rebinding.
    binding_refresh_seq: Arc<std::sync::atomic::AtomicU64>,
    /// The `binding_refresh_seq` a post-build jump to the cursor waits for.
    /// A newer stamp retires the jump along with the refresh.
    jump_after_binding: Option<u64>,
    /// Stamps issued forward/inverse queries — newest request wins; a
    /// build/context invalidation drops anything still in flight.
    synctex_query_seq: Cell<u64>,

    pub console_section: ConsoleSection,
    pub sidebar_section: SidebarSection,
    pub sidebar_visible: bool,
    pub bottom_panel_visible: bool,
    pub inspector_visible: bool,
    pub pinned_build_target: Option<PathBuf>,
    /// Main document inferred by `TeXProjectResolver` for the active file.
    pub automatic_build_target: Option<PathBuf>,
    /// Why no automatic target exists — surfaced on build failure/tooltips.
    pub build_target_message: Option<String>,
    pub recent_documents: Vec<PathBuf>,
    pub build_command_text: String,
    pub custom_command_text: String,

    pub outline_items: Vec<DocumentOutlineItem>,
    pub label_items: Vec<DocumentLabelItem>,
    /// Localization of the `static_issues` messages.
    pub language: &'static str,
    pub bibliography_items: Vec<BibliographyItem>,
    pub todo_items: Vec<DocumentTodoItem>,
    /// Git Integration panel state (`gitStatus`/`gitCommits`/`gitBranches`
    /// on the Swift model) — `None` until the first refresh reports.
    pub git_status: Option<Arc<GitStatus>>,
    pub git_commits: Vec<GitCommit>,
    pub git_branches: Vec<String>,
    pub git_stashes: Vec<git_core::GitStashEntry>,
    pub active_line_blame: Option<String>,
    pub git_blame_request: std::cell::Cell<u64>,
    pub git_commit_message: String,
    pub git_commit_message_rev: u64,
    pub git_busy: bool,
    /// `gitSuggestBusy` — a pi subprocess, not a git op, so pull/push stay
    /// enabled while a suggestion runs.
    pub git_suggest_busy: bool,
    pub git_error: Option<String>,
    /// Last transient error set by `apply_git_refreshed`, so a subsequent
    /// successful poll clears only refresh errors and never erases a failed
    /// Git operation (push/pull/commit).
    pub(crate) git_refresh_error: Option<String>,
    /// A save or conflict resolution that failed. The window says so once
    /// and keeps the editor: the error page is only for opening.
    pub save_failure: Option<String>,
    /// `gitDiff` — the diff session covering the editor area; the PDF
    /// inspector hides while this is set.
    pub git_diff: Option<GitDiff>,
    /// Committed HEAD text for the active document (for editor gutter markers).
    pub git_head_text: Option<String>,
    /// The document `git_head_text` was loaded for.
    pub git_head_doc: Option<PathBuf>,
    /// The last HEAD read failed; the next Git poll reads it again.
    pub git_head_retry: bool,
    pub git_head_request: std::cell::Cell<u64>,
    /// `gitExpandedCommits`/`gitCommitFiles`/`gitCommitFilesBusy` — graph
    /// rows expanded to list their changed files, and the lazy per-commit
    /// file cache filled by `toggleGitCommit`.
    pub git_expanded_commits: std::collections::HashSet<String>,
    pub git_commit_files: HashMap<String, Vec<git_core::GitCommitFile>>,
    pub git_commit_files_busy: std::collections::HashSet<String>,
    /// In-flight guard and request generation; responses from before a
    /// mutation or workspace switch cannot replace current Git state.
    pub(crate) git_refresh_pending: Cell<bool>,
    pub(crate) git_refresh_seq: Cell<u64>,
    pub(crate) git_context_seq: Cell<u64>,
    pub(crate) git_cache: Arc<std::sync::Mutex<crate::git::GitCache>>,
    pub(crate) git_diff_cancel: RefCell<Option<build_core::CancellationToken>>,
    /// `gitDiff` session counter — the `GitDiffLoaded` stale-result token.
    pub(crate) git_diff_seq: Cell<u64>,
    /// `todoCache` — per-file (mtime | snapshot-revision, items) entries so
    /// a per-keystroke refresh only re-parses the file that changed.
    todo_cache: HashMap<PathBuf, (TodoSource, Vec<DocumentTodoItem>)>,
    /// `\ref` completion candidates: the indexed labels of the build
    /// root's tree, or with the active file indexed alone, those plus the
    /// lexed labels of every other project .tex.
    pub project_label_keys: BTreeSet<String>,
    /// `\cite` completion candidates: `.bib` entry and `\bibitem` keys.
    pub citation_keys: BTreeSet<String>,
    /// The last index covered only the active file, not a build root's tree.
    indexed_alone: bool,
    /// `\bibitem` keys from the last index.
    indexed_bibitems: Vec<String>,
    /// What Go to Definition resolves against.
    language_index: Option<RetainedIndex>,
    /// Merged project macros, environments and packages from every project
    /// .tex plus the active document — feeds command/environment candidates.
    pub project_vocabulary: language_core::CompletionVocabulary,
    /// Per-file `\label` scan cache keyed on mtime — a structure refresh
    /// re-reads only files that changed since the last scan.
    label_scan_cache: LabelScanCache,
    /// Kept across structure refreshes so unchanged files are not re-read.
    project_resolver: TeXProjectResolver,
    bibliography_cache_key: Option<BibliographyCacheKey>,
    /// `.bib` items as read from disk; `bibliography_items` swaps in the
    /// open .bib's buffer entries.
    bibliography_disk: Vec<BibliographyItem>,
    /// Bumped by `refresh_structure_with` — the sidebar rebuilds its lists
    /// only when this changes instead of on every refresh_sidebar call.
    pub structure_revision: u64,
    cached_word_count: usize,
    /// Prose words over the build target's `.tex` dependencies; None for a
    /// single-file document. Mirrors Swift `projectWordCount`.
    pub project_word_count: Option<usize>,
    /// Counts per file, reused while the resolver keeps the same parse.
    project_word_cache: HashMap<PathBuf, (Arc<LanguageFileSnapshot>, usize)>,
    /// Bumped when project files, selection, folders, or build-target badges
    /// change — the sidebar's file tree rebuilds only on a bump.
    pub files_revision: u64,
    /// Disk stamp of each open file when the last agent refresh read it.
    agent_refresh_stamps: HashMap<PathBuf, SettledStamp>,

    /// Linux has no sandbox lease — true whenever the filesystem allows it.
    pub read_write: bool,
    /// `capabilityBroker` — the platform capability source (Linux canonical-
    /// path broker), issued on open and released on close like the Swift
    /// security-scoped bookmark flow.
    pub files: PlatformFileCapabilityBroker,
    /// `capabilityLease` — held while a project is open.
    pub capability_lease: Option<app_ports::FileAccessLease>,
    /// Current editor selection in UTF-16 offsets, mirrored from the adapter.
    pub editor_selection: (usize, usize),

    event_sink: Option<Sender<WorkspaceMessage>>,
    /// Save serialization + own-write hashes shared with save workers.
    writes: Arc<SessionWrites>,
    /// Save workers still writing — `close()` and quit wait for them.
    pending_writes: Vec<std::thread::JoinHandle<()>>,
    /// Saves and uploads whose result has not arrived yet.
    saves_under_way: Vec<SaveUnderWay>,
    /// Sessions whose save hit a sharing lock during a build and should flush once it finishes.
    deferred_saves: Vec<NormalizedRelativePath>,
    /// In-flight saves initiated by autosave (so transient lock retries avoid modal spam).
    pending_autosave_paths: HashSet<NormalizedRelativePath>,
    /// Bounded lock-retry counter per path for external (non-build) reader locks.
    autosave_lock_retries: HashMap<NormalizedRelativePath, u8>,
    /// Jump-to-line requested by inverse sync while activation was in flight.
    pending_jump: Option<(usize, usize)>,
    /// The latest activation request and the file it reads while in
    /// flight; any other result is stale.
    activation_generation: u64,
    activating: Option<PathBuf>,
    /// The latest open request; `close` and the next open supersede it.
    open_generation: u64,

    // UI callbacks (fired on the main thread by the owning window).
    /// The canonical snapshot changed — UI pushes it into the editor buffer.
    pub on_snapshot_changed: Option<Box<dyn FnMut(&DocumentSnapshot)>>,
    /// The active document changed — UI rebinds adapter/watcher/tab strip.
    pub on_active_document_changed: Option<Box<dyn FnMut()>>,
    /// Forward sync produced a PDF highlight (page, x, y, w, h in PDF pts).
    pub on_synctex_highlight: Option<Box<dyn FnMut(i64, f64, f64, f64, f64)>>,
    /// Inverse sync requests caret placement (1-based line, column).
    pub on_jump_to: Option<Box<dyn FnMut(usize, usize)>>,
    /// Structure/outline/labels/bibliography changed.
    pub on_structure_changed: Option<Box<dyn FnMut()>>,
    /// Autosave timer should be (re)scheduled or cancelled.
    pub on_autosave_schedule: Option<Box<dyn FnMut()>>,
    /// Selection attachment for the agent (path, start, end, text).
    pub on_selection_attachment: Option<Box<dyn FnMut(Option<(String, usize, usize, String)>)>>,
    /// Text for the terminal feed (status notices), ANSI allowed.
    pub on_terminal_feed: Option<Box<dyn FnMut(String)>>,
    /// Command line for the terminal (as if typed + Return).
    pub on_terminal_send: Option<Box<dyn FnMut(String)>>,
}

impl WorkspaceModel {
    const RECENTS_KEY: &'static str = "pitex.pref.workspace.recentDocuments";

    pub fn new() -> Self {
        let workspace_executor = WorkspaceBuildExecutor::new();
        Self {
            phase: WorkspacePhase::NoProject,
            project_url: None,
            project_files: Vec::new(),
            project_dirs: Vec::new(),
            project_scan_limited: false,
            document_project: Default::default(),
            collapsed_project_dirs: std::collections::HashSet::new(),
            open_documents: Vec::new(),
            active_document_url: None,
            document_snapshot: None,
            build_log_text: String::new(),
            build_issues: Vec::new(),
            static_issues: Vec::new(),
            lint_issues: Vec::new(),
            lint_runs: CheckerRuns::default(),
            grammar_issues: Vec::new(),
            grammar_runs: CheckerRuns::default(),
            build_state: WorkspaceBuildState::Unavailable(
                WorkspaceBuildError::NoActiveDocument.to_string(),
            ),
            synctex_state: WorkspaceSyncTeXState::Unavailable(
                "SyncTeX is unavailable until a successful build produces matching metadata."
                    .into(),
            ),
            showing_settings: false,
            registry: std::sync::Arc::new(DocumentSessionRegistry::new()),
            build_orchestrator: Arc::new(BuildOrchestrator::new(workspace_executor.clone())),
            workspace_executor,
            remote: None,
            remote_saved_edit_revision: None,
            remote_saved_build_source: None,
            remote_saved_magic: None,
            pending_disk_uploads: HashSet::new(),
            pending_save_as_verifications: HashMap::new(),
            build_cancel_requested: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            synctex_runner: Arc::new(SyncTeXRunner::new()),
            registered_sessions: Vec::new(),
            active_run: None,
            orphaned_runs: Vec::new(),
            live: LiveCompileScheduler::new(),
            embedded: crate::embedded_preview::EmbeddedPreview::default(),
            synctex_recovery_armed: false,
            live_edit_signature: None,
            live_context_key: None,
            live_composing: Cell::new(false),
            live_now: std::rc::Rc::new({
                let epoch = std::time::Instant::now();
                move || epoch.elapsed().as_millis() as u64
            }),
            low_power: std::rc::Rc::new(|| false),
            retained_pdf: None,
            built_pdf_over_cap: Arc::default(),
            latest_built_pdf_name: None,
            synctex_binding: None,
            binding_refresh_seq: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            jump_after_binding: None,
            synctex_query_seq: Cell::new(0),
            console_section: ConsoleSection::Assistant,
            sidebar_section: SidebarSection::Outline,
            sidebar_visible: true,
            bottom_panel_visible: false,
            inspector_visible: true,
            pinned_build_target: None,
            automatic_build_target: None,
            build_target_message: None,
            recent_documents: Vec::new(),
            build_command_text: "xelatex -interaction=nonstopmode -synctex=1 {file}".into(),
            custom_command_text: String::new(),
            outline_items: Vec::new(),
            label_items: Vec::new(),
            language: "en",
            bibliography_items: Vec::new(),
            todo_items: Vec::new(),
            git_status: None,
            git_commits: Vec::new(),
            git_branches: Vec::new(),
            git_stashes: Vec::new(),
            active_line_blame: None,
            git_blame_request: std::cell::Cell::new(0),
            git_commit_message: String::new(),
            git_commit_message_rev: 0,
            git_busy: false,
            git_suggest_busy: false,
            git_error: None,
            git_refresh_error: None,
            save_failure: None,
            git_diff: None,
            git_head_text: None,
            git_head_doc: None,
            git_head_retry: false,
            git_head_request: std::cell::Cell::new(0),
            git_expanded_commits: std::collections::HashSet::new(),
            git_commit_files: HashMap::new(),
            git_commit_files_busy: std::collections::HashSet::new(),
            git_refresh_pending: Cell::new(false),
            git_refresh_seq: Cell::new(0),
            git_context_seq: Cell::new(0),
            git_cache: Arc::new(std::sync::Mutex::new(crate::git::GitCache::default())),
            git_diff_cancel: RefCell::new(None),
            git_diff_seq: Cell::new(0),
            todo_cache: HashMap::new(),
            project_label_keys: BTreeSet::new(),
            indexed_alone: true,
            indexed_bibitems: Vec::new(),
            language_index: None,
            citation_keys: BTreeSet::new(),
            project_vocabulary: Default::default(),
            label_scan_cache: HashMap::new(),
            project_resolver: TeXProjectResolver::new(),
            bibliography_cache_key: None,
            bibliography_disk: Vec::new(),
            structure_revision: 0,
            cached_word_count: 0,
            project_word_count: None,
            project_word_cache: HashMap::new(),
            files_revision: 0,
            agent_refresh_stamps: HashMap::new(),
            read_write: true,
            files: PlatformFileCapabilityBroker::new(),
            capability_lease: None,
            editor_selection: (0, 0),
            event_sink: None,
            writes: Arc::default(),
            pending_writes: Vec::new(),
            saves_under_way: Vec::new(),
            deferred_saves: Vec::new(),
            pending_autosave_paths: HashSet::new(),
            autosave_lock_retries: HashMap::new(),
            pending_jump: None,
            activation_generation: 0,
            activating: None,
            open_generation: 0,
            on_snapshot_changed: None,
            on_active_document_changed: None,
            on_synctex_highlight: None,
            on_jump_to: None,
            on_structure_changed: None,
            on_autosave_schedule: None,
            on_selection_attachment: None,
            on_terminal_feed: None,
            on_terminal_send: None,
        }
    }

    pub fn set_event_sink(&mut self, sink: Sender<WorkspaceMessage>) {
        self.event_sink = Some(sink);
    }
    pub(crate) fn sink(&self) -> Option<Sender<WorkspaceMessage>> {
        self.event_sink.clone()
    }

    // ── Recents ──
    pub fn load_recents(&mut self, store: &SettingsStore) {
        self.recent_documents = store
            .prefs()
            .string_array(Self::RECENTS_KEY)
            .unwrap_or_default()
            .into_iter()
            .map(PathBuf::from)
            .collect();
    }
    fn record_recent(&mut self, store: &mut SettingsStore, url: &Path) {
        // Another window may have opened files since: start from the stored list.
        store.prefs_mut().refresh();
        self.load_recents(store);
        self.recent_documents.retain(|u| u != url);
        self.recent_documents.insert(0, url.to_path_buf());
        self.recent_documents.truncate(10);
        let paths: Vec<String> = self
            .recent_documents
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        store.prefs_mut().set(Self::RECENTS_KEY, paths);
    }
    pub fn clear_recents(&mut self, store: &mut SettingsStore) {
        self.recent_documents.clear();
        store.prefs_mut().remove(Self::RECENTS_KEY);
    }

    pub fn has_project(&self) -> bool {
        self.project_url.is_some()
    }
    pub fn can_save(&self) -> bool {
        matches!(
            self.document_snapshot.as_ref().map(|s| &s.save_state),
            Some(DocumentSaveState::Dirty)
        ) && self.read_write
    }
    pub fn save_unavailable_reason(&self) -> Option<&'static str> {
        let snapshot = self.document_snapshot.as_ref()?;
        if snapshot.save_state == DocumentSaveState::Conflicted {
            return Some("The file changed on disk. Resolve the conflict before saving.");
        }
        if snapshot.save_state == DocumentSaveState::Clean {
            return Some("The document has no unsaved changes.");
        }
        if !self.read_write {
            return Some("This project was opened read-only.");
        }
        None
    }
    pub fn build_unavailable_reason(&self) -> Option<String> {
        if self.is_building() || self.can_build() {
            return None;
        }
        if let Some(message) = &self.build_target_message {
            return Some(message.clone());
        }
        if let WorkspaceBuildState::Unavailable(reason) = &self.build_state {
            return Some(reason.clone());
        }
        Some("Open a project with a .tex source before building.".into())
    }
    pub fn can_build(&self) -> bool {
        matches!(self.phase, WorkspacePhase::Ready)
    }
    /// `isBuilding` derives from the build state, like the Swift computed var.
    pub fn is_building(&self) -> bool {
        matches!(self.build_state, WorkspaceBuildState::Building)
    }

    // ── Open / activate ──

    /// A directory open needs a source inside the walk. Stopping early with
    /// nothing to edit is a different failure from an empty project.
    fn initial_opened_document(
        is_directory: bool,
        scan: &ProjectFileScan,
        selected: &Path,
        resolver: &mut TeXProjectResolver,
    ) -> Result<PathBuf, WorkspaceOpenError> {
        if !is_directory {
            return Ok(standardize(selected.to_path_buf()));
        }
        // A folder inside an SSH mirror opens the whole mirror (R16W-01), so
        // the document comes from the folder that was picked.
        let folder = standardize(selected.to_path_buf());
        let inside: Vec<PathBuf> =
            scan.files.iter().filter(|file| file.starts_with(&folder)).cloned().collect();
        match resolver.initial_document(&inside).or_else(|| resolver.initial_document(&scan.files)) {
            Some(url) => Ok(url),
            None if scan.limited => Err(WorkspaceOpenError::FolderTooLarge),
            None => Err(WorkspaceOpenError::NoTexSources),
        }
    }

    pub fn open(&mut self, selected: PathBuf, sink: Sender<WorkspaceMessage>) {
        self.close();
        self.phase = WorkspacePhase::Loading(selected.clone());
        let generation = self.open_generation;
        let registry = self.registry.clone();
        std::thread::spawn(move || {
            let result = Self::open_worker(registry, &selected);
            let _ = sink.send(WorkspaceMessage::OpenFinished { generation, result });
        });
    }

    /// The result of the latest `open`, or `None` once a close or a later
    /// open superseded it. A superseded success releases its session unless
    /// the open project shares it.
    pub fn finish_open(
        &mut self,
        generation: u64,
        result: Result<OpenedProject, OpenFailure>,
    ) -> Option<Result<OpenedProject, OpenFailure>> {
        if generation == self.open_generation {
            return Some(result);
        }
        if let Ok(stale) = result {
            if !self.registered_sessions.iter().any(|s| s.same_session(&stale.session)) {
                let _ = self.registry.close(&stale.root, &stale.session);
            }
        }
        None
    }

    fn open_worker(
        registry: std::sync::Arc<DocumentSessionRegistry>,
        selected: &Path,
    ) -> Result<OpenedProject, OpenFailure> {
        // A remote project's mirror is refreshed from the device before any
        // file is read; an unreachable device with nothing cached fails here.
        let remote = match crate::remote::begin_remote_session(selected) {
            crate::remote::RemoteOpen::NotRemote => None,
            crate::remote::RemoteOpen::Failed { device, error } => {
                return Err(OpenFailure::RemoteOpen { device, error });
            }
            crate::remote::RemoteOpen::Ready(workspace) => Some(workspace),
        };
        let is_directory = selected.is_dir();
        // A chapter opened directly still opens its owning project — the
        // resolver walks up for a proven include edge or a root directive.
        let mut resolver = TeXProjectResolver::new();
        // Device operations name files from the mirror's root, so whatever is
        // opened inside a mirror opens the project the mirror holds.
        let root = standardize(match &remote {
            Some(workspace) => workspace.sync.mirror.root(),
            None if is_directory => selected.to_path_buf(),
            None => resolver.project_root(selected),
        });
        let scan = Self::discover_tex_files(&root, selected, is_directory)?;
        let initial_url = match Self::initial_opened_document(is_directory, &scan, selected, &mut resolver) {
            Ok(url) => url,
            Err(WorkspaceOpenError::NoTexSources) => {
                if let Some(ws) = &remote {
                    if let crate::remote::RemoteStatus::Offline(reason) = &ws.status {
                        return Err(OpenFailure::RemoteOpen {
                            device: ws.project.connection.name.clone(),
                            error: reason.clone(),
                        });
                    }
                }
                return Err(WorkspaceOpenError::NoTexSources.into());
            }
            Err(err) => return Err(err.into()),
        };
        let files = scan.files;
        let directories = scan.directories;
        let initial_text = Self::read_exact_utf8(&initial_url)?;
        let file = Self::project_file(&initial_url, &root)?;
        let session = registry
            .open(
                &root,
                &file,
                initial_text.clone(),
                Some(DiskContentHash::hashing(&initial_text)),
            )
            .map_err(|_| WorkspaceOpenError::UnreadableProject)?;
        let verified = Self::read_exact_utf8(&initial_url)?;
        if verified != initial_text {
            return Err(WorkspaceOpenError::ChangedWhileOpening.into());
        }
        let resolution = Self::resolve_build_target_with(
            &mut resolver,
            Some(&initial_url),
            Some(initial_text),
            &files,
            None,
            Some(&root),
        );
        let target_main = resolution.0.as_ref().ok().and_then(|m| m.as_deref());
        let built_pdf = target_main.and_then(|main| Self::built_pdf_bytes(&root, main));
        let bib_files = resolver.bibliography_files(target_main.or(Some(&initial_url)), &files);
        let (bibliography_items, bibliography_cache_key) =
            Self::read_bibliography_with_key(&bib_files, Some(&root));
        let label_scan = Self::scan_project_labels_with(&files, None, &resolver);
        Ok(OpenedProject {
            bibliography_items,
            bibliography_cache_key,
            label_scan,
            resolver,
            resolution,
            built_pdf,
            root,
            selected: selected.to_path_buf(),
            files,
            directories,
            scan_limited: scan.limited,
            initial_url,
            session,
            remote,
        })
    }

    /// Main-thread completion of `open`.
    pub fn apply_open(&mut self, store: &mut SettingsStore, opened: OpenedProject) {
        if let Some(workspace) = opened.remote {
            // `remote = workspace; buildExecutor.use(workspace.executor)`.
            self.workspace_executor.use_remote(Some(workspace.executor.clone()));
            self.remote = Some(*workspace);
        }
        self.load_project_commands(store, &opened.root);
        self.project_url = Some(opened.root.clone());
        self.project_files = opened.files;
        self.project_dirs = opened.directories;
        self.project_scan_limited = opened.scan_limited;
        self.files_revision += 1;
        // A superseded open of the same file may have released the entry
        // this session shares with it.
        let _ = self.registry.register(&opened.root, &opened.session);
        self.registered_sessions = vec![opened.session.clone()];
        // `capabilityBroker`/`capabilityLease` (PitexApp.swift:369-383):
        // issue readWrite for the selected path, fall back to readOnly, then
        // begin access; the lease gates `canSave`/read-write state.
        let capability = self
            .files
            .issue_capability(&opened.selected, app_ports::FileCapabilityAccess::ReadWrite)
            .or_else(|_| {
                self.files.issue_capability(
                    &opened.selected,
                    app_ports::FileCapabilityAccess::ReadOnly,
                )
            });
        self.capability_lease = capability
            .ok()
            .and_then(|cap| self.files.begin_access(&cap).ok());
        self.read_write = self
            .capability_lease
            .as_ref()
            .map(|lease| lease.access == app_ports::FileCapabilityAccess::ReadWrite)
            .unwrap_or(false);
        self.active_document_url = Some(opened.initial_url.clone());
        self.open_documents = vec![opened.initial_url];
        self.document_snapshot = Some(opened.session.snapshot());
        self.apply_build_resolution(opened.resolution);
        self.build_state =
            WorkspaceBuildState::Unavailable("No build has run yet for this project.".into());
        self.synctex_state = WorkspaceSyncTeXState::Unavailable(
            "SyncTeX is unavailable until a successful build produces matching metadata.".into(),
        );
        self.phase = WorkspacePhase::Ready;
        self.restore_built_preview_with(opened.built_pdf);
        self.record_recent(store, &opened.selected);
        self.project_resolver = opened.resolver;
        self.label_scan_cache = opened.label_scan;
        self.refresh_structure_with(BibliographyUpdate::Parsed(
            opened.bibliography_items,
            opened.bibliography_cache_key,
        ));
        if let Some(cb) = &mut self.on_active_document_changed {
            cb();
        }
        self.emit_snapshot();
    }

    pub fn open_failed(&mut self, error: String) {
        self.close();
        self.phase = WorkspacePhase::Failed(error);
    }

    pub fn is_activating(&self) -> bool {
        self.activating.is_some()
    }

    pub fn activate_document(&mut self, url: PathBuf, sink: Sender<WorkspaceMessage>) {
        self.activation_generation += 1;
        // Explicit tab selection retires any in-flight inverse SyncTeX query
        // so a late reply for an earlier chapter cannot reverse the choice.
        self.synctex_query_seq.set(self.synctex_query_seq.get().wrapping_add(1));
        self.activating = None;
        // A jump belongs to the activation that parked it, never to a later one.
        self.pending_jump = None;
        let Some(root) = self.project_url.clone() else { return };
        let Some(url) = self.resolve_project_url(&url) else { return };
        if self.active_document_url.as_ref() == Some(&url) {
            return;
        }
        // Activating a real document dismisses a commit-diff overlay —
        // the user asked to see the document, not the diff.
        self.git_close_diff();
        // Keep the workspace mounted when switching sources: a loading phase
        // destroys the split view and PDF view, losing their size and position.
        let registry = self.registry.clone();
        let files = self.project_files.clone();
        let pinned = self.pinned_build_target.clone();
        let preferred = self.automatic_build_target.clone();
        let existing_session = self.session_for_url(&url);
        let mut open_texts: HashMap<PathBuf, String> = HashMap::new();
        for snapshot in self.registered_sessions.iter().map(|s| s.snapshot()) {
            if snapshot.save_state != DocumentSaveState::Clean {
                open_texts.insert(standardize(root.join(snapshot.path.raw_value())), snapshot.text.into());
            }
        }
        let mut resolver = self.project_resolver.clone_snapshots();
        let cached_label_stamps: HashMap<PathBuf, Option<std::time::SystemTime>> = self
            .label_scan_cache
            .iter()
            .map(|(file, (mtime, _, _))| (file.clone(), *mtime))
            .collect();
        let existing_bib_key = self.bibliography_cache_key.clone();
        let skip_pdf_prefetch = self.displaying_editing_preview();
        let bound_pdf_name = self
            .synctex_binding
            .is_some()
            .then(|| self.latest_built_pdf_name.clone())
            .flatten();
        let generation = self.activation_generation;
        self.activating = Some(url.clone());
        std::thread::spawn(move || {
            let result = (|| -> Result<ActivatedDocument, WorkspaceOpenError> {
                let (session, text) = if let Some(session) = existing_session {
                    let snap = session.snapshot();
                    let text = (snap.save_state != DocumentSaveState::Clean)
                        .then(|| snap.text.to_string());
                    (session, text)
                } else {
                    let text = Self::read_exact_utf8(&url)?;
                    let file = Self::project_file(&url, &root)?;
                    let session = registry
                        .open(&root, &file, text.clone(), Some(DiskContentHash::hashing(&text)))
                        .map_err(|_| WorkspaceOpenError::UnreadableProject)?;
                    (session, Some(text))
                };
                if let Some(text) = text {
                    open_texts.insert(standardize(url.clone()), text);
                }
                resolver.reuse_unchanged(open_texts);
                let resolution = Self::resolve_build_target_with(
                    &mut resolver,
                    Some(&url),
                    None,
                    &files,
                    preferred.as_deref(),
                    Some(&root),
                );
                let target_main = pinned
                    .as_deref()
                    .or(resolution.0.as_ref().ok().and_then(|m| m.as_deref()));
                let built_pdf = (!skip_pdf_prefetch)
                    .then(|| {
                        target_main.and_then(|main| {
                            let already_bound = bound_pdf_name.as_deref().is_some_and(|bound| {
                                Self::relative_path(main, &root).ok().is_some_and(|rel| {
                                    let sibling = Path::new(rel.raw_value())
                                        .with_extension("pdf")
                                        .to_string_lossy()
                                        .into_owned();
                                    let live = LiveRunContext::for_source(rel.raw_value()).output_pdf;
                                    bound == sibling || bound == live
                                })
                            });
                            if already_bound {
                                None
                            } else {
                                Self::built_pdf_bytes(&root, main)
                            }
                        })
                    })
                    .flatten();
                let bib_files = resolver.bibliography_files(target_main.or(Some(&url)), &files);
                let bib_key = Self::bibliography_key(&bib_files, Some(&root));
                let bibliography = if bib_key.is_some() && existing_bib_key == bib_key {
                    None
                } else {
                    Some(Self::read_bibliography_with_key(&bib_files, Some(&root)))
                };
                let label_scan =
                    Self::scan_project_labels_with(&files, Some(&cached_label_stamps), &resolver);
                Ok(ActivatedDocument {
                    url,
                    session,
                    resolution,
                    bibliography,
                    label_scan,
                    resolver,
                    built_pdf,
                })
            })();
            let _ = sink.send(WorkspaceMessage::ActivateFinished {
                generation,
                root,
                result: result.map_err(|e| e.to_string()),
            });
        });
    }

    /// Applies the latest activation's result and returns it with the
    /// session to attach; `None` for a superseded one, whose session is
    /// released unless a tab or the newer request for the same file uses it.
    pub fn finish_activate(
        &mut self,
        generation: u64,
        root: PathBuf,
        result: Result<ActivatedDocument, String>,
    ) -> Option<Result<DocumentSession, String>> {
        if generation != self.activation_generation {
            if let Ok(stale) = result {
                let in_use = self.registered_sessions.iter().any(|s| s.same_session(&stale.session))
                    || self
                        .activating
                        .as_ref()
                        .is_some_and(|a| Self::same_document_url(a, &stale.url));
                if !in_use {
                    let _ = self.registry.close(&root, &stale.session);
                }
            }
            return None;
        }
        self.activating = None;
        Some(result.map(|mut activated| {
            // A tab that opened this path meanwhile owns it: show that
            // session and tab spelling, never a second one for the same file.
            if let Some(tab_url) = self.canonical_tab_url(&activated.url) {
                activated.url = tab_url;
            }
            let was_open = if let Some(open) = self.session_for_url(&activated.url) {
                if !open.same_session(&activated.session) {
                    let _ = self.registry.close(&root, &activated.session);
                }
                activated.session = open;
                true
            } else {
                false
            };
            let url = activated.url.clone();
            let _ = self.registry.register(&root, &activated.session);
            let session = activated.session.clone();
            self.apply_activate(activated);
            // A disk change that landed while the first activation was in
            // flight had no registered session to update; check once now.
            if !was_open {
                self.process_disk_change(&url);
            }
            session
        }))
    }

    pub fn apply_activate(&mut self, activated: ActivatedDocument) {
        if !self
            .registered_sessions
            .iter()
            .any(|s| s.same_session(&activated.session))
        {
            self.registered_sessions.push(activated.session.clone());
        }
        self.active_document_url = Some(activated.url.clone());
        self.files_revision += 1; // Refresh the active row even when its build target is unchanged.
        if !self.open_documents.contains(&activated.url) {
            self.open_documents.push(activated.url);
        }
        self.document_snapshot = Some(activated.session.snapshot());
        self.apply_build_resolution(activated.resolution);
        self.phase = WorkspacePhase::Ready;
        self.restore_built_preview_with(activated.built_pdf);
        self.project_resolver = activated.resolver;
        self.label_scan_cache.extend(activated.label_scan);
        let bib_update = match activated.bibliography {
            Some((items, key)) => BibliographyUpdate::Parsed(items, key),
            None => BibliographyUpdate::Unchanged,
        };
        self.refresh_structure_with(bib_update);
        if let Some(cb) = &mut self.on_active_document_changed {
            cb();
        }
        self.emit_snapshot();
        // Deferred jump from inverse SyncTeX.
        if let Some((line, column)) = self.pending_jump.take() {
            if let Some(cb) = &mut self.on_jump_to {
                cb(line, column);
            }
        }
    }

    // ── Save / conflict ──

    pub fn save(&mut self) {
        self.save_active(false);
    }

    pub fn save_from_autosave(&mut self) {
        self.save_active(true);
    }

    fn save_active(&mut self, from_autosave: bool) {
        if !self.can_save() {
            return;
        }
        let (Some(url), Some(snapshot)) = (
            self.active_document_url.clone(),
            self.document_snapshot.as_ref(),
        ) else {
            return;
        };
        let path = snapshot.path.clone();
        self.save_session_at(&path, url, from_autosave);
    }

    fn save_session_at(&mut self, path: &NormalizedRelativePath, url: PathBuf, from_autosave: bool) {
        let Some(session) = self
            .registered_sessions
            .iter()
            .find(|s| s.path() == path)
            .cloned()
        else {
            return;
        };
        if from_autosave {
            self.pending_autosave_paths.insert(path.clone());
        } else {
            self.pending_autosave_paths.remove(path);
        }
        let path = path.clone();
        let writes = self.writes.clone();
        // The write (two fsyncs) runs off the main thread; the result comes
        // back through `apply_save_finished`. Without an event loop (tests)
        // it runs inline.
        match self.sink() {
            Some(sink) => {
                self.pending_writes.retain(|handle| !handle.is_finished());
                let ended = self.note_save_under_way(Some(path.clone()));
                self.pending_writes.push(std::thread::spawn(move || {
                    let result = writes.write(&session, &url, false);
                    let _ = ended.send(result.clone().problem(&session).map_or(Ok(Vec::new()), Err));
                    let _ = sink.send(WorkspaceMessage::SaveFinished { path, result });
                }));
            }
            None => {
                let result = writes.write(&session, &url, false);
                self.apply_save_finished(&path, result);
            }
        }
    }

    fn note_save_under_way(
        &mut self,
        path: Option<NormalizedRelativePath>,
    ) -> Sender<Result<Vec<String>, String>> {
        let (ended, outcome) = std::sync::mpsc::channel();
        self.saves_under_way.push(SaveUnderWay { path, outcome });
        ended
    }

    /// Drops the saves of `path` that have ended: the window tells about them.
    fn forget_ended_saves(&mut self, path: Option<&NormalizedRelativePath>) {
        self.saves_under_way.retain(|save| {
            save.path.as_ref() != path
                || matches!(save.outcome.try_recv(), Err(std::sync::mpsc::TryRecvError::Empty))
        });
    }

    /// Waits, on a worker, for the saves under way of the documents in
    /// `targets`. An error when one of them failed: the files are older than
    /// what the user saved.
    pub(crate) fn wait_for_saves_under(
        &mut self,
        targets: &[PathBuf],
    ) -> impl FnOnce() -> Result<(), String> + Send + 'static {
        let root = self.project_url.clone().unwrap_or_default();
        let targets: Vec<PathBuf> = targets.iter().cloned().map(standardize).collect();
        let covered = move |path: &str| {
            let url = standardize(remote_core::join_relative(&root, path));
            targets.iter().any(|target| url.starts_with(target))
        };
        let (awaited, others): (Vec<_>, Vec<_>) = std::mem::take(&mut self.saves_under_way)
            .into_iter()
            .partition(|save| save.path.as_ref().map_or(true, |path| covered(path.raw_value())));
        self.saves_under_way = others;
        move || {
            let outcomes: Vec<_> = awaited.iter().filter_map(|save| save.outcome.recv().ok()).collect();
            for outcome in outcomes {
                if let Some(path) = outcome?.iter().find(|path| covered(path)) {
                    return Err(format!("The file {path} changed on disk while saving. Resolve the conflict first."));
                }
            }
            Ok(())
        }
    }

    /// `std::fs::copy` in turn with the saves of the same document: Windows
    /// refuses to replace a file that a copy holds open.
    pub(crate) fn copy_between_saves(&self) -> impl Fn(&Path, &Path) -> std::io::Result<u64> + Send + 'static {
        let writes = self.writes.clone();
        let root = self.project_url.clone().unwrap_or_default();
        let open: HashSet<NormalizedRelativePath> = self.registered_sessions.iter().map(|s| s.path().clone()).collect();
        move |from, to| {
            let lock = Self::relative_path(from, &root)
                .ok()
                .filter(|path| open.contains(path))
                .map(|path| writes.lock_of(&path));
            let _serialized = lock.as_ref().map(|lock| lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner()));
            std::fs::copy(from, to)
        }
    }

    /// Publishes a finished save: the session already holds the committed
    /// state (edits typed during the write included), so the active
    /// document simply re-reads it.
    pub fn apply_save_finished(&mut self, path: &NormalizedRelativePath, result: SaveResult) {
        const MAX_AUTOSAVE_LOCK_RETRIES: u8 = 6;
        self.forget_ended_saves(Some(path));
        let from_autosave = self.pending_autosave_paths.remove(path);
        let Some(session) = self.registered_sessions.iter().find(|s| s.path() == path).cloned()
        else {
            return;
        };
        let mut retry_locked = false;
        let mut show_lock_error = false;
        if let SaveResult::Locked(_) = &result {
            if self.is_building() || self.active_run.is_some() {
                if !self.deferred_saves.contains(path) {
                    self.deferred_saves.push(path.clone());
                }
                retry_locked = true;
            } else {
                let retries = self.autosave_lock_retries.entry(path.clone()).or_insert(0);
                *retries = retries.saturating_add(1);
                retry_locked = *retries <= MAX_AUTOSAVE_LOCK_RETRIES;
                show_lock_error = !from_autosave || !retry_locked;
            }
        } else if matches!(result, SaveResult::Saved | SaveResult::Skipped) {
            self.deferred_saves.retain(|p| p != path);
            self.autosave_lock_retries.remove(path);
        }
        // Autosave does not retry a permanent failure until the next edit or
        // build completion; transient sharing locks may still retry.
        let suppress_autosave = matches!(
            result,
            SaveResult::PermissionFailure(_)
                | SaveResult::InterruptedWrite(_)
                | SaveResult::TooLarge(_)
                | SaveResult::CommitFailed(_)
        ) || (matches!(result, SaveResult::Locked(_)) && !retry_locked);
        let autosave = if suppress_autosave {
            self.on_autosave_schedule.take()
        } else {
            None
        };
        if self.document_snapshot.as_ref().is_some_and(|s| &s.path == path) {
            self.set_snapshot(session.snapshot());
        }
        if suppress_autosave {
            self.on_autosave_schedule = autosave;
        }
        match result {
            SaveResult::Saved | SaveResult::Skipped => {}
            SaveResult::Conflict => {
                self.synctex_state = WorkspaceSyncTeXState::Stale(
                    "The source changed on disk; SyncTeX locations may be stale.".into(),
                );
            }
            SaveResult::PermissionFailure(path) => {
                self.save_failure = Some(WorkspaceOpenError::SavePermissionDenied(path).to_string())
            }
            SaveResult::Locked(path) => {
                if show_lock_error {
                    self.save_failure = Some(WorkspaceOpenError::SaveLocked(path).to_string());
                }
            }
            SaveResult::InterruptedWrite(path) => {
                self.save_failure = Some(WorkspaceOpenError::SaveInterrupted(path).to_string())
            }
            SaveResult::TooLarge(path) => {
                self.save_failure = Some(WorkspaceOpenError::SaveTooLarge(path).to_string())
            }
            SaveResult::CommitFailed(reason) => self.save_failure = Some(reason),
        }
    }

    /// Blocks until every save worker has finished writing and committing.
    pub fn wait_for_pending_writes(&mut self) {
        for handle in self.pending_writes.drain(..) {
            let _ = handle.join();
        }
    }

    /// `resolveConflict(useDiskVersion:)` — verbatim port.
    pub fn resolve_conflict(&mut self, use_disk_version: bool) {
        let Some(snapshot) = self.document_snapshot.clone() else { return };
        if snapshot.save_state != DocumentSaveState::Conflicted {
            return;
        }
        let Some(url) = self.active_document_url.clone() else { return };
        let Some(session) = self
            .registered_sessions
            .iter()
            .find(|s| s.path() == &snapshot.path)
            .cloned()
        else {
            return;
        };
        if use_disk_version {
            // The adopted disk text supersedes whatever this app last wrote.
            self.writes.own().remove(&snapshot.path);
            match Self::read_exact_utf8(&url) {
                Ok(disk_text) => match session.apply(
                    DocumentMutation::ResolveConflict {
                        text: disk_text.clone(),
                        disk_baseline_hash: DiskContentHash::hashing(&disk_text),
                    },
                    snapshot.revision,
                ) {
                    Ok(updated) => self.set_snapshot(updated),
                    Err(e) => {
                        self.save_failure = Some(format!("The conflict could not be resolved: {e}"))
                    }
                },
                Err(_) if Self::observes_missing(&snapshot) => {
                    self.save_failure =
                        Some("The file was deleted on disk. Keep Mine writes your version again.".into())
                }
                Err(e) => {
                    self.save_failure = Some(format!("The conflict could not be resolved: {e}"))
                }
            }
        } else if !self.read_write {
            self.save_failure = Some(READ_ONLY_PROJECT.into());
        } else {
            // Through the serialized writer: it waits for an in-flight save
            // of this file and clears exactly the conflict it resolves.
            match self.writes.write(&session, &url, true) {
                SaveResult::Saved | SaveResult::Skipped => self.set_snapshot(session.snapshot()),
                SaveResult::CommitFailed(e) => {
                    self.save_failure = Some(format!("The conflict could not be resolved: {e}"))
                }
                // The disk moved again: the conflict now names the newer
                // version, which the next Keep Mine may overwrite.
                SaveResult::Conflict => {
                    self.set_snapshot(session.snapshot());
                    self.save_failure = Some(
                        "The file changed on disk again. Choose Keep Mine again to replace the newer version.".into(),
                    )
                }
                _ => {
                    self.save_failure = Some("The conflicted file could not be written to disk.".into())
                }
            }
        }
    }

    fn observes_missing(snapshot: &DocumentSnapshot) -> bool {
        matches!(
            snapshot.conflict,
            Some(
                DocumentConflict::ExternalModification { observed_disk: None, .. }
                    | DocumentConflict::SaveCollision { observed_disk: None, .. }
            )
        )
    }

    // ── Remote session (RemoteSupport.swift port) ────────────────────────

    /// Detach only after the UI has completed its forced explicit Save.
    fn end_remote_session(&mut self) {
        self.remote = None;
        self.remote_saved_edit_revision = None;
        self.remote_saved_build_source = None;
        self.remote_saved_magic = None;
        self.workspace_executor.use_remote(None);
    }

    /// Whether `url` has an un-uploaded local disk rewrite pending for SSH push.
    pub fn has_pending_disk_upload(&self, url: &Path) -> bool {
        self.pending_disk_uploads.contains(&standardize(url.to_path_buf()))
    }

    /// True when a remote workspace has unsaved buffers, pending disk-only
    /// writes, or mirror files that differ from the last synced manifest.
    /// Closing a clean, already-synced remote project needs no SSH push.
    pub fn has_pending_remote_uploads(&self) -> bool {
        let Some(remote) = &self.remote else { return false };
        if self.has_unsaved_sessions() || !self.pending_disk_uploads.is_empty() {
            return true;
        }
        let Some(root) = &self.project_url else { return false };
        let candidates = self
            .registered_sessions
            .iter()
            .map(|s| s.path().raw_value().to_string())
            .chain(self.project_files.iter().filter_map(|url| {
                Self::relative_path(url, root)
                    .ok()
                    .map(|rel| rel.raw_value().to_string())
            }))
            .collect::<Vec<_>>();
        remote.sync.has_unsynced_changes(candidates.iter().map(String::as_str))
    }

    /// Remote Save uploads, then builds only when it commits a TeX build
    /// input — the active document or any dirty session it writes with it.
    /// Saving notes.md alone just uploads it.
    pub fn save_starts_build(&self) -> bool {
        let dirty = self
            .registered_sessions
            .iter()
            .map(|s| s.snapshot())
            .filter(|s| s.save_state == DocumentSaveState::Dirty)
            .map(|s| s.path);
        self.document_snapshot
            .iter()
            .map(|s| s.path.clone())
            .chain(dirty)
            .any(|path| Self::is_build_input(Path::new(path.raw_value())))
    }

    /// The source-upload entry point for an explicit Save, Save All, manual
    /// Build, or the forced Save before close. Internal persistence and
    /// background activity never call this method; disk-only edits upload
    /// through `push_remote`. The build that follows compiles `build_source`
    /// while the project has it, otherwise the current target.
    pub fn save_remote_sources(&mut self, build_source: Option<PathBuf>) -> Result<(), String> {
        if self.remote.is_none() {
            return Ok(());
        }
        if self.is_building() {
            return Err("Wait for the current remote build to finish before saving.".into());
        }
        self.wait_for_pending_writes();
        // The device check covers what this Save writes or uploads: a clean
        // tab whose file changed on the device is none of its business.
        let written: HashSet<String> = self
            .registered_sessions
            .iter()
            .map(|session| session.snapshot())
            .filter(|snapshot| snapshot.save_state != DocumentSaveState::Clean)
            .map(|snapshot| snapshot.path.raw_value().to_string())
            .collect();
        if let Some(problem) = self.persist_dirty_sessions() {
            return Err(problem);
        }
        self.refresh_build_target();
        self.remote_saved_edit_revision = Some(self.embedded.edit_revision);
        self.remote_saved_build_source =
            build_source.filter(|url| url.is_file()).or_else(|| self.build_source_url());
        // Capture the magic comments of the exact saved version we are
        // uploading, so edits typed during the upload cannot change the
        // remote build's engine directive.
        self.remote_saved_magic = self
            .remote_saved_build_source
            .as_deref()
            .and_then(read_text_capped)
            .map(|text| build_core::TeXMagicComments::parse_header(&text));
        let project_root = self.project_url.clone().ok_or_else(|| "No project is open.".to_string())?;
        // Collect only lightweight session descriptors on the main thread;
        // disk reads and SHA-256 hashing run on the upload worker.
        let sessions: Vec<(String, PathBuf, bool)> = self
            .registered_sessions
            .iter()
            .map(|session| {
                let path = session.path().raw_value().to_string();
                let url = remote_core::join_relative(&project_root, &path);
                let is_clean = session.snapshot().save_state == DocumentSaveState::Clean;
                (path, url, is_clean)
            })
            .collect();
        let remote = self.remote.as_mut().unwrap();
        if remote.last_pull.is_none() {
            if let crate::remote::RemoteStatus::Offline(reason) = &remote.status {
                remote
                    .pending_offline_reason
                    .get_or_insert_with(|| reason.clone());
            }
        }
        remote.status = crate::remote::RemoteStatus::Syncing;
        let sync = remote.sync.clone();
        let root = sync.mirror.directory.clone();
        let upload = move || {
            let canonical_root = std::fs::canonicalize(&project_root).map_err(|e| e.to_string())?;
            let mut expected = HashMap::new();
            for (path, url, is_clean) in sessions {
                let metadata = match std::fs::symlink_metadata(&url) {
                    Ok(meta) => meta,
                    // A clean tab whose file was already removed on the
                    // device has nothing to upload and must not block saves.
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound && is_clean => continue,
                    Err(e) => return Err(format!("Cannot save {path} remotely: {e}")),
                };
                if remote_core::RemoteSyncRules::is_excluded_path(&path)
                    || !metadata.is_file()
                    || metadata.len() >= remote_core::RemoteSyncRules::MAXIMUM_FILE_SIZE
                    || !std::fs::canonicalize(&url).map_err(|e| e.to_string())?.starts_with(&canonical_root)
                {
                    return Err(format!("Cannot save {path} remotely: SSH supports regular project files smaller than 50 MB."));
                }
                let bytes = document_session_core::read_regular_file(&url, remote_core::RemoteSyncRules::MAXIMUM_FILE_SIZE)
                    .map_err(|e| format!("Cannot read {path} for remote Save: {e}"))?;
                expected.insert(path, remote_core::sha256_hex(&bytes));
            }
            let report = sync.push().map_err(|e| e.to_string())?;
            if report.conflicts.is_empty() {
                retain_uploads_to_verify(&mut expected, &report, &written)?;
                sync.verify_uploaded(&expected).map_err(|e| e.to_string())?;
            }
            Ok(report.conflicts)
        };
        if let Some(sink) = self.sink() {
            let ended = self.note_save_under_way(None);
            std::thread::spawn(move || {
                let result = upload();
                let _ = ended.send(result.clone());
                let _ = sink.send(WorkspaceMessage::RemoteSaveFinished { root, result });
            });
            Ok(())
        } else {
            let result = upload();
            self.apply_remote_push(&root, result.clone());
            match result {
                Ok(conflicts) if conflicts.is_empty() => Ok(()),
                Ok(conflicts) => Err(format!("Remote save conflicts: {}", conflicts.join(", "))),
                Err(error) => Err(error),
            }
        }
    }

    /// `pullRemote` — bring down changes made on the device; the dispatch
    /// then adopts them in open documents (clean ones reload, dirty ones
    /// flag a conflict).
    pub fn pull_remote(&mut self) {
        let Some(remote) = self.remote.as_mut() else { return };
        remote.status = crate::remote::RemoteStatus::Syncing;
        let sync = remote.sync.clone();
        let root = remote.sync.mirror.directory.clone();
        if let Some(sink) = self.sink() {
            std::thread::spawn(move || {
                let _ = sink.send(WorkspaceMessage::RemotePullFinished {
                    root,
                    result: sync.pull().map_err(|e| e.to_string()),
                });
            });
        }
    }

    /// Uploads, on a worker thread, the files disk-only edits wrote (Replace
    /// all, TODO edits, reference updates): nothing marks them unsaved, so no
    /// Save would. Other pending mirror changes stay local, and a running
    /// build finishes reading its sources first (the build's end calls this
    /// again).
    pub fn push_remote(&mut self) {
        if (self.pending_disk_uploads.is_empty() && self.pending_save_as_verifications.is_empty())
            || self.is_building()
        {
            return;
        }
        let written = std::mem::take(&mut self.pending_disk_uploads);
        let pending_verifications = std::mem::take(&mut self.pending_save_as_verifications);
        let Some(root) = self.project_url.clone() else { return };
        // Absolute paths: anything left from an earlier project drops out here.
        let mut paths: Vec<String> = written
            .iter()
            .filter_map(|url| Self::relative_path(url, &root).ok())
            .map(|relative| relative.raw_value().to_string())
            .collect();
        let mut verifications: Vec<(String, Vec<u8>)> = Vec::new();
        for (url, bytes) in pending_verifications {
            if let Ok(relative) = Self::relative_path(&url, &root) {
                let rel = relative.raw_value().to_string();
                if !paths.contains(&rel) {
                    paths.push(rel.clone());
                }
                verifications.push((rel, bytes));
            }
        }
        let Some(remote) = self.remote.as_mut() else { return };
        if remote.last_pull.is_none() {
            if let crate::remote::RemoteStatus::Offline(reason) = &remote.status {
                remote
                    .pending_offline_reason
                    .get_or_insert_with(|| reason.clone());
            }
        }
        remote.status = crate::remote::RemoteStatus::Syncing;
        let sync = remote.sync.clone();
        let mirror_root = sync.mirror.directory.clone();
        let run = move || -> Result<Vec<String>, String> {
            let report = sync.push_paths(&paths).map_err(|e| e.to_string())?;
            for (path, bytes) in &verifications {
                if report.conflicts.iter().any(|conflict| conflict == path) {
                    continue;
                }
                sync.verify_saved_as(path, bytes, &report)
                    .map_err(|e| e.to_string())?;
            }
            Ok(report.conflicts)
        };
        if let Some(sink) = self.sink() {
            let ended = self.note_save_under_way(None);
            std::thread::spawn(move || {
                let result = run();
                let _ = ended.send(result.clone());
                let _ = sink.send(WorkspaceMessage::RemotePushFinished { root: mirror_root, result });
            });
        } else {
            let result = run();
            self.apply_remote_push(&mirror_root, result);
        }
    }

    /// Window came forward: pull when the last pull is over a minute old
    /// (`pullRemoteIfStale`).
    pub fn pull_remote_if_stale(&mut self) {
        // A pull during a remote build would download the outputs the build
        // is still writing and make its own placement see them as an edit.
        let stale = self
            .remote
            .as_ref()
            .map(|r| {
                !self.is_building()
                    && !matches!(r.status, crate::remote::RemoteStatus::Syncing)
                    && r.last_pull
                        .map(|t| t.elapsed() > std::time::Duration::from_secs(60))
                        .unwrap_or(true)
            })
            .unwrap_or(false);
        if stale {
            self.pull_remote();
        }
    }

    /// `resolveRemoteConflict` — settle one conflicting file either way.
    pub fn resolve_remote_conflict(&mut self, path: String, keep_local: bool) {
        let Some(remote) = self.remote.as_mut() else { return };
        if remote.last_pull.is_none() {
            if let crate::remote::RemoteStatus::Offline(reason) = &remote.status {
                remote
                    .pending_offline_reason
                    .get_or_insert_with(|| reason.clone());
            }
        }
        remote.status = crate::remote::RemoteStatus::Syncing;
        let sync = remote.sync.clone();
        // Taken at the click: a pull running now may find newer content.
        let seen = remote.conflicts.get(&path).cloned();
        let root = remote.sync.mirror.directory.clone();
        if let Some(sink) = self.sink() {
            std::thread::spawn(move || {
                let _ = sink.send(WorkspaceMessage::RemoteResolveFinished {
                    root,
                    keep_local,
                    result: if keep_local {
                        sync.accept_reported_conflict(&path, seen)
                    } else {
                        sync.resolve(&path, false)
                    }.map_err(|e| e.to_string()),
                });
            });
        }
    }

    /// Applies a finished push — ignores results from a session that
    /// already closed.
    pub fn apply_remote_push(&mut self, root: &Path, result: Result<Vec<String>, String>) {
        self.forget_ended_saves(None);
        let Some(remote) = self.remote.as_mut() else { return };
        if remote.sync.mirror.directory != root {
            return;
        }
        match result {
            Ok(_) => {
                remote.conflicts = remote.sync.reported_conflicts();
                if remote.last_pull.is_none() {
                    if let Some(reason) = remote.pending_offline_reason.clone() {
                        remote.status = crate::remote::RemoteStatus::Offline(reason);
                    } else if !matches!(remote.status, crate::remote::RemoteStatus::Offline(_)) {
                        remote.status = crate::remote::RemoteStatus::Synced;
                    }
                } else {
                    remote.status = crate::remote::RemoteStatus::Synced;
                }
            }
            Err(error) => remote.status = crate::remote::RemoteStatus::Offline(error),
        }
    }

    /// Applies a finished pull — returns `changedLocally` so the dispatch
    /// can adopt the new bytes in open sessions.
    pub fn apply_remote_pull(
        &mut self,
        root: &Path,
        result: Result<remote_core::SyncReport, String>,
    ) -> bool {
        let project_root = self.project_url.clone();
        let Some(remote) = self.remote.as_mut() else { return false };
        if remote.sync.mirror.directory != root {
            return false;
        }
        match result {
            Ok(report) => {
                remote.note_pull(&report);
                let deleted = report.deleted.clone();
                let changed = report.changed_locally();
                if !deleted.is_empty() {
                    if let Some(proj) = project_root {
                        let deleted_set: HashSet<&str> = deleted.iter().map(String::as_str).collect();
                        let before = self.project_files.len();
                        self.project_files.retain(|file| {
                            Self::relative_path(file, &proj)
                                .ok()
                                .is_none_or(|rel| !deleted_set.contains(rel.raw_value()))
                        });
                        if self.project_files.len() != before {
                            self.files_revision += 1;
                        }
                    }
                }
                changed
            }
            Err(error) => {
                remote.last_pull = None;
                remote.pending_offline_reason = Some(error.clone());
                remote.status = crate::remote::RemoteStatus::Offline(error);
                false
            }
        }
    }

    /// Applies a `GitRefreshed` result — shared by the GTK dispatch and
    /// model-level tests. Returns true when repo state was cleared (the
    /// "not a repository" page and remote-unreachable handling differ:
    /// a remote transport failure keeps the last status and surfaces the
    /// SSH error instead). Request/context guards stay in the dispatch.
    pub fn apply_git_refreshed(
        &mut self,
        result: &Result<Option<GitRefresh>, String>,
    ) -> bool {
        self.git_refresh_pending.set(false);
        let cleared = |model: &mut Self| {
            model.git_status = None;
            model.git_commits.clear();
            model.git_branches.clear();
            model.git_stashes.clear();
            // `clearGitHistoryState` — expanded rows and an open diff
            // refer to a repo that may be gone.
            model.git_expanded_commits.clear();
            model.git_commit_files.clear();
            model.git_commit_files_busy.clear();
            let old_diff = model.git_diff.take();
            if let Some(cancel) = model.git_diff_cancel.borrow_mut().take() { cancel.cancel(); }
            if old_diff.is_some() { std::thread::spawn(move || drop(old_diff)); }
        };
        match result {
            Ok(Some(GitRefresh {
                status,
                commits,
                branches,
                stashes,
            })) => {
                let old = self.git_status.replace(status.clone());
                let repo_changed = old.as_ref().map_or(false, |old| old.root != status.root);
                if repo_changed {
                    self.git_expanded_commits.clear();
                    self.git_commit_files.clear();
                    self.git_commit_files_busy.clear();
        self.git_head_text = None;
        self.git_head_doc = None;
        self.git_head_request.set(self.git_head_request.get().wrapping_add(1));
        self.git_stashes.clear();
        self.active_line_blame = None;
        self.git_blame_request.set(self.git_blame_request.get().wrapping_add(1));
                    let old_diff = self.git_diff.take();
                    if let Some(cancel) = self.git_diff_cancel.borrow_mut().take() { cancel.cancel(); }
                    if old_diff.is_some() { std::thread::spawn(move || drop(old_diff)); }
                }
                if old.as_ref().map_or(false, |old| !Arc::ptr_eq(old, status)) {
                    std::thread::spawn(move || drop(old));
                }
                if let Some(commits) = commits {
                    self.git_commits = commits.clone();
                    let hashes: std::collections::HashSet<&str> = commits.iter().map(|c| c.full_hash.as_str()).collect();
                    self.git_commit_files.retain(|hash, _| hashes.contains(hash.as_str()));
                    self.git_commit_files_busy.retain(|hash| hashes.contains(hash.as_str()));
                    self.git_expanded_commits.retain(|hash| hashes.contains(hash.as_str()));
                }
                if let Some(branches) = branches { self.git_branches = branches.clone(); }
                self.git_stashes = stashes.clone();
                // A successful poll clears only a transient refresh error;
                // an operation failure (push/pull/commit) stays visible.
                if self.git_error.is_some() && self.git_error == self.git_refresh_error {
                    self.git_error = None;
                }
                self.git_refresh_error = None;
                repo_changed
            }
            // `Ok(None)` = a real non-zero `rev-parse` — not a repository.
            Ok(None) => {
                cleared(self);
                if self.git_error.is_some() && self.git_error == self.git_refresh_error {
                    self.git_error = None;
                }
                self.git_refresh_error = None;
                true
            }
            Err(error) => {
                self.git_error = Some(error.clone());
                self.git_refresh_error = Some(error.clone());
                if self.remote.is_some() {
                    // The device is unreachable — an SSH error, not
                    // "not a repository"; the last status stays and the
                    // error shows in the pane.
                    false
                } else {
                    cleared(self);
                    true
                }
            }
        }
    }

    /// Applies a finished conflict resolution — returns true when the
    /// local copy changed (`keep_local: false` adopts the remote bytes).
    pub fn apply_remote_resolve(
        &mut self,
        root: &Path,
        keep_local: bool,
        result: Result<Vec<String>, String>,
    ) -> bool {
        let Some(remote) = self.remote.as_mut() else { return false };
        if remote.sync.mirror.directory != root {
            return false;
        }
        match result {
            Ok(_) => {
                remote.conflicts = remote.sync.reported_conflicts();
                if remote.last_pull.is_none() {
                    if let Some(reason) = remote.pending_offline_reason.clone() {
                        remote.status = crate::remote::RemoteStatus::Offline(reason);
                    } else if !matches!(remote.status, crate::remote::RemoteStatus::Offline(_)) {
                        remote.status = crate::remote::RemoteStatus::Synced;
                    }
                } else {
                    remote.status = crate::remote::RemoteStatus::Synced;
                }
                !keep_local
            }
            Err(error) => {
                remote.status = crate::remote::RemoteStatus::Offline(error);
                false
            }
        }
    }

    /// `remote.statusText` — the window-title subtitle.
    pub fn remote_status_text(&self, language: &str) -> String {
        self.remote
            .as_ref()
            .map(|remote| crate::remote::status_text(language, remote))
            .unwrap_or_default()
    }

    /// Detailed offline or partial-sync diagnostic for status tooltips or notices.
    pub fn remote_offline_reason(&self) -> Option<&str> {
        self.remote.as_ref().and_then(|remote| remote.offline_reason())
    }

    /// `recentTitle(for:)` — a mirror's Open Recent label names its device.
    pub fn recent_title(language: &str, url: &Path) -> String {
        crate::remote::recent_title(language, url)
    }

    pub fn close_document(&mut self, url: &Path) {
        let Some(root) = self.project_url.clone() else { return };
        let url = self.canonical_tab_url(url).unwrap_or_else(|| url.to_path_buf());
        // A reply for this tab still in flight holds its session: make it
        // stale so it cannot reopen the discarded draft.
        self.drop_activation_under(&[url.clone()]);
        if let Some(index) = self.session_index_for_url(&url) {
            let session = self.registered_sessions.remove(index);
            let _ = self.registry.close(&root, &session);
        }
        self.open_documents.retain(|u| !Self::same_document_url(u, &url));
        if self
            .active_document_url
            .as_deref()
            .is_some_and(|active| Self::same_document_url(active, &url))
        {
            self.files_revision += 1;
            if let Some(next) = self.open_documents.first().cloned() {
                self.active_document_url = None;
                if let Some(session) = self.session_for_url(&next) {
                    self.active_document_url = Some(next);
                    self.document_snapshot = Some(session.snapshot());
                    self.refresh_build_target();
                    self.phase = WorkspacePhase::Ready;
                    self.restore_built_preview();
                    self.refresh_structure();
                    if let Some(cb) = &mut self.on_active_document_changed {
                        cb();
                    }
                    self.emit_snapshot();
                }
            } else {
                self.active_document_url = None;
                self.document_snapshot = None;
                self.document_project = Default::default();
                self.project_word_count = None;
                if let Some(cb) = &mut self.on_active_document_changed {
                    cb();
                }
            }
        }
    }

    /// Makes the activation in flight stale when its file is one of
    /// `targets` or inside one. Its reply holds the path and session from
    /// before the close or move and would bring them back; a jump parked
    /// for it goes with it.
    fn drop_activation_under(&mut self, targets: &[PathBuf]) {
        let Some(activating) = self.activating.clone().map(standardize) else {
            return;
        };
        if targets
            .iter()
            .any(|t| activating.starts_with(standardize(t.clone())))
        {
            self.activation_generation += 1;
            self.activating = None;
            self.pending_jump = None;
        }
    }

    fn session_index_for_url(&self, url: &Path) -> Option<usize> {
        let root = self.project_url.as_ref()?;
        if let Ok(relative) = Self::relative_path(url, root) {
            if let Some(index) = self.registered_sessions.iter().position(|s| s.path() == &relative) {
                return Some(index);
            }
        }
        // R14W-14: after a case-differing Replace or external case-only rename
        // on NTFS, `relative_path` reflects the new on-disk spelling while the
        // session still carries its original key.
        let norm = standardize(url.to_path_buf());
        self.registered_sessions.iter().position(|s| {
            standardize(remote_core::join_relative(root, s.path().raw_value())) == norm
        })
    }

    pub(crate) fn same_document_url(a: &Path, b: &Path) -> bool {
        a == b || standardize(a.to_path_buf()) == standardize(b.to_path_buf())
    }

    pub(crate) fn canonical_tab_url(&self, url: &Path) -> Option<PathBuf> {
        if self.open_documents.iter().any(|u| u == url) {
            return Some(url.to_path_buf());
        }
        let norm = standardize(url.to_path_buf());
        self.open_documents
            .iter()
            .find(|u| standardize((*u).clone()) == norm)
            .cloned()
    }

    pub(crate) fn canonical_session_url(&self, session: &DocumentSession) -> Option<PathBuf> {
        let root = self.project_url.as_ref()?;
        let url = remote_core::join_relative(root, session.path().raw_value());
        Some(self.canonical_tab_url(&url).unwrap_or(url))
    }

    pub(crate) fn resolve_project_url(&self, url: &Path) -> Option<PathBuf> {
        if let Some(tab) = self.canonical_tab_url(url) {
            return Some(tab);
        }
        if self.project_files.iter().any(|f| f == url) {
            return Some(url.to_path_buf());
        }
        let norm = standardize(url.to_path_buf());
        self.project_files
            .iter()
            .find(|f| standardize((*f).clone()) == norm)
            .cloned()
    }

    pub(crate) fn session_for_url(&self, url: &Path) -> Option<DocumentSession> {
        self.session_index_for_url(url)
            .map(|index| self.registered_sessions[index].clone())
    }

    /// `close` — watchers/monitors are owned by the UI which unsubscribes
    /// first; the model clears all project state like the Swift method.
    pub fn close(&mut self) {
        self.open_generation += 1;
        // The UI completes the forced remote Save before releasing this
        // workspace. Only local writes may still need to finish here.
        self.wait_for_pending_writes();
        self.saves_under_way.clear();
        self.writes.own().clear();
        self.deferred_saves.clear();
        self.pending_autosave_paths.clear();
        self.autosave_lock_retries.clear();
        // While the executor still reaches the device the build runs on.
        self.cancel_build();
        self.pending_disk_uploads.clear();
        self.pending_save_as_verifications.clear();
        self.end_remote_session();
        // Release the capability lease first — `endAccess(capabilityLease)`.
        if let Some(lease) = self.capability_lease.take() {
            let _ = self.files.end_access(lease);
        }
        self.read_write = true;
        // Live work belongs to the closing workspace — pending edits die,
        // a live run is asked to cancel, and its late completion is
        // orphaned so the scheduler slot still frees.
        self.invalidate_live();
        self.reset_embedded_context();
        self.activation_generation += 1;
        self.activating = None;
        let root = self.project_url.take();
        let sessions = std::mem::take(&mut self.registered_sessions);
        if let Some(root) = root {
            for session in sessions {
                let _ = self.registry.close(&root, &session);
            }
        }
        self.project_files.clear();
        self.project_dirs.clear();
        self.project_scan_limited = false;
        self.document_project = Default::default();
        self.project_word_count = None;
        self.files_revision += 1;
        self.open_documents.clear();
        self.active_document_url = None;
        self.document_snapshot = None;
        self.save_failure = None;
        self.outline_items.clear();
        self.label_items.clear();
        self.build_issues.clear();
        self.build_log_text.clear();
        self.static_issues.clear();
        self.lint_issues.clear();
        self.lint_runs.retire();
        self.grammar_issues.clear();
        self.grammar_runs.retire();
        self.project_resolver = TeXProjectResolver::new();
        self.bibliography_items.clear();
        self.bibliography_disk.clear();
        self.todo_items.clear();
        self.git_status = None;
        self.git_commits.clear();
        self.git_branches.clear();
        self.git_commit_message.clear();
        self.git_commit_message_rev = self.git_commit_message_rev.wrapping_add(1);
        self.git_busy = false;
        self.git_suggest_busy = false;
        self.git_error = None;
        self.git_refresh_error = None;
        self.git_context_seq.set(self.git_context_seq.get().wrapping_add(1));
        self.git_refresh_seq.set(self.git_refresh_seq.get().wrapping_add(1));
        self.git_refresh_pending.set(false);
        if let Some(cancel) = self.git_diff_cancel.borrow_mut().take() { cancel.cancel(); }
        let old_cache = std::mem::replace(&mut self.git_cache, Arc::new(std::sync::Mutex::new(crate::git::GitCache::default())));
        std::thread::spawn(move || drop(old_cache));
        // `clearGitHistoryState` — the history overlays refer to commits
        // that may no longer resolve.
        self.git_diff = None;
        self.git_expanded_commits.clear();
        self.git_commit_files.clear();
        self.git_commit_files_busy.clear();
        self.todo_cache.clear();
        self.project_label_keys.clear();
        self.citation_keys.clear();
        self.project_vocabulary = Default::default();
        self.label_scan_cache.clear();
        self.bibliography_cache_key = None;
        self.structure_revision += 1;
        self.synctex_binding = None;
        // The retained artifact belongs to this workspace — the next
        // open must not inherit its PDF.
        self.retained_pdf = None;
        self.latest_built_pdf_name = None;
        self.pinned_build_target = None;
        self.automatic_build_target = None;
        self.build_target_message = None;
        self.console_section = ConsoleSection::Assistant;
        self.phase = WorkspacePhase::NoProject;
    }

    /// File → New inside the open project — `untitled.<ext>` in the
    /// format's own sequence, so .bib/.md don't share the .tex counter.
    /// Returns why the file could not be written.
    pub fn create_document(&mut self, format: NewDocumentFormat, sink: Sender<WorkspaceMessage>) -> Option<String> {
        let root = self.project_url.clone()?;
        if !self.read_write {
            return Some(READ_ONLY_PROJECT.into());
        }
        // Name choice and write as one step against a remote sync commit —
        // the ticket ends with the write so `activate_document` can take
        // its own later.
        let written = {
            let _write_gate = remote_core::MirrorWrites::shared().ticket();
            let url = crate::templates::untitled_path(&root, format.extension());
            std::fs::write(&url, format.initial_text()).map(|()| url)
        };
        match written {
            Ok(url) => {
                if !self.project_files.contains(&url) {
                    self.project_files.push(url.clone());
                    sort_files(&mut self.project_files);
                    self.files_revision += 1;
                }
                if self.remote.is_some() {
                    self.pending_disk_uploads.insert(url.clone());
                    self.push_remote();
                }
                self.activate_document(url, sink);
                None
            }
            // The open project and its unsaved tabs stay on screen.
            Err(e) => Some(e.to_string()),
        }
    }

    /// File → New Document → From Template: the template's main file as
    /// the next untitled .tex plus the companions the project lacks; the
    /// rescan lists new folders such as `chapters/`.
    pub fn create_document_from_template(
        &mut self,
        template: &crate::templates::ProjectTemplate,
        sink: Sender<WorkspaceMessage>,
    ) -> Option<String> {
        let root = self.project_url.clone()?;
        if !self.read_write {
            return Some(READ_ONLY_PROJECT.into());
        }
        let written = {
            let _write_gate = remote_core::MirrorWrites::shared().ticket();
            template.add_document(&root)
        };
        match written {
            Ok(urls) => {
                if self.remote.is_some() {
                    self.pending_disk_uploads.extend(urls.iter().cloned());
                    self.push_remote();
                }
                self.rescan_project();
                self.activate_document(urls[0].clone(), sink);
                None
            }
            // The open project and its unsaved tabs stay on screen.
            Err(e) => Some(e.to_string()),
        }
    }

    /// Raw project-relative POSIX path when `url` lexically targets inside
    /// `root` (even through an excluded folder or a symlink pointing outside
    /// the project, which `relative_path` would reject after canonicalizing).
    fn raw_relative_under(url: &Path, root: &Path) -> Option<String> {
        let lex_url = crate::workspace_ops::lexical_normalize(url);
        for base in [
            crate::workspace_ops::lexical_normalize(root),
            standardize(root.to_path_buf()),
        ] {
            if let Ok(rel) = lex_url.strip_prefix(&base) {
                let parts: Option<Vec<&str>> =
                    rel.components().map(|c| c.as_os_str().to_str()).collect();
                if let Some(parts) = parts {
                    let joined = parts.join("/");
                    if !joined.is_empty() {
                        return Some(joined);
                    }
                }
            }
        }
        // A new file reached through a link to a folder of the project.
        Self::relative_path(&crate::window_ipc::canonical_for_ownership(url), root)
            .ok()
            .map(|rel| rel.raw_value().to_string())
    }

    /// File → Save As…
    pub fn save_as(&mut self, url: PathBuf, sink: Sender<WorkspaceMessage>) -> Option<String> {
        let Some(snapshot) = self.document_snapshot.clone() else { return None };
        if let Some(problem) = self.refuse_save_as(&url, snapshot.text.len() as u64) {
            return Some(problem);
        }
        // Its own name: an ordinary save, so the session takes the new
        // baseline and a change made on disk meanwhile is a conflict (LX-20).
        if let Some(root) = self.project_url.clone() {
            if Self::relative_path(&url, &root).is_ok_and(|rel| rel == snapshot.path) {
                let own = remote_core::join_relative(&root, snapshot.path.raw_value());
                let problem = self.persist_dirty_sessions_matching(|file| file == own);
                if problem.is_none() && self.remote.is_some() {
                    self.pending_disk_uploads.insert(own.clone());
                    self.pending_save_as_verifications
                        .insert(own, snapshot.text.as_bytes().to_vec());
                }
                return problem;
            }
        }
        if let Some(problem) = self.write_save_as(&url, snapshot.text.as_bytes()) {
            return Some(problem);
        }
        if self.project_url.as_ref().is_some_and(|root| Self::relative_path(&url, root).is_ok()) {
            self.activate_document(url, sink);
        }
        None
    }

    /// Saves a recovered draft that has no file here under the name the user
    /// chose; the error to show when it could not be written.
    pub fn save_draft_as(&mut self, url: &Path, text: &str) -> Option<String> {
        self.refuse_save_as(url, text.len() as u64).or_else(|| self.write_save_as(url, text.as_bytes()))
    }

    fn refuse_save_as(&self, url: &Path, byte_count: u64) -> Option<String> {
        if byte_count > MAX_TEXT_BYTES {
            return Some(WorkspaceOpenError::SaveTooLarge(url.display().to_string()).to_string());
        }
        // Validate remote mirror destinations BEFORE writing anything so
        // excluded folders, symlinks, oversized files, and Windows case clashes
        // are rejected cleanly (R14L-16).
        let remote_rel = self
            .project_url
            .as_ref()
            .and_then(|root| Self::raw_relative_under(url, root));
        let in_project = remote_rel.is_some()
            || self
                .project_url
                .as_ref()
                .is_some_and(|root| Self::relative_path(url, root).is_ok());
        if !self.read_write && in_project {
            return Some(READ_ONLY_PROJECT.into());
        }
        // A hard link outside the project is a project file too: the store
        // writes through it (R17L-04).
        if !self.read_write
            && self.project_files.iter().any(|file| crate::workspace_ops::is_same_filesystem_entry(file, url))
        {
            return Some(READ_ONLY_PROJECT.into());
        }
        if let (Some(remote), Some(rel)) = (&self.remote, remote_rel.as_deref()) {
            if let Err(err) = remote.sync.validate_save_as(rel, byte_count) {
                return Some(err.to_string());
            }
        }
        None
    }

    fn write_save_as(&mut self, url: &Path, bytes: &[u8]) -> Option<String> {
        let root = self.project_url.clone();
        {
            let _write_gate = remote_core::MirrorWrites::shared().ticket();
            let in_mirror =
                self.remote.is_some() && root.as_ref().is_some_and(|root| Self::raw_relative_under(url, root).is_some());
            let write_result = if in_mirror {
                AtomicDocumentStore::replace_bytes(bytes, url)
            } else {
                AtomicDocumentStore::replace_bytes_following_symlink(bytes, url)
            };
            if let Err(error) = write_result {
                return Some(error);
            }
        }
        if root.is_some_and(|root| Self::relative_path(url, &root).is_ok()) {
            if self.remote.is_some() {
                self.pending_disk_uploads.insert(url.to_path_buf());
                self.pending_save_as_verifications.insert(url.to_path_buf(), bytes.to_vec());
            }
            if !self.project_files.iter().any(|file| file == url) {
                self.project_files.push(url.to_path_buf());
                sort_files(&mut self.project_files);
                self.files_revision += 1;
            }
            // An open tab of the destination still holds what the file
            // held before: a clean one takes the saved text, one with
            // unsaved edits gets a conflict to resolve.
            self.process_disk_change(url);
        }
        None
    }

    /// Edit → Toggle Line Comment: returns the (UTF-16 range, replacement)
    /// the adapter applies, mirroring `lineRange(for:)` + `%` prefix logic.
    pub fn toggle_line_comment_transform(&self) -> Option<(std::ops::Range<usize>, String)> {
        let text = &self.document_snapshot.as_ref()?.text;
        let (loc, len) = self.editor_selection;
        if loc + len > utf16_len(text) {
            return None;
        }
        let (range_start16, range_len16) = line_range_utf16(text, loc, len);
        let (b0, b1) = utf16_range_to_bytes(text, range_start16, range_len16);
        let block = &text[b0..b1];
        // (content, break) of each line: LF, CRLF and a lone CR each end one.
        let lines: Vec<(&str, &str)> = tex_domain::line_end::lines_with_breaks(block)
            .map(|(start, content_end, end)| (&block[start..content_end], &block[content_end..end]))
            .collect();
        let content_lines: Vec<&str> = lines.iter().map(|(line, _)| *line).filter(|l| !l.trim().is_empty()).collect();
        let all_commented = !content_lines.is_empty()
            && content_lines.iter().all(|l| l.trim_start().starts_with('%'));
        let transformed: String = lines
            .iter()
            .map(|&(line, line_break)| {
                if line.trim().is_empty() {
                    return format!("{line}{line_break}");
                }
                // Comment adds a bare `%`, so uncomment removes only that:
                // toggling twice gives back the exact line.
                if all_commented {
                    if let Some(idx) = line.find('%') {
                        return format!("{}{}{line_break}", &line[..idx], &line[idx + 1..]);
                    }
                    return format!("{line}{line_break}");
                }
                format!("%{line}{line_break}")
            })
            .collect();
        Some((range_start16..range_start16 + range_len16, transformed))
    }

    // ── External-change monitoring (debounce owned by the UI) ──

    /// `processDiskChange` — clean sessions adopt disk content; dirty
    /// sessions always flag a conflict so unsaved typing is never silently
    /// overwritten. Explicitly changed paths also evict sidebar caches.
    pub fn process_disk_change(&mut self, url: &Path) {
        if self.project_url.is_none() {
            return;
        }
        let norm_url = standardize(url.to_path_buf());
        // Evict caches for an explicitly changed path even when the file is
        // closed or its timestamp was preserved.
        self.todo_cache.remove(url);
        self.todo_cache.remove(&norm_url);
        self.label_scan_cache.remove(url);
        self.label_scan_cache.remove(&norm_url);
        self.project_resolver.snapshots.remove(&norm_url);
        let is_bib = url
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("bib"))
            || self.bibliography_cache_key.as_ref().is_some_and(|(_, files)| {
                files
                    .iter()
                    .any(|(f, _)| f == url || standardize(f.clone()) == norm_url)
            });
        if is_bib {
            self.bibliography_cache_key = None;
        }
        let Some(session) = self.session_for_url(url) else {
            return;
        };
        let relative = session.path().clone();
        let is_active = self
            .document_snapshot
            .as_ref()
            .map(|s| s.path == relative)
            .unwrap_or(false);
        let Ok(disk_text) = Self::read_exact_utf8(url) else {
            let missing = std::fs::symlink_metadata(url)
                .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound);
            let snapshot = session.snapshot();
            if missing {
                if snapshot.save_state != DocumentSaveState::Clean && snapshot.conflict.is_none() {
                    if let Ok(updated) = session.apply(
                        DocumentMutation::RecordExternalChange { observed_disk_hash: None },
                        snapshot.revision,
                    ) {
                        if is_active {
                            self.set_snapshot(updated);
                        }
                    }
                }
                return;
            }
            // A file rewritten on disk in another encoding (e.g. Latin-1 or
            // UTF-16) is a stale baseline: record the conflict against the raw
            // byte hash so Keep Mine can replace it.
            if let Ok(bytes) = document_session_core::read_regular_file(url, MAX_TEXT_BYTES) {
                let observed_hash = DiskContentHash::hashing_bytes(&bytes);
                {
                    let mut own = self.writes.own();
                    if own.get(&relative).is_some_and(|(writer, hash)| writer.is(&session) && *hash == observed_hash) {
                        return;
                    }
                    own.remove(&relative);
                }
                if (snapshot.save_state != DocumentSaveState::Clean || !bytes.contains(&0))
                    && observed_hash != snapshot.disk_baseline_hash
                    && snapshot.conflict.is_none()
                {
                    if let Ok(updated) = session.apply_text_neutral(
                        DocumentMutation::RecordExternalChange {
                            observed_disk_hash: Some(observed_hash),
                        },
                    ) {
                        if is_active {
                            self.set_snapshot(updated);
                        }
                    }
                }
            }
            return;
        };
        let observed_hash = DiskContentHash::hashing(&disk_text);
        {
            // Exactly the bytes our own last write put there (its commit
            // owns the baseline, possibly still in flight) — not an external
            // change. Anything else means the disk moved past that write, so
            // the record goes: identical bytes arriving later are external.
            let mut own = self.writes.own();
            if own.get(&relative).is_some_and(|(writer, hash)| writer.is(&session) && *hash == observed_hash) {
                return;
            }
            own.remove(&relative);
        }
        let snapshot = session.snapshot();
        // The disk came to hold exactly the text on screen: nothing to choose.
        let same_text = snapshot.text == disk_text;
        if observed_hash == snapshot.disk_baseline_hash || (snapshot.conflict.is_some() && !same_text) {
            return;
        }
        // Only clean sessions adopt disk changes automatically; unsaved edits
        // must never be silently dropped.
        let adopt_disk = snapshot.save_state == DocumentSaveState::Clean || same_text;
        if adopt_disk {
            if let Ok(updated) = session.apply(
                DocumentMutation::ResolveConflict {
                    text: disk_text,
                    disk_baseline_hash: observed_hash,
                },
                snapshot.revision,
            ) {
                if updated.path == relative && is_active {
                    self.set_snapshot(updated);
                }
            }
        } else if let Ok(updated) = session.apply_text_neutral(
            DocumentMutation::RecordExternalChange {
                observed_disk_hash: Some(observed_hash),
            },
        ) {
            if is_active {
                self.set_snapshot(updated);
            }
        }
        // A non-active .tex may have adopted new disk content — its
        // \label contribution to project_label_keys changed with it
        // (the mtime check makes this a no-op for untouched files).
        self.refresh_project_labels();
    }

    /// `persistDirtySessions` — saves every dirty session; returns a
    /// user-facing problem string when one cannot persist.
    pub fn persist_dirty_sessions(&mut self) -> Option<String> {
        self.persist_dirty_sessions_matching(|_| true)
    }

    /// True when any open session in the project has unsaved or conflicted edits.
    pub fn has_unsaved_sessions(&self) -> bool {
        self.registered_sessions
            .iter()
            .any(|session| session.snapshot().save_state != DocumentSaveState::Clean)
    }

    /// Document whose directory TeX resolves `\includegraphics` paths from:
    /// the resolved build target (pinned or automatic), falling back to the
    /// active document for standalone files.
    pub fn figure_reference_base(&self, active_document: &Path) -> PathBuf {
        self.pinned_build_target
            .clone()
            .or_else(|| self.automatic_build_target.clone())
            .unwrap_or_else(|| active_document.to_path_buf())
    }

    /// Relative path to insert in `\includegraphics{...}` for `chosen_image`
    /// while editing `active_document`.
    pub fn figure_reference_path(&self, active_document: &Path, chosen_image: &Path) -> Option<String> {
        let root = self.project_url.as_ref()?;
        WorkspaceModel::relative_path(chosen_image, root).ok()?;
        let base_doc = self.figure_reference_base(active_document);
        let base_dir = base_doc.parent().unwrap_or(root);
        crate::workspace_ops::relative_path_between(base_dir, chosen_image)
    }

    pub fn persist_dirty_sessions_matching(
        &mut self,
        keep: impl Fn(&Path) -> bool,
    ) -> Option<String> {
        let problem = self.persist_matching(keep);
        // Also after a refusal: a save conflict is recorded on the session.
        if let Some(active) = &self.document_snapshot {
            if let Some(session) = self
                .registered_sessions
                .iter()
                .find(|s| s.path() == &active.path)
            {
                let refreshed = session.snapshot();
                if refreshed.revision != active.revision {
                    self.set_snapshot(refreshed);
                }
            }
        }
        problem
    }

    fn persist_matching(&mut self, keep: impl Fn(&Path) -> bool) -> Option<String> {
        let root = self.project_url.clone()?;
        // Save every document that can be saved; report the first problem so
        // callers such as build or agent start still abort when any save fails.
        let mut problem: Option<String> = None;
        for session in self.registered_sessions.clone() {
            let snapshot = session.snapshot();
            if snapshot.save_state == DocumentSaveState::Clean {
                continue;
            }
            let file_url = root.join(snapshot.path.raw_value());
            if !keep(&file_url) {
                continue;
            }
            if snapshot.save_state == DocumentSaveState::Conflicted {
                problem.get_or_insert_with(|| {
                    format!(
                        "The file {} has an unresolved external-change conflict. Resolve it before saving.",
                        snapshot.path.raw_value()
                    )
                });
                continue;
            }
            if snapshot.save_state != DocumentSaveState::Dirty {
                continue;
            }
            if !self.read_write {
                return problem.or_else(|| Some(READ_ONLY_PROJECT.into()));
            }
            // Synchronous — builds and agent runs need the files on disk
            // before they start — but serialized behind any in-flight save.
            if let Some(error) = self.writes.write(&session, &file_url, false).problem(&session) {
                problem.get_or_insert(error);
            }
        }
        problem
    }

    /// `refreshAfterAgentActivity` — adopt agent edits and rescan the tree.
    /// Runs on the GTK thread after every agent turn and pull, so it reads
    /// only open files whose stamp moved and walks the tree on a worker.
    pub fn refresh_after_agent_activity(&mut self) {
        let Some(root) = self.project_url.clone() else { return };
        let open: HashSet<PathBuf> =
            self.registered_sessions.iter().map(|s| root.join(s.path().raw_value())).collect();
        self.agent_refresh_stamps.retain(|url, _| open.contains(url));
        for url in open {
            let stamp = settled_stamp(&url);
            if stamp.is_some() && self.agent_refresh_stamps.get(&url) == stamp.as_ref() {
                continue;
            }
            self.process_disk_change(&url);
            match stamp {
                Some(stamp) => self.agent_refresh_stamps.insert(url, stamp),
                None => self.agent_refresh_stamps.remove(&url),
            };
        }
        match self.sink() {
            Some(sink) => {
                std::thread::spawn(move || {
                    let scan = Self::discover_tex_files(&root, &root, true).ok();
                    let _ = sink.send(WorkspaceMessage::AgentFilesScanned { root, scan });
                });
            }
            None => {
                if let Ok(scan) = Self::discover_tex_files(&root, &root, true) {
                    self.apply_agent_files_scan(&root, scan);
                }
            }
        }
        self.refresh_structure();
        // Agent/remote writes and new files may be anything TeX reads; the
        // helper rescans (no edit revision: not a user edit).
        if self.embedded.is_running() {
            self.embedded.request_flush_forced(self.live_now_ms());
        }
    }

    /// Adds the files an agent or pull created (never removes any). True
    /// when the list changed and the sidebar needs a refresh.
    pub fn apply_agent_files_scan(&mut self, root: &Path, scan: ProjectFileScan) -> bool {
        if self.project_url.as_deref() != Some(root) {
            return false;
        }
        let known: HashSet<&PathBuf> = self.project_files.iter().collect();
        // A walk can land after a sidebar rename or trash: skip what is gone.
        let additions: Vec<PathBuf> =
            scan.files.into_iter().filter(|f| !known.contains(f) && f.exists()).collect();
        if additions.is_empty() && self.project_scan_limited == scan.limited {
            return false;
        }
        self.project_files.extend(additions);
        sort_files(&mut self.project_files);
        self.project_scan_limited = scan.limited;
        self.files_revision += 1;
        true
    }

    // ── Sidebar structure (verbatim port) ──

    pub fn refresh_structure(&mut self) {
        self.refresh_structure_with_opts(BibliographyUpdate::Refresh, None);
    }

    pub fn refresh_structure_with_word_count(&mut self, word_count: Option<usize>) {
        self.refresh_structure_with_opts(BibliographyUpdate::Refresh, word_count);
    }

    fn refresh_structure_with(&mut self, bib: BibliographyUpdate) {
        self.refresh_structure_with_opts(bib, None);
    }

    fn refresh_structure_with_opts(
        &mut self,
        bib: BibliographyUpdate,
        word_count: Option<usize>,
    ) {
        let markdown = self.active_is_markdown();
        self.cached_word_count = self.document_snapshot.as_ref().map_or(0, |s| {
            if markdown {
                s.text.split_whitespace().count()
            } else if let Some(count) = word_count {
                count
            } else {
                language_core::ProseText::word_count(&s.text)
            }
        });
        // Every unsaved buffer stands in for its file; a clean one matches the disk.
        let mut open_texts: HashMap<PathBuf, String> = HashMap::new();
        if let Some(root) = &self.project_url {
            for snapshot in self.registered_sessions.iter().map(|s| s.snapshot()) {
                if snapshot.save_state != DocumentSaveState::Clean {
                    open_texts.insert(standardize(root.join(snapshot.path.raw_value())), snapshot.text.into());
                }
            }
        }
        if let (Some(url), Some(snapshot)) = (&self.active_document_url, &self.document_snapshot) {
            open_texts.insert(standardize(url.clone()), snapshot.text.to_string());
        }
        match self.project_url.clone() {
            Some(root) => DiskProbes::reuse(&root, self.files_revision, || self.refresh_project_structure(open_texts, bib)),
            None => self.refresh_project_structure(open_texts, bib),
        }
        self.structure_revision += 1;
        if let Some(cb) = &mut self.on_structure_changed {
            cb();
        }
    }

    fn refresh_project_structure(&mut self, open_texts: HashMap<PathBuf, String>, bib: BibliographyUpdate) {
        self.project_resolver.reuse_unchanged(open_texts);
        // One dependency walk feeds both the index and the bibliography.
        let main = self.build_source_url().or_else(|| self.active_document_url.clone()).map(standardize);
        let dependencies = main.as_deref().map(|m| self.project_resolver.dependencies(m)).unwrap_or_default();
        self.refresh_language_index(&dependencies);
        self.refresh_project_word_count(main.as_deref());
        match bib {
            BibliographyUpdate::Parsed(items, key) => {
                self.bibliography_disk = items;
                self.bibliography_cache_key = key;
            }
            BibliographyUpdate::Unchanged => {}
            BibliographyUpdate::Refresh => {
                self.refresh_bibliography(main.as_deref(), &dependencies);
            }
        }
        self.apply_active_bibliography_buffer();
        self.refresh_todos();
        self.citation_keys = self
            .bibliography_items
            .iter()
            .map(|item| item.entry.key.clone())
            .chain(self.indexed_bibitems.iter().cloned())
            .collect();
        self.refresh_project_labels();
    }

    /// Mirrors Swift `TeXProjectResolver.projectWordCount`: `main` and the
    /// `.tex` files it reaches without going through a file it inputs in its
    /// preamble; None when fewer than two are reached or the active file is
    /// not one of them.
    fn refresh_project_word_count(&mut self, main: Option<&Path>) {
        let active = self.active_document_url.as_deref().map(TeXProjectResolver::canonical);
        let mut tex = Vec::new();
        if let Some(main) = main.map(TeXProjectResolver::canonical) {
            let base = main.parent().map(Path::to_path_buf).unwrap_or_default();
            let mut seen: HashSet<PathBuf> = self
                .project_resolver
                .snapshot_entry(&main)
                .map(|(_, parsed, _)| language_core::ProseText::preamble_inputs(&parsed.source))
                .unwrap_or_default()
                .iter()
                .filter_map(|name| TeXProjectResolver::link_target(&main, &base, name, "tex"))
                .collect();
            let mut pending = vec![main];
            while let Some(file) = pending.pop() {
                if file.extension().is_some_and(|e| e.eq_ignore_ascii_case("tex")) && seen.insert(file.clone()) {
                    pending.extend(self.project_resolver.direct_links(&file, &base, None));
                    tex.push(file);
                }
            }
        }
        if self.active_is_markdown() || tex.len() < 2 || !active.as_ref().is_some_and(|a| tex.contains(a)) {
            self.project_word_count = None;
            self.project_word_cache.clear();
            return;
        }
        let mut cache = HashMap::new();
        let mut total = 0;
        for file in &tex {
            if active.as_ref() == Some(file) {
                // The footer already counted the active buffer.
                total += self.cached_word_count;
                continue;
            }
            let Some((_, snapshot, _)) = self.project_resolver.snapshot_entry(file) else { continue };
            let snapshot = snapshot.clone();
            let count = match self.project_word_cache.get(file) {
                Some((old, count)) if Arc::ptr_eq(old, &snapshot) => *count,
                _ => language_core::ProseText::word_count(&snapshot.source),
            };
            total += count;
            cache.insert(file.clone(), (snapshot, count));
        }
        self.project_word_cache = cache;
        self.project_word_count = Some(total);
    }

    /// Outline, labels and static issues from the project index: the build
    /// target with its .tex and .bib `dependencies`, open buffers standing
    /// in for their files. An active file the target does not reach is
    /// indexed alone.
    fn refresh_language_index(&mut self, dependencies: &HashSet<PathBuf>) {
        self.outline_items.clear();
        self.label_items.clear();
        self.static_issues.clear();
        self.indexed_alone = true;
        self.indexed_bibitems.clear();
        self.language_index = None;
        let Some(active) = self.active_document_url.clone().map(standardize) else { return };
        let (root, files, alone) = match self.build_source_url().map(standardize) {
            Some(target) if dependencies.contains(&active) => (target, dependencies.clone(), false),
            _ => (active.clone(), HashSet::from([active]), true),
        };
        let base = root.parent().map(Path::to_path_buf).unwrap_or_default();
        let mut paths = HashMap::new();
        let mut snapshots = Vec::new();
        let job = root.file_stem().unwrap_or_default().to_string_lossy().into_owned();
        let mut pending: Vec<PathBuf> = files.iter().cloned().collect();
        let mut section_databases = HashSet::new();
        while let Some(file) = pending.pop() {
            let Some((_, snapshot, scan)) = self.project_resolver.snapshot_entry(&file) else { continue };
            let (mut snapshot, scan) = (snapshot.as_ref().clone(), scan.clone());
            // `\input{\jobname-extra}`: naming the file keeps its labels from
            // counting as missing. One that does not exist defines none.
            for input in &snapshot.diagnostic_facts.unresolved_inputs {
                if language_core::is_job_file(&input.target) {
                    let name = input.target.replace("\\jobname", &job);
                    let target = TeXProjectResolver::link_target(&file, &base, &name, "tex");
                    snapshot.includes.extend(target.and_then(|t| language_core::IncludeRecord::new(index_source_id(&t), input.range).ok()));
                }
            }
            // The index joins targets as written; name the file each one
            // resolves to, which a symlink or a case variant would miss.
            for include in &mut snapshot.includes {
                if let Some(target) = TeXProjectResolver::link_target(&file, &base, &include.target, "tex") {
                    include.target = index_source_id(&target);
                }
            }
            let own = file.parent().unwrap_or(&base);
            for (at, name, from_own) in &scan.tex_inputs {
                let dirs = if *from_own { [own, &base] } else { [&base, own] };
                let include = TeXProjectResolver::named_target(&dirs, name, "tex").and_then(|target| {
                    language_core::IncludeRecord::new(index_source_id(&target), language_core::SourceRange::new(*at as i64, 0).ok()?).ok()
                });
                snapshot.includes.extend(include);
            }
            for resource in &mut snapshot.bibliography_resources {
                if let Some(target) = TeXProjectResolver::link_target(&file, &base, resource, "bib") {
                    *resource = index_source_id(&target);
                }
            }
            // `\begin{refsection}[two.bib]`: a database only that section searches.
            for resource in snapshot.diagnostic_facts.reference_sections.iter_mut().flat_map(|s| &mut s.resources) {
                if let Some(target) = TeXProjectResolver::link_target(&file, &base, resource, "bib") {
                    *resource = index_source_id(&target);
                    if !files.contains(&target) && section_databases.insert(target.clone()) {
                        pending.push(target);
                    }
                }
            }
            paths.insert(snapshot.source_id().to_string(), file);
            snapshots.push(snapshot);
        }
        let Ok(index) = ProjectLanguageIndex::new(snapshots) else { return };
        self.indexed_alone = alone;
        let newlines: HashMap<&str, Vec<usize>> = index
            .snapshots
            .iter()
            .map(|(id, s)| {
                // The byte ending each TeX line: LF, CRLF and a lone CR each end one.
                let bytes = s.source.as_bytes();
                (id.as_str(), (0..bytes.len()).filter(|&i| tex_domain::line_end::ends_line(bytes, i)).collect())
            })
            .collect();
        // 1-based line and 0-based char column of a UTF-8 offset.
        let position = |id: &str, offset: i64| {
            let (offset, newlines) = (offset as usize, &newlines[id]);
            let line = newlines.partition_point(|&i| i < offset);
            let start = if line == 0 { 0 } else { newlines[line - 1] + 1 };
            (line + 1, index.snapshots[id].source[start..offset].chars().count())
        };
        // Canonicalize each file's relative path once instead of per diagnostic.
        let relative_paths: HashMap<&str, String> = paths
            .iter()
            .map(|(id, path)| {
                let rel = self
                    .project_url
                    .as_deref()
                    .and_then(|root| Self::relative_path(path, root).ok())
                    .map(|p| p.raw_value().to_string())
                    .unwrap_or_else(|| path.to_string_lossy().into_owned());
                (id.as_str(), rel)
            })
            .collect();
        let relative = |id: &str| relative_paths[id].clone();
        self.outline_items = index
            .recursive_outline(&index_source_id(&root))
            .into_iter()
            .map(|item| DocumentOutlineItem {
                line: position(&item.source_id, item.record.range.utf8_offset).0,
                file: paths[&item.source_id].clone(),
                title: item.record.title,
                level: item.record.depth as usize,
            })
            .collect();
        for (id, snapshot) in &index.snapshots {
            let file = &paths[id];
            for r in &snapshot.references {
                match r.kind {
                    ReferenceKind::BibliographyEntry => self.indexed_bibitems.push(r.key.clone()),
                    ReferenceKind::Label => self.label_items.push(DocumentLabelItem {
                        line: position(id, r.range.utf8_offset).0,
                        file: file.clone(),
                        name: r.key.clone(),
                    }),
                    _ => {}
                }
            }
        }
        let language = self.language;
        let warning = |template: &str, key: &str, location: Option<&SourceLocation>| {
            let at = location.map(|l| position(&l.source_id, l.range.utf8_offset));
            BuildIssueRecord {
                sequence: 0,
                severity: BuildIssueSeverity::Warning,
                message: crate::l10n::tr1(language, template, key),
                file: location.map(|l| relative(&l.source_id)),
                line: at.map(|(line, _)| line as i64),
                column: at.map(|(_, column)| column as i64),
            }
        };
        for diagnostic in index.diagnostics() {
            match diagnostic {
                // Alone, the file's keys may be defined anywhere in its project.
                LanguageDiagnostic::MissingLabel { .. } | LanguageDiagnostic::MissingCitation { .. } if alone => {}
                LanguageDiagnostic::DuplicateLabel { key, definitions } => self.static_issues.extend(
                    definitions.iter().map(|d| warning("issues.duplicate_label", &key, Some(d))),
                ),
                LanguageDiagnostic::DuplicateCitation { key, definitions } => self.static_issues.extend(
                    definitions.iter().map(|d| warning("issues.duplicate_citation", &key, Some(d))),
                ),
                LanguageDiagnostic::MissingLabel { key, use_location } => self
                    .static_issues
                    .push(warning("issues.undefined_reference", &key, Some(&use_location))),
                LanguageDiagnostic::MissingCitation { key, use_location } => self
                    .static_issues
                    .push(warning("issues.undefined_citation", &key, Some(&use_location))),
                LanguageDiagnostic::IncludeCycle(ids) => {
                    let files: Vec<String> = ids.iter().map(|id| relative(id)).collect();
                    self.static_issues.push(BuildIssueRecord {
                        file: files.first().cloned(),
                        ..warning("issues.include_cycle", &files.join(" → "), None)
                    });
                }
                LanguageDiagnostic::MalformedGroup { .. } => {}
            }
        }
        let label_details = index
            .label_contexts()
            .into_iter()
            .filter_map(|(key, (_, context))| (!context.is_empty()).then_some((key, context)))
            .collect();
        self.language_index = Some(RetainedIndex { index, files: paths, root: index_source_id(&root), label_details });
    }

    /// The Issues pane list: build issues, static diagnostics, lint, and grammar.
    pub fn issues(&self) -> impl Iterator<Item = &BuildIssueRecord> {
        self.build_issues.iter().chain(&self.static_issues).chain(&self.lint_issues).chain(&self.grammar_issues)
    }

    /// Build → Check with ChkTeX — `lintActiveDocument()`: lints `text`, the
    /// active buffer, off the main thread; `finish_lint` applies the result.
    pub fn lint_active_document(&mut self, text: String, tx: Sender<WorkspaceMessage>) {
        let (Some(url), Some(root)) = (self.active_document_url.clone(), self.project_url.clone()) else { return };
        let Ok(relative) = Self::relative_path(&url, &root) else { return };
        let generation = self.lint_runs.start(&relative, &text);
        std::thread::spawn(move || {
            let environment = build_core::EnvironmentPolicy::Inherit {
                overrides: build_core::augmented_environment(&HashMap::new()),
            };
            let result = build_core::writing_tools::lint(&text, &url, relative.raw_value(), &environment);
            let _ = tx.send(WorkspaceMessage::LintFinished { root, generation, result });
        });
    }

    /// Replaces the lint issues and reveals the Issues pane. A result for a
    /// stale lint run or a project closed since is dropped (`Ok(false)`).
    pub fn finish_lint(
        &mut self,
        root: PathBuf,
        generation: u64,
        result: Result<Vec<BuildIssueRecord>, WritingToolFailure>,
    ) -> Result<bool, WritingToolFailure> {
        let Some(checked) = self.checked_text(&self.lint_runs, &root, generation) else {
            return Ok(false);
        };
        self.lint_issues = result?;
        self.lint_runs.shown = Some(checked);
        self.console_section = ConsoleSection::Issues;
        self.bottom_panel_visible = true;
        Ok(true)
    }

    /// Edit → Format Document — `formatActiveDocument()`: formats `text`, the
    /// active .tex/.sty/.cls buffer, off the main thread.
    pub fn format_active_document(&self, text: String, tx: Sender<WorkspaceMessage>) {
        let Some(url) = self.active_document_url.clone() else { return };
        let Some(ext) = url.extension().and_then(|e| e.to_str()) else { return };
        if !(ext.eq_ignore_ascii_case("tex") || ext.eq_ignore_ascii_case("sty") || ext.eq_ignore_ascii_case("cls")) {
            return;
        }
        std::thread::spawn(move || {
            let environment = build_core::EnvironmentPolicy::Inherit {
                overrides: build_core::augmented_environment(&HashMap::new()),
            };
            let result = build_core::writing_tools::format(&text, &url, &environment);
            let _ = tx.send(WorkspaceMessage::FormatFinished { url, source: text, result });
        });
    }

    /// Edit → Check Grammar — `checkGrammar()`: posts prose/markup annotations
    /// to LanguageTool off the main thread; `finish_grammar` applies the result.
    pub fn check_grammar_active_document(
        &mut self,
        text: String,
        server_url: String,
        spell_check_language: String,
        tx: Sender<WorkspaceMessage>,
    ) {
        let (Some(url), Some(root)) = (self.active_document_url.clone(), self.project_url.clone()) else { return };
        let Ok(relative) = Self::relative_path(&url, &root) else { return };
        let generation = self.grammar_runs.start(&relative, &text);
        std::thread::spawn(move || {
            let tokens = language_core::DeterministicTeXLexer::tokenize(&text, language_core::TeXDialect::Latex);
            let ranges: Vec<std::ops::Range<usize>> = language_core::ProseText::ranges(&tokens, &text)
                .into_iter()
                .map(|r| (r.utf8_offset.max(0) as usize)..(r.end_utf8_offset().max(0) as usize))
                .collect();
            let lang = build_core::language_tool::language_code(&spell_check_language);
            let result = build_core::language_tool::check(&server_url, &lang, &text, &ranges, relative.raw_value());
            let _ = tx.send(WorkspaceMessage::GrammarFinished { root, generation, result });
        });
    }

    /// Replaces the grammar issues and reveals the Issues pane. A result for a
    /// stale run or a closed project is dropped (`Ok(false)`).
    pub fn finish_grammar(
        &mut self,
        root: PathBuf,
        generation: u64,
        result: Result<Vec<BuildIssueRecord>, build_core::language_tool::LanguageToolFailure>,
    ) -> Result<bool, build_core::language_tool::LanguageToolFailure> {
        let Some(checked) = self.checked_text(&self.grammar_runs, &root, generation) else {
            return Ok(false);
        };
        self.grammar_issues = result?;
        self.grammar_runs.shown = Some(checked);
        self.console_section = ConsoleSection::Issues;
        self.bottom_panel_visible = true;
        Ok(true)
    }

    /// The file and text revision a checker reply belongs to, `None` when
    /// it is stale: a later run, another project, or a file whose session
    /// no longer holds the text that was checked.
    fn checked_text(&self, runs: &CheckerRuns, root: &Path, generation: u64) -> Option<(NormalizedRelativePath, u64)> {
        if self.project_url.as_deref() != Some(root) || runs.generation != generation {
            return None;
        }
        let (path, text_hash) = runs.pending.as_ref()?;
        let snapshot = self.registered_sessions.iter().find(|s| s.path() == path)?.snapshot();
        (snapshot.content_hash() == *text_hash).then(|| (path.clone(), snapshot.text_revision))
    }

    /// Drops lint and grammar issues whose file was edited, reloaded or
    /// closed since they were checked: their lines no longer point at the
    /// text they name. True when any went.
    pub fn retire_stale_checker_issues(&mut self) -> bool {
        let sessions = &self.registered_sessions;
        let current = |runs: &CheckerRuns| {
            runs.shown.as_ref().is_none_or(|(path, revision)| {
                sessions.iter().find(|s| s.path() == path).is_some_and(|s| s.snapshot().text_revision == *revision)
            })
        };
        let (lint, grammar) = (current(&self.lint_runs), current(&self.grammar_runs));
        if !lint {
            self.lint_issues.clear();
            self.lint_runs.shown = None;
        }
        if !grammar {
            self.grammar_issues.clear();
            self.grammar_runs.shown = None;
        }
        !(lint && grammar)
    }

    /// The file an issue opens: its path under the project root, resolved to
    /// the canonical existing tab or project file spelling when present.
    pub fn issue_url(&self, issue: &BuildIssueRecord) -> Option<PathBuf> {
        let file = issue.file.as_ref()?;
        let raw = self
            .project_url
            .as_ref()
            .map_or_else(|| PathBuf::from(file), |root| remote_core::join_relative(root, file));
        Some(self.resolve_project_url(&raw).unwrap_or(raw))
    }

    /// Next/Previous Issue from `caret` (1-based line, char column) in the
    /// active document: the nearest clickable issue after (before) it there;
    /// past that document's last (first) issue, the first (last) issue of the
    /// next (previous) file in list order, wrapping. Files are taken in the
    /// order they first appear, so a file whose issues are split by another
    /// file's (main, chapter, main) still hands over to that file.
    pub fn step_issue(&self, caret: (i64, i64), forward: bool) -> Option<BuildIssueRecord> {
        let active_url = self.active_document_url.clone().map(standardize);
        // An issue in a file that cannot be activated would hold the walk there.
        let openable = |url: PathBuf| {
            self.resolve_project_url(&url).is_some() || Some(standardize(url)) == active_url
        };
        let issues: Vec<&BuildIssueRecord> = self
            .issues()
            .filter(|i| i.is_clickable() && self.issue_url(i).is_some_and(openable))
            .collect();
        let mut files: Vec<Option<&str>> = Vec::new();
        for issue in &issues {
            if !files.contains(&issue.file.as_deref()) {
                files.push(issue.file.as_deref());
            }
        }
        let at = |issue: &&&BuildIssueRecord| (issue.line.unwrap_or(0), issue.column.unwrap_or(0));
        let active = self.document_snapshot.as_ref().map(|s| s.path.raw_value());
        let current = files.iter().position(|&file| {
            file == active
                || file
                    .and_then(|f| {
                        self.project_url
                            .as_ref()
                            .map(|root| standardize(remote_core::join_relative(root, f)))
                    })
                    .is_some_and(|u| Some(u) == active_url)
        });
        if let Some(current) = current {
            let text = self.document_snapshot.as_ref().map(|s| s.text.as_str());
            let here_at = |issue: &&&BuildIssueRecord| {
                let pos = at(issue);
                match text {
                    Some(text) => clamped_issue_position(text, pos),
                    None => pos,
                }
            };
            let here = issues.iter().filter(|i| i.file.as_deref() == files[current]);
            let nearest = if forward {
                here.filter(|i| here_at(i) > caret)
                    .min_by_key(|i| (here_at(i), at(i)))
            } else {
                here.filter(|i| here_at(i) < caret)
                    .max_by_key(|i| (here_at(i), at(i)))
            };
            if let Some(issue) = nearest {
                return Some((*issue).clone());
            }
        }
        let count = files.len();
        let next = match (current, forward) {
            (Some(i), true) => (i + 1) % count,
            (Some(i), false) => (i + count - 1) % count,
            (None, true) => 0,
            (None, false) => count.checked_sub(1)?,
        };
        let file = *files.get(next)?;
        let candidates = issues.iter().filter(|i| i.file.as_deref() == file);
        let issue = if forward { candidates.min_by_key(at) } else { candidates.max_by_key(at) };
        issue.map(|i| (*i).clone())
    }

    fn refresh_bibliography(&mut self, main: Option<&Path>, dependencies: &HashSet<PathBuf>) {
        let files = TeXProjectResolver::linked_bibliography(main, dependencies, &self.project_files);
        let project = self.project_resolver.document_project(self.active_document_url.as_deref(), self.automatic_build_target.as_deref(),
                                                             self.project_url.as_deref(), &self.project_files);
        if self.document_project != project {
            self.document_project = project;
            self.files_revision += 1;
        }
        let metadata: Vec<_> = files.iter().map(|file| (file.clone(), file_stamp(file))).collect();
        let complete_metadata = metadata.iter().all(|(_, stamp)| stamp.is_some());
        let key = (self.project_url.clone(), metadata);
        if self.bibliography_cache_key.as_ref() == Some(&key) {
            return;
        }
        let (items, complete) = Self::read_bibliography(&files, self.project_url.as_deref());
        self.bibliography_disk = items;
        // Retry transient read/metadata errors on the next refresh.
        self.bibliography_cache_key = (complete && complete_metadata).then_some(key);
    }

    /// `refreshTodos` — scans every project .tex file. The active document
    /// and every tab with unsaved changes parse their live text, cached on
    /// that text; other files cache on mtime so unchanged files are not
    /// re-read.
    fn refresh_todos(&mut self) {
        // project_files are standardized at discovery; the active URL and
        // session paths may not be, so every key is normalized.
        let mut live: HashMap<PathBuf, DocumentText> = HashMap::new();
        if let Some(root) = &self.project_url {
            for session in &self.registered_sessions {
                let snapshot = session.snapshot();
                if snapshot.save_state != DocumentSaveState::Clean {
                    live.insert(
                        standardize(root.join(snapshot.path.raw_value())),
                        snapshot.text,
                    );
                }
            }
        }
        if let (Some(url), Some(snapshot)) = (&self.active_document_url, &self.document_snapshot) {
            live.insert(standardize(url.clone()), snapshot.text.clone());
        }
        let mut items = Vec::new();
        let mut seen: HashSet<PathBuf> = HashSet::new();
        let project_files = self.project_files.clone();
        for url in &project_files {
            if !Self::is_tex(url) {
                continue;
            }
            seen.insert(url.clone());
            let source = match live.get(url) {
                Some(text) => TodoSource::Live(text.clone()),
                None => TodoSource::Disk(file_stamp(url)),
            };
            if let Some((cached, cached_items)) = self.todo_cache.get(url) {
                if *cached == source {
                    items.extend(cached_items.iter().cloned());
                    continue;
                }
            }
            let parsed = match &source {
                TodoSource::Live(text) => Self::parse_todos(text, url, self.project_url.as_deref()),
                TodoSource::Disk(_) => {
                    let disk = read_text_capped(url).unwrap_or_default();
                    Self::parse_todos(&disk, url, self.project_url.as_deref())
                }
            };
            self.todo_cache
                .insert(url.clone(), (source, parsed.clone()));
            items.extend(parsed);
        }
        self.todo_cache.retain(|path, _| seen.contains(path));
        self.todo_items = items;
    }

    /// `parseTodos` — every `% TODO:`/`% DONE:` comment in `text`, 1-based
    /// lines, trailing comments included.
    pub fn parse_todos(text: &str, url: &Path, root: Option<&Path>) -> Vec<DocumentTodoItem> {
        let name = root
            .and_then(|r| {
                Self::relative_path(url, r)
                    .ok()
                    .map(|p| p.raw_value().to_string())
            })
            .unwrap_or_else(|| {
                url.file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default()
            });
        Self::todo_markers(text)
            .map(|(line, range, (_, _, tail_start, done))| DocumentTodoItem {
                file: name.clone(),
                url: url.to_path_buf(),
                line,
                text: text[range].trim_end_matches(['\r', '\n'])[tail_start..]
                    .trim_start_matches([' ', '\t'])
                    .to_string(),
                done,
            })
            .collect()
    }

    /// Every task comment in `text` as (1-based line, byte range of the line
    /// with its break, `todo_marker`). The pane and the edits both read this,
    /// so an edit acts only on a row the pane can list.
    fn todo_markers(
        text: &str,
    ) -> impl Iterator<Item = (usize, std::ops::Range<usize>, (usize, usize, usize, bool))> + '_
    {
        let mut comments = language_core::TexCommentScan::default();
        // TeX lines: LF, CRLF and a lone CR each end one.
        tex_domain::line_end::lines_with_breaks(text)
            .enumerate()
            .filter_map(move |(index, (start, content_end, end))| {
                let line = &text[start..content_end];
                let comment = comments.comment_start(line)?;
                Self::todo_marker(line, comment).map(|marker| (index + 1, start..end, marker))
            })
    }

    /// `todoMarker` — locates `% TODO:`/`% DONE:` in the comment of a line
    /// that starts at byte `comment`: any `%` in it can introduce the
    /// marker (so trailing `code % TODO: x` lines count), spaces/tabs may
    /// follow it. Returns (percent, keyword and text-tail byte offsets, done
    /// flag).
    fn todo_marker(line: &str, comment: usize) -> Option<(usize, usize, usize, bool)> {
        let bytes = line.as_bytes();
        let mut search = comment;
        while let Some(pos) = line[search..].find('%') {
            let at = search + pos;
            let mut cursor = at + 1;
            while cursor < line.len() && (bytes[cursor] == b' ' || bytes[cursor] == b'\t') {
                cursor += 1;
            }
            for (word, done) in [("TODO:", false), ("DONE:", true)] {
                if line[cursor..].starts_with(word) {
                    return Some((at, cursor, cursor + word.len(), done));
                }
            }
            search = at + 1;
        }
        None
    }

    /// Ranged transform for a todo mutation: the byte range of `text` to
    /// replace and its replacement, like `toggleLineCommentTransform`.
    /// `None` when the line no longer holds the item's marker.
    fn todo_transform_for(
        text: &str,
        item: &DocumentTodoItem,
        edit: &TodoLineEdit,
    ) -> Option<(std::ops::Range<usize>, String)> {
        let (_, range, (percent, keyword_start, tail_start, done)) =
            Self::todo_markers(text).find(|(line, ..)| *line == item.line)?;
        let (start, end) = (range.start, range.end);
        let line = &text[range];
        let content_len = line.trim_end_matches(['\r', '\n']).len();
        let body = line[tail_start..content_len].trim_start_matches([' ', '\t']);
        if done != item.done || body != item.text {
            return None;
        }
        match edit {
            TodoLineEdit::ToggleDone => Some((
                start + keyword_start..start + tail_start,
                if done { "TODO:" } else { "DONE:" }.to_string(),
            )),
            TodoLineEdit::Rename(new_text) => {
                Some((
                    start + tail_start..start + content_len,
                    if new_text.is_empty() {
                        String::new()
                    } else {
                        format!(" {new_text}")
                    },
                ))
            }
            TodoLineEdit::Delete => {
                let prefix = &line[..percent];
                if prefix.trim_matches([' ', '\t']).is_empty() {
                    return Some((start..end, String::new()));
                }
                // TeX drops a line's trailing blanks, so they go with the
                // comment. A comment glued to the source also swallowed the
                // line break: keep its `%` so the line still joins the next.
                let kept = prefix.trim_end_matches([' ', '\t']).len();
                let cut = if kept == prefix.len() { percent + 1 } else { kept };
                Some((start + cut..start + content_len, String::new()))
            }
        }
    }

    /// `todoSessionIsClean` (negated) — only a clean or absent session may
    /// be overwritten by a direct disk write; dirty *and* conflicted
    /// sessions refuse, exactly like the Swift check.
    fn todo_session_is_dirty(&self, url: &Path) -> bool {
        self.session_for_url(url)
            .is_some_and(|s| s.snapshot().save_state != DocumentSaveState::Clean)
    }

    /// Rewrites a non-active project file: the one write step of Replace
    /// all, Rename Label, TODO rows and reference updates. It checks, as it
    /// writes, the project's write lease and that `url`, links and linked
    /// folders resolved, still leads into the project: one put in place
    /// since the file was listed would carry the write out of it.
    fn transform_file_on_disk(
        &mut self,
        url: &Path,
        transform: impl FnOnce(&str) -> Option<String>,
    ) -> DiskTransform {
        if !self.read_write {
            return DiskTransform::ReadOnly;
        }
        if !self.project_url.as_ref().is_some_and(|root| Self::relative_path(url, root).is_ok()) {
            return DiskTransform::Outside;
        }
        self.rewrite_on_disk(url, transform)
    }

    /// Reads `url`, applies `transform` (`None` leaves the file alone),
    /// saves atomically against the read baseline, then runs the usual
    /// external-change pass so a clean open session adopts it. A dirty
    /// session for the file refuses the write.
    fn rewrite_on_disk(
        &mut self,
        url: &Path,
        transform: impl FnOnce(&str) -> Option<String>,
    ) -> DiskTransform {
        if self.todo_session_is_dirty(url) {
            return DiskTransform::Dirty;
        }
        // Read-check-write as one step against a remote sync commit —
        // released before `process_disk_change`, which may write itself.
        let outcome = {
            let _write_gate = remote_core::MirrorWrites::shared().ticket();
            let Ok(disk) = Self::read_exact_utf8(url) else { return DiskTransform::Failed };
            let Some(new_text) = transform(&disk) else { return DiskTransform::Unchanged };
            AtomicDocumentStore::new().save(&new_text, url, Some(DiskContentHash::hashing(&disk)))
        };
        if !matches!(outcome, DocumentSaveOutcome::Saved(_)) {
            return DiskTransform::Failed;
        }
        if self.remote.is_some() {
            self.pending_disk_uploads.insert(url.to_path_buf());
        }
        self.process_disk_change(url);
        DiskTransform::Saved
    }

    fn edit_todo_on_disk(&mut self, item: &DocumentTodoItem, edit: TodoLineEdit) -> TodoEditOutcome {
        let outcome = self.transform_file_on_disk(&item.url, |disk| {
            let (range, replacement) = Self::todo_transform_for(disk, item, &edit)?;
            Some(format!("{}{}{}", &disk[..range.start], replacement, &disk[range.end..]))
        });
        self.push_remote();
        outcome.into()
    }

    pub(crate) fn is_active_document(&self, url: &Path) -> bool {
        self.active_document_url
            .as_ref()
            .is_some_and(|a| standardize(a.clone()) == standardize(url.to_path_buf()))
    }

    /// An open file with unsaved changes that is not the active editor:
    /// Replace all leaves it alone.
    pub fn unsaved_in_background(&self, url: &Path) -> bool {
        !self.is_active_document(url) && self.todo_session_is_dirty(url)
    }

    /// The open session's snapshot for `url`. The editor commits every
    /// buffer change to it at once; `document_snapshot` catches up on idle.
    fn open_session_snapshot(&self, url: &Path) -> Option<DocumentSnapshot> {
        self.session_for_url(url).map(|s| s.snapshot())
    }

    /// The text project search and Replace all read for an open document:
    /// always for the active one, otherwise only while it has unsaved changes
    /// (`None` reads the disk).
    fn live_text(&self, url: &Path) -> Option<String> {
        let active = self.is_active_document(url);
        self.open_session_snapshot(url)
            .filter(|s| active || s.save_state != DocumentSaveState::Clean)
            .map(|s| s.text.into())
            .or_else(|| active.then(|| self.document_snapshot.as_ref().map(|s| s.text.to_string())).flatten())
    }

    /// What a project search reads, gathered on the main thread: every
    /// project source file the include/exclude fields keep, with its
    /// `live_text`.
    pub fn project_search_inputs(&self, options: &SearchOptions) -> Vec<(PathBuf, Option<String>)> {
        let filter = PathFilter::new(options);
        let root = self.project_url.clone().unwrap_or_default();
        self.project_files
            .iter()
            .filter(|url| Self::is_source_file(url))
            .filter(|url| {
                filter.is_empty()
                    || Self::relative_path(url, &root).map_or(true, |rel| filter.matches(rel.raw_value()))
            })
            .map(|url| (url.clone(), self.live_text(url)))
            .collect()
    }

    /// Off the main thread: searches `project_search_inputs`, reading the
    /// rest from disk under `MAX_TEXT_BYTES`. Files without hits are left out.
    /// Only the first `PROJECT_SEARCH_ROW_CAP` hits are kept, and with a
    /// `replacement` previewed from the same text; the rest are counted.
    pub fn search_project_files(
        inputs: Vec<(PathBuf, Option<String>)>,
        options: &SearchOptions,
        replacement: Option<&str>,
    ) -> Result<Vec<ProjectSearchFile>, InvalidPattern> {
        let compiled = CompiledSearch::compile(options)?;
        let mut results = Vec::new();
        let mut rows = PROJECT_SEARCH_ROW_CAP;
        for (url, text) in inputs {
            let Some(text) = text.or_else(|| read_text_capped(&url)) else { continue };
            let (matches, total) = compiled.search_capped(&text, rows);
            if total > 0 {
                rows -= matches.len();
                let replacements =
                    replacement.map_or_else(Vec::new, |r| compiled.preview_replacements(&text, r, matches.len()));
                let text_hash = DiskContentHash::hashing(&text);
                results.push(ProjectSearchFile { url, matches, total, text_hash, replacements });
            }
        }
        Ok(results)
    }

    /// Replace all in `files`, each with the `text_hash` of the text its
    /// preview searched. A file whose current text no longer has that hash
    /// is left alone and reported as changed, so only previewed text changes.
    /// So is a file whose listed path no longer resolves to itself: files
    /// are listed by their real paths, so a link put in place since the
    /// preview leads to another file, even one with the previewed bytes.
    /// The active document comes back as one editor edit; every other
    /// file goes through the safe disk path, which skips unsaved sessions.
    /// `editor_text` is the active buffer's text: its edit's offsets must
    /// match the buffer, which can run ahead of the session snapshot while
    /// an edit is pending. A project opened read-only changes nothing.
    pub fn replace_in_project(
        &mut self,
        files: &[(PathBuf, DiskContentHash)],
        options: &SearchOptions,
        replacement: &str,
        editor_text: Option<String>,
    ) -> Result<ProjectReplace, ReplaceError> {
        if !self.read_write {
            return Err(ReplaceError::ReadOnly);
        }
        let compiled = CompiledSearch::compile(options).map_err(ReplaceError::InvalidPattern)?;
        let mut done = ProjectReplace::default();
        // A preview can outlive its project: write only the open project's files.
        let files: Vec<_> = {
            let listed: HashSet<&PathBuf> = self.project_files.iter().collect();
            files.iter().filter(|(url, _)| listed.contains(url)).collect()
        };
        for (url, previewed) in files {
            if self.is_active_document(url) {
                let Some(text) = editor_text.clone().or_else(|| self.live_text(url)) else { continue };
                if DiskContentHash::hashing(&text) != *previewed {
                    done.changed.push(url.clone());
                    continue;
                }
                let (new_text, count) = compiled.replace_all(&text, replacement);
                if count > 0 {
                    done.active_edits = vec![project_core::search::changed_span(&text, &new_text)];
                    done.files += 1;
                    done.matches += count;
                }
                continue;
            }
            if standardize(url.clone()) != *url {
                done.changed.push(url.clone());
                continue;
            }
            let (mut count, mut changed) = (0, false);
            match self.transform_file_on_disk(url, |disk| {
                changed = DiskContentHash::hashing(disk) != *previewed;
                if changed {
                    return None;
                }
                let (new_text, n) = compiled.replace_all(disk, replacement);
                count = n;
                (n > 0).then_some(new_text)
            }) {
                DiskTransform::Saved => {
                    done.files += 1;
                    done.matches += count;
                }
                DiskTransform::Dirty => done.skipped.push(url.clone()),
                DiskTransform::Failed | DiskTransform::ReadOnly | DiskTransform::Outside => done.failed.push(url.clone()),
                DiskTransform::Unchanged if changed => done.changed.push(url.clone()),
                DiskTransform::Unchanged => {}
            }
        }
        self.push_remote();
        Ok(done)
    }

    /// One file of a project-wide rewrite (Replace all, Rename Label) that
    /// is not the active document, from plain data so a worker thread can
    /// run it: the reads, hashing and syncs stay off the main loop. The
    /// caller checks the write lease, stops when the project closes, and on
    /// the main thread runs `record_disk_writes` and `process_disk_change`
    /// for a written file (`files == 1`). The checks are
    /// `transform_file_on_disk`'s, made as the file is written: `url` still
    /// resolves to itself inside `root`, and the session `registry` holds
    /// for it now, one opened after the rewrite started included, has no
    /// unsaved or conflicted edits.
    pub fn rewrite_closed_file(
        root: &Path,
        url: &Path,
        registry: &DocumentSessionRegistry,
        rewrite: impl FnOnce(&str) -> Rewrite,
    ) -> ProjectReplace {
        Self::rewrite_closed_file_cancellable(root, url, registry, None, rewrite)
    }

    /// Like `rewrite_closed_file`, checking `cancel` after acquiring the
    /// mirror write gate and again right before writing to disk so closing a
    /// project cannot race with a late rewrite.
    pub fn rewrite_closed_file_cancellable(
        root: &Path,
        url: &Path,
        registry: &DocumentSessionRegistry,
        cancel: Option<&std::sync::atomic::AtomicBool>,
        rewrite: impl FnOnce(&str) -> Rewrite,
    ) -> ProjectReplace {
        Self::rewrite_closed_file_checked(root, url, registry, &[], cancel, rewrite)
    }

    /// Like `rewrite_closed_file_cancellable`, also checking live `save_state`
    /// on `open_sessions` matched by canonical path so case-aliased open
    /// sessions are never overwritten on disk.
    pub(crate) fn rewrite_closed_file_checked(
        root: &Path,
        url: &Path,
        registry: &DocumentSessionRegistry,
        open_sessions: &[DocumentSession],
        cancel: Option<&std::sync::atomic::AtomicBool>,
        rewrite: impl FnOnce(&str) -> Rewrite,
    ) -> ProjectReplace {
        let cancelled = || {
            cancel.is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Acquire))
        };
        let mut done = ProjectReplace::default();
        if cancelled() {
            return done;
        }
        let norm = standardize(url.to_path_buf());
        if norm != url {
            done.changed.push(url.to_path_buf());
            return done;
        }
        let Ok(relative) = Self::relative_path(url, root) else {
            done.failed.push(url.to_path_buf());
            return done;
        };
        let _write_gate = remote_core::MirrorWrites::shared().ticket();
        if cancelled() {
            return done;
        }
        let open = registry.session(root, &relative).ok().flatten();
        let aliased_dirty = open_sessions.iter().any(|session| {
            standardize(remote_core::join_relative(root, session.path().raw_value())) == norm
                && session.snapshot().save_state != DocumentSaveState::Clean
        });
        if aliased_dirty
            || open.is_some_and(|session| session.snapshot().save_state != DocumentSaveState::Clean)
        {
            done.skipped.push(url.to_path_buf());
            return done;
        }
        let Ok(disk) = Self::read_exact_utf8(url) else {
            done.failed.push(url.to_path_buf());
            return done;
        };
        let (new_text, count) = match rewrite(&disk) {
            Rewrite::Changed => {
                done.changed.push(url.to_path_buf());
                return done;
            }
            Rewrite::Unchanged => return done,
            Rewrite::Write(new_text, count) => (new_text, count),
        };
        if cancelled() {
            return done;
        }
        match AtomicDocumentStore::new().save(&new_text, url, Some(DiskContentHash::hashing(&disk))) {
            DocumentSaveOutcome::Saved(_) => {
                done.files = 1;
                done.matches = count;
            }
            _ => done.failed.push(url.to_path_buf()),
        }
        done
    }

    /// Files a worker rewrote outside the model: an SSH project uploads
    /// them, as it does `rewrite_on_disk`'s.
    pub fn record_disk_writes(&mut self, urls: &[PathBuf]) {
        if self.remote.is_some() {
            self.pending_disk_uploads.extend(urls.iter().cloned());
        }
        self.push_remote();
    }

    /// Go to Definition for the reference at `utf8_offset` of the active
    /// document's live `text`, against the last project index. None when
    /// the caret is on no reference.
    pub fn definition_at(&mut self, text: &str, utf8_offset: usize) -> Option<Definition> {
        let token = ReferenceToken::at(text, utf8_offset)?;
        let missing = Definition::Missing(token.key.clone());
        let Some(active) = self.active_document_url.clone().map(standardize) else { return Some(missing) };
        // The default app of a script runs it, so only these leave the editor.
        let openable = |file: &PathBuf| {
            file.extension().and_then(|e| e.to_str()).is_some_and(|e| OPENABLE_EXTENSIONS.contains(&e.to_ascii_lowercase().as_str()))
        };
        if token.kind == ReferenceTokenKind::Graphic {
            return Some(self.graphic_file(&token.key, &active).filter(openable).map_or(missing, Definition::External));
        }
        let Some(retained) = &self.language_index else { return Some(missing) };
        let Some(location) = retained.index.definition(&token, &index_source_id(&active), &retained.root) else {
            return Some(missing);
        };
        let file = retained.file(&location.source_id);
        // TeX reads `name.tex` first unless the name ends in one of its own
        // suffixes; an unindexed file (e.g. when the active file is indexed
        // alone) may still carry a dotted stem like `sections/3.1`.
        let as_written = file.extension().and_then(|e| e.to_str()).is_some_and(|e| TEX_SUFFIXES.contains(&e));
        let with_tex = PathBuf::from(format!("{}.tex", file.display()));
        let file = if !as_written && with_tex.is_file() { with_tex } else { file };
        if !file.is_file() {
            return Some(missing);
        }
        // Project sources open in the editor, other documents in their default app.
        if !self.is_active_document(&file) && !(self.project_files.contains(&file) && Self::is_source_file(&file)) {
            return Some(if openable(&file) { Definition::External(file) } else { missing });
        }
        let (line, column) = retained.index.snapshots.get(&location.source_id).map_or((1, 0), |snapshot| {
            let offset = location.range.utf8_offset as usize;
            let (line, line_start) = tex_domain::line_end::line_at(&snapshot.source, offset);
            (line + 1, snapshot.source[line_start..offset].chars().count())
        });
        Some(Definition::Source(file, line, column))
    }

    /// What hovering the key at `utf8_offset` of the active document's live
    /// `text` shows: a citation's entry, a label's context and place, an
    /// included file's path and first heading, a graphic's path. None for
    /// anything else.
    pub fn reference_preview(&mut self, text: &str, utf8_offset: usize) -> Option<ReferencePreview> {
        let token = ReferenceToken::at(text, utf8_offset)?;
        let active = self.active_document_url.clone().map(standardize)?;
        let start = token.range.utf8_offset as usize;
        let range = start..start + token.range.utf8_length as usize;
        // A caret just after the group still names its key; a pointer there is on other text.
        if utf8_offset > range.end {
            return None;
        }
        let root = self.project_url.clone();
        let shown = |path: &Path| {
            root.as_deref()
                .and_then(|root| Self::relative_path(path, root).ok())
                .map_or_else(|| path.to_string_lossy().into_owned(), |path| path.raw_value().to_string())
        };
        let name = |path: &Path| path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        // The popover clips; a long title or author list is cut.
        let lines = |values: &[Option<&str>]| {
            values.iter().flatten().map(|line| language_core::shortened(line, 100)).collect::<Vec<_>>().join("\n")
        };
        let text = match token.kind {
            ReferenceTokenKind::Citation => {
                let item = self.bibliography_items.iter().find(|item| item.entry.key == token.key)?;
                let entry = &item.entry;
                lines(&[
                    Some(entry.key.as_str()),
                    entry.title.as_deref(),
                    entry.author.as_deref(),
                    entry.year.as_deref(),
                    Some(name(&item.url).as_str()),
                ])
            }
            ReferenceTokenKind::Reference => {
                let label = self.label_items.iter().find(|label| label.name == token.key)?;
                let context = self.language_index.as_ref().and_then(|retained| retained.label_details.get(&label.name));
                let place = format!("{}:{}", name(&label.file), label.line);
                lines(&[Some(label.name.as_str()), context.map(String::as_str), Some(place.as_str())])
            }
            ReferenceTokenKind::Include => {
                let retained = self.language_index.as_ref()?;
                let id = retained.index.definition(&token, &index_source_id(&active), &retained.root)?.source_id;
                let file = retained.file(&id);
                if !file.is_file() {
                    return None;
                }
                let heading = retained.index.snapshots.get(&id).and_then(|s| s.outline.first()).map(|o| o.title.as_str());
                lines(&[Some(shown(&file).as_str()), heading])
            }
            ReferenceTokenKind::Graphic => {
                let file = self.graphic_file(&token.key, &active)?;
                return Some(ReferencePreview { range, text: shown(&file), graphic: Some(file) });
            }
            ReferenceTokenKind::Label | ReferenceTokenKind::Bibliography => return None,
        };
        Some(ReferencePreview { range, text, graphic: None })
    }

    /// `\includegraphics{name}` in `file`, found the way the build finds it:
    /// beside the build root, beside `file`, then in each `\graphicspath`.
    fn graphic_file(&mut self, name: &str, file: &Path) -> Option<PathBuf> {
        let main = self.build_source_url().map(standardize).unwrap_or_else(|| file.to_path_buf());
        let base = main.parent()?.to_path_buf();
        let mut directories = vec![base.clone(), file.parent()?.to_path_buf()];
        for source in [main.as_path(), file] {
            if let Some((_, _, scan)) = self.project_resolver.snapshot_entry(source) {
                directories.extend(scan.graphics_paths.iter().map(|p| base.join(p)));
            }
        }
        TeXProjectResolver::graphic_target(&directories, name)
    }

    /// Rename Label in every project .tex file that uses `old`: the active
    /// document's keys come back as editor edits, one per key, applied as one
    /// undo step (`editor_text` is its buffer), the others are rewritten on
    /// disk. Nothing changes when an open file other than the active one
    /// uses `old` and has unsaved edits. The three steps in one call; the
    /// app runs the middle one off the main thread.
    pub fn rename_label(&mut self, old: &str, new: &str, editor_text: Option<String>) -> Result<ProjectReplace, RenameError> {
        let inputs = self.rename_label_inputs(old, new)?;
        let users = Self::files_using_label(inputs, old);
        self.rename_label_apply(old, new, editor_text, users)
    }

    /// Rename Label, first step: the checks that read no file, then every
    /// project .tex file but the active one with its `live_text`.
    pub fn rename_label_inputs(&self, old: &str, new: &str) -> Result<Vec<(PathBuf, Option<String>)>, RenameError> {
        if !self.read_write {
            return Err(RenameError::ReadOnly);
        }
        if !ProjectLanguageIndex::is_valid_label(new) {
            return Err(RenameError::Invalid);
        }
        if new == old {
            return Ok(Vec::new());
        }
        if self.project_label_keys.contains(new) {
            return Err(RenameError::Exists(new.to_string()));
        }
        Ok(self
            .project_files
            .iter()
            .filter(|url| Self::is_tex(url) && !self.is_active_document(url))
            .map(|url| (url.clone(), self.live_text(url)))
            .collect())
    }

    /// Rename Label, second step, which reads and parses every file and so
    /// runs off the main thread: the `inputs` that use label `old`, and
    /// those not UTF-8 whose bytes hold it, which the rewrite then names as
    /// files it could not read.
    pub fn files_using_label(inputs: Vec<(PathBuf, Option<String>)>, old: &str) -> Vec<PathBuf> {
        if old.is_empty() {
            return Vec::new();
        }
        inputs
            .into_iter()
            .filter(|(url, live)| {
                let disk;
                let bytes = match live {
                    Some(text) => text.as_bytes(),
                    None => match read_bytes_capped(url, MAX_TEXT_BYTES) {
                        Some(read) => {
                            disk = read;
                            &disk
                        }
                        None => return false,
                    },
                };
                bytes.windows(old.len()).any(|window| window == old.as_bytes())
                    && std::str::from_utf8(bytes)
                        .map_or(true, |text| !ProjectLanguageIndex::label_key_ranges(text, old).is_empty())
            })
            .map(|(url, _)| url)
            .collect()
    }

    /// Rename Label, last step: the active document's edits from its buffer
    /// as it is now, and `users` (from `files_using_label`) rewritten on disk.
    pub fn rename_label_apply(
        &mut self,
        old: &str,
        new: &str,
        editor_text: Option<String>,
        users: Vec<PathBuf>,
    ) -> Result<ProjectReplace, RenameError> {
        let mut done = self.rename_label_active(old, new, editor_text, &users)?;
        if new == old {
            return Ok(done);
        }
        for url in users {
            let mut count = 0;
            match self.transform_file_on_disk(&url, |disk| {
                let (new_text, n) = ProjectLanguageIndex::rename_label(disk, old, new);
                count = n;
                (n > 0).then_some(new_text)
            }) {
                DiskTransform::Saved => {}
                DiskTransform::Dirty => {
                    done.skipped.push(url);
                    continue;
                }
                DiskTransform::Failed | DiskTransform::ReadOnly | DiskTransform::Outside => {
                    done.failed.push(url);
                    continue;
                }
                DiskTransform::Unchanged => continue,
            }
            done.files += 1;
            done.matches += count;
        }
        self.push_remote();
        Ok(done)
    }

    /// Rename Label's checks and the active document's edits, without the
    /// disk writes of `users`, which the app runs off the main thread.
    pub fn rename_label_active(
        &self,
        old: &str,
        new: &str,
        editor_text: Option<String>,
        users: &[PathBuf],
    ) -> Result<ProjectReplace, RenameError> {
        let mut done = ProjectReplace::default();
        if new == old {
            return Ok(done);
        }
        if let Some(dirty) = users.iter().find(|url| self.unsaved_in_background(url)) {
            return Err(RenameError::Dirty(dirty.clone()));
        }
        let active = self.active_document_url.clone().filter(|url| Self::is_tex(url));
        if let Some(text) = active.and_then(|url| editor_text.or_else(|| self.live_text(&url))) {
            // UTF-16 offsets, counted once from the start for all keys.
            let (mut units, mut at) = (0, 0);
            done.active_edits = ProjectLanguageIndex::label_key_ranges(&text, old)
                .iter()
                .map(|range| {
                    let start = range.utf8_offset as usize;
                    units += utf16_len(&text[at..start]);
                    at = start + range.utf8_length as usize;
                    let key_start = units;
                    units += utf16_len(&text[start..at]);
                    (key_start..units, new.to_string())
                })
                .collect();
            if !done.active_edits.is_empty() {
                done.files += 1;
                done.matches += done.active_edits.len();
            }
        }
        Ok(done)
    }

    /// Quick Open's candidates: each project source file by its relative
    /// path.
    pub fn quick_open_paths(&self) -> HashMap<String, PathBuf> {
        let Some(root) = &self.project_url else { return HashMap::new() };
        self.project_files
            .iter()
            .filter(|url| Self::is_source_file(url))
            .filter_map(|url| Some((Self::relative_path(url, root).ok()?.raw_value().to_string(), url.clone())))
            .collect()
    }

    /// Go to Line's `N` or `N:C` (1-based) as a 1-based line clamped to
    /// `line_count` and a 0-based char column. None for anything else.
    pub fn go_to_line_target(input: &str, line_count: usize) -> Option<(usize, usize)> {
        let positive = |text: &str| text.parse::<usize>().ok().filter(|&n| n > 0);
        let input = input.trim_matches([' ', '\t']);
        let (line, column) = match input.split_once(':') {
            Some((line, column)) => (positive(line)?, positive(column)?),
            None => (positive(input)?, 1),
        };
        Some((line.min(line_count.max(1)), column - 1))
    }

    /// Updates the Git commit message draft and advances its revision so
    /// in-flight commit or suggestion replies never overwrite newer typing.
    pub fn set_git_commit_message(&mut self, message: String) {
        if self.git_commit_message != message {
            self.git_commit_message = message;
            self.git_commit_message_rev = self.git_commit_message_rev.wrapping_add(1);
        }
    }

    /// Snapshot of `(main, linked_bibs, declared_bib)` collected on the main
    /// thread so `bib_import::resolve_import_target(..., kpsewhich)` can run
    /// on a worker thread without blocking GTK.
    pub fn bibliography_import_inputs(&mut self) -> Option<(PathBuf, Vec<PathBuf>, Option<PathBuf>)> {
        let main = self.build_source_url().or_else(|| self.active_document_url.clone()).map(standardize)?;
        let linked: Vec<_> = self
            .project_resolver
            .dependencies(&main)
            .into_iter()
            .filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("bib")))
            .collect();
        let declared = self.project_resolver.first_declared_bibliography(&main);
        Some((main, linked, declared))
    }

    /// Where imported references go and whether the build root declares
    /// that file (`BibliographyImport::import_target`): an existing linked
    /// .bib, else the first declared one (where `tex_search` finds it, when
    /// the project does not have it), else `references.bib` beside it.
    pub fn bibliography_import_target(
        &mut self,
        tex_search: impl Fn(&Path, &str) -> TexLibrary,
    ) -> Option<(PathBuf, bool)> {
        let main = self.build_source_url().or_else(|| self.active_document_url.clone()).map(standardize)?;
        let linked: Vec<_> = self
            .project_resolver
            .dependencies(&main)
            .into_iter()
            .filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("bib")))
            .collect();
        let declared = self.project_resolver.first_declared_bibliography(&main).and_then(|path| {
            if !linked.is_empty() || path.exists() {
                return Some(path);
            }
            // A declared file the project lacks may be one TeX finds on
            // BIBINPUTS: a new file beside main would hide it from BibTeX.
            let search = || Some(tex_search(main.parent()?, path.strip_prefix(main.parent()?).ok()?.to_str()?));
            match search().unwrap_or(TexLibrary::Missing) {
                TexLibrary::Missing => Some(path),
                TexLibrary::Own(library) => Some(library),
                TexLibrary::Shipped => None,
            }
        });
        Some(BibliographyImport::import_target(&main, &linked, declared))
    }

    /// A file the editor is not showing, as the app holds it: its open
    /// session, else the disk, else empty.
    pub fn background_text(&self, url: &Path) -> String {
        self.open_session_snapshot(url)
            .map(|s| s.text.into())
            .or_else(|| read_text_capped(url))
            .unwrap_or_default()
    }

    /// Appends BibTeX `entries` to `url`, which the editor is not showing:
    /// into its session while that holds unsaved edits, else on disk,
    /// creating the file when missing. True when the file was created.
    /// The library may lie outside the project (linked, or found on
    /// BIBINPUTS), so of the project's write checks only the lease applies.
    pub fn append_bibliography(&mut self, url: &Path, entries: &[String]) -> Result<bool, String> {
        if !self.read_write {
            return Err(READ_ONLY_PROJECT.into());
        }
        let failed = || format!("{} could not be written", url.display());
        if let Some(snapshot) = self.open_session_snapshot(url).filter(|s| s.save_state != DocumentSaveState::Clean) {
            let session = self.session_for_url(url).filter(|_| snapshot.save_state == DocumentSaveState::Dirty);
            let text = BibliographyImport::appending(entries, &String::from(snapshot.text));
            session
                .ok_or_else(failed)?
                .apply(DocumentMutation::ReplaceText(text), snapshot.revision)
                .map_err(|e| e.to_string())?;
            return Ok(false);
        }
        if url.exists() {
            return match self.rewrite_on_disk(url, |disk| Some(BibliographyImport::appending(entries, disk))) {
                DiskTransform::Saved => {
                    self.push_remote();
                    Ok(false)
                }
                _ => Err(failed()),
            };
        }
        let outcome = {
            let _write_gate = remote_core::MirrorWrites::shared().ticket();
            AtomicDocumentStore::new().save(&BibliographyImport::appending(entries, ""), url, None)
        };
        if !matches!(outcome, DocumentSaveOutcome::Saved(_)) {
            return Err(failed());
        }
        if self.remote.is_some() {
            self.pending_disk_uploads.insert(url.to_path_buf());
            self.push_remote();
        }
        self.rescan_project();
        Ok(true)
    }

    /// `openTodo` — same-file items publish `on_jump_to` immediately;
    /// cross-file items park the line in `pending_jump` (the inverse-
    /// SyncTeX mechanism) so `apply_activate` replays it once the owning
    /// document is live.
    pub fn open_todo(&mut self, item: &DocumentTodoItem, sink: Sender<WorkspaceMessage>) {
        self.activate_document_at_line(item.url.clone(), item.line, 0, sink);
    }

    /// Shows `url` with the caret on `line` (1-based) and char `column`,
    /// deferring the jump until a cross-file activation is live.
    pub fn activate_document_at_line(&mut self, url: PathBuf, line: usize, column: usize, sink: Sender<WorkspaceMessage>) {
        let already_active = self
            .active_document_url
            .as_ref()
            .map(|a| standardize(a.clone()) == standardize(url.clone()))
            .unwrap_or(false);
        if already_active {
            if let Some(cb) = &mut self.on_jump_to {
                cb(line.max(1), column);
            }
        } else {
            self.activate_document(url, sink);
            if self.activating.is_some() {
                self.pending_jump = Some((line.max(1), column));
            }
        }
    }

    /// `editTodo` — active-document items return the (UTF-16 range,
    /// replacement) the caller applies through the editor buffer as a user
    /// action; other files write to disk unless a dirty session owns them.
    /// A row whose line no longer holds its marker changes nothing.
    pub fn edit_todo(&mut self, item: &DocumentTodoItem, edit: TodoLineEdit) -> TodoEditOutcome {
        let is_active = self
            .active_document_url
            .as_ref()
            .map(|a| standardize(a.clone()) == standardize(item.url.clone()))
            .unwrap_or(false);
        if is_active {
            let Some(text) = self.live_text(&item.url) else { return TodoEditOutcome::Stale };
            let Some((range, replacement)) = Self::todo_transform_for(&text, item, &edit) else {
                return TodoEditOutcome::Stale;
            };
            let start16 = utf16_len(&text[..range.start]);
            let end16 = start16 + utf16_len(&text[range.start..range.end]);
            return TodoEditOutcome::Buffer(start16..end16, replacement);
        }
        self.edit_todo_on_disk(item, edit)
    }

    /// `canAddTodo` — the `+` button is live while the active document is a
    /// .tex file that no diff covers, or a build target exists to receive the
    /// fallback comment.
    pub fn can_add_todo(&self) -> bool {
        let active_is_tex = self
            .active_document_url
            .as_ref()
            .and_then(|u| u.extension())
            .map(|e| e.eq_ignore_ascii_case("tex"))
            .unwrap_or(false);
        if active_is_tex {
            return self.git_diff.is_none();
        }
        self.todo_append_target().is_some()
    }

    /// `isSourceFile` — TeX, BibTeX, Markdown, package/class/style/TikZ,
    /// text and config files activate in the editor; every other discovered
    /// file is a figure that opens externally.
    pub fn is_source_file(url: &Path) -> bool {
        classify_project_file(url) == Some(true)
    }

    /// `.md`/`.markdown` — the one Markdown predicate every feature branch
    /// goes through (`isMarkdown` on macOS).
    pub fn is_markdown(url: &Path) -> bool {
        url.extension()
            .and_then(|e| e.to_str())
            .map(|e| e.eq_ignore_ascii_case("md") || e.eq_ignore_ascii_case("markdown"))
            .unwrap_or(false)
    }

    /// Active document is Markdown — drives the inspector's preview swap.
    pub fn active_is_markdown(&self) -> bool {
        self.active_document_url
            .as_ref()
            .map(|u| Self::is_markdown(u))
            .unwrap_or(false)
    }

    fn is_tex(url: &Path) -> bool {
        url.extension()
            .and_then(|e| e.to_str())
            .map(|e| e.eq_ignore_ascii_case("tex"))
            .unwrap_or(false)
    }

    /// `appendTodoComment` — the `+` fallback when the active document is
    /// not .tex: appends to the build target unless a dirty session owns it.
    /// Swift uses `buildSourceURL()` alone — no wider fallback — so a
    /// project without a resolved target keeps `+` disabled on both sides.
    pub fn todo_append_target(&self) -> Option<PathBuf> {
        self.build_source_url()
            .filter(|f| Self::is_tex(f))
    }

    pub fn append_todo_to_target(&mut self) -> TodoEditOutcome {
        let Some(target) = self.todo_append_target() else { return TodoEditOutcome::Stale };
        let outcome = self.transform_file_on_disk(&target, |disk| {
            let eol = if disk.contains("\r\n") {
                "\r\n"
            } else if disk.contains('\r') && !disk.contains('\n') {
                "\r"
            } else {
                "\n"
            };
            let mut new_text = disk.to_string();
            if !new_text.is_empty() && !new_text.ends_with('\n') && !new_text.ends_with('\r') {
                new_text.push_str(eol);
            }
            new_text.push_str("% TODO: ");
            new_text.push_str(eol);
            Some(new_text)
        });
        self.push_remote();
        outcome.into()
    }

    /// Rebuild the `\label` set and vocabulary the completion provider
    /// reads. Cached per file on mtime — the 120ms-debounced structure
    /// refresh re-reads only what changed, never the whole project per
    /// keystroke.
    fn refresh_project_labels(&mut self) {
        let active = self.active_document_url.clone();
        let mut alive = HashSet::new();
        for file in &self.project_files {
            if file
                .extension()
                .map(|e| !e.eq_ignore_ascii_case("tex"))
                .unwrap_or(true)
            {
                continue;
            }
            // The active document contributes its unsaved snapshot text
            // below — a fresh \label{} completes before the file hits disk.
            if active.as_ref() == Some(file) {
                continue;
            }
            alive.insert(file.clone());
            let mtime = std::fs::metadata(file).and_then(|m| m.modified()).ok();
            if self
                .label_scan_cache
                .get(file)
                .map(|(cached, _, _)| *cached != mtime)
                .unwrap_or(true)
            {
                let (labels, vocabulary) = read_text_capped(file)
                    .map(|text| Self::scan_completion_names(&text))
                    .unwrap_or_default();
                self.label_scan_cache
                    .insert(file.clone(), (mtime, labels, vocabulary));
            }
        }
        self.label_scan_cache.retain(|file, _| alive.contains(file));
        // The index already holds the active buffer's labels.
        let mut keys: BTreeSet<String> = self.label_items.iter().map(|l| l.name.clone()).collect();
        if self.indexed_alone {
            keys.extend(self.label_scan_cache.values().flat_map(|(_, labels, _)| labels.iter().cloned()));
        }
        let mut vocabulary = language_core::CompletionVocabulary::default();
        for (_, _, file_vocabulary) in self.label_scan_cache.values() {
            vocabulary.extend(file_vocabulary);
        }
        let active_is_tex = self
            .active_document_url
            .as_ref()
            .and_then(|u| u.extension())
            .map(|e| e.eq_ignore_ascii_case("tex"))
            .unwrap_or(false);
        if active_is_tex {
            if let Some(text) = self.document_snapshot.as_ref().map(|s| s.text.as_str()) {
                vocabulary.extend(&language_core::CompletionVocabulary::scan(text));
            }
        }
        self.project_label_keys = keys;
        self.project_vocabulary = vocabulary;
    }

    #[cfg(test)]
    fn scan_project_labels(files: &[PathBuf]) -> LabelScanCache {
        Self::scan_project_labels_with(files, None, &TeXProjectResolver::new())
    }

    /// Off-thread `\label` and completion-vocabulary scan of project `.tex`
    /// files. Skips files whose `mtime` matches `cached_stamps` and reuses any
    /// snapshots `resolver` already parsed so opening or switching never reads
    /// or lexes the same file twice.
    fn scan_project_labels_with(
        files: &[PathBuf],
        cached_stamps: Option<&HashMap<PathBuf, Option<std::time::SystemTime>>>,
        resolver: &TeXProjectResolver,
    ) -> LabelScanCache {
        let mut cache = HashMap::new();
        for file in files {
            if file
                .extension()
                .map(|e| !e.eq_ignore_ascii_case("tex"))
                .unwrap_or(true)
            {
                continue;
            }
            let mtime = std::fs::metadata(file).and_then(|m| m.modified()).ok();
            if let Some(stamps) = cached_stamps {
                if stamps.get(file).is_some_and(|cached| *cached == mtime) {
                    continue;
                }
            }
            let reused = resolver
                .snapshots
                .get(file)
                .filter(|(stamp, _, _)| stamp.is_some_and(|s| Some(s.0) == mtime))
                .map(|(_, snap, _)| snap);
            let (labels, vocabulary) = if let Some(snap) = reused {
                let labels = snap
                    .references
                    .iter()
                    .filter(|r| r.kind == ReferenceKind::Label)
                    .map(|r| r.key.clone())
                    .collect();
                (labels, language_core::CompletionVocabulary::scan(&snap.source))
            } else {
                read_text_capped(file)
                    .map(|text| Self::scan_completion_names(&text))
                    .unwrap_or_default()
            };
            cache.insert(file.clone(), (mtime, labels, vocabulary));
        }
        cache
    }

    fn scan_completion_names(text: &str) -> (Vec<String>, language_core::CompletionVocabulary) {
        (
            Self::label_names(text),
            language_core::CompletionVocabulary::scan(text),
        )
    }

    /// The `\label` keys the lexer sees, so comments and verbatim stay out.
    fn label_names(text: &str) -> Vec<String> {
        LanguageFileSnapshot::parse_structure("labels", 0, text, TeXDialect::Latex)
            .map(|s| s.references.into_iter().filter(|r| r.kind == ReferenceKind::Label).map(|r| r.key).collect())
            .unwrap_or_default()
    }

    /// Completion candidates for a detected context — the data-source
    /// closure the GTK `TexCompletionProvider` calls per populate (the
    /// macOS adapter's `completionSource` contract).
    pub fn editor_completions(
        &self,
        context: &language_core::CompletionContext,
    ) -> Vec<language_core::LanguageCompletion> {
        use language_core::CompletionContextKind::{BibResource, Bibliography, Graphic, Input};
        let takes_file = matches!(context.kind, Input | Graphic | Bibliography | BibResource);
        // shortcut: files outside the build root's directory are left out rather than offered as `../` paths.
        let base = self
            .build_source_url()
            .and_then(|url| url.parent().map(Path::to_path_buf))
            .or_else(|| self.project_url.clone())
            .filter(|_| takes_file);
        // Neither the active document nor the root may include itself.
        // Listed files are already standardized, so they compare as they are.
        let own = [self.active_document_url.clone(), self.build_source_url()].map(|u| u.map(standardize));
        let files: Vec<String> = base
            .map(|base| {
                let candidates = self.project_files.iter().filter(|file| !own.contains(&Some((*file).clone())));
                Self::relative_paths(candidates, &base)
            })
            .unwrap_or_default();
        let bibliography: Vec<&BibTeXEntry> = match context.kind {
            language_core::CompletionContextKind::Citation => {
                self.bibliography_items.iter().map(|item| &item.entry).collect()
            }
            _ => Vec::new(),
        };
        let no_details = BTreeMap::new();
        language_core::LanguageIndex::completions(
            context,
            &self.project_label_keys,
            &self.citation_keys,
            &self.project_vocabulary,
            &files,
            &bibliography,
            self.language_index.as_ref().map_or(&no_details, |retained| &retained.label_details),
        )
    }

    pub fn rescan_project(&mut self) {
        let Some(root) = self.project_url.clone() else { return };
        if let Ok(discovered) = Self::discover_tex_files(&root, &root, true) {
            let mut files = discovered.files;
            let mut added_open = false;
            for open in &self.open_documents {
                if !files.contains(open) {
                    files.push(open.clone());
                    added_open = true;
                }
            }
            if added_open {
                sort_files(&mut files);
            }
            self.project_files = files;
            self.project_dirs = discovered.directories;
            self.project_scan_limited = discovered.limited;
            self.files_revision += 1;
            self.refresh_build_target();
            self.refresh_structure();
        }
    }

    /// The sidebar rows and `\cite` keys: the disk items, with every open
    /// dirty `.bib` session (and the active `.bib` document) overlaid from
    /// its live buffer so unsaved bibliography edits stay visible when
    /// switching back to TeX.
    fn apply_active_bibliography_buffer(&mut self) {
        let mut overlays: Vec<(PathBuf, PathBuf, String, bool)> = Vec::new();
        if let Some(root) = &self.project_url {
            for session in &self.registered_sessions {
                let path = session.path().raw_value();
                if !Path::new(path)
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("bib"))
                {
                    continue;
                }
                let snap = session.snapshot();
                if snap.save_state != DocumentSaveState::Clean {
                    let url = root.join(path);
                    let target = standardize(url.clone());
                    overlays.push((target, url, snap.text.to_string(), false));
                }
            }
        }
        if let (Some(url), Some(snapshot)) = (
            self.active_document_url
                .as_ref()
                .filter(|u| u.extension().is_some_and(|e| e.eq_ignore_ascii_case("bib"))),
            &self.document_snapshot,
        ) {
            let target = standardize(url.clone());
            if let Some(existing) = overlays.iter_mut().find(|(t, ..)| *t == target) {
                existing.2 = snapshot.text.to_string();
                existing.3 = true;
            } else {
                overlays.push((target, url.clone(), snapshot.text.to_string(), true));
            }
        }
        if overlays.is_empty() {
            if self.bibliography_items != self.bibliography_disk {
                self.bibliography_items = self.bibliography_disk.clone();
            }
            return;
        }
        let mut items = self.bibliography_disk.clone();
        for (target, url, text, is_active_bib) in overlays {
            let mut files: Vec<(PathBuf, bool)> = Vec::new();
            let hits: Vec<bool> = items
                .iter()
                .map(|item| match files.iter().find(|(p, _)| p == &item.url) {
                    Some(&(_, hit)) => hit,
                    None => {
                        let hit = standardize(item.url.clone()) == target;
                        files.push((item.url.clone(), hit));
                        hit
                    }
                })
                .collect();
            let first = hits.iter().position(|&hit| hit);
            if first.is_none() && !is_active_bib {
                // Only overlay linked bibliographies (or the active .bib).
                let linked = self.project_url.as_ref().is_some_and(|_| {
                    self.bibliography_cache_key.as_ref().is_some_and(|(_, disk_files)| {
                        disk_files.iter().any(|(f, _)| standardize(f.clone()) == target)
                    })
                });
                if !linked {
                    continue;
                }
            }
            let at = first.unwrap_or(items.len());
            let mut next: Vec<BibliographyItem> = items
                .into_iter()
                .zip(hits)
                .filter(|(_, hit)| !hit)
                .map(|(item, _)| item)
                .collect();
            let name = Self::bibliography_display_name(&url, self.project_url.as_deref());
            next.splice(at..at, Self::bibliography_items_in(&text, &url, &name));
            items = next;
        }
        if self.bibliography_items != items {
            self.bibliography_items = items;
        }
    }

    fn bibliography_key(files: &[PathBuf], root: Option<&Path>) -> Option<BibliographyCacheKey> {
        let metadata: Vec<_> = files.iter().map(|file| (file.clone(), file_stamp(file))).collect();
        metadata
            .iter()
            .all(|(_, stamp)| stamp.is_some())
            .then_some((root.map(Path::to_path_buf), metadata))
    }

    fn read_bibliography_with_key(
        files: &[PathBuf],
        root: Option<&Path>,
    ) -> (Vec<BibliographyItem>, Option<BibliographyCacheKey>) {
        // Stamp before reading so a concurrent disk edit invalidates the cache.
        let key = Self::bibliography_key(files, root);
        let (items, complete) = Self::read_bibliography(files, root);
        (items, complete.then_some(key).flatten())
    }

    pub fn parse_bibliography(files: &[PathBuf], root: Option<&Path>) -> Vec<BibliographyItem> {
        Self::read_bibliography(files, root).0
    }

    fn read_bibliography(files: &[PathBuf], root: Option<&Path>) -> (Vec<BibliographyItem>, bool) {
        let mut items = Vec::new();
        let mut complete = true;
        for file in files {
            let Some(text) = read_text_capped(file) else {
                complete = false;
                continue;
            };
            let name = Self::bibliography_display_name(file, root);
            items.extend(Self::bibliography_items_in(&text, file, &name));
        }
        (items, complete)
    }

    fn bibliography_display_name(file: &Path, root: Option<&Path>) -> String {
        root.and_then(|r| {
            Self::relative_path(file, r)
                .ok()
                .map(|p| p.raw_value().to_string())
        })
        .unwrap_or_else(|| {
            file.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default()
        })
    }

    fn bibliography_items_in(text: &str, url: &Path, name: &str) -> Vec<BibliographyItem> {
        let (mut line, mut counted) = (1, 0);
        LanguageIndex::bibliography_entries(text)
            .into_iter()
            .map(|entry| {
                let offset = entry.range.utf8_offset as usize;
                line += (counted..offset).filter(|&i| tex_domain::line_end::ends_line(text.as_bytes(), i)).count();
                counted = offset;
                BibliographyItem {
                    entry,
                    file: name.to_string(),
                    url: url.to_path_buf(),
                    line,
                }
            })
            .collect()
    }

    // ── SyncTeX ──

    /// Binds SyncTeX to `pdf_url`; `pdf_bytes` are its contents when the
    /// caller already read them, so the worker need not read them again.
    pub fn refresh_synctex_binding(&mut self, pdf_url: PathBuf, pdf_bytes: Option<Arc<[u8]>>) {
        let Some(root) = self.project_url.clone() else {
            self.synctex_state = WorkspaceSyncTeXState::Unavailable(
                "SyncTeX is unavailable until a successful build produces matching metadata."
                    .into(),
            );
            return;
        };
        let runner = self.synctex_runner.clone();
        let build_id = self
            .active_run
            .as_ref()
            .map(|r| r.build.raw_value.clone())
            .unwrap_or_else(|| "existing-pdf".into());
        // The source directory the engine ran in — relative Input paths
        // resolve against it, not the artifact's `.pitex-live` directory.
        let main_relative = self
            .build_source_relative_path()
            .unwrap_or_else(|| "main.tex".into());
        let id = self.binding_refresh_seq.fetch_add(1, std::sync::atomic::Ordering::Relaxed).wrapping_add(1);
        let latest = self.binding_refresh_seq.clone();
        if let Some(sink) = self.sink() {
            std::thread::spawn(move || {
                // One refresh at a time; one a newer publication superseded
                // while it waited never starts.
                let _turn = runner.binding_turn();
                if latest.load(std::sync::atomic::Ordering::Relaxed) != id {
                    return;
                }
                let result = runner
                    .refresh_binding(&root, &pdf_url, pdf_bytes.as_deref(), &build_id, &main_relative)
                    .map_err(|e| e.to_string());
                let _ = sink.send(WorkspaceMessage::BindingRefreshed {
                    id,
                    root,
                    pdf: pdf_url,
                    result,
                });
            });
        }
    }

    /// The pdf this workspace's viewer currently publishes (an editing
    /// preview's artifact is an absolute session path).
    pub fn published_pdf_url(&self) -> Option<PathBuf> {
        let root = self.project_url.as_ref()?;
        match &self.retained_pdf {
            Some(r) if self.displaying_editing_preview() => Some(PathBuf::from(&r.artifact)),
            _ => Some(root.join(self.latest_built_pdf_name.as_deref()?)),
        }
    }

    /// Accept a `BindingRefreshed` only while it still answers the newest
    /// issued refresh for the artifact on screen in this workspace. The
    /// bound pdf is always the published artifact — restore binds the
    /// same candidate it displays, never mixed pairs.
    fn binding_response_current(&self, id: u64, root: &Path, pdf: &Path) -> bool {
        id == self.binding_refresh_seq.load(std::sync::atomic::Ordering::Relaxed)
            && self.project_url.as_deref() == Some(root)
            && self.published_pdf_url().as_deref() == Some(pdf)
    }

    pub fn apply_binding_refreshed(
        &mut self,
        id: u64,
        root: PathBuf,
        pdf: PathBuf,
        result: Result<SyncTeXBinding, String>,
    ) {
        if !self.binding_response_current(id, &root, &pdf) {
            return;
        }
        match result {
            Ok(binding) => {
                self.synctex_binding = Some(binding);
                self.synctex_state = WorkspaceSyncTeXState::Current;
                if self.jump_after_binding.take() == Some(id) {
                    self.sync_forward();
                }
            }
            Err(_) => {
                self.synctex_binding = None;
                self.synctex_state = WorkspaceSyncTeXState::Unavailable(
                    "SyncTeX metadata could not be loaded for this build.".into(),
                );
            }
        }
    }

    /// Lazily binds SyncTeX to the PDF on disk so Cmd-click navigation works
    /// for documents rendered before this session as well as fresh builds.
    fn ensure_synctex_binding(&mut self) {
        if self.is_building() {
            return;
        }
        self.restore_built_preview();
    }

    /// Bytes of `<main>.pdf` under the project root — read on workers so
    /// `restore_built_preview` never touches the disk on the main thread.
    fn built_pdf_bytes(root: &Path, main: &Path) -> Option<Vec<u8>> {
        let relative = Self::relative_path(main, root).ok()?;
        let name = Path::new(relative.raw_value())
            .with_extension("pdf")
            .to_string_lossy()
            .into_owned();
        let bytes = read_bytes_capped(&root.join(&name), MAX_PREVIEW_PDF_BYTES)?;
        bytes.starts_with(b"%PDF").then_some(bytes)
    }

    /// Record the artifact the viewer retains. `latest_built_pdf_name`
    /// mirrors `retained.artifact` for compiler output — the fetch handle
    /// paired with `build_state` bytes. An editing preview leaves it
    /// (and `build_state`) on the last compiler artifact.
    /// `hash` is `pdf_identity` of `bytes`, which the caller may have taken
    /// off the GTK thread.
    fn set_retained_pdf(&mut self, artifact: String, source: String, bytes: impl Into<Arc<[u8]>>, hash: u64) {
        let pdf: Arc<[u8]> = bytes.into();
        if !crate::embedded_preview::is_preview_artifact(&artifact) {
            self.latest_built_pdf_name = Some(artifact.clone());
        }
        self.retained_pdf = Some(RetainedPdf {
            artifact,
            source,
            pdf,
            hash,
        });
    }

    /// The viewer shows an embedded editing preview (not compiler output).
    pub fn displaying_editing_preview(&self) -> bool {
        self.retained_pdf
            .as_ref()
            .map(|r| crate::embedded_preview::is_preview_artifact(&r.artifact))
            .unwrap_or(false)
    }

    /// Bytes the PDF toolbar's Download saves: the PDF on screen, which is
    /// also there after a failed build and during an editing preview.
    pub fn pdf_download_bytes(&self) -> Option<Arc<[u8]>> {
        self.retained_pdf.as_ref().map(|r| r.pdf.clone())
    }

    /// File the PDF toolbar's Open External hands to the system viewer. An
    /// editing preview has none: its session artifact is released as newer
    /// ones arrive, so the caller exports a copy of the bytes instead.
    pub fn pdf_file_url(&self) -> Option<PathBuf> {
        if self.retained_pdf.is_none() || self.displaying_editing_preview() {
            return None;
        }
        self.published_pdf_url()
    }

    /// Relative artifact paths the preview may restore, freshest first:
    /// the last published artifact (a live `.pitex-live` PDF after a live
    /// build), then the current source's own live artifact, then the
    /// source-sibling PDF — never the sibling before a live output just
    /// because it sits in a different directory.
    fn built_preview_candidates(&self) -> Vec<String> {
        let mut names: Vec<String> = Vec::new();
        if let Some(name) = &self.latest_built_pdf_name {
            names.push(name.clone());
        }
        if let Some(relative) = self.build_source_relative_path() {
            let live = LiveRunContext::for_source(&relative).output_pdf;
            if !names.contains(&live) {
                names.push(live);
            }
        }
        if let (Some(root), Some(source)) = (&self.project_url, self.build_source_url()) {
            if let Ok(relative) = Self::relative_path(&source, root) {
                let sibling = Path::new(relative.raw_value())
                    .with_extension("pdf")
                    .to_string_lossy()
                    .into_owned();
                if !names.contains(&sibling) {
                    names.push(sibling);
                }
            }
        }
        names
    }

    /// `restoreBuiltPreview` — reopen the main document's PDF, including when
    /// a chapter or .bib file was opened first. Switching within that
    /// document keeps its preview.
    pub fn restore_built_preview(&mut self) {
        self.restore_built_preview_with(None);
    }

    /// `prefetched` carries PDF bytes already read off-thread; `None` falls
    /// back to a synchronous read (small, user-triggered paths only).
    fn restore_built_preview_with(&mut self, prefetched: Option<Vec<u8>>) {
        if self.is_building() {
            return;
        }
        // Editing previews manage their own display and SyncTeX binding
        // (bound only to coherent publications of the current buffers).
        if self.displaying_editing_preview() {
            return;
        }
        // A failed/canceled run may have left a different `%PDF` on disk —
        // the retained bytes and the honest status stay exactly as they
        // are, and no lazy rebind happens on top of them.
        if self.retained_pdf.is_some()
            && matches!(self.build_state, WorkspaceBuildState::Failed(_))
        {
            return;
        }
        let Some(root) = self.project_url.clone() else {
            return;
        };
        let names = self.built_preview_candidates();
        let Some(name) = names.first().cloned() else { return };
        if self.latest_built_pdf_name.as_deref() == Some(name.as_str())
            && self.synctex_binding.is_some()
        {
            return;
        }
        // `prefetched` holds the conventional sibling's bytes (read
        // off-thread at open/activate) — it is only valid for that one
        // candidate, never for `.pitex-live` or another artifact.
        let prefetched_name = self.build_source_relative_path().map(|rel| {
            Path::new(&rel)
                .with_extension("pdf")
                .to_string_lossy()
                .into_owned()
        });
        let read_pdf = |candidate: &str| -> Option<Vec<u8>> {
            let bytes = if Some(candidate) == prefetched_name.as_deref() {
                prefetched.clone().or_else(|| {
                    read_bytes_capped(&root.join(candidate), MAX_PREVIEW_PDF_BYTES)
                })
            } else {
                read_bytes_capped(&root.join(candidate), MAX_PREVIEW_PDF_BYTES)
            }?;
            bytes.starts_with(b"%PDF").then_some(bytes)
        };
        let keep_retained = self.retained_pdf.is_some();
        let selected: Vec<String> = if keep_retained {
            vec![self.retained_pdf.as_ref().unwrap().artifact.clone()]
        } else {
            // Those whose SyncTeX binds first; among them this session's
            // build, then the newest file: a live PDF left from an earlier
            // day must not hide a later build of the same main.
            let modified = |n: &str| std::fs::metadata(root.join(n)).and_then(|m| m.modified()).ok();
            let mut ordered = names.clone();
            ordered.sort_by_cached_key(|n| (
                !crate::synctex::companion_usable(&root.join(n)),
                self.latest_built_pdf_name.as_deref() != Some(n.as_str()),
                std::cmp::Reverse(modified(n)),
            ));
            ordered
        };
        let mut data = None;
        let mut resolved = name.clone();
        for candidate in &selected {
            if let Some(bytes) = read_pdf(candidate) {
                resolved = candidate.clone();
                data = Some(bytes);
                break;
            }
        }
        let pdf = root.join(&resolved);
        match data {
            Some(data) if data.starts_with(b"%PDF") => {
                let source = self
                    .build_source_relative_path()
                    .unwrap_or_else(|| "main.tex".into());
                self.set_retained_pdf(resolved, source, data.clone(), pdf_identity(&data));
                // Status stays honest: a failed run keeps `Failed` while
                // the viewer still shows the retained artifact — only a
                // neutral state is upgraded to Succeeded.
                if !matches!(
                    self.build_state,
                    WorkspaceBuildState::Failed(_) | WorkspaceBuildState::Building
                ) {
                    self.build_state = WorkspaceBuildState::Succeeded {
                        hash: self.retained_pdf.as_ref().map(|r| r.hash).unwrap_or(0),
                        pdf: data.into(),
                        log: self.build_log_text.clone(),
                    };
                }
                // After a failed/canceled run the disk metadata may be
                // mid-rewrite or no longer match the retained bytes —
                // never lazily rebind onto them; a fresh successful build
                // binds explicitly.
                if !matches!(self.build_state, WorkspaceBuildState::Failed(_)) {
                    let usable = crate::synctex::companion_usable(&pdf);
                    if usable || keep_retained {
                        self.refresh_synctex_binding(pdf, None);
                    }
                    if !usable && !keep_retained {
                        self.arm_synctex_recovery();
                    }
                }
            }
            _ => {
                if self.latest_built_pdf_name.as_deref() != Some(name.as_str()) {
                    self.latest_built_pdf_name = None;
                    self.retained_pdf = None;
                    self.synctex_binding = None;
                    self.build_state = WorkspaceBuildState::Unavailable(
                        "Build the main document to create its PDF preview.".into(),
                    );
                    self.synctex_state = WorkspaceSyncTeXState::Unavailable(
                        "SyncTeX requires a completed build of the main document.".into(),
                    );
                }
            }
        }
    }

    /// `invalidateSyncTeXForBuild` — a starting build makes previous
    /// fingerprint/PDF-hash bindings stale by definition. Bumping both
    /// sequence stamps retires every in-flight refresh/query so a late
    /// response can't mutate the new run's binding or cursor.
    pub fn invalidate_synctex_for_build(&mut self) {
        self.synctex_binding = None;
        self.binding_refresh_seq.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.synctex_query_seq.set(self.synctex_query_seq.get().wrapping_add(1));
        self.synctex_state = WorkspaceSyncTeXState::Unavailable(
            "SyncTeX will be refreshed after the build completes.".into(),
        );
    }

    /// Forward sync from the caret — NSString line/column semantics.
    pub fn sync_forward(&mut self) {
        let Some(text) = self.document_snapshot.as_ref().map(|s| s.text.clone()) else {
            self.synctex_state = WorkspaceSyncTeXState::Unavailable(
                "SyncTeX requires a completed build.".into(),
            );
            return;
        };
        let cursor = self.editor_selection.0.min(utf16_len(&text));
        let b0 = utf16_range_to_bytes(&text, cursor, 0).0;
        // TeX lines, as SyncTeX records them: LF, CRLF and a lone CR each end one.
        let (line, line_start) = tex_domain::line_end::line_at(&text, b0);
        let (line, column) = (line + 1, utf16_len(&text[line_start..b0]));
        self.sync_forward_at(line, column);
    }

    /// Forward sync at explicit position (1-based line, 0-based UTF-16 col).
    pub fn sync_forward_at(&mut self, line: usize, column: usize) {
        self.ensure_synctex_binding();
        if !self.editing_preview_synctex_allowed() {
            return;
        }
        let (Some(binding), Some(url)) = (
            self.synctex_binding.clone(),
            self.active_document_url.clone(),
        ) else {
            self.synctex_state = WorkspaceSyncTeXState::Unavailable(
                "SyncTeX requires a completed build.".into(),
            );
            return;
        };
        let runner = self.synctex_runner.clone();
        let root = binding.project_root.clone();
        let pdf = binding.pdf_url.clone();
        let request = self.synctex_query_seq.get().wrapping_add(1);
        self.synctex_query_seq.set(request);
        if let Some(sink) = self.sink() {
            std::thread::spawn(move || {
                let result = runner
                    .forward(&binding, &url, line as i64, column as i64)
                    .map_err(|e| e.to_string());
                let _ = sink.send(WorkspaceMessage::ForwardResult {
                    request,
                    root,
                    pdf,
                    result,
                });
            });
        }
    }

    /// A stamped query response is current only while it answers the
    /// newest issued request for the artifact on screen — anything older
    /// (superseded request, invalidated build, workspace switch) drops.
    fn query_response_current(&self, request: u64, root: &Path, pdf: &Path) -> bool {
        request == self.synctex_query_seq.get()
            && self.project_url.as_deref() == Some(root)
            && self.published_pdf_url().as_deref() == Some(pdf)
    }

    pub fn apply_forward_result(
        &mut self,
        request: u64,
        root: PathBuf,
        pdf: PathBuf,
        result: Result<SyncTeXQueryCandidate, String>,
    ) {
        if !self.query_response_current(request, &root, &pdf) {
            return;
        }
        match result {
            Ok(m) => {
                if let Some(cb) = &mut self.on_synctex_highlight {
                    // `v` is the box's lower edge and `height` includes its
                    // depth: the box starts `height` above `v`.
                    cb(m.pdf.page, m.h, m.v - m.height, m.width, m.height);
                }
            }
            Err(e) => {
                self.synctex_state = if e == "stale" {
                    WorkspaceSyncTeXState::Stale(
                        "SyncTeX results no longer match the current PDF.".into(),
                    )
                } else if let Some(count) = e.strip_prefix("ambiguous:") {
                    WorkspaceSyncTeXState::Ambiguous(format!(
                        "{count} matches; the source is ambiguous."
                    ))
                } else if e == "no_match" {
                    WorkspaceSyncTeXState::Stale(
                        "No SyncTeX location matched the cursor position.".into(),
                    )
                } else {
                    WorkspaceSyncTeXState::Stale(
                        "SyncTeX output could not be parsed.".into(),
                    )
                };
            }
        }
    }

    /// Inverse sync: PDF click → editor position.
    pub fn sync_inverse(&mut self, page: i64, point: PDFPoint) {
        self.ensure_synctex_binding();
        if !self.editing_preview_synctex_allowed() {
            return;
        }
        let Some(binding) = self.synctex_binding.clone() else { return };
        let runner = self.synctex_runner.clone();
        let root = binding.project_root.clone();
        let pdf = binding.pdf_url.clone();
        let request = self.synctex_query_seq.get().wrapping_add(1);
        self.synctex_query_seq.set(request);
        if let Some(sink) = self.sink() {
            std::thread::spawn(move || {
                let result = runner
                    .inverse(&binding, page, &point)
                    .map_err(|e| e.to_string());
                let _ = sink.send(WorkspaceMessage::InverseResult {
                    request,
                    root,
                    pdf,
                    result,
                });
            });
        }
    }

    pub fn apply_inverse_result(
        &mut self,
        request: u64,
        root: PathBuf,
        pdf: PathBuf,
        result: Result<SyncTeXQueryCandidate, String>,
        sink: Sender<WorkspaceMessage>,
    ) {
        if !self.query_response_current(request, &root, &pdf) {
            return;
        }
        match result {
            Ok(m) => {
                let Some(root) = self.project_url.clone() else { return };
                let file_url = remote_core::join_relative(&root, &m.source.path.value);
                let target_url = if let Some(existing) = self.resolve_project_url(&file_url) {
                    existing
                } else {
                    let resolved = standardize(file_url);
                    self.project_files.push(resolved.clone());
                    sort_files(&mut self.project_files);
                    self.files_revision += 1;
                    resolved
                };
                self.activate_document_at_line(
                    target_url,
                    m.source.line.max(1) as usize,
                    m.source.column.max(0) as usize,
                    sink,
                );
            }
            Err(e) => {
                if e == "stale" {
                    self.synctex_state = WorkspaceSyncTeXState::Stale(
                        "SyncTeX results no longer match the current PDF.".into(),
                    );
                } else if let Some(count) = e.strip_prefix("ambiguous:") {
                    self.synctex_state = WorkspaceSyncTeXState::Ambiguous(format!(
                        "{count} matches; the PDF position is ambiguous."
                    ));
                }
                // no_match / parse failures are silently ignored (verbatim).
            }
        }
    }

    // ── Build (BuildSupport.swift port) ──

    /// The 21 generated-artifact extensions (verbatim list).
    pub const GENERATED_OUTPUT_EXTENSIONS: [&'static str; 21] = [
        "pdf", "aux", "log", "out", "synctex.gz", "fdb_latexmk", "fls", "toc", "bbl", "blg",
        "bcf", "run.xml", "idx", "ind", "ilg", "nav", "snm", "vrb", "xdv", "lof", "lot",
    ];

    /// `engineStage(forCommandPreset:)` — exact preset-string mapping.
    fn engine_stage_for_preset(command: &str) -> Option<BuildToolStage> {
        match command {
            "xelatex -interaction=nonstopmode -synctex=1 {file}" => {
                Some(BuildToolStage::LatexmkXeLaTeX)
            }
            "pdflatex -interaction=nonstopmode -synctex=1 {file}"
            | "latexmk -pdf -interaction=nonstopmode -synctex=1 {file}" => {
                Some(BuildToolStage::Latexmk)
            }
            "lualatex -interaction=nonstopmode -synctex=1 {file}" => {
                Some(BuildToolStage::LatexmkLuaLaTeX)
            }
            _ => None,
        }
    }

    /// `togglePinnedBuildTarget` — only .tex sources can be pinned.
    /// Folds or unfolds a project-tree directory. The sidebar only rebuilds
    /// the project list when `files_revision` moves, so bump it — without
    /// this the click changed the state but the tree never redrew.
    pub fn toggle_project_dir(&mut self, path: &str) {
        if !self.collapsed_project_dirs.remove(path) {
            self.collapsed_project_dirs.insert(path.to_string());
        }
        self.files_revision += 1;
    }

    pub fn toggle_pinned_build_target(&mut self) {
        let Some(url) = self.active_document_url.clone() else { return };
        if !Self::is_tex(&url) {
            return;
        }
        let next = if self.pinned_build_target.as_ref() == Some(&url) {
            None
        } else {
            Some(url)
        };
        self.set_pinned_build_target(next);
    }

    pub fn set_pinned_build_target(&mut self, target: Option<PathBuf>) {
        let next = match target {
            Some(url) if Self::is_tex(&url) => Some(standardize(url)),
            Some(_) => return,
            None => None,
        };
        if self.pinned_build_target == next {
            return;
        }
        self.pinned_build_target = next;
        // A different build target retires pending/live work.
        self.invalidate_live();
        // The helper session is bound to one main document.
        self.reset_embedded_context_for_target_change();
        // The pin badge is part of the tree.
        self.files_revision += 1;
        self.refresh_build_target();
        self.restore_built_preview();
        // The outline and static issues follow the build target.
        self.refresh_structure();
    }

    /// Open documents under `targets` (matching a file or inside a folder) that
    /// have unsaved changes.
    pub fn dirty_open_documents_under(&self, targets: &[PathBuf]) -> Vec<PathBuf> {
        let std_targets: Vec<PathBuf> = targets.iter().cloned().map(standardize).collect();
        self.open_documents
            .iter()
            .filter(|url| {
                let norm = standardize((*url).clone());
                std_targets
                    .iter()
                    .any(|t| norm == *t || norm.starts_with(t))
                    && self
                        .open_session_snapshot(url)
                        .is_some_and(|s| s.save_state != DocumentSaveState::Clean)
            })
            .cloned()
            .collect()
    }

    /// Open documents under `targets` with their revisions: the state the
    /// user agreed to discard when they confirmed replacing or trashing them.
    pub fn open_revisions_under(&self, targets: &[PathBuf]) -> Vec<(PathBuf, u64)> {
        let std_targets: Vec<PathBuf> = targets.iter().cloned().map(standardize).collect();
        self.open_documents
            .iter()
            .filter(|url| {
                let norm = standardize((*url).clone());
                std_targets.iter().any(|t| norm == *t || norm.starts_with(t))
            })
            .filter_map(|url| Some((url.clone(), self.open_session_snapshot(url)?.revision)))
            .collect()
    }

    /// Closes open documents matching or inside `targets` and unpins a trashed
    /// main file. `agreed` is what `open_revisions_under` returned when the
    /// user confirmed: a document with unsaved edits made after that (the
    /// window stays editable while a worker runs) stays open with the disk
    /// change recorded as a conflict, never dropped.
    pub fn close_documents_under(&mut self, targets: &[PathBuf], agreed: &[(PathBuf, u64)]) {
        let std_targets: Vec<PathBuf> = targets.iter().cloned().map(standardize).collect();
        // Also a file that has no tab yet but is still being opened.
        self.drop_activation_under(&std_targets);
        let under: Vec<PathBuf> = self
            .open_documents
            .iter()
            .filter(|url| {
                let norm = standardize((*url).clone());
                std_targets.iter().any(|t| norm == *t || norm.starts_with(t))
            })
            .cloned()
            .collect();
        for url in under {
            let edited_since = self.open_session_snapshot(&url).is_some_and(|s| {
                s.save_state != DocumentSaveState::Clean
                    && !agreed.iter().any(|(seen, revision)| *seen == url && *revision == s.revision)
            });
            if edited_since {
                self.process_disk_change(&url);
            } else {
                self.close_document(&url);
            }
        }
        // Also close any hidden sessions (e.g. opened by a build for a main
        // document without a tab) whose paths fall under `std_targets`.
        if let Some(root) = self.project_url.clone() {
            let mut hidden_indices = Vec::new();
            for (i, session) in self.registered_sessions.iter().enumerate() {
                let url = standardize(root.join(session.path().raw_value()));
                let matches = std_targets.iter().any(|t| url == *t || url.starts_with(t));
                let has_tab = self
                    .open_documents
                    .iter()
                    .any(|tab| standardize(tab.clone()) == url);
                if matches && !has_tab {
                    hidden_indices.push(i);
                }
            }
            for i in hidden_indices.into_iter().rev() {
                let session = self.registered_sessions.remove(i);
                let _ = self.registry.close(&root, &session);
            }
        }
        if let Some(pinned) = &self.pinned_build_target {
            let norm = standardize(pinned.clone());
            if std_targets.iter().any(|t| norm == *t || norm.starts_with(t)) {
                self.set_pinned_build_target(None);
            }
        }
    }

    /// Rebinds open sessions, tabs, active document, pinned build target, and
    /// collapsed folder state after one or more files or folders moved/renamed.
    /// Returns true if the active document's path changed.
    pub fn adopt_moved_paths(&mut self, moves: &[(PathBuf, PathBuf)]) -> bool {
        let Some(root) = self.project_url.clone() else { return false };
        let norm_moves: Vec<(PathBuf, PathBuf)> = moves
            .iter()
            .map(|(old, new)| (standardize(old.clone()), standardize(new.clone())))
            .collect();
        // Before any session is rekeyed: a reply for a moved file would
        // reopen it under its old path.
        let moved_from: Vec<PathBuf> = norm_moves.iter().map(|(old, _)| old.clone()).collect();
        self.drop_activation_under(&moved_from);
        let remap_path = |url: &Path| -> Option<PathBuf> {
            let norm = standardize(url.to_path_buf());
            for (old, new) in &norm_moves {
                if norm == *old {
                    return Some(new.clone());
                }
                if let Ok(tail) = norm.strip_prefix(old) {
                    return Some(new.join(tail));
                }
            }
            None
        };

        // First handle hidden sessions (registered without an open tab, e.g.
        // opened by a build): close any clean hidden session occupying a move
        // destination so an open tab moving there can rekey cleanly, and
        // rekey (or close if clean and destination is occupied) any hidden
        // session whose own path moved.
        let open_norm: HashSet<PathBuf> = self
            .open_documents
            .iter()
            .map(|u| standardize(u.clone()))
            .collect();
        let move_dests: HashSet<PathBuf> = norm_moves.iter().map(|(_, new)| new.clone()).collect();
        let mut hidden_to_close = Vec::new();
        let mut hidden_to_rekey = Vec::new();
        for (idx, session) in self.registered_sessions.iter().enumerate() {
            let url = standardize(root.join(session.path().raw_value()));
            if open_norm.contains(&url) {
                continue;
            }
            if let Some(new_url) = remap_path(&url) {
                hidden_to_rekey.push((idx, new_url));
            } else if move_dests.iter().any(|d| url == *d || url.starts_with(d))
                && session.snapshot().save_state == DocumentSaveState::Clean
            {
                hidden_to_close.push(idx);
            }
        }
        for (idx, new_url) in hidden_to_rekey {
            let old_session = self.registered_sessions[idx].clone();
            let snap = old_session.snapshot();
            let rekeyed = Self::project_file(&new_url, &root).ok().and_then(|new_file| {
                self.registry
                    .rekey(
                        &root,
                        Some(&old_session),
                        &new_file,
                        snap.text.to_string(),
                        Some(snap.disk_baseline_hash),
                    )
                    .ok()
            });
            match rekeyed {
                Some(session) => self.registered_sessions[idx] = session,
                None if snap.save_state == DocumentSaveState::Clean => hidden_to_close.push(idx),
                None => {}
            }
        }
        hidden_to_close.sort_unstable();
        hidden_to_close.dedup();
        for idx in hidden_to_close.into_iter().rev() {
            let session = self.registered_sessions.remove(idx);
            let _ = self.registry.close(&root, &session);
        }

        let mut active_moved = false;
        let old_open = self.open_documents.clone();
        for (idx, url) in old_open.iter().enumerate() {
            let Some(new_url) = remap_path(url) else { continue };
            // A name the project cannot key, or a path another tab's session
            // holds (a hard link, an edited Replace target), keeps this tab
            // and its draft under the old name rather than dropping either.
            let Ok(new_file) = Self::project_file(&new_url, &root) else { continue };
            // R12W-07: on Windows both spellings of a case-only rename
            // resolve to the new name, so the session is found by its file.
            let norm = standardize(url.clone());
            #[cfg_attr(not(windows), allow(unused_mut))]
            let mut old_pos = self.registered_sessions.iter().position(|s| {
                standardize(remote_core::join_relative(&root, s.path().raw_value())) == norm
            });
            #[cfg(windows)]
            if old_pos.is_none() {
                let norm_str = norm.to_string_lossy();
                old_pos = self.registered_sessions.iter().position(|s| {
                    let session_url = remote_core::join_relative(&root, s.path().raw_value());
                    // Preserve distinct files in case-sensitive directories:
                    // only recover a vanished case-alias whose path no longer exists.
                    !session_url.exists()
                        && standardize(session_url)
                            .to_string_lossy()
                            .eq_ignore_ascii_case(&norm_str)
                });
            }
            let old_session = old_pos.map(|pos| self.registered_sessions[pos].clone());
            let (text, baseline_hash) = match &old_session {
                Some(session) => {
                    let snap = session.snapshot();
                    (snap.text.to_string(), snap.disk_baseline_hash)
                }
                None => {
                    let t = Self::read_exact_utf8(&new_url).unwrap_or_default();
                    let h = DiskContentHash::hashing(&t);
                    (t, h)
                }
            };
            let Ok(session) =
                self.registry
                    .rekey(&root, old_session.as_ref(), &new_file, text, Some(baseline_hash))
            else {
                continue;
            };
            match old_pos {
                Some(pos) => self.registered_sessions[pos] = session.clone(),
                None => self.registered_sessions.push(session.clone()),
            }
            if self.active_document_url.as_deref() == Some(url.as_path()) {
                self.active_document_url = Some(new_url.clone());
                self.document_snapshot = Some(session.snapshot());
                active_moved = true;
            }
            self.open_documents[idx] = new_url;
        }

        if let Some(pinned) = self.pinned_build_target.clone() {
            if let Some(new_pinned) = remap_path(&pinned) {
                self.pinned_build_target = Some(new_pinned);
                // The helper session runs under the main's old name.
                self.invalidate_live();
                self.reset_embedded_context_for_target_change();
            }
        }

        // R14W-14: compute relative moves from the raw paths before on-disk
        // standardization collapses case-only renames to identical spellings.
        let rel_moves: Vec<(String, String)> = moves
            .iter()
            .filter_map(|(old, new)| {
                Some((
                    crate::workspace_ops::relative_posix_path(old, &root)?,
                    crate::workspace_ops::relative_posix_path(new, &root)?,
                ))
            })
            .collect();
        if !rel_moves.is_empty() {
            let mut next_collapsed = std::collections::HashSet::new();
            for dir in &self.collapsed_project_dirs {
                let mut mapped = dir.clone();
                for (old, new) in &rel_moves {
                    if mapped == *old {
                        mapped = new.clone();
                    } else if let Some(rest) =
                        mapped.strip_prefix(old).and_then(|r| r.strip_prefix('/'))
                    {
                        mapped = format!("{new}/{rest}");
                    }
                }
                next_collapsed.insert(mapped);
            }
            self.collapsed_project_dirs = next_collapsed;
        }
        self.files_revision += 1;
        active_moved
    }

    /// Every project file in which TeX can read another one's name, with its open
    /// session's text; a closed file's text is read by the returned closure,
    /// off the GTK thread. One that is not UTF-8 comes byte for byte, so the
    /// ASCII names in it can be found; it is never written back.
    pub fn project_tex_texts(&self) -> impl FnOnce() -> Vec<(PathBuf, String)> + Send + 'static {
        let sources: Vec<(PathBuf, Option<String>)> = self
            .project_files
            .iter()
            .filter(|url| {
                let ext = url.extension().and_then(|e| e.to_str()).unwrap_or_default();
                ["tex", "cls", "sty", "tikz", "pgf", "pdf_tex", "clo", "ldf"].iter().any(|known| ext.eq_ignore_ascii_case(known))
            })
            .map(|url| (url.clone(), self.open_session_snapshot(url).map(|s| s.text.to_string())))
            .collect();
        move || {
            sources
                .into_iter()
                .filter_map(|(url, open)| {
                    let text = match open {
                        Some(text) => text,
                        None => source_text(read_bytes_capped(&url, MAX_TEXT_BYTES)?).replace('\0', ""),
                    };
                    Some((url, text))
                })
                .collect()
        }
    }

    /// Applies an automated reference-update text replacement to a non-active
    /// project file (updating a dirty open session in-memory or saving clean /
    /// closed files atomically on disk). False, and nothing written, when the
    /// file no longer holds `original` (the text the update was planned
    /// from), its session is in conflict, or the write fails.
    pub fn apply_file_text_update(&mut self, url: &Path, original: &str, new_text: String) -> bool {
        if let Some(session) = self.session_for_url(url) {
            let snap = session.snapshot();
            if snap.save_state != DocumentSaveState::Clean {
                return snap.save_state != DocumentSaveState::Conflicted
                    && snap.text == original
                    && session
                        .apply(
                            document_session_core::DocumentMutation::ReplaceText(new_text),
                            snap.revision,
                        )
                        .is_ok();
            }
        }
        matches!(
            self.transform_file_on_disk(url, |disk| (disk == original).then_some(new_text)),
            DiskTransform::Saved
        )
    }

    /// The expensive half of `refresh_build_target`: lexes every project
    /// file to find the main document. Pure
    /// with respect to `self` so workers can run it off the main thread.
    fn resolve_build_target(
        active_url: Option<&Path>,
        active_text: Option<String>,
        files: &[PathBuf],
        preferred: Option<&Path>,
        root: Option<&Path>,
    ) -> (Result<Option<PathBuf>, ResolutionError>, project_feature::DocumentProject) {
        let mut resolver = TeXProjectResolver::new();
        Self::resolve_build_target_with(&mut resolver, active_url, active_text, files, preferred, root)
    }

    fn resolve_build_target_with(
        resolver: &mut TeXProjectResolver,
        active_url: Option<&Path>,
        active_text: Option<String>,
        files: &[PathBuf],
        preferred: Option<&Path>,
        root: Option<&Path>,
    ) -> (Result<Option<PathBuf>, ResolutionError>, project_feature::DocumentProject) {
        if let (Some(url), Some(text)) = (active_url, active_text) {
            let key = standardize(url.to_path_buf());
            resolver.snapshots.remove(&key);
            resolver.open_texts.insert(key, text);
        }
        let result = resolver.resolve(active_url, files, preferred);
        let project = resolver.document_project(active_url, result.as_ref().ok().and_then(|p| p.as_deref()), root, files);
        (result, project)
    }

    /// Applies a `resolve_build_target` result — the cheap, main-thread half.
    fn apply_build_resolution(
        &mut self,
        (result, project): (Result<Option<PathBuf>, ResolutionError>, project_feature::DocumentProject),
    ) {
        let previous_target = self.automatic_build_target.clone();
        match result {
            Ok(target) => {
                self.automatic_build_target = target;
                self.build_target_message = if self.automatic_build_target.is_none() {
                    Some(
                        "No main TeX document was found. Open the project folder or set % !TeX root in the chapter."
                            .into(),
                    )
                } else {
                    None
                };
            }
            Err(e) => {
                self.automatic_build_target = None;
                self.build_target_message = Some(e.to_string());
            }
        }
        if self.automatic_build_target != previous_target || self.document_project != project {
            self.files_revision += 1;
        }
        self.document_project = project;
        if self.pinned_build_target.is_none() && self.automatic_build_target != previous_target {
            // A resolved main-document change is a context switch too,
            // not an ordinary edit that may publish intermediate progress.
            self.invalidate_live();
            self.reset_embedded_context_for_target_change();
        }
        // A different build target retires the retained artifact — its
        // PDF belongs to the old main; a chapter switch under the same
        // main leaves `source` matching and keeps it.
        if self
            .retained_pdf
            .as_ref()
            .is_some_and(|r| Some(r.source.as_str()) != self.build_source_relative_path().as_deref())
        {
            self.retained_pdf = None;
            self.latest_built_pdf_name = None;
            self.synctex_binding = None;
        }
    }

    /// `refreshBuildTarget` — resolve the main document for the active
    /// file; failures surface a user-facing reason instead of a dead button.
    pub fn refresh_build_target(&mut self) {
        let resolution = Self::resolve_build_target(
            self.active_document_url.as_deref(),
            self.document_snapshot.as_ref().map(|s| s.text.to_string()),
            &self.project_files,
            self.automatic_build_target.as_deref(),
            self.project_url.as_deref(),
        );
        self.apply_build_resolution(resolution);
    }

    /// Chapters and bibliography files share their owning main document.
    pub fn build_source_url(&self) -> Option<PathBuf> {
        self.pinned_build_target
            .clone()
            .or_else(|| self.automatic_build_target.clone())
    }
    pub fn build_source_relative_path(&self) -> Option<String> {
        let root = self.project_url.as_ref()?;
        let url = self.build_source_url()?;
        Self::relative_path(&url, root)
            .ok()
            .map(|p| p.raw_value().to_string())
    }

    /// `{file}` / `{filename}` / `{outdir}` placeholder expansion for
    /// manual commands — `{file}`/`{filename}` keep the historical
    /// verbatim semantics; the new `{outdir}` maps to the source's own
    /// directory and is quoted for `shell` like a live substitution.
    /// A `"{file}"`-style quoted span is replaced whole so quoting never
    /// doubles up.
    pub fn substitute_command_placeholders(&self, template: &str, shell: &str) -> String {
        self.substitute_placeholders(template, "", shell, false)
    }

    /// Live-build expansion: `out_dir` is the isolated `.pitex-live`
    /// directory and every value is quoted for `shell` — a live command
    /// runs unattended, so a spaced path must not split.
    pub fn substitute_command_placeholders_live(
        &self,
        template: &str,
        out_dir: &str,
        shell: &str,
    ) -> String {
        self.substitute_placeholders(template, out_dir, shell, true)
    }

    fn substitute_placeholders(
        &self,
        template: &str,
        out_dir: &str,
        shell: &str,
        quoted: bool,
    ) -> String {
        let relative = self
            .build_source_relative_path()
            .unwrap_or_else(|| "main.tex".into());
        Self::substitute_placeholders_for_source(&relative, template, out_dir, shell, quoted)
    }

    /// Expands `{file}` / `{filename}` / `{outdir}` from an explicit relative
    /// source path so a build started for `A.tex` cannot pick up a later tab's
    /// target `B.tex` during upload.
    pub fn substitute_placeholders_for_source(
        relative: &str,
        template: &str,
        out_dir: &str,
        shell: &str,
        quoted: bool,
    ) -> String {
        let stem = Path::new(relative)
            .with_extension("")
            .to_string_lossy()
            .into_owned();
        let directory = if out_dir.is_empty() {
            Path::new(relative)
                .parent()
                .map(|p| p.to_string_lossy().into_owned())
                .filter(|d| !d.is_empty())
                .unwrap_or_else(|| ".".into())
        } else {
            out_dir.to_string()
        };
        // One pass over the ORIGINAL template — substituted values are
        // never rescanned, so a file name literally containing
        // "{outdir}"/"{filename}" (or nested quotes) cannot be rewritten
        // by a later replacement step. Longest match first: a quoted
        // span wins over the bare token, `{filename}` over `{file}`.
        const KEYS: [(&str, usize); 3] = [("{filename}", 1), ("{outdir}", 2), ("{file}", 0)];
        let raws = [relative, stem.as_str(), directory.as_str()];
        let mut level = QuoteLevel { shell, open: None, layers: Vec::new(), before: String::new() };
        // What each command substitution or command string is in: the
        // character that closes it, whether an outer shell runs it, and the
        // level it returns to.
        let mut around: Vec<(char, bool, QuoteLevel)> = Vec::new();
        let mut result = String::with_capacity(template.len());
        let mut i = 0;
        while i < template.len() {
            let rest = &template[i..];
            let mut matched = false;
            for quote in ['"', '\''] {
                for (key, slot) in KEYS {
                    let span = format!("{quote}{key}{quote}");
                    // A manual `bash -c 'x "{file}"'` keeps its verbatim value.
                    let is_replaced = quoted || key == "{outdir}" || level.layers.iter().all(|(around, _)| *around != '\'');
                    if level.open.is_none() && is_replaced && rest.starts_with(&span) {
                        result.push_str(&level.place(raws[slot]));
                        level.before.push('x');
                        i += span.len();
                        matched = true;
                        break;
                    }
                }
                if matched {
                    break;
                }
            }
            if matched {
                continue;
            }
            for (key, slot) in KEYS {
                if rest.starts_with(key) {
                    // `{file}`/`{filename}` stay verbatim for manual
                    // commands — quoting them changed existing templates.
                    // `{outdir}` is new, so it gets quoting in every mode.
                    if quoted || key == "{outdir}" {
                        result.push_str(&level.place(raws[slot]));
                    } else {
                        result.push_str(raws[slot]);
                    }
                    level.before.push('x');
                    i += key.len();
                    matched = true;
                    break;
                }
            }
            if matched {
                continue;
            }
            // An outer shell ends its string whatever is open inside.
            let string = around.iter().rposition(|(close, by_outer, _)| *close != ')' || *by_outer);
            if let (Some(n), Some((_, outer))) = (string, level.layers.split_last()) {
                let close = around[n].0;
                let end = next_unit(rest, outer);
                if close != ')' && end.is_some_and(|(ch, _)| ch == close) && end == next_unit(rest, &level.layers) {
                    let length = end.map_or(1, |(_, length)| length);
                    result.push_str(&rest[..length]);
                    i += length;
                    level = around.swap_remove(n).2;
                    around.truncate(n);
                    level.before.push('x');
                    continue;
                }
            }
            let Some((ch, length)) = next_unit(rest, &level.layers) else { break };
            let next = next_unit(&rest[length..], &level.layers);
            let next_is = |wanted: &dyn Fn(char) -> bool| next.is_some_and(|(next, _)| wanted(next));
            let (quotes, escape) = quote_rules(level.shell);
            if ch == '`' || ch == '$' && next_is(&|next| next == '(') {
                // The outermost shell that reads it between double quotes runs it.
                let outer = (0..level.layers.len()).find(|&n| {
                    let (quote, shell) = level.layers[n];
                    let escape = quote_rules(shell).1;
                    let seen = next_unit(rest, &level.layers[..n]);
                    quote == '"' && escape.is_some() && (ch == '$' || escape == Some('\\'))
                        && seen.is_some_and(|(seen, _)| seen == ch)
                        && seen == next_unit(rest, &level.layers[..=n])
                });
                let runs_here = level.open != Some('\'') && escape.is_some() && (ch == '$' || escape == Some('\\'));
                if outer.is_some() || runs_here {
                    // `"$(cat {file})"`: a substitution has quotes of its own.
                    let mut inside = QuoteLevel { shell: level.shell, open: None, layers: level.layers.clone(), before: String::new() };
                    if let Some(n) = outer {
                        inside.shell = level.layers[n].1;
                        inside.layers.truncate(n);
                    }
                    let mut length = length;
                    if ch == '$' {
                        length += next.map_or(0, |(_, length)| length);
                    } else {
                        let quoted = outer.is_some() || level.open == Some('"');
                        inside.layers.push((
                            if quoted { QUOTED_BACKQUOTE } else { '`' },
                            inside.shell,
                        ));
                    }
                    result.push_str(&rest[..length]);
                    i += length;
                    let close = if ch == '$' { ')' } else { '`' };
                    around.push((close, outer.is_some(), std::mem::replace(&mut level, inside)));
                    continue;
                }
            }
            result.push_str(&rest[..length]);
            i += length;
            if level.open == Some('\'') && ch != '\'' {
                // Nothing else counts between single quotes.
            } else if let (true, Some((next, length))) =
                (Some(ch) == escape && next_is(&|next| next == ch || "$`".contains(next) || quotes.contains(&next)), next)
            {
                // `\"` is a character, not a quote.
                result.push_str(&template[i..i + length]);
                i += length;
                level.before.extend([ch, next]);
                continue;
            } else if ch == '(' && level.open.is_none() && !around.is_empty() {
                let inside = QuoteLevel { shell: level.shell, open: None, layers: level.layers.clone(), before: String::new() };
                around.push((')', false, std::mem::replace(&mut level, inside)));
                continue;
            } else if level.open.is_none() && ch == ')' && around.last().is_some_and(|(close, ..)| *close == ')') {
                if let Some((_, _, outer)) = around.pop() {
                    level = outer;
                }
                level.before.push('x');
                continue;
            } else if level.open == Some(ch) {
                level.open = None;
            } else if level.open.is_none() && quotes.contains(&ch) {
                if let Some(shell) = Self::command_string_shell(&level.before, level.shell, ch) {
                    // `bash -c "latexmk {file}"`: the inner shell needs quotes of its own.
                    let mut layers = level.layers.clone();
                    layers.push((ch, level.shell));
                    let inside = QuoteLevel { shell, open: None, layers, before: String::new() };
                    around.push((ch, false, std::mem::replace(&mut level, inside)));
                    continue;
                }
                level.open = Some(ch);
            }
            level.before.push(ch);
        }
        result
    }

    /// The shell that runs the string `quote` opens after `before`, a command
    /// line of `shell`: `bash -lc "…"`, `cmd /c "…"`, `eval "…"` or latexmk's
    /// `-pdflatex="…"`. None for any other quote.
    fn command_string_shell<'a>(before: &str, shell: &'a str, quote: char) -> Option<&'a str> {
        /// Commands that run the command after them.
        const PREFIXES: [&str; 16] =
            ["env", "exec", "command", "nohup", "nice", "time", "timeout", "sudo", "stdbuf", "{", "!", "if", "then", "else", "do", "while"];
        let (quotes, escape) = quote_rules(shell);
        // The words, and whether the last part of each path has a quote.
        let mut words: Vec<(String, bool)> = Vec::new();
        // Where the command under way starts in them.
        let mut start = 0;
        let mut word: Option<(String, bool)> = None;
        let mut open: Option<char> = None;
        let mut chars = before.chars().peekable();
        while let Some(ch) = chars.next() {
            let literal = (Some(ch) == escape && open != Some('\''))
                .then(|| chars.next_if(|next| matches!(next, ' ' | '\n') || Some(*next) == escape || quotes.contains(next)))
                .flatten();
            if literal == Some('\n') {
                // The command goes on in the next line.
            } else if let Some(next) = literal {
                word.get_or_insert_with(Default::default).0.push(next);
            } else if open == Some(ch) {
                open = None;
            } else if open.is_none() && quotes.contains(&ch) {
                open = Some(ch);
                word.get_or_insert_with(Default::default).1 = true;
            } else if open.is_none() && matches!(ch, ' ' | '\t') {
                words.extend(word.take());
            } else if open.is_none() && ";|&(\n".contains(ch) && !(ch == '&' && word.as_ref().is_some_and(|(word, _)| word.ends_with('>'))) {
                words.extend(word.take());
                start = words.len();
            } else {
                let word = word.get_or_insert_with(Default::default);
                word.0.push(ch);
                word.1 &= open.is_some() || !matches!(ch, '/' | '\\');
            }
        }
        if let Some((word, _)) = word {
            if !word.starts_with('-') || !word.ends_with("latex=") {
                return None;
            }
            // latexmk runs it, on Windows with cmd.exe whatever shell started latexmk.
            use crate::compat::WindowsShell;
            return Some(match crate::compat::windows_shell(Some(shell)) {
                WindowsShell::PowerShell if cfg!(windows) => "cmd",
                WindowsShell::Posix if cfg!(windows) => "cmd",
                WindowsShell::PowerShell => "sh",
                _ => shell,
            });
        }
        let last = words.pop()?.0.to_ascii_lowercase();
        if matches!(last.as_str(), "eval" | "iex") {
            return Some(shell);
        }
        let is_flag = matches!(last.as_str(), "/c" | "/k" | "-command")
            || last.strip_prefix('-').is_some_and(|f| f.len() <= 4 && f.ends_with('c') && f.bytes().all(|b| b.is_ascii_lowercase()));
        if !is_flag {
            return None;
        }
        words.iter().enumerate().rev().find_map(|(at, (word, is_quoted))| {
            let name = word.rsplit(['/', '\\']).next().unwrap_or(word).to_ascii_lowercase();
            let name = name.strip_suffix(".exe").unwrap_or(&name);
            let is_posix = matches!(name, "sh" | "bash" | "dash" | "zsh" | "ksh" | "fish");
            if !is_posix && !matches!(name, "cmd" | "pwsh" | "powershell") {
                return None;
            }
            // A quoted word can be any argument: it must stand where a command
            // does. A bare name counts anywhere (`docker run --entrypoint sh
            // image -c "…"`): a shell missed here would run a file name as code.
            // Before single quotes only in the same command: `sh a.sh && python3 -c '…'`.
            if quote == '\'' && at < start {
                return None;
            }
            if *is_quoted {
                if escape.is_none() || at < start {
                    return None;
                }
                let first = words[start..at].iter().find(|(word, _)| word.starts_with('-') || !word.contains('='));
                if first.is_some_and(|(word, _)| !PREFIXES.contains(&word.as_str())) {
                    return None;
                }
                // `"bash" build.sh -c "…"`: the flag is the script's.
                let options = &words[at + 1..];
                let is_script = |n: usize| {
                    let takes_value = n > 0 && (options[n - 1].0.starts_with("--") || options[n - 1].0.ends_with(['o', 'O']));
                    !options[n].0.starts_with(['-', '+', '$']) && !takes_value
                };
                if is_posix && (0..options.len()).any(is_script) {
                    return None;
                }
            }
            Some(match name {
                // cmd.exe has one kind of quote for every program.
                _ if escape.is_none() => shell,
                "cmd" => "cmd",
                "pwsh" | "powershell" => "pwsh",
                _ => "sh",
            })
        })
    }

    /// Keeps TeX from cutting its messages at column 79, as for the built-in
    /// commands, unless the user set a width where the build runs.
    fn custom_build_environment(&self) -> std::collections::HashMap<String, String> {
        const WIDTH: &str = "max_print_line";
        let is_set = self.remote.is_none() && std::env::var_os(WIDTH).is_some();
        (!is_set).then(|| (WIDTH.to_string(), "10000".to_string())).into_iter().collect()
    }

    /// `value` for a place inside the template's own `quote`, which stays open around it.
    fn shell_quote_inside(shell: &str, quote: char, value: &str) -> String {
        match crate::compat::windows_shell(Some(shell)) {
            crate::compat::WindowsShell::Cmd => {
                let quoted = Self::shell_quote(shell, value);
                quoted.strip_prefix('"').and_then(|q| q.strip_suffix('"')).unwrap_or(&quoted).to_string()
            }
            crate::compat::WindowsShell::PowerShell if quote == '"' => {
                let mut out = String::with_capacity(value.len());
                for c in value.chars() {
                    if matches!(c, '"' | '“' | '”' | '„' | '$' | '`') {
                        out.push('`');
                    }
                    out.push(c);
                }
                out
            }
            crate::compat::WindowsShell::PowerShell => {
                let quoted = remote_core::quote_powershell(value);
                quoted[1..quoted.len() - 1].to_string()
            }
            // Closes the quote, adds the quoted value and opens it again: one word.
            _ => format!("{quote}{}{quote}", Self::shell_quote(shell, value)),
        }
    }

    /// Shell-appropriate quoting: POSIX single-quote for POSIX/WSL shells,
    /// PowerShell single-quote doubling ASCII and Unicode smart quotes via
    /// `remote_core::quote_powershell`, and `cmd.exe` quoting that escapes `%`.
    fn shell_quote(shell: &str, value: &str) -> String {
        let dialect = crate::compat::windows_shell(Some(shell));
        let safe: &[u8] = if dialect == crate::compat::WindowsShell::Cmd {
            b"/._-=+:@"
        } else {
            b"/._-=+:@%"
        };
        let clean = !value.is_empty()
            && value
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || safe.contains(&b));
        if clean {
            return value.to_string();
        }
        match dialect {
            crate::compat::WindowsShell::Cmd => {
                if !value.contains('%') {
                    return format!("\"{}\"", value.replace('"', "\"\""));
                }
                let mut out = String::with_capacity(value.len() + 8);
                for (i, part) in value.split('%').enumerate() {
                    if i > 0 {
                        out.push_str("^%");
                    }
                    if !part.is_empty() {
                        out.push('"');
                        out.push_str(&part.replace('"', "\"\""));
                        out.push('"');
                    }
                }
                out
            }
            crate::compat::WindowsShell::PowerShell => remote_core::quote_powershell(value),
            _ => format!("'{}'", value.replace('\'', "'\"'\"'")),
        }
    }

    /// The shipped Tectonic preset — not an engine stage, so a live build
    /// rewrites it with an explicit isolated `--outdir {outdir}`.
    pub const TECTONIC_PRESET_COMMAND: &'static str = "tectonic --synctex {file}";
    const TECTONIC_LIVE_COMMAND: &'static str = "tectonic --synctex --outdir {outdir} {file}";

    /// The command a live build actually runs: the shipped Tectonic
    /// preset gets a known-safe `--outdir` rewrite; any other custom
    /// command must already carry `{outdir}` or the run is rejected —
    /// never a warn-and-run into the regular output directory.
    pub fn live_effective_command(command_text: &str) -> Result<String, String> {
        if command_text == Self::TECTONIC_PRESET_COMMAND {
            Ok(Self::TECTONIC_LIVE_COMMAND.to_string())
        } else if command_text.contains("{outdir}") {
            Ok(command_text.to_string())
        } else {
            Err(format!(
                "Live Compile needs an {{outdir}} placeholder in the custom build command so its output stays isolated — add {{outdir}} or choose a preset. Command: {command_text}"
            ))
        }
    }

    // ── Live compile bridge ──

    /// Bounded retry while an IME composition or a live cancellation is
    /// still in flight — the edit is held, never dropped.
    const LIVE_RETRY_MS: u64 = 150;

    /// Extensions whose edits can affect a TeX build.
    const LIVE_SOURCE_EXTENSIONS: [&'static str; 9] =
        ["tex", "sty", "cls", "bib", "bst", "def", "clo", "lco", "tikz"];

    /// The one build-input test: live scheduling, the unsaved overrides
    /// streamed to the helper, their flush key and an explicit Save's
    /// build all go by it (LX-23).
    fn is_build_input(path: &Path) -> bool {
        path.extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| Self::LIVE_SOURCE_EXTENSIONS.contains(&e.to_ascii_lowercase().as_str()))
    }

    /// The UI installs its monotonic clock (`glib::monotonic_time()/1000`)
    /// so every scheduler call shares one time base; tests inject a cell.
    pub fn set_live_clock(&mut self, clock: std::rc::Rc<dyn Fn() -> u64>) {
        self.live_now = clock;
    }
    pub fn live_now_ms(&self) -> u64 {
        (self.live_now)()
    }
    pub fn set_low_power_probe(&mut self, probe: std::rc::Rc<dyn Fn() -> bool>) {
        self.low_power = probe;
    }

    /// Pushes the persisted live settings into the scheduler — enabled
    /// flag and local preview delay. Returns the requests a toggle change produced (a live run
    /// may need cancelling) for the caller to dispatch.
    pub fn sync_live_settings(&mut self, store: &SettingsStore) -> Vec<LiveRequest> {
        let delay = store.live_compile_delay_milliseconds().max(0) as u64;
        self.live.set_delay(build_feature::live::effective_delay_ms(delay, (self.low_power)()));
        // The embedded editing preview replaces compiler live builds while
        // selected; manual/final builds keep the scheduler's manual slot.
        let embedded = self.embedded_wanted(store);
        if embedded && self.embedded.status == crate::embedded_preview::PreviewStatus::Off {
            // Just enabled: start typesetting without waiting for an edit.
            self.embedded.status = crate::embedded_preview::PreviewStatus::Updating;
            self.embedded.request_flush(self.live_now_ms());
        } else if !embedded && self.embedded.status != crate::embedded_preview::PreviewStatus::Off {
            self.stop_embedded();
        }
        if !embedded {
            self.embedded.restart_wanted = false;
        }
        if self.remote.is_some() && store.live_compile_enabled() && !embedded {
            self.embedded.status = crate::embedded_preview::PreviewStatus::Unavailable(
                crate::l10n::tr(
                    crate::l10n::resolve_language(crate::settings::AppLanguage::from_raw(
                        &store.prefs().string("appearance.language").unwrap_or_else(|| "system".into()),
                    )),
                    "remote.preview.unsupported",
                ),
            );
        }
        self.live.set_enabled(store.live_compile_enabled() && !embedded && self.remote.is_none())
    }

    /// Live compile is on, the embedded backend is selected and the
    /// project exists. SSH projects preview their local mirror through the
    /// embedded backend regardless of the local-project backend setting.
    pub fn embedded_wanted(&self, store: &SettingsStore) -> bool {
        crate::embedded_preview::SUPPORTED
            && store.live_compile_enabled()
            && (self.remote.is_some() || store.live_preview_backend() == "embedded")
            && self.project_url.is_some()
    }

    /// A committed-session change arrived via `syncSnapshotFromSession`.
    /// Only a real text change counts: saves and snapshot republishes
    /// carry the same `(path, text revision)` and must not re-arm the
    /// debounce — that is what stops an own-save → live-compile loop.
    pub fn note_source_edit(&mut self, store: &SettingsStore) -> Vec<LiveRequest> {
        // Borrow the snapshot's identity fields only — cloning the whole
        // document text per keystroke was an O(document) pass the
        // disabled-by-default feature must never cost.
        let Some(snapshot) = self.document_snapshot.as_ref() else {
            return Vec::new();
        };
        if !Self::is_build_input(Path::new(snapshot.path.raw_value())) {
            return Vec::new();
        }
        let signature = (snapshot.path.clone(), snapshot.text_revision);
        if self.live_edit_signature.as_ref() == Some(&signature) {
            return Vec::new();
        }
        self.live_edit_signature = Some(signature);
        self.live_context_key = Some((
            self.build_source_url(),
            self.build_command_text.trim().to_string(),
        ));
        let mut requests = self.sync_live_settings(store);
        if self.embedded_wanted(store) {
            self.embedded.note_edit(self.live_now_ms());
        } else {
            requests.extend(self.live.note_edit(self.live_now_ms()));
        }
        requests
    }

    /// Timer delay for the UI: the scheduler's original deadline (it must
    /// not be reset by retries); an IME composition or an in-flight run —
    /// live being cancelled or a manual build — retries at a bounded rate
    /// instead of dropping the edit or busy-polling.
    pub fn live_poll_delay(&self, composing: bool) -> Option<u64> {
        let now = self.live_now_ms();
        self.live.pending_deadline().map(|deadline| {
            if deadline > now {
                deadline - now
            } else if composing || self.live.active().is_some() {
                Self::LIVE_RETRY_MS
            } else {
                1
            }
        })
    }

    /// The GLib timer fired — forward to the scheduler.
    pub fn poll_live(&mut self, composing: bool) -> Vec<LiveRequest> {
        self.live_composing.set(composing);
        self.live.poll(self.live_now_ms(), composing)
    }

    /// Performs the scheduler's requests — the only place runs start or
    /// are asked to stop.
    pub fn dispatch_live_requests(
        &mut self,
        requests: Vec<LiveRequest>,
        store: &SettingsStore,
        language: &'static str,
    ) {
        for request in requests {
            match request {
                LiveRequest::Cancel { .. } => self.cancel_build(),
                LiveRequest::StartLive { token, .. } | LiveRequest::StartManual { token } => {
                    self.start_build_impl(store, language, token)
                }
            }
        }
    }

    /// A scheduler reservation ended before/without the process path —
    /// releases the slot and dispatches queued work (queued manual, due
    /// edit) through the normal completion path.
    fn finish_run(&mut self, token: LiveRunToken, store: &SettingsStore, language: &'static str) {
        if self.active_run.as_ref().map(|r| r.token) == Some(token) {
            self.active_run = None;
        }
        let (_, requests) = self.live.completed(
            token,
            self.live_now_ms(),
            self.live_composing.get(),
        );
        self.dispatch_live_requests(requests, store, language);
    }

    /// Workspace switch/close/target teardown: drops pending live work and
    /// cancels a live run — the emitted `Cancel` goes through the same
    /// `cancel_build` path the toolbar uses, so a remote run's upload
    /// flag is set too. An in-flight run is kept as an orphan so its late
    /// completion still frees the scheduler slot — its results just never
    /// publish.
    pub fn invalidate_live(&mut self) {
        let requests = self.live.invalidate();
        self.live_edit_signature = None;
        self.live_context_key = None;
        // In-flight binding/query responses belong to the old context.
        self.binding_refresh_seq.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.synctex_query_seq
            .set(self.synctex_query_seq.get().wrapping_add(1));
        if let Some(run) = self.active_run.take() {
            if self.live.active() == Some(run.token) {
                self.orphaned_runs.push(run);
            }
        }
        for request in requests {
            if let LiveRequest::Cancel { .. } = request {
                self.cancel_build();
            }
        }
    }

    // ── Embedded editing preview ──

    /// Open TeX-like buffers of the project: (absolute path, content hash,
    /// text, modified). Modified ones are the unsaved sources streamed to
    /// the helper; all of them form the SyncTeX source identity.
    /// Every open build input with its memoized content hash, and the text
    /// of the modified ones: the helper reads clean ones from disk.
    fn embedded_sessions(&self) -> Vec<(PathBuf, u64, Option<String>)> {
        let Some(root) = self.project_url.as_ref() else {
            return Vec::new();
        };
        self.registered_sessions
            .iter()
            .filter(|session| Self::is_build_input(Path::new(session.path().raw_value())))
            .map(|session| {
                let snap = session.snapshot();
                let text = (snap.save_state != DocumentSaveState::Clean).then(|| snap.text.into());
                (root.join(session.path().raw_value()), session.content_hash().raw_value, text)
            })
            .collect()
    }

    fn embedded_identity(&self) -> crate::embedded_preview::BufferSnapshot {
        let Some(root) = self.project_url.as_ref() else {
            return Default::default();
        };
        self.registered_sessions
            .iter()
            .filter(|session| Self::is_build_input(Path::new(session.path().raw_value())))
            .map(|session| (root.join(session.path().raw_value()), session.content_hash().raw_value))
            .collect()
    }

    pub fn embedded_poll_delay(&self, composing: bool) -> Option<u64> {
        let window = build_feature::live::effective_delay_ms(crate::embedded_preview::COALESCE_MS, (self.low_power)());
        self.embedded.poll_delay(self.live_now_ms(), composing, window)
    }

    /// Something other than a text edit may have changed what the helper
    /// must read (a save turned buffers clean, a file changed on disk).
    pub fn request_embedded_refresh(&mut self, store: &SettingsStore) {
        if self.embedded_wanted(store) && self.embedded.is_running() {
            self.embedded.request_flush(self.live_now_ms());
        }
    }

    /// `request_embedded_refresh` for a cause the flush key cannot see: the next flush sends even with an unchanged key.
    pub fn request_embedded_refresh_forced(&mut self, store: &SettingsStore) {
        if self.embedded_wanted(store) && self.embedded.is_running() {
            self.embedded.request_flush_forced(self.live_now_ms());
        }
    }

    /// A change of `path` on disk (the watcher, `DiskChanged`), requested AFTER `process_disk_change` adopted it. An open source TeX reads from the
    /// editor is in the flush key through its content hash, so its change shows there and the refresh is not forced; any other file TeX may read
    /// (an unopened `\input`, a figure, an open `.md`) is not in the key: its event forces the flush.
    pub fn request_embedded_refresh_for_disk_change(&mut self, path: &Path, store: &SettingsStore) {
        if self.is_embedded_key_source(path) {
            self.request_embedded_refresh(store);
        } else {
            self.request_embedded_refresh_forced(store);
        }
    }

    /// An open session whose extension is one the editor feeds the helper (`LIVE_SOURCE_EXTENSIONS`): its content hash is in the flush key.
    fn is_embedded_key_source(&self, path: &Path) -> bool {
        let Some(root) = self.project_url.as_ref() else { return false };
        Self::is_build_input(path)
            && self.registered_sessions.iter().any(|s| root.join(s.path().raw_value()).as_path() == path)
    }

    fn arm_synctex_recovery(&mut self) {
        if self.synctex_recovery_armed {
            return;
        }
        self.synctex_recovery_armed = true;
        if crate::embedded_preview::SUPPORTED {
            self.embedded.request_flush(self.live_now_ms());
        }
    }

    /// The coalescing timer fired: stream the newest buffers now. Never
    /// waits for the helper's current work — it rolls back and restarts.
    pub fn flush_embedded_preview(&mut self, store: &SettingsStore) {
        if !self.embedded_wanted(store) && !self.synctex_recovery_armed {
            self.stop_embedded();
            return;
        }
        let (Some(root), Some(main)) = (self.project_url.clone(), self.build_source_relative_path())
        else {
            self.embedded.pending_since = None;
            self.embedded.status = crate::embedded_preview::PreviewStatus::Unavailable(
                self.build_target_message
                    .clone()
                    .unwrap_or_else(|| WorkspaceBuildError::NoActiveDocument.to_string()),
            );
            return;
        };
        let Some(sink) = self.sink() else { return };
        let sessions = self.embedded_sessions();
        let identity = sessions.iter().map(|(p, h, _)| (p.clone(), *h)).collect();
        let buffers = sessions
            .into_iter()
            .filter_map(|(path, hash, text)| Some((path, hash, text?)))
            .collect();
        let program = self.exact_equation_profile(store).map(|profile| profile.engine.raw_value());
        let outcome = self.embedded.flush(crate::embedded_preview::UpdateContext {
            root: &root,
            main_relative: &main,
            buffers,
            identity,
            sink,
            program,
        });
        // A skipped flush gets no `idle` reply: bind SyncTeX here, as the `idle` outcome would.
        if outcome == crate::embedded_preview::FlushOutcome::Skipped && self.displaying_editing_preview() {
            if let Some(publication) = self.embedded.rebind_candidate() {
                self.bind_editing_preview(&publication);
            }
        }
    }

    /// Helper output. Returns true when the displayed PDF changed.
    pub fn apply_embedded_event(
        &mut self,
        session: u64,
        event: crate::embedded_preview::PreviewEvent,
    ) -> bool {
        use crate::embedded_preview::ApplyOutcome;
        match self.embedded.apply(session, event) {
            ApplyOutcome::Display(publication) => {
                self.display_embedded_publication(publication);
                true
            }
            ApplyOutcome::Rebind(publication) => {
                if self.displaying_editing_preview() && self.embedded.bound_snapshot.is_none() {
                    self.bind_editing_preview(&publication);
                }
                false
            }
            ApplyOutcome::Nothing => {
                // A helper that died took its session directory with it.
                if !self.embedded.is_running() {
                    self.drop_editing_preview_binding();
                }
                false
            }
        }
    }

    fn display_embedded_publication(&mut self, p: crate::embedded_preview::Publication) {
        let Some(bytes) = p.bytes.clone() else { return };
        let source = self
            .build_source_relative_path()
            .unwrap_or_else(|| "main.tex".into());
        self.set_retained_pdf(p.pdf.to_string_lossy().into_owned(), source, bytes, p.bytes_hash);
        self.bind_editing_preview(&p);
    }

    /// SyncTeX only for a coherent publication compiled from exactly the
    /// sources the editor holds now (unsaved text included, not the disk).
    fn bind_editing_preview(&mut self, p: &crate::embedded_preview::Publication) {
        let snapshot = self.embedded.snapshot_for(p.generation).cloned();
        let current = self.embedded_identity();
        if p.synctex.is_some() && p.coherent && snapshot.as_ref() == Some(&current) {
            self.embedded.bound_snapshot = snapshot;
            self.refresh_synctex_binding(p.pdf.clone(), p.bytes.clone());
        } else {
            self.drop_editing_preview_binding();
        }
    }

    fn drop_editing_preview_binding(&mut self) {
        if !self.displaying_editing_preview() {
            return;
        }
        self.embedded.bound_snapshot = None;
        self.synctex_binding = None;
        self.binding_refresh_seq.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.synctex_state = WorkspaceSyncTeXState::Unavailable(
            "SyncTeX becomes available when the editing preview catches up with your edits."
                .into(),
        );
    }

    /// Forward/inverse sync on an editing preview only while the editor
    /// still holds the exact sources that preview was compiled from.
    fn editing_preview_synctex_allowed(&mut self) -> bool {
        if !self.displaying_editing_preview() {
            return true;
        }
        let current = self.embedded_identity();
        let allowed = self.synctex_binding.is_some()
            && self.embedded.bound_snapshot.as_ref() == Some(&current);
        if !allowed {
            self.drop_editing_preview_binding();
        }
        allowed
    }

    /// Stop the helper session (keeps the preview bytes on screen).
    pub fn stop_embedded(&mut self) {
        self.drop_editing_preview_binding();
        self.embedded.stop();
    }

    /// Workspace/target change: stop and forget final-build floors.
    fn reset_embedded_context(&mut self) {
        self.drop_editing_preview_binding();
        self.synctex_recovery_armed = false;
        self.embedded.reset_context();
    }

    /// Whether the preview should come back after a build-target change: an EDITING preview is on screen, or the helper runs and nothing has been retained yet. Never over a final build output: the reset drops the floors that keep a preview below the final PDF.
    fn embedded_comes_back(&self) -> bool {
        if self.retained_pdf.is_some() {
            self.displaying_editing_preview()
        } else {
            self.embedded.is_running()
        }
    }

    /// `reset_embedded_context` for a changed build target (resolver result or pin): remembers that the preview should return once a target exists, decided BEFORE the retained PDF is dropped. The flag survives a nil-target interval (nothing running then); `request_embedded_restart` consumes it.
    fn reset_embedded_context_for_target_change(&mut self) {
        let restart = self.embedded.restart_wanted || self.embedded_comes_back();
        self.reset_embedded_context();
        self.embedded.restart_wanted = restart;
    }

    /// After a build-target change: with a target again and the embedded preview wanted, restart the preview the change retired (unforced: the stop cleared the flush key). The caller arms the embedded timer.
    pub fn request_embedded_restart(&mut self, store: &SettingsStore) {
        if !self.embedded.restart_wanted || self.build_source_relative_path().is_none() {
            return;
        }
        self.embedded.restart_wanted = false;
        if self.embedded_wanted(store) {
            self.embedded.request_flush(self.live_now_ms());
        }
    }

    /// `startBuild` — the manual entry point (toolbar, ⇧↩): routed through
    /// the scheduler so a manual run queues behind a cancelling live run
    /// and never overlaps it.
    pub fn start_build(&mut self, store: &SettingsStore, language: &'static str) {
        let requests = self.live.request_manual();
        self.dispatch_live_requests(requests, store, language);
    }

    /// The reserved half of `startBuild` — the scheduler already owns the
    /// slot for `token`; every early exit completes the reservation so
    /// queued work frees. Verbatim port: main-document session adoption,
    /// persist dirty sessions before root discovery, generated-path
    /// declaration, pipeline selection.
    fn start_build_impl(
        &mut self,
        store: &SettingsStore,
        language: &'static str,
        token: LiveRunToken,
    ) {
        /// Every early return below must release the reservation.
        macro_rules! bail {
            ($($body:tt)*) => {{
                $($body)*
                self.finish_run(token, store, language);
                return;
            }};
        }
        if self.is_building() {
            bail!();
        }
        if !matches!(self.phase, WorkspacePhase::Ready) {
            bail!();
        }
        // A manual build is the final output: previews of edits it already
        // contains (even ones still being coalesced) must not replace it.
        if token.kind == LiveRunKind::Manual {
            if self.remote.is_some() {
                self.embedded.note_final_build_started_at(
                    self.remote_saved_edit_revision.unwrap_or(self.embedded.edit_revision),
                );
            } else {
                self.embedded.note_final_build_started();
            }
        }
        // Root discovery must see edits to inactive main/preamble files too.
        if self.remote.is_none() {
            if let Some(problem) = self.persist_dirty_sessions() {
                bail!(self.build_state = WorkspaceBuildState::Failed(problem););
            }
        }
        if self.remote.is_none() {
            self.refresh_build_target();
        }
        let source_url = if self.remote.is_some() {
            self.remote_saved_build_source.clone().or_else(|| self.build_source_url())
        } else {
            self.build_source_url()
        };
        let (Some(root), Some(source_url)) =
            (self.project_url.clone(), source_url)
        else {
            let reason = self
                .build_target_message
                .clone()
                .unwrap_or_else(|| WorkspaceBuildError::NoActiveDocument.to_string());
            bail!(
                self.build_state = WorkspaceBuildState::Failed(reason.clone());
                self.build_log_text = reason;
                // A live run never takes the console from the user.
                if token.kind == LiveRunKind::Manual {
                    self.console_section = ConsoleSection::Log;
                    self.bottom_panel_visible = true;
                }
            );
        };
        // The build target or command changed since the edit was noted —
        // rebuild the debounce against the new context instead of
        // compiling the stale one.
        if token.kind == LiveRunKind::Live {
            let key = (
                Some(source_url.clone()),
                self.build_command_text.trim().to_string(),
            );
            if self.live_context_key.as_ref() != Some(&key) {
                self.live_context_key = Some(key);
                let requests = self.live.note_edit(self.live_now_ms());
                self.dispatch_live_requests(requests, store, language);
                self.finish_run(token, store, language);
                return;
            }
        }
        // Open a session for a main target that has none yet so its disk
        // baseline is tracked like every other open document.
        if !self.is_active_document(&source_url) && self.session_for_url(&source_url).is_none() {
            if let (Ok(text), Ok(file)) = (
                Self::read_exact_utf8(&source_url),
                Self::project_file(&source_url, &root),
            ) {
                if let Ok(session) = self.registry.open(
                    &root,
                    &file,
                    text.clone(),
                    Some(DiskContentHash::hashing(&text)),
                ) {
                    self.registered_sessions.push(session);
                }
            }
        }
        let Ok(relative) = Self::relative_path(&source_url, &root) else {
            bail!(self.build_state =
                WorkspaceBuildState::Unavailable(WorkspaceBuildError::NoActiveDocument.to_string()););
        };
        if self.session_for_url(&source_url).is_none() {
            bail!(self.build_state =
                WorkspaceBuildState::Unavailable(WorkspaceBuildError::NoActiveDocument.to_string()););
        }

        let relative_source = relative.raw_value().to_string();
        // Live runs compile into `.pitex-live/<source stem>/` so regular
        // outputs, source discovery and remote sync stay untouched.
        let live_ctx = (token.kind == LiveRunKind::Live)
            .then(|| LiveRunContext::for_source(&relative_source));
        let stem = Path::new(&relative_source)
            .with_extension("")
            .to_string_lossy()
            .into_owned();
        let generated: HashSet<String> = Self::GENERATED_OUTPUT_EXTENSIONS
            .iter()
            .map(|ext| match &live_ctx {
                Some(ctx) => format!("{}/{}.{ext}", ctx.output_directory, ctx.basename()),
                None => format!("{stem}.{ext}"),
            })
            .collect();
        // `prepareRemoteBuild(outputs: generated.sorted(), required: pdf)`
        // — computed now; `generated` is consumed by `BuildTarget::new`.
        let mut generated_with_dir = generated;
        if let Some(ctx) = &live_ctx {
            // `build_directory_path` must itself be a declared generated
            // path (BuildTarget::new's source-deletion guard).
            generated_with_dir.insert(ctx.output_directory.clone());
        }
        let generated_sorted: Vec<String> = {
            let mut sorted: Vec<String> = generated_with_dir.iter().cloned().collect();
            sorted.sort();
            sorted
        };
        let output_pdf = live_ctx
            .as_ref()
            .map(|ctx| ctx.output_pdf.clone())
            .unwrap_or_else(|| format!("{stem}.pdf"));
        let target = match BuildTarget::new(
            &root,
            relative_source.clone(),
            output_pdf.clone(),
            generated_with_dir,
            live_ctx.as_ref().map(|ctx| ctx.output_directory.clone()),
        ) {
            Ok(t) => t,
            Err(_) => {
                bail!(self.build_state = WorkspaceBuildState::Failed(format!(
                    "The build target could not be constructed for {relative_source}."
                )););
            }
        };

        let build_prefs = &store.settings.build;
        // The main document's magic comments pick the engine and switches
        // for presets and the engine setting; a custom command is the user's.
        // For a remote build, use the magic comments captured when the build
        // snapshot was saved/uploaded so mid-upload edits cannot mismatch the
        // file on the device.
        let magic = if self.remote.is_some() {
            self.remote_saved_magic
                .clone()
                .or_else(|| {
                    read_text_capped(&source_url)
                        .map(|text| build_core::TeXMagicComments::parse_header(&text))
                })
                .unwrap_or_default()
        } else {
            self.live_text(&source_url)
                .or_else(|| read_text_capped(&source_url))
                .map(|text| build_core::TeXMagicComments::parse_header(&text))
                .unwrap_or_default()
        };
        // Shell escape runs whatever the document asks, so a cloned project
        // gets it only once the user approved shell commands.
        let shell_escape = magic.shell_escape && build_prefs.custom_shell_acknowledged;
        let shell_escape_notice = (magic.shell_escape && !shell_escape)
            .then(|| crate::l10n::tr(language, "build.shell_escape_needs_approval"));
        let engine_options = build_core::EngineOptions {
            halt_on_error: build_prefs.stops_after_first_error,
            shell_escape,
            bib_program: magic.bib_program.clone(),
        };
        // A blank build-command field falls back to the Settings fallback command.
        let command_text = build_prefs.build_command(&self.build_command_text).trim().to_string();
        let pipeline = if let Some(stage) = Self::engine_stage_for_preset(&command_text) {
            BuildPipeline::single_pass(magic.engine.unwrap_or(stage), engine_options.clone())
        } else if !command_text.is_empty() {
            if !build_prefs.custom_shell_acknowledged {
                bail!(self.build_state = WorkspaceBuildState::Failed(
                    WorkspaceBuildError::CustomShellNotAcknowledged.to_string(),
                ););
            }
            // Live custom commands must keep output isolated — a missing
            // `{outdir}` is a configuration error, never a warn-and-run
            // into the regular output directory.
            let effective = if token.kind == LiveRunKind::Live {
                match Self::live_effective_command(command_text.as_str()) {
                    Ok(command) => command,
                    Err(reason) => {
                        bail!(
                            self.build_state = WorkspaceBuildState::Failed(reason.clone());
                            self.build_log_text = reason;
                        );
                    }
                }
            } else {
                command_text.clone()
            };
            let out_dir = live_ctx
                .as_ref()
                .map(|ctx| ctx.output_directory.as_str())
                .unwrap_or("");
            // Remote builds execute in the device's `/bin/sh` regardless
            // of the local `customShellExecutable` — POSIX quoting there;
            // cmd/PowerShell rules only apply to local Windows runs.
            let shell = if self.remote.is_some() {
                "/bin/sh".to_string()
            } else {
                let configured = store.custom_shell_executable();
                if configured.trim().is_empty() {
                    if cfg!(windows) {
                        "cmd.exe".to_string()
                    } else {
                        "/bin/sh".to_string()
                    }
                } else {
                    configured
                }
            };
            let command = if token.kind == LiveRunKind::Live {
                Self::substitute_placeholders_for_source(&relative_source, &effective, out_dir, &shell, true)
            } else {
                // Values go verbatim into the user's own command, which can
                // quote them itself. The shipped preset has no quotes.
                let quoted = command_text == Self::TECTONIC_PRESET_COMMAND;
                Self::substitute_placeholders_for_source(&relative_source, &effective, "", &shell, quoted)
            };
            let authority = match ShellAuthority::new(
                ShellAuthoritySource::UserConfiguration,
                true,
                "User-configured build command executed via a login shell.",
            ) {
                Ok(a) => a,
                Err(e) => {
                    bail!(self.build_state = WorkspaceBuildState::Failed(e.to_string()););
                }
            };
            match LoginShellCommandPlan::new(
                shell,
                command,
                WorkingDirectoryPolicy::ProjectRoot,
                build_core::EnvironmentPolicy::Inherit { overrides: self.custom_build_environment() },
                authority,
            ) {
                Ok(plan) => BuildPipeline::Custom(plan),
                Err(_) => {
                    bail!(self.build_state =
                        WorkspaceBuildState::Failed("The configured build command is not valid.".into()););
                }
            }
        } else {
            let stage = match build_prefs.engine {
                TeXEnginePreference::PdfLaTeX => BuildToolStage::Latexmk,
                TeXEnginePreference::XeLaTeX => BuildToolStage::LatexmkXeLaTeX,
                TeXEnginePreference::LuaLaTeX => BuildToolStage::LatexmkLuaLaTeX,
            };
            BuildPipeline::single_pass(magic.engine.unwrap_or(stage), engine_options.clone())
        };

        if let Err(e) = self.build_orchestrator.select(target, pipeline) {
            bail!(self.build_state =
                WorkspaceBuildState::Failed(format!("The build could not be configured: {e}")););
        }
        let Some(build_id) = BuildID::new(format!("build-{}", uuid_v4())).ok() else {
            bail!(self.build_state =
                WorkspaceBuildState::Failed("The build could not be started.".into()););
        };
        self.active_run = Some(ActiveRun {
            build: build_id.clone(),
            token,
            live: live_ctx,
            source: relative_source.clone(),
        });
        self.invalidate_synctex_for_build();
        self.build_state = WorkspaceBuildState::Building;
        self.build_log_text.clear();
        if let Some(notice) = shell_escape_notice {
            self.build_log_text.push_str(&notice);
            self.build_log_text.push('\n');
        }
        self.build_issues.clear();

        let orchestrator = self.build_orchestrator.clone();
        let built_pdf_over_cap = self.built_pdf_over_cap.clone();
        let built_pdf_url = self.project_url.as_ref().map(|root| root.join(&output_pdf));
        // The UI explicitly saved/uploaded sources before requesting a
        // remote final build. A build itself must not upload newer edits.
        let remote_build = self.remote.as_ref().map(|r| r.executor.clone());
        let cancel_flag = self.build_cancel_requested.clone();
        cancel_flag.store(false, std::sync::atomic::Ordering::SeqCst);
        if let Some(sink) = self.sink() {
            let handler_sink = sink.clone();
            let handler_build = build_id.clone();
            std::thread::spawn(move || {
                if let Some(executor) = remote_build {
                    executor.set_outputs(generated_sorted, Some(output_pdf.clone()));
                    if cancel_flag.load(std::sync::atomic::Ordering::SeqCst) {
                        let _ = sink.send(WorkspaceMessage::RemoteBuildPrepFailed {
                            build: build_id.clone(),
                            problem: "Build cancelled.".into(),
                        });
                        return;
                    }
                }
                let outcome = orchestrator.build(
                    build_id.clone(),
                    Arc::new(move |event| {
                        let _ = handler_sink.send(WorkspaceMessage::BuildEvent {
                            build: handler_build.clone(),
                            event,
                        });
                    }),
                );
                // The orchestrator keeps no bytes of a PDF over its cap: the
                // one copy the preview shows is read here, off the UI thread.
                if matches!(&outcome, Ok(o) if matches!(o.lifecycle, BuildLifecycle::Succeeded { .. })) {
                    let bytes = built_pdf_url
                        .filter(|url| file_len(url).is_some_and(|len| len > build_core::MAX_BUILD_PDF_BYTES))
                        .and_then(|url| std::fs::read(url).ok())
                        .map(Arc::from);
                    *built_pdf_over_cap.lock().unwrap() = bytes.map(|bytes| (build_id.clone(), bytes));
                }
                let _ = sink.send(WorkspaceMessage::BuildFinished {
                    build: build_id.clone(),
                    outcome: outcome.map_err(|e| e.to_string()),
                    output_pdf,
                });
            });
        }
    }

    /// `handleBuildEvent` — verbatim, gated on the run that produced it:
    /// a superseded live run cannot write into a newer run's console.
    pub fn apply_build_event(&mut self, build: &BuildID, event: BuildEvent) {
        let Some(run) = self.active_run.as_ref() else { return };
        if &run.build != build || !self.live.accepts_active_result(run.token) {
            return;
        }
        match event {
            BuildEvent::Log(entry) => append_build_log(&mut self.build_log_text, &entry.text),
            BuildEvent::Issue(record) => self.build_issues.push(record),
            BuildEvent::IssuesReplaced(issues) => self.build_issues = issues,
            BuildEvent::Lifecycle(_) | BuildEvent::StageStarted { .. } => {}
        }
    }

    /// Terminal mapping + `switchToPDFOnBuild` / `jumpToCursorAfterBuild`
    /// follow-ups. The scheduler releases the slot first; an uncancelled
    /// same-generation result may publish even with newer edits pending.
    /// Retired runs only release busy state. Returns `Some(pdf_path)` when
    /// the UI should also load the built PDF (absolute path).
    pub fn apply_build_finished(
        &mut self,
        build: BuildID,
        outcome: Result<BuildOutcome, String>,
        output_pdf: &str,
        store: &SettingsStore,
        language: &'static str,
    ) -> Option<PathBuf> {
        // Identify the finishing run — the current one, or an orphan whose
        // completion must still free the scheduler slot.
        let (run, current) = if self.active_run.as_ref().map(|r| &r.build) == Some(&build) {
            (self.active_run.take().unwrap(), true)
        } else if let Some(pos) = self.orphaned_runs.iter().position(|r| r.build == build) {
            (self.orphaned_runs.remove(pos), false)
        } else {
            // Unknown or already-completed run — nothing to free, nothing
            // to publish.
            return None;
        };
        let mut follow_up = Vec::new();
        let completion = if self.live.active() == Some(run.token) {
            let (status, requests) = self.live.completed(
                run.token,
                self.live_now_ms(),
                self.live_composing.get(),
            );
            follow_up = requests;
            Some(status)
        } else {
            None
        };
        let published = if current && matches!(completion, Some(LiveCompletion::Current(_))) {
            self.publish_build_outcome(&run, outcome, output_pdf, store)
        } else {
            // Retired or unrecognized scheduler token: release busy state
            // without publishing an artifact, error, or SyncTeX binding.
            self.built_pdf_over_cap.lock().unwrap().take();
            if self.is_building() {
                self.restore_retained_state();
            }
            None
        };
        self.dispatch_live_requests(follow_up, store, language);
        if !self.is_building() {
            self.autosave_lock_retries.clear();
            let deferred = std::mem::take(&mut self.deferred_saves);
            if let Some(root) = self.project_url.clone() {
                for path in deferred {
                    let is_dirty = self
                        .registered_sessions
                        .iter()
                        .find(|s| s.path() == &path)
                        .is_some_and(|s| s.snapshot().save_state == DocumentSaveState::Dirty);
                    if is_dirty && self.read_write {
                        let url = root.join(path.raw_value());
                        self.save_session_at(&path, url, false);
                    }
                }
            }
            if self
                .document_snapshot
                .as_ref()
                .is_some_and(|s| s.save_state == DocumentSaveState::Dirty)
            {
                if let Some(cb) = &mut self.on_autosave_schedule {
                    cb();
                }
            }
        }
        if !self.is_building()
            && self.remote.is_some()
            && (!self.pending_disk_uploads.is_empty() || !self.pending_save_as_verifications.is_empty())
        {
            self.push_remote();
        }
        published
    }

    /// Applies an accepted run's outcome to build state/UI-visible fields.
    /// Newer edits may still be queued; their run starts after publication.
    fn publish_build_outcome(
        &mut self,
        run: &ActiveRun,
        outcome: Result<BuildOutcome, String>,
        output_pdf: &str,
        store: &SettingsStore,
    ) -> Option<PathBuf> {
        // Live runs never steal the panel or jump on the manual-build
        // settings — cursor following is opt-in via its own preference.
        let (switch_to_pdf, jump_to_cursor) = if run.live.is_some() {
            (false, store.live_compile_follow_cursor())
        } else {
            (
                store.switch_to_pdf_on_build(),
                store.jump_to_cursor_after_build(),
            )
        };
        match outcome {
            Ok(outcome) => {
                self.build_issues = outcome.issues.clone();
                match outcome.lifecycle {
                    BuildLifecycle::Succeeded { .. } => {
                        let over_cap = self.built_pdf_over_cap.lock().unwrap().take();
                        // One copy, shared by the viewer and the build state.
                        let pdf: Arc<[u8]> = self
                            .build_orchestrator
                            .successful_pdf()
                            .map(Arc::from)
                            .or_else(|| over_cap.filter(|(build, _)| *build == run.build).map(|(_, bytes)| bytes))
                            .unwrap_or_default();
                        self.set_retained_pdf(
                            output_pdf.to_string(),
                            run.source.clone(),
                            pdf.clone(),
                            pdf_identity(&pdf),
                        );
                        let hash = self.retained_pdf.as_ref().map(|r| r.hash).unwrap_or(0);
                        self.build_state = WorkspaceBuildState::Succeeded {
                            hash,
                            pdf,
                            log: self.build_log_text.clone(),
                        };
                        if let Some(root) = self.project_url.clone() {
                            let pdf_url = root.join(output_pdf);
                            self.refresh_synctex_binding(pdf_url.clone(), None);
                            // A live run only produced hidden outputs —
                            // the project file set didn't change.
                            if run.live.is_none() {
                                self.rescan_project();
                            }
                            // A preview of an edit made after this build
                            // started keeps drafting on screen.
                            if run.live.is_none() {
                                if let Some(p) = self.embedded.note_final_build_published() {
                                    self.display_embedded_publication(p);
                                }
                            }
                            if switch_to_pdf {
                                self.inspector_visible = true;
                            }
                            // The query needs this PDF's binding, which the
                            // refresh above is still loading.
                            self.jump_after_binding =
                                jump_to_cursor.then(|| self.binding_refresh_seq.load(std::sync::atomic::Ordering::Relaxed));
                            return Some(pdf_url);
                        }
                    }
                    BuildLifecycle::Cancelled { .. } => {
                        self.build_state =
                            WorkspaceBuildState::Failed("Build cancelled.".into());
                    }
                    BuildLifecycle::Failed { exit_code, .. } => {
                        self.build_state = WorkspaceBuildState::Failed(format!(
                            "Build failed{}.",
                            exit_code.map(|c| format!(" (exit {c})")).unwrap_or_default()
                        ));
                    }
                    _ => {
                        self.build_state = WorkspaceBuildState::Failed(
                            "The build ended in an unexpected state.".into(),
                        );
                    }
                }
            }
            Err(e) => {
                // A failed process keeps the output it streamed and the
                // error follows it; with no output the error is the log.
                // Manual runs surface it in the console; a live failure
                // never steals the panel or the selected section.
                if !self.build_log_text.is_empty() && !self.build_log_text.ends_with('\n') {
                    append_build_log(&mut self.build_log_text, "\n");
                }
                append_build_log(&mut self.build_log_text, &e);
                self.build_state = WorkspaceBuildState::Failed(e);
                if run.live.is_none() {
                    self.console_section = ConsoleSection::Log;
                    self.bottom_panel_visible = true;
                }
            }
        }
        None
    }

    /// Idle state after a retired run drains — reports the cancellation
    /// honestly; the retained PDF keeps the last good page on screen
    /// regardless of status.
    fn restore_retained_state(&mut self) {
        self.build_state = WorkspaceBuildState::Failed("Build cancelled.".into());
    }

    pub fn cancel_build(&mut self) {
        // A remote build may still be uploading, with nothing running yet
        // for the orchestrator to cancel.
        if self.is_building() {
            self.build_cancel_requested
                .store(true, std::sync::atomic::Ordering::SeqCst);
        }
        let _ = self.build_orchestrator.cancel(2_000);
    }

    /// Build → Clean — removes generated artifacts (on an SSH project also
    /// on the device) and feeds the terminal. A project opened read-only
    /// removes nothing, here or on the device.
    pub fn clean_build_artifacts(&mut self) -> Result<(), &'static str> {
        if !self.read_write {
            return Err(READ_ONLY_PROJECT);
        }
        let Some(root) = self.project_url.clone() else { return Ok(()) };
        let Some(relative) = self.build_source_relative_path() else { return Ok(()) };
        let stem = Path::new(&relative)
            .with_extension("")
            .to_string_lossy()
            .into_owned();
        let sources: Vec<String> = self
            .project_files
            .iter()
            .filter_map(|url| Self::relative_path(url, &root).ok())
            .map(|rel| rel.raw_value().to_string())
            .collect();
        // The mirror cannot prove the bytes currently on the device.
        let generated_bbl = self.remote.is_none()
            && generated_bibliography(&root, &remote_core::join_relative(&root, &format!("{stem}.bbl")));
        let regenerable_ind = self.remote.is_none() && has_regenerable_index(&root, &stem, "ind", "ilg");
        let mut targets = clean_targets(&stem, &sources, generated_bbl, regenerable_ind);
        for (ext, log) in [("gls", "glg"), ("acr", "alg"), ("nls", "ilg")] {
            if self.remote.is_some() || !has_regenerable_index(&root, &stem, ext, log) {
                targets.retain(|target| *target != format!("{stem}.{ext}"));
            }
        }
        let kept = remove_build_outputs(&root, &targets);
        if let (Some(remote), Some(sink)) = (&self.remote, self.sink()) {
            let sync = remote.sync.clone();
            let root = remote.sync.mirror.directory.clone();
            // ssh must not block the main thread; the outputs are regenerated
            // by the next build either way.
            std::thread::spawn(move || {
                if let Err(err) = sync.remove_build_outputs(&targets) {
                    let _ = sink.send(WorkspaceMessage::RemoteCleanFailed { root, problem: err.to_string() });
                }
            });
        }
        self.latest_built_pdf_name = None;
        self.terminal_feed(format!(
            "\u{1b}[90mcleaned generated files for {stem}\u{1b}[0m\r\n"
        ));
        if !kept.is_empty() {
            self.terminal_feed(format!(
                "\u{1b}[31mcould not remove: {}\u{1b}[0m\r\n",
                kept.join(", ")
            ));
        }
        self.console_section = ConsoleSection::Terminal;
        self.bottom_panel_visible = true;
        Ok(())
    }

    /// `runCustomCommand` (⌃⌘B) — runs the saved command line in the
    /// terminal; requires the custom-shell acknowledgement. `shell` picks
    /// the `{outdir}` quoting rules.
    pub fn run_custom_command(&mut self, acknowledged: bool, shell: &str) {
        let template = self.custom_command_text.trim().to_string();
        if template.is_empty() {
            return;
        }
        if !acknowledged {
            self.terminal_feed(
                "\u{1b}[33mEnable shell commands in Settings → Compile first.\u{1b}[0m\r\n".into(),
            );
            self.console_section = ConsoleSection::Terminal;
            self.bottom_panel_visible = true;
            return;
        }
        let command = self.substitute_command_placeholders(&template, shell);
        if let Some(cb) = &mut self.on_terminal_send {
            cb(command);
        }
        self.console_section = ConsoleSection::Terminal;
        self.bottom_panel_visible = true;
    }

    /// `runTerminalInput` — sends a line to the embedded shell.
    pub fn run_terminal_input(&mut self, command: &str) {
        let trimmed = command.trim();
        if trimmed.is_empty() {
            return;
        }
        if let Some(cb) = &mut self.on_terminal_send {
            cb(trimmed.to_string());
        }
        self.console_section = ConsoleSection::Terminal;
        self.bottom_panel_visible = true;
    }

    pub(crate) fn terminal_feed(&mut self, text: String) {
        if let Some(cb) = &mut self.on_terminal_feed {
            cb(text);
        }
    }

    /// Magic comments (`% !TeX program`, etc.) of the current build target
    /// (or active document if no build target is resolved yet).
    fn live_header_text(&self, url: &Path) -> Option<String> {
        const CAP: usize = 4096;
        let take_prefix = |text: &document_session_core::DocumentText| {
            let mut out = String::with_capacity(text.len().min(CAP));
            for chunk in text.chunks() {
                if out.len() >= CAP {
                    break;
                }
                let remaining = CAP - out.len();
                if chunk.len() <= remaining {
                    out.push_str(chunk);
                } else {
                    let mut end = remaining;
                    while end > 0 && !chunk.is_char_boundary(end) {
                        end -= 1;
                    }
                    out.push_str(&chunk[..end]);
                    break;
                }
            }
            out
        };
        let active = self.is_active_document(url);
        self.open_session_snapshot(url)
            .filter(|s| active || s.save_state != DocumentSaveState::Clean)
            .map(|s| take_prefix(&s.text))
            .or_else(|| {
                active
                    .then(|| self.document_snapshot.as_ref().map(|s| take_prefix(&s.text)))
                    .flatten()
            })
    }

    pub fn main_magic_comments(&self) -> build_core::TeXMagicComments {
        let Some(url) = self
            .build_source_url()
            .or_else(|| self.active_document_url.clone())
        else {
            return build_core::TeXMagicComments::default();
        };
        let header = self.live_header_text(&url).or_else(|| {
            use std::io::Read;
            let file = document_session_core::open_regular_file(&url).ok()?;
            let mut buf = Vec::new();
            file.take(4096).read_to_end(&mut buf).ok()?;
            Some(String::from_utf8_lossy(&buf).into_owned())
        });
        header
            .map(|text| build_core::TeXMagicComments::parse_header(&text))
            .unwrap_or_default()
    }

    /// Effective exact-equation preview profile for the current project,
    /// applying the main document's `% !TeX program` override just like
    /// final builds do.
    pub fn exact_equation_profile(
        &self,
        store: &SettingsStore,
    ) -> Option<build_core::equation_exact::ExactEquationProfile> {
        let build_prefs = &store.settings.build;
        let command_text = build_prefs.build_command(&self.build_command_text);
        let command_text = command_text.trim();
        let magic = self.main_magic_comments();
        if !command_text.is_empty() {
            // The final build applies `% !TeX program` to a preset only.
            if Self::engine_stage_for_preset(command_text).is_none() {
                let mut profile =
                    build_core::equation_exact::ExactEquationProfile::resolve(command_text)?;
                if !build_prefs.custom_shell_acknowledged
                    && profile.shell_escape
                        == build_core::equation_exact::ExactEquationShellEscape::Enabled
                {
                    profile.shell_escape =
                        build_core::equation_exact::ExactEquationShellEscape::Disabled;
                }
                return Some(profile);
            }
            let mut profile = build_core::equation_exact::ExactEquationProfile::resolve_with_magic(
                command_text,
                &magic,
            )?;
            if magic.shell_escape && build_prefs.custom_shell_acknowledged {
                profile.shell_escape =
                    build_core::equation_exact::ExactEquationShellEscape::Enabled;
            }
            return Some(profile);
        }
        let stage = match build_prefs.engine {
            TeXEnginePreference::PdfLaTeX => BuildToolStage::Latexmk,
            TeXEnginePreference::XeLaTeX => BuildToolStage::LatexmkXeLaTeX,
            TeXEnginePreference::LuaLaTeX => BuildToolStage::LatexmkLuaLaTeX,
        };
        let engine = build_core::equation_exact::ExactEquationEngine::from_stage(
            magic.engine.unwrap_or(stage),
        )?;
        let shell_escape = if magic.shell_escape && build_prefs.custom_shell_acknowledged {
            build_core::equation_exact::ExactEquationShellEscape::Enabled
        } else {
            build_core::equation_exact::ExactEquationShellEscape::Disabled
        };
        Some(build_core::equation_exact::ExactEquationProfile {
            engine,
            shell_escape,
        })
    }

    // ── Project commands persistence (verbatim key scheme) ──

    fn load_project_commands(&mut self, store: &SettingsStore, root: &Path) {
        let key = format!("commands.{}", standardize(root.to_path_buf()).display());
        let stored = store.prefs().dictionary(&key).cloned();
        self.build_command_text = stored
            .as_ref()
            .and_then(|d| d.get("build").and_then(|v| v.as_str()).map(String::from))
            .unwrap_or_else(|| store.default_build_command());
        self.custom_command_text = stored
            .and_then(|d| d.get("custom").and_then(|v| v.as_str()).map(String::from))
            .unwrap_or_else(|| store.default_custom_command());
    }
    pub fn persist_commands(&mut self, store: &mut SettingsStore) {
        // A command edit retires pending/live work — a run started under
        // the old command must not publish against the new one.
        self.invalidate_live();
        let Some(root) = self.project_url.clone() else { return };
        let key = format!("commands.{}", standardize(root).display());
        let mut map = serde_json::Map::new();
        map.insert("build".into(), self.build_command_text.clone().into());
        map.insert("custom".into(), self.custom_command_text.clone().into());
        store.prefs_mut().set(&key, serde_json::Value::Object(map));
    }

    /// Re-reads the active document from disk (editor toolbar reload button).
    pub fn reload_active_document_from_disk(&mut self) {
        if let Some(url) = self.active_document_url.clone() {
            self.process_disk_change(&url);
        }
    }

    // ── Agent context (verbatim envelope inputs) ──

    pub fn agent_context(&self) -> crate::agent::AgentContextSnapshot {
        let mut context = crate::agent::AgentContextSnapshot::default();
        context.project_root = self.project_url.clone();
        context.active_path = self
            .document_snapshot
            .as_ref()
            .map(|s| s.path.raw_value().to_string());
        context.active_text = self.document_snapshot.as_ref().map(|s| s.text.to_string());
        context.selection_text = self.selection_bytes().map(|(text, range)| text.byte_slice(range));
        if let Some(root) = &self.project_url {
            context.project_files = Self::relative_paths(&self.project_files, root);
        }
        if let WorkspaceBuildState::Succeeded { pdf, .. } = &self.build_state {
            context.pdf_data = Some(pdf.clone());
            context.pdf_path = self.latest_built_pdf_name.clone();
        }
        context
    }

    /// `syncSelectionAttachment` — mirrors the dragged range into the agent's
    /// attachment chip.
    pub fn sync_selection_attachment(&mut self) {
        let attachment = (|| {
            // The rope reads the selection and its lines without a pass
            // over the whole document per caret move.
            let (text, range) = self.selection_bytes()?;
            let start_line = text.byte_to_line(range.start) + 1;
            let end_line = text.byte_to_line(range.end) + 1;
            let selected = text.byte_slice(range);
            let path = self
                .document_snapshot
                .as_ref()
                .map(|s| s.path.raw_value().to_string())
                .or_else(|| {
                    self.active_document_url.as_ref().and_then(|u| {
                        u.file_name().map(|n| n.to_string_lossy().into_owned())
                    })
                })
                .unwrap_or_else(|| "document".into());
            Some((path, start_line, end_line, selected))
        })();
        if let Some(cb) = &mut self.on_selection_attachment {
            cb(attachment);
        }
    }

    /// `sendSelectionToAssistant` payload — fenced selection block or None.
    pub fn selection_for_assistant(&self) -> Option<String> {
        let (text, range) = self.selection_bytes()?;
        Some(format!("```\n{}\n```\n", text.byte_slice(range)))
    }

    /// The non-empty editor selection as a byte range of the published
    /// text. The selection may predate that text, so a range that splits a
    /// surrogate pair or runs past the end is no selection.
    fn selection_bytes(&self) -> Option<(&DocumentText, std::ops::Range<usize>)> {
        let text = &self.document_snapshot.as_ref()?.text;
        let (loc, len) = self.editor_selection;
        if len == 0 {
            return None;
        }
        Some((text, text.utf16_to_byte_range(loc, len)?))
    }

    // ── Word count / footer ──
    pub fn word_count(&self) -> usize {
        if self.document_snapshot.is_some() { self.cached_word_count } else { 0 }
    }
    pub fn active_document_relative_path(&self) -> Option<String> {
        let url = self.active_document_url.as_ref()?;
        let root = self.project_url.as_ref()?;
        // The footer asks on every keystroke and caret move; a document
        // opened under the root names its path without a disk lookup.
        let lexical = url.strip_prefix(root).ok().and_then(|relative| {
            let parts = relative
                .components()
                .map(|c| match c {
                    std::path::Component::Normal(part) => part.to_str(),
                    _ => None,
                })
                .collect::<Option<Vec<_>>>()?;
            NormalizedRelativePath::new(&parts.join("/")).ok()
        });
        lexical
            .or_else(|| Self::relative_path(url, root).ok())
            .map(|p| p.raw_value().to_string())
    }

    /// `revealAssistant` / `toggleAssistant`.
    pub fn reveal_assistant(&mut self) {
        self.bottom_panel_visible = true;
        self.console_section = ConsoleSection::Assistant;
    }
    pub fn toggle_assistant(&mut self) {
        if self.bottom_panel_visible && self.console_section == ConsoleSection::Assistant {
            self.bottom_panel_visible = false;
        } else {
            self.reveal_assistant();
        }
    }

    // ── Static helpers (verbatim port) ──

    /// `discoverTexFiles` — recursive enumeration of sources (.tex/.bib/.md)
    /// and figure files, hidden files skipped except config files,
    /// path-sorted. The resolver-chosen root is scanned so nested source
    /// trees appear alongside the opened file.
    ///
    /// The walk is bounded. A Downloads folder, a `node_modules` tree, a
    /// bind-mount cycle, or another filesystem must not allocate one path
    /// (and later one sidebar row) per file: this process has no swap, and
    /// that listing takes the machine down with it. Directory symlinks are
    /// not descended — a link to an ancestor would otherwise loop forever —
    /// while a symlinked file still resolves and is deduped.
    pub fn discover_tex_files(
        root: &Path,
        selected: &Path,
        is_directory: bool,
    ) -> Result<ProjectFileScan, WorkspaceOpenError> {
        let root = standardize(root.to_path_buf());
        let root_meta = std::fs::symlink_metadata(&root)
            .map_err(|_| WorkspaceOpenError::UnreadableProject)?;
        let root_id = directory_identity(&root, &root_meta)
            .ok_or(WorkspaceOpenError::UnreadableProject)?;
        let mut files = Vec::new();
        let mut discovered_dirs = Vec::new();
        let mut seen_files = HashSet::new();
        let mut seen_dirs = HashSet::new();
        seen_dirs.insert(root_id);
        let mut queue = VecDeque::new();
        queue.push_back(root.clone());
        let mut directories = 0usize;
        let mut entries = 0usize;
        let mut sources = 0usize;
        let mut figures = 0usize;
        let mut limited = false;
        let mut hit_entry_cap = false;

        while let Some(dir) = queue.pop_front() {
            if directories >= MAX_SCAN_DIRECTORIES {
                limited = true;
                break;
            }
            directories += 1;
            let read = match std::fs::read_dir(&dir) {
                Ok(read) => read,
                Err(_) if dir == root && root_meta.is_dir() => {
                    return Err(WorkspaceOpenError::AccessDenied(root.display().to_string()));
                }
                Err(_) if dir == root => return Err(WorkspaceOpenError::UnreadableProject),
                Err(_) => continue,
            };
            for entry in read.flatten() {
                entries += 1;
                if entries > MAX_SCAN_ENTRIES {
                    limited = true;
                    hit_entry_cap = true;
                    break;
                }
                let name = entry.file_name();
                let hidden = name.as_encoded_bytes().first() == Some(&b'.');
                if hidden && !is_project_config_name(&name) {
                    continue;
                }
                let Ok(kind) = entry.file_type() else { continue };
                let path = entry.path();
                // `file_type` does not follow links. A directory link is not
                // descended (an ancestor link loops). A file link resolves.
                if kind.is_symlink() {
                    if let Ok(meta) = std::fs::metadata(&path) {
                        if meta.is_file() {
                            consider_project_file(
                                path,
                                &root,
                                &mut files,
                                &mut seen_files,
                                &mut sources,
                                &mut figures,
                                &mut limited,
                            );
                        }
                    }
                    continue;
                }
                if kind.is_dir() {
                    // `d_type` can be missing. Never follow a link that a
                    // stat then reported as a directory.
                    if hidden || path.is_symlink() || pruned_directory(&name) {
                        continue;
                    }
                    let Ok(meta) = std::fs::symlink_metadata(&path) else { continue };
                    if !meta.is_dir() {
                        continue;
                    }
                    let Some(id) = directory_identity(&path, &meta) else { continue };
                    // A mount point is a different filesystem. Crossing it
                    // walks the rest of the machine from this folder.
                    if id.0 != root_id.0 {
                        continue;
                    }
                    // The same directory reached again is a bind-mount cycle,
                    // which a symlink check cannot see.
                    if !seen_dirs.insert(id) {
                        continue;
                    }
                    let std_dir = standardize(path.clone());
                    if Self::relative_path(&std_dir, &root).is_ok() {
                        discovered_dirs.push(std_dir);
                    }
                    queue.push_back(path);
                    continue;
                }
                if kind.is_file() {
                    consider_project_file(
                        path,
                        &root,
                        &mut files,
                        &mut seen_files,
                        &mut sources,
                        &mut figures,
                        &mut limited,
                    );
                }
            }
            if hit_entry_cap {
                break;
            }
        }
        if !is_directory {
            let sel = standardize(selected.to_path_buf());
            if !files.contains(&sel) {
                files.push(sel);
            }
        }
        sort_files(&mut files);
        sort_files(&mut discovered_dirs);
        Ok(ProjectFileScan {
            files,
            directories: discovered_dirs,
            limited,
        })
    }

    pub fn relative_path(
        url: &Path,
        root: &Path,
    ) -> Result<NormalizedRelativePath, WorkspaceOpenError> {
        // Component-wise comparison — a string prefix check cannot work on
        // Windows, where `canonicalize` produces `\`-separated `\\?\C:\…`
        // verbatim paths while the prefix was appended with '/'.
        Self::relative_to_standard_root(&standardize(url.to_path_buf()), &standardize(root.to_path_buf()))
    }

    /// `relative_path` of many files against one root, for the lists that are
    /// filled while the user types. The root is standardized once. A listed
    /// file is already standardized by the scan, so it is only resolved again
    /// when it does not start with that root.
    pub fn relative_paths<'a>(files: impl IntoIterator<Item = &'a PathBuf>, root: &Path) -> Vec<String> {
        let root = standardize(root.to_path_buf());
        files
            .into_iter()
            .filter_map(|file| {
                Self::relative_to_standard_root(file, &root)
                    .or_else(|_| Self::relative_to_standard_root(&standardize(file.clone()), &root))
                    .ok()
            })
            .map(|path| path.raw_value().to_string())
            .collect()
    }

    fn relative_to_standard_root(
        file: &Path,
        root: &Path,
    ) -> Result<NormalizedRelativePath, WorkspaceOpenError> {
        let relative = file
            .strip_prefix(root)
            .map_err(|_| WorkspaceOpenError::OutsideProject)?;
        // `NormalizedRelativePath` is a POSIX path and rejects '\', so the
        // components rejoin with '/' regardless of the platform separator.
        // A lossy spelling would give `x<ff>.tex` the key of a real
        // `x\u{FFFD}.tex`, and its save would land on that file.
        let raw = relative
            .components()
            .map(|c| {
                c.as_os_str()
                    .to_str()
                    .ok_or(WorkspaceOpenError::UnsupportedFileName)
            })
            .collect::<Result<Vec<_>, _>>()?
            .join("/");
        NormalizedRelativePath::new(&raw).map_err(|_| WorkspaceOpenError::OutsideProject)
    }

    /// A FIFO or device in a source's place fails at once instead of
    /// blocking the main thread (LX-17).
    pub fn read_exact_utf8(url: &Path) -> Result<String, WorkspaceOpenError> {
        let data = document_session_core::read_regular_file(url, MAX_TEXT_BYTES)
            .map_err(|_| WorkspaceOpenError::UnreadableProject)?;
        decode_text(data)
    }

    fn project_file(url: &Path, root: &Path) -> Result<ProjectFile, WorkspaceOpenError> {
        let relative = Self::relative_path(url, root)?;
        Ok(ProjectFile {
            document_id: StableDocumentID::new(Self::document_id_for(relative.raw_value()))
                .map_err(|_| WorkspaceOpenError::UnreadableProject)?,
            path: relative,
        })
    }

    /// FNV-1a document ID, identical to the Swift implementation.
    pub fn document_id_for(path: &str) -> String {
        let mut hash: u64 = 14_695_981_039_346_656_037;
        for byte in path.as_bytes() {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(1_099_511_628_211);
        }
        format!("document-{hash:x}")
    }

    fn set_snapshot(&mut self, snapshot: DocumentSnapshot) {
        self.document_snapshot = Some(snapshot);
        self.refresh_structure();
        self.emit_snapshot();
        if let Some(cb) = &mut self.on_autosave_schedule {
            cb();
        }
    }
    fn emit_snapshot(&mut self) {
        if let Some(cb) = &mut self.on_snapshot_changed {
            if let Some(s) = &self.document_snapshot {
                cb(s);
            }
        }
    }
}

// ─── Free helpers ────────────────────────────────────────────────────────────

/// 1-based `(line, char_column)` where `jump_to` places the caret for `pos`
/// inside `text` (matching `line_col_to_utf16`), clamping both lines past EOF
/// and columns past a shortened line's length.
fn clamped_issue_position(text: &str, pos: (i64, i64)) -> (i64, i64) {
    if pos.0 <= 0 {
        return pos;
    }
    let mut lines = 0i64;
    let mut last = None;
    for (start, content_end, end) in tex_domain::line_end::lines_with_breaks(text) {
        lines += 1;
        if lines == pos.0 {
            let len = text[start..content_end].chars().count() as i64;
            return (lines, pos.1.clamp(0, len));
        }
        last = Some((start, content_end, end));
    }
    match last {
        None => (1, 0),
        Some((_, content_end, end)) if end > content_end => (lines + 1, 0),
        Some((start, content_end, _)) => (lines, text[start..content_end].chars().count() as i64),
    }
}

fn file_len(path: &Path) -> Option<u64> {
    std::fs::metadata(path).ok().map(|meta| meta.len())
}

/// `None` when the file is missing, unreadable, not text by `decode_text`,
/// or larger than `MAX_TEXT_BYTES`. Callers that lex a whole project must
/// not allocate a multi-gigabyte `.tex` or `.bib`.
fn read_text_capped(path: &Path) -> Option<String> {
    decode_text(read_bytes_capped(path, MAX_TEXT_BYTES)?).ok()
}

/// The text a source holds: UTF-8 without a NUL. The editor cannot show a
/// NUL, so such a file (UTF-16 saved without a BOM is full of them) would
/// open blank and its first save would replace it.
fn decode_text(data: Vec<u8>) -> Result<String, WorkspaceOpenError> {
    if data.contains(&0) {
        return Err(WorkspaceOpenError::UnsupportedText);
    }
    String::from_utf8(data).map_err(|_| WorkspaceOpenError::InvalidUtf8)
}

/// The text of a source for a scan for commands: one that is not UTF-8 comes
/// with each byte as a character.
pub(crate) fn source_text(bytes: Vec<u8>) -> String {
    String::from_utf8(bytes).unwrap_or_else(|error| error.as_bytes().iter().map(|&byte| byte as char).collect())
}

/// Whether the file on disk holds something `decode_text` refuses.
pub(crate) fn is_not_utf8(path: &Path) -> bool {
    read_bytes_capped(path, MAX_TEXT_BYTES).is_some_and(|data| decode_text(data).is_err())
}

fn read_bytes_capped(path: &Path, limit: u64) -> Option<Vec<u8>> {
    document_session_core::read_regular_file(path, limit).ok()
}

fn pruned_directory(name: &std::ffi::OsStr) -> bool {
    name.eq_ignore_ascii_case("node_modules")
        || name.eq_ignore_ascii_case("__pycache__")
        || name.eq_ignore_ascii_case("venv")
        || name.eq_ignore_ascii_case(".venv")
}

/// Extensionless or dot-named build and editor config files. The tree lists
/// them and the editor opens them; other dot entries stay hidden. macOS keeps
/// the same list in `WorkspaceModel.projectConfigFileNames`.
const PROJECT_CONFIG_FILE_NAMES: &[&str] =
    &[".latexmkrc", "latexmkrc", ".gitignore", ".chktexrc", ".bibtoolrsc"];

fn is_project_config_name(name: &std::ffi::OsStr) -> bool {
    PROJECT_CONFIG_FILE_NAMES.iter().any(|n| name == *n)
}

/// `Some(true)` for a source, `Some(false)` for a figure or other file that
/// opens externally, `None` for files the project tree leaves out. Mirrors
/// macOS `projectFileExtensions` and `isSourceFile`.
fn classify_project_file(path: &Path) -> Option<bool> {
    if path.file_name().is_some_and(is_project_config_name) {
        return Some(true);
    }
    let ext = path.extension()?;
    const EXTS: &[(&str, bool)] = &[
        ("tex", true),
        ("bib", true),
        ("md", true),
        ("markdown", true),
        ("sty", true),
        ("cls", true),
        ("bst", true),
        ("tikz", true),
        ("txt", true),
        ("csv", false),
        ("png", false),
        ("jpg", false),
        ("jpeg", false),
        ("pdf", false),
        ("eps", false),
        ("svg", false),
        ("gif", false),
        ("tif", false),
        ("tiff", false),
        ("bmp", false),
        ("webp", false),
    ];
    EXTS.iter()
        .find(|(name, _)| ext.eq_ignore_ascii_case(name))
        .map(|(_, source)| *source)
}

fn consider_project_file(
    path: PathBuf,
    root: &Path,
    files: &mut Vec<PathBuf>,
    seen: &mut HashSet<PathBuf>,
    sources: &mut usize,
    figures: &mut usize,
    limited: &mut bool,
) {
    let Some(source) = classify_project_file(&path) else { return };
    if source {
        if *sources >= MAX_LISTED_SOURCES {
            *limited = true;
            return;
        }
    } else if *figures >= MAX_LISTED_FIGURES {
        *limited = true;
        return;
    }
    // A symlinked source resolves to its target. Targets outside the
    // project cannot satisfy the relative-path check. Canonical paths
    // already listed are deduped.
    let resolved = standardize(path);
    if WorkspaceModel::relative_path(&resolved, root).is_ok() && seen.insert(resolved.clone()) {
        if source {
            *sources += 1;
        } else {
            *figures += 1;
        }
        files.push(resolved);
    }
}

/// Volume id and file index for one directory.
///
/// Unix reads `st_dev` and `st_ino` from the metadata already in hand.
/// Windows cannot: `MetadataExt::volume_serial_number` and `file_index`
/// are still unstable (`windows_by_handle`, rust-lang/rust#63010). The
/// stable query is `GetFileInformationByHandle` on a directory handle.
fn directory_identity(path: &Path, meta: &std::fs::Metadata) -> Option<(u64, u64)> {
    #[cfg(unix)]
    {
        let _ = path;
        use std::os::unix::fs::MetadataExt;
        Some((meta.dev(), meta.ino()))
    }
    #[cfg(windows)]
    {
        let _ = meta;
        windows_directory_identity(path)
    }
}

// Required to open a directory. Without it `CreateFile` rejects the path.
#[cfg(windows)]
const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;

#[cfg(windows)]
fn windows_directory_identity(path: &Path) -> Option<(u64, u64)> {
    windows_handle_identity(path, FILE_FLAG_BACKUP_SEMANTICS)
}

/// Volume serial and file index of the entry at `path` itself, a link or
/// junction included (never its target), so two names are one entry only
/// when the file system says so: a case-sensitive folder can hold both
/// `a.tex` and `A.tex`.
#[cfg(windows)]
#[allow(dead_code)]
pub(crate) fn windows_entry_identity(path: &Path) -> Option<(u64, u64)> {
    build_core::file_identity(path)
        .ok()
        .flatten()
        .map(|(id, _)| (id.device, id.inode))
}

#[cfg(windows)]
fn windows_handle_identity(path: &Path, flags: u32) -> Option<(u64, u64)> {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;

    const FILE_SHARE_READ: u32 = 0x0000_0001;
    const FILE_SHARE_WRITE: u32 = 0x0000_0002;
    const FILE_SHARE_DELETE: u32 = 0x0000_0004;

    #[repr(C)]
    struct Filetime {
        low: u32,
        high: u32,
    }
    #[repr(C)]
    struct ByHandleFileInformation {
        file_attributes: u32,
        creation_time: Filetime,
        last_access_time: Filetime,
        last_write_time: Filetime,
        volume_serial_number: u32,
        file_size_high: u32,
        file_size_low: u32,
        number_of_links: u32,
        file_index_high: u32,
        file_index_low: u32,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GetFileInformationByHandle(
            file: *mut std::ffi::c_void,
            info: *mut ByHandleFileInformation,
        ) -> i32;
    }

    let file = std::fs::OpenOptions::new()
        .access_mode(0)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(flags)
        .open(path)
        .ok()?;
    let mut info = std::mem::MaybeUninit::<ByHandleFileInformation>::uninit();
    let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle(), info.as_mut_ptr()) };
    if ok == 0 {
        return None;
    }
    let info = unsafe { info.assume_init() };
    let index = (u64::from(info.file_index_high) << 32) | u64::from(info.file_index_low);
    Some((u64::from(info.volume_serial_number), index))
}

/// What TeX's own search says about a declared .bib the project lacks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TexLibrary {
    /// TeX finds no file of that name: the import may create it beside main.
    Missing,
    /// The user's own file elsewhere (BIBINPUTS, TEXMFHOME), symlinks resolved.
    Own(PathBuf),
    /// A file outside the user's trees (the TeX distribution), which is not
    /// the user's to write and which a file of that name beside main would hide.
    Shipped,
}

/// `standardizedFileURL` + `resolvingSymlinksInPath`: canonicalize when the
/// path exists, otherwise strip `.`/`..` lexically. Always folds Windows
/// `\\?\` / `\\?\UNC\` verbatim prefixes via `workspace_ops::strip_verbatim_prefix`
/// so canonical and lexical paths compare equal on network shares too.
pub fn standardize(path: PathBuf) -> PathBuf {
    if let Ok(c) = path.canonicalize() {
        return deverbatim(c);
    }
    let clean = deverbatim(path);
    let mut out = PathBuf::new();
    for component in clean.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                // A `..` that cannot resolve lexically is dropped for
                // absolute paths (`/../x` → `/x`) but must be kept for
                // relative ones (`../a` stays `../a`) — like
                // stringByStandardizingPath.
                if !out.pop() && !clean.is_absolute() {
                    out.push("..");
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Strips Windows `\\?\C:\…` and `\\?\UNC\server\share\…` verbatim prefixes
/// using the same helper as `workspace_ops`, so canonical paths compare equal
/// to lexical paths on both local drives and network shares.
fn deverbatim(path: PathBuf) -> PathBuf {
    crate::workspace_ops::strip_verbatim_prefix(&path)
}

/// The Linux answer to macOS `/Library/TeX/texbin`: upstream TeX Live
/// installs under `/usr/local/texlive/<year>/bin/<arch>-linux` (the apt
/// package lands in `/usr/bin` directly). Newest year first.
pub fn texlive_bin_dirs() -> Vec<PathBuf> {
    build_core::texlive_bin_dirs()
}

/// `localizedStandardCompare` approximation — natural sort (numeric runs
/// compare by value, case-insensitive otherwise).
fn sort_files(files: &mut Vec<PathBuf>) {
    files.sort_by(|a, b| natcmp(&a.to_string_lossy(), &b.to_string_lossy()));
}
fn natcmp(a: &str, b: &str) -> std::cmp::Ordering {
    let mut ai = a.chars().peekable();
    let mut bi = b.chars().peekable();
    loop {
        match (ai.peek().copied(), bi.peek().copied()) {
            (None, None) => return std::cmp::Ordering::Equal,
            (None, Some(_)) => return std::cmp::Ordering::Less,
            (Some(_), None) => return std::cmp::Ordering::Greater,
            (Some(ca), Some(cb)) => {
                if ca.is_ascii_digit() && cb.is_ascii_digit() {
                    let na: u64 = take_number(&mut ai);
                    let nb: u64 = take_number(&mut bi);
                    let ord = na.cmp(&nb);
                    if ord != std::cmp::Ordering::Equal {
                        return ord;
                    }
                } else {
                    let ord = ca.to_lowercase().cmp(cb.to_lowercase());
                    if ord != std::cmp::Ordering::Equal {
                        return ord;
                    }
                    ai.next();
                    bi.next();
                }
            }
        }
    }
}
fn take_number(it: &mut std::iter::Peekable<std::str::Chars>) -> u64 {
    let mut n = 0u64;
    while let Some(c) = it.peek().copied() {
        if !c.is_ascii_digit() {
            break;
        }
        n = n.saturating_mul(10).saturating_add(c as u64 - '0' as u64);
        it.next();
    }
    n
}

pub fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

/// Maps a UTF-16 (offset,length) range to byte offsets in `text`. An offset
/// past the end or inside a surrogate pair maps to the end of `text`.
pub fn utf16_range_to_bytes(text: &str, offset16: usize, len16: usize) -> (usize, usize) {
    let byte = |offset| utf16_to_byte(text, offset).unwrap_or(text.len());
    (byte(offset16), byte(offset16 + len16))
}

/// `NSString.lineRange(for:)`: the UTF-16 (start,length) covering the lines
/// intersecting [loc, loc+len), including the trailing line terminator.
fn line_range_utf16(text: &str, loc: usize, len: usize) -> (usize, usize) {
    let (b0, b1) = utf16_range_to_bytes(text, loc, len);
    // NSString's line terminators include a lone CR, as TeX's do.
    let line_start_byte = tex_domain::line_end::line_at(text, b0).1;
    // The last byte of the range (or the caret position). It may sit inside a
    // character, so the newline search is bytewise.
    let probe = if b1 > b0 { b1 - 1 } else { b0 };
    let line_end_byte = (probe..text.len())
        .find(|&i| tex_domain::line_end::ends_line(text.as_bytes(), i))
        .map_or(text.len(), |i| i + 1);
    // Convert byte range back to UTF-16 units.
    let start16 = utf16_len(&text[..line_start_byte]);
    let len16 = utf16_len(&text[line_start_byte..line_end_byte]);
    (start16, len16)
}

#[cfg(unix)]
pub(crate) fn uuid_v4() -> String {
    let mut bytes = [0u8; 16];
    // getrandom(2) needs no fd and works without /dev; /dev/urandom is the
    // second source; the last resort spreads time/pid/address entropy so the
    // bytes are not all shifts of a single nanosecond value.
    let filled = unsafe {
        libc::getrandom(bytes.as_mut_ptr().cast(), bytes.len(), 0) as usize == bytes.len()
    } || std::fs::File::open("/dev/urandom")
        .and_then(|mut f| {
            use std::io::Read;
            f.read_exact(&mut bytes)
        })
        .is_ok();
    if !filled {
        fill_bytes_fallback(&mut bytes);
    }
    finish_uuid_v4(bytes)
}

/// Windows counterpart — no `getrandom`/`/dev/urandom`. `RandomState` keys
/// are seeded from OS entropy per process (they back `HashMap` DoS
/// resistance), so hashing a fresh `RandomState` plus time/pid spreads real
/// entropy across the bytes.
#[cfg(windows)]
pub(crate) fn uuid_v4() -> String {
    let mut bytes = [0u8; 16];
    use std::hash::{BuildHasher, Hasher};
    let build = std::collections::hash_map::RandomState::new();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0) as u64;
    for (i, chunk) in bytes.chunks_mut(8).enumerate() {
        let mut hasher = build.build_hasher();
        hasher.write_u64(nanos);
        hasher.write_u64(i as u64);
        hasher.write_u32(std::process::id());
        chunk.copy_from_slice(&hasher.finish().to_le_bytes());
    }
    finish_uuid_v4(bytes)
}

#[cfg(unix)]
fn fill_bytes_fallback(bytes: &mut [u8; 16]) {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0) as u64;
    let mut state = nanos
        ^ (std::process::id() as u64) << 32
        ^ (&*bytes as *const _ as usize) as u64;
    for b in bytes.iter_mut() {
        // xorshift64* — decorrelates the mixed sources across bytes.
        state ^= state >> 12;
        state ^= state << 25;
        state ^= state >> 27;
        *b = (state.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 56) as u8;
    }
}

#[cfg(test)]
mod open_bounds {
    use super::*;

    fn scratch(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "pitex-bounds-{tag}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn relative_paths_match_relative_path_for_every_listed_file() {
        let dir = scratch("relative-paths");
        let root = dir.join("paper");
        std::fs::create_dir_all(root.join("chapters")).unwrap();
        std::fs::create_dir_all(dir.join("elsewhere")).unwrap();
        for file in ["paper/main.tex", "paper/chapters/one.tex", "elsewhere/x.tex"] {
            std::fs::write(dir.join(file), "").unwrap();
        }
        let files = [
            standardize(root.join("main.tex")),
            standardize(root.join("chapters/one.tex")),
            // An unresolved spelling still lands inside the project.
            root.join("chapters/../main.tex"),
            standardize(dir.join("elsewhere/x.tex")),
        ];
        let expected: Vec<String> = files
            .iter()
            .filter_map(|f| WorkspaceModel::relative_path(f, &root).ok())
            .map(|p| p.raw_value().to_string())
            .collect();
        assert_eq!(expected, ["main.tex", "chapters/one.tex", "main.tex"]);
        assert_eq!(WorkspaceModel::relative_paths(&files, &root), expected);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn rss_bytes() -> u64 {
        let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
        for line in status.lines() {
            if let Some(rest) = line.strip_prefix("VmRSS:") {
                let kb: u64 = rest.split_whitespace().next().unwrap_or("0").parse().unwrap_or(0);
                return kb * 1024;
            }
        }
        0
    }

    #[test]
    fn oversized_source_is_not_read_into_memory() {
        let dir = scratch("text");
        let big = dir.join("huge.tex");
        let file = std::fs::File::create(&big).unwrap();
        file.set_len(40 * 1024 * 1024).unwrap();
        let before = rss_bytes();
        let err = WorkspaceModel::read_exact_utf8(&big).unwrap_err();
        assert!(matches!(err, WorkspaceOpenError::UnreadableProject));
        let cache = WorkspaceModel::scan_project_labels(&[big.clone()]);
        assert!(cache.get(&big).unwrap().1.is_empty());
        let after = rss_bytes();
        assert!(
            after < before.saturating_add(16 * 1024 * 1024),
            "reading a sparse 40 MiB source moved RSS from {before} to {after}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn oversized_preview_pdf_is_not_read() {
        let dir = scratch("pdf");
        let tex = dir.join("main.tex");
        std::fs::write(&tex, "\\documentclass{article}").unwrap();
        let pdf = dir.join("main.pdf");
        let mut file = std::fs::File::create(&pdf).unwrap();
        use std::io::Write;
        file.write_all(b"%PDF-1.4").unwrap();
        file.set_len(60 * 1024 * 1024).unwrap();
        let before = rss_bytes();
        assert!(WorkspaceModel::built_pdf_bytes(&dir, &tex).is_none());
        let after = rss_bytes();
        assert!(
            after < before.saturating_add(16 * 1024 * 1024),
            "reading a sparse 60 MiB PDF moved RSS from {before} to {after}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn folder_walk_caps_are_declared_once() {
        let limits = FOLDER_SCAN_LIMITS_SWIFT;
        for name in [
            "maxScanEntries",
            "maxScanDirectories",
            "maxListedSources",
            "maxListedFigures",
        ] {
            let needle = format!("static let {name} = ");
            assert_eq!(limits.matches(&needle).count(), 1, "{name}");
        }
        assert_eq!(MAX_SCAN_ENTRIES, 50_000);
        assert_eq!(MAX_SCAN_DIRECTORIES, 2_000);
        assert_eq!(MAX_LISTED_SOURCES, 2_000);
        assert_eq!(MAX_LISTED_FIGURES, 2_000);
    }

    #[test]
    fn a_truncated_folder_with_no_source_is_too_large_to_open() {
        let mut resolver = TeXProjectResolver::new();
        let empty = ProjectFileScan { files: Vec::new(), directories: Vec::new(), limited: false };
        let err = WorkspaceModel::initial_opened_document(true, &empty, Path::new("."), &mut resolver)
            .unwrap_err();
        assert!(matches!(err, WorkspaceOpenError::NoTexSources));
        let limited = ProjectFileScan { files: Vec::new(), directories: Vec::new(), limited: true };
        let err = WorkspaceModel::initial_opened_document(true, &limited, Path::new("."), &mut resolver)
            .unwrap_err();
        assert!(matches!(err, WorkspaceOpenError::FolderTooLarge));
    }

    #[test]
    fn the_tree_lists_package_and_config_files_and_the_editor_opens_them() {
        let root = scratch("config-files");
        for rel in [
            "main.tex", "style.sty", "paper.cls", "refs.bst", "fig.tikz", "notes.txt", "data.csv",
            ".latexmkrc", "latexmkrc", ".gitignore", "sub/.chktexrc", ".DS_Store", ".secret.tex",
            ".git/config", ".git/HEAD.tex", ".pitex-live/main.tex", "main.aux",
        ] {
            let path = root.join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, "x").unwrap();
        }
        let scan = WorkspaceModel::discover_tex_files(&root, &root, true).unwrap();
        let mut listed: Vec<String> = scan
            .files
            .iter()
            .map(|f| f.strip_prefix(standardize(root.clone())).unwrap().display().to_string())
            .collect();
        listed.sort();
        assert_eq!(
            listed,
            [
                ".gitignore", ".latexmkrc", "data.csv", "fig.tikz", "latexmkrc", "main.tex",
                "notes.txt", "paper.cls", "refs.bst", "style.sty", "sub/.chktexrc",
            ]
        );
        for rel in ["style.sty", "paper.cls", "refs.bst", "fig.tikz", "notes.txt", ".latexmkrc", "sub/.chktexrc"] {
            assert!(WorkspaceModel::is_source_file(&root.join(rel)), "{rel} opens in the editor");
        }
        assert!(!WorkspaceModel::is_source_file(&root.join("data.csv")));
        assert!(!WorkspaceModel::is_source_file(&root.join("fig.pdf")));

        let only_config = ProjectFileScan {
            files: vec![root.join(".gitignore"), root.join("latexmkrc")],
            directories: Vec::new(),
            limited: false,
        };
        let err = WorkspaceModel::initial_opened_document(
            true,
            &only_config,
            &root,
            &mut TeXProjectResolver::new(),
        )
        .unwrap_err();
        assert!(matches!(err, WorkspaceOpenError::NoTexSources));
        let _ = std::fs::remove_dir_all(&root);
    }
}

/// The Build Log's filter field: the lines of `log` holding `query`,
/// ignoring case, or the whole log for an empty query. Port of
/// `BuildLogParser.lines(of:matching:)`.
pub fn filter_build_log(log: &str, query: &str) -> String {
    if query.is_empty() {
        return log.to_string();
    }
    let query = query.to_lowercase();
    // ASCII queries match without lowercasing each line: this runs per build-log tick.
    let ascii = query.is_ascii();
    let matches = |line: &&str| {
        if ascii {
            line.as_bytes().windows(query.len()).any(|w| w.eq_ignore_ascii_case(query.as_bytes()))
        } else {
            line.to_lowercase().contains(&query)
        }
    };
    log.split('\n').filter(matches).collect::<Vec<_>>().join("\n")
}

const MAX_BUILD_LOG_BYTES: usize = 4 * 1024 * 1024;

fn append_build_log(log: &mut String, text: &str) {
    append_build_log_capped(log, text, MAX_BUILD_LOG_BYTES);
}

fn append_build_log_capped(log: &mut String, text: &str, limit: usize) {
    let mark = "\n[build log truncated]\n";
    // A char-boundary cut can stop a few bytes short of the cap: the mark ends it.
    if log.len() >= limit || log.ends_with(mark) {
        return;
    }
    let room = limit - log.len();
    if text.len() <= room {
        log.push_str(text);
        return;
    }
    let keep = room.saturating_sub(mark.len());
    let mut end = keep.min(text.len());
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    log.push_str(&text[..end]);
    log.push_str(mark);
}

/// Generated by glossaries, acronyms and nomencl: `stem.ext` outputs the
/// build itself does not declare. macOS keeps the same list in
/// `BuildOutputCleaner.auxiliaryExtensions`.
const CLEAN_AUXILIARY_EXTENSIONS: [&str; 9] = ["glo", "gls", "glg", "glsdefs", "acn", "acr", "alg", "nlo", "nls"];

/// latexmk records both the rule that produced the BBL and checksums of
/// the files it read. A later TeX pass can record a hand edit as an input,
/// so also require that the producer's log is at least as recent as the BBL.
fn generated_bibliography(project_root: &Path, bbl: &Path) -> bool {
    use gtk4::glib::{compute_checksum_for_data, ChecksumType};
    let modified = |path: &Path| std::fs::metadata(path).and_then(|m| m.modified()).ok();
    let Some(written) = modified(bbl) else { return false };
    if modified(&bbl.with_extension("blg")) < Some(written) {
        return false;
    }
    let Some(folder) = bbl.parent() else { return false };
    let Some(name) = bbl.file_name().and_then(|n| n.to_str()) else { return false };
    let Some(db) = read_bytes_capped(&bbl.with_extension("fdb_latexmk"), MAX_TEXT_BYTES)
        .and_then(|bytes| String::from_utf8(bytes).ok()) else { return false };
    let root_canon = std::fs::canonicalize(project_root).map(standardize).ok();
    let matches = |file: &Path, record: &str| {
        let Some(digest) = record.split_whitespace().nth(2) else { return false };
        read_bytes_capped(file, MAX_TEXT_BYTES)
            .and_then(|bytes| compute_checksum_for_data(ChecksumType::Md5, &bytes))
            .is_some_and(|sum| sum.as_str() == digest)
    };
    let has_project_bib = |raw: &str| -> bool {
        let path = Path::new(raw);
        let candidate = if path.is_absolute() {
            path.to_path_buf()
        } else {
            folder.join(path)
        };
        let Ok(canon) = std::fs::canonicalize(&candidate).map(standardize) else {
            return false;
        };
        canon.is_file() && root_canon.as_ref().is_some_and(|root| canon.starts_with(root))
    };
    for tool in ["bibtex", "biber"] {
        let rule = format!("{tool} {}", name.strip_suffix(".bbl").unwrap_or(name));
        let mut producing = false;
        let mut database = false;
        let mut output = false;
        for line in db.lines() {
            if line.starts_with('[') {
                producing = line.starts_with(&format!("[\"{rule}\"] "))
                    && line.contains(&format!(" \"{name}\" ")) && line.ends_with(" 0");
                continue;
            }
            let Some((path, record)) = line.strip_prefix("  \"").and_then(|line| line.split_once("\" ")) else { continue };
            if producing
                && Path::new(path)
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("bib"))
            {
                if !has_project_bib(path) {
                    return false;
                }
                database = true;
            }
            if path == name && record.ends_with(&format!(" \"{rule}\"")) {
                output = matches(bbl, record);
            }
        }
        if database && output {
            return true;
        }
    }
    false
}

/// Keeps in `expected` what this Save wrote or uploaded, to compare with the
/// device. A push that ends without a conflict still leaves out a name
/// Windows cannot tell from another one on the device. That edit is not
/// saved: a build would compile the old text and closing would drop it
/// (R16W-03).
fn retain_uploads_to_verify(
    expected: &mut HashMap<String, String>,
    report: &remote_core::SyncReport,
    written: &HashSet<String>,
) -> Result<(), String> {
    if !report.failed.is_empty() {
        return Err(format!(
            "{} was not uploaded: the device has another file whose name differs only in letter case.",
            report.failed.join(", ")
        ));
    }
    expected.retain(|path, _| written.contains(path) || report.uploaded.contains(path));
    Ok(())
}

/// Whether the index tool that logs to `<stem>.<log>` left `<stem>.<ext>` as it
/// is now, so Build → Clean can remove it. One written or corrected by hand
/// has no log, an older one, or one about another file (R15L-02, R16L-01, R17L-02).
fn has_regenerable_index(project_root: &Path, stem: &str, ext: &str, log: &str) -> bool {
    let path = |ext: &str| remote_core::join_relative(project_root, &format!("{stem}.{ext}"));
    build_core::index_tool_wrote(&path(ext), &path(log))
}

/// What Build → Clean removes, relative to the project root: the main
/// document's `stem.ext` outputs, the `.aux` every TeX source of the project
/// writes (`\include{chapters/ch1}` leaves `chapters/ch1.aux`), minted's cache
/// folders beside the main document, and the local `.pitex-live/<stem>/` live
/// build directory. A folder ends in `/`.
fn clean_targets(
    stem: &str,
    sources: &[String],
    can_recreate_bbl: bool,
    can_recreate_ind: bool,
) -> Vec<String> {
    let mut paths: Vec<String> = WorkspaceModel::GENERATED_OUTPUT_EXTENSIONS
        .iter()
        .chain(&CLEAN_AUXILIARY_EXTENSIONS)
        .filter(|&&ext| (ext != "bbl" || can_recreate_bbl) && (ext != "ind" || can_recreate_ind))
        .map(|ext| format!("{stem}.{ext}"))
        .collect();
    for source in sources {
        // `get` keeps a multi-byte name such as `메모.md` from splitting a char.
        let name_start = source.rfind('/').map_or(0, |slash| slash + 1);
        let Some(dot) = source.len().checked_sub(4).filter(|&i| i > name_start) else { continue };
        if source.get(dot..).is_some_and(|ext| ext.eq_ignore_ascii_case(".tex")) {
            paths.push(format!("{}.aux", &source[..dot]));
        }
    }
    let (directory, base) = match stem.rfind('/') {
        Some(slash) => (&stem[..=slash], &stem[slash + 1..]),
        None => ("", stem),
    };
    paths.push(format!("{directory}_minted-{base}/"));
    paths.push(format!("{directory}_minted/"));
    paths.push(format!(".pitex-live/{stem}/"));
    let mut seen = HashSet::new();
    paths.retain(|path| seen.insert(path.clone()));
    paths
}

/// Removes `targets` under `root` and returns the ones it could not remove.
/// A file target must be a regular file and a folder target a real folder: a
/// link or another kind of entry with an output's name is the user's, and so
/// is anything behind a linked folder. Each folder on the way is opened with
/// `O_DIRECTORY | O_NOFOLLOW` and the target removed relative to it, so a
/// folder swapped for a link cannot lead outside the project. A root, or a
/// folder on the way, that is there but cannot be opened fails the targets
/// under it. Port of `BuildOutputCleaner.clean`.
#[cfg(unix)]
fn remove_build_outputs(root: &Path, targets: &[String]) -> Vec<String> {
    use std::ffi::CString;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;

    fn open_dir(parent: Option<&OwnedFd>, name: &CString) -> Result<OwnedFd, i32> {
        let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC;
        // SAFETY: `name` is NUL-terminated and `parent` is an open folder.
        let fd = unsafe {
            match parent {
                Some(parent) => libc::openat(parent.as_raw_fd(), name.as_ptr(), flags | libc::O_NOFOLLOW),
                None => libc::open(name.as_ptr(), flags),
            }
        };
        if fd < 0 {
            return Err(std::io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO));
        }
        // SAFETY: `fd` was just opened and is owned here alone.
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }

    fn mode_of(parent: &OwnedFd, name: &CString) -> Result<libc::mode_t, i32> {
        // SAFETY: plain fstatat into a zeroed stat buffer.
        let mut info: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstatat(parent.as_raw_fd(), name.as_ptr(), &mut info, libc::AT_SYMLINK_NOFOLLOW) } != 0 {
            return Err(std::io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO));
        }
        Ok(info.st_mode & libc::S_IFMT)
    }

    /// Removes the real folder `name` in `parent` and everything in it,
    /// removing a link inside it rather than what it points to.
    fn remove_folder(parent: &OwnedFd, name: &CString) -> bool {
        let Ok(folder) = open_dir(Some(parent), name) else { return false };
        // Read every name first: removing entries while reading can skip some.
        let mut children = Vec::new();
        // SAFETY: fdopendir takes over a duplicate; closedir closes only that.
        let dup = unsafe { libc::dup(folder.as_raw_fd()) };
        let stream = if dup < 0 { std::ptr::null_mut() } else { unsafe { libc::fdopendir(dup) } };
        if stream.is_null() {
            if dup >= 0 {
                unsafe { libc::close(dup) };
            }
            return false;
        }
        loop {
            // SAFETY: `stream` is open; the entry stays valid until the next readdir.
            let entry = unsafe { libc::readdir(stream) };
            if entry.is_null() {
                break;
            }
            let child = unsafe { std::ffi::CStr::from_ptr((*entry).d_name.as_ptr()) }.to_owned();
            if child.as_bytes() != b"." && child.as_bytes() != b".." {
                children.push(child);
            }
        }
        unsafe { libc::closedir(stream) };
        let mut removed = true;
        for child in &children {
            if mode_of(&folder, child) == Ok(libc::S_IFDIR) {
                removed = remove_folder(&folder, child) && removed;
            } else if unsafe { libc::unlinkat(folder.as_raw_fd(), child.as_ptr(), 0) } != 0 {
                removed = false;
            }
        }
        unsafe { libc::unlinkat(parent.as_raw_fd(), name.as_ptr(), libc::AT_REMOVEDIR) == 0 && removed }
    }

    let Ok(root_name) = CString::new(root.as_os_str().as_bytes()) else { return targets.to_vec() };
    match open_dir(None, &root_name) {
        Ok(_) => {}
        Err(libc::ENOENT) => return Vec::new(),
        Err(_) => return targets.to_vec(),
    }
    let mut kept = Vec::new();
    for target in targets {
        let folder_target = target.ends_with('/');
        let mut components: Vec<&str> = target.trim_end_matches('/').split('/').collect();
        let Some(last) = components.pop() else { continue };
        if components.iter().chain([&last]).any(|c| c.is_empty() || *c == "." || *c == "..") {
            continue;
        }
        let Ok(name) = CString::new(last) else { continue };
        let mut parent = match open_dir(None, &root_name) {
            Ok(fd) => fd,
            Err(_) => {
                kept.push(target.clone());
                continue;
            }
        };
        let mut reachable = true;
        for component in components {
            let Ok(component) = CString::new(component) else {
                reachable = false;
                break;
            };
            match open_dir(Some(&parent), &component) {
                Ok(next) => parent = next,
                // Missing, a file, or a link (ELOOP under O_NOFOLLOW): no output of this project there.
                Err(libc::ENOENT | libc::ENOTDIR | libc::ELOOP) => {
                    reachable = false;
                    break;
                }
                // A folder that is there but cannot be opened may still hold the output.
                Err(_) => {
                    kept.push(target.clone());
                    reachable = false;
                    break;
                }
            }
        }
        if !reachable {
            continue;
        }
        let removed = match mode_of(&parent, &name) {
            Err(libc::ENOENT) => continue,
            Err(_) => false,
            Ok(libc::S_IFDIR) if folder_target => remove_folder(&parent, &name),
            Ok(libc::S_IFREG) if !folder_target => unsafe { libc::unlinkat(parent.as_raw_fd(), name.as_ptr(), 0) == 0 },
            Ok(_) => continue,
        };
        if !removed {
            kept.push(target.clone());
        }
    }
    kept
}

#[cfg(any(not(unix), test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReparseDecision {
    Allow,
    SkipSymlink,
    Blocked,
}

/// Classifies a Windows reparse tag for Build → Clean (R15W-03):
/// - Name-surrogate tags (`0x2000_0000`, e.g. symlinks and NTFS junctions) are
///   skipped like Unix symlinks.
/// - Positively identified non-redirecting filter metadata tags (WOF/CompactOS,
///   NTFS Data Deduplication, and Cloud Files / OneDrive placeholders) are
///   allowed.
/// - All other tags (including `IO_REPARSE_TAG_APPEXECLINK` and unknown
///   redirects) are refused and reported in `kept`.
#[cfg(any(not(unix), test))]
fn windows_reparse_tag_decision(tag: u32) -> ReparseDecision {
    const IS_REPARSE_TAG_NAME_SURROGATE: u32 = 0x2000_0000;
    const IO_REPARSE_TAG_DEDUP: u32 = 0x8000_0013;
    const IO_REPARSE_TAG_WOF: u32 = 0x8000_0017;
    if tag & IS_REPARSE_TAG_NAME_SURROGATE != 0 {
        return ReparseDecision::SkipSymlink;
    }
    if tag == IO_REPARSE_TAG_WOF
        || tag == IO_REPARSE_TAG_DEDUP
        || (tag & 0xFFFF_0FFF) == 0x9000_001A
    {
        return ReparseDecision::Allow;
    }
    ReparseDecision::Blocked
}

#[cfg(windows)]
fn windows_reparse_tag(path: &Path) -> Option<u32> {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;

    const FILE_SHARE_READ: u32 = 0x0000_0001;
    const FILE_SHARE_WRITE: u32 = 0x0000_0002;
    const FILE_SHARE_DELETE: u32 = 0x0000_0004;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const FILE_ATTRIBUTE_TAG_INFO: i32 = 9;

    #[repr(C)]
    struct FileAttributeTagInfo {
        file_attributes: u32,
        reparse_tag: u32,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GetFileInformationByHandleEx(
            file: *mut std::ffi::c_void,
            file_information_class: i32,
            file_information: *mut std::ffi::c_void,
            buffer_size: u32,
        ) -> i32;
    }

    let file = std::fs::OpenOptions::new()
        .access_mode(0)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .ok()?;
    let mut info = std::mem::MaybeUninit::<FileAttributeTagInfo>::uninit();
    let ok = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FILE_ATTRIBUTE_TAG_INFO,
            info.as_mut_ptr().cast(),
            std::mem::size_of::<FileAttributeTagInfo>() as u32,
        )
    };
    if ok == 0 {
        return None;
    }
    let info = unsafe { info.assume_init() };
    Some(info.reparse_tag)
}

/// Path-based fallback where the `*at` calls do not exist (Windows, R14W-36).
/// Walks every component from `root`, rejecting `..`, prefixes, symlinks,
/// junctions, and unknown Windows reparse points while permitting positively
/// identified non-redirecting filter metadata tags (R15W-03), and reporting
/// blocked/failed outputs in `kept`.
#[cfg(any(not(unix), test))]
fn remove_build_outputs_path_checked(root: &Path, targets: &[String]) -> Vec<String> {
    fn check_link_or_reparse(path: &Path, meta: &std::fs::Metadata) -> ReparseDecision {
        if meta.file_type().is_symlink() {
            return ReparseDecision::SkipSymlink;
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if meta.file_attributes() & 0x0400 != 0 {
                return match windows_reparse_tag(path) {
                    Some(tag) => windows_reparse_tag_decision(tag),
                    None => ReparseDecision::Blocked,
                };
            }
        }
        let _ = path;
        ReparseDecision::Allow
    }

    let mut kept = Vec::new();
    for target in targets {
        let folder_target = target.ends_with('/');
        let raw = target.strip_suffix('/').unwrap_or(target);
        if raw.is_empty() || raw.contains('\\') || raw.contains('\0') {
            continue;
        }
        let parts: Vec<&str> = raw.split('/').collect();
        if parts.iter().any(|c| {
            c.is_empty()
                || *c == "."
                || *c == ".."
                || matches!(
                    Path::new(c).components().next(),
                    Some(std::path::Component::Prefix(_) | std::path::Component::RootDir)
                )
        }) {
            continue;
        }
        let mut current = root.to_path_buf();
        let last_idx = parts.len() - 1;
        for (idx, part) in parts.iter().enumerate() {
            current.push(part);
            let meta = match std::fs::symlink_metadata(&current) {
                Ok(meta) => meta,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => break,
                Err(_) => {
                    kept.push(target.clone());
                    break;
                }
            };
            match check_link_or_reparse(&current, &meta) {
                ReparseDecision::Allow => {}
                ReparseDecision::SkipSymlink => break,
                ReparseDecision::Blocked => {
                    kept.push(target.clone());
                    break;
                }
            }
            if idx < last_idx {
                if !meta.is_dir() {
                    break;
                }
            } else {
                let removed = if folder_target && meta.is_dir() {
                    std::fs::remove_dir_all(&current)
                } else if !folder_target && meta.is_file() {
                    std::fs::remove_file(&current)
                } else {
                    break;
                };
                if let Err(err) = removed {
                    if err.kind() != std::io::ErrorKind::NotFound {
                        kept.push(target.clone());
                    }
                }
            }
        }
    }
    kept
}

#[cfg(not(unix))]
fn remove_build_outputs(root: &Path, targets: &[String]) -> Vec<String> {
    remove_build_outputs_path_checked(root, targets)
}

#[cfg(all(test, unix))] // the test links a file, which needs privileges on Windows
mod clean_outputs {
    use super::*;

    /// GAP-12: Clean also removes the .aux of included chapters, glossary
    /// files and minted's cache, and nothing a user wrote or linked.
    #[test]
    fn clean_removes_included_aux_glossaries_and_minted_but_keeps_sources() {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("pitex-clean-{}-{nanos}", std::process::id()));
        let generated = [
            "thesis/main.pdf", "thesis/main.aux", "thesis/main.gls", "thesis/main.acn", "thesis/main.nlo",
            "thesis/chapters/ch1.aux", "thesis/_minted-main/x.pygtex", "thesis/_minted/y.pygtex",
        ];
        let kept = [
            "thesis/main.tex", "thesis/chapters/ch1.tex", "thesis/figures/plot.pdf", "thesis/notes.aux.txt",
            "thesis/other.aux", "thesis/main.out/notes.txt", "thesis/main.ist", "thesis/메모.md", "thesis/.aux",
        ];
        for rel in generated.iter().chain(&kept) {
            let path = root.join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, "x").unwrap();
        }
        // makeglossaries writes its log last and names what it wrote.
        std::fs::write(root.join("thesis/main.glg"), "Output written in main.gls.\n").unwrap();
        // A link with an output's name points at the user's figure.
        std::os::unix::fs::symlink(root.join("thesis/figures/plot.pdf"), root.join("thesis/main.log")).unwrap();
        let mut model = WorkspaceModel::new();
        model.project_url = Some(root.clone());
        model.project_files = ["thesis/main.tex", "thesis/chapters/ch1.tex", "thesis/figures/plot.pdf", "thesis/메모.md", "thesis/.tex"]
            .iter()
            .map(|rel| root.join(rel))
            .collect();
        model.pinned_build_target = Some(root.join("thesis/main.tex"));

        model.clean_build_artifacts().unwrap();

        for rel in generated {
            assert!(!root.join(rel).exists(), "{rel} is removed");
        }
        assert!(!root.join("thesis/main.glg").exists());
        assert!(!root.join("thesis/_minted-main").exists());
        for rel in kept {
            assert!(root.join(rel).exists(), "{rel} is kept");
        }
        assert!(root.join("thesis/main.log").is_symlink(), "a link is the user's");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// R17W-02, R17L-03: a glossary, acronym list or nomenclature goes only
    /// as its tool left it. An index shares the nomenclature's log.
    #[test]
    fn clean_keeps_a_glossary_or_nomenclature_corrected_after_its_log() {
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("pitex-clean-gls-{}-{stamp}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("main.tex"), "\\documentclass{article}").unwrap();
        let mut model = WorkspaceModel::new();
        model.project_url = Some(root.clone());
        model.project_files = vec![root.join("main.tex")];
        model.pinned_build_target = Some(root.join("main.tex"));
        // Each age in seconds: the newer file has the smaller one.
        for (output, age, log, goes) in [
            ("main.gls", 20, Some(("main.glg", 10, "Output written in main.gls.\n")), true),
            ("main.gls", 10, Some(("main.glg", 20, "Output written in main.gls.\n")), false),
            ("main.gls", 10, None, false),
            ("main.acr", 20, Some(("main.alg", 10, "Output written in main.acr.\n")), true),
            ("main.acr", 10, Some(("main.alg", 20, "Output written in main.acr.\n")), false),
            ("main.nls", 20, Some(("main.ilg", 10, "Output written in main.nls.\n")), true),
            ("main.nls", 10, Some(("main.ilg", 20, "Output written in main.nls.\n")), false),
            ("main.nls", 20, Some(("main.ilg", 10, "Output written in main.ind.\n")), false),
            ("main.ind", 20, Some(("main.ilg", 10, "Output written in main.nls.\n")), false),
        ] {
            let put = |name: &str, age: u64, text: &str| {
                std::fs::write(root.join(name), text).unwrap();
                let time = std::time::SystemTime::now() - std::time::Duration::from_secs(age);
                std::fs::File::options().write(true).open(root.join(name)).unwrap().set_modified(time).unwrap();
            };
            put(output, age, "x");
            if let Some((name, age, text)) = log {
                put(name, age, text);
            }
            model.clean_build_artifacts().unwrap();
            assert_eq!(!root.join(output).exists(), goes, "{output} {log:?}");
            let _ = std::fs::remove_file(root.join(output));
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    /// LX-09: a project opened read-only refuses Clean and keeps every
    /// output; with the write lease the same outputs go.
    #[test]
    fn clean_refuses_a_read_only_project() {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("pitex-clean-ro-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        for rel in ["main.tex", "main.pdf", "main.aux"] {
            std::fs::write(root.join(rel), rel).unwrap();
        }
        let mut model = WorkspaceModel::new();
        model.project_url = Some(root.clone());
        model.project_files = vec![root.join("main.tex")];
        model.pinned_build_target = Some(root.join("main.tex"));
        model.read_write = false;
        assert_eq!(model.clean_build_artifacts(), Err(READ_ONLY_PROJECT));
        for rel in ["main.pdf", "main.aux"] {
            assert_eq!(std::fs::read_to_string(root.join(rel)).unwrap(), rel);
        }
        model.read_write = true;
        assert_eq!(model.clean_build_artifacts(), Ok(()));
        assert!(!root.join("main.pdf").exists() && !root.join("main.aux").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Clean names every output it could not remove instead of dropping it.
    #[test]
    fn clean_reports_outputs_it_could_not_remove() {
        use std::os::unix::fs::PermissionsExt;
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("pitex-clean-kept-{}-{nanos}", std::process::id()));
        let locked = root.join("locked");
        std::fs::create_dir_all(locked.join("_minted-main")).unwrap();
        std::fs::write(locked.join("main.aux"), "x").unwrap();
        std::fs::write(root.join("main.log"), "x").unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o555)).unwrap();
        let targets = ["locked/main.aux".to_string(), "locked/_minted-main/".to_string(), "main.log".to_string(), "gone.pdf".to_string()];
        let kept = remove_build_outputs(&root, &targets);
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
        if !locked.join("main.aux").exists() {
            // Running as root ignores the folder's mode: nothing to check.
            let _ = std::fs::remove_dir_all(&root);
            return;
        }
        assert_eq!(kept, ["locked/main.aux", "locked/_minted-main/"]);
        assert!(!root.join("main.log").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// MAC-05 on Linux: a folder on the way that is a link, even one leading
    /// outside the project, is never followed; the outputs out there and the
    /// link itself stay.
    #[test]
    fn clean_never_reaches_through_a_linked_folder() {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let base = std::env::temp_dir().join(format!("pitex-clean-link-{}-{nanos}", std::process::id()));
        let (root, outside) = (base.join("project"), base.join("outside"));
        std::fs::create_dir_all(root.join("part")).unwrap();
        std::fs::create_dir_all(outside.join("_minted-main")).unwrap();
        for rel in ["main.pdf", "ch1.aux", "_minted-main/x.pygtex"] {
            std::fs::write(outside.join(rel), "theirs").unwrap();
        }
        std::fs::write(root.join("part/ch2.aux"), "x").unwrap();
        std::os::unix::fs::symlink(&outside, root.join("linked")).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("part/deeper")).unwrap();

        let targets: Vec<String> = ["linked/main.pdf", "linked/_minted-main/", "part/deeper/ch1.aux", "part/ch2.aux", "../outside/main.pdf"]
            .iter()
            .map(|p| p.to_string())
            .collect();
        let kept = remove_build_outputs(&root, &targets);

        assert!(kept.is_empty(), "{kept:?}");
        for rel in ["main.pdf", "ch1.aux", "_minted-main/x.pygtex"] {
            assert_eq!(std::fs::read_to_string(outside.join(rel)).unwrap(), "theirs", "{rel} outside is kept");
        }
        assert!(root.join("linked").is_symlink() && root.join("part/deeper").is_symlink());
        assert!(!root.join("part/ch2.aux").exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    /// MAC-07 on Linux: a folder on the way that cannot be opened (mode 000,
    /// one and two levels down) is reported for every target under it; once
    /// it opens again Clean removes them.
    #[test]
    fn clean_reports_targets_under_a_folder_it_cannot_open() {
        use std::os::unix::fs::PermissionsExt;
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("pitex-clean-closed-{}-{nanos}", std::process::id()));
        let closed = root.join("closed");
        std::fs::create_dir_all(closed.join("chapters")).unwrap();
        std::fs::write(closed.join("main.pdf"), "x").unwrap();
        std::fs::write(closed.join("chapters/ch1.aux"), "x").unwrap();
        std::fs::write(root.join("main.aux"), "x").unwrap();
        std::fs::set_permissions(&closed, std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::read_dir(&closed).is_ok() {
            // Running as root ignores the folder's mode: nothing to check.
            std::fs::set_permissions(&closed, std::fs::Permissions::from_mode(0o755)).unwrap();
            let _ = std::fs::remove_dir_all(&root);
            return;
        }
        let targets: Vec<String> = ["closed/main.pdf", "closed/chapters/ch1.aux", "main.aux", "gone/main.pdf"]
            .iter()
            .map(|p| p.to_string())
            .collect();
        let kept = remove_build_outputs(&root, &targets);
        std::fs::set_permissions(&closed, std::fs::Permissions::from_mode(0o755)).unwrap();

        assert_eq!(kept, ["closed/main.pdf", "closed/chapters/ch1.aux"]);
        assert!(!root.join("main.aux").exists());
        assert!(remove_build_outputs(&root, &targets).is_empty());
        assert!(!closed.join("chapters/ch1.aux").exists() && !closed.join("main.pdf").exists());
        let _ = std::fs::remove_dir_all(&root);
    }
}

#[cfg(test)]
mod recents {
    use super::*;

    #[test]
    fn windows_opening_files_share_one_recent_list_newest_first() {
        let dir = std::env::temp_dir().join(format!("pitex-recents-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = || SettingsStore::new(crate::settings::Preferences::load(dir.join("preferences.json")).0);
        let (mut first_store, mut second_store) = (store(), store());
        let (mut first, mut second) = (WorkspaceModel::new(), WorkspaceModel::new());
        for i in 0..10 {
            first.record_recent(&mut first_store, Path::new(&format!("/p/old{i}.tex")));
        }
        second.load_recents(&second_store);
        second.record_recent(&mut second_store, Path::new("/p/b.tex"));
        first.record_recent(&mut first_store, Path::new("/p/a.tex"));
        let mut third = WorkspaceModel::new();
        third.load_recents(&store());
        let names: Vec<String> = third.recent_documents.iter().map(|p| p.display().to_string()).collect();
        assert_eq!(names.len(), 10, "{names:?}");
        assert_eq!(names[..3], ["/p/a.tex", "/p/b.tex", "/p/old9.tex"]);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

#[cfg(test)]
mod line_comment {
    use super::*;

    fn toggled(text: &str, selection: (usize, usize)) -> (std::ops::Range<usize>, String) {
        let file = project_core::ProjectFile {
            document_id: StableDocumentID::new("main").unwrap(),
            path: NormalizedRelativePath::new("main.tex").unwrap(),
        };
        let mut model = WorkspaceModel::new();
        model.document_snapshot = Some(DocumentSession::new(&file, text.into(), None).snapshot());
        model.editor_selection = selection;
        model.toggle_line_comment_transform().unwrap()
    }

    #[test]
    fn the_toggled_lines_are_the_ones_the_selection_touches() {
        // A caret stays on its own line, also at the edges of a line.
        assert_eq!(toggled("alpha\nbeta", (2, 0)), (0..6, "%alpha\n".into()));
        assert_eq!(toggled("alpha\nbeta", (5, 0)), (0..6, "%alpha\n".into()));
        assert_eq!(toggled("alpha\nbeta", (6, 0)), (6..10, "%beta".into()));
        assert_eq!(toggled("alpha\nbeta", (10, 0)), (6..10, "%beta".into()));
        assert_eq!(toggled("alpha\n", (6, 0)), (6..6, String::new()));
        // A selection may end in a multibyte character.
        assert_eq!(toggled("Xé", (1, 1)), (0..2, "%Xé".into()));
        assert_eq!(toggled("a\nb😀\nc", (2, 3)), (2..6, "%b😀\n".into()));
        // One that ends at the start of the next line leaves that line alone.
        assert_eq!(toggled("éa\nbeta", (0, 3)), (0..3, "%éa\n".into()));
        assert_eq!(toggled("%alpha\n%beta", (0, 8)), (0..12, "alpha\nbeta".into()));
    }

    /// A lone CR ends a line like LF and CRLF, and each line keeps its break.
    #[test]
    fn lone_carriage_returns_end_toggled_lines() {
        assert_eq!(toggled("alpha\rbeta", (2, 0)), (0..6, "%alpha\r".into()));
        assert_eq!(toggled("alpha\rbeta", (6, 0)), (6..10, "%beta".into()));
        assert_eq!(toggled("a\rb\r\nc", (0, 6)), (0..6, "%a\r%b\r\n%c".into()));
        assert_eq!(toggled("%a\r%b\n", (0, 6)), (0..6, "a\rb\n".into()));
        // A caret between the CR and LF of a CRLF is on the line they end.
        assert_eq!(toggled("ab\r\ncd", (3, 0)), (0..4, "%ab\r\n".into()));
    }

    /// TODO items sit on TeX lines: a lone CR ends one, and an edit never
    /// reaches the lines around it.
    #[test]
    fn todo_lines_count_lone_carriage_returns() {
        let text = "a\r% TODO: fix\rb\r\n% DONE: done\r\nc";
        let items = WorkspaceModel::parse_todos(text, Path::new("/p/main.tex"), None);
        let found: Vec<_> = items.iter().map(|i| (i.line, i.text.as_str(), i.done)).collect();
        assert_eq!(found, [(2, "fix", false), (4, "done", true)]);
        let (range, replacement) = WorkspaceModel::todo_transform_for(text, &items[0], &TodoLineEdit::Delete).unwrap();
        let mut edited = text.to_string();
        edited.replace_range(range, &replacement);
        assert_eq!(edited, "a\rb\r\n% DONE: done\r\nc");
    }

    #[test]
    fn jump_lines_count_lone_carriage_returns() {
        let items = WorkspaceModel::bibliography_items_in("@a{x,}\r@b{y,}\r\n\r@c{z,}", Path::new("/p/r.bib"), "r.bib");
        assert_eq!(items.iter().map(|i| i.line).collect::<Vec<_>>(), [1, 2, 4]);
        assert_eq!(super::line_range_utf16("x\ry\rz", 2, 0), (2, 2));
    }

    /// LW-30: Toggle Line Comment inserts a bare `%`, so a second toggle
    /// gives back the exact bytes, indentation and comment spacing included.
    #[test]
    fn toggling_twice_restores_the_exact_lines() {
        for text in [
            "    code",
            "\tcode",
            "code",
            "  \t mixed",
            "    a\n\tb\n\n  c",
            "\\begin{verbatim}\n    indented example\n\\end{verbatim}",
            "% a comment\n%  two spaces",
            "a\rb\r\nc\n\rd",
        ] {
            let all = |text: &str| (0, text.encode_utf16().count());
            let (range, once) = toggled(text, all(text));
            assert_eq!(range, 0..text.len());
            let (_, twice) = toggled(&once, all(&once));
            assert_eq!(twice, text, "via {once:?}");
        }
    }
}

#[cfg(test)]
mod selection_consumers {
    use super::*;
    use std::sync::{Arc, Mutex};

    type Attachment = Option<(String, usize, usize, String)>;

    fn model(text: &str, selection: (usize, usize)) -> (WorkspaceModel, Arc<Mutex<Vec<Attachment>>>) {
        let file = project_core::ProjectFile {
            document_id: StableDocumentID::new("main").unwrap(),
            path: NormalizedRelativePath::new("main.tex").unwrap(),
        };
        let mut model = WorkspaceModel::new();
        model.document_snapshot = Some(DocumentSession::new(&file, text.into(), None).snapshot());
        model.editor_selection = selection;
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = seen.clone();
        model.on_selection_attachment = Some(Box::new(move |a| sink.lock().unwrap().push(a)));
        (model, seen)
    }

    #[test]
    fn a_selection_reads_its_text_and_lines_across_emoji_and_newlines() {
        // UTF-16: a=0 \n=1 😀=2..4 b=4 \n=5 c=6
        let (mut model, seen) = model("a\n😀b\nc", (2, 5));
        model.sync_selection_attachment();
        assert_eq!(seen.lock().unwrap().pop(), Some(Some(("main.tex".into(), 2, 3, "😀b\nc".into()))));
        assert_eq!(model.agent_context().selection_text.as_deref(), Some("😀b\nc"));
        assert_eq!(model.selection_for_assistant().as_deref(), Some("```\n😀b\nc\n```\n"));
    }

    /// A selection taken before an edit can split a surrogate pair of the
    /// new text: its start maps nowhere while its end is still valid.
    #[test]
    fn a_selection_that_splits_a_surrogate_pair_is_no_selection() {
        for selection in [(2, 1), (1, 1), (3, 9)] {
            let (mut model, seen) = model("%😀B text", selection);
            model.sync_selection_attachment();
            assert_eq!(seen.lock().unwrap().pop(), Some(None), "{selection:?}");
            assert_eq!(model.agent_context().selection_text, None, "{selection:?}");
            assert_eq!(model.selection_for_assistant(), None, "{selection:?}");
        }
    }
}

#[cfg(test)]
mod build_log_cap {
    use super::append_build_log_capped;

    #[test]
    fn the_build_log_stops_at_the_cap_and_drops_the_rest() {
        let mut log = String::new();
        append_build_log_capped(&mut log, "hello", 32);
        assert_eq!(log, "hello");
        append_build_log_capped(&mut log, "éééééééééé", 12);
        assert!(log.contains("[build log truncated]"));
        assert!(log.len() <= 12 + "\n[build log truncated]\n".len());
        let stopped = log.clone();
        append_build_log_capped(&mut log, "more", 12);
        assert_eq!(log, stopped);
        assert!(log.is_char_boundary(log.len()));
    }

    /// GAP-15: the Build Log filter keeps the matching lines, ignoring case.
    #[test]
    fn the_build_log_filter_keeps_matching_lines_ignoring_case() {
        let log = "This is pdfTeX\n! Undefined control sequence.\nl.4 First \\undefinedone\nOverfull \\hbox (1pt too wide)\n";
        assert_eq!(super::filter_build_log(log, ""), log);
        assert_eq!(super::filter_build_log(log, "undefined"), "! Undefined control sequence.\nl.4 First \\undefinedone");
        assert_eq!(super::filter_build_log(log, "HBOX"), "Overfull \\hbox (1pt too wide)");
        assert_eq!(super::filter_build_log(log, "absent"), "");
    }

    #[test]
    fn a_truncated_build_log_never_grows_again() {
        let mark = "\n[build log truncated]\n";
        let limit = 5 + mark.len() + 5;
        let mut log = String::new();
        append_build_log_capped(&mut log, "hello", limit);
        append_build_log_capped(&mut log, &"한".repeat(20), limit);
        assert_eq!(log, format!("hello한{mark}"));
        append_build_log_capped(&mut log, "y", limit);
        append_build_log_capped(&mut log, &"z".repeat(40), limit);
        assert_eq!(log, format!("hello한{mark}"));
    }

    #[test]
    fn directive_scanner_matches_full_lexer_comments_and_documentclass() {
        let cases = [
            "\\documentclass{article}\n% \\subfile{no}\n\\bibliography{refs}",
            "% \\documentclass{article}\nbody \\% still body % comment\n",
            "$a % not a comment \\documentclass$ \\includegraphics{fig}",
            "$$\\documentclass % math$$\n% real comment\n\\addbibresource{a.bib}",
            "\\(\\documentclass % math\\) \\[\\documentclass\\]",
            "unclosed $ still \\documentclass{book} % tail",
            "unclosed \\( still \\documentclass{book}\n\\subfile{c1}",
            "\\documentclassx{not} \\\\documentclass{also_not} \\documentclass[a4]{report}",
            "\\begin{foo$bar}\n% \\subfile{commented}\n\\documentclass{article}\n$",
            "\\begin{foo%bar}\n\\documentclass{article}",
            "\\begin{\\documentclass}",
            "\\verb|% \\documentclass| \\lstinline{$}% real\n\\documentclass{x}",
            "\\lstinline[k]!$\\documentclass! $x$ % c\r\\url{a%b}",
            "\\verb|unclosed % \\documentclass\r% c\r\n\\verb*+$+ $y",
        ];
        for source in cases {
            let tokens = language_core::DeterministicTeXLexer::tokenize(source, language_core::TeXDialect::Latex);
            let expected_docclass = tokens.iter().any(|t| {
                matches!(&t.kind, language_core::LanguageTokenKind::ControlSequence(name) if name == "documentclass")
            });
            let mut expected_stripped = String::with_capacity(source.len());
            let mut kept = 0;
            for token in &tokens {
                if matches!(token.kind, language_core::LanguageTokenKind::Comment(_)) {
                    let start = token.range.utf8_offset.max(0) as usize;
                    expected_stripped.push_str(&source[kept..start]);
                    kept = start + token.range.utf8_length.max(0) as usize;
                }
            }
            expected_stripped.push_str(&source[kept..]);

            let (got_docclass, got_stripped) = super::scan_tex_directives(source, true);
            assert_eq!(got_docclass, expected_docclass, "documentclass mismatch on: {source:?}");
            assert_eq!(got_stripped, expected_stripped, "stripped mismatch on: {source:?}");
            let (got_docclass_only, _) = super::scan_tex_directives(source, false);
            assert_eq!(got_docclass_only, expected_docclass, "docclass-only mismatch on: {source:?}");
        }
    }

    #[test]
    fn figure_reference_path_uses_build_target_directory_for_included_chapters() {
        let root = std::path::PathBuf::from("/tmp/pitex-fig-test");
        let chapter = root.join("chapters/results.tex");
        let plot = root.join("figs/plot.pdf");

        let mut model = super::WorkspaceModel::new();
        model.project_url = Some(root.clone());
        model.automatic_build_target = Some(root.join("main.tex"));
        assert_eq!(
            model.figure_reference_path(&chapter, &plot).as_deref(),
            Some("figs/plot.pdf")
        );

        // Pinned build target overrides automatic target.
        model.pinned_build_target = Some(root.join("paper/main.tex"));
        assert_eq!(
            model.figure_reference_path(&root.join("paper/chapters/results.tex"), &plot).as_deref(),
            Some("../figs/plot.pdf")
        );

        // Standalone document falls back to the active file's directory.
        model.pinned_build_target = None;
        model.automatic_build_target = None;
        assert_eq!(
            model.figure_reference_path(&chapter, &plot).as_deref(),
            Some("../figs/plot.pdf")
        );
    }
}

fn finish_uuid_v4(mut bytes: [u8; 16]) -> String {
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        bytes[8], bytes[9], bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15]
    )
}

#[cfg(test)]
mod build_inputs {
    use super::*;

    /// LX-23: a .tikz an \input pulls in is a build input like a .tex: its
    /// edit schedules live work, its unsaved text reaches the helper and
    /// the flush key, and an explicit Save of it builds.
    #[test]
    fn a_tikz_source_is_a_build_input_on_every_path() {
        for (name, input) in [
            ("figure.tikz", true),
            ("figs/FIGURE.TikZ", true),
            ("main.tex", true),
            ("refs.bib", true),
            ("notes.md", false),
            ("figure.tikz.txt", false),
            ("tikz", false),
        ] {
            assert_eq!(WorkspaceModel::is_build_input(Path::new(name)), input, "{name}");
        }
        let root = PathBuf::from("/project");
        let mut model = WorkspaceModel::new();
        model.project_url = Some(root.clone());
        let open = |rel: &str| {
            let file = WorkspaceModel::project_file(&root.join(rel), &root).unwrap();
            DocumentSession::new(&file, "saved\n".into(), None)
        };
        let (notes, figure) = (open("notes.md"), open("figure.tikz"));
        let draft = figure.apply(DocumentMutation::ReplaceText("unsaved\n".into()), 0).unwrap();
        model.registered_sessions = vec![notes.clone(), figure];
        model.document_snapshot = Some(notes.snapshot());
        assert!(model.save_starts_build(), "a dirty .tikz saved with notes.md builds");
        let streamed: Vec<_> = model.embedded_sessions().into_iter().map(|(path, _, text)| (path, text)).collect();
        assert_eq!(streamed, [(root.join("figure.tikz"), Some("unsaved\n".to_string()))]);
        assert!(model.is_embedded_key_source(&root.join("figure.tikz")));
        assert!(!model.is_embedded_key_source(&root.join("notes.md")));

        model.document_snapshot = Some(draft);
        let store = SettingsStore::new(crate::settings::Preferences::standard());
        let _ = model.note_source_edit(&store);
        assert!(model.live_edit_signature.is_some(), "an edit of the .tikz schedules live work");
    }
}

#[cfg(test)]
mod wave2a_fixes {
    use super::*;
    use std::sync::atomic::AtomicBool;
    use std::sync::mpsc;

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "pitex-w2a-{tag}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        standardize(dir)
    }

    fn open_session(model: &mut WorkspaceModel, root: &Path, rel: &str, text: &str) -> DocumentSession {
        let url = root.join(rel);
        let file = WorkspaceModel::project_file(&url, root).unwrap();
        let session = model
            .registry
            .open(root, &file, text.into(), Some(DiskContentHash::hashing(text)))
            .unwrap();
        model.registered_sessions.push(session.clone());
        session
    }

    fn make_remote_workspace(mirror_dir: &Path) -> crate::remote::RemoteWorkspace {
        let conn = remote_core::SshConnection::new("lab", "unused.test", None, None, None);
        let project = remote_core::RemoteProject::new(conn, "/remote/project");
        let mirror = remote_core::RemoteMirror {
            project,
            directory: mirror_dir.to_path_buf(),
        };
        crate::remote::RemoteWorkspace::new(mirror)
    }

    #[test]
    fn r6_04_clean_preserves_hand_supplied_bbl_and_removes_regenerable_bbl() {
        let root = temp_dir("r6-04");
        std::fs::write(root.join("main.tex"), "\\documentclass{article}\n").unwrap();
        std::fs::write(root.join("main.bbl"), "\\begin{thebibliography}{1}\\end{thebibliography}\n").unwrap();
        std::fs::write(root.join("main.aux"), "aux\n").unwrap();

        let mut model = WorkspaceModel::new();
        model.project_url = Some(root.clone());
        model.project_files = vec![root.join("main.tex")];
        model.pinned_build_target = Some(root.join("main.tex"));

        model.clean_build_artifacts().unwrap();
        assert!(root.join("main.bbl").exists(), "hand-supplied main.bbl must be preserved");
        assert!(!root.join("main.aux").exists(), "main.aux should still be removed");

        std::fs::write(root.join("main.tex"), "\\input{main.bbl}\n").unwrap();
        std::fs::write(root.join("refs.bib"), "@article{k, title={T}}\n").unwrap();
        model.project_files.push(root.join("refs.bib"));
        model.clean_build_artifacts().unwrap();
        assert!(root.join("main.bbl").exists(), "unrelated database");
        model.project_files.retain(|p| p != &root.join("refs.bib"));
        std::fs::write(root.join("main.blg"), "log\n").unwrap();
        model.clean_build_artifacts().unwrap();
        assert!(root.join("main.bbl").exists(), "a log alone is insufficient");

        for tool in ["bibtex", "biber"] {
            let digest = |path: &str| gtk4::glib::compute_checksum_for_data(
                gtk4::glib::ChecksumType::Md5, &std::fs::read(root.join(path)).unwrap()
            ).unwrap();
            std::fs::write(root.join("main.bbl"), "generated\n").unwrap();
            let db = format!(
                "[\"{tool} main\"] 0 \"main.aux\" \"main.bbl\" \"main\" 0 0\n  \"refs.bib\" 0 23 {} \"\"\n[\"pdflatex\"]\n  \"main.bbl\" 0 10 {} \"{tool} main\"\n",
                digest("refs.bib"), digest("main.bbl")
            );
            for text in ["corrected\n", "generated\n"] {
                std::fs::write(root.join("main.bbl"), text).unwrap();
                std::fs::write(root.join("main.blg"), "log\n").unwrap();
                std::fs::write(root.join("main.fdb_latexmk"), &db).unwrap();
                model.clean_build_artifacts().unwrap();
                assert_eq!(root.join("main.bbl").exists(), text == "corrected\n", "{tool}: {text}");
            }
        }

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn r6_07_hidden_build_session_is_closed_and_rekeyed_with_its_file() {
        let root = temp_dir("r6-07");
        let main = root.join("main.tex");
        let chapter = root.join("chapter.tex");
        let draft = root.join("draft.tex");
        let paper = root.join("paper.tex");
        std::fs::write(&main, "% OLD MAIN\n").unwrap();
        std::fs::write(&chapter, "chapter\n").unwrap();
        std::fs::write(&draft, "draft\n").unwrap();

        let mut model = WorkspaceModel::new();
        model.project_url = Some(root.clone());
        model.project_files = vec![chapter.clone(), draft.clone(), main.clone()];
        let ch_session = open_session(&mut model, &root, "chapter.tex", "chapter\n");
        let _hidden_main = open_session(&mut model, &root, "main.tex", "% OLD MAIN\n");
        model.open_documents = vec![chapter.clone()];
        model.active_document_url = Some(chapter.clone());
        model.document_snapshot = Some(ch_session.snapshot());

        // Trashing main.tex closes the hidden session too.
        model.close_documents_under(&[main.clone()], &[]);
        assert!(
            model.registered_sessions.iter().all(|s| s.path().raw_value() != "main.tex"),
            "hidden session must be closed when main.tex is trashed"
        );

        // Re-register hidden main.tex, then rename main.tex -> paper.tex and draft.tex -> main.tex.
        let _hidden_main2 = open_session(&mut model, &root, "main.tex", "% OLD MAIN\n");
        let draft_session = open_session(&mut model, &root, "draft.tex", "draft\n");
        model.open_documents.push(draft.clone());
        model.active_document_url = Some(draft.clone());
        model.document_snapshot = Some(draft_session.snapshot());
        std::fs::rename(&main, &paper).unwrap();
        std::fs::rename(&draft, &main).unwrap();

        let moved = model.adopt_moved_paths(&[(main.clone(), paper.clone())]);
        assert!(!moved);
        assert!(model.registered_sessions.iter().any(|s| s.path().raw_value() == "paper.tex"));
        assert!(model.registered_sessions.iter().all(|s| s.path().raw_value() != "main.tex"));

        let active_moved = model.adopt_moved_paths(&[(draft.clone(), main.clone())]);
        assert!(active_moved, "renaming draft.tex onto main.tex must succeed");
        assert_eq!(model.active_document_url.as_ref(), Some(&main));

        let _ = std::fs::remove_dir_all(&root);
    }

    /// R12W-07: a pull gave files and a folder another case on disk. Open
    /// tabs follow, with their unsaved text: Windows resolves the old name
    /// to the new one, so no session is found under the resolved name.
    #[cfg(windows)]
    #[test]
    fn a_case_only_rename_on_disk_keeps_the_unsaved_text_of_open_tabs() {
        let root = temp_dir("case-only");
        std::fs::create_dir_all(root.join("Parts")).unwrap();
        for name in ["Main.tex", "Parts/Intro.tex", "Parts/plain.tex"] {
            std::fs::write(root.join(name), "disk\n").unwrap();
        }
        let mut model = WorkspaceModel::new();
        model.project_url = Some(root.clone());
        for name in ["Main.tex", "Parts/Intro.tex", "Parts/plain.tex"] {
            let session = open_session(&mut model, &root, name, "disk\n");
            let revision = session.snapshot().revision;
            session.apply(DocumentMutation::ReplaceText(format!("edited {name}\n")), revision).unwrap();
            model.open_documents.push(standardize(root.join(name)));
        }
        model.project_files = model.open_documents.clone();
        model.active_document_url = Some(model.open_documents[0].clone());
        let moves = [("Main.tex", "main.tex"), ("Parts/Intro.tex", "parts/intro.tex"), ("Parts", "parts")]
            .map(|(old, new)| (root.join(old), root.join(new)));
        for (from, to) in [("Main.tex", "main.tex"), ("Parts/Intro.tex", "Parts/intro.tex"), ("Parts", "parts")] {
            std::fs::rename(root.join(from), root.join("moving")).unwrap();
            std::fs::rename(root.join("moving"), root.join(to)).unwrap();
        }
        assert!(model.adopt_moved_paths(&moves));
        let tabs: Vec<(String, String)> = model
            .open_documents
            .iter()
            .map(|url| {
                let session = model.session_for_url(url).expect("a session per tab");
                assert_eq!(session.snapshot().save_state, DocumentSaveState::Dirty);
                (session.path().raw_value().to_string(), session.snapshot().text.to_string())
            })
            .collect();
        let expected = [("main.tex", "Main.tex"), ("parts/intro.tex", "Parts/Intro.tex"), ("parts/plain.tex", "Parts/plain.tex")]
            .map(|(path, old)| (path.to_string(), format!("edited {old}\n")));
        assert_eq!(tabs, expected);
        assert_eq!(model.registered_sessions.len(), 3, "no session is left under an old name");
        assert_eq!(model.active_document_url.as_ref(), Some(&model.open_documents[0]));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn r6_16_tab_missing_from_listing_stays_selectable_and_kept_across_rescan() {
        let root = temp_dir("r6-16");
        let main = root.join("main.tex");
        let chapter = root.join("chapter.tex");
        std::fs::write(&main, "\\documentclass{article}\n").unwrap();
        std::fs::write(&chapter, "chapter\n").unwrap();

        let mut model = WorkspaceModel::new();
        model.project_url = Some(root.clone());
        model.project_files = vec![chapter.clone(), main.clone()];
        let main_s = open_session(&mut model, &root, "main.tex", "\\documentclass{article}\n");
        let _ch_s = open_session(&mut model, &root, "chapter.tex", "chapter\n");
        model.open_documents = vec![main.clone(), chapter.clone()];
        model.active_document_url = Some(main.clone());
        model.document_snapshot = Some(main_s.snapshot());

        // Externally remove chapter.tex and rescan.
        std::fs::remove_file(&chapter).unwrap();
        model.rescan_project();
        assert!(model.project_files.contains(&chapter), "open tab must remain in project_files after rescan");

        // Even if project_files lacks chapter.tex, activate_document accepts an open tab.
        model.project_files.retain(|p| p != &chapter);
        let (tx, _rx) = mpsc::channel();
        model.activate_document(chapter.clone(), tx);
        assert_eq!(model.activating.as_ref(), Some(&chapter));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn r6_17_external_change_never_silently_overwrites_unsaved_typing() {
        let root = temp_dir("r6-17");
        let main = root.join("main.tex");
        std::fs::write(&main, "saved line\n").unwrap();

        let mut model = WorkspaceModel::new();
        model.project_url = Some(root.clone());
        model.project_files = vec![main.clone()];
        let session = open_session(&mut model, &root, "main.tex", "saved line\n");
        let dirty = session
            .apply(DocumentMutation::ReplaceText("saved line\nUNSAVED TYPING\n".into()), 0)
            .unwrap();
        model.active_document_url = Some(main.clone());
        model.document_snapshot = Some(dirty);

        std::fs::write(&main, "saved line\n% formatted elsewhere\n").unwrap();
        model.process_disk_change(&main);

        let snap = model.document_snapshot.as_ref().unwrap();
        assert_eq!(snap.text.as_str(), "saved line\nUNSAVED TYPING\n");
        assert_eq!(snap.save_state, DocumentSaveState::Conflicted);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn r6_18_non_utf8_disk_rewrite_records_conflict_and_allows_keep_mine() {
        let root = temp_dir("r6-18");
        let main = root.join("main.tex");
        std::fs::write(&main, "café\n").unwrap();

        let mut model = WorkspaceModel::new();
        model.project_url = Some(root.clone());
        model.project_files = vec![main.clone()];
        let session = open_session(&mut model, &root, "main.tex", "café\n");
        model.active_document_url = Some(main.clone());
        model.document_snapshot = Some(session.snapshot());

        // Another program rewrites main.tex as Latin-1.
        std::fs::write(&main, b"caf\xe9\n").unwrap();
        model.process_disk_change(&main);

        let snap = model.document_snapshot.as_ref().unwrap();
        assert_eq!(snap.save_state, DocumentSaveState::Conflicted);

        model.resolve_conflict(false);
        let snap = model.document_snapshot.as_ref().unwrap();
        assert_eq!(snap.save_state, DocumentSaveState::Clean);
        assert_eq!(std::fs::read_to_string(&main).unwrap(), "café\n");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn r6_21_standardize_folds_verbatim_unc_and_drive_prefixes() {
        assert_eq!(
            standardize(PathBuf::from(r"\\?\UNC\server\share\proj\a.tex")),
            standardize(PathBuf::from(r"\\server\share\proj\a.tex"))
        );
        assert_eq!(
            standardize(PathBuf::from(r"\\?\C:\proj\a.tex")),
            standardize(PathBuf::from(r"C:\proj\a.tex"))
        );
    }

    #[test]
    fn r6_22_r6_23_r6b_57_apply_remote_pull_handles_partial_and_deleted() {
        let root = temp_dir("r6-22-23");
        let mirror_dir = root.join("mirror");
        let files_dir = mirror_dir.join("files");
        std::fs::create_dir_all(&files_dir).unwrap();
        let main = files_dir.join("main.tex");
        let old = files_dir.join("old-name.tex");
        std::fs::write(&main, "main\n").unwrap();

        let mut model = WorkspaceModel::new();
        model.project_url = Some(files_dir.clone());
        model.project_files = vec![main.clone(), old.clone()];
        model.remote = Some(make_remote_workspace(&mirror_dir));

        let report = remote_core::SyncReport {
            downloaded: vec!["new-name.tex".into()],
            uploaded: Vec::new(),
            deleted: vec!["old-name.tex".into()],
            conflicts: Vec::new(),
            failed: vec!["notes".into()],
            ..Default::default()
        };
        let changed = model.apply_remote_pull(&mirror_dir, Ok(report));
        assert!(changed, "changed_locally must still be true on partial pull");
        assert!(!model.project_files.contains(&old), "deleted file must be dropped from project_files");
        match &model.remote.as_ref().unwrap().status {
            crate::remote::RemoteStatus::Offline(msg) => assert!(msg.contains("notes"), "{msg}"),
            other => panic!("expected Offline partial-sync status, got {other:?}"),
        }

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn r6_24_self_tex_root_and_bom_resolve_to_main() {
        let root = temp_dir("r6-24");
        let main = root.join("main.tex");
        let ch = root.join("ch.tex");
        let a = root.join("a.tex");
        let b = root.join("b.tex");
        std::fs::write(&main, "\u{feff}% !TeX root = main.tex\n\\documentclass{article}\n").unwrap();
        std::fs::write(&ch, "% !TeX root = main.tex\nhello\n").unwrap();
        std::fs::write(&a, "% !TeX root = b.tex\n").unwrap();
        std::fs::write(&b, "% !TeX root = a.tex\n").unwrap();

        let mut resolver = TeXProjectResolver::new();
        let files = vec![main.clone(), ch.clone()];
        assert_eq!(resolver.resolve(Some(&main), &files, None), Ok(Some(main.clone())));
        assert_eq!(resolver.resolve(Some(&ch), &files, None), Ok(Some(main.clone())));
        assert_eq!(resolver.resolve(Some(&a), &[a.clone(), b.clone()], None), Err(ResolutionError::InvalidRoot));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn disk_probes_are_reused_only_while_the_file_list_is_unchanged() {
        let root = temp_dir("disk-probes");
        let chapter = root.join("chapter.tex");
        DiskProbes::reuse(&root, 1, || assert!(!is_readable_file(&chapter)));
        std::fs::write(&chapter, "x").unwrap();
        assert!(is_readable_file(&chapter), "outside a refresh every probe reads the disk");
        DiskProbes::reuse(&root, 1, || assert!(!is_readable_file(&chapter)));
        DiskProbes::reuse(&root, 2, || assert!(is_readable_file(&chapter)));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn r6_28_r6_29_submission_inputs_handles_quoted_braced_uppercase_figures_and_extra_readers() {
        let root = temp_dir("r6-28-29");
        let main = root.join("main.tex");
        std::fs::write(
            &main,
            concat!(
                "\\documentclass{article}\n",
                "\\begin{document}\n",
                "\\includegraphics{\"my fig\"}\n",
                "\\includegraphics{{fig.v1}.png}\n",
                "\\includegraphics{shot}\n",
                "\\loadglsentries{terms}\n",
                "\\begin{overpic}{photo}\n\\end{overpic}\n",
                "\\pgfplotstabletypeset{data.csv}\n",
                "\\end{document}\n",
            ),
        )
        .unwrap();
        std::fs::write(root.join("my fig.png"), "png").unwrap();
        std::fs::write(root.join("fig.v1.png"), "png").unwrap();
        std::fs::write(root.join("shot.PNG"), "PNG").unwrap();
        std::fs::write(root.join("terms.tex"), "% glossary\n").unwrap();
        std::fs::write(root.join("photo.JPG"), "JPG").unwrap();
        std::fs::write(root.join("data.csv"), "a,b\n1,2\n").unwrap();

        let mut resolver = TeXProjectResolver::new();
        let bundle = resolver.submission_inputs(&main);
        assert!(bundle.missing_figures.is_empty(), "unexpected missing figures: {:?}", bundle.missing_figures);
        let names: HashSet<String> = bundle
            .files
            .iter()
            .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
            .collect();
        for expected in ["my fig.png", "fig.v1.png", "shot.PNG", "terms.tex", "photo.JPG", "data.csv"] {
            assert!(names.contains(expected), "bundle missing {expected}; got {names:?}");
        }

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn r6_32_direct_links_and_resolve_handle_import_subimport_plain_input_and_input_if_exists() {
        let root = temp_dir("r6-32");
        std::fs::create_dir_all(root.join("chapters/nested")).unwrap();
        let main1 = root.join("main1.tex");
        let main2 = root.join("main2.tex");
        let ch1 = root.join("chapters/ch1.tex");
        let ch2 = root.join("chapters/ch2.tex");
        let ch3 = root.join("chapters/ch3.tex");
        let sub = root.join("chapters/nested/sub.tex");
        std::fs::write(
            &main1,
            "\\documentclass{article}\n\\subimport{chapters/}{ch1}\n\\input chapters/ch2\n\\InputIfFileExists{chapters/ch3}{}{}\n",
        )
        .unwrap();
        std::fs::write(&main2, "\\documentclass{article}\n").unwrap();
        std::fs::write(&ch1, "\\subimport{nested/}{sub}\n").unwrap();
        std::fs::write(&ch2, "ch2\n").unwrap();
        std::fs::write(&ch3, "ch3\n").unwrap();
        std::fs::write(&sub, "sub\n").unwrap();

        let files = vec![main1.clone(), main2.clone(), ch1.clone(), ch2.clone(), ch3.clone(), sub.clone()];
        let mut resolver = TeXProjectResolver::new();
        for chapter in [&ch1, &ch2, &ch3, &sub] {
            assert_eq!(
                resolver.resolve(Some(chapter), &files, None),
                Ok(Some(main1.clone())),
                "failed for {}",
                chapter.display()
            );
        }

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn r6_33_has_pending_remote_uploads_is_false_when_clean_and_synced() {
        let root = temp_dir("r6-33");
        let mirror_dir = root.join("mirror");
        let remote = make_remote_workspace(&mirror_dir);
        let files_dir = remote.sync.mirror.root();
        std::fs::create_dir_all(&files_dir).unwrap();
        let main = files_dir.join("main.tex");
        std::fs::write(&main, "hello\n").unwrap();
        let mut manifest = HashMap::new();
        manifest.insert("main.tex".to_string(), remote_core::sha256_hex(b"hello\n"));
        std::fs::write(mirror_dir.join("manifest.json"), serde_json::to_vec(&manifest).unwrap()).unwrap();

        let mut model = WorkspaceModel::new();
        model.project_url = Some(files_dir.clone());
        model.project_files = vec![main.clone()];
        let session = open_session(&mut model, &files_dir, "main.tex", "hello\n");
        model.remote = Some(remote);

        assert!(!model.has_pending_remote_uploads(), "clean synced project has no pending uploads");

        std::fs::write(&main, "changed behind the editor\n").unwrap();
        assert!(model.has_pending_remote_uploads(), "a file that differs from the manifest must require upload");
        std::fs::write(&main, "hello\n").unwrap();
        assert!(!model.has_pending_remote_uploads(), "back to the synced bytes");

        let _ = session.apply(DocumentMutation::ReplaceText("edited\n".into()), 0).unwrap();
        assert!(model.has_pending_remote_uploads(), "dirty session must require upload");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn focus_pull_waits_for_a_remote_build() {
        let root = temp_dir("focus-pull");
        let mut remote = make_remote_workspace(&root.join("mirror"));
        remote.status = crate::remote::RemoteStatus::Synced;
        let mut model = WorkspaceModel::new();
        model.remote = Some(remote);
        model.build_state = WorkspaceBuildState::Building;
        model.pull_remote_if_stale();
        assert!(
            matches!(model.remote.as_ref().unwrap().status, crate::remote::RemoteStatus::Synced),
            "a pull started while the device was building"
        );
        model.build_state = WorkspaceBuildState::Failed("stopped".into());
        model.pull_remote_if_stale();
        assert!(matches!(model.remote.as_ref().unwrap().status, crate::remote::RemoteStatus::Syncing));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn r6_56_finish_activate_detects_disk_change_during_first_activation() {
        let root = temp_dir("r6-56");
        let ch = root.join("ch.tex");
        std::fs::write(&ch, "OLD chapter\n").unwrap();

        let mut model = WorkspaceModel::new();
        model.project_url = Some(root.clone());
        model.project_files = vec![ch.clone()];
        model.activation_generation = 1;
        model.activating = Some(ch.clone());

        let file = WorkspaceModel::project_file(&ch, &root).unwrap();
        let session = model
            .registry
            .open(&root, &file, "OLD chapter\n".into(), Some(DiskContentHash::hashing("OLD chapter\n")))
            .unwrap();
        // Disk changes while activation is in flight.
        std::fs::write(&ch, "NEW chapter\n").unwrap();

        let activated = ActivatedDocument {
            url: ch.clone(),
            session,
            resolution: (Ok(None), Default::default()),
            bibliography: None,
            label_scan: HashMap::new(),
            resolver: TeXProjectResolver::new(),
            built_pdf: None,
        };
        let _ = model.finish_activate(1, root.clone(), Ok(activated));
        let snap = model.document_snapshot.as_ref().unwrap();
        assert_eq!(snap.text.as_str(), "NEW chapter\n");
        assert_eq!(snap.save_state, DocumentSaveState::Clean);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn r6_66_documentclass_in_listing_is_not_main() {
        let root = temp_dir("r6-66");
        let howto = root.join("howto.tex");
        std::fs::write(
            &howto,
            "\\section{Example}\n\\begin{lstlisting}\n\\documentclass{article}\n\\end{lstlisting}\n",
        )
        .unwrap();
        let mut resolver = TeXProjectResolver::new();
        assert!(!resolver.is_main(&howto));
        assert_eq!(resolver.resolve(Some(&howto), &[howto.clone()], None), Ok(None));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn r6_67_and_r6b_05_git_error_shown_locally_and_operation_error_survives_refresh() {
        let mut model = WorkspaceModel::new();
        let cleared = model.apply_git_refreshed(&Err("unsafe repository".into()));
        assert!(cleared);
        assert_eq!(model.git_error.as_deref(), Some("unsafe repository"));

        // A subsequent successful refresh clears the transient refresh error.
        let _ = model.apply_git_refreshed(&Ok(None));
        assert_eq!(model.git_error, None);

        // An operation error (push/pull failure) survives a subsequent successful refresh.
        model.git_error = Some("push rejected: no upstream".into());
        let _ = model.apply_git_refreshed(&Ok(None));
        assert_eq!(model.git_error.as_deref(), Some("push rejected: no upstream"));
    }

    #[test]
    fn r6_70_append_todo_preserves_crlf() {
        let root = temp_dir("r6-70");
        let main = root.join("main.tex");
        std::fs::write(&main, "\\documentclass{article}\r\n\\begin{document}\r\n\\end{document}\r\n").unwrap();

        let mut model = WorkspaceModel::new();
        model.project_url = Some(root.clone());
        model.project_files = vec![main.clone()];
        model.pinned_build_target = Some(main.clone());

        assert_eq!(model.append_todo_to_target(), TodoEditOutcome::Saved);
        let written = std::fs::read_to_string(&main).unwrap();
        assert!(written.ends_with("% TODO: \r\n"), "{written:?}");
        assert!(!written.replace("\r\n", "").contains('\n'), "bare LF found in {written:?}");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn r6_74_close_clears_active_document_and_snapshot() {
        let root = temp_dir("r6-74");
        let main = root.join("main.tex");
        std::fs::write(&main, "x\n").unwrap();

        let mut model = WorkspaceModel::new();
        model.project_url = Some(root.clone());
        model.project_files = vec![main.clone()];
        let session = open_session(&mut model, &root, "main.tex", "x\n");
        model.active_document_url = Some(main.clone());
        model.document_snapshot = Some(session.snapshot());

        model.close();
        assert!(model.active_document_url.is_none());
        assert!(model.document_snapshot.is_none());
        assert!(!model.can_save());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn r6b_14_dirty_bib_session_stays_visible_when_switching_to_tex() {
        let root = temp_dir("r6b-14");
        let main = root.join("main.tex");
        let refs = root.join("refs.bib");
        std::fs::write(&main, "\\documentclass{article}\n\\bibliography{refs}\n").unwrap();
        std::fs::write(&refs, "@article{old, title={T}}\n").unwrap();

        let mut model = WorkspaceModel::new();
        model.project_url = Some(root.clone());
        model.project_files = vec![main.clone(), refs.clone()];
        model.pinned_build_target = Some(main.clone());
        let main_s = open_session(&mut model, &root, "main.tex", "\\documentclass{article}\n\\bibliography{refs}\n");
        let refs_s = open_session(&mut model, &root, "refs.bib", "@article{old, title={T}}\n");
        let _ = refs_s
            .apply(DocumentMutation::ReplaceText("@article{new, title={T}}\n".into()), 0)
            .unwrap();

        // Active document is main.tex while refs.bib has unsaved edits.
        model.active_document_url = Some(main.clone());
        model.document_snapshot = Some(main_s.snapshot());
        model.refresh_structure();

        assert!(model.citation_keys.contains("new"), "expected new key, got {:?}", model.citation_keys);
        assert!(!model.citation_keys.contains("old"), "stale key should be replaced");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn r6b_15_process_disk_change_evicts_bib_and_todo_caches_even_with_same_mtime() {
        let root = temp_dir("r6b-15");
        let main = root.join("main.tex");
        let ch = root.join("ch.tex");
        let refs = root.join("refs.bib");
        std::fs::write(&main, "\\documentclass{article}\n\\input{ch}\n\\bibliography{refs}\n").unwrap();
        std::fs::write(&ch, "% TODO: old\n").unwrap();
        std::fs::write(&refs, "@article{old, title={T}}\n").unwrap();

        let mut model = WorkspaceModel::new();
        model.project_url = Some(root.clone());
        model.project_files = vec![ch.clone(), main.clone(), refs.clone()];
        model.pinned_build_target = Some(main.clone());
        let main_s = open_session(&mut model, &root, "main.tex", "\\documentclass{article}\n\\input{ch}\n\\bibliography{refs}\n");
        model.active_document_url = Some(main.clone());
        model.document_snapshot = Some(main_s.snapshot());
        model.refresh_structure();
        assert!(model.citation_keys.contains("old"));
        assert_eq!(model.todo_items.iter().map(|t| t.text.as_str()).collect::<Vec<_>>(), ["old"]);

        // Same-length rewrite (even if mtime stays identical).
        std::fs::write(&ch, "% TODO: two\n").unwrap();
        std::fs::write(&refs, "@article{two, title={T}}\n").unwrap();
        model.process_disk_change(&ch);
        model.process_disk_change(&refs);
        model.refresh_structure();

        assert!(model.citation_keys.contains("two"), "bib cache should have evicted: {:?}", model.citation_keys);
        assert_eq!(model.todo_items.iter().map(|t| t.text.as_str()).collect::<Vec<_>>(), ["two"]);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn r6b_16_markdown_word_count_splits_on_cr() {
        let root = temp_dir("r6b-16");
        let md = root.join("notes.md");
        let text = "alpha\rbeta\r\ngamma\tdelta epsilon";
        std::fs::write(&md, text).unwrap();

        let mut model = WorkspaceModel::new();
        model.project_url = Some(root.clone());
        model.project_files = vec![md.clone()];
        let s = open_session(&mut model, &root, "notes.md", text);
        model.active_document_url = Some(md);
        model.document_snapshot = Some(s.snapshot());
        model.refresh_structure();

        assert_eq!(model.word_count(), 5);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn r6b_21_substitute_placeholders_for_source_uses_explicit_source() {
        let cmd = WorkspaceModel::substitute_placeholders_for_source(
            "A.tex",
            "pdflatex {file} {filename}",
            "",
            "/bin/sh",
            false,
        );
        assert_eq!(cmd, "pdflatex A.tex A");
    }

    /// R17W-10: a placeholder inside the template's own quotes stays one argument with the rest.
    #[test]
    fn r17w10_placeholders_fit_inside_the_templates_own_quotes() {
        let line = |shell: &str, source: &str, template: &str| {
            WorkspaceModel::substitute_placeholders_for_source(source, template, "", shell, true)
        };
        assert_eq!(line("cmd.exe", "my draft/main.tex", "x \"{outdir}/main.pdf\""), "x \"my draft/main.pdf\"");
        assert_eq!(line("cmd.exe", "my draft/main.tex", "x \"%A%/{outdir}\" \"{file}\""), "x \"%A%/my draft\" \"my draft/main.tex\"");
        assert_eq!(line("cmd.exe", "my draft/main.tex", "cmd /c \"latexmk \"{file}\"\""), "cmd /c \"latexmk \"my draft/main.tex\"\"");
        assert_eq!(
            line("cmd.exe", "my draft/main.tex", "cmd /c \"latexmk -outdir={outdir} -x=\"{outdir}\" {file}\" \"{outdir}/a\""),
            "cmd /c \"latexmk -outdir=\"my draft\" -x=\"my draft\" \"my draft/main.tex\"\" \"my draft/a\""
        );
        assert_eq!(line("pwsh.exe", "my draft/main.tex", "pwsh -c \"P {file}\""), "pwsh -c \"P 'my draft/main.tex'\"");
        let expected_pdflatex = if cfg!(windows) {
            "latexmk -pdflatex=\"pdflatex %O \\\"my draft/main.tex\\\"\" -c \"\"'my draft'\"/a\""
        } else {
            "latexmk -pdflatex=\"pdflatex %O 'my draft/main.tex'\" -c \"\"'my draft'\"/a\""
        };
        assert_eq!(line("/bin/sh", "my draft/main.tex", "latexmk -pdflatex=\"pdflatex %O {file}\" -c \"{outdir}/a\""), expected_pdflatex);
        assert_eq!(line("pwsh.exe", "my draft/main.tex", "x \"$(Split-Path {file})/{outdir}\""), "x \"$(Split-Path 'my draft/main.tex')/my draft\"");
        assert_eq!(line("/bin/sh", "my draft/main.tex", "\"`cat {file}`/{outdir}\""), "\"`cat 'my draft/main.tex'`/\"'my draft'\"\"");
        assert_eq!(line("pwsh.exe", "a $b/main.tex", "x \"$env:A/{outdir}\" '{outdir}/y'"), "x \"$env:A/a `$b\" 'a $b/y'");
        // A command string for a second shell keeps the value's own quotes.
        #[cfg(unix)]
        for template in ["/bin/sh -c \"printf '%s|' {file} {outdir}\"", "eval \"printf '%s|' {file}\" \"{outdir}\"", "sh -ec \"printf '%s|' '{outdir}/main.tex'\" ; printf '%s|' \"{outdir}\""] {
            let command = line("/bin/sh", "my draft/main.tex", template);
            let output = std::process::Command::new("/bin/sh").args(["-c", &command]).output().unwrap();
            let output = String::from_utf8(output.stdout).unwrap();
            assert!(output.starts_with("my draft/main.tex|"), "{command}: {output}");
        }
        #[cfg(unix)]
        for (source, folder) in [("plain/main.tex", "plain"), ("it's $A `b`/main.tex", "it's $A `b`")] {
            for (template, expected) in [
                ("\"{outdir}/main.pdf\"", format!("{folder}/main.pdf|")),
                ("'{outdir}/main.pdf' \"{filename}.pdf\"", format!("{folder}/main.pdf|{folder}/main.pdf|")),
                ("\"$A/{outdir}\" {outdir} \"a \\\" {file}\"", format!("set/{folder}|{folder}|a \" {folder}/main.tex|")),
                ("\"$(echo \"{outdir}\")/a\" \"{outdir}\"", format!("{folder}/a|{folder}|")),
                ("\"$(echo {file})/{outdir}\"", format!("{folder}/main.tex/{folder}|")),
                ("\"$( (echo {outdir}) )/{outdir}\" \"\\$({outdir})\"", format!("{folder}/{folder}|$({folder})|")),
            ] {
                let command = line("/bin/sh", source, &format!("printf '%s|' {template}"));
                let output = std::process::Command::new("/bin/sh").args(["-c", &command]).env("A", "set").output().unwrap();
                assert_eq!(String::from_utf8(output.stdout).unwrap(), expected, "{command}");
            }
        }
    }

    /// The lines `template` prints, one for each argument, run by a real `shell`.
    #[cfg(unix)]
    fn live_arguments(shell: &str, source: &str, out_dir: &str, template: &str) -> Vec<String> {
        let command = WorkspaceModel::substitute_placeholders_for_source(source, template, out_dir, shell, true);
        // Several tests run this at once: the time alone may name one folder twice.
        static CALLS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let call = CALLS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let folder = temp_dir(&format!("live-arguments-{call}"));
        let output = std::process::Command::new(shell)
            .args(["-c", &command])
            .current_dir(&folder)
            .output()
            .unwrap();
        assert!(output.status.success() && output.stderr.is_empty(), "{command}: {}", String::from_utf8_lossy(&output.stderr));
        std::fs::remove_dir(&folder).unwrap_or_else(|error| panic!("a name ran as code: {command}: {error}"));
        String::from_utf8(output.stdout).unwrap().lines().map(str::to_string).collect()
    }

    /// Shells on this machine: `/bin/sh` is dash on Debian and bash elsewhere.
    #[cfg(unix)]
    const REAL_SHELLS: [&str; 2] = ["/bin/sh", "/bin/bash"];

    /// A name reaches the compiler as one argument however the template
    /// quotes it for the shell inside, and never runs as code.
    #[cfg(unix)]
    #[test]
    fn a_nested_shell_gets_each_name_as_one_argument() {
        let names = [
            "main", "my paper", "it's", "a $HOME", "a `touch ran`", "a $(touch ran)", "say \"hi\"", "a; touch ran; b",
            "a'; touch ran; '", "a\"; touch ran; \"", "a'\"'; touch ran; '\"'", "a\\", "a\\' b", "a & b | c > ran", "(논문) [1] *", "'\\''",
        ];
        for shell in REAL_SHELLS {
            for name in names {
                let (file, folder) = (format!("my dir/{name}.tex"), format!(".pitex-live/{name}"));
                let both = vec![folder.clone(), file.clone()];
                let print = "printf '%s\\n'";
                for template in [
                    r#"SHELL -c "printf %s\\\\n {outdir} {file}""#,
                    "SHELL -c 'printf %s\\\\n {outdir} {file}'",
                    "SHELL -c 'printf \"%s\\n\" \"{outdir}\" \"{file}\"'",
                    "SHELL -c 'printf \"%s\\n\" '\\''{outdir}'\\'' '\"'\"'{file}'\"'\"''",
                    "SHELL -c \"printf '%s\\n' '{outdir}' '{file}'\"",
                    "SHELL -c \"printf '%s\\n' \\\"{outdir}\\\" \\\"{file}\\\"\"",
                    "\"SHELL\" -ec 'printf \"%s\\n\" {outdir} {file}'",
                    "'SHELL' -ec \"printf '%s\\n' {outdir} {file}\"",
                    "env A=1 \"SHELL\" -c \"printf '%s\\n' {outdir} {file}\"",
                    "true && A=1 \"SHELL\" -c \"printf '%s\\n' {outdir} {file}\"",
                    "SHELL -c 'SHELL -c \"printf %s\\\\\\\\n {outdir} {file}\"'",
                    "SHELL -c \"SHELL -c 'printf \\\"%s\\n\\\" {outdir} {file}'\"",
                    "SHELL -c \"SHELL -c \\\"printf '%s\\n' {outdir} \\\\\\\"{file}\\\\\\\"\\\"\"",
                    "eval 'printf \"%s\\n\" {outdir} {file}'",
                    "eval \"printf '%s\\n' {outdir} {file}\"",
                    "SHELL -c 'printf \"%s\\n\" \"$(printf %s {outdir})\" {file}'",
                    "SHELL -c 'printf \"%s\\n\" \"`printf %s {outdir}`\" {file}'",
                    "SHELL -c \"printf '%s\\n' \\\"\\$(printf %s {outdir})\\\" {file}\"",
                    "SHELL -c 'printf \"%s\\n\" {outdir}'; printf '%s\\n' \"{file}\"",
                    "printf '%s\\n' \"$(printf %s \"{outdir}\")\" \"`printf %s {file}`\"",
                    "SHELL -c 'printf \"%s\\n\" \"$1\" {file}' x {outdir}",
                    "SHELL -o errexit -c 'printf \"%s\\n\" {outdir} {file}'",
                ] {
                    let template = template.replace("SHELL", shell);
                    assert_eq!(live_arguments(shell, &file, &folder, &template), both, "{shell} {template}");
                }
                // Parts of a word, inside the inner shell's own quotes.
                let template = format!("{shell} -c '{} \"{{outdir}}/a.pdf\" x={{filename}}'", print.replace('\'', "\""));
                assert_eq!(
                    live_arguments(shell, &file, &folder, &template),
                    [format!("{folder}/a.pdf"), format!("x=my dir/{name}")],
                    "{shell} {template}"
                );
            }
        }
    }

    /// The outer shell runs a `$(…)` of its double quotes itself, and its text is the inner shell's code.
    #[cfg(unix)]
    #[test]
    fn a_substitution_inside_a_command_string_belongs_to_the_shell_that_runs_it() {
        for shell in REAL_SHELLS {
            for name in ["my paper", "it's", "a $HOME `b`"] {
                let template = format!("{shell} -c \"printf '%s\\n' $(printf '%s|' {{file}} | wc -l) '$(printf %s {{file}} | wc -c)' {{outdir}}\"");
                let file = format!("{name}.tex");
                assert_eq!(live_arguments(shell, &file, name, &template), ["0", &file.len().to_string(), name], "{template}");
                let template = format!("{shell} -c \"printf '%s\\n' `printf %s {{file}} | wc -c` {{outdir}}\"");
                assert_eq!(live_arguments(shell, &file, name, &template), [&file.len().to_string(), name], "{template}");
            }
        }
    }

    /// Only the shell a command starts opens a command string.
    #[cfg(unix)]
    #[test]
    fn a_shell_named_elsewhere_does_not_change_the_quoting() {
        for shell in REAL_SHELLS {
            for (template, expected) in [
                ("printf '%s\\n' \"bash\" -c \"{outdir}/a\"", vec!["bash", "-c", "my dir/a"]),
                ("printf '%s\\n' '/bin/bash' -c '{outdir}/a'", vec!["/bin/bash", "-c", "my dir/a"]),
                ("\"bash\" -c true; printf '%s\\n' -c \"{outdir}/a\"", vec!["-c", "my dir/a"]),
                ("printf '%s\\n' \"a bash\" -c \"{outdir}/a\" '{outdir}/b'", vec!["a bash", "-c", "my dir/a", "my dir/b"]),
            ] {
                assert_eq!(live_arguments(shell, "my dir/main.tex", "my dir", template), expected, "{template}");
            }
        }
        let script = WorkspaceModel::substitute_placeholders_for_source("a.tex", "\"bash\" build.sh -c \"{outdir}/a\"", "my dir", "/bin/sh", true);
        assert_eq!(script, "\"bash\" build.sh -c \"\"'my dir'\"/a\"");
    }

    /// A bare shell name counts wherever it stands: missing one would run a file name as code.
    #[cfg(unix)]
    #[test]
    fn a_bare_shell_name_before_other_words_still_opens_a_command_string() {
        let run = "() { while [ $# -gt 0 ]; do case $1 in --entrypoint) p=$2; shift 2;; image) shift; break;; *) shift;; esac; done; \"$p\" \"$@\"; }";
        for shell in REAL_SHELLS {
            for name in ["my paper", "a; touch ran; b", "it's $(touch ran)"] {
                let (file, folder) = (format!("{name}.tex"), format!(".pitex-live/{name}"));
                for start in [
                    &format!("docker{run}\ndocker run --rm --entrypoint sh image -c"),
                    "bash $UNSET_OPTIONS -c",
                    "\"bash\" $UNSET_OPTIONS -c",
                    "bash 2>&1 -c",
                    "bash \\\n -c",
                    "\"bash\" \\\n -c \\\n",
                    &format!("X=/bin\ndocker{run}\ndocker run --rm --entrypoint \"$X\"/bash image -c"),
                    "X=/bin\n\"$X\"/bash 2>&1 -c",
                ] {
                    let template = format!("{start} \"printf '%s\\n' {{outdir}} {{file}}\"");
                    assert_eq!(live_arguments(shell, &file, &folder, &template), [folder.as_str(), &file], "{shell} {template}");
                }
            }
        }
    }

    /// The single quotes of another program's argument are the outer shell's.
    #[cfg(unix)]
    #[test]
    fn a_shell_in_an_earlier_command_leaves_a_single_quoted_argument_alone() {
        let line = |template: &str| WorkspaceModel::substitute_placeholders_for_source("main.tex", template, "out", "/bin/sh", true);
        assert_eq!(line(r#"bash pre.sh && python3 -c 'print("{file}")'"#), r#"bash pre.sh && python3 -c 'print("'main.tex'")'"#);
        for shell in REAL_SHELLS {
            let template = r#"bash -c true && printf '%s\n' {outdir} && bash 2>&1 -c 'printf "%s\n" {file}'"#;
            assert_eq!(live_arguments(shell, "my paper.tex", "my dir", template), ["my dir", "my paper.tex"], "{shell}");
        }
    }

    /// cmd.exe knows only `"`, also in a string that another shell reads first.
    #[test]
    fn a_string_for_cmd_gets_the_quotes_of_cmd() {
        let line = |shell: &str, source: &str, template: &str, quoted: bool| {
            WorkspaceModel::substitute_placeholders_for_source(source, template, "my dir", shell, quoted)
        };
        for shell in ["pwsh", "powershell.exe", "wsl.exe"] {
            for quoted in [true, false] {
                assert_eq!(
                    line(shell, "my paper.tex", "cmd /c 'latexmk -outdir=\"{outdir}\" \"{file}\"'", quoted),
                    "cmd /c 'latexmk -outdir=\"my dir\" \"my paper.tex\"'"
                );
            }
            assert_eq!(line(shell, "R & P.tex", "cmd /c 'latexmk {file}'", true), "cmd /c 'latexmk \"R & P.tex\"'");
            assert_eq!(line(shell, "논문.tex", "cmd.exe /c 'latexmk {file}'", true), "cmd.exe /c 'latexmk 논문.tex'");
        }
        assert_eq!(line("pwsh", "it's (1).tex", "cmd /c 'latexmk {file}'", true), "cmd /c 'latexmk \"it''s (1).tex\"'");
        assert_eq!(line("pwsh", "my paper.tex", "cmd /c \"latexmk {file}\"", true), "cmd /c \"latexmk `\"my paper.tex`\"\"");
        // The nearest shell is the one that reads the string.
        assert_eq!(line("pwsh", "my paper.tex", "cmd /c dir; bash -c \"latexmk {file}\"", true), "cmd /c dir; bash -c \"latexmk 'my paper.tex'\"");
        // latexmk runs its own commands with cmd.exe on Windows and with sh elsewhere.
        let template = "latexmk -pdflatex='pdflatex -output-directory=\"{outdir}\" %O %S'";
        for (shell, posix) in [("pwsh", "''my dir''"), (r"C:\Git\bin\bash.exe", "'\\''my dir'\\''")] {
            let value = if cfg!(windows) { "\"my dir\"" } else { posix };
            assert_eq!(line(shell, "a.tex", template, true), template.replace("\"{outdir}\"", value), "{shell}");
        }
    }

    /// Git Bash from PowerShell, by a bare name and by a quoted path.
    #[test]
    fn a_quoted_shell_path_gets_the_quoting_of_a_bare_name() {
        let line = |shell: &str, source: &str, template: &str| {
            WorkspaceModel::substitute_placeholders_for_source(source, template, ".pitex-live/my paper", shell, true)
        };
        for (shell, program) in [
            ("powershell.exe", "bash"),
            ("powershell.exe", r#"& "C:\Program Files\Git\bin\bash.exe""#),
            ("pwsh", r"& 'C:\Program Files\Git\bin\bash.exe'"),
            ("bash", r#""/c/Program Files/Git/bin/bash.exe""#),
            ("bash", r"/c/Program\ Files/Git/bin/bash.exe"),
        ] {
            assert_eq!(
                line(shell, "my paper.tex", &format!("{program} -lc \"latexmk -outdir={{outdir}} {{file}}\"")),
                format!("{program} -lc \"latexmk -outdir='.pitex-live/my paper' 'my paper.tex'\"")
            );
            let quote = if shell == "bash" { "'\\''" } else { "''" };
            assert_eq!(
                line(shell, "my paper.tex", &format!("{program} -lc 'latexmk {{file}}'")),
                format!("{program} -lc 'latexmk {quote}my paper.tex{quote}'")
            );
        }
        // PowerShell reads its own string first, then Bash.
        assert_eq!(line("pwsh", "it's $(x).tex", "bash -c \"latexmk {file}\""), "bash -c \"latexmk 'it'\\''s `$(x).tex'\"");
        assert_eq!(line("pwsh", "it's.tex", "pwsh -c 'P {file}'"), "pwsh -c 'P ''it''''s.tex'''");
        // cmd.exe keeps its one way to quote.
        assert_eq!(line("cmd.exe", "my paper.tex", r#""C:\Git\bin\bash.exe" -lc "latexmk {file}""#), r#""C:\Git\bin\bash.exe" -lc "latexmk my paper.tex""#);
        assert_eq!(line("cmd.exe", "my paper.tex", "bash -c 'latexmk {file}'"), "bash -c 'latexmk \"my paper.tex\"'");
    }

    /// A manual command keeps `{file}` verbatim; `{outdir}` is quoted in every mode.
    #[test]
    fn a_manual_command_string_keeps_the_file_name_as_it_is() {
        let line = |template: &str| WorkspaceModel::substitute_placeholders_for_source("my dir/a b.tex", template, "", "/bin/sh", false);
        assert_eq!(line("bash -c 'latexmk {file}'"), "bash -c 'latexmk my dir/a b.tex'");
        assert_eq!(line("bash -c 'latexmk \"{file}\"'"), "bash -c 'latexmk \"my dir/a b.tex\"'");
        assert_eq!(line("bash -c \"latexmk '{file}'\""), "bash -c \"latexmk 'my dir/a b.tex'\"");
        assert_eq!(line("bash -c \"latexmk {filename}\""), "bash -c \"latexmk my dir/a b\"");
        assert_eq!(line("bash -c 'cd {outdir}'"), "bash -c 'cd '\\''my dir'\\'''");
    }

    #[test]
    fn r6b_39_activate_document_retires_in_flight_inverse_synctex() {
        let root = temp_dir("r6b-39");
        let a = root.join("a.tex");
        let b = root.join("b.tex");
        std::fs::write(&a, "a\n").unwrap();
        std::fs::write(&b, "b\n").unwrap();

        let mut model = WorkspaceModel::new();
        model.project_url = Some(root.clone());
        model.project_files = vec![a.clone(), b.clone()];
        model.latest_built_pdf_name = Some("main.pdf".into());
        model.active_document_url = Some(a.clone());

        let req = model.synctex_query_seq.get().wrapping_add(1);
        model.synctex_query_seq.set(req);
        let pdf = root.join("main.pdf");
        assert!(model.query_response_current(req, &root, &pdf));

        let (tx, _rx) = mpsc::channel();
        model.activate_document(b, tx);
        assert!(!model.query_response_current(req, &root, &pdf), "tab switch must retire in-flight inverse query");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn r6b_40_rewrite_closed_file_cancellable_stops_when_cancelled() {
        let root = temp_dir("r6b-40");
        let ch = root.join("ch.tex");
        std::fs::write(&ch, "before\n").unwrap();
        let registry = DocumentSessionRegistry::new();
        let cancel = AtomicBool::new(false);

        let done = WorkspaceModel::rewrite_closed_file_cancellable(
            &root,
            &ch,
            &registry,
            Some(&cancel),
            |_| {
                cancel.store(true, std::sync::atomic::Ordering::Release);
                Rewrite::Write("after\n".into(), 1)
            },
        );
        assert_eq!(done.files, 0);
        assert_eq!(std::fs::read_to_string(&ch).unwrap(), "before\n");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn r6b_59_exact_equation_profile_applies_magic_comment() {
        let root = temp_dir("r6b-59");
        let main = root.join("main.tex");
        std::fs::write(&main, "% !TeX program = xelatex\n\\documentclass{article}\n").unwrap();

        let mut model = WorkspaceModel::new();
        model.project_url = Some(root.clone());
        model.project_files = vec![main.clone()];
        model.pinned_build_target = Some(main.clone());
        model.build_command_text = "latexmk -pdf -interaction=nonstopmode -synctex=1 {file}".into();

        let store = SettingsStore::new(crate::settings::Preferences::standard());
        let profile = model.exact_equation_profile(&store).expect("profile");
        assert_eq!(profile.engine, build_core::equation_exact::ExactEquationEngine::XeLaTeX);

        // A custom command is built with the engine it names, whatever the
        // leftover comment says.
        std::fs::write(&main, "% !TeX program = pdflatex\n\\documentclass{article}\n").unwrap();
        model.build_command_text = "xelatex -interaction=nonstopmode {file}".into();
        let profile = model.exact_equation_profile(&store).expect("profile");
        assert_eq!(profile.engine, build_core::equation_exact::ExactEquationEngine::XeLaTeX);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn r14l07_circular_subimport_terminates_without_hanging() {
        let root = temp_dir("r14l07-subimport");
        std::fs::create_dir_all(root.join("parts")).unwrap();
        std::fs::write(
            root.join("main.tex"),
            "\\documentclass{article}\n\\usepackage{import}\n\\begin{document}\\import{parts/}{a}\\end{document}\n",
        )
        .unwrap();
        std::fs::write(root.join("parts/a.tex"), "\\subimport{parts/}{a}\n").unwrap();
        let mut resolver = TeXProjectResolver::new();
        let deps = resolver.dependencies(&root.join("main.tex"));
        assert!(deps.contains(&standardize(root.join("main.tex"))));
        assert!(deps.contains(&standardize(root.join("parts/a.tex"))));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn r14l08_exact_equation_profile_gates_shell_escape_on_acknowledgement() {
        use build_core::equation_exact::ExactEquationShellEscape;
        let root = temp_dir("r14l08-eq-shell");
        let main = root.join("main.tex");
        std::fs::write(&main, "% !TEX options = --shell-escape\n\\documentclass{article}\n").unwrap();

        let mut store = SettingsStore::new(crate::settings::Preferences::standard());
        store.settings.build.custom_shell_acknowledged = false;
        let mut model = WorkspaceModel::new();
        model.pinned_build_target = Some(main.clone());
        model.build_command_text = "pdflatex -shell-escape {file}".into();
        let unack = model.exact_equation_profile(&store).expect("custom profile");
        assert_eq!(
            unack.shell_escape,
            ExactEquationShellEscape::Disabled,
            "unacknowledged custom -shell-escape must not enable shell escape"
        );

        store.settings.build.custom_shell_acknowledged = true;
        let ack_custom = model.exact_equation_profile(&store).expect("custom profile ack");
        assert_eq!(ack_custom.shell_escape, ExactEquationShellEscape::Enabled);

        model.build_command_text = "pdflatex -interaction=nonstopmode -synctex=1 {file}".into();
        let ack_preset = model.exact_equation_profile(&store).expect("preset profile ack");
        assert_eq!(
            ack_preset.shell_escape,
            ExactEquationShellEscape::Enabled,
            "acknowledged preset + magic --shell-escape must enable shell escape"
        );

        store.settings.build.custom_shell_acknowledged = false;
        let unack_preset = model.exact_equation_profile(&store).expect("preset profile unack");
        assert_ne!(unack_preset.shell_escape, ExactEquationShellEscape::Enabled);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn r14l09_clean_removes_live_dir_and_allows_sibling_or_edited_bib() {
        use gtk4::glib::{compute_checksum_for_data, ChecksumType};
        let root = temp_dir("r14l09-clean");
        std::fs::create_dir_all(root.join("paper")).unwrap();
        std::fs::create_dir_all(root.join("shared")).unwrap();
        std::fs::create_dir_all(root.join(".pitex-live/paper/main")).unwrap();
        std::fs::write(root.join("paper/main.tex"), "\\documentclass{article}\n").unwrap();
        std::fs::write(root.join("shared/REFS.BIB"), "@book{s, title={Initial}}\n").unwrap();
        let bbl_bytes = b"\\begin{thebibliography}{1}\\bibitem{s} S.\\end{thebibliography}\n";
        let bbl_path = root.join("paper/main.bbl");
        std::fs::write(&bbl_path, bbl_bytes).unwrap();
        std::fs::write(root.join("paper/main.blg"), "This is BibTeX\n").unwrap();
        std::fs::write(root.join(".pitex-live/paper/main/main.bbl"), "stale live bbl\n").unwrap();
        let bbl_md5 = compute_checksum_for_data(ChecksumType::Md5, bbl_bytes).unwrap();
        let fdb = format!(
            "[\"bibtex main\"] 100 \"main.bbl\" 0\n  \"../shared/REFS.BIB\" 100 24 deadbeef \"\"\n  \"main.bbl\" 100 {} {} \"bibtex main\"\n",
            bbl_bytes.len(),
            bbl_md5.as_str()
        );
        std::fs::write(root.join("paper/main.fdb_latexmk"), &fdb).unwrap();

        // Sibling ../shared/REFS.BIB (uppercase .BIB + edited content with different MD5) still proves generated bbl.
        assert!(generated_bibliography(&root, &bbl_path));

        // Hand-edited main.bbl (MD5 mismatch) is preserved.
        std::fs::write(&bbl_path, b"hand edited bbl\n").unwrap();
        assert!(!generated_bibliography(&root, &bbl_path));

        // Restore generated bbl; clean_build_artifacts removes both paper/main.bbl and .pitex-live/paper/main/.
        std::fs::write(&bbl_path, bbl_bytes).unwrap();
        std::fs::write(root.join("paper/main.blg"), "This is BibTeX\n").unwrap();
        let mut model = WorkspaceModel::new();
        model.project_url = Some(root.clone());
        model.project_files = vec![root.join("paper/main.tex"), root.join("shared/REFS.BIB")];
        model.pinned_build_target = Some(root.join("paper/main.tex"));
        model.clean_build_artifacts().unwrap();
        assert!(!bbl_path.exists(), "generated bbl with sibling/edited .bib must be cleaned");
        assert!(
            !root.join(".pitex-live/paper/main").exists(),
            "Clean must remove .pitex-live/<stem>/"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn r14_win_shell_quote_powershell_and_cmd_percent() {
        let ps = WorkspaceModel::shell_quote("pwsh.exe", "Alice's paper.tex");
        assert_eq!(ps, "'Alice''s paper.tex'", "PowerShell received POSIX quote syntax: {ps}");
        let ps_quoted = WorkspaceModel::shell_quote(
            r#""C:\Program Files\PowerShell\7\pwsh.exe" -NoLogo"#,
            "O\u{2019}Brien's.tex",
        );
        assert_eq!(ps_quoted, "'O\u{2019}\u{2019}Brien''s.tex'");
        let cmd = WorkspaceModel::shell_quote("cmd.exe", "100%TEMP%.tex");
        assert_ne!(cmd, "100%TEMP%.tex", "cmd.exe treated % as SAFE without escaping");
        assert!(!cmd.contains("%TEMP%"), "cmd.exe left unescaped %TEMP%: {cmd}");
        assert_eq!(WorkspaceModel::shell_quote("/bin/sh", "50%.tex"), "50%.tex");
    }

    #[test]
    fn r14w14_case_differing_session_lookup_and_adopt_moved_paths() {
        let root = temp_dir("r14w14-case");
        std::fs::create_dir_all(root.join("chapters")).unwrap();
        let ch = root.join("chapters/intro.tex");
        std::fs::write(&ch, "orig\n").unwrap();
        let mut model = WorkspaceModel::new();
        model.project_url = Some(root.clone());
        model.project_files = vec![ch.clone()];
        let session = open_session(&mut model, &root, "chapters/intro.tex", "orig\n");
        model.open_documents = vec![ch.clone()];
        model.active_document_url = Some(ch.clone());
        model.document_snapshot = Some(session.snapshot());
        model.collapsed_project_dirs.insert("chapters".into());

        // Raw moves preserve the old folder spelling even if the directory already moved.
        std::fs::rename(root.join("chapters"), root.join("Chapters")).unwrap();
        let moved = model.adopt_moved_paths(&[(root.join("chapters"), root.join("Chapters"))]);
        assert!(moved);
        assert!(
            model.collapsed_project_dirs.contains("Chapters")
                && !model.collapsed_project_dirs.contains("chapters"),
            "collapsed_project_dirs did not remap raw folder move: {:?}",
            model.collapsed_project_dirs
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn r14w24_remote_offline_preserved_across_push_resolve_and_empty_open() {
        let root = temp_dir("r14w24-offline");
        let conn = remote_core::SshConnection::new("lab", "host.test", None, None, None);
        let mirror = remote_core::RemoteMirror::prepare(
            remote_core::RemoteProject::new(conn, "/remote/paper"),
            &root.join("store"),
        )
        .unwrap();
        let mirror_dir = mirror.directory.clone();
        let mut ws = crate::remote::RemoteWorkspace::new(mirror);
        let mut partial = remote_core::SyncReport::default();
        partial.failed.push("main.tex".into());
        ws.note_pull(&partial);
        let mut model = WorkspaceModel::new();
        model.remote = Some(ws);

        // Intervening push or conflict resolve must preserve Offline(reason) while last_pull is None.
        model.remote.as_mut().unwrap().status = crate::remote::RemoteStatus::Syncing;
        model.apply_remote_push(&mirror_dir, Ok(Vec::new()));
        assert!(
            matches!(model.remote.as_ref().unwrap().status, crate::remote::RemoteStatus::Offline(ref r) if r.contains("main.tex")),
            "{:?}",
            model.remote.as_ref().unwrap().status
        );
        assert!(model.remote_offline_reason().is_some_and(|r| r.contains("main.tex")));

        model.remote.as_mut().unwrap().status = crate::remote::RemoteStatus::Syncing;
        model.apply_remote_resolve(&mirror_dir, true, Ok(Vec::new()));
        assert!(
            matches!(model.remote.as_ref().unwrap().status, crate::remote::RemoteStatus::Offline(ref r) if r.contains("main.tex")),
            "{:?}",
            model.remote.as_ref().unwrap().status
        );

        // Clean pull clears Offline and restores Synced.
        model.apply_remote_pull(&mirror_dir, Ok(remote_core::SyncReport::default()));
        assert!(matches!(model.remote.as_ref().unwrap().status, crate::remote::RemoteStatus::Synced));
        assert!(model.remote_offline_reason().is_none());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn r14l16_save_as_validates_remote_destination_and_verifies_upload() {
        let base = temp_dir("r14l16-save-as");
        let base_canon = std::fs::canonicalize(&base).unwrap();
        let device = base_canon.join("device");
        let outside = base_canon.join("outside");
        std::fs::create_dir_all(&device).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(device.join("main.tex"), "hello\n").unwrap();
        std::fs::write(device.join("drifted.tex"), "initial\n").unwrap();

        let ssh = base_canon.join("ssh");
        crate::write_test_executable(
            &ssh,
            "#!/bin/sh\nwhile [ \"$#\" -gt 1 ]; do shift; done\nexec /bin/sh -c \"$1\"\n",
            0o700,
        );
        let conn = remote_core::SshConnection::new("lab", "host.test", None, None, None);
        let mirror = remote_core::RemoteMirror::prepare(
            remote_core::RemoteProject::new(conn.clone(), device.to_str().unwrap()),
            &base_canon.join("store"),
        )
        .unwrap();
        let mut client = remote_core::SshClient::new(conn);
        client.ssh_executable = ssh;
        client.control_directory = None;
        let sync = remote_core::RemoteSync::install(
            mirror.clone(),
            client,
            Some(std::sync::Arc::new(crate::remote::SharedGate)),
        );
        sync.pull().unwrap();

        let mirror_root = mirror.root();
        std::fs::create_dir_all(mirror_root.join("venv")).unwrap();
        std::os::unix::fs::symlink(&outside, mirror_root.join("link")).unwrap();

        let mut model = WorkspaceModel::new();
        model.project_url = Some(mirror_root.clone());
        model.project_files = vec![mirror_root.join("main.tex"), mirror_root.join("drifted.tex")];
        let mut ws = crate::remote::RemoteWorkspace::new(mirror);
        ws.note_pull(&remote_core::SyncReport::default());
        model.remote = Some(ws);
        let session = open_session(&mut model, &mirror_root, "main.tex", "initial\n");
        model.active_document_url = Some(mirror_root.join("main.tex"));
        model.document_snapshot = Some(session.snapshot());

        let (tx, _rx) = mpsc::channel();
        // Excluded folder rejected before writing.
        assert!(model.save_as(mirror_root.join("venv/new.tex"), tx.clone()).is_some());
        assert!(!mirror_root.join("venv/new.tex").exists());
        // Symlinked directory pointing outside mirror rejected before writing.
        assert!(model.save_as(mirror_root.join("link/new.tex"), tx.clone()).is_some());
        assert!(!outside.join("new.tex").exists());

        // Drifted device file where new local bytes equal manifest[path]: verify_saved_as fails cleanly.
        std::fs::write(device.join("drifted.tex"), "remote drifted\n").unwrap();
        assert!(model.save_as(mirror_root.join("drifted.tex"), tx).is_none());
        model.push_remote();
        assert!(
            matches!(model.remote.as_ref().unwrap().status, crate::remote::RemoteStatus::Offline(_)),
            "expected Offline error from verify_saved_as on drifted remote bytes, got {:?}",
            model.remote.as_ref().unwrap().status
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(unix)]
    #[test]
    fn r14w36_remove_build_outputs_path_checked_rejects_symlinks_dotdot_and_reports_errors() {
        use std::os::unix::fs::PermissionsExt;
        let base = temp_dir("r14w36-clean");
        let root = base.join("proj");
        let outside = base.join("outside");
        std::fs::create_dir_all(root.join("locked")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("main.pdf"), "outside").unwrap();
        std::fs::write(root.join("main.aux"), "aux").unwrap();
        std::fs::write(root.join("locked/main.pdf"), "locked").unwrap();
        std::os::unix::fs::symlink(&outside, root.join("linked")).unwrap();
        std::os::unix::fs::symlink(outside.join("main.pdf"), root.join("main.log")).unwrap();
        std::fs::set_permissions(root.join("locked"), std::fs::Permissions::from_mode(0o000)).unwrap();

        let targets: Vec<String> = [
            "../outside/main.pdf",
            "linked/main.pdf",
            "main.log",
            "missing.aux",
            "main.aux",
            "locked/main.pdf",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        let kept = remove_build_outputs_path_checked(&root, &targets);
        let is_root = std::fs::read_dir(root.join("locked")).is_ok();
        std::fs::set_permissions(root.join("locked"), std::fs::Permissions::from_mode(0o755)).unwrap();

        assert_eq!(std::fs::read_to_string(outside.join("main.pdf")).unwrap(), "outside");
        assert!(root.join("main.log").is_symlink());
        assert!(!root.join("main.aux").exists());
        if !is_root {
            assert_eq!(kept, vec!["locked/main.pdf".to_string()]);
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn r15l02_clean_keeps_standalone_ind_and_removes_regenerable_ind() {
        let base = temp_dir("r15l02-ind");
        std::fs::write(base.join("main.tex"), "\\documentclass{article}").unwrap();
        std::fs::write(base.join("main.ind"), "hand-edited index").unwrap();

        assert!(!has_regenerable_index(&base, "main", "ind", "ilg"));
        let targets_without = clean_targets("main", &["main.tex".into()], false, false);
        assert!(!targets_without.iter().any(|t| t == "main.ind"));

        // R16L-01: `\makeindex` writes an `.idx` even when no makeindex ran.
        std::fs::write(base.join("main.idx"), "\\indexentry{a}{1}").unwrap();
        assert!(!has_regenerable_index(&base, "main", "ind", "ilg"));
        let targets_with = clean_targets("main", &["main.tex".into()], false, true);
        assert!(targets_with.iter().any(|t| t == "main.ind"));

        std::fs::remove_file(base.join("main.idx")).unwrap();
        std::fs::write(base.join("main.ilg"), "Output written in main.ind.\nTranscript written in main.ilg.\n").unwrap();
        let set_time = |name: &str, time: std::time::SystemTime| {
            std::fs::File::options().write(true).open(base.join(name)).unwrap().set_modified(time).unwrap();
        };
        let built = std::time::SystemTime::now() - std::time::Duration::from_secs(60);
        set_time("main.ind", built);
        set_time("main.ilg", built);
        assert!(has_regenerable_index(&base, "main", "ind", "ilg"), "equal times are makeindex's own");
        // R16L-01: corrected by hand after makeindex ran.
        set_time("main.ind", built + std::time::Duration::from_secs(5));
        assert!(!has_regenerable_index(&base, "main", "ind", "ilg"));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn r16w03_an_edit_left_out_of_a_push_is_not_saved() {
        let open = || ["saved.tex", "sent.tex", "clean.tex"].map(|name| (name.to_string(), String::new())).into();
        let written = HashSet::from(["saved.tex".to_string()]);
        let mut report = remote_core::SyncReport { uploaded: vec!["sent.tex".into()], ..Default::default() };
        let mut expected: HashMap<String, String> = open();
        assert_eq!(retain_uploads_to_verify(&mut expected, &report, &written), Ok(()));
        assert!(expected.len() == 2 && !expected.contains_key("clean.tex"), "{expected:?}");
        // The second Save writes nothing, so nothing would be compared.
        report.uploaded.clear();
        report.failed = vec!["chapter.tex".into()];
        let refused = retain_uploads_to_verify(&mut open(), &report, &HashSet::new()).unwrap_err();
        assert!(refused.contains("chapter.tex was not uploaded"), "{refused}");
    }

    /// R16W-01: a folder or file opened inside an SSH mirror opens the
    /// mirror's project, so device operations reach the file on screen and
    /// not its namesake at the device's root.
    #[cfg(unix)]
    #[test]
    fn r16w01_opening_inside_a_mirror_keeps_device_paths_at_the_mirror_root() {
        let _guard = crate::TEST_ENV_LOCK.lock().unwrap();
        struct DataHome(Option<std::ffi::OsString>, PathBuf);
        impl Drop for DataHome {
            fn drop(&mut self) {
                match self.0.take() {
                    Some(value) => std::env::set_var("XDG_DATA_HOME", value),
                    None => std::env::remove_var("XDG_DATA_HOME"),
                }
                let _ = std::fs::remove_dir_all(&self.1);
            }
        }
        let base = temp_dir("r16w01-nested");
        let _data_home = DataHome(std::env::var_os("XDG_DATA_HOME"), base.clone());
        std::env::set_var("XDG_DATA_HOME", base.join("data"));
        let device = base.join("device");
        std::fs::create_dir_all(device.join("paper")).unwrap();
        let text = "\\documentclass{article}\n\\begin{document}Hi\\end{document}\n";
        for (name, text) in [("main.tex", text), ("paper/main.tex", text), ("ch.tex", "unrelated"), ("paper/ch.tex", "wanted")] {
            std::fs::write(device.join(name), text).unwrap();
        }
        let ssh = base.join("fake-ssh");
        crate::write_test_executable(
            &ssh,
            "#!/bin/sh\nfor argument do command=$argument; done\nexec /bin/sh -c \"exec $command\"\n",
            0o700,
        );
        let connection = remote_core::SshConnection::new("fixture", "local.invalid", None, None, None);
        let store = remote_core::RemoteMirror::default_store();
        assert!(store.starts_with(&base), "the real store must stay untouched: {}", store.display());
        let mirror = remote_core::RemoteMirror::prepare(
            remote_core::RemoteProject::new(connection.clone(), device.to_str().unwrap()),
            &store,
        )
        .unwrap();
        let mut client = remote_core::SshClient::new(connection);
        client.ssh_executable = ssh;
        client.control_directory = None;
        let sync = remote_core::RemoteSync::install(mirror.clone(), client, None);
        sync.pull().unwrap();

        let root = standardize(mirror.root());
        for selected in [root.join("paper"), root.join("paper/main.tex")] {
            let opened = WorkspaceModel::open_worker(std::sync::Arc::new(DocumentSessionRegistry::new()), &selected)
                .unwrap_or_else(|_| panic!("{} did not open", selected.display()));
            assert_eq!(opened.root, root, "{}", selected.display());
            assert_eq!(opened.initial_url, root.join("paper/main.tex"), "{}", selected.display());
            assert_eq!(opened.session.snapshot().path.raw_value(), "paper/main.tex");
        }

        // Save reaches the device's `paper/main.tex` and only that one.
        let mut model = WorkspaceModel::new();
        model.project_url = Some(root.clone());
        let mut workspace = crate::remote::RemoteWorkspace::new(mirror);
        workspace.note_pull(&remote_core::SyncReport::default());
        model.remote = Some(workspace);
        let edited = format!("{text}% edited\n");
        std::fs::write(root.join("paper/main.tex"), &edited).unwrap();
        open_session(&mut model, &root, "paper/main.tex", &edited);
        assert_eq!(model.save_remote_sources(None), Ok(()));
        assert_eq!(std::fs::read_to_string(device.join("paper/main.tex")).unwrap(), edited);
        assert_eq!(std::fs::read_to_string(device.join("main.tex")).unwrap(), text);

        // Rename, as the sidebar names the file.
        let shown = WorkspaceModel::relative_path(&root.join("paper/ch.tex"), &root).unwrap();
        sync.move_entry(shown.raw_value(), "paper/renamed.tex", None).unwrap();
        assert_eq!(std::fs::read_to_string(device.join("paper/renamed.tex")).unwrap(), "wanted");
        assert_eq!(std::fs::read_to_string(device.join("ch.tex")).unwrap(), "unrelated");
    }

    /// R16L-08: Save As through a link to the project's folder is a save
    /// into the project, for a new name as for an existing one.
    #[cfg(unix)]
    #[test]
    fn r16l08_save_as_through_a_folder_link_respects_a_read_only_project() {
        let base = temp_dir("r16l08-alias");
        let (root, alias) = (base.join("paper"), base.join("shortcut"));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(base.join("elsewhere")).unwrap();
        std::os::unix::fs::symlink(&root, &alias).unwrap();
        std::fs::write(root.join("main.tex"), "text\n").unwrap();
        let mut model = WorkspaceModel::new();
        model.project_url = Some(root.clone());
        let session = open_session(&mut model, &root, "main.tex", "text\n");
        model.document_snapshot = Some(session.snapshot());
        model.read_write = false;
        let (tx, _rx) = mpsc::channel();
        for name in ["main.tex", "new.tex"] {
            assert_eq!(model.save_as(alias.join(name), tx.clone()).as_deref(), Some(READ_ONLY_PROJECT), "{name}");
        }
        assert!(!root.join("new.tex").exists());
        assert_eq!(model.save_as(base.join("elsewhere/copy.tex"), tx), None, "a copy outside is allowed");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn r16l03_document_end_is_the_last_one_outside_braces() {
        fn end(source: &str) -> Option<&str> {
            TeXProjectResolver::document_end(source).map(|at| &source[at..])
        }
        assert_eq!(end("\\begin{document}a\\end{document}\nafter"), Some("\nafter"));
        assert_eq!(end("\\begin{document}\\ifx\\a\\b\\end{document}\\fi b\\end {document}after"), Some("after"));
        assert_eq!(end("\\begin{document}\\{\\end{document}after"), Some("after"));
        assert_eq!(end("\\newcommand\\stop{\\end{document}}\\begin{document}a"), None);
        assert_eq!(end("\\end{document}\\begin{document}a"), None);
        assert_eq!(end("\\begin{document}|\\end{document}| and |{|\\input{late}\\end{document}"), None, "printed by a short verb");
        assert_eq!(end("\\begin{document}\\\\end{document}a"), None, "a line break, then text");
    }

    /// R17W-03, R17L-05: the first end that surely runs, whatever follows it.
    #[test]
    fn r17w03_document_end_is_the_first_one_that_surely_runs() {
        let end = |source: &str| TeXProjectResolver::document_end(source).map(|at| source[..at].matches("\\end{document}").count());
        let old = "\n\\documentclass{article}\\begin{document}\\input{notes}\\end{document}\n";
        for (paper, first) in [
            ("\\begin{document}Public\\end{document}", 1),
            ("\\newif\\ifdraft\\ifdraft x\\fi\\begin{document}$a \\iff b$\\ifthenelse{a}{b}{c}\\end{document}", 1),
            // An end that may not run, or is printed, hides nothing after it.
            ("\\begin{document}\\ifshort\\ifdraft{\\bf D}\\fi\n\\end{document}\n\\fi rest\\end{document}", 2),
            ("\\begin{document}\\begin{code}\n\\end{document}\n\\end{code} rest\\end{document}", 2),
            ("\\begin{document}|\\end{document}| rest\\end{document}", 2),
            // A paper shown in the preamble, or a flag with a known command's name.
            ("\\begin{scontents}\n\\begin{document}\nx\n\\end{document}\n\\end{scontents}\n\\begin{document}rest\\end{document}", 2),
            ("\\newif\\ifblank\\begin{document}\\ifblank\n\\end{document}\n\\fi rest\\end{document}", 2),
            // A control word ends at a digit.
            ("\\begin{document}\\ifnum1=2\n\\end{document}\n\\fi rest\\end{document}", 2),
            ("\\begin{document}\\ifdraft\\if0 a\\else b\\fi\n\\end{document}\n\\fi rest\\end{document}", 2),
        ] {
            assert_eq!(end(&format!("{paper}{old}")), Some(first), "{paper}");
        }
        assert_eq!(end("\\begin{document}Public\\end{document}\n\\section{Unfinished"), Some(1));
    }

    #[cfg(unix)]
    #[test]
    fn r15l11_branching_cyclic_subimport_symlinks_terminate_fast() {
        let base = temp_dir("r15l11-cycle");
        let main = base.join("main.tex");
        std::os::unix::fs::symlink(".", base.join("s1")).unwrap();
        std::os::unix::fs::symlink(".", base.join("s2")).unwrap();
        std::fs::write(
            &main,
            "\\documentclass{article}\n\\begin{document}\n\\subimport{s1/}{main}\n\\subimport{s2/}{main}\n\\end{document}\n",
        )
        .unwrap();
        let mut resolver = TeXProjectResolver::new();
        let inputs = resolver.submission_inputs(&main);
        assert!(!inputs.sources.is_empty());
        let deps = resolver.dependencies(&main);
        assert!(deps.contains(&TeXProjectResolver::canonical(&main)));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn r15l12_submission_inputs_overlays_nested_brackets_and_cross_file_verbatim() {
        let base = temp_dir("r15l12-figs-verb");
        let main = base.join("main.tex");
        std::fs::write(base.join("fig1.png"), "png1").unwrap();
        std::fs::write(base.join("fig2.png"), "png2").unwrap();
        std::fs::write(base.join("secret.tex"), "TOP SECRET").unwrap();
        std::fs::write(
            base.join("mydefs.sty"),
            "\\lstnewenvironment{mycode}{}{}\n",
        )
        .unwrap();
        std::fs::write(
            base.join("ch1.tex"),
            "\\begin{mycode}\n\\input{secret}\n\\end{mycode}\n",
        )
        .unwrap();
        std::fs::write(
            &main,
            "\\documentclass{beamer}\n\\begin{document}\n\\input{ch1}\n\\usepackage{mydefs}\n\\includegraphics<2->[width=\\linewidth]{fig1}\n\\includegraphics[alt={a [b] c}]{fig2}\n\\end{document}\n",
        )
        .unwrap();
        let mut resolver = TeXProjectResolver::new();
        let inputs = resolver.submission_inputs(&main);
        let names: Vec<String> = inputs
            .files
            .iter()
            .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
            .collect();
        assert!(names.contains(&"fig1.png".to_string()), "missing fig1: {names:?}");
        assert!(names.contains(&"fig2.png".to_string()), "missing fig2: {names:?}");
        assert!(!names.contains(&"secret.tex".to_string()), "leaked secret: {names:?}");
        assert!(inputs.missing_figures.is_empty(), "{:?}", inputs.missing_figures);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(unix)]
    #[test]
    fn r15l18_push_remote_preserves_save_as_conflicts_without_offline() {
        let base = temp_dir("r15l18-save-as-conflict");
        let base_canon = std::fs::canonicalize(&base).unwrap();
        let device = base_canon.join("device");
        std::fs::create_dir_all(&device).unwrap();
        std::fs::write(device.join("main.tex"), "local edit\n").unwrap();
        std::fs::write(device.join("drifted.tex"), "initial\n").unwrap();

        let ssh = base_canon.join("ssh");
        crate::write_test_executable(
            &ssh,
            "#!/bin/sh\nwhile [ \"$#\" -gt 1 ]; do shift; done\nexec /bin/sh -c \"$1\"\n",
            0o700,
        );
        let conn = remote_core::SshConnection::new("lab", "host.test", None, None, None);
        let mirror = remote_core::RemoteMirror::prepare(
            remote_core::RemoteProject::new(conn.clone(), device.to_str().unwrap()),
            &base_canon.join("store"),
        )
        .unwrap();
        let mut client = remote_core::SshClient::new(conn);
        client.ssh_executable = ssh;
        client.control_directory = None;
        let sync = remote_core::RemoteSync::install(
            mirror.clone(),
            client,
            Some(std::sync::Arc::new(crate::remote::SharedGate)),
        );
        sync.pull().unwrap();

        let mirror_root = mirror.root();
        let mut model = WorkspaceModel::new();
        model.project_url = Some(mirror_root.clone());
        model.project_files = vec![mirror_root.join("main.tex"), mirror_root.join("drifted.tex")];
        let mut ws = crate::remote::RemoteWorkspace::new(mirror);
        ws.note_pull(&remote_core::SyncReport::default());
        model.remote = Some(ws);
        let session = open_session(&mut model, &mirror_root, "main.tex", "local edit\n");
        model.active_document_url = Some(mirror_root.join("main.tex"));
        model.document_snapshot = Some(session.snapshot());

        // Remote drifts while local Save As writes new content to `drifted.tex`.
        std::fs::write(device.join("drifted.tex"), "remote drifted\n").unwrap();
        let (tx, _rx) = mpsc::channel();
        assert!(model.save_as(mirror_root.join("drifted.tex"), tx).is_none());
        model.push_remote();
        let remote = model.remote.as_ref().unwrap();
        assert_eq!(remote.conflicts.keys().collect::<Vec<_>>(), ["drifted.tex"]);
        assert!(
            matches!(remote.status, crate::remote::RemoteStatus::Synced),
            "expected Synced with recorded conflict, got {:?}",
            remote.status
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn r15l61_save_as_refuses_in_project_when_read_only_and_allows_outside() {
        let base = temp_dir("r15l61-ro-save-as");
        let root = base.join("proj");
        let outside = base.join("outside");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(root.join("main.tex"), "hello\n").unwrap();

        let mut model = WorkspaceModel::new();
        model.project_url = Some(root.clone());
        model.read_write = false;
        model.project_files = vec![root.join("main.tex")];
        let session = open_session(&mut model, &root, "main.tex", "hello\n");
        model.active_document_url = Some(root.join("main.tex"));
        model.document_snapshot = Some(session.snapshot());

        let (tx, _rx) = mpsc::channel();
        assert_eq!(
            model.save_as(root.join("other.tex"), tx.clone()).as_deref(),
            Some(READ_ONLY_PROJECT)
        );
        assert!(!root.join("other.tex").exists());

        assert!(model.save_as(outside.join("copy.tex"), tx).is_none());
        assert_eq!(std::fs::read_to_string(outside.join("copy.tex")).unwrap(), "hello\n");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn r15w03_windows_reparse_tag_classification() {
        assert_eq!(windows_reparse_tag_decision(0xA000_000C), ReparseDecision::SkipSymlink); // SYMLINK
        assert_eq!(windows_reparse_tag_decision(0xA000_0003), ReparseDecision::SkipSymlink); // MOUNT_POINT
        assert_eq!(windows_reparse_tag_decision(0x8000_0017), ReparseDecision::Allow); // WOF
        assert_eq!(windows_reparse_tag_decision(0x8000_0013), ReparseDecision::Allow); // DEDUP
        assert_eq!(windows_reparse_tag_decision(0x9000_001A), ReparseDecision::Allow); // CLOUD
        assert_eq!(windows_reparse_tag_decision(0x9000_301A), ReparseDecision::Allow); // CLOUD_3
        assert_eq!(windows_reparse_tag_decision(0x8000_001B), ReparseDecision::Blocked); // APPEXECLINK
        assert_eq!(windows_reparse_tag_decision(0x8000_1234), ReparseDecision::Blocked); // unknown
    }

    #[cfg(unix)]
    #[test]
    fn r15w04_and_r15w19_canonical_session_tab_and_issue_alias() {
        let base = temp_dir("r15w04-alias");
        let root = std::fs::canonicalize(&base).unwrap();
        let canonical_file = root.join("Paper.tex");
        let alias_file = root.join("paper.tex");
        let distinct_a = root.join("other.tex");
        let distinct_b = root.join("Other.tex");
        std::fs::write(&canonical_file, "orig\n").unwrap();
        std::os::unix::fs::symlink(&canonical_file, &alias_file).unwrap();
        std::fs::write(&distinct_a, "lower\n").unwrap();
        std::fs::write(&distinct_b, "upper\n").unwrap();

        let mut model = WorkspaceModel::new();
        model.project_url = Some(root.clone());
        model.project_files = vec![
            alias_file.clone(),
            distinct_a.clone(),
            distinct_b.clone(),
        ];
        model.open_documents = vec![alias_file.clone()];
        let session = open_session(&mut model, &root, "paper.tex", "orig\n");
        let _ = session
            .apply(DocumentMutation::ReplaceText("edited\n".into()), 0)
            .unwrap();
        model.active_document_url = Some(alias_file.clone());
        model.document_snapshot = Some(session.snapshot());

        // Canonical identity helpers resolve alias to existing tab spelling while keeping distinct files separate.
        assert_eq!(model.canonical_tab_url(&canonical_file), Some(alias_file.clone()));
        assert_eq!(model.canonical_session_url(&session), Some(alias_file.clone()));
        assert_eq!(model.resolve_project_url(&canonical_file), Some(alias_file.clone()));
        assert_eq!(model.resolve_project_url(&distinct_a), Some(distinct_a.clone()));
        assert_eq!(model.resolve_project_url(&distinct_b), Some(distinct_b.clone()));
        assert!(model.todo_session_is_dirty(&canonical_file));

        // Background disk rewrite skips case-aliased dirty session.
        let rw = WorkspaceModel::rewrite_closed_file_checked(
            &root,
            &canonical_file,
            &model.registry,
            &model.registered_sessions,
            None,
            |_| Rewrite::Write("clobbered\n".into(), 1),
        );
        assert_eq!(rw.files, 0);
        assert_eq!(rw.skipped, vec![canonical_file.clone()]);
        assert_eq!(std::fs::read_to_string(&canonical_file).unwrap(), "orig\n");

        // Activating the alias spelling reuses the existing tab & session.
        let (tx, _rx) = mpsc::channel();
        model.activate_document(canonical_file.clone(), tx);
        assert!(model.activating.is_none());
        assert_eq!(model.open_documents.len(), 1);
        assert_eq!(model.registered_sessions.len(), 1);

        // R15W-19: issue_url resolves alias to existing project/tab spelling.
        let issue = build_core::BuildIssueRecord {
            sequence: 0,
            severity: build_core::BuildIssueSeverity::Error,
            message: "err".into(),
            file: Some("Paper.tex".into()),
            line: Some(1),
            column: Some(1),
        };
        assert_eq!(model.issue_url(&issue), Some(alias_file.clone()));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn r15w28_failed_pull_clears_last_pull_and_preserves_reason_across_push_failure() {
        let root = temp_dir("r15w28-pull-err");
        let conn = remote_core::SshConnection::new("lab", "host.test", None, None, None);
        let mirror = remote_core::RemoteMirror::prepare(
            remote_core::RemoteProject::new(conn, "/remote/paper"),
            &root.join("store"),
        )
        .unwrap();
        let mirror_dir = mirror.directory.clone();
        let mut ws = crate::remote::RemoteWorkspace::new(mirror);
        ws.note_pull(&remote_core::SyncReport::default());
        assert!(ws.last_pull.is_some());

        let mut model = WorkspaceModel::new();
        model.remote = Some(ws);
        // Failed pull after clean pull must clear last_pull and record Offline reason.
        assert!(!model.apply_remote_pull(&mirror_dir, Err("pull timed out".into())));
        assert!(model.remote.as_ref().unwrap().last_pull.is_none());
        assert_eq!(model.remote_offline_reason(), Some("pull timed out"));

        // Intervening push failure + retry must not overwrite pending_offline_reason.
        model.apply_remote_push(&mirror_dir, Err("push reset".into()));
        if let Some(remote) = model.remote.as_mut() {
            if remote.last_pull.is_none() {
                if let crate::remote::RemoteStatus::Offline(reason) = &remote.status {
                    remote
                        .pending_offline_reason
                        .get_or_insert_with(|| reason.clone());
                }
            }
        }
        model.apply_remote_push(&mirror_dir, Ok(Vec::new()));
        assert_eq!(model.remote_offline_reason(), Some("pull timed out"));

        // Clean pull clears it and restores Synced + last_pull.
        model.apply_remote_pull(&mirror_dir, Ok(remote_core::SyncReport::default()));
        assert!(model.remote.as_ref().unwrap().last_pull.is_some());
        assert!(model.remote_offline_reason().is_none());
        assert!(matches!(
            model.remote.as_ref().unwrap().status,
            crate::remote::RemoteStatus::Synced
        ));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn r19l27_persist_dirty_sessions_saves_remaining_tabs_behind_conflict() {
        let root = temp_dir("r19l27-save-all");
        let mut model = WorkspaceModel::new();
        model.project_url = Some(root.clone());
        model.read_write = true;
        for name in ["a.tex", "b.tex", "c.tex"] {
            std::fs::write(root.join(name), "saved\n").unwrap();
            let file = project_core::ProjectFile {
                document_id: tex_domain::StableDocumentID::new(name.trim_end_matches(".tex")).unwrap(),
                path: tex_domain::NormalizedRelativePath::new(name).unwrap(),
            };
            let session = DocumentSession::new(&file, "saved\n".into(), None);
            session.apply(DocumentMutation::ReplaceText(format!("edited {name}\n")), 0).unwrap();
            model.registered_sessions.push(session);
        }
        std::fs::write(root.join("a.tex"), "external\n").unwrap();

        let problem = model.persist_dirty_sessions();
        assert!(problem.is_some(), "conflicted file must still report a problem");
        assert_eq!(std::fs::read_to_string(root.join("a.tex")).unwrap(), "external\n");
        assert_eq!(std::fs::read_to_string(root.join("b.tex")).unwrap(), "edited b.tex\n");
        assert_eq!(std::fs::read_to_string(root.join("c.tex")).unwrap(), "edited c.tex\n");
        assert_eq!(model.registered_sessions[1].snapshot().save_state, DocumentSaveState::Clean);
        assert_eq!(model.registered_sessions[2].snapshot().save_state, DocumentSaveState::Clean);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_copy_waits_for_the_saves_of_its_documents_only() {
        let root = temp_dir("copy-after-saves");
        std::fs::create_dir(root.join("parts")).unwrap();
        let (sink, events) = std::sync::mpsc::channel();
        let mut model = WorkspaceModel::new();
        model.set_event_sink(sink);
        model.project_url = Some(root.clone());
        for name in ["main.tex", "parts/one.tex", "parts/two.tex"] {
            std::fs::write(root.join(name), "old\n").unwrap();
            let file = WorkspaceModel::project_file(&root.join(name), &root).unwrap();
            let session = DocumentSession::new(&file, "old\n".into(), None);
            session.apply(DocumentMutation::ReplaceText("new\n".into()), 0).unwrap();
            model.registered_sessions.push(session);
        }
        let path = |name: &str| NormalizedRelativePath::new(name).unwrap();
        let save = |model: &mut WorkspaceModel, name: &str| model.save_session_at(&path(name), root.join(name), true);
        let lock = model.writes.lock_of(&path("parts/one.tex"));
        let held = lock.lock().unwrap();
        save(&mut model, "parts/one.tex");
        save(&mut model, "parts/two.tex");

        // The save of a chapter does not hold up a copy of the main file.
        model.wait_for_saves_under(&[root.join("main.tex")])().unwrap();

        // A copy of the folder waits for the chapters inside it.
        let wait = model.wait_for_saves_under(&[root.join("parts")]);
        assert!(model.saves_under_way.is_empty());
        let copy = model.copy_between_saves();
        let (done, ended) = std::sync::mpsc::channel();
        let folder = root.join("parts");
        let project = root.clone();
        let worker = std::thread::spawn(move || {
            let result = wait().map(|()| crate::workspace_ops::duplicate_entry(&folder, &project, &copy).unwrap().0);
            done.send(result).unwrap();
        });
        let early = ended.recv_timeout(std::time::Duration::from_millis(200));
        assert!(early.is_err(), "copied before the save ended");
        drop(held);
        let copied = ended.recv_timeout(std::time::Duration::from_secs(20)).unwrap().unwrap();
        worker.join().unwrap();
        for name in ["one.tex", "two.tex"] {
            assert_eq!(std::fs::read_to_string(copied.join(name)).unwrap(), "new\n", "{name}");
        }
        model.wait_for_pending_writes();

        // A save that failed refuses the copy until the window has shown it.
        std::fs::write(root.join("main.tex"), "elsewhere\n").unwrap();
        save(&mut model, "main.tex");
        model.wait_for_pending_writes();
        let refused = model.wait_for_saves_under(std::slice::from_ref(&root))();
        assert!(refused.unwrap_err().contains("main.tex changed on disk"));
        model.registered_sessions[0] = DocumentSession::new(
            &WorkspaceModel::project_file(&root.join("main.tex"), &root).unwrap(),
            "base\n".into(),
            None,
        );
        model.registered_sessions[0].apply(DocumentMutation::ReplaceText("mine\n".into()), 0).unwrap();
        save(&mut model, "main.tex");
        model.wait_for_pending_writes();
        while let Ok(WorkspaceMessage::SaveFinished { path, result }) = events.try_recv() {
            model.apply_save_finished(&path, result);
        }
        assert!(model.saves_under_way.is_empty());
        model.wait_for_saves_under(std::slice::from_ref(&root))().unwrap();
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Windows refuses to replace a file that a copy holds open.
    #[test]
    fn a_copy_and_a_save_of_one_document_take_turns() {
        let root = temp_dir("copy-turns");
        let mut model = WorkspaceModel::new();
        model.project_url = Some(root.clone());
        for name in ["main.tex", "notes.txt"] {
            std::fs::write(root.join(name), "text\n").unwrap();
        }
        let file = WorkspaceModel::project_file(&root.join("main.tex"), &root).unwrap();
        model.registered_sessions.push(DocumentSession::new(&file, "text\n".into(), None));
        let lock = model.writes.lock_of(&file.path);
        let copy = model.copy_between_saves();
        let writing = lock.lock().unwrap();
        // A file no tab shows has no save to wait for.
        copy(&root.join("notes.txt"), &root.join("notes copy.txt")).unwrap();
        let (from, to) = (root.join("main.tex"), root.join("main copy.tex"));
        let worker = std::thread::spawn({
            let to = to.clone();
            move || copy(&from, &to).unwrap()
        });
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert!(!to.exists(), "copied while the document was being written");
        drop(writing);
        worker.join().unwrap();
        assert_eq!(std::fs::read_to_string(&to).unwrap(), "text\n");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn r19m45_step_issue_advances_past_shortened_document() {
        let root = temp_dir("r19m45-step");
        let main = root.join("main.tex");
        let one = root.join("one.tex");
        std::fs::write(&main, "line 1\nline 2\nline 3\nline 4\n").unwrap();
        std::fs::write(&one, "chapter\n").unwrap();

        let mut model = WorkspaceModel::new();
        model.project_url = Some(root.clone());
        model.active_document_url = Some(main.clone());
        model.project_files = vec![main.clone(), one.clone()];
        let main_file = project_core::ProjectFile {
            document_id: tex_domain::StableDocumentID::new("main").unwrap(),
            path: tex_domain::NormalizedRelativePath::new("main.tex").unwrap(),
        };
        let session = DocumentSession::new(&main_file, "line 1\nline 2\nline 3\nline 4\n".into(), None);
        model.document_snapshot = Some(session.snapshot());
        model.registered_sessions.push(session);
        model.build_issues = vec![
            build_core::BuildIssueRecord {
                sequence: 1,
                severity: build_core::BuildIssueSeverity::Error,
                message: "stale line".into(),
                file: Some("main.tex".into()),
                line: Some(15),
                column: None,
            },
            build_core::BuildIssueRecord {
                sequence: 2,
                severity: build_core::BuildIssueSeverity::Error,
                message: "next file".into(),
                file: Some("one.tex".into()),
                line: Some(1),
                column: None,
            },
        ];

        // From line 1, Next Issue visits main.tex:15 (clamped to EOF (5, 0)).
        let first = model.step_issue((1, 0), true).unwrap();
        assert_eq!(first.file.as_deref(), Some("main.tex"));
        // Once caret lands at EOF (5, 0), Next Issue must advance to one.tex instead of looping.
        let second = model.step_issue((5, 0), true).unwrap();
        assert_eq!(second.file.as_deref(), Some("one.tex"));

        // An interior line whose column exceeds the shortened line length also advances cleanly.
        model.build_issues.insert(
            0,
            build_core::BuildIssueRecord {
                sequence: 0,
                severity: build_core::BuildIssueSeverity::Error,
                message: "stale column".into(),
                file: Some("main.tex".into()),
                line: Some(2),
                column: Some(50),
            },
        );
        let at_line2_end = model.step_issue((2, 6), true).unwrap();
        assert_eq!(at_line2_end.line, Some(15));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn r19l38_placeholder_in_escaped_quotes_inside_backquotes_inside_double_quotes() {
        let root = temp_dir("r19l38-quote");
        let show = root.join("show");
        std::fs::write(&show, "#!/bin/sh\nprintf '<%s>' \"$@\"\n").unwrap();
        assert!(std::process::Command::new("chmod").arg("+x").arg(&show).status().unwrap().success());
        let run = |template: &str, source: &str| {
            let cmd = WorkspaceModel::substitute_placeholders_for_source(source, template, "out", "bash", true);
            let out = std::process::Command::new("/bin/bash")
                .current_dir(&root)
                .arg("-c")
                .arg(&cmd)
                .env("PATH", format!("{}:/usr/bin:/bin", root.display()))
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout).into_owned()
        };
        let template = r#"printf %s "`show \"{file}\"`""#;
        assert_eq!(run(template, "my paper.tex"), "<my paper.tex>");
        assert_eq!(run(template, "a`touch ran`.tex"), "<a`touch ran`.tex>");
        assert!(!root.join("ran").exists(), "backquotes in filename must not execute");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn r19w01_deferred_save_flushes_and_reschedules_autosave_when_build_finishes() {
        let root = temp_dir("r19w01-defer");
        let main = root.join("main.tex");
        std::fs::write(&main, "old\n").unwrap();
        let file = project_core::ProjectFile {
            document_id: tex_domain::StableDocumentID::new("main").unwrap(),
            path: tex_domain::NormalizedRelativePath::new("main.tex").unwrap(),
        };
        let session = DocumentSession::new(&file, "old\n".into(), None);
        session.apply(DocumentMutation::ReplaceText("new\n".into()), 0).unwrap();

        let mut model = WorkspaceModel::new();
        model.project_url = Some(root.clone());
        model.active_document_url = Some(main.clone());
        model.read_write = true;
        model.document_snapshot = Some(session.snapshot());
        model.registered_sessions.push(session);
        let scheduled = std::rc::Rc::new(std::cell::Cell::new(0usize));
        let scheduled_cb = scheduled.clone();
        model.on_autosave_schedule = Some(Box::new(move || {
            scheduled_cb.set(scheduled_cb.get() + 1);
        }));

        // Simulate an active build when a sharing-locked save result arrives.
        let build_id = build_core::BuildID::new("r19w01-build").unwrap();
        model.build_state = WorkspaceBuildState::Building;
        model.active_run = Some(ActiveRun {
            build: build_id.clone(),
            token: LiveRunToken {
                id: 1,
                kind: LiveRunKind::Manual,
                generation: 1,
            },
            live: None,
            source: "main.tex".into(),
        });
        model.apply_save_finished(
            &file.path,
            SaveResult::Locked(main.to_string_lossy().into_owned()),
        );
        assert!(model.save_failure.is_none(), "build-time lock should defer quietly");
        assert!(model.deferred_saves.contains(&file.path));

        // Finishing the build flushes the deferred save to disk cleanly.
        let store = SettingsStore::new(crate::settings::Preferences::standard());
        model.apply_build_finished(build_id, Err("stopped".into()), "", &store, "en");
        assert_eq!(std::fs::read_to_string(&main).unwrap(), "new\n");
        assert!(model.deferred_saves.is_empty());

        // Even if a non-deferred failure left the active doc dirty during a build,
        // build completion must reschedule autosave so it never stays dead.
        let rev = model.registered_sessions[0].snapshot().revision;
        model.registered_sessions[0]
            .apply(DocumentMutation::ReplaceText("newer\n".into()), rev)
            .unwrap();
        model.document_snapshot = Some(model.registered_sessions[0].snapshot());
        let build_id2 = build_core::BuildID::new("r19w01-build-2").unwrap();
        model.build_state = WorkspaceBuildState::Building;
        model.active_run = Some(ActiveRun {
            build: build_id2.clone(),
            token: LiveRunToken {
                id: 2,
                kind: LiveRunKind::Manual,
                generation: 2,
            },
            live: None,
            source: "main.tex".into(),
        });
        let before_count = scheduled.get();
        model.apply_build_finished(build_id2, Err("stopped".into()), "", &store, "en");
        assert!(
            scheduled.get() > before_count,
            "build completion must reschedule autosave for dirty documents"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(windows)]
    #[test]
    fn r19w11_git_bash_double_quoted_pdflatex_uses_cmd_quotes() {
        let cmd = WorkspaceModel::substitute_placeholders_for_source(
            "my paper.tex",
            "latexmk -pdf -pdflatex=\"pdflatex -output-directory={outdir} %O %S\" {file}",
            ".pitex-live/my paper",
            r"C:\Program Files\Git\bin\bash.exe",
            true,
        );
        assert_eq!(
            cmd,
            "latexmk -pdf -pdflatex=\"pdflatex -output-directory=\\\".pitex-live/my paper\\\" %O %S\" 'my paper.tex'"
        );
    }
}
