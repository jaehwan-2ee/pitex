//! `MarkdownPreview` — the inspector's Markdown half, hosting the shared
//! renderer page (`Assets/markdown-preview`, inlined into
//! `Mac/Resources/markdown-preview.html`) in a platform web view: WebKitGTK
//! 6.0 on Unix, Microsoft Edge WebView2 (a child HWND of the GTK window) on
//! Windows. Builds without the `markdown-preview` feature show the
//! localized "not available" status page instead and none of the engine
//! paths compile in.

use gtk4::prelude::*;
use gtk4::{gio, glib};
#[cfg(feature = "markdown-preview")]
use std::cell::Cell;
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use crate::app_ui::a11y;
use crate::l10n::tr;

#[cfg(all(feature = "markdown-preview", unix))]
mod webkit6;
#[cfg(all(feature = "markdown-preview", windows))]
mod webview2;

#[cfg(all(feature = "markdown-preview", unix))]
use self::webkit6 as engine;
#[cfg(all(feature = "markdown-preview", windows))]
use self::webview2 as engine;

#[cfg(feature = "markdown-preview")]
const PREVIEW_HTML: &str = include_str!("../../../../Mac/Resources/markdown-preview.html");

/// Extensions that count as executable even without a mode bit — `.app` is
/// a directory, so this check runs before the file-type tests below.
const REFUSED_EXTENSIONS: &[&str] = &[
    "app",
    "command",
    "tool",
    "terminal",
    "workflow",
    "desktop",
    "appimage",
    "jar",
    "scpt",
    "applescript",
    "sh",
    "bash",
    "zsh",
    "fish",
    "csh",
    "ksh",
];

/// Windows executables and script-host types — `start file.exe` runs them,
/// so a Markdown link must never reach the OS handler with one. R9W-14:
/// Python's installer makes running the default action for its types, and
/// `.url`, `.chm` and ClickOnce files start programs too.
const REFUSED_EXTENSIONS_WINDOWS: &[&str] = &[
    "py",
    "pyw",
    "pyz",
    "pyzw",
    "pyc",
    "url",
    "chm",
    "application",
    "appref-ms",
    "settingcontent-ms",
    "exe",
    "com",
    "msi",
    "msp",
    "scr",
    "pif",
    "hta",
    "cpl",
    "msc",
    "dll",
    "bat",
    "cmd",
    "ps1",
    "ps2",
    "psc1",
    "psm1",
    "psd1",
    "reg",
    "vb",
    "vbs",
    "vbe",
    "js",
    "jse",
    "ws",
    "wsf",
    "wsh",
    "wsc",
    "lnk",
    "appx",
    "appxbundle",
    "msix",
    "msixbundle",
    "library-ms",
    "search-ms",
    "searchconnector-ms",
    "theme",
    "themepack",
    "rdp",
    "scf",
    "inf",
    "diagcab",
    "iso",
    "vhd",
    "vhdx",
    "xll",
    "xlsm",
    "docm",
    "pptm",
    "rb",
    "rbw",
    "pl",
    "ahk",
    "au3",
];

/// Local document extensions allowed to open via the OS default handler.
/// Keeping automatic dispatch to known PDF, text, image, and source document
/// types prevents unknown or dangerous file associations from launching.
const ALLOWED_DOCUMENT_EXTENSIONS: &[&str] = &[
    // PDF & document formats
    "pdf", "ps", "eps", "dvi", "djvu", "epub", "rtf",
    "docx", "xlsx", "pptx", "odt", "ods", "odp",
    // Plain text, Markdown, structured data, build logs
    "txt", "text", "md", "markdown", "mdown", "mkd", "rst", "org",
    "csv", "tsv", "json", "yaml", "yml", "toml", "xml", "ini", "conf",
    "log", "out", "toc", "lof", "lot", "diff", "patch",
    // TeX / LaTeX / BibTeX sources
    "tex", "latex", "ltx", "sty", "cls", "bib", "bst", "bbl", "aux",
    "dtx", "ins", "def", "cfg", "fd", "tikz", "pgf", "asy", "mp",
    // Images
    "png", "jpg", "jpeg", "gif", "webp", "bmp", "tif", "tiff", "ico",
    "avif", "heic", "heif", "svg",
    // Non-script source files
    "c", "h", "cc", "cpp", "cxx", "hpp", "hh", "rs", "go", "java",
    "swift", "r", "m", "jl", "sql", "css",
];

/// What a preview link click should do — the navigation policy handlers and
/// the unit tests share this one decision (`PreviewLinkAction` on macOS).
#[derive(Debug, PartialEq)]
pub enum PreviewLinkAction {
    /// http/https/mailto — the OS handler (`launch_default_for_uri`).
    External(String),
    /// A safe local file — the OS default app.
    OpenFile(PathBuf),
    /// Executable or refused extension — the UI shows the blocked toast.
    Refuse,
    /// Missing file or unsupported scheme (`javascript:`…) — do nothing.
    Ignore,
}

/// `previewLinkAction` — strict: `file:` must be a local path (never a remote
/// authority or UNC share), must satisfy the local-document policy before any
/// filesystem access, and after canonicalization must still be a regular local
/// file with an allowed document extension (never a directory, executable,
/// refused extension, or unknown file association). Every other scheme is ignored.
pub fn preview_link_action(uri: &str) -> PreviewLinkAction {
    let lower = uri.to_ascii_lowercase();
    if lower.starts_with("http:") || lower.starts_with("https:") || lower.starts_with("mailto:") {
        return PreviewLinkAction::External(uri.to_string());
    }
    if !lower.starts_with("file:") {
        return PreviewLinkAction::Ignore;
    }
    let bare = uri.split(['?', '#']).next().unwrap_or("");
    if !is_local_file_uri(bare) {
        return PreviewLinkAction::Refuse;
    }
    let Some(raw_path) = gio::File::for_uri(bare).path() else {
        return PreviewLinkAction::Ignore;
    };
    if is_unc_or_network_path(&raw_path) {
        return PreviewLinkAction::Refuse;
    }
    // In-document `#anchor` links resolve against `<base href="file:///dir/">`
    // to a trailing-slash directory URL; ignore them before inspecting extensions
    // or touching the filesystem (even when the folder name ends in e.g. `.sh`).
    if bare.ends_with('/') {
        return PreviewLinkAction::Ignore;
    }
    if let Some(ext) = raw_path.extension().and_then(|e| e.to_str()) {
        if is_refused_extension(ext, cfg!(windows)) {
            return PreviewLinkAction::Refuse;
        }
        if !is_allowed_document_extension(ext) {
            return PreviewLinkAction::Refuse;
        }
    }
    // Symlinks resolve first: `paper.pdf -> Evil.app` must be judged by its
    // target's extension and mode, not the link's own. Canonicalize also
    // doubles as the existence check (missing → Err → ignore).
    let Ok(path) = std::fs::canonicalize(&raw_path) else {
        return PreviewLinkAction::Ignore;
    };
    let path = crate::workspace_ops::strip_verbatim_prefix(&path);
    if is_unc_or_network_path(&path) {
        return PreviewLinkAction::Refuse;
    }
    #[cfg(windows)]
    if !is_local_drive_path(&path) {
        return PreviewLinkAction::Refuse;
    }
    let refused_extension = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| is_refused_extension(e, cfg!(windows)));
    if refused_extension {
        return PreviewLinkAction::Refuse;
    }
    let Ok(meta) = std::fs::metadata(&path) else {
        return PreviewLinkAction::Ignore;
    };
    if !meta.is_file() {
        return PreviewLinkAction::Ignore;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o111 != 0 {
            return PreviewLinkAction::Refuse;
        }
    }
    let allowed_extension = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(is_allowed_document_extension);
    if !allowed_extension {
        return PreviewLinkAction::Refuse;
    }
    PreviewLinkAction::OpenFile(path)
}

