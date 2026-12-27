//! Rust port of `Packages/TexApp/Sources/MacPlatform` — the Linux
//! implementations of every AppPorts contract. Where macOS uses
//! security-scoped bookmarks, Linux uses canonicalized-path leases.

use app_ports::{
    FileAccessLease, FileCapability, FileCapabilityAccess, LogLevel, LogRecord,
    PDFCoordinateSpace, PDFPoint, PlatformPortError,
    ProcessRequest, ProcessResult,
};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use url::Url;
use uuid::Uuid;

// ─── File capability broker ────────────────────────────────────────────────

/// Linux has no security-scoped bookmarks; a capability is the canonical
/// absolute path plus the requested access, serialized as bytes. `begin_access`
/// re-resolves the path and reports `staleCapability` when the recorded inode
/// no longer resolves (mirroring `bookmarkDataIsStale`).
pub struct LinuxFileCapabilityBroker {
    active: Mutex<BTreeMap<Uuid, (PathBuf, FileCapabilityAccess)>>,
}
impl Default for LinuxFileCapabilityBroker {
    fn default() -> Self {
        Self::new()
    }
}
impl LinuxFileCapabilityBroker {
    pub fn new() -> Self {
        Self { active: Mutex::new(BTreeMap::new()) }
    }

    fn check_access(path: &Path, access: FileCapabilityAccess) -> bool {
        let readable = access::faccessat(path, libc::R_OK);
        match access {
            FileCapabilityAccess::ReadOnly => readable,
            FileCapabilityAccess::ReadWrite => readable && access::faccessat(path, libc::W_OK),
        }
    }
}
mod access {
    use std::ffi::CString;
    use std::path::Path;
    pub fn faccessat(path: &Path, mode: libc::c_int) -> bool {
        let Ok(c) = CString::new(path.as_os_str().as_encoded_bytes()) else {
            return false;
        };
        unsafe { libc::faccessat(libc::AT_FDCWD, c.as_ptr(), mode, 0) == 0 }
    }
}

/// Spawn a detached child and reap it on a background thread — dropping a
/// `std::process::Child` without `wait()` leaves a zombie until exit.
fn spawn_reaped(command: &mut std::process::Command) -> std::io::Result<()> {
    let mut child = command.spawn()?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}
impl app_ports::FileCapabilityBroker for LinuxFileCapabilityBroker {
    fn issue_capability(
        &self,
        url: &Path,
        access: FileCapabilityAccess,
    ) -> Result<FileCapability, PlatformPortError> {
        let exists = url.exists();
        if !exists || !Self::check_access(url, access) {
            return Err(PlatformPortError::AccessDenied(url.to_path_buf()));
        }
        let canonical = url
            .canonicalize()
            .map_err(|_| PlatformPortError::AccessDenied(url.to_path_buf()))?;
        // bookmark = "pitex-cap\0<access>\0<canonical path bytes>"
        let mut bookmark = b"pitex-cap\0".to_vec();
        bookmark.push(match access {
            FileCapabilityAccess::ReadOnly => b'r',
            FileCapabilityAccess::ReadWrite => b'w',
        });
        bookmark.push(0);
        bookmark.extend_from_slice(canonical.as_os_str().as_encoded_bytes());
        Ok(FileCapability { bookmark, access })
    }

    fn begin_access(
        &self,
        capability: &FileCapability,
    ) -> Result<FileAccessLease, PlatformPortError> {
        if capability.bookmark.is_empty() {
            return Err(PlatformPortError::InvalidCapability);
        }
        let resolved: PathBuf = {
            let marker = b"pitex-cap\0";
            if capability.bookmark.len() <= marker.len() + 1
                || !capability.bookmark.starts_with(marker)
                || capability.bookmark[marker.len() + 1] != 0
            {
                return Err(PlatformPortError::InvalidCapability);
            }
            let path_bytes = &capability.bookmark[marker.len() + 2..];
            use std::os::unix::ffi::OsStrExt;
            PathBuf::from(std::ffi::OsStr::from_bytes(path_bytes))
        };
        // A bookmark resolves to a canonical path; if the file vanished or the
        // canonical path changed underneath us, the capability is stale.
        let canonical = resolved
            .canonicalize()
            .map_err(|_| PlatformPortError::StaleCapability(resolved.clone()))?;
        if canonical != resolved {
            return Err(PlatformPortError::StaleCapability(resolved));
        }
        if !Self::check_access(&resolved, capability.access) {
            return Err(PlatformPortError::AccessDenied(resolved));
        }
        let lease = FileAccessLease { id: Uuid::new_v4(), url: resolved.clone(), access: capability.access };
        self.active.lock().unwrap().insert(lease.id, (resolved, capability.access));
        Ok(lease)
    }

    fn end_access(&self, lease: FileAccessLease) -> Result<(), PlatformPortError> {
        match self.active.lock().unwrap().remove(&lease.id) {
            Some(_) => Ok(()),
            None => Err(PlatformPortError::InvalidCapability),
        }
    }
}

// ─── Process executor ──────────────────────────────────────────────────────

