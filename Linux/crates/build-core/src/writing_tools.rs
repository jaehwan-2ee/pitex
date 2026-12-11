//! Port of `WritingTools.swift` — external writing tools: ChkTeX/lacheck
//! lint and tex-fmt/latexindent formatting. They run only when installed on
//! the build PATH, never bundled. Each reads a scratch copy of the buffer
//! (ProcessRunner has no stdin) from the document's folder, so project rc
//! files still apply.

use crate::{
    BuildIssueRecord, BuildIssueSeverity, DirectCommandPlan, EnvironmentPolicy, ProcessRunner,
    ProcessRunnerError, ProcessStopReason, ProcessTermination, WorkingDirectoryPolicy,
};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WritingToolFailure {
    /// None of the candidate tools is on PATH.
    NotInstalled,
    TimedOut { tool: String },
    /// `tool` exited with an unexpected status; `detail` is its stderr.
    Failed { tool: String, detail: String },
}

struct Tool {
    name: &'static str,
    /// chktex exits 2 or 3 after printing warnings or errors.
    success_statuses: &'static [i32],
    arguments: fn(file: &str, scratch: &str) -> Vec<String>,
}

const CHKTEX: Tool = Tool {
    name: "chktex",
    success_statuses: &[0, 2, 3],
    arguments: |file, _| ["-q", "-I0", "-f", "%l:%c:%k:%n:%m\n", file].map(String::from).to_vec(),
};
const LACHECK: Tool =
    Tool { name: "lacheck", success_statuses: &[0], arguments: |file, _| vec![file.to_string()] };
/// latexindent writes indent.log into its `-c` folder, never the project.
const FORMATTERS: [Tool; 2] = [
    Tool { name: "tex-fmt", success_statuses: &[0], arguments: |file, _| vec!["--print".into(), file.into()] },
    Tool {
        name: "latexindent",
        success_statuses: &[0],
        arguments: |file, scratch| vec!["-c".into(), scratch.into(), file.into()],
    },
];
const TIMEOUT: Duration = Duration::from_secs(20);

/// Lints `text`, the buffer of `document`, with chktex, else lacheck.
/// Issues name `relative_path`.
pub fn lint(
    text: &str,
    document: &Path,
    relative_path: &str,
    environment: &EnvironmentPolicy,
) -> Result<Vec<BuildIssueRecord>, WritingToolFailure> {
    // chktex expands tabs to its TabSize before it counts columns, and only
    // 1.7.7+ can override that. One space per tab keeps its columns the
    // buffer's bytes. lacheck warns about tabs, so it gets the text as is.
    match run(&[CHKTEX], &text.replace('\t', " "), document, environment) {
        Ok((output, _)) => Ok(parse_chktex(&output, relative_path, text)),
        Err(WritingToolFailure::NotInstalled) => {
            let (output, file) = run(&[LACHECK], text, document, environment)?;
            Ok(parse_lacheck(&output, relative_path, &file))
        }
        Err(failure) => Err(failure),
    }
}

/// `text`, the buffer of `document`, formatted by tex-fmt, else latexindent.
pub fn format(text: &str, document: &Path, environment: &EnvironmentPolicy) -> Result<String, WritingToolFailure> {
    run(&FORMATTERS, text, document, environment).map(|(output, _)| output)
}

/// `caretLocation` — the char offset in `formatted` on the caret's 0-based
/// `line`, `column` clamped to that line.
pub fn caret_offset(line: usize, column: usize, formatted: &str) -> usize {
    let mut start = 0;
    for (index, text) in formatted.split('\n').enumerate() {
        let length = text.trim_end_matches('\r').chars().count();
        if index == line {
            return start + column.min(length);
        }
        start += text.chars().count() + 1;
    }
    formatted.chars().count()
}

/// chktex `-f "%l:%c:%k:%n:%m\n"` lines; the message may hold colons. Its
/// one-based byte columns become char offsets in the lines of `text`.
pub fn parse_chktex(output: &str, file: &str, text: &str) -> Vec<BuildIssueRecord> {
    let lines: Vec<&str> = text.split('\n').collect();
    output
        .lines()
        .enumerate()
        .filter_map(|(index, line)| {
            let fields: Vec<&str> = line.splitn(5, ':').collect();
            let &[number, column, kind, id, message] = fields.as_slice() else { return None };
            let (number, column): (usize, usize) = (number.parse().ok()?, column.parse().ok()?);
            let source = number.checked_sub(1).and_then(|line| lines.get(line)).unwrap_or(&"");
            Some(BuildIssueRecord {
                sequence: index as u64,
                severity: if kind == "Error" { BuildIssueSeverity::Error } else { BuildIssueSeverity::Warning },
                message: format!("ChkTeX {id}: {message}"),
                file: Some(file.to_string()),
                line: Some(number as i64),
                column: Some(source.char_indices().filter(|(start, c)| start + c.len_utf8() < column).count() as i64),
            })
        })
        .collect()
}