/// True only for `file:` URIs with no remote authority (`file:///...`,
/// `file://localhost/...`, or `file:/...`) and no UNC/network path prefix.
fn is_local_file_uri(bare: &str) -> bool {
    let Some(rest) = bare.get(5..) else {
        return false;
    };
    let path_part = if let Some(after_slashes) = rest.strip_prefix("//") {
        let (authority, tail) = match after_slashes.find('/') {
            Some(idx) => (&after_slashes[..idx], &after_slashes[idx..]),
            None => (after_slashes, ""),
        };
        if !authority.is_empty() && !authority.eq_ignore_ascii_case("localhost") {
            return false;
        }
        tail
    } else {
        rest
    };
    let lower_tail = path_part.to_ascii_lowercase();
    if path_part.starts_with("//")
        || path_part.starts_with(r"\\")
        || path_part.starts_with(r"/\\")
        || lower_tail.starts_with("/%5c%5c")
        || lower_tail.starts_with("%5c%5c")
    {
        return false;
    }
    true
}

fn is_unc_or_network_path(path: &Path) -> bool {
    let s = path.to_string_lossy();
    s.starts_with(r"\\") || s.starts_with("//")
}

#[cfg(windows)]
fn is_local_drive_path(path: &Path) -> bool {
    matches!(
        path.components().next(),
        Some(std::path::Component::Prefix(p)) if matches!(p.kind(), std::path::Prefix::Disk(_))
    )
}

fn is_allowed_document_extension(extension: &str) -> bool {
    ALLOWED_DOCUMENT_EXTENSIONS
        .iter()
        .any(|allowed| extension.eq_ignore_ascii_case(allowed))
}

fn is_refused_extension(extension: &str, windows: bool) -> bool {
    let listed = |list: &[&str]| list.iter().any(|r| extension.eq_ignore_ascii_case(r));
    listed(REFUSED_EXTENSIONS) || (windows && listed(REFUSED_EXTENSIONS_WINDOWS))
}

/// `pitex.pref.markdown.theme` resolver — `system` (and any unknown value)
/// follows the app's effective appearance; light/dark pin the page.
pub fn markdown_preview_dark(theme: &str, app_is_dark: bool) -> bool {
    match theme {
        "light" => false,
        "dark" => true,
        _ => app_is_dark,
    }
}

fn hash_text(text: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut hasher);
    hasher.finish()
}

/// (document url, revision, text hash, text length, font-size bits, dark) of
/// the last render — unchanged keys skip the engine round-trip entirely.
#[derive(Default)]
struct RenderDedup(Option<(PathBuf, u64, u64, usize, u64, bool)>);

impl RenderDedup {
    /// First call or a changed input → `true` (push); a repeated key →
    /// `false` (the page already shows exactly this).
    fn needs_render(
        &mut self,
        url: &Path,
        revision: u64,
        text: &str,
        font_size: f64,
        dark: bool,
    ) -> bool {
        let key = (
            url.to_path_buf(),
            revision,
            hash_text(text),
            text.len(),
            font_size.to_bits(),
            dark,
        );
        if self.0.as_ref() == Some(&key) {
            return false;
        }
        self.0 = Some(key);
        true
    }

    fn url(&self) -> Option<PathBuf> {
        self.0.as_ref().map(|key| key.0.clone())
    }
}

/// Tracks async engine creation (WebView2) so any synchronous or asynchronous
/// failure resets the in-flight guard and allows a retry on the next map,
/// while a live controller short-circuits further attempts.
#[derive(Default)]
#[cfg_attr(not(any(all(windows, feature = "markdown-preview"), test)), allow(dead_code))]
pub(crate) struct AsyncInitGate {
    creating: std::cell::Cell<bool>,
    ready: std::cell::Cell<bool>,
    generation: std::cell::Cell<u64>,
}

#[cfg_attr(not(any(all(windows, feature = "markdown-preview"), test)), allow(dead_code))]
impl AsyncInitGate {
    pub(crate) fn begin(&self) -> bool {
        if self.ready.get() || self.creating.replace(true) {
            return false;
        }
        self.generation.set(self.generation.get().wrapping_add(1));
        true
    }

    pub(crate) fn generation(&self) -> u64 {
        self.generation.get()
    }

    pub(crate) fn fail(&self) {
        self.creating.set(false);
        self.ready.set(false);
    }

    pub(crate) fn succeed(&self) {
        self.creating.set(false);
        self.ready.set(true);
    }

    pub(crate) fn is_active(&self) -> bool {
        self.creating.get() || self.ready.get()
    }

    pub(crate) fn should_retry_on_render(&self, mapped: bool, has_live: bool) -> bool {
        mapped && !has_live && !self.is_active()
    }

    pub(crate) fn matches_generation(&self, generation: u64) -> bool {
        self.generation.get() == generation
    }
}

