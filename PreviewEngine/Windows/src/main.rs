//! Windows editing preview: persistent protocol peer, isolated source
//! snapshots, cancellable full XeLaTeX passes, and source-mapped SyncTeX.
//! Unlike the Unix engine, this backend does not use fork checkpoints.
mod process_tree;
mod synctex;

use flate2::read::GzDecoder;
use process_tree::ProcessTree;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::io::{self, BufRead, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant, SystemTime};

const MAX_PUBLICATIONS: usize = 4;
const PASS_TIMEOUT: Duration = Duration::from_secs(60);
/// Nothing in a project has this name; no leading dot, `openout_any=p` refuses it.
const BIBLIOGRAPHY_JOB: &str = "pitex-bibliography";
const MAX_PASSES: u8 = 3;
/// What a pass makes for the reader; the next pass starts from the rest.
const FINISHED: [&str; 3] = ["pdf", "synctex", "synctex.gz"];
// An update lets the running generation finish and publish unless it has
// one pass that has taken this many times the last finished generation's time.
const SUPERSEDE_FACTOR: u32 = 3;
// The generation time assumed before one has succeeded, so the first and
// slowest compile is not given up at the next keystroke.
const FIRST_RUN_BASELINE: Duration = Duration::from_secs(10);
// The app's walk caps (Mac/Sources/AppShell/FolderScanLimits.swift). A
// bigger project is refused instead of copied into %TEMP% without a bound.
const MAX_SCAN_ENTRIES: usize = 50_000;
const MAX_SCAN_DIRECTORIES: usize = 2_000;
const MAX_SNAPSHOT_BYTES: u64 = 1 << 30;

/// What one snapshot walk has seen and counted against the caps.
#[derive(Default)]
struct Walk {
    tree: BTreeMap<PathBuf, Entry>,
    entries: usize,
    directories: usize,
    bytes: u64,
}

impl Walk {
    fn check(&self) -> io::Result<()> {
        let over = if self.entries > MAX_SCAN_ENTRIES {
            format!("{MAX_SCAN_ENTRIES} files and folders")
        } else if self.directories > MAX_SCAN_DIRECTORIES {
            format!("{MAX_SCAN_DIRECTORIES} folders")
        } else if self.bytes > MAX_SNAPSHOT_BYTES {
            format!("{} MiB of files", MAX_SNAPSHOT_BYTES >> 20)
        } else {
            return Ok(());
        };
        Err(io::Error::other(format!(
            "The project folder is too large: the preview copies at most {over}. Open the folder that holds the document."
        )))
    }
}

/// Copies the project file `source` to `target`, with its date: `epstopdf`
/// converts a figure again when it is newer than the PDF beside it. False, and
/// no `target`, when `source` cannot be read to its end.
fn copy_readable(source: &Path, target: &Path) -> io::Result<bool> {
    let Ok(mut source) = File::open(source) else { return Ok(false) };
    let mut copy = File::create(target)?;
    let mut buffer = vec![0; 64 * 1024];
    loop {
        match source.read(&mut buffer) {
            Ok(0) => {
                if let Ok(modified) = source.metadata().and_then(|meta| meta.modified()) {
                    let _ = copy.set_modified(modified);
                }
                return Ok(true);
            }
            Ok(count) => copy.write_all(&buffer[..count])?,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => {
                drop(copy);
                fs::remove_file(target)?;
                return Ok(false);
            }
        }
    }
}

fn emit(value: Value) {
    let mut stdout = io::stdout().lock();
    let _ = serde_json::to_writer(&mut stdout, &value);
    let _ = stdout.write_all(b"\n");
    let _ = stdout.flush();
}

fn error(code: &str, message: impl std::fmt::Display) {
    emit(json!({"event":"error", "code":code, "message":message.to_string()}));
}

/// TeX accepts ordinary drive/UNC paths, not Rust's verbatim \\?\ paths.
fn tex_path(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        let text = path.to_string_lossy();
        if let Some(unc) = text.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{unc}"));
        }
        if let Some(drive) = text.strip_prefix(r"\\?\") {
            return PathBuf::from(drive);
        }
    }
    path
}

fn remove_file_if_present(path: &Path) -> io::Result<()> {
    #[cfg(windows)]
    if let Ok(meta) = fs::metadata(path) {
        let mut permissions = meta.permissions();
        if permissions.readonly() {
            permissions.set_readonly(false);
            let _ = fs::set_permissions(path, permissions);
        }
    }
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

/// Removes the TeX inputs and the BibTeX databases and styles an earlier
/// generation's TeX wrote.
fn remove_written_inputs(directory: &Path) -> io::Result<()> {
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type()?.is_dir() {
            remove_written_inputs(&path)?;
        } else if path.extension().is_some_and(|e| {
            ["tex", "bib", "bst"]
                .iter()
                .any(|written| e.eq_ignore_ascii_case(written))
        }) || path.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
            n.eq_ignore_ascii_case("biber.conf") || n.eq_ignore_ascii_case(".biber.conf")
        }) {
            remove_file_if_present(&path)?;
        }
    }
    Ok(())
}

/// The `.tex` files TeX wrote under `directory`, by their path below it with `/`.
fn written_inputs(directory: &Path, below: &str, found: &mut BTreeMap<String, Vec<u8>>) {
    for entry in fs::read_dir(directory).into_iter().flatten().flatten() {
        let path = entry.path();
        let name = format!("{below}{}", entry.file_name().to_string_lossy());
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            written_inputs(&path, &format!("{name}/"), found);
        } else if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("tex")) {
            found.insert(name, fs::read(&path).unwrap_or_default());
        }
    }
}

/// Removes TeX-written index/glossary inputs and index logs left in `build` by
/// an earlier generation, while keeping generated `.ind` files for warm starts.
fn remove_written_idx_logs(directory: &Path, extra_exts: &[&str]) -> io::Result<()> {
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type()?.is_dir() {
            remove_written_idx_logs(&path, extra_exts)?;
        } else if path.extension().is_some_and(|e| {
            ["idx", "ilg", "glo", "acn", "nlo"]
                .iter()
                .chain(extra_exts.iter())
                .any(|ext| e.eq_ignore_ascii_case(ext))
        }) {
            remove_file_if_present(&path)?;
        }
    }
    Ok(())
}

/// Collects regular files under `directory` matching any extension in `exts` as
/// relative paths.
fn written_files_with_ext(
    directory: &Path,
    below: &Path,
    exts: &[&str],
    found: &mut Vec<PathBuf>,
) {
    for entry in fs::read_dir(directory).into_iter().flatten().flatten() {
        let path = entry.path();
        let rel = below.join(entry.file_name());
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            written_files_with_ext(&path, &rel, exts, found);
        } else if entry.file_type().is_ok_and(|kind| kind.is_file())
            && path
                .extension()
                .is_some_and(|e| exts.iter().any(|ext| e.eq_ignore_ascii_case(ext)))
        {
            found.push(rel);
        }
    }
}

/// Removes `\` vs `/` differences and line breaks TeX inserts at 79 columns.
fn unwrap_log_for_search(log: &str) -> String {
    let mut out = String::with_capacity(log.len());
    for ch in log.chars() {
        match ch {
            '\r' | '\n' => {}
            '\\' => out.push('/'),
            other => out.push(other),
        }
    }
    out
}

fn is_safe_index_style(style: &str) -> bool {
    if style.is_empty() || style.starts_with('-') {
        return false;
    }
    if style.bytes().any(|b| b == 0 || b < 0x20 || b == 0x7f) {
        return false;
    }
    if style.starts_with('/') || style.starts_with('\\') || style.contains(':') {
        return false;
    }
    let mut has_normal = false;
    for part in style.split(['/', '\\']) {
        match part {
            "" | "." => {}
            ".." => return false,
            _ => has_normal = true,
        }
    }
    has_normal
}

fn normalize_idx_key(raw: &str) -> Option<String> {
    let raw = raw.trim().trim_matches(|c| c == '"' || c == '\'');
    if raw.is_empty() {
        return None;
    }
    let normalized = raw.replace('\\', "/");
    let trimmed = normalized.strip_prefix("./").unwrap_or(&normalized);
    if trimmed.is_empty() {
        return None;
    }
    let with_ext = if Path::new(trimmed)
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("idx"))
    {
        trimmed.to_owned()
    } else {
        format!("{trimmed}.idx")
    };
    if cfg!(windows) {
        Some(with_ext.to_ascii_lowercase())
    } else {
        Some(with_ext)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum IndexRequest {
    MakeIndex {
        style: Option<String>,
        flags: Vec<String>,
    },
    Unsupported(String),
}

#[derive(Debug, Default, PartialEq, Eq)]
struct IndexRequests {
    by_idx: BTreeMap<String, IndexRequest>,
    global_unsupported: Option<String>,
}

fn split_command_tokens(cmd: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut in_token = false;
    for ch in cmd.chars() {
        match quote {
            Some(q) if ch == q => quote = None,
            Some(_) => current.push(ch),
            None if ch == '\'' || ch == '"' => {
                quote = Some(ch);
                in_token = true;
            }
            None if ch.is_ascii_whitespace() => {
                if in_token {
                    tokens.push(std::mem::take(&mut current));
                    in_token = false;
                }
            }
            None => {
                current.push(ch);
                in_token = true;
            }
        }
    }
    if in_token {
        tokens.push(current);
    }
    tokens
}

fn extract_log_index_commands(log: &str) -> Vec<String> {
    let lines: Vec<&str> = log.split('\n').map(|l| l.trim_end_matches('\r')).collect();
    let mut commands = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        if let Some(pos) = line.find("runsystem(") {
            let mut joined = line[pos + "runsystem(".len()..].to_owned();
            let mut j = i + 1;
            while !joined.contains(")...") && !joined.contains(')') && j < lines.len() && j - i <= 10
            {
                if lines[j].is_empty() {
                    break;
                }
                joined.push_str(lines[j]);
                j += 1;
            }
            let end = joined.find(")...").or_else(|| joined.find(')'));
            if let Some(end) = end {
                commands.push(joined[..end].trim().to_owned());
            }
            i = j;
            continue;
        }
        if line.contains("Package imakeidx Warning:") {
            let mut block = line.to_owned();
            let mut prev_len = line.len();
            let mut j = i + 1;
            while j < lines.len() && j - i <= 12 {
                let next = lines[j];
                if next.is_empty() {
                    break;
                }
                if let Some(rest) = next.strip_prefix("(imakeidx)") {
                    block.push(' ');
                    block.push_str(rest.trim_start());
                } else {
                    let inside_backtick = block
                        .find('`')
                        .is_some_and(|start| !block[start + 1..].contains('\''));
                    if inside_backtick || prev_len >= 78 {
                        block.push_str(next);
                    } else {
                        break;
                    }
                }
                prev_len = next.len();
                j += 1;
            }
            if let Some(after) = block
                .split_once("Remember to run")
                .map(|(_, rest)| rest)
                .and_then(|rest| rest.split_once('`').map(|(_, rest)| rest))
            {
                if let Some((cmd, _)) = after.split_once('\'') {
                    commands.push(cmd.trim().to_owned());
                }
            }
            i = j;
            continue;
        }
        i += 1;
    }
    commands
}

fn parse_index_command(cmd: &str, requests: &mut IndexRequests) {
    let tokens = split_command_tokens(cmd);
    let Some(first) = tokens.first() else {
        return;
    };
    let program = first
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(first)
        .to_ascii_lowercase();
    let program = program.strip_suffix(".exe").unwrap_or(&program);

    const UNSUPPORTED: [&str; 6] = [
        "xindy",
        "texindy",
        "truexindy",
        "mendex",
        "upmendex",
        "splitindex",
    ];
    if UNSUPPORTED.contains(&program) {
        let warning = format!(
            "The preview does not run `{program}` to build indices; run a full build to generate this index"
        );
        let target = if program == "splitindex" {
            None
        } else {
            tokens
                .iter()
                .rev()
                .find(|t| !t.starts_with('-') && t.to_ascii_lowercase().ends_with(".idx"))
                .or_else(|| {
                    if tokens.len() >= 2 {
                        let last = &tokens[tokens.len() - 1];
                        let prev = &tokens[tokens.len() - 2];
                        let prev_takes_arg = matches!(
                            prev.as_str(),
                            "-L" | "-M" | "-C" | "-I" | "-o" | "-t" | "-s"
                        );
                        (!last.starts_with('-') && !prev_takes_arg).then_some(last)
                    } else {
                        None
                    }
                })
                .and_then(|t| normalize_idx_key(t))
        };
        match target {
            Some(key) => {
                requests
                    .by_idx
                    .insert(key, IndexRequest::Unsupported(warning));
            }
            None => {
                if requests.global_unsupported.is_none() {
                    requests.global_unsupported = Some(warning);
                }
            }
        }
        return;
    }

    if program != "makeindex" {
        return;
    }

    let mut style: Option<String> = None;
    let mut unsafe_style: Option<String> = None;
    let mut flags: Vec<String> = Vec::new();
    let mut target: Option<String> = None;
    let mut idx = 1;
    while idx < tokens.len() {
        let tok = &tokens[idx];
        if tok == "-s" {
            if let Some(next) = tokens.get(idx + 1) {
                if is_safe_index_style(next) {
                    style = Some(next.clone());
                } else {
                    unsafe_style = Some(next.clone());
                }
                idx += 2;
            } else {
                unsafe_style = Some(String::new());
                idx += 1;
            }
        } else if let Some(rest) = tok.strip_prefix("-s") {
            if is_safe_index_style(rest) {
                style = Some(rest.to_owned());
            } else {
                unsafe_style = Some(rest.to_owned());
            }
            idx += 1;
        } else if matches!(tok.as_str(), "-c" | "-g" | "-l" | "-r") {
            if !flags.contains(tok) {
                flags.push(tok.clone());
            }
            idx += 1;
        } else if matches!(tok.as_str(), "-o" | "-t" | "-p") {
            idx += 2;
        } else if tok.starts_with('-') {
            idx += 1;
        } else {
            target = Some(tok.clone());
            idx += 1;
        }
    }

    let Some(key) = target.as_deref().and_then(normalize_idx_key) else {
        return;
    };
    if let Some(bad) = unsafe_style {
        let warning = format!(
            "Skipped index style `{bad}` because it is not a safe project-relative path"
        );
        requests
            .by_idx
            .insert(key, IndexRequest::Unsupported(warning));
    } else {
        requests
            .by_idx
            .insert(key, IndexRequest::MakeIndex { style, flags });
    }
}

fn index_requests_from_log(log: &str, main_stem: &str) -> IndexRequests {
    let mut requests = IndexRequests::default();
    for cmd in extract_log_index_commands(log) {
        parse_index_command(&cmd, &mut requests);
    }
    let uses_ltxdoc =
        log.contains("Document Class: ltxdoc") || log.contains("Document Class: l3doc");
    if uses_ltxdoc {
        if let Some(main_key) = normalize_idx_key(main_stem) {
            if !requests.by_idx.contains_key(&main_key) {
                requests.by_idx.insert(
                    main_key,
                    IndexRequest::MakeIndex {
                        style: Some("gind.ist".to_owned()),
                        flags: Vec::new(),
                    },
                );
            }
        }
    }
    requests
}

fn log_loads_imakeidx(log: &str) -> bool {
    log.contains("Package: imakeidx") || unwrap_log_for_search(log).contains("imakeidx.sty")
}

/// Strips TeX `%` line comments while keeping escaped `\%` and `\\` intact.
fn strip_tex_comments(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    for line in src.split_inclusive('\n') {
        let mut chars = line.chars();
        while let Some(ch) = chars.next() {
            if ch == '\\' {
                out.push(ch);
                if let Some(next) = chars.next() {
                    out.push(next);
                }
            } else if ch == '%' {
                if line.ends_with('\n') {
                    out.push('\n');
                }
                break;
            } else {
                out.push(ch);
            }
        }
    }
    out
}

/// Scans a balanced `{...}` group at the start of `s`, returning `(inner, rest)`.
fn scan_braced(s: &str) -> Option<(&str, &str)> {
    if !s.starts_with('{') {
        return None;
    }
    let mut depth = 0usize;
    let mut iter = s.char_indices();
    while let Some((idx, ch)) = iter.next() {
        match ch {
            '\\' => {
                iter.next();
            }
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some((&s[1..idx], &s[idx + 1..]));
                }
            }
            _ => {}
        }
    }
    None
}

/// Scans a balanced `[...]` group at the start of `s` (respecting `{...}` brace
/// protection), returning `(inner, rest)`.
fn scan_bracketed(s: &str) -> Option<(&str, &str)> {
    if !s.starts_with('[') {
        return None;
    }
    let mut brace_depth = 0usize;
    let mut bracket_depth = 0usize;
    let mut iter = s.char_indices();
    while let Some((idx, ch)) = iter.next() {
        match ch {
            '\\' => {
                iter.next();
            }
            '{' => brace_depth += 1,
            '}' => brace_depth = brace_depth.saturating_sub(1),
            '[' if brace_depth == 0 => bracket_depth += 1,
            ']' if brace_depth == 0 => {
                bracket_depth -= 1;
                if bracket_depth == 0 {
                    return Some((&s[1..idx], &s[idx + 1..]));
                }
            }
            _ => {}
        }
    }
    None
}

fn strip_outer_braces(s: &str) -> &str {
    let mut cur = s.trim();
    while let Some((inner, rest)) = scan_braced(cur) {
        if rest.is_empty() {
            cur = inner.trim();
        } else {
            break;
        }
    }
    cur
}

fn split_top_level_commas(s: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut depth = 0usize;
    let mut iter = s.char_indices();
    while let Some((idx, ch)) = iter.next() {
        match ch {
            '\\' => {
                iter.next();
            }
            '{' => depth += 1,
            '}' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                parts.push(&s[start..idx]);
                start = idx + 1;
            }
            _ => {}
        }
    }
    parts.push(&s[start..]);
    parts
}

/// Visits every TeX control word (`\<letters>`) in `src` with the remaining
/// slice immediately after the control word.
fn for_each_tex_macro<'a>(src: &'a str, mut f: impl FnMut(&'a str, &'a str)) {
    let bytes = src.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'\\' {
            i += 1;
            continue;
        }
        let start = i + 1;
        if start >= bytes.len() {
            break;
        }
        if !bytes[start].is_ascii_alphabetic() {
            let ch_len = src[start..].chars().next().map_or(1, char::len_utf8);
            i = start + ch_len;
            continue;
        }
        let mut end = start;
        while end < bytes.len() && bytes[end].is_ascii_alphabetic() {
            end += 1;
        }
        f(&src[start..end], &src[end..]);
        i = end;
    }
}

fn extract_tex_include_targets(stripped_src: &str) -> Vec<String> {
    let mut targets = Vec::new();
    for_each_tex_macro(stripped_src, |name, rest| {
        if name != "input" && name != "include" {
            return;
        }
        if let Some((arg, _)) = scan_braced(rest.trim_start()) {
            let target = arg.trim();
            if !target.is_empty() {
                targets.push(target.to_owned());
            }
        }
    });
    targets
}

/// Parses `imakeidx` `\makeindex[...]` declarations from comment-stripped TeX
/// sources and fills missing entries in `requests` through `parse_index_command`.
fn imakeidx_requests_from_sources(
    sources: &[String],
    main_stem: &str,
    requests: &mut IndexRequests,
) {
    let existing_keys: HashSet<String> = requests.by_idx.keys().cloned().collect();
    for src in sources {
        for_each_tex_macro(src, |name, rest| {
            if name != "makeindex" {
                return;
            }
            let Some((opts, _)) = scan_bracketed(rest.trim_start()) else {
                return;
            };
            let mut idx_name: Option<&str> = None;
            let mut program: Option<&str> = None;
            let mut options: Option<&str> = None;
            for item in split_top_level_commas(opts) {
                let Some((raw_k, raw_v)) = item.split_once('=') else {
                    continue;
                };
                let k = raw_k.trim();
                let v = strip_outer_braces(raw_v);
                match k {
                    "name" if !v.is_empty() => idx_name = Some(v),
                    "program" if !v.is_empty() => program = Some(v),
                    "options" => options = Some(v),
                    _ => {}
                }
            }
            let raw_target = idx_name.unwrap_or(main_stem);
            if raw_target.is_empty() {
                return;
            }
            let target = if Path::new(raw_target)
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("idx"))
            {
                raw_target.to_owned()
            } else {
                format!("{raw_target}.idx")
            };
            let Some(key) = normalize_idx_key(&target) else {
                return;
            };
            if existing_keys.contains(&key) {
                return;
            }
            let prog = program.unwrap_or("makeindex");
            let opts_str = options.unwrap_or("");
            let quoted_target = if target.chars().any(char::is_whitespace) {
                format!("\"{target}\"")
            } else {
                target
            };
            let cmd = if opts_str.is_empty() {
                format!("{prog} {quoted_target}")
            } else {
                format!("{prog} {opts_str} {quoted_target}")
            };
            parse_index_command(&cmd, requests);
        });
    }
}

fn is_safe_index_ext(value: &str) -> bool {
    is_safe_ext_or_tag(value) && !value.bytes().any(|b| b.is_ascii_whitespace())
}

/// Parses CTAN `index` package 4-argument `\newindex`/`\renewindex`
/// declarations (`\newindex[opt]{tag}{raw_ext}{out_ext}{title}`) into
/// `(raw_ext_lower -> out_ext)` pairs.
fn custom_index_extensions_from_sources(sources: &[String]) -> BTreeMap<String, String> {
    let mut pairs = BTreeMap::new();
    for src in sources {
        for_each_tex_macro(src, |name, rest| {
            if name != "newindex" && name != "renewindex" {
                return;
            }
            let mut cur = rest.trim_start();
            if let Some(after_star) = cur.strip_prefix('*') {
                cur = after_star.trim_start();
            }
            if let Some((_, after_opt)) = scan_bracketed(cur) {
                cur = after_opt.trim_start();
            }
            if let Some(after_star) = cur.strip_prefix('*') {
                cur = after_star.trim_start();
            }
            let mut args = [""; 4];
            for slot in &mut args {
                cur = cur.trim_start();
                let Some((arg, after)) = scan_braced(cur) else {
                    return;
                };
                *slot = arg.trim();
                cur = after;
            }
            let raw_ext = args[1].strip_prefix('.').unwrap_or(args[1]).trim();
            let out_ext = args[2].strip_prefix('.').unwrap_or(args[2]).trim();
            if is_safe_index_ext(raw_ext)
                && is_safe_index_ext(out_ext)
                && !raw_ext.eq_ignore_ascii_case("idx")
                && !raw_ext.eq_ignore_ascii_case(out_ext)
            {
                pairs.insert(raw_ext.to_ascii_lowercase(), out_ext.to_owned());
            }
        });
    }
    pairs
}

