//! Routes a file open to the Pitex window whose project contains it. Each
//! window is its own process (`STATE` holds one window), and only the
//! first instance receives OS opens, so every process advertises itself to
//! the others and a window asked to open a file outside its own project
//! offers it around with `OPEN <path>`. A window whose project holds the
//! file answers `MINE` and shows it only once the asker confirms with
//! `SHOW`; anyone else answers `NO`. The asker offers to every window at
//! once off the GTK thread, confirms the first `MINE` inside one deadline
//! and never confirms after it, so a late owner cannot take a file the
//! asker has already opened itself. (`OK` is an older window that showed
//! the file straight away.)
//!
//! The transport differs per platform. Unix gives every process a socket
//! at `$XDG_RUNTIME_DIR/pitex/<pid>.sock` (the runtime dir is per-user, so
//! the file itself is the credential). Windows listens on `127.0.0.1:0`
//! and publishes `{port, token}` as `<pid>.json` under
//! `%LOCALAPPDATA%\pitex\windows\`; loopback is reachable by other local
//! users, so each request there is `OPEN <token> <path>` and the listener
//! only honors its own 128-bit token.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[cfg(windows)]
use std::net::{Ipv4Addr, SocketAddr, TcpListener as Listener, TcpStream as Stream};
#[cfg(unix)]
use std::os::unix::net::{UnixListener as Listener, UnixStream as Stream};

/// Bounds one whole lookup across every window, and each listener's wait
/// for a request or a confirmation.
const TIMEOUT: Duration = Duration::from_secs(2);

/// Canonicalizes `path` for project-ownership comparisons (`window_ipc::owns`
/// and `app_ui::show_if_owned`). A file not on disk yet is placed by its
/// existing ancestor so both sides carry the same canonical spelling (symlinks
/// resolved on Unix, `\\?\` prefix on Windows).
pub(crate) fn canonical_for_ownership(path: &Path) -> PathBuf {
    if let Ok(canonical) = std::fs::canonicalize(path) {
        return canonical;
    }
    if let (Some(parent), Some(name)) = (path.parent(), path.file_name()) {
        if let Ok(canonical) = std::fs::canonicalize(parent) {
            return canonical.join(name);
        }
    }
    // Walk left-to-right, canonicalizing each existing prefix before applying
    // `..` so symlinks are resolved in OS order instead of lexically collapsed
    // (R15L-83), while still collapsing `..` across non-existent components.
    let mut resolved = PathBuf::new();
    let mut exists = true;
    for component in path.components() {
        match component {
            std::path::Component::Prefix(_) => {
                resolved.push(component.as_os_str());
            }
            std::path::Component::RootDir => {
                resolved.push(component.as_os_str());
                if exists {
                    if let Ok(canonical) = std::fs::canonicalize(&resolved) {
                        resolved = canonical;
                    }
                }
            }
            std::path::Component::CurDir => {}
            std::path::Component::Normal(part) => {
                resolved.push(part);
                if exists {
                    match std::fs::canonicalize(&resolved) {
                        Ok(canonical) => resolved = canonical,
                        Err(_) => exists = false,
                    }
                }
            }
            std::path::Component::ParentDir => {
                if exists {
                    let candidate = resolved.join(component.as_os_str());
                    match std::fs::canonicalize(&candidate) {
                        Ok(canonical) => resolved = canonical,
                        Err(_) => {
                            exists = false;
                            if matches!(
                                resolved.components().next_back(),
                                Some(std::path::Component::Normal(_))
                            ) {
                                resolved.pop();
                            } else {
                                resolved.push(component.as_os_str());
                            }
                        }
                    }
                } else if matches!(
                    resolved.components().next_back(),
                    Some(std::path::Component::Normal(_))
                ) {
                    resolved.pop();
                    if let Ok(canonical) = std::fs::canonicalize(&resolved) {
                        resolved = canonical;
                        exists = true;
                    }
                } else {
                    resolved.push(component.as_os_str());
                }
            }
        }
    }
    resolved
}

/// True when `file` lies inside `project` — the same test `show_if_owned`
/// applies before it shows a file.
fn owns(project: Option<&Path>, file: &Path) -> bool {
    project.is_some_and(|root| {
        canonical_for_ownership(file).starts_with(canonical_for_ownership(root))
    })
}

