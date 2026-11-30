//! Persistent SSH sessions for an ssh without ControlMaster (Win32-OpenSSH):
//! one login per project runs every command instead of one login each.
//!
//! A command session is `ssh -T` running a small /bin/sh server. A request
//! is `<command bytes> <input bytes>\n`, then the same remote command string
//! a one-shot ssh would get, then its stdin. The server pipes exactly that
//! many bytes into the command, in chunks, and drains what it leaves unread.
//! It streams stdout back as `o <bytes>\n<bytes>` chunks, then
//! `e <status> <stderr bytes>\n<stderr>`. Only stderr and one 64 KiB chunk
//! at a time touch the device's temporary directory; a chunk that cannot be
//! staged ends the session (`kill $$` reaches the `exit 1` trap), so a full
//! disk reads as a dropped connection, never as a short reply.
//!
//! A build terminal is `ssh -tt` with stdin null, exactly like a one-shot
//! build, waiting on a private FIFO. A command session hands it the job and
//! `go <marker>`. The terminal prints `<marker>`, the job's terminal output,
//! then `<marker> <status>`. The job runs in the foreground with default
//! signals, and the server traps no hangup. Cancelling kills that ssh: the
//! hangup ends the server (the session leader) and the kernel hangs up the
//! job, as with a one-shot build. A finished job's background leftovers are
//! hung up the same way. A killed server's directory is swept by the next
//! terminal.
//!
//! Sessions are spawned with the client's usual argv (same host-key and
//! auth options). One idle longer than `IDLE_CHECK` must answer a no-op
//! within `PING_LIMIT` before it is reused. A request that may already have
//! run is never retried.

use super::{lock, CancelScope, SshClient, SshCommandResult, SshError};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// ssh takes about 45 s (ServerAliveInterval 15 × 3) to notice a dead link,
/// so anything idle past a moment is checked before reuse.
const IDLE_CHECK: Duration = Duration::from_secs(2);
const PING_LIMIT: Duration = Duration::from_secs(5);
/// Idle sessions kept per kind; more only while commands overlap.
const KEEP_IDLE: usize = 2;
const STDERR_LIMIT: usize = 64 * 1024;

const COMMAND_SERVER: &str = r#"d=$(mktemp -d) || exit 1; trap 'rm -rf -- "$d"' 0; trap 'exit 1' 1 2 15; r() { n=$1; while [ "$n" -gt 0 ]; do b=$n; [ "$b" -gt 65536 ] && b=65536; dd bs="$b" count=1 2>/dev/null >"$d/r" || kill $$; k=$(($(wc -c <"$d/r"))); [ "$k" -gt 0 ] || kill $$; cat -- "$d/r" 2>/dev/null; n=$((n - k)); done; }; f() { while dd bs=65536 count=1 2>/dev/null >"$d/p" || kill $$; k=$(($(wc -c <"$d/p"))); [ "$k" -gt 0 ]; do printf 'o %s\n' "$k"; cat -- "$d/p" || kill $$; done; }; printf '%s\n' "$1"; while read -r c i; do r "$c" >"$d/c"; [ $(($(wc -c <"$d/c"))) = "$c" ] || exit 1; { r "$i" | { (. "$d/c") 2>"$d/e"; echo "$?" >"$d/s"; }; } | f; printf 'e %s %s\n' "$(cat -- "$d/s")" $(($(wc -c <"$d/e"))); cat -- "$d/e"; done"#;

const TERMINAL_SERVER: &str = r#"for x in "${TMPDIR:-/tmp}"/pitex-term.*; do [ -f "$x/pid" ] && ! kill -0 "$(cat "$x/pid")" 2>/dev/null && rm -rf -- "$x" 2>/dev/null; done; d=$(mktemp -d "${TMPDIR:-/tmp}/pitex-term.XXXXXX") || exit 1; trap 'rm -rf -- "$d"' 0; echo "$$" >"$d/q" && mv -f -- "$d/q" "$d/pid" || exit 1; mkfifo "$d/f" || exit 1; exec 3<>"$d/f"; printf '%s %s\n' "$1" "$d"; while read -r x m <&3; do [ "$x" = go ] && mv -f -- "$d/c" "$d/j" || exit 1; printf '%s\n' "$m"; (. "$d/j") 3<&- 2>&1; s=$?; if [ "$(ps -o pgid= -p "$$" 2>/dev/null | tr -d ' ')" = "$$" ]; then trap '' 1; kill -HUP 0 2>/dev/null; trap - 1; fi; printf '%s %s\n' "$m" "$s"; done"#;