/// Whether `bytes` contains at least one standard MakeIndex `\indexentry` line
/// (`\indexentry{...}{...}` or `\indexentry {...}{...}`, excluding `splitidx`
/// `\indexentry[tag]{...}`).
fn has_makeindex_entries(bytes: &[u8]) -> bool {
    for line in bytes.split(|&b| b == b'\n') {
        let Ok(text) = std::str::from_utf8(line) else {
            continue;
        };
        let Some(rest) = text.trim_start().strip_prefix("\\indexentry") else {
            continue;
        };
        let after_ws = rest.trim_start_matches([' ', '\t']);
        if let Some((_, after_first)) = scan_braced(after_ws) {
            if scan_braced(after_first.trim_start_matches([' ', '\t'])).is_some() {
                return true;
            }
        }
    }
    false
}

const NON_INDEX_EXTS: [&str; 34] = [
    "aux",
    "log",
    "toc",
    "lof",
    "lot",
    "out",
    "nav",
    "snm",
    "vrb",
    "bcf",
    "bbl",
    "blg",
    "glo",
    "acn",
    "nlo",
    "gls",
    "acr",
    "nls",
    "fls",
    "pdf",
    "xdv",
    "dvi",
    "tex",
    "sty",
    "cls",
    "ind",
    "ilg",
    "synctex",
    "glstex",
    "ist",
    "bib",
    "bst",
    "gz",
    "fdb_latexmk",
];

/// Collects regular files under `directory` whose extension is neither `idx`
/// nor one of `NON_INDEX_EXTS`, as relative paths.
fn candidate_custom_index_files(directory: &Path, below: &Path, found: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(directory).into_iter().flatten().flatten() {
        let path = entry.path();
        let rel = below.join(entry.file_name());
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            candidate_custom_index_files(&path, &rel, found);
        } else if entry.file_type().is_ok_and(|kind| kind.is_file()) {
            if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
                if !ext.eq_ignore_ascii_case("idx")
                    && !NON_INDEX_EXTS.iter().any(|k| ext.eq_ignore_ascii_case(k))
                {
                    found.push(rel);
                }
            }
        }
    }
}

fn format_indexstyle(main: &Path, existing: &str, separator: &str) -> String {
    let mut parts = vec![".".to_owned()];
    if let Some(parent) = main.parent().filter(|p| !p.as_os_str().is_empty()) {
        parts.push(format!(
            "../sources/{}",
            parent.to_string_lossy().replace('\\', "/")
        ));
    }
    parts.push("../sources".to_owned());
    if !existing.is_empty() {
        parts.push(existing.to_owned());
    }
    parts.push(String::new());
    parts.join(separator)
}

fn is_safe_ext_or_tag(value: &str) -> bool {
    !value.is_empty()
        && !value.contains(['/', '\\', '\0'])
        && !value.contains("..")
        && value.bytes().all(|b| b >= 0x20 && b != 0x7f)
}

/// Parses `\@newglossary{<type>}{<log>}{<out>}{<in>}` lines from `.aux` bytes
/// into `(in_ext_lower -> out_ext)` pairs.
fn parse_newglossary_aux(aux: &[u8], pairs: &mut BTreeMap<String, String>) {
    for line in aux.split(|&b| b == b'\n') {
        let Ok(text) = std::str::from_utf8(line) else {
            continue;
        };
        let Some(mut rest) = text.trim().strip_prefix("\\@newglossary") else {
            continue;
        };
        let mut args = [""; 4];
        let mut ok = true;
        for slot in &mut args {
            let Some(after_open) = rest.strip_prefix('{') else {
                ok = false;
                break;
            };
            let Some((arg, after_close)) = after_open.split_once('}') else {
                ok = false;
                break;
            };
            *slot = arg.trim();
            rest = after_close;
        }
        if !ok {
            continue;
        }
        let out_ext = args[2];
        let in_ext = args[3];
        if is_safe_ext_or_tag(in_ext) && is_safe_ext_or_tag(out_ext) {
            pairs.insert(in_ext.to_ascii_lowercase(), out_ext.to_owned());
        }
    }
}

/// Returns `(in_ext_lower -> out_ext)` pairs combining defaults (`glo->gls`,
/// `acn->acr`, `nlo->nls`) with every `\@newglossary` declared in `.aux` files
/// under `build`.
fn glossary_extension_pairs(build: &Path) -> BTreeMap<String, String> {
    let mut pairs = BTreeMap::from([
        ("glo".to_owned(), "gls".to_owned()),
        ("acn".to_owned(), "acr".to_owned()),
        ("nlo".to_owned(), "nls".to_owned()),
    ]);
    let mut aux_files = Vec::new();
    written_files_with_ext(build, Path::new(""), &["aux"], &mut aux_files);
    aux_files.sort();
    for rel in aux_files {
        if let Ok(bytes) = fs::read(build.join(&rel)) {
            parse_newglossary_aux(&bytes, &mut pairs);
        }
    }
    pairs
}

/// Extracts unique `splitidx` tags from `\indexentry[<tag>]{...}` lines.
fn splitidx_tags(idx: &[u8]) -> Vec<String> {
    let mut tags = Vec::new();
    for line in idx.split(|&b| b == b'\n') {
        let Ok(text) = std::str::from_utf8(line) else {
            continue;
        };
        let Some(rest) = text.trim_start().strip_prefix("\\indexentry[") else {
            continue;
        };
        let Some((tag, after)) = rest.split_once(']') else {
            continue;
        };
        let tag = tag.trim();
        if after.starts_with('{') && is_safe_ext_or_tag(tag) && !tags.iter().any(|t| t == tag) {
            tags.push(tag.to_owned());
        }
    }
    tags.sort();
    tags
}

/// Parses `\glsxtr@resource{<opts>}{<basename>}` lines from `.aux` bytes
/// (`glossaries-extra` with `[record]` / `bib2gls`) into deduplicated
/// `<basename>.glstex` file names.
fn parse_glsxtr_resources_aux(aux: &[u8]) -> Vec<String> {
    let mut resources = Vec::new();
    for line in aux.split(|&b| b == b'\n') {
        let Ok(text) = std::str::from_utf8(line) else {
            continue;
        };
        let Some(rest) = text.trim_start().strip_prefix("\\glsxtr@resource") else {
            continue;
        };
        let Some((_, after_opts)) = scan_braced(rest.trim_start()) else {
            continue;
        };
        let Some((raw_base, _)) = scan_braced(after_opts.trim_start()) else {
            continue;
        };
        let base = raw_base.trim();
        let base = if base.len() >= 7 && base[base.len() - 7..].eq_ignore_ascii_case(".glstex") {
            &base[..base.len() - 7]
        } else {
            base
        };
        if is_safe_index_ext(base) {
            let file_name = format!("{base}.glstex");
            if !resources.contains(&file_name) {
                resources.push(file_name);
            }
        }
    }
    resources
}

/// Detects non-whitespace glossary/nomenclature inputs (`.glo`/`.acn`/`.nlo`
/// plus any custom `\@newglossary` extensions declared in `.aux`) and
/// `glossaries-extra` `[record]` (`bib2gls` `\glsxtr@resource`) `.glstex`
/// files whose corresponding output file is missing and requested in the pass
/// log.
fn unserved_glossaries(build: &Path, main_dir: &Path, log: &str) -> Option<String> {
    let pairs = glossary_extension_pairs(build);
    let exts: Vec<&str> = pairs.keys().map(String::as_str).collect();
    let mut inputs = Vec::new();
    written_files_with_ext(build, Path::new(""), &exts, &mut inputs);
    inputs.sort();
    let unwrapped = unwrap_log_for_search(log);
    let mut missing = Vec::new();
    for rel in inputs {
        let Some(ext) = rel.extension().and_then(|e| e.to_str()) else {
            continue;
        };
        let Some(out_ext) = pairs.get(&ext.to_ascii_lowercase()) else {
            continue;
        };
        let has_entries = fs::read(build.join(&rel))
            .is_ok_and(|bytes| bytes.iter().any(|b| !b.is_ascii_whitespace()));
        if !has_entries {
            continue;
        }
        let rel_out = rel.with_extension(out_ext);
        if main_dir.join(&rel_out).is_file() || build.join(&rel_out).is_file() {
            continue;
        }
        let out_name = rel_out.to_string_lossy().replace('\\', "/");
        if unwrapped.contains(&format!("No file {out_name}."))
            || unwrapped.contains(&format!("No file ./{out_name}."))
        {
            if !missing.contains(&out_name) {
                missing.push(out_name);
            }
        }
    }
    let mut aux_files = Vec::new();
    written_files_with_ext(build, Path::new(""), &["aux"], &mut aux_files);
    aux_files.sort();
    for rel_aux in aux_files {
        let Ok(bytes) = fs::read(build.join(&rel_aux)) else {
            continue;
        };
        let parent = rel_aux.parent().filter(|p| !p.as_os_str().is_empty());
        for glstex in parse_glsxtr_resources_aux(&bytes) {
            let rel_out = match parent {
                Some(p) => p.join(&glstex),
                None => PathBuf::from(&glstex),
            };
            if main_dir.join(&rel_out).is_file() || build.join(&rel_out).is_file() {
                continue;
            }
            let out_name = rel_out.to_string_lossy().replace('\\', "/");
            let requested = unwrapped.contains(&format!("No file `{out_name}'"))
                || unwrapped.contains(&format!("No file '{out_name}'"))
                || unwrapped.contains(&format!("No file `./{out_name}'"))
                || unwrapped.contains(&format!("No file './{out_name}'"))
                || unwrapped.contains(&format!("No file {out_name}."))
                || unwrapped.contains(&format!("No file ./{out_name}."));
            if requested && !missing.contains(&out_name) {
                missing.push(out_name);
            }
        }
    }
    if missing.is_empty() {
        return None;
    }
    missing.sort();
    let list = missing.join(", ");
    Some(format!(
        "The preview does not build glossaries or nomenclature ({list}); these sections stay empty until a full build has written these files"
    ))
}

/// Detects secondary `.aux` files in `build` (excluding `<main_stem>.aux`)
/// containing `\bibdata{` whose `<job>.bbl` TeX asked for in vain or wrote as a
/// stub without `\bibitem` (`multibib`, `bibunits`, `chapterbib`, `bibtopic`).
/// An author-supplied `<job>.bbl` in `main_dir` suppresses the warning, and an
/// `\include`d chapter `.aux` whose `.bbl` TeX did not request belongs to the
/// main bibliography.
fn unserved_bibliographies(
    build: &Path,
    main_dir: &Path,
    main_stem: &str,
    log: &str,
) -> Option<String> {
    let mut aux_files = Vec::new();
    written_files_with_ext(build, Path::new(""), &["aux"], &mut aux_files);
    if aux_files.is_empty() {
        return None;
    }
    aux_files.sort();
    let main_aux = format!("{main_stem}.aux");
    let unwrapped = unwrap_log_for_search(log);
    let mut missing = Vec::new();
    for rel in aux_files {
        let rel_norm = rel.to_string_lossy().replace('\\', "/");
        let is_main = if cfg!(windows) {
            rel_norm.eq_ignore_ascii_case(&main_aux)
        } else {
            rel_norm == main_aux
        };
        if is_main {
            continue;
        }
        let Ok(aux_bytes) = fs::read(build.join(&rel)) else {
            continue;
        };
        if !aux_bytes
            .split(|&b| b == b'\n')
            .any(|line| line.starts_with(b"\\bibdata{"))
        {
            continue;
        }
        let rel_bbl = rel.with_extension("bbl");
        // An author-supplied `.bbl` beside the document serves this bibliography.
        if main_dir.join(&rel_bbl).is_file() {
            continue;
        }
        let bbl_name = rel_bbl.to_string_lossy().replace('\\', "/");
        let build_bbl = build.join(&rel_bbl);
        let unserved = if build_bbl.is_file() {
            let has_refs = fs::read(&build_bbl)
                .is_ok_and(|bytes| bytes.windows(8).any(|w| w == b"\\bibitem"));
            !has_refs
                && (unwrapped.contains(&format!("({bbl_name}"))
                    || unwrapped.contains(&format!("(./{bbl_name}"))
                    || unwrapped.contains(&format!("/{bbl_name}"))
                    || unwrapped.contains(&format!("No file {bbl_name}."))
                    || unwrapped.contains(&format!("No file ./{bbl_name}."))
                    || log_opened_output(log, rel_bbl.as_os_str()))
        } else {
            unwrapped.contains(&format!("No file {bbl_name}."))
                || unwrapped.contains(&format!("No file ./{bbl_name}."))
        };
        if unserved && !missing.contains(&bbl_name) {
            missing.push(bbl_name);
        }
    }
    if missing.is_empty() {
        return None;
    }
    missing.sort();
    let files = missing.join(", ");
    Some(format!(
        "The preview builds only the main bibliography; citations and lists from {files} stay empty until a full build has written these files"
    ))
}

fn log_needs_bibliography_rerun(log: &str, bbl_name: &str) -> bool {
    const PATTERNS: [&str; 6] = [
        "There were undefined citations",
        "Citation `",
        "Citation '",
        "Please (re)run Biber",
        "Please (re)run BibTeX",
        "Empty bibliography",
    ];
    if PATTERNS.iter().any(|p| log.contains(p)) {
        return true;
    }
    let unwrapped = unwrap_log_for_search(log);
    let bbl_norm = bbl_name.replace('\\', "/");
    unwrapped.contains(&format!("No file {bbl_norm}"))
        || unwrapped.contains(&format!("No file ./{bbl_norm}"))
}

fn parse_bibdata_names(aux: &[u8]) -> Vec<String> {
    let mut names = Vec::new();
    for line in aux.split(|&b| b == b'\n') {
        let Ok(text) = std::str::from_utf8(line) else {
            continue;
        };
        let Some(rest) = text
            .trim_end_matches('\r')
            .strip_prefix("\\bibdata{")
            .and_then(|s| s.strip_suffix('}'))
        else {
            continue;
        };
        for name in rest.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            names.push(name.to_owned());
        }
    }
    names
}

fn parse_bcf_datasources(bcf: &str) -> Vec<String> {
    let mut sources = Vec::new();
    for chunk in bcf.split("<bcf:datasource").skip(1) {
        let Some((_, after_open)) = chunk.split_once('>') else {
            continue;
        };
        let Some((value, _)) = after_open.split_once("</bcf:datasource>") else {
            continue;
        };
        let decoded = value
            .trim()
            .replace("&amp;", "&")
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&quot;", "\"")
            .replace("&apos;", "'");
        if !decoded.is_empty() {
            sources.push(decoded);
        }
    }
    sources
}

/// Whether `log` records TeX opening `name` for output (`\openoutN = \`name'.`
/// in pdfTeX/XeTeX or `\openoutN = name` in LuaTeX).
fn log_opened_output(log: &str, name: &OsStr) -> bool {
    let name = name.to_string_lossy();
    log.lines().any(|line| {
        let Some(rest) = line.strip_prefix("\\openout") else {
            return false;
        };
        let Some((_, raw_target)) = rest.split_once(" = ") else {
            return false;
        };
        let target = raw_target
            .strip_prefix('`')
            .and_then(|s| s.strip_suffix("'."))
            .unwrap_or(raw_target.trim_end());
        let target = target.trim_matches('"');
        let target = target
            .strip_prefix("./")
            .or_else(|| target.strip_prefix(".\\"))
            .unwrap_or(target);
        if cfg!(windows) {
            target.eq_ignore_ascii_case(&name)
        } else {
            target == name.as_ref()
        }
    })
}

fn canonical(path: &Path) -> io::Result<PathBuf> {
    path.canonicalize().map(tex_path)
}

struct Config {
    root: PathBuf,
    main: PathBuf,
    out: PathBuf,
    /// An explicit executable (`--engine`, `PITEX_PREVIEW_TEX_ENGINE`).
    engine: Option<OsString>,
    /// The build command's engine the app passes, as to the Unix helper.
    program: Option<String>,
}

fn config() -> Result<Config, String> {
    let mut root = None;
    let mut main = None;
    let mut out = None;
    let mut engine = std::env::var_os("PITEX_PREVIEW_TEX_ENGINE");
    let mut args = std::env::args_os().skip(1);
    while let Some(arg) = args.next() {
        let value = args
            .next()
            .ok_or_else(|| format!("Missing value for {}", arg.to_string_lossy()))?;
        match arg.to_str() {
            Some("--root") => root = Some(PathBuf::from(value)),
            Some("--main") => main = Some(PathBuf::from(value)),
            Some("--out") => out = Some(PathBuf::from(value)),
            Some("--engine") => engine = Some(value),
            Some("--cache") => {} // Formats belong to the installed TeX distribution.
            _ => return Err(format!("Unknown option: {}", arg.to_string_lossy())),
        }
    }
    let root = canonical(&root.ok_or("--root is required")?).map_err(|e| e.to_string())?;
    let supplied_main = main.ok_or("--main is required")?;
    let main_path = canonical(&root.join(&supplied_main)).map_err(|e| e.to_string())?;
    let main = main_path
        .strip_prefix(&root)
        .map_err(|_| "Main file must be inside the project")?
        .to_path_buf();
    if !main_path.is_file() {
        return Err("Main file is not a file".into());
    }
    let out = out.ok_or("--out is required")?;
    fs::create_dir_all(&out).map_err(|e| e.to_string())?;
    let out = canonical(&out).map_err(|e| e.to_string())?;
    if out == root || root.starts_with(&out) {
        return Err("Session output must not contain the project".into());
    }
    Ok(Config {
        root,
        main,
        out,
        engine,
        program: std::env::var("PITEX_PREVIEW_PROGRAM")
            .ok()
            .filter(|p| matches!(p.as_str(), "pdflatex" | "xelatex" | "lualatex")),
    })
}

/// `% !TEX program = x` or `% !TEX TS-program = x` among the leading comment
/// lines, as the Unix engine reads it.
fn magic_program(source: &str) -> Option<String> {
    let source = source.strip_prefix('\u{feff}').unwrap_or(source);
    for line in source.lines() {
        let line = line.trim().to_ascii_lowercase();
        if line.is_empty() {
            continue;
        }
        let comment = line.strip_prefix('%')?;
        let Some(rest) = comment.trim_start().strip_prefix("!tex") else {
            continue;
        };
        let rest = rest.trim_start();
        let rest = rest.strip_prefix("ts-").unwrap_or(rest);
        let Some(value) = rest
            .strip_prefix("program")
            .and_then(|r| r.trim_start().strip_prefix('='))
        else {
            continue;
        };
        return value.split_whitespace().next().map(str::to_string);
    }
    None
}

fn relative_inside(root: &Path, path: &Path) -> Result<PathBuf, String> {
    let rel = path
        .strip_prefix(root)
        .map_err(|_| "Override is outside the project".to_string())?;
    if rel.as_os_str().is_empty()
        || rel
            .components()
            .any(|c| !matches!(c, Component::Normal(_) | Component::CurDir))
    {
        return Err("Override must name a project file without parent traversal".into());
    }
    Ok(rel.to_path_buf())
}

/// Existing files resolve through symlinks; new buffers use a lexical path
/// inside the canonical project. Never let an override escape the snapshot.
/// Returns the canonical relative path and, when different, the validated
/// lexical relative path so case-only renames retire the previous spelling.
fn relative_aliases(root: &Path, supplied: &str) -> Result<(PathBuf, Option<PathBuf>), String> {
    let path = PathBuf::from(supplied);
    let path = if path.is_absolute() {
        path
    } else {
        root.join(path)
    };
    let lexical = tex_path(path.clone());
    let resolved = canonical(&path).unwrap_or_else(|_| lexical.clone());
    let canonical_rel = relative_inside(root, &resolved)?;
    let lexical_rel = relative_inside(root, &lexical)
        .ok()
        .filter(|rel| rel != &canonical_rel);
    Ok((canonical_rel, lexical_rel))
}

fn fold_path(path: &Path) -> String {
    path.to_string_lossy().to_lowercase()
}

fn is_folded_alias(path: &Path, files: &HashSet<String>, dirs: &HashSet<String>) -> bool {
    if !files.is_empty() && files.contains(&fold_path(path)) {
        return true;
    }
    if !dirs.is_empty() {
        return path
            .ancestors()
            .any(|ancestor| !ancestor.as_os_str().is_empty() && dirs.contains(&fold_path(ancestor)));
    }
    false
}

#[derive(Clone, PartialEq, Eq)]
enum Stamp {
    Disk(u64, Option<SystemTime>),
    Buffer(String),
}

/// One project-relative name in the source snapshot.
#[derive(Clone, PartialEq, Eq)]
enum Entry {
    Directory,
    File(Stamp),
}

#[derive(Clone, PartialEq, Eq)]
struct IndexCacheKey {
    out_rel: PathBuf,
    style_arg: Option<String>,
    style_file_bytes: Option<Vec<u8>>,
    flags: Vec<String>,
    idx_bytes: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct BibSignature {
    tool: &'static str,
    control: Vec<u8>,
    local_files: BTreeMap<PathBuf, Vec<u8>>,
    external_files: BTreeMap<String, Option<Vec<u8>>>,
    supplied_bbl: Option<Vec<u8>>,
}

struct Running {
    tree: ProcessTree,
    generation: u64,
    /// The TeX pass this run is, or precedes when it is the bibliography tool.
    pass: u8,
    bibliography: bool,
    /// The build `.bbl` bytes as they existed before pass 1 started.
    bbl_before: Option<Vec<u8>>,
    /// Whether pass 1's TeX itself wrote `build/<job>.bbl` in this generation.
    tex_wrote_bbl: bool,
    /// Bibliography signature computed after pass 1 for this bibliography run.
    bib_signature: Option<BibSignature>,
    /// Whether pass 1 already requires a second TeX pass regardless of `.bbl`.
    pass1_rerun: bool,
    /// Whether pass 1 exited cleanly (for setting `warm` / `last_duration` when skipping pass 2).
    pass1_succeeded: bool,
    /// Whether pass 1's log explicitly reported undefined citations / missing `.bbl`.
    pass1_bib_rerun: bool,
    /// The contents lists and `.aux` values as this run found them.
    lists: BTreeMap<String, Vec<u8>>,
    /// The `.tex` files the paper wrote before this run.
    inputs: BTreeMap<String, Vec<u8>>,
    /// How many figures were converted before this run.
    figures: usize,
    started: Instant,
    total_started: Instant,
}

struct PublicationStage(PathBuf);
impl Drop for PublicationStage {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Session {
    cfg: Config,
    overrides: BTreeMap<PathBuf, String>,
    materialized: HashMap<PathBuf, Entry>,
    generation: u64,
    pending: bool,
    running: Option<Running>,
    completed: Option<(u64, Instant)>,
    publications: BTreeMap<u64, PathBuf>,
    seq: u64,
    // A source change invalidates a previous compiler output, so outputs are
    // reset for every new generation. Auxiliaries (.aux, .toc, .out) are kept
    // only after a pass that exited cleanly; a killed pass can truncate them.
    // `warm` names the engine that wrote them; another engine starts cold.
    work: PathBuf,
    build: PathBuf,
    warm: Option<OsString>,
    warm_start: bool,
    /// Whether `build/<job>.bbl` currently on disk was written by TeX itself
    /// (e.g. `filecontents*`) rather than BibTeX/Biber, so warm starts remove
    /// it before pass 1 and let TeX regenerate it fresh.
    bbl_written_by_tex: bool,
    /// Cached inputs to `makeindex` per relative index input path in `build`.
    index_cache: BTreeMap<PathBuf, IndexCacheKey>,
    /// Custom index output files generated by `build_indices` (`rel_out -> rel_raw`).
    generated_index_outputs: BTreeMap<PathBuf, PathBuf>,
    /// Signature of the last successful bibliography run whose `.bbl` is in `build`.
    last_bib_signature: Option<BibSignature>,
    /// User-visible preview warnings for the current generation.
    warnings: Vec<String>,
    /// How long the last successful generation took, from its first pass.
    last_duration: Option<Duration>,
    /// The pages of the pass set aside, and of a restored one: the log of the
    /// fatal pass after it does not tell.
    finished_pages: usize,
    restored_pages: Option<usize>,
}

impl Session {
    fn new(cfg: Config) -> Self {
        Self {
            work: cfg.out.join("sources"),
            build: cfg.out.join("build"),
            warm: None,
            warm_start: false,
            bbl_written_by_tex: false,
            index_cache: BTreeMap::new(),
            generated_index_outputs: BTreeMap::new(),
            last_bib_signature: None,
            warnings: Vec::new(),
            last_duration: None,
            finished_pages: 0,
            restored_pages: None,
            cfg,
            overrides: BTreeMap::new(),
            materialized: HashMap::new(),
            generation: 0,
            pending: false,
            running: None,
            completed: None,
            publications: BTreeMap::new(),
            seq: 0,
        }
    }