/// Mirrors `MacProcessExecutor`: one running process per request id, output
/// captured through temp files, `terminate` maps to SIGTERM.
pub struct LinuxProcessExecutor {
    running: Mutex<BTreeMap<Uuid, Arc<RunningProcess>>>,
}
struct RunningProcess {
    child: Mutex<std::process::Child>,
    /// Captured at spawn so `terminate` never has to lock `child` (which
    /// `execute` holds across `wait()` for the process's whole lifetime).
    /// The pid cannot be recycled while the entry is live: `wait()` has not
    /// reaped it yet, so a SIGTERM to a zombie is a harmless no-op.
    pid: libc::pid_t,
}
impl Default for LinuxProcessExecutor {
    fn default() -> Self {
        Self::new()
    }
}
impl LinuxProcessExecutor {
    pub fn new() -> Self {
        Self { running: Mutex::new(BTreeMap::new()) }
    }
}
impl app_ports::ProcessExecuting for LinuxProcessExecutor {
    fn execute(&self, request: &ProcessRequest) -> Result<ProcessResult, PlatformPortError> {
        {
            let running = self.running.lock().unwrap();
            if running.contains_key(&request.id) {
                return Err(PlatformPortError::OperationInProgress(format!(
                    "process {}",
                    request.id
                )));
            }
        }
        let executable = &request.executable;
        let is_executable = executable.is_file() && access::faccessat(executable, libc::X_OK);
        if !is_executable {
            return Err(PlatformPortError::ProcessLaunchFailed {
                executable: executable.clone(),
                reason: "The executable does not exist or is not executable.".to_string(),
            });
        }

        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};

        let temporary_directory = std::env::temp_dir()
            .join(format!("texapp-process-{}", request.id.as_simple()));
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&temporary_directory)
            .map_err(|e| PlatformPortError::ProcessLaunchFailed {
                executable: executable.clone(),
                reason: e.to_string(),
            })?;
        let output_path = temporary_directory.join("stdout");
        let error_path = temporary_directory.join("stderr");
        let open_private = |path: &Path| {
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(path)
        };
        let (output_file, error_file) = match (open_private(&output_path), open_private(&error_path)) {
            (Ok(o), Ok(e)) => (o, e),
            _ => {
                let _ = std::fs::remove_dir_all(&temporary_directory);
                return Err(PlatformPortError::ProcessLaunchFailed {
                    executable: executable.clone(),
                    reason: "Could not create process output files.".to_string(),
                });
            }
        };

        let mut command = std::process::Command::new(executable);
        command.args(&request.arguments);
        if request.environment.is_empty() {
            command.envs(std::env::vars_os());
        } else {
            command.env_clear();
            command.envs(request.environment.iter());
        }
        if let Some(dir) = &request.working_directory {
            command.current_dir(dir);
        }
        command.stdout(std::process::Stdio::from(output_file));
        command.stderr(std::process::Stdio::from(error_file));
        if request.standard_input.is_some() {
            command.stdin(std::process::Stdio::piped());
        } else {
            command.stdin(std::process::Stdio::null());
        }

        let mut child = match command.spawn() {
            Ok(c) => c,
            Err(e) => {
                let _ = std::fs::remove_dir_all(&temporary_directory);
                return Err(PlatformPortError::ProcessLaunchFailed {
                    executable: executable.clone(),
                    reason: e.to_string(),
                });
            }
        };
        let stdin = child.stdin.take();
        let pid = child.id() as libc::pid_t;
        let running = Arc::new(RunningProcess {
            child: Mutex::new(child),
            pid,
        });
        self.running.lock().unwrap().insert(request.id, running.clone());

        // Write stdin on a helper thread AFTER registering `running` so
        // inputs larger than the OS pipe buffer (>64 KiB) never deadlock
        // `execute` before `terminate(request.id)` can signal the child.
        let stdin_writer = request.standard_input.clone().and_then(|input| {
            stdin.map(|mut pipe| {
                std::thread::spawn(move || {
                    let _ = pipe.write_all(&input);
                    drop(pipe);
                })
            })
        });

        let status = running.child.lock().unwrap().wait();
        self.running.lock().unwrap().remove(&request.id);
        if let Some(writer) = stdin_writer {
            let _ = writer.join();
        }

        let termination_status = match status {
            Ok(s) => s.code().unwrap_or_else(|| {
                #[cfg(unix)]
                {
                    use std::os::unix::process::ExitStatusExt;
                    s.signal().map(|sig| 128 + sig).unwrap_or(1)
                }
                #[cfg(not(unix))]
                {
                    1
                }
            }),
            Err(_) => 1,
        };
        let standard_output = std::fs::read(&output_path).unwrap_or_default();
        let standard_error = std::fs::read(&error_path).unwrap_or_default();
        let _ = std::fs::remove_dir_all(&temporary_directory);
        Ok(ProcessResult { termination_status, standard_output, standard_error })
    }

    fn terminate(&self, id: Uuid) -> Result<(), PlatformPortError> {
        let running = self.running.lock().unwrap();
        match running.get(&id) {
            Some(process) => {
                // Signal the captured pid — never `child.kill()`, which would
                // block on the mutex `execute` holds across `wait()`.
                unsafe { libc::kill(process.pid, libc::SIGTERM) };
                Ok(())
            }
            None => Err(PlatformPortError::InvalidCapability),
        }
    }
}

// ─── Workspace opener ──────────────────────────────────────────────────────