/// Writes the WebView2 bootstrap HTML into `dir` under a per-PID unique name
/// via temporary file + rename so concurrent windows or antivirus scans never
/// collide on a shared file or observe partial writes.
#[cfg_attr(not(any(all(windows, feature = "markdown-preview"), test)), allow(dead_code))]
pub(crate) fn write_bootstrap_html_atomic(dir: &Path, html: &str) -> Result<PathBuf, String> {
    static NEXT_PAGE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    std::fs::create_dir_all(dir).map_err(|e| format!("could not prepare preview folder: {e}"))?;
    let pid = std::process::id();
    let seq = NEXT_PAGE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let page = dir.join(format!("markdown-preview-{pid}-{seq}.html"));
    let tmp = dir.join(format!(
        "markdown-preview-{pid}-{seq}-{}.tmp",
        crate::model::uuid_v4()
    ));
    if let Err(e) = std::fs::write(&tmp, html) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("could not write preview page: {e}"));
    }
    if let Err(e) = std::fs::rename(&tmp, &page) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("could not stage preview page: {e}"));
    }
    Ok(page)
}

/// Handles the synchronous result of starting an async PDF print: on immediate
/// failure, removes the staging directory and formats the error message so
/// callers never leak staging folders or fail silently.
#[cfg_attr(not(any(all(windows, feature = "markdown-preview"), test)), allow(dead_code))]
pub(crate) fn handle_sync_pdf_start_error(
    start_result: Result<(), String>,
    staging_dir: &Path,
    failed_message: &str,
) -> Option<String> {
    match start_result {
        Ok(()) => None,
        Err(detail) => {
            let _ = std::fs::remove_dir_all(staging_dir);
            if detail.is_empty() {
                Some(failed_message.to_string())
            } else {
                Some(format!("{failed_message}: {detail}"))
            }
        }
    }
}

/// The name GTK gives its "Print to File" printer. GTK translates it in its
/// own `gtk40` domain, and WebKitGTK looks a printer up by its exact name.
#[cfg(unix)]
#[cfg_attr(not(any(feature = "markdown-preview", test)), allow(dead_code))]
pub(crate) fn gtk_file_printer_name() -> glib::GString {
    glib::dgettext(Some("gtk40"), "Print to File")
}

/// The preview→editor feedback-loop guard — `arm` mutes editor→preview
/// pushes for a short window so a programmatic editor scroll's vadjustment
/// echo can't feed back into the page.
#[derive(Default)]
struct ScrollGuard {
    until: Option<Instant>,
}

impl ScrollGuard {
    fn arm(&mut self) {
        self.until = Some(Instant::now() + Duration::from_millis(120));
    }

    fn muted(&self) -> bool {
        self.until.map(|t| Instant::now() < t).unwrap_or(false)
    }
}

/// One navigation policy, shared by both engines: the initial page load is
/// the only navigation ever allowed; user-initiated ones (link clicks,
/// `target=_blank`) are cancelled and routed through `preview_link_action`.
#[cfg(feature = "markdown-preview")]
pub(crate) enum NavVerdict {
    /// Proceed — only ever the engine's own first page load.
    Allow,
    /// Cancel silently (redirects, meta refresh, `location=`…).
    Cancel,
    /// Cancel and hand the uri to `open_preview_link`.
    Route(String),
}

#[cfg(feature = "markdown-preview")]
pub(crate) struct NavigationPolicy {
    /// The engine's own page load — consumed by the first navigation event.
    initial: bool,
}

#[cfg(feature = "markdown-preview")]
impl NavigationPolicy {
    pub(crate) fn new() -> Self {
        Self { initial: true }
    }

    /// A main-frame navigation. `link` marks user intent to open `uri`
    /// (WebKit `LinkClicked` / WebView2 `IsUserInitiated`).
    pub(crate) fn navigate(&mut self, uri: Option<&str>, link: bool) -> NavVerdict {
        if self.initial {
            self.initial = false;
            return NavVerdict::Allow;
        }
        match uri.filter(|_| link) {
            Some(uri) => NavVerdict::Route(uri.to_string()),
            None => NavVerdict::Cancel,
        }
    }

    /// A `target=_blank`/`window.open` request — never a popup inside the
    /// preview; the uri takes the link route when present.
    pub(crate) fn new_window(&mut self, uri: Option<&str>) -> NavVerdict {
        match uri {
            Some(uri) => NavVerdict::Route(uri.to_string()),
            None => NavVerdict::Cancel,
        }
    }
}

/// Callbacks an engine uses to reach back into the shared state. Kept on
/// `Rc` so each signal/COM handler can clone the one it needs.
#[cfg(feature = "markdown-preview")]
pub(crate) struct EngineHooks {
    /// The initial page load finished — drain the queued render.
    pub loaded: Rc<dyn Fn()>,
    /// The engine failed to load or crashed and reset — disable ready state
    /// and re-queue the last render so recovery repaints the document.
    pub reset: Rc<dyn Fn()>,
    /// A cancelled navigation carrying user intent — the uri takes the
    /// `preview_link_action` route.
    pub open_link: Rc<dyn Fn(String)>,
    /// Preview→editor scroll sync — the top visible source line.
    pub scroll: Rc<dyn Fn(f64)>,
    /// Show an error toast (PDF export failures).
    pub toast: Rc<dyn Fn(String)>,
}

#[cfg(feature = "markdown-preview")]
struct WebState {
    /// `None` while the async engine creation is in flight or failed.
    engine: RefCell<Option<engine::Engine>>,
    /// Initial page load finished — render calls queue until then.
    loaded: Cell<bool>,
    queued: RefCell<Option<String>>,
    /// Most recent render payload so recovery after a WebView2 crash replays it.
    last_script: RefCell<Option<String>>,
}

#[cfg(feature = "markdown-preview")]
impl WebState {
    fn eval(&self, script: &str) {
        if let Some(engine) = self.engine.borrow().as_ref() {
            engine.eval(script);
        }
    }

    /// `loaded` hook body — mark ready and flush the newest queued render.
    fn finish_load(&self) {
        self.loaded.set(true);
        if let Some(script) = self.queued.borrow_mut().take() {
            self.eval(&script);
        }
    }

    /// `reset` hook body — mark unloaded and restore the newest render script
    /// into `queued` so the next successful load repaints the document.
    fn reset_load(&self) {
        self.loaded.set(false);
        let mut queued = self.queued.borrow_mut();
        if queued.is_none() {
            *queued = self.last_script.borrow().clone();
        }
    }

    fn retry_if_mapped(&self) {
        if let Some(engine) = self.engine.borrow().as_ref() {
            engine.retry_if_mapped();
        }
    }

    fn print_to_pdf(&self, path: &Path, failed_message: &str) {
        if let Some(engine) = self.engine.borrow().as_ref() {
            engine.print_to_pdf(path, failed_message);
        }
    }

