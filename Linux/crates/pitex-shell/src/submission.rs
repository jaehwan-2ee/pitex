//! Port of `SubmissionBundle.swift` — Export Submission Bundle: TeX-aware
//! comment stripping, optional `latexpand` flattening, bundle entry assembly,
//! and deflate+CRC32 zip writer (Linux + Windows).

use crate::model::{standardize, SubmissionInputs, TeXProjectResolver};
use flate2::write::DeflateEncoder;
use flate2::{Compression, Crc};
use std::collections::{BTreeMap, HashSet};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::SystemTime;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportReport {
    pub files: usize,
    pub latexpand: bool,
    pub missing_figures: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExportError {
    /// The named `.bbl` is older than its sources and could not be rebuilt.
    StaleBibliography(String),
    Failed(String),
}

const VERBATIM_ENVS: [&str; 7] = [
    "verbatim",
    "verbatim*",
    "Verbatim",
    "Verbatim*",
    "lstlisting",
    "minted",
    "comment",
];

/// TeX-aware, idempotent comment stripper — mirrors `SubmissionBundle.stripComments`.
pub fn strip_comments(source: &str) -> String {
    let bytes = source.as_bytes();
    let n = bytes.len();
    let mut out = Vec::with_capacity(n);

    let mut i = 0usize;
    let mut at_top = true;
    let mut verbatim_end: Option<Vec<u8>> = None;

    fn match_env_command(bytes: &[u8], pos: usize, keyword: &[u8]) -> Option<(String, usize)> {
        let n = bytes.len();
        if pos >= n || bytes[pos] != b'\\' {
            return None;
        }
        let mut p = pos + 1;
        if p + keyword.len() > n || &bytes[p..p + keyword.len()] != keyword {
            return None;
        }
        p += keyword.len();
        while p < n && matches!(bytes[p], b' ' | b'\t') {
            p += 1;
        }
        if p >= n || bytes[p] != b'{' {
            return None;
        }
        p += 1;
        let name_start = p;
        while p < n && !matches!(bytes[p], b'}' | b'\n' | b'\r') {
            p += 1;
        }
        if p >= n || bytes[p] != b'}' {
            return None;
        }
        let name = String::from_utf8_lossy(&bytes[name_start..p]).into_owned();
        Some((name, p + 1))
    }

    fn is_magic_comment(line: &[u8]) -> bool {
        let mut p = 0;
        while p < line.len() && matches!(line[p], b' ' | b'\t') {
            p += 1;
        }
        if p >= line.len() || line[p] != b'%' {
            return false;
        }
        p += 1;
        while p < line.len() && matches!(line[p], b' ' | b'\t') {
            p += 1;
        }
        line.get(p..p + 4).is_some_and(|s| s.eq_ignore_ascii_case(b"!tex"))
    }

    while i < n {
        let line_start = i;
        let mut content_end = i;
        while content_end < n && !matches!(bytes[content_end], b'\n' | b'\r') {
            content_end += 1;
        }
        let mut line_end = content_end;
        if line_end < n && bytes[line_end] == b'\r' {
            line_end += 1;
        }
        if line_end < n && bytes[line_end] == b'\n' {
            line_end += 1;
        }

        if verbatim_end.is_none() && at_top && is_magic_comment(&bytes[line_start..content_end]) {
            out.extend_from_slice(&bytes[line_start..line_end]);
            i = line_end;
            continue;
        }

        let mut p = line_start;
        let mut line_out = Vec::with_capacity(content_end - line_start);
        let mut only_ws = true;
        let mut drop_whole_line = false;

        while p < content_end {
            if let Some(ref target) = verbatim_end {
                if let Some((name, next_pos)) = match_env_command(bytes, p, b"end") {
                    if name.as_bytes() == target.as_slice() {
                        line_out.extend_from_slice(&bytes[p..next_pos]);
                        p = next_pos;
                        verbatim_end = None;
                        only_ws = false;
                        continue;
                    }
                }
                line_out.push(bytes[p]);
                p += 1;
                only_ws = false;
                continue;
            }

            let b = bytes[p];
            if b == b'\\' {
                if let Some((name, next_pos)) = match_env_command(bytes, p, b"begin") {
                    if VERBATIM_ENVS.contains(&name.as_str()) {
                        line_out.extend_from_slice(&bytes[p..next_pos]);
                        p = next_pos;
                        verbatim_end = Some(name.into_bytes());
                        only_ws = false;
                        at_top = false;
                        continue;
                    }
                }
                if bytes.get(p + 1..p + 5) == Some(b"verb") {
                    let mut q = p + 5;
                    if q < content_end && bytes[q] == b'*' {
                        q += 1;
                    }
                    if q < content_end && !bytes[q].is_ascii_alphabetic() {
                        let delim = bytes[q];
                        q += 1;
                        while q < content_end && bytes[q] != delim {
                            q += 1;
                        }
                        if q < content_end {
                            q += 1;
                        }
                        line_out.extend_from_slice(&bytes[p..q]);
                        p = q;
                        only_ws = false;
                        at_top = false;
                        continue;
                    }
                }
                let mut matched_url = false;
                for cmd in [b"url".as_slice(), b"href".as_slice()] {
                    if bytes.get(p + 1..p + 1 + cmd.len()) == Some(cmd) {
                        let mut q = p + 1 + cmd.len();
                        if q < content_end && bytes[q] == b'{' {
                            let mut depth = 0i32;
                            while q < content_end {
                                if bytes[q] == b'\\' && q + 1 < content_end {
                                    q += 2;
                                    continue;
                                }
                                if bytes[q] == b'{' {
                                    depth += 1;
                                } else if bytes[q] == b'}' {
                                    depth -= 1;
                                    if depth == 0 {
                                        q += 1;
                                        break;
                                    }
                                }
                                q += 1;
                            }
                            line_out.extend_from_slice(&bytes[p..q]);
                            p = q;
                            only_ws = false;
                            at_top = false;
                            matched_url = true;
                            break;
                        }
                    }
                }
                if matched_url {
                    continue;
                }
                let mut run_end = p;
                while run_end < content_end && bytes[run_end] == b'\\' {
                    run_end += 1;
                }
                let count = run_end - p;
                line_out.extend_from_slice(&bytes[p..run_end]);
                p = run_end;
                only_ws = false;
                at_top = false;
                if count % 2 == 1 && p < content_end && bytes[p] == b'%' {
                    line_out.push(b'%');
                    p += 1;
                }
                continue;
            }

            if b == b'%' {
                if only_ws {
                    drop_whole_line = true;
                } else {
                    line_out.push(b'%');
                }
                break;
            }

            if !matches!(b, b' ' | b'\t') {
                only_ws = false;
                at_top = false;
            }
            line_out.push(b);
            p += 1;
        }

        if !drop_whole_line {
            out.extend_from_slice(&line_out);
            out.extend_from_slice(&bytes[content_end..line_end]);
        }
        i = line_end;
    }

    String::from_utf8(out).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
}

/// `source` without the bodies of verbatim environments and `\verb`
/// arguments, whose commands TeX prints instead of running.
pub(crate) fn strip_verbatim(source: &str) -> String {
    let mut out = String::with_capacity(source.len());
    let mut rest = source;
    while let Some(at) = rest.find('\\') {
        out.push_str(&rest[..at]);
        let tail = &rest[at..];
        if let Some(env) = VERBATIM_ENVS
            .iter()
            .find(|env| tail.starts_with(&format!("\\begin{{{env}}}")))
        {
            let end = format!("\\end{{{env}}}");
            rest = tail.find(&end).map_or("", |i| &tail[i + end.len()..]);
            continue;
        }
        let verb = tail
            .strip_prefix("\\verb")
            .map(|arg| arg.strip_prefix('*').unwrap_or(arg));
        match verb.and_then(|arg| Some((arg, arg.chars().next()?))) {
            Some((arg, delim)) if !delim.is_ascii_alphabetic() && !delim.is_whitespace() => {
                let body = &arg[delim.len_utf8()..];
                rest = body
                    .find(delim)
                    .map_or("", |i| &body[i + delim.len_utf8()..]);
            }
            _ => {
                out.push('\\');
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// The bytes of `path`, read only if it is a regular file.
fn read_file(path: &Path) -> std::io::Result<Vec<u8>> {
    let mut data = Vec::new();
    crate::model::open_regular_file(path)?.read_to_end(&mut data)?;
    Ok(data)
}

/// Finds the newest `<stem>.bbl` next to `main` or in
/// `.pitex-live/<rel-dir>/<stem>/<stem>.bbl` that is not older than any of
/// the TeX `sources` or a `.bib`/`.bst` in `files`, whose citations and
/// entries it holds. A source of any type counts: a macro in a local package
/// can change what is cited.
/// When every candidate is, rebuilds the newest: its references would
/// silently replace the edited ones, and latexmk keeps it when only the
/// `.bib`'s time changed.
pub fn bbl_path(
    main: &Path,
    root: &Path,
    sources: &[PathBuf],
    files: &[PathBuf],
    path_env: &str,
) -> Result<Option<PathBuf>, ExportError> {
    let canonical = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let main_canon = canonical(main);
    let root_canon = canonical(root);
    let (Some(stem), Some(main_dir)) = (main_canon.file_stem(), main_canon.parent()) else {
        return Ok(None);
    };
    let name = format!("{}.bbl", stem.to_string_lossy());
    let inside_root = |p: &Path| {
        p.is_file() && std::fs::canonicalize(p).ok().is_some_and(|c| c.starts_with(&root_canon))
    };
    let mut live = root_canon.join(".pitex-live");
    if let Ok(rel_dir) = main_dir.strip_prefix(&root_canon) {
        if !rel_dir.as_os_str().is_empty() {
            live = live.join(rel_dir);
        }
    }
    let mut candidates = vec![main_dir.join(&name), live.join(stem).join(&name)];
    candidates.retain(|p| inside_root(p));
    let modified = |p: &PathBuf| std::fs::metadata(p).and_then(|m| m.modified()).ok();
    candidates.sort_by_key(|p| std::cmp::Reverse(modified(p)));
    let newest_tex = sources.iter().filter_map(modified).max();
    let newest_bib = files
        .iter()
        .filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("bib") || e.eq_ignore_ascii_case("bst")))
        .filter_map(modified)
        .max();
    let newest_input = newest_tex.max(newest_bib);
    if let Some(fresh) = candidates.iter().find(|p| modified(p) >= newest_input) {
        return Ok(Some(fresh.clone()));
    }
    let Some(newest) = candidates.into_iter().next() else { return Ok(None) };
    match rebuild_bbl(&newest, main_dir, newest_tex, path_env) {
        Some(()) => Ok(Some(newest)),
        None => Err(ExportError::StaleBibliography(name)),
    }
}

/// Reruns the program that wrote `bbl` (its `.blg` names it) on the last
/// build's output beside it. Works in a private directory and replaces `bbl`
/// only on success, since a failing BibTeX leaves a partial file. `None` when
/// the program is neither plain BibTeX nor Biber, whose options are unknown,
/// when the last build did not finish or predates `newest_tex`, whose
/// citations it then may lack, or when the run fails.
fn rebuild_bbl(bbl: &Path, main_dir: &Path, newest_tex: Option<SystemTime>, path_env: &str) -> Option<()> {
    let log = String::from_utf8_lossy(&read_file(&bbl.with_extension("blg")).ok()?).into_owned();
    let (tool, input) = match log.lines().next()? {
        line if line.starts_with("This is BibTeX,") => ("bibtex", "aux"),
        line if line.contains("This is Biber") => ("biber", "bcf"),
        _ => return None,
    };
    let aux = String::from_utf8(read_file(&bbl.with_extension("aux")).ok()?).ok()?;
    if !aux.contains("\\@abspage@last") {
        return None; // the run stopped early, so citations may be missing
    }
    if std::fs::metadata(bbl.with_extension(input)).and_then(|m| m.modified()).ok() < newest_tex {
        return None;
    }
    let stage = create_private_stage_dir().ok()?;
    let result = (|| {
        let job = stage.join("main");
        if tool == "bibtex" {
            // The chapters' .aux names are relative to the output directory,
            // the .bib names to the main file's, where BibTeX runs.
            let mut flat = String::new();
            for line in aux.lines() {
                match line
                    .strip_prefix("\\@input{")
                    .and_then(|rest| rest.strip_suffix('}'))
                {
                    Some(chapter) => flat.push_str(
                        &String::from_utf8(read_file(&bbl.with_file_name(chapter)).ok()?).ok()?,
                    ),
                    None => flat.push_str(line),
                }
                flat.push('\n');
            }
            std::fs::write(job.with_extension(input), flat).ok()?;
        } else {
            std::fs::write(
                job.with_extension(input),
                read_file(&bbl.with_extension(input)).ok()?,
            )
            .ok()?;
        }
        let mut cmd = Command::new(tool);
        cmd.arg(&job)
            .current_dir(main_dir)
            .env("PATH", path_env)
            .env("openout_any", "a") // BibTeX refuses absolute outputs otherwise
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        if !cmd.status().ok()?.success() {
            return None;
        }
        let bytes = std::fs::read(job.with_extension("bbl")).ok()?;
        document_session_core::AtomicDocumentStore::replace_bytes(&bytes, bbl).ok()
    })();
    let _ = std::fs::remove_dir_all(&stage);
    result.map(|_| ())
}

/// Whether an inclusion directive left in `text` names one of `sources`
/// (lowercased file names). Matching by file name alone errs towards true,
/// which only costs the flattening.
fn includes_any(text: &str, sources: &HashSet<String>) -> bool {
    let directive = regex::Regex::new(
        r"\\(?:(?:sub)?(?:import|includefrom|inputfrom)\*?\s*\{[^}]*\}|(?:input|include|subfile|InputIfFileExists|IfFileExists)\b)\s*(?:\{([^}]*)\}|([^\s{}%\\]+))",
    )
    .unwrap();
    let stripped = strip_comments(text);
    let found = directive.captures_iter(&stripped).any(|found| {
        let target = found.get(1).or(found.get(2)).map_or("", |m| m.as_str()).trim();
        let name = target.rsplit('/').next().unwrap_or(target).to_lowercase();
        sources.contains(&format!("{name}.tex")) || sources.contains(&name)
    });
    found
}

/// Returns true when every TeX file-inclusion directive in `text` (ignoring
/// comments) resolves statically within `base_dir` from `main_rel_dir` (the
/// `latexpand` working directory) and `file_rel_dir`, and is one `latexpand`
/// expands like TeX.
fn includes_stay_within_base(text: &str, main_rel_dir: &Path, file_rel_dir: &Path) -> bool {
    let stripped = strip_comments(text);
    let bytes = stripped.as_bytes();
    let len = bytes.len();
    let mut i = 0;

    let read_braced = |start: usize| -> Option<(String, usize)> {
        let mut p = start;
        while p < len && bytes[p].is_ascii_whitespace() {
            p += 1;
        }
        if p >= len || bytes[p] != b'{' {
            return None;
        }
        p += 1;
        let begin = p;
        let mut depth = 1usize;
        while p < len && depth > 0 {
            match bytes[p] {
                b'\\' => p += 2,
                b'{' => {
                    depth += 1;
                    p += 1;
                }
                b'}' => {
                    depth -= 1;
                    if depth == 0 {
                        return Some((stripped[begin..p].trim().to_string(), p + 1));
                    }
                    p += 1;
                }
                _ => p += 1,
            }
        }
        None
    };

    let main_depth: isize = main_rel_dir
        .components()
        .filter(|c| matches!(c, std::path::Component::Normal(_)))
        .count() as isize;
    let file_depth: isize = file_rel_dir
        .components()
        .filter(|c| matches!(c, std::path::Component::Normal(_)))
        .count() as isize;

    let is_safe_target = |raw: &str, start_depth: isize| -> bool {
        let target = raw.trim();
        if target.is_empty() {
            return true;
        }
        if target.starts_with('/')
            || target.starts_with('\\')
            || target.contains('\\')
            || target.contains('#')
            || target.contains('"')
            || target.as_bytes().get(1) == Some(&b':')
        {
            return false;
        }
        let mut depth = start_depth;
        for part in target.split('/') {
            match part {
                "" | "." => {}
                ".." => {
                    depth -= 1;
                    if depth < 0 {
                        return false;
                    }
                }
                _ => depth += 1,
            }
        }
        true
    };

    while i < len {
        if bytes[i] != b'\\' {
            i += 1;
            continue;
        }
        let start = i + 1;
        let mut end = start;
        while end < len && bytes[end].is_ascii_alphabetic() {
            end += 1;
        }
        if end == start {
            i = (start + 1).min(len);
            continue;
        }
        let cmd = &stripped[start..end];
        let mut p = end;
        if p < len && bytes[p] == b'*' {
            p += 1;
        }
        match cmd {
            "input" => {
                if let Some((arg, next)) = read_braced(p) {
                    if !is_safe_target(&arg, main_depth) {
                        return false;
                    }
                    i = next;
                } else {
                    // TeX primitive `\input filename` (whitespace-delimited).
                    while p < len && (bytes[p] == b' ' || bytes[p] == b'\t') {
                        p += 1;
                    }
                    let begin = p;
                    while p < len && !bytes[p].is_ascii_whitespace() && bytes[p] != b'%' {
                        p += 1;
                    }
                    if p > begin && !is_safe_target(&stripped[begin..p], main_depth) {
                        return false;
                    }
                    i = p;
                }
            }
            "include" | "InputIfFileExists" | "IfFileExists" => {
                if let Some((arg, next)) = read_braced(p) {
                    if !is_safe_target(&arg, main_depth) {
                        return false;
                    }
                    i = next;
                } else {
                    i = end;
                }
            }
            "subfile" => {
                if let Some((arg, next)) = read_braced(p) {
                    if !is_safe_target(&arg, main_depth.min(file_depth)) {
                        return false;
                    }
                    i = next;
                } else {
                    i = end;
                }
            }
            // latexpand searches only the import path, not the directories
            // the import package falls back to.
            "import" | "includefrom" | "inputfrom" | "subimport" | "subincludefrom" | "subinputfrom" => return false,
            _ => i = end,
        }
    }
    true
}

fn create_private_stage_dir() -> std::io::Result<PathBuf> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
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
        let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
        let candidate = base.join(format!("pitex-flatten-{pid}-{nanos:x}-{seq}"));
        match builder.create(&candidate) {
            Ok(()) => return Ok(candidate),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "could not create staging directory",
    ))
}

const FIGURE_EXTENSIONS: [&str; 6] = ["pdf", "png", "jpg", "jpeg", "eps", "svg"];

fn has_extension(path: &Path, extensions: &[&str]) -> bool {
    path.extension()
        .is_some_and(|e| extensions.iter().any(|ext| e.eq_ignore_ascii_case(ext)))
}

/// The archive that flattening and assembly share: each member's name,
/// relative to the directory inside the project that holds `main` and every
/// shipped file, with the canonical file whose bytes it holds.
#[derive(Debug, Clone)]
pub struct Layout {
    root: PathBuf,
    main_name: String,
    members: Vec<(String, PathBuf)>,
    /// Figures that resolve outside the project, which the bundle leaves out.
    pub external_figures: Vec<String>,
}

/// Lays out `inputs` for `main` in `root`. A file keeps the name the build
/// reads it by and holds the bytes of the file that name resolves to; the
/// name and the file must both lie in `root`. A nested manuscript's
/// `../plot.pdf` widens the archive base to their common ancestor inside
/// `root`. Fails when `main` is gone or outside `root`, when a file to ship
/// is gone, or when an input resolves outside `root`: the bundle would lack it.
pub fn layout(root: &Path, main: &Path, inputs: &SubmissionInputs) -> Result<Layout, ExportError> {
    let failed =
        |path: &Path, e: std::io::Error| ExportError::Failed(format!("{}: {e}", path.display()));
    let outside = |path: &Path| {
        ExportError::Failed(format!("{} is outside {}", path.display(), root.display()))
    };
    let root_canon = standardize(root.to_path_buf());
    let main_canon = std::fs::canonicalize(main)
        .map(standardize)
        .map_err(|e| failed(main, e))?;
    if !main_canon.starts_with(&root_canon) {
        return Err(outside(main));
    }
    let main_dir = main_canon.parent().unwrap_or(&root_canon).to_path_buf();
    let sources: HashSet<&PathBuf> = inputs.sources.iter().collect();
    let mut shipped: Vec<(&PathBuf, PathBuf)> = Vec::new();
    let mut external_figures = Vec::new();
    for file in &inputs.files {
        let target = std::fs::canonicalize(file)
            .map(standardize)
            .map_err(|e| failed(file, e))?;
        if file.starts_with(&root_canon) && target.starts_with(&root_canon) {
            shipped.push((file, target));
        } else if sources.contains(file) {
            return Err(outside(file));
        } else if has_extension(file, &FIGURE_EXTENSIONS) {
            external_figures.push(
                file.strip_prefix(&main_dir)
                    .unwrap_or(file)
                    .to_string_lossy()
                    .replace('\\', "/"),
            );
        }
    }

    let mut base = main_dir;
    for (file, _) in &shipped {
        while !file.starts_with(&base) {
            let Some(parent) = base.parent() else { break };
            if !parent.starts_with(&root_canon) {
                base = root_canon.clone();
                break;
            }
            base = parent.to_path_buf();
        }
    }
    let name_of = |path: &Path| -> Option<String> {
        let text = path
            .strip_prefix(&base)
            .ok()?
            .to_string_lossy()
            .replace('\\', "/");
        (!text.is_empty() && !text.split('/').any(|c| c == "..")).then_some(text)
    };
    let main_name = name_of(&main_canon)
        .ok_or_else(|| ExportError::Failed(format!("{} has no archive entry", main.display())))?;
    let mut members: BTreeMap<String, PathBuf> = BTreeMap::new();
    for (file, target) in shipped {
        if let Some(name) = name_of(file) {
            members.entry(name).or_insert(target);
        }
    }
    Ok(Layout {
        root: root_canon,
        main_name,
        members: members.into_iter().collect(),
        external_figures,
    })
}

/// Runs `latexpand --keep-comments [--expand-bbl <bbl>] <main>` inside a
/// private staging directory that holds the `.tex` members of `layout` under
/// their archive names, with `TEXINPUTS=.` so external files cannot be read.
/// Returns `None` when confinement cannot be guaranteed, `latexpand` is
/// unavailable, or the result would still need one of the other `.tex` files.
pub fn flatten(layout: &Layout, bbl: Option<&Path>, path_env: &str) -> Option<String> {
    let main_rel = Path::new(&layout.main_name);
    let main_rel_dir = main_rel.parent().unwrap_or(Path::new(""));
    let mut staged_tex: Vec<(&str, Vec<u8>)> = Vec::new();
    for (name, target) in &layout.members {
        let rel = Path::new(name);
        if !has_extension(rel, &["tex"]) {
            continue;
        }
        let bytes = read_file(target).ok()?;
        let text = std::str::from_utf8(&bytes).ok()?;
        if !includes_stay_within_base(text, main_rel_dir, rel.parent().unwrap_or(Path::new(""))) {
            return None;
        }
        staged_tex.push((name, bytes));
    }

    let main_name = main_rel.file_name()?.to_string_lossy().into_owned();
    let stage = create_private_stage_dir().ok()?;
    let result = (|| -> Option<String> {
        for (name, bytes) in &staged_tex {
            let target = stage.join(name);
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent).ok()?;
            }
            std::fs::write(&target, bytes).ok()?;
        }
        let staged_bbl = if let Some(bbl) = bbl {
            let bbl_canon = standardize(bbl.to_path_buf());
            if !bbl_canon.starts_with(&layout.root) {
                return None;
            }
            let bytes = read_file(&bbl_canon).ok()?;
            let bbl_path = stage.join("__pitex_staged.bbl");
            std::fs::write(&bbl_path, bytes).ok()?;
            Some(bbl_path)
        } else {
            None
        };

        let cwd = stage.join(main_rel_dir);
        let mut cmd = Command::new("latexpand");
        cmd.arg("--keep-comments");
        if let Some(bbl_path) = &staged_bbl {
            cmd.arg("--expand-bbl").arg(bbl_path);
        }
        cmd.arg("--")
            .arg(&main_name)
            .current_dir(&cwd)
            .env("PATH", path_env)
            .env("TEXINPUTS", ".")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        let output = cmd.output().ok()?;
        if !output.status.success() {
            return None;
        }
        let flattened = String::from_utf8(output.stdout).ok()?;
        let sources: HashSet<String> = staged_tex
            .iter()
            .filter(|(name, _)| *name != layout.main_name)
            .filter_map(|(name, _)| {
                Some(
                    Path::new(name)
                        .file_name()?
                        .to_string_lossy()
                        .to_lowercase(),
                )
            })
            .collect();
        // Styles and `\input` files of other types ship as they are, so the
        // `.tex` files they read must ship too.
        let kept = layout.members.iter().filter(|(name, _)| {
            let rel = Path::new(name);
            !has_extension(rel, &["tex", "bib", "bst"]) && !has_extension(rel, &FIGURE_EXTENSIONS)
        });
        let needs_sources = !sources.is_empty()
            && (includes_any(&flattened, &sources)
                || kept
                    .filter_map(|(_, target)| read_file(target).ok())
                    .any(|bytes| includes_any(&String::from_utf8_lossy(&bytes), &sources)));
        (!needs_sources).then_some(flattened)
    })();
    let _ = std::fs::remove_dir_all(&stage);
    result
}