pub struct LinuxWorkspaceOpener;
impl app_ports::WorkspaceOpening for LinuxWorkspaceOpener {
    fn open_document(&self, url: &Path) -> Result<(), PlatformPortError> {
        spawn_reaped(
            std::process::Command::new("xdg-open")
                .arg(url)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null()),
        )
        .map_err(|_| PlatformPortError::AccessDenied(url.to_path_buf()))?;
        Ok(())
    }
    fn reveal_in_file_manager(&self, urls: &[PathBuf]) -> Result<(), PlatformPortError> {
        if urls.is_empty() {
            return Err(PlatformPortError::InvalidCapability);
        }
        // org.freedesktop.FileManager1.ShowItems selects the files like
        // activateFileViewerSelecting does; fall back to xdg-open on the
        // parent directory when the D-Bus service is absent.
        let uri_list: Vec<String> = urls
            .iter()
            .filter_map(|u| Url::from_file_path(u).ok().map(|u| u.to_string()))
            .collect();
        if uri_list.is_empty() {
            return Err(PlatformPortError::InvalidCapability);
        }
        // dbus-send's `array:string:` syntax splits on commas and offers no
        // escaping — a filename containing one would corrupt the array, so
        // skip the D-Bus path entirely and take the xdg-open fallback.
        let dbus_ok = uri_list.iter().all(|u| !u.contains(','))
            && std::process::Command::new("dbus-send")
                .args([
                    "--session",
                    "--print-reply",
                    "--dest=org.freedesktop.FileManager1",
                    "/org/freedesktop/FileManager1",
                    "org.freedesktop.FileManager1.ShowItems",
                    &format!("array:string:{}", uri_list.join(",")),
                    "string:",
                ])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .map(|s| s.success())
                .unwrap_or(false);
        match dbus_ok {
            true => Ok(()),
            _ => {
                let parent = urls[0].parent().unwrap_or(&urls[0]);
                spawn_reaped(
                    std::process::Command::new("xdg-open")
                        .arg(parent)
                        .stdin(std::process::Stdio::null())
                        .stdout(std::process::Stdio::null())
                        .stderr(std::process::Stdio::null()),
                )
                .map_err(|_| PlatformPortError::AccessDenied(urls[0].clone()))?;
                Ok(())
            }
        }
    }
    fn trash_items(&self, urls: &[PathBuf]) -> Result<(), PlatformPortError> {
        if urls.is_empty() {
            return Err(PlatformPortError::InvalidCapability);
        }
        for url in urls {
            if std::fs::symlink_metadata(url).is_err() {
                return Err(PlatformPortError::AccessDenied(url.clone()));
            }
        }
        let mut command = std::process::Command::new("gio");
        command
            .arg("trash")
            .arg("--")
            .args(urls)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null());
        let output = command.output().map_err(|error| {
            PlatformPortError::ProcessLaunchFailed {
                executable: PathBuf::from("gio"),
                reason: error.to_string(),
            }
        })?;
        if output.status.success() {
            Ok(())
        } else {
            let reason = String::from_utf8_lossy(&output.stderr).trim().to_string();
            Err(PlatformPortError::ProcessLaunchFailed {
                executable: PathBuf::from("gio"),
                reason: if reason.is_empty() {
                    "gio trash could not move the selected items to Trash.".to_string()
                } else {
                    reason
                },
            })
        }
    }
}

// ─── Default-editor registration ───────────────────────────────────────────

