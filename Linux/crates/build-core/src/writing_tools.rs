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
use tex_domain::line_end::{ends_line, line_break, lines_with_breaks, with_line_break};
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
            Ok(parse_lacheck(&output, relative_path, &file, text))
        }
        Err(failure) => Err(failure),
    }
}

/// `text`, the buffer of `document`, formatted by tex-fmt, else latexindent,
/// with the line break `text` uses: Perl writes CRLF on Windows and LF
/// elsewhere, whatever it read (R11W-10).
pub fn format(text: &str, document: &Path, environment: &EnvironmentPolicy) -> Result<String, WritingToolFailure> {
    run(&FORMATTERS, text, document, environment).map(|(output, _)| with_line_break(&output, line_break(text)))
}

/// `caretLocation` — the char offset in `formatted` on the caret's 0-based
/// `line`, `column` clamped to that line.
pub fn caret_offset(line: usize, column: usize, formatted: &str) -> usize {
    let mut start = 0;
    for (index, (line_start, content_end, end)) in lines_with_breaks(formatted).enumerate() {
        if index == line {
            return start + column.min(formatted[line_start..content_end].chars().count());
        }
        start += formatted[line_start..end].chars().count();
    }
    formatted.chars().count()
}

/// chktex and lacheck read lines with fgets, so their line N ends at the
/// Nth LF, while issues name TeX lines (LF, CRLF and a lone CR each end
/// one) as every jump does.
struct ToolLines<'a> {
    text: &'a str,
    /// Byte offset where each LF-ended line starts.
    feed_starts: Vec<usize>,
    /// Byte offset where each TeX line starts.
    tex_starts: Vec<usize>,
}

impl<'a> ToolLines<'a> {
    fn new(text: &'a str) -> Self {
        let bytes = text.as_bytes();
        let starts = |ends: &dyn Fn(usize) -> bool| std::iter::once(0).chain((0..bytes.len()).filter(|&i| ends(i)).map(|i| i + 1)).collect();
        Self { text, feed_starts: starts(&|i| bytes[i] == b'\n'), tex_starts: starts(&|i| ends_line(bytes, i)) }
    }

    /// The 1-based TeX line and 0-based `char` column of a tool's 1-based
    /// `line` and 1-based byte `column`; a line past the text stays as the
    /// tool gave it.
    fn place(&self, line: usize, column: usize) -> (i64, i64) {
        let Some(&start) = line.checked_sub(1).and_then(|l| self.feed_starts.get(l)) else { return (line as i64, 0) };
        let mut offset = start;
        for c in self.text[start..].chars() {
            if c == '\n' || offset + c.len_utf8() - start >= column {
                break;
            }
            offset += c.len_utf8();
        }
        let tex_line = self.tex_starts.partition_point(|&s| s <= offset) - 1;
        (tex_line as i64 + 1, self.text[self.tex_starts[tex_line]..offset].chars().count() as i64)
    }
}

/// chktex `-f "%l:%c:%k:%n:%m\n"` lines; the message may hold colons. Its
/// line and one-based byte column become a TeX line and char column of `text`.
pub fn parse_chktex(output: &str, file: &str, text: &str) -> Vec<BuildIssueRecord> {
    let lines = ToolLines::new(text);
    output
        .lines()
        .enumerate()
        .filter_map(|(index, line)| {
            let fields: Vec<&str> = line.splitn(5, ':').collect();
            let &[number, column, kind, id, message] = fields.as_slice() else { return None };
            let (line, column) = lines.place(number.parse().ok()?, column.parse().ok()?);
            Some(BuildIssueRecord {
                sequence: index as u64,
                severity: if kind == "Error" { BuildIssueSeverity::Error } else { BuildIssueSeverity::Warning },
                message: format!("ChkTeX {id}: {message}"),
                file: Some(file.to_string()),
                line: Some(line),
                column: Some(column),
            })
        })
        .collect()
}

/// lacheck `"file", line N: message` lines about `checked`, whose text is
/// `text`; lines about files it followed through `\input` are dropped.
pub fn parse_lacheck(output: &str, file: &str, checked: &str, text: &str) -> Vec<BuildIssueRecord> {
    let lines = ToolLines::new(text);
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
                line: Some(lines.place(number.parse().ok()?, 1).0),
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
        // chktex exits 0 after it could not open the file, for example one
        // whose name the Windows code page cannot hold: nothing was checked.
        let stderr = String::from_utf8_lossy(&result.standard_error);
        if tool.name == CHKTEX.name && stderr.contains("Unable to open the TeX file") {
            return Err(failed(tool.name, stderr.trim().to_string()));
        }
        return Ok((String::from_utf8_lossy(&result.standard_output).into_owned(), file));
    }
    Err(WritingToolFailure::NotInstalled)
}
