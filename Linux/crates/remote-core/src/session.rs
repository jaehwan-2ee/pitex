//! Persistent SSH sessions for an ssh without ControlMaster (Win32-OpenSSH):
//! one login per project runs every command instead of one login each.
//!
//! A command session is `ssh -T` running a small /bin/sh server. Each
//! request is `<command bytes> <input bytes>\n`, the same remote command
//! string a one-shot ssh would get, then its stdin. The reply is
//! `status out-bytes err-bytes\n`, stdout, stderr.
//!
//! A build terminal is `ssh -tt` with stdin null, exactly like a one-shot
//! build, waiting on a private FIFO. A command session writes the job and
//! `go <marker>` into it. The terminal prints `<marker>`, the job's
//! terminal output, then `<marker> <status>`. Cancelling kills that ssh, so
//! the pty hangup still sends SIGHUP to the remote job as before. The job
//! runs asynchronously so the hangup's trap ends the server (the session
//! leader) at once, and the kernel then hangs up the job too; a foreground
//! job would make sh hold the trap until the job finished.
//!
//! Sessions are spawned with the client's usual argv (same host-key and
//! auth options). One idle longer than `IDLE_CHECK` must answer a no-op
//! within `PING_LIMIT` before it is reused. A request that may already have
//! run is never retried.

use super::{lock, CancelScope, SshClient, SshCommandResult, SshError};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// ssh's own keepalive interval: a session used more recently than this
/// is trusted without a check.
const IDLE_CHECK: Duration = Duration::from_secs(15);
const PING_LIMIT: Duration = Duration::from_secs(5);
/// Idle sessions kept per kind; more only while commands overlap.
const KEEP_IDLE: usize = 2;
const STDERR_LIMIT: usize = 64 * 1024;

const COMMAND_SERVER: &str = r#"d=$(mktemp -d) || exit 1; trap 'rm -rf -- "$d"' 0; trap 'exit 1' 1 2 15; g() { : >"$2" || return 1; while :; do m=$(($(wc -c <"$2"))); [ "$m" -lt "$1" ] || return 0; n=$(($1 - m)); [ "$n" -gt 1048576 ] && n=1048576; dd bs="$n" count=1 2>/dev/null >>"$2"; [ $(($(wc -c <"$2"))) -gt "$m" ] || return 1; done; }; printf '%s\n' "$1"; while read -r c i; do g "$c" "$d/c" && g "$i" "$d/i" || exit 1; (. "$d/c") <"$d/i" >"$d/o" 2>"$d/e"; s=$?; printf '%s %s %s\n' "$s" $(($(wc -c <"$d/o"))) $(($(wc -c <"$d/e"))); cat -- "$d/o" "$d/e" || exit 1; done"#;

const TERMINAL_SERVER: &str = r#"d=$(mktemp -d) || exit 1; trap 'rm -rf -- "$d"' 0; trap 'exit 1' 1 2 15; mkfifo "$d/f" || exit 1; exec 3<>"$d/f" 4<&0; printf '%s %s\n' "$1" "$d"; while read -r x m <&3; do [ "$x" = go ] || exit 1; printf '%s\n' "$m"; (. "$d/c") <&4 3<&- 4<&- 2>&1 & wait "$!"; printf '%s %s\n' "$m" "$?"; done"#;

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
    /// Bumped by `close`: sessions spawned before it are retired.
    generation: AtomicU64,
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
    generation: u64,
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

fn token() -> String {
    format!("pitex-{}", uuid::Uuid::new_v4().simple())
}