    fn set_covered(&self, covered: bool) {
        if let Some(engine) = self.engine.borrow().as_ref() {
            engine.set_covered(covered);
        }
    }
}

#[derive(Clone)]
pub struct MarkdownPreview {
    /// Inspector child — the webview container, or the unavailable page.
    pub widget: gtk4::Widget,
    /// Lazily created on the first render — non-Markdown sessions never pay
    /// the engine startup cost.
    #[cfg(feature = "markdown-preview")]
    web: Rc<RefCell<Option<Rc<WebState>>>>,
    /// The toolbar's document name, like the PDF toolbar's.
    #[cfg(feature = "markdown-preview")]
    name: gtk4::Label,
    /// Download PDF button — stays disabled until the preview engine finishes
    /// its initial page load so exports cannot be triggered before ready.
    #[cfg(feature = "markdown-preview")]
    download: gtk4::Button,
    /// In-surface overlays currently covering the web view (toasts) — the
    /// WebView2 child HWND hides while the count is non-zero.
    #[cfg(feature = "markdown-preview")]
    overlays: Rc<Cell<u32>>,
    /// UI language for the PDF-failure toast — only the engine path reads it.
    #[cfg(feature = "markdown-preview")]
    language: &'static str,
    /// Deduped render key — see `RenderDedup`.
    rendered: Rc<RefCell<RenderDedup>>,
    /// The debounced live render — cancel + re-arm like `AUTOSAVE_SOURCE`.
    render_source: Rc<RefCell<Option<glib::SourceId>>>,
    /// Mutes editor→preview pushes briefly after a preview-driven
    /// programmatic editor scroll (feedback-loop guard).
    editor_quiet: Rc<RefCell<ScrollGuard>>,
}

impl MarkdownPreview {
    pub fn new(language: &'static str) -> Self {
        #[cfg(feature = "markdown-preview")]
        let name = gtk4::Label::new(None);
        #[cfg(feature = "markdown-preview")]
        let download = gtk4::Button::from_icon_name("document-save-symbolic");
        #[cfg(feature = "markdown-preview")]
        let widget: gtk4::Widget = {
            // The engine attaches below the toolbar on first render. Windows
            // without the WebView2 runtime gets the status page instead.
            if engine::runtime_available() {
                let column = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
                column.append(&download_toolbar(&name, &download, language));
                column.append(&gtk4::Separator::new(gtk4::Orientation::Horizontal));
                column.upcast()
            } else {
                let page = libadwaita::StatusPage::new();
                page.set_title(&tr(language, "preview.markdown.unavailable"));
                page.set_description(Some(&tr(language, "preview.markdown.runtime_missing")));
                page.set_icon_name(Some("text-x-generic-symbolic"));
                page.set_vexpand(true);
                page.upcast()
            }
        };
        #[cfg(not(feature = "markdown-preview"))]
        let widget: gtk4::Widget = {
            let page = libadwaita::StatusPage::new();
            page.set_title(&tr(language, "preview.markdown.unavailable"));
            page.set_icon_name(Some("text-x-generic-symbolic"));
            page.set_vexpand(true);
            page.upcast()
        };
        a11y(&widget, "pitex.preview.markdown", "preview.title");
        Self {
            widget,
            #[cfg(feature = "markdown-preview")]
            web: Rc::new(RefCell::new(None)),
            #[cfg(feature = "markdown-preview")]
            name,
            #[cfg(feature = "markdown-preview")]
            download,
            #[cfg(feature = "markdown-preview")]
            overlays: Rc::new(Cell::new(0)),
            #[cfg(feature = "markdown-preview")]
            language,
            rendered: Rc::new(RefCell::new(RenderDedup::default())),
            render_source: Rc::new(RefCell::new(None)),
            editor_quiet: Rc::new(RefCell::new(ScrollGuard::default())),
        }
    }

    /// The url whose text is currently rendered — `None` before the first
    /// push, used to force a render on document activation.
    pub fn rendered_url(&self) -> Option<PathBuf> {
        self.rendered.borrow().url()
    }

    /// Cancel a pending debounced render (document switched away).
    pub fn cancel_render(&self) {
        if let Some(id) = self.render_source.borrow_mut().take() {
            id.remove();
        }
    }

    /// Debounce ~150ms per edit — the same cancel-and-re-arm shape as
    /// `schedule_autosave`; the timer re-reads state at fire time.
    pub fn schedule_render(&self) {
        self.cancel_render();
        let source = self.render_source.clone();
        let id = glib::timeout_add_local_once(Duration::from_millis(150), move || {
            source.borrow_mut().take();
            // Queued if busy: nothing re-arms this after the last keystroke.
            crate::app_ui::with_app_state_mut(|st| st.render_markdown_now());
        });
        *self.render_source.borrow_mut() = Some(id);
    }

    /// Push the full document into the page via `pitexRender`. Unchanged
    /// payloads are skipped; before the initial load finishes only the
    /// newest one waits in `queued`.
    pub fn render(&self, url: &Path, revision: u64, text: &str, font_size: f64, dark: bool) {
        if !self
            .rendered
            .borrow_mut()
            .needs_render(url, revision, text, font_size, dark)
        {
            // The view may have failed since: nothing else retries it.
            #[cfg(feature = "markdown-preview")]
            if let Some(web) = self.web.borrow().as_ref().filter(|web| !web.loaded.get()) {
                web.retry_if_mapped();
            }
            return;
        }
        #[cfg(feature = "markdown-preview")]
        {
            self.name.set_text(
                &url.file_name()
                    .map(|n| n.to_string_lossy())
                    .unwrap_or_default(),
            );
            // `<base href>` — the document's directory as a file:// URL so
            // relative images resolve; needs the trailing slash.
            let base = url
                .parent()
                .map(|d| format!("{}/", gio::File::for_path(d).uri()))
                .unwrap_or_else(|| "file:///".into());
            let script = format!(
                "pitexRender({})",
                serde_json::json!({
                    "text": text,
                    "baseHref": base,
                    "fontSize": font_size,
                    "dark": dark,
                })
            );
            let Some(web) = self.ensure_webview() else {
                return;
            };
            *web.last_script.borrow_mut() = Some(script.clone());
            if !web.loaded.get() {
                *web.queued.borrow_mut() = Some(script);
                web.retry_if_mapped();
                return;
            }
            web.eval(&script);
        }
        #[cfg(not(feature = "markdown-preview"))]
        let _ = text;
    }