/// Where an archive member's bytes come from. Files are read one at a time
/// while the archive is written, so an export never holds all of them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Member {
    Bytes(Vec<u8>),
    /// A TeX file, shipped without its comments.
    Tex(PathBuf),
    File(PathBuf),
}

impl Member {
    pub fn read(&self) -> std::io::Result<Vec<u8>> {
        match self {
            Member::Bytes(bytes) => Ok(bytes.clone()),
            // A lossy decode would ship other bytes than the build reads.
            Member::Tex(path) => String::from_utf8(read_file(path)?)
                .map(|text| strip_comments(&text).into_bytes())
                .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidData, "not UTF-8 text")),
            Member::File(path) => read_file(path),
        }
    }
}

/// The archive members of `layout`: the comment-stripped flattened `main`
/// in place of every `.tex` member when there is one, the other members,
/// and `bbl` as `main`'s `.bbl`. Fails when `main` has no entry.
pub fn bundle_entries(
    layout: &Layout,
    flattened: Option<&str>,
    bbl: Option<&Path>,
) -> Result<Vec<(String, Member)>, ExportError> {
    let mut map: BTreeMap<String, Member> = BTreeMap::new();
    if let Some(flat) = flattened {
        map.insert(
            layout.main_name.clone(),
            Member::Bytes(strip_comments(flat).into_bytes()),
        );
    }
    for (name, target) in &layout.members {
        let is_tex = has_extension(Path::new(name), &["tex"]);
        if flattened.is_some() && is_tex {
            continue;
        }
        map.insert(
            name.clone(),
            if is_tex {
                Member::Tex(target.clone())
            } else {
                Member::File(target.clone())
            },
        );
    }
    if let Some(bbl) = bbl {
        let bbl_canon = standardize(bbl.to_path_buf());
        if bbl_canon.starts_with(&layout.root) {
            let name = Path::new(&layout.main_name)
                .with_extension("bbl")
                .to_string_lossy()
                .replace('\\', "/");
            map.insert(name, Member::File(bbl_canon));
        }
    }
    if !map.contains_key(&layout.main_name) {
        return Err(ExportError::Failed(format!(
            "{} has no archive entry",
            layout.main_name
        )));
    }
    Ok(map.into_iter().collect())
}