/// The ownership check runs on the GTK thread, where `STATE` lives; the
/// reply hop is bounded by TIMEOUT like the socket read.
fn owned_by_window(file: &Path) -> bool {
    let (reply, owned) = std::sync::mpsc::channel();
    let file = file.to_path_buf();
    gtk4::glib::MainContext::default().invoke(move || {
        // A busy state queues the check; no window drops the sender, a "no".
        crate::app_ui::with_app_state_mut(move |state| {
            let _ = reply.send(owns(state.model.project_url.as_deref(), &file));
        });
    });
    owned.recv_timeout(TIMEOUT).unwrap_or(false)
}

/// The asker confirmed: show the file, rechecking ownership on the GTK
/// thread in case the project changed meanwhile.
fn show_in_window(file: PathBuf) {
    gtk4::glib::MainContext::default().invoke(move || {
        crate::app_ui::with_app_state_mut(move |state| {
            state.show_if_owned(&file);
        });
    });
}

/// `<pid>.<extension>` — the only names this module creates. Anything
/// else in the directory belongs to someone else and is never touched.
fn is_pid_entry(path: &Path, extension: &str) -> bool {
    path.extension().and_then(|e| e.to_str()) == Some(extension)
        && path
            .file_stem()
            .and_then(|s| s.to_str())
            .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
}

/// `file` as the text of an `OPEN` line, or `None` when the line could not
/// carry it unchanged: a lossy name (byte FF) or a line break would make
/// the peer show another file. Such a file is not offered; this window
/// opens it itself.
fn request_path(file: &Path) -> Option<&str> {
    file.to_str().filter(|path| !path.contains(['\n', '\r']))
}

/// Time left before `deadline`, or `TimedOut` once it has passed (a zero
/// socket timeout would mean "wait forever" or be rejected).
fn remaining(deadline: Instant) -> std::io::Result<Duration> {
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() {
        return Err(std::io::ErrorKind::TimedOut.into());
    }
    Ok(left)
}

/// Listener side of one connection: `accepts` turns the request line into
/// a path (None = malformed or unauthorized, left unanswered).
fn answer_with(
    stream: Stream,
    accepts: impl FnOnce(&str) -> Option<PathBuf>,
    owns: impl FnOnce(&Path) -> bool,
    show: impl FnOnce(PathBuf),
) -> std::io::Result<()> {
    stream.set_read_timeout(Some(TIMEOUT))?;
    let mut reader = BufReader::new(&stream);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let Some(file) = accepts(&line) else {
        return Ok(());
    };
    if !owns(&file) {
        return (&stream).write_all(b"NO\n");
    }
    (&stream).write_all(b"MINE\n")?;
    // No `SHOW` within TIMEOUT: the asker took another window or opened
    // the file itself.
    line.clear();
    reader.read_line(&mut line)?;
    if line.trim_end() == "SHOW" {
        show(file);
    }
    Ok(())
}

/// Accept loop: every connection gets its own thread, so a peer that
/// connects and stays silent only burns its own TIMEOUT — real `OPEN`s
/// keep being answered.
fn serve(
    listener: Listener,
    accepts: impl Fn(&str) -> Option<PathBuf> + Clone + Send + 'static,
    owns: fn(&Path) -> bool,
    show: fn(PathBuf),
) {
    for stream in listener.incoming().flatten() {
        let accepts = accepts.clone();
        std::thread::spawn(move || {
            let _ = answer_with(stream, accepts, owns, show);
        });
    }
}

enum Reply {
    No,
    /// An older window that already showed the file.
    Shown,
    /// The owner, waiting for `SHOW`.
    Mine(Stream),
}

fn ask(stream: Stream, request: &str, deadline: Instant) -> std::io::Result<Reply> {
    stream.set_write_timeout(Some(remaining(deadline)?))?;
    (&stream).write_all(request.as_bytes())?;
    stream.set_read_timeout(Some(remaining(deadline)?))?;
    let mut reply = String::new();
    BufReader::new(&stream).read_line(&mut reply)?;
    Ok(match reply.trim_end() {
        "MINE" => Reply::Mine(stream),
        "OK" => Reply::Shown,
        _ => Reply::No,
    })
}

/// Offers `file` to every other window in `dir` at once; true when one of
/// them owns its project and was told to show it. Only the first owner to
/// answer before `deadline` is confirmed — the others, and any answer
/// after it, see their connection close without `SHOW`.
fn offer_in_dir(dir: &Path, file: &Path, deadline: Instant) -> bool {
    let (tx, rx) = std::sync::mpsc::channel();
    for (peer, request) in peers(dir, file) {
        let tx = tx.clone();
        std::thread::spawn(move || {
            let reply = connect(&peer, deadline)
                .and_then(|stream| ask(stream, &request, deadline))
                .unwrap_or(Reply::No);
            let _ = tx.send(reply);
        });
    }
    drop(tx);
    loop {
        let Ok(left) = remaining(deadline) else {
            return false;
        };
        match rx.recv_timeout(left) {
            Ok(Reply::Shown) => return true,
            Ok(Reply::Mine(stream)) => {
                if Instant::now() < deadline && (&stream).write_all(b"SHOW\n").is_ok() {
                    return true;
                }
            }
            Ok(Reply::No) => {}
            // Every window answered, or the deadline passed.
            Err(_) => return false,
        }
    }
}

