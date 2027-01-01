//! Port of `Packages/TexCore/Sources/BuildCore` — command plans, POSIX process
//! runner with process-group cancellation, the LaTeX log parser, and the
//! build orchestrator.
//!
//! The Swift implementation is async/actor based; this port preserves the
//! same semantics with synchronous calls, scoped reader threads, a
//! `CancellationToken` standing in for task cancellation, and mutex-guarded
//! orchestrator state standing in for the actor.

pub mod language_tool;

use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// `pitex` is a GUI-subsystem app on Windows — a console child spawned
/// without `CREATE_NO_WINDOW` pops a console window per call (a 4 s git
/// poll, every engine launch…). The child still gets a hidden console.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub mod equation_exact;
pub mod writing_tools;
#[cfg(windows)]
mod windows_job;
mod file_identity;
pub use file_identity::{file_identity, file_stamp, FileIdentity, FileStamp};
/// A child owned by a kill-on-close job: it dies with the app.
#[cfg(windows)]
pub use windows_job::WindowsJob;

// ===========================================================================
// BuildCore.swift
// ===========================================================================

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BuildCoreError {
    EmptyExecutable,
    InvalidExecutable,
    InvalidArgument { index: usize },
    InvalidEnvironmentKey(String),
    InvalidEnvironmentValue { key: String },
    InvalidWorkingDirectory,
    InvalidTransition,
    CustomShellRequiresAuthority,
}

impl fmt::Display for BuildCoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for BuildCoreError {}