/// `$1` terminal directory, `$2` remote command, `$3` marker. `1<>` never
/// blocks, even on a FIFO whose terminal is gone.
const DISPATCH: &str = r#"[ -p "$1/f" ] || exit 1; printf '%s' "$2" >"$1/c" || exit 1; printf 'go %s\n' "$3" 1<>"$1/f""#;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Commands,
    Terminal,
}

/// The project's idle sessions. Shared by every clone of its `SshClient`.
#[derive(Default)]
pub(crate) struct Sessions {
    commands: Mutex<Vec<Session>>,
    terminals: Mutex<Vec<Session>>,
    /// Open workspaces using the project (`hold`/`release`).
    holders: Mutex<usize>,
    /// The last holder released: sessions retire instead of idling.
    closed: AtomicBool,
    /// The device cannot run the session servers: one-shot ssh it is.
    unsupported: AtomicBool,
    /// The ssh executable and argv of the first client to use the pool. A
    /// clone changed since (another key, a test's broken ssh) never borrows
    /// sessions logged in with other settings; it uses one-shot ssh.
    settings: OnceLock<String>,
}

impl std::fmt::Debug for Sessions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Sessions")
    }
}

struct Session {
    kind: Kind,
    child: Arc<Mutex<Child>>,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
    stderr: Arc<Mutex<Vec<u8>>>,
    stderr_reader: Option<JoinHandle<()>>,
    /// Terminal: the remote directory holding its FIFO.
    directory: String,
    last_used: Instant,
    #[cfg(windows)]
    _job: Arc<build_core::WindowsJob>,
}

/// Why a command did not complete: `NotSent` never reached the server
/// whole, so it never ran and is safe to send again.
enum Failure {
    NotSent,
    Lost,
}

/// A command's reply; `local_error` when its stdout could not be written
/// to the output file (the reply was still read whole).
struct Reply {
    result: SshCommandResult,
    local_error: bool,
}

fn token() -> String {
    format!("pitex-{}", uuid::Uuid::new_v4().simple())
}

/// Puts `child` where `cancel` kills it for as long as this lives. None:
/// already cancelled.
struct Watch<'a>(Option<&'a CancelScope>);

impl<'a> Watch<'a> {
    fn new(cancel: Option<&'a CancelScope>, child: &Arc<Mutex<Child>>) -> Option<Self> {
        if let Some(scope) = cancel {
            let mut slot = lock(&scope.child);
            if scope.is_cancelled() {
                return None;
            }
            *slot = Some(child.clone());
        }
        Some(Watch(cancel))
    }
}

impl Drop for Watch<'_> {
    fn drop(&mut self) {
        if let Some(scope) = self.0 {
            *lock(&scope.child) = None;
        }
    }
}

fn cancelled(cancel: Option<&CancelScope>) -> bool {
    cancel.is_some_and(CancelScope::is_cancelled)
}

impl Sessions {
    /// `SshClient::run` over a command session; None means use one-shot ssh.
    /// A `cancel` kills the session it is using (or logging in).
    pub(crate) fn run(
        &self,
        client: &SshClient,
        command: &str,
        input: Option<&[u8]>,
        output_file: Option<&Path>,
        cancel: Option<&CancelScope>,
    ) -> Option<Result<SshCommandResult, SshError>> {
        for attempt in 0..2 {
            let mut session = match self.checkout(client, Kind::Commands, cancel)? {
                Ok(session) => session,
                Err(error) => return Some(Err(error)),
            };
            let Some(watch) = Watch::new(cancel, &session.child) else {
                self.checkin(session);
                return Some(Err(SshError::Cancelled));
            };
            let reply = session.call(command, input.unwrap_or_default(), output_file);
            drop(watch);
            match reply {
                Ok(reply) => {
                    self.checkin(session);
                    if reply.local_error {
                        let path = output_file.map(|path| path.display().to_string()).unwrap_or_default();
                        return Some(Err(SshError::Remote { status: -1, message: format!("Cannot write {path}.") }));
                    }
                    return Some(Ok(reply.result));
                }
                Err(_) if cancelled(cancel) => return Some(Err(SshError::Cancelled)),
                Err(Failure::NotSent) if attempt == 0 => continue,
                Err(_) => return Some(Err(SshError::Connection(session.lost()))),
            }
        }
        unreachable!("the second attempt returns")
    }

