//! WebView2 (Microsoft Edge, Evergreen runtime) engine — there is no
//! WebKitGTK on Windows, so the shared renderer page lives in an
//! `ICoreWebView2` hosted as a *child HWND* of the GTK toplevel.
//!
//! Airspace: a child HWND always draws above GTK's own rendering of the
//! same window. Popovers/menus/dialogs are unaffected — they're real Win32
//! popup windows — but in-surface overlay widgets can't paint over the web
//! view. Toasts are the only such overlay, so the shared `set_covered`
//! hint hides the controller while one is open.
//!
//! Bounds: GTK4 dropped the `size-allocate` signal, so a frame-clock tick
//! syncs the HWND's pixel rect with the placeholder's allocation — ticks
//! only run while the widget maps and frames render, and `sync` early-outs
//! when nothing moved.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::OnceLock;

use gtk4::glib::translate::ToGlibPtr;
use gtk4::glib::gobject_ffi;
use gtk4::prelude::*;

use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::{
    take_pwstr, CreateCoreWebView2ControllerCompletedHandler,
    CreateCoreWebView2EnvironmentCompletedHandler, NavigationCompletedEventHandler,
    NavigationStartingEventHandler, NewWindowRequestedEventHandler, PrintToPdfCompletedHandler,
    ProcessFailedEventHandler, WebMessageReceivedEventHandler,
};
use windows::core::{s, w, Interface, BOOL, HRESULT, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

use super::{
    handle_sync_pdf_start_error, write_bootstrap_html_atomic, AsyncInitGate, EngineHooks,
    NavVerdict, NavigationPolicy, PREVIEW_HTML,
};

// Only two GDK-Win32 entries are needed — pulling `gdk4-win32` for them
// drags in `StaticType` impls that reference symbols current GTK4 no
// longer exports (hcursor/display-manager plumbing), breaking the link.
extern "C" {
    fn gdk_win32_surface_get_type() -> usize;
    fn gdk_win32_surface_get_handle(
        surface: *mut gtk4::gdk::ffi::GdkSurface,
    ) -> *mut core::ffi::c_void;
}

/// The stub loader's only two exports this app needs — every other WebView2
/// API is a COM vtable call. Resolving them via `LoadLibraryW` (not the sys
/// crate's `#[link]` imports, which would make the DLL a hard dependency of
/// `pitex.exe` itself) means a missing loader only degrades the preview to
/// the status page; the app still starts.
type GetVersionFn = unsafe extern "system" fn(PCWSTR, *mut PWSTR) -> HRESULT;
type CreateEnvironmentFn = unsafe extern "system" fn(
    PCWSTR,
    PCWSTR,
    *mut core::ffi::c_void,
    *mut core::ffi::c_void,
) -> HRESULT;

struct Loader {
    get_version: GetVersionFn,
    create_environment: CreateEnvironmentFn,
}

/// Resolved once and kept for the process lifetime — WebView2's callbacks
/// can outlive any individual call path, so the module is never freed.
fn loader() -> Option<&'static Loader> {
    static LOADER: OnceLock<Option<Loader>> = OnceLock::new();
    LOADER
        .get_or_init(|| {
            let module = unsafe { LoadLibraryW(w!("WebView2Loader.dll")) }.ok()?;
            Some(Loader {
                get_version: unsafe {
                    core::mem::transmute(GetProcAddress(
                        module,
                        s!("GetAvailableCoreWebView2BrowserVersionString"),
                    )?)
                },
                create_environment: unsafe {
                    core::mem::transmute(GetProcAddress(
                        module,
                        s!("CreateCoreWebView2EnvironmentWithOptions"),
                    )?)
                },
            })
        })
        .as_ref()
}

/// Probe for the Evergreen runtime without creating it — the caller shows
/// the status page when this is false and no engine is ever built. Covers
/// both "loader DLL absent" and "runtime not installed".
pub(super) fn runtime_available() -> bool {
    let Some(loader) = loader() else {
        return false;
    };
    let mut version = PWSTR::null();
    if unsafe { (loader.get_version)(PCWSTR::null(), &mut version) }.is_err() {
        return false;
    }
    !take_pwstr(version).is_empty()
}