    fn push_warning(&mut self, warning: String) {
        if !self.warnings.contains(&warning) {
            self.warnings.push(warning);
        }
    }

    fn request(&mut self, request: Value) -> bool {
        match request["op"].as_str() {
            Some("quit") => return false,
            Some("release") => {
                if let Some(dir) = request["seq"]
                    .as_u64()
                    .and_then(|seq| self.publications.remove(&seq))
                {
                    let _ = fs::remove_dir_all(dir);
                }
            }
            Some("update") => {
                let Some(generation) = request["generation"]
                    .as_u64()
                    .filter(|g| *g > self.generation)
                else {
                    error("protocol", "Update generation must increase");
                    return true;
                };
                let result = (|| -> Result<_, String> {
                    let files = request["files"]
                        .as_array()
                        .ok_or("files must be an array")?;
                    let closed = request["closed"]
                        .as_array()
                        .ok_or("closed must be an array")?;
                    let mut replacements = Vec::new();
                    let mut removals = Vec::new();
                    for file in files {
                        let path = file["path"].as_str().ok_or("file.path must be a string")?;
                        let text = file["text"].as_str().ok_or("file.text must be a string")?;
                        let (canonical_rel, lexical_rel) = relative_aliases(&self.cfg.root, path)?;
                        replacements.push((canonical_rel, lexical_rel, text.to_owned()));
                    }
                    for path in closed {
                        removals.push(relative_aliases(
                            &self.cfg.root,
                            path.as_str().ok_or("closed path must be a string")?,
                        )?);
                    }
                    Ok((replacements, removals))
                })();
                let (replacements, removals) = match result {
                    Ok(delta) => delta,
                    Err(message) => {
                        error("protocol", message);
                        return true;
                    }
                };
                for (path, lexical) in removals {
                    self.retire_override(&path, lexical.as_deref());
                }
                for (path, lexical, text) in replacements {
                    self.retire_override(&path, lexical.as_deref());
                    self.overrides.insert(path, text);
                }
                self.generation = generation;
                self.pending = true;
                self.cancel_if_superseded();
            }
            _ => error("protocol", "Unknown request operation"),
        }
        true
    }

    /// Retires the canonical key, its previously validated lexical spelling,
    /// and any existing override whose path canonicalizes to the same file,
    /// while preserving genuinely distinct paths.
    fn retire_override(&mut self, canonical_rel: &Path, lexical_rel: Option<&Path>) {
        self.overrides.remove(canonical_rel);
        if let Some(lexical) = lexical_rel {
            self.overrides.remove(lexical);
        }
        if self.overrides.is_empty() {
            return;
        }
        let target = self.cfg.root.join(canonical_rel);
        let aliases: Vec<PathBuf> = self
            .overrides
            .keys()
            .filter(|key| {
                canonical(&self.cfg.root.join(key))
                    .ok()
                    .is_some_and(|resolved| resolved == target)
            })
            .cloned()
            .collect();
        for alias in aliases {
            self.overrides.remove(&alias);
        }
    }

    /// Dropping the tree kills the compiler and every child before its
    /// output directory can be reset or sources can be changed. A run that
    /// is on time finishes and publishes first; one far over the last
    /// generation's time is likely stuck, so a newer generation replaces it.
    /// Each pass is timed by itself: a document with an error is redone cold in
    /// several passes, and typing on must not keep it from ever publishing.
    fn cancel_if_superseded(&mut self) {
        let Some(run) = &self.running else { return };
        if superseded(run.started.elapsed(), self.last_duration) {
            self.stop_run();
        }
    }

    /// The figure PDFs `repstopdf` finished stay for the next generation; the one
    /// it was writing when it was killed looks newer than its figure, so it goes.
    fn stop_run(&mut self) {
        self.running = None;
        for figure in self.converted_figures() {
            let unfinished = fs::read(&figure)
                .is_ok_and(|pdf| !pdf[pdf.len().saturating_sub(1024)..].windows(5).any(|bytes| bytes == b"%%EOF"));
            if unfinished {
                let _ = remove_file_if_present(&figure);
            }
        }
    }

    fn converted_figures(&self) -> impl Iterator<Item = PathBuf> + '_ {
        self.materialized.keys().filter_map(|path| self.converted_figure(path)).flatten().map(|figure| self.work.join(figure))
    }

    /// Where the PDF made of the EPS figure `path` is in the snapshot: beside it,
    /// or beside the paper with the `epstopdf` option `outdir=./`.
    fn converted_figure(&self, path: &Path) -> Option<[PathBuf; 2]> {
        let extension = path.extension()?.to_str().filter(|e| e.eq_ignore_ascii_case("eps"))?;
        let mut name = path.file_stem()?.to_os_string();
        name.push(format!("-{extension}-converted-to.pdf"));
        Some([path.with_file_name(&name), self.main_parent().unwrap_or(Path::new("")).join(name)])
    }

    /// A file or folder that cannot be read (one another program holds open
    /// alone, a system folder) is left out; if TeX needs it, TeX's own
    /// message names it (R11W-06).
    fn snapshot_directory(&self, directory: &Path, walk: &mut Walk) -> io::Result<()> {
        walk.directories += 1;
        walk.check()?;
        let entries = match fs::read_dir(directory) {
            Ok(entries) => entries,
            Err(error) if directory == self.cfg.root => return Err(error),
            Err(_) => return Ok(()),
        };
        for entry in entries {
            let Ok(entry) = entry else { continue };
            walk.entries += 1;
            walk.check()?;
            let path = entry.path();
            let relative = path.strip_prefix(&self.cfg.root).unwrap().to_path_buf();
            let name = entry.file_name();
            if matches!(
                name.to_str(),
                Some(
                    ".git"
                        | ".hg"
                        | ".svn"
                        | ".pitex-live"
                        | ".pitex-preview"
                        | "node_modules"
                        | ".venv"
                        | "venv"
                        | "__pycache__"
                )
            ) || path.starts_with(&self.cfg.out)
                // TeX for Windows starts `cmd.exe` from the paper's own folder
                // if there is one; no paper needs a program.
                || path.extension().is_some_and(|e| e.eq_ignore_ascii_case("exe"))
            {
                continue;
            }
            let Ok(kind) = entry.file_type() else { continue };
            // Do not traverse directory symlinks/junctions (cycles and large
            // unrelated trees). File symlinks are materialized as normal files.
            if kind.is_dir() && !kind.is_symlink() {
                self.snapshot_directory(&path, walk)?;
                walk.tree.insert(relative, Entry::Directory);
            } else if path.is_file() {
                // Under the canonical root only a symlink can resolve elsewhere.
                let canonical_relative = kind
                    .is_symlink()
                    .then(|| canonical(&path).ok())
                    .flatten()
                    .and_then(|path| {
                        path.strip_prefix(&self.cfg.root)
                            .ok()
                            .map(Path::to_path_buf)
                    });
                // A file symlink is materialized in the snapshot. Every
                // alias must use the override for its canonical target.
                let override_text = self.overrides.get(&relative).or_else(|| {
                    canonical_relative
                        .as_ref()
                        .and_then(|path| self.overrides.get(path))
                });
                let stamp = match override_text {
                    Some(text) => {
                        walk.bytes += text.len() as u64;
                        Stamp::Buffer(text.clone())
                    }
                    None => {
                        let Ok(meta) = fs::metadata(&path) else { continue };
                        walk.bytes += meta.len();
                        Stamp::Disk(meta.len(), meta.modified().ok())
                    }
                };
                walk.check()?;
                walk.tree.insert(relative, Entry::File(stamp));
            }
        }
        Ok(())
    }

    fn snapshot(&mut self) -> io::Result<()> {
        fs::create_dir_all(&self.work)?;
        let mut walk = Walk::default();
        self.snapshot_directory(&self.cfg.root, &mut walk)?;
        let mut tree = walk.tree;
        // A buffer with no file on disk brings its folders along; a directory
        // on disk keeps its name.
        for (path, text) in &self.overrides {
            for folder in path.ancestors().skip(1) {
                if !folder.as_os_str().is_empty() {
                    tree.entry(folder.to_path_buf()).or_insert(Entry::Directory);
                }
            }
            tree.entry(path.clone())
                .or_insert_with(|| Entry::File(Stamp::Buffer(text.clone())));
        }
        // A name that is gone, or changed between file and directory, leaves
        // the snapshot before anything is written in its place.
        let stale: Vec<_> = self
            .materialized
            .iter()
            .filter(|(path, old)| {
                tree.get(*path).map(std::mem::discriminant) != Some(std::mem::discriminant(*old))
            })
            .map(|(path, _)| path.clone())
            .collect();
        let mut stale_files = HashSet::new();
        let mut stale_dirs = HashSet::new();
        for path in stale {
            let target = self.work.join(&path);
            let removed = match self.materialized[&path] {
                Entry::Directory => {
                    stale_dirs.insert(fold_path(&path));
                    fs::remove_dir_all(target)
                }
                Entry::File(_) => {
                    stale_files.insert(fold_path(&path));
                    remove_file_if_present(&target)
                }
            };
            match removed {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
            self.materialized.remove(&path);
        }
        if !stale_files.is_empty() || !stale_dirs.is_empty() {
            self.materialized
                .retain(|path, _| !is_folded_alias(path, &stale_files, &stale_dirs));
        }
        if !self.materialized.is_empty() {
            let mut changed_files = HashSet::new();
            for (path, entry) in &tree {
                if matches!(entry, Entry::File(_)) && self.materialized.get(path) != Some(entry) {
                    changed_files.insert(fold_path(path));
                    // TeX compares dates in whole seconds. Without its old PDF
                    // a changed figure is converted again in any case; one the
                    // project has is copied anew below.
                    for converted in self.converted_figure(path).into_iter().flatten() {
                        let _ = remove_file_if_present(&self.work.join(&converted));
                        changed_files.insert(fold_path(&converted));
                    }
                }
            }
            if !changed_files.is_empty() {
                self.materialized.retain(|path, entry| {
                    !matches!(entry, Entry::File(_))
                        || tree.get(path) != Some(entry)
                        || !changed_files.contains(&fold_path(path))
                });
            }
        }
        // A directory sorts before the names inside it.
        for (path, entry) in tree {
            if self.materialized.get(&path) == Some(&entry) {
                continue;
            }
            let target = self.work.join(&path);
            match &entry {
                Entry::Directory => fs::create_dir_all(&target)?,
                Entry::File(Stamp::Buffer(text)) => {
                    remove_file_if_present(&target)?;
                    fs::write(&target, text)?;
                }
                Entry::File(Stamp::Disk(..)) => {
                    // Remove any prior target and stream into a fresh normal
                    // file so Windows hidden/read-only/system attributes from
                    // the project file are never copied onto the snapshot.
                    remove_file_if_present(&target)?;
                    if !copy_readable(&self.cfg.root.join(&path), &target)? {
                        self.materialized.remove(&path);
                        continue;
                    }
                }
            }
            self.materialized.insert(path, entry);
        }
        self.warnings.clear();
        self.warm_start = self.warm.take() == Some(self.engine());
        if self.warm_start {
            // A stale log or PDF must never be published for this generation,
            // and an old .bcf would start Biber after biblatex is dropped.
            for extension in ["pdf", "log", "synctex", "synctex.gz", "bcf"] {
                remove_file_if_present(&self.artifact(extension))?;
            }
            fs::create_dir_all(&self.build)?;
            if self.bbl_written_by_tex {
                remove_file_if_present(&self.artifact("bbl"))?;
                self.bbl_written_by_tex = false;
                self.last_bib_signature = None;
            }
            // TeX writes the inputs and databases it still needs again; one the
            // paper no longer writes must not be read or hide the project's.
            let glossary_pairs = glossary_extension_pairs(&self.build);
            let extra_glossary_exts: Vec<&str> =
                glossary_pairs.keys().map(String::as_str).collect();
            remove_written_inputs(&self.build)?;
            remove_written_idx_logs(&self.build, &extra_glossary_exts)?;
            // Remove previously tracked custom raw index inputs so a warm edit
            // that drops a secondary index does not leave stale `.adx` files behind.
            for rel_raw in self.generated_index_outputs.values() {
                remove_file_if_present(&self.build.join(rel_raw))?;
            }
            // Preserve `build/*.ind` across warm starts, except any now shadowed
            // by an author-supplied `.ind` beside the document.
            let mut build_inds = Vec::new();
            written_files_with_ext(&self.build, Path::new(""), &["ind"], &mut build_inds);
            for rel_ind in build_inds {
                if self.main_dir().join(&rel_ind).is_file() {
                    remove_file_if_present(&self.build.join(&rel_ind))?;
                    self.index_cache.remove(&rel_ind.with_extension("idx"));
                }
            }
            // Preserve generated custom index outputs across warm starts too,
            // except any now shadowed by an author-supplied file.
            let shadowed_custom: Vec<(PathBuf, PathBuf)> = self
                .generated_index_outputs
                .iter()
                .filter(|(rel_out, _)| self.main_dir().join(rel_out).is_file())
                .map(|(out, raw)| (out.clone(), raw.clone()))
                .collect();
            for (rel_out, rel_raw) in shadowed_custom {
                remove_file_if_present(&self.build.join(&rel_out))?;
                self.index_cache.remove(&rel_raw);
                self.generated_index_outputs.remove(&rel_out);
            }
            self.mirror_build_directories()
        } else {
            self.clear_build()
        }
    }

    fn main_parent(&self) -> Option<&Path> {
        self.cfg
            .main
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
    }

    fn main_dir(&self) -> PathBuf {
        match self.main_parent() {
            Some(parent) => self.work.join(parent),
            None => self.work.clone(),
        }
    }

    /// Mirror snapshot subdirectories under `build` so `\include{folder/file}`
    /// can create `<build>/folder/file.aux` under `-output-directory`.
    fn mirror_build_directories(&self) -> io::Result<()> {
        let base = self.main_parent().unwrap_or_else(|| Path::new(""));
        for (path, entry) in &self.materialized {
            if !matches!(entry, Entry::Directory) {
                continue;
            }
            if let Ok(rel) = path.strip_prefix(base) {
                if !rel.as_os_str().is_empty() {
                    fs::create_dir_all(self.build.join(rel))?;
                }
            }
        }
        Ok(())
    }

    fn clear_build(&mut self) -> io::Result<()> {
        self.bbl_written_by_tex = false;
        self.index_cache.clear();
        self.generated_index_outputs.clear();
        self.last_bib_signature = None;
        self.warnings.clear();
        match fs::remove_dir_all(&self.build) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        fs::create_dir_all(&self.build)?;
        self.mirror_build_directories()
    }

    /// The executable for this generation; only the allowlisted names come
    /// from the app or the document.
    fn engine(&self) -> OsString {
        if let Some(engine) = &self.cfg.engine {
            return engine.clone();
        }
        if let Some(program) = &self.cfg.program {
            return program.into();
        }
        let source = fs::read(self.work.join(&self.cfg.main)).unwrap_or_default();
        match magic_program(&String::from_utf8_lossy(&source)).as_deref() {
            Some("pdflatex") => "pdflatex".into(),
            Some("lualatex") => "lualatex".into(),
            _ => "xelatex".into(),
        }
    }

    fn is_lualatex(&self) -> bool {
        let engine = self.engine();
        let name = Path::new(&engine)
            .file_name()
            .unwrap_or(engine.as_os_str())
            .to_string_lossy()
            .to_ascii_lowercase();
        let stem = name.strip_suffix(".exe").unwrap_or(&name);
        stem == "lualatex"
    }

    /// Collects comment-stripped TeX sources reachable from `main` via
    /// `\input{...}` and `\include{...}` within `self.work`, bounded by depth
    /// and file count.
    fn collect_active_tex_sources(&self) -> Vec<String> {
        const MAX_FILES: usize = 64;
        const MAX_DEPTH: usize = 16;

        let Ok(work_canon) = canonical(&self.work) else {
            return Vec::new();
        };
        let main_path = self.work.join(&self.cfg.main);
        let Ok(main_canon) = canonical(&main_path) else {
            return Vec::new();
        };
        if !main_canon.starts_with(&work_canon) {
            return Vec::new();
        }
        let main_dir = self.main_dir();
        let search_dirs: Vec<&Path> = if main_dir == self.work {
            vec![self.work.as_path()]
        } else {
            vec![main_dir.as_path(), self.work.as_path()]
        };

        let mut visited = HashSet::new();
        let mut sources = Vec::new();
        let mut stack = vec![(main_canon, 0usize)];
        while let Some((path, depth)) = stack.pop() {
            if sources.len() >= MAX_FILES || !visited.insert(path.clone()) {
                continue;
            }
            let Ok(bytes) = fs::read(&path) else {
                continue;
            };
            let stripped = strip_tex_comments(&String::from_utf8_lossy(&bytes));
            if depth < MAX_DEPTH {
                let mut children = Vec::new();
                for target in extract_tex_include_targets(&stripped) {
                    let resolved = search_dirs.iter().find_map(|dir| {
                        let direct = dir.join(&target);
                        let cand = if direct.is_file() {
                            Some(direct)
                        } else {
                            let with_tex = dir.join(format!("{target}.tex"));
                            with_tex.is_file().then_some(with_tex)
                        }?;
                        let canon = canonical(&cand).ok()?;
                        canon.starts_with(&work_canon).then_some(canon)
                    });
                    if let Some(child) = resolved {
                        if !visited.contains(&child) {
                            children.push(child);
                        }
                    }
                }
                for child in children.into_iter().rev() {
                    stack.push((child, depth + 1));
                }
            }
            sources.push(stripped);
        }
        sources
    }

    /// `name` searches the source snapshot first, then the distribution
    /// (trailing separator). No original source is overwritten, even if an
    /// unsaved include is compiled.
    fn search_path(&self, command: &mut Command, name: &str, bibliography: bool) {
        let separator = if cfg!(windows) { ";" } else { ":" };
        let existing = std::env::var(name).unwrap_or_default();
        command.env(
            name,
            format_search_path(&self.cfg.main, bibliography, &existing, separator),
        );
    }

    fn spawn(
        &mut self,
        mut command: Command,
        generation: u64,
        pass: u8,
        bibliography: bool,
        tex_wrote_bbl: bool,
        total_started: Instant,
    ) -> io::Result<()> {
        let lists = self.contents_lists();
        let inputs = self.written_inputs();
        let bbl_before = if !bibliography && pass == 1 {
            fs::read(self.artifact("bbl")).ok()
        } else {
            None
        };
        // `cmd.exe`, which runs the trusted programs, would look for them
        // (`repstopdf.bat`) in the paper's folder first.
        command.env("NoDefaultCurrentDirectoryInExePath", "1");
        self.running = Some(Running {
            tree: ProcessTree::spawn(&mut command)?,
            generation,
            pass,
            bibliography,
            bbl_before,
            tex_wrote_bbl,
            bib_signature: None,
            pass1_rerun: false,
            pass1_succeeded: false,
            pass1_bib_rerun: false,
            lists,
            inputs,
            figures: self.converted_figures().filter(|figure| figure.is_file()).count(),
            started: Instant::now(),
            total_started,
        });
        Ok(())
    }

    /// BibTeX for `\bibdata` (natbib, biblatex's bibtex backend), else Biber
    /// for a biblatex control file, as the Unix engine converges citations.
    fn bibliography_tool(&self) -> Option<&'static str> {
        if self.bibliography_aux().windows(9).any(|w| w == b"\\bibdata{") {
            Some("bibtex")
        } else if self.artifact("bcf").is_file() {
            Some("biber")
        } else {
            None
        }
    }

    /// The main `.aux` with each `\include`d chapter's in place of the line
    /// naming it, as BibTeX reads them.
    fn bibliography_aux(&self) -> Vec<u8> {
        let main = fs::read(self.artifact("aux")).unwrap_or_default();
        let mut out = Vec::new();
        for line in main.split_inclusive(|&b| b == b'\n') {
            let chapter = std::str::from_utf8(line)
                .ok()
                .and_then(|line| line.trim_end().strip_prefix("\\@input{")?.strip_suffix('}'))
                .map(Path::new)
                .filter(|name| name.components().all(|c| matches!(c, Component::Normal(_) | Component::CurDir)));
            match chapter {
                Some(name) => out.extend(fs::read(self.build.join(name)).unwrap_or_default()),
                None => out.extend(line),
            }
        }
        // `./refs` is read from the paper's folder and nowhere else. The
        // paper's own build would find what TeX wrote there; here that is in
        // `build`, which only a bare name searches.
        for (command, extension) in [("\\bibdata{", "bib"), ("\\bibstyle{", "bst")] {
            out = self.bare_written_names(&out, command, extension);
        }
        out
    }