/// Offers `file` to the other Pitex windows on a worker thread and notifies
/// `done(file, claimed)` on the GTK thread. The whole lookup is bounded by
/// one TIMEOUT, so the GTK thread never waits on a busy peer.
pub fn offer_to_other_windows_result(
    file: PathBuf,
    done: impl FnOnce(PathBuf, bool) + Send + 'static,
) {
    #[cfg(unix)]
    let dir = socket_dir();
    #[cfg(windows)]
    let dir = window_dir();
    offer_in_background_result(dir, file, done);
}

#[cfg(test)]
fn offer_in_background(
    dir: PathBuf,
    file: PathBuf,
    unclaimed: impl FnOnce(PathBuf) + Send + 'static,
) {
    offer_in_background_result(dir, file, move |file, claimed| {
        if !claimed {
            unclaimed(file);
        }
    });
}

fn offer_in_background_result(
    dir: PathBuf,
    file: PathBuf,
    done: impl FnOnce(PathBuf, bool) + Send + 'static,
) {
    offer_in_background_on(gtk4::glib::MainContext::default(), dir, file, done);
}

fn offer_in_background_on(
    ctx: gtk4::glib::MainContext,
    dir: PathBuf,
    file: PathBuf,
    done: impl FnOnce(PathBuf, bool) + Send + 'static,
) {
    std::thread::spawn(move || {
        let claimed = offer_in_dir(&dir, &file, Instant::now() + TIMEOUT);
        ctx.invoke(move || done(file, claimed));
    });
}

// ─── Unix ────────────────────────────────────────────────────────────────

#[cfg(unix)]
fn socket_dir() -> PathBuf {
    gtk4::glib::user_runtime_dir().join(crate::identity::current().xdg_dir_name)
}

#[cfg(unix)]
fn own_socket() -> PathBuf {
    socket_dir().join(format!("{}.sock", std::process::id()))
}

/// A `<pid>.sock` that really is a socket — the only kind of file this
/// module ever removes.
#[cfg(unix)]
fn is_app_socket(path: &Path) -> bool {
    use std::os::unix::fs::FileTypeExt;
    is_pid_entry(path, "sock")
        && std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_socket())
}

#[cfg(unix)]
fn remove_app_socket(path: &Path) {
    if is_app_socket(path) {
        let _ = std::fs::remove_file(path);
    }
}

#[cfg(unix)]
fn parse_request(line: &str) -> Option<PathBuf> {
    line.trim_end_matches('\n')
        .strip_prefix("OPEN ")
        .map(PathBuf::from)
}

/// Starts this process's listener (once). Requests are answered on the GTK
/// thread, where the window state lives.
#[cfg(unix)]
pub fn listen() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let _ = std::fs::create_dir_all(socket_dir());
        let path = own_socket();
        // A dead process with this pid may have left its socket behind.
        remove_app_socket(&path);
        let Ok(listener) = Listener::bind(&path) else {
            return;
        };
        std::thread::spawn(move || serve(listener, parse_request, owned_by_window, show_in_window));
    });
}

/// Removes this process's socket; called at shutdown.
#[cfg(unix)]
pub fn stop() {
    remove_app_socket(&own_socket());
}

#[cfg(unix)]
fn peers(dir: &Path, file: &Path) -> Vec<(PathBuf, String)> {
    let Some(path) = request_path(file) else {
        return Vec::new();
    };
    let own = own_socket();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| *p != own && is_app_socket(p))
        .map(|p| (p, format!("OPEN {path}\n")))
        .collect()
}

#[cfg(unix)]
fn connect(socket: &Path, _deadline: Instant) -> std::io::Result<Stream> {
    Stream::connect(socket).map_err(|e| {
        // Refused is the one conclusive sign that nobody listens: a crashed
        // window left its socket behind. Anything else may be a live peer.
        if e.kind() == std::io::ErrorKind::ConnectionRefused {
            remove_app_socket(socket);
        }
        e
    })
}

// ─── Windows ─────────────────────────────────────────────────────────────