/// The widget half of the preview — `placeholder` anchors the child HWND's
/// bounds in the GTK layout; everything COM lives behind `inner` so the
/// async callbacks can upgrade a `Weak`.
pub(super) struct Engine {
    inner: Rc<EngineInner>,
}

struct EngineInner {
    /// Inert GTK child whose allocation the HWND mirrors.
    placeholder: gtk4::Box,
    /// Set once `CreateCoreWebView2Controller` completes.
    live: RefCell<Option<Live>>,
    /// Environment→controller creation gate: resets on every failure so a
    /// remap can retry, and short-circuits once live.
    init: AsyncInitGate,
    /// True once the initial bootstrap page completed loading for the active controller.
    page_loaded: Cell<bool>,
    /// Per-instance bootstrap HTML file removed on reset or drop.
    bootstrap_file: RefCell<Option<PathBuf>>,
    /// An in-surface overlay (toast) is open — hide the HWND.
    covered: Cell<bool>,
    /// Last `(visible, bounds)` sent to WebView2, avoiding redundant COM IPC.
    last_sync: Cell<Option<(bool, Option<(i32, i32, i32, i32)>)>>,
    /// Active frame-clock `after-paint` handler while mapped.
    clock_handler: RefCell<Option<(gtk4::gdk::FrameClock, gtk4::glib::SignalHandlerId)>>,
    hooks: EngineHooks,
    policy: RefCell<NavigationPolicy>,
}

struct Live {
    controller: ICoreWebView2Controller,
    webview: ICoreWebView2,
}

impl Drop for EngineInner {
    fn drop(&mut self) {
        if let Some((clock, id)) = self.clock_handler.borrow_mut().take() {
            clock.disconnect(id);
        }
        if let Some(live) = self.live.borrow_mut().take() {
            let _ = unsafe { live.controller.Close() };
        }
        if let Some(page) = self.bootstrap_file.borrow_mut().take() {
            let _ = std::fs::remove_file(page);
        }
    }
}

impl Engine {
    /// Attach the placeholder under `host`; the controller itself is created
    /// lazily once the placeholder maps (its toplevel HWND exists by then).
    /// `None` means the WebView2 runtime is missing — the status-page path.
    pub(super) fn create(host: &gtk4::Box, hooks: EngineHooks) -> Option<Self> {
        if !runtime_available() {
            return None;
        }
        let placeholder = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        placeholder.set_vexpand(true);
        placeholder.set_hexpand(true);
        let inner = Rc::new(EngineInner {
            placeholder: placeholder.clone(),
            live: RefCell::new(None),
            init: AsyncInitGate::default(),
            page_loaded: Cell::new(false),
            bootstrap_file: RefCell::new(None),
            covered: Cell::new(false),
            last_sync: Cell::new(None),
            clock_handler: RefCell::new(None),
            hooks,
            policy: RefCell::new(NavigationPolicy::new()),
        });
        // Signals connect before the append — adding to an already-mapped
        // tree maps the widget synchronously.
        {
            let weak = Rc::downgrade(&inner);
            placeholder.connect_map(move |widget| {
                if let Some(inner) = weak.upgrade() {
                    if let Some((old_clock, old_id)) = inner.clock_handler.borrow_mut().take() {
                        old_clock.disconnect(old_id);
                    }
                    if let Some(clock) = widget.frame_clock() {
                        let weak_paint = weak.clone();
                        let id = clock.connect_after_paint(move |_| {
                            if let Some(inner) = weak_paint.upgrade() {
                                inner.sync();
                            }
                        });
                        *inner.clock_handler.borrow_mut() = Some((clock, id));
                    }
                    inner.follow_parent();
                    inner.ensure_controller();
                    inner.sync();
                }
            });
        }
        {
            let weak = Rc::downgrade(&inner);
            placeholder.connect_unmap(move |_| {
                if let Some(inner) = weak.upgrade() {
                    if let Some((clock, id)) = inner.clock_handler.borrow_mut().take() {
                        clock.disconnect(id);
                    }
                    inner.hide();
                }
            });
        }
        {
            let weak = Rc::downgrade(&inner);
            // `_local`: the closure's Weak isn't Send — notify handlers on
            // glib Objects otherwise demand Send + Sync.
            placeholder.connect_notify_local(Some("scale-factor"), move |_, _| {
                if let Some(inner) = weak.upgrade() {
                    inner.sync();
                }
            });
        }
        host.append(&placeholder);
        Some(Self { inner })
    }