    /// Download: prints the rendered page to `path` as a paginated PDF. The
    /// dark palette is screen-only CSS, so the file always comes out light.
    pub fn export_pdf(&self, path: &Path) {
        #[cfg(feature = "markdown-preview")]
        {
            let failed = tr(self.language, "preview.markdown.pdf_failed");
            let ready = self
                .web
                .borrow()
                .as_ref()
                .is_some_and(|web| web.loaded.get() && web.engine.borrow().is_some());
            if !ready {
                crate::app_ui::with_app_state_mut(move |st| st.toast(&failed));
                return;
            }
            if let Some(web) = self.web.borrow().as_ref() {
                web.print_to_pdf(path, &failed);
            }
        }
        #[cfg(not(feature = "markdown-preview"))]
        let _ = path;
    }

    /// Editor→preview scroll sync — `pitexScrollToLine(line)` on the page.
    /// No-op until the engine exists (non-Markdown sessions keep it lazy).
    pub fn scroll_to_line(&self, line: i32) {
        #[cfg(feature = "markdown-preview")]
        if let Some(web) = self.web.borrow().as_ref() {
            if web.loaded.get() {
                web.eval(&format!("pitexScrollToLine({line})"));
            }
        }
        #[cfg(not(feature = "markdown-preview"))]
        let _ = line;
    }

    /// Called right before a preview-driven programmatic editor scroll —
    /// the vadjustment echo is muted for a short window afterwards.
    pub fn begin_programmatic_editor_scroll(&self) {
        self.editor_quiet.borrow_mut().arm();
    }

    /// True inside the loop-guard window after `begin_programmatic_editor_scroll`.
    pub fn editor_scroll_suppressed(&self) -> bool {
        self.editor_quiet.borrow().muted()
    }

    /// Airspace bookkeeping: a WebView2 child HWND can't be overdrawn by
    /// in-surface GTK widgets (toasts), so the web layer hides while one is
    /// open. Engines GTK composites itself ignore the hint.
    /// The preview column moved to another toplevel (the detached preview
    /// window): a native child window follows it even while unmapped.
    pub fn follow_toplevel(&self) {
        #[cfg(feature = "markdown-preview")]
        if let Some(web) = self.web.borrow().as_ref() {
            if let Some(engine) = web.engine.borrow().as_ref() {
                engine.follow_parent();
            }
        }
    }

    pub fn overlay_opened(&self) {
        #[cfg(feature = "markdown-preview")]
        self.note_overlay(1);
    }

    /// See `overlay_opened`.
    pub fn overlay_closed(&self) {
        #[cfg(feature = "markdown-preview")]
        self.note_overlay(-1);
    }

    /// Test handle to the lazily created `WebView` — lets the Xvfb smoke
    /// tests evaluate JS (scroll position, dark palette) against the page.
    /// Unix only: the WebView2 engine exposes no equivalent.
    #[cfg(all(test, unix, feature = "markdown-preview"))]
    pub(crate) fn webview_for_test(&self) -> Option<::webkit6::WebView> {
        self.web
            .borrow()
            .as_ref()?
            .engine
            .borrow()
            .as_ref()
            .map(|engine| engine.view.clone())
    }

    #[cfg(feature = "markdown-preview")]
    fn note_overlay(&self, delta: i32) {
        let count = self.overlays.get().saturating_add_signed(delta).max(0);
        self.overlays.set(count);
        if let Some(web) = self.web.borrow().as_ref() {
            web.set_covered(count > 0);
        }
    }

    #[cfg(feature = "markdown-preview")]
    fn ensure_webview(&self) -> Option<Rc<WebState>> {
        if let Some(web) = self.web.borrow().as_ref() {
            return Some(web.clone());
        }
        // The unavailable status page has no host column — never reaches here.
        let host = self.widget.downcast_ref::<gtk4::Box>()?.clone();
        let web = Rc::new(WebState {
            engine: RefCell::new(None),
            loaded: Cell::new(false),
            queued: RefCell::new(None),
            last_script: RefCell::new(None),
        });
        let weak = Rc::downgrade(&web);
        let weak_reset = Rc::downgrade(&web);
        let download = self.download.clone();
        let download_reset = self.download.clone();
        let hooks = EngineHooks {
            loaded: Rc::new(move || {
                download.set_sensitive(true);
                if let Some(web) = weak.upgrade() {
                    web.finish_load();
                }
            }),
            reset: Rc::new(move || {
                download_reset.set_sensitive(false);
                if let Some(web) = weak_reset.upgrade() {
                    web.reset_load();
                }
            }),
            open_link: Rc::new(|uri| crate::app_ui::with_app_state_mut(move |st| st.open_preview_link(&uri))),
            scroll: Rc::new(|line| {
                crate::app_ui::STATE.with(|s| {
                    if let Some(state) = s.borrow().as_ref() {
                        if let Ok(st) = state.try_borrow() {
                            st.scroll_editor_to_line(line);
                        }
                    }
                });
            }),
            toast: Rc::new(|message| crate::app_ui::with_app_state_mut(move |st| st.toast(&message))),
        };
        *web.engine.borrow_mut() = Some(engine::Engine::create(&host, hooks)?);
        web.set_covered(self.overlays.get() > 0);
        *self.web.borrow_mut() = Some(web.clone());
        Some(web)
    }
}

/// Document name + Download, mirroring the PDF preview's toolbar.
#[cfg(feature = "markdown-preview")]
fn download_toolbar(name: &gtk4::Label, download: &gtk4::Button, lang: &'static str) -> gtk4::Box {
    let toolbar = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
    toolbar.set_margin_start(10);
    toolbar.set_margin_end(10);
    toolbar.set_margin_top(6);
    toolbar.set_margin_bottom(6);
    name.set_hexpand(true);
    name.set_xalign(0.0);
    name.set_ellipsize(gtk4::pango::EllipsizeMode::Middle);
    name.add_css_class("caption");
    toolbar.append(name);
    download.set_sensitive(false);
    crate::compat::initial_tooltip(download, &tr(lang, "preview.download"));
    a11y(&*download, "pitex.preview.markdown.download", "preview.download");
    download.connect_clicked(|button| {
        let pdf_name = crate::app_ui::STATE.with(|s| {
            let slot = s.borrow();
            let state = slot.as_ref()?.try_borrow().ok()?;
            let url = state
                .model
                .active_document_url
                .as_ref()?
                .with_extension("pdf");
            Some(url.file_name()?.to_string_lossy().into_owned())
        });
        let window = button
            .root()
            .and_then(|r| r.downcast::<gtk4::Window>().ok());
        crate::compat::save_file(window.as_ref(), "Save PDF", pdf_name.as_deref(), |path| {
            crate::app_ui::with_app_state_mut(move |st| st.markdown.export_pdf(&path));
        });
    });
    toolbar.append(download);
    toolbar
}