/// One entry file per window process, under `%LOCALAPPDATA%` — private to
/// the user, so peers can read the port+token but other accounts cannot.
#[cfg(windows)]
fn window_dir() -> PathBuf {
    dirs::data_local_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join(crate::identity::current().xdg_dir_name)
        .join("windows")
}

#[cfg(windows)]
fn own_entry() -> PathBuf {
    window_dir().join(format!("{}.json", std::process::id()))
}

/// Whether the process named by a `<pid>.json` entry still runs. Unknown
/// answers count as alive, so a live peer's entry is never removed.
#[cfg(windows)]
fn entry_process_alive(entry: &Path) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_INVALID_PARAMETER};
    use windows_sys::Win32::System::Threading::{GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
    const STILL_ACTIVE: u32 = 259;
    let Some(pid) = entry.file_stem().and_then(|s| s.to_str()).and_then(|s| s.parse::<u32>().ok()) else {
        return true;
    };
    // SAFETY: plain Win32 calls on a handle this function opens and closes.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return GetLastError() != ERROR_INVALID_PARAMETER;
        }
        let mut code = 0u32;
        let alive = GetExitCodeProcess(process, &mut code) == 0 || code == STILL_ACTIVE;
        CloseHandle(process);
        alive
    }
}

/// A `<pid>.json` regular file — the only kind of file this module ever
/// removes.
#[cfg(windows)]
fn is_app_entry(path: &Path) -> bool {
    is_pid_entry(path, "json") && std::fs::symlink_metadata(path).is_ok_and(|m| m.is_file())
}

/// Starts this process's listener (once): an ephemeral loopback port whose
/// `{port, token}` entry lets peers reach it. Requests are answered on the
/// GTK thread, where the window state lives.
#[cfg(windows)]
pub fn listen() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let _ = std::fs::create_dir_all(window_dir());
        let Ok(listener) = Listener::bind((Ipv4Addr::LOCALHOST, 0)) else {
            return;
        };
        let Ok(port) = listener.local_addr().map(|a| a.port()) else {
            return;
        };
        let token = new_token();
        write_entry(&own_entry(), port, &token);
        std::thread::spawn(move || {
            serve(
                listener,
                accepts_token(token),
                owned_by_window,
                show_in_window,
            )
        });
    });
}

/// Removes this process's entry file; called at shutdown.
#[cfg(windows)]
pub fn stop() {
    let _ = std::fs::remove_file(own_entry());
}

/// GLib's UUID helper draws straight from the OS RNG (CryptGenRandom on
/// Windows) — 122 bits, unguessable to a local process that can reach the
/// loopback port but not the per-user entry directory.
#[cfg(windows)]
fn new_token() -> String {
    gtk4::glib::uuid_string_random().to_string()
}

/// `<pid>.json` = `{"port": N, "token": "…"}`, written via a sibling temp
/// file so a peer never parses a half-written entry.
#[cfg(windows)]
fn write_entry(path: &Path, port: u16, token: &str) {
    let tmp = path.with_extension("tmp");
    let body = serde_json::json!({ "port": port, "token": token }).to_string();
    if std::fs::write(&tmp, body).is_ok() {
        let _ = std::fs::rename(&tmp, path);
    }
}

#[cfg(windows)]
fn read_entry(path: &Path) -> Option<(u16, String)> {
    let text = std::fs::read_to_string(path).ok()?;
    let entry: serde_json::Value = serde_json::from_str(&text).ok()?;
    let port = u16::try_from(entry.get("port")?.as_u64()?).ok()?;
    let token = entry.get("token")?.as_str()?;
    Some((port, token.to_string()))
}

/// `OPEN <token> <path>` — the token leads so spaces in paths survive the
/// split. A wrong or missing token gets no answer: a same-box process
/// that guessed the port never gets to drive the window.
#[cfg(windows)]
fn accepts_token(token: String) -> impl Fn(&str) -> Option<PathBuf> + Clone + Send + 'static {
    move |line: &str| {
        parse_request(line)
            .filter(|(presented, _)| *presented == token)
            .map(|(_, file)| file)
    }
}

#[cfg(windows)]
fn parse_request(line: &str) -> Option<(&str, PathBuf)> {
    let rest = line
        .trim_end_matches(&['\r', '\n'][..])
        .strip_prefix("OPEN ")?;
    let (token, path) = rest.split_once(' ')?;
    Some((token, PathBuf::from(path)))
}

