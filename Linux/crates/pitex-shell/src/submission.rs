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

/// TeX-aware, idempotent comment stripper — mirrors `SubmissionBundle.stripComments`.
/// A comment line goes with its break; a trailing comment keeps its `%`, so
/// the line still joins the next. Magic `% !TeX` lines at the top stay.
/// Printed text (`language_core::TexCommentScan`) is never cut.
pub fn strip_comments(source: &str) -> String {
    if has_unclassifiable_comment_syntax(source) {
        return source.to_string();
    }
    strip_comments_with_declarations(source, &[])
}

/// What may make a `%` print where `strip_comments` sees a comment: a short
/// verbatim character (shortvrb, fancyvrb, listings), a command or environment
/// that reads verbatim text (minted, newverbs, a `v` argument, `\endverbatim`
/// in a definition), and a new catcode for `%` (R12M-06). The same list as
/// `SubmissionBundle.swift`.
const PRINTED_PERCENT: &str = concat!(
    r"\\(?:(?:Make|Delete|Define|Undefine)ShortVerb|lst(?:Make|Delete)ShortInline|newmint(?:inline)?|(?:new|renew|provide)verbcommand|end(?:verbatim|Verbatim|alltt)|VerbatimEnvironment|dospecials|@sanitize)(?:[^a-zA-Z@]|$)",
    r#"|\\catcode\s*(?:`\\?%|37(?:[^0-9]|$)|"25(?:[^0-9A-F]|$)|'45(?:[^0-7]|$))|\\@makeother\s*\{?\s*\\%"#,
    r"|\\(?:New|Renew|Provide|Declare)(?:DocumentCommand|DocumentEnvironment|(?:Total)?TCBox)\s*(?:\[[^\]]*\]\s*)?\{?\s*\\?[^\s{}\[\\]+\s*\}?\s*\{(?:[^{}v]|\{(?:[^{}]|\{[^{}]*\})*\})*v",
);

/// Whether `source` has a `PRINTED_PERCENT` command outside inert spans, so
/// that a `%` after it cannot be safely classified as a comment.
fn has_unclassifiable_comment_syntax(source: &str) -> bool {
    let pattern = regex::Regex::new(PRINTED_PERCENT).unwrap();
    // Most sources name none of these at all.
    pattern.is_match(source) && pattern.is_match(&language_core::blank_inert(source))
}

/// Whether some source in `layout` may print a `%` this code would take for a
/// comment, in its own text or in another file's. Then only TeX can tell which
/// `%` starts a comment, and every source must ship as written. A copy of a
/// style TeX's own tree has says nothing about the paper: the styles of that
/// tree change catcodes for their own use, as the `.bbl` of a REVTeX paper and
/// each label of a Matplotlib `.pgf` figure do.
/// shortcut: a personal style also installed under TEXMFHOME counts as TeX's.
fn may_print_percent(layout: &Layout, path_env: &str) -> bool {
    layout.members.iter().any(|(name, target)| {
        let rel = Path::new(name);
        if layout.listings.contains(name)
            || has_extension(rel, &["bib", "bst", "pgf", "pdf_tex"])
            || has_extension(rel, TOOL_OUTPUT_EXTENSIONS)
            || has_extension(rel, &FIGURE_EXTENSIONS)
        {
            return false;
        }
        read_file(target).is_ok_and(|bytes| has_unclassifiable_comment_syntax(&String::from_utf8_lossy(&bytes)))
            && !(has_extension(rel, &["sty", "cls"])
                && rel.file_name().and_then(|n| n.to_str()).is_some_and(|name| {
                    kpsewhich_finds(&std::env::temp_dir(), name, path_env) == Some(true)
                }))
    })
}

/// `strip_comments` for a source of a paper that prints no other `%`
/// (`may_print_percent`), with the verbatim environments its files declare.
fn strip_comments_with_declarations(source: &str, decl_lines: &[String]) -> String {
    let mut scan = language_core::TexCommentScan::default();
    for decl in decl_lines {
        let _ = scan.comment_start(decl);
    }
    let mut out = String::with_capacity(source.len());
    let mut at_top = true;
    for (start, content_end, end) in tex_domain::line_end::lines_with_breaks(source) {
        let line = &source[start..content_end];
        let in_verbatim = scan.in_verbatim();
        match scan.comment_start(line) {
            Some(at) if line[..at].trim_matches([' ', '\t']).is_empty() => {
                if at_top && !in_verbatim && is_magic_comment(line) {
                    out.push_str(&source[start..end]);
                }
            }
            Some(at) => {
                out.push_str(&line[..=at]);
                out.push_str(&source[content_end..end]);
                at_top = false;
            }
            None => {
                out.push_str(&source[start..end]);
                if in_verbatim || !line.trim_matches([' ', '\t']).is_empty() {
                    at_top = false;
                }
            }
        }
    }
    out
}

/// Collects lines declaring custom verbatim environments across `.tex`, `.sty`,
/// and `.cls` members of `layout` so comment stripping and inert-span checks in
/// included files recognize environments declared in the preamble or local styles.
fn collect_verbatim_declarations(layout: &Layout) -> Vec<String> {
    const DECL_CMDS: &[&str] = &[
        "\\lstnewenvironment",
        "\\DefineVerbatimEnvironment",
        "\\RecustomVerbatimEnvironment",
        "\\newtcblisting",
        "\\DeclareTCBListing",
        "\\newminted",
    ];
    let mut decls = Vec::new();
    for (name, target) in &layout.members {
        if !has_extension(Path::new(name), &["tex", "sty", "cls"]) {
            continue;
        }
        let Ok(bytes) = read_file(target) else { continue };
        let Ok(text) = std::str::from_utf8(&bytes) else { continue };
        for line in text.lines() {
            if DECL_CMDS.iter().any(|cmd| line.contains(cmd)) {
                decls.push(line.to_string());
            }
        }
    }
    decls
}