    /// `SshClient::stream` with a terminal; None means use one-shot ssh.
    pub(crate) fn stream(
        &self,
        client: &SshClient,
        command: &str,
        cancel: &CancelScope,
        output: &mut dyn FnMut(&[u8], bool),
    ) -> Option<Result<i32, SshError>> {
        // A one-shot ssh that cannot connect prints why and exits 255.
        let failed = |output: &mut dyn FnMut(&[u8], bool), message: &str| {
            if cancel.is_cancelled() {
                return Some(Err(SshError::Cancelled));
            }
            output(format!("{message}\n").as_bytes(), true);
            Some(Ok(255))
        };
        for attempt in 0..2 {
            let mut terminal = match self.checkout(client, Kind::Terminal, Some(cancel))? {
                Ok(terminal) => terminal,
                Err(error) => return failed(output, &error.to_string()),
            };
            let Some(watch) = Watch::new(Some(cancel), &terminal.child) else {
                self.checkin(terminal);
                return Some(Err(SshError::Cancelled));
            };
            let marker = token();
            // The dispatch's own command session is what a cancel kills now.
            drop(watch);
            let dispatched = terminal.dispatch(client, command, &marker, Some(cancel));
            // Cancelled meanwhile: the job may be starting, so the terminal goes.
            let Some(watch) = Watch::new(Some(cancel), &terminal.child) else {
                return Some(Err(SshError::Cancelled));
            };
            let status = match dispatched {
                Ok(true) => terminal.relay(&marker, output),
                // The terminal was gone before the job reached it.
                Ok(false) if attempt == 0 && !cancel.is_cancelled() => continue,
                Ok(false) => None,
                // The job may be running there: never reuse that terminal.
                Err(error) => {
                    drop(watch);
                    drop(terminal);
                    return failed(output, &error.to_string());
                }
            };
            drop(watch);
            if cancel.is_cancelled() {
                return Some(Err(SshError::Cancelled));
            }
            return match status {
                Some(status) => {
                    self.checkin(terminal);
                    Some(Ok(status))
                }
                None => failed(output, &terminal.lost()),
            };
        }
        unreachable!("the second attempt returns")
    }

    /// A workspace opened the project: keep sessions between commands.
    pub(crate) fn hold(&self) {
        let mut holders = lock(&self.holders);
        *holders += 1;
        self.closed.store(false, Ordering::SeqCst);
    }

    /// A workspace closed the project. After the last one, idle sessions
    /// close and ones still in use close when they come back.
    pub(crate) fn release(&self) {
        let mut holders = lock(&self.holders);
        *holders = holders.saturating_sub(1);
        if *holders == 0 {
            self.closed.store(true, Ordering::SeqCst);
            drop(holders);
            let mut idle = std::mem::take(&mut *lock(&self.commands));
            idle.append(&mut lock(&self.terminals));
            retire(idle);
        }
    }

    fn pool(&self, kind: Kind) -> &Mutex<Vec<Session>> {
        match kind {
            Kind::Commands => &self.commands,
            Kind::Terminal => &self.terminals,
        }
    }

    fn checkout(&self, client: &SshClient, kind: Kind, cancel: Option<&CancelScope>) -> Option<Result<Session, SshError>> {
        let settings = format!("{:?} {:?}", client.ssh_executable, client.arguments("", &[], false).ok()?);
        if self.unsupported.load(Ordering::SeqCst) || *self.settings.get_or_init(|| settings.clone()) != settings {
            return None;
        }
        loop {
            let Some(mut session) = lock(self.pool(kind)).pop() else { break };
            if session.exited() {
                continue;
            }
            if session.last_used.elapsed() > IDLE_CHECK {
                let answered = session.answers(client, cancel);
                if cancelled(cancel) {
                    return Some(Err(SshError::Cancelled));
                }
                if !answered {
                    continue;
                }
            }
            return Some(Ok(session));
        }
        match Session::spawn(client, kind, cancel) {
            Ok(Some(session)) => Some(Ok(session)),
            Ok(None) => {
                self.unsupported.store(true, Ordering::SeqCst);
                None
            }
            Err(error) => Some(Err(error)),
        }
    }