/// A new empty file with a short unique name in `directory`.
fn create_temporary(directory: &Path) -> std::io::Result<(PathBuf, std::fs::File)> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    for _ in 0..64 {
        let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = directory.join(format!(".pitex-{}-{seq}.zip.tmp", std::process::id()));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(file) => return Ok((path, file)),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "could not create a temporary archive",
    ))
}

/// Writes a standard ZIP archive with DEFLATE compression and CRC-32 checksums
/// (UTF-8 filename flag bit 11 set). Members are read and compressed one at a
/// time into a temporary file beside `destination`, which replaces it only
/// once complete: a failure leaves the previous archive. Like the store's
/// checked replace, an archive the user cannot write is refused, because the
/// rename needs only the folder's permission.
pub fn write_zip(destination: &Path, entries: &[(String, Member)]) -> std::io::Result<()> {
    if destination.exists() && !document_session_core::is_writable(destination) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!("{} could not be saved because access was denied", destination.display()),
        ));
    }
    let directory = destination
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let (temporary, file) = create_temporary(directory)?;
    let written = (|| -> std::io::Result<()> {
        // Keep a private archive private.
        #[cfg(unix)]
        if let Ok(metadata) = std::fs::metadata(destination) {
            file.set_permissions(metadata.permissions())?;
        }
        let mut out = std::io::BufWriter::new(file);
        let mut offset: u64 = 0;
        let mut central: Vec<u8> = Vec::new();

        let overflow =
            || std::io::Error::new(std::io::ErrorKind::InvalidData, "ZIP32 limit exceeded");
        for (name, member) in entries {
            let data = member
                .read()
                .map_err(|e| std::io::Error::new(e.kind(), format!("{name}: {e}")))?;
            let name_bytes = name.as_bytes();
            let name_len = u16::try_from(name_bytes.len()).map_err(|_| overflow())?;
            let uncomp_len = u32::try_from(data.len()).map_err(|_| overflow())?;
            let mut crc = Crc::new();
            crc.update(&data);
            let checksum = crc.sum();

            let mut encoder = DeflateEncoder::new(Vec::new(), Compression::default());
            encoder.write_all(&data)?;
            drop(data);
            let compressed = encoder.finish()?;
            let comp_len = u32::try_from(compressed.len()).map_err(|_| overflow())?;
            let local_offset = u32::try_from(offset).map_err(|_| overflow())?;
            let flags: u16 = 0x0800; // UTF-8 filename encoding
            let method: u16 = 8; // DEFLATE

            // Local file header
            let mut header: Vec<u8> = Vec::with_capacity(30 + name_bytes.len());
            header.extend_from_slice(&0x04034b50u32.to_le_bytes());
            header.extend_from_slice(&20u16.to_le_bytes()); // version needed
            header.extend_from_slice(&flags.to_le_bytes());
            header.extend_from_slice(&method.to_le_bytes());
            header.extend_from_slice(&0u16.to_le_bytes()); // mod time
            header.extend_from_slice(&0u16.to_le_bytes()); // mod date
            header.extend_from_slice(&checksum.to_le_bytes());
            header.extend_from_slice(&comp_len.to_le_bytes());
            header.extend_from_slice(&uncomp_len.to_le_bytes());
            header.extend_from_slice(&name_len.to_le_bytes());
            header.extend_from_slice(&0u16.to_le_bytes()); // extra len
            header.extend_from_slice(name_bytes);
            out.write_all(&header)?;
            out.write_all(&compressed)?;
            offset += (header.len() + compressed.len()) as u64;

            // Central directory header
            central.extend_from_slice(&0x02014b50u32.to_le_bytes());
            central.extend_from_slice(&20u16.to_le_bytes()); // version made by
            central.extend_from_slice(&20u16.to_le_bytes()); // version needed
            central.extend_from_slice(&flags.to_le_bytes());
            central.extend_from_slice(&method.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&checksum.to_le_bytes());
            central.extend_from_slice(&comp_len.to_le_bytes());
            central.extend_from_slice(&uncomp_len.to_le_bytes());
            central.extend_from_slice(&name_len.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes()); // extra len
            central.extend_from_slice(&0u16.to_le_bytes()); // comment len
            central.extend_from_slice(&0u16.to_le_bytes()); // disk start
            central.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
            central.extend_from_slice(&0u32.to_le_bytes()); // external attrs
            central.extend_from_slice(&local_offset.to_le_bytes());
            central.extend_from_slice(name_bytes);
        }

        let cd_offset = u32::try_from(offset).map_err(|_| overflow())?;
        let cd_size = u32::try_from(central.len()).map_err(|_| overflow())?;
        let count = u16::try_from(entries.len()).map_err(|_| overflow())?;
        out.write_all(&central)?;

        // End of central directory record
        let mut end: Vec<u8> = Vec::with_capacity(22);
        end.extend_from_slice(&0x06054b50u32.to_le_bytes());
        end.extend_from_slice(&0u16.to_le_bytes()); // disk number
        end.extend_from_slice(&0u16.to_le_bytes()); // cd start disk
        end.extend_from_slice(&count.to_le_bytes());
        end.extend_from_slice(&count.to_le_bytes());
        end.extend_from_slice(&cd_size.to_le_bytes());
        end.extend_from_slice(&cd_offset.to_le_bytes());
        end.extend_from_slice(&0u16.to_le_bytes()); // comment len
        out.write_all(&end)?;

        let file = out.into_inner().map_err(|e| e.into_error())?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&temporary, destination)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    #[cfg(unix)]
    if written.is_ok() {
        if let Ok(directory) = std::fs::File::open(directory) {
            let _ = directory.sync_all();
        }
    }
    written
}

