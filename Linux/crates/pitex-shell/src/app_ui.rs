//! Native GTK4/libadwaita application shell — the Linux port of the SwiftUI
//! `WorkspaceView`/`EditorContainerView` layer. All widgets are `Rc`-bound on
//! the main thread; `WorkspaceModel` async completions arrive through a
//! channel and are dispatched here.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc::Sender;
use std::time::Duration;

use app_ports::DocumentMutationResult;
#[cfg(unix)]
use linux_platform::LinuxEnvironment as PlatformEnvironment;
#[cfg(windows)]
use windows_platform::WindowsEnvironment as PlatformEnvironment;
use document_session_core::{
    close_step, CloseChoice, CloseStep, DiskContentHash, DocumentMutation, DocumentSaveState, DocumentSession,
    DocumentText,
};
use gtk4::prelude::*;
use gtk4::{gdk, gio, glib};
use tex_domain::line_end::with_line_break;
use libadwaita as adw;
use adw::prelude::*;
use sourceview5::prelude::*;

use crate::compat;
use settings_feature::{BuildPreferences, EditorPreferences, PersistedSettings, ShellExecutionPreference};

use gtk_editor_adapter::{FnSessionClient, GtkEditorAdapter, SessionClient};
use language_core::{BibliographyImport, LanguageIndex, ProjectLanguageIndex, ReferenceIdentifier, ReferenceToken, ReferenceTokenKind, TeXDialect};
use crate::bib_import::ZoteroPick;

use crate::agent::{AgentCoordinator, AgentSelectionAttachment};
use crate::ghost_completion::{CompletionContext, GhostCompletionCoordinator};
use crate::l10n::{resolve_language, tr, tr1, trn};
use project_core::search::SearchOptions;
use crate::markdown_preview::MarkdownPreview;
use crate::model::{
    ConsoleSection, Definition, DocumentTodoItem, NewDocumentFormat, ProjectReplace, ProjectSearchFile, ReferencePreview,
    RenameError, ReplaceError, Rewrite, SidebarSection, TodoEditOutcome, TodoLineEdit, PROJECT_SEARCH_ROW_CAP, READ_ONLY_PROJECT,
    WorkspaceBuildState, WorkspaceMessage, WorkspaceModel, WorkspacePhase, WorkspaceSyncTeXState,
};
use crate::pdf::{PdfInfo, PdfRenderer};
use crate::settings::{AppearanceColorRole, AppearanceSettings, Preferences, SettingsStore, Theme};
use git_core::GitChange;

pub fn app_id() -> &'static str {
    crate::identity::current().app_id
}

/// Widget name + accessible label — the GTK equivalent of SwiftUI's
/// `accessibilityIdentifier`/`accessibilityLabel`. Labels resolve through
/// `LANG` so the helper is safe to call while `AppState` is mutably borrowed.
pub fn a11y<T>(widget: &T, id: &str, label_key: &str)
where
    T: IsA<gtk4::Widget> + IsA<gtk4::Accessible>,
{
    widget.set_widget_name(id);
    let lang = LANG.with(|l| l.get());
    widget.update_property(&[gtk4::accessible::Property::Label(&tr(lang, label_key))]);
}

/// The UI language of this window.
pub(crate) fn language() -> &'static str {
    LANG.with(|l| l.get())
}

/// A link clicked in an assistant message: http(s) in the browser, a
/// project file (optionally at a line) in the editor, anything else nowhere.
pub(crate) fn open_chat_link(url: &str, root: Option<&Path>) {
    let target = crate::chat_markdown::classify_link(url, root);
    glib::idle_add_local_once(move || {
        let Some(state) = STATE.with(|s| s.borrow().clone()) else { return };
        let mut state = state.borrow_mut();
        match target {
            crate::chat_markdown::LinkTarget::Web(uri) => state.open_external_uri(&uri),
            crate::chat_markdown::LinkTarget::File { path, line } => state.activate_project_file(&path, line),
            crate::chat_markdown::LinkTarget::Unsupported => {}
        }
    });
}

/// The workspace window — dialogs and sheets attach to it.
pub(crate) fn main_window() -> Option<gtk4::Window> {
    UI.with(|ui| ui.window.borrow().as_ref().map(|w| w.clone().upcast()))
}

/// Every widget the refresh logic touches, in one place (SwiftUI's
/// `@Published` surface replaced by explicit handle updates).
#[derive(Default)]
pub struct UiHandles {
    pub root_stack: RefCell<Option<gtk4::Stack>>,
    pub status_page: RefCell<Option<adw::StatusPage>>,
    pub window: RefCell<Option<adw::ApplicationWindow>>,
    pub toast_overlay: RefCell<Option<adw::ToastOverlay>>,
    pub tab_row: RefCell<Option<gtk4::Box>>,
    pub outer_paned: RefCell<Option<gtk4::Paned>>,
    pub inner_paned: RefCell<Option<gtk4::Paned>>,
    pub console_paned: RefCell<Option<gtk4::Paned>>,
    pub editor_scroller: RefCell<Option<gtk4::ScrolledWindow>>,
    pub editor_row: RefCell<Option<gtk4::Box>>,
    pub split_paned: RefCell<Option<gtk4::Paned>>,
    pub split_box: RefCell<Option<gtk4::Box>>,
    pub split_header: RefCell<Option<gtk4::Label>>,
    pub split_view: RefCell<Option<sourceview5::View>>,
    /// The file and text `split_view`'s buffer holds.
    split_shown: RefCell<(PathBuf, DocumentText)>,
    /// Overlay wrapping `editor_scroller`; hosts the fold chip layer and
    /// the ghost-completion label.
    pub editor_overlay: RefCell<Option<gtk4::Overlay>>,
    /// The translucent ghost-text label the completion coordinator
    /// repositions at the caret — created once in `build_editor_column`.
    pub ghost_label: RefCell<Option<gtk4::Label>>,
    pub editor_stack: RefCell<Option<gtk4::Stack>>,
    pub minimap: RefCell<Option<sourceview5::Map>>,
    pub footer: RefCell<Option<gtk4::Box>>,
    pub footer_path: RefCell<Option<gtk4::Label>>,
    pub footer_words: RefCell<Option<gtk4::Label>>,
    /// Shown when AI inline completion stopped; the tooltip says why.
    pub footer_completion_notice: RefCell<Option<gtk4::Label>>,
    pub disk_status: RefCell<Option<gtk4::Button>>,
    pub conflict_banner: RefCell<Option<gtk4::Box>>,
    pub conflict_label: RefCell<Option<gtk4::Label>>,
    /// WindowTitle in the header — its subtitle carries the remote status.
    pub window_title: RefCell<Option<adw::WindowTitle>>,
    /// `remoteConflicts` section — banner under the document conflict
    /// banner, one row per file changed on both sides.
    pub remote_conflict_banner: RefCell<Option<gtk4::Box>>,
    pub remote_conflict_title: RefCell<Option<gtk4::Label>>,
    pub remote_conflict_rows: RefCell<Option<gtk4::Box>>,
    pub sidebar_stack: RefCell<Option<gtk4::Stack>>,
    pub sidebar_section_dropdown: RefCell<Option<gtk4::DropDown>>,
    pub outline_list: RefCell<Option<gio::ListStore>>,
    pub labels_list: RefCell<Option<gio::ListStore>>,
    pub bib_list: RefCell<Option<gio::ListStore>>,
    pub bib_filter: RefCell<Option<gtk4::SearchEntry>>,
    /// The BibTeX pane's reference-import note row and its text.
    pub bib_note: RefCell<Option<(gtk4::Box, gtk4::Label)>>,
    pub todo_list: RefCell<Option<gtk4::ListBox>>,
    pub todo_add_button: RefCell<Option<gtk4::Button>>,
    pub workspace_list: RefCell<Option<gtk4::ListBox>>,
    pub workspace_popover: RefCell<Option<gtk4::Popover>>,
    pub project_list: RefCell<Option<gio::ListStore>>,
    pub project_output_sep: RefCell<Option<gtk4::Widget>>,
    pub project_output_list: RefCell<Option<gtk4::ListBox>>,
    pub pin_button: RefCell<Option<gtk4::Button>>,
    /// `win.save` / `win.saveas` / `win.saveall` — enabled state mirrors the
    /// macOS File menu's `.disabled(...)` conditions.
    pub save_action: RefCell<Option<gio::SimpleAction>>,
    pub save_as_action: RefCell<Option<gio::SimpleAction>>,
    pub save_all_action: RefCell<Option<gio::SimpleAction>>,
    /// `win.clean` — off while the project holds no write lease.
    pub clean_action: RefCell<Option<gio::SimpleAction>>,
    pub build_button: RefCell<Option<gtk4::Button>>,
    pub build_status: RefCell<Option<gtk4::Label>>,
    pub header_build_button: RefCell<Option<gtk4::Button>>,
    /// Live-compile toggle next to the build button — mirrors
    /// `live_compile_enabled` and retires live work immediately on toggle.
    pub live_toggle: RefCell<Option<gtk4::ToggleButton>>,
    pub build_command_entry: RefCell<Option<gtk4::Entry>>,
    pub custom_command_entry: RefCell<Option<gtk4::Entry>>,
    pub console_section_dropdown: RefCell<Option<gtk4::DropDown>>,
    pub console_stack: RefCell<Option<gtk4::Stack>>,
    pub terminal: RefCell<Option<compat::ShellTerminal>>,
    pub issues_list: RefCell<Option<gio::ListStore>>,
    pub issue_filter: RefCell<Option<gtk4::DropDown>>,
    pub build_log_view: RefCell<Option<gtk4::TextView>>,
    pub build_log_filter: RefCell<Option<gtk4::SearchEntry>>,
    /// The `build_preview_pane` column holding the SyncTeX/PDF widgets —
    /// swapped for the Markdown preview while a Markdown document is active.
    pub pdf_column: RefCell<Option<gtk4::Box>>,
    pub pdf_toolbar: RefCell<Option<gtk4::Box>>,
    /// The preview's own window while it is detached; the inspector column is empty then.
    pub pdf_window: RefCell<Option<gtk4::Window>>,
    pub pdf_detach_button: RefCell<Option<gtk4::Button>>,
    pub pdf_name_label: RefCell<Option<gtk4::Label>>,
    pub pdf_picture: RefCell<Option<gtk4::Picture>>,
    pub pdf_highlight: RefCell<Option<gtk4::DrawingArea>>,
    pub pdf_selection_overlay: RefCell<Option<gtk4::DrawingArea>>,
    pub pdf_scroll: RefCell<Option<gtk4::ScrolledWindow>>,
    /// Continuous page column inside `pdf_scroll` (PDFView single-page continuous).
    pub pdf_pages: RefCell<Option<gtk4::Box>>,
    pub pdf_page_pictures: RefCell<Vec<gtk4::Picture>>,
    pub pdf_page_overlays: RefCell<Vec<gtk4::Overlay>>,
    pub pdf_page_selections: RefCell<Vec<gtk4::DrawingArea>>,
    pub pdf_empty: RefCell<Option<adw::StatusPage>>,
    pub pdf_page_label: RefCell<Option<gtk4::Label>>,
    pub pdf_prev_button: RefCell<Option<gtk4::Button>>,
    pub pdf_page_entry: RefCell<Option<gtk4::Entry>>,
    pub pdf_zoom_label: RefCell<Option<gtk4::Label>>,
    pub pdf_fit_button: RefCell<Option<gtk4::Button>>,
    pub pdf_fit_page_button: RefCell<Option<gtk4::Button>>,
    pub pdf_invert_button: RefCell<Option<gtk4::ToggleButton>>,
    pub pdf_find_bar: RefCell<Option<gtk4::Box>>,
    pub pdf_find_entry: RefCell<Option<gtk4::SearchEntry>>,
    pub pdf_find_label: RefCell<Option<gtk4::Label>>,
    pub pdf_find_button: RefCell<Option<gtk4::ToggleButton>>,
    pub pdf_sidebar: RefCell<Option<gtk4::Box>>,
    pub pdf_sidebar_button: RefCell<Option<gtk4::ToggleButton>>,
    pub pdf_sidebar_stack: RefCell<Option<gtk4::Stack>>,
    pub pdf_outline_list: RefCell<Option<gtk4::ListBox>>,
    pub pdf_thumb_scroll: RefCell<Option<gtk4::ScrolledWindow>>,
    pub pdf_thumb_box: RefCell<Option<gtk4::Box>>,
    pub pdf_thumb_pictures: RefCell<Vec<gtk4::Picture>>,
    pub pdf_next_button: RefCell<Option<gtk4::Button>>,
    pub pdf_back_button: RefCell<Option<gtk4::Button>>,
    pub pdf_forward_button: RefCell<Option<gtk4::Button>>,
    pub synctex_status_icon: RefCell<Option<gtk4::Image>>,
    pub synctex_status_label: RefCell<Option<gtk4::Label>>,
    pub transcript_box: RefCell<Option<gtk4::Box>>,
    pub transcript_scroll: RefCell<Option<gtk4::ScrolledWindow>>,
    pub agent_model_picker: RefCell<Option<gtk4::DropDown>>,
    pub agent_reasoning_picker: RefCell<Option<gtk4::DropDown>>,
    pub agent_attach_toggle: RefCell<Option<gtk4::Switch>>,
    /// Anchor for the conversation-history popover (`/resume` opens it too).
    pub agent_history_button: RefCell<Option<gtk4::Button>>,
    pub agent_composer: RefCell<Option<gtk4::TextView>>,
    pub agent_attach_button: RefCell<Option<gtk4::Button>>,
    /// Queued messages above the composer, and what they were drawn for.
    pub agent_queue_box: RefCell<Option<gtk4::Box>>,
    pub agent_queue_shown: Cell<u64>,
    /// "Show all N queued" was clicked.
    pub agent_queue_expanded: Cell<bool>,
    /// Image chips of the draft, and what they were drawn for.
    pub agent_images_box: RefCell<Option<gtk4::Box>>,
    pub agent_images_shown: Cell<u64>,
    /// Reloaded (not re-added) whenever `ai.fontSize` changes so the composer
    /// entry tracks the conversation font.
    pub agent_composer_font: RefCell<Option<gtk4::CssProvider>>,
    pub agent_send_button: RefCell<Option<gtk4::Button>>,
    pub agent_stop_button: RefCell<Option<gtk4::Button>>,
    pub agent_status_label: RefCell<Option<gtk4::Label>>,
    /// "<backend>: <reason>" for enabled backends that list no models.
    pub agent_catalog_notes: RefCell<Option<gtk4::Label>>,
    /// The card for a CLI approval request (tool, question, or plan).
    pub agent_approval_box: RefCell<Option<gtk4::Box>>,
    /// The request the card was built for; rebuilt only when it changes,
    /// so a half-filled question keeps its picks across refreshes.
    pub agent_approval_shown: RefCell<Option<crate::agent::AgentApprovalRequest>>,
    /// The rewind confirmation the same slot shows when no approval waits.
    pub agent_rewind_shown: RefCell<Option<(crate::agent::RewindOffer, bool)>>,
    /// The todo checklist pinned above the composer; hidden while the list is empty.
    pub agent_todos: RefCell<Option<gtk4::Expander>>,
    /// The list, running state and font size the checklist was built for; rebuilt only when one changes.
    pub agent_todos_shown: RefCell<(Vec<crate::agent::TodoItem>, bool, u64)>,
    /// Permission mode picker (bridge backends that report modes).
    pub agent_mode_picker: RefCell<Option<gtk4::DropDown>>,
    /// The context meter in the composer row: its button (with the details
    /// popover), bar, "38% · 76k/200k" label and the popover's text.
    pub agent_meter: RefCell<Option<gtk4::Button>>,
    pub agent_meter_bar: RefCell<Option<gtk4::LevelBar>>,
    pub agent_usage_label: RefCell<Option<gtk4::Label>>,
    pub agent_meter_details: RefCell<Option<gtk4::Label>>,
    /// Shown over the transcript when new content arrived while scrolled up.
    pub agent_jump_button: RefCell<Option<gtk4::Button>>,
    pub transcript_pin: Cell<crate::turn_state::ScrollPin>,
    /// `upper` of the transcript adjustment at the last layout, to tell growth from a resize.
    pub transcript_upper: Cell<f64>,
    /// The transcript rows changed since the last growth, so growth is new content
    /// (not an expander the user opened, or text rewrapping in a narrower pane).
    pub transcript_fresh: Cell<bool>,
    pub selection_chip: RefCell<Option<gtk4::Box>>,
    pub selection_chip_label: RefCell<Option<gtk4::Label>>,
    pub search_bar: RefCell<Option<gtk4::SearchBar>>,
    pub search_entry: RefCell<Option<gtk4::SearchEntry>>,
    pub search_count: RefCell<Option<gtk4::Label>>,
    /// Find bar case / whole-word / regex toggles.
    find_toggles: RefCell<Option<[gtk4::ToggleButton; 3]>>,
    pub project_stack: RefCell<Option<gtk4::Stack>>,
    project_search: RefCell<Option<ProjectSearchWidgets>>,
    pub shell_warning: RefCell<Option<gtk4::Box>>,
    /// "+" menu button — its model is rebuilt on refresh so the Open Recent
    /// section mirrors `recent_documents` (macOS File → Open Recent).
    pub add_menu_button: RefCell<Option<gtk4::MenuButton>>,
    /// Header open button — the popover's anchor when `win.open` fires from
    /// a shortcut or menu item rather than a button click.
    pub open_button: RefCell<Option<gtk4::Button>>,
    // Git Integration pane (`GitIntegrationView`).
    pub git_stack: RefCell<Option<gtk4::Stack>>,
    pub git_repo_name: RefCell<Option<gtk4::Label>>,
    pub git_branch_dropdown: RefCell<Option<gtk4::DropDown>>,
    pub git_branch_model: RefCell<Option<gtk4::StringList>>,
    pub git_ahead_behind: RefCell<Option<gtk4::Label>>,
    pub git_busy_spinner: RefCell<Option<gtk4::Spinner>>,
    pub git_error_label: RefCell<Option<gtk4::Label>>,
    pub git_stash_box: RefCell<Option<gtk4::Box>>,
    pub git_stash_popover: RefCell<Option<gtk4::Popover>>,
    pub merge_conflict_banner: RefCell<Option<gtk4::Box>>,
    pub merge_conflict_label: RefCell<Option<gtk4::Label>>,
    /// Find bar: the replacement entry and its two buttons.
    pub replace_row: RefCell<Option<gtk4::Box>>,
    pub footer_blame_btn: RefCell<Option<gtk4::Button>>,
    pub footer_blame_text: RefCell<Option<gtk4::Button>>,
    /// The same `git_error` mirrored onto the "not a repository" page —
    /// an unreachable device reports its SSH failure there instead of
    /// pretending the project has no repo.
    pub git_empty_error_label: RefCell<Option<gtk4::Label>>,
    pub git_changes_list: RefCell<Option<gtk4::ListView>>,
    pub(crate) git_changes_model: RefCell<Option<crate::git_list::GitList>>,
    pub(crate) git_rendered_commits: RefCell<Vec<git_core::GitCommit>>,
    /// `(expanded, file-list busy, file-list loaded, minute)` — graph rebuild
    /// state that `git_rendered_commits` alone doesn't capture. The minute
    /// keeps the rows' commit ages current.
    #[allow(clippy::type_complexity)]
    pub(crate) git_rendered_graph_state: RefCell<(
        std::collections::BTreeSet<String>,
        std::collections::BTreeSet<String>,
        std::collections::BTreeSet<String>,
        i64,
    )>,
    pub git_graph_list: RefCell<Option<gtk4::ListBox>>,
    pub git_commit_view: RefCell<Option<gtk4::TextView>>,
    pub git_commit_button: RefCell<Option<gtk4::Button>>,
    /// The "Suggest" half of the commit box — child swaps to a Spinner
    /// while `git_suggest_busy`.
    pub git_suggest_button: RefCell<Option<gtk4::Button>>,
    /// `CommitDiffView` — the diff overlay child of `editor_stack` and
    /// the per-session header/content widgets it updates.
    pub git_diff_stack: RefCell<Option<gtk4::Stack>>,
    pub git_diff_badge: RefCell<Option<gtk4::Label>>,
    pub git_diff_path: RefCell<Option<gtk4::Label>>,
    pub git_diff_adds: RefCell<Option<gtk4::Label>>,
    pub git_diff_dels: RefCell<Option<gtk4::Label>>,
    pub git_diff_files: RefCell<Option<gtk4::Label>>,
    pub git_diff_chip: RefCell<Option<gtk4::Label>>,
    pub git_diff_subject: RefCell<Option<gtk4::Label>>,
    pub git_diff_error: RefCell<Option<gtk4::Label>>,
    pub(crate) git_diff_model: RefCell<Option<crate::git_diff::DiffList>>,
}

#[derive(Clone)]
enum RemoteSaveAction {
    /// Save and build. Queued behind another save it names the source it was
    /// pressed for, since another document can be active by the time it runs.
    Build(Option<PathBuf>),
    /// An explicit Save that commits no TeX build input: upload only.
    Save,
    CloseProject,
    CloseDocument(PathBuf),
    CloseWindow,
    Open(PathBuf),
    ExitForUpdate,
}

impl RemoteSaveAction {
    fn closes_workspace(&self) -> bool {
        !matches!(self, Self::Build(_) | Self::Save)
    }

    /// Queued behind an unfinished save, a Save keeps a Build that has not run yet.
    fn queue_over(self, waiting_build: Option<Self>) -> Self {
        match (self, waiting_build) {
            (Self::Save, Some(build)) => build,
            (action, _) => action,
        }
    }
}

#[derive(Clone)]
enum LocalCloseTarget {
    Window,
    Project,
    Document(PathBuf),
    /// Replaces this workspace with the project that owns the path.
    Open(PathBuf),
    Exit,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PdfPointerDrag {
    Idle,
    Undecided,
    Select,
    Pan,
}

/// What the editor of an open document holds on to while another tab is shown.
struct KeptEditor {
    /// Text, undo history and caret.
    buffer: sourceview5::Buffer,
    /// The first character on screen.
    top: gtk4::TextMark,
    folds: crate::fold::FoldMarks,
}

struct PendingSplitFocus {
    target: PathBuf,
    outgoing: PathBuf,
    char_offset: Option<usize>,
}

/// Shared application state. Model callbacks queue effects for the GTK main loop.
pub struct AppState {
    pub model: WorkspaceModel,
    pub store: SettingsStore,
    pub appearance: AppearanceSettings,
    pub agent: Option<AgentCoordinator>,
    pub language: &'static str,
    /// The inspector's Markdown preview (lazy WebKitGTK page, or the
    /// unavailable status page without the feature) — one per window.
    pub markdown: MarkdownPreview,
    pub terminal_running: bool,
    pub editor: Option<Rc<GtkEditorAdapter>>,
    /// BibTeX sidebar filter text (`BibTeXEntry::matches`).
    pub bibliography_filter: String,
    /// The project `bibliography_filter` was typed for.
    bibliography_filter_project: Option<PathBuf>,
    search: Option<crate::search::EditorSearch>,
    project_search: ProjectSearchState,
    /// The `FoldEngine` bound to the current adapter — rebuilt per session
    /// like the macOS environment's `adapter`.
    pub fold: Option<Rc<crate::fold::FoldEngine>>,
    pub multi_cursor: Option<Rc<crate::multi_cursor::MultiCursorController>>,
    /// GTK Vim mode controller (`GtkSourceVimIMContext` + key controller),
    /// active only when `pitex.pref.editor.vimMode` is enabled.
    vim_im: RefCell<Option<(sourceview5::VimIMContext, gtk4::EventControllerKey)>>,
    vim_status: RefCell<String>,
    /// Git gutter diff renderer + shared 0-based line marks for the active editor.
    git_gutter: Option<(sourceview5::GutterRendererText, Rc<RefCell<std::collections::BTreeMap<usize, git_core::GitGutterMark>>>)>,
    git_gutter_generation: Cell<u64>,
    /// Passive side-by-side split pane state (focused pane always shows
    /// `model.active_document_url`).
    pub editor_split: Option<editor_feature::editor_split::EditorSplit>,
    /// Standardized path currently attached to `self.editor`.
    editor_path: Option<PathBuf>,
    /// The open documents that are not in the editor right now.
    kept_editors: HashMap<PathBuf, KeptEditor>,
    /// Where the editor scrolls at its first layout, which deletes the mark.
    first_top: Option<gtk4::TextMark>,
    /// In-flight passive-pane click awaiting async document activation.
    pending_split_focus: Option<PendingSplitFocus>,
    /// Selection-tracking `mark-set` handler on the current buffer; disconnected
    /// before re-attaching a retained split buffer.
    selection_mark_handler: RefCell<(glib::WeakRef<sourceview5::Buffer>, Option<glib::SignalHandlerId>)>,
    /// The syntax index of the editor's text (see `rehighlight`).
    highlight: RefCell<Option<crate::highlight::Highlight>>,
    /// Copilot-style inline completion — a dedicated pi subprocess that
    /// never touches the chat transcript. Rebound per session in
    /// `attach_session`, shut down with the workspace.
    pub completion: Rc<GhostCompletionCoordinator>,
    /// Equation hover/caret preview — one MathJax web view per window,
    /// rebound per session in `attach_session`.
    #[cfg(feature = "equation-preview")]
    pub equation_preview: Rc<crate::equation_preview::EquationPreviewHost>,
    /// Quick Open's pick, which takes the keyboard once its editor is in place.
    focus_next_editor: Option<PathBuf>,
    /// The Rename Label prompt and its problem line while project scan
    /// number `.0` runs; None once the scan answered or the prompt closed.
    #[allow(deprecated)]
    rename_prompt: Option<(u64, gtk4::MessageDialog, gtk4::Label)>,
    rename_scans: u64,
    /// Citation, label, include and graphic previews on hover, rebound per
    /// session in `attach_session`.
    pub reference_hover: Rc<crate::reference_hover::ReferenceHover>,
    /// The fold chip layer currently overlaid on the editor scroller —
    /// tracked so `rebind_editor_widget` can remove the previous one.
    pub fold_chip: RefCell<Option<gtk4::DrawingArea>>,
    pub multi_cursor_overlay: RefCell<Option<gtk4::DrawingArea>>,
    /// Last `AgentCoordinator::ui_revision` rendered by `refresh_assistant`
    /// — the transcript/picker rebuild is skipped while it matches.
    pub rendered_agent_revision: Cell<u64>,
    /// When the transcript last re-rendered, and whether a deferred
    /// re-render is queued — streaming bursts render at most every
    /// `TRANSCRIPT_RENDER_INTERVAL`.
    transcript_rendered_at: Cell<std::time::Instant>,
    transcript_render_pending: Cell<bool>,
    /// Last AI font size applied to the transcript CSS — changes force a
    /// rebuild even when `ui_revision` is unchanged.
    pub rendered_ai_font_size: Cell<f64>,
    /// Palette the transcript rows were drawn with; a change rebuilds them.
    rendered_chat_theme: RefCell<crate::chat_view::ChatTheme>,
    rendered_transcript_keys: RefCell<Vec<u64>>,
    rendered_picker_key: Cell<u64>,
    rendered_sidebar_keys: Cell<[u64; 4]>,
    rendered_bibliography_filter: RefCell<String>,
    rendered_log: RefCell<String>,
    rendered_issues_key: Cell<u64>,
    build_ui_pending: Cell<bool>,
    git_panel_was_visible: Cell<bool>,
    /// Assistant pane shown on the last check — its first appearance
    /// starts pi (`AgentPanel`'s `.task { prepare() }` on macOS).
    assistant_was_visible: Cell<bool>,
    /// `AppEnvironment` bundle — the Linux platform ports (`files` feeds the
    /// capability lease like `capabilityBroker`, `workspace` opens externals).
    pub env: PlatformEnvironment,
    /// `CFBundleShortVersionString` equivalent — compared against release
    /// tags by the updater.
    pub app_version: String,
    /// A Better BibTeX pick waits up to 600 s for the user; one at a time.
    zotero_pick_pending: bool,
    pub active_session: Option<DocumentSession>,
    /// Last `structure_revision`/`files_revision` rendered by
    /// `refresh_sidebar` — the list/tree rebuilds are skipped while they
    /// match (this ran on every keystroke).
    pub rendered_structure_revision: Cell<u64>,
    /// `structure_revision` the equation preview last synced at.
    equation_synced_structure: Cell<Option<u64>>,
    pub rendered_files_revision: Cell<u64>,
    /// Last `refresh_tabs` identity key — tab chips rebuild only on a bump.
    pub rendered_tabs_key: Cell<u64>,
    /// Tabs closed by the user, newest last, for Reopen Closed Tab.
    pub closed_documents: Vec<PathBuf>,
    /// Last requested key for the current page — the raster skips while it
    /// matches `displayed_pdf_key`. Per-page keys live in `pdf_page_keys`.
    pub rendered_pdf_key: Cell<u64>,
    displayed_pdf_key: Cell<u64>,
    pdf_page_keys: RefCell<Vec<u64>>,
    pdf_page_shown: RefCell<Vec<u64>>,
    /// Pages whose `Picture` currently holds a live `gdk::Texture`, so
    /// scrolling evicts off-screen bitmaps in O(window) time.
    pdf_pinned_pages: RefCell<Vec<usize>>,
    pending_pdf_highlight: Option<(i64, f64, f64, f64, f64)>,
    /// External changes waiting for the 0.35 s quiet period, and its timer:
    /// a burst of changed files is applied together, with one refresh.
    pub disk_pending: RefCell<(HashSet<PathBuf>, Option<glib::SourceId>)>,
    pub watchers: Vec<gio::FileMonitor>,
    pub pdf: Option<PdfInfo>,
    pdf_renderer: PdfRenderer,
    pub pdf_selection: crate::pdf::SelectedText,
    pub pdf_selection_start: Option<(f64, f64)>,
    pdf_selection_id: u64,
    pub(crate) pdf_selection_page: usize,
    pdf_pointer_drag: PdfPointerDrag,
    pdf_drag_scroll_origin: (f64, f64),
    /// Scale/page-count/hash of the laid-out column. A mismatch re-renders
    /// without moving the scroll offset unless the scale itself changed.
    pdf_layout_scale_bits: Cell<u64>,
    pdf_layout_pages: Cell<usize>,
    pdf_layout_hash: Cell<u64>,
    /// Page layout the page widgets were built for (rows differ per layout).
    pdf_built_layout: Cell<Option<settings_feature::PDFPageLayout>>,
    /// Scroll offset applied once the column's adjustment knows its new upper.
    pdf_scroll_anchor: Cell<Option<f64>>,
    pdf_scroll_anchor_retries: Cell<u8>,
    pub pdf_page: usize,
    pub pdf_scale: f64,
    /// `pi` config dir monitor — restarts the agent when auth/models/
    /// settings change so provider edits apply without an app restart.
    pub agent_config_monitor: Option<gio::FileMonitor>,
    /// Debounce generation for the agent-config monitor (~500ms).
    pub agent_config_generation: Cell<u64>,
    /// What the preview fits to the pane; `None` once the user zooms.
    pub pdf_auto_fit: Option<crate::pdf::PdfFit>,
    /// Wheel travel past the page's edge in single-page layout, in notches.
    pdf_wheel_overscroll: f64,
    pdf_wheel_flipped_at: Option<std::time::Instant>,
    /// Back/Forward through the positions left by following PDF links. Reset
    /// with the viewport when the target changes.
    pdf_history: tex_domain::NavigationHistory<crate::pdf::PdfPosition>,
    /// Find in PDF: the newest search's id and query, its hits, and the
    /// selected hit. Hits are drawn on the pages' selection layers.
    pdf_find_id: u64,
    pdf_find_query: String,
    /// A search is in flight; whether its result scrolls to a hit.
    pdf_find_pending: bool,
    pdf_find_reveal: bool,
    pub(crate) pdf_matches: Vec<crate::pdf::PdfMatch>,
    pub(crate) pdf_match: Option<usize>,
    /// Render keys of the sidebar thumbnails, by page (0: none requested).
    pdf_thumb_keys: RefCell<Vec<u64>>,
    /// Document the outline list and thumbnails were built for.
    pdf_sidebar_hash: Cell<u64>,
    pub(crate) pdf_sidebar_outline: Vec<crate::pdf::PdfOutlineItem>,
    /// Hash of the PDF byte buffer currently loaded in `pdf`.
    pub pdf_hash: u64,
    /// Bumps on every workspace open AND close — reopening the same
    /// project must reset the viewport even for identical PDF bytes.
    pub workspace_epoch: u64,
    /// `(workspace_epoch, retained.source)` of the rendered document —
    /// viewport is preserved only while both match.
    pdf_identity: Option<(u64, String)>,
    /// Set by the coordinator's activity callback; consumed after `handle`.
    pub agent_activity_pending: Rc<Cell<bool>>,
    /// Staged for the coordinator's persist-dirty-sessions callback.
    pub persist_result: Rc<RefCell<Option<Option<String>>>>,
    /// Cached context the coordinator's provider closure reads.
    pub context_cell: Rc<RefCell<crate::agent::AgentContextSnapshot>>,
    /// `on_selection_attachment` → pending attachment update (Option = clear).
    pub attachment_cell: Rc<RefCell<Option<Option<AgentSelectionAttachment>>>>,
    /// `on_synctex_highlight` → (page, x, y, w, h) to draw.
    pub highlight_cell: Rc<RefCell<Option<(i64, f64, f64, f64, f64)>>>,
    /// Invalidates a pending forward-marker removal when a newer navigation
    /// arrives first (the Swift coordinator's highlightTask cancellation).
    pub highlight_generation: Rc<Cell<u64>>,
    /// `on_jump_to` → (line, column) to reveal.
    pub jump_cell: Rc<RefCell<Option<(usize, usize)>>>,
    /// `on_terminal_feed` / `on_terminal_send` queues.
    pub feed_queue: Rc<RefCell<Vec<String>>>,
    pub send_queue: Rc<RefCell<Vec<String>>>,
    /// One-shot flags for refresh scheduling from model callbacks.
    pub snapshot_flag: Rc<Cell<bool>>,
    pub structure_flag: Rc<Cell<bool>>,
    pub active_doc_flag: Rc<Cell<bool>>,
    pub autosave_flag: Rc<Cell<bool>>,
    pub tx: Option<Sender<WorkspaceMessage>>,
    /// Change awaiting the discard confirmation dialog (`discardTarget`).
    pub git_pending_discard: Option<GitChange>,
    /// What the pending row held when its prompt opened; Discard refuses
    /// if the files or index entries changed since.
    pub git_pending_discard_snapshot: Option<crate::git::GitRowSnapshot>,
    /// Stash awaiting the drop confirmation dialog (`dropStashTarget`).
    pub git_pending_stash_drop: Option<git_core::GitStashEntry>,
    /// Guards the branch dropdown's `selected` notify while a refresh
    /// re-splices the model — otherwise the programmatic selection would
    /// read as a user branch switch.
    pub git_branch_updating: Cell<bool>,
    /// Commit message snapshot when an in-flight commit or AI suggestion
    /// started, so late replies never overwrite newer user typing (R6B-07).
    git_commit_started_message: RefCell<Option<(String, u64)>>,
    git_suggest_started_message: RefCell<Option<(String, u64)>>,
    /// True while a local unsaved-changes close dialog is open so autosave
    /// cannot write edits before the user chooses Don't Save (R6B-13).
    autosave_suspended: bool,
    /// Additional CLI/IPC file opens that arrived while a project was loading,
    /// routed once `OpenFinished` lands (R6-39).
    pending_routed_opens: Vec<PathBuf>,
    pending_remote_save: Option<RemoteSaveAction>,
    queued_remote_save: Option<RemoteSaveAction>,
    allow_window_close: bool,
    remote_save_building: bool,
    /// This window's crash-recovery copies (`buffer_recovery`).
    pub(crate) recovery: Option<crate::buffer_recovery::RecoveryWriter>,
    /// Last recorded `(store_dir, project_url, dirty sessions)` signature;
    /// skips 5 s idle re-cloning and re-hashing of unchanged buffers.
    pub(crate) recovery_signature: Option<crate::buffer_recovery::RecoverySignature>,
    /// A crashed window's copies being restored, locked until done.
    pub(crate) recovered: Option<document_session_core::Orphans>,
    pub(crate) restoring: Vec<document_session_core::RecoveredBuffer>,
    /// The file activated for the first of `restoring`.
    pub(crate) restore_requested: Option<String>,
    pub workspace_selection: crate::workspace_ops::WorkspaceSelection,
    pub workspace_visible_order: Vec<String>,
    pub workspace_dir_set: std::collections::HashSet<String>,
    pub(crate) workspace_tree_cache: RefCell<crate::workspace_tree::WorkspaceTreeCache>,
}

fn pdf_render_key(hash: u64, page: usize, scale: f64, invert: bool) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    hash.hash(&mut hasher);
    page.hash(&mut hasher);
    scale.to_bits().hash(&mut hasher);
    invert.hash(&mut hasher);
    let key = hasher.finish();
    if key == 0 { 1 } else { key }
}

/// Battery saver / power-saver profile, read on each edit (cheap: a cached
/// D-Bus property on Unix, one syscall on Windows). Off when unknown.
#[cfg(unix)]
fn low_power_probe() -> std::rc::Rc<dyn Fn() -> bool> {
    let monitor = gio::PowerProfileMonitor::get_default();
    std::rc::Rc::new(move || monitor.is_power_saver_enabled())
}

#[cfg(windows)]
fn low_power_probe() -> std::rc::Rc<dyn Fn() -> bool> {
    #[repr(C)]
    #[derive(Default)]
    struct SystemPowerStatus {
        ac_line_status: u8,
        battery_flag: u8,
        battery_life_percent: u8,
        system_status_flag: u8,
        battery_life_time: u32,
        battery_full_life_time: u32,
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GetSystemPowerStatus(status: *mut SystemPowerStatus) -> i32;
    }
    std::rc::Rc::new(|| {
        let mut status = SystemPowerStatus::default();
        // SystemStatusFlag 1: battery saver is on.
        let read = unsafe { GetSystemPowerStatus(&mut status) } != 0;
        read && status.system_status_flag == 1
    })
}

impl AppState {
    pub(crate) fn new(store: SettingsStore, tx: Sender<WorkspaceMessage>, app_version: String) -> Self {
        let mut model = WorkspaceModel::new();
        model.set_event_sink(tx.clone());
        model.set_live_clock(std::rc::Rc::new(|| {
            (glib::monotonic_time().max(0) as u64) / 1_000
        }));
        model.set_low_power_probe(low_power_probe());
        model.load_recents(&store);
        let appearance = AppearanceSettings::new(store.prefs());
        let language = resolve_language(appearance.language);
        model.language = language;
        let mut state = Self {
            model,
            store,
            appearance,
            agent: None,
            language,
            markdown: MarkdownPreview::new(language),
            terminal_running: false,
            editor: None,
            bibliography_filter: String::new(),
            bibliography_filter_project: None,
            search: None,
            project_search: ProjectSearchState::default(),
            fold: None,
            multi_cursor: None,
            vim_im: RefCell::new(None),
            vim_status: RefCell::new(String::new()),
            git_gutter: None,
            git_gutter_generation: Cell::new(0),
            editor_split: None,
            editor_path: None,
            kept_editors: HashMap::new(),
            first_top: None,
            pending_split_focus: None,
            selection_mark_handler: RefCell::new((glib::WeakRef::new(), None)),
            highlight: RefCell::new(None),
            completion: GhostCompletionCoordinator::new(),
            #[cfg(feature = "equation-preview")]
            equation_preview: crate::equation_preview::EquationPreviewHost::new(),
            focus_next_editor: None,
            rename_prompt: None,
            rename_scans: 0,
            reference_hover: crate::reference_hover::ReferenceHover::new(),
            fold_chip: RefCell::new(None),
            multi_cursor_overlay: RefCell::new(None),
            rendered_agent_revision: Cell::new(0),
            transcript_rendered_at: Cell::new(std::time::Instant::now()),
            transcript_render_pending: Cell::new(false),
            rendered_ai_font_size: Cell::new(0.0),
            rendered_chat_theme: RefCell::default(),
            rendered_transcript_keys: RefCell::new(Vec::new()),
            rendered_picker_key: Cell::new(0),
            rendered_sidebar_keys: Cell::new([0; 4]),
            rendered_bibliography_filter: RefCell::default(),
            rendered_log: RefCell::new(String::new()),
            rendered_issues_key: Cell::new(0),
            build_ui_pending: Cell::new(false),
            git_panel_was_visible: Cell::new(false),
            assistant_was_visible: Cell::new(false),
            env: PlatformEnvironment::make(crate::identity::current().app_id),
            app_version,
            zotero_pick_pending: false,
            active_session: None,
            rendered_structure_revision: Cell::new(0),
            equation_synced_structure: Cell::new(None),
            rendered_pdf_key: Cell::new(0),
            displayed_pdf_key: Cell::new(0),
            pdf_page_keys: RefCell::new(Vec::new()),
            pdf_page_shown: RefCell::new(Vec::new()),
            pdf_pinned_pages: RefCell::new(Vec::new()),
            pending_pdf_highlight: None,
            rendered_files_revision: Cell::new(0),
            rendered_tabs_key: Cell::new(0),
            closed_documents: Vec::new(),
            disk_pending: RefCell::new((HashSet::new(), None)),
            watchers: Vec::new(),
            pdf: None,
            pdf_renderer: PdfRenderer::new(tx.clone()),
            pdf_selection: crate::pdf::SelectedText::default(),
            pdf_selection_start: None,
            pdf_selection_id: 0,
            pdf_selection_page: 0,
            pdf_pointer_drag: PdfPointerDrag::Idle,
            pdf_drag_scroll_origin: (0.0, 0.0),
            pdf_layout_scale_bits: Cell::new(0),
            pdf_layout_pages: Cell::new(0),
            pdf_layout_hash: Cell::new(0),
            pdf_built_layout: Cell::new(None),
            pdf_scroll_anchor: Cell::new(None),
            pdf_scroll_anchor_retries: Cell::new(0),
            pdf_page: 0,
            pdf_scale: 1.5,
            agent_config_monitor: None,
            agent_config_generation: Cell::new(0),
            pdf_auto_fit: Some(crate::pdf::PdfFit::Width),
            pdf_wheel_overscroll: 0.0,
            pdf_wheel_flipped_at: None,
            pdf_history: Default::default(),
            pdf_find_id: 0,
            pdf_find_query: String::new(),
            pdf_find_pending: false,
            pdf_find_reveal: true,
            pdf_matches: Vec::new(),
            pdf_match: None,
            pdf_thumb_keys: RefCell::new(Vec::new()),
            pdf_sidebar_hash: Cell::new(0),
            pdf_sidebar_outline: Vec::new(),
            pdf_hash: 0,
            workspace_epoch: 0,
            pdf_identity: None,
            agent_activity_pending: Rc::new(Cell::new(false)),
            persist_result: Rc::new(RefCell::new(None)),
            context_cell: Rc::new(RefCell::new(Default::default())),
            attachment_cell: Rc::new(RefCell::new(None)),
            highlight_cell: Rc::new(RefCell::new(None)),
            highlight_generation: Rc::new(Cell::new(0)),
            jump_cell: Rc::new(RefCell::new(None)),
            feed_queue: Rc::new(RefCell::new(Vec::new())),
            send_queue: Rc::new(RefCell::new(Vec::new())),
            snapshot_flag: Rc::new(Cell::new(false)),
            structure_flag: Rc::new(Cell::new(false)),
            active_doc_flag: Rc::new(Cell::new(false)),
            autosave_flag: Rc::new(Cell::new(false)),
            tx: Some(tx),
            git_pending_discard: None,
            git_pending_discard_snapshot: None,
            git_pending_stash_drop: None,
            git_branch_updating: Cell::new(false),
            git_commit_started_message: RefCell::new(None),
            git_suggest_started_message: RefCell::new(None),
            autosave_suspended: false,
            pending_routed_opens: Vec::new(),
            pending_remote_save: None,
            queued_remote_save: None,
            allow_window_close: false,
            remote_save_building: false,
            recovery: None,
            recovery_signature: None,
            recovered: None,
            restoring: Vec::new(),
            restore_requested: None,
            workspace_selection: crate::workspace_ops::WorkspaceSelection::default(),
            workspace_visible_order: Vec::new(),
            workspace_dir_set: std::collections::HashSet::new(),
            workspace_tree_cache: RefCell::new(crate::workspace_tree::WorkspaceTreeCache::default()),
        };
        state.wire_model_callbacks();
        // `completion.contextProvider` — reads live workspace state
        // through `STATE` at fire time, so the setting toggle and document
        // switches apply immediately without re-attaching.
        state.completion.set_context_provider(Box::new(|| {
            STATE.with(|s| {
                s.borrow()
                    .as_ref()
                    .and_then(|state| {
                        state
                            .try_borrow()
                            .ok()
                            .map(|st| st.completion_context())
                    })
                    .unwrap_or_default()
            })
        }));
        // Included definitions come from open buffers before disk.
        #[cfg(feature = "equation-preview")]
        state.equation_preview.set_open_text_provider(Box::new(|path| {
            STATE.with(|s| {
                s.borrow()
                    .as_ref()
                    .and_then(|state| state.try_borrow().ok().and_then(|st| st.open_document_text(path).map(String::from)))
            })
        }));
        state.reference_hover.set_source(Box::new(|text, offset| {
            STATE.with(|s| s.borrow().as_ref()?.try_borrow_mut().ok()?.reference_preview(text, offset))
        }));
        #[cfg(feature = "equation-preview")]
        state.reference_hover.yield_to(state.equation_preview.popover());
        state
    }

    /// Re-read imported preferences into the live stores after a settings
    /// backup import — `store`'s encoded blob plus every appearance value.
    /// (On `self`, not the call site: `RefMut`'s deref_mut holds `s` while
    /// `store`/`appearance` split cleanly only through `&mut self`.)
    pub fn reload_imported_settings(&mut self) {
        self.store.reload();
        self.appearance.reload(self.store.prefs());
        self.apply_live_settings();
    }

    /// Wire `WorkspaceModel.on_*` callbacks into the `Rc` side-effect cells.
    fn wire_model_callbacks(&mut self) {
        let highlight = self.highlight_cell.clone();
        self.model.on_synctex_highlight = Some(Box::new(move |p, x, y, w, h| {
            *highlight.borrow_mut() = Some((p, x, y, w, h));
        }));
        let jump = self.jump_cell.clone();
        self.model.on_jump_to = Some(Box::new(move |line, col| {
            *jump.borrow_mut() = Some((line, col));
        }));
        let attachment = self.attachment_cell.clone();
        self.model.on_selection_attachment = Some(Box::new(move |a| {
            *attachment.borrow_mut() = Some(a.map(|(path, start, end, text)| {
                AgentSelectionAttachment {
                    path,
                    start_line: start,
                    end_line: end,
                    text,
                }
            }));
        }));
        let feed = self.feed_queue.clone();
        self.model.on_terminal_feed = Some(Box::new(move |text| {
            feed.borrow_mut().push(text);
        }));
        let send = self.send_queue.clone();
        self.model.on_terminal_send = Some(Box::new(move |cmd| {
            send.borrow_mut().push(cmd);
        }));
        let flag = self.snapshot_flag.clone();
        self.model.on_snapshot_changed = Some(Box::new(move |_| flag.set(true)));
        let flag = self.structure_flag.clone();
        self.model.on_structure_changed = Some(Box::new(move || flag.set(true)));
        let flag = self.active_doc_flag.clone();
        self.model.on_active_document_changed = Some(Box::new(move || flag.set(true)));
        let flag = self.autosave_flag.clone();
        self.model.on_autosave_schedule = Some(Box::new(move || flag.set(true)));

    }

    /// Consume queued side effects written by model callbacks. Runs at the
    /// end of every `dispatch` and on the agent poll tick.
    fn drain_side_effects(&mut self) {
        let feeds: Vec<String> = self.feed_queue.borrow_mut().drain(..).collect();
        for text in feeds {
            self.terminal_feed(&text);
        }
        let sends: Vec<String> = self.send_queue.borrow_mut().drain(..).collect();
        for cmd in sends {
            self.terminal_send(&cmd);
        }
        // Deferred inverse-SyncTeX jump: `apply_inverse_result` parks the
        // target in `pending_jump` while the owning document activates, then
        // `apply_activate` republishes it through `on_jump_to`. Draining here
        // is what lets a cross-file navigation land its caret at all.
        let jump = self.jump_cell.borrow_mut().take();
        if let Some((line, col)) = jump {
            let highlight = self.store.inverse_sync_highlight();
            self.jump_to(line, col, highlight);
        }
        let attachment = self.attachment_cell.borrow_mut().take();
        if let Some(attachment) = attachment {
            self.ensure_agent();
            if let Some(agent) = self.agent.as_mut() {
                agent.update_selection_attachment(attachment);
            }
            self.refresh_selection_chip();
        }
        if self.structure_flag.replace(false) {
            self.refresh_sidebar();
        }
        let active_changed = self.active_doc_flag.replace(false);
        if active_changed {
            // Closing the active tab selects an existing session directly,
            // without ActivateFinished. Bind the editor to that session too.
            let session = self.model.document_snapshot.as_ref().and_then(|snapshot| {
                self.model.registered_sessions.iter().find(|s| s.path() == &snapshot.path).cloned()
            });
            if let Some(session) = session {
                if !self.active_session.as_ref().is_some_and(|active| active.same_session(&session)) {
                    self.attach_session(session);
                }
            } else {
                self.active_session = None;
            }
        }
        if self.snapshot_flag.replace(false) || active_changed {
            self.refresh_after_document_change();
        }
        if active_changed && self.model.has_project() {
            // `agent = coordinator` + `coordinator.prepare()` — the Swift
            // workspace creates and prepares the coordinator inside `open()`.
            self.ensure_agent();
        }
        if self.autosave_flag.replace(false) {
            self.schedule_autosave();
        }
        self.sync_assistant_visibility();
    }

    // ── helpers used by panes.rs ────────────────────────────────────────────

    pub fn editor_font_desc(&self) -> gtk4::pango::FontDescription {
        let mut desc = gtk4::pango::FontDescription::from_string(&self.appearance.font_description());
        if desc.size() <= 0 {
            desc.set_size(12 * gtk4::pango::SCALE);
        }
        desc
    }

    /// `completionContext()` — the fire-time gates for inline completion:
    /// setting toggle, .tex extension, project root for the subprocess
    /// cwd, and the file name that lands in the prompt header.
    fn completion_context(&self) -> CompletionContext {
        let mut context = CompletionContext {
            project_root: self.model.project_url.clone(),
            enabled: self.store.ai_autocompletion(),
            model: self.store.ai_autocompletion_model(),
            is_tex: self
                .model
                .active_document_url
                .as_ref()
                .and_then(|u| u.extension())
                .map(|e| e.eq_ignore_ascii_case("tex"))
                .unwrap_or(false),
            editable: self
                .editor
                .as_ref()
                .map(|e| e.view().is_editable() && !e.has_marked_text())
                .unwrap_or(false)
                && !self.multi_cursor.as_ref().is_some_and(|mc| mc.is_multi()),
            ..Default::default()
        };
        context.file_name = self
            .model
            .document_snapshot
            .as_ref()
            .map(|s| s.path.to_string())
            .or_else(|| {
                self.model
                    .active_document_url
                    .as_ref()
                    .and_then(|u| u.file_name())
                    .map(|n| n.to_string_lossy().into_owned())
            })
            .unwrap_or_else(|| "document.tex".into());
        context
    }

    /// Terminal font: custom family when set, otherwise the editor font.
    pub fn terminal_font_desc(&self) -> gtk4::pango::FontDescription {
        if self.appearance.terminal_font_family.is_empty() {
            return self.editor_font_desc();
        }
        let mut desc = gtk4::pango::FontDescription::from_string(
            &self.appearance.terminal_font_description(),
        );
        if desc.size() <= 0 {
            desc.set_size(13 * gtk4::pango::SCALE);
        }
        desc
    }

    /// Name of the rendered PDF — the basename; the artifact's full
    /// project-relative path stays in `latest_built_pdf_name` for fetch
    /// and download (an editing preview shows its own session file name).
    pub fn pdf_display_name(&self) -> String {
        let shown = match &self.model.retained_pdf {
            Some(r) if self.model.displaying_editing_preview() => Some(r.artifact.as_str()),
            _ => self.model.latest_built_pdf_name.as_deref(),
        };
        shown
            .and_then(|n| std::path::Path::new(n).file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "document.pdf".into())
    }

    /// Saved/opened copies of an editing preview keep its label in the file
    /// name so they are never mistaken for the final PDF.
    pub fn pdf_export_name(&self) -> String {
        let name = self.pdf_display_name();
        if !self.model.displaying_editing_preview() {
            return name;
        }
        let stem = std::path::Path::new(&name)
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or(name);
        format!("{stem} ({}).pdf", tr(self.language, "preview.embedded_label"))
    }

    /// Open External: the built PDF in the system viewer; an editing preview
    /// opens as a labeled copy of the bytes on screen (Pitex never deletes
    /// it, the viewer may still have it open).
    pub fn open_pdf_externally(&self) {
        let path = match self.model.pdf_file_url() {
            Some(path) => path,
            None => {
                let Some(bytes) = self.model.pdf_download_bytes() else { return };
                let written = crate::embedded_preview::create_export_dir().and_then(|dir| {
                    let path = dir.join(self.pdf_export_name());
                    std::fs::write(&path, &bytes).map(|()| path)
                });
                match written {
                    Ok(path) => path,
                    Err(error) => {
                        self.toast(&error.to_string());
                        return;
                    }
                }
            }
        };
        // `workspace.openDocument` — xdg-open; a raw "file://{path}" URI breaks on spaces/%s.
        if let Err(error) = app_ports::WorkspaceOpening::open_document(&self.env.workspace, &path) {
            self.toast(&error.to_string());
        }
    }

    pub fn toast(&self, message: &str) {
        #[cfg(test)]
        LAST_TOAST.set(message.to_string());
        if let Some(overlay) = UI.with(|ui| ui.toast_overlay.borrow().clone()) {
            let toast = adw::Toast::new(message);
            // Airspace: a WebView2 child HWND can't be overdrawn by the
            // in-surface toast layer — the preview hides while one is open.
            // Engines GTK composites itself ignore the hint.
            self.markdown.overlay_opened();
            let markdown = self.markdown.clone();
            toast.connect_dismissed(move |_| markdown.overlay_closed());
            overlay.add_toast(toast);
        }
    }

    pub fn set_console_section(&mut self, section: ConsoleSection) {
        self.model.console_section = section;
        self.refresh_console_visibility();
    }

    pub fn persist_commands(&mut self) {
        self.model.persist_commands(&mut self.store);
        // The exact equation preview follows the build command's engine.
        self.sync_equation_preview();
    }

    pub fn sync_build_entries(&self) {
        UI.with(|ui| {
            if let Some(e) = ui.build_command_entry.borrow().as_ref() {
                e.set_text(&self.model.build_command_text);
            }
            if let Some(e) = ui.custom_command_entry.borrow().as_ref() {
                e.set_text(&self.model.custom_command_text);
            }
        });
    }

    // ── settings mutations ─────────────────────────────────────────────────

    pub fn update_build_prefs(&mut self, f: impl FnOnce(&mut BuildPreferences)) {
        let mut next: PersistedSettings = self.store.settings.clone();
        f(&mut next.build);
        self.store.update_settings(next);
    }

    pub fn update_editor_prefs(&mut self, f: impl FnOnce(&mut EditorPreferences)) {
        let mut next: PersistedSettings = self.store.settings.clone();
        f(&mut next.editor);
        self.store.update_settings(next);
    }

    /// `shellAckBinding` — the approval covers every custom command run
    /// through the login shell, so it does not depend on the fallback command.
    pub fn update_shell_acknowledgement(&mut self, acknowledged: bool) {
        let mut next: PersistedSettings = self.store.settings.clone();
        next.build.custom_shell_acknowledged = acknowledged;
        self.store.update_settings(next);
        self.refresh_shell_warning();
    }

    /// `customCommandBinding` — an empty field disables the login-shell
    /// fallback; the acknowledgement is left as the user set it.
    pub fn set_shell_execution(&mut self, command: &str) {
        let mut next: PersistedSettings = self.store.settings.clone();
        if command.is_empty() {
            next.build.shell_execution = ShellExecutionPreference::Disabled;
        } else {
            next.build.shell_execution = ShellExecutionPreference::Custom {
                command: command.to_string(),
            };
        }
        self.store.update_settings(next);
        self.refresh_shell_warning();
    }

    // ── appearance ─────────────────────────────────────────────────────────

    pub fn apply_theme(&self) {
        let manager = adw::StyleManager::default();
        manager.set_color_scheme(match self.appearance.theme {
            Theme::Dark => adw::ColorScheme::ForceDark,
            Theme::Light => adw::ColorScheme::ForceLight,
            Theme::System => adw::ColorScheme::Default,
        });
        // Unset role colors default to the effective mode's palette, so the
        // scheme must be in place before `stored_hex` reads below.
        self.appearance.resolved_dark.set(manager.is_dark());
        self.sync_equation_preview();
        if self.agent.is_some() {
            // Assistant rows draw math ink and code colors from the palette.
            schedule_transcript_render(Duration::ZERO);
        }
        // Generate a GtkSourceView style scheme from the palette — the
        // native mechanism for editor/gutter/line-number colors.
        let prefs = self.store.prefs();
        if let Some(search) = &self.search {
            let (r, g, b, _) = self.appearance.color(prefs, AppearanceColorRole::FoldAccent);
            search.set_current_highlight(gdk::RGBA::new(r as f32, g as f32, b as f32, 0.50));
        }
        let scheme_xml = style_scheme_xml(&self.appearance, prefs);
        if let Some(display) = gdk::Display::default() {
            // One provider for the process, reloaded in place — adding a new
            // one per call (every document switch) piled up providers that
            // GTK re-matched on every style lookup.
            let (provider, fresh) = THEME_PROVIDER.with(|slot| {
                let mut slot = slot.borrow_mut();
                match slot.as_ref() {
                    Some(provider) => (provider.clone(), false),
                    None => (slot.insert(gtk4::CssProvider::new()).clone(), true),
                }
            });
            let bg = self.appearance.stored_hex(prefs, AppearanceColorRole::EditorBackground);
            let fg = self.appearance.stored_hex(prefs, AppearanceColorRole::BodyText);
            let family = css_font_family(&self.appearance.font_family);
            let size = self.appearance.font_size.max(1.0);
            // Diff cell tints — `NSColor.systemRed`/`systemGreen` at the
            // macOS `.opacity(0.16)` row alpha, light then dark.
            let (removed, added) = if self.appearance.effective_dark() {
                ("rgba(255, 69, 58, 0.16)", "rgba(48, 209, 88, 0.16)")
            } else {
                ("rgba(255, 59, 48, 0.16)", "rgba(40, 205, 65, 0.16)")
            };
            provider.load_from_data(&format!(
                ".pitex-editor, .pitex-editor text {{ background-color: {bg}; color: {fg}; caret-color: {fg}; font-family: {family}; font-size: {size}pt; }}
                 .pitex-diff-removed {{ background-color: {removed}; }}
                 .pitex-diff-added {{ background-color: {added}; }}
                 .pitex-diff-empty {{ background-color: alpha(currentColor, 0.05); }}
                 .pitex-diff-fold {{ background-color: alpha(currentColor, 0.10); padding: 4px 0; }}
                 .pitex-diff-filehdr {{ background-color: alpha(currentColor, 0.08); border-radius: 0; }}
                 .pitex-diff-chip {{ background-color: alpha(currentColor, 0.15); border-radius: 999px; padding: 1px 6px; }}
                 .pitex-mode-edits > button {{ background-color: alpha(#e5a50a, 0.25); box-shadow: inset 0 0 0 1px alpha(#e5a50a, 0.8); }}
                 .pitex-todos {{ padding: 4px 8px; }}
                 .pitex-queue {{ padding: 4px 8px; }}
                 .pitex-turn-error {{ padding: 8px 10px; border: 1px solid alpha(@error_color, 0.5); }}
                 .pitex-rewind-card {{ padding: 8px 10px; }}
                 .pitex-turn-summary > title {{ opacity: 0.75; }}
                 .pitex-turn-folded {{ margin-left: 10px; padding-left: 8px; border-left: 2px solid alpha(currentColor, 0.12); }}
                 .pitex-subagent-children {{ padding-left: 8px; border-left: 2px solid alpha(@accent_color, 0.35); }}
                 levelbar.pitex-meter block.filled {{ background-color: alpha(currentColor, 0.55); }}
                 levelbar.pitex-meter-warning block.filled {{ background-color: @warning_color; }}
                 levelbar.pitex-meter-danger block.filled {{ background-color: @error_color; }}
                 .pitex-composer-frame {{ border: 1px solid alpha(currentColor, 0.18); border-radius: 8px; }}
                 .pitex-composer-frame:focus-within {{ border-color: @accent_color; }}
                 textview.pitex-composer, textview.pitex-composer text {{ background-color: transparent; }}
                 .pitex-image-chip {{ background-color: alpha(currentColor, 0.08); border-radius: 6px; padding: 2px 4px 2px 2px; }}
                 .pitex-history-badge {{ background-color: alpha(currentColor, 0.10); border-radius: 999px; padding: 0 6px; }}
                 .pitex-history-badge-other {{ background-color: alpha(@accent_color, 0.18); }}
                 .pitex-md-code {{ background-color: alpha(currentColor, 0.06); border-radius: 6px; padding: 2px 8px 6px 8px; }}
                 .pitex-md-quote {{ border-left: 3px solid alpha(currentColor, 0.25); padding-left: 8px; }}
                 .pitex-md-cell {{ padding: 2px 0; border-bottom: 1px solid alpha(currentColor, 0.10); }}
                 textview.pitex-md-text, textview.pitex-md-text text {{ background-color: transparent; }}
                 .pitex-ws-row {{ border-radius: 5px; padding: 1px 4px; }}
                 .pitex-ws-selected {{ background-color: alpha(@accent_color, 0.20); }}
                 .pitex-ws-focused {{ outline: 1px solid alpha(@accent_color, 0.65); }}
                 .pitex-ws-drop-target {{ background-color: alpha(@accent_color, 0.25); outline: 1px dashed @accent_color; border-radius: 5px; }}"
            ));
            if fresh {
                gtk4::style_context_add_provider_for_display(
                    &display,
                    &provider,
                    gtk4::STYLE_PROVIDER_PRIORITY_APPLICATION,
                );
            }
        }
        // Rewrite + rescan only when the generated scheme changed: the
        // rescan re-reads every scheme file on the search path, and the
        // path itself was appended again on each call.
        let manager = sourceview5::StyleSchemeManager::default();
        let changed = SCHEME_XML.with(|last| last.borrow().as_deref() != Some(scheme_xml.as_str()));
        if changed {
            let scheme_dir = dirs::cache_dir()
                .unwrap_or_else(std::env::temp_dir)
                .join(crate::identity::current().xdg_dir_name)
                .join("schemes");
            let _ = std::fs::create_dir_all(&scheme_dir);
            if std::fs::write(scheme_dir.join("pitex-theme.xml"), &scheme_xml).is_err() {
                return;
            }
            if !SCHEME_PATH_ADDED.with(|added| added.replace(true)) {
                manager.append_search_path(&scheme_dir.to_string_lossy());
            }
            manager.force_rescan();
            SCHEME_XML.with(|last| *last.borrow_mut() = Some(scheme_xml));
        }
        if let (Some(scheme), Some(editor)) = (manager.scheme("pitex-dynamic"), &self.editor) {
            editor.buffer().set_style_scheme(Some(&scheme));
        }
        if let Some(scheme) = manager.scheme("pitex-dynamic") {
            UI.with(|ui| {
                if let Some(view) = ui.split_view.borrow().as_ref() {
                    if let Ok(buf) = view.buffer().downcast::<sourceview5::Buffer>() {
                        buf.set_style_scheme(Some(&scheme));
                    }
                }
            });
        }
    }

    /// GtkSourceView style schemes don't cover all eleven roles, so token
    /// colors also go through TextTags created lazily by the adapter —
    /// this (re)colors them after the palette changes.
    fn apply_tag_colors(&self) {
        let Some(editor) = &self.editor else { return };
        let table = editor.buffer().tag_table();
        let prefs = self.store.prefs();
        for kind in token_kinds() {
            let name = editor_feature::decoration_tag_name(&kind);
            if let Some(tag) = table.lookup(&name) {
                let hex = self
                    .appearance
                    .stored_hex(prefs, color_role_for(&kind));
                if let Some((r, g, b, _a)) = crate::settings::parse_hex_color(&hex) {
                    // Runs after every highlight pass: re-setting an equal
                    // color still emits `changed`, which makes GTK drop the
                    // cached line layouts of the view and minimap.
                    let color = gdk::RGBA::new(r as f32, g as f32, b as f32, 1.0);
                    if !tag.is_foreground_set() || tag.foreground_rgba().as_ref() != Some(&color) {
                        tag.set_foreground_rgba(Some(&color));
                    }
                }
            }
        }
        if let Some(tag) = table.lookup(ENV_MATCH_TAG) {
            let (r, g, b, a) = self.appearance.color(prefs, AppearanceColorRole::BracketMatch);
            let color = gdk::RGBA::new(r as f32, g as f32, b as f32, a as f32);
            if !tag.is_background_set() || tag.background_rgba().as_ref() != Some(&color) {
                tag.set_background_rgba(Some(&color));
            }
        }
        if let Some(mc) = &self.multi_cursor {
            let (sr, sg, sb, sa) = self.appearance.color(prefs, AppearanceColorRole::BracketMatch);
            let (cr, cg, cb, ca) = self.appearance.color(prefs, AppearanceColorRole::BodyText);
            mc.set_colors(
                gdk::RGBA::new(sr as f32, sg as f32, sb as f32, sa as f32),
                gdk::RGBA::new(cr as f32, cg as f32, cb as f32, ca as f32),
            );
        }
    }

    /// Highlights the matching `\begin{...}` / `\end{...}` pair when the caret
    /// sits on either command, using the Bracket Match appearance color.
    pub fn update_env_match(&self) {
        let Some(editor) = &self.editor else { return };
        let buffer = editor.buffer();
        let table = buffer.tag_table();
        if let Some(tag) = table.lookup(ENV_MATCH_TAG) {
            buffer.remove_tag(&tag, &buffer.start_iter(), &buffer.end_iter());
        }
        let highlight = self.highlight.borrow();
        let Some(current) = highlight.as_ref() else { return };
        let index = current.index.borrow();
        if index.dialect() != TeXDialect::Latex {
            return;
        }
        // Skip while the live buffer is ahead of the debounced syntax index;
        // `rehighlight()` repaints once the index catches up.
        if editor.committed_revision() != current.revision() {
            return;
        }
        let text = current.text().as_str();
        let insert = buffer.iter_at_mark(&buffer.get_insert());
        let line = insert.line().max(0) as usize;
        let col = insert.line_offset().max(0) as usize;
        let Some(line_start) = index.line_start(line) else { return };
        let cursor_byte = line_start
            + text[line_start..]
                .char_indices()
                .nth(col)
                .map_or(text.len() - line_start, |(idx, _)| idx);
        let Some((open, close)) = index.matching_environment_pair(text, cursor_byte) else {
            return;
        };
        let tag = table.lookup(ENV_MATCH_TAG).unwrap_or_else(|| {
            let tag = gtk4::TextTag::new(Some(ENV_MATCH_TAG));
            let (r, g, b, a) = self.appearance.color(self.store.prefs(), AppearanceColorRole::BracketMatch);
            tag.set_background_rgba(Some(&gdk::RGBA::new(r as f32, g as f32, b as f32, a as f32)));
            table.add(&tag);
            tag
        });
        for span in [open, close] {
            if span.end > text.len() {
                continue;
            }
            let start_off = text[..span.start].chars().count() as i32;
            let end_off = start_off + text[span.clone()].chars().count() as i32;
            let s = buffer.iter_at_offset(start_off);
            let e = buffer.iter_at_offset(end_off);
            buffer.apply_tag(&tag, &s, &e);
        }
    }

    pub fn apply_editor_preferences(&self) {
        let Some(editor) = &self.editor else { return };
        let settings = &self.store.settings.editor;
        editor.view().set_tab_width(settings.tab_width as u32);
        editor.view().set_wrap_mode(if settings.wraps_lines {
            gtk4::WrapMode::Word
        } else {
            gtk4::WrapMode::None
        });
        editor.view().set_insert_spaces_instead_of_tabs(settings.inserts_spaces);
        editor.view().set_auto_indent(true);
        editor.view().set_highlight_current_line(true);
        editor.view().set_show_line_numbers(true);
        editor.buffer().set_highlight_matching_brackets(true);
        if let Some(fold) = &self.fold {
            fold.set_enabled(self.store.code_folding());
        }
        self.sync_vim_mode();
        let font = self.terminal_font_desc();
        UI.with(|ui| {
            if let Some(map) = ui.minimap.borrow().as_ref() {
                map.set_visible(self.store.minimap());
            }
            if let Some(term) = ui.terminal.borrow().as_ref() {
                term.set_font(Some(&font));
            }
        });
        // The ghost label tracks the editor font so suggestion text and
        // document text share family and size.
        self.completion.refresh_font(&self.editor_font_desc());
        self.sync_equation_preview();
        self.sync_split_pane();
    }

    /// Updates or drops `editor_split` when files or folders are moved/renamed.
    pub fn adopt_split_after_moves(&mut self, moves: &[(PathBuf, PathBuf)]) {
        let Some(split) = self.editor_split.as_mut() else { return };
        let other = crate::model::standardize(split.other.clone());
        for (old, new) in moves {
            let old_s = crate::model::standardize(old.clone());
            let new_s = crate::model::standardize(new.clone());
            if other == old_s {
                split.other = new_s;
                self.sync_split_pane();
                return;
            }
            if let Ok(rel) = other.strip_prefix(&old_s) {
                split.other = crate::model::standardize(new.join(rel));
                self.sync_split_pane();
                return;
            }
        }
    }

    /// Drops `editor_split` when its passive file (or a parent folder) is removed.
    pub fn drop_split_under(&mut self, paths: &[PathBuf]) {
        let Some(split) = &self.editor_split else { return };
        let other = crate::model::standardize(split.other.clone());
        if paths.iter().any(|p| {
            let s = crate::model::standardize(p.clone());
            other == s || other.starts_with(&s)
        }) {
            self.editor_split = None;
            self.cancel_pending_split_focus();
            self.sync_split_pane();
        }
    }

    fn cancel_pending_split_focus(&mut self) {
        if self.pending_split_focus.take().is_some() {
            if let Some(editor) = &self.editor {
                editor.view().set_editable(true);
            }
        }
    }

    /// Swaps `editor_split` when `path` is already shown in the passive pane,
    /// so jump-to-line navigation focuses it instead of duplicating it.
    pub fn swap_split_if_passive(&mut self, path: &Path) {
        let std_path = crate::model::standardize(path.to_path_buf());
        if editor_feature::editor_split::EditorSplit::activation(
            &std_path,
            self.model.active_document_url.as_deref(),
            self.editor_split.as_ref(),
        ) == editor_feature::editor_split::SplitActivation::Swap
        {
            if let (Some(split), Some(active)) = (self.editor_split.clone(), self.model.active_document_url.clone()) {
                self.editor_split = Some(split.swapped(&active));
            }
        }
    }

    pub fn toggle_split_editor(&mut self) {
        self.editor_split = editor_feature::editor_split::EditorSplit::toggled(
            self.editor_split.as_ref(),
            self.model.active_document_url.as_deref(),
        );
        if self.editor_split.is_none() {
            self.cancel_pending_split_focus();
        }
        self.sync_split_pane();
    }

    pub fn focus_passive_pane(&mut self) {
        self.focus_passive_pane_at(None);
    }

    pub fn focus_passive_pane_at(&mut self, char_offset: Option<usize>) {
        let (Some(split), Some(active)) = (self.editor_split.clone(), self.model.active_document_url.clone()) else {
            return;
        };
        let target = split.other.clone();
        let std_active = crate::model::standardize(active.clone());
        let std_target = crate::model::standardize(target.clone());
        if std_target == std_active {
            self.pending_split_focus = None;
            self.editor_split = Some(split.swapped(&active));
            self.sync_split_pane();
            self.place_caret(char_offset);
            return;
        }
        // Suspend editing on the outgoing document while the clicked document
        // activates asynchronously, so typing before attachment cannot mutate it.
        if let Some(editor) = &self.editor {
            editor.view().set_editable(false);
        }
        self.pending_split_focus = Some(PendingSplitFocus {
            target: std_target,
            outgoing: active,
            char_offset,
        });
        if let Some(tx) = self.tx.clone() {
            self.model.activate_document(target, tx);
        }
        if !self.model.is_activating() {
            self.cancel_pending_split_focus();
        }
        self.drain_side_effects();
        self.refresh_after_document_change();
    }

    /// Focuses the editor, with the caret at `char_offset` and no fold over it.
    fn place_caret(&self, char_offset: Option<usize>) {
        let Some(editor) = &self.editor else { return };
        if let Some(offset) = char_offset {
            let buffer = editor.buffer();
            let offset = offset.min(buffer.char_count() as usize);
            if let Some(fold) = &self.fold {
                fold.reveal(&[offset..offset]);
            }
            buffer.place_cursor(&buffer.iter_at_offset(offset as i32));
            editor.view().scroll_mark_onscreen(&buffer.get_insert());
        }
        editor.view().grab_focus();
    }

    /// Synchronizes the passive split pane's visibility, side placement, header
    /// label, buffer text, and editor preferences.
    pub fn sync_split_pane(&self) {
        let settings = &self.store.settings.editor;
        UI.with(|ui| {
            let (Some(paned), Some(editor_row), Some(split_box), Some(header), Some(view)) = (
                ui.split_paned.borrow().clone(),
                ui.editor_row.borrow().clone(),
                ui.split_box.borrow().clone(),
                ui.split_header.borrow().clone(),
                ui.split_view.borrow().clone(),
            ) else {
                return;
            };
            let Some(split) = &self.editor_split else {
                if paned.start_child().as_ref() != Some(editor_row.upcast_ref()) {
                    paned.set_start_child(None::<&gtk4::Widget>);
                    paned.set_end_child(None::<&gtk4::Widget>);
                    paned.set_start_child(Some(&editor_row));
                } else if paned.end_child().is_some() {
                    paned.set_end_child(None::<&gtk4::Widget>);
                }
                split_box.set_visible(false);
                return;
            };
            let name = split
                .other
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            header.set_text(&name);
            let text = self
                .open_document_text(&split.other)
                .or_else(|| WorkspaceModel::read_exact_utf8(&split.other).ok().map(DocumentText::from))
                .unwrap_or_default();
            let buf = view.buffer();
            let (shown_path, shown) = ui.split_shown.replace((split.other.clone(), text.clone()));
            if shown != text {
                if shown_path == split.other {
                    // Only the changed span, so the pane keeps its scroll
                    // position. The active buffer cannot be shared instead:
                    // its tags hide the active pane's folded lines.
                    let change = app_ports::DocumentMutation::between(&shown, &text, 0);
                    let at = |utf16| buf.iter_at_offset(shown.utf16_to_char(utf16).unwrap() as i32);
                    let start = change.range.location;
                    let (mut from, mut to) = (at(start), at(start + change.range.length));
                    buf.begin_irreversible_action();
                    buf.delete(&mut from, &mut to);
                    buf.insert(&mut from, &change.replacement);
                    buf.end_irreversible_action();
                } else {
                    buf.set_text(&text);
                }
            }
            view.set_tab_width(settings.tab_width as u32);
            view.set_wrap_mode(if settings.wraps_lines {
                gtk4::WrapMode::Word
            } else {
                gtk4::WrapMode::None
            });
            view.set_show_line_numbers(true);
            split_box.set_visible(true);
            let want_start: gtk4::Widget = if split.focus_right {
                split_box.clone().upcast()
            } else {
                editor_row.clone().upcast()
            };
            let want_end: gtk4::Widget = if split.focus_right {
                editor_row.clone().upcast()
            } else {
                split_box.clone().upcast()
            };
            if paned.start_child().as_ref() != Some(&want_start)
                || paned.end_child().as_ref() != Some(&want_end)
            {
                paned.set_start_child(None::<&gtk4::Widget>);
                paned.set_end_child(None::<&gtk4::Widget>);
                paned.set_start_child(Some(&want_start));
                paned.set_end_child(Some(&want_end));
            }
        });
    }

    fn detach_vim_mode(&self) {
        if let Some((im, ctrl)) = self.vim_im.borrow_mut().take() {
            ctrl.set_im_context(None::<&gtk4::IMContext>);
            im.set_client_widget(None::<&gtk4::Widget>);
            if let Some(editor) = &self.editor {
                editor.view().remove_controller(&ctrl);
                editor.view().set_overwrite(false);
            }
        }
        self.vim_status.borrow_mut().clear();
    }

    /// Attaches or detaches `sourceview5::VimIMContext` on the active editor
    /// view to match `settings.vim_mode()`. When disabled, no IM controller
    /// sits on the view so system IME / IBus runs untouched.
    pub fn sync_vim_mode(&self) {
        let Some(editor) = &self.editor else {
            self.detach_vim_mode();
            return;
        };
        let want = self.store.vim_mode();
        let has = self.vim_im.borrow().is_some();
        if want == has {
            return;
        }
        let view = editor.view();
        if !want {
            self.detach_vim_mode();
            return;
        }
        let im = sourceview5::VimIMContext::new();
        im.set_client_widget(Some(view));
        let update_status = |ctx: &sourceview5::VimIMContext| {
            // Use GObject properties (Option<String>) instead of the C getters:
            // sourceview5 0.8's getters assume non-null and abort on NULL.
            let bar = ctx.get_property_command_bar_text().unwrap_or_default();
            let cmd: String = ctx.property::<Option<String>>("command-text").unwrap_or_default();
            let label = if !bar.is_empty() {
                bar.to_string()
            } else if !cmd.is_empty() {
                format!("NORMAL  {}", cmd)
            } else {
                "NORMAL".to_owned()
            };
            with_app_state_mut(move |st| {
                if st.vim_im.borrow().is_some() {
                    *st.vim_status.borrow_mut() = label;
                    st.refresh_footer();
                }
            });
        };
        im.connect_command_bar_text_notify(update_status);
        im.connect_command_text_notify(update_status);
        im.connect_write(|_, _, _| {
            with_app_state_mut(|st| st.save_action());
        });
        im.connect_execute_command(|_, command| {
            let cmd = command.trim().trim_start_matches(':');
            match cmd {
                "w" | "write" => {
                    with_app_state_mut(|st| st.save_action());
                    true
                }
                "q" | "q!" | "quit" => {
                    with_app_state_mut(|st| st.close_tab_action());
                    true
                }
                "wq" | "x" => {
                    with_app_state_mut(|st| {
                        st.save_action();
                        st.close_tab_action();
                    });
                    true
                }
                _ => false,
            }
        });
        let ctrl = gtk4::EventControllerKey::new();
        ctrl.set_propagation_phase(gtk4::PropagationPhase::Capture);
        view.add_controller(ctrl.clone());
        ctrl.set_im_context(Some(&im));
        im.set_client_widget(Some(view));
        *self.vim_status.borrow_mut() = "NORMAL".to_owned();
        *self.vim_im.borrow_mut() = Some((im, ctrl));
    }

    /// Unsaved text of an open document — the equation preview reads
    /// included definitions from buffers before disk.
    pub fn open_document_text(&self, path: &std::path::Path) -> Option<DocumentText> {
        let root = self.model.project_url.as_ref()?;
        let relative = WorkspaceModel::relative_path(path, root).ok()?;
        self.model
            .registered_sessions
            .iter()
            .find(|session| session.path() == &relative)
            .map(|session| session.snapshot().text)
    }

    /// Push settings, theme, font, build command and main file to the
    /// equation preview — each part is a no-op when unchanged.
    #[cfg(feature = "equation-preview")]
    pub fn sync_equation_preview(&self) {
        use editor_feature::equation_preview::{EquationPreviewAppearance, EquationPreviewScheme, EquationPreviewSettings};
        let settings = EquationPreviewSettings::from_persisted(
            self.store.equation_preview_enabled(),
            self.store.equation_preview_while_typing(),
            self.store.equation_preview_placement(),
            self.store.equation_preview_renderer(),
            self.store.equation_preview_delay_milliseconds(),
        );
        let manager = adw::StyleManager::default();
        let scheme = match (manager.is_high_contrast(), manager.is_dark()) {
            (true, true) => EquationPreviewScheme::HighContrastDark,
            (true, false) => EquationPreviewScheme::HighContrastLight,
            (false, true) => EquationPreviewScheme::Dark,
            (false, false) => EquationPreviewScheme::Light,
        };
        // Math reads best a little larger than body text.
        let appearance = EquationPreviewAppearance { scheme, font_size: self.appearance.font_size.max(1.0) + 3.0 };
        self.equation_preview.set_language(self.language);
        let exact_command = effective_exact_equation_command(self.model.exact_equation_profile(&self.store));
        self.equation_preview.sync(
            settings,
            appearance,
            &exact_command,
            self.model.build_source_url(),
        );
    }

    #[cfg(not(feature = "equation-preview"))]
    pub fn sync_equation_preview(&self) {}

    /// `rehighlight()` — re-tokenize and push decorations + structure.
    /// Colors, spelling and folds after a typing pause. The syntax index
    /// re-lexes only around what changed since the last pass, the editor
    /// repaints only that range on the lines it shows, and the folds are
    /// rebuilt from the index's marks only when a mark or a line break
    /// changed.
    pub fn rehighlight(&self) {
        let Some(editor) = &self.editor else { return };
        // The editor's session, not the published snapshot: a reload or an
        // outside edit reaches the session before the model.
        let newest = self.active_session.as_ref().map(|session| session.snapshot());
        let Some(snapshot) = newest.as_ref().or(self.model.document_snapshot.as_ref()) else { return };
        // The editor paints only the revision it holds; the index must not
        // move past it while its painter is in use. A save moves the
        // session's revision ahead of the editor's with the same text.
        let revision = editor.committed_revision();
        if revision != snapshot.revision && editor.committed_text() != snapshot.text {
            self.apply_tag_colors();
            return;
        }
        let dialect = dialect_for(self.model.active_document_url.as_deref());
        // Markdown gets no lexer — the LaTeX tokenizer would grey out
        // everything after a `%`.
        if self.model.active_is_markdown() {
            self.highlight.replace(None);
            if let Some(fold) = &self.fold { fold.recompute_with_tokens(&snapshot.text, &[]); }
            let painter = Rc::new(crate::highlight::Highlighter { index: None, spell: None });
            editor.apply_highlight(revision, painter, None);
            self.apply_tag_colors();
        } else {
            // `% !TEX spellcheck = en_GB` in the document's header picks its dictionary.
            let spell_language = (self.store.spell_check() && dialect == TeXDialect::Latex && !snapshot.text.is_empty())
                .then(|| {
                    crate::spell::document_language(
                        build_core::TeXMagicComments::parse_header(&snapshot.text).spellcheck,
                        self.store.spell_check_language(),
                    )
                });
            let mut highlight = self.highlight.borrow_mut();
            let update = crate::highlight::Highlight::update(&mut highlight, &snapshot.text, dialect, spell_language);
            highlight.as_mut().unwrap().set_revision(revision);
            let current = highlight.as_ref().unwrap();
            if let Some(fold) = &self.fold {
                match &update {
                    Some(update) if !update.fold_touched => fold.cancel_scheduled_recompute(),
                    _ => fold.recompute_from_index(&current.index.borrow(), &snapshot.text),
                }
            }
            editor.apply_highlight(revision, current.painter(), update.map(|update| update.changed));
            drop(highlight);
            self.apply_tag_colors();
            self.update_env_match();
        }
        self.refresh_merge_conflict_banner(snapshot.text.as_str());
        self.sync_split_pane();
    }

    /// Debounced variant — Swift's `scheduleHighlight` (`ANALYSIS_DEBOUNCE`),
    /// delivered through `schedule_rehighlight`/`schedule_autosave` so the
    /// timer callbacks re-borrow `AppState` lazily.

    // ── document/session wiring ────────────────────────────────────────────

    /// Build a `SessionClient` bridging the adapter to the canonical
    /// `DocumentSession`, mirroring `EditorMacAdapter.make(session:)`.
    /// `on_applied` is invoked on the main context after the session accepts
    /// a mutation so the model can resynchronize.
    fn session_client(
        session: document_session_core::DocumentSession,
        on_applied: impl Fn(DocumentSaveState) + 'static,
    ) -> Rc<dyn SessionClient> {
        let snap_session = session.clone();
        let submit_session = session.clone();
        Rc::new(FnSessionClient::new(
            move || {
                let s = snap_session.snapshot();
                app_ports::DocumentSnapshot {
                    revision: s.revision,
                    text: s.text,
                }
            },
            move |mutation| {
                let result = submit_session.apply(
                    DocumentMutation::ReplaceRange {
                        utf16_offset: mutation.range.location,
                        utf16_length: mutation.range.length,
                        text: mutation.replacement.clone(),
                    },
                    mutation.base_revision,
                );
                match result {
                    Ok(snapshot) => {
                        on_applied(snapshot.save_state);
                        DocumentMutationResult::Applied(app_ports::DocumentSnapshot {
                            revision: snapshot.revision,
                            text: snapshot.text,
                        })
                    }
                    Err(document_session_core::DocumentSessionError::StaleRevision { .. }) => {
                        let s = submit_session.snapshot();
                        DocumentMutationResult::Rejected {
                            current: app_ports::DocumentSnapshot {
                                revision: s.revision,
                                text: s.text,
                            },
                        }
                    }
                    Err(_) => {
                        let s = submit_session.snapshot();
                        DocumentMutationResult::Rejected {
                            current: app_ports::DocumentSnapshot {
                                revision: s.revision,
                                text: s.text,
                            },
                        }
                    }
                }
            },
        ))
    }

    /// Pull the adapter-committed snapshot into the model + refresh derived
    /// UI (structure, decorations, footer). Called via the session client.
    pub fn sync_snapshot_from_session(&mut self) {
        if self.closing_remote_workspace() { return; }
        if let Some(session) = self.active_session.clone() {
            self.model.document_snapshot = Some(session.snapshot());
        }
        // Lint and grammar lines name the text they checked (LX-25).
        if self.model.retire_stale_checker_issues() {
            self.refresh_issues();
        }
        // Live compile — real text changes queue a build; saves and
        // snapshot republishes carry the same text revision and skip it.
        let requests = self.model.note_source_edit(&self.store);
        self.model
            .dispatch_live_requests(requests, &self.store, self.language);
        self.arm_live_timer();
        self.arm_embedded_timer();
        // Schedule highlighting before structure refresh so the incremental
        // syntax index updates first and structure reuses its word count.
        self.schedule_rehighlight();
        self.schedule_structure_refresh();
        self.refresh_after_document_change();
        // The selection the model holds predates this text.
        self.sync_editor_selection();
        self.model.sync_selection_attachment();
        self.schedule_autosave();
    }

    /// (Re)arm the live-compile debounce. The delay comes from the
    /// scheduler's pending deadline — an IME composition or an in-flight
    /// run retries at the scheduler's bounded rate instead of dropping
    /// the edit.
    fn arm_live_timer(&mut self) {
        LIVE_SOURCE.with(|s| {
            if let Some(id) = s.borrow_mut().take() {
                id.remove();
            }
        });
        let composing = self
            .editor
            .as_ref()
            .map(|e| e.has_marked_text())
            .unwrap_or(false);
        let Some(delay) = self.model.live_poll_delay(composing) else {
            return;
        };
        let id = glib::timeout_add_local_once(
            Duration::from_millis(delay.max(1)),
            live_timer_fire,
        );
        LIVE_SOURCE.with(|s| *s.borrow_mut() = Some(id));
    }

    /// Pushes live-compile settings into the scheduler and performs any
    /// resulting requests — used by the settings rows, the toolbar toggle
    /// and a settings import.
    pub fn apply_live_settings(&mut self) {
        let requests = self.model.sync_live_settings(&self.store);
        self.model
            .dispatch_live_requests(requests, &self.store, self.language);
        self.arm_live_timer();
        self.arm_embedded_timer();
        self.refresh_preview_label();
        self.refresh_build_ui();
    }

    /// `scheduleAutosave` — every edit cancels the active document's
    /// pending timer and re-arms a fresh one, so the save lands
    /// `autoSaveDelay` seconds after its last change. The timer is armed
    /// only while autosave is enabled and the document is dirty with
    /// read-write access, and it saves the document that armed it even
    /// after another tab became active.
    fn schedule_autosave(&self) {
        if self.autosave_suspended {
            return;
        }
        let Some(session) = self.active_session.clone() else {
            return;
        };
        // `autosaveTask?.cancel()` — a new edit always restarts the full delay.
        cancel_autosaves(|armed| armed.same_session(&session));
        // guard settings.autoSave && saveState == .dirty && lease == .readWrite
        if !(self.store.auto_save() && self.model.remote.is_none() && self.model.can_save()) {
            return;
        }
        self.arm_autosave_for_session(session);
    }

    fn arm_autosave_for_session(&self, session: DocumentSession) {
        let delay = self.store.auto_save_delay().max(1) as u64;
        let origin = CallbackOrigin {
            epoch: self.workspace_epoch,
            session: Some(session.clone()),
        };
        let armed = session.clone();
        let id = glib::timeout_add_local_once(Duration::from_secs(delay), move || {
            AUTOSAVE_SOURCES.with(|s| {
                s.borrow_mut()
                    .retain(|(pending, _)| !pending.same_session(&armed))
            });
            with_app_state_mut(move |st| st.autosave(&origin));
        });
        AUTOSAVE_SOURCES.with(|s| s.borrow_mut().push((session, id)));
    }

    pub(crate) fn rearm_autosaves(&self) {
        if self.autosave_suspended || !self.store.auto_save() || self.model.remote.is_some() || !self.model.read_write {
            return;
        }
        for session in &self.model.registered_sessions {
            if session.snapshot().save_state == DocumentSaveState::Dirty {
                cancel_autosaves(|armed| armed.same_session(session));
                self.arm_autosave_for_session(session.clone());
            }
        }
    }

    /// The save an autosave timer armed for `origin`'s document. The active
    /// document saves as usual (`save()` re-checks `canSave`); a background
    /// one only while its workspace and session are still open and it is
    /// still dirty, so a discarded, closed or conflicted draft is never
    /// written back.
    fn autosave(&mut self, origin: &CallbackOrigin) {
        if self.autosave_suspended
            || !self.origin_workspace_is_open(origin)
            || self.model.remote.is_some()
            || !self.store.auto_save()
        {
            return;
        }
        if self.origin_is_active(origin) {
            self.model.save();
            self.refresh_after_document_change();
            return;
        }
        let (Some(session), Some(root)) = (&origin.session, self.model.project_url.clone()) else {
            return;
        };
        let open = self
            .model
            .registered_sessions
            .iter()
            .any(|open| open.same_session(session));
        if !open || session.snapshot().save_state != DocumentSaveState::Dirty {
            return;
        }
        let url = root.join(session.path().raw_value());
        if let Some(error) = self
            .model
            .persist_dirty_sessions_matching(|file| file == url)
        {
            self.toast(&error);
        }
        self.refresh_after_document_change();
    }

    /// Attach a session to the (single) editor adapter — mirrors the macOS
    /// environment rebuilding `adapter` when the active document changes.
    pub fn attach_session(&mut self, session: DocumentSession) {
        self.active_session = Some(session.clone());
        let local_save = self.model.remote.is_none() && self.model.read_write;
        let client = Self::session_client(session, move |save_state| {
            // Ctrl+S typed right after this key must find Save enabled; the
            // idle below can wait behind GTK's layout. The save handler
            // still checks the session's live snapshot.
            if local_save && save_state == DocumentSaveState::Dirty {
                UI.with(|ui| {
                    if let Some(action) = ui.save_action.borrow().as_ref() {
                        action.set_enabled(true);
                    }
                });
            }
            // Defer: the submit callback runs inside a GTK signal; doing the
            // model update through idle avoids RefCell re-entrancy. One idle
            // per burst: a multi-cursor key commits two edits per caret, and
            // the idle publishes the session's newest snapshot.
            if SNAPSHOT_SYNC_PENDING.with(|pending| pending.replace(true)) {
                return;
            }
            glib::idle_add_local_once(|| {
                SNAPSHOT_SYNC_PENDING.with(|pending| pending.set(false));
                STATE.with(|s| {
                    if let Some(state) = s.borrow().as_ref() {
                        state.borrow_mut().sync_snapshot_from_session();
                    }
                });
            });
        });
        let active_std = self
            .model
            .active_document_url
            .as_ref()
            .map(|p| crate::model::standardize(p.clone()));
        self.keep_editor();
        let kept = active_std
            .as_ref()
            .and_then(|path| self.kept_editors.remove(path));
        let adapter = Rc::new(match &kept {
            Some(kept) => GtkEditorAdapter::make_with_buffer(client, kept.buffer.clone()),
            None => GtkEditorAdapter::make(client),
        });
        self.editor_path = active_std;
        adapter.view().add_css_class("pitex-editor");
        a11y(adapter.view(), "pitex.editor.text", "editor.title");
        compat::unhide_pointer_on_typing(adapter.view());
        // Completion provider — the GTK counterpart of the mac adapter's
        // `completionSource`: candidates come from the model through STATE
        // so the provider itself stays data-agnostic.
        let provider = crate::completion::TexCompletionProvider::new(
            &tr(self.language, "editor.completion"),
            Rc::new(|context: &language_core::CompletionContext| {
                STATE.with(|s| {
                    s.borrow()
                        .as_ref()
                        .and_then(|state| {
                            state
                                .try_borrow()
                                .ok()
                                .map(|st| st.model.editor_completions(context))
                        })
                        .unwrap_or_default()
                })
            }),
        );
        adapter.view().completion().add_provider(&provider);
        // FoldEngine attaches before the widget rebind so its chip layer
        // lands on the editor overlay, mirroring FoldEngine.attach.
        let dialect = dialect_for(self.model.active_document_url.as_deref());
        // `rehighlight()` below builds the syntax index and populates folds in
        // one pass; deferring avoids lexing the entire document twice on open.
        let fold = crate::fold::FoldEngine::attach_deferred(
            adapter.view(),
            dialect,
            self.store.code_folding(),
        );
        let kept_top = kept.map(|kept| {
            fold.adopt_folds(kept.folds);
            kept.top
        });
        let git_marks: Rc<RefCell<std::collections::BTreeMap<usize, git_core::GitGutterMark>>> =
            Rc::new(RefCell::new(std::collections::BTreeMap::new()));
        let git_renderer = crate::fold::text_renderer();
        git_renderer.set_xalign(1.0);
        git_renderer.set_width_request(6);
        {
            let marks = git_marks.clone();
            git_renderer.connect_query_data(move |renderer, _line_obj, line| {
                let markup = match marks.borrow().get(&(line as usize)) {
                    Some(git_core::GitGutterMark::Added) => "<span foreground=\"#2ea043\">▎</span>",
                    Some(git_core::GitGutterMark::Modified) => "<span foreground=\"#388bfd\">▎</span>",
                    Some(git_core::GitGutterMark::Deleted) => "<span size=\"small\" foreground=\"#f85149\">▸</span>",
                    None => "",
                };
                renderer.set_markup(markup);
            });
        }
        sourceview5::prelude::ViewExt::gutter(adapter.view(), gtk4::TextWindowType::Left)
            .insert(&git_renderer, 50);
        self.git_gutter = Some((git_renderer, git_marks));
        self.model.refresh_active_git_head();
        self.model.git_blame_request.set(self.model.git_blame_request.get().wrapping_add(1));
        self.model.active_line_blame = None;
        self.refresh_blame_footer();
        adapter.view().set_show_line_marks(true);
        for (category, icon, priority) in ISSUE_MARKS {
            let attributes = sourceview5::MarkAttributes::new();
            attributes.set_icon_name(icon);
            attributes.connect_query_tooltip_text(|_, mark| issue_mark_message(mark).unwrap_or_default());
            adapter.view().set_mark_attributes(category, &attributes, priority);
        }
        self.search = UI.with(|ui| ui.search_count.borrow().as_ref().map(|label| {
            let search = crate::search::EditorSearch::new(adapter.view(), adapter.buffer(), label, &fold);
            if let Some([case, word, regex]) = ui.find_toggles.borrow().as_ref() {
                search.set_options(case.is_active(), word.is_active(), regex.is_active());
            }
            if ui.search_bar.borrow().as_ref().is_some_and(|bar| bar.is_search_mode()) {
                if let Some(entry) = ui.search_entry.borrow().as_ref() { search.set_query(&entry.text()); }
            }
            search
        }));
        self.editor = Some(adapter.clone());
        let multi_cursor = crate::multi_cursor::MultiCursorController::new(
            adapter.view().clone(),
            adapter.buffer().clone(),
        );
        {
            let mc_weak = Rc::downgrade(&multi_cursor);
            let fold_weak = Rc::downgrade(&fold);
            fold.set_on_change(move || {
                if let (Some(mc), Some(fold)) = (mc_weak.upgrade(), fold_weak.upgrade()) {
                    mc.clear_if_hidden(|line| fold.is_line_hidden(line));
                }
            });
        }
        self.fold = Some(fold);
        self.multi_cursor = Some(multi_cursor);
        self.highlight.replace(None);
        self.refresh_issue_marks();
        // Ghost completion rebinds to the fresh view/buffer like
        // FoldEngine — `completion.attach(to:)` in the Swift workspace.
        let ghost_label = UI.with(|ui| ui.ghost_label.borrow().clone());
        if let Some(ghost_label) = ghost_label {
            self.completion
                .attach(adapter.view(), adapter.buffer(), &ghost_label);
        }
        #[cfg(feature = "equation-preview")]
        {
            self.equation_preview.set_project_root(self.model.project_url.clone());
            self.equation_preview.set_document(self.model.active_document_url.clone());
            self.equation_preview.attach(adapter.view(), adapter.buffer());
            let editor = Rc::downgrade(&adapter);
            self.equation_preview.set_text_source(Rc::new(move || {
                editor.upgrade().map(|editor| editor.shown_text()).unwrap_or_default()
            }));
        }
        self.reference_hover.attach(adapter.view(), adapter.buffer());
        self.rebind_editor_widget();
        self.apply_editor_preferences();
        self.apply_theme();
        self.rehighlight();
        self.install_editor_controllers();
        self.sync_equation_preview();
        let top = kept_top.unwrap_or_else(|| adapter.buffer().create_mark(None, &adapter.buffer().start_iter(), true));
        scroll_at_first_layout(adapter.view(), top.clone());
        self.first_top = Some(top);
        // Only for that document: a pick that failed to open must not pull
        // the keyboard to whatever attaches next.
        if let Some(pending) = self.pending_split_focus.take() {
            if self.model.is_active_document(&pending.target) {
                self.place_caret(pending.char_offset);
            }
        }
        if self.focus_next_editor.take().is_some_and(|url| self.model.is_active_document(&url)) {
            if let Some(editor) = &self.editor {
                editor.view().grab_focus();
            }
        }
    }

    /// Takes the editor off its document, which keeps the buffer, folds and
    /// scroll position for as long as its tab is open.
    fn keep_editor(&mut self) {
        self.detach_vim_mode();
        // These listen to the buffer the next editor may show.
        self.multi_cursor = None;
        self.search = None;
        let (editor, fold) = (self.editor.take(), self.fold.take());
        if let (Some(path), Some(editor), Some(fold)) = (self.editor_path.take(), editor, fold) {
            let buffer = editor.buffer().clone();
            // Replaced before its first layout, a view shows no line yet.
            let top = self.first_top.take().filter(|top| !top.is_deleted()).unwrap_or_else(|| {
                let line = editor.view().line_at_y(editor.view().visible_rect().y()).0;
                buffer.create_mark(None, &line, true)
            });
            self.kept_editors.insert(path, KeptEditor { buffer, top, folds: fold.take_folds() });
        }
        let open: HashSet<PathBuf> =
            self.model.open_documents.iter().map(|url| crate::model::standardize(url.clone())).collect();
        self.kept_editors.retain(|path, _| open.contains(path));
    }

    /// Renamed and moved documents keep their editors. One that stayed open
    /// under its old name, because another tab holds the new one, is left alone.
    pub fn move_kept_editors(&mut self, moves: &[(PathBuf, PathBuf)]) {
        let open: HashSet<PathBuf> =
            self.model.open_documents.iter().map(|url| crate::model::standardize(url.clone())).collect();
        let moved = |path: &Path| {
            if open.contains(path) {
                return None;
            }
            moves.iter().find_map(|(old, new)| {
                let rest = path.strip_prefix(crate::model::standardize(old.clone())).ok()?;
                let new = crate::model::standardize(new.clone());
                Some(if rest.as_os_str().is_empty() { new } else { new.join(rest) })
            })
        };
        if let Some(path) = self.editor_path.as_deref().and_then(&moved) {
            self.editor_path = Some(path);
        }
        self.kept_editors = std::mem::take(&mut self.kept_editors)
            .into_iter()
            .map(|(path, kept)| (moved(&path).unwrap_or(path), kept))
            .collect();
    }

    /// Swap the editor child inside the scroller and (re)wire the minimap.
    /// The view stays the scroller's direct child — a non-Scrollable child
    /// would disconnect its adjustments and kill minimap/jump-to — while
    /// the fold chip layer overlays the scroller from outside.
    fn rebind_editor_widget(&self) {
        let Some(editor) = &self.editor else { return };
        UI.with(|ui| {
            // GtkSourceMap (5.12) hooks the view's vadjustment as it is at
            // set_view time and unhooks whatever vadjustment the view has
            // at the next set_view. Leaving the scroller gives a view a fresh
            // adjustment, so swapping first made the unhook miss
            // (GLib-GObject-CRITICAL "has no handler with id" on every
            // document switch) and leaked two handlers on the scroller's
            // adjustment each time. Unhook while the old view still holds
            // the scroller's adjustment, and hook once the new one does.
            let map = ui.minimap.borrow().clone();
            if let Some(map) = &map {
                map.set_property("view", None::<sourceview5::View>);
            }
            if let Some(scroller) = ui.editor_scroller.borrow().as_ref() {
                let previous = scroller
                    .child()
                    .and_then(|child| child.downcast::<sourceview5::View>().ok())
                    .filter(|old| old != editor.view());
                scroller.set_child(Some(editor.view()));
                // GtkSourceView 5 never finalizes a view that has gutter
                // renderers (line numbers, fold triangles) once it is
                // unparented — the gutter keeps a reference to its view —
                // so every replaced editor pinned its whole buffer (text,
                // one tag per token, undo history). Detach the buffer and
                // take the renderers out so the view itself is freed.
                if let Some(old) = previous {
                    old.set_buffer(Some(&sourceview5::Buffer::new(None)));
                    old.set_show_line_numbers(false);
                    old.set_show_line_marks(false);
                    for side in [gtk4::TextWindowType::Left, gtk4::TextWindowType::Right] {
                        let gutter = sourceview5::prelude::ViewExt::gutter(&old, side);
                        while let Some(renderer) =
                            gutter.first_child().and_then(|c| c.downcast::<sourceview5::GutterRenderer>().ok())
                        {
                            gutter.remove(&renderer);
                        }
                    }
                }
            }
            if let Some(map) = &map {
                map.set_view(editor.view());
                editor.track_view(map);
            }
            if let Some(overlay) = ui.editor_overlay.borrow().as_ref() {
                if let Some(old) = self.fold_chip.borrow_mut().take() {
                    overlay.remove_overlay(&old);
                }
                if let Some(fold) = &self.fold {
                    overlay.add_overlay(fold.chip_area());
                    *self.fold_chip.borrow_mut() = Some(fold.chip_area().clone());
                }
                if let Some(old) = self.multi_cursor_overlay.borrow_mut().take() {
                    overlay.remove_overlay(&old);
                }
                if let Some(mc) = &self.multi_cursor {
                    overlay.add_overlay(mc.overlay());
                    *self.multi_cursor_overlay.borrow_mut() = Some(mc.overlay().clone());
                }
            }
        });
    }

    /// Ctrl+click → forward SyncTeX; mark-set → selection attachment;
    /// `EDITOR_SHORTCUTS`.
    fn install_editor_controllers(&self) {
        let Some(editor) = &self.editor else { return };
        let shortcuts = gtk4::ShortcutController::new();
        shortcuts.set_propagation_phase(gtk4::PropagationPhase::Capture);
        for (trigger, action) in EDITOR_SHORTCUTS {
            shortcuts.add_shortcut(gtk4::Shortcut::new(
                gtk4::ShortcutTrigger::parse_string(trigger),
                Some(gtk4::NamedAction::new(action)),
            ));
        }
        editor.view().add_controller(shortcuts);
        let click = gtk4::GestureClick::new();
        click.set_button(1);
        // Weak: the view owns this controller — a strong capture kept every
        // replaced editor view (buffer, tags, undo history) alive.
        let view = editor.view().downgrade();
        let mc = self.multi_cursor.as_ref().map(Rc::downgrade);
        click.connect_pressed(move |gesture, _, x, y| {
            let state = gesture.current_event_state();
            if !state.contains(gdk::ModifierType::CONTROL_MASK) {
                if !state.contains(gdk::ModifierType::ALT_MASK) {
                    if let Some(mc) = mc.as_ref().and_then(std::rc::Weak::upgrade) {
                        mc.clear();
                    }
                }
                return;
            }
            let Some(view) = view.upgrade() else { return };
            let (bx, by) = view.window_to_buffer_coords(
                gtk4::TextWindowType::Widget,
                x as i32,
                y as i32,
            );
            let iter = view.iter_at_location(bx, by).or_else(|| {
                let (mut iter, _top) = view.line_at_y(by);
                if !iter.ends_line() {
                    iter.forward_to_line_end();
                }
                Some(iter)
            });
            if let Some(iter) = iter {
                let line = iter.line() as usize + 1;
                let mut start = iter;
                start.set_line_offset(0);
                let col_text = view.buffer().text(&start, &iter, true);
                let column = crate::model::utf16_len(col_text.as_str());
                with_app_state_mut(move |s| s.sync_forward_at(line, column));
            }
        });
        editor.view().add_controller(click);
        // Capture-phase Alt+Click adds/removes a secondary caret before
        // GtkTextView moves the primary cursor to the clicked position.
        if let Some(mc) = self.multi_cursor.as_ref().map(Rc::downgrade) {
            let view_weak = editor.view().downgrade();
            let alt_click = gtk4::GestureClick::new();
            alt_click.set_button(1);
            alt_click.set_propagation_phase(gtk4::PropagationPhase::Capture);
            alt_click.connect_pressed(move |gesture, _, x, y| {
                let mods = gesture.current_event_state() & gtk4::accelerator_get_default_mod_mask();
                if mods != gdk::ModifierType::ALT_MASK {
                    return;
                }
                let Some(view) = view_weak.upgrade() else { return };
                let Some(mc) = mc.upgrade() else { return };
                let (bx, by) = view.window_to_buffer_coords(
                    gtk4::TextWindowType::Widget,
                    x as i32,
                    y as i32,
                );
                if let Some(iter) = view.iter_at_location(bx, by).or_else(|| {
                    let (mut iter, _top) = view.line_at_y(by);
                    if !iter.ends_line() {
                        iter.forward_to_line_end();
                    }
                    Some(iter)
                }) {
                    gesture.set_state(gtk4::EventSequenceState::Claimed);
                    mc.toggle_caret_at(iter.offset().max(0) as usize);
                }
            });
            editor.view().add_controller(alt_click);
        }
        // Capture-phase key controller for multi-cursor editing.
        if let Some(mc) = self.multi_cursor.as_ref().map(Rc::downgrade) {
            let editor_weak = Rc::downgrade(editor);
            let mc_keys = gtk4::EventControllerKey::new();
            mc_keys.set_propagation_phase(gtk4::PropagationPhase::Capture);
            mc_keys.connect_key_pressed(move |keys, key, _, mods| {
                let (Some(mc), Some(editor)) = (mc.upgrade(), editor_weak.upgrade()) else {
                    return glib::Propagation::Proceed;
                };
                if !mc.is_multi() || (key != gdk::Key::Escape && vim_takes_keys(editor.view())) {
                    return glib::Propagation::Proceed;
                }
                // A text key goes to the input method first, which commits to
                // every caret; a composition it ends does so before the key acts.
                let text = key.to_unicode().is_some_and(|ch| !ch.is_control());
                if (text || editor.has_marked_text()) && input_method_takes(keys, editor.view()) {
                    return glib::Propagation::Stop;
                }
                if mc.handle_key(key, without_altgr(mods, consumed_modifiers(keys))) {
                    glib::Propagation::Stop
                } else {
                    glib::Propagation::Proceed
                }
            });
            editor.view().add_controller(mc_keys);
        }
        crate::spell::install_context_menu(editor.view(), self.language, || {
            with_app_state_mut(|st| {
                if let Some(highlight) = st.highlight.borrow_mut().as_mut() {
                    highlight.forget_spelling();
                }
                st.rehighlight();
            });
        });
        crate::workspace_tree::install_editor_drop_target(editor.view());
        crate::workspace_tree::install_editor_image_paste(editor.view());

        // Track selection → editor_selection + agent attachment chip.
        let buffer = editor.buffer().clone();
        {
            let mut prev = self.selection_mark_handler.borrow_mut();
            if let (Some(old_buf), Some(id)) = (prev.0.upgrade(), prev.1.take()) {
                old_buf.disconnect(id);
            }
        }
        let mark_id = buffer.connect_mark_set(|buffer, _iter, mark| {
            if mark != &buffer.get_insert() && mark != &buffer.selection_bound() {
                return;
            }
            // One idle per burst: a caret move sets both marks, and each
            // pass copies the text up to the caret for the UTF-16 offset.
            if SELECTION_SYNC_PENDING.with(|pending| pending.replace(true)) {
                return;
            }
            glib::idle_add_local_once(|| {
                SELECTION_SYNC_PENDING.with(|pending| pending.set(false));
                with_app_state_mut(|st| {
                    st.sync_editor_selection();
                    st.model.sync_selection_attachment();
                    st.drain_side_effects();
                    st.refresh_footer();
                    st.update_env_match();
                });
            });
        });
        *self.selection_mark_handler.borrow_mut() = (buffer.downgrade(), Some(mark_id));

        // Editor→preview scroll sync rides the view's scroll adjustments —
        // hooked through `on_view_scroll` so each document switch no longer
        // stacks another handler on the scroller's adjustment.
        on_view_scroll(editor.view(), || {
            STATE.with(|s| {
                if let Some(state) = s.borrow().as_ref() {
                    if let Ok(st) = state.try_borrow() {
                        st.markdown_editor_scrolled();
                        if let Some(mc) = &st.multi_cursor {
                            mc.overlay().queue_draw();
                        }
                    }
                }
            });
        });

        install_auto_pair_key(
            editor.view(),
            Rc::new({
                let editor = Rc::downgrade(editor);
                // Several selections belong to the multi-cursor controller,
                // which GTK runs after this one.
                let mc = self.multi_cursor.as_ref().map(Rc::downgrade);
                move || {
                    editor.upgrade().is_some_and(|editor| !editor.has_marked_text() && !vim_takes_keys(editor.view()))
                        && !mc.as_ref().and_then(|mc| mc.upgrade()).is_some_and(|mc| mc.is_multi())
                        && STATE.with(|s| {
                            s.borrow().as_ref().and_then(|state| {
                                state.try_borrow().ok().map(|state| state.store.settings.editor.completes_delimiters)
                            })
                        }) == Some(true)
                }
            }),
        );

        // Weak for the same reason: the key controllers live on the
        // adapter's own view.
        let composing: Rc<dyn Fn() -> bool> = Rc::new({
            let editor = Rc::downgrade(editor);
            move || editor.upgrade().is_some_and(|editor| editor.has_marked_text())
        });
        // ⇧↩ = `win.build` while the source editor has focus — an
        // EventControllerKey on the view so the composer, terminal, search
        // and settings keep their plain Shift+Return.
        install_build_key(
            editor.view(),
            composing.clone(),
            Rc::new({
                let view = editor.view().downgrade();
                move || {
                    if let Some(view) = view.upgrade() {
                        let _ = view.activate_action("win.build", None);
                    }
                }
            }),
        );
        // R9L-08: like auto-pairing, both yield to the multi-cursor
        // controller when there are several carets, and to Vim's commands.
        let yields = Rc::new({
            let view = editor.view().downgrade();
            let mc = self.multi_cursor.as_ref().map(Rc::downgrade);
            move || {
                view.upgrade().is_some_and(|view| vim_takes_keys(&view))
                    || mc.as_ref().and_then(|mc| mc.upgrade()).is_some_and(|mc| mc.is_multi())
            }
        });
        install_list_item_key(editor.view(), composing.clone(), yields.clone());

        install_snippet_key(
            editor.view(),
            composing,
            yields,
            Rc::new(|| {
                STATE.with(|s| {
                    s.borrow()
                        .as_ref()
                        .and_then(|st| st.try_borrow().ok().map(|st| st.store.snippets()))
                        .unwrap_or_else(|| editor_feature::snippets::DEFAULT_SNIPPETS.to_string())
                })
            }),
        );
    }

    /// After any text-affecting change: footer, save button, structure lists.
    pub fn refresh_after_document_change(&mut self) {
        // The resolved main document and its `% !TeX program` line change
        // only through a structure refresh (the typing pause, a disk change,
        // a switch), so a keystroke does not read the main file again.
        let structure = Some(self.model.structure_revision);
        if self.equation_synced_structure.replace(structure) != structure {
            self.sync_equation_preview();
        }
        let clean = self
            .model
            .document_snapshot
            .as_ref()
            .is_some_and(|s| s.save_state == document_session_core::DocumentSaveState::Clean);
        if !clean {
            self.model.git_blame_request.set(self.model.git_blame_request.get().wrapping_add(1));
            self.model.active_line_blame = None;
        }
        self.refresh_footer();
        self.refresh_blame_footer();
        self.refresh_tabs();
        self.refresh_sidebar();
        self.refresh_conflict_banner();
        self.refresh_shell_warning();
        self.refresh_save_sensitivity();
        // Also restores the inspector after a dismissed diff — it owns
        // the editor-stack child and inspector visibility updates.
        self.refresh_git_diff();
        self.schedule_git_gutter_marks();
        // `restoreBuiltPreview` may have swapped the bound PDF alongside the
        // document change (main document vs. chapter/bibliography target).
        self.refresh_pdf_ui();
        self.schedule_markdown_render();
        self.present_save_failure();
    }

    pub fn schedule_git_gutter_marks(&self) {
        if self.git_gutter.is_none() {
            return;
        }
        if self.model.git_head_text.is_none() {
            self.refresh_git_gutter_marks();
            return;
        }
        self.git_gutter_generation
            .set(self.git_gutter_generation.get().wrapping_add(1));
        restart_timer(&GIT_GUTTER_SOURCE, ANALYSIS_DEBOUNCE, || {
            with_app_state_mut(|st| st.refresh_git_gutter_marks());
        });
    }

    pub fn refresh_git_gutter_marks(&self) {
        GIT_GUTTER_SOURCE.with(|s| {
            if let Some(id) = s.borrow_mut().take() {
                id.remove();
            }
        });
        let generation = self.git_gutter_generation.get().wrapping_add(1);
        self.git_gutter_generation.set(generation);
        let Some((renderer, marks)) = self.git_gutter.as_ref() else { return };
        let Some(head) = self.model.git_head_text.clone() else {
            if !marks.borrow().is_empty() {
                marks.borrow_mut().clear();
                renderer.queue_draw();
            }
            return;
        };
        let Some(current) = self
            .model
            .document_snapshot
            .as_ref()
            .map(|s| s.text.clone())
            .or_else(|| self.editor.as_ref().map(|e| document_session_core::DocumentText::from(e.text())))
        else {
            return;
        };
        let Some(tx) = self.tx.clone() else { return };
        std::thread::spawn(move || {
            let marks = git_core::gutter_diff(&head, current.as_str());
            let _ = tx.send(WorkspaceMessage::GitGutterDiffComputed { generation, marks });
        });
    }

    fn apply_git_gutter_marks(
        &self,
        generation: u64,
        next: std::collections::BTreeMap<usize, git_core::GitGutterMark>,
    ) {
        if generation != self.git_gutter_generation.get() || self.model.git_head_text.is_none() {
            return;
        }
        let Some((renderer, marks)) = self.git_gutter.as_ref() else { return };
        if *marks.borrow() != next {
            *marks.borrow_mut() = next;
            renderer.queue_draw();
        }
    }

    /// `showSaveFailure`: a failed save keeps the editor and its unsaved
    /// text on screen and says why (`MessageDialog` — `AlertDialog` needs GTK 4.10).
    #[allow(deprecated)]
    fn present_save_failure(&mut self) {
        let Some(problem) = self.model.save_failure.take() else { return };
        let window = UI.with(|ui| ui.window.borrow().clone());
        let dialog = gtk4::MessageDialog::new(
            window.as_ref().map(|w| w.upcast_ref::<gtk4::Window>()),
            gtk4::DialogFlags::MODAL,
            gtk4::MessageType::Error,
            gtk4::ButtonsType::Close,
            &tr(self.language, "save.failed_title"),
        );
        dialog.set_secondary_text(Some(&problem));
        dialog.connect_response(|d, _| d.close());
        dialog.present();
    }

    /// The visible `editor_stack` child — a `gitDiff` session covers the
    /// editor like `WorkspaceView`'s `CommitDiffView` overlay.
    fn editor_stack_child(&self) -> &'static str {
        if self.model.git_diff.is_some() {
            "diff"
        } else if self.model.document_snapshot.is_some() {
            "editor"
        } else {
            "empty"
        }
    }

    /// Push `model.git_diff` into the diff overlay: stack child, header
    /// labels, content state, and the while-open inspector hiding
    /// (`WorkspaceView` hides it whenever `gitDiff != nil`).
    pub fn refresh_git_diff(&self) {
        UI.with(|ui| {
            if let Some(stack) = ui.editor_stack.borrow().as_ref() {
                stack.set_visible_child_name(self.editor_stack_child());
            }
            if let Some(paned) = ui.inner_paned.borrow().as_ref() {
                if let Some(inspector) = paned.end_child() {
                    inspector
                        .set_visible(self.model.inspector_visible && self.model.git_diff.is_none());
                }
            }
            // These change the document the diff covers.
            for controls in [&ui.merge_conflict_banner, &ui.replace_row] {
                if let Some(controls) = controls.borrow().as_ref() {
                    controls.set_sensitive(self.model.git_diff.is_none());
                }
            }
            if let Some(add) = ui.todo_add_button.borrow().as_ref() {
                add.set_sensitive(self.model.can_add_todo());
            }
            let Some(diff) = self.model.git_diff.as_ref() else {
                return;
            };
            if let Some(badge) = ui.git_diff_badge.borrow().as_ref() {
                badge.set_visible(diff.file.is_some());
                if let Some(file) = &diff.file {
                    badge.set_label(file.kind.badge());
                    for class in ["warning", "success", "error", "accent"] {
                        badge.remove_css_class(class);
                    }
                    badge.add_css_class(match file.kind {
                        git_core::GitChangeKind::Modified | git_core::GitChangeKind::TypeChanged => "warning",
                        git_core::GitChangeKind::Added | git_core::GitChangeKind::Untracked => "success",
                        git_core::GitChangeKind::Deleted | git_core::GitChangeKind::Conflicted => "error",
                        git_core::GitChangeKind::Renamed | git_core::GitChangeKind::Copied => "accent",
                    });
                }
            }
            if let Some(path) = ui.git_diff_path.borrow().as_ref() {
                path.set_visible(diff.file.is_some());
                if let Some(file) = &diff.file {
                    path.set_label(&file.path);
                }
            }
            // `+N −N` appears once the sections land, like
            // `session.sections?.first` on macOS.
            let stats = diff
                .file
                .as_ref()
                .and_then(|_| diff.sections.as_ref())
                .and_then(|s| s.stats.first());
            if let Some(adds) = ui.git_diff_adds.borrow().as_ref() {
                adds.set_visible(stats.is_some());
                if let Some((additions, _)) = stats {
                    adds.set_label(&format!("+{additions}"));
                }
            }
            if let Some(dels) = ui.git_diff_dels.borrow().as_ref() {
                dels.set_visible(stats.is_some());
                if let Some((_, deletions)) = stats {
                    dels.set_label(&format!("−{deletions}"));
                }
            }
            if let Some(files) = ui.git_diff_files.borrow().as_ref() {
                let show = diff.file.is_none() && diff.sections.is_some();
                files.set_visible(show);
                if show {
                    files.set_label(&tr1(
                        self.language,
                        "git.diff.files",
                        &diff.sections.as_ref().map_or(0, |s| s.sections.len()).to_string(),
                    ));
                }
            }
            match &diff.source {
                crate::model::GitDiffSource::Commit(commit) => {
                    if let Some(chip) = ui.git_diff_chip.borrow().as_ref() {
                        chip.set_label(&commit.hash);
                    }
                    if let Some(subject) = ui.git_diff_subject.borrow().as_ref() {
                        subject.set_label(&commit.subject);
                        subject.set_visible(true);
                    }
                }
                crate::model::GitDiffSource::WorkingTree { staged } => {
                    if let Some(chip) = ui.git_diff_chip.borrow().as_ref() {
                        chip.set_label(&tr(
                            self.language,
                            if *staged { "git.diff.staged" } else { "git.diff.working_tree" },
                        ));
                    }
                    if let Some(subject) = ui.git_diff_subject.borrow().as_ref() {
                        subject.set_visible(false);
                    }
                }
            }
            if let Some(stack) = ui.git_diff_stack.borrow().as_ref() {
                if let Some(error) = &diff.error {
                    stack.set_visible_child_name("error");
                    if let Some(label) = ui.git_diff_error.borrow().as_ref() {
                        label.set_label(error);
                    }
                } else if let Some(sections) = &diff.sections {
                    if sections.sections.is_empty() {
                        stack.set_visible_child_name("empty");
                    } else {
                        stack.set_visible_child_name("rows");
                        if let Some(model) = ui.git_diff_model.borrow().as_ref() {
                            // Binds can run while AppState is borrowed, so
                            // the markup colors travel with the model.
                            let (r, g, b, _) = self.appearance.color(
                                self.store.prefs(),
                                crate::settings::AppearanceColorRole::EditorBackground,
                            );
                            model.set_theme_colors(
                                self.appearance.effective_dark(),
                                (r, g, b),
                            );
                            // `set_sections` no-ops on the same session —
                            // check before cloning every row of the diff.
                            if model.session() != diff.id {
                                model.set_sections(diff.id, diff.file.is_some(), sections.clone());
                            }
                        }
                    }
                } else {
                    stack.set_visible_child_name("loading");
                }
            }
        });
    }

    /// Re-highlight once typing pauses. The slot is a thread-local, not
    /// AppState: this runs while STATE is already borrowed (snapshot
    /// submission), so it must not borrow it again.
    /// The editor shows the session's newest text; a changed text gets
    /// highlighted again (an older revision's tokens are dropped with it).
    pub(crate) fn refresh_editor_from_session(&self) {
        if self.editor.as_ref().is_some_and(|editor| editor.refresh_from_session()) {
            self.schedule_rehighlight();
        }
    }

    fn schedule_rehighlight(&self) {
        restart_timer(&HIGHLIGHT_SOURCE, ANALYSIS_DEBOUNCE, || {
            with_app_state_mut(|st| st.rehighlight());
        });
    }

    /// Debounced structure refresh — one parse + sidebar rebuild once
    /// typing pauses, on the same cadence as highlighting.
    fn schedule_structure_refresh(&self) {
        restart_timer(&STRUCTURE_SOURCE, ANALYSIS_DEBOUNCE, || {
            with_app_state_mut(|st| {
                st.refresh_structure_now();
                st.refresh_sidebar();
                st.refresh_footer();
            });
        });
    }

    pub(crate) fn refresh_structure_now(&mut self) {
        let word_count = self.model.document_snapshot.as_ref().and_then(|snapshot| {
            self.highlight.borrow().as_ref().and_then(|h| h.word_count(&snapshot.text))
        });
        self.model.refresh_structure_with_word_count(word_count);
    }

    // ── command actions ────────────────────────────────────────────────────

    /// `close()`'s agent half — terminate the coordinator and its subprocess
    /// with the project; a fresh one is built on the next open.
    pub(crate) fn shutdown_agent(&mut self) {
        // `completion?.shutdown()` — the dedicated subprocess dies with the
        // workspace and `attach` respawns it on the next document.
        self.completion.shutdown();
        #[cfg(feature = "equation-preview")]
        self.equation_preview.shutdown();
        if let Some(agent) = self.agent.as_mut() {
            agent.shutdown();
        }
        self.agent = None;
        self.assistant_was_visible.set(false);
    }

    pub fn open_selected(&mut self, path: PathBuf) {
        if self.model.remote.is_some() {
            self.stop_and_join_disk_rewrites();
            if !self.model.has_pending_remote_uploads() {
                self.open_selected_after_save(path);
                return;
            }
            self.begin_remote_save(RemoteSaveAction::Open(path));
            return;
        }
        self.confirm_local_close(LocalCloseTarget::Open(path));
    }

    fn open_selected_after_save(&mut self, path: PathBuf) {
        crate::workspace_tree::dismiss_workspace_popover();
        self.workspace_selection.clear();
        self.workspace_visible_order.clear();
        self.workspace_dir_set.clear();
        self.workspace_tree_cache.borrow_mut().clear();
        self.shutdown_agent();
        self.editor_split = None;
        self.editor_path = None;
        self.kept_editors.clear();
        self.pending_split_focus = None;
        self.forget_remote_saves();
        self.sync_split_pane();
        self.reset_project_search();
        self.clear_git_commit_view();
        if let Some(tx) = &self.tx {
            self.model.open(path, tx.clone());
        }
        self.refresh_phase();
    }

    /// VS Code-style open (`WorkspaceWindows.route` on macOS): this window
    /// takes `path` when it is empty or `path` lies inside its project;
    /// anything else opens in a new window.
    pub fn open_routed(&mut self, path: PathBuf) {
        self.open_routed_batch(vec![path]);
    }

    /// Routes a batch of CLI/OS open paths together so multi-file opens
    /// (`pitex main.tex chapter.tex`) never spawn duplicate or stray windows.
    pub fn open_routed_batch(&mut self, paths: Vec<PathBuf>) {
        self.route_batch(paths, false);
    }

    /// `open_routed_batch` for a launch; `fresh_window` says this process
    /// built its window for these paths, so it closes when another window
    /// takes them all (R9L-12).
    fn route_batch(&mut self, paths: Vec<PathBuf>, fresh_window: bool) {
        let mut remaining = Vec::new();
        for path in paths {
            if !self.show_if_owned(&path) {
                remaining.push(path);
            }
        }
        if remaining.is_empty() {
            return;
        }
        if matches!(self.model.phase, WorkspacePhase::Loading(_)) {
            self.pending_routed_opens.extend(remaining);
            return;
        }
        let first = remaining.remove(0);
        // Another Pitex window (a separate process) may own the project;
        // ask off the GTK thread. R9L-06: a claimed first file still leaves
        // the rest of the batch to route.
        crate::window_ipc::offer_to_other_windows_result(first, move |path, claimed| {
            with_app_state_mut(move |st| {
                if !claimed {
                    return st.open_unclaimed_batch(path, remaining);
                }
                let empty = st.model.project_url.is_none() && !matches!(st.model.phase, WorkspacePhase::Loading(_));
                match after_claimed_open(remaining, fresh_window, empty) {
                    AfterClaim::Route(rest) => st.route_batch(rest, fresh_window),
                    AfterClaim::CloseWindow => {
                        if let Some(window) = UI.with(|ui| ui.window.borrow().clone()) {
                            window.close();
                        }
                    }
                    AfterClaim::Stay => {}
                }
            })
        });
    }

    /// `open_routed_batch` after no other window took `path`; this window may
    /// have opened its project while the lookup ran, so ask it again.
    fn open_unclaimed_batch(&mut self, path: PathBuf, rest: Vec<PathBuf>) {
        if self.show_if_owned(&path) {
            if !rest.is_empty() {
                self.open_routed_batch(rest);
            }
            return;
        }
        let loading = matches!(self.model.phase, WorkspacePhase::Loading(_));
        if loading {
            self.pending_routed_opens.push(path);
            self.pending_routed_opens.extend(rest);
        } else if self.model.project_url.is_none() {
            self.pending_routed_opens.extend(rest);
            self.open_selected(path);
        } else {
            let mut all = Vec::with_capacity(1 + rest.len());
            all.push(path);
            all.extend(rest);
            if let Err(e) = open_in_new_window(&all) {
                self.toast(&e.to_string());
            }
        }
    }

    /// An open that failed before it reached this window (an SSH mirror that
    /// could not be prepared). Like `open_unclaimed`, it never replaces what
    /// this window has open or is opening: the failure screen shows only in
    /// an empty window, a toast otherwise.
    pub(crate) fn report_open_failure(&mut self, message: String) {
        let loading = matches!(self.model.phase, WorkspacePhase::Loading(_));
        if self.model.project_url.is_none() && !loading {
            self.model.open_failed(message);
            self.refresh_phase();
        } else {
            self.toast(&message);
        }
    }

    /// Brings this window forward and shows `path` when it lies inside the
    /// window's project (a listed file activates like a sidebar click).
    /// `false` leaves the file to another window.
    pub fn show_if_owned(&mut self, path: &Path) -> bool {
        let canonical = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
        let Some(root) = self.model.project_url.as_deref().map(canonical) else {
            return false;
        };
        let file = canonical(path);
        if !file.starts_with(&root) {
            return false;
        }
        UI.with(|ui| ui.window.borrow().as_ref().map(|w| w.present()));
        let listed = self.model.project_files.iter().find(|f| canonical(f) == file).cloned();
        if let Some(url) = listed {
            self.activate_document(url);
        } else if file.is_file() {
            // The file lives inside the open project root but was missing from
            // the stale listing: rescan and activate without replacing the workspace.
            self.model.rescan_project();
            let listed = self.model.project_files.iter().find(|f| canonical(f) == file).cloned();
            if let Some(url) = listed {
                self.install_watchers();
                self.activate_document(url);
            } else {
                let url = crate::model::standardize(file);
                if !self.model.project_files.contains(&url) {
                    self.model.project_files.push(url.clone());
                }
                self.install_watchers();
                self.activate_document(url);
            }
            self.refresh_sidebar();
        }
        true
    }

    /// An agent tool card's "Open file": activates `path` when it is one of
    /// this project's files. Anything else is left alone — opening it would
    /// reload the workspace and stop the agent.
    pub fn activate_project_file(&mut self, path: &Path, line: Option<usize>) {
        let canonical = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
        let file = canonical(path);
        let Some(url) = self.model.project_files.iter().find(|f| canonical(f) == file).cloned() else { return };
        match (line, self.tx.clone()) {
            (Some(line), Some(tx)) => {
                self.swap_split_if_passive(&url);
                self.model.activate_document_at_line(url, line, 0, tx);
                self.drain_side_effects();
                self.refresh_git_diff();
            }
            _ => self.activate_document(url),
        }
    }

    /// File → Open Recent — `open(url)` for a recents entry (menu target is
    /// the index into `recent_documents`).
    pub fn open_recent_action(&mut self, index: i32) {
        let Some(url) = self
            .model
            .recent_documents
            .get(index.max(0) as usize)
            .cloned()
        else {
            return;
        };
        self.open_routed(url);
    }

    /// File → Open Recent → Clear — `clearRecents()`.
    pub fn clear_recents_action(&mut self) {
        self.model.clear_recents(&mut self.store);
        self.refresh_phase();
    }

    /// `anchor` is the button that triggered the chooser — the popover
    /// points at it. `win.open` (shortcut/menu) passes `None` and falls
    /// back to the header open button, then the window.
    pub fn present_open(&self, anchor: Option<&gtk4::Widget>) {
        let anchor = anchor.cloned().or_else(|| {
            UI.with(|ui| {
                ui.open_button
                    .borrow()
                    .as_ref()
                    .filter(|b| b.is_mapped())
                    .map(|b| b.clone().upcast::<gtk4::Widget>())
                    .or_else(|| {
                        ui.window
                            .borrow()
                            .as_ref()
                            .map(|w| w.clone().upcast::<gtk4::Widget>())
                    })
            })
        });
        let Some(anchor) = anchor else { return };
        let menu = gtk4::Popover::new();
        let vbox = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        let file_btn = gtk4::Button::with_label(&tr(self.language, "workspace.open"));
        let folder_btn = gtk4::Button::with_label(&tr(self.language, "workspace.open_project"));
        file_btn.set_has_frame(false);
        folder_btn.set_has_frame(false);
        let menu_state = menu.clone();
        file_btn.connect_clicked(move |b| {
            menu_state.popdown();
            let window = b.root().and_then(|r| r.downcast::<gtk4::Window>().ok());
            compat::pick_source_file(window.as_ref(), "Open", |path| {
                with_app_state_mut(move |s| s.open_routed(path));
            });
        });
        let menu_state = menu.clone();
        folder_btn.connect_clicked(move |b| {
            menu_state.popdown();
            let window = b.root().and_then(|r| r.downcast::<gtk4::Window>().ok());
            compat::pick_folder(window.as_ref(), "Open Project Folder", |path| {
                with_app_state_mut(move |s| s.open_routed(path));
            });
        });
        vbox.append(&file_btn);
        vbox.append(&folder_btn);
        // "Open via SSH…" — the third open path in the macOS Open menu.
        {
            let ssh_btn = gtk4::Button::with_label(&tr(self.language, "command.open_via_ssh"));
            ssh_btn.set_has_frame(false);
            a11y(&ssh_btn, "pitex.command.openViaSSH", "command.open_via_ssh");
            let lang = self.language;
            let menu_state = menu.clone();
            ssh_btn.connect_clicked(move |_| {
                menu_state.popdown();
                crate::ssh_ui::present_open_via_ssh(lang);
            });
            vbox.append(&ssh_btn);
        }
        menu.set_child(Some(&vbox));
        menu.set_parent(&anchor);
        menu.popup();
    }

    /// The write finishes off the main thread; `SaveFinished` refreshes
    /// the document chrome and Git once it has landed.
    pub fn save_action(&mut self) {
        if self.model.remote.is_some() {
            self.begin_remote_save(self.remote_save_action());
            return;
        }
        self.publish_session_snapshot();
        self.model.save();
        self.refresh_after_document_change();
    }

    pub fn save_all_action(&mut self) {
        if self.model.remote.is_some() {
            self.begin_remote_save(self.remote_save_action());
            return;
        }
        if let Some(err) = self.model.persist_dirty_sessions() {
            self.toast(&err);
        }
        self.refresh_after_document_change();
        self.refresh_git();
    }

    /// Adapter mutations commit into the session synchronously, but the idle
    /// that publishes its snapshot can wait behind GTK's layout of a large
    /// file: a save takes the session's newest snapshot itself.
    fn publish_session_snapshot(&mut self) {
        if let Some(session) = &self.active_session {
            self.model.document_snapshot = Some(session.snapshot());
        }
    }

    /// Save and Save All build only after committing a TeX input.
    fn remote_save_action(&self) -> RemoteSaveAction {
        if self.model.save_starts_build() { RemoteSaveAction::Build(None) } else { RemoteSaveAction::Save }
    }

    pub fn save_as_action(&self) {
        let window = UI.with(|ui| ui.window.borrow().clone());
        let Some(window) = window else { return };
        let name = self
            .model
            .active_document_url
            .as_ref()
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()));
        let origin = self.callback_origin();
        compat::save_file(Some(window.upcast_ref()), "Save As", name.as_deref(), move |path| {
            with_origin_state_mut(origin.clone(), move |st| {
                st.publish_session_snapshot();
                let save_remote = st.model.remote.is_some()
                    && st.model.project_url.as_ref().is_some_and(|root| path.starts_with(root));
                if let Some(tx) = st.tx.clone() {
                    if let Some(error) = st.model.save_as(path, tx) {
                        st.toast(&error);
                    } else {
                        st.install_watchers();
                        // The new file only: the original keeps its unsaved
                        // edits here and its text on the device.
                        if save_remote {
                            st.model.push_remote();
                        }
                    }
                }
                st.refresh_after_document_change();
            });
        });
    }

    /// File → New Document: creates `untitled.<ext>` at the project root
    /// and activates it — matches `createDocument(_:)` (no save panel).
    pub fn create_document_action(&mut self, format: NewDocumentFormat) {
        if let Some(tx) = self.tx.clone() {
            if let Some(error) = self.model.create_document(format, tx) {
                self.toast(&error);
            } else {
                self.install_watchers();
            }
        }
        self.refresh_after_document_change();
    }

    /// File → New Document → From Template — `createDocument(from:)`.
    pub fn create_template_document_action(&mut self, id: &str) {
        if let (Some(template), Some(tx)) = (crate::templates::ProjectTemplate::named(id), self.tx.clone()) {
            if let Some(error) = self.model.create_document_from_template(template, tx) {
                self.toast(&error);
            } else {
                self.install_watchers();
            }
        }
        self.refresh_after_document_change();
    }

    /// File → New Project from Template: the save dialog names the new
    /// folder; the template is written there and opened as the project,
    /// `main.tex` active — `presentNewProject(from:)`.
    pub fn new_project_from_template_action(&self, id: &str) {
        let Some(template) = crate::templates::ProjectTemplate::named(id) else { return };
        let window = UI.with(|ui| ui.window.borrow().clone());
        let title = tr(self.language, "command.new_project_from_template");
        compat::save_file(window.as_ref().map(|w| w.upcast_ref()), &title, Some(template.id), move |folder| {
            with_app_state_mut(move |st| match template.create_project(&folder) {
                Ok(_) => {
                    if st.model.project_url.is_none() {
                        st.open_selected(folder);
                    } else if let Err(e) = open_in_new_window(&[folder]) {
                        st.toast(&e.to_string());
                    }
                }
                Err(error) => st.toast(&error.to_string()),
            });
        });
    }

    pub fn activate_document(&mut self, url: PathBuf) {
        let std_url = crate::model::standardize(url.clone());
        if editor_feature::editor_split::EditorSplit::activation(
            &std_url,
            self.model.active_document_url.as_deref(),
            self.editor_split.as_ref(),
        ) == editor_feature::editor_split::SplitActivation::Swap
        {
            self.focus_passive_pane();
            self.refresh_git_diff();
            return;
        }
        if let Some(tx) = self.tx.clone() {
            self.model.activate_document(url, tx);
        }
        if !self.model.is_activating() {
            self.cancel_pending_split_focus();
        }
        // `activateDocument` dismisses the diff overlay synchronously.
        self.refresh_git_diff();
    }

    pub fn close_document(&mut self, url: PathBuf) {
        if self.model.remote.is_some() {
            let needs_upload = !self.local_unsaved(Some(&url)).is_empty()
                || self.model.has_pending_disk_upload(&url);
            if !needs_upload {
                self.close_document_after_save(url);
                return;
            }
            self.begin_remote_save(RemoteSaveAction::CloseDocument(url));
            return;
        }
        self.confirm_local_close(LocalCloseTarget::Document(url));
    }

    fn local_unsaved(&self, only: Option<&Path>) -> Vec<PathBuf> {
        let Some(root) = self.model.project_url.clone() else {
            return Vec::new();
        };
        self.model
            .registered_sessions
            .iter()
            .filter_map(|session| {
                let snapshot = session.snapshot();
                if snapshot.save_state == DocumentSaveState::Clean {
                    return None;
                }
                let url = root.join(snapshot.path.raw_value());
                if only.is_some_and(|only| only != url) {
                    return None;
                }
                Some(url)
            })
            .collect()
    }

    fn confirm_local_close(&mut self, target: LocalCloseTarget) {
        let only = match &target {
            LocalCloseTarget::Document(url) => Some(url.as_path()),
            _ => None,
        };
        let unsaved = self.local_unsaved(only);
        let states: Vec<_> = unsaved.iter().map(|_| DocumentSaveState::Dirty).collect();
        if close_step(&states, None) == CloseStep::Close {
            self.finish_local_close(target, false);
            return;
        }
        self.present_unsaved_dialog(target, unsaved);
    }

    fn finish_local_close(&mut self, target: LocalCloseTarget, save: bool) {
        if save {
            let only = match &target {
                LocalCloseTarget::Document(url) => Some(url.clone()),
                _ => None,
            };
            if let Some(error) = self
                .model
                .persist_dirty_sessions_matching(|url| only.as_ref().is_none_or(|only| only == url))
            {
                if matches!(target, LocalCloseTarget::Exit) {
                    crate::update::cancel_armed_update();
                }
                self.toast(&error);
                return;
            }
        }
        // Every buffer in scope is now saved or discarded.
        if matches!(target, LocalCloseTarget::Window | LocalCloseTarget::Exit) {
            self.close_recovery();
        }
        match target {
            LocalCloseTarget::Window => {
                self.allow_window_close = true;
                glib::idle_add_local_once(|| {
                    UI.with(|ui| {
                        if let Some(window) = ui.window.borrow().as_ref() {
                            window.close();
                        }
                    });
                });
            }
            LocalCloseTarget::Project => self.close_after_save(),
            LocalCloseTarget::Document(url) => self.close_document_after_save(url),
            LocalCloseTarget::Open(path) => self.open_selected_after_save(path),
            LocalCloseTarget::Exit => self.try_exit_for_update(),
        }
        self.record_recovery();
    }

    #[allow(deprecated)]
    fn present_unsaved_dialog(&mut self, target: LocalCloseTarget, unsaved: Vec<PathBuf>) {
        // Suspend and cancel relevant autosave timers before presenting the
        // prompt so waiting at the dialog cannot save edits before "Don't Save".
        self.autosave_suspended = true;
        match &target {
            LocalCloseTarget::Document(url) => {
                if let Some(root) = self.model.project_url.clone() {
                    let target_url = crate::model::standardize(url.clone());
                    cancel_autosaves(|armed| {
                        crate::model::standardize(root.join(armed.path().raw_value())) == target_url
                    });
                }
            }
            _ => cancel_autosaves(|_| true),
        }
        let lang = self.language;
        let window = UI.with(|ui| ui.window.borrow().clone());
        let message = if unsaved.len() == 1 {
            let name = unsaved[0]
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            tr1(lang, "close.unsaved_one", &name)
        } else {
            crate::l10n::trn(lang, "close.unsaved_many", &[&unsaved.len().to_string()])
        };
        let dialog = gtk4::MessageDialog::new(
            window.as_ref().map(|window| window.upcast_ref::<gtk4::Window>()),
            gtk4::DialogFlags::MODAL,
            gtk4::MessageType::Question,
            gtk4::ButtonsType::None,
            &message,
        );
        dialog.set_secondary_text(Some(&tr(lang, "close.unsaved_detail")));
        dialog.add_button(&tr(lang, "close.save"), gtk4::ResponseType::Accept);
        dialog.add_button(&tr(lang, "close.dont_save"), gtk4::ResponseType::Reject);
        dialog.add_button(&tr(lang, "close.cancel"), gtk4::ResponseType::Cancel);
        dialog.connect_response(move |dialog, response| {
            let choice = match response {
                gtk4::ResponseType::Accept => Some(CloseChoice::Save),
                gtk4::ResponseType::Reject => Some(CloseChoice::Discard),
                _ => Some(CloseChoice::Cancel),
            };
            let states = vec![DocumentSaveState::Dirty; unsaved.len().max(1)];
            let step = close_step(&states, choice);
            let target = target.clone();
            with_app_state_mut(move |st| {
                st.autosave_suspended = false;
                match step {
                    CloseStep::SaveThenClose => st.finish_local_close(target, true),
                    CloseStep::Close => st.finish_local_close(target, false),
                    CloseStep::Stay | CloseStep::Ask => {
                        if matches!(target, LocalCloseTarget::Exit) {
                            crate::update::cancel_armed_update();
                        }
                        st.rearm_autosaves();
                    }
                }
            });
            dialog.close();
        });
        dialog.present();
    }

    fn try_exit_for_update(&mut self) {
        if let Err(error) = crate::update::try_exit_for_update(end_terminal) {
            self.toast(&error);
        }
    }

    fn leave_for_update(&mut self) {
        if self.model.remote.is_some() {
            self.stop_and_join_disk_rewrites();
            if !self.model.has_pending_remote_uploads() {
                self.finish_recovery();
                self.try_exit_for_update();
                return;
            }
            self.begin_remote_save(RemoteSaveAction::ExitForUpdate);
            return;
        }
        self.confirm_local_close(LocalCloseTarget::Exit);
    }

    fn close_document_after_save(&mut self, url: PathBuf) {
        let std_url = crate::model::standardize(url.clone());
        let closing = editor_feature::editor_split::EditorSplit::closing(
            &std_url,
            self.model.active_document_url.as_deref(),
            self.editor_split.as_ref(),
        );
        let promote = match closing {
            editor_feature::editor_split::SplitClosing::Keep => None,
            editor_feature::editor_split::SplitClosing::DropPassive => {
                self.editor_split = None;
                None
            }
            editor_feature::editor_split::SplitClosing::PromotePassive => {
                self.editor_split.take().map(|s| s.other)
            }
        };
        self.model.close_document(&url);
        self.closed_documents.retain(|closed| closed != &url);
        self.closed_documents.push(url);
        if let Some(other) = promote {
            if self.model.active_document_url.as_deref() != Some(other.as_path()) {
                if let Some(tx) = self.tx.clone() {
                    self.model.activate_document(other, tx);
                }
            }
        }
        // Closing the active tab selects the next session; bind the editor
        // to it now, or the closed file's text stays on screen.
        self.drain_side_effects();
        self.refresh_after_document_change();
        self.sync_split_pane();
        // The open-source set changed: refresh so the helper drops the
        // override and SyncTeX can rebind (no edit-revision bump).
        self.model.request_embedded_refresh(&self.store);
        self.model.request_embedded_restart(&self.store);
        self.arm_embedded_timer();
    }

    pub fn reload_active(&mut self) {
        self.model.reload_active_document_from_disk();
        self.refresh_editor_from_session();
        self.refresh_after_document_change();
    }

    pub fn resolve_conflict(&mut self, use_disk: bool) {
        self.model.resolve_conflict(use_disk);
        self.refresh_editor_from_session();
        self.refresh_after_document_change();
    }

    /// `jumpTo(line:column:highlight:)` — reveal the position in the editor
    /// and update the tracked selection (UTF-16 units, like `NSTextView`).
    /// The find indicator only flashes when `highlight` is set.
    pub fn jump_to(&mut self, line: usize, column: usize, highlight: bool) {
        if let Some(editor) = &self.editor {
            let text = editor.text();
            let utf16 = line_col_to_utf16(&text, line.saturating_sub(1), column);
            if let Some(fold) = &self.fold {
                let at = gtk_editor_adapter::utf16_offset_to_char_offset(&text, utf16);
                fold.reveal(&[at..at]);
            }
            editor.reveal_selection(
                editor_feature::EditorTextRange {
                    location: utf16 as i64,
                    length: 0,
                },
                highlight,
            );
            self.model.editor_selection = (utf16, 0);
        }
    }

    pub fn jump_to_issue(&mut self, index: usize) {
        if let Some(issue) = self.filtered_issues().get(index).cloned() {
            self.open_issue(&issue);
        }
    }

    /// Next/Previous Issue from the caret — the rule is `WorkspaceModel::step_issue`.
    pub fn step_issue_action(&mut self, forward: bool) {
        if self.model.retire_stale_checker_issues() {
            self.refresh_issues();
        }
        let caret = self.editor.as_ref().map_or((0, 0), |editor| {
            let buffer = editor.buffer();
            let at = buffer.iter_at_mark(&buffer.get_insert());
            (at.line() as i64 + 1, at.line_offset() as i64)
        });
        if let Some(issue) = self.model.step_issue(caret, forward) {
            self.open_issue(&issue);
        }
    }

    fn open_issue(&mut self, issue: &build_core::BuildIssueRecord) {
        let (Some(path), Some(line)) = (self.model.issue_url(issue), issue.line) else { return };
        self.open_at(path, line.max(1) as usize, issue.column.unwrap_or(0) as usize);
    }

    /// Caret to `line` (1-based) and char `column` of `path`, activating it
    /// first when another document is active.
    fn open_at(&mut self, path: PathBuf, line: usize, column: usize) {
        if let Some(tx) = self.tx.clone() {
            self.swap_split_if_passive(&path);
            self.model.activate_document_at_line(path, line, column, tx);
        }
        self.refresh_git_diff();
        self.drain_side_effects();
    }

    /// The visible editor's live text and the caret's UTF-8 offset in it.
    fn caret_text(&self) -> Option<(String, usize)> {
        if self.editor_stack_child() != "editor" {
            return None;
        }
        let buffer = self.editor.as_ref()?.buffer();
        let text = buffer.text(&buffer.start_iter(), &buffer.end_iter(), true).to_string();
        let caret = buffer.iter_at_mark(&buffer.get_insert()).offset() as usize;
        let offset = text.char_indices().nth(caret).map_or(text.len(), |(byte, _)| byte);
        Some((text, offset))
    }

    /// Quick Open: the project's source files by fuzzy path.
    pub fn quick_open_action(&mut self) {
        let files = self.model.quick_open_paths();
        let candidates: Vec<String> = files.keys().cloned().collect();
        show_picker(
            "navigation.quick_open_placeholder",
            move |query| {
                project_core::QuickOpen::filter(query, &candidates).into_iter().map(|path| (ListRow::text(&path), path)).collect()
            },
            move |_, path| {
                let Some(url) = path.and_then(|path| files.get(&path).cloned()) else { return false };
                with_app_state_mut(move |st| {
                    if st.model.is_active_document(&url) {
                        // No editor is attached for the file already shown: take
                        // the keyboard once the picker has closed and refocused.
                        st.focus_next_editor = None;
                        glib::idle_add_local_once(|| {
                            with_app_state_mut(|st| {
                                if let Some(editor) = &st.editor {
                                    editor.view().grab_focus();
                                }
                            })
                        });
                    } else {
                        st.focus_next_editor = Some(url.clone());
                    }
                    st.activate_document(url);
                });
                true
            },
        );
    }

    /// Go to Line: `N` or `N:C` in the active document.
    pub fn go_to_line_action(&mut self) {
        if self.editor_stack_child() != "editor" {
            return;
        }
        show_picker("navigation.go_to_line_placeholder", |_| Vec::<(ListRow, ())>::new(), |query, _| {
            if WorkspaceModel::go_to_line_target(query, usize::MAX).is_none() {
                return false;
            }
            let query = query.to_string();
            with_app_state_mut(move |st| {
                let lines = st.editor.as_ref().map_or(1, |editor| editor.buffer().line_count().max(1) as usize);
                if let Some((line, column)) = WorkspaceModel::go_to_line_target(&query, lines) {
                    st.jump_to(line, column, false);
                }
            });
            true
        });
    }

    /// Go to Symbol: the project outline, then its labels.
    pub fn go_to_symbol_action(&mut self) {
        let detail = |file: &Path, line: usize| {
            format!("{}:{line}", file.file_name().map(|n| n.to_string_lossy()).unwrap_or_default())
        };
        let top = self.model.outline_items.iter().map(|i| i.level).min().unwrap_or(0);
        let symbols: Vec<(String, i32, String, PathBuf, usize)> = self
            .model
            .outline_items
            .iter()
            .map(|i| (i.title.clone(), 8 + (i.level - top) as i32 * 12, detail(&i.file, i.line), i.file.clone(), i.line))
            .chain(self.model.label_items.iter().map(|i| (i.name.clone(), 8, detail(&i.file, i.line), i.file.clone(), i.line)))
            .collect();
        show_picker(
            "navigation.go_to_symbol_placeholder",
            move |query| {
                let query = query.to_lowercase();
                symbols
                    .iter()
                    .filter(|(title, ..)| title.to_lowercase().contains(&query))
                    .map(|(title, indent, detail, file, line)| {
                        (ListRow { indent: *indent, detail: detail.clone(), ..ListRow::text(title) }, (file.clone(), *line))
                    })
                    .collect()
            },
            |_, target| {
                let Some((file, line)) = target else { return false };
                with_app_state_mut(move |st| st.open_at(file, line, 0));
                true
            },
        );
    }

    /// The hover preview of the key at `utf8_offset` of the editor's
    /// `text`; none while previews are off or outside TeX sources.
    fn reference_preview(&mut self, text: &str, utf8_offset: usize) -> Option<ReferencePreview> {
        let tex = self.model.active_document_url.as_deref().and_then(Path::extension).is_some_and(|e| {
            matches!(e.to_string_lossy().to_lowercase().as_str(), "tex" | "ltx" | "sty" | "cls")
        });
        (self.store.reference_hover_enabled() && tex).then(|| self.model.reference_preview(text, utf8_offset)).flatten()
    }

    /// Go to Definition (F12) for the reference at the caret.
    pub fn go_to_definition_action(&mut self) {
        let Some((text, offset)) = self.caret_text() else { return };
        match self.model.definition_at(&text, offset) {
            Some(Definition::Source(path, line, column)) => self.open_at(path, line, column),
            Some(Definition::External(path)) => self.open_external(&path),
            Some(Definition::Missing(key)) => self.toast(&tr1(self.language, "navigation.no_definition", &key)),
            None => {}
        }
    }

    /// Rename Label (F2) for the label or reference at the caret.
    #[allow(deprecated)]
    pub fn rename_label_action(&mut self) {
        let Some((text, offset)) = self.caret_text() else { return };
        let Some(token) = ReferenceToken::at(&text, offset)
            .filter(|t| matches!(t.kind, ReferenceTokenKind::Label | ReferenceTokenKind::Reference))
        else {
            return;
        };
        let lang = self.language;
        let window = UI.with(|ui| ui.window.borrow().clone());
        let dialog = gtk4::MessageDialog::new(
            window.as_ref().map(|w| w.upcast_ref::<gtk4::Window>()),
            gtk4::DialogFlags::MODAL,
            gtk4::MessageType::Question,
            gtk4::ButtonsType::None,
            &tr(lang, "navigation.rename_title"),
        );
        dialog.set_secondary_text(Some(&tr1(lang, "navigation.rename_message", &token.key)));
        let entry = gtk4::Entry::new();
        entry.set_text(&token.key);
        entry.set_activates_default(true);
        entry.select_region(0, -1);
        let problem = gtk4::Label::new(None);
        problem.add_css_class("error");
        problem.set_wrap(true);
        problem.set_visible(false);
        let area = dialog.message_area().downcast::<gtk4::Box>().unwrap();
        area.append(&entry);
        area.append(&problem);
        dialog.add_button(&tr(lang, "navigation.cancel"), gtk4::ResponseType::Cancel);
        dialog
            .add_button(&tr(lang, "navigation.rename_button"), gtk4::ResponseType::Accept)
            .add_css_class("suggested-action");
        dialog.set_default_response(gtk4::ResponseType::Accept);
        let old = token.key;
        dialog.connect_response(move |d, response| {
            if response != gtk4::ResponseType::Accept {
                // Closing the prompt also cancels a scan that has not answered yet.
                with_app_state_mut(|st| st.rename_prompt = None);
                d.close();
                return;
            }
            let (old, new) = (old.clone(), entry.text().to_string());
            // One rename at a time: the scan answers on a later main-loop turn.
            d.set_response_sensitive(gtk4::ResponseType::Accept, false);
            let (dialog, problem) = (d.clone(), problem.clone());
            with_app_state_mut(move |st| st.begin_rename_label(old, new, dialog, problem));
        });
        dialog.present();
    }

    /// Renames label `old` to `new`. The scan of the project's files runs on
    /// a worker thread; the prompt stays open, and shows the problem when
    /// nothing changed.
    #[allow(deprecated)]
    fn begin_rename_label(&mut self, old: String, new: String, dialog: gtk4::MessageDialog, problem: gtk4::Label) {
        let inputs = match self.model.rename_label_inputs(&old, &new) {
            Ok(inputs) => inputs,
            Err(error) => return Self::show_rename_outcome(&dialog, &problem, Some(self.rename_problem(error))),
        };
        self.rename_scans += 1;
        let scan = self.rename_scans;
        self.rename_prompt = Some((scan, dialog, problem));
        std::thread::spawn(move || {
            let users = WorkspaceModel::files_using_label(inputs, &old);
            // `invoke` needs `Send`: only plain data crosses back.
            glib::MainContext::default()
                .invoke(move || with_app_state_mut(move |st| st.finish_rename_label(scan, &old, &new, users)));
        });
    }

    /// The answer of scan number `scan`, on the main thread: edits the active
    /// document through the editor, rewrites the other `users` on a worker
    /// and reports the count. Nothing happens when its prompt was closed
    /// meanwhile.
    fn finish_rename_label(&mut self, scan: u64, old: &str, new: &str, users: Vec<PathBuf>) {
        if self.rename_prompt.as_ref().map(|(waiting, ..)| *waiting) != Some(scan) {
            return;
        }
        let Some((_, dialog, problem)) = self.rename_prompt.take() else { return };
        let editor_text = self.editor.as_ref().map(|editor| {
            let buffer = editor.buffer();
            buffer.text(&buffer.start_iter(), &buffer.end_iter(), true).to_string()
        });
        let outcome = match self.model.rename_label_active(old, new, editor_text, &users) {
            Err(error) => Some(self.rename_problem(error)),
            Ok(_) if new == old => None,
            Ok(mut done) => {
                if let Some(editor) = self.editor.clone().filter(|_| !done.active_edits.is_empty()) {
                    crate::search::apply_utf16_edits(editor.buffer(), &std::mem::take(&mut done.active_edits));
                    self.refresh_after_document_change();
                }
                // The other files are rewritten off the main loop, as Replace all's.
                let (old, new) = (old.to_string(), new.to_string());
                self.spawn_disk_rewrites(
                    users,
                    move |_, disk| match ProjectLanguageIndex::rename_label(disk, &old, &new) {
                        (_, 0) => Rewrite::Unchanged,
                        (text, count) => Rewrite::Write(text, count),
                    },
                    done,
                    Self::report_rename_label,
                );
                None
            }
        };
        Self::show_rename_outcome(&dialog, &problem, outcome);
    }

    fn report_rename_label(&mut self, done: ProjectReplace) {
        self.model.refresh_structure();
        self.refresh_sidebar();
        let mut note = trn(self.language, "navigation.renamed", &[&done.matches.to_string(), &done.files.to_string()]);
        if let Some(failed) = self.write_failed_note(&done.failed) {
            note = format!("{note} {failed}");
        }
        self.toast(&note);
    }

    /// The warning for files a Rename Label or Replace all could not
    /// change, by project-relative path.
    fn write_failed_note(&self, failed: &[PathBuf]) -> Option<String> {
        self.project_files_note("project.write_failed", failed)
    }

    /// `key`'s text naming `files` by their project paths; None for no files.
    fn project_files_note(&self, key: &str, files: &[PathBuf]) -> Option<String> {
        if files.is_empty() {
            return None;
        }
        let root = self.model.project_url.clone().unwrap_or_default();
        let names: Vec<String> = files
            .iter()
            .map(|url| {
                WorkspaceModel::relative_path(url, &root)
                    .map_or_else(|_| url.display().to_string(), |rel| rel.raw_value().to_string())
            })
            .collect();
        Some(tr1(self.language, key, &names.join(", ")))
    }

    fn rename_problem(&self, error: RenameError) -> String {
        let lang = self.language;
        match error {
            RenameError::Invalid => tr(lang, "navigation.rename_invalid"),
            RenameError::Exists(name) => tr1(lang, "navigation.rename_exists", &name),
            RenameError::Dirty(file) => {
                let name = file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                tr1(lang, "navigation.rename_dirty", &name)
            }
            RenameError::ReadOnly => READ_ONLY_PROJECT.into(),
        }
    }

    /// Closes the Rename Label prompt, or shows `problem` in it and lets the
    /// user try again.
    #[allow(deprecated)]
    fn show_rename_outcome(dialog: &gtk4::MessageDialog, label: &gtk4::Label, problem: Option<String>) {
        let Some(problem) = problem else { return dialog.close() };
        label.set_text(&problem);
        label.set_visible(true);
        dialog.set_response_sensitive(gtk4::ResponseType::Accept, true);
    }

    pub fn filtered_issues(&self) -> Vec<build_core::BuildIssueRecord> {
        let mode = issue_filter_mode();
        self.model
            .issues()
            .filter(|i| match mode {
                1 => i.severity == build_core::BuildIssueSeverity::Error,
                2 => i.severity == build_core::BuildIssueSeverity::Warning && !i.is_bad_box(),
                3 => i.is_bad_box(),
                _ => true,
            })
            .cloned()
            .collect()
    }

    // ── build / terminal actions ───────────────────────────────────────────

    pub fn start_build_action(&mut self) {
        if self.model.remote.is_some() {
            self.begin_remote_save(RemoteSaveAction::Build(None));
            return;
        }
        self.model.start_build(&self.store, self.language);
        self.restart_embedded_preview();
        self.refresh_build_ui();
    }

    /// Also withdraws a remote Build still uploading or queued: its sources
    /// still upload, but `finish_remote_save` then starts no compiler.
    pub fn cancel_build_action(&mut self) {
        let not_started = |action: &mut Option<RemoteSaveAction>| {
            if matches!(action, Some(RemoteSaveAction::Build(_))) {
                *action = Some(RemoteSaveAction::Save);
            }
        };
        // A pending Build that already runs is the model's to cancel.
        if !self.remote_save_building {
            not_started(&mut self.pending_remote_save);
        }
        not_started(&mut self.queued_remote_save);
        // Nor may a manual build queued behind a live run start when it ends.
        self.model.live.cancel_queued_manual();
        self.model.cancel_build();
        self.refresh_build_ui();
    }

    /// A build runs, or a remote one waits for its upload.
    fn build_requested(&self) -> bool {
        self.model.is_building()
            || [&self.pending_remote_save, &self.queued_remote_save]
                .iter()
                .any(|action| matches!(action, Some(RemoteSaveAction::Build(_))))
    }

    pub fn toggle_build_action(&mut self) {
        if self.build_requested() {
            self.cancel_build_action();
        } else {
            self.start_build_action();
        }
    }

    pub fn run_custom_command_action(&mut self) {
        let acknowledged = self.store.settings.build.custom_shell_acknowledged;
        let shell = self.store.custom_shell_executable();
        self.model.run_custom_command(acknowledged, &shell);
        self.model.console_section = ConsoleSection::Terminal;
        self.refresh_console_visibility();
        self.drain_side_effects();
    }

    pub fn clean_artifacts_action(&mut self) {
        match self.model.clean_build_artifacts() {
            Ok(()) => self.toast(&tr(self.language, "command.clean")),
            Err(problem) => self.toast(problem),
        }
        self.drain_side_effects();
    }

    /// `openTodo(_:)` — the model parks cross-file jumps in `pending_jump`
    /// (replayed by `apply_activate`); a same-file jump publishes through
    /// `on_jump_to`, which `drain_side_effects` lands immediately here.
    pub fn open_todo(&mut self, item: &DocumentTodoItem) {
        if let Some(tx) = self.tx.clone() {
            self.model.open_todo(item, tx);
        }
        self.drain_side_effects();
    }

    /// TODOs `+` — `addTodo()`: inserts `% TODO: ` at the caret when the
    /// active document is .tex (the buffer's change hook submits the edit
    /// through the session, like `insertText`), otherwise appends it to the
    /// build target on disk — guarded against dirty sessions by the model.
    pub fn add_todo_action(&mut self) {
        let active_is_tex = self
            .model
            .active_document_url
            .as_ref()
            .and_then(|u| u.extension())
            .map(|e| e.eq_ignore_ascii_case("tex"))
            .unwrap_or(false);
        if active_is_tex {
            let Some(editor) = self.editable_editor() else { return };
            let buffer = editor.buffer().clone();
            buffer.begin_user_action();
            buffer.insert_at_cursor("% TODO: ");
            buffer.end_user_action();
            self.refresh_after_document_change();
        } else {
            let outcome = self.model.append_todo_to_target();
            if let Some(target) = self.model.todo_append_target() {
                self.report_todo_outcome(&target, &outcome);
            }
            self.model.refresh_structure();
            self.refresh_sidebar();
        }
    }

    /// `insertAtCaret` — replaces the selection with `text` as one undoable
    /// edit in the visible, editable editor and focuses it. False when there
    /// is none (no document, read-only, a diff covering it) so the caller
    /// can fall back instead of editing a hidden document.
    pub fn insert_at_cursor_action(&mut self, text: &str) -> bool {
        let Some(editor) = self.editable_editor() else { return false };
        let buffer = editor.buffer().clone();
        buffer.begin_user_action();
        buffer.delete_selection(true, true);
        buffer.insert_at_cursor(text);
        buffer.end_user_action();
        self.refresh_after_document_change();
        editor.view().grab_focus();
        true
    }

    /// The visible editor when it may be edited: not covered by a diff,
    /// not read-only, no input-method preedit pending.
    pub(crate) fn editable_editor(&self) -> Option<Rc<GtkEditorAdapter>> {
        if self.editor_stack_child() != "editor" {
            return None;
        }
        self.editor.clone().filter(|e| e.view().is_editable() && !e.has_marked_text())
    }

    /// Cites `keys` at the caret of the editable .tex document
    /// (`citation_insertion`: joins an open cite group, otherwise the
    /// project's natbib/biblatex command). False when there is none.
    pub fn insert_citation_action(&mut self, keys: &[String]) -> bool {
        let active_is_tex = self
            .model
            .active_document_url
            .as_ref()
            .and_then(|u| u.extension())
            .is_some_and(|e| e.eq_ignore_ascii_case("tex"));
        let Some(editor) = self.editable_editor().filter(|_| active_is_tex) else { return false };
        crate::bib_import::insert_citation(editor.buffer(), keys, &self.model.project_vocabulary.packages);
        self.refresh_after_document_change();
        editor.view().grab_focus();
        true
    }

    /// BibTeX row: cites the key at the caret of an editable .tex
    /// document; otherwise, or when `open` is set, shows the entry's line
    /// in its .bib file.
    pub fn bibliography_action(&mut self, index: usize, open: bool) {
        let Some(item) = self.model.bibliography_items.get(index).cloned() else { return };
        if !open && self.insert_citation_action(std::slice::from_ref(&item.entry.key)) {
            return;
        }
        if let Some(tx) = self.tx.clone() {
            self.swap_split_if_passive(&item.url);
            self.model.activate_document_at_line(item.url, item.line, 0, tx);
        }
        self.drain_side_effects();
    }

    /// Shows `note` under the BibTeX filter (hidden for `None`), where
    /// reference imports report progress and results.
    pub fn set_bibliography_note(&self, note: Option<&str>) {
        UI.with(|ui| {
            if let Some((row, label)) = ui.bib_note.borrow().as_ref() {
                label.set_text(note.unwrap_or_default());
                row.set_visible(note.is_some());
            }
        });
    }

    /// Hides the note if it still says `shown`: a dropped reply takes back
    /// its own progress note, not a newer one.
    fn clear_bibliography_note_if(&self, shown: &str) {
        let showing = UI.with(|ui| {
            ui.bib_note
                .borrow()
                .as_ref()
                .is_some_and(|(row, label)| row.is_visible() && label.text() == shown)
        });
        if showing {
            self.set_bibliography_note(None);
        }
    }

    /// Shows the BibTeX pane, where import notes appear. Imports cite into
    /// the active .tex document, so without one they stop here.
    fn begin_reference_import(&mut self) -> bool {
        self.model.sidebar_visible = true;
        self.model.sidebar_section = SidebarSection::BibTeX;
        self.refresh_console_visibility();
        self.refresh_sidebar();
        let active_is_tex = self
            .model
            .active_document_url
            .as_ref()
            .and_then(|u| u.extension())
            .is_some_and(|e| e.eq_ignore_ascii_case("tex"));
        if !active_is_tex {
            self.set_bibliography_note(Some(&tr(self.language, "bibimport.no_tex")));
        }
        active_is_tex
    }

    /// "Add Reference from DOI, arXiv or ISBN…": one identifier field;
    /// invalid input is flagged inline and sends no request.
    #[allow(deprecated)]
    pub fn add_reference_action(&mut self) {
        if !self.begin_reference_import() {
            return;
        }
        let lang = self.language;
        let window = UI.with(|ui| ui.window.borrow().clone());
        let dialog = gtk4::MessageDialog::new(
            window.as_ref().map(|w| w.upcast_ref::<gtk4::Window>()),
            gtk4::DialogFlags::MODAL,
            gtk4::MessageType::Question,
            gtk4::ButtonsType::None,
            &tr(lang, "bibimport.title"),
        );
        let entry = gtk4::Entry::new();
        entry.set_placeholder_text(Some(&tr(lang, "bibimport.placeholder")));
        entry.set_activates_default(true);
        entry.set_width_chars(36);
        a11y(&entry, "pitex.bibimport.field", "bibimport.placeholder");
        let invalid = gtk4::Label::new(Some(&tr(lang, "bibimport.invalid")));
        invalid.set_wrap(true);
        invalid.set_max_width_chars(40);
        invalid.add_css_class("error");
        invalid.set_visible(false);
        a11y(&invalid, "pitex.bibimport.invalid", "bibimport.invalid");
        {
            let invalid = invalid.clone();
            entry.connect_changed(move |_| invalid.set_visible(false));
        }
        let area = dialog.message_area().downcast::<gtk4::Box>().unwrap();
        area.append(&entry);
        area.append(&invalid);
        dialog.add_button(&tr(lang, "workspace.prompt_cancel"), gtk4::ResponseType::Cancel);
        dialog
            .add_button(&tr(lang, "bibimport.add"), gtk4::ResponseType::Accept)
            .add_css_class("suggested-action");
        dialog.set_default_response(gtk4::ResponseType::Accept);
        let origin = self.callback_origin();
        dialog.connect_response(move |d, response| {
            if response == gtk4::ResponseType::Accept {
                let Some(id) = ReferenceIdentifier::parse(&entry.text()) else {
                    invalid.set_visible(true);
                    return;
                };
                with_origin_state_mut(origin.clone(), move |st| st.import_reference(id));
            }
            d.close();
        });
        dialog.present();
    }

    /// Fetches `id`'s BibTeX off the main loop, appends it to the
    /// project's .bib and cites it. An entry with the same DOI is cited
    /// without a request.
    pub fn import_reference(&mut self, id: ReferenceIdentifier) {
        if !self.begin_reference_import() {
            return;
        }
        let Some((main, linked, declared)) = self.model.bibliography_import_inputs() else { return };
        let needs_kpsewhich = linked.is_empty() && declared.as_ref().is_some_and(|p| !p.exists());
        if !needs_kpsewhich {
            let target = crate::bib_import::resolve_import_target(
                &main,
                &linked,
                declared.clone(),
                |_, _| crate::model::TexLibrary::Missing,
            );
            let bib = self.import_target_text(&target.0);
            if let Some(key) = id.doi().and_then(|doi| BibliographyImport::key_for_doi(&bib, &doi)) {
                self.cite_imported(&[key], None, None);
                return;
            }
        }
        self.set_bibliography_note(Some(&tr(self.language, "bibimport.fetching")));
        let version = self.app_version.clone();
        let origin = self.callback_origin();
        std::thread::spawn(move || {
            let target = crate::bib_import::resolve_import_target(
                &main,
                &linked,
                declared,
                crate::bib_import::kpsewhich,
            );
            let existing_disk = std::fs::read_to_string(&target.0).unwrap_or_default();
            let already_on_disk = id
                .doi()
                .and_then(|doi| BibliographyImport::key_for_doi(&existing_disk, &doi));
            let response = if already_on_disk.is_some() {
                Ok(String::new())
            } else {
                let (url, accept) = id.request();
                crate::bib_import::fetch(&url, Some(accept), 20, &version)
            };
            // `invoke` needs `Send`: only plain data crosses back.
            glib::MainContext::default().invoke(move || {
                with_app_state_mut(move |st| st.finish_reference_import(&origin, &id, &target, response));
            });
        });
    }

    /// `target` is the .bib and whether the document declares it. The
    /// reply is dropped once `origin`'s document is no longer active: its
    /// .bib and citation belong to that document.
    fn finish_reference_import(
        &mut self,
        origin: &CallbackOrigin,
        id: &ReferenceIdentifier,
        (target, declared): &(PathBuf, bool),
        response: Result<String, String>,
    ) {
        let lang = self.language;
        if !self.origin_is_active(origin) {
            return self.clear_bibliography_note_if(&tr(lang, "bibimport.fetching"));
        }
        // Another import may have added this reference while the request ran.
        let bib = self.import_target_text(target);
        if let Some(key) = id.doi().and_then(|doi| BibliographyImport::key_for_doi(&bib, &doi)) {
            self.cite_imported(&[key], None, None);
            return;
        }
        let imported = response.and_then(|body| {
            let existing = self.import_existing_keys(target);
            let (key, entry) = BibliographyImport::imported_entry(&body, id, &existing)
                .ok_or_else(|| "the response holds no reference".to_string())?;
            Ok((key, self.append_imported(target, &[entry])?))
        });
        match imported {
            Ok((key, created)) => {
                if created {
                    self.install_watchers();
                }
                let note = trn(lang, "bibimport.added", &[&key, &file_name(target)]);
                self.cite_imported(&[key], Some(note), created.then_some((target.as_path(), *declared)));
            }
            Err(reason) => self.set_bibliography_note(Some(&tr1(lang, "bibimport.failed", &reason))),
        }
    }

    /// "Insert Citation from Zotero…": Better BibTeX's picker, off the main
    /// loop. Picked entries the project lacks are appended to its .bib,
    /// then every pick is cited.
    pub fn zotero_cite_action(&mut self) {
        if !self.begin_reference_import() {
            return;
        }
        // The picker may have opened behind other windows.
        self.set_bibliography_note(Some(&tr(self.language, "bibimport.zotero_waiting")));
        if std::mem::replace(&mut self.zotero_pick_pending, true) {
            return;
        }
        let inputs = self.model.bibliography_import_inputs();
        let version = self.app_version.clone();
        let origin = self.callback_origin();
        std::thread::spawn(move || {
            let pick = crate::bib_import::zotero_pick(|url, timeout| crate::bib_import::fetch(url, None, timeout, &version));
            let resolved_target = if matches!(pick, ZoteroPick::Picked(_)) {
                inputs.map(|(main, linked, declared)| {
                    crate::bib_import::resolve_import_target(
                        &main,
                        &linked,
                        declared,
                        crate::bib_import::kpsewhich,
                    )
                })
            } else {
                None
            };
            glib::MainContext::default().invoke(move || {
                with_app_state_mut(move |st| st.finish_zotero_pick(&origin, pick, resolved_target));
            });
        });
    }

    /// A pick made for `origin`'s document is dropped once that document
    /// is no longer active.
    fn finish_zotero_pick(
        &mut self,
        origin: &CallbackOrigin,
        pick: ZoteroPick,
        resolved_target: Option<(PathBuf, bool)>,
    ) {
        self.zotero_pick_pending = false;
        let lang = self.language;
        if !self.origin_is_active(origin) {
            return self.clear_bibliography_note_if(&tr(lang, "bibimport.zotero_waiting"));
        }
        self.set_bibliography_note(None);
        let picked = match pick {
            ZoteroPick::NotRunning => {
                return self.set_bibliography_note(Some(&tr(lang, "bibimport.zotero_not_running")));
            }
            ZoteroPick::Failed(reason) => return self.set_bibliography_note(Some(&tr1(lang, "bibimport.failed", &reason))),
            ZoteroPick::Picked(picked) => picked,
        };
        if let Some(window) = UI.with(|ui| ui.window.borrow().clone()) {
            window.present();
        }
        let Some((target, declared)) = resolved_target else { return };
        let (keys, new_entries) = crate::bib_import::zotero_entries(&picked, &self.import_existing_keys(&target));
        // An empty pick is Zotero's cancel.
        if keys.is_empty() {
            return;
        }
        let created = if new_entries.is_empty() { Ok(false) } else { self.append_imported(&target, &new_entries) };
        match created {
            Ok(created) => {
                if created {
                    self.install_watchers();
                }
                let note = trn(lang, "bibimport.zotero_added", &[&keys.len().to_string(), &file_name(&target)]);
                self.cite_imported(&keys, Some(note), created.then_some((target.as_path(), declared)));
            }
            Err(reason) => self.set_bibliography_note(Some(&tr1(lang, "bibimport.failed", &reason))),
        }
    }

    /// The import target's current text: the editor when it shows it.
    fn import_target_text(&self, target: &Path) -> String {
        match self.editor.as_ref().filter(|_| self.model.is_active_document(target)) {
            Some(editor) => editor.text(),
            None => self.model.background_text(target),
        }
    }

    /// Keys an imported entry must not reuse: the project's citation keys
    /// and those in the target .bib as it is now.
    fn import_existing_keys(&self, target: &Path) -> std::collections::BTreeSet<String> {
        let text = self.import_target_text(target);
        let in_target = LanguageIndex::bibliography_entries(&text).into_iter().map(|entry| entry.key);
        self.model.citation_keys.iter().cloned().chain(in_target).collect()
    }

    /// Appends `entries` to `target`: through the editor as one undo step
    /// when it shows the file, otherwise through the model (open buffer or
    /// disk). True when the file was created.
    fn append_imported(&mut self, target: &Path, entries: &[String]) -> Result<bool, String> {
        if self.model.is_active_document(target) {
            let editor = self.editable_editor().ok_or_else(|| format!("{} is read-only", target.display()))?;
            let text = editor.text();
            let tail = BibliographyImport::appending(entries, &text)[text.len()..].to_string();
            let end = text.encode_utf16().count();
            crate::search::apply_utf16_edits(editor.buffer(), &[(end..end, tail)]);
            self.refresh_after_document_change();
            return Ok(false);
        }
        let created = self.model.append_bibliography(target, entries)?;
        self.model.refresh_structure();
        self.refresh_sidebar();
        Ok(created)
    }

    /// Cites `keys` and shows `note`, naming a .bib the import just
    /// `created`, with the preamble hint unless the document declares it.
    fn cite_imported(&mut self, keys: &[String], note: Option<String>, created: Option<(&Path, bool)>) {
        let lang = self.language;
        let mut parts: Vec<String> = note.into_iter().collect();
        if let Some((created, declared)) = created {
            let name = file_name(created);
            parts.push(match declared {
                true => tr1(lang, "bibimport.created_declared_bib", &name),
                false => trn(lang, "bibimport.created_bib", &[&name, &name]),
            });
        }
        // The user may have switched documents while Zotero was picking.
        if !self.insert_citation_action(keys) {
            parts.push(tr(lang, "bibimport.no_tex"));
        }
        let note = parts.join(" ");
        self.set_bibliography_note((!note.is_empty()).then_some(note.as_str()));
    }

    /// `renameTodo`/`removeTodo`/`toggleTodo` — active-document edits come
    /// back as a (UTF-16 range, replacement) applied through the buffer as
    /// a user action (`toggle_comment_action` path); other files are written
    /// by the model on disk unless a dirty session owns them.
    pub fn todo_edit_action(&mut self, item: &DocumentTodoItem, edit: TodoLineEdit) {
        let outcome = self.model.edit_todo(item, edit);
        if let TodoEditOutcome::Buffer(range, replacement) = outcome {
            if let Some(editor) = self.editor.clone() {
                crate::search::apply_utf16_edits(editor.buffer(), &[(range, replacement)]);
            }
            self.refresh_after_document_change();
            return;
        }
        self.report_todo_outcome(&item.url, &outcome);
        if outcome != TodoEditOutcome::Saved {
            // The rows may show a toggle or edit that did not land, under
            // an unchanged sidebar key: force them to rebuild from the model.
            let mut keys = self.rendered_sidebar_keys.get();
            keys[3] = 0;
            self.rendered_sidebar_keys.set(keys);
        }
        self.model.refresh_structure();
        self.refresh_sidebar();
    }

    /// Explains a todo disk write that did not land.
    fn report_todo_outcome(&self, url: &Path, outcome: &TodoEditOutcome) {
        let name = || {
            let root = self.model.project_url.clone().unwrap_or_default();
            WorkspaceModel::relative_path(url, &root)
                .map_or_else(|_| url.display().to_string(), |rel| rel.raw_value().to_string())
        };
        match outcome {
            TodoEditOutcome::Stale => self.toast(&tr1(self.language, "todos.stale", &name())),
            TodoEditOutcome::Dirty => {
                self.toast(&format!("{}: {}", name(), tr(self.language, "editor.unsaved")));
            }
            TodoEditOutcome::Failed => {
                if let Some(note) = self.write_failed_note(&[url.to_path_buf()]) {
                    self.toast(&note);
                }
            }
            TodoEditOutcome::ReadOnly => self.toast(READ_ONLY_PROJECT),
            TodoEditOutcome::Buffer(..) | TodoEditOutcome::Saved => {}
        }
    }

    /// Figure rows open in the system viewer — the GTK half of
    /// `NSWorkspace.shared.open(url)`. GTK 4.6 has no `FileLauncher`, so the
    /// launch goes through `gio::AppInfo`; failures get a window-modal
    /// error dialog (`MessageDialog` — `AlertDialog` needs GTK 4.10).
    #[allow(deprecated)]
    pub fn open_external(&self, url: &Path) {
        self.open_external_uri(&gio::File::for_path(url).uri());
    }

    /// `NSWorkspace.shared.open` — any URI, with the same error dialog.
    pub fn open_external_uri(&self, uri: &str) {
        if let Err(e) =
            gio::AppInfo::launch_default_for_uri(uri, gio::AppLaunchContext::NONE)
        {
            let window = UI.with(|ui| ui.window.borrow().clone());
            let dialog = gtk4::MessageDialog::new(
                window.as_ref().map(|w| w.upcast_ref::<gtk4::Window>()),
                gtk4::DialogFlags::MODAL,
                gtk4::MessageType::Error,
                gtk4::ButtonsType::Close,
                &e.to_string(),
            );
            dialog.connect_response(|d, _| d.close());
            dialog.present();
        }
    }

    /// The editor's selection → `model.editor_selection`. Typing moves the
    /// caret without the `mark-set` that tracks it, so actions that read the
    /// caret from the model call this first.
    fn sync_editor_selection(&mut self) {
        if let Some(range) = self.editor.as_ref().map(|e| e.selected_range()) {
            self.model.editor_selection = (
                range.location.max(0) as usize,
                range.length.max(0) as usize,
            );
        }
    }

    /// Edit → Toggle Line Comment — `toggleLineComment()`: the model computes
    /// the transformed line range (UTF-16), the buffer applies it as a user
    /// action so undo groups it and the adapter's change hook submits it.
    pub fn toggle_comment_action(&mut self) {
        let Some(editor) = self.editable_editor() else { return };
        // The transform reads the text the live selection belongs to.
        self.publish_session_snapshot();
        self.sync_editor_selection();
        let Some((range, transformed)) = self.model.toggle_line_comment_transform()
        else {
            return;
        };
        let text = editor.text();
        let start_char =
            gtk_editor_adapter::utf16_offset_to_char_offset(&text, range.start);
        let end_char = gtk_editor_adapter::utf16_offset_to_char_offset(&text, range.end);
        let buffer = editor.buffer().clone();
        buffer.begin_user_action();
        let mut start = buffer.iter_at_offset(start_char as i32);
        let mut end = buffer.iter_at_offset(end_char as i32);
        buffer.delete(&mut start, &mut end);
        let mut at = buffer.iter_at_offset(start_char as i32);
        buffer.insert(&mut at, &transformed);
        buffer.end_user_action();
        self.refresh_after_document_change();
    }

    /// Edit → Toggle Fold — keyboard path to the gutter's disclosure triangles.
    pub fn toggle_fold_action(&mut self) {
        if let Some(fold) = &self.fold {
            fold.toggle_at_caret();
        }
    }

    /// View → Focus Next/Previous Pane (F6 / Shift+F6): sidebar, editor,
    /// console, PDF preview, in screen order, skipping hidden panes.
    pub fn focus_pane_action(&mut self, forward: bool) {
        if self.model.project_url.is_none() {
            return;
        }
        let editor_widget = self.editor.as_ref().map(|e| e.view().clone().upcast::<gtk4::Widget>());
        UI.with(|ui| {
            let Some(window) = ui.window.borrow().as_ref().cloned() else { return };
            let sidebar = ui.outer_paned.borrow().as_ref().and_then(|p| p.start_child());
            let console = ui.console_paned.borrow().as_ref().and_then(|p| p.end_child());
            let preview = ui.inner_paned.borrow().as_ref().and_then(|p| p.end_child());
            let mut panes: Vec<(gtk4::Widget, gtk4::Widget)> = Vec::new();
            if let Some(root) = sidebar.filter(|w| w.is_mapped()) {
                if let Some(target) = first_focusable_widget(&root) {
                    panes.push((root, target));
                }
            }
            if let Some(ed) = editor_widget.filter(|w| w.is_mapped() && w.is_sensitive()) {
                panes.push((ed.clone(), ed));
            }
            if let Some(root) = console.filter(|w| w.is_mapped()) {
                if let Some(target) = first_focusable_widget(&root) {
                    panes.push((root, target));
                }
            }
            if let Some(root) = preview.filter(|w| w.is_mapped()) {
                if let Some(target) = first_focusable_widget(&root) {
                    panes.push((root, target));
                }
            }
            let focus = gtk4::prelude::GtkWindowExt::focus(&window);
            let current = focus.as_ref().and_then(|f| {
                panes.iter().position(|(root, _)| f == root || f.is_ancestor(root))
            });
            if let Some(index) = next_pane_index(current, panes.len(), forward) {
                panes[index].1.grab_focus();
            }
        });
    }

    /// Format menu — `surroundSelection(prefix:suffix:)`: wraps (or unwraps)
    /// the selection as one user action and keeps the text selected.
    pub fn surround_action(&mut self, prefix: &str, suffix: &str) {
        if self.editor_stack_child() != "editor" {
            return;
        }
        let Some(editor) = self.editor.clone() else { return };
        if !editor.view().is_editable() || editor.has_marked_text() {
            return;
        }
        let range = editor.selected_range();
        let start = range.location.max(0) as usize;
        let line_break = document_line_break(editor.buffer().upcast_ref());
        let edit = editor_feature::editor_text::surround_edit(
            &editor.text(),
            start..start + range.length.max(0) as usize,
            &with_line_break(prefix, line_break),
            &with_line_break(suffix, line_break),
        );
        apply_selection_edit(editor.buffer(), &edit);
        editor.view().scroll_mark_onscreen(&editor.buffer().get_insert());
        self.refresh_after_document_change();
        editor.view().grab_focus();
    }

    /// Format → Wrap in Environment… — `wrapInEnvironment()`: the name
    /// prompt (default `itemize`), then `surround_action`.
    #[allow(deprecated)]
    pub fn wrap_environment_dialog(&mut self) {
        if self.editor_stack_child() != "editor" {
            return;
        }
        let Some(editor) = self.editor.as_ref() else { return };
        if !editor.view().is_editable() || editor.has_marked_text() {
            return;
        }
        let lang = self.language;
        let window = UI.with(|ui| ui.window.borrow().clone());
        let dialog = gtk4::MessageDialog::new(
            window.as_ref().map(|w| w.upcast_ref::<gtk4::Window>()),
            gtk4::DialogFlags::MODAL,
            gtk4::MessageType::Question,
            gtk4::ButtonsType::None,
            &tr(lang, "command.format_environment_name"),
        );
        let entry = gtk4::Entry::new();
        entry.set_text("itemize");
        entry.set_activates_default(true);
        dialog
            .message_area()
            .downcast::<gtk4::Box>()
            .unwrap()
            .append(&entry);
        dialog.add_button(&tr(lang, "workspace.prompt_cancel"), gtk4::ResponseType::Cancel);
        dialog
            .add_button(&tr(lang, "command.format_wrap"), gtk4::ResponseType::Accept)
            .add_css_class("suggested-action");
        dialog.set_default_response(gtk4::ResponseType::Accept);
        let entry_cb = entry.clone();
        let origin = self.callback_origin();
        dialog.connect_response(move |d, response| {
            let name = entry_cb.text().trim().to_string();
            if response == gtk4::ResponseType::Accept && !name.is_empty() {
                with_origin_state_mut(origin.clone(), move |st| {
                    st.surround_action(&format!("\\begin{{{name}}}\n"), &format!("\n\\end{{{name}}}"))
                });
            }
            d.close();
        });
        dialog.present();
        entry.grab_focus();
        entry.select_region(0, -1);
    }

    /// Inserts `text` at the caret (replacing any selection) as one undo step.
    pub fn insert_at_caret_action(&mut self, text: &str) {
        if self.editor_stack_child() != "editor" {
            return;
        }
        let Some(editor) = self.editor.clone() else { return };
        if !editor.view().is_editable() || editor.has_marked_text() {
            return;
        }
        let buffer = editor.buffer().clone();
        buffer.begin_user_action();
        if let Some((mut start, mut end)) = buffer.selection_bounds() {
            buffer.delete(&mut start, &mut end);
        }
        let mut at = buffer.iter_at_mark(&buffer.get_insert());
        buffer.insert(&mut at, &with_line_break(text, document_line_break(buffer.upcast_ref())));
        buffer.end_user_action();
        editor.view().scroll_mark_onscreen(&buffer.get_insert());
        self.refresh_after_document_change();
        editor.view().grab_focus();
    }

    /// Insert → Table… — `insertTable()`.
    #[allow(deprecated)]
    pub fn insert_table_dialog(&mut self) {
        if self.editor_stack_child() != "editor" {
            return;
        }
        let Some(editor) = self.editor.as_ref() else { return };
        if !editor.view().is_editable() || editor.has_marked_text() {
            return;
        }
        let booktabs_loaded = editor_feature::snippets::loads_booktabs(&editor.text());
        let lang = self.language;
        let window = UI.with(|ui| ui.window.borrow().clone());
        let dialog = gtk4::MessageDialog::new(
            window.as_ref().map(|w| w.upcast_ref::<gtk4::Window>()),
            gtk4::DialogFlags::MODAL,
            gtk4::MessageType::Other,
            gtk4::ButtonsType::None,
            &tr(lang, "command.insert_table"),
        );
        let grid = gtk4::Grid::builder()
            .row_spacing(8)
            .column_spacing(12)
            .margin_top(6)
            .build();
        let rows = gtk4::SpinButton::with_range(1.0, 100.0, 1.0);
        rows.set_value(3.0);
        let cols = gtk4::SpinButton::with_range(1.0, 26.0, 1.0);
        cols.set_value(3.0);
        let align_labels = [
            tr(lang, "insert.align_left"),
            tr(lang, "insert.align_center"),
            tr(lang, "insert.align_right"),
        ];
        let align_refs: Vec<&str> = align_labels.iter().map(String::as_str).collect();
        let align = gtk4::DropDown::from_strings(&align_refs);
        align.set_selected(1);
        let booktabs = gtk4::CheckButton::with_label(&tr(lang, "insert.booktabs"));
        booktabs.set_active(true);
        let hint = gtk4::Label::new(Some(&tr(lang, "insert.booktabs_hint")));
        hint.set_halign(gtk4::Align::Start);
        hint.add_css_class("caption");
        hint.add_css_class("dim-label");
        hint.set_visible(!booktabs_loaded);
        {
            let hint = hint.clone();
            booktabs.connect_toggled(move |b| hint.set_visible(b.is_active() && !booktabs_loaded));
        }
        let caption = gtk4::Entry::new();
        let label = gtk4::Entry::new();
        label.set_activates_default(true);
        let add_row = |row: i32, key: &str, widget: &gtk4::Widget| {
            let lbl = gtk4::Label::new(Some(&tr(lang, key)));
            lbl.set_halign(gtk4::Align::End);
            grid.attach(&lbl, 0, row, 1, 1);
            grid.attach(widget, 1, row, 1, 1);
        };
        add_row(0, "insert.rows", rows.upcast_ref());
        add_row(1, "insert.columns", cols.upcast_ref());
        add_row(2, "insert.alignment", align.upcast_ref());
        grid.attach(&booktabs, 1, 3, 1, 1);
        grid.attach(&hint, 1, 4, 1, 1);
        add_row(5, "insert.caption", caption.upcast_ref());
        add_row(6, "insert.label", label.upcast_ref());
        dialog.message_area().downcast::<gtk4::Box>().unwrap().append(&grid);
        dialog.add_button(&tr(lang, "workspace.prompt_cancel"), gtk4::ResponseType::Cancel);
        dialog
            .add_button(&tr(lang, "insert.insert"), gtk4::ResponseType::Accept)
            .add_css_class("suggested-action");
        dialog.set_default_response(gtk4::ResponseType::Accept);
        let origin = self.callback_origin();
        dialog.connect_response(move |d, response| {
            if response == gtk4::ResponseType::Accept {
                let alignment = match align.selected() {
                    0 => 'l',
                    2 => 'r',
                    _ => 'c',
                };
                let snippet = editor_feature::snippets::table_snippet(
                    rows.value() as usize,
                    cols.value() as usize,
                    alignment,
                    booktabs.is_active(),
                    caption.text().trim(),
                    label.text().trim(),
                );
                with_origin_state_mut(origin.clone(), move |st| st.insert_at_caret_action(&snippet));
            }
            d.close();
        });
        dialog.present();
    }

    /// Insert → Figure… — `insertFigure()`.
    #[allow(deprecated)]
    pub fn insert_figure_dialog(&mut self) {
        if self.editor_stack_child() != "editor" {
            return;
        }
        let Some(editor) = self.editor.as_ref() else { return };
        if !editor.view().is_editable() || editor.has_marked_text() {
            return;
        }
        let (Some(root), Some(document)) = (self.model.project_url.clone(), self.model.active_document_url.clone()) else {
            return;
        };
        let base_doc = self.model.figure_reference_base(&document);
        let doc_dir = base_doc.parent().unwrap_or(&root).to_path_buf();
        let lang = self.language;
        let window = UI.with(|ui| ui.window.borrow().clone());
        let dialog = gtk4::MessageDialog::new(
            window.as_ref().map(|w| w.upcast_ref::<gtk4::Window>()),
            gtk4::DialogFlags::MODAL,
            gtk4::MessageType::Other,
            gtk4::ButtonsType::None,
            &tr(lang, "command.insert_figure"),
        );
        let grid = gtk4::Grid::builder()
            .row_spacing(8)
            .column_spacing(12)
            .margin_top(6)
            .build();
        let path_box = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
        let path_entry = gtk4::Entry::new();
        path_entry.set_hexpand(true);
        let choose_btn = gtk4::Button::with_label(&tr(lang, "insert.choose"));
        path_box.append(&path_entry);
        path_box.append(&choose_btn);
        {
            let path_entry = path_entry.clone();
            let dialog_weak = dialog.downgrade();
            let root = root.clone();
            let doc_dir = doc_dir.clone();
            choose_btn.connect_clicked(move |_| {
                let path_entry = path_entry.clone();
                let root = root.clone();
                let doc_dir = doc_dir.clone();
                let parent = dialog_weak.upgrade().map(|d| d.upcast::<gtk4::Window>());
                let root_cb = root.clone();
                compat::pick_image_file(parent.as_ref(), &tr(lang, "insert.image"), &root, move |chosen| {
                    if WorkspaceModel::relative_path(&chosen, &root_cb).is_ok() {
                        if let Some(rel) = crate::workspace_ops::relative_path_between(&doc_dir, &chosen) {
                            path_entry.set_text(&rel);
                        }
                    }
                });
            });
        }
        let width = gtk4::SpinButton::with_range(0.1, 1.0, 0.05);
        width.set_digits(2);
        width.set_value(0.8);
        let caption = gtk4::Entry::new();
        let label = gtk4::Entry::new();
        let placement = gtk4::Entry::new();
        placement.set_text("htbp");
        placement.set_activates_default(true);
        let add_row = |row: i32, key: &str, widget: &gtk4::Widget| {
            let lbl = gtk4::Label::new(Some(&tr(lang, key)));
            lbl.set_halign(gtk4::Align::End);
            grid.attach(&lbl, 0, row, 1, 1);
            grid.attach(widget, 1, row, 1, 1);
        };
        add_row(0, "insert.image", path_box.upcast_ref());
        add_row(1, "insert.width", width.upcast_ref());
        add_row(2, "insert.caption", caption.upcast_ref());
        add_row(3, "insert.label", label.upcast_ref());
        add_row(4, "insert.placement", placement.upcast_ref());
        dialog.message_area().downcast::<gtk4::Box>().unwrap().append(&grid);
        dialog.add_button(&tr(lang, "workspace.prompt_cancel"), gtk4::ResponseType::Cancel);
        dialog
            .add_button(&tr(lang, "insert.insert"), gtk4::ResponseType::Accept)
            .add_css_class("suggested-action");
        dialog.set_default_response(gtk4::ResponseType::Accept);
        let origin = self.callback_origin();
        dialog.connect_response(move |d, response| {
            if response == gtk4::ResponseType::Accept {
                let path = path_entry.text().trim().to_string();
                if !path.is_empty() {
                    let snippet = editor_feature::snippets::figure_snippet(
                        &path,
                        width.value(),
                        caption.text().trim(),
                        label.text().trim(),
                        placement.text().trim(),
                    );
                    with_origin_state_mut(origin.clone(), move |st| st.insert_at_caret_action(&snippet));
                }
            }
            d.close();
        });
        dialog.present();
    }

    /// Build → Check with ChkTeX — `lintActiveDocument()`.
    pub fn lint_action(&mut self) {
        if let (Some(editor), Some(tx)) = (&self.editor, self.tx.clone()) {
            self.model.lint_active_document(editor.text(), tx);
        }
    }

    /// Edit → Format Document — `formatActiveDocument()`.
    pub fn format_document_action(&mut self) {
        // R10L-04: not while a Git diff covers the editor.
        if let (Some(editor), Some(tx)) = (self.editable_editor(), self.tx.clone()) {
            self.model.format_active_document(editor.text(), tx);
        }
    }

    /// Applies a Format Document result as one undoable edit, the caret kept
    /// on its line — only while `url`'s buffer still holds `source`.
    fn apply_formatted(&mut self, url: &Path, source: &str, formatted: &str) {
        let Some(editor) = self.editable_editor() else { return };
        if self.model.active_document_url.as_deref() != Some(url)
            || formatted == source
            || editor.text() != source
        {
            return;
        }
        let buffer = editor.buffer().clone();
        let caret = buffer.iter_at_mark(&buffer.get_insert());
        let offset = build_core::writing_tools::caret_offset(caret.line() as usize, caret.line_offset() as usize, formatted);
        buffer.begin_user_action();
        let (mut start, mut end) = buffer.bounds();
        buffer.delete(&mut start, &mut end);
        buffer.insert(&mut buffer.start_iter(), formatted);
        buffer.end_user_action();
        buffer.place_cursor(&buffer.iter_at_offset(offset as i32));
        editor.view().scroll_mark_onscreen(&buffer.get_insert());
        self.refresh_after_document_change();
    }

    /// Edit → Check Grammar — `checkGrammar()`.
    pub fn check_grammar_action(&mut self) {
        if !self.store.language_tool_enabled() {
            self.toast(&tr(self.language, "tools.grammar_disabled"));
            return;
        }
        if let (Some(editor), Some(tx)) = (&self.editor, self.tx.clone()) {
            let server_url = self.store.language_tool_url();
            let spell_lang = self.store.spell_check_language();
            self.model.check_grammar_active_document(editor.text(), server_url, spell_lang, tx);
        }
    }

    /// File → Export Submission Bundle… — `exportSubmissionBundle()`.
    pub fn export_submission_bundle_action(&mut self) {
        if self.model.project_url.is_none()
            || self.model.pinned_build_target.is_none() && self.model.automatic_build_target.is_none()
            || self.tx.is_none()
        {
            return;
        }
        self.publish_session_snapshot();
        if !self.local_unsaved(None).is_empty() {
            self.present_export_unsaved_dialog();
            return;
        }
        self.begin_submission_bundle_export();
    }

    #[allow(deprecated)]
    fn present_export_unsaved_dialog(&self) {
        let lang = self.language;
        let window = UI.with(|ui| ui.window.borrow().clone());
        let dialog = gtk4::MessageDialog::new(
            window.as_ref().map(|w| w.upcast_ref::<gtk4::Window>()),
            gtk4::DialogFlags::MODAL,
            gtk4::MessageType::Question,
            gtk4::ButtonsType::None,
            &tr(lang, "submission.unsaved_title"),
        );
        dialog.set_secondary_text(Some(&tr(lang, "submission.unsaved_detail")));
        dialog.add_button(&tr(lang, "workspace.prompt_cancel"), gtk4::ResponseType::Cancel);
        dialog
            .add_button(&tr(lang, "submission.save_and_export"), gtk4::ResponseType::Accept)
            .add_css_class("suggested-action");
        dialog.set_default_response(gtk4::ResponseType::Accept);
        dialog.connect_response(move |d, response| {
            d.close();
            if response == gtk4::ResponseType::Accept {
                with_app_state_mut(|st| st.save_and_begin_submission_export());
            }
        });
        dialog.present();
    }

    fn save_and_begin_submission_export(&mut self) {
        self.publish_session_snapshot();
        if let Some(error) = self.model.persist_dirty_sessions() {
            self.toast(&error);
            self.refresh_after_document_change();
            return;
        }
        self.refresh_after_document_change();
        self.refresh_git();
        self.begin_submission_bundle_export();
    }

    fn begin_submission_bundle_export(&mut self) {
        let (Some(root), Some(main), Some(tx)) = (
            self.model.project_url.clone(),
            self.model.pinned_build_target.clone().or_else(|| self.model.automatic_build_target.clone()),
            self.tx.clone(),
        ) else {
            return;
        };
        let suggested = format!(
            "{}.zip",
            main.file_stem().and_then(|s| s.to_str()).unwrap_or("submission")
        );
        let window = UI.with(|ui| ui.window.borrow().clone());
        let title = tr(self.language, "command.export_submission_bundle");
        compat::save_file(window.as_ref().map(|w| w.upcast_ref()), &title, Some(&suggested), move |destination| {
            let root = root.clone();
            let main = main.clone();
            let tx = tx.clone();
            std::thread::spawn(move || {
                let result = crate::submission::export(&root, &main, &destination);
                let _ = tx.send(WorkspaceMessage::SubmissionExportFinished { destination, result });
            });
        });
    }

    /// Edit → Send Selection to AI — `sendSelectionToAssistant()`: reveal the
    /// assistant and insert the fenced selection into the composer.
    pub fn send_selection_action(&mut self) {
        let Some(payload) = self.model.selection_for_assistant() else { return };
        self.model.reveal_assistant();
        self.refresh_console_visibility();
        self.refresh_assistant();
        if let Some(agent) = &mut self.agent {
            agent.insert_into_composer(&payload);
        }
        self.apply_pending_composer();
    }

    /// File → Close / Ctrl+W — the active tab; with no tab open, the project.
    pub fn close_tab_action(&mut self) {
        match self.model.active_document_url.clone() {
            Some(url) => self.close_document(url),
            None => self.close_action(),
        }
    }

    /// Ctrl+Tab / Ctrl+Shift+Tab — the next or previous tab, wrapping around.
    pub fn activate_adjacent_document(&mut self, offset: isize) {
        // Skip tabs whose file left the project; activating them does nothing.
        let active = self.model.active_document_url.as_ref();
        let tabs: Vec<PathBuf> = self
            .model
            .open_documents
            .iter()
            .filter(|url| Some(*url) == active || self.model.project_files.contains(url))
            .cloned()
            .collect();
        if let Some(url) = adjacent_document(&tabs, active, offset) {
            self.activate_document(url);
        }
    }

    /// Ctrl+Shift+T — the most recently closed tab that still exists.
    pub fn reopen_closed_document(&mut self) {
        while let Some(url) = self.closed_documents.pop() {
            if self.model.project_files.contains(&url) && !self.model.open_documents.contains(&url) {
                self.activate_document(url);
                return;
            }
        }
    }

    /// File → Close Project / Ctrl+Shift+W — drop the project (sessions,
    /// watchers, lease) and return to the status page.
    pub fn close_action(&mut self) {
        if self.model.remote.is_some() {
            self.stop_and_join_disk_rewrites();
            if !self.model.has_pending_remote_uploads() {
                self.close_after_save();
                return;
            }
            self.begin_remote_save(RemoteSaveAction::CloseProject);
            return;
        }
        self.confirm_local_close(LocalCloseTarget::Project);
    }

    fn clear_git_commit_view(&self) {
        *self.git_commit_started_message.borrow_mut() = None;
        *self.git_suggest_started_message.borrow_mut() = None;
        UI.with(|ui| {
            if let Some(view) = ui.git_commit_view.borrow().as_ref() {
                let buf = view.buffer();
                if buf.char_count() > 0 {
                    buf.set_text("");
                }
            }
        });
    }

    fn close_after_save(&mut self) {
        crate::panes::attach_preview();
        self.watchers.clear();
        cancel_autosaves(|_| true);
        self.autosave_suspended = false;
        self.closed_documents.clear();
        self.editor = None;
        self.active_session = None;
        self.search = None;
        UI.with(|ui| { if let Some(label) = ui.search_count.borrow().as_ref() { label.set_text("0 / 0"); } });
        self.detach_vim_mode();
        self.fold = None;
        self.multi_cursor = None;
        self.editor_split = None;
        self.editor_path = None;
        self.kept_editors.clear();
        self.pending_split_focus = None;
        self.forget_remote_saves();
        self.sync_split_pane();
        // `agent?.shutdown(); agent = nil` — terminate the agent process with
        // the project; a reopen builds a fresh coordinator and subprocess.
        self.shutdown_agent();
        self.workspace_epoch = self.workspace_epoch.wrapping_add(1);
        crate::workspace_tree::dismiss_workspace_popover();
        self.workspace_selection.clear();
        self.workspace_visible_order.clear();
        self.workspace_dir_set.clear();
        self.recovery_signature = None;
        self.workspace_tree_cache.borrow_mut().clear();
        self.reset_project_search();
        self.clear_git_commit_view();
        self.model.close();
        self.refresh_phase();
    }

    /// File → Pin Build Target — `togglePinnedBuildTarget()`.
    pub fn pin_target_action(&mut self) {
        self.model.toggle_pinned_build_target();
        self.restart_embedded_preview();
        self.arm_embedded_timer();
        self.refresh_sidebar();
        self.refresh_pdf_ui();
    }

    /// View toggles — the paned visibility bindings the macOS commands flip.
    pub fn toggle_sidebar_action(&mut self) {
        self.model.sidebar_visible = !self.model.sidebar_visible;
        self.refresh_console_visibility();
    }
    pub fn toggle_inspector_action(&mut self) {
        // `.disabled(gitDiff != nil)` — the inspector stays while a diff
        // covers the editor area.
        if self.model.git_diff.is_some() {
            return;
        }
        // While detached the toggle brings the preview back, as on the Mac.
        if UI.with(|ui| ui.pdf_window.borrow().is_some()) {
            crate::panes::attach_preview();
            return;
        }
        self.model.inspector_visible = !self.model.inspector_visible;
        self.refresh_console_visibility();
    }
    pub fn toggle_bottom_panel_action(&mut self) {
        self.model.bottom_panel_visible = !self.model.bottom_panel_visible;
        self.refresh_console_visibility();
    }
    /// `toggleAssistant()` — reveal/hide the assistant console section.
    pub fn toggle_assistant_action(&mut self) {
        self.model.toggle_assistant();
        self.refresh_console_visibility();
        self.refresh_assistant();
    }

    /// `on_terminal_feed` — ANSI status text into the terminal pane.
    pub fn terminal_feed(&self, text: &str) {
        UI.with(|ui| {
            if let Some(term) = ui.terminal.borrow().as_ref() {
                term.feed(text);
            }
        });
    }

    /// `on_terminal_send` — a full command line to the embedded shell's
    /// stdin (external-terminal fallback if no shell is running).
    pub fn terminal_send(&self, command: &str) {
        UI.with(|ui| {
            if let Some(term) = ui.terminal.borrow().as_ref() {
                term.send(command, self.model.project_url.as_deref());
            }
        });
    }

    // ── SyncTeX / PDF actions ─────────────────────────────────────────────

    pub fn sync_forward_action(&mut self) {
        if let Some(editor) = &self.editor {
            let range = editor.selected_range();
            let (line, col) = utf16_to_line_col(&editor.text(), range.location.max(0) as usize);
            self.model.sync_forward_at(line + 1, col);
        } else {
            self.model.sync_forward();
        }
    }

    pub fn sync_forward_at(&mut self, line: usize, column: usize) {
        self.model.sync_forward_at(line, column);
    }

    /// Previous/Next move by a row: one page, or two side by side.
    pub fn pdf_prev_page(&mut self) {
        let row = self.pdf_page - self.pdf_page % self.pdf_columns();
        if row > 0 {
            self.scroll_pdf_to_page(row.saturating_sub(self.pdf_columns()));
        }
    }

    pub fn pdf_next_page(&mut self) {
        let next = self.pdf_page - self.pdf_page % self.pdf_columns() + self.pdf_columns();
        if self.pdf.as_ref().is_some_and(|doc| next < doc.page_count()) {
            self.scroll_pdf_to_page(next);
        }
    }

    /// How long the wheel is ignored at a page's edge after a flip, so one
    /// touchpad swipe or wheel spin over pages that fit the pane turns one page.
    pub(crate) const PDF_WHEEL_FLIP_PAUSE: Duration = Duration::from_millis(300);

    /// Single-page layout: a wheel scroll past the page's end shows the next
    /// page, and one before its start the previous page's end, like PDFView
    /// `.singlePage`. `dy` is in wheel notches; a flip takes a whole one.
    /// Returns whether the scroll was used.
    pub fn pdf_wheel_flip(&mut self, dy: f64) -> bool {
        if !self.pdf_single_page() || dy == 0.0 { return false; }
        let Some((value, max)) = UI.with(|ui| {
            ui.pdf_scroll.borrow().as_ref().map(|s| {
                let v = s.vadjustment();
                (v.value(), (v.upper() - v.page_size()).max(0.0))
            })
        }) else { return false };
        let at_edge = if dy > 0.0 { value >= max - 0.5 } else { value <= 0.5 };
        if !at_edge || self.pdf_wheel_overscroll * dy < 0.0 {
            self.pdf_wheel_overscroll = 0.0;
        }
        if !at_edge { return false; }
        // Also covers the frames in which the new page's scroll offset is not applied yet.
        if self.pdf_wheel_flipped_at.is_some_and(|at| at.elapsed() < Self::PDF_WHEEL_FLIP_PAUSE) { return true; }
        self.pdf_wheel_overscroll += dy;
        if self.pdf_wheel_overscroll.abs() < 1.0 { return true; }
        self.pdf_wheel_flipped_at = Some(std::time::Instant::now());
        if dy > 0.0 {
            self.pdf_next_page();
        } else if self.pdf_page > 0 {
            let page = self.pdf_page - 1;
            // The page's own height as the offset: the scroll clamps to its end.
            let top = self.pdf.as_ref().and_then(|doc| doc.page_size(page)).map_or(0.0, |(_, h)| h);
            self.scroll_pdf_to_position(crate::pdf::PdfPosition { page, top });
        }
        true
    }

    pub fn pdf_zoom(&mut self, factor: f64) {
        if self.pdf_auto_fit.is_some() {
            // Zoom from the fitted scale the user is looking at.
            self.pdf_scale = self.pdf_fit_scale();
        }
        self.pdf_auto_fit = None;
        // The fit range, so Zoom Out from a small fitted scale never zooms in.
        self.pdf_scale = (self.pdf_scale * factor).clamp(0.2, 6.0);
        self.render_pdf_page();
    }

    /// Fit Width or Fit Page: fit the pane again after a zoom, and keep
    /// fitting as it resizes.
    pub fn pdf_zoom_to_fit(&mut self, fit: crate::pdf::PdfFit) {
        self.pdf_auto_fit = Some(fit);
        self.render_pdf_page();
    }

    /// The page entry: 1-based, clamped to the document.
    pub fn pdf_go_to_page_number(&mut self, number: usize) {
        let Some(count) = self.pdf.as_ref().map(|d| d.page_count()) else { return };
        if count == 0 { return; }
        self.scroll_pdf_to_page(number.clamp(1, count) - 1);
    }

    /// Dark PDF: pages re-render inverted (a view-only filter; Download and
    /// Open External still hand over the original bytes).
    pub fn set_pdf_invert(&mut self, on: bool) {
        if self.store.pdf_invert() == on { return; }
        self.store.set_pdf_invert(on);
        self.invalidate_pdf_page_rasters();
        self.render_pdf_page();
        self.render_visible_pdf_thumbnails();
    }

    pub fn set_pdf_page_layout(&mut self, layout: settings_feature::PDFPageLayout) {
        if self.store.settings.pdf.page_layout == layout { return; }
        let mut next = self.store.settings.clone();
        next.pdf.page_layout = layout;
        self.store.update_settings(next);
        let page = self.pdf_page;
        self.render_pdf_page();
        self.scroll_pdf_to_page(page);
    }

    fn pdf_columns(&self) -> usize {
        match self.store.settings.pdf.page_layout {
            settings_feature::PDFPageLayout::TwoUp => 2,
            _ => 1,
        }
    }

    fn pdf_single_page(&self) -> bool {
        self.store.settings.pdf.page_layout == settings_feature::PDFPageLayout::SinglePage
    }

    /// The page the viewport shows: in single-page layout, scrolling stays on
    /// the current page.
    fn pdf_page_at(&self, spans: &[crate::pdf::PdfPageSpan], y: f64, viewport: f64) -> usize {
        if self.pdf_single_page() {
            return self.pdf_page.min(spans.len().saturating_sub(1));
        }
        let first = crate::pdf::pdf_page_at_viewport(spans, y, viewport);
        // In two-up rows a jump to the right-hand page keeps it current.
        let same_row = spans.get(self.pdf_page).zip(spans.get(first)).is_some_and(|(a, b)| a.y == b.y);
        if same_row { self.pdf_page } else { first }
    }

    /// Scale that fits the widest page inside the preview scroller, and for
    /// Fit Page the tallest one too. One scale for the whole column, like
    /// PDFView `autoScales`, so scrolling does not re-fit on every page.
    fn pdf_fit_scale(&self) -> f64 {
        let Some(doc) = &self.pdf else { return self.pdf_scale };
        let (width_pt, height_pt) = (0..doc.page_count())
            .filter_map(|i| doc.page_size(i))
            .fold((0.0_f64, 0.0_f64), |(w, h), (pw, ph)| (w.max(pw), h.max(ph)));
        let (viewport, viewport_height) = UI.with(|ui| {
            ui.pdf_scroll.borrow().as_ref().map(|s| (s.width(), s.height())).unwrap_or((0, 0))
        });
        if width_pt <= 0.0 || viewport <= 0 {
            return self.pdf_scale;
        }
        let columns = self.pdf_columns().min(doc.page_count()).max(1) as f64;
        let room = viewport as f64 - 16.0 - crate::pdf::PDF_PAGE_GAP * (columns - 1.0);
        let mut fit = room / (width_pt * columns);
        if self.pdf_auto_fit == Some(crate::pdf::PdfFit::Page) && height_pt > 0.0 && viewport_height > 0 {
            fit = fit.min((viewport_height as f64 - 16.0) / height_pt);
        }
        fit.clamp(0.2, 6.0)
    }

    /// Called when the preview scroller changes size — refits while
    /// `pdf_auto_fit` is on, like PDFView `autoScales`.
    pub fn pdf_viewport_resized(&mut self) {
        if self.pdf_auto_fit.is_none() || self.pdf.is_none() {
            return;
        }
        let fit = self.pdf_fit_scale();
        // Against the scale on screen: `pdf_scale` is not updated by a fit.
        if (fit - f64::from_bits(self.pdf_layout_scale_bits.get())).abs() > 0.01 {
            self.pdf_scale = fit;
            self.render_pdf_page();
        }
        self.apply_pdf_scroll_anchor();
    }

    /// Click on the PDF → inverse SyncTeX (widget px → PDF points).
    pub fn pdf_click(&mut self, page: usize, picture: &gtk4::Picture, x: f64, y: f64) {
        if !self.pdf_page_is_shown(page) { return; }
        let Some(doc) = &self.pdf else { return };
        let Some((w_pt, h_pt)) = doc.page_size(page) else { return };
        let Some((scale, ox, oy)) = self.pdf_transform_for(page, picture.width(), picture.height()) else { return };
        let px = (x - ox) / scale;
        let py = (y - oy) / scale;
        if px < 0.0 || py < 0.0 || px > w_pt || py > h_pt {
            return;
        }
        // `synctex edit` wants top-left origin points — widget coords are
        // already top-left, so pass them through unflipped.
        if let Ok(point) = synctex_core::PDFPoint::new(px, py) {
            self.model.sync_inverse(page as i64 + 1, point);
        }
    }

    /// Picture's Contain transform, shared by SyncTeX and text selection.
    pub fn pdf_transform(&self, width: i32, height: i32) -> Option<(f64, f64, f64)> {
        self.pdf_transform_for(self.pdf_page, width, height)
    }

    pub(crate) fn pdf_transform_for(&self, page: usize, width: i32, height: i32) -> Option<(f64, f64, f64)> {
        let (w, h) = self.pdf.as_ref()?.page_size(page)?;
        if width <= 0 || height <= 0 || w <= 0.0 || h <= 0.0 { return None; }
        let scale = (width as f64 / w).min(height as f64 / h);
        Some((scale, (width as f64 - w * scale) / 2.0, (height as f64 - h * scale) / 2.0))
    }

    pub fn clear_pdf_selection(&mut self) {
        self.pdf_selection_id += 1;
        self.pdf_selection_start = None;
        self.pdf_selection = crate::pdf::SelectedText::default();
        UI.with(|ui| {
            for area in ui.pdf_page_selections.borrow().iter() {
                area.queue_draw();
            }
        });
    }

    pub fn pdf_selection_begin(&mut self, page: usize, picture: &gtk4::Picture, x: f64, y: f64) -> bool {
        self.clear_pdf_selection();
        if !self.pdf_page_is_shown(page) { return false; }
        let Some((scale, ox, oy)) = self.pdf_transform_for(page, picture.width(), picture.height()) else { return false };
        let (x, y) = ((x - ox) / scale, (y - oy) / scale);
        let Some((w, h)) = self.pdf.as_ref().and_then(|pdf| pdf.page_size(page)) else { return false };
        if x < 0.0 || y < 0.0 || x > w || y > h { return false; }
        self.pdf_selection_page = page;
        self.pdf_selection_start = Some((x, y));
        true
    }

    pub fn pdf_selection_update(&mut self, page: usize, picture: &gtk4::Picture, x: f64, y: f64) {
        let Some((x1, y1)) = self.pdf_selection_start else { return };
        if self.pdf_selection_page != page { return; }
        let Some((scale, ox, oy)) = self.pdf_transform_for(page, picture.width(), picture.height()) else { return };
        let Some((w, h)) = self.pdf.as_ref().and_then(|pdf| pdf.page_size(page)) else { return };
        let key = self.pdf_page_keys.borrow().get(page).copied().unwrap_or(0);
        self.pdf_selection_id += 1;
        self.pdf_renderer.select(self.pdf_hash, key, self.pdf_selection_id, page,
            crate::pdf::SelectionRect { x1, y1, x2: ((x - ox) / scale).clamp(0.0, w), y2: ((y - oy) / scale).clamp(0.0, h) });
    }

    /// Primary-button drag on a page. A mostly vertical drag pans the
    /// continuous column (the page follows the pointer). Any sideways
    /// movement stays text selection, matching PDFView's drag.
    pub fn pdf_pointer_drag_begin(&mut self, page: usize, picture: &gtk4::Picture, x: f64, y: f64) -> bool {
        if self.pdf.is_none() { return false; }
        self.pdf_pointer_drag = PdfPointerDrag::Undecided;
        self.pdf_drag_scroll_origin = self.pdf_scroll_offsets();
        let _ = self.pdf_selection_begin(page, picture, x, y);
        true
    }

    pub fn pdf_pointer_drag_update(&mut self, page: usize, picture: &gtk4::Picture, x: f64, y: f64, dx: f64, dy: f64) {
        if self.pdf_pointer_drag == PdfPointerDrag::Idle { return; }
        if self.pdf_pointer_drag == PdfPointerDrag::Undecided {
            match crate::pdf::pdf_drag_is_page_pan(dx, dy, self.pdf_can_drag_scroll()) {
                None => return,
                Some(true) => {
                    self.pdf_pointer_drag = PdfPointerDrag::Pan;
                    self.clear_pdf_selection();
                    self.set_pdf_drag_cursor(true);
                }
                Some(false) => self.pdf_pointer_drag = PdfPointerDrag::Select,
            }
        }
        match self.pdf_pointer_drag {
            PdfPointerDrag::Pan => {
                self.apply_pdf_drag_pan(dx, dy);
                self.on_pdf_scrolled();
            }
            PdfPointerDrag::Select => self.pdf_selection_update(page, picture, x, y),
            PdfPointerDrag::Undecided | PdfPointerDrag::Idle => {}
        }
    }

    pub fn pdf_pointer_drag_end(&mut self, page: usize, picture: &gtk4::Picture, x: f64, y: f64, _dx: f64, _dy: f64) {
        // A press that never left the slop is a click: on a link it follows the link.
        if self.pdf_pointer_drag == PdfPointerDrag::Undecided {
            if let Some(link) = self.pdf_link_at(page, picture, x, y) {
                self.pdf_pointer_drag = PdfPointerDrag::Idle;
                self.pdf_selection_start = None;
                self.clear_pdf_selection();
                self.pdf_follow_link(link);
                return;
            }
        }
        if self.pdf_pointer_drag != PdfPointerDrag::Pan {
            self.pdf_pointer_drag = PdfPointerDrag::Select;
            self.pdf_selection_update(page, picture, x, y);
        }
        self.pdf_pointer_drag = PdfPointerDrag::Idle;
        self.pdf_selection_start = None;
        self.set_pdf_drag_cursor(false);
    }

    fn set_pdf_scroll_anchor(&self, y: Option<f64>) {
        self.pdf_scroll_anchor.set(y);
        self.pdf_scroll_anchor_retries.set(0);
    }

    /// Scroll offset the column should adopt once its allocation matches the
    /// page size requests. Until then the adjustment upper is still the viewport.
    pub fn apply_pdf_scroll_anchor(&mut self) {
        let Some(y) = self.pdf_scroll_anchor.get() else { return };
        let applied = UI.with(|ui| {
            let Some(scroll) = ui.pdf_scroll.borrow().clone() else { return true };
            let Some(pages) = ui.pdf_pages.borrow().clone() else { return true };
            let single = self.pdf_single_page().then_some(self.pdf_page);
            let requested = self.pdf_spans()
                .map(|spans| match single {
                    Some(page) => spans.get(page).map_or(0.0, |s| s.height),
                    None => spans.iter().map(|s| s.y + s.height).fold(0.0, f64::max),
                }.round() as i32)
                .unwrap_or(0);
            if requested > 0 && pages.height() + 4 < requested {
                let retries = self.pdf_scroll_anchor_retries.get();
                if retries < 16 {
                    self.pdf_scroll_anchor_retries.set(retries + 1);
                    scroll.queue_draw();
                    return false;
                }
            }
            let adj = scroll.vadjustment();
            let max = (adj.upper() - adj.page_size()).max(adj.lower());
            adj.set_value(y.clamp(adj.lower(), max));
            true
        });
        if applied {
            self.pdf_scroll_anchor.set(None);
            self.pdf_scroll_anchor_retries.set(0);
            self.on_pdf_scrolled();
        }
    }

    /// User scroll (wheel, scrollbar, or drag) — the page indicator follows
    /// the top edge and nearby pages render.
    pub fn on_pdf_scrolled(&mut self) {
        let Some(spans) = self.pdf_spans() else { return };
        let (value, viewport) = self.pdf_viewport_origin();
        let page = self.pdf_page_at(&spans, value, viewport);
        if page != self.pdf_page {
            self.pdf_page = page;
            self.bind_pdf_page_handles(page);
        }
        self.update_pdf_nav_chrome();
        self.render_visible_pdf_pages(&spans);
    }

    /// Lay out the continuous column and rasterize whatever the viewport shows.
    /// `refresh_pdf_ui` calls this on every keystroke, so an unchanged
    /// document does not rebuild widgets or re-request rasters.
    fn render_pdf_page(&mut self) {
        let Some(page_count) = self.pdf.as_ref().map(|d| d.page_count()) else { return };
        if page_count == 0 { return; }
        if self.pdf_page >= page_count {
            self.pdf_page = page_count - 1;
        }
        let scale = if self.pdf_auto_fit.is_some() { self.pdf_fit_scale() } else { self.pdf_scale };
        let Some(spans) = self.pdf_spans_at(scale) else { return };
        let rebuilt = self.ensure_pdf_page_widgets(page_count);
        let hash_changed = self.pdf_layout_hash.get() != self.pdf_hash;
        let scale_changed = self.pdf_layout_scale_bits.get() != scale.to_bits();
        let count_changed = self.pdf_layout_pages.get() != page_count;
        let sizes_changed = if rebuilt || hash_changed || scale_changed || count_changed {
            self.apply_pdf_page_sizes(&spans)
        } else {
            false
        };
        if hash_changed || sizes_changed || scale_changed || rebuilt {
            if scale_changed && self.pdf_layout_scale_bits.get() != 0 && self.pdf_layout_pages.get() == page_count {
                if let Some(old) = self.pdf_spans_at(f64::from_bits(self.pdf_layout_scale_bits.get())) {
                    self.retarget_pdf_scroll(&old, &spans);
                }
            } else if count_changed && self.pdf_layout_pages.get() != 0 {
                self.set_pdf_scroll_anchor(Some(spans[self.pdf_page].y));
            }
            self.invalidate_pdf_page_rasters();
            if scale_changed {
                self.clear_pdf_selection();
            }
        }
        self.pdf_layout_hash.set(self.pdf_hash);
        self.pdf_layout_scale_bits.set(scale.to_bits());
        self.pdf_layout_pages.set(page_count);
        if self.pdf_single_page() {
            let current = self.pdf_page;
            UI.with(|ui| {
                for (page, overlay) in ui.pdf_page_overlays.borrow().iter().enumerate() {
                    overlay.set_visible(page == current);
                }
            });
        }
        self.bind_pdf_page_handles(self.pdf_page);
        self.update_pdf_nav_chrome();
        self.render_visible_pdf_pages(&spans);
    }

    pub(crate) fn scroll_pdf_to_page(&mut self, page: usize) {
        self.scroll_pdf_to_position(crate::pdf::PdfPosition { page, top: 0.0 });
    }

    /// Puts `position` at the top of the viewport. The page is clamped: a
    /// rebuilt document may be shorter than the one a history entry saw.
    fn scroll_pdf_to_position(&mut self, position: crate::pdf::PdfPosition) {
        let Some(count) = self.pdf.as_ref().map(|d| d.page_count()) else { return };
        if count == 0 { return; }
        let page = position.page.min(count - 1);
        self.pdf_page = page;
        self.pdf_wheel_overscroll = 0.0;
        self.render_pdf_page();
        let scale = f64::from_bits(self.pdf_layout_scale_bits.get());
        if let Some(span) = self.pdf_spans().and_then(|spans| spans.get(page).copied()) {
            self.set_pdf_scroll_anchor(Some(span.y + position.top * scale));
        }
        self.apply_pdf_scroll_anchor();
        self.bind_pdf_page_handles(page);
        self.update_pdf_nav_chrome();
    }

    /// The viewport's top edge as page + offset in PDF points, so a history
    /// entry survives a rebuild or a zoom.
    pub(crate) fn pdf_position(&self) -> Option<crate::pdf::PdfPosition> {
        let spans = self.pdf_spans()?;
        let scale = f64::from_bits(self.pdf_layout_scale_bits.get());
        let (y, viewport) = self.pdf_viewport_origin();
        let page = self.pdf_page_at(&spans, y, viewport);
        let span = spans.get(page)?;
        Some(crate::pdf::PdfPosition { page, top: ((y - span.y) / scale).max(0.0) })
    }

    pub(crate) fn pdf_link_at(&self, page: usize, picture: &gtk4::Picture, x: f64, y: f64) -> Option<crate::pdf::PdfLink> {
        let (scale, ox, oy) = self.pdf_transform_for(page, picture.width(), picture.height())?;
        let (x, y) = ((x - ox) / scale, (y - oy) / scale);
        self.pdf.as_ref()?.links(page).iter().find(|link| link.contains(x, y)).cloned()
    }

    /// A plain click on a link: an internal link jumps and records where the
    /// reader was; a web or mail link opens in the system handler. Other
    /// schemes (`file:`, `javascript:`) are ignored, as a document must not
    /// launch local programs.
    fn pdf_follow_link(&mut self, link: crate::pdf::PdfLink) {
        self.pdf_follow_target(link.target);
    }

    /// Links and outline entries: an internal target jumps and records where
    /// the reader was (Back returns there).
    pub(crate) fn pdf_follow_target(&mut self, target: crate::pdf::PdfLinkTarget) {
        match target {
            crate::pdf::PdfLinkTarget::Page { page, top } => {
                if let Some(current) = self.pdf_position() {
                    self.pdf_history.jump(current);
                }
                self.scroll_pdf_to_position(crate::pdf::PdfPosition { page, top: top.unwrap_or(0.0) });
            }
            crate::pdf::PdfLinkTarget::Uri(uri) => {
                if crate::pdf::pdf_uri_allowed(&uri) {
                    self.open_external_uri(&uri);
                }
            }
        }
    }

    /// Find in PDF: searches the whole document on the render worker; an
    /// empty query clears the hits.
    pub fn pdf_find(&mut self, query: String) {
        self.pdf_find_reveal = true;
        self.start_pdf_find(query);
    }

    /// A rebuild searches the new bytes but leaves the view and the selected
    /// hit alone: the reader may be anywhere, typing.
    fn refresh_pdf_find(&mut self) {
        self.pdf_find_reveal = false;
        let query = self.pdf_find_query.clone();
        self.start_pdf_find(query);
    }

    fn start_pdf_find(&mut self, query: String) {
        self.pdf_find_id += 1;
        if self.pdf_find_reveal {
            self.pdf_matches.clear();
            self.pdf_match = None;
        }
        self.pdf_find_query = query;
        self.pdf_find_pending = !self.pdf_find_query.trim().is_empty() && self.pdf.is_some();
        if self.pdf_find_pending {
            self.pdf_renderer.find(self.pdf_hash, self.pdf_find_id, self.pdf_find_query.clone());
        } else {
            self.pdf_matches.clear();
            self.pdf_match = None;
        }
        if self.pdf_find_reveal {
            self.show_pdf_match();
        }
    }

    /// Next/previous hit, wrapping around the document.
    pub fn pdf_find_step(&mut self, forward: bool) {
        let count = self.pdf_matches.len();
        if count == 0 { return; }
        self.pdf_match = Some(match self.pdf_match {
            Some(i) if forward => (i + 1) % count,
            Some(i) => (i + count - 1) % count,
            None => 0,
        });
        self.show_pdf_match();
    }

    /// Scrolls the selected hit into view, repaints the hits and the count.
    fn show_pdf_match(&mut self) {
        self.update_pdf_find_status();
        let Some(hit) = self.pdf_match.and_then(|i| self.pdf_matches.get(i)).copied() else { return };
        if hit.page != self.pdf_page {
            self.pdf_page = hit.page;
            self.render_pdf_page();
        }
        self.scroll_pdf_highlight_into_view(hit.page, hit.rect.y1, hit.rect.y2 - hit.rect.y1);
    }

    /// The hit count and the hits drawn on the pages.
    fn update_pdf_find_status(&self) {
        let label = match (self.pdf_match, self.pdf_matches.len()) {
            (_, 0) if self.pdf_find_query.trim().is_empty() || self.pdf_find_pending => String::new(),
            (_, 0) => tr(self.language, "preview.find_none"),
            (Some(i), n) => format!("{} / {n}", i + 1),
            (None, n) => n.to_string(),
        };
        UI.with(|ui| {
            if let Some(l) = ui.pdf_find_label.borrow().as_ref() {
                l.set_text(&label);
            }
            for area in ui.pdf_page_selections.borrow().iter() {
                area.queue_draw();
            }
        });
    }

    /// Shows or hides the find bar; hiding clears the hits.
    pub fn set_pdf_find_visible(&mut self, visible: bool) {
        let entry = UI.with(|ui| {
            if let Some(bar) = ui.pdf_find_bar.borrow().as_ref() {
                bar.set_visible(visible);
            }
            if let Some(button) = ui.pdf_find_button.borrow().as_ref() {
                if button.is_active() != visible {
                    button.set_active(visible);
                }
            }
            ui.pdf_find_entry.borrow().clone()
        });
        if let Some(entry) = entry {
            if visible {
                entry.grab_focus();
            } else if !entry.text().is_empty() {
                entry.set_text("");
            }
        }
        if !visible {
            self.pdf_find(String::new());
        }
    }

    /// The outline list and thumbnail placeholders follow the document; the
    /// sidebar rebuilds them only when it is shown and the bytes changed.
    pub fn refresh_pdf_sidebar(&mut self) {
        let shown = UI.with(|ui| ui.pdf_sidebar.borrow().as_ref().is_some_and(|s| s.is_visible()));
        if !shown || self.pdf_sidebar_hash.get() == self.pdf_hash {
            self.render_visible_pdf_thumbnails();
            return;
        }
        let Some(info) = self.pdf.clone() else { return };
        self.pdf_sidebar_hash.set(self.pdf_hash);
        // A live rebuild usually keeps the outline and page count: rebuild
        // only what changed, and re-render the visible thumbnails.
        if self.pdf_sidebar_outline != info.outline() {
            self.pdf_sidebar_outline = info.outline().to_vec();
            crate::panes::fill_pdf_outline(&self.pdf_sidebar_outline);
        }
        crate::panes::fill_pdf_thumbnails(info.page_count());
        *self.pdf_thumb_keys.borrow_mut() = vec![0; info.page_count()];
        self.render_visible_pdf_thumbnails();
        // New thumbnail widgets have no position until the next layout.
        if let Some(state) = STATE.with(|slot| slot.borrow().as_ref().cloned()) {
            glib::idle_add_local_once(move || with_state_mut(&state, |s| s.render_visible_pdf_thumbnails()));
        }
    }

    /// Thumbnails render on demand, only those scrolled into view, so a long
    /// document never queues hundreds of rasters ahead of the main pages.
    pub fn render_visible_pdf_thumbnails(&self) {
        let Some(info) = self.pdf.as_ref() else { return };
        let invert = self.store.pdf_invert();
        let visible: Vec<usize> = UI.with(|ui| {
            let (Some(scroll), Some(column)) = (ui.pdf_thumb_scroll.borrow().clone(), ui.pdf_thumb_box.borrow().clone()) else { return Vec::new() };
            if !scroll.is_mapped() { return Vec::new(); }
            let adj = scroll.vadjustment();
            let (top, bottom) = (adj.value() - 200.0, adj.value() + adj.page_size() + 200.0);
            ui.pdf_thumb_pictures.borrow().iter().enumerate().filter_map(|(page, picture)| {
                let bounds = picture.compute_bounds(&column)?;
                // Not laid out yet: the idle pass after layout picks it up.
                if bounds.height() <= 0.0 { return None; }
                let (y0, y1) = (bounds.y() as f64, (bounds.y() + bounds.height()) as f64);
                (y1 >= top && y0 <= bottom).then_some(page)
            }).collect()
        });
        let mut keys = self.pdf_thumb_keys.borrow_mut();
        for page in visible {
            let Some((width, _)) = info.page_size(page) else { continue };
            let scale = crate::panes::PDF_THUMB_WIDTH / width.max(1.0);
            // A distinct hash input keeps thumbnail keys apart from page keys at the same scale.
            let key = pdf_render_key(self.pdf_hash ^ 0x7468_756d_6273, page, scale, invert);
            if keys.get(page) == Some(&key) { continue; }
            if let Some(slot) = keys.get_mut(page) { *slot = key; }
            self.pdf_renderer.render_thumbnail(self.pdf_hash, key, page, scale, invert);
        }
    }

    pub fn pdf_go_back(&mut self) {
        let Some(current) = self.pdf_position() else { return };
        if let Some(target) = self.pdf_history.go_back(current) {
            self.scroll_pdf_to_position(target);
        }
    }

    pub fn pdf_go_forward(&mut self) {
        let Some(current) = self.pdf_position() else { return };
        if let Some(target) = self.pdf_history.go_forward(current) {
            self.scroll_pdf_to_position(target);
        }
    }

    fn pdf_spans_at(&self, scale: f64) -> Option<Vec<crate::pdf::PdfPageSpan>> {
        let doc = self.pdf.as_ref()?;
        if scale <= 0.0 || doc.page_count() == 0 { return None; }
        let sizes: Vec<(f64, f64)> = (0..doc.page_count())
            .map(|i| doc.page_size(i).unwrap_or((612.0, 792.0)))
            .collect();
        let mut spans = crate::pdf::pdf_page_spans(&sizes, scale, crate::pdf::PDF_PAGE_GAP, self.pdf_columns());
        if self.pdf_single_page() {
            // One page on screen at a time: each page is the whole document.
            for span in &mut spans {
                span.y = 0.0;
            }
        }
        Some(spans)
    }

    fn pdf_spans(&self) -> Option<Vec<crate::pdf::PdfPageSpan>> {
        let bits = self.pdf_layout_scale_bits.get();
        if bits == 0 { return None; }
        self.pdf_spans_at(f64::from_bits(bits))
    }

    fn pdf_scroll_offsets(&self) -> (f64, f64) {
        UI.with(|ui| {
            ui.pdf_scroll.borrow().as_ref()
                .map(|s| (s.hadjustment().value(), s.vadjustment().value()))
                .unwrap_or((0.0, 0.0))
        })
    }

    fn pdf_viewport_origin(&self) -> (f64, f64) {
        UI.with(|ui| {
            ui.pdf_scroll.borrow().as_ref()
                .map(|s| (s.vadjustment().value(), s.vadjustment().page_size().max(s.height() as f64)))
                .unwrap_or((0.0, 0.0))
        })
    }

    fn pdf_can_drag_scroll(&self) -> bool {
        UI.with(|ui| {
            ui.pdf_scroll.borrow().as_ref().map(|s| {
                let v = s.vadjustment();
                let h = s.hadjustment();
                (v.upper() - v.page_size()) > v.lower() + 1.0
                    || (h.upper() - h.page_size()) > h.lower() + 1.0
            }).unwrap_or(false)
        })
    }

    fn apply_pdf_drag_pan(&mut self, dx: f64, dy: f64) {
        let (ox, oy) = self.pdf_drag_scroll_origin;
        UI.with(|ui| {
            let Some(scroll) = ui.pdf_scroll.borrow().clone() else { return };
            let h = scroll.hadjustment();
            let v = scroll.vadjustment();
            h.set_value(crate::pdf::pdf_drag_offset(ox, dx, h.lower(), h.upper(), h.page_size()));
            v.set_value(crate::pdf::pdf_drag_offset(oy, dy, v.lower(), v.upper(), v.page_size()));
        });
    }

    /// A drag owns the cursor (grabbing) until it ends.
    pub(crate) fn pdf_pointer_drag_active(&self) -> bool {
        self.pdf_pointer_drag == PdfPointerDrag::Pan
    }

    fn set_pdf_drag_cursor(&self, grabbing: bool) {
        let name = if grabbing { "grabbing" } else { "text" };
        UI.with(|ui| {
            if let Some(pages) = ui.pdf_pages.borrow().as_ref() {
                pages.set_cursor_from_name(Some(name));
            }
            for picture in ui.pdf_page_pictures.borrow().iter() {
                picture.set_cursor_from_name(Some(name));
            }
        });
    }

    fn retarget_pdf_scroll(&mut self, old: &[crate::pdf::PdfPageSpan], new: &[crate::pdf::PdfPageSpan]) {
        if old.is_empty() || new.is_empty() { return; }
        let (y, viewport) = self.pdf_viewport_origin();
        let page = self.pdf_page_at(old, y, viewport).min(new.len() - 1);
        let from = &old[page.min(old.len() - 1)];
        let rel = if from.height > 0.0 {
            ((y - from.y) / from.height).clamp(0.0, 1.0)
        } else {
            0.0
        };
        self.set_pdf_scroll_anchor(Some(new[page].y + rel * new[page].height));
    }

    fn ensure_pdf_page_widgets(&mut self, count: usize) -> bool {
        let existing = UI.with(|ui| ui.pdf_page_pictures.borrow().len());
        let layout = self.store.settings.pdf.page_layout;
        if existing == count && self.pdf_built_layout.get() == Some(layout) { return false; }
        self.clear_pdf_page_widgets();
        self.pdf_built_layout.set(Some(layout));
        let columns = self.pdf_columns();
        let mut row: Option<gtk4::Box> = None;
        for page in 0..count {
            let (overlay, picture, selection) = crate::panes::mount_pdf_page(page);
            UI.with(|ui| {
                let Some(column) = ui.pdf_pages.borrow().clone() else { return };
                if columns == 1 {
                    column.append(&overlay);
                } else {
                    // Rows of `columns` pages, centered like the single column.
                    if page % columns == 0 {
                        let next = gtk4::Box::new(gtk4::Orientation::Horizontal, crate::pdf::PDF_PAGE_GAP as i32);
                        next.set_halign(gtk4::Align::Center);
                        next.set_valign(gtk4::Align::Start);
                        column.append(&next);
                        row = Some(next);
                    }
                    if let Some(row) = &row {
                        row.append(&overlay);
                    }
                }
                ui.pdf_page_pictures.borrow_mut().push(picture);
                ui.pdf_page_overlays.borrow_mut().push(overlay);
                ui.pdf_page_selections.borrow_mut().push(selection);
            });
        }
        *self.pdf_page_keys.borrow_mut() = vec![0; count];
        *self.pdf_page_shown.borrow_mut() = vec![0; count];
        true
    }

    fn clear_pdf_page_widgets(&mut self) {
        UI.with(|ui| {
            if let Some(hl) = ui.pdf_highlight.borrow().as_ref() {
                if hl.parent().is_some() {
                    hl.unparent();
                }
            }
            if let Some(box_) = ui.pdf_pages.borrow().as_ref() {
                while let Some(child) = box_.first_child() {
                    box_.remove(&child);
                }
            }
            ui.pdf_page_pictures.borrow_mut().clear();
            ui.pdf_page_overlays.borrow_mut().clear();
            ui.pdf_page_selections.borrow_mut().clear();
            ui.pdf_picture.replace(None);
            ui.pdf_selection_overlay.replace(None);
        });
        self.pdf_page_keys.borrow_mut().clear();
        self.pdf_page_shown.borrow_mut().clear();
        self.pdf_pinned_pages.borrow_mut().clear();
        self.rendered_pdf_key.set(0);
        self.displayed_pdf_key.set(0);
    }

    fn apply_pdf_page_sizes(&mut self, spans: &[crate::pdf::PdfPageSpan]) -> bool {
        let mut changed = false;
        UI.with(|ui| {
            let pictures = ui.pdf_page_pictures.borrow();
            let overlays = ui.pdf_page_overlays.borrow();
            for (span, (picture, overlay)) in spans.iter().zip(pictures.iter().zip(overlays.iter())) {
                let w = span.width.round() as i32;
                let h = span.height.round() as i32;
                if picture.size_request() != (w, h) {
                    picture.set_size_request(w, h);
                    overlay.set_size_request(w, h);
                    changed = true;
                }
            }
        });
        changed
    }

    fn invalidate_pdf_page_rasters(&mut self) {
        let n = self.pdf_page_keys.borrow().len();
        *self.pdf_page_keys.borrow_mut() = vec![0; n];
        *self.pdf_page_shown.borrow_mut() = vec![0; n];
        self.rendered_pdf_key.set(0);
        self.displayed_pdf_key.set(0);
    }

    fn bind_pdf_page_handles(&self, page: usize) {
        UI.with(|ui| {
            if let Some(pic) = ui.pdf_page_pictures.borrow().get(page).cloned() {
                ui.pdf_picture.replace(Some(pic));
            }
            if let Some(area) = ui.pdf_page_selections.borrow().get(page).cloned() {
                ui.pdf_selection_overlay.replace(Some(area));
            }
        });
    }

    fn attach_pdf_highlight(&self, page: usize) {
        UI.with(|ui| {
            let (Some(hl), Some(overlay)) = (
                ui.pdf_highlight.borrow().clone(),
                ui.pdf_page_overlays.borrow().get(page).cloned(),
            ) else { return };
            let overlay_widget = overlay.clone().upcast::<gtk4::Widget>();
            let parent_is_overlay = hl.parent().is_some_and(|parent| parent == overlay_widget);
            if !parent_is_overlay {
                if hl.parent().is_some() {
                    hl.unparent();
                }
                overlay.add_overlay(&hl);
            }
        });
    }

    pub(crate) fn update_pdf_nav_chrome(&self) {
        let page_count = self.pdf.as_ref().map(|d| d.page_count()).unwrap_or(0);
        UI.with(|ui| {
            if let Some(label) = ui.pdf_page_label.borrow().as_ref() {
                label.set_text(&format!("/ {page_count}"));
            }
            if let Some(entry) = ui.pdf_page_entry.borrow().as_ref() {
                // Leave a number the user is typing alone.
                if entry.focus_child().is_none() && !entry.has_focus() {
                    entry.set_text(&(self.pdf_page + 1).to_string());
                }
            }
            let scale = f64::from_bits(self.pdf_layout_scale_bits.get());
            if let Some(label) = ui.pdf_zoom_label.borrow().as_ref() {
                label.set_text(&if scale > 0.0 { format!("{:.0}%", scale * 100.0) } else { String::new() });
            }
            if let Some(button) = ui.pdf_fit_button.borrow().as_ref() {
                button.set_sensitive(self.pdf_auto_fit != Some(crate::pdf::PdfFit::Width));
            }
            if let Some(button) = ui.pdf_fit_page_button.borrow().as_ref() {
                button.set_sensitive(self.pdf_auto_fit != Some(crate::pdf::PdfFit::Page));
            }
            if let Some(b) = ui.pdf_prev_button.borrow().as_ref() {
                b.set_sensitive(self.pdf_page > 0);
            }
            if let Some(b) = ui.pdf_next_button.borrow().as_ref() {
                b.set_sensitive(self.pdf_page + 1 < page_count);
            }
            if let Some(b) = ui.pdf_back_button.borrow().as_ref() {
                b.set_sensitive(self.pdf_history.can_go_back());
            }
            if let Some(b) = ui.pdf_forward_button.borrow().as_ref() {
                b.set_sensitive(self.pdf_history.can_go_forward());
            }
        });
    }

    fn evict_pdf_pages_outside(&self, keep: impl Fn(usize) -> bool) {
        let mut evicted = Vec::new();
        self.pdf_pinned_pages.borrow_mut().retain(|&page| {
            if keep(page) {
                true
            } else {
                evicted.push(page);
                false
            }
        });
        let mut keys = self.pdf_page_keys.borrow_mut();
        let mut shown = self.pdf_page_shown.borrow_mut();
        // Also cancel in-flight render keys outside the keep window so late
        // `PdfRendered` messages from a rapid scroll burst are dropped.
        for (page, key) in keys.iter_mut().enumerate() {
            if *key != 0 && !keep(page) {
                *key = 0;
                if page < shown.len() {
                    shown[page] = 0;
                }
            }
        }
        if evicted.is_empty() {
            return;
        }
        UI.with(|ui| {
            let pictures = ui.pdf_page_pictures.borrow();
            for page in evicted {
                if let Some(picture) = pictures.get(page) {
                    picture.set_paintable(None::<&gdk::Paintable>);
                }
            }
        });
    }

    fn render_visible_pdf_pages(&mut self, spans: &[crate::pdf::PdfPageSpan]) {
        if spans.is_empty() || self.pdf_page_keys.borrow().len() != spans.len() { return; }
        let scale = f64::from_bits(self.pdf_layout_scale_bits.get());
        if scale <= 0.0 { return; }
        let last_index = spans.len() - 1;
        let (scroll_y, viewport_h) = self.pdf_viewport_origin();
        let (v_first, v_last) = if self.pdf_single_page() {
            (self.pdf_page, self.pdf_page)
        } else {
            crate::pdf::pdf_pages_intersecting(spans, scroll_y, scroll_y + viewport_h.max(1.0))
        };
        let visible = v_first.saturating_sub(1)..=(v_last + 1).min(last_index);
        let anchor = self.pdf_scroll_anchor.get().map(|y| {
            let page = self.pdf_page_at(spans, y, viewport_h).min(last_index);
            page.saturating_sub(1)..=(page + 1).min(last_index)
        });
        // Keep textures only near the viewport (and any pending jump target),
        // dropping far off-screen bitmaps so scrolling a long PDF stays bounded.
        let keep_visible = visible.start().saturating_sub(2)..=(visible.end() + 2).min(last_index);
        let keep_anchor = anchor.as_ref().map(|r| r.start().saturating_sub(2)..=(r.end() + 2).min(last_index));
        self.evict_pdf_pages_outside(|page| {
            keep_visible.contains(&page) || keep_anchor.as_ref().is_some_and(|r| r.contains(&page))
        });
        let hash = self.pdf_hash;
        let invert = self.store.pdf_invert();
        for range in std::iter::once(visible).chain(anchor) {
            for page in range {
                let key = pdf_render_key(hash, page, scale, invert);
                if key == 0 { continue; }
                if self.pdf_page_keys.borrow().get(page).copied() == Some(key) { continue; }
                self.pdf_page_keys.borrow_mut()[page] = key;
                if page == self.pdf_page {
                    self.rendered_pdf_key.set(key);
                }
                self.pdf_renderer.render(hash, key, page, scale, invert);
            }
        }
    }

    pub(crate) fn pdf_page_is_shown(&self, page: usize) -> bool {
        let key = self.pdf_page_keys.borrow().get(page).copied().unwrap_or(0);
        key != 0 && self.pdf_page_shown.borrow().get(page).copied() == Some(key)
    }

    fn reset_pdf_layout(&mut self) {
        self.pdf_layout_scale_bits.set(0);
        self.pdf_layout_pages.set(0);
        self.pdf_layout_hash.set(0);
        self.set_pdf_scroll_anchor(None);
        self.invalidate_pdf_page_rasters();
    }

    /// `clearSyncHighlight()` — hide the marker and bump the generation so a
    /// pending auto-hide for a previous marker cannot fire later.
    pub fn clear_synctex_highlight(&mut self) {
        self.pending_pdf_highlight = None;
        self.highlight_generation.set(self.highlight_generation.get() + 1);
        UI.with(|ui| {
            if let Some(hl) = ui.pdf_highlight.borrow().as_ref() {
                hl.set_visible(false);
            }
        });
    }

    /// `apply_forward_result` UI half — show the highlight box on the page.
    /// Forward-sync destination: the page scroll always runs — the yellow
    /// marker is the optional part gated by `forwardSyncHighlight`. The
    /// existing marker clears first like `clearSyncHighlight()` at the top
    /// of the Swift handler, so a newer navigation supersedes the old one.
    fn scroll_pdf_highlight_into_view(&mut self, page: usize, y: f64, h: f64) {
        let Some(spans) = self.pdf_spans() else { return };
        let Some(span) = spans.get(page) else { return };
        let scale = f64::from_bits(self.pdf_layout_scale_bits.get());
        if scale <= 0.0 { return; }
        let top = span.y + y * scale;
        let bottom = top + (h * scale).max(2.0);
        let (view, viewport) = self.pdf_viewport_origin();
        if viewport > 16.0 && top >= view + 8.0 && bottom <= view + viewport - 8.0 {
            return;
        }
        self.set_pdf_scroll_anchor(Some((top - 32.0).max(span.y)));
        self.apply_pdf_scroll_anchor();
    }

    fn show_synctex_highlight(&mut self, page: i64, x: f64, y: f64, w: f64, h: f64) {
        let Some(count) = self.pdf.as_ref().map(|d| d.page_count()) else { return };
        if count == 0 { return; }
        let target = ((page.max(1) - 1) as usize).min(count - 1);
        self.pdf_page = target;
        self.render_pdf_page();
        self.scroll_pdf_highlight_into_view(target, y, h);
        self.clear_synctex_highlight();
        if !self.pdf_page_is_shown(target) {
            self.pending_pdf_highlight = Some((page, x, y, w, h));
            return;
        }
        if !self.store.forward_sync_highlight() {
            return;
        }
        self.attach_pdf_highlight(target);
        let generation = self.highlight_generation.get();
        UI.with(|ui| {
            let (Some(picture), Some(hl), Some(doc)) = (
                ui.pdf_picture.borrow().as_ref().cloned(),
                ui.pdf_highlight.borrow().as_ref().cloned(),
                self.pdf.as_ref(),
            ) else {
                return;
            };
            let Some((w_pt, h_pt)) = doc.page_size(self.pdf_page) else {
                return;
            };
            let alloc_w = picture.width() as f64;
            let alloc_h = picture.height() as f64;
            if alloc_w <= 0.0 || alloc_h <= 0.0 {
                return;
            }
            let scale = (alloc_w / w_pt).min(alloc_h / h_pt);
            let ox = (alloc_w - w_pt * scale) / 2.0;
            let oy = (alloc_h - h_pt * scale) / 2.0;
            // SyncTeX h/v are in PostScript points from the top-left? The
            // CLI reports h/v in TeX points from the page's top-left with y
            // growing downward — convert like PDFDocumentView does.
            hl.set_size_request((w * scale).max(2.0) as i32, (h * scale).max(2.0) as i32);
            hl.set_margin_start((x * scale + ox).max(0.0) as i32);
            hl.set_margin_top((y * scale + oy).max(0.0) as i32);
            hl.set_halign(gtk4::Align::Start);
            hl.set_valign(gtk4::Align::Start);
            hl.set_visible(true);
            let generation_cell = self.highlight_generation.clone();
            glib::timeout_add_local_once(Duration::from_millis(1500), move || {
                // A newer navigation cancels the earlier removal, like the
                // coordinator's highlightTask cancellation.
                if generation_cell.get() == generation {
                    hl.set_visible(false);
                }
            });
        });
    }

    // ── agent actions ─────────────────────────────────────────────────────

    pub fn ensure_agent(&mut self) {
        if self.closing_remote_workspace() { return; }
        // The coordinator reads this cell in `prepare()` (project root) and
        // when sending (`send_agent_draft` refreshes it first), so it only
        // has to follow the project here — rebuilding it (a copy of the
        // whole document) on every keystroke and caret move was pure waste.
        let root_changed = self.context_cell.borrow().project_root != self.model.project_url;
        if self.agent.is_none() || root_changed {
            *self.context_cell.borrow_mut() = self.model.agent_context();
        }
        if self.agent.is_none() {
            let mut coordinator = AgentCoordinator::new(&self.store);
            coordinator.defer_drain_to_host = true;
            let cell = self.context_cell.clone();
            coordinator.context_provider = Some(Box::new(move || cell.borrow().clone()));
            let persist = self.persist_result.clone();
            coordinator.persist_dirty_sessions = Some(Box::new(move || {
                persist.borrow_mut().take().flatten()
            }));
            let flag = self.agent_activity_pending.clone();
            coordinator.on_agent_activity_finished = Some(Box::new(move || flag.set(true)));
            // PitexApp.swift:407-409 — the workspace injects the AI settings
            // into the new coordinator: attach-default wins over the persisted
            // session key (the didSet mirrors it back), the default model seeds
            // the picker, and the history cap bounds the transcript.
            let attach_default = self.store.ai_attach_default();
            coordinator.set_attach_active_document(&mut self.store, attach_default);
            let default_model = self.store.ai_default_model();
            coordinator.preferred_model_id = if default_model.is_empty() {
                None
            } else {
                Some(default_model)
            };
            coordinator.history_limit = self.store.chat_history_limit().max(0) as usize;
            let lang = self.language;
            let notice = crate::l10n::tr(lang, "assistant.switched_backend");
            coordinator.reconcile_enablement(&mut self.store, &notice);
            self.agent = Some(coordinator);
            // pi is spawned lazily, when the Assistant pane first shows
            // (`sync_assistant_visibility`) — like macOS since v1.8.3.
        }
    }

    /// Starts pi the first time the Assistant pane is visible for an open
    /// project. Only on the hidden→shown edge: `prepare()` re-runs
    /// toolchain discovery while pi is missing, so calling it on every
    /// refresh would respawn discovery continuously.
    fn sync_assistant_visibility(&mut self) {
        if self.closing_remote_workspace() { return; }
        let visible = self.model.has_project()
            && self.model.bottom_panel_visible
            && self.model.console_section == ConsoleSection::Assistant;
        if !visible {
            self.assistant_was_visible.set(false);
            return;
        }
        if self.assistant_was_visible.replace(true) {
            return;
        }
        self.ensure_agent();
        if let Some(agent) = self.agent.as_mut() {
            agent.prepare();
        }
    }

    fn composer_text() -> String {
        UI.with(|ui| {
            ui.agent_composer
                .borrow()
                .as_ref()
                .map(|view| {
                    let buffer = view.buffer();
                    buffer.text(&buffer.start_iter(), &buffer.end_iter(), false).to_string()
                })
                .unwrap_or_default()
        })
    }

    fn set_composer_text(text: &str) {
        UI.with(|ui| {
            if let Some(view) = ui.agent_composer.borrow().as_ref() {
                view.buffer().set_text(text);
                view.grab_focus();
            }
        });
    }

    /// Return (`now` false) queues while a turn runs; Ctrl+Return (`now`) steers it.
    pub fn send_agent_draft(&mut self, now: bool) {
        let draft = Self::composer_text();
        // Images alone are a message too.
        if draft.trim().is_empty() && self.agent.as_ref().map_or(true, |agent| agent.draft_images.is_empty()) {
            return;
        }
        // The draft stays put until the fork or rewind answers.
        if self.agent.as_ref().is_some_and(|agent| agent.is_branching()) {
            return;
        }
        self.ensure_agent();
        self.publish_session_snapshot();
        *self.context_cell.borrow_mut() = self.model.agent_context();
        *self.persist_result.borrow_mut() = Some(self.model.persist_dirty_sessions());
        if let Some(agent) = self.agent.as_mut() {
            let images = std::mem::take(&mut agent.draft_images);
            agent.submit(&draft, images, now);
        }
        // Sending follows the transcript again.
        UI.with(|ui| {
            let mut pin = ui.transcript_pin.get();
            pin.jump();
            ui.transcript_pin.set(pin);
        });
        Self::set_composer_text("");
        self.refresh_assistant();
    }

    /// Retry on a failed turn: the last message again, with fresh editor context.
    pub fn retry_agent(&mut self) {
        self.ensure_agent();
        self.publish_session_snapshot();
        *self.context_cell.borrow_mut() = self.model.agent_context();
        *self.persist_result.borrow_mut() = Some(self.model.persist_dirty_sessions());
        if let Some(agent) = self.agent.as_mut() {
            agent.retry();
        }
        UI.with(|ui| {
            let mut pin = ui.transcript_pin.get();
            pin.jump();
            ui.transcript_pin.set(pin);
        });
        self.refresh_assistant();
    }

    /// "Send now" on a queued prompt: refreshes editor context and persists
    /// dirty buffers at dispatch time before sending (R6-42).
    pub fn send_queued_now(&mut self, id: u64) {
        self.publish_session_snapshot();
        *self.context_cell.borrow_mut() = self.model.agent_context();
        *self.persist_result.borrow_mut() = Some(self.model.persist_dirty_sessions());
        if let Some(agent) = self.agent.as_mut() {
            agent.send_queued_now(id);
        }
    }

    /// Edit on a queued row: its text back in the composer (ahead of any draft), its images back as chips.
    pub fn edit_queued(&mut self, id: u64) {
        let Some(agent) = self.agent.as_mut() else { return };
        let Some(item) = agent.take_queued(id) else { return };
        for image in item.images {
            if agent.draft_images.len() < crate::composer::MAX_IMAGES {
                agent.draft_images.push(image);
            }
        }
        let draft = Self::composer_text();
        Self::set_composer_text(&if draft.trim().is_empty() { item.text } else { format!("{}\n{}", item.text, draft) });
        self.refresh_assistant();
    }

    /// Project files for `@` mentions, relative to the root.
    pub fn mention_files(&self) -> Vec<String> {
        let Some(root) = self.model.project_url.as_ref() else { return Vec::new() };
        WorkspaceModel::relative_paths(&self.model.project_files, root)
    }

    /// A pasted, dropped or picked image: a chip, or a status line saying why not.
    pub fn attach_image_bytes(&mut self, name: &str, mime: &str, bytes: &[u8]) {
        self.ensure_agent();
        let lang = self.language;
        let Some(agent) = self.agent.as_mut() else { return };
        if !agent.capabilities.images {
            agent.status_message = Some(tr(lang, "assistant.image.not_supported_backend"));
        } else {
            match crate::composer::AgentImage::new(name, mime, bytes, agent.draft_images.len()) {
                Ok(image) => {
                    agent.draft_images.push(image);
                    agent.status_message = None;
                }
                Err(error) => agent.status_message = Some(tr(lang, error.key())),
            }
        }
        agent.ui_revision += 1;
        self.refresh_assistant();
    }

    /// Apply queued composer insertion text (attach-files flow).
    pub fn apply_pending_composer(&mut self) {
        // A forked or rewound prompt (or a quoted chat) replaces the draft.
        if let Some(text) = self.agent.as_mut().and_then(|a| a.composer_replacement.take()) {
            Self::set_composer_text(&text);
        }
        let insertion = self
            .agent
            .as_mut()
            .and_then(|a| a.pending_composer_insertion.take());
        if let Some(text) = insertion {
            UI.with(|ui| {
                if let Some(view) = ui.agent_composer.borrow().as_ref() {
                    view.buffer().insert_at_cursor(&text);
                }
            });
        }
    }

    /// `attachFiles()` — convert absolute paths to project-relative where
    /// possible, then insert them into the composer.
    /// Images become chips when the backend takes them; every other file is inserted as a path.
    pub fn attach_files_action(&mut self, paths: Vec<String>) {
        self.ensure_agent();
        let images_ok = self.agent.as_ref().is_some_and(|a| a.capabilities.images);
        let (images, paths): (Vec<String>, Vec<String>) = paths
            .into_iter()
            .partition(|p| images_ok && crate::composer::image_mime(p).is_some());
        for path in &images {
            let name = Path::new(path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            // Refuse an oversized file before reading it all on the UI thread.
            if std::fs::metadata(path).is_ok_and(|m| m.len() > crate::composer::MAX_IMAGE_BYTES as u64) {
                if let Some(agent) = self.agent.as_mut() {
                    agent.status_message = Some(tr(self.language, crate::composer::ImageError::TooLarge.key()));
                }
                continue;
            }
            // A regular file only: a dropped pipe would block the UI thread.
            match document_session_core::read_regular_file(Path::new(path), crate::composer::MAX_IMAGE_BYTES as u64) {
                Ok(bytes) => self.attach_image_bytes(&name, crate::composer::image_mime(path).unwrap_or("image/png"), &bytes),
                Err(error) => {
                    if let Some(agent) = self.agent.as_mut() {
                        agent.status_message = Some(error.to_string());
                    }
                }
            }
        }
        if paths.is_empty() {
            return;
        }
        let root = self.model.project_url.clone();
        let converted: Vec<String> = paths
            .iter()
            .map(|p| {
                let url = PathBuf::from(p);
                root.as_ref()
                    .and_then(|r| WorkspaceModel::relative_path(&url, r).ok())
                    .map(|rel| rel.raw_value().to_string())
                    .unwrap_or_else(|| p.clone())
            })
            .collect();
        if let Some(agent) = self.agent.as_mut() {
            agent.insert_into_composer(&format!("{} ", converted.join(" ")));
        }
        self.apply_pending_composer();
    }

    /// `openAuthenticationInTerminal` — toolchain discovery + script
    /// generation block on shell probes, so they run off the UI thread and
    /// the terminal hand-off hops back through idle. `terminal_send` picks
    /// the embedded PTY or an external emulator per build variant.
    pub fn run_agent_auth_script(&mut self, logout: bool) {
        std::thread::spawn(move || {
            let result = crate::agent::pi_installer::authentication_script(logout);
            glib::idle_add_once(move || {
                with_app_state_mut(move |st| {
                    match result {
                        Ok(script) => {
                            // Shell-quote the path — `{:?}` debug
                            // format is NOT quoting: `$`, backticks
                            // and `\` stay live inside bash quotes.
                            // On VTE builds, do NOT append `&& exit` — that
                            // would kill the embedded console's only shell (R6-41).
                            #[cfg(all(unix, feature = "vte"))]
                            let command = format!(
                                "bash {}",
                                crate::agent::pi_installer::shell_quote(
                                    &script.display().to_string()
                                )
                            );
                            #[cfg(all(unix, not(feature = "vte")))]
                            let command = format!(
                                "bash {} && exit",
                                crate::agent::pi_installer::shell_quote(
                                    &script.display().to_string()
                                )
                            );
                            // The embedded shell (or the external
                            // `cmd /k` fallback) runs the .bat.
                            // `cmd /c` not bare `"path"`: under a
                            // configured PowerShell a quoted path is
                            // a string literal, not an invocation.
                            #[cfg(windows)]
                            let command = crate::compat::windows_batch_command(
                                &script.display().to_string(),
                                crate::compat::windows_shell(
                                    crate::settings::Preferences::standard()
                                        .string("customShellExecutable")
                                        .as_deref(),
                                ),
                            );
                            st.model.console_section = ConsoleSection::Terminal;
                            st.model.bottom_panel_visible = true;
                            st.refresh_console_visibility();
                            st.terminal_send(&command);
                        }
                        Err(e) => st.toast(&e),
                    }
                });
            });
        });
    }

    // ── refresh: phase & layout ────────────────────────────────────────────

    pub fn refresh_phase(&mut self) {
        self.refresh_save_sensitivity();
        UI.with(|ui| {
            if let Some(stack) = ui.root_stack.borrow().as_ref() {
                let (name, title, desc, icon) = match &self.model.phase {
                    WorkspacePhase::NoProject => (
                        "empty",
                        tr(self.language, "workspace.no_project"),
                        tr(self.language, "workspace.no_project_detail"),
                        "folder-open-symbolic",
                    ),
                    WorkspacePhase::Loading(_) => (
                        "loading",
                        tr(self.language, "state.loading"),
                        String::new(),
                        "folder-open-symbolic",
                    ),
                    WorkspacePhase::Ready => ("ready", String::new(), String::new(), ""),
                    WorkspacePhase::Failed(msg) => (
                        "error",
                        tr(self.language, "error.title"),
                        msg.clone(),
                        "dialog-error-symbolic",
                    ),
                };
                stack.set_visible_child_name(name);
                if let Some(page) = stack
                    .visible_child()
                    .and_then(|w| w.downcast::<adw::StatusPage>().ok())
                {
                    if !title.is_empty() {
                        page.set_title(&title);
                    }
                    if name != "loading" {
                        page.set_description(if desc.is_empty() {
                            None
                        } else {
                            Some(desc.as_str())
                        });
                    }
                    if !icon.is_empty() {
                        page.set_icon_name(Some(icon));
                    }
                }
            }
            if let Some(window) = ui.window.borrow().as_ref() {
                let title = self
                    .model
                    .project_url
                    .as_ref()
                    .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
                    .unwrap_or_else(|| crate::identity::current().display_name.to_string());
                window.set_title(Some(&title));
                if let Some(title_widget) = ui.window_title.borrow().as_ref() {
                    title_widget.set_title(&title);
                    title_widget.set_subtitle(&self.model.remote_status_text(self.language));
                }
            }
            // Rebuild the "+" menu — the Open Recent section follows the
            // model's `recent_documents` like the macOS File menu submenu.
            if let Some(add) = ui.add_menu_button.borrow().as_ref() {
                let menu = gio::Menu::new();
                menu.append_submenu(
                    Some(&tr(self.language, "command.new")),
                    &new_document_submenu(self.language),
                );
                menu.append_submenu(
                    Some(&tr(self.language, "command.new_project_from_template")),
                    &template_submenu(self.language, "win.newproject"),
                );
                menu.append(Some(&tr(self.language, "command.open")), Some("win.open"));
                if !self.model.recent_documents.is_empty() {
                    let recents = gio::Menu::new();
                    for (i, url) in self.model.recent_documents.iter().enumerate() {
                        // `recentTitle(for:)` — a mirror's label names its
                        // device; anything else shows the folder name.
                        let label = WorkspaceModel::recent_title(self.language, url);
                        recents.append(
                            Some(&label),
                            Some(&format!("win.openrecent({i})")),
                        );
                    }
                    recents.append(
                        Some(&tr(self.language, "command.clear_recents")),
                        Some("win.clearrecents"),
                    );
                    menu.append_submenu(
                        Some(&tr(self.language, "command.open_recent")),
                        &recents,
                    );
                }
                {
                    menu.append(
                        Some(&tr(self.language, "command.open_via_ssh")),
                        Some("win.openssh"),
                    );

                }
                let tail = gio::Menu::new();
                tail.append(
                    Some(&tr(self.language, "command.pin_build_target")),
                    Some("win.pintarget"),
                );
                tail.append(Some(&tr(self.language, "command.close")), Some("win.close"));
                tail.append(Some(&tr(self.language, "command.close_project")), Some("win.closeproject"));
                // `command.clear_session` — `await workspace.close()` again.
                tail.append(
                    Some(&tr(self.language, "command.clear_session")),
                    Some("win.closeproject"),
                );
                let tabs = gio::Menu::new();
                tabs.append(Some(&tr(self.language, "command.next_tab")), Some("win.nexttab"));
                tabs.append(Some(&tr(self.language, "command.previous_tab")), Some("win.previoustab"));
                tabs.append(Some(&tr(self.language, "command.reopen_closed_tab")), Some("win.reopentab"));
                tail.append_section(None, &tabs);
                menu.append_section(None, &tail);
                add.set_menu_model(Some(&menu));
            }
        });
        self.refresh_console_visibility();
        self.refresh_after_document_change();
        self.refresh_build_ui();
        self.refresh_pdf_ui();
    }

    pub(crate) fn refresh_console_visibility(&self) {
        UI.with(|ui| {
            if let Some(stack) = ui.console_stack.borrow().as_ref() {
                let name = match self.model.console_section {
                    ConsoleSection::Assistant => "assistant",
                    ConsoleSection::Git => "git",
                    ConsoleSection::Terminal => "terminal",
                    ConsoleSection::Issues => "issues",
                    ConsoleSection::Log => "log",
                };
                stack.set_visible_child_name(name);
            }
            if let Some(dd) = ui.console_section_dropdown.borrow().as_ref() {
                let idx = match self.model.console_section {
                    ConsoleSection::Assistant => 0,
                    ConsoleSection::Git => 1,
                    ConsoleSection::Issues => 2,
                    ConsoleSection::Terminal => 3,
                    ConsoleSection::Log => 4,
                };
                if dd.selected() != idx {
                    dd.set_selected(idx);
                }
            }
            if let Some(paned) = ui.console_paned.borrow().as_ref() {
                if let Some(console) = paned.end_child() {
                    console.set_visible(self.model.bottom_panel_visible);
                }
            }
            if let Some(paned) = ui.outer_paned.borrow().as_ref() {
                if let Some(sidebar) = paned.start_child() {
                    sidebar.set_visible(self.model.sidebar_visible);
                }
            }
            if let Some(paned) = ui.inner_paned.borrow().as_ref() {
                if let Some(inspector) = paned.end_child() {
                    // `WorkspaceView` hides the inspector while `gitDiff`
                    // covers the editor area.
                    inspector
                        .set_visible(self.model.inspector_visible && self.model.git_diff.is_none());
                }
            }
        });
        let visible = self.model.console_section == ConsoleSection::Git && self.model.bottom_panel_visible;
        if visible && !self.git_panel_was_visible.replace(visible) { self.refresh_git(); }
        if !visible { self.git_panel_was_visible.set(false); }
        self.refresh_git_panel();
    }

    fn refresh_save_sensitivity(&self) {
        // Save button sensitivity follows `canSave`.
        UI.with(|ui| {
            if let Some(action) = ui.save_action.borrow().as_ref() {
                action.set_enabled(if self.model.remote.is_some() {
                    self.model.read_write && !self.closing_remote_workspace()
                } else {
                    self.model.can_save()
                });
            }
            if let Some(action) = ui.save_as_action.borrow().as_ref() {
                action.set_enabled(self.model.document_snapshot.is_some());
            }
            if let Some(action) = ui.save_all_action.borrow().as_ref() {
                action.set_enabled(self.model.project_url.is_some());
            }
            if let Some(action) = ui.clean_action.borrow().as_ref() {
                action.set_enabled(self.model.project_url.is_some() && self.model.read_write);
            }
        });
    }

    pub fn refresh_shell_warning(&self) {
        let show = {
            let settings = &self.store.settings.build;
            matches!(settings.shell_execution, ShellExecutionPreference::Custom { .. })
                && !settings.custom_shell_acknowledged
        };
        UI.with(|ui| {
            if let Some(b) = ui.shell_warning.borrow().as_ref() {
                b.set_visible(show);
            }
        });
    }

    // ── refresh: tabs / sidebar / footer ───────────────────────────────────

    pub fn refresh_tabs(&mut self) {
        let unsaved = self.local_unsaved(None);
        // Cheap identity key — rebuilding every tab chip per keystroke was
        // O(tabs) widget churn on each `refresh_after_document_change`.
        let key = {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            self.model.open_documents.hash(&mut h);
            self.model.active_document_url.hash(&mut h);
            unsaved.hash(&mut h);
            h.finish()
        };
        if key == self.rendered_tabs_key.get() {
            return;
        }
        self.rendered_tabs_key.set(key);
        UI.with(|ui| {
            let Some(row) = ui.tab_row.borrow().as_ref().cloned() else { return };
            while let Some(child) = row.first_child() {
                row.remove(&child);
            }
            let relative = |url: &PathBuf| self.model.project_url.as_ref()
                .and_then(|root| url.strip_prefix(root).ok()).unwrap_or(url)
                .to_string_lossy().replace('\\', "/");
            let labels = project_feature::project_file_labels(&self.model.project_files.iter().map(relative).collect::<Vec<_>>());
            for url in &self.model.open_documents {
                let active = self.model.active_document_url.as_ref() == Some(url);
                let is_dirty = unsaved.contains(url);
                let label_text = labels.get(&relative(url)).map(String::as_str);
                let chip = gtk4::Box::builder()
                    .orientation(gtk4::Orientation::Horizontal)
                    .spacing(5)
                    .accessible_role(gtk4::AccessibleRole::Tab)
                    .focusable(true)
                    .build();
                chip.add_css_class("pitex-tab");
                if active {
                    chip.add_css_class("pitex-tab-active");
                }
                chip.set_margin_start(2);
                chip.set_margin_end(2);
                let title = gtk4::Label::new(label_text);
                let url2 = url.clone();
                let gesture = gtk4::GestureClick::new();
                gesture.connect_released(move |_, _, _, _| {
                    let url = url2.clone();
                    with_app_state_mut(move |s| s.activate_document(url));
                });
                chip.add_controller(gesture);
                let key_ctrl = gtk4::EventControllerKey::new();
                let url_key = url.clone();
                key_ctrl.connect_key_pressed(move |ctrl, key, _, _| {
                    if ctrl.widget().is_focus()
                        && matches!(key, gtk4::gdk::Key::Return | gtk4::gdk::Key::KP_Enter | gtk4::gdk::Key::space)
                    {
                        let url = url_key.clone();
                        with_app_state_mut(move |s| s.activate_document(url));
                        return glib::Propagation::Stop;
                    }
                    glib::Propagation::Proceed
                });
                chip.add_controller(key_ctrl);
                let close = gtk4::Button::from_icon_name("window-close-symbolic");
                close.add_css_class("flat");
                compat::initial_tooltip(&close, &tr(self.language, "editor.close"));
                a11y(&close, "pitex.editor.tabClose", "editor.close");
                let url3 = url.clone();
                close.connect_clicked(move |_| {
                    let url = url3.clone();
                    with_app_state_mut(move |s| s.close_document(url));
                });
                chip.append(&title);
                if is_dirty {
                    let dot = gtk4::Label::new(Some("●"));
                    dot.add_css_class("dim-label");
                    compat::initial_tooltip(&dot, &tr(self.language, "editor.unsaved"));
                    a11y(&dot, "pitex.editor.tabUnsaved", "editor.unsaved");
                    chip.append(&dot);
                }
                chip.append(&close);
                a11y(&chip, "pitex.editor.tab", "editor.title");
                if let Some(name) = label_text {
                    chip.update_property(&[gtk4::accessible::Property::Label(name)]);
                }
                chip.update_state(&[gtk4::accessible::State::Selected(Some(active))]);
                row.append(&chip);
            }
        });
    }

    pub fn refresh_sidebar(&mut self) {
        let lang = self.language;
        let structure_dirty = self.model.structure_revision != self.rendered_structure_revision.get();
        UI.with(|ui| {
            let files_dirty =
                self.model.files_revision != self.rendered_files_revision.get();
            if structure_dirty {
                self.rendered_structure_revision.set(self.model.structure_revision);
            }
            if self.bibliography_filter_project != self.model.project_url {
                self.bibliography_filter_project = self.model.project_url.clone();
                self.bibliography_filter.clear();
                if let Some(entry) = ui.bib_filter.borrow().as_ref() {
                    entry.set_text("");
                }
            }
            let filter_dirty =
                *self.rendered_bibliography_filter.borrow() != self.bibliography_filter;
            if filter_dirty {
                self.rendered_bibliography_filter.replace(self.bibliography_filter.clone());
            }
            let mut changed = [false; 4];
            if structure_dirty || filter_dirty {
                let keys = [
                    view_key(&(lang, &self.model.outline_items)),
                    view_key(&(lang, &self.model.label_items)),
                    view_key(&(lang, &self.model.bibliography_items, &self.bibliography_filter)),
                    view_key(&(lang, &self.model.todo_items)),
                ];
                let previous = self.rendered_sidebar_keys.replace(keys);
                for i in 0..4 { changed[i] = keys[i] != previous[i]; }
            }
            if files_dirty {
                self.rendered_files_revision.set(self.model.files_revision);
            }
            if let Some(stack) = ui.sidebar_stack.borrow().as_ref() {
                let name = match self.model.sidebar_section {
                    SidebarSection::Outline => "outline",
                    SidebarSection::Labels => "labels",
                    SidebarSection::BibTeX => "bibtex",
                };
                stack.set_visible_child_name(name);
            }
            if let Some(dd) = ui.sidebar_section_dropdown.borrow().as_ref() {
                let idx = match self.model.sidebar_section {
                    SidebarSection::Outline => 0,
                    SidebarSection::Labels => 1,
                    SidebarSection::BibTeX => 2,
                };
                if dd.selected() != idx {
                    dd.set_selected(idx);
                }
            }
            if changed[0] {
            if let Some(list) = ui.outline_list.borrow().as_ref() {
                let mut rows: Vec<ListRow> = self.model.outline_items.iter()
                    .map(|item| ListRow { indent: 8 + item.level as i32 * 10, ..ListRow::text(&item.title) })
                    .collect();
                if rows.is_empty() {
                    rows.push(ListRow::empty(&tr(lang, "sidebar.no_outline")));
                }
                set_rows(list, rows);
            }
            }
            if changed[1] {
            if let Some(list) = ui.labels_list.borrow().as_ref() {
                let items = &self.model.label_items;
                let several_files = items.iter().any(|item| item.file != items[0].file);
                let mut rows: Vec<ListRow> = items.iter()
                    .map(|item| ListRow {
                        detail: match item.file.file_name() {
                            Some(file) if several_files => format!("{}:{}", file.to_string_lossy(), item.line),
                            _ => item.line.to_string(),
                        },
                        ..ListRow::text(&item.name)
                    })
                    .collect();
                if rows.is_empty() {
                    rows.push(ListRow::empty(&tr(lang, "sidebar.no_labels")));
                }
                set_rows(list, rows);
            }
            }
            if changed[2] {
            if let Some(list) = ui.bib_list.borrow().as_ref() {
                let mut rows = Vec::new();
                for (i, item) in self.model.bibliography_items.iter().enumerate() {
                    let entry = &item.entry;
                    if !entry.matches(&self.bibliography_filter) {
                        continue;
                    }
                    let meta = [entry.author.as_deref(), entry.year.as_deref(), Some(item.file.as_str())]
                        .into_iter()
                        .flatten()
                        .collect::<Vec<_>>()
                        .join(" · ");
                    rows.push(BibRow::Entry {
                        index: i,
                        key: entry.key.clone(),
                        title: entry.title.clone(),
                        meta,
                    });
                }
                if rows.is_empty() {
                    let key = if self.model.bibliography_items.is_empty() { "sidebar.no_bib" } else { "sidebar.bib_no_match" };
                    rows.push(BibRow::Empty(tr(lang, key)));
                }
                sync_store_rows(list, rows);
            }
            }
            if changed[3] {
            if let Some(list) = ui.todo_list.borrow().as_ref() {
                clear_list(list);
                for (i, item) in self.model.todo_items.iter().enumerate() {
                    append_todo_row(list, i, item, lang);
                }
                if self.model.todo_items.is_empty() {
                    let row = gtk4::Label::new(Some(&tr(lang, "sidebar.no_todos")));
                    row.add_css_class("dim-label");
                    row.set_margin_top(20);
                    list.append(&row);
                }
            }
            }
            if let Some(add) = ui.todo_add_button.borrow().as_ref() {
                add.set_sensitive(self.model.can_add_todo());
            }
            if files_dirty {
            // Project file tree — rendered through `workspace_tree` with
            // empty folders, multi-select, keyboard shortcuts, context menu,
            // and drag-and-drop.
            let ws_list = ui.workspace_list.borrow().clone();
            if let Some(list) = ws_list.as_ref() {
                crate::workspace_tree::render_workspace_tree(list, self, lang);
            }
            if let Some(list) = ui.project_list.borrow().as_ref() {
                let mut rows = Vec::new();
                for node in &self.model.document_project.tree {
                    collect_project_rows(&mut rows, node, 0, &self.model.project_url, &self.model);
                }
                sync_store_rows(list, rows);
            }
            if let (Some(sep), Some(list)) = (ui.project_output_sep.borrow().as_ref(), ui.project_output_list.borrow().as_ref()) {
                clear_list(list);
                let visible = !self.model.document_project.outputs.is_empty();
                sep.set_visible(visible);
                list.set_visible(visible);
                for node in &self.model.document_project.outputs {
                    append_project_node(list, node, 0, &self.model.project_url, &self.model);
                }
            }
            }
            if let Some(pin) = ui.pin_button.borrow().as_ref() {
                pin.set_sensitive(
                    self.model
                        .active_document_url
                        .as_ref()
                        .and_then(|u| u.extension())
                        .map(|e| e.eq_ignore_ascii_case("tex"))
                        .unwrap_or(false),
                );
                pin.set_icon_name(if self.model.pinned_build_target.is_some() {
                    "emblem-favorite-symbolic"
                } else {
                    "emblem-important-symbolic"
                });
            }
        });
        // Static issues come from the same structure refresh. Hashing the
        // issue lists on every keystroke cost milliseconds in a large file.
        if structure_dirty {
            self.refresh_issues();
        }
    }

    pub fn refresh_footer(&self) {
        UI.with(|ui| {
            if let Some(path) = ui.footer_path.borrow().as_ref() {
                path.set_text(
                    &self
                        .model
                        .active_document_relative_path()
                        .unwrap_or_default(),
                );
            }
            if let Some(notice) = ui.footer_completion_notice.borrow().as_ref() {
                self.update_completion_notice(notice);
            }
            if let Some(words) = ui.footer_words.borrow().as_ref() {
                let mut parts = Vec::new();
                let vim = self.vim_status.borrow().clone();
                if !vim.is_empty() {
                    parts.push(vim);
                }
                if let (Some(editor), Some(_)) = (&self.editor, &self.model.document_snapshot) {
                    let buffer = editor.buffer();
                    let caret = buffer.iter_at_mark(&buffer.get_insert());
                    let (line, column) = ((caret.line() + 1).to_string(), (caret.line_offset() + 1).to_string());
                    parts.push(trn(self.language, "editor.line_column", &[&line, &column]));
                    if let Some((start, end)) = buffer.selection_bounds() {
                        let key = (start.offset(), end.offset());
                        let cached = SELECTION_WORDS.with(|c| *c.borrow());
                        // A selection without prose words shows no count, as on Mac.
                        if let Some((_, count)) = cached.filter(|(_, count)| *count > 0) {
                            parts.push(trn(self.language, "editor.selected_words", &[&count.to_string()]));
                        }
                        if cached.map(|(k, _)| k) != Some(key) {
                            let markdown = self.model.active_is_markdown();
                            let buffer = buffer.clone();
                            restart_timer(&SELECTION_WORDS_SOURCE, Duration::from_millis(120), move || {
                                let Some((start, end)) = buffer.selection_bounds() else { return };
                                let selected = buffer.text(&start, &end, true);
                                let count = if markdown {
                                    selected.split([' ', '\n', '\t']).filter(|w| !w.is_empty()).count()
                                } else {
                                    language_core::ProseText::word_count(&selected)
                                };
                                SELECTION_WORDS.with(|c| *c.borrow_mut() = Some(((start.offset(), end.offset()), count)));
                                with_app_state_mut(|st| st.refresh_footer());
                            });
                        }
                    } else {
                        SELECTION_WORDS.with(|c| c.borrow_mut().take());
                    }
                }
                parts.push(format!(
                    "{} {}",
                    if self.model.document_snapshot.is_some() {
                        self.model.word_count().to_string()
                    } else {
                        "—".into()
                    },
                    tr(self.language, "editor.words_unit")
                ));
                if let (Some(count), Some(_)) = (self.model.project_word_count, &self.model.document_snapshot) {
                    parts.push(trn(self.language, "editor.project_words", &[&count.to_string()]));
                }
                words.set_text(&parts.join("    "));
            }
        });
    }

    fn refresh_conflict_banner(&self) {
        let conflicted = self
            .model
            .document_snapshot
            .as_ref()
            .map(|s| s.save_state == DocumentSaveState::Conflicted)
            .unwrap_or(false);
        UI.with(|ui| {
            if let Some(banner) = ui.conflict_banner.borrow().as_ref() {
                banner.set_visible(conflicted);
            }
            if conflicted {
                if let Some(label) = ui.conflict_label.borrow().as_ref() {
                    let name = self
                        .model
                        .active_document_url
                        .as_ref()
                        .and_then(|u| u.file_name().map(|n| n.to_string_lossy().into_owned()))
                        .unwrap_or_default();
                    label.set_text(&crate::l10n::tr1(
                        self.language,
                        "conflict.message",
                        &name,
                    ));
                }
            }

        });
    }

    pub fn refresh_merge_conflict_banner(&self, text: &str) {
        UI.with(|ui| {
            let Some(banner) = ui.merge_conflict_banner.borrow().clone() else { return };
            let merge_count = git_core::find_conflict_blocks(text).len();
            banner.set_visible(merge_count > 0);
            if merge_count > 0 {
                if let Some(label) = ui.merge_conflict_label.borrow().as_ref() {
                    label.set_text(&crate::l10n::tr1(
                        self.language,
                        "git.conflict.banner",
                        &merge_count.to_string(),
                    ));
                }
            }
        });
    }

    pub fn resolve_editor_conflict_action(&mut self, choice: git_core::GitConflictChoice) {
        let Some(editor) = self.editable_editor() else { return };
        let text = editor.text();
        let buf = editor.buffer().clone();
        let caret_line = buf.iter_at_mark(&buf.get_insert()).line().max(0) as usize;
        let Some(resolved) = git_core::resolve_conflict_at_line(&text, caret_line, choice) else {
            return;
        };
        replace_changed_text(&buf, &resolved);
        editor.view().scroll_mark_onscreen(&buf.get_insert());
        self.refresh_merge_conflict_banner(&resolved);
        self.refresh_after_document_change();
    }

    pub fn refresh_blame_footer(&self) {
        let has_doc = self.model.active_document_url.is_some();
        let clean = self
            .model
            .document_snapshot
            .as_ref()
            .is_some_and(|s| s.save_state == document_session_core::DocumentSaveState::Clean);
        UI.with(|ui| {
            if let Some(btn) = ui.footer_blame_btn.borrow().as_ref() {
                btn.set_visible(has_doc);
                btn.set_sensitive(has_doc && clean);
                btn.set_tooltip_text(Some(&tr(
                    self.language,
                    if clean { "git.blame" } else { "git.blame_unsaved" },
                )));
            }
            if let Some(btn) = ui.footer_blame_text.borrow().as_ref() {
                if has_doc {
                    if let Some(text) = &self.model.active_line_blame {
                        btn.set_label(text);
                        btn.set_visible(true);
                    } else {
                        btn.set_visible(false);
                    }
                } else {
                    btn.set_visible(false);
                }
            }
        });
    }

    // ── remote session UI (RemoteSupport.swift) ───────────────────────────

    /// "Open via SSH…" — the menu/welcome entry point
    /// (`presentOpenViaSSH`); the sheet needs the window to attach to.
    fn finish_remote_build_wait(&mut self) {
        if self.remote_save_building && !self.model.is_building() {
            self.remote_save_building = false;
            self.pending_remote_save = None;
            if let Some(action) = self.queued_remote_save.take() {
                self.begin_remote_save(action);
            }
            self.refresh_save_sensitivity();
        }
    }

    /// The project they belong to closes: a reply still on its way finds no
    /// remote, and would leave every later save queued behind them.
    fn forget_remote_saves(&mut self) {
        self.pending_remote_save = None;
        self.queued_remote_save = None;
        self.remote_save_building = false;
    }

    fn closing_remote_workspace(&self) -> bool {
        self.pending_remote_save.as_ref().is_some_and(RemoteSaveAction::closes_workspace)
            || self.queued_remote_save.as_ref().is_some_and(RemoteSaveAction::closes_workspace)
    }

    /// Persist/upload is authorized only by a manual action or forced close.
    /// Closing freezes input and stops project processes before the snapshot.
    fn begin_remote_save(&mut self, action: RemoteSaveAction) {
        if self.closing_remote_workspace() && !action.closes_workspace() {
            return;
        }
        let already_saving = self.pending_remote_save.is_some();
        if already_saving {
            let queued = match &action {
                RemoteSaveAction::Build(None) => RemoteSaveAction::Build(self.model.build_source_url()),
                other => other.clone(),
            };
            let uploading = self.pending_remote_save.as_ref().filter(|_| !self.remote_save_building);
            let waiting_build = [self.queued_remote_save.as_ref(), uploading]
                .into_iter()
                .flatten()
                .find(|action| matches!(action, RemoteSaveAction::Build(_)))
                .map(|build| match build {
                    RemoteSaveAction::Build(None) => {
                        RemoteSaveAction::Build(self.model.remote_saved_build_source.clone())
                    }
                    other => other.clone(),
                });
            self.queued_remote_save = Some(queued.queue_over(waiting_build));
        } else {
            self.pending_remote_save = Some(action.clone());
        }
        if action.closes_workspace() {
            self.stop_and_join_disk_rewrites();
            UI.with(|ui| ui.window.borrow().as_ref().map(|w| w.set_sensitive(false)));
            self.shutdown_agent();
            self.model.invalidate_live();
            self.model.cancel_build();
            self.model.stop_embedded();
        }
        if already_saving {
            return;
        }
        self.publish_session_snapshot();
        let requests = self.model.note_source_edit(&self.store);
        self.model.dispatch_live_requests(requests, &self.store, self.language);
        let build_source = match &action {
            RemoteSaveAction::Build(source) => source.clone(),
            _ => None,
        };
        if let Err(error) = self.model.save_remote_sources(build_source) {
            let failed_action = self.pending_remote_save.take();
            UI.with(|ui| ui.window.borrow().as_ref().map(|w| w.set_sensitive(true)));
            self.toast(&error);
            self.apply_live_settings();
            if let Some(failed) = failed_action.filter(|a| !matches!(a, RemoteSaveAction::Save | RemoteSaveAction::Build(_))) {
                self.present_remote_close_without_uploading_dialog(failed, &error);
            }
        }
        self.refresh_after_document_change();
        self.refresh_remote_status();
    }

    fn complete_remote_close_action(&mut self, action: RemoteSaveAction) {
        match action {
            RemoteSaveAction::Build(_) | RemoteSaveAction::Save => {}
            RemoteSaveAction::CloseProject => self.close_after_save(),
            RemoteSaveAction::CloseDocument(url) => self.close_document_after_save(url),
            RemoteSaveAction::Open(path) => self.open_selected_after_save(path),
            RemoteSaveAction::CloseWindow => {
                self.allow_window_close = true;
                self.close_after_save();
                glib::idle_add_local_once(|| {
                    UI.with(|ui| ui.window.borrow().as_ref().map(|w| w.close()));
                });
            }
            RemoteSaveAction::ExitForUpdate => {
                self.finish_recovery();
                self.try_exit_for_update();
            }
        }
    }

    #[allow(deprecated)]
    fn present_remote_close_without_uploading_dialog(&self, action: RemoteSaveAction, detail: &str) {
        let Some(window) = UI.with(|ui| ui.window.borrow().clone()) else {
            return;
        };
        let lang = self.language;
        let dialog = gtk4::MessageDialog::new(
            Some(window.upcast_ref::<gtk4::Window>()),
            gtk4::DialogFlags::MODAL,
            gtk4::MessageType::Warning,
            gtk4::ButtonsType::None,
            "Could not upload changes to the remote device",
        );
        dialog.set_secondary_text(Some(detail));
        dialog.add_button(&tr(lang, "close.cancel"), gtk4::ResponseType::Cancel);
        dialog
            .add_button("Close without uploading", gtk4::ResponseType::Reject)
            .add_css_class("destructive-action");
        dialog.connect_response(move |dialog, response| {
            if response == gtk4::ResponseType::Reject {
                let action = action.clone();
                with_app_state_mut(move |st| st.complete_remote_close_action(action));
            } else if matches!(action, RemoteSaveAction::ExitForUpdate) {
                crate::update::cancel_armed_update();
            }
            dialog.close();
        });
        dialog.present();
    }

    fn finish_remote_save(&mut self, root: PathBuf, result: Result<Vec<String>, String>) {
        if !self.model.remote.as_ref().is_some_and(|r| r.sync.mirror.directory == root) {
            return;
        }
        self.model.apply_remote_push(&root, result.clone());
        let action = self.pending_remote_save.take();
        let problem = match result {
            Ok(conflicts) if conflicts.is_empty() => None,
            Ok(conflicts) => Some(crate::l10n::trn(self.language, "remote.build.conflicts", &[&conflicts.join(", ")])),
            Err(error) => Some(crate::l10n::trn(self.language, "remote.build.upload_failed", &[&error])),
        };
        if let Some(problem) = problem {
            let queued = self.queued_remote_save.take();
            UI.with(|ui| ui.window.borrow().as_ref().map(|w| w.set_sensitive(true)));
            self.toast(&problem);
            self.apply_live_settings();
            let close_action = queued
                .filter(|a| !matches!(a, RemoteSaveAction::Save | RemoteSaveAction::Build(_)))
                .or_else(|| action.filter(|a| !matches!(a, RemoteSaveAction::Save | RemoteSaveAction::Build(_))));
            if let Some(failed) = close_action {
                self.present_remote_close_without_uploading_dialog(failed, &problem);
            }
        } else if let Some(queued) = self.queued_remote_save.take() {
            // A close arriving during Save takes a fresh snapshot after that
            // transfer, so intervening edits cannot be lost on termination.
            self.begin_remote_save(queued);
        } else if let Some(action) = action {
            UI.with(|ui| ui.window.borrow().as_ref().map(|w| w.set_sensitive(true)));
            // The SSH pane polls only every 32 s; the upload just moved its status.
            if matches!(action, RemoteSaveAction::Save | RemoteSaveAction::Build(_)) {
                self.refresh_git();
            }
            match action {
                RemoteSaveAction::Build(_) => {
                    self.pending_remote_save = Some(action);
                    self.model.start_build(&self.store, self.language);
                    self.remote_save_building = self.model.is_building();
                    if !self.remote_save_building {
                        self.pending_remote_save = None;
                    }
                    self.restart_embedded_preview();
                    self.refresh_build_ui();
                }
                RemoteSaveAction::Save => {}
                other => self.complete_remote_close_action(other),
            }
        }
        self.refresh_save_sensitivity();
        self.refresh_remote_status();
    }

    /// The WindowTitle subtitle + remote conflict banner after any remote
    /// status or conflict change.
    pub fn refresh_remote_status(&self) {
        let subtitle = self.model.remote_status_text(self.language);
        UI.with(|ui| {
            if let Some(title) = ui.window_title.borrow().as_ref() {
                title.set_subtitle(&subtitle);
            }
        });
        self.refresh_remote_conflict_banner();
    }

    /// `remoteConflicts` section — one row per file changed both here and
    /// on the device; each row resolves that file either way on a worker.
    fn refresh_remote_conflict_banner(&self) {
        UI.with(|ui| {
            let banner_cell = ui.remote_conflict_banner.borrow();
            let Some(banner) = banner_cell.as_ref() else { return };
            let Some(remote) = self.model.remote.as_ref() else {
                banner.set_visible(false);
                return;
            };
            if let Some(title) = ui.remote_conflict_title.borrow().as_ref() {
                title.set_text(&crate::l10n::trn(
                    self.language,
                    "remote.conflict.title",
                    &[remote.device_name()],
                ));
            }
            if let Some(rows) = ui.remote_conflict_rows.borrow().as_ref() {
                while let Some(child) = rows.first_child() {
                    rows.remove(&child);
                }
                for path in &remote.conflicts {
                    let row = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
                    row.set_margin_start(24);
                    let name = gtk4::Label::new(Some(path));
                    name.set_xalign(0.0);
                    name.set_hexpand(true);
                    name.set_ellipsize(gtk4::pango::EllipsizeMode::Middle);
                    row.append(&name);
                    let take_remote = gtk4::Button::with_label(&tr(
                        self.language,
                        "remote.conflict.take_remote",
                    ));
                    take_remote.add_css_class("flat");
                    {
                        let path = path.clone();
                        take_remote.connect_clicked(move |_| {
                            if let Some(state) = STATE.with(|s| s.borrow().clone()) {
                                let mut st = state.borrow_mut();
                                st.model.resolve_remote_conflict(path.clone(), false);
                                st.refresh_remote_status();
                            }
                        });
                    }
                    row.append(&take_remote);
                    let keep_mine = gtk4::Button::with_label(&tr(
                        self.language,
                        "remote.conflict.keep_mine",
                    ));
                    keep_mine.add_css_class("flat");
                    {
                        let path = path.clone();
                        keep_mine.connect_clicked(move |_| {
                            if let Some(state) = STATE.with(|s| s.borrow().clone()) {
                                let mut st = state.borrow_mut();
                                st.model.resolve_remote_conflict(path.clone(), true);
                                st.refresh_remote_status();
                            }
                        });
                    }
                    row.append(&keep_mine);
                    rows.append(&row);
                }
            }
            banner.set_visible(!remote.conflicts.is_empty());
        });
    }

    // ── refresh: issues / log / build ──────────────────────────────────────

    pub fn refresh_issues(&mut self) {
        self.model.retire_stale_checker_issues();
        let key = view_key(&(
            self.language,
            issue_filter_mode(),
            &self.model.build_issues,
            &self.model.static_issues,
            &self.model.lint_issues,
            &self.model.grammar_issues,
        ));
        if self.rendered_issues_key.replace(key) == key { return; }
        self.refresh_issue_marks();
        let issues = self.filtered_issues();
        let lang = self.language;
        UI.with(|ui| {
            if let Some(list) = ui.issues_list.borrow().as_ref() {
                let mut rows: Vec<ListRow> = issues.iter()
                    .map(|issue| ListRow {
                        icon: Some(match issue.severity {
                            build_core::BuildIssueSeverity::Error => "dialog-error-symbolic",
                            build_core::BuildIssueSeverity::Warning => "dialog-warning-symbolic",
                        }),
                        detail: match (&issue.file, issue.line) {
                            (Some(f), Some(l)) => format!("{f}:{l}"),
                            (Some(f), None) => f.clone(),
                            _ => String::new(),
                        },
                        wrap: true,
                        enabled: issue.is_clickable(),
                        ..ListRow::text(&issue.message)
                    })
                    .collect();
                if rows.is_empty() {
                    rows.push(ListRow::empty(&tr(lang, "console.no_issues")));
                }
                set_rows(list, rows);
            }
        });
    }

    /// One gutter mark per issue in the active document, named after its
    /// index in `model.issues()` so the tooltip can read the message back.
    /// Gutter marks (their tooltip is the message) and a solid underline
    /// under each issue's word or line: red for errors, orange for warnings.
    /// The error tag is created last, so it wins where both apply.
    fn refresh_issue_marks(&self) {
        let Some(editor) = &self.editor else { return };
        let buffer = editor.buffer();
        let (start, end) = buffer.bounds();
        for (category, ..) in ISSUE_MARKS {
            buffer.remove_source_marks(&start, &end, Some(category));
        }
        let tags = [("pitex-issue-warning", (0.96, 0.55, 0.0)), ("pitex-issue-error", (0.86, 0.15, 0.15))].map(|(name, (r, g, b))| {
            let tag = buffer.tag_table().lookup(name).unwrap_or_else(|| {
                let tag = gtk4::TextTag::new(Some(name));
                tag.set_underline(gtk4::pango::Underline::Single);
                tag.set_underline_rgba(Some(&gdk::RGBA::new(r, g, b, 1.0)));
                buffer.tag_table().add(&tag);
                tag
            });
            buffer.remove_tag(&tag, &start, &end);
            tag
        });
        let active = self.model.document_snapshot.as_ref().map(|s| s.path.raw_value());
        for (index, issue) in self.model.issues().enumerate() {
            if issue.file.is_none() || issue.file.as_deref() != active {
                continue;
            }
            let Some(at) = issue.line.and_then(|line| buffer.iter_at_line(line as i32 - 1)) else { continue };
            let (category, tag) = match issue.severity {
                build_core::BuildIssueSeverity::Error => (ISSUE_MARKS[0].0, &tags[1]),
                build_core::BuildIssueSeverity::Warning => (ISSUE_MARKS[1].0, &tags[0]),
            };
            buffer.create_source_mark(Some(&format!("{ISSUE_MARK_PREFIX}{index}")), category, &at);
            let mut line_end = at;
            if !line_end.ends_line() {
                line_end.forward_to_line_end();
            }
            if let Some(range) = issue.underline_range(buffer.text(&at, &line_end, true).as_str()) {
                let from = at.offset() + range.start as i32;
                buffer.apply_tag(tag, &buffer.iter_at_offset(from), &buffer.iter_at_offset(from + range.len() as i32));
            }
        }
    }

    /// `GitIntegrationView` body — repopulates the pane from `model.git_*`.
    pub fn refresh_git_panel(&self) {
        if self.model.console_section != ConsoleSection::Git || !self.model.bottom_panel_visible { return; }
        let lang = self.language;
        let busy = self.model.git_busy;
        UI.with(|ui| {
            if let Some(stack) = ui.git_stack.borrow().as_ref() {
                stack.set_visible_child_name(if self.model.git_status.is_some() {
                    "repo"
                } else {
                    "empty"
                });
            }
            if let Some(spinner) = ui.git_busy_spinner.borrow().as_ref() {
                spinner.set_visible(busy);
                if busy {
                    spinner.start();
                } else {
                    spinner.stop();
                }
            }
            for handle in [
                ui.git_error_label.borrow().as_ref().cloned(),
                ui.git_empty_error_label.borrow().as_ref().cloned(),
            ]
            .into_iter()
            .flatten()
            {
                if let Some(error) = &self.model.git_error {
                    handle.set_label(error);
                    handle.set_visible(true);
                } else {
                    handle.set_visible(false);
                }
            }
            if let Some(model) = ui.git_changes_model.borrow().as_ref() {
                model.set_status(self.model.git_status.clone());
            }
            let Some(status) = self.model.git_status.as_ref() else { return; };
            if let Some(label) = ui.git_repo_name.borrow().as_ref() {
                label.set_label(&status.repo_name);
            }
            if let Some(label) = ui.git_ahead_behind.borrow().as_ref() {
                label.set_visible(status.ahead > 0 || status.behind > 0);
                label.set_label(&format!("↑{} ↓{}", status.ahead, status.behind));
            }
            if let Some(stash_box) = ui.git_stash_box.borrow().as_ref() {
                while let Some(child) = stash_box.first_child() {
                    stash_box.remove(&child);
                }
                let pop_ref = ui.git_stash_popover.borrow().clone();
                let push_btn = gtk4::Button::with_label(&tr(lang, "git.stash_push"));
                push_btn.add_css_class("flat");
                push_btn.set_sensitive(!busy);
                {
                    let pop_ref = pop_ref.clone();
                    push_btn.connect_clicked(move |_| {
                        if let Some(p) = &pop_ref { p.popdown(); }
                        with_app_state_mut(|s| s.git_stash_push());
                    });
                }
                stash_box.append(&push_btn);
                stash_box.append(&gtk4::Separator::new(gtk4::Orientation::Horizontal));
                if self.model.git_stashes.is_empty() {
                    let empty = gtk4::Label::new(Some(&tr(lang, "git.stash_empty")));
                    empty.add_css_class("dim-label");
                    empty.add_css_class("caption");
                    stash_box.append(&empty);
                } else {
                    for entry in &self.model.git_stashes {
                        let row = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
                        let title = gtk4::Label::new(Some(&format!("{}: {}", entry.reference, entry.message)));
                        title.set_xalign(0.0);
                        title.set_hexpand(true);
                        title.set_ellipsize(gtk4::pango::EllipsizeMode::End);
                        title.set_max_width_chars(32);
                        row.append(&title);
                        let pop_btn = gtk4::Button::with_label(&tr(lang, "git.stash_pop"));
                        pop_btn.add_css_class("flat");
                        pop_btn.set_sensitive(!busy);
                        {
                            let entry = entry.clone();
                            let pop_ref = pop_ref.clone();
                            pop_btn.connect_clicked(move |_| {
                                if let Some(p) = &pop_ref { p.popdown(); }
                                let entry = entry.clone();
                                with_app_state_mut(move |s| s.git_stash_pop(&entry));
                            });
                        }
                        row.append(&pop_btn);
                        let drop_btn = gtk4::Button::with_label(&tr(lang, "git.stash_drop"));
                        drop_btn.add_css_class("flat");
                        drop_btn.add_css_class("destructive-action");
                        drop_btn.set_sensitive(!busy);
                        {
                            let entry = entry.clone();
                            let pop_ref = pop_ref.clone();
                            drop_btn.connect_clicked(move |_| {
                                if let Some(p) = &pop_ref { p.popdown(); }
                                let entry = entry.clone();
                                with_app_state_mut(move |s| {
                                    s.git_pending_stash_drop = Some(entry);
                                    s.git_stash_drop_dialog();
                                });
                            });
                        }
                        row.append(&drop_btn);
                        stash_box.append(&row);
                    }
                }
            }
            // Branch dropdown — re-splice under the guard so the selected
            // notify does not read as a user branch switch. When HEAD is
            // detached (not in `git_branches`), prepend it so the selector
            // visibly shows detached state and selecting any real branch fires
            // a change notification (R6B-09).
            if let (Some(dd), Some(model)) = (
                ui.git_branch_dropdown.borrow().as_ref().cloned(),
                ui.git_branch_model.borrow().as_ref().cloned(),
            ) {
                self.git_branch_updating.set(true);
                let (strings, selected_idx) = branch_dropdown_items(&self.model.git_branches, &status.branch);
                if model.n_items() as usize != strings.len()
                    || strings
                        .iter()
                        .enumerate()
                        .any(|(i, branch)| model.string(i as u32).as_deref() != Some(*branch))
                {
                    model.splice(0, model.n_items(), &strings);
                }
                match selected_idx {
                    Some(idx) => dd.set_selected(idx as u32),
                    None => dd.set_selected(gtk4::INVALID_LIST_POSITION),
                }
                self.git_branch_updating.set(false);
            }
            if let Some(list) = ui.git_graph_list.borrow().as_ref() {
                // Expansion state lives outside `git_commits` — fold it
                // into the rendered fingerprint so a toggle/file-load
                // rebuilds the rows too.
                let expanded: std::collections::BTreeSet<String> =
                    self.model.git_expanded_commits.iter().cloned().collect();
                let busy: std::collections::BTreeSet<String> =
                    self.model.git_commit_files_busy.iter().cloned().collect();
                let loaded: std::collections::BTreeSet<String> =
                    self.model.git_commit_files.keys().cloned().collect();
                // Each row shows its commit's age: once a minute the ages
                // are updated in place, without rebuilding the rows (R9L-09).
                let minute = glib::real_time() / 60_000_000;
                let graph_state = (expanded, busy, loaded, minute);
                if *ui.git_rendered_commits.borrow() == self.model.git_commits
                    && list.first_child().is_some()
                {
                    let mut rendered = ui.git_rendered_graph_state.borrow_mut();
                    let (ref e, ref b, ref l, rendered_minute) = *rendered;
                    if (e, b, l) == (&graph_state.0, &graph_state.1, &graph_state.2) {
                        if rendered_minute != minute {
                            rendered.3 = minute;
                            let mut row = list.first_child();
                            for commit in &self.model.git_commits {
                                let Some(current) = row else { break };
                                crate::panes::refresh_git_commit_age(&current, commit);
                                row = current.next_sibling();
                            }
                        }
                        return;
                    }
                }
                *ui.git_rendered_commits.borrow_mut() = self.model.git_commits.clone();
                *ui.git_rendered_graph_state.borrow_mut() = graph_state;
                clear_list(list);
                if self.model.git_commits.is_empty() {
                    let row = gtk4::Label::new(Some(&tr(lang, "git.no_commits")));
                    row.add_css_class("dim-label");
                    row.set_margin_top(12);
                    list.append(&row);
                } else {
                    for commit in &self.model.git_commits {
                        list.append(&crate::panes::git_commit_row(
                            commit,
                            self.model.git_expanded_commits.contains(&commit.full_hash),
                            self.model
                                .git_commit_files
                                .get(&commit.full_hash)
                                .map(Vec::as_slice),
                            self.model.git_commit_files_busy.contains(&commit.full_hash),
                            lang,
                        ));
                    }
                }
            }
        });
        self.refresh_git_commit_button();
    }

    /// Commit button sensitivity — separate so the buffer `changed` hook
    /// does not rebuild the lists on every keystroke.
    pub(crate) fn refresh_git_commit_button(&self) {
        // Capture the draft snapshot when a commit or AI suggestion begins so
        // late completions never overwrite newer edits (R6B-07).
        if self.model.git_busy {
            let mut started = self.git_commit_started_message.borrow_mut();
            if started.is_none() {
                *started = Some((
                    self.model.git_commit_message.clone(),
                    self.model.git_commit_message_rev,
                ));
            }
        } else {
            *self.git_commit_started_message.borrow_mut() = None;
        }
        if self.model.git_suggest_busy {
            let mut started = self.git_suggest_started_message.borrow_mut();
            if started.is_none() {
                *started = Some((
                    self.model.git_commit_message.clone(),
                    self.model.git_commit_message_rev,
                ));
            }
        } else {
            *self.git_suggest_started_message.borrow_mut() = None;
        }
        UI.with(|ui| {
            let committable = self
                .model
                .git_status
                .as_ref()
                .is_some_and(|s| s.has_committable_changes());
            if let Some(button) = ui.git_commit_button.borrow().as_ref() {
                let empty_message = self.model.git_commit_message.trim().is_empty();
                button.set_sensitive(!empty_message && !self.model.git_busy && committable);
            }
            if let Some(button) = ui.git_suggest_button.borrow().as_ref() {
                button.set_sensitive(
                    !self.model.git_busy && !self.model.git_suggest_busy && committable,
                );
                if self.model.git_suggest_busy {
                    let spinner = gtk4::Spinner::new();
                    spinner.start();
                    button.set_child(Some(&spinner));
                } else {
                    button.set_label(&tr(LANG.get(), "git.suggest"));
                }
            }
        });
    }

    /// VSCode discard confirmation — `MessageDialog` (AlertDialog needs
    /// GTK 4.10); destructive styling on the Discard button.
    #[allow(deprecated)]
    pub fn git_discard_dialog(&mut self) {
        let Some(change) = self.git_pending_discard.clone() else {
            return;
        };
        self.git_pending_discard_snapshot = None;
        let snapshot_job = self.model.git_row_snapshot(&change);
        let lang = self.language;
        let window = UI.with(|ui| ui.window.borrow().clone());
        let key = if git_core::discard_deletes_file(&change) {
            "git.discard_confirm_untracked"
        } else {
            "git.discard_confirm"
        };
        let dialog = gtk4::MessageDialog::new(
            window.as_ref().map(|w| w.upcast_ref::<gtk4::Window>()),
            gtk4::DialogFlags::MODAL,
            gtk4::MessageType::Warning,
            gtk4::ButtonsType::None,
            &tr1(lang, key, &change.path),
        );
        dialog.add_button(&tr(lang, "git.cancel"), gtk4::ResponseType::Cancel);
        let discard = dialog.add_button(&tr(lang, "git.discard"), gtk4::ResponseType::Accept);
        discard.add_css_class("destructive-action");
        // Discard waits for the baseline so the prompt can never be confirmed
        // against a row that was not read yet.
        if let Some(job) = snapshot_job {
            discard.set_sensitive(false);
            glib::spawn_future_local(async move {
                if let Ok(snapshot) = gio::spawn_blocking(job).await {
                    with_app_state_mut(move |st| {
                        if st.git_pending_discard.as_ref() == Some(&change) {
                            st.git_pending_discard_snapshot = Some(snapshot);
                            discard.set_sensitive(true);
                        }
                    });
                }
            });
        }
        dialog.connect_response(|d, response| {
            if response == gtk4::ResponseType::Accept {
                with_app_state_mut(|st| {
                    if let Some(change) = st.git_pending_discard.take() {
                        let confirmed = st.git_pending_discard_snapshot.take();
                        st.git_discard(&change, confirmed);
                    }
                });
            } else {
                with_app_state_mut(|st| {
                    st.git_pending_discard = None;
                    st.git_pending_discard_snapshot = None;
                });
            }
            d.close();
        });
        dialog.present();
    }

    /// Drop Stash confirmation — consistent with `git_discard_dialog`.
    #[allow(deprecated)]
    pub fn git_stash_drop_dialog(&mut self) {
        let Some(entry) = self.git_pending_stash_drop.clone() else {
            return;
        };
        let lang = self.language;
        let window = UI.with(|ui| ui.window.borrow().clone());
        let label = if entry.message.is_empty() {
            entry.reference.clone()
        } else {
            format!("{}: {}", entry.reference, entry.message)
        };
        let dialog = gtk4::MessageDialog::new(
            window.as_ref().map(|w| w.upcast_ref::<gtk4::Window>()),
            gtk4::DialogFlags::MODAL,
            gtk4::MessageType::Warning,
            gtk4::ButtonsType::None,
            &tr1(lang, "git.stash_drop_confirm", &label),
        );
        dialog.add_button(&tr(lang, "git.cancel"), gtk4::ResponseType::Cancel);
        dialog
            .add_button(&tr(lang, "git.stash_drop"), gtk4::ResponseType::Accept)
            .add_css_class("destructive-action");
        dialog.connect_response(|d, response| {
            if response == gtk4::ResponseType::Accept {
                with_app_state_mut(|st| {
                    if let Some(entry) = st.git_pending_stash_drop.take() {
                        st.git_stash_drop(&entry);
                    }
                });
            } else {
                with_app_state_mut(|st| {
                    st.git_pending_stash_drop = None;
                });
            }
            d.close();
        });
        dialog.present();
    }

    /// New-branch prompt — `MessageDialog` with an entry in its message
    /// area (the compat story for `AlertDialog` + text field). `at` pins
    /// the branch's start point — the graph context menu's "New Branch…"
    /// branches off the selected commit (VSCode parity).
    #[allow(deprecated)]
    pub fn git_new_branch_dialog(&mut self, at: Option<String>) {
        let lang = self.language;
        let window = UI.with(|ui| ui.window.borrow().clone());
        let dialog = gtk4::MessageDialog::new(
            window.as_ref().map(|w| w.upcast_ref::<gtk4::Window>()),
            gtk4::DialogFlags::MODAL,
            gtk4::MessageType::Question,
            gtk4::ButtonsType::None,
            &tr(lang, "git.branch_new"),
        );
        let entry = gtk4::Entry::new();
        entry.set_placeholder_text(Some(&tr(lang, "git.branch_name")));
        entry.set_activates_default(true);
        dialog
            .message_area()
            .downcast::<gtk4::Box>()
            .unwrap()
            .append(&entry);
        dialog.add_button(&tr(lang, "git.cancel"), gtk4::ResponseType::Cancel);
        dialog
            .add_button(&tr(lang, "git.create"), gtk4::ResponseType::Accept)
            .add_css_class("suggested-action");
        dialog.set_default_response(gtk4::ResponseType::Accept);
        dialog.connect_response(move |d, response| {
            if response == gtk4::ResponseType::Accept {
                let name = entry.text().to_string();
                let at = at.clone();
                with_app_state_mut(move |st| st.git_create_branch(&name, at.as_deref()));
            }
            d.close();
        });
        dialog.present();
    }

    pub fn refresh_build_ui(&mut self) {
        let building = self.model.is_building();
        UI.with(|ui| {
            if let Some(b) = ui.build_button.borrow().as_ref() {
                b.set_icon_name(if building {
                    "media-playback-stop-symbolic"
                } else {
                    "media-playback-start-symbolic"
                });
                b.set_sensitive(building || self.model.build_unavailable_reason().is_none());
            }
            if let Some(b) = ui.header_build_button.borrow().as_ref() {
                b.set_icon_name(if building {
                    "media-playback-stop-symbolic"
                } else {
                    "media-playback-start-symbolic"
                });
                b.set_sensitive(building || self.model.build_unavailable_reason().is_none());
            }
            if let Some(t) = ui.live_toggle.borrow().as_ref() {
                let enabled = self.store.live_compile_enabled();
                if t.is_active() != enabled {
                    t.set_active(enabled);
                }
            }
            if let Some(label) = ui.build_status.borrow().as_ref() {
                label.set_text(&match &self.model.build_state {
                    WorkspaceBuildState::Building => tr(self.language, "build.running"),
                    WorkspaceBuildState::Succeeded { .. } => tr(self.language, "build.succeeded"),
                    WorkspaceBuildState::Failed(reason) => reason.clone(),
                    WorkspaceBuildState::Unavailable(reason) => reason.clone(),
                });
            }
            if let Some(view) = ui.build_log_view.borrow().as_ref() {
                // Borrowed: this runs every 50 ms during a build, and
                // cloning the whole log per tick was an O(log) copy.
                let placeholder;
                let filtered;
                let query = ui.build_log_filter.borrow().as_ref().map(|f| f.text().to_string()).unwrap_or_default();
                let text: &str = if self.model.build_log_text.is_empty() {
                    placeholder = tr(self.language, "build.log_empty");
                    &placeholder
                } else if !query.is_empty() {
                    filtered = crate::model::filter_build_log(&self.model.build_log_text, &query);
                    &filtered
                } else {
                    &self.model.build_log_text
                };
                let buffer = view.buffer();
                let mut previous = self.rendered_log.borrow_mut();
                if previous.as_str() != text {
                    if let Some(added) = text.strip_prefix(previous.as_str()) {
                        buffer.insert(&mut buffer.end_iter(), added);
                        previous.push_str(added);
                    } else {
                        buffer.set_text(text);
                        previous.clear();
                        previous.push_str(text);
                    }
                    let mut end = buffer.end_iter();
                    view.scroll_to_iter(&mut end, 0.0, false, 0.0, 1.0);
                }
            }
        });
        self.refresh_issues();
    }

    // ── refresh: PDF / synctex ─────────────────────────────────────────────

    pub fn refresh_pdf_ui(&mut self) {
        // The viewer renders the retained artifact — decoupled from the
        // latest run's status, so a failed/superseded live build never
        // blanks the last good PDF.
        let retained = self.model.retained_pdf.clone();
        // Viewport is preserved only while the workspace AND the resolved
        // source target are the same — a different main or a reopen
        // resets page/zoom/scroll even for byte-identical PDFs. Identity
        // is explicit: the model can swap target and artifact in one
        // mutation without an observable `retained == None` between.
        let identity = retained
            .as_ref()
            .map(|r| (self.workspace_epoch, r.source.clone()));
        match retained {
            Some(retained) => {
                if self.pdf_identity != identity {
                    self.pdf_page = 0;
                    self.pdf_auto_fit = Some(crate::pdf::PdfFit::Width);
                    self.pdf_history = Default::default();
                    self.pdf = None;
                    self.pdf_hash = 0;
                    self.pdf_identity = identity;
                    // A different target's raster must not linger as the
                    // placeholder for the new document, and its scroll
                    // offset must not carry over either.
                    self.reset_pdf_layout();
                    self.clear_pdf_page_widgets();
                    UI.with(|ui| {
                        if let Some(scroll) = ui.pdf_scroll.borrow().as_ref() {
                            for adj in [scroll.hadjustment(), scroll.vadjustment()] {
                                adj.set_value(adj.lower());
                            }
                        }
                    });
                }
                if self.pdf_hash != retained.hash {
                    self.clear_pdf_selection();
                    self.pdf = None;
                    self.pdf_hash = retained.hash;
                    self.rendered_pdf_key.set(0);
                    self.pdf_renderer.load(retained.hash, retained.pdf.clone());
                    // Same target: the old raster stays on screen until
                    // the new one is painted — no blank flash — and the
                    // user's page, zoom mode and scroll position carry
                    // over (the page is clamped in PdfLoaded if the
                    // document shrank).
                    self.clear_synctex_highlight();
                }
                UI.with(|ui| {
                    if let Some(p) = ui.pdf_empty.borrow().as_ref() {
                        p.set_visible(false);
                    }
                    for w in [
                        ui.pdf_scroll.borrow().as_ref().cloned().map(|w| w.upcast::<gtk4::Widget>()),
                        ui.pdf_toolbar.borrow().as_ref().cloned().map(|w| w.upcast::<gtk4::Widget>()),
                    ]
                    .into_iter()
                    .flatten()
                    {
                        w.set_visible(true);
                    }
                    if let Some(nav) = ui
                        .pdf_page_label
                        .borrow()
                        .as_ref()
                        .and_then(|l| l.ancestor(gtk4::FlowBox::static_type()))
                    {
                        nav.set_visible(true);
                    }
                    if let Some(name) = ui.pdf_name_label.borrow().as_ref() {
                        name.set_text(&self.preview_header_text());
                    }
                });
                self.render_pdf_page();
            }
            None => {
                self.clear_pdf_selection();
                if self.pdf_hash != 0 {
                    self.pdf = None;
                    self.pdf_hash = 0;
                    self.pdf_renderer.load(0, std::sync::Arc::from([]));
                }
                // No artifact on screen — viewport and identity reset so a
                // later document starts from page 1 fit-to-width.
                self.pdf_page = 0;
                self.pdf_auto_fit = Some(crate::pdf::PdfFit::Width);
                self.pdf_history = Default::default();
                self.pdf_identity = None;
                self.reset_pdf_layout();
                self.clear_pdf_page_widgets();
                UI.with(|ui| {
                    if let Some(p) = ui.pdf_empty.borrow().as_ref() {
                        p.set_visible(true);
                    }
                    if let Some(s) = ui.pdf_scroll.borrow().as_ref() {
                        s.set_visible(false);
                        for adj in [s.hadjustment(), s.vadjustment()] {
                            adj.set_value(adj.lower());
                        }
                    }
                    if let Some(t) = ui.pdf_toolbar.borrow().as_ref() {
                        t.set_visible(false);
                    }
                    if let Some(nav) = ui
                        .pdf_page_label
                        .borrow()
                        .as_ref()
                        .and_then(|l| l.ancestor(gtk4::FlowBox::static_type()))
                    {
                        nav.set_visible(false);
                    }
                });
            }
        }
        // Markdown documents swap the whole PDF column for the web preview;
        // the hidden PDF children keep their per-state visibility.
        let markdown_active = self.model.active_is_markdown();
        UI.with(|ui| {
            if let Some(pdf) = ui.pdf_column.borrow().as_ref() {
                pdf.set_visible(!markdown_active);
            }
            self.markdown.widget.set_visible(markdown_active);
        });
        self.refresh_synctex_status();
    }

    fn refresh_synctex_status(&self) {
        UI.with(|ui| {
            let (icon_name, detail) = match &self.model.synctex_state {
                WorkspaceSyncTeXState::Current => ("emblem-ok-symbolic", tr(self.language, "preview.synctex")),
                WorkspaceSyncTeXState::Stale(msg) => ("dialog-warning-symbolic", msg.clone()),
                WorkspaceSyncTeXState::Ambiguous(msg) => ("dialog-question-symbolic", msg.clone()),
                WorkspaceSyncTeXState::Unavailable(msg) => ("process-stop-symbolic", msg.clone()),
            };
            if let Some(icon) = ui.synctex_status_icon.borrow().as_ref() {
                icon.set_icon_name(Some(icon_name));
            }
            if let Some(label) = ui.synctex_status_label.borrow().as_ref() {
                label.set_text(&detail);
            }
        });
    }

    // ── refresh: markdown preview ──────────────────────────────────────────

    /// Per-edit hub for the Markdown preview — activation and saves render
    /// immediately, live-preview edits debounce ~150ms, live-off edits wait
    /// for the save. No-op while a non-Markdown document is active.
    fn schedule_markdown_render(&self) {
        let Some(url) = self.model.active_document_url.clone() else { return };
        if !WorkspaceModel::is_markdown(&url) {
            self.markdown.cancel_render();
            return;
        }
        let clean = self
            .model
            .document_snapshot
            .as_ref()
            .map(|s| s.save_state == DocumentSaveState::Clean)
            .unwrap_or(false);
        if self.markdown.rendered_url().as_ref() != Some(&url) || clean {
            self.markdown.cancel_render();
            self.render_markdown_now();
        } else if self.store.markdown_live_preview() {
            self.markdown.schedule_render();
        }
    }

    /// Push the current snapshot into the preview — the key dedupe inside
    /// `MarkdownPreview::render` keeps no-change calls cheap.
    pub fn render_markdown_now(&self) {
        let (Some(url), Some(snapshot)) = (
            self.model.active_document_url.as_ref(),
            self.model.document_snapshot.as_ref(),
        ) else {
            return;
        };
        if !WorkspaceModel::is_markdown(url) {
            return;
        }
        self.markdown.render(
            url,
            snapshot.revision,
            &snapshot.text,
            self.store.markdown_font_size(),
            self.markdown_dark(),
        );
    }

    /// `pitex.pref.markdown.theme` — "system" follows the app's effective
    /// appearance; light/dark pin the page.
    fn markdown_dark(&self) -> bool {
        crate::markdown_preview::markdown_preview_dark(
            self.store.markdown_theme(),
            self.appearance.resolved_dark.get(),
        )
    }

    /// Editor→preview scroll sync — rides the view's `vadjustment`, the
    /// same scroll observation the minimap uses. Loop-guarded on both ends.
    fn markdown_editor_scrolled(&self) {
        if !self.model.active_is_markdown()
            || !self.store.markdown_sync_scroll()
            || !self.model.inspector_visible
            || self.markdown.editor_scroll_suppressed()
        {
            return;
        }
        let Some(editor) = &self.editor else { return };
        let rect = editor.view().visible_rect();
        let (iter, _) = editor.view().line_at_y(rect.y());
        self.markdown.scroll_to_line(iter.line());
    }

    /// Preview→editor scroll sync — lands the reported source line at the
    /// top of the viewport; the programmatic scroll's vadjustment echo is
    /// muted via `begin_programmatic_editor_scroll`.
    pub fn scroll_editor_to_line(&self, line: f64) {
        if !self.model.active_is_markdown()
            || !self.store.markdown_sync_scroll()
            || !self.model.inspector_visible
        {
            return;
        }
        let Some(editor) = &self.editor else { return };
        let buffer = editor.buffer();
        if buffer.line_count() <= 0 {
            return;
        }
        self.markdown.begin_programmatic_editor_scroll();
        let line = (line.max(0.0) as i32).min(buffer.line_count() - 1);
        if let Some(mut iter) = buffer.iter_at_line(line) {
            editor.view().scroll_to_iter(&mut iter, 0.0, true, 0.0, 0.0);
        }
    }

    /// `preview_link_action` routing — the WebKit navigation policy hands
    /// every clicked URL here; only External/OpenFile ever reach the OS.
    pub fn open_preview_link(&self, uri: &str) {
        use crate::markdown_preview::PreviewLinkAction;
        match crate::markdown_preview::preview_link_action(uri) {
            PreviewLinkAction::External(uri) => self.open_external_uri(&uri),
            PreviewLinkAction::OpenFile(path) => self.open_external(&path),
            PreviewLinkAction::Refuse => {
                self.toast(&tr(self.language, "preview.markdown.blocked_link"));
            }
            PreviewLinkAction::Ignore => {}
        }
    }

    // ── refresh: assistant ─────────────────────────────────────────────────

    /// Every RPC event wakes the UI, so a streaming reply re-rendered its
    /// row (and re-hashed the transcript) per token. Renders now run at
    /// most every `TRANSCRIPT_RENDER_INTERVAL` — the macOS delta batching —
    /// and a throttled update schedules one deferred pass so the tail of a
    /// reply is never left unrendered.
    fn transcript_render_due(rendered_at: &Cell<std::time::Instant>, pending: &Cell<bool>) -> bool {
        let now = std::time::Instant::now();
        let next = rendered_at.get() + TRANSCRIPT_RENDER_INTERVAL;
        if now >= next {
            rendered_at.set(now);
            return true;
        }
        if !pending.replace(true) {
            schedule_transcript_render(next - now);
        }
        false
    }

    /// Palette bits assistant messages draw with (code highlighting, math ink).
    fn chat_theme(&self) -> crate::chat_view::ChatTheme {
        let prefs = self.store.prefs();
        let hex = |role| self.appearance.stored_hex(prefs, role);
        crate::chat_view::ChatTheme {
            dark: self.appearance.effective_dark(),
            commands: hex(AppearanceColorRole::Commands),
            comments: hex(AppearanceColorRole::Comments),
            braces: hex(AppearanceColorRole::Braces),
            environments: hex(AppearanceColorRole::Environments),
            math: hex(AppearanceColorRole::Math),
        }
    }

    pub fn refresh_assistant(&mut self) {
        self.ensure_agent();
        // A remote close shuts the agent down and refuses to create another
        // one. A transcript render scheduled before that close still runs.
        if self.agent.is_none() {
            return;
        }
        self.apply_pending_composer();
        self.sync_assistant_visibility();
        let lang = self.language;
        let root = self.model.project_url.clone();
        let chat_theme = self.chat_theme();
        let agent = self.agent.as_mut().unwrap();
        UI.with(|ui| {
            // Rebuild the transcript + pickers only when agent state or the
            // font size changed — the 40ms poll used to rebuild the whole
            // widget tree every tick.
            let font_size = self.store.ai_font_size();
            let font_changed = font_size != self.rendered_ai_font_size.get()
                || *self.rendered_chat_theme.borrow() != chat_theme;
            // A deferred pass (scheduled below) picks up whatever a
            // throttled streaming update left unrendered.
            let dirty = (agent.ui_revision != self.rendered_agent_revision.get() || font_changed)
                && Self::transcript_render_due(&self.transcript_rendered_at, &self.transcript_render_pending);
            if std::mem::take(&mut agent.history_requested) {
                if let Some(button) = ui.agent_history_button.borrow().clone() {
                    let sessions = agent.past_sessions.clone();
                    let active = agent.provider().to_string();
                    glib::idle_add_local_once(move || {
                        crate::panes::show_session_history(&button, sessions, active, lang);
                    });
                }
            }
            if dirty {
                self.rendered_agent_revision.set(agent.ui_revision);
                self.rendered_ai_font_size.set(font_size);
                *self.rendered_chat_theme.borrow_mut() = chat_theme.clone();
            }
            if dirty {
            if let Some(box_) = ui.transcript_box.borrow().as_ref() {
                if agent.transcript.is_empty() {
                    while let Some(child) = box_.first_child() { box_.remove(&child); }
                    self.rendered_transcript_keys.borrow_mut().clear();
                    let empty = adw::StatusPage::new();
                    empty.set_title(&tr(lang, "assistant.empty_headline"));
                    empty.set_icon_name(Some("starred-symbolic"));
                    empty.add_css_class("pitex-conv-title");
                    let detail = match &agent.connection {
                        crate::agent::Connection::Idle => {
                            tr(lang, "assistant.configure_hint")
                        }
                        crate::agent::Connection::PiMissing => tr(lang, "assistant.pi_missing"),
                        crate::agent::Connection::Connecting => tr(lang, "state.loading"),
                        crate::agent::Connection::Failed(message) => message.clone(),
                        _ => String::new(),
                    };
                    if !detail.is_empty() {
                        empty.set_description(Some(&detail));
                    }
                    // Install failures (offline, checksum) land in Failed; retry is one click.
                    if agent.connection == crate::agent::Connection::PiMissing
                        || (matches!(agent.connection, crate::agent::Connection::Failed(_))
                            && !crate::agent::app_local_runtime_installed())
                    {
                        let install = gtk4::Button::with_label(&tr(lang, "settings.ai.install_runtime"));
                        install.set_halign(gtk4::Align::Center);
                        install.add_css_class("pill");
                        install.set_widget_name("pitex.assistant.installRuntime");
                        install.connect_clicked(|button| {
                            button.set_sensitive(false);
                            install_agent_runtime(false);
                        });
                        empty.set_child(Some(&install));
                    }
                    box_.append(&empty);
                } else {
                    // Subagent calls nest under their card; finished turns fold their work.
                    let items = crate::turn_view::view_items(&agent.transcript, agent.is_running);
                    let menus = message_menus(agent, lang);
                    let keys: Vec<u64> = items.iter()
                        .map(|item| view_key(&(item, item_entries(item, &agent.transcript, &menus), font_size.to_bits(), &chat_theme)))
                        .collect();
                    let mut previous = self.rendered_transcript_keys.borrow_mut();
                    if previous.is_empty() {
                        while let Some(child) = box_.first_child() { box_.remove(&child); }
                    }
                    let mut child = box_.first_child();
                    for (i, item) in items.iter().enumerate() {
                        let next = child.as_ref().and_then(|row| row.next_sibling());
                        if previous.get(i) != keys.get(i) {
                            let row = item_widget(item, &agent.transcript, &menus, font_size, root.as_deref(), &chat_theme);
                            if let Some(old) = child.as_ref() {
                                box_.insert_child_after(&row, old.prev_sibling().as_ref());
                                box_.remove(old);
                            } else {
                                box_.append(&row);
                            }
                        }
                        child = next;
                    }
                    while let Some(row) = child {
                        child = row.next_sibling();
                        box_.remove(&row);
                    }
                    if *previous != keys {
                        ui.transcript_fresh.set(true);
                    }
                    *previous = keys;
                }
                // Scrolling follows from the adjustment's `changed` handler (`ScrollPin`).
                if agent.transcript.is_empty() {
                    ui.transcript_pin.set(Default::default());
                }
            }
            if let Some(label) = ui.agent_status_label.borrow().as_ref() {
                label.set_text(agent.status_message.as_deref().unwrap_or(""));
                label.set_visible(agent.status_message.is_some());
            }
            if let Some(label) = ui.agent_catalog_notes.borrow().as_ref() {
                let notes = agent.catalog_notes(lang).join("\n");
                // Resetting identical text would drop the user's selection.
                if label.text() != notes {
                    label.set_text(&notes);
                }
                label.set_visible(!notes.is_empty());
            }
            let menu = agent.catalog_menu(lang);
            let picker_key = view_key(&(
                menu.rows.iter().map(|row| row.label.as_str()).collect::<Vec<_>>(),
                &menu.selection,
                menu.accepts_picks,
                &agent.thinking_levels,
                &agent.thinking_level,
                agent.connection == crate::agent::Connection::Ready,
                lang,
                &agent.mode,
            ));
            if self.rendered_picker_key.replace(picker_key) != picker_key {
            if let Some(picker) = ui.agent_model_picker.borrow().as_ref() {
                let titles: Vec<String> = if menu.rows.is_empty() {
                    vec![tr(lang, "assistant.model_placeholder")]
                } else {
                    menu.rows.iter().map(|row| row.label.clone()).collect()
                };
                let list = gtk4::StringList::new(&titles.iter().map(String::as_str).collect::<Vec<_>>());
                picker.set_model(Some(&list));
                picker.set_sensitive(menu.accepts_picks);
                if let Some(selection) = menu.selection.as_ref() {
                    if let Some(idx) = menu.rows.iter().position(|row| row.id == *selection) {
                        picker.set_selected(idx as u32);
                    }
                } else {
                    picker.set_selected(gtk4::INVALID_LIST_POSITION);
                }
            }
            if let Some(picker) = ui.agent_reasoning_picker.borrow().as_ref() {
                let levels = &agent.thinking_levels;
                picker.set_visible(
                    agent.connection == crate::agent::Connection::Ready && !levels.is_empty(),
                );
                let list =
                    gtk4::StringList::new(&levels.iter().map(String::as_str).collect::<Vec<_>>());
                picker.set_model(Some(&list));
                picker.set_sensitive(levels.len() >= 2 && !agent.is_updating_model_settings);
                if let Some(idx) = levels.iter().position(|l| *l == agent.thinking_level) {
                    picker.set_selected(idx as u32);
                }
            }
            if let Some(picker) = ui.agent_mode_picker.borrow().as_ref() {
                // Shown only when the backend reports modes (Claude Code, Antigravity).
                let mode = agent.mode.as_ref().filter(|_| agent.connection == crate::agent::Connection::Ready);
                picker.set_visible(mode.is_some());
                if let Some(mode) = mode {
                    let titles: Vec<String> = mode.options.iter().map(|(id, label)| mode_label(lang, id, label)).collect();
                    picker.set_model(Some(&gtk4::StringList::new(&titles.iter().map(String::as_str).collect::<Vec<_>>())));
                    if let Some(idx) = mode.options.iter().position(|(id, _)| *id == mode.id) {
                        picker.set_selected(idx as u32);
                    }
                    // Edits apply without asking: tint the picker and say so.
                    if mode.auto_applies_edits() {
                        picker.add_css_class("pitex-mode-edits");
                        picker.set_tooltip_text(Some(&tr(lang, "assistant.mode.edits_auto_help")));
                    } else {
                        picker.remove_css_class("pitex-mode-edits");
                        picker.set_tooltip_text(Some(&tr(lang, "assistant.mode.help")));
                    }
                }
            }
            }
            if font_changed {
                let mut slot = ui.agent_composer_font.borrow_mut();
                if slot.is_none() {
                    let p = gtk4::CssProvider::new();
                    if let Some(display) = gtk4::gdk::Display::default() {
                        gtk4::style_context_add_provider_for_display(
                            &display,
                            &p,
                            gtk4::STYLE_PROVIDER_PRIORITY_APPLICATION,
                        );
                    }
                    *slot = Some(p);
                }
                if let Some(provider) = slot.as_ref() {
                    provider.load_from_data(&format!(
                        ".pitex-conv-font {{ font-size: {font_size}pt; }} \
                         .pitex-conv-title .title-1 {{ font-size: {font_size}pt; }}"
                    ));
                }
            }
            } // if dirty
            if let Some(t) = ui.agent_attach_toggle.borrow().as_ref() {
                if t.is_active() != agent.attach_active_document {
                    t.set_active(agent.attach_active_document);
                }
            }
            // Context meter: pushed usage_update, else the stats pull (pi).
            if let Some(button) = ui.agent_meter.borrow().as_ref() {
                let meter = agent.context_meter();
                button.set_visible(meter.is_some());
                if let Some(meter) = meter {
                    if let Some(label) = ui.agent_usage_label.borrow().as_ref() {
                        label.set_text(&meter.label());
                    }
                    if let Some(bar) = ui.agent_meter_bar.borrow().as_ref() {
                        bar.set_value(meter.percent);
                        for (band, class) in [
                            (crate::turn_state::MeterBand::Warning, "pitex-meter-warning"),
                            (crate::turn_state::MeterBand::Danger, "pitex-meter-danger"),
                        ] {
                            if meter.band() == band { bar.add_css_class(class) } else { bar.remove_css_class(class) }
                        }
                    }
                    let percent = (meter.percent.round() as u64).to_string();
                    button.update_property(&[gtk4::accessible::Property::Label(&crate::l10n::tr1(lang, "assistant.context.a11y", &percent))]);
                    button.set_tooltip_text(Some(&crate::l10n::tr1(lang, "assistant.context.a11y", &percent)));
                    if let Some(details) = ui.agent_meter_details.borrow().as_ref() {
                        let text = usage_details(lang, &meter, &agent.usage, agent.session_stats.as_ref());
                        if details.text() != text {
                            details.set_text(&text);
                        }
                    }
                }
            }
            // Stays beside Stop while a turn runs: a click then queues the draft.
            if let Some(b) = ui.agent_send_button.borrow().as_ref() {
                b.set_visible(true);
                b.set_sensitive(!agent.is_branching());
            }
            if let Some(b) = ui.agent_stop_button.borrow().as_ref() {
                b.set_visible(agent.is_running);
            }
            // Outside the transcript throttle so a streaming burst cannot
            // hide an approval that arrived in the same poll.
            if let Some(box_) = ui.agent_approval_box.borrow().as_ref() {
                let mut shown = ui.agent_approval_shown.borrow_mut();
                if *shown != agent.pending_approval {
                    while let Some(child) = box_.first_child() {
                        box_.remove(&child);
                    }
                    if let Some(pending) = &agent.pending_approval {
                        let font_size = self.store.ai_font_size();
                        box_.append(&approval_card(pending, font_size, root.as_deref(), &chat_theme));
                    }
                    *shown = agent.pending_approval.clone();
                    ui.agent_rewind_shown.replace(None);
                }
                // The rewind confirmation takes the slot when no approval waits.
                let offer = agent.rewind_offer.clone().filter(|_| shown.is_none()).map(|offer| (offer, agent.is_running));
                let mut rewind_shown = ui.agent_rewind_shown.borrow_mut();
                if *rewind_shown != offer {
                    if shown.is_none() {
                        while let Some(child) = box_.first_child() {
                            box_.remove(&child);
                        }
                    }
                    if let Some((offer, running)) = &offer {
                        box_.append(&rewind_card(offer, *running, root.as_deref(), self.store.ai_font_size()));
                    }
                    *rewind_shown = offer;
                }
                box_.set_visible(shown.is_some() || rewind_shown.is_some());
            }
            if let Some(box_) = ui.agent_queue_box.borrow().as_ref() {
                let expanded = ui.agent_queue_expanded.get();
                let key = view_key(&(&agent.queue.items, agent.is_running, agent.capabilities, agent.pending_approval.is_some(), expanded, lang));
                if ui.agent_queue_shown.replace(key) != key {
                    fill_queue(box_, agent, expanded, lang);
                }
                box_.set_visible(!agent.queue.items.is_empty());
            }
            if let Some(box_) = ui.agent_images_box.borrow().as_ref() {
                let key = view_key(&(&agent.draft_images, lang));
                if ui.agent_images_shown.replace(key) != key {
                    fill_image_chips(box_, &agent.draft_images, lang);
                }
                box_.set_visible(!agent.draft_images.is_empty());
            }
            if let Some(button) = ui.agent_attach_button.borrow().as_ref() {
                let help = if agent.capabilities.images { "assistant.attach_help" } else { "assistant.image.not_supported_backend" };
                button.set_tooltip_text(Some(&tr(lang, help)));
                button.update_property(&[gtk4::accessible::Property::Description(&tr(lang, help))]);
            }
            if let Some(expander) = ui.agent_todos.borrow().as_ref() {
                let font_size = self.store.ai_font_size();
                let mut shown = ui.agent_todos_shown.borrow_mut();
                if shown.0 != agent.todos || shown.1 != agent.is_running || shown.2 != font_size.to_bits() {
                    fill_todo_checklist(expander, &agent.todos, agent.is_running, font_size, lang);
                    *shown = (agent.todos.clone(), agent.is_running, font_size.to_bits());
                }
                expander.set_visible(!shown.0.is_empty());
            }
        });
        self.refresh_selection_chip();
    }

    pub fn refresh_selection_chip(&mut self) {
        let attachment = self
            .agent
            .as_ref()
            .and_then(|a| a.selection_attachment.clone());
        UI.with(|ui| {
            if let (Some(chip), Some(label)) = (
                ui.selection_chip.borrow().as_ref(),
                ui.selection_chip_label.borrow().as_ref(),
            ) {
                if let Some(a) = attachment {
                    let file = a.path.rsplit('/').next().unwrap_or(&a.path);
                    let text = if a.start_line == a.end_line {
                        format!("{file}:{}", a.start_line)
                    } else {
                        format!("{file}:{}–{}", a.start_line, a.end_line)
                    };
                    label.set_text(&text);
                    chip.set_visible(true);
                } else {
                    chip.set_visible(false);
                }
            }
        });
    }
    /// Drain the agent's event receiver + check for unexpected exit.
    fn poll_agent(&mut self) {
        self.ensure_agent();
        let agent = self.agent.as_mut().unwrap();
        agent.poll_toolchain();
        agent.poll_catalog_probes();
        while let Some(event) = agent.poll_event() {
            agent.handle(&event);
        }
        if agent.poll_exit() {
            agent.process_did_exit();
        }
        if self.agent_activity_pending.replace(false) {
            self.model.refresh_after_agent_activity();
            self.refresh_editor_from_session();
            self.refresh_after_document_change();
        }
        if self.agent.as_ref().is_some_and(|a| a.drain_pending()) {
            self.publish_session_snapshot();
            *self.context_cell.borrow_mut() = self.model.agent_context();
            *self.persist_result.borrow_mut() = Some(self.model.persist_dirty_sessions());
            if let Some(agent) = self.agent.as_mut() {
                agent.flush_pending_drain();
            }
        }
        self.refresh_assistant();
    }

    /// The completion coordinator's event handler — toolchain await, event
    /// drain and exit detection, all interior-mutated so `&self` suffices.
    /// Footer notice: visible while the AI completion setting is on but the
    /// coordinator stopped, with the reason as its tooltip.
    fn update_completion_notice(&self, notice: &gtk4::Label) {
        let reason = self
            .completion
            .unavailable()
            .filter(|_| self.store.ai_autocompletion())
            .map(|reason| match reason {
                crate::ghost_completion::CompletionUnavailable::Missing => {
                    tr(self.language, "editor.inline_completion_missing")
                }
                crate::ghost_completion::CompletionUnavailable::Failed(error) => {
                    tr1(self.language, "editor.inline_completion_failed", &error)
                }
            });
        notice.set_tooltip_text(reason.as_deref());
        notice.set_visible(reason.is_some());
    }

    fn poll_completion(&self) {
        let completion = self.completion.clone();
        let before = completion.unavailable();
        completion.poll_toolchain();
        while let Some(event) = completion.poll_event() {
            completion.handle(&event);
        }
        if completion.poll_exit() {
            completion.process_did_exit();
        }
        if completion.unavailable() != before {
            UI.with(|ui| {
                if let Some(notice) = ui.footer_completion_notice.borrow().as_ref() {
                    self.update_completion_notice(notice);
                }
            });
        }
    }

    // ── watchers ───────────────────────────────────────────────────────────

    /// `FileSystemWatcher` — monitor every project file, coalesced 0.35s.
    /// `run_file_op` does it when a running file operation ends.
    pub(crate) fn install_watchers(&mut self) {
        if self.file_op_running() {
            return;
        }
        self.watchers.clear();
        for url in &self.model.project_files {
            let file = gio::File::for_path(url);
            let Ok(monitor) = file.monitor_file(gio::FileMonitorFlags::NONE, gio::Cancellable::NONE)
            else {
                continue;
            };
            let path = url.clone();
            monitor.connect_changed(move |_, _, _, event| {
                if !matches!(
                    event,
                    gio::FileMonitorEvent::Changed
                        | gio::FileMonitorEvent::ChangesDoneHint
                        | gio::FileMonitorEvent::Created
                        | gio::FileMonitorEvent::Deleted
                ) {
                    return;
                }
                let path = path.clone();
                with_app_state_mut(move |st| {
                    let origin = st.callback_origin();
                    let mut pending = st.disk_pending.borrow_mut();
                    pending.0.insert(path);
                    if let Some(old) = pending.1.take() {
                        old.remove();
                    }
                    pending.1 = Some(glib::timeout_add_local_once(Duration::from_millis(350), move || {
                        with_app_state_mut(move |st| {
                            let paths = {
                                let mut pending = st.disk_pending.borrow_mut();
                                pending.1 = None;
                                std::mem::take(&mut pending.0)
                            };
                            // The watched project closed (or was reopened) meanwhile.
                            if st.origin_workspace_is_open(&origin) {
                                st.apply_disk_changes(&paths);
                            }
                        });
                    }));
                });
            });
            self.watchers.push(monitor);
        }
    }

    /// Adopts files changed on disk, then refreshes the structure and the UI
    /// once for all of them.
    pub(crate) fn apply_disk_changes(&mut self, paths: &HashSet<PathBuf>) {
        for path in paths {
            self.model.process_disk_change(path);
        }
        // An unopened \input or .bib has no session to adopt the change.
        if paths.iter().any(|p| WorkspaceModel::is_source_file(p)) {
            self.model.refresh_structure();
        }
        if self.model.active_document_url.as_ref().is_some_and(|a| paths.contains(a)) {
            self.refresh_editor_from_session();
        }
        self.refresh_after_document_change();
        // TeX may have read them (an unopened \input, a figure, a .bib): the
        // helper rescans what it read.
        for path in paths {
            self.model.request_embedded_refresh_for_disk_change(path, &self.store);
        }
        self.arm_embedded_timer();
    }

    /// Watch the pi agent dir: edits to `auth.json`, `models.json`, or
    /// `settings.json` (Settings → AI, `pi /login`, a text editor) restart
    /// the agent so the new provider config applies without an app restart.
    /// Coalesced ~500ms like the project-file watchers.
    fn install_agent_config_watch(&mut self) {
        let dir = crate::agent::pi_paths::agent_directory();
        if std::fs::create_dir_all(&dir).is_err() {
            return;
        }
        let file = gio::File::for_path(&dir);
        let Ok(monitor) =
            file.monitor_directory(gio::FileMonitorFlags::NONE, gio::Cancellable::NONE)
        else {
            return;
        };
        monitor.connect_changed(move |_, file, _, event| {
            if !matches!(
                event,
                gio::FileMonitorEvent::Changed
                    | gio::FileMonitorEvent::ChangesDoneHint
                    | gio::FileMonitorEvent::Created
                    | gio::FileMonitorEvent::Deleted
                    | gio::FileMonitorEvent::Moved
            ) {
                return;
            }
            let name = file
                .basename()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default();
            if !matches!(name.as_str(), "auth.json" | "models.json" | "settings.json") {
                return;
            }
            with_app_state_mut(|st| {
                let generation = st.agent_config_generation.get() + 1;
                st.agent_config_generation.set(generation);
                glib::timeout_add_local_once(Duration::from_millis(500), move || {
                    with_app_state_mut(move |st| {
                        if st.agent_config_generation.get() != generation {
                            return;
                        }
                        st.ensure_agent();
                        if let Some(agent) = st.agent.as_mut() {
                            agent.restart_when_idle();
                        }
                        st.refresh_assistant();
                    });
                });
            });
        });
        self.agent_config_monitor = Some(monitor);
    }

    // ── workspace message dispatch ─────────────────────────────────────────

    fn dispatch(&mut self, message: WorkspaceMessage) {
        match message {
            WorkspaceMessage::OpenFinished { generation, result } => match self.model.finish_open(generation, result) {
                None => {}
                Some(Ok(opened)) => {
                    let session = opened.session.clone();
                    self.workspace_epoch = self.workspace_epoch.wrapping_add(1);
                    self.model.apply_open(&mut self.store, opened);
                    self.sync_build_entries();
                    self.attach_session(session);
                    self.install_watchers();
                    self.refresh_phase();
                    self.refresh_remote_status();
                    if self.store.preview_in_separate_window() {
                        crate::panes::detach_preview(self.language);
                    }
                    self.refresh_git();
                    self.arm_embedded_timer();
                    self.continue_restore();
                    let pending = std::mem::take(&mut self.pending_routed_opens);
                    if !pending.is_empty() {
                        self.open_routed_batch(pending);
                    }
                }
                Some(Err(e)) => {
                    // `open()`'s catch runs `await close()` — including the
                    // agent shutdown — before surfacing the failure.
                    self.shutdown_agent();
                    let message = match e {
                        crate::model::OpenFailure::Error(message) => message,
                        crate::model::OpenFailure::RemoteOpen { device, error } => {
                            crate::l10n::trn(
                                self.language,
                                "remote.error.open",
                                &[&device, &error],
                            )
                        }
                    };
                    self.model.open_failed(message);
                    self.refresh_phase();
                    let pending = std::mem::take(&mut self.pending_routed_opens);
                    if !pending.is_empty() {
                        self.open_routed_batch(pending);
                    }
                }
            },
            WorkspaceMessage::ActivateFinished { generation, root, result } => {
                match self.model.finish_activate(generation, root, result) {
                    None => {}
                    Some(Ok(session)) => {
                        if let Some(pending) = &self.pending_split_focus {
                            if self.model.is_active_document(&pending.target)
                                && self.editor_split.as_ref().is_some_and(|s| {
                                    crate::model::standardize(s.other.clone()) == pending.target
                                })
                            {
                                let outgoing = pending.outgoing.clone();
                                self.editor_split = self.editor_split.take().map(|s| s.swapped(&outgoing));
                            }
                        }
                        self.attach_session(session);
                        self.refresh_after_document_change();
                        self.arm_embedded_timer();
                        // A clean open changed the all-open-source identity.
                        self.model.request_embedded_refresh(&self.store);
                        self.model.request_embedded_restart(&self.store);
                        self.arm_embedded_timer();
                        self.continue_restore();
                    }
                    // `activateDocument`'s catch publishes `.failed` — the
                    // workspace never went through a loading phase first.
                    Some(Err(e)) => {
                        self.cancel_pending_split_focus();
                        if self.model.project_url.is_some() {
                            self.toast(&e);
                        } else {
                            self.model.phase = crate::model::WorkspacePhase::Failed(e);
                            self.refresh_phase();
                        }
                        self.continue_restore();
                    }
                }
            }
            WorkspaceMessage::PdfLoaded { hash, info } => {
                if self.pdf_hash == hash {
                    // Clamp the preserved page when the new document is
                    // shorter — a live rebuild can drop pages.
                    if let Some(info) = &info {
                        let last = info.page_count().saturating_sub(1);
                        if self.pdf_page > last {
                            self.pdf_page = last;
                        }
                    }
                    self.pdf = info;
                    self.rendered_pdf_key.set(0);
                    self.render_pdf_page();
                    // A rebuild moves the hits; search the new document again.
                    self.refresh_pdf_find();
                    self.refresh_pdf_sidebar();
                }
            }
            WorkspaceMessage::PdfPageLinks { hash, page, links } => {
                if self.pdf_hash == hash {
                    if let Some(info) = &mut self.pdf {
                        info.set_links(page, links);
                    }
                }
            }
            WorkspaceMessage::PdfFound { id, matches } => {
                if id == self.pdf_find_id {
                    self.pdf_find_pending = false;
                    if self.pdf_find_reveal {
                        let from = self.pdf_page;
                        self.pdf_match = matches.iter().position(|m| m.page >= from).or((!matches.is_empty()).then_some(0));
                        self.pdf_matches = matches;
                        self.show_pdf_match();
                    } else {
                        self.pdf_match = self.pdf_match.filter(|_| !matches.is_empty()).map(|i| i.min(matches.len() - 1));
                        self.pdf_matches = matches;
                        self.update_pdf_find_status();
                    }
                }
            }
            WorkspaceMessage::PdfRendered { key, raster } => {
                if let Some(page) = self.pdf_thumb_keys.borrow().iter().position(|candidate| *candidate == key) {
                    UI.with(|ui| {
                        if let Some(picture) = ui.pdf_thumb_pictures.borrow().get(page) {
                            let texture = crate::pdf::texture_from_pixels(raster.pixels.clone(), raster.width, raster.height, raster.stride);
                            picture.set_paintable(Some(&texture));
                        }
                    });
                    return;
                }
                let page = self.pdf_page_keys.borrow().iter().position(|candidate| *candidate == key);
                if let Some(page) = page {
                    if page < self.pdf_page_shown.borrow().len() {
                        self.pdf_page_shown.borrow_mut()[page] = key;
                    }
                    if page == self.pdf_page {
                        self.displayed_pdf_key.set(key);
                    }
                    UI.with(|ui| {
                        if let Some(picture) = ui.pdf_page_pictures.borrow().get(page) {
                            let texture = crate::pdf::texture_from_pixels(
                                raster.pixels, raster.width, raster.height, raster.stride,
                            );
                            picture.set_paintable(Some(&texture));
                            let mut pinned = self.pdf_pinned_pages.borrow_mut();
                            if !pinned.contains(&page) {
                                pinned.push(page);
                            }
                        }
                    });
                    if let Some((highlight_page, x, y, w, h)) = self.pending_pdf_highlight {
                        let target = (highlight_page.max(1) - 1) as usize;
                        if target == page {
                            self.pending_pdf_highlight = None;
                            glib::idle_add_local_once(move || STATE.with(|slot| {
                                if let Some(state) = slot.borrow().as_ref() {
                                    let mut state = state.borrow_mut();
                                    if state.pdf_page_is_shown(page) {
                                        state.show_synctex_highlight(highlight_page, x, y, w, h);
                                    }
                                }
                            }));
                        }
                    }
                }
            }
            WorkspaceMessage::PdfSelected { key, id, selection } => {
                let expected = self.pdf_page_keys.borrow().get(self.pdf_selection_page).copied();
                if id == self.pdf_selection_id && expected == Some(key) {
                    self.pdf_selection = selection;
                    UI.with(|ui| {
                        for area in ui.pdf_page_selections.borrow().iter() {
                            if !self.pdf_selection.text.is_empty() {
                                area.display().primary_clipboard().set_text(&self.pdf_selection.text);
                            }
                            area.queue_draw();
                        }
                    });
                }
            }
            WorkspaceMessage::BuildEvent { build, event } => {
                self.model.apply_build_event(&build, event);
                if !self.build_ui_pending.replace(true) {
                    glib::timeout_add_local_once(Duration::from_millis(50), || {
                        STATE.with(|slot| {
                            if let Some(state) = slot.borrow().as_ref() {
                                let mut s = state.borrow_mut();
                                s.build_ui_pending.set(false);
                                s.refresh_build_ui();
                            }
                        });
                    });
                }
            }
            WorkspaceMessage::BuildFinished {
                build,
                outcome,
                output_pdf,
            } => {
                // The scheduler's completion gate must see the CURRENT
                // IME state — a pending edit may not dispatch while the
                // user is composing.
                self.model.live_composing.set(
                    self.editor
                        .as_ref()
                        .map(|e| e.has_marked_text())
                        .unwrap_or(false),
                );
                self.model.apply_build_finished(
                    build,
                    outcome,
                    &output_pdf,
                    &self.store,
                    self.language,
                );
                self.refresh_build_ui();
                self.refresh_pdf_ui();
                self.restart_embedded_preview();
                self.finish_remote_build_wait();
                // Disk edits made during the build upload now.
                self.model.push_remote();
                // A completed run may leave a newer pending edit waiting
                // for its deadline.
                self.arm_live_timer();
            }
            WorkspaceMessage::ForwardResult {
                request,
                root,
                pdf,
                result,
            } => {
                self.model.apply_forward_result(request, root, pdf, result);
                let highlight = self.highlight_cell.borrow_mut().take();
                if let Some((page, x, y, w, h)) = highlight {
                    self.show_synctex_highlight(page, x, y, w, h);
                }
                self.refresh_synctex_status();
            }
            WorkspaceMessage::InverseResult {
                request,
                root,
                pdf,
                result,
            } => {
                if let Some(tx) = self.tx.clone() {
                    self.model.apply_inverse_result(request, root, pdf, result, tx);
                }
                // `jumpTo(..., highlight: settings.inverseSyncHighlight)` —
                // same-file inverse navigation lands here; a cross-file jump
                // arrives through `drain_side_effects` after activation.
                let jump = self.jump_cell.borrow_mut().take();
                if let Some((line, col)) = jump {
                    let highlight = self.store.inverse_sync_highlight();
                    self.jump_to(line, col, highlight);
                }
                self.refresh_synctex_status();
            }
            WorkspaceMessage::BindingRefreshed {
                id,
                root,
                pdf,
                result,
            } => {
                // A post-build jump starts here, from the caret.
                self.sync_editor_selection();
                self.model.apply_binding_refreshed(id, root, pdf, result);
                self.refresh_synctex_status();
            }
            WorkspaceMessage::DiskChanged(path) => {
                self.apply_disk_changes(&HashSet::from([path]));
                // External edits also move git status — refresh keeps the
                // panel live like VSCode's filesystem watcher.
                self.refresh_git();
            }
            WorkspaceMessage::SaveFinished { path, result } => {
                self.model.apply_save_finished(&path, result);
                self.record_recovery();
                self.refresh_after_document_change();
                self.refresh_git();
                // Saved buffers stop overriding the helper's disk view.
                self.model.request_embedded_refresh(&self.store);
                self.arm_embedded_timer();
            }
            WorkspaceMessage::AgentActivityFinished => {
                self.model.refresh_after_agent_activity();
                self.refresh_editor_from_session();
                self.refresh_after_document_change();
                self.arm_embedded_timer();

            }
            WorkspaceMessage::AgentFilesScanned { root, scan } => {
                if scan.is_some_and(|scan| self.model.apply_agent_files_scan(&root, scan)) {
                    self.model.refresh_structure();
                    self.install_watchers();
                    self.refresh_sidebar();
                }
            }
            WorkspaceMessage::RemoteSaveFinished { root, result } => {
                self.finish_remote_save(root, result);
            }
            WorkspaceMessage::RemotePushFinished { root, result } => {
                if let Err(error) = &result {
                    self.toast(&trn(self.language, "remote.build.upload_failed", &[error]));
                }
                self.model.apply_remote_push(&root, result);
                self.refresh_remote_status();
            }
            WorkspaceMessage::RemoteCleanFailed { root, problem } => {
                if self.model.remote.as_ref().is_some_and(|r| r.sync.mirror.directory == root) {
                    self.model.terminal_feed(format!("\u{1b}[33mcould not clean on the device: {problem}\u{1b}[0m\r\n"));
                }
            }
            WorkspaceMessage::RemotePullFinished { root, result } => {
                if self.model.apply_remote_pull(&root, result) {
                    // `pullRemote` — adopt the downloaded bytes like a disk
                    // change in every open session.
                    self.model.refresh_after_agent_activity();
                    self.install_watchers();
                    self.refresh_editor_from_session();
                    self.refresh_after_document_change();
                    self.arm_embedded_timer();
                }
                self.refresh_remote_status();
            }
            WorkspaceMessage::RemoteResolveFinished {
                root,
                keep_local,
                result,
            } => {
                if self.model.apply_remote_resolve(&root, keep_local, result) {
                    self.model.refresh_after_agent_activity();
                    self.install_watchers();
                    self.refresh_editor_from_session();
                    self.refresh_after_document_change();
                    self.arm_embedded_timer();
                }
                self.refresh_remote_status();
            }
            WorkspaceMessage::RemoteBuildPrepFailed { build, problem } => {
                // `prepareRemoteBuild` — the run ends before the executor
                // ran. Error publication lives in the model (a live
                // failure never steals the console); here only the IME
                // state is current so the completion gate is right.
                self.model.live_composing.set(
                    self.editor
                        .as_ref()
                        .map(|e| e.has_marked_text())
                        .unwrap_or(false),
                );
                self.model.apply_build_finished(
                    build,
                    Err(problem),
                    "",
                    &self.store,
                    self.language,
                );
                self.refresh_build_ui();
                self.refresh_console_visibility();
                self.finish_remote_build_wait();
                self.arm_live_timer();
            }
            WorkspaceMessage::GitRefreshed { context, request, result } => {
                if request != self.model.git_refresh_seq.get() { return; }
                if context != self.model.git_context() {
                    self.model.git_refresh_pending.set(false);
                    self.refresh_git();
                    return;
                }
                let history_changed = matches!(&result, Ok(Some(refresh)) if refresh.commits.is_some());
                if self.model.apply_git_refreshed(&result) {
                    // Repo state cleared — an open diff refers to a repo
                    // that may be gone (`clearGitHistoryState`).
                    self.refresh_git_diff();
                }
                self.refresh_git_panel();
                if self.model.git_status.is_some() {
                    self.model.refresh_active_git_head_if_changed(history_changed);
                } else {
                    self.model.git_head_text = None;
                    self.model.git_head_doc = None;
                    self.refresh_git_gutter_marks();
                }
            }
            WorkspaceMessage::GitHeadLoaded { path, request, text } => {
                if self.model.apply_git_head_loaded(path, request, text) {
                    self.refresh_git_gutter_marks();
                }
            }
            WorkspaceMessage::GitGutterDiffComputed { generation, marks } => {
                self.apply_git_gutter_marks(generation, marks);
            }
            WorkspaceMessage::GitBlameLoaded { path, request, text } => {
                if self.model.apply_git_blame_loaded(path, request, text) {
                    self.refresh_blame_footer();
                }
            }
            WorkspaceMessage::GitOpFinished {
                context,
                error,
                clear_commit,
            } => {
                if context != self.model.git_context() { return; }
                let started = self.git_commit_started_message.borrow_mut().take();
                self.model.git_busy = false;
                self.model.git_error = error;
                let draft_unchanged = started.as_ref().is_none_or(|(msg, rev)| {
                    *msg == self.model.git_commit_message && *rev == self.model.git_commit_message_rev
                });
                if clear_commit && self.model.git_error.is_none() && draft_unchanged {
                    self.model.set_git_commit_message(String::new());
                    UI.with(|ui| {
                        if let Some(view) = ui.git_commit_view.borrow().as_ref() {
                            view.buffer().set_text("");
                        }
                    });
                }
                if self.model.git_error.is_none() && self.model.remote.is_none() {
                    self.model.rescan_project();
                    self.install_watchers();
                    self.model.refresh_after_agent_activity();
                    self.refresh_editor_from_session();
                    self.refresh_after_document_change();
                }
                // Post-op refresh — the panel rebuilds when GitRefreshed
                // lands; update the busy spinner immediately.
                self.refresh_git();
                self.refresh_git_panel();
            }
            WorkspaceMessage::GitSuggestFinished { context, result } => {
                if context != self.model.git_context() { return; }
                let started = self.git_suggest_started_message.borrow_mut().take();
                self.model.git_suggest_busy = false;
                let draft_unchanged = started.as_ref().is_none_or(|(msg, rev)| {
                    *msg == self.model.git_commit_message && *rev == self.model.git_commit_message_rev
                });
                match result {
                    Ok(message) => {
                        if draft_unchanged {
                            self.model.set_git_commit_message(message.clone());
                            UI.with(|ui| {
                                if let Some(view) = ui.git_commit_view.borrow().as_ref() {
                                    view.buffer().set_text(&message);
                                }
                            });
                        }
                    }
                    Err(error) => self.model.git_error = Some(error),
                }
                self.refresh_git_panel();
                self.refresh_git_commit_button();
            }
            WorkspaceMessage::GitLatexdiffFinished { context, result } => {
                if context != self.model.git_context() { return; }
                self.model.git_busy = false;
                match result {
                    Ok(pdf) => self.open_external(&pdf),
                    Err(crate::git::LatexdiffError::Missing(tool)) => {
                        self.model.git_error = Some(crate::l10n::tr1(self.language, "git.latexdiff_missing", tool));
                    }
                    Err(crate::git::LatexdiffError::Failed(output)) => self.model.git_error = Some(output),
                }
                self.refresh_git_panel();
            }
            WorkspaceMessage::GitDiffLoaded { context, id, root, result } => {
                // Stale-result guards — a later click, close, or project
                // switch replaced the session this payload belongs to.
                let current = context == self.model.git_context()
                    && self.model.git_diff.as_ref().map(|d| d.id) == Some(id)
                    && self.model.git_status.as_ref().map(|s| s.root.as_str())
                        == Some(root.as_str());
                if current {
                    if let Some(diff) = self.model.git_diff.as_mut() {
                        match result {
                            Ok(sections) => diff.sections = Some(sections),
                            Err(error) => diff.error = Some(error),
                        }
                    }
                    self.refresh_git_diff();
                }
            }
            WorkspaceMessage::GitCommitFilesLoaded { context, hash, root, files } => {
                if context == self.model.git_context()
                    && self.model.git_status.as_ref().map(|s| s.root.as_str())
                    == Some(root.as_str())
                {
                    self.model.git_commit_files_busy.remove(&hash);
                    self.model.git_commit_files.insert(hash, files);
                }
                self.refresh_git_panel();
            }
            WorkspaceMessage::LintFinished { root, generation, result } => match self.model.finish_lint(root, generation, result) {
                Ok(true) => {
                    self.refresh_console_visibility();
                    self.refresh_issues();
                }
                Ok(false) => {}
                Err(failure) => self.toast(&writing_tool_message(self.language, &failure, "tools.lint_missing")),
            },
            WorkspaceMessage::FormatFinished { url, source, result } => match result {
                Ok(formatted) => self.apply_formatted(&url, &source, &formatted),
                Err(failure) => {
                    if self.model.active_document_url.as_deref() == Some(url.as_path()) {
                        self.toast(&writing_tool_message(self.language, &failure, "tools.format_missing"));
                    }
                }
            },
            WorkspaceMessage::GrammarFinished { root, generation, result } => {
                match self.model.finish_grammar(root, generation, result) {
                    Ok(true) => {
                        self.refresh_console_visibility();
                        self.refresh_issues();
                    }
                    Ok(false) => {}
                    Err(failure) => self.toast(&grammar_error_message(self.language, &failure)),
                }
            }
            WorkspaceMessage::SubmissionExportFinished { destination, result } => match result {
                Ok(report) => {
                    let key = if report.latexpand {
                        "submission.exported_flattened"
                    } else {
                        "submission.exported"
                    };
                    let name = destination
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| destination.display().to_string());
                    let mut msg = trn(self.language, key, &[&report.files.to_string(), &name]);
                    if !report.missing_figures.is_empty() {
                        msg.push(' ');
                        msg.push_str(&tr1(
                            self.language,
                            "submission.missing_figures",
                            &report.missing_figures.join(", "),
                        ));
                    }
                    self.toast(&msg);
                }
                Err(err) => {
                    let detail = match err {
                        crate::submission::ExportError::StaleBibliography(bbl) => {
                            tr1(self.language, "submission.stale_bibliography", &bbl)
                        }
                        crate::submission::ExportError::Failed(detail) => detail,
                    };
                    self.toast(&tr1(self.language, "submission.failed", &detail));
                }
            },
            WorkspaceMessage::EmbeddedPreview { session, event } => {
                if self.model.apply_embedded_event(session, event) {
                    self.refresh_pdf_ui();
                }
                self.refresh_preview_label();
                self.refresh_synctex_status();
            }
        }
        self.drain_side_effects();
    }
}

/// The toast for a failed lint or format run; `missing` names the
/// not-installed message.
fn writing_tool_message(language: &str, failure: &build_core::writing_tools::WritingToolFailure, missing: &str) -> String {
    use build_core::writing_tools::WritingToolFailure;
    match failure {
        WritingToolFailure::NotInstalled => tr(language, missing),
        WritingToolFailure::TimedOut { tool } => tr1(language, "tools.timed_out", tool),
        WritingToolFailure::Failed { tool, detail } => trn(language, "tools.failed", &[tool, detail]),
    }
}

// ─── module-level shared handles ─────────────────────────────────────────────

fn grammar_error_message(
    language: &str,
    failure: &build_core::language_tool::LanguageToolFailure,
) -> String {
    use build_core::language_tool::LanguageToolFailure;
    match failure {
        LanguageToolFailure::Disabled => tr(language, "tools.grammar_disabled"),
        LanguageToolFailure::InvalidUrl(url) => tr1(language, "tools.grammar_invalid_url", url),
        LanguageToolFailure::HttpStatus(code, detail) => {
            trn(language, "tools.grammar_http", &[&code.to_string(), detail])
        }
        LanguageToolFailure::Transport(detail) | LanguageToolFailure::BadResponse(detail) => {
            tr1(language, "tools.grammar_failed", detail)
        }
    }
}

#[cfg(test)]
thread_local! {
    /// The last toast shown, so a test can tell an error reached the user.
    pub(crate) static LAST_TOAST: RefCell<String> = const { RefCell::new(String::new()) };
}

thread_local! {
    pub(crate) static UI: UiHandles = UiHandles::default();
    pub(crate) static STATE: RefCell<Option<Rc<RefCell<AppState>>>> = const { RefCell::new(None) };
    /// The pending autosave `glib` source of each document session — removed
    /// and re-armed on every edit of that document, which is the
    /// `autosaveTask?.cancel()` half of Swift's debounce.
    static AUTOSAVE_SOURCES: RefCell<Vec<(DocumentSession, glib::SourceId)>> = const { RefCell::new(Vec::new()) };
    /// The pending live-compile debounce source — re-armed on every real
    /// edit and after each fire/completion until no work is pending.
    static LIVE_SOURCE: RefCell<Option<glib::SourceId>> = const { RefCell::new(None) };
    /// The pending embedded-preview coalescing source (independent of the
    /// build slot: updates stream while the helper is still working).
    static EMBEDDED_SOURCE: RefCell<Option<glib::SourceId>> = const { RefCell::new(None) };
    /// Resolved UI language for `a11y` — readable without borrowing state.
    static LANG: Cell<&'static str> = const { Cell::new("en") };
    /// Pending post-edit re-highlight / structure-refresh sources.
    static HIGHLIGHT_SOURCE: RefCell<Option<glib::SourceId>> = const { RefCell::new(None) };
    static STRUCTURE_SOURCE: RefCell<Option<glib::SourceId>> = const { RefCell::new(None) };
    static GIT_GUTTER_SOURCE: RefCell<Option<glib::SourceId>> = const { RefCell::new(None) };
    /// The footer's selection word count, keyed by the selection's bounds and
    /// recounted after the selection settles.
    static SELECTION_WORDS: RefCell<Option<((i32, i32), usize)>> = const { RefCell::new(None) };
    static SELECTION_WORDS_SOURCE: RefCell<Option<glib::SourceId>> = const { RefCell::new(None) };
    /// `apply_theme`'s single CSS provider, the last scheme XML it wrote,
    /// and whether the scheme directory is on the manager's search path.
    static THEME_PROVIDER: RefCell<Option<gtk4::CssProvider>> = const { RefCell::new(None) };
    static SCHEME_XML: RefCell<Option<String>> = const { RefCell::new(None) };
    static SCHEME_PATH_ADDED: Cell<bool> = const { Cell::new(false) };
    /// A selection-sync idle is queued (caret moves set two marks).
    static SELECTION_SYNC_PENDING: Cell<bool> = const { Cell::new(false) };
    /// A snapshot-publication idle is queued (one per burst of commits).
    static SNAPSHOT_SYNC_PENDING: Cell<bool> = const { Cell::new(false) };
}

/// An action queued because the state was borrowed when its signal fired.
struct Deferred {
    busy: Box<dyn Fn() -> bool>,
    run: Box<dyn FnOnce()>,
}

thread_local! {
    static DEFERRED: RefCell<VecDeque<Deferred>> = const { RefCell::new(VecDeque::new()) };
    static DRAIN_SCHEDULED: Cell<bool> = const { Cell::new(false) };
}

/// Run a user action on `cell` now, or, when a callback up the stack still
/// holds it (a GTK setter emitting a signal under a borrow), right after
/// that callback returns. Queued actions keep their order and later ones
/// wait behind them, so nothing is dropped or reordered.
pub(crate) fn with_state_mut<T: 'static>(cell: &Rc<RefCell<T>>, action: impl FnOnce(&mut T) + 'static) {
    if DEFERRED.with(|q| q.borrow().is_empty()) {
        if let Ok(mut st) = cell.try_borrow_mut() {
            action(&mut st);
            return;
        }
    }
    let (probe, target) = (cell.clone(), cell.clone());
    DEFERRED.with(|q| {
        q.borrow_mut().push_back(Deferred {
            busy: Box::new(move || probe.try_borrow_mut().is_err()),
            run: Box::new(move || action(&mut target.borrow_mut())),
        })
    });
    schedule_drain(false);
}

fn file_name(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// Removes the pending autosaves of the sessions `matching` picks.
fn cancel_autosaves(matching: impl Fn(&DocumentSession) -> bool) {
    let cancelled: Vec<glib::SourceId> = AUTOSAVE_SOURCES.with(|s| {
        let mut sources = s.borrow_mut();
        let (cancelled, kept) = sources
            .drain(..)
            .partition(|(session, _)| matching(session));
        *sources = kept;
        cancelled.into_iter().map(|(_, id)| id).collect()
    });
    cancelled.into_iter().for_each(glib::SourceId::remove);
}

/// `with_state_mut` on the app state, for handlers that reach it via STATE.
pub(crate) fn with_app_state_mut(action: impl FnOnce(&mut AppState) + 'static) {
    if let Some(state) = STATE.with(|s| s.borrow().clone()) {
        with_state_mut(&state, action);
    }
}

/// Where a delayed callback (a worker's reply, a dialog or picker answer,
/// a timer) started: the workspace, by its epoch, and the document session
/// then active. The callback acts on that origin, never on whichever
/// project or document is current when it lands.
#[derive(Clone)]
pub(crate) struct CallbackOrigin {
    epoch: u64,
    session: Option<DocumentSession>,
}

impl AppState {
    pub(crate) fn callback_origin(&self) -> CallbackOrigin {
        CallbackOrigin {
            epoch: self.workspace_epoch,
            session: self.active_session.clone(),
        }
    }

    /// The workspace `origin` started in is still the open one: no close,
    /// reopen or other project since.
    fn origin_workspace_is_open(&self, origin: &CallbackOrigin) -> bool {
        origin.epoch == self.workspace_epoch
    }

    /// The workspace is still open and `origin`'s document is the active one.
    fn origin_is_active(&self, origin: &CallbackOrigin) -> bool {
        self.origin_workspace_is_open(origin)
            && match (&origin.session, &self.active_session) {
                (Some(started), Some(active)) => started.same_session(active),
                (started, active) => started.is_none() && active.is_none(),
            }
    }
}

/// `with_app_state_mut` for a callback that edits the document it started
/// from: dropped once that document is no longer the active one.
pub(crate) fn with_origin_state_mut(origin: CallbackOrigin, action: impl FnOnce(&mut AppState) + 'static) {
    with_app_state_mut(move |st| {
        if st.origin_is_active(&origin) {
            action(st)
        }
    });
}

fn schedule_drain(busy: bool) {
    if DRAIN_SCHEDULED.with(|d| d.replace(true)) {
        return;
    }
    let fire = || {
        DRAIN_SCHEDULED.with(|d| d.set(false));
        drain_deferred();
        glib::ControlFlow::Break
    };
    let source = if busy {
        // Still borrowed after a main-loop turn: poll without spinning.
        glib::timeout_source_new(Duration::from_millis(10), None, glib::Priority::DEFAULT, fire)
    } else {
        // Ahead of input events, so a newer click cannot overtake a queued one.
        glib::idle_source_new(None, glib::Priority::HIGH, fire)
    };
    source.attach(Some(&glib::MainContext::ref_thread_default()));
}

/// Run queued actions in order while their state is free. Shutdown calls it
/// directly so a queued save still happens before exit.
pub(crate) fn drain_deferred() {
    loop {
        let next = DEFERRED.with(|q| {
            let mut q = q.borrow_mut();
            match q.front() {
                Some(d) if !(d.busy)() => q.pop_front(),
                _ => None,
            }
        });
        match next {
            Some(d) => (d.run)(),
            None => break,
        }
    }
    if DEFERRED.with(|q| !q.borrow().is_empty()) {
        schedule_drain(true);
    }
}

/// Ends the terminal's shell while the thread that serves it still runs.
/// Windows ends every other thread before the process drops `UI`, and
/// waiting for that one then aborted each exit (R11W-03).
pub(crate) fn end_terminal() {
    drop(UI.with(|ui| ui.terminal.take()));
}

/// Updater exits pass through the same forced SSH Save as window close.
pub(crate) fn request_exit_for_update() {
    glib::idle_add_local_once(|| {
        let retry = STATE.with(|slot| {
            let slot = slot.borrow();
            let Some(state) = slot.as_ref() else {
                let _ = crate::update::try_exit_for_update(end_terminal);
                return false;
            };
            let Ok(mut st) = state.try_borrow_mut() else { return true };
            st.leave_for_update();
            false
        });
        if retry { request_exit_for_update(); }
    });
}

/// One firing of the live-compile debounce: polls the scheduler and
/// performs whatever it asks (start the newest revision). A borrowed
/// state re-queues shortly — the edit is held, never dropped.
fn live_timer_fire() {
    LIVE_SOURCE.with(|s| s.borrow_mut().take());
    let borrowed = STATE.with(|slot| {
        let slot = slot.borrow();
        let Some(state) = slot.as_ref() else { return false };
        let Ok(mut st) = state.try_borrow_mut() else { return true };
        st.live_timer_attempt();
        false
    });
    if borrowed {
        glib::timeout_add_local_once(Duration::from_millis(150), live_timer_fire);
    }
}

impl AppState {
    fn live_timer_attempt(&mut self) {
        if self.closing_remote_workspace() { return; }
        let composing = self
            .editor
            .as_ref()
            .map(|e| e.has_marked_text())
            .unwrap_or(false);
        let requests = self.model.poll_live(composing);
        self.model
            .dispatch_live_requests(requests, &self.store, self.language);
        self.refresh_build_ui();
        self.arm_live_timer();
    }
}

/// One firing of the embedded-preview coalescing timer: streams the newest
/// buffers to the helper. A borrowed state re-queues shortly.
fn embedded_timer_fire() {
    EMBEDDED_SOURCE.with(|s| s.borrow_mut().take());
    let borrowed = STATE.with(|slot| {
        let slot = slot.borrow();
        let Some(state) = slot.as_ref() else { return false };
        let Ok(mut st) = state.try_borrow_mut() else { return true };
        st.embedded_timer_attempt();
        false
    });
    if borrowed {
        glib::timeout_add_local_once(Duration::from_millis(50), embedded_timer_fire);
    }
}

impl AppState {
    /// A build-target change (pin, rescan, build start/finish) may have retired the editing preview: restart it once a target exists.
    pub(crate) fn restart_embedded_preview(&mut self) {
        self.model.request_embedded_restart(&self.store);
        self.arm_embedded_timer();
    }

    /// (Re)arm the embedded-preview coalescing timer while an update is
    /// pending; an IME composition retries instead of sending partial text.
    pub(crate) fn arm_embedded_timer(&mut self) {
        EMBEDDED_SOURCE.with(|s| {
            if let Some(id) = s.borrow_mut().take() {
                id.remove();
            }
        });
        let composing = self
            .editor
            .as_ref()
            .map(|e| e.has_marked_text())
            .unwrap_or(false);
        let Some(delay) = self.model.embedded_poll_delay(composing) else {
            return;
        };
        let id = glib::timeout_add_local_once(Duration::from_millis(delay.max(1)), embedded_timer_fire);
        EMBEDDED_SOURCE.with(|s| *s.borrow_mut() = Some(id));
    }

    fn embedded_timer_attempt(&mut self) {
        if self.closing_remote_workspace() { return; }
        let composing = self
            .editor
            .as_ref()
            .map(|e| e.has_marked_text())
            .unwrap_or(false);
        if composing {
            self.arm_embedded_timer();
            return;
        }
        self.model.flush_embedded_preview(&self.store);
        self.refresh_preview_label();
        self.arm_embedded_timer();
    }

    /// PDF header: which kind of artifact is on screen. Editing previews
    /// are never presented as compiler output.
    pub fn preview_header_text(&self) -> String {
        use crate::embedded_preview::PreviewStatus;
        let name = self.pdf_display_name();
        if self.model.displaying_editing_preview() {
            let mut text = format!("{} · {name}", tr(self.language, "preview.embedded_label"));
            match &self.model.embedded.status {
                PreviewStatus::Updating => {
                    text.push_str(" · ");
                    text.push_str(&tr(self.language, "preview.embedded_updating"));
                }
                PreviewStatus::Failed(_) | PreviewStatus::Errors(_) => {
                    text.push_str(" · ");
                    text.push_str(&tr(self.language, "preview.embedded_failed"));
                }
                PreviewStatus::Warnings(_) => {
                    text.push_str(" · ");
                    text.push_str(&tr(self.language, "preview.embedded_warnings"));
                }
                PreviewStatus::Unavailable(_) => {
                    text.push_str(" · ");
                    text.push_str(&tr(self.language, "preview.embedded_unavailable"));
                }
                PreviewStatus::Current | PreviewStatus::Off => {}
            }
            return text;
        }
        let live_artifact = self
            .model
            .latest_built_pdf_name
            .as_deref()
            .map(|n| n.starts_with(".pitex-live/"))
            .unwrap_or(false);
        if live_artifact {
            name
        } else {
            format!("{} · {name}", tr(self.language, "preview.final_label"))
        }
    }

    /// Tooltip detail for the header: first TeX error or failure reason.
    fn preview_header_detail(&self) -> Option<String> {
        use crate::embedded_preview::PreviewStatus;
        match &self.model.embedded.status {
            PreviewStatus::Errors(m) | PreviewStatus::Warnings(m) | PreviewStatus::Failed(m) | PreviewStatus::Unavailable(m)
                if !m.is_empty() =>
            {
                Some(m.clone())
            }
            _ => None,
        }
    }

    fn refresh_preview_label(&self) {
        let text = self.preview_header_text();
        let detail = self.preview_header_detail();
        UI.with(|ui| {
            if let Some(name) = ui.pdf_name_label.borrow().as_ref() {
                name.set_text(&text);
                name.set_tooltip_text(detail.as_deref());
            }
        });
    }
}

/// Per-edit analysis passes (highlight, fold, sidebar structure) wait for a
/// typing pause of this long — the macOS `EditorTiming.analysisDebounce`.
pub(crate) const ANALYSIS_DEBOUNCE: Duration = Duration::from_millis(300);

/// Runs `on_scroll` whenever `view` scrolls. A ScrolledWindow swaps its own
/// adjustments into a child view (and fresh ones back in when the view
/// leaves), so hooking `view.vadjustment()` before the view was parented
/// listened to an orphaned pair. This follows the view's current
/// adjustments and unhooks the previous ones, so nothing piles up on the
/// scroller's long-lived adjustments across document switches.
pub(crate) fn on_view_scroll(view: &sourceview5::View, on_scroll: impl Fn() + 'static) {
    let on_scroll = Rc::new(on_scroll);
    let hooks: Rc<RefCell<Vec<(gtk4::Adjustment, glib::SignalHandlerId)>>> = Rc::default();
    let rehook = Rc::new(move |view: &sourceview5::View| {
        for (adjustment, id) in hooks.borrow_mut().drain(..) {
            adjustment.disconnect(id);
        }
        for adjustment in [view.hadjustment(), view.vadjustment()].into_iter().flatten() {
            let on_scroll = on_scroll.clone();
            let id = adjustment.connect_value_changed(move |_| on_scroll());
            hooks.borrow_mut().push((adjustment, id));
        }
    });
    rehook(view);
    for property in ["hadjustment", "vadjustment"] {
        let rehook = rehook.clone();
        view.connect_notify_local(Some(property), move |view, _| rehook(view));
    }
}

/// GTK 4.12's `GtkWindow:suspended` — the compositor has minimized or
/// fully hidden the window. Looked up by name so the GTK 4.6/4.10 builds
/// (no such property) simply never skip.
fn window_suspended(window: &impl IsA<glib::Object>) -> bool {
    window.find_property("suspended").is_some() && window.property::<bool>("suspended")
}

/// Minimum spacing between Assistant transcript re-renders.
const TRANSCRIPT_RENDER_INTERVAL: Duration = Duration::from_millis(50);

/// The deferred transcript pass; retries shortly if AppState is busy, so a
/// throttled final update always lands.
fn schedule_transcript_render(delay: Duration) {
    glib::timeout_add_local_once(delay, || {
        STATE.with(|slot| {
            let Some(state) = slot.borrow().as_ref().cloned() else { return };
            match state.try_borrow_mut() {
                Ok(mut st) => {
                    st.transcript_render_pending.set(false);
                    st.refresh_assistant();
                }
                Err(_) => schedule_transcript_render(Duration::from_millis(16)),
            };
        });
    });
}

/// Debounce on a thread-local source slot: every call restarts the delay.
/// The fired source clears its slot first so it is never removed twice.
fn restart_timer(
    slot: &'static std::thread::LocalKey<RefCell<Option<glib::SourceId>>>,
    delay: Duration,
    fire: impl FnOnce() + 'static,
) {
    slot.with(|s| {
        if let Some(id) = s.borrow_mut().take() {
            id.remove();
        }
    });
    let id = glib::timeout_add_local_once(delay, move || {
        slot.with(|s| s.borrow_mut().take());
        fire();
    });
    slot.with(|s| *s.borrow_mut() = Some(id));
}

pub(crate) fn wake_agent() {
    use std::sync::atomic::{AtomicBool, Ordering};
    static PENDING: AtomicBool = AtomicBool::new(false);
    if PENDING.swap(true, Ordering::AcqRel) { return; }
    glib::idle_add_once(|| {
        PENDING.store(false, Ordering::Release);
        STATE.with(|slot| {
            if let Some(state) = slot.borrow().as_ref() {
                let mut s = state.borrow_mut();
                if s.agent.is_some() { s.poll_agent(); }
                s.poll_completion();
                s.drain_side_effects();
            }
        });
    });
}

/// Gutter mark category, icon and priority per issue severity.
const ISSUE_MARKS: [(&str, &str, i32); 2] = [
    ("pitex.issue.error", "dialog-error-symbolic", 1),
    ("pitex.issue.warning", "dialog-warning-symbolic", 0),
];
const ISSUE_MARK_PREFIX: &str = "pitex-issue-";

/// The Issues pane filter: 0 all, 1 errors, 2 warnings, 3 bad boxes.
fn issue_filter_mode() -> u32 {
    UI.with(|ui| ui.issue_filter.borrow().as_ref().map(|d| d.selected()).unwrap_or(0))
}

fn issue_mark_message(mark: &sourceview5::Mark) -> Option<String> {
    let index: usize = mark.name()?.strip_prefix(ISSUE_MARK_PREFIX)?.parse().ok()?;
    let shared = STATE.with(|s| s.borrow().clone())?;
    let state = shared.try_borrow().ok()?;
    let message = state.model.issues().nth(index)?.message.clone();
    Some(message)
}

fn view_key(value: &impl std::hash::Hash) -> u64 {
    use std::hash::Hasher;
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    std::hash::Hash::hash(value, &mut hash);
    hash.finish()
}

/// One row of a `row_list`: icon, text and a dimmed detail.
pub(crate) struct ListRow {
    text: String,
    detail: String,
    icon: Option<&'static str>,
    indent: i32,
    wrap: bool,
    dim: bool,
    enabled: bool,
}

impl ListRow {
    fn text(text: &str) -> Self {
        Self { text: text.to_owned(), detail: String::new(), icon: None, indent: 8, wrap: false, dim: false, enabled: true }
    }

    /// The placeholder an empty list shows; activating it does nothing.
    fn empty(text: &str) -> Self {
        Self { dim: true, enabled: false, ..Self::text(text) }
    }
}

/// A list that builds widgets only for the rows on screen and reuses them
/// while scrolling: with one ListBox row per entry, the outline and labels
/// of a document with 70k sections held 70k widgets each. Activating a row
/// passes its position.
pub(crate) fn row_list(store: &gio::ListStore, activate: impl Fn(u32) + 'static) -> gtk4::ListView {
    let factory = gtk4::SignalListItemFactory::new();
    factory.connect_setup(|_, item| {
        let row = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
        let text = gtk4::Label::new(None);
        text.set_xalign(0.0);
        text.set_hexpand(true);
        let detail = gtk4::Label::new(None);
        detail.add_css_class("dim-label");
        row.append(&gtk4::Image::new());
        row.append(&text);
        row.append(&detail);
        row.set_margin_end(8);
        row.set_margin_top(3);
        row.set_margin_bottom(3);
        item.downcast_ref::<gtk4::ListItem>().unwrap().set_child(Some(&row));
    });
    factory.connect_bind(|_, item| {
        let item = item.downcast_ref::<gtk4::ListItem>().unwrap();
        let (Some(row), Some(data)) = (item.child(), item.item().and_downcast::<glib::BoxedAnyObject>()) else { return };
        let data = data.borrow::<ListRow>();
        let icon = row.first_child().and_downcast::<gtk4::Image>().unwrap();
        let text = icon.next_sibling().and_downcast::<gtk4::Label>().unwrap();
        let detail = text.next_sibling().and_downcast::<gtk4::Label>().unwrap();
        icon.set_icon_name(data.icon);
        icon.set_visible(data.icon.is_some());
        text.set_text(&data.text);
        text.set_wrap(data.wrap);
        text.set_ellipsize(if data.wrap { gtk4::pango::EllipsizeMode::None } else { gtk4::pango::EllipsizeMode::End });
        if data.dim { text.add_css_class("dim-label") } else { text.remove_css_class("dim-label") }
        // The empty-list placeholder sits centered, a little below the top.
        text.set_xalign(if data.dim { 0.5 } else { 0.0 });
        row.set_margin_top(if data.dim { 20 } else { 3 });
        detail.set_text(&data.detail);
        detail.set_visible(!data.detail.is_empty());
        row.set_margin_start(data.indent);
        row.set_sensitive(data.enabled || data.dim);
        item.set_activatable(data.enabled);
    });
    let view = gtk4::ListView::new(Some(gtk4::NoSelection::new(Some(store.clone()))), Some(factory));
    view.set_single_click_activate(true);
    view.connect_activate(move |_, position| activate(position));
    view
}

pub(crate) fn set_rows(store: &gio::ListStore, rows: Vec<ListRow>) {
    let rows: Vec<glib::BoxedAnyObject> = rows.into_iter().map(glib::BoxedAnyObject::new).collect();
    store.splice(0, store.n_items(), &rows);
}

/// Quick Open, Go to Line and Go to Symbol: a filter field over a
/// `row_list` in a popover at the top of the editor. Up and Down move the
/// selection, Enter or a click accepts, Escape closes. `rows` lists a
/// query's rows with the value each accepts; `accept` gets the query and
/// the selected value (None without rows) and says whether to close.
fn show_picker<T: Clone + 'static>(
    placeholder_key: &str,
    rows: impl Fn(&str) -> Vec<(ListRow, T)> + 'static,
    accept: impl Fn(&str, Option<T>) -> bool + 'static,
) {
    let Some(anchor) = UI.with(|ui| ui.editor_stack.borrow().clone()) else { return };
    let focus = anchor.root().and_then(|root| root.focus()).map(|widget| widget.downgrade());
    let popover = gtk4::Popover::new();
    popover.set_has_arrow(false);
    popover.set_position(gtk4::PositionType::Bottom);
    popover.set_pointing_to(Some(&gdk::Rectangle::new(anchor.width() / 2, 0, 1, 1)));
    let column = gtk4::Box::new(gtk4::Orientation::Vertical, 6);
    column.set_width_request(560);
    column.set_margin_top(6);
    column.set_margin_bottom(6);
    column.set_margin_start(6);
    column.set_margin_end(6);
    let search = gtk4::SearchEntry::new();
    search.set_placeholder_text(Some(&tr(language(), placeholder_key)));
    a11y(&search, "pitex.navigation.picker", placeholder_key);
    let store = gio::ListStore::new::<glib::BoxedAnyObject>();
    let values: Rc<RefCell<Vec<T>>> = Rc::default();
    let choose = {
        let (popover, search, values) = (popover.downgrade(), search.downgrade(), values.clone());
        Rc::new(move |position: u32| {
            let (Some(popover), Some(search)) = (popover.upgrade(), search.upgrade()) else { return };
            let value = values.borrow().get(position as usize).cloned();
            if accept(&search.text(), value) {
                popover.popdown();
            }
        })
    };
    let list = row_list(&store, {
        let choose = choose.clone();
        move |position| choose(position)
    });
    let selection = gtk4::SingleSelection::new(Some(store.clone()));
    list.set_model(Some(&selection));
    let scroll = gtk4::ScrolledWindow::new();
    scroll.set_policy(gtk4::PolicyType::Never, gtk4::PolicyType::Automatic);
    // A fixed height: the popover keeps its first size when the list shrinks.
    scroll.set_min_content_height(320);
    scroll.set_max_content_height(320);
    scroll.set_child(Some(&list));
    let refill = {
        let (store, selection, values) = (store.clone(), selection.clone(), values.clone());
        move |query: &str| {
            let (shown, accepted): (Vec<ListRow>, Vec<T>) = rows(query).into_iter().unzip();
            set_rows(&store, shown);
            *values.borrow_mut() = accepted;
            selection.set_selected(0);
        }
    };
    refill("");
    scroll.set_visible(store.n_items() > 0);
    // `changed`, not the delayed `search-changed`: Enter right after the
    // last key must accept a row of the list for that text.
    search.connect_changed(move |entry| refill(&entry.text()));
    {
        let selection = selection.clone();
        search.connect_activate(move |_| choose(selection.selected()));
    }
    {
        let popover = popover.downgrade();
        search.connect_stop_search(move |_| {
            if let Some(popover) = popover.upgrade() {
                popover.popdown();
            }
        });
    }
    {
        let keys = gtk4::EventControllerKey::new();
        let list = list.clone();
        keys.connect_key_pressed(move |_, key, _, _| {
            let step: i64 = match key {
                gdk::Key::Down => 1,
                gdk::Key::Up => -1,
                _ => return glib::Propagation::Proceed,
            };
            let count = i64::from(selection.n_items());
            if count > 0 {
                let current = selection.selected();
                let next = if current == gtk4::INVALID_LIST_POSITION { 0 } else { (i64::from(current) + step).clamp(0, count - 1) };
                selection.set_selected(next as u32);
                // GtkListBase's own action (GTK 4.0+); `ListView::scroll_to` needs 4.12.
                let _ = list.activate_action("list.scroll-to-item", Some(&(next as u32).to_variant()));
            }
            glib::Propagation::Stop
        });
        search.add_controller(keys);
    }
    column.append(&search);
    column.append(&scroll);
    popover.set_child(Some(&column));
    popover.set_parent(&anchor);
    popover.connect_closed(move |popover| {
        if let Some(widget) = focus.as_ref().and_then(|w| w.upgrade()) {
            widget.grab_focus();
        }
        popover.unparent();
    });
    popover.popup();
    search.grab_focus();
}

/// Update a `gio::ListStore` of `BoxedAnyObject<T>` with minimal splices so
/// `gtk4::ListView` keeps its pooled row widgets and scroll position across
/// small updates (such as moving the active-file highlight or toggling one folder).
fn sync_store_rows<T: PartialEq + 'static>(store: &gio::ListStore, rows: Vec<T>) {
    let old_len = store.n_items() as usize;
    let new_len = rows.len();
    let matches_at = |old_idx: usize, new_item: &T| -> bool {
        store
            .item(old_idx as u32)
            .and_downcast::<glib::BoxedAnyObject>()
            .is_some_and(|obj| *obj.borrow::<T>() == *new_item)
    };
    let mut prefix = 0usize;
    if old_len == new_len {
        let mut changed = Vec::new();
        for (i, row) in rows.iter().enumerate() {
            if !matches_at(i, row) {
                changed.push(i);
                if changed.len() > 8 {
                    break;
                }
            }
        }
        if changed.is_empty() {
            return;
        }
        if changed.len() <= 8 {
            let mut cursor = 0usize;
            for (i, row) in rows.into_iter().enumerate() {
                if i == changed[cursor] {
                    store.splice(i as u32, 1, &[glib::BoxedAnyObject::new(row)]);
                    cursor += 1;
                    if cursor == changed.len() {
                        break;
                    }
                }
            }
            return;
        }
        prefix = changed[0];
    }
    let min_len = old_len.min(new_len);
    while prefix < min_len && matches_at(prefix, &rows[prefix]) {
        prefix += 1;
    }
    let mut suffix = 0usize;
    while suffix < min_len - prefix
        && matches_at(old_len - 1 - suffix, &rows[new_len - 1 - suffix])
    {
        suffix += 1;
    }
    let remove = old_len - prefix - suffix;
    let insert_end = new_len - suffix;
    if remove == 0 && prefix == insert_end {
        return;
    }
    let middle: Vec<glib::BoxedAnyObject> = rows
        .into_iter()
        .skip(prefix)
        .take(insert_end - prefix)
        .map(glib::BoxedAnyObject::new)
        .collect();
    store.splice(prefix as u32, remove as u32, &middle);
}

#[derive(PartialEq, Eq)]
enum BibRow {
    Entry {
        index: usize,
        key: String,
        title: Option<String>,
        meta: String,
    },
    Empty(String),
}

fn bib_row_list(
    store: &gio::ListStore,
    state: &Rc<RefCell<AppState>>,
    lang: &'static str,
) -> gtk4::ListView {
    let factory = gtk4::SignalListItemFactory::new();
    let state_for_setup = state.clone();
    factory.connect_setup(move |_, item| {
        let item = item.downcast_ref::<gtk4::ListItem>().unwrap();
        let row = gtk4::Box::new(gtk4::Orientation::Horizontal, 4);
        let body = gtk4::Box::new(gtk4::Orientation::Vertical, 1);
        body.set_hexpand(true);
        let key_label = gtk4::Label::new(None);
        key_label.set_xalign(0.0);
        key_label.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        let title_label = gtk4::Label::new(None);
        title_label.set_xalign(0.0);
        title_label.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        let meta_label = gtk4::Label::new(None);
        meta_label.set_xalign(0.0);
        meta_label.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        meta_label.add_css_class("dim-label");
        meta_label.add_css_class("caption");
        body.append(&key_label);
        body.append(&title_label);
        body.append(&meta_label);
        row.append(&body);

        let open = gtk4::Button::from_icon_name("go-jump-symbolic");
        open.add_css_class("flat");
        open.set_valign(gtk4::Align::Center);
        let open_label = tr(
            state_for_setup.try_borrow().map(|s| s.language).unwrap_or(lang),
            "sidebar.bib_open_entry",
        );
        open.update_property(&[gtk4::accessible::Property::Label(&open_label)]);
        compat::dynamic_tooltip(&open, {
            let state = state_for_setup.clone();
            move || state.try_borrow().ok().map(|s| tr(s.language, "sidebar.bib_open_entry"))
        });
        let weak_item = item.downgrade();
        let state = state_for_setup.clone();
        open.connect_clicked(move |_| {
            let index = weak_item
                .upgrade()
                .and_then(|i| i.item())
                .and_downcast::<glib::BoxedAnyObject>()
                .and_then(|obj| match &*obj.borrow::<BibRow>() {
                    BibRow::Entry { index, .. } => Some(*index),
                    BibRow::Empty(_) => None,
                });
            if let Some(index) = index {
                with_state_mut(&state, move |s| s.bibliography_action(index, true));
            }
        });
        row.append(&open);
        row.set_margin_start(8);
        row.set_margin_end(8);
        item.set_child(Some(&row));
    });
    factory.connect_bind(|_, item| {
        let item = item.downcast_ref::<gtk4::ListItem>().unwrap();
        let (Some(row), Some(data)) = (item.child(), item.item().and_downcast::<glib::BoxedAnyObject>()) else { return };
        let body = row.first_child().and_downcast::<gtk4::Box>().unwrap();
        let open = body.next_sibling().and_downcast::<gtk4::Button>().unwrap();
        let key_label = body.first_child().and_downcast::<gtk4::Label>().unwrap();
        let title_label = key_label.next_sibling().and_downcast::<gtk4::Label>().unwrap();
        let meta_label = title_label.next_sibling().and_downcast::<gtk4::Label>().unwrap();
        match &*data.borrow::<BibRow>() {
            BibRow::Entry { key, title, meta, .. } => {
                key_label.set_text(key);
                key_label.set_xalign(0.0);
                key_label.remove_css_class("dim-label");
                if let Some(title) = title {
                    title_label.set_text(title);
                    title_label.set_visible(true);
                } else {
                    title_label.set_visible(false);
                }
                meta_label.set_text(meta);
                meta_label.set_visible(true);
                open.set_visible(true);
                row.set_margin_top(3);
                row.set_margin_bottom(3);
                item.set_activatable(true);
            }
            BibRow::Empty(msg) => {
                key_label.set_text(msg);
                key_label.set_xalign(0.5);
                key_label.add_css_class("dim-label");
                title_label.set_visible(false);
                meta_label.set_visible(false);
                open.set_visible(false);
                row.set_margin_top(20);
                row.set_margin_bottom(3);
                item.set_activatable(false);
            }
        };
    });
    let view = gtk4::ListView::new(Some(gtk4::NoSelection::new(Some(store.clone()))), Some(factory));
    view.set_single_click_activate(true);
    let store_for_act = store.clone();
    let state = state.clone();
    view.connect_activate(move |_, position| {
        let index = store_for_act
            .item(position)
            .and_downcast::<glib::BoxedAnyObject>()
            .and_then(|obj| match &*obj.borrow::<BibRow>() {
                BibRow::Entry { index, .. } => Some(*index),
                BibRow::Empty(_) => None,
            });
        if let Some(index) = index {
            with_state_mut(&state, move |s| s.bibliography_action(index, false));
        }
    });
    view
}

#[derive(PartialEq, Eq)]
enum ProjectRow {
    Dir {
        path: String,
        name: String,
        depth: u32,
        collapsed: bool,
    },
    File {
        url: PathBuf,
        name: String,
        depth: u32,
        icon: &'static str,
        badge: Option<&'static str>,
        active: bool,
    },
}

fn collect_project_rows(
    out: &mut Vec<ProjectRow>,
    node: &project_feature::ProjectFileNode,
    depth: u32,
    root: &Option<PathBuf>,
    model: &crate::model::WorkspaceModel,
) {
    if node.is_directory {
        let collapsed = model.collapsed_project_dirs.contains(&node.path);
        out.push(ProjectRow::Dir {
            path: node.path.clone(),
            name: node.name.clone(),
            depth,
            collapsed,
        });
        if !collapsed {
            for child in node.children.as_deref().unwrap_or(&[]) {
                collect_project_rows(out, child, depth + 1, root, model);
            }
        }
        return;
    }
    let url = root
        .as_ref()
        .map(|r| r.join(&node.path))
        .unwrap_or_else(|| PathBuf::from(&node.path));
    let is_source = WorkspaceModel::is_source_file(&url);
    let icon = if !is_source {
        "image-x-generic-symbolic"
    } else if url.extension().map(|e| e == "bib").unwrap_or(false) {
        "accessories-dictionary-symbolic"
    } else {
        "x-office-document-symbolic"
    };
    let badge = if is_source && model.pinned_build_target.as_ref() == Some(&url) {
        Some("emblem-important-symbolic")
    } else if is_source && model.automatic_build_target.as_ref() == Some(&url) {
        Some("applications-engineering-symbolic")
    } else {
        None
    };
    let active = model.active_document_url.as_ref() == Some(&url);
    out.push(ProjectRow::File {
        url,
        name: node.name.clone(),
        depth,
        icon,
        badge,
        active,
    });
    for child in node.children.as_deref().unwrap_or(&[]) {
        collect_project_rows(out, child, depth + 1, root, model);
    }
}

fn project_row_list(store: &gio::ListStore, state: &Rc<RefCell<AppState>>) -> gtk4::ListView {
    let factory = gtk4::SignalListItemFactory::new();
    factory.connect_setup(|_, item| {
        let row = gtk4::Box::new(gtk4::Orientation::Horizontal, 7);
        row.set_margin_end(8);
        let disclosure = gtk4::Image::new();
        let spacer = gtk4::Label::new(None);
        spacer.set_width_chars(1);
        let icon = gtk4::Image::new();
        let name = gtk4::Label::new(None);
        name.set_xalign(0.0);
        name.set_hexpand(true);
        let badge = gtk4::Image::new();
        row.append(&disclosure);
        row.append(&spacer);
        row.append(&icon);
        row.append(&name);
        row.append(&badge);
        item.downcast_ref::<gtk4::ListItem>().unwrap().set_child(Some(&row));
    });
    factory.connect_bind(|_, item| {
        let item = item.downcast_ref::<gtk4::ListItem>().unwrap();
        let (Some(row), Some(data)) = (item.child(), item.item().and_downcast::<glib::BoxedAnyObject>()) else { return };
        let disclosure = row.first_child().and_downcast::<gtk4::Image>().unwrap();
        let spacer = disclosure.next_sibling().and_downcast::<gtk4::Label>().unwrap();
        let icon = spacer.next_sibling().and_downcast::<gtk4::Image>().unwrap();
        let name = icon.next_sibling().and_downcast::<gtk4::Label>().unwrap();
        let badge = name.next_sibling().and_downcast::<gtk4::Image>().unwrap();
        match &*data.borrow::<ProjectRow>() {
            ProjectRow::Dir { name: label, depth, collapsed, .. } => {
                disclosure.set_icon_name(Some(if *collapsed {
                    "pan-end-symbolic"
                } else {
                    "pan-down-symbolic"
                }));
                disclosure.set_visible(true);
                spacer.set_visible(false);
                icon.set_icon_name(Some("folder-symbolic"));
                icon.set_visible(true);
                name.set_text(label);
                name.set_ellipsize(gtk4::pango::EllipsizeMode::Middle);
                badge.set_visible(false);
                row.remove_css_class("pitex-tab-active");
                row.set_margin_start(8 + (*depth as i32) * 24);
                row.set_margin_top(3);
                row.set_margin_bottom(3);
                item.set_activatable(true);
            }
            ProjectRow::File { name: label, depth, icon: icon_name, badge: badge_icon, active, .. } => {
                disclosure.set_visible(false);
                spacer.set_visible(true);
                icon.set_icon_name(Some(icon_name));
                icon.set_visible(true);
                name.set_text(label);
                name.set_ellipsize(gtk4::pango::EllipsizeMode::Middle);
                badge.set_icon_name(*badge_icon);
                badge.set_visible(badge_icon.is_some());
                if *active {
                    row.add_css_class("pitex-tab-active");
                } else {
                    row.remove_css_class("pitex-tab-active");
                }
                row.set_margin_start(8 + (*depth as i32) * 24);
                row.set_margin_top(3);
                row.set_margin_bottom(3);
                item.set_activatable(true);
            }
        };
    });
    let view = gtk4::ListView::new(Some(gtk4::NoSelection::new(Some(store.clone()))), Some(factory));
    view.set_single_click_activate(true);
    let store_for_act = store.clone();
    let state = state.clone();
    view.connect_activate(move |_, position| {
        let action = store_for_act
            .item(position)
            .and_downcast::<glib::BoxedAnyObject>()
            .map(|obj| match &*obj.borrow::<ProjectRow>() {
                ProjectRow::Dir { path, .. } => Ok(path.clone()),
                ProjectRow::File { url, .. } => Err(url.clone()),
            });
        match action {
            Some(Ok(dir_path)) => {
                let state = state.clone();
                glib::idle_add_local_once(move || {
                    with_state_mut(&state, move |s| {
                        s.model.toggle_project_dir(&dir_path);
                        s.refresh_sidebar();
                    });
                });
            }
            Some(Err(url)) => {
                with_state_mut(&state, move |s| {
                    if WorkspaceModel::is_source_file(&url) {
                        s.activate_document(url);
                    } else {
                        s.open_external(&url);
                    }
                });
            }
            None => {}
        }
    });
    view
}

fn clear_list(list: &gtk4::ListBox) {
    while let Some(row) = list.row_at_index(0) {
        list.remove(&row);
    }
}

/// One TODOs-pane row: done checkbox, text + `file:line`, and the
/// rename/delete affordances of the SwiftUI context menu. Activation
/// (jump) is wired on the ListBox; the child carries the `todo-{i}` index.
fn append_todo_row(list: &gtk4::ListBox, index: usize, item: &DocumentTodoItem, lang: &str) {
    let row = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
    row.set_widget_name(&format!("todo-{index}"));
    row.set_margin_start(8);
    row.set_margin_end(8);
    row.set_margin_top(3);
    row.set_margin_bottom(3);

    let check = gtk4::CheckButton::new();
    check.set_active(item.done);
    compat::initial_tooltip(&check, &tr(lang, "todos.toggle_help"));
    {
        let item = item.clone();
        check.connect_toggled(move |_| {
            let item = item.clone();
            with_app_state_mut(move |s| s.todo_edit_action(&item, TodoLineEdit::ToggleDone));
        });
    }
    row.append(&check);

    let body = gtk4::Box::new(gtk4::Orientation::Vertical, 1);
    body.set_hexpand(true);
    let text = gtk4::Label::new(Some(&item.text));
    text.set_xalign(0.0);
    text.set_ellipsize(gtk4::pango::EllipsizeMode::End);
    if item.done {
        // `.strikethrough + .secondary` — done items dim and strike through.
        let attrs = gtk4::pango::AttrList::new();
        attrs.insert(gtk4::pango::AttrInt::new_strikethrough(true));
        text.set_attributes(Some(&attrs));
        text.add_css_class("dim-label");
    }
    let meta = gtk4::Label::new(Some(&format!("{}:{}", item.file, item.line)));
    meta.set_xalign(0.0);
    meta.add_css_class("dim-label");
    meta.add_css_class("caption");
    body.append(&text);
    body.append(&meta);
    row.append(&body);

    // Inline rename: swap the labels for an Entry; Return applies.
    let rename = gtk4::Button::from_icon_name("document-edit-symbolic");
    rename.add_css_class("flat");
    compat::initial_tooltip(&rename, &tr(lang, "todos.rename"));
    {
        let body = body.clone();
        let item = item.clone();
        rename.connect_clicked(move |_| {
            let entry = gtk4::Entry::new();
            entry.set_text(&item.text);
            entry.set_hexpand(true);
            let item = item.clone();
            entry.connect_activate(move |e| {
                let new_text = e.text().to_string();
                let item = item.clone();
                with_app_state_mut(move |s| s.todo_edit_action(&item, TodoLineEdit::Rename(new_text)));
            });
            while let Some(child) = body.first_child() {
                body.remove(&child);
            }
            body.append(&entry);
            entry.grab_focus();
        });
    }
    row.append(&rename);

    let delete = gtk4::Button::from_icon_name("user-trash-symbolic");
    delete.add_css_class("flat");
    compat::initial_tooltip(&delete, &tr(lang, "todos.delete"));
    let item = item.clone();
    delete.connect_clicked(move |_| {
        let item = item.clone();
        with_app_state_mut(move |s| s.todo_edit_action(&item, TodoLineEdit::Delete));
    });
    row.append(&delete);
    list.append(&row);
}

/// Recursive renderer for the project tree — mirrors `ProjectTreeRows` in
/// `ProjectSidebarView.swift`. Directories toggle collapse state (tracked
/// in `WorkspaceModel::collapsed_project_dirs`); files activate documents.
fn append_project_node(
    list: &gtk4::ListBox,
    node: &project_feature::ProjectFileNode,
    depth: u32,
    root: &Option<PathBuf>,
    model: &crate::model::WorkspaceModel,
) {
    let indent = 8 + (depth as i32) * 24;
    let row = gtk4::Box::new(gtk4::Orientation::Horizontal, 7);
    row.set_margin_start(indent);
    row.set_margin_end(8);
    row.set_margin_top(3);
    row.set_margin_bottom(3);

    if node.is_directory {
        let collapsed = model.collapsed_project_dirs.contains(&node.path);
        let disclosure = gtk4::Image::from_icon_name(if collapsed {
            "pan-end-symbolic"
        } else {
            "pan-down-symbolic"
        });
        let icon = gtk4::Image::from_icon_name("folder-symbolic");
        let name = gtk4::Label::new(Some(&node.name));
        name.set_xalign(0.0);
        name.set_hexpand(true);
        name.set_ellipsize(gtk4::pango::EllipsizeMode::Middle);
        row.append(&disclosure);
        row.append(&icon);
        row.append(&name);
        let dir_path = node.path.clone();
        let gesture = gtk4::GestureClick::new();
        // The whole row (disclosure, icon, name) toggles. The rebuild waits
        // for idle so the clicked row isn't destroyed mid-gesture.
        gesture.connect_released(move |_, _, _, _| {
            let dir_path = dir_path.clone();
            glib::idle_add_local_once(move || {
                with_app_state_mut(move |s| {
                    s.model.toggle_project_dir(&dir_path);
                    s.refresh_sidebar();
                });
            });
        });
        row.add_controller(gesture);
        list.append(&row);
        if !collapsed {
            for child in node.children.as_deref().unwrap_or(&[]) {
                append_project_node(list, child, depth + 1, root, model);
            }
        }
        return;
    }

    let url = root
        .as_ref()
        .map(|r| r.join(&node.path))
        .unwrap_or_else(|| PathBuf::from(&node.path));
    // Sources activate in the editor; every other listed extension is a
    // figure that opens in the system viewer.
    let is_source = WorkspaceModel::is_source_file(&url);
    let icon = gtk4::Image::from_icon_name(if !is_source {
        "image-x-generic-symbolic"
    } else if url.extension().map(|e| e == "bib").unwrap_or(false) {
        "accessories-dictionary-symbolic"
    } else {
        "x-office-document-symbolic"
    });
    // Spacer keeps file labels aligned under the directory labels' names —
    // files have no disclosure triangle.
    let spacer = gtk4::Label::new(None);
    spacer.set_width_chars(1);
    let name = gtk4::Label::new(Some(&node.name));
    name.set_xalign(0.0);
    name.set_hexpand(true);
    name.set_ellipsize(gtk4::pango::EllipsizeMode::Middle);
    row.append(&spacer);
    row.append(&icon);
    row.append(&name);
    if is_source && model.pinned_build_target.as_ref() == Some(&url) {
        row.append(&gtk4::Image::from_icon_name("emblem-important-symbolic"));
    } else if is_source && model.automatic_build_target.as_ref() == Some(&url) {
        // `hammer` — Adwaita's engineering icon marks the inferred main
        // document like the SF Symbol does.
        row.append(&gtk4::Image::from_icon_name(
            "applications-engineering-symbolic",
        ));
    }
    if model.active_document_url.as_ref() == Some(&url) {
        row.add_css_class("pitex-tab-active");
    }
    let gesture = gtk4::GestureClick::new();
    gesture.connect_released(move |_, _, _, _| {
        let url = url.clone();
        with_app_state_mut(move |s| {
            if WorkspaceModel::is_source_file(&url) {
                s.activate_document(url);
            } else {
                s.open_external(&url);
            }
        });
    });
    row.add_controller(gesture);
    list.append(&row);
    for child in node.children.as_deref().unwrap_or(&[]) {
        append_project_node(list, child, depth + 1, root, model);
    }
}

/// The tab `offset` places from `active`, wrapping; None with fewer than two tabs.
fn adjacent_document(open: &[PathBuf], active: Option<&PathBuf>, offset: isize) -> Option<PathBuf> {
    let index = open.iter().position(|url| Some(url) == active)?;
    (open.len() > 1).then(|| open[(index as isize + offset).rem_euclid(open.len() as isize) as usize].clone())
}

#[cfg(test)]
mod tab_navigation_tests {
    use super::adjacent_document;
    use std::path::PathBuf;

    #[test]
    fn adjacent_document_wraps_both_ways() {
        let tabs: Vec<PathBuf> = ["a.tex", "b.tex", "c.tex"].map(PathBuf::from).to_vec();
        assert_eq!(adjacent_document(&tabs, Some(&tabs[2]), 1), Some(tabs[0].clone()));
        assert_eq!(adjacent_document(&tabs, Some(&tabs[0]), -1), Some(tabs[2].clone()));
        assert_eq!(adjacent_document(&tabs, Some(&tabs[1]), 1), Some(tabs[2].clone()));
        assert_eq!(adjacent_document(&tabs[..1], Some(&tabs[0]), 1), None);
        assert_eq!(adjacent_document(&tabs, None, 1), None);
    }
}

fn dialect_for(url: Option<&Path>) -> TeXDialect {
    match url.and_then(|u| u.extension()).and_then(|e| e.to_str()) {
        Some("bib") => TeXDialect::Bibtex,
        _ => TeXDialect::Latex,
    }
}

/// Only bare Shift+Return/KP_Enter triggers a build — any other modifier
/// set keeps its existing behaviour, and Caps Lock must not block it.
pub fn shift_return_is_build(key: gdk::Key, state: gdk::ModifierType) -> bool {
    let mods = state
        & (gdk::ModifierType::SHIFT_MASK
            | gdk::ModifierType::CONTROL_MASK
            | gdk::ModifierType::ALT_MASK
            | gdk::ModifierType::SUPER_MASK
            | gdk::ModifierType::HYPER_MASK
            | gdk::ModifierType::META_MASK);
    matches!(key, gdk::Key::Return | gdk::Key::KP_Enter)
        && mods == gdk::ModifierType::SHIFT_MASK
}

/// `state` without the Ctrl and Alt that picked the character. Windows sends
/// AltGr as Ctrl+Alt, and GTK then reports both as `consumed`; for some keys
/// it does so whatever is held (R11W-01).
pub(crate) fn without_altgr(state: gdk::ModifierType, consumed: gdk::ModifierType) -> gdk::ModifierType {
    let altgr = gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::ALT_MASK;
    if (state & consumed).contains(altgr) {
        state.difference(altgr)
    } else {
        state
    }
}

/// The modifiers the layout used for the key press `keys` is handling.
fn consumed_modifiers(keys: &gtk4::EventControllerKey) -> gdk::ModifierType {
    keys.current_event()
        .and_then(|event| event.downcast::<gdk::KeyEvent>().ok())
        .map_or(gdk::ModifierType::empty(), |event| event.consumed_modifiers())
}

/// Puts the line of `top` at the top of a `view` that has no size yet, or the
/// caret in the middle when a jump moves it first. GtkTextView spends a scroll
/// asked for before its first layout on the empty area, and one asked for later
/// stops short while it measures the lines above. It measures them from the
/// top down, so the value is right once the target line has a height and a
/// page of lines follows it.
fn scroll_at_first_layout(view: &sourceview5::View, top: gtk4::TextMark) {
    let Some(adjustment) = view.vadjustment() else { return };
    let caret = view.buffer().cursor_position();
    let handler = Rc::new(Cell::new(None::<glib::SignalHandlerId>));
    let finish = {
        let (adjustment, handler, top) = (adjustment.downgrade(), handler.clone(), top.clone());
        move || {
            if let (Some(adjustment), Some(handler)) = (adjustment.upgrade(), handler.take()) {
                adjustment.disconnect(handler);
            }
            if let Some(buffer) = top.buffer() {
                buffer.delete_mark(&top);
            }
        }
    };
    let view = view.downgrade();
    let short = Cell::new(false);
    let scroll = move || {
        let view = view.upgrade().filter(|view| top.buffer().as_ref() == Some(&view.buffer()));
        let Some((view, adjustment)) = view.and_then(|view| Some((view.clone(), view.vadjustment()?))) else {
            return finish();
        };
        let (buffer, page) = (view.buffer(), adjustment.page_size());
        let jumped = buffer.cursor_position() != caret;
        let target = buffer.iter_at_mark(&if jumped { buffer.get_insert() } else { top.clone() });
        let (y, height) = view.line_yrange(&target);
        if page <= 0.0 || height == 0 {
            return;
        }
        let (y, height, shown) = (f64::from(y), f64::from(height), adjustment.value());
        let wanted = match jumped {
            false => y,
            true if (shown..=shown + page - height).contains(&y) => shown,
            true => (y - (page - height) / 2.0).max(0.0),
        };
        adjustment.set_value(wanted);
        if adjustment.value() >= wanted {
            finish();
        } else if !short.replace(true) {
            // Runs when every line is measured: that work has a higher priority.
            glib::idle_add_local_once(finish.clone());
        }
    };
    // Before the next frame, but not inside GtkTextView's own update, which
    // would put back the value it had computed.
    let scroll = Rc::new(scroll);
    let queued = Rc::new(Cell::new(false));
    handler.set(Some(adjustment.connect_changed(move |_| {
        if !queued.replace(true) {
            let (scroll, queued) = (scroll.clone(), queued.clone());
            glib::idle_add_local_full(glib::Priority::HIGH_IDLE, move || {
                queued.set(false);
                scroll();
                glib::ControlFlow::Break
            });
        }
    })));
}

/// The key controllers on `view`, GtkTextView's own included.
pub(crate) fn key_controllers(view: &impl IsA<gtk4::Widget>) -> impl Iterator<Item = gtk4::EventControllerKey> {
    let controllers = view.observe_controllers();
    (0..controllers.n_items()).filter_map(move |i| controllers.item(i).and_downcast())
}

/// Vim is on and waits for a command. Its NORMAL, VISUAL and REPLACE modes
/// draw the overwrite caret, INSERT does not.
fn vim_takes_keys(view: &sourceview5::View) -> bool {
    view.overwrites()
        && key_controllers(view).any(|keys| keys.im_context().is_some_and(|im| im.is::<sourceview5::VimIMContext>()))
}

/// Offers the key press to the input method composing in `view`. False when it
/// has no use for the key: the composed text is then in the buffer, and the
/// caller goes on with what the key does in the app.
pub(crate) fn input_method_takes(keys: &gtk4::EventControllerKey, view: &impl IsA<gtk4::TextView>) -> bool {
    keys.current_event().is_some_and(|event| view.im_context_filter_keypress(&event))
}

/// Gives a character typed with Windows' AltGr to the focused widget before
/// the app shortcuts see it. They ignore consumed modifiers, so AltGr+ß, the
/// German `\`, was Ctrl+\ to them and split the editor. GTK runs the
/// controller added last first.
fn install_altgr_keys(window: &impl IsA<gtk4::Widget>) {
    let keys = gtk4::EventControllerKey::new();
    keys.set_propagation_phase(gtk4::PropagationPhase::Capture);
    keys.connect_key_pressed(|keys, _, _, state| {
        let typed = without_altgr(state, consumed_modifiers(keys)) != state;
        let focus = keys.widget().root().and_then(|root| root.focus());
        match focus {
            Some(focus) if typed && keys.forward(&focus) => glib::Propagation::Stop,
            _ => glib::Propagation::Proceed,
        }
    });
    window.add_controller(keys);
}

/// Shift+Return in the editor runs the build — an `EventControllerKey` on
/// the source view, not an app accel, so it exists only while the editor
/// has focus. An input method that is `composing` gets the key first, and the
/// completion popup keeps Return-accept while it is visible.
pub fn install_build_key(
    view: &sourceview5::View,
    composing: Rc<dyn Fn() -> bool>,
    build: Rc<dyn Fn()>,
) -> gtk4::EventControllerKey {
    let popup_visible = completion_popup_flag(view);
    let keys = gtk4::EventControllerKey::new();
    keys.set_propagation_phase(gtk4::PropagationPhase::Capture);
    let weak = view.downgrade();
    keys.connect_key_pressed(move |keys, key, _code, state| {
        let Some(view) = weak.upgrade() else { return glib::Propagation::Proceed };
        if !shift_return_is_build(key, state) || popup_visible.get() {
            return glib::Propagation::Proceed;
        }
        if composing() && input_method_takes(keys, &view) {
            return glib::Propagation::Stop;
        }
        build();
        glib::Propagation::Stop
    });
    view.add_controller(keys.clone().upcast::<gtk4::EventController>());
    keys
}

/// Auto-closing delimiters (`editor_feature::auto_pair`). Backspace, a
/// delimiter typed over a selection, and a closer stepping over its twin
/// are handled on the key press. An opener typed at a caret pairs when the
/// view inserts it, so the input method still sees the key and a fullwidth
/// `（` never pairs. Paste and programmatic inserts never pair. `enabled` is
/// false while an IM is composing or the setting is off.
pub fn install_auto_pair_key(view: &sourceview5::View, enabled: Rc<dyn Fn() -> bool>) -> gtk4::EventControllerKey {
    let typed = Rc::new(Cell::new(None));
    let buffer = view.buffer();
    compat::disconnect_with_view(view, &buffer, connect_auto_pair_insert(&buffer, typed.clone()));
    let keys = gtk4::EventControllerKey::new();
    keys.set_propagation_phase(gtk4::PropagationPhase::Capture);
    let weak = view.downgrade();
    keys.connect_key_pressed(move |keys, key, _code, state| {
        let state = without_altgr(state, consumed_modifiers(keys));
        let commands = gdk::ModifierType::CONTROL_MASK
            | gdk::ModifierType::ALT_MASK
            | gdk::ModifierType::SUPER_MASK
            | gdk::ModifierType::HYPER_MASK
            | gdk::ModifierType::META_MASK;
        let ch = if key == gdk::Key::BackSpace { None } else { key.to_unicode().filter(|c| "{[($)]}".contains(*c)) };
        let Some(view) = weak.upgrade() else { return glib::Propagation::Proceed };
        if state.intersects(commands)
            || (ch.is_none() && key != gdk::Key::BackSpace)
            || !view.is_editable()
            || !enabled()
        {
            return glib::Propagation::Proceed;
        }
        let buffer = view.buffer();
        if auto_pair(&buffer, ch) {
            view.scroll_mark_onscreen(&buffer.get_insert());
            return glib::Propagation::Stop;
        }
        if let (Some(ch), false) = (ch, buffer.has_selection()) {
            // The insert this key produces, if it commits now; an IM that
            // commits later or commits something else never pairs.
            typed.set(Some(ch));
            let typed = typed.clone();
            glib::idle_add_local_once(move || typed.set(None));
            return glib::Propagation::Proceed;
        }
        glib::Propagation::Proceed
    });
    view.add_controller(keys.clone().upcast::<gtk4::EventController>());
    keys
}

/// Tracks whether the completion popup is showing, which owns Return.
fn completion_popup_flag(view: &sourceview5::View) -> Rc<Cell<bool>> {
    let popup_visible = Rc::new(Cell::new(false));
    {
        let flag = popup_visible.clone();
        view.completion().connect_show(move |_| flag.set(true));
    }
    {
        let flag = popup_visible.clone();
        view.completion().connect_hide(move |_| flag.set(false));
    }
    popup_visible
}

/// The document's own line break (`tex_domain::line_end::line_break`), read
/// where its first line ends.
pub(crate) fn document_line_break(buffer: &gtk4::TextBuffer) -> &'static str {
    let mut end = buffer.start_iter();
    if !end.ends_line() {
        end.forward_to_line_end();
    }
    let mut next = end;
    next.forward_line();
    tex_domain::line_end::line_break(&buffer.text(&end, &next, true))
}

/// Gives the newline a Return key types the document's own line break.
/// GtkSourceView inserts LF, then indents. `typed` is set while such a key
/// is handled; a paste or an undo inserts its newlines as they are.
fn connect_newline_insert(buffer: &gtk4::TextBuffer, typed: Rc<Cell<bool>>) -> glib::SignalHandlerId {
    buffer.connect_insert_text(move |buffer, at, text| {
        if text != "\n" || !typed.take() {
            return;
        }
        let line_break = document_line_break(buffer);
        if line_break != "\n" {
            buffer.stop_signal_emission_by_name("insert-text");
            buffer.insert(at, line_break);
        }
    })
}

/// Plain Return on an `\item` line continues (or, when empty, ends) the
/// list — `listItemNewline`, as one user action. Same guards as
/// `install_build_key`; every other Return keeps GtkSourceView's newline,
/// in the document's line break (R11W-11).
pub fn install_list_item_key(
    view: &sourceview5::View,
    composing: Rc<dyn Fn() -> bool>,
    yields: Rc<dyn Fn() -> bool>,
) -> gtk4::EventControllerKey {
    let popup_visible = completion_popup_flag(view);
    let typed = Rc::new(Cell::new(false));
    let buffer = view.buffer();
    compat::disconnect_with_view(view, &buffer, connect_newline_insert(&buffer, typed.clone()));
    let keys = gtk4::EventControllerKey::new();
    keys.set_propagation_phase(gtk4::PropagationPhase::Capture);
    keys.connect_key_pressed(move |keys, key, _code, state| {
        if matches!(key, gdk::Key::Return | gdk::Key::KP_Enter | gdk::Key::ISO_Enter) {
            typed.set(true);
            let typed = typed.clone();
            glib::idle_add_local_once(move || typed.set(false));
        }
        let chord = state
            & (gdk::ModifierType::SHIFT_MASK
                | gdk::ModifierType::CONTROL_MASK
                | gdk::ModifierType::ALT_MASK
                | gdk::ModifierType::SUPER_MASK
                | gdk::ModifierType::HYPER_MASK
                | gdk::ModifierType::META_MASK);
        let Ok(view) = keys.widget().downcast::<sourceview5::View>() else {
            return glib::Propagation::Proceed;
        };
        let Some(buffer) = view.buffer().downcast::<sourceview5::Buffer>().ok() else {
            return glib::Propagation::Proceed;
        };
        if !matches!(key, gdk::Key::Return | gdk::Key::KP_Enter)
            || !chord.is_empty()
            || yields()
            || popup_visible.get()
            || !view.is_editable()
        {
            return glib::Propagation::Proceed;
        }
        if composing() && input_method_takes(keys, &view) {
            return glib::Propagation::Stop;
        }
        if buffer.has_selection() {
            return glib::Propagation::Proceed;
        }
        let caret = buffer.iter_at_mark(&buffer.get_insert());
        let mut line_start = caret;
        line_start.set_line_offset(0);
        // Most lines have no `\item`; skip copying the whole buffer for them.
        if !buffer.text(&line_start, &caret, true).trim_start().starts_with("\\item") {
            return glib::Propagation::Proceed;
        }
        let text = buffer.text(&buffer.start_iter(), &buffer.end_iter(), true);
        let caret16 = gtk_editor_adapter::char_offset_to_utf16(&text, caret.offset() as usize);
        let Some(edit) = editor_feature::editor_text::list_item_newline(&text, caret16) else {
            return glib::Propagation::Proceed;
        };
        apply_selection_edit(&buffer, &edit);
        view.scroll_mark_onscreen(&buffer.get_insert());
        glib::Propagation::Stop
    });
    view.add_controller(keys.clone().upcast::<gtk4::EventController>());
    keys
}

struct GtkSnippetSession {
    span: (gtk4::TextMark, gtk4::TextMark),
    stops: Vec<(gtk4::TextMark, gtk4::TextMark)>,
    current: usize,
}

impl GtkSnippetSession {
    fn clear(self, buffer: &gtk4::TextBuffer) {
        buffer.delete_mark(&self.span.0);
        buffer.delete_mark(&self.span.1);
        for (s, e) in self.stops {
            buffer.delete_mark(&s);
            buffer.delete_mark(&e);
        }
    }

    fn select_current(&self, buffer: &gtk4::TextBuffer, view: &sourceview5::View) {
        let (s, e) = &self.stops[self.current];
        let start = buffer.iter_at_mark(s);
        let end = buffer.iter_at_mark(e);
        buffer.select_range(&start, &end);
        view.scroll_mark_onscreen(&buffer.get_insert());
    }
}

/// Tab expands a snippet trigger before the caret and steps through its tab
/// stops (`Shift+Tab` previous, `Escape` exits). Uses `TextMark` pairs so edits
/// inside a stop automatically shift later stops. Multi-line Tab-indent keeps
/// its default behaviour when no trigger or session applies.
pub fn install_snippet_key(
    view: &sourceview5::View,
    composing: Rc<dyn Fn() -> bool>,
    yields: Rc<dyn Fn() -> bool>,
    snippets_text: Rc<dyn Fn() -> String>,
) -> gtk4::EventControllerKey {
    let popup_visible = Rc::new(Cell::new(false));
    {
        let flag = popup_visible.clone();
        view.completion().connect_show(move |_| flag.set(true));
    }
    {
        let flag = popup_visible.clone();
        view.completion().connect_hide(move |_| flag.set(false));
    }
    let session: Rc<RefCell<Option<GtkSnippetSession>>> = Rc::new(RefCell::new(None));
    let navigating = Rc::new(Cell::new(false));
    {
        let session = session.clone();
        let navigating = navigating.clone();
        let buffer = view.buffer();
        let handler = buffer.connect_mark_set(move |buffer, location, mark| {
            if navigating.get() || mark != &buffer.get_insert() {
                return;
            }
            let outside = session.borrow().as_ref().is_some_and(|s| {
                let start = buffer.iter_at_mark(&s.span.0).offset();
                let end = buffer.iter_at_mark(&s.span.1).offset();
                let at = location.offset();
                at < start || at > end
            });
            if outside {
                if let Some(old) = session.borrow_mut().take() {
                    old.clear(buffer);
                }
            }
        });
        compat::disconnect_with_view(view, &buffer, handler);
    }
    let keys = gtk4::EventControllerKey::new();
    keys.set_propagation_phase(gtk4::PropagationPhase::Capture);
    let weak = view.downgrade();
    keys.connect_key_pressed(move |keys, key, _code, state| {
        let forbidden = gdk::ModifierType::CONTROL_MASK
            | gdk::ModifierType::ALT_MASK
            | gdk::ModifierType::SUPER_MASK
            | gdk::ModifierType::HYPER_MASK
            | gdk::ModifierType::META_MASK;
        let Some(view) = weak.upgrade() else { return glib::Propagation::Proceed };
        let ghost_visible = UI.with(|ui| ui.ghost_label.borrow().as_ref().is_some_and(|l| l.is_visible()));
        if state.intersects(forbidden) || !view.is_editable() || yields() || popup_visible.get() || ghost_visible {
            return glib::Propagation::Proceed;
        }
        if composing() {
            if !matches!(key, gdk::Key::Tab | gdk::Key::ISO_Left_Tab) {
                return glib::Propagation::Proceed;
            }
            if input_method_takes(keys, &view) {
                return glib::Propagation::Stop;
            }
        }
        let buffer = view.buffer();
        if key == gdk::Key::Escape {
            if let Some(old) = session.borrow_mut().take() {
                old.clear(&buffer);
                return glib::Propagation::Stop;
            }
            return glib::Propagation::Proceed;
        }
        let is_backtab = key == gdk::Key::ISO_Left_Tab
            || (key == gdk::Key::Tab && state.contains(gdk::ModifierType::SHIFT_MASK));
        if is_backtab {
            let mut active = session.borrow_mut();
            if let Some(s) = active.as_mut() {
                if s.current > 0 {
                    s.current -= 1;
                }
                navigating.set(true);
                s.select_current(&buffer, &view);
                navigating.set(false);
                return glib::Propagation::Stop;
            }
            return glib::Propagation::Proceed;
        }
        if key != gdk::Key::Tab || state.contains(gdk::ModifierType::SHIFT_MASK) {
            return glib::Propagation::Proceed;
        }
        if session.borrow().is_some() {
            let finish = {
                let mut active = session.borrow_mut();
                let s = active.as_mut().unwrap();
                if s.current + 1 < s.stops.len() {
                    s.current += 1;
                    navigating.set(true);
                    s.select_current(&buffer, &view);
                    navigating.set(false);
                    s.current + 1 == s.stops.len()
                } else {
                    true
                }
            };
            if finish {
                if let Some(old) = session.borrow_mut().take() {
                    old.clear(&buffer);
                }
            }
            return glib::Propagation::Stop;
        }
        if buffer.has_selection() {
            return glib::Propagation::Proceed;
        }
        let caret = buffer.iter_at_mark(&buffer.get_insert());
        let mut line_start = caret;
        line_start.set_line_offset(0);
        let before = buffer.text(&line_start, &caret, false).to_string();
        let (snippets, _) = editor_feature::snippets::parse_library(&snippets_text());
        let Some(snippet) = editor_feature::snippets::snippet_for_trigger(&before, &snippets) else {
            return glib::Propagation::Proceed;
        };
        let indent_len = before.len() - before.trim_start_matches([' ', '\t']).len();
        let indent = &before[..indent_len];
        let parsed = editor_feature::snippets::parse_body(&snippet.body, indent, document_line_break(&buffer));
        let trigger_chars = snippet.trigger.chars().count() as i32;
        let insert_offset = caret.offset() - trigger_chars;
        buffer.begin_user_action();
        let mut del_start = buffer.iter_at_offset(insert_offset);
        let mut del_end = caret;
        buffer.delete(&mut del_start, &mut del_end);
        let mut at = buffer.iter_at_offset(insert_offset);
        buffer.insert(&mut at, &parsed.text);
        buffer.end_user_action();
        let span_start = buffer.create_mark(None, &buffer.iter_at_offset(insert_offset), true);
        let span_end = buffer.create_mark(
            None,
            &buffer.iter_at_offset(insert_offset + parsed.text.chars().count() as i32),
            false,
        );
        let stops: Vec<(gtk4::TextMark, gtk4::TextMark)> = parsed
            .stops
            .iter()
            .enumerate()
            .map(|(idx, r)| {
                let s_off = insert_offset + parsed.text[..r.start].chars().count() as i32;
                let e_off = insert_offset + parsed.text[..r.end].chars().count() as i32;
                // Only stop 0 uses left-gravity start so adjacent empty stops ($1$2 / $1$0)
                // shift past text typed in stop 0 instead of swallowing it.
                (
                    buffer.create_mark(None, &buffer.iter_at_offset(s_off), idx == 0),
                    buffer.create_mark(None, &buffer.iter_at_offset(e_off), false),
                )
            })
            .collect();
        let new_session = GtkSnippetSession { span: (span_start, span_end), stops, current: 0 };
        navigating.set(true);
        new_session.select_current(&buffer, &view);
        navigating.set(false);
        if new_session.stops.len() > 1 {
            *session.borrow_mut() = Some(new_session);
        } else {
            new_session.clear(&buffer);
        }
        glib::Propagation::Stop
    });
    view.add_controller(keys.clone().upcast::<gtk4::EventController>());
    keys
}

/// Pairs an opener as the view inserts it at the caret, when it is the
/// character the key press announced in `typed`.
pub fn connect_auto_pair_insert(buffer: &gtk4::TextBuffer, typed: Rc<Cell<Option<char>>>) -> glib::SignalHandlerId {
    use editor_feature::auto_pair::{self, PairAction};
    buffer.connect_insert_text(move |buffer, at, text| {
        let Some(ch) = typed.get() else { return };
        let mut chars = text.chars();
        if chars.next() != Some(ch) || chars.next().is_some() || buffer.iter_at_mark(&buffer.get_insert()) != *at {
            return;
        }
        typed.set(None);
        let mut line_start = *at;
        line_start.set_line_offset(0);
        let mut line_end = *at;
        if !line_end.ends_line() {
            line_end.forward_to_line_end();
        }
        let before = buffer.text(&line_start, at, true);
        let after = buffer.text(at, &line_end, true);
        let Some(PairAction::Surround { close, .. }) = auto_pair::typed(&before, "", &after, ch) else { return };
        // This insert is replaced by closer-then-opener, so the opener is the
        // last text in and opens completion (`\cite{`) as an unpaired one does.
        buffer.stop_signal_emission_by_name("insert-text");
        let caret = at.offset();
        buffer.insert(&mut buffer.iter_at_offset(caret), close);
        buffer.place_cursor(&buffer.iter_at_offset(caret));
        buffer.insert_at_cursor(text);
    })
}

/// Backspace (`typed` is None), a delimiter typed over a selection, or a
/// closer that steps over its twin, as one undo step. False leaves the key
/// to the view.
pub fn auto_pair(buffer: &gtk4::TextBuffer, typed: Option<char>) -> bool {
    use editor_feature::auto_pair::{self, PairAction};
    let (start, end) = buffer.selection_bounds().unwrap_or_else(|| {
        let at = buffer.iter_at_mark(&buffer.get_insert());
        (at, at)
    });
    let mut line_start = start;
    line_start.set_line_offset(0);
    let mut line_end = end;
    if !line_end.ends_line() {
        line_end.forward_to_line_end();
    }
    let before = buffer.text(&line_start, &start, true);
    let selected = buffer.text(&start, &end, true);
    let after = buffer.text(&end, &line_end, true);
    let action = match typed {
        Some(ch) => auto_pair::typed(&before, &selected, &after, ch),
        None if selected.is_empty() => auto_pair::backspace(&before, &after),
        None => None,
    };
    let (from, to) = (start.offset(), end.offset());
    match action {
        // A pair at a caret goes in when the view inserts the opener.
        Some(PairAction::Surround { .. }) if selected.is_empty() => false,
        Some(PairAction::Surround { open, close }) => {
            let inner = selected.chars().count() as i32;
            buffer.begin_user_action();
            buffer.insert(&mut buffer.iter_at_offset(to), close);
            buffer.insert(&mut buffer.iter_at_offset(from), &open.to_string());
            buffer.select_range(&buffer.iter_at_offset(from + 1), &buffer.iter_at_offset(from + 1 + inner));
            buffer.end_user_action();
            true
        }
        Some(PairAction::DeletePair { after }) => {
            buffer.begin_user_action();
            buffer.delete(&mut buffer.iter_at_offset(from - 1), &mut buffer.iter_at_offset(from + after as i32));
            buffer.end_user_action();
            true
        }
        Some(PairAction::TypeOver) => {
            buffer.place_cursor(&buffer.iter_at_offset(to + 1));
            true
        }
        Some(PairAction::TypeOverEscaped) => {
            buffer.begin_user_action();
            buffer.delete(&mut buffer.iter_at_offset(from - 1), &mut buffer.iter_at_offset(from));
            buffer.place_cursor(&buffer.iter_at_offset(from + 1));
            buffer.end_user_action();
            true
        }
        _ => false,
    }
}

#[cfg(test)]
mod auto_pair_tests {
    use super::*;

    fn caret_text(buffer: &gtk4::TextBuffer) -> String {
        let mut text = buffer.text(&buffer.start_iter(), &buffer.end_iter(), true).to_string();
        let (start, end) = buffer.selection_bounds().map_or_else(
            || { let at = buffer.iter_at_mark(&buffer.get_insert()).offset() as usize; (at, at) },
            |(s, e)| (s.offset() as usize, e.offset() as usize),
        );
        let byte = |chars: usize| text.char_indices().nth(chars).map_or(text.len(), |(b, _)| b);
        if start == end {
            text.insert(byte(start), '‸');
        } else {
            let (s, e) = (byte(start), byte(end));
            text.insert(e, '»');
            text.insert(s, '«');
        }
        text
    }

    /// What the key controller and the view do for one typed key.
    fn type_key(buffer: &gtk4::TextBuffer, typed: &Rc<Cell<Option<char>>>, ch: char) {
        if auto_pair(buffer, Some(ch)) {
            return;
        }
        typed.set(Some(ch));
        buffer.begin_user_action();
        buffer.delete_selection(true, true);
        buffer.insert_at_cursor(&ch.to_string());
        buffer.end_user_action();
        typed.set(None);
        while glib::MainContext::default().iteration(false) {}
    }

    #[test]
    #[ignore = "requires a GTK display (use xvfb-run)"]
    fn typed_delimiters_pair_with_the_insert_and_undo_in_one_step() {
        gtk4::init().unwrap();
        let source = sourceview5::Buffer::new(None);
        let buffer: &gtk4::TextBuffer = source.upcast_ref();
        let typed = Rc::new(Cell::new(None));
        connect_auto_pair_insert(buffer, typed.clone());

        buffer.set_text("x = \nnext");
        buffer.place_cursor(&buffer.iter_at_offset(4));
        type_key(buffer, &typed, '$');
        assert_eq!(caret_text(buffer), "x = $‸$\nnext");
        type_key(buffer, &typed, '$');
        assert_eq!(caret_text(buffer), "x = $$‸\nnext");
        buffer.set_text("x = \nnext");
        buffer.place_cursor(&buffer.iter_at_offset(4));
        type_key(buffer, &typed, '(');
        assert_eq!(caret_text(buffer), "x = (‸)\nnext");
        buffer.undo();
        assert_eq!(caret_text(buffer), "x = ‸\nnext");
        type_key(buffer, &typed, '$');
        assert!(auto_pair(buffer, None));
        assert_eq!(caret_text(buffer), "x = ‸\nnext");

        buffer.set_text("\\");
        buffer.place_cursor(&buffer.end_iter());
        type_key(buffer, &typed, '[');
        type_key(buffer, &typed, 'x');
        type_key(buffer, &typed, '\\');
        type_key(buffer, &typed, ']');
        assert_eq!(caret_text(buffer), "\\[x\\]‸");

        buffer.set_text("\\textbf 한글");
        buffer.select_range(&buffer.iter_at_offset(8), &buffer.iter_at_offset(10));
        type_key(buffer, &typed, '{');
        assert_eq!(caret_text(buffer), "\\textbf {«한글»}");
        buffer.undo();
        assert_eq!(buffer.text(&buffer.start_iter(), &buffer.end_iter(), true), "\\textbf 한글");

        // Paste and IM commits arrive without an announced key: no pairing.
        buffer.set_text("");
        buffer.insert_at_cursor("(");
        assert_eq!(caret_text(buffer), "(‸");
        buffer.set_text("");
        typed.set(Some('('));
        buffer.insert_at_cursor("（");
        typed.set(None);
        while glib::MainContext::default().iteration(false) {}
        assert_eq!(caret_text(buffer), "（‸");
    }
}

/// Applies a UTF-16 `SelectionEdit` as one user action (one undo step),
/// then selects `edit.selection`.
fn apply_selection_edit(buffer: &sourceview5::Buffer, edit: &editor_feature::editor_text::SelectionEdit) {
    crate::search::apply_utf16_edits(buffer, &[(edit.range.clone(), edit.replacement.clone())]);
    let text = buffer.text(&buffer.start_iter(), &buffer.end_iter(), true);
    let at = |utf16| buffer.iter_at_offset(gtk_editor_adapter::utf16_offset_to_char_offset(&text, utf16) as i32);
    buffer.select_range(&at(edit.selection.start), &at(edit.selection.end));
}

fn token_kinds() -> Vec<language_core::LanguageTokenKind> {
    use language_core::LanguageTokenKind as K;
    vec![
        K::ControlSequence(String::new()),
        K::Comment(String::new()),
        K::LeftBrace,
        K::RightBrace,
        K::Whitespace(String::new()),
        K::Text(String::new()),
        K::BibEntryMarker,
        K::Punctuation(String::new()),
        K::EnvironmentName(String::new()),
        K::Math(String::new()),
    ]
}

fn color_role_for(kind: &language_core::LanguageTokenKind) -> AppearanceColorRole {
    use language_core::LanguageTokenKind as K;
    match kind {
        K::ControlSequence(_) => AppearanceColorRole::Commands,
        K::Comment(_) => AppearanceColorRole::Comments,
        K::LeftBrace | K::RightBrace | K::Punctuation(_) => AppearanceColorRole::Braces,
        K::EnvironmentName(_) => AppearanceColorRole::Environments,
        K::Math(_) => AppearanceColorRole::Math,
        K::BibEntryMarker => AppearanceColorRole::Commands,
        _ => AppearanceColorRole::BodyText,
    }
}

/// Generate a GtkSourceView style scheme from the appearance palette — the
/// native mechanism covering gutter, line numbers, selection and tokens.
fn style_scheme_xml(
    appearance: &AppearanceSettings,
    prefs: &crate::settings::Preferences,
) -> String {
    let hex = |role: AppearanceColorRole| appearance.stored_hex(prefs, role);
    // GtkSourceView draws `search-match` behind the glyphs. A translucent
    // fold-accent wash stays readable in light and dark themes; the current
    // occurrence is a separate higher-priority tag (see `EditorSearch`).
    let find_wash = sourceview_rgba(&hex(AppearanceColorRole::FoldAccent), 0.28);
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<style-scheme id="pitex-dynamic" _name="Pitex" version="1.0">
  <author>Pitex</author>
  <color name="bg" value="{bg}"/>
  <color name="fg" value="{fg}"/>
  <color name="gutter" value="{gutter}"/>
  <color name="linenr" value="{linenr}"/>
  <color name="command" value="{command}"/>
  <color name="env" value="{env}"/>
  <color name="math" value="{math}"/>
  <color name="brace" value="{brace}"/>
  <color name="comment" value="{comment}"/>
  <color name="bracket" value="{bracket}"/>
  <style name="text" foreground="fg" background="bg"/>
  <style name="background" background="bg"/>
  <style name="selection" background="bracket"/>
  <style name="current-line" background="gutter"/>
  <style name="line-numbers" foreground="linenr" background="gutter"/>
  <style name="right-margin" foreground="linenr"/>
  <style name="bracket-match" foreground="bracket" bold="true"/>
  <style name="bracket-mismatch" foreground="comment"/>
  <style name="search-match" background="{find_wash}"/>
</style-scheme>"#,
        bg = hex(AppearanceColorRole::EditorBackground),
        fg = hex(AppearanceColorRole::BodyText),
        gutter = hex(AppearanceColorRole::GutterBackground),
        linenr = hex(AppearanceColorRole::LineNumbers),
        command = hex(AppearanceColorRole::Commands),
        env = hex(AppearanceColorRole::Environments),
        math = hex(AppearanceColorRole::Math),
        brace = hex(AppearanceColorRole::Braces),
        comment = hex(AppearanceColorRole::Comments),
        bracket = hex(AppearanceColorRole::BracketMatch),
        find_wash = find_wash,
    )
}

/// GtkSourceView color literal `#rgba(r,g,b,a)` from a palette hex. Alpha on
/// the hex itself is ignored; the wash alpha is chosen for the highlight.
fn sourceview_rgba(hex: &str, alpha: f64) -> String {
    let (r, g, b, _) = crate::settings::parse_hex_color(hex).unwrap_or((1.0, 0.78, 0.24, 1.0));
    let channel = |v: f64| (v.clamp(0.0, 1.0) * 255.0).round() as u32;
    format!(
        "#rgba({},{},{},{:.2})",
        channel(r),
        channel(g),
        channel(b),
        alpha.clamp(0.0, 1.0)
    )
}

/// UTF-16 offset → (0-based line, byte column) used for forward SyncTeX.
fn utf16_to_line_col(text: &str, utf16_offset: usize) -> (usize, usize) {
    let mut units = 0usize;
    let mut line = 0usize;
    let mut line_start_units = 0usize;
    for (byte, c) in text.char_indices() {
        if units >= utf16_offset {
            break;
        }
        // TeX lines, as SyncTeX records them: LF, CRLF and a lone CR each end one.
        if tex_domain::line_end::ends_line(text.as_bytes(), byte) {
            line += 1;
            line_start_units = units + 1;
        }
        units += c.len_utf16();
    }
    (line, utf16_offset.saturating_sub(line_start_units))
}

#[cfg(test)]
#[test]
fn forward_sync_lines_count_lone_carriage_returns() {
    assert_eq!(utf16_to_line_col("a\rb\r\nc\nd", 7), (3, 0));
    assert_eq!(utf16_to_line_col("é\rbc", 4), (1, 2));
    assert_eq!(utf16_to_line_col("ab\r\n", 3), (0, 3));
}

/// Go to Line, Go to Definition and Rename Label act on the editor only
/// (Ctrl+G is cancel in nano and emacs, F2 renames in the Workspace tree),
/// so they are shortcuts of the source view, not window accelerators.
const EDITOR_SHORTCUTS: [(&str, &str); 3] = [
    ("<Control>g", "win.gotoline"),
    ("F12", "win.gotodefinition"),
    ("F2", "win.renamelabel"),
];

/// (0-based line, 0-based column in characters) → UTF-16 offset.
fn line_col_to_utf16(text: &str, line: usize, column: usize) -> usize {
    // TeX and GTK lines: LF, CRLF and a lone CR each end one.
    let utf16 = |s: &str| s.chars().map(char::len_utf16).sum::<usize>();
    let mut units = 0usize;
    for (i, (start, content_end, end)) in tex_domain::line_end::lines_with_breaks(text).enumerate() {
        if i == line {
            return units + text[start..content_end].chars().take(column).map(char::len_utf16).sum::<usize>();
        }
        units += utf16(&text[start..end]);
    }
    units
}

#[cfg(test)]
#[test]
fn jump_lines_count_lone_carriage_returns() {
    let text = "\\section{A}\r\\label{x}\rText\n\\ref{x}";
    assert_eq!(line_col_to_utf16(text, 1, 0), text.find("\\label").unwrap());
    assert_eq!(line_col_to_utf16(text, 3, 1), text.find("ref").unwrap());
    assert_eq!(line_col_to_utf16("a\r\nb", 0, 9), 1);
    assert_eq!(line_col_to_utf16("é\rb", 1, 1), 3);
    assert_eq!(line_col_to_utf16("a\n", 1, 0), 2);
    assert_eq!(line_col_to_utf16("a\n", 5, 0), 2);
}

/// `.font(.system(size:))` for labels — pt size via Pango attributes.
pub(crate) fn font_attrs(size: f64) -> gtk4::pango::AttrList {
    let attrs = gtk4::pango::AttrList::new();
    attrs.insert(gtk4::pango::AttrSize::new(
        (size * gtk4::pango::SCALE as f64) as i32,
    ));
    attrs
}

/// The meter popover: context, the token counts the backend reported, and the cost.
fn usage_details(
    lang: &str,
    meter: &crate::turn_state::ContextMeter,
    usage: &crate::turn_state::Usage,
    stats: Option<&crate::agent::PiSessionStats>,
) -> String {
    use crate::l10n::{tr, tr1, trn};
    use crate::turn_state::compact_tokens;
    let mut lines = vec![
        tr(lang, "assistant.context.title"),
        trn(lang, "assistant.context.used", &[&compact_tokens(meter.used), &compact_tokens(meter.max), &(meter.percent.round() as u64).to_string()]),
    ];
    for (key, value) in [
        ("assistant.context.input", usage.input_tokens),
        ("assistant.context.cached", usage.cached_input_tokens),
        ("assistant.context.output", usage.output_tokens),
        ("assistant.context.thinking", usage.thinking_tokens),
    ] {
        if let Some(value) = value {
            lines.push(tr1(lang, key, &compact_tokens(value)));
        }
    }
    // pi pushes nothing: its pulled totals stand in.
    if usage.input_tokens.is_none() {
        if let Some(stats) = stats.filter(|s| s.total_tokens > 0) {
            lines.push(tr1(lang, "assistant.context.total", &compact_tokens(stats.total_tokens)));
        }
    }
    let cost = usage.cost_usd.or_else(|| stats.map(|s| s.cost)).filter(|c| *c > 0.0);
    if let Some(cost) = cost {
        let text = if cost < 0.01 { format!("${cost:.4}") } else { format!("${cost:.2}") };
        lines.push(tr1(lang, "assistant.context.cost", &text));
    }
    lines.join("\n")
}

thread_local! {
    /// Tool cards the user expanded, by call id — a row rebuilt for a
    /// status or output change keeps its open/closed state.
    static EXPANDED_TOOL_CARDS: RefCell<std::collections::HashSet<String>> = RefCell::new(Default::default());
}

fn tool_kind_icon(kind: &str) -> &'static str {
    match kind {
        "shell" => "utilities-terminal-symbolic",
        "read" => "x-office-document-symbolic",
        "edit" => "document-edit-symbolic",
        "write" => "document-new-symbolic",
        "search" => "edit-find-symbolic",
        "fetch" => "network-workgroup-symbolic",
        "sub_agent" => "applications-engineering-symbolic",
        "think" => "weather-fog-symbolic",
        _ => "emblem-system-symbolic",
    }
}

fn tool_status_widget(status: crate::agent::TranscriptStatus) -> gtk4::Widget {
    use crate::agent::TranscriptStatus;
    let (icon, class, key) = match status {
        TranscriptStatus::Streaming | TranscriptStatus::Running => ("", "", "assistant.tool.status_running"),
        TranscriptStatus::Done => ("emblem-ok-symbolic", "success", "assistant.tool.status_completed"),
        TranscriptStatus::Failed => ("window-close-symbolic", "error", "assistant.tool.status_failed"),
        TranscriptStatus::Canceled => ("process-stop-symbolic", "warning", "assistant.tool.status_canceled"),
    };
    let widget: gtk4::Widget = if icon.is_empty() {
        let spinner = gtk4::Spinner::new();
        spinner.start();
        spinner.upcast()
    } else {
        let image = gtk4::Image::from_icon_name(icon);
        image.add_css_class(class);
        image.upcast()
    };
    a11y(&widget, "pitex.assistant.tool.status", key);
    widget
}

fn mono_label(text: &str, size: f64) -> gtk4::Label {
    let label = gtk4::Label::new(Some(text));
    label.set_xalign(0.0);
    label.set_wrap(true);
    label.set_wrap_mode(gtk4::pango::WrapMode::WordChar);
    label.set_selectable(true);
    label.add_css_class("monospace");
    label.set_attributes(Some(&font_attrs(size)));
    label
}

/// Unified diff lines tinted like the Git diff viewer (`git_core::parse_file_diff`
/// rows, `pitex-diff-*` classes), one column for the narrow assistant panel.
fn tool_diff_view(diff: &str, size: f64) -> gtk4::Widget {
    let column = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
    let line = |prefix: &str, text: &str, class: &str| {
        let label = mono_label(&format!("{prefix}{text}"), size);
        label.add_css_class(class);
        label.set_hexpand(true);
        column.append(&label);
    };
    for row in git_core::parse_file_diff(diff) {
        match row {
            git_core::GitDiffRow::Hunk(header) => {
                let label = mono_label(&header, size);
                label.add_css_class("dim-label");
                column.append(&label);
            }
            git_core::GitDiffRow::Meta(text) => {
                if !text.starts_with("---") && !text.starts_with("+++") {
                    let label = mono_label(&text, size);
                    label.add_css_class("dim-label");
                    column.append(&label);
                }
            }
            git_core::GitDiffRow::Pair { left, right } => {
                let context = matches!(&left, Some(l) if l.kind == git_core::GitDiffLineKind::Context);
                if context {
                    line(" ", &left.map(|l| l.text).unwrap_or_default(), "pitex-diff-context");
                    continue;
                }
                if let Some(l) = left {
                    line("-", &l.text, "pitex-diff-removed");
                }
                if let Some(r) = right {
                    line("+", &r.text, "pitex-diff-added");
                }
            }
        }
    }
    column.upcast()
}

/// A typed tool call: collapsed header (kind icon, status, one-line title,
/// badge) over a body with the command/output, the diff, or the fields.
fn tool_card(
    entry: &crate::agent::AgentTranscriptEntry,
    tool: &crate::agent::ToolDetail,
    font_size: f64,
    root: Option<&Path>,
) -> gtk4::Widget {
    let lang = LANG.with(|l| l.get());
    let caption_size = (font_size - 2.0).max(9.0);
    let header = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
    header.append(&gtk4::Image::from_icon_name(tool_kind_icon(&tool.kind)));
    header.append(&tool_status_widget(entry.status));
    let title = gtk4::Label::new(Some(&tool.title(&entry.title, root, lang)));
    title.set_xalign(0.0);
    title.set_ellipsize(gtk4::pango::EllipsizeMode::Middle);
    title.set_attributes(Some(&font_attrs(caption_size)));
    header.append(&title);
    // Untyped cards (pi, MCP) show what they run while running, as on Mac.
    if tool.kind == "other" && entry.status == crate::agent::TranscriptStatus::Running && !entry.detail.is_empty() {
        let summary = gtk4::Label::new(entry.detail.lines().next());
        summary.add_css_class("dim-label");
        summary.set_xalign(0.0);
        summary.set_ellipsize(gtk4::pango::EllipsizeMode::Middle);
        summary.set_attributes(Some(&font_attrs(caption_size)));
        header.append(&summary);
    }
    if let Some(badge) = tool.badge(lang) {
        let chip = gtk4::Label::new(Some(&badge));
        chip.add_css_class("pitex-diff-chip");
        chip.add_css_class("monospace");
        if tool.kind == "shell" {
            chip.add_css_class("error");
        }
        chip.set_attributes(Some(&font_attrs(caption_size)));
        header.append(&chip);
    }

    let body = gtk4::Box::new(gtk4::Orientation::Vertical, 4);
    body.set_margin_start(22);
    body.set_margin_top(4);
    match tool.kind.as_str() {
        "shell" => {
            if let Some(command) = &tool.command {
                body.append(&mono_label(&format!("$ {command}"), caption_size));
            }
        }
        "edit" | "write" => {
            if let Some(diff) = &tool.diff {
                body.append(&tool_diff_view(diff, caption_size));
            }
        }
        _ => {
            let path = tool.path.as_ref().map(|_| tool.display_path(root));
            for value in [&path, &tool.query, &tool.url, &tool.cwd].into_iter().flatten() {
                let label = mono_label(value, caption_size);
                label.add_css_class("dim-label");
                body.append(&label);
            }
        }
    }
    // The diff already shows an edit; output is for everything else, and for a failure's error.
    let shows_diff = matches!(tool.kind.as_str(), "edit" | "write")
        && tool.diff.is_some()
        && entry.status != crate::agent::TranscriptStatus::Failed;
    if !entry.detail.is_empty() && !shows_diff {
        let output = mono_label(&entry.detail, caption_size);
        output.add_css_class("dim-label");
        body.append(&output);
    }
    if let Some(path) = tool.openable_path(root) {
        let open = gtk4::Button::with_label(&tr(lang, "assistant.tool.open_file"));
        open.add_css_class("flat");
        open.set_halign(gtk4::Align::Start);
        open.connect_clicked(move |_| {
            let path = path.clone();
            glib::idle_add_local_once(move || {
                let Some(state) = STATE.with(|s| s.borrow().clone()) else { return };
                state.borrow_mut().activate_project_file(&path, None);
            });
        });
        body.append(&open);
    }

    let expander = gtk4::Expander::new(None);
    expander.set_label_widget(Some(&header));
    expander.set_child(Some(&body));
    expander.set_widget_name("pitex.assistant.tool");
    let id = tool.call_id.clone();
    if id.is_empty() {
        return expander.upcast();
    }
    expander.set_expanded(EXPANDED_TOOL_CARDS.with(|set| set.borrow().contains(&id)));
    expander.connect_expanded_notify(move |expander| {
        EXPANDED_TOOL_CARDS.with(|set| {
            let mut set = set.borrow_mut();
            if expander.is_expanded() {
                set.insert(id.clone());
            } else {
                set.remove(&id);
            }
        });
    });
    expander.upcast()
}

/// Mode picker title: the localized name of a known mode, else the bridge's label.
pub(crate) fn mode_label(lang: &str, id: &str, label: &str) -> String {
    crate::agent::AgentMode::label_key(id, label).map(|key| tr(lang, key)).unwrap_or_else(|| label.to_string())
}

/// Localized button text for a known approval action id, else the bridge's label.
fn approval_action_label(lang: &str, action: &crate::agent::ApprovalAction) -> String {
    let key = match action.id.as_str() {
        "approve" | "allow_once" => "assistant.approve",
        "deny" | "reject_once" => "assistant.deny",
        "always_allow" | "allow_always" => "assistant.always_allow",
        "reject_always" => "assistant.always_deny",
        "approve_plan" => "assistant.plan.approve",
        "approve_plan_accept_edits" => "assistant.plan.approve_accept_edits",
        "keep_planning" => "assistant.plan.keep_planning",
        _ => return action.label.clone(),
    };
    tr(lang, key)
}

/// Sends the answer for card `id` on the next idle (the click handler may
/// run while `AppState` is borrowed). A card settled meanwhile is ignored.
fn answer_approval_card(id: String, answer: crate::agent::ApprovalAnswer) {
    glib::idle_add_local_once(move || {
        with_app_state_mut(move |s| {
            if let Some(agent) = s.agent.as_mut() {
                agent.answer_approval(&id, answer);
            }
            s.refresh_assistant();
        });
    });
}

fn approval_button(lang: &str, action: &crate::agent::ApprovalAction) -> gtk4::Button {
    let button = gtk4::Button::with_label(&approval_action_label(lang, action));
    match action.variant.as_str() {
        "primary" => button.add_css_class("suggested-action"),
        "danger" => button.add_css_class("destructive-action"),
        _ => {}
    }
    let name = match action.id.as_str() {
        "approve" | "allow_once" => "pitex.assistant.approve".to_string(),
        "deny" | "reject_once" => "pitex.assistant.deny".to_string(),
        "always_allow" | "allow_always" => "pitex.assistant.alwaysAllow".to_string(),
        id => format!("pitex.assistant.action.{id}"),
    };
    button.set_widget_name(&name);
    button
}

/// One AskUserQuestion item's inputs; `answer` is None until something is picked or typed.
struct QuestionInputs {
    id: String,
    choices: Vec<(gtk4::CheckButton, String)>,
    other: Option<(gtk4::CheckButton, gtk4::Entry)>,
}

impl QuestionInputs {
    fn answer(&self, multi: bool) -> Option<serde_json::Value> {
        let mut picked: Vec<String> = self
            .choices
            .iter()
            .filter(|(check, _)| check.is_active())
            .map(|(_, label)| label.clone())
            .collect();
        if let Some((check, entry)) = &self.other {
            let text = entry.text().trim().to_string();
            if check.is_active() && !text.is_empty() {
                picked.push(text);
            }
        }
        match picked.len() {
            0 => None,
            _ if multi => Some(serde_json::json!(picked)),
            _ => Some(serde_json::json!(picked.remove(0))),
        }
    }
}

/// The approval card: a tool request with its diff or command, a question
/// form, or a plan to review, over the buttons the bridge offered.
fn approval_card(
    pending: &crate::agent::AgentApprovalRequest,
    font_size: f64,
    root: Option<&Path>,
    theme: &crate::chat_view::ChatTheme,
) -> gtk4::Widget {
    let lang = language();
    let caption_size = (font_size - 2.0).max(9.0);
    let card = gtk4::Box::new(gtk4::Orientation::Vertical, 6);
    card.set_margin_start(8);
    card.set_margin_end(8);
    card.set_margin_top(6);
    card.set_margin_bottom(6);
    card.set_widget_name("pitex.assistant.approval");
    let title_text = match pending.kind.as_str() {
        "question" => tr(lang, "assistant.question.title"),
        "plan" => tr(lang, "assistant.plan.title"),
        _ => pending.title.clone(),
    };
    let title = gtk4::Label::new(Some(&title_text));
    title.set_xalign(0.0);
    title.set_wrap(true);
    title.add_css_class("heading");
    card.append(&title);
    let scrolled = |child: &gtk4::Widget, max: i32| {
        let scroll = gtk4::ScrolledWindow::new();
        scroll.set_policy(gtk4::PolicyType::Never, gtk4::PolicyType::Automatic);
        scroll.set_propagate_natural_height(true);
        // A short console pane must not squeeze the options or the plan to nothing.
        let (_, natural, _, _) = child.measure(gtk4::Orientation::Vertical, -1);
        scroll.set_min_content_height(natural.min(160));
        scroll.set_max_content_height(max);
        scroll.set_child(Some(child));
        scroll
    };
    let buttons = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);

    if pending.kind == "question" && !pending.questions.is_empty() {
        let inputs: Rc<RefCell<Vec<(QuestionInputs, bool)>>> = Rc::default();
        let submit = gtk4::Button::with_label(&tr(lang, "assistant.question.submit"));
        submit.add_css_class("suggested-action");
        submit.set_widget_name("pitex.assistant.question.submit");
        submit.set_sensitive(false);
        let refresh: Rc<dyn Fn()> = {
            let inputs = inputs.clone();
            let submit = submit.clone();
            Rc::new(move || {
                let ready = inputs.borrow().iter().all(|(q, multi)| q.answer(*multi).is_some());
                submit.set_sensitive(ready);
            })
        };
        let form = gtk4::Box::new(gtk4::Orientation::Vertical, 8);
        for question in &pending.questions {
            let block = gtk4::Box::new(gtk4::Orientation::Vertical, 2);
            if !question.header.is_empty() {
                let chip = gtk4::Label::new(Some(&question.header));
                chip.add_css_class("pitex-diff-chip");
                chip.set_halign(gtk4::Align::Start);
                chip.set_attributes(Some(&font_attrs(caption_size)));
                block.append(&chip);
            }
            let text = gtk4::Label::new(Some(&question.question));
            text.set_xalign(0.0);
            text.set_wrap(true);
            text.set_attributes(Some(&font_attrs(font_size)));
            block.append(&text);
            let mut group: Option<gtk4::CheckButton> = None;
            let mut choices = Vec::new();
            let mut add_check = |label: &str, description: &str| {
                let check = gtk4::CheckButton::with_label(label);
                if !question.multi_select {
                    if let Some(first) = &group {
                        check.set_group(Some(first));
                    } else {
                        group = Some(check.clone());
                    }
                }
                let refresh = refresh.clone();
                check.connect_toggled(move |_| refresh());
                block.append(&check);
                if !description.is_empty() {
                    let note = gtk4::Label::new(Some(description));
                    note.set_xalign(0.0);
                    note.set_wrap(true);
                    note.set_margin_start(28);
                    note.add_css_class("dim-label");
                    note.set_attributes(Some(&font_attrs(caption_size)));
                    block.append(&note);
                }
                check
            };
            for (label, description) in &question.options {
                choices.push((add_check(label, description), label.clone()));
            }
            let other = question.allow_other.then(|| {
                let check = add_check(&tr(lang, "assistant.question.other"), "");
                let entry = gtk4::Entry::new();
                entry.set_placeholder_text(Some(&tr(lang, "assistant.question.other_placeholder")));
                entry.set_margin_start(28);
                a11y(&entry, "pitex.assistant.question.other", "assistant.question.other");
                let refresh = refresh.clone();
                let toggle = check.clone();
                entry.connect_changed(move |entry| {
                    // Typing an answer picks "Other".
                    if !entry.text().is_empty() && !toggle.is_active() {
                        toggle.set_active(true);
                    }
                    refresh();
                });
                // Enter submits once every question has an answer.
                let submit = submit.clone();
                entry.connect_activate(move |_| {
                    if submit.is_sensitive() {
                        submit.emit_clicked();
                    }
                });
                block.append(&entry);
                (check, entry)
            });
            form.append(&block);
            inputs.borrow_mut().push((QuestionInputs { id: question.id.clone(), choices, other }, question.multi_select));
        }
        card.append(&scrolled(form.upcast_ref(), 360));
        let id = pending.id.clone();
        {
            let inputs = inputs.clone();
            let id = pending.id.clone();
            submit.connect_clicked(move |_| {
                let mut answers = serde_json::Map::new();
                for (q, multi) in inputs.borrow().iter() {
                    if let Some(value) = q.answer(*multi) {
                        answers.insert(q.id.clone(), value);
                    }
                }
                answer_approval_card(id.clone(), crate::agent::ApprovalAnswer { decision: "approve".into(), answers, ..Default::default() });
            });
        }
        let dismiss = gtk4::Button::with_label(&tr(lang, "assistant.question.dismiss"));
        a11y(&dismiss, "pitex.assistant.deny", "assistant.question.dismiss");
        dismiss.connect_clicked(move |_| answer_approval_card(id.clone(), crate::agent::ApprovalAnswer::decision("deny")));
        buttons.append(&submit);
        buttons.append(&dismiss);
        card.append(&buttons);
        return card.upcast();
    }

    let feedback = (pending.kind == "plan").then(|| {
        let view = crate::chat_view::markdown_view(pending.plan.as_deref().unwrap_or(&pending.detail), false, font_size, root, theme);
        card.append(&scrolled(&view, 320));
        let entry = gtk4::Entry::new();
        entry.set_placeholder_text(Some(&tr(lang, "assistant.plan.feedback_placeholder")));
        a11y(&entry, "pitex.assistant.plan.feedback", "assistant.plan.feedback_placeholder");
        card.append(&entry);
        entry
    });
    if feedback.is_none() {
        let tool = pending.tool.as_ref();
        match tool.map(|t| t.kind.as_str()) {
            Some("shell") if tool.and_then(|t| t.command.as_ref()).is_some() => {
                // The whole command, however long, with the buttons still in view (R11M-04).
                let command = mono_label(&format!("$ {}", tool.and_then(|t| t.command.as_deref()).unwrap_or_default()), caption_size);
                card.append(&scrolled(command.upcast_ref(), 220));
            }
            Some("edit" | "write") if tool.and_then(|t| t.diff.as_ref()).is_some() => {
                let tool = tool.unwrap();
                let path = mono_label(&tool.display_path(root), caption_size);
                path.add_css_class("dim-label");
                card.append(&path);
                card.append(&scrolled(&tool_diff_view(tool.diff.as_deref().unwrap_or_default(), caption_size), 220));
            }
            _ if !pending.detail.is_empty() => {
                let detail = gtk4::Label::new(Some(&pending.detail));
                detail.set_xalign(0.0);
                detail.set_wrap(true);
                detail.set_lines(6);
                detail.set_ellipsize(gtk4::pango::EllipsizeMode::End);
                detail.add_css_class("dim-label");
                card.append(&detail);
            }
            _ => {}
        }
    }
    let legacy = pending.actions.is_empty();
    let actions = if legacy {
        let legacy = |id: &str, allow: bool, variant: &str| crate::agent::ApprovalAction {
            id: id.into(),
            label: String::new(),
            allow,
            variant: variant.into(),
        };
        // The order and colours the ACP cards use.
        vec![legacy("approve", true, "primary"), legacy("always_allow", true, ""), legacy("deny", false, "danger")]
    } else {
        pending.actions.clone()
    };
    for action in actions {
        let button = approval_button(lang, &action);
        if let Some(entry) = feedback.as_ref().filter(|_| action.id == "keep_planning") {
            // Enter in the feedback field sends it, like Keep planning.
            let button = button.clone();
            entry.connect_activate(move |entry| {
                if !entry.text().trim().is_empty() {
                    button.emit_clicked();
                }
            });
        }
        let feedback = feedback.clone();
        let id = pending.id.clone();
        button.connect_clicked(move |_| {
            let message = feedback.as_ref().map(|entry| entry.text().to_string());
            answer_approval_card(id.clone(), if legacy {
                crate::agent::ApprovalAnswer::decision(&action.id)
            } else {
                crate::agent::ApprovalAnswer::action(&action, message)
            });
        });
        buttons.append(&button);
    }
    card.append(&buttons);
    card.upcast()
}

/// The checklist header (`Tasks 2/5`, plus ` · <current step>` while a turn runs, and a progress
/// bar) and one row per item. The expander itself is kept, so it stays open or closed across updates.
pub(crate) fn fill_todo_checklist(
    expander: &gtk4::Expander,
    items: &[crate::agent::TodoItem],
    running: bool,
    font_size: f64,
    lang: &str,
) {
    use crate::agent::TodoStatus;
    let caption = (font_size - 2.0).max(9.0);
    let (done, total) = crate::agent::todo_progress(items);
    let counts = [done.to_string(), total.to_string()];
    let counts = [counts[0].as_str(), counts[1].as_str()];
    let mut summary = crate::l10n::trn(lang, "assistant.todo.summary", &counts);
    // After the turn, a present-tense step would claim work that is not running.
    if let Some(current) = crate::agent::todo_current(items).filter(|_| running) {
        summary.push_str(" · ");
        summary.push_str(current);
    }
    let header = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    let label = gtk4::Label::new(Some(&summary));
    label.set_attributes(Some(&font_attrs(caption)));
    label.set_xalign(0.0);
    label.set_hexpand(true);
    label.set_ellipsize(gtk4::pango::EllipsizeMode::End);
    header.append(&label);
    let bar = gtk4::ProgressBar::new();
    bar.set_fraction(if total == 0 { 0.0 } else { done as f64 / total as f64 });
    bar.set_valign(gtk4::Align::Center);
    bar.set_size_request(64, -1);
    header.append(&bar);
    expander.set_label_widget(Some(&header));

    let list = gtk4::Box::new(gtk4::Orientation::Vertical, 2);
    list.set_margin_top(4);
    for item in items {
        let (mark, key) = match item.status {
            TodoStatus::Pending => ("○", "assistant.todo.status.pending"),
            TodoStatus::InProgress => ("◐", "assistant.todo.status.in_progress"),
            TodoStatus::Completed => ("✓", "assistant.todo.status.completed"),
        };
        let row = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
        let mark_label = gtk4::Label::new(Some(mark));
        mark_label.set_valign(gtk4::Align::Start);
        mark_label.set_attributes(Some(&font_attrs(caption)));
        // The row's label already says the status.
        mark_label.update_state(&[gtk4::accessible::State::Hidden(true)]);
        let text = gtk4::Label::new(Some(&item.text));
        let attrs = font_attrs(caption);
        text.set_attributes(Some(&attrs));
        text.set_xalign(0.0);
        text.set_wrap(true);
        text.set_hexpand(true);
        match item.status {
            TodoStatus::InProgress => mark_label.add_css_class("accent"),
            TodoStatus::Completed => {
                mark_label.add_css_class("success");
                text.add_css_class("dim-label");
                attrs.insert(gtk4::pango::AttrInt::new_strikethrough(true));
                text.set_attributes(Some(&attrs));
            }
            TodoStatus::Pending => mark_label.add_css_class("dim-label"),
        }
        text.update_property(&[gtk4::accessible::Property::Label(&format!("{}: {}", tr(lang, key), item.text))]);
        row.append(&mark_label);
        row.append(&text);
        list.append(&row);
    }
    // A long list scrolls instead of squeezing the transcript (Paseo caps its panel too).
    let scroll = gtk4::ScrolledWindow::new();
    scroll.set_policy(gtk4::PolicyType::Never, gtk4::PolicyType::Automatic);
    scroll.set_propagate_natural_height(true);
    scroll.set_max_content_height(200);
    scroll.set_child(Some(&list));
    expander.set_child(Some(&scroll));
    expander.update_property(&[gtk4::accessible::Property::Label(&crate::l10n::trn(lang, "assistant.todo.a11y", &counts))]);
}

/// One compact line for a todo-list change ("Started: Build the PDF").
fn todo_activity_row(entry: &crate::agent::AgentTranscriptEntry, font_size: f64) -> gtk4::Widget {
    let row = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
    let icon = match entry.title.as_str() {
        "assistant.todo.completed" => "object-select-symbolic",
        "assistant.todo.started" => "media-playback-start-symbolic",
        _ => "view-list-symbolic",
    };
    let image = gtk4::Image::from_icon_name(icon);
    image.add_css_class("dim-label");
    row.append(&image);
    let label = gtk4::Label::new(Some(&crate::l10n::trn(language(), &entry.title, &[&entry.text])));
    label.set_xalign(0.0);
    label.set_wrap(true);
    label.add_css_class("dim-label");
    label.set_attributes(Some(&font_attrs((font_size - 2.0).max(9.0))));
    row.append(&label);
    row.upcast()
}

/// Runs `f` on the app state after the current handler returns, then redraws the assistant.
fn with_app(f: impl FnOnce(&mut AppState) + 'static) {
    glib::idle_add_local_once(move || {
        with_app_state_mut(move |state| {
            f(state);
            state.refresh_assistant();
        });
    });
}

/// A thumbnail at most `size` px on its long side; None when the bytes do not decode.
fn image_picture(image: &crate::composer::AgentImage, size: i32) -> Option<gtk4::Picture> {
    let texture = gdk::Texture::from_bytes(&glib::Bytes::from_owned(image.decoded())).ok()?;
    let picture = gtk4::Picture::for_paintable(&texture);
    compat::fit_picture(&picture);
    picture.set_can_shrink(true);
    let (w, h) = (texture.width().max(1), texture.height().max(1));
    let scale = (size as f64 / w.max(h) as f64).min(1.0);
    picture.set_size_request(((w as f64 * scale) as i32).max(16), ((h as f64 * scale) as i32).max(16));
    picture.set_halign(gtk4::Align::Start);
    Some(picture)
}

/// Rows for the queued messages: text, then Edit, Send now (when the backend
/// can steer) and Delete; more than three fold behind "Show all N queued".
fn fill_queue(box_: &gtk4::Box, agent: &AgentCoordinator, expanded: bool, lang: &str) {
    while let Some(child) = box_.first_child() {
        box_.remove(&child);
    }
    let items = &agent.queue.items;
    let header = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
    let title = gtk4::Label::new(Some(&tr1(lang, "assistant.queue.title", &items.len().to_string())));
    title.add_css_class("caption-heading");
    title.add_css_class("dim-label");
    title.set_hexpand(true);
    title.set_xalign(0.0);
    header.append(&title);
    let clear = gtk4::Button::with_label(&tr(lang, "assistant.queue.clear"));
    clear.add_css_class("flat");
    clear.add_css_class("caption");
    a11y(&clear, "pitex.assistant.queue.clear", "assistant.queue.clear");
    clear.connect_clicked(|_| with_app(|s| if let Some(agent) = s.agent.as_mut() { agent.clear_queue() }));
    header.append(&clear);
    box_.append(&header);
    let can_send_now = agent.can_send_queued_now();
    let shown = if expanded { items.len() } else { items.len().min(3) };
    for item in &items[..shown] {
        let row = gtk4::Box::new(gtk4::Orientation::Horizontal, 4);
        let mut text = item.text.lines().next().unwrap_or("").to_string();
        if !item.images.is_empty() {
            text = format!("{text}  ·  {}", tr1(lang, "assistant.queue.images", &item.images.len().to_string()));
        }
        let label = gtk4::Label::new(Some(&text));
        label.set_xalign(0.0);
        label.set_hexpand(true);
        label.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        label.set_tooltip_text(Some(&item.text));
        row.append(&label);
        let sending = item.state == crate::composer::QueuedState::Sending;
        if sending {
            let note = gtk4::Label::new(Some(&tr(lang, "assistant.queue.sending")));
            note.add_css_class("dim-label");
            note.add_css_class("caption");
            row.append(&note);
        }
        let id = item.id;
        let button = |icon: &str, key: &str| {
            let b = gtk4::Button::from_icon_name(icon);
            b.add_css_class("flat");
            b.set_tooltip_text(Some(&tr(lang, key)));
            b.update_property(&[gtk4::accessible::Property::Label(&format!("{} — {}", tr(lang, key), item.text))]);
            b.set_sensitive(!sending);
            b
        };
        let edit = button("document-edit-symbolic", "assistant.queue.edit");
        edit.set_widget_name("pitex.assistant.queue.edit");
        edit.connect_clicked(move |_| with_app(move |s| s.edit_queued(id)));
        row.append(&edit);
        if can_send_now {
            let now = button("mail-send-symbolic", "assistant.queue.send_now");
            now.set_widget_name("pitex.assistant.queue.sendNow");
            now.connect_clicked(move |_| with_app(move |s| s.send_queued_now(id)));
            row.append(&now);
        }
        let delete = button("user-trash-symbolic", "assistant.queue.delete");
        delete.set_widget_name("pitex.assistant.queue.delete");
        delete.connect_clicked(move |_| with_app(move |s| if let Some(agent) = s.agent.as_mut() { drop(agent.take_queued(id)) }));
        row.append(&delete);
        box_.append(&row);
    }
    if items.len() > 3 {
        let key = if expanded { tr(lang, "assistant.queue.show_less") } else { tr1(lang, "assistant.queue.show_all", &items.len().to_string()) };
        let more = gtk4::Button::with_label(&key);
        more.add_css_class("flat");
        more.add_css_class("caption");
        more.set_halign(gtk4::Align::Start);
        more.connect_clicked(move |_| {
            UI.with(|ui| ui.agent_queue_expanded.set(!expanded));
            with_app(|_| {});
        });
        box_.append(&more);
    }
}

/// The draft's images: thumbnail, name and size, and a remove button.
fn fill_image_chips(box_: &gtk4::Box, images: &[crate::composer::AgentImage], lang: &str) {
    while let Some(child) = box_.first_child() {
        box_.remove(&child);
    }
    for (index, image) in images.iter().enumerate() {
        let chip = gtk4::Box::new(gtk4::Orientation::Horizontal, 4);
        chip.add_css_class("pitex-image-chip");
        if let Some(picture) = image_picture(image, 32) {
            chip.append(&picture);
        }
        let size = crate::composer::byte_size(image.bytes);
        let label = gtk4::Label::new(Some(&format!("{} · {size}", image.name)));
        label.add_css_class("caption");
        label.set_ellipsize(gtk4::pango::EllipsizeMode::Middle);
        label.set_max_width_chars(18);
        chip.append(&label);
        let remove = gtk4::Button::from_icon_name("window-close-symbolic");
        remove.add_css_class("flat");
        remove.add_css_class("circular");
        remove.set_tooltip_text(Some(&tr(lang, "assistant.image.remove")));
        remove.update_property(&[gtk4::accessible::Property::Label(&format!("{} — {}", tr(lang, "assistant.image.remove"), image.name))]);
        remove.connect_clicked(move |_| {
            with_app(move |s| {
                if let Some(agent) = s.agent.as_mut() {
                    if index < agent.draft_images.len() {
                        agent.draft_images.remove(index);
                    }
                    agent.ui_revision += 1;
                }
            })
        });
        chip.append(&remove);
        chip.update_property(&[gtk4::accessible::Property::Label(&format!("{}, {size}", image.name))]);
        box_.append(&chip);
    }
}

fn transcript_row(
    entry: &crate::agent::AgentTranscriptEntry,
    font_size: f64,
    root: Option<&Path>,
    theme: &crate::chat_view::ChatTheme,
    menu: Option<&MessageMenu>,
) -> gtk4::Widget {
    if entry.role == crate::agent::TranscriptRole::Activity {
        return todo_activity_row(entry, font_size);
    }
    if entry.role == crate::agent::TranscriptRole::Thinking {
        return thinking_row(entry, font_size);
    }
    if let crate::agent::EntryMeta::TurnError { code, backend, can_compact, retry } = &entry.meta {
        return turn_error_row(entry, *code, backend, *can_compact, *retry, font_size);
    }
    if entry.role == crate::agent::TranscriptRole::Tool {
        // A history-rebuilt row has no detail: a generic card titled by the tool name.
        let generic = crate::agent::ToolDetail { kind: "other".into(), ..Default::default() };
        return tool_card(entry, entry.tool.as_ref().unwrap_or(&generic), font_size, root);
    }
    let caption_size = (font_size - 2.0).max(9.0);
    let row = gtk4::Box::new(gtk4::Orientation::Vertical, 3);
    let (role, icon) = match entry.role {
        crate::agent::TranscriptRole::User => ("You".to_string(), "avatar-default-symbolic"),
        crate::agent::TranscriptRole::Assistant => {
            ("Assistant".to_string(), "starred-symbolic")
        }
        crate::agent::TranscriptRole::Thinking => {
            ("Thinking".to_string(), "weather-fog-symbolic")
        }
        crate::agent::TranscriptRole::Tool => {
            ("Tool".to_string(), "emblem-system-symbolic")
        }
        crate::agent::TranscriptRole::Notice | crate::agent::TranscriptRole::Activity => {
            ("Status".to_string(), "dialog-information-symbolic")
        }
    };
    let header = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
    header.append(&gtk4::Image::from_icon_name(icon));
    let title_text = if entry.title.is_empty() { role } else { entry.title.clone() };
    let role_label = gtk4::Label::new(Some(&title_text));
    role_label.add_css_class("dim-label");
    role_label.set_xalign(0.0);
    role_label.set_ellipsize(gtk4::pango::EllipsizeMode::End);
    role_label.set_attributes(Some(&font_attrs(caption_size)));
    header.append(&role_label);
    let assistant = entry.role == crate::agent::TranscriptRole::Assistant;
    if assistant && !entry.text.is_empty() {
        // Copies the raw Markdown of the whole message.
        let copy = gtk4::Button::from_icon_name("edit-copy-symbolic");
        copy.add_css_class("flat");
        let lang = language();
        copy.set_tooltip_text(Some(&tr(lang, "assistant.markdown.copy_message")));
        a11y(&copy, "pitex.assistant.markdown.copyMessage", "assistant.markdown.copy_message");
        let text = entry.text.clone();
        copy.connect_clicked(move |button| button.clipboard().set_text(&text));
        header.append(&copy);
    }
    if let Some(menu) = menu {
        header.append(&message_menu_button(menu));
    }
    row.append(&header);
    if assistant && !entry.text.is_empty() && entry.status != crate::agent::TranscriptStatus::Failed {
        let streaming = entry.status == crate::agent::TranscriptStatus::Streaming;
        row.append(&crate::chat_view::markdown_view(&entry.text, streaming, font_size, root, theme));
    } else if !entry.text.is_empty() {
        let body = gtk4::Label::new(Some(&entry.text));
        body.set_xalign(0.0);
        body.set_wrap(true);
        body.set_selectable(true);
        // Assistant/user text at `fontSize`; thinking/tool captions scale down.
        let size = match entry.role {
            crate::agent::TranscriptRole::User | crate::agent::TranscriptRole::Assistant => {
                font_size
            }
            _ => caption_size,
        };
        body.set_attributes(Some(&font_attrs(size)));
        match entry.status {
            crate::agent::TranscriptStatus::Streaming | crate::agent::TranscriptStatus::Running => {
                body.add_css_class("dim-label")
            }
            crate::agent::TranscriptStatus::Failed => body.add_css_class("error"),
            _ => {}
        }
        row.append(&body);
    }
    if !entry.images.is_empty() {
        let strip = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
        for image in &entry.images {
            if let Some(picture) = image_picture(image, 96) {
                picture.update_property(&[gtk4::accessible::Property::Label(&image.name)]);
                strip.append(&picture);
            }
        }
        row.append(&strip);
    }
    if !entry.detail.is_empty() {
        let detail = gtk4::Label::new(Some(&entry.detail));
        detail.set_xalign(0.0);
        detail.set_wrap(true);
        detail.set_selectable(true);
        detail.add_css_class("dim-label");
        detail.add_css_class("monospace");
        detail.set_attributes(Some(&font_attrs(caption_size)));
        row.append(&detail);
    }
    row.upcast()
}

/// The ⋯ menu on a prompt or an answer: Fork and Rewind, each enabled or with the reason it is not.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct MessageMenu {
    index: usize,
    fork: Result<(), String>,
    rewind: Result<(), String>,
}

/// Menus for the prompt and answer rows that can be forked or rewound from.
fn message_menus(agent: &AgentCoordinator, lang: &str) -> HashMap<usize, MessageMenu> {
    if agent.connection != crate::agent::Connection::Ready {
        return HashMap::new();
    }
    let busy = tr(lang, "assistant.message.busy");
    let prompts = agent.prompt_count();
    (0..agent.transcript.len())
        .filter_map(|index| {
            let (keep, _) = agent.turn_cut(index)?;
            let blocked = agent.is_running || agent.is_branching();
            let fork = if blocked { Err(busy.clone()) } else { Ok(()) };
            let rewind = if blocked {
                Err(busy.clone())
            } else if !agent.capabilities.rewind_conversation {
                Err(crate::l10n::tr1(lang, "assistant.message.rewind_unavailable", crate::turn_state::cli_name(agent.provider())))
            } else if keep >= prompts {
                Err(tr(lang, "assistant.message.rewind_last"))
            } else {
                Ok(())
            };
            Some((index, MessageMenu { index, fork, rewind }))
        })
        .collect()
}

fn message_menu_button(menu: &MessageMenu) -> gtk4::Widget {
    let lang = language();
    let button = gtk4::MenuButton::new();
    button.set_icon_name("view-more-symbolic");
    button.add_css_class("flat");
    button.set_tooltip_text(Some(&tr(lang, "assistant.message.actions")));
    a11y(&button, "pitex.assistant.messageMenu", "assistant.message.actions");
    let popover = gtk4::Popover::new();
    let list = gtk4::Box::new(gtk4::Orientation::Vertical, 2);
    for (key, name, state, fork) in [
        ("assistant.message.fork", "pitex.assistant.fork", &menu.fork, true),
        ("assistant.message.rewind", "pitex.assistant.rewind", &menu.rewind, false),
    ] {
        let item = gtk4::Button::with_label(&tr(lang, key));
        item.add_css_class("flat");
        if let Some(label) = item.child().and_then(|c| c.downcast::<gtk4::Label>().ok()) {
            label.set_xalign(0.0);
        }
        a11y(&item, name, key);
        match state {
            Ok(()) => {
                let index = menu.index;
                let popover = popover.clone();
                item.connect_clicked(move |_| {
                    popover.popdown();
                    glib::idle_add_local_once(move || {
                        with_app_state_mut(move |s| {
                            let lang = s.language;
                            if let Some(agent) = s.agent.as_mut() {
                                if fork {
                                    agent.fork_from(index, lang);
                                } else {
                                    agent.request_rewind(index, lang);
                                }
                            }
                            s.refresh_assistant();
                        });
                    });
                });
            }
            Err(reason) => {
                item.set_sensitive(false);
                item.set_tooltip_text(Some(reason));
                item.update_property(&[gtk4::accessible::Property::Description(reason)]);
            }
        }
        list.append(&item);
    }
    popover.set_child(Some(&list));
    button.set_popover(Some(&popover));
    button.upcast()
}

/// Every row an item draws, with its menu, for the item's view key.
fn item_entries<'a>(
    item: &crate::turn_view::ViewItem,
    entries: &'a [crate::agent::AgentTranscriptEntry],
    menus: &'a HashMap<usize, MessageMenu>,
) -> Vec<(&'a crate::agent::AgentTranscriptEntry, Option<&'a MessageMenu>)> {
    match item {
        crate::turn_view::ViewItem::Row { index, children } => std::iter::once(index)
            .chain(children)
            .filter_map(|&i| entries.get(i).map(|e| (e, menus.get(&i))))
            .collect(),
        crate::turn_view::ViewItem::Summary { rows, .. } => rows.iter().flat_map(|row| item_entries(row, entries, menus)).collect(),
    }
}

fn item_widget(
    item: &crate::turn_view::ViewItem,
    entries: &[crate::agent::AgentTranscriptEntry],
    menus: &HashMap<usize, MessageMenu>,
    font_size: f64,
    root: Option<&Path>,
    theme: &crate::chat_view::ChatTheme,
) -> gtk4::Widget {
    match item {
        crate::turn_view::ViewItem::Row { index, children } if children.is_empty() => {
            transcript_row(&entries[*index], font_size, root, theme, menus.get(index))
        }
        crate::turn_view::ViewItem::Row { index, children } => {
            let nested: Vec<&crate::agent::AgentTranscriptEntry> = children.iter().filter_map(|&i| entries.get(i)).collect();
            subagent_card(&entries[*index], &nested, font_size, root, theme)
        }
        crate::turn_view::ViewItem::Summary { prompt, summary, rows } => {
            let folded: Vec<gtk4::Widget> = rows.iter().map(|row| item_widget(row, entries, menus, font_size, root, theme)).collect();
            turn_summary_row(*prompt, &entries[*prompt].text, summary, folded, font_size)
        }
    }
}

/// A Task/Agent card whose body lists the calls its subagent made (collapsed by default).
fn subagent_card(
    entry: &crate::agent::AgentTranscriptEntry,
    children: &[&crate::agent::AgentTranscriptEntry],
    font_size: f64,
    root: Option<&Path>,
    theme: &crate::chat_view::ChatTheme,
) -> gtk4::Widget {
    let lang = language();
    let generic = crate::agent::ToolDetail { kind: "sub_agent".into(), ..Default::default() };
    let card = tool_card(entry, entry.tool.as_ref().unwrap_or(&generic), font_size, root);
    let Some(expander) = card.downcast_ref::<gtk4::Expander>() else { return card };
    // Live count from the bridge, else the nested rows.
    let count = entry.tool.as_ref().and_then(|t| t.tool_uses).map(|n| n as usize).unwrap_or(children.len()).max(children.len());
    if let Some(header) = expander.label_widget().and_then(|w| w.downcast::<gtk4::Box>().ok()) {
        let text = if count == 1 { tr(lang, "assistant.turn.tools.one") } else { crate::l10n::tr1(lang, "assistant.turn.tools.other", &count.to_string()) };
        let chip = gtk4::Label::new(Some(&text));
        chip.add_css_class("pitex-diff-chip");
        chip.set_attributes(Some(&font_attrs((font_size - 2.0).max(9.0))));
        header.append(&chip);
    }
    if let Some(body) = expander.child().and_then(|w| w.downcast::<gtk4::Box>().ok()) {
        let list = gtk4::Box::new(gtk4::Orientation::Vertical, 4);
        list.add_css_class("pitex-subagent-children");
        list.set_widget_name("pitex.assistant.subagentCalls");
        for child in children {
            list.append(&transcript_row(child, font_size, root, theme, None));
        }
        body.prepend(&list);
    }
    card
}

thread_local! {
    /// Folded turns the user opened, by prompt row and text.
    static EXPANDED_TURNS: RefCell<std::collections::HashSet<String>> = RefCell::new(Default::default());
}

/// "Worked for 1m 12s · 3 edits · …": a finished turn's work, opened on click.
fn turn_summary_row(prompt: usize, prompt_text: &str, summary: &crate::turn_view::TurnSummary, folded: Vec<gtk4::Widget>, font_size: f64) -> gtk4::Widget {
    let lang = language();
    let line = crate::turn_view::summary_text(lang, summary);
    let header = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
    header.append(&gtk4::Image::from_icon_name("view-list-symbolic"));
    let label = gtk4::Label::new(Some(&line));
    label.add_css_class("dim-label");
    label.set_xalign(0.0);
    label.set_wrap(true);
    label.set_attributes(Some(&font_attrs((font_size - 2.0).max(9.0))));
    header.append(&label);
    let body = gtk4::Box::new(gtk4::Orientation::Vertical, 6);
    body.add_css_class("pitex-turn-folded");
    body.set_margin_top(4);
    for row in folded {
        body.append(&row);
    }
    let expander = gtk4::Expander::new(None);
    expander.set_label_widget(Some(&header));
    expander.set_child(Some(&body));
    expander.add_css_class("pitex-turn-summary");
    expander.set_widget_name("pitex.assistant.turnSummary");
    expander.update_property(&[gtk4::accessible::Property::Label(&line)]);
    let key = format!("{prompt}:{prompt_text}");
    expander.set_expanded(EXPANDED_TURNS.with(|set| set.borrow().contains(&key)));
    expander.connect_expanded_notify(move |expander| {
        EXPANDED_TURNS.with(|set| {
            let mut set = set.borrow_mut();
            if expander.is_expanded() {
                set.insert(key.clone());
            } else {
                set.remove(&key);
            }
        });
    });
    expander.upcast()
}

/// Runs a rewind-card button on the next idle (the click may land mid-refresh).
fn rewind_card_action(confirm: Option<bool>) {
    glib::idle_add_local_once(move || {
        with_app_state_mut(move |s| {
            if let Some(agent) = s.agent.as_mut() {
                match confirm {
                    Some(files) => agent.confirm_rewind(files),
                    None => agent.cancel_rewind(),
                }
            }
            s.refresh_assistant();
        });
    });
}

/// "Rewind to this point?": what goes, the files a file rewind restores, and the choices.
fn rewind_card(offer: &crate::agent::RewindOffer, running: bool, root: Option<&Path>, font_size: f64) -> gtk4::Widget {
    let lang = language();
    let caption = (font_size - 2.0).max(9.0);
    let card = gtk4::Box::new(gtk4::Orientation::Vertical, 6);
    card.add_css_class("card");
    card.add_css_class("pitex-rewind-card");
    card.set_widget_name("pitex.assistant.rewindCard");
    let title = gtk4::Label::new(Some(&tr(lang, "assistant.rewind.title")));
    title.add_css_class("heading");
    title.set_xalign(0.0);
    card.append(&title);
    let text = |value: &str, dim: bool| {
        let label = gtk4::Label::new(Some(value));
        label.set_xalign(0.0);
        label.set_wrap(true);
        label.set_attributes(Some(&font_attrs(caption)));
        if dim {
            label.add_css_class("dim-label");
        }
        label
    };
    card.append(&text(&tr(lang, "assistant.rewind.conversation"), false));
    let files = offer.files.clone().unwrap_or_default();
    match (&offer.files, &offer.files_note) {
        (None, _) => {
            let row = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
            row.append(&tool_status_widget(crate::agent::TranscriptStatus::Running));
            row.append(&text(&tr(lang, "assistant.rewind.files_loading"), true));
            card.append(&row);
        }
        (Some(_), Some(note)) => card.append(&text(note, true)),
        (Some(list), None) if list.is_empty() => card.append(&text(&tr(lang, "assistant.rewind.files_none"), true)),
        (Some(list), None) => {
            card.append(&text(&tr(lang, "assistant.rewind.files_header"), false));
            for path in list {
                let shown = root.and_then(|r| Path::new(path).strip_prefix(r).ok()).map(|p| p.display().to_string()).unwrap_or_else(|| path.clone());
                let label = mono_label(&shown, caption);
                label.set_widget_name("pitex.assistant.rewindFile");
                card.append(&label);
            }
        }
    }
    let buttons = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
    buttons.set_halign(gtk4::Align::End);
    // Waiting on the dry run or the confirmed rewind: one request at a time.
    let busy = running || offer.request_id.is_some();
    let cancel = gtk4::Button::with_label(&tr(lang, "assistant.rewind.cancel"));
    a11y(&cancel, "pitex.assistant.rewindCancel", "assistant.rewind.cancel");
    // The confirmed rewind cannot be called back: its reply reloads the chat and the files.
    cancel.set_sensitive(!offer.is_rewinding());
    cancel.connect_clicked(|_| rewind_card_action(None));
    buttons.append(&cancel);
    let conversation = gtk4::Button::with_label(&tr(lang, "assistant.rewind.conversation_only"));
    a11y(&conversation, "pitex.assistant.rewindConversation", "assistant.rewind.conversation_only");
    conversation.set_sensitive(!busy);
    conversation.connect_clicked(|_| rewind_card_action(Some(false)));
    buttons.append(&conversation);
    if !files.is_empty() && offer.files_note.is_none() {
        let both = gtk4::Button::with_label(&tr(lang, "assistant.rewind.both"));
        both.add_css_class("destructive-action");
        a11y(&both, "pitex.assistant.rewindBoth", "assistant.rewind.both");
        both.set_sensitive(!busy);
        both.connect_clicked(|_| rewind_card_action(Some(true)));
        buttons.append(&both);
    } else {
        conversation.add_css_class("suggested-action");
    }
    card.append(&buttons);
    card.update_property(&[gtk4::accessible::Property::Label(&tr(lang, "assistant.rewind.title"))]);
    card.upcast()
}

thread_local! {
    /// Thinking blocks the user opened or closed, by the start of their text, so a
    /// rebuilt row keeps that choice. shortcut: a toggle while the first 80 characters
    /// still stream is forgotten on the next delta.
    static THINKING_TOGGLED: RefCell<HashMap<String, bool>> = RefCell::new(HashMap::new());
}

/// Reasoning: open with a spinner while it streams, then closed as "Thought for Ns".
fn thinking_row(entry: &crate::agent::AgentTranscriptEntry, font_size: f64) -> gtk4::Widget {
    let lang = language();
    let caption_size = (font_size - 2.0).max(9.0);
    let streaming = entry.status == crate::agent::TranscriptStatus::Streaming;
    let key: String = entry.text.chars().take(80).collect();
    let choice = THINKING_TOGGLED.with(|toggled| toggled.borrow().get(&key).copied());
    let header = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
    header.append(&gtk4::Image::from_icon_name("weather-fog-symbolic"));
    let title = match entry.meta {
        _ if streaming => tr(lang, "assistant.thinking.title"),
        // Under a second reads "<1s", not "0s".
        crate::agent::EntryMeta::Thought { seconds: Some(0) } => crate::l10n::tr1(lang, "assistant.thinking.done", "<1"),
        crate::agent::EntryMeta::Thought { seconds: Some(seconds) } => {
            crate::l10n::tr1(lang, "assistant.thinking.done", &seconds.to_string())
        }
        // Reloaded from history: no duration, but finished.
        _ => tr(lang, "assistant.thinking.finished"),
    };
    let label = gtk4::Label::new(Some(&title));
    label.add_css_class("dim-label");
    label.set_attributes(Some(&font_attrs(caption_size)));
    header.append(&label);
    if streaming {
        header.append(&tool_status_widget(crate::agent::TranscriptStatus::Running));
    }
    let expander = gtk4::Expander::new(None);
    expander.set_label_widget(Some(&header));
    let body = gtk4::Label::new(Some(&entry.text));
    body.set_xalign(0.0);
    body.set_wrap(true);
    body.set_wrap_mode(gtk4::pango::WrapMode::WordChar);
    body.set_selectable(true);
    body.add_css_class("dim-label");
    body.set_attributes(Some(&font_attrs(caption_size)));
    body.set_margin_start(22);
    expander.set_child(Some(&body));
    expander.set_expanded(crate::turn_state::thinking_expanded(streaming, choice));
    expander.connect_expanded_notify(move |expander| {
        THINKING_TOGGLED.with(|toggled| toggled.borrow_mut().insert(key.clone(), expander.is_expanded()));
    });
    a11y(&expander, "pitex.assistant.thinking", "assistant.thinking.title");
    // Screen readers hear what the row shows ("Thought for 3s"), not a fixed "Thinking".
    expander.update_property(&[gtk4::accessible::Property::Label(&title)]);
    expander.upcast()
}

/// A failed turn: a short line for its code, the raw error under Details, and Retry.
fn turn_error_row(
    entry: &crate::agent::AgentTranscriptEntry,
    code: crate::turn_state::ErrorCode,
    backend: &str,
    can_compact: bool,
    retry: bool,
    font_size: f64,
) -> gtk4::Widget {
    let lang = language();
    let row = gtk4::Box::new(gtk4::Orientation::Vertical, 4);
    row.add_css_class("card");
    row.add_css_class("pitex-turn-error");
    let header = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
    let icon = gtk4::Image::from_icon_name("dialog-warning-symbolic");
    icon.add_css_class("error");
    header.append(&icon);
    let line = crate::l10n::tr1(lang, code.message_key(can_compact), crate::turn_state::cli_name(backend));
    let message = gtk4::Label::new(Some(&line));
    message.set_xalign(0.0);
    message.set_wrap(true);
    message.set_hexpand(true);
    message.set_attributes(Some(&font_attrs(font_size)));
    header.append(&message);
    row.append(&header);
    if !entry.text.is_empty() && entry.text != line {
        let details = gtk4::Expander::new(Some(&tr(lang, "assistant.error.details")));
        let raw = gtk4::Label::new(Some(&entry.text));
        raw.set_xalign(0.0);
        raw.set_wrap(true);
        raw.set_wrap_mode(gtk4::pango::WrapMode::WordChar);
        raw.set_selectable(true);
        raw.add_css_class("monospace");
        raw.add_css_class("dim-label");
        raw.set_attributes(Some(&font_attrs((font_size - 2.0).max(9.0))));
        details.set_child(Some(&raw));
        a11y(&details, "pitex.assistant.errorDetails", "assistant.error.details");
        row.append(&details);
    }
    if retry {
        let button = gtk4::Button::with_label(&tr(lang, "assistant.error.retry"));
        button.set_halign(gtk4::Align::Start);
        button.add_css_class("suggested-action");
        a11y(&button, "pitex.assistant.retry", "assistant.error.retry");
        button.connect_clicked(|_| {
            // Deferred: the click lands while a refresh may hold the state.
            glib::idle_add_local_once(|| with_app_state_mut(|st| st.retry_agent()));
        });
        row.append(&button);
    }
    row.set_widget_name("pitex.assistant.turnError");
    // The card is named by its friendly line, not "Details".
    row.update_property(&[gtk4::accessible::Property::Label(&line)]);
    row.upcast()
}

/// What a window does after another window took the first file of a batch.
#[derive(Debug, PartialEq)]
enum AfterClaim {
    /// Route the rest of the batch the same way.
    Route(Vec<PathBuf>),
    /// A window built for this launch has nothing left to show.
    CloseWindow,
    Stay,
}

fn after_claimed_open(rest: Vec<PathBuf>, fresh_window: bool, window_is_empty: bool) -> AfterClaim {
    if !rest.is_empty() {
        AfterClaim::Route(rest)
    } else if fresh_window && window_is_empty {
        AfterClaim::CloseWindow
    } else {
        AfterClaim::Stay
    }
}

// ─── window assembly ─────────────────────────────────────────────────────────

/// Marks a process spawned by `open_in_new_window`.
const NEW_WINDOW_FLAG: &str = "--new-window";

/// A second window is a second Pitex process (`STATE`/`UI` hold one window
/// per process). It runs non-unique so it keeps its own window instead of
/// handing the file back to the first instance; the shared application id
/// keeps both under one dock/taskbar entry.
// Only the first instance receives OS opens; `window_ipc` lets it (and every
// spawned window) hand a file to the window that already owns its project.
fn open_in_new_window(paths: &[PathBuf]) -> std::io::Result<()> {
    let mut cmd = std::process::Command::new(launchable_exe(std::env::current_exe()?));
    cmd.arg(NEW_WINDOW_FLAG)
        .args(paths)
        .stdin(std::process::Stdio::null());
    let mut child = cmd.spawn()?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

/// R9L-07: after a package upgrade replaced the running binary, Linux
/// reports it as `<path> (deleted)`; the new binary is at `<path>`.
fn launchable_exe(exe: PathBuf) -> PathBuf {
    if cfg!(target_os = "linux") && !exe.exists() {
        if let Some(path) = exe.to_str().and_then(|p| p.strip_suffix(" (deleted)")) {
            return PathBuf::from(path);
        }
    }
    exe
}

/// `run_with_args` takes UTF-8 text. A native argument that is not (a
/// Linux file name with byte FF) — or a relative path containing `:` that
/// GIO would misread as a URI scheme (R6-76) — travels as its `file://` URI,
/// which GApplication opens as the same bytes; `std::env::args` would panic.
fn startup_args(args: impl IntoIterator<Item = std::ffi::OsString>, cwd: &Path) -> Result<Vec<String>, String> {
    args.into_iter()
        .enumerate()
        .map(|(index, arg)| match arg.into_string() {
            Ok(text) => {
                let needs_file_uri = index > 0
                    && !text.starts_with('-')
                    && !text.starts_with("file://")
                    && text.contains(':')
                    && Path::new(&text).is_relative();
                if needs_file_uri {
                    glib::filename_to_uri(cwd.join(&text), None)
                        .map(String::from)
                        .or(Ok(text))
                } else {
                    Ok(text)
                }
            }
            Err(raw) if index == 0 => Ok(raw.to_string_lossy().into_owned()),
            Err(raw) => glib::filename_to_uri(cwd.join(&raw), None).map(String::from).map_err(|error| {
                format!("Pitex cannot open {}: {error}", Path::new(&raw).display())
            }),
        })
        .collect()
}

pub fn run(app_version: &str) -> i32 {
    let cwd = std::env::current_dir().unwrap_or_default();
    let mut args = match startup_args(std::env::args_os(), &cwd) {
        Ok(args) => args,
        Err(error) => {
            eprintln!("{error}");
            return 2;
        }
    };
    let new_window = args.iter().position(|a| a == NEW_WINDOW_FLAG).map(|i| args.remove(i)).is_some();
    let mut flags = gio::ApplicationFlags::HANDLES_OPEN;
    if new_window {
        flags |= gio::ApplicationFlags::NON_UNIQUE;
    }
    let app = adw::Application::builder()
        .application_id(app_id())
        .flags(flags)
        .build();
    app.connect_shutdown(|_| shut_down());
    connect_workspace_open_events(&app, app_version);
    app.run_with_args(&args).value()
}

/// The last thing the application runs, once its window is gone.
fn shut_down() {
    crate::window_ipc::stop();
    // Quitting right after a save must not cut the write short; a save
    // still queued behind a busy callback runs first.
    drain_deferred();
    STATE.with(|slot| {
        if let Some(state) = slot.borrow().as_ref() {
            if let Ok(mut st) = state.try_borrow_mut() {
                st.model.wait_for_pending_writes();
                // Quit skips `close_workspace`: drop the exact-preview temp tree too.
                #[cfg(feature = "equation-preview")]
                st.equation_preview.shutdown();
                // The editing-preview helper group and its temporary
                // directory go with the app.
                st.model.embedded.terminate_now();
                st.finish_recovery();

            }
        }
    });
    end_terminal();
}

/// Plain launches show Open; OS file requests explicitly select a project.
pub(crate) fn connect_workspace_open_events(app: &adw::Application, app_version: &str) {
    let version = app_version.to_string();
    {
        let version = version.clone();
        app.connect_activate(move |app| {
            // One window and state pair per process: a second plain launch
            // reaching this instance shows the window it already has.
            if let Some(window) = UI
                .with(|ui| ui.window.borrow().clone())
                .filter(|_| window_running())
            {
                window.present();
                return;
            }
            // A plain launch always shows Open. Stored recents remain
            // available for an explicit selection in the welcome screen.
            build_window(app, &version);
        });
    }
    // `application(_:open:)` — files passed on the command line (or via the
    // desktop file) open as projects, mirroring the macOS entry point.
    app.connect_open(move |app, files, _hint| {
        let fresh_window = !window_running();
        if fresh_window {
            build_window(app, &version);
        }
        let cwd = std::env::current_dir().unwrap_or_default();
        let mut paths = Vec::new();
        let mut unresolvable = Vec::new();
        for file in files {
            if let Some(path) = file.path() {
                paths.push(path);
            } else {
                let uri = file.uri();
                let candidate = cwd.join(uri.as_str());
                if candidate.exists() {
                    paths.push(candidate);
                } else {
                    unresolvable.push(uri.to_string());
                }
            }
        }
        if !paths.is_empty() {
            with_app_state_mut(move |st| st.route_batch(paths, fresh_window));
        }
        for uri in unresolvable {
            with_app_state_mut(move |st| st.toast(&format!("Could not open {uri}")));
        }
    });
}

/// This process already built its window and state.
fn window_running() -> bool {
    STATE.with(|s| s.borrow().is_some())
}

fn build_window(app: &adw::Application, app_version: &str) {
    // Channel: worker threads → main context dispatch. The std mpsc receiver
    // blocks on its worker and dispatches only arriving messages onto GTK.
    // The Rc<RefCell<AppState>> remains main-thread-only.
    let (model_tx, model_rx) = std::sync::mpsc::channel::<WorkspaceMessage>();

    let (preferences, unreadable_preferences) = Preferences::standard_with_notice();
    let state = Rc::new(RefCell::new(AppState::new(
        SettingsStore::new(preferences),
        model_tx,
        app_version.to_string(),
    )));
    let lang = resolve_language(state.borrow().appearance.language);
    state.borrow_mut().language = lang;
    LANG.with(|l| l.set(lang));
    STATE.with(|s| *s.borrow_mut() = Some(state.clone()));
    crate::window_ipc::listen();
    state.borrow_mut().install_agent_config_watch();

    UI.with(|ui| build_chrome(app, &state, ui, model_rx));
    if let Some(kept) = unreadable_preferences {
        let st = state.borrow();
        st.toast(&tr1(st.language, "settings.preferences_unreadable", &kept.display().to_string()));
    }
    crate::buffer_recovery::start(&state);

    // Auto-update: check+download+install on a worker thread when the
    // preference allows it. `ExitRequested` means the Windows updater is
    // staged and the process must leave so it can swap binaries.
    if state.borrow().store.auto_install_updates() {
        let version = app_version.to_string();
        std::thread::spawn(move || {
            let result = crate::update::auto_update(&version);
            // `invoke` needs `Send` — only the result crosses; the state is
            // reached through the main-thread-local `STATE` like elsewhere.
            gtk4::glib::MainContext::default().invoke(move || {
                with_app_state_mut(move |st| match result {
                    Ok(Some((info, outcome))) => match outcome {
                        crate::update::InstallOutcome::ExitRequested => {
                            st.leave_for_update();
                        }
                        crate::update::InstallOutcome::AwaitingRestart => {
                            st.toast(&crate::l10n::tr1(
                                st.language,
                                "settings.updates.installed_version",
                                &info.tag,
                            ));
                        }
                        crate::update::InstallOutcome::HandedToTerminal => {
                            st.toast(&crate::l10n::tr(
                                st.language,
                                "settings.updates.install_terminal",
                            ));
                        }
                        crate::update::InstallOutcome::ManualFallback => {
                            st.toast(&crate::l10n::tr(st.language, "settings.updates.manual"));
                        }
                    },
                    Ok(None) => {}
                    Err(e) => st.toast(&crate::l10n::tr1(
                        st.language,
                        "settings.updates.failed",
                        &e,
                    )),
                });
            });
        });
    }
}

fn build_chrome(
    app: &adw::Application,
    state: &Rc<RefCell<AppState>>,
    ui: &UiHandles,
    model_rx: std::sync::mpsc::Receiver<WorkspaceMessage>,
) {
    let lang = state.borrow().language;

    // ── window chrome ──
    let window = adw::ApplicationWindow::new(app);
    window.set_default_size(1280, 800);
    a11y(&window, "pitex.workspace", "app.name");
    ui.window.replace(Some(window.clone()));
    // A detached preview never outlives its workspace window.
    window.connect_destroy(|_| {
        if let Some(preview) = UI.with(|ui| ui.pdf_window.take()) {
            preview.destroy();
        }
    });
    {
        let state = state.clone();
        window.connect_close_request(move |w| {
            let Ok(mut st) = state.try_borrow_mut() else {
                // Busy: ask again once the holder returns instead of ignoring the close.
                let w = w.clone();
                glib::idle_add_local_once(move || w.close());
                return glib::Propagation::Stop;
            };
            if st.allow_window_close {
                return glib::Propagation::Proceed;
            }
            if st.model.remote.is_some() {
                st.stop_and_join_disk_rewrites();
                if !st.model.has_pending_remote_uploads() {
                    st.allow_window_close = true;
                    st.close_after_save();
                    return glib::Propagation::Proceed;
                }
                st.begin_remote_save(RemoteSaveAction::CloseWindow);
                return glib::Propagation::Stop;
            }
            let unsaved = st.local_unsaved(None);
            let states: Vec<_> = unsaved.iter().map(|_| DocumentSaveState::Dirty).collect();
            if close_step(&states, None) == CloseStep::Close {
                return glib::Propagation::Proceed;
            }
            st.present_unsaved_dialog(LocalCloseTarget::Window, unsaved);
            glib::Propagation::Stop
        });
    }


    // Vertical box mirrors ToolbarView's header+content layout; the plain
    // Box keeps the same visuals on both GTK variants. The header itself
    // moves to the window level below, wrapping the whole phase stack.
    let toolbar_view = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
    let header = adw::HeaderBar::new();
    // WindowTitle's subtitle line carries the remote status (macOS shows
    // the same text in the title bar accessory).
    let window_title = adw::WindowTitle::new(crate::identity::current().display_name, "");
    header.set_title_widget(Some(&window_title));
    ui.window_title.replace(Some(window_title.clone()));

    // Navigation side: sidebar toggle.
    let sidebar_toggle = gtk4::Button::from_icon_name("sidebar-show-symbolic");
    compat::initial_tooltip(&sidebar_toggle, &tr(lang, "editor.show_sidebar"));
    a11y(&sidebar_toggle, "pitex.toolbar.sidebar", "editor.show_sidebar");
    {
        let state = state.clone();
        sidebar_toggle.connect_clicked(move |_| {
            with_state_mut(&state, |s| {
                s.model.sidebar_visible = !s.model.sidebar_visible;
                s.refresh_console_visibility();
            });
        });
    }
    header.pack_start(&sidebar_toggle);

    // Trailing controls: open, right sidebar toggle, assistant, settings, find.
    let open_btn = gtk4::Button::from_icon_name("folder-open-symbolic");
    compat::initial_tooltip(&open_btn, &tr(lang, "workspace.open"));
    a11y(&open_btn, "pitex.toolbar.open", "workspace.open");
    ui.open_button.replace(Some(open_btn.clone()));
    {
        let state = state.clone();
        open_btn.connect_clicked(move |b| {
            state.borrow().present_open(Some(b.upcast_ref()));
        });
    }
    header.pack_end(&open_btn);

    let pdf_toggle = gtk4::Button::from_icon_name("x-office-document-symbolic");
    compat::initial_tooltip(&pdf_toggle, &tr(lang, "sidebar.right"));
    a11y(&pdf_toggle, "pitex.toolbar.pdf", "sidebar.right");
    {
        let state = state.clone();
        pdf_toggle.connect_clicked(move |_| {
            with_state_mut(&state, |s| s.toggle_inspector_action());
        });
    }
    header.pack_end(&pdf_toggle);

    let assistant_toggle = gtk4::Button::from_icon_name("starred-symbolic");
    compat::initial_tooltip(&assistant_toggle, &tr(lang, "assistant.title"));
    a11y(&assistant_toggle, "pitex.toolbar.assistant", "assistant.title");
    {
        let state = state.clone();
        assistant_toggle.connect_clicked(move |_| {
            with_state_mut(&state, |s| {
                s.model.toggle_assistant();
                s.refresh_console_visibility();
                s.refresh_assistant();
            });
        });
    }
    header.pack_end(&assistant_toggle);

    let settings_btn = gtk4::Button::from_icon_name("emblem-system-symbolic");
    compat::initial_tooltip(&settings_btn, &tr(lang, "command.settings"));
    a11y(&settings_btn, "pitex.settings", "command.settings");
    {
        let state = state.clone();
        let win = window.clone();
        settings_btn.connect_clicked(move |_| {
            crate::panes::show_settings(&state, &win.clone().upcast());
        });
    }
    header.pack_end(&settings_btn);

    // Primary menu — the macOS menubar's Edit/Build/View command surface.
    let primary = gio::Menu::new();
    let edit_section = gio::Menu::new();
    edit_section.append(
        Some(&tr(lang, "command.toggle_comment")),
        Some("win.comment"),
    );
    let insert_menu = gio::Menu::new();
    insert_menu.append(Some(&tr(lang, "command.insert_table")), Some("win.inserttable"));
    insert_menu.append(Some(&tr(lang, "command.insert_figure")), Some("win.insertfigure"));
    edit_section.append_submenu(Some(&tr(lang, "command.insert_menu")), &insert_menu);
    edit_section.append(
        Some(&tr(lang, "command.toggle_fold")),
        Some("win.togglefold"),
    );
    edit_section.append(
        Some(&tr(lang, "command.format_document")),
        Some("win.formatdocument"),
    );
    edit_section.append(
        Some(&tr(lang, "command.check_grammar")),
        Some("win.checkgrammar"),
    );
    edit_section.append(
        Some(&tr(lang, "command.send_selection_ai")),
        Some("win.sendsel"),
    );
    edit_section.append(Some(&tr(lang, "command.zotero_cite")), Some("win.zoterocite"));
    edit_section.append(Some(&tr(lang, "command.add_reference")), Some("win.addreference"));
    let format_menu = gio::Menu::new();
    for command in editor_feature::editor_text::SURROUND_COMMANDS {
        format_menu.append(Some(&tr(lang, command.title)), Some(&format!("win.surround::{}", command.title)));
    }
    let environment_section = gio::Menu::new();
    environment_section.append(Some(&tr(lang, "command.format_environment")), Some("win.wrapenv"));
    format_menu.append_section(None, &environment_section);
    edit_section.append_submenu(Some(&tr(lang, "command.format_menu")), &format_menu);
    primary.append_section(Some(&tr(lang, "command.project")), &edit_section);
    let navigation_section = gio::Menu::new();
    for (key, action) in [
        ("command.quick_open", "win.quickopen"),
        ("command.go_to_line", "win.gotoline"),
        ("command.go_to_symbol", "win.gotosymbol"),
        ("command.go_to_definition", "win.gotodefinition"),
        ("command.rename_label", "win.renamelabel"),
        ("command.add_next_occurrence", "win.addnextoccurrence"),
        ("command.select_all_occurrences", "win.selectalloccurrences"),
    ] {
        let item = gio::MenuItem::new(Some(&tr(lang, key)), Some(action));
        // Editor keys are no window accelerator, so the item names its key itself.
        if let Some((accel, _)) = EDITOR_SHORTCUTS.iter().find(|(_, name)| *name == action) {
            item.set_attribute_value("accel", Some(&accel.to_variant()));
        }
        navigation_section.append_item(&item);
    }
    primary.append_section(None, &navigation_section);
    let build_section = gio::Menu::new();
    build_section.append(Some(&tr(lang, "command.build")), Some("win.build"));
    build_section.append(
        Some(&tr(lang, "command.cancel_build")),
        Some("win.cancelbuild"),
    );
    build_section.append(Some(&tr(lang, "command.clean")), Some("win.clean"));
    build_section.append(
        Some(&tr(lang, "command.run_custom")),
        Some("win.runcustom"),
    );
    build_section.append(
        Some(&tr(lang, "command.sync_forward")),
        Some("win.syncforward"),
    );
    build_section.append(Some(&tr(lang, "command.check_chktex")), Some("win.lint"));
    build_section.append(Some(&tr(lang, "command.next_issue")), Some("win.nextissue"));
    build_section.append(Some(&tr(lang, "command.previous_issue")), Some("win.previousissue"));
    #[cfg(feature = "equation-preview")]
    build_section.append(
        Some(&tr(lang, "command.exact_equation_preview")),
        Some("win.exactequation"),
    );
    primary.append_section(Some(&tr(lang, "command.build_menu")), &build_section);
    let view_section = gio::Menu::new();
    view_section.append(
        Some(&tr(lang, "command.toggle_inspector")),
        Some("win.inspector"),
    );
    view_section.append(
        Some(&tr(lang, "command.toggle_bottom")),
        Some("win.bottompanel"),
    );
    view_section.append(
        Some(&tr(lang, "command.toggle_sidebar")),
        Some("win.sidebar"),
    );
    view_section.append(
        Some(&tr(lang, "command.focus_next_pane")),
        Some("win.focusnextpane"),
    );
    view_section.append(
        Some(&tr(lang, "command.focus_previous_pane")),
        Some("win.focusprevpane"),
    );
    view_section.append(Some(&tr(lang, "command.fold_all")), Some("win.foldall"));
    view_section.append(Some(&tr(lang, "command.unfold_all")), Some("win.unfoldall"));
    view_section.append(
        Some(&tr(lang, "command.split_editor")),
        Some("win.spliteditor"),
    );
    primary.append_section(Some(&tr(lang, "command.view")), &view_section);
    let tail_section = gio::Menu::new();
    tail_section.append(
        Some(&tr(lang, "command.settings")),
        Some("win.settings"),
    );
    primary.append_section(None, &tail_section);
    let primary_btn = gtk4::MenuButton::new();
    primary_btn.set_icon_name("open-menu-symbolic");
    primary_btn.set_menu_model(Some(&primary));
    compat::initial_tooltip(&primary_btn, &tr(lang, "command.view"));
    a11y(&primary_btn, "pitex.menu.primary", "command.view");
    header.pack_end(&primary_btn);

    let find_btn = gtk4::Button::from_icon_name("edit-find-symbolic");
    compat::initial_tooltip(&find_btn, &tr(lang, "editor.find"));
    a11y(&find_btn, "pitex.toolbar.find", "editor.find");
    {
        find_btn.connect_clicked(move |_| {
            UI.with(|ui| {
                if let Some(bar) = ui.search_bar.borrow().as_ref() {
                    bar.set_search_mode(!bar.is_search_mode());
                }
            });
        });
    }
    header.pack_end(&find_btn);

    // ── central three-column layout ──
    let outer = gtk4::Paned::new(gtk4::Orientation::Horizontal);
    outer.set_resize_start_child(false);
    // Fixed minimum like the macOS sidebar (minWidth 170): the divider
    // stops at the sidebar's min width — shrinking further would allocate
    // below the min and GTK would shift+clip the content. The editor is
    // protected by inner.shrink_start_child(false) below.
    outer.set_shrink_start_child(false);
    ui.outer_paned.replace(Some(outer.clone()));

    let inner = gtk4::Paned::new(gtk4::Orientation::Horizontal);
    inner.set_resize_end_child(false);
    inner.set_shrink_end_child(false);
    // The editor column must never be squeezed below its minimum — the
    // preview absorbs the deficit instead (clipped, not overlapped).
    inner.set_shrink_start_child(false);
    ui.inner_paned.replace(Some(inner.clone()));

    // Sidebar.
    let sidebar = build_sidebar(state, ui);
    outer.set_start_child(Some(&sidebar));
    outer.set_end_child(Some(&inner));

    // Center: editor column over the console in a vertical pane.
    let console_paned = gtk4::Paned::new(gtk4::Orientation::Vertical);
    console_paned.set_resize_start_child(true);
    console_paned.set_shrink_end_child(false);
    ui.console_paned.replace(Some(console_paned.clone()));
    let editor_column = build_editor_column(state, ui);
    console_paned.set_start_child(Some(&editor_column));
    let console = crate::panes::build_console(state, ui);
    console_paned.set_end_child(Some(&console));
    console_paned.set_position(520);
    inner.set_start_child(Some(&console_paned));

    // Right inspector: PDF preview.
    let preview = crate::panes::build_preview_pane(state, ui);
    inner.set_end_child(Some(&preview));
    // GTK clamps these positions to the children's minimum sizes: the sidebar
    // starts at its own, and the preview gets what the editor leaves it.
    inner.set_position(560);
    outer.set_position(0);

    outer.set_vexpand(true);
    toolbar_view.append(&outer);

    // ── phase stack overlays the whole window ──
    let root_stack = gtk4::Stack::new();
    root_stack.add_named(&empty_page(state, ui), Some("empty"));
    root_stack.add_named(&loading_page(state), Some("loading"));
    root_stack.add_named(&error_page(state, ui), Some("error"));
    root_stack.add_named(&toolbar_view, Some("ready"));
    root_stack.set_visible_child_name("empty");
    ui.root_stack.replace(Some(root_stack.clone()));

    // Toast overlay wraps everything.
    let toast = adw::ToastOverlay::new();
    toast.set_child(Some(&root_stack));
    ui.toast_overlay.replace(Some(toast.clone()));
    #[cfg(feature = "modern-gtk")]
    {
        // The header is the window's top bar — window controls (min/max/
        // close on Windows, close/min/max per decoration layout on Linux)
        // appear on every stack page.
        let chrome = adw::ToolbarView::new();
        chrome.add_top_bar(&header);
        chrome.set_content(Some(&toast));
        window.set_content(Some(&chrome));
    }
    #[cfg(not(feature = "modern-gtk"))]
    {
        // libadwaita 1.1 has no ToolbarView — a plain vertical box puts the
        // same header (and its window controls) above every stack page.
        let chrome = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        chrome.append(&header);
        toast.set_vexpand(true);
        chrome.append(&toast);
        window.set_content(Some(&chrome));
    }

    // ── keyboard shortcuts — the macOS `AppCommands` accelerator surface,
    // defaults in `keybindings::COMMANDS`, user overrides from Settings.
    // ⌘L go to line (Ctrl+G here), F12 definition and F2 rename label are EDITOR_SHORTCUTS.
    crate::keybindings::apply(app.upcast_ref(), &crate::keybindings::load(&state.borrow().store));
    app.set_accels_for_action("win.togglefold", &["<Control><Shift>bracketleft", "<Control><Shift>braceleft"]);
    app.set_accels_for_action("win.focusnextpane", &["F6"]);
    app.set_accels_for_action("win.focusprevpane", &["<Shift>F6"]);
    // ⌘⇧B/I/E/M on macOS: Ctrl+B is Build, so formatting takes Ctrl+Shift.
    for command in editor_feature::editor_text::SURROUND_COMMANDS {
        if let Some(key) = command.key {
            app.set_accels_for_action(&format!("win.surround::{}", command.title), &[&format!("<Control><Shift>{key}")]);
        }
    }
    app.set_accels_for_action("win.formatdocument", &["<Shift><Alt>f"]);
    if cfg!(windows) {
        install_altgr_keys(&window);
    }

    let save_action = gio::SimpleAction::new("save", None);
    {
        let state = state.clone();
        save_action.connect_activate(move |_, _| state.borrow_mut().save_action());
    }
    window.add_action(&save_action);
    ui.save_action.replace(Some(save_action.clone()));
    let build_action = gio::SimpleAction::new("build", None);
    {
        let state = state.clone();
        build_action.connect_activate(move |_, _| state.borrow_mut().toggle_build_action());
    }
    window.add_action(&build_action);
    let cancel_action = gio::SimpleAction::new("cancelbuild", None);
    {
        let state = state.clone();
        cancel_action.connect_activate(move |_, _| state.borrow_mut().cancel_build_action());
    }
    window.add_action(&cancel_action);
    let custom_action = gio::SimpleAction::new("runcustom", None);
    {
        let state = state.clone();
        custom_action.connect_activate(move |_, _| state.borrow_mut().run_custom_command_action());
    }
    window.add_action(&custom_action);
    let clean_action = gio::SimpleAction::new("clean", None);
    {
        let state = state.clone();
        clean_action.connect_activate(move |_, _| state.borrow_mut().clean_artifacts_action());
    }
    window.add_action(&clean_action);
    UI.with(|ui| ui.clean_action.replace(Some(clean_action.clone())));
    let comment_action = gio::SimpleAction::new("comment", None);
    {
        let state = state.clone();
        comment_action.connect_activate(move |_, _| state.borrow_mut().toggle_comment_action());
    }
    window.add_action(&comment_action);
    let fold_action = gio::SimpleAction::new("togglefold", None);
    {
        let state = state.clone();
        fold_action.connect_activate(move |_, _| state.borrow_mut().toggle_fold_action());
    }
    window.add_action(&fold_action);
    for (name, forward) in [("focusnextpane", true), ("focusprevpane", false)] {
        let action = gio::SimpleAction::new(name, None);
        let state = state.clone();
        action.connect_activate(move |_, _| state.borrow_mut().focus_pane_action(forward));
        window.add_action(&action);
    }
    for (name, folded) in [("foldall", true), ("unfoldall", false)] {
        let action = gio::SimpleAction::new(name, None);
        let state = state.clone();
        action.connect_activate(move |_, _| {
            let fold = state.borrow().fold.clone();
            if let Some(fold) = fold {
                fold.set_all_folded(folded);
            }
        });
        window.add_action(&action);
    }
    for (name, all) in [("addnextoccurrence", false), ("selectalloccurrences", true)] {
        let action = gio::SimpleAction::new(name, None);
        let state = state.clone();
        action.connect_activate(move |_, _| {
            let (mc, fold) = {
                let st = state.borrow();
                (st.multi_cursor.clone(), st.fold.clone())
            };
            if let Some(mc) = mc {
                if all {
                    mc.select_all_occurrences();
                } else {
                    mc.add_next_occurrence();
                }
                // An occurrence in folded text would be edited unseen.
                if let Some(fold) = fold {
                    fold.reveal(&mc.ranges());
                }
            }
        });
        window.add_action(&action);
    }
    let surround_action = gio::SimpleAction::new("surround", Some(glib::VariantTy::STRING));
    {
        let state = state.clone();
        surround_action.connect_activate(move |_, title| {
            let title = title.and_then(|t| t.str());
            if let Some(command) = editor_feature::editor_text::SURROUND_COMMANDS.iter().find(|c| Some(c.title) == title) {
                state.borrow_mut().surround_action(command.prefix, command.suffix);
            }
        });
    }
    window.add_action(&surround_action);
    let wrapenv_action = gio::SimpleAction::new("wrapenv", None);
    {
        let state = state.clone();
        wrapenv_action.connect_activate(move |_, _| state.borrow_mut().wrap_environment_dialog());
    }
    window.add_action(&wrapenv_action);
    let insert_table_action = gio::SimpleAction::new("inserttable", None);
    {
        let state = state.clone();
        insert_table_action.connect_activate(move |_, _| state.borrow_mut().insert_table_dialog());
    }
    window.add_action(&insert_table_action);
    let insert_figure_action = gio::SimpleAction::new("insertfigure", None);
    {
        let state = state.clone();
        insert_figure_action.connect_activate(move |_, _| state.borrow_mut().insert_figure_dialog());
    }
    window.add_action(&insert_figure_action);
    let format_action = gio::SimpleAction::new("formatdocument", None);
    {
        let state = state.clone();
        format_action.connect_activate(move |_, _| state.borrow_mut().format_document_action());
    }
    window.add_action(&format_action);
    let lint_action = gio::SimpleAction::new("lint", None);
    {
        let state = state.clone();
        lint_action.connect_activate(move |_, _| state.borrow_mut().lint_action());
    }
    window.add_action(&lint_action);
    let grammar_action = gio::SimpleAction::new("checkgrammar", None);
    {
        let state = state.clone();
        grammar_action.connect_activate(move |_, _| state.borrow_mut().check_grammar_action());
    }
    window.add_action(&grammar_action);
    let export_bundle_action = gio::SimpleAction::new("exportbundle", None);
    {
        let state = state.clone();
        export_bundle_action.connect_activate(move |_, _| state.borrow_mut().export_submission_bundle_action());
    }
    window.add_action(&export_bundle_action);
    let sendsel_action = gio::SimpleAction::new("sendsel", None);
    {
        let state = state.clone();
        sendsel_action.connect_activate(move |_, _| state.borrow_mut().send_selection_action());
    }
    window.add_action(&sendsel_action);
    let zotero_action = gio::SimpleAction::new("zoterocite", None);
    {
        let state = state.clone();
        zotero_action.connect_activate(move |_, _| state.borrow_mut().zotero_cite_action());
    }
    window.add_action(&zotero_action);
    let add_reference_action = gio::SimpleAction::new("addreference", None);
    {
        let state = state.clone();
        add_reference_action.connect_activate(move |_, _| state.borrow_mut().add_reference_action());
    }
    window.add_action(&add_reference_action);
    let pin_action = gio::SimpleAction::new("pintarget", None);
    {
        let state = state.clone();
        pin_action.connect_activate(move |_, _| state.borrow_mut().pin_target_action());
    }
    window.add_action(&pin_action);
    let navigation_actions: [(&str, fn(&mut AppState)); 5] = [
        ("quickopen", AppState::quick_open_action),
        ("gotoline", AppState::go_to_line_action),
        ("gotosymbol", AppState::go_to_symbol_action),
        ("gotodefinition", AppState::go_to_definition_action),
        ("renamelabel", AppState::rename_label_action),
    ];
    for (name, run) in navigation_actions {
        let action = gio::SimpleAction::new(name, None);
        let state = state.clone();
        action.connect_activate(move |_, _| run(&mut state.borrow_mut()));
        window.add_action(&action);
    }
    let close_action = gio::SimpleAction::new("close", None);
    {
        let state = state.clone();
        close_action.connect_activate(move |_, _| state.borrow_mut().close_tab_action());
    }
    window.add_action(&close_action);
    let close_project_action = gio::SimpleAction::new("closeproject", None);
    {
        let state = state.clone();
        close_project_action.connect_activate(move |_, _| state.borrow_mut().close_action());
    }
    window.add_action(&close_project_action);
    for (name, offset) in [("nexttab", 1), ("previoustab", -1)] {
        let action = gio::SimpleAction::new(name, None);
        let state = state.clone();
        action.connect_activate(move |_, _| state.borrow_mut().activate_adjacent_document(offset));
        window.add_action(&action);
    }
    let reopen_action = gio::SimpleAction::new("reopentab", None);
    {
        let state = state.clone();
        reopen_action.connect_activate(move |_, _| state.borrow_mut().reopen_closed_document());
    }
    window.add_action(&reopen_action);
    let assistant_action = gio::SimpleAction::new("assistant", None);
    {
        let state = state.clone();
        assistant_action.connect_activate(move |_, _| state.borrow_mut().toggle_assistant_action());
    }
    window.add_action(&assistant_action);
    let inspector_action = gio::SimpleAction::new("inspector", None);
    {
        let state = state.clone();
        inspector_action.connect_activate(move |_, _| state.borrow_mut().toggle_inspector_action());
    }
    window.add_action(&inspector_action);
    let bottom_action = gio::SimpleAction::new("bottompanel", None);
    {
        let state = state.clone();
        bottom_action.connect_activate(move |_, _| state.borrow_mut().toggle_bottom_panel_action());
    }
    window.add_action(&bottom_action);
    let sidebar_action = gio::SimpleAction::new("sidebar", None);
    {
        let state = state.clone();
        sidebar_action.connect_activate(move |_, _| state.borrow_mut().toggle_sidebar_action());
    }
    window.add_action(&sidebar_action);
    let split_action = gio::SimpleAction::new("spliteditor", None);
    {
        let state = state.clone();
        split_action.connect_activate(move |_, _| state.borrow_mut().toggle_split_editor());
    }
    window.add_action(&split_action);
    let settings_action = gio::SimpleAction::new("settings", None);
    {
        let state = state.clone();
        let win = window.clone();
        settings_action.connect_activate(move |_, _| {
            crate::panes::show_settings(&state, &win.clone().upcast());
        });
    }
    window.add_action(&settings_action);
    let find_action = gio::SimpleAction::new("find", None);
    find_action.connect_activate(move |_, _| {
        UI.with(|ui| {
            if let Some(bar) = ui.search_bar.borrow().as_ref() {
                bar.set_search_mode(true);
                if let Some(entry) = ui.search_entry.borrow().as_ref() { entry.grab_focus(); }
            }
        });
    });
    window.add_action(&find_action);
    let project_find_action = gio::SimpleAction::new("projectfind", None);
    {
        let state = state.clone();
        project_find_action.connect_activate(move |_, _| state.borrow_mut().show_project_search());
    }
    window.add_action(&project_find_action);
    let sync_action = gio::SimpleAction::new("syncforward", None);
    {
        let state = state.clone();
        sync_action.connect_activate(move |_, _| state.borrow_mut().sync_forward_action());
    }
    window.add_action(&sync_action);
    for (name, forward) in [("nextissue", true), ("previousissue", false)] {
        let action = gio::SimpleAction::new(name, None);
        let state = state.clone();
        action.connect_activate(move |_, _| state.borrow_mut().step_issue_action(forward));
        window.add_action(&action);
    }
    #[cfg(feature = "equation-preview")]
    {
        let exact_action = gio::SimpleAction::new("exactequation", None);
        // Set once at construction; held outside the state because the
        // request may re-enter it through GTK.
        let host = state.borrow().equation_preview.clone();
        exact_action.connect_activate(move |_, _| host.request_exact());
        window.add_action(&exact_action);
    }
    // Open Recent — `win.openrecent(5)` parses bare integer `5` via
    // g_variant_parse as int32 ("i").
    let openrecent_action = gio::SimpleAction::new(
        "openrecent",
        Some(glib::VariantTy::new("i").expect("variant ty")),
    );
    {
        let state = state.clone();
        openrecent_action.connect_activate(move |_, param| {
            if let Some(i) = param.and_then(|p| p.get::<i32>()) {
                state.borrow_mut().open_recent_action(i);
            }
        });
    }
    window.add_action(&openrecent_action);
    let clearrecents_action = gio::SimpleAction::new("clearrecents", None);
    {
        let state = state.clone();
        clearrecents_action
            .connect_activate(move |_, _| state.borrow_mut().clear_recents_action());
    }
    window.add_action(&clearrecents_action);
    // "Open via SSH…" is the remote-session entry in the "+" menu.
    {
        let openssh_action = gio::SimpleAction::new("openssh", None);
        {
            let state = state.clone();
            // The sheet reads saved devices through STATE; hold no borrow.
            openssh_action.connect_activate(move |_, _| {
                let lang = state.borrow().language;
                crate::ssh_ui::present_open_via_ssh(lang);
            });
        }
        window.add_action(&openssh_action);

    }

    // Wait off-thread; idle applications no longer poll empty channels.
    std::thread::spawn(move || {
        while let Ok(message) = model_rx.recv() {
            glib::idle_add_once(move || {
                STATE.with(|slot| {
                    if let Some(state) = slot.borrow().as_ref() {
                        state.borrow_mut().dispatch(message);
                    }
                });
            });
        }
    });

    // Git Integration — refresh while the pane is visible. VSCode watches
    // the worktree; a light 4s poll (32s over SSH) covers external `git`
    // CLI changes too.
    // A suspended window (minimized or fully hidden, GTK 4.12+) runs no git
    // subprocesses and refreshes the moment it shows again.
    {
        let state = state.clone();
        let window = window.downgrade();
        let mut tick = 0u32;
        glib::timeout_add_local(Duration::from_secs(4), move || {
            if window.upgrade().is_some_and(|window| window_suspended(&window)) {
                return glib::ControlFlow::Continue;
            }
            let Ok(s) = state.try_borrow_mut() else {
                return glib::ControlFlow::Continue;
            };
            tick = tick.wrapping_add(1);
            if s.model.console_section == ConsoleSection::Git
                && s.model.bottom_panel_visible
                && !s.model.git_busy
                && crate::git::git_poll_due(s.model.remote.is_some(), tick)
            {
                s.refresh_git();
            }
            glib::ControlFlow::Continue
        });
    }

    if window.find_property("suspended").is_some() {
        let state = state.clone();
        window.connect_notify_local(Some("suspended"), move |window, _| {
            if window_suspended(window) {
                return;
            }
            let Ok(s) = state.try_borrow_mut() else { return };
            if s.model.console_section == ConsoleSection::Git
                && s.model.bottom_panel_visible
                && !s.model.git_busy
            {
                s.refresh_git();
            }
        });
    }

    state.borrow_mut().apply_theme();
    // System mode: when the OS flips light/dark the effective palette
    // changes — re-resolve colors like the Swift `effectiveAppearance`
    // observation does. Under a pinned Force* scheme `dark` never fires.
    {
        let state = state.clone();
        // Settings' theme preset emits this under its own borrow; queue then.
        adw::StyleManager::default().connect_dark_notify(move |_| {
            with_state_mut(&state, |s| {
                s.apply_theme();
                s.rehighlight();
                // A `system` Markdown theme tracks the app appearance.
                s.render_markdown_now();
            });
        });
    }
    // Window came forward: pull when the last pull is over a minute old
    // (`pullRemoteIfStale` on `.onChange(of: scenePhase)`).
    {
        let state = state.clone();
        window.connect_notify_local(Some("is-active"), move |window, _| {
            if !window.is_active() { return; }
            let Ok(mut st) = state.try_borrow_mut() else { return };
            st.model.pull_remote_if_stale();
            st.refresh_remote_status();
        });
    }
    state.borrow_mut().refresh_phase();
    window.present();

    // `applicationDidFinishLaunching` — the agent runtime self-installs on
    // first launch and refreshes its bundled skills every launch, then the
    // agent is prepared.
    install_agent_runtime(false);
}

/// Installs the agent runtime off the main thread (or waits for the one
/// already running), then reconnects an Assistant that was already opened;
/// a failure is shown in that Assistant with the Install button.
/// `reinstall` (the Settings row, with the agent already stopped) installs
/// even over a current runtime, reports the outcome in a toast and restarts
/// the agent on whichever runtime is then in place.
pub(crate) fn install_agent_runtime(reinstall: bool) {
    std::thread::spawn(move || {
        let result = if reinstall {
            crate::agent::pi_installer::reinstall().map(Some)
        } else {
            crate::agent::pi_installer::ensure_installed().map(|_| None)
        };
        glib::idle_add_once(move || {
            with_app_state_mut(move |st| {
                if reinstall {
                    let lang = st.language;
                    st.toast(&match &result {
                        Ok(version) => tr1(lang, "settings.ai.agent_updated", version.as_deref().unwrap_or_default()),
                        Err(error) => tr1(lang, "settings.ai.skill_failed", error),
                    });
                    if let Some(agent) = st.agent.as_mut() {
                        agent.restart();
                    }
                    st.refresh_assistant();
                    return;
                }
                if st.agent.is_some() {
                    if let Some(agent) = st.agent.as_mut().filter(|a| a.wants_connection) {
                        match result {
                            Ok(_) => agent.prepare(),
                            Err(error) => agent.fail_connection(error),
                        }
                    }
                    st.refresh_assistant();
                }
            });
        });
    });
}

fn empty_page(state: &Rc<RefCell<AppState>>, ui: &UiHandles) -> gtk4::Widget {
    let lang = state.borrow().language;
    let page = adw::StatusPage::new();
    page.set_title(&tr(lang, "workspace.no_project"));
    page.set_description(Some(&tr(lang, "workspace.no_project_detail")));
    page.set_icon_name(Some("folder-open-symbolic"));
    a11y(&page, "pitex.noProject", "workspace.no_project");
    let button = gtk4::Button::with_label(&tr(lang, "workspace.open"));
    button.set_halign(gtk4::Align::Center);
    button.add_css_class("suggested-action");
    button.add_css_class("pill");
    a11y(&button, "pitex.open", "workspace.open");
    {
        let state = state.clone();
        button.connect_clicked(move |b| {
            state.borrow().present_open(Some(b.upcast_ref()));
        });
    }
    let welcome = gtk4::Box::new(gtk4::Orientation::Vertical, 8);
    welcome.set_halign(gtk4::Align::Center);
    welcome.append(&button);
    // The welcome screen's second entry point (macOS "Open via SSH…").
    {
        let ssh_button = gtk4::Button::with_label(&tr(lang, "command.open_via_ssh"));
        ssh_button.add_css_class("pill");
        ssh_button.set_halign(gtk4::Align::Center);
        a11y(&ssh_button, "pitex.openViaSSH", "command.open_via_ssh");
        ssh_button.connect_clicked(move |_| crate::ssh_ui::present_open_via_ssh(lang));
        welcome.append(&ssh_button);
    }
    page.set_child(Some(&welcome));
    ui.status_page.replace(Some(page.clone()));
    page.upcast()
}

fn loading_page(state: &Rc<RefCell<AppState>>) -> gtk4::Widget {
    let lang = state.borrow().language;
    let page = adw::StatusPage::new();
    page.set_title(&tr(lang, "state.loading"));
    page.set_icon_name(Some("folder-open-symbolic"));
    let spinner = gtk4::Spinner::new();
    spinner.start();
    page.set_child(Some(&spinner));
    a11y(&page, "pitex.loading", "state.loading");
    page.upcast()
}

fn error_page(state: &Rc<RefCell<AppState>>, ui: &UiHandles) -> gtk4::Widget {
    let lang = state.borrow().language;
    let page = adw::StatusPage::new();
    page.set_title(&tr(lang, "error.title"));
    page.set_icon_name(Some("dialog-error-symbolic"));
    a11y(&page, "pitex.error", "error.title");
    let button = gtk4::Button::with_label(&tr(lang, "command.open"));
    button.set_halign(gtk4::Align::Center);
    {
        let state = state.clone();
        button.connect_clicked(move |b| {
            state.borrow().present_open(Some(b.upcast_ref()));
        });
    }
    page.set_child(Some(&button));
    let _ = ui; // status_page shared with empty state
    page.upcast()
}

/// Symbols popover — the GTK counterpart of `SymbolsPaletteView`: a
/// category picker over a glyph grid from the shared `TEX_SYMBOLS`
/// catalogue. A click inserts the exact LaTeX command at the caret (or
/// copies it to the clipboard when no editable editor is showing) and
/// closes the popover.
fn build_symbols_popover(state: &Rc<RefCell<AppState>>) -> gtk4::Popover {
    let lang = LANG.with(|l| l.get());
    let popover = gtk4::Popover::new();
    let root = gtk4::Box::new(gtk4::Orientation::Vertical, 6);
    root.set_margin_top(8);
    root.set_margin_bottom(8);
    root.set_margin_start(8);
    root.set_margin_end(8);
    a11y(&root, "pitex.symbols.palette", "editor.symbols");

    let titles: Vec<String> = language_core::SymbolCategory::ALL
        .iter()
        .map(|category| tr(lang, category.title_key()))
        .collect();
    let title_strs: Vec<&str> = titles.iter().map(String::as_str).collect();
    let picker = gtk4::DropDown::from_strings(&title_strs);
    a11y(&picker, "pitex.symbols.category", "editor.symbols");
    root.append(&picker);

    let flow = gtk4::FlowBox::new();
    flow.set_selection_mode(gtk4::SelectionMode::None);
    flow.set_min_children_per_line(6);
    flow.set_max_children_per_line(12);
    flow.set_homogeneous(true);
    let scroller = gtk4::ScrolledWindow::new();
    scroller.set_min_content_width(360);
    scroller.set_min_content_height(240);
    scroller.set_child(Some(&flow));
    root.append(&scroller);
    popover.set_child(Some(&root));

    let rebuild = {
        let popover = popover.clone();
        let state = state.clone();
        move |flow: &gtk4::FlowBox, index: u32| {
            while let Some(child) = flow.first_child() {
                flow.remove(&child);
            }
            let Some(&category) = language_core::SymbolCategory::ALL.get(index as usize)
            else {
                return;
            };
            for symbol in language_core::symbols_in(category) {
                let button = gtk4::Button::with_label(symbol.glyph);
                compat::initial_tooltip(&button, symbol.command);
                let command = symbol.command;
                let popover = popover.clone();
                let state = state.clone();
                button.connect_clicked(move |button| {
                    popover.popdown();
                    let clipboard = button.clipboard();
                    with_state_mut(&state, move |s| {
                        if !s.insert_at_cursor_action(command) {
                            clipboard.set_text(command);
                        }
                    });
                });
                flow.append(&button);
            }
        }
    };
    rebuild(&flow, 0);
    {
        let flow = flow.clone();
        picker.connect_selected_notify(move |picker| rebuild(&flow, picker.selected()));
    }
    popover
}

fn build_sidebar(state: &Rc<RefCell<AppState>>, ui: &UiHandles) -> gtk4::Widget {
    let lang = state.borrow().language;
    let root = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
    a11y(&root, "pitex.projectOutline", "sidebar.outline");
    root.set_size_request(170, -1); // macOS sidebar minWidth parity

    let structure = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
    structure.set_size_request(-1, 120);
    let navigator = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
    navigator.set_size_request(-1, 160);

    // Section picker (segmented → DropDown is the compact GTK equivalent).
    let section_items = [
        tr(lang, "sidebar.outline"),
        tr(lang, "sidebar.labels"),
        tr(lang, "sidebar.bibtex"),
    ];
    let section_strs: Vec<&str> = section_items.iter().map(String::as_str).collect();
    let sections = gtk4::DropDown::from_strings(&section_strs);
    sections.set_margin_start(6);
    sections.set_margin_end(6);
    sections.set_margin_top(6);
    sections.set_margin_bottom(6);
    a11y(&sections, "pitex.sidebar.section", "sidebar.outline");
    {
        let state = state.clone();
        sections.connect_selected_notify(move |dd| {
            let section = match dd.selected() {
                1 => SidebarSection::Labels,
                2 => SidebarSection::BibTeX,
                _ => SidebarSection::Outline,
            };
            with_state_mut(&state, move |s| {
                s.model.sidebar_section = section;
                s.refresh_sidebar();
            });
        });
    }
    ui.sidebar_section_dropdown.replace(Some(sections.clone()));
    structure.append(&sections);
    structure.append(&gtk4::Separator::new(gtk4::Orientation::Horizontal));

    // Section content stack.
    let stack = gtk4::Stack::new();
    stack.set_vexpand(true);
    for (name, handle) in [("outline", &ui.outline_list), ("labels", &ui.labels_list)] {
        let scroll = gtk4::ScrolledWindow::new();
        scroll.set_vexpand(true);
        let store = gio::ListStore::new::<glib::BoxedAnyObject>();
        let state = state.clone();
        let outline = name == "outline";
        let list = row_list(&store, move |index| {
            with_state_mut(&state, move |s| {
                let index = index as usize;
                let target = if outline {
                    s.model.outline_items.get(index).map(|i| (i.file.clone(), i.line))
                } else {
                    s.model.label_items.get(index).map(|i| (i.file.clone(), i.line))
                };
                if let Some((file, line)) = target {
                    s.open_at(file, line, 0);
                }
            });
        });
        list.add_css_class("navigation-sidebar");
        a11y(&list, if outline { "pitex.sidebar.outline" } else { "pitex.sidebar.labels" }, "sidebar.outline");
        scroll.set_child(Some(&list));
        handle.replace(Some(store));
        stack.add_named(&scroll, Some(name));
    }
    {
        let scroll = gtk4::ScrolledWindow::new();
        scroll.set_vexpand(true);
        let store = gio::ListStore::new::<glib::BoxedAnyObject>();
        let list = bib_row_list(&store, state, lang);
        list.add_css_class("navigation-sidebar");
        a11y(&list, "pitex.sidebar.bibtex", "sidebar.outline");
        scroll.set_child(Some(&list));
        ui.bib_list.replace(Some(store));
        let page = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        let filter = gtk4::SearchEntry::new();
        filter.set_placeholder_text(Some(&tr(lang, "sidebar.bib_filter")));
        filter.set_margin_start(6);
        filter.set_margin_end(6);
        filter.set_margin_bottom(4);
        a11y(&filter, "pitex.sidebar.bibtex.filter", "sidebar.bib_filter");
        filter.set_hexpand(true);
        let state = state.clone();
        filter.connect_search_changed(move |entry| {
            let text = entry.text().to_string();
            with_state_mut(&state, move |s| {
                s.bibliography_filter = text;
                s.refresh_sidebar();
            });
        });
        let header = gtk4::Box::new(gtk4::Orientation::Horizontal, 2);
        header.set_margin_end(6);
        header.append(&filter);
        for (icon, action, id, key) in [
            ("list-add-symbolic", "win.addreference", "pitex.sidebar.bibtex.addReference", "command.add_reference"),
            ("x-office-address-book-symbolic", "win.zoterocite", "pitex.sidebar.bibtex.zotero", "command.zotero_cite"),
        ] {
            let button = gtk4::Button::from_icon_name(icon);
            button.add_css_class("flat");
            button.set_valign(gtk4::Align::Start);
            button.set_action_name(Some(action));
            compat::initial_tooltip(&button, &tr(lang, key));
            a11y(&button, id, key);
            header.append(&button);
        }
        page.append(&header);
        ui.bib_filter.replace(Some(filter));
        let note_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 4);
        note_row.set_margin_start(10);
        note_row.set_margin_end(6);
        note_row.set_margin_bottom(4);
        note_row.set_visible(false);
        let note = gtk4::Label::new(None);
        note.set_xalign(0.0);
        note.set_hexpand(true);
        note.set_wrap(true);
        note.set_selectable(true);
        note.add_css_class("caption");
        note.add_css_class("dim-label");
        note.set_widget_name("pitex.sidebar.bibtex.note");
        note_row.append(&note);
        let dismiss = gtk4::Button::from_icon_name("window-close-symbolic");
        dismiss.add_css_class("flat");
        dismiss.set_valign(gtk4::Align::Start);
        a11y(&dismiss, "pitex.sidebar.bibtex.note.dismiss", "command.close");
        dismiss.connect_clicked(|_| with_app_state_mut(|s| s.set_bibliography_note(None)));
        note_row.append(&dismiss);
        page.append(&note_row);
        ui.bib_note.replace(Some((note_row, note)));
        page.append(&scroll);
        stack.add_named(&page, Some("bibtex"));
    }

    // TODOs shares the lower pane with Project; task actions stay unchanged.
    let todos_page = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
    let todos_header = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
    todos_header.set_margin_start(10);
    todos_header.set_margin_end(6);
    todos_header.set_margin_top(4);
    let todos_title = gtk4::Label::new(Some(&tr(lang, "sidebar.todos")));
    todos_title.set_xalign(0.0);
    todos_title.set_hexpand(true);
    todos_title.add_css_class("caption");
    todos_title.add_css_class("dim-label");
    todos_header.append(&todos_title);
    let todo_add = gtk4::Button::from_icon_name("list-add-symbolic");
    todo_add.add_css_class("flat");
    compat::initial_tooltip(&todo_add, &tr(lang, "todos.add_help"));
    a11y(&todo_add, "pitex.sidebar.todos.add", "todos.add_help");
    {
        let state = state.clone();
        todo_add.connect_clicked(move |_| with_state_mut(&state, |s| s.add_todo_action()));
    }
    ui.todo_add_button.replace(Some(todo_add.clone()));
    todos_header.append(&todo_add);
    todos_page.append(&todos_header);
    let todos_scroll = gtk4::ScrolledWindow::new();
    todos_scroll.set_vexpand(true);
    let todo_list = gtk4::ListBox::new();
    todo_list.set_selection_mode(gtk4::SelectionMode::None);
    todo_list.add_css_class("navigation-sidebar");
    a11y(&todo_list, "pitex.sidebar.todos", "sidebar.todos");
    {
        let state = state.clone();
        todo_list.connect_row_activated(move |_, row| {
            let name = row
                .child()
                .map(|c| c.widget_name().to_string())
                .unwrap_or_default();
            let idx = name
                .rsplit('-')
                .next()
                .and_then(|n| n.parse::<usize>().ok())
                .unwrap_or(0);
            with_state_mut(&state, move |s| {
                if let Some(item) = s.model.todo_items.get(idx).cloned() {
                    s.open_todo(&item);
                }
            });
        });
    }
    todos_scroll.set_child(Some(&todo_list));
    todos_page.append(&todos_scroll);
    ui.todo_list.replace(Some(todo_list));

    stack.set_visible_child_name("outline");
    ui.sidebar_stack.replace(Some(stack.clone()));
    structure.append(&stack);

    // Workspace, Project and TODOs switch independently of document structure.
    let workspace_page = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
    let header = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
    header.set_margin_start(10);
    header.set_margin_end(6);
    header.set_margin_top(8);
    let title = gtk4::Label::new(Some(&tr(lang, "sidebar.workspace")));
    title.set_xalign(0.0);
    title.set_hexpand(true);
    title.add_css_class("caption");
    title.add_css_class("dim-label");
    header.append(&title);
    crate::workspace_tree::append_workspace_header_buttons(&header, state, ui);
    let rescan = gtk4::Button::from_icon_name("view-refresh-symbolic");
    rescan.add_css_class("flat");
    compat::initial_tooltip(&rescan, &tr(lang, "sidebar.rescan_help"));
    {
        let state = state.clone();
        rescan.connect_clicked(move |_| {
            with_state_mut(&state, |s| {
                s.model.rescan_project();
                s.restart_embedded_preview();
                s.refresh_sidebar();
                s.install_watchers();
            });
        });
    }
    header.append(&rescan);
    let pin = gtk4::Button::from_icon_name("emblem-important-symbolic");
    pin.add_css_class("flat");
    compat::initial_tooltip(&pin, &tr(lang, "sidebar.pin_help"));
    a11y(&pin, "pitex.sidebar.pin", "sidebar.pin_help");
    {
        let state = state.clone();
        pin.connect_clicked(move |_| {
            with_state_mut(&state, |s| {
                s.model.toggle_pinned_build_target();
                s.restart_embedded_preview();
                s.arm_embedded_timer();
                s.refresh_sidebar();
                s.refresh_pdf_ui();
            });
        });
    }
    ui.pin_button.replace(Some(pin.clone()));
    header.append(&pin);
    workspace_page.append(&header);

    let project_scroll = gtk4::ScrolledWindow::new();
    project_scroll.set_vexpand(true);
    project_scroll.set_min_content_height(140);
    let project_list = gtk4::ListBox::new();
    project_list.set_selection_mode(gtk4::SelectionMode::None);
    project_list.add_css_class("navigation-sidebar");
    project_scroll.set_child(Some(&project_list));
    crate::workspace_tree::install_workspace_controllers(&project_list, &project_scroll, state);
    ui.workspace_list.replace(Some(project_list));
    workspace_page.append(&project_scroll);

    let project_page = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
    let project_title = gtk4::Label::new(Some(&tr(lang, "sidebar.project")));
    project_title.set_xalign(0.0);
    project_title.set_margin_start(10);
    project_title.set_margin_top(8);
    project_title.add_css_class("caption");
    project_title.add_css_class("dim-label");
    project_page.append(&project_title);
    let dependency_scroll = gtk4::ScrolledWindow::new();
    dependency_scroll.set_vexpand(true);
    dependency_scroll.set_min_content_height(140);
    let dependency_store = gio::ListStore::new::<glib::BoxedAnyObject>();
    let dependency_list = project_row_list(&dependency_store, state);
    dependency_list.add_css_class("navigation-sidebar");
    dependency_scroll.set_child(Some(&dependency_list));
    ui.project_list.replace(Some(dependency_store));
    project_page.append(&dependency_scroll);
    let output_sep = gtk4::Separator::new(gtk4::Orientation::Horizontal);
    output_sep.set_margin_start(10);
    output_sep.set_margin_end(10);
    output_sep.set_visible(false);
    let output_list = gtk4::ListBox::new();
    output_list.set_selection_mode(gtk4::SelectionMode::None);
    output_list.add_css_class("navigation-sidebar");
    output_list.set_visible(false);
    ui.project_output_sep.replace(Some(output_sep.clone().upcast()));
    ui.project_output_list.replace(Some(output_list.clone()));
    project_page.append(&output_sep);
    project_page.append(&output_list);

    let search_page = build_project_search_page(ui, lang);

    let project_stack = gtk4::Stack::new();
    project_stack.set_vexpand(true);
    // Icons, with the titles as tooltips: four words side by side would keep
    // the sidebar over 500 px wide.
    for (page, name, title, icon) in [
        (workspace_page.upcast_ref::<gtk4::Widget>(), "workspace", "sidebar.workspace", "folder-symbolic"),
        (project_page.upcast_ref(), "project", "sidebar.project", "view-list-symbolic"),
        (todos_page.upcast_ref(), "todos", "sidebar.todos", "object-select-symbolic"),
        (search_page.upcast_ref(), "search", "sidebar.search", "edit-find-symbolic"),
    ] {
        project_stack.add_titled(page, Some(name), &tr(lang, title)).set_icon_name(icon);
    }
    project_stack.set_visible_child_name("workspace");
    ui.project_stack.replace(Some(project_stack.clone()));
    let project_switcher = gtk4::StackSwitcher::new();
    project_switcher.set_stack(Some(&project_stack));
    project_switcher.set_margin_start(6);
    project_switcher.set_margin_end(6);
    project_switcher.set_margin_top(6);
    project_switcher.set_margin_bottom(6);
    a11y(&project_switcher, "pitex.sidebar.projectSection", "sidebar.project");
    navigator.append(&project_switcher);
    navigator.append(&project_stack);
    let split = gtk4::Paned::new(gtk4::Orientation::Vertical);
    split.set_start_child(Some(&structure));
    split.set_end_child(Some(&navigator));
    split.set_shrink_start_child(false);
    split.set_shrink_end_child(false);
    split.set_position(350);
    split.set_vexpand(true);
    root.append(&split);
    root.upcast()
}

/// The "New Document" submenu — one builder for the "+" menu's initial
/// model and every `refresh_phase` rebuild, so both keep every format.
pub fn new_document_submenu(lang: &str) -> gio::Menu {
    let menu = gio::Menu::new();
    for format in NewDocumentFormat::ALL {
        menu.append(
            Some(&tr(lang, format.label_key())),
            Some(&format!("win.{}", format.action_name())),
        );
    }
    menu.append_submenu(
        Some(&tr(lang, "command.new_from_template")),
        &template_submenu(lang, "win.newtemplate"),
    );
    menu
}

/// One item per built-in template, each firing `action` with the
/// template id as its string target.
pub fn template_submenu(lang: &str, action: &str) -> gio::Menu {
    let menu = gio::Menu::new();
    for template in &crate::templates::TEMPLATES {
        menu.append(Some(&tr(lang, template.label_key)), Some(&format!("{action}::{}", template.id)));
    }
    menu
}

fn build_editor_column(state: &Rc<RefCell<AppState>>, ui: &UiHandles) -> gtk4::Widget {
    let lang = state.borrow().language;
    let root = gtk4::Box::new(gtk4::Orientation::Vertical, 0);

    // Tab strip + add/save/build/sync cluster.
    let strip = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
    strip.set_margin_start(6);
    strip.set_margin_end(6);
    let scroll = gtk4::ScrolledWindow::new();
    scroll.set_policy(gtk4::PolicyType::Automatic, gtk4::PolicyType::Never);
    scroll.set_hexpand(true);
    let tab_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 4);
    a11y(&tab_row, "pitex.tabs", "editor.title");
    scroll.set_child(Some(&tab_row));
    ui.tab_row.replace(Some(tab_row));
    strip.append(&scroll);

    // TeXifier-style symbols palette — the same catalogue + ordering the
    // macOS `SymbolsPaletteView` renders; a glyph click inserts the LaTeX
    // command at the caret. Sits immediately left of the "+" menu like
    // the macOS tab strip.
    let symbols_btn = gtk4::MenuButton::new();
    symbols_btn.set_icon_name("accessories-character-map-symbolic");
    compat::initial_tooltip(&symbols_btn, &tr(lang, "editor.symbols"));
    a11y(&symbols_btn, "pitex.toolbar.symbols", "editor.symbols");
    symbols_btn.set_popover(Some(&build_symbols_popover(state)));
    strip.append(&symbols_btn);

    // "+" menu: the File-menu equivalent — new / open / pin / close; the
    // Open Recent section is rebuilt in `refresh_phase` from the model.
    let add_menu = gio::Menu::new();
    add_menu.append_submenu(
        Some(&tr(lang, "command.new")),
        &new_document_submenu(lang),
    );
    add_menu.append_submenu(
        Some(&tr(lang, "command.new_project_from_template")),
        &template_submenu(lang, "win.newproject"),
    );
    add_menu.append(Some(&tr(lang, "command.open")), Some("win.open"));
    let add = gtk4::MenuButton::new();
    add.set_icon_name("list-add-symbolic");
    add.set_menu_model(Some(&add_menu));
    a11y(&add, "pitex.editor.add", "command.new");
    ui.add_menu_button.replace(Some(add.clone()));
    strip.append(&add);

    // Save menu: save / save as / save all.
    let save_menu = gio::Menu::new();
    save_menu.append(Some(&tr(lang, "editor.save")), Some("win.save"));
    save_menu.append(Some(&tr(lang, "command.save_as")), Some("win.saveas"));
    save_menu.append(Some(&tr(lang, "command.save_all")), Some("win.saveall"));
    save_menu.append(
        Some(&tr(lang, "command.export_submission_bundle")),
        Some("win.exportbundle"),
    );
    let save = gtk4::MenuButton::new();
    save.set_icon_name("document-save-symbolic");
    save.set_menu_model(Some(&save_menu));
    a11y(&save, "pitex.toolbar.save", "editor.save");
    strip.append(&save);

    let build_btn = gtk4::Button::from_icon_name("media-playback-start-symbolic");
    compat::initial_tooltip(&build_btn, &tr(lang, "build.start"));
    a11y(&build_btn, "pitex.build", "build.start");
    {
        let state = state.clone();
        build_btn.connect_clicked(move |_| state.borrow_mut().toggle_build_action());
    }
    ui.header_build_button.replace(Some(build_btn.clone()));
    strip.append(&build_btn);

    // Live-compile toggle — mirrors `live_compile_enabled`; toggling
    // retires pending live work and cancels a live run immediately.
    let live_toggle = gtk4::ToggleButton::new();
    live_toggle.set_icon_name("media-record-symbolic");
    compat::initial_tooltip(&live_toggle, &tr(lang, "toolbar.live_compile"));
    a11y(&live_toggle, "pitex.toolbar.live_compile", "toolbar.live_compile");
    live_toggle.set_active(state.borrow().store.live_compile_enabled());
    {
        let state = state.clone();
        live_toggle.connect_toggled(move |b| {
            let on = b.is_active();
            with_state_mut(&state, move |s| {
                s.store.set_live_compile_enabled(on);
                s.apply_live_settings();
            });
        });
    }
    ui.live_toggle.replace(Some(live_toggle.clone()));
    strip.append(&live_toggle);

    root.append(&strip);

    // "Editor" header: caption + disk status + reload.
    let editor_header = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    editor_header.set_margin_start(10);
    editor_header.set_margin_end(10);
    let caption = gtk4::Label::new(Some(&tr(lang, "editor.title")));
    caption.set_xalign(0.0);
    caption.set_hexpand(true);
    caption.add_css_class("caption");
    caption.add_css_class("dim-label");
    editor_header.append(&caption);
    let disk = gtk4::Button::from_icon_name("emblem-synchronizing-symbolic");
    disk.add_css_class("flat");
    let tooltip_state = Rc::downgrade(state);
    compat::dynamic_tooltip(&disk, move || {
        let state = tooltip_state.upgrade()?;
        let state = state.try_borrow().ok()?;
        let conflicted = state.model.document_snapshot.as_ref()
            .map(|s| s.save_state == DocumentSaveState::Conflicted).unwrap_or(false);
        Some(tr(state.language, if conflicted { "editor.disk_changed" } else { "editor.disk_unchanged" }))
    });
    a11y(&disk, "pitex.editor.diskStatus", "editor.disk_unchanged");
    {
        let state = state.clone();
        disk.connect_clicked(move |_| state.borrow_mut().reload_active());
    }
    ui.disk_status.replace(Some(disk.clone()));
    editor_header.append(&disk);
    let reload = gtk4::Button::from_icon_name("view-refresh-symbolic");
    reload.add_css_class("flat");
    compat::initial_tooltip(&reload, &tr(lang, "editor.reload"));
    a11y(&reload, "pitex.editor.reload", "editor.reload");
    {
        let state = state.clone();
        reload.connect_clicked(move |_| state.borrow_mut().reload_active());
    }
    editor_header.append(&reload);
    root.append(&editor_header);

    // Conflict banner.
    let banner = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    banner.set_margin_start(9);
    banner.set_margin_end(9);
    banner.set_margin_top(4);
    banner.set_margin_bottom(4);
    banner.add_css_class("warning");
    banner.set_visible(false);
    a11y(&banner, "pitex.conflict", "conflict.title");
    banner.append(&gtk4::Image::from_icon_name("dialog-warning-symbolic"));
    let banner_text = gtk4::Box::new(gtk4::Orientation::Vertical, 2);
    banner_text.set_hexpand(true);
    let banner_title = gtk4::Label::new(Some(&tr(lang, "conflict.title")));
    banner_title.set_xalign(0.0);
    let banner_msg = gtk4::Label::new(None);
    banner_msg.set_xalign(0.0);
    banner_msg.add_css_class("caption");
    banner_text.append(&banner_title);
    banner_text.append(&banner_msg);
    ui.conflict_label.replace(Some(banner_msg));
    banner.append(&banner_text);
    let use_disk = gtk4::Button::with_label(&tr(lang, "conflict.use_external"));
    a11y(&use_disk, "pitex.conflict.useExternal", "conflict.use_external");
    {
        let state = state.clone();
        use_disk.connect_clicked(move |_| state.borrow_mut().resolve_conflict(true));
    }
    banner.append(&use_disk);
    let keep_mine = gtk4::Button::with_label(&tr(lang, "conflict.keep_mine"));
    a11y(&keep_mine, "pitex.conflict.keepMine", "conflict.keep_mine");
    {
        let state = state.clone();
        keep_mine.connect_clicked(move |_| state.borrow_mut().resolve_conflict(false));
    }
    banner.append(&keep_mine);
    ui.conflict_banner.replace(Some(banner.clone()));
    root.append(&banner);

    // Remote conflict banner — files changed both here and on the device,
    // resolved per file (`remoteConflicts` in the macOS workspace).
    {
        let remote_banner = gtk4::Box::new(gtk4::Orientation::Vertical, 4);
        remote_banner.set_margin_start(9);
        remote_banner.set_margin_end(9);
        remote_banner.set_margin_top(4);
        remote_banner.set_margin_bottom(4);
        remote_banner.add_css_class("warning");
        remote_banner.set_visible(false);
        a11y(&remote_banner, "pitex.remoteConflict", "remote.conflict.title");
        let head = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
        head.append(&gtk4::Image::from_icon_name("network-server-symbolic"));
        let remote_title = gtk4::Label::new(None);
        remote_title.set_xalign(0.0);
        remote_title.add_css_class("heading");
        head.append(&remote_title);
        remote_banner.append(&head);
        let remote_rows = gtk4::Box::new(gtk4::Orientation::Vertical, 2);
        remote_banner.append(&remote_rows);
        ui.remote_conflict_banner.replace(Some(remote_banner.clone()));
        ui.remote_conflict_title.replace(Some(remote_title));
        ui.remote_conflict_rows.replace(Some(remote_rows));
        root.append(&remote_banner);
    }

    // Merge conflict banner — in-editor <<<<<<< / ======= / >>>>>>> blocks.
    {
        let merge_banner = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
        merge_banner.set_margin_start(9);
        merge_banner.set_margin_end(9);
        merge_banner.set_margin_top(4);
        merge_banner.set_margin_bottom(4);
        merge_banner.add_css_class("warning");
        merge_banner.set_visible(false);
        a11y(&merge_banner, "pitex.git.mergeConflict", "git.conflict.banner");
        merge_banner.append(&gtk4::Image::from_icon_name("dialog-warning-symbolic"));
        let merge_label = gtk4::Label::new(None);
        merge_label.set_xalign(0.0);
        merge_label.set_hexpand(true);
        merge_banner.append(&merge_label);
        for (key, choice) in [
            ("git.conflict.accept_current", git_core::GitConflictChoice::Current),
            ("git.conflict.accept_incoming", git_core::GitConflictChoice::Incoming),
            ("git.conflict.accept_both", git_core::GitConflictChoice::Both),
        ] {
            let btn = gtk4::Button::with_label(&tr(lang, key));
            let state = state.clone();
            btn.connect_clicked(move |_| with_state_mut(&state, move |s| s.resolve_editor_conflict_action(choice)));
            merge_banner.append(&btn);
        }
        ui.merge_conflict_banner.replace(Some(merge_banner.clone()));
        ui.merge_conflict_label.replace(Some(merge_label));
        root.append(&merge_banner);
    }

    // Custom-shell authority warning.
    let shell_warn = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    shell_warn.set_margin_start(10);
    shell_warn.set_margin_top(4);
    shell_warn.set_margin_bottom(4);
    shell_warn.add_css_class("warning");
    shell_warn.set_visible(false);
    a11y(&shell_warn, "pitex.shellWarning", "warning.custom_shell_authority");
    shell_warn.append(&gtk4::Image::from_icon_name("dialog-warning-symbolic"));
    let warn_label = gtk4::Label::new(Some(&tr(lang, "warning.custom_shell_authority")));
    warn_label.set_xalign(0.0);
    shell_warn.append(&warn_label);
    ui.shell_warning.replace(Some(shell_warn.clone()));
    root.append(&shell_warn);

    // Search bar (GtkSourceView SearchContext behind it). NSTextView's
    // find panel ships find + replace; the second row mirrors that.
    let search_bar = gtk4::SearchBar::new();
    let search_box = gtk4::Box::new(gtk4::Orientation::Vertical, 4);
    let find_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
    let entry = gtk4::SearchEntry::new();
    entry.set_hexpand(true);
    let prev = gtk4::Button::from_icon_name("go-up-symbolic");
    let next = gtk4::Button::from_icon_name("go-down-symbolic");
    let count = gtk4::Label::new(Some("0 / 0"));
    count.add_css_class("dim-label");
    count.set_widget_name("pitex.search.count");
    ui.search_count.replace(Some(count.clone()));
    a11y(&prev, "pitex.search.previous", "editor.find_previous");
    a11y(&next, "pitex.search.next", "editor.find_next");
    compat::initial_tooltip(&prev, &tr(lang, "editor.find_previous"));
    compat::initial_tooltip(&next, &tr(lang, "editor.find_next"));
    find_row.append(&entry);
    let find_toggles = search_option_toggles(
        lang,
        ["pitex.search.caseSensitive", "pitex.search.wholeWord", "pitex.search.regex"],
    );
    for toggle in &find_toggles {
        find_row.append(toggle);
        let toggles = find_toggles.clone();
        toggle.connect_toggled(move |_| {
            if let Some(state) = STATE.with(|s| s.borrow().clone()) {
                if let Some(search) = &state.borrow().search {
                    search.set_options(toggles[0].is_active(), toggles[1].is_active(), toggles[2].is_active());
                }
            }
        });
    }
    ui.find_toggles.replace(Some(find_toggles));
    find_row.append(&count);
    find_row.append(&prev);
    find_row.append(&next);
    search_box.append(&find_row);
    let replace_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
    let replace_entry = gtk4::Entry::new();
    replace_entry.set_hexpand(true);
    replace_entry.set_placeholder_text(Some(&tr(lang, "editor.replace")));
    let replace_btn = gtk4::Button::with_label(&tr(lang, "editor.replace"));
    let replace_all_btn = gtk4::Button::with_label(&tr(lang, "editor.replace_all"));
    replace_row.append(&replace_entry);
    replace_row.append(&replace_btn);
    replace_row.append(&replace_all_btn);
    search_box.append(&replace_row);
    ui.replace_row.replace(Some(replace_row));
    search_bar.set_child(Some(&search_box));
    search_bar.connect_entry(&entry);
    {
        let state = state.clone();
        entry.connect_search_changed(move |e| {
            if let Some(state) = STATE.with(|s| s.borrow().clone()) {
                search_step(&state, &e.text(), true);
            }
        });
        entry.connect_activate(move |e| {
            if let Some(state) = STATE.with(|s| s.borrow().clone()) { search_step(&state, &e.text(), true); }
        });
        entry.connect_previous_match(move |e| {
            if let Some(state) = STATE.with(|s| s.borrow().clone()) { search_step(&state, &e.text(), false); }
        });
        entry.connect_next_match(move |e| {
            if let Some(state) = STATE.with(|s| s.borrow().clone()) { search_step(&state, &e.text(), true); }
        });
        let e2 = entry.clone();
        prev.connect_clicked(move |_| {
            if let Some(state) = STATE.with(|s| s.borrow().clone()) {
                search_step(&state, &e2.text(), false);
            }
        });
        let e3 = entry.clone();
        next.connect_clicked(move |_| {
            if let Some(state) = STATE.with(|s| s.borrow().clone()) {
                search_step(&state, &e3.text(), true);
            }
        });
        let e4 = entry.clone();
        let r1 = replace_entry.clone();
        replace_btn.connect_clicked(move |_| {
            if let Some(state) = STATE.with(|s| s.borrow().clone()) {
                search_replace(&state, &e4.text(), &r1.text());
            }
        });
        let e5 = entry.clone();
        let r2 = replace_entry.clone();
        replace_all_btn.connect_clicked(move |_| {
            if let Some(state) = STATE.with(|s| s.borrow().clone()) {
                search_replace_all(&state, &e5.text(), &r2.text());
            }
        });
        let r3 = replace_entry.clone();
        entry.connect_stop_search(move |_| {
            r3.set_text("");
        });
        let _ = state;
    }
    let query_entry = entry.clone();
    search_bar.connect_search_mode_enabled_notify(move |bar| {
        if let Some(state) = STATE.with(|s| s.borrow().clone()) {
            if let Some(search) = &state.borrow().search {
                let query = query_entry.text();
                search.set_query(if bar.is_search_mode() { &query } else { "" });
            }
        }
    });
    ui.search_bar.replace(Some(search_bar.clone()));
    ui.search_entry.replace(Some(entry));
    root.append(&search_bar);

    // Editor stack: empty placeholder vs scroller(view) + minimap.
    let editor_stack = gtk4::Stack::new();
    editor_stack.set_vexpand(true);
    a11y(&editor_stack, "pitex.editor", "editor.title");
    let no_doc = adw::StatusPage::new();
    no_doc.set_title(&tr(lang, "editor.no_document"));
    no_doc.set_icon_name(Some("x-office-document-symbolic"));
    a11y(&no_doc, "pitex.editor.empty", "editor.no_document");
    editor_stack.add_named(&no_doc, Some("empty"));

    let editor_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
    let scroller = gtk4::ScrolledWindow::new();
    scroller.set_hexpand(true);
    scroller.set_vexpand(true);
    a11y(&scroller, "pitex.editor.scroll", "editor.title");
    ui.editor_scroller.replace(Some(scroller.clone()));
    // The fold chip layer overlays the scroller from outside — putting it
    // inside would break the view's scroll adjustments (minimap, jump-to).
    let editor_overlay = gtk4::Overlay::new();
    editor_overlay.set_child(Some(&scroller));
    ui.editor_overlay.replace(Some(editor_overlay.clone()));
    // The ghost-completion label: translucent, non-interactive and
    // hidden until a suggestion lands — the coordinator moves it to the
    // caret's window position via margins. Decorative chrome like the
    // fold chip layer, so it carries no a11y identifier.
    let ghost = gtk4::Label::new(None);
    ghost.set_opacity(crate::ghost_completion::GHOST_OPACITY);
    ghost.set_halign(gtk4::Align::Start);
    ghost.set_valign(gtk4::Align::Start);
    ghost.set_can_target(false);
    ghost.set_visible(false);
    editor_overlay.add_overlay(&ghost);
    ui.ghost_label.replace(Some(ghost));
    editor_row.append(&editor_overlay);
    let minimap = sourceview5::Map::new();
    minimap.set_visible(state.borrow().store.minimap());
    a11y(&minimap, "pitex.minimap", "editor.title");
    ui.minimap.replace(Some(minimap.clone()));
    editor_row.append(&minimap);
    ui.editor_row.replace(Some(editor_row.clone()));

    // Passive side-by-side split pane (`Ctrl+\`): clicking into it swaps focus
    // so the clicked file becomes the active editable document.
    let split_box = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
    split_box.set_hexpand(true);
    split_box.set_vexpand(true);
    split_box.set_visible(false);
    let split_bar = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
    split_bar.set_margin_start(8);
    split_bar.set_margin_end(4);
    split_bar.set_margin_top(2);
    split_bar.set_margin_bottom(2);
    let split_header = gtk4::Label::new(None);
    split_header.set_xalign(0.0);
    split_header.set_hexpand(true);
    split_header.add_css_class("dim-label");
    split_header.add_css_class("caption");
    let split_close = gtk4::Button::from_icon_name("window-close-symbolic");
    split_close.add_css_class("flat");
    {
        let state = state.clone();
        split_close.connect_clicked(move |_| with_state_mut(&state, |s| s.toggle_split_editor()));
    }
    split_bar.append(&split_header);
    split_bar.append(&split_close);
    split_box.append(&split_bar);
    let split_buffer = sourceview5::Buffer::new(None);
    let split_view = sourceview5::View::with_buffer(&split_buffer);
    split_view.set_editable(false);
    split_view.set_monospace(true);
    split_view.set_show_line_numbers(true);
    split_view.add_css_class("pitex-editor");
    let split_click = gtk4::GestureClick::new();
    split_click.set_button(1);
    {
        let state = state.clone();
        let split_view_for_click = split_view.clone();
        split_click.connect_pressed(move |_, _, x, y| {
            let (bx, by) = split_view_for_click.window_to_buffer_coords(
                gtk4::TextWindowType::Widget,
                x as i32,
                y as i32,
            );
            let char_offset = split_view_for_click
                .iter_at_location(bx, by)
                .or_else(|| {
                    let (mut iter, _) = split_view_for_click.line_at_y(by);
                    if !iter.ends_line() {
                        iter.forward_to_line_end();
                    }
                    Some(iter)
                })
                .map(|iter| iter.offset().max(0) as usize);
            with_state_mut(&state, move |s| s.focus_passive_pane_at(char_offset));
        });
    }
    split_view.add_controller(split_click);
    let split_scroller = gtk4::ScrolledWindow::new();
    split_scroller.set_hexpand(true);
    split_scroller.set_vexpand(true);
    split_scroller.set_child(Some(&split_view));
    split_box.append(&split_scroller);
    ui.split_box.replace(Some(split_box));
    ui.split_header.replace(Some(split_header));
    ui.split_view.replace(Some(split_view));

    let split_paned = gtk4::Paned::new(gtk4::Orientation::Horizontal);
    split_paned.set_hexpand(true);
    split_paned.set_vexpand(true);
    split_paned.set_resize_start_child(true);
    split_paned.set_resize_end_child(true);
    split_paned.set_shrink_start_child(false);
    split_paned.set_shrink_end_child(false);
    split_paned.set_start_child(Some(&editor_row));
    ui.split_paned.replace(Some(split_paned.clone()));
    editor_stack.add_named(&split_paned, Some("editor"));
    // `CommitDiffView` — a `gitDiff` session covers the editor area.
    editor_stack.add_named(&crate::git_diff::build(&state, &ui, lang), Some("diff"));
    editor_stack.set_visible_child_name("empty");
    ui.editor_stack.replace(Some(editor_stack.clone()));
    root.append(&editor_stack);

    // Footer: panel toggles + path + word count.
    let footer = gtk4::Box::new(gtk4::Orientation::Horizontal, 10);
    footer.set_margin_start(10);
    footer.set_margin_end(10);
    footer.set_margin_top(2);
    footer.set_margin_bottom(2);
    a11y(&footer, "pitex.editor.status", "editor.title");
    let sidebar_btn = gtk4::Button::from_icon_name("sidebar-show-symbolic");
    sidebar_btn.add_css_class("flat");
    {
        let state = state.clone();
        sidebar_btn.connect_clicked(move |_| {
            with_state_mut(&state, |s| {
                s.model.sidebar_visible = !s.model.sidebar_visible;
                s.refresh_console_visibility();
            });
        });
    }
    footer.append(&sidebar_btn);
    let bottom_btn = gtk4::Button::from_icon_name("pan-down-symbolic");
    bottom_btn.add_css_class("flat");
    {
        let state = state.clone();
        bottom_btn.connect_clicked(move |_| {
            with_state_mut(&state, |s| {
                s.model.bottom_panel_visible = !s.model.bottom_panel_visible;
                s.refresh_console_visibility();
            });
        });
    }
    footer.append(&bottom_btn);
    let flip_btn = gtk4::Button::from_icon_name("object-flip-horizontal-symbolic");
    flip_btn.add_css_class("flat");
    compat::initial_tooltip(&flip_btn, &tr(lang, "editor.flip_panels"));
    {
        let state = state.clone();
        flip_btn.connect_clicked(move |_| {
            UI.with(|ui| {
                if let Some(paned) = ui.inner_paned.borrow().as_ref() {
                    let start = paned.start_child();
                    let end = paned.end_child();
                    paned.set_start_child(gtk4::Widget::NONE);
                    paned.set_end_child(gtk4::Widget::NONE);
                    paned.set_start_child(end.as_ref());
                    paned.set_end_child(start.as_ref());
                }
            });
            let _ = &state;
        });
    }
    footer.append(&flip_btn);
    let inspector_btn = gtk4::Button::from_icon_name("sidebar-show-right-symbolic");
    inspector_btn.add_css_class("flat");
    {
        let state = state.clone();
        inspector_btn.connect_clicked(move |_| {
            with_state_mut(&state, |s| s.toggle_inspector_action());
        });
    }
    footer.append(&inspector_btn);
    let path_label = gtk4::Label::new(None);
    path_label.set_xalign(0.0);
    path_label.set_hexpand(true);
    path_label.set_ellipsize(gtk4::pango::EllipsizeMode::Start);
    path_label.add_css_class("caption");
    path_label.add_css_class("dim-label");
    ui.footer_path.replace(Some(path_label.clone()));
    footer.append(&path_label);
    let notice = gtk4::Label::new(Some(&format!(
        "⚠ {}",
        tr(state.borrow().language, "editor.inline_completion_off")
    )));
    notice.add_css_class("caption");
    notice.add_css_class("warning");
    notice.set_visible(false);
    a11y(&notice, "pitex.editor.inlineCompletionNotice", "editor.inline_completion_off");
    ui.footer_completion_notice.replace(Some(notice.clone()));
    footer.append(&notice);
    let blame_btn = gtk4::Button::from_icon_name("avatar-default-symbolic");
    blame_btn.add_css_class("flat");
    compat::initial_tooltip(&blame_btn, &tr(lang, "git.blame"));
    a11y(&blame_btn, "pitex.editor.blame", "git.blame");
    {
        let state = state.clone();
        blame_btn.connect_clicked(move |_| with_state_mut(&state, |s| s.blame_current_line()));
    }
    ui.footer_blame_btn.replace(Some(blame_btn.clone()));
    footer.append(&blame_btn);
    let blame_text = gtk4::Button::new();
    blame_text.add_css_class("flat");
    blame_text.add_css_class("caption");
    blame_text.set_visible(false);
    a11y(&blame_text, "pitex.editor.blameText", "git.blame");
    {
        let state = state.clone();
        blame_text.connect_clicked(move |_| {
            with_state_mut(&state, |s| {
                s.model.git_blame_request.set(s.model.git_blame_request.get().wrapping_add(1));
                s.model.active_line_blame = None;
                s.refresh_blame_footer();
            });
        });
    }
    ui.footer_blame_text.replace(Some(blame_text.clone()));
    footer.append(&blame_text);
    let words = gtk4::Label::new(None);
    words.add_css_class("caption");
    words.add_css_class("dim-label");
    ui.footer_words.replace(Some(words.clone()));
    footer.append(&words);
    ui.footer.replace(Some(footer.clone()));
    root.append(&footer);

    // Window actions for menus: `newdoc` keeps its Ctrl+N binding and
    // stays the LaTeX case; the submenu adds one plain action per format
    // so unparameterized shortcut activation still lands on .tex.
    let format_actions: Vec<gio::SimpleAction> = NewDocumentFormat::ALL
        .iter()
        .map(|format| {
            let action = gio::SimpleAction::new(format.action_name(), None);
            let st = state.clone();
            let format = *format;
            action.connect_activate(move |_, _| {
                st.borrow_mut().create_document_action(format)
            });
            action
        })
        .collect();
    let st = state.clone();
    let new_template = gio::SimpleAction::new("newtemplate", Some(glib::VariantTy::STRING));
    new_template.connect_activate(move |_, id| {
        if let Some(id) = id.and_then(|v| v.get::<String>()) {
            st.borrow_mut().create_template_document_action(&id);
        }
    });
    let st = state.clone();
    let new_project = gio::SimpleAction::new("newproject", Some(glib::VariantTy::STRING));
    new_project.connect_activate(move |_, id| {
        if let Some(id) = id.and_then(|v| v.get::<String>()) {
            st.borrow().new_project_from_template_action(&id);
        }
    });
    let state3 = state.clone();
    let open_action = gio::SimpleAction::new("open", None);
    open_action.connect_activate(move |_, _| state3.borrow().present_open(None));
    let state4 = state.clone();
    let saveas = gio::SimpleAction::new("saveas", None);
    saveas.connect_activate(move |_, _| state4.borrow().save_as_action());
    let state5 = state.clone();
    let saveall = gio::SimpleAction::new("saveall", None);
    saveall.connect_activate(move |_, _| state5.borrow_mut().save_all_action());
    UI.with(|ui| {
        if let Some(w) = ui.window.borrow().as_ref() {
            for action in &format_actions {
                w.add_action(action);
            }
            w.add_action(&new_template);
            w.add_action(&new_project);
            w.add_action(&open_action);
            w.add_action(&saveas);
            w.add_action(&saveall);
        }
        ui.save_as_action.replace(Some(saveas.clone()));
        ui.save_all_action.replace(Some(saveall.clone()));
    });

    root.upcast()
}

fn search_step(state: &Rc<RefCell<AppState>>, query: &str, forward: bool) {
    if let Some(search) = &state.borrow().search { search.step(query, forward); }
}

fn search_replace(state: &Rc<RefCell<AppState>>, query: &str, replacement: &str) {
    let state = state.borrow();
    if state.editable_editor().is_none() {
        return;
    }
    if let Some(search) = &state.search { search.replace(query, replacement); }
}

fn search_replace_all(state: &Rc<RefCell<AppState>>, query: &str, replacement: &str) {
    let state = state.borrow();
    if query.is_empty() || state.editable_editor().is_none() {
        return;
    }
    if let Some(search) = &state.search { search.replace_all(query, replacement); }
}

/// Replaces the text of `buffer` as one undo step. Only the span that differs
/// is touched, so the caret, folds and scroll position around it stay.
pub(crate) fn replace_changed_text(buffer: &sourceview5::Buffer, updated: &str) {
    let current = buffer.text(&buffer.start_iter(), &buffer.end_iter(), true);
    let change = app_ports::DocumentMutation::between(&current, updated, 0);
    let range = change.range.location..change.range.location + change.range.length;
    crate::search::apply_utf16_edits(buffer, &[(range, change.replacement)]);
}

/// Formats a user-selected font family for GTK4 CSS `font-family:` so family
/// names containing spaces or digits (e.g. "Courier 10 Pitch") are quoted (R6-78).
fn css_font_family(family: &str) -> String {
    let trimmed = family.trim();
    if trimmed.is_empty() {
        return "monospace".to_string();
    }
    trimmed
        .split(',')
        .filter_map(|part| {
            let p = part.trim().trim_matches('"').trim_matches('\'').trim();
            if p.is_empty() {
                return None;
            }
            if matches!(
                p.to_ascii_lowercase().as_str(),
                "serif" | "sans-serif" | "monospace" | "cursive" | "fantasy" | "system-ui"
            ) {
                Some(p.to_string())
            } else {
                let escaped = p.replace('\\', "\\\\").replace('"', "\\\"");
                Some(format!("\"{escaped}\""))
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Converts an effective `ExactEquationProfile` (already incorporating the
/// document's `% !TeX program` override) into a canonical command string for
/// `EquationPreviewHost::sync` (R6B-59).
#[cfg(feature = "equation-preview")]
fn effective_exact_equation_command(
    profile: Option<build_core::equation_exact::ExactEquationProfile>,
) -> String {
    let Some(profile) = profile else {
        return String::new();
    };
    let exe = match profile.engine {
        build_core::equation_exact::ExactEquationEngine::PdfLaTeX => "pdflatex",
        build_core::equation_exact::ExactEquationEngine::XeLaTeX => "xelatex",
        build_core::equation_exact::ExactEquationEngine::LuaLaTeX => "lualatex",
    };
    match profile.shell_escape {
        build_core::equation_exact::ExactEquationShellEscape::Enabled => {
            format!("{exe} -shell-escape")
        }
        build_core::equation_exact::ExactEquationShellEscape::Restricted => {
            format!("{exe} -shell-restricted")
        }
        build_core::equation_exact::ExactEquationShellEscape::Disabled => {
            format!("{exe} -no-shell-escape")
        }
        build_core::equation_exact::ExactEquationShellEscape::ProjectDefault => exe.to_string(),
    }
}

/// Builds the Git branch dropdown items and selected index. When HEAD is
/// detached (`current` is non-empty and not in `branches`), prepends `current`
/// and selects index 0 so the selector shows detached state and selecting any
/// real branch still triggers a change notification (R6B-09).
fn branch_dropdown_items<'a>(branches: &'a [String], current: &'a str) -> (Vec<&'a str>, Option<usize>) {
    if let Some(idx) = branches.iter().position(|b| b == current) {
        return (branches.iter().map(String::as_str).collect(), Some(idx));
    }
    if current.is_empty() {
        return (branches.iter().map(String::as_str).collect(), None);
    }
    let mut items = Vec::with_capacity(branches.len() + 1);
    items.push(current);
    items.extend(branches.iter().map(String::as_str));
    (items, Some(0))
}

/// Case / whole-word / regex toggles shared by the find bar and the
/// project Search page.
fn search_option_toggles(lang: &str, ids: [&str; 3]) -> [gtk4::ToggleButton; 3] {
    let specs = [("Aa", "search.case_sensitive"), ("ab", "search.whole_word"), (".*", "search.regex")];
    std::array::from_fn(|i| {
        let (label, key) = specs[i];
        let button = gtk4::ToggleButton::with_label(label);
        button.add_css_class("flat");
        compat::initial_tooltip(&button, &tr(lang, key));
        a11y(&button, ids[i], key);
        button
    })
}

#[derive(Clone)]
struct ProjectSearchWidgets {
    query: gtk4::SearchEntry,
    replace: gtk4::Entry,
    include: gtk4::SearchEntry,
    exclude: gtk4::SearchEntry,
    toggles: [gtk4::ToggleButton; 3],
    status: gtk4::Label,
    confirm: gtk4::Box,
    results: gtk4::ListBox,
}

#[derive(Default)]
struct ProjectSearchState {
    /// Bumped per search so a slower, older scan never overwrites a newer one.
    generation: u64,
    /// Options and hits of the last finished search.
    options: Option<SearchOptions>,
    results: Vec<ProjectSearchFile>,
    invalid: bool,
    /// Show the Replace all preview when the running search finishes.
    preview_requested: bool,
    /// The replacement previewed per hit, waiting for confirmation.
    preview: Option<String>,
    /// Files the preview shows as skipped for unsaved changes: Replace all
    /// leaves them alone even if they are saved before it is confirmed.
    skipped: std::collections::HashSet<PathBuf>,
    /// The last Replace all summary, kept until the query changes.
    note: Option<String>,
    /// One stop flag per Replace all or Rename Label still writing closed
    /// files on its worker; closing the project sets every one.
    replacing: Vec<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    /// Join handles for active disk-rewrite workers so closing an SSH project
    /// waits for any in-flight write and records it for upload (R6B-40).
    replacing_handles: Vec<std::thread::JoinHandle<Vec<PathBuf>>>,
}

fn build_project_search_page(ui: &UiHandles, lang: &str) -> gtk4::Box {
    let page = gtk4::Box::new(gtk4::Orientation::Vertical, 6);
    page.set_margin_start(8);
    page.set_margin_end(8);
    page.set_margin_top(8);
    let query = gtk4::SearchEntry::new();
    query.set_placeholder_text(Some(&tr(lang, "search.project.placeholder")));
    a11y(&query, "pitex.sidebar.search.query", "search.project.placeholder");
    let replace = gtk4::Entry::new();
    replace.set_placeholder_text(Some(&tr(lang, "editor.replace")));
    a11y(&replace, "pitex.sidebar.search.replace", "editor.replace");
    let files = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
    let file_field = |key: &str, id: &str| {
        // A SearchEntry debounces typing like the query field.
        let entry = gtk4::SearchEntry::new();
        entry.set_placeholder_text(Some(&tr(lang, key)));
        entry.set_tooltip_text(Some(&tr(lang, "search.project.files_hint")));
        entry.set_hexpand(true);
        a11y(&entry, id, key);
        entry.connect_search_changed(|_| with_app_state_mut(move |st| st.new_project_search()));
        entry.connect_changed(|_| with_app_state_mut(move |st| st.cancel_replace_preview()));
        files.append(&entry);
        entry
    };
    let include = file_field("search.project.include", "pitex.sidebar.search.include");
    let exclude = file_field("search.project.exclude", "pitex.sidebar.search.exclude");
    let options = gtk4::Box::new(gtk4::Orientation::Horizontal, 2);
    let toggles = search_option_toggles(
        lang,
        ["pitex.sidebar.search.caseSensitive", "pitex.sidebar.search.wholeWord", "pitex.sidebar.search.regex"],
    );
    for toggle in &toggles {
        options.append(toggle);
        toggle.connect_toggled(|_| with_app_state_mut(move |st| st.new_project_search()));
    }
    let spacer = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
    spacer.set_hexpand(true);
    options.append(&spacer);
    let replace_all = gtk4::Button::with_label(&tr(lang, "search.project.replace_all"));
    a11y(&replace_all, "pitex.sidebar.search.replaceAll", "search.project.replace_all");
    replace_all.connect_clicked(|_| with_app_state_mut(move |st| st.request_replace_preview()));
    options.append(&replace_all);
    let status = gtk4::Label::new(None);
    status.set_xalign(0.0);
    status.set_wrap(true);
    status.add_css_class("dim-label");
    status.add_css_class("caption");
    status.set_visible(false);
    let confirm = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
    confirm.set_halign(gtk4::Align::End);
    confirm.set_visible(false);
    let cancel = gtk4::Button::with_label(&tr(lang, "search.project.cancel"));
    cancel.connect_clicked(|_| with_app_state_mut(move |st| st.cancel_replace_preview()));
    let apply = gtk4::Button::with_label(&tr(lang, "editor.replace"));
    apply.add_css_class("suggested-action");
    a11y(&apply, "pitex.sidebar.search.confirm", "editor.replace");
    apply.connect_clicked(|_| with_app_state_mut(move |st| st.confirm_project_replace()));
    confirm.append(&cancel);
    confirm.append(&apply);
    let scroll = gtk4::ScrolledWindow::new();
    scroll.set_vexpand(true);
    let results = gtk4::ListBox::new();
    results.set_selection_mode(gtk4::SelectionMode::None);
    results.add_css_class("navigation-sidebar");
    a11y(&results, "pitex.sidebar.search", "sidebar.search");
    results.connect_row_activated(|_, row| {
        let name = row.child().map(|c| c.widget_name().to_string()).unwrap_or_default();
        let mut parts = name.strip_prefix("search-").unwrap_or("").split('-').map(|n| n.parse::<usize>().ok());
        if let (Some(Some(file)), Some(Some(hit))) = (parts.next(), parts.next()) {
            with_app_state_mut(move |st| st.open_search_match(file, hit));
        }
    });
    scroll.set_child(Some(&results));
    query.connect_search_changed(|_| with_app_state_mut(move |st| st.new_project_search()));
    // The preview applies only to the fields it showed: an edit withdraws
    // it at once, ahead of the debounced scan.
    query.connect_changed(|_| with_app_state_mut(move |st| st.cancel_replace_preview()));
    replace.connect_changed(|_| with_app_state_mut(move |st| st.cancel_replace_preview()));
    for widget in [query.upcast_ref::<gtk4::Widget>(), replace.upcast_ref(), files.upcast_ref(), options.upcast_ref(), status.upcast_ref(), confirm.upcast_ref(), scroll.upcast_ref()] {
        page.append(widget);
    }
    ui.project_search.replace(Some(ProjectSearchWidgets { query, replace, include, exclude, toggles, status, confirm, results }));
    page
}

impl AppState {
    fn project_search_widgets() -> Option<ProjectSearchWidgets> {
        UI.with(|ui| ui.project_search.borrow().clone())
    }

    /// Ctrl+Shift+F — the sidebar's Search page with its query focused.
    pub fn show_project_search(&mut self) {
        if !self.model.sidebar_visible {
            self.model.sidebar_visible = true;
            self.refresh_console_visibility();
        }
        UI.with(|ui| {
            if let Some(stack) = ui.project_stack.borrow().as_ref() {
                stack.set_visible_child_name("search");
            }
        });
        if let Some(widgets) = Self::project_search_widgets() {
            widgets.query.grab_focus();
        }
    }

    fn new_project_search(&mut self) {
        self.project_search.note = None;
        self.run_project_search();
    }

    /// What the Search page's fields ask for now.
    fn project_search_options(widgets: &ProjectSearchWidgets) -> SearchOptions {
        SearchOptions {
            query: widgets.query.text().to_string(),
            case_sensitive: widgets.toggles[0].is_active(),
            whole_word: widgets.toggles[1].is_active(),
            regex: widgets.toggles[2].is_active(),
            include: widgets.include.text().to_string(),
            exclude: widgets.exclude.text().to_string(),
        }
    }

    /// Scans the project off the main thread; open documents contribute
    /// their live text.
    fn run_project_search(&mut self) {
        let Some(widgets) = Self::project_search_widgets() else { return };
        let options = Self::project_search_options(&widgets);
        let search = &mut self.project_search;
        search.generation += 1;
        search.preview = None;
        let generation = search.generation;
        if options.query.is_empty() {
            search.preview_requested = false;
            search.options = None;
            search.results.clear();
            search.invalid = false;
            self.render_project_search();
            return;
        }
        let replacement = search.preview_requested.then(|| widgets.replace.text().to_string());
        widgets.confirm.set_visible(false);
        widgets.status.set_text(&tr(self.language, "search.project.searching"));
        widgets.status.set_visible(true);
        let inputs = self.model.project_search_inputs(&options);
        std::thread::spawn(move || {
            let result = WorkspaceModel::search_project_files(inputs, &options, replacement.as_deref());
            glib::idle_add_once(move || {
                STATE.with(|slot| {
                    if let Some(state) = slot.borrow().as_ref() {
                        state.borrow_mut().finish_project_search(generation, options, replacement, result);
                    }
                });
            });
        });
    }

    fn finish_project_search(
        &mut self,
        generation: u64,
        options: SearchOptions,
        replacement: Option<String>,
        result: Result<Vec<ProjectSearchFile>, project_core::search::InvalidPattern>,
    ) {
        let search = &mut self.project_search;
        if generation != search.generation {
            return;
        }
        search.invalid = result.is_err();
        search.results = result.unwrap_or_default();
        search.options = Some(options);
        search.preview_requested = false;
        search.preview = replacement.filter(|_| !search.results.is_empty());
        search.skipped = match search.preview {
            Some(_) => {
                let model = &self.model;
                search.results.iter().map(|found| &found.url).filter(|url| model.unsaved_in_background(url)).cloned().collect()
            }
            None => Default::default(),
        };
        self.render_project_search();
    }

    /// Results grouped by file. In preview each hit shows its line before
    /// (struck through) and after the replacement.
    fn render_project_search(&self) {
        let Some(widgets) = Self::project_search_widgets() else { return };
        let lang = self.language;
        let search = &self.project_search;
        clear_list(&widgets.results);
        let root = self.model.project_url.clone();
        let (mut matches, mut skipped, mut skipped_matches, mut shown) = (0usize, 0usize, 0usize, 0usize);
        for (file, ProjectSearchFile { url, matches: hits, total, replacements, .. }) in search.results.iter().enumerate() {
            matches += total;
            let unsaved = search.preview.is_some() && search.skipped.contains(url);
            skipped += usize::from(unsaved);
            if unsaved {
                skipped_matches += total;
            }
            if shown == PROJECT_SEARCH_ROW_CAP {
                continue;
            }
            let relative = root
                .as_ref()
                .and_then(|r| url.strip_prefix(r).ok())
                .unwrap_or(url)
                .to_string_lossy()
                .replace('\\', "/");
            let mut title = format!("{relative} ({total})");
            if unsaved {
                title = format!("{title} — {}", tr(lang, "search.project.unsaved"));
            }
            let header = gtk4::Label::new(Some(&title));
            header.set_xalign(0.0);
            header.set_ellipsize(gtk4::pango::EllipsizeMode::Middle);
            header.add_css_class("heading");
            header.set_margin_top(6);
            let header_row = gtk4::ListBoxRow::new();
            header_row.set_child(Some(&header));
            header_row.set_activatable(false);
            widgets.results.append(&header_row);
            for (index, hit) in hits.iter().enumerate().take(PROJECT_SEARCH_ROW_CAP - shown) {
                shown += 1;
                let body = gtk4::Box::new(gtk4::Orientation::Vertical, 1);
                body.set_widget_name(&format!("search-{file}-{index}"));
                body.set_margin_start(12);
                let preview = replacements.get(index).filter(|_| search.preview.is_some() && !unsaved);
                let text = preview.map_or_else(|| hit.excerpt(), |p| p.before.clone());
                let line = gtk4::Label::new(Some(&format!("{}: {text}", hit.line)));
                line.set_xalign(0.0);
                line.set_ellipsize(gtk4::pango::EllipsizeMode::End);
                body.append(&line);
                if let Some(preview) = preview {
                    let attrs = gtk4::pango::AttrList::new();
                    attrs.insert(gtk4::pango::AttrInt::new_strikethrough(true));
                    line.set_attributes(Some(&attrs));
                    line.add_css_class("dim-label");
                    let after = gtk4::Label::new(Some(&format!("{}: {}", hit.line, preview.after)));
                    after.set_xalign(0.0);
                    after.set_ellipsize(gtk4::pango::EllipsizeMode::End);
                    body.append(&after);
                }
                widgets.results.append(&body);
            }
        }
        let files = search.results.len();
        let mut status: Vec<String> = search.note.iter().cloned().collect();
        if search.invalid {
            status.push(tr(lang, "search.project.invalid"));
        } else if search.options.is_some() {
            // A preview counts only what Replace All will write.
            let counts = match search.preview {
                Some(_) => [(matches - skipped_matches).to_string(), (files - skipped).to_string()],
                None => [matches.to_string(), files.to_string()],
            };
            let counts = [counts[0].as_str(), counts[1].as_str()];
            status.push(match (files, search.preview.is_some()) {
                (0, _) => tr(lang, "search.project.none"),
                (_, true) => trn(lang, "search.project.preview", &counts),
                (_, false) => trn(lang, "search.project.results", &counts),
            });
            if skipped > 0 {
                status.push(trn(lang, "search.project.skipped", &[&skipped.to_string()]));
            }
            if matches > shown {
                status.push(trn(lang, "search.project.truncated", &[&shown.to_string()]));
            }
        }
        widgets.status.set_text(&status.join("\n"));
        widgets.status.set_visible(!status.is_empty());
        widgets.confirm.set_visible(search.preview.is_some());
    }

    fn open_search_match(&mut self, file: usize, index: usize) {
        let Some((url, hit)) = self
            .project_search
            .results
            .get(file)
            .and_then(|found| Some((found.url.clone(), found.matches.get(index)?.clone())))
        else {
            return;
        };
        if let Some(tx) = self.tx.clone() {
            // `jump_to` counts characters; the match column is UTF-16.
            let column = gtk_editor_adapter::utf16_offset_to_char_offset(&hit.preview, hit.column);
            self.swap_split_if_passive(&url);
            self.model.activate_document_at_line(url, hit.line, column, tx);
        }
        self.drain_side_effects();
    }

    /// Signals every running disk-rewrite worker to stop, joins it, and
    /// records any files it committed before stopping so an SSH close upload
    /// never misses the last disk rewrite (R6B-40).
    fn stop_and_join_disk_rewrites(&mut self) {
        for replacing in self.project_search.replacing.drain(..) {
            replacing.store(true, std::sync::atomic::Ordering::Release);
        }
        let mut written = Vec::new();
        for handle in self.project_search.replacing_handles.drain(..) {
            if let Ok(files) = handle.join() {
                written.extend(files);
            }
        }
        if !written.is_empty() {
            self.model.record_disk_writes(&written);
        }
    }

    /// Results, a pending preview and a scan still running all belong to
    /// the project being closed or replaced.
    fn reset_project_search(&mut self) {
        for replacing in self.project_search.replacing.drain(..) {
            replacing.store(true, std::sync::atomic::Ordering::Release);
        }
        self.project_search.replacing_handles.clear();
        let generation = self.project_search.generation + 1;
        self.project_search = ProjectSearchState { generation, ..Default::default() };
        self.render_project_search();
    }

    fn request_replace_preview(&mut self) {
        self.project_search.preview_requested = true;
        self.new_project_search();
    }

    fn cancel_replace_preview(&mut self) {
        if self.project_search.preview_requested {
            // The running scan previews the replacement it started with.
            self.run_project_search();
        } else if self.project_search.preview.take().is_some() {
            self.render_project_search();
        }
    }

    /// Applies the confirmed preview: the active document through the
    /// editor (one undo step), other files through the safe disk path on a
    /// worker (`spawn_disk_rewrites`), so their reads and syncs never hold
    /// up the main loop, on an SSH project as on a local one.
    fn confirm_project_replace(&mut self) {
        let Some(widgets) = Self::project_search_widgets() else { return };
        let (Some(replacement), Some(options)) =
            (self.project_search.preview.take(), self.project_search.options.clone())
        else {
            return;
        };
        // Fields edited since the preview, even unheard, withdraw it.
        if Self::project_search_options(&widgets) != options || widgets.replace.text().as_str() != replacement {
            self.run_project_search();
            return;
        }
        let search = &self.project_search;
        let files: Vec<_> = search
            .results
            .iter()
            .filter(|found| !search.skipped.contains(&found.url))
            .map(|found| (found.url.clone(), found.text_hash))
            .collect();
        let active = self
            .model
            .active_document_url
            .clone()
            .map(crate::model::standardize);
        let (in_editor, closed): (Vec<_>, Vec<_>) =
            files.into_iter().partition(|(url, _)| active.as_ref() == Some(url));
        let editor_text = self.editor.as_ref().map(|editor| {
            let buffer = editor.buffer();
            buffer.text(&buffer.start_iter(), &buffer.end_iter(), true).to_string()
        });
        let replaced = self
            .model
            .replace_in_project(&in_editor, &options, &replacement, editor_text);
        let mut done = match replaced {
            Ok(done) => done,
            Err(error) => {
                if error == ReplaceError::ReadOnly {
                    self.toast(READ_ONLY_PROJECT);
                    self.project_search.note = Some(READ_ONLY_PROJECT.into());
                }
                self.model.refresh_structure();
                self.refresh_sidebar();
                self.run_project_search();
                return;
            }
        };
        if let Some(editor) = self.editor.clone().filter(|_| !done.active_edits.is_empty()) {
            let edits = std::mem::take(&mut done.active_edits);
            crate::search::apply_utf16_edits(editor.buffer(), &edits);
            self.refresh_after_document_change();
        }
        let Ok(compiled) = project_core::search::CompiledSearch::compile(&options) else {
            return self.report_project_replace(done);
        };
        let previews: HashMap<PathBuf, DiskContentHash> = closed.into_iter().collect();
        let files = previews.keys().cloned().collect();
        self.spawn_disk_rewrites(
            files,
            move |url, disk| {
                if previews.get(url) != Some(&DiskContentHash::hashing(disk)) {
                    return Rewrite::Changed;
                }
                match compiled.replace_all(disk, &replacement) {
                    (_, 0) => Rewrite::Unchanged,
                    (text, count) => Rewrite::Write(text, count),
                }
            },
            done,
            Self::report_project_replace,
        );
    }

    /// Rewrites `files`, project files that are not the active document, on
    /// a worker: `rewrite` makes each one's new text from its disk text,
    /// through `WorkspaceModel::rewrite_closed_file`, which skips one with
    /// unsaved edits at that moment, a file opened after the confirmation
    /// included. Back on the main thread the open sessions of written files
    /// adopt their new text, an SSH project uploads them, and `report` gets
    /// the totals added to `done`. Closing the project stops the worker and
    /// drops its report: the next project reads its own files.
    fn spawn_disk_rewrites(
        &mut self,
        files: Vec<PathBuf>,
        rewrite: impl Fn(&Path, &str) -> Rewrite + Send + 'static,
        mut done: ProjectReplace,
        report: fn(&mut AppState, ProjectReplace),
    ) {
        let origin = self.callback_origin();
        // A preview can outlive its project: write only the open project's files.
        let listed: std::collections::HashSet<&PathBuf> = self.model.project_files.iter().collect();
        let files: Vec<_> = files.into_iter().filter(|url| listed.contains(url)).collect();
        let (Some(root), false) = (self.model.project_url.clone(), files.is_empty()) else {
            return self.finish_disk_rewrites(&origin, None, done, Vec::new(), report);
        };
        let registry = self.model.registry.clone();
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        self.project_search.replacing.push(stop.clone());
        let handle = std::thread::spawn(move || {
            let mut written = Vec::new();
            for url in &files {
                // The project closed: nothing more of it is written.
                if stop.load(std::sync::atomic::Ordering::Acquire) {
                    break;
                }
                let one = WorkspaceModel::rewrite_closed_file_cancellable(
                    &root,
                    url,
                    &registry,
                    Some(&stop),
                    |disk| rewrite(url, disk),
                );
                if one.files > 0 {
                    written.push(url.clone());
                }
                done.files += one.files;
                done.matches += one.matches;
                done.skipped.extend(one.skipped);
                done.failed.extend(one.failed);
                done.changed.extend(one.changed);
            }
            let returned = written.clone();
            // `invoke` needs `Send`: only plain data crosses back.
            glib::MainContext::default().invoke(move || {
                with_app_state_mut(move |st| st.finish_disk_rewrites(&origin, Some(stop), done, written, report));
            });
            returned
        });
        self.project_search.replacing_handles.push(handle);
    }

    fn finish_disk_rewrites(
        &mut self,
        origin: &CallbackOrigin,
        worker: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
        done: ProjectReplace,
        written: Vec<PathBuf>,
        report: fn(&mut AppState, ProjectReplace),
    ) {
        if !self.origin_workspace_is_open(origin) {
            return;
        }
        if let Some(worker) = worker {
            self.project_search.replacing.retain(|replacing| !std::sync::Arc::ptr_eq(replacing, &worker));
        }
        self.project_search.replacing_handles.retain(|h| !h.is_finished());
        self.model.record_disk_writes(&written);
        // Only open files have a session to update: no disk access for the rest.
        let root = self.model.project_url.clone().unwrap_or_default();
        for url in &written {
            let Ok(relative) = WorkspaceModel::relative_path(url, &root) else { continue };
            if self.model.registered_sessions.iter().any(|session| session.path() == &relative) {
                self.model.process_disk_change(url);
            }
        }
        report(self, done);
    }

    /// Reports a Replace all.
    fn report_project_replace(&mut self, done: ProjectReplace) {
        let lang = self.language;
        let mut note = trn(
            lang,
            "search.project.replaced",
            &[&done.matches.to_string(), &done.files.to_string()],
        );
        if !done.skipped.is_empty() {
            note = format!(
                "{note}\n{}",
                trn(
                    lang,
                    "search.project.skipped",
                    &[&done.skipped.len().to_string()]
                )
            );
        }
        if let Some(failed) = self.write_failed_note(&done.failed) {
            note = format!("{note}\n{failed}");
        }
        if let Some(changed) = self.project_files_note("search.project.changed", &done.changed) {
            note = format!("{note}\n{changed}");
        }
        self.toast(&note.replace('\n', " "));
        self.project_search.note = Some(note);
        self.model.refresh_structure();
        self.refresh_sidebar();
        self.run_project_search();
    }
}

#[cfg(all(test, target_os = "linux"))]
mod startup_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn cleanup_startup_scratch(root: &Path) {
        // WebKit and D-Bus helpers may finish writing after a test child
        // exits. Cleanup must not turn successful lifecycle assertions
        // into a failure; leave a diagnostic if bounded retries exhaust.
        for attempt in 0..10 {
            match std::fs::remove_dir_all(root) {
                Ok(()) => return,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound && !root.exists() => return,
                Err(error) => {
                    if attempt == 9 {
                        eprintln!("startup scratch cleanup left {}: {error}", root.display());
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
        }
    }

    /// Every phase runs in a fresh process with the same saved preferences.
    /// Signals use the production handlers rather than calling model.open.
    #[test]
    #[ignore = "requires a GTK display and isolated child processes"]
    fn saved_workspace_starts_at_open_and_os_files_still_open() {
        let test_root = "PITEX_STARTUP_TEST_ROOT";
        let test_phase = "PITEX_STARTUP_TEST_PHASE";
        let Ok(root) = std::env::var(test_root) else {
            let stamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
            let root = std::env::temp_dir().join(format!(
                "pitex-startup-lifecycle-{}-{stamp}", std::process::id()
            ));
            for phase in ["plain", "relaunch", "explicit"] {
                let status = std::process::Command::new(std::env::current_exe().unwrap())
                    .args(["app_ui::startup_tests::saved_workspace_starts_at_open_and_os_files_still_open",
                        "--exact", "--ignored", "--nocapture"])
                    .env(test_root, &root)
                    .env(test_phase, phase)
                    .status().unwrap();
                assert!(status.success(), "startup phase {phase} failed");
            }
            cleanup_startup_scratch(&root);
            return;
        };
        let root = PathBuf::from(root);
        let phase = std::env::var(test_phase).unwrap();
        for (name, directory) in [
            ("XDG_CONFIG_HOME", "config"), ("XDG_CACHE_HOME", "cache"),
            ("XDG_DATA_HOME", "data"), ("XDG_RUNTIME_DIR", "run"),
            ("PI_CODING_AGENT_DIR", "pi"),
        ] {
            // Share saved settings/data across launches, and give each
            // child's background helpers their own cache/runtime files.
            let path = if matches!(name, "XDG_CACHE_HOME" | "XDG_RUNTIME_DIR") {
                root.join(directory).join(&phase)
            } else {
                root.join(directory)
            };
            std::fs::create_dir_all(&path).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
            std::env::set_var(name, path);
        }
        std::env::set_var("PI_AGENT_PATH", "/usr/bin/false");
        for name in ["saved", "explicit"] {
            std::fs::create_dir_all(root.join(name)).unwrap();
            std::fs::write(root.join(name).join("main.tex"),
                "\\documentclass{article}\n\\begin{document}\nStartup fixture.\n\\end{document}\n").unwrap();
        }
        let root = root.canonicalize().unwrap();
        let saved = root.join("saved/main.tex");
        let explicit = root.join("explicit/main.tex");
        if phase == "plain" {
            let mut prefs = Preferences::standard();
            let mut settings = settings_feature::PersistedSettings::safe_defaults();
            settings.project.restores_last_project = true;
            prefs.set("dev.pitex.settings", serde_json::to_value(settings).unwrap());
            prefs.set("pitex.pref.editor.restoreSession", true);
            prefs.set("pitex.pref.workspace.recentDocuments", serde_json::json!([saved]));
            prefs.set("pitex.pref.update.autoInstall", false);
        }
        adw::init().unwrap();
        let app = adw::Application::builder()
            .application_id("app.pitex.StartupPolicyTest")
            .flags(gio::ApplicationFlags::HANDLES_OPEN | gio::ApplicationFlags::NON_UNIQUE)
            .build();
        connect_workspace_open_events(&app, "startup-policy-test");
        app.register(None::<&gio::Cancellable>).unwrap();
        if phase == "explicit" {
            app.open(&[gio::File::for_path(&explicit)], "");
        } else {
            app.activate();
        }
        let state = STATE.with(|slot| slot.borrow().as_ref().unwrap().clone());
        let context = glib::MainContext::default();
        let drive = |timeout: Duration, condition: &dyn Fn() -> bool| {
            let deadline = std::time::Instant::now() + timeout;
            loop {
                for _ in 0..100 {
                    if !context.pending() { break; }
                    context.iteration(false);
                }
                if condition() { break; }
                assert!(std::time::Instant::now() < deadline, "phase {phase} timed out");
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        assert!(state.borrow().store.restore_session());
        assert!(state.borrow().store.settings.project.restores_last_project);
        if phase == "explicit" {
            drive(Duration::from_secs(10), &|| matches!(state.borrow().model.phase, WorkspacePhase::Ready));
            assert_eq!(state.borrow().model.active_document_url.as_ref(), Some(&explicit));
        } else {
            // Leave enough main-loop turns for a queued automatic restore.
            let idle_until = std::time::Instant::now() + Duration::from_millis(500);
            drive(Duration::from_secs(5), &|| std::time::Instant::now() >= idle_until);
            assert!(matches!(state.borrow().model.phase, WorkspacePhase::NoProject));
            assert!(state.borrow().model.active_document_url.is_none());
            assert_eq!(state.borrow().model.recent_documents.first(), Some(&saved));
            UI.with(|ui| assert_eq!(ui.root_stack.borrow().as_ref().unwrap()
                .visible_child_name().as_deref(), Some("empty")));
            if phase == "plain" {
                // Explicitly choosing a recent project still opens it;
                // the following child process must start empty again.
                let selected = state.borrow().model.recent_documents[0].clone();
                state.borrow_mut().open_selected(selected);
                drive(Duration::from_secs(10), &|| matches!(state.borrow().model.phase, WorkspacePhase::Ready));
                assert_eq!(state.borrow().model.active_document_url.as_ref(), Some(&saved));
            }
        }
        state.borrow_mut().shutdown_agent();
        UI.with(|ui| ui.window.borrow().as_ref().unwrap().close());
        app.quit();
        eprintln!("PASS: startup phase {phase}");
    }

    /// Run alone under Xvfb: this exercises the real window and async open path.
    #[test]
    #[ignore = "requires a GTK display and isolated process"]
    fn small_project_opens_without_blocking_the_ui() {
        // CI already runs this native check on both supported Ubuntu
        // versions. Run launch-policy phases in their own GTK processes.
        saved_workspace_starts_at_open_and_os_files_still_open();
        let root = std::env::temp_dir().join(format!("pitex-startup-{}", std::process::id()));
        let project = root.join("project");
        std::fs::create_dir_all(&project).unwrap();
        // Keep preferences, agent files and installer work inside this test.
        std::env::set_var("XDG_CONFIG_HOME", root.join("config"));
        std::env::set_var("XDG_CACHE_HOME", root.join("cache"));
        std::env::set_var("PI_CODING_AGENT_DIR", root.join("pi"));
        let launcher = crate::agent::pi_paths::runtime_executable();
        std::fs::create_dir_all(launcher.parent().unwrap()).unwrap();
        crate::write_test_executable(&launcher, r#"#!/usr/bin/python3
import json, sys, time
time.sleep(2)
model = {"id": "fixture", "provider": "fixture", "name": "Fixture model"}
for line in sys.stdin:
    request = json.loads(line)
    command = request["type"]
    data = {"get_state": {"model": model, "thinkingLevel": "off"},
            "get_available_models": {"models": [model]},
            "get_available_thinking_levels": {"levels": ["off"]},
            "get_commands": {"commands": []}}.get(command, {})
    print(json.dumps({"type": "response", "command": command, "id": request.get("id"), "success": True, "data": data}), flush=True)
"#, 0o700);
        std::fs::write(crate::agent::pi_paths::runtime_directory().join("package.json"),
            format!(r#"{{"name":"{}","version":"{}"}}"#,
                crate::agent::pi_installer::PACKAGE_NAME, crate::agent::pi_installer::DESIRED_VERSION)).unwrap();
        let source = "\\documentclass{article}\n\\begin{document}\n\\section{Hello}\n한글 $x$ test.\n\\label{sec:hello}\n\\end{document}\n";
        let file = project.join("main.tex");
        std::fs::write(&file, source).unwrap();
        std::fs::write(project.join("main.pdf"), include_bytes!("../../../../Fixtures/projects/startup-preview/main.pdf")).unwrap();
        // An independent watchdog catches a GTK callback that never returns.
        let finished = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let watchdog = finished.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(20));
            if !watchdog.load(std::sync::atomic::Ordering::Acquire) {
                eprintln!("FAIL: application startup/file-open stopped processing GTK events");
                std::process::abort();
            }
        });
        adw::init().unwrap();
        GhostCompletionCoordinator::check_ime_guards();
        // GTK queries X11 from the tooltip setter even before a widget is
        // parented, unless it is hidden. Check the real property notification.
        for visible in [true, false] {
            let button = gtk4::Button::new();
            button.set_visible(visible);
            button.connect_tooltip_text_notify(|button| assert!(!button.is_visible()));
            compat::initial_tooltip(&button, "help");
            assert_eq!(button.tooltip_text().as_deref(), Some("help"));
            assert_eq!(button.is_visible(), visible);
        }
        let app = adw::Application::builder().application_id("app.pitex.StartupTest").build();
        app.register(None::<&gio::Cancellable>).unwrap();
        eprintln!("startup: building real window");
        build_window(&app, "startup-test");
        let state = STATE.with(|slot| slot.borrow().as_ref().unwrap().clone());
        let tooltip_changes = Rc::new(Cell::new(0));
        UI.with(|ui| {
            for button in [ui.disk_status.borrow().as_ref(), ui.build_button.borrow().as_ref()].into_iter().flatten() {
                let changes = tooltip_changes.clone();
                button.connect_tooltip_text_notify(move |_| changes.set(changes.get() + 1));
            }
        });
        eprintln!("startup: opening small TeX file");
        // pi starts lazily, when the Assistant pane first shows (like
        // macOS) — show it the way a user opening the panel would, so the
        // agent start is still covered by the no-blocking check.
        {
            let mut s = state.borrow_mut();
            s.model.bottom_panel_visible = true;
            s.model.console_section = ConsoleSection::Assistant;
        }
        state.borrow_mut().open_selected(file);
        let context = glib::MainContext::default();
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let mut ready_ticks = 0;
        while std::time::Instant::now() < deadline {
            while context.pending() { context.iteration(false); }
            if matches!(state.borrow().model.phase, WorkspacePhase::Ready) {
                assert_eq!(state.borrow().editor.as_ref().unwrap().text(), source);
                ready_ticks += 1;
                if ready_ticks >= 500 && state.borrow().agent.as_ref().map(|a| !a.models.is_empty()).unwrap_or(false)
                    && state.borrow().displayed_pdf_key.get() != 0 { break; }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        if ready_ticks < 500 || !state.borrow().agent.as_ref().map(|a| !a.models.is_empty()).unwrap_or(false)
            || state.borrow().displayed_pdf_key.get() == 0 {
            eprintln!("FAIL: startup phase={:?}, ticks={}, PDF={}, agent={:?}", state.borrow().model.phase,
                ready_ticks, state.borrow().displayed_pdf_key.get(), state.borrow().agent.as_ref().map(|a| &a.connection));
            std::process::abort();
        }
        assert_eq!(tooltip_changes.get(), 0, "refreshing a mapped widget must not trigger X11 tooltip pointer queries");
        {
            let count: usize = std::env::var("PITEX_AUDIT_GIT_ROWS").unwrap_or_else(|_| "1012101".into()).parse().unwrap();
            let status = std::sync::Arc::new(git_core::GitStatus {
                root: project.to_string_lossy().into_owned(), repo_name: "large-status".into(),
                branch: "main".into(), upstream: None, ahead: 0, behind: 0, staged: Vec::new(), hidden: 0, hidden_staged: 0,
                unstaged: (0..count).map(|i| git_core::GitChange {
                    path: format!("files/{i}.txt"), original_path: None,
                    kind: git_core::GitChangeKind::Untracked, staged: false,
                }).collect(),
            });
            let started = std::time::Instant::now();
            state.borrow_mut().model.git_status = Some(status);
            state.borrow().refresh_git_panel();
            eprintln!("GIT_AUDIT hidden {count} entries: {:?}", started.elapsed());
            assert!(started.elapsed() < Duration::from_secs(1), "hidden Git panel blocked the main thread");
            let list = UI.with(|ui| ui.git_changes_list.borrow().as_ref().unwrap().clone());
            let model = UI.with(|ui| ui.git_changes_model.borrow().as_ref().unwrap().clone());
            assert_eq!(model.n_items(), 0, "hidden panel must not create rows");
            // Keep the synthetic snapshot stable while exercising the real view.
            state.borrow().model.git_refresh_pending.set(true);
            let started = std::time::Instant::now();
            {
                let mut s = state.borrow_mut();
                s.model.console_section = ConsoleSection::Git;
                s.model.bottom_panel_visible = true;
                s.refresh_console_visibility();
            }
            for _ in 0..20 {
                while context.pending() { context.iteration(false); }
                std::thread::sleep(Duration::from_millis(5));
            }
            eprintln!("GIT_AUDIT visible {count} entries: {:?}", started.elapsed());
            assert!(started.elapsed() < Duration::from_secs(2), "showing Git blocked the main thread");
            assert_eq!(model.n_items() as usize, count + 1);
            let item = model.item(1).unwrap();
            let started = std::time::Instant::now();
            for _ in 0..100 { state.borrow().refresh_git_panel(); }
            assert_eq!(model.item(1).unwrap(), item, "unchanged refresh rebuilt the list");
            eprintln!("GIT_AUDIT 100 unchanged refreshes: {:?}", started.elapsed());
            assert!(started.elapsed() < Duration::from_secs(1));
            let adjustment = list.vadjustment().unwrap();
            let started = std::time::Instant::now();
            adjustment.set_value(adjustment.upper() - adjustment.page_size());
            for _ in 0..20 {
                while context.pending() { context.iteration(false); }
                std::thread::sleep(Duration::from_millis(5));
            }
            let mut children = 0;
            let mut child = list.first_child();
            while let Some(widget) = child { children += 1; child = widget.next_sibling(); }
            eprintln!("GIT_AUDIT scroll to end: {:?}, {children} live row widgets", started.elapsed());
            assert!(started.elapsed() < Duration::from_secs(2));
            assert!(list.is_mapped() && list.height() > 0, "Git list must actually be visible");
            assert!(children > 0 && children < 512, "list allocated offscreen rows");
            fn has_name(widget: &gtk4::Widget, name: &str) -> bool {
                if widget.widget_name() == name { return true; }
                let mut child = widget.first_child();
                while let Some(node) = child {
                    if has_name(&node, name) { return true; }
                    child = node.next_sibling();
                }
                false
            }
            assert!(has_name(list.upcast_ref(), &format!("gitc:u:files/{}.txt", count - 1)), "last file was not rendered after scrolling");
            let Some(crate::git_list::Row::Change(last)) = model.row(count as u32) else { panic!("last row missing") };
            assert_eq!(last.path, format!("files/{}.txt", count - 1));
            // Editor events still run after displaying and scrolling the full list.
            state.borrow().editor.as_ref().unwrap().view().grab_focus();
            while context.pending() { context.iteration(false); }
            assert_eq!(state.borrow().editor.as_ref().unwrap().text(), source);
        }
        state.borrow_mut().shutdown_agent();
        UI.with(|ui| ui.window.borrow().as_ref().unwrap().close());
        finished.store(true, std::sync::atomic::Ordering::Release);
        eprintln!("PASS: small project opened and GTK continued processing events");
    }

    /// Screenshot sanity check for `CommitDiffView`: inject a real parsed
    /// working-tree diff, present the window, and write a PNG to
    /// `PITEX_DIFF_SHOT` (default /tmp/pitex-git-diff.png).
    #[test]
    #[ignore = "requires a GTK display (use xvfb-run)"]
    fn git_diff_surface_renders_to_png() {
        let root = std::env::temp_dir().join(format!("pitex-diffshot-{}", std::process::id()));
        std::env::set_var("XDG_CONFIG_HOME", root.join("config"));
        std::env::set_var("XDG_CACHE_HOME", root.join("cache"));
        std::env::set_var("PI_CODING_AGENT_DIR", root.join("pi"));
        adw::init().unwrap();
        let app = adw::Application::builder()
            .application_id("app.pitex.DiffShot")
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        build_window(&app, "diffshot-test");
        let state = STATE.with(|slot| slot.borrow().as_ref().unwrap().clone());
        // The diff surface sits inside the workspace — open a project.
        let project = root.join("project");
        std::fs::create_dir_all(&project).unwrap();
        let file = project.join("main.tex");
        std::fs::write(&file, "\\documentclass{article}\n\\begin{document}\nHi\n\\end{document}\n").unwrap();
        state.borrow_mut().open_selected(file);
        let context = glib::MainContext::default();
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while std::time::Instant::now() < deadline {
            while context.pending() { context.iteration(false); }
            if matches!(state.borrow().model.phase, WorkspacePhase::Ready) { break; }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(matches!(state.borrow().model.phase, WorkspacePhase::Ready));

        // A patch with a long folded context run and a changed pair
        // exercising the intra-line highlight.
        let mut patch = String::from(
            "diff --git a/main.tex b/main.tex\nindex 1111111..2222222 100644\n--- a/main.tex\n+++ b/main.tex\n@@ -1,22 +1,22 @@\n",
        );
        for n in 1..=20 {
            patch.push_str(&format!(" \\section{{Chapter {n}}} body text\n"));
        }
        patch.push_str("-the quick brown fox jumps over\n+the quick brown fox leaps over\n");
        patch.push_str("-We train the model on clean data and report the mean accuracy over five seeds.\n");
        patch.push_str("+We train the network on clean data and report the median accuracy over five seeds.\n");
        let section = git_core::GitDiffFileSection {
            file: git_core::GitCommitFile {
                path: "main.tex".into(),
                kind: git_core::GitChangeKind::Modified,
            },
            binary: false,
            rows: git_core::parse_file_diff(&patch),
        };
        {
            let mut s = state.borrow_mut();
            s.model.git_diff = Some(crate::model::GitDiff {
                id: 1,
                source: crate::model::GitDiffSource::WorkingTree { staged: false },
                file: Some(section.file.clone()),
                sections: Some(std::sync::Arc::new(git_core::GitDiffContent::new(vec![section]))),
                error: None,
            });
        }
        state.borrow().refresh_git_diff();
        let window = UI.with(|ui| ui.window.borrow().as_ref().unwrap().clone());
        window.present();
        for _ in 0..50 {
            while context.pending() { context.iteration(false); }
            std::thread::sleep(Duration::from_millis(10));
        }
        let widget = window.upcast_ref::<gtk4::Widget>();
        let (w, h) = (widget.width() as f64, widget.height() as f64);
        let paintable = gtk4::WidgetPaintable::new(Some(widget));
        let snapshot = gtk4::Snapshot::new();
        paintable.snapshot(&snapshot, w, h);
        let node = snapshot.to_node().expect("snapshot produced a node");
        let renderer = window.native().unwrap().renderer().unwrap();
        // `None` viewport renders the node's full bounds.
        let texture = renderer.render_texture(&node, None);
        let out = std::env::var("PITEX_DIFF_SHOT")
            .unwrap_or_else(|_| "/tmp/pitex-git-diff.png".into());
        texture.save_to_png(&out).unwrap();
        eprintln!("diff screenshot written to {out}");
        window.close();
    }

    /// LW-37: a second plain activation of a running instance shows the
    /// window it has. It used to build a second window and replace the
    /// global state, leaving the first editor typing into a dead model.
    #[test]
    #[ignore = "requires a GTK display (use xvfb-run)"]
    fn a_second_activation_presents_the_running_window() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "pitex-second-activation-{}-{stamp}",
            std::process::id()
        ));
        for (name, directory) in [
            ("XDG_CONFIG_HOME", "config"),
            ("XDG_CACHE_HOME", "cache"),
            ("XDG_DATA_HOME", "data"),
            ("XDG_RUNTIME_DIR", "run"),
            ("PI_CODING_AGENT_DIR", "pi"),
        ] {
            std::fs::create_dir_all(root.join(directory)).unwrap();
            std::fs::set_permissions(root.join(directory), std::fs::Permissions::from_mode(0o700))
                .unwrap();
            std::env::set_var(name, root.join(directory));
        }
        std::env::set_var("PI_AGENT_PATH", "/usr/bin/false");
        let project = root.join("project");
        std::fs::create_dir_all(&project).unwrap();
        let main = project.join("main.tex");
        std::fs::write(
            &main,
            "\\documentclass{article}\n\\begin{document}\nB\n\\end{document}\n",
        )
        .unwrap();
        let main = main.canonicalize().unwrap();
        let mut prefs = Preferences::standard();
        prefs.set("pitex.pref.update.autoInstall", false);
        adw::init().unwrap();
        let app = adw::Application::builder()
            .application_id("app.pitex.SecondActivationTest")
            .flags(gio::ApplicationFlags::HANDLES_OPEN | gio::ApplicationFlags::NON_UNIQUE)
            .build();
        connect_workspace_open_events(&app, "second-activation-test");
        app.register(None::<&gio::Cancellable>).unwrap();
        app.activate();
        let state = STATE.with(|slot| slot.borrow().as_ref().unwrap().clone());
        let window = UI.with(|ui| ui.window.borrow().as_ref().unwrap().clone());
        let context = glib::MainContext::default();
        let drive = |label: &str, condition: &dyn Fn() -> bool| {
            let deadline = std::time::Instant::now() + Duration::from_secs(15);
            loop {
                for _ in 0..100 {
                    if !context.pending() {
                        break;
                    }
                    context.iteration(false);
                }
                if condition() {
                    break;
                }
                assert!(std::time::Instant::now() < deadline, "timed out: {label}");
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        state.borrow_mut().open_selected(main.clone());
        drive("project opened", &|| {
            matches!(state.borrow().model.phase, WorkspacePhase::Ready)
                && state.borrow().editor.is_some()
        });
        let windows = app.windows().len();

        app.activate();
        let settled = std::time::Instant::now();
        drive("second activation handled", &|| {
            settled.elapsed() > Duration::from_millis(300)
        });
        assert_eq!(app.windows().len(), windows, "a second window was built");
        let current = STATE.with(|slot| slot.borrow().as_ref().unwrap().clone());
        assert!(
            Rc::ptr_eq(&current, &state),
            "the global state was replaced"
        );
        assert_eq!(
            UI.with(|ui| ui.window.borrow().clone()),
            Some(window.clone())
        );

        // The first window's editor still reaches its model, Save and disk.
        let buffer = state.borrow().editor.as_ref().unwrap().buffer().clone();
        buffer.begin_user_action();
        buffer.insert(&mut buffer.end_iter(), "EDIT\n");
        buffer.end_user_action();
        let save = UI.with(|ui| ui.save_action.borrow().as_ref().unwrap().clone());
        drive("the edit reached the model", &|| {
            state
                .borrow()
                .model
                .document_snapshot
                .as_ref()
                .is_some_and(|s| s.text.to_string().ends_with("EDIT\n"))
        });
        assert!(save.is_enabled(), "Save is disabled after an edit");
        save.activate(None);
        drive("the edit was saved", &|| {
            std::fs::read_to_string(&main).unwrap().ends_with("EDIT\n")
        });
        state.borrow_mut().shutdown_agent();
        window.close();
        app.quit();
        // R11W-03: no shell is left for the process exit to end.
        assert!(UI.with(|ui| ui.terminal.borrow().is_some()));
        shut_down();
        assert!(UI.with(|ui| ui.terminal.borrow().is_none()));
        cleanup_startup_scratch(&root);
    }
}

#[cfg(test)]
mod assistant_close_tests {
    use super::*;

    #[test]
    fn refresh_assistant_returns_when_a_remote_close_removed_the_agent() {
        adw::init().unwrap();
        let (tx, _rx) = std::sync::mpsc::channel();
        let mut state = AppState::new(
            crate::settings::SettingsStore::new(crate::settings::Preferences::standard()),
            tx,
            "test".into(),
        );
        state.pending_remote_save = Some(RemoteSaveAction::CloseWindow);
        state.agent = None;
        state.refresh_assistant();
        assert!(state.agent.is_none());
    }

    /// LX-17: an image path that is a pipe is refused at once with a
    /// reason, never read on the UI thread.
    #[test]
    #[cfg(unix)]
    #[ignore = "requires a GTK display (use xvfb-run)"]
    fn attaching_a_pipe_as_an_image_is_refused_at_once() {
        adw::init().unwrap();
        let (tx, _rx) = std::sync::mpsc::channel();
        let mut state = AppState::new(
            crate::settings::SettingsStore::new(crate::settings::Preferences::standard()),
            tx,
            "test".into(),
        );
        state.ensure_agent();
        state.agent.as_mut().unwrap().capabilities.images = true;
        let dir = std::env::temp_dir().join(format!("pitex-attach-fifo-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let fifo = dir.join("shot.png");
        assert!(std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success());
        // Should the read block, a writer frees it so the test fails, not hangs.
        let opener = fifo.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_secs(10));
            let _ = std::fs::OpenOptions::new().write(true).open(opener);
        });
        let started = std::time::Instant::now();
        state.attach_files_action(vec![fifo.to_string_lossy().into_owned()]);
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
        let status = state
            .agent
            .as_ref()
            .unwrap()
            .status_message
            .clone()
            .unwrap_or_default();
        assert!(status.contains("not a regular file"), "{status}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
#[path = "../tests/support/agent_update_settings.rs"]
mod agent_update_tests;

#[cfg(all(test, target_os = "linux", feature = "embedded-preview"))]
#[path = "ubuntu_preview_tests.rs"]
mod ubuntu_preview_tests;

#[cfg(test)]
#[path = "../tests/support/parity_shots.rs"]
mod parity_shots;

#[cfg(test)]
#[path = "../tests/support/typing_cost.rs"]
mod typing_cost_tests;

#[cfg(test)]
#[path = "../tests/support/large_document.rs"]
mod large_document_tests;

#[cfg(test)]
#[path = "../tests/support/pdf_viewer.rs"]
mod pdf_viewer_tests;

#[cfg(test)]
#[path = "../tests/support/highlight_parity.rs"]
mod highlight_parity_tests;

#[cfg(test)]
#[path = "../tests/support/pdf_perf.rs"]
mod pdf_perf_tests;

#[cfg(test)]
#[path = "../tests/support/typing_pause_perf.rs"]
mod typing_pause_perf_tests;

#[cfg(test)]
#[path = "../tests/support/project_perf.rs"]
mod project_perf_tests;

#[cfg(test)]
mod image_picture_tests {
    use super::*;

    /// Thumbnails need only GTK 4.6 API, so the Ubuntu 22.04 build shows them too.
    #[test]
    #[ignore = "requires a GTK display (use xvfb-run)"]
    fn image_picture_of_a_tiny_png_is_a_thumbnail() {
        gtk4::init().unwrap();
        let data = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==";
        let image = crate::composer::AgentImage { name: "dot.png".into(), mime_type: "image/png".into(), data: data.into(), bytes: 70 };
        assert!(image_picture(&image, 32).is_some());
    }
}

#[cfg(test)]
mod routed_open_tests {
    use super::*;

    /// R01: File → Open on a source created inside the project after the
    /// last scan replaces the workspace, so a dirty tab must get the
    /// Save/Don't Save/Cancel decision first.
    #[test]
    #[ignore = "requires a GTK display (use xvfb-run)"]
    fn routed_open_of_an_unlisted_project_file_keeps_unsaved_edits() {
        adw::init().unwrap();
        let root = std::env::temp_dir().join(format!("pitex-routed-open-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let root = std::fs::canonicalize(&root).unwrap();
        let a = root.join("a.tex");
        std::fs::write(&a, "a on disk\n").unwrap();
        let (tx, _rx) = std::sync::mpsc::channel();
        let mut state = AppState::new(
            crate::settings::SettingsStore::new(crate::settings::Preferences::standard()),
            tx,
            "test".into(),
        );
        state.model.project_url = Some(root.clone());
        state.model.project_files = vec![a.clone()];
        let file = project_core::ProjectFile {
            document_id: tex_domain::StableDocumentID::new("a").unwrap(),
            path: tex_domain::NormalizedRelativePath::new("a.tex").unwrap(),
        };
        let session = state.model.registry.open(&root, &file, "a on disk\n".into(), None).unwrap();
        session.apply(DocumentMutation::ReplaceText("a edited\n".into()), 0).unwrap();
        state.model.registered_sessions.push(session.clone());
        state.model.active_document_url = Some(a.clone());
        // Another program created B after the project scan.
        let b = root.join("b.tex");
        std::fs::write(&b, "b\n").unwrap();

        state.open_routed(b.clone());
        assert_eq!(state.model.project_url.as_ref(), Some(&root), "the project closed without asking");
        assert!(!matches!(state.model.phase, WorkspacePhase::Loading(_)));
        assert_eq!(session.snapshot().save_state, DocumentSaveState::Dirty);

        // Choosing Save writes A before the workspace is replaced.
        state.finish_local_close(LocalCloseTarget::Open(b.clone()), true);
        assert_eq!(std::fs::read_to_string(&a).unwrap(), "a edited\n");
        assert!(matches!(&state.model.phase, WorkspacePhase::Loading(path) if *path == b));
        state.shutdown_agent();
        let _ = std::fs::remove_dir_all(&root);
    }
}

#[cfg(test)]
mod remote_open_failure_tests {
    use super::symbol_insert_tests::workspace;
    use super::*;

    /// Open via SSH whose mirror could not be prepared closed the project
    /// this window had open, past the unsaved-changes prompt. The failure
    /// screen is for an empty window only; otherwise it is a toast.
    #[test]
    #[ignore = "requires a GTK display (use xvfb-run)"]
    fn a_failed_remote_open_leaves_the_open_project_alone() {
        adw::init().unwrap();
        let (state, _column) = workspace("a on disk\n");
        let session = state.borrow().active_session.clone().unwrap();
        session.apply(DocumentMutation::ReplaceText("a edited\n".into()), 0).unwrap();
        let root = std::path::PathBuf::from("/tmp");
        state.borrow_mut().model.project_url = Some(root.clone());
        let epoch = state.borrow().workspace_epoch;

        state.borrow_mut().report_open_failure("no route to host".into());
        {
            let st = state.borrow();
            assert_eq!(st.model.project_url.as_ref(), Some(&root), "the open project was closed");
            assert!(st.active_session.as_ref().is_some_and(|s| s.same_session(&session)));
            assert_eq!(session.snapshot().save_state, DocumentSaveState::Dirty);
            assert!(!matches!(st.model.phase, WorkspacePhase::Failed(_)));
            assert_eq!(st.workspace_epoch, epoch);
        }
        assert_eq!(LAST_TOAST.with(|t| t.take()), "no route to host");

        // A project still opening is left to finish.
        let opening = std::path::PathBuf::from("/tmp/opening");
        state.borrow_mut().model.project_url = None;
        state.borrow_mut().model.phase = WorkspacePhase::Loading(opening.clone());
        state.borrow_mut().report_open_failure("timed out".into());
        assert!(matches!(&state.borrow().model.phase, WorkspacePhase::Loading(p) if *p == opening));
        assert_eq!(LAST_TOAST.with(|t| t.take()), "timed out");

        // An empty window shows the failure screen, as before.
        state.borrow_mut().model.phase = WorkspacePhase::NoProject;
        state.borrow_mut().report_open_failure("permission denied".into());
        assert!(matches!(&state.borrow().model.phase, WorkspacePhase::Failed(m) if m == "permission denied"));
        state.borrow_mut().shutdown_agent();
    }
}

#[cfg(test)]
mod editor_image_paste_tests {
    use super::symbol_insert_tests::{drive_until, workspace};
    use super::*;

    /// A pasted screenshot goes into the document Ctrl+V was pressed in.
    /// The clipboard read is async: once another tab is active when it
    /// lands, nothing is saved into the project and nothing is inserted.
    #[test]
    #[ignore = "requires a GTK display (use xvfb-run)"]
    fn a_pasted_image_lands_only_in_the_document_it_was_pasted_into() {
        adw::init().unwrap();
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("pitex-paste-origin-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let dir = std::fs::canonicalize(&dir).unwrap();
        std::fs::write(dir.join("main.tex"), "A text.").unwrap();
        std::fs::write(dir.join("b.tex"), "B text.").unwrap();
        let (state, _column) = workspace("A text.");
        let session_a = state.borrow().active_session.clone().unwrap();
        {
            let mut st = state.borrow_mut();
            st.model.project_url = Some(dir.clone());
            st.model.project_files = vec![dir.join("main.tex"), dir.join("b.tex")];
            st.model.active_document_url = Some(dir.join("main.tex"));
            st.model.read_write = true;
        }
        let view = state.borrow().editor.as_ref().unwrap().view().clone();
        let texture = gdk::MemoryTexture::new(
            1,
            1,
            gdk::MemoryFormat::R8g8b8a8,
            &glib::Bytes::from_static(&[0, 0, 0, 255]),
            4,
        );
        view.clipboard().set_texture(&texture);
        let show = |name: &str, session: &DocumentSession| {
            let mut st = state.borrow_mut();
            st.model.active_document_url = Some(dir.join(name));
            st.model.document_snapshot = Some(session.snapshot());
            st.attach_session(session.clone());
        };
        let editor_text = || state.borrow().editor.as_ref().unwrap().text();
        let pasted = dir.join("figures/pasted-1.png");

        // Pasted in A; B is active when the clipboard answers.
        view.emit_paste_clipboard();
        let file = project_core::ProjectFile {
            document_id: tex_domain::StableDocumentID::new("b").unwrap(),
            path: tex_domain::NormalizedRelativePath::new("b.tex").unwrap(),
        };
        show("b.tex", &DocumentSession::new(&file, "B text.".into(), None));
        let read = Rc::new(Cell::new(false));
        {
            let read = read.clone();
            view.clipboard().read_texture_async(gio::Cancellable::NONE, move |_| read.set(true));
        }
        drive_until("clipboard answered", || read.get());
        let settle = std::time::Instant::now() + Duration::from_millis(500);
        drive_until("late paste settled", || std::time::Instant::now() > settle);
        assert!(!pasted.exists(), "a paste for A saved an image while B was active");
        assert_eq!(editor_text(), "B text.", "a paste for A was inserted into B");

        // Pasted in A and A still active: saved and inserted.
        show("main.tex", &session_a);
        view.emit_paste_clipboard();
        drive_until("pasted image inserted", || {
            editor_text().contains("\\includegraphics{figures/pasted-1.png}")
        });
        assert!(pasted.is_file());
        state.borrow_mut().shutdown_agent();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod state_borrow_tests {
    use super::*;

    /// Many files changed outside the app at once (a branch switch, a pull)
    /// are adopted together with one structure refresh, not one per file.
    #[test]
    #[ignore = "requires a GTK display (use xvfb-run)"]
    fn files_changed_on_disk_together_refresh_the_structure_once() {
        let root = std::env::temp_dir().join(format!("pitex-disk-burst-{}", std::process::id()));
        std::fs::create_dir_all(root.join("config")).unwrap();
        std::env::set_var("XDG_CONFIG_HOME", root.join("config"));
        adw::init().unwrap();
        let root = std::fs::canonicalize(&root).unwrap();
        let main = root.join("main.tex");
        let chapters: Vec<PathBuf> = (0..5).map(|i| root.join(format!("ch{i}.tex"))).collect();
        let inputs: String = (0..5).map(|i| format!("\\input{{ch{i}}}\n")).collect();
        std::fs::write(&main, format!("\\documentclass{{article}}\n\\begin{{document}}\n{inputs}\\end{{document}}\n")).unwrap();
        for chapter in &chapters {
            std::fs::write(chapter, "Old.\n").unwrap();
        }
        let (tx, _rx) = std::sync::mpsc::channel();
        let mut st = AppState::new(
            crate::settings::SettingsStore::new(crate::settings::Preferences::standard()),
            tx,
            "test".into(),
        );
        st.model.project_url = Some(root.clone());
        st.model.project_files = std::iter::once(main.clone()).chain(chapters.iter().cloned()).collect();
        st.model.refresh_structure();
        for chapter in &chapters {
            std::fs::write(chapter, "\\section{New}\n").unwrap();
        }
        let before = st.model.structure_revision;
        st.apply_disk_changes(&chapters.iter().cloned().collect());
        assert_eq!(st.model.structure_revision, before + 1);
        st.shutdown_agent();
        let _ = std::fs::remove_dir_all(&root);
    }

    fn pump(context: &glib::MainContext) {
        for _ in 0..20 {
            while context.pending() { context.iteration(false); }
            std::thread::sleep(Duration::from_millis(15));
        }
    }

    #[test]
    fn actions_fired_under_a_borrow_run_after_it_in_order() {
        let context = glib::MainContext::new();
        context.with_thread_default(|| {
            let log = Rc::new(RefCell::new(Vec::<u32>::new()));
            {
                let _held = log.borrow_mut();
                with_state_mut(&log, |l| l.push(1));
                with_state_mut(&log, |l| l.push(2));
            }
            // Free now, but it must not overtake the queued pair.
            with_state_mut(&log, |l| l.push(3));
            assert!(log.borrow().is_empty());
            pump(&context);
            assert_eq!(*log.borrow(), [1, 2, 3]);
            // An idle queue runs immediately.
            with_state_mut(&log, |l| l.push(4));
            assert_eq!(*log.borrow(), [1, 2, 3, 4]);
        }).unwrap();
    }

    #[test]
    fn a_borrow_held_across_turns_delays_but_keeps_the_action() {
        let context = glib::MainContext::new();
        context.with_thread_default(|| {
            let cell = Rc::new(RefCell::new(0));
            let held = cell.borrow_mut();
            with_state_mut(&cell, |n| *n += 1);
            pump(&context);
            drop(held);
            pump(&context);
            assert_eq!(*cell.borrow(), 1);
            // Nested: an action that queues another runs both, in order.
            let inner = cell.clone();
            with_state_mut(&cell, move |n| {
                *n *= 10;
                with_state_mut(&inner, |n| *n += 5);
            });
            pump(&context);
            assert_eq!(*cell.borrow(), 15);
        }).unwrap();
    }

    #[test]
    #[ignore = "requires a GTK display (use xvfb-run)"]
    fn panes_settings_switch_flipped_under_a_borrow_is_saved() {
        let _guard = crate::TEST_ENV_LOCK.lock().unwrap();
        let root = std::env::temp_dir().join(format!("pitex-busy-{}", std::process::id()));
        std::env::set_var("XDG_CONFIG_HOME", root.join("config"));
        std::env::set_var("XDG_CACHE_HOME", root.join("cache"));
        adw::init().unwrap();
        let (tx, _rx) = std::sync::mpsc::channel();
        let state = Rc::new(RefCell::new(AppState::new(SettingsStore::new(Preferences::default()), tx, "test".into())));
        crate::panes::busy_state_tests::settings_switch_flipped_under_a_borrow_is_saved(&state);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// "+" → Open via SSH… opened the sheet under the action's own
    /// `borrow_mut`, and the sheet reads saved devices through STATE.
    #[test]
    #[ignore = "requires a GTK display (use xvfb-run)"]
    fn open_via_ssh_menu_item_opens_the_sheet() {
        let root = std::env::temp_dir().join(format!("pitex-openssh-{}", std::process::id()));
        std::env::set_var("XDG_CONFIG_HOME", root.join("config"));
        std::env::set_var("XDG_CACHE_HOME", root.join("cache"));
        std::env::set_var("PI_CODING_AGENT_DIR", root.join("pi"));
        adw::init().unwrap();
        let app = adw::Application::builder().application_id("app.pitex.OpenSshTest").build();
        app.register(None::<&gio::Cancellable>).unwrap();
        build_window(&app, "openssh-test");
        let window = UI.with(|ui| ui.window.borrow().as_ref().unwrap().clone());
        window.present();
        let before = gtk4::Window::list_toplevels().len();
        gtk4::prelude::WidgetExt::activate_action(&window, "win.openssh", None).unwrap();
        let context = glib::MainContext::default();
        while context.pending() { context.iteration(false); }
        let title = tr(STATE.with(|s| s.borrow().as_ref().unwrap().borrow().language), "ssh.open.title");
        let sheet = gtk4::Window::list_toplevels()
            .into_iter()
            .filter_map(|w| w.downcast::<gtk4::Window>().ok())
            .find(|w| w.title().as_deref() == Some(title.as_str()));
        assert!(gtk4::Window::list_toplevels().len() > before, "no sheet opened");
        assert!(sheet.is_some(), "the Open via SSH sheet is not shown");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The autosave timer fired while a callback held the state and the
    /// save was dropped; nothing re-armed it until the next edit.
    #[test]
    #[ignore = "requires a GTK display (use xvfb-run)"]
    fn autosave_held_off_by_a_borrow_still_saves() {
        let root = std::env::temp_dir().join(format!("pitex-autosave-{}", std::process::id()));
        std::fs::create_dir_all(root.join("config")).unwrap();
        std::env::set_var("XDG_CONFIG_HOME", root.join("config"));
        adw::init().unwrap();
        let root = std::fs::canonicalize(&root).unwrap();
        let a = root.join("a.tex");
        std::fs::write(&a, "on disk\n").unwrap();
        let mut store = crate::settings::SettingsStore::new(crate::settings::Preferences::standard());
        store.set_auto_save(true);
        store.set_auto_save_delay(1);
        let (tx, _rx) = std::sync::mpsc::channel();
        let mut st = AppState::new(store, tx, "test".into());
        st.model.project_url = Some(root.clone());
        st.model.project_files = vec![a.clone()];
        let file = project_core::ProjectFile {
            document_id: tex_domain::StableDocumentID::new("a").unwrap(),
            path: tex_domain::NormalizedRelativePath::new("a.tex").unwrap(),
        };
        let session = st.model.registry.open(&root, &file, "on disk\n".into(), None).unwrap();
        session.apply(DocumentMutation::ReplaceText("edited\n".into()), 0).unwrap();
        st.model.registered_sessions.push(session.clone());
        st.model.active_document_url = Some(a.clone());
        st.model.document_snapshot = Some(session.snapshot());
        st.active_session = Some(session.clone());
        let state = Rc::new(RefCell::new(st));
        STATE.with(|s| *s.borrow_mut() = Some(state.clone()));
        state.borrow().schedule_autosave();

        let context = glib::MainContext::default();
        let drive = |d: Duration| {
            let until = std::time::Instant::now() + d;
            while std::time::Instant::now() < until {
                while context.pending() { context.iteration(false); }
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        let held = state.borrow_mut();
        drive(Duration::from_millis(1500));
        assert_eq!(std::fs::read_to_string(&a).unwrap(), "on disk\n");
        drop(held);
        drive(Duration::from_millis(500));
        assert_eq!(std::fs::read_to_string(&a).unwrap(), "edited\n", "the autosave was dropped");
        STATE.with(|s| s.borrow_mut().take());
        state.borrow_mut().shutdown_agent();
        let _ = std::fs::remove_dir_all(&root);
    }

    /// R10L-07: renaming the folder of dirty documents gives them new
    /// sessions; their autosave is armed again and still writes them.
    #[test]
    #[ignore = "requires a GTK display (use xvfb-run)"]
    fn autosave_survives_a_folder_rename() {
        let root = std::env::temp_dir().join(format!("pitex-autosave-rename-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("config")).unwrap();
        std::env::set_var("XDG_CONFIG_HOME", root.join("config"));
        adw::init().unwrap();
        let root = std::fs::canonicalize(&root).unwrap();
        std::fs::create_dir_all(root.join("chapters")).unwrap();
        let (a, b) = (root.join("chapters/a.tex"), root.join("chapters/b.tex"));
        std::fs::write(&a, "A on disk\n").unwrap();
        std::fs::write(&b, "B on disk\n").unwrap();
        let mut store = crate::settings::SettingsStore::new(crate::settings::Preferences::standard());
        store.set_auto_save(true);
        store.set_auto_save_delay(1);
        let (tx, _rx) = std::sync::mpsc::channel();
        let mut st = AppState::new(store, tx, "test".into());
        st.model.project_url = Some(root.clone());
        st.model.project_files = vec![a.clone(), b.clone()];
        st.model.open_documents = vec![a.clone(), b.clone()];
        let state = Rc::new(RefCell::new(st));
        STATE.with(|s| *s.borrow_mut() = Some(state.clone()));
        let open = |name: &str, id: &str| {
            let file = project_core::ProjectFile {
                document_id: tex_domain::StableDocumentID::new(id).unwrap(),
                path: tex_domain::NormalizedRelativePath::new(name).unwrap(),
            };
            let text = std::fs::read_to_string(root.join(name)).unwrap();
            let mut st = state.borrow_mut();
            let session = st.model.registry.open(&root, &file, text, None).unwrap();
            st.model.registered_sessions.push(session.clone());
            session
        };
        let context = glib::MainContext::default();
        let drive = |d: Duration| {
            let until = std::time::Instant::now() + d;
            while std::time::Instant::now() < until {
                while context.pending() {
                    context.iteration(false);
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        for (name, id, text) in [("chapters/a.tex", "a", "A DRAFT\n"), ("chapters/b.tex", "b", "B DRAFT\n")] {
            let session = open(name, id);
            let mut st = state.borrow_mut();
            st.model.active_document_url = Some(root.join(name));
            st.active_session = Some(session.clone());
            let revision = session.snapshot().revision;
            session.apply(DocumentMutation::ReplaceText(text.into()), revision).unwrap();
            st.model.document_snapshot = Some(session.snapshot());
            st.schedule_autosave();
        }
        state.borrow_mut().workspace_rename_entry("chapters", "sections", false).unwrap();
        drive(Duration::from_millis(3000));
        let disk = |rel: &str| std::fs::read_to_string(root.join(rel)).unwrap();
        assert_eq!(disk("sections/a.tex"), "A DRAFT\n", "the background tab");
        assert_eq!(disk("sections/b.tex"), "B DRAFT\n", "the active tab");
        STATE.with(|s| s.borrow_mut().take());
        state.borrow_mut().shutdown_agent();
        let _ = std::fs::remove_dir_all(&root);
    }

    /// LW-36: the autosave timer belongs to the tab whose edit armed it.
    /// Switching to a clean tab before it fires still saves the edited one
    /// and leaves the clean one alone; a draft discarded, or a workspace
    /// closed, before it fires is not written back.
    #[test]
    #[ignore = "requires a GTK display (use xvfb-run)"]
    fn autosave_saves_the_tab_that_armed_it() {
        let root = std::env::temp_dir().join(format!("pitex-autosave-tab-{}", std::process::id()));
        std::fs::create_dir_all(root.join("config")).unwrap();
        std::env::set_var("XDG_CONFIG_HOME", root.join("config"));
        adw::init().unwrap();
        let root = std::fs::canonicalize(&root).unwrap();
        let (a, b) = (root.join("a.tex"), root.join("b.tex"));
        std::fs::write(&a, "A on disk\n").unwrap();
        std::fs::write(&b, "B on disk\n").unwrap();
        let mut store =
            crate::settings::SettingsStore::new(crate::settings::Preferences::standard());
        store.set_auto_save(true);
        store.set_auto_save_delay(1);
        let (tx, _rx) = std::sync::mpsc::channel();
        let mut st = AppState::new(store, tx, "test".into());
        st.model.project_url = Some(root.clone());
        st.model.project_files = vec![a.clone(), b.clone()];
        let state = Rc::new(RefCell::new(st));
        STATE.with(|s| *s.borrow_mut() = Some(state.clone()));
        let open = |name: &str| {
            let file = project_core::ProjectFile {
                document_id: tex_domain::StableDocumentID::new(name.trim_end_matches(".tex"))
                    .unwrap(),
                path: tex_domain::NormalizedRelativePath::new(name).unwrap(),
            };
            let text = std::fs::read_to_string(root.join(name)).unwrap();
            let mut st = state.borrow_mut();
            let session = st.model.registry.open(&root, &file, text, None).unwrap();
            st.model.registered_sessions.push(session.clone());
            session
        };
        let activate = |name: &str, session: &DocumentSession| {
            let mut st = state.borrow_mut();
            st.model.active_document_url = Some(root.join(name));
            st.model.document_snapshot = Some(session.snapshot());
            st.active_session = Some(session.clone());
            // What every snapshot sync does, the activation's included.
            st.schedule_autosave();
        };
        let edit = |session: &DocumentSession, text: &str| {
            let revision = session.snapshot().revision;
            session
                .apply(DocumentMutation::ReplaceText(text.into()), revision)
                .unwrap();
        };
        let context = glib::MainContext::default();
        let drive = |d: Duration| {
            let until = std::time::Instant::now() + d;
            while std::time::Instant::now() < until {
                while context.pending() {
                    context.iteration(false);
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        let disk = |url: &Path| std::fs::read_to_string(url).unwrap();
        let (session_a, session_b) = (open("a.tex"), open("b.tex"));

        // Edit A, then activate clean B within the delay: A still saves.
        activate("a.tex", &session_a);
        edit(&session_a, "A DRAFT\n");
        activate("a.tex", &session_a);
        activate("b.tex", &session_b);
        drive(Duration::from_millis(2500));
        assert_eq!(
            disk(&a),
            "A DRAFT\n",
            "the tab that armed the autosave was not saved"
        );
        assert_eq!(disk(&b), "B on disk\n");
        assert_eq!(session_a.snapshot().save_state, DocumentSaveState::Clean);

        // A draft discarded (its tab closed without saving) before the
        // timer fires is not brought back.
        activate("a.tex", &session_a);
        edit(&session_a, "A DISCARDED\n");
        activate("a.tex", &session_a);
        activate("b.tex", &session_b);
        {
            let mut st = state.borrow_mut();
            st.model
                .registered_sessions
                .retain(|open| !open.same_session(&session_a));
            let _ = st.model.registry.close(&root, &session_a);
        }
        drive(Duration::from_millis(2500));
        assert_eq!(disk(&a), "A DRAFT\n", "a discarded draft was written");

        // A workspace closed and reopened before the timer fires.
        let session_a = open("a.tex");
        activate("a.tex", &session_a);
        edit(&session_a, "A OLD WORKSPACE\n");
        activate("a.tex", &session_a);
        activate("b.tex", &session_b);
        state.borrow_mut().workspace_epoch += 1;
        drive(Duration::from_millis(2500));
        assert_eq!(disk(&a), "A DRAFT\n", "a timer of a closed workspace wrote");
        assert_eq!(disk(&b), "B on disk\n");
        STATE.with(|s| s.borrow_mut().take());
        state.borrow_mut().shutdown_agent();
        let _ = std::fs::remove_dir_all(&root);
    }
}

#[cfg(test)]
mod bibliography_filter_tests {
    use super::*;

    #[test]
    #[ignore = "requires a GTK display (use xvfb-run)"]
    fn the_bibliography_filter_resets_when_the_project_changes_or_closes() {
        adw::init().unwrap();
        let (tx, _rx) = std::sync::mpsc::channel();
        let mut state = AppState::new(
            crate::settings::SettingsStore::new(crate::settings::Preferences::standard()),
            tx,
            "test".into(),
        );
        state.model.project_url = Some(std::env::temp_dir().join("pitex-filter-a"));
        state.refresh_sidebar();
        state.bibliography_filter = "knuth".into();
        state.refresh_sidebar();
        assert_eq!(state.bibliography_filter, "knuth", "a refresh in the same project keeps the filter");

        state.model.project_url = Some(std::env::temp_dir().join("pitex-filter-b"));
        state.refresh_sidebar();
        assert_eq!(state.bibliography_filter, "");

        state.bibliography_filter = "lamport".into();
        state.refresh_sidebar();
        state.model.project_url = None;
        state.refresh_sidebar();
        assert_eq!(state.bibliography_filter, "");
    }
}

#[cfg(test)]
mod find_highlight_tests {
    use super::*;

    #[test]
    fn search_match_is_a_translucent_fold_accent() {
        let prefs = crate::settings::Preferences::default();
        let mut appearance = AppearanceSettings::new(&prefs);
        appearance.theme = Theme::Dark;
        let xml = style_scheme_xml(&appearance, &prefs);
        assert!(
            xml.contains(r##"<style name="search-match" background="#rgba(255,144,47,0.28)"/>"##),
            "{xml}"
        );
        assert!(!xml.contains(r#"background="math""#), "{xml}");
        appearance.theme = Theme::Light;
        let xml = style_scheme_xml(&appearance, &prefs);
        assert!(
            xml.contains(r##"<style name="search-match" background="#rgba(3,102,214,0.28)"/>"##),
            "{xml}"
        );
    }
}

#[cfg(test)]
mod build_key_tests {
    use super::*;

    #[test]
    fn only_bare_shift_return_is_build() {
        let shift = gdk::ModifierType::SHIFT_MASK;
        assert!(shift_return_is_build(gdk::Key::Return, shift));
        assert!(shift_return_is_build(gdk::Key::KP_Enter, shift));
        assert!(shift_return_is_build(
            gdk::Key::Return,
            shift | gdk::ModifierType::LOCK_MASK,
        ));
        for extra in [
            gdk::ModifierType::CONTROL_MASK,
            gdk::ModifierType::ALT_MASK,
            gdk::ModifierType::SUPER_MASK,
            gdk::ModifierType::HYPER_MASK,
            gdk::ModifierType::META_MASK,
        ] {
            assert!(!shift_return_is_build(gdk::Key::Return, shift | extra));
        }
        assert!(!shift_return_is_build(gdk::Key::Return, gdk::ModifierType::empty()));
        assert!(!shift_return_is_build(gdk::Key::a, shift));
    }
}

#[cfg(test)]
mod editor_release_tests {
    use super::*;

    fn session(name: &str, text: &str) -> DocumentSession {
        let file = project_core::ProjectFile {
            document_id: tex_domain::StableDocumentID::new(name).unwrap(),
            path: tex_domain::NormalizedRelativePath::new(&format!("{name}.tex")).unwrap(),
        };
        DocumentSession::new(&file, text.to_string(), None)
    }

    /// A document switch replaces the editor; the old adapter, fold engine
    /// and buffer (text, one tag per token, undo history) must be freed.
    #[test]
    #[ignore = "requires a GTK display (use xvfb-run)"]
    fn replaced_editor_is_released() {
        adw::init().unwrap();
        let (tx, _rx) = std::sync::mpsc::channel();
        let state = Rc::new(RefCell::new(AppState::new(
            SettingsStore::new(Preferences::default()),
            tx,
            "test".into(),
        )));
        // The app parents each editor view into the scroller and swaps it
        // out on the next switch; do the same so the release path runs.
        UI.with(|ui| {
            *ui.editor_scroller.borrow_mut() = Some(gtk4::ScrolledWindow::new());
            *ui.minimap.borrow_mut() = Some(sourceview5::Map::new());
            *ui.search_count.borrow_mut() = Some(gtk4::Label::new(None));
            *ui.ghost_label.borrow_mut() = Some(gtk4::Label::new(None));
            *ui.editor_overlay.borrow_mut() = Some(gtk4::Overlay::new());
        });
        let text = "\\section{A}\nSome $x$ text {with} \\cmd tokens.\n".repeat(200);
        // A model snapshot makes `rehighlight` run, so the adapter holds a
        // real decoration snapshot like it does in the app.
        let first = session("first", &text);
        state.borrow_mut().model.document_snapshot = Some(first.snapshot());
        state.borrow_mut().attach_session(first);
        let (adapter, shared, fold, buffer, view) = {
            let st = state.borrow();
            let editor = st.editor.as_ref().unwrap();
            (
                Rc::downgrade(editor),
                editor.lifetime_probe(),
                Rc::downgrade(st.fold.as_ref().unwrap()),
                editor.buffer().downgrade(),
                editor.view().downgrade(),
            )
        };
        state.borrow_mut().attach_session(session("second", &text));
        let context = glib::MainContext::default();
        for _ in 0..50 {
            while context.pending() {
                context.iteration(false);
            }
        }
        assert!(adapter.upgrade().is_none(), "old editor adapter still alive");
        assert!(shared.upgrade().is_none(), "old editor state (text copies, decorations) still alive");
        assert!(fold.upgrade().is_none(), "old fold engine still alive");
        assert!(buffer.upgrade().is_none(), "old editor buffer still alive");
        assert!(view.upgrade().is_none(), "old editor view still alive");
    }
}

#[cfg(test)]
mod bibliography_insert_tests {
    use super::symbol_insert_tests::{drive_until, workspace};
    use super::*;

    /// The editor text after clicking BibTeX entry `b` in the sidebar with
    /// the caret at char `caret` of `text` and `packages` loaded.
    fn cite_from_sidebar(text: &str, caret: i32, packages: &[&str]) -> (String, String) {
        let (state, _column) = workspace(text);
        let editor = state.borrow().editor.as_ref().unwrap().clone();
        let buffer = editor.buffer().clone();
        buffer.place_cursor(&buffer.iter_at_offset(caret));
        {
            let mut st = state.borrow_mut();
            st.model.project_vocabulary.packages = packages.iter().map(|p| p.to_string()).collect();
            let range = language_core::SourceRange::new(0, 0).unwrap();
            let entry = language_core::BibTeXEntry::new("article".into(), "b".into(), range).unwrap();
            st.model.bibliography_items = vec![crate::model::BibliographyItem {
                entry,
                file: "refs.bib".into(),
                url: "/tmp/refs.bib".into(),
                line: 1,
            }];
            st.bibliography_action(0, false);
        }
        let cited = editor.text();
        buffer.undo();
        drive_until("undo reached the buffer", || editor.text() == text);
        (cited, editor.text())
    }

    /// GTK binds to the first thread that initialises it, so the cases run
    /// in one test.
    #[test]
    #[ignore = "requires a GTK display (use xvfb-run)"]
    fn sidebar_citation_joins_an_open_cite_group_and_follows_the_packages() {
        adw::init().unwrap();
        assert_eq!(cite_from_sidebar("See \\cite{a,}.", 12, &[]), ("See \\cite{a,b}.".into(), "See \\cite{a,}.".into()));
        assert_eq!(cite_from_sidebar("See \\cite{a}.", 11, &[]), ("See \\cite{a,b}.".into(), "See \\cite{a}.".into()));
        assert_eq!(cite_from_sidebar("See .", 4, &[]).0, "See \\cite{b}.");
        assert_eq!(cite_from_sidebar("See .", 4, &["natbib"]).0, "See \\citep{b}.");
        assert_eq!(cite_from_sidebar("See .", 4, &["natbib", "biblatex"]).0, "See \\autocite{b}.");
    }
}

#[cfg(test)]
mod todo_action_tests {
    use super::symbol_insert_tests::{drive_until, workspace};
    use super::*;

    fn descendant<T: IsA<gtk4::Widget>>(root: &gtk4::Widget, name: Option<&str>) -> Option<T> {
        if name.map_or(true, |n| root.widget_name() == n) {
            if let Ok(found) = root.clone().downcast::<T>() {
                return Some(found);
            }
            if name.is_some() {
                return descendant(root, None);
            }
        }
        let mut child = root.first_child();
        while let Some(widget) = child {
            if let Some(found) = descendant(&widget, name) {
                return Some(found);
            }
            child = widget.next_sibling();
        }
        None
    }

    /// The done checkbox the TODOs pane shows for row `index`.
    fn checkbox(index: usize) -> gtk4::CheckButton {
        let list = UI.with(|ui| ui.todo_list.borrow().clone()).expect("TODOs pane built");
        descendant(list.upcast_ref(), Some(&format!("todo-{index}"))).expect("todo row")
    }

    fn last_toast() -> String {
        LAST_TOAST.with(|t| t.take())
    }

    fn last_toast_peek() -> Option<String> {
        LAST_TOAST.with(|t| Some(t.borrow().clone()).filter(|s| !s.is_empty()))
    }

    /// GTK binds to the first thread that initialises it, so the cases run
    /// in one test.
    #[test]
    #[ignore = "requires a GTK display (use xvfb-run)"]
    fn todo_actions_that_do_not_land_restore_the_row_and_say_why() {
        adw::init().unwrap();
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("pitex-todo-actions-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let dir = std::fs::canonicalize(&dir).unwrap();
        let (main, chapter) = (dir.join("main.tex"), dir.join("ch.tex"));
        let text = "x\n\\section{A} % TODO: here\ny\n";
        std::fs::write(&main, text).unwrap();
        std::fs::write(&chapter, "% TODO: chapter\n").unwrap();
        let (state, _column) = workspace(text);
        let _sidebar = UI.with(|ui| build_sidebar(&state, ui));
        let refresh = || {
            let mut st = state.borrow_mut();
            st.model.refresh_structure();
            st.refresh_sidebar();
        };
        {
            let mut st = state.borrow_mut();
            st.model.project_url = Some(dir.clone());
            st.model.active_document_url = Some(main.clone());
            st.model.project_files = vec![main.clone(), chapter.clone()];
        }
        refresh();
        let unsaved = tr(state.borrow().language, "editor.unsaved");

        // A read-only chapter: the tick does not stick and the user is told.
        let mut permissions = std::fs::metadata(&chapter).unwrap().permissions();
        permissions.set_readonly(true);
        std::fs::set_permissions(&chapter, permissions.clone()).unwrap();
        checkbox(1).set_active(true);
        drive_until("read-only tick handled", || !checkbox(1).is_active());
        assert_eq!(last_toast(), tr1(state.borrow().language, "project.write_failed", "ch.tex"));
        assert_eq!(std::fs::read_to_string(&chapter).unwrap(), "% TODO: chapter\n");
        #[allow(clippy::permissions_set_readonly_false)]
        permissions.set_readonly(false);
        std::fs::set_permissions(&chapter, permissions).unwrap();

        // A background tab with unsaved edits refuses the write, visibly.
        let file = project_core::ProjectFile {
            document_id: tex_domain::StableDocumentID::new("ch").unwrap(),
            path: tex_domain::NormalizedRelativePath::new("ch.tex").unwrap(),
        };
        let session = DocumentSession::new(&file, "% TODO: chapter\n".into(), None);
        let revision = session.snapshot().revision;
        session
            .apply(document_session_core::DocumentMutation::ReplaceText("% TODO: chapter\ndraft\n".into()), revision)
            .unwrap();
        state.borrow_mut().model.registered_sessions.push(session);
        checkbox(1).set_active(true);
        drive_until("dirty tick handled", || !checkbox(1).is_active());
        assert_eq!(last_toast(), format!("ch.tex: {unsaved}"));
        assert_eq!(std::fs::read_to_string(&chapter).unwrap(), "% TODO: chapter\n");

        // A writable clean file takes the tick.
        state.borrow_mut().model.registered_sessions.retain(|s| s.path().raw_value() != "ch.tex");
        checkbox(1).set_active(true);
        drive_until("clean tick written", || std::fs::read_to_string(&chapter).unwrap() == "% DONE: chapter\n");
        assert!(checkbox(1).is_active());
        assert_eq!(last_toast(), "");

        // The file changed under the row: nothing is written, the row shows
        // the file again and the user is told.
        std::fs::write(&chapter, "% TODO: other\n").unwrap();
        checkbox(1).set_active(false);
        drive_until("stale untick handled", || last_toast_peek().is_some());
        let toast = last_toast();
        assert!(toast.contains("ch.tex"), "{toast}");
        assert_eq!(toast, tr1(state.borrow().language, "todos.stale", "ch.tex"));
        assert_eq!(std::fs::read_to_string(&chapter).unwrap(), "% TODO: other\n");
        assert_eq!(state.borrow().model.todo_items[1].text, "other");
        assert!(!checkbox(1).is_active());

        // The active document: Delete keeps the source before a trailing
        // comment, and Undo brings the line back.
        let editor = state.borrow().editor.as_ref().unwrap().clone();
        let item = state.borrow().model.todo_items[0].clone();
        state.borrow_mut().todo_edit_action(&item, TodoLineEdit::Delete);
        assert_eq!(editor.text(), "x\n\\section{A}\ny\n");
        editor.buffer().undo();
        drive_until("undo reached the buffer", || editor.text() == text);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod reference_import_tests {
    use super::symbol_insert_tests::{drive_until, workspace};
    use super::*;

    /// doi.org (DataCite) for 10.48550/arXiv.1706.03762, verbatim.
    const DATACITE: &str = "@misc{https://doi.org/10.48550/arxiv.1706.03762,\n  doi = {10.48550/ARXIV.1706.03762},\n  url = {https://arxiv.org/abs/1706.03762},\n  author = {Vaswani, Ashish and Shazeer, Noam and Parmar, Niki and Uszkoreit, Jakob and Jones, Llion and Gomez, Aidan N. and Kaiser, Lukasz and Polosukhin, Illia},\n  keywords = {Computation and Language (cs.CL), Machine Learning (cs.LG)},\n  title = {Attention Is All You Need},\n  publisher = {arXiv},\n  year = {2017},\n  copyright = {arXiv.org perpetual, non-exclusive license}\n}";

    struct Project {
        state: Rc<RefCell<AppState>>,
        dir: PathBuf,
        _widgets: (gtk4::Widget, gtk4::Widget),
    }

    impl Drop for Project {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    impl Project {
        /// `main.tex` (the editor, caret before the final `.`) beside an
        /// optional `refs.bib`, with the BibTeX pane built.
        fn new(tag: &str, preamble: &str, bib: Option<&str>) -> Self {
            let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
            let dir = std::env::temp_dir().join(format!("pitex-refimport-{tag}-{}-{nanos}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let dir = std::fs::canonicalize(&dir).unwrap();
            let text = format!("{preamble}\nSee .");
            std::fs::write(dir.join("main.tex"), &text).unwrap();
            if let Some(bib) = bib {
                std::fs::write(dir.join("refs.bib"), bib).unwrap();
            }
            let (state, column) = workspace(&text);
            let sidebar = UI.with(|ui| build_sidebar(&state, ui));
            state.borrow_mut().model.active_document_url = Some(dir.join("main.tex"));
            let buffer = state.borrow().editor.as_ref().unwrap().buffer().clone();
            buffer.place_cursor(&buffer.iter_at_offset(text.len() as i32 - 1));
            Project { state, dir, _widgets: (column, sidebar) }
        }

        fn editor_tail(&self) -> String {
            let text = self.state.borrow().editor.as_ref().unwrap().text();
            text.rsplit('\n').next().unwrap().to_string()
        }

        fn file(&self, name: &str) -> String {
            std::fs::read_to_string(self.dir.join(name)).unwrap_or_default()
        }

        fn lang(&self) -> &'static str {
            self.state.borrow().language
        }

        /// A Zotero pick answering a request made now.
        fn pick(&self, pick: ZoteroPick) {
            let origin = self.state.borrow().callback_origin();
            let resolved = self.state.borrow_mut().model.bibliography_import_inputs().map(
                |(main, linked, declared)| {
                    crate::bib_import::resolve_import_target(
                        &main,
                        &linked,
                        declared,
                        |_, _| crate::model::TexLibrary::Missing,
                    )
                },
            );
            self.state.borrow_mut().finish_zotero_pick(&origin, pick, resolved);
        }

        /// A reference lookup answering a request made now.
        fn fetched(
            &self,
            id: &ReferenceIdentifier,
            target: &(PathBuf, bool),
            response: Result<String, String>,
        ) {
            let origin = self.state.borrow().callback_origin();
            self.state
                .borrow_mut()
                .finish_reference_import(&origin, id, target, response);
        }
    }

    fn note() -> String {
        UI.with(|ui| {
            let note = ui.bib_note.borrow();
            let (row, label) = note.as_ref().expect("BibTeX pane built");
            if row.is_visible() { label.text().to_string() } else { String::new() }
        })
    }

    /// GTK binds to the first thread that initialises it, so the cases run
    /// in one test.
    #[test]
    #[ignore = "requires a GTK display (use xvfb-run)"]
    fn imports_append_to_the_project_bib_and_cite_at_the_caret() {
        adw::init().unwrap();
        a_zotero_pick_appends_new_entries_and_cites_every_key();
        a_fetched_reference_is_re_keyed_appended_and_cited();
        a_doi_already_in_the_bib_is_cited_without_a_request();
        without_a_linked_bib_references_bib_is_created_and_named();
        a_declared_bib_is_created_without_the_preamble_hint();
        failures_and_a_missing_tex_document_are_reported();
        a_second_zotero_command_waits_for_the_pending_pick();
        replies_for_another_document_or_workspace_are_dropped();
    }

    /// LW-11: a lookup or pick answers the document that asked. Once another
    /// tab is active, or the project was closed and reopened, the reply
    /// appends nothing, cites nothing and takes back only its own note.
    fn replies_for_another_document_or_workspace_are_dropped() {
        let project = Project::new(
            "origin",
            "\\addbibresource{refs.bib}",
            Some("@book{knuth1984, title = {TAOCP}}\n"),
        );
        let lang = project.lang();
        let id = ReferenceIdentifier::Arxiv("1706.03762".into());
        let target = (project.dir.join("refs.bib"), true);
        let picked = "@article{lamport1994,\n  title = {LaTeX}\n}\n";
        let bib = project.file("refs.bib");
        let editor_text = || project.state.borrow().editor.as_ref().unwrap().text();
        let in_a = project.state.borrow().callback_origin();
        let session_a = project.state.borrow().active_session.clone().unwrap();
        let show = |name: &str, session: &DocumentSession| {
            let mut st = project.state.borrow_mut();
            st.model.active_document_url = Some(project.dir.join(name));
            st.model.document_snapshot = Some(session.snapshot());
            st.attach_session(session.clone());
        };
        let new_session = |name: &str, text: &str| {
            let file = project_core::ProjectFile {
                document_id: tex_domain::StableDocumentID::new(name.trim_end_matches(".tex"))
                    .unwrap(),
                path: tex_domain::NormalizedRelativePath::new(name).unwrap(),
            };
            DocumentSession::new(&file, text.to_string(), None)
        };
        let late_replies = |expect_text: &str| {
            let st = &project.state;
            st.borrow()
                .set_bibliography_note(Some(&tr(lang, "bibimport.fetching")));
            st.borrow_mut()
                .finish_reference_import(&in_a, &id, &target, Ok(DATACITE.into()));
            assert_eq!(
                note(),
                "",
                "a dropped lookup takes back its own progress note"
            );
            st.borrow().set_bibliography_note(Some("newer note"));
            st.borrow_mut()
                .finish_reference_import(&in_a, &id, &target, Ok(DATACITE.into()));
            st.borrow_mut().zotero_pick_pending = true;
            st.borrow_mut()
                .finish_zotero_pick(&in_a, ZoteroPick::Picked(picked.into()), Some(target.clone()));
            assert!(
                !st.borrow().zotero_pick_pending,
                "a dropped pick still lets the next one start"
            );
            assert_eq!(
                note(),
                "newer note",
                "a dropped reply leaves another note alone"
            );
            assert_eq!(
                project.file("refs.bib"),
                bib,
                "a dropped reply appended to the .bib"
            );
            assert_eq!(
                editor_text(),
                expect_text,
                "a dropped reply cited in another document"
            );
        };

        // A → B: B is untouched, and so is A's .bib.
        show("b.tex", &new_session("b.tex", "B text."));
        late_replies("B text.");
        // A → A reopen: a new workspace and a new session for the same file.
        project.state.borrow_mut().workspace_epoch += 1;
        let reopened = new_session("main.tex", &session_a.snapshot().text);
        show("main.tex", &reopened);
        let a_text = editor_text();
        late_replies(&a_text);
        // The same document in the same workspace still takes its reply.
        let in_a = project.state.borrow().callback_origin();
        show("b.tex", &new_session("b.tex", "B text."));
        show("main.tex", &reopened);
        let buffer = project
            .state
            .borrow()
            .editor
            .as_ref()
            .unwrap()
            .buffer()
            .clone();
        buffer.place_cursor(&buffer.iter_at_offset(a_text.chars().count() as i32 - 1));
        project.state.borrow_mut().finish_reference_import(
            &in_a,
            &id,
            &target,
            Ok(DATACITE.into()),
        );
        assert_eq!(project.editor_tail(), "See \\cite{vaswani2017attention}.");
        assert_eq!(
            note(),
            trn(
                lang,
                "bibimport.added",
                &["vaswani2017attention", "refs.bib"]
            )
        );
    }

    fn a_zotero_pick_appends_new_entries_and_cites_every_key() {
        let project = Project::new("zotero", "\\addbibresource{refs.bib}", Some("@book{knuth1984, title = {TAOCP}}\n"));
        let picked = "@book{knuth1984,\n  title = {TAOCP}\n}\n\n@article{lamport1994,\n  title = {LaTeX}\n}\n";
        project.pick(ZoteroPick::Picked(picked.into()));
        assert_eq!(project.editor_tail(), "See \\cite{knuth1984,lamport1994}.");
        assert_eq!(
            project.file("refs.bib"),
            "@book{knuth1984, title = {TAOCP}}\n\n@article{lamport1994,\n  title = {LaTeX}\n}\n"
        );
        assert_eq!(note(), trn(project.lang(), "bibimport.zotero_added", &["2", "refs.bib"]));
        project.pick(ZoteroPick::Picked(String::new()));
        assert_eq!(project.editor_tail(), "See \\cite{knuth1984,lamport1994}.", "a cancelled pick changes nothing");
        assert_eq!(note(), "", "and leaves no note behind");
    }

    fn a_fetched_reference_is_re_keyed_appended_and_cited() {
        let project = Project::new("fetched", "\\bibliography{refs}", Some("@book{knuth1984, title = {TAOCP}}"));
        let id = ReferenceIdentifier::Arxiv("1706.03762".into());
        let target = project.state.borrow_mut().model.bibliography_import_target(|_, _| crate::model::TexLibrary::Missing).unwrap();
        assert_eq!(target, (project.dir.join("refs.bib"), true));
        project.fetched(&id, &target, Ok(DATACITE.into()));
        assert_eq!(project.editor_tail(), "See \\cite{vaswani2017attention}.");
        assert!(project.file("refs.bib").starts_with("@book{knuth1984, title = {TAOCP}}\n\n@misc{vaswani2017attention,\n"));
        assert_eq!(note(), trn(project.lang(), "bibimport.added", &["vaswani2017attention", "refs.bib"]));
        // The same lookup answered twice (two overlapping imports) adds one entry.
        project.fetched(&id, &target, Ok(DATACITE.into()));
        assert_eq!(project.file("refs.bib").matches("@misc{").count(), 1);
        assert_eq!(note(), "");
    }

    fn a_doi_already_in_the_bib_is_cited_without_a_request() {
        let bib = "@misc{vaswani,\n  doi = {10.48550/ARXIV.1706.03762}\n}\n";
        let project = Project::new("duplicate", "\\addbibresource{refs.bib}", Some(bib));
        project.state.borrow_mut().import_reference(ReferenceIdentifier::Arxiv("1706.03762".into()));
        assert_eq!(project.editor_tail(), "See \\cite{vaswani}.");
        assert_eq!(project.file("refs.bib"), bib);
        assert_eq!(note(), "");
    }

    fn without_a_linked_bib_references_bib_is_created_and_named() {
        let project = Project::new("created", "\\documentclass{article}", None);
        let id = ReferenceIdentifier::Arxiv("1706.03762".into());
        let target = project.state.borrow_mut().model.bibliography_import_target(|_, _| crate::model::TexLibrary::Missing).unwrap();
        assert_eq!(target, (project.dir.join("references.bib"), false));
        project.fetched(&id, &target, Ok(DATACITE.into()));
        assert!(project.file("references.bib").starts_with("@misc{vaswani2017attention,\n"));
        let lang = project.lang();
        assert_eq!(
            note(),
            format!(
                "{} {}",
                trn(lang, "bibimport.added", &["vaswani2017attention", "references.bib"]),
                trn(lang, "bibimport.created_bib", &["references.bib", "references.bib"])
            )
        );
    }

    fn a_declared_bib_is_created_without_the_preamble_hint() {
        let project = Project::new("declared", "\\addbibresource{refs.bib}", None);
        let id = ReferenceIdentifier::Arxiv("1706.03762".into());
        let target = project.state.borrow_mut().model.bibliography_import_target(|_, _| crate::model::TexLibrary::Missing).unwrap();
        assert_eq!(target, (project.dir.join("refs.bib"), true));
        project.fetched(&id, &target, Ok(DATACITE.into()));
        assert!(project.file("refs.bib").starts_with("@misc{vaswani2017attention,\n"));
        let lang = project.lang();
        assert_eq!(
            note(),
            format!(
                "{} {}",
                trn(lang, "bibimport.added", &["vaswani2017attention", "refs.bib"]),
                tr1(lang, "bibimport.created_declared_bib", "refs.bib")
            )
        );
    }

    /// Better BibTeX is not running here, so each pick reports back at once.
    fn a_second_zotero_command_waits_for_the_pending_pick() {
        let project = Project::new("pending", "\\addbibresource{refs.bib}", Some(""));
        let not_running = tr(project.lang(), "bibimport.zotero_not_running");
        let waiting = tr(project.lang(), "bibimport.zotero_waiting");
        project.state.borrow_mut().zotero_cite_action();
        assert_eq!(note(), waiting, "the picker may be behind other windows");
        project.state.borrow().set_bibliography_note(None);
        project.state.borrow_mut().zotero_cite_action();
        assert_eq!(note(), waiting, "a second command says why nothing new starts");
        assert!(project.state.borrow().zotero_pick_pending);
        drive_until("the pick reported back", || note() == not_running);
        project.state.borrow_mut().zotero_cite_action();
        assert_eq!(note(), waiting, "the next pick starts once the last one is done");
        drive_until("the next pick reported back", || note() == not_running);
    }

    fn failures_and_a_missing_tex_document_are_reported() {
        let project = Project::new("failures", "\\addbibresource{refs.bib}", Some(""));
        let lang = project.lang();
        project.pick(ZoteroPick::NotRunning);
        assert_eq!(note(), tr(lang, "bibimport.zotero_not_running"));
        let id = ReferenceIdentifier::Doi("10.1145/3292500.3330701".into());
        let target = (project.dir.join("refs.bib"), true);
        project.fetched(&id, &target, Err("curl: (6) Could not resolve host".into()));
        assert_eq!(note(), tr1(lang, "bibimport.failed", "curl: (6) Could not resolve host"));
        project.fetched(&id, &target, Ok("<html>DOI Not Found</html>".into()));
        assert_eq!(note(), tr1(lang, "bibimport.failed", "the response holds no reference"));
        assert_eq!((project.file("refs.bib"), project.editor_tail()), (String::new(), "See .".to_string()));
        project.state.borrow_mut().model.active_document_url = Some(target.0);
        project.state.borrow_mut().zotero_cite_action();
        assert_eq!(note(), tr(lang, "bibimport.no_tex"));
    }
}

#[cfg(test)]
mod symbol_insert_tests {
    use super::*;

    fn find_named(root: &gtk4::Widget, name: &str) -> Option<gtk4::Widget> {
        if root.widget_name() == name {
            return Some(root.clone());
        }
        let mut child = root.first_child();
        while let Some(widget) = child {
            if let Some(found) = find_named(&widget, name) {
                return Some(found);
            }
            child = widget.next_sibling();
        }
        None
    }

    fn first_button(root: &gtk4::Widget) -> Option<gtk4::Button> {
        if let Ok(button) = root.clone().downcast::<gtk4::Button>() {
            return Some(button);
        }
        let mut child = root.first_child();
        while let Some(widget) = child {
            if let Some(found) = first_button(&widget) {
                return Some(found);
            }
            child = widget.next_sibling();
        }
        None
    }

    pub(super) fn drive_until(label: &str, condition: impl Fn() -> bool) {
        let context = glib::MainContext::default();
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            while context.pending() {
                context.iteration(false);
            }
            if condition() {
                return;
            }
            assert!(std::time::Instant::now() < deadline, "timed out: {label}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// The real editor column with one open `.tex` session, like the app.
    pub(super) fn workspace(text: &str) -> (Rc<RefCell<AppState>>, gtk4::Widget) {
        let (tx, _rx) = std::sync::mpsc::channel();
        let state = Rc::new(RefCell::new(AppState::new(
            SettingsStore::new(Preferences::default()),
            tx,
            "test".into(),
        )));
        STATE.with(|s| *s.borrow_mut() = Some(state.clone()));
        let column = UI.with(|ui| build_editor_column(&state, ui));
        let file = project_core::ProjectFile {
            document_id: tex_domain::StableDocumentID::new("main").unwrap(),
            path: tex_domain::NormalizedRelativePath::new("main.tex").unwrap(),
        };
        let session = DocumentSession::new(&file, text.to_string(), None);
        {
            let mut st = state.borrow_mut();
            st.model.active_document_url = Some(std::path::PathBuf::from("/tmp/main.tex"));
            st.model.document_snapshot = Some(session.snapshot());
            st.attach_session(session);
        }
        (state, column)
    }

    fn snapshot_text(state: &Rc<RefCell<AppState>>) -> String {
        state.borrow().model.document_snapshot.as_ref().unwrap().text.to_string()
    }

    /// GTK binds to the first thread that initialises it, so the cases run
    /// in one test.
    #[test]
    #[ignore = "requires a GTK display (use xvfb-run)"]
    fn symbols_insert_at_caret() {
        adw::init().unwrap();
        symbol_click_inserts_at_caret();
        symbol_click_without_document_copies_command();
        insert_at_cursor_replaces_selection_as_one_undo_step();
        insert_at_cursor_refuses_without_an_editable_visible_editor();
        toggle_comment_refuses_a_hidden_or_read_only_editor();
        format_result_skips_a_hidden_editor();
        what_the_editor_inserts_breaks_lines_as_the_document_does();
    }

    /// R11W-11: Return, Wrap in Environment and Insert Table in a CRLF file.
    fn what_the_editor_inserts_breaks_lines_as_the_document_does() {
        let (state, _column) = workspace("one\r\ntwo");
        let editor = state.borrow().editor.as_ref().unwrap().clone();
        let buffer = editor.buffer().clone();
        let text = || editor.text().to_string();
        assert_eq!(document_line_break(buffer.upcast_ref()), "\r\n");
        buffer.place_cursor(&buffer.iter_at_offset(3));
        state.borrow_mut().insert_at_caret_action("\\begin{table}\n\\end{table}\n");
        assert_eq!(text(), "one\\begin{table}\r\n\\end{table}\r\n\r\ntwo");
        buffer.undo();
        buffer.select_range(&buffer.iter_at_offset(5), &buffer.iter_at_offset(8));
        state.borrow_mut().surround_action("\\[\n", "\n\\]");
        assert_eq!(text(), "one\r\n\\[\r\ntwo\r\n\\]");
        state.borrow_mut().surround_action("\\[\n", "\n\\]");
        assert_eq!(text(), "one\r\ntwo", "the same command takes them off again");

        // Only the newline a Return key announces is one the user typed.
        let typed = Rc::new(Cell::new(false));
        let source = sourceview5::Buffer::new(None);
        connect_newline_insert(source.upcast_ref(), typed.clone());
        let content = || source.text(&source.start_iter(), &source.end_iter(), true).to_string();
        source.set_text("a\r\nb");
        typed.set(true);
        source.insert_at_cursor("\n");
        assert_eq!(content(), "a\r\nb\r\n");
        assert_eq!(source.iter_at_mark(&source.get_insert()).offset(), 6);
        source.insert_at_cursor("\n");
        assert_eq!(content(), "a\r\nb\r\n\n", "a paste stays as it is");
        source.set_text("a\nb");
        typed.set(true);
        source.insert_at_cursor("\n");
        assert_eq!(content(), "a\nb\n");
    }

    /// A glyph click puts the command into the document at the caret, not
    /// only on the clipboard.
    fn symbol_click_inserts_at_caret() {
        let (state, column) = workspace("ab");
        let editor = state.borrow().editor.as_ref().unwrap().clone();
        let buffer = editor.buffer().clone();
        buffer.place_cursor(&buffer.iter_at_offset(1));
        let glyph = first_glyph(&column);
        let command = glyph.tooltip_text().expect("glyph tooltip is its command").to_string();
        glyph.emit_clicked();
        let expected = format!("a{command}b");
        drive_until("symbol insert reached the model", || snapshot_text(&state) == expected);
    }

    /// With no document showing, a glyph click copies the command instead.
    fn symbol_click_without_document_copies_command() {
        let (state, column) = workspace("ab");
        let editor = state.borrow().editor.as_ref().unwrap().clone();
        state.borrow_mut().model.document_snapshot = None;
        let glyph = first_glyph(&column);
        let command = glyph.tooltip_text().expect("glyph tooltip is its command").to_string();
        let clipboard = glyph.clipboard();
        clipboard.set_text("SENTINEL");
        glyph.emit_clicked();
        let copied = Rc::new(RefCell::new(None::<String>));
        {
            let copied = copied.clone();
            clipboard.read_text_async(None::<&gio::Cancellable>, move |text| {
                *copied.borrow_mut() = Some(text.ok().flatten().map(Into::into).unwrap_or_default());
            });
        }
        drive_until("clipboard read finished", || copied.borrow().is_some());
        assert_eq!(copied.borrow().as_deref(), Some(command.as_str()));
        assert_eq!(editor.text(), "ab");
    }

    fn first_glyph(column: &gtk4::Widget) -> gtk4::Button {
        let menu = find_named(column, concat!("pitex.toolbar", ".symbols"))
            .and_then(|w| w.downcast::<gtk4::MenuButton>().ok())
            .expect("symbols menu button");
        let palette = menu.popover().expect("symbols popover").upcast::<gtk4::Widget>();
        first_button(&find_named(&palette, concat!("pitex.symbols", ".palette")).unwrap()
            .last_child().unwrap())
            .expect("first glyph button")
    }

    fn insert_at_cursor_replaces_selection_as_one_undo_step() {
        let (state, _column) = workspace("x = y");
        let editor = state.borrow().editor.as_ref().unwrap().clone();
        let buffer = editor.buffer().clone();
        buffer.select_range(&buffer.iter_at_offset(2), &buffer.iter_at_offset(3));
        assert!(state.borrow_mut().insert_at_cursor_action("\\alpha"));
        drive_until("insert reached the model", || snapshot_text(&state) == "x \\alpha y");
        buffer.undo();
        drive_until("undo reached the model", || snapshot_text(&state) == "x = y");
    }

    fn insert_at_cursor_refuses_without_an_editable_visible_editor() {
        let (state, _column) = workspace("ab");
        let editor = state.borrow().editor.as_ref().unwrap().clone();
        editor.view().set_editable(false);
        assert!(!state.borrow_mut().insert_at_cursor_action("\\alpha"));
        editor.view().set_editable(true);
        // An open commit diff covers the editor: never edit a hidden document.
        state.borrow_mut().model.git_diff = Some(crate::model::GitDiff {
            id: 1,
            source: crate::model::GitDiffSource::WorkingTree { staged: false },
            file: None,
            sections: None,
            error: None,
        });
        assert!(!state.borrow_mut().insert_at_cursor_action("\\alpha"));
        state.borrow_mut().model.git_diff = None;
        state.borrow_mut().model.document_snapshot = None;
        assert!(!state.borrow_mut().insert_at_cursor_action("\\alpha"));
        assert_eq!(editor.text(), "ab");
    }

    /// R10L-04: a Format Document result does not replace a document a Git
    /// diff covers.
    fn format_result_skips_a_hidden_editor() {
        let (state, _column) = workspace("\\item a");
        let editor = state.borrow().editor.as_ref().unwrap().clone();
        let url = std::path::PathBuf::from("/tmp/main.tex");
        state.borrow_mut().model.git_diff = Some(crate::model::GitDiff {
            id: 1,
            source: crate::model::GitDiffSource::WorkingTree { staged: false },
            file: None,
            sections: None,
            error: None,
        });
        state.borrow_mut().apply_formatted(&url, "\\item a", "\t\\item a");
        assert_eq!(editor.text(), "\\item a");
        state.borrow_mut().model.git_diff = None;
        state.borrow_mut().apply_formatted(&url, "\\item a", "\t\\item a");
        assert_eq!(editor.text(), "\t\\item a");
    }

    /// R9L-03: Ctrl+/ is a window-wide shortcut; it must not comment out a
    /// line of a document a diff covers or a read-only view shows.
    fn toggle_comment_refuses_a_hidden_or_read_only_editor() {
        let (state, _column) = workspace("ab");
        let editor = state.borrow().editor.as_ref().unwrap().clone();
        state.borrow_mut().model.git_diff = Some(crate::model::GitDiff {
            id: 1,
            source: crate::model::GitDiffSource::WorkingTree { staged: false },
            file: None,
            sections: None,
            error: None,
        });
        state.borrow_mut().toggle_comment_action();
        assert_eq!(editor.text(), "ab");
        state.borrow_mut().model.git_diff = None;
        editor.view().set_editable(false);
        state.borrow_mut().toggle_comment_action();
        assert_eq!(editor.text(), "ab");
        editor.view().set_editable(true);
        state.borrow_mut().toggle_comment_action();
        assert_eq!(editor.text(), "%ab");
    }
}

#[cfg(all(test, unix))]
mod remote_save_lifecycle_tests {
    use super::*;
    use std::sync::Arc;

    fn drive_until(label: &str, condition: impl Fn() -> bool) {
        let context = glib::MainContext::default();
        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        loop {
            for _ in 0..100 {
                if !context.pending() {
                    break;
                }
                context.iteration(false);
            }
            if condition() {
                return;
            }
            assert!(std::time::Instant::now() < deadline, "timed out: {label}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn drive_for(duration: Duration) {
        let until = std::time::Instant::now() + duration;
        drive_until("GTK continued processing events", || {
            std::time::Instant::now() >= until
        });
    }

    fn edit(state: &Rc<RefCell<AppState>>, text: &str) -> String {
        let editor = state.borrow().editor.as_ref().unwrap().clone();
        let buffer = editor.buffer();
        buffer.begin_user_action();
        buffer.insert(&mut buffer.end_iter(), text);
        buffer.end_user_action();
        drive_until("editor mutation reached the model", || {
            state
                .borrow()
                .model
                .document_snapshot
                .as_ref()
                .is_some_and(|s| s.text.ends_with(text))
        });
        editor.text()
    }

    fn save() {
        let action = UI.with(|ui| ui.save_action.borrow().as_ref().unwrap().clone());
        assert!(action.is_enabled(), "the manual Save action is enabled");
        action.activate(None);
    }

    fn read(path: impl AsRef<std::path::Path>) -> String {
        std::fs::read_to_string(path).unwrap()
    }

    /// A device that is a folder here: the fake `ssh` runs each command with
    /// `/bin/sh` after `delay` seconds.
    fn local_device(root: &std::path::Path, name: &str, files: &[(&str, &str)], delay: f32) -> remote_core::RemoteMirror {
        let device = root.join(name);
        for (file, text) in files {
            std::fs::create_dir_all(device.join(file).parent().unwrap()).unwrap();
            std::fs::write(device.join(file), text).unwrap();
        }
        let ssh = root.join(format!("ssh-{name}"));
        crate::write_test_executable(
            &ssh,
            &format!("#!/bin/sh\nexport SHELL=/bin/sh HOME={0}\nfor a; do command=$a; done\nsleep {delay}\nexec /bin/sh -c \"$command\"\n", root.display()),
            0o700,
        );
        let connection = remote_core::SshConnection::new("lab", "unused.test", None, None, None);
        let mirror = remote_core::RemoteMirror::prepare(
            remote_core::RemoteProject::new(connection.clone(), device.to_str().unwrap()),
            &remote_core::RemoteMirror::default_store(),
        )
        .unwrap();
        let mut client = remote_core::SshClient::new(connection);
        client.ssh_executable = ssh;
        client.control_directory = None;
        remote_core::RemoteSync::install(mirror.clone(), client, Some(Arc::new(crate::remote::SharedGate)));
        mirror
    }

    fn open_mirror(state: &Rc<RefCell<AppState>>, mirror: &remote_core::RemoteMirror) {
        state.borrow_mut().open_selected(mirror.root());
        drive_until("SSH project opened", || {
            let st = state.borrow();
            matches!(st.model.phase, WorkspacePhase::Ready) && st.model.remote.is_some() && st.editor.is_some()
        });
        state.borrow_mut().store.settings.build.custom_shell_acknowledged = true;
    }

    fn idle(state: &Rc<RefCell<AppState>>) -> bool {
        let st = state.borrow();
        st.pending_remote_save.is_none() && st.queued_remote_save.is_none() && !st.model.is_building()
    }

    /// The whole window against a device that is a local folder.
    #[test]
    #[ignore = "requires a GTK display (use xvfb-run -a dbus-run-session)"]
    fn a_window_saves_builds_and_closes_ssh_projects() {
        let root = std::env::temp_dir().join(format!("pitex-ssh-window-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let root = std::fs::canonicalize(root).unwrap();
        for (name, directory) in [("XDG_CONFIG_HOME", "config"), ("XDG_DATA_HOME", "data"), ("XDG_CACHE_HOME", "cache"), ("PI_CODING_AGENT_DIR", "pi")] {
            std::fs::create_dir_all(root.join(directory)).unwrap();
            std::env::set_var(name, root.join(directory));
        }
        std::env::set_var("PI_AGENT_PATH", "/usr/bin/false");
        let mut preferences = SettingsStore::new(Preferences::standard());
        preferences.set_auto_install_updates(false);
        preferences.set_auto_save(false);
        preferences.set_live_compile_enabled(false);
        adw::init().unwrap();
        let app = adw::Application::builder().application_id("app.pitex.SshWindowTest").build();
        app.register(None::<&gio::Cancellable>).unwrap();
        build_window(&app, "ssh-window-test");
        let state = STATE.with(|slot| slot.borrow().as_ref().unwrap().clone());
        let window = UI.with(|ui| ui.window.borrow().as_ref().unwrap().clone());

        a_project_with_a_conflict_opens_with_the_banner(&state, &root);
        a_queued_save_builds_the_document_it_was_pressed_in(&state, &root);
        closing_during_a_build_frees_the_next_project(&state, &root);
        closing_before_the_reply_of_a_save_leaves_the_window_working(&state, &root);

        state.borrow_mut().shutdown_agent();
        window.close();
        drive_until("the window closes", || !window.is_visible());
        let _ = std::fs::remove_dir_all(&root);
    }

    fn a_project_with_a_conflict_opens_with_the_banner(state: &Rc<RefCell<AppState>>, root: &std::path::Path) {
        let mirror = local_device(root, "conflict", &[("main.tex", "one\n")], 0.0);
        open_mirror(state, &mirror);
        let banner = || UI.with(|ui| ui.remote_conflict_banner.borrow().as_ref().unwrap().is_visible());
        assert!(!banner());
        state.borrow_mut().close_action();
        drive_until("closed", || matches!(state.borrow().model.phase, WorkspacePhase::NoProject));
        // Edited here while offline, and there by somebody else.
        std::fs::write(mirror.root().join("main.tex"), "mine\n").unwrap();
        std::fs::write(root.join("conflict/main.tex"), "theirs\n").unwrap();
        open_mirror(state, &mirror);
        assert_eq!(state.borrow().model.remote.as_ref().unwrap().conflicts, ["main.tex"]);
        assert!(banner(), "the conflict can be settled from the window");
        state.borrow_mut().model.resolve_remote_conflict("main.tex".into(), false);
        drive_until("settled", || state.borrow().model.remote.as_ref().unwrap().conflicts.is_empty());
        state.borrow_mut().close_action();
        drive_until("closed again", || matches!(state.borrow().model.phase, WorkspacePhase::NoProject));
    }

    fn a_queued_save_builds_the_document_it_was_pressed_in(state: &Rc<RefCell<AppState>>, root: &std::path::Path) {
        let text = "\\documentclass{article}\n\\begin{document}\nx\n\\end{document}\n";
        let mirror = local_device(root, "papers", &[("paper.tex", text), ("slides.tex", text)], 0.0);
        let device = root.join("papers");
        open_mirror(state, &mirror);
        let show = |name: &str| {
            let url = mirror.root().join(name);
            state.borrow_mut().activate_document(url.clone());
            drive_until(name, || {
                let st = state.borrow();
                st.model.active_document_url.as_ref() == Some(&url) && !st.model.is_activating()
            });
        };
        state.borrow_mut().model.build_command_text =
            "echo {file} >> built.log; while [ ! -e go ]; do sleep 0.02; done; printf '%%PDF' > {filename}.pdf; cat {file} >> {filename}.pdf".into();
        show("paper.tex");
        edit(state, "% one\n");
        save();
        drive_until("the first build runs", || device.join("built.log").exists());
        edit(state, "% two\n");
        save();
        show("slides.tex");
        std::fs::write(device.join("go"), "").unwrap();
        drive_until("both builds end", || idle(state));
        assert_eq!(read(device.join("built.log")), "paper.tex\npaper.tex\n");
        assert!(read(device.join("paper.pdf")).contains("% two"));
        state.borrow_mut().close_action();
        drive_until("closed", || matches!(state.borrow().model.phase, WorkspacePhase::NoProject));
    }

    fn closing_during_a_build_frees_the_next_project(state: &Rc<RefCell<AppState>>, root: &std::path::Path) {
        let text = "\\documentclass{article}\n\\begin{document}\nx\n\\end{document}\n";
        let first = local_device(root, "long", &[("main.tex", text)], 0.0);
        let second = local_device(root, "next", &[("main.tex", text)], 0.0);
        open_mirror(state, &first);
        state.borrow_mut().model.build_command_text = ": > started; sleep 25".into();
        state.borrow_mut().start_build_action();
        drive_until("the build runs on the device", || root.join("long/started").exists());
        state.borrow_mut().close_action();
        drive_until("closed", || matches!(state.borrow().model.phase, WorkspacePhase::NoProject));
        open_mirror(state, &second);
        edit(state, "% saved at once\n");
        let pressed = std::time::Instant::now();
        state.borrow_mut().begin_remote_save(RemoteSaveAction::Save);
        drive_until("the save reaches the next device", || read(root.join("next/main.tex")).contains("% saved at once"));
        assert!(pressed.elapsed() < Duration::from_secs(10), "it waited for the closed project's build");
        drive_until("idle", || idle(state));
        state.borrow_mut().close_action();
        drive_until("closed again", || matches!(state.borrow().model.phase, WorkspacePhase::NoProject));
    }

    fn closing_before_the_reply_of_a_save_leaves_the_window_working(state: &Rc<RefCell<AppState>>, root: &std::path::Path) {
        let mirror = local_device(root, "reply", &[("notes.md", "one\n")], 0.3);
        let device = root.join("reply/notes.md");
        open_mirror(state, &mirror);
        // Nothing to upload: Close Project does not wait for the reply.
        state.borrow_mut().save_action();
        assert!(state.borrow().pending_remote_save.is_some());
        state.borrow_mut().close_action();
        assert!(matches!(state.borrow().model.phase, WorkspacePhase::NoProject));
        drive_for(Duration::from_secs(2));
        open_mirror(state, &mirror);
        edit(state, "two\n");
        save();
        drive_until("a save in the next project reaches the device", || read(&device).ends_with("two\n"));
        drive_until("idle", || idle(state));
        edit(state, "three\n");
        state.borrow_mut().close_action();
        drive_until("the project closes after its forced save", || matches!(state.borrow().model.phase, WorkspacePhase::NoProject));
        assert!(read(&device).ends_with("three\n"));
        assert!(UI.with(|ui| ui.window.borrow().as_ref().unwrap().is_sensitive()));
    }

    /// Run alone under Xvfb with PITEX_TEST_SSH_DESTINATION, _PORT, _KEY
    /// and _KNOWN_HOSTS pointing at a private localhost sshd. This uses
    /// real GTK actions, editor callbacks, timers and worker dispatch.
    #[test]
    #[ignore = "requires an isolated GTK display and private localhost SSH fixture"]
    fn ssh_save_and_close_wait_for_remote_sources() {
        let connection = remote_core::SshConnection::new(
            "lifecycle-test",
            std::env::var("PITEX_TEST_SSH_DESTINATION").expect("private SSH fixture destination"),
            None,
            std::env::var("PITEX_TEST_SSH_PORT")
                .ok()
                .and_then(|v| v.parse().ok()),
            std::env::var("PITEX_TEST_SSH_KEY").ok(),
        );
        let root = std::env::temp_dir().join(format!(
            "pitex-ssh-gtk-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let root = std::fs::canonicalize(root).unwrap();
        for (name, directory) in [
            ("XDG_CONFIG_HOME", "config"),
            ("XDG_DATA_HOME", "data"),
            ("XDG_CACHE_HOME", "cache"),
            ("XDG_RUNTIME_DIR", "run"),
            ("PI_CODING_AGENT_DIR", "pi"),
        ] {
            std::fs::create_dir_all(root.join(directory)).unwrap();
            std::env::set_var(name, root.join(directory));
        }
        // Keep startup's runtime check inside the fixture, without installing.
        let launcher = crate::agent::pi_paths::runtime_executable();
        std::fs::create_dir_all(launcher.parent().unwrap()).unwrap();
        crate::write_test_executable(&launcher, "#!/bin/sh\nexit 0\n", 0o700);
        std::fs::write(
            crate::agent::pi_paths::runtime_directory().join("package.json"),
            format!(
                r#"{{"name":"{}","version":"{}"}}"#,
                crate::agent::pi_installer::PACKAGE_NAME,
                crate::agent::pi_installer::DESIRED_VERSION
            ),
        )
        .unwrap();
        let mut preferences = SettingsStore::new(Preferences::standard());
        preferences.set_auto_install_updates(false);
        preferences.set_auto_save(true);
        preferences.set_auto_save_delay(1);
        preferences.set_live_compile_enabled(false);

        let device = root.join("device");
        std::fs::create_dir(&device).unwrap();
        let initial = "\\documentclass{article}\n\\begin{document}\nhello\n\\end{document}\n";
        std::fs::write(device.join("main.tex"), initial).unwrap();
        std::fs::write(device.join("chapter.tex"), "\\section{Chapter}\n").unwrap();
        std::fs::write(
            device.join("fixture.pdf"),
            include_bytes!("../../../../Fixtures/projects/startup-preview/main.pdf"),
        )
        .unwrap();
        let mirror = remote_core::RemoteMirror::prepare(
            remote_core::RemoteProject::new(connection.clone(), device.to_str().unwrap()),
            &remote_core::RemoteMirror::default_store(),
        )
        .unwrap();
        let mut client = remote_core::SshClient::new(connection);
        client.control_directory = None;
        client.extra_arguments.extend([
            "-o".into(),
            format!(
                "UserKnownHostsFile={}",
                std::env::var("PITEX_TEST_SSH_KNOWN_HOSTS").expect("private fixture known hosts")
            ),
        ]);
        // PITEX_TEST_SSH_SESSION=1: the Windows transport, persistent sessions.
        let sessions = std::env::var("PITEX_TEST_SSH_SESSION").is_ok_and(|value| value == "1");
        let client = if sessions { client.with_sessions() } else { client };
        remote_core::RemoteSync::install(
            mirror.clone(),
            client,
            Some(Arc::new(crate::remote::SharedGate)),
        );

        let finished = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let watchdog = finished.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(60));
            if !watchdog.load(std::sync::atomic::Ordering::Acquire) {
                eprintln!("SSH lifecycle test stopped processing GTK events");
                std::process::abort();
            }
        });
        adw::init().unwrap();
        let app = adw::Application::builder()
            .application_id("app.pitex.SshSaveLifecycleTest")
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        build_window(&app, "ssh-lifecycle-test");
        let state = STATE.with(|slot| slot.borrow().as_ref().unwrap().clone());
        let window = UI.with(|ui| ui.window.borrow().as_ref().unwrap().clone());
        state.borrow_mut().model.bottom_panel_visible = false;
        state.borrow_mut().open_selected(mirror.root());
        drive_until("SSH project opened", || {
            let st = state.borrow();
            matches!(st.model.phase, WorkspacePhase::Ready)
                && st.model.remote.is_some()
                && st.editor.is_some()
        });
        {
            let mut st = state.borrow_mut();
            st.store.settings.build.custom_shell_acknowledged = true;
            // Each pass waits on a separate gate, so the test can inspect
            // source bytes while that build is still running.
            st.model.build_command_text = "n=$(cat build-count 2>/dev/null || printf 0); n=$((n+1)); printf '%s' \"$n\" > build-count; cp main.tex build-before-$n.txt; : > build-started-$n; while [ ! -e build-go-$n ]; do sleep 0.01; done; cp main.tex build-after-$n.txt; cp fixture.pdf main.pdf".into();
        }

        let first = edit(&state, "% waiting for manual Save\n");
        assert!(AUTOSAVE_SOURCES.with(|sources| sources.borrow().is_empty()));
        drive_for(Duration::from_secs(2));
        assert_eq!(
            read(mirror.root().join("main.tex")),
            initial,
            "SSH Auto Save never persists the buffer"
        );
        assert_eq!(
            read(device.join("main.tex")),
            initial,
            "SSH Auto Save never uploads"
        );

        save();
        drive_until("first remote build started", || {
            device.join("build-started-1").exists()
        });
        assert!(state.borrow().model.is_building());
        assert_eq!(read(device.join("main.tex")), first);
        let second = edit(&state, "% queued manual Save\n");
        save();
        assert!(state.borrow().queued_remote_save.is_some());
        assert_eq!(
            read(device.join("main.tex")),
            first,
            "queued Save waits for the running build"
        );
        std::fs::write(device.join("build-go-1"), "go").unwrap();
        drive_until("queued Save starts its remote build", || {
            device.join("build-started-2").exists()
        });
        assert_eq!(
            read(device.join("build-after-1.txt")),
            first,
            "the first build sees one saved revision"
        );
        assert_eq!(read(device.join("main.tex")), second);
        std::fs::write(device.join("build-go-2"), "go").unwrap();
        drive_until("both explicit Saves finished", || {
            let st = state.borrow();
            st.pending_remote_save.is_none()
                && st.queued_remote_save.is_none()
                && !st.model.is_building()
        });

        // LX-24: Cancel Build while the build's upload (and a Save queued
        // behind it) is still running: the sources upload, no compiler starts.
        let cancelled = edit(&state, "% cancelled before the compiler\n");
        state.borrow_mut().start_build_action();
        save();
        assert!(matches!(state.borrow().pending_remote_save, Some(RemoteSaveAction::Build(_))));
        assert!(matches!(state.borrow().queued_remote_save, Some(RemoteSaveAction::Build(_))));
        let cancel = gio::prelude::ActionMapExt::lookup_action(&window, "cancelbuild").unwrap();
        assert!(cancel.is_enabled());
        cancel.activate(None);
        assert!(!state.borrow().model.is_building());
        drive_until("cancelled build's uploads finished", || {
            let st = state.borrow();
            st.pending_remote_save.is_none() && st.queued_remote_save.is_none()
        });
        drive_for(Duration::from_secs(2));
        assert_eq!(read(device.join("main.tex")), cancelled, "the sources still upload");
        assert!(!device.join("build-started-3").exists(), "a cancelled build started");
        assert!(!state.borrow().model.is_building());

        let chapter = mirror.root().join("chapter.tex");
        state.borrow_mut().activate_document(chapter.clone());
        drive_until("chapter tab activated", || {
            state.borrow().model.active_document_url.as_ref() == Some(&chapter)
        });
        let chapter_text = edit(&state, "% forced tab Save\n");
        state.borrow_mut().close_document(chapter.clone());
        assert!(
            state.borrow().model.open_documents.contains(&chapter),
            "tab waits for its forced Save"
        );
        drive_until("tab closes after upload", || {
            !state.borrow().model.open_documents.contains(&chapter)
        });
        assert_eq!(read(device.join("chapter.tex")), chapter_text);

        drive_until("main tab restored", || {
            state.borrow().model.active_document_url.as_ref()
                == Some(&mirror.root().join("main.tex"))
        });
        let project_text = edit(&state, "% forced project Save\n");
        state.borrow_mut().close_action();
        assert!(
            state.borrow().model.remote.is_some(),
            "project waits for its forced Save"
        );
        drive_until("project closes after upload", || {
            matches!(state.borrow().model.phase, WorkspacePhase::NoProject)
        });
        assert_eq!(read(device.join("main.tex")), project_text);
        assert!(window.is_visible());
        if sessions {
            // The device is this machine: closing the project ends its logins.
            let running = || {
                let found = std::process::Command::new("pgrep")
                    .args(["-f", "-c", r#"while read -r c i|mkfifo "\$d/f""#])
                    .output()
                    .unwrap();
                String::from_utf8_lossy(&found.stdout).trim().parse::<usize>().unwrap_or(0)
            };
            drive_until("closed project's sessions ended", || running() == 0);
        }

        state.borrow_mut().open_selected(mirror.root());
        drive_until("SSH project reopened", || {
            let st = state.borrow();
            matches!(st.model.phase, WorkspacePhase::Ready)
                && st.model.remote.is_some()
                && st.editor.is_some()
        });
        let main = mirror.root().join("main.tex");
        state.borrow_mut().close_document(main.clone());
        drive_until("last tab closes and releases its editor session", || {
            let st = state.borrow();
            st.model.document_snapshot.is_none() && st.active_session.is_none()
        });
        assert_eq!(state.borrow().editor_stack_child(), "empty", "the closed editor is hidden");
        state.borrow_mut().activate_document(main.clone());
        drive_until("main reopens in a fresh editor", || {
            let st = state.borrow();
            st.model.active_document_url.as_ref() == Some(&main)
                && st.editor.as_ref().is_some_and(|editor| editor.text() == project_text)
        });

        let window_text = edit(&state, "% forced window Save\n");
        let healthy_sync = state.borrow().model.remote.as_ref().unwrap().sync.clone();
        {
            let mut failed_client = healthy_sync.client.clone();
            failed_client.ssh_executable = PathBuf::from("/bin/false");
            state.borrow_mut().model.remote.as_mut().unwrap().sync =
                Arc::new(remote_core::RemoteSync::new(
                    mirror.clone(),
                    failed_client,
                    Some(Arc::new(crate::remote::SharedGate)),
                ));
        }
        window.close();
        assert!(
            window.is_visible(),
            "window remains open until upload completes"
        );
        drive_until("failed close restores the window", || {
            state.borrow().pending_remote_save.is_none() && window.is_sensitive()
        });
        assert!(window.is_visible() && state.borrow().model.remote.is_some());
        assert!(!state.borrow().allow_window_close);
        assert_eq!(
            state
                .borrow()
                .active_session
                .as_ref()
                .unwrap()
                .snapshot()
                .text,
            window_text
        );
        assert_eq!(
            read(mirror.root().join("main.tex")),
            window_text,
            "failed upload keeps the saved source locally"
        );
        assert_eq!(
            read(device.join("main.tex")),
            project_text,
            "failed upload leaves device bytes intact"
        );

        state.borrow_mut().model.remote.as_mut().unwrap().sync = healthy_sync;
        window.close();
        drive_until("window closes after successful forced Save", || {
            !window.is_visible()
        });
        assert!(state.borrow().model.remote.is_none());
        assert_eq!(read(device.join("main.tex")), window_text);
        assert_eq!(
            read(device.join("build-count")),
            "2",
            "close actions do not start background builds"
        );
        std::fs::remove_dir_all(root).unwrap();
        finished.store(true, std::sync::atomic::Ordering::Release);
    }

    /// Same private sshd variables as above: a fresh GTK window with an SSH
    /// project on a clean `main` checkout plus an untracked `notes.tex`,
    /// the Git pane showing and its first read applied. ControlMaster is
    /// off, so every ssh call is its own connection, as on Windows.
    fn open_ssh_git_project(name: &str) -> (Rc<RefCell<AppState>>, PathBuf, PathBuf) {
        let connection = remote_core::SshConnection::new(
            name,
            std::env::var("PITEX_TEST_SSH_DESTINATION").expect("private SSH fixture destination"),
            None,
            std::env::var("PITEX_TEST_SSH_PORT").ok().and_then(|v| v.parse().ok()),
            std::env::var("PITEX_TEST_SSH_KEY").ok(),
        );
        let root = std::env::temp_dir().join(format!("pitex-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let root = std::fs::canonicalize(root).unwrap();
        for (name, directory) in [("XDG_CONFIG_HOME", "config"), ("XDG_DATA_HOME", "data"),
            ("XDG_CACHE_HOME", "cache"), ("XDG_RUNTIME_DIR", "run"), ("PI_CODING_AGENT_DIR", "pi")] {
            std::fs::create_dir_all(root.join(directory)).unwrap();
            std::env::set_var(name, root.join(directory));
        }
        let launcher = crate::agent::pi_paths::runtime_executable();
        std::fs::create_dir_all(launcher.parent().unwrap()).unwrap();
        crate::write_test_executable(&launcher, "#!/bin/sh\nexit 0\n", 0o700);
        let device = root.join("device");
        std::fs::create_dir(&device).unwrap();
        std::fs::write(device.join("main.tex"),
            "\\documentclass{article}\n\\begin{document}\nhello\n\\end{document}\n").unwrap();
        let git = |args: &[&str]| assert!(std::process::Command::new("git").args(args)
            .current_dir(&device).status().unwrap().success());
        git(&["init", "-q", "--initial-branch=main"]);
        git(&["-c", "user.name=Poll", "-c", "user.email=poll@example.invalid", "add", "main.tex"]);
        git(&["-c", "user.name=Poll", "-c", "user.email=poll@example.invalid", "commit", "-qm", "initial"]);
        std::fs::write(device.join("notes.tex"), "% untracked\n").unwrap();
        let mirror = remote_core::RemoteMirror::prepare(
            remote_core::RemoteProject::new(connection.clone(), device.to_str().unwrap()),
            &remote_core::RemoteMirror::default_store(),
        ).unwrap();
        let mut client = remote_core::SshClient::new(connection);
        client.control_directory = None;
        client.extra_arguments.extend(["-o".into(), format!("UserKnownHostsFile={}",
            std::env::var("PITEX_TEST_SSH_KNOWN_HOSTS").expect("private fixture known hosts"))]);
        remote_core::RemoteSync::install(mirror.clone(), client, Some(Arc::new(crate::remote::SharedGate)));

        adw::init().unwrap();
        let app = adw::Application::builder().application_id(format!("app.pitex.{}", name.replace('-', ""))).build();
        app.register(None::<&gio::Cancellable>).unwrap();
        build_window(&app, name);
        let state = STATE.with(|slot| slot.borrow().as_ref().unwrap().clone());
        state.borrow_mut().open_selected(mirror.root());
        drive_until("SSH project opened", || {
            let st = state.borrow();
            matches!(st.model.phase, WorkspacePhase::Ready) && st.model.remote.is_some() && st.editor.is_some()
        });
        {
            let mut s = state.borrow_mut();
            s.model.console_section = ConsoleSection::Git;
            s.model.bottom_panel_visible = true;
            s.refresh_console_visibility();
            s.refresh_git();
        }
        drive_until("Git pane read the device repository", || {
            state.borrow().model.git_status.as_ref().is_some_and(|status| status.branch == "main")
        });
        (state, root, mirror.root())
    }

    /// The pane polls an SSH project only every 32 s, so a manual Save must
    /// refresh it once the upload lands, as the Mac app does.
    #[test]
    #[ignore = "requires an isolated GTK display and private localhost SSH fixture"]
    fn ssh_save_refreshes_the_git_pane() {
        let (state, root, mirror) = open_ssh_git_project("ssh-git-save-test");
        let main_changed = || state.borrow().model.git_status.as_ref()
            .is_some_and(|status| status.unstaged.iter().any(|change| change.path == "main.tex"));
        assert!(!main_changed(), "main.tex starts clean");
        edit(&state, "% saved over SSH\n");
        save();
        drive_until("Save uploaded main.tex", || state.borrow().pending_remote_save.is_none()
            && read(root.join("device/main.tex")) == read(mirror.join("main.tex")));
        // Well inside the 32 s poll: only a Save-driven refresh can land here.
        drive_until("Git pane shows the saved edit", main_changed);
        let _ = std::fs::remove_dir_all(root);
    }

    /// Measurement harness: opens an SSH Git project with the Git pane
    /// showing and idles for 64 s between
    /// `/bin/true GITPOLL_START` and `GITPOLL_END` execs, so
    /// `strace -f -e trace=execve` can count the ssh calls the timer makes.
    /// PITEX_GIT_POLL_SHOT saves a root-window screenshot at the end.
    #[test]
    #[ignore = "requires an isolated GTK display and private localhost SSH fixture"]
    fn ssh_git_pane_idle_poll() {
        let (state, root, _) = open_ssh_git_project("ssh-git-poll-test");
        drive_for(Duration::from_secs(2));
        let mark = |label: &str| { std::process::Command::new("/bin/true").arg(label).status().unwrap(); };
        mark("GITPOLL_START");
        for _ in 0..8 { drive_for(Duration::from_secs(8)); }
        mark("GITPOLL_END");
        let status = state.borrow().model.git_status.clone().unwrap();
        eprintln!("GITPOLL branch={} changes={} error={:?}", status.branch, status.unstaged.len(),
            state.borrow().model.git_error);
        if let Ok(shot) = std::env::var("PITEX_GIT_POLL_SHOT") {
            std::process::Command::new("import").args(["-window", "root", &shot]).status().unwrap();
        }
        let _ = std::fs::remove_dir_all(root);
    }
}

#[cfg(test)]
mod tool_card_tests {
    use super::*;
    use crate::agent::{AgentTranscriptEntry, ToolDetail, TranscriptRole, TranscriptStatus};

    /// pi's own provider: an untyped card shows its command while running
    /// and stays open when an output update rebuilds the row.
    #[test]
    #[ignore = "requires a GTK display (use xvfb-run)"]
    fn untyped_card_shows_its_command_and_stays_open_across_updates() {
        gtk4::init().unwrap();
        let mut entry = AgentTranscriptEntry {
            role: TranscriptRole::Tool,
            title: "bash".into(),
            text: String::new(),
            detail: "latexmk main.tex".into(),
            status: TranscriptStatus::Running,
            tool: Some(ToolDetail { call_id: "p1".into(), kind: "other".into(), ..Default::default() }),
            images: Vec::new(),
            meta: crate::agent::EntryMeta::None,
        };
        let card = transcript_row(&entry, 13.0, None, &Default::default(), None).downcast::<gtk4::Expander>().unwrap();
        let header = card.label_widget().unwrap();
        let mut texts = Vec::new();
        let mut child = header.first_child();
        while let Some(widget) = child {
            if let Some(label) = widget.downcast_ref::<gtk4::Label>() {
                texts.push(label.text().to_string());
            }
            child = widget.next_sibling();
        }
        assert_eq!(texts, ["bash", "latexmk main.tex"]);
        card.set_expanded(true);
        entry.detail = "Latexmk: done".into();
        let rebuilt = transcript_row(&entry, 13.0, None, &Default::default(), None).downcast::<gtk4::Expander>().unwrap();
        assert!(rebuilt.is_expanded());
    }
}

#[cfg(test)]
mod approval_card_tests {
    use super::*;
    use crate::agent::{AgentApprovalRequest, ApprovalQuestion};

    fn walk(widget: &gtk4::Widget, out: &mut Vec<gtk4::Widget>) {
        out.push(widget.clone());
        let mut child = widget.first_child();
        while let Some(next) = child {
            walk(&next, out);
            child = next.next_sibling();
        }
    }

    fn widgets(card: &gtk4::Widget) -> Vec<gtk4::Widget> {
        let mut out = Vec::new();
        walk(card, &mut out);
        out
    }

    /// One test: GTK may be initialized from one thread only per process.
    #[test]
    #[ignore = "requires a GTK display (use xvfb-run)"]
    fn approval_cards_render_and_gate_submit() {
        gtk4::init().unwrap();
        question_card_submits_only_when_every_question_is_answered();
        plan_and_edit_cards_show_their_content_and_buttons();
        a_long_command_scrolls_and_leaves_the_buttons_in_view();
    }

    /// R11M-04: the bridge sends the whole command, so the end of a long one is on the card.
    fn a_long_command_scrolls_and_leaves_the_buttons_in_view() {
        let command = format!("cat > notes.txt <<'EOF'\n{}EOF\nrm -rf chapters", "one more line\n".repeat(1000));
        let card = approval_card(
            &AgentApprovalRequest::decode(
                serde_json::json!({"id": "s", "kind": "command", "title": "Run a command",
                    "toolDetail": {"kind": "shell", "command": command}})
                .as_object()
                .unwrap(),
            ),
            13.0,
            None,
            &Default::default(),
        );
        let all = widgets(&card);
        let label = all.iter().filter_map(|w| w.clone().downcast::<gtk4::Label>().ok()).find(|l| l.text().starts_with("$ cat")).unwrap();
        assert!(label.text().ends_with("rm -rf chapters"));
        assert!(all.iter().any(|w| w.widget_name() == "pitex.assistant.approve"));
        let (_, natural, _, _) = card.measure(gtk4::Orientation::Vertical, 400);
        assert!(natural < 400, "the card is {natural} px tall");
    }

    /// Submit stays off until every question has an answer; "Other" counts once text is typed.
    fn question_card_submits_only_when_every_question_is_answered() {
        let question = |id: &str, multi: bool| ApprovalQuestion {
            id: id.into(),
            header: "Engine".into(),
            question: format!("Question {id}?"),
            options: vec![("pdfLaTeX".into(), "Fast".into()), ("LuaLaTeX".into(), String::new())],
            multi_select: multi,
            allow_other: true,
        };
        let pending = AgentApprovalRequest {
            id: "q".into(),
            kind: "question".into(),
            questions: vec![question("0", false), question("1", true)],
            ..Default::default()
        };
        let card = approval_card(&pending, 13.0, None, &Default::default());
        let all = widgets(&card);
        let submit = all.iter().find(|w| w.widget_name() == "pitex.assistant.question.submit").unwrap();
        let checks: Vec<gtk4::CheckButton> = all.iter().filter_map(|w| w.clone().downcast::<gtk4::CheckButton>().ok()).collect();
        assert_eq!(checks.len(), 6, "two options and Other per question");
        let entries: Vec<gtk4::Entry> = all.iter().filter_map(|w| w.clone().downcast::<gtk4::Entry>().ok()).collect();
        assert!(!submit.is_sensitive());
        checks[1].set_active(true);
        assert!(!submit.is_sensitive(), "the second question is still open");
        entries[1].set_text("XeLaTeX");
        assert!(checks[5].is_active(), "typing picks Other");
        assert!(submit.is_sensitive());
        // Single choice is a radio group.
        checks[0].set_active(true);
        assert!(!checks[1].is_active());
    }

    fn plan_and_edit_cards_show_their_content_and_buttons() {
        let plan = AgentApprovalRequest::decode(
            serde_json::json!({"id": "p", "kind": "plan", "title": "Review", "plan": "## Steps\n1. Edit intro",
                "actions": [{"id": "approve_plan", "label": "x", "behavior": "allow", "variant": "primary"},
                            {"id": "approve_plan_accept_edits", "label": "x", "behavior": "allow"},
                            {"id": "keep_planning", "label": "x", "behavior": "deny"}]})
            .as_object()
            .unwrap(),
        );
        let all = widgets(&approval_card(&plan, 13.0, None, &Default::default()));
        let buttons: Vec<String> = all
            .iter()
            .filter_map(|w| w.clone().downcast::<gtk4::Button>().ok())
            .filter(|b| b.widget_name().starts_with("pitex.assistant.action."))
            .filter_map(|b| b.label().map(|l| l.to_string()))
            .collect();
        assert_eq!(buttons, ["Approve plan", "Approve and accept edits", "Keep planning"]);
        assert!(all.iter().any(|w| w.widget_name() == "pitex.assistant.plan.feedback"));
        let edit = AgentApprovalRequest::decode(
            serde_json::json!({"id": "e", "kind": "file", "title": "Edit files", "detail": "a.tex",
                "toolDetail": {"kind": "edit", "path": "a.tex", "diff": "@@ -1 +1 @@\n-old\n+new"}})
            .as_object()
            .unwrap(),
        );
        let all = widgets(&approval_card(&edit, 13.0, None, &Default::default()));
        let texts: Vec<String> = all.iter().filter_map(|w| w.clone().downcast::<gtk4::Label>().ok()).map(|l| l.text().to_string()).collect();
        assert!(texts.contains(&"-old".to_string()) && texts.contains(&"+new".to_string()), "{texts:?}");
        assert!(all.iter().any(|w| w.widget_name() == "pitex.assistant.approve"));
        assert!(all.iter().any(|w| w.widget_name() == "pitex.assistant.alwaysAllow"));
    }
}

#[cfg(test)]
mod remote_save_queue_tests {
    use super::RemoteSaveAction;

    /// Build, then Save on notes.md while the Build still uploads: the
    /// queued Save must not drop the Build the user asked for.
    #[test]
    fn a_queued_save_keeps_a_build_that_has_not_run() {
        let paper = Some(std::path::PathBuf::from("/p/paper.tex"));
        let waiting = Some(RemoteSaveAction::Build(paper.clone()));
        assert!(matches!(RemoteSaveAction::Save.queue_over(waiting), RemoteSaveAction::Build(source) if source == paper));
        assert!(matches!(RemoteSaveAction::Save.queue_over(None), RemoteSaveAction::Save));
        assert!(matches!(RemoteSaveAction::CloseProject.queue_over(Some(RemoteSaveAction::Build(None))), RemoteSaveAction::CloseProject));
    }
}

#[cfg(test)]
mod issue_navigation_tests {
    use super::*;

    fn drive_until(label: &str, condition: impl Fn() -> bool) {
        let context = glib::MainContext::default();
        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        while !condition() {
            assert!(std::time::Instant::now() < deadline, "timed out: {label}");
            while context.pending() {
                context.iteration(false);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Build and static issues in the active document get gutter marks on
    /// their lines; Next/Previous Issue walk the combined list from the
    /// caret, across files, wrapping around.
    #[test]
    #[ignore = "requires a GTK display (use xvfb-run)"]
    fn issue_marks_and_next_issue_follow_the_issue_list() {
        let root = std::env::temp_dir().join(format!("pitex-issue-nav-{}", std::process::id()));
        for (name, directory) in [
            ("XDG_CONFIG_HOME", "config"),
            ("XDG_CACHE_HOME", "cache"),
            ("XDG_DATA_HOME", "data"),
            ("PI_CODING_AGENT_DIR", "pi"),
        ] {
            std::fs::create_dir_all(root.join(directory)).unwrap();
            std::env::set_var(name, root.join(directory));
        }
        std::env::set_var("PI_AGENT_PATH", "/usr/bin/false");
        let project = root.join("project");
        std::fs::create_dir_all(project.join("chapters")).unwrap();
        let main = project.join("main.tex");
        std::fs::write(
            &main,
            "\\documentclass{article}\n\\begin{document}\nIntro \\ref{alpha}.\n\\input{chapters/a}\n\\end{document}\n",
        )
        .unwrap();
        std::fs::write(project.join("chapters/a.tex"), "\\section{A}\nSee \\ref{beta}.\n").unwrap();

        adw::init().unwrap();
        let app = adw::Application::builder().application_id("app.pitex.IssueNavigation").build();
        app.register(None::<&gio::Cancellable>).unwrap();
        build_window(&app, "issue-navigation-test");
        let state = STATE.with(|slot| slot.borrow().as_ref().unwrap().clone());
        state.borrow_mut().open_selected(main);
        drive_until("project opens with both undefined references", || {
            let s = state.borrow();
            matches!(s.model.phase, WorkspacePhase::Ready) && s.editor.is_some() && s.model.static_issues.len() == 2
        });
        // An external edit to the unopened chapter reaches the outline.
        std::fs::write(project.join("chapters/a.tex"), "\\section{A}\nSee \\ref{beta}.\n\\section{B}\n").unwrap();
        drive_until("the watcher re-indexes the unopened chapter", || {
            state.borrow().model.outline_items.iter().any(|item| item.title == "B")
        });
        {
            let mut s = state.borrow_mut();
            s.model.build_issues = vec![build_core::BuildIssueRecord {
                sequence: 1,
                severity: build_core::BuildIssueSeverity::Error,
                message: "Undefined control sequence.".into(),
                file: Some("main.tex".into()),
                line: Some(1),
                column: None,
            }];
            s.refresh_issues();
        }
        let rows = UI.with(|ui| ui.issues_list.borrow().as_ref().map(|list| list.n_items() as usize));
        assert_eq!(rows, Some(state.borrow().filtered_issues().len()), "one issue row per issue");

        let editor = || state.borrow().editor.as_ref().unwrap().clone();
        let marks = |line: i32, category: Option<&str>| editor().buffer().source_marks_at_line(line, category);
        assert_eq!(marks(0, Some("pitex.issue.error")).len(), 1);
        let warning = marks(2, Some("pitex.issue.warning"));
        assert_eq!(warning.len(), 1);
        let line_count = editor().buffer().line_count();
        assert_eq!((0..line_count).map(|line| marks(line, None).len()).sum::<usize>(), 2, "only main.tex issues are marked");
        let attributes = editor().view().mark_attributes("pitex.issue.warning", 0).unwrap();
        assert!(attributes.tooltip_text(&warning[0]).contains("alpha"));
        // The underline covers the `\ref` key of a column issue and the whole
        // line of one without a column.
        let tagged = |name: &str| {
            let buffer = editor().buffer().clone();
            let tag = buffer.tag_table().lookup(name).unwrap();
            let mut at = buffer.start_iter();
            let mut ranges = Vec::new();
            loop {
                if at.starts_tag(Some(&tag)) {
                    let mut end = at;
                    end.forward_to_tag_toggle(Some(&tag));
                    ranges.push(buffer.text(&at, &end, false).to_string());
                    at = end;
                } else if !at.forward_to_tag_toggle(Some(&tag)) {
                    break;
                }
            }
            ranges
        };
        assert_eq!(tagged("pitex-issue-warning"), ["\\ref{alpha}"]);
        assert_eq!(tagged("pitex-issue-error"), ["\\documentclass{article}"]);

        let window = UI.with(|ui| ui.window.borrow().as_ref().unwrap().clone());
        let caret = || {
            let buffer = editor().buffer().clone();
            let at = buffer.iter_at_mark(&buffer.get_insert());
            let file = state.borrow().model.document_snapshot.as_ref().unwrap().path.raw_value().to_string();
            (file, at.line(), at.line_offset())
        };
        let step = |action: &str, file: &str, line: i32, column: i32| {
            WidgetExt::activate_action(&window, action, None).unwrap();
            drive_until(&format!("{action} reaches {file}:{line}:{column}"), || {
                caret() == (file.to_string(), line, column)
            });
        };
        editor().buffer().place_cursor(&editor().buffer().start_iter());
        step("win.nextissue", "main.tex", 2, 6);
        step("win.nextissue", "chapters/a.tex", 1, 4);
        assert_eq!(marks(1, Some("pitex.issue.warning")).len(), 1, "the activated chapter shows its issue");
        step("win.nextissue", "main.tex", 0, 0);
        step("win.previousissue", "chapters/a.tex", 1, 4);

        // Build issues for main and the chapter ahead of the static ones list
        // main, chapter, main, chapter: each file still hands over to the
        // other, so every issue is reached before one repeats.
        {
            let mut s = state.borrow_mut();
            let issue = |file: &str| build_core::BuildIssueRecord {
                sequence: 1,
                severity: build_core::BuildIssueSeverity::Error,
                message: "Undefined control sequence.".into(),
                file: Some(file.into()),
                line: Some(1),
                column: None,
            };
            s.model.build_issues = vec![issue("main.tex"), issue("chapters/a.tex")];
            s.refresh_issues();
        }
        step("win.nextissue", "main.tex", 0, 0);
        step("win.nextissue", "main.tex", 2, 6);
        step("win.nextissue", "chapters/a.tex", 0, 0);
        step("win.nextissue", "chapters/a.tex", 1, 4);
        step("win.previousissue", "chapters/a.tex", 0, 0);
        step("win.previousissue", "main.tex", 2, 6);

        // A 1-based column from TeX/latexmk build output lands the caret and
        // error underline on the exact token (1-based column 7 = 0-based 6).
        {
            let mut parser = build_core::BuildLogParser::new(&project);
            let mut parsed = parser.consume(
                "main.tex:3:7: Undefined control sequence.\n",
                build_core::BuildLogChannel::StandardOutput,
            );
            parsed.extend(parser.finish());
            let mut s = state.borrow_mut();
            s.model.build_issues = parsed;
            s.refresh_issues();
            s.jump_to_issue(0);
        }
        drive_until("parsed 1-based build issue lands caret on \\ref{alpha}", || {
            caret() == ("main.tex".to_string(), 2, 6)
        });
        assert_eq!(tagged("pitex-issue-error"), ["\\ref{alpha}"]);

        // Typing moves the caret without a `mark-set`: line commands still
        // act on the line the caret is on now.
        editor().buffer().insert_interactive_at_cursor("typed\nnext ", true);
        drive_until("the typed text settles", || !glib::MainContext::default().pending());
        state.borrow_mut().toggle_comment_action();
        let buffer = editor().buffer().clone();
        let text = buffer.text(&buffer.start_iter(), &buffer.end_iter(), true).to_string();
        assert_eq!(text.lines().nth(2), Some("Intro typed"), "{text}");
        assert_eq!(text.lines().nth(3), Some("%next \\ref{alpha}."), "{text}");

        state.borrow_mut().shutdown_agent();
        window.close();
        let _ = std::fs::remove_dir_all(&root);
    }
}

#[cfg(all(test, target_os = "linux"))]
mod navigation_tests {
    use super::*;

    pub(super) fn drive_until(label: &str, condition: impl Fn() -> bool) {
        let context = glib::MainContext::default();
        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        while !condition() {
            assert!(std::time::Instant::now() < deadline, "timed out: {label}");
            while context.pending() {
                context.iteration(false);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn descendant<T: IsA<gtk4::Widget>>(root: &gtk4::Widget) -> Option<T> {
        if let Ok(found) = root.clone().downcast::<T>() {
            return Some(found);
        }
        let mut child = root.first_child();
        while let Some(widget) = child {
            if let Some(found) = descendant::<T>(&widget) {
                return Some(found);
            }
            child = widget.next_sibling();
        }
        None
    }

    /// The picker popover open on the editor.
    fn picker() -> Option<gtk4::Popover> {
        let stack = UI.with(|ui| ui.editor_stack.borrow().clone())?;
        let mut child = stack.first_child();
        while let Some(widget) = child {
            if let Some(popover) = widget.downcast_ref::<gtk4::Popover>().filter(|p| p.is_visible()) {
                return Some(popover.clone());
            }
            child = widget.next_sibling();
        }
        None
    }

    /// Types `query` into the open picker and presses Enter at once, as a
    /// fast typist does; the list must already show its `rows` rows.
    fn pick(query: &str, rows: u32) {
        drive_until("the picker opens", || picker().is_some());
        let popover = picker().unwrap();
        let search = descendant::<gtk4::SearchEntry>(popover.upcast_ref()).unwrap();
        let list = descendant::<gtk4::ListView>(popover.upcast_ref()).unwrap();
        search.set_text(query);
        assert_eq!(list.model().map(|m| m.n_items()), Some(rows), "{query} filters as it is typed");
        if let Ok(out) = std::env::var("PITEX_NAVIGATION_SHOT") {
            let resized = std::time::Instant::now() + Duration::from_millis(300);
            drive_until("the popover fits its rows", || std::time::Instant::now() > resized);
            let widget = popover.upcast_ref::<gtk4::Widget>();
            let snapshot = gtk4::Snapshot::new();
            gtk4::WidgetPaintable::new(Some(widget)).snapshot(&snapshot, widget.width() as f64, widget.height() as f64);
            if let Some(node) = snapshot.to_node() {
                let texture = popover.renderer().unwrap().render_texture(&node, None);
                texture.save_to_png(format!("{out}-{}.png", query.replace(['/', ':'], "_"))).unwrap();
            }
        }
        search.emit_by_name::<()>("activate", &[]);
        drive_until("the picker closes", || picker().is_none());
    }

    /// Runs xdotool while the main loop keeps turning.
    fn xdotool(arguments: &[&str]) {
        let context = glib::MainContext::default();
        let mut child = std::process::Command::new("xdotool").args(arguments).spawn().expect("xdotool");
        while child.try_wait().unwrap().is_none() {
            while context.pending() {
                context.iteration(false);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let settle = std::time::Instant::now() + Duration::from_millis(300);
        drive_until(&format!("xdotool {arguments:?} settles"), || std::time::Instant::now() > settle);
    }

    /// The X window of `window`, found by the title given to it.
    pub(super) fn x_window(window: &gtk4::Window, title: &str) -> String {
        window.set_title(Some(title));
        let xid = std::cell::RefCell::new(String::new());
        drive_until("X knows the window by its title", || {
            let search = std::process::Command::new("xdotool").args(["search", "--name", &format!("^{title}$")]).output().unwrap();
            *xid.borrow_mut() = String::from_utf8(search.stdout).unwrap().lines().next().unwrap_or_default().to_string();
            !xid.borrow().is_empty()
        });
        xid.into_inner()
    }

    /// A real key press on X window `window`, routed by GTK like a user's.
    pub(super) fn press(window: &str, key: &str) {
        xdotool(&["windowfocus", "--sync", window]);
        xdotool(&["key", "--clearmodifiers", key]);
    }

    /// Go to Definition, Go to Line, Go to Symbol, Quick Open and Rename
    /// Label from their keys and window actions. F2, F12 and Ctrl+G belong
    /// to the editor: in the Workspace tree F2 renames the file.
    #[test]
    #[ignore = "requires a GTK display and xdotool (use xvfb-run)"]
    #[allow(deprecated)]
    fn navigation_commands_move_the_caret_open_files_and_rename_labels() {
        let root = std::env::temp_dir().join(format!("pitex-navigation-ui-{}", std::process::id()));
        for (name, directory) in [
            ("XDG_CONFIG_HOME", "config"),
            ("XDG_CACHE_HOME", "cache"),
            ("XDG_DATA_HOME", "data"),
            ("PI_CODING_AGENT_DIR", "pi"),
        ] {
            std::fs::create_dir_all(root.join(directory)).unwrap();
            std::env::set_var(name, root.join(directory));
        }
        std::env::set_var("PI_AGENT_PATH", "/usr/bin/false");
        let project = root.join("project");
        std::fs::create_dir_all(project.join("chapters")).unwrap();
        let main = project.join("main.tex");
        std::fs::write(
            &main,
            "\\documentclass{article}\n\\begin{document}\n\\section{Intro}\\label{sec:intro}\nSee \\ref{sec:intro}.\n\\input{chapters/a}\n\\end{document}\n",
        )
        .unwrap();
        std::fs::write(
            project.join("chapters/a.tex"),
            "\\section{A}\nBack to \\ref{sec:intro}.\nAgain \\ref{sec:intro}.\n",
        )
        .unwrap();

        adw::init().unwrap();
        let app = adw::Application::builder().application_id("app.pitex.NavigationCommands").build();
        app.register(None::<&gio::Cancellable>).unwrap();
        build_window(&app, "navigation-test");
        let state = STATE.with(|slot| slot.borrow().as_ref().unwrap().clone());
        state.borrow_mut().open_selected(main.clone());
        drive_until("the project opens and is indexed", || {
            let s = state.borrow();
            matches!(s.model.phase, WorkspacePhase::Ready) && s.editor.is_some() && s.model.label_items.len() == 1
        });
        let window = UI.with(|ui| ui.window.borrow().as_ref().unwrap().clone());
        let editor = || state.borrow().editor.as_ref().unwrap().clone();
        let caret = || {
            let buffer = editor().buffer().clone();
            let at = buffer.iter_at_mark(&buffer.get_insert());
            let file = state.borrow().model.document_snapshot.as_ref().unwrap().path.raw_value().to_string();
            (file, at.line(), at.line_offset())
        };
        let run = |action: &str| WidgetExt::activate_action(&window, action, None).unwrap();
        let place = |line: i32, column: i32| {
            let buffer = editor().buffer().clone();
            buffer.place_cursor(&buffer.iter_at_line_offset(line, column).unwrap());
        };
        let at = |file: &str, line: i32, column: i32| (file.to_string(), line, column);
        let dialog = || {
            gtk4::Window::list_toplevels()
                .into_iter()
                .filter_map(|w| w.downcast::<gtk4::MessageDialog>().ok())
                .find(|d| d.is_visible())
        };
        let entry_text = |d: &gtk4::MessageDialog| descendant::<gtk4::Entry>(d.upcast_ref()).unwrap().text().to_string();
        let xid = x_window(window.upcast_ref(), "PitexNavigationKeys");

        // In the Workspace tree F2 renames the selected file, and F12 and
        // Ctrl+G do not move the editor, even with its caret on a reference.
        place(3, 12);
        let tree = UI.with(|ui| ui.workspace_list.borrow().clone()).unwrap();
        state.borrow_mut().workspace_selection.select_single("main.tex");
        xdotool(&["windowfocus", "--sync", &xid]);
        tree.grab_focus();
        drive_until("the tree has the focus", || tree.has_focus());
        press(&xid, "F2");
        drive_until("F2 in the tree asks for a file name", || dialog().is_some());
        assert_eq!(entry_text(&dialog().unwrap()), "main.tex", "F2 in the tree renames the file");
        dialog().unwrap().response(gtk4::ResponseType::Cancel);
        drive_until("the file prompt closes", || dialog().is_none());
        xdotool(&["windowfocus", "--sync", &xid]);
        tree.grab_focus();
        drive_until("the tree has the focus again", || tree.has_focus());
        press(&xid, "F12");
        press(&xid, "ctrl+g");
        assert_eq!(caret(), at("main.tex", 3, 12), "F12 in the tree left the editor caret alone");
        assert!(picker().is_none(), "Ctrl+G in the tree opened nothing");

        // In the editor the same keys navigate.
        editor().view().grab_focus();
        drive_until("the editor has the focus", || editor().view().has_focus());
        press(&xid, "F12");
        drive_until("F12 reaches the label", || caret() == at("main.tex", 2, 15));

        press(&xid, "ctrl+g");
        drive_until("Go to Line opens", || picker().is_some());
        let popover = picker().unwrap();
        let search = descendant::<gtk4::SearchEntry>(popover.upcast_ref()).unwrap();
        search.set_text("x");
        search.emit_by_name::<()>("activate", &[]);
        assert!(popover.is_visible(), "invalid input keeps Go to Line open");
        pick("4:3", 0);
        drive_until("Go to Line reaches 4:3", || caret() == at("main.tex", 3, 2));

        run("win.gotosymbol");
        pick("sec:intro", 1);
        drive_until("Go to Symbol reaches the label's line", || caret() == at("main.tex", 2, 0));

        run("win.quickopen");
        pick("chap", 1);
        drive_until("Quick Open activates the chapter", || caret().0 == "chapters/a.tex");
        drive_until("Quick Open leaves the keyboard in the opened file", || editor().view().is_focus());

        place(1, 15);
        press(&xid, "F2");
        let find_dialog = dialog;
        drive_until("F2 asks for the new name", || find_dialog().is_some());
        let dialog = find_dialog().unwrap();
        let entry = descendant::<gtk4::Entry>(dialog.upcast_ref()).unwrap();
        assert_eq!(entry.text(), "sec:intro");
        entry.set_text("sec start");
        dialog.response(gtk4::ResponseType::Accept);
        drive_until("an invalid name is reported in the prompt", || {
            let mut child = dialog.message_area().first_child();
            while let Some(widget) = child {
                if widget.downcast_ref::<gtk4::Label>().is_some_and(|l| l.is_visible() && l.has_css_class("error")) {
                    return true;
                }
                child = widget.next_sibling();
            }
            false
        });
        assert!(dialog.is_visible(), "the prompt stays open on an invalid name");
        // Cancel while the project scan runs: nothing is renamed.
        let before = (editor().text(), std::fs::read_to_string(&main).unwrap());
        entry.set_text("sec:cancelled");
        dialog.response(gtk4::ResponseType::Accept);
        dialog.response(gtk4::ResponseType::Cancel);
        let settled = std::time::Instant::now() + Duration::from_millis(500);
        drive_until("the cancelled scan has answered", || std::time::Instant::now() > settled);
        assert_eq!((editor().text(), std::fs::read_to_string(&main).unwrap()), before, "a cancelled rename changed text");

        editor().view().grab_focus();
        drive_until("the cancelled prompt is gone", || find_dialog().is_none());
        press(&xid, "F2");
        drive_until("F2 asks again", || find_dialog().is_some());
        let dialog = find_dialog().unwrap();
        let entry = descendant::<gtk4::Entry>(dialog.upcast_ref()).unwrap();
        // Each key is its own edit: a caret between them only shifts by
        // the longer first key.
        place(1, 24);
        entry.set_text("sec:start-here");
        dialog.response(gtk4::ResponseType::Accept);
        drive_until("the rename reaches the chapter buffer and main.tex on disk", || {
            editor().text() == "\\section{A}\nBack to \\ref{sec:start-here}.\nAgain \\ref{sec:start-here}.\n"
                && std::fs::read_to_string(&main).unwrap().contains("\\label{sec:start-here}\nSee \\ref{sec:start-here}")
        });
        assert_eq!(caret(), at("chapters/a.tex", 1, 29), "the caret stays between the renamed keys");

        // R11W-09: a pane's place in a window that has a shadow around it.
        let (left, top) = window.surface_transform();
        assert!(left > 0.0 && top > 0.0, "no shadow to measure: {left}, {top}");
        let view = editor().view().clone();
        let corner = view.compute_point(&window, &gtk4::graphene::Point::zero()).unwrap();
        let edges = compat::window_edges(&view).unwrap();
        assert_eq!(edges[..2], [(f64::from(corner.x()) + left) as i32, (f64::from(corner.y()) + top) as i32]);
        assert_eq!((edges[2] - edges[0], edges[3] - edges[1]), (view.width(), view.height()));

        // R11W-11: Return in a CRLF file, with GtkSourceView's indentation.
        let buffer = editor().buffer().clone();
        buffer.set_text("  one\r\n");
        place(0, 5);
        editor().view().grab_focus();
        press(&xid, "Return");
        drive_until("Return breaks the line as the file does", || editor().text().as_str() == "  one\r\n  \r\n");

        // R11W-01: a layout that types `\` with Ctrl and Alt, as Windows
        // reports the German AltGr+ß.
        let keymap = std::process::Command::new("sh")
            .args(["-c", "xkbcomp -w0 - \"$DISPLAY\" <<'EOF'\nxkb_keymap {\nxkb_keycodes { include \"evdev+aliases(qwerty)\" };\n\
                xkb_types { include \"complete\" virtual_modifiers Alt; type \"ALTGR\" { modifiers = Control+Alt; map[Control+Alt] = Level2; \
                level_name[Level1] = \"Base\"; level_name[Level2] = \"AltGr\"; }; };\nxkb_compat { include \"complete\" };\n\
                xkb_symbols { include \"pc+us+inet(evdev)\" key <AE11> { type = \"ALTGR\", [ ssharp, backslash ] }; \
                key <AE08> { type = \"ALTGR\", [ 8, bracketleft ] }; };\n};\nEOF"])
            .status()
            .unwrap();
        assert!(keymap.success());
        let altgr = |keycode: &str| {
            xdotool(&["windowfocus", "--sync", &xid]);
            xdotool(&["keydown", "Control_L", "keydown", "Alt_L", "key", keycode, "keyup", "Alt_L", "keyup", "Control_L"]);
        };
        let (sharp_s, eight) = ("20", "17");
        let split = || state.borrow().editor_split.is_some();
        buffer.set_text("");
        altgr(sharp_s);
        assert!(split(), "to the app shortcuts it is Ctrl+\\");
        run("win.spliteditor");
        assert!(!split());
        install_altgr_keys(&window);
        editor().view().grab_focus();
        altgr(sharp_s);
        // GTK's input method types it only on Windows; several carets and a
        // delimiter around a selection do without one.
        assert!(!split(), "the editor gets the key");
        buffer.set_text("ab");
        place(0, 1);
        let carets = state.borrow().multi_cursor.as_ref().unwrap().clone();
        carets.toggle_caret_at(2);
        altgr(sharp_s);
        assert_eq!(editor().text().as_str(), "a\\b\\");
        carets.clear();
        buffer.set_text("ab");
        buffer.select_range(&buffer.start_iter(), &buffer.end_iter());
        altgr(eight);
        assert_eq!(editor().text().as_str(), "[ab]");

        state.borrow_mut().shutdown_agent();
        window.close();
        let _ = std::fs::remove_dir_all(&root);
    }
}

#[cfg(all(test, target_os = "linux"))]
mod editor_keys_tests {
    use super::navigation_tests::{drive_until, press, x_window};
    use super::*;

    /// The keys Vim, an input method and several carets share with the app's
    /// own editing help.
    #[test]
    #[ignore = "requires a GTK display and xdotool (use xvfb-run)"]
    fn vim_input_methods_and_several_carets_get_their_keys() {
        let root = std::env::temp_dir().join(format!("pitex-editor-keys-{}", std::process::id()));
        for (name, directory) in [("XDG_CONFIG_HOME", "config"), ("XDG_CACHE_HOME", "cache"), ("XDG_DATA_HOME", "data")] {
            std::fs::create_dir_all(root.join(directory)).unwrap();
            std::env::set_var(name, root.join(directory));
        }
        std::env::set_var("PI_AGENT_PATH", "/usr/bin/false");
        let project = root.join("project");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(project.join("main.tex"), "text\n").unwrap();

        adw::init().unwrap();
        let app = adw::Application::builder().application_id("app.pitex.EditorKeys").build();
        app.register(None::<&gio::Cancellable>).unwrap();
        build_window(&app, "editor-keys-test");
        let state = STATE.with(|slot| slot.borrow().as_ref().unwrap().clone());
        {
            let mut st = state.borrow_mut();
            st.store.settings.editor.completes_delimiters = true;
            st.store.set_vim_mode(true);
            st.open_selected(project.join("main.tex"));
        }
        drive_until("the project opens", || {
            let s = state.borrow();
            matches!(s.model.phase, WorkspacePhase::Ready) && s.editor.is_some()
        });
        let window = UI.with(|ui| ui.window.borrow().as_ref().unwrap().clone());
        let editor = state.borrow().editor.as_ref().unwrap().clone();
        let buffer = editor.buffer().clone();
        let xid = x_window(window.upcast_ref(), "PitexEditorKeys");
        let start = |text: &str, line: i32, column: i32| {
            buffer.set_text(text);
            buffer.place_cursor(&buffer.iter_at_line_offset(line, column).unwrap());
            editor.view().grab_focus();
        };

        // Vim commands move and select; they never edit.
        start("alpha beta gamma\n", 0, 0);
        for key in ["v", "l", "l", "dollar", "Escape"] {
            press(&xid, key);
        }
        assert_eq!(editor.text(), "alpha beta gamma\n", "$ in VISUAL goes to the end of the line");
        start("\\begin{itemize}\n\\item alpha beta\n\\end{itemize}\n", 1, 8);
        press(&xid, "Return");
        assert_eq!(editor.text(), "\\begin{itemize}\n\\item alpha beta\n\\end{itemize}\n", "Return in NORMAL goes down a line");
        assert_eq!(buffer.iter_at_mark(&buffer.get_insert()).line(), 2);
        start("\\textbf{}\n", 0, 8);
        press(&xid, "BackSpace");
        assert_eq!(editor.text(), "\\textbf{}\n", "Backspace in NORMAL goes left");
        start("fig\n", 0, 3);
        press(&xid, "Tab");
        assert_eq!(editor.text(), "fig\n", "Tab in NORMAL expands no snippet");
        start("aa aa\n", 0, 1);
        state.borrow().multi_cursor.as_ref().unwrap().toggle_caret_at(4);
        press(&xid, "x");
        assert_eq!(editor.text(), "aa a\n", "x in NORMAL deletes at the newest caret");

        // INSERT has the editing help again.
        start("\\begin{itemize}\n\\item one\n\\end{itemize}\n", 1, 0);
        for key in ["A", "Return", "braceleft", "Escape"] {
            press(&xid, key);
        }
        assert_eq!(editor.text(), "\\begin{itemize}\n\\item one\n\\item {}\n\\end{itemize}\n");
        {
            let mut st = state.borrow_mut();
            st.store.set_vim_mode(false);
            st.apply_editor_preferences();
        }

        // GTK's own composition (Ctrl+Shift+U, hex digits, Space) lands at
        // every caret as one undo step.
        let carets = state.borrow().multi_cursor.as_ref().unwrap().clone();
        start("a b\n", 0, 1);
        carets.toggle_caret_at(3);
        for key in ["ctrl+shift+u", "e", "9", "space"] {
            press(&xid, key);
        }
        assert_eq!(editor.text(), "aé bé\n");
        press(&xid, "x");
        assert_eq!(editor.text(), "aéx béx\n");
        press(&xid, "ctrl+z");
        assert_eq!(editor.text(), "aé bé\n");

        // With a suggestion on screen the next key still reaches every caret.
        start("a b\n", 0, 1);
        carets.toggle_caret_at(3);
        UI.with(|ui| ui.ghost_label.borrow().as_ref().unwrap().set_visible(true));
        press(&xid, "x");
        UI.with(|ui| ui.ghost_label.borrow().as_ref().unwrap().set_visible(false));
        assert_eq!(editor.text(), "ax bx\n");
        assert!(carets.is_multi());
        assert!(!state.borrow().completion_context().editable, "no suggestion is asked for with several carets");
        carets.clear();
        assert!(state.borrow().completion_context().editable);

        // Return while the Assistant's composer holds a composition: sent
        // when the input method leaves the key, kept when it uses it.
        let composer = UI.with(|ui| ui.agent_composer.borrow().as_ref().unwrap().clone());
        let drafted = || {
            let draft = composer.buffer();
            draft.text(&draft.start_iter(), &draft.end_iter(), true).to_string()
        };
        state.borrow_mut().toggle_assistant_action();
        drive_until("the composer is on screen", || composer.is_mapped());
        composer.buffer().set_text("caf");
        composer.buffer().place_cursor(&composer.buffer().end_iter());
        composer.grab_focus();
        for key in ["ctrl+shift+u", "e", "9", "Return"] {
            press(&xid, key);
        }
        assert_eq!(drafted(), "café", "Return ended the composition");
        composer.emit_by_name::<()>("preedit-changed", &[&"안"]);
        press(&xid, "Return");
        assert_eq!(drafted(), "", "Return sent the message");

        state.borrow_mut().shutdown_agent();
        window.close();
        let _ = std::fs::remove_dir_all(&root);
    }
}

#[cfg(test)]
mod altgr_tests {
    use super::*;

    /// R11W-01: Windows' AltGr is Ctrl+Alt, both used up by the layout.
    #[test]
    fn only_a_ctrl_and_alt_the_layout_used_are_dropped() {
        const CTRL: gdk::ModifierType = gdk::ModifierType::CONTROL_MASK;
        const SHIFT: gdk::ModifierType = gdk::ModifierType::SHIFT_MASK;
        let altgr = CTRL | gdk::ModifierType::ALT_MASK;
        assert_eq!(without_altgr(altgr, altgr), gdk::ModifierType::empty());
        assert_eq!(without_altgr(altgr | SHIFT, altgr | SHIFT), SHIFT);
        // Ctrl+Alt+P on a layout with nothing on it, and Ctrl+Backspace on
        // one whose Backspace has a Ctrl+Alt level.
        assert_eq!(without_altgr(altgr, gdk::ModifierType::empty()), altgr);
        assert_eq!(without_altgr(CTRL, altgr), CTRL);
    }
}

#[cfg(test)]
mod reference_hover_tests {
    use super::*;

    fn drive_until(label: &str, condition: impl Fn() -> bool) {
        let context = glib::MainContext::default();
        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        while !condition() {
            assert!(std::time::Instant::now() < deadline, "timed out: {label}");
            while context.pending() {
                context.iteration(false);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn wait(milliseconds: u64) {
        let until = std::time::Instant::now() + Duration::from_millis(milliseconds);
        drive_until("the wait", || std::time::Instant::now() > until);
    }

    /// A one-page PDF without an xref table, which poppler rebuilds.
    const PAGE_PDF: &str = "%PDF-1.4\n1 0 obj<</Type/Catalog/Pages 2 0 R>>endobj\n2 0 obj<</Type/Pages/Kids[3 0 R]/Count 1>>endobj\n\
                            3 0 obj<</Type/Page/Parent 2 0 R/MediaBox[0 0 400 300]>>endobj\ntrailer<</Root 1 0 R>>\n%%EOF\n";

    /// Resting on a key or its command name shows its preview after the
    /// dwell; moving within them or pressing a modifier alone keeps it;
    /// leaving them, another key or an edit hides it; graphics show a
    /// thumbnail, never enlarged, captioned with their path; it never shows
    /// with the equation preview; the setting turns it off.
    #[test]
    #[ignore = "requires a GTK display (use xvfb-run)"]
    fn reference_previews_show_after_a_dwell_and_hide_on_edit() {
        let root = std::env::temp_dir().join(format!("pitex-reference-hover-{}", std::process::id()));
        for (name, directory) in [
            ("XDG_CONFIG_HOME", "config"),
            ("XDG_CACHE_HOME", "cache"),
            ("XDG_DATA_HOME", "data"),
            ("PI_CODING_AGENT_DIR", "pi"),
        ] {
            std::fs::create_dir_all(root.join(directory)).unwrap();
            std::env::set_var(name, root.join(directory));
        }
        std::env::set_var("PI_AGENT_PATH", "/usr/bin/false");
        let project = root.join("project");
        std::fs::create_dir_all(project.join("figs")).unwrap();
        let source = "\\documentclass{article}\n\\begin{document}\n\\section{Intro}\\label{sec:intro}\n\
                      See \\ref{sec:intro} and \\cite{knuth}.\n\\includegraphics{figs/plot} \\includegraphics{figs/page} \
                      \\includegraphics{figs/small} \\includegraphics{figs/vector}\n\
                      \\bibliography{refs}\n\\end{document}\n";
        let main = project.join("main.tex");
        std::fs::write(&main, source).unwrap();
        std::fs::write(
            project.join("refs.bib"),
            "@book{knuth, title={The Art of Computer Programming}, author={Knuth, Donald}, year=1968}\n",
        )
        .unwrap();
        std::fs::write(project.join("figs/page.pdf"), PAGE_PDF).unwrap();
        std::fs::write(
            project.join("figs/vector.svg"),
            "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"100\" height=\"50\"><rect width=\"100\" height=\"50\" fill=\"#5a5\"/></svg>",
        )
        .unwrap();

        adw::init().unwrap();
        for (name, width, height) in [("plot", 400, 300), ("small", 100, 50)] {
            let pixels = glib::Bytes::from_owned(vec![90u8; width * height * 3]);
            gdk::MemoryTexture::new(width as i32, height as i32, gdk::MemoryFormat::R8g8b8, &pixels, width * 3)
                .save_to_png(project.join(format!("figs/{name}.png")))
                .unwrap();
        }
        let app = adw::Application::builder().application_id("app.pitex.ReferenceHover").build();
        app.register(None::<&gio::Cancellable>).unwrap();
        build_window(&app, "reference-hover-test");
        let state = STATE.with(|slot| slot.borrow().as_ref().unwrap().clone());
        state.borrow_mut().open_selected(main.clone());
        drive_until("the project opens and is indexed", || {
            let s = state.borrow();
            matches!(s.model.phase, WorkspacePhase::Ready)
                && s.editor.is_some()
                && s.model.label_items.len() == 1
                && s.model.bibliography_items.len() == 1
        });
        let window = UI.with(|ui| ui.window.borrow().as_ref().unwrap().clone());
        let hover = state.borrow().reference_hover.clone();
        // Real key presses reach the focused editor.
        let xdotool = |args: &[&str]| assert!(std::process::Command::new("xdotool").args(args).status().unwrap().success());
        let windows = std::process::Command::new("xdotool")
            .args(["search", "--onlyvisible", "--pid", &std::process::id().to_string()])
            .output()
            .unwrap();
        let id = String::from_utf8(windows.stdout).unwrap().lines().next().unwrap().to_owned();
        xdotool(&["windowfocus", "--sync", &id]);
        let view = state.borrow().editor.as_ref().unwrap().view().clone();
        view.grab_focus();
        let at = |needle: &str| source[..source.find(needle).unwrap()].chars().count() + 1;
        let rest = |needle: &str, label: &str| {
            let started = std::time::Instant::now();
            hover.pointer_moved(Some(at(needle)));
            assert_eq!(hover.shown(), None, "{label}: nothing before the dwell");
            drive_until(label, || hover.shown().is_some());
            assert!(started.elapsed() >= Duration::from_millis(400), "{label} waited {:?}", started.elapsed());
            if let Ok(out) = std::env::var("PITEX_REFERENCE_HOVER_SHOT") {
                let settled = std::time::Instant::now() + Duration::from_millis(300);
                drive_until("the popover settles", || std::time::Instant::now() > settled);
                let popover = hover.popover();
                let snapshot = gtk4::Snapshot::new();
                gtk4::WidgetPaintable::new(Some(popover)).snapshot(&snapshot, popover.width() as f64, popover.height() as f64);
                if let Some(node) = snapshot.to_node() {
                    let texture = popover.renderer().unwrap().render_texture(&node, None);
                    texture.save_to_png(format!("{out}-{}.png", needle.replace(['/', ':', '}', ' '], "_"))).unwrap();
                }
            }
            hover.shown().unwrap()
        };

        assert_eq!(
            rest("knuth", "the citation"),
            ("knuth\nThe Art of Computer Programming\nKnuth, Donald\n1968\nrefs.bib".to_string(), None)
        );
        hover.pointer_moved(Some(at("knuth") + 3));
        assert!(hover.shown().is_some(), "moving within the key keeps the preview");
        hover.pointer_moved(Some(at("knuth") + 6));
        assert_eq!(hover.shown(), None, "leaving the key hides it");

        // Resting on the command name shows its first key; moving along the
        // name to the key keeps it.
        let citation = rest("cite{knuth}", "the citation from its command name");
        let backslash = at("\\cite{knuth}") - 1;
        for (offset, place) in [(backslash + 1, "the name"), (backslash, "the backslash"), (backslash + 5, "the brace"), (backslash + 7, "the key")] {
            hover.pointer_moved(Some(offset));
            assert_eq!(hover.shown(), Some(citation.clone()), "moving onto {place} keeps it");
        }

        assert_eq!(rest("sec:intro} and", "the label").0, "sec:intro\n\\section{Intro}\nmain.tex:3");
        let buffer = state.borrow().editor.as_ref().unwrap().buffer().clone();
        buffer.insert(&mut buffer.end_iter(), " ");
        assert_eq!(hover.shown(), None, "an edit hides it");

        assert_eq!(rest("figs/plot", "the png thumbnail"), ("figs/plot.png".to_string(), Some((240, 180))));
        assert_eq!(rest("figs/page", "the pdf thumbnail"), ("figs/page.pdf".to_string(), Some((240, 180))));
        // Small images keep their size, as QuickLook does; SVG is
        // thumbnailed when gdk-pixbuf has its loader.
        assert_eq!(rest("figs/small", "a small png"), ("figs/small.png".to_string(), Some((100, 50))));
        let svg = gtk4::gdk_pixbuf::Pixbuf::formats().iter().any(|format| format.name().is_some_and(|name| name == "svg"));
        assert_eq!(rest("figs/vector", "an svg"), ("figs/vector.svg".to_string(), svg.then_some((100, 50))));

        // A preview hidden in the dispatch that showed it, before its first
        // layout, leaves the next one whole: it shows and stays.
        assert_eq!(rest("knuth", "the citation, laid out"), citation);
        // Several frames, so its layout ran.
        wait(100);
        hover.pointer_moved(Some(at("sec:intro} and")));
        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        while hover.shown().is_none() {
            assert!(std::time::Instant::now() < deadline, "timed out: the label before its first layout");
            glib::MainContext::default().iteration(false);
        }
        hover.pointer_moved(None);
        assert_eq!(rest("knuth", "the citation after a preview hidden before its first layout"), citation);
        wait(300);
        assert_eq!(hover.shown(), Some(citation.clone()), "a preview after one hidden before its first layout stays");
        hover.pointer_moved(None);

        // Never together with the equation preview (a stand-in here): its
        // showing hides this one, which waits while it is up, even when a
        // thumbnail finishes loading after it showed.
        let equation = gtk4::Popover::new();
        equation.set_autohide(false);
        equation.set_parent(&view);
        hover.yield_to(&equation);
        rest("knuth", "the citation before the equation preview");
        equation.popup();
        assert_eq!(hover.shown(), None, "the equation preview hides it");
        hover.pointer_moved(Some(at("sec:intro} and")));
        wait(600);
        assert_eq!(hover.shown(), None, "nothing while the equation preview shows");
        equation.popdown();
        hover.pointer_moved(Some(at("figs/plot")));
        while hover.waiting() {
            glib::MainContext::default().iteration(true);
        }
        equation.popup();
        wait(600);
        assert_eq!(hover.shown(), None, "a thumbnail loaded after the equation preview showed stays hidden");
        equation.popdown();
        equation.unparent();

        hover.pointer_moved(Some(at("sec:intro}\n")));
        wait(600);
        assert_eq!(hover.shown(), None, "the label's own key has no preview");
        state.borrow_mut().store.set_reference_hover_enabled(false);
        hover.pointer_moved(Some(at("knuth")));
        wait(600);
        assert_eq!(hover.shown(), None, "the setting turns previews off");

        // Last, as the real pointer then stays on the text: with it resting
        // on the key, a modifier alone (Ctrl before a click) keeps the
        // preview, as on the Mac, where it sends no key-down; another key
        // hides it.
        state.borrow_mut().store.set_reference_hover_enabled(true);
        hover.pointer_moved(None);
        let rect = crate::reference_hover::anchor_rect(&view, at("knuth") - 1, at("knuth") + 4).unwrap();
        let (dx, dy) = window.surface_transform();
        let point = view.compute_point(&window, &gtk4::graphene::Point::new(rect.x() as f32 + 3.0, rect.y() as f32 + rect.height() as f32 / 2.0)).unwrap();
        let (x, y) = ((point.x() as f64 + dx) as i32, (point.y() as f64 + dy) as i32);
        xdotool(&["mousemove", "--window", &id, &x.to_string(), &y.to_string()]);
        drive_until("the pointer rests on the key", || hover.shown() == Some(citation.clone()));
        for key in ["Control_L", "Shift_L", "Alt_L"] {
            xdotool(&["key", key]);
            wait(200);
            assert_eq!(hover.shown(), Some(citation.clone()), "{key} alone keeps it");
        }
        xdotool(&["key", "Right"]);
        drive_until("another key hides it", || hover.shown().is_none());

        state.borrow_mut().shutdown_agent();
        window.close();
        let _ = std::fs::remove_dir_all(&root);
    }
}

#[cfg(all(test, target_os = "linux"))]
mod recovery_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    const MAIN: &str = "\\documentclass{article}\n\\begin{document}\n\\input{intro}\n\\end{document}\n";
    const INTRO: &str = "Intro.\n";

    fn json_files(dir: &Path) -> Vec<PathBuf> {
        let mut files: Vec<PathBuf> = walk(dir).into_iter()
            .filter(|path| path.extension().is_some_and(|e| e == "json")).collect();
        files.sort();
        files
    }

    fn walk(dir: &Path) -> Vec<PathBuf> {
        let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
        entries.flatten().flat_map(|entry| {
            let path = entry.path();
            if path.is_dir() { walk(&path) } else { vec![path] }
        }).collect()
    }

    fn dialogs() -> Vec<gtk4::MessageDialog> {
        gtk4::Window::list_toplevels().into_iter()
            .filter_map(|window| window.downcast::<gtk4::MessageDialog>().ok())
            .filter(|dialog| dialog.is_visible())
            .collect()
    }

    fn session_text(state: &Rc<RefCell<AppState>>, name: &str) -> Option<(String, DocumentSaveState)> {
        state.borrow().model.registered_sessions.iter()
            .find(|session| session.path().raw_value() == name)
            .map(|session| { let s = session.snapshot(); (s.text.into(), s.save_state) })
    }

    /// Two projects had unsaved text when Pitex ended: Later and Discard on
    /// one go on to the other, and only Discard removes a copy.
    #[test]
    #[ignore = "requires a GTK display (use xvfb-run)"]
    fn later_and_discard_go_on_to_the_next_project() {
        use document_session_core::{Orphans, RecoveredBuffer, RecoveryStore};
        let root = std::env::temp_dir().join(format!("pitex-recovery-two-{}", std::process::id()));
        for (name, directory) in [("XDG_CONFIG_HOME", "config"), ("XDG_CACHE_HOME", "cache"), ("XDG_DATA_HOME", "data"), ("PI_CODING_AGENT_DIR", "pi")] {
            std::fs::create_dir_all(root.join(directory)).unwrap();
            std::env::set_var(name, root.join(directory));
        }
        let base = crate::buffer_recovery::recovery_base();
        let crash = |project: &str| {
            let folder = root.join(project);
            std::fs::create_dir_all(&folder).unwrap();
            let file = project_core::ProjectFile {
                document_id: tex_domain::StableDocumentID::new("main").unwrap(),
                path: tex_domain::NormalizedRelativePath::new("main.tex").unwrap(),
            };
            let session = DocumentSession::new(&file, "saved\n".into(), None);
            let revision = session.snapshot().revision;
            session.apply(DocumentMutation::ReplaceText(format!("draft of {project}\n")), revision).unwrap();
            let mut store = RecoveryStore::open(&base).unwrap();
            store.record(&[RecoveredBuffer::of(&folder, &session.snapshot()).unwrap()]).unwrap();
        };
        crash("alpha");
        crash("beta");
        adw::init().unwrap();
        let app = adw::Application::builder().application_id("app.pitex.RecoveryTwoProjects").build();
        app.register(None::<&gio::Cancellable>).unwrap();
        build_window(&app, "recovery-two-test");
        let state = STATE.with(|slot| slot.borrow().as_ref().unwrap().clone());
        // The project the prompt on screen names.
        let asked = |others: &[&str]| {
            let context = glib::MainContext::default();
            let deadline = std::time::Instant::now() + Duration::from_secs(15);
            loop {
                while context.pending() {
                    context.iteration(false);
                }
                let found = dialogs().into_iter().find_map(|dialog| {
                    let detail = dialog.property::<Option<String>>("secondary-text").unwrap_or_default();
                    let project = ["alpha", "beta"].into_iter().find(|name| detail.contains(&*root.join(name).to_string_lossy()))?;
                    (!others.contains(&project)).then_some((project, dialog))
                });
                if let Some(found) = found {
                    return found;
                }
                assert!(std::time::Instant::now() < deadline, "no prompt for another project than {others:?}");
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        let (first, dialog) = asked(&[]);
        dialog.response(gtk4::ResponseType::Cancel);
        let (second, dialog) = asked(&[first]);
        dialog.response(gtk4::ResponseType::Reject);
        while glib::MainContext::default().pending() {
            glib::MainContext::default().iteration(false);
        }
        assert!(dialogs().is_empty(), "each project is asked about once");
        let left: Vec<String> = Orphans::find(&base, None).buffers.iter().map(|b| b.text.to_string()).collect();
        assert_eq!(left, [format!("draft of {first}\n")], "{second} was discarded");
        state.borrow_mut().shutdown_agent();
        UI.with(|ui| ui.window.borrow().as_ref().unwrap().close());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A window killed with unsaved edits in two files; the next launch
    /// offers them, restores both as unsaved edits without touching the
    /// files, and a launch after saving offers nothing.
    #[test]
    #[ignore = "requires a GTK display and isolated child processes"]
    fn unsaved_buffers_survive_a_crash() {
        let test_root = "PITEX_RECOVERY_TEST_ROOT";
        let test_phase = "PITEX_RECOVERY_TEST_PHASE";
        let Ok(root) = std::env::var(test_root) else {
            let stamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
            let root = std::env::temp_dir().join(format!("pitex-recovery-{}-{stamp}", std::process::id()));
            for phase in ["crash", "restore", "relaunch"] {
                let status = std::process::Command::new(std::env::current_exe().unwrap())
                    .args(["app_ui::recovery_tests::unsaved_buffers_survive_a_crash",
                        "--exact", "--ignored", "--nocapture"])
                    .env(test_root, &root)
                    .env(test_phase, phase)
                    .status().unwrap();
                if phase == "crash" {
                    assert!(!status.success(), "the crash phase must end by aborting");
                    assert!(root.join("crashed").exists(), "the crash phase did not reach its abort");
                } else {
                    assert!(status.success(), "recovery phase {phase} failed");
                }
            }
            let _ = std::fs::remove_dir_all(&root);
            return;
        };
        let root = PathBuf::from(root);
        let phase = std::env::var(test_phase).unwrap();
        for (name, directory) in [
            ("XDG_CONFIG_HOME", "config"), ("XDG_CACHE_HOME", "cache"),
            ("XDG_DATA_HOME", "data"), ("XDG_RUNTIME_DIR", "run"), ("PI_CODING_AGENT_DIR", "pi"),
        ] {
            let path = if matches!(name, "XDG_CACHE_HOME" | "XDG_RUNTIME_DIR") {
                root.join(directory).join(&phase)
            } else {
                root.join(directory)
            };
            std::fs::create_dir_all(&path).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
            std::env::set_var(name, path);
        }
        std::env::set_var("PI_AGENT_PATH", "/usr/bin/false");
        let project = root.join("project");
        if phase == "crash" {
            std::fs::create_dir_all(&project).unwrap();
            std::fs::write(project.join("main.tex"), MAIN).unwrap();
            std::fs::write(project.join("intro.tex"), INTRO).unwrap();
            let mut prefs = Preferences::standard();
            prefs.set("pitex.pref.update.autoInstall", false);
        }
        let project = project.canonicalize().unwrap();
        let recovery = crate::buffer_recovery::recovery_base();
        assert!(recovery.starts_with(&root), "{} is not isolated", recovery.display());

        adw::init().unwrap();
        let app = adw::Application::builder()
            .application_id("app.pitex.RecoveryTest")
            .flags(gio::ApplicationFlags::HANDLES_OPEN | gio::ApplicationFlags::NON_UNIQUE)
            .build();
        connect_workspace_open_events(&app, "recovery-test");
        app.register(None::<&gio::Cancellable>).unwrap();
        app.activate();
        let state = STATE.with(|slot| slot.borrow().as_ref().unwrap().clone());
        let context = glib::MainContext::default();
        let drive = |label: &str, timeout: Duration, condition: &dyn Fn() -> bool| {
            let deadline = std::time::Instant::now() + timeout;
            loop {
                for _ in 0..100 {
                    if !context.pending() { break; }
                    context.iteration(false);
                }
                if condition() { break; }
                assert!(std::time::Instant::now() < deadline, "phase {phase} timed out: {label}");
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        let edit = |text: &str| {
            let editor = state.borrow().editor.as_ref().unwrap().clone();
            let buffer = editor.buffer();
            buffer.begin_user_action();
            buffer.insert(&mut buffer.end_iter(), text);
            buffer.end_user_action();
        };
        let ready = || matches!(state.borrow().model.phase, WorkspacePhase::Ready);
        match phase.as_str() {
            "crash" => {
                state.borrow_mut().open_selected(project.join("main.tex"));
                drive("project opened", Duration::from_secs(15), &ready);
                edit("% main edit\n");
                state.borrow_mut().activate_document(project.join("intro.tex"));
                drive("intro active", Duration::from_secs(10), &|| {
                    state.borrow().model.active_document_url.as_deref() == Some(project.join("intro.tex").as_path())
                });
                edit("Intro edit.\n");
                // The periodic copy, not a direct call, must catch both.
                drive("both buffers copied", Duration::from_secs(12), &|| json_files(&recovery).len() == 2);
                std::fs::write(root.join("crashed"), "").unwrap();
                std::process::abort();
            }
            "restore" => {
                drive("restore offered", Duration::from_secs(10), &|| !dialogs().is_empty());
                dialogs()[0].response(gtk4::ResponseType::Accept);
                drive("both buffers restored", Duration::from_secs(15), &|| {
                    ready() && state.borrow().restoring.is_empty()
                        && session_text(&state, "main.tex").is_some()
                        && session_text(&state, "intro.tex").is_some()
                });
                assert_eq!(session_text(&state, "main.tex"),
                    Some((format!("{MAIN}% main edit\n"), DocumentSaveState::Dirty)));
                assert_eq!(session_text(&state, "intro.tex"),
                    Some((format!("{INTRO}Intro edit.\n"), DocumentSaveState::Dirty)));
                // Restoring never writes the user's files.
                assert_eq!(std::fs::read_to_string(project.join("main.tex")).unwrap(), MAIN);
                assert_eq!(std::fs::read_to_string(project.join("intro.tex")).unwrap(), INTRO);
                let editor = state.borrow().editor.as_ref().unwrap().clone();
                let buffer = editor.buffer();
                let shown = buffer.text(&buffer.start_iter(), &buffer.end_iter(), true).to_string();
                let active = state.borrow().model.active_document_url.clone().unwrap();
                let name = active.file_name().unwrap().to_string_lossy().into_owned();
                assert_eq!(Some(shown), session_text(&state, &name).map(|(text, _)| text));
                // The crashed copies moved into this window's folder.
                assert_eq!(json_files(&recovery).len(), 2);
                assert!(state.borrow_mut().model.persist_dirty_sessions().is_none());
                state.borrow_mut().record_recovery();
                assert!(json_files(&recovery).is_empty(), "saved buffers keep no copies");
                assert_eq!(std::fs::read_to_string(project.join("intro.tex")).unwrap(),
                    format!("{INTRO}Intro edit.\n"));
            }
            _ => {
                let until = std::time::Instant::now() + Duration::from_millis(800);
                drive("idle", Duration::from_secs(5), &|| std::time::Instant::now() >= until);
                assert!(dialogs().is_empty(), "nothing is left to restore");
                // Only this window's own folder remains.
                assert_eq!(std::fs::read_dir(&recovery).unwrap().count(), 1);
            }
        }
        state.borrow_mut().shutdown_agent();
        UI.with(|ui| ui.window.borrow().as_ref().unwrap().close());
        app.quit();
        eprintln!("PASS: recovery phase {phase}");
    }
}

#[cfg(test)]
mod project_search_tests {
    use super::*;
    use project_core::search::SearchMatch;

    /// Thousands of hits must not become thousands of widgets on the main
    /// thread; the status line says the list was cut.
    #[test]
    #[ignore = "requires a GTK display (use xvfb-run)"]
    fn project_search_rows_are_capped_with_a_truncation_status() {
        adw::init().unwrap();
        UI.with(|ui| build_project_search_page(ui, "en"));
        let (tx, _rx) = std::sync::mpsc::channel();
        let mut state = AppState::new(
            crate::settings::SettingsStore::new(crate::settings::Preferences::standard()),
            tx,
            "test".into(),
        );
        let hits = || (0..1500).map(|i| SearchMatch { line: i + 1, column: 0, byte_column: 0, range: 0..1, preview: "x".into() }).collect();
        state.project_search.options = Some(SearchOptions { query: "x".into(), ..Default::default() });
        state.project_search.results = ["/p/a.tex", "/p/b.tex"]
            .map(|url| ProjectSearchFile {
                url: url.into(),
                matches: hits(),
                total: 1500,
                text_hash: document_session_core::DiskContentHash::hashing(""),
                replacements: Vec::new(),
            })
            .into();
        state.render_project_search();
        let widgets = AppState::project_search_widgets().unwrap();
        let (mut shown, mut child) = (0, widgets.results.first_child());
        while let Some(row) = child {
            let name = row.downcast_ref::<gtk4::ListBoxRow>().and_then(|r| r.child()).map(|c| c.widget_name());
            shown += usize::from(name.is_some_and(|n| n.starts_with("search-")));
            child = row.next_sibling();
        }
        assert_eq!(shown, PROJECT_SEARCH_ROW_CAP);
        let status = widgets.status.text();
        assert!(status.contains("3000") && status.contains("2000"), "{status}");

        // Real files through the page's own search, preview and confirm.
        let root = std::env::temp_dir().join(format!("pitex-search-rows-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let (data, text) = (root.join("data.tex"), root.join("text.tex"));
        std::fs::write(&data, format!("{}0.75 end\n", "0.25 ".repeat(4096))).unwrap();
        std::fs::write(&text, "\\emph{red\nblue} tail\n").unwrap();
        state.model.project_url = Some(root.clone());
        state.model.project_files = vec![data.clone(), text.clone()];
        let state = Rc::new(RefCell::new(state));
        let pump = |done: &dyn Fn() -> bool| {
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            while !done() {
                assert!(std::time::Instant::now() < deadline, "search did not finish");
                glib::MainContext::default().iteration(false);
            }
        };
        // Typing is debounced: let it fire before the page can reach the state.
        let set = |query: &str, replacement: &str| {
            STATE.with(|slot| slot.replace(None));
            widgets.query.set_text(query);
            widgets.replace.set_text(replacement);
            let typed = std::time::Instant::now();
            pump(&|| typed.elapsed() > Duration::from_millis(400));
            STATE.with(|slot| slot.replace(Some(state.clone())));
        };
        let row_labels = || {
            let (mut rows, mut child) = (Vec::new(), widgets.results.first_child());
            while let Some(row) = child {
                let body = row.downcast_ref::<gtk4::ListBoxRow>().and_then(|r| r.child());
                if let Some(body) = body.filter(|b| b.widget_name().starts_with("search-")) {
                    let (mut labels, mut label) = (Vec::new(), body.first_child());
                    while let Some(widget) = label {
                        labels.push(widget.downcast_ref::<gtk4::Label>().unwrap().text().to_string());
                        label = widget.next_sibling();
                    }
                    rows.push(labels);
                }
                child = row.next_sibling();
            }
            rows
        };
        let searched = || state.borrow().project_search.options.as_ref().is_some_and(|o| widgets.query.text() == o.query);
        // Closed files are written on a worker; its report lands on the main loop.
        let replaced = || pump(&|| state.borrow().project_search.replacing.is_empty());

        // A hit far into a long line shows its surroundings, not the whole line.
        set("0.75", "");
        state.borrow_mut().run_project_search();
        pump(&searched);
        assert_eq!(row_labels(), [["1: …0.25 0.25 0.25 0.25 0.25 0.75 end"]]);
        let jumps = Rc::new(RefCell::new(Vec::new()));
        {
            let mut state = state.borrow_mut();
            let jumps = jumps.clone();
            state.model.active_document_url = Some(data);
            state.model.on_jump_to = Some(Box::new(move |line, column| jumps.borrow_mut().push((line, column))));
            state.open_search_match(0, 0);
            state.model.active_document_url = None;
        }
        assert_eq!(*jumps.borrow(), [(1, 5 * 4096)]);

        // A match across lines previews what Replace writes, groups included.
        widgets.toggles[2].set_active(true);
        set("(red)\\s+(blue)", "$2 and $1");
        state.borrow_mut().request_replace_preview();
        pump(&|| state.borrow().project_search.preview.is_some());
        assert_eq!(row_labels(), [["1: \\emph{red↵blue} tail", "1: \\emph{blue and red} tail"]]);
        state.borrow_mut().confirm_project_replace();
        replaced();
        assert_eq!(std::fs::read_to_string(&text).unwrap(), "\\emph{blue and red} tail\n");
        pump(&|| state.borrow().project_search.results.is_empty());

        // A replacement edited while the scan runs is the one previewed.
        set("blue and", "stale");
        state.borrow_mut().request_replace_preview();
        widgets.replace.set_text("fresh");
        pump(&|| state.borrow().project_search.preview.is_some());
        assert_eq!(row_labels(), [["1: \\emph{blue and red} tail", "1: \\emph{fresh red} tail"]]);

        // A preview, or a scan still running, belongs to the project it
        // searched. After that project closes Replace cannot write it, even
        // when the next project has the same file names.
        let next = root.join("next");
        std::fs::create_dir_all(&next).unwrap();
        let next_text = next.join("text.tex");
        std::fs::write(&next_text, "\\emph{blue and red} tail\n").unwrap();
        let show = |project: &Path, files: Vec<PathBuf>| {
            let mut state = state.borrow_mut();
            state.model.project_url = Some(project.to_path_buf());
            state.model.project_files = files;
        };
        set("blue and", "gone");
        state.borrow_mut().request_replace_preview();
        pump(&|| state.borrow().project_search.preview.is_some());
        state.borrow_mut().close_after_save();
        show(&next, vec![next_text.clone()]);
        assert!(!widgets.confirm.is_visible(), "the closed project's Replace is still offered");
        state.borrow_mut().confirm_project_replace();
        show(&root, vec![text.clone()]);
        state.borrow_mut().request_replace_preview();
        state.borrow_mut().open_selected_after_save(next_text.clone());
        show(&next, vec![next_text.clone()]);
        let late = std::time::Instant::now();
        while late.elapsed() < Duration::from_millis(500) {
            glib::MainContext::default().iteration(false);
        }
        assert!(!widgets.confirm.is_visible(), "a scan of the closed project offered a Replace");
        state.borrow_mut().confirm_project_replace();
        assert_eq!(std::fs::read_to_string(&text).unwrap(), "\\emph{blue and red} tail\n");

        // LW-09: Replace writes only what its preview approved. A chapter
        // shown as skipped for unsaved changes stays skipped after Save All,
        // and a match another program adds after the preview is not replaced.
        let drafts = root.join("drafts");
        std::fs::create_dir_all(&drafts).unwrap();
        let [main, chapter, other] = ["main", "chapter", "other"].map(|name| drafts.join(format!("{name}.tex")));
        for (url, body) in [(&main, "alpha main\n"), (&chapter, "alpha chapter\n"), (&other, "alpha other\n")] {
            std::fs::write(url, body).unwrap();
        }
        show(&drafts, vec![main.clone(), chapter.clone(), other.clone()]);
        for url in [&chapter, &main] {
            let (tx, rx) = std::sync::mpsc::channel();
            state.borrow_mut().model.activate_document(url.clone(), tx);
            let Ok(crate::model::WorkspaceMessage::ActivateFinished { generation, root, result }) =
                rx.recv_timeout(Duration::from_secs(10))
            else {
                panic!("activation did not finish");
            };
            assert!(state.borrow_mut().model.finish_activate(generation, root, result).is_some());
            if url == &chapter {
                let session = state.borrow().model.registered_sessions[0].clone();
                let revision = session.snapshot().revision;
                session.apply(DocumentMutation::ReplaceText("alpha chapter UNSAVED\n".into()), revision).unwrap();
            }
        }
        set("alpha", "beta");
        widgets.toggles[2].set_active(false);
        state.borrow_mut().request_replace_preview();
        pump(&|| state.borrow().project_search.preview.is_some());
        let status = widgets.status.text();
        assert!(status.contains("Matches: 2 · Files: 2") && status.contains("Skipped (unsaved changes): 1"), "{status}");
        std::fs::write(&other, "alpha other\nalpha from a collaborator\n").unwrap();
        assert!(state.borrow_mut().model.persist_dirty_sessions().is_none());
        assert!(!state.borrow().model.unsaved_in_background(&chapter));
        state.borrow_mut().confirm_project_replace();
        replaced();
        assert_eq!(std::fs::read_to_string(&chapter).unwrap(), "alpha chapter UNSAVED\n", "a skipped chapter was written");
        assert_eq!(std::fs::read_to_string(&other).unwrap(), "alpha other\nalpha from a collaborator\n");
        let note = state.borrow().project_search.note.clone().unwrap_or_default();
        assert!(note.contains("Matches: 1 · Files: 1"), "{note}");
        assert!(note.contains("Not changed because it changed after the preview: other.tex"), "{note}");
        assert!(!note.contains("could not be read or saved"), "{note}");

        // LW-08: a preview is bound to the fields it showed. An edit to the
        // query, include or exclude field withdraws it at once, ahead of the
        // debounced scan, so a Replace in the same turn writes nothing. Replace
        // also compares the fields with the previewed ones, for an edit the
        // page never heard of.
        let filtered = root.join("filtered");
        std::fs::create_dir_all(&filtered).unwrap();
        let files = ["a", "b", "c"].map(|name| filtered.join(format!("{name}.tex")));
        let texts = || files.iter().map(|url| std::fs::read_to_string(url).unwrap()).collect::<Vec<_>>();
        for url in &files {
            std::fs::write(url, format!("red {}\n", url.file_stem().unwrap().to_string_lossy())).unwrap();
        }
        show(&filtered, files.to_vec());
        let quietly = |edit: &dyn Fn()| {
            STATE.with(|slot| slot.replace(None));
            edit();
            let typed = std::time::Instant::now();
            pump(&|| typed.elapsed() > Duration::from_millis(400));
            STATE.with(|slot| slot.replace(Some(state.clone())));
        };
        let preview = || {
            quietly(&|| {
                widgets.include.set_text("");
                widgets.exclude.set_text("");
            });
            set("red", "GREEN");
            state.borrow_mut().request_replace_preview();
            pump(&|| state.borrow().project_search.preview.is_some());
            assert!(widgets.confirm.is_visible());
        };
        let untouched = vec!["red a\n", "red b\n", "red c\n"];
        for (field, edit) in [(&widgets.exclude, "b.tex"), (&widgets.include, "a.tex"), (&widgets.query, "red b")] {
            preview();
            field.set_text(edit);
            assert!(!widgets.confirm.is_visible(), "Replace is still offered after {edit:?} was typed");
            state.borrow_mut().confirm_project_replace();
            assert_eq!(texts(), untouched, "Replace wrote what the edited {edit:?} no longer selects");
        }
        preview();
        quietly(&|| widgets.exclude.set_text("b.tex"));
        state.borrow_mut().confirm_project_replace();
        assert_eq!(texts(), untouched, "Replace used the previewed fields, not the ones shown");
        state.borrow_mut().request_replace_preview();
        pump(&|| state.borrow().project_search.preview.is_some());
        state.borrow_mut().confirm_project_replace();
        replaced();
        assert_eq!(texts(), ["GREEN a\n", "red b\n", "GREEN c\n"]);

        // LW-06: a project opened read-only takes no Replace, and says why.
        state.borrow_mut().model.read_write = false;
        set("GREEN", "BLUE");
        state.borrow_mut().request_replace_preview();
        pump(&|| state.borrow().project_search.preview.is_some());
        state.borrow_mut().confirm_project_replace();
        assert_eq!(texts(), ["GREEN a\n", "red b\n", "GREEN c\n"]);
        assert_eq!(state.borrow().project_search.note.as_deref(), Some(READ_ONLY_PROJECT));
        // LX-09: nor a Clean (the model refuses it; see clean_outputs).
        UI.with(|ui| ui.clean_action.replace(Some(gio::SimpleAction::new("clean", None))));
        let clean_enabled = || UI.with(|ui| ui.clean_action.borrow().as_ref().map(|a| a.is_enabled()));
        state.borrow().refresh_save_sensitivity();
        assert_eq!(clean_enabled(), Some(false), "Clean is offered in a read-only project");
        state.borrow_mut().model.read_write = true;
        state.borrow().refresh_save_sensitivity();
        assert_eq!(clean_enabled(), Some(true));

        // LW-33: Replace all reads, hashes and syncs closed files on a
        // worker, so the main loop keeps running. Each file is checked as
        // it is written: a file given unsaved edits, or changed on disk by
        // another program, after Confirm is left alone and the counts say so.
        use remote_core::MirrorWriteGate;
        let many = root.join("many");
        std::fs::create_dir_all(&many).unwrap();
        let count = 1000;
        let files: Vec<PathBuf> = (0..count)
            .map(|i| many.join(format!("f{i:04}.tex")))
            .collect();
        for (i, url) in files.iter().enumerate() {
            std::fs::write(url, format!("alpha {i}\n")).unwrap();
        }
        show(&many, files.clone());
        let (late_edit, late_disk) = (&files[700], &files[800]);
        let late_session = {
            let file = project_core::ProjectFile {
                document_id: tex_domain::StableDocumentID::new("f0700").unwrap(),
                path: tex_domain::NormalizedRelativePath::new("f0700.tex").unwrap(),
            };
            let mut st = state.borrow_mut();
            let session = st
                .model
                .registry
                .open(&many, &file, "alpha 700\n".into(), None)
                .unwrap();
            st.model.registered_sessions.push(session.clone());
            session
        };
        set("alpha", "omega");
        state.borrow_mut().request_replace_preview();
        pump(&|| state.borrow().project_search.preview.is_some());
        assert!(widgets
            .status
            .text()
            .contains(&format!("Matches: {count} · Files: {count}")));
        // A sync commit holds every write back, the worker's included.
        let gate = remote_core::MirrorWrites::shared();
        gate.begin_sync_commit();
        let started = std::time::Instant::now();
        state.borrow_mut().confirm_project_replace();
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "Confirm waited for the writes"
        );
        let beats = Rc::new(Cell::new(0u32));
        let heartbeat = {
            let beats = beats.clone();
            glib::timeout_add_local(Duration::from_millis(10), move || {
                beats.set(beats.get() + 1);
                glib::ControlFlow::Continue
            })
        };
        pump(&|| beats.get() >= 5);
        assert!(!state.borrow().project_search.replacing.is_empty());
        assert_eq!(
            std::fs::read_to_string(&files[0]).unwrap(),
            "alpha 0\n",
            "a write passed the held gate"
        );
        // Opened only after Confirm: one typed into, one left clean.
        let open_late = |name: &str, text: &str| {
            let file = project_core::ProjectFile {
                document_id: tex_domain::StableDocumentID::new(name).unwrap(),
                path: tex_domain::NormalizedRelativePath::new(&format!("{name}.tex")).unwrap(),
            };
            let mut st = state.borrow_mut();
            let session = st.model.registry.open(&many, &file, text.into(), None).unwrap();
            st.model.registered_sessions.push(session.clone());
            session
        };
        let (opened_typed, opened_clean) = (open_late("f0900", "alpha 900\n"), open_late("f0950", "alpha 950\n"));
        let revision = opened_typed.snapshot().revision;
        opened_typed
            .apply(DocumentMutation::ReplaceText("alpha 900 typed\n".into()), revision)
            .unwrap();
        // Late edits: unsaved text in an open file, new bytes from a delayed writer.
        let revision = late_session.snapshot().revision;
        late_session
            .apply(
                DocumentMutation::ReplaceText("alpha 700 typed\n".into()),
                revision,
            )
            .unwrap();
        std::fs::write(late_disk, "alpha 800 by another program\n").unwrap();
        gate.end_sync_commit();
        let (mut last, mut longest) = (std::time::Instant::now(), Duration::ZERO);
        let mut seen = beats.get();
        let deadline = std::time::Instant::now() + Duration::from_secs(120);
        while !state.borrow().project_search.replacing.is_empty() {
            assert!(
                std::time::Instant::now() < deadline,
                "Replace all did not finish"
            );
            glib::MainContext::default().iteration(true);
            if beats.get() != seen {
                seen = beats.get();
                longest = longest.max(last.elapsed());
                last = std::time::Instant::now();
            }
        }
        heartbeat.remove();
        assert!(
            longest < Duration::from_millis(500),
            "the main loop stalled for {longest:?}"
        );
        let note = state
            .borrow()
            .project_search
            .note
            .clone()
            .unwrap_or_default();
        assert!(
            note.contains(&format!("Matches: {} · Files: {}", count - 3, count - 3)),
            "{note}"
        );
        assert!(note.contains("Skipped (unsaved changes): 2"), "{note}");
        assert_eq!(
            std::fs::read_to_string(&files[900]).unwrap(),
            "alpha 900\n",
            "a file opened after Confirm lost its unsaved edits"
        );
        assert_eq!(opened_typed.snapshot().text.to_string(), "alpha 900 typed\n");
        assert_eq!(opened_clean.snapshot().text.to_string(), "omega 950\n", "the clean tab kept old text");
        assert!(
            note.contains("Not changed because it changed after the preview: f0800.tex"),
            "{note}"
        );
        assert_eq!(
            std::fs::read_to_string(late_edit).unwrap(),
            "alpha 700\n",
            "unsaved edits were overwritten"
        );
        assert_eq!(
            std::fs::read_to_string(late_disk).unwrap(),
            "alpha 800 by another program\n"
        );
        for (i, url) in files
            .iter()
            .enumerate()
            .filter(|(i, _)| ![700, 800, 900].contains(i))
        {
            assert_eq!(
                std::fs::read_to_string(url).unwrap(),
                format!("omega {i}\n")
            );
        }

        // Rename Label rewrites the other files on the same worker: a held
        // sync commit does not hold up the main loop.
        std::fs::write(&files[1], "\\label{sec:a}\n").unwrap();
        std::fs::write(&files[2], "See \\ref{sec:a}.\n").unwrap();
        gate.begin_sync_commit();
        #[allow(deprecated)]
        let dialog = gtk4::MessageDialog::new(
            None::<&gtk4::Window>,
            gtk4::DialogFlags::MODAL,
            gtk4::MessageType::Question,
            gtk4::ButtonsType::None,
            "",
        );
        state.borrow_mut().rename_prompt = Some((7, dialog, gtk4::Label::new(None)));
        let started = std::time::Instant::now();
        state
            .borrow_mut()
            .finish_rename_label(7, "sec:a", "sec:b", vec![files[1].clone(), files[2].clone()]);
        assert!(started.elapsed() < Duration::from_secs(1), "Rename Label waited for the writes");
        assert!(!state.borrow().project_search.replacing.is_empty());
        assert_eq!(std::fs::read_to_string(&files[1]).unwrap(), "\\label{sec:a}\n");
        gate.end_sync_commit();
        pump(&|| state.borrow().project_search.replacing.is_empty());
        assert_eq!(std::fs::read_to_string(&files[1]).unwrap(), "\\label{sec:b}\n");
        assert_eq!(std::fs::read_to_string(&files[2]).unwrap(), "See \\ref{sec:b}.\n");

        // A project closed while its Replace all and an overlapping Rename
        // Label run gets no more writes from either (LX-16: each holds its
        // own stop flag), and no report reaches the next project.
        set("omega", "delta");
        state.borrow_mut().request_replace_preview();
        pump(&|| state.borrow().project_search.preview.is_some());
        gate.begin_sync_commit();
        state.borrow_mut().confirm_project_replace();
        #[allow(deprecated)]
        let dialog = gtk4::MessageDialog::new(
            None::<&gtk4::Window>,
            gtk4::DialogFlags::MODAL,
            gtk4::MessageType::Question,
            gtk4::ButtonsType::None,
            "",
        );
        state.borrow_mut().rename_prompt = Some((8, dialog, gtk4::Label::new(None)));
        state
            .borrow_mut()
            .finish_rename_label(8, "sec:b", "sec:c", vec![files[1].clone(), files[2].clone()]);
        assert_eq!(state.borrow().project_search.replacing.len(), 2);
        state.borrow_mut().close_after_save();
        assert!(state.borrow().project_search.replacing.is_empty());
        gate.end_sync_commit();
        let settle = std::time::Instant::now();
        pump(&|| settle.elapsed() > Duration::from_millis(500));
        let delta = files
            .iter()
            .filter(|url| std::fs::read_to_string(url).unwrap().starts_with("delta"))
            .count();
        let relabelled = [&files[1], &files[2]]
            .iter()
            .filter(|url| std::fs::read_to_string(url).unwrap().contains("sec:c"))
            .count();
        // At most the one write each worker had already started.
        assert!(
            delta <= 1 && relabelled <= 1,
            "{delta} + {relabelled} files written after their project closed"
        );
        assert!(
            state.borrow().project_search.note.is_none(),
            "the closed project's report was shown"
        );
        STATE.with(|slot| slot.replace(None));
        let _ = std::fs::remove_dir_all(&root);
    }
}

#[cfg(all(test, target_os = "linux"))]
mod dotted_outline_gtk_tests {
    use super::*;

    #[test]
    #[ignore = "requires a GTK display (use xvfb-run)"]
    fn dotted_include_appears_in_real_gtk_project_outline() {
        let root = std::env::temp_dir().join(format!("pitex-dotted-gtk-{}", std::process::id()));
        for (name, directory) in [
            ("XDG_CONFIG_HOME", "config"),
            ("XDG_CACHE_HOME", "cache"),
            ("XDG_DATA_HOME", "data"),
            ("PI_CODING_AGENT_DIR", "pi"),
        ] {
            std::fs::create_dir_all(root.join(directory)).unwrap();
            std::env::set_var(name, root.join(directory));
        }
        std::env::set_var("PI_AGENT_PATH", "/usr/bin/false");
        let project = root.join("project");
        std::fs::create_dir_all(project.join("sections")).unwrap();
        let main = project.join("main.tex");
        std::fs::write(
            &main,
            "\\documentclass{article}\n\\begin{document}\n\\section{Intro}\n\\input{sections/3.1}\n\\end{document}\n",
        )
        .unwrap();
        std::fs::write(project.join("sections/3.1.tex"), "\\section{Three One}\n").unwrap();

        adw::init().unwrap();
        let app = adw::Application::builder().application_id("app.pitex.DottedOutline").build();
        app.register(None::<&gio::Cancellable>).unwrap();
        build_window(&app, "dotted-outline-test");
        let state = STATE.with(|slot| slot.borrow().as_ref().unwrap().clone());
        state.borrow_mut().open_selected(main);
        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        let context = glib::MainContext::default();
        while !matches!(state.borrow().model.phase, WorkspacePhase::Ready)
            || !state.borrow().model.outline_items.iter().any(|i| i.title == "Three One")
        {
            assert!(std::time::Instant::now() < deadline, "timed out waiting for Three One in outline");
            while context.pending() {
                context.iteration(false);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let titles: Vec<String> = state.borrow().model.outline_items.iter().map(|i| i.title.clone()).collect();
        assert_eq!(titles, ["Intro", "Three One"]);
        let outline_rows = UI.with(|ui| ui.outline_list.borrow().as_ref().map(|l| l.n_items()));
        assert_eq!(outline_rows, Some(2));

        state.borrow_mut().shutdown_agent();
        UI.with(|ui| {
            if let Some(window) = ui.window.borrow().as_ref() {
                window.close();
            }
        });
        let _ = std::fs::remove_dir_all(&root);
    }
}

#[cfg(all(test, target_os = "linux"))]
mod resolver_gtk_tests {
    use super::*;

    #[test]
    #[ignore = "requires a GTK display (use xvfb-run)"]
    fn open_document_with_absolute_links_keeps_its_folder_as_workspace_root() {
        let root = std::env::temp_dir().join(format!("pitex-abs-open-{}", std::process::id()));
        for (name, directory) in [
            ("XDG_CONFIG_HOME", "config"),
            ("XDG_CACHE_HOME", "cache"),
            ("XDG_DATA_HOME", "data"),
            ("PI_CODING_AGENT_DIR", "pi"),
        ] {
            std::fs::create_dir_all(root.join(directory)).unwrap();
            std::env::set_var(name, root.join(directory));
        }
        std::env::set_var("PI_AGENT_PATH", "/usr/bin/false");
        let paper = root.join("paper");
        let outside = root.join("outside");
        std::fs::create_dir_all(&paper).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let ext_bib = outside.join("library.bib");
        let ext_tex = outside.join("defs.tex");
        std::fs::write(&ext_bib, "@book{k, title={K}}\n").unwrap();
        std::fs::write(&ext_tex, "\\newcommand{\\foo}{bar}\n").unwrap();
        let main = paper.join("main.tex");
        std::fs::write(
            &main,
            format!(
                "\\documentclass{{article}}\n\\addbibresource{{{}}}\n\\input{{{}}}\n\\begin{{document}}\nHi.\n\\end{{document}}\n",
                ext_bib.display(),
                ext_tex.display(),
            ),
        )
        .unwrap();

        adw::init().unwrap();
        let app = adw::Application::builder().application_id("app.pitex.AbsRootOpen").build();
        app.register(None::<&gio::Cancellable>).unwrap();
        build_window(&app, "abs-root-open-test");
        let state = STATE.with(|slot| slot.borrow().as_ref().unwrap().clone());
        state.borrow_mut().open_selected(main.clone());
        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        let context = glib::MainContext::default();
        while !matches!(state.borrow().model.phase, WorkspacePhase::Ready) || state.borrow().editor.is_none() {
            assert!(std::time::Instant::now() < deadline, "timed out waiting for workspace open");
            while context.pending() {
                context.iteration(false);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let expected_root = crate::model::standardize(paper.clone());
        assert_eq!(state.borrow().model.project_url.as_ref(), Some(&expected_root));
        assert_eq!(state.borrow().model.project_files, vec![crate::model::standardize(main)]);

        state.borrow_mut().shutdown_agent();
        UI.with(|ui| {
            if let Some(window) = ui.window.borrow().as_ref() {
                window.close();
            }
        });
        let _ = std::fs::remove_dir_all(&root);
    }
}

#[cfg(all(test, unix))]
mod git_commit_ui_tests {
    use super::*;

    #[test]
    #[ignore = "requires a GTK display (use xvfb-run)"]
    fn commit_button_untracks_previously_committed_pitex_live() {
        let root = std::env::temp_dir().join(format!("pitex-git-commit-ui-{}", crate::model::uuid_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let root = std::fs::canonicalize(root).unwrap();
        struct Cleanup(PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.0); }
        }
        let _cleanup = Cleanup(root.clone());
        for (name, directory) in [
            ("XDG_CONFIG_HOME", "config"),
            ("XDG_DATA_HOME", "data"),
            ("XDG_CACHE_HOME", "cache"),
            ("XDG_RUNTIME_DIR", "run"),
            ("PI_CODING_AGENT_DIR", "pi"),
        ] {
            std::fs::create_dir_all(root.join(directory)).unwrap();
            std::env::set_var(name, root.join(directory));
        }
        let project = root.join("paper");
        std::fs::create_dir_all(project.join(".pitex-live/main")).unwrap();
        std::fs::write(project.join("main.tex"), "\\documentclass{article}\n\\begin{document}\nv1\n\\end{document}\n").unwrap();
        std::fs::write(project.join(".pitex-live/main/main.pdf"), b"old-pdf").unwrap();
        let git = |args: &[&str]| {
            let output = std::process::Command::new("git").args(args).current_dir(&project).output().unwrap();
            assert!(output.status.success(), "{args:?}: {}", String::from_utf8_lossy(&output.stderr));
            String::from_utf8_lossy(&output.stdout).into_owned()
        };
        git(&["init", "-q", "--initial-branch=main"]);
        git(&["config", "user.name", "Git UI Test"]);
        git(&["config", "user.email", "git-ui@example.invalid"]);
        git(&["add", "--all"]);
        git(&["commit", "-qm", "older pitex"]);
        std::fs::write(project.join(".pitex-live/.gitignore"), "*\n").unwrap();
        std::fs::write(project.join(".pitex-live/main/main.pdf"), b"fresh-pdf").unwrap();
        std::fs::write(project.join("main.tex"), "\\documentclass{article}\n\\begin{document}\nv2\n\\end{document}\n").unwrap();

        adw::init().unwrap();
        let app = adw::Application::builder().application_id("app.pitex.gitcommituitest").build();
        app.register(None::<&gio::Cancellable>).unwrap();
        build_window(&app, "git-commit-ui-test");
        let state = STATE.with(|slot| slot.borrow().as_ref().unwrap().clone());
        let context = glib::MainContext::default();
        let drive_until = |label: &str, cond: &dyn Fn() -> bool| {
            let deadline = std::time::Instant::now() + Duration::from_secs(15);
            while !cond() {
                assert!(std::time::Instant::now() < deadline, "timed out: {label}");
                while context.pending() { context.iteration(false); }
                std::thread::sleep(Duration::from_millis(5));
            }
        };

        state.borrow_mut().open_selected(project.clone());
        drive_until("project opened", &|| matches!(state.borrow().model.phase, WorkspacePhase::Ready));
        {
            let mut s = state.borrow_mut();
            s.model.console_section = ConsoleSection::Git;
            s.model.bottom_panel_visible = true;
            s.refresh_console_visibility();
            s.refresh_git();
        }
        drive_until("git status shows tracked changes", &|| {
            state.borrow().model.git_status.as_ref().is_some_and(|s| s.unstaged.len() == 2)
        });

        let view = UI.with(|ui| ui.git_commit_view.borrow().as_ref().unwrap().clone());
        let button = UI.with(|ui| ui.git_commit_button.borrow().as_ref().unwrap().clone());
        view.buffer().set_text("Update main");
        drive_until("commit button enabled", &|| button.is_sensitive());
        button.emit_clicked();
        drive_until("commit finished and refreshed clean", &|| {
            let s = state.borrow();
            !s.model.git_busy
                && s.model.git_commit_message.is_empty()
                && s.model.git_status.as_ref().is_some_and(|st| st.staged.is_empty() && st.unstaged.is_empty())
        });

        assert_eq!(state.borrow().model.git_error, None);
        assert_eq!(git(&["ls-files"]).lines().collect::<Vec<_>>(), vec!["main.tex"]);
        assert_eq!(std::fs::read(project.join(".pitex-live/main/main.pdf")).unwrap(), b"fresh-pdf");
        state.borrow_mut().shutdown_agent();
        UI.with(|ui| ui.window.borrow().as_ref().unwrap().close());
        app.quit();
    }

    #[test]
    fn next_pane_index_cycles_forward_backward_and_handles_empty() {
        assert_eq!(next_pane_index(None, 0, true), None);
        assert_eq!(next_pane_index(None, 3, true), Some(0));
        assert_eq!(next_pane_index(None, 3, false), Some(2));
        assert_eq!(next_pane_index(Some(0), 3, true), Some(1));
        assert_eq!(next_pane_index(Some(2), 3, true), Some(0));
        assert_eq!(next_pane_index(Some(0), 3, false), Some(2));
        assert_eq!(next_pane_index(Some(1), 3, false), Some(0));
        assert_eq!(next_pane_index(Some(0), 1, true), Some(0));
    }
}

/// Cyclic pane-focus index math for F6 / Shift+F6 across visible workspace panes.
pub(crate) fn next_pane_index(current: Option<usize>, count: usize, forward: bool) -> Option<usize> {
    if count == 0 {
        return None;
    }
    match current {
        Some(idx) if idx < count => Some((idx + if forward { 1 } else { count - 1 }) % count),
        _ => Some(if forward { 0 } else { count - 1 }),
    }
}

fn first_focusable_widget(root: &gtk4::Widget) -> Option<gtk4::Widget> {
    if !root.is_mapped() || !root.is_sensitive() {
        return None;
    }
    if root.is_focusable() && root.can_focus() {
        return Some(root.clone());
    }
    let mut child = root.first_child();
    while let Some(c) = child {
        if let Some(found) = first_focusable_widget(&c) {
            return Some(found);
        }
        child = c.next_sibling();
    }
    None
}

const ENV_MATCH_TAG: &str = "pitex-env-match";

#[cfg(test)]
mod env_match_tests {
    use super::*;

    #[test]
    #[ignore = "requires a GTK display (use xvfb-run -a dbus-run-session)"]
    fn highlights_matching_begin_and_end_environments() {
        let root = std::env::temp_dir().join(format!("pitex-env-match-{}", crate::model::uuid_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let tex = "\\begin{equation}\n  E = mc^2\n\\end{equation}\n";
        let main = root.join("main.tex");
        std::fs::write(&main, tex).unwrap();

        adw::init().unwrap();
        let app = adw::Application::builder().application_id("app.pitex.EnvMatchTest").build();
        app.register(None::<&gio::Cancellable>).unwrap();
        build_window(&app, "env-match-test");
        let state = STATE.with(|slot| slot.borrow().as_ref().unwrap().clone());
        state.borrow_mut().open_selected(main);
        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        let context = glib::MainContext::default();
        while !matches!(state.borrow().model.phase, WorkspacePhase::Ready) || state.borrow().editor.is_none() {
            assert!(std::time::Instant::now() < deadline, "timed out waiting for project");
            while context.pending() {
                context.iteration(false);
            }
            std::thread::sleep(Duration::from_millis(5));
        }

        let buffer = state.borrow().editor.as_ref().unwrap().buffer().clone();
        let begin_pos = buffer.iter_at_offset(3);
        buffer.place_cursor(&begin_pos);
        state.borrow().update_env_match();
        let tag = buffer.tag_table().lookup(ENV_MATCH_TAG).expect("env match tag created");
        assert!(buffer.iter_at_offset(0).has_tag(&tag), "\\begin start tagged");
        let end_start = tex.find("\\end{equation}").unwrap() as i32;
        assert!(buffer.iter_at_offset(end_start).has_tag(&tag), "\\end start tagged");
        assert!(!buffer.iter_at_offset(tex.find("E = mc^2").unwrap() as i32).has_tag(&tag), "body not tagged");

        let body_pos = buffer.iter_at_offset(tex.find("E = mc^2").unwrap() as i32);
        buffer.place_cursor(&body_pos);
        state.borrow().update_env_match();
        assert!(!buffer.iter_at_offset(0).has_tag(&tag), "tag cleared when caret leaves");
        assert!(!buffer.iter_at_offset(end_start).has_tag(&tag), "end tag cleared");

        state.borrow_mut().shutdown_agent();
        UI.with(|ui| {
            if let Some(window) = ui.window.borrow().as_ref() {
                window.close();
            }
        });
        let _ = std::fs::remove_dir_all(&root);
    }
}

#[cfg(test)]
mod vim_mode_tests {
    use super::*;

    #[test]
    #[ignore = "requires a GTK display (use xvfb-run -a dbus-run-session)"]
    fn vim_im_context_attaches_executes_write_and_detaches_cleanly() {
        let root = std::env::temp_dir().join(format!("pitex-vim-test-{}", crate::model::uuid_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let main = root.join("main.tex");
        std::fs::write(&main, "hello world\n").unwrap();

        adw::init().unwrap();
        let app = adw::Application::builder().application_id("app.pitex.VimModeTest").build();
        app.register(None::<&gio::Cancellable>).unwrap();
        build_window(&app, "vim-mode-test");
        let state = STATE.with(|slot| slot.borrow().as_ref().unwrap().clone());
        state.borrow_mut().open_selected(main.clone());
        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        let context = glib::MainContext::default();
        while !matches!(state.borrow().model.phase, WorkspacePhase::Ready) || state.borrow().editor.is_none() {
            assert!(std::time::Instant::now() < deadline, "timed out waiting for project");
            while context.pending() {
                context.iteration(false);
            }
            std::thread::sleep(Duration::from_millis(5));
        }

        // Off by default
        assert!(state.borrow().vim_im.borrow().is_none());
        // Enable Vim mode (disable auto-save and live compile so only :w can save).
        {
            let mut st = state.borrow_mut();
            st.store.set_auto_save(false);
            st.store.set_live_compile_enabled(false);
            st.store.set_vim_mode(true);
            st.apply_editor_preferences();
        }
        assert!(state.borrow().vim_im.borrow().is_some());
        assert_eq!(state.borrow().vim_status.borrow().as_str(), "NORMAL");
        // Dirty the buffer, then trigger Vim :w via execute-command (note:
        // GtkSourceVimIMContext::execute_command explicitly suppresses the
        // execute-command signal; typing `:w<CR>` emits execute-command).
        let edited = "hello vim\n";
        {
            let buf = state.borrow().editor.as_ref().unwrap().buffer().clone();
            buf.set_text(edited);
        }
        while context.pending() {
            context.iteration(false);
        }
        assert_eq!(std::fs::read_to_string(&main).unwrap(), "hello world\n");
        {
            let im = state.borrow().vim_im.borrow().as_ref().unwrap().0.clone();
            assert!(im.emit_by_name::<bool>("execute-command", &[&":w"]));
        }
        let save_deadline = std::time::Instant::now() + Duration::from_secs(10);
        while std::fs::read_to_string(&main).unwrap() != edited {
            assert!(
                std::time::Instant::now() < save_deadline,
                "timed out waiting for :w to save edited buffer to disk"
            );
            while context.pending() {
                context.iteration(false);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(std::fs::read_to_string(&main).unwrap(), edited);
        // Disable Vim mode
        {
            let mut st = state.borrow_mut();
            st.store.set_vim_mode(false);
            st.apply_editor_preferences();
        }
        assert!(state.borrow().vim_im.borrow().is_none());
        assert!(state.borrow().vim_status.borrow().is_empty());

        state.borrow_mut().shutdown_agent();
        UI.with(|ui| {
            if let Some(window) = ui.window.borrow().as_ref() {
                window.close();
            }
        });
        let _ = std::fs::remove_dir_all(&root);
    }
}

#[cfg(test)]
mod split_editor_tests {
    use super::*;

    #[test]
    #[ignore = "requires a GTK display (use xvfb-run -a dbus-run-session)"]
    fn toggle_split_shows_two_files_and_swaps_focus() {
        let root = std::env::temp_dir().join(format!("pitex-split-test-{}", crate::model::uuid_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let a = root.join("main.tex");
        let b = root.join("chapter.tex");
        std::fs::write(&a, "\\section{Main}\n").unwrap();
        std::fs::write(&b, "\\section{Chapter}\n").unwrap();

        adw::init().unwrap();
        let app = adw::Application::builder().application_id("app.pitex.SplitEditorTest").build();
        app.register(None::<&gio::Cancellable>).unwrap();
        build_window(&app, "split-editor-test");
        let state = STATE.with(|slot| slot.borrow().as_ref().unwrap().clone());
        state.borrow_mut().open_selected(a.clone());
        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        let context = glib::MainContext::default();
        while !matches!(state.borrow().model.phase, WorkspacePhase::Ready) || state.borrow().editor.is_none() {
            assert!(std::time::Instant::now() < deadline, "timed out waiting for project");
            while context.pending() {
                context.iteration(false);
            }
            std::thread::sleep(Duration::from_millis(5));
        }

        // Open split with main.tex in both panes: edit main.tex so it has an undo entry,
        // and verify same-document passive click places caret at the clicked offset.
        {
            let buf = state.borrow().editor.as_ref().unwrap().buffer().clone();
            buf.begin_user_action();
            let mut end = buf.end_iter();
            buf.insert(&mut end, "first paragraph\n");
            buf.end_user_action();
            assert!(buf.can_undo(), "edit in main.tex should be undoable");
        }
        while context.pending() {
            context.iteration(false);
        }
        state.borrow_mut().toggle_split_editor();
        assert!(state.borrow().editor_split.is_some());
        let same_doc_offset = 18usize;
        state.borrow_mut().focus_passive_pane_at(Some(same_doc_offset));
        {
            let buf = state.borrow().editor.as_ref().unwrap().buffer().clone();
            let caret = buf.iter_at_mark(&buf.get_insert()).offset() as usize;
            assert_eq!(caret, same_doc_offset, "same-document split click must place caret at clicked offset");
        }
        state.borrow_mut().activate_document(b.clone());
        while state.borrow().model.active_document_url.as_deref() != Some(crate::model::standardize(b.clone()).as_path()) {
            assert!(std::time::Instant::now() < deadline, "timed out activating chapter.tex");
            while context.pending() {
                context.iteration(false);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            state.borrow().editor_split.as_ref().map(|s| s.other.clone()),
            Some(crate::model::standardize(a.clone()))
        );
        // Focus passive pane at offset 20 -> suspends outgoing editor immediately,
        // then swaps main.tex back to active with its clicked caret and native undo intact.
        let cross_doc_offset = 20usize;
        state.borrow_mut().focus_passive_pane_at(Some(cross_doc_offset));
        assert!(
            !state.borrow().editor.as_ref().unwrap().view().is_editable(),
            "outgoing editor must be non-editable while passive pane activation is in flight"
        );
        while state.borrow().model.active_document_url.as_deref() != Some(crate::model::standardize(a.clone()).as_path()) {
            assert!(std::time::Instant::now() < deadline, "timed out swapping back to main.tex");
            while context.pending() {
                context.iteration(false);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            state.borrow().editor_split.as_ref().map(|s| s.other.clone()),
            Some(crate::model::standardize(b.clone()))
        );
        {
            let editor = state.borrow().editor.clone().unwrap();
            assert!(editor.view().is_editable(), "attached target editor must be editable");
            let caret = editor.buffer().iter_at_mark(&editor.buffer().get_insert()).offset() as usize;
            assert_eq!(caret, cross_doc_offset, "cross-document split click must restore clicked caret offset");
            assert!(editor.buffer().can_undo(), "switching back to main.tex must preserve its native undo stack");
            editor.buffer().undo();
            let (s, e) = editor.buffer().bounds();
            assert_eq!(editor.buffer().text(&s, &e, true).as_str(), "\\section{Main}\n");
        }
        // Toggle off closes passive pane.
        state.borrow_mut().toggle_split_editor();
        assert!(state.borrow().editor_split.is_none());

        state.borrow_mut().shutdown_agent();
        UI.with(|ui| {
            if let Some(window) = ui.window.borrow().as_ref() {
                window.close();
            }
        });
        let _ = std::fs::remove_dir_all(&root);

        typing_edits_only_what_changed_in_the_passive_pane();
    }

    /// P2: a typing pause must not rewrite the passive pane. The pane takes
    /// the edit itself when it shows the edited document, and nothing when it
    /// shows another one. Called by the test above, since GTK runs on one
    /// thread per process and each test gets its own.
    fn typing_edits_only_what_changed_in_the_passive_pane() {
        let root = std::env::temp_dir().join(format!("pitex-split-edit-test-{}", crate::model::uuid_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let a = root.join("main.tex");
        let b = root.join("chapter.tex");
        std::fs::write(&a, "Grüße 😀 from a long paper.\n".repeat(2_000)).unwrap();
        std::fs::write(&b, "\\section{Chapter}\n").unwrap();

        adw::init().unwrap();
        let app = adw::Application::builder().application_id("app.pitex.SplitEditTest").build();
        app.register(None::<&gio::Cancellable>).unwrap();
        build_window(&app, "split-edit-test");
        let state = STATE.with(|slot| slot.borrow().as_ref().unwrap().clone());
        let context = glib::MainContext::default();
        let drive = |label: &str, condition: &dyn Fn() -> bool| {
            let deadline = std::time::Instant::now() + Duration::from_secs(15);
            while !condition() {
                assert!(std::time::Instant::now() < deadline, "timed out: {label}");
                while context.pending() { context.iteration(false); }
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        state.borrow_mut().open_selected(a.clone());
        drive("project ready", &|| {
            matches!(state.borrow().model.phase, WorkspacePhase::Ready) && state.borrow().editor.is_some()
        });
        state.borrow_mut().toggle_split_editor();

        let passive = UI.with(|ui| ui.split_view.borrow().clone().unwrap());
        let text_of = |buffer: &gtk4::TextBuffer| buffer.text(&buffer.start_iter(), &buffer.end_iter(), true).to_string();
        let active_text = || text_of(state.borrow().editor.as_ref().unwrap().buffer().upcast_ref());
        assert_eq!(text_of(&passive.buffer()), active_text());
        // (chars inserted, chars deleted) in the passive pane since last taken.
        let edits = Rc::new(Cell::new((0, 0)));
        passive.buffer().connect_insert_text({
            let edits = edits.clone();
            move |_, _, text| edits.set((edits.get().0 + text.chars().count() as i32, edits.get().1))
        });
        passive.buffer().connect_delete_range({
            let edits = edits.clone();
            move |_, start, end| edits.set((edits.get().0, edits.get().1 + end.offset() - start.offset()))
        });
        let highlighted = || {
            let st = state.borrow();
            let shown = st.highlight.borrow().as_ref().map(|h| h.text().clone());
            shown.is_some_and(|text| text == active_text())
        };

        // Scrolled halfway down, the passive pane stays there.
        let scroll = passive.vadjustment().unwrap();
        drive("passive pane laid out", &|| {
            scroll.page_size() > 1.0 && scroll.upper() > 4.0 * scroll.page_size() && !context.pending()
        });
        scroll.set_value((scroll.upper() / 2.0).floor());
        let position = scroll.value();

        // One character after the emoji, then delete one umlaut.
        let buffer = state.borrow().editor.as_ref().unwrap().buffer().clone();
        buffer.insert(&mut buffer.iter_at_offset(7), "é");
        drive("insertion highlighted", &highlighted);
        assert_eq!(text_of(&passive.buffer()), active_text());
        assert_eq!(edits.take(), (1, 0), "one typed character must reach the passive pane as one character");
        buffer.delete(&mut buffer.iter_at_offset(2), &mut buffer.iter_at_offset(3));
        drive("deletion highlighted", &highlighted);
        assert_eq!(text_of(&passive.buffer()), active_text());
        assert_eq!(edits.take(), (0, 1));
        assert_eq!(scroll.value(), position, "typing must not scroll the passive pane");

        // Another document in the passive pane: typing leaves it alone.
        state.borrow_mut().activate_document(b.clone());
        drive("chapter.tex active", &|| {
            state.borrow().editor_path.as_deref() == Some(crate::model::standardize(b.clone()).as_path()) && highlighted()
        });
        let main_text = text_of(&passive.buffer());
        edits.take();
        let buffer = state.borrow().editor.as_ref().unwrap().buffer().clone();
        buffer.insert(&mut buffer.end_iter(), "x");
        drive("chapter edit highlighted", &highlighted);
        assert_eq!(text_of(&passive.buffer()), main_text);
        assert_eq!(edits.take(), (0, 0), "editing another document must not touch the passive pane");

        // Swapping panes shows the other document, with its unsaved edit.
        state.borrow_mut().focus_passive_pane();
        drive("main.tex active again", &|| {
            state.borrow().editor_path.as_deref() == Some(crate::model::standardize(a.clone()).as_path()) && highlighted()
        });
        assert_eq!(active_text(), main_text);
        assert_eq!(text_of(&passive.buffer()), "\\section{Chapter}\nx");

        state.borrow_mut().shutdown_agent();
        UI.with(|ui| {
            if let Some(window) = ui.window.borrow().as_ref() {
                window.close();
            }
        });
        let _ = std::fs::remove_dir_all(&root);
    }
}

#[cfg(test)]
mod git_ui_tests {
    use super::*;

    #[test]
    #[ignore = "requires a GTK display (use xvfb-run -a dbus-run-session)"]
    #[allow(deprecated)]
    fn git_stash_drop_dialog_and_dirty_blame_ui() {
        let root = std::env::temp_dir().join(format!(
            "pitex-git-ui-proof-{}",
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let main = root.join("main.tex");
        std::fs::write(&main, "\\documentclass{article}\n\\begin{document}\nBase.\n\\end{document}\n").unwrap();
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git").args(args).current_dir(&root).output().unwrap();
            assert!(out.status.success(), "git {:?} failed: {}", args, String::from_utf8_lossy(&out.stderr));
            String::from_utf8_lossy(&out.stdout).into_owned()
        };
        git(&["init"]);
        git(&["config", "user.email", "test@pitex.local"]);
        git(&["config", "user.name", "Pitex GTK Test"]);
        git(&["add", "main.tex"]);
        git(&["commit", "-m", "initial"]);
        std::fs::write(&main, "\\documentclass{article}\n\\begin{document}\nStashed.\n\\end{document}\n").unwrap();
        git(&["stash", "push", "-u", "-m", "my wip"]);

        let app = libadwaita::Application::builder()
            .application_id("org.pitex.test.gituiproof")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        connect_workspace_open_events(&app, "git-ui-proof");
        app.register(None::<&gio::Cancellable>).unwrap();
        app.activate();

        let state = STATE.with(|slot| slot.borrow().as_ref().unwrap().clone());
        let context = glib::MainContext::default();
        let drive = |label: &str, timeout: Duration, condition: &dyn Fn() -> bool| {
            let deadline = std::time::Instant::now() + timeout;
            loop {
                while context.pending() { context.iteration(false); }
                if condition() { break; }
                assert!(std::time::Instant::now() < deadline, "timed out: {label}");
                std::thread::sleep(Duration::from_millis(5));
            }
        };

        state.borrow_mut().open_selected(main.clone());
        drive("project ready", Duration::from_secs(15), &|| {
            matches!(state.borrow().model.phase, WorkspacePhase::Ready)
                && state.borrow().editor.is_some()
        });
        {
            let mut st = state.borrow_mut();
            st.model.console_section = crate::model::ConsoleSection::Git;
            st.model.bottom_panel_visible = true;
            st.model.refresh_git();
        }
        drive("stash list loaded", Duration::from_secs(10), &|| {
            !state.borrow().model.git_stashes.is_empty()
        });

        // #22: blame button is enabled when clean, disabled with explanation when dirty.
        let blame_sensitive = || {
            UI.with(|ui| ui.footer_blame_btn.borrow().as_ref().map(|b| b.is_sensitive()))
        };
        let blame_tooltip = || {
            UI.with(|ui| ui.footer_blame_btn.borrow().as_ref().and_then(|b| b.tooltip_text()).map(|s| s.to_string()))
        };
        assert_eq!(blame_sensitive(), Some(true));
        {
            let editor = state.borrow().editor.as_ref().unwrap().clone();
            let buf = editor.buffer();
            buf.begin_user_action();
            buf.insert(&mut buf.start_iter(), "% unsaved edit\n");
            buf.end_user_action();
        }
        drive("blame disabled when dirty", Duration::from_secs(5), &|| blame_sensitive() == Some(false));
        assert_eq!(
            blame_tooltip().as_deref(),
            Some(tr(state.borrow().language, "git.blame_unsaved").as_str())
        );

        // #7 + Drop Stash confirmation dialog: Cancel keeps stash, Accept drops it.
        let dialogs = || {
            gtk4::Window::list_toplevels()
                .into_iter()
                .filter_map(|w| w.downcast::<gtk4::MessageDialog>().ok())
                .collect::<Vec<_>>()
        };
        let entry = state.borrow().model.git_stashes[0].clone();
        state.borrow_mut().git_pending_stash_drop = Some(entry.clone());
        state.borrow_mut().git_stash_drop_dialog();
        drive("cancel dialog shown", Duration::from_secs(5), &|| !dialogs().is_empty());
        dialogs()[0].response(gtk4::ResponseType::Cancel);
        drive("cancel dialog closed", Duration::from_secs(5), &|| dialogs().is_empty());
        assert!(!git(&["stash", "list"]).trim().is_empty(), "Cancel must not drop the stash");

        state.borrow_mut().git_pending_stash_drop = Some(entry);
        state.borrow_mut().git_stash_drop_dialog();
        drive("accept dialog shown", Duration::from_secs(5), &|| !dialogs().is_empty());
        dialogs()[0].response(gtk4::ResponseType::Accept);
        drive("stash dropped after Accept", Duration::from_secs(10), &|| {
            !state.borrow().model.git_busy && git(&["stash", "list"]).trim().is_empty()
        });

        state.borrow_mut().shutdown_agent();
        UI.with(|ui| {
            if let Some(window) = ui.window.borrow().as_ref() {
                window.close();
            }
        });
        let _ = std::fs::remove_dir_all(&root);
    }
}

#[cfg(test)]
mod markdown_split_tests {
    use super::*;

    #[test]
    #[ignore = "requires a GTK display (use xvfb-run -a dbus-run-session)"]
    fn markdown_rehighlight_updates_conflict_banner_and_split_pane() {
        let root = std::env::temp_dir().join(format!("pitex-md-split-test-{}", crate::model::uuid_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let md = root.join("notes.md");
        let conflicted = "# Notes\n<<<<<<< HEAD\nours\n=======\ntheirs\n>>>>>>> branch\n";
        std::fs::write(&md, conflicted).unwrap();

        adw::init().unwrap();
        let app = adw::Application::builder().application_id("app.pitex.MarkdownSplitTest").build();
        app.register(None::<&gio::Cancellable>).unwrap();
        build_window(&app, "md-split-test");
        let state = STATE.with(|slot| slot.borrow().as_ref().unwrap().clone());
        state.borrow_mut().open_selected(md);
        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        let context = glib::MainContext::default();
        while !matches!(state.borrow().model.phase, WorkspacePhase::Ready) || state.borrow().editor.is_none() {
            assert!(std::time::Instant::now() < deadline, "timed out waiting for project");
            while context.pending() {
                context.iteration(false);
            }
            std::thread::sleep(Duration::from_millis(5));
        }

        let banner_visible = || {
            UI.with(|ui| ui.merge_conflict_banner.borrow().as_ref().unwrap().is_visible())
        };
        assert!(banner_visible(), "conflict banner should be visible for conflicted Markdown");

        state.borrow_mut().toggle_split_editor();
        let updated = "# Notes\nresolved\n";
        {
            let buf = state.borrow().editor.as_ref().unwrap().buffer().clone();
            buf.set_text(updated);
        }
        state.borrow_mut().rehighlight();
        let passive_text = UI.with(|ui| {
            let view = ui.split_view.borrow().clone().unwrap();
            let buf = view.buffer();
            buf.text(&buf.start_iter(), &buf.end_iter(), true).to_string()
        });
        assert_eq!(passive_text, updated, "passive split pane must sync after Markdown edit");
        assert!(!banner_visible(), "conflict banner should hide once Markdown conflict is resolved");

        state.borrow_mut().shutdown_agent();
        UI.with(|ui| {
            if let Some(window) = ui.window.borrow().as_ref() {
                window.close();
            }
        });
        let _ = std::fs::remove_dir_all(&root);
    }
}

#[cfg(test)]
mod fold_multi_cursor_tests {
    use super::*;

    fn drain() {
        let context = glib::MainContext::default();
        while context.pending() {
            context.iteration(false);
        }
    }

    fn open(name: &str, source: &str) -> (Rc<RefCell<AppState>>, std::path::PathBuf) {
        let root = std::env::temp_dir().join(format!("pitex-fold-mc-test-{}", crate::model::uuid_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let main = root.join("main.tex");
        std::fs::write(&main, source).unwrap();

        adw::init().unwrap();
        let app = adw::Application::builder().application_id(format!("app.pitex.FoldMultiCursorTest.{name}")).build();
        app.register(None::<&gio::Cancellable>).unwrap();
        build_window(&app, "fold-mc-test");
        let state = STATE.with(|slot| slot.borrow().as_ref().unwrap().clone());
        state.borrow_mut().open_selected(main);
        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        while !matches!(state.borrow().model.phase, WorkspacePhase::Ready) || state.borrow().editor.is_none() {
            assert!(std::time::Instant::now() < deadline, "timed out waiting for project");
            drain();
            std::thread::sleep(Duration::from_millis(5));
        }
        (state, root)
    }

    fn close(state: Rc<RefCell<AppState>>, root: std::path::PathBuf) {
        state.borrow_mut().shutdown_agent();
        UI.with(|ui| {
            if let Some(window) = ui.window.borrow().as_ref() {
                window.close();
            }
        });
        let _ = std::fs::remove_dir_all(&root);
    }

    fn text(buf: &sourceview5::Buffer) -> String {
        let (start, end) = buf.bounds();
        buf.text(&start, &end, true).to_string()
    }

    /// One test: GTK allows only the thread that initialized it, and CI runs
    /// this module in one process.
    #[test]
    #[ignore = "requires a GTK display (use xvfb-run -a dbus-run-session)"]
    fn folds_and_multi_cursor_selections_keep_edits_visible() {
        fold_all_collapses_multi_cursor_carets_in_hidden_body();
        collapsing_the_section_around_the_caret_keeps_the_caret_visible();
        occurrences_in_folded_text_unfold_it_before_editing();
        delimiters_typed_into_several_selections_reach_each_one();
        return_on_item_lines_with_several_carets_reaches_each_one();
        a_minute_tick_keeps_the_commit_rows();
        save_right_after_a_key_writes_that_key();
        a_tab_switch_and_a_rename_keep_undo_caret_scroll_and_folds();
        jumps_and_find_open_the_fold_they_land_in();
        replace_all_reaches_folded_text();
        a_block_typed_above_takes_no_fold_over();
        a_diff_over_the_editor_blocks_edits_to_the_document_behind_it();
        accepting_a_merge_side_keeps_the_place();
        updated_references_keep_the_caret();
        own_colors_show_as_custom_in_the_theme_row();
        the_first_window_leaves_room_for_the_preview();
    }

    fn drive_until(label: &str, mut condition: impl FnMut() -> bool) {
        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        while !condition() {
            assert!(std::time::Instant::now() < deadline, "timed out: {label}");
            drain();
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn editor(state: &Rc<RefCell<AppState>>) -> Rc<GtkEditorAdapter> {
        state.borrow().editor.as_ref().unwrap().clone()
    }

    fn caret_line(state: &Rc<RefCell<AppState>>) -> usize {
        let buffer = editor(state).buffer().clone();
        let line = buffer.iter_at_mark(&buffer.get_insert()).line() as usize;
        line
    }

    fn top_line(state: &Rc<RefCell<AppState>>) -> i32 {
        let view = editor(state).view().clone();
        view.line_at_y(view.visible_rect().y()).0.line()
    }

    /// The first visible line once a scroll and its animation have ended.
    fn settled_top(state: &Rc<RefCell<AppState>>) -> i32 {
        let (mut top, mut since) = (top_line(state), std::time::Instant::now());
        drive_until("the view stops scrolling", || since.elapsed() > Duration::from_millis(400) || {
            let now = top_line(state);
            if now != top {
                (top, since) = (now, std::time::Instant::now());
            }
            false
        });
        top
    }

    fn cover_with_diff(state: &Rc<RefCell<AppState>>, covered: bool) {
        let mut st = state.borrow_mut();
        st.model.git_diff = covered.then(|| crate::model::GitDiff {
            id: 1,
            source: crate::model::GitDiffSource::WorkingTree { staged: false },
            file: None,
            sections: None,
            error: None,
        });
        st.refresh_git_diff();
    }

    fn a_tab_switch_and_a_rename_keep_undo_caret_scroll_and_folds() {
        let lines: String = (0..400).map(|i| format!("line {i}\n")).collect();
        let source = format!("\\section{{A}}\nhidden\n\\section{{B}}\n{lines}");
        let (state, root) = open("TabSwitch", &source);
        let other = root.join("other.tex");
        std::fs::write(&other, "other\n").unwrap();
        state.borrow_mut().model.rescan_project();
        let fold = || state.borrow().fold.clone().unwrap();
        fold().recompute();
        fold().toggle(0);
        state.borrow_mut().jump_to(300, 0, false);
        editor(&state).buffer().insert_interactive_at_cursor("EDIT ", true);
        let (edited, top) = (text(editor(&state).buffer()), Cell::new(settled_top(&state)));
        assert!(top.get() > 200, "the edited line is on screen");

        let show = |name: &str| {
            let url = crate::model::standardize(root.join(name));
            state.borrow_mut().activate_document(url.clone());
            drive_until(name, || state.borrow().editor_path.as_ref() == Some(&url));
        };
        let check = |what: &str| {
            assert_eq!(caret_line(&state), 299, "{what}: the caret");
            drive_until(&format!("{what}: the scroll position"), || (top_line(&state) - top.get()).abs() <= 1);
            assert!(fold().is_line_hidden(1), "{what}: the fold");
            assert!(!fold().is_line_hidden(3), "{what}: an unfolded section");
        };
        show("other.tex");
        assert_eq!(text(editor(&state).buffer()), "other\n");
        show("main.tex");
        check("tab switch");
        show("other.tex");
        state.borrow_mut().open_at(crate::model::standardize(root.join("main.tex")), 100, 0);
        drive_until("a jump from another tab lands on screen", || {
            state.borrow().editor_path.as_ref().is_some_and(|p| p.ends_with("main.tex")) && (60..=100).contains(&top_line(&state))
        });
        state.borrow_mut().jump_to(300, 0, false);
        top.set(settled_top(&state));

        // The open document moves in the sidebar.
        let renamed = root.join("renamed.tex");
        std::fs::rename(root.join("main.tex"), &renamed).unwrap();
        state.borrow_mut().finish_after_moves(&[(root.join("main.tex"), renamed.clone())], false);
        drive_until("the renamed document", || {
            state.borrow().editor_path.as_ref() == Some(&crate::model::standardize(renamed.clone()))
        });
        check("rename");

        // One editor listens to the kept buffer, so one Return adds one line.
        let buffer = editor(&state).buffer().clone();
        assert_eq!(text(&buffer), edited);
        buffer.undo();
        assert_eq!(text(&buffer), source, "Undo takes back the edit made before the switch");
        assert_eq!(state.borrow().active_session.as_ref().unwrap().snapshot().text, source);

        // A closed document lets go of its buffer.
        show("other.tex");
        let kept = buffer.downgrade();
        drop(buffer);
        let closed = crate::model::standardize(renamed);
        state.borrow_mut().model.close_document(&closed);
        std::fs::write(root.join("third.tex"), "third\n").unwrap();
        state.borrow_mut().model.rescan_project();
        show("third.tex");
        drive_until("the closed document's buffer is freed", || kept.upgrade().is_none());
        close(state, root);
    }

    fn jumps_and_find_open_the_fold_they_land_in() {
        let source = "\\section{A}\nalpha\n\\subsection{Inner}\nbeta target\n\\section{B}\nlast\n";
        let (state, root) = open("JumpIntoFold", source);
        let fold = state.borrow().fold.clone().unwrap();
        fold.recompute();
        let jumps: [(&str, fn(&Rc<RefCell<AppState>>)); 3] = [
            ("Go to Line", |state| state.borrow_mut().jump_to(4, 0, false)),
            ("Find", |state| search_step(state, "target", true)),
            ("a click in the split pane", |state| state.borrow().place_caret(Some(40))),
        ];
        for (name, jump) in jumps {
            editor(&state).buffer().place_cursor(&editor(&state).buffer().start_iter());
            fold.set_all_folded(true);
            assert!(fold.is_line_hidden(3), "{name}");
            jump(&state);
            assert_eq!(caret_line(&state), 3, "{name}");
            assert!(!fold.is_line_hidden(3), "{name} left the caret in hidden text");
            assert!(fold.is_line_hidden(5), "{name}: another fold stays");
        }
        close(state, root);
    }

    fn replace_all_reaches_folded_text() {
        let (state, root) = open("ReplaceInFold", "\\section{A}\nword one\nword two\n\\section{B}\nword three\n");
        let fold = state.borrow().fold.clone().unwrap();
        fold.recompute();
        fold.toggle(0);
        let count = || UI.with(|ui| ui.search_count.borrow().as_ref().unwrap().text().to_string());
        state.borrow().search.as_ref().unwrap().set_query("word");
        drive_until("the matches in the fold are counted", || count() == "0 / 3");
        search_replace_all(&state, "word", "TERM");
        assert_eq!(text(editor(&state).buffer()), "\\section{A}\nTERM one\nTERM two\n\\section{B}\nTERM three\n");
        close(state, root);
    }

    fn a_block_typed_above_takes_no_fold_over() {
        let block = |body: &str| format!("\\begin{{equation}}\n{body}\n\\end{{equation}}\n");
        let (state, root) = open("FoldBelow", &format!("top\n{}{}{}", block("first"), block("second"), block("third")));
        let fold = state.borrow().fold.clone().unwrap();
        let buffer = editor(&state).buffer().clone();
        fold.recompute();
        fold.toggle(4);
        let hidden = || -> Vec<String> {
            text(&buffer).lines().enumerate().filter(|(i, l)| fold.is_line_hidden(*i) && !l.starts_with('\\')).map(|(_, l)| l.into()).collect()
        };
        assert_eq!(hidden(), ["second"]);
        for at in [0, 1] {
            buffer.place_cursor(&buffer.iter_at_line(at).unwrap());
            buffer.insert_at_cursor(&block("new"));
            fold.recompute();
            assert_eq!(hidden(), ["second"], "typed at line {at}");
        }
        // Its own header line changes: the block opens.
        let header = text(&buffer).lines().position(|l| l == "second").unwrap() as i32 - 1;
        buffer.insert(&mut buffer.iter_at_line(header).unwrap(), "x");
        fold.recompute();
        assert!(hidden().is_empty());
        close(state, root);
    }

    fn a_diff_over_the_editor_blocks_edits_to_the_document_behind_it() {
        let source = "alpha one\n<<<<<<< HEAD\nmine\n=======\ntheirs\n>>>>>>> branch\nalpha two\n";
        let (state, root) = open("BehindDiff", source);
        let figure = root.join("plot.png");
        std::fs::write(&figure, b"png").unwrap();
        let sensitive = || {
            UI.with(|ui| {
                [
                    ui.replace_row.borrow().as_ref().unwrap().is_sensitive(),
                    ui.merge_conflict_banner.borrow().as_ref().unwrap().is_sensitive(),
                    ui.todo_add_button.borrow().as_ref().unwrap().is_sensitive(),
                ]
            })
        };
        let edits: [(&str, fn(&Rc<RefCell<AppState>>, &Path)); 5] = [
            ("Replace", |state, _| search_replace(state, "alpha", "OMEGA")),
            ("Replace All", |state, _| search_replace_all(state, "alpha", "OMEGA")),
            ("a merge side", |state, _| state.borrow_mut().resolve_editor_conflict_action(git_core::GitConflictChoice::Current)),
            ("TODO +", |state, _| state.borrow_mut().add_todo_action()),
            ("an inserted file", |state, figure| {
                state.borrow_mut().handle_editor_file_drop(&[figure.to_path_buf()], None);
            }),
        ];
        let buffer = editor(&state).buffer().clone();
        for (name, edit) in edits {
            buffer.set_text(source);
            buffer.select_range(&buffer.iter_at_offset(0), &buffer.iter_at_offset(5));
            cover_with_diff(&state, true);
            assert_eq!(sensitive(), [false; 3], "{name}");
            edit(&state, &figure);
            assert_eq!(text(&buffer), source, "{name} changed the hidden document");
            cover_with_diff(&state, false);
            assert_eq!(sensitive(), [true; 3], "{name}");
            edit(&state, &figure);
            assert_ne!(text(&buffer), source, "{name} works again without the diff");
        }
        close(state, root);
    }

    fn accepting_a_merge_side_keeps_the_place() {
        let lines = |range: std::ops::RangeInclusive<u32>| range.map(|i| format!("line {i}\n")).collect::<String>();
        let conflict = "<<<<<<< HEAD\nmine\n=======\ntheirs\n>>>>>>> branch\n";
        let (state, root) = open("MergePlace", &format!("{}{conflict}{}", lines(1..=150), lines(151..=300)));
        state.borrow_mut().jump_to(152, 0, false);
        let top = settled_top(&state);
        state.borrow_mut().resolve_editor_conflict_action(git_core::GitConflictChoice::Incoming);
        assert_eq!(text(editor(&state).buffer()), format!("{}theirs\n{}", lines(1..=150), lines(151..=300)));
        assert_eq!(caret_line(&state), 150, "the caret is on the accepted line");
        let shown = settled_top(&state);
        assert!((shown - top).abs() <= 5, "the view stayed near line {top}, not {shown}");
        editor(&state).buffer().undo();
        assert!(text(editor(&state).buffer()).contains(conflict), "one Undo brings the conflict back");
        close(state, root);
    }

    fn updated_references_keep_the_caret() {
        let source = "\\input{a}\nbetween\n\\input{a}\n";
        let (state, root) = open("RefCaret", source);
        let buffer = editor(&state).buffer().clone();
        buffer.place_cursor(&buffer.iter_at_line_offset(1, 3).unwrap());
        let updated = source.replace("{a}", "{chapters/a}");
        let file = state.borrow().model.active_document_url.clone().unwrap();
        state.borrow_mut().apply_reference_updates(vec![crate::workspace_ops::FileReferenceUpdate {
            file,
            original_text: source.into(),
            updated_text: updated.clone(),
            replacements: 2,
        }]);
        assert_eq!(text(&buffer), updated);
        let caret = buffer.iter_at_mark(&buffer.get_insert());
        assert_eq!((caret.line(), caret.line_offset()), (1, 3));
        close(state, root);
    }

    fn own_colors_show_as_custom_in_the_theme_row() {
        use crate::settings::{AppearanceColorRole, AppearanceThemePreset};
        let (state, root) = open("ThemeRow", "x\n");
        {
            let mut st = state.borrow_mut();
            let AppState { appearance, store, .. } = &mut *st;
            appearance.apply_preset(store.prefs_mut(), AppearanceThemePreset::Dark);
            appearance.set_color(store.prefs_mut(), AppearanceColorRole::ALL[4], "#FF0000");
        }
        let window = UI.with(|ui| ui.window.borrow().as_ref().unwrap().clone());
        crate::panes::show_settings(&state, window.upcast_ref());
        let title = tr(state.borrow().language, "settings.appearance.theme");
        let row = gtk4::Window::list_toplevels()
            .into_iter()
            .find_map(|top| {
                let mut stack = vec![top];
                while let Some(widget) = stack.pop() {
                    if let Some(row) = widget.downcast_ref::<adw::ComboRow>().filter(|row| row.title() == title) {
                        return Some(row.clone());
                    }
                    let mut child = widget.first_child();
                    while let Some(c) = child {
                        child = c.next_sibling();
                        stack.push(c);
                    }
                }
                None
            })
            .expect("the theme row");
        let shown = || row.selected_item().and_downcast::<gtk4::StringObject>().map(|s| s.string().to_string());
        let stored = || {
            let st = state.borrow();
            st.appearance.matching_preset(st.store.prefs())
        };
        assert_eq!((shown().as_deref(), stored()), (Some("Custom"), None));
        row.set_selected(0);
        assert_eq!(stored(), Some(AppearanceThemePreset::ALL[0]), "the first theme applies");
        let presets = AppearanceThemePreset::ALL.len() as u32;
        drive_until("Custom leaves the list", || row.model().unwrap().n_items() == presets);
        assert_eq!(shown().as_deref(), Some(AppearanceThemePreset::ALL[0].title()));
        close(state, root);
    }

    fn the_first_window_leaves_room_for_the_preview() {
        let (state, root) = open("FirstWindow", "x\n");
        let window = UI.with(|ui| ui.window.borrow().as_ref().unwrap().clone());
        window.present();
        drive_until("the window has its default size", || window.width() >= 1200);
        let (outer, inner) = UI.with(|ui| (ui.outer_paned.borrow().clone().unwrap(), ui.inner_paned.borrow().clone().unwrap()));
        let widths = [outer.start_child().unwrap(), inner.start_child().unwrap(), inner.end_child().unwrap()].map(|w| w.width());
        let [sidebar, editor, preview] = widths;
        assert!(sidebar <= 320 && editor >= 500 && preview >= 380, "sidebar, editor, preview: {widths:?}");
        close(state, root);
    }

    /// R9L-09: a new minute updates the commit ages in place; rebuilding the
    /// rows would tear down a context menu open on one of them.
    fn a_minute_tick_keeps_the_commit_rows() {
        let (state, root) = open("GitMinute", "x\n");
        let commit = git_core::GitCommit {
            hash: "abc1234".into(),
            subject: "subject".into(),
            author: "me".into(),
            committed_at: glib::real_time() / 1_000_000 - 90,
            refs: vec![],
            is_head: true,
            full_hash: "abc1234abc1234abc1234abc1234abc1234abc12".into(),
            message: "subject".into(),
        };
        // The project's own first Git read lands first (not a repository).
        for _ in 0..60 {
            drain();
            std::thread::sleep(Duration::from_millis(10));
        }
        let stage = |state: &Rc<RefCell<AppState>>| {
            let mut st = state.borrow_mut();
            st.model.console_section = ConsoleSection::Git;
            st.model.bottom_panel_visible = true;
            st.model.git_status = Some(std::sync::Arc::new(git_core::parse_status("## main\0", root.to_str().unwrap())));
            st.model.git_commits = vec![commit.clone()];
        };
        stage(&state);
        state.borrow().refresh_console_visibility();
        drain();
        stage(&state);
        state.borrow().refresh_git_panel();
        drain();
        let list = UI.with(|ui| ui.git_graph_list.borrow().clone()).expect("commit list");
        let row = list.row_at_index(0).expect("commit row");
        let age = || {
            let mut found = None;
            let mut stack = vec![row.clone().upcast::<gtk4::Widget>()];
            while let Some(widget) = stack.pop() {
                if widget.widget_name() == "pitex.git.commit.subtitle" {
                    found = widget.clone().downcast::<gtk4::Label>().ok().map(|l| l.text().to_string());
                }
                let mut child = widget.first_child();
                while let Some(c) = child {
                    child = c.next_sibling();
                    stack.push(c);
                }
            }
            found.expect("age label")
        };
        // A stale label stands in for one rendered a minute ago.
        let label_text = age();
        UI.with(|ui| ui.git_rendered_graph_state.borrow_mut().3 -= 1);
        stage(&state);
        state.borrow().refresh_git_panel();
        drain();
        assert_eq!(list.row_at_index(0).as_ref(), Some(&row), "the row survived the minute tick");
        assert!(row.root().is_some());
        assert_eq!(age(), label_text, "the age is recomputed in place");
        assert_eq!(UI.with(|ui| ui.git_rendered_graph_state.borrow().3), glib::real_time() / 60_000_000);
        close(state, root);
    }

    /// R9L-08: Return on `\\item` lines with two carets belongs to the
    /// multi-cursor controller, not to the single-caret list continuation.
    fn return_on_item_lines_with_several_carets_reaches_each_one() {
        let source = "\\item a\n\\item b\n";
        let (state, root) = open("ItemMulti", source);
        let (view, buf, mc) = {
            let st = state.borrow();
            let editor = st.editor.as_ref().unwrap();
            (editor.view().clone(), editor.buffer().clone(), st.multi_cursor.clone().unwrap())
        };
        buf.place_cursor(&buf.iter_at_offset(7));
        mc.toggle_caret_at(15);
        assert!(mc.is_multi());
        assert!(press(&view, gdk::Key::Return));
        assert_eq!(text(&buf), "\\item a\n\n\\item b\n\n");
        assert!(mc.is_multi(), "both carets remain");
        close(state, root);
    }

    /// Runs the view's capture-phase key controllers in GTK's dispatch
    /// order (newest first, as `observe_controllers` lists them) until one
    /// stops the key.
    fn press(view: &sourceview5::View, key: gdk::Key) -> bool {
        use glib::translate::IntoGlib;
        let controllers = view.observe_controllers();
        (0..controllers.n_items())
            .filter_map(|i| controllers.item(i).and_downcast::<gtk4::EventControllerKey>())
            .filter(|keys| keys.propagation_phase() == gtk4::PropagationPhase::Capture)
            .any(|keys| keys.emit_by_name::<bool>("key-pressed", &[&key.into_glib(), &0u32, &gdk::ModifierType::empty()]))
    }

    /// LW-15: with auto-pairing on, a delimiter typed into two selections
    /// goes to the multi-cursor controller once, like a letter does.
    fn delimiters_typed_into_several_selections_reach_each_one() {
        let source = "alpha and alpha\n";
        let (state, root) = open("AutoPairMulti", source);
        state.borrow_mut().store.settings.editor.completes_delimiters = true;
        let (view, buf, mc) = {
            let st = state.borrow();
            let editor = st.editor.as_ref().unwrap();
            (editor.view().clone(), editor.buffer().clone(), st.multi_cursor.clone().unwrap())
        };
        for (key, typed) in [(gdk::Key::braceleft, "{"), (gdk::Key::parenleft, "("), (gdk::Key::x, "x")] {
            buf.select_range(&buf.iter_at_offset(0), &buf.iter_at_offset(5));
            mc.add_next_occurrence();
            assert_eq!(mc.ranges(), vec![0..5, 10..15], "{typed}: both occurrences are selected");
            assert!(press(&view, key), "{typed}: a controller took the key");
            assert_eq!(text(&buf), format!("{typed} and {typed}\n"), "{typed}");
            assert!(mc.is_multi(), "{typed}: both carets remain");
            buf.undo();
            assert_eq!(text(&buf), source, "{typed}: one Undo restores both selections");
            mc.clear();
        }
        // One selection still wraps.
        buf.select_range(&buf.iter_at_offset(0), &buf.iter_at_offset(5));
        assert!(press(&view, gdk::Key::braceleft));
        assert_eq!(text(&buf), "{alpha} and alpha\n");

        close(state, root);
    }

    /// LW-12: Ctrl+S right after a key, before any idle runs, finds the
    /// registered Save enabled and writes the key.
    fn save_right_after_a_key_writes_that_key() {
        let source = "alpha and alpha\n";
        let (state, root) = open("SaveAfterKey", source);
        let main = root.join("main.tex");
        let buf = state.borrow().editor.as_ref().unwrap().buffer().clone();
        let window = UI.with(|ui| ui.window.borrow().as_ref().unwrap().clone());
        let save = UI.with(|ui| ui.save_action.borrow().as_ref().unwrap().clone());
        drain();
        assert!(!save.is_enabled(), "a clean document has nothing to save");

        buf.place_cursor(&buf.start_iter());
        buf.insert_interactive_at_cursor("z", true);
        assert!(save.is_enabled(), "Save waits for an idle after the key");
        WidgetExt::activate_action(&window, "win.save", None).unwrap();
        state.borrow_mut().model.wait_for_pending_writes();
        assert_eq!(std::fs::read_to_string(&main).unwrap(), "zalpha and alpha\n");
        drain();
        assert_eq!(state.borrow().model.document_snapshot.as_ref().unwrap().save_state, DocumentSaveState::Clean);
        assert!(!save.is_enabled());

        // A conflicted document stays unsaveable after a key.
        let session = state.borrow().active_session.clone().unwrap();
        session
            .apply_text_neutral(DocumentMutation::RecordExternalChange {
                observed_disk_hash: Some(document_session_core::DiskContentHash::hashing("external")),
            })
            .unwrap();
        drain();
        buf.insert_interactive_at_cursor("y", true);
        assert!(session.snapshot().text.to_string().starts_with("zy"), "the key reached the session");
        assert!(!save.is_enabled(), "a conflicted document cannot be saved");
        drain();

        // So does a read-only project.
        let clean = state.borrow().model.registered_sessions[0].clone();
        let file = project_core::ProjectFile {
            document_id: clean.document_id().clone(),
            path: clean.path().clone(),
        };
        let read_only = DocumentSession::new(&file, "read only\n".into(), None);
        {
            let mut st = state.borrow_mut();
            st.model.read_write = false;
            st.model.document_snapshot = Some(read_only.snapshot());
            st.attach_session(read_only.clone());
        }
        drain();
        let buf = state.borrow().editor.as_ref().unwrap().buffer().clone();
        buf.insert(&mut buf.end_iter(), "y");
        assert_eq!(read_only.snapshot().save_state, DocumentSaveState::Dirty, "the key reached the session");
        assert!(!save.is_enabled(), "a read-only project cannot be saved");

        close(state, root);
    }

    fn fold_all_collapses_multi_cursor_carets_in_hidden_body() {
        let source = "\\section{A}\nalpha\nbeta\nalpha\n";
        let (state, root) = open("FoldAll", source);

        let buf = state.borrow().editor.as_ref().unwrap().buffer().clone();
        let start = buf.iter_at_line(1).unwrap();
        let end = buf.iter_at_offset(start.offset() + 5);
        buf.select_range(&start, &end);

        let mc = state.borrow().multi_cursor.clone().unwrap();
        mc.add_next_occurrence();
        assert!(mc.is_multi(), "expected two carets on alpha occurrences");

        let fold = state.borrow().fold.clone().unwrap();
        fold.set_all_folded(true);
        assert!(!mc.is_multi(), "Fold All must collapse multi-cursor carets hidden by the fold");
        assert!(
            !mc.handle_key(gdk::Key::X, gdk::ModifierType::empty()),
            "multi-cursor must not intercept typing after Fold All collapsed it"
        );
        assert_eq!(text(&buf), source);

        close(state, root);
    }

    /// The gutter triangle folds the section the caret is in: the caret
    /// moves to the header so typing never lands in the hidden body.
    fn collapsing_the_section_around_the_caret_keeps_the_caret_visible() {
        let source = "\\section{alpha}\nbody alpha here\n";
        let (state, root) = open("Gutter", source);
        let buf = state.borrow().editor.as_ref().unwrap().buffer().clone();
        let fold = state.borrow().fold.clone().unwrap();
        fold.recompute();

        buf.place_cursor(&buf.iter_at_line_offset(1, 3).unwrap());
        fold.toggle(0);
        assert!(fold.is_line_hidden(1), "the gutter collapsed the section body");
        let caret = buf.iter_at_mark(&buf.get_insert()).line() as usize;
        assert!(!fold.is_line_hidden(caret), "the caret stayed on hidden line {caret}");

        buf.insert_interactive_at_cursor("X", true);
        fold.set_all_folded(false);
        assert_eq!(text(&buf).lines().nth(1), Some("body alpha here"));

        close(state, root);
    }

    /// The reverse order of Fold All then Ctrl+D: an occurrence in a folded
    /// body unfolds it, so every edited selection is visible.
    fn occurrences_in_folded_text_unfold_it_before_editing() {
        let source = "\\section{alpha}\nbody alpha here\n\\section{beta}\nbeta body\n";
        let (state, root) = open("Occurrences", source);
        let buf = state.borrow().editor.as_ref().unwrap().buffer().clone();
        let fold = state.borrow().fold.clone().unwrap();
        let mc = state.borrow().multi_cursor.clone().unwrap();
        let window = UI.with(|ui| ui.window.borrow().as_ref().unwrap().clone());
        fold.recompute();

        for action in ["win.addnextoccurrence", "win.selectalloccurrences"] {
            fold.set_all_folded(true);
            assert!(fold.is_line_hidden(1) && fold.is_line_hidden(3), "{action}: Fold All hid both bodies");
            buf.select_range(&buf.iter_at_offset(9), &buf.iter_at_offset(14));
            WidgetExt::activate_action(&window, action, None).unwrap();
            assert!(mc.is_multi(), "{action}: both alpha occurrences are selected");
            assert!(!fold.is_line_hidden(1), "{action}: the body holding an occurrence is visible");
            assert!(fold.is_line_hidden(3), "{action}: an unrelated fold stays folded");
            let caret = buf.iter_at_mark(&buf.get_insert()).line() as usize;
            assert!(!fold.is_line_hidden(caret), "{action}: the caret is on hidden line {caret}");

            assert!(mc.handle_key(gdk::Key::x, gdk::ModifierType::empty()));
            fold.set_all_folded(false);
            assert_eq!(text(&buf), "\\section{x}\nbody x here\n\\section{beta}\nbeta body\n", "{action}");
            buf.undo();
            assert_eq!(text(&buf), source, "{action}: one Undo restores both occurrences");
        }

        close(state, root);
    }
}

#[cfg(test)]
mod git_gutter_perf_tests {
    use super::*;

    #[test]
    #[ignore = "requires a GTK display (use xvfb-run -a dbus-run-session)"]
    fn git_gutter_diff_is_debounced_off_ui_thread_and_drops_stale_results() {
        let root = std::env::temp_dir().join(format!("pitex-gutter-test-{}", crate::model::uuid_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let line = format!("{}\n", "x".repeat(66));
        let head = line.repeat(65_000);
        let mut edited = head.clone();
        edited.replace_range(0..1, "Y");
        let file = root.join("main.tex");
        std::fs::write(&file, &edited).unwrap();

        adw::init().unwrap();
        let app = adw::Application::builder().application_id("app.pitex.GitGutterPerfTest").build();
        app.register(None::<&gio::Cancellable>).unwrap();
        build_window(&app, "git-gutter-perf-test");
        let state = STATE.with(|slot| slot.borrow().as_ref().unwrap().clone());
        state.borrow_mut().open_selected(file.clone());
        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        let context = glib::MainContext::default();
        while !matches!(state.borrow().model.phase, WorkspacePhase::Ready) || state.borrow().editor.is_none() {
            assert!(std::time::Instant::now() < deadline, "timed out waiting for project");
            while context.pending() {
                context.iteration(false);
            }
            std::thread::sleep(Duration::from_millis(5));
        }

        // Seed HEAD text and clear any prior marks, then time 5 document-change refreshes.
        {
            let mut s = state.borrow_mut();
            s.model.git_head_text = Some(head.clone());
            if let Some((_, marks)) = s.git_gutter.as_ref() {
                marks.borrow_mut().clear();
            }
        }
        let mut edit_times_ms = Vec::new();
        for _ in 0..5 {
            let t0 = std::time::Instant::now();
            state.borrow_mut().refresh_after_document_change();
            edit_times_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
        }
        edit_times_ms.sort_by(|a, b| a.partial_cmp(b).unwrap());
        eprintln!(
            "GTK refresh_after_document_change (65k lines, 5 runs): median={:.3} ms, min={:.3} ms, max={:.3} ms",
            edit_times_ms[2], edit_times_ms[0], edit_times_ms[4]
        );

        // Must NOT have synchronously computed gutter marks on the UI thread during typing.
        let marks_immediately = state
            .borrow()
            .git_gutter
            .as_ref()
            .map(|(_, m)| m.borrow().clone())
            .unwrap_or_default();
        assert!(
            marks_immediately.is_empty(),
            "gutter diff ran synchronously on the UI thread during refresh_after_document_change"
        );

        // Wait for debounce + background worker to deliver the marks for line 0.
        let settle_deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            let got = state
                .borrow()
                .git_gutter
                .as_ref()
                .and_then(|(_, m)| m.borrow().get(&0).copied());
            if got == Some(git_core::GitGutterMark::Modified) {
                break;
            }
            assert!(std::time::Instant::now() < settle_deadline, "timed out waiting for async gutter marks");
            while context.pending() {
                context.iteration(false);
            }
            std::thread::sleep(Duration::from_millis(10));
        }

        // A stale background result from an older generation must be dropped.
        let stale_gen = state.borrow().git_gutter_generation.get().wrapping_sub(1);
        let mut stale_marks = std::collections::BTreeMap::new();
        stale_marks.insert(999, git_core::GitGutterMark::Added);
        state.borrow().apply_git_gutter_marks(stale_gen, stale_marks);
        let after_stale = state
            .borrow()
            .git_gutter
            .as_ref()
            .map(|(_, m)| m.borrow().clone())
            .unwrap_or_default();
        assert_eq!(after_stale.get(&0), Some(&git_core::GitGutterMark::Modified));
        assert_eq!(after_stale.get(&999), None);

        state.borrow_mut().shutdown_agent();
        UI.with(|ui| {
            if let Some(window) = ui.window.borrow().as_ref() {
                window.close();
            }
        });
        let _ = std::fs::remove_dir_all(&root);
    }
}

#[cfg(test)]
mod languagetool_gtk_tests {
    use super::*;

    #[test]
    #[ignore = "requires a GTK display (use xvfb-run -a dbus-run-session)"]
    fn languagetool_emoji_underline_tags_exact_word_in_gtk_buffer() {
        let root = std::env::temp_dir().join(format!("pitex-lt-gtk-test-{}", crate::model::uuid_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let source = "😀 teh\n";
        let file = root.join("main.tex");
        std::fs::write(&file, source).unwrap();

        adw::init().unwrap();
        let app = adw::Application::builder().application_id("app.pitex.LanguageToolGtkTest").build();
        app.register(None::<&gio::Cancellable>).unwrap();
        build_window(&app, "lt-gtk-test");
        let state = STATE.with(|slot| slot.borrow().as_ref().unwrap().clone());
        state.borrow_mut().open_selected(file.clone());
        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        let context = glib::MainContext::default();
        while !matches!(state.borrow().model.phase, WorkspacePhase::Ready) || state.borrow().editor.is_none() {
            assert!(std::time::Instant::now() < deadline, "timed out waiting for project");
            while context.pending() {
                context.iteration(false);
            }
            std::thread::sleep(Duration::from_millis(5));
        }

        let payload = serde_json::json!({
            "matches": [{ "message": "Typo", "offset": 3, "length": 3, "replacements": [{"value": "the"}] }]
        })
        .to_string();
        let issues = build_core::language_tool::parse_response(payload.as_bytes(), source, "main.tex").unwrap();
        {
            let mut s = state.borrow_mut();
            s.model.grammar_issues = issues;
            s.refresh_issue_marks();
        }
        let tagged = {
            let s = state.borrow();
            let buffer = s.editor.as_ref().unwrap().buffer();
            let tag = buffer.tag_table().lookup("pitex-issue-warning").unwrap();
            let mut start = buffer.start_iter();
            assert!(start.forward_to_tag_toggle(Some(&tag)));
            let mut end = start;
            assert!(end.forward_to_tag_toggle(Some(&tag)));
            buffer.text(&start, &end, true).to_string()
        };
        assert_eq!(tagged, "teh");

        state.borrow_mut().shutdown_agent();
        UI.with(|ui| {
            if let Some(window) = ui.window.borrow().as_ref() {
                window.close();
            }
        });
        let _ = std::fs::remove_dir_all(&root);
    }
}


#[cfg(all(test, unix))]
mod startup_args_tests {
    use super::*;
    use std::os::unix::ffi::{OsStrExt, OsStringExt};

    /// LX-18: a launcher's byte-FF file name reaches the open handler as
    /// the same native path; UTF-8 arguments, Korean included, pass as is.
    #[test]
    fn non_utf8_arguments_open_as_the_same_native_path() {
        let cwd = Path::new("/work");
        let raw = std::ffi::OsString::from_vec(b"a\xFF.tex".to_vec());
        let args = startup_args(
            [std::ffi::OsString::from_vec(b"pitex\xFF".to_vec()), "--new-window".into(), "논문.tex".into(), raw],
            cwd,
        )
        .unwrap();
        assert_eq!(args[..3], ["pitex\u{FFFD}", "--new-window", "논문.tex"]);
        let file = gio::File::for_commandline_arg(&args[3]);
        assert_eq!(file.path().unwrap().as_os_str().as_bytes(), b"/work/a\xFF.tex");
        // An absolute argument keeps its own folder.
        let absolute = std::ffi::OsString::from_vec(b"/data/b\xFF.tex".to_vec());
        let args = startup_args(["pitex".into(), absolute], cwd).unwrap();
        assert_eq!(gio::File::for_commandline_arg(&args[1]).path().unwrap().as_os_str().as_bytes(), b"/data/b\xFF.tex");
        // No folder to resolve a relative name against: refused, not guessed.
        let relative = std::ffi::OsString::from_vec(b"c\xFF.tex".to_vec());
        assert!(startup_args(["pitex".into(), relative], Path::new("")).is_err());
    }
}

#[cfg(test)]
mod r6_wave3a_tests {
    use super::*;

    #[test]
    fn r6_76_relative_cli_path_with_colon_resolves_as_file_path() {
        let cwd = Path::new("/work");
        let args = startup_args(
            ["pitex".into(), "ch:1.tex".into(), "--new-window".into(), "plain.tex".into()],
            cwd,
        )
        .unwrap();
        let file = gio::File::for_commandline_arg(&args[1]);
        assert_eq!(file.path().as_deref(), Some(Path::new("/work/ch:1.tex")));
        assert_eq!(args[2], "--new-window");
        assert_eq!(args[3], "plain.tex");
    }

    #[test]
    fn r6_78_css_font_family_quotes_non_identifier_families_and_keeps_generics() {
        assert_eq!(css_font_family(""), "monospace");
        assert_eq!(css_font_family("monospace"), "monospace");
        assert_eq!(css_font_family("Courier 10 Pitch"), "\"Courier 10 Pitch\"");
        assert_eq!(
            css_font_family("JetBrains Mono, monospace"),
            "\"JetBrains Mono\", monospace"
        );
        assert_eq!(css_font_family("My \"Quote\" Font"), "\"My \\\"Quote\\\" Font\"");
    }

    #[test]
    fn r6b_09_branch_dropdown_items_shows_detached_head_and_allows_switching_back() {
        let branches = vec!["main".to_string(), "feature".to_string()];
        assert_eq!(
            branch_dropdown_items(&branches, "main"),
            (vec!["main", "feature"], Some(0))
        );
        assert_eq!(
            branch_dropdown_items(&branches, "HEAD"),
            (vec!["HEAD", "main", "feature"], Some(0))
        );
        assert_eq!(
            branch_dropdown_items(&branches, ""),
            (vec!["main", "feature"], None)
        );
    }

    #[cfg(feature = "equation-preview")]
    #[test]
    fn r6b_59_effective_exact_equation_command_roundtrips_profile() {
        use build_core::equation_exact::{
            ExactEquationEngine, ExactEquationProfile, ExactEquationShellEscape,
        };
        for engine in [
            ExactEquationEngine::PdfLaTeX,
            ExactEquationEngine::XeLaTeX,
            ExactEquationEngine::LuaLaTeX,
        ] {
            for shell_escape in [
                ExactEquationShellEscape::ProjectDefault,
                ExactEquationShellEscape::Disabled,
                ExactEquationShellEscape::Enabled,
                ExactEquationShellEscape::Restricted,
            ] {
                let profile = ExactEquationProfile { engine, shell_escape };
                let cmd = effective_exact_equation_command(Some(profile.clone()));
                assert_eq!(ExactEquationProfile::resolve(&cmd), Some(profile));
            }
        }
        assert_eq!(
            ExactEquationProfile::resolve(&effective_exact_equation_command(None)),
            None
        );
    }

    #[test]
    fn r6_38_openrecent_detailed_name_target_matches_int32_action_type() {
        let (name, target) = gio::Action::parse_detailed_name("win.openrecent(5)").unwrap();
        assert_eq!(name, "win.openrecent");
        let target = target.expect("target variant");
        assert_eq!(target.type_().as_str(), "i");
        assert_eq!(target.get::<i32>(), Some(5));
    }

    /// Runs all GTK-dependent Wave 3A behavior checks on one GTK main thread
    /// (GTK4 forbids initializing from multiple test threads in one process).
    #[test]
    #[ignore = "requires a GTK display (use xvfb-run)"]
    fn r6_wave3a_gtk_behaviors() {
        gtk4::init().unwrap();

        // R6-75: Flip Panels must unparent both children before swapping.
        let paned = gtk4::Paned::new(gtk4::Orientation::Horizontal);
        let left = gtk4::Label::new(Some("left"));
        let right = gtk4::Label::new(Some("right"));
        paned.set_start_child(Some(&left));
        paned.set_end_child(Some(&right));
        let start = paned.start_child();
        let end = paned.end_child();
        paned.set_start_child(gtk4::Widget::NONE);
        paned.set_end_child(gtk4::Widget::NONE);
        paned.set_start_child(end.as_ref());
        paned.set_end_child(start.as_ref());
        assert_eq!(paned.start_child().as_ref(), Some(right.upcast_ref()));
        assert_eq!(paned.end_child().as_ref(), Some(left.upcast_ref()));

        // R6-78: Quoted CSS font family with spaces/digits parses with 0 errors.
        let provider = gtk4::CssProvider::new();
        let errors = Rc::new(RefCell::new(Vec::<String>::new()));
        let err_sink = errors.clone();
        provider.connect_parsing_error(move |_, _, err| {
            err_sink.borrow_mut().push(err.message().to_string());
        });
        let family = css_font_family("Courier 10 Pitch");
        provider.load_from_data(&format!(
            ".pitex-editor, .pitex-editor text {{ font-family: {family}; font-size: 12pt; }}"
        ));
        assert!(errors.borrow().is_empty(), "unexpected CSS errors: {:?}", errors.borrow());

        // R6-38: openrecent action with int32 ("i") activates from win.openrecent(3).
        let action = gio::SimpleAction::new("openrecent", Some(glib::VariantTy::new("i").unwrap()));
        let received = Rc::new(Cell::new(None::<i32>));
        let slot = received.clone();
        action.connect_activate(move |_, param| {
            slot.set(param.and_then(|p| p.get::<i32>()));
        });
        let (_, target) = gio::Action::parse_detailed_name("win.openrecent(3)").unwrap();
        action.activate(target.as_ref());
        assert_eq!(received.get(), Some(3));

        // R6B-07: Late commit / AI suggestion must not overwrite newer draft edits.
        let (tx, _rx) = std::sync::mpsc::channel();
        let mut state = AppState::new(SettingsStore::new(Preferences::default()), tx, "0.0.0".into());

        state.model.set_git_commit_message("initial commit".into());
        state.model.git_busy = true;
        state.refresh_git_commit_button();
        state.model.set_git_commit_message("next commit draft".into());
        state.dispatch(WorkspaceMessage::GitOpFinished {
            context: state.model.git_context(),
            error: None,
            clear_commit: true,
        });
        assert_eq!(state.model.git_commit_message, "next commit draft");

        state.model.git_busy = true;
        state.refresh_git_commit_button();
        state.dispatch(WorkspaceMessage::GitOpFinished {
            context: state.model.git_context(),
            error: None,
            clear_commit: true,
        });
        assert_eq!(state.model.git_commit_message, "");

        state.model.git_suggest_busy = true;
        state.refresh_git_commit_button();
        state.model.set_git_commit_message("manual message".into());
        state.dispatch(WorkspaceMessage::GitSuggestFinished {
            context: state.model.git_context(),
            result: Ok("ai suggested message".into()),
        });
        assert_eq!(state.model.git_commit_message, "manual message");

        state.model.git_suggest_busy = true;
        state.refresh_git_commit_button();
        state.dispatch(WorkspaceMessage::GitSuggestFinished {
            context: state.model.git_context(),
            result: Ok("ai suggested message".into()),
        });
        assert_eq!(state.model.git_commit_message, "ai suggested message");

        // R6-42: ensure_agent sets defer_drain_to_host so queued prompts refresh context at dispatch.
        state.ensure_agent();
        assert!(state.agent.as_ref().unwrap().defer_drain_to_host);
        state.shutdown_agent();
    }
}

#[cfg(test)]
mod launch_routing_tests {
    use super::*;

    /// R9L-06 and R9L-12: a claimed first file leaves the rest of the batch
    /// to route; with nothing left, only a window built for this launch
    /// that shows nothing closes.
    #[test]
    fn a_claimed_open_routes_the_rest_or_closes_an_empty_launch_window() {
        let rest = vec![PathBuf::from("/p2/ch2.tex")];
        assert_eq!(after_claimed_open(rest.clone(), true, true), AfterClaim::Route(rest.clone()));
        assert_eq!(after_claimed_open(rest.clone(), false, false), AfterClaim::Route(rest));
        assert_eq!(after_claimed_open(Vec::new(), true, true), AfterClaim::CloseWindow);
        assert_eq!(after_claimed_open(Vec::new(), true, false), AfterClaim::Stay);
        assert_eq!(after_claimed_open(Vec::new(), false, true), AfterClaim::Stay, "a window the user had open stays");
    }

    /// R9L-07: an upgraded binary reads as `<path> (deleted)`; the new one is
    /// at `<path>`. A path that exists is used as is.
    #[test]
    fn a_replaced_binary_launches_from_its_original_path() {
        let exe = std::env::current_exe().unwrap();
        assert_eq!(launchable_exe(exe.clone()), exe);
        let deleted = PathBuf::from(format!("{} (deleted)", exe.display()));
        let expected = if cfg!(target_os = "linux") { exe } else { deleted.clone() };
        assert_eq!(launchable_exe(deleted), expected);
    }
}