    fn checkin(&self, mut session: Session) {
        session.last_used = Instant::now();
        let mut pool = lock(self.pool(session.kind));
        if !self.closed.load(Ordering::SeqCst) && pool.len() < KEEP_IDLE {
            pool.push(session);
        } else {
            drop(pool);
            retire(vec![session]);
        }
    }
}

/// Closes sessions off the caller's thread: a command session gets EOF and
/// a moment to clean up on the device before it is killed.
fn retire(sessions: Vec<Session>) {
    if !sessions.is_empty() {
        std::thread::spawn(move || drop(sessions));
    }
}

/// Runs `work`, killing `child` if it takes longer than `limit`, which
/// ends any read `work` is blocked in.
fn within<T>(child: &Arc<Mutex<Child>>, limit: Duration, work: impl FnOnce() -> T) -> T {
    let (done, wait) = mpsc::channel::<()>();
    let target = child.clone();
    let watchdog = std::thread::spawn(move || {
        if let Err(mpsc::RecvTimeoutError::Timeout) = wait.recv_timeout(limit) {
            let _ = lock(&target).kill();
        }
    });
    let result = work();
    drop(done);
    let _ = watchdog.join();
    result
}

/// Passes the next `count` bytes of `reader` to `sink`.
fn pump(reader: &mut impl Read, mut count: u64, sink: &mut dyn FnMut(&[u8])) -> Result<(), Failure> {
    let mut buffer = [0u8; 64 * 1024];
    while count > 0 {
        let want = buffer.len().min(count as usize);
        let read = reader.read(&mut buffer[..want]).map_err(|_| Failure::Lost)?;
        if read == 0 {
            return Err(Failure::Lost);
        }
        sink(&buffer[..read]);
        count -= read as u64;
    }
    Ok(())
}

impl Session {
    /// Ok(None): ssh logged in but the server did not start, so this device
    /// keeps one-shot ssh. A `cancel` during the login kills it.
    fn spawn(client: &SshClient, kind: Kind, cancel: Option<&CancelScope>) -> Result<Option<Session>, SshError> {
        let (script, tty) = match kind {
            Kind::Commands => (COMMAND_SERVER, false),
            Kind::Terminal => (TERMINAL_SERVER, true),
        };
        let ready = token();
        let argv = client.arguments(script, &[ready.clone()], tty)?;
        let mut command = Command::new(&client.ssh_executable);
        command
            .args(&argv)
            .stdin(if kind == Kind::Commands { Stdio::piped() } else { Stdio::null() })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let not_started =
            |_| SshError::Connection(format!("{} could not be started.", client.ssh_executable.display()));
        #[cfg(windows)]
        let (mut child, job) = build_core::WindowsJob::spawn(&mut command).map_err(not_started)?;
        #[cfg(not(windows))]
        let mut child = command.spawn().map_err(not_started)?;
        let stdin = child.stdin.take();
        let stdout = BufReader::new(child.stdout.take().expect("piped stdout"));
        let mut pipe = child.stderr.take().expect("piped stderr");
        let stderr = Arc::new(Mutex::new(Vec::new()));
        let sink = stderr.clone();
        let stderr_reader = std::thread::spawn(move || {
            let mut buffer = [0u8; 4096];
            while let Ok(count) = pipe.read(&mut buffer) {
                if count == 0 {
                    break;
                }
                let mut kept = lock(&sink);
                kept.extend_from_slice(&buffer[..count]);
                if kept.len() > STDERR_LIMIT {
                    let excess = kept.len() - STDERR_LIMIT;
                    kept.drain(..excess);
                }
            }
        });
        let mut session = Session {
            kind,
            child: Arc::new(Mutex::new(child)),
            stdin,
            stdout,
            stderr,
            stderr_reader: Some(stderr_reader),
            directory: String::new(),
            last_used: Instant::now(),
            #[cfg(windows)]
            _job: job,
        };
        let Some(watch) = Watch::new(cancel, &session.child) else {
            return Err(SshError::Cancelled);
        };
        // Login-shell noise may precede the ready line.
        loop {
            let mut line = Vec::new();
            if session.stdout.read_until(b'\n', &mut line).unwrap_or(0) == 0 {
                break;
            }
            let line = String::from_utf8_lossy(&line);
            let line = line.trim_end_matches(['\r', '\n']);
            if let Some(at) = line.find(&ready) {
                session.directory = line[at + ready.len()..].trim_start().to_string();
                return Ok(Some(session));
            }
        }
        drop(watch);
        if cancelled(cancel) {
            return Err(SshError::Cancelled);
        }
        let status = lock(&session.child).wait().map(super::exit_code).unwrap_or(1);
        let message = session.stderr_text();
        if status == 255 {
            return Err(SshError::Connection(
                SshClient::first_line(&message).unwrap_or_else(|| "ssh exited with status 255".to_string()),
            ));
        }
        Ok(None)
    }