/// lacheck `"file", line N: message` lines about `checked`; lines about
/// files it followed through `\input` are dropped.
pub fn parse_lacheck(output: &str, file: &str, checked: &str) -> Vec<BuildIssueRecord> {
    let prefix = format!("\"{checked}\", line ");
    output
        .lines()
        .enumerate()
        .filter_map(|(index, line)| {
            let (number, message) = line.strip_prefix(&prefix)?.split_once(':')?;
            Some(BuildIssueRecord {
                sequence: index as u64,
                severity: BuildIssueSeverity::Warning,
                message: format!("lacheck: {}", message.trim()),
                file: Some(file.to_string()),
                line: Some(number.parse().ok()?),
                column: None,
            })
        })
        .collect()
}

/// Runs the first installed tool on a scratch copy of `text`:
/// `(stdout, scratch file)`.
fn run(
    tools: &[Tool],
    text: &str,
    document: &Path,
    environment: &EnvironmentPolicy,
) -> Result<(String, String), WritingToolFailure> {
    let scratch = create_private_scratch_dir()
        .map_err(|e| WritingToolFailure::Failed { tool: tools[0].name.to_string(), detail: e.to_string() })?;
    let result = run_in(tools, text, document, environment, &scratch);
    let _ = std::fs::remove_dir_all(&scratch); // Swift `defer`
    result
}

/// Creates a fresh private scratch directory exclusively (mode 0700 on Unix),
/// never reusing or removing a pre-existing directory.
fn create_private_scratch_dir() -> std::io::Result<std::path::PathBuf> {
    static SCRATCH: AtomicU64 = AtomicU64::new(0);
    let base = std::env::temp_dir();
    let pid = std::process::id();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    for _ in 0..64 {
        let seq = SCRATCH.fetch_add(1, Ordering::Relaxed);
        let candidate = base.join(format!("pitex-tool-{pid}-{nanos:x}-{seq}"));
        match builder.create(&candidate) {
            Ok(()) => return Ok(candidate),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "could not allocate a private temporary directory",
    ))
}

fn write_private_file(path: &Path, text: &str) -> std::io::Result<()> {
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)?.write_all(text.as_bytes())
}

fn run_in(
    tools: &[Tool],
    text: &str,
    document: &Path,
    environment: &EnvironmentPolicy,
    scratch: &Path,
) -> Result<(String, String), WritingToolFailure> {
    let failed = |tool: &str, detail: String| WritingToolFailure::Failed { tool: tool.to_string(), detail };
    let file_name = document
        .file_name()
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| std::ffi::OsStr::new("document.tex"));
    let file = scratch.join(file_name);
    write_private_file(&file, text).map_err(|e| failed(tools[0].name, e.to_string()))?;
    let (file, scratch) = (file.to_string_lossy().into_owned(), scratch.to_string_lossy().into_owned());
    let folder = document.parent().unwrap_or(Path::new("."));
    for tool in tools {
        let plan = DirectCommandPlan::new(
            tool.name,
            (tool.arguments)(&file, &scratch),
            WorkingDirectoryPolicy::ProjectRoot,
            environment.clone(),
        )
        .map_err(|e| failed(tool.name, e.to_string()))?;
        let result = match ProcessRunner::default().run(&plan, folder, None, Some(TIMEOUT), None, None) {
            Ok(result) => result,
            Err(ProcessRunnerError::SpawnFailed { .. }) => continue,
            Err(e) => return Err(failed(tool.name, e.to_string())),
        };
        if result.stop_reason == ProcessStopReason::TimedOut {
            return Err(WritingToolFailure::TimedOut { tool: tool.name.to_string() });
        }
        if !matches!(result.termination, ProcessTermination::Exited { code } if tool.success_statuses.contains(&code)) {
            let detail = String::from_utf8_lossy(&result.standard_error).trim().to_string();
            let detail = if detail.is_empty() { format!("{:?}", result.termination) } else { detail };
            return Err(failed(tool.name, detail));
        }
        return Ok((String::from_utf8_lossy(&result.standard_output).into_owned(), file));
    }
    Err(WritingToolFailure::NotInstalled)
}