/// Whether `text` contains a TeX inclusion directive inside a printed (verbatim
/// or inline-literal) span, where `latexpand` would wrongly expand it.
fn has_inclusion_in_printed_span(text: &str, decl_lines: &[String]) -> bool {
    let directive = regex::Regex::new(
        r"\\(?:input|include|subfile|InputIfFileExists|IfFileExists|(?:sub)?(?:import|includefrom|inputfrom))\b",
    )
    .unwrap();
    in_inert_span(text, decl_lines, &directive, false)
}

/// Whether `pattern` matches in a span of `text` that TeX does not run: a
/// printed (verbatim or inline-literal) span, and a comment when `comments`
/// is set. `latexpand` expands commands there too.
fn in_inert_span(text: &str, decl_lines: &[String], pattern: &regex::Regex, comments: bool) -> bool {
    let (combined, offset) = if decl_lines.is_empty() {
        (std::borrow::Cow::Borrowed(text), 0usize)
    } else {
        let mut prefix = decl_lines.join("\n");
        prefix.push('\n');
        let len = prefix.len();
        prefix.push_str(text);
        (std::borrow::Cow::Owned(prefix), len)
    };
    language_core::inert_ranges(&combined).into_iter().any(|range| {
        if range.end <= offset {
            return false;
        }
        let start = range.start.max(offset);
        let span = &combined[start..range.end];
        (comments || !span.starts_with('%')) && pattern.is_match(span)
    })
}

/// Whether `bytes` is a traditional BibTeX `.bbl` (`\begin{thebibliography}`)
/// safe for `latexpand --expand-bbl`, as opposed to a Biber/biblatex `.bbl`.
fn is_bibtex_bbl(bytes: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return false;
    };
    !text.contains("ver@biblatex.sty")
        && !text.contains("\\refsection")
        && text.contains("\\begin{thebibliography}")
}

/// Whether `text` loads the `biblatex` package (outside comments/verbatim).
fn loads_biblatex(text: &str) -> bool {
    let active = language_core::blank_inert(text);
    let re = regex::Regex::new(
        r"\\(?:usepackage|RequirePackage)(?:\s*\[[^\]]*\])?\s*\{[^}]*\bbiblatex\b[^}]*\}",
    )
    .unwrap();
    re.is_match(&active)
}

/// `% !TeX …`, spaces allowed around the `%`.
fn is_magic_comment(line: &str) -> bool {
    line.trim_start_matches([' ', '\t'])
        .strip_prefix('%')
        .map(|rest| rest.trim_start_matches([' ', '\t']))
        .and_then(|rest| rest.get(..4))
        .is_some_and(|word| word.eq_ignore_ascii_case("!tex"))
}

/// The bytes of `path`, read only if it is a regular file.
fn read_file(path: &Path) -> std::io::Result<Vec<u8>> {
    let mut data = Vec::new();
    crate::model::open_regular_file(path)?.read_to_end(&mut data)?;
    Ok(data)
}

/// The folder the live preview's build of `main` writes to:
/// `.pitex-live/<rel-dir>/<stem>`. Both paths are canonical.
fn live_directory(root: &Path, main: &Path) -> PathBuf {
    let rel = main.strip_prefix(root).unwrap_or(Path::new(main.file_name().unwrap_or_default()));
    root.join(".pitex-live").join(rel.with_extension(""))
}

/// The bytes of the newest `<stem>.bbl` next to `main` or in
/// `.pitex-live/<rel-dir>/<stem>/<stem>.bbl` that is not older than any of
/// the TeX `sources` or a `.bib`/`.bst` in `files`, whose citations and
/// entries it holds. A source of any type counts: a macro in a local package
/// can change what is cited.
/// When every candidate is, the newest ships as it is if the last build
/// kept it corrected by hand, and is rebuilt otherwise: its references would
/// silently replace the edited ones, and latexmk keeps it when only the
/// `.bib`'s time changed. The project's own `.bbl` is never written.
pub fn bbl_bytes(
    main: &Path,
    root: &Path,
    sources: &[PathBuf],
    files: &[PathBuf],
    path_env: &str,
) -> Result<Option<Vec<u8>>, ExportError> {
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
    let mut candidates = vec![main_dir.join(&name), live_directory(&root_canon, &main_canon).join(&name)];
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
    let read = |p: &Path| read_file(p).map(Some).map_err(|e| ExportError::Failed(format!("{}: {e}", p.display())));
    let Some(newest) = candidates.into_iter().next() else { return Ok(None) };
    let fresh = modified(&newest) >= newest_input;
    if can_ship_bbl(&newest, newest_input, fresh) {
        return read(&newest);
    }
    match rebuild_bbl(&newest, main_dir, newest_tex, path_env) {
        Some(bytes) => Ok(Some(bytes)),
        None => Err(ExportError::StaleBibliography(name)),
    }
}

/// A newer, hand-edited BBL may still be current after a prose-only build.
/// Biber records the requested keys in the BCF, even when a later edit
/// makes the BBL itself newer than every source.
fn can_ship_bbl(bbl: &Path, newest_input: Option<SystemTime>, fresh: bool) -> bool {
    let modified = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
    let aux_path = bbl.with_extension("aux");
    let bcf_path = bbl.with_extension("bcf");
    let aux = read_file(&aux_path).ok().and_then(|bytes| String::from_utf8(bytes).ok());
    let biber = bcf_path.exists() || aux.as_ref().is_some_and(|s| s.contains("\\abx@aux@cite"));
    if fresh && !biber {
        return true;
    }
    if !fresh {
        let (Some(edited), Some(written)) = (modified(bbl), modified(&bbl.with_extension("blg"))) else {
            return false;
        };
        if edited <= written || modified(&aux_path) < newest_input {
            return false;
        }
    }
    let Some(aux) = aux.filter(|s| s.contains("\\@abspage@last")).and_then(|s| whole_aux(bbl, &s)) else { return false };
    let Ok(entries) = read_file(bbl) else { return false };
    if biber {
        let Some(bcf) = read_file(&bcf_path).ok().and_then(|bytes| String::from_utf8(bytes).ok()) else { return false };
        return biber_citations_match(&bcf, &aux, &String::from_utf8_lossy(&entries));
    }
    let entries = String::from_utf8_lossy(&entries);
    let citation = regex::Regex::new(r"\\citation\{([^}]*)\}").unwrap();
    let cited = citation.captures_iter(&aux).all(|found| {
        found[1]
            .split(',')
            .map(str::trim)
            .filter(|key| !key.is_empty() && *key != "*")
            .all(|key| entries.contains(&format!("{{{key}}}")))
    });
    cited
}