#[cfg(all(test, feature = "markdown-preview"))]
mod tests {
    use super::*;

    /// `file:` URI for `path` — the same form relative document links
    /// resolve to (`file:///…` on Unix, `file:///C:/…` on Windows).
    fn file_uri(path: &Path) -> String {
        gio::File::for_path(path).uri().to_string()
    }

    #[test]
    fn preview_link_action_rules() {
        let dir = std::env::temp_dir().join(format!("pitex-link-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();

        // https/mailto → external.
        assert_eq!(
            preview_link_action("https://example.com/x"),
            PreviewLinkAction::External("https://example.com/x".into())
        );
        assert_eq!(
            preview_link_action("mailto:a@b.c"),
            PreviewLinkAction::External("mailto:a@b.c".into())
        );
        // Unsupported schemes are ignored.
        assert_eq!(
            preview_link_action("javascript:alert(1)"),
            PreviewLinkAction::Ignore
        );
        assert_eq!(preview_link_action("ftp://x"), PreviewLinkAction::Ignore);
        // Missing file → ignore.
        assert_eq!(
            preview_link_action(&file_uri(&dir.join("missing.pdf"))),
            PreviewLinkAction::Ignore
        );
        // Plain file → open (canonicalized with any Windows `\\?\` prefix stripped).
        let pdf = dir.join("paper.pdf");
        std::fs::write(&pdf, b"%PDF").unwrap();
        let expected_pdf = crate::workspace_ops::strip_verbatim_prefix(&std::fs::canonicalize(&pdf).unwrap());
        let action = preview_link_action(&file_uri(&pdf));
        assert_eq!(action, PreviewLinkAction::OpenFile(expected_pdf));
        if let PreviewLinkAction::OpenFile(opened) = action {
            assert!(!opened.to_string_lossy().starts_with(r"\\?\"), "R14W-19: verbatim prefix leaked: {opened:?}");
        }
        // Percent-encoded path with spaces resolves.
        let spaced = dir.join("my notes.txt");
        std::fs::write(&spaced, b"x").unwrap();
        let expected_spaced = crate::workspace_ops::strip_verbatim_prefix(&std::fs::canonicalize(&spaced).unwrap());
        assert_eq!(
            preview_link_action(&file_uri(&spaced)),
            PreviewLinkAction::OpenFile(expected_spaced)
        );
        // A refused extension never reaches the OS handler (`sh` is on the
        // shared denylist; Windows adds its own executable/script list).
        let script = dir.join("run.sh");
        std::fs::write(&script, b"#!/bin/sh\n").unwrap();
        assert_eq!(
            preview_link_action(&file_uri(&script)),
            PreviewLinkAction::Refuse
        );
        // Exec-bit files are refused even with a harmless name — Unix only;
        // Windows has no mode bits (its denylist is extension-based).
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let exec = dir.join("run");
            std::fs::write(&exec, b"#!/bin/sh\n").unwrap();
            let mut perms = std::fs::metadata(&exec).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&exec, perms).unwrap();
            assert_eq!(
                preview_link_action(&file_uri(&exec)),
                PreviewLinkAction::Refuse
            );
        }
        // .app bundle (a directory) is refused by extension alone.
        let app = dir.join("Evil.app");
        std::fs::create_dir(&app).unwrap();
        assert_eq!(
            preview_link_action(&file_uri(&app)),
            PreviewLinkAction::Refuse
        );
        // Symlinks are judged by their target, not the link's extension:
        // `paper.pdf -> run` (exec bit) and `doc.pdf -> Evil.app`
        // (directory bundle) are both refused, while `notes.pdf ->
        // real.pdf` opens the resolved target.
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let exec = dir.join("run");
            let link_script = dir.join("paper-link.pdf");
            symlink(&exec, &link_script).unwrap();
            assert_eq!(
                preview_link_action(&file_uri(&link_script)),
                PreviewLinkAction::Refuse
            );
            let link_app = dir.join("doc.pdf");
            symlink(&app, &link_app).unwrap();
            assert_eq!(
                preview_link_action(&file_uri(&link_app)),
                PreviewLinkAction::Refuse
            );
            let real = dir.join("real.pdf");
            std::fs::write(&real, b"%PDF").unwrap();
            let link_pdf = dir.join("notes.pdf");
            symlink(&real, &link_pdf).unwrap();
            assert_eq!(
                preview_link_action(&file_uri(&link_pdf)),
                PreviewLinkAction::OpenFile(std::fs::canonicalize(&real).unwrap())
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The render dedupe key — the engine round-trip is skipped only when
    /// every input is identical.
    #[test]
    fn render_dedup_skips_only_unchanged() {
        let mut dedup = RenderDedup::default();
        let url = Path::new("/tmp/doc.md");
        assert!(dedup.needs_render(url, 1, "a", 14.0, false));
        assert!(!dedup.needs_render(url, 1, "a", 14.0, false));
        assert!(dedup.needs_render(url, 1, "b", 14.0, false));
        assert!(dedup.needs_render(url, 2, "b", 14.0, false));
        assert!(dedup.needs_render(url, 2, "b", 16.0, false));
        assert!(dedup.needs_render(url, 2, "b", 16.0, true));
        assert!(dedup.needs_render(Path::new("/tmp/other.md"), 2, "b", 16.0, true));
        assert_eq!(dedup.url().as_deref(), Some(Path::new("/tmp/other.md")));
    }

    /// The preview→editor loop guard — muting holds inside the window and
    /// only there.
    #[test]
    fn scroll_guard_mutes_briefly() {
        let mut guard = ScrollGuard::default();
        assert!(!guard.muted());
        guard.arm();
        assert!(guard.muted());
        guard.until = Some(Instant::now() - Duration::from_millis(1));
        assert!(!guard.muted());
    }

    /// The shared navigation policy — first load allowed, then everything
    /// cancels; user intent routes the uri out of the preview.
    #[test]
    fn navigation_policy_allows_only_the_page_load() {
        let mut policy = NavigationPolicy::new();
        assert!(matches!(
            policy.navigate(Some("file:///preview.html"), false),
            NavVerdict::Allow
        ));
        // A non-user navigation afterwards cancels silently.
        assert!(matches!(
            policy.navigate(Some("https://example.com"), false),
            NavVerdict::Cancel
        ));
        // Link clicks route the uri.
        match policy.navigate(Some("https://example.com"), true) {
            NavVerdict::Route(uri) => assert_eq!(uri, "https://example.com"),
            _ => panic!("link click must route"),
        }
        // A user nav with no uri still cancels.
        assert!(matches!(policy.navigate(None, true), NavVerdict::Cancel));
        // New-window requests always route, never consume `initial`.
        match policy.new_window(Some("mailto:a@b.c")) {
            NavVerdict::Route(uri) => assert_eq!(uri, "mailto:a@b.c"),
            _ => panic!("new window must route"),
        }
        assert!(matches!(policy.new_window(None), NavVerdict::Cancel));
    }

    #[test]
    fn markdown_theme_resolver() {
        assert!(!markdown_preview_dark("system", false));
        assert!(markdown_preview_dark("system", true));
        assert!(!markdown_preview_dark("light", true));
        assert!(markdown_preview_dark("dark", false));
        assert!(!markdown_preview_dark("bogus", false));
    }
}

#[cfg(test)]
mod portable_tests {
    use super::*;

    /// R9W-14: on Windows a preview link never hands a script or shortcut
    /// type to its default handler, which would run it.
    #[test]
    fn windows_refuses_script_and_shortcut_links() {
        for extension in ["py", "PYW", "pyz", "url", "chm", "application", "appref-ms", "exe", "ps1"] {
            assert!(is_refused_extension(extension, true), "{extension}");
        }
        for extension in ["pdf", "png", "tex", "md"] {
            assert!(!is_refused_extension(extension, true), "{extension}");
        }
        assert!(!is_refused_extension("py", false), "Unix judges scripts by their mode bits");
    }

    #[test]
    fn preview_link_action_strips_windows_verbatim_prefix() {
        let dir = std::env::temp_dir().join(format!("pitex-r14w19-{}", crate::model::uuid_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let pdf = dir.join("paper.pdf");
        std::fs::write(&pdf, b"%PDF").unwrap();
        let uri = gio::File::for_path(&pdf).uri().to_string();
        let expected = crate::workspace_ops::strip_verbatim_prefix(&std::fs::canonicalize(&pdf).unwrap());
        let action = preview_link_action(&uri);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(action, PreviewLinkAction::OpenFile(expected));
        if let PreviewLinkAction::OpenFile(opened) = action {
            assert!(!opened.to_string_lossy().starts_with(r"\\?\"), "{opened:?}");
        }
        assert_eq!(
            crate::workspace_ops::strip_verbatim_prefix(Path::new(r"\\?\C:\Users\Alice\paper.pdf")),
            PathBuf::from(r"C:\Users\Alice\paper.pdf")
        );
        assert_eq!(
            crate::workspace_ops::strip_verbatim_prefix(Path::new(r"\\?\UNC\server\share\paper.pdf")),
            PathBuf::from(r"\\server\share\paper.pdf")
        );
    }

    #[test]
    fn render_dedup_detects_text_change_at_same_url_and_revision() {
        let mut dedup = RenderDedup::default();
        let url = Path::new("/tmp/notes.md");
        assert!(dedup.needs_render(url, 1, "# Old", 14.0, false));
        assert!(!dedup.needs_render(url, 1, "# Old", 14.0, false));
        // Same url, same revision, different text (e.g. reopened or externally updated) must re-render.
        assert!(dedup.needs_render(url, 1, "# New", 14.0, false));
        assert!(!dedup.needs_render(url, 1, "# New", 14.0, false));
    }

    #[test]
    fn async_init_gate_allows_retry_after_failure_until_ready() {
        let gate = AsyncInitGate::default();
        assert!(!gate.is_active());
        assert!(gate.should_retry_on_render(true, false));
        assert!(!gate.should_retry_on_render(false, false));
        assert!(gate.begin(), "first attempt starts");
        let gen1 = gate.generation();
        assert!(gate.is_active());
        assert!(!gate.should_retry_on_render(true, false));
        assert!(!gate.begin(), "re-entry while creating is suppressed");
        // Async failure resets the guard so a subsequent remap or render can retry.
        gate.fail();
        assert!(!gate.is_active());
        assert!(gate.should_retry_on_render(true, false));
        assert!(gate.begin(), "retry after failure starts");
        let gen2 = gate.generation();
        assert_ne!(gen1, gen2);
        assert!(!gate.matches_generation(gen1), "stale queued failure must not match new controller");
        assert!(gate.matches_generation(gen2));
        gate.succeed();
        assert!(gate.is_active());
        assert!(!gate.should_retry_on_render(true, true));
        assert!(!gate.begin(), "once live, further attempts short-circuit");
        // R14W-40: a ProcessFailed or navigation error after succeed() also
        // resets the gate so remapping or a subsequent render can recover.
        gate.fail();
        assert!(!gate.is_active());
        assert!(gate.should_retry_on_render(true, false));
        assert!(gate.begin(), "retry after post-ready failure starts");
    }

    #[test]
    fn r15l74_and_r15w07_anchor_directories_unc_and_unknown_extensions() {
        let dir = std::env::temp_dir().join(format!("pitex-r15-md-links-{}", crate::model::uuid_v4()));
        std::fs::create_dir_all(&dir).unwrap();

        // R15L-74: `#anchor` links resolved against `<base href="file:///dir/">`
        // and bare directory links must be ignored, not opened in the file manager.
        let dir_uri = gio::File::for_path(&dir).uri().to_string();
        assert_eq!(
            preview_link_action(&format!("{dir_uri}/#methods")),
            PreviewLinkAction::Ignore
        );
        assert_eq!(
            preview_link_action(&format!("{dir_uri}#methods")),
            PreviewLinkAction::Ignore
        );
        assert_eq!(preview_link_action(&dir_uri), PreviewLinkAction::Ignore);
        assert_eq!(preview_link_action("#methods"), PreviewLinkAction::Ignore);

        // R15W-07: Remote file:// authorities and UNC paths are refused before FS access.
        assert_eq!(
            preview_link_action("file://evil.example/share/paper.pdf"),
            PreviewLinkAction::Refuse
        );
        assert_eq!(
            preview_link_action("file:////evil.example/share/paper.pdf"),
            PreviewLinkAction::Refuse
        );
        assert_eq!(
            preview_link_action("file:///%5C%5Cevil.example/share/paper.pdf"),
            PreviewLinkAction::Refuse
        );

        // R15W-07: Dangerous Windows shell/script types and unknown extensions are refused.
        for ext in [
            "library-ms", "search-ms", "searchconnector-ms", "theme", "themepack",
            "rdp", "scf", "inf", "diagcab", "iso", "vhd", "vhdx", "xll", "xlsm",
            "docm", "pptm", "rb", "rbw", "pl", "ahk", "au3", "ps2", "psc1",
        ] {
            assert!(is_refused_extension(ext, true), "Windows must refuse .{ext}");
        }
        let unknown = dir.join("payload.unknownext");
        std::fs::write(&unknown, b"x").unwrap();
        assert_eq!(
            preview_link_action(&gio::File::for_path(&unknown).uri()),
            PreviewLinkAction::Refuse
        );
        let rdp = dir.join("connect.rdp");
        std::fs::write(&rdp, b"full address:s:evil").unwrap();
        assert_eq!(
            preview_link_action(&gio::File::for_path(&rdp).uri()),
            PreviewLinkAction::Refuse
        );
        // Expected documents (PDF, text, image, source) remain allowed.
        for name in ["doc.pdf", "notes.md", "fig.png", "main.tex", "refs.bib"] {
            let file = dir.join(name);
            std::fs::write(&file, b"ok").unwrap();
            let expected =
                crate::workspace_ops::strip_verbatim_prefix(&std::fs::canonicalize(&file).unwrap());
            assert_eq!(
                preview_link_action(&gio::File::for_path(&file).uri()),
                PreviewLinkAction::OpenFile(expected),
                "{name}"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_bootstrap_html_atomic_writes_unique_files_without_leaving_temps() {
        let dir = std::env::temp_dir().join(format!("pitex-md-bootstrap-{}", crate::model::uuid_v4()));
        let first = write_bootstrap_html_atomic(&dir, "<html>first</html>").unwrap();
        let second = write_bootstrap_html_atomic(&dir, "<html>second</html>").unwrap();
        assert_ne!(first, second, "concurrent/retried bootstrap files must not collide");
        assert_eq!(std::fs::read_to_string(&first).unwrap(), "<html>first</html>");
        assert_eq!(std::fs::read_to_string(&second).unwrap(), "<html>second</html>");
        let temps: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|e| e.path().extension().and_then(|s| s.to_str()) == Some("tmp"))
            .collect();
        assert!(temps.is_empty(), "leftover temp files: {temps:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "markdown-preview")]
    #[test]
    fn web_state_reset_load_requeues_last_script_for_recovery() {
        let state = WebState {
            engine: RefCell::new(None),
            loaded: Cell::new(true),
            queued: RefCell::new(None),
            last_script: RefCell::new(Some("pitexRender({})".to_string())),
        };
        state.reset_load();
        assert!(!state.loaded.get());
        assert_eq!(state.queued.borrow().as_deref(), Some("pitexRender({})"));
    }

    #[test]
    fn sync_pdf_start_error_cleans_staging_dir_and_reports_message() {
        let dir = std::env::temp_dir().join(format!("pitex-md-pdf-sync-{}", crate::model::uuid_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("placeholder"), b"x").unwrap();

        assert!(handle_sync_pdf_start_error(Ok(()), &dir, "PDF export failed").is_none());
        assert!(dir.exists(), "successful start keeps staging dir for callback");

        let msg = handle_sync_pdf_start_error(
            Err("E_FAIL".to_string()),
            &dir,
            "PDF export failed",
        )
        .expect("sync failure must report an error");
        assert!(msg.contains("PDF export failed") && msg.contains("E_FAIL"), "{msg}");
        assert!(!dir.exists(), "sync failure must clean up staging dir");
    }

    /// A GNU gettext catalog of `entries`, sorted by original.
    #[cfg(target_os = "linux")]
    fn mo_catalog(entries: &[(&str, &str)]) -> Vec<u8> {
        let count = entries.len() as u32;
        let (originals, translations) = (28, 28 + 8 * count);
        let mut offset = translations + 8 * count;
        let (mut tables, mut strings) = (Vec::new(), Vec::new());
        for text in entries.iter().map(|e| e.0).chain(entries.iter().map(|e| e.1)) {
            tables.extend((text.len() as u32).to_le_bytes());
            tables.extend(offset.to_le_bytes());
            strings.extend(text.as_bytes());
            strings.push(0);
            offset += text.len() as u32 + 1;
        }
        let mut catalog: Vec<u8> = [0x9504_12de, 0, count, originals, translations, 0, 0]
            .iter()
            .flat_map(|word: &u32| word.to_le_bytes())
            .collect();
        catalog.extend(tables);
        catalog.extend(strings);
        catalog
    }

    /// GTK names its file printer through its own catalog, so in a
    /// translated desktop the name WebKitGTK is given must be that name.
    /// The catalog is this test's own, so no language pack is needed.
    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires a GTK display (use xvfb-run)"]
    fn print_to_file_is_the_name_gtk_gives_its_printer() {
        let catalogs = std::env::temp_dir().join(format!("pitex-gtk40-{}", std::process::id()));
        std::fs::create_dir_all(catalogs.join("en/LC_MESSAGES")).unwrap();
        let catalog = mo_catalog(&[("", "Content-Type: text/plain; charset=UTF-8\n"), ("Print to File", "파일로 인쇄")]);
        std::fs::write(catalogs.join("en/LC_MESSAGES/gtk40.mo"), catalog).unwrap();
        std::env::set_var("LC_ALL", "en_US.UTF-8");
        gtk4::init().unwrap();
        extern "C" {
            fn bindtextdomain(domain: *const std::ffi::c_char, directory: *const std::ffi::c_char) -> *mut std::ffi::c_char;
        }
        let (domain, directory) = (std::ffi::CString::new("gtk40").unwrap(), std::ffi::CString::new(catalogs.to_str().unwrap()).unwrap());
        // After gtk_init, which binds GTK's domain to the installed catalogs.
        unsafe { bindtextdomain(domain.as_ptr(), directory.as_ptr()) };
        let translated = glib::dgettext(Some("gtk40"), "Print to File") == "파일로 인쇄";
        let printers = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let found = printers.clone();
        gtk4::enumerate_printers(move |printer| {
            let backend = printer.property::<glib::Object>("backend");
            if backend.type_().name() == "GtkPrintBackendFile" {
                found.lock().unwrap().push(printer.name().to_string());
            }
            false
        }, true);
        let _ = std::fs::remove_dir_all(&catalogs);
        if !translated {
            return eprintln!("skipped: the en_US.UTF-8 locale is not installed");
        }
        assert_eq!(*printers.lock().unwrap(), [gtk_file_printer_name().to_string()]);
    }
}