fn validate_command_field(value: &str, empty_allowed: bool) -> bool {
    (empty_allowed || !value.is_empty()) && !value.chars().any(|c| c == '\0')
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum WorkingDirectoryPolicy {
    ProjectRoot,
    SourceDirectory,
    Explicit(String),
}

impl WorkingDirectoryPolicy {
    pub fn validated(self) -> Result<Self, BuildCoreError> {
        if let Self::Explicit(path) = &self {
            if path.is_empty() || path.chars().any(|c| c == '\0') {
                return Err(BuildCoreError::InvalidWorkingDirectory);
            }
        }
        Ok(self)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum EnvironmentPolicy {
    Inherit { overrides: HashMap<String, String> },
    Replace(HashMap<String, String>),
}

impl EnvironmentPolicy {
    pub fn validated(self) -> Result<Self, BuildCoreError> {
        let values: &HashMap<String, String> = match &self {
            Self::Inherit { overrides } => overrides,
            Self::Replace(v) => v,
        };
        for (key, value) in values {
            // Windows exports drive working directories as keys such as =C:.
            // Match std::process::Command: only a leading '=' is permitted.
            let name = if cfg!(windows) { key.strip_prefix('=').unwrap_or(key) } else { key };
            if key.is_empty() || name.contains('=') || key.chars().any(|c| c == '\0') {
                return Err(BuildCoreError::InvalidEnvironmentKey(key.clone()));
            }
            if value.chars().any(|c| c == '\0') {
                return Err(BuildCoreError::InvalidEnvironmentValue { key: key.clone() });
            }
        }
        Ok(self)
    }
}

// `Hashable` parity with Swift — std HashMap is not Hash, so hash sorted pairs.
impl std::hash::Hash for EnvironmentPolicy {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        match self {
            Self::Inherit { overrides } => {
                state.write_u8(0);
                let mut pairs: Vec<_> = overrides.iter().collect();
                pairs.sort();
                for (k, v) in pairs {
                    k.hash(state);
                    v.hash(state);
                }
            }
            Self::Replace(values) => {
                state.write_u8(1);
                let mut pairs: Vec<_> = values.iter().collect();
                pairs.sort();
                for (k, v) in pairs {
                    k.hash(state);
                    v.hash(state);
                }
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DirectCommandPlan {
    pub executable: String,
    pub arguments: Vec<String>,
    #[serde(rename = "workingDirectory")]
    pub working_directory: WorkingDirectoryPolicy,
    pub environment: EnvironmentPolicy,
}

impl DirectCommandPlan {
    pub fn new(
        executable: impl Into<String>,
        arguments: Vec<String>,
        working_directory: WorkingDirectoryPolicy,
        environment: EnvironmentPolicy,
    ) -> Result<Self, BuildCoreError> {
        let executable = executable.into();
        if executable.is_empty() {
            return Err(BuildCoreError::EmptyExecutable);
        }
        if !validate_command_field(&executable, false) {
            return Err(BuildCoreError::InvalidExecutable);
        }
        for (index, argument) in arguments.iter().enumerate() {
            if !validate_command_field(argument, true) {
                return Err(BuildCoreError::InvalidArgument { index });
            }
        }
        Ok(Self {
            executable,
            arguments,
            working_directory: working_directory.validated()?,
            environment: environment.validated()?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ShellAuthority {
    pub source: ShellAuthoritySource,
    #[serde(rename = "approvedByUser")]
    pub approved_by_user: bool,
    pub disclosure: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ShellAuthoritySource {
    BuiltIn,
    ProjectManifest,
    UserConfiguration,
}

impl ShellAuthority {
    pub fn new(
        source: ShellAuthoritySource,
        approved_by_user: bool,
        disclosure: impl Into<String>,
    ) -> Result<Self, BuildCoreError> {
        let disclosure = disclosure.into();
        if !(source == ShellAuthoritySource::BuiltIn || approved_by_user) || disclosure.is_empty() {
            return Err(BuildCoreError::CustomShellRequiresAuthority);
        }
        Ok(Self {
            source,
            approved_by_user,
            disclosure,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct LoginShellCommandPlan {
    #[serde(rename = "shellExecutable")]
    pub shell_executable: String,
    pub command: String,
    #[serde(rename = "workingDirectory")]
    pub working_directory: WorkingDirectoryPolicy,
    pub environment: EnvironmentPolicy,
    pub authority: ShellAuthority,
}

impl LoginShellCommandPlan {
    pub fn new(
        shell_executable: impl Into<String>,
        command: impl Into<String>,
        working_directory: WorkingDirectoryPolicy,
        environment: EnvironmentPolicy,
        authority: ShellAuthority,
    ) -> Result<Self, BuildCoreError> {
        let shell_executable = shell_executable.into();
        let command = command.into();
        if !validate_command_field(&shell_executable, false) {
            return Err(BuildCoreError::InvalidExecutable);
        }
        #[cfg(windows)]
        if parse_windows_shell(&shell_executable).is_none() {
            return Err(BuildCoreError::InvalidExecutable);
        }
        if !validate_command_field(&command, false) {
            return Err(BuildCoreError::InvalidArgument { index: 0 });
        }
        Ok(Self {
            shell_executable,
            command,
            working_directory: working_directory.validated()?,
            environment: environment.validated()?,
            authority,
        })
    }

    /// `-l -c` for POSIX shells. On Windows the flag depends on the
    /// configured shell: `cmd /c` for cmd.exe, `-Command` for PowerShell —
    /// resolved from the shell executable's file name.
    #[cfg(unix)]
    pub fn invocation_arguments(&self) -> Vec<String> {
        vec!["-l".into(), "-c".into(), self.command.clone()]
    }
    #[cfg(windows)]
    pub fn invocation_arguments(&self) -> Vec<String> {
        windows_invocation_arguments(&self.shell_executable, &self.command)
    }
}

/// Splits a Windows custom-shell setting into its executable path (with
/// surrounding quotes removed) and any extra shell flags (R14W-05).
/// Supports quoted paths with flags (`"C:\Program Files\...\pwsh.exe" -NoLogo`),
/// unquoted paths with spaces and flags after `.exe`/`.cmd`/`.bat`/`.com`/`.ps1`
/// (`C:\msys64\msys2_shell.cmd -ucrt64`), bare shell names with flags
/// (`pwsh -NoLogo`), and unquoted paths with spaces and no flags.
fn parse_windows_shell(shell_executable: &str) -> Option<(String, Vec<String>)> {
    let setting = shell_executable.trim();
    if setting.is_empty() {
        return None;
    }
    let (program, rest) = if let Some(after_quote) = setting.strip_prefix('"') {
        let (path, tail) = after_quote.split_once('"')?;
        if !tail.is_empty() && !tail.starts_with([' ', '\t']) {
            return None;
        }
        (path, tail)
    } else if let Some((path, tail)) = split_unquoted_windows_shell(setting) {
        (path, tail)
    } else {
        (setting, "")
    };
    if program.trim().is_empty() {
        return None;
    }
    let extra = split_windows_shell_args(rest)?;
    Some((program.to_string(), extra))
}

fn split_unquoted_windows_shell(setting: &str) -> Option<(&str, &str)> {
    // Prefer an executable extension immediately followed by whitespace, so
    // unquoted paths under `C:\Program Files\...` keep their directory spaces
    // while still splitting trailing flags like `pwsh.exe -NoLogo` or
    // `msys2_shell.cmd -ucrt64`.
    let lower = setting.to_ascii_lowercase();
    let mut best: Option<usize> = None;
    for ext in [".exe", ".cmd", ".bat", ".com", ".ps1"] {
        let mut offset = 0;
        while let Some(pos) = lower[offset..].find(ext) {
            let end = offset + pos + ext.len();
            if setting[end..].starts_with([' ', '\t']) {
                best = Some(best.map_or(end, |prev| prev.min(end)));
                break;
            }
            offset = end;
        }
    }
    if let Some(split) = best {
        return Some(setting.split_at(split));
    }
    if let Some(space) = setting.find([' ', '\t']) {
        let (word, rest) = setting.split_at(space);
        if !word.contains(['\\', '/', ':']) && rest.trim_start().starts_with(['-', '/']) {
            return Some((word, rest));
        }
    }
    None
}

fn split_windows_shell_args(rest: &str) -> Option<Vec<String>> {
    let mut args = Vec::new();
    let mut chars = rest.chars().peekable();
    while let Some(&c) = chars.peek() {
        if c == ' ' || c == '\t' {
            chars.next();
            continue;
        }
        let mut arg = String::new();
        let mut in_quotes = false;
        while let Some(ch) = chars.next() {
            match ch {
                '"' => {
                    if in_quotes && chars.peek() == Some(&'"') {
                        chars.next();
                        arg.push('"');
                    } else {
                        in_quotes = !in_quotes;
                    }
                }
                ' ' | '\t' if !in_quotes => break,
                _ => arg.push(ch),
            }
        }
        if in_quotes {
            return None;
        }
        args.push(arg);
    }
    Some(args)
}

#[cfg(any(windows, test))]
fn windows_invocation_arguments(shell_executable: &str, command: &str) -> Vec<String> {
    let (program, mut args) = parse_windows_shell(shell_executable)
        .unwrap_or_else(|| (shell_executable.trim().to_string(), Vec::new()));
    let name = program
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let stem = name
        .strip_suffix(".exe")
        .or_else(|| name.strip_suffix(".cmd"))
        .or_else(|| name.strip_suffix(".bat"))
        .or_else(|| name.strip_suffix(".com"))
        .unwrap_or(&name);
    if stem == "powershell" || stem == "pwsh" || name.starts_with("powershell") || name.starts_with("pwsh") {
        if !args
            .iter()
            .any(|a| a.eq_ignore_ascii_case("-NoProfile") || a.eq_ignore_ascii_case("-NoP"))
        {
            args.push("-NoProfile".into());
        }
        args.push("-Command".into());
        args.push(command.into());
    } else if stem == "msys2_shell" {
        for flag in ["-defterm", "-no-start", "-here"] {
            if !args.iter().any(|a| a.eq_ignore_ascii_case(flag)) {
                args.push(flag.into());
            }
        }
        args.push("-c".into());
        args.push(command.into());
    } else if stem == "wsl" {
        if !args
            .iter()
            .any(|a| a == "--" || a == "-e" || a.eq_ignore_ascii_case("--exec"))
        {
            args.push("--".into());
        }
        args.push("sh".into());
        args.push("-lc".into());
        args.push(command.into());
    } else if matches!(stem, "bash" | "sh" | "zsh" | "dash" | "ksh" | "mksh" | "fish" | "nu") {
        // R10W-06: a POSIX shell (Git Bash) reads `/c` as a script name.
        args.push("-c".into());
        args.push(command.into());
    } else {
        args.push("/c".into());
        args.push(command.into());
    }
    args
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BuildToolTemplate {
    Latexmk,
    PdfLaTeX,
    XeLaTeX,
    LuaLaTeX,
    BibTeX,
    Biber,
}

impl BuildToolTemplate {
    pub fn plan(&self, input: &str) -> Result<DirectCommandPlan, BuildCoreError> {
        if input.is_empty() || input.starts_with('-') || !validate_command_field(input, false) {
            return Err(BuildCoreError::InvalidArgument { index: 0 });
        }
        let input = input.to_string();
        match self {
            Self::Latexmk => DirectCommandPlan::new(
                "latexmk",
                vec![
                    "-pdf".into(),
                    "-synctex=1".into(),
                    "-interaction=nonstopmode".into(),
                    "-file-line-error".into(),
                    input,
                ],
                WorkingDirectoryPolicy::ProjectRoot,
                EnvironmentPolicy::Inherit {
                    overrides: HashMap::new(),
                },
            ),
            Self::PdfLaTeX => DirectCommandPlan::new(
                "pdflatex",
                vec![
                    "-synctex=1".into(),
                    "-interaction=nonstopmode".into(),
                    "-file-line-error".into(),
                    input,
                ],
                WorkingDirectoryPolicy::ProjectRoot,
                EnvironmentPolicy::Inherit {
                    overrides: HashMap::new(),
                },
            ),
            Self::XeLaTeX => DirectCommandPlan::new(
                "xelatex",
                vec![
                    "-synctex=1".into(),
                    "-interaction=nonstopmode".into(),
                    "-file-line-error".into(),
                    input,
                ],
                WorkingDirectoryPolicy::ProjectRoot,
                EnvironmentPolicy::Inherit {
                    overrides: HashMap::new(),
                },
            ),
            Self::LuaLaTeX => DirectCommandPlan::new(
                "lualatex",
                vec![
                    "-synctex=1".into(),
                    "--interaction=nonstopmode".into(),
                    "--file-line-error".into(),
                    input,
                ],
                WorkingDirectoryPolicy::ProjectRoot,
                EnvironmentPolicy::Inherit {
                    overrides: HashMap::new(),
                },
            ),
            Self::BibTeX => DirectCommandPlan::new(
                "bibtex",
                vec![input],
                WorkingDirectoryPolicy::ProjectRoot,
                EnvironmentPolicy::Inherit {
                    overrides: HashMap::new(),
                },
            ),
            Self::Biber => DirectCommandPlan::new(
                "biber",
                vec![input],
                WorkingDirectoryPolicy::ProjectRoot,
                EnvironmentPolicy::Inherit {
                    overrides: HashMap::new(),
                },
            ),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct BuildID {
    pub raw_value: String,
}

impl BuildID {
    pub fn new(raw_value: impl Into<String>) -> Result<Self, BuildCoreError> {
        let raw_value = raw_value.into();
        if raw_value.is_empty()
            || raw_value.len() > 128
            || !raw_value.bytes().all(|b| {
                b == b'-' || b == b'_' || b.is_ascii_digit() || b.is_ascii_uppercase() || b.is_ascii_lowercase()
            })
        {
            return Err(BuildCoreError::InvalidExecutable);
        }
        Ok(Self { raw_value })
    }
}

impl fmt::Display for BuildID {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.raw_value)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BuildLifecycle {
    Queued,
    Running {
        #[serde(rename = "startedAtMilliseconds")]
        started_at_milliseconds: u64,
    },
    Cancelling,
    Succeeded {
        #[serde(rename = "exitCode")]
        exit_code: i32,
        #[serde(rename = "finishedAtMilliseconds")]
        finished_at_milliseconds: u64,
    },
    Failed {
        #[serde(rename = "exitCode")]
        exit_code: Option<i32>,
        #[serde(rename = "finishedAtMilliseconds")]
        finished_at_milliseconds: u64,
    },
    Cancelled {
        #[serde(rename = "finishedAtMilliseconds")]
        finished_at_milliseconds: u64,
    },
}

impl BuildLifecycle {
    pub fn transitioning(&self, next: Self) -> Result<Self, BuildCoreError> {
        use BuildLifecycle::*;
        let allowed = matches!(
            (self, next),
            (Queued, Running { .. })
                | (Queued, Cancelled { .. })
                | (Running { .. }, Cancelling)
                | (Running { .. }, Succeeded { .. })
                | (Running { .. }, Failed { .. })
                | (Cancelling, Cancelled { .. })
                | (Cancelling, Failed { .. })
        );
        if !allowed {
            return Err(BuildCoreError::InvalidTransition);
        }
        Ok(next)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BuildLogChannel {
    StandardOutput,
    StandardError,
    System,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct BuildLogEntry {
    pub sequence: u64,
    pub channel: BuildLogChannel,
    pub text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BuildIssueSeverity {
    Warning,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct BuildIssue {
    pub severity: BuildIssueSeverity,
    pub message: String,
    pub file: Option<String>,
    pub line: Option<i64>,
}

impl BuildIssue {
    pub fn new(
        severity: BuildIssueSeverity,
        message: impl Into<String>,
        file: Option<String>,
        line: Option<i64>,
    ) -> Result<Self, BuildCoreError> {
        let message = message.into();
        if message.is_empty() || line.map(|l| l <= 0).unwrap_or(false) {
            return Err(BuildCoreError::InvalidArgument { index: 0 });
        }
        Ok(Self {
            severity,
            message,
            file,
            line,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct BuildCancellation {
    #[serde(rename = "requestedAtMilliseconds")]
    pub requested_at_milliseconds: u64,
    #[serde(rename = "gracePeriodMilliseconds")]
    pub grace_period_milliseconds: u64,
}

impl BuildCancellation {
    pub fn new(
        requested_at_milliseconds: u64,
        grace_period_milliseconds: u64,
    ) -> Result<Self, BuildCoreError> {
        if requested_at_milliseconds.checked_add(grace_period_milliseconds).is_none() {
            return Err(BuildCoreError::InvalidArgument { index: 0 });
        }
        Ok(Self {
            requested_at_milliseconds,
            grace_period_milliseconds,
        })
    }

    pub fn force_termination_at_milliseconds(&self) -> u64 {
        self.requested_at_milliseconds + self.grace_period_milliseconds
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CleanupPolicy {
    PreserveAll,
    RemoveKnownAuxiliaryFiles(HashSet<String>),
    RemoveBuildDirectory,
}

// ===========================================================================
// BuildLogParser.swift
// ===========================================================================

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct BuildIssueRecord {
    pub sequence: u64,
    pub severity: BuildIssueSeverity,
    pub message: String,
    pub file: Option<String>,
    pub line: Option<i64>,
    pub column: Option<i64>,
}

impl BuildIssueRecord {
    /// Log phrases of an Overfull or Underfull box, lowercase.
    pub const BAD_BOXES: [&str; 4] = ["overfull \\hbox", "underfull \\hbox", "overfull \\vbox", "underfull \\vbox"];

    pub fn is_clickable(&self) -> bool {
        self.file.is_some() && self.line.is_some()
    }

    /// The part of its source line the editor underlines, in chars of
    /// `line` (the line's text without its terminator): from the column to
    /// the end of that word, such as a `\ref` key or a whole `\ref{key}`, or the line's text when
    /// no column is known. None for a blank line. Port of
    /// `BuildIssueRecord.underlineRange(in:)` (UTF-16 units on macOS).
    pub fn underline_range(&self, line: &str) -> Option<std::ops::Range<usize>> {
        let chars: Vec<char> = line.chars().collect();
        let space = |c: &char| matches!(c, ' ' | '\t' | '\n' | '\r');
        if let Some(column) = self.column.and_then(|c| usize::try_from(c).ok()) {
            if chars.get(column).is_some_and(|c| !space(c)) {
                let mut end = column
                    + 1
                    + chars[column + 1..].iter().take_while(|c| !space(c) && **c != '}' && **c != ',').count();
                // A command's own braces close it: `\ref{key}` keeps its `}`.
                if chars.get(end) == Some(&'}') && chars[column..end].contains(&'{') {
                    end += 1;
                }
                return Some(column..end);
            }
        }
        let first = chars.iter().position(|c| !space(c))?;
        let last = chars.iter().rposition(|c| !space(c))?;
        Some(first..last + 1)
    }

    /// An Overfull or Underfull box: a layout warning the Issues tab files
    /// apart from warnings about mistakes. Port of
    /// `BuildIssueRecord.isBadBox`.
    pub fn is_bad_box(&self) -> bool {
        let lower = self.message.to_lowercase();
        Self::BAD_BOXES
            .iter()
            .any(|kind| lower.contains(kind))
    }

    pub fn issue(&self) -> Result<BuildIssue, BuildCoreError> {
        BuildIssue::new(
            self.severity,
            self.message.clone(),
            self.file.clone(),
            self.line,
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PendingIssue {
    severity: BuildIssueSeverity,
    message: String,
    file: Option<String>,
    line: Option<i64>,
    column: Option<i64>,
}

/// Lines in which TeX prints the document's own text: they report nothing,
/// and their parentheses open and close no file (R12M-18).
#[derive(Clone, Copy, PartialEq)]
enum Echo {
    None,
    /// The text of an over- or underfull `\hbox`, on the line below it.
    BoxStart,
    BoxRest,
    /// Below an error, up to its `l.<line>` line and the one after that; a log
    /// file goes on with TeX's help text up to an empty line.
    Context,
    ContextEnd,
    Help,
    /// What a macro read for want of a `}`, on the line below `Runaway argument?`.
    Runaway,
}

/// Which TeX a run is: each cuts its lines in its own way.
#[derive(Clone, Copy)]
enum Engine {
    PdfTeX,
    XeTeX,
    Other,
}

pub struct BuildLogParser {
    project_root: PathBuf,
    directory: LogDirectory,
    buffers: HashMap<BuildLogChannel, Vec<u8>>,
    file_stack: Vec<String>,
    parenthesis_stack: Vec<bool>,
    pending_classic_error: Option<PendingIssue>,
    next_sequence: u64,
    /// The start of a line that TeX cut at its width inside a path.
    cut_line: Option<Vec<u8>>,
    /// The same for a file TeX opens: `(` and the start of its name.
    cut_opening: Option<Vec<u8>>,
    /// A TeX run printed a line longer than its default width: it cuts none
    /// (`max_print_line`), so a line of that width is a whole one.
    is_wide: bool,
    engine: Engine,
    echo: Echo,
    /// The last line that reported nothing: BibTeX names the place of an error on the next one.
    unreported_line: String,
    /// A BibTeX warning, until the next line tells whether it has a place, or
    /// a package's warning, until a line that does not go on with it.
    pending_warning: Option<PendingIssue>,
    /// The `.bib` file biber reads, and the one behind each of its temporary copies.
    biber_source: Option<String>,
    biber_copies: HashMap<String, String>,
    /// The issues of the TeX run under way, None outside one.
    run: Option<Vec<u64>>,
    /// The issues of each document's last finished run, by the log file it wrote.
    finished_runs: HashMap<PathBuf, Vec<u64>>,
    latexmk_pass: bool,
    superseded: HashSet<u64>,
    /// Reading a `.log` file, which holds more than TeX prints to the terminal.
    is_log_file: bool,
}

const TRANSCRIPT: &str = "Transcript written on ";

/// Port of `BuildLogParser` in `BuildLogParser.swift`; the two read the same
/// logs the same way.
impl BuildLogParser {
    /// Supply a working directory via [`Self::with_base_directory`] for a fixed
    /// job. With only a project root, relative transcript names can belong to
    /// unrelated shell commands (R14L-10).
    pub fn new(project_root: &Path) -> Self {
        Self::new_with_scope(project_root, project_root, false)
    }

    pub fn with_base_directory(project_root: &Path, base_directory: &Path) -> Self {
        Self::new_with_scope(project_root, base_directory, true)
    }

    fn new_with_scope(project_root: &Path, base_directory: &Path, fixed: bool) -> Self {
        Self {
            project_root: standardized_path(project_root),
            directory: LogDirectory::new(project_root, base_directory, base_directory, fixed),
            buffers: HashMap::new(),
            file_stack: Vec::new(),
            parenthesis_stack: Vec::new(),
            pending_classic_error: None,
            next_sequence: 0,
            cut_line: None,
            cut_opening: None,
            is_wide: false,
            engine: Engine::Other,
            echo: Echo::None,
            unreported_line: String::new(),
            pending_warning: None,
            biber_source: None,
            biber_copies: HashMap::new(),
            run: None,
            finished_runs: HashMap::new(),
            latexmk_pass: false,
            superseded: HashSet::new(),
            is_log_file: false,
        }
    }

    /// Updates the directory against which relative log paths are resolved
    /// (for example the main source's folder when `latexmk -cd` runs, started
    /// from `launch`).
    pub fn set_base_directory(&mut self, base_directory: &Path, launch: &Path) {
        self.set_base_directory_scoped(base_directory, launch, true);
    }

    pub(crate) fn set_base_directory_scoped(
        &mut self,
        base_directory: &Path,
        launch: &Path,
        fixed: bool,
    ) {
        self.directory = LogDirectory::new(&self.project_root, base_directory, launch, fixed);
    }

    /// The records, by sequence, that a later run of the same document has
    /// replaced since the last call: LaTeX runs until its references are
    /// right, and only what its last run says still holds (R12M-10).
    pub fn take_superseded(&mut self) -> HashSet<u64> {
        std::mem::take(&mut self.superseded)
    }

    pub fn consume_bytes(
        &mut self,
        bytes: &[u8],
        channel: BuildLogChannel,
    ) -> Vec<BuildIssueRecord> {
        let mut buffer = self.buffers.remove(&channel).unwrap_or_default();
        buffer.extend_from_slice(bytes);
        let mut records: Vec<BuildIssueRecord> = Vec::new();

        let mut start = 0;
        while let Some(length) = buffer[start..].iter().position(|b| *b == 0x0A) {
            let line = &buffer[start..start + length];
            records.extend(self.parse_line(line.strip_suffix(b"\r").unwrap_or(line)));
            start += length + 1;
        }
        buffer.drain(..start);
        self.buffers.insert(channel, buffer);
        records
    }

    pub fn consume(&mut self, text: &str, channel: BuildLogChannel) -> Vec<BuildIssueRecord> {
        self.consume_bytes(text.as_bytes(), channel)
    }

    pub fn finish(&mut self) -> Vec<BuildIssueRecord> {
        let mut records: Vec<BuildIssueRecord> = Vec::new();
        for channel in [
            BuildLogChannel::StandardOutput,
            BuildLogChannel::StandardError,
            BuildLogChannel::System,
        ] {
            if let Some(data) = self.buffers.remove(&channel) {
                if !data.is_empty() {
                    records.extend(self.parse_line(&data));
                }
            }
        }
        records.extend(self.flush_pending());
        self.run = None;
        records.sort_by_key(|r| r.sequence);
        records
    }

    /// The issues in the log file that a tool wrote in its last run.
    pub fn read_log_file(&mut self, data: &[u8]) -> Vec<BuildIssueRecord> {
        self.is_log_file = true;
        let mut records = self.consume_bytes(data, BuildLogChannel::System);
        records.extend(self.finish());
        self.is_log_file = false;
        records
    }

    /// Records the issues that still waited for a line telling their place.
    fn flush_pending(&mut self) -> Vec<BuildIssueRecord> {
        let waiting = [self.pending_classic_error.take(), self.pending_warning.take()];
        waiting.into_iter().flatten().map(|issue| self.make_record(issue)).collect()
    }

    fn parse_line(&mut self, data: &[u8]) -> Vec<BuildIssueRecord> {
        let line = log_text(data);
        let Some(mut warning) = self.pending_warning.take() else {
            return self.parse(&line, data);
        };
        if let Some((file, number)) = line.strip_prefix("--line ").and_then(|place| self.bibliography_place(place)) {
            warning.file = file;
            warning.line = Some(number);
            return vec![self.make_record(warning)];
        }
        if let Some(text) = continued_warning(&warning.message, &line) {
            // LaTeX puts the place at the end of the last line.
            warning.line = first_positive_integer("on input line ", text).or(warning.line);
            warning.message = format!("{} {text}", warning.message).trim_end().to_string();
            self.pending_warning = Some(warning);
            return self.parse(&line, data);
        }
        let mut records = vec![self.make_record(warning)];
        records.extend(self.parse(&line, data));
        records
    }

    fn parse(&mut self, line: &str, data: &[u8]) -> Vec<BuildIssueRecord> {
        // LuaTeX leaves the text of a wide box longer than that in its log.
        if self.run.is_some()
            && !self.is_wide
            && self.echo == Echo::None
            && !line.starts_with("This is ")
            && data.len() > 80
            && line_width(data) > 80
        {
            self.is_wide = true;
        }
        let is_full = !self.is_wide && is_full_line(data, self.engine);
        let cut_start = self.cut_line.take();
        self.directory.read(line);
        if let Some(records) = self.read_run_boundary(line, data, is_full) {
            return records;
        }
        if let Some(records) = self.read_echo(line, is_full) {
            return records;
        }

        let location_file = self.file_stack.last().cloned();
        self.update_file_stack(data, is_full);
        // The warning this line goes on with already has its text.
        if self.pending_warning.is_some() {
            return vec![];
        }

        if let Some(pending) = self.pending_classic_error.take() {
            if !self.is_diagnostic_start(line) {
                self.pending_classic_error = Some(pending);
                return vec![];
            }
            let mut records = vec![self.make_record(pending)];
            records.extend(self.parse_fresh_line(line, location_file));
            return records;
        }
        // TeX wraps its output at 79 columns, which can cut the path of a
        // `file:line: message` in two or more pieces.
        if let Some(mut joined) = cut_start {
            joined.extend_from_slice(data);
            let text = log_text(&joined);
            if self.end_run(&text) {
                return vec![];
            }
            if !line.starts_with("./") && !line.starts_with("../") {
                if let Some(parsed) = self.parse_file_line_diagnostic(text.trim()) {
                    self.echo = Echo::Context;
                    return vec![self.make_record(parsed)];
                }
            }
            if is_full && joined.len() < 79 * 4 && !line.starts_with('!') {
                self.cut_line = Some(joined);
                return vec![];
            }
        }
        let records = self.parse_fresh_line(line, location_file);
        // Only a path is worth rejoining: any other line of this width is
        // ordinary output, and gluing it to the next line would name its text
        // as the file of that line's diagnostic.
        if records.is_empty()
            && self.pending_classic_error.is_none()
            && self.pending_warning.is_none()
            && is_full
            && (starts_like_path(line)
                || (line.starts_with('"') && !line[1..].contains('"'))
                || !line.contains(char::is_whitespace) && !line.starts_with(['!', '<', '(', '[', '{', ')']))
        {
            self.cut_line = Some(data.to_vec());
        }
        records
    }

    // MARK: - TeX runs

    /// Follows which TeX run a line belongs to. Returns the records of a line
    /// that starts or ends a program, None for any other line.
    fn read_run_boundary(&mut self, line: &str, data: &[u8], is_full: bool) -> Option<Vec<BuildIssueRecord>> {
        if line.starts_with("INFO - This is Biber") || line.starts_with("This is ") && line.contains("BibTeX") {
            self.run = None;
            return Some(self.flush_pending());
        }
        // It may build a document of the same name in another folder.
        if line.starts_with("Latexmk: This is Latexmk") || line.starts_with("make") && line.contains(": Entering directory ") {
            self.finished_runs.clear();
            self.latexmk_pass = false;
        }
        if line.starts_with("Run number ") && line.contains(" of rule '") {
            self.latexmk_pass = true;
        }
        // A TeX that starts inside a run belongs to it: TikZ externalization.
        if self.run.is_none() && line.starts_with("This is ") && line.contains("TeX, Version ") {
            let waiting = self.flush_pending();
            self.run = Some(Vec::new());
            self.engine = match line {
                _ if line.contains("pdfTeX") => Engine::PdfTeX,
                _ if line.contains("XeTeX") => Engine::XeTeX,
                _ => Engine::Other,
            };
            self.file_stack.clear();
            self.parenthesis_stack.clear();
            self.cut_opening = None;
            self.echo = Echo::None;
            return Some(waiting);
        }
        if !line.starts_with(TRANSCRIPT) {
            return None;
        }
        let waiting = self.flush_pending();
        if !self.end_run(line) && is_full {
            self.cut_line = Some(data.to_vec());
        }
        Some(waiting)
    }

    /// `Transcript written on main.log.` ends a run: what an earlier run of the
    /// same document said no longer holds when the job's working directory is
    /// known, inside a `latexmk` pass, or for an absolute log path (R14L-10).
    fn end_run(&mut self, line: &str) -> bool {
        let Some(name) = line.strip_prefix(TRANSCRIPT).and_then(|name| name.strip_suffix('.')) else {
            return false;
        };
        self.echo = Echo::None;
        if let Some(issues) = self.run.take() {
            let name = name.trim_matches('"');
            if self.directory.is_known || self.latexmk_pass || Path::new(name).is_absolute() {
                let log = self.directory.url(name);
                self.superseded
                    .extend(self.finished_runs.insert(log, issues).unwrap_or_default());
            }
            self.latexmk_pass = false;
        }
        true
    }

    // MARK: - The document's own text

    /// The records of a line that echoes the document, None for any other line.
    fn read_echo(&mut self, line: &str, is_full: bool) -> Option<Vec<BuildIssueRecord>> {
        if ["Runaway argument?", "Runaway definition?", "Runaway preamble?", "Runaway text?"].contains(&line) {
            self.echo = Echo::Runaway;
            return Some(vec![]);
        }
        let rest = if is_full { Echo::BoxRest } else { Echo::None };
        match self.echo {
            Echo::None => None,
            Echo::BoxStart => {
                // A box prints a font, a box in it, a rule, math or a space first.
                let is_text = line.is_empty()
                    || line.starts_with("[]")
                    || line.starts_with(['\\', '|', '$', ' ']) && !line.starts_with(" (");
                self.echo = if is_text { rest } else { Echo::None };
                is_text.then(Vec::new)
            }
            Echo::BoxRest => {
                // Unless the text just filled its line, and TeX went on with a page or an error.
                let is_page = line.strip_prefix('[').is_some_and(|page| page.starts_with(char::is_numeric));
                let is_rest = !is_page && !line.starts_with('!') && self.parse_file_line_diagnostic(line).is_none();
                self.echo = if is_rest { rest } else { Echo::None };
                is_rest.then(Vec::new)
            }
            Echo::Context => {
                if let Some(source_line) = classic_line_number(line) {
                    self.echo = Echo::ContextEnd;
                    let error = self.pending_classic_error.take();
                    return Some(error.into_iter().map(|error| self.make_record(PendingIssue { line: Some(source_line), ..error })).collect());
                }
                // The macros and arguments the error is in, on two lines each, or Lua's traceback.
                (line.starts_with(['<', '\\', '\t']) || line.starts_with("    ")).then(Vec::new)
            }
            Echo::ContextEnd => {
                let is_rest = line.starts_with("    ");
                self.echo = if self.is_log_file && is_rest { Echo::Help } else { Echo::None };
                is_rest.then(Vec::new)
            }
            Echo::Help => {
                if line.is_empty() {
                    self.echo = Echo::None;
                }
                Some(vec![])
            }
            Echo::Runaway => {
                self.echo = Echo::None;
                Some(vec![])
            }
        }
    }

    fn parse_fresh_line(
        &mut self,
        line: &str,
        location_file: Option<String>,
    ) -> Vec<BuildIssueRecord> {
        let trimmed = line.trim();
        let previous_line = std::mem::take(&mut self.unreported_line);
        if trimmed.is_empty() {
            return vec![];
        }

        if let Some(parsed) = self.parse_file_line_diagnostic(trimmed) {
            self.echo = Echo::Context;
            return vec![self.make_record(parsed)];
        }
        // LuaTeX names the Lua code, not the place it stands at, and goes on
        // behind the file it just opened or closed.
        let lua = trimmed.find("[\\directlua]:").map(|start| &trimmed[start..]);
        if let Some(message) = lua.or_else(|| trimmed.strip_prefix('!').map(str::trim)) {
            if message.is_empty() {
                return vec![];
            }
            self.pending_classic_error = Some(PendingIssue {
                severity: BuildIssueSeverity::Error,
                message: message.to_string(),
                file: if lua.is_some() { self.file_stack.last().cloned() } else { location_file },
                line: None,
                column: None,
            });
            self.echo = Echo::Context;
            return vec![];
        }
        if let Some(issues) = self.parse_bibtex_error(trimmed, &previous_line).or_else(|| self.parse_biber_line(trimmed)) {
            return issues.into_iter().map(|issue| self.make_record(issue)).collect();
        }
        if let Some(diagnostic) = self.parse_tool_diagnostic(trimmed, location_file) {
            if trimmed.starts_with("Warning--") || warning_package(trimmed).is_some() {
                self.pending_warning = Some(diagnostic);
                return vec![];
            }
            if trimmed.contains("full \\hbox") {
                self.echo = Echo::BoxStart;
            }
            return vec![self.make_record(diagnostic)];
        }
        self.unreported_line = trimmed.to_string();
        vec![]
    }

    fn parse_file_line_diagnostic(&self, line: &str) -> Option<PendingIssue> {
        let chars: Vec<char> = line.chars().collect();
        let mut search = 0usize;
        loop {
            let colon = chars[search..].iter().position(|c| *c == ':').map(|p| p + search)?;
            let after_colon = colon + 1;
            let mut digits_end = after_colon;
            while digits_end < chars.len() && chars[digits_end].is_numeric() {
                digits_end += 1;
            }
            if !(digits_end > after_colon && digits_end < chars.len() && chars[digits_end] == ':') {
                search = after_colon;
                continue;
            }
            let raw_file: String = chars[..colon].iter().collect();
            // MiKTeX wraps file-line-error paths containing spaces in double quotes.
            let file = raw_file
                .strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'))
                .unwrap_or(&raw_file);
            let digits: String = chars[after_colon..digits_end].iter().collect();
            let line_number: i64 = digits.parse().unwrap_or(0);
            let mut message_start = digits_end + 1;
            let is_spaced = chars.get(message_start).is_some_and(|c| c.is_whitespace());
            if line_number <= 0 || !is_file_name(file, is_spaced) {
                search = after_colon;
                continue;
            }

            let mut column: Option<i64> = None;
            let mut column_end = message_start;
            while column_end < chars.len() && chars[column_end].is_numeric() {
                column_end += 1;
            }
            if column_end > message_start && column_end < chars.len() && chars[column_end] == ':' {
                column = chars[message_start..column_end]
                    .iter()
                    .collect::<String>()
                    .parse()
                    .ok();
                message_start = column_end + 1;
            }
            let message: String = chars[message_start..].iter().collect::<String>().trim().to_string();
            if message.is_empty() {
                return None;
            }
            return Some(PendingIssue {
                severity: severity_for(&message),
                message,
                file: self.normalized_display_path(Some(file)),
                line: Some(line_number),
                // TeX/latexmk `file:line:column:` diagnostics are 1-based;
                // editor jumps and underline ranges use 0-based columns.
                column: column.filter(|c| *c > 0).map(|c| c - 1),
            });
        }
    }

    // MARK: - BibTeX and biber

    /// `3 of file refs.bib`, behind BibTeX's `---line ` or `--line `.
    fn bibliography_place(&self, text: &str) -> Option<(Option<String>, i64)> {
        let (digits, file) = text.split_once(" of file ")?;
        let line = digits.parse().ok().filter(|line| *line > 0)?;
        Some((self.normalized_display_path(Some(file)), line))
    }

    /// BibTeX's errors: `message---line 3 of file refs.bib`, the message on the
    /// line before when nothing stands in front of the dashes (R12M-19).
    fn parse_bibtex_error(&self, line: &str, previous_line: &str) -> Option<Vec<PendingIssue>> {
        let error = |message: &str, place: Option<(Option<String>, i64)>| {
            let (file, line) = place.map_or((None, None), |(file, line)| (file, Some(line)));
            PendingIssue { severity: BuildIssueSeverity::Error, message: message.to_string(), file, line, column: None }
        };
        if let Some((message, _)) = line.split_once("---while reading file ") {
            return Some(vec![error(message, None)]);
        }
        if line.starts_with("A bad cross reference---entry ") {
            return Some(vec![error(line, None)]);
        }
        let (message, place) = line.rsplit_once("---line ")?;
        let place = self.bibliography_place(place)?;
        // A place in the style's code: the line before names the entry at fault.
        let is_in_style = message == "while executing";
        let message = if is_in_style || message.is_empty() { previous_line } else { message };
        // Without one, the line before was an issue of its own.
        if message.is_empty() {
            return Some(vec![]);
        }
        Some(vec![error(message, (!is_in_style).then_some(place))])
    }

    /// Biber's `ERROR - …` and `WARN - …`, as printed, as in its `.blg` file and
    /// as latexmk repeats them. Their places are in a temporary copy of the
    /// `.bib` file that biber read last (R12M-19).
    fn parse_biber_line(&mut self, line: &str) -> Option<Vec<PendingIssue>> {
        let mut text = line;
        for repeated in ["Biber error: ", "Biber warning: "] {
            text = text.strip_prefix(repeated).unwrap_or(text);
        }
        if text.starts_with('[') {
            text = text.split_once("> ").map_or(text, |(_, text)| text);
        }
        if let Some(info) = text.strip_prefix("INFO - ") {
            for reading in ["Looking for bibtex file '", "Found BibTeX data source '"] {
                if let Some(name) = info.strip_prefix(reading).and_then(|name| name.split('\'').next()) {
                    self.biber_source = self.normalized_display_path(Some(name));
                }
            }
            return Some(vec![]);
        }
        let (severity, mut message) = match (text.strip_prefix("ERROR - "), text.strip_prefix("WARN - ")) {
            (Some(message), _) => (BuildIssueSeverity::Error, message),
            (None, Some(message)) => (BuildIssueSeverity::Warning, message),
            (None, None) => return None,
        };
        let mut file = None;
        let mut source_line = None;
        if let Some((copy, rest)) = message.strip_prefix("BibTeX subsystem: ").and_then(|place| place.split_once(", line ")) {
            let digits = rest.chars().take_while(|c| c.is_ascii_digit()).count();
            file = self.biber_copies.get(copy).cloned().or_else(|| self.biber_source.clone());
            if let Some(file) = &file {
                self.biber_copies.insert(copy.to_string(), file.clone());
                source_line = rest[..digits].parse().ok().filter(|line| *line > 0);
            }
            message = rest[digits..].trim_start_matches([',', ' ']);
        } else if let Some((_, named)) = message.split_once(" in file '") {
            file = self.normalized_display_path(named.split('\'').next());
        }
        Some(vec![PendingIssue { severity, message: message.to_string(), file, line: source_line, column: None }])
    }

    fn parse_tool_diagnostic(
        &self,
        line: &str,
        location_file: Option<String>,
    ) -> Option<PendingIssue> {
        // What a package says about itself, and to nobody else.
        let is_note = line.contains(" Info: ") || ["Package: ", "File: ", "Document Class: "].iter().any(|note| line.starts_with(note));
        if self.is_log_file && is_note {
            return None;
        }
        let lower = line.to_lowercase();
        let severity = if lower.starts_with("warning--")
            || lower.contains(" warning:")
            || lower.starts_with("warning:")
            || lower.contains("warning (file")
            || BuildIssueRecord::BAD_BOXES.iter().any(|kind| lower.contains(kind))
        {
            BuildIssueSeverity::Warning
        } else if lower.starts_with("error:")
            || lower.starts_with("error--")
            || lower.starts_with("!!")
            || lower.contains("error message")
            || lower.contains("not found")
            || lower.contains("couldn't open")
            || lower.contains("cannot open")
        {
            BuildIssueSeverity::Error
        } else {
            return None;
        };

        let box_line = first_positive_integer("at lines ", &lower)
            .or_else(|| first_positive_integer("at line ", &lower))
            .or_else(|| first_positive_integer("on input line ", &lower));
        Some(PendingIssue {
            severity,
            message: line.to_string(),
            file: location_file,
            line: box_line,
            column: None,
        })
    }

    fn is_diagnostic_start(&self, line: &str) -> bool {
        let trimmed = line.trim();
        trimmed.starts_with('!')
            || self.parse_file_line_diagnostic(trimmed).is_some()
            || self.parse_tool_diagnostic(trimmed, None).is_some()
    }

    fn make_record(&mut self, pending: PendingIssue) -> BuildIssueRecord {
        let sequence = self.next_sequence;
        self.next_sequence += 1;
        if let Some(run) = self.run.as_mut() {
            run.push(sequence);
        }
        BuildIssueRecord {
            sequence,
            severity: pending.severity,
            message: pending.message,
            file: pending.file,
            line: pending.line,
            column: pending.column,
        }
    }

    fn update_file_stack(&mut self, data: &[u8], is_full: bool) {
        let mut bytes = self.cut_opening.take().unwrap_or_default();
        bytes.extend_from_slice(data);
        let chars: Vec<char> = log_text(&bytes).chars().collect();
        let mut index = 0usize;
        while index < chars.len() {
            let character = chars[index];
            if character == '(' {
                let start = index + 1;
                let (end, is_open) = opened_file(&chars[start..]);
                let end = end.map(|end| start + end);
                if is_full && is_open && bytes.len() < 79 * 4 && starts_like_path(&chars[start..].iter().collect::<String>()) {
                    // The name goes on in the next line. The same parenthesis,
                    // in bytes: TeX can cut inside a character.
                    let count = chars[..=index].iter().filter(|c| **c == '(').count();
                    let opening = bytes.iter().enumerate().filter(|(_, byte)| **byte == b'(').nth(count - 1);
                    self.cut_opening = opening.map(|(at, _)| bytes[at..].to_vec());
                    return;
                }
                self.parenthesis_stack.push(end.is_some());
                if let Some(end) = end {
                    let path: String = chars[start..end].iter().collect();
                    let path = path.trim_matches('"');
                    self.file_stack.push(self.normalized_display_path(Some(path)).unwrap_or_else(|| path.to_string()));
                }
                index = end.unwrap_or(start);
                continue;
            }
            if character == ')' {
                if let Some(opened_file) = self.parenthesis_stack.pop() {
                    if opened_file {
                        self.file_stack.pop();
                    }
                }
            }
            index += 1;
        }
    }

    fn normalized_display_path(&self, path: Option<&str>) -> Option<String> {
        let path = path?;
        if path.is_empty() {
            return None;
        }
        let mut candidate = self.directory.url(path);
        if self.directory.current != self.project_root && Path::new(path).is_relative() && !candidate.exists() {
            let from_root = standardized_path(&self.project_root.join(path));
            if from_root.exists() {
                candidate = from_root;
            }
        }
        let Some(relative) = strip_project_prefix(&candidate, &self.project_root) else {
            return Some(path.to_string());
        };
        let parts: Vec<String> = relative
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect();
        if parts.is_empty() {
            Some(".".to_string())
        } else {
            Some(parts.join("/"))
        }
    }
}

/// The folder a command's log names relative paths from.
struct LogDirectory {
    project_root: PathBuf,
    launch: PathBuf,
    current: PathBuf,
    fixed: bool,
    /// A direct command (or literal `latexmk` invocation) has a known working
    /// directory. A shell can change folders silently unless `latexmk` reports
    /// an absolute in-project directory change (R14L-03, R14M-04).
    is_known: bool,
}

impl LogDirectory {
    fn new(project_root: &Path, current: &Path, launch: &Path, fixed: bool) -> Self {
        Self {
            project_root: standardized_path(project_root),
            launch: standardized_path(launch),
            current: standardized_path(current),
            fixed,
            is_known: fixed,
        }
    }

    fn url(&self, path: &str) -> PathBuf {
        standardized_path(&self.current.join(path))
    }

    /// With `-cd` latexmk says when it changes to a document's folder and back.
    fn read(&mut self, line: &str) {
        if let Some(quoted) = line.strip_prefix("Latexmk: Changing directory to ") {
            let path = quoted.trim_matches(['\'', '`']);
            let parsed = Path::new(path);
            let is_relative = parsed.is_relative() && !parsed.has_root();
            let folder = standardized_path(&self.launch.join(path));
            // A full path outside the project is one on an SSH device.
            let is_here = is_relative || strip_project_prefix(&folder, &self.project_root).is_some();
            self.current = if is_here { folder } else { self.launch.clone() };
            // R14M-04: when `fixed == false`, a relative `Changing directory to 'sub/'`
            // may have been preceded by `cd other`, so it must not mark `is_known = true`.
            self.is_known = self.fixed || (!is_relative && is_here);
        } else if line.starts_with("Latexmk: Undoing directory change")
            || line.starts_with("Latexmk: This is Latexmk")
        {
            self.current = self.launch.clone();
            self.is_known = self.fixed;
        }
    }
}

fn severity_for(message: &str) -> BuildIssueSeverity {
    let lower = message.to_lowercase();
    if lower.contains("warning") || lower.contains("overfull") || lower.contains("underfull") {
        BuildIssueSeverity::Warning
    } else {
        BuildIssueSeverity::Error
    }
}

/// The package or class whose own warning `line` starts: `Package hyperref Warning: …`.
fn warning_package(line: &str) -> Option<&str> {
    let rest = line.strip_prefix("Package ").or_else(|| line.strip_prefix("Class "))?;
    let (name, _) = rest.split_once(" Warning:")?;
    (!name.contains(char::is_whitespace)).then_some(name)
}

/// The text of a `line` that goes on with a package's `warning`:
/// `(hyperref)                removing `math shift' on input line 5.`
fn continued_warning<'a>(warning: &str, line: &'a str) -> Option<&'a str> {
    let rest = line.strip_prefix('(')?.strip_prefix(warning_package(warning)?)?.strip_prefix(')')?;
    (rest.is_empty() || rest.starts_with(' ')).then(|| rest.trim())
}

fn first_positive_integer(marker: &str, text: &str) -> Option<i64> {
    let position = text.find(marker)?;
    let suffix = &text[position + marker.len()..];
    let digits: String = suffix.chars().take_while(|c| c.is_numeric()).collect();
    let value: i64 = digits.parse().ok()?;
    if value > 0 {
        Some(value)
    } else {
        None
    }
}

fn classic_line_number(line: &str) -> Option<i64> {
    let trimmed = line.trim();
    let rest = trimmed.strip_prefix("l.")?;
    let digits: String = rest.chars().take_while(|c| c.is_numeric()).collect();
    let value: i64 = digits.parse().ok()?;
    if value > 0 {
        Some(value)
    } else {
        None
    }
}

/// Whether `text`, in front of `:<line>:`, names a file. A date and time, a
/// clock time or an address with a port does not (R12M-11).
fn is_file_name(text: &str, is_spaced: bool) -> bool {
    if text.find("://").is_some_and(|scheme| scheme > 1) {
        return false;
    }
    let name = text.rsplit(['/', '\\']).next().unwrap_or(text);
    if name.rsplit_once('.').is_some_and(|(_, extension)| is_extension(extension)) {
        return true;
    }
    // `Makefile:3: *** missing separator.`
    is_spaced && name.starts_with(char::is_alphabetic) && !text.ends_with(']') && !text.contains(char::is_whitespace)
}

fn is_extension(text: &str) -> bool {
    text.starts_with(char::is_alphabetic) && text.chars().all(|c| c.is_alphanumeric() || "_-~".contains(c))
}

fn starts_like_path(text: &str) -> bool {
    let path = text.strip_prefix('"').unwrap_or(text);
    path.starts_with('/')
        || path.starts_with("./")
        || path.starts_with("../")
        || path.starts_with(char::is_alphabetic)
            && path.chars().nth(1) == Some(':')
            && path.chars().nth(2).is_some_and(|c| c == '/' || c == '\\')
}

/// Where the file name at the start of `text`, behind a `(`, ends: None when
/// none is there. True when the line ends before the name surely does.
fn opened_file(text: &[char]) -> (Option<usize>, bool) {
    // LuaTeX quotes a name with a space.
    if text.first() == Some(&'"') {
        let end = text[1..].iter().position(|c| *c == '"').map(|end| end + 2);
        return (end, end.is_none());
    }
    // The common sources, whatever else is in the name or behind it.
    let plain = text.iter().position(|c| matches!(c, '(' | ')')).unwrap_or(text.len());
    let is_common = |last: &[char]| {
        ["tex", "sty", "cls", "bib", "idx"]
            .iter()
            .any(|known| last[0] == '.' && last[1..].iter().zip(known.chars()).all(|(c, k)| c.eq_ignore_ascii_case(&k)))
    };
    if let Some(start) = text[..plain].windows(4).position(is_common) {
        return (Some(start + 4), false);
    }
    // Any other `path.extension` in front of what TeX prints behind a name.
    // Folder names may hold a space or a pair of parentheses: `ch (1)/a.tikz`.
    let (mut depth, mut has_folder, mut is_plain) = (0, false, true);
    let mut dot: Option<usize> = None;
    let ends_name = |dot: Option<usize>, end: usize, is_one_word: bool| {
        is_one_word && dot.is_some_and(|dot| is_extension(&text[dot + 1..end].iter().collect::<String>()))
    };
    for (index, character) in text.iter().enumerate().take(1024) {
        match character {
            ' ' | '(' | ')' | '[' | ']' | '{' | '}' | '<' | '>' => {
                if ends_name(dot, index, is_plain || has_folder) {
                    return (Some(index), false);
                }
                dot = None;
                is_plain = false;
                if *character == '(' {
                    depth += 1;
                }
                if *character == ')' {
                    if depth == 0 {
                        return (None, false);
                    }
                    depth -= 1;
                }
            }
            '/' | '\\' => {
                has_folder = true;
                dot = None;
            }
            '.' => dot = Some(index),
            _ => {}
        }
    }
    if text.len() > 1024 {
        return (None, false);
    }
    (ends_name(dot, text.len(), is_plain || has_folder).then_some(text.len()), true)
}

/// Whether TeX may have cut `line` here: pdfTeX writes 79 bytes to a line,
/// XeTeX 79 characters, and LuaTeX up to 80 bytes, never half a character.
fn is_full_line(line: &[u8], engine: Engine) -> bool {
    match engine {
        Engine::PdfTeX => line.len() == 79,
        Engine::XeTeX => line.len() >= 79 && line_width(line) == 79,
        Engine::Other => (77..=80).contains(&line.len()) || line.len() > 80 && line_width(line) == 79,
    }
}

fn line_width(line: &[u8]) -> usize {
    String::from_utf8_lossy(line).chars().count()
}

fn log_text(line: &[u8]) -> String {
    escape_controls(&String::from_utf8_lossy(line))
}

fn escape_controls(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for scalar in text.chars() {
        if (scalar < '\u{20}' && scalar != '\t') || scalar == '\u{7F}' {
            escaped.push_str(&format!("\\u{{{:X}}}", scalar as u32));
        } else {
            escaped.push(scalar);
        }
    }
    escaped
}

// ---------------------------------------------------------------------------
// Path helpers mirroring Foundation URL semantics.

/// Strip Windows `\\?\` drive and `\\?\UNC\` verbatim prefixes returned by
/// `std::fs::canonicalize` so project-root comparisons and log normalization
/// match normal `C:\...` / `\\server\share\...` paths (R14W-16).
#[cfg(windows)]
fn strip_verbatim_prefix(path: &Path) -> PathBuf {
    use std::ffi::OsString;
    use std::path::Prefix;
    let mut components = path.components().peekable();
    match components.next() {
        Some(Component::Prefix(prefix)) => match prefix.kind() {
            Prefix::VerbatimDisk(drive) => {
                let mut out = if matches!(components.peek(), Some(Component::RootDir)) {
                    components.next();
                    PathBuf::from(format!("{}:\\", drive as char))
                } else {
                    PathBuf::from(format!("{}:", drive as char))
                };
                out.extend(components);
                out
            }
            Prefix::VerbatimUNC(server, share) => {
                let mut unc = OsString::from(r"\\");
                unc.push(server);
                unc.push(r"\");
                unc.push(share);
                if matches!(components.peek(), Some(Component::RootDir)) {
                    components.next();
                    unc.push(r"\");
                }
                let mut out = PathBuf::from(unc);
                out.extend(components);
                out
            }
            _ => path.to_path_buf(),
        },
        _ => path.to_path_buf(),
    }
}

#[cfg(not(windows))]
fn strip_verbatim_prefix(path: &Path) -> PathBuf {
    path.to_path_buf()
}

/// Strips `base` from `path`, comparing prefix components case-insensitively on
/// Windows (R14W-16) and preserving exact `OsStr` bytes on Unix.
fn strip_project_prefix(path: &Path, base: &Path) -> Option<PathBuf> {
    #[cfg(windows)]
    {
        let mut path_components = path.components();
        for base_component in base.components() {
            let next = path_components.next()?;
            let matched = match (next, base_component) {
                (Component::Prefix(pa), Component::Prefix(pb)) => {
                    pa.as_os_str().to_string_lossy().to_lowercase()
                        == pb.as_os_str().to_string_lossy().to_lowercase()
                }
                (Component::Normal(na), Component::Normal(nb)) => {
                    na == nb
                        || match (na.to_str(), nb.to_str()) {
                            (Some(sa), Some(sb)) => sa.to_lowercase() == sb.to_lowercase(),
                            _ => false,
                        }
                }
                (a, b) => a == b,
            };
            if !matched {
                return None;
            }
        }
        Some(path_components.as_path().to_path_buf())
    }
    #[cfg(not(windows))]
    {
        path.strip_prefix(base).ok().map(Path::to_path_buf)
    }
}

/// `URL.standardizedFileURL` — lexical `.`/`..`/duplicate-separator cleanup
/// without touching the filesystem.
pub(crate) fn standardized_path(path: &Path) -> PathBuf {
    #[cfg(windows)]
    let stripped = strip_verbatim_prefix(path);
    #[cfg(windows)]
    let path = stripped.as_path();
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

/// `URL.resolvingSymlinksInPath` — canonicalize the longest existing prefix,
/// then append the unresolved tail.
pub(crate) fn resolving_symlinks_in_path(path: &Path) -> PathBuf {
    for ancestor in path.ancestors() {
        if ancestor.exists() {
            if let Ok(canon) = ancestor.canonicalize() {
                let canon = strip_verbatim_prefix(&canon);
                if let Ok(rest) = path.strip_prefix(ancestor) {
                    if rest.as_os_str().is_empty() {
                        return canon;
                    }
                    return canon.join(rest);
                }
                return canon;
            }
        }
    }
    strip_verbatim_prefix(path)
}

/// `NSString.deletingPathExtension` on the last path component.
pub(crate) fn deleting_path_extension(name: &str) -> String {
    let base = name.rsplit('/').next().unwrap_or(name);
    // NSString treats leading-dot basenames as extensionless.
    match base.rfind('.') {
        Some(dot) if dot > 0 => {
            let stem = &base[..dot];
            let prefix = &name[..name.len() - base.len()];
            format!("{prefix}{stem}")
        }
        _ => name.to_string(),
    }
}

pub(crate) fn remove_item(path: &Path) -> std::io::Result<()> {
    if path.is_dir() && !path.is_symlink() {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    }
}

pub(crate) fn atomic_write(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let parent = path.parent().map(Path::to_path_buf).unwrap_or_else(|| PathBuf::from("."));
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let temp = parent.join(format!(".{file_name}.atomic-{}.tmp", std::process::id()));
    std::fs::write(&temp, data)?;
    std::fs::rename(&temp, path)
}

pub(crate) fn now_milliseconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| (d.as_secs_f64() * 1_000.0) as u64)
        .unwrap_or(0)
}

// ===========================================================================
// ProcessRunner.swift
// ===========================================================================

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProcessRunnerError {
    InvalidWorkingDirectory(String),
    SpawnFailed { code: i32 },
    PipeFailed { code: i32 },
    WaitFailed { code: i32 },
}

impl fmt::Display for ProcessRunnerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidWorkingDirectory(d) => write!(f, "invalid working directory: {d}"),
            Self::SpawnFailed { code } => write!(f, "spawn failed: {code}"),
            Self::PipeFailed { code } => write!(f, "pipe failed: {code}"),
            Self::WaitFailed { code } => write!(f, "wait failed: {code}"),
        }
    }
}
impl std::error::Error for ProcessRunnerError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ProcessOutputChannel {
    StandardOutput,
    StandardError,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessOutputChunk {
    pub sequence: u64,
    pub channel: ProcessOutputChannel,
    pub bytes: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessTermination {
    Exited { code: i32 },
    Signaled { signal: i32 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessStopReason {
    Completed,
    TimedOut,
    Cancelled,
}

#[derive(Debug)]
pub struct ProcessResult {
    pub process_identifier: i32,
    pub termination: ProcessTermination,
    pub stop_reason: ProcessStopReason,
    pub standard_output: Vec<u8>,
    pub standard_error: Vec<u8>,
    pub shell_authority: Option<ShellAuthority>,
}

/// Caller-side cancellation, equivalent to cancelling the Swift `Task` that
/// wraps `run`. Cloneable and safe to trigger from any thread.
#[derive(Clone)]
pub struct CancellationToken {
    inner: Arc<(Mutex<bool>, Condvar)>,
}

impl Default for CancellationToken {
    fn default() -> Self {
        Self::new()
    }
}

impl CancellationToken {
    pub fn new() -> Self {
        Self {
            inner: Arc::new((Mutex::new(false), Condvar::new())),
        }
    }

    pub fn cancel(&self) {
        let (lock, condvar) = &*self.inner;
        *lock.lock().unwrap() = true;
        condvar.notify_all();
    }

    pub fn is_cancelled(&self) -> bool {
        *self.inner.0.lock().unwrap()
    }

    /// Blocks until cancelled or the timeout elapses. Returns true when the
    /// token was cancelled.
    fn wait_cancelled(&self, timeout: Duration) -> bool {
        let (lock, condvar) = &*self.inner;
        let guard = lock.lock().unwrap();
        if *guard {
            return true;
        }
        let (guard, _) = condvar.wait_timeout(guard, timeout).unwrap();
        *guard
    }
}

struct ProcessControl {
    #[cfg(unix)]
    pid: i32,
    #[cfg(unix)]
    grace_period: Duration,
    #[cfg(windows)]
    job: Arc<windows_job::WindowsJob>,
    state: Mutex<ControlState>,
}

struct ControlState {
    exited: bool,
    stop_reason: ProcessStopReason,
}

impl ProcessControl {
    fn new(pid: i32, grace_period: Duration,
        #[cfg(windows)] job: Arc<windows_job::WindowsJob>) -> Self {
        #[cfg(windows)]
        let _ = (pid, grace_period);
        Self {
            #[cfg(unix)]
            pid,
            #[cfg(unix)]
            grace_period,
            #[cfg(windows)]
            job,
            state: Mutex::new(ControlState {
                exited: false,
                stop_reason: ProcessStopReason::Completed,
            }),
        }
    }

    fn request_stop(self: &Arc<Self>, reason: ProcessStopReason) {
        {
            let mut state = self.state.lock().unwrap();
            if state.exited || state.stop_reason != ProcessStopReason::Completed {
                return;
            }
            state.stop_reason = reason;
        }
        #[cfg(unix)]
        {
            terminate_group(self.pid);
            let this = Arc::clone(self);
            std::thread::spawn(move || {
                std::thread::sleep(this.grace_period);
                this.force_stop_if_running();
            });
        }
        #[cfg(windows)]
        let _ = self.job.stop();
    }

    fn process_did_exit(self: &Arc<Self>) -> Result<ProcessStopReason, ProcessRunnerError> {
        let reason;
        {
            let mut state = self.state.lock().unwrap();
            state.exited = true;
            reason = state.stop_reason;
        }
        // Reap stragglers in the group even on normal completion, mirroring
        // the Swift escalation: SIGTERM now, SIGKILL after the grace period
        // if the group still exists.
        #[cfg(unix)]
        {
            terminate_group(self.pid);
            if process_group_exists(self.pid) {
                let pid = self.pid;
                let grace = self.grace_period;
                std::thread::spawn(move || {
                    std::thread::sleep(grace);
                    if process_group_exists(pid) { kill_group(pid); }
                });
            }
        }
        #[cfg(windows)]
        self.job.stop().map_err(|e| ProcessRunnerError::WaitFailed { code: e.raw_os_error().unwrap_or(1) })?;
        Ok(reason)
    }

    #[cfg(unix)]
    fn force_stop_if_running(&self) {
        let exited = self.state.lock().unwrap().exited;
        if !exited {
            kill_group(self.pid);
        }
    }

    fn is_exited(&self) -> bool {
        self.state.lock().unwrap().exited
    }
}

#[cfg(unix)]
fn process_group_exists(pid: i32) -> bool {
    unsafe { libc::kill(-pid, 0) == 0 || std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH) }
}

/// SIGTERM to the process group — graceful shutdown request.
#[cfg(unix)]
fn terminate_group(pid: i32) {
    unsafe {
        libc::kill(-pid, libc::SIGTERM);
    }
}

/// SIGKILL to the process group — forced teardown after the grace period.
#[cfg(unix)]
fn kill_group(pid: i32) {
    unsafe {
        libc::kill(-pid, libc::SIGKILL);
    }
}

#[cfg(unix)]
fn wait_for_process(pid: i32) -> Result<i32, ProcessRunnerError> {
    let mut status: i32 = 0;
    loop {
        let result = unsafe { libc::waitpid(pid, &mut status, 0) };
        if result == pid {
            return Ok(status);
        }
        if result == -1 {
            let err = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
            if err == libc::EINTR {
                continue;
            }
            return Err(ProcessRunnerError::WaitFailed { code: err });
        }
    }
}

/// Windows counterpart — the `Child` handle waits directly; the exit code
/// carries the same information waitpid packs into `status`. Takes the
/// child field rather than `SpawnedProcess`, which is partially moved once
/// the reader threads own the output pipes.
#[cfg(windows)]
fn wait_for_process(child: &mut std::process::Child) -> Result<i32, ProcessRunnerError> {
    child
        .wait()
        .map(|s| s.code().unwrap_or(1))
        .map_err(|e| ProcessRunnerError::WaitFailed {
            code: e.raw_os_error().unwrap_or(1),
        })
}

#[cfg(unix)]
fn decode_wait_status(status: i32) -> ProcessTermination {
    let signal = status & 0x7f;
    if signal == 0 {
        ProcessTermination::Exited {
            code: (status >> 8) & 0xff,
        }
    } else {
        ProcessTermination::Signaled { signal }
    }
}

/// Windows reports exit codes directly — a `taskkill`-terminated process
/// surfaces as exit code 1, matching how the Unix `Signaled` case is
/// consumed downstream (non-zero ⇒ failed build).
#[cfg(windows)]
fn decode_wait_status(status: i32) -> ProcessTermination {
    ProcessTermination::Exited { code: status }
}

#[cfg(unix)]
struct SpawnedProcess {
    pid: i32,
    standard_output: i32,
    standard_error: i32,
}

#[cfg(windows)]
struct SpawnedProcess {
    pid: i32,
    /// Kept for `wait()` — the reader threads own the piped streams.
    child: std::process::Child,
    job: Arc<windows_job::WindowsJob>,
    standard_output: std::process::ChildStdout,
    standard_error: std::process::ChildStderr,
}

fn resolve_working_directory(
    policy: &WorkingDirectoryPolicy,
    project_root: &Path,
    source_directory: Option<&Path>,
) -> Result<PathBuf, ProcessRunnerError> {
    let url = match policy {
        WorkingDirectoryPolicy::ProjectRoot => project_root.to_path_buf(),
        WorkingDirectoryPolicy::SourceDirectory => match source_directory {
            Some(directory) => directory.to_path_buf(),
            None => {
                return Err(ProcessRunnerError::InvalidWorkingDirectory(
                    "source directory was not supplied".into(),
                ))
            }
        },
        WorkingDirectoryPolicy::Explicit(path) => {
            if Path::new(path).is_absolute() {
                PathBuf::from(path)
            } else {
                project_root.join(path)
            }
        }
    };

    let normalized = standardized_path(&url);
    if !normalized.is_dir() {
        return Err(ProcessRunnerError::InvalidWorkingDirectory(
            normalized.to_string_lossy().into_owned(),
        ));
    }
    Ok(normalized)
}

fn resolved_environment(policy: &EnvironmentPolicy) -> HashMap<String, String> {
    match policy {
        EnvironmentPolicy::Inherit { overrides } => {
            let mut env: HashMap<String, String> = std::env::vars_os()
                .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
                .collect();
            for (key, value) in overrides {
                #[cfg(windows)]
                env.retain(|existing, _| !existing.eq_ignore_ascii_case(key));
                env.insert(key.clone(), value.clone());
            }
            env
        }
        EnvironmentPolicy::Replace(values) => values.clone(),
    }
}

/// posix_spawnp searches the parent's PATH, ignoring PATH in its envp. Resolve
/// against the command's environment so GUI launches and overrides agree.
#[cfg(unix)]
fn resolved_executable(
    executable: &str,
    environment: &HashMap<String, String>,
    directory: &Path,
) -> Result<String, ProcessRunnerError> {
    if executable.contains('/') {
        return Ok(executable.to_string());
    }
    let default_path = "/usr/bin:/bin".to_string();
    let path = environment.get("PATH").unwrap_or(&default_path);
    let mut error_code = libc::ENOENT;
    for entry in path.split(':') {
        let folder = if entry.is_empty() {
            directory.to_path_buf()
        } else {
            let entry_path = Path::new(entry);
            if entry_path.is_absolute() {
                entry_path.to_path_buf()
            } else {
                directory.join(entry_path)
            }
        };
        let candidate = folder.join(executable);
        if let Ok(meta) = std::fs::metadata(&candidate) {
            // Only an exact name: a lossy one could run a sibling's tool.
            if let (false, true, Some(found)) = (
                meta.is_dir(),
                is_executable_file(&candidate),
                candidate.to_str(),
            ) {
                return Ok(found.to_owned());
            }
            error_code = libc::EACCES;
        }
    }
    Err(ProcessRunnerError::SpawnFailed { code: error_code })
}

/// Windows counterpart — `std::env::split_paths` handles the `;` separator
/// and a bare name expands through `PATHEXT` (`latexmk` → `latexmk.exe`,
/// `npm` → `npm.cmd`).
#[cfg(windows)]
fn resolved_executable(
    executable: &str,
    environment: &HashMap<String, String>,
    directory: &Path,
) -> Result<String, ProcessRunnerError> {
    if Path::new(executable).is_absolute() {
        return Ok(executable.to_string());
    }
    // R14W-51: short-circuit on relative paths with `/` or `\` (e.g. `.\tool.exe`,
    // `scripts\build.cmd`) instead of searching `PATH`, resolving against `directory`.
    if executable.contains(['/', '\\']) {
        let candidate = standardized_path(&directory.join(executable));
        if candidate.is_file() {
            return Ok(candidate.to_string_lossy().into_owned());
        }
        for name in pathext_candidates(executable, environment) {
            let with_ext = standardized_path(&directory.join(name));
            if with_ext.is_file() {
                return Ok(with_ext.to_string_lossy().into_owned());
            }
        }
        return Ok(candidate.to_string_lossy().into_owned());
    }
    let names = pathext_candidates(executable, environment);
    let path = windows_variable(environment, "PATH").cloned().unwrap_or_default();
    // An empty entry means the working directory on Unix only: here a trailing
    // `;` must not run a program that lies in the project.
    for entry in std::env::split_paths(&path).filter(|entry| !entry.as_os_str().is_empty()) {
        let folder = if entry.is_absolute() {
            entry
        } else {
            directory.join(entry)
        };
        for name in &names {
            let candidate = folder.join(name);
            if candidate.is_file() {
                return Ok(candidate.to_string_lossy().into_owned());
            }
        }
    }
    // ERROR_FILE_NOT_FOUND — matches the Unix ENOENT reporting slot.
    Err(ProcessRunnerError::SpawnFailed { code: 2 })
}

/// `name` → `[name.COM, name.EXE, name.BAT, name.CMD, ...]` in `PATHEXT` order
/// (extension-bearing names pass through unchanged). Omits the extensionless
/// fallback during `PATH` lookup when `PATHEXT` applies so extensionless shell
/// shims (e.g. MSYS2 `/usr/bin`) cannot shadow `.exe` binaries (R14W-51).
#[cfg(any(windows, test))]
fn pathext_candidates(executable: &str, environment: &HashMap<String, String>) -> Vec<String> {
    if Path::new(executable).extension().is_some() {
        return vec![executable.to_string()];
    }
    let pathext = windows_variable(environment, "PATHEXT")
        .map(|s| s.as_str())
        .unwrap_or(".COM;.EXE;.BAT;.CMD");
    let candidates: Vec<String> = pathext
        .split(';')
        .filter(|e| !e.is_empty())
        .map(|e| format!("{executable}{e}"))
        .collect();
    if candidates.is_empty() {
        vec![executable.to_string()]
    } else {
        candidates
    }
}

/// R9W-02: Windows variable names ignore case, and a process started from
/// Explorer has `Path`, not `PATH`.
#[cfg(any(windows, test))]
fn windows_variable<'a>(environment: &'a HashMap<String, String>, name: &str) -> Option<&'a String> {
    environment.get(name).or_else(|| environment.iter().find(|(key, _)| key.eq_ignore_ascii_case(name)).map(|(_, value)| value))
}

/// R9W-05 and R9W-06: the raw command line for `cmd.exe /c <command>`.
/// `cmd` does not read the C runtime's `\"` escapes that `Command::arg`
/// writes, so the command goes raw after `/s /c`, which strips only the
/// outer quotes. `cmd` also refuses a UNC current directory, so for one
/// it runs from `pushd` (and `popd` releases the drive letter `pushd`
/// mapped); the command keeps failing with a nonzero code. Returns the line
/// and whether the directory was UNC.
#[cfg(any(windows, test))]
fn cmd_command_line(command: &str, directory: &Path) -> (String, bool) {
    let directory = directory.to_string_lossy();
    let unc = directory
        .strip_prefix(r"\\?\UNC\")
        .map(|rest| format!(r"\\{rest}"))
        .or_else(|| (directory.starts_with(r"\\") && !directory.starts_with(r"\\?\")).then(|| directory.to_string()));
    match unc {
        Some(unc) => (format!("/s /c \"pushd \"{unc}\" && ({command}) && popd || (popd & exit 1)\""), true),
        None => (format!("/s /c \"{command}\""), false),
    }
}

#[cfg(unix)]
fn is_executable_file(path: &Path) -> bool {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    match CString::new(path.as_os_str().as_bytes()) {
        Ok(c) => unsafe { libc::access(c.as_ptr(), libc::X_OK) == 0 },
        Err(_) => false,
    }
}

#[cfg(unix)]
fn spawn(
    executable: &str,
    arguments: &[String],
    directory: &Path,
    environment: &HashMap<String, String>,
) -> Result<SpawnedProcess, ProcessRunnerError> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let mut output_pipe = [-1i32; 2];
    let mut error_pipe = [-1i32; 2];
    if unsafe { libc::pipe(output_pipe.as_mut_ptr()) } != 0 {
        return Err(ProcessRunnerError::PipeFailed {
            code: std::io::Error::last_os_error().raw_os_error().unwrap_or(0),
        });
    }
    if unsafe { libc::pipe(error_pipe.as_mut_ptr()) } != 0 {
        let code = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
        unsafe {
            libc::close(output_pipe[0]);
            libc::close(output_pipe[1]);
        }
        return Err(ProcessRunnerError::PipeFailed { code });
    }
    for fd in output_pipe.iter().chain(error_pipe.iter()) {
        unsafe {
            libc::fcntl(*fd, libc::F_SETFD, libc::FD_CLOEXEC);
        }
    }

    let mut actions: libc::posix_spawn_file_actions_t = unsafe { std::mem::zeroed() };
    let mut attributes: libc::posix_spawnattr_t = unsafe { std::mem::zeroed() };
    unsafe {
        libc::posix_spawn_file_actions_init(&mut actions);
        libc::posix_spawnattr_init(&mut attributes);
    }
    struct AttrGuard(*mut libc::posix_spawn_file_actions_t, *mut libc::posix_spawnattr_t);
    impl Drop for AttrGuard {
        fn drop(&mut self) {
            unsafe {
                libc::posix_spawn_file_actions_destroy(self.0);
                libc::posix_spawnattr_destroy(self.1);
            }
        }
    }
    let _guard = AttrGuard(&mut actions, &mut attributes);

    let directory_c = CString::new(directory.as_os_str().as_bytes()).map_err(|_| {
        ProcessRunnerError::InvalidWorkingDirectory(directory.to_string_lossy().into_owned())
    })?;
    unsafe {
        libc::posix_spawn_file_actions_adddup2(&mut actions, output_pipe[1], libc::STDOUT_FILENO);
        libc::posix_spawn_file_actions_adddup2(&mut actions, error_pipe[1], libc::STDERR_FILENO);
        for fd in output_pipe.iter().chain(error_pipe.iter()) {
            libc::posix_spawn_file_actions_addclose(&mut actions, *fd);
        }
        // Not the terminal Pitex was started from: a TeX that stops at its
        // `?` prompt would wait there instead of ending at end of file.
        libc::posix_spawn_file_actions_addopen(
            &mut actions,
            libc::STDIN_FILENO,
            b"/dev/null\0".as_ptr().cast(),
            libc::O_RDONLY,
            0,
        );
        libc::posix_spawn_file_actions_addchdir_np(&mut actions, directory_c.as_ptr());

        let mut default_signals: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut default_signals);
        for signal in [
            libc::SIGTERM,
            libc::SIGINT,
            libc::SIGQUIT,
            libc::SIGHUP,
            libc::SIGPIPE,
        ] {
            libc::sigaddset(&mut default_signals, signal);
        }
        let mut signal_mask: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut signal_mask);

        libc::posix_spawnattr_setflags(
            &mut attributes,
            (libc::POSIX_SPAWN_SETPGROUP | libc::POSIX_SPAWN_SETSIGDEF | libc::POSIX_SPAWN_SETSIGMASK)
                as i16,
        );
        libc::posix_spawnattr_setpgroup(&mut attributes, 0);
        libc::posix_spawnattr_setsigdefault(&mut attributes, &default_signals);
        libc::posix_spawnattr_setsigmask(&mut attributes, &signal_mask);
    }

    let executable_c = CString::new(executable)
        .map_err(|_| ProcessRunnerError::SpawnFailed { code: libc::EINVAL })?;
    let mut argument_strings = vec![executable.to_string()];
    argument_strings.extend(arguments.iter().cloned());
    let argv_c: Vec<CString> = argument_strings
        .iter()
        .map(|s| CString::new(s.as_str()))
        .collect::<Result<_, _>>()
        .map_err(|_| ProcessRunnerError::SpawnFailed { code: libc::EINVAL })?;
    let mut argv: Vec<*mut libc::c_char> = argv_c
        .iter()
        .map(|s| s.as_ptr() as *mut libc::c_char)
        .collect();
    argv.push(std::ptr::null_mut());

    let mut keys: Vec<&String> = environment.keys().collect();
    keys.sort();
    let env_c: Vec<CString> = keys
        .iter()
        .map(|k| CString::new(format!("{k}={}", environment[*k])))
        .collect::<Result<_, _>>()
        .map_err(|_| ProcessRunnerError::SpawnFailed { code: libc::EINVAL })?;
    let mut envp: Vec<*mut libc::c_char> = env_c
        .iter()
        .map(|s| s.as_ptr() as *mut libc::c_char)
        .collect();
    envp.push(std::ptr::null_mut());

    // ETXTBSY is transient here: another thread's posix_spawn child briefly
    // holds a copy of every fd — including a write fd a sibling test/caller
    // still has open on this executable — until it execs. Retry like Go's
    // os/exec instead of failing a build on the fork→exec window.
    let mut pid: libc::pid_t = 0;
    let mut spawn_code = 0;
    for attempt in 0..4 {
        spawn_code = unsafe {
            libc::posix_spawn(
                &mut pid,
                executable_c.as_ptr(),
                &actions,
                &attributes,
                argv.as_ptr(),
                envp.as_ptr(),
            )
        };
        if spawn_code != libc::ETXTBSY {
            break;
        }
        std::thread::sleep(Duration::from_millis(5 << attempt));
    }
    unsafe {
        libc::close(output_pipe[1]);
        libc::close(error_pipe[1]);
    }
    if spawn_code != 0 {
        unsafe {
            libc::close(output_pipe[0]);
            libc::close(error_pipe[0]);
        }
        return Err(ProcessRunnerError::SpawnFailed { code: spawn_code });
    }
    Ok(SpawnedProcess {
        pid,
        standard_output: output_pipe[0],
        standard_error: error_pipe[0],
    })
}

#[cfg(windows)]
fn is_cmd(executable: &str) -> bool {
    Path::new(executable)
        .file_stem()
        .is_some_and(|stem| stem.eq_ignore_ascii_case("cmd"))
}

/// Windows counterpart — `std::process::Command` with piped output. Rust
/// routes .cmd/.bat shims through cmd.exe with its native argument escaping.
/// PowerShell scripts still need an explicit interpreter.
/// A kill-on-close job owns the child tree before the executable starts.
#[cfg(windows)]
fn spawn(
    executable: &str,
    arguments: &[String],
    directory: &Path,
    environment: &HashMap<String, String>,
) -> Result<SpawnedProcess, ProcessRunnerError> {
    let extension = Path::new(executable)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default();
    let mut command = match extension.as_str() {
        "ps1" => {
            let mut c = std::process::Command::new("powershell");
            c.args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
                .arg(executable)
                .args(arguments);
            c
        }
        _ => {
            let mut c = std::process::Command::new(executable);
            match arguments {
                [extra @ .., flag, line] if flag.eq_ignore_ascii_case("/c") && is_cmd(executable) => {
                    use std::os::windows::process::CommandExt;
                    let (raw, unc) = cmd_command_line(line, directory);
                    c.args(extra);
                    c.raw_arg(raw);
                    if unc {
                        c.current_dir(std::env::temp_dir());
                    }
                }
                _ => {
                    c.args(arguments);
                }
            }
            c
        }
    };
    if command.get_current_dir().is_none() {
        command.current_dir(directory);
    }
    command
        .env_clear()
        .envs(environment)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let (mut child, job) = windows_job::WindowsJob::spawn(&mut command).map_err(|e| ProcessRunnerError::SpawnFailed {
        code: e.raw_os_error().unwrap_or(1),
    })?;
    let (Some(standard_output), Some(standard_error)) = (child.stdout.take(), child.stderr.take()) else {
        let _ = job.stop();
        let _ = child.kill();
        let _ = child.wait();
        return Err(ProcessRunnerError::PipeFailed { code: 0 });
    };
    Ok(SpawnedProcess {
        pid: child.id() as i32,
        child,
        job,
        standard_output,
        standard_error,
    })
}

/// Sequences chunks across both reader threads exactly like the Swift actor.
struct OutputSequencer<'a> {
    sequence: Mutex<u64>,
    handler: Option<&'a (dyn Fn(ProcessOutputChunk) + Send + Sync)>,
}

impl<'a> OutputSequencer<'a> {
    fn emit(&self, channel: ProcessOutputChannel, bytes: Vec<u8>) {
        let chunk = {
            let mut sequence = self.sequence.lock().unwrap();
            let chunk = ProcessOutputChunk {
                sequence: *sequence,
                channel,
                bytes,
            };
            *sequence += 1;
            chunk
        };
        if let Some(handler) = self.handler {
            handler(chunk);
        }
    }
}

#[cfg(unix)]
fn read_fd_into(
    fd: i32,
    channel: ProcessOutputChannel,
    sequencer: &OutputSequencer,
    control: &ProcessControl,
) -> Vec<u8> {
    let mut collected = Vec::new();
    let mut buffer = [0u8; 4096];
    let mut quiet = std::time::Instant::now();
    let mut exited_at: Option<std::time::Instant> = None;
    let quiet_limit = control.grace_period + Duration::from_millis(250);
    // Hard cap after child exit so a detached viewer (e.g. `latexmk -pv`) that
    // keeps printing cannot reset the quiet timer and wedge the build forever.
    let hard_drain_limit = control.grace_period + Duration::from_secs(2);
    loop {
        if control.is_exited() {
            let since_exit = *exited_at.get_or_insert_with(std::time::Instant::now);
            if since_exit.elapsed() >= hard_drain_limit {
                break;
            }
        }
        let mut poll = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let ready = unsafe { libc::poll(&mut poll, 1, 100) };
        if ready < 0 {
            let err = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
            if err == libc::EINTR {
                continue;
            }
            break;
        }
        if ready == 0 {
            if control.is_exited() {
                let since_exit = *exited_at.get_or_insert_with(std::time::Instant::now);
                if (since_exit.elapsed() >= quiet_limit && quiet.elapsed() >= quiet_limit)
                    || since_exit.elapsed() >= hard_drain_limit
                {
                    break;
                }
            }
            continue;
        }
        if (poll.revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR)) == 0 {
            if (poll.revents & libc::POLLNVAL) != 0 {
                break;
            }
            continue;
        }
        let count = unsafe {
            libc::read(fd, buffer.as_mut_ptr() as *mut libc::c_void, buffer.len())
        };
        if count > 0 {
            quiet = std::time::Instant::now();
            let bytes = buffer[..count as usize].to_vec();
            collected.extend_from_slice(&bytes);
            sequencer.emit(channel, bytes);
        } else if count == 0 {
            break;
        } else {
            let err = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
            if err != libc::EINTR {
                break;
            }
        }
    }
    unsafe {
        libc::close(fd);
    }
    collected
}

/// Windows counterpart — the piped `ChildStdout`/`ChildStderr` implement
/// `Read`, so the loop is plain `std::io`; EOF/closed pipe both end it.
#[cfg(windows)]
fn read_fd_into(
    mut fd: impl std::io::Read,
    channel: ProcessOutputChannel,
    sequencer: &OutputSequencer,
) -> Vec<u8> {
    let mut collected = Vec::new();
    let mut buffer = [0u8; 4096];
    loop {
        match fd.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => {
                let bytes = buffer[..count].to_vec();
                collected.extend_from_slice(&bytes);
                sequencer.emit(channel, bytes);
            }
            Err(_) => break,
        }
    }
    collected
}

pub struct ProcessRunner {
    pub termination_grace_period: Duration,
}

impl Default for ProcessRunner {
    fn default() -> Self {
        Self::new(Duration::from_millis(500))
    }
}

impl ProcessRunner {
    pub fn new(termination_grace_period: Duration) -> Self {
        Self {
            termination_grace_period,
        }
    }

    pub fn run(
        &self,
        plan: &DirectCommandPlan,
        project_root: &Path,
        source_directory: Option<&Path>,
        timeout: Option<Duration>,
        cancel: Option<&CancellationToken>,
        output_handler: Option<&(dyn Fn(ProcessOutputChunk) + Send + Sync)>,
    ) -> Result<ProcessResult, ProcessRunnerError> {
        self.run_invocation(
            &plan.executable,
            &plan.arguments,
            &plan.working_directory,
            &plan.environment,
            project_root,
            source_directory,
            timeout,
            cancel,
            None,
            output_handler,
        )
    }

    /// The only API that interprets command text. The authority is returned
    /// with the result.
    pub fn run_login_shell(
        &self,
        plan: &LoginShellCommandPlan,
        project_root: &Path,
        source_directory: Option<&Path>,
        timeout: Option<Duration>,
        cancel: Option<&CancellationToken>,
        output_handler: Option<&(dyn Fn(ProcessOutputChunk) + Send + Sync)>,
    ) -> Result<ProcessResult, ProcessRunnerError> {
        #[cfg(windows)]
        let shell_program = parse_windows_shell(&plan.shell_executable)
            .map(|(program, _)| program)
            .unwrap_or_else(|| plan.shell_executable.clone());
        #[cfg(windows)]
        let executable = shell_program.as_str();
        #[cfg(not(windows))]
        let executable = plan.shell_executable.as_str();
        self.run_invocation(
            executable,
            &plan.invocation_arguments(),
            &plan.working_directory,
            &plan.environment,
            project_root,
            source_directory,
            timeout,
            cancel,
            Some(plan.authority.clone()),
            output_handler,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn run_invocation(
        &self,
        executable: &str,
        arguments: &[String],
        working_directory: &WorkingDirectoryPolicy,
        environment: &EnvironmentPolicy,
        project_root: &Path,
        source_directory: Option<&Path>,
        timeout: Option<Duration>,
        cancel: Option<&CancellationToken>,
        shell_authority: Option<ShellAuthority>,
        output_handler: Option<&(dyn Fn(ProcessOutputChunk) + Send + Sync)>,
    ) -> Result<ProcessResult, ProcessRunnerError> {
        let directory = resolve_working_directory(working_directory, project_root, source_directory)?;
        let environment_values = resolved_environment(environment);
        // `mut` only matters on Windows, where `wait` takes `&mut Child`.
        #[allow(unused_mut)]
        let mut spawned = spawn(
            &resolved_executable(executable, &environment_values, &directory)?,
            arguments,
            &directory,
            &environment_values,
        )?;
        let control = Arc::new(ProcessControl::new(spawned.pid, self.termination_grace_period,
            #[cfg(windows)] spawned.job.clone()));
        let sequencer = OutputSequencer {
            sequence: Mutex::new(0),
            handler: output_handler,
        };

        std::thread::scope(|scope| {
            let stdout_reader = scope.spawn(|| {
                #[cfg(unix)]
                {
                    read_fd_into(
                        spawned.standard_output,
                        ProcessOutputChannel::StandardOutput,
                        &sequencer,
                        &control,
                    )
                }
                #[cfg(windows)]
                {
                    read_fd_into(
                        spawned.standard_output,
                        ProcessOutputChannel::StandardOutput,
                        &sequencer,
                    )
                }
            });
            let stderr_reader = scope.spawn(|| {
                #[cfg(unix)]
                {
                    read_fd_into(
                        spawned.standard_error,
                        ProcessOutputChannel::StandardError,
                        &sequencer,
                        &control,
                    )
                }
                #[cfg(windows)]
                {
                    read_fd_into(
                        spawned.standard_error,
                        ProcessOutputChannel::StandardError,
                        &sequencer,
                    )
                }
            });
            if let Some(duration) = timeout {
                let control = Arc::clone(&control);
                scope.spawn(move || {
                    let deadline = std::time::Instant::now() + duration;
                    loop {
                        if control.is_exited() {
                            return;
                        }
                        let now = std::time::Instant::now();
                        if now >= deadline {
                            control.request_stop(ProcessStopReason::TimedOut);
                            return;
                        }
                        std::thread::sleep((deadline - now).min(Duration::from_millis(20)));
                    }
                });
            }
            if let Some(token) = cancel {
                let control = Arc::clone(&control);
                scope.spawn(move || {
                    // Equivalent of the Swift `onCancel` handler.
                    while !control.is_exited() {
                        if token.wait_cancelled(Duration::from_millis(20)) {
                            control.request_stop(ProcessStopReason::Cancelled);
                            return;
                        }
                    }
                });
            }

            #[cfg(unix)]
            let status = wait_for_process(spawned.pid)?;
            #[cfg(windows)]
            let status = match wait_for_process(&mut spawned.child) {
                Ok(status) => status,
                Err(error) => {
                    // Set exited and stop the owned tree before scope joins
                    // the readers/watchdogs, even when Child.wait failed.
                    let _ = control.process_did_exit();
                    let _ = spawned.child.kill();
                    let _ = spawned.child.wait();
                    return Err(error);
                }
            };
            let reason = control.process_did_exit()?;
            let standard_output = stdout_reader.join().unwrap_or_default();
            let standard_error = stderr_reader.join().unwrap_or_default();
            Ok(ProcessResult {
                process_identifier: spawned.pid,
                termination: decode_wait_status(status),
                stop_reason: reason,
                standard_output,
                standard_error,
                shell_authority,
            })
        })
    }
}

// ===========================================================================
// BuildOrchestrator.swift
// ===========================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BuildToolStage {
    Xelatex,
    Pdflatex,
    Lualatex,
    Latexmk,
    #[serde(rename = "latexmkXeLaTeX")]
    LatexmkXeLaTeX,
    #[serde(rename = "latexmkLuaLaTeX")]
    LatexmkLuaLaTeX,
    Bibtex,
    Makeindex,
}

/// The Settings → Compile switches that a preset build passes to its TeX run. Port of
/// `EngineOptions` in `BuildOrchestrator.swift`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct EngineOptions {
    /// Stop on first error: `-halt-on-error` instead of running on in
    /// nonstop mode.
    pub halt_on_error: bool,
    /// `% !TEX options = --shell-escape`, once the user approved shell
    /// commands: `-shell-escape` for minted, svg and externalized TikZ.
    #[serde(default)]
    pub shell_escape: bool,
    /// `% !BIB program`: the BibTeX latexmk runs (`bibtex8`, `upbibtex`…).
    /// `command_plan_for` passes only `TeXMagicComments::BIB_PROGRAMS`.
    #[serde(default)]
    pub bib_program: Option<String>,
}

/// TeXShop-style magic comments on their own line of the main document:
/// `% !TEX program = xelatex` (also `TS-program`), `% !BIB program =
/// upbibtex`, `% !TEX spellcheck = en_GB` and `% !TEX options =
/// --shell-escape`. Keys ignore case. Values outside the known sets are
/// dropped, so a cloned repository cannot name an arbitrary program. Port of
/// `TeXMagicComments` in `BuildOrchestrator.swift`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TeXMagicComments {
    /// The engine latexmk runs for presets and the engine setting.
    pub engine: Option<BuildToolStage>,
    pub bib_program: Option<String>,
    /// A spelling dictionary tag such as `en_GB`.
    pub spellcheck: Option<String>,
    pub shell_escape: bool,
}

impl TeXMagicComments {
    pub const BIB_PROGRAMS: [&'static str; 6] = ["bibtex", "bibtex8", "bibtexu", "pbibtex", "upbibtex", "biber"];

    /// Magic comments in the first 20 lines, where the editor looks for
    /// `% !TEX spellcheck` on every highlight pass without reading a whole book.
    pub fn parse_header(text: &str) -> Self {
        let end = tex_domain::line_end::lines_with_breaks(text)
            .nth(19)
            .map_or(text.len(), |(_, _, line_end)| line_end);
        Self::parse(&text[..end])
    }

    /// The first value of each key wins, like `% !TEX root`.
    pub fn parse(text: &str) -> Self {
        let text = text.strip_prefix('\u{FEFF}').unwrap_or(text);
        let mut result = Self::default();
        let mut seen = HashSet::new();
        for (start, content_end, _) in tex_domain::line_end::lines_with_breaks(text) {
            let line = &text[start..content_end];
            let Some(rest) = line.trim_start_matches([' ', '\t']).strip_prefix('%') else { continue };
            let Some(rest) = rest.trim_start_matches([' ', '\t']).strip_prefix('!') else { continue };
            let Some((key, value)) = rest.split_once('=') else { continue };
            let key = key.split([' ', '\t']).filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ").to_lowercase();
            let value = value.trim_matches([' ', '\t', '\r']);
            let name = if key == "tex ts-program" { "tex program" } else { key.as_str() };
            if !["tex program", "bib program", "tex spellcheck", "tex options"].contains(&name) || !seen.insert(name.to_string()) {
                continue;
            }
            match name {
                "tex program" => {
                    result.engine = match value.to_lowercase().as_str() {
                        "pdflatex" | "latexmk" => Some(BuildToolStage::Latexmk),
                        "xelatex" => Some(BuildToolStage::LatexmkXeLaTeX),
                        "lualatex" => Some(BuildToolStage::LatexmkLuaLaTeX),
                        _ => None,
                    }
                }
                "bib program" => {
                    let program = value.to_lowercase();
                    if Self::BIB_PROGRAMS.contains(&program.as_str()) {
                        result.bib_program = Some(program);
                    }
                }
                "tex spellcheck" => {
                    if !value.is_empty()
                        && value.chars().count() <= 32
                        && value.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '-')
                    {
                        result.spellcheck = Some(value.to_string());
                    }
                }
                _ => result.shell_escape = value.split_whitespace().any(|w| w == "-shell-escape" || w == "--shell-escape"),
            }
        }
        result
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct BuildStagePlan {
    pub tool: BuildToolStage,
    #[serde(default)]
    pub options: EngineOptions,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BuildPipeline {
    Stages(Vec<BuildStagePlan>),
    Custom(LoginShellCommandPlan),
}

impl BuildPipeline {
    pub fn single_pass(tool: BuildToolStage, options: EngineOptions) -> Self {
        Self::Stages(vec![BuildStagePlan { tool, options }])
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BuildOrchestratorError {
    NoSelection,
    BuildAlreadyRunning,
    EmptyPipeline,
    InvalidProjectRoot,
    PathTraversal(String),
    UndeclaredGeneratedPath(String),
    SourceDeletionRisk,
    ProcessFailed { stage: usize, exit_code: i32 },
    ProcessError(String),
    MissingPDF,
    ArtifactRestorationFailed,
    /// Another program put something else at the output while the build
    /// ran. It stays; `kept_as` names the PDF from before the build.
    OutputReplacedDuringBuild { path: String, kept_as: Option<String> },
    Cancelled,
    NoBuildRunning,
}

impl fmt::Display for BuildOrchestratorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OutputReplacedDuringBuild { path, kept_as } => {
                write!(f, "The build did not finish, and another program replaced {path} meanwhile. It was left as found")?;
                match kept_as {
                    Some(kept) => write!(f, "; the PDF from before the build is now {kept}."),
                    None => write!(f, "."),
                }
            }
            _ => write!(f, "{self:?}"),
        }
    }
}
impl std::error::Error for BuildOrchestratorError {}

#[derive(Debug, Clone)]
pub struct BuildTarget {
    pub project_root: PathBuf,
    pub source_path: String,
    pub output_pdf_path: String,
    pub declared_generated_paths: HashSet<String>,
    pub build_directory_path: Option<String>,
}

impl BuildTarget {
    pub fn new(
        project_root: &Path,
        source_path: impl Into<String>,
        output_pdf_path: impl Into<String>,
        declared_generated_paths: HashSet<String>,
        build_directory_path: Option<String>,
    ) -> Result<Self, BuildOrchestratorError> {
        let source_path = source_path.into();
        let output_pdf_path = output_pdf_path.into();
        if !project_root.is_absolute() {
            return Err(BuildOrchestratorError::InvalidProjectRoot);
        }
        Self::validate_relative(&source_path)?;
        Self::validate_relative(&output_pdf_path)?;
        for path in &declared_generated_paths {
            Self::validate_relative(path)?;
        }
        if let Some(directory) = &build_directory_path {
            Self::validate_relative(directory)?;
        }
        if source_path == output_pdf_path || !declared_generated_paths.contains(&output_pdf_path) {
            return Err(BuildOrchestratorError::UndeclaredGeneratedPath(output_pdf_path));
        }
        if let Some(directory) = &build_directory_path {
            if !declared_generated_paths.contains(directory) {
                return Err(BuildOrchestratorError::UndeclaredGeneratedPath(
                    directory.clone(),
                ));
            }
            let prefix = format!("{directory}/");
            if source_path == *directory || source_path.starts_with(&prefix) {
                return Err(BuildOrchestratorError::SourceDeletionRisk);
            }
        }
        Ok(Self {
            project_root: resolving_symlinks_in_path(&standardized_path(project_root)),
            source_path,
            output_pdf_path,
            declared_generated_paths,
            build_directory_path,
        })
    }

    /// The live-build output root: every artifact of a live build sits
    /// under `.pitex-live/`, excluded from remote sync.
    pub const LIVE_DIRECTORY_NAME: &'static str = ".pitex-live";

    /// The live-build layout: `.pitex-live/<source stem path>/<stem>.pdf` —
    /// `main.tex` targets `.pitex-live/main/main.pdf`,
    /// `manuscript/main.tex` targets `.pitex-live/manuscript/main/main.pdf`.
    pub fn live(project_root: &Path, source_path: impl Into<String>) -> Result<Self, BuildOrchestratorError> {
        let source_path = source_path.into();
        Self::validate_relative(&source_path)?;
        let (directory, base) = match source_path.rfind('/') {
            Some(slash) => (&source_path[..slash], &source_path[slash + 1..]),
            None => ("", source_path.as_str()),
        };
        let stem = deleting_path_extension(base);
        let job = if directory.is_empty() {
            stem.clone()
        } else {
            format!("{directory}/{stem}")
        };
        let build = format!("{}/{job}", Self::LIVE_DIRECTORY_NAME);
        let pdf = format!("{build}/{stem}.pdf");
        Self::new(
            project_root,
            source_path,
            pdf.clone(),
            [build.clone(), pdf].into_iter().collect(),
            Some(build),
        )
    }

    pub fn validate_relative(path: &str) -> Result<(), BuildOrchestratorError> {
        if path.is_empty()
            || path.starts_with('/')
            || path.starts_with('~')
            || path.contains('\\')
            || path.chars().any(|c| c == '\0')
        {
            return Err(BuildOrchestratorError::PathTraversal(path.to_string()));
        }
        let components: Vec<&str> = path.split('/').collect();
        if !components
            .iter()
            .all(|c| !c.is_empty() && *c != "." && *c != "..")
            || components.first().map(|c| c.contains(':')).unwrap_or(false)
        {
            return Err(BuildOrchestratorError::PathTraversal(path.to_string()));
        }
        Ok(())
    }

    pub fn url(&self, relative_path: &str) -> Result<PathBuf, BuildOrchestratorError> {
        Self::validate_relative(relative_path)?;
        let candidate =
            resolving_symlinks_in_path(&standardized_path(&self.project_root.join(relative_path)));
        let Some(relative) = strip_project_prefix(&candidate, &self.project_root) else {
            return Err(BuildOrchestratorError::PathTraversal(
                relative_path.to_string(),
            ));
        };
        if relative.as_os_str().is_empty() {
            return Err(BuildOrchestratorError::PathTraversal(
                relative_path.to_string(),
            ));
        }
        Ok(candidate)
    }
}

#[derive(Debug, Clone)]
pub enum BuildProcessCommand {
    Direct(DirectCommandPlan),
    LoginShell(LoginShellCommandPlan),
}

#[derive(Debug, Clone)]
pub struct BuildProcessRequest {
    pub build_id: BuildID,
    pub stage_index: usize,
    pub command: BuildProcessCommand,
    pub project_root: PathBuf,
    pub source_directory: PathBuf,
}

#[derive(Debug, Clone)]
pub struct BuildProcessOutput {
    pub channel: BuildLogChannel,
    pub bytes: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct BuildProcessResult {
    pub exit_code: i32,
    /// The files an executor renamed into place at the build's outputs (a
    /// remote build's fetch), or None when the commands themselves wrote
    /// the outputs here. After a failed build only these, or the file the
    /// build found, count as the build's own (MAC-04).
    pub placed_outputs: Option<BTreeSet<FileIdentity>>,
}

impl BuildProcessResult {
    /// A command that wrote its outputs here itself.
    pub fn exited(exit_code: i32) -> Self {
        Self { exit_code, placed_outputs: None }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BuildProcessExecutorError {
    ToolNotFound(String),
    LaunchFailed(String),
}

impl fmt::Display for BuildProcessExecutorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for BuildProcessExecutorError {}

pub trait BuildProcessExecuting: Send + Sync {
    fn execute(
        &self,
        request: &BuildProcessRequest,
        output: &mut (dyn FnMut(BuildProcessOutput) + Send),
    ) -> Result<BuildProcessResult, BuildProcessExecutorError>;

    fn cancel(&self, build_id: &BuildID);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BuildArtifactDisposition {
    ReplacedWithSuccessfulPDF,
    PreservedLastSuccessfulPDF {
        #[serde(rename = "partialOutputWasDiscarded")]
        partial_output_was_discarded: bool,
    },
    NoPDF {
        #[serde(rename = "partialOutputWasDiscarded")]
        partial_output_was_discarded: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildOutcome {
    pub build_id: BuildID,
    pub lifecycle: BuildLifecycle,
    pub issues: Vec<BuildIssueRecord>,
    pub artifact_disposition: BuildArtifactDisposition,
}

#[derive(Debug, Clone)]
pub enum BuildEvent {
    Lifecycle(BuildLifecycle),
    Log(BuildLogEntry),
    Issue(BuildIssueRecord),
    /// All issues of the build so far: a later LaTeX run replaced some of them.
    IssuesReplaced(Vec<BuildIssueRecord>),
    StageStarted { index: usize, tool: Option<BuildToolStage> },
}

pub type EventHandler = Arc<dyn Fn(BuildEvent) + Send + Sync>;

#[derive(Debug, Clone, PartialEq, Eq)]
enum OutputEvidence {
    Written,
    Checked(PathBuf),
    Unscoped,
}

struct ActiveBuild {
    id: BuildID,
    lifecycle: BuildLifecycle,
    cancellation_requested: bool,
    parser: BuildLogParser,
    issues: Vec<BuildIssueRecord>,
    /// Every record of an issue, by sequence: it stays while one of them holds.
    issue_keys: HashMap<IssueKey, HashSet<u64>>,
    event_handler: EventHandler,
    /// Bytes of a UTF-8 sequence cut off at the end of a pipe chunk, per
    /// channel — decoded with the next chunk instead of as U+FFFD.
    log_carry: HashMap<BuildLogChannel, Vec<u8>>,
    /// TeX said it wrote no pages: an unchanged PDF is then the old paper.
    no_pages: bool,
    /// A TeX run ended at a fatal error: a PDF this build did not touch may be the one it was to make.
    lost_pdf: bool,
    /// Lowercased end of each channel's log so far, so `NO_PAGES` split across chunks is found (R14L-12).
    log_tail: HashMap<BuildLogChannel, String>,
    /// Per-channel line buffer for detecting `Output written on <path>` and latexmk lines (R14L-12).
    output_scan_line: HashMap<BuildLogChannel, String>,
    /// Where the running stage's log names relative paths from.
    log_directory: LogDirectory,
    /// A no-work message identifies the source; the following targets line names its PDF (R14L-03).
    pending_check: Option<OutputEvidence>,
    /// The PDFs TeX (`Output written on ...`) and latexmk named in the log, with their evidence.
    reported_outputs: Vec<(PathBuf, OutputEvidence)>,
    /// The documents latexmk finished, and the logs shown since the last one.
    latexmk_runs: Vec<LatexmkRun>,
    shown_logs: HashSet<String>,
    /// True when latexmk logged moving/copying a PDF from an aux directory.
    moved_output_pdf: bool,
    /// True while a preset `latexmk` stage is executing.
    current_stage_is_latexmk: bool,
}

const NO_PAGES: &str = "no pages of output.";

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct IssueKey {
    severity: BuildIssueSeverity,
    message: String,
    file: Option<String>,
    line: Option<i64>,
    column: Option<i64>,
}

impl From<&BuildIssueRecord> for IssueKey {
    fn from(record: &BuildIssueRecord) -> Self {
        Self {
            severity: record.severity,
            message: record.message.clone(),
            file: record.file.clone(),
            line: record.line,
            column: record.column,
        }
    }
}

/// Length of the longest prefix of `bytes` that does not end inside a
/// UTF-8 sequence — only a truncated sequence at the very end is held
/// back; invalid bytes elsewhere still decode to U+FFFD as before.
fn utf8_complete_prefix(bytes: &[u8]) -> usize {
    for back in 1..=bytes.len().min(3) {
        let byte = bytes[bytes.len() - back];
        if byte & 0xC0 == 0x80 {
            continue; // continuation byte: keep looking for its lead
        }
        let needed = match byte {
            0xF0..=0xF7 => 4,
            0xE0..=0xEF => 3,
            0xC0..=0xDF => 2,
            _ => 1,
        };
        return if back < needed { bytes.len() - back } else { bytes.len() };
    }
    bytes.len()
}

/// Length of the prefix of `bytes` the log can show now. On Windows a line
/// that is not UTF-8 is held back until it is whole, for `output_text`.
fn showable_prefix(bytes: &[u8]) -> usize {
    let complete = utf8_complete_prefix(bytes);
    #[cfg(windows)]
    {
        let line = bytes[..complete].iter().rposition(|&byte| byte == b'\n').map_or(0, |at| at + 1);
        if std::str::from_utf8(&bytes[line..complete]).is_err() {
            return line;
        }
    }
    complete
}

/// What a program printed, as text. `cmd.exe` and many Windows tools write
/// to a pipe in the console's code page, so there a line that is not UTF-8
/// is read in that one (R11W-14).
fn output_text(bytes: &[u8]) -> String {
    #[cfg(windows)]
    {
        let code_page = system_code_page(
            windows_sys::Win32::Globalization::LOCALE_IDEFAULTCODEPAGE,
        )
        .unwrap_or(65001);
        bytes
            .split_inclusive(|&byte| byte == b'\n')
            .map(|line| match std::str::from_utf8(line) {
                Ok(text) => text.to_owned(),
                // UTF-8 cut off where the output ended, or by TeX's line wrapping.
                Err(error) if error.error_len().is_none() || is_wrapped_utf8(line) => {
                    String::from_utf8_lossy(line).into_owned()
                }
                Err(_) => code_page_text(line, code_page),
            })
            .collect()
    }
    #[cfg(not(windows))]
    String::from_utf8_lossy(bytes).into_owned()
}

/// Whether `line` is UTF-8 but for a character cut at either end: pdfTeX
/// breaks its lines at 79 bytes, also inside one.
#[cfg(any(windows, test))]
fn is_wrapped_utf8(line: &[u8]) -> bool {
    let text = line.strip_suffix(b"\n").unwrap_or(line);
    let text = text.strip_suffix(b"\r").unwrap_or(text);
    let text = &text[..utf8_complete_prefix(text)];
    let cut = text.iter().take(3).take_while(|&&byte| byte & 0xC0 == 0x80).count();
    // Without another such character this could be any encoding.
    std::str::from_utf8(&text[cut..]).is_ok_and(|text| !text.is_ascii())
}

#[cfg(windows)]
fn code_page_text(bytes: &[u8], code_page: u32) -> String {
    use windows_sys::Win32::Globalization::MultiByteToWideChar;
    // No code page needs more UTF-16 units than bytes.
    let mut wide = vec![0u16; bytes.len()];
    let size = bytes.len() as i32;
    let written = unsafe { MultiByteToWideChar(code_page, 0, bytes.as_ptr(), size, wide.as_mut_ptr(), size) };
    if written <= 0 {
        return String::from_utf8_lossy(bytes).into_owned();
    }
    String::from_utf16_lossy(&wide[..written as usize])
}

/// `bytes` a Windows program such as pdfTeX, makeindex or kpsewhich wrote in
/// the system's ANSI code page. `None` unless they are that text exactly: a
/// best-fit or replacement character would name another file.
#[cfg(windows)]
fn system_ansi_code_page() -> Option<u32> {
    system_code_page(windows_sys::Win32::Globalization::LOCALE_IDEFAULTANSICODEPAGE)
}

pub fn ansi_text(bytes: &[u8]) -> Option<String> {
    #[cfg(windows)]
    return exact_code_page_text(bytes, system_ansi_code_page()?);
    #[cfg(not(windows))]
    {
        let _ = bytes;
        None
    }
}

/// The one path `bytes` from such a program stand for, read as UTF-8 or with
/// `ansi`. Bytes that are both are the reading that `exists`; `None` when that
/// leaves both or neither.
pub fn recorded_path(
    bytes: &[u8],
    ansi: impl Fn(&[u8]) -> Option<String>,
    exists: impl Fn(&str) -> bool,
) -> Option<String> {
    match (std::str::from_utf8(bytes).ok().map(str::to_owned), ansi(bytes)) {
        (Some(utf8), Some(ansi)) if utf8 != ansi => match (exists(&utf8), exists(&ansi)) {
            (true, false) => Some(utf8),
            (false, true) => Some(ansi),
            _ => None,
        },
        (utf8, ansi) => utf8.or(ansi),
    }
}

/// The code page of programs without a manifest (`LOCALE_IDEFAULTANSICODEPAGE`
/// or `LOCALE_IDEFAULTCODEPAGE`). `GetACP` and `GetOEMCP` both return UTF-8
/// when `pitex.exe` requests UTF-8 in its manifest.
#[cfg(windows)]
fn system_code_page(kind: u32) -> Option<u32> {
    use windows_sys::Win32::Globalization::{
        GetLocaleInfoW, LOCALE_RETURN_NUMBER, LOCALE_SYSTEM_DEFAULT,
    };
    let mut code_page = 0u32;
    // As a number, the answer fills two UTF-16 units.
    let written = unsafe {
        GetLocaleInfoW(
            LOCALE_SYSTEM_DEFAULT,
            kind | LOCALE_RETURN_NUMBER,
            (&mut code_page as *mut u32).cast(),
            2,
        )
    };
    // 0 and 1 indicate Unicode-only locales with no legacy ANSI/OEM code page.
    (written > 0 && code_page > 1).then_some(code_page)
}

/// `bytes` in `code_page`, when encoding the text again gives them back.
#[cfg(windows)]
fn exact_code_page_text(bytes: &[u8], code_page: u32) -> Option<String> {
    use windows_sys::Win32::Globalization::{
        MultiByteToWideChar, WideCharToMultiByte, MB_ERR_INVALID_CHARS, WC_NO_BEST_FIT_CHARS,
    };
    if bytes.is_empty() {
        return Some(String::new());
    }
    let size = i32::try_from(bytes.len()).ok()?;
    // No code page needs more UTF-16 units than bytes.
    let mut wide = vec![0u16; bytes.len()];
    let written = unsafe {
        MultiByteToWideChar(code_page, MB_ERR_INVALID_CHARS, bytes.as_ptr(), size, wide.as_mut_ptr(), size)
    };
    if written <= 0 {
        return None;
    }
    wide.truncate(written as usize);
    let mut again = vec![0u8; bytes.len()];
    let mut replaced = 0;
    let encoded = unsafe {
        WideCharToMultiByte(
            code_page,
            WC_NO_BEST_FIT_CHARS,
            wide.as_ptr(),
            written,
            again.as_mut_ptr(),
            size,
            std::ptr::null(),
            &mut replaced,
        )
    };
    if encoded != size || replaced != 0 || again != bytes {
        return None;
    }
    String::from_utf16(&wide).ok()
}

struct OrchestratorState {
    target: Option<BuildTarget>,
    pipeline: Option<BuildPipeline>,
    active: Option<ActiveBuild>,
    last_successful_pdf: Option<Vec<u8>>,
    last_successful_pdf_path: Option<PathBuf>,
    /// Backups a failed restore left on disk.
    /// Backups a failed restore kept, each with the file the build left at
    /// the output (None: none of its own), the only one it may replace.
    kept_backups: HashMap<PathBuf, Option<FileIdentity>>,
    most_recent_outcome: Option<BuildOutcome>,
    log_sequence: u64,
}

/// The canonical build orchestrator. All public state transitions are
/// serialized through `state`, exactly like the Swift actor.
pub struct BuildOrchestrator<E: BuildProcessExecuting> {
    executor: E,
    state: Mutex<OrchestratorState>,
    /// Serializes event-handler invocations across the build thread and a
    /// concurrent `cancel` call — the ordering the Swift actor guarantees.
    handler_lock: Mutex<()>,
}

impl<E: BuildProcessExecuting> BuildOrchestrator<E> {
    pub fn new(executor: E) -> Self {
        Self {
            executor,
            handler_lock: Mutex::new(()),
            state: Mutex::new(OrchestratorState {
                target: None,
                pipeline: None,
                active: None,
                last_successful_pdf: None,
                last_successful_pdf_path: None,
                kept_backups: HashMap::new(),
                most_recent_outcome: None,
                log_sequence: 0,
            }),
        }
    }

    pub fn select(
        &self,
        target: BuildTarget,
        pipeline: BuildPipeline,
    ) -> Result<(), BuildOrchestratorError> {
        let mut state = self.state.lock().unwrap();
        if state.active.is_some() {
            return Err(BuildOrchestratorError::BuildAlreadyRunning);
        }
        if let BuildPipeline::Stages(stages) = &pipeline {
            if stages.is_empty() {
                return Err(BuildOrchestratorError::EmptyPipeline);
            }
        }
        state.target = Some(target);
        state.pipeline = Some(pipeline);
        Ok(())
    }

    pub fn selected_target(&self) -> Option<BuildTarget> {
        self.state.lock().unwrap().target.clone()
    }

    pub fn selected_pipeline(&self) -> Option<BuildPipeline> {
        self.state.lock().unwrap().pipeline.clone()
    }

    pub fn current_lifecycle(&self) -> Option<BuildLifecycle> {
        self.state
            .lock()
            .unwrap()
            .active
            .as_ref()
            .map(|a| a.lifecycle)
    }

    pub fn successful_pdf(&self) -> Option<Vec<u8>> {
        self.state.lock().unwrap().last_successful_pdf.clone()
    }

    pub fn last_outcome(&self) -> Option<BuildOutcome> {
        self.state.lock().unwrap().most_recent_outcome.clone()
    }

    pub fn build(
        &self,
        id: BuildID,
        event_handler: EventHandler,
    ) -> Result<BuildOutcome, BuildOrchestratorError> {
        // Captured before `active` is installed: re-reading the lifecycle
        // after unlock could see a concurrent cancel's Cancelling instead.
        let started = now_milliseconds();
        let (target, pipeline) = {
            let mut state = self.state.lock().unwrap();
            if state.active.is_some() {
                return Err(BuildOrchestratorError::BuildAlreadyRunning);
            }
            let (Some(target), Some(pipeline)) = (state.target.clone(), state.pipeline.clone()) else {
                return Err(BuildOrchestratorError::NoSelection);
            };
            state.active = Some(ActiveBuild {
                id: id.clone(),
                lifecycle: BuildLifecycle::Running {
                    started_at_milliseconds: started,
                },
                cancellation_requested: false,
                parser: BuildLogParser::new(&target.project_root),
                issues: Vec::new(),
                issue_keys: HashMap::new(),
                event_handler,
                log_carry: HashMap::new(),
                no_pages: false,
                lost_pdf: false,
                log_tail: HashMap::new(),
                output_scan_line: HashMap::new(),
                log_directory: LogDirectory::new(
                    &target.project_root,
                    &target.project_root,
                    &target.project_root,
                    false,
                ),
                pending_check: None,
                reported_outputs: Vec::new(),
                latexmk_runs: Vec::new(),
                shown_logs: HashSet::new(),
                moved_output_pdf: false,
                current_stage_is_latexmk: false,
            });
            state.log_sequence = 0;
            (target, pipeline)
        };
        self.emit(BuildEvent::Lifecycle(BuildLifecycle::Running {
            started_at_milliseconds: started,
        }));

        let (source_url, output_url) = match target
            .url(&target.source_path)
            .and_then(|source| target.url(&target.output_pdf_path).map(|output| (source, output)))
        {
            Ok(urls) => urls,
            Err(error) => {
                // A setup error still clears the active build before returning.
                let lifecycle = BuildLifecycle::Failed {
                    exit_code: None,
                    finished_at_milliseconds: now_milliseconds(),
                };
                let _ = self.finish(
                    &id,
                    lifecycle,
                    BuildArtifactDisposition::NoPDF {
                        partial_output_was_discarded: false,
                    },
                );
                return Err(error);
            }
        };
        remove_abandoned_kept_pdf_backups(&output_url);
        let mut preexisting = match self
            .finish_kept_restore(&output_url)
            .and_then(|()| read_build_pdf(&output_url))
        {
            Ok(mut snapshot) => {
                snapshot.snapshot_synctex(&output_url);
                snapshot
            }
            Err(_) => {
                let lifecycle = BuildLifecycle::Failed {
                    exit_code: None,
                    finished_at_milliseconds: now_milliseconds(),
                };
                let _ = self.finish(
                    &id,
                    lifecycle,
                    BuildArtifactDisposition::NoPDF {
                        partial_output_was_discarded: false,
                    },
                );
                return Err(BuildOrchestratorError::ProcessError(
                    "Unable to preserve the existing PDF before building".into(),
                ));
            }
        };
        // `preexisting` is the disk as this run found it, absence included:
        // a failure puts back exactly that, never an older successful PDF
        // the user has since annotated or deleted.
        if preserve_kept_pdf(&output_url, &mut preexisting).is_err() {
            let lifecycle = BuildLifecycle::Failed {
                exit_code: None,
                finished_at_milliseconds: now_milliseconds(),
            };
            let _ = self.finish(
                &id,
                lifecycle,
                BuildArtifactDisposition::NoPDF {
                    partial_output_was_discarded: false,
                },
            );
            return Err(BuildOrchestratorError::ProcessError(
                "Unable to preserve the existing PDF before building".into(),
            ));
        }

        // Ownership starts as None: until a stage process actually runs, the
        // build could not have created, modified, or replaced any file on disk.
        let mut ownership = OutputOwnership::None;
        let source_directory = source_directory_for(&target).ok();
        let run_result = (|| -> Result<(), BuildOrchestratorError> {
            prepare_build_directory(&target)?;
            match &pipeline {
                BuildPipeline::Stages(stages) => {
                    for (index, stage) in stages.iter().enumerate() {
                        self.ensure_not_cancelled(&id)?;
                        self.emit(BuildEvent::StageStarted {
                            index,
                            tool: Some(stage.tool),
                        });
                        // The callback itself may cancel; never launch after it.
                        self.ensure_not_cancelled(&id)?;
                        let stage_source_dir = source_directory_for(&target)?;
                        // latexmk passes -cd, so TeX runs in the source directory;
                        // direct engines run in project_root.
                        let is_latexmk = matches!(
                            stage.tool,
                            BuildToolStage::Latexmk
                                | BuildToolStage::LatexmkXeLaTeX
                                | BuildToolStage::LatexmkLuaLaTeX
                        );
                        let parser_base = if is_latexmk {
                            stage_source_dir.as_path()
                        } else {
                            target.project_root.as_path()
                        };
                        self.set_log_directory(
                            &id,
                            &target.project_root,
                            parser_base,
                            &target.project_root,
                            true,
                            is_latexmk,
                        );
                        let plan = command_plan_for(stage.tool, &stage.options, &target)?;
                        let request = BuildProcessRequest {
                            build_id: id.clone(),
                            stage_index: index,
                            command: BuildProcessCommand::Direct(plan),
                            project_root: target.project_root.clone(),
                            source_directory: stage_source_dir.clone(),
                        };
                        let result = self.execute_with_receive(&request, &id)?;
                        let latexmk_aux = is_latexmk
                            && (latexmkrc_uses_aux_dir(&target.project_root, &stage_source_dir)
                                || self
                                    .state
                                    .lock()
                                    .unwrap()
                                    .active
                                    .as_ref()
                                    .is_some_and(|a| a.id == id && a.moved_output_pdf));
                        ownership.record_stage_run(
                            result.placed_outputs,
                            if latexmk_aux {
                                OutputOwnership::AnyFile
                            } else {
                                OutputOwnership::FoundFile
                            },
                        );
                        self.ensure_not_cancelled(&id)?;
                        if result.exit_code != 0 {
                            return Err(BuildOrchestratorError::ProcessFailed {
                                stage: index,
                                exit_code: result.exit_code,
                            });
                        }
                    }
                }
                BuildPipeline::Custom(command) => {
                    self.ensure_not_cancelled(&id)?;
                    self.emit(BuildEvent::StageStarted {
                        index: 0,
                        tool: None,
                    });
                    // The callback itself may cancel; never launch after it.
                    self.ensure_not_cancelled(&id)?;
                    let stage_source_dir = source_directory_for(&target)?;
                    let custom_working_dir = match &command.working_directory {
                        WorkingDirectoryPolicy::ProjectRoot => target.project_root.clone(),
                        WorkingDirectoryPolicy::SourceDirectory => stage_source_dir.clone(),
                        WorkingDirectoryPolicy::Explicit(path) => {
                            standardized_path(&target.project_root.join(path))
                        }
                    };
                    let known = LatexmkRun::working_directory(
                        &command.command,
                        &command.shell_executable,
                        &custom_working_dir,
                    );
                    let directory = known.as_deref().unwrap_or(&custom_working_dir);
                    self.set_log_directory(
                        &id,
                        &target.project_root,
                        directory,
                        directory,
                        known.is_some(),
                        false,
                    );
                    let request = BuildProcessRequest {
                        build_id: id.clone(),
                        stage_index: 0,
                        command: BuildProcessCommand::LoginShell(command.clone()),
                        project_root: target.project_root.clone(),
                        source_directory: stage_source_dir,
                    };
                    let result = self.execute_with_receive(&request, &id)?;
                    // A configured command may install its PDF by rename (MAC-04).
                    ownership.record_stage_run(result.placed_outputs, OutputOwnership::AnyFile);
                    self.ensure_not_cancelled(&id)?;
                    if result.exit_code != 0 {
                        return Err(BuildOrchestratorError::ProcessFailed {
                            stage: 0,
                            exit_code: result.exit_code,
                        });
                    }
                }
            }
            Ok(())
        })();
        let _ = source_directory;

        let mut stage_failure = run_result.err();

        self.flush_parser(&id);
        self.read_logs_of_skipped_tools(&id, &target, &pipeline);
        let cancelled = self
            .state
            .lock()
            .unwrap()
            .active
            .as_ref()
            .map(|a| a.cancellation_requested)
            .unwrap_or(false);

        if cancelled {
            let disposition = self.restore_for_build(
                &id,
                &mut preexisting,
                &output_url,
                &ownership,
            )?;
            let lifecycle = BuildLifecycle::Cancelled {
                finished_at_milliseconds: now_milliseconds(),
            };
            return Ok(self.finish(&id, lifecycle, disposition));
        }
        if let Some(failure) = stage_failure.take() {
            let disposition = self.restore_for_build(
                &id,
                &mut preexisting,
                &output_url,
                &ownership,
            )?;
            let lifecycle = BuildLifecycle::Failed {
                exit_code: failure_exit_code(&failure),
                finished_at_milliseconds: now_milliseconds(),
            };
            let _ = self.finish(&id, lifecycle, disposition);
            return Err(failure);
        }
        let read = match read_build_pdf(&output_url) {
            Ok(snapshot) if snapshot.kept_on_disk => Ok(None),
            Ok(mut snapshot) => Ok(snapshot.bytes.take()),
            Err(_) => Err(()),
        };
        let custom_command = match &pipeline {
            BuildPipeline::Custom(plan) => Some(plan.command.as_str()),
            BuildPipeline::Stages(_) => None,
        };
        let resolved_source = resolving_symlinks_in_path(&source_url);
        let resolved_output = resolving_symlinks_in_path(&output_url);
        // TeX's "no pages" with the old file still in place is the old
        // paper, not this run's; a no-op rerun (no TeX pass) keeps its PDF.
        let (no_pages, checked, reported_elsewhere) = {
            let state = self.state.lock().unwrap();
            let active = state.active.as_ref();
            let checked = active.is_some_and(|a| {
                a.reported_outputs.iter().any(|(url, evidence)| {
                    *url == resolved_output
                        && *evidence == OutputEvidence::Checked(resolved_source.clone())
                }) || (a.current_stage_is_latexmk
                    && a.pending_check.as_ref()
                        == Some(&OutputEvidence::Checked(resolved_source.clone())))
            });
            (
                active.is_some_and(|a| a.no_pages),
                checked,
                active.and_then(|a| {
                    output_elsewhere(
                        &a.reported_outputs,
                        a.pending_check.as_ref(),
                        a.lost_pdf,
                        &output_url,
                        &preexisting,
                        &resolved_source,
                        &target,
                        custom_command,
                    )
                }),
            )
        };
        // Only these two cases ask, and the PDF is already in `read`.
        let is_unchanged = (no_pages || reported_elsewhere.is_some()).then(|| match preexisting.bytes.as_deref() {
            Some(bytes) => matches!(&read, Ok(Some(data)) if data == bytes),
            None => unchanged_without_bytes(&preexisting, &output_url),
        });
        // R6-12 / R14L-03: if the compiler wrote its PDF elsewhere (e.g. `.latexmkrc`
        // `$out_dir = "build"`) or failed to verify this paper, fail clearly instead
        // of publishing an older PDF or reporting a cryptic MissingPDF.
        if let Some(resolved_reported) = reported_elsewhere {
            if !output_url.exists() || is_unchanged == Some(true) {
                let disposition =
                    self.restore_for_build(&id, &mut preexisting, &output_url, &ownership)?;
                let lifecycle = BuildLifecycle::Failed {
                    exit_code: None,
                    finished_at_milliseconds: now_milliseconds(),
                };
                let _ = self.finish(&id, lifecycle, disposition);
                if resolved_reported == resolved_output {
                    return Err(BuildOrchestratorError::ProcessError(format!(
                        "The build did not verify that {} is up to date.",
                        target.output_pdf_path
                    )));
                }
                let display_reported = strip_project_prefix(&resolved_reported, &target.project_root)
                    .map(|rel| {
                        rel.components()
                            .map(|c| c.as_os_str().to_string_lossy().into_owned())
                            .collect::<Vec<_>>()
                            .join("/")
                    })
                    .unwrap_or_else(|| resolved_reported.display().to_string());
                return Err(BuildOrchestratorError::ProcessError(format!(
                    "Build succeeded, but output was written to {display_reported} instead of {}.",
                    target.output_pdf_path
                )));
            }
        }
        let stale = no_pages && is_unchanged == Some(true);
        let successful = match read {
            Ok(Some(data)) if data.starts_with(b"%PDF") && !stale => Some(data),
            Ok(None) if output_url.exists() && !stale => None,
            Ok(_) | Err(()) => {
                let disposition = self.restore_for_build(&id, &mut preexisting, &output_url, &ownership)?;
                let lifecycle = BuildLifecycle::Failed {
                    exit_code: None,
                    finished_at_milliseconds: now_milliseconds(),
                };
                let _ = self.finish(&id, lifecycle, disposition);
                return Err(BuildOrchestratorError::MissingPDF);
            }
        };
        // R9L-01 / R14L-03: latexmk compared contents for this exact source and
        // ran nothing, so the recorder still describes these sources; date it
        // now so a source re-saved with the same text does not make it look
        // stale to Export. With `$aux_dir` / `-auxdir=` latexmk's recorder is
        // elsewhere, and any file beside the PDF is a leftover.
        let source_dir = source_url.parent().unwrap_or(&target.project_root);
        if checked
            && auxiliary_directory(custom_command, &[&target.project_root, source_dir]).is_none()
        {
            let recorder = output_url.with_extension("fls");
            if let Ok(file) = std::fs::File::options().write(true).open(&recorder) {
                let _ = file.set_modified(std::time::SystemTime::now());
            }
        }
        {
            let mut state = self.state.lock().unwrap();
            state.last_successful_pdf = successful;
            state.last_successful_pdf_path = Some(output_url.clone());
        }
        let lifecycle = BuildLifecycle::Succeeded {
            exit_code: 0,
            finished_at_milliseconds: now_milliseconds(),
        };
        Ok(self.finish(
            &id,
            lifecycle,
            BuildArtifactDisposition::ReplacedWithSuccessfulPDF,
        ))
    }

    fn execute_with_receive(
        &self,
        request: &BuildProcessRequest,
        id: &BuildID,
    ) -> Result<BuildProcessResult, BuildOrchestratorError> {
        let result = self.executor.execute(request, &mut |output| {
            self.receive(output, id);
        });
        result.map_err(|error| {
            // Swift: `catch let error as BuildProcessExecutorError` ->
            // processError(String(describing:)).
            BuildOrchestratorError::ProcessError(format!("{error:?}"))
        })
    }

    pub fn cancel(&self, grace_period_milliseconds: u64) -> Result<(), BuildOrchestratorError> {
        let id = {
            let mut state = self.state.lock().unwrap();
            let Some(active) = state.active.as_mut() else {
                return Err(BuildOrchestratorError::NoBuildRunning);
            };
            if active.cancellation_requested {
                return Ok(());
            }
            BuildCancellation::new(now_milliseconds(), grace_period_milliseconds)
                .map_err(|_| BuildOrchestratorError::ProcessError("invalid cancellation".into()))?;
            active.cancellation_requested = true;
            active.lifecycle = BuildLifecycle::Cancelling;
            active.id.clone()
        };
        self.emit(BuildEvent::Lifecycle(BuildLifecycle::Cancelling));
        self.executor.cancel(&id);
        Ok(())
    }

    pub fn cleanup(&self, policy: &CleanupPolicy) -> Result<Vec<String>, BuildOrchestratorError> {
        let target = {
            let state = self.state.lock().unwrap();
            if state.active.is_some() {
                return Err(BuildOrchestratorError::BuildAlreadyRunning);
            }
            let Some(target) = state.target.clone() else {
                return Err(BuildOrchestratorError::NoSelection);
            };
            target
        };
        let candidates: HashSet<String> = match policy {
            CleanupPolicy::PreserveAll => return Ok(vec![]),
            CleanupPolicy::RemoveKnownAuxiliaryFiles(paths) => paths.clone(),
            CleanupPolicy::RemoveBuildDirectory => match &target.build_directory_path {
                Some(directory) => [directory.clone()].into_iter().collect(),
                None => return Ok(vec![]),
            },
        };

        let mut removed: Vec<String> = Vec::new();
        let mut sorted: Vec<String> = candidates.into_iter().collect();
        sorted.sort();
        for path in sorted {
            BuildTarget::validate_relative(&path)?;
            if !target.declared_generated_paths.contains(&path) {
                return Err(BuildOrchestratorError::UndeclaredGeneratedPath(path));
            }
            if path == target.source_path || path == target.output_pdf_path {
                if path == target.source_path {
                    return Err(BuildOrchestratorError::SourceDeletionRisk);
                }
                continue;
            }
            let url = target.url(&path)?;
            if url.exists() {
                remove_item(&url).map_err(|_| {
                    BuildOrchestratorError::ProcessError(format!("unable to remove {path}"))
                })?;
                removed.push(path);
            }
        }
        Ok(removed)
    }

    fn set_log_directory(
        &self,
        id: &BuildID,
        project_root: &Path,
        directory: &Path,
        launch: &Path,
        fixed: bool,
        is_latexmk: bool,
    ) {
        if let Some(active) = self.state.lock().unwrap().active.as_mut() {
            if active.id == *id {
                active.pending_check = None;
                active.current_stage_is_latexmk = is_latexmk;
                active.parser.set_base_directory_scoped(directory, launch, fixed);
                active.log_directory = LogDirectory::new(project_root, directory, launch, fixed);
            }
        }
    }

    fn receive(&self, output: BuildProcessOutput, id: &BuildID) {
        let (log, parsed, superseded) = {
            let mut state = self.state.lock().unwrap();
            let active = match state.active.as_mut() {
                Some(active) if active.id == *id => active,
                _ => return,
            };
            // Pipes cut chunks at arbitrary bytes: a multi-byte character
            // (Korean in xelatex/lualatex logs) split across two chunks
            // used to show up as U+FFFD twice in the log view.
            let carry = active.log_carry.entry(output.channel).or_default();
            carry.extend_from_slice(&output.bytes);
            let complete = showable_prefix(carry);
            let text = output_text(&carry[..complete]);
            carry.drain(..complete);
            let parsed = active.parser.consume_bytes(&output.bytes, output.channel);
            let superseded = active.parser.take_superseded();
            if !active.no_pages {
                let tail = active.log_tail.entry(output.channel).or_default();
                tail.push_str(&text.to_ascii_lowercase());
                active.no_pages = tail.contains(NO_PAGES);
                let keep = tail.len().saturating_sub(NO_PAGES.len());
                let keep = (keep..=tail.len())
                    .find(|&i| tail.is_char_boundary(i))
                    .unwrap_or(0);
                tail.drain(..keep);
            }
            let mut completed_lines = Vec::new();
            {
                let scan_line = active.output_scan_line.entry(output.channel).or_default();
                scan_line.push_str(&text);
                while let Some(nl) = scan_line.find('\n') {
                    completed_lines.push(scan_line[..nl].trim_end_matches('\r').to_string());
                    scan_line.drain(..=nl);
                }
            }
            for line in completed_lines {
                scan_build_output_line(active, &line);
            }
            let log = (!text.is_empty()).then(|| {
                let log = BuildLogEntry {
                    sequence: state.log_sequence,
                    channel: output.channel,
                    text,
                };
                state.log_sequence += 1;
                log
            });
            (log, parsed, superseded)
        };
        if let Some(log) = log {
            self.emit(BuildEvent::Log(log));
        }
        self.emit_issues(parsed, &superseded, id);
    }

    fn flush_parser(&self, id: &BuildID) {
        let (parsed, superseded, logs) = {
            let mut state = self.state.lock().unwrap();
            let active = match state.active.as_mut() {
                Some(active) if active.id == *id => active,
                _ => return,
            };
            let parsed = active.parser.finish();
            let superseded = active.parser.take_superseded();
            for channel in [
                BuildLogChannel::StandardOutput,
                BuildLogChannel::StandardError,
                BuildLogChannel::System,
            ] {
                if let Some(line) = active.output_scan_line.remove(&channel) {
                    if !line.is_empty() {
                        scan_build_output_line(active, line.trim_end_matches('\r'));
                    }
                }
            }
            active.log_tail.clear();
            // A sequence still incomplete when the process ended is kept in
            // the log as-is (lossily), exactly as before.
            let mut tails: Vec<(BuildLogChannel, String)> = active
                .log_carry
                .drain()
                .filter(|(_, bytes)| !bytes.is_empty())
                .map(|(channel, bytes)| (channel, output_text(&bytes)))
                .collect();
            tails.sort_by_key(|(channel, _)| *channel as u8);
            let logs: Vec<BuildLogEntry> = tails
                .into_iter()
                .map(|(channel, text)| {
                    let log = BuildLogEntry { sequence: state.log_sequence, channel, text };
                    state.log_sequence += 1;
                    log
                })
                .collect();
            (parsed, superseded, logs)
        };
        for log in logs {
            self.emit(BuildEvent::Log(log));
        }
        self.emit_issues(parsed, &superseded, id);
    }

    /// latexmk runs only the tools whose files changed. What the others said is
    /// in the logs of their last run, which describe the same sources (R12M-09).
    fn read_logs_of_skipped_tools(&self, id: &BuildID, target: &BuildTarget, pipeline: &BuildPipeline) {
        let runs = match self.state.lock().unwrap().active.as_mut() {
            Some(active) if active.id == *id && !active.cancellation_requested => {
                std::mem::take(&mut active.latexmk_runs)
            }
            _ => return,
        };
        let command = match pipeline {
            BuildPipeline::Custom(plan) => Some(plan.command.as_str()),
            BuildPipeline::Stages(_) => None,
        };
        for run in runs {
            let auxiliary = auxiliary_directory(command, &[&run.directory, &target.project_root]);
            for log in run.logs_of_skipped_tools(auxiliary) {
                let is_small = std::fs::metadata(&log).is_ok_and(|m| m.is_file() && m.len() <= MAX_BUILD_PDF_BYTES);
                let Some(data) = is_small.then(|| std::fs::read(&log).ok()).flatten() else { continue };
                let records = {
                    let mut state = self.state.lock().unwrap();
                    let Some(active) = state.active.as_mut() else { return };
                    active.parser.set_base_directory(&run.directory, &run.directory);
                    active.parser.read_log_file(&data)
                };
                self.emit_issues(records, &HashSet::new(), id);
            }
        }
    }

    fn emit_issues(&self, records: Vec<BuildIssueRecord>, superseded: &HashSet<u64>, id: &BuildID) {
        for record in records {
            let emit = {
                let mut state = self.state.lock().unwrap();
                match state.active.as_mut() {
                    Some(active) if active.id == *id => {
                        let records = active.issue_keys.entry(IssueKey::from(&record)).or_default();
                        records.insert(record.sequence);
                        let is_new = records.len() == 1;
                        if is_new {
                            active.issues.push(record.clone());
                        }
                        is_new
                    }
                    _ => return,
                }
            };
            if emit {
                self.emit(BuildEvent::Issue(record));
            }
        }
        // An issue the later run reported again stays.
        let issues = {
            let mut state = self.state.lock().unwrap();
            let Some(active) = state.active.as_mut().filter(|active| active.id == *id && !superseded.is_empty()) else { return };
            active.issue_keys.retain(|_, records| {
                records.retain(|sequence| !superseded.contains(sequence));
                !records.is_empty()
            });
            let before = active.issues.len();
            let keys = &active.issue_keys;
            active.issues.retain(|record| keys.contains_key(&IssueKey::from(record)));
            if active.issues.len() == before {
                return;
            }
            active.issues.clone()
        };
        self.emit(BuildEvent::IssuesReplaced(issues));
    }

    fn finish(
        &self,
        id: &BuildID,
        lifecycle: BuildLifecycle,
        disposition: BuildArtifactDisposition,
    ) -> BuildOutcome {
        let (outcome, handler) = {
            let mut state = self.state.lock().unwrap();
            let issues = match state.active.as_ref() {
                Some(active) if active.id == *id => active.issues.clone(),
                _ => Vec::new(),
            };
            let handler = state.active.as_ref().map(|a| Arc::clone(&a.event_handler));
            state.active = None;
            let outcome = BuildOutcome {
                build_id: id.clone(),
                lifecycle,
                issues,
                artifact_disposition: disposition,
            };
            state.most_recent_outcome = Some(outcome.clone());
            (outcome, handler)
        };
        if let Some(handler) = handler {
            let _guard = self.handler_lock.lock().unwrap();
            handler(BuildEvent::Lifecycle(lifecycle));
        }
        outcome
    }

    /// Every event emission funnels through here so `cancel` on another
    /// thread interleaves deterministically, as on the Swift actor.
    fn emit(&self, event: BuildEvent) {
        let handler = {
            self.state
                .lock()
                .unwrap()
                .active
                .as_ref()
                .map(|a| Arc::clone(&a.event_handler))
        };
        if let Some(handler) = handler {
            let _guard = self.handler_lock.lock().unwrap();
            handler(event);
        }
    }

    fn ensure_not_cancelled(&self, id: &BuildID) -> Result<(), BuildOrchestratorError> {
        let state = self.state.lock().unwrap();
        match state.active.as_ref() {
            Some(active) if active.id == *id && !active.cancellation_requested => Ok(()),
            _ => Err(BuildOrchestratorError::Cancelled),
        }
    }

    /// A backup this orchestrator kept is a restore that never finished: the
    /// next build moves it back first, and fails while it cannot. It goes
    /// back only over the build's own file or nothing; when another program
    /// has put something at the output since, the backup moves beside it.
    fn finish_kept_restore(&self, output_url: &Path) -> std::io::Result<()> {
        let backup = kept_pdf_backup(output_url);
        let mut state = self.state.lock().unwrap();
        let Some(&own) = state.kept_backups.get(&backup) else {
            return Ok(());
        };
        let destination = match file_identity(output_url)? {
            Some((current, _)) if Some(current) != own => {
                beside_name(output_url).ok_or_else(|| std::io::Error::other("no free name beside the output"))?
            }
            _ => output_url.to_path_buf(),
        };
        if let Err(error) = std::fs::rename(&backup, destination) {
            if backup.exists() {
                return Err(error);
            }
        }
        state.kept_backups.remove(&backup);
        Ok(())
    }

    /// What a failed or cancelled build leaves at its output (MAC-01,
    /// MAC-04, MAC-22). The build owns the file it found and what
    /// `ownership` adds. A folder, a link or a file another program saved
    /// over the output while the build ran is left as found and never
    /// deleted; the PDF from before the build is kept beside it.
    fn roll_back(
        &self,
        previous: &mut PdfSnapshot,
        output_url: &Path,
        ownership: &OutputOwnership,
    ) -> Result<BuildArtifactDisposition, BuildOrchestratorError> {
        let had_last = self.state.lock().unwrap().last_successful_pdf_path.as_deref() == Some(output_url);
        let disposition = |exists: bool, discarded: bool| {
            if exists || had_last {
                BuildArtifactDisposition::PreservedLastSuccessfulPDF { partial_output_was_discarded: discarded }
            } else {
                BuildArtifactDisposition::NoPDF { partial_output_was_discarded: discarded }
            }
        };
        let current = file_identity(output_url).map_err(|_| BuildOrchestratorError::ArtifactRestorationFailed)?;
        let Some((identity, regular)) = current else {
            if previous.exists() {
                put_back(previous, output_url)?;
            } else if !matches!(ownership, OutputOwnership::None) {
                restore_synctex_companions(previous, output_url)?;
            }
            return Ok(disposition(previous.exists(), previous.exists()));
        };
        if !regular {
            return Err(keep_beside(previous, output_url));
        }
        if unchanged(previous, output_url) && Some(identity) == previous.identity {
            if !matches!(ownership, OutputOwnership::None) {
                restore_synctex_companions(previous, output_url)?;
            }
            return Ok(disposition(previous.exists(), false));
        }
        if !ownership.owns(identity, previous.identity) {
            return Err(keep_beside(previous, output_url));
        }
        if unchanged(previous, output_url) {
            restore_synctex_companions(previous, output_url)?;
            return Ok(disposition(previous.exists(), false));
        }
        put_back(previous, output_url)?;
        Ok(disposition(previous.exists(), true))
    }

    fn restore_for_build(
        &self,
        id: &BuildID,
        previous: &mut PdfSnapshot,
        output_url: &Path,
        ownership: &OutputOwnership,
    ) -> Result<BuildArtifactDisposition, BuildOrchestratorError> {
        match self.roll_back(previous, output_url, ownership) {
            Ok(disposition) => Ok(disposition),
            Err(error) => {
                // The restore failed: the backup may be the only copy left, so
                // it stays, to go back only over what is the build's own now.
                if let Some(backup) = previous.backup.take() {
                    let own = match file_identity(output_url) {
                        Ok(Some((current, true))) if ownership.owns(current, previous.identity) => Some(current),
                        _ => None,
                    };
                    self.state.lock().unwrap().kept_backups.insert(backup, own);
                }
                let lifecycle = BuildLifecycle::Failed {
                    exit_code: None,
                    finished_at_milliseconds: now_milliseconds(),
                };
                let discarded = error == BuildOrchestratorError::ArtifactRestorationFailed;
                let disposition = if previous.exists() {
                    BuildArtifactDisposition::PreservedLastSuccessfulPDF {
                        partial_output_was_discarded: discarded,
                    }
                } else {
                    BuildArtifactDisposition::NoPDF {
                        partial_output_was_discarded: discarded,
                    }
                };
                let _ = self.finish(id, lifecycle, disposition);
                Err(error)
            }
        }
    }
}


fn failure_exit_code(error: &BuildOrchestratorError) -> Option<i32> {
    if let BuildOrchestratorError::ProcessFailed { exit_code, .. } = error {
        Some(*exit_code)
    } else {
        None
    }
}

fn command_plan_for(
    tool: BuildToolStage,
    options: &EngineOptions,
    target: &BuildTarget,
) -> Result<DirectCommandPlan, BuildOrchestratorError> {
    let source = if target.source_path.starts_with('-') {
        format!("./{}", target.source_path)
    } else {
        target.source_path.clone()
    };
    let mut engine_flags: Vec<String> = Vec::new();
    if options.halt_on_error {
        engine_flags.push("-halt-on-error".into());
    }
    if options.shell_escape {
        engine_flags.push("-shell-escape".into());
    }
    // Prevent TeX from wrapping long `file:line:` diagnostics at column 79 (R6-60).
    let tex_env = || {
        let mut overrides = HashMap::new();
        overrides.insert("max_print_line".into(), "10000".into());
        EnvironmentPolicy::Inherit { overrides }
    };
    let plan = match tool {
        BuildToolStage::Xelatex => DirectCommandPlan::new(
            "xelatex",
            [
                vec![
                    "-synctex=1".into(),
                    "-interaction=nonstopmode".into(),
                    "-file-line-error".into(),
                ],
                engine_flags.clone(),
                output_directory_arguments(target),
                vec![source],
            ]
            .concat(),
            WorkingDirectoryPolicy::ProjectRoot,
            tex_env(),
        ),
        BuildToolStage::Pdflatex => DirectCommandPlan::new(
            "pdflatex",
            [
                vec![
                    "-synctex=1".into(),
                    "-interaction=nonstopmode".into(),
                    "-file-line-error".into(),
                ],
                engine_flags.clone(),
                output_directory_arguments(target),
                vec![source],
            ]
            .concat(),
            WorkingDirectoryPolicy::ProjectRoot,
            tex_env(),
        ),
        BuildToolStage::Lualatex => DirectCommandPlan::new(
            "lualatex",
            [
                vec![
                    "-synctex=1".into(),
                    "--interaction=nonstopmode".into(),
                    "--file-line-error".into(),
                ],
                engine_flags.clone(),
                output_directory_arguments(target),
                vec![source],
            ]
            .concat(),
            WorkingDirectoryPolicy::ProjectRoot,
            tex_env(),
        ),
        BuildToolStage::Latexmk
        | BuildToolStage::LatexmkXeLaTeX
        | BuildToolStage::LatexmkLuaLaTeX => {
            let engine = match tool {
                BuildToolStage::LatexmkXeLaTeX => "-pdfxe",
                BuildToolStage::LatexmkLuaLaTeX => "-pdflua",
                _ => "-pdf",
            };
            // latexmk owns bibliography/index dependencies and reruns. -cd
            // keeps relative inputs and output files beside the main source,
            // even when the workspace contains a nested manuscript directory.
            // latexmk passes -latexoption to every *latex run and reads
            // $bibtex from -e; all stay argv words, never shell text. latexmk
            // already picks biber from the document's .bcf.
            let mut latex_flags: Vec<String> = engine_flags.iter().map(|f| format!("-latexoption={f}")).collect();
            if let Some(program) = options
                .bib_program
                .as_deref()
                .filter(|p| *p != "biber" && TeXMagicComments::BIB_PROGRAMS.contains(p))
            {
                latex_flags.extend(["-e".to_string(), format!("$bibtex=q/{program} %O %S/")]);
            }
            DirectCommandPlan::new(
                "latexmk",
                [
                    vec![
                        engine.into(),
                        "-cd".into(),
                        "-synctex=1".into(),
                        "-interaction=nonstopmode".into(),
                        "-file-line-error".into(),
                    ],
                    latex_flags,
                    latexmk_outdir_arguments(target),
                    vec![source],
                ]
                .concat(),
                WorkingDirectoryPolicy::ProjectRoot,
                tex_env(),
            )
        }
        BuildToolStage::Bibtex => DirectCommandPlan::new(
            "bibtex",
            vec![leading_hyphen_safe(job_name_for(target))],
            WorkingDirectoryPolicy::ProjectRoot,
            EnvironmentPolicy::Inherit {
                overrides: HashMap::new(),
            },
        ),
        BuildToolStage::Makeindex => DirectCommandPlan::new(
            "makeindex",
            vec![leading_hyphen_safe(job_name_for(target))],
            WorkingDirectoryPolicy::ProjectRoot,
            EnvironmentPolicy::Inherit {
                overrides: HashMap::new(),
            },
        ),
    };
    plan.map_err(|e| BuildOrchestratorError::ProcessError(format!("{e:?}")))
}

fn leading_hyphen_safe(path: String) -> String {
    if path.starts_with('-') {
        format!("./{path}")
    } else {
        path
    }
}

/// Engines run from the project root, where the build directory is already
/// a usable relative path. Arguments stay relative so the identical plan
/// can execute remotely under a different root.
fn output_directory_arguments(target: &BuildTarget) -> Vec<String> {
    target
        .build_directory_path
        .as_ref()
        .map(|directory| vec![format!("-output-directory={directory}")])
        .unwrap_or_default()
}

/// latexmk's `-cd` changes into the source directory first, so `-outdir`
/// must climb back out: one `../` per source-directory component.
fn latexmk_outdir_arguments(target: &BuildTarget) -> Vec<String> {
    let Some(directory) = &target.build_directory_path else {
        return vec![];
    };
    let depth = target.source_path.matches('/').count();
    vec![format!("-outdir={}{directory}", "../".repeat(depth))]
}

fn job_name_for(target: &BuildTarget) -> String {
    match &target.build_directory_path {
        Some(directory) => {
            let base = target
                .source_path
                .rsplit('/')
                .next()
                .unwrap_or(&target.source_path);
            format!("{directory}/{}", deleting_path_extension(base))
        }
        None => job_name(&target.source_path),
    }
}

fn job_name(source_path: &str) -> String {
    match source_path.rfind('/') {
        Some(slash) => {
            let directory = &source_path[..slash];
            let base = &source_path[slash + 1..];
            format!("{directory}/{}", deleting_path_extension(base))
        }
        None => deleting_path_extension(source_path),
    }
}

fn source_directory_for(target: &BuildTarget) -> Result<PathBuf, BuildOrchestratorError> {
    let source_url = target.url(&target.source_path)?;
    Ok(source_url
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| target.project_root.clone()))
}

/// Creates the build directory and mirrors the source subdirectories a
/// nested \include needs: TeX engines and latexmk 4.83 do not create
/// nested directories inside -output-directory/-outdir, so a chapter aux
/// fails to open without them. Engine stages run from the project root
/// and latexmk's -cd runs from the source directory, so both relative
/// views are mirrored.
fn prepare_build_directory(target: &BuildTarget) -> Result<(), BuildOrchestratorError> {
    let Some(directory) = &target.build_directory_path else {
        return Ok(());
    };
    // The lexical path, checked before target.url resolves it — a
    // symlinked output root must be caught before its resolved
    // destination is used.
    require_unredirected(&target.project_root.join(directory), directory)?;
    let output_url = target.url(directory)?;
    std::fs::create_dir_all(&output_url).map_err(|error| {
        BuildOrchestratorError::ProcessError(format!(
            "unable to create build directory {directory}: {error}"
        ))
    })?;
    // Keep live outputs out of Git, so a Commit that stages everything cannot sweep them in.
    if directory.starts_with(&format!("{}/", BuildTarget::LIVE_DIRECTORY_NAME)) {
        let ignore = target.project_root.join(BuildTarget::LIVE_DIRECTORY_NAME).join(".gitignore");
        // create_new: never replaces a file and never writes through a symlink.
        if let Ok(mut file) = std::fs::OpenOptions::new().write(true).create_new(true).open(&ignore) {
            let _ = std::io::Write::write_all(&mut file, b"*\n");
        }
    }
    mirror_tex_subdirectories(&target.project_root, &output_url)?;
    let source_dir = source_directory_for(target)?;
    if source_dir != target.project_root {
        mirror_tex_subdirectories(&source_dir, &output_url)?;
    }
    Ok(())
}

/// A prepared output path must be exactly where it claims: any symlink
/// below the resolved project root — the output root or a mirrored
/// child — redirects artifacts outside the live output tree or back
/// into the source tree, and is rejected before anything is written.
/// On Windows a folder an earlier build made may be spelled in another
/// letter case than the source now is; that is the same folder (R11W-12).
fn require_unredirected(candidate: &Path, relative_path: &str) -> Result<(), BuildOrchestratorError> {
    let lexical = standardized_path(candidate);
    let resolved = resolving_symlinks_in_path(&lexical);
    #[cfg(windows)]
    let same = resolved.to_string_lossy().to_lowercase() == lexical.to_string_lossy().to_lowercase();
    #[cfg(not(windows))]
    let same = resolved == lexical;
    if !same {
        return Err(BuildOrchestratorError::PathTraversal(
            relative_path.to_string(),
        ));
    }
    Ok(())
}

/// Dependency caches that never hold project TeX sources and are too
/// large to scan on every build.
const PRUNED_SUBDIRECTORY_NAMES: &[&str] = &["node_modules", "__pycache__", "venv"];

/// Mirrors each directory that directly contains .tex files (with its
/// ancestors) and linked folder names so chapter aux paths under the output
/// directory exist. Hidden directories, unreadable child folders, pruned
/// dependency trees, and the output subtree itself are skipped; directory
/// symlinks are never descended into.
fn mirror_tex_subdirectories(root: &Path, output_url: &Path) -> Result<(), BuildOrchestratorError> {
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(_) if dir != root => continue,
            Err(error) => {
                return Err(BuildOrchestratorError::ProcessError(format!(
                    "unable to scan {}: {error}",
                    dir.display()
                )));
            }
        };
        // The first `.tex` file mirrors its folder for all of them.
        let mut mirrored = false;
        for entry in entries {
            let Ok(entry) = entry else {
                continue;
            };
            // DirEntry::file_type does not follow symlinks — a linked
            // directory is never descended into, though its own folder name is
            // mirrored so `\include{linked/chapter}` can write its `.aux`.
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            let path = entry.path();
            if file_type.is_dir() {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                if !name.starts_with('.')
                    && !path.starts_with(output_url)
                    && !PRUNED_SUBDIRECTORY_NAMES.contains(&name.as_ref())
                {
                    stack.push(path);
                }
                continue;
            }
            if file_type.is_symlink() && std::fs::metadata(&path).is_ok_and(|m| m.is_dir()) {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                if !name.starts_with('.')
                    && !path.starts_with(output_url)
                    && !PRUNED_SUBDIRECTORY_NAMES.contains(&name.as_ref())
                {
                    if let Ok(relative) = path.strip_prefix(root) {
                        if !relative.as_os_str().is_empty() {
                            let destination = output_url.join(relative);
                            require_unredirected(&destination, &relative.to_string_lossy())?;
                            std::fs::create_dir_all(&destination).map_err(|error| {
                                BuildOrchestratorError::ProcessError(format!(
                                    "unable to mirror {}: {error}",
                                    relative.display()
                                ))
                            })?;
                        }
                    }
                }
                continue;
            }
            if !path.extension().is_some_and(|e| e.eq_ignore_ascii_case("tex")) || mirrored {
                continue;
            }
            mirrored = true;
            let Some(parent) = path.parent() else { continue };
            let Ok(relative) = parent.strip_prefix(root) else {
                continue;
            };
            if relative.as_os_str().is_empty() {
                continue;
            }
            let destination = output_url.join(relative);
            require_unredirected(&destination, &relative.to_string_lossy())?;
            std::fs::create_dir_all(&destination).map_err(|error| {
                BuildOrchestratorError::ProcessError(format!(
                    "unable to mirror {}: {error}",
                    relative.display()
                ))
            })?;
        }
    }
    Ok(())
}

pub const MAX_BUILD_PDF_BYTES: u64 = 50 * 1024 * 1024;

struct PdfSnapshot {
    bytes: Option<Vec<u8>>,
    kept_on_disk: bool,
    backup: Option<PathBuf>,
    /// The file the build found, which is the one it may write in place.
    identity: Option<FileIdentity>,
    /// Pre-build snapshots of `.synctex.gz` and `.synctex` beside the PDF
    /// so a failed build never leaves its own SyncTeX next to the restored PDF (R6-13).
    synctex_gz: Companion,
    synctex_plain: Companion,
}

impl PdfSnapshot {
    fn exists(&self) -> bool {
        self.bytes.is_some() || self.kept_on_disk
    }

    /// Records the SyncTeX files beside `output`, which only the snapshot
    /// taken before the build needs.
    fn snapshot_synctex(&mut self, output: &Path) {
        self.synctex_gz = read_companion_snapshot(&output.with_extension("synctex.gz"));
        self.synctex_plain = read_companion_snapshot(&output.with_extension("synctex"));
    }
}

/// A SyncTeX file beside the PDF as the build found it.
enum Companion {
    Absent,
    Bytes(Vec<u8>),
    /// There, but too large or unreadable to keep: a rollback leaves it alone.
    NotSnapshotted,
}

impl Drop for PdfSnapshot {
    fn drop(&mut self) {
        if let Some(path) = self.backup.take() {
            let _ = std::fs::remove_file(path);
        }
    }
}

fn read_companion_snapshot(path: &Path) -> Companion {
    let meta = match std::fs::metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Companion::Absent,
        Err(_) => return Companion::NotSnapshotted,
    };
    if !meta.is_file() || meta.len() > MAX_BUILD_PDF_BYTES {
        return Companion::NotSnapshotted;
    }
    match std::fs::read(path) {
        Ok(bytes) => Companion::Bytes(bytes),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Companion::Absent,
        Err(_) => Companion::NotSnapshotted,
    }
}

/// The PDF at `path`, read once. Its SyncTeX companions are not read here:
/// see `PdfSnapshot::snapshot_synctex`.
fn read_build_pdf(path: &Path) -> std::io::Result<PdfSnapshot> {
    let identity = file_identity(path)?.map(|(identity, _)| identity);
    let snapshot = |bytes, kept_on_disk| PdfSnapshot {
        bytes,
        kept_on_disk,
        backup: None,
        identity,
        synctex_gz: Companion::NotSnapshotted,
        synctex_plain: Companion::NotSnapshotted,
    };
    let meta = match std::fs::metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(snapshot(None, false)),
        Err(error) => return Err(error),
    };
    if meta.len() > MAX_BUILD_PDF_BYTES {
        return Ok(snapshot(None, true));
    }
    let data = std::fs::read(path)?;
    if data.len() as u64 > MAX_BUILD_PDF_BYTES {
        return Ok(snapshot(None, true));
    }
    Ok(snapshot(Some(data), false))
}

/// A build that died with its process left its backup behind: remove the ones
/// whose process is gone. A live process's backup is a build in progress.
fn remove_abandoned_kept_pdf_backups(output: &Path) {
    let Some(name) = output.file_name().and_then(|name| name.to_str()) else {
        return;
    };
    // Only this machine's backups: on a shared or synced folder another
    // machine's build may be using its own, and its pid means nothing here.
    // shortcut: one pid space per machine name, so a backup written from another
    // pid namespace here (WSL, Flatpak) looks abandoned; add a namespace tag if both build one project.
    let prefix = format!(".{name}.pitex-restore-{}-", backup_host());
    let parent = output.parent().unwrap_or_else(|| Path::new("."));
    for entry in std::fs::read_dir(parent).into_iter().flatten().flatten() {
        let owner = entry
            .file_name()
            .to_str()
            .and_then(|file| file.strip_prefix(&prefix)?.parse::<u32>().ok());
        if owner.is_some_and(|pid| pid != std::process::id() && process_is_gone(pid)) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

#[cfg(unix)]
fn process_is_gone(pid: u32) -> bool {
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return false;
    };
    pid > 0
        && unsafe { libc::kill(pid, 0) } == -1
        && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
}

#[cfg(windows)]
fn process_is_gone(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_INVALID_PARAMETER};
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    const STILL_ACTIVE: u32 = 259;
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            // No process has this id; any other failure means one does.
            return GetLastError() == ERROR_INVALID_PARAMETER;
        }
        let mut code = STILL_ACTIVE;
        let exited = GetExitCodeProcess(process, &mut code) != 0 && code != STILL_ACTIVE;
        CloseHandle(process);
        exited
    }
}

/// This machine's name, safe inside a file name and the same for the whole run.
fn backup_host() -> &'static str {
    static HOST: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    HOST.get_or_init(|| {
        #[cfg(unix)]
        let raw = {
            let mut buffer = [0u8; 256];
            let named = unsafe { libc::gethostname(buffer.as_mut_ptr().cast(), buffer.len() - 1) } == 0;
            std::ffi::CStr::from_bytes_until_nul(&buffer)
                .ok()
                .filter(|_| named)
                .map(|name| name.to_string_lossy().into_owned())
        };
        #[cfg(windows)]
        let raw = std::env::var("COMPUTERNAME").ok();
        let host: String = raw
            .unwrap_or_default()
            .chars()
            .take(64)
            .map(|c| if c.is_ascii_alphanumeric() || c == '.' || c == '-' { c } else { '_' })
            .collect();
        if host.is_empty() { "host".into() } else { host }
    })
}

/// Where this process keeps its copy of a PDF over the cap during a build:
/// named for the machine and the process that wrote it.
pub fn kept_pdf_backup(path: &Path) -> PathBuf {
    let mut name = std::ffi::OsString::from(".");
    name.push(path.file_name().unwrap_or_default());
    name.push(format!(".pitex-restore-{}-{}", backup_host(), std::process::id()));
    path.with_file_name(name)
}

fn preserve_kept_pdf(path: &Path, snapshot: &mut PdfSnapshot) -> std::io::Result<()> {
    if !snapshot.kept_on_disk {
        return Ok(());
    }
    let backup = kept_pdf_backup(path);
    if let Err(error) = copy_to_new_file(path, &backup) {
        let _ = std::fs::remove_file(&backup);
        return Err(error);
    }
    snapshot.backup = Some(backup);
    Ok(())
}

/// Copies `from` into a fresh file at `to`. Whatever already has that name
/// (a crashed run's leftover, or a link planted in a shared folder) is
/// removed first, never written through: `create_new` refuses a link that
/// reappears in between.
fn copy_to_new_file(from: &Path, to: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(to) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    let mut source = std::fs::File::open(from)?;
    let mut target = std::fs::OpenOptions::new().write(true).create_new(true).open(to)?;
    std::io::copy(&mut source, &mut target)?;
    target.set_permissions(source.metadata()?.permissions())
}

/// Which file at the output after a failed build is the build's own,
/// besides the one it found.
enum OutputOwnership {
    /// No stage process ran (e.g. launch failure / ToolNotFound); this build
    /// could not have created, modified, or replaced any file.
    None,
    /// TeX engines and latexmk rewrite the file they found in place, so
    /// only the found file (or a new file where there was none) is theirs.
    FoundFile,
    /// A configured command (or latexmk with `$aux_dir`) may install its
    /// output by rename: any file written while the stage ran.
    AnyFile,
    /// What the executor renamed into place, and nothing else.
    Placed(BTreeSet<FileIdentity>),
}

impl OutputOwnership {
    fn record_stage_run(
        &mut self,
        placed: Option<BTreeSet<FileIdentity>>,
        local_policy: OutputOwnership,
    ) {
        if let Some(placed) = placed {
            match self {
                Self::Placed(earlier) => earlier.extend(placed),
                _ => *self = Self::Placed(placed),
            }
            return;
        }
        match (&self, local_policy) {
            (Self::Placed(_), _) | (Self::AnyFile, _) => {}
            (_, policy) => *self = policy,
        }
    }

    fn owns(&self, current: FileIdentity, found: Option<FileIdentity>) -> bool {
        match self {
            Self::None => false,
            Self::FoundFile => Some(current) == found || found.is_none(),
            Self::AnyFile => true,
            Self::Placed(placed) => Some(current) == found || placed.contains(&current),
        }
    }
}

fn scan_build_output_line(active: &mut ActiveBuild, line: &str) {
    let trimmed = line.trim();
    if trimmed.ends_with("no output PDF file produced!") {
        active.lost_pdf = true;
    }
    if trimmed.contains("Moving '") || trimmed.contains("Copying '") {
        active.moved_output_pdf = true;
    }
    active.log_directory.read(line);
    if let Some(name) = trimmed
        .strip_prefix("Latexmk: Nothing to do for '")
        .and_then(|rest| rest.strip_suffix("'."))
    {
        // A shell can silently cd to another paper with the same name (R14L-03).
        let scoped = active.log_directory.is_known || Path::new(name).is_absolute();
        active.pending_check = Some(if scoped {
            OutputEvidence::Checked(resolving_symlinks_in_path(&active.log_directory.url(name)))
        } else {
            OutputEvidence::Unscoped
        });
        return;
    }
    if trimmed.starts_with("Latexmk: This is Latexmk")
        || trimmed.starts_with("Latexmk: Changing directory")
        || trimmed.starts_with("Latexmk: Undoing directory")
    {
        active.pending_check = None;
    }
    // Where TeX and latexmk say the PDF is.
    let report = |active: &mut ActiveBuild, name: &str, evidence: OutputEvidence| {
        // XeTeX names its `main.xdv`; the PDF made from it lies beside it.
        let name = name.trim_matches(['"', ' ']);
        if !name.is_empty() {
            let path = Path::new(name).with_extension("pdf").to_string_lossy().into_owned();
            let url = resolving_symlinks_in_path(&active.log_directory.url(&path));
            active.reported_outputs.push((url, evidence));
        }
        active.pending_check = None;
    };
    if let Some((name, _)) = trimmed.strip_prefix("Output written on ").and_then(|rest| rest.rsplit_once(" (")) {
        report(active, name, OutputEvidence::Written);
    } else if let Some((targets, _)) = trimmed
        .strip_prefix("Latexmk: All targets (")
        .and_then(|rest| rest.split_once(") are up-to-date"))
    {
        // `main.pdf`, `aux/main.xdv main.pdf`, or `main.dvi main.ps main.pdf`.
        let (intermediate, name) = targets.split_once(".xdv ").map_or((None, targets), |(xdv, pdf)| (Some(xdv), pdf));
        let name = [".dvi ", ".ps "].iter().fold(name, |name, made| name.split_once(made).map_or(name, |(_, pdf)| pdf));
        let evidence = active.pending_check.take().unwrap_or(OutputEvidence::Written);
        report(active, name, evidence);
        active.latexmk_runs.push(LatexmkRun {
            directory: active.log_directory.current.clone(),
            pdf_path: name.to_string(),
            auxiliary_directory: intermediate.and_then(|xdv| Path::new(xdv).parent()).map(Path::to_path_buf),
            shown_logs: std::mem::take(&mut active.shown_logs),
        });
    }
    // The log of a tool whose output the build shows.
    for (sign, end) in [(TRANSCRIPT, "."), ("The top-level auxiliary file: ", ".aux"), ("INFO - Logfile is '", "'")] {
        if let Some(name) = trimmed.strip_prefix(sign).and_then(|name| name.strip_suffix(end)) {
            let name = last_component(name.trim_matches('"'));
            active.shown_logs.insert(if end == ".aux" { format!("{name}.blg") } else { name.to_string() });
        }
    }
}

fn last_component(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

/// The PDF the build wrote somewhere else than the output, when the one at the
/// output is not its paper (R6-12, R14L-03). A command may also build other
/// documents and find this one up to date (R12M-08).
#[allow(clippy::too_many_arguments)]
fn output_elsewhere(
    reported: &[(PathBuf, OutputEvidence)],
    pending_check: Option<&OutputEvidence>,
    lost_pdf: bool,
    output_url: &Path,
    found: &PdfSnapshot,
    resolved_source: &Path,
    target: &BuildTarget,
    command: Option<&str>,
) -> Option<PathBuf> {
    let output = resolving_symlinks_in_path(output_url);
    let modified = |path: &Path| {
        std::fs::metadata(path)
            .ok()
            .filter(|m| m.is_file())
            .and_then(|m| m.modified().ok())
    };
    let mut elsewhere: Option<PathBuf> = None;
    if let Some(pending) = pending_check {
        if *pending != OutputEvidence::Checked(resolved_source.to_path_buf()) {
            elsewhere = Some(output.clone());
        }
    }
    for (url, evidence) in reported {
        if *url == output
            && (*evidence == OutputEvidence::Written
                || *evidence == OutputEvidence::Checked(resolved_source.to_path_buf()))
        {
            return None;
        }
        if !elsewhere
            .as_ref()
            .is_some_and(|existing| existing.file_name() == output.file_name())
        {
            elsewhere = Some(url.clone());
        }
    }
    let elsewhere = elsewhere?;
    let Some(current) = modified(&output) else {
        return Some(elsewhere);
    };
    // A newer timestamp than another paper's PDF says nothing about whether
    // this one includes the latest edits. An SSH build may not even have
    // fetched the other paper's PDF.
    if lost_pdf || has_newer_source(current, &output, resolved_source, target, command) {
        return Some(elsewhere);
    }
    if elsewhere == output || elsewhere.file_name() != output.file_name() {
        return None;
    }
    let Some(other) = modified(&elsewhere) else {
        return None;
    };
    // Made from the other one, as `cp build/main.pdf main.pdf` does.
    if current > other || (found.bytes.is_some() && std::fs::read(&elsewhere).ok() == found.bytes) {
        return None;
    }
    Some(elsewhere)
}

/// Only exact outputs are exempt. A chapter can have the same stem as the PDF.
/// Tracks active `PWD` line by line over raw OS bytes, maps remote device
/// prefixes into the local mirror, lexically standardizes and resolves paths
/// before subtracting `OUTPUT` from `INPUT`, and consults `auxiliary_directory`
/// (R14L-02).
fn has_newer_source(
    pdf: SystemTime,
    output: &Path,
    source: &Path,
    target: &BuildTarget,
    command: Option<&str>,
) -> bool {
    let is_newer = |path: &Path| {
        std::fs::metadata(path)
            .and_then(|m| m.modified())
            .is_ok_and(|modified| modified > pdf)
    };
    if is_newer(source) {
        return true;
    }
    let local_root = resolving_symlinks_in_path(&target.project_root);
    let local_dir = resolving_symlinks_in_path(source.parent().unwrap_or(&local_root));
    let Some((recorder_path, recorder)) =
        read_recorder_bytes(output, &local_dir, &local_root, target, command)
    else {
        return false;
    };
    let (inputs, mut generated) = parse_recorder_paths(
        &recorder,
        &local_dir,
        &local_root,
        &target.source_path,
        &target.output_pdf_path,
    );
    // BibTeX, makeindex and makeglossaries run separately from TeX, so their
    // outputs appear as `INPUT` without a matching `OUTPUT` in `.fls` (R15L-10).
    // Each writes its log last, so an output newer than its log, or without
    // one, was edited by hand and is a source (R16L-05). A `.blg` never names
    // its `.bbl`; the other logs do (R17L-02).
    for base in [output, recorder_path.as_path()] {
        for (ext, log) in [("bbl", "blg"), ("ind", "ilg"), ("gls", "glg"), ("acr", "alg"), ("nls", "ilg")] {
            let (written, log) = (base.with_extension(ext), base.with_extension(log));
            let time = |path: &Path| std::fs::metadata(path).and_then(|m| m.modified()).ok();
            let by_tool = match ext {
                "bbl" => time(&log) >= time(&written),
                _ => index_tool_wrote(&written, &log),
            };
            if by_tool {
                generated.insert(resolving_symlinks_in_path(&written));
            }
        }
    }
    inputs.difference(&generated).any(|path| is_newer(path))
}

/// Whether makeindex, makeglossaries or nomencl wrote `output` as it is now:
/// its `log`, written last, is at least as new and names it. An index and a
/// nomenclature share one `.ilg`, which tells only about the last of them.
pub fn index_tool_wrote(output: &Path, log: &Path) -> bool {
    let time = |path: &Path| {
        std::fs::symlink_metadata(path)
            .ok()
            .filter(|meta| meta.is_file())
            .and_then(|meta| meta.modified().ok())
    };
    let Some(name) = output.file_name().and_then(|name| name.to_str()) else { return false };
    time(log).is_some_and(|logged| time(output).is_none_or(|written| logged >= written))
        && std::fs::read(log).is_ok_and(|text| log_names(&text, name, ansi_text))
}

/// Whether `log` has `name`, in UTF-8 or in a line `ansi` reads. A line that
/// is UTF-8 is only that: Clean deletes what the log names, so bytes that
/// could mean two names prove nothing.
fn log_names(log: &[u8], name: &str, ansi: impl Fn(&[u8]) -> Option<String>) -> bool {
    log.windows(name.len()).any(|bytes| bytes == name.as_bytes())
        || log
            .split(|&byte| byte == b'\n')
            .filter(|line| std::str::from_utf8(line).is_err())
            .any(|line| ansi(line).is_some_and(|line| line.contains(name)))
}

fn read_recorder_bytes(
    output: &Path,
    local_dir: &Path,
    local_root: &Path,
    target: &BuildTarget,
    command: Option<&str>,
) -> Option<(PathBuf, Vec<u8>)> {
    let default_fls = output.with_extension("fls");
    if let Some(aux) = auxiliary_directory(command, &[local_dir, local_root]) {
        if let Some(file_name) = default_fls.file_name() {
            for base in [local_dir, local_root] {
                let candidate = standardized_path(&base.join(&aux)).join(file_name);
                if let Ok(bytes) = std::fs::read(&candidate) {
                    if !bytes.is_empty() {
                        return Some((candidate, bytes));
                    }
                }
            }
        }
        // With `-auxdir=` / `$aux_dir`, a `.fls` beside the PDF is a leftover
        // unless a live build directory (`-outdir`) may have placed it there.
        if target.build_directory_path.is_none() {
            return None;
        }
    }
    let bytes = std::fs::read(&default_fls).ok()?;
    (!bytes.is_empty()).then_some((default_fls, bytes))
}

fn raw_bytes_to_path(raw: &[u8]) -> PathBuf {
    #[cfg(unix)]
    {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;
        PathBuf::from(OsStr::from_bytes(raw))
    }
    #[cfg(not(unix))]
    {
        PathBuf::from(String::from_utf8_lossy(raw).as_ref())
    }
}

fn is_rooted_recorder_path(raw: &[u8], path: &Path) -> bool {
    path.is_absolute() || path.has_root() || raw.starts_with(b"/")
}

/// For a nested main (`papers/main.tex`), widen a remote device `PWD` like
/// `/srv/proj/papers` to `(/srv/proj, <local_root>)` so absolute sibling inputs
/// (`/srv/proj/shared/macros.tex`) map into the local mirror.
fn widen_device_mapping(
    device_pwd: &Path,
    local_dir: &Path,
    local_root: &Path,
) -> Option<(PathBuf, PathBuf)> {
    let suffix = strip_project_prefix(local_dir, local_root)?;
    let suffix_comps: Vec<_> = suffix.components().collect();
    if suffix_comps.is_empty() {
        return None;
    }
    let pwd_comps: Vec<_> = device_pwd.components().collect();
    if pwd_comps.len() <= suffix_comps.len() {
        return None;
    }
    let split = pwd_comps.len() - suffix_comps.len();
    let tail_matches = pwd_comps[split..]
        .iter()
        .zip(suffix_comps.iter())
        .all(|(a, b)| a.as_os_str() == b.as_os_str());
    let prefix_has_normal = pwd_comps[..split]
        .iter()
        .any(|c| matches!(c, Component::Normal(_)));
    if !tail_matches || !prefix_has_normal {
        return None;
    }
    let mut device_root = PathBuf::new();
    for comp in &pwd_comps[..split] {
        device_root.push(comp.as_os_str());
    }
    Some((device_root, local_root.to_path_buf()))
}

fn block_targets_from_root(lines: &[&[u8]], source_path: &str, output_pdf_path: &str) -> bool {
    let source_std = standardized_path(Path::new(source_path));
    let output_std = standardized_path(Path::new(output_pdf_path));
    for line in lines {
        if line.starts_with(b"PWD ") {
            break;
        }
        let raw = line
            .strip_prefix(b"INPUT ")
            .or_else(|| line.strip_prefix(b"OUTPUT "));
        if let Some(raw) = raw {
            let p = raw_bytes_to_path(raw);
            if !is_rooted_recorder_path(raw, &p) {
                let std_rel = standardized_path(&p);
                if std_rel == source_std || std_rel == output_std {
                    return true;
                }
            }
        }
    }
    false
}

fn parse_recorder_paths(
    recorder: &[u8],
    local_dir: &Path,
    local_root: &Path,
    source_path: &str,
    output_pdf_path: &str,
) -> (HashSet<PathBuf>, HashSet<PathBuf>) {
    let lines: Vec<&[u8]> = recorder
        .split(|&b| b == b'\n')
        .map(|line| line.strip_suffix(b"\r").unwrap_or(line))
        .collect();
    let mut directory = local_dir.to_path_buf();
    let mut mapping: Option<(PathBuf, PathBuf)> = None;
    let mut inputs = HashSet::new();
    let mut generated = HashSet::new();

    let resolve = |raw: &[u8], directory: &Path, mapping: Option<&(PathBuf, PathBuf)>| -> PathBuf {
        let raw_path = raw_bytes_to_path(raw);
        let resolved = if is_rooted_recorder_path(raw, &raw_path) {
            let std_abs = standardized_path(&raw_path);
            if let Some((device, mirror)) = mapping {
                if let Ok(rel) = std_abs.strip_prefix(device) {
                    standardized_path(&mirror.join(rel))
                } else {
                    std_abs
                }
            } else {
                std_abs
            }
        } else {
            standardized_path(&directory.join(&raw_path))
        };
        resolving_symlinks_in_path(&resolved)
    };

    for (idx, line) in lines.iter().enumerate() {
        if let Some(pwd_bytes) = line.strip_prefix(b"PWD ") {
            let std_pwd = standardized_path(&raw_bytes_to_path(pwd_bytes));
            let local_pwd = if std_pwd.is_absolute() && std_pwd.is_dir() {
                let resolved = resolving_symlinks_in_path(&std_pwd);
                strip_project_prefix(&resolved, local_root).map(|_| resolved)
            } else if std_pwd.is_absolute()
                && strip_project_prefix(&std_pwd, local_root).is_some()
            {
                Some(std_pwd.clone())
            } else {
                None
            };
            if let Some(resolved_pwd) = local_pwd {
                directory = resolved_pwd.clone();
                mapping = (std_pwd != resolved_pwd).then_some((std_pwd, resolved_pwd));
            } else if let Some((device_root, mirror_root)) =
                widen_device_mapping(&std_pwd, local_dir, local_root)
            {
                directory = local_dir.to_path_buf();
                mapping = Some((device_root, mirror_root));
            } else if local_dir != local_root
                && block_targets_from_root(&lines[idx + 1..], source_path, output_pdf_path)
            {
                directory = local_root.to_path_buf();
                mapping = Some((std_pwd, local_root.to_path_buf()));
            } else {
                directory = local_dir.to_path_buf();
                mapping = Some((std_pwd, local_dir.to_path_buf()));
            }
        } else if let Some(raw) = line.strip_prefix(b"INPUT ") {
            inputs.insert(resolve(raw, &directory, mapping.as_ref()));
        } else if let Some(raw) = line.strip_prefix(b"OUTPUT ") {
            generated.insert(resolve(raw, &directory, mapping.as_ref()));
        }
    }
    (inputs, generated)
}

/// A document latexmk finished: it prints `All targets (main.pdf) are
/// up-to-date` after it built one, and after it found nothing to do. Port of
/// `LatexmkRun` in `BuildOrchestrator.swift`.
struct LatexmkRun {
    directory: PathBuf,
    pdf_path: String,
    /// Where XeLaTeX's `.xdv` is, which is with the logs.
    auxiliary_directory: Option<PathBuf>,
    /// The names of the logs whose tools ran in this build.
    shown_logs: HashSet<String>,
}

/// TeX toolchain executables that cannot change the parent shell's cwd
/// (ported from `BuildOrchestrator.swift` for R15L-08).
const FIXED_WORKING_DIRECTORY_TOOLS: &[&str] = &[
    "latexmk",
    "pdflatex", "xelatex", "lualatex", "latex",
    "pdftex", "xetex", "luatex", "tex",
    "platex", "uplatex", "ptex", "uptex", "dvilualatex", "tectonic",
    "bibtex", "bibtex8", "bibtexu", "pbibtex", "upbibtex", "biber",
    "makeindex", "mendex", "upmendex", "xindex",
    "makeglossaries", "makeglossaries-lite",
    "dvips", "dvipdfmx", "ps2pdf",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ShellCommandSyntax {
    Posix,
    WindowsCmd,
    WindowsPowerShell,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CommandSeparator {
    And,
    Semicolon,
}

fn shell_command_syntax(shell_executable: &str) -> ShellCommandSyntax {
    let program = parse_windows_shell(shell_executable)
        .map(|(program, _)| program)
        .unwrap_or_else(|| shell_executable.trim().to_string());
    let name = program
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let stem = name
        .strip_suffix(".exe")
        .or_else(|| name.strip_suffix(".cmd"))
        .or_else(|| name.strip_suffix(".bat"))
        .or_else(|| name.strip_suffix(".com"))
        .unwrap_or(&name);
    if stem == "cmd" {
        ShellCommandSyntax::WindowsCmd
    } else if stem == "powershell"
        || stem == "pwsh"
        || name.starts_with("powershell")
        || name.starts_with("pwsh")
    {
        ShellCommandSyntax::WindowsPowerShell
    } else {
        ShellCommandSyntax::Posix
    }
}

/// Tokenize a single-line simple command chain separated only by `&&` or `;`,
/// rejecting shell metacharacters outside quotes and expansions inside double
/// quotes. Admits literal `\` path separators only when the selected shell uses
/// Windows syntax (R14L-03, R14M-16, R15L-08, R15W-24).
fn tokenize_simple_chain(
    command: &str,
    syntax: ShellCommandSyntax,
) -> Option<Vec<(Vec<String>, Option<CommandSeparator>)>> {
    let windows_paths = matches!(
        syntax,
        ShellCommandSyntax::WindowsCmd | ShellCommandSyntax::WindowsPowerShell
    );
    let mut commands: Vec<(Vec<String>, Option<CommandSeparator>)> = Vec::new();
    let mut chars = command.chars().peekable();
    loop {
        while matches!(chars.peek(), Some(' ' | '\t')) {
            chars.next();
        }
        if chars.peek().is_none() {
            break;
        }
        let mut words: Vec<String> = Vec::new();
        let mut separator: Option<CommandSeparator> = None;
        while let Some(&c) = chars.peek() {
            match c {
                ' ' | '\t' => {
                    chars.next();
                }
                '\n' | '\r' | '\0' => return None,
                ';' => {
                    if syntax == ShellCommandSyntax::WindowsCmd {
                        return None;
                    }
                    chars.next();
                    if chars.peek() == Some(&';') {
                        return None;
                    }
                    separator = Some(CommandSeparator::Semicolon);
                    break;
                }
                '&' => {
                    chars.next();
                    if chars.next() != Some('&') || chars.peek() == Some(&'&') {
                        return None;
                    }
                    separator = Some(CommandSeparator::And);
                    break;
                }
                _ => {
                    let mut word = String::new();
                    let mut had_piece = false;
                    while let Some(&ch) = chars.peek() {
                        match ch {
                            ' ' | '\t' | '&' | ';' => break,
                            '\n' | '\r' | '\0' => return None,
                            '\'' => {
                                if syntax == ShellCommandSyntax::WindowsCmd {
                                    return None;
                                }
                                chars.next();
                                let mut closed = false;
                                for q in chars.by_ref() {
                                    if q == '\'' {
                                        closed = true;
                                        break;
                                    }
                                    if matches!(q, '\n' | '\r' | '\0') {
                                        return None;
                                    }
                                    word.push(q);
                                }
                                if !closed {
                                    return None;
                                }
                                had_piece = true;
                            }
                            '"' => {
                                chars.next();
                                let mut closed = false;
                                while let Some(q) = chars.next() {
                                    if q == '"' {
                                        closed = true;
                                        break;
                                    }
                                    if matches!(q, '$' | '`' | '!' | '\n' | '\r' | '\0') {
                                        return None;
                                    }
                                    if syntax == ShellCommandSyntax::WindowsCmd && q == '%' {
                                        return None;
                                    }
                                    if q == '\\' {
                                        if !windows_paths
                                            || matches!(chars.peek(), None | Some('"' | '\\'))
                                        {
                                            return None;
                                        }
                                    }
                                    word.push(q);
                                }
                                if !closed {
                                    return None;
                                }
                                had_piece = true;
                            }
                            '\\' => {
                                if !windows_paths {
                                    return None;
                                }
                                chars.next();
                                word.push('\\');
                                had_piece = true;
                            }
                            '|' | '<' | '>' | '(' | ')' | '`' | '$' | '*' | '?' | '[' | ']'
                            | '{' | '}' | '#' | '!' | '~' | '^' | '%' => return None,
                            other if other.is_control() => return None,
                            other => {
                                chars.next();
                                word.push(other);
                                had_piece = true;
                            }
                        }
                    }
                    if !had_piece {
                        return None;
                    }
                    words.push(word);
                }
            }
        }
        if words.is_empty() {
            return None;
        }
        commands.push((words, separator));
        if separator.is_none() {
            break;
        }
    }
    if commands.is_empty() || commands.last().is_some_and(|(_, sep)| sep.is_some()) {
        return None;
    }
    Some(commands)
}

fn is_forbidden_latexmk_arg(arg: &str) -> bool {
    let Some(opt) = arg.strip_prefix("--").or_else(|| arg.strip_prefix('-')) else {
        return false;
    };
    opt == "e"
        || opt.starts_with("e=")
        || opt == "usepretex"
        || opt.starts_with("usepretex=")
}

fn is_windows_drive_absolute(path: &str) -> bool {
    let bytes = path.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/')
}

fn known_fixed_tool(words: &[String], syntax: ShellCommandSyntax) -> Option<&'static str> {
    let first = words.first()?;
    if first.is_empty() || first.starts_with('-') || first.contains('=') {
        return None;
    }
    let windows_paths = matches!(
        syntax,
        ShellCommandSyntax::WindowsCmd | ShellCommandSyntax::WindowsPowerShell
    );
    if windows_paths {
        if (first.contains('/') || first.contains('\\')) && !is_windows_drive_absolute(first) {
            return None;
        }
    } else if first.contains('\\') || (first.contains('/') && !first.starts_with('/')) {
        return None;
    }
    let base = first.rsplit(['/', '\\']).next().unwrap_or(first);
    let lower = base.to_ascii_lowercase();
    let stripped = lower.strip_suffix(".exe").unwrap_or(&lower);
    let tool = FIXED_WORKING_DIRECTORY_TOOLS
        .iter()
        .copied()
        .find(|&candidate| {
            if windows_paths {
                stripped == candidate
            } else {
                base == candidate
                    || base
                        .len()
                        .checked_sub(4)
                        .is_some_and(|n| {
                            base.is_char_boundary(n)
                                && &base[..n] == candidate
                                && base[n..].eq_ignore_ascii_case(".exe")
                        })
            }
        })?;
    if tool == "latexmk" && words[1..].iter().any(|arg| is_forbidden_latexmk_arg(arg)) {
        return None;
    }
    Some(tool)
}

impl LatexmkRun {
    /// A simple invocation or `&&`/`;` chain of TeX/BibTeX/Biber/makeindex/
    /// latexmk commands (or a single `cd <dir> && latexmk ...`) has a known
    /// working directory. Do not guess the cwd of arbitrary shell code
    /// (R14L-03, R14M-16, R15L-08, R15W-24).
    fn working_directory(command: &str, shell_executable: &str, launch: &Path) -> Option<PathBuf> {
        let syntax = shell_command_syntax(shell_executable);
        let commands = tokenize_simple_chain(command, syntax)?;
        if commands.len() == 2
            && commands[0].1 == Some(CommandSeparator::And)
            && commands[0].0.len() == 2
            && commands[0].0[0] == "cd"
            && known_fixed_tool(&commands[1].0, syntax) == Some("latexmk")
        {
            let dir = &commands[0].0[1];
            let invalid_win_flag = matches!(
                syntax,
                ShellCommandSyntax::WindowsCmd | ShellCommandSyntax::WindowsPowerShell
            ) && dir.starts_with('/');
            if dir.is_empty() || dir.starts_with('-') || invalid_win_flag {
                return None;
            }
            return Some(standardized_path(&launch.join(dir)));
        }
        if commands
            .iter()
            .all(|(words, _)| known_fixed_tool(words, syntax).is_some())
        {
            return Some(standardized_path(launch));
        }
        None
    }
    /// The logs of the tools latexmk did not run, as its database names them.
    /// None when the database is one of other sources: a leftover beside the
    /// PDF, or a copy the SSH device did not refresh.
    fn logs_of_skipped_tools(&self, configured: Option<PathBuf>) -> Vec<PathBuf> {
        let pdf = Path::new(&self.pdf_path);
        let folder = self.auxiliary_directory.clone().or(configured).or_else(|| pdf.parent().map(Path::to_path_buf)).unwrap_or_default();
        let name = Path::new(pdf.file_name().unwrap_or_default()).with_extension("fdb_latexmk");
        let Ok(database) = std::fs::read(self.directory.join(folder).join(name)) else { return vec![] };
        let mut logs: Vec<PathBuf> = Vec::new();
        for line in String::from_utf8_lossy(&database).lines().filter(|line| line.starts_with("  \"")) {
            // `  "ch/a.tex" <time> <size> <md5> "<rule that makes it>"`, or `  "main.log"` alone for a file a rule made.
            let parts: Vec<&str> = line.split('"').collect();
            let path = parts.get(1).copied().unwrap_or_default();
            if parts.len() == 3 {
                if (path.ends_with(".log") || path.ends_with(".blg")) && !self.shown_logs.contains(last_component(path)) {
                    logs.push(self.directory.join(path));
                }
            } else if parts.get(3) == Some(&"") && Path::new(path).is_relative() {
                let size = parts[2].split_whitespace().nth(1).and_then(|size| size.parse::<u64>().ok());
                let found = std::fs::metadata(self.directory.join(path)).ok().map(|m| m.len());
                if size.is_some() && found.is_some() && size != found {
                    return vec![];
                }
            }
        }
        // BibTeX and biber ran before the last LaTeX run.
        logs.sort_by_key(|log| log.extension().is_some_and(|extension| extension == "log"));
        logs
    }
}

/// The folder `command`, a latexmk settings file in `directories` or one of
/// the user's own keeps the auxiliary files in; None when none sets one.
fn auxiliary_directory(command: Option<&str>, directories: &[&Path]) -> Option<PathBuf> {
    for option in ["-auxdir=", "-aux-directory="] {
        if let Some((_, value)) = command.and_then(|command| command.split_once(option)) {
            let quote = value.chars().next().filter(|c| matches!(c, '"' | '\''));
            let value = match quote {
                Some(quote) => value[1..].split(quote).next(),
                None => value.split_whitespace().next(),
            };
            return value.filter(|v| !v.is_empty()).map(PathBuf::from);
        }
    }
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(PathBuf::from);
    let config = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).or_else(|| Some(home.as_ref()?.join(".config")));
    let own = home.into_iter().chain(config.map(|config| config.join("latexmk")));
    let settings = directories.iter().map(|dir| dir.to_path_buf()).chain(own).flat_map(|dir| [".latexmkrc", "latexmkrc"].map(|name| dir.join(name)));
    settings.filter_map(|file| std::fs::read(file).ok()).find_map(|content| {
        String::from_utf8_lossy(&content).lines().find_map(|line| {
            let (_, rest) = line.split('#').next()?.split_once("$aux_dir")?;
            let after_eq = rest.trim_start_matches([' ', '\t']).strip_prefix('=')?;
            if after_eq.starts_with(['=', '~', '>']) {
                return None;
            }
            let value = after_eq
                .split(';')
                .next()?
                .trim_matches([' ', '\t', '\'', '"']);
            (!value.is_empty()).then(|| PathBuf::from(value))
        })
    })
}

fn latexmkrc_uses_aux_dir(project_root: &Path, source_dir: &Path) -> bool {
    auxiliary_directory(None, &[project_root, source_dir]).is_some()
}

fn restore_synctex_companions(
    previous: &PdfSnapshot,
    output: &Path,
) -> Result<(), BuildOrchestratorError> {
    for (ext, snapshot) in [
        ("synctex.gz", &previous.synctex_gz),
        ("synctex", &previous.synctex_plain),
    ] {
        let companion = output.with_extension(ext);
        match snapshot {
            Companion::Bytes(bytes) => {
                if std::fs::read(&companion).ok().as_deref() != Some(bytes) {
                    let _ = atomic_write(&companion, bytes);
                }
            }
            Companion::Absent => {
                let _ = std::fs::remove_file(&companion);
            }
            Companion::NotSnapshotted => {}
        }
    }
    Ok(())
}

/// Puts the PDF from before the build back over the build's own file, by
/// rename, atomic write or unlink only, and restores its SyncTeX companions.
/// shortcut: the identity check just before is not atomic with the rename;
/// a save that lands in between is replaced. Use renameat2(RENAME_EXCHANGE)
/// and check what was swapped out if that ever matters.
fn put_back(previous: &mut PdfSnapshot, output: &Path) -> Result<(), BuildOrchestratorError> {
    let restored = if previous.kept_on_disk {
        match &previous.backup {
            Some(backup) => std::fs::rename(backup, output).map(|()| previous.backup = None),
            None => Err(std::io::Error::other("missing pdf backup")),
        }
    } else if let Some(bytes) = previous.bytes.as_deref() {
        atomic_write(output, bytes)
    } else {
        // remove_file never removes a folder that appeared meanwhile.
        match std::fs::remove_file(output) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            other => other,
        }
    };
    restored.map_err(|_| BuildOrchestratorError::ArtifactRestorationFailed)?;
    restore_synctex_companions(previous, output)
}

/// The conflict: the output now holds something this build did not write.
/// The PDF from before the build moves to a new name beside it.
fn keep_beside(previous: &mut PdfSnapshot, output: &Path) -> BuildOrchestratorError {
    let path = output.file_name().unwrap_or_default().to_string_lossy().into_owned();
    if !previous.exists() {
        return BuildOrchestratorError::OutputReplacedDuringBuild { path, kept_as: None };
    }
    let Some(copy) = beside_name(output) else {
        return BuildOrchestratorError::ArtifactRestorationFailed;
    };
    let moved = match (&previous.backup, previous.bytes.as_deref()) {
        (Some(backup), _) => std::fs::rename(backup, &copy),
        (None, Some(bytes)) => std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&copy)
            .and_then(|mut file| std::io::Write::write_all(&mut file, bytes)),
        (None, None) => Err(std::io::Error::other("missing pdf backup")),
    };
    // shortcut: when the move fails the hidden backup stays only until this
    // output's next build; a rename inside one folder failing is not expected.
    previous.backup = None;
    match moved {
        Ok(()) => BuildOrchestratorError::OutputReplacedDuringBuild {
            path,
            kept_as: Some(copy.file_name().unwrap_or_default().to_string_lossy().into_owned()),
        },
        Err(_) => BuildOrchestratorError::ArtifactRestorationFailed,
    }
}

/// The first free `<stem> (before failed build[ N]).<ext>` beside `output`.
fn beside_name(output: &Path) -> Option<PathBuf> {
    let stem = output.file_stem().unwrap_or_default().to_string_lossy().into_owned();
    let extension = output.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    (1..=99)
        .map(|n| {
            let number = if n == 1 { String::new() } else { format!(" {n}") };
            output.with_file_name(format!("{stem} (before failed build{number}){extension}"))
        })
        .find(|candidate| std::fs::symlink_metadata(candidate).is_err())
}

/// Whether the output still holds what the build found: the same bytes, or
/// still nothing. A PDF over the cap is compared with its backup in bounded
/// chunks, since size and date survive an in-place rewrite (MAC-22).
fn unchanged(previous: &PdfSnapshot, output: &Path) -> bool {
    if let Some(bytes) = previous.bytes.as_deref() {
        return read_build_pdf(output).is_ok_and(|current| current.bytes.as_deref() == Some(bytes));
    }
    unchanged_without_bytes(previous, output)
}

/// `unchanged` for a previous PDF that was not held in memory.
fn unchanged_without_bytes(previous: &PdfSnapshot, output: &Path) -> bool {
    let Some(backup) = &previous.backup else {
        return !previous.kept_on_disk && std::fs::symlink_metadata(output).is_err();
    };
    let (Ok(original), Ok(current)) = (std::fs::File::open(backup), std::fs::File::open(output)) else {
        return false;
    };
    let (mut original, mut current) = (std::io::BufReader::with_capacity(1 << 20, original), std::io::BufReader::with_capacity(1 << 20, current));
    loop {
        let (Ok(left), Ok(right)) = (std::io::BufRead::fill_buf(&mut original), std::io::BufRead::fill_buf(&mut current)) else {
            return false;
        };
        let length = left.len().min(right.len());
        if length == 0 {
            return left.is_empty() && right.is_empty();
        }
        if left[..length] != right[..length] {
            return false;
        }
        std::io::BufRead::consume(&mut original, length);
        std::io::BufRead::consume(&mut current, length);
    }
}

// ===========================================================================
// StreamingBuildExecutor (Mac/Sources/Features/BuildSupport.swift)
// ===========================================================================

/// Streams build output through the portable POSIX ProcessRunner so the log
/// updates live and cancellation terminates the whole spawned process group.
pub struct StreamingBuildExecutor {
    runner: ProcessRunner,
    running: Mutex<HashMap<String, CancellationToken>>,
}

impl Default for StreamingBuildExecutor {
    fn default() -> Self {
        Self::new(ProcessRunner::default())
    }
}

impl StreamingBuildExecutor {
    pub fn new(runner: ProcessRunner) -> Self {
        Self {
            runner,
            running: Mutex::new(HashMap::new()),
        }
    }

    /// App launches do not load shell profiles. Include the standard TeX Live
    /// locations for both the engine and subprocesses such as bibtex —
    /// the Linux counterpart of `/Library/TeX/texbin`.
    ///
    /// The macOS build additionally extracts a native Biber slice into an
    /// app-owned cache because MacTeX's universal launchers invoke a removed
    /// `lipo` option. Linux biber binaries are already native, so the PATH
    /// augmentation below is the complete counterpart here.
    fn build_environment(policy: &EnvironmentPolicy) -> EnvironmentPolicy {
        let EnvironmentPolicy::Inherit { overrides } = policy else {
            return policy.clone();
        };
        EnvironmentPolicy::Inherit { overrides: augmented_environment(overrides) }
    }
}

/// Shared build-environment augmentation, extracted from
/// `StreamingBuildExecutor::build_environment`: PATH gains the TeX Live bin
/// directories (Linux counterpart of `/Library/TeX/texbin`) and
/// `/usr/local/bin` on unix, preserving whatever PATH the caller or process
/// supplies. Used by real builds and by the exact equation preview so both
/// resolve the same TeX engines — never duplicate this discovery.
pub fn augmented_environment(overrides: &HashMap<String, String>) -> HashMap<String, String> {
    let mut overrides = overrides.clone();
    let path = overrides
        .get("PATH")
        .cloned()
        .or_else(|| std::env::var("PATH").ok())
        .unwrap_or_else(|| default_path_fallback().to_string());
    let mut extra: Vec<String> = texlive_bin_dirs()
        .iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect();
    if cfg!(unix) {
        extra.push("/usr/local/bin".to_string());
    }
    if extra.is_empty() {
        overrides.insert("PATH".to_string(), path);
    } else {
        let separator = if cfg!(windows) { ";" } else { ":" };
        overrides.insert(
            "PATH".to_string(),
            format!("{path}{}{}", separator, extra.join(separator)),
        );
    }
    overrides
}

/// PATH used when the environment carries none at all.
fn default_path_fallback() -> &'static str {
    if cfg!(windows) {
        ""
    } else {
        "/usr/bin:/bin:/usr/sbin:/sbin"
    }
}

/// Upstream TeX Live installs under `/usr/local/texlive/<year>/bin/<arch>-linux`
/// (the distro package lands in `/usr/bin` directly). Newest year first.
#[cfg(unix)]
pub fn texlive_bin_dirs() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::fs::read_dir("/usr/local/texlive")
        .map(|entries| {
            entries
                .flatten()
                .map(|e| e.path().join("bin"))
                .flat_map(|bin| {
                    std::fs::read_dir(&bin)
                        .map(|arches| {
                            arches
                                .flatten()
                                .map(|a| a.path())
                                .filter(|p| {
                                    p.is_dir()
                                        && p.file_name()
                                            .map(|n| n.to_string_lossy().ends_with("-linux"))
                                            .unwrap_or(false)
                                })
                                .collect::<Vec<_>>()
                        })
                        .unwrap_or_default()
                })
                .collect()
        })
        .unwrap_or_default();
    dirs.sort();
    dirs.reverse();
    dirs
}

/// Windows counterpart — TeX Live installs under `C:\texlive\<year>\bin`
/// (`windows` on 2023+, `win32` before); MiKTeX lands under Program Files
/// or the per-user `%LOCALAPPDATA%\Programs` prefix. Newest TeX Live year
/// first, MiKTeX after.
#[cfg(windows)]
pub fn texlive_bin_dirs() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    let mut years: Vec<PathBuf> = std::fs::read_dir("C:/texlive")
        .map(|entries| entries.flatten().map(|e| e.path()).collect())
        .unwrap_or_default();
    years.sort_by(|a, b| b.cmp(a));
    for year in years {
        for arch in ["windows", "win32"] {
            let candidate = year.join("bin").join(arch);
            if candidate.is_dir() {
                dirs.push(candidate);
            }
        }
    }
    for candidate in [
        PathBuf::from("C:/Program Files/MiKTeX/miktex/bin/x64"),
        std::env::var("LOCALAPPDATA")
            .map(|d| PathBuf::from(d).join("Programs/MiKTeX/miktex/bin/x64"))
            .unwrap_or_default(),
    ] {
        if candidate.is_dir() {
            dirs.push(candidate);
        }
    }
    dirs
}

impl BuildProcessExecuting for StreamingBuildExecutor {
    fn execute(
        &self,
        request: &BuildProcessRequest,
        output: &mut (dyn FnMut(BuildProcessOutput) + Send),
    ) -> Result<BuildProcessResult, BuildProcessExecutorError> {
        let token = CancellationToken::new();
        self.running
            .lock()
            .unwrap()
            .insert(request.build_id.raw_value.clone(), token.clone());
        let output = Mutex::new(output);
        let handler = |chunk: ProcessOutputChunk| {
            (output.lock().unwrap())(BuildProcessOutput {
                channel: match chunk.channel {
                    ProcessOutputChannel::StandardOutput => BuildLogChannel::StandardOutput,
                    ProcessOutputChannel::StandardError => BuildLogChannel::StandardError,
                },
                bytes: chunk.bytes,
            });
        };
        let result = match &request.command {
            BuildProcessCommand::Direct(plan) => self.runner.run(
                &DirectCommandPlan {
                    environment: Self::build_environment(&plan.environment),
                    ..plan.clone()
                },
                &request.project_root,
                Some(&request.source_directory),
                None,
                Some(&token),
                Some(&handler),
            ),
            BuildProcessCommand::LoginShell(plan) => self.runner.run_login_shell(
                &LoginShellCommandPlan {
                    environment: Self::build_environment(&plan.environment),
                    ..plan.clone()
                },
                &request.project_root,
                Some(&request.source_directory),
                None,
                Some(&token),
                Some(&handler),
            ),
        };
        self.running
            .lock()
            .unwrap()
            .remove(&request.build_id.raw_value);
        let result = result.map_err(|e| BuildProcessExecutorError::LaunchFailed(format!("{e}")))?;
        Ok(BuildProcessResult::exited(match result.termination {
            ProcessTermination::Exited { code } => code,
            ProcessTermination::Signaled { signal } => 128 + signal,
        }))
    }

    fn cancel(&self, build_id: &BuildID) {
        if let Some(token) = self.running.lock().unwrap().get(&build_id.raw_value) {
            token.cancel();
        }
    }
}

#[cfg(test)]
mod windows_command_tests {
    use super::*;

    #[test]
    fn a_line_tex_wrapped_inside_a_character_is_still_utf8() {
        let line = "가나다라".as_bytes();
        for (from, to) in [(0, 10), (1, 12), (2, 11)] {
            assert!(is_wrapped_utf8(&[&line[from..to], b"\r\n"].concat()), "{from}..{to}");
        }
        // The same word in code page 949, and one cut to nothing else.
        assert!(!is_wrapped_utf8(b"\xb0\xa1\xb3\xaa\xb4\xd9\xb6\xf3\n"));
        assert!(!is_wrapped_utf8(b"\xb0\xa1\n") && !is_wrapped_utf8(b"'x'\xc0\xba\n"));
    }

    /// R11W-14: what `cmd.exe` prints on a Korean Windows.
    #[cfg(windows)]
    #[test]
    fn console_output_is_read_in_its_code_page() {
        let korean = b"'latexmkk'\xc0\xba(\xb4\xc2) \xb3\xbb\xba\xce \xb6\xc7\xb4\xc2 \xbf\xdc\xba\xce \xb8\xed\xb7\xc9\r\n";
        assert_eq!(code_page_text(korean, 949), "'latexmkk'은(는) 내부 또는 외부 명령\r\n");
    }

    /// Stands in for a code page: "é" and "논문" as CP1252 and CP949 write
    /// them, and "홍", whose CP949 bytes are also UTF-8.
    fn table(entries: &'static [(&'static [u8], &'static str)]) -> impl Fn(&[u8]) -> Option<String> {
        move |bytes| {
            let mut text = String::new();
            let mut rest = bytes;
            while let Some(&first) = rest.first() {
                let (code, read) = match entries.iter().find(|(code, _)| rest.starts_with(code)) {
                    Some((code, read)) => (code.len(), read.to_string()),
                    None if first.is_ascii() => (1, (first as char).to_string()),
                    None => return None,
                };
                text.push_str(&read);
                rest = &rest[code..];
            }
            Some(text)
        }
    }
    const CP949: &[(&[u8], &str)] = &[(b"\xb3\xed", "논"), (b"\xb9\xae", "문"), (b"\xc8\xab", "홍")];
    const CP1252: &[(&[u8], &str)] = &[(b"\xe9", "é"), (b"\xb3", "³"), (b"\xed", "í"), (b"\xb9", "¹"), (b"\xae", "®")];

    /// R18W-10: makeindex names its output in the ANSI code page.
    #[test]
    fn an_index_log_names_its_output_in_the_code_page_or_utf8_only_exactly() {
        let korean = b"Generating output file \xb3\xed\xb9\xae.ind..done.\r\nOutput written in \xb3\xed\xb9\xae.ind.\r\n";
        assert!(log_names(korean, "논문.ind", table(CP949)));
        assert!(log_names(b"Output written in r\xe9sum\xe9.gls.\n", "résumé.gls", table(CP1252)));
        assert!(log_names("Output written in 논문.ind.\n".as_bytes(), "논문.ind", |_| None));
        // Another extension, code page or no code page at all.
        assert!(!log_names(korean, "논문.nls", table(CP949)));
        assert!(!log_names(korean, "논문.ind", table(CP1252)));
        assert!(!log_names(korean, "논문.ind", |_| None));
        // A lossy reading, and bytes that are UTF-8 for another name.
        assert!(!log_names(b"Output written in \xff.ind.\n", "\u{fffd}.ind", |_| None));
        assert!(!log_names(b"Output written in \xc8\xab.ind.\n", "홍.ind", table(CP949)));
    }

    #[test]
    fn a_recorded_path_that_reads_two_ways_is_the_one_that_exists() {
        let read = |bytes: &[u8], files: &[&str]| recorded_path(bytes, table(CP949), |path| files.contains(&path));
        assert_eq!(read(b"a/main.tex", &[]).as_deref(), Some("a/main.tex"));
        assert_eq!(read(b"\xb3\xed\xb9\xae.tex", &[]).as_deref(), Some("논문.tex"));
        assert_eq!(read(b"\xc8\xab.tex", &["홍.tex"]).as_deref(), Some("홍.tex"));
        assert_eq!(read(b"\xc8\xab.tex", &["ȫ.tex"]).as_deref(), Some("ȫ.tex"));
        assert_eq!(read(b"\xc8\xab.tex", &["ȫ.tex", "홍.tex"]), None);
        assert_eq!(read(b"\xc8\xab.tex", &[]), None);
        assert_eq!(read(b"\xff.tex", &["\u{fffd}.tex"]), None);
        assert_eq!(recorded_path("논문.tex".as_bytes(), |_| None, |_| false).as_deref(), Some("논문.tex"));
    }

    #[cfg(windows)]
    #[test]
    fn code_page_bytes_are_read_only_when_they_come_back_unchanged() {
        assert_eq!(exact_code_page_text(b"C:/\xb3\xed\xb9\xae/main.tex", 949).as_deref(), Some("C:/논문/main.tex"));
        assert_eq!(exact_code_page_text(b"r\xe9sum\xe9.tex", 1252).as_deref(), Some("résumé.tex"));
        assert_eq!(exact_code_page_text(b"\x93\xfa\x96\x7b.tex", 932).as_deref(), Some("日本.tex"));
        assert_eq!(exact_code_page_text(b"", 949).as_deref(), Some(""));
        // A lone lead byte, a byte that is not a character, a UTF-8 code page.
        assert_eq!(exact_code_page_text(b"\xb3", 949), None);
        assert_eq!(exact_code_page_text(b"a\xff.tex", 949), None);
        assert_eq!(exact_code_page_text(b"\xe9", 65001), None);
    }

    /// The test program has no manifest, so its own code page is the system's.
    #[cfg(windows)]
    #[test]
    fn the_system_code_page_is_the_one_of_programs_without_a_manifest() {
        let own = unsafe { windows_sys::Win32::Globalization::GetACP() };
        // The system-wide UTF-8 setting leaves the locale's code page as it is.
        assert!(own == 65001 || system_ansi_code_page() == Some(own), "{own} {:?}", system_ansi_code_page());
    }

    /// R9W-02: `Path` (Explorer's spelling) is found as `PATH`.
    #[test]
    fn windows_variables_are_found_in_any_case() {
        let environment: HashMap<String, String> =
            [("Path".to_string(), "C:\\bin".to_string()), ("PathExt".to_string(), ".EXE".to_string())].into();
        assert_eq!(windows_variable(&environment, "PATH").map(String::as_str), Some("C:\\bin"));
        assert_eq!(windows_variable(&environment, "PATHEXT").map(String::as_str), Some(".EXE"));
        assert_eq!(windows_variable(&environment, "HOME"), None);
    }

    /// R10W-06: each Windows shell gets its own command flag.
    #[test]
    fn windows_shells_get_their_command_flag() {
        let flag = |shell: &str| windows_invocation_arguments(shell, "latexmk main.tex")[..1].to_vec();
        assert_eq!(flag(r"C:\Windows\System32\cmd.exe"), ["/c"]);
        assert_eq!(flag(r"C:\Program Files\Git\bin\bash.exe"), ["-c"]);
        assert_eq!(flag("sh"), ["-c"]);
        assert_eq!(flag("pwsh.exe"), ["-NoProfile"]);
        assert_eq!(windows_invocation_arguments("bash.exe", "x").last().unwrap(), "x");
    }

    /// R9W-05: quotes inside the command reach `cmd` as typed; R9W-06: a
    /// UNC folder runs through `pushd`/`popd` and keeps failure nonzero.
    #[test]
    fn cmd_gets_the_command_raw_and_a_unc_folder_through_pushd() {
        let command = r#"tectonic --outdir ".pitex-live/my paper" "my paper.tex""#;
        assert_eq!(
            cmd_command_line(command, Path::new(r"C:\paper")),
            (format!(r#"/s /c "{command}""#), false)
        );
        let pushd = format!(r#"/s /c "pushd "\\nas\share\paper" && ({command}) && popd || (popd & exit 1)""#);
        assert_eq!(cmd_command_line(command, Path::new(r"\\?\UNC\nas\share\paper")), (pushd.clone(), true));
        assert_eq!(cmd_command_line(command, Path::new(r"\\nas\share\paper")), (pushd, true));
        assert!(!cmd_command_line("x", Path::new(r"\\?\C:\paper")).1, "a verbatim local path is not UNC");
    }

    /// R14W-05: quoted and flag-bearing custom Windows shell settings split
    /// cleanly and select the matching command-execution dialect.
    #[test]
    fn windows_shells_parse_quoted_and_flag_bearing_executables() {
        assert_eq!(
            parse_windows_shell(r#""C:\Program Files\PowerShell\7\pwsh.exe" -NoLogo"#),
            Some((
                r"C:\Program Files\PowerShell\7\pwsh.exe".to_string(),
                vec!["-NoLogo".to_string()],
            ))
        );
        assert_eq!(
            windows_invocation_arguments(
                r#""C:\Program Files\PowerShell\7\pwsh.exe" -NoLogo"#,
                "pdflatex main.tex"
            ),
            vec!["-NoLogo", "-NoProfile", "-Command", "pdflatex main.tex"]
        );
        assert_eq!(
            windows_invocation_arguments(
                r#""C:\Program Files\PowerShell\7\pwsh.exe" -NoProfile -NoLogo"#,
                "pdflatex main.tex"
            ),
            vec!["-NoProfile", "-NoLogo", "-Command", "pdflatex main.tex"]
        );
        assert_eq!(
            parse_windows_shell(r"C:\msys64\msys2_shell.cmd -ucrt64"),
            Some((
                r"C:\msys64\msys2_shell.cmd".to_string(),
                vec!["-ucrt64".to_string()],
            ))
        );
        assert_eq!(
            windows_invocation_arguments(r"C:\msys64\msys2_shell.cmd -ucrt64", "make pdf"),
            vec!["-ucrt64", "-defterm", "-no-start", "-here", "-c", "make pdf"]
        );
        assert_eq!(
            windows_invocation_arguments(r#""C:\Program Files\Git\bin\bash.exe" -l"#, "make"),
            vec!["-l", "-c", "make"]
        );
        assert_eq!(
            windows_invocation_arguments(r#""C:\Program Files\Git\bin\bash.exe""#, "make"),
            vec!["-c", "make"]
        );
        assert_eq!(
            parse_windows_shell(r"C:\Program Files\Git\bin\bash.exe"),
            Some((r"C:\Program Files\Git\bin\bash.exe".to_string(), vec![]))
        );
        assert_eq!(
            parse_windows_shell(r"C:\Program Files\PowerShell\7\pwsh.exe -NoLogo"),
            Some((
                r"C:\Program Files\PowerShell\7\pwsh.exe".to_string(),
                vec!["-NoLogo".to_string()],
            ))
        );
        assert_eq!(
            windows_invocation_arguments(r#"wsl.exe -d "Ubuntu 24.04""#, "latexmk main.tex"),
            vec!["-d", "Ubuntu 24.04", "--", "sh", "-lc", "latexmk main.tex"]
        );
        assert_eq!(
            windows_invocation_arguments(r"cmd.exe /d", "echo hi"),
            vec!["/d", "/c", "echo hi"]
        );
        assert_eq!(parse_windows_shell(""), None);
        assert_eq!(parse_windows_shell(r#""""#), None);
        assert_eq!(parse_windows_shell(r#""C:\unclosed.exe"#), None);
        assert_eq!(parse_windows_shell(r#""C:\bin\pwsh.exe" -c "unclosed"#), None);
    }

    /// R14W-51: PATHEXT lookup omits the extensionless fallback so MSYS2
    /// shell/Perl shims cannot shadow `.exe` binaries later on PATH.
    #[test]
    fn pathext_candidates_omits_extensionless_fallback_when_pathext_applies() {
        let default_env = HashMap::new();
        let candidates = pathext_candidates("latexmk", &default_env);
        assert_eq!(
            candidates,
            vec!["latexmk.COM", "latexmk.EXE", "latexmk.BAT", "latexmk.CMD"]
        );
        assert!(!candidates.iter().any(|c| c == "latexmk"));

        let custom_env = HashMap::from([("PathExt".to_string(), ".EXE;.CMD".to_string())]);
        assert_eq!(
            pathext_candidates("pdflatex", &custom_env),
            vec!["pdflatex.EXE", "pdflatex.CMD"]
        );
        assert_eq!(
            pathext_candidates("pdflatex.exe", &custom_env),
            vec!["pdflatex.exe"]
        );
        let empty_env = HashMap::from([("PATHEXT".to_string(), String::new())]);
        assert_eq!(pathext_candidates("tool", &empty_env), vec!["tool"]);
    }

    /// R14W-16: strip `\\?\` and `\\?\UNC\` verbatim prefixes and compare
    /// project-root prefix components case-insensitively on Windows.
    #[cfg(windows)]
    #[test]
    fn verbatim_prefixes_are_stripped_and_matched_case_insensitively() {
        assert_eq!(
            standardized_path(Path::new(r"\\?\C:\Users\Alice\paper\..\paper")),
            Path::new(r"C:\Users\Alice\paper")
        );
        assert_eq!(
            standardized_path(Path::new(r"\\?\UNC\Server\Share\paper")),
            Path::new(r"\\Server\Share\paper")
        );
        assert_eq!(
            standardized_path(Path::new(r"\\?\Volume{01234567}\paper")),
            Path::new(r"\\?\Volume{01234567}\paper")
        );

        let root = Path::new(r"\\?\C:\Users\Alice\paper");
        let mut parser = BuildLogParser::with_base_directory(root, root);
        let issues = parser.consume(
            "c:\\users\\alice\\paper\\main.tex:12: Undefined control sequence.\n",
            BuildLogChannel::StandardOutput,
        );
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].file.as_deref(), Some("main.tex"));

        let mut dir = LogDirectory::new(root, root, root, false);
        dir.read("Latexmk: Changing directory to 'c:\\users\\alice\\paper\\sub'");
        assert!(dir.is_known);
        assert_eq!(dir.current, Path::new(r"c:\users\alice\paper\sub"));
    }

    #[test]
    fn quoted_miktex_file_line_error_parses() {
        let root = std::env::temp_dir().join(format!("pitex-ws07-{}", std::process::id()));
        let mut parser = BuildLogParser::with_base_directory(&root, &root);
        let issues = parser.consume(
            "\"my dir\\two.tex\":3: Undefined control sequence.\n\"my dir/three.tex\":7:12: Missing $ inserted.\n",
            BuildLogChannel::StandardOutput,
        );
        assert_eq!(issues.len(), 2, "{issues:?}");
        assert_eq!(issues[0].line, Some(3));
        assert!(
            issues[0].file.as_deref().is_some_and(|f| f.ends_with("two.tex")),
            "{:?}",
            issues[0].file
        );
        assert_eq!(issues[1].line, Some(7));
        assert_eq!(issues[1].column, Some(11));
        assert_eq!(issues[1].file.as_deref(), Some("my dir/three.tex"));
    }

    #[test]
    fn mirror_tex_subdirectories_matches_uppercase_tex_extension() {
        let root = std::env::temp_dir().join(format!("pitex-r19w09-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("ch_upper")).unwrap();
        std::fs::create_dir_all(root.join("ch_mixed")).unwrap();
        std::fs::create_dir_all(root.join("assets")).unwrap();
        std::fs::write(root.join("ch_upper/one.TEX"), "x").unwrap();
        std::fs::write(root.join("ch_mixed/two.TeX"), "x").unwrap();
        std::fs::write(root.join("assets/img.png"), "x").unwrap();
        let out = root.join(".pitex-live/main");
        std::fs::create_dir_all(&out).unwrap();

        mirror_tex_subdirectories(&root, &out).unwrap();
        assert!(out.join("ch_upper").is_dir());
        assert!(out.join("ch_mixed").is_dir());
        assert!(!out.join("assets").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn detached_silent_and_chatty_children_do_not_wedge_process_runner() {
        let root = std::env::temp_dir().join(format!("pitex-r19l24-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&root);
        let runner = ProcessRunner::new(Duration::from_millis(150));

        // Silent detached grandchild in its own session keeping stdout/stderr open for 10s.
        let silent_plan = LoginShellCommandPlan::new(
            "/bin/sh",
            "echo build-ok; setsid sh -c 'sleep 10' &",
            WorkingDirectoryPolicy::ProjectRoot,
            EnvironmentPolicy::Inherit { overrides: HashMap::new() },
            ShellAuthority::new(ShellAuthoritySource::BuiltIn, true, "test").unwrap(),
        )
        .unwrap();
        let started = std::time::Instant::now();
        let result = runner
            .run_login_shell(&silent_plan, &root, None, None, None, None)
            .unwrap();
        assert!(
            started.elapsed() < Duration::from_secs(4),
            "silent detached viewer wedged runner for {:?}",
            started.elapsed()
        );
        assert!(String::from_utf8_lossy(&result.standard_output).contains("build-ok"));

        // Chatty detached grandchild printing every 20ms must hit the hard post-exit drain cap.
        let chatty_plan = LoginShellCommandPlan::new(
            "/bin/sh",
            "echo build-chatty; setsid sh -c 'i=0; while [ $i -lt 500 ]; do echo noise; sleep 0.02; i=$((i+1)); done' &",
            WorkingDirectoryPolicy::ProjectRoot,
            EnvironmentPolicy::Inherit { overrides: HashMap::new() },
            ShellAuthority::new(ShellAuthoritySource::BuiltIn, true, "test").unwrap(),
        )
        .unwrap();
        let started = std::time::Instant::now();
        let result = runner
            .run_login_shell(&chatty_plan, &root, None, None, None, None)
            .unwrap();
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "chatty detached viewer wedged runner for {:?}",
            started.elapsed()
        );
        assert!(String::from_utf8_lossy(&result.standard_output).contains("build-chatty"));

        let _ = std::fs::remove_dir_all(&root);
    }
}