/// Biber scopes keys by refsection. A wildcard needs the full database,
/// so let Biber resolve it in the private export directory.
fn biber_citations_match(bcf: &str, aux: &str, entries: &str) -> bool {
    if !bcf.trim_end().ends_with("</bcf:controlfile>") {
        return false;
    }
    let mut available = HashSet::new();
    let mut section = None;
    for line in entries.lines().map(str::trim) {
        if let Some(number) = line.strip_prefix("\\refsection{").and_then(|s| s.strip_suffix('}')) {
            section = Some(number);
        } else if line.starts_with("\\endrefsection") {
            section = None;
        } else if let Some(key) = line.strip_prefix("\\entry{").and_then(|s| s.split_once('}')) {
            if let Some(number) = section {
                available.insert((number, key.0));
            }
        }
    }
    let cite = regex::Regex::new(r"\\abx@aux@cite\{(\d+)\}\{([^}]+)\}").unwrap();
    for found in cite.captures_iter(aux) {
        if !available.contains(&(&found[1], &found[2])) {
            return false;
        }
    }
    let sections = regex::Regex::new(r#"(?s)<bcf:section\s+number="(\d+)"[^>]*>(.*?)</bcf:section>"#).unwrap();
    let keys = regex::Regex::new(r"<bcf:citekey\b[^>]*>([^<]+)</bcf:citekey>").unwrap();
    let mut requested = HashSet::new();
    let mut checked = 0;
    for group in sections.captures_iter(bcf) {
        let number = group.get(1).unwrap().as_str();
        for found in keys.captures_iter(group.get(2).unwrap().as_str()) {
            let key = found.get(1).unwrap().as_str().trim();
            if key == "*" { return false; }
            requested.insert((number, key));
            checked += 1;
        }
    }
    checked > 0 && checked == bcf.matches("<bcf:citekey").count() && requested == available
}

/// The `.aux` beside `bbl` with each chapter's `.aux` in place of its
/// `\@input` line. The chapters' names are relative to the output directory.
fn whole_aux(bbl: &Path, aux: &str) -> Option<String> {
    let mut flat = String::new();
    for line in aux.lines() {
        match line.strip_prefix("\\@input{").and_then(|rest| rest.strip_suffix('}')) {
            Some(chapter) => flat.push_str(&String::from_utf8(read_file(&bbl.with_file_name(chapter)).ok()?).ok()?),
            None => flat.push_str(line),
        }
        flat.push('\n');
    }
    Some(flat)
}

/// Reruns the program that wrote `bbl` (its `.blg` names it) on the last
/// build's output beside it, in a private directory, and returns what it
/// wrote. `None` when the program is neither plain BibTeX nor Biber, whose
/// options are unknown, when the last build did not finish or predates
/// `newest_tex`, whose citations it then may lack, or when the run fails.
fn rebuild_bbl(bbl: &Path, main_dir: &Path, newest_tex: Option<SystemTime>, path_env: &str) -> Option<Vec<u8>> {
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
            // The .bib names are relative to the main file's directory, where BibTeX runs.
            std::fs::write(job.with_extension(input), whole_aux(bbl, &aux)?).ok()?;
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
        std::fs::read(job.with_extension("bbl")).ok()
    })();
    let _ = std::fs::remove_dir_all(&stage);
    result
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

/// What BibTeX, makeindex and makeglossaries write for TeX to read: a bundle
/// typeset without those programs needs it (R12M-05).
const TOOL_OUTPUT_EXTENSIONS: &[&str] = &["bbl", "ind", "gls", "acr", "nls"];

fn has_extension(path: &Path, extensions: &[&str]) -> bool {
    path.extension()
        .is_some_and(|e| extensions.iter().any(|ext| e.eq_ignore_ascii_case(ext)))
}

/// The archive that flattening and assembly share: each member's name,
/// relative to the directory inside the project that holds `main` and every
/// shipped file, with the canonical file whose bytes it holds.
#[derive(Debug, Clone)]
pub struct Layout {
    main_name: String,
    members: Vec<(String, PathBuf)>,
    /// Members the build prints as written: shipped as their exact bytes.
    listings: HashSet<String>,
    /// `.tex` members flattening cannot inline: shipped, comment-stripped,
    /// beside the flattened `main`.
    unflattened: HashSet<String>,
    /// A `%` may be printed text (`may_print_percent`): no comment is
    /// stripped, and every source ships as written.
    as_written: bool,
    /// Figures that resolve outside the project, which the bundle leaves out.
    pub external_figures: Vec<String>,
}