    fn bare_written_names(&self, aux: &[u8], command: &str, extension: &str) -> Vec<u8> {
        let mut out = Vec::with_capacity(aux.len());
        for line in aux.split_inclusive(|&b| b == b'\n') {
            let names = std::str::from_utf8(line)
                .ok()
                .and_then(|line| line.trim_end().strip_prefix(command)?.strip_suffix('}'));
            let Some(names) = names else {
                out.extend(line);
                continue;
            };
            let written = |name: &str| {
                let path = self.build.join(name);
                path.is_file() || path.with_file_name(format!("{}.{extension}", path.file_name().unwrap_or_default().to_string_lossy())).is_file()
            };
            let names: Vec<&str> = names
                .split(',')
                .map(|name| name.strip_prefix("./").filter(|bare| written(bare)).unwrap_or(name))
                .collect();
            out.extend(format!("{command}{}}}\n", names.join(",")).as_bytes());
        }
        out
    }

    /// Captures all inputs that determine the output of `bibtex` or `biber` so
    /// warm body-only edits can skip redundant bibliography runs and pass 2.
    fn bibliography_signature(&self, tool: &'static str) -> BibSignature {
        let biber_conf = std::env::var_os("BIBER_CONF");
        self.bibliography_signature_with_biber_conf(tool, biber_conf.as_deref())
    }

    fn bibliography_signature_with_biber_conf(
        &self,
        tool: &'static str,
        biber_conf: Option<&OsStr>,
    ) -> BibSignature {
        let (control, referenced_names) = if tool == "biber" {
            let bcf = fs::read(self.artifact("bcf")).unwrap_or_default();
            let names = parse_bcf_datasources(&String::from_utf8_lossy(&bcf));
            (bcf, names)
        } else {
            let aux = self.bibliography_aux();
            let mut filtered = Vec::new();
            for line in aux.split_inclusive(|&b| b == b'\n') {
                if line.starts_with(b"\\citation{")
                    || line.starts_with(b"\\bibdata{")
                    || line.starts_with(b"\\bibstyle{")
                {
                    filtered.extend_from_slice(line);
                }
            }
            let names = parse_bibdata_names(&aux);
            (filtered, names)
        };

        let mut local_files = BTreeMap::new();
        for (rel, entry) in &self.materialized {
            if matches!(entry, Entry::File(_))
                && rel.extension().is_some_and(|e| {
                    e.eq_ignore_ascii_case("bib") || e.eq_ignore_ascii_case("bst")
                })
            {
                let bytes = fs::read(self.work.join(rel)).unwrap_or_default();
                local_files.insert(PathBuf::from("work").join(rel), bytes);
            }
        }
        let mut build_bibs = Vec::new();
        written_files_with_ext(&self.build, Path::new(""), &["bib", "bst"], &mut build_bibs);
        for rel in build_bibs {
            let bytes = fs::read(self.build.join(&rel)).unwrap_or_default();
            local_files.insert(PathBuf::from("build").join(rel), bytes);
        }
        if tool == "biber" {
            let main_dir = self.main_dir();
            for name in ["biber.conf", ".biber.conf"] {
                let work_conf = self.work.join(name);
                if work_conf.is_file() {
                    let bytes = fs::read(&work_conf).unwrap_or_default();
                    local_files.insert(PathBuf::from("biber-conf/work").join(name), bytes);
                }
                if main_dir != self.work {
                    let main_conf = main_dir.join(name);
                    if main_conf.is_file() {
                        let bytes = fs::read(&main_conf).unwrap_or_default();
                        local_files.insert(PathBuf::from("biber-conf/main").join(name), bytes);
                    }
                }
                let build_conf = self.build.join(name);
                if build_conf.is_file() {
                    let bytes = fs::read(&build_conf).unwrap_or_default();
                    local_files.insert(PathBuf::from("biber-conf/build").join(name), bytes);
                }
            }
            if let Some(raw) = biber_conf.filter(|v| !v.is_empty()) {
                let conf_path = PathBuf::from(raw);
                let resolved = if conf_path.is_absolute() {
                    conf_path.clone()
                } else {
                    self.work.join(&conf_path)
                };
                if resolved.is_file() {
                    let bytes = fs::read(&resolved).unwrap_or_default();
                    local_files.insert(PathBuf::from("biber-conf/env"), bytes);
                }
                if !conf_path.is_absolute() && main_dir != self.work {
                    let resolved_main = main_dir.join(&conf_path);
                    if resolved_main.is_file() {
                        let bytes = fs::read(&resolved_main).unwrap_or_default();
                        local_files.insert(PathBuf::from("biber-conf/env-main"), bytes);
                    }
                }
            }
        }

        let mut external_files = BTreeMap::new();
        let bibinputs = std::env::var("BIBINPUTS").unwrap_or_default();
        let separator = if cfg!(windows) { ';' } else { ':' };
        let extra_dirs: Vec<PathBuf> = bibinputs
            .split(separator)
            .filter(|dir| !dir.is_empty())
            .map(PathBuf::from)
            .collect();
        let is_inside_session = |path: &Path| {
            canonical(path)
                .ok()
                .is_some_and(|c| c.starts_with(&self.work) || c.starts_with(&self.build))
        };
        let with_bib_candidates = |base: PathBuf| -> Vec<PathBuf> {
            let mut list = vec![base.clone()];
            if !base
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("bib"))
            {
                let mut with_ext = base.into_os_string();
                with_ext.push(".bib");
                list.push(PathBuf::from(with_ext));
            }
            list
        };
        for name in referenced_names {
            let path = Path::new(&name);
            let local_hit = [self.build.as_path(), &self.main_dir(), self.work.as_path()]
                .iter()
                .flat_map(|dir| with_bib_candidates(dir.join(path)))
                .any(|cand| cand.is_file() && is_inside_session(&cand));
            if local_hit {
                continue;
            }
            let direct_candidates = if path.is_absolute() {
                with_bib_candidates(path.to_path_buf())
            } else {
                with_bib_candidates(self.main_dir().join(path))
            };
            let found_external = direct_candidates
                .into_iter()
                .chain(
                    extra_dirs
                        .iter()
                        .flat_map(|dir| with_bib_candidates(dir.join(path))),
                )
                .find(|cand| cand.is_file() && !is_inside_session(cand));
            if let Some(ext_path) = found_external {
                external_files.insert(name, fs::read(ext_path).ok());
            } else if path.is_absolute()
                || path.components().any(|c| matches!(c, Component::ParentDir))
                || !extra_dirs.is_empty()
            {
                external_files.insert(name, None);
            }
        }

        let supplied_bbl = self
            .artifact("bbl")
            .file_name()
            .and_then(|name| fs::read(self.main_dir().join(name)).ok());

        BibSignature {
            tool,
            control,
            local_files,
            external_files,
            supplied_bbl,
        }
    }

    /// Runs in the paper's own folder, as its own build does: `refs`, `./refs`
    /// and `../refs` resolve there, and no folder name has to survive the ANSI
    /// code page of an environment variable. The job name spares project files.
    #[allow(clippy::too_many_arguments)]
    fn start_bibliography(
        &mut self,
        tool: &str,
        generation: u64,
        total_started: Instant,
        tex_wrote_bbl: bool,
        bbl_before: Option<Vec<u8>>,
        bib_signature: BibSignature,
        pass1_rerun: bool,
        pass1_succeeded: bool,
        pass1_bib_rerun: bool,
    ) -> io::Result<()> {
        let job = self.main_dir().join(BIBLIOGRAPHY_JOB);
        remove_file_if_present(&job.with_extension("bbl"))?;
        if tool == "biber" {
            fs::copy(self.artifact("bcf"), job.with_extension("bcf"))?;
        } else {
            fs::write(job.with_extension("aux"), self.bibliography_aux())?;
        }
        let capture = File::create(self.build.join("bibliography-output.log"))?;
        let mut command = Command::new(tool);
        if tool == "biber" {
            // Biber tries its working directory before BIBINPUTS.
            let build = work_relative_from_main(&self.cfg.main) + "/../build";
            command.arg(format!("--input-directory={build}"));
        }
        command
            .current_dir(self.main_dir())
            .arg(BIBLIOGRAPHY_JOB)
            .stdin(Stdio::null())
            .stdout(Stdio::from(capture.try_clone()?))
            .stderr(Stdio::from(capture));
        self.search_path(&mut command, "BIBINPUTS", true);
        self.search_path(&mut command, "BSTINPUTS", true);
        self.spawn(command, generation, 2, true, tex_wrote_bbl, total_started)?;
        if let Some(run) = self.running.as_mut() {
            run.bbl_before = bbl_before;
            run.bib_signature = Some(bib_signature);
            run.pass1_rerun = pass1_rerun;
            run.pass1_succeeded = pass1_succeeded;
            run.pass1_bib_rerun = pass1_bib_rerun;
        }
        Ok(())
    }

    /// Whether a database a tool read is the project's, in the snapshot or by an
    /// absolute path. `IEEEabrv.bib` of the distribution and a file in `~/texmf`
    /// are not. BibTeX logs the name in the paper, Biber the path it found.
    fn project_database(&self, name: &str) -> bool {
        [&self.build, &self.main_dir(), &self.work]
            .iter()
            .flat_map(|folder| [folder.join(name), folder.join(format!("{name}.bib"))])
            .filter(|path| path.is_file())
            .filter_map(|path| canonical(&path).ok())
            .any(|path| path.starts_with(&self.cfg.root) || path.starts_with(&self.cfg.out))
    }

    /// Whether the bibliography tool failed because it could read none of the
    /// paper's databases. Both tools stop at the first one they cannot open.
    fn databases_missing(&self) -> bool {
        let output = fs::read(self.build.join("bibliography-output.log")).unwrap_or_default();
        let output = String::from_utf8_lossy(&output);
        if output.contains("ERROR - Cannot find '") {
            return !output
                .lines()
                .filter_map(|line| line.split_once("Found BibTeX data source '")?.1.strip_suffix('\''))
                .any(|path| self.project_database(path));
        }
        if !output.contains("I couldn't open database file ") {
            return false;
        }
        // BibTeX read the names before that one. Those REVTeX, biblatex and
        // achemso write themselves hold settings and footnotes, no references.
        let read = output.lines().filter(|line| line.starts_with("Database file #")).count();
        let aux = self.bibliography_aux();
        let aux = String::from_utf8_lossy(&aux);
        let names = aux.lines().find_map(|line| line.strip_prefix("\\bibdata{")).unwrap_or_default();
        let stem = self.cfg.main.file_stem().unwrap().to_string_lossy();
        let own = [format!("{stem}Notes"), format!("{stem}-blx"), format!("acs-{stem}")];
        names.split(',').take(read).all(|name| own.iter().any(|own| own == name) || !self.project_database(name))
    }

    /// Whether TeX wrote `build/<job>.bbl` during this pass (and not left over
    /// from an earlier BibTeX/Biber run on a warm start).
    fn tex_wrote_bbl(&self, bbl_before: Option<&[u8]>, pass_log: &str) -> bool {
        let bbl = self.artifact("bbl");
        let Ok(after) = fs::read(&bbl) else {
            return false;
        };
        match bbl_before {
            None => true,
            Some(before) => {
                after.as_slice() != before
                    || log_opened_output(pass_log, bbl.file_name().unwrap_or_default())
            }
        }
    }