/// `DefaultEditorRegistration` — the freedesktop counterpart of
/// `LSSetDefaultRoleHandlerForContentType`: the app claims its declared
/// content types through `xdg-mime`. When no packaged desktop entry exists,
/// a session-local entry pointing at the running executable is installed so
/// the claim resolves.
pub struct LinuxDefaultEditorRegistration;
impl LinuxDefaultEditorRegistration {
    /// Desktop-file ID under which the declared types are claimed.
    fn desktop_id() -> &'static str {
        app_ports::identity::current().linux_desktop_id
    }
    /// Content types claimed by "Use for .tex Files".
    const TEX_TYPES: &'static [&'static str] = &["text/x-tex", "text/x-bibtex"];
    /// Claimed only by the Markdown tab's button — the TeX button leaves it.
    const MARKDOWN_TYPES: &'static [&'static str] = &["text/markdown"];

    /// "Use for .tex Files" — the default handler for the TeX types.
    pub fn register_as_default() -> Result<(), PlatformPortError> {
        Self::claim(Self::TEX_TYPES)
    }

    /// "Use for .md Files" — the default handler for Markdown only.
    pub fn register_markdown_as_default() -> Result<(), PlatformPortError> {
        Self::claim(Self::MARKDOWN_TYPES)
    }

    fn claim(mime_types: &[&str]) -> Result<(), PlatformPortError> {
        Self::ensure_desktop_entry().map_err(|error| {
            PlatformPortError::DefaultEditorNotSet(format!(
                "Its desktop entry could not be written: {error}."
            ))
        })?;
        Self::set_default_handler(Path::new("xdg-mime"), Self::desktop_id(), mime_types)
    }

    /// Runs `<helper> default <desktop_id> <type>` for each type and stops at
    /// the first one the helper could not start for or did not accept.
    fn set_default_handler(
        helper: &Path,
        desktop_id: &str,
        mime_types: &[&str],
    ) -> Result<(), PlatformPortError> {
        for mime in mime_types {
            let output = std::process::Command::new(helper)
                .args(["default", desktop_id, mime])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .output()
                .map_err(|error| PlatformPortError::ProcessLaunchFailed {
                    executable: helper.to_path_buf(),
                    reason: error.to_string(),
                })?;
            if !output.status.success() {
                let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
                return Err(PlatformPortError::ProcessLaunchFailed {
                    executable: helper.to_path_buf(),
                    reason: if stderr.is_empty() {
                        format!("The default application for {mime} was not changed ({}).", output.status)
                    } else {
                        stderr
                    },
                });
            }
        }
        Ok(())
    }

    /// `xdg-mime default` only sticks when the desktop ID resolves under an
    /// applications directory; install a minimal session-local entry when
    /// the app was launched unpackaged, and refresh one whose program moved.
    fn ensure_desktop_entry() -> std::io::Result<()> {
        let (head, tail) = Self::own_desktop_entry();
        let installed = Self::installed_desktop_entry();
        let exe = std::env::current_exe()?;
        if let Some(installed) = &installed {
            // Only the path may differ: any other entry is the user's or a
            // package's (R17L-16). A program replaced while it runs has no path.
            let ours = std::fs::read_to_string(installed).is_ok_and(|text| {
                text.strip_prefix(&head)
                    .and_then(|rest| rest.strip_suffix(&tail))
                    .is_some_and(|path| !path.contains('\n'))
            });
            if !ours || !exe.is_file() {
                return Ok(());
            }
        }
        let entry = format!("{head}{}{tail}", Self::escape_desktop_exec_arg(&exe.to_string_lossy())?);
        if installed.as_ref().is_some_and(|path| std::fs::read_to_string(path).is_ok_and(|text| text == entry)) {
            return Ok(());
        }
        let path = match installed {
            Some(installed) => installed,
            None => {
                let applications = dirs::data_dir()
                    .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "no data dir"))?
                    .join("applications");
                std::fs::create_dir_all(&applications)?;
                applications.join(Self::desktop_id())
            }
        };
        std::fs::write(path, entry)
    }

    /// The entry `ensure_desktop_entry` writes, before and after the
    /// program's path inside `Exec="…"`.
    fn own_desktop_entry() -> (String, String) {
        let mime: String = Self::TEX_TYPES
            .iter()
            .chain(Self::MARKDOWN_TYPES)
            .map(|t| format!("{t};"))
            .collect();
        let head = format!(
            "[Desktop Entry]\nType=Application\nName={}\nComment=LaTeX environment\nExec=\"",
            app_ports::identity::current().linux_desktop_name,
        );
        let tail = format!(
            "\" %u\nIcon={}\nTerminal=false\n\
             Categories=Development;TextEditor;\nStartupNotify=true\nMimeType={mime}\n",
            app_ports::identity::current().linux_icon_name,
        );
        (head, tail)
    }

    /// Escapes `path` for use inside a double-quoted `Exec=` argument in a
    /// freedesktop `.desktop` file: Exec quoting first (`\`, `"`, `` ` ``,
    /// `$` backslash-escaped), then Desktop Entry `string` escaping (`\` -> `\\`)
    /// so `GKeyFile` unescapes cleanly before `GDesktopAppInfo` parses the Exec
    /// command line. Refuses `\n`, `\r`, NUL, and `%` (R15L-77).
    fn escape_desktop_exec_arg(path: &str) -> std::io::Result<String> {
        if path.chars().any(|c| matches!(c, '\n' | '\r' | '\0' | '%')) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "executable path cannot contain newline, carriage return, NUL, or '%' characters",
            ));
        }
        let exec_quoted = path
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('`', "\\`")
            .replace('$', "\\$");
        Ok(exec_quoted.replace('\\', "\\\\"))
    }

    /// Resolves an existing entry across the XDG applications directories —
    /// user-local first, then the system data dirs.
    fn installed_desktop_entry() -> Option<PathBuf> {
        let mut scan: Vec<PathBuf> = Vec::new();
        if let Some(d) = dirs::data_dir() {
            scan.push(d.join("applications"));
        }
        let system = std::env::var("XDG_DATA_DIRS")
            .unwrap_or_else(|_| "/usr/local/share:/usr/share".to_string());
        for d in system.split(':').filter(|d| !d.is_empty()) {
            scan.push(PathBuf::from(d).join("applications"));
        }
        scan.into_iter()
            .map(|d| d.join(Self::desktop_id()))
            .find(|p| p.is_file())
    }
}

// ─── Logger ────────────────────────────────────────────────────────────────

/// OSLog equivalent: level-prefixed lines to stderr with sorted metadata.
pub struct LinuxApplicationLogger {
    pub subsystem: String,
    pub category: String,
}
impl app_ports::ApplicationLogging for LinuxApplicationLogger {
    fn log(&self, record: &LogRecord) -> Result<(), PlatformPortError> {
        let metadata = record
            .metadata
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join(" ");
        let rendered =
            if metadata.is_empty() { record.message.clone() } else { format!("{} {}", record.message, metadata) };
        let level = match record.level {
            LogLevel::Debug => "debug",
            LogLevel::Info => "info",
            LogLevel::Notice => "notice",
            LogLevel::Error => "error",
            LogLevel::Fault => "fault",
        };
        eprintln!("[{}:{}:{}] {}", self.subsystem, self.category, level, rendered);
        Ok(())
    }
}