    /// `pitexRender`/`pitexScrollToLine` — fire-and-forget page JavaScript.
    /// A `None` `live` means creation is still in flight; the shared queue
    /// keeps the newest render until `loaded` fires.
    pub(super) fn eval(&self, script: &str) {
        let live = self.inner.live.borrow();
        if let Some(live) = live.as_ref() {
            let script = HSTRING::from(script);
            let _ = unsafe {
                live.webview
                    .ExecuteScript(&script, None::<&ICoreWebView2ExecuteScriptCompletedHandler>)
            };
        }
    }

    /// Retry creating an inactive, absent controller when a subsequent render
    /// arrives while the placeholder is still mapped (e.g. after a crash or
    /// navigation failure without an intervening unmap/remap).
    pub(super) fn retry_if_mapped(&self) {
        if self.inner.init.should_retry_on_render(
            self.inner.placeholder.is_mapped(),
            self.inner.live.borrow().is_some(),
        ) {
            self.inner.ensure_controller();
        }
    }

    /// WebView2's own print path — same paginated output the shared print
    /// CSS produces. It prints into a private folder; the finished PDF then
    /// replaces `path` through the store's checked replace, like every other
    /// PDF export. `failed_message` covers the bare `is_successful = false`
    /// case which carries no HRESULT text.
    pub(super) fn print_to_pdf(&self, path: &Path, failed_message: &str) {
        let webview = self
            .inner
            .live
            .borrow()
            .as_ref()
            .map(|live| live.webview.clone());
        let Some(webview) = webview else {
            self.inner.toast(failed_message.to_string());
            return;
        };
        let Ok(webview) = webview.cast::<ICoreWebView2_7>() else {
            self.inner.toast(failed_message.to_string());
            return;
        };
        let dir = match crate::embedded_preview::create_export_dir() {
            Ok(dir) => dir,
            Err(error) => return self.inner.toast(error.to_string()),
        };
        let printed = dir.join("print.pdf");
        let path = path.to_path_buf();
        let result = HSTRING::from(printed.as_path());
        let inner = Rc::downgrade(&self.inner);
        let failed = failed_message.to_string();
        let dir_for_callback = dir.clone();
        let start_result = unsafe {
            webview.PrintToPdf(
                &result,
                None::<&ICoreWebView2PrintSettings>,
                &PrintToPdfCompletedHandler::create(Box::new(move |result, success| {
                    let message = match result {
                        Err(error) => Some(error.message().to_string()),
                        Ok(()) if !success => Some(failed.clone()),
                        Ok(()) => std::fs::read(&printed)
                            .map_err(|_| format!("The file {} could not be saved.", path.display()))
                            .and_then(|bytes| {
                                document_session_core::AtomicDocumentStore::replace_bytes(&bytes, &path)
                            })
                            .err(),
                    };
                    let _ = std::fs::remove_dir_all(&dir_for_callback);
                    if let (Some(inner), Some(message)) = (inner.upgrade(), message) {
                        inner.toast(message);
                    }
                    Ok(())
                })),
            )
        }
        .map_err(|error| error.message().to_string());
        if let Some(message) = handle_sync_pdf_start_error(start_result, &dir, failed_message) {
            self.inner.toast(message);
        }
    }

    pub(super) fn follow_parent(&self) {
        self.inner.follow_parent();
    }

    /// Toast cover hint — see the module docs on airspace.
    pub(super) fn set_covered(&self, covered: bool) {
        self.inner.covered.set(covered);
        self.inner.sync();
    }
}