    fn exited(&self) -> bool {
        !matches!(lock(&self.child).try_wait(), Ok(None))
    }

    /// The ssh process's stderr once it has exited, waiting up to a second
    /// for the last of it: a descendant may still hold the pipe.
    fn stderr_text(&mut self) -> String {
        let deadline = Instant::now() + Duration::from_secs(1);
        while self.stderr_reader.as_ref().is_some_and(|reader| !reader.is_finished()) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        String::from_utf8_lossy(&lock(&self.stderr)).into_owned()
    }

    /// Ends a broken session; returns why it broke.
    fn lost(&mut self) -> String {
        {
            let mut child = lock(&self.child);
            let _ = child.kill();
            let _ = child.wait();
        }
        SshClient::first_line(&self.stderr_text()).unwrap_or_else(|| "The connection closed.".to_string())
    }

    /// A no-op round trip within `PING_LIMIT`; a `cancel` stops it.
    fn answers(&mut self, client: &SshClient, cancel: Option<&CancelScope>) -> bool {
        let child = self.child.clone();
        match self.kind {
            Kind::Commands => {
                let Some(_watch) = Watch::new(cancel, &child) else { return false };
                within(&child, PING_LIMIT, || self.call("", &[], None).is_ok())
            }
            Kind::Terminal => {
                let marker = token();
                if !matches!(self.dispatch(client, ":", &marker, cancel), Ok(true)) {
                    return false;
                }
                let Some(_watch) = Watch::new(cancel, &child) else { return false };
                within(&child, PING_LIMIT, || self.relay(&marker, &mut |_, _| {}) == Some(0))
            }
        }
    }

    /// One request. The input is written on its own thread while the reply
    /// streams back, so neither side can fill a pipe and wait on the other.
    fn call(&mut self, command: &str, input: &[u8], output_file: Option<&Path>) -> Result<Reply, Failure> {
        let mut stdin = self.stdin.take().ok_or(Failure::NotSent)?;
        let request = format!("{} {}\n{command}", command.len(), input.len());
        let (sent, reply) = std::thread::scope(|scope| {
            let writer = scope.spawn(move || {
                let sent = stdin.write_all(request.as_bytes()).is_ok();
                let _ = sent && stdin.write_all(input).and_then(|_| stdin.flush()).is_ok();
                (stdin, sent)
            });
            let reply = self.reply(output_file);
            if reply.is_err() {
                // The writer may be blocked on a server that stopped reading.
                let _ = lock(&self.child).kill();
            }
            let (stdin, sent) = writer.join().expect("the request writer never panics");
            self.stdin = Some(stdin);
            (sent, reply)
        });
        match reply {
            Err(Failure::Lost) if !sent => Err(Failure::NotSent),
            other => other,
        }
    }