#[cfg(windows)]
fn peers(dir: &Path, file: &Path) -> Vec<((PathBuf, u16), String)> {
    let Some(path) = request_path(file) else {
        return Vec::new();
    };
    let own = own_entry();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| *p != own && is_app_entry(p))
        .filter_map(|entry| {
            let (port, token) = read_entry(&entry)?;
            Some(((entry, port), format!("OPEN {token} {path}\n")))
        })
        .collect()
}

#[cfg(windows)]
fn connect((entry, port): &(PathBuf, u16), deadline: Instant) -> std::io::Result<Stream> {
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, *port));
    Stream::connect_timeout(&addr, remaining(deadline)?).map_err(|e| {
        // A crashed window left its entry behind when the connection is
        // refused or the entry's process is gone. Windows retries a refused
        // loopback connect for about two seconds, so a timeout alone may be
        // that, or a busy live peer: the process decides.
        if is_app_entry(entry)
            && (e.kind() == std::io::ErrorKind::ConnectionRefused || !entry_process_alive(entry))
        {
            let _ = std::fs::remove_file(entry);
        }
        e
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };

    fn test_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("pitex-ipc-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn soon() -> Instant {
        Instant::now() + TIMEOUT
    }

    #[test]
    fn only_pid_names_are_app_entries() {
        assert!(is_pid_entry(Path::new("/x/1234.sock"), "sock"));
        assert!(!is_pid_entry(Path::new("/x/anything.txt"), "sock"));
        assert!(!is_pid_entry(Path::new("/x/peer.sock"), "sock"));
        assert!(!is_pid_entry(Path::new("/x/.sock"), "sock"));
        assert!(!is_pid_entry(Path::new("/x/12a.sock"), "sock"));
        assert!(!is_pid_entry(Path::new("/x/1234.json"), "sock"));
    }

    #[test]
    fn ownership_is_containment_in_the_project() {
        let dir = test_dir("owns");
        let project = dir.join("project");
        std::fs::create_dir_all(&project).unwrap();
        assert!(owns(Some(&project), &project.join("a.tex")));
        assert!(owns(Some(&project), &project.join("nested/new.tex")));
        assert!(!owns(
            Some(&project),
            &dir.join("projectile/a.tex")
        ));
        assert!(!owns(
            Some(&project),
            &project.join("missing/../../escape.tex")
        ));
        assert!(!owns(None, &project.join("a.tex")));
        assert_eq!(
            canonical_for_ownership(&project.join("new.tex")),
            std::fs::canonicalize(&project).unwrap().join("new.tex")
        );
        #[cfg(unix)]
        {
            let link = dir.join("project-link");
            std::os::unix::fs::symlink(&project, &link).unwrap();
            assert_eq!(
                canonical_for_ownership(&link.join("new.tex")),
                canonical_for_ownership(&project).join("new.tex")
            );
            assert!(owns(Some(&project), &link.join("new.tex")));
            assert!(owns(Some(&project), &link.join("sub/new.tex")));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// One listener thread that answers with `owns` and counts `show`s.
    #[cfg(unix)]
    fn peer(
        dir: &Path,
        name: &str,
        owns: impl Fn(&Path) -> bool + Send + 'static,
    ) -> (Arc<AtomicUsize>, std::thread::JoinHandle<()>) {
        let listener = Listener::bind(dir.join(name)).unwrap();
        let shown = Arc::new(AtomicUsize::new(0));
        let counter = shown.clone();
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let _ = answer_with(stream, parse_request, owns, |_| {
                counter.fetch_add(1, Ordering::SeqCst);
            });
        });
        (shown, server)
    }

    /// LX-19: a name the text line cannot carry unchanged is never offered,
    /// so no peer can show a sibling whose name differs by byte FF versus
    /// U+FFFD, or is cut at a line break; this window opens it instead.
    #[cfg(unix)]
    #[test]
    fn unrepresentable_names_are_not_offered() {
        use std::os::unix::ffi::OsStrExt;
        let dir = test_dir("unrepresentable");
        let raw = dir.join(std::ffi::OsStr::from_bytes(b"a\xFF.tex"));
        let broken = dir.join("a.tex\nb.tex");
        assert_eq!(request_path(&raw), None);
        assert_eq!(request_path(&broken), None);
        assert_eq!(request_path(&dir.join("a\r.tex")), None);
        let sibling = dir.join("a\u{FFFD}.tex");
        assert_eq!(request_path(&sibling), sibling.to_str());
        let shown = Arc::new(std::sync::Mutex::new(Vec::new()));
        let listener = Listener::bind(dir.join("1234.sock")).unwrap();
        let record = shown.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let record = record.clone();
                let _ = answer_with(stream, parse_request, |_| true, move |file| record.lock().unwrap().push(file));
            }
        });
        assert!(peers(&dir, &raw).is_empty() && peers(&dir, &broken).is_empty());
        assert!(!offer_in_dir(&dir, &raw, soon()));
        assert!(!offer_in_dir(&dir, &broken, soon()));
        // The UTF-8 sibling itself still routes, exactly.
        assert!(offer_in_dir(&dir, &sibling, soon()));
        let deadline = Instant::now() + TIMEOUT;
        while shown.lock().unwrap().is_empty() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(*shown.lock().unwrap(), [sibling]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A live peer that owns the file answers MINE, gets SHOW and shows it.
    #[cfg(unix)]
    #[test]
    fn offer_to_live_peer_is_confirmed() {
        let dir = test_dir("ok");
        let (shown, server) = peer(&dir, "1.sock", |_| true);
        assert!(offer_in_dir(&dir, Path::new("/tmp/doc.tex"), soon()));
        server.join().unwrap();
        assert_eq!(shown.load(Ordering::SeqCst), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A peer that doesn't own the file answers NO.
    #[cfg(unix)]
    #[test]
    fn peer_without_the_file_says_no() {
        let dir = test_dir("no");
        let (shown, server) = peer(&dir, "1.sock", |_| false);
        assert!(!offer_in_dir(&dir, Path::new("/tmp/doc.tex"), soon()));
        server.join().unwrap();
        assert_eq!(shown.load(Ordering::SeqCst), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An older window answers OK after showing the file itself.
    #[cfg(unix)]
    #[test]
    fn older_peer_ok_counts_as_taken() {
        let dir = test_dir("old");
        let listener = Listener::bind(dir.join("1.sock")).unwrap();
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut line = String::new();
            BufReader::new(&stream).read_line(&mut line).unwrap();
            (&stream).write_all(b"OK\n").unwrap();
        });
        assert!(offer_in_dir(&dir, Path::new("/tmp/doc.tex"), soon()));
        server.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Two owners answer: exactly one of them is told to show the file.
    #[cfg(unix)]
    #[test]
    fn only_one_owner_is_confirmed() {
        let dir = test_dir("two-owners");
        let (first, a) = peer(&dir, "1.sock", |_| true);
        let (second, b) = peer(&dir, "2.sock", |_| true);
        assert!(offer_in_dir(&dir, Path::new("/tmp/doc.tex"), soon()));
        a.join().unwrap();
        b.join().unwrap();
        assert_eq!(
            first.load(Ordering::SeqCst) + second.load(Ordering::SeqCst),
            1
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// LW-34: two busy windows cost one deadline in total, not one each,
    /// and an owner that answers after the deadline never shows the file
    /// the asker has meanwhile opened itself.
    #[cfg(unix)]
    #[test]
    fn busy_peers_share_one_deadline_and_late_owner_is_not_confirmed() {
        let dir = test_dir("busy");
        let budget = Duration::from_millis(300);
        let slow = move |_: &Path| {
            std::thread::sleep(budget * 2);
            true
        };
        let (first, a) = peer(&dir, "1.sock", slow);
        let (second, b) = peer(&dir, "2.sock", slow);
        let start = Instant::now();
        assert!(!offer_in_dir(
            &dir,
            Path::new("/tmp/doc.tex"),
            start + budget
        ));
        let took = start.elapsed();
        assert!(
            took < budget + Duration::from_millis(200),
            "lookup took {took:?}"
        );
        a.join().unwrap();
        b.join().unwrap();
        assert_eq!(
            first.load(Ordering::SeqCst) + second.load(Ordering::SeqCst),
            0
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// LW-34: the GTK-side entry point returns at once; the lookup runs on
    /// a worker thread even when every peer is silent.
    #[cfg(unix)]
    #[test]
    fn background_offer_returns_immediately() {
        let dir = test_dir("background");
        let _silent_a = Listener::bind(dir.join("1.sock")).unwrap();
        let _silent_b = Listener::bind(dir.join("2.sock")).unwrap();
        let start = Instant::now();
        offer_in_background(dir.clone(), PathBuf::from("/tmp/doc.tex"), |_| {});
        assert!(start.elapsed() < Duration::from_millis(100));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// R6-39: `offer_in_background_result` reports both claimed and unclaimed
    /// outcomes so a spawned window can exit when another peer claimed its file.
    #[cfg(unix)]
    #[test]
    fn background_offer_reports_claimed_and_unclaimed() {
        let dir = test_dir("result-claimed");
        let (shown, server) = peer(&dir, "1.sock", |_| true);
        let (tx, rx) = std::sync::mpsc::channel();
        let ctx = gtk4::glib::MainContext::new();
        offer_in_background_on(ctx.clone(), dir.clone(), PathBuf::from("/tmp/doc.tex"), move |file, claimed| {
            let _ = tx.send((file, claimed));
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        let outcome = loop {
            while ctx.pending() {
                ctx.iteration(false);
            }
            if let Ok(res) = rx.try_recv() {
                break res;
            }
            assert!(Instant::now() < deadline, "timed out waiting for claimed callback");
            std::thread::sleep(Duration::from_millis(10));
        };
        assert_eq!(outcome, (PathBuf::from("/tmp/doc.tex"), true));
        server.join().unwrap();
        assert_eq!(shown.load(Ordering::SeqCst), 1);

        // With no owning peer, reports `claimed = false`.
        let (tx2, rx2) = std::sync::mpsc::channel();
        let empty = test_dir("result-unclaimed");
        offer_in_background_on(ctx.clone(), empty.clone(), PathBuf::from("/tmp/other.tex"), move |file, claimed| {
            let _ = tx2.send((file, claimed));
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        let outcome2 = loop {
            while ctx.pending() {
                ctx.iteration(false);
            }
            if let Ok(res) = rx2.try_recv() {
                break res;
            }
            assert!(Instant::now() < deadline, "timed out waiting for unclaimed callback");
            std::thread::sleep(Duration::from_millis(10));
        };
        assert_eq!(outcome2, (PathBuf::from("/tmp/other.tex"), false));
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&empty);
    }

    /// Re-offer until `path` is removed, or ~2 s pass: a sibling test's
    /// forked child can briefly inherit the dropped listener's fd, so one
    /// cleanup pass occasionally loses the connect race. The file's stay
    /// is still bounded — the process exits the fd on exec.
    fn poll_removed(dir: &Path, file: &Path, path: &Path) {
        let deadline = Instant::now() + Duration::from_secs(2);
        while path.exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
            let _ = offer_in_dir(dir, file, Instant::now() + Duration::from_millis(200));
        }
    }

    /// LW-31: routing removes only a refused `<pid>.sock` socket. A marker
    /// file, a regular file with a socket's name, a stale socket under a
    /// foreign name and a live socket all stay.
    #[cfg(unix)]
    #[test]
    fn only_stale_app_sockets_are_removed() {
        let dir = test_dir("stale");
        let marker = dir.join("anything.txt");
        std::fs::write(&marker, "keep").unwrap();
        let regular = dir.join("4242.sock");
        std::fs::write(&regular, "keep").unwrap();
        let foreign = dir.join("other.sock");
        drop(Listener::bind(&foreign).unwrap());
        let stale = dir.join("9999.sock");
        drop(Listener::bind(&stale).unwrap());
        let (_, live) = peer(&dir, "1.sock", |_| false);
        assert!(!offer_in_dir(&dir, Path::new("/tmp/doc.tex"), soon()));
        live.join().unwrap();
        assert!(marker.exists() && regular.exists() && foreign.exists());
        assert!(dir.join("1.sock").exists(), "live socket was removed");
        poll_removed(&dir, Path::new("/tmp/doc.tex"), &stale);
        assert!(!stale.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A request that isn't `OPEN` never gets an OK.
    #[cfg(unix)]
    #[test]
    fn malformed_request_gets_no_reply() {
        let dir = test_dir("garbage");
        let listener = Listener::bind(dir.join("1.sock")).unwrap();
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            answer_with(stream, parse_request, |_| true, |_| panic!("shown")).unwrap();
        });
        let mut stream = Stream::connect(dir.join("1.sock")).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        writeln!(stream, "GARBAGE").unwrap();
        let mut reply = String::new();
        let n = BufReader::new(&stream).read_line(&mut reply).unwrap();
        assert_eq!(n, 0, "malformed request must not be answered");
        server.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A peer that connects but sends nothing must not stall real offers —
    /// serial handling would hold the accept loop for the read timeout.
    #[cfg(unix)]
    #[test]
    fn silent_connection_does_not_block_peers() {
        let dir = test_dir("silent");
        let listener = Listener::bind(dir.join("1.sock")).unwrap();
        std::thread::spawn(move || serve(listener, parse_request, |_| true, |_| {}));
        let _silent = Stream::connect(dir.join("1.sock")).unwrap();
        let start = Instant::now();
        assert!(offer_in_dir(&dir, Path::new("/tmp/doc.tex"), soon()));
        assert!(
            start.elapsed() < TIMEOUT,
            "offer waited on the silent connection"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A live peer that owns the file is confirmed.
    #[cfg(windows)]
    #[test]
    fn offer_to_live_peer_gets_ok() {
        let dir = test_dir("ok");
        let listener = Listener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let token = "0123456789abcdeffedcba9876543210";
        write_entry(&dir.join("1.json"), port, token);
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            answer_with(stream, accepts_token(token.into()), |_| true, |_| {}).unwrap();
        });
        assert!(offer_in_dir(&dir, Path::new("C:\\doc.tex"), soon()));
        server.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A request whose token isn't the listener's is never taken.
    #[cfg(windows)]
    #[test]
    fn wrong_token_is_rejected() {
        let dir = test_dir("token");
        let listener = Listener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        // The entry advertises a token the listener doesn't accept.
        write_entry(
            &dir.join("1.json"),
            port,
            "00000000000000000000000000000000",
        );
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let accepts = accepts_token("ffffffffffffffffffffffffffffffff".into());
            answer_with(stream, accepts, |_| true, |_| panic!("shown")).unwrap();
        });
        assert!(!offer_in_dir(&dir, Path::new("C:\\doc.tex"), soon()));
        server.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// LW-31: only a refused `<pid>.json` entry is removed; a foreign file
    /// stays.
    #[cfg(windows)]
    #[test]
    fn stale_entry_is_removed() {
        let dir = test_dir("stale");
        // Bind-then-drop leaves a port nothing listens on.
        let port = Listener::bind((Ipv4Addr::LOCALHOST, 0))
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        // An entry named after a process that has exited.
        let mut child = std::process::Command::new("cmd").args(["/C", "exit"]).spawn().unwrap();
        child.wait().unwrap();
        let entry = dir.join(format!("{}.json", child.id()));
        write_entry(&entry, port, "deadbeef");
        let foreign = dir.join("other.json");
        write_entry(&foreign, port, "deadbeef");
        assert!(!offer_in_dir(&dir, Path::new("C:\\doc.tex"), soon()));
        poll_removed(&dir, Path::new("C:\\doc.tex"), &entry);
        assert!(!entry.exists());
        assert!(foreign.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A peer that connects but sends nothing must not stall real offers —
    /// serial handling would hold the accept loop for the read timeout.
    #[cfg(windows)]
    #[test]
    fn silent_connection_does_not_block_peers() {
        let dir = test_dir("silent");
        let listener = Listener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let token = "0123456789abcdeffedcba9876543210";
        write_entry(&dir.join("1.json"), port, token);
        std::thread::spawn(move || serve(listener, accepts_token(token.into()), |_| true, |_| {}));
        let _silent = Stream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
        let start = Instant::now();
        assert!(offer_in_dir(&dir, Path::new("C:\\doc.tex"), soon()));
        assert!(
            start.elapsed() < TIMEOUT,
            "offer waited on the silent connection"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `OPEN <token> <path>` keeps spaces in the path intact.
    #[cfg(windows)]
    #[test]
    fn request_parses_token_and_spaced_path() {
        let (token, path) = parse_request("OPEN deadbeef C:\\My Docs\\a b.tex\r\n").unwrap();
        assert_eq!(token, "deadbeef");
        assert_eq!(path, PathBuf::from("C:\\My Docs\\a b.tex"));
        assert!(parse_request("NOPE x").is_none());
        assert!(parse_request("OPEN onlytoken\n").is_none());
    }

    /// R15L-83: a missing path traversing a symlink and `..` resolves the
    /// symlink before applying `..` instead of lexically collapsing inside the
    /// project.
    #[cfg(unix)]
    #[test]
    fn canonical_for_ownership_resolves_symlink_before_parent_dir() {
        let dir = test_dir("symlink-parent");
        let project = dir.join("project");
        let outside_sub = dir.join("outside").join("sub");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::create_dir_all(&outside_sub).unwrap();
        std::os::unix::fs::symlink(&outside_sub, project.join("link")).unwrap();

        let escaping = project.join("link").join("..").join("newdir").join("secret.tex");
        assert!(
            !owns(Some(&project), &escaping),
            "path escaping via symlink + .. must not be owned by project: {:?}",
            canonical_for_ownership(&escaping)
        );
        let expected = std::fs::canonicalize(dir.join("outside"))
            .unwrap()
            .join("newdir")
            .join("secret.tex");
        assert_eq!(canonical_for_ownership(&escaping), expected);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