    fn collect_bibliography(&mut self, succeeded: bool, tex_wrote_bbl: bool) -> io::Result<()> {
        let job = self.main_dir().join(BIBLIOGRAPHY_JOB);
        // A paper sent with its `.bbl` or writing one during this pass (e.g. via
        // `filecontents*`) keeps it when no database can be read.
        let supplied = self.main_dir().join(self.artifact("bbl").file_name().unwrap());
        if !succeeded && tex_wrote_bbl && self.databases_missing() {
            remove_file_if_present(&job.with_extension("bbl"))?;
            self.bbl_written_by_tex = true;
        } else if !succeeded && supplied.is_file() && self.databases_missing() {
            remove_file_if_present(&job.with_extension("bbl"))?;
            remove_file_if_present(&self.artifact("bbl"))?;
            self.bbl_written_by_tex = false;
        } else {
            self.bbl_written_by_tex = false;
        }
        for extension in ["bbl", "blg"] {
            match fs::rename(job.with_extension(extension), self.artifact(extension)) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
                _ => {}
            }
        }
        Ok(())
    }

    fn index_style_bytes(&self, style: Option<&str>) -> Option<Vec<u8>> {
        let style = style?;
        let folders = [self.build.as_path(), &self.main_dir(), self.work.as_path()];
        for folder in folders {
            let direct = folder.join(style);
            if direct.is_file() {
                return fs::read(direct).ok();
            }
            if !Path::new(style)
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("ist"))
            {
                let with_ext = folder.join(format!("{style}.ist"));
                if with_ext.is_file() {
                    return fs::read(with_ext).ok();
                }
            }
        }
        None
    }

    /// Runs installed `makeindex` in `build` for any non-empty `.idx` (or CTAN
    /// `index` package secondary raw index such as `.adx`) TeX wrote whose
    /// output is not already supplied by the author in the project snapshot.
    /// Never writes into the project folder. Returns whether any generated
    /// index output changed (including removing a stale output).
    fn build_indices(&mut self, log: &str) -> io::Result<bool> {
        self.warnings.clear();
        let mut idx_files = Vec::new();
        written_files_with_ext(&self.build, Path::new(""), &["idx"], &mut idx_files);
        idx_files.sort();
        let mut active_idx = BTreeMap::new();
        for rel_idx in idx_files {
            if let Ok(bytes) = fs::read(self.build.join(&rel_idx)) {
                if bytes.iter().any(|b| !b.is_ascii_whitespace()) {
                    active_idx.insert(rel_idx, bytes);
                }
            }
        }

        let mut active_sources: Option<Vec<String>> = None;
        let mut unwrapped_log: Option<String> = None;

        // Discover CTAN `index` package secondary raw indices (e.g. `main.adx` -> `main.and`).
        let mut custom_candidates = Vec::new();
        candidate_custom_index_files(&self.build, Path::new(""), &mut custom_candidates);
        custom_candidates.sort();
        let mut active_custom: BTreeMap<PathBuf, (PathBuf, Vec<u8>)> = BTreeMap::new();
        if !custom_candidates.is_empty() {
            let sources = active_sources.get_or_insert_with(|| self.collect_active_tex_sources());
            let declared_custom = custom_index_extensions_from_sources(sources);
            for rel_raw in custom_candidates {
                if self.generated_index_outputs.contains_key(&rel_raw) {
                    continue;
                }
                let Ok(bytes) = fs::read(self.build.join(&rel_raw)) else {
                    continue;
                };
                if !has_makeindex_entries(&bytes) {
                    continue;
                }
                let Some(ext) = rel_raw.extension().and_then(|e| e.to_str()) else {
                    continue;
                };
                let ext_lower = ext.to_ascii_lowercase();
                let rel_out = if let Some(out_ext) = declared_custom.get(&ext_lower) {
                    Some(rel_raw.with_extension(out_ext))
                } else if ext_lower.len() > 2 && ext_lower.ends_with("dx") {
                    let cand_ext = format!("{}nd", &ext[..ext.len() - 2]);
                    let cand_out = rel_raw.with_extension(&cand_ext);
                    let out_name = cand_out.to_string_lossy().replace('\\', "/");
                    let unwrapped =
                        unwrapped_log.get_or_insert_with(|| unwrap_log_for_search(log));
                    let matched = unwrapped.contains(&format!("No file {out_name}."))
                        || unwrapped.contains(&format!("No file ./{out_name}."))
                        || self.generated_index_outputs.contains_key(&cand_out);
                    matched.then_some(cand_out)
                } else {
                    None
                };
                if let Some(rel_out) = rel_out {
                    active_custom.insert(rel_raw, (rel_out, bytes));
                }
            }
        }

        let mut changed = false;
        let mut existing_inds = Vec::new();
        written_files_with_ext(&self.build, Path::new(""), &["ind"], &mut existing_inds);
        existing_inds.sort();
        for rel_ind in existing_inds {
            let rel_idx = rel_ind.with_extension("idx");
            let shadowed = self.main_dir().join(&rel_ind).is_file();
            if shadowed || !active_idx.contains_key(&rel_idx) {
                remove_file_if_present(&self.build.join(&rel_ind))?;
                self.index_cache.remove(&rel_idx);
                if !shadowed {
                    changed = true;
                }
            }
        }

        let tracked_custom: Vec<(PathBuf, PathBuf)> = self
            .generated_index_outputs
            .iter()
            .map(|(out, raw)| (out.clone(), raw.clone()))
            .collect();
        for (rel_out, rel_raw) in tracked_custom {
            let shadowed = self.main_dir().join(&rel_out).is_file();
            let still_active = active_custom
                .get(&rel_raw)
                .is_some_and(|(cur_out, _)| cur_out == &rel_out);
            if shadowed || !still_active {
                let build_out = self.build.join(&rel_out);
                let existed = build_out.is_file();
                remove_file_if_present(&build_out)?;
                self.index_cache.remove(&rel_raw);
                self.generated_index_outputs.remove(&rel_out);
                if !shadowed && existed {
                    changed = true;
                }
            }
        }

        if active_idx.is_empty() && active_custom.is_empty() {
            return Ok(changed);
        }

        let main_stem = self
            .cfg
            .main
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy();
        let mut requests = index_requests_from_log(log, &main_stem);
        // Under `lualatex -shell-restricted`, `imakeidx` invokes Lua `os.execute`
        // without logging `runsystem(...)` or `Remember to run`. Fall back to
        // parsing `\makeindex[...]` from active TeX sources through the same
        // allowlist/validator.
        let has_unparsed_idx = active_idx.keys().any(|rel| {
            normalize_idx_key(&rel.to_string_lossy())
                .as_deref()
                .is_none_or(|k| !requests.by_idx.contains_key(k))
        });
        if has_unparsed_idx
            && requests.global_unsupported.is_none()
            && self.is_lualatex()
            && log_loads_imakeidx(log)
        {
            let sources = active_sources.get_or_insert_with(|| self.collect_active_tex_sources());
            imakeidx_requests_from_sources(sources, &main_stem, &mut requests);
        }

        let separator = if cfg!(windows) { ";" } else { ":" };
        let existing_indexstyle = std::env::var("INDEXSTYLE").unwrap_or_default();
        let indexstyle = format_indexstyle(&self.cfg.main, &existing_indexstyle, separator);

        let mut unserved_splitidx = Vec::new();
        for (rel_idx, idx_bytes) in active_idx {
            let rel_ind = rel_idx.with_extension("ind");
            let build_ind = self.build.join(&rel_ind);
            let tags = splitidx_tags(&idx_bytes);
            if !tags.is_empty() {
                if build_ind.is_file() {
                    remove_file_if_present(&build_ind)?;
                    self.index_cache.remove(&rel_idx);
                    changed = true;
                }
                let stem = rel_idx
                    .file_stem()
                    .unwrap_or_default()
                    .to_string_lossy();
                let parent = rel_idx.parent().filter(|p| !p.as_os_str().is_empty());
                for tag in tags {
                    let file_name = format!("{stem}-{tag}.ind");
                    let rel_tag_ind = match parent {
                        Some(p) => p.join(&file_name),
                        None => PathBuf::from(&file_name),
                    };
                    if self.main_dir().join(&rel_tag_ind).is_file()
                        || self.work.join(&rel_tag_ind).is_file()
                        || self.build.join(&rel_tag_ind).is_file()
                    {
                        continue;
                    }
                    let display_name = rel_tag_ind.to_string_lossy().replace('\\', "/");
                    if !unserved_splitidx.contains(&display_name) {
                        unserved_splitidx.push(display_name);
                    }
                }
                continue;
            }
            // Author-provided `.ind` beside the document always wins.
            if self.main_dir().join(&rel_ind).is_file() {
                remove_file_if_present(&build_ind)?;
                self.index_cache.remove(&rel_idx);
                continue;
            }
            if let Some(warning) = &requests.global_unsupported {
                self.push_warning(warning.clone());
                if build_ind.is_file() {
                    remove_file_if_present(&build_ind)?;
                    self.index_cache.remove(&rel_idx);
                    changed = true;
                }
                continue;
            }
            let key = normalize_idx_key(&rel_idx.to_string_lossy());
            let (style, flags) = match key.as_deref().and_then(|k| requests.by_idx.get(k)) {
                Some(IndexRequest::Unsupported(warning)) => {
                    self.push_warning(warning.clone());
                    if build_ind.is_file() {
                        remove_file_if_present(&build_ind)?;
                        self.index_cache.remove(&rel_idx);
                        changed = true;
                    }
                    continue;
                }
                Some(IndexRequest::MakeIndex { style, flags }) => (style.clone(), flags.clone()),
                None => (None, Vec::new()),
            };

            let cache_key = IndexCacheKey {
                out_rel: rel_ind.clone(),
                style_arg: style.clone(),
                style_file_bytes: self.index_style_bytes(style.as_deref()),
                flags: flags.clone(),
                idx_bytes,
            };
            if build_ind.is_file() && self.index_cache.get(&rel_idx) == Some(&cache_key) {
                continue;
            }

            let before = fs::read(&build_ind).ok();
            remove_file_if_present(&build_ind)?;
            let mut command = Command::new("makeindex");
            command
                .current_dir(&self.build)
                .env("NoDefaultCurrentDirectoryInExePath", "1")
                .env("INDEXSTYLE", &indexstyle)
                .arg("-q");
            if let Some(style) = &style {
                command.arg("-s").arg(style);
            }
            for flag in &flags {
                command.arg(flag);
            }
            let status = command
                .arg(file_argument(rel_idx.as_os_str()))
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            match status {
                Ok(status) if status.success() => {
                    let after = fs::read(&build_ind).ok();
                    self.index_cache.insert(rel_idx, cache_key);
                    if after != before {
                        changed = true;
                    }
                }
                Ok(status) => {
                    self.index_cache.remove(&rel_idx);
                    let after = fs::read(&build_ind)
                        .ok()
                        .filter(|b| b.iter().any(|c| !c.is_ascii_whitespace()));
                    if after.is_none() {
                        remove_file_if_present(&build_ind)?;
                        let detail = match (&style, status.code()) {
                            (Some(s), Some(code)) => format!(
                                "makeindex failed for {} with style `{s}` (exit {code})",
                                rel_idx.display()
                            ),
                            (None, Some(code)) => {
                                format!("makeindex failed for {} (exit {code})", rel_idx.display())
                            }
                            (Some(s), None) => format!(
                                "makeindex failed for {} with style `{s}`",
                                rel_idx.display()
                            ),
                            (None, None) => {
                                format!("makeindex failed for {}", rel_idx.display())
                            }
                        };
                        self.push_warning(detail);
                        if before.is_some() {
                            changed = true;
                        }
                    } else if after != before {
                        changed = true;
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    self.index_cache.remove(&rel_idx);
                    self.push_warning(
                        "makeindex is unavailable; index entries stay empty until makeindex is installed"
                            .to_owned(),
                    );
                    if before.is_some() {
                        changed = true;
                    }
                    return Ok(changed);
                }
                Err(e) => return Err(e),
            }
        }

        for (rel_raw, (rel_out, raw_bytes)) in active_custom {
            let build_out = self.build.join(&rel_out);
            // Author-provided secondary index beside the document always wins.
            if self.main_dir().join(&rel_out).is_file() {
                remove_file_if_present(&build_out)?;
                self.index_cache.remove(&rel_raw);
                self.generated_index_outputs.remove(&rel_out);
                continue;
            }
            let cache_key = IndexCacheKey {
                out_rel: rel_out.clone(),
                style_arg: None,
                style_file_bytes: None,
                flags: Vec::new(),
                idx_bytes: raw_bytes,
            };
            if build_out.is_file() && self.index_cache.get(&rel_raw) == Some(&cache_key) {
                self.generated_index_outputs.insert(rel_out, rel_raw);
                continue;
            }

            let before = fs::read(&build_out).ok();
            remove_file_if_present(&build_out)?;
            let status = Command::new("makeindex")
                .current_dir(&self.build)
                .env("NoDefaultCurrentDirectoryInExePath", "1")
                .env("INDEXSTYLE", &indexstyle)
                .arg("-q")
                .arg("-o")
                .arg(file_argument(rel_out.as_os_str()))
                .arg(file_argument(rel_raw.as_os_str()))
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            match status {
                Ok(status) if status.success() => {
                    let after = fs::read(&build_out).ok();
                    self.index_cache.insert(rel_raw.clone(), cache_key);
                    self.generated_index_outputs.insert(rel_out, rel_raw);
                    if after != before {
                        changed = true;
                    }
                }
                Ok(status) => {
                    self.index_cache.remove(&rel_raw);
                    let after = fs::read(&build_out)
                        .ok()
                        .filter(|b| b.iter().any(|c| !c.is_ascii_whitespace()));
                    if after.is_none() {
                        remove_file_if_present(&build_out)?;
                        self.generated_index_outputs.remove(&rel_out);
                        let detail = match status.code() {
                            Some(code) => {
                                format!("makeindex failed for {} (exit {code})", rel_raw.display())
                            }
                            None => format!("makeindex failed for {}", rel_raw.display()),
                        };
                        self.push_warning(detail);
                        if before.is_some() {
                            changed = true;
                        }
                    } else {
                        self.generated_index_outputs.insert(rel_out, rel_raw);
                        if after != before {
                            changed = true;
                        }
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    self.index_cache.remove(&rel_raw);
                    self.push_warning(
                        "makeindex is unavailable; index entries stay empty until makeindex is installed"
                            .to_owned(),
                    );
                    if before.is_some() {
                        changed = true;
                    }
                    return Ok(changed);
                }
                Err(e) => return Err(e),
            }
        }

        if !unserved_splitidx.is_empty() {
            unserved_splitidx.sort();
            unserved_splitidx.dedup();
            let files = unserved_splitidx.join(", ");
            self.push_warning(format!(
                "The preview could not build indices for {files}; they stay empty until a full build has written these files"
            ));
        }
        Ok(changed)
    }

    fn start_pass(&mut self, generation: u64, pass: u8, total_started: Instant) -> io::Result<()> {
        self.restored_pages = None;
        if pass > 1 {
            self.set_finished_aside()?;
        }
        let capture = File::create(self.build.join("compiler-output.log"))?;
        let mut command = Command::new(self.engine());
        let main_name = self.cfg.main.file_name().unwrap();
        command
            .current_dir(self.main_dir())
            .arg("-interaction=nonstopmode")
            // The default of TeX Live, which MiKTeX knows by this name too: only
            // the programs the distribution trusts, such as `repstopdf`. They
            // write into the snapshot. Never `-shell-escape`: papers are untrusted.
            .arg("-shell-restricted")
            .arg("-synctex=-1")
            .arg(format!(
                "-output-directory={}",
                self.build.to_string_lossy()
            ))
            .arg(file_argument(main_name))
            .stdin(Stdio::null())
            .stdout(Stdio::from(capture.try_clone()?))
            .stderr(Stdio::from(capture));
        self.search_path(&mut command, "TEXINPUTS", false);
        self.spawn(command, generation, pass, false, false, total_started)
    }

    fn artifact(&self, extension: &str) -> PathBuf {
        let mut name = self.cfg.main.file_stem().unwrap().to_os_string();
        name.push(".");
        name.push(extension);
        self.build.join(name)
    }

    /// What the next pass reads and may print differently: the `.aux` values
    /// and the lists `\@writefile` fills. LaTeX does not warn when packages
    /// update `.aux` values or custom lists, nor when a label/citation changes
    /// alongside a duplicate label. A missing list prints like an empty one.
    fn contents_lists(&self) -> BTreeMap<String, Vec<u8>> {
        const KNOWN: [&[u8]; 7] = [
            b"\\relax",
            b"\\providecommand",
            b"\\citation",
            b"\\bibstyle",
            b"\\bibdata",
            b"\\@input",
            b"\\gdef \\@abspage@last",
        ];
        let mut found = BTreeMap::new();
        let mut values = Vec::new();
        let mut keep = false;
        for line in self.bibliography_aux().split_inclusive(|&byte| byte == b'\n') {
            if let Some(rest) = line.strip_prefix(b"\\@writefile{") {
                keep = false;
                let extension = rest.split(|&byte| byte == b'}').next().unwrap_or_default();
                if let Ok(extension) = std::str::from_utf8(extension) {
                    if !extension.is_empty()
                        && !extension.contains(['/', '\\'])
                        && !found.contains_key(extension)
                    {
                        found.insert(
                            extension.to_owned(),
                            fs::read(self.artifact(extension)).unwrap_or_default(),
                        );
                    }
                }
            } else if line.starts_with(b"\\") {
                keep = !KNOWN.iter().any(|known| line.starts_with(known));
                if keep {
                    values.extend_from_slice(line);
                }
            } else if keep {
                values.extend_from_slice(line);
            }
        }
        for extension in ["toc", "lof", "lot"] {
            found
                .entry(extension.to_owned())
                .or_insert_with(|| fs::read(self.artifact(extension)).unwrap_or_default());
        }
        found.insert(".aux".into(), values);
        found.retain(|_, bytes| !bytes.is_empty());
        found
    }

    fn written_inputs(&self) -> BTreeMap<String, Vec<u8>> {
        let mut found = BTreeMap::new();
        written_inputs(&self.build, "", &mut found);
        found
    }

    /// Whether a pass wrote an input anew that its log does not show it read: the
    /// paper may have looked for it earlier. TeX breaks long log lines,
    /// inside a character too, and MiKTeX may write `\`.
    fn missed_input(&self, before: &BTreeMap<String, Vec<u8>>) -> bool {
        let mut log = fs::read(self.artifact("log")).unwrap_or_default();
        log.retain(|byte| !b"\r\n".contains(byte));
        let log = String::from_utf8_lossy(&log).replace('\\', "/");
        self.written_inputs()
            .iter()
            .any(|(name, bytes)| before.get(name) != Some(bytes) && !log.contains(&format!("build/{name}")))
    }

    /// Keeps what a finished pass made while the next one runs, for a paper
    /// whose `.aux` or `.toc` breaks that one.
    fn set_finished_aside(&mut self) -> io::Result<()> {
        self.finished_pages = page_count(&fs::read(self.artifact("pdf")).unwrap_or_default(), &self.log());
        for extension in FINISHED {
            let kept = self.finished(extension);
            remove_file_if_present(&kept)?;
            match fs::rename(self.artifact(extension), kept) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
                _ => {}
            }
        }
        Ok(())
    }

    fn restore_finished(&mut self) -> io::Result<bool> {
        for extension in FINISHED {
            remove_file_if_present(&self.artifact(extension))?;
            match fs::rename(self.finished(extension), self.artifact(extension)) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
                _ => {}
            }
        }
        self.restored_pages = Some(self.finished_pages);
        Ok(self.artifact("pdf").is_file())
    }

    fn finished(&self, extension: &str) -> PathBuf {
        self.cfg.out.join(format!("finished-pass.{extension}"))
    }

    /// TeX prints a badly broken line in the font's own encoding, so the
    /// log need not be UTF-8 (R11W-05).
    fn log(&self) -> String {
        let bytes = fs::read(self.artifact("log"))
            .or_else(|_| fs::read(self.build.join("compiler-output.log")))
            .unwrap_or_default();
        String::from_utf8_lossy(&bytes).into_owned()
    }

    fn failed(&self, generation: u64, code: &str, message: impl std::fmt::Display) {
        let log = self.log();
        let tail: String = log
            .chars()
            .rev()
            .take(4000)
            .collect::<String>()
            .chars()
            .rev()
            .collect();
        emit(
            json!({"event":"failed", "generation":generation, "code":code,
            "message":message.to_string(), "log_tail":tail}),
        );
    }

    fn tick(&mut self) {
        if self.pending {
            self.cancel_if_superseded();
        }
        // A finished older generation publishes before the next one resets
        // the build directory; the app shows it as still updating.
        if self.running.is_none() && self.publications.len() < MAX_PUBLICATIONS {
            if let Some((generation, started)) = self.completed.take() {
                if let Err(e) = self.publish(generation, started) {
                    self.failed(generation, "io", e);
                }
            }
        }
        if self.pending
            && self.running.is_none()
            && self.completed.is_none()
            && self.publications.len() < MAX_PUBLICATIONS
        {
            self.pending = false;
            if let Err(e) = self.snapshot() {
                self.failed(self.generation, "io", e);
                return;
            }
            if let Err(e) = self.start_pass(self.generation, 1, Instant::now()) {
                if e.kind() == io::ErrorKind::NotFound {
                    let engine = self.engine();
                    let engine = engine.to_string_lossy();
                    error("no_tex", format!("{engine} is unavailable: {e}. Install TeX Live or MiKTeX and make {engine} available."));
                } else {
                    self.failed(self.generation, "io", e);
                }
            }
        }
        let Some(run) = self.running.as_mut() else {
            return;
        };
        if run.started.elapsed() > PASS_TIMEOUT {
            let (generation, started, later, bibliography, figures) = (
                run.generation,
                run.total_started,
                run.pass > 1 && !run.bibliography,
                run.bibliography,
                run.figures,
            );
            self.stop_run();
            // Pass 1 already produced a valid PDF: publish it instead of
            // discarding it when a later pass or bibliography tool times out.
            let recovered = if later {
                self.restore_finished().unwrap_or(false)
            } else if bibliography {
                self.artifact("pdf").is_file()
            } else {
                false
            };
            if recovered {
                self.warm = None;
                self.completed = Some((generation, started));
                return;
            }
            // Not stuck: many EPS figures take longer than one pass may. The
            // finished ones stay, so the next try gets further.
            if self.converted_figures().filter(|figure| figure.is_file()).count() > figures {
                self.warm_start = false;
                if let Err(e) = self.clear_build().and_then(|()| self.start_pass(generation, 1, started)) {
                    self.failed(generation, "io", e);
                }
                return;
            }
            self.failed(
                generation,
                "stuck",
                "Preview compilation exceeded 60 seconds",
            );
            return;
        }
        match run.tree.child.try_wait() {
            Ok(Some(status)) => {
                let run = self.running.take().unwrap();
                if run.bibliography {
                    // Its warnings and errors still leave TeX to report what
                    // is missing; the database log lands in the .blg file.
                    if let Err(e) = self.collect_bibliography(status.success(), run.tex_wrote_bbl) {
                        self.failed(run.generation, "io", e);
                        return;
                    }
                    if status.success() && !self.bbl_written_by_tex {
                        self.last_bib_signature = run.bib_signature;
                    } else {
                        self.last_bib_signature = None;
                    }
                    let bbl_after = fs::read(self.artifact("bbl")).ok();
                    if status.success()
                        && !run.tex_wrote_bbl
                        && !self.bbl_written_by_tex
                        && bbl_after.is_some()
                        && bbl_after == run.bbl_before
                        && !run.pass1_rerun
                        && !run.pass1_bib_rerun
                    {
                        self.warm = run.pass1_succeeded.then(|| self.engine());
                        if run.pass1_succeeded {
                            self.last_duration = Some(run.total_started.elapsed());
                        }
                        self.completed = Some((run.generation, run.total_started));
                        return;
                    }
                    if let Err(e) = self.start_pass(run.generation, run.pass, run.total_started) {
                        self.failed(run.generation, "io", e);
                    }
                    return;
                }
                if !status.success() && std::mem::take(&mut self.warm_start) {
                    // The kept auxiliaries may be what broke this pass (e.g. a
                    // removed package's .toc lines): redo the generation cold.
                    if let Err(e) = self.clear_build().and_then(|()| self.start_pass(run.generation, 1, run.total_started)) {
                        self.failed(run.generation, "io", e);
                    }
                    return;
                }
                let log = self.log();
                // Nonstop TeX can finish a valid document with recoverable
                // errors (exit 1). Publish that PDF with error status, as the
                // Unix backend does. Crashes/fatal aborts keep the last PDF.
                if !status.success() && !log.contains("Output written on") {
                    // The pass before was fine by itself: show it with this error.
                    if run.pass > 1 && self.restore_finished().unwrap_or(false) {
                        self.warm = None;
                        self.completed = Some((run.generation, run.total_started));
                        return;
                    }
                    let message = log
                        .lines()
                        .find(|l| l.starts_with('!'))
                        .unwrap_or("Preview compiler stopped without producing a document");
                    let message = message.to_owned() + &input_above_root(&self.cfg.main, &log);
                    self.failed(run.generation, "crashed", message);
                    return;
                }
                let tex_wrote_bbl =
                    run.pass == 1 && self.tex_wrote_bbl(run.bbl_before.as_deref(), &log);
                if tex_wrote_bbl {
                    self.bbl_written_by_tex = true;
                    self.last_bib_signature = None;
                }
                let indices_changed = if run.pass < MAX_PASSES {
                    match self.build_indices(&log) {
                        Ok(changed) => changed,
                        Err(e) => {
                            self.failed(run.generation, "io", e);
                            return;
                        }
                    }
                } else {
                    false
                };
                let pass_rerun = indices_changed
                    || run.lists != self.contents_lists()
                    || self.missed_input(&run.inputs)
                    || log.contains("Rerun to get")
                    || log.contains("Please rerun")
                    || log.contains("Label(s) may have changed")
                    || log.contains("rerunfilecheck Warning");
                if run.pass == 1 {
                    if let Some(tool) = self.bibliography_tool() {
                        let sig = self.bibliography_signature(tool);
                        let bbl_now = fs::read(self.artifact("bbl")).ok();
                        let bbl_name = self
                            .artifact("bbl")
                            .file_name()
                            .unwrap_or_default()
                            .to_string_lossy()
                            .into_owned();
                        let bib_rerun = log_needs_bibliography_rerun(&log, &bbl_name);
                        let skip_bib = !tex_wrote_bbl
                            && !self.bbl_written_by_tex
                            && bbl_now.is_some()
                            && run.bbl_before == bbl_now
                            && self.last_bib_signature.as_ref() == Some(&sig)
                            && !bib_rerun;
                        if !skip_bib {
                            match self.start_bibliography(
                                tool,
                                run.generation,
                                run.total_started,
                                tex_wrote_bbl,
                                run.bbl_before,
                                sig,
                                pass_rerun,
                                status.success(),
                                bib_rerun,
                            ) {
                                Ok(()) => return,
                                // A distribution without the tool keeps `[?]`, as
                                // its own build would; publish what TeX made.
                                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                                    self.last_bib_signature = None;
                                }
                                Err(e) => {
                                    self.failed(run.generation, "io", e);
                                    return;
                                }
                            }
                        }
                    } else {
                        self.last_bib_signature = None;
                    }
                }
                let rerun = run.pass < MAX_PASSES && pass_rerun;
                if rerun {
                    if let Err(e) = self.start_pass(run.generation, run.pass + 1, run.total_started) {
                        self.failed(run.generation, "io", e);
                    }
                } else {
                    self.warm = status.success().then(|| self.engine());
                    // A run that fails at once says nothing about how long a
                    // good one takes.
                    if status.success() {
                        self.last_duration = Some(run.total_started.elapsed());
                    }
                    self.completed = Some((run.generation, run.total_started));
                }
            }
            Ok(None) => {}
            Err(e) => {
                let generation = run.generation;
                self.running = None;
                self.failed(generation, "crashed", e);
            }
        }
    }

    fn publish(&mut self, generation: u64, started: Instant) -> io::Result<()> {
        let bytes = fs::read(self.artifact("pdf"))?;
        if !bytes.starts_with(b"%PDF") {
            self.failed(
                generation,
                "no_pages",
                "Preview compiler did not produce a valid PDF",
            );
            return Ok(());
        }
        self.seq += 1;
        let temp = self.cfg.out.join(format!(".p{}", self.seq));
        let dir = self.cfg.out.join(format!("p{}", self.seq));
        fs::create_dir(&temp)?;
        let _cleanup = PublicationStage(temp.clone());
        fs::write(temp.join("main.pdf"), &bytes)?;
        let log = self.log();
        fs::write(temp.join("main.log"), &log)?;
        let sync = self.synctex()?;
        if let Some(sync) = sync.as_ref() {
            fs::write(temp.join("main.synctex"), sync)?;
        }
        fs::rename(&temp, &dir)?;
        self.publications.insert(self.seq, dir.clone());
        if let Some(warning) = unserved_glossaries(&self.build, &self.main_dir(), &log) {
            self.push_warning(warning);
        }
        let main_stem = self
            .cfg
            .main
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy();
        if let Some(warning) =
            unserved_bibliographies(&self.build, &self.main_dir(), &main_stem, &log)
        {
            self.push_warning(warning);
        }
        let errors: Vec<_> = log.lines().filter(|l| l.starts_with('!')).collect();
        let first_error = errors
            .first()
            .map(|line| line.trim_start_matches("! ").to_owned() + &input_above_root(&self.cfg.main, &log));
        let pages = self.restored_pages.unwrap_or_else(|| page_count(&bytes, &log));
        let mut event = json!({"event":"published", "seq":self.seq, "generation":generation,
            "complete":true, "coherent":true, "pages":pages, "current_pages":pages,
            "errors":errors.len(), "first_error":first_error,
            "elapsed_ms":started.elapsed().as_millis() as u64, "dir":dir,
            "pdf":dir.join("main.pdf"), "log":dir.join("main.log"),
            "synctex":sync.map(|_| dir.join("main.synctex"))});
        if !self.warnings.is_empty() {
            event["warnings"] = json!(self.warnings.join("\n"));
        }
        emit(event);
        Ok(())
    }

    fn synctex(&self) -> io::Result<Option<String>> {
        let bytes = match fs::read(self.artifact("synctex")) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let compressed = self.artifact("synctex.gz");
                if !compressed.exists() {
                    return Ok(None);
                }
                let mut bytes = Vec::new();
                GzDecoder::new(File::open(compressed)?).read_to_end(&mut bytes)?;
                bytes
            }
            Err(e) => return Err(e),
        };
        let source = synctex::decode(bytes)?;
        Ok(synctex::rewrite_from(
            &source,
            &self.work,
            &self.main_dir(),
            &self.cfg.root,
            self.materialized
                .iter()
                .filter(|(_, entry)| matches!(entry, Entry::File(_)))
                .map(|(path, _)| path.as_path()),
            synctex::legacy_path,
        ))
    }
}

/// Relative ASCII path from `main_dir` (inside `work`) back to `work`.
fn work_relative_from_main(main: &Path) -> String {
    let depth = main
        .parent()
        .map(|parent| {
            parent
                .components()
                .filter(|c| matches!(c, Component::Normal(_)))
                .count()
        })
        .unwrap_or(0);
    if depth == 0 {
        ".".into()
    } else {
        vec![".."; depth].join("/")
    }
}

/// Formats `TEXINPUTS`, `BIBINPUTS` or `BSTINPUTS` for a tool running in the
/// main file's folder. `.` comes before the snapshot root so sibling files next
/// to a nested `main.tex` are not shadowed by other folders. `build` holds what
/// TeX itself writes (`\input` files, REVTeX, biblatex and filecontents databases).
/// The root is for files a nested paper names from there. Its other folders are
/// not searched, as in the paper's own build: an old copy of a figure, package or
/// database in one of them must not replace the right one or hide that it is missing.
fn format_search_path(main: &Path, bibliography: bool, existing: &str, separator: &str) -> String {
    let root = work_relative_from_main(main);
    let written = format!("{root}/../build");
    let [first, second] = if bibliography { [written.as_str(), "."] } else { [".", written.as_str()] };
    // The empty last element stands for the distribution.
    [first, second, &root, existing, ""].join(separator)
}

/// The files the errors in `log` say are missing, with the line breaks TeX puts
/// into long log lines taken out.
fn missing_files(log: &str) -> Vec<String> {
    let log = log.replace('\r', "");
    let errors = log.split("\n!").skip(1);
    errors
        .filter_map(|error| {
            let error = error.split("\n\n").next()?.replace('\n', "");
            let (_, name) = error.split_once("File `").or_else(|| error.split_once("can't find file `"))?;
            let end = name.find("' not found").or_else(|| name.find("'."))?;
            Some(name[..end].to_owned())
        })
        .collect()
}

/// What to add to an error when TeX missed an input above the opened folder,
/// which the snapshot does not hold.
fn input_above_root(main: &Path, log: &str) -> String {
    let above = missing_files(log).into_iter().find(|name| {
        let mut depth = main.components().count() - 1;
        for component in Path::new(name).components() {
            match component {
                Component::Normal(_) => depth += 1,
                Component::ParentDir if depth == 0 => return true,
                Component::ParentDir => depth -= 1,
                Component::CurDir => {}
                _ => return false,
            }
        }
        false
    });
    match above {
        Some(name) => format!(" (The preview reads only the opened folder, and {name} is above it. Open the parent folder that holds both.)"),
        None => String::new(),
    }
}

/// `name` as an argument that names a file: TeX, BibTeX and Biber read one
/// that starts with `-` as an option (R11L-113).
fn file_argument(name: &OsStr) -> OsString {
    if name.to_string_lossy().starts_with('-') {
        let mut path = OsString::from("./");
        path.push(name);
        path
    } else {
        name.to_os_string()
    }
}

/// Whether a running generation should give way to a newer one.
fn superseded(elapsed: Duration, last_duration: Option<Duration>) -> bool {
    elapsed > last_duration.unwrap_or(FIRST_RUN_BASELINE) * SUPERSEDE_FACTOR
}