impl Sessions {
    /// `SshClient::run` over a command session; None means use one-shot ssh.
    pub(crate) fn run(
        &self,
        client: &SshClient,
        command: &str,
        input: Option<&[u8]>,
        output_file: Option<&Path>,
    ) -> Option<Result<SshCommandResult, SshError>> {
        for attempt in 0..2 {
            let mut session = match self.checkout(client, Kind::Commands)? {
                Ok(session) => session,
                Err(error) => return Some(Err(error)),
            };
            match session.call(command, input.unwrap_or_default(), output_file) {
                Ok(result) => {
                    self.checkin(session);
                    return Some(Ok(result));
                }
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
        for attempt in 0..2 {
            let mut terminal = match self.checkout(client, Kind::Terminal)? {
                Ok(terminal) => terminal,
                Err(error) => return Some(Err(error)),
            };
            {
                let mut slot = lock(&cancel.child);
                if cancel.is_cancelled() {
                    drop(slot);
                    self.checkin(terminal);
                    return Some(Err(SshError::Cancelled));
                }
                *slot = Some(terminal.child.clone());
            }
            let marker = token();
            let (status, gone) = match terminal.dispatch(client, command, &marker) {
                Ok(true) => (terminal.relay(&marker, output), false),
                Ok(false) => (None, true),
                Err(error) => {
                    *lock(&cancel.child) = None;
                    if cancel.is_cancelled() {
                        return Some(Err(SshError::Cancelled));
                    }
                    self.checkin(terminal);
                    // A one-shot ssh that cannot connect prints why and exits 255.
                    output(format!("{error}\n").as_bytes(), true);
                    return Some(Ok(255));
                }
            };
            *lock(&cancel.child) = None;
            if cancel.is_cancelled() {
                return Some(Err(SshError::Cancelled));
            }
            match status {
                Some(status) => {
                    self.checkin(terminal);
                    return Some(Ok(status));
                }
                // The terminal was gone before the job reached it.
                None if gone && attempt == 0 => continue,
                None => {
                    output(format!("{}\n", terminal.lost()).as_bytes(), true);
                    return Some(Ok(255));
                }
            }
        }
        unreachable!("the second attempt returns")
    }

    /// Retires every idle session; ones in use retire when they come back.
    pub(crate) fn close(&self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        let mut idle = std::mem::take(&mut *lock(&self.commands));
        idle.append(&mut lock(&self.terminals));
        retire(idle);
    }

    fn pool(&self, kind: Kind) -> &Mutex<Vec<Session>> {
        match kind {
            Kind::Commands => &self.commands,
            Kind::Terminal => &self.terminals,
        }
    }

    fn checkout(&self, client: &SshClient, kind: Kind) -> Option<Result<Session, SshError>> {
        let settings = format!("{:?} {:?}", client.ssh_executable, client.arguments("", &[], false).ok()?);
        if self.unsupported.load(Ordering::SeqCst) || *self.settings.get_or_init(|| settings.clone()) != settings {
            return None;
        }
        let generation = self.generation.load(Ordering::SeqCst);
        loop {
            let Some(mut session) = lock(self.pool(kind)).pop() else { break };
            if session.generation != generation || session.exited() {
                continue;
            }
            if session.last_used.elapsed() > IDLE_CHECK && !session.answers(client) {
                continue;
            }
            return Some(Ok(session));
        }
        match Session::spawn(client, kind, generation) {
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
        if session.generation == self.generation.load(Ordering::SeqCst) && pool.len() < KEEP_IDLE {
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

impl Session {
    /// Ok(None): ssh logged in but the server did not start, so this device
    /// keeps one-shot ssh.
    fn spawn(client: &SshClient, kind: Kind, generation: u64) -> Result<Option<Session>, SshError> {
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
            generation,
            last_used: Instant::now(),
            #[cfg(windows)]
            _job: job,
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

    /// A no-op round trip within `PING_LIMIT`.
    fn answers(&mut self, client: &SshClient) -> bool {
        let child = self.child.clone();
        match self.kind {
            Kind::Commands => within(&child, PING_LIMIT, || self.call("", &[], None).is_ok()),
            Kind::Terminal => {
                let marker = token();
                if !matches!(self.dispatch(client, ":", &marker), Ok(true)) {
                    return false;
                }
                within(&child, PING_LIMIT, || self.relay(&marker, &mut |_, _| {}) == Some(0))
            }
        }
    }

    fn call(&mut self, command: &str, input: &[u8], output_file: Option<&Path>) -> Result<SshCommandResult, Failure> {
        let stdin = self.stdin.as_mut().ok_or(Failure::NotSent)?;
        let header = format!("{} {}\n", command.len(), input.len());
        stdin
            .write_all(header.as_bytes())
            .and_then(|_| stdin.write_all(command.as_bytes()))
            .and_then(|_| stdin.write_all(input))
            .and_then(|_| stdin.flush())
            .map_err(|_| Failure::NotSent)?;
        let mut line = Vec::new();
        self.stdout.read_until(b'\n', &mut line).map_err(|_| Failure::Lost)?;
        let header = std::str::from_utf8(&line).map_err(|_| Failure::Lost)?;
        let [status, out, err] = header.split_whitespace().collect::<Vec<_>>()[..] else {
            return Err(Failure::Lost);
        };
        let parse = |text: &str| text.parse::<u64>().map_err(|_| Failure::Lost);
        let (status, out, err) = (parse(status)? as i32, parse(out)?, parse(err)?);
        let mut standard_output = Vec::new();
        match output_file {
            Some(path) => {
                let mut file = std::fs::File::create(path).map_err(|_| Failure::Lost)?;
                let copied = std::io::copy(&mut (&mut self.stdout).take(out), &mut file).map_err(|_| Failure::Lost)?;
                if copied != out {
                    return Err(Failure::Lost);
                }
            }
            None => {
                (&mut self.stdout).take(out).read_to_end(&mut standard_output).map_err(|_| Failure::Lost)?;
                if standard_output.len() as u64 != out {
                    return Err(Failure::Lost);
                }
            }
        }
        let mut standard_error = Vec::new();
        (&mut self.stdout).take(err).read_to_end(&mut standard_error).map_err(|_| Failure::Lost)?;
        if standard_error.len() as u64 != err {
            return Err(Failure::Lost);
        }
        Ok(SshCommandResult { status, standard_output, standard_error })
    }

    /// Hands `command` to this terminal. Ok(false): its FIFO is gone, so
    /// the job never started.
    fn dispatch(&self, client: &SshClient, command: &str, marker: &str) -> Result<bool, SshError> {
        let arguments = [self.directory.clone(), command.to_string(), marker.to_string()];
        Ok(client.run(DISPATCH, &arguments, None, None)?.status == 0)
    }

    /// Passes the job's terminal output to `output` until its end marker;
    /// returns its status, or None when the session ended first.
    fn relay(&mut self, marker: &str, output: &mut dyn FnMut(&[u8], bool)) -> Option<i32> {
        let marker = marker.as_bytes();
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
            } else {
                let mut end = marker.to_vec();
                end.push(b' ');
                if let Some(at) = find(&pending, &end) {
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