// ─── PDF coordinate converter ──────────────────────────────────────────────

/// Identical math to `MacPDFCoordinateConverter` — coordinate spaces are
/// platform-neutral.
pub struct LinuxPDFCoordinateConverter;
impl app_ports::PDFCoordinateConverting for LinuxPDFCoordinateConverter {
    fn convert(
        &self,
        point: PDFPoint,
        from: PDFCoordinateSpace,
        to: PDFCoordinateSpace,
    ) -> Result<PDFPoint, PlatformPortError> {
        let source_page = match from {
            PDFCoordinateSpace::PdfBottomLeft { page, .. }
            | PDFCoordinateSpace::ViewTopLeft { page, .. } => page,
        };
        let destination_page = match to {
            PDFCoordinateSpace::PdfBottomLeft { page, .. }
            | PDFCoordinateSpace::ViewTopLeft { page, .. } => page,
        };
        if source_page != destination_page {
            return Err(PlatformPortError::InvalidCapability);
        }
        let source_rect = match from {
            PDFCoordinateSpace::PdfBottomLeft { media_box, .. }
            | PDFCoordinateSpace::ViewTopLeft { bounds: media_box, .. } => media_box,
        };
        let destination_rect = match to {
            PDFCoordinateSpace::PdfBottomLeft { media_box, .. }
            | PDFCoordinateSpace::ViewTopLeft { bounds: media_box, .. } => media_box,
        };
        if !(source_rect.width > 0.0 && source_rect.height > 0.0)
            || !(destination_rect.width > 0.0 && destination_rect.height > 0.0)
        {
            return Err(PlatformPortError::InvalidCapability);
        }
        let unit = to_unit_bottom_left(point, from);
        Ok(from_unit_bottom_left(unit, to))
    }
}
fn to_unit_bottom_left(point: PDFPoint, space: PDFCoordinateSpace) -> PDFPoint {
    match space {
        PDFCoordinateSpace::PdfBottomLeft { media_box: b, .. } => PDFPoint {
            x: (point.x - b.origin.x) / b.width,
            y: (point.y - b.origin.y) / b.height,
        },
        PDFCoordinateSpace::ViewTopLeft { bounds: b, .. } => PDFPoint {
            x: (point.x - b.origin.x) / b.width,
            y: 1.0 - ((point.y - b.origin.y) / b.height),
        },
    }
}
fn from_unit_bottom_left(point: PDFPoint, space: PDFCoordinateSpace) -> PDFPoint {
    match space {
        PDFCoordinateSpace::PdfBottomLeft { media_box: b, .. } => PDFPoint {
            x: b.origin.x + point.x * b.width,
            y: b.origin.y + point.y * b.height,
        },
        PDFCoordinateSpace::ViewTopLeft { bounds: b, .. } => PDFPoint {
            x: b.origin.x + point.x * b.width,
            y: b.origin.y + (1.0 - point.y) * b.height,
        },
    }
}

// ─── Clock / UUID ──────────────────────────────────────────────────────────

pub struct SystemWallClock;
impl app_ports::WallClock for SystemWallClock {
    fn now_milliseconds(&self) -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0)
    }
}

pub struct SystemUuidGenerator;
impl app_ports::UuidGenerating for SystemUuidGenerator {
    fn make_uuid(&self) -> Uuid {
        Uuid::new_v4()
    }
}

// ─── Environment bundle ────────────────────────────────────────────────────