fn parse_output_written_pages(joined: &str) -> Option<usize> {
    let after_paren = joined.rsplit('(').next()?.trim_start();
    let digit_len = after_paren
        .bytes()
        .take_while(|b| b.is_ascii_digit())
        .count();
    if digit_len == 0 {
        return None;
    }
    let rest = after_paren[digit_len..].trim_start();
    if !rest.starts_with("page") {
        return None;
    }
    after_paren[..digit_len].parse().ok()
}

fn page_count(pdf: &[u8], log: &str) -> usize {
    let lines: Vec<&str> = log.split('\n').map(|l| l.trim_end_matches('\r')).collect();
    for idx in (0..lines.len()).rev() {
        if !lines[idx].starts_with("Output written on ") {
            continue;
        }
        let mut joined = lines[idx].replace('\r', "");
        for next in lines[idx + 1..].iter().take(10) {
            if joined.trim_end().ends_with(").") || next.is_empty() {
                break;
            }
            joined.push_str(&next.replace('\r', ""));
        }
        if let Some(pages) = parse_output_written_pages(&joined) {
            return pages;
        }
    }
    // XeTeX normally reports the count in the log; this also supports small
    // fixture PDFs and producers that leave page dictionaries uncompressed.
    pdf.windows(12)
        .filter(|w| w.starts_with(b"/Type /Page") && w[11] != b's')
        .count()
        .max(1)
}

fn requests() -> Receiver<Option<Result<Value, serde_json::Error>>> {
    let (sender, receiver) = mpsc::sync_channel(4);
    std::thread::spawn(move || {
        for line in io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            if sender.send(Some(serde_json::from_str(&line))).is_err() {
                return;
            }
        }
        let _ = sender.send(None);
    });
    receiver
}

