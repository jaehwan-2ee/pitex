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

const LINTERS: [Tool; 2] = [
    Tool {
        name: "chktex",
        success_statuses: &[0, 2, 3],
        arguments: |file, _| ["-q", "-I0", "-f", "%l:%c:%k:%n:%m\n", file].map(String::from).to_vec(),
    },
    Tool { name: "lacheck", success_statuses: &[0], arguments: |file, _| vec![file.to_string()] },
];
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
    let (tool, output, file) = run(&LINTERS, text, document, environment)?;
    Ok(if tool == "chktex" {
        parse_chktex(&output, relative_path)
    } else {
        parse_lacheck(&output, relative_path, &file)
    })
}

/// `text`, the buffer of `document`, formatted by tex-fmt, else latexindent.
pub fn format(text: &str, document: &Path, environment: &EnvironmentPolicy) -> Result<String, WritingToolFailure> {
    run(&FORMATTERS, text, document, environment).map(|(_, output, _)| output)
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

/// chktex `-f "%l:%c:%k:%n:%m\n"` lines; the message may hold colons.
pub fn parse_chktex(output: &str, file: &str) -> Vec<BuildIssueRecord> {
    output
        .lines()
        .enumerate()
        .filter_map(|(index, line)| {
            let fields: Vec<&str> = line.splitn(5, ':').collect();
            let &[number, column, kind, id, message] = fields.as_slice() else { return None };
            Some(BuildIssueRecord {
                sequence: index as u64,
                severity: if kind == "Error" { BuildIssueSeverity::Error } else { BuildIssueSeverity::Warning },
                message: format!("ChkTeX {id}: {message}"),
                file: Some(file.to_string()),
                line: Some(number.parse().ok()?),
                column: Some((column.parse::<i64>().ok()? - 1).max(0)),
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
/// `(tool, stdout, scratch file)`.
fn run(
    tools: &[Tool],
    text: &str,
    document: &Path,
    environment: &EnvironmentPolicy,
) -> Result<(&'static str, String, String), WritingToolFailure> {
    static SCRATCH: AtomicU64 = AtomicU64::new(0);
    let scratch = std::env::temp_dir().join(format!(
        "pitex-tool-{}-{}",
        std::process::id(),
        SCRATCH.fetch_add(1, Ordering::Relaxed)
    ));
    let result = run_in(tools, text, document, environment, &scratch);
    let _ = std::fs::remove_dir_all(&scratch); // Swift `defer`
    result
}

fn run_in(
    tools: &[Tool],
    text: &str,
    document: &Path,
    environment: &EnvironmentPolicy,
    scratch: &Path,
) -> Result<(&'static str, String, String), WritingToolFailure> {
    let failed = |tool: &str, detail: String| WritingToolFailure::Failed { tool: tool.to_string(), detail };
    let file = scratch.join(document.file_name().unwrap_or_default());
    std::fs::create_dir_all(scratch)
        .and_then(|_| std::fs::write(&file, text))
        .map_err(|e| failed(tools[0].name, e.to_string()))?;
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
        return Ok((tool.name, String::from_utf8_lossy(&result.standard_output).into_owned(), file));
    }
    Err(WritingToolFailure::NotInstalled)
}