    fn reply(&mut self, output_file: Option<&Path>) -> Result<Reply, Failure> {
        let mut file = output_file.map(std::fs::File::create);
        let mut local_error = matches!(file, Some(Err(_)));
        let mut standard_output = Vec::new();
        loop {
            let mut line = Vec::new();
            self.stdout.read_until(b'\n', &mut line).map_err(|_| Failure::Lost)?;
            let line = std::str::from_utf8(&line).map_err(|_| Failure::Lost)?;
            let parse = |text: &str| text.parse::<u64>().map_err(|_| Failure::Lost);
            match line.split_whitespace().collect::<Vec<_>>()[..] {
                ["o", count] => pump(&mut self.stdout, parse(count)?, &mut |bytes| match &mut file {
                    Some(Ok(handle)) => local_error |= handle.write_all(bytes).is_err(),
                    Some(Err(_)) => {}
                    None => standard_output.extend_from_slice(bytes),
                })?,
                ["e", status, count] => {
                    let status = parse(status)? as i32;
                    let mut standard_error = Vec::new();
                    pump(&mut self.stdout, parse(count)?, &mut |bytes| standard_error.extend_from_slice(bytes))?;
                    let result = SshCommandResult { status, standard_output, standard_error };
                    return Ok(Reply { result, local_error });
                }
                _ => return Err(Failure::Lost),
            }
        }
    }

    /// Hands `command` to this terminal. Ok(false): its FIFO is gone, so
    /// the job never started.
    /// A `cancel` stops the command session's login or idle check too.
    fn dispatch(&self, client: &SshClient, command: &str, marker: &str, cancel: Option<&CancelScope>) -> Result<bool, SshError> {
        let arguments = [self.directory.clone(), command.to_string(), marker.to_string()];
        let session = client.sessions.as_ref().and_then(|sessions| {
            sessions.run(client, &SshClient::remote_command(DISPATCH, &arguments), None, None, cancel)
        });
        let result = match session {
            Some(result) => result?,
            None => client.run(DISPATCH, &arguments, None, None)?,
        };
        if result.status == 255 {
            return Err(SshError::Connection(SshClient::first_line(&result.stderr_text()).unwrap_or_default()));
        }
        Ok(result.status == 0)
    }

    /// Passes the job's terminal output to `output` until its end marker;
    /// returns its status, or None when the session ended first.
    fn relay(&mut self, marker: &str, output: &mut dyn FnMut(&[u8], bool)) -> Option<i32> {
        let marker = marker.as_bytes();
        let mut end = marker.to_vec();
        end.push(b' ');
        let find = |haystack: &[u8], needle: &[u8]| haystack.windows(needle.len()).position(|w| w == needle);
        let mut pending: Vec<u8> = Vec::new();
        let mut started = false;
        let mut buffer = [0u8; 8192];
        loop {
            if !started {
                if let Some(at) = find(&pending, marker) {
                    if let Some(newline) = pending[at..].iter().position(|&b| b == b'\n') {
                        pending.drain(..at + newline + 1);
                        started = true;
                        continue;
                    }
                }
            } else if let Some(at) = find(&pending, &end) {
                if at > 0 {
                    output(&pending[..at], false);
                    pending.drain(..at);
                }
                if let Some(newline) = pending.iter().position(|&b| b == b'\n') {
                    let line = String::from_utf8_lossy(&pending[end.len()..newline]).into_owned();
                    return line.trim().parse().ok();
                }
            } else {
                // Hold back only a tail that starts the marker, so output
                // reaches the log as soon as it arrives.
                let keep = (1..end.len()).rev().find(|&k| pending.ends_with(&end[..k])).unwrap_or(0);
                let ready = pending.len() - keep;
                if ready > 0 {
                    output(&pending[..ready], false);
                    pending.drain(..ready);
                }
            }
            let count = self.stdout.read(&mut buffer).unwrap_or(0);
            if count == 0 {
                return None;
            }
            pending.extend_from_slice(&buffer[..count]);
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // EOF lets a command server remove its directory; a terminal has no
        // stdin and cleans up on the hangup the kill causes.
        drop(self.stdin.take());
        let deadline = Instant::now() + Duration::from_millis(500);
        let mut child = lock(&self.child);
        while self.kind == Kind::Commands && matches!(child.try_wait(), Ok(None)) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        let _ = child.kill();
        let _ = child.wait();
        // The stderr reader ends with the pipe; never wait for it here.
    }
}