impl EngineInner {
    /// The toplevel's HWND — `None` until the placeholder is realized.
    /// The GType check keeps a non-Win32 surface (e.g. a WSLg/Wayland
    /// backend) from reaching the Win32 getter: `None`, not UB.
    fn parent_hwnd(&self) -> Option<HWND> {
        let surface = self.placeholder.native()?.surface()?;
        unsafe {
            let raw: *mut gtk4::gdk::ffi::GdkSurface = surface.to_glib_none().0;
            let instance = raw as *mut gobject_ffi::GTypeInstance;
            if gobject_ffi::g_type_check_instance_is_a(instance, gdk_win32_surface_get_type())
                == 0
            {
                return None;
            }
            let hwnd = gdk_win32_surface_get_handle(raw);
            (!hwnd.is_null()).then_some(HWND(hwnd))
        }
    }

    /// The preview pane moves between toplevels (the detached preview
    /// window), so a live child HWND follows the placeholder's new parent.
    fn follow_parent(&self) {
        let live = self.live.borrow();
        let (Some(live), Some(parent)) = (live.as_ref(), self.parent_hwnd()) else { return };
        let mut current = HWND::default();
        if unsafe { live.controller.ParentWindow(&mut current) }.is_ok() && current != parent {
            let _ = unsafe { live.controller.SetParentWindow(parent) };
            self.last_sync.set(None);
        }
    }