/// Lays out `inputs` for `main` in `root`. A file keeps the name the build
/// reads it by and holds the bytes of the file that name resolves to; the
/// name and the file must both lie in `root`. What a live build left in its
/// own folder is named beside `main`, where a plain TeX run reads it. A nested
/// manuscript's `../plot.pdf` widens the archive base to their common ancestor
/// inside `root`. Fails when `main` is gone or outside `root`, when a file to
/// ship is gone, or when an input resolves outside `root`: the bundle would lack it.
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
    let live = live_directory(&root_canon, &main_canon);
    let sources: HashSet<&PathBuf> = inputs.sources.iter().collect();
    let mut shipped: Vec<(PathBuf, PathBuf)> = Vec::new();
    let mut external_figures = Vec::new();
    for file in &inputs.files {
        let target = std::fs::canonicalize(file)
            .map(standardize)
            .map_err(|e| failed(file, e))?;
        if file.starts_with(&root_canon) && target.starts_with(&root_canon) {
            shipped.push((file.strip_prefix(&live).map_or_else(|_| file.clone(), |rest| main_dir.join(rest)), target));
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

    let mut base = main_dir.clone();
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
    let mut listings = HashSet::new();
    let mut unflattened = HashSet::new();
    for (file, target) in shipped {
        if let Some(name) = name_of(&file) {
            if inputs.listings.contains(&file) {
                listings.insert(name.clone());
            }
            if inputs.unflattened.contains(&file) {
                unflattened.insert(name.clone());
            }
            members.entry(name).or_insert(target);
        }
    }
    Ok(Layout {
        main_name,
        members: members.into_iter().collect(),
        listings,
        unflattened,
        as_written: false,
        external_figures,
    })
}

/// Runs `latexpand --keep-comments [--expand-bbl <bbl>] <main>` inside a
/// private staging directory that holds the `.tex` members of `layout` under
/// their archive names, with `TEXINPUTS=.` so external files cannot be read.
/// Returns `None` when confinement cannot be guaranteed, `latexpand` is
/// unavailable, a `%` may be printed text, or the paper would still need one
/// of the other `.tex` files, by its text or by its name.
pub fn flatten(layout: &Layout, bbl: Option<&[u8]>, path_env: &str) -> Option<String> {
    if layout.as_written {
        return None;
    }
    let main_rel = Path::new(&layout.main_name);
    let main_rel_dir = main_rel.parent().unwrap_or(Path::new(""));
    // The other bibliographies the paper reads, without their `.bbl`.
    let other_bbls: Vec<PathBuf> = layout
        .members
        .iter()
        .map(|(name, _)| Path::new(name))
        .filter(|rel| has_extension(rel, &["bbl"]))
        .map(|rel| rel.with_extension(""))
        .filter(|stem| *stem != main_rel.with_extension(""))
        .collect();
    let decl_lines = collect_verbatim_declarations(layout);
    let mut staged_tex: Vec<(&str, Vec<u8>)> = Vec::new();
    let mut uses_biblatex = false;
    for (name, target) in &layout.members {
        let rel = Path::new(name);
        if !has_extension(rel, &["tex"]) {
            continue;
        }
        // chapterbib reads a chapter's own `.bbl` by the name of the file
        // `\include` runs, and a flattened paper runs none.
        if other_bbls.contains(&rel.with_extension("")) {
            return None;
        }
        let bytes = read_file(target).ok()?;
        let text = std::str::from_utf8(&bytes).ok()?;
        if !includes_stay_within_base(text, main_rel_dir, rel.parent().unwrap_or(Path::new(""))) {
            return None;
        }
        // latexpand expands every `\include`, so `\includeonly` would no
        // longer choose which ones run.
        if language_core::blank_inert(text).contains("\\includeonly") {
            return None;
        }
        // latexpand expands `\input`/`\include` even inside verbatim blocks.
        if has_inclusion_in_printed_span(text, &decl_lines) {
            return None;
        }
        if loads_biblatex(text) {
            uses_biblatex = true;
        }
        staged_tex.push((name, bytes));
    }
    // multibib counts the entries of the main bibliography in `\bibliography`
    // itself. A `.bbl` with a `%` inside a line (an address: BibTeX may put it
    // on the line after its `\href`) is not stripped with the flattened text
    // either (R12M-06).
    let percent_in_line = regex::Regex::new(r"(?m)^[ \t]*(?:[^\\%\s]|\\.)(?:[^\\%\r\n]|\\.)*%[ \t]*\S").unwrap();
    let mut bbl = bbl.filter(|bytes| {
        other_bbls.is_empty()
            && !uses_biblatex
            && is_bibtex_bbl(bytes)
            && !percent_in_line.is_match(&String::from_utf8_lossy(bytes))
    });
    let bibliography = regex::Regex::new(r"\\(?:bibliography|bibselect)\{").unwrap();
    for (name, bytes) in &mut staged_tex {
        // latexpand inlines the `.bbl` at a commented-out `\bibliography`
        // too: the staged copy drops its comments, as the bundle does. One
        // in a printed span stays, so the `.bbl` then ships beside `main`.
        if bbl.is_some() && in_inert_span(std::str::from_utf8(bytes).ok()?, &decl_lines, &bibliography, true) {
            *bytes = strip_comments_with_declarations(std::str::from_utf8(bytes).ok()?, &decl_lines).into_bytes();
            if in_inert_span(std::str::from_utf8(bytes).ok()?, &decl_lines, &bibliography, true) {
                bbl = None;
            }
        }
        // TeX ends every file it inputs with an end of line, an empty file too.
        if *name != layout.main_name && !matches!(bytes.last(), Some(b'\n' | b'\r')) {
            bytes.push(b'\n');
        }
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
        let staged_bbl = match bbl {
            Some(bytes) => {
                let bbl_path = stage.join("__pitex_staged.bbl");
                std::fs::write(&bbl_path, bytes).ok()?;
                Some(bbl_path)
            }
            None => None,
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
/// and `bbl` as `main`'s `.bbl`. A listing the build prints keeps its exact
/// bytes, whatever its suffix, and so does every source when a `%` may be
/// printed text. Fails when `main` has no entry.
pub fn bundle_entries(
    layout: &Layout,
    flattened: Option<&str>,
    bbl: Option<&[u8]>,
) -> Result<Vec<(String, Member)>, ExportError> {
    let decl_lines = collect_verbatim_declarations(layout);
    let mut map: BTreeMap<String, Member> = BTreeMap::new();
    if let Some(flat) = flattened {
        map.insert(
            layout.main_name.clone(),
            Member::Bytes(strip_comments_with_declarations(flat, &decl_lines).into_bytes()),
        );
    }
    for (name, target) in &layout.members {
        let is_tex = has_extension(Path::new(name), &["tex"]) && !layout.listings.contains(name) && !layout.as_written;
        if flattened.is_some() && is_tex && !layout.unflattened.contains(name) {
            continue;
        }
        let member = if is_tex && !decl_lines.is_empty() {
            let bytes = read_file(target)
                .map_err(|e| ExportError::Failed(format!("{name}: {e}")))?;
            let text = String::from_utf8(bytes)
                .map_err(|_| ExportError::Failed(format!("{name}: not UTF-8 text")))?;
            Member::Bytes(strip_comments_with_declarations(&text, &decl_lines).into_bytes())
        } else if is_tex {
            Member::Tex(target.clone())
        } else {
            Member::File(target.clone())
        };
        map.insert(name.clone(), member);
    }
    if let Some(bbl) = bbl {
        let name = Path::new(&layout.main_name)
            .with_extension("bbl")
            .to_string_lossy()
            .replace('\\', "/");
        map.insert(name, Member::Bytes(bbl.to_vec()));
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
    kpsewhich_finds(directory, name, path_env).unwrap_or_else(|| !name.contains('/'))
}

/// Whether TeX run in `directory` finds `name`; `None` without `kpsewhich`.
fn kpsewhich_finds(directory: &Path, name: &str, path_env: &str) -> Option<bool> {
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
    let output = cmd.output().ok()?;
    Some(output.status.success() && output.stdout.iter().any(|b| !b.is_ascii_whitespace()))
}

/// What the last build's recorder read beyond the files the sources name.
struct RecorderInputs {
    files: Vec<PathBuf>,
    /// A source changed after that build, so the list may be out of date.
    stale: bool,
    /// A later build wrote the PDF but not this recorder (a recipe without
    /// one), so building again cannot refresh it.
    orphaned: bool,
    /// A bibliography, index or glossary that build read and that is not here:
    /// an SSH live build does not fetch every output.
    absent: Vec<String>,
}

/// Reads the newest `<stem>.fls` recorder file from the last build (next to
/// `main` or under `.pitex-live/`) and returns project input files it read
/// that `existing_files` does not yet include, excluding build outputs,
/// auxiliary artifacts and the paper's own `.bbl`, which `bbl_bytes` picks.
fn fls_extra_inputs(
    main: &Path,
    root: &Path,
    sources: &[PathBuf],
    existing_files: &[PathBuf],
) -> RecorderInputs {
    let none = || RecorderInputs { files: Vec::new(), stale: false, orphaned: false, absent: Vec::new() };
    const BUILD_ARTIFACT_EXTS: &[&str] = &[
        "aux", "log", "out", "toc", "lof", "lot", "fls", "fdb_latexmk", "bcf", "blg",
        "synctex", "gz", "nav", "snm", "vrb", "idx", "ilg", "glo", "glg", "acn",
        "alg", "ist", "xdv", "dvi", "xml",
    ];
    let root_canon = std::fs::canonicalize(root)
        .map(standardize)
        .unwrap_or_else(|_| standardize(root.to_path_buf()));
    let main_canon = std::fs::canonicalize(main)
        .map(standardize)
        .unwrap_or_else(|_| standardize(main.to_path_buf()));
    let (Some(stem), Some(main_dir)) = (main_canon.file_stem(), main_canon.parent()) else {
        return none();
    };
    let name = format!("{}.fls", stem.to_string_lossy());
    let live = live_directory(&root_canon, &main_canon);
    let mut candidates = vec![main_dir.join(&name), live.join(&name)];
    candidates.retain(|p| {
        p.is_file()
            && std::fs::canonicalize(p)
                .map(standardize)
                .is_ok_and(|c| c.starts_with(&root_canon))
    });
    let modified = |p: &PathBuf| std::fs::metadata(p).and_then(|m| m.modified()).ok();
    candidates.sort_by_key(|p| std::cmp::Reverse(modified(p)));
    let newest_tex = sources.iter().filter_map(modified).max();
    let Some(fls_path) = candidates.into_iter().next() else {
        return none();
    };
    let stale = newest_tex.is_some_and(|t| modified(&fls_path).is_none_or(|m| m < t));
    let orphaned = stale
        && modified(&fls_path.with_extension("pdf"))
            .is_some_and(|pdf| newest_tex.is_some_and(|t| pdf >= t));
    let Ok(bytes) = read_file(&fls_path) else {
        return none();
    };
    let text = String::from_utf8_lossy(&bytes);
    let mut recorded_pwd = None;
    let mut raw_inputs = Vec::new();
    let mut raw_outputs = Vec::new();
    for line in text.lines() {
        if let Some(dir) = line.strip_prefix("PWD ") {
            let trimmed = dir.trim();
            if !trimmed.is_empty() {
                recorded_pwd = Some(trimmed);
            }
        } else if let Some(path) = line.strip_prefix("OUTPUT ") {
            let trimmed = path.trim();
            if !trimmed.is_empty() {
                raw_outputs.push(trimmed);
            }
        } else if let Some(path) = line.strip_prefix("INPUT ") {
            let trimmed = path.trim();
            if !trimmed.is_empty() {
                raw_inputs.push(trimmed);
            }
        }
    }
    let pwd = recorded_pwd.map_or_else(|| main_dir.to_path_buf(), PathBuf::from);
    // A build on an SSH device records the device's folders. The path that
    // names `main` there gives the device's project root, which maps onto
    // this one as SyncTeX maps it.
    let recorded = |raw: &str| match recorded_pwd {
        Some(dir) if Path::new(raw).is_relative() && !raw.starts_with('/') => {
            crate::synctex::normalize_recorded(&format!("{dir}/{raw}"))
        }
        _ => crate::synctex::normalize_recorded(raw),
    };
    let device_root = main_canon.strip_prefix(&root_canon).ok().and_then(|rel| {
        let suffix = format!("/{}", rel.to_string_lossy().replace('\\', "/"));
        raw_inputs.iter().find_map(|raw| Some(format!("{}/", recorded(raw).strip_suffix(&suffix)?)))
    });
    let resolve = |raw: &str| {
        let p = Path::new(raw);
        let joined = if p.is_absolute() { p.to_path_buf() } else { pwd.join(p) };
        match std::fs::canonicalize(&joined).map(standardize) {
            Ok(canon) if canon.starts_with(&root_canon) => Some(canon),
            _ => {
                let tail = recorded(raw).strip_prefix(device_root.as_deref()?)?.to_string();
                std::fs::canonicalize(root_canon.join(tail)).map(standardize).ok()
            }
        }
    };
    let outputs: HashSet<PathBuf> = raw_outputs.into_iter().filter_map(&resolve).collect();
    let existing: HashSet<PathBuf> = existing_files
        .iter()
        .filter_map(|p| std::fs::canonicalize(p).map(standardize).ok())
        .collect();
    let live_root = root_canon.join(".pitex-live");
    let git_root = root_canon.join(".git");
    let own_bbl = Path::new(&name).with_extension("bbl");
    let own_bbls = [main_dir.join(&own_bbl), live.join(&own_bbl)];
    let mut seen = HashSet::new();
    let mut extras = Vec::new();
    let mut absent = Vec::new();
    for raw in raw_inputs {
        let Some(canon) = resolve(raw) else {
            let file = Path::new(raw).file_name().unwrap_or_default();
            let label = file.to_string_lossy().into_owned();
            if has_extension(Path::new(raw), TOOL_OUTPUT_EXTENSIONS) && *file != *own_bbl && !absent.contains(&label) {
                absent.push(label);
            }
            continue;
        };
        if !canon.is_file()
            || !canon.starts_with(&root_canon)
            || (canon.starts_with(&live_root) && !canon.starts_with(&live))
            || own_bbls.contains(&canon)
            || canon.starts_with(&git_root)
            || outputs.contains(&canon)
            || existing.contains(&canon)
            || has_extension(&canon, BUILD_ARTIFACT_EXTS)
            || !seen.insert(canon.clone())
        {
            continue;
        }
        extras.push(canon);
    }
    // A second bibliography (multibib, chapterbib) holds the old entries once a
    // `.bib` or `.bst` changed after both BibTeX and that build ran. A latexmk
    // that needed no TeX run writes only its `.fdb_latexmk`.
    let newest_bib = existing_files.iter().filter(|p| has_extension(p, &["bib", "bst"])).filter_map(modified).max();
    let outdated = newest_bib > modified(&fls_path).max(modified(&fls_path.with_extension("fdb_latexmk")))
        && extras.iter().any(|p| has_extension(p, &["bbl"]) && newest_bib > modified(p));
    RecorderInputs { files: extras, stale: stale || outdated, orphaned, absent }
}

/// Full submission bundle export for `main` in `root` to `destination`.
/// Fails before writing when an input the sources read cannot ship.
pub fn export(root: &Path, main: &Path, destination: &Path) -> Result<ExportReport, ExportError> {
    let mut resolver = TeXProjectResolver::new();
    let mut inputs = resolver.submission_inputs(main);
    let recorded = fls_extra_inputs(main, root, &inputs.sources, &inputs.files);
    // Only the recorder knows an input built from a macro (`\input{\dir/x}`).
    // One older than the sources may name a file the paper no longer reads,
    // or miss one it now reads, so the bundle would be wrong either way.
    if recorded.stale && !recorded.files.is_empty() {
        let root_canon = std::fs::canonicalize(root).map(standardize).unwrap_or_else(|_| root.to_path_buf());
        let names: Vec<String> = recorded
            .files
            .iter()
            .map(|p| p.strip_prefix(&root_canon).unwrap_or(p).display().to_string())
            .collect();
        // R9W-17: a recipe that writes no recorder can never refresh it.
        let next = if recorded.orphaned {
            "The current build recipe does not update its recorder: Clean the build files, then export again"
        } else {
            "Build the project, then export again"
        };
        return Err(ExportError::Failed(format!(
            "the last build read {}, which the sources do not name, and a source changed since. {next}",
            names.join(", ")
        )));
    }
    for path in recorded.files {
        if has_extension(&path, &["tex"]) {
            inputs.unflattened.push(path.clone());
        }
        inputs.files.push(path);
    }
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
    let mut layout = layout(root, main, &inputs)?;
    layout.as_written = may_print_percent(&layout, &path_env);
    let bbl = bbl_bytes(main, root, &inputs.sources, &inputs.files, &path_env)?;
    let flattened = flatten(&layout, bbl.as_deref(), &path_env);
    let entries = bundle_entries(&layout, flattened.as_deref(), bbl.as_deref())?;
    write_zip(destination, &entries).map_err(|e| ExportError::Failed(e.to_string()))?;
    let mut missing_figures = inputs.missing_figures;
    missing_figures.extend(layout.external_figures);
    if !recorded.stale {
        missing_figures.extend(recorded.absent);
    }
    Ok(ExportReport {
        files: entries.len(),
        latexpand: flattened.is_some(),
        missing_figures,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let dir = std::env::temp_dir().join(format!(
                "pitex-sub-unit-{tag}-{}-{nanos}",
                std::process::id()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// R6-25: custom and built-in verbatim environments, inline literals
    /// (`\doi`, `\mint`), cross-file custom verbatim declarations, and
    /// unclassifiable catcode changes never lose printed `%` text.
    #[test]
    fn r6_25_strip_comments_preserves_custom_and_builtin_verbatim_and_inline_literals() {
        let src = concat!(
            "\\lstnewenvironment{matlab}{}{}\n",
            "\\begin{matlab}\n",
            "% normalise the rows\n",
            "r = mod(k, 3); % remainder\n",
            "\\end{matlab}\n",
            "\\begin{alltt}\n",
            "rate = 50% of total\n",
            "\\end{alltt}\n",
            "\\begin{filecontents*}{gen.txt}\n",
            "url = {http://x.org/a%20b}\n",
            "\\end{filecontents*}\n",
            "\\newminted{python}{}\n",
            "\\begin{pythoncode}\n",
            "x = 10 % 3\n",
            "\\end{pythoncode}\n",
            "\\begin{tcblisting}{}\n",
            "y = 100% done\n",
            "\\end{tcblisting}\n",
            "\\doi{10.1002/x%3Cy} tail % note\n",
            "\\mint{py}|a % b| tail % note\n",
        );
        let stripped = strip_comments(src);
        assert!(stripped.contains("% normalise the rows\n"), "{stripped}");
        assert!(stripped.contains("r = mod(k, 3); % remainder\n"), "{stripped}");
        assert!(stripped.contains("rate = 50% of total\n"), "{stripped}");
        assert!(stripped.contains("url = {http://x.org/a%20b}\n"), "{stripped}");
        assert!(stripped.contains("x = 10 % 3\n"), "{stripped}");
        assert!(stripped.contains("y = 100% done\n"), "{stripped}");
        assert!(stripped.contains("\\doi{10.1002/x%3Cy} tail %\n"), "{stripped}");
        assert!(stripped.contains("\\mint{py}|a % b| tail %\n"), "{stripped}");

        // Cross-file declaration in a local `.sty` protects an included `.tex`.
        let dir = TempDir::new("r6-25-crossfile");
        let main = dir.0.join("main.tex");
        let chap = dir.0.join("chap.tex");
        let sty = dir.0.join("local.sty");
        std::fs::write(&sty, "\\lstnewenvironment{mycode}{}{}\n").unwrap();
        std::fs::write(&main, "\\documentclass{article}\n\\usepackage{local}\n\\input{chap}\n").unwrap();
        std::fs::write(&chap, "\\begin{mycode}\n% keep me\n\\end{mycode}\n% drop me\n").unwrap();
        let inputs = SubmissionInputs {
            sources: vec![main.clone(), chap.clone()],
            files: vec![main.clone(), chap.clone(), sty.clone()],
            listings: Vec::new(),
            unflattened: Vec::new(),
            missing_inputs: Vec::new(),
            missing_figures: Vec::new(),
            unreadable_sources: Vec::new(),
        };
        let lay = layout(&dir.0, &main, &inputs).unwrap();
        let entries = bundle_entries(&lay, None, None).unwrap();
        let chap_entry = entries.iter().find(|(n, _)| n == "chap.tex").unwrap();
        let chap_text = String::from_utf8(chap_entry.1.read().unwrap()).unwrap();
        assert!(chap_text.contains("% keep me\n"), "{chap_text}");
        assert!(!chap_text.contains("% drop me"), "{chap_text}");

        // Unclassifiable catcode change ships unstripped.
        let catcode_src = "\\catcode`\\%=12\n50% literal\n";
        assert_eq!(strip_comments(catcode_src), catcode_src);
    }

    /// R6B-10, R6B-11, R6B-12: bracket inside listing options, multiline URL,
    /// and `\path%abc%` with `%` delimiter are preserved intact.
    #[test]
    fn r6b_10_11_12_strip_comments_handles_bracket_options_multiline_url_and_path_percent() {
        assert_eq!(
            strip_comments("\\lstinline[morekeywords={a]b}]|b% TODO: stuff| % real\n"),
            "\\lstinline[morekeywords={a]b}]|b% TODO: stuff| %\n"
        );
        assert_eq!(
            strip_comments("\\url{https://example.org/\nabc%20def} % real\n"),
            "\\url{https://example.org/\nabc%20def} %\n"
        );
        assert_eq!(
            strip_comments("\\path%abc% % real\n"),
            "\\path%abc% %\n"
        );
    }

    /// R6-26: flattening is skipped when an inclusion directive appears inside
    /// a verbatim block or inline literal, so `latexpand` cannot expand it.
    #[test]
    fn r6_26_flatten_skips_when_verbatim_contains_input() {
        let dir = TempDir::new("r6-26");
        let main = dir.0.join("main.tex");
        let chap = dir.0.join("chapter.tex");
        std::fs::write(&chap, "CHAPTERBODY\n").unwrap();
        std::fs::write(
            &main,
            "\\documentclass{article}\n\\begin{document}\n\\begin{verbatim}\nTo add a chapter write \\input{chapter}\n\\end{verbatim}\nReal: \\input{chapter}\n\\end{document}\n",
        )
        .unwrap();
        let inputs = SubmissionInputs {
            sources: vec![main.clone(), chap.clone()],
            files: vec![main.clone(), chap.clone()],
            listings: Vec::new(),
            unflattened: Vec::new(),
            missing_inputs: Vec::new(),
            missing_figures: Vec::new(),
            unreadable_sources: Vec::new(),
        };
        let lay = layout(&dir.0, &main, &inputs).unwrap();
        let path_env = std::env::var("PATH").unwrap_or_default();
        assert!(
            flatten(&lay, None, &path_env).is_none(),
            "flatten must return None when \\input lies inside verbatim"
        );

        // An inline literal with \input also blocks flattening.
        assert!(has_inclusion_in_printed_span("See \\verb|\\input{chapter}|.\n", &[]));
        // A plain comment with \input does not block flattening.
        assert!(!has_inclusion_in_printed_span("% \\input{chapter}\nReal: \\input{chapter}\n", &[]));
    }

    #[test]
    fn biber_requires_the_requested_section_and_rebuilds_wildcards() {
        let entries = "\\refsection{0}\n\\entry{a}{book}{}\n\\endrefsection\n";
        let aux = "\\abx@aux@cite{0}{a}\n";
        for (section, key, keep) in [(0, "a", true), (0, "b", false), (1, "a", false), (0, "*", false)] {
            let bcf = format!(
                "<bcf:controlfile><bcf:section number=\"{section}\"><bcf:citekey order=\"1\">{key}</bcf:citekey></bcf:section></bcf:controlfile>"
            );
            assert_eq!(biber_citations_match(&bcf, aux, entries), keep, "{section}/{key}");
            let obsolete = entries.replace("\\endrefsection", "\\entry{removed}{book}{}\n\\endrefsection");
            assert!(!biber_citations_match(&bcf, aux, &obsolete));
        }
    }

    /// R6-27: Biber/biblatex `.bbl` files are never passed to
    /// `latexpand --expand-bbl`; traditional BibTeX `.bbl` files still are.
    #[test]
    fn r6_27_biblatex_bbl_is_not_expanded_into_preamble() {
        let biber_bbl = b"% $ biblatex auxiliary file $\n\\begingroup\n\\makeatletter\n\\@ifundefined{ver@biblatex.sty}{}{}\n\\refsection{0}\n\\endgroup\n";
        let bibtex_bbl = b"\\begin{thebibliography}{1}\n\\bibitem{a} A.\n\\end{thebibliography}\n";
        assert!(!is_bibtex_bbl(biber_bbl));
        assert!(is_bibtex_bbl(bibtex_bbl));
        assert!(loads_biblatex("\\usepackage[backend=biber]{biblatex}\n"));
        assert!(!loads_biblatex("% \\usepackage{biblatex}\n\\usepackage{natbib}\n"));

        let dir = TempDir::new("r6-27");
        let main = dir.0.join("main.tex");
        let bbl = dir.0.join("main.bbl");
        let bib = dir.0.join("refs.bib");
        std::fs::write(
            &main,
            "\\documentclass{article}\n\\usepackage[backend=biber]{biblatex}\n\\bibliography{refs}\n\\begin{document}\nHi \\cite{a}.\n\\printbibliography\n\\end{document}\n",
        )
        .unwrap();
        std::fs::write(&bib, "@article{a, title={A}}\n").unwrap();
        std::fs::write(&bbl, biber_bbl).unwrap();
        let inputs = SubmissionInputs {
            sources: vec![main.clone()],
            files: vec![main.clone(), bib.clone()],
            listings: Vec::new(),
            unflattened: Vec::new(),
            missing_inputs: Vec::new(),
            missing_figures: Vec::new(),
            unreadable_sources: Vec::new(),
        };
        let lay = layout(&dir.0, &main, &inputs).unwrap();
        let path_env = std::env::var("PATH").unwrap_or_default();
        if let Some(flat) = flatten(&lay, Some(&biber_bbl[..]), &path_env) {
            assert!(
                !flat.contains("\\refsection{0}"),
                "Biber .bbl must not be pasted into main.tex:\n{flat}"
            );
            assert!(flat.contains("\\bibliography{refs}"), "{flat}");
        }
    }

    /// R12M-06: a copy of a style TeX's own tree has (algorithm2e, revtex)
    /// changes catcodes for its own use and keeps no comment in the bundle.
    #[cfg(unix)]
    #[test]
    fn a_copy_of_a_public_style_does_not_stop_comment_stripping() {
        let dir = TempDir::new("public-style");
        let main = dir.0.join("main.tex");
        std::fs::write(&main, "\\documentclass{article}\\usepackage{public}\n").unwrap();
        let style = dir.0.join("public.sty");
        std::fs::write(&style, "\\def\\x{\\let\\do\\@makeother\\dospecials}\n").unwrap();
        let tool = dir.0.join("bin/kpsewhich");
        std::fs::create_dir_all(tool.parent().unwrap()).unwrap();
        let script = "#!/bin/sh\nfor name; do :; done\n[ \"$name\" = public.sty ] && echo /texmf/public.sty\n";
        crate::write_test_executable(&tool, script, 0o755);
        let inputs = SubmissionInputs { sources: vec![main.clone()], files: vec![main.clone(), style], ..Default::default() };
        let lay = layout(&dir.0, &main, &inputs).unwrap();
        assert!(!may_print_percent(&lay, &tool.parent().unwrap().to_string_lossy()));
        assert!(may_print_percent(&lay, "/nonexistent"), "a style TeX does not know may be the paper's own");
    }

    /// R6-29: fresh `.fls` recorder files supply project inputs read by
    /// commands the static resolver does not know, while excluding build
    /// outputs and auxiliary artifacts.
    #[test]
    fn r6_29_fls_extra_inputs_collects_unknown_readers_and_excludes_outputs() {
        let dir = TempDir::new("r6-29");
        let main = dir.0.join("main.tex");
        let terms = dir.0.join("terms.tex");
        let data = dir.0.join("data.csv");
        let aux = dir.0.join("main.aux");
        let pdf = dir.0.join("main.pdf");
        let fls = dir.0.join("main.fls");
        std::fs::write(&main, "\\documentclass{article}\n\\begin{document}Hi\\end{document}\n").unwrap();
        std::fs::write(&terms, "\\newglossaryentry{x}{name=x,description=x}\n").unwrap();
        std::fs::write(&data, "a,b\n1,2\n").unwrap();
        std::fs::write(&aux, "\\relax\n").unwrap();
        std::fs::write(&pdf, "%PDF-1.4\n").unwrap();
        std::fs::write(
            &fls,
            format!(
                "PWD {}\nINPUT ./main.tex\nINPUT ./terms.tex\nINPUT ./data.csv\nINPUT ./main.aux\nINPUT ./main.pdf\nOUTPUT main.aux\nOUTPUT main.pdf\n",
                dir.0.display()
            ),
        )
        .unwrap();

        let extras = fls_extra_inputs(&main, &dir.0, &[main.clone()], &[main.clone()]).files;
        let names: Vec<String> = extras
            .iter()
            .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
            .collect();
        assert!(names.contains(&"terms.tex".to_string()), "{names:?}");
        assert!(names.contains(&"data.csv".to_string()), "{names:?}");
        assert!(!names.contains(&"main.aux".to_string()), "{names:?}");
        assert!(!names.contains(&"main.pdf".to_string()), "{names:?}");
    }
}
