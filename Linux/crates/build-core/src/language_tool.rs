//! Port of `LanguageTool.swift` — optional LanguageTool grammar checker
//! (`/v2/check`). Off by default; defaults to a local server
//! (`http://localhost:8081`).

use crate::{BuildIssueRecord, BuildIssueSeverity};
use serde::Deserialize;
use std::io::Write;
use std::ops::Range;
use std::process::{Command, Stdio};
use tex_domain::line_end::ends_line;

pub const ENABLED_KEY: &str = "pitex.pref.editor.languageToolEnabled";
pub const SERVER_URL_KEY: &str = "pitex.pref.editor.languageToolURL";
pub const DEFAULT_SERVER_URL: &str = "http://localhost:8081";
pub const TIMEOUT_SECONDS: u64 = 30;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LanguageToolFailure {
    Disabled,
    InvalidUrl(String),
    HttpStatus(u16, String),
    Transport(String),
    BadResponse(String),
}

/// Maps the spell-check language preference ("" or e.g. `en_US`) to a
/// LanguageTool `language` parameter (`auto` or `en-US`).
pub fn language_code(spell_check_language: &str) -> String {
    let trimmed = spell_check_language.trim();
    if trimmed.is_empty() {
        "auto".to_string()
    } else {
        trimmed.replace('_', "-")
    }
}

/// Builds `<server_url>/v2/check`, rejecting non-http(s), malformed, or
/// query/fragment-bearing URLs.
pub fn endpoint_url(server_url: &str) -> Result<String, LanguageToolFailure> {
    let trimmed = server_url.trim().trim_end_matches('/');
    let Some((scheme, rest)) = trimmed.split_once("://") else {
        return Err(LanguageToolFailure::InvalidUrl(server_url.to_string()));
    };
    if !(scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https")) {
        return Err(LanguageToolFailure::InvalidUrl(server_url.to_string()));
    }
    let authority = rest.split('/').next().unwrap_or("");
    let host = authority.split(':').next().unwrap_or("");
    if host.is_empty()
        || rest.chars().any(char::is_whitespace)
        || trimmed.contains('?')
        || trimmed.contains('#')
    {
        return Err(LanguageToolFailure::InvalidUrl(server_url.to_string()));
    }
    Ok(format!("{trimmed}/v2/check"))
}

/// Builds LanguageTool's `data` JSON annotation partitioning `source` into
/// `{"text": ...}` for the UTF-8 byte ranges in `prose_ranges`, with the
/// whitespace between two of them, and `{"markup": ...}` for everything
/// else. Markup after text reads as a space when it starts or ends with
/// one, and as a paragraph break when it holds a blank line. Concatenating
/// every fragment reproduces `source` byte-for-byte, so match UTF-16
/// offsets map directly back to `source`.
pub fn annotation_json(source: &str, prose_ranges: &[Range<usize>]) -> String {
    let total = source.len();
    let is_space = |b: u8| matches!(b, b' ' | b'\t' | b'\n' | b'\r');
    let mut items: Vec<serde_json::Value> = Vec::new();
    // Where the text item being built starts; it runs to `cursor`.
    let mut text_from: Option<usize> = None;
    let mut cursor = 0usize;
    for range in prose_ranges {
        let start = range.start.clamp(cursor, total);
        let end = range.end.clamp(start, total);
        if end == start {
            continue;
        }
        let gap = &source.as_bytes()[cursor..start];
        if text_from.is_none() || !gap.iter().all(|&b| is_space(b)) {
            if let Some(from) = text_from.take() {
                items.push(serde_json::json!({ "text": &source[from..cursor] }));
                if !gap.is_empty() {
                    let mut markup = serde_json::json!({ "markup": &source[cursor..start] });
                    if has_blank_line(gap) {
                        markup["interpretAs"] = "\n\n".into();
                    } else if (is_space(gap[0]) || is_space(gap[gap.len() - 1]))
                        // "for all $x$." must not read as "for all .".
                        && !source[start..].starts_with(['.', ',', ';', ':', '!', '?', ')', ']'])
                    {
                        markup["interpretAs"] = " ".into();
                    }
                    items.push(markup);
                }
            } else if !gap.is_empty() {
                items.push(serde_json::json!({ "markup": &source[cursor..start] }));
            }
            text_from = Some(start);
        }
        cursor = end;
    }
    if let Some(from) = text_from {
        items.push(serde_json::json!({ "text": &source[from..cursor] }));
    }
    if cursor < total {
        items.push(serde_json::json!({ "markup": &source[cursor..total] }));
    }
    serde_json::json!({ "annotation": items }).to_string()
}

/// Whether two line ends in `gap` have only spaces and tabs between them.
fn has_blank_line(gap: &[u8]) -> bool {
    let mut breaks = 0;
    for (i, &b) in gap.iter().enumerate() {
        if ends_line(gap, i) {
            breaks += 1;
            if breaks == 2 {
                return true;
            }
        } else if !matches!(b, b' ' | b'\t' | b'\r') {
            breaks = 0;
        }
    }
    false
}

/// Builds the `application/x-www-form-urlencoded` POST body.
pub fn form_body(language: &str, annotation_json: &str) -> Vec<u8> {
    format!(
        "language={}&data={}",
        percent_encode(language),
        percent_encode(annotation_json)
    )
    .into_bytes()
}