    /// Kick the async environment→controller chain. `init` suppresses
    /// re-entry while creating and short-circuits after success; any failure
    /// resets the gate and exposes a retryable error so remapping the pane
    /// recovers cleanly.
    fn ensure_controller(self: &Rc<Self>) {
        if !self.init.begin() {
            return;
        }
        let Some(loader) = (self.parent_hwnd().is_some()).then(loader).flatten() else {
            // Surface not realized yet, or the loader DLL vanished between
            // the `new()` probe and now — the next map retries.
            self.init.fail();
            return;
        };
        // The loader needs an STA thread — GTK's main loop is one already
        // (S_FALSE), and an MTA (RPC_E_CHANGED_MODE) just makes the
        // environment call fail into the retryable path.
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        // Evergreen runtime only; per-user data under %LOCALAPPDATA%\<channel>.
        let user_data = dirs::data_local_dir().map(|dir| {
            let dir = dir.join(crate::identity::current().xdg_dir_name).join("WebView2");
            let _ = std::fs::create_dir_all(&dir);
            HSTRING::from(dir.as_os_str())
        });
        let empty = HSTRING::from("");
        let user_data = PCWSTR(user_data.as_ref().unwrap_or(&empty).as_ptr());
        let weak = Rc::downgrade(self);
        let handler = CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(
            move |result, environment| {
                if let Some(inner) = weak.upgrade() {
                    inner.environment_ready(result, environment);
                }
                Ok(())
            },
        ));
        if let Err(error) = unsafe {
            (loader.create_environment)(
                PCWSTR::null(),
                user_data,
                std::ptr::null_mut(), // no ICoreWebView2EnvironmentOptions
                handler.as_raw(),
            )
        }
        .ok()
        {
            self.init.fail();
            self.toast(format!("Markdown preview could not start: {}", error.message()));
        }
    }

    fn environment_ready(
        self: &Rc<Self>,
        result: windows::core::Result<()>,
        environment: Option<ICoreWebView2Environment>,
    ) {
        let environment = match (result, environment) {
            (Ok(()), Some(environment)) => environment,
            (Err(error), _) => {
                self.init.fail();
                self.toast(format!("Markdown preview could not start: {}", error.message()));
                return;
            }
            (Ok(()), None) => {
                self.init.fail();
                self.toast("Markdown preview could not start.".to_string());
                return;
            }
        };
        // Re-query the current toplevel HWND: detaching or re-attaching the
        // preview while the environment started changes the placeholder's parent.
        let Some(parent) = self.parent_hwnd() else {
            self.init.fail();
            return;
        };
        let weak = Rc::downgrade(self);
        let handler = CreateCoreWebView2ControllerCompletedHandler::create(Box::new(
            move |result, controller| {
                if let Some(inner) = weak.upgrade() {
                    inner.controller_ready(result, controller);
                } else if let Some(controller) = controller {
                    let _ = unsafe { controller.Close() };
                }
                Ok(())
            },
        ));
        if let Err(error) = unsafe { environment.CreateCoreWebView2Controller(parent, &handler) } {
            self.init.fail();
            self.toast(format!("Markdown preview could not start: {}", error.message()));
        }
    }

    fn controller_ready(
        self: &Rc<Self>,
        result: windows::core::Result<()>,
        controller: Option<ICoreWebView2Controller>,
    ) {
        let controller = match (result, controller) {
            (Ok(()), Some(controller)) => controller,
            (Err(error), _) => {
                self.init.fail();
                self.toast(format!("Markdown preview could not start: {}", error.message()));
                return;
            }
            (Ok(()), None) => {
                self.init.fail();
                self.toast("Markdown preview could not start.".to_string());
                return;
            }
        };
        // The controller stays in raw-pixel bounds mode (the default for a
        // non-composition controller); monitor-scale detection lets the
        // runtime re-rasterize when the window crosses DPIs.
        if let Ok(controller3) = controller.cast::<ICoreWebView2Controller3>() {
            unsafe {
                let _ = controller3.SetShouldDetectMonitorScaleChanges(true);
            }
        }
        let webview = match unsafe { controller.CoreWebView2() } {
            Ok(webview) => webview,
            Err(error) => {
                let _ = unsafe { controller.Close() };
                self.init.fail();
                self.toast(format!("Markdown preview could not start: {}", error.message()));
                return;
            }
        };
        let generation = self.init.generation();
        self.page_loaded.set(false);
        *self.policy.borrow_mut() = NavigationPolicy::new();
        Self::lock_down(&webview);
        self.add_bridge_shim(&webview);
        if let Err(error) = self.wire_events(&webview, generation) {
            let _ = unsafe { controller.Close() };
            self.init.fail();
            self.toast(format!("Markdown preview could not start: {}", error.message()));
            return;
        }
        let page = match self.write_bootstrap_html() {
            Ok(page) => page,
            Err(detail) => {
                let _ = unsafe { controller.Close() };
                self.init.fail();
                self.toast(format!("Markdown preview could not start: {detail}"));
                return;
            }
        };
        *self.live.borrow_mut() = Some(Live {
            controller,
            webview: webview.clone(),
        });
        self.last_sync.set(None);
        self.follow_parent();
        self.sync();
        let uri = gtk4::gio::File::for_path(&page).uri();
        let uri = HSTRING::from(uri.as_str());
        if let Err(error) = unsafe { webview.Navigate(&uri) } {
            self.fail_and_reset(format!("Markdown preview could not start: {}", error.message()));
        }
    }

    /// Match the WebKit build's fixed page: no DevTools, context menus, zoom
    /// UI, status bar, script dialogs, error pages, or host objects. Web
    /// messaging stays on — `pitexScroll` rides it.
    fn lock_down(webview: &ICoreWebView2) {
        let Ok(settings) = (unsafe { webview.Settings() }) else {
            return;
        };
        unsafe {
            let _ = settings.SetAreDevToolsEnabled(false);
            let _ = settings.SetAreDefaultContextMenusEnabled(false);
            let _ = settings.SetIsZoomControlEnabled(false);
            let _ = settings.SetIsStatusBarEnabled(false);
            let _ = settings.SetAreDefaultScriptDialogsEnabled(false);
            let _ = settings.SetIsBuiltInErrorPageEnabled(false);
            let _ = settings.SetAreHostObjectsAllowed(false);
            let _ = settings.SetIsWebMessageEnabled(true);
        }
    }

    /// `window.webkit.messageHandlers.pitexScroll.postMessage` →
    /// `window.chrome.webview.postMessage` — injected at document-created
    /// so the shared page is served verbatim, never forked.
    fn add_bridge_shim(&self, webview: &ICoreWebView2) {
        const SHIM: &str = "window.webkit={messageHandlers:{pitexScroll:{postMessage:function(m){window.chrome.webview.postMessage(m);}}}};";
        let _ = unsafe {
            webview.AddScriptToExecuteOnDocumentCreated(
                &HSTRING::from(SHIM),
                None::<&ICoreWebView2AddScriptToExecuteOnDocumentCreatedCompletedHandler>,
            )
        };
    }

    fn wire_events(
        self: &Rc<Self>,
        webview: &ICoreWebView2,
        generation: u64,
    ) -> windows::core::Result<()> {
        let mut token = 0i64;
        // Strict navigation: only the initial page load proceeds; anything
        // later is cancelled — user-initiated ones take the
        // `preview_link_action` route instead.
        let weak = Rc::downgrade(self);
        let handler = NavigationStartingEventHandler::create(Box::new(move |_, args| {
            let (Some(inner), Some(args)) = (weak.upgrade(), args) else {
                return Ok(());
            };
            let mut uri = PWSTR::null();
            unsafe { args.Uri(&mut uri)? };
            let uri = take_pwstr(uri);
            let mut user = BOOL(0);
            unsafe { args.IsUserInitiated(&mut user)? };
            let uri = (!uri.is_empty()).then_some(uri);
            let verdict = inner
                .policy
                .borrow_mut()
                .navigate(uri.as_deref(), user.as_bool());
            match verdict {
                NavVerdict::Allow => {}
                NavVerdict::Cancel => unsafe { args.SetCancel(true)? },
                NavVerdict::Route(uri) => {
                    unsafe { args.SetCancel(true)? };
                    inner.open_link(uri);
                }
            }
            Ok(())
        }));
        unsafe { webview.add_NavigationStarting(&handler, &mut token)? };
        // `target=_blank`/`window.open` — handled here means WebView2 never
        // opens its own window; the uri takes the same link route.
        let weak = Rc::downgrade(self);
        let handler = NewWindowRequestedEventHandler::create(Box::new(move |_, args| {
            let (Some(inner), Some(args)) = (weak.upgrade(), args) else {
                return Ok(());
            };
            unsafe { args.SetHandled(true)? };
            let mut uri = PWSTR::null();
            unsafe { args.Uri(&mut uri)? };
            let uri = take_pwstr(uri);
            if !uri.is_empty() {
                inner.open_link(uri);
            }
            Ok(())
        }));
        unsafe { webview.add_NewWindowRequested(&handler, &mut token)? };
        // Page load finished → mark ready and drain the queued render, or
        // tear down and reset the init gate if the initial load failed.
        let weak = Rc::downgrade(self);
        let handler = NavigationCompletedEventHandler::create(Box::new(move |_, args| {
            let (Some(inner), Some(args)) = (weak.upgrade(), args) else {
                return Ok(());
            };
            let mut success = BOOL(0);
            unsafe { args.IsSuccess(&mut success)? };
            if success.as_bool() {
                inner.page_loaded.set(true);
                inner.init.succeed();
                inner.loaded();
            } else if !inner.page_loaded.get() {
                inner.schedule_failure(generation, "Markdown preview could not load.".to_string());
            }
            Ok(())
        }));
        unsafe { webview.add_NavigationCompleted(&handler, &mut token)? };
        // Browser or renderer crash → tear down cleanly and allow retry on remap.
        let weak = Rc::downgrade(self);
        let handler = ProcessFailedEventHandler::create(Box::new(move |_, _| {
            if let Some(inner) = weak.upgrade() {
                inner.schedule_failure(
                    generation,
                    "Markdown preview stopped unexpectedly.".to_string(),
                );
            }
            Ok(())
        }));
        unsafe { webview.add_ProcessFailed(&handler, &mut token)? };
        // Preview→editor scroll sync — the shim posts the page's
        // `pitexScroll` payload (a bare JSON number).
        let weak = Rc::downgrade(self);
        let handler = WebMessageReceivedEventHandler::create(Box::new(move |_, args| {
            let (Some(inner), Some(args)) = (weak.upgrade(), args) else {
                return Ok(());
            };
            let mut json = PWSTR::null();
            unsafe { args.WebMessageAsJson(&mut json)? };
            if let Ok(line) = serde_json::from_str::<f64>(&take_pwstr(json)) {
                inner.scroll(line);
            }
            Ok(())
        }));
        unsafe { webview.add_WebMessageReceived(&handler, &mut token)? };
        Ok(())
    }

    /// Writes the shared page atomically under a per-PID filename in the
    /// user-data dir so relative `file:` images in Markdown resolve like
    /// WebKit's `file:///`-origin `load_html` without colliding across windows.
    fn write_bootstrap_html(&self) -> Result<PathBuf, String> {
        let dir = dirs::data_local_dir()
            .ok_or_else(|| "local data folder is unavailable".to_string())?
            .join(crate::identity::current().xdg_dir_name);
        let page = write_bootstrap_html_atomic(&dir, PREVIEW_HTML)?;
        if let Some(old) = self.bootstrap_file.borrow_mut().replace(page.clone()) {
            let _ = std::fs::remove_file(old);
        }
        Ok(page)
    }

    fn fail_and_reset(&self, message: String) {
        self.page_loaded.set(false);
        self.last_sync.set(None);
        if let Some(live) = self.live.borrow_mut().take() {
            let _ = unsafe { live.controller.Close() };
        }
        if let Some(page) = self.bootstrap_file.borrow_mut().take() {
            let _ = std::fs::remove_file(page);
        }
        self.init.fail();
        (self.hooks.reset)();
        self.toast(message);
    }

    fn schedule_failure(self: &Rc<Self>, generation: u64, message: String) {
        let weak = Rc::downgrade(self);
        gtk4::glib::idle_add_local_once(move || {
            if let Some(inner) = weak.upgrade() {
                if inner.init.matches_generation(generation)
                    && (inner.live.borrow().is_some() || inner.init.is_active())
                {
                    inner.fail_and_reset(message);
                }
            }
        });
    }

    /// Child-HWND placement — the placeholder's allocation in the pixels of
    /// the toplevel's window (bounds are raw pixels), plus
    /// visibility: mapped and not covered by an in-surface overlay.
    fn sync(&self) {
        let live = self.live.borrow();
        let Some(live) = live.as_ref() else {
            return;
        };
        let visible = self.placeholder.is_mapped() && !self.covered.get();
        let bounds = if visible { self.client_bounds() } else { None };
        let state = (visible, bounds.map(|r| (r.left, r.top, r.right, r.bottom)));
        if self.last_sync.get() == Some(state) {
            if visible {
                let _ = unsafe { live.controller.NotifyParentWindowPositionChanged() };
            }
            return;
        }
        self.last_sync.set(Some(state));
        unsafe {
            let _ = live.controller.SetIsVisible(visible);
            if visible {
                let _ = live.controller.NotifyParentWindowPositionChanged();
                if let Some(bounds) = bounds {
                    let _ = live.controller.SetBounds(bounds);
                }
            }
        }
    }

    fn hide(&self) {
        if let Some(live) = self.live.borrow().as_ref() {
            self.last_sync.set(Some((false, None)));
            let _ = unsafe { live.controller.SetIsVisible(false) };
        } else {
            self.last_sync.set(None);
        }
    }

    /// Placeholder bounds in the toplevel's HWND.
    fn client_bounds(&self) -> Option<RECT> {
        let [left, top, right, bottom] = crate::compat::window_edges(&self.placeholder)?;
        Some(RECT { left, top, right, bottom })
    }

    fn open_link(&self, uri: String) {
        (self.hooks.open_link)(uri);
    }

    fn loaded(&self) {
        (self.hooks.loaded)();
    }

    fn scroll(&self, line: f64) {
        (self.hooks.scroll)(line);
    }

    fn toast(&self, message: String) {
        (self.hooks.toast)(message);
    }
}