fn main() {
    let cfg = match config() {
        Ok(cfg) => cfg,
        Err(message) => {
            error("usage", message);
            std::process::exit(2);
        }
    };
    let mut session = Session::new(cfg);
    let receiver = requests();
    emit(json!({"event":"ready", "backend":"windows-snapshot"}));
    loop {
        match receiver.recv_timeout(Duration::from_millis(20)) {
            Ok(None) | Err(RecvTimeoutError::Disconnected) => break,
            Ok(Some(request)) => {
                let mut batch = vec![request];
                let mut eof = false;
                while let Ok(next) = receiver.try_recv() {
                    match next {
                        Some(request) => batch.push(request),
                        None => {
                            eof = true;
                            break;
                        }
                    }
                }
                for request in batch {
                    match request {
                        Ok(value) => {
                            if !session.request(value) {
                                return;
                            }
                        }
                        Err(e) => error("protocol", e),
                    }
                }
                if eof {
                    break;
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
        }
        session.tick();
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    #[test]
    fn a_run_on_time_finishes_and_a_stuck_one_gives_way() {
        let last = Some(Duration::from_secs(2));
        assert!(!super::superseded(Duration::from_secs(1), last));
        assert!(!super::superseded(Duration::from_secs(6), last));
        assert!(super::superseded(Duration::from_millis(6_001), last));
        assert!(!super::superseded(Duration::from_secs(29), None));
        assert!(super::superseded(Duration::from_secs(31), None));
    }

    /// R18W-02: an error costs a cold restart and more passes. Typing on must
    /// not cancel them all while each one is on time.
    #[test]
    fn a_generation_of_many_passes_on_time_is_not_stuck() {
        let (base, _, mut session) = test_session("r18w02-passes");
        session.last_duration = Some(Duration::from_secs(1));
        let (now, earlier) = (super::Instant::now(), super::Instant::now() - Duration::from_secs(4));
        for (started, kept) in [(now, true), (earlier, false)] {
            let mut command = super::Command::new(std::env::current_exe().unwrap());
            command.arg("--list").stdout(super::Stdio::null());
            session.spawn(command, 1, 3, false, false, earlier).unwrap();
            session.running.as_mut().unwrap().started = started;
            session.cancel_if_superseded();
            assert_eq!(session.running.is_some(), kept);
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    /// The fatal log of a later pass has no page count, and a long log line may
    /// break inside a character of an input's name.
    #[test]
    fn a_finished_pass_keeps_its_pages_and_a_logged_input_is_read() {
        let (base, _, mut session) = test_session("r18w-finished");
        std::fs::create_dir_all(&session.build).unwrap();
        std::fs::write(session.artifact("pdf"), "%PDF").unwrap();
        std::fs::write(session.artifact("log"), "Output written on main.pdf (4 pages, 9 bytes).\n").unwrap();
        session.set_finished_aside().unwrap();
        assert!(!session.artifact("pdf").exists());
        std::fs::write(session.artifact("log"), "! Missing \\endcsname inserted.\n").unwrap();
        assert!(session.restore_finished().unwrap());
        assert_eq!(session.restored_pages, Some(4));

        let before = session.written_inputs();
        std::fs::write(session.build.join("논문.tex"), "x").unwrap();
        assert!(session.missed_input(&before));
        let name = "논문.tex".as_bytes();
        for folder in ["(../build/", "(C:\\p\\build\\"] {
            std::fs::write(session.artifact("log"), [folder.as_bytes(), &name[..1], b"\r\n", &name[1..], b")"].concat()).unwrap();
            assert!(!session.missed_input(&before), "{folder}");
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn walk_caps_match_the_app() {
        let swift = include_str!("../../../Mac/Sources/AppShell/FolderScanLimits.swift");
        for line in [
            format!("static let maxScanEntries = {}", super::MAX_SCAN_ENTRIES),
            format!("static let maxScanDirectories = {}", super::MAX_SCAN_DIRECTORIES),
        ] {
            assert!(swift.replace('_', "").contains(&line), "{line}");
        }
    }

    #[test]
    fn utf8_bom_magic_program_detected() {
        assert_eq!(
            super::magic_program("\u{feff}% !TEX program = pdflatex\n\\documentclass{article}\n")
                .as_deref(),
            Some("pdflatex")
        );
        assert_eq!(
            super::magic_program("\u{feff}\n  % !TEX TS-program = xelatex\r\n").as_deref(),
            Some("xelatex")
        );
        assert_eq!(
            super::magic_program("% !TEX program = pdflatex\n").as_deref(),
            Some("pdflatex")
        );
    }

    #[test]
    fn texinputs_prepends_dot_before_relative_snapshot_root() {
        use std::path::Path;
        assert_eq!(
            super::format_search_path(Path::new("main.tex"), false, "", ";"),
            ".;./../build;.;;"
        );
        assert_eq!(
            super::format_search_path(Path::new("tex/main.tex"), false, "", ";"),
            ".;../../build;..;;"
        );
        assert_eq!(
            super::format_search_path(Path::new("논문/2026/main.tex"), false, "/extra", ":"),
            ".:../../../build:../..:/extra:"
        );
        assert_eq!(
            super::format_search_path(Path::new("main.tex"), false, "/user;", ";"),
            ".;./../build;.;/user;;"
        );
        assert_eq!(
            super::format_search_path(Path::new("main.tex"), true, "", ";"),
            "./../build;.;.;;"
        );
        assert_eq!(
            super::format_search_path(Path::new("tex/main.tex"), true, "", ";"),
            "../../build;.;..;;"
        );
        assert_eq!(
            super::format_search_path(Path::new("tex/sub/main.tex"), true, "/extra", ":"),
            "../../../build:.:../..:/extra:"
        );
        assert_eq!(
            super::format_search_path(Path::new("논문/2026/main.tex"), true, "", ";"),
            "../../../build;.;../..;;"
        );
        assert_eq!(
            super::format_search_path(Path::new("a;b/main.tex"), true, "", ";"),
            "../../build;.;..;;"
        );
    }

    /// R18W-09, with the line breaks TeX puts into a long log line.
    #[test]
    fn only_a_missing_file_above_the_opened_folder_is_explained() {
        use std::path::Path;
        let latex = |name: &str| format!("This is pdfTeX\n! LaTeX Error: File `{name}' not found.\n\nType X to quit\n");
        for (main, log, above) in [
            ("main.tex", latex("../shared/m.tex"), true),
            ("main.tex", latex("../shared/m.tex").replace('\n', "\r\n"), true),
            ("main.tex", latex("./sub/../../sha\nred/m.tex"), true),
            ("main.tex", "x\n! Undefined control sequence.\nl.3 \\bogus\n".to_owned() + &latex("../m.tex"), true),
            ("main.tex", "x\n! I can't find file `../shared/m'.\nl.3 \\input ../shared/m\n".into(), true),
            ("main.tex", latex("sub/../m.tex"), false),
            ("main.tex", latex("/shared/../m.tex"), false),
            ("main.tex", "x\nFile `../m.tex' not found.\n".into(), false),
            ("tex/main.tex", latex("../shared/m.tex"), false),
            ("tex/main.tex", latex("../../shared/m.tex"), true),
        ] {
            assert_eq!(!super::input_above_root(Path::new(main), &log).is_empty(), above, "{main}: {log}");
        }
    }

    fn test_session(name: &str) -> (std::path::PathBuf, std::path::PathBuf, super::Session) {
        let base = std::env::temp_dir().join(format!(
            "pitex-pew-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        let root = base.join("proj");
        let out = base.join("out");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&out).unwrap();
        std::fs::write(root.join("main.tex"), "\\input{chapter}\n").unwrap();
        let root_c = super::canonical(&root).unwrap();
        let cfg = super::Config {
            root: root_c.clone(),
            main: std::path::PathBuf::from("main.tex"),
            out,
            engine: None,
            program: None,
        };
        (base, root_c, super::Session::new(cfg))
    }

    /// Reading only databases of the distribution or the user is like reading none;
    /// one of the project counts however its path is written.
    #[test]
    fn only_a_project_database_counts_as_read() {
        let (base, root, mut session) = test_session("project-database");
        session.cfg.main = "tex/main.tex".into();
        for folder in ["tex", "sub"] {
            std::fs::create_dir(root.join(folder)).unwrap();
        }
        std::fs::write(root.join("tex/main.tex"), "").unwrap();
        for name in ["root.bib", "tex/beside.bib", "sub/deep.bib"] {
            std::fs::write(root.join(name), "").unwrap();
        }
        session.overrides.insert("tex/unsaved.bib".into(), String::new());
        session.snapshot().unwrap();
        std::fs::write(session.build.join("written.bib"), "").unwrap();
        let outside = base.join("texmf");
        std::fs::create_dir(&outside).unwrap();
        std::fs::write(outside.join("my.bib"), "").unwrap();
        let mut cases = vec![
            ("IEEEabrv".to_owned(), "/usr/share/texlive/IEEEabrv.bib".to_owned(), true),
            (outside.join("my").to_string_lossy().into(), outside.join("my.bib").to_string_lossy().into(), true),
            ("root".into(), "../root.bib".into(), false),
            ("beside".into(), "beside.bib".into(), false),
            ("../sub/deep".into(), "../sub/deep.bib".into(), false),
            ("unsaved".into(), "unsaved.bib".into(), false),
            ("written".into(), "./../../build/written.bib".into(), false),
            (root.join("root").to_string_lossy().into(), root.join("root.bib").to_string_lossy().into(), false),
        ];
        #[cfg(unix)]
        {
            let link = base.join("link");
            std::os::unix::fs::symlink(&root, &link).unwrap();
            cases.push((link.join("root").to_string_lossy().into(), link.join("root.bib").to_string_lossy().into(), false));
        }
        #[cfg(windows)]
        for path in [root.join("ROOT.BIB").to_string_lossy().into_owned(), root.join("root.bib").canonicalize().unwrap().to_string_lossy().into_owned()] {
            cases.push(("root".into(), path, false));
        }
        for (name, path, missing) in cases {
            for output in [
                format!("Database file #1: {name}.bib\nI couldn't open database file refs.bib\n"),
                format!("INFO - Found BibTeX data source '{path}'\nERROR - Cannot find 'refs.bib'!\n"),
            ] {
                std::fs::write(session.artifact("aux"), format!("\\bibdata{{{name},refs}}\n")).unwrap();
                std::fs::write(session.build.join("bibliography-output.log"), &output).unwrap();
                assert_eq!(session.databases_missing(), missing, "{output}");
            }
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    /// A figure PDF must not outlive the EPS it was made of, nor be left half
    /// written by a run that was stopped, since it looks new then.
    #[test]
    fn a_converted_figure_goes_with_its_eps_and_with_a_stopped_run() {
        use std::fs;
        let (base, root, mut session) = test_session("converted-figure");
        session.cfg.main = "tex/main.tex".into();
        for folder in ["tex", "figs"] {
            fs::create_dir(root.join(folder)).unwrap();
        }
        fs::write(root.join("tex/main.tex"), "").unwrap();
        for name in ["figs/a.eps", "figs/b.EPS", "figs/shipped.eps", "figs/shipped-eps-converted-to.pdf"] {
            fs::write(root.join(name), "one").unwrap();
        }
        let dated = std::time::SystemTime::now() - Duration::from_secs(100_000);
        fs::File::options().write(true).open(root.join("figs/a.eps")).unwrap().set_modified(dated).unwrap();
        session.snapshot().unwrap();
        let work = session.work.clone();
        let modified = |path: &str| fs::metadata(work.join(path)).unwrap().modified().unwrap();
        let project = |path: &str| fs::metadata(root.join(path)).unwrap().modified().unwrap();
        for name in ["figs/a.eps", "figs/shipped-eps-converted-to.pdf"] {
            // A file system may keep the date less exactly.
            let (a, b) = (modified(name), project(name));
            assert!(a.max(b).duration_since(a.min(b)).unwrap() < Duration::from_millis(10), "{name}");
        }

        let made = ["figs/a-eps-converted-to.pdf", "tex/a-eps-converted-to.pdf", "figs/b-EPS-converted-to.pdf"];
        for name in made.iter().chain(&["figs/shipped-eps-converted-to.pdf"]) {
            fs::write(work.join(name), "%PDF made here %%EOF\n").unwrap();
        }
        let present = || made.map(|name| work.join(name).exists());
        fs::write(root.join("tex/main.tex"), "another text").unwrap();
        session.snapshot().unwrap();
        assert_eq!(present(), [true; 3]);
        fs::write(root.join("figs/a.eps"), "other").unwrap();
        fs::write(root.join("figs/shipped.eps"), "other").unwrap();
        session.snapshot().unwrap();
        assert_eq!(present(), [false, false, true]);
        assert_eq!(fs::read_to_string(work.join("figs/shipped-eps-converted-to.pdf")).unwrap(), "one");

        fs::write(work.join(made[0]), "%PDF cut o").unwrap();
        session.stop_run();
        assert_eq!(present(), [false, false, true]);
        let _ = fs::remove_dir_all(&base);
    }

    fn simulate_case_rename(from: &std::path::Path, to: &std::path::Path) {
        std::fs::rename(from, to).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(to, from).unwrap();
    }

    #[test]
    fn case_rename_retires_old_override_in_both_directions_and_on_changed_draft() {
        use std::path::Path;
        for (label, old_name, new_name) in [
            ("lower-to-upper", "chapter.tex", "Chapter.tex"),
            ("upper-to-lower", "Chapter.tex", "chapter.tex"),
        ] {
            let (base, root, mut session) = test_session(&format!("r15w09-close-{label}"));
            let old_path = root.join(old_name);
            let new_path = root.join(new_name);
            std::fs::write(&old_path, "disk v1\n").unwrap();

            assert!(session.request(serde_json::json!({
                "op": "update",
                "generation": 1,
                "files": [{"path": &old_path, "text": "stale draft\n"}],
                "closed": []
            })));
            assert!(session.overrides.contains_key(Path::new(old_name)));
            session.snapshot().unwrap();

            simulate_case_rename(&old_path, &new_path);

            // Direct close of the old lexical spelling after rename retires the stale draft.
            assert!(session.request(serde_json::json!({
                "op": "update",
                "generation": 2,
                "files": [],
                "closed": [&old_path]
            })));
            assert!(session.overrides.is_empty(), "{:?}", session.overrides);
            session.snapshot().unwrap();
            assert_eq!(
                std::fs::read_to_string(session.work.join(new_name)).unwrap(),
                "disk v1\n"
            );

            // Re-seed an override under the old spelling, then replace with a changed draft.
            session
                .overrides
                .insert(std::path::PathBuf::from(old_name), "stale draft\n".into());
            assert!(session.request(serde_json::json!({
                "op": "update",
                "generation": 3,
                "files": [{"path": &old_path, "text": "changed draft\n"}],
                "closed": []
            })));
            assert!(!session.overrides.contains_key(Path::new(old_name)));
            assert_eq!(
                session.overrides.get(Path::new(new_name)).map(String::as_str),
                Some("changed draft\n")
            );
            session.snapshot().unwrap();
            assert_eq!(
                std::fs::read_to_string(session.work.join(new_name)).unwrap(),
                "changed draft\n"
            );

            // Closing via the canonical path also retires the override cleanly.
            assert!(session.request(serde_json::json!({
                "op": "update",
                "generation": 4,
                "files": [],
                "closed": [&new_path]
            })));
            assert!(session.overrides.is_empty(), "{:?}", session.overrides);
            session.snapshot().unwrap();
            assert_eq!(
                std::fs::read_to_string(session.work.join(new_name)).unwrap(),
                "disk v1\n"
            );

            let _ = std::fs::remove_dir_all(&base);
        }
    }

    #[cfg(unix)]
    #[test]
    fn distinct_case_siblings_remain_independent_overrides() {
        use std::path::Path;
        let (base, root, mut session) = test_session("r15w09-distinct");
        let lower = root.join("chapter.tex");
        let upper = root.join("Chapter.tex");
        std::fs::write(&lower, "lower disk\n").unwrap();
        std::fs::write(&upper, "upper disk\n").unwrap();

        assert!(session.request(serde_json::json!({
            "op": "update",
            "generation": 1,
            "files": [
                {"path": &lower, "text": "lower draft\n"},
                {"path": &upper, "text": "upper draft\n"}
            ],
            "closed": []
        })));
        assert_eq!(session.overrides.len(), 2);

        assert!(session.request(serde_json::json!({
            "op": "update",
            "generation": 2,
            "files": [],
            "closed": [&lower]
        })));
        assert!(!session.overrides.contains_key(Path::new("chapter.tex")));
        assert_eq!(
            session.overrides.get(Path::new("Chapter.tex")).map(String::as_str),
            Some("upper draft\n")
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn snapshot_invalidates_materialized_case_alias_before_reusing_equal_stamp() {
        use std::path::PathBuf;
        let (base, root, mut session) = test_session("r15w09-materialized-alias");
        let upper = root.join("Chapter.tex");
        std::fs::write(&upper, "disk content\n").unwrap();

        session.snapshot().unwrap();
        let disk_entry = session
            .materialized
            .get(&PathBuf::from("Chapter.tex"))
            .cloned()
            .expect("Chapter.tex materialized");

        // Simulate a stale alias ("chapter.tex") in materialized while the real
        // snapshot file for "Chapter.tex" was deleted by removing the alias on a
        // case-insensitive filesystem.
        session
            .materialized
            .insert(PathBuf::from("chapter.tex"), super::Entry::File(super::Stamp::Buffer("stale\n".into())));
        std::fs::remove_file(session.work.join("Chapter.tex")).unwrap();

        session.snapshot().unwrap();
        assert!(session.materialized.get(&PathBuf::from("Chapter.tex")) == Some(&disk_entry));
        assert_eq!(
            std::fs::read_to_string(session.work.join("Chapter.tex")).unwrap(),
            "disk content\n"
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    /// R17W-08: Windows reads `refs.BIB` for `refs`, so a leftover one goes too.
    #[test]
    fn leftover_databases_go_whatever_the_case_of_their_extension() {
        let build = std::env::temp_dir().join(format!("pitex-r17w08-{}", std::process::id()));
        std::fs::create_dir_all(build.join("sub")).unwrap();
        for name in ["refs.bib", "sub/written.BIB", "local.Bst", "main.bbl", "sub/gen.TeX", "main.aux"] {
            std::fs::write(build.join(name), "x").unwrap();
        }
        super::remove_written_inputs(&build).unwrap();
        let left = ["refs.bib", "sub/written.BIB", "local.Bst", "main.bbl", "sub/gen.TeX", "main.aux"].map(|name| build.join(name).exists());
        std::fs::remove_dir_all(&build).unwrap();
        assert_eq!(left, [false, false, false, true, false, true]);
    }

    #[test]
    fn contents_lists_tracks_writefile_lists_and_filtered_aux_values() {
        let (base, _root, session) = test_session("r19w02-lists");
        std::fs::create_dir_all(&session.build).unwrap();
        std::fs::write(
            session.artifact("aux"),
            "\\relax \n\\citation{a}\n\\@writefile{lol}{\\contentsline {lstlisting}{Quicksort}{1}{}}\n\\newlabel{eq}{{1}{1}}\n\\gdef \\@abspage@last{1}\n",
        )
        .unwrap();
        std::fs::write(session.artifact("lol"), "\\contentsline {lstlisting}{Quicksort}{1}{}\n").unwrap();

        let before = session.contents_lists();
        assert!(before.contains_key("lol"));
        assert!(before.contains_key(".aux"));

        // Ignored lines (citations, last page) do not trigger another pass.
        std::fs::write(
            session.artifact("aux"),
            "\\relax \n\\citation{a}\n\\citation{b}\n\\@writefile{lol}{\\contentsline {lstlisting}{Quicksort}{1}{}}\n\\newlabel{eq}{{1}{1}}\n\\gdef \\@abspage@last{2}\n",
        )
        .unwrap();
        assert_eq!(before, session.contents_lists());

        // A changed bibcite/newlabel or custom list entry does trigger a rerun.
        std::fs::write(
            session.artifact("aux"),
            "\\relax \n\\@writefile{lol}{\\contentsline {lstlisting}{Quicksort}{1}{}}\n\\newlabel{eq}{{1}{1}}\n\\bibcite{a}{1}\n",
        )
        .unwrap();
        assert_ne!(before, session.contents_lists());

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn contents_lists_retains_indented_continuations_of_kept_aux_commands() {
        let (base, _root, session) = test_session("r19w02-longtable-cont");
        std::fs::create_dir_all(&session.build).unwrap();

        let aux_v1 = concat!(
            "\\relax \n",
            "\\@writefile{toc}{\\contentsline {section}{Intro}\n",
            "    {1}{}}\n",
            "\\gdef \\LT@i {\\LT@entry \n",
            "    {1}{17.00003pt}\\LT@entry \n",
            "    {1}{17.55559pt}}\n",
            "\\gdef \\@abspage@last{1}\n",
            "    ignored-known-continuation\n",
        );
        std::fs::write(session.artifact("aux"), aux_v1).unwrap();
        let before = session.contents_lists();

        // Changing continuation lines under `\@writefile` or `KNOWN` does not trigger a rerun.
        let aux_same = concat!(
            "\\relax \n",
            "\\@writefile{toc}{\\contentsline {section}{Intro}\n",
            "    {99}{}}\n",
            "\\gdef \\LT@i {\\LT@entry \n",
            "    {1}{17.00003pt}\\LT@entry \n",
            "    {1}{17.55559pt}}\n",
            "\\gdef \\@abspage@last{2}\n",
            "    different-known-continuation\n",
        );
        std::fs::write(session.artifact("aux"), aux_same).unwrap();
        assert_eq!(before, session.contents_lists());

        // Widening a `longtable` column updates only indented continuation lines -> must differ.
        let aux_wider = concat!(
            "\\relax \n",
            "\\@writefile{toc}{\\contentsline {section}{Intro}\n",
            "    {99}{}}\n",
            "\\gdef \\LT@i {\\LT@entry \n",
            "    {1}{146.4725pt}\\LT@entry \n",
            "    {1}{17.55559pt}}\n",
            "\\gdef \\@abspage@last{2}\n",
        );
        std::fs::write(session.artifact("aux"), aux_wider).unwrap();
        assert_ne!(before, session.contents_lists());

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn timeout_recovers_pass_one_pdf_on_later_pass_and_bibliography() {
        use std::process::{Command, Stdio};
        use std::time::{Duration, Instant};

        let spawn_sleeper = || {
            let mut cmd = if cfg!(windows) {
                let mut c = Command::new("cmd");
                c.args(["/C", "ping -n 10 127.0.0.1 >nul"]);
                c
            } else {
                let mut c = Command::new("sleep");
                c.arg("10");
                c
            };
            cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
            super::ProcessTree::spawn(&mut cmd).unwrap()
        };

        // Case 1: pass 2 times out after set_finished_aside -> restores pass 1 PDF and clears warm.
        let (base, _root, mut session) = test_session("r19w08-pass2-timeout");
        std::fs::create_dir_all(&session.build).unwrap();
        std::fs::write(session.artifact("pdf"), b"%PDF-1.4\npass1").unwrap();
        std::fs::write(session.artifact("log"), "Output written on main.pdf (1 page).\n").unwrap();
        session.set_finished_aside().unwrap();
        assert!(!session.artifact("pdf").is_file());
        session.warm = Some("pdflatex".into());
        session.running = Some(super::Running {
            tree: spawn_sleeper(),
            generation: 7,
            pass: 2,
            bibliography: false,
            bbl_before: None,
            tex_wrote_bbl: false,
            bib_signature: None,
            pass1_rerun: false,
            pass1_succeeded: false,
            pass1_bib_rerun: false,
            lists: Default::default(),
            inputs: Default::default(),
            figures: 0,
            started: Instant::now() - super::PASS_TIMEOUT - Duration::from_secs(1),
            total_started: Instant::now(),
        });
        session.tick();
        assert!(session.running.is_none());
        assert!(session.warm.is_none());
        assert_eq!(session.completed.map(|(g, _)| g), Some(7));
        assert_eq!(std::fs::read(session.artifact("pdf")).unwrap(), b"%PDF-1.4\npass1");
        let _ = std::fs::remove_dir_all(&base);

        // Case 2: bibliography tool times out -> publishes pass 1 PDF still in build and clears warm.
        let (base, _root, mut session) = test_session("r19w08-bib-timeout");
        std::fs::create_dir_all(&session.build).unwrap();
        std::fs::write(session.artifact("pdf"), b"%PDF-1.4\nbib-pass1").unwrap();
        session.warm = Some("pdflatex".into());
        session.running = Some(super::Running {
            tree: spawn_sleeper(),
            generation: 9,
            pass: 2,
            bibliography: true,
            bbl_before: None,
            tex_wrote_bbl: false,
            bib_signature: None,
            pass1_rerun: false,
            pass1_succeeded: false,
            pass1_bib_rerun: false,
            lists: Default::default(),
            inputs: Default::default(),
            figures: 0,
            started: Instant::now() - super::PASS_TIMEOUT - Duration::from_secs(1),
            total_started: Instant::now(),
        });
        session.tick();
        assert!(session.running.is_none());
        assert!(session.warm.is_none());
        assert_eq!(session.completed.map(|(g, _)| g), Some(9));
        let _ = std::fs::remove_dir_all(&base);

        // Case 3: the first pass was converting figures -> tried again while more of them are done.
        let (base, root, mut session) = test_session("figures-timeout");
        session.cfg.engine = Some(std::env::current_exe().unwrap().into());
        for name in ["main.tex", "a.eps", "b.eps"] {
            std::fs::write(root.join(name), "").unwrap();
        }
        session.snapshot().unwrap();
        std::fs::write(session.work.join("a-eps-converted-to.pdf"), "%PDF %%EOF").unwrap();
        for (figures, again) in [(0, true), (2, false)] {
            session.running = Some(super::Running {
                tree: spawn_sleeper(),
                generation: 11,
                pass: 1,
                bibliography: false,
                bbl_before: None,
                tex_wrote_bbl: false,
                bib_signature: None,
                pass1_rerun: false,
                pass1_succeeded: false,
                pass1_bib_rerun: false,
                lists: Default::default(),
                inputs: Default::default(),
                figures,
                started: Instant::now() - super::PASS_TIMEOUT - Duration::from_secs(1),
                total_started: Instant::now(),
            });
            session.tick();
            assert_eq!(session.running.take().map(|run| (run.generation, run.pass)), again.then_some((11, 1)));
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    /// R22P-18: preserve a `.bbl` that TeX itself wrote in this pass when no
    /// `.bib` database can be read, while never reviving a stale `.bbl` left
    /// over from an earlier BibTeX/Biber run after the `.bib` is deleted.
    #[test]
    fn tex_written_bbl_is_preserved_but_stale_bibtex_bbl_is_not() {
        let (base, root, mut session) = test_session("r22p18-bbl");
        std::fs::write(root.join("main.tex"), "\\documentclass{article}\n").unwrap();
        session.snapshot().unwrap();
        let aux = "\\bibdata{refs}\n";
        let missing_log = "I couldn't open database file refs.bib\n";
        let tex_bbl = "\\begin{thebibliography}{1}\n\\bibitem{knuth} Knuth.\n\\end{thebibliography}\n";
        let empty_bbl = "\\begin{thebibliography}{}\n\n\\end{thebibliography}\n";
        let job_bbl = session.main_dir().join(super::BIBLIOGRAPHY_JOB).with_extension("bbl");

        // Case 1: cold start, TeX writes `build/main.bbl` (filecontents*), no refs.bib.
        assert!(session.artifact("bbl").exists() == false);
        std::fs::write(session.artifact("aux"), aux).unwrap();
        std::fs::write(session.artifact("bbl"), tex_bbl).unwrap();
        assert!(session.tex_wrote_bbl(None, ""));
        std::fs::write(session.build.join("bibliography-output.log"), missing_log).unwrap();
        std::fs::write(&job_bbl, empty_bbl).unwrap();
        session.collect_bibliography(false, true).unwrap();
        assert_eq!(std::fs::read_to_string(session.artifact("bbl")).unwrap(), tex_bbl);
        assert!(session.bbl_written_by_tex);

        // Warm start after a TeX-written `.bbl` clears it before pass 1 so edits regenerate.
        session.warm = Some(session.engine());
        session.snapshot().unwrap();
        assert!(!session.artifact("bbl").exists());
        assert!(!session.bbl_written_by_tex);

        // Case 2: earlier BibTeX run succeeded -> then `.bib` is deleted on warm start.
        // TeX does NOT write `.bbl` in pass 1 -> stale BibTeX `.bbl` MUST NOT come back.
        let stale_bbl = "\\begin{thebibliography}{1}\n\\bibitem{old} Old.\n\\end{thebibliography}\n";
        std::fs::write(&job_bbl, stale_bbl).unwrap();
        session.collect_bibliography(true, false).unwrap();
        assert!(!session.bbl_written_by_tex);
        assert_eq!(std::fs::read_to_string(session.artifact("bbl")).unwrap(), stale_bbl);

        let before = std::fs::read(session.artifact("bbl")).ok();
        assert!(!session.tex_wrote_bbl(before.as_deref(), "\\openout1 = `main.aux'.\n"));
        std::fs::write(session.artifact("aux"), aux).unwrap();
        std::fs::write(session.build.join("bibliography-output.log"), missing_log).unwrap();
        std::fs::write(&job_bbl, empty_bbl).unwrap();
        session.collect_bibliography(false, false).unwrap();
        assert_eq!(std::fs::read_to_string(session.artifact("bbl")).unwrap(), empty_bbl);

        // Case 3: warm start where TeX overwrites an existing `.bbl` with identical bytes.
        assert!(session.tex_wrote_bbl(
            Some(empty_bbl.as_bytes()),
            "LaTeX Info: Writing file `./main.bbl'.\n\\openout15 = `main.bbl'.\n",
        ));

        let _ = std::fs::remove_dir_all(&base);
    }

    /// R22P-27: build `.ind` in `build` from TeX's `.idx` without writing into
    /// the project folder, while letting an author-provided `.ind` always win.
    #[test]
    fn build_indices_runs_in_build_and_respects_author_ind() {
        if std::process::Command::new("makeindex")
            .arg("-q")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_err()
        {
            return;
        }
        let (base, root, mut session) = test_session("r22p27-idx");
        std::fs::write(root.join("main.tex"), "\\documentclass{article}\n").unwrap();
        session.snapshot().unwrap();

        // Empty `.idx` does not trigger a wasted rerun.
        std::fs::write(session.build.join("empty.idx"), "").unwrap();
        assert!(!session.build_indices("").unwrap());
        let _ = std::fs::remove_file(session.build.join("empty.idx"));
        let _ = std::fs::remove_file(session.build.join("empty.ind"));

        // Non-empty `.idx` generates `.ind` in `build`, never in `root` or `work`.
        std::fs::write(
            session.build.join("main.idx"),
            "\\indexentry{alpha}{1}\n\\indexentry{beta}{1}\n",
        )
        .unwrap();
        assert!(session.build_indices("").unwrap());
        let ind = std::fs::read_to_string(session.build.join("main.ind")).unwrap();
        assert!(ind.contains("\\item alpha, 1"), "{ind}");
        assert!(ind.contains("\\item beta, 1"), "{ind}");
        assert!(!root.join("main.ind").exists());
        assert!(!session.main_dir().join("main.ind").exists());

        // Identical `.idx` on pass 2 hits cache -> no extra rerun.
        assert!(!session.build_indices("").unwrap());

        // Project-local `.ist` style is found via INDEXSTYLE and editing it invalidates cache.
        std::fs::write(root.join("my.ist"), "preamble \"\\\\begin{theindex}\\n% STYLE_V1\\n\"\n").unwrap();
        session.warm = Some(session.engine());
        session.snapshot().unwrap();
        assert!(session.build.join("main.ind").is_file(), "warm start keeps build/*.ind");
        std::fs::write(
            session.build.join("main.idx"),
            "\\indexentry{alpha}{1}\n",
        )
        .unwrap();
        let style_log = "runsystem(makeindex -s my.ist main.idx)...executed safely (allowed).\n";
        assert!(session.build_indices(style_log).unwrap());
        assert!(std::fs::read_to_string(session.build.join("main.ind")).unwrap().contains("STYLE_V1"));
        assert!(!session.build_indices(style_log).unwrap());
        std::fs::write(root.join("my.ist"), "preamble \"\\\\begin{theindex}\\n% STYLE_V2\\n\"\n").unwrap();
        session.warm = Some(session.engine());
        session.snapshot().unwrap();
        std::fs::write(
            session.build.join("main.idx"),
            "\\indexentry{alpha}{1}\n",
        )
        .unwrap();
        assert!(session.build_indices(style_log).unwrap());
        assert!(std::fs::read_to_string(session.build.join("main.ind")).unwrap().contains("STYLE_V2"));

        // Author-provided `.ind` in project always wins and removes any generated build `.ind`.
        let author_ind = "\\begin{theindex}\n  \\item custom, 9\n\\end{theindex}\n";
        std::fs::write(root.join("main.ind"), author_ind).unwrap();
        session.warm = Some(session.engine());
        session.snapshot().unwrap();
        assert!(!session.build.join("main.ind").exists(), "warm start clears shadowed build/*.ind");
        std::fs::write(
            session.build.join("main.idx"),
            "\\indexentry{alpha}{1}\n",
        )
        .unwrap();
        assert!(!session.build_indices("").unwrap());
        assert!(!session.build.join("main.ind").exists());
        assert_eq!(std::fs::read_to_string(root.join("main.ind")).unwrap(), author_ind);

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn page_count_unwraps_79_column_output_written_lines() {
        let one_page_pdf = b"%PDF-1.4\n/Type /Page\n%%EOF\n";

        // pdfTeX single line (singular & plural) and XeTeX format
        assert_eq!(
            super::page_count(one_page_pdf, "Output written on main.pdf (1 page, 900 bytes).\n"),
            1
        );
        assert_eq!(
            super::page_count(one_page_pdf, "Output written on main.pdf (31 pages, 12345 bytes).\n"),
            31
        );
        assert_eq!(
            super::page_count(one_page_pdf, "Output written on main.pdf (5 pages).\n"),
            5
        );

        // Wrapped mid-path (CRLF)
        let wrapped_path = concat!(
            "Output written on C:/Users/alice/Documents/very_long_project_folder_name/buil\r\n",
            "d/manuscript_final.pdf (14 pages, 88210 bytes).\r\n",
            "Transcript written on main.log.\r\n",
        );
        assert_eq!(super::page_count(one_page_pdf, wrapped_path), 14);

        // Wrapped mid-number `(3\n1 pages`
        let wrapped_number = concat!(
            "Output written on C:/long/path/to/session/build/main_long_name_here.pdf (3\n",
            "1 pages, 12345 bytes).\n",
        );
        assert_eq!(super::page_count(one_page_pdf, wrapped_number), 31);

        // Wrapped mid-word `(5 page\ns).` (XeTeX)
        let wrapped_word = concat!(
            "Output written on C:/long/path/to/session/build/main_long_name_here.pdf (5 page\n",
            "s).\n",
        );
        assert_eq!(super::page_count(one_page_pdf, wrapped_word), 5);

        // Parentheses in filename path before `(12 pages).`
        let parens_in_path = "Output written on C:/Users/me (work)/main.pdf (12 pages).\n";
        assert_eq!(super::page_count(one_page_pdf, parens_in_path), 12);

        // Raw PDF fallback when log has no Output written on line
        let three_page_pdf = b"%PDF-1.4\n/Type /Pages\n/Type /Page\n/Type /Page\n/Type /Page\n%%EOF\n";
        assert_eq!(super::page_count(three_page_pdf, "no summary here\n"), 3);
    }

    #[test]
    fn index_requests_from_log_parses_imakeidx_ltxdoc_and_rejects_unsafe_or_unsupported() {
        use super::IndexRequest;

        // runsystem with wrapped 79-col line, -s<style>, and safe flags
        let runsystem_log = concat!(
            "runsystem(makeindex -smy_very_long_custom_st\n",
            "yle.ist -g -c -l -r -o evil.ind main.idx)...executed safely (allowed).\n",
        );
        let reqs = super::index_requests_from_log(runsystem_log, "main");
        assert_eq!(
            reqs.by_idx.get("main.idx"),
            Some(&IndexRequest::MakeIndex {
                style: Some("my_very_long_custom_style.ist".into()),
                flags: vec!["-g".into(), "-c".into(), "-l".into(), "-r".into()],
            })
        );

        // Package imakeidx Warning with wrapped command
        let imakeidx_log = concat!(
            "Package imakeidx Warning: Remember to run (pdf)latex again after calling\n",
            "(imakeidx)                `makeindex -s styles/custom_long_name_for_the_pro\n",
            "ject.ist -g persons.idx'\n",
            "(imakeidx)                or call the program yourself.\n",
        );
        let reqs = super::index_requests_from_log(imakeidx_log, "main");
        assert_eq!(
            reqs.by_idx.get("persons.idx"),
            Some(&IndexRequest::MakeIndex {
                style: Some("styles/custom_long_name_for_the_project.ist".into()),
                flags: vec!["-g".into()],
            })
        );

        // ltxdoc / l3doc defaults main job style to gind.ist when no explicit makeindex request exists
        for log in [
            "Document Class: ltxdoc 2022/06/22 v2.1g\n",
            "Document Class: l3doc 2024/01/01 L3 documentation class\n",
        ] {
            let reqs = super::index_requests_from_log(log, "mypkg");
            assert_eq!(
                reqs.by_idx.get("mypkg.idx"),
                Some(&IndexRequest::MakeIndex {
                    style: Some("gind.ist".into()),
                    flags: vec![],
                }),
                "{log}"
            );
        }

        // Explicit makeindex request without -s must not be overridden with gind.ist
        let explicit_log =
            "Document Class: ltxdoc 2022/06/22 v2.1g\nrunsystem(makeindex mypkg.idx)...executed.\n";
        let reqs = super::index_requests_from_log(explicit_log, "mypkg");
        assert_eq!(
            reqs.by_idx.get("mypkg.idx"),
            Some(&IndexRequest::MakeIndex {
                style: None,
                flags: vec![],
            })
        );

        // Ordinary documents mentioning doc.sty / *doc.sty / Package: doc must not trigger gind.ist
        for log in [
            "Document Class: article\n(./thesisdoc.sty\nPackage: thesisdoc 2024/01/01)\n",
            "Document Class: article\n(/usr/share/texlive/texmf-dist/tex/latex/hypdoc/hypdoc.sty\nPackage: doc 2023/06/17 v3.0l)\n",
            "Document Class: article\n(./sub/doc.sty)\n",
            "Document Class: article\nsee (doc.sty for details\n",
            "Package: doc 2023/06/17 v3.0l\n(/usr/share/texlive/texmf-dist/tex/latex/base/doc.sty)\n",
        ] {
            let reqs = super::index_requests_from_log(log, "main");
            assert!(
                !reqs.by_idx.contains_key("main.idx"),
                "unexpected gind.ist for log: {log}"
            );
        }

        // Unsupported processors: xindy, texindy, splitindex
        for (cmd, targeted) in [
            ("xindy -L english -M texindy main.idx", true),
            ("texindy main.idx", true),
            ("truexindy main.idx", true),
            ("mendex main.idx", true),
            ("upmendex main.idx", true),
            ("splitindex", false),
        ] {
            let log = format!(
                "Package imakeidx Warning: Remember to run xelatex again after calling\n(imakeidx)                `{cmd}'\n"
            );
            let reqs = super::index_requests_from_log(&log, "main");
            if targeted {
                assert!(
                    matches!(reqs.by_idx.get("main.idx"), Some(IndexRequest::Unsupported(_))),
                    "{cmd}: {reqs:?}"
                );
            } else {
                assert!(reqs.global_unsupported.is_some(), "{cmd}: {reqs:?}");
            }
        }

        // Unsafe -s style paths are rejected even with ltxdoc
        for bad in ["../evil.ist", "/etc/evil.ist", "C:evil.ist", "-g", "a\\..\\b.ist"] {
            let log = format!(
                "Document Class: ltxdoc\nrunsystem(makeindex -s {bad} main.idx)...executed.\n"
            );
            let reqs = super::index_requests_from_log(&log, "main");
            assert!(
                matches!(reqs.by_idx.get("main.idx"), Some(IndexRequest::Unsupported(_))),
                "{bad}: {reqs:?}"
            );
        }
    }

    #[test]
    fn unserved_glossaries_detects_missing_outputs_and_respects_existing_ones() {
        let (base, _root, session) = test_session("r23p04-glossaries");
        std::fs::create_dir_all(&session.build).unwrap();
        std::fs::create_dir_all(session.main_dir()).unwrap();

        // Empty / whitespace files produce no warning.
        std::fs::write(session.build.join("main.glo"), "   \n").unwrap();
        assert_eq!(
            super::unserved_glossaries(&session.build, &session.main_dir(), "No file main.gls.\n"),
            None
        );

        // Non-empty .glo, .acn, .nlo with matching No file lines (including wrapped & ./).
        std::fs::write(session.build.join("main.glo"), "\\glossaryentry{x}{1}\n").unwrap();
        std::fs::write(session.build.join("main.acn"), "\\glossaryentry{y}{1}\n").unwrap();
        std::fs::write(session.build.join("main.nlo"), "\\nomenclatureentry{z}{1}\n").unwrap();
        let log = "No file main.g\nls.\nNo file ./main.acr.\nNo file main.nls.\n";
        let warning = super::unserved_glossaries(&session.build, &session.main_dir(), log)
            .expect("glossary warning");
        assert_eq!(
            warning,
            "The preview does not build glossaries or nomenclature (main.acr, main.gls, main.nls); these sections stay empty until a full build has written these files"
        );

        // Without `No file ...` in log, no warning is emitted.
        assert_eq!(
            super::unserved_glossaries(&session.build, &session.main_dir(), "Output written on main.pdf (1 page).\n"),
            None
        );

        // Supplying .gls in main_dir and .nls in build removes them from the warning.
        std::fs::write(session.main_dir().join("main.gls"), "% gloss\n").unwrap();
        std::fs::write(session.build.join("main.nls"), "% nomencl\n").unwrap();
        let warning = super::unserved_glossaries(&session.build, &session.main_dir(), log)
            .expect("remaining acronym warning");
        assert_eq!(
            warning,
            "The preview does not build glossaries or nomenclature (main.acr); these sections stay empty until a full build has written these files"
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    /// R24P-03a: dynamic `\@newglossary` parsing (`glossaries` and `glossaries-extra`)
    /// discovers custom `(in_ext, out_ext)` pairs, warns when missing, stays silent
    /// when author-supplied, and cleans custom inputs on warm start.
    #[test]
    fn unserved_glossaries_discovers_custom_newglossary_extensions_dynamically() {
        let (base, root, mut session) = test_session("r24p03-dyn-glossaries");
        session.snapshot().unwrap();

        let aux = concat!(
            "\\relax \n",
            "\\providecommand\\@newglossary[4]{}\n",
            "\\@newglossary{main}{glg}{gls}{glo}\n",
            "\\@newglossary{symbols}{slg}{syi}{syg}\n",
            "\\@newglossary{abbreviations}{glg-abr}{gls-abr}{glo-abr}\n",
            "\\@newglossary{bad}{log}{../evil}{../in}\n",
        );
        std::fs::write(session.build.join("main.aux"), aux).unwrap();
        std::fs::write(
            session.build.join("main.syg"),
            "\\glossaryentry{$\\pi$?\\glossentry{pi}}{1}\n",
        )
        .unwrap();
        std::fs::write(
            session.build.join("main.glo-abr"),
            "\\glossaryentry{API?\\glossentry{api}}{1}\n",
        )
        .unwrap();
        let log = "No file main.syi.\nNo file main.gls-abr.\n";

        let warning = super::unserved_glossaries(&session.build, &session.main_dir(), log)
            .expect("custom glossary warning");
        assert_eq!(
            warning,
            "The preview does not build glossaries or nomenclature (main.gls-abr, main.syi); these sections stay empty until a full build has written these files"
        );

        // Author-supplied `main.syi` suppresses `main.syi`, leaving only `main.gls-abr`.
        std::fs::write(root.join("main.syi"), "% prebuilt symbols\n").unwrap();
        session.warm = Some(session.engine());
        session.snapshot().unwrap();
        // Warm start also cleans previously discovered custom glossary inputs (`.syg`, `.glo-abr`).
        assert!(!session.build.join("main.syg").exists());
        assert!(!session.build.join("main.glo-abr").exists());

        std::fs::write(
            session.build.join("main.syg"),
            "\\glossaryentry{$\\pi$?\\glossentry{pi}}{1}\n",
        )
        .unwrap();
        std::fs::write(
            session.build.join("main.glo-abr"),
            "\\glossaryentry{API?\\glossentry{api}}{1}\n",
        )
        .unwrap();
        let warning = super::unserved_glossaries(&session.build, &session.main_dir(), log)
            .expect("remaining abbreviations warning");
        assert_eq!(
            warning,
            "The preview does not build glossaries or nomenclature (main.gls-abr); these sections stay empty until a full build has written these files"
        );

        // Author-supplied `main.gls-abr` suppresses all warnings.
        std::fs::write(session.main_dir().join("main.gls-abr"), "% prebuilt abbr\n").unwrap();
        assert_eq!(
            super::unserved_glossaries(&session.build, &session.main_dir(), log),
            None
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    /// R24P-03b: `splitidx` tagged `\indexentry[<tag>]{...}` lines emit the
    /// unserved-indices warning when `<job>-<tag>.ind` is missing, skip `makeindex`,
    /// and never warn when author-supplied.
    #[test]
    fn build_indices_detects_splitidx_and_respects_author_supplied_ind() {
        let (base, root, mut session) = test_session("r24p03-splitidx");
        session.snapshot().unwrap();

        let idx = b"\\indexentry[per]{Euler}{1}\n\\indexentry[idx]{Alpha}{1}\n\\indexentry[../bad]{Skip}{1}\n";
        assert_eq!(super::splitidx_tags(idx), vec!["idx", "per"]);

        std::fs::write(session.build.join("main.idx"), idx).unwrap();
        assert!(!session.build_indices("No file main-idx.ind.\nNo file main-per.ind.\n").unwrap());
        assert!(!session.build.join("main.ind").exists(), "splitidx must not invoke makeindex");
        assert_eq!(
            session.warnings,
            vec![
                "The preview could not build indices for main-idx.ind, main-per.ind; they stay empty until a full build has written these files"
            ]
        );

        // Author supplies `main-idx.ind` -> only `main-per.ind` remains unserved.
        std::fs::write(root.join("main-idx.ind"), "\\begin{theindex}\\item Alpha, 1\\end{theindex}\n").unwrap();
        session.warm = Some(session.engine());
        session.snapshot().unwrap();
        std::fs::write(session.build.join("main.idx"), idx).unwrap();
        assert!(!session.build_indices("").unwrap());
        assert_eq!(
            session.warnings,
            vec![
                "The preview could not build indices for main-per.ind; they stay empty until a full build has written these files"
            ]
        );

        // Author supplies `main-per.ind` too -> zero warnings.
        std::fs::write(root.join("main-per.ind"), "\\begin{theindex}\\item Euler, 1\\end{theindex}\n").unwrap();
        session.warm = Some(session.engine());
        session.snapshot().unwrap();
        std::fs::write(session.build.join("main.idx"), idx).unwrap();
        assert!(!session.build_indices("").unwrap());
        assert!(session.warnings.is_empty(), "{:?}", session.warnings);

        let _ = std::fs::remove_dir_all(&base);
    }

    /// R24P-04: `lualatex` is allowlisted in both `PITEX_PREVIEW_PROGRAM` and
    /// magic comment selection, and LuaTeX's `\openout` log syntax is recognized.
    #[test]
    fn engine_allowlists_lualatex_and_parses_luatex_openout() {
        let (base, root, mut session) = test_session("r24p04-lualatex");
        assert_eq!(
            super::magic_program("% !TEX program = lualatex\n\\documentclass{article}\n").as_deref(),
            Some("lualatex")
        );
        assert_eq!(
            super::magic_program("\u{feff}% !TEX TS-program = LuaLaTeX\r\n").as_deref(),
            Some("lualatex")
        );

        std::fs::write(root.join("main.tex"), "% !TEX program = lualatex\n").unwrap();
        session.snapshot().unwrap();
        assert_eq!(session.engine(), "lualatex");

        // Explicit app program overrides magic comment.
        session.cfg.program = Some("lualatex".into());
        std::fs::write(root.join("main.tex"), "% !TEX program = pdflatex\n").unwrap();
        session.snapshot().unwrap();
        assert_eq!(session.engine(), "lualatex");

        session.cfg.program = None;
        std::fs::write(root.join("main.tex"), "% !TEX program = unknownengine\n").unwrap();
        session.snapshot().unwrap();
        assert_eq!(session.engine(), "xelatex");

        assert!(super::log_opened_output(
            "\\openout1 = main.bbl\n",
            std::ffi::OsStr::new("main.bbl")
        ));
        assert!(super::log_opened_output(
            "\\openout15 = `main.bbl'.\n",
            std::ffi::OsStr::new("main.bbl")
        ));

        let _ = std::fs::remove_dir_all(&base);
    }

    /// R24P-05: `biber.conf`, `.biber.conf` (in `work`, `main_dir`, and `build`),
    /// and `BIBER_CONF` are included in `BibSignature` for `biber` so creating,
    /// editing (including overlay edits), or deleting them invalidates `skip_bib`.
    #[test]
    fn bib_signature_tracks_biber_conf_dot_biber_conf_and_env_var() {
        let (base, root, mut session) = test_session("r24p05-biber-conf");
        std::fs::write(root.join("refs.bib"), "@book{a, title={Orig}}\n").unwrap();
        session.snapshot().unwrap();
        let write_bcf = |s: &super::Session| {
            std::fs::write(
                s.artifact("bcf"),
                "<bcf:datasource>refs.bib</bcf:datasource>\n",
            )
            .unwrap();
        };
        write_bcf(&session);

        let sig_none = session.bibliography_signature_with_biber_conf("biber", None);

        // Overlay edit creates `biber.conf` in `work` -> signature changes.
        assert!(session.request(serde_json::json!({
            "op": "update",
            "generation": 1,
            "files": [{"path": root.join("biber.conf"), "text": "<config>v1</config>"}],
            "closed": []
        })));
        session.snapshot().unwrap();
        write_bcf(&session);
        assert_eq!(
            std::fs::read_to_string(session.work.join("biber.conf")).unwrap(),
            "<config>v1</config>"
        );
        let sig_v1 = session.bibliography_signature_with_biber_conf("biber", None);
        assert_ne!(sig_none, sig_v1);

        // Editing overlay changes `biber.conf` -> signature changes again.
        assert!(session.request(serde_json::json!({
            "op": "update",
            "generation": 2,
            "files": [{"path": root.join("biber.conf"), "text": "<config>v2</config>"}],
            "closed": []
        })));
        session.snapshot().unwrap();
        write_bcf(&session);
        let sig_v2 = session.bibliography_signature_with_biber_conf("biber", None);
        assert_ne!(sig_v1, sig_v2);

        // Closing unsaved `biber.conf` deletes it -> signature reverts to `sig_none`.
        assert!(session.request(serde_json::json!({
            "op": "update",
            "generation": 3,
            "files": [],
            "closed": [root.join("biber.conf")]
        })));
        session.snapshot().unwrap();
        write_bcf(&session);
        assert_eq!(
            session.bibliography_signature_with_biber_conf("biber", None),
            sig_none
        );

        // `.biber.conf` in `work` and `biber.conf` in `build` both change signature.
        std::fs::write(session.work.join(".biber.conf"), "dot-v1").unwrap();
        let sig_dot = session.bibliography_signature_with_biber_conf("biber", None);
        assert_ne!(sig_none, sig_dot);
        std::fs::write(session.build.join("biber.conf"), "build-v1").unwrap();
        let sig_build = session.bibliography_signature_with_biber_conf("biber", None);
        assert_ne!(sig_dot, sig_build);

        // `BIBER_CONF` (relative to `work` and absolute) also changes signature.
        std::fs::write(session.work.join("custom.conf"), "env-rel-v1").unwrap();
        let sig_env_rel = session.bibliography_signature_with_biber_conf(
            "biber",
            Some(std::ffi::OsStr::new("custom.conf")),
        );
        assert_ne!(sig_build, sig_env_rel);
        let abs_conf = base.join("external-biber.conf");
        std::fs::write(&abs_conf, "env-abs-v1").unwrap();
        let sig_env_abs_1 =
            session.bibliography_signature_with_biber_conf("biber", Some(abs_conf.as_os_str()));
        std::fs::write(&abs_conf, "env-abs-v2").unwrap();
        let sig_env_abs_2 =
            session.bibliography_signature_with_biber_conf("biber", Some(abs_conf.as_os_str()));
        assert_ne!(sig_env_abs_1, sig_env_abs_2);

        // BibTeX signatures ignore `biber.conf`.
        let sig_bibtex_a = session.bibliography_signature_with_biber_conf("bibtex", None);
        std::fs::write(session.work.join(".biber.conf"), "dot-v2").unwrap();
        let sig_bibtex_b = session.bibliography_signature_with_biber_conf("bibtex", None);
        assert_eq!(sig_bibtex_a, sig_bibtex_b);

        let _ = std::fs::remove_dir_all(&base);
    }

    /// R24P-06: secondary `.aux` files with `\bibdata{` warn when `<job>.bbl` is
    /// missing or a stub without `\bibitem`, ignore main `.aux` and `\include`d
    /// chapters belonging to the main bibliography, and respect author `.bbl`.
    #[test]
    fn unserved_bibliographies_detects_secondary_aux_and_respects_author_bbl() {
        let (base, _root, session) = test_session("r24p06-sec-bib");
        std::fs::create_dir_all(session.build.join("chapters")).unwrap();
        std::fs::create_dir_all(session.main_dir()).unwrap();

        // Main `.aux` is always excluded.
        std::fs::write(session.build.join("main.aux"), "\\bibdata{refs}\n").unwrap();
        // Included chapter belonging to the main bibliography (no `No file chapters/refs_ch.bbl.`).
        std::fs::write(
            session.build.join("chapters/refs_ch.aux"),
            "\\bibdata{refs}\n",
        )
        .unwrap();
        assert_eq!(
            super::unserved_bibliographies(
                &session.build,
                &session.main_dir(),
                "main",
                "No file main.bbl.\n"
            ),
            None
        );

        // Secondary bibliographies (`multibib`, `bibunits`, `bibtopic` stub without `\bibitem`).
        std::fs::write(session.build.join("sec.aux"), "\\bibdata{refs}\n").unwrap();
        std::fs::write(session.build.join("bu1.aux"), "\\bibdata{refs}\n").unwrap();
        std::fs::write(session.build.join("main1.aux"), "\\bibdata{refs}\n").unwrap();
        std::fs::write(
            session.build.join("main1.bbl"),
            "%%% bibtopic stub without bibitem\n",
        )
        .unwrap();
        let log = "No file sec.bbl.\nNo file ./bu1.bbl.\n(./main1.bbl)\n";
        let warning = super::unserved_bibliographies(&session.build, &session.main_dir(), "main", log)
            .expect("secondary bibliography warning");
        assert_eq!(
            warning,
            "The preview builds only the main bibliography; citations and lists from bu1.bbl, main1.bbl, sec.bbl stay empty until a full build has written these files"
        );

        // Author-supplied `sec.bbl` in `main_dir` and real `main1.bbl` with `\bibitem` suppress warnings.
        std::fs::write(session.main_dir().join("sec.bbl"), "% supplied\n").unwrap();
        std::fs::write(
            session.build.join("main1.bbl"),
            "\\begin{thebibliography}{1}\n\\bibitem{a} A.\n\\end{thebibliography}\n",
        )
        .unwrap();
        let warning = super::unserved_bibliographies(&session.build, &session.main_dir(), "main", log)
            .expect("remaining bu1 warning");
        assert_eq!(
            warning,
            "The preview builds only the main bibliography; citations and lists from bu1.bbl stay empty until a full build has written these files"
        );

        // Removing `bibunits` (log no longer requests `bu1.bbl`) clears the warning.
        assert_eq!(
            super::unserved_bibliographies(
                &session.build,
                &session.main_dir(),
                "main",
                "Output written on main.pdf (1 page).\n"
            ),
            None
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    /// R25P-01: `lualatex` + `imakeidx` source fallback parses `\makeindex[...]`
    /// options (`-s`, `-r`, `-c`, `-l`, `name=`, `program=xindy`), ignores
    /// commented declarations, rejects unsafe style paths, and never overrides
    /// requests already parsed from the log.
    #[test]
    fn imakeidx_requests_from_sources_parses_options_rejects_unsafe_and_ignores_comments() {
        use super::{IndexRequest, IndexRequests};

        let raw_src = concat!(
            "% \\makeindex[options=-s commented.ist]\n",
            "\\makeindex[options=-s my.ist]\n",
            "\\makeindex[name=aut, options={-r -c -l}, title={Authors [A]}]\n",
            "\\makeindex[name=xin, program=xindy, options={-L english}]\n",
            "\\makeindex[name=bad, options=-s ../evil.ist]\n",
            "\\makeindexfoo[options=-s ignored.ist]\n",
            "\\\\% comment after escaped backslash \\makeindex[name=skip, options=-s nope.ist]\n",
            "Literal \\% \\makeindex[name=lit, options={-g}]\n",
        );
        let stripped = vec![super::strip_tex_comments(raw_src)];
        let mut reqs = IndexRequests::default();
        super::imakeidx_requests_from_sources(&stripped, "main", &mut reqs);

        assert_eq!(
            reqs.by_idx.get("main.idx"),
            Some(&IndexRequest::MakeIndex {
                style: Some("my.ist".into()),
                flags: vec![],
            })
        );
        assert_eq!(
            reqs.by_idx.get("aut.idx"),
            Some(&IndexRequest::MakeIndex {
                style: None,
                flags: vec!["-r".into(), "-c".into(), "-l".into()],
            })
        );
        assert!(
            matches!(reqs.by_idx.get("xin.idx"), Some(IndexRequest::Unsupported(w)) if w.contains("xindy")),
            "{:?}",
            reqs.by_idx.get("xin.idx")
        );
        assert!(
            matches!(reqs.by_idx.get("bad.idx"), Some(IndexRequest::Unsupported(w)) if w.contains("../evil.ist")),
            "{:?}",
            reqs.by_idx.get("bad.idx")
        );
        assert_eq!(
            reqs.by_idx.get("lit.idx"),
            Some(&IndexRequest::MakeIndex {
                style: None,
                flags: vec!["-g".into()],
            })
        );
        assert!(!reqs.by_idx.contains_key("skip.idx"));

        // Existing log-parsed requests must not be overwritten by source fallback.
        let mut from_log = IndexRequests::default();
        from_log.by_idx.insert(
            "main.idx".into(),
            IndexRequest::MakeIndex {
                style: Some("from_log.ist".into()),
                flags: vec!["-c".into()],
            },
        );
        super::imakeidx_requests_from_sources(&stripped, "main", &mut from_log);
        assert_eq!(
            from_log.by_idx.get("main.idx"),
            Some(&IndexRequest::MakeIndex {
                style: Some("from_log.ist".into()),
                flags: vec!["-c".into()],
            })
        );
        assert!(from_log.by_idx.contains_key("aut.idx"));
    }

    /// R25P-02: CTAN `index` package `\newindex`/`\renewindex` parsing,
    /// `has_makeindex_entries`, safety validation, and secondary index build +
    /// author shadowing + warm stale cleanup.
    #[test]
    fn custom_index_package_parsing_and_makeindex_entries() {
        let src = concat!(
            "% \\newindex{commented}{cdx}{cnd}{Commented}\n",
            "\\newindex{aut}{adx}{and}{Author Index}\n",
            "\\newindex[thepage]{sub}{.sdx}{.snd}{Subjects}\n",
            "\\renewindex*{top}{tdx}{tnd}{Topics}\n",
            "\\newindex[General]{idx}\n",
            "\\newindex{bad1}{../adx}{and}{Bad Raw}\n",
            "\\newindex{bad2}{bdx}{../bnd}{Bad Out}\n",
            "\\newindex{same}{xdx}{xdx}{Same Ext}\n",
            "\\newindex{def}{idx}{ind}{Default}\n",
        );
        let pairs = super::custom_index_extensions_from_sources(&[super::strip_tex_comments(src)]);
        assert_eq!(pairs.get("adx").map(String::as_str), Some("and"));
        assert_eq!(pairs.get("sdx").map(String::as_str), Some("snd"));
        assert_eq!(pairs.get("tdx").map(String::as_str), Some("tnd"));
        assert_eq!(pairs.len(), 3, "{pairs:?}");

        assert!(super::has_makeindex_entries(b"\\indexentry{Euler}{1}\n"));
        assert!(super::has_makeindex_entries(b"\\indexentry {Euler}{1}\n"));
        assert!(!super::has_makeindex_entries(b"\\indexentry[per]{Euler}{1}\n"));
        assert!(!super::has_makeindex_entries(b"\\begin{theindex}\n\\item Euler, 1\n\\end{theindex}\n"));

        // Active TeX source collector follows `\input`, handles cycles, and stays inside `work`.
        let (base, root, mut session) = test_session("r25p02-custom-idx");
        let outside = base.join("outside.tex");
        std::fs::write(&outside, "\\newindex{ext}{edx}{end}{Outside}\n").unwrap();
        std::fs::write(
            root.join("main.tex"),
            "\\input{sub}\n\\input{../outside}\n",
        )
        .unwrap();
        std::fs::write(
            root.join("sub.tex"),
            "\\input{main}\n\\newindex{aut}{adx}{and}{Author Index}\n",
        )
        .unwrap();
        session.snapshot().unwrap();
        let sources = session.collect_active_tex_sources();
        let collected_pairs = super::custom_index_extensions_from_sources(&sources);
        assert_eq!(collected_pairs.get("adx").map(String::as_str), Some("and"));
        assert!(!collected_pairs.contains_key("edx"));

        // End-to-end `build_indices` with `makeindex` builds `main.and`, caches it,
        // lets author-provided `main.and` win, and cleans up stale `main.and`.
        if std::process::Command::new("makeindex")
            .arg("-q")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok()
        {
            std::fs::write(
                session.build.join("main.adx"),
                "\\indexentry {Euler}{1}\n",
            )
            .unwrap();
            assert!(session.build_indices("No file main.and.\n").unwrap());
            let and_text = std::fs::read_to_string(session.build.join("main.and")).unwrap();
            assert!(and_text.contains("Euler"), "{and_text}");
            assert!(!root.join("main.and").exists());
            // Cache hit on pass 2.
            assert!(!session.build_indices("").unwrap());

            // Warm edit dropping `main.adx` removes stale `build/main.and`.
            session.warm = Some(session.engine());
            session.snapshot().unwrap();
            assert!(!session.build.join("main.adx").exists());
            assert!(session.build.join("main.and").is_file());
            assert!(session.build_indices("").unwrap());
            assert!(!session.build.join("main.and").exists());

            // Fallback pairing without `\newindex` when log requests `No file main.and.`.
            std::fs::write(root.join("main.tex"), "\\documentclass{article}\n").unwrap();
            session.warm = Some(session.engine());
            session.snapshot().unwrap();
            std::fs::write(
                session.build.join("main.adx"),
                "\\indexentry {Gauss}{2}\n",
            )
            .unwrap();
            assert!(session.build_indices("No file main.and.\n").unwrap());
            assert!(std::fs::read_to_string(session.build.join("main.and"))
                .unwrap()
                .contains("Gauss"));

            // Author-provided `main.and` wins and deletes `build/main.and`.
            std::fs::write(
                root.join("main.and"),
                "\\begin{theindex}\\item Author, 9\\end{theindex}\n",
            )
            .unwrap();
            session.warm = Some(session.engine());
            session.snapshot().unwrap();
            assert!(!session.build.join("main.and").exists());
            std::fs::write(
                session.build.join("main.adx"),
                "\\indexentry {Gauss}{2}\n",
            )
            .unwrap();
            assert!(!session.build_indices("").unwrap());
            assert!(!session.build.join("main.and").exists());
        }

        let _ = std::fs::remove_dir_all(&base);
    }

    /// R25P-04: `glossaries-extra` `[record]` (`bib2gls` `\glsxtr@resource`)
    /// parsing and warning with zero `.glo` files, suppressed once `.glstex` exists.
    #[test]
    fn unserved_glossaries_detects_bib2gls_glsxtr_resource_without_glo() {
        let aux = concat!(
            "\\relax \n",
            "\\providecommand*{\\glsxtr@resource}[2]{}\n",
            "\\glsxtr@resource{src={entries}}{main}\n",
            "\\glsxtr@resource{src={symbols},sort=en}{syms.glstex}\n",
            "\\glsxtr@resource{src={entries}}{main}\n",
            "\\glsxtr@resource{src={bad}}{../escape}\n",
            "\\glsxtr@resource{src={bad}}{has space}\n",
        );
        assert_eq!(
            super::parse_glsxtr_resources_aux(aux.as_bytes()),
            vec!["main.glstex", "syms.glstex"]
        );

        let (base, _root, session) = test_session("r25p04-bib2gls");
        std::fs::create_dir_all(&session.build).unwrap();
        std::fs::create_dir_all(session.main_dir()).unwrap();

        // Zero `.glo` files exist; only `main.aux` with `\glsxtr@resource`.
        std::fs::write(session.build.join("main.aux"), aux).unwrap();
        let log = concat!(
            "Package glossaries-extra Warning: No file `main.glstex' on input line 3.\n",
            "Package glossaries-extra Warning: No file `./syms.glstex' on input line 4.\n",
        );
        let warning = super::unserved_glossaries(&session.build, &session.main_dir(), log)
            .expect("bib2gls warning");
        assert_eq!(
            warning,
            "The preview does not build glossaries or nomenclature (main.glstex, syms.glstex); these sections stay empty until a full build has written these files"
        );

        // Supplying `main.glstex` and `syms.glstex` in `main_dir` suppresses all warnings.
        std::fs::write(session.main_dir().join("main.glstex"), "% generated\n").unwrap();
        std::fs::write(session.main_dir().join("syms.glstex"), "% generated\n").unwrap();
        assert_eq!(
            super::unserved_glossaries(&session.build, &session.main_dir(), log),
            None
        );

        let _ = std::fs::remove_dir_all(&base);
    }
}