/// Sends a POST request to `<server_url>/v2/check` via `curl` reading the
/// form body from stdin (`--data-binary @-`) so document text never appears
/// in argv.
pub fn check(
    server_url: &str,
    language: &str,
    source: &str,
    prose_ranges: &[Range<usize>],
    relative_path: &str,
) -> Result<Vec<BuildIssueRecord>, LanguageToolFailure> {
    let url = endpoint_url(server_url)?;
    let body = form_body(language, &annotation_json(source, prose_ranges));
    let mut command = Command::new("curl");
    command
        .args([
            "-sS",
            "--noproxy",
            "localhost,127.0.0.1,[::1]",
            "--max-time",
            &TIMEOUT_SECONDS.to_string(),
            "-X",
            "POST",
            "-H",
            "Content-Type: application/x-www-form-urlencoded",
            "--data-binary",
            "@-",
            "-w",
            "\n%{http_code}",
            &url,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let mut child = command
        .spawn()
        .map_err(|e| LanguageToolFailure::Transport(format!("curl could not be started: {e}")))?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(&body);
    }
    let output = child
        .wait_with_output()
        .map_err(|e| LanguageToolFailure::Transport(e.to_string()))?;
    if !output.status.success() {
        let err = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(LanguageToolFailure::Transport(if err.is_empty() {
            format!("curl exited with {}", output.status)
        } else {
            err
        }));
    }
    let stdout = output.stdout;
    let split = stdout
        .iter()
        .rposition(|&b| b == b'\n')
        .ok_or_else(|| LanguageToolFailure::BadResponse("missing HTTP status".into()))?;
    let payload = &stdout[..split];
    let status_str = std::str::from_utf8(&stdout[split + 1..]).unwrap_or("").trim();
    let status: u16 = status_str
        .parse()
        .map_err(|_| LanguageToolFailure::BadResponse(format!("invalid HTTP status: {status_str}")))?;
    if status != 200 {
        let snippet = String::from_utf8_lossy(payload).trim().chars().take(160).collect();
        return Err(LanguageToolFailure::HttpStatus(status, snippet));
    }
    parse_response(payload, source, relative_path)
}

#[derive(Deserialize)]
struct LtResponse {
    matches: Vec<LtMatch>,
}

#[derive(Deserialize)]
struct LtMatch {
    message: String,
    offset: usize,
    #[serde(default)]
    replacements: Vec<LtReplacement>,
}

#[derive(Deserialize)]
struct LtReplacement {
    value: String,
}

/// Parses a LanguageTool `/v2/check` JSON response into `BuildIssueRecord`
/// warnings with 1-based line and 0-based `char` column in `source`.
pub fn parse_response(
    data: &[u8],
    source: &str,
    file: &str,
) -> Result<Vec<BuildIssueRecord>, LanguageToolFailure> {
    let decoded: LtResponse = serde_json::from_slice(data)
        .map_err(|e| LanguageToolFailure::BadResponse(e.to_string()))?;
    let line_index = Utf16LineIndex::new(source);
    Ok(decoded
        .matches
        .into_iter()
        .enumerate()
        .map(|(index, m)| {
            let (line, column) = line_index.line_and_column(m.offset, source);
            let suggestions: Vec<&str> = m
                .replacements
                .iter()
                .map(|r| r.value.as_str())
                .filter(|s| !s.is_empty())
                .take(3)
                .collect();
            let detail = if suggestions.is_empty() {
                m.message
            } else {
                format!("{} → {}", m.message, suggestions.join(", "))
            };
            BuildIssueRecord {
                sequence: index as u64,
                severity: BuildIssueSeverity::Warning,
                message: format!("LanguageTool: {detail}"),
                file: Some(file.to_string()),
                line: Some(line),
                column: Some(column),
            }
        })
        .collect())
}

/// 1-based TeX line (LF, CRLF and a lone CR each end one) and 0-based
/// `char` column for `utf16_offset` in `source`.
pub fn line_and_column(utf16_offset: usize, source: &str) -> (i64, i64) {
    let mut line = 1i64;
    let mut column = 0i64;
    let mut utf16 = 0usize;
    for (byte, ch) in source.char_indices() {
        let len = ch.len_utf16();
        if utf16 + len > utf16_offset {
            break;
        }
        if ends_line(source.as_bytes(), byte) {
            line += 1;
            column = 0;
        } else {
            column += 1;
        }
        utf16 += len;
    }
    (line, column)
}

struct Utf16LineIndex {
    /// `(utf16_offset, byte_offset)` of the first character on each 0-based line.
    line_starts: Vec<(usize, usize)>,
}

impl Utf16LineIndex {
    fn new(source: &str) -> Self {
        let mut line_starts = vec![(0usize, 0usize)];
        let mut utf16 = 0usize;
        for (byte_idx, ch) in source.char_indices() {
            utf16 += ch.len_utf16();
            if ends_line(source.as_bytes(), byte_idx) {
                line_starts.push((utf16, byte_idx + 1));
            }
        }
        Self { line_starts }
    }

    fn line_and_column(&self, utf16_offset: usize, source: &str) -> (i64, i64) {
        let line_idx = self
            .line_starts
            .partition_point(|&(start_utf16, _)| start_utf16 <= utf16_offset)
            .saturating_sub(1);
        let (mut utf16, byte_start) = self.line_starts[line_idx];
        let byte_end = self
            .line_starts
            .get(line_idx + 1)
            .map_or(source.len(), |&(_, b)| b);
        let mut column = 0i64;
        for ch in source[byte_start..byte_end].chars() {
            let len = ch.len_utf16();
            if utf16 + len > utf16_offset || matches!(ch, '\n' | '\r') {
                break;
            }
            column += 1;
            utf16 += len;
        }
        (line_idx as i64 + 1, column)
    }
}

fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(byte as char);
        } else {
            use std::fmt::Write;
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}