/// Whether TeX finds `name`, an input no project directory has, in its own
/// tree. Without `kpsewhich` only a bare name can be such a file.
fn supplied_by_tex(directory: &Path, name: &str, path_env: &str) -> bool {
    let mut cmd = Command::new("kpsewhich");
    cmd.args(["-format=tex", name])
        .current_dir(directory)
        .env("PATH", path_env)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    match cmd.output() {
        Ok(output) => {
            output.status.success() && output.stdout.iter().any(|b| !b.is_ascii_whitespace())
        }
        Err(_) => !name.contains('/'),
    }
}

/// Full submission bundle export for `main` in `root` to `destination`.
/// Fails before writing when an input the sources read cannot ship.
pub fn export(root: &Path, main: &Path, destination: &Path) -> Result<ExportReport, ExportError> {
    let mut resolver = TeXProjectResolver::new();
    let inputs = resolver.submission_inputs(main);
    let env = build_core::augmented_environment(&std::collections::HashMap::new());
    let path_env = env
        .get("PATH")
        .cloned()
        .or_else(|| std::env::var("PATH").ok())
        .unwrap_or_default();
    if !inputs.unreadable_sources.is_empty() {
        let names: Vec<String> =
            inputs.unreadable_sources.iter().map(|p| p.display().to_string()).collect();
        return Err(ExportError::Failed(format!(
            "{} cannot be read as UTF-8 text, so the files it reads cannot be collected",
            names.join(", ")
        )));
    }
    let directory = main.parent().unwrap_or(root);
    let missing: Vec<&str> = inputs
        .missing_inputs
        .iter()
        .map(String::as_str)
        .filter(|name| !supplied_by_tex(directory, name, &path_env))
        .collect();
    if !missing.is_empty() {
        return Err(ExportError::Failed(format!(
            "{} cannot be found in the project",
            missing.join(", ")
        )));
    }
    let layout = layout(root, main, &inputs)?;
    let bbl = bbl_path(main, root, &inputs.sources, &inputs.files, &path_env)?;
    let flattened = flatten(&layout, bbl.as_deref(), &path_env);
    let entries = bundle_entries(&layout, flattened.as_deref(), bbl.as_deref())?;
    write_zip(destination, &entries).map_err(|e| ExportError::Failed(e.to_string()))?;
    let mut missing_figures = inputs.missing_figures;
    missing_figures.extend(layout.external_figures);
    Ok(ExportReport {
        files: entries.len(),
        latexpand: flattened.is_some(),
        missing_figures,
    })
}