/// The `AppEnvironment` equivalent: the Linux adapter bundle the shell wires
/// into feature states. Construction is infallible on Linux — the app IS the
/// Linux implementation, unlike `AppShell.make` which fails off-macOS.
pub struct LinuxEnvironment {
    pub files: LinuxFileCapabilityBroker,
    pub processes: LinuxProcessExecutor,
    pub pdf_coordinates: LinuxPDFCoordinateConverter,
    pub workspace: LinuxWorkspaceOpener,
    pub clock: SystemWallClock,
    pub uuids: SystemUuidGenerator,
    pub logger: LinuxApplicationLogger,
}
impl LinuxEnvironment {
    pub fn make(logging_subsystem: &str) -> Self {
        Self {
            files: LinuxFileCapabilityBroker::new(),
            processes: LinuxProcessExecutor::new(),
            pdf_coordinates: LinuxPDFCoordinateConverter,
            workspace: LinuxWorkspaceOpener,
            clock: SystemWallClock,
            uuids: SystemUuidGenerator,
            logger: LinuxApplicationLogger {
                subsystem: logging_subsystem.to_string(),
                category: "application".to_string(),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use app_ports::WorkspaceOpening;

    /// A stub written while another test forks can fail to exec with
    /// "Text file busy", so tests that start processes take turns.
    static SPAWNING: Mutex<()> = Mutex::new(());

    fn helper_script(dir: &Path, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let script = dir.join("xdg-mime");
        std::fs::write(&script, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        script
    }

    #[test]
    fn default_handler_reports_a_missing_or_failing_helper() {
        let _spawning = SPAWNING.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("pitex-xdg-mime-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let missing = dir.join("missing-xdg-mime");
        let types = LinuxDefaultEditorRegistration::TEX_TYPES;

        let error = LinuxDefaultEditorRegistration::set_default_handler(&missing, "p.desktop", types)
            .unwrap_err();
        assert!(matches!(&error, PlatformPortError::ProcessLaunchFailed { executable, .. } if executable == &missing));

        let failing = helper_script(&dir, "exit 4");
        let error = LinuxDefaultEditorRegistration::set_default_handler(&failing, "p.desktop", types)
            .unwrap_err();
        assert!(error.to_string().contains("text/x-tex"), "{error}");

        let quiet = helper_script(&dir, "echo 'xdg-mime: no such desktop file' >&2; exit 4");
        let error = LinuxDefaultEditorRegistration::set_default_handler(&quiet, "p.desktop", types)
            .unwrap_err();
        assert!(error.to_string().contains("no such desktop file"), "{error}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_unwritable_desktop_entry_is_reported_as_such() {
        let _spawning = SPAWNING.lock().unwrap_or_else(|e| e.into_inner());
        let base = std::env::temp_dir().join(format!("pitex-desktop-entry-{}", Uuid::new_v4()));
        std::fs::create_dir_all(base.join("system")).unwrap();
        let blocked = base.join("data-home-is-a-file");
        std::fs::write(&blocked, "").unwrap();

        let prev_data = std::env::var_os("XDG_DATA_HOME");
        let prev_dirs = std::env::var_os("XDG_DATA_DIRS");
        std::env::set_var("XDG_DATA_HOME", &blocked);
        std::env::set_var("XDG_DATA_DIRS", base.join("system"));
        let result = LinuxDefaultEditorRegistration::register_as_default();
        for (key, value) in [("XDG_DATA_HOME", prev_data), ("XDG_DATA_DIRS", prev_dirs)] {
            match value {
                Some(v) => std::env::set_var(key, v),
                None => std::env::remove_var(key),
            }
        }

        let error = result.unwrap_err();
        assert!(matches!(error, PlatformPortError::DefaultEditorNotSet(_)), "{error:?}");
        assert!(error.to_string().contains("desktop entry"), "{error}");
        let _ = std::fs::remove_dir_all(&base);
    }

    /// R17L-16: an entry this function wrote for a program that moved is
    /// refreshed; one the user or a package changed stays.
    #[test]
    fn a_moved_program_refreshes_only_its_own_desktop_entry() {
        let _spawning = SPAWNING.lock().unwrap_or_else(|e| e.into_inner());
        let base = std::env::temp_dir().join(format!("pitex-desktop-moved-{}", Uuid::new_v4()));
        let file = base.join("applications").join(LinuxDefaultEditorRegistration::desktop_id());
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        let previous = ["XDG_DATA_HOME", "XDG_DATA_DIRS"].map(|key| (key, std::env::var_os(key)));
        std::env::set_var("XDG_DATA_HOME", &base);
        std::env::set_var("XDG_DATA_DIRS", base.join("system"));
        let (head, tail) = LinuxDefaultEditorRegistration::own_desktop_entry();
        let moved = format!("{head}/old/place/pitex{tail}");
        let refresh = |text: Option<&str>| {
            let _ = std::fs::remove_file(&file);
            if let Some(text) = text {
                std::fs::write(&file, text).unwrap();
            }
            LinuxDefaultEditorRegistration::ensure_desktop_entry().unwrap();
            std::fs::read_to_string(&file).unwrap()
        };
        let new = refresh(None);
        let refreshed = refresh(Some(&moved));
        let users = [moved.replace("Terminal=false", "Terminal=true"), moved.replace("%u", "--safe %u"), format!("{moved}Actions=x;\n")];
        let kept = users.each_ref().map(|text| refresh(Some(text)));
        for (key, value) in previous {
            match value {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
        let _ = std::fs::remove_dir_all(&base);
        assert!(new.contains("Exec=\"") && !new.contains("/old/place"), "{new}");
        assert_eq!(refreshed, new);
        assert_eq!(kept, users);
    }

    #[test]
    fn default_handler_claims_each_type_of_the_chosen_button() {
        let _spawning = SPAWNING.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("pitex-xdg-mime-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let log = dir.join("calls.log");
        let helper = helper_script(&dir, &format!("echo \"$*\" >> '{}'", log.display()));
        let calls = |types: &[&str]| {
            let _ = std::fs::remove_file(&log);
            LinuxDefaultEditorRegistration::set_default_handler(&helper, "p.desktop", types).unwrap();
            std::fs::read_to_string(&log).unwrap()
        };
        assert_eq!(
            calls(LinuxDefaultEditorRegistration::TEX_TYPES),
            "default p.desktop text/x-tex\ndefault p.desktop text/x-bibtex\n"
        );
        assert_eq!(
            calls(LinuxDefaultEditorRegistration::MARKDOWN_TYPES),
            "default p.desktop text/markdown\n"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// R9L-10: `.bib` is `text/x-bibtex` in shared-mime-info; the desktop
    /// files claim exactly the types the Settings buttons register.
    #[test]
    fn desktop_files_claim_the_registered_types() {
        let mut expected: Vec<&str> = LinuxDefaultEditorRegistration::TEX_TYPES.to_vec();
        expected.extend(LinuxDefaultEditorRegistration::MARKDOWN_TYPES);
        assert!(expected.contains(&"text/x-bibtex"));
        for name in ["dev.pitex.app.desktop", "dev.pitex.app.nightly.desktop"] {
            let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packaging").join(name);
            let text = std::fs::read_to_string(&path).unwrap();
            let line = text.lines().find_map(|l| l.strip_prefix("MimeType=")).unwrap();
            let claimed: Vec<&str> = line.split(';').filter(|t| !t.is_empty()).collect();
            assert_eq!(claimed, expected, "{name}");
        }
    }

    #[test]
    fn trash_items_rejects_empty_and_missing_paths() {
        let opener = LinuxWorkspaceOpener;
        assert_eq!(opener.trash_items(&[]), Err(PlatformPortError::InvalidCapability));
        let missing = std::env::temp_dir().join(format!("pitex-missing-trash-{}", Uuid::new_v4()));
        assert_eq!(
            opener.trash_items(std::slice::from_ref(&missing)),
            Err(PlatformPortError::AccessDenied(missing))
        );
    }

    #[test]
    fn trash_items_moves_file_and_folder_to_xdg_trash_not_permanent_delete() {
        let _spawning = SPAWNING.lock().unwrap_or_else(|e| e.into_inner());
        let base = std::env::temp_dir().join(format!("pitex-trash-test-{}", Uuid::new_v4()));
        let data_home = base.join("data");
        let work = base.join("work");
        std::fs::create_dir_all(&data_home).unwrap();
        std::fs::create_dir_all(work.join("folder")).unwrap();
        let file = work.join("note.tex");
        let folder = work.join("folder");
        std::fs::write(&file, "hello").unwrap();
        std::fs::write(folder.join("sub.tex"), "world").unwrap();

        let prev_data = std::env::var_os("XDG_DATA_HOME");
        let prev_home = std::env::var_os("HOME");
        // GLib only routes files to $XDG_DATA_HOME/Trash when they share a
        // mount with $HOME; set both under `base` for container CI mounts.
        std::env::set_var("HOME", &base);
        std::env::set_var("XDG_DATA_HOME", &data_home);
        let result = LinuxWorkspaceOpener.trash_items(&[file.clone(), folder.clone()]);
        match prev_home {
            Some(v) => std::env::set_var("HOME", v),
            None => std::env::remove_var("HOME"),
        }
        match prev_data {
            Some(v) => std::env::set_var("XDG_DATA_HOME", v),
            None => std::env::remove_var("XDG_DATA_HOME"),
        }

        result.expect("gio trash should move local items to XDG Trash");
        assert!(!file.exists());
        assert!(!folder.exists());
        let trashed_files = data_home.join("Trash/files");
        let trashed_info = data_home.join("Trash/info");
        let entries: Vec<String> = std::fs::read_dir(&trashed_files)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert!(entries.iter().any(|n| n.starts_with("note.tex")), "missing trashed file: {entries:?}");
        assert!(entries.iter().any(|n| n.starts_with("folder")), "missing trashed folder: {entries:?}");
        assert!(std::fs::read_dir(&trashed_info).unwrap().count() >= 2);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(unix)]
    #[test]
    fn process_runner_handles_non_utf8_environment_variables() {
        use app_ports::ProcessExecuting;
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;

        let _spawning = SPAWNING.lock().unwrap_or_else(|e| e.into_inner());
        let var_name = "PITEX_TEST_NONUTF8_ENV";
        let prev = std::env::var_os(var_name);
        std::env::set_var(var_name, OsStr::from_bytes(b"/tmp/caf\xe9"));
        let executor = LinuxProcessExecutor::new();
        let request = ProcessRequest {
            id: Uuid::new_v4(),
            executable: PathBuf::from("/bin/true"),
            arguments: Vec::new(),
            working_directory: None,
            environment: std::collections::BTreeMap::new(),
            standard_input: None,
        };
        let result = executor.execute(&request);
        match prev {
            Some(v) => std::env::set_var(var_name, v),
            None => std::env::remove_var(var_name),
        }
        let outcome = result.expect("non-UTF-8 env var must not panic or fail process launch");
        assert_eq!(outcome.termination_status, 0);
    }

    /// R14L-65: Desktop Entry `Exec=` values undergo `GKeyFile` string
    /// unescaping first (which rejects `\"`, `` \` ``, `\$`) and then Exec
    /// argument unquoting.
    #[test]
    fn desktop_exec_escaping_round_trips_special_characters_through_keyfile_and_exec() {
        fn unescape_keyfile_string(raw: &str) -> Result<String, String> {
            let mut out = String::new();
            let mut chars = raw.chars();
            while let Some(ch) = chars.next() {
                if ch == '\\' {
                    match chars.next() {
                        Some('s') => out.push(' '),
                        Some('n') => out.push('\n'),
                        Some('t') => out.push('\t'),
                        Some('r') => out.push('\r'),
                        Some('\\') => out.push('\\'),
                        other => return Err(format!("invalid GKeyFile escape: \\{other:?}")),
                    }
                } else {
                    out.push(ch);
                }
            }
            Ok(out)
        }

        fn unescape_double_quoted_exec(val: &str) -> Result<String, String> {
            let inner = val
                .strip_prefix('"')
                .and_then(|s| s.strip_suffix("\" %u"))
                .ok_or_else(|| format!("malformed Exec value: {val:?}"))?;
            let mut out = String::new();
            let mut chars = inner.chars();
            while let Some(ch) = chars.next() {
                match ch {
                    '\\' => match chars.next() {
                        Some(esc @ ('"' | '`' | '$' | '\\')) => out.push(esc),
                        other => return Err(format!("invalid Exec escape: \\{other:?}")),
                    },
                    '%' => match chars.next() {
                        Some('%') => out.push('%'),
                        other => return Err(format!("unescaped field code: %{other:?}")),
                    },
                    '"' => return Err("unescaped quote inside Exec arg".to_string()),
                    other => out.push(other),
                }
            }
            Ok(out)
        }

        for path in [
            "/opt/pitex/pitex",
            "/tmp/my dir/pitex",
            "/tmp/my$dir/pitex",
            "/tmp/my\"dir/pitex",
            "/tmp/my`dir/pitex",
            "/tmp/my\\dir/pitex",
            "/tmp/a\\nb/pitex",
            "/tmp/a\\\\b/pitex",
        ] {
            let escaped = LinuxDefaultEditorRegistration::escape_desktop_exec_arg(path)
                .unwrap_or_else(|e| panic!("unexpected error for {path:?}: {e}"));
            let exec_line_value = format!("\"{escaped}\" %u");
            let after_keyfile = unescape_keyfile_string(&exec_line_value)
                .unwrap_or_else(|e| panic!("keyfile parse failed for {path:?}: {e}"));
            let argv0 = unescape_double_quoted_exec(&after_keyfile)
                .unwrap_or_else(|e| panic!("exec parse failed for {path:?}: {e}"));
            assert_eq!(argv0, path, "round-trip mismatch for {path:?}");
        }

        // R15L-77: control characters (\n, \r, \0) and '%' are refused.
        for bad in [
            "/tmp/100%dir/pitex",
            "/tmp/a\nb/pitex",
            "/tmp/a\rb/pitex",
            "/tmp/a\0b/pitex",
            "/tmp/foo\nExec=/bin/sh -c id\n#bar",
        ] {
            let err = LinuxDefaultEditorRegistration::escape_desktop_exec_arg(bad)
                .expect_err(&format!("expected refusal for {bad:?}"));
            assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
        }
    }

    /// R14L-66: temp dir and stdio files are private (`0700`/`0600`), and
    /// >64 KiB stdin writes happen on a helper thread after registering `pid`
    /// so `terminate` can cancel a child that ignores stdin.
    #[cfg(unix)]
    #[test]
    fn process_executor_uses_private_temp_files_and_terminates_during_large_stdin() {
        use app_ports::ProcessExecuting;
        use std::os::unix::fs::PermissionsExt;
        use std::time::{Duration, Instant};

        let _spawning = SPAWNING.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("pitex-proc-r14l66-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let pid_file = dir.join("child.pid");
        let script = dir.join("ignore_stdin.sh");
        std::fs::write(
            &script,
            format!("#!/bin/sh\necho $$ > '{}'\nsleep 15\n", pid_file.display()),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

        let executor = Arc::new(LinuxProcessExecutor::new());
        let req_id = Uuid::new_v4();
        let expected_proc_dir = std::env::temp_dir()
            .join(format!("texapp-process-{}", req_id.as_simple()));

        let exec_bg = executor.clone();
        let script_bg = script.clone();
        let handle = std::thread::spawn(move || {
            exec_bg.execute(&ProcessRequest {
                id: req_id,
                executable: script_bg,
                arguments: vec![],
                environment: BTreeMap::new(),
                working_directory: None,
                standard_input: Some(vec![b'A'; 128 * 1024]),
            })
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        while !pid_file.exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(pid_file.exists(), "child did not start");

        let dir_mode = std::fs::metadata(&expected_proc_dir).unwrap().permissions().mode() & 0o777;
        let out_mode = std::fs::metadata(expected_proc_dir.join("stdout"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        let err_mode = std::fs::metadata(expected_proc_dir.join("stderr"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(dir_mode, 0o700);
        assert_eq!(out_mode, 0o600);
        assert_eq!(err_mode, 0o600);

        // `terminate` must succeed even while >64 KiB stdin is still blocked.
        let mut terminated = false;
        let term_deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < term_deadline {
            if executor.terminate(req_id).is_ok() {
                terminated = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(terminated, "terminate() failed while >64 KiB stdin was pending");

        let outcome = handle.join().unwrap().unwrap();
        assert_ne!(outcome.termination_status, 0);
        assert!(!expected_proc_dir.exists());

        // Also verify large (>64 KiB) stdin is delivered completely to a reader.
        let payload = vec![b'B'; 128 * 1024];
        let cat_out = executor
            .execute(&ProcessRequest {
                id: Uuid::new_v4(),
                executable: PathBuf::from("/bin/cat"),
                arguments: vec![],
                environment: BTreeMap::new(),
                working_directory: None,
                standard_input: Some(payload.clone()),
            })
            .unwrap();
        assert_eq!(cat_out.termination_status, 0);
        assert_eq!(cat_out.standard_output, payload);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
