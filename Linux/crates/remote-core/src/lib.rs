//! SSH remote editing: `~/.ssh/config` parsing, the `ssh` client wrapper,
//! mirror bookkeeping and the three-way sync engine, plus the remote build
//! executor. Port of `Packages/TexCore/Sources/RemoteCore`. Portable —
//! Windows uses the bundled OpenSSH `ssh.exe` (no ControlMaster, so a
//! project keeps persistent sessions instead, see `session`); the
//! device-side sh scripts are unchanged.

mod session;
mod tar;

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::SystemTime;

use app_ports::identity;
use build_core::{
    BuildID, BuildLogChannel, BuildProcessCommand, BuildProcessExecutorError,
    BuildProcessExecuting, BuildProcessOutput, BuildProcessRequest, BuildProcessResult,
    EnvironmentPolicy, FileIdentity, FileStamp, WorkingDirectoryPolicy, file_identity, file_stamp,
};

fn home_dir() -> PathBuf {
    dirs::home_dir().unwrap_or_else(|| PathBuf::from("/"))
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

// ─── SSHConfig.swift ─────────────────────────────────────────────────────────

/// One concrete `Host` alias from an OpenSSH client config — the entries the
/// Settings "Add SSH Connection" sheet offers. Wildcard/negated patterns
/// (`Host *`, `Host !foo`) and `Match` blocks are defaults, not devices, so
/// they never become entries.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SshHostEntry {
    pub alias: String,
    #[serde(rename = "hostName", skip_serializing_if = "Option::is_none")]
    pub host_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub port: Option<i64>,
}

impl SshHostEntry {
    pub fn new(
        alias: impl Into<String>,
        host_name: Option<String>,
        user: Option<String>,
        port: Option<i64>,
    ) -> Self {
        Self {
            alias: alias.into(),
            host_name,
            user,
            port,
        }
    }

    /// "user@hostname:port" as ssh would resolve it — the sheet's subtitle.
    pub fn summary(&self) -> String {
        let mut text = self.host_name.clone().unwrap_or_else(|| self.alias.clone());
        if let Some(user) = &self.user {
            text = format!("{user}@{text}");
        }
        if let Some(port) = self.port {
            if port != 22 {
                text += &format!(":{port}");
            }
        }
        text
    }
}

pub enum SshConfigParser {}

impl SshConfigParser {
    /// `~/.ssh/config` of the current user (`%USERPROFILE%\.ssh\config`
    /// on Windows).
    pub fn default_config_path() -> PathBuf {
        home_dir().join(".ssh").join("config")
    }

    /// Hosts from `path`, following `Include` like ssh does (relative paths
    /// resolve against `~/.ssh`, `*`/`?` globs expand, depth-limited so an
    /// include cycle cannot loop). A missing file yields no hosts.
    pub fn load_hosts(from: &Path) -> Vec<SshHostEntry> {
        let mut hosts = Vec::new();
        let mut seen = HashSet::new();
        Self::collect(from, 0, &mut hosts, &mut seen);
        hosts
    }

    /// Hosts declared in one config text; `include` resolves `Include`
    /// arguments to further config texts.
    pub fn hosts_in(
        text: &str,
        include: impl Fn(&str) -> Vec<String>,
    ) -> Vec<SshHostEntry> {
        let mut hosts = Vec::new();
        let mut seen = HashSet::new();
        Self::parse(text, &include, &mut hosts, &mut seen, 0);
        hosts
    }

    fn collect(path: &Path, depth: usize, hosts: &mut Vec<SshHostEntry>, seen: &mut HashSet<String>) {
        if depth >= 8 {
            return;
        }
        // ssh reads bytes: a comment in a legacy encoding must not hide the hosts.
        let read = |path: &Path| std::fs::read(path).ok().map(|bytes| String::from_utf8_lossy(&bytes).into_owned());
        let Some(text) = read(path) else { return };
        Self::parse(
            &text,
            &|argument| Self::expand_include(argument).iter().filter_map(|u| read(u)).collect(),
            hosts,
            seen,
            depth,
        );
    }

    fn parse(
        text: &str,
        include: &dyn Fn(&str) -> Vec<String>,
        hosts: &mut Vec<SshHostEntry>,
        seen: &mut HashSet<String>,
        depth: usize,
    ) {
        // Indexes into `hosts` the current Host block applies to; None while
        // inside a Match block (or before any Host line: global defaults).
        let mut current: Option<Vec<usize>> = None;
        for raw_line in split_newlines(text) {
            let Some((keyword, arguments)) = Self::split(raw_line) else { continue };
            match keyword.as_str() {
                "host" => {
                    let mut indexes = Vec::new();
                    for alias in &arguments {
                        if Self::is_concrete_alias(alias) && seen.insert(alias.clone()) {
                            hosts.push(SshHostEntry::new(alias.clone(), None, None, None));
                            indexes.push(hosts.len() - 1);
                        }
                    }
                    current = Some(indexes);
                }
                "match" => current = None,
                "include" => {
                    // ssh splices the included files right here; host entries
                    // they declare are hosts too.
                    if depth >= 8 {
                        continue;
                    }
                    for argument in &arguments {
                        for included in include(argument) {
                            Self::parse(&included, include, hosts, seen, depth + 1);
                        }
                    }
                }
                "hostname" | "user" | "port" => {
                    // First value wins, as in ssh.
                    let (Some(indexes), Some(value)) = (&current, arguments.first()) else {
                        continue;
                    };
                    for &index in indexes {
                        let entry = &mut hosts[index];
                        match keyword.as_str() {
                            "hostname" if entry.host_name.is_none() => {
                                entry.host_name = Some(value.clone())
                            }
                            "user" if entry.user.is_none() => entry.user = Some(value.clone()),
                            "port" if entry.port.is_none() => entry.port = value.parse().ok(),
                            _ => {}
                        }
                    }
                }
                _ => continue,
            }
        }
    }

    /// Keyword (lowercased) and arguments of one config line, or None for a
    /// blank/comment line. Keywords are separated from values by whitespace
    /// or `=`; `"quoted values"` keep their spaces; `#` starts a comment
    /// outside quotes.
    pub fn split(line: &str) -> Option<(String, Vec<String>)> {
        let mut tokens: Vec<String> = Vec::new();
        let mut token = String::new();
        let mut in_quotes = false;
        let mut has_token = false;
        for character in line.chars() {
            if in_quotes {
                if character == '"' {
                    in_quotes = false;
                } else {
                    token.push(character);
                }
                continue;
            }
            match character {
                '"' => {
                    in_quotes = true;
                    has_token = true;
                }
                '#' => {
                    if has_token {
                        tokens.push(std::mem::take(&mut token));
                    }
                    return Self::finish(tokens);
                }
                ' ' | '\t' => {
                    if has_token {
                        tokens.push(std::mem::take(&mut token));
                        has_token = false;
                    }
                }
                '=' if (tokens.is_empty() && has_token) || (tokens.len() == 1 && !has_token) => {
                    // `Keyword=value` / `Keyword = value`: only the first `=`
                    // after the keyword separates; later ones are literal.
                    if has_token {
                        tokens.push(std::mem::take(&mut token));
                        has_token = false;
                    }
                }
                _ => {
                    token.push(character);
                    has_token = true;
                }
            }
        }
        if has_token {
            tokens.push(token);
        }
        Self::finish(tokens)
    }

    fn finish(tokens: Vec<String>) -> Option<(String, Vec<String>)> {
        let (first, rest) = tokens.split_first()?;
        Some((first.to_lowercase(), rest.to_vec()))
    }

    fn is_concrete_alias(alias: &str) -> bool {
        !alias.is_empty() && !alias.chars().any(|c| "*?!".contains(c))
    }

    /// Include paths: `~` expands, relative paths are under `~/.ssh`, and
    /// `*`/`?`/`[...]` globs expand component by component like OpenSSH's
    /// `glob(3)` (a leading `.` requires an explicit `.` in the pattern).
    pub fn expand_include(argument: &str) -> Vec<PathBuf> {
        let home = home_dir();
        let mut path = expand_tilde(argument);
        if !Path::new(&path).is_absolute() {
            path = home.join(".ssh").join(&path).to_string_lossy().into_owned();
        }
        let url = PathBuf::from(&path);
        if !Self::has_glob(&path) {
            return vec![url];
        }
        let mut candidates: Vec<PathBuf> = vec![PathBuf::new()];
        let components: Vec<std::path::Component<'_>> = url.components().collect();
        for (index, comp) in components.iter().enumerate() {
            let is_last = index + 1 == components.len();
            match comp {
                std::path::Component::Prefix(prefix) => {
                    for c in &mut candidates {
                        c.push(prefix.as_os_str());
                    }
                }
                std::path::Component::RootDir => {
                    for c in &mut candidates {
                        c.push(std::path::Component::RootDir.as_os_str());
                    }
                }
                std::path::Component::CurDir | std::path::Component::ParentDir => {
                    let mut next = Vec::new();
                    for dir in candidates {
                        let child = dir.join(comp.as_os_str());
                        if is_last {
                            if child.exists() {
                                next.push(child);
                            }
                        } else if child.is_dir() {
                            next.push(child);
                        }
                    }
                    candidates = next;
                }
                std::path::Component::Normal(part) => {
                    let pat = part.to_string_lossy();
                    let mut next = Vec::new();
                    if Self::has_glob(&pat) {
                        for dir in candidates {
                            let mut names: Vec<String> = std::fs::read_dir(&dir)
                                .map(|entries| {
                                    entries
                                        .flatten()
                                        .map(|e| e.file_name().to_string_lossy().into_owned())
                                        .collect()
                                })
                                .unwrap_or_default();
                            names.sort();
                            for name in names {
                                if name.starts_with('.') && !pat.starts_with('.') {
                                    continue;
                                }
                                if !Self::matches(&pat, &name) {
                                    continue;
                                }
                                let child = dir.join(&name);
                                if is_last || child.is_dir() {
                                    next.push(child);
                                }
                            }
                        }
                    } else {
                        for dir in candidates {
                            let child = dir.join(part);
                            if is_last {
                                if child.exists() {
                                    next.push(child);
                                }
                            } else if child.is_dir() {
                                next.push(child);
                            }
                        }
                    }
                    candidates = next;
                }
            }
            if candidates.is_empty() {
                break;
            }
        }
        candidates
    }

    fn has_glob(text: &str) -> bool {
        text.chars().any(|c| "*?[".contains(c))
    }

    /// `*` / `?` / `[...]` wildcard match matching POSIX `fnmatch` / `glob(3)`.
    pub fn matches(pattern: &str, name: &str) -> bool {
        let p: Vec<char> = pattern.chars().collect();
        let n: Vec<char> = name.chars().collect();
        let mut memo = vec![vec![None; n.len() + 1]; p.len() + 1];
        fn match_class(p: &[char], start: usize, ch: char) -> Option<(bool, usize)> {
            let mut k = start + 1;
            if k >= p.len() {
                return None;
            }
            let negated = p[k] == '!' || p[k] == '^';
            if negated {
                k += 1;
            }
            let first = k;
            let mut hit = false;
            while k < p.len() {
                if p[k] == ']' && k > first {
                    return Some((if negated { !hit } else { hit }, k + 1));
                }
                if k + 2 < p.len() && p[k + 1] == '-' && p[k + 2] != ']' {
                    if ch >= p[k] && ch <= p[k + 2] {
                        hit = true;
                    }
                    k += 3;
                } else {
                    if ch == p[k] {
                        hit = true;
                    }
                    k += 1;
                }
            }
            None
        }
        fn matches_at(p: &[char], n: &[char], memo: &mut [Vec<Option<bool>>], i: usize, j: usize) -> bool {
            if let Some(known) = memo[i][j] {
                return known;
            }
            let result = if i == p.len() {
                j == n.len()
            } else if p[i] == '*' {
                matches_at(p, n, memo, i + 1, j) || (j < n.len() && matches_at(p, n, memo, i, j + 1))
            } else if p[i] == '[' && j < n.len() {
                if let Some((matched, next_i)) = match_class(p, i, n[j]) {
                    matched && matches_at(p, n, memo, next_i, j + 1)
                } else {
                    n[j] == '[' && matches_at(p, n, memo, i + 1, j + 1)
                }
            } else {
                j < n.len() && (p[i] == '?' || p[i] == n[j]) && matches_at(p, n, memo, i + 1, j + 1)
            };
            memo[i][j] = Some(result);
            result
        }
        matches_at(&p, &n, &mut memo, 0, 0)
    }
}

/// `text` split on the same separators as Swift's `Character.isNewline`:
/// LF, CR, CRLF (one separator), VT, FF, NEL, LS, PS.
fn split_newlines(text: &str) -> Vec<&str> {
    let mut lines = Vec::new();
    let mut start = 0;
    let mut iter = text.char_indices().peekable();
    while let Some((i, c)) = iter.next() {
        let newline = matches!(c, '\n' | '\r' | '\u{0b}' | '\u{0c}' | '\u{85}' | '\u{2028}' | '\u{2029}');
        if !newline {
            continue;
        }
        let mut end = i + c.len_utf8();
        if c == '\r' && iter.peek().is_some_and(|(_, next)| *next == '\n') {
            iter.next();
            end += 1;
        }
        lines.push(&text[start..i]);
        start = end;
    }
    lines.push(&text[start..]);
    lines
}

// ─── SSHClient.swift ─────────────────────────────────────────────────────────

/// A saved device the user can open folders on — an `~/.ssh/config` alias
/// (ssh resolves HostName/User/Port/keys itself) or a manually entered host.
/// `id` carries the uppercase-hex UUID text Swift's `UUID` encodes, so a
/// `remote.json` written on macOS decodes identically.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SshConnection {
    pub id: String,
    /// Shown in pickers ("Mac mini").
    pub name: String,
    /// The ssh destination: a config alias or a host name / address.
    pub destination: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub port: Option<i64>,
    /// Private key for manually added hosts (config aliases carry their own).
    #[serde(rename = "identityFile", skip_serializing_if = "Option::is_none")]
    pub identity_file: Option<String>,
}

impl SshConnection {
    pub fn new(
        name: impl Into<String>,
        destination: impl Into<String>,
        user: Option<String>,
        port: Option<i64>,
        identity_file: Option<String>,
    ) -> Self {
        Self {
            id: uuid::Uuid::new_v4().to_string().to_uppercase(),
            name: name.into(),
            destination: destination.into(),
            user,
            port,
            identity_file,
        }
    }

    pub fn from_config_host(entry: &SshHostEntry) -> Self {
        Self::new(entry.alias.clone(), entry.alias.clone(), None, None, None)
    }

    /// Rejects values that ssh could read as options or that would not
    /// survive argv intact: no leading `-`, no whitespace or control
    /// characters, ports in range.
    pub fn validation_error(&self) -> Option<&'static str> {
        fn unsafe_value(value: &str) -> bool {
            value.starts_with('-')
                || value
                    .chars()
                    .any(|c| c.is_whitespace() || c.is_control())
        }
        if self.destination.is_empty() {
            return Some("Enter a host.");
        }
        if unsafe_value(&self.destination) {
            return Some("The host may not start with '-' or contain spaces.");
        }
        if let Some(user) = &self.user {
            if !user.is_empty() && (unsafe_value(user) || user.contains('@')) {
                return Some("The user name may not start with '-' or contain spaces or '@'.");
            }
        }
        if let Some(port) = self.port {
            if !(1..=65535).contains(&port) {
                return Some("The port must be between 1 and 65535.");
            }
        }
        if let Some(identity) = &self.identity_file {
            if identity.chars().any(|c| c.is_control()) {
                return Some("The key path contains control characters.");
            }
        }
        None
    }

    /// ssh options this connection adds before the destination.
    fn connection_arguments(&self) -> Vec<String> {
        let mut arguments: Vec<String> = Vec::new();
        if let Some(user) = &self.user {
            if !user.is_empty() {
                arguments.extend(["-l".to_string(), user.clone()]);
            }
        }
        if let Some(port) = self.port {
            arguments.extend(["-p".to_string(), port.to_string()]);
        }
        if let Some(identity) = &self.identity_file {
            if !identity.is_empty() {
                arguments.extend([
                    "-i".to_string(),
                    expand_tilde(identity),
                    "-o".to_string(),
                    "IdentitiesOnly=yes".to_string(),
                ]);
            }
        }
        arguments
    }
}

/// `NSString.expandingTildeInPath`: `~`/`~/x` resolve to the user's home
/// (`%USERPROFILE%` on Windows), `~name` to that user's home — Unix only,
/// and unchanged when the name is unknown.
fn expand_tilde(path: &str) -> String {
    if path == "~" {
        return home_dir().to_string_lossy().into_owned();
    }
    if let Some(rest) = path.strip_prefix("~/") {
        return home_dir().join(rest).to_string_lossy().into_owned();
    }
    #[cfg(windows)]
    if let Some(rest) = path.strip_prefix("~\\") {
        return home_dir().join(rest).to_string_lossy().into_owned();
    }
    #[cfg(unix)]
    if path.starts_with('~') {
        let (name, rest) = match path[1..].find('/') {
            Some(slash) => (&path[1..1 + slash], &path[1 + slash..]),
            None => (&path[1..], ""),
        };
        if !name.is_empty() {
            if let Ok(name_c) = std::ffi::CString::new(name) {
                let pw = unsafe { libc::getpwnam(name_c.as_ptr()) };
                if !pw.is_null() {
                    let dir = unsafe { std::ffi::CStr::from_ptr((*pw).pw_dir) }
                        .to_string_lossy()
                        .into_owned();
                    return format!("{dir}{rest}");
                }
            }
        }
    }
    path.to_string()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SshError {
    /// ssh itself failed (exit 255): unreachable, auth, host key…
    Connection(String),
    /// The remote command failed.
    Remote { status: i32, message: String },
    InvalidConnection(String),
    Cancelled,
}

impl std::fmt::Display for SshError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Connection(message) => write!(f, "Could not connect over SSH: {message}"),
            Self::Remote { status, message } => {
                if message.is_empty() {
                    write!(f, "The remote command failed (exit {status}).")
                } else {
                    f.write_str(message)
                }
            }
            Self::InvalidConnection(message) => f.write_str(message),
            Self::Cancelled => f.write_str("Cancelled."),
        }
    }
}
impl std::error::Error for SshError {}

pub struct SshCommandResult {
    pub status: i32,
    pub standard_output: Vec<u8>,
    pub standard_error: Vec<u8>,
}

impl SshCommandResult {
    pub fn stdout_text(&self) -> String {
        String::from_utf8_lossy(&self.standard_output).into_owned()
    }
    pub fn stderr_text(&self) -> String {
        String::from_utf8_lossy(&self.standard_error).into_owned()
    }
}

/// Writing to a pipe whose reader exited raises SIGPIPE, which would kill
/// the app; ignore it so the write fails with EPIPE instead. Windows has
/// no SIGPIPE — a closed pipe is already a plain write error there.
#[cfg(unix)]
fn ignore_sigpipe() {
    static ONCE: OnceLock<()> = OnceLock::new();
    ONCE.get_or_init(|| unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_IGN);
    });
}

#[cfg(windows)]
fn ignore_sigpipe() {}

/// Exit code for a finished child, mapping a Unix signal to `128 + signal`.
#[cfg(unix)]
fn exit_code(status: std::process::ExitStatus) -> i32 {
    status.code().unwrap_or_else(|| {
        use std::os::unix::process::ExitStatusExt;
        status.signal().map(|signal| 128 + signal).unwrap_or(1)
    })
}

/// A Windows process always reports an exit code, even when killed.
#[cfg(windows)]
fn exit_code(status: std::process::ExitStatus) -> i32 {
    status.code().unwrap_or(1)
}

/// The ssh client binary: `/usr/bin/ssh` on Unix; on Windows the bundled
/// OpenSSH client under %SystemRoot%, else `ssh.exe` resolved on PATH.
#[cfg(unix)]
fn default_ssh_executable() -> PathBuf {
    PathBuf::from("/usr/bin/ssh")
}

/// R15W-08: resolves a trusted absolute Windows OpenSSH executable path,
/// checking `%SystemRoot%\System32\OpenSSH\ssh.exe`, trusted installed
/// locations, and absolute `PATH` directories (excluding CWD/relative entries).
#[cfg(any(windows, test))]
fn resolve_trusted_windows_ssh_in(
    system_root: Option<&str>,
    program_files: Option<&str>,
    path_env: Option<&str>,
) -> PathBuf {
    let root = system_root
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.contains(['%', '"', '\r', '\n', '\0']))
        .unwrap_or(r"C:\Windows");
    let bundled = Path::new(root)
        .join("System32")
        .join("OpenSSH")
        .join("ssh.exe");
    if bundled.is_file() {
        return bundled;
    }
    if let Some(pf) = program_files
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.contains(['%', '"', '\r', '\n', '\0']))
    {
        for rel in [r"OpenSSH\ssh.exe", r"Git\usr\bin\ssh.exe"] {
            let candidate = Path::new(pf).join(rel);
            if candidate.is_file() {
                return candidate;
            }
        }
    }
    if let Some(paths) = path_env {
        for dir in std::env::split_paths(paths) {
            // Never search relative or empty PATH entries (which resolve CWD).
            let raw = dir.to_string_lossy();
            let is_abs_win = raw.starts_with(r"\\")
                || (raw.as_bytes().len() >= 3
                    && raw.as_bytes()[0].is_ascii_alphabetic()
                    && raw.as_bytes()[1] == b':'
                    && matches!(raw.as_bytes()[2], b'\\' | b'/'));
            if !dir.is_absolute() && !is_abs_win {
                continue;
            }
            let candidate = dir.join("ssh.exe");
            if candidate.is_file() {
                return candidate;
            }
        }
    }
    bundled
}

/// Trusted absolute Windows OpenSSH path for interactive `cmd.exe` / PowerShell
/// commands (R15W-08), never falling back to a bare `ssh` name.
fn trusted_windows_ssh_executable() -> String {
    #[cfg(windows)]
    {
        resolve_trusted_windows_ssh_in(
            std::env::var("SystemRoot").ok().as_deref(),
            std::env::var("ProgramFiles").ok().as_deref(),
            std::env::var("PATH").ok().as_deref(),
        )
        .to_string_lossy()
        .into_owned()
    }
    #[cfg(not(windows))]
    {
        let root = std::env::var("SystemRoot")
            .ok()
            .filter(|s| {
                let t = s.trim();
                t.as_bytes().len() >= 2
                    && t.as_bytes()[0].is_ascii_alphabetic()
                    && t.as_bytes()[1] == b':'
                    && !t.contains(['%', '"', '\r', '\n', '\0'])
            })
            .unwrap_or_else(|| r"C:\Windows".to_string());
        format!(r"{}\System32\OpenSSH\ssh.exe", root.trim_end_matches('\\'))
    }
}

#[cfg(windows)]
fn default_ssh_executable() -> PathBuf {
    resolve_trusted_windows_ssh_in(
        std::env::var("SystemRoot").ok().as_deref(),
        std::env::var("ProgramFiles").ok().as_deref(),
        std::env::var("PATH").ok().as_deref(),
    )
}

/// `pitex` is a GUI-subsystem app on Windows — a console child spawned
/// without `CREATE_NO_WINDOW` pops a console window per call (every ssh
/// invocation would). The child still gets a hidden console, so
/// `ssh -tt` keeps working. No-op elsewhere.
fn hide_console_window(command: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    #[cfg(not(windows))]
    let _ = command;
}

/// `ProcessPipe.run`: input, stdout and stderr are pumped on separate
/// threads so a large transfer can never deadlock on a full pipe.
fn run_process(
    executable: &Path,
    arguments: &[String],
    input: Option<&[u8]>,
    output_file: Option<&Path>,
) -> Result<SshCommandResult, SshError> {
    ignore_sigpipe();
    let mut command = Command::new(executable);
    command.args(arguments);
    command.stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() });
    let mut output_handle = None;
    if let Some(file) = output_file {
        let handle = std::fs::File::create(file)
            .map_err(|_| SshError::Remote {
                status: -1,
                message: format!("Cannot write {}.", file.display()),
            })?;
        command.stdout(Stdio::from(handle.try_clone().map_err(|_| SshError::Remote {
            status: -1,
            message: format!("Cannot write {}.", file.display()),
        })?));
        output_handle = Some(handle);
    } else {
        command.stdout(Stdio::piped());
    }
    command.stderr(Stdio::piped());
    hide_console_window(&mut command);
    let mut child = command.spawn().map_err(|_| {
        SshError::Connection(format!("{} could not be started.", executable.display()))
    })?;
    let stdin = child.stdin.take();
    let input_writer = stdin.map(|mut pipe| {
        let bytes = input.map(|b| b.to_vec());
        std::thread::spawn(move || {
            use std::io::Write;
            if let Some(bytes) = bytes {
                let _ = pipe.write_all(&bytes);
            }
            // Dropping the pipe closes stdin.
        })
    });
    let stdout_reader = child.stdout.take().map(|mut pipe| {
        std::thread::spawn(move || {
            let mut data = Vec::new();
            let _ = pipe.read_to_end(&mut data);
            data
        })
    });
    let stderr_reader = child.stderr.take().map(|mut pipe| {
        std::thread::spawn(move || {
            let mut data = Vec::new();
            let _ = pipe.read_to_end(&mut data);
            data
        })
    });
    let status = child.wait().map(exit_code).unwrap_or(1);
    if let Some(writer) = input_writer {
        let _ = writer.join();
    }
    let output = stdout_reader.map(|r| r.join().unwrap_or_default()).unwrap_or_default();
    let error = stderr_reader.map(|r| r.join().unwrap_or_default()).unwrap_or_default();
    drop(output_handle);
    Ok(SshCommandResult {
        status,
        standard_output: output,
        standard_error: error,
    })
}

/// Cancellation for `SshClient::stream` (builds): cancelling kills the ssh
/// process — with `-tt` the remote command then gets SIGHUP.
pub struct CancelScope {
    cancelled: AtomicBool,
    child: Mutex<Option<Arc<Mutex<Child>>>>,
}

impl CancelScope {
    pub fn new() -> Self {
        Self {
            cancelled: AtomicBool::new(false),
            child: Mutex::new(None),
        }
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        if let Some(child) = lock(&self.child).as_ref() {
            if let Ok(mut process) = child.lock() {
                let _ = process.kill();
            }
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }
}

impl Default for CancelScope {
    fn default() -> Self {
        Self::new()
    }
}

/// Runs scripts on one connection through the system `ssh`. Every call is
/// non-interactive (`BatchMode`: key/agent auth only, never a password or
/// host-key prompt that would hang the app), keeps strict host key
/// checking, and reuses one multiplexed connection per host — ControlMaster
/// on Unix, persistent sessions (`with_sessions`) where ssh has none.
///
/// Scripts always run as `/bin/sh -c SCRIPT pitex ARGS…` on the remote:
/// paths travel as positional parameters, never spliced into shell text,
/// whatever the user's login shell is.
#[derive(Debug, Clone)]
pub struct SshClient {
    pub connection: SshConnection,
    pub ssh_executable: PathBuf,
    /// Directory for ControlMaster sockets (None disables multiplexing).
    pub control_directory: Option<PathBuf>,
    /// Extra `-o`/`-i` arguments (tests point at a private sshd).
    pub extra_arguments: Vec<String>,
    sessions: Option<Arc<session::Sessions>>,
}

impl SshClient {
    pub fn new(connection: SshConnection) -> Self {
        Self {
            connection,
            ssh_executable: default_ssh_executable(),
            control_directory: Self::default_control_directory(),
            extra_arguments: Vec::new(),
            sessions: None,
        }
    }

    /// Runs this client's commands and builds over persistent sessions
    /// shared by its clones, instead of one ssh login each.
    pub fn with_sessions(mut self) -> Self {
        self.sessions = Some(Arc::default());
        self
    }

    /// A workspace opened this client's project: its sessions stay logged
    /// in between commands until every holder has released them.
    pub fn hold_sessions(&self) {
        if let Some(sessions) = &self.sessions {
            sessions.hold();
        }
    }

    /// A workspace closed the project. After the last holder, idle sessions
    /// log out and ones still running a command log out when it ends.
    pub fn release_sessions(&self) {
        if let Some(sessions) = &self.sessions {
            sessions.release();
        }
    }

    /// `$XDG_RUNTIME_DIR/<temp-prefix>-ssh`, or `/tmp/<temp-prefix>-ssh-<uid>` when it is
    /// unset (`TMPDIR`/`std::env::temp_dir` can be long, and a socket path
    /// is the directory + `/` + the 40-hex `%C` + ssh's 17-character
    /// temporary suffix under a 104-byte cap).
    #[cfg(unix)]
    pub fn default_control_directory() -> Option<PathBuf> {
        let prefix = identity::current().temp_prefix;
        if let Ok(runtime) = std::env::var("XDG_RUNTIME_DIR") {
            if !runtime.is_empty() {
                return Some(PathBuf::from(runtime).join(format!("{prefix}-ssh")));
            }
        }
        Some(PathBuf::from(format!("/tmp/{prefix}-ssh-{}", unsafe {
            libc::getuid()
        })))
    }

    /// Win32-OpenSSH has no ControlMaster multiplexing.
    #[cfg(windows)]
    pub fn default_control_directory() -> Option<PathBuf> {
        None
    }

    /// `directory` when multiplexing through it is safe: short enough for
    /// the socket path, and a real directory owned by this user with no
    /// group or other access — in shared /tmp anything else could let
    /// another user plant a control socket. Created on first use; None
    /// means plain connections.
    #[cfg(unix)]
    pub fn usable_control_directory(directory: &Path) -> Option<PathBuf> {
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::MetadataExt;
        if directory.as_os_str().as_bytes().len() + 1 + 40 + 17 >= 104 {
            return None;
        }
        if std::fs::symlink_metadata(directory).is_err() {
            use std::os::unix::fs::DirBuilderExt;
            // No intermediate directories: a planted parent fails the checks.
            if std::fs::DirBuilder::new()
                .mode(0o700)
                .create(directory)
                .is_err()
            {
                return None;
            }
        }
        // symlink_metadata describes a symlink itself, not its target.
        let metadata = std::fs::symlink_metadata(directory).ok()?;
        if !metadata.is_dir() || metadata.uid() != unsafe { libc::getuid() } {
            return None;
        }
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o077 != 0 {
            return None;
        }
        Some(directory.to_path_buf())
    }

    /// Full ssh argv for `script` with positional `arguments`.
    pub fn arguments(
        &self,
        script: &str,
        arguments: &[String],
        tty: bool,
    ) -> Result<Vec<String>, SshError> {
        if let Some(problem) = self.connection.validation_error() {
            return Err(SshError::InvalidConnection(problem.to_string()));
        }
        let mut argv = vec![
            "-o".to_string(),
            "BatchMode=yes".to_string(),
            "-o".to_string(),
            "ConnectTimeout=15".to_string(),
            "-o".to_string(),
            "ServerAliveInterval=15".to_string(),
            // A config `RemoteCommand` makes ssh refuse any command line.
            "-o".to_string(),
            "RemoteCommand=none".to_string(),
        ];
        // Win32-OpenSSH has no ControlMaster multiplexing — every call is
        // its own connection there.
        #[cfg(unix)]
        if let Some(control_directory) = &self.control_directory {
            if let Some(directory) = Self::usable_control_directory(control_directory) {
                argv.extend([
                    "-o".to_string(),
                    "ControlMaster=auto".to_string(),
                    "-o".to_string(),
                    format!("ControlPath={}/%C", directory.display()),
                    "-o".to_string(),
                    "ControlPersist=300".to_string(),
                ]);
            }
        }
        argv.push(if tty { "-tt" } else { "-T" }.to_string());
        argv.extend(self.extra_arguments.iter().cloned());
        argv.extend(self.connection.connection_arguments());
        argv.extend(["--".to_string(), self.connection.destination.clone(), Self::remote_command(script, arguments)]);
        Ok(argv)
    }

    /// The remote login shell parses this one string; everything inside
    /// is single-quoted, so only /bin/sh interprets the script.
    fn remote_command(script: &str, arguments: &[String]) -> String {
        ["/bin/sh", "-c", script, "pitex"]
            .into_iter()
            .chain(arguments.iter().map(String::as_str))
            .map(Self::quote)
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// POSIX single-quoting: `'` → `'\''`.
    pub fn quote(value: &str) -> String {
        format!("'{}'", value.replace('\'', "'\\''"))
    }

    /// Runs `script` to completion; `input` is written to its stdin, and
    /// stdout goes to `output_file` instead of memory when given (tar
    /// streams can be large).
    pub fn run(
        &self,
        script: &str,
        arguments: &[String],
        input: Option<&[u8]>,
        output_file: Option<&Path>,
    ) -> Result<SshCommandResult, SshError> {
        let session = self.sessions.as_ref().and_then(|sessions| {
            sessions.run(self, &Self::remote_command(script, arguments), input, output_file, None)
        });
        let result = match session {
            Some(result) => result?,
            None => {
                let argv = self.arguments(script, arguments, false)?;
                run_process(&self.ssh_executable, &argv, input, output_file)?
            }
        };
        if result.status == 255 {
            return Err(SshError::Connection(
                Self::reason(&result.stderr_text())
                    .unwrap_or_else(|| "ssh exited with status 255".to_string()),
            ));
        }
        Ok(result)
    }

    /// Like `run`, but a non-zero exit is an error carrying stderr.
    pub fn run_checked(
        &self,
        script: &str,
        arguments: &[String],
        input: Option<&[u8]>,
        output_file: Option<&Path>,
    ) -> Result<SshCommandResult, SshError> {
        let result = self.run(script, arguments, input, output_file)?;
        if result.status != 0 {
            return Err(SshError::Remote {
                status: result.status,
                message: Self::reason(&result.stderr_text()).unwrap_or_default(),
            });
        }
        Ok(result)
    }

    /// `git args` on the device in `dir`, through the same login-shell
    /// runner remote builds use so the device user's PATH and git config
    /// apply. `GIT_TERMINAL_PROMPT=0` and a batch-mode `GIT_SSH_COMMAND`
    /// make a fetch/pull/push that would prompt for credentials fail with
    /// git's message instead of hanging the pane.
    pub fn run_git(&self, dir: &str, args: &[String]) -> Result<SshCommandResult, SshError> {
        self.run_after_login(dir, GIT_EXEC, args)
    }

    /// `git rev-parse --show-toplevel` in `dir`, then status and show-ref
    /// in that root, in one ssh call (`remote_scripts::git_state`):
    /// `[rev-parse]` when it fails or the script never ran, else all three.
    /// git speaks English here, so "not a git repository" can be told from
    /// the other failures; porcelain status and show-ref are never translated.
    pub fn read_git_state(&self, dir: &str) -> Result<Vec<SshCommandResult>, SshError> {
        let script = format!("LC_ALL=C; export LC_ALL; {}", remote_scripts::git_state());
        let result = self.run_after_login(dir, &script, &[])?;
        // Exit 127 with no frames: no such folder, or mktemp failed.
        if result.standard_output.is_empty() && result.status != 0 {
            return Ok(vec![result]);
        }
        match remote_scripts::parse_git_state(&result.standard_output) {
            Some(frames) if frames.len() == 3 || (frames.len() == 1 && frames[0].status != 0) => Ok(frames),
            _ => Err(SshError::Remote {
                status: result.status,
                message: format!("{} sent unreadable Git output.", self.connection.name),
            }),
        }
    }

    /// Streams stdout/stderr chunks as they arrive (builds). With `tty`,
    /// the remote runs under a pseudo-terminal so it gets SIGHUP when the
    /// local ssh is terminated — cancelling a build stops it remotely too.
    pub fn stream(
        &self,
        script: &str,
        arguments: &[String],
        tty: bool,
        cancel: &CancelScope,
        output: &mut dyn FnMut(&[u8], bool),
    ) -> Result<i32, SshError> {
        ignore_sigpipe();
        if let Some(sessions) = &self.sessions {
            let command = Self::remote_command(script, arguments);
            if tty {
                if let Some(result) = sessions.stream(self, &command, cancel, output) {
                    return result;
                }
            } else {
                // Short setup scripts: their output arrives whole.
                match sessions.run(self, &command, None, None, Some(cancel)) {
                    Some(Ok(result)) => {
                        output(&result.standard_output, false);
                        output(&result.standard_error, true);
                        return if cancel.is_cancelled() { Err(SshError::Cancelled) } else { Ok(result.status) };
                    }
                    Some(Err(SshError::Cancelled)) => return Err(SshError::Cancelled),
                    // A one-shot ssh that cannot connect prints why and exits 255.
                    Some(Err(error)) => {
                        output(format!("{error}\n").as_bytes(), true);
                        return if cancel.is_cancelled() { Err(SshError::Cancelled) } else { Ok(255) };
                    }
                    None => {}
                }
            }
        }
        let argv = self.arguments(script, arguments, tty)?;
        let mut command = Command::new(&self.ssh_executable);
        command
            .args(&argv)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        hide_console_window(&mut command);
        let child = {
            let mut slot = lock(&cancel.child);
            if cancel.is_cancelled() {
                return Err(SshError::Cancelled);
            }
            let spawned = command.spawn().map_err(|_| {
                SshError::Connection(format!("{} could not be started.", self.ssh_executable.display()))
            })?;
            *slot = Some(Arc::new(Mutex::new(spawned)));
            slot.as_ref().expect("stored").clone()
        };
        let (tx, rx) = std::sync::mpsc::channel::<(Vec<u8>, bool)>();
        let mut readers = Vec::new();
        {
            let mut owned = lock(&child);
            let mut pipes: Vec<(Box<dyn Read + Send>, bool)> = Vec::new();
            if let Some(pipe) = owned.stdout.take() {
                pipes.push((Box::new(pipe), false));
            }
            if let Some(pipe) = owned.stderr.take() {
                pipes.push((Box::new(pipe), true));
            }
            for (mut pipe, is_error) in pipes {
                let tx = tx.clone();
                readers.push(std::thread::spawn(move || {
                    let mut buffer = [0u8; 8192];
                    loop {
                        match pipe.read(&mut buffer) {
                            Ok(0) | Err(_) => break,
                            Ok(count) => {
                                if tx.send((buffer[..count].to_vec(), is_error)).is_err() {
                                    break;
                                }
                            }
                        }
                    }
                }));
            }
        }
        drop(tx);
        for (data, is_error) in rx {
            output(&data, is_error);
        }
        for reader in readers {
            let _ = reader.join();
        }
        let status = lock(&child).wait().map(exit_code).unwrap_or(1);
        *lock(&cancel.child) = None;
        if cancel.is_cancelled() {
            return Err(SshError::Cancelled);
        }
        Ok(status)
    }

    /// Verifies the connection end to end; returns the remote home path.
    pub fn check(&self) -> Result<String, SshError> {
        let result = self.run_checked("cd && pwd -P", &[], None, None)?;
        Ok(result.stdout_text().trim().to_string())
    }

    /// Lists `path` on the remote; empty or `~` means the home directory,
    /// `~/x` is relative to it. The path is taken as is: a folder name may
    /// start or end with a space (R9L-13); the caller trims typed text.
    pub fn list_directory(&self, path: &str) -> Result<RemoteDirectoryListing, SshError> {
        let mut target = path.to_string();
        if target == "~" {
            target.clear();
        } else if let Some(rest) = target.strip_prefix("~/") {
            target = rest.to_string();
        }
        let result = self.run(&remote_scripts::list_directory(), &[target], None, None)?;
        if result.status != 0 {
            return Err(SshError::Remote {
                status: result.status,
                message: format!(
                    "{path} is not a readable folder on {}.",
                    self.connection.name
                ),
            });
        }
        RemoteDirectoryListing::parse(&result.stdout_text()).ok_or_else(|| SshError::Remote {
            status: result.status,
            message: format!("{path} is not a readable folder on {}.", self.connection.name),
        })
    }

    /// The login-shell path of `tool` on the remote, or None.
    pub fn which(&self, tool: &str) -> Result<Option<String>, SshError> {
        let result = self.run_after_login(".", r#"command -v "$1""#, &[tool.to_string()])?;
        let path = result.stdout_text().trim().to_string();
        if result.status == 0 && !path.is_empty() {
            Ok(path.lines().last().map(|line| line.to_string()))
        } else {
            Ok(None)
        }
    }

    /// Runs sh `script` with `args` in `dir` through the login shell. Its
    /// stdout is what the script printed: anything the device's login
    /// profile printed comes before `LOGIN_READY` and is dropped.
    fn run_after_login(&self, dir: &str, script: &str, args: &[String]) -> Result<SshCommandResult, SshError> {
        let mut arguments = vec![
            dir.to_string(),
            "/bin/sh".to_string(),
            "-c".to_string(),
            format!(r#"printf '%s\n' "$0"; {script}"#),
            LOGIN_READY.to_string(),
        ];
        arguments.extend(args.iter().cloned());
        let mut result = self.run(&remote_scripts::login_exec(), &arguments, None, None)?;
        let ready = format!("{LOGIN_READY}\n");
        result.standard_output = match result.standard_output.windows(ready.len()).position(|w| w == ready.as_bytes()) {
            Some(at) => result.standard_output.split_off(at + ready.len()),
            // The script never ran.
            None => Vec::new(),
        };
        Ok(result)
    }

    /// Why a command failed, from its stderr: the last line, after any login
    /// banner or warning box ssh printed (R12M-33). GNU and BSD tar close
    /// with a summary that names no reason.
    fn reason(text: &str) -> Option<String> {
        split_newlines(text)
            .into_iter()
            .rev()
            .map(|line| line.trim().to_string())
            .find(|line| !line.is_empty() && !(line.starts_with("tar: ") && line.contains("previous errors")))
    }
}

/// The line `SshClient::run_after_login` prints once the profile has run.
const LOGIN_READY: &str = "pitex-login-ready-6b0f2c";

/// git with its argv in `$@`, never prompting. The ssh command is the one
/// git itself would pick (`GIT_SSH_COMMAND`, `core.sshCommand`, `GIT_SSH`,
/// then `ssh`) with BatchMode added; git's own shell expands `$GIT_SSH`.
/// `plink` spells that option `-batch`, and a "simple" ssh takes none.
/// The text is the Swift `RemoteScripts.gitExec`.
const GIT_EXEC: &str = r#"c=${GIT_SSH_COMMAND:-$(git config core.sshCommand)}; w=${c%% -*}; [ -n "$c" ] || [ -z "$GIT_SSH" ] || { c='"$GIT_SSH"'; w=$GIT_SSH; }; v=${GIT_SSH_VARIANT:-$(git config ssh.variant)}; case $v in ''|auto) v=${w##*/} ;; esac; case $v in plink|plink[\"\']) o=' -batch'; export GIT_SSH_VARIANT=plink ;; simple) o= ;; *) o=' -o BatchMode=yes' ;; esac; export GIT_TERMINAL_PROMPT=0 GIT_SSH_COMMAND="${c:-ssh}$o"; exec git "$@""#;

/// Lexical POSIX normalization for device paths git reports
/// (`rev-parse --show-toplevel`, `remote_root`): collapses `//`, resolves
/// `.` and `..`, strips the trailing `/`. git always emits `/`-separated
/// paths; the remote filesystem is never touched.
fn normalize_git_device_path(path: &str) -> String {
    let absolute = path.starts_with('/');
    let mut out: Vec<&str> = Vec::new();
    for component in path.split('/') {
        match component {
            "" | "." => continue,
            ".." => {
                out.pop();
            }
            _ => out.push(component),
        }
    }
    if absolute {
        format!("/{}", out.join("/"))
    } else {
        out.join("/")
    }
}

// ─── RemoteSync.swift ────────────────────────────────────────────────────────

/// A folder on a remote device, as opened through "Open via SSH".
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RemoteProject {
    pub connection: SshConnection,
    /// Absolute, symlink-resolved remote path (`pwd -P`).
    #[serde(rename = "remoteRoot")]
    pub remote_root: String,
}

impl RemoteProject {
    pub fn new(connection: SshConnection, remote_root: impl Into<String>) -> Self {
        Self {
            connection,
            remote_root: remote_root.into(),
        }
    }

    pub fn folder_name(&self) -> String {
        let name = last_path_component(&self.remote_root);
        if name.is_empty() || name == "/" {
            "root".to_string()
        } else {
            name
        }
    }
}

/// `NSString.lastPathComponent`: trailing slashes are stripped first;
/// "/" yields "/", "" yields "".
fn last_path_component(path: &str) -> String {
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() {
        return if path.starts_with('/') {
            "/".to_string()
        } else {
            String::new()
        };
    }
    trimmed.rsplit('/').next().unwrap_or_default().to_string()
}

/// The local working copy of a remote folder. Pitex edits, previews and
/// indexes this directory like any local project; `RemoteSync` keeps it
/// and the remote folder in step. Layout under the store — the project
/// sits alone under `project/`, so no folder name can collide with the
/// bookkeeping beside it:
///
/// ```text
/// <store>/<slug>/remote.json              — which device/folder this mirrors
/// <store>/<slug>/manifest.json            — content hashes at the last sync
/// <store>/<slug>/replaced-outputs.json    — local rollback and device hashes
/// <store>/<slug>/remote-stats.json        — device stat → hash, to skip rehashing
/// <store>/<slug>/work/                    — transfer staging
/// <store>/<slug>/project/<folder name>/   — the project root the editor opens
///                                           (a name Windows can hold there)
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RemoteMirror {
    pub directory: PathBuf,
    pub project: RemoteProject,
}

impl RemoteMirror {
    pub fn root(&self) -> PathBuf {
        let parent = self.directory.join("project");
        let name = self.project.folder_name();
        #[cfg(windows)]
        {
            // R12W-15: Windows makes `Smith et al.` as `Smith et al`. A
            // folder an earlier version could make under the device's own
            // name (`a\b`) stays in use; `canonicalize` gives a verbatim
            // path, which Windows looks up without that trimming. A name
            // that is a path out of here (`\Users`) never was a mirror.
            let safe = RemoteSyncRules::local_folder_name(&name);
            let held = || {
                Path::new(&name).components().all(|part| matches!(part, Component::Normal(_)))
                    && std::fs::canonicalize(&parent).is_ok_and(|real| real.join(&name).is_dir())
            };
            if safe != name && !held() {
                return parent.join(safe);
            }
        }
        parent.join(name)
    }

    /// Reverse of `RemoteSync::remote_path` for git output: the device
    /// path `toplevel`/`path` (a repo root from `rev-parse --show-toplevel`
    /// plus a repo-relative porcelain path) mapped into this mirror —
    /// `mirror.root / relative(toplevel + "/" + path, from: remote_root)`.
    /// `None` when the repo extends above `remote_root` (the opened
    /// project is a subfolder of the repo) and the change points outside
    /// the mirror — the file still lists in the pane but has no local
    /// copy to open.
    pub fn local_path(&self, toplevel: &str, path: &str) -> Option<PathBuf> {
        let remote = normalize_git_device_path(&self.project.remote_root);
        let remote = remote.trim_end_matches('/');
        let toplevel = normalize_git_device_path(toplevel);
        let joined = normalize_git_device_path(&format!(
            "{}/{}",
            toplevel.trim_end_matches('/'),
            path
        ));
        // Component-boundary check — a plain `strip_prefix` would let
        // `/repo-other/…` pass for remote_root `/repo`.
        let relative = match joined.strip_prefix(remote) {
            Some("") => return None,
            Some(rest) if rest.starts_with('/') => &rest[1..],
            _ => return None,
        };
        if !RemoteSyncRules::is_safe_relative_path(relative) {
            return None;
        }
        #[cfg(windows)]
        if !RemoteSyncRules::is_supported_local_path(relative) {
            return None;
        }
        let mut out = self.root();
        for component in relative.split('/') {
            out.push(component);
        }
        Some(out)
    }

    pub fn metadata_path(&self) -> PathBuf {
        self.directory.join("remote.json")
    }
    pub fn manifest_path(&self) -> PathBuf {
        self.directory.join("manifest.json")
    }
    pub fn remote_stats_path(&self) -> PathBuf {
        self.directory.join("remote-stats.json")
    }
    fn replaced_outputs_path(&self) -> PathBuf {
        self.directory.join("replaced-outputs.json")
    }
    fn device_dirs_path(&self) -> PathBuf {
        self.directory.join("device-dirs.json")
    }
    pub fn work_dir(&self) -> PathBuf {
        self.directory.join("work")
    }
    pub fn staging_dir(&self) -> PathBuf {
        self.work_dir().join("staging")
    }

    /// `~/.local/share/<xdg-dir>/Remote` on Unix; on Windows
    /// `%LOCALAPPDATA%\<xdg-dir>\Remote` — mirrors stay machine-local, never
    /// roaming.
    pub fn default_store() -> PathBuf {
        #[cfg(windows)]
        let base = dirs::data_local_dir()
            .unwrap_or_else(|| home_dir().join("AppData").join("Local"));
        #[cfg(not(windows))]
        let base = dirs::data_dir().unwrap_or_else(|| home_dir().join(".local/share"));
        base.join(identity::current().xdg_dir_name).join("Remote")
    }

    /// The mirror for `project`, created (with its metadata) on first use.
    pub fn prepare(project: RemoteProject, store: &Path) -> Result<RemoteMirror, SshError> {
        let key = [
            project.connection.destination.clone(),
            project.connection.user.clone().unwrap_or_default(),
            (project.connection.port.unwrap_or(22)).to_string(),
            project.remote_root.clone(),
        ]
        .join("\u{0}");
        let digest = sha256_hex(key.as_bytes())[..12].to_string();
        let mut slug = format!(
            "{}-{}-{digest}",
            Self::sanitized(&project.connection.name),
            Self::sanitized(&project.folder_name())
        );
        if RemoteSyncRules::is_reserved_windows_name(&slug) {
            slug.insert(0, '_');
        }
        let mirror = RemoteMirror {
            directory: store.join(slug),
            project,
        };
        std::fs::create_dir_all(mirror.root()).map_err(|e| SshError::Remote {
            status: -1,
            message: e.to_string(),
        })?;
        write_atomic(&mirror.metadata_path(), &serde_json::to_vec(&mirror.project).map_err(
            |e| SshError::Remote {
                status: -1,
                message: e.to_string(),
            },
        )?)?;
        Ok(mirror)
    }

    /// The mirror containing `url`, if `url` lies inside one — how a recent
    /// or re-opened path is recognized as a remote project.
    pub fn containing(url: &Path, store: &Path) -> Option<RemoteMirror> {
        let store_path = resolved(store);
        let path = resolved(url);
        let rest = path.strip_prefix(&store_path).ok()?;
        if rest.as_os_str().is_empty() {
            return None;
        }
        let slug = rest.components().next()?;
        let directory = store_path.join(slug.as_os_str());
        let data = std::fs::read(directory.join("remote.json")).ok()?;
        let project: RemoteProject = serde_json::from_slice(&data).ok()?;
        let mirror = RemoteMirror {
            directory,
            project,
        };
        let root = mirror.root();
        if path != root && !path.starts_with(&root) {
            return None;
        }
        Some(mirror)
    }

    fn sanitized(text: &str) -> String {
        let mapped: String = text
            .chars()
            .map(|c| {
                if c.is_alphanumeric() || c == '.' || c == '_' || c == '-' {
                    c
                } else {
                    '-'
                }
            })
            .collect();
        mapped.chars().take(40).collect()
    }
}

/// `.atomic` writes: a sibling temp file renamed over the destination.
fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), SshError> {
    let temporary = path.with_extension("tmp");
    let written = std::fs::write(&temporary, bytes).and_then(|()| std::fs::rename(&temporary, path));
    if let Err(error) = written {
        let _ = std::fs::remove_file(&temporary);
        return Err(SshError::Remote {
            status: -1,
            message: error.to_string(),
        });
    }
    Ok(())
}

/// `standardizedFileURL`: `..`/`.` resolved textually (no filesystem touch).
fn standardize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// `resolvingSymlinksInPath().standardizedFileURL`: canonicalize what
/// exists, append and standardize whatever does not.
fn resolved(path: &Path) -> PathBuf {
    if let Ok(canonical) = std::fs::canonicalize(path) {
        return deverbatim(canonical);
    }
    let mut prefix = path.to_path_buf();
    let mut rest: Vec<std::ffi::OsString> = Vec::new();
    loop {
        if let Ok(canonical) = std::fs::canonicalize(&prefix) {
            let mut out = deverbatim(canonical);
            for component in rest.iter().rev() {
                out.push(component);
            }
            return standardize(&out);
        }
        match prefix.file_name() {
            Some(name) => {
                rest.push(name.to_os_string());
                prefix.pop();
            }
            None => return standardize(path),
        }
    }
}

/// Windows `canonicalize` yields verbatim `\\?\C:\…` paths; re-express
/// plain disk paths without the verbatim prefix so a canonical path
/// compares equal to the same path spelled lexically. `\\?\UNC\…` shares
/// are kept verbatim — they have no plain spelling. (The shell's
/// `deverbatim` in model.rs does the same for its own paths.)
#[cfg(windows)]
fn deverbatim(path: PathBuf) -> PathBuf {
    if let Some(Component::Prefix(prefix)) = path.components().next() {
        if let std::path::Prefix::VerbatimDisk(letter) = prefix.kind() {
            let mut out = PathBuf::from(format!("{}:", letter as char));
            out.extend(path.components().skip(1));
            return out;
        }
    }
    path
}

#[cfg(not(windows))]
fn deverbatim(path: PathBuf) -> PathBuf {
    path
}

/// Which files are mirrored, applied identically on both sides: VCS and
/// dependency trees, macOS litter, Pitex's own atomic-save temp files and
/// anything ≥ 50 MB stay out.
pub enum RemoteSyncRules {}

impl RemoteSyncRules {
    pub const MAXIMUM_FILE_SIZE: u64 = 50 * 1024 * 1024;

    /// Sorted once for the find(1) prune expression (Swift sorts a Set).
    pub fn pruned_names() -> &'static [&'static str] {
        &[
            ".DS_Store",
            ".Trash",
            ".git",
            ".hg",
            ".pitex-live",
            ".svn",
            ".venv",
            "__pycache__",
            "node_modules",
            "venv",
        ]
    }

    pub fn is_excluded(name: &str) -> bool {
        Self::pruned_names().contains(&name)
            || name.starts_with(".pitex-upload.")
            || (name.starts_with('.') && name.contains(".texspark-") && name.ends_with(".tmp"))
            || (name.starts_with(".pitex-") && name.ends_with(".tmp"))
    }

    /// True when any `/`-separated component of `path` is excluded — a
    /// fetched `.pitex-live/…` output lives in the mirror yet must never
    /// enter ordinary pull/push planning (manifest or conflicts).
    pub fn is_excluded_path(path: &str) -> bool {
        path.split('/').any(Self::is_excluded)
    }

    /// A relative path from the remote is only ever used inside the mirror:
    /// no absolute paths, `..`, empty or control-character components.
    pub fn is_safe_relative_path(path: &str) -> bool {
        if path.is_empty() || path.starts_with('/') {
            return false;
        }
        path.split('/').all(|component| {
            !component.is_empty()
                && component != "."
                && component != ".."
                && !component.chars().any(|c| c.is_control())
        })
    }

    /// Windows-only: a path the local filesystem can actually hold — every
    /// component clear of reserved device names (the part before any
    /// extension counts, so `aux.tex` is still AUX), trailing dots/spaces
    /// and `< > : " | ? * \`. A remote file failing this is a per-file
    /// failure, never a write under a mangled name. `\` is a separator on
    /// Windows, so a device name holding one (`..\..\Desktop\x`) would
    /// leave the mirror (R9W-01). Unix accepts all of these, so no
    /// file is refused there; `spellings` alone asks everywhere.
    pub fn is_supported_local_path(path: &str) -> bool {
        path.split('/').all(Self::is_supported_local_component)
    }

    /// R12W-15: a device folder's name as Windows can hold it. The device's
    /// own path stays in `remote_root`, and the mirror directory's digest of
    /// it keeps two such folders apart.
    #[cfg(any(windows, test))]
    fn local_folder_name(name: &str) -> String {
        let mapped: String =
            name.chars().map(|c| if c < ' ' || "<>:\"|?*\\".contains(c) { '-' } else { c }).collect();
        match mapped.trim_end_matches(['.', ' ']) {
            "" => "root".to_string(),
            safe if Self::is_supported_local_component(safe) => safe.to_string(),
            reserved => format!("_{reserved}"),
        }
    }

    fn is_supported_local_component(name: &str) -> bool {
        if name.ends_with('.') || name.ends_with(' ') {
            return false;
        }
        if name.chars().any(|c| "<>:\"|?*\\".contains(c)) {
            return false;
        }
        !Self::is_reserved_windows_name(name)
    }

    pub fn is_reserved_windows_name(name: &str) -> bool {
        let stem = name.split('.').next().unwrap_or(name).trim_end_matches(' ').to_ascii_uppercase();
        matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
            || stem.strip_prefix("COM").or_else(|| stem.strip_prefix("LPT")).is_some_and(|n| {
                matches!(n, "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³")
            })
    }

    /// Windows-only: groups of distinct paths that fold to the same local
    /// file under the filesystem's case-insensitivity — `Main.tex` and
    /// `main.tex` cannot both exist in the mirror, so writing one would
    /// clobber the other. Each group is sorted; groups are sorted too.
    /// R9W-12: paths under folders that differ only in case (`Sub/a.tex`,
    /// `sub/b.tex`) land in one local folder too, so they clash as a group.
    pub fn case_clashing_groups<'a>(paths: impl Iterator<Item = &'a String>) -> Vec<Vec<String>> {
        let paths: Vec<&String> = paths.collect();
        let mut folder_spellings: HashMap<String, HashSet<&str>> = HashMap::new();
        for path in &paths {
            for (end, _) in path.match_indices('/') {
                folder_spellings.entry(fold_case_bmp(&path[..end])).or_default().insert(&path[..end]);
            }
        }
        // R10W-05: a file `Data` beside a folder `data/` clashes too (the
        // same spelling is a type change, not a clash).
        let file_folders: HashSet<String> = paths
            .iter()
            .map(|path| fold_case_bmp(path))
            .zip(&paths)
            .filter(|(fold, path)| folder_spellings.get(fold).is_some_and(|spellings| !spellings.contains(path.as_str())))
            .map(|(fold, _)| fold)
            .collect();
        let mut by_fold: HashMap<String, HashSet<&String>> = HashMap::new();
        for path in paths {
            let fold = fold_case_bmp(path);
            let clashing_folder = path
                .match_indices('/')
                .map(|(end, _)| fold_case_bmp(&path[..end]))
                .chain(file_folders.contains(&fold).then(|| fold.clone()))
                .find(|folder| {
                    folder_spellings.get(folder).is_some_and(|spellings| spellings.len() > 1) || file_folders.contains(folder)
                });
            let key = match clashing_folder {
                Some(folder) => format!("{folder}/"),
                None => fold,
            };
            by_fold.entry(key).or_default().insert(path);
        }
        let mut groups: Vec<Vec<String>> = by_fold
            .into_values()
            .filter(|group| group.len() > 1)
            .map(|group| {
                let mut group: Vec<String> = group.into_iter().cloned().collect();
                group.sort();
                group
            })
            .collect();
        groups.sort();
        groups
    }
}

/// 1-to-1 simple BMP uppercase folding, matching NTFS `$UpCase` / Win32
/// `CompareStringOrdinal`: multi-character Unicode expansions (`ß` -> `SS`,
/// `ﬁ` -> `FI`, ...), non-BMP codepoints, and NTFS-distinct BMP exceptions
/// (`µ` U+00B5, `ı` U+0131, `ſ` U+017F, `ͅ` U+0345, `ι` U+1FBE) stay unchanged,
/// while 1-to-1 BMP mappings (`ς`/`σ` -> `Σ`, `ü` -> `Ü`, `a` -> `A`) fold.
pub(crate) fn fold_case_bmp(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if c as u32 <= 0xFFFF
            && !matches!(c, '\u{00B5}' | '\u{0131}' | '\u{017F}' | '\u{0345}' | '\u{1FBE}')
        {
            let mut up = c.to_uppercase();
            if let (Some(first), None) = (up.next(), up.next()) {
                if first as u32 <= 0xFFFF {
                    out.push(first);
                    continue;
                }
            }
        }
        out.push(c);
    }
    out
}

/// Every file of `paths` and every folder above one, by case-folded name.
/// A folder ends in `/`, so a file never lends its spelling to a folder.
/// `None`: two spellings share the name.
fn spellings<'a>(paths: impl Iterator<Item = &'a String>) -> HashMap<String, Option<&'a str>> {
    let mut known: HashMap<String, Option<&str>> = HashMap::new();
    for path in paths {
        let relative = path.trim_end_matches('/');
        if !RemoteSyncRules::is_safe_relative_path(relative) || !RemoteSyncRules::is_supported_local_path(relative) {
            continue;
        }
        for end in path.match_indices('/').map(|(slash, _)| slash + 1).chain([path.len()]) {
            let name = &path[..end];
            let spelled = known.entry(fold_case_bmp(name)).or_insert(Some(name));
            if *spelled != Some(name) {
                *spelled = None;
            }
        }
    }
    known
}

/// `path` as `known` spells it and the folders above it, verifying each
/// respelling aliases the same local entry via `same_entry`.
fn respelled_with(
    path: &str,
    known: &HashMap<String, Option<&str>>,
    same_entry: impl Fn(&str, &str) -> bool,
) -> String {
    let mut spelled = String::new();
    for part in path.split_inclusive('/') {
        spelled.push_str(part);
        let Some(Some(name)) = known.get(&fold_case_bmp(&spelled)) else { continue };
        if *name == spelled {
            continue;
        }
        // Unicode case conversion proposes candidates. Only the filesystem
        // can say whether two spellings address the same local entry.
        if !same_entry(spelled.trim_end_matches('/'), name.trim_end_matches('/')) {
            return path.to_string();
        }
        spelled = name.to_string();
    }
    spelled
}

/// `path` as `known` spells it and the folders above it.
#[cfg(any(windows, test))]
fn respelled(root: &Path, path: &str, known: &HashMap<String, Option<&str>>) -> String {
    respelled_with(path, known, |old, new| {
        is_same_file(&join_relative(root, old), &join_relative(root, new))
    })
}

/// True when `a` and `b` share a case-folded prefix component that resolves to
/// the same entry on `root` (e.g. `Main.tex` vs `main.tex` on case-insensitive
/// NTFS, or `Data` vs `data/x.tex`). False on case-sensitive directories or
/// when neither path exists.
#[cfg(any(windows, test))]
fn paths_alias_on_disk(root: &Path, a: &str, b: &str) -> bool {
    let a = a.trim_end_matches('/');
    let b = b.trim_end_matches('/');
    let mut pa = String::new();
    let mut pb = String::new();
    for (ca, cb) in a.split('/').zip(b.split('/')) {
        if !pa.is_empty() {
            pa.push('/');
            pb.push('/');
        }
        pa.push_str(ca);
        pb.push_str(cb);
        if pa != pb
            && fold_case_bmp(&pa) == fold_case_bmp(&pb)
            && is_same_file(&join_relative(root, &pa), &join_relative(root, &pb))
        {
            return true;
        }
    }
    false
}

/// Case-clashing groups for Windows pull: distinct device paths that fold
/// together always clash, while a manifest-only or conflict-only key only
/// clashes with a device key when the two actually alias on `root`.
/// R15W-05: group device members independently via `case_clashing_groups` so a
/// remote directory `"sub/"` and its own children `"sub/a.tex"` do not count
/// as a device-side collision.
#[cfg(any(windows, test))]
fn clashing_groups_for_pull<'a>(
    root: &Path,
    device_names: &[String],
    manifest_keys: impl Iterator<Item = &'a String>,
    conflict_keys: impl Iterator<Item = &'a String>,
) -> Vec<Vec<String>> {
    let device_set: HashSet<&str> = device_names.iter().map(String::as_str).collect();
    let mut all: Vec<String> = device_names.to_vec();
    for extra in manifest_keys.chain(conflict_keys) {
        if !device_set.contains(extra.as_str()) {
            all.push(extra.clone());
        }
    }
    RemoteSyncRules::case_clashing_groups(all.iter())
        .into_iter()
        .filter_map(|group| {
            let (device_members, extra_members): (Vec<String>, Vec<String>) = group
                .iter()
                .cloned()
                .partition(|p| device_set.contains(p.as_str()));
            if device_members.is_empty() {
                return None;
            }
            if !RemoteSyncRules::case_clashing_groups(device_members.iter()).is_empty() {
                return Some(group);
            }
            let aliased_extras: Vec<String> = extra_members
                .into_iter()
                .filter(|extra| {
                    device_members
                        .iter()
                        .any(|dev| paths_alias_on_disk(root, extra, dev))
                })
                .collect();
            if aliased_extras.is_empty() {
                return None;
            }
            let mut filtered: Vec<String> = device_members
                .into_iter()
                .filter(|dev| {
                    aliased_extras
                        .iter()
                        .any(|extra| paths_alias_on_disk(root, extra, dev))
                })
                .collect();
            filtered.extend(aliased_extras);
            filtered.sort();
            filtered.dedup();
            (filtered.len() > 1).then_some(filtered)
        })
        .collect()
}

/// R15W-18: shared Windows predicate matching `path` or any ancestor prefix
/// against `clashing` under BMP case folding so third spellings (`MAIN.TEX`,
/// `SUB/c.tex`) cannot bypass save validation or upload selection.
#[cfg(any(windows, test))]
fn is_clashing_path(clashing: &HashSet<String>, path: &str) -> bool {
    if clashing.is_empty() {
        return false;
    }
    let trimmed = path.trim_end_matches('/');
    let folded: HashSet<String> = clashing
        .iter()
        .map(|entry| fold_case_bmp(entry.trim_end_matches('/')))
        .collect();
    if folded.contains(&fold_case_bmp(trimmed)) {
        return true;
    }
    trimmed
        .match_indices('/')
        .any(|(end, _)| folded.contains(&fold_case_bmp(&trimmed[..end])))
}

/// R9W-12: the mirror folder on disk may be spelled `Sub` while the
/// manifest knows `sub/b.tex`; on a case-insensitive filesystem that is the
/// same folder, so its files keep the manifest's spelling instead of
/// uploading as new ones beside it.
#[cfg(any(windows, test))]
fn manifest_spelling<V>(root: &Path, local: HashMap<String, V>, manifest: &HashMap<String, String>) -> HashMap<String, V> {
    manifest_spelling_with(local, manifest, |old, new| {
        is_same_file(&join_relative(root, old), &join_relative(root, new))
    })
}

#[cfg(any(windows, test))]
fn manifest_spelling_with<V>(
    local: HashMap<String, V>,
    manifest: &HashMap<String, String>,
    same_entry: impl Fn(&str, &str) -> bool,
) -> HashMap<String, V> {
    let known = spellings(manifest.keys());
    local
        .into_iter()
        .map(|(path, hash)| {
            if manifest.contains_key(&path) {
                (path, hash)
            } else {
                (respelled_with(&path, &known, &same_entry), hash)
            }
        })
        .collect()
}

/// R10W-04: a case-only rename on the device (manifest `Main.tex`, device
/// `main.tex`) is the same file in a case-insensitive mirror. The manifest,
/// the conflicts and `local` take the device's spelling (`known`), so the
/// pair is not a clash and later device edits arrive. An edit here stays an
/// edit: the device still has to hold the manifest's bytes to take it.
#[cfg(any(windows, test))]
fn adopt_case_renames(
    root: &Path,
    remote: &HashMap<String, String>,
    known: &HashMap<String, Option<&str>>,
    manifest: &mut HashMap<String, String>,
    conflicts: &mut HashMap<String, RemoteFileState>,
    local: &mut HashMap<String, String>,
) {
    adopt_case_renames_with(
        remote,
        known,
        manifest,
        conflicts,
        local,
        |old, new| is_same_file(&join_relative(root, old), &join_relative(root, new)),
    );
}

#[cfg(any(windows, test))]
fn adopt_case_renames_with(
    remote: &HashMap<String, String>,
    known: &HashMap<String, Option<&str>>,
    manifest: &mut HashMap<String, String>,
    conflicts: &mut HashMap<String, RemoteFileState>,
    local: &mut HashMap<String, String>,
    same_entry: impl Fn(&str, &str) -> bool,
) {
    let renamed: Vec<(String, String)> = manifest
        .keys()
        .filter(|old| !remote.contains_key(*old))
        .map(|old| (old.clone(), respelled_with(old, known, &same_entry)))
        .collect();
    for (old, new) in renamed {
        if manifest.contains_key(&new) {
            continue;
        }
        if let Some(hash) = manifest.remove(&old) {
            manifest.insert(new.clone(), hash);
        }
        if let Some(state) = conflicts.remove(&old) {
            conflicts.insert(new.clone(), state);
        }
        if let Some(hash) = local.remove(&old) {
            local.insert(new, hash);
        }
    }
}

/// R12W-07: gives the files and folders below `root` the device's spelling,
/// where only the case differs: a build, the Trash and an upload name the
/// device's entry by the name it has here. Returns the renamed entries (the
/// mirror path before and after, the inside of a folder before the folder)
/// and entries left in place because of a collision or a filesystem error.
#[cfg(any(windows, test))]
fn take_device_case(root: &Path, known: &HashMap<String, Option<&str>>) -> (Vec<(String, String)>, Vec<String>) {
    let mut renamed = Vec::new();
    let mut held = Vec::new();
    let mut folders = vec![(root.to_path_buf(), String::new())];
    while let Some((folder, prefix)) = folders.pop() {
        let entries = std::fs::read_dir(&folder).and_then(|dir| dir.collect::<std::io::Result<Vec<_>>>());
        let entries = match entries {
            Ok(entries) => entries,
            Err(error) => {
                held.push(format!("{}: {error}", folder.display()));
                continue;
            }
        };
        // Plan the whole folder before moving anything. Two local names
        // can have the same uppercase fold but different identities.
        let names: HashSet<_> = entries.iter().map(|entry| entry.file_name()).collect();
        let mut moves = HashMap::new();
        for entry in &entries {
            let Ok(name) = entry.file_name().into_string() else { continue };
            if RemoteSyncRules::is_excluded(&name) {
                continue;
            }
            let url = entry.path();
            let meta = match std::fs::symlink_metadata(&url) {
                Ok(meta) => meta,
                Err(error) => {
                    held.push(format!("{prefix}{name}: {error}"));
                    continue;
                }
            };
            if is_reparse_point(&meta) || (!meta.is_file() && !meta.is_dir()) {
                continue;
            }
            let slash = if meta.is_dir() { "/" } else { "" };
            let old = format!("{prefix}{name}{slash}");
            let new = known.get(&fold_case_bmp(&old)).copied().flatten();
            let leaf = new.and_then(|path| path.trim_end_matches('/').rsplit('/').next());
            if let (Some(new), Some(leaf)) = (new, leaf.filter(|leaf| *leaf != name)) {
                // An exact entry owns this name. Other local drafts stay put.
                if names.contains(std::ffi::OsStr::new(leaf)) {
                    continue;
                }
                let to = folder.join(leaf);
                // On Windows, skip entries that do not alias `to` BEFORE inserting
                // into `moves` so unrelated siblings never poison a real rename.
                if cfg!(windows) && !is_same_file(&url, &to) {
                    if meta.is_dir() {
                        folders.push((url, old));
                    }
                    continue;
                }
                moves
                    .entry(new)
                    .and_modify(|plan| *plan = None)
                    .or_insert(Some((url, to, old, meta.is_dir())));
            } else if meta.is_dir() {
                folders.push((url, old));
            }
        }
        for (new, source) in moves {
            let destination = new.trim_end_matches('/');
            let Some((url, to, old, is_dir)) = source else {
                held.push(destination.to_owned());
                continue;
            };
            match rename_case(&url, &to) {
                Ok(()) => {
                    renamed.push((old.trim_end_matches('/').to_string(), destination.to_string()));
                    if is_dir {
                        folders.push((to, old));
                    }
                }
                Err(error) => held.push(format!("{destination}: {error}")),
            }
        }
    }
    renamed.sort_by(|a, b| b.cmp(a));
    held.sort();
    held.dedup();
    (renamed, held)
}

/// R10W-03: the manifest's spelling of one path, as `manifest_spelling`.
#[cfg(any(windows, test))]
fn manifest_key(root: &Path, path: &str, manifest: &HashMap<String, String>) -> String {
    if manifest.contains_key(path) {
        return path.to_string();
    }
    respelled(root, path, &spellings(manifest.keys()))
}

/// Pure pull decisions over three hash maps (path → SHA-256): the remote
/// folder, the manifest (both sides at the last sync) and the local mirror.
/// Push needs no plan here: the device decides per file at the moment of
/// replacement (`RemoteScripts.commitUpload`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PullPlan {
    /// Remote changed, local untouched → download.
    pub download: Vec<String>,
    /// Both sides already equal → record in the manifest only.
    pub adopt: HashMap<String, String>,
    /// Missing from the remote listing, local untouched → delete locally
    /// once the device confirms the file is really gone.
    pub delete: Vec<String>,
    /// Changed on both sides → keep local, report.
    pub conflicts: Vec<String>,
}

pub enum SyncPlanner {}

impl SyncPlanner {
    pub fn pull(
        remote: &HashMap<String, String>,
        manifest: &HashMap<String, String>,
        local: &HashMap<String, String>,
    ) -> PullPlan {
        let mut plan = PullPlan::default();
        for (path, remote_hash) in remote {
            let base = manifest.get(path);
            let mine = local.get(path);
            if Some(remote_hash) == base {
                if mine.is_none() {
                    plan.download.push(path.clone());
                }
                continue;
            }
            if mine == Some(remote_hash) {
                plan.adopt.insert(path.clone(), remote_hash.clone());
            } else if mine == base {
                // Untouched locally (or absent both locally and in the
                // manifest: a brand-new remote file).
                plan.download.push(path.clone());
            } else {
                plan.conflicts.push(path.clone());
            }
        }
        for (path, base) in manifest {
            if remote.contains_key(path) {
                continue;
            }
            match local.get(path) {
                None => plan.delete.push(path.clone()),
                Some(mine) if mine == base => plan.delete.push(path.clone()),
                _ => plan.conflicts.push(path.clone()),
            }
        }
        plan.download.sort();
        plan.delete.sort();
        plan.conflicts.sort();
        plan
    }
}

const ROLLBACK_RECOVERY_MARKER: &str = "Recover the original at ";

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SyncReport {
    pub downloaded: Vec<String>,
    pub uploaded: Vec<String>,
    pub deleted: Vec<String>,
    /// Every path of this mirror currently changed on both sides (not just
    /// those found by this operation).
    pub conflicts: Vec<String>,
    /// Paths that could not be updated or whose transfer did not settle in
    /// this sync (partial-sync diagnostics).
    pub failed: Vec<String>,
    /// Entries of the local copy whose name took the case the device uses
    /// (Windows), before and after; the inside of a folder before the folder.
    pub renamed: Vec<(String, String)>,
    /// Names held back by collisions or filesystem errors.
    /// They are in `failed` too, and the next pull tries again.
    pub held: Vec<String>,
    /// R15W-06: case-rename double failures whose original bytes are stranded
    /// in a temporary recovery path. Also listed in `failed` for partial-sync
    /// diagnostics, but excluded from automatic watcher retries.
    pub rollback_recovery: Vec<String>,
}

impl SyncReport {
    pub fn changed_locally(&self) -> bool {
        !self.downloaded.is_empty() || !self.deleted.is_empty() || !self.renamed.is_empty()
    }

    pub fn is_partial(&self) -> bool {
        !self.failed.is_empty()
    }

    /// True when this report carries a stranded case-rename recovery path
    /// that must be surfaced immediately and never auto-retried by watchers.
    pub fn has_rollback_recovery(&self) -> bool {
        !self.rollback_recovery.is_empty()
            || self
                .held
                .iter()
                .chain(&self.failed)
                .any(|entry| entry.contains(ROLLBACK_RECOVERY_MARKER))
    }

    /// True when held entries are eligible for an automatic unwatched retry.
    pub fn has_retryable_held(&self) -> bool {
        !self.held.is_empty() && !self.has_rollback_recovery()
    }
}

/// What the device holds at a path, as `RemoteScripts.probe` reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteFileState {
    File(String),
    /// Confirmed absent: the nearest existing ancestor is a searchable
    /// directory.
    Absent,
    /// Exists but cannot be hashed (unreadable, a directory, a symlink) or
    /// its absence cannot be confirmed.
    Unavailable,
}

/// One remote directory listing for the folder browser.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteDirectoryListing {
    pub path: String,
    pub folders: Vec<String>,
    pub files: Vec<String>,
}

/// Finder-ish ordering for the browser: case-insensitive first pass with a
/// numeric run comparison, so `file2` precedes `file10`.
fn localized_standard_compare(a: &str, b: &str) -> std::cmp::Ordering {
    let mut ac = a.chars().peekable();
    let mut bc = b.chars().peekable();
    loop {
        match (ac.peek().copied(), bc.peek().copied()) {
            (None, None) => return std::cmp::Ordering::Equal,
            (None, Some(_)) => return std::cmp::Ordering::Less,
            (Some(_), None) => return std::cmp::Ordering::Greater,
            (Some(x), Some(y)) => {
                if x.is_ascii_digit() && y.is_ascii_digit() {
                    let take_digits = |it: &mut std::iter::Peekable<std::str::Chars>| -> u64 {
                        let mut value: u64 = 0;
                        while let Some(d) = it.peek().and_then(|c| c.to_digit(10)) {
                            it.next();
                            value = value.saturating_mul(10).saturating_add(d as u64);
                        }
                        value
                    };
                    let order = take_digits(&mut ac).cmp(&take_digits(&mut bc));
                    if order != std::cmp::Ordering::Equal {
                        return order;
                    }
                } else {
                    let order = x.to_lowercase().cmp(y.to_lowercase());
                    if order != std::cmp::Ordering::Equal {
                        return order;
                    }
                    ac.next();
                    bc.next();
                }
            }
        }
    }
}

impl RemoteDirectoryListing {
    pub fn parse(output: &str) -> Option<RemoteDirectoryListing> {
        let mut lines = output.split('\n');
        let path = lines.next()?;
        if !path.starts_with('/') {
            return None;
        }
        let mut folders = Vec::new();
        let mut files = Vec::new();
        for line in lines {
            if line.chars().count() <= 2 {
                continue;
            }
            if let Some(name) = line.strip_prefix("D/") {
                folders.push(name.to_string());
            } else if let Some(name) = line.strip_prefix("F/") {
                files.push(name.to_string());
            }
        }
        folders.sort_by(|a, b| localized_standard_compare(a, b));
        files.sort_by(|a, b| localized_standard_compare(a, b));
        Some(RemoteDirectoryListing {
            path: path.to_string(),
            folders,
            files,
        })
    }
}

/// The POSIX sh scripts run on the remote. Single-line so a csh/tcsh login
/// shell can pass them through; every path arrives as a positional
/// parameter (`$1`…) or on stdin, never as script text. Byte-identical to
/// Swift `RemoteScripts` — the golden fixtures under
/// `Fixtures/expected/remote-scripts/` enforce that on both platforms.
pub mod remote_scripts {
    use super::{RemoteSyncRules, SshClient};
    use std::collections::HashMap;

    const HASH_COMMAND: &str =
        "if command -v sha256sum >/dev/null 2>&1; then h=sha256sum; else h='shasum -a 256'; fi";

    fn prune() -> String {
        let mut names: Vec<String> = RemoteSyncRules::pruned_names()
            .iter()
            .map(|name| format!("-name {}", SshClient::quote(name)))
            .collect();
        names.push("-name '.*.texspark-*.tmp'".to_string());
        names.push("-name '.pitex-*.tmp'".to_string());
        names.push("-name '.pitex-upload.*'".to_string());
        format!("\\( {} \\) -prune", names.join(" -o "))
    }

    /// `a PATH` checks PATH's parent components top-down: 0 = all real,
    /// searchable directories; 2 = one is missing below real ones (so PATH
    /// is absent); 1 = a symlink, non-directory or unsearchable directory
    /// is in the way — nothing about PATH can be concluded or written.
    const ANCESTRY: &str = r#"a() { q=.; z=$1; while :; do case $z in */*) q=$q/${z%%/*}; z=${z#*/} ;; *) return 0 ;; esac; if [ -L "$q" ]; then return 1; elif [ -d "$q" ]; then [ -x "$q" ] || return 1; elif [ -e "$q" ]; then return 1; else return 2; fi; done; }"#;
    pub(super) const ANCESTRY_FN: &str = ANCESTRY;
    pub(super) const HASH_COMMAND_FN: &str = HASH_COMMAND;
    pub(super) fn prune_expr() -> String {
        prune()
    }
    pub(super) const TRASH_TARGET_FN: &str = r#"trash_one() { if command -v gio >/dev/null 2>&1; then gio trash -- "$1"; elif command -v trash-put >/dev/null 2>&1; then trash-put -- "$1"; elif [ "$(uname -s 2>/dev/null)" = "Darwin" ] && command -v osascript >/dev/null 2>&1; then osascript -e 'on run argv' -e 'tell application "Finder" to delete POSIX file (item 1 of argv)' -e 'end run' -- "$(pwd)/$1" >/dev/null; else return 127; fi; }"#;

    /// Creates build output directories (the live `.pitex-live` tree) on
    /// the device: `$1` is the remote root, the rest are relative
    /// directories to `mkdir -p`, each printed as `D/path` once real. `a`
    /// proves every existing ancestor is a real, searchable directory and
    /// `[ -L ]` catches a redirected leaf — an output root or child
    /// symlink, even one pointing inside the project, refuses with
    /// `R/path` and exit 1 so the caller aborts before the compiler
    /// writes a byte. A missing ancestor (exit 2) is what `mkdir -p`
    /// fills in. A real `.pitex-live` gets a `.gitignore` of `*` (never
    /// through a symlink), so the device's Git does not list live output.
    pub fn make_directories() -> String {
        format!(
            "cd -- \"$1\" || exit 3; shift; {ANCESTRY}; for p in \"$@\"; do case $p in ''|..|../*|*/../*|*/..|/*|./*|*/./*|*/.|.) printf 'R/%s\\n' \"$p\"; exit 1 ;; esac; a \"$p\" || [ $? = 2 ] || {{ printf 'R/%s\\n' \"$p\"; exit 1; }}; [ -L \"$p\" ] && {{ printf 'R/%s\\n' \"$p\"; exit 1; }}; mkdir -p -- \"$p\" 2>/dev/null || {{ printf 'R/%s\\n' \"$p\"; exit 1; }}; printf 'D/%s\\n' \"$p\"; done; [ -d .pitex-live ] && [ ! -L .pitex-live ] && [ ! -e .pitex-live/.gitignore ] && [ ! -L .pitex-live/.gitignore ] && printf '*\\n' > .pitex-live/.gitignore 2>/dev/null; :"
        )
    }

    /// Print the device clock, select GNU or BSD stat, and find mirrored files.
    /// A missing file is only a deletion candidate until `probe` checks it.
    fn find_files() -> String {
        format!(
            "cd -- \"$1\" || exit 3; date +%s; if stat -c %s . >/dev/null 2>&1; then o=-c; m='%s %Y %Z %i %n'; else o=-f; m='%z %m %c %i %N'; fi; n=$(printf '\\nx'); n=${{n%x}}; find . {} -o -path \"*$n*\" -o -type f -size -{}c",
            prune(),
            RemoteSyncRules::MAXIMUM_FILE_SIZE
        )
    }

    /// The device clock (`date +%s`), then `size mtime ctime inode ./path`
    /// for every mirrored file under $1 (GNU/busybox `stat -c`, else BSD
    /// `stat -f`; `/dev/null` keeps an empty tree from failing). Names
    /// holding a newline are left out. A file missing here is only a
    /// deletion candidate (`probe` decides).
    pub fn stat_tree() -> String {
        format!("{} -print0 | xargs -0 stat \"$o\" \"$m\" /dev/null", find_files())
    }

    /// A single traversal reports both directories and files. With `-exec ... +`
    /// `find` propagates a failed `stat` as well as its own traversal errors.
    pub(super) fn stat_tree_with_dirs() -> String {
        format!(
            "{} -exec stat \"$o\" \"$m\" {{}} + -o -type d ! -path . -exec printf 'D/%s\\n' {{}} +",
            find_files(),
        )
    }

    /// `hash  ./path` for each newline-separated `./path` on stdin that is
    /// still a file: one deleted since `stat_tree`, or a non-UTF-8 name that
    /// came back lossy, is left out rather than failing the pull.
    pub fn hash_paths() -> String {
        format!("cd -- \"$1\" || exit 3; {HASH_COMMAND}; while IFS= read -r p; do [ -f \"$p\" ] && printf '%s\\n' \"$p\"; done | tr '\\n' '\\0' | xargs -0 $h")
    }

    /// Like `hash_paths()`, but skips regular files the SSH user cannot read
    /// so a single unreadable file does not fail `sha256sum` for the whole pull.
    pub(super) fn hash_readable_paths() -> String {
        format!("cd -- \"$1\" || exit 3; {HASH_COMMAND}; while IFS= read -r p; do [ -f \"$p\" ] && [ -r \"$p\" ] && printf '%s\\n' \"$p\"; done | tr '\\n' '\\0' | xargs -0 $h")
    }

    /// `D` when $2 is a real directory below real directories, then
    /// `./path` for every entry under it that is not a directory (files of
    /// any size, links, pipes), excluded names left out.
    pub fn folder_entries() -> String {
        format!(
            "cd -- \"$1\" || exit 3; {ANCESTRY}; p=$2; a \"$p\" && [ -d \"$p\" ] && [ ! -L \"$p\" ] || exit 0; echo D; find \"./$p\" {} -o ! -type d -print",
            prune()
        )
    }

    /// For each newline-separated relative path on stdin: `H<hash>/path`,
    /// `A/path` (confirmed absent) or `E/path` (not a plain file below real
    /// directories, unreadable, or absence not confirmable).
    pub fn probe() -> String {
        format!("cd -- \"$1\" || exit 3; {HASH_COMMAND}; {ANCESTRY}; while IFS= read -r p; do a \"$p\"; v=$?; if [ $v = 2 ]; then printf 'A/%s\\n' \"$p\"; elif [ $v = 1 ] || [ -L \"$p\" ] || [ -d \"$p\" ]; then printf 'E/%s\\n' \"$p\"; elif [ -e \"$p\" ]; then if c=$($h < \"$p\"); then printf 'H%s/%s\\n' \"${{c%% *}}\" \"$p\"; else printf 'E/%s\\n' \"$p\"; fi; else printf 'A/%s\\n' \"$p\"; fi; done")
    }

    /// Like `probe()`, but only opens regular files (`[ -f "$p" ]`) so a
    /// named pipe (FIFO), socket, or device node reports `E/` without blocking.
    pub(super) fn probe_regular_files() -> String {
        format!("cd -- \"$1\" || exit 3; {HASH_COMMAND}; {ANCESTRY}; while IFS= read -r p; do a \"$p\"; v=$?; if [ $v = 2 ]; then printf 'A/%s\\n' \"$p\"; elif [ $v = 1 ] || [ -L \"$p\" ] || [ -d \"$p\" ]; then printf 'E/%s\\n' \"$p\"; elif [ -f \"$p\" ]; then if c=$($h < \"$p\"); then printf 'H%s/%s\\n' \"${{c%% *}}\" \"$p\"; else printf 'E/%s\\n' \"$p\"; fi; elif [ -e \"$p\" ]; then printf 'E/%s\\n' \"$p\"; else printf 'A/%s\\n' \"$p\"; fi; done")
    }

    /// Commits an upload: the archive on stdin holds `expect` (lines of
    /// `BASE NEW path`, `-` = absent) and `data/<path>`. Prints per path
    /// `U/` (placed), `S/` (already NEW), `C/` (conflict), `E/` (not
    /// placeable) or `L/` (a hard link was refused in a writable folder —
    /// no hard links there, or no space/quota — so it cannot be done
    /// safely). The live path is never missing or partially written:
    ///
    /// - the archive is unpacked into a private directory first, so nothing
    ///   changes until it arrived complete;
    /// - a lock directory (owner PID inside; stale once that process is
    ///   gone) serializes Pitex clients;
    /// - `a` must find only real directories above the path;
    /// - an existing file gets a backup hard link and is hashed; it is
    ///   replaced by one rename(2), only if it is still BASE and still that
    ///   same file. A write into the old file during that instant survives
    ///   as `<path>.pitex-conflict-<pid>`;
    /// - a new file is published complete by link(2), which never replaces
    ///   anything that appeared meanwhile (a directory that appeared is
    ///   caught by the `-ef` check and our stray link removed).
    ///
    /// ponytail: a writer that renames its own file over the path between
    /// the `-ef` check and our rename (microseconds) is still replaced —
    /// closing that needs renameat2/renamex_np, which sh cannot reach.
    pub fn commit_upload() -> String {
        commit_upload_script(false, false)
    }

    /// The script uploads run: like `commit_upload()`, but it preserves the
    /// replaced regular file's permission bits onto the staged temp file
    /// before renaming it over the target, so uploads do not reset remote
    /// modes (e.g. `0664`, `0755`), and it reports `E/` for anything at the
    /// path that is not a regular file (a FIFO or device), which hashing
    /// would block on forever.
    pub(super) fn commit_upload_preserving_mode() -> String {
        commit_upload_script(true, true)
    }

    pub(super) fn commit_upload_script(preserve_mode: bool, regular_files_only: bool) -> String {
        let setup = [
            r#"cd -- "$1" || exit 3"#.to_string(),
            HASH_COMMAND.to_string(),
            ANCESTRY.to_string(),
            r#"t=$(mktemp -d ./.pitex-upload.XXXXXX) || exit 4"#.to_string(),
            "w=; o=".to_string(),
            r#"trap 'rm -f -- ${w:+"$w"} ${o:+"$o"}; rm -rf "$t"; [ "$(cat ./.pitex-upload.lock/pid 2>/dev/null)" = "$$" ] && rm -rf ./.pitex-upload.lock' EXIT"#.to_string(),
            "trap 'exit 1' HUP INT TERM".to_string(),
            r#"tar -xf - -C "$t" || exit 5"#.to_string(),
            r#"[ -f "$t/expect" ] || exit 5"#.to_string(),
            r#"k=0; until mkdir ./.pitex-upload.lock 2>/dev/null; do x=$(cat ./.pitex-upload.lock/pid 2>/dev/null); if [ -n "$x" ]; then ps -p "$x" >/dev/null 2>&1 || { rm -rf ./.pitex-upload.lock; continue; }; fi; k=$((k+1)); [ $k -lt 60 ] || exit 6; sleep 1; done"#.to_string(),
            r#"echo $$ > ./.pitex-upload.lock/pid"#.to_string(),
        ];
        let replace_existing = if preserve_mode {
            r#"if [ -e "$p" ]; then ln -f -- "$p" "$o" 2>/dev/null || { f; o=; rm -f -- "$w"; w=; continue; }; c=$($h < "$o") || c=x; c=${c%% *}; if [ "$c" = "$n" ]; then printf 'S/%s\n' "$p"; elif [ "$c" != "$b" ]; then printf 'C/%s\n' "$p"; elif [ ! "$p" -ef "$o" ]; then printf 'C/%s\n' "$p"; elif { chmod --reference="$o" -- "$w" 2>/dev/null || { m=$(stat -c %a -- "$o" 2>/dev/null || stat -f %OLp -- "$o" 2>/dev/null); [ -n "$m" ] && chmod "$m" -- "$w" 2>/dev/null; } || true; } && mv -f -- "$w" "$p"; then e=$($h < "$o") || e=x; if [ "${e%% *}" != "$c" ]; then mv -f -- "$o" "$p.pitex-conflict-$$"; o=; printf 'C/%s\n' "$p"; else printf 'U/%s\n' "$p"; fi; else printf 'E/%s\n' "$p"; fi"#
        } else {
            r#"if [ -e "$p" ]; then ln -f -- "$p" "$o" 2>/dev/null || { f; o=; rm -f -- "$w"; w=; continue; }; c=$($h < "$o") || c=x; c=${c%% *}; if [ "$c" = "$n" ]; then printf 'S/%s\n' "$p"; elif [ "$c" != "$b" ]; then printf 'C/%s\n' "$p"; elif [ ! "$p" -ef "$o" ]; then printf 'C/%s\n' "$p"; elif mv -f -- "$w" "$p"; then e=$($h < "$o") || e=x; if [ "${e%% *}" != "$c" ]; then mv -f -- "$o" "$p.pitex-conflict-$$"; o=; printf 'C/%s\n' "$p"; else printf 'U/%s\n' "$p"; fi; else printf 'E/%s\n' "$p"; fi"#
        };
        let per_file = [
            r#"b=${l%% *}; r=${l#* }; n=${r%% *}; p=${r#* }"#.to_string(),
            r#"a "$p"; v=$?"#.to_string(),
            r#"if [ $v = 1 ]; then printf 'E/%s\n' "$p"; continue; fi"#.to_string(),
            r#"if [ -L "$p" ] || [ -d "$p" ]; then printf 'C/%s\n' "$p"; continue; fi"#.to_string(),
            if regular_files_only {
                r#"if [ -e "$p" ] && [ ! -f "$p" ]; then printf 'E/%s\n' "$p"; continue; fi"#.to_string()
            } else {
                String::new()
            },
            r#"case $p in */*) d=${p%/*} ;; *) d=. ;; esac"#.to_string(),
            r#"if [ $v = 2 ]; then mkdir -p -- "$d" || { printf 'E/%s\n' "$p"; continue; }; fi"#.to_string(),
            // Beside the target, so the final rename stays on one filesystem.
            r#"w=$d/.pitex-upload.new.$$; o=$d/.pitex-upload.old.$$"#.to_string(),
            r#"mv -f -- "$t/data/$p" "$w" || { w=; printf 'E/%s\n' "$p"; continue; }"#.to_string(),
            // `f`: why a link could not be made — no write access (E), or
            // refused in a writable folder (L: no hard links, space, quota).
            r#"f() { if [ -w "$d" ]; then printf 'L/%s\n' "$p"; else printf 'E/%s\n' "$p"; fi; }"#.to_string(),
            replace_existing.to_string(),
            r#"elif [ "$b" != - ]; then printf 'C/%s\n' "$p"; elif ln -- "$w" "$p" 2>/dev/null; then if [ "$p" -ef "$w" ]; then printf 'U/%s\n' "$p"; else rm -f -- "$p/${w##*/}"; printf 'C/%s\n' "$p"; fi; elif [ -e "$p" ] || [ -L "$p" ]; then printf 'C/%s\n' "$p"; else f; fi"#.to_string(),
            r#"rm -f -- ${w:+"$w"} ${o:+"$o"}; w=; o="#.to_string(),
        ];
        let per_file: Vec<String> = per_file.into_iter().filter(|step| !step.is_empty()).collect();
        format!(
            "{}; while IFS= read -r l; do {}; done < \"$t/expect\"",
            setup.join("; "),
            per_file.join("; ")
        )
    }

    /// A tar of the NUL-separated relative paths on stdin that exist.
    pub fn tar_out() -> String {
        r#"cd -- "$1" || exit 3; tar -cf - --null -T -"#.to_string()
    }

    /// A tar of the newline-separated relative paths on stdin that exist, so
    /// an absent optional file never hides or imitates a real `tar` error
    /// (GNU tar exits 2 for one, BSD tar 1). Empty when none exist.
    pub fn tar_existing_out() -> String {
        r#"cd -- "$1" || exit 3; t=$(mktemp) || exit 4; trap 'rm -f -- "$t"' EXIT; any=0; while IFS= read -r p; do [ -n "$p" ] || continue; if [ -e "$p" ] || [ -L "$p" ]; then printf '%s\000' "$p" >> "$t"; any=1; fi; done; [ "$any" = 1 ] || exit 0; tar -cf - --null -T - < "$t""#.to_string()
    }

    /// `pwd -P`, then `D/name` / `F/name` for each visible entry of $1
    /// (empty = home).
    pub fn list_directory() -> String {
        r#"if [ -n "$1" ]; then cd -- "$1" || exit 3; else cd || exit 3; fi; pwd -P; for f in *; do [ -e "$f" ] || continue; if [ -d "$f" ]; then printf 'D/%s\n' "$f"; else printf 'F/%s\n' "$f"; fi; done"#.to_string()
    }

    /// Runs "$2" "$3"… in $1 through the user's login shell, so PATH comes
    /// from their profile (TeX installs usually add themselves there), with
    /// the standard TeX locations appended as a fallback. The fallback is
    /// computed here in /bin/sh and handed over in a variable: the login
    /// shell may be zsh, which aborts on an unmatched glob.
    pub fn login_exec() -> String {
        r#"cd -- "$1" || exit 127; shift; t=/Library/TeX/texbin:/usr/texbin:/opt/homebrew/bin:/usr/local/bin; for d in /usr/local/texlive/*/bin/*; do [ -d "$d" ] && t="$t:$d"; done; PITEX_TEX_PATH=$t; export PITEX_TEX_PATH; PATH="$PATH:$t"; export PATH; case "${SHELL##*/}" in bash|zsh|sh|dash|ksh) s=$SHELL ;; *) s=/bin/sh ;; esac; exec "$s" -lc 'PATH="$PATH:$PITEX_TEX_PATH"; export PATH; exec "$@"' pitex "$@""#.to_string()
    }

    /// Runs git rev-parse in the current folder and, when it succeeds,
    /// status and show-ref in the root it printed. Each command prints a
    /// `code stdout-bytes stderr-bytes` line and then its raw output, so
    /// NUL-separated status survives; `parse_git_state` reads it back.
    pub fn git_state() -> String {
        r#"d=$(mktemp -d) || exit 127; trap 'rm -rf -- "$d"' 0; f() { "$@" >"$d/o" 2>"$d/e"; c=$?; printf '%s %s %s\n' "$c" $(wc -c <"$d/o") $(wc -c <"$d/e"); cat -- "$d/o" "$d/e"; }; f git rev-parse --show-toplevel; [ "$c" = 0 ] || exit 0; r=$(cat -- "$d/o"); f git -C "$r" --no-optional-locks status --porcelain=v1 -z --branch --untracked-files=normal; f git -C "$r" show-ref --head"#.to_string()
    }

    /// The frames `git_state` printed, or None when the output is cut short.
    pub fn parse_git_state(output: &[u8]) -> Option<Vec<super::SshCommandResult>> {
        let mut frames = Vec::new();
        let mut rest = output;
        while !rest.is_empty() {
            let newline = rest.iter().position(|&byte| byte == b'\n')?;
            let header = std::str::from_utf8(&rest[..newline]).ok()?;
            let [status, out, err] = header.split(' ').collect::<Vec<_>>()[..] else { return None };
            let (out, err): (usize, usize) = (out.parse().ok()?, err.parse().ok()?);
            let body = &rest[newline + 1..];
            if body.len() < out.checked_add(err)? {
                return None;
            }
            frames.push(super::SshCommandResult {
                status: status.parse().ok()?,
                standard_output: body[..out].to_vec(),
                standard_error: body[out..out + err].to_vec(),
            });
            rest = &body[out + err..];
        }
        Some(frames)
    }

    /// Decodes a GNU coreutils `sha256sum` escaped filename (`\\`, `\n`, `\r`).
    fn unescape_checksum_path(raw: &str) -> Option<String> {
        let mut out = String::with_capacity(raw.len());
        let mut chars = raw.chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                match chars.next()? {
                    '\\' => out.push('\\'),
                    'n' => out.push('\n'),
                    'r' => out.push('\r'),
                    _ => return None,
                }
            } else {
                out.push(c);
            }
        }
        Some(out)
    }

    /// Parses `sha256sum`/`shasum` lines into relative path → hash. Decodes
    /// GNU coreutils escaped lines (leading `\`, e.g. filenames containing `\`);
    /// stdin (`-`) and unsafe paths (including escaped newlines) drop.
    pub fn parse_hashes(output: &str) -> HashMap<String, String> {
        let mut hashes = HashMap::new();
        for line in output.split('\n') {
            let (escaped, body) = match line.strip_prefix('\\') {
                Some(rest) => (true, rest),
                None => (false, line),
            };
            if body.chars().count() <= 66 {
                continue;
            }
            let mut chars = body.chars();
            let hash: String = chars.by_ref().take(64).collect();
            if !hash.chars().all(|c| c.is_ascii_hexdigit()) {
                continue;
            }
            let raw_path: String = chars.skip(2).collect();
            let mut path = if escaped {
                let Some(decoded) = unescape_checksum_path(&raw_path) else {
                    continue;
                };
                decoded
            } else {
                raw_path
            };
            if let Some(stripped) = path.strip_prefix("./") {
                path = stripped.to_string();
            }
            // `-` is the hasher reading an empty stdin (xargs with no input).
            if path == "-" || !RemoteSyncRules::is_safe_relative_path(&path) {
                continue;
            }
            hashes.insert(path, hash.to_lowercase());
        }
        hashes
    }

    /// Parses `stat_tree_with_dirs` output into `(clock, stats, dirs)`.
    pub(super) fn parse_stats_and_dirs(
        output: &str,
    ) -> (Option<i64>, HashMap<String, (String, i64)>, Vec<String>) {
        let (now, stats) = parse_stats(output);
        let mut dirs = Vec::new();
        for line in output.split('\n') {
            let Some(rest) = line.strip_prefix("D/./") else { continue };
            if RemoteSyncRules::is_safe_relative_path(rest)
                && !RemoteSyncRules::is_excluded_path(rest)
            {
                dirs.push(rest.to_string());
            }
        }
        dirs.sort();
        dirs.dedup();
        (now, stats, dirs)
    }

    /// Parses `stat_tree` output into the device clock (None when `date`
    /// printed nothing usable) and relative path → (stat key, newest of
    /// mtime and ctime). Unsafe paths and `/dev/null` drop.
    pub fn parse_stats(output: &str) -> (Option<i64>, HashMap<String, (String, i64)>) {
        let mut lines = output.split('\n').peekable();
        let now = lines.peek().and_then(|line| line.parse::<i64>().ok());
        if now.is_some() {
            lines.next();
        }
        let mut stats = HashMap::new();
        for line in lines {
            let fields: Vec<&str> = line.splitn(5, ' ').collect();
            let [size, mtime, ctime, inode, path] = fields[..] else { continue };
            let (Some(path), Ok(_), Ok(mtime), Ok(ctime), Ok(_)) = (
                path.strip_prefix("./"),
                size.parse::<u64>(),
                mtime.parse::<i64>(),
                ctime.parse::<i64>(),
                inode.parse::<u64>(),
            ) else {
                continue;
            };
            if RemoteSyncRules::is_safe_relative_path(path) {
                stats.insert(path.to_string(), (format!("{size} {mtime} {ctime} {inode}"), mtime.max(ctime)));
            }
        }
        (now, stats)
    }

    pub fn parse_probe(output: &str) -> HashMap<String, super::RemoteFileState> {
        use super::RemoteFileState;
        let mut states = HashMap::new();
        for line in output.split('\n') {
            if let Some(path) = line.strip_prefix("A/") {
                states.insert(path.to_string(), RemoteFileState::Absent);
            } else if let Some(path) = line.strip_prefix("E/") {
                states.insert(path.to_string(), RemoteFileState::Unavailable);
            } else if line.starts_with('H')
                && line.chars().count() > 66
                && line.chars().nth(65) == Some('/')
            {
                let hash: String = line.chars().skip(1).take(64).collect();
                if !hash.chars().all(|c| c.is_ascii_hexdigit()) {
                    continue;
                }
                let path: String = line.chars().skip(66).collect();
                states.insert(path, RemoteFileState::File(hash.to_lowercase()));
            }
        }
        states
    }
}

/// Lets the app hold its own editor saves back while sync replaces or
/// deletes mirror files, so a save can never land between sync's "is this
/// file still untouched?" check and the replacement.
pub trait MirrorWriteGate: Send + Sync {
    /// Returns once no app write is in flight; new ones wait for `end_sync_commit`.
    fn begin_sync_commit(&self);
    fn end_sync_commit(&self);
}

/// SHA-256 hex for hashing in the port — tex-domain's implementation is
/// the same one `git-core` and session baselines use.
pub fn sha256_hex(data: &[u8]) -> String {
    tex_domain::hex_lower(&tex_domain::sha256(data))
}

fn sha256_hex_file(path: &Path) -> Option<String> {
    let bytes = std::fs::read(path).ok()?;
    Some(sha256_hex(&bytes))
}

/// Keeps one mirror and its remote folder in step. Pull brings remote
/// changes down without touching files edited locally since the last sync;
/// push uploads local edits only where the remote is still what was last
/// synced. Anything changed on both sides is reported, never overwritten.
///
/// Operations serialize on `inner`, held for a whole operation — the Rust
/// counterpart of the Swift actor's acquire/release — while `local_cache`
/// sits outside it so `resolve` can snapshot the local hash before
/// queueing behind another transfer.
pub struct RemoteSync {
    pub mirror: RemoteMirror,
    pub client: SshClient,
    gate: Option<Arc<dyn MirrorWriteGate>>,
    inner: Arc<Mutex<SyncInner>>,
    local_cache: Arc<Mutex<HashMap<String, LocalCacheEntry>>>,
    /// Path → (hash of the output a remote build replaced here, hash of
    /// the one it placed). A failed build puts the first back; that copy
    /// stands for the device's and is no edit to upload or to conflict.
    replaced_outputs: Arc<Mutex<ReplacedOutputs>>,
    /// `inner.conflicts` as the last operation returned them, for the
    /// window's banner: reading it never waits for a running transfer.
    reported_conflicts: Arc<Mutex<BTreeMap<String, RemoteFileState>>>,
    /// What went to the device's Trash since `take_trashed_places`.
    trashed: Arc<Mutex<Vec<String>>>,
}

type ReplacedOutputs = HashMap<String, (String, String)>;

fn restorable_output(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    [".pdf", ".synctex", ".synctex.gz"].iter().any(|end| lower.ends_with(end))
}

struct SyncInner {
    manifest: HashMap<String, String>,
    /// Paths changed on both sides, kept here so every window sharing the
    /// engine sees one list, and entries leave it once the sides agree.
    /// Each holds what the device had when an operation last looked
    /// (one it could not read keeps what was seen before; `Unavailable`:
    /// never known), so "Keep mine" never replaces a device edit that the
    /// user has not been told about.
    conflicts: HashMap<String, RemoteFileState>,
    /// Windows: remote paths folding onto a same-named sibling under the
    /// filesystem's case-insensitivity. Refreshed every pull; `resolve`
    /// and `fetch` refuse them so a sync never writes one over the other.
    /// Never conflicts — they can never be settled by picking a side.
    #[cfg(windows)]
    clashing: HashSet<String>,
    /// Device path → (stat key, hash) from the last pull, trusted only
    /// while size, mtime, ctime and inode all still match.
    remote_stats: HashMap<String, (String, String)>,
    /// Folders the sync saw on the device or made there. Only these leave
    /// the local copy when they are gone there; a folder made here stays.
    device_dirs: BTreeSet<String>,
}

/// A device file changed less than this many seconds before the pull read
/// the device clock can change again within the same timestamp tick, so
/// its stat is not trusted to stand for its bytes (the racy-clean rule).
const RACY_SECONDS: i64 = 2;

#[derive(Clone)]
struct LocalCacheEntry {
    stamp: FileStamp,
    hash: String,
}

/// A staged download: `path` below the mirror's `work/staging` plus the
/// hash of the bytes actually received — what the manifest records.
struct StagedFile {
    url: PathBuf,
    hash: String,
}

enum UploadOutcome {
    /// The device holds these bytes now (`replaced`: by this upload).
    Stored(String, bool),
    Conflict,
    Failed,
    /// File reached or exceeded `RemoteSyncRules::MAXIMUM_FILE_SIZE` when snapshotted.
    Oversized,
    /// A hard link was refused (no support, space or quota): no safe replacement.
    Unsupported,
}

fn registry() -> &'static Mutex<HashMap<PathBuf, Arc<RemoteSync>>> {
    static REGISTRY: OnceLock<Mutex<HashMap<PathBuf, Arc<RemoteSync>>>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

fn same_connection_settings(a: &SshConnection, b: &SshConnection) -> bool {
    a.name == b.name
        && a.destination == b.destination
        && a.user == b.user
        && a.port == b.port
        && a.identity_file == b.identity_file
}

impl RemoteSync {
    pub fn new(mirror: RemoteMirror, client: SshClient, gate: Option<Arc<dyn MirrorWriteGate>>) -> Self {
        let manifest = std::fs::read(mirror.manifest_path())
            .ok()
            .and_then(|data| serde_json::from_slice::<HashMap<String, String>>(&data).ok());
        // The device hashes were taken against that manifest's baseline: with
        // no manifest the mirror starts over, so they start over too.
        let remote_stats = manifest
            .as_ref()
            .and_then(|_| std::fs::read(mirror.remote_stats_path()).ok())
            .and_then(|data| serde_json::from_slice(&data).ok())
            .unwrap_or_default();
        let device_dirs = manifest
            .as_ref()
            .and_then(|_| std::fs::read(mirror.device_dirs_path()).ok())
            .and_then(|data| serde_json::from_slice(&data).ok())
            .unwrap_or_default();
        let mut manifest = manifest.unwrap_or_default();
        let mut replaced_outputs: ReplacedOutputs = match std::fs::read(mirror.replaced_outputs_path()) {
            Ok(data) => serde_json::from_slice(&data).ok(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Some(HashMap::new()),
            Err(_) => None,
        }.unwrap_or_else(|| {
            // Without a readable rollback record a differing PDF needs
            // conflict resolution, never an automatic upload.
            manifest.retain(|path, _| !restorable_output(path));
            HashMap::new()
        });
        replaced_outputs.retain(|path, (_, placed)| manifest.get(path) == Some(placed));
        Self {
            mirror,
            client,
            gate,
            inner: Arc::new(Mutex::new(SyncInner {
                manifest,
                conflicts: HashMap::new(),
                #[cfg(windows)]
                clashing: HashSet::new(),
                remote_stats,
                device_dirs,
            })),
            local_cache: Arc::new(Mutex::new(HashMap::new())),
            replaced_outputs: Arc::new(Mutex::new(replaced_outputs)),
            reported_conflicts: Arc::default(),
            trashed: Arc::default(),
        }
    }

    /// The one engine for `mirror` in this process: windows showing the
    /// same remote folder share its manifest, staging area and ordering.
    /// When connection settings (such as identity file) change, a new client
    /// is bound while sharing the same lock and manifest state so two writers
    /// never race on the mirror.
    pub fn shared(mirror: RemoteMirror, gate: Option<Arc<dyn MirrorWriteGate>>) -> Arc<RemoteSync> {
        let key = standardize(&mirror.directory);
        let mut engines = lock(registry());
        if let Some(existing) = engines.get(&key) {
            if same_connection_settings(&existing.client.connection, &mirror.project.connection) {
                return existing.clone();
            }
            let client = SshClient::new(mirror.project.connection.clone());
            #[cfg(windows)]
            let client = client.with_sessions();
            let rebound = Arc::new(RemoteSync {
                mirror: mirror.clone(),
                client,
                gate: gate.or_else(|| existing.gate.clone()),
                inner: existing.inner.clone(),
                local_cache: existing.local_cache.clone(),
                replaced_outputs: existing.replaced_outputs.clone(),
                reported_conflicts: existing.reported_conflicts.clone(),
                trashed: existing.trashed.clone(),
            });
            engines.insert(key, rebound.clone());
            return rebound;
        }
        let client = SshClient::new(mirror.project.connection.clone());
        // Win32-OpenSSH has no ControlMaster: keep the project's logins open.
        #[cfg(windows)]
        let client = client.with_sessions();
        let engine = Arc::new(RemoteSync::new(mirror.clone(), client, gate));
        engines.insert(key, engine.clone());
        engine
    }

    /// Test/embedder hook: pre-registers an engine built on `client` for
    /// `mirror` when none exists yet — the way a live test gives the
    /// engine a client carrying test-only `extra_arguments` before
    /// `RemoteSync::shared` would build the default one. Returns what the
    /// registry holds either way, so it never displaces a live engine.
    pub fn install(
        mirror: RemoteMirror,
        client: SshClient,
        gate: Option<Arc<dyn MirrorWriteGate>>,
    ) -> Arc<RemoteSync> {
        let key = standardize(&mirror.directory);
        let mut engines = lock(registry());
        if let Some(engine) = engines.get(&key) {
            return engine.clone();
        }
        let engine = Arc::new(RemoteSync::new(mirror, client, gate));
        engines.insert(key, engine.clone());
        engine
    }

    fn remote_root(&self) -> &str {
        &self.mirror.project.remote_root
    }
    fn device_name(&self) -> &str {
        &self.mirror.project.connection.name
    }

    /// Orders one Git command with this mirror's transfers and conflict
    /// resolution. Shared engines also order commands from other windows.
    /// This does not lock an external Git process or a multi-command Git
    /// transaction; see the SSH Git workflow design for those requirements.
    pub fn run_git(&self, dir: &str, args: &[String]) -> Result<SshCommandResult, SshError> {
        let _operation = lock(&self.inner);
        self.client.run_git(dir, args)
    }

    /// `SshClient::read_git_state` in the same order as `run_git`: one
    /// lock hold and one ssh call for a whole Git pane refresh.
    pub fn read_git_state(&self, dir: &str) -> Result<Vec<SshCommandResult>, SshError> {
        let _operation = lock(&self.inner);
        self.client.read_git_state(dir)
    }

    /// Remote → local.
    pub fn pull(&self) -> Result<SyncReport, SshError> {
        let mut inner = lock(&self.inner);
        // Excluded subtrees (`.pitex-live`, `.git`…) can sit in a manifest
        // or conflict list written before the rule existed: planning must
        // not delete, upload or conflict with them.
        inner
            .manifest
            .retain(|path, _| !RemoteSyncRules::is_excluded_path(path));
        inner
            .conflicts
            .retain(|path, _| !RemoteSyncRules::is_excluded_path(path));
        let (remote, remote_dirs, unreadable) = self.remote_hashes_and_dirs(&mut inner)?;
        let mut report = self.apply_listing(&mut inner, remote, remote_dirs)?;
        if !unreadable.is_empty() {
            report.failed.extend(unreadable);
            report.failed.sort();
            report.failed.dedup();
        }
        Ok(report)
    }

    fn apply_listing(
        &self,
        inner: &mut SyncInner,
        remote: HashMap<String, String>,
        remote_dirs: Vec<String>,
    ) -> Result<SyncReport, SshError> {
        let mut local: HashMap<String, String> = HashMap::new();
        let candidates: BTreeSet<String> = remote
            .keys()
            .chain(inner.manifest.keys())
            .chain(inner.conflicts.keys())
            .cloned()
            .collect();
        for path in candidates {
            if let Some(hash) = self.local_hash(&path) {
                local.insert(path, hash);
            }
        }
        #[cfg(windows)]
        let device_names: Vec<String> =
            remote.keys().cloned().chain(remote_dirs.iter().map(|dir| format!("{dir}/"))).collect();
        #[cfg(windows)]
        let device_spellings = spellings(device_names.iter());
        #[cfg(windows)]
        {
            let root = self.mirror.root();
            adopt_case_renames(&root, &remote, &device_spellings, &mut inner.manifest, &mut inner.conflicts, &mut local);
            let mut outputs = lock(&self.replaced_outputs);
            if !outputs.is_empty() {
                *outputs = manifest_spelling(&root, std::mem::take(&mut *outputs), &inner.manifest);
            }
        }
        let mut plan = SyncPlanner::pull(&remote, &inner.manifest, &local);
        // `local` omits a path that is absent and one that is present but
        // cannot be hashed (too large, unreadable, a symlink). Only the
        // first may be filled from the device.
        let (download, occupied): (Vec<String>, Vec<String>) = plan
            .download
            .drain(..)
            .partition(|path| local.contains_key(path) || !self.local_unhashable(path));
        plan.download = download;
        // One the device did not change since the last sync is only a local
        // change that sync cannot hold, not a conflict: "Keep mine" stays kept.
        let (occupied, local_only): (Vec<String>, Vec<String>) =
            occupied.into_iter().partition(|path| remote.get(path) != inner.manifest.get(path));
        plan.conflicts.extend(occupied);
        plan.conflicts.sort();
        // An edit here to a path missing from the listing conflicts only
        // with a device file that is gone or readable. A link or folder
        // there settles with neither side: Save reports it not uploaded.
        // Conflicts reported before are asked for too, to renew their state.
        let unlisted: BTreeSet<&String> =
            plan.conflicts.iter().chain(inner.conflicts.keys()).filter(|path| !remote.contains_key(*path)).collect();
        let unlisted: Vec<String> = unlisted.into_iter().cloned().collect();
        let unlisted_states = if unlisted.is_empty() { HashMap::new() } else { self.probe(&unlisted)? };
        plan.conflicts.retain(|path| {
            remote.contains_key(path)
                || matches!(unlisted_states.get(path), Some(RemoteFileState::File(_) | RemoteFileState::Absent))
        });
        // Windows: remote paths the mirror cannot hold (reserved names,
        // trailing dots/spaces) are per-file failures, and paths colliding
        // under case folding are per-file failures too — never conflicts:
        // "Take Remote" on one would download it over the other. The
        // keyspace is remote ∪ manifest ∪ conflicts so a case-only rename
        // on the device (manifest `Main.tex`, remote `main.tex`) is also
        // caught — deleting `Main.tex` would remove the file `main.tex`
        // was just written to.
        #[cfg(windows)]
        let (plan, blocked): (PullPlan, Vec<String>) = {
            let mut plan = plan;
            let groups = clashing_groups_for_pull(
                &self.mirror.root(),
                &device_names,
                inner.manifest.keys(),
                inner.conflicts.keys(),
            );
            let clashing: HashSet<String> =
                groups.iter().flatten().map(|path| path.trim_end_matches('/').to_owned()).collect();
            inner.clashing = clashing.clone();
            plan.download.retain(|p| !clashing.contains(p));
            plan.adopt.retain(|p, _| !clashing.contains(p));
            plan.conflicts.retain(|p| !clashing.contains(p));
            plan.delete.retain(|p| !clashing.contains(p));
            inner.conflicts.retain(|p, _| !clashing.contains(p));
            let (supported, unsupported): (Vec<String>, Vec<String>) = plan
                .download
                .drain(..)
                .partition(|p| RemoteSyncRules::is_supported_local_path(p));
            plan.download = supported;
            let mut blocked: Vec<String> = groups
                .iter()
                .map(|group| {
                    format!(
                        "{} (differ only in letter case; Windows can't hold both)",
                        group.join(" and ")
                    )
                })
                .collect();
            blocked.extend(unsupported);
            (plan, blocked)
        };
        let mut report = SyncReport::default();
        // Sides that agree again (even back on the old baseline) are settled.
        let settled: Vec<String> = inner
            .conflicts
            .keys()
            .filter(|path| local.get(*path) == remote.get(*path))
            .cloned()
            .collect();
        for path in settled.iter().chain(&local_only) {
            inner.conflicts.remove(path);
        }
        for path in &plan.conflicts {
            inner.conflicts.entry(path.clone()).or_insert(RemoteFileState::Unavailable);
        }
        for (path, state) in &mut inner.conflicts {
            match (remote.get(path), unlisted_states.get(path)) {
                (Some(hash), _) => *state = RemoteFileState::File(hash.clone()),
                (None, Some(now)) if *now != RemoteFileState::Unavailable => *state = now.clone(),
                _ => {}
            }
        }
        for (path, hash) in &plan.adopt {
            inner.manifest.insert(path.clone(), hash.clone());
            inner.conflicts.remove(path);
        }
        let _staging_cleanup = RemoveOnDrop(self.mirror.staging_dir());
        let staged = if plan.download.is_empty() {
            HashMap::new()
        } else {
            self.download(&plan.download, true)?
        };
        // Missing from the listing is not proof of deletion (too large,
        // unreadable directory…): only a confirmed absence — or a confirmed
        // type change where a regular file now occupies an ancestor or
        // descendant path in `remote` — deletes.
        let gone: BTreeMap<String, RemoteFileState> = if plan.delete.is_empty() {
            BTreeMap::new()
        } else {
            self.probe(&plan.delete)?
                .into_iter()
                .filter(|(path, state)| {
                    *state == RemoteFileState::Absent
                        || remote
                            .keys()
                            .any(|r| is_descendant_rel(path, r) || is_descendant_rel(r, path))
                })
                .collect()
        };
        // A folder the device had that its listing lacks now: only the
        // device's answer says it is gone, as for files.
        let unlisted: Vec<String> = inner
            .device_dirs
            .iter()
            .filter(|dir| remote_dirs.binary_search(dir).is_err())
            .filter(|dir| self.contained_url(dir, false).is_some_and(|url| std::fs::symlink_metadata(url).is_ok_and(|meta| meta.is_dir())))
            .cloned()
            .collect();
        let unlisted = if unlisted.is_empty() { HashMap::new() } else { self.probe(&unlisted)? };
        let mut mirrored_dirs = BTreeSet::new();
        let mut failed: Vec<String> = Vec::new();
        self.commit_locally(inner, |sync, inner| {
            // Before anything is written below a renamed folder.
            #[cfg(windows)]
            {
                let (renamed, held) = take_device_case(&sync.mirror.root(), &device_spellings);
                report.renamed = renamed;
                let (rollback_recovery, retryable_held): (Vec<String>, Vec<String>) = held
                    .into_iter()
                    .partition(|entry| entry.contains(ROLLBACK_RECOVERY_MARKER));
                report.rollback_recovery = rollback_recovery;
                report.held = retryable_held;
                failed.extend(report.held.iter().cloned());
                failed.extend(report.rollback_recovery.iter().cloned());
            }
            // Apply deletions first so a file <-> folder type change on the
            // device clears the untouched local entry before placing the new
            // one.
            for (path, state) in &gone {
                let mut can_delete = true;
                if let Some(url) = sync.contained_url(path, false) {
                    if item_exists(&url) {
                        sync.drop_local_cache(path);
                        if sync.local_hash(path).as_deref() != inner.manifest.get(path).map(String::as_str) {
                            inner.conflicts.insert(path.clone(), state.clone());
                            can_delete = false;
                        } else if let Some(kept) = {
                            let is_single_link = {
                                #[cfg(unix)]
                                {
                                    use std::os::unix::fs::MetadataExt;
                                    std::fs::symlink_metadata(&url).is_ok_and(|meta| meta.nlink() == 1)
                                }
                                #[cfg(not(unix))]
                                {
                                    true
                                }
                            };
                            if is_single_link {
                                let url_parent = url.parent();
                                remote
                                    .keys()
                                    .filter(|other| *other != path)
                                    .filter_map(|other| sync.contained_url(other, false))
                                    .find(|other| {
                                        url_parent
                                            .zip(other.parent())
                                            .is_some_and(|(a, b)| a == b || is_same_file(a, b))
                                            && is_same_file(&url, other)
                                    })
                            } else {
                                None
                            }
                        } {
                            // A case-only rename on the device: on a
                            // case-insensitive mirror (ext4 casefold) the new
                            // spelling is this same file, so rename it.
                            if let Err(error) = rename_case(&url, &kept) {
                                failed.push(format!("{path}: {error}"));
                                can_delete = false;
                            }
                        } else if std::fs::remove_file(&url).is_err() {
                            failed.push(path.clone());
                            can_delete = false;
                        } else {
                            prune_empty_mirror_ancestors(&sync.mirror.root(), url.parent());
                        }
                    }
                }
                if can_delete {
                    inner.manifest.remove(path);
                    sync.drop_local_cache(path);
                    inner.conflicts.remove(path);
                    report.deleted.push(path.clone());
                }
            }
            for path in &plan.download {
                let Some(file) = staged.get(path) else {
                    // Missing from the downloaded archive (e.g. removed or
                    // unreadable during tar): never report a clean sync.
                    inner.remote_stats.remove(path);
                    failed.push(path.clone());
                    continue;
                };
                // The next pull must retry a file rewritten during transfer,
                // including a source missing from the first local copy.
                if remote.get(path) != Some(&file.hash) {
                    inner.remote_stats.remove(path);
                    failed.push(path.clone());
                    continue;
                }
                // Re-check under the gate: an edit saved while the download
                // ran makes this a conflict instead of a loss. The bytes are
                // rehashed: an edit can keep the cached size and mtime.
                sync.drop_local_cache(path);
                let current = sync.local_hash(path);
                if current.as_deref() != local.get(path).map(String::as_str)
                    || (current.is_none() && sync.local_unhashable(path))
                {
                    inner.conflicts.insert(path.clone(), RemoteFileState::File(file.hash.clone()));
                    continue;
                }
                if let Err(error) = sync.place_checked(&file.url, path) {
                    match error {
                        PlaceError::Redirected(error) => {
                            let _ = sync.save_manifest(inner);
                            return Err(error);
                        }
                        PlaceError::File(_) => {
                            inner.remote_stats.remove(path);
                            failed.push(path.clone());
                            continue;
                        }
                    }
                }
                inner.manifest.insert(path.clone(), file.hash.clone());
                sync.remember_local_hash(path, &file.hash);
                inner.conflicts.remove(path);
                report.downloaded.push(path.clone());
            }
            // Deepest first, before the listed ones are made (a case-only
            // rename); one that holds anything here stays.
            let mut gone_dirs: Vec<&String> =
                unlisted.iter().filter(|(_, state)| **state == RemoteFileState::Absent).map(|(dir, _)| dir).collect();
            gone_dirs.sort();
            for dir in gone_dirs.into_iter().rev() {
                if let Some(url) = sync.contained_url(dir, false) {
                    let _ = std::fs::remove_dir(url);
                }
            }
            // Mirror empty remote directories so they appear in the workspace
            // tree without requiring a file inside them.
            for dir in &remote_dirs {
                #[cfg(windows)]
                if is_clashing_path(&inner.clashing, dir) {
                    continue;
                }
                let made = sync.contained_url(dir, true).is_some_and(|url| {
                    std::fs::create_dir_all(&url).is_ok()
                        && std::fs::symlink_metadata(url).is_ok_and(|meta| meta.is_dir() && !is_reparse_point(&meta))
                });
                if made {
                    mirrored_dirs.insert(dir.clone());
                } else {
                    failed.push(dir.clone());
                }
            }
            sync.save_manifest(inner)
        })?;
        // A device that ignores letter case still finds a renamed folder by
        // its old name; the listing has the one it goes by now.
        let listed: HashSet<String> = remote_dirs.iter().map(|dir| fold_case_bmp(dir)).collect();
        mirrored_dirs.extend(
            unlisted
                .into_iter()
                .filter(|(dir, state)| *state == RemoteFileState::Unavailable && !listed.contains(&fold_case_bmp(dir)))
                .map(|(dir, _)| dir),
        );
        inner.device_dirs = mirrored_dirs;
        // Best effort: a lost cache only costs the next launch a rehash.
        if let Ok(bytes) = serde_json::to_vec(&inner.remote_stats) {
            let _ = write_atomic(&self.mirror.remote_stats_path(), &bytes);
        }
        if let Ok(bytes) = serde_json::to_vec(&inner.device_dirs) {
            let _ = write_atomic(&self.mirror.device_dirs_path(), &bytes);
        }
        report.conflicts = self.report_conflicts(&inner);
        #[cfg(windows)]
        failed.extend(blocked);
        failed.sort();
        failed.dedup();
        report.failed = failed;
        Ok(report)
    }

    /// Local → remote. Each changed file replaces the remote copy only if
    /// that is still what the manifest recorded, checked on the device at
    /// the moment of the move; otherwise it is a conflict.
    pub fn push(&self) -> Result<SyncReport, SshError> {
        self.push_matching(|_| true)
    }

    /// `push` limited to `paths`: uploads what one edit wrote, while other
    /// pending mirror changes wait for an explicit Save.
    /// A requested file that did not reach the device (50 MB or more,
    /// unreadable, unsafe/unrepresentable, or symlink-redirected) is an error
    /// naming it, never a silent success. Explicitly requested excluded names
    /// (`.DS_Store`, `.git/…`, `venv/…`) are reported in `report.failed` rather
    /// than silently returning an empty report. Unchanged-vs-manifest files
    /// are verified on the device so remote drift is caught.
    pub fn push_paths(&self, paths: &[String]) -> Result<SyncReport, SshError> {
        // The upload and the checks below use the manifest's spelling.
        #[cfg(windows)]
        let spelled: Vec<String> = {
            let inner = lock(&self.inner);
            paths.iter().map(|p| manifest_key(&self.mirror.root(), p, &inner.manifest)).collect()
        };
        #[cfg(windows)]
        let paths = &spelled[..];
        #[cfg(windows)]
        {
            let inner = lock(&self.inner);
            if let Some(path) = paths.iter().find(|p| is_clashing_path(&inner.clashing, p)) {
                return Err(SshError::Remote {
                    status: -1,
                    message: format!(
                        "{path} differs only in letter case from another remote file; Windows can't hold both."
                    ),
                });
            }
        }
        let before: Vec<Option<String>> = {
            let inner = lock(&self.inner);
            paths.iter().map(|path| inner.manifest.get(path).cloned()).collect()
        };
        let mut report = self.push_matching(|path| paths.iter().any(|p| p == path))?;
        let mut excluded: Vec<String> = Vec::new();
        let mut missing: Vec<String> = Vec::new();
        let mut verify_unchanged: HashMap<String, String> = HashMap::new();
        {
            let inner = lock(&self.inner);
            for (path, prev) in paths.iter().zip(before) {
                if RemoteSyncRules::is_excluded_path(path) {
                    excluded.push(path.clone());
                    continue;
                }
                if !RemoteSyncRules::is_safe_relative_path(path) {
                    missing.push(path.clone());
                    continue;
                }
                #[cfg(windows)]
                if !RemoteSyncRules::is_supported_local_path(path) {
                    missing.push(path.clone());
                    continue;
                }
                // Sent by this push: a write made since goes with the next one.
                if inner.manifest.get(path) != prev.as_ref() {
                    continue;
                }
                if let Some(local) = self.local_hash(path) {
                    if inner.conflicts.contains_key(path) {
                        continue;
                    }
                    if inner.manifest.get(path) != Some(&local) {
                        missing.push(path.clone());
                    } else {
                        // Local bytes equal manifest[path] so push_matching
                        // skipped upload; verify the device has not drifted.
                        verify_unchanged.insert(path.clone(), local);
                    }
                } else {
                    let blocked = match self.contained_url_checked(path, false) {
                        Ok(url) => item_exists(&url),
                        Err(ContainedUrlError::NotFound) => false,
                        Err(_) => true,
                    };
                    let raw_exists = item_exists(&join_relative(&self.mirror.root(), path));
                    if blocked || raw_exists {
                        missing.push(path.clone());
                    }
                }
            }
        }
        if !missing.is_empty() {
            return Err(SshError::Remote {
                status: -1,
                message: format!(
                    "Could not upload {} to {}: an SSH project only syncs regular files under 50 MB with names it does not exclude.",
                    missing.join(", "),
                    self.device_name()
                ),
            });
        }
        if !verify_unchanged.is_empty() {
            self.verify_uploaded(&verify_unchanged)?;
        }
        if !excluded.is_empty() {
            report.failed.extend(excluded);
            report.failed.sort();
            report.failed.dedup();
        }
        Ok(report)
    }

    /// Save As must reject a destination the mirror would skip before it
    /// writes the copy. The final component can be a new file.
    pub fn validate_save_as(&self, path: &str, byte_count: u64) -> Result<(), SshError> {
        #[cfg(windows)]
        {
            let inner = lock(&self.inner);
            if is_clashing_path(&inner.clashing, path) {
                return Err(SshError::Remote {
                    status: -1,
                    message: format!(
                        "{path} differs only in letter case from another remote file; Windows can't hold both."
                    ),
                });
            }
        }
        let valid_target = RemoteSyncRules::is_safe_relative_path(path)
            && !RemoteSyncRules::is_excluded_path(path)
            && byte_count < RemoteSyncRules::MAXIMUM_FILE_SIZE
            && self.contained_url(path, false).is_some_and(|url| {
                match std::fs::symlink_metadata(&url) {
                    Ok(meta) => meta.is_file() && !is_reparse_point(&meta),
                    Err(e) => e.kind() == std::io::ErrorKind::NotFound,
                }
            });
        if !valid_target {
            return Err(SshError::Remote {
                status: -1,
                message: format!(
                    "Cannot save {path} to {}. Choose a regular file smaller than 50 MB outside excluded folders.",
                    self.device_name()
                ),
            });
        }
        Ok(())
    }

    /// Verifies that Save As reached the device with `bytes` and did not
    /// collide with remote changes.
    pub fn verify_saved_as(
        &self,
        path: &str,
        bytes: &[u8],
        report: &SyncReport,
    ) -> Result<(), SshError> {
        if report.conflicts.iter().any(|conflict| conflict == path) {
            return Err(SshError::Remote {
                status: 2,
                message: format!(
                    "{path} changed on {}. Resolve the conflict before saving.",
                    self.device_name()
                ),
            });
        }
        self.verify_uploaded(&HashMap::from([(path.to_string(), sha256_hex(bytes))]))
    }

    fn push_matching(&self, wanted: impl Fn(&str) -> bool) -> Result<SyncReport, SshError> {
        let mut inner = lock(&self.inner);
        // See pull(): excluded subtrees never enter ordinary planning.
        inner
            .manifest
            .retain(|path, _| !RemoteSyncRules::is_excluded_path(path));
        inner
            .conflicts
            .retain(|path, _| !RemoteSyncRules::is_excluded_path(path));
        let changed: Vec<String> = {
            let local = self.local_hashes();
            #[cfg(windows)]
            let local = manifest_spelling(&self.mirror.root(), local, &inner.manifest);
            let mut changed: Vec<String> = local
                .iter()
                .filter(|(path, hash)| wanted(path) && inner.manifest.get(*path) != Some(*hash))
                .map(|(path, _)| path.clone())
                .collect();
            changed.sort();
            changed
        };
        let mut report = SyncReport::default();
        report.conflicts = self.report_conflicts(&inner);
        #[cfg(windows)]
        let changed: Vec<String> = {
            let (allowed, clashing_skipped): (Vec<String>, Vec<String>) = changed
                .into_iter()
                .partition(|path| !is_clashing_path(&inner.clashing, path));
            if !clashing_skipped.is_empty() {
                report.failed.extend(clashing_skipped);
                report.failed.sort();
                report.failed.dedup();
            }
            allowed
        };
        if changed.is_empty() {
            return Ok(report);
        }
        let outcomes = self.upload(&changed, &inner.manifest)?;
        let mut failed: Vec<String> = Vec::new();
        let mut oversized: Vec<String> = Vec::new();
        let mut unsupported: Vec<String> = Vec::new();
        let mut refused: Vec<String> = Vec::new();
        for path in &changed {
            match outcomes.get(path) {
                Some(UploadOutcome::Stored(hash, replaced)) => {
                    inner.manifest.insert(path.clone(), hash.clone());
                    inner.conflicts.remove(path);
                    lock(&self.replaced_outputs).remove(path);
                    if *replaced {
                        report.uploaded.push(path.clone());
                    }
                }
                Some(UploadOutcome::Conflict) => refused.push(path.clone()),
                Some(UploadOutcome::Failed) => failed.push(path.clone()),
                Some(UploadOutcome::Oversized) => oversized.push(path.clone()),
                Some(UploadOutcome::Unsupported) => unsupported.push(path.clone()),
                None => {
                    // Vanished or became unreadable since the scan.
                    failed.push(path.clone());
                }
            }
        }
        // A link, folder or unreadable file on the device can be settled by
        // neither side: it is a file that was not uploaded, not a conflict.
        let seen = if refused.is_empty() { HashMap::new() } else { self.probe(&refused).unwrap_or_default() };
        for path in refused {
            match seen.get(&path) {
                Some(state @ (RemoteFileState::File(_) | RemoteFileState::Absent)) => {
                    inner.conflicts.insert(path, state.clone());
                }
                _ => failed.push(path),
            }
        }
        report.conflicts = self.report_conflicts(&inner);
        self.save_manifest(&mut inner)?;
        if !unsupported.is_empty() {
            return Err(SshError::Remote {
                status: -1,
                message: format!("Could not upload {} to {}: its folder refused a hard link (a filesystem without them, or out of space or quota), and Pitex only replaces files that way.", unsupported.join(", "), self.device_name()),
            });
        }
        if !oversized.is_empty() {
            return Err(SshError::Remote {
                status: -1,
                message: format!(
                    "Could not upload {} to {}: an SSH project only syncs regular files under 50 MB.",
                    oversized.join(", "),
                    self.device_name()
                ),
            });
        }
        if !failed.is_empty() {
            return Err(SshError::Remote {
                status: -1,
                message: format!(
                    "Could not upload {} to {}.",
                    failed.join(", "),
                    self.device_name()
                ),
            });
        }
        Ok(report)
    }

    /// Confirms that every saved source reached the device. A transfer can
    /// otherwise succeed while a source was skipped or changed during it.
    /// This check does not modify either copy.
    pub fn verify_uploaded(&self, expected: &HashMap<String, String>) -> Result<(), SshError> {
        if expected.is_empty() {
            return Ok(());
        }
        // R10W-03: the upload went to the manifest's spelling; probe that.
        #[cfg(windows)]
        let spelled = manifest_spelling(&self.mirror.root(), expected.clone(), &lock(&self.inner).manifest);
        #[cfg(windows)]
        let expected = &spelled;
        let mut paths: Vec<String> = expected.keys().cloned().collect();
        paths.sort();
        let unsupported = paths.iter().any(|path| {
            !RemoteSyncRules::is_safe_relative_path(path)
                || RemoteSyncRules::is_excluded_path(path)
        });
        #[cfg(windows)]
        let unsupported = unsupported || paths.iter().any(|path| !RemoteSyncRules::is_supported_local_path(path));
        if unsupported {
            return Err(SshError::Remote {
                status: -1,
                message: "The saved source contains a path that cannot be uploaded.".into(),
            });
        }
        let _inner = lock(&self.inner);
        let states = self.probe(&paths)?;
        let missing: Vec<String> = paths.into_iter().filter(|path| match states.get(path) {
            Some(RemoteFileState::File(hash)) => expected.get(path) != Some(hash),
            _ => true,
        }).collect();
        if !missing.is_empty() {
            return Err(SshError::Remote {
                status: -1,
                message: format!("Remote save verification failed for {}. The remote files do not contain the saved content.", missing.join(", ")),
            });
        }
        Ok(())
    }

    /// The paths in conflict, for the caller of an operation; what
    /// `reported_conflicts` tells the window from then on.
    fn report_conflicts(&self, inner: &SyncInner) -> Vec<String> {
        let reported: BTreeMap<_, _> = inner.conflicts.clone().into_iter().collect();
        let paths = reported.keys().cloned().collect();
        *lock(&self.reported_conflicts) = reported;
        paths
    }

    /// The conflicts as the last operation reported them, each with
    /// what the device held then. Never waits for a running transfer.
    pub fn reported_conflicts(&self) -> BTreeMap<String, RemoteFileState> {
        lock(&self.reported_conflicts).clone()
    }

    /// `accept_reported_conflict` with what the last operation reported.
    pub fn accept_local_conflict(&self, path: &str) -> Result<Vec<String>, SshError> {
        let seen = self.reported_conflicts().remove(path);
        self.accept_reported_conflict(path, seen)
    }

    /// Keeps the local draft and accepts `seen`, the state of the device that
    /// the user decided on (from `reported_conflicts`), as the baseline for the
    /// next explicit Save: a device edit made since still conflicts instead of
    /// being replaced. The device is asked only when that state is not known.
    /// Conflict resolution in the editor must not upload source files by itself.
    pub fn accept_reported_conflict(&self, path: &str, seen: Option<RemoteFileState>) -> Result<Vec<String>, SshError> {
        let unsupported = !RemoteSyncRules::is_safe_relative_path(path) || RemoteSyncRules::is_excluded_path(path);
        #[cfg(windows)]
        let unsupported = unsupported || !RemoteSyncRules::is_supported_local_path(path);
        if unsupported {
            return Err(SshError::Remote {
                status: -1,
                message: "The conflicting source contains a path that cannot be uploaded.".into(),
            });
        }
        let mut inner = lock(&self.inner);
        #[cfg(windows)]
        if is_clashing_path(&inner.clashing, path) {
            return Err(SshError::Remote {
                status: -1,
                message: format!("{path} differs only in letter case from another remote file; Windows can't hold both."),
            });
        }
        let seen = seen.filter(|state| *state != RemoteFileState::Unavailable);
        let current = inner.conflicts.get(path).cloned();
        // The transfer this waited for settled it: its baseline stands.
        if seen.is_some() && current.is_none() {
            return Ok(self.report_conflicts(&inner));
        }
        // Or it found newer content there, which the user has yet to see.
        let settled = seen.is_none() || seen == current;
        let state = match seen {
            Some(state) => state,
            None => self.probe(&[path.to_string()])?.remove(path).ok_or_else(|| SshError::Remote {
                status: -1,
                message: format!("{path} cannot be read on {}.", self.device_name()),
            })?,
        };
        match state {
            RemoteFileState::File(hash) => {
                inner.manifest.insert(path.to_string(), hash);
            }
            // A link or folder there has no content to take as the baseline:
            // the draft stays a change that the next Save reports it could
            // not upload.
            RemoteFileState::Absent | RemoteFileState::Unavailable => {
                inner.manifest.remove(path);
            }
        }
        if settled {
            inner.conflicts.remove(path);
        }
        self.save_manifest(&mut inner)?;
        Ok(self.report_conflicts(&inner))
    }

    /// Build outputs (PDF, SyncTeX, log…) from the remote, overwriting the
    /// local copies: they are generated, never edited, so no conflict rule.
    /// Missing paths are skipped. Returns the paths fetched.
    /// Downloads `paths` into the mirror: the ones fetched, and the files
    /// placed for them, by identity.
    pub fn fetch(&self, paths: &[String]) -> Result<(Vec<String>, BTreeSet<FileIdentity>), SshError> {
        let (fetched, placed, _) = self.fetch_checked(paths, None, None)?;
        Ok((fetched, placed))
    }

    /// Snapshots the mirror's current state for `paths` so `fetch_checked`
    /// can detect independent external edits made while a remote build runs.
    fn snapshot_mirror_baseline(
        &self,
        paths: &[String],
    ) -> HashMap<String, Option<(FileIdentity, Option<String>)>> {
        let mut baseline = HashMap::new();
        for path in paths {
            if !RemoteSyncRules::is_safe_relative_path(path) {
                continue;
            }
            let state = self.contained_url(path, false).and_then(|url| {
                if !item_exists(&url) {
                    return None;
                }
                let id = file_identity(&url).ok().flatten()?.0;
                let hash = sha256_hex_file(&url);
                Some((id, hash))
            });
            baseline.insert(path.clone(), state);
        }
        baseline
    }

    /// A synced `Main.pdf` that the device has since dropped still holds the
    /// name of a build's first `main.pdf` in a mirror that ignores letter
    /// case, and `fetch_checked` refuses to land on it. Called after a build:
    /// where the device lists only the new spelling and the old copy here is
    /// as last synced, its record takes that spelling. Says why `required`
    /// could not; `None` when nothing holds its name or the build made none.
    #[cfg(any(windows, test))]
    fn adopt_output_case(&self, outputs: &[String], required: &str) -> Result<Option<String>, SshError> {
        let mut inner = lock(&self.inner);
        let root = self.mirror.root();
        let device = self.device_name();
        #[cfg(windows)]
        let clashing = is_clashing_path(&inner.clashing, required);
        #[cfg(not(windows))]
        let clashing = false;
        let held = manifest_key(&root, required, &inner.manifest);
        if held == required && !clashing {
            return Ok(None);
        }
        if self.probe(&[required.to_string()])?.get(required) == Some(&RemoteFileState::Absent) {
            return Ok(None);
        }
        if clashing {
            return Ok(Some(format!(
                "{required} was not downloaded: {device} has another file whose name differs only in letter case, and Windows can't hold both. Rename or delete one of them on {device}, then sync."
            )));
        }
        let (remote, dirs, _) = self.remote_hashes_and_dirs(&mut inner)?;
        let names: Vec<String> = remote.keys().cloned().chain(dirs.iter().map(|dir| format!("{dir}/"))).collect();
        let known = spellings(names.iter());
        for path in outputs {
            let old = manifest_key(&root, path, &inner.manifest);
            let listed_alone = remote.contains_key(path)
                && path
                    .match_indices('/')
                    .map(|(slash, _)| slash + 1)
                    .chain([path.len()])
                    .all(|end| known.get(&fold_case_bmp(&path[..end])) == Some(&Some(&path[..end])));
            if old == *path || !listed_alone || inner.conflicts.contains_key(&old) {
                continue;
            }
            let Some(base) = inner.manifest.get(&old).cloned() else { continue };
            if self.local_hash(&old).as_ref() != Some(&base) {
                continue;
            }
            inner.manifest.remove(&old);
            inner.manifest.insert(path.clone(), base);
            lock(&self.local_cache).remove(&old);
            let mut replaced = lock(&self.replaced_outputs);
            if let Some(record) = replaced.remove(&old) {
                replaced.insert(path.clone(), record);
            }
        }
        self.save_manifest(&mut inner)?;
        if inner.manifest.contains_key(required) {
            return Ok(None);
        }
        let reason = match (remote.contains_key(&held), remote.contains_key(required)) {
            (true, true) => format!(
                "{device} also has {held}, which differs only in letter case, and Windows can't hold both. Rename or delete one of them on {device}, then sync."
            ),
            (true, false) => format!(
                "{device} lists it as {held}, which differs only in letter case. Delete {held} on {device}, then build again."
            ),
            _ => format!(
                "the local copy still has {held}, which differs only in letter case. Sync the project, then build again."
            ),
        };
        Ok(Some(format!("{required} was not downloaded: {reason}")))
    }

    /// Downloads `paths` into the mirror. When `baseline` is provided, any
    /// path whose local mirror file changed since `baseline` is NOT
    /// overwritten: the external local edit stays intact and the downloaded
    /// remote output is preserved beside it (`<stem> (from remote build)<ext>`).
    /// When `rollback_baseline` is provided (from Stage 0 of a multi-stage
    /// build), `replaced_outputs` records that pre-build hash instead of the
    /// intermediate stage's hash.
    /// Returns `(fetched, placed_identities, preserved_conflicts)`.
    fn fetch_checked(
        &self,
        paths: &[String],
        baseline: Option<&HashMap<String, Option<(FileIdentity, Option<String>)>>>,
        rollback_baseline: Option<&HashMap<String, Option<String>>>,
    ) -> Result<(Vec<String>, BTreeSet<FileIdentity>, Vec<String>), SshError> {
        let mut inner = lock(&self.inner);
        let safe: Vec<String> = paths
            .iter()
            .filter(|path| RemoteSyncRules::is_safe_relative_path(path))
            .cloned()
            .collect();
        // Windows: names the mirror cannot hold, or ones folding onto a
        // sibling remote path, are skipped — a fetched output must never
        // land on another file's directory entry.
        #[cfg(windows)]
        let safe: Vec<String> = safe
            .into_iter()
            .filter(|path| {
                RemoteSyncRules::is_supported_local_path(path)
                    && !is_clashing_path(&inner.clashing, path)
                    // `Main.pdf` was synced before this build first made `main.pdf`.
                    && manifest_key(&self.mirror.root(), path, &inner.manifest) == *path
            })
            .collect();
        if safe.is_empty() {
            return Ok((Vec::new(), BTreeSet::new(), Vec::new()));
        }
        let _staging_cleanup = RemoveOnDrop(self.mirror.staging_dir());
        let staged = self.download_for_fetch(&safe)?;
        let mut fetched = Vec::new();
        let mut placed = BTreeSet::new();
        let mut preserved = Vec::new();
        self.commit_locally(&mut inner, |sync, inner| {
            for path in &safe {
                let Some(file) = staged.get(path) else { continue };
                let mut before = None;
                if let Some(expected_map) = baseline {
                    if let Some(expected) = expected_map.get(path) {
                        before = expected.as_ref().and_then(|(_, hash)| hash.clone());
                        let current = sync.contained_url(path, false).and_then(|url| {
                            if !item_exists(&url) {
                                return None;
                            }
                            let id = file_identity(&url).ok().flatten()?.0;
                            let hash = sha256_hex_file(&url);
                            Some((id, hash))
                        });
                        // What a sync wrote since (a pull from the Git panel
                        // during the build) matches the manifest; it is not
                        // the user's edit.
                        let synced = current
                            .as_ref()
                            .and_then(|(_, hash)| hash.as_ref())
                            .is_some_and(|hash| inner.manifest.get(path) == Some(hash));
                        if &current != expected && !synced {
                            // External edit landed in the mirror during the
                            // remote build: keep it untouched and preserve the
                            // remote output beside it.
                            if let Some(dest) = sync.contained_url(path, true) {
                                let sibling = unique_remote_build_copy_path(&dest);
                                let _ = std::fs::rename(&file.url, &sibling);
                            }
                            preserved.push(path.clone());
                            continue;
                        }
                    }
                }
                if let Some(original) = rollback_baseline.and_then(|map| map.get(path)) {
                    before = original.clone();
                }
                // A rename keeps the file's identity: what the build placed.
                if let Ok(Some((identity, _))) = file_identity(&file.url) {
                    placed.insert(identity);
                }
                sync.place(&file.url, path)?;
                // Excluded outputs (`.pitex-live/…`) are mirrored and
                // returned but never recorded — ordinary sync must not
                // track them as synced files.
                if !RemoteSyncRules::is_excluded_path(path) {
                    inner.manifest.insert(path.clone(), file.hash.clone());
                    // Only what a rollback puts back. shortcut: a copy made
                    // here by hand of exactly the PDF this build replaced is
                    // not uploaded either, until the next download or upload
                    // of the path.
                    if let Some(before) = before.filter(|before| restorable_output(path) && *before != file.hash) {
                        lock(&sync.replaced_outputs).insert(path.clone(), (before, file.hash.clone()));
                    }
                }
                inner.conflicts.remove(path);
                fetched.push(path.clone());
            }
            sync.save_manifest(inner)
        })?;
        Ok((fetched, placed, preserved))
    }

    /// Settles a conflict: `keep_local` uploads this computer's copy over
    /// the remote one, otherwise the remote copy replaces the local file
    /// (or removes it when the remote file is confirmed gone). Neither
    /// side is overwritten if it changed again after the choice was made
    /// (the call fails and the conflict stays). Returns the remaining
    /// conflicts.
    pub fn resolve(&self, path: &str, keep_local: bool) -> Result<Vec<String>, SshError> {
        if !RemoteSyncRules::is_safe_relative_path(path) {
            return Ok(self.report_conflicts(&lock(&self.inner)));
        }
        // Windows: a name the mirror cannot hold, or one folding onto a
        // remote sibling, can never be settled by picking a side — refuse
        // before any remote call writes or deletes a local file.
        #[cfg(windows)]
        {
            let problem = {
                let inner = lock(&self.inner);
                if !RemoteSyncRules::is_supported_local_path(path) {
                    Some(format!("{path} is not a name Windows can hold."))
                } else if is_clashing_path(&inner.clashing, path) {
                    Some(format!(
                        "{path} differs only in letter case from another remote file; Windows can't hold both."
                    ))
                } else {
                    None
                }
            };
            if let Some(message) = problem {
                return Err(SshError::Remote { status: -1, message });
            }
        }
        // The local version the user chose against — taken before queueing
        // behind another transfer, so a save made meanwhile is not lost.
        let mine = self.local_hash(path);
        let mine_unhashable = mine.is_none() && self.local_unhashable(path);
        let mine_unhashable_id = if mine_unhashable {
            self.contained_url(path, false)
                .and_then(|url| file_identity(&url).ok().flatten())
        } else {
            None
        };
        let mut inner = lock(&self.inner);
        let state = self
            .probe(&[path.to_string()])?
            .get(path)
            .cloned()
            .unwrap_or(RemoteFileState::Unavailable);
        if state == RemoteFileState::Unavailable {
            return Err(SshError::Remote {
                status: -1,
                message: format!("{path} cannot be read on {}.", self.device_name()),
            });
        }
        if keep_local {
            if mine.is_none() {
                if self.contained_url(path, false).is_some_and(|url| item_exists(&url)) {
                    return Err(SshError::Remote {
                        status: -1,
                        message: format!(
                            "Could not upload {path} to {}: an SSH project only syncs regular files under 50 MB.",
                            self.device_name()
                        ),
                    });
                }
                // Deleted here. Deletions are not sent to the device, so
                // the device's copy becomes the baseline and stays put.
                if let RemoteFileState::File(hash) = &state {
                    inner.manifest.insert(path.to_string(), hash.clone());
                } else {
                    inner.manifest.remove(path);
                }
            } else {
                let mut expected = HashMap::new();
                if let RemoteFileState::File(hash) = &state {
                    expected.insert(path.to_string(), hash.clone());
                }
                match self.upload(&[path.to_string()], &expected)?.get(path) {
                    Some(UploadOutcome::Stored(hash, _)) => {
                        inner.manifest.insert(path.to_string(), hash.clone());
                        lock(&self.replaced_outputs).remove(path);
                    }
                    Some(UploadOutcome::Conflict) => {
                        return Err(SshError::Remote {
                            status: -1,
                            message: format!(
                                "{path} changed on {} again — try again.",
                                self.device_name()
                            ),
                        });
                    }
                    Some(UploadOutcome::Unsupported) => {
                        return Err(SshError::Remote {
                            status: -1,
                            message: format!("Could not upload {path} to {}: its folder refused a hard link (a filesystem without them, or out of space or quota), and Pitex only replaces files that way.", self.device_name()),
                        });
                    }
                    Some(UploadOutcome::Oversized) => {
                        return Err(SshError::Remote {
                            status: -1,
                            message: format!(
                                "Could not upload {path} to {}: an SSH project only syncs regular files under 50 MB.",
                                self.device_name()
                            ),
                        });
                    }
                    Some(UploadOutcome::Failed) | None => {
                        return Err(SshError::Remote {
                            status: -1,
                            message: format!(
                                "Could not upload {path} to {}.",
                                self.device_name()
                            ),
                        });
                    }
                }
            }
            inner.conflicts.remove(path);
            self.save_manifest(&mut inner)?;
            return Ok(self.report_conflicts(&inner));
        }
        let changed_here = || SshError::Remote {
            status: -1,
            message: format!("{path} was saved here meanwhile — try again."),
        };
        if state == RemoteFileState::Absent {
            self.commit_locally(&mut inner, |sync, inner| {
                sync.drop_local_cache(path);
                let current = sync.local_hash(path);
                let current_unhashable = current.is_none() && sync.local_unhashable(path);
                let current_unhashable_id = if current_unhashable {
                    sync.contained_url(path, false)
                        .and_then(|url| file_identity(&url).ok().flatten())
                } else {
                    None
                };
                if current != mine
                    || current_unhashable != mine_unhashable
                    || (mine_unhashable && current_unhashable_id != mine_unhashable_id)
                {
                    return Err(changed_here());
                }
                if let Some(url) = sync.contained_url(path, false) {
                    if item_exists(&url) {
                        std::fs::remove_file(&url).map_err(|e| SshError::Remote {
                            status: -1,
                            message: e.to_string(),
                        })?;
                    }
                }
                inner.manifest.remove(path);
                sync.drop_local_cache(path);
                inner.conflicts.remove(path);
                sync.save_manifest(inner)
            })?;
        } else {
            let _staging_cleanup = RemoveOnDrop(self.mirror.staging_dir());
            let staged = self.download(&[path.to_string()], false)?;
            let Some(file) = staged.get(path) else {
                return Err(SshError::Remote {
                    status: -1,
                    message: format!("{path} could not be downloaded."),
                });
            };
            if state != RemoteFileState::File(file.hash.clone()) {
                return Err(SshError::Remote {
                    status: -1,
                    message: format!("{path} changed on {} again — try again.", self.device_name()),
                });
            }
            self.commit_locally(&mut inner, |sync, inner| {
                sync.drop_local_cache(path);
                let current = sync.local_hash(path);
                let current_unhashable = current.is_none() && sync.local_unhashable(path);
                let current_unhashable_id = if current_unhashable {
                    sync.contained_url(path, false)
                        .and_then(|url| file_identity(&url).ok().flatten())
                } else {
                    None
                };
                if current != mine
                    || current_unhashable != mine_unhashable
                    || (mine_unhashable && current_unhashable_id != mine_unhashable_id)
                {
                    return Err(changed_here());
                }
                sync.place(&file.url, path)?;
                inner.manifest.insert(path.to_string(), file.hash.clone());
                sync.remember_local_hash(path, &file.hash);
                inner.conflicts.remove(path);
                sync.save_manifest(inner)
            })?;
        }
        Ok(self.report_conflicts(&inner))
    }

    /// The remote counterpart of a local path inside the mirror.
    pub fn remote_path(&self, url: &Path) -> Option<String> {
        // Compare like with like: `canonicalize`/`resolved` can leave a
        // verbatim `\\?\` root, which a plain local path never starts with.
        let root = deverbatim(standardize(&self.mirror.root()));
        let path = deverbatim(standardize(url));
        if path == root {
            return Some(self.remote_root().to_string());
        }
        let rest = path.strip_prefix(&root).ok()?;
        if rest.as_os_str().is_empty() {
            return None;
        }
        // The remote path is `/`-separated on every platform.
        let relative = rest
            .components()
            .map(|c| c.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/");
        Some(format!(
            "{}/{}",
            self.remote_root().trim_end_matches('/'),
            relative
        ))
    }

    /// Creates an empty file on the device (refusing to overwrite an existing
    /// entry on either the local mirror or the device) and mirrors it locally
    /// with an updated manifest entry.
    pub fn create_file(&self, path: &str) -> Result<(), SshError> {
        self.validate_destination(path)?;
        let mut inner = lock(&self.inner);
        if self.contained_url(path, false).is_some_and(|local| item_exists(&local)) {
            return Err(SshError::Remote {
                status: 17,
                message: format!("{path} already exists in the local copy."),
            });
        }
        let script = format!(
            "cd -- \"$1\" || exit 3; {ancestry}; p=$2; \
             a \"$p\" || [ $? = 2 ] || exit 11; \
             [ -e \"./$p\" ] || [ -L \"./$p\" ] && exit 17; \
             case $p in */*) mkdir -p -- \"./${{p%/*}}\" || exit 12 ;; esac; \
             (set -C; : > \"./$p\") 2>/dev/null || exit 17",
            ancestry = remote_scripts::ANCESTRY_FN
        );
        let result = self.client.run(
            &script,
            &[self.remote_root().to_string(), path.to_string()],
            None,
            None,
        )?;
        self.check_workspace_status(&result, path, "create")?;
        let hash = sha256_hex(b"");
        self.commit_locally(&mut inner, |sync, inner| {
            let local = sync.contained_url(path, true).ok_or_else(|| SshError::Remote {
                status: -1,
                message: format!("{path} is not a valid mirror path."),
            })?;
            if let Some(parent) = local.parent() {
                std::fs::create_dir_all(parent).map_err(remote_io)?;
            }
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&local)
                .map_err(remote_io)?;
            sync.drop_local_cache(path);
            inner.manifest.insert(path.to_string(), hash.clone());
            inner.conflicts.remove(path);
            sync.save_manifest(inner)
        })
    }

    /// Creates a directory on the device (refusing to overwrite an existing
    /// local entry or non-directory remote entry; adopting an existing real
    /// remote directory that is not yet in the mirror) and mirrors it locally.
    pub fn create_directory(&self, path: &str) -> Result<(), SshError> {
        self.validate_destination(path)?;
        if self.contained_url(path, false).is_some_and(|local| item_exists(&local)) {
            return Err(SshError::Remote {
                status: 17,
                message: format!("{path} already exists in the local copy."),
            });
        }
        self.push_directory(path)
    }

    /// Makes the folder `path` of the local copy on the device too (adopting
    /// a real folder already there): a folder copied in here, even an empty
    /// one, reaches the device, which uploading its files alone would miss.
    pub fn push_directory(&self, path: &str) -> Result<(), SshError> {
        self.validate_destination(path)?;
        let mut inner = lock(&self.inner);
        let script = format!(
            "cd -- \"$1\" || exit 3; {ancestry}; p=$2; \
             a \"$p\" || [ $? = 2 ] || exit 11; \
             if [ -d \"$p\" ] && [ ! -L \"$p\" ]; then exit 0; fi; \
             [ -e \"$p\" ] || [ -L \"$p\" ] && exit 17; \
             mkdir -p -- \"$p\" || exit 12",
            ancestry = remote_scripts::ANCESTRY_FN
        );
        let result = self.client.run(
            &script,
            &[self.remote_root().to_string(), path.to_string()],
            None,
            None,
        )?;
        self.check_workspace_status(&result, path, "create folder")?;
        inner.device_dirs.insert(path.to_string());
        self.commit_locally(&mut inner, |sync, _inner| {
            let local = sync.contained_url(path, true).ok_or_else(|| SshError::Remote {
                status: -1,
                message: format!("{path} is not a valid mirror path."),
            })?;
            std::fs::create_dir_all(&local).map_err(remote_io)
        })
    }

    /// Moves or renames a file or directory on the device and updates the local
    /// mirror and manifest keys. When `replace` is given and the destination
    /// exists, the existing remote entry is staged, verified against the
    /// manifest's recorded hashes, and moved to remote Trash (never permanently
    /// deleted; restored if it changed on the device). Files of the replaced
    /// entry that sync cannot hold were never on the device; they go to the
    /// local Trash that `replace` holds.
    pub fn move_entry(&self, from: &str, to: &str, replace: Option<&LocalTrash<'_>>) -> Result<(), SshError> {
        let local_trash = replace;
        self.validate_workspace_path(from)?;
        self.validate_destination(to)?;
        // A destination holding the source would go to the Trash with it.
        if from == to || is_descendant_rel(to, from) || is_descendant_rel(from, to) {
            return Err(SshError::Remote {
                status: -1,
                message: format!("Cannot move {from} into {to}."),
            });
        }
        let mut inner = lock(&self.inner);
        let case_only = cfg!(windows) && names_fold_together(from, to)
            && self.contained_url(from, false).zip(self.contained_url(to, false))
                .is_some_and(|(a, b)| is_same_file(&a, &b));
        // A new spelling of one entry displaces nothing.
        let replace = local_trash.is_some() && !case_only;
        // The entry to displace keeps its own spelling; the incoming one takes
        // the requested name in the same folder.
        let existing = if replace { self.existing_spelling(&inner, to) } else { to.to_string() };
        let landing = existing[..existing.rfind('/').map_or(0, |slash| slash + 1)].to_string() + to.rsplit('/').next().unwrap_or(to);
        let to = landing.as_str();
        if existing != to {
            let (source, held) = (fold_case_bmp(from), fold_case_bmp(&existing));
            if source == held || is_descendant_rel(&source, &held) {
                return Err(SshError::Remote {
                    status: -1,
                    message: format!("Cannot move {from} into {to}."),
                });
            }
        }
        let baseline = if replace {
            Some(self.displacement_baseline(&inner, &existing)?)
        } else {
            if !case_only && self.contained_url(to, false).is_some_and(|local| item_exists(&local)) {
                return Err(SshError::Remote {
                    status: 17,
                    message: format!("{to} already exists in the local copy."),
                });
            }
            None
        };
        let result = if replace {
            let (mode, expected_stdin) = self.expected_displaced_spec(&inner, &existing, true);
            let script = Self::verified_move_replace_script();
            self.client.run(
                &script,
                &[
                    self.remote_root().to_string(),
                    from.to_string(),
                    to.to_string(),
                    mode.to_string(),
                    existing.clone(),
                ],
                Some(expected_stdin.as_bytes()),
                None,
            )?
        } else if names_fold_together(from, to) && Path::new(from).parent() == Path::new(to).parent() {
            self.client.run(
                &Self::case_rename_script(),
                &[self.remote_root().to_string(), from.to_string(), to.to_string()],
                None,
                None,
            )?
        } else {
            let script = format!(
                "cd -- \"$1\" || exit 3; {ancestry}; {mv_nx}; f=$2; t=$3; \
                 a \"$f\" || exit 11; [ -e \"./$f\" ] || [ -L \"./$f\" ] || exit 14; \
                 a \"$t\" || [ $? = 2 ] || exit 11; \
                 [ -e \"./$t\" ] || [ -L \"./$t\" ] && exit 17; \
                 case $t in */*) mkdir -p -- \"./${{t%/*}}\" || exit 12 ;; esac; \
                 mv_nx \"./$f\" \"./$t\" || {{ r=$?; [ \"$r\" = 17 ] && exit 17; exit 13; }}",
                ancestry = remote_scripts::ANCESTRY_FN,
                mv_nx = Self::MV_NX_FN
            );
            self.client.run(
                &script,
                &[self.remote_root().to_string(), from.to_string(), to.to_string()],
                None,
                None,
            )?
        };
        self.note_trashed(&result, &existing);
        self.check_workspace_status_pair(&result, from, to, "move")?;
        self.commit_locally(&mut inner, |sync, inner| {
            let local_from = sync.contained_url(from, false);
            let local_to = sync.contained_url(to, true).ok_or_else(|| SshError::Remote {
                status: -1,
                message: format!("{to} is not a valid mirror path."),
            })?;
            if let Some(parent) = local_to.parent() {
                std::fs::create_dir_all(parent).map_err(remote_io)?;
            }
            if let Some((before, trash)) = baseline.zip(local_trash) {
                sync.discard_mirror_entry(inner, &existing, before, false, trash)?;
            }
            if let Some(local_from) = local_from.filter(|path| item_exists(path)) {
                if case_only {
                    rename_case(&local_from, &local_to).map_err(remote_io)?;
                } else {
                    rename_noreplace(&local_from, &local_to).map_err(remote_io)?;
                }
            }
            if replace {
                remove_prefix_from_map(&mut inner.manifest, &existing);
                remove_prefix_from_map(&mut inner.conflicts, &existing);
                remove_prefix_from_map(&mut inner.remote_stats, &existing);
                remove_prefix_from_set(&mut inner.device_dirs, &existing);
                remove_prefix_from_map(&mut lock(&sync.local_cache), &existing);
                remove_prefix_from_map(&mut lock(&sync.replaced_outputs), &existing);
            }
            remap_manifest_prefix(&mut inner.manifest, from, to);
            remap_map_prefix(&mut inner.conflicts, from, to);
            remap_map_prefix(&mut inner.remote_stats, from, to);
            remap_set_prefix(&mut inner.device_dirs, from, to);
            remap_map_prefix(&mut lock(&sync.local_cache), from, to);
            remap_map_prefix(&mut lock(&sync.replaced_outputs), from, to);
            sync.save_manifest(inner)
        })
    }

    /// Duplicates a file or directory on the device (never overwriting an
    /// existing destination) and mirrors the copy locally.
    pub fn duplicate_entry(&self, from: &str, to: &str) -> Result<(), SshError> {
        self.validate_workspace_path(from)?;
        self.validate_destination(to)?;
        if from == to || is_descendant_rel(to, from) {
            return Err(SshError::Remote {
                status: -1,
                message: format!("Cannot duplicate {from} into {to}."),
            });
        }
        let mut inner = lock(&self.inner);
        if self.contained_url(to, false).is_some_and(|local| item_exists(&local)) {
            return Err(SshError::Remote {
                status: 17,
                message: format!("{to} already exists in the local copy."),
            });
        }
        let script = format!(
            "cd -- \"$1\" || exit 3; {ancestry}; f=$2; t=$3; \
             a \"$f\" || exit 11; [ -e \"./$f\" ] || [ -L \"./$f\" ] || exit 14; \
             a \"$t\" || [ $? = 2 ] || exit 11; \
             [ -e \"./$t\" ] || [ -L \"./$t\" ] && exit 17; \
             case $t in */*) mkdir -p -- \"./${{t%/*}}\" || exit 12 ;; esac; \
             cp -Rp -- \"./$f\" \"./$t\" || exit 13",
            ancestry = remote_scripts::ANCESTRY_FN
        );
        let result = self.client.run(
            &script,
            &[self.remote_root().to_string(), from.to_string(), to.to_string()],
            None,
            None,
        )?;
        self.check_workspace_status_pair(&result, from, to, "duplicate")?;
        self.commit_locally(&mut inner, |sync, inner| {
            let local_from = sync.contained_url(from, false);
            let local_to = sync.contained_url(to, true).ok_or_else(|| SshError::Remote {
                status: -1,
                message: format!("{to} is not a valid mirror path."),
            })?;
            if let Some(parent) = local_to.parent() {
                std::fs::create_dir_all(parent).map_err(remote_io)?;
            }
            if let Some(local_from) = local_from.filter(|path| item_exists(path)) {
                copy_mirror_recursive(&local_from, &local_to)?;
            } else if item_exists(&local_to) {
                return Err(SshError::Remote {
                    status: 17,
                    message: format!("{to} already exists in the local copy."),
                });
            }
            copy_map_prefix(&mut inner.manifest, from, to);
            copy_map_prefix(&mut lock(&sync.replaced_outputs), from, to);
            sync.save_manifest(inner)
        })
    }

    /// Moves a file or directory on the device to the device's Trash (via
    /// `gio trash`, `trash-put`, or macOS Finder). Never permanently deletes:
    /// if the remote host has no Trash tool, returns an explicit error and
    /// leaves both remote and local copies intact. What exists only in the
    /// mirror (an entry the device does not have, a file sync cannot hold)
    /// goes to `local_trash`, this computer's Trash.
    pub fn trash_entry(&self, path: &str, local_trash: &LocalTrash<'_>) -> Result<(), SshError> {
        self.trash(path, false, local_trash)
    }

    /// `trash_entry` for an entry a Replace prompt showed: refused when the
    /// device no longer holds what the mirror last recorded there.
    pub fn trash_replaced_entry(&self, path: &str, local_trash: &LocalTrash<'_>) -> Result<(), SshError> {
        self.trash(path, true, local_trash)
    }

    fn trash(&self, path: &str, as_shown: bool, local_trash: &LocalTrash<'_>) -> Result<(), SshError> {
        self.validate_workspace_path(path)?;
        let mut inner = lock(&self.inner);
        // `requested` is the name the incoming item takes afterwards.
        let requested = path;
        let existing = if as_shown { self.existing_spelling(&inner, path) } else { path.to_string() };
        let path = existing.as_str();
        let before = self.displacement_baseline(&inner, path)?;
        let (mode, expected_stdin) = self.expected_displaced_spec(&inner, path, as_shown);
        let result = self.client.run(
            &Self::verified_trash_script(),
            &[self.remote_root().to_string(), path.to_string(), mode.to_string(), requested.to_string()],
            Some(expected_stdin.as_bytes()),
            None,
        )?;
        self.note_trashed(&result, path);
        // Not on the device: the mirror holds the only copy.
        let local_only = !as_shown && result.status == 14;
        if !local_only {
            self.check_workspace_status_pair(&result, path, requested, "move to Trash")?;
        }
        self.commit_locally(&mut inner, |sync, inner| {
            sync.discard_mirror_entry(inner, path, before, local_only, local_trash)?;
            remove_prefix_from_map(&mut inner.manifest, path);
            remove_prefix_from_map(&mut inner.conflicts, path);
            remove_prefix_from_map(&mut inner.remote_stats, path);
            remove_prefix_from_set(&mut inner.device_dirs, path);
            remove_prefix_from_map(&mut lock(&sync.local_cache), path);
            remove_prefix_from_map(&mut lock(&sync.replaced_outputs), path);
            sync.save_manifest(inner)
        })
    }

    /// Build → Clean on the device: removes generated outputs under the
    /// remote root. A path ending in `/` is a folder (minted's cache) and goes
    /// with its contents; any other path must be a regular file. Links, and
    /// paths behind a link or a missing folder, are left alone. The listed
    /// paths leave the manifest, so the next sync does not treat them as
    /// local deletions; one the device kept is downloaded again. A listed
    /// output the device could not remove stays in the manifest and is
    /// reported as an error naming it.
    pub fn remove_build_outputs(&self, paths: &[String]) -> Result<(), SshError> {
        let safe: Vec<&str> = paths
            .iter()
            .map(String::as_str)
            .filter(|p| {
                let path = p.strip_suffix('/').unwrap_or(p);
                let live_stem_dir = p.ends_with('/')
                    && path
                        .strip_prefix(".pitex-live/")
                        .is_some_and(|stem| !stem.is_empty() && !stem.contains('/'));
                RemoteSyncRules::is_safe_relative_path(path)
                    && (!RemoteSyncRules::is_excluded_path(path) || live_stem_dir)
            })
            .collect();
        if safe.is_empty() {
            return Ok(());
        }
        let mut inner = lock(&self.inner);
        // `u` is true when a real folder on the way (reached before any link)
        // cannot be searched: the output may be there, so it is reported.
        let script = format!(
            "cd -- \"$1\" || exit 3; {ancestry}; \
             u() {{ q=.; z=$1; while :; do case $z in */*) q=$q/${{z%%/*}}; z=${{z#*/}} ;; *) return 1 ;; esac; \
             [ -L \"$q\" ] && return 1; [ -d \"$q\" ] || return 1; [ -x \"$q\" ] || return 0; done; }}; \
             while IFS= read -r p; do case $p in \
             /*|..|../*|*/..|*/../*) ;; \
             */) d=${{p%/}}; if a \"$d\"; then [ -d \"$d\" ] && [ ! -L \"$d\" ] && {{ rm -rf -- \"$d\" || printf '%s\\n' \"$p\"; }}; \
             elif u \"$d\"; then printf '%s\\n' \"$p\"; fi ;; \
             *) if a \"$p\"; then [ -f \"$p\" ] && [ ! -L \"$p\" ] && {{ rm -f -- \"$p\" || printf '%s\\n' \"$p\"; }}; \
             elif u \"$p\"; then printf '%s\\n' \"$p\"; fi ;; \
             esac; done; exit 0",
            ancestry = remote_scripts::ANCESTRY_FN
        );
        let input: String = safe.iter().map(|p| format!("{p}\n")).collect();
        let result = self
            .client
            .run(&script, &[self.remote_root().to_string()], Some(input.as_bytes()), None)
            .and_then(|result| {
                self.check_workspace_status(&result, self.remote_root(), "clean build outputs in")?;
                Ok(result)
            });
        // The records of a listed path follow what is still in the mirror,
        // whether or not the device removed it (MAC-21) or could be reached:
        // a copy still here keeps its baseline, so a later device change
        // downloads instead of conflicting, and a device copy that survived
        // is fetched again once the copy here is gone.
        let bares: Vec<&str> = safe.iter().map(|p| p.strip_suffix('/').unwrap_or(p)).collect();
        let listed = |key: &str| bares.iter().any(|bare| key == *bare || is_descendant_rel(key, bare));
        let mut local_cache = lock(&self.local_cache);
        let gone: Vec<String> = inner
            .manifest
            .keys()
            .chain(local_cache.keys())
            .chain(inner.remote_stats.keys())
            .chain(inner.conflicts.keys())
            .filter(|key| listed(key))
            .filter(|key| !self.contained_url(key, false).is_some_and(|url| item_exists(&url)))
            .cloned()
            .collect();
        for key in &gone {
            inner.manifest.remove(key);
            inner.conflicts.remove(key);
            inner.remote_stats.remove(key);
            local_cache.remove(key);
        }
        drop(local_cache);
        self.save_manifest(&mut inner)?;
        let stdout = result?.stdout_text();
        let kept: Vec<&str> = stdout.lines().filter(|line| safe.contains(line)).collect();
        if kept.is_empty() {
            return Ok(());
        }
        Err(SshError::Remote {
            status: 1,
            message: format!("Could not remove {} on {}.", kept.join(", "), self.device_name()),
        })
    }

    /// Interactive `ssh` command line opening a login shell in `relative_dir`
    /// under `remote_root` (or `remote_root` itself when `None`), quoted for
    /// the local terminal shell dialect.
    pub fn interactive_shell_command(
        &self,
        relative_dir: Option<&str>,
        shell: LocalShell,
    ) -> Result<String, SshError> {
        let target = match relative_dir.filter(|d| !d.is_empty()) {
            Some(rel) => {
                self.validate_workspace_path(rel)?;
                format!("{}/{}", self.remote_root().trim_end_matches('/'), rel)
            }
            None => self.remote_root().to_string(),
        };
        if target.chars().any(|c| c == '\r' || c == '\n' || c == '\0') {
            return Err(SshError::Remote {
                status: -1,
                message: "Remote directory contains control characters.".into(),
            });
        }
        let conn = &self.mirror.project.connection;
        let ssh_cmd: String = match shell {
            LocalShell::Wsl => "ssh.exe".into(),
            LocalShell::Cmd | LocalShell::PowerShell => trusted_windows_ssh_executable(),
            LocalShell::Posix => "ssh".into(),
        };
        let mut argv: Vec<String> = vec![ssh_cmd, "-t".into(), "-o".into(), "RemoteCommand=none".into()];
        if let Some(port) = conn.port {
            argv.push("-p".into());
            argv.push(port.to_string());
        }
        if let Some(key) = &conn.identity_file {
            if !key.is_empty() {
                let expanded = expand_tilde(key);
                if expanded.chars().any(|c| c == '\r' || c == '\n' || c == '\0') {
                    return Err(SshError::Remote {
                        status: -1,
                        message: "SSH identity file path contains control characters.".into(),
                    });
                }
                argv.push("-i".into());
                argv.push(expanded);
                argv.push("-o".into());
                argv.push("IdentitiesOnly=yes".into());
            }
        }
        let target_host = match &conn.user {
            Some(u) if !u.is_empty() => format!("{u}@{}", conn.destination),
            _ => conn.destination.clone(),
        };
        if target_host.chars().any(|c| c == '\r' || c == '\n' || c == '\0') {
            return Err(SshError::Remote {
                status: -1,
                message: "SSH destination contains control characters.".into(),
            });
        }
        argv.push("--".into());
        argv.push(target_host);
        argv.push(remote_login_command(&target));
        format_local_shell_command(&argv, shell)
    }

    /// `validate_workspace_path` for a name about to be created: a further
    /// spelling of a name Windows cannot tell apart would never sync. Trash
    /// and Rename must still reach the clashing names to resolve them.
    fn validate_destination(&self, path: &str) -> Result<(), SshError> {
        self.validate_workspace_path(path)?;
        #[cfg(windows)]
        if is_clashing_path(&lock(&self.inner).clashing, path) {
            return Err(SshError::Remote {
                status: -1,
                message: format!("{path} differs only in letter case from another remote file; Windows can't hold both."),
            });
        }
        Ok(())
    }

    fn validate_workspace_path(&self, path: &str) -> Result<(), SshError> {
        if !RemoteSyncRules::is_safe_relative_path(path)
            || RemoteSyncRules::is_excluded_path(path)
        {
            return Err(SshError::Remote {
                status: -1,
                message: format!("{path} is not a valid project path."),
            });
        }
        #[cfg(windows)]
        if !RemoteSyncRules::is_supported_local_path(path) {
            return Err(SshError::Remote {
                status: -1,
                message: format!("{path} is not a valid filename on Windows."),
            });
        }
        Ok(())
    }

    /// The name under which the device holds the entry `path` addresses here:
    /// on a file system that ignores letter case `Plot.pdf` can be the synced
    /// `plot.pdf`. Names the device tells apart, and two real entries here
    /// (hard links too), keep the spelling asked for.
    fn existing_spelling(&self, inner: &SyncInner, path: &str) -> String {
        #[cfg(windows)]
        if is_clashing_path(&inner.clashing, path) {
            return path.to_string();
        }
        let folders: Vec<String> = inner.device_dirs.iter().map(|dir| format!("{dir}/")).collect();
        let known = spellings(inner.manifest.keys().chain(&folders));
        let root = self.mirror.root();
        let same_entry = |old: &str, new: &str| {
            let (old, new) = (join_relative(&root, old), join_relative(&root, new));
            is_same_file(&old, &new) && is_only_spelling(&new)
        };
        let file = respelled_with(path, &known, same_entry);
        respelled_with(&format!("{file}/"), &known, same_entry).trim_end_matches('/').to_string()
    }

    /// The device's Trash took `path` from a temporary folder, so that is the
    /// place it recorded.
    fn note_trashed(&self, result: &SshCommandResult, path: &str) {
        if result.stdout_text().lines().any(|line| line == "T/") {
            lock(&self.trashed).push(path.to_string());
        }
    }

    /// The device paths of the entries moved to the device's Trash since the
    /// last call, for the user who restores one: the Trash cannot record them.
    pub fn take_trashed_places(&self) -> Vec<String> {
        let root = self.remote_root().trim_end_matches('/');
        std::mem::take(&mut *lock(&self.trashed)).iter().map(|path| format!("{root}/{path}")).collect()
    }

    /// Inventory the actual directory entries. Sync exclusions, native names
    /// without a UTF-8 spelling and links never prove a second copy exists.
    fn displacement_baseline(&self, inner: &SyncInner, path: &str) -> Result<Displacement, SshError> {
        let mut before = Displacement::default();
        let Some(root) = self.contained_url(path, false) else { return Ok(before) };
        let mut root_exists = false;
        let mut stack = vec![(root.clone(), path.to_string())];
        while let Some((url, key)) = stack.pop() {
            let meta = match std::fs::symlink_metadata(&url) {
                Ok(meta) => meta,
                Err(e) if url == root && e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(remote_io(e)),
            };
            if url == root {
                root_exists = true;
            }
            if is_reparse_point(&meta) {
                before.local_only.push(url);
            } else if meta.is_dir() {
                let mut has_children = false;
                for entry in std::fs::read_dir(&url).map_err(remote_io)? {
                    let entry = entry.map_err(remote_io)?;
                    has_children = true;
                    match entry.file_name().to_str() {
                        Some(name) if RemoteSyncRules::is_safe_relative_path(name) && !RemoteSyncRules::is_excluded(name) => {
                            stack.push((entry.path(), format!("{key}/{name}")));
                        }
                        _ => before.local_only.push(entry.path()),
                    }
                }
                if has_children {
                    ensure_dir_writable(&url)?;
                }
                before.directories.insert(url);
            } else if !meta.is_file() || meta.len() >= RemoteSyncRules::MAXIMUM_FILE_SIZE {
                before.local_only.push(url);
            } else {
                // Read raw bytes: a restored PDF may count as synced for Save
                // without having a byte-identical copy on the device.
                self.drop_local_cache(&key);
                let hash = sha256_hex(&std::fs::read(&url).map_err(remote_io)?);
                if inner.manifest.get(&key) != Some(&hash) {
                    return Err(SshError::Remote {
                        status: -1,
                        message: format!("{key} has unuploaded changes. Save or sync first."),
                    });
                }
                before.files.insert(url);
            }
        }
        if root_exists {
            if let Some(parent) = root.parent() {
                ensure_dir_writable(parent)?;
            }
        }
        before.local_only.sort();
        Ok(before)
    }

    /// Called under the write gate, after the device request. The manifest
    /// stayed locked throughout, so both inventories prove the same bytes.
    fn discard_mirror_entry(
        &self,
        inner: &SyncInner,
        path: &str,
        mut before: Displacement,
        local_only: bool,
        trash: &LocalTrash<'_>,
    ) -> Result<(), SshError> {
        let verify = |expected: &Displacement| {
            let current = self.displacement_baseline(inner, path).map_err(|error| SshError::Remote {
                status: -1,
                message: format!("Kept {path} here after the device operation. {error}"),
            })?;
            if &current != expected {
                return Err(SshError::Remote {
                    status: -1,
                    message: format!("{path} changed here during the device operation. Kept the local copy."),
                });
            }
            Ok(())
        };
        verify(&before)?;
        if local_only {
            if let Some(url) = self.contained_url(path, false).filter(|url| item_exists(url)) {
                trash(&[url]).map_err(local_trash_error)?;
            }
            return Ok(());
        }
        if !before.local_only.is_empty() {
            trash(&before.local_only).map_err(local_trash_error)?;
            before.local_only.clear();
            verify(&before)?;
        }
        for file in before.files {
            std::fs::remove_file(file).map_err(remote_io)?;
        }
        // Never recursively unlink entries that appeared after the scan.
        for dir in before.directories.into_iter().rev() {
            std::fs::remove_dir(dir).map_err(remote_io)?;
        }
        Ok(())
    }

    /// Builds the `(mode, stdin)` specification for atomic verified
    /// displacement of `target` on the device:
    /// - `"F"` with `<hash>\n` for a manifest-recorded regular file;
    /// - `"D"` with sorted `<hash> <rel>\n` lines for a synced or empty folder;
    /// - `"L"` for an unmanifested symlink/reparse point;
    /// - `"B"` for an unmanifested oversized (`>= MAXIMUM_FILE_SIZE`) regular file;
    /// - `"U"` (when `!as_shown` and absent locally) for a device-only symlink,
    ///   oversized file, or empty folder (still refusing `< 50 MB` unsynced files).
    fn expected_displaced_spec(
        &self,
        inner: &SyncInner,
        target: &str,
        as_shown: bool,
    ) -> (&'static str, String) {
        if let Some(hash) = inner.manifest.get(target) {
            return ("F", format!("{hash}\n"));
        }
        let prefix = format!("{target}/");
        let mut entries: Vec<(&str, &str)> = inner
            .manifest
            .iter()
            .filter_map(|(p, h)| p.strip_prefix(&prefix).map(|rel| (rel, h.as_str())))
            .collect();
        if !entries.is_empty() {
            entries.sort_by_key(|(rel, _)| *rel);
            let mut stdin = String::new();
            for (rel, hash) in entries {
                stdin.push_str(hash);
                stdin.push(' ');
                stdin.push_str(rel);
                stdin.push('\n');
            }
            return ("D", stdin);
        }
        if let Some(local) = self.contained_url(target, false) {
            match std::fs::symlink_metadata(&local) {
                Ok(meta) => {
                    if meta.file_type().is_symlink() || is_reparse_point(&meta) {
                        return ("L", String::new());
                    }
                    if meta.is_file() && meta.len() >= RemoteSyncRules::MAXIMUM_FILE_SIZE {
                        return ("B", String::new());
                    }
                    return ("D", String::new());
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound && !as_shown => {
                    return ("U", String::new());
                }
                Err(_) => return ("D", String::new()),
            }
        }
        if !as_shown {
            ("U", String::new())
        } else {
            ("D", String::new())
        }
    }

    /// POSIX sh no-clobber move helper: prefixes relative paths with `./`,
    /// uses atomic `ln` + `-ef` + `rm` for regular files (failing with 17 on
    /// concurrent destination creation), and guards non-file/linkless moves.
    const MV_NX_FN: &'static str = r#"mv_nx() { case $1 in /*|./*) u=$1 ;; *) u=./$1 ;; esac; case $2 in /*|./*) v=$2 ;; *) v=./$2 ;; esac; [ ! -e "$v" ] && [ ! -L "$v" ] || return 17; if [ -f "$u" ] && [ ! -L "$u" ] && ln -- "$u" "$v" 2>/dev/null; then if [ "$v" -ef "$u" ]; then rm -f -- "$u" || { rm -f -- "$v"; return 1; }; return 0; else rm -f -- "$v/${u##*/}"; return 17; fi; fi; [ ! -e "$v" ] && [ ! -L "$v" ] || return 17; mv -- "$u" "$v"; }"#;

    /// Renames `$2` to `$3`, which differs only in letter case. A device
    /// that ignores case finds the entry under both names, so the folder's
    /// listing decides: a further entry of the new name (a hard link too) or
    /// a link is refused. The one entry goes through a fresh folder beside
    /// it, and back when its new name got taken.
    fn case_rename_script() -> String {
        format!(
            "cd -- \"$1\" || exit 3; {ancestry}; {mv_nx}; f=$2; t=$3; \
             a \"$f\" || exit 11; [ -e \"./$f\" ] || [ -L \"./$f\" ] || exit 14; \
             if [ ! -e \"./$t\" ] && [ ! -L \"./$t\" ]; then \
               mv_nx \"./$f\" \"./$t\" || {{ r=$?; [ \"$r\" = 17 ] && exit 17; exit 13; }}; exit 0; \
             fi; \
             [ ! -L \"./$f\" ] && [ ! -L \"./$t\" ] && [ \"./$f\" -ef \"./$t\" ] || exit 17; \
             case $f in */*) d=./${{f%/*}} ;; *) d=. ;; esac; b=${{f##*/}}; n=${{t##*/}}; sf=; st=; \
             for e in \"$d\"/* \"$d\"/.*; do case ${{e##*/}} in \"$b\") sf=1 ;; \"$n\") st=1 ;; esac; done; \
             [ -z \"$st\" ] || exit 17; [ -n \"$sf\" ] || exit 18; \
             s=$d/.pitex-case-$$.tmp; mkdir -- \"$s\" || exit 13; \
             mv -- \"./$f\" \"$s/$b\" || {{ rmdir -- \"$s\" 2>/dev/null; exit 13; }}; \
             mv_nx \"$s/$b\" \"./$t\" || {{ r=$?; \
               mv_nx \"$s/$b\" \"./$f\" || {{ printf 'Could not rename %s. Recover it at %s.\\n' \"$f\" \"$s/$b\" >&2; exit 13; }}; \
               rmdir -- \"$s\" 2>/dev/null; [ \"$r\" = 17 ] && exit 17; exit 13; }}; \
             rmdir -- \"$s\" 2>/dev/null || true",
            ancestry = remote_scripts::ANCESTRY_FN,
            mv_nx = Self::MV_NX_FN
        )
    }

    fn verify_staged_displaced_fragment() -> String {
        format!(
            "why() {{ (cd -- \"$o/$b\" && find . {prune} -o ! -type d \\( \
               -type l -exec printf 'L/%s\\0' {{}} \\; -o ! -type f -exec printf 'X/%s\\0' {{}} \\; \
               -o -size +{largest}c -exec printf 'B/%s\\0' {{}} \\; \\); \
               find . {prune} -o -type f ! -size +{largest}c -exec sh -c \
                 'for p do if [ -r \"$p\" ]; then k=F; else k=R; fi; printf \"$k/%s\\0\" \"$p\"; done' sh {{}} +) 2>/dev/null; }}; \
             if [ \"$mode\" = F ]; then \
               IFS= read -r eh || {{ rb; exit 18; }}; \
               [ -f \"$o/$b\" ] && [ ! -L \"$o/$b\" ] || {{ rb; exit 18; }}; \
               c=$($h < \"$o/$b\") || {{ rb; exit 18; }}; \
               [ \"${{c%% *}}\" = \"$eh\" ] || {{ rb; exit 18; }}; \
             elif [ \"$mode\" = L ]; then \
               [ -L \"$o/$b\" ] || {{ rb; exit 18; }}; \
             elif [ \"$mode\" = B ]; then \
               [ -f \"$o/$b\" ] && [ ! -L \"$o/$b\" ] || {{ rb; exit 18; }}; \
               sz=$(stat -c %s -- \"$o/$b\" 2>/dev/null || stat -f %z -- \"$o/$b\" 2>/dev/null) || {{ rb; exit 18; }}; \
               [ \"$sz\" -ge {max_size} ] || {{ rb; exit 18; }}; \
             elif [ \"$mode\" = U ]; then \
               if [ -L \"$o/$b\" ]; then :; \
               elif [ -f \"$o/$b\" ]; then \
                 sz=$(stat -c %s -- \"$o/$b\" 2>/dev/null || stat -f %z -- \"$o/$b\" 2>/dev/null) || {{ rb; exit 18; }}; \
                 [ \"$sz\" -ge {max_size} ] || {{ rb; exit 18; }}; \
               elif [ -d \"$o/$b\" ]; then \
                 fx=$(find \"$o/$b\" {prune} -o ! -type d -exec printf x \\;) || {{ why; rb; exit 18; }}; \
                 [ \"${{#fx}}\" -eq 0 ] || {{ why; rb; exit 18; }}; \
               else rb; exit 18; fi; \
             else \
               [ -d \"$o/$b\" ] && [ ! -L \"$o/$b\" ] || {{ rb; exit 18; }}; \
               ec=0; while IFS= read -r l; do [ -z \"$l\" ] && continue; eh=${{l%% *}}; rp=${{l#* }}; \
                 [ -f \"$o/$b/$rp\" ] && [ ! -L \"$o/$b/$rp\" ] || {{ why; rb; exit 18; }}; \
                 c=$($h < \"$o/$b/$rp\") || {{ why; rb; exit 18; }}; \
                 [ \"${{c%% *}}\" = \"$eh\" ] || {{ why; rb; exit 18; }}; \
                 ec=$((ec+1)); done; \
               fx=$(find \"$o/$b\" {prune} -o ! -type d -exec printf x \\;) || {{ why; rb; exit 18; }}; \
               [ \"${{#fx}}\" -eq \"$ec\" ] || {{ why; rb; exit 18; }}; \
             fi",
            max_size = RemoteSyncRules::MAXIMUM_FILE_SIZE,
            largest = RemoteSyncRules::MAXIMUM_FILE_SIZE - 1,
            prune = remote_scripts::prune_expr(),
        )
    }

    /// Atomically stages the displaced destination into a sibling temporary
    /// directory, verifies that exact snapshot against the approved manifest
    /// hashes, restores on mismatch (exit 18), and trashes only on match
    /// (then prints `T/`). `$5` is the displaced entry's own spelling of `$3`.
    fn verified_move_replace_script() -> String {
        format!(
            "cd -- \"$1\" || exit 3; {ancestry}; {hash_cmd}; {trash_cmd}; {mv_nx}; f=$2; t=$3; mode=$4; x=$5; \
             a \"$f\" || exit 11; [ -e \"./$f\" ] || [ -L \"./$f\" ] || exit 14; \
             a \"$t\" || [ $? = 2 ] || exit 11; \
             case $t in */*) mkdir -p -- \"./${{t%/*}}\" || exit 12; d=./${{t%/*}} ;; *) d=. ;; esac; b=${{x##*/}}; \
             sd=$d/.pitex-incoming-$$.tmp; s=$sd/.pitex-s-$$; o=$d/.pitex-displaced-$$.tmp; \
             mkdir -- \"$sd\" || exit 13; \
             mv -- \"./$f\" \"$s\" || {{ rmdir -- \"$sd\" 2>/dev/null; exit 13; }}; \
             rb() {{ if [ -e \"$o/$b\" ] || [ -L \"$o/$b\" ]; then mv_nx \"$o/$b\" \"./$x\" 2>/dev/null; rmdir -- \"$o\" 2>/dev/null; fi; if [ -e \"$s\" ] || [ -L \"$s\" ]; then mv_nx \"$s\" \"./$f\" 2>/dev/null; rmdir -- \"$sd\" 2>/dev/null; fi; }}; \
             if [ -e \"./$x\" ] || [ -L \"./$x\" ]; then \
               mkdir -- \"$o\" || {{ rb; exit 13; }}; \
               mv -- \"./$x\" \"$o/$b\" || {{ rmdir -- \"$o\" 2>/dev/null; rb; exit 13; }}; \
               [ \"$x\" = \"$t\" ] || {{ [ ! -e \"./$t\" ] && [ ! -L \"./$t\" ]; }} || {{ rb; exit 17; }}; \
               {verify}; \
               trash_one \"$o/$b\" || {{ r=$?; rb; exit $r; }}; echo T/; \
               rmdir -- \"$o\" 2>/dev/null || true; \
             else \
               if [ \"$mode\" = F ]; then rb; exit 18; fi; \
               while IFS= read -r l; do [ -n \"$l\" ] && {{ rb; exit 18; }}; done; \
             fi; \
             mv_nx \"$s\" \"./$t\" || {{ r=$?; rb; [ \"$r\" = 17 ] && exit 17; exit 13; }}; \
             rmdir -- \"$sd\" 2>/dev/null || true",
            ancestry = remote_scripts::ANCESTRY_FN,
            hash_cmd = remote_scripts::HASH_COMMAND_FN,
            trash_cmd = remote_scripts::TRASH_TARGET_FN,
            mv_nx = Self::MV_NX_FN,
            verify = Self::verify_staged_displaced_fragment(),
        )
    }

    /// Verify the staged device entry against the manifest before moving it
    /// to Trash (then print `T/`). Restore it on mismatch (exit 18), and when
    /// the device holds a further entry of the name `$4` (exit 17).
    fn verified_trash_script() -> String {
        format!(
            "cd -- \"$1\" || exit 3; {ancestry}; {hash_cmd}; {trash_cmd}; {mv_nx}; p=$2; mode=$3; t=$4; \
             a \"$p\" || exit 11; [ -e \"./$p\" ] || [ -L \"./$p\" ] || exit 14; \
             case $p in */*) d=./${{p%/*}}; b=${{p##*/}} ;; *) d=.; b=$p ;; esac; \
             o=$d/.pitex-displaced-$$.tmp; \
             rb() {{ if [ -e \"$o/$b\" ] || [ -L \"$o/$b\" ]; then mv_nx \"$o/$b\" \"./$p\" 2>/dev/null; rmdir -- \"$o\" 2>/dev/null; fi; }}; \
             mkdir -- \"$o\" || exit $?; \
             mv -- \"./$p\" \"$o/$b\" || {{ rmdir -- \"$o\" 2>/dev/null; exit 13; }}; \
             [ \"$p\" = \"$t\" ] || {{ [ ! -e \"./$t\" ] && [ ! -L \"./$t\" ]; }} || {{ rb; exit 17; }}; \
             {verify}; \
             trash_one \"$o/$b\" || {{ r=$?; rb; exit $r; }}; echo T/; \
             rmdir -- \"$o\" 2>/dev/null || true",
            ancestry = remote_scripts::ANCESTRY_FN,
            hash_cmd = remote_scripts::HASH_COMMAND_FN,
            trash_cmd = remote_scripts::TRASH_TARGET_FN,
            mv_nx = Self::MV_NX_FN,
            verify = Self::verify_staged_displaced_fragment(),
        )
    }

    fn check_workspace_status(
        &self,
        result: &SshCommandResult,
        path: &str,
        action: &str,
    ) -> Result<(), SshError> {
        self.check_workspace_status_pair(result, path, path, action)
    }

    fn check_workspace_status_pair(
        &self,
        result: &SshCommandResult,
        source: &str,
        target: &str,
        action: &str,
    ) -> Result<(), SshError> {
        match result.status {
            0 => Ok(()),
            14 => Err(SshError::Remote {
                status: 14,
                message: format!("{source} was not found on {}.", self.device_name()),
            }),
            17 => Err(SshError::Remote {
                status: 17,
                message: format!("{target} already exists on {}.", self.device_name()),
            }),
            18 => Err(SshError::Remote {
                status: 18,
                message: match unsynced_children(&result.standard_output, cfg!(windows)) {
                    Some(held) => format!(
                        "{target} was left in place on {device}: it holds {held}. Pitex does not sync these. Move or delete them on {device}, then try again.",
                        device = self.device_name()
                    ),
                    None => format!(
                        "{target} changed on {} after it was listed, so it was not replaced. Sync the project and try again.",
                        self.device_name()
                    ),
                },
            }),
            127 => Err(SshError::Remote {
                status: 127,
                message: format!(
                    "Move to Trash is unavailable on {} (install gio or trash-cli on the remote host).",
                    self.device_name()
                ),
            }),
            status => {
                let stderr = result.stderr_text();
                let detail = stderr.trim();
                Err(SshError::Remote {
                    status,
                    message: if detail.is_empty() {
                        format!("Could not {action} {target} on {}.", self.device_name())
                    } else {
                        detail.to_string()
                    },
                })
            }
        }
    }

    // ── Transfers ──

    fn download(&self, paths: &[String], allow_missing: bool) -> Result<HashMap<String, StagedFile>, SshError> {
        let (staged, result) = self.download_raw(paths, false)?;
        if !allow_missing {
            Self::check_download(&result)?;
        }
        Ok(staged)
    }

    /// R15L-19, R16W-02: an absent optional build output (`main.idx`) is
    /// left out on the device, so any `tar` error is a real one: a torn
    /// archive or an output that cannot be read.
    fn download_for_fetch(&self, paths: &[String]) -> Result<HashMap<String, StagedFile>, SshError> {
        let (staged, result) = self.download_raw(paths, true)?;
        Self::check_download(&result)?;
        Ok(staged)
    }

    fn check_download(result: &SshCommandResult) -> Result<(), SshError> {
        if result.status == 0 {
            return Ok(());
        }
        Err(SshError::Remote {
            status: result.status,
            message: SshClient::reason(&result.stderr_text())
                .unwrap_or_else(|| "Download failed.".to_string()),
        })
    }

    fn download_raw(
        &self,
        paths: &[String],
        only_existing: bool,
    ) -> Result<(HashMap<String, StagedFile>, SshCommandResult), SshError> {
        let _ = std::fs::remove_dir_all(self.mirror.staging_dir());
        std::fs::create_dir_all(self.mirror.staging_dir()).map_err(remote_io)?;
        std::fs::create_dir_all(self.mirror.work_dir()).map_err(remote_io)?;
        let archive = self.mirror.work_dir().join("download.tar");
        let _archive_cleanup = RemoveOnDrop(archive.clone());
        let unique_paths: Vec<String> = paths
            .iter()
            .filter(|path| RemoteSyncRules::is_safe_relative_path(path))
            .cloned()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let (script, separator) = if only_existing {
            (remote_scripts::tar_existing_out(), "\n")
        } else {
            (remote_scripts::tar_out(), "\u{0}")
        };
        let mut list = unique_paths.join(separator);
        if only_existing {
            list.push('\n'); // `read` drops a last line without one
        }
        let result = self.client.run(
            &script,
            &[self.remote_root().to_string()],
            Some(list.as_bytes()),
            Some(&archive),
        )?;
        let size = std::fs::metadata(&archive).map(|m| m.len()).unwrap_or(0);
        if size == 0 {
            if only_existing && result.status == 0 {
                return Ok((HashMap::new(), result));
            }
            return Err(SshError::Remote {
                status: result.status,
                message: SshClient::reason(&result.stderr_text())
                    .unwrap_or_else(|| "Download failed.".to_string()),
            });
        }
        let wanted: HashSet<&str> = unique_paths.iter().map(String::as_str).collect();
        let wanted = |name: &str| wanted.contains(name);
        std::fs::File::open(&archive)
            .and_then(|file| tar::unpack(&mut std::io::BufReader::new(file), tar::Extraction::Requested(&wanted), &self.mirror.staging_dir()))
            .map_err(remote_io)?;
        let mut staged = HashMap::new();
        let staging_root = resolved(&self.mirror.staging_dir());
        for path in &unique_paths {
            let url = join_relative(&staging_root, path);
            // A symlink anywhere on the way (a hostile archive's `dir ->
            // /home/me` followed by `dir/.ssh/id_ed25519`) would make the
            // move into the mirror pull an arbitrary local file along.
            if !is_free_of_symlinks(&url) || !is_regular_file(&url) {
                continue;
            }
            if let Some(hash) = sha256_hex_file(&url) {
                staged.insert(path.clone(), StagedFile { url, hash });
            }
        }
        Ok((staged, result))
    }

    /// Uploads snapshots of `paths`; on the device each replaces the remote
    /// file only if that still hashes to `expected[path]` (missing = the
    /// file must not exist). Paths that could not be snapshotted are left
    /// out of the result.
    fn upload(
        &self,
        paths: &[String],
        expected: &HashMap<String, String>,
    ) -> Result<HashMap<String, UploadOutcome>, SshError> {
        // `expect` + `data/<path>`: the archive's metadata never shares a
        // namespace with project paths.
        let mut archive = Vec::new();
        let now = SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |now| now.as_secs());
        // Copies are what travel and what the manifest records: a save
        // landing mid-upload changes the mirror, not these bytes.
        let mut sent: HashMap<String, String> = HashMap::new();
        let mut outcomes: HashMap<String, UploadOutcome> = HashMap::new();
        let mut expectations = String::new();
        for path in paths {
            let Some(source) = self.contained_url(path, false) else { continue };
            if !is_regular_file(&source) {
                continue;
            }
            let Ok(file) = std::fs::File::open(&source) else { continue };
            let mut bytes = Vec::new();
            if std::io::Read::take(file, RemoteSyncRules::MAXIMUM_FILE_SIZE)
                .read_to_end(&mut bytes)
                .is_err()
            {
                continue;
            }
            if bytes.len() as u64 >= RemoteSyncRules::MAXIMUM_FILE_SIZE {
                outcomes.insert(path.clone(), UploadOutcome::Oversized);
                continue;
            }
            // Permission bits travel on Unix; Windows has none to copy.
            #[cfg(unix)]
            let mode = std::fs::metadata(&source)
                .map_or(0o644, |metadata| std::os::unix::fs::PermissionsExt::mode(&metadata.permissions()));
            #[cfg(not(unix))]
            let mode = 0o644;
            tar::append_file(&mut archive, &format!("data/{path}"), mode, now, &bytes);
            let hash = sha256_hex(&bytes);
            sent.insert(path.clone(), hash.clone());
            let base = expected.get(path).map(String::as_str).unwrap_or("-");
            expectations += &format!("{base} {hash} {path}\n");
        }
        if sent.is_empty() {
            return Ok(outcomes);
        }
        tar::append_file(&mut archive, "expect", 0o644, now, expectations.as_bytes());
        tar::finish(&mut archive);
        let result = self.client.run_checked(
            &remote_scripts::commit_upload_preserving_mode(),
            &[self.remote_root().to_string()],
            Some(&archive),
            None,
        )?;
        for path in sent.keys() {
            outcomes.insert(path.clone(), UploadOutcome::Failed);
        }
        for line in result.stdout_text().split('\n') {
            if line.chars().count() <= 2 {
                continue;
            }
            let mut chars = line.chars();
            let kind = match (chars.next(), chars.next()) {
                (Some(letter), Some('/')) => letter,
                _ => continue,
            };
            let path = chars.as_str();
            let Some(hash) = sent.get(path) else { continue };
            match kind {
                'U' => {
                    outcomes.insert(path.to_string(), UploadOutcome::Stored(hash.clone(), true));
                }
                'S' => {
                    outcomes.insert(path.to_string(), UploadOutcome::Stored(hash.clone(), false));
                }
                'C' => {
                    outcomes.insert(path.to_string(), UploadOutcome::Conflict);
                }
                'L' => {
                    outcomes.insert(path.to_string(), UploadOutcome::Unsupported);
                }
                _ => {
                    outcomes.insert(path.to_string(), UploadOutcome::Failed);
                }
            }
        }
        Ok(outcomes)
    }

    /// Path → hash of every mirrored device file plus the list of real
    /// directories on the device. Only files whose stat moved since the last
    /// pull are read again on the device.
    fn remote_hashes_and_dirs(
        &self,
        inner: &mut SyncInner,
    ) -> Result<(HashMap<String, String>, Vec<String>, Vec<String>), SshError> {
        let root = [self.remote_root().to_string()];
        let listing = match self
            .client
            .run_checked(&remote_scripts::stat_tree_with_dirs(), &root, None, None)
        {
            Ok(listing) => listing,
            Err(SshError::Remote { status: 1 | 123, .. }) => {
                // A file may have vanished between find and stat. Discard the
                // partial listing and require a successful scan of what remains.
                self.client
                    .run_checked(&remote_scripts::stat_tree_with_dirs(), &root, None, None)?
            }
            Err(error) => return Err(error),
        };
        let (now, stats, dirs) = remote_scripts::parse_stats_and_dirs(&listing.stdout_text());
        let mut remote = HashMap::new();
        let mut unreadable = Vec::new();
        let mut stale = String::new();
        for (path, (key, _)) in &stats {
            match inner.remote_stats.get(path) {
                Some((cached, hash)) if cached == key => {
                    remote.insert(path.clone(), hash.clone());
                }
                _ => stale.push_str(&format!("./{path}\n")),
            }
        }
        if !stale.is_empty() {
            let hashed = self.client.run(
                &remote_scripts::hash_readable_paths(),
                &root,
                Some(stale.as_bytes()),
                None,
            )?;
            if !matches!(hashed.status, 0 | 1 | 123) {
                return Err(SshError::Remote {
                    status: hashed.status,
                    message: SshClient::reason(&hashed.stderr_text()).unwrap_or_default(),
                });
            }
            remote.extend(remote_scripts::parse_hashes(&hashed.stdout_text()));
            // R15L-25: probe every listed file absent from `remote`
            // unconditionally so unreadable new remote files are reported as
            // per-file failures (never silently Synced) regardless of
            // `sha256sum` exit status, while manifested unreadable files still
            // fail the pull without deleting the cached copy.
            let mut missing: Vec<String> = stats
                .keys()
                .filter(|path| !remote.contains_key(*path))
                .cloned()
                .collect();
            missing.sort();
            if !missing.is_empty() {
                let states = self.probe(&missing)?;
                for path in missing {
                    match states.get(&path) {
                        Some(RemoteFileState::File(hash)) => {
                            remote.insert(path, hash.clone());
                        }
                        Some(RemoteFileState::Absent) => {}
                        Some(RemoteFileState::Unavailable) | None => {
                            if inner.manifest.contains_key(&path) {
                                return Err(SshError::Remote {
                                    status: -1,
                                    message: format!("Could not read {path} on {}.", self.device_name()),
                                });
                            }
                            unreadable.push(path);
                        }
                    }
                }
            }
        }
        inner.remote_stats = stats
            .into_iter()
            .filter(|(_, (_, newest))| now.is_some_and(|now| *newest < now - RACY_SECONDS))
            .filter_map(|(path, (key, _))| {
                let hash = remote.get(&path)?.clone();
                Some((path, (key, hash)))
            })
            .collect();
        Ok((remote, dirs, unreadable))
    }

    fn probe(&self, paths: &[String]) -> Result<HashMap<String, RemoteFileState>, SshError> {
        let list = paths
            .iter()
            .map(|path| format!("{path}\n"))
            .collect::<String>();
        let result = self.client.run_checked(
            &remote_scripts::probe_regular_files(),
            &[self.remote_root().to_string()],
            Some(list.as_bytes()),
            None,
        )?;
        Ok(remote_scripts::parse_probe(&result.stdout_text()))
    }

    // ── Local side ──

    /// Runs local replacements/deletions with the app's own saves held
    /// back (see `MirrorWriteGate`).
    fn commit_locally<R>(
        &self,
        inner: &mut SyncInner,
        body: impl FnOnce(&RemoteSync, &mut SyncInner) -> Result<R, SshError>,
    ) -> Result<R, SshError> {
        // RAII: a panicking body still releases the gate — otherwise one
        // panic would leave `committing` set and every later save blocked.
        struct CommitGuard<'a>(&'a Option<Arc<dyn MirrorWriteGate>>);
        impl Drop for CommitGuard<'_> {
            fn drop(&mut self) {
                if let Some(gate) = self.0 {
                    gate.end_sync_commit();
                }
            }
        }
        if let Some(gate) = &self.gate {
            gate.begin_sync_commit();
        }
        let _guard = CommitGuard(&self.gate);
        body(self, inner)
    }

    /// The mirror URL for `path`, or a typed error distinguishing symlink or
    /// reparse-point redirection from regular-file collision, missing parents,
    /// unsupported paths, and `create_dir` / metadata I/O errors.
    fn contained_url_checked(&self, path: &str, create: bool) -> Result<PathBuf, ContainedUrlError> {
        if !RemoteSyncRules::is_safe_relative_path(path) {
            return Err(ContainedUrlError::Unsupported);
        }
        // A component Windows cannot hold fails the file outright — it is
        // never written under a mangled name.
        #[cfg(windows)]
        if !RemoteSyncRules::is_supported_local_path(path) {
            return Err(ContainedUrlError::Unsupported);
        }
        let components: Vec<&str> = path.split('/').collect();
        let mut url = self.mirror.root();
        for component in &components[..components.len() - 1] {
            url.push(component);
            // symlink_metadata does not follow a symlink — and on Windows
            // a junction is a directory reparse point, also refused.
            match std::fs::symlink_metadata(&url) {
                Ok(metadata) => {
                    if is_reparse_point(&metadata) || metadata.file_type().is_symlink() {
                        return Err(ContainedUrlError::Redirected);
                    }
                    if !metadata.is_dir() {
                        return Err(ContainedUrlError::BlockedByFile);
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    if !create {
                        return Err(ContainedUrlError::NotFound);
                    }
                    std::fs::create_dir(&url).map_err(ContainedUrlError::Io)?;
                }
                Err(error) => return Err(ContainedUrlError::Io(error)),
            }
        }
        Ok(url.join(components[components.len() - 1]))
    }

    /// The mirror URL for `path`, or None when an existing component on the
    /// way is anything but a real directory — a symlink there (made by an
    /// agent or tool) would send a write or delete outside the mirror.
    /// `create` makes missing directories; otherwise a missing one is None.
    fn contained_url(&self, path: &str, create: bool) -> Option<PathBuf> {
        self.contained_url_checked(path, create).ok()
    }

    fn local_hash(&self, path: &str) -> Option<String> {
        let url = self.contained_url(path, false)?;
        if !is_regular_file(&url) {
            return None;
        }
        let stamp = file_stamp(&url).ok()??;
        if stamp.size >= RemoteSyncRules::MAXIMUM_FILE_SIZE {
            return None;
        }
        let cached = lock(&self.local_cache)
            .get(path)
            .filter(|cached| cached.stamp == stamp)
            .map(|cached| cached.hash.clone());
        let hash = match cached {
            Some(hash) => hash,
            None => {
                let hash = sha256_hex_file(&url)?;
                // A write in the same clock tick as this read would keep the
                // stamp: remember only one old enough to have settled.
                let settled = std::time::SystemTime::now()
                    .duration_since(stamp.modified.max(stamp.changed))
                    .is_ok_and(|age| age >= std::time::Duration::from_secs(1));
                if settled {
                    lock(&self.local_cache).insert(
                        path.to_string(),
                        LocalCacheEntry { stamp, hash: hash.clone() },
                    );
                }
                hash
            }
        };
        let mut outputs = lock(&self.replaced_outputs);
        if let Some((before, placed)) = outputs.get(path) {
            if *before == hash {
                return Some(placed.clone());
            }
            if *placed != hash {
                outputs.remove(path);
            }
        }
        Some(hash)
    }

    /// Whether any of `paths` (mirror-relative) differs from the saved
    /// manifest, or the manifest cannot be read. Cheap enough for the UI
    /// thread: it never waits for a transfer, and a file that still has the
    /// stamp of the hash this engine took is not read again.
    pub fn has_unsynced_changes<'a>(&self, paths: impl IntoIterator<Item = &'a str>) -> bool {
        let Some(manifest) = std::fs::read(self.mirror.manifest_path())
            .ok()
            .and_then(|data| serde_json::from_slice::<HashMap<String, String>>(&data).ok())
        else {
            return true;
        };
        let mut checked = HashSet::new();
        for path in paths {
            if !checked.insert(path) || RemoteSyncRules::is_excluded_path(path) {
                continue;
            }
            let Some(url) = self.contained_url(path, false) else { continue };
            let Ok(meta) = std::fs::symlink_metadata(&url) else { continue };
            if !meta.is_file() || meta.len() >= RemoteSyncRules::MAXIMUM_FILE_SIZE {
                continue;
            }
            #[cfg(windows)]
            let known = manifest.get(&manifest_key(&self.mirror.root(), path, &manifest));
            #[cfg(not(windows))]
            let known = manifest.get(path);
            if self.local_hash(path).as_deref() != known.map(String::as_str) {
                return true;
            }
        }
        false
    }

    /// A file or symlink sits at `path` although `local_hash` has no hash
    /// for it: too large, unreadable or not regular.
    fn local_unhashable(&self, path: &str) -> bool {
        self.contained_url(path, false).is_some_and(|url| {
            std::fs::symlink_metadata(&url).is_ok_and(|meta| !meta.is_dir() || is_reparse_point(&meta))
        })
    }

    /// Every mirrored local file (same exclusions as the remote listing).
    fn local_hashes(&self) -> HashMap<String, String> {
        let mut hashes = HashMap::new();
        let root = self.mirror.root();
        let mut stack = vec![root.clone()];
        while let Some(directory) = stack.pop() {
            let Ok(entries) = std::fs::read_dir(&directory) else { continue };
            for entry in entries.flatten() {
                let url = entry.path();
                let name = entry.file_name();
                let name = name.to_string_lossy();
                if RemoteSyncRules::is_excluded(&name) {
                    continue;
                }
                // symlink_metadata: a symlinked (or, on Windows, junctioned
                // — any reparse point) directory is neither descended nor
                // hashed, like FileManager's enumerator.
                let Ok(metadata) = std::fs::symlink_metadata(&url) else { continue };
                if metadata.is_dir() && !is_reparse_point(&metadata) {
                    stack.push(url);
                    continue;
                }
                if !metadata.is_file() || metadata.len() >= RemoteSyncRules::MAXIMUM_FILE_SIZE {
                    continue;
                }
                let Ok(relative) = url.strip_prefix(&root) else { continue };
                // Manifest keys are `/`-separated on every platform; a
                // non-UTF-8 component skips the file like `to_str` did.
                let Some(components) = relative
                    .components()
                    .map(|c| c.as_os_str().to_str())
                    .collect::<Option<Vec<_>>>()
                else {
                    continue;
                };
                let path = components.join("/");
                if let Some(hash) = self.local_hash(&path) {
                    hashes.insert(path, hash);
                }
            }
        }
        hashes
    }

    /// Moves a staged regular file into the mirror, replacing the old one.
    /// If an untouched empty directory tree sits at `path` (e.g. a remote
    /// folder replaced by a file), it is cleared first; a directory containing
    /// any file or symlink is never removed.
    fn place_checked(&self, staged: &Path, path: &str) -> Result<(), PlaceError> {
        let destination = match self.contained_url_checked(path, true) {
            Ok(dest) => dest,
            Err(ContainedUrlError::Redirected | ContainedUrlError::Unsupported) => {
                return Err(PlaceError::Redirected(SshError::Remote {
                    status: -1,
                    message: format!("{path} is not inside the project folder."),
                }));
            }
            Err(ContainedUrlError::BlockedByFile) => {
                return Err(PlaceError::File(SshError::Remote {
                    status: -1,
                    message: format!("Could not update {path}: a file is in the way."),
                }));
            }
            Err(ContainedUrlError::Io(error)) => {
                return Err(PlaceError::File(SshError::Remote {
                    status: -1,
                    message: format!("Could not update {path}: {error}"),
                }));
            }
            Err(ContainedUrlError::NotFound) => {
                return Err(PlaceError::File(SshError::Remote {
                    status: -1,
                    message: format!("Could not update {path}: parent directory missing."),
                }));
            }
        };
        if let Ok(meta) = std::fs::symlink_metadata(&destination) {
            if meta.is_dir() && !is_reparse_point(&meta) {
                let _ = remove_if_empty_dir_tree(&destination);
            }
        }
        // rename(2) replaces atomically (a symlink at the final component
        // is replaced itself, not followed; a non-empty directory fails);
        // staging sits beside the mirror on the same volume.
        if let Err(error) = std::fs::rename(staged, &destination) {
            return Err(PlaceError::File(SshError::Remote {
                status: -1,
                message: format!("Could not update {path}: {error}"),
            }));
        }
        lock(&self.local_cache).remove(path);
        lock(&self.replaced_outputs).remove(path);
        Ok(())
    }

    fn place(&self, staged: &Path, path: &str) -> Result<(), SshError> {
        self.place_checked(staged, path).map_err(|error| match error {
            PlaceError::Redirected(err) | PlaceError::File(err) => err,
        })
    }

    /// Records `hash` as the content of the file just placed at `path`, so
    /// `has_unsynced_changes` need not read it back.
    fn remember_local_hash(&self, path: &str, hash: &str) {
        let Some(stamp) = self
            .contained_url(path, false)
            .and_then(|url| file_stamp(&url).ok().flatten())
        else {
            return;
        };
        lock(&self.local_cache).insert(path.to_string(), LocalCacheEntry { stamp, hash: hash.to_string() });
    }

    fn drop_local_cache(&self, path: &str) {
        lock(&self.local_cache).remove(path);
    }

    fn save_manifest(&self, inner: &mut SyncInner) -> Result<(), SshError> {
        let mut outputs = lock(&self.replaced_outputs);
        outputs.retain(|path, (_, placed)| inner.manifest.get(path) == Some(placed));
        let outputs_path = self.mirror.replaced_outputs_path();
        let manifest_bytes = serde_json::to_vec(&inner.manifest).map_err(remote_io_json)?;
        if !outputs.is_empty() {
            write_atomic(&outputs_path, &serde_json::to_vec(&*outputs).map_err(remote_io_json)?)?;
            write_atomic(&self.mirror.manifest_path(), &manifest_bytes)?;
        } else {
            write_atomic(&self.mirror.manifest_path(), &manifest_bytes)?;
            if outputs_path.try_exists().map_err(remote_io)? {
                write_atomic(&outputs_path, &serde_json::to_vec(&*outputs).map_err(remote_io_json)?)?;
            }
        }
        Ok(())
    }
}

enum ContainedUrlError {
    Unsupported,
    Redirected,
    BlockedByFile,
    NotFound,
    Io(std::io::Error),
}

enum PlaceError {
    Redirected(SshError),
    File(SshError),
}

#[cfg(unix)]
fn ensure_dir_writable(dir: &Path) -> Result<(), SshError> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(dir.as_os_str().as_bytes())
        .map_err(|_| SshError::Remote { status: -1, message: "Invalid directory path.".into() })?;
    let rc = unsafe { libc::faccessat(libc::AT_FDCWD, c.as_ptr(), libc::W_OK | libc::X_OK, libc::AT_EACCESS) };
    if rc != 0 {
        return Err(remote_io(std::io::Error::last_os_error()));
    }
    Ok(())
}

#[cfg(not(unix))]
fn ensure_dir_writable(_dir: &Path) -> Result<(), SshError> {
    Ok(())
}

/// A remote build stopped by a cancel: it placed nothing here, so nothing
/// at its outputs is its own.
fn cancelled_remote_build() -> BuildProcessResult {
    BuildProcessResult { exit_code: 130, placed_outputs: Some(BTreeSet::new()) }
}

fn remote_io(error: std::io::Error) -> SshError {
    SshError::Remote {
        status: -1,
        message: error.to_string(),
    }
}
fn remote_io_json(error: serde_json::Error) -> SshError {
    SshError::Remote {
        status: -1,
        message: error.to_string(),
    }
}

/// Candidate for a case-only move. File identity decides whether the
/// destination is the same entry.
fn names_fold_together(a: &str, b: &str) -> bool {
    fold_case_bmp(a) == fold_case_bmp(b)
}

/// The folder lists `url`'s name in no other letter case beside it.
fn is_only_spelling(url: &Path) -> bool {
    let Some((folder, name)) = url.parent().zip(url.file_name().and_then(|name| name.to_str())) else { return false };
    std::fs::read_dir(folder).is_ok_and(|entries| {
        entries
            .flatten()
            .filter(|entry| entry.file_name().to_str().is_some_and(|other| names_fold_together(other, name)))
            .count()
            == 1
    })
}

/// The children sync leaves out by rule, as the displacement scripts print
/// them (`kind/./path`, NUL after each): another sync would not bring them
/// either. The first three, and how many more there are.
fn unsynced_children(output: &[u8], windows_names: bool) -> Option<String> {
    let entries: Vec<(char, String, bool)> = output
        .split(|byte| *byte == 0)
        .filter_map(|entry| {
            let path = String::from_utf8_lossy(entry);
            let (kind, path) = path.split_once("/./")?;
            Some((kind.chars().next()?, path.to_string(), std::str::from_utf8(entry).is_ok()))
        })
        .collect();
    let twins: HashSet<String> = if windows_names {
        let files = entries.iter().filter(|(kind, ..)| *kind == 'F').map(|(_, path, _)| path);
        RemoteSyncRules::case_clashing_groups(files).into_iter().flatten().collect()
    } else {
        HashSet::new()
    };
    let mut held: Vec<String> = entries
        .iter()
        .filter_map(|(kind, path, utf8)| {
            let reason = match kind {
                'L' => "a link",
                'B' => "50 MB or larger",
                'X' => "not a regular file",
                _ if !utf8 => "its name is not valid UTF-8",
                _ if !RemoteSyncRules::is_safe_relative_path(path) => "its name has a control character",
                _ if windows_names && !RemoteSyncRules::is_supported_local_path(path) => "Windows can't hold its name",
                _ if twins.contains(path) => "another name differs only in letter case",
                'R' => "the SSH user can't read it",
                _ => return None,
            };
            // A tab or line break would break up the message.
            Some(format!("{} ({reason})", path.replace(char::is_control, "\u{FFFD}")))
        })
        .collect();
    held.sort();
    let shown = held[..held.len().min(3)].join(", ");
    match held.len() {
        0 => None,
        1..=3 => Some(shown),
        more => Some(format!("{shown} and {} more", more - 3)),
    }
}

fn item_exists(url: &Path) -> bool {
    std::fs::symlink_metadata(url).is_ok()
}

fn is_same_file(first: &Path, second: &Path) -> bool {
    matches!((file_identity(first), file_identity(second)), (Ok(Some(a)), Ok(Some(b))) if a == b)
}

#[cfg(target_os = "linux")]
fn rename_noreplace_fallback(from: &std::ffi::CStr, to: &std::ffi::CStr) -> std::io::Result<()> {
    let mut from_stat: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::lstat(from.as_ptr(), &mut from_stat) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    let is_dir = (from_stat.st_mode & libc::S_IFMT) == libc::S_IFDIR;
    if !is_dir {
        if unsafe { libc::linkat(libc::AT_FDCWD, from.as_ptr(), libc::AT_FDCWD, to.as_ptr(), 0) } == 0 {
            if unsafe { libc::unlinkat(libc::AT_FDCWD, from.as_ptr(), 0) } == 0 {
                return Ok(());
            }
            let err = std::io::Error::last_os_error();
            let _ = unsafe { libc::unlinkat(libc::AT_FDCWD, to.as_ptr(), 0) };
            return Err(err);
        }
        let link_err = std::io::Error::last_os_error();
        // Filesystems without hard links (vfat/exFAT) return EPERM/EOPNOTSUPP/ENOSYS;
        // fall through to the lstat+rename check. Any other error (including EEXIST)
        // is returned directly without clobbering `to`.
        if !matches!(link_err.raw_os_error(), Some(libc::EPERM | libc::EOPNOTSUPP | libc::ENOSYS)) {
            return Err(link_err);
        }
    }
    let mut to_stat: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::lstat(to.as_ptr(), &mut to_stat) } == 0 {
        return Err(std::io::Error::from_raw_os_error(libc::EEXIST));
    }
    let stat_err = std::io::Error::last_os_error();
    if stat_err.raw_os_error() != Some(libc::ENOENT) {
        return Err(stat_err);
    }
    if unsafe { libc::rename(from.as_ptr(), to.as_ptr()) } == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

/// Moves an entry only if the destination is still vacant at the rename.
pub fn rename_noreplace(from: &Path, to: &Path) -> std::io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::ffi::OsStrExt;
        let from = std::ffi::CString::new(from.as_os_str().as_bytes())?;
        let to = std::ffi::CString::new(to.as_os_str().as_bytes())?;
        let result = unsafe {
            libc::renameat2(libc::AT_FDCWD, from.as_ptr(), libc::AT_FDCWD, to.as_ptr(), libc::RENAME_NOREPLACE)
        };
        if result == 0 {
            return Ok(());
        }
        let error = std::io::Error::last_os_error();
        if matches!(error.raw_os_error(), Some(libc::EINVAL | libc::ENOSYS | libc::EOPNOTSUPP)) {
            return rename_noreplace_fallback(&from, &to);
        }
        Err(error)
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        #[link(name = "kernel32")]
        extern "system" {
            fn MoveFileExW(from: *const u16, to: *const u16, flags: u32) -> i32;
        }
        // A verbatim parent also handles a full path longer than MAX_PATH.
        let wide = |path: &Path| -> std::io::Result<Vec<u16>> {
            let leaf = path.file_name().ok_or(std::io::ErrorKind::InvalidInput)?;
            let parent = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
            let full = std::fs::canonicalize(parent)?.join(leaf);
            let mut name: Vec<u16> = full.as_os_str().encode_wide().collect();
            if name.contains(&0) {
                return Err(std::io::ErrorKind::InvalidInput.into());
            }
            name.push(0);
            Ok(name)
        };
        let (from, to) = (wide(from)?, wide(to)?);
        if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), 0) } == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        let _ = (from, to);
        Err(std::io::ErrorKind::Unsupported.into())
    }
}

/// Renaming one spelling of the same entry directly can be a no-op.
fn rename_case(from: &Path, to: &Path) -> std::io::Result<()> {
    let temporary = from.with_file_name(format!(".pitex-case-{}.tmp", uuid::Uuid::new_v4().simple()));
    rename_noreplace(from, &temporary)?;
    if let Err(error) = rename_noreplace(&temporary, to) {
        if let Err(restore) = rename_noreplace(&temporary, from) {
            return Err(std::io::Error::new(error.kind(), format!(
                "{error}. Could not restore {} ({restore}). Recover the original at {}.",
                from.display(), temporary.display()
            )));
        }
        return Err(error);
    }
    Ok(())
}

/// `base` + a `/`-separated mirror-relative path, component by component —
/// never by string splicing (critical on Windows verbatim `\\?\` paths).
pub fn join_relative(base: &Path, path: &str) -> PathBuf {
    let mut out = base.to_path_buf();
    for component in path.split('/').filter(|c| !c.is_empty()) {
        out.push(component);
    }
    out
}

/// Windows reparse points (junctions, symlinks, OneDrive placeholders…)
/// route a write outside the mirror like a symlink does; Unix needs no
/// check — `symlink_metadata` already reports a symlink as neither dir
/// nor file.
#[cfg(windows)]
fn is_reparse_point(metadata: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    // FILE_ATTRIBUTE_REPARSE_POINT
    metadata.file_attributes() & 0x400 != 0
}

#[cfg(not(windows))]
fn is_reparse_point(_metadata: &std::fs::Metadata) -> bool {
    false
}

/// A regular file itself, not a symlink — or any Windows reparse point —
/// to one.
fn is_regular_file(url: &Path) -> bool {
    std::fs::symlink_metadata(url)
        .map(|m| m.is_file() && !is_reparse_point(&m))
        .unwrap_or(false)
}

/// `resolvingSymlinksInPath() == standardizedFileURL` — every component
/// must be real, so a staged file pulled along a symlink never escapes.
fn is_free_of_symlinks(url: &Path) -> bool {
    std::fs::canonicalize(url)
        .map(|c| deverbatim(c) == deverbatim(standardize(url)))
        .unwrap_or(false)
}

/// Git comparison needs every regular file, each with a distinct local path.
pub fn unpack_archive(archive: &Path, directory: &Path) -> std::io::Result<()> {
    tar::unpack(&mut std::io::BufReader::new(std::fs::File::open(archive)?), tar::Extraction::Git, directory)
}

struct RemoveOnDrop(PathBuf);
impl Drop for RemoveOnDrop {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
        let _ = std::fs::remove_file(&self.0);
    }
}

// ─── RemoteBuildExecutor.swift ───────────────────────────────────────────────

/// Runs build stages on the remote device instead of this computer: each
/// stage's command executes in the matching remote directory through the
/// remote user's login shell (their TeX installation), output streams back
/// live, and after every stage the build outputs are fetched into the
/// mirror so the orchestrator's PDF/SyncTeX handling works on local files
/// as usual.
pub struct RemoteBuildExecutor {
    pub sync: Arc<RemoteSync>,
    /// Project-relative paths to fetch after each stage (the target's PDF,
    /// SyncTeX data, log…); set before each build.
    outputs: Mutex<Vec<String>>,
    /// The output a successful stage must deliver (the target's PDF).
    required_output: Mutex<Option<String>>,
    /// `required`'s directory — the isolated `.pitex-live/<job>` tree to
    /// create on the device before the compiler runs; None for manual
    /// builds writing beside the sources.
    output_directory: Mutex<Option<String>>,
    running: Mutex<HashMap<String, Arc<CancelScope>>>,
    /// Pre-build output hashes captured on `stage_index == 0` for the current
    /// `build_id` so multi-stage remote builds preserve the original PDF
    /// rollback baseline across later stages.
    build_baselines: Mutex<Option<(String, HashMap<String, Option<String>>)>>,
}

impl RemoteBuildExecutor {
    pub fn new(sync: Arc<RemoteSync>) -> Self {
        Self {
            sync,
            outputs: Mutex::new(Vec::new()),
            required_output: Mutex::new(None),
            output_directory: Mutex::new(None),
            running: Mutex::new(HashMap::new()),
            build_baselines: Mutex::new(None),
        }
    }

    pub fn set_outputs(&self, paths: Vec<String>, required: Option<String>) {
        *lock(&self.outputs) = paths;
        // Live builds only: a manual nested target (manuscript/main.pdf)
        // keeps its in-place layout untouched.
        *lock(&self.output_directory) = required
            .as_deref()
            .filter(|path| {
                path.starts_with(&format!("{}/", build_core::BuildTarget::LIVE_DIRECTORY_NAME))
            })
            .and_then(|path| path.rfind('/').map(|index| path[..index].to_string()))
            .filter(|directory| RemoteSyncRules::is_safe_relative_path(directory));
        *lock(&self.required_output) = required;
    }

    /// The directory args for `remote_scripts::make_directories`, or None
    /// when the build writes beside the sources (no output directory).
    /// The orchestrator already prepared `output_directory` locally with
    /// the nested include/aux layout, so its directories are replayed
    /// verbatim; a standalone executor without that prepared tree falls
    /// back to the mirror's and the source directory's `.tex` parents.
    /// Every argument is a project-relative path revalidated against the
    /// sync rules.
    fn output_setup_directories(&self, request: &BuildProcessRequest) -> Option<Vec<String>> {
        let output = lock(&self.output_directory).clone()?;
        if !RemoteSyncRules::is_safe_relative_path(&output) {
            return None;
        }
        let output_root = join_relative(&self.sync.mirror.root(), &output);
        let relative = match unredirected_directory(&output_root, &self.sync.mirror.root()) {
            Some(prepared) => scanned_directories(&prepared).0,
            None => {
                let mut found = scanned_directories(&self.sync.mirror.root()).1;
                if request.source_directory != self.sync.mirror.root() {
                    found.extend(scanned_directories(&request.source_directory).1);
                }
                found
            }
        };
        let mut seen: HashSet<String> = [output.clone()].into_iter().collect();
        let mut directories = vec![output.clone()];
        for name in relative {
            let path = format!("{output}/{name}");
            if RemoteSyncRules::is_safe_relative_path(&path) && seen.insert(path.clone()) {
                directories.push(path);
            }
        }
        Some(directories)
    }
}

/// `url` under `anchor`, `/`-separated — None when equal or outside.
fn relative_path(url: &Path, anchor: &Path) -> Option<String> {
    let relative = url.strip_prefix(anchor).ok()?;
    if relative.as_os_str().is_empty() {
        return None;
    }
    relative
        .components()
        .map(|c| c.as_os_str().to_str())
        .collect::<Option<Vec<_>>>()
        .map(|parts| parts.join("/"))
}

/// `url` only when every component below `anchor` exists as a real,
/// non-symlinked directory — a redirected prepared output tree is never
/// replayed onto the device.
fn unredirected_directory(url: &Path, anchor: &Path) -> Option<PathBuf> {
    let relative = url.strip_prefix(anchor).ok()?;
    let mut current = anchor.to_path_buf();
    for component in relative {
        current.push(component);
        let metadata = std::fs::symlink_metadata(&current).ok()?;
        if !metadata.is_dir() || metadata.file_type().is_symlink() {
            return None;
        }
    }
    Some(current)
}

/// One pass below `root`: every real directory (`.0`) plus those
/// containing `.tex` files (`.1`), `/`-separated relative. Symlinked
/// directories are neither descended nor listed; hidden and
/// sync-excluded names skip.
fn scanned_directories(root: &Path) -> (Vec<String>, Vec<String>) {
    let mut all = Vec::new();
    let mut tex_parents = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(directory) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&directory) else { continue };
        let mut has_tex = false;
        for entry in entries.flatten() {
            let Ok(kind) = entry.file_type() else { continue };
            if kind.is_dir() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if name.starts_with('.') || RemoteSyncRules::is_excluded(&name) {
                    continue;
                }
                stack.push(entry.path());
            } else if kind.is_file()
                && entry
                    .path()
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("tex"))
            {
                has_tex = true;
            }
        }
        if let Some(relative) = relative_path(&directory, root) {
            all.push(relative.clone());
            if has_tex {
                tex_parents.push(relative);
            }
        }
    }
    (all, tex_parents)
}

impl BuildProcessExecuting for RemoteBuildExecutor {
    fn execute(
        &self,
        request: &BuildProcessRequest,
        output: &mut (dyn FnMut(BuildProcessOutput) + Send),
    ) -> Result<BuildProcessResult, BuildProcessExecutorError> {
        let remote_root = self.sync.mirror.project.remote_root.clone();
        let device = self.sync.mirror.project.connection.name.clone();
        let (working_directory, environment, command) = match &request.command {
            BuildProcessCommand::Direct(plan) => (
                plan.working_directory.clone(),
                plan.environment.clone(),
                std::iter::once(plan.executable.clone())
                    .chain(plan.arguments.iter().cloned())
                    .collect::<Vec<_>>(),
            ),
            BuildProcessCommand::LoginShell(plan) => (
                plan.working_directory.clone(),
                plan.environment.clone(),
                vec![
                    "/bin/sh".to_string(),
                    "-c".to_string(),
                    plan.command.clone(),
                ],
            ),
        };
        let directory = match &working_directory {
            WorkingDirectoryPolicy::ProjectRoot => remote_root.clone(),
            WorkingDirectoryPolicy::SourceDirectory => self
                .sync
                .remote_path(&request.source_directory)
                .unwrap_or_else(|| remote_root.clone()),
            WorkingDirectoryPolicy::Explicit(path) => self
                .sync
                .remote_path(Path::new(path))
                .ok_or_else(|| {
                    BuildProcessExecutorError::LaunchFailed(format!(
                        "{path} is outside the remote project."
                    ))
                })?,
        };
        // Local environment values (this computer's PATH, TEXINPUTS…) mean
        // nothing on the remote; only explicit overrides travel.
        let overrides: Vec<String> = match &environment {
            EnvironmentPolicy::Inherit { overrides } => overrides
                .iter()
                .filter(|(key, _)| key.as_str() != "PATH")
                .map(|(key, value)| format!("{key}={value}"))
                .collect::<Vec<_>>()
                .tap_sorted(),
            EnvironmentPolicy::Replace(values) => std::iter::once("-i".to_string())
                .chain(
                    values
                        .iter()
                        .filter(|(key, _)| key.as_str() != "PATH")
                        .map(|(key, value)| format!("{key}={value}")),
                )
                .collect::<Vec<_>>()
                .tap_sorted_tail(),
        };
        let words = if overrides.is_empty() {
            command
        } else {
            std::iter::once("env".to_string())
                .chain(overrides)
                .chain(command)
                .collect()
        };
        // The cancel scope is registered BEFORE the first output callback
        // so a cancel issued by that callback lands here; the check after
        // the callback then stops all remote work — no setup, no engine.
        let scope = Arc::new(CancelScope::new());
        lock(&self.running).insert(request.build_id.raw_value.clone(), scope.clone());
        if request.stage_index == 0 {
            output(BuildProcessOutput {
                channel: BuildLogChannel::System,
                bytes: format!("Building on {device}: {directory}\n").into_bytes(),
            });
        }
        if scope.is_cancelled() {
            lock(&self.running).remove(&request.build_id.raw_value);
            return Ok(cancelled_remote_build());
        }
        let client = self.sync.client.clone();
        // Snapshot the mirror's pre-stage state for expected outputs so an
        // independent local edit made while the device compiles is never
        // overwritten when outputs are fetched. Capture the rollback baseline
        // once on stage 0 per build_id so multi-stage failures preserve the
        // pre-build PDF hash.
        let outputs_snapshot = lock(&self.outputs).clone();
        let output_baseline = self.sync.snapshot_mirror_baseline(&outputs_snapshot);
        let rollback_baseline: Option<HashMap<String, Option<String>>> = if request.stage_index == 0 {
            let hashes: HashMap<String, Option<String>> = output_baseline
                .iter()
                .map(|(path, state)| (path.clone(), state.as_ref().and_then(|(_, hash)| hash.clone())))
                .collect();
            *lock(&self.build_baselines) = Some((request.build_id.raw_value.clone(), hashes.clone()));
            Some(hashes)
        } else {
            lock(&self.build_baselines)
                .as_ref()
                .filter(|(id, _)| id == &request.build_id.raw_value)
                .map(|(_, hashes)| hashes.clone())
        };
        // The isolated output tree (never files) is created on the device
        // under this build's cancel scope, so a cancel during setup never
        // reaches the compiler. A refused path — a symlink redirecting
        // the live root or a child, even inside the project — fails the
        // stage like a failed launch.
        if let Some(directories) = self.output_setup_directories(request) {
            let mut arguments = vec![remote_root.clone()];
            arguments.extend(directories);
            let mut transcript = String::new();
            let prepared = client.stream(
                &remote_scripts::make_directories(),
                &arguments,
                false,
                &scope,
                &mut |data: &[u8], _| {
                    transcript.push_str(&String::from_utf8_lossy(data));
                },
            );
            if scope.is_cancelled() || matches!(prepared, Err(SshError::Cancelled)) {
                lock(&self.running).remove(&request.build_id.raw_value);
                return Ok(cancelled_remote_build());
            }
            match prepared {
                Ok(0) => {}
                Ok(_) => {
                    let detail = transcript
                        .lines()
                        .find_map(|line| line.strip_prefix("R/"))
                        .map(|path| format!(": {path} redirected"))
                        .unwrap_or_default();
                    lock(&self.running).remove(&request.build_id.raw_value);
                    return Err(BuildProcessExecutorError::LaunchFailed(format!(
                        "The remote build output directory could not be prepared{detail}."
                    )));
                }
                Err(error) => {
                    lock(&self.running).remove(&request.build_id.raw_value);
                    return Err(BuildProcessExecutorError::LaunchFailed(error.to_string()));
                }
            }
        } else if scope.is_cancelled() {
            lock(&self.running).remove(&request.build_id.raw_value);
            return Ok(cancelled_remote_build());
        }
        let mut arguments = vec![directory];
        arguments.extend(words);
        let mut emit = |data: &[u8], is_error: bool| {
            output(BuildProcessOutput {
                channel: if is_error {
                    BuildLogChannel::StandardError
                } else {
                    BuildLogChannel::StandardOutput
                },
                bytes: data.to_vec(),
            });
        };
        let streamed = client.stream(
            &remote_scripts::login_exec(),
            &arguments,
            true,
            &scope,
            &mut emit,
        );
        lock(&self.running).remove(&request.build_id.raw_value);
        let status = match streamed {
            Err(SshError::Cancelled) => return Ok(cancelled_remote_build()),
            Err(error) => {
                return Err(BuildProcessExecutorError::LaunchFailed(error.to_string()))
            }
            Ok(status) => status,
        };
        if status == 255 {
            return Err(BuildProcessExecutorError::LaunchFailed(format!(
                "The SSH connection to {device} failed."
            )));
        }
        // Fetch even after a failed stage: a partial PDF and the log are
        // what the user needs to see why.
        let outputs = lock(&self.outputs).clone();
        let mut fetched: Vec<String> = Vec::new();
        let mut placed = BTreeSet::new();
        let mut preserved: Vec<String> = Vec::new();
        let mut failure: Option<String> = None;
        let required = lock(&self.required_output).clone();
        #[cfg(any(windows, test))]
        let refused = required.as_ref().and_then(|required| {
            self.sync
                .adopt_output_case(&outputs, required)
                .unwrap_or_else(|error| Some(format!("Could not check {required} on {device}: {error}")))
        });
        #[cfg(not(any(windows, test)))]
        let refused: Option<String> = None;
        // shortcut: when fetch fails after placing the PDF its identity is
        // not reported; a failed build then keeps it beside the previous one
        // as another program's file and never deletes it.
        match self
            .sync
            .fetch_checked(&outputs, Some(&output_baseline), rollback_baseline.as_ref())
        {
            Ok((done, files, conflicts)) => {
                fetched = done;
                placed = files;
                preserved = conflicts;
            }
            Err(error) => {
                failure = Some(format!("Could not download the build outputs: {error}"));
            }
        }
        if failure.is_none() {
            if let Some(required) = &required {
                if preserved.contains(required) {
                    failure = Some(format!(
                        "{required} changed locally during the build; kept the local copy and saved the remote output beside it."
                    ));
                } else if !fetched.contains(required) {
                    failure = Some(refused.unwrap_or_else(|| {
                        format!("The build on {device} did not produce {required}.")
                    }));
                }
            }
        }
        if failure.is_none() && !preserved.is_empty() {
            output(BuildProcessOutput {
                channel: BuildLogChannel::System,
                bytes: format!(
                    "{} changed locally during the build; kept the local copy and saved the remote output beside it.\n",
                    preserved.join(", ")
                )
                .into_bytes(),
            });
        }
        if let Some(failure) = failure {
            // A successful stage without its PDF must not pass: the PDF on
            // screen would still be the previous build's.
            if status == 0 {
                return Err(BuildProcessExecutorError::LaunchFailed(failure));
            }
            output(BuildProcessOutput {
                channel: BuildLogChannel::System,
                bytes: format!("{failure}\n").into_bytes(),
            });
        }
        Ok(BuildProcessResult { exit_code: status, placed_outputs: Some(placed) })
    }

    fn cancel(&self, build_id: &BuildID) {
        if let Some(scope) = lock(&self.running).get(&build_id.raw_value) {
            scope.cancel();
        }
    }
}

/// Sorts all elements (for `Inherit` overrides).
trait TapSorted {
    fn tap_sorted(self) -> Self;
    fn tap_sorted_tail(self) -> Self;
}
impl TapSorted for Vec<String> {
    fn tap_sorted(mut self) -> Self {
        self.sort();
        self
    }
    /// Keeps the first element in place, sorts the rest (for `-i` + values).
    fn tap_sorted_tail(mut self) -> Self {
        if self.len() > 1 {
            self[1..].sort();
        }
        self
    }
}

/// The app side of `MirrorWriteGate`, global like Swift's
/// `MirrorWrites.shared`: an editor save holds a ticket while it checks
/// and replaces its file; a sync commit waits for the tickets to drain and
/// holds new saves back until it ends. Waiting commits go first, so a
/// stream of saves cannot starve them.
pub struct MirrorWrites {
    state: Mutex<MirrorWriteState>,
    changed: Condvar,
}

#[derive(Default)]
struct MirrorWriteState {
    writers: usize,
    committing: bool,
    pending_commits: usize,
}

impl MirrorWrites {
    const fn new() -> Self {
        Self {
            state: Mutex::new(MirrorWriteState {
                writers: 0,
                committing: false,
                pending_commits: 0,
            }),
            changed: Condvar::new(),
        }
    }

    pub fn shared() -> &'static MirrorWrites {
        static SHARED: MirrorWrites = MirrorWrites::new();
        &SHARED
    }

    pub fn enter(&self) {
        let mut state = lock(&self.state);
        while state.committing || state.pending_commits > 0 {
            state = self.changed.wait(state).unwrap_or_else(|e| e.into_inner());
        }
        state.writers += 1;
    }

    pub fn leave(&self) {
        let mut state = lock(&self.state);
        state.writers = state.writers.saturating_sub(1);
        if state.writers == 0 {
            self.changed.notify_all();
        }
    }

    /// RAII ticket — `leave` on drop.
    pub fn ticket(&self) -> MirrorWriteTicket<'_> {
        self.enter();
        MirrorWriteTicket { gate: self }
    }
}

pub struct MirrorWriteTicket<'a> {
    gate: &'a MirrorWrites,
}
impl Drop for MirrorWriteTicket<'_> {
    fn drop(&mut self) {
        self.gate.leave();
    }
}

impl MirrorWriteGate for MirrorWrites {
    fn begin_sync_commit(&self) {
        let mut state = lock(&self.state);
        state.pending_commits += 1;
        while state.committing || state.writers > 0 {
            state = self.changed.wait(state).unwrap_or_else(|e| e.into_inner());
        }
        state.pending_commits -= 1;
        state.committing = true;
    }

    fn end_sync_commit(&self) {
        let mut state = lock(&self.state);
        state.committing = false;
        self.changed.notify_all();
    }
}

// ─── Windows local-side tests ────────────────────────────────────────────────

/// The Windows pieces — ssh argv without ControlMaster, verbatim `\\?\`
/// paths, unholdable names, case-fold collisions, junctions — live beside
/// the code so they can reach the private helpers.
#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;

    /// A unique directory under the system temp folder, removed on drop.
    struct TempDir(PathBuf);
    impl TempDir {
        fn new(tag: &str) -> Self {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            Self(std::env::temp_dir().join(format!(
                "pitex-win-{tag}-{}-{nanos}",
                std::process::id()
            )))
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// A prepared mirror and its sync engine (the client never runs).
    fn mirror(tag: &str) -> (TempDir, RemoteSync) {
        let store = TempDir::new(tag);
        std::fs::create_dir_all(store.path()).unwrap();
        let project = RemoteProject::new(
            SshConnection::new("win", "host", None, None, None),
            "/srv/proj",
        );
        let mirror = RemoteMirror::prepare(project, store.path()).unwrap();
        let client = SshClient::new(mirror.project.connection.clone());
        (store, RemoteSync::new(mirror, client, None))
    }

    /// R16W-06, R16W-03: no further spelling of two names the device tells
    /// apart is created, Trash and Rename still reach both, and an edit of
    /// one is reported as left out, never as uploaded.
    #[test]
    fn r16w_06_a_third_spelling_is_refused_before_the_device_is_asked() {
        let (_store, mut sync) = mirror("r16w06-spelling");
        sync.client.ssh_executable = sync.mirror.directory.join("no-such-ssh.exe");
        std::fs::create_dir_all(sync.mirror.root()).unwrap();
        std::fs::write(sync.mirror.root().join("main.tex"), "edited").unwrap();
        lock(&sync.inner).clashing = ["Main.tex", "main.tex"].map(String::from).into();
        let refused = |result: Result<(), SshError>| result.unwrap_err().to_string().contains("letter case");
        assert!(refused(sync.create_file("MAIN.tex")));
        assert!(refused(sync.create_directory("MAIN.tex")));
        assert!(refused(sync.push_directory("MAIN.tex")));
        assert!(refused(sync.move_entry("other.tex", "MAIN.tex", None)));
        assert!(refused(sync.duplicate_entry("other.tex", "MAIN.tex")));
        // Renaming one of the two away gets as far as the device.
        assert!(!refused(sync.move_entry("main.tex", "chapter.tex", None)));
        assert!(sync.validate_workspace_path("main.tex").is_ok());

        let report = sync.push().unwrap();
        assert_eq!(report.failed, ["main.tex"]);
        assert!(report.uploaded.is_empty() && report.conflicts.is_empty());
    }

    #[test]
    fn ssh_arguments_carry_no_control_master() {
        let mut client =
            SshClient::new(SshConnection::new("w", "host", None, None, None));
        client.control_directory = Some(std::env::temp_dir());
        let argv = client.arguments("true", &[], false).unwrap();
        for flag in ["ControlMaster", "ControlPath", "ControlPersist"] {
            assert!(
                !argv.iter().any(|a| a.contains(flag)),
                "{flag} in {argv:?}"
            );
        }
    }

    /// R12W-07: after a case-only rename on the device the local copy has
    /// the device's names, so a build names an entry the device has, the
    /// Trash and Replace find the uploaded bytes, and an edit stays pending.
    #[test]
    fn a_case_only_device_rename_reaches_the_local_copy() {
        let (_store, sync) = mirror("case-rename");
        let root = sync.mirror.root();
        std::fs::create_dir_all(root.join("Figures")).unwrap();
        for (path, text) in [("Main.tex", "main"), ("Edited.tex", "mine"), ("Figures/Plot.pdf", "plot")] {
            std::fs::write(root.join(path), text).unwrap();
        }
        let map = |pairs: &[(&str, &str)]| -> HashMap<String, String> {
            pairs.iter().map(|(path, text)| (path.to_string(), sha256_hex(text.as_bytes()))).collect()
        };
        let remote = map(&[("main.tex", "main"), ("edited.tex", "base"), ("figures/plot.pdf", "plot")]);
        let mut manifest = map(&[("Main.tex", "main"), ("Edited.tex", "base"), ("Figures/Plot.pdf", "plot")]);
        let mut local: HashMap<String, String> = remote
            .keys()
            .chain(manifest.keys())
            .filter_map(|path| Some((path.clone(), sync.local_hash(path)?)))
            .collect();
        // As pull() runs them.
        let known = spellings(remote.keys());
        adopt_case_renames(&root, &remote, &known, &mut manifest, &mut HashMap::new(), &mut local);
        assert_eq!(SyncPlanner::pull(&remote, &manifest, &local), PullPlan::default());
        let (renamed, held) = take_device_case(&root, &known);
        assert_eq!((renamed.len(), held.len()), (4, 0), "{renamed:?} {held:?}");
        {
            let mut inner = lock(&sync.inner);
            inner.manifest = manifest;
            sync.save_manifest(&mut inner).unwrap();
        }
        let mut on_disk: Vec<String> = sync.local_hashes().into_keys().collect();
        on_disk.sort();
        assert_eq!(on_disk, ["edited.tex", "figures/plot.pdf", "main.tex"]);
        assert_eq!(std::fs::read_to_string(root.join("edited.tex")).unwrap(), "mine");
        assert!(!sync.has_unsynced_changes(["main.tex", "figures/plot.pdf"]));
        assert!(sync.has_unsynced_changes(["edited.tex"]));
        let inner = lock(&sync.inner);
        assert_eq!(sync.displacement_baseline(&inner, "main.tex").unwrap().files.len(), 1);
        assert_eq!(sync.displacement_baseline(&inner, "figures").unwrap().files.len(), 1);
        let error = sync.displacement_baseline(&inner, "edited.tex").err().unwrap();
        assert!(error.to_string().contains("edited.tex"), "{error}");
    }

    #[test]
    fn device_case_changes_never_merge_distinct_local_spellings() {
        let (_store, sync) = mirror("unicode");
        let root = sync.mirror.root();
        std::fs::write(root.join("straße.tex"), "draft").unwrap();
        std::fs::write(root.join("strasse.tex"), "chapter").unwrap();
        let mut inner = lock(&sync.inner);
        inner.manifest.insert("strasse.tex".into(), sha256_hex(b"chapter"));
        let remote = HashMap::from([("STRASSE.tex".into(), sha256_hex(b"chapter"))]);
        let report = sync.apply_listing(&mut inner, remote, Vec::new()).unwrap();
        assert_eq!(report.renamed, [("strasse.tex".to_string(), "STRASSE.tex".to_string())]);
        assert!(!report.is_partial(), "{report:?}");
        assert_eq!(std::fs::read(root.join("straße.tex")).unwrap(), b"draft");
        assert_eq!(std::fs::read(root.join("STRASSE.tex")).unwrap(), b"chapter");
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 2);
        assert_eq!(manifest_key(&root, "straße.tex", &inner.manifest), "straße.tex");
    }

    #[test]
    fn a_unicode_expansion_alone_never_renames_a_local_draft() {
        let (_store, sync) = mirror("sharp-s");
        let root = sync.mirror.root();
        std::fs::write(root.join("straße.tex"), "draft").unwrap();
        let device = ["strasse.tex".to_owned()];
        let (renamed, held) = take_device_case(&root, &spellings(device.iter()));
        assert!(renamed.is_empty());
        assert!(held.is_empty(), "unrelated ß draft must not poison held: {held:?}");
        assert_eq!(std::fs::read(root.join("straße.tex")).unwrap(), b"draft");
    }

    #[test]
    fn first_pull_reports_unrepresentable_and_colliding_empty_directories() {
        let (_store, sync) = mirror("empty");
        let dirs = ["Figures", "figures", "notes.", "valid"].map(String::from).to_vec();
        let report = sync.apply_listing(&mut lock(&sync.inner), HashMap::new(), dirs).unwrap();
        assert!(report.is_partial());
        for name in ["Figures", "figures", "notes."] {
            assert!(report.failed.iter().any(|error| error.contains(name)), "{report:?}");
        }
        assert!(!sync.mirror.root().join("Figures").exists());
        assert!(sync.mirror.root().join("valid").is_dir());
    }

    /// R12W-15: a device folder whose name Windows trims or refuses opens as
    /// an SSH project, in a folder of its own; one that an earlier version
    /// could make under the device's name keeps its files.
    #[test]
    fn a_device_folder_windows_cannot_name_opens_as_an_ssh_project() {
        let store = TempDir::new("names");
        let prepare = |name: &str| {
            let connection = SshConnection::new("dev", "example.local", None, None, None);
            RemoteMirror::prepare(RemoteProject::new(connection, format!("/home/me/{name}")), store.path())
                .unwrap_or_else(|error| panic!("{name:?}: {error}"))
        };
        let names = ["paper", "Smith et al.", "Smith et al", "notes ", "paper:v2", "draft?", "aux", "a\\b", "\\Users"];
        let mut roots = HashSet::new();
        for name in names {
            let mirror = prepare(name);
            let root = mirror.root();
            std::fs::write(root.join("main.tex"), name).unwrap();
            let known = RemoteMirror::containing(&root.join("main.tex"), store.path());
            assert_eq!(known.as_ref().map(|known| &known.project), Some(&mirror.project), "{name:?} at {root:?}");
            assert_eq!(known.unwrap().project.remote_root, format!("/home/me/{name}"));
            assert!(std::fs::canonicalize(&root).unwrap().starts_with(std::fs::canonicalize(store.path()).unwrap()));
            assert!(roots.insert(std::fs::canonicalize(&root).unwrap()), "{name:?} shares {root:?}");
        }
        let old = prepare("x\\y");
        std::fs::remove_dir(old.root()).unwrap();
        std::fs::create_dir_all(old.directory.join("project").join("x").join("y")).unwrap();
        std::fs::write(old.directory.join("project").join("x").join("y").join("main.tex"), "kept").unwrap();
        assert_eq!(std::fs::read_to_string(prepare("x\\y").root().join("main.tex")).unwrap(), "kept");
        assert!(RemoteMirror::containing(&old.root(), store.path()).is_some());
    }

    #[test]
    fn verbatim_prefixed_paths_still_resolve() {
        let (store, sync) = mirror("verbatim");
        // `canonicalize` spells the root verbatim on Windows; the mirror is
        // still found and still judged link-free from that spelling.
        let verbatim = std::fs::canonicalize(sync.mirror.root()).unwrap();
        assert!(
            matches!(
                verbatim.components().next(),
                Some(Component::Prefix(prefix))
                    if matches!(prefix.kind(), std::path::Prefix::VerbatimDisk(_))
            ),
            "{verbatim:?} is not a verbatim disk path"
        );
        let inside = verbatim.join("a.tex");
        std::fs::write(&inside, "x").unwrap();
        assert_eq!(
            RemoteMirror::containing(&inside, store.path()).map(|m| m.project),
            Some(sync.mirror.project.clone())
        );
        assert!(is_free_of_symlinks(&inside));
        assert_eq!(sync.remote_path(&inside).as_deref(), Some("/srv/proj/a.tex"));
    }

    #[test]
    fn names_windows_cannot_hold_fail_per_file() {
        for path in [
            "NUL",
            "aux.tex",
            "con.txt",
            "lpt1",
            "COM9.tex",
            "name.",
            "name ",
            "a?b",
            "dir/x:y",
            "dir/CON/f.tex",
        ] {
            assert!(
                !RemoteSyncRules::is_supported_local_path(path),
                "{path} must be refused"
            );
        }
        for path in ["main.tex", "auxiliary.tex", "conversions/x", "file .tex"] {
            assert!(
                RemoteSyncRules::is_supported_local_path(path),
                "{path} must be allowed"
            );
        }
        // …and no mirror path is ever produced for them.
        let (_store, sync) = mirror("names");
        assert!(sync.contained_url("aux.tex", true).is_none());
        assert!(sync.contained_url("dir/NUL.tex", true).is_none());
        // R9W-01: a backslash name never becomes a path outside the mirror.
        assert!(sync.contained_url("..\\..\\..\\Desktop\\x", true).is_none());
        assert!(sync.contained_url("\\Users\\Public\\x.tex", false).is_none());
    }

    #[test]
    fn remote_paths_colliding_on_case_are_reported() {
        let remote = ["Main.tex", "main.TEX", "sub/A.tex", "sub/b.tex"]
            .into_iter()
            .map(String::from)
            .collect::<Vec<_>>();
        assert_eq!(
            RemoteSyncRules::case_clashing_groups(remote.iter()),
            vec![vec!["Main.tex".to_string(), "main.TEX".to_string()]]
        );
        // A parent that differs only in case folds the file too.
        let remote = ["Sub/a.tex", "sub/a.tex"]
            .into_iter()
            .map(String::from)
            .collect::<Vec<_>>();
        assert_eq!(
            RemoteSyncRules::case_clashing_groups(remote.iter()).len(),
            1,
            "the clashing pair is reported, not silently merged"
        );
    }

    #[test]
    fn resolve_refuses_clashing_and_unsupported_names() {
        let (_store, sync) = mirror("resolve");
        {
            let mut inner = lock(&sync.inner);
            inner.clashing = ["Main.tex", "main.tex"]
                .into_iter()
                .map(String::from)
                .collect();
        }
        // Refusal comes before any ssh call, so a dead connection is fine.
        let err = sync.resolve("main.tex", false).unwrap_err().to_string();
        assert!(err.contains("letter case"), "{err}");
        let err = sync.resolve("main.tex", true).unwrap_err().to_string();
        assert!(err.contains("letter case"), "{err}");
        let err = sync.resolve("aux.tex", false).unwrap_err().to_string();
        assert!(err.contains("Windows can"), "{err}");
    }

    #[test]
    fn junctions_count_as_links() {
        let outside = TempDir::new("outside");
        std::fs::create_dir_all(outside.path()).unwrap();
        std::fs::write(outside.path().join("escaped.tex"), "x").unwrap();
        let (_store, sync) = mirror("junction");
        let link = sync.mirror.root().join("link");
        // `mklink /J` (a junction) needs no privilege; a directory symlink
        // does — try both, skip if neither is permitted.
        let made = std::os::windows::fs::symlink_dir(outside.path(), &link).is_ok()
            || Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(&link)
                .arg(outside.path())
                .status()
                .map(|s| s.success())
                .unwrap_or(false);
        if !made {
            eprintln!("skipped: creating a junction or symlink not permitted");
            return;
        }
        assert!(
            sync.contained_url("link/inside.tex", true).is_none(),
            "a junctioned directory must not redirect a write"
        );
        assert!(!is_free_of_symlinks(&link.join("inside.tex")));
        assert!(
            !sync.local_hashes().contains_key("link/escaped.tex"),
            "the local scan neither descends nor hashes a junction"
        );
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalShell {
    Posix,
    Cmd,
    PowerShell,
    Wsl,
}

/// Escapes `arg` as a PowerShell single-quoted string literal, doubling all
/// five single-quote characters recognized by PowerShell (`CharTraits.IsSingleQuote`).
pub fn quote_powershell(arg: &str) -> String {
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('\'');
    for c in arg.chars() {
        if matches!(c, '\'' | '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}') {
            out.push(c);
        }
        out.push(c);
    }
    out.push('\'');
    out
}

/// The device command that opens a login shell in `target`. It holds no
/// `"`: Windows PowerShell 5.1 passes inner `"` to `ssh.exe` unescaped and
/// `cmd.exe` toggles its quoting on each one (R9W-08, R9W-09). `set -f` and
/// an empty `IFS` keep `$1` one word without quotes.
fn remote_login_command(target: &str) -> String {
    format!(
        "/bin/sh -c 'set -f; IFS=; cd -- $1 && exec ${{SHELL:-/bin/sh}} -l' sh {}",
        SshClient::quote(target)
    )
}

fn format_local_shell_command(argv: &[String], shell: LocalShell) -> Result<String, SshError> {
    // R9W-08 and R9W-09: neither native Windows shell can pass a `"` inside an
    // argument through to `ssh.exe` safely; only user data can hold one.
    if matches!(shell, LocalShell::Cmd | LocalShell::PowerShell)
        && argv.iter().skip(1).any(|a| a.contains('"'))
    {
        return Err(SshError::Remote {
            status: -1,
            message: "The SSH terminal command cannot pass '\"' through the Windows shell; rename the folder or connection field that holds it.".into(),
        });
    }
    match shell {
        LocalShell::Posix | LocalShell::Wsl => Ok(argv
            .iter()
            .enumerate()
            .map(|(i, a)| if i == 0 { a.clone() } else { SshClient::quote(a) })
            .collect::<Vec<_>>()
            .join(" ")),
        LocalShell::PowerShell => {
            let mut parts = Vec::with_capacity(argv.len());
            for (i, a) in argv.iter().enumerate() {
                if i == 0 {
                    parts.push(format!("& {}", quote_powershell(a)));
                } else {
                    parts.push(quote_powershell(a));
                }
            }
            Ok(parts.join(" "))
        }
        LocalShell::Cmd => {
            let mut parts = Vec::with_capacity(argv.len());
            for a in argv {
                if a.contains('%') {
                    return Err(SshError::Remote {
                        status: -1,
                        message: "cmd.exe cannot safely quote '%' in SSH terminal commands; switch the terminal shell to PowerShell.".into(),
                    });
                }
                let escaped = a.replace('"', "\\\"");
                parts.push(format!("\"{escaped}\""));
            }
            Ok(parts.join(" "))
        }
    }
}

fn is_descendant_rel(candidate: &str, ancestor: &str) -> bool {
    candidate
        .strip_prefix(ancestor)
        .is_some_and(|rest| rest.starts_with('/'))
}

fn remap_path_prefix(key: &str, from: &str, to: &str) -> Option<String> {
    if key == from {
        Some(to.to_string())
    } else {
        key.strip_prefix(from)
            .and_then(|rest| rest.strip_prefix('/'))
            .map(|rest| format!("{to}/{rest}"))
    }
}

fn remap_manifest_prefix(map: &mut HashMap<String, String>, from: &str, to: &str) {
    remap_map_prefix(map, from, to);
}

fn remap_map_prefix<V>(map: &mut HashMap<String, V>, from: &str, to: &str) {
    let keys: Vec<String> = map
        .keys()
        .filter(|k| *k == from || is_descendant_rel(k, from))
        .cloned()
        .collect();
    for key in keys {
        if let Some(value) = map.remove(&key) {
            if let Some(next) = remap_path_prefix(&key, from, to) {
                map.insert(next, value);
            }
        }
    }
}

fn copy_map_prefix<V: Clone>(map: &mut HashMap<String, V>, from: &str, to: &str) {
    let entries: Vec<(String, V)> = map
        .iter()
        .filter_map(|(k, v)| remap_path_prefix(k, from, to).map(|next| (next, v.clone())))
        .collect();
    for (k, v) in entries {
        map.insert(k, v);
    }
}

fn remap_set_prefix(set: &mut BTreeSet<String>, from: &str, to: &str) {
    let keys: Vec<String> = set
        .iter()
        .filter(|k| *k == from || is_descendant_rel(k, from))
        .cloned()
        .collect();
    for key in keys {
        set.remove(&key);
        if let Some(next) = remap_path_prefix(&key, from, to) {
            set.insert(next);
        }
    }
}

fn remove_prefix_from_map<V>(map: &mut HashMap<String, V>, prefix: &str) {
    map.retain(|k, _| k != prefix && !is_descendant_rel(k, prefix));
}

fn remove_prefix_from_set(set: &mut BTreeSet<String>, prefix: &str) {
    set.retain(|k| k != prefix && !is_descendant_rel(k, prefix));
}

/// Moves local files to this computer's Trash: the app's `trash_items`.
pub type LocalTrash<'a> = dyn Fn(&[PathBuf]) -> Result<(), String> + 'a;

fn local_trash_error(message: String) -> SshError {
    SshError::Remote { status: -1, message }
}

#[derive(Default, PartialEq, Eq)]
struct Displacement {
    files: BTreeSet<PathBuf>,
    directories: BTreeSet<PathBuf>,
    local_only: Vec<PathBuf>,
}

/// Removes empty ancestor directories inside `mirror_root` after deleting a
/// file, stopping before `mirror_root` itself or any non-empty directory.
fn prune_empty_mirror_ancestors(mirror_root: &Path, mut dir: Option<&Path>) {
    while let Some(current) = dir {
        if current == mirror_root || !current.starts_with(mirror_root) {
            break;
        }
        if std::fs::remove_dir(current).is_err() {
            break;
        }
        dir = current.parent();
    }
}

/// Removes `dir` only if it and every subdirectory inside it contain no files
/// or symlinks at all. Returns `Ok(true)` if removed, `Ok(false)` if any
/// non-directory entry was found (leaving everything intact).
fn remove_if_empty_dir_tree(dir: &Path) -> Result<bool, std::io::Error> {
    let mut subdirs = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let meta = std::fs::symlink_metadata(&path)?;
        if meta.is_dir() && !is_reparse_point(&meta) {
            subdirs.push(path);
        } else {
            return Ok(false);
        }
    }
    for sub in subdirs {
        if !remove_if_empty_dir_tree(&sub)? {
            return Ok(false);
        }
    }
    std::fs::remove_dir(dir)?;
    Ok(true)
}

/// Picks a non-colliding sibling path for a remote build output that could not
/// overwrite an externally modified local mirror file.
fn unique_remote_build_copy_path(dest: &Path) -> PathBuf {
    let parent = dest.parent().unwrap_or_else(|| Path::new("."));
    let stem = dest
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "output".to_string());
    let ext = dest
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    let base = parent.join(format!("{stem} (from remote build){ext}"));
    if !item_exists(&base) {
        return base;
    }
    for n in 2..=999 {
        let candidate = parent.join(format!("{stem} (from remote build {n}){ext}"));
        if !item_exists(&candidate) {
            return candidate;
        }
    }
    parent.join(format!("{stem} (from remote build-{}){ext}", std::process::id()))
}

fn copy_mirror_recursive(from: &Path, to: &Path) -> Result<(), SshError> {
    let meta = std::fs::symlink_metadata(from).map_err(remote_io)?;
    if meta.file_type().is_dir() && !is_reparse_point(&meta) {
        std::fs::create_dir(to).map_err(remote_io)?;
        for entry in std::fs::read_dir(from).map_err(remote_io)? {
            let entry = entry.map_err(remote_io)?;
            copy_mirror_recursive(&entry.path(), &to.join(entry.file_name()))?;
        }
        Ok(())
    } else if meta.file_type().is_file() && !is_reparse_point(&meta) {
        let mut src = std::fs::File::open(from).map_err(remote_io)?;
        let mut dst = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(to)
            .map_err(remote_io)?;
        if let Err(err) = std::io::copy(&mut src, &mut dst) {
            drop(dst);
            let _ = std::fs::remove_file(to);
            return Err(remote_io(err));
        }
        #[cfg(unix)]
        {
            let _ = dst.set_permissions(meta.permissions());
        }
        Ok(())
    } else {
        Ok(())
    }
}

// ─── Remote git helpers ──────────────────────────────────────────────────────

#[cfg(test)]
mod git_tests {
    use super::*;

    #[cfg(unix)]
    fn no_local_trash(urls: &[PathBuf]) -> Result<(), String> {
        panic!("unexpected local Trash: {urls:?}")
    }

    fn mirror(remote_root: &str) -> RemoteMirror {
        RemoteMirror {
            directory: PathBuf::from("/store/slug"),
            project: RemoteProject::new(
                SshConnection::new("dev", "example.local", None, None, None),
                remote_root,
            ),
        }
    }

    /// R9W-01: a `\` in a device name is a separator on Windows; such a
    /// name is refused there like the other unsupported names, so it never
    /// reaches a path outside the mirror. The check builds on every host.
    #[test]
    fn backslash_names_are_unsupported_on_windows() {
        for path in [
            "..\\..\\..\\..\\..\\..\\..\\..\\Documents\\x.tex",
            "figs\\plot.pdf",
            "\\Users\\Public\\x.tex",
            "dir/..\\x.tex",
        ] {
            assert!(!RemoteSyncRules::is_supported_local_path(path), "{path}");
        }
        assert!(RemoteSyncRules::is_supported_local_path("figs/plot.pdf"));
        // The git panel's mapping refuses them on Windows; on Unix the name
        // is one ordinary file inside the mirror.
        let project = mirror("/srv/p");
        let mapped = project.local_path("/srv/p", "..\\..\\x.tex");
        if cfg!(windows) {
            assert_eq!(mapped, None);
        } else {
            assert_eq!(mapped, Some(project.root().join("..\\..\\x.tex")));
        }
    }

    /// R9W-12: folders that differ only in case put their files in one
    /// local folder, so the files clash; and a file on disk under the other
    /// spelling keeps the manifest's name.
    #[test]
    fn case_only_folder_twins_clash_and_keep_the_manifest_spelling() {
        let remote: Vec<String> = ["Sub/a.tex", "sub/b.tex", "other/c.tex"].into_iter().map(String::from).collect();
        assert_eq!(
            RemoteSyncRules::case_clashing_groups(remote.iter()),
            vec![vec!["Sub/a.tex".to_string(), "sub/b.tex".to_string()]]
        );
        let same: Vec<String> = ["Sub/a.tex", "Sub/b.tex"].into_iter().map(String::from).collect();
        assert!(RemoteSyncRules::case_clashing_groups(same.iter()).is_empty());

        let manifest: HashMap<String, String> = [("sub/b.tex".to_string(), "h1".to_string())].into();
        let local: HashMap<String, String> =
            [("Sub/b.tex".to_string(), "h2".to_string()), ("new.tex".to_string(), "h3".to_string())].into();
        let folded = |a: &str, b: &str| fold_case_bmp(a) == fold_case_bmp(b);
        let mut spelled: Vec<(String, String)> =
            manifest_spelling_with(local, &manifest, folded).into_iter().collect();
        spelled.sort();
        assert_eq!(spelled, [("new.tex".to_string(), "h3".to_string()), ("sub/b.tex".to_string(), "h2".to_string())]);
        // R10W-03: Save's check and a one-file push look the path up the same way.
        assert_eq!(respelled_with("Sub/b.tex", &spellings(manifest.keys()), folded), "sub/b.tex");
        assert_eq!(respelled_with("new.tex", &spellings(manifest.keys()), folded), "new.tex");
    }

    #[test]
    fn empty_directory_names_participate_in_windows_path_checks() {
        let paths = ["Figures/", "figures/", "Notes", "notes/", "valid/"].map(String::from);
        assert_eq!(
            RemoteSyncRules::case_clashing_groups(paths.iter()),
            [vec!["Figures/", "figures/"], vec!["Notes", "notes/"]]
        );
        assert!(!RemoteSyncRules::is_supported_local_path("notes."));
    }

    /// R10W-05: a device file and a folder that differ only in case clash as
    /// one group; the same spelling is a type change, not a clash.
    #[test]
    fn a_file_and_a_folder_that_differ_in_case_clash() {
        let paths: Vec<String> = ["Data", "data/x.csv", "data/y.csv", "main.tex"].into_iter().map(String::from).collect();
        assert_eq!(
            RemoteSyncRules::case_clashing_groups(paths.iter()),
            vec![vec!["Data".to_string(), "data/x.csv".to_string(), "data/y.csv".to_string()]]
        );
        let type_change: Vec<String> = ["data", "data/x.csv"].into_iter().map(String::from).collect();
        assert!(RemoteSyncRules::case_clashing_groups(type_change.iter()).is_empty());
    }

    fn hashes(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    /// R10W-04, R12W-07: a case-only rename on the device re-keys the local
    /// entry (a file or every file of a folder), so nothing clashes and the
    /// device's edits arrive. An edit here stays one: Save uploads it over
    /// the bytes it was made from, or it conflicts with newer ones.
    #[test]
    fn case_only_device_rename_adopts_the_new_spelling() {
        let remote = hashes(&[("main.tex", "h2"), ("figures/a.png", "a"), ("edited.tex", "e"), ("both.tex", "theirs")]);
        let mut manifest = hashes(&[
            ("Main.tex", "h1"),
            ("Figures/a.png", "a"),
            ("Figures/gone.png", "g"),
            ("Edited.tex", "e"),
            ("Both.tex", "b"),
        ]);
        let mut local = hashes(&[
            ("Main.tex", "h1"),
            ("main.tex", "h1"),
            ("Figures/a.png", "a"),
            ("Figures/gone.png", "g"),
            ("Edited.tex", "mine"),
            ("Both.tex", "mine"),
        ]);
        let theirs = RemoteFileState::File("theirs".into());
        let mut conflicts = HashMap::from([("Both.tex".to_string(), theirs.clone())]);
        let folded = |a: &str, b: &str| fold_case_bmp(a) == fold_case_bmp(b);
        adopt_case_renames_with(&remote, &spellings(remote.keys()), &mut manifest, &mut conflicts, &mut local, folded);
        assert_eq!(
            manifest,
            hashes(&[
                ("main.tex", "h1"),
                ("figures/a.png", "a"),
                ("figures/gone.png", "g"),
                ("edited.tex", "e"),
                ("both.tex", "b"),
            ])
        );
        assert_eq!(conflicts, HashMap::from([("both.tex".to_string(), theirs)]));
        assert!(RemoteSyncRules::case_clashing_groups(remote.keys().chain(manifest.keys())).is_empty());
        let plan = SyncPlanner::pull(&remote, &manifest, &local);
        assert_eq!(plan.download, ["main.tex"], "the device's edit arrives");
        assert_eq!(plan.delete, ["figures/gone.png"], "removed with the rename");
        assert_eq!(plan.conflicts, ["both.tex"]);
        assert_eq!(local.get("edited.tex").map(String::as_str), Some("mine"), "the edit waits for Save");
    }

    /// Two device names that fold together stay a clash; neither is adopted.
    #[test]
    fn case_twins_on_the_device_are_not_adopted() {
        let remote = hashes(&[("Main.tex", "a"), ("MAIN.tex", "b")]);
        let mut manifest = hashes(&[("main.tex", "a")]);
        adopt_case_renames(
            Path::new("absent"),
            &remote,
            &spellings(remote.keys()),
            &mut manifest,
            &mut HashMap::new(),
            &mut hashes(&[("main.tex", "a")]),
        );
        assert_eq!(manifest, hashes(&[("main.tex", "a")]));
    }

    /// R12W-07: the local copy takes the device's case on disk: a file, a
    /// folder, and a file inside a renamed folder. What only this computer
    /// has (an edit, a new file) comes along, and no file replaces another.
    #[test]
    fn a_case_only_device_rename_reaches_the_files_here() {
        let root = &std::env::temp_dir().join(format!("pitex-device-case-{}", std::process::id()));
        std::fs::create_dir_all(root.join("Figures/Old")).unwrap();
        for (path, text) in [
            ("Main.tex", "edited here"),
            ("Figures/Plot.pdf", "plot"),
            ("Figures/new.tex", "only here"),
            ("Figures/Old/a.tex", "a"),
            ("same.tex", "same"),
            ("straße.tex", "sharp"),
            ("strasse.tex", "double"),
        ] {
            std::fs::write(root.join(path), text).unwrap();
        }
        let device: Vec<String> =
            ["main.tex", "figures/plot.pdf", "figures/Old/a.tex", "same.tex", "strasse.tex", "Empty/"].map(String::from).to_vec();
        let (renamed, held) = take_device_case(root, &spellings(device.iter()));
        let renamed: Vec<(&str, &str)> = renamed.iter().map(|(old, new)| (old.as_str(), new.as_str())).collect();
        assert_eq!(
            renamed,
            [("Main.tex", "main.tex"), ("Figures/Plot.pdf", "figures/plot.pdf"), ("Figures", "figures")],
            "the inside of a folder comes before the folder"
        );
        assert!(held.is_empty(), "{held:?}");
        let names = |folder: &str| {
            let mut names: Vec<String> = std::fs::read_dir(root.join(folder))
                .unwrap()
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .collect();
            names.sort();
            names
        };
        assert_eq!(names(""), ["figures", "main.tex", "same.tex", "strasse.tex", "straße.tex"]);
        assert_eq!(names("figures"), ["Old", "new.tex", "plot.pdf"]);
        let text = |path: &str| std::fs::read_to_string(root.join(path)).unwrap();
        assert_eq!(text("main.tex"), "edited here");
        assert_eq!(text("figures/new.tex"), "only here");
        assert_eq!((text("straße.tex"), text("strasse.tex")), ("sharp".into(), "double".into()));
        let again = take_device_case(root, &spellings(device.iter()));
        assert_eq!(again, (Vec::new(), Vec::new()), "nothing is left to rename");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_blocked_case_rename_restores_the_source_without_replacing_the_destination() {
        let root = std::env::temp_dir().join(format!("pitex-case-rollback-{}", std::process::id()));
        let _cleanup = RemoveOnDrop(root.clone());
        std::fs::create_dir(&root).unwrap();
        let source = root.join("source.tex");
        let target = root.join("target.tex");
        std::fs::write(&source, "draft").unwrap();
        std::fs::write(&target, "other").unwrap();
        assert!(rename_case(&source, &target).is_err());
        assert_eq!(std::fs::read(source).unwrap(), b"draft");
        assert_eq!(std::fs::read(target).unwrap(), b"other");
        assert_eq!(std::fs::read_dir(root).unwrap().count(), 2);
    }

    #[test]
    fn device_case_changes_keep_unrelated_siblings_and_support_long_leaves() {
        let root = std::env::temp_dir().join(format!("pitex-case-long-{}", std::process::id()));
        let _cleanup = RemoveOnDrop(root.clone());
        std::fs::create_dir(&root).unwrap();
        let sibling = root.join(".pitex-case-Main.tex");
        let long = format!("A{}.tex", "b".repeat(244));
        std::fs::write(root.join("Main.tex"), "main").unwrap();
        std::fs::write(root.join(&long), "long").unwrap();
        std::fs::write(&sibling, "notes").unwrap();
        let device = ["main.tex".into(), long.to_lowercase()];
        let (renamed, held) = take_device_case(&root, &spellings(device.iter()));
        assert!(held.is_empty(), "{held:?}");
        assert_eq!(renamed.len(), 2);
        assert_eq!(std::fs::read(sibling).unwrap(), b"notes");
        assert_eq!(std::fs::read(root.join("main.tex")).unwrap(), b"main");
        assert_eq!(std::fs::read(root.join(long.to_lowercase())).unwrap(), b"long");
    }

    /// R12W-07: a file made in a folder the manifest spells another way goes
    /// into the device's folder, not into a second one beside it.
    #[test]
    fn a_new_file_uploads_into_the_devices_folder() {
        let manifest = hashes(&[("figures/a.tex", "a")]);
        let folded = |a: &str, b: &str| fold_case_bmp(a) == fold_case_bmp(b);
        assert_eq!(
            manifest_spelling_with(hashes(&[("Figures/new.tex", "n")]), &manifest, folded),
            hashes(&[("figures/new.tex", "n")])
        );
        assert_eq!(respelled_with("Figures/new.tex", &spellings(manifest.keys()), folded), "figures/new.tex");
    }

    /// R12W-15: names Windows trims or refuses get one it can hold.
    #[test]
    fn a_device_folder_gets_a_name_windows_can_hold() {
        for (device, here) in [
            ("paper", "paper"),
            ("Smith et al.", "Smith et al"),
            ("notes ", "notes"),
            ("paper:v2", "paper-v2"),
            ("draft?", "draft-"),
            ("aux", "_aux"),
            ("con.old", "_con.old"),
            ("COM¹", "_COM¹"),
            ("lpt².tex", "_lpt².tex"),
            ("COM³.aux", "_COM³.aux"),
            ("com²", "_com²"),
            ("LPT¹", "_LPT¹"),
            ("lpt³.log", "_lpt³.log"),
            ("a\\b", "a-b"),
            ("\\Users\\Public", "-Users-Public"),
            (". .", "root"),
            ("논문 1", "논문 1"),
        ] {
            assert_eq!(RemoteSyncRules::local_folder_name(device), here, "{device:?}");
            assert!(RemoteSyncRules::is_supported_local_path(here), "{here:?}");
        }
    }

    /// The text both apps run (`testRemoteScriptsMatchTheGoldenFixtures`).
    #[test]
    fn git_runs_the_script_the_mac_app_runs() {
        let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../Fixtures/expected/remote-scripts/gitExec.sh");
        assert_eq!(GIT_EXEC, std::fs::read_to_string(fixture).unwrap());
    }

    #[test]
    fn case_only_renames_fold_non_ascii_names() {
        assert!(names_fold_together("Übung.tex", "übung.tex"));
        assert!(names_fold_together("Main.tex", "main.TEX"));
        assert!(!names_fold_together("Übung.tex", "uebung.tex"));
    }

    #[test]
    fn local_path_maps_repo_at_remote_root() {
        let mirror = mirror("/srv/repo");
        assert_eq!(
            mirror.local_path("/srv/repo", "chapters/one.tex"),
            Some(mirror.root().join("chapters").join("one.tex"))
        );
    }

    #[test]
    fn local_path_maps_repo_above_remote_root() {
        // The opened project is `sub` inside repo `/srv/repo`: changes
        // under `sub/…` map into the mirror, everything else has no copy.
        let mirror = mirror("/srv/repo/sub");
        assert_eq!(
            mirror.local_path("/srv/repo", "sub/a.tex"),
            Some(mirror.root().join("a.tex"))
        );
        assert_eq!(mirror.local_path("/srv/repo", "other/x.tex"), None);
        assert_eq!(mirror.local_path("/srv/repo", "a.tex"), None);
    }

    #[test]
    fn local_path_rejects_paths_outside_and_escapes() {
        let mirror = mirror("/srv/repo");
        assert_eq!(mirror.local_path("/srv/repo", "../outside.tex"), None);
        assert_eq!(mirror.local_path("/elsewhere", "a.tex"), None);
        // `/srv/repo-other` shares a string prefix but not the directory.
        assert_eq!(mirror.local_path("/srv/repo-other", "a.tex"), None);
        // A repo nested below remote_root maps with the infix kept.
        assert_eq!(
            mirror.local_path("/srv/repo/inner", "a.tex"),
            Some(mirror.root().join("inner").join("a.tex"))
        );
    }

    #[test]
    fn normalize_git_device_path_resolves_dots() {
        assert_eq!(normalize_git_device_path("/a//b/./c"), "/a/b/c");
        assert_eq!(normalize_git_device_path("/a/b/../c"), "/a/c");
        assert_eq!(normalize_git_device_path("/a/.."), "/");
        assert_eq!(normalize_git_device_path("/"), "/");
        assert_eq!(normalize_git_device_path("/srv/repo/"), "/srv/repo");
    }

    #[test]
    fn interactive_shell_command_quotes_per_local_shell_and_rejects_control_chars() {
        let conn = SshConnection::new(
            "lab",
            "gpu.example.edu",
            Some("alice".into()),
            Some(2222),
            Some("~/.ssh/id_ed25519".into()),
        );
        let mirror = RemoteMirror {
            project: RemoteProject::new(conn, "/srv/my paper"),
            directory: PathBuf::from("/tmp/m"),
        };
        let client = SshClient::new(mirror.project.connection.clone());
        let sync = RemoteSync::new(mirror, client, None);

        let posix = sync
            .interactive_shell_command(Some("chapters/sec 1"), LocalShell::Posix)
            .unwrap();
        assert!(posix.contains("'-p' '2222'"));
        assert!(posix.contains("'IdentitiesOnly=yes'"));
        assert!(posix.contains("'--' 'alice@gpu.example.edu'"));
        assert!(posix.contains("/bin/sh -c"));
        assert!(posix.contains("/srv/my paper/chapters/sec 1"));

        let cmd = sync
            .interactive_shell_command(Some("chapters/sec 1"), LocalShell::Cmd)
            .unwrap();
        assert!(cmd.contains("\"--\" \"alice@gpu.example.edu\""));
        assert!(cmd.contains("/bin/sh -c"));

        let pwsh = sync
            .interactive_shell_command(Some("chapters/sec 1"), LocalShell::PowerShell)
            .unwrap();
        assert!(pwsh.contains("'--' 'alice@gpu.example.edu'"));
        assert!(pwsh.contains("''"));

        assert!(sync
            .interactive_shell_command(Some("bad\ninject"), LocalShell::Posix)
            .is_err());
        // R9W-09: no `"` reaches the Windows shells, so PowerShell 5.1 and
        // `ssh.exe` cannot split the device command.
        assert!(!cmd.contains("\\\""), "{cmd}");
        assert!(!pwsh.contains('"'), "{pwsh}");
    }

    /// R9W-08: a `"` in a device folder would end `cmd.exe`'s quoting and
    /// run the rest locally; both Windows shells refuse it.
    #[test]
    fn windows_shells_refuse_a_quote_in_the_device_path() {
        let conn = SshConnection::new("lab", "gpu.example.edu", None, None, None);
        let mirror = RemoteMirror {
            project: RemoteProject::new(conn, "/srv/team/x\"&calc&\"y"),
            directory: PathBuf::from("/tmp/m"),
        };
        let client = SshClient::new(mirror.project.connection.clone());
        let sync = RemoteSync::new(mirror, client, None);
        assert!(sync.interactive_shell_command(None, LocalShell::Cmd).is_err());
        assert!(sync.interactive_shell_command(None, LocalShell::PowerShell).is_err());
        assert!(sync.interactive_shell_command(None, LocalShell::Posix).is_ok());
    }

    /// R9W-09: the quote-free device command still enters a folder with
    /// spaces and glob characters as one word.
    #[cfg(unix)]
    #[test]
    fn remote_login_command_enters_a_folder_with_spaces() {
        use std::os::unix::fs::PermissionsExt;
        let base = std::env::temp_dir().join(format!("pitex-login-cmd-{}", std::process::id()));
        let target = base.join("my * paper");
        std::fs::create_dir_all(&target).unwrap();
        let shell = base.join("print-dir");
        std::fs::write(&shell, "#!/bin/sh\npwd\n").unwrap();
        std::fs::set_permissions(&shell, std::fs::Permissions::from_mode(0o700)).unwrap();
        let output = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg(remote_login_command(target.to_str().unwrap()))
            .env("SHELL", &shell)
            .output()
            .unwrap();
        let _ = std::fs::remove_dir_all(&base);
        assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), target.to_str().unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn remote_clean_removes_listed_outputs_but_not_links_or_sources() {
        use std::os::unix::fs::PermissionsExt;
        let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let base = std::env::temp_dir().join(format!("pitex-remote-clean-{}-{nonce}", std::process::id()));
        let remote_root = base.join("remote");
        let fake_ssh = base.join("fake-ssh");
        std::fs::create_dir_all(remote_root.join("thesis/_minted-main")).unwrap();
        std::fs::create_dir_all(remote_root.join("thesis/chapters")).unwrap();
        for rel in ["thesis/main.pdf", "thesis/main.gls", "thesis/chapters/ch1.aux", "thesis/_minted-main/a.pygtex",
                    "thesis/main.tex", "thesis/figure.pdf"] {
            std::fs::write(remote_root.join(rel), "x").unwrap();
        }
        std::os::unix::fs::symlink(remote_root.join("thesis/figure.pdf"), remote_root.join("thesis/main.log")).unwrap();
        std::fs::write(&fake_ssh, "#!/bin/sh\nwhile [ $# -gt 1 ]; do shift; done\nexec /bin/sh -c \"$1\"\n").unwrap();
        std::fs::set_permissions(&fake_ssh, std::fs::Permissions::from_mode(0o700)).unwrap();
        let conn = SshConnection::new("lab", "unused.test", None, None, None);
        let mirror =
            RemoteMirror::prepare(RemoteProject::new(conn.clone(), remote_root.to_str().unwrap()), &base.join("store"))
                .unwrap();
        let mut client = SshClient::new(conn);
        client.ssh_executable = fake_ssh;
        client.control_directory = None;
        let sync = RemoteSync::new(mirror, client, None);

        let targets: Vec<String> = ["thesis/main.pdf", "thesis/main.gls", "thesis/main.log", "thesis/chapters/ch1.aux",
                                    "thesis/_minted-main/", "thesis/_minted/", "thesis/main.tex/", "../escape.aux"]
            .iter()
            .map(|p| p.to_string())
            .collect();
        sync.remove_build_outputs(&targets).unwrap();

        for gone in ["thesis/main.pdf", "thesis/main.gls", "thesis/chapters/ch1.aux", "thesis/_minted-main"] {
            assert!(!remote_root.join(gone).exists(), "{gone} is removed");
        }
        assert!(remote_root.join("thesis/main.tex").is_file(), "a folder target never removes a file");
        assert!(remote_root.join("thesis/main.log").is_symlink(), "a link is the user's");
        assert!(remote_root.join("thesis/figure.pdf").is_file());
        let _ = std::fs::remove_dir_all(&base);
    }

    /// An output the device could not remove (a read-only folder) is named
    /// in the error and, still in the mirror, stays in the manifest; the
    /// rest are still removed.
    #[cfg(unix)]
    #[test]
    fn remote_clean_reports_outputs_it_could_not_remove() {
        use std::os::unix::fs::PermissionsExt;
        let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let base = std::env::temp_dir().join(format!("pitex-remote-clean-fail-{}-{nonce}", std::process::id()));
        let remote_root = base.join("remote");
        let fake_ssh = base.join("fake-ssh");
        for rel in ["thesis/main.pdf", "thesis/locked/ch1.aux", "thesis/_minted-main/locked/a.pygtex"] {
            std::fs::create_dir_all(remote_root.join(rel).parent().unwrap()).unwrap();
            std::fs::write(remote_root.join(rel), "x").unwrap();
        }
        let read_only = [remote_root.join("thesis/locked"), remote_root.join("thesis/_minted-main/locked")];
        for dir in &read_only {
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o555)).unwrap();
        }
        if std::fs::write(read_only[0].join(".probe"), "").is_ok() {
            // Root ignores the folders' mode: nothing can fail to be removed.
            for dir in &read_only {
                std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
            let _ = std::fs::remove_dir_all(&base);
            return;
        }
        std::fs::write(&fake_ssh, "#!/bin/sh\nwhile [ $# -gt 1 ]; do shift; done\nexec /bin/sh -c \"$1\"\n").unwrap();
        std::fs::set_permissions(&fake_ssh, std::fs::Permissions::from_mode(0o700)).unwrap();
        let conn = SshConnection::new("lab", "unused.test", None, None, None);
        let mirror =
            RemoteMirror::prepare(RemoteProject::new(conn.clone(), remote_root.to_str().unwrap()), &base.join("store"))
                .unwrap();
        let mut client = SshClient::new(conn);
        client.ssh_executable = fake_ssh;
        client.control_directory = None;
        let sync = RemoteSync::new(mirror, client, None);
        for rel in ["thesis/main.pdf", "thesis/locked/ch1.aux", "thesis/_minted-main/locked/a.pygtex"] {
            lock(&sync.inner).manifest.insert(rel.to_string(), "hash".to_string());
        }
        // The outputs the device keeps are still in the mirror too.
        for rel in ["thesis/locked/ch1.aux", "thesis/_minted-main/locked/a.pygtex"] {
            let local = sync.mirror.root().join(rel);
            std::fs::create_dir_all(local.parent().unwrap()).unwrap();
            std::fs::write(local, "x").unwrap();
        }

        let targets: Vec<String> =
            ["thesis/main.pdf", "thesis/locked/ch1.aux", "thesis/_minted-main/"].iter().map(|p| p.to_string()).collect();
        let error = sync.remove_build_outputs(&targets).unwrap_err().to_string();
        for dir in &read_only {
            let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o755));
        }
        let manifest: Vec<String> = lock(&sync.inner).manifest.keys().cloned().collect();
        let _ = std::fs::remove_dir_all(&base);

        assert!(error.contains("thesis/locked/ch1.aux") && error.contains("thesis/_minted-main/"), "{error}");
        assert!(!error.contains("thesis/main.pdf"), "{error}");
        assert!(!manifest.contains(&"thesis/main.pdf".to_string()));
        assert!(manifest.contains(&"thesis/locked/ch1.aux".to_string()));
        assert!(manifest.contains(&"thesis/_minted-main/locked/a.pygtex".to_string()));
    }

    /// A folder on the way that the device cannot search is reported for
    /// every target under it, as on this machine; a linked folder, even one
    /// leading outside the remote root, is neither followed nor reported.
    #[cfg(unix)]
    #[test]
    fn remote_clean_reports_targets_under_a_folder_it_cannot_search() {
        use std::os::unix::fs::PermissionsExt;
        let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let base = std::env::temp_dir().join(format!("pitex-remote-clean-closed-{}-{nonce}", std::process::id()));
        let remote_root = base.join("remote");
        let outside = base.join("outside");
        let fake_ssh = base.join("fake-ssh");
        for rel in ["closed/main.pdf", "closed/chapters/ch1.aux", "main.aux"] {
            std::fs::create_dir_all(remote_root.join(rel).parent().unwrap()).unwrap();
            std::fs::write(remote_root.join(rel), "x").unwrap();
        }
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("main.pdf"), "theirs").unwrap();
        std::os::unix::fs::symlink(&outside, remote_root.join("linked")).unwrap();
        let closed = remote_root.join("closed");
        std::fs::set_permissions(&closed, std::fs::Permissions::from_mode(0o600)).unwrap();
        if std::fs::metadata(closed.join("main.pdf")).is_ok() {
            // Root searches any folder: nothing can be unreachable.
            std::fs::set_permissions(&closed, std::fs::Permissions::from_mode(0o755)).unwrap();
            let _ = std::fs::remove_dir_all(&base);
            return;
        }
        std::fs::write(&fake_ssh, "#!/bin/sh\nwhile [ $# -gt 1 ]; do shift; done\nexec /bin/sh -c \"$1\"\n").unwrap();
        std::fs::set_permissions(&fake_ssh, std::fs::Permissions::from_mode(0o700)).unwrap();
        let conn = SshConnection::new("lab", "unused.test", None, None, None);
        let mirror =
            RemoteMirror::prepare(RemoteProject::new(conn.clone(), remote_root.to_str().unwrap()), &base.join("store"))
                .unwrap();
        let mut client = SshClient::new(conn);
        client.ssh_executable = fake_ssh;
        client.control_directory = None;
        let sync = RemoteSync::new(mirror, client, None);

        let targets: Vec<String> = ["closed/main.pdf", "closed/chapters/", "main.aux", "linked/main.pdf", "gone/main.pdf"]
            .iter()
            .map(|p| p.to_string())
            .collect();
        let error = sync.remove_build_outputs(&targets).unwrap_err().to_string();
        std::fs::set_permissions(&closed, std::fs::Permissions::from_mode(0o755)).unwrap();
        let kept_outside = std::fs::read_to_string(outside.join("main.pdf")).unwrap();
        let closed_kept = closed.join("main.pdf").exists() && closed.join("chapters/ch1.aux").exists();
        let main_gone = !remote_root.join("main.aux").exists();
        let _ = std::fs::remove_dir_all(&base);

        assert!(error.contains("closed/main.pdf") && error.contains("closed/chapters/"), "{error}");
        assert!(!error.contains("linked/") && !error.contains("gone/") && !error.contains("main.aux"), "{error}");
        assert_eq!(kept_outside, "theirs");
        assert!(closed_kept && main_gone);
    }

    #[cfg(unix)]
    #[test]
    fn remote_workspace_ops_create_move_duplicate_and_trash_without_permanent_delete() {
        use std::os::unix::fs::PermissionsExt;
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let base = std::env::temp_dir().join(format!(
            "pitex-remote-ws-ops-{}-{nonce}",
            std::process::id()
        ));
        let remote_root = base.join("remote");
        let store = base.join("store");
        let trash_dir = base.join("xdg-data");
        std::fs::create_dir_all(&remote_root).unwrap();
        std::fs::create_dir_all(&trash_dir).unwrap();

        let fake_ssh = base.join("fake-ssh");
        std::fs::write(
            &fake_ssh,
            format!(
                "#!/bin/sh\nexport HOME={}\nexport XDG_DATA_HOME={}\nwhile [ $# -gt 1 ]; do shift; done\nexec /bin/sh -c \"$1\"\n",
                SshClient::quote(base.to_str().unwrap()),
                SshClient::quote(trash_dir.to_str().unwrap())
            ),
        )
        .unwrap();
        std::fs::set_permissions(&fake_ssh, std::fs::Permissions::from_mode(0o700)).unwrap();

        let conn = SshConnection::new("lab", "unused.test", None, None, None);
        let mirror = RemoteMirror::prepare(
            RemoteProject::new(conn.clone(), remote_root.to_str().unwrap()),
            &store,
        )
        .unwrap();
        let mut client = SshClient::new(conn);
        client.ssh_executable = fake_ssh.clone();
        client.control_directory = None;
        let sync = RemoteSync::new(mirror.clone(), client, None);

        sync.create_directory("chapters").unwrap();
        assert!(remote_root.join("chapters").is_dir());
        assert!(mirror.root().join("chapters").is_dir());
        assert!(sync.create_directory("chapters").is_err(), "must not overwrite existing dir");

        sync.create_file("chapters/intro.tex").unwrap();
        assert!(remote_root.join("chapters/intro.tex").is_file());
        assert!(mirror.root().join("chapters/intro.tex").is_file());
        assert!(sync.create_file("chapters/intro.tex").is_err(), "must not overwrite existing file");

        std::fs::write(remote_root.join("chapters/intro.tex"), "hello").unwrap();
        std::fs::write(mirror.root().join("chapters/intro.tex"), "hello").unwrap();
        sync.pull().unwrap();

        sync.duplicate_entry("chapters/intro.tex", "chapters/intro copy.tex").unwrap();
        assert_eq!(std::fs::read_to_string(remote_root.join("chapters/intro copy.tex")).unwrap(), "hello");
        assert_eq!(std::fs::read_to_string(mirror.root().join("chapters/intro copy.tex")).unwrap(), "hello");

        sync.move_entry("chapters/intro copy.tex", "chapters/background.tex", None).unwrap();
        assert!(!remote_root.join("chapters/intro copy.tex").exists());
        assert!(remote_root.join("chapters/background.tex").is_file());
        assert!(!mirror.root().join("chapters/intro copy.tex").exists());
        assert!(mirror.root().join("chapters/background.tex").is_file());

        // Refuses moving into an existing file unless replace is explicitly requested.
        assert!(sync.move_entry("chapters/background.tex", "chapters/intro.tex", None).is_err());
        assert!(remote_root.join("chapters/background.tex").is_file());

        // Never replaces a folder that holds the source.
        sync.create_directory("docs/docs").unwrap();
        sync.create_file("docs/docs/draft.tex").unwrap();
        assert!(sync.move_entry("docs/docs", "docs", Some(&no_local_trash)).is_err());
        assert!(remote_root.join("docs/docs/draft.tex").is_file());
        assert!(mirror.root().join("docs/docs/draft.tex").is_file());
        assert!(!trash_dir.join("Trash/files").exists(), "nothing went to the Trash");

        // Trash moves to XDG Trash, never rm.
        sync.trash_entry("chapters/background.tex", &no_local_trash).unwrap();
        assert!(!remote_root.join("chapters/background.tex").exists());
        assert!(!mirror.root().join("chapters/background.tex").exists());
        assert!(trash_dir.join("Trash/files").is_dir());

        // The folders known on the device follow each move and Trash, or their
        // old spelling hides the entry from the next Replace.
        std::fs::create_dir_all(remote_root.join("figs/sub")).unwrap();
        std::fs::create_dir_all(remote_root.join("other/Figs")).unwrap();
        sync.pull().unwrap();
        let known = || lock(&sync.inner).device_dirs.iter().cloned().collect::<Vec<_>>().join(" ");
        assert_eq!(known(), "chapters docs docs/docs figs figs/sub other other/Figs");
        sync.move_entry("figs", "pics", None).unwrap();
        assert_eq!(known(), "chapters docs docs/docs other other/Figs pics pics/sub");
        sync.move_entry("other/Figs", "pics", Some(&no_local_trash)).unwrap();
        assert_eq!(known(), "chapters docs docs/docs other pics");
        sync.trash_entry("docs", &no_local_trash).unwrap();
        assert_eq!(known(), "chapters other pics");

        // Without gio/trash-put on PATH, trash_entry fails clearly and leaves the file intact.
        let fake_ssh_no_trash = base.join("fake-ssh-notrash");
        std::fs::write(
            &fake_ssh_no_trash,
            "#!/bin/sh\nexport PATH=/nonexistent\nwhile [ $# -gt 1 ]; do shift; done\nexec /bin/sh -c \"$1\"\n",
        )
        .unwrap();
        std::fs::set_permissions(&fake_ssh_no_trash, std::fs::Permissions::from_mode(0o700)).unwrap();
        let mut client2 = SshClient::new(SshConnection::new("lab", "unused.test", None, None, None));
        client2.ssh_executable = fake_ssh_no_trash;
        client2.control_directory = None;
        let sync2 = RemoteSync::new(mirror, client2, None);
        let err = sync2.trash_entry("chapters/intro.tex", &no_local_trash).unwrap_err();
        assert!(err.to_string().contains("Move to Trash is unavailable"), "{err}");
        assert!(remote_root.join("chapters/intro.tex").is_file(), "file must never be permanently deleted");

        let _ = std::fs::remove_dir_all(&base);
    }
}

#[cfg(all(test, unix))]
mod regular_file_script_tests {
    use super::*;
    use std::process::{Command, Stdio};
    use std::time::Duration;

    /// Runs `script` with `root` as `$1` and `input` on stdin; `None` if it
    /// is still running after five seconds (then it is killed).
    fn run_bounded(script: &str, root: &Path, input: &[u8]) -> Option<String> {
        let mut child = Command::new("/bin/sh")
            .args(["-c", script, "pitex"])
            .arg(root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        {
            use std::io::Write;
            let mut stdin = child.stdin.take().unwrap();
            stdin.write_all(input).unwrap();
        }
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while child.try_wait().unwrap().is_none() {
            if std::time::Instant::now() > deadline {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        Some(String::from_utf8_lossy(&child.wait_with_output().unwrap().stdout).into_owned())
    }

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("pitex-r7m03-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn mkfifo(path: &Path) {
        assert!(Command::new("mkfifo").arg(path).status().unwrap().success());
    }

    /// A FIFO that replaced a synced file on the device is refused by an
    /// upload at once instead of blocking it on the hash read.
    #[test]
    fn an_upload_over_a_named_pipe_is_refused_without_blocking() {
        let base = scratch("upload");
        let (root, package) = (base.join("project"), base.join("package"));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(package.join("data")).unwrap();
        mkfifo(&root.join("chapter.tex"));
        std::fs::write(root.join("plain.tex"), "old").unwrap();
        std::fs::write(package.join("data/chapter.tex"), "new").unwrap();
        std::fs::write(package.join("data/plain.tex"), "new").unwrap();
        let new = sha256_hex(b"new");
        std::fs::write(
            package.join("expect"),
            format!("{0} {new} chapter.tex\n{0} {new} plain.tex\n", sha256_hex(b"old")),
        )
        .unwrap();
        let archive = base.join("upload.tar");
        assert!(Command::new("tar")
            .arg("-cf")
            .arg(&archive)
            .arg("-C")
            .arg(&package)
            .args(["expect", "data"])
            .status()
            .unwrap()
            .success());
        let output = run_bounded(&remote_scripts::commit_upload_preserving_mode(), &root, &std::fs::read(&archive).unwrap())
            .expect("the upload blocked on a named pipe");
        let mut lines: Vec<&str> = output.lines().collect();
        lines.sort_unstable();
        assert_eq!(lines, ["E/chapter.tex", "U/plain.tex"]);
        use std::os::unix::fs::FileTypeExt;
        assert!(std::fs::symlink_metadata(root.join("chapter.tex")).unwrap().file_type().is_fifo());
        assert_eq!(std::fs::read_to_string(root.join("plain.tex")).unwrap(), "new");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_probe_of_a_named_pipe_reports_it_unavailable_without_blocking() {
        let root = scratch("probe");
        mkfifo(&root.join("chapter.tex"));
        let output = run_bounded(&remote_scripts::probe_regular_files(), &root, b"chapter.tex\n")
            .expect("the probe blocked on a named pipe");
        assert_eq!(output, "E/chapter.tex\n");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Once the Swift side ships its regular-file fixtures, both
    /// platforms must emit them byte for byte.
    #[test]
    fn regular_file_scripts_match_the_swift_fixtures_when_present() {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../Fixtures/expected/remote-scripts");
        for (name, script) in [
            ("probeRegularFiles.sh", remote_scripts::probe_regular_files()),
            ("commitUploadRegularFiles.sh", remote_scripts::commit_upload_preserving_mode()),
        ] {
            if let Ok(expected) = std::fs::read(dir.join(name)) {
                assert_eq!(script.as_bytes(), expected.as_slice(), "{name}");
            }
        }
    }
}

#[cfg(test)]
mod r14_unit_tests {
    use super::*;

    #[test]
    fn case_clashing_groups_uses_bmp_1_to_1_folding_without_unicode_expansion() {
        let paths = vec!["straße.tex".to_string(), "strasse.tex".to_string()];
        assert!(RemoteSyncRules::case_clashing_groups(paths.iter()).is_empty());
        let ligature = vec!["ﬁle.tex".to_string(), "file.tex".to_string()];
        assert!(RemoteSyncRules::case_clashing_groups(ligature.iter()).is_empty());
        let greek = vec!["ΑΣ1.tex".to_string(), "ασ1.tex".to_string()];
        assert_eq!(
            RemoteSyncRules::case_clashing_groups(greek.iter()),
            vec![vec!["ΑΣ1.tex".to_string(), "ασ1.tex".to_string()]]
        );
    }

    /// An engine for a device that is never reached, and its scratch folder.
    fn offline_engine() -> (PathBuf, RemoteSync) {
        let store = std::env::temp_dir().join(format!("pitex-offline-engine-{}", uuid::Uuid::new_v4()));
        let project = RemoteProject::new(SshConnection::new("lab", "host.test", None, None, None), "/srv/project");
        let mirror = RemoteMirror::prepare(project, &store).unwrap();
        let mut client = SshClient::new(mirror.project.connection.clone());
        client.ssh_executable = store.join("never-run");
        (store, RemoteSync::new(mirror, client, None))
    }

    /// A save hashes every file of the mirror: one that is as it was is not
    /// read again, and one written in the last second is not yet trusted.
    #[test]
    fn an_unchanged_file_is_hashed_once_and_a_fresh_one_every_time() {
        let (store, sync) = offline_engine();
        let file = sync.mirror.root().join("main.tex");
        let written = std::time::Instant::now();
        std::fs::write(&file, "text").unwrap();
        // The date alone does not make it old.
        let old = SystemTime::now() - std::time::Duration::from_secs(3600);
        std::fs::File::options().write(true).open(&file).unwrap().set_modified(old).unwrap();
        assert_eq!(sync.local_hashes()["main.tex"], sha256_hex(b"text"));
        let remembered = !lock(&sync.local_cache).is_empty();
        assert!(!remembered || written.elapsed().as_secs() >= 1, "written less than a second ago");
        std::thread::sleep(std::time::Duration::from_millis(1100));
        assert_eq!(sync.local_hashes()["main.tex"], sha256_hex(b"text"));
        lock(&sync.local_cache).get_mut("main.tex").unwrap().hash = "remembered".into();
        assert_eq!(sync.local_hashes()["main.tex"], "remembered", "read again without a change");
        let _ = std::fs::remove_dir_all(&store);
    }

    /// What a download just put in place is known without reading it.
    #[test]
    fn a_placed_file_keeps_the_hash_it_came_with() {
        let (store, sync) = offline_engine();
        let staged = store.join("staged");
        std::fs::write(&staged, "text").unwrap();
        sync.place(&staged, "main.tex").unwrap();
        sync.remember_local_hash("main.tex", "as downloaded");
        assert_eq!(sync.local_hash("main.tex").as_deref(), Some("as downloaded"));
        let _ = std::fs::remove_dir_all(&store);
    }

    /// The window reads the conflicts while a transfer holds the engine.
    #[test]
    fn reported_conflicts_do_not_wait_for_a_transfer() {
        let (store, sync) = offline_engine();
        let mut inner = lock(&sync.inner);
        inner.conflicts.insert("main.tex".into(), RemoteFileState::Absent);
        assert!(sync.reported_conflicts().is_empty(), "not reported yet");
        assert_eq!(sync.report_conflicts(&inner), ["main.tex"]);
        assert_eq!(sync.reported_conflicts(), BTreeMap::from([("main.tex".to_string(), RemoteFileState::Absent)]));
        drop(inner);
        let _ = std::fs::remove_dir_all(&store);
    }

    /// R17W-05: `Main.pdf` came with the last pull; a build's first `main.pdf` is another file.
    #[cfg(windows)]
    #[test]
    fn a_build_output_never_lands_on_a_synced_file_in_another_letter_case() {
        let store = std::env::temp_dir().join(format!("pitex-r17w05-{}", uuid::Uuid::new_v4()));
        let project = RemoteProject::new(SshConnection::new("lab", "host.test", None, None, None), "/srv/project");
        let mirror = RemoteMirror::prepare(project, &store).unwrap();
        let mut client = SshClient::new(mirror.project.connection.clone());
        client.ssh_executable = store.join("never-run.exe");
        let sync = RemoteSync::new(mirror, client, None);
        let figure = sync.mirror.root().join("Main.pdf");
        std::fs::write(&figure, "figure").unwrap();
        lock(&sync.inner).manifest.insert("Main.pdf".into(), sha256_hex(b"figure"));
        let fetched = sync.fetch_checked(&["main.pdf".into()], None, None).map(|(fetched, ..)| fetched);
        let kept = std::fs::read_to_string(&figure).unwrap();
        std::fs::remove_dir_all(&store).unwrap();
        assert_eq!((fetched.ok(), kept.as_str()), (Some(Vec::new()), "figure"));
    }

    /// What another sync would not bring is named; a plain new file is not.
    #[test]
    fn unsynced_children_name_what_windows_cannot_hold() {
        let output = b"F/./ok.tex\0F/./fig:1.pdf\0F/./sub/aux.tex\0F/./Main.tex\0F/./main.tex\0";
        assert_eq!(unsynced_children(output, false), None);
        assert_eq!(
            unsynced_children(output, true).unwrap(),
            "Main.tex (another name differs only in letter case), fig:1.pdf (Windows can't hold its name), \
             main.tex (another name differs only in letter case) and 1 more"
        );
        assert_eq!(unsynced_children(b"F/./ok.tex\0F/./new.tex\0", true), None);
    }

    /// A build's `main.pdf` where `Main.pdf` was synced: a hard link stands
    /// for the one entry a mirror that ignores letter case finds by both names.
    #[cfg(unix)]
    #[test]
    fn a_stale_record_takes_the_only_spelling_the_device_lists() {
        // (device files, local copy, conflict) and what the refusal names.
        let cases: [(&[&str], &str, bool, Option<&str>); 6] = [
            (&["sub/main.pdf"], "old", false, None),
            (&["sub/Main.pdf", "sub/main.pdf"], "old", false, Some("also has sub/Main.pdf")),
            (&["sub/main.pdf", "Sub/other.tex"], "old", false, Some("Sync the project")),
            (&["sub/main.pdf"], "my edit", false, Some("Sync the project")),
            (&["sub/main.pdf"], "old", true, Some("Sync the project")),
            // The build made none.
            (&["sub/other.tex"], "old", false, None),
        ];
        for (index, (device, local, conflict, refusal)) in cases.into_iter().enumerate() {
            let base = std::env::temp_dir().join(format!("pitex-output-case-{}", uuid::Uuid::new_v4()));
            let remote = base.join("remote");
            for path in device {
                std::fs::create_dir_all(remote.join(path).parent().unwrap()).unwrap();
                std::fs::write(remote.join(path), "new").unwrap();
            }
            if remote.join("SUB").exists() {
                let _ = std::fs::remove_dir_all(&base);
                return;
            }
            // `ssh` is the shell itself: its last argument is the command.
            let project = RemoteProject::new(SshConnection::new("lab", "host.test", None, None, None), remote.to_str().unwrap());
            let mirror = RemoteMirror::prepare(project, &base.join("store")).unwrap();
            let mut client = SshClient::new(mirror.project.connection.clone());
            client.ssh_executable = base.join("ssh");
            client.control_directory = None;
            let script = "#!/bin/sh\nfor argument do command=$argument; done\nexec /bin/sh -c \"$command\"\n";
            let written = std::process::Command::new("/bin/sh")
                .args(["-c", "printf %s \"$2\" > \"$1\" && chmod 700 \"$1\"", "sh"])
                .arg(&client.ssh_executable)
                .arg(script)
                .status()
                .unwrap();
            assert!(written.success());
            let sync = RemoteSync::new(mirror, client, None);
            let folder = sync.mirror.root().join("sub");
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(folder.join("Main.pdf"), local).unwrap();
            std::fs::hard_link(folder.join("Main.pdf"), folder.join("main.pdf")).unwrap();
            let base_hash = sha256_hex(b"old");
            {
                let mut inner = lock(&sync.inner);
                inner.manifest.insert("sub/Main.pdf".into(), base_hash.clone());
                if conflict {
                    inner.conflicts.insert("sub/Main.pdf".into(), RemoteFileState::Unavailable);
                }
            }
            let outputs = ["sub/main.pdf".to_string(), "sub/main.log".to_string()];
            let answer = sync.adopt_output_case(&outputs, "sub/main.pdf").unwrap();
            assert_eq!(answer.is_some(), refusal.is_some(), "case {index}: {answer:?}");
            if let (Some(answer), Some(refusal)) = (&answer, refusal) {
                assert!(answer.contains("letter case") && answer.contains(refusal), "case {index}: {answer}");
            }
            let key = if index == 0 { "sub/main.pdf" } else { "sub/Main.pdf" };
            assert_eq!(lock(&sync.inner).manifest, HashMap::from([(key.to_string(), base_hash)]), "case {index}");
            assert_eq!(std::fs::read_to_string(folder.join("Main.pdf")).unwrap(), local, "case {index}");
            let _ = std::fs::remove_dir_all(&base);
        }
    }

    #[test]
    fn names_fold_together_matches_greek_case_variants_without_ntfs_exceptions_or_expansion() {
        for (a, b) in [("ΑΣ1.tex", "ασ1.tex"), ("ς.tex", "σ.tex")] {
            assert!(names_fold_together(a, b), "({a:?}, {b:?})");
        }
        // WS-04: NTFS $UpCase / CompareStringOrdinal keeps these distinct.
        for (a, b) in [
            ("µ.tex", "Μ.tex"),
            ("ı.tex", "I.tex"),
            ("ſ.tex", "S.tex"),
            ("straße.tex", "strasse.tex"),
            ("ﬁle.tex", "file.tex"),
        ] {
            assert!(!names_fold_together(a, b), "({a:?}, {b:?})");
        }
    }

    #[test]
    fn respelled_never_matches_two_absent_paths_and_clashing_groups_respect_case_sensitive_dirs() {
        let dir = std::env::temp_dir().join(format!("pitex-r14-respelled-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let absent = dir.join("absent");
        let known_paths = ["STRASSE.tex".to_string()];
        let known = spellings(known_paths.iter());
        assert_eq!(respelled(&absent, "straße.tex", &known), "straße.tex");
        let main_paths = ["main.tex".to_string()];
        let main_known = spellings(main_paths.iter());
        assert_eq!(respelled(&absent, "Main.tex", &main_known), "Main.tex");

        // On a case-sensitive directory where `Main.tex` exists and `main.tex`
        // does not, `manifest_key`/`manifest_spelling` keep distinct spellings
        // and a manifest-only `Main.tex` does NOT clash with device `main.tex`.
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("Main.tex"), "v1").unwrap();
        let manifest = HashMap::from([("Main.tex".to_string(), "h1".to_string())]);
        assert_eq!(manifest_key(&absent, "main.tex", &manifest), "main.tex");
        assert_eq!(
            manifest_spelling(&absent, HashMap::from([("main.tex".to_string(), "h2".to_string())]), &manifest),
            HashMap::from([("main.tex".to_string(), "h2".to_string())])
        );
        #[cfg(unix)]
        {
            // When two names actually share file identity on disk, manifest_key adopts it.
            let linked = dir.join("linked");
            std::fs::create_dir_all(&linked).unwrap();
            std::fs::write(linked.join("Main.tex"), "v1").unwrap();
            if !is_same_file(&linked.join("Main.tex"), &linked.join("main.tex")) {
                std::fs::hard_link(linked.join("Main.tex"), linked.join("main.tex")).unwrap();
            }
            assert_eq!(manifest_key(&linked, "main.tex", &manifest), "Main.tex");
        }
        let groups = clashing_groups_for_pull(&dir, &["main.tex".to_string()], manifest.keys(), std::iter::empty());
        if !is_same_file(&dir.join("Main.tex"), &dir.join("main.tex")) {
            assert!(groups.is_empty(), "case-sensitive dir must not deadlock: {groups:?}");
        }
        // Two distinct device paths still clash unconditionally.
        let device_clash = clashing_groups_for_pull(
            &dir,
            &["Main.tex".to_string(), "main.tex".to_string()],
            std::iter::empty(),
            std::iter::empty(),
        );
        assert_eq!(device_clash, vec![vec!["Main.tex".to_string(), "main.tex".to_string()]]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn mirror_prepare_avoids_reserved_dos_slug() {
        let base = std::env::temp_dir().join(format!("pitex-r14-dos-slug-{}", std::process::id()));
        for alias in ["aux.lab.edu", "con.dev", "com1.cluster", "com\u{00b9}.srv", "nul.host", "prn.box"] {
            let conn = SshConnection::new(alias, "host.test", None, None, None);
            let mirror = RemoteMirror::prepare(
                RemoteProject::new(conn, "/remote/paper"),
                &base,
            )
            .unwrap();
            let slug = mirror
                .directory
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned();
            let _ = std::fs::remove_dir_all(&base);
            assert!(
                !RemoteSyncRules::is_reserved_windows_name(&slug),
                "reserved DOS slug {slug:?} for alias {alias:?}"
            );
            assert!(slug.starts_with('_'), "{slug:?}");
        }
    }

    #[test]
    fn powershell_quoting_doubles_all_five_single_quote_delimiters_and_wsl_uses_ssh_exe() {
        let conn = SshConnection::new(
            "lab",
            "gpu.example.edu",
            Some("alice".into()),
            None,
            Some(r"C:\Users\O'Brien\id_ed25519".into()),
        );
        let mirror = RemoteMirror {
            project: RemoteProject::new(conn, "/srv/paper\u{2019} ; whoami ; \u{2018}\u{201A}\u{201B}"),
            directory: PathBuf::from("/tmp/m"),
        };
        let sync = RemoteSync::new(mirror, SshClient::new(SshConnection::new("lab", "gpu.example.edu", None, None, None)), None);

        let pwsh = sync.interactive_shell_command(None, LocalShell::PowerShell).unwrap();
        for q in ['\u{2018}', '\u{2019}', '\u{201A}', '\u{201B}'] {
            let doubled = format!("{q}{q}");
            assert!(pwsh.contains(&doubled), "missing doubled U+{:04X} in {pwsh}", q as u32);
        }
        assert_eq!(
            quote_powershell("a'b\u{2018}c\u{2019}d\u{201A}e\u{201B}f"),
            "'a''b\u{2018}\u{2018}c\u{2019}\u{2019}d\u{201A}\u{201A}e\u{201B}\u{201B}f'"
        );

        let wsl = sync.interactive_shell_command(Some("chapters/sec 1"), LocalShell::Wsl).unwrap();
        assert!(wsl.starts_with("ssh.exe "), "WSL must invoke ssh.exe: {wsl}");
        assert!(wsl.contains(r"'-i' 'C:\Users\O'\''Brien\id_ed25519'"), "WSL must POSIX-quote Windows -i path: {wsl}");
    }

    #[test]
    fn restorable_output_is_case_insensitive_and_save_manifest_orders_empty_replaced_outputs() {
        for path in ["main.pdf", "MAIN.PDF", "paper.SyncTeX", "paper.SYNCTEX.GZ", "sub/Fig.Pdf"] {
            assert!(restorable_output(path), "{path}");
        }
        assert!(!restorable_output("main.tex"));

        // Corrupt replaced-outputs.json must strip uppercase MAIN.PDF on load.
        let dir = std::env::temp_dir().join(format!("pitex-r14-case-pdf-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let conn = SshConnection::new("lab", "host.test", None, None, None);
        let mirror = RemoteMirror::prepare(RemoteProject::new(conn.clone(), "/remote/paper"), &dir).unwrap();
        let manifest = HashMap::from([
            ("MAIN.PDF".to_string(), "h_pdf".to_string()),
            ("main.tex".to_string(), "h_tex".to_string()),
        ]);
        std::fs::write(mirror.manifest_path(), serde_json::to_vec(&manifest).unwrap()).unwrap();
        std::fs::write(mirror.replaced_outputs_path(), b"{corrupt").unwrap();
        let sync = RemoteSync::new(mirror.clone(), SshClient::new(conn), None);
        {
            let mut inner = lock(&sync.inner);
            assert!(!inner.manifest.contains_key("MAIN.PDF"));
            assert_eq!(inner.manifest.get("main.tex").map(String::as_str), Some("h_tex"));
            // If writing manifest.json fails during empty-outputs recovery,
            // replaced-outputs.json must remain corrupt rather than being emptied first.
            std::fs::remove_file(mirror.manifest_path()).unwrap();
            std::fs::create_dir(mirror.manifest_path()).unwrap();
            assert!(sync.save_manifest(&mut inner).is_err());
            assert_eq!(std::fs::read(mirror.replaced_outputs_path()).unwrap(), b"{corrupt");
            // Once manifest.json is writable again, both files update cleanly.
            std::fs::remove_dir(mirror.manifest_path()).unwrap();
            sync.save_manifest(&mut inner).unwrap();
            assert_eq!(std::fs::read(mirror.replaced_outputs_path()).unwrap(), b"{}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn internal_remote_scripts_are_valid_single_line_sh() {
        for script in [
            remote_scripts::stat_tree_with_dirs(),
            RemoteSync::verified_move_replace_script(),
            RemoteSync::verified_trash_script(),
        ] {
            assert!(!script.contains('\n'), "csh login shells need single-line scripts");
            let status = Command::new("/bin/sh")
                .args(["-n", "-c", &script])
                .status()
                .unwrap();
            assert_eq!(status.code(), Some(0), "{script}");
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn rename_noreplace_fallback_preserves_atomic_no_clobber_for_files_symlinks_and_dirs() {
        use std::os::unix::ffi::OsStrExt;
        let dir = std::env::temp_dir().join(format!("pitex-r14-rename-fb-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let c = |p: &Path| std::ffi::CString::new(p.as_os_str().as_bytes()).unwrap();

        // Regular file move succeeds and refuses to overwrite existing file.
        let src = dir.join("src.tex");
        let dst = dir.join("dst.tex");
        let existing = dir.join("existing.tex");
        std::fs::write(&src, "from").unwrap();
        std::fs::write(&existing, "keep").unwrap();
        let err = rename_noreplace_fallback(&c(&src), &c(&existing)).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read_to_string(&existing).unwrap(), "keep");
        assert_eq!(std::fs::read_to_string(&src).unwrap(), "from");
        rename_noreplace_fallback(&c(&src), &c(&dst)).unwrap();
        assert!(!src.exists());
        assert_eq!(std::fs::read_to_string(&dst).unwrap(), "from");

        // Dangling symlink moves without following and refuses to clobber existing dangling symlink.
        let lsrc = dir.join("lsrc");
        let ldst = dir.join("ldst");
        let lexist = dir.join("lexist");
        std::os::unix::fs::symlink("/nonexistent/a", &lsrc).unwrap();
        std::os::unix::fs::symlink("/nonexistent/b", &lexist).unwrap();
        let err = rename_noreplace_fallback(&c(&lsrc), &c(&lexist)).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
        rename_noreplace_fallback(&c(&lsrc), &c(&ldst)).unwrap();
        assert!(std::fs::symlink_metadata(&lsrc).is_err());
        assert_eq!(std::fs::read_link(&ldst).unwrap(), PathBuf::from("/nonexistent/a"));

        // Directory moves cleanly and refuses to overwrite existing dir or file.
        let dsrc = dir.join("dsrc");
        let ddst = dir.join("ddst");
        let dexist = dir.join("dexist");
        std::fs::create_dir_all(&dsrc).unwrap();
        std::fs::create_dir_all(&dexist).unwrap();
        std::fs::write(dsrc.join("in.tex"), "inside").unwrap();
        assert_eq!(
            rename_noreplace_fallback(&c(&dsrc), &c(&dexist)).unwrap_err().kind(),
            std::io::ErrorKind::AlreadyExists
        );
        assert_eq!(
            rename_noreplace_fallback(&c(&dsrc), &c(&existing)).unwrap_err().kind(),
            std::io::ErrorKind::AlreadyExists
        );
        rename_noreplace_fallback(&c(&dsrc), &c(&ddst)).unwrap();
        assert!(!dsrc.exists());
        assert_eq!(std::fs::read_to_string(ddst.join("in.tex")).unwrap(), "inside");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn join_relative_splits_components_cleanly() {
        let joined = join_relative(Path::new("/root"), "a/b/c.tex");
        assert_eq!(joined, Path::new("/root").join("a").join("b").join("c.tex"));
    }

    #[test]
    fn r15w_05_clashing_groups_for_pull_does_not_deadlock_folder_case_rename() {
        let dir = std::env::temp_dir().join(format!("pitex-r15w05-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let _cleanup = RemoveOnDrop(dir.clone());

        // Remote has `sub/`, `sub/a.tex`, `sub/b.tex`; manifest retains stale `Sub/a.tex`,
        // and `Sub/` is absent locally: must NOT count `sub/` + children as a device clash.
        let device = vec![
            "sub/".to_string(),
            "sub/a.tex".to_string(),
            "sub/b.tex".to_string(),
        ];
        let manifest = ["Sub/a.tex".to_string()];
        let groups = clashing_groups_for_pull(&dir, &device, manifest.iter(), std::iter::empty());
        assert!(groups.is_empty(), "folder + children must not deadlock pull: {groups:?}");

        // Genuine device-side folder clash still clashes unconditionally.
        let device_clash = vec!["Sub/a.tex".to_string(), "sub/b.tex".to_string()];
        let groups = clashing_groups_for_pull(&dir, &device_clash, std::iter::empty(), std::iter::empty());
        assert_eq!(groups, vec![vec!["Sub/a.tex".to_string(), "sub/b.tex".to_string()]]);
    }

    #[test]
    fn r15w_06_sync_report_distinguishes_rollback_recovery_from_retryable_held() {
        let mut ordinary = SyncReport::default();
        ordinary.held.push("parts".into());
        ordinary.failed.push("parts".into());
        assert!(!ordinary.has_rollback_recovery());
        assert!(ordinary.has_retryable_held());

        let mut structured = SyncReport::default();
        structured
            .rollback_recovery
            .push("main.tex: rename failed. Recover the original at C:\\m\\.pitex-case-1.tmp.".into());
        structured
            .failed
            .push("main.tex: rename failed. Recover the original at C:\\m\\.pitex-case-1.tmp.".into());
        assert!(structured.has_rollback_recovery());
        assert!(!structured.has_retryable_held());

        // Even if a caller populates only `held` with the recovery marker, it is never auto-retried.
        let mut legacy_held = SyncReport::default();
        legacy_held
            .held
            .push("main.tex: Recover the original at /tmp/.pitex-case-2.tmp.".into());
        assert!(legacy_held.has_rollback_recovery());
        assert!(!legacy_held.has_retryable_held());
    }

    #[test]
    fn r15w_08_interactive_ssh_uses_trusted_absolute_windows_executable() {
        let dir = std::env::temp_dir().join(format!("pitex-r15w08-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let sys = dir.join("Windows").join("System32").join("OpenSSH");
        std::fs::create_dir_all(&sys).unwrap();
        let bundled = sys.join("ssh.exe");
        std::fs::write(&bundled, "stub").unwrap();
        let _cleanup = RemoveOnDrop(dir.clone());

        let resolved = resolve_trusted_windows_ssh_in(
            Some(dir.join("Windows").to_str().unwrap()),
            None,
            Some("."),
        );
        assert_eq!(resolved, bundled);

        let conn = SshConnection::new("lab", "gpu.example.edu", Some("alice".into()), None, None);
        let mirror = RemoteMirror {
            project: RemoteProject::new(conn, "/srv/paper"),
            directory: PathBuf::from("/tmp/m"),
        };
        let sync = RemoteSync::new(mirror, SshClient::new(SshConnection::new("lab", "gpu.example.edu", None, None, None)), None);

        let cmd = sync.interactive_shell_command(None, LocalShell::Cmd).unwrap();
        assert!(
            cmd.starts_with('"') && cmd.contains(r"\System32\OpenSSH\ssh.exe") && !cmd.starts_with("ssh "),
            "Cmd SSH must quote trusted absolute ssh.exe: {cmd}"
        );
        let pwsh = sync.interactive_shell_command(None, LocalShell::PowerShell).unwrap();
        assert!(
            pwsh.starts_with("& '") && pwsh.contains(r"\System32\OpenSSH\ssh.exe") && !pwsh.starts_with("ssh "),
            "PowerShell SSH must invoke quoted trusted absolute ssh.exe via &: {pwsh}"
        );
        let wsl = sync.interactive_shell_command(None, LocalShell::Wsl).unwrap();
        assert!(wsl.starts_with("ssh.exe "), "WSL must keep ssh.exe: {wsl}");
    }

    #[test]
    fn r15w_18_is_clashing_path_folds_blocked_files_and_ancestors() {
        let clashing: HashSet<String> = ["Main.tex", "main.tex", "Sub", "sub", "Sub/a.tex", "sub/b.tex"]
            .into_iter()
            .map(String::from)
            .collect();
        assert!(is_clashing_path(&clashing, "MAIN.TEX"));
        assert!(is_clashing_path(&clashing, "SUB/c.tex"));
        assert!(is_clashing_path(&clashing, "sub/"));
        assert!(!is_clashing_path(&clashing, "other.tex"));
        assert!(!is_clashing_path(&clashing, "other/Main.tex"));

        // A file-level clash inside a non-clashing directory must not block unrelated siblings.
        let file_only: HashSet<String> = ["dir/Main.tex", "dir/main.tex"]
            .into_iter()
            .map(String::from)
            .collect();
        assert!(is_clashing_path(&file_only, "DIR/MAIN.TEX"));
        assert!(!is_clashing_path(&file_only, "dir/other.tex"));
    }

    #[test]
    fn r19l43_expand_include_handles_nested_globs_classes_and_dotfiles() {
        let root = std::env::temp_dir().join(format!("pitex-r19l43-include-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for dir in ["alpha", "beta", ".hidden"] {
            std::fs::create_dir_all(root.join("conf.d").join(dir)).unwrap();
            std::fs::write(root.join("conf.d").join(dir).join("config"), format!("Host {dir}\n")).unwrap();
        }
        std::fs::write(root.join("conf.d").join("alpha").join(".secret"), "Host s\n").unwrap();

        let nested = SshConfigParser::expand_include(&root.join("conf.d/*/config").to_string_lossy());
        assert_eq!(
            nested,
            vec![
                root.join("conf.d/alpha/config"),
                root.join("conf.d/beta/config"),
            ]
        );

        let bracket = SshConfigParser::expand_include(&root.join("conf.d/[a-b]*/config").to_string_lossy());
        assert_eq!(bracket, nested);

        let neg = SshConfigParser::expand_include(&root.join("conf.d/[!a]*/config").to_string_lossy());
        assert_eq!(neg, vec![root.join("conf.d/beta/config")]);

        let hidden = SshConfigParser::expand_include(&root.join("conf.d/.*/config").to_string_lossy());
        assert_eq!(hidden, vec![root.join("conf.d/.hidden/config")]);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn ws06_expand_tilde_handles_forward_and_platform_backslash() {
        let home = home_dir();
        assert_eq!(expand_tilde("~"), home.to_string_lossy());
        assert_eq!(expand_tilde("~/.ssh/config"), home.join(".ssh/config").to_string_lossy());
        #[cfg(windows)]
        assert_eq!(expand_tilde(r"~\.ssh\key"), home.join(r".ssh\key").to_string_lossy());
        #[cfg(unix)]
        assert_eq!(expand_tilde(r"~\.ssh\key"), r"~\.ssh\key");
    }
}
