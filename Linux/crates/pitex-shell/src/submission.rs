//! Port of `SubmissionBundle.swift` — Export Submission Bundle: TeX-aware
//! comment stripping, optional `latexpand` flattening, bundle entry assembly,
//! and deflate+CRC32 zip writer (Linux + Windows).

use crate::model::{source_text, standardize, SubmissionInputs, TeXProjectResolver};
use flate2::write::DeflateEncoder;
use flate2::{Compression, Crc};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::SystemTime;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportReport {
    pub files: usize,
    pub latexpand: bool,
    /// Figures and other files that are not in the archive, and each
    /// `\cite{key}` the rebuilt bibliography has no entry for.
    pub missing_figures: Vec<String>,
    /// The message that a build would tell which files the names built from
    /// macros in `missing_figures` read, when one can.
    pub build_first: Option<&'static str>,
    /// Text TeX never reads (`without_unread_text`) was left out.
    pub removed_text: bool,
    /// The members that still hold such text.
    pub kept_text: Vec<String>,
    /// The comments left in `.tex` members, and those members: a `%` may be
    /// printed there, or the file is not UTF-8.
    pub kept_comments: usize,
    pub commented_files: Vec<String>,
    /// Inputs the project does not have and the last build did not ask for.
    pub unread_inputs: Vec<String>,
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
    if unclassifiable_comment_syntax(source).is_some() {
        return source.to_string();
    }
    strip_comments_with_declarations(source, &[])
}

/// What may make a `%` print where `strip_comments` sees a comment: a short
/// verbatim character (shortvrb, fancyvrb, listings), a command or environment
/// that reads verbatim text (minted, newverbs, a `v` argument, `\endverbatim`
/// in a definition), and a new catcode for `%` (R12M-06). The same list as
/// `SubmissionBundle.swift`, without `\DeclareUrlCommand`: `TexCommentScan`
/// reads the commands it makes.
const PRINTED_PERCENT: &str = concat!(
    r"\\(?:(?:Make|Delete|Define|Undefine)ShortVerb|lst(?:Make|Delete)ShortInline|newmint(?:inline)?|(?:new|renew|provide)verbcommand|end(?:verbatim|Verbatim|alltt)|VerbatimEnvironment|dospecials|@sanitize)(?:[^a-zA-Z@]|$)",
    r"|\\@makeother\s*\{?\s*\\%",
    r"|\\(?:New|Renew|Provide|Declare)(?:DocumentCommand|DocumentEnvironment|(?:Total)?TCBox)\s*(?:\[[^\]]*\]\s*)?\{?\s*\\?[^\s{}\[\\]+\s*\}?\s*\{(?:[^{}v]|\{(?:[^{}]|\{[^{}]*\})*\})*v",
    r"|\\(?:char_set_catcode|cctab_|catcodetable)",
);

/// TeX integer forms after `\catcode` (decimal, octal `'`, hex `"`, backtick
/// character constant, optional leading `+` signs, or a macro argument).
/// Conservatively returns the first one whose argument may evaluate to 37 (`%`).
fn may_change_percent_catcode(text: &str, raw: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    let raw_bytes = raw.as_bytes();
    let mut i = 0;
    while let Some(rel) = text[i..].find("\\catcode") {
        let command = i + rel;
        let cmd_end = command + "\\catcode".len();
        i = cmd_end;
        if bytes
            .get(cmd_end)
            .is_some_and(|b| b.is_ascii_alphabetic() || *b == b'@')
        {
            continue;
        }
        let mut p = cmd_end;
        loop {
            while p < bytes.len() && bytes[p].is_ascii_whitespace() {
                p += 1;
            }
            if bytes.get(p) == Some(&b'+') {
                p += 1;
            } else {
                break;
            }
        }
        let Some(&first) = bytes.get(p) else {
            return Some(command);
        };
        let continues_number = |end: usize| {
            bytes.get(end).is_some_and(|b| matches!(b, b'\\' | b'%'))
                || raw_bytes.get(end) == Some(&b'%')
        };
        let may_be_percent = match first {
            b'0'..=b'9' => {
                let end = bytes[p..]
                    .iter()
                    .position(|b| !b.is_ascii_digit())
                    .map_or(bytes.len(), |n| p + n);
                continues_number(end)
                    || u64::from_str_radix(&text[p..end], 10).map_or(true, |n| n == 37)
            }
            b'\'' => {
                p += 1;
                let end = bytes[p..]
                    .iter()
                    .position(|b| !matches!(b, b'0'..=b'7'))
                    .map_or(bytes.len(), |n| p + n);
                end == p
                    || continues_number(end)
                    || u64::from_str_radix(&text[p..end], 8).map_or(true, |n| n == 37)
            }
            b'"' => {
                p += 1;
                let end = bytes[p..]
                    .iter()
                    .position(|b| !matches!(b, b'0'..=b'9' | b'A'..=b'F'))
                    .map_or(bytes.len(), |n| p + n);
                end == p
                    || continues_number(end)
                    || u64::from_str_radix(&text[p..end], 16).map_or(true, |n| n == 37)
            }
            b'`' => {
                p += 1;
                if bytes.get(p) == Some(&b'\\') {
                    p += 1;
                }
                match bytes.get(p) {
                    None | Some(b'%' | b'^' | b'\r' | b'\n') => true,
                    // `blank_inert` replaces an unescaped `%...` tail with spaces.
                    Some(b' ') => bytes[p..]
                        .iter()
                        .take_while(|&&b| b != b'\n' && b != b'\r')
                        .all(|&b| b == b' '),
                    _ => false,
                }
            }
            // Non-literal macro argument (e.g. `\catcode\percentCode=12`).
            _ => true,
        };
        if may_be_percent {
            return Some(command);
        }
    }
    None
}

/// The first `PRINTED_PERCENT` command of `source` outside inert spans: a `%`
/// after it cannot be safely classified as a comment.
fn unclassifiable_comment_syntax(source: &str) -> Option<usize> {
    let pattern = regex::Regex::new(PRINTED_PERCENT).unwrap();
    // Most sources name none of these at all.
    if !pattern.is_match(source) && !source.contains("\\catcode") {
        return None;
    }
    let active = language_core::blank_inert(source);
    pattern.find(&active).map(|m| m.start()).into_iter().chain(may_change_percent_catcode(&active, source)).min()
}

/// The sources in `layout` that may print a `%` this code would take for a
/// comment, in their own text or in another file's. Then only TeX can tell which
/// `%` starts a comment, and every source that may run after them must ship as
/// written. A copy of a style TeX's own tree has says nothing about the paper:
/// the styles of that tree change catcodes for their own use, as the `.bbl` of a
/// REVTeX paper and each label of a Matplotlib `.pgf` figure do.
/// shortcut: a personal style also installed under TEXMFHOME counts as TeX's.
fn may_print_percent<'a>(layout: &'a Layout, path_env: &str) -> Vec<&'a str> {
    let prints = |(name, target): &&(String, PathBuf)| {
        let rel = Path::new(name);
        if layout.listings.contains(name)
            || has_extension(rel, &["bib", "bst", "pgf", "pdf_tex"])
            || has_extension(rel, TOOL_OUTPUT_EXTENSIONS)
            || has_extension(rel, &FIGURE_EXTENSIONS)
        {
            return false;
        }
        read_file(target).is_ok_and(|bytes| unclassifiable_comment_syntax(&String::from_utf8_lossy(&bytes)).is_some())
            && !(has_extension(rel, &["sty", "cls"])
                && rel.file_name().and_then(|n| n.to_str()).is_some_and(|name| {
                    kpsewhich_finds(&std::env::temp_dir(), name, path_env) == Some(true)
                }))
    };
    layout.members.iter().filter(prints).map(|(name, _)| name.as_str()).collect()
}

/// One line of a source, as `strip_comments_with_declarations` reads it.
struct ScannedLine<'a> {
    bom: &'a str,
    line: &'a str,
    line_break: &'a str,
    in_verbatim: bool,
    comment: Option<usize>,
    /// The groups open at the line's end when its comment is not text, and the
    /// fewest open on it.
    open: usize,
    lowest: usize,
}

/// Scans `line`, reports each group brace TeX reads before its comment, and
/// returns where that comment starts.
fn scan_groups(scan: &mut language_core::TexCommentScan, line: &str, brace: &mut dyn FnMut(u8)) -> Option<usize> {
    let mut printed = Vec::new();
    let comment = scan.scan_line(line, &mut |span| printed.push(span));
    let code = &line.as_bytes()[..comment.unwrap_or(line.len())];
    let mut printed = printed.into_iter().peekable();
    let mut i = 0;
    while i < code.len() {
        if let Some(span) = printed.next_if(|span| span.start <= i) {
            i = i.max(span.end);
            continue;
        }
        match code[i] {
            b'\\' => i += 1,
            b'{' | b'}' => brace(code[i]),
            _ => {}
        }
        i += 1;
    }
    comment
}

/// Where the text behind the `%` at `line[at]` ends if TeX prints it: at the
/// real comment or the line's end, once it closes groups that nothing else
/// closes. Also returns how many it closes; `stray` such groups are open at `at`.
fn printed_tail(scan: &language_core::TexCommentScan, line: &str, at: usize, stray: usize) -> Option<(usize, usize)> {
    let (mut opened, mut closed) = (0usize, 0usize);
    let mut at = at;
    while stray > 0 {
        let from = at + 1;
        let next = scan_groups(&mut scan.clone(), &line[from..], &mut |brace| match brace {
            b'{' => opened += 1,
            _ if opened > 0 => opened -= 1,
            _ => closed += 1,
        });
        at = next.map_or(line.len(), |next| from + next);
        if opened < closed && closed - opened <= stray {
            return Some((at, closed - opened));
        }
        next?;
    }
    None
}

/// `strip_comments` for a source of a paper that prints no other `%`
/// (`may_print_percent`), with the verbatim environments its files declare.
///
/// A command no list knows may still print a `%`: `\own{80% rule}` cut at the
/// `%` leaves a group open to the end of the source. So a comment stays when,
/// as text, it closes a group that its paragraph opened and nothing else
/// closes. A brace in an ordinary comment does not keep it: the text around it
/// closes its own groups.
/// shortcut: a cut that leaves the braces even goes unseen, as when the text
/// behind the `%` also opens a group for the next line.
fn strip_comments_with_declarations(source: &str, decl_lines: &[String]) -> String {
    let mut scan = language_core::TexCommentScan::default();
    for decl in decl_lines {
        let _ = scan.comment_start(decl);
    }
    let declared = scan.clone();
    let mut lines = Vec::new();
    let mut open = 0usize;
    for (start, content_end, end) in tex_domain::line_end::lines_with_breaks(source) {
        let raw_line = &source[start..content_end];
        let line = if start == 0 { raw_line.strip_prefix('\u{feff}').unwrap_or(raw_line) } else { raw_line };
        let in_verbatim = scan.in_verbatim();
        let mut lowest = open;
        let comment = scan_groups(&mut scan, line, &mut |brace| {
            if brace == b'{' {
                open += 1;
            } else {
                open = open.saturating_sub(1);
                lowest = lowest.min(open);
            }
        });
        lines.push(ScannedLine {
            bom: &raw_line[..raw_line.len() - line.len()],
            line,
            line_break: &source[content_end..end],
            in_verbatim,
            comment,
            open,
            lowest,
        });
    }
    // The groups open after each line that nothing behind it closes.
    let mut never_closed = vec![open; lines.len()];
    for i in (1..lines.len()).rev() {
        never_closed[i - 1] = never_closed[i].min(lines[i].lowest);
    }

    let mut out = String::with_capacity(source.len());
    let mut at_top = true;
    // The groups the kept comments closed, and those open before the paragraph.
    let (mut closed, mut outer) = (0usize, 0usize);
    for (scanned, never_closed) in lines.iter().zip(never_closed) {
        let ScannedLine { bom, line, line_break, in_verbatim, mut comment, open, lowest } = *scanned;
        let blank = line.trim_matches([' ', '\t']).is_empty();
        outer = outer.min(lowest.saturating_sub(closed));
        while let Some(at) = comment {
            let stray = never_closed.min(open - outer).saturating_sub(closed);
            let Some((end, closes)) = printed_tail(&declared, line, at, stray) else { break };
            closed += closes;
            comment = (end < line.len()).then_some(end);
        }
        match comment {
            Some(at) if line[..at].trim_matches([' ', '\t']).is_empty() => {
                if at_top && !in_verbatim && is_magic_comment(line) {
                    out.push_str(bom);
                    out.push_str(line);
                    out.push_str(line_break);
                }
            }
            Some(at) => {
                out.push_str(bom);
                out.push_str(&line[..=at]);
                out.push_str(line_break);
                at_top = false;
            }
            None => {
                out.push_str(bom);
                out.push_str(line);
                out.push_str(line_break);
                if in_verbatim || !blank {
                    at_top = false;
                }
            }
        }
        if blank {
            outer = open.saturating_sub(closed);
        }
    }
    out
}

/// The comments of `text` that say something, as `strip_comments` finds them.
fn comment_count(text: &str, decl_lines: &[String]) -> usize {
    let mut scan = language_core::TexCommentScan::default();
    for decl in decl_lines {
        let _ = scan.comment_start(decl);
    }
    tex_domain::line_end::lines_with_breaks(text)
        .map(|(start, content_end, _)| &text[start..content_end])
        .filter(|line| {
            scan.comment_start(line)
                .is_some_and(|at| !line[at..].trim_matches(['%', ' ', '\t']).is_empty() && !is_magic_comment(line))
        })
        .count()
}

/// The commands that declare a verbatim environment or a command like `\url`.
const VERBATIM_DECLARATIONS: &[&str] = &[
    "\\lstnewenvironment",
    "\\DefineVerbatimEnvironment",
    "\\RecustomVerbatimEnvironment",
    "\\newtcblisting",
    "\\renewtcblisting",
    "\\NewTCBListing",
    "\\RenewTCBListing",
    "\\ProvideTCBListing",
    "\\DeclareTCBListing",
    "\\newminted",
    "\\DeclareUrlCommand",
];

/// Collects the lines with `VERBATIM_DECLARATIONS` across `.tex`, `.sty`,
/// and `.cls` members of `layout` so comment stripping and inert-span checks in
/// included files recognize what the preamble or local styles declare.
fn collect_verbatim_declarations(layout: &Layout) -> Vec<String> {
    let mut decls = Vec::new();
    for (name, target) in &layout.members {
        if !has_extension(Path::new(name), &["tex", "sty", "cls"]) {
            continue;
        }
        let Ok(bytes) = read_file(target) else { continue };
        for line in source_text(bytes).lines() {
            if VERBATIM_DECLARATIONS.iter().any(|cmd| line.contains(cmd)) {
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

/// `% !TeX …`, spaces and a leading UTF-8 BOM allowed before the `%`.
fn is_magic_comment(line: &str) -> bool {
    line.strip_prefix('\u{feff}')
        .unwrap_or(line)
        .trim_start_matches([' ', '\t'])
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
/// Beside the bytes: the cited keys no database has, as a rebuild or Biber's
/// own `.bbl` names them.
pub fn bbl_bytes(
    main: &Path,
    root: &Path,
    sources: &[PathBuf],
    files: &[PathBuf],
    path_env: &str,
) -> Result<Option<(Vec<u8>, Vec<String>)>, ExportError> {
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
    let read = |p: &Path| {
        let bytes = read_file(p).map_err(|e| ExportError::Failed(format!("{}: {e}", p.display())))?;
        let missing = missing_entry_keys(&String::from_utf8_lossy(&bytes));
        Ok(Some((bytes, missing)))
    };
    let Some(newest) = candidates.into_iter().next() else { return Ok(None) };
    let fresh = modified(&newest) >= newest_input;
    if can_ship_bbl_checked(&newest, newest_tex, newest_bib, newest_input, fresh) {
        return read(&newest);
    }
    match rebuild_bbl(&newest, main_dir, newest_tex, path_env) {
        Some(rebuilt) => Ok(Some(rebuilt)),
        None => Err(ExportError::StaleBibliography(name)),
    }
}

/// The keys Biber found no entry for: it writes `\missing{key}` for each.
fn missing_entry_keys(bbl: &str) -> Vec<String> {
    let mut keys: Vec<String> = Vec::new();
    for line in bbl.lines() {
        let key = line.trim().strip_prefix("\\missing{").and_then(|rest| rest.strip_suffix('}'));
        if let Some(key) = key.filter(|key| !keys.iter().any(|known| known == key)) {
            keys.push(key.to_string());
        }
    }
    keys
}

/// Decodes XML character and named entities inside a `<bcf:citekey>` value.
fn decode_xml_entities(raw: &str) -> String {
    if !raw.contains('&') {
        return raw.to_string();
    }
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        let Some(semi) = after.find(';') else {
            out.push_str(&rest[amp..]);
            return out;
        };
        let entity = &after[..semi];
        let decoded = match entity {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                u32::from_str_radix(&entity[2..], 16).ok().and_then(char::from_u32)
            }
            _ if entity.starts_with('#') => {
                entity[1..].parse::<u32>().ok().and_then(char::from_u32)
            }
            _ => None,
        };
        match decoded {
            Some(ch) => out.push(ch),
            None => {
                out.push('&');
                out.push_str(entity);
                out.push(';');
            }
        }
        rest = &after[semi + 1..];
    }
    out.push_str(rest);
    out
}

/// Parses citation keys declared by `\bibitem[...]{key}` or `\bibitem{key}`
/// in a BibTeX `.bbl`, ignoring comments and raw `{key}` substrings elsewhere.
fn bibitem_keys(bbl: &str) -> HashSet<String> {
    let mut keys = HashSet::new();
    let bytes = bbl.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    while i < len {
        if bytes[i] == b'%' {
            while i < len && bytes[i] != b'\n' && bytes[i] != b'\r' {
                i += 1;
            }
            continue;
        }
        if bytes[i] == b'\\' {
            let start = i + 1;
            let mut end = start;
            while end < len && bytes[end].is_ascii_alphabetic() {
                end += 1;
            }
            if &bbl[start..end] == "bibitem" {
                let mut p = end;
                let skip_ws_comments = |mut p: usize| -> usize {
                    while p < len {
                        if bytes[p].is_ascii_whitespace() {
                            p += 1;
                        } else if bytes[p] == b'%' {
                            while p < len && bytes[p] != b'\n' && bytes[p] != b'\r' {
                                p += 1;
                            }
                        } else {
                            break;
                        }
                    }
                    p
                };
                p = skip_ws_comments(p);
                // Optional `[label]` may hold nested `{...}` or `[...]`.
                if p < len && bytes[p] == b'[' {
                    p += 1;
                    let mut brace_depth = 0usize;
                    let mut bracket_depth = 1usize;
                    while p < len && bracket_depth > 0 {
                        match bytes[p] {
                            b'\\' => p = (p + 2).min(len),
                            b'{' => {
                                brace_depth += 1;
                                p += 1;
                            }
                            b'}' => {
                                brace_depth = brace_depth.saturating_sub(1);
                                p += 1;
                            }
                            b'[' if brace_depth == 0 => {
                                bracket_depth += 1;
                                p += 1;
                            }
                            b']' if brace_depth == 0 => {
                                bracket_depth -= 1;
                                p += 1;
                            }
                            _ => p += 1,
                        }
                    }
                    p = skip_ws_comments(p);
                }
                if p < len && bytes[p] == b'{' {
                    p += 1;
                    let key_start = p;
                    let mut depth = 1usize;
                    while p < len && depth > 0 {
                        match bytes[p] {
                            b'\\' => p = (p + 2).min(len),
                            b'{' => {
                                depth += 1;
                                p += 1;
                            }
                            b'}' => {
                                depth -= 1;
                                if depth == 0 {
                                    let key = bbl[key_start..p].trim();
                                    if !key.is_empty() {
                                        keys.insert(key.to_string());
                                    }
                                    p += 1;
                                    break;
                                }
                                p += 1;
                            }
                            _ => p += 1,
                        }
                    }
                    i = p;
                    continue;
                }
            }
            i = if end == start { (i + 2).min(len) } else { end };
            continue;
        }
        i += 1;
    }
    keys
}

/// Extracts comma-separated database names from `\bibdata{...}` lines in `aux`.
fn aux_bibdata_names(aux: &str) -> Vec<String> {
    let re = regex::Regex::new(r"\\bibdata\{([^}]*)\}").unwrap();
    re.captures_iter(aux)
        .flat_map(|cap| {
            cap[1]
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
        .collect()
}

/// Extracts non-rendering BibTeX control keys (REVTeX `@CONTROL`, IEEEtran
/// `@IEEEtranBSTCTL`) evidenced by the matching `.blg` tool output or declared
/// in a regular `.bib` database named by `\bibdata{...}` beside `bbl`.
fn evidenced_control_keys(bbl: &Path, aux: &str) -> HashSet<String> {
    let mut keys = HashSet::new();
    if let Ok(blg_bytes) = read_file(&bbl.with_extension("blg")) {
        let blg = String::from_utf8_lossy(&blg_bytes);
        for line in blg.lines() {
            // REVTeX `.bst`: `control{REVTEX42Control}` / `control{apsrev42Control,...}`
            let mut rest = line;
            while let Some(pos) = rest.find("control{") {
                let after = &rest[pos + "control{".len()..];
                if let Some(end) = after.find([',', '}']) {
                    let key = after[..end].trim();
                    if !key.is_empty() {
                        keys.insert(key.to_string());
                    }
                    rest = &after[end + 1..];
                } else {
                    break;
                }
            }
            // IEEEtran `.bst`: `** IEEEtran BST control entry "<key>" detected.`
            if let Some(pos) = line.find("IEEEtran BST control entry \"") {
                let after = &line[pos + "IEEEtran BST control entry \"".len()..];
                if let Some(end) = after.find("\" detected") {
                    let key = after[..end].trim();
                    if !key.is_empty() {
                        keys.insert(key.to_string());
                    }
                }
            }
        }
    }
    if let Some(bbl_dir) = bbl.parent() {
        let control_re = regex::Regex::new(r"(?i)@(?:control|ieeetranbstctl)\s*[{(]\s*([^,})\s]+)").unwrap();
        for db in aux_bibdata_names(aux) {
            if db.contains('/') || db.contains('\\') || db == ".." {
                continue;
            }
            let file_name = if db.to_ascii_lowercase().ends_with(".bib") {
                db
            } else {
                format!("{db}.bib")
            };
            let candidate = bbl_dir.join(&file_name);
            if !std::fs::symlink_metadata(&candidate).is_ok_and(|m| m.file_type().is_file()) {
                continue;
            }
            if let Ok(bytes) = read_file(&candidate) {
                let text = String::from_utf8_lossy(&bytes);
                for cap in control_re.captures_iter(&text) {
                    keys.insert(cap[1].trim().to_string());
                }
            }
        }
    }
    keys
}

/// Checks whether a BibTeX `.bbl` (plain or `biblatex(backend=bibtex)`)
/// contains every `\citation{...}` key requested by `aux`. Rejects wildcard
/// `\citation{*}` when `allow_wildcard` is false so stale `.bbl` files rebuild.
fn bibtex_citations_match(
    aux: &str,
    entries: &str,
    allow_wildcard: bool,
    control_keys: &HashSet<String>,
) -> bool {
    let biblatex_bibtex = entries.contains("\\entry{") && !entries.contains("\\begin{thebibliography}");
    let available: HashSet<String> = if biblatex_bibtex {
        entries
            .lines()
            .map(str::trim)
            .filter_map(|line| {
                line.strip_prefix("\\entry{")
                    .and_then(|rest| rest.split_once('}'))
                    .map(|(key, _)| key.to_string())
            })
            .collect()
    } else {
        bibitem_keys(entries)
    };
    let citation = regex::Regex::new(r"\\citation\{([^}]*)\}").unwrap();
    for found in citation.captures_iter(aux) {
        for key in found[1].split(',').map(str::trim).filter(|k| !k.is_empty()) {
            if key == "*" {
                if !allow_wildcard {
                    return false;
                }
                continue;
            }
            if biblatex_bibtex && key == "biblatex-control" {
                continue;
            }
            if control_keys.contains(key) {
                continue;
            }
            if !available.contains(key) {
                return false;
            }
        }
    }
    true
}

/// Checks whether `aux` recorded `\abx@aux@read@bbl@mdfivesum{<md5>}` matching
/// `bbl_bytes`, proving the fresh TeX pass read this exact `.bbl`.
fn aux_bbl_md5_matches(aux: &str, bbl_bytes: &[u8]) -> bool {
    let Some(expected) = aux.lines().find_map(|line| {
        line.trim()
            .strip_prefix("\\abx@aux@read@bbl@mdfivesum{")
            .and_then(|rest| rest.strip_suffix('}'))
    }) else {
        return false;
    };
    gtk4::glib::compute_checksum_for_data(gtk4::glib::ChecksumType::Md5, bbl_bytes)
        .is_some_and(|sum| sum.as_str().eq_ignore_ascii_case(expected.trim()))
}

#[cfg(test)]
fn can_ship_bbl(bbl: &Path, newest_input: Option<SystemTime>, fresh: bool) -> bool {
    can_ship_bbl_checked(bbl, newest_input, None, newest_input, fresh)
}

/// A newer, hand-edited BBL may still be current after a prose-only build.
/// Detect Biber from `bcf_path.exists()` (not `\abx@aux@cite`, which
/// `biblatex(backend=bibtex)` also writes), always verify `.aux`/`.bcf` are
/// at least as new as `.tex` inputs, ship fresh tool-generated or verified
/// Biber `.bbl` files directly, and allow Biber-synthesized entries on
/// hand-edited `.bbl` files.
fn can_ship_bbl_checked(
    bbl: &Path,
    newest_tex: Option<SystemTime>,
    newest_bib: Option<SystemTime>,
    newest_input: Option<SystemTime>,
    fresh: bool,
) -> bool {
    let modified = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
    let aux_path = bbl.with_extension("aux");
    let bcf_path = bbl.with_extension("bcf");
    let blg_path = bbl.with_extension("blg");
    let biber = bcf_path.exists();
    // Stale `.aux`/`.bcf` relative to `.tex` sources means citations may have
    // changed since TeX last ran — even if the user touched or hand-edited `.bbl`.
    if aux_path.exists() && modified(&aux_path) < newest_tex {
        return false;
    }
    if biber && modified(&bcf_path) < newest_tex {
        return false;
    }
    let aux = read_file(&aux_path).ok().and_then(|bytes| String::from_utf8(bytes).ok());
    if fresh {
        if !biber {
            if let Some(full_aux) = aux
                .as_deref()
                .filter(|s| s.contains("\\@abspage@last"))
                .and_then(|s| whole_aux(bbl, s))
            {
                if full_aux.contains("\\abx@aux@read@bblrerun") {
                    return false;
                }
                let Ok(entries) = read_file(bbl) else { return false };
                let control_keys = evidenced_control_keys(bbl, &full_aux);
                return bibtex_citations_match(
                    &full_aux,
                    &String::from_utf8_lossy(&entries),
                    true,
                    &control_keys,
                );
            }
            return true;
        }
        // Fresh Biber `.bbl`: require complete `.bcf` (and complete `.aux` if present).
        if !aux_path.exists() && newest_tex.is_some() {
            return false;
        }
        let Some(bcf) = read_file(&bcf_path).ok().and_then(|bytes| String::from_utf8(bytes).ok()) else {
            return false;
        };
        if !bcf.trim_end().ends_with("</bcf:controlfile>") {
            return false;
        }
        let full_aux = if aux_path.exists() {
            let Some(a) = aux.as_deref().filter(|s| s.contains("\\@abspage@last")).and_then(|s| whole_aux(bbl, s)) else {
                return false;
            };
            if a.contains("\\abx@aux@read@bblrerun") {
                return false;
            }
            Some(a)
        } else {
            None
        };
        let Ok(entries) = read_file(bbl) else { return false };
        // Converged Biber `.bbl` verified by `\abx@aux@read@bbl@mdfivesum` (without
        // `bblrerun`), or tool-generated / pre-built `.bbl` at least as new as `.bcf`,
        // ships directly without rejecting crossref/related/ids/@set/XML/*/0-cite.
        let md5_verified = full_aux
            .as_deref()
            .is_some_and(|a| aux_bbl_md5_matches(a, &entries));
        let tool_generated = blg_path.exists() && modified(bbl) <= modified(&blg_path);
        let bbl_not_older_than_bcf = match (modified(bbl), modified(&bcf_path)) {
            (Some(b), Some(c)) => b >= c,
            _ => false,
        };
        if md5_verified || (bbl_not_older_than_bcf && (tool_generated || !blg_path.exists())) {
            return true;
        }
        return biber_citations_match_checked(
            &bcf,
            full_aux.as_deref().unwrap_or(""),
            &String::from_utf8_lossy(&entries),
            true,
        );
    }
    // `!fresh`: only ship a hand-edited `.bbl` (`edited > written`) whose
    // `.aux` (and `.bcf` for Biber) is at least as new as every input.
    let (Some(edited), Some(written)) = (modified(bbl), modified(&blg_path)) else {
        return false;
    };
    if edited <= written || modified(&aux_path) < newest_input {
        return false;
    }
    if newest_bib.is_some_and(|bib| {
        bib > edited && modified(&bbl.with_extension("fdb_latexmk")).is_none_or(|fdb| fdb < bib)
    }) {
        return false;
    }
    if biber && modified(&bcf_path) < newest_input {
        return false;
    }
    let Some(aux) = aux.filter(|s| s.contains("\\@abspage@last")).and_then(|s| whole_aux(bbl, &s)) else {
        return false;
    };
    if aux.contains("\\abx@aux@read@bblrerun") {
        return false;
    }
    let Ok(entries) = read_file(bbl) else { return false };
    if biber {
        let Some(bcf) = read_file(&bcf_path).ok().and_then(|bytes| String::from_utf8(bytes).ok()) else {
            return false;
        };
        return biber_citations_match_checked(&bcf, &aux, &String::from_utf8_lossy(&entries), false);
    }
    let control_keys = evidenced_control_keys(bbl, &aux);
    bibtex_citations_match(&aux, &String::from_utf8_lossy(&entries), false, &control_keys)
}

#[cfg(test)]
fn biber_citations_match(bcf: &str, aux: &str, entries: &str) -> bool {
    biber_citations_match_checked(bcf, aux, entries, false)
}

/// Biber scopes keys by refsection. Handles XML-escaped `<bcf:citekey>` keys,
/// `\keyalias` (`ids=`), Biber-synthesized targets (`skipbib=true`,
/// `crossref`, `related`, `@set`), zero citations, and fresh `\nocite{*}`.
fn biber_citations_match_checked(bcf: &str, aux: &str, entries: &str, fresh: bool) -> bool {
    if !bcf.trim_end().ends_with("</bcf:controlfile>") {
        return false;
    }
    let mut available: HashSet<(String, String)> = HashSet::new();
    let mut synthesized: HashSet<(String, String)> = HashSet::new();
    let mut aliases: HashSet<(String, String)> = HashSet::new();
    let mut alias_targets: Vec<(String, String, String)> = Vec::new();
    let mut section: Option<String> = None;
    let mut current_entry: Option<String> = None;
    for line in entries.lines().map(str::trim) {
        if let Some(number) = line.strip_prefix("\\refsection{").and_then(|s| s.strip_suffix('}')) {
            section = Some(number.to_string());
            current_entry = None;
        } else if line.starts_with("\\endrefsection") {
            section = None;
            current_entry = None;
        } else if line.starts_with("\\endentry") {
            current_entry = None;
        } else if let Some(rest) = line.strip_prefix("\\entry{") {
            if let (Some(sec), Some((key, tail))) = (section.as_deref(), rest.split_once('}')) {
                let sec_s = sec.to_string();
                let key_s = key.to_string();
                available.insert((sec_s.clone(), key_s.clone()));
                // `\entry{key}{type}{options}`: related clones / hidden targets carry skipbib=true or dataonly=true.
                if let Some(opts) = tail
                    .strip_prefix('{')
                    .and_then(|s| s.split_once('}'))
                    .and_then(|(_, after_type)| after_type.strip_prefix('{'))
                    .and_then(|s| s.strip_suffix('}'))
                {
                    if opts
                        .split(',')
                        .map(str::trim)
                        .any(|o| matches!(o, "skipbib=true" | "skipbiblist=true" | "dataonly=true"))
                    {
                        synthesized.insert((sec_s, key_s.clone()));
                    }
                }
                current_entry = Some(key_s);
            }
        } else if let Some(rest) = line.strip_prefix("\\keyalias{") {
            if let (Some(sec), Some((alias, tail))) = (section.as_deref(), rest.split_once("}{")) {
                if let Some(target) = tail.strip_suffix('}') {
                    available.insert((sec.to_string(), alias.to_string()));
                    aliases.insert((sec.to_string(), alias.to_string()));
                    alias_targets.push((sec.to_string(), alias.to_string(), target.to_string()));
                }
            }
        } else if let (Some(sec), Some(entry)) = (section.as_deref(), current_entry.as_deref()) {
            if line == "\\true{crossrefsource}"
                || line == "\\true{xrefsource}"
                || line.starts_with("\\inset{")
            {
                synthesized.insert((sec.to_string(), entry.to_string()));
            } else if let Some(target) = line
                .strip_prefix("\\strng{crossref}{")
                .or_else(|| line.strip_prefix("\\field{crossref}{"))
                .or_else(|| line.strip_prefix("\\strng{xref}{"))
                .or_else(|| line.strip_prefix("\\field{xref}{"))
                .and_then(|s| s.strip_suffix('}'))
            {
                synthesized.insert((sec.to_string(), target.to_string()));
            } else if let Some(list) = line
                .strip_prefix("\\field{related}{")
                .or_else(|| line.strip_prefix("\\set{"))
                .and_then(|s| s.strip_suffix('}'))
            {
                for target in list.split(',').map(str::trim).filter(|t| !t.is_empty()) {
                    synthesized.insert((sec.to_string(), target.to_string()));
                }
            }
        }
    }
    let cite = regex::Regex::new(r"\\abx@aux@cite\{(\d+)\}\{([^}]+)\}").unwrap();
    for found in cite.captures_iter(aux) {
        let key = &found[2];
        if key == "*" {
            if !fresh {
                return false;
            }
            continue;
        }
        if !available.contains(&(found[1].to_string(), key.to_string())) {
            return false;
        }
    }
    let sections = regex::Regex::new(r#"(?s)<bcf:section\s+number="(\d+)"[^>]*>(.*?)</bcf:section>"#).unwrap();
    let keys = regex::Regex::new(r"<bcf:citekey\b[^>]*>([^<]+)</bcf:citekey>").unwrap();
    let mut requested: HashSet<(String, String)> = HashSet::new();
    let mut checked = 0;
    let mut wildcard_sections: HashSet<String> = HashSet::new();
    for group in sections.captures_iter(bcf) {
        let number = group.get(1).unwrap().as_str();
        for found in keys.captures_iter(group.get(2).unwrap().as_str()) {
            let key = decode_xml_entities(found.get(1).unwrap().as_str().trim());
            checked += 1;
            if key == "*" {
                if !fresh {
                    return false;
                }
                wildcard_sections.insert(number.to_string());
                continue;
            }
            requested.insert((number.to_string(), key));
        }
    }
    if checked != bcf.matches("<bcf:citekey").count() {
        return false;
    }
    if !requested.is_subset(&available) {
        return false;
    }
    for (sec, alias, target) in alias_targets {
        if requested.contains(&(sec.clone(), alias)) || wildcard_sections.contains(&sec) {
            synthesized.insert((sec, target));
        }
    }
    for entry in &available {
        if wildcard_sections.contains(&entry.0) {
            continue;
        }
        if !requested.contains(entry) && !synthesized.contains(entry) && !aliases.contains(entry) {
            return false;
        }
    }
    true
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

/// The cited keys BibTeX or Biber says in its log that no database has.
fn keys_without_entry(log: &str) -> Vec<String> {
    let missing = regex::Regex::new(
        r#"I didn't find a database entry for (?:"([^"\r\n]+)"|'([^\r\n]+)' \(section)"#,
    )
    .unwrap();
    let mut keys: Vec<String> = Vec::new();
    for found in missing.captures_iter(log) {
        let key = found.get(1).or(found.get(2)).map_or("", |m| m.as_str());
        if !keys.iter().any(|k| k == key) {
            keys.push(key.to_string());
        }
    }
    keys
}

/// Reruns the program that wrote `bbl` (its `.blg` names it) on the last
/// build's output beside it, in a private directory, and returns what it
/// wrote and the cited keys it found no entry for. `None` when the program is neither plain BibTeX nor Biber, whose
/// options are unknown, when the last build did not finish or predates
/// `newest_tex`, whose citations it then may lack, or when the run fails.
fn rebuild_bbl(bbl: &Path, main_dir: &Path, newest_tex: Option<SystemTime>, path_env: &str) -> Option<(Vec<u8>, Vec<String>)> {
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
        let mut copied_blx = false;
        if tool == "bibtex" {
            // The .bib names are relative to the main file's directory, where BibTeX runs.
            let flat_aux = whole_aux(bbl, &aux)?;
            std::fs::write(job.with_extension(input), &flat_aux).ok()?;
            // biblatex(backend=bibtex) writes `<stem>-blx.bib` and REVTeX writes
            // `<stem>Notes.bib` beside `.bbl` (e.g. `.pitex-live/<stem>/`).
            if let Some(bbl_dir) = bbl.parent() {
                if let Ok(entries) = std::fs::read_dir(bbl_dir) {
                    for entry in entries.flatten() {
                        let name = entry.file_name();
                        let lossy = name.to_string_lossy();
                        if lossy.to_ascii_lowercase().ends_with("-blx.bib") {
                            if let Ok(bytes) = read_file(&entry.path()) {
                                if std::fs::write(stage.join(&name), bytes).is_ok() {
                                    copied_blx = true;
                                }
                            }
                        }
                    }
                }
                for db in aux_bibdata_names(&flat_aux) {
                    if db.contains('/') || db.contains('\\') || db == ".." {
                        continue;
                    }
                    let file_name = if db.to_ascii_lowercase().ends_with(".bib") {
                        db
                    } else {
                        format!("{db}.bib")
                    };
                    if !file_name.to_ascii_lowercase().ends_with("notes.bib") {
                        continue;
                    }
                    let candidate = bbl_dir.join(&file_name);
                    if std::fs::symlink_metadata(&candidate).is_ok_and(|m| m.file_type().is_file()) {
                        if let Ok(bytes) = read_file(&candidate) {
                            if std::fs::write(stage.join(&file_name), bytes).is_ok() {
                                copied_blx = true;
                            }
                        }
                    }
                }
            }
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
        if copied_blx {
            let sep = if cfg!(windows) { ';' } else { ':' };
            let existing = std::env::var("BIBINPUTS").unwrap_or_default();
            cmd.env("BIBINPUTS", format!(".{sep}{}{sep}{existing}", stage.display()));
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        if !cmd.status().ok()?.success() {
            return None;
        }
        let log = std::fs::read(job.with_extension("blg")).unwrap_or_default();
        Some((std::fs::read(job.with_extension("bbl")).ok()?, keys_without_entry(&String::from_utf8_lossy(&log))))
    })();
    let _ = std::fs::remove_dir_all(&stage);
    result
}

/// Whether an inclusion directive left in `text` names one of `sources`
/// (lowercased file names). Matching by file name alone errs towards true,
/// which only costs the flattening.
fn includes_any(text: &str, sources: &HashSet<String>) -> bool {
    let directive = regex::Regex::new(
        r"\\(?:(?:sub)?(?:import|includefrom|inputfrom)\*?\s*\{[^}]*\}|includestandalone(?:\s*\[(?:[^\[\]{}]|\{[^{}]*\})*\])?|(?:input|include|subfile|subfileinclude|InputIfFileExists|IfFileExists)\b)\s*(?:\{([^}]*)\}|([^\s{}%\\]+))",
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
    /// Only `main` itself makes it so: what it holds before that place is
    /// read with `%` as a comment.
    main_changes_percent: bool,
    /// Figures that resolve outside the project, which the bundle leaves out.
    pub external_figures: Vec<String>,
    /// The folder the member names start from.
    base: PathBuf,
    /// Folders of the project that a name passes through and leaves again
    /// (`runs/a/../x.dat`): the system needs them to follow it.
    folders: Vec<String>,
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
        } else if has_extension(file, &FIGURE_EXTENSIONS)
            && !sources.contains(file)
            && !inputs.listings.contains(file)
        {
            external_figures.push(
                file.strip_prefix(&main_dir)
                    .unwrap_or(file)
                    .to_string_lossy()
                    .replace('\\', "/"),
            );
        } else {
            return Err(outside(file));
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
        main_changes_percent: false,
        external_figures,
        base,
        folders: Vec::new(),
    })
}

/// The folders that `name`, read in `directory`, enters and leaves by `..`.
fn folders_passed(directory: &Path, name: &str) -> Vec<PathBuf> {
    let mut at = directory.to_path_buf();
    let mut entered = 0usize;
    let mut passed = Vec::new();
    for part in Path::new(name).components() {
        match part {
            std::path::Component::ParentDir => {
                if entered > 0 {
                    passed.push(at.clone());
                    entered -= 1;
                }
                at.pop();
            }
            std::path::Component::CurDir => {}
            part => {
                at.push(part);
                entered += 1;
            }
        }
    }
    passed
}

/// Blank comments, inline literals and verbatim environments (including
/// declared custom verbatim environments), preserving offsets and line breaks.
fn blank_inert_with_declarations(text: &str, decl_lines: &[String]) -> String {
    if decl_lines.is_empty() {
        return language_core::blank_inert(text);
    }
    let mut prefix = decl_lines.join("\n");
    prefix.push('\n');
    let offset = prefix.len();
    prefix.push_str(text);
    let mut bytes = text.as_bytes().to_vec();
    for range in language_core::inert_ranges(&prefix) {
        if range.end <= offset {
            continue;
        }
        let start = range.start.saturating_sub(offset);
        let end = (range.end - offset).min(bytes.len());
        for b in &mut bytes[start..end] {
            if *b != b'\n' && *b != b'\r' {
                *b = b' ';
            }
        }
    }
    String::from_utf8(bytes).unwrap_or_default()
}

/// True when any project source or loaded class/package redefines
/// `\bibliography`, so `latexpand --expand-bbl` would bypass it (R19L-40).
fn redefines_bibliography(layout: &Layout, decl_lines: &[String], path_env: &str) -> bool {
    const KNOWN_REDEFINING: &[&str] = &["curve", "multibbl", "bibunits", "chapterbib", "multibib"];
    const STANDARD_SAFE: &[&str] = &[
        "article.cls", "report.cls", "book.cls", "beamer.cls", "standalone.cls", "minimal.cls",
        "graphicx.sty", "amsmath.sty", "amssymb.sty", "amsthm.sty", "hyperref.sty", "xcolor.sty",
        "fontspec.sty", "inputenc.sty", "fontenc.sty", "babel.sty", "geometry.sty", "listings.sty",
        "verbatim.sty", "natbib.sty", "cite.sty", "microtype.sty", "booktabs.sty", "url.sty",
        "tikz.sty", "pgfplots.sty", "siunitx.sty", "cleveref.sty", "subcaption.sty", "caption.sty",
        "enumitem.sty", "fancyhdr.sty", "setspace.sty", "float.sty", "multirow.sty", "tabularx.sty",
    ];
    let redef_re = regex::Regex::new(
        r"\\(?:[egx]?def|renewcommand\*?|DeclareRobustCommand\*?|(?:Renew|Declare)DocumentCommand|let|apptocmd|pretocmd|patchcmd)\s*\{?\s*\\bibliography\b",
    )
    .unwrap();
    let cls_re = regex::Regex::new(
        r"\\(?:documentclass|LoadClass(?:WithOptions)?)(?:\s*\[[^\]]*\])?\s*\{([^}]+)\}",
    )
    .unwrap();
    let pkg_re = regex::Regex::new(
        r"\\(?:usepackage|RequirePackage(?:WithOptions)?)(?:\s*\[[^\]]*\])?\s*\{([^}]+)\}",
    )
    .unwrap();

    let text_redefines = |text: &str, decls: &[String]| -> bool {
        if !text.contains("\\bibliography") {
            return false;
        }
        let active = blank_inert_with_declarations(text, decls);
        // Ensure `\bibliography` is not followed by `@` (e.g. `\bibliography@latex`).
        redef_re.find_iter(&active).any(|m| {
            active.as_bytes().get(m.end()) != Some(&b'@')
        })
    };

    let mut external_styles: Vec<String> = Vec::new();
    let mut seen_external: HashSet<String> = HashSet::new();
    for (name, target) in &layout.members {
        if !has_extension(Path::new(name), &["tex", "sty", "cls"]) {
            continue;
        }
        let Ok(bytes) = read_file(target) else { continue };
        let Ok(text) = std::str::from_utf8(&bytes) else { continue };
        if text_redefines(text, decl_lines) {
            return true;
        }
        let active = blank_inert_with_declarations(text, decl_lines);
        for (re, ext) in [(&cls_re, "cls"), (&pkg_re, "sty")] {
            for cap in re.captures_iter(&active) {
                for raw in cap[1].split(',').map(str::trim).filter(|s| !s.is_empty()) {
                    let base = raw.rsplit('/').next().unwrap_or(raw);
                    let lower = base.to_ascii_lowercase();
                    let suffix = format!(".{ext}");
                    let stem = lower.strip_suffix(&suffix).unwrap_or(&lower);
                    if KNOWN_REDEFINING.contains(&stem) {
                        return true;
                    }
                    let file_name = if lower.ends_with(&suffix) {
                        base.to_string()
                    } else {
                        format!("{base}.{ext}")
                    };
                    if !STANDARD_SAFE.contains(&file_name.to_ascii_lowercase().as_str())
                        && !file_name.starts_with('-')
                        && seen_external.insert(file_name.clone())
                    {
                        external_styles.push(file_name);
                    }
                }
            }
        }
    }
    if external_styles.is_empty() {
        return false;
    }
    let mut cmd = Command::new("kpsewhich");
    cmd.arg("-format=tex")
        .args(&external_styles)
        .current_dir(std::env::temp_dir())
        .env("PATH", path_env)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let Ok(output) = cmd.output() else { return false };
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        let p = line.trim();
        if p.is_empty() {
            continue;
        }
        if let Ok(bytes) = read_file(Path::new(p)) {
            if bytes.len() <= 1_048_576 {
                let text = String::from_utf8_lossy(&bytes);
                if text_redefines(&text, &[]) {
                    return true;
                }
            }
        }
    }
    false
}

struct StaticTexInclude {
    target: String,
    is_input: bool,
    /// The offset after a braced argument; TeX eats the space after a plain one.
    braced_end: Option<usize>,
    in_body: bool,
    in_frame: bool,
    brace_depth: usize,
    preceded_by_control_word: bool,
    preceded_by_inline_text: bool,
    preceded_by_non_space_inline: bool,
    followed_by_joinable: bool,
}

/// Scans active (comment- and verbatim-blanked) `text` for static `\input` /
/// `\include` directives, `\endinput` safety (R19M-01), non-main document
/// markers (R19M-02), join hazards (R19M-03), and frame/brace nesting (R19M-07).
fn scan_static_tex_includes(
    text: &str,
    is_main: bool,
    decl_lines: &[String],
) -> (Vec<StaticTexInclude>, bool, bool) {
    let active = blank_inert_with_declarations(text, decl_lines);
    let bytes = active.as_bytes();
    let n = bytes.len();

    let is_word = |b: u8| b.is_ascii_alphabetic() || b == b'@';
    let line_break_len = |p: usize| -> usize {
        if p >= n {
            0
        } else if bytes[p] == b'\n' {
            1
        } else if bytes[p] == b'\r' {
            if bytes.get(p + 1) == Some(&b'\n') { 2 } else { 1 }
        } else {
            0
        }
    };
    let read_braced = |start: usize| -> Option<(String, usize)> {
        let mut p = start;
        while p < n && bytes[p].is_ascii_whitespace() {
            p += 1;
        }
        if p >= n || bytes[p] != b'{' {
            return None;
        }
        p += 1;
        let begin = p;
        let mut depth = 1usize;
        while p < n && depth > 0 {
            match bytes[p] {
                b'\\' => p += 2,
                b'{' => {
                    depth += 1;
                    p += 1;
                }
                b'}' => {
                    depth -= 1;
                    if depth == 0 {
                        let mut raw = active[begin..p].trim().to_string();
                        if raw.starts_with('"') && raw.ends_with('"') && raw.len() >= 2 {
                            raw = raw[1..raw.len() - 1].to_string();
                        }
                        return Some((raw, p + 1));
                    }
                    p += 1;
                }
                _ => p += 1,
            }
        }
        None
    };
    let skip_env = |start: usize| -> Option<(&str, usize)> {
        let mut p = start;
        while p < n && matches!(bytes[p], b' ' | b'\t') {
            p += 1;
        }
        if p >= n || bytes[p] != b'{' {
            return None;
        }
        p += 1;
        let begin = p;
        while p < n && !matches!(bytes[p], b'}' | b'\n' | b'\r') {
            p += 1;
        }
        if p < n && bytes[p] == b'}' {
            Some((active[begin..p].trim(), p + 1))
        } else {
            None
        }
    };
    let followed_by_joinable = |mut p: usize| -> bool {
        let mut breaks = 0usize;
        while p < n {
            if matches!(bytes[p], b' ' | b'\t') {
                p += 1;
                continue;
            }
            let br = line_break_len(p);
            if br > 0 {
                breaks += 1;
                if breaks >= 2 {
                    return false;
                }
                p += br;
                continue;
            }
            break;
        }
        if p >= n || bytes[p] == b'}' {
            return false;
        }
        if bytes[p] == b'\\' {
            let mut e = p + 1;
            while e < n && is_word(bytes[e]) {
                e += 1;
            }
            let next_cmd = &active[p + 1..e];
            if next_cmd == "par" {
                return false;
            }
            if next_cmd == "end" && skip_env(e).is_some_and(|(env, _)| env == "document") {
                return false;
            }
        }
        true
    };
    let preceded_by_control_word = |pos: usize| -> bool {
        if pos == 0 || !is_word(bytes[pos - 1]) {
            return false;
        }
        let mut q = pos - 1;
        while q > 0 && is_word(bytes[q - 1]) {
            q -= 1;
        }
        if q == 0 || bytes[q - 1] != b'\\' {
            return false;
        }
        let mut bs = 0usize;
        let mut r = q - 1;
        loop {
            bs += 1;
            if r == 0 || bytes[r - 1] != b'\\' {
                break;
            }
            r -= 1;
        }
        bs % 2 == 1
    };
    let preceded_by_inline_text = |pos: usize| -> bool {
        let mut q = pos;
        while q > 0 && !matches!(bytes[q - 1], b'\n' | b'\r') {
            q -= 1;
        }
        bytes[q..pos].iter().any(|&b| !matches!(b, b' ' | b'\t' | b'{'))
    };

    const NO_FI: &[&str] = &[
        "iff", "ifthenelse", "iftoggle", "ifbool", "ifblank", "ifstrempty", "ifstrequal",
        "ifdef", "ifundef", "ifdefempty", "ifdefvoid", "ifdefmacro", "ifdefparam",
        "ifdefprefix", "ifdefprotected", "ifdefstring", "ifdefstrequal", "ifdefequal",
        "ifdefcounter", "ifdefdimen", "ifdeflength",
    ];
    let mut includes = Vec::new();
    let mut unsafe_endinput = false;
    let mut has_doc_markers = false;
    let mut in_body = !is_main;
    let mut brace_depth = 0usize;
    let mut frame_depth = 0usize;
    let mut conditionals = 0usize;
    let mut i = 0usize;

    while i < n {
        match bytes[i] {
            b'{' => {
                brace_depth += 1;
                i += 1;
                continue;
            }
            b'}' => {
                brace_depth = brace_depth.saturating_sub(1);
                i += 1;
                continue;
            }
            b'\\' => {}
            _ => {
                i += 1;
                continue;
            }
        }
        let cmd_start = i;
        let mut end = i + 1;
        while end < n && is_word(bytes[end]) {
            end += 1;
        }
        if end == i + 1 {
            i = (i + 2).min(n);
            continue;
        }
        let cmd = &active[i + 1..end];
        let mut p = end;
        match cmd {
            "documentclass" => {
                has_doc_markers = true;
                i = end;
            }
            "begin" => {
                if let Some((env, next)) = skip_env(p) {
                    if env == "document" {
                        has_doc_markers = true;
                        in_body = true;
                    } else if env == "frame" || env == "frame*" {
                        frame_depth += 1;
                    }
                    i = next;
                } else {
                    i = end;
                }
            }
            "end" => {
                if let Some((env, next)) = skip_env(p) {
                    if env == "frame" || env == "frame*" {
                        frame_depth = frame_depth.saturating_sub(1);
                    }
                    i = next;
                } else {
                    i = end;
                }
            }
            "endinput" => {
                let mut line_start = cmd_start;
                while line_start > 0 && !matches!(bytes[line_start - 1], b'\n' | b'\r') {
                    line_start -= 1;
                }
                let mut line_end = end;
                while line_end < n && !matches!(bytes[line_end], b'\n' | b'\r') {
                    line_end += 1;
                }
                let clean_before = bytes[line_start..cmd_start].iter().all(|b| matches!(b, b' ' | b'\t'));
                let clean_after = bytes[end..line_end].iter().all(|b| matches!(b, b' ' | b'\t'));
                if clean_before && clean_after && conditionals == 0 {
                    break;
                }
                unsafe_endinput = true;
                i = end;
            }
            "newif" | "string" | "noexpand" => {
                while p < n && matches!(bytes[p], b' ' | b'\t') {
                    p += 1;
                }
                if p < n && bytes[p] == b'\\' {
                    p += 1;
                    while p < n && is_word(bytes[p]) {
                        p += 1;
                    }
                }
                i = p;
            }
            "let" => {
                while p < n && matches!(bytes[p], b' ' | b'\t') {
                    p += 1;
                }
                if p < n && bytes[p] == b'\\' {
                    p += 1;
                    while p < n && is_word(bytes[p]) {
                        p += 1;
                    }
                }
                while p < n && matches!(bytes[p], b' ' | b'\t' | b'=') {
                    p += 1;
                }
                if p < n && bytes[p] == b'\\' {
                    p += 1;
                    while p < n && is_word(bytes[p]) {
                        p += 1;
                    }
                }
                i = p;
            }
            "ifdefined" | "ifx" => {
                conditionals += 1;
                let count = if cmd == "ifx" { 2 } else { 1 };
                for _ in 0..count {
                    while p < n && matches!(bytes[p], b' ' | b'\t') {
                        p += 1;
                    }
                    if p < n && bytes[p] == b'\\' {
                        p += 1;
                        while p < n && is_word(bytes[p]) {
                            p += 1;
                        }
                    }
                }
                i = p;
            }
            "fi" => {
                conditionals = conditionals.saturating_sub(1);
                i = end;
            }
            _ if cmd.starts_with("if") && !NO_FI.contains(&cmd) => {
                let mut probe = end;
                while probe < n && matches!(bytes[probe], b' ' | b'\t') {
                    probe += 1;
                }
                if bytes.get(probe) != Some(&b'{') {
                    conditionals += 1;
                }
                i = end;
            }
            "input" | "include" => {
                let is_input = cmd == "input";
                let mut target = None;
                let mut after = end;
                let mut braced_end = None;
                if let Some((arg, next)) = read_braced(p) {
                    target = Some(arg);
                    after = next;
                    braced_end = Some(next);
                } else if is_input {
                    while p < n && matches!(bytes[p], b' ' | b'\t') {
                        p += 1;
                    }
                    let begin = p;
                    while p < n && !bytes[p].is_ascii_whitespace() && !matches!(bytes[p], b'%' | b'{' | b'}') {
                        p += 1;
                    }
                    if p > begin {
                        target = Some(active[begin..p].to_string());
                        after = p;
                    }
                }
                if let Some(target) = target.filter(|t| !t.is_empty()) {
                    includes.push(StaticTexInclude {
                        target,
                        is_input,
                        braced_end,
                        in_body,
                        in_frame: frame_depth > 0,
                        brace_depth,
                        preceded_by_control_word: preceded_by_control_word(cmd_start),
                        preceded_by_inline_text: preceded_by_inline_text(cmd_start),
                        preceded_by_non_space_inline: cmd_start > 0
                            && !matches!(bytes[cmd_start - 1], b' ' | b'\t' | b'\n' | b'\r')
                            && preceded_by_inline_text(cmd_start),
                        followed_by_joinable: followed_by_joinable(after),
                    });
                    i = after;
                } else {
                    i = end;
                }
            }
            _ => i = end,
        }
    }
    (includes, unsafe_endinput, has_doc_markers)
}

/// Resolves a static `\input`/`\include` target relative to `main_rel_dir` against staged `.tex` names.
fn resolve_staged_tex_name<'a>(
    target: &str,
    main_rel_dir: &Path,
    known: &HashSet<&'a str>,
) -> Option<&'a str> {
    if target.is_empty() || target.contains('\\') || target.contains('#') {
        return None;
    }
    let candidates: Vec<String> = if target.to_ascii_lowercase().ends_with(".tex") {
        vec![target.to_string()]
    } else {
        vec![format!("{target}.tex"), target.to_string()]
    };
    for cand in candidates {
        let joined = if main_rel_dir.as_os_str().is_empty() {
            PathBuf::from(&cand)
        } else {
            main_rel_dir.join(&cand)
        };
        let normalized = crate::workspace_ops::lexical_normalize(&joined)
            .to_string_lossy()
            .replace('\\', "/");
        if let Some(&hit) = known.get(normalized.as_str()) {
            return Some(hit);
        }
    }
    None
}

/// True when `text` is empty or contains verbatim environments (including
/// custom declared ones), inline verbatim commands (`\verb`, `\Verb`,
/// `\lstinline`, `\mintinline`, `\mint`, `\SaveVerb`), blank lines, or `\par`
/// (unsafe to flatten inside braces, R19M-07).
fn contains_brace_unsafe_content(text: &str, decl_lines: &[String]) -> bool {
    if text.is_empty() {
        return true;
    }
    let stripped = strip_comments_with_declarations(text, decl_lines);
    let (combined, offset) = if decl_lines.is_empty() {
        (std::borrow::Cow::Borrowed(stripped.as_str()), 0usize)
    } else {
        let mut prefix = decl_lines.join("\n");
        prefix.push('\n');
        let len = prefix.len();
        prefix.push_str(&stripped);
        (std::borrow::Cow::Owned(prefix), len)
    };
    for range in language_core::inert_ranges(&combined) {
        if range.end <= offset {
            continue;
        }
        let span = &combined[range.start.max(offset)..range.end];
        if span.starts_with('%')
            || span.starts_with("\\url")
            || span.starts_with("\\href")
            || span.starts_with("\\path")
            || span.starts_with("\\nolinkurl")
            || span.starts_with("\\doi")
        {
            continue;
        }
        return true;
    }
    let bytes = stripped.as_bytes();
    let n = bytes.len();
    let mut i = 0usize;
    // Start at 1 so a leading blank line (`\n...` or `   \n...`) also triggers `\par`.
    let mut consecutive_breaks = 1usize;
    while i < n {
        if bytes[i] == b'\n' || bytes[i] == b'\r' {
            consecutive_breaks += 1;
            if consecutive_breaks >= 2 {
                return true;
            }
            if bytes[i] == b'\r' && bytes.get(i + 1) == Some(&b'\n') {
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        if matches!(bytes[i], b' ' | b'\t') {
            i += 1;
            continue;
        }
        consecutive_breaks = 0;
        if bytes[i] == b'%' {
            while i < n && !matches!(bytes[i], b'\n' | b'\r') {
                i += 1;
            }
            continue;
        }
        if bytes[i] != b'\\' {
            i += 1;
            continue;
        }
        let mut end = i + 1;
        while end < n && bytes[end].is_ascii_alphabetic() {
            end += 1;
        }
        if end == i + 1 {
            i = (i + 2).min(n);
            continue;
        }
        if &stripped[i + 1..end] == "par" {
            return true;
        }
        i = end;
    }
    false
}

/// True when `stripped` starts with a blank line (only spaces/tabs before the first line break).
fn starts_with_blank_line(stripped: &str) -> bool {
    let bytes = stripped.as_bytes();
    let mut i = 0;
    while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
        i += 1;
    }
    i < bytes.len() && matches!(bytes[i], b'\n' | b'\r')
}

/// True when `raw` is non-empty and stripping comments leaves only whitespace.
fn is_comment_only(raw: &str, stripped: &str) -> bool {
    !raw.is_empty() && stripped.bytes().all(|b| matches!(b, b' ' | b'\t' | b'\n' | b'\r'))
}

/// Returns the static `\input` target if `bytes[..end]` ends with `\input{target}`
/// or primitive `\input target` on its final line.
fn trailing_static_input_target(bytes: &[u8], end: usize) -> Option<String> {
    if end == 0 {
        return None;
    }
    let has_input_prefix = |idx: usize| -> bool {
        const TOKEN: &[u8] = b"\\input";
        if idx < TOKEN.len() {
            return false;
        }
        let start = idx - TOKEN.len();
        if &bytes[start..idx] != TOKEN {
            return false;
        }
        let mut bs = 0usize;
        let mut r = start;
        loop {
            bs += 1;
            if r == 0 || bytes[r - 1] != b'\\' {
                break;
            }
            r -= 1;
        }
        bs % 2 == 1
    };
    if bytes[end - 1] == b'}' {
        let mut q = end - 1;
        while q > 0 && !matches!(bytes[q - 1], b'{' | b'\n' | b'\r') {
            q -= 1;
        }
        if q == 0 || bytes[q - 1] != b'{' {
            return None;
        }
        let target = std::str::from_utf8(&bytes[q..end - 1]).ok()?.trim();
        let mut cmd_end = q - 1;
        while cmd_end > 0 && matches!(bytes[cmd_end - 1], b' ' | b'\t') {
            cmd_end -= 1;
        }
        if has_input_prefix(cmd_end) && !target.is_empty() {
            return Some(target.to_string());
        }
        return None;
    }
    let mut arg_start = end;
    while arg_start > 0 && !matches!(bytes[arg_start - 1], b' ' | b'\t' | b'\n' | b'\r' | b'%' | b'{' | b'}') {
        arg_start -= 1;
    }
    if arg_start >= end {
        return None;
    }
    let mut cmd_end = arg_start;
    while cmd_end > 0 && matches!(bytes[cmd_end - 1], b' ' | b'\t') {
        cmd_end -= 1;
    }
    if cmd_end >= arg_start || !has_input_prefix(cmd_end) {
        return None;
    }
    let target = std::str::from_utf8(&bytes[arg_start..end]).ok()?.trim();
    if target.is_empty() { None } else { Some(target.to_string()) }
}

/// True when stripping comments leaves a file whose last line ends in an
/// unspaced `%` (`93.2%`), a control word (`the \TeX`), or transitively a
/// trailing `\input` whose target ends in such a hazard (R19M-03).
fn ends_with_join_hazard_recursive<'a>(
    name: &'a str,
    main_rel_dir: &Path,
    known: &HashSet<&'a str>,
    tex_by_name: &BTreeMap<&'a str, &'a str>,
    decl_lines: &[String],
    seen: &mut HashSet<&'a str>,
) -> bool {
    if !seen.insert(name) {
        return false;
    }
    let Some(&text) = tex_by_name.get(name) else {
        return false;
    };
    let stripped = strip_comments_with_declarations(text, decl_lines);
    let bytes = stripped.as_bytes();
    let mut end = bytes.len();
    // latexpand stops at a lone start-of-line `\endinput`, so nothing on or after it joins.
    for (start, content_end, _) in tex_domain::line_end::lines_with_breaks(&stripped) {
        if stripped[start..content_end].trim_matches([' ', '\t']) == "\\endinput" {
            end = start;
            break;
        }
    }
    if end >= 2 && bytes[end - 2] == b'\r' && bytes[end - 1] == b'\n' {
        end -= 2;
    } else if end >= 1 && matches!(bytes[end - 1], b'\n' | b'\r') {
        end -= 1;
    }
    if end == 0 || matches!(bytes[end - 1], b'\n' | b'\r') {
        return false;
    }
    let mut p = end;
    while p > 0 && matches!(bytes[p - 1], b' ' | b'\t') {
        p -= 1;
    }
    if p == 0 {
        return false;
    }
    if bytes[p - 1] == b'%' {
        let mut bs = 0usize;
        let mut q = p - 1;
        while q > 0 && bytes[q - 1] == b'\\' {
            bs += 1;
            q -= 1;
        }
        if bs % 2 == 0 {
            if p >= 2 && matches!(bytes[p - 2], b' ' | b'\t') {
                return false;
            }
            return true;
        }
    }
    let is_word = |b: u8| b.is_ascii_alphabetic() || b == b'@';
    if is_word(bytes[p - 1]) {
        let mut q = p - 1;
        while q > 0 && is_word(bytes[q - 1]) {
            q -= 1;
        }
        if q > 0 && bytes[q - 1] == b'\\' {
            let mut bs = 0usize;
            let mut r = q - 1;
            loop {
                bs += 1;
                if r == 0 || bytes[r - 1] != b'\\' {
                    break;
                }
                r -= 1;
            }
            if bs % 2 == 1 {
                return true;
            }
        }
    }
    if let Some(child) = trailing_static_input_target(bytes, p) {
        if let Some(child_name) = resolve_staged_tex_name(&child, main_rel_dir, known) {
            return ends_with_join_hazard_recursive(
                child_name,
                main_rel_dir,
                known,
                tex_by_name,
                decl_lines,
                seen,
            );
        }
    }
    false
}

/// The inactive branches of `text` (`\iffalse ... \fi`), which export-time
/// scanners never read, as byte ranges.
fn inactive_ranges(text: &str) -> Vec<(usize, usize)> {
    let Ok(parsed) = language_core::LanguageFileSnapshot::parse_structure(
        "submission.tex",
        0,
        text,
        language_core::TeXDialect::Latex,
    ) else {
        return Vec::new();
    };
    parsed
        .inactive_branches
        .iter()
        .map(|range| {
            let start = (range.utf8_offset.max(0) as usize).min(text.len());
            let end = (range.end_utf8_offset().max(0) as usize).min(text.len());
            (start, end)
        })
        .filter(|(start, end)| start < end)
        .collect()
}

/// Blanks `ranges` of `text`, preserving line breaks and byte offsets.
fn blank_ranges(text: &str, ranges: &[(usize, usize)]) -> String {
    let mut bytes = text.as_bytes().to_vec();
    for &(start, end) in ranges {
        for b in &mut bytes[start..end] {
            if !matches!(*b, b'\n' | b'\r') {
                *b = b' ';
            }
        }
    }
    String::from_utf8(bytes)
        .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
}

/// Byte offset where TeX stops reading `cleaned` (already blanked for inactive
/// branches, comments, and verbatim): top-level `\endinput` (end of line) or,
/// for `is_main`, the `\end{document}` ending the paper, with whether the
/// paper surely ends at that one.
fn active_export_cutoff(cleaned: &str, is_main: bool) -> (usize, bool) {
    let bytes = cleaned.as_bytes();
    let n = bytes.len();
    let is_word = |b: u8| b.is_ascii_alphabetic() || b == b'@';
    let skip_hspace = |mut p: usize| -> usize {
        while p < n && matches!(bytes[p], b' ' | b'\t') {
            p += 1;
        }
        p
    };
    let skip_cs_operand = |pos: usize| -> usize {
        let p = skip_hspace(pos);
        if p >= n {
            return p;
        }
        if bytes[p] == b'\\' {
            let mut e = p + 1;
            while e < n && is_word(bytes[e]) {
                e += 1;
            }
            if e == p + 1 {
                return (p + 2).min(n);
            }
            if &cleaned[p + 1..e] == "csname" {
                if let Some(rel) = cleaned[e..].find("\\endcsname") {
                    return e + rel + "\\endcsname".len();
                }
                return n;
            }
            return e;
        }
        p + 1
    };
    let skip_env = |start: usize| -> Option<(&str, usize)> {
        let mut p = skip_hspace(start);
        if p >= n || bytes[p] != b'{' {
            return None;
        }
        p += 1;
        let begin = p;
        while p < n && !matches!(bytes[p], b'}' | b'\n' | b'\r') {
            p += 1;
        }
        if p < n && bytes[p] == b'}' {
            Some((cleaned[begin..p].trim(), p + 1))
        } else {
            None
        }
    };
    const NO_FI: &[&str] = &[
        "iff", "ifthenelse", "iftoggle", "ifbool", "ifblank", "ifstrempty", "ifstrequal",
        "ifdef", "ifundef", "ifdefempty", "ifdefvoid", "ifdefmacro", "ifdefparam",
        "ifdefprefix", "ifdefprotected", "ifdefltxprotect", "ifdefstring", "ifdefstrequal",
        "ifdefequal", "ifdefcounter", "ifdefdimen", "ifdeflength",
    ];
    let mut brace_depth = 0usize;
    let mut conditionals = 0usize;
    let mut begun = false;
    let mut open: Vec<&str> = Vec::new();
    let mut doc_end: Option<usize> = None;
    let mut i = 0usize;
    while i < n {
        match bytes[i] {
            b'{' => {
                brace_depth += 1;
                i += 1;
                continue;
            }
            b'}' => {
                brace_depth = brace_depth.saturating_sub(1);
                i += 1;
                continue;
            }
            b'\\' => {}
            _ => {
                i += 1;
                continue;
            }
        }
        let mut end = i + 1;
        while end < n && is_word(bytes[end]) {
            end += 1;
        }
        if end == i + 1 {
            i = (i + 2).min(n);
            continue;
        }
        let cmd = &cleaned[i + 1..end];
        match cmd {
            "endinput" if brace_depth == 0 && conditionals == 0 => {
                let mut line_end = end;
                while line_end < n && !matches!(bytes[line_end], b'\n' | b'\r') {
                    line_end += 1;
                }
                return (doc_end.map_or(line_end, |d| d.min(line_end)), false);
            }
            "begin" if brace_depth == 0 => {
                if let Some((env, next)) = skip_env(end) {
                    if env == "document" {
                        begun = true;
                    }
                    if conditionals == 0 {
                        open.push(env);
                    }
                    i = next;
                } else {
                    i = end;
                }
            }
            "end" if brace_depth == 0 => {
                if let Some((env, next)) = skip_env(end) {
                    if is_main && env == "document" && begun {
                        doc_end = Some(next);
                        let rest = cleaned[next..].split(['\n', '\r']).next().unwrap_or("");
                        if conditionals == 0 && open == ["document"] && rest.trim().is_empty() {
                            return (next, true);
                        }
                    }
                    if conditionals == 0 && open != ["document"] && open.last() == Some(&env) {
                        open.pop();
                    }
                    i = next;
                } else {
                    i = end;
                }
            }
            "let" => {
                let mut p = skip_cs_operand(end);
                p = skip_hspace(p);
                if p < n && bytes[p] == b'=' {
                    p += 1;
                }
                i = skip_cs_operand(p);
            }
            "ifx" => {
                conditionals += 1;
                let p = skip_cs_operand(end);
                i = skip_cs_operand(p);
            }
            "ifdefined" => {
                conditionals += 1;
                i = skip_cs_operand(end);
            }
            "newif" | "string" | "noexpand" | "ifdef" | "ifundef" | "ifdefempty"
            | "ifdefvoid" | "ifdefmacro" | "ifdefparam" | "ifdefprefix" | "ifdefprotected"
            | "ifdefltxprotect" | "ifdefstring" | "ifdefstrequal" | "ifdefequal"
            | "ifdefcounter" | "ifdeflength" | "ifdefdimen" => {
                i = skip_cs_operand(end);
            }
            "fi" => {
                conditionals = conditionals.saturating_sub(1);
                i = end;
            }
            _ if cmd.starts_with("if") && !NO_FI.contains(&cmd) => {
                let probe = skip_hspace(end);
                if bytes.get(probe) != Some(&b'{') {
                    conditionals += 1;
                }
                i = end;
            }
            _ => i = end,
        }
    }
    (doc_end.filter(|_| is_main).unwrap_or(n), false)
}

/// Returns the active (executable) portion of `text`: `\iffalse ... \fi`
/// branches, comments, and verbatim environments blanked, and everything after
/// `\end{document}` (on `main`) or top-level `\endinput` truncated.
fn active_export_source(text: &str, is_main: bool, decl_lines: &[String]) -> String {
    let after_inactive = blank_ranges(text, &inactive_ranges(text));
    let cleaned = blank_inert_with_declarations(&after_inactive, decl_lines);
    let (cutoff, _) = active_export_cutoff(&cleaned, is_main);
    cleaned[..cutoff].to_string()
}

/// The control words of `text`, with `@` as a letter, outside its comments.
fn control_words(text: &str) -> Vec<(usize, &str)> {
    let words = regex::Regex::new(r"%[^\r\n]*|\\(?:([A-Za-z@]+)|(?s:.))").unwrap();
    words
        .captures_iter(text)
        .filter_map(|found| Some((found.get(0)?.start(), found.get(1)?.as_str())))
        .collect()
}

/// Whether `word` is a conditional: one of TeX's own, or one `before` declares.
fn is_conditional(word: &str, before: &[(usize, &str)]) -> bool {
    language_core::is_tex_conditional_primitive(word)
        || word.starts_with("if") && before.windows(2).any(|pair| pair[0].1 == "newif" && pair[1].1 == word)
}

/// The parts of `text`, `cleaned` by `blank_inert_with_declarations`, that may print their text as
/// written in a way no scan here knows: in an environment that is not surely an
/// ordinary one, or by the paper's own name for `\verb`.
fn may_print_as_written(text: &str, cleaned: &str) -> Vec<std::ops::Range<usize>> {
    const ORDINARY: &[&str] = &[
        "document", "abstract", "titlepage", "appendix", "keywords", "IEEEkeywords", "acknowledgments", "acknowledgements",
        "widetext", "figure", "figure*", "wrapfigure", "subfigure", "sidewaysfigure", "table", "table*", "sidewaystable",
        "threeparttable", "tablenotes", "center", "flushleft", "flushright", "quote", "quotation", "minipage",
        "adjustwidth", "itemize", "enumerate", "description", "tabular", "tabular*", "tabularx", "longtable", "array",
        "equation", "equation*", "align", "align*", "gather", "gather*", "multline", "multline*", "eqnarray", "eqnarray*",
        "subequations", "split", "aligned", "cases", "matrix", "pmatrix", "bmatrix", "theorem", "lemma", "proof",
        "corollary", "proposition", "definition", "remark", "example", "thebibliography", "frame", "block", "column",
        "columns", "tikzpicture", "scope", "axis",
    ];
    let own_verb = regex::Regex::new(
        r"\\(?:[A-Za-z]*[vV]erb|lstinline|mintinline)\*?\s*(?:\[[^\]]*\]\s*)?\}|\\let\s*\\[A-Za-z@]+\s*=?\s*\\(?:[A-Za-z]*[vV]erb|lstinline)\b",
    )
    .unwrap();
    if let Some(found) = own_verb.find(text) {
        return vec![found.start()..cleaned.len()];
    }
    let theorem = regex::Regex::new(r"\\newtheorem\*?\s*\{([^{}]*)\}").unwrap();
    let theorems: HashSet<&str> = theorem.captures_iter(cleaned).filter_map(|found| Some(found.get(1)?.as_str())).collect();
    let environment = regex::Regex::new(r"\\(begin|end)\s*\{([^{}]*)\}").unwrap();
    let mut ranges = Vec::new();
    let mut open: Option<(&str, usize)> = None;
    for found in environment.captures_iter(cleaned) {
        let (at, name) = (found.get(0).map_or(0, |all| all.start()), found.get(2).map_or("", |name| name.as_str()));
        match open {
            Some((unknown, start)) if unknown == name && &found[1] == "end" => {
                ranges.push(start..at);
                open = None;
            }
            None if &found[1] == "begin"
                && !ORDINARY.contains(&name)
                && !theorems.contains(name)
                && !language_core::VERBATIM_ENVIRONMENTS.contains(&name) =>
            {
                open = Some((name, at));
            }
            _ => {}
        }
    }
    ranges.extend(open.map(|(_, start)| start..cleaned.len()));
    ranges
}

/// Whether `between` contains only ASCII whitespace and TeX `%` comments.
fn only_space_and_comments(between: &str) -> bool {
    let bytes = between.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            while i < bytes.len() && !matches!(bytes[i], b'\n' | b'\r') {
                i += 1;
            }
        } else if matches!(bytes[i], b' ' | b'\t' | b'\n' | b'\r') {
            i += 1;
        } else {
            return false;
        }
    }
    true
}

/// Whether `words[idx]` is immediately preceded by `\unless` with only
/// whitespace and `%`-comments between them.
fn preceded_by_unless(text: &str, words: &[(usize, &str)], idx: usize) -> bool {
    if idx == 0 || words[idx - 1].1 != "unless" {
        return false;
    }
    let u_end = words[idx - 1].0 + "\\unless".len();
    let cmd_at = words[idx].0;
    u_end <= cmd_at && only_space_and_comments(&text[u_end..cmd_at])
}

/// Whether `slice` contains an unescaped `{` or `}` outside `%` comments.
fn has_unescaped_brace(slice: &str) -> bool {
    let bytes = slice.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' => {
                while i < bytes.len() && !matches!(bytes[i], b'\n' | b'\r') {
                    i += 1;
                }
            }
            b'\\' => i = (i + 2).min(bytes.len()),
            b'{' | b'}' => return true,
            _ => i += 1,
        }
    }
    false
}

/// Whether `words[i]` is named as an operand rather than executed (mirroring
/// `SubmissionBundle.swift`): preceded by `\let`, `\ifx`, `\string`,
/// `\meaning`, `\noexpand`, or `\ifdefined` at `i - 1`, or `\let`/`\ifx` at `i - 2`.
fn is_named_operand(words: &[(usize, &str)], i: usize) -> bool {
    (i >= 1
        && matches!(
            words[i - 1].1,
            "let" | "ifx" | "string" | "meaning" | "noexpand" | "ifdefined"
        ))
        || (i >= 2 && matches!(words[i - 2].1, "let" | "ifx"))
}

/// Whether TeX, skipping from the end of an `\iffalse` or `\unless\iftrue` at
/// `start` of `text`, surely stops at `end`, and a macro argument around it
/// holds the same braces without that part. While it skips, TeX counts each of
/// the control `words` that is a conditional.
fn surely_skipped(text: &str, words: &[(usize, &str)], braces: &regex::Regex, start: usize, end: usize) -> bool {
    let (before, rest) = words.split_at(words.partition_point(|&(at, _)| at < start));
    let Some(&(cmd_at, cmd)) = before.last() else {
        return false;
    };
    let negated = cmd == "iftrue"
        && cmd_at + "\\iftrue".len() == start
        && preceded_by_unless(text, before, before.len() - 1);
    let plain_false = cmd == "iffalse" && cmd_at + "\\iffalse".len() == start;
    if !plain_false && !negated {
        return false;
    }
    let opener_idx = if plain_false { before.len() - 1 } else { before.len() - 2 };
    let opener_at = before[opener_idx].0;
    // Reject when the opener lies inside a `\def`/`\gdef`/`\edef`/`\xdef`
    // header or delimited parameter text (before its opening `{`), skipping
    // `\def` tokens that are merely named operands (e.g. `\let\mydef\def`).
    if before[..opener_idx]
        .iter()
        .enumerate()
        .rev()
        .find(|&(i, &(_, word))| {
            matches!(word, "def" | "gdef" | "edef" | "xdef") && !is_named_operand(before, i)
        })
        .is_some_and(|(_, &(def_at, def_word))| {
            !has_unescaped_brace(&text[def_at + 1 + def_word.len()..opener_at])
        })
    {
        return false;
    }
    if plain_false {
        if before.len() > 1 && matches!(before[before.len() - 2].1, "expandafter" | "unless")
            || before.windows(2).enumerate().any(|(i, pair)| {
                matches!(pair[0].1, "let" | "def" | "gdef" | "edef" | "xdef" | "newif" | "renewcommand")
                    && !is_named_operand(before, i)
                    && pair[1].1 == "iffalse"
            })
        {
            return false;
        }
    } else if before.len() > 2 && matches!(before[before.len() - 3].1, "expandafter" | "unless")
        || before.windows(2).enumerate().any(|(i, pair)| {
            matches!(pair[0].1, "let" | "def" | "gdef" | "edef" | "xdef" | "newif" | "renewcommand")
                && !is_named_operand(before, i)
                && matches!(pair[1].1, "iftrue" | "unless")
        })
    {
        return false;
    }
    let mut open = 0usize;
    for &(_, word) in rest.iter().take_while(|&&(at, _)| at < end) {
        if word == "fi" {
            let Some(rest) = open.checked_sub(1) else { return false };
            open = rest;
        } else if is_conditional(word, before) {
            open += 1;
        } else if word.starts_with("if") && !matches!(word, "iff" | "ifthenelse") {
            return false;
        }
    }
    let mut depth = 0i32;
    for found in braces.captures_iter(&text[start..end]) {
        depth += found.get(1).map_or(0, |brace| if brace.as_str() == "{" { 1 } else { -1 });
        if depth < 0 {
            return false;
        }
    }
    open == 0 && depth == 0
}

/// Whether TeX may read past the `\end{document}` that ends at `end` in the
/// blanked `cleaned`: a `\fi` left over closes a conditional around it, a macro
/// takes all up to a word that comes later, or the paper changes what it does.
fn may_read_on(cleaned: &str, end: usize) -> bool {
    let words = control_words(cleaned);
    if words.iter().any(|(_, word)| *word == "enddocument") {
        return true;
    }
    let after = words.iter().position(|&(at, _)| at >= end).unwrap_or(words.len());
    let mut open = 0i32;
    for (i, &(_, word)) in words.iter().enumerate().skip(after) {
        let named = matches!(words[i - 1].1, "newif" | "let" | "string");
        open += i32::from(is_conditional(word, &words[..i]) && !named) - i32::from(word == "fi");
        if open < 0 {
            return true;
        }
    }
    let delimited = regex::Regex::new(r"\\[gex]?def\s*\\[A-Za-z@]+[^{}\r\n]*#\d\s*\\([A-Za-z@]+)").unwrap();
    let found = delimited.captures_iter(&cleaned[..end]).any(|found| words[after..].iter().any(|(_, word)| *word == &found[1]));
    found
}

/// `text`, a `.tex` member, without what TeX never reads: what lies between
/// `\iffalse` or `\unless\iftrue` and its `\else` or `\fi`, and in `main` what
/// follows the `\end{document}` line. Where that is not certain the text stays;
/// the second value tells whether some did.
fn without_unread_text(text: &str, is_main: bool, decl_lines: &[String]) -> (String, bool) {
    let clean = |text: &str, ranges: &[(usize, usize)]| {
        blank_inert_with_declarations(&blank_ranges(text, ranges), decl_lines)
    };
    let mut skipped = inactive_ranges(text);
    let mut cleaned = clean(text, &skipped);
    // One in a verbatim environment that another file declares is printed.
    while let Some(printed) =
        skipped.iter().position(|&(start, _)| text.as_bytes().get(start - 1) != cleaned.as_bytes().get(start - 1))
    {
        skipped.remove(printed);
        cleaned = clean(text, &skipped);
    }
    // An `\iffalse` or `\unless\iftrue` in a macro's definition, or one without an end.
    // `\let\ifdraft\iffalse` only names it, and `\unless\iffalse` is active.
    let words = control_words(&cleaned);
    let mut kept = words.iter().enumerate().any(|(i, &(at, word))| {
        let is_plain_false = word == "iffalse" && !preceded_by_unless(&cleaned, &words, i);
        let is_negated_true = word == "iftrue" && preceded_by_unless(&cleaned, &words, i);
        if !is_plain_false && !is_negated_true {
            return false;
        }
        let after = at + 1 + word.len();
        let before_end = if is_negated_true { i - 1 } else { i };
        !skipped.iter().any(|&(start, _)| start == after)
            && !["\\fi", "\\else"].iter().any(|end| cleaned[after..].trim_start().starts_with(end))
            && !words[before_end.saturating_sub(2)..before_end]
                .iter()
                .any(|(_, word)| matches!(*word, "let" | "endcsname" | "string" | "ifx"))
            && words[i..].iter().any(|(_, word)| *word == "fi")
    });
    let all_words = control_words(text);
    let printed = may_print_as_written(text, &cleaned);
    let braces = regex::Regex::new(r"%[^\r\n]*|\\(?s:.)|([{}])").unwrap();
    let mut out = String::with_capacity(text.len());
    let mut from = 0;
    for (start, end) in skipped {
        if text[start..end].trim().is_empty() {
            continue;
        }
        if !printed.iter().any(|part| part.contains(&start))
            && surely_skipped(text, &all_words, &braces, start, end)
        {
            out.push_str(&text[from..start]);
            from = end;
        } else {
            kept = true;
        }
    }
    out.push_str(&text[from..]);

    let cleaned = clean(&out, &inactive_ranges(&out));
    let (end, certain) = active_export_cutoff(&cleaned, true);
    if !strip_comments_with_declarations(&out[end..], decl_lines).trim().is_empty() {
        if is_main && certain && !may_read_on(&cleaned, end) {
            out.truncate(end);
            out.push('\n');
        } else {
            kept = true;
        }
    }
    (out, kept)
}

/// The font files a source names, each as the paths it may have beside `main`.
#[derive(Default)]
struct NamedFonts {
    /// Under a `Path=`: the paper needs them.
    under_path: Vec<Vec<String>>,
    /// Without one: TeX takes a file of that name beside `main`, and it may
    /// just as well be a font of the system or of TeX's tree.
    by_name: Vec<Vec<String>>,
    /// A `Path=`, or a name under one, that holds a macro.
    unresolved: Vec<String>,
}

const FONT_EXTS: &[&str] = &["otf", "ttf", "ttc", "otc"];

/// The paths that TeX may read the font `name` in `dir` from.
fn font_candidates(dir: &str, name: &str, ext: Option<&str>) -> Vec<String> {
    let path = format!("{dir}{name}");
    if has_extension(Path::new(name), FONT_EXTS) {
        return vec![path];
    }
    match ext {
        Some(ext) => vec![format!("{path}.{}", ext.trim_start_matches('.')), path],
        None => std::iter::once(path.clone()).chain(FONT_EXTS.iter().map(|ext| format!("{path}.{ext}"))).collect(),
    }
}

/// The file `candidate` names in `directory`, in `root`: the name as written,
/// or the one that differs only in letter case, which TeX takes too.
fn font_file(directory: &Path, candidate: &str, root: &Path) -> Option<(PathBuf, PathBuf)> {
    let written = crate::workspace_ops::lexical_normalize(&directory.join(candidate));
    let inside = |path: PathBuf| {
        let canon = std::fs::canonicalize(&path).map(standardize).ok()?;
        (canon.is_file() && canon.starts_with(root)).then_some((path, canon))
    };
    inside(written.clone()).or_else(|| {
        if !has_extension(&written, FONT_EXTS) {
            return None;
        }
        let name = written.file_name()?.to_str()?;
        let entry = std::fs::read_dir(written.parent()?)
            .ok()?
            .flatten()
            .find(|entry| entry.file_name().to_str().is_some_and(|other| other.eq_ignore_ascii_case(name)))?;
        inside(entry.path())
    })
}

/// Parses the font-loading commands of `fontspec` and the packages built on it,
/// `\defaultfontfeatures`, and the `"[file]"` of `\font` in `source` outside
/// comments/verbatim to return only explicitly referenced local font files.
fn named_fonts(source: &str, decl_lines: &[String]) -> NamedFonts {
    let mut fonts = NamedFonts::default();
    if !source.contains("font") && !source.contains("Font") {
        return fonts;
    }
    let cleaned = blank_inert_with_declarations(source, decl_lines);
    let bracketed =
        regex::Regex::new(r#"(?:"|\\font\s*\\[A-Za-z@]+\s*=?)\s*(?:\[|file:)([^\[\]{}"\\\#:;,\r\n]+)"#).unwrap();
    let mut by_name: Vec<Vec<String>> =
        bracketed.captures_iter(&cleaned).map(|found| font_candidates("", found[1].trim(), None)).collect();
    let bytes = cleaned.as_bytes();
    let n = bytes.len();

    let skip_ws = |p: &mut usize| {
        while *p < n && bytes[*p].is_ascii_whitespace() {
            *p += 1;
        }
    };
    let read_group = |p: &mut usize, open: u8, close: u8| -> Option<String> {
        let mut q = *p;
        skip_ws(&mut q);
        if q >= n || bytes[q] != open {
            return None;
        }
        q += 1;
        let start = q;
        let mut brace_depth = 0usize;
        while q < n {
            let b = bytes[q];
            if b == b'\\' && q + 1 < n {
                q += 2;
                continue;
            }
            if open == b'{' {
                if b == b'{' {
                    brace_depth += 1;
                } else if b == b'}' {
                    if brace_depth == 0 {
                        *p = q + 1;
                        return Some(cleaned[start..q].to_string());
                    }
                    brace_depth -= 1;
                }
            } else if b == b'{' {
                brace_depth += 1;
            } else if b == b'}' && brace_depth > 0 {
                brace_depth -= 1;
            } else if b == close && brace_depth == 0 {
                *p = q + 1;
                return Some(cleaned[start..q].to_string());
            }
            q += 1;
        }
        None
    };
    let strip_outer_braces = |raw: &str| -> String {
        let mut s = raw.trim().to_string();
        while s.starts_with('{') && s.ends_with('}') && s.len() >= 2 {
            let mut depth = 0usize;
            let mut wraps_all = true;
            for (idx, b) in s.bytes().enumerate() {
                if b == b'{' {
                    depth += 1;
                } else if b == b'}' {
                    depth -= 1;
                    if depth == 0 && idx + 1 < s.len() {
                        wraps_all = false;
                        break;
                    }
                }
            }
            if wraps_all {
                s = s[1..s.len() - 1].trim().to_string();
            } else {
                break;
            }
        }
        s
    };
    let parse_options = |raw: &str| -> Vec<(String, String)> {
        let mut items = Vec::new();
        let mut cur = String::new();
        let mut depth = 0usize;
        for ch in raw.chars() {
            match ch {
                '{' => {
                    depth += 1;
                    cur.push(ch);
                }
                '}' => {
                    depth = depth.saturating_sub(1);
                    cur.push(ch);
                }
                ',' if depth == 0 => {
                    items.push(std::mem::take(&mut cur));
                }
                _ => cur.push(ch),
            }
        }
        if !cur.is_empty() {
            items.push(cur);
        }
        let mut pairs = Vec::new();
        for item in items {
            if let Some((k, v)) = item.split_once('=') {
                let key = k.trim().to_ascii_lowercase();
                if !key.is_empty() {
                    pairs.push((key, strip_outer_braces(v)));
                }
            }
        }
        pairs
    };

    const FONT_CMDS: &[&str] = &[
        "setmainfont", "setsansfont", "setmonofont", "setromanfont", "setmathfont", "fontspec",
        "newfontfamily", "renewfontfamily", "providefontfamily",
        "newfontface", "renewfontface", "providefontface",
        // xeCJK, xetexko and luatexko, luatexja-fontspec, babel.
        "setCJKmainfont", "setCJKsansfont", "setCJKmonofont", "setCJKmathfont", "CJKfontspec",
        "setCJKfamilyfont", "newCJKfontfamily",
        "setmainhangulfont", "setsanshangulfont", "setmonohangulfont", "hangulfontspec",
        "setmainhanjafont", "setsanshanjafont", "setmonohanjafont", "hanjafontspec",
        "newhangulfontfamily", "newhangulfontface", "newhanjafontfamily", "newhanjafontface",
        "setmainjfont", "setsansjfont", "setmonojfont", "jfontspec", "newjfontfamily", "newjfontface",
        "babelfont",
    ];
    // The commands with a macro or a family name before the font.
    const MACRO_FONT_CMDS: &[&str] = &[
        "newfontfamily", "renewfontfamily", "providefontfamily",
        "newfontface", "renewfontface", "providefontface",
        "setCJKfamilyfont", "newCJKfontfamily", "newhangulfontfamily", "newhangulfontface",
        "newhanjafontfamily", "newhanjafontface", "newjfontfamily", "newjfontface", "babelfont",
    ];

    let mut default_path: Option<String> = None;
    let mut default_ext: Option<String> = None;
    let mut i = 0usize;

    while i < n {
        if bytes[i] != b'\\' {
            i += 1;
            continue;
        }
        let mut end = i + 1;
        while end < n && bytes[end].is_ascii_alphabetic() {
            end += 1;
        }
        if end == i + 1 {
            i = (i + 2).min(n);
            continue;
        }
        let cmd = &cleaned[i + 1..end];
        let mut p = end;
        if bytes.get(p) == Some(&b'*') {
            p += 1;
        }
        if cmd == "defaultfontfeatures" {
            let target_font = read_group(&mut p, b'[', b']');
            if let Some(opts_raw) = read_group(&mut p, b'{', b'}') {
                if target_font.as_deref().map_or(true, |s| s.trim().is_empty()) {
                    for (k, v) in parse_options(&opts_raw) {
                        if k == "path" {
                            default_path = (!v.is_empty()).then_some(v);
                        } else if k == "extension" {
                            default_ext = (!v.is_empty()).then_some(v);
                        }
                    }
                }
                i = p;
                continue;
            }
            i = end;
            continue;
        }
        if !FONT_CMDS.contains(&cmd) {
            i = end;
            continue;
        }
        if MACRO_FONT_CMDS.contains(&cmd) {
            // `\newCJKfontfamily[family]\macro` and `\babelfont[language]{family}`.
            let _ = read_group(&mut p, b'[', b']');
            skip_ws(&mut p);
            if bytes.get(p) == Some(&b'{') {
                let _ = read_group(&mut p, b'{', b'}');
            } else if bytes.get(p) == Some(&b'\\') {
                p += 1;
                while p < n && (bytes[p].is_ascii_alphabetic() || bytes[p] == b'@') {
                    p += 1;
                }
            }
        }
        let opts_before = read_group(&mut p, b'[', b']');
        let Some(font_arg) = read_group(&mut p, b'{', b'}') else {
            i = end;
            continue;
        };
        let opts_after = read_group(&mut p, b'[', b']');
        i = p;

        let mut pairs = Vec::new();
        if let Some(raw) = opts_before {
            pairs.extend(parse_options(&raw));
        }
        if let Some(raw) = opts_after {
            pairs.extend(parse_options(&raw));
        }
        let mut path_opt = default_path.clone();
        let mut ext_opt = default_ext.clone();
        let mut has_upright = false;
        let mut variants = Vec::new();
        for (k, v) in pairs {
            if k == "path" {
                path_opt = (!v.is_empty()).then_some(v);
            } else if k == "extension" {
                ext_opt = (!v.is_empty()).then_some(v);
            } else if k.ends_with("font") && k != "font" && !v.is_empty() {
                if k == "uprightfont" {
                    has_upright = true;
                }
                variants.push(v);
            }
        }
        if let Some(raw_path) = path_opt.as_ref().filter(|path| path.contains(['\\', '#'])) {
            if !fonts.unresolved.contains(raw_path) {
                fonts.unresolved.push(raw_path.clone());
            }
            continue;
        }
        if path_opt.as_ref().is_some_and(|path| path.starts_with(['/', '~']) || path.as_bytes().get(1) == Some(&b':')) {
            continue;
        }
        let dir = match &path_opt {
            Some(path) if !path.ends_with('/') => format!("{path}/"),
            Some(path) => path.clone(),
            None => String::new(),
        };
        let font = strip_outer_braces(&font_arg);
        // `[file]`, as in `\font`.
        let font = font.strip_prefix('[').and_then(|name| name.strip_suffix(']')).unwrap_or(&font);
        // fontspec takes the extension off the name: `*` stands for the rest,
        // and the other shapes have it too.
        let (base_name, own_ext) = match font.rsplit_once('.') {
            Some((base, ext)) if FONT_EXTS.iter().any(|known| ext.eq_ignore_ascii_case(known)) => (base, Some(ext)),
            _ => (font, None),
        };
        if path_opt.is_none() && ext_opt.is_none() {
            ext_opt = own_ext.map(str::to_string);
        }
        let mut names = Vec::new();
        if !has_upright && !font.is_empty() {
            names.push(font.to_string());
        }
        for v in variants {
            let expanded = v.replace('*', base_name);
            if !expanded.is_empty() && !names.contains(&expanded) {
                names.push(expanded);
            }
        }
        let ext = ext_opt.as_deref().filter(|ext| !ext.contains(['\\', '#']));
        for name in names {
            let by_macro = name.contains(['\\', '#']);
            if path_opt.is_some() && by_macro {
                let label = format!("{dir}{name}");
                if !fonts.unresolved.contains(&label) {
                    fonts.unresolved.push(label);
                }
            } else if path_opt.is_some() {
                fonts.under_path.push(font_candidates(&dir, &name, ext));
            } else if !by_macro {
                by_name.push(font_candidates("", &name, ext));
            }
        }
    }
    // Without a `Path=`, a file is only taken for a font by its extension.
    fonts.by_name = by_name
        .into_iter()
        .map(|names| names.into_iter().filter(|name| has_extension(Path::new(name), FONT_EXTS)).collect())
        .collect();
    fonts
}

/// `.aux` files referenced by `xr` / `xr-hyper` / `zref-xr`
/// `\externaldocument`, `\externalcitedocument`, and `\zexternaldocument` (R19M-09).
fn external_documents(source: &str, decl_lines: &[String]) -> Vec<String> {
    if !source.contains("externaldocument") && !source.contains("externalcitedocument") {
        return Vec::new();
    }
    let cleaned = blank_inert_with_declarations(source, decl_lines);
    let bytes = cleaned.as_bytes();
    let n = bytes.len();
    let mut results = Vec::new();

    let skip_ws = |p: &mut usize| {
        while *p < n && bytes[*p].is_ascii_whitespace() {
            *p += 1;
        }
    };
    let skip_bracket = |p: &mut usize| -> bool {
        let mut q = *p;
        skip_ws(&mut q);
        if q >= n || bytes[q] != b'[' {
            return false;
        }
        q += 1;
        let mut depth = 0usize;
        while q < n {
            match bytes[q] {
                b'\\' if q + 1 < n => q += 2,
                b'{' => {
                    depth += 1;
                    q += 1;
                }
                b'}' => {
                    if depth == 0 {
                        return false;
                    }
                    depth -= 1;
                    q += 1;
                }
                b']' if depth == 0 => {
                    *p = q + 1;
                    return true;
                }
                _ => q += 1,
            }
        }
        false
    };
    let read_braced = |p: &mut usize| -> Option<String> {
        let mut q = *p;
        skip_ws(&mut q);
        if q >= n || bytes[q] != b'{' {
            return None;
        }
        q += 1;
        let start = q;
        let mut depth = 1usize;
        while q < n && depth > 0 {
            match bytes[q] {
                b'\\' if q + 1 < n => q += 2,
                b'{' => {
                    depth += 1;
                    q += 1;
                }
                b'}' => {
                    depth -= 1;
                    if depth == 0 {
                        *p = q + 1;
                        return Some(cleaned[start..q].trim().to_string());
                    }
                    q += 1;
                }
                _ => q += 1,
            }
        }
        None
    };

    let mut i = 0usize;
    while i < n {
        if bytes[i] != b'\\' {
            i += 1;
            continue;
        }
        let mut end = i + 1;
        while end < n && bytes[end].is_ascii_alphabetic() {
            end += 1;
        }
        if end == i + 1 {
            i = (i + 2).min(n);
            continue;
        }
        let cmd = &cleaned[i + 1..end];
        if !matches!(cmd, "externaldocument" | "externalcitedocument" | "zexternaldocument") {
            i = end;
            continue;
        }
        let mut p = end;
        if bytes.get(p) == Some(&b'*') {
            p += 1;
        }
        while skip_bracket(&mut p) {}
        if let Some(raw) = read_braced(&mut p) {
            if !raw.is_empty()
                && !raw.contains(['\\', '#'])
                && !Path::new(&raw).is_absolute()
            {
                let aux = if raw.to_ascii_lowercase().ends_with(".aux") {
                    raw
                } else {
                    format!("{raw}.aux")
                };
                if !results.contains(&aux) {
                    results.push(aux);
                }
            }
            let _ = skip_bracket(&mut p);
            i = p;
        } else {
            i = end;
        }
    }
    results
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
        let (text, _) = without_unread_text(
            &String::from_utf8(read_file(target).ok()?).ok()?,
            *name == layout.main_name,
            &decl_lines,
        );
        let text = text.as_str();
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
        staged_tex.push((name, text.as_bytes().to_vec()));
    }

    // Check R19M-01 (`\endinput`), R19M-02 (non-main `\documentclass`/`\begin{document}`),
    // R19M-03 (join hazards), and R19M-07 (frame / brace-unsafe `\input`) across inlined sources.
    let known_tex_names: HashSet<&str> = staged_tex.iter().map(|(name, _)| *name).collect();
    let tex_by_name: BTreeMap<&str, &str> = staged_tex
        .iter()
        .filter_map(|(name, bytes)| Some((*name, std::str::from_utf8(bytes).ok()?)))
        .collect();
    let mut scans: BTreeMap<&str, (Vec<StaticTexInclude>, bool, bool)> = BTreeMap::new();
    for (&name, &text) in &tex_by_name {
        if name != layout.main_name && layout.unflattened.contains(name) {
            continue;
        }
        let scan = scan_static_tex_includes(text, name == layout.main_name, &decl_lines);
        if scan.1 {
            // R19M-01: unsafe `\endinput` outside comments/verbatim.
            return None;
        }
        if name != layout.main_name && scan.2 {
            // R19M-02: non-main source with `\documentclass` or `\begin{document}`.
            return None;
        }
        scans.insert(name, scan);
    }
    fn subtree_has_brace_unsafe<'a>(
        start: &'a str,
        main_rel_dir: &Path,
        known: &HashSet<&'a str>,
        tex_by_name: &BTreeMap<&'a str, &'a str>,
        scans: &BTreeMap<&'a str, (Vec<StaticTexInclude>, bool, bool)>,
        decl_lines: &[String],
        seen: &mut HashSet<&'a str>,
    ) -> bool {
        if !seen.insert(start) {
            return false;
        }
        let Some(&text) = tex_by_name.get(start) else {
            return false;
        };
        if contains_brace_unsafe_content(text, decl_lines) {
            return true;
        }
        if let Some((children, _, _)) = scans.get(start) {
            for child in children {
                let Some(next) = resolve_staged_tex_name(&child.target, main_rel_dir, known) else {
                    return true;
                };
                if subtree_has_brace_unsafe(next, main_rel_dir, known, tex_by_name, scans, decl_lines, seen) {
                    return true;
                }
            }
        }
        false
    }
    for (includes, _, _) in scans.values() {
        for inc in includes {
            // R19M-07: `\input` inside Beamer `frame` or inside braces with verbatim/\verb/blank lines.
            if inc.in_frame {
                return None;
            }
            if inc.brace_depth > 0 {
                let Some(target_name) = resolve_staged_tex_name(&inc.target, main_rel_dir, &known_tex_names) else {
                    return None;
                };
                let mut seen = HashSet::new();
                if subtree_has_brace_unsafe(
                    target_name,
                    main_rel_dir,
                    &known_tex_names,
                    &tex_by_name,
                    &scans,
                    &decl_lines,
                    &mut seen,
                ) {
                    return None;
                }
            }
            if inc.is_input {
                // R19M-03: control word directly before `\input` merges tokens.
                if inc.preceded_by_control_word {
                    return None;
                }
                if let Some(target_name) = resolve_staged_tex_name(&inc.target, main_rel_dir, &known_tex_names) {
                    if let Some(&target_text) = tex_by_name.get(target_name) {
                        if inc.preceded_by_inline_text {
                            if target_text.is_empty()
                                || matches!(target_text.as_bytes().first(), Some(b' ' | b'\t'))
                            {
                                return None;
                            }
                            let stripped_target = strip_comments_with_declarations(target_text, &decl_lines);
                            if starts_with_blank_line(&stripped_target) {
                                return None;
                            }
                            if inc.followed_by_joinable
                                && inc.preceded_by_non_space_inline
                                && is_comment_only(target_text, &stripped_target)
                            {
                                return None;
                            }
                        }
                        if inc.in_body && inc.followed_by_joinable {
                            let mut seen_join = HashSet::new();
                            if ends_with_join_hazard_recursive(
                                target_name,
                                main_rel_dir,
                                &known_tex_names,
                                &tex_by_name,
                                &decl_lines,
                                &mut seen_join,
                            ) {
                                return None;
                            }
                        }
                    }
                }
            }
        }
    }

    // multibib counts the entries of the main bibliography in `\bibliography`
    // itself. A `.bbl` with a `%` inside a line (an address: BibTeX may put it
    // on the line after its `\href`) is not stripped with the flattened text
    // either (R12M-06).
    // R19L-40: skip `--expand-bbl` when the class or a package redefines `\bibliography`.
    let percent_in_line = regex::Regex::new(r"(?m)^[ \t]*(?:[^\\%\s]|\\.)(?:[^\\%\r\n]|\\.)*%[ \t]*\S").unwrap();
    let mut bbl = bbl.filter(|bytes| {
        other_bbls.is_empty()
            && !uses_biblatex
            && is_bibtex_bbl(bytes)
            && !percent_in_line.is_match(&String::from_utf8_lossy(bytes))
            && !redefines_bibliography(layout, &decl_lines, path_env)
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
        // latexpand writes the space TeX reads after `\input{x}` at the start of
        // a line, where TeX skips it: `\detokenize{}` prints nothing and keeps it.
        let text = std::str::from_utf8(bytes).ok()?;
        let (includes, ..) = scan_static_tex_includes(text, *name == layout.main_name, &decl_lines);
        let spaced: Vec<usize> = includes
            .iter()
            // One in a preamble's definition runs in the body.
            .filter(|inc| inc.is_input && (inc.in_body || inc.brace_depth > 0))
            .filter(|inc| resolve_staged_tex_name(&inc.target, main_rel_dir, &known_tex_names).is_some())
            .filter_map(|inc| inc.braced_end)
            .filter(|&end| matches!(bytes.get(end), None | Some(b' ' | b'\t' | b'\r' | b'\n')))
            .collect();
        for end in spaced.into_iter().rev() {
            bytes.splice(end..end, *b"\\detokenize{}");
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
    /// An empty folder; its name ends in `/`.
    Folder,
}

impl Member {
    pub fn read(&self) -> std::io::Result<Vec<u8>> {
        match self {
            Member::Bytes(bytes) => Ok(bytes.clone()),
            Member::Folder => Ok(Vec::new()),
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
/// bytes, whatever its suffix, and so does a source that is not UTF-8, and
/// every source when a `%` may be printed text. Fails when `main` has no entry.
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
        let is_main = name == &layout.main_name;
        let member = if is_tex {
            let bytes = read_file(target)
                .map_err(|e| ExportError::Failed(format!("{name}: {e}")))?;
            match String::from_utf8(bytes) {
                Ok(text) => {
                    let (shipped, _) = without_unread_text(&text, is_main, &decl_lines);
                    let mut stripped = strip_comments_with_declarations(&shipped, &decl_lines);
                    // R19M-42: a comment-only included `.tex` file must not become 0 bytes (TeX reads 0 bytes as `\par`).
                    if !is_main && stripped.is_empty() && !text.is_empty() {
                        stripped = "%\n".to_string();
                    }
                    if decl_lines.is_empty() && stripped != "%\n" && shipped == text {
                        Member::Tex(target.clone())
                    } else {
                        Member::Bytes(stripped.into_bytes())
                    }
                }
                // In another encoding a `%` byte may be part of a letter.
                Err(_) => Member::File(target.clone()),
            }
        } else if is_main && layout.main_changes_percent {
            // The lines before the one that changes `%` lose their comments, up
            // to text that may print one in a way no scan knows.
            let text = read_file(target)
                .map_err(|e| ExportError::Failed(format!("{name}: {e}")))
                .map(String::from_utf8)?;
            match text.ok().and_then(|text| Some((unclassifiable_comment_syntax(&text)?, text))) {
                Some((at, text)) => {
                    let printed = may_print_as_written(&text, &blank_inert_with_declarations(&text, &decl_lines));
                    let at = printed.first().map_or(at, |part| at.min(part.start));
                    let line = text[..at].rfind(['\n', '\r']).map_or(0, |at| at + 1);
                    let stripped = strip_comments_with_declarations(&text[..line], &decl_lines);
                    Member::Bytes((stripped + &text[line..]).into_bytes())
                }
                None => Member::File(target.clone()),
            }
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
    for folder in &layout.folders {
        let name = format!("{folder}/");
        if !map.keys().any(|member| member.starts_with(&name)) {
            map.insert(name, Member::Folder);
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

            // An empty folder is stored: method 0, with the DOS directory attribute.
            let is_folder = matches!(member, Member::Folder);
            let compressed = if is_folder {
                data
            } else {
                let mut encoder = DeflateEncoder::new(Vec::new(), Compression::default());
                encoder.write_all(&data)?;
                drop(data);
                encoder.finish()?
            };
            let comp_len = u32::try_from(compressed.len()).map_err(|_| overflow())?;
            let local_offset = u32::try_from(offset).map_err(|_| overflow())?;
            let flags: u16 = 0x0800; // UTF-8 filename encoding
            let method: u16 = if is_folder { 0 } else { 8 }; // DEFLATE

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
            central.extend_from_slice(&if is_folder { 0x10u32 } else { 0 }.to_le_bytes()); // external attrs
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
    /// The project has a recorder at all.
    found: bool,
    /// A bibliography, index or glossary that build read and that is not here:
    /// an SSH live build does not fetch every output.
    absent: Vec<String>,
    /// The names of all files that build read, without their folders.
    read: HashSet<String>,
    /// The log of that build, its line breaks removed, when it is newer than
    /// every source and tells of an output and no error (`clean_log`).
    log: Option<String>,
    /// The folders its names pass through (`folders_passed`).
    passed: Vec<PathBuf>,
}

impl RecorderInputs {
    /// Whether the last build shows that these sources never ask for `name`, a
    /// file that is not there. The recorder lists no file TeX failed to open;
    /// the log names it, as an error or as `No file x.tex.` for an `\include`.
    fn never_asked_for(&self, name: &str) -> bool {
        let file = name.rsplit('/').next().unwrap_or(name).to_lowercase();
        !self.stale
            && !self.orphaned
            && !self.read.contains(&file)
            && !self.read.contains(&format!("{file}.tex"))
            && self
                .log
                .as_ref()
                .is_some_and(|log| !log.contains(&format!("No file {name}")) && !log.contains(&format!("File `{name}")))
    }
}

/// The text of `log` without line breaks, which TeX puts inside names too, if
/// that run wrote its output without an error. An error starts with `!`, or
/// with `file:line: ` under `-file-line-error`, which a line break may split.
fn clean_log(log: &Path) -> Option<String> {
    let bytes = read_file(log).ok()?;
    let error = regex::Regex::new(r"(?m)^(?:!|.*:\d+(?:\r?\n)?: |:?\d+: )").unwrap();
    let text = String::from_utf8_lossy(&bytes);
    if !text.lines().any(|line| line.starts_with("Output written on ")) || error.is_match(&text) {
        return None;
    }
    let joined: Vec<u8> = bytes.into_iter().filter(|b| !matches!(b, b'\n' | b'\r')).collect();
    Some(String::from_utf8_lossy(&joined).into_owned())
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
    let none = || RecorderInputs {
        files: Vec::new(),
        stale: false,
        orphaned: false,
        found: false,
        absent: Vec::new(),
        read: HashSet::new(),
        log: None,
        passed: Vec::new(),
    };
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
        let pdf = Path::new(&name).with_extension("pdf");
        let built = modified(&main_dir.join(&pdf)).max(modified(&live.join(&pdf)));
        return RecorderInputs { orphaned: built.is_some() && built >= newest_tex, ..none() };
    };
    let stale = newest_tex.is_some_and(|t| modified(&fls_path).is_none_or(|m| m < t));
    let Ok(bytes) = read_file(&fls_path) else {
        return none();
    };
    let text = String::from_utf8_lossy(&bytes);
    let mut current_pwd: Option<&str> = None;
    let mut raw_inputs: Vec<(Option<&str>, &str)> = Vec::new();
    let mut raw_outputs: Vec<(Option<&str>, &str)> = Vec::new();
    for line in text.lines() {
        if let Some(dir) = line.strip_prefix("PWD ") {
            let trimmed = dir.trim();
            if !trimmed.is_empty() {
                current_pwd = Some(trimmed);
            }
        } else if let Some(path) = line.strip_prefix("OUTPUT ") {
            let trimmed = path.trim();
            if !trimmed.is_empty() {
                raw_outputs.push((current_pwd, trimmed));
            }
        } else if let Some(path) = line.strip_prefix("INPUT ") {
            let trimmed = path.trim();
            if !trimmed.is_empty() {
                raw_inputs.push((current_pwd, trimmed));
            }
        }
    }
    // A build on an SSH device records the device's folders. The path that
    // names `main` there gives the device's project root, which maps onto
    // this one as SyncTeX maps it.
    let recorded = |line_pwd: Option<&str>, raw: &str| match line_pwd {
        Some(dir) if Path::new(raw).is_relative() && !raw.starts_with('/') => {
            crate::synctex::normalize_recorded(&format!("{dir}/{raw}"))
        }
        _ => crate::synctex::normalize_recorded(raw),
    };
    let device_root = main_canon.strip_prefix(&root_canon).ok().and_then(|rel| {
        let suffix = format!("/{}", rel.to_string_lossy().replace('\\', "/"));
        raw_inputs
            .iter()
            .find_map(|&(line_pwd, raw)| Some(format!("{}/", recorded(line_pwd, raw).strip_suffix(&suffix)?)))
    });
    // Resolve an existing or deleted project-internal path without letting
    // outside-project symlinks or missing non-local paths masquerade as local.
    let resolve_candidate = |candidate: &Path| -> Option<PathBuf> {
        match std::fs::canonicalize(candidate).map(standardize) {
            Ok(canon) => canon.starts_with(&root_canon).then_some(canon),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                let mut existing_ancestor = candidate;
                let mut suffix_parts = Vec::new();
                while let (Some(parent), Some(name)) = (existing_ancestor.parent(), existing_ancestor.file_name()) {
                    suffix_parts.push(name.to_os_string());
                    existing_ancestor = parent;
                    if existing_ancestor.exists() {
                        break;
                    }
                }
                let canon_ancestor = std::fs::canonicalize(existing_ancestor).map(standardize).ok()?;
                if !canon_ancestor.starts_with(&root_canon) {
                    return None;
                }
                let mut resolved = canon_ancestor;
                for part in suffix_parts.into_iter().rev() {
                    resolved.push(part);
                }
                let resolved = crate::workspace_ops::lexical_normalize(&resolved);
                resolved.starts_with(&root_canon).then_some(resolved)
            }
            Err(_) => None,
        }
    };
    let resolve = |line_pwd: Option<&str>, raw: &str| -> Option<PathBuf> {
        let p = Path::new(raw);
        let local_pwd = match line_pwd {
            Some(dir) if Path::new(dir).is_dir() => Some(PathBuf::from(dir)),
            None => Some(main_dir.to_path_buf()),
            Some(_) => None,
        };
        if let Some(pwd) = local_pwd {
            let joined = if p.is_absolute() {
                p.to_path_buf()
            } else {
                crate::workspace_ops::lexical_normalize(&pwd.join(p))
            };
            if let Some(resolved) = resolve_candidate(&joined) {
                return Some(resolved);
            }
        }
        let tail = recorded(line_pwd, raw).strip_prefix(device_root.as_deref()?)?.to_string();
        resolve_candidate(&remote_core::join_relative(&root_canon, &tail))
    };
    let passed = raw_inputs
        .iter()
        .filter(|(_, raw)| raw.contains("/../"))
        .flat_map(|(line_pwd, raw)| {
            // TeX runs in `main_dir`, also where the recorder names a device's folder.
            let pwd = line_pwd.and_then(|dir| std::fs::canonicalize(dir).ok()).map(standardize);
            folders_passed(pwd.as_deref().unwrap_or(main_dir), raw)
        })
        .collect();
    let outputs: HashSet<PathBuf> = raw_outputs
        .into_iter()
        .filter_map(|(line_pwd, raw)| resolve(line_pwd, raw))
        .collect();
    let existing: HashSet<PathBuf> = existing_files
        .iter()
        .filter_map(|p| std::fs::canonicalize(p).map(standardize).ok())
        .collect();
    let live_root = root_canon.join(".pitex-live");
    let git_root = root_canon.join(".git");
    let own_bbl = Path::new(&name).with_extension("bbl");
    let own_bbls = [main_dir.join(&own_bbl), live.join(&own_bbl)];
    let read = raw_inputs
        .iter()
        .map(|(_, raw)| raw.rsplit('/').next().unwrap_or(raw).to_lowercase())
        .collect();
    let mut seen = HashSet::new();
    let mut extras = Vec::new();
    let mut absent = Vec::new();
    for (line_pwd, raw) in raw_inputs {
        let Some(canon) = resolve(line_pwd, raw) else {
            let file = Path::new(raw).file_name().unwrap_or_default();
            let label = file.to_string_lossy().into_owned();
            if has_extension(Path::new(raw), TOOL_OUTPUT_EXTENSIONS)
                && *file != *own_bbl
                && !absent.contains(&label)
            {
                absent.push(label);
            }
            continue;
        };
        if canon.is_dir()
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
        if !canon.is_file() {
            if has_extension(&canon, TOOL_OUTPUT_EXTENSIONS) {
                let label = canon.file_name().unwrap_or_default().to_string_lossy().into_owned();
                if !absent.contains(&label) {
                    absent.push(label);
                }
                continue;
            }
            // A deleted non-tool recorder input (e.g. macro-included `.tex`)
            // stays in `extras` so `layout()` fails export instead of dropping it.
        }
        extras.push(canon);
    }
    // Include recorder-discovered TeX sources in freshness checks so editing
    // a macro-included chapter invalidates `.fls` and `.bbl`.
    let newest_extra_tex = extras
        .iter()
        .filter(|p| has_extension(p, &["tex", "sty", "cls"]))
        .filter_map(modified)
        .max();
    let newest_any_tex = newest_tex.max(newest_extra_tex);
    let stale = stale || newest_any_tex.is_some_and(|t| modified(&fls_path).is_none_or(|m| m < t));
    let orphaned = stale
        && modified(&fls_path.with_extension("pdf"))
            .is_some_and(|pdf| newest_any_tex.is_some_and(|t| pdf >= t));
    // A second bibliography (multibib, chapterbib) is outdated if its relevant
    // `.bib`/`.bst` sources changed after the `.bbl` itself was written or its
    // companion `.aux` names citations missing from that `.bbl`.
    let bib_files: Vec<&PathBuf> = existing_files
        .iter()
        .chain(extras.iter())
        .filter(|p| has_extension(p, &["bib"]))
        .collect();
    let bst_files: Vec<&PathBuf> = existing_files
        .iter()
        .chain(extras.iter())
        .filter(|p| has_extension(p, &["bst"]))
        .collect();
    let built = modified(&fls_path).max(modified(&fls_path.with_extension("fdb_latexmk")));
    let outdated = extras
        .iter()
        .any(|p| has_extension(p, &["bbl"]) && is_secondary_bbl_outdated(p, built, main_dir, &root_canon, &bib_files, &bst_files));
    // The log of the same run closes with its recorder.
    let log_path = fls_path.with_extension("log");
    let same_run = |log: SystemTime, fls: SystemTime| {
        log.duration_since(fls).or_else(|_| fls.duration_since(log)).is_ok_and(|gap| gap.as_secs() < 2)
            && newest_any_tex.is_none_or(|t| log >= t)
    };
    let log = modified(&log_path)
        .zip(modified(&fls_path))
        .filter(|&(log, fls)| same_run(log, fls))
        .and_then(|_| clean_log(&log_path));
    RecorderInputs { files: extras, stale: stale || outdated, orphaned, found: true, absent, read, log, passed }
}

/// Whether BibTeX ran by hand in the folder of `bbl`, where it reads that
/// folder's databases first: its log names the `.aux` without a folder.
/// latexmk changes there too, but puts `main_dir` first on `BIBINPUTS`; its
/// `.fdb_latexmk` then has a rule for the file (R17L-07).
fn ran_beside_aux(bbl: &Path, main_dir: &Path) -> bool {
    let Ok(log) = read_file(&bbl.with_extension("blg")) else { return false };
    let log = String::from_utf8_lossy(&log);
    let Some(aux) = log.lines().find_map(|line| line.strip_prefix("The top-level auxiliary file:")) else {
        return false;
    };
    if aux.contains(['/', '\\']) {
        return false;
    }
    let Ok(relative) = bbl.strip_prefix(main_dir) else { return true };
    let rule = format!("[\"bibtex {}\"]", relative.with_extension("").to_string_lossy().replace('\\', "/"));
    let by_latexmk = std::fs::read_dir(main_dir).into_iter().flatten().flatten().any(|entry| {
        has_extension(&entry.path(), &["fdb_latexmk"])
            && read_file(&entry.path()).is_ok_and(|text| String::from_utf8_lossy(&text).contains(&rule))
    });
    !by_latexmk
}

/// Port of `SubmissionBundle.isSecondaryBBLOutdated` (with the 0.5 s same-batch
/// jitter guard): flags a secondary `.bbl` (`multibib`/`chapterbib`) when a
/// `.bib`/`.bst` its companion `.aux` names changed after the `.bbl` was
/// written (any of `bib_files` and `bst_files` without an `.aux`), or when
/// that `.aux` cites keys missing from the `.bbl`. BibTeX runs in `main_dir`,
/// or beside the `.aux` when latexmk or the user changes there; a file it
/// finds outside `root` is not the project's.
fn is_secondary_bbl_outdated(
    bbl: &Path,
    built: Option<SystemTime>,
    main_dir: &Path,
    root: &Path,
    bib_files: &[&PathBuf],
    bst_files: &[&PathBuf],
) -> bool {
    let modified = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
    let aux_path = bbl.with_extension("aux");
    let aux = read_file(&aux_path).ok().and_then(|b| String::from_utf8(b).ok());

    let capture_lists = |pattern: &str, text: &str| -> Vec<String> {
        let re = regex::Regex::new(pattern).unwrap();
        re.captures_iter(text)
            .flat_map(|cap| {
                cap[1]
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .collect::<Vec<_>>()
            })
            .collect()
    };

    let mut folders = [Some(main_dir), bbl.parent()];
    if ran_beside_aux(bbl, main_dir) {
        folders.reverse();
    }
    let named = |pattern: &str, ext: &str, text: &str| -> Vec<PathBuf> {
        capture_lists(pattern, text)
            .into_iter()
            .map(|name| if name.ends_with(&format!(".{ext}")) { name } else { format!("{name}.{ext}") })
            .filter_map(|name| {
                folders
                    .into_iter()
                    .flatten()
                    .filter_map(|folder| std::fs::canonicalize(folder.join(&name)).map(standardize).ok())
                    .find(|path| path.starts_with(root) && path.is_file())
            })
            .collect()
    };
    let relevant_entries: Vec<PathBuf> = match &aux {
        Some(aux) => {
            let mut files = named(r"\\bibdata\{([^}]*)\}", "bib", aux);
            files.extend(named(r"\\bibstyle\{([^}]*)\}", "bst", aux));
            files
        }
        None => bib_files.iter().chain(bst_files).map(|p| (*p).clone()).collect(),
    };

    let bbl_mod = modified(bbl);
    if let Some(newest_entry) = relevant_entries.iter().filter_map(|p| modified(p)).max() {
        let newer_than_bbl = bbl_mod.is_none_or(|b| newest_entry > b);
        let newer_than_built = built.is_none_or(|b| newest_entry > b);
        let beyond_jitter = bbl_mod.is_none_or(|b| {
            newest_entry
                .duration_since(b)
                .is_ok_and(|d| d > std::time::Duration::from_millis(500))
        });
        if newer_than_bbl && (newer_than_built || beyond_jitter) {
            return true;
        }
    }

    let Some(aux) = aux else { return false };
    let Ok(bbl_bytes) = read_file(bbl) else { return true };
    let bbl_text = String::from_utf8_lossy(&bbl_bytes);
    let entries = bibitem_keys(&bbl_text);
    let control_keys = evidenced_control_keys(bbl, &aux);
    for key in capture_lists(r"\\citation\{([^}]*)\}", &aux) {
        if key == "*" || control_keys.contains(&key) {
            continue;
        }
        // harvard and biblatex write no `\bibitem`: look for the key alone.
        let found = if entries.is_empty() { bbl_text.contains(&format!("{{{key}}}")) } else { entries.contains(&key) };
        if !found {
            return true;
        }
    }
    let abx_cite = regex::Regex::new(r"\\abx@aux@cite\{(\d+)\}\{([^}]+)\}").unwrap();
    for cap in abx_cite.captures_iter(&aux) {
        let key = &cap[2];
        if !bbl_text.contains(&format!("\\entry{{{key}}}")) {
            return true;
        }
    }
    false
}

/// Full submission bundle export for `main` in `root` to `destination`.
/// Fails before writing when an input the sources read cannot ship.
pub fn export(root: &Path, main: &Path, destination: &Path) -> Result<ExportReport, ExportError> {
    let mut resolver = TeXProjectResolver::new();
    let mut inputs = resolver.submission_inputs_in(root, main);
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
    for path in &recorded.files {
        if has_extension(path, &["tex"]) {
            inputs.unflattened.push(path.clone());
        }
        if has_extension(path, &["tex", "sty", "cls"]) && !inputs.sources.contains(path) {
            inputs.sources.push(path.clone());
        }
        inputs.files.push(path.clone());
    }
    let mut passed = recorded.passed.clone();
    // R19M-05 (fonts named by their file) & R19M-09 (`xr` `\externaldocument` `.aux`).
    {
        let root_canon = std::fs::canonicalize(root)
            .map(standardize)
            .unwrap_or_else(|_| standardize(root.to_path_buf()));
        let main_canon = std::fs::canonicalize(main)
            .map(standardize)
            .unwrap_or_else(|_| standardize(main.to_path_buf()));
        let main_dir = main_canon.parent().unwrap_or(&root_canon);
        let mut decl_lines = Vec::new();
        for src in &inputs.sources {
            if let Ok(bytes) = read_file(src) {
                let src_canon = std::fs::canonicalize(src)
                    .map(standardize)
                    .unwrap_or_else(|_| standardize(src.clone()));
                let active_for_decls = active_export_source(&source_text(bytes), src_canon == main_canon, &[]);
                for line in active_for_decls.lines() {
                    if VERBATIM_DECLARATIONS.iter().any(|cmd| line.contains(cmd)) {
                        decl_lines.push(line.to_string());
                    }
                }
            }
        }
        let mut existing_canon: HashSet<PathBuf> = inputs
            .files
            .iter()
            .filter_map(|p| std::fs::canonicalize(p).map(standardize).ok())
            .collect();
        let sources_snapshot = inputs.sources.clone();
        let written_path = regex::Regex::new(r#"[^{}\[\]\\"%\#~=,\r\n]*/\.\./"#).unwrap();
        for src in &sources_snapshot {
            let Ok(bytes) = read_file(src) else { continue };
            let src_canon = std::fs::canonicalize(src)
                .map(standardize)
                .unwrap_or_else(|_| standardize(src.clone()));
            let active = active_export_source(&source_text(bytes), src_canon == main_canon, &decl_lines);
            let fonts = named_fonts(&active, &decl_lines);
            let named = fonts.under_path.iter().map(|font| (font, true));
            for (candidates, needed) in named.chain(fonts.by_name.iter().map(|font| (font, false))) {
                let found = candidates.iter().find_map(|name| font_file(main_dir, name, &root_canon));
                if let Some((path, canon)) = found {
                    if existing_canon.insert(canon) {
                        inputs.files.push(path);
                    }
                } else if let Some(label) = candidates.first().filter(|_| needed) {
                    if !inputs.missing_figures.contains(label) {
                        inputs.missing_figures.push(label.clone());
                    }
                }
            }
            for label in fonts.unresolved {
                if !inputs.missing_figures.contains(&label) {
                    inputs.missing_figures.push(label);
                }
            }
            let src_dir = src.parent().unwrap_or(main_dir);
            for name in written_path.find_iter(&active) {
                // A name may hold spaces, or stand behind a word: `\input a/../b`.
                let name = name.as_str().trim();
                for name in [name, name.split_whitespace().next_back().unwrap_or(name)] {
                    passed.extend([main_dir, src_dir].iter().flat_map(|dir| folders_passed(dir, name)));
                }
            }
            for aux_name in external_documents(&active, &decl_lines) {
                let mut found = None;
                for dir in [main_dir, src_dir] {
                    let path = crate::workspace_ops::lexical_normalize(&dir.join(&aux_name));
                    if let Ok(canon) = std::fs::canonicalize(&path).map(standardize) {
                        if canon.is_file() && canon.starts_with(&root_canon) {
                            found = Some((path, canon));
                            break;
                        }
                    }
                }
                if let Some((path, canon)) = found {
                    if existing_canon.insert(canon) {
                        inputs.files.push(path);
                    }
                } else if !inputs.missing_figures.contains(&aux_name) {
                    inputs.missing_figures.push(aux_name);
                }
            }
        }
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
            "{} cannot be read as text, so the files it reads cannot be collected",
            names.join(", ")
        )));
    }
    let directory = main.parent().unwrap_or(root);
    let (unread_inputs, missing): (Vec<String>, Vec<String>) = inputs
        .missing_inputs
        .iter()
        .filter(|name| !supplied_by_tex(directory, name, &path_env))
        .cloned()
        .partition(|name| recorded.never_asked_for(name));
    if !missing.is_empty() {
        return Err(ExportError::Failed(format!(
            "{} cannot be found in the project",
            missing.join(", ")
        )));
    }
    let mut layout = layout(root, main, &inputs)?;
    let printing = may_print_percent(&layout, &path_env);
    (layout.as_written, layout.main_changes_percent) = (!printing.is_empty(), printing == [layout.main_name.as_str()]);
    let folders: BTreeSet<String> = passed
        .iter()
        .filter(|folder| folder.is_dir())
        .filter_map(|folder| Some(folder.strip_prefix(&layout.base).ok()?.to_string_lossy().replace('\\', "/")))
        .filter(|name| !name.is_empty())
        .collect();
    layout.folders = folders.into_iter().collect();
    let (bbl, uncited) = bbl_bytes(main, root, &inputs.sources, &inputs.files, &path_env)?.unzip();
    let flattened = flatten(&layout, bbl.as_deref(), &path_env);
    let entries = bundle_entries(&layout, flattened.as_deref(), bbl.as_deref())?;
    let decl_lines = collect_verbatim_declarations(&layout);
    let is_tex = |name: &String| has_extension(Path::new(name), &["tex"]) && !layout.listings.contains(name);
    let removed_text = !layout.as_written
        && layout.members.iter().any(|(name, target)| {
            is_tex(name)
                && read_file(target).ok().and_then(|bytes| String::from_utf8(bytes).ok()).is_some_and(|text| {
                    without_unread_text(&text, *name == layout.main_name, &decl_lines).0 != text
                })
        });
    let (mut kept_text, mut kept_comments, mut commented_files) = (Vec::new(), 0, Vec::new());
    for (name, member) in entries.iter().filter(|(name, _)| is_tex(name)) {
        let text = source_text(member.read().map_err(|e| ExportError::Failed(format!("{name}: {e}")))?);
        let (shorter, kept) = without_unread_text(&text, *name == layout.main_name, &decl_lines);
        if kept || shorter != text {
            kept_text.push(name.clone());
        }
        let comments = comment_count(&text, &decl_lines);
        if comments > 0 {
            kept_comments += comments;
            commented_files.push(name.clone());
        }
    }
    write_zip(destination, &entries).map_err(|e| ExportError::Failed(e.to_string()))?;
    let mut missing_figures = inputs.missing_figures;
    missing_figures.extend(layout.external_figures);
    if !recorded.stale {
        missing_figures.extend(recorded.absent);
    }
    // No recorder lists a database, but the shipped `.bbl` replaces it.
    let (databases, unresolved): (Vec<String>, Vec<String>) = inputs.unresolved.into_iter().partition(|name| {
        TeXProjectResolver::reads_database(name) || name.contains("\\jobname.bbl")
    });
    inputs.unresolved = unresolved;
    if bbl.is_none() {
        if recorded.stale || !recorded.found {
            inputs.unresolved.extend(databases);
        } else {
            missing_figures.extend(databases);
        }
    }
    // No recorder of these sources tells which files these read.
    let mut build_first = None;
    if (recorded.stale || !recorded.found) && !inputs.unresolved.is_empty() {
        missing_figures.extend(inputs.unresolved);
        if !recorded.orphaned {
            build_first = Some(if recorded.found { "submission.recorder_stale" } else { "submission.recorder_absent" });
        }
    }
    missing_figures.extend(uncited.into_iter().flatten().map(|key| format!("\\cite{{{key}}}")));
    Ok(ExportReport {
        files: entries.iter().filter(|(_, member)| *member != Member::Folder).count(),
        latexpand: flattened.is_some(),
        missing_figures,
        build_first,
        removed_text,
        kept_text,
        kept_comments,
        commented_files,
        unread_inputs,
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
            unresolved: Vec::new(),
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
            unresolved: Vec::new(),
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
            unresolved: Vec::new(),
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

    /// A command that no list knows and that prints a `%` keeps the rest of its
    /// line; the comments around it go, whatever braces they hold.
    #[test]
    fn a_comment_that_closes_an_otherwise_open_group_is_text() {
        for (source, stripped) in [
            ("\\own{80% rule} text\n", "\\own{80% rule} text\n"),
            ("\\own{80% rule} text % old }\n", "\\own{80% rule} text %\n"),
            ("\\own{80% 70% rule} \\url{a%20b} % old\n", "\\own{80% 70% rule} \\url{a%20b} %\n"),
            ("\\own{80% rule} \\verb|{%| \\path|a%b| % old\n", "\\own{80% rule} \\verb|{%| \\path|a%b| %\n"),
            ("\\own{a% b} and \\own{c% d} % e\n", "\\own{a% b} and \\own{c% d} %\n"),
            ("{\\bf \\own{80% rule}\nmore} % old\n", "{\\bf \\own{80% rule}\nmore} %\n"),
            ("{\\bf \\own{80% rule}} % old\n", "{\\bf \\own{80% rule}} %\n"),
            ("\\own{80%\n% rule} % old\n", "\\own{80%\n% rule} %\n"),
            // Before and after it, comments with braces of their own.
            (
                "{\\bf a % old }\nb} % {\\it c\n% }\n\\own{80% x} % {\n\nd % }\n% e}\n",
                "{\\bf a %\nb} %\n\\own{80% x} %\n\nd %\n",
            ),
            // Ordinary comments with a brace: the text closes its own groups.
            ("a % old {\\bf text\nb % }\n% }\n", "a %\nb %\n"),
            ("\\textbf{a % old}\nb}\n", "\\textbf{a %\nb}\n"),
            ("\\abstract{\n% Old text.}\n\nNew text.}\n", "\\abstract{\n\nNew text.}\n"),
            ("\\newcommand{\\a}{% \\old{x}}\n\n b}\n", "\\newcommand{\\a}{%\n\n b}\n"),
            // An open group of another paragraph is not the comment's.
            ("{\\small\n\na % old }\n", "{\\small\n\na %\n"),
            // Escaped braces and percents, and printed ones, are no groups.
            ("\\{ a % \\}\n", "\\{ a %\n"),
            ("\\{ a % }\n", "\\{ a %\n"),
            ("\\own{80\\% a} \\\\% old }\n", "\\own{80\\% a} \\\\%\n"),
            ("\\own{80\\\\% \\} a}\n", "\\own{80\\\\% \\} a}\n"),
            ("\\verb|{| a % old }\n", "\\verb|{| a %\n"),
            ("\\begin{verbatim}\n{\n\\end{verbatim}\na % old }\n", "\\begin{verbatim}\n{\n\\end{verbatim}\na %\n"),
            // The usual ones that no net is needed for.
            ("\\index{80% rule} % note }\n", "\\index{80% rule} %\n"),
            ("\\href\n{x.org/a%20b}{t} % note\n", "\\href\n{x.org/a%20b}{t} %\n"),
        ] {
            assert_eq!(strip_comments(source), stripped, "{source:?}");
            assert_eq!(strip_comments(stripped), stripped, "not idempotent for {source:?}");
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
        assert!(may_print_percent(&lay, &tool.parent().unwrap().to_string_lossy()).is_empty());
        assert_eq!(may_print_percent(&lay, "/nonexistent"), ["public.sty"], "a style TeX does not know may be the paper's own");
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

    #[test]
    fn r14_win_can_ship_bbl_accepts_fresh_biber_related_and_ids_alias() {
        let dir = TempDir::new("r14-biber-related");
        let bbl = dir.0.join("main.bbl");
        let aux = dir.0.join("main.aux");
        let bcf = dir.0.join("main.bcf");
        std::fs::write(
            &aux,
            "\\relax\n\\abx@aux@cite{0}{orig}\n\\abx@aux@cite{0}{oldkey}\n\\gdef\\@abspage@last{1}\n",
        )
        .unwrap();
        std::fs::write(
            &bcf,
            "<bcf:controlfile><bcf:section number=\"0\">\
             <bcf:citekey order=\"1\">orig</bcf:citekey>\
             <bcf:citekey order=\"2\">oldkey</bcf:citekey>\
             </bcf:section></bcf:controlfile>\n",
        )
        .unwrap();
        std::fs::write(
            &bbl,
            "\\refsection{0}\n\
             \\entry{56bd7107802ebe56c6918992f0608ec6}{misc}{skipbib=true}\n\\endentry\n\
             \\entry{orig}{article}{}\n\\endentry\n\
             \\entry{aliased}{article}{}\n\\endentry\n\
             \\endrefsection\n",
        )
        .unwrap();
        assert!(
            can_ship_bbl(&bbl, None, true),
            "fresh Biber .bbl with related/ids was rejected by can_ship_bbl"
        );
    }

    #[test]
    fn r14l01_bbl_provenance_biber_features_bibtex_wildcards_and_stale_aux() {
        use std::time::Duration;
        let write_aged = |path: &Path, text: &str, age_secs: u64| {
            if let Some(p) = path.parent() {
                std::fs::create_dir_all(p).unwrap();
            }
            std::fs::write(path, text).unwrap();
            let t = SystemTime::now() - Duration::from_secs(age_secs);
            std::fs::File::options()
                .write(true)
                .open(path)
                .unwrap()
                .set_modified(t)
                .unwrap();
        };

        // 1. biblatex(backend=bibtex) has \abx@aux@cite in .aux and NO .bcf -> must not be classified as Biber.
        let d_blx = TempDir::new("r14l01-biblatex-bibtex");
        write_aged(&d_blx.0.join("main.tex"), "\\documentclass{article}\\usepackage[backend=bibtex]{biblatex}\\begin{document}\\cite{a}\\end{document}\n", 100);
        write_aged(&d_blx.0.join("main.aux"), "\\bibdata{main-blx,refs}\n\\citation{biblatex-control}\n\\citation{a}\n\\abx@aux@cite{0}{a}\n\\gdef\\@abspage@last{1}\n", 50);
        write_aged(&d_blx.0.join("main.blg"), "This is BibTeX, Version 0.99d\n", 50);
        write_aged(&d_blx.0.join("main.bbl"), "\\refsection{0}\n\\entry{a}{book}{}\n\\endentry\n\\endrefsection\n", 50);
        let tex_t = std::fs::metadata(d_blx.0.join("main.tex")).unwrap().modified().ok();
        assert!(can_ship_bbl_checked(&d_blx.0.join("main.bbl"), tex_t, None, tex_t, true));

        // 2. Stale .aux/.bcf after editing main.tex must NEVER ship even when main.bbl is touched/edited newer.
        let d_stale = TempDir::new("r14l01-stale-aux");
        write_aged(&d_stale.0.join("main.tex"), "\\cite{b}\n", 20);
        write_aged(&d_stale.0.join("main.aux"), "\\abx@aux@cite{0}{a}\n\\gdef\\@abspage@last{1}\n", 50);
        write_aged(&d_stale.0.join("main.bcf"), "<bcf:controlfile><bcf:section number=\"0\"><bcf:citekey order=\"1\">a</bcf:citekey></bcf:section></bcf:controlfile>", 50);
        write_aged(&d_stale.0.join("main.bbl"), "\\refsection{0}\n\\entry{a}{book}{}\n\\endentry\n\\endrefsection\n", 10);
        let tex_t = std::fs::metadata(d_stale.0.join("main.tex")).unwrap().modified().ok();
        assert!(
            !can_ship_bbl_checked(&d_stale.0.join("main.bbl"), tex_t, None, tex_t, true),
            "touched stale .bbl must not ship when .aux/.bcf predate main.tex"
        );

        // 3. Hand-edited Biber .bbl: XML-escaped keys, crossref, related (skipbib=true), ids (\keyalias), @set, 0 citations, fresh *.
        let bcf = "<bcf:controlfile><bcf:section number=\"0\">\
            <bcf:citekey order=\"1\">paper1</bcf:citekey>\
            <bcf:citekey order=\"2\">amp&amp;key</bcf:citekey>\
            <bcf:citekey order=\"3\">oldkey</bcf:citekey>\
            <bcf:citekey order=\"4\">myset</bcf:citekey>\
            </bcf:section></bcf:controlfile>";
        let aux = "\\abx@aux@cite{0}{paper1}\n\\abx@aux@cite{0}{amp&key}\n\\abx@aux@cite{0}{oldkey}\n\\abx@aux@cite{0}{myset}\n";
        let bbl = "\\refsection{0}\n\
            \\entry{proc1}{proceedings}{}\n\\true{crossrefsource}\n\\endentry\n\
            \\entry{paper1}{inproceedings}{}\n\\strng{crossref}{proc1}\n\\endentry\n\
            \\entry{56bd71}{misc}{skipbib=true}\n\\endentry\n\
            \\entry{amp&key}{article}{}\n\\endentry\n\
            \\entry{aliased}{article}{}\n\\endentry\n\
            \\keyalias{oldkey}{aliased}\n\
            \\entry{myset}{set}{}\n\\set{m1}\n\\endentry\n\
            \\entry{m1}{article}{}\n\\inset{myset}\n\\endentry\n\
            \\endrefsection\n";
        assert!(biber_citations_match_checked(bcf, aux, bbl, false));
        assert!(biber_citations_match_checked(
            "<bcf:controlfile><bcf:section number=\"0\"></bcf:section></bcf:controlfile>",
            "",
            "\\refsection{0}\n\\endrefsection\n",
            false
        ));
        let star_bcf = "<bcf:controlfile><bcf:section number=\"0\"><bcf:citekey order=\"1\">*</bcf:citekey></bcf:section></bcf:controlfile>";
        assert!(biber_citations_match_checked(star_bcf, "", "\\refsection{0}\n\\entry{a}{book}{}\n\\endentry\n\\endrefsection\n", true));
        assert!(!biber_citations_match_checked(star_bcf, "", "\\refsection{0}\n\\entry{a}{book}{}\n\\endentry\n\\endrefsection\n", false));

        // 4. !fresh BibTeX: rejects \citation{*} and matches actual \bibitem declarations (not raw `{key}` substrings).
        let no_controls = HashSet::new();
        assert!(!bibtex_citations_match(
            "\\citation{*}\n",
            "\\begin{thebibliography}{1}\n\\bibitem{a} A.\n\\end{thebibliography}\n",
            false,
            &no_controls,
        ));
        assert!(
            !bibtex_citations_match(
                "\\citation{foo}\n",
                "\\begin{thebibliography}{1}\n\\bibitem{bar} Title {foo}.\n\\end{thebibliography}\n",
                false,
                &no_controls,
            ),
            "raw {{foo}} in title must not satisfy \\citation{{foo}}"
        );
        assert!(bibtex_citations_match(
            "\\citation{foo}\n",
            "\\begin{thebibliography}{1}\n\\bibitem[{Smith [2020]}]{foo} Title.\n\\end{thebibliography}\n",
            false,
            &no_controls,
        ));
    }

    #[test]
    fn r14l04_export_excludes_existing_files_inside_iffalse() {
        let dir = TempDir::new("r14l04-iffalse");
        let main = dir.0.join("main.tex");
        std::fs::write(
            &main,
            "\\documentclass{article}\n\\usepackage{graphicx}\n\\begin{document}\n\\iffalse\n\\input{draft}\n\\includegraphics{secret}\n\\bibliography{private}\n\\else\n\\input{live}\n\\fi\n\\end{document}\n",
        )
        .unwrap();
        std::fs::write(dir.0.join("draft.tex"), "TOP SECRET DRAFT TEXT\n").unwrap();
        std::fs::write(dir.0.join("secret.pdf"), "%PDF-secret").unwrap();
        std::fs::write(dir.0.join("private.bib"), "@misc{s, title={SECRET BIB}}\n").unwrap();
        std::fs::write(dir.0.join("live.tex"), "Published text.\n").unwrap();

        let inputs = TeXProjectResolver::new().submission_inputs(&main);
        let names: Vec<String> = inputs
            .files
            .iter()
            .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
            .collect();
        assert!(names.contains(&"live.tex".to_string()), "{names:?}");
        assert!(!names.contains(&"draft.tex".to_string()), "draft.tex leaked: {names:?}");
        assert!(!names.contains(&"secret.pdf".to_string()), "secret.pdf leaked: {names:?}");
        assert!(!names.contains(&"private.bib".to_string()), "private.bib leaked: {names:?}");

        let lay = layout(&dir.0, &main, &inputs).unwrap();
        let path_env = std::env::var("PATH").unwrap_or_default();
        if let Some(flat) = flatten(&lay, None, &path_env) {
            assert!(!flat.contains("TOP SECRET DRAFT TEXT"), "latexpand leaked draft.tex:\n{flat}");
            assert!(flat.contains("Published text."), "{flat}");
        }
    }

    #[test]
    fn r14l05_extended_catcode_forms_preserve_printed_percent() {
        for (src, label) in [
            ("\\catcode037=12\n50% increase\n", "leading zero dec"),
            ("\\catcode+'045=12\n50% increase\n", "plus + leading zero oct"),
            ("\\catcode\"0025=12\n50% increase\n", "leading zero hex"),
            ("\\catcode`^^25=12\n50% increase\n", "caret hex"),
            ("\\catcode\\percentCode=12\n50% increase\n", "macro code"),
            ("\\catcode`%=12\n50% increase\n", "backtick raw percent"),
        ] {
            assert_eq!(strip_comments(src), src, "{label} lost printed percent text");
        }
        // Unrelated catcode changes still strip comments.
        assert_eq!(
            strip_comments("\\catcode64=11\nHi % drop\n"),
            "\\catcode64=11\nHi %\n"
        );
        assert_eq!(
            strip_comments("\\catcode`\\@=11\nHi % drop\n"),
            "\\catcode`\\@=11\nHi %\n"
        );
    }

    #[test]
    fn r14l06_fls_multi_pwd_missing_input_edited_macro_tex_and_outside_bib() {
        use std::time::Duration;
        let write_aged = |path: &Path, bytes: &[u8], age_secs: u64| {
            if let Some(p) = path.parent() {
                std::fs::create_dir_all(p).unwrap();
            }
            std::fs::write(path, bytes).unwrap();
            let t = SystemTime::now() - Duration::from_secs(age_secs);
            std::fs::File::options()
                .write(true)
                .open(path)
                .unwrap()
                .set_modified(t)
                .unwrap();
        };

        // 7a: Deleted non-tool recorder-only input must fail export instead of silently skipping.
        {
            let dir = TempDir::new("r14l06-missing-fls");
            write_aged(&dir.0.join("main.tex"), b"\\documentclass{article}\\begin{document}\\def\\f{gone.tex}\\input{\\f}\\end{document}\n", 100);
            let fls = format!("PWD {}\nINPUT main.tex\nINPUT ./gone.tex\nOUTPUT main.pdf\n", dir.0.display());
            write_aged(&dir.0.join("main.fls"), fls.as_bytes(), 50);
            let err = export(&dir.0, &dir.0.join("main.tex"), &dir.0.join("out.zip")).unwrap_err();
            assert!(matches!(err, ExportError::Failed(ref msg) if msg.contains("gone.tex")), "{err:?}");
        }

        // 7b: Editing a macro-included `.tex` after build invalidates `.fls` and refuses stale export.
        {
            let dir = TempDir::new("r14l06-edited-macro");
            write_aged(&dir.0.join("main.tex"), b"\\documentclass{article}\\begin{document}\\def\\d{sec}\\input{\\d/ch}\\end{document}\n", 100);
            let fls = format!("PWD {}\nINPUT main.tex\nINPUT sec/ch.tex\nOUTPUT main.pdf\n", dir.0.display());
            write_aged(&dir.0.join("main.fls"), fls.as_bytes(), 50);
            write_aged(&dir.0.join("sec/ch.tex"), b"\\includegraphics{newfig}\n", 10);
            let err = export(&dir.0, &dir.0.join("main.tex"), &dir.0.join("out.zip")).unwrap_err();
            assert!(matches!(err, ExportError::Failed(ref msg) if msg.contains("sec/ch.tex")), "{err:?}");
        }

        // 7c: Outside-root required non-figure file (../shared.bib) fails layout() instead of silent drop.
        {
            let dir = TempDir::new("r14l06-outside-bib");
            let proj = dir.0.join("proj");
            std::fs::create_dir_all(&proj).unwrap();
            std::fs::write(dir.0.join("shared.bib"), "@book{a,title={A}}\n").unwrap();
            std::fs::write(proj.join("main.tex"), "\\documentclass{article}\\begin{document}\\cite{a}\\bibliography{../shared}\\end{document}\n").unwrap();
            let err = export(&proj, &proj.join("main.tex"), &dir.0.join("out.zip")).unwrap_err();
            assert!(matches!(err, ExportError::Failed(ref msg) if msg.contains("shared.bib")), "{err:?}");
        }

        // 7d: Multi-PWD `.fls` retains inputs recorded under earlier `PWD` lines.
        {
            let dir = TempDir::new("r14l06-multi-pwd");
            write_aged(&dir.0.join("main.tex"), b"\\documentclass{article}\\begin{document}Hi\\end{document}\n", 100);
            write_aged(&dir.0.join("dir1/extra1.csv"), b"1,2\n", 100);
            write_aged(&dir.0.join("dir2/extra2.csv"), b"3,4\n", 100);
            let fls = format!(
                "PWD {}\nINPUT extra1.csv\nPWD {}\nINPUT extra2.csv\n",
                dir.0.join("dir1").display(),
                dir.0.join("dir2").display()
            );
            write_aged(&dir.0.join("main.fls"), fls.as_bytes(), 50);
            let rec = fls_extra_inputs(&dir.0.join("main.tex"), &dir.0, &[dir.0.join("main.tex")], &[dir.0.join("main.tex")]);
            let names: Vec<String> = rec.files.iter().filter_map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned())).collect();
            assert!(names.contains(&"extra1.csv".to_string()), "{names:?}");
            assert!(names.contains(&"extra2.csv".to_string()), "{names:?}");
        }
    }

    #[test]
    fn r14l13_utf8_bom_preserves_magic_comment_in_strip_comments() {
        let src = "\u{FEFF}% !TEX program = xelatex\n\\documentclass{article}\n% drop me\n";
        let stripped = strip_comments(src);
        assert_eq!(stripped, "\u{FEFF}% !TEX program = xelatex\n\\documentclass{article}\n");
        assert_eq!(strip_comments(&stripped), stripped);

        let plain = "\u{FEFF}% plain comment\n\\documentclass{article} % tail\n";
        assert_eq!(strip_comments(plain), "\\documentclass{article} %\n");
    }

    #[test]
    fn r14l01_rejects_stale_bbl_after_tex_pass_with_bblrerun_or_newer_bcf() {
        let write_aged = |path: &Path, bytes: &[u8], age_secs: u64| {
            if let Some(p) = path.parent() {
                std::fs::create_dir_all(p).unwrap();
            }
            std::fs::write(path, bytes).unwrap();
            let t = SystemTime::now() - std::time::Duration::from_secs(age_secs);
            std::fs::File::options()
                .write(true)
                .open(path)
                .unwrap()
                .set_modified(t)
                .unwrap();
        };
        let stale_bbl = b"\\refsection{0}\n\\entry{a}{article}{}\n\\endentry\n\\endrefsection\n";
        let md5 = gtk4::glib::compute_checksum_for_data(gtk4::glib::ChecksumType::Md5, stale_bbl).unwrap();
        let bcf_b = "<bcf:controlfile><bcf:section number=\"0\"><bcf:citekey order=\"1\">b</bcf:citekey></bcf:section></bcf:controlfile>\n";

        // 1. Biber-then-pdflatex: bbl <= blg AND mdfivesum matches, but aux records bblrerun.
        {
            let dir = TempDir::new("r14l01-biber-then-tex");
            write_aged(&dir.0.join("main.tex"), b"\\cite{b}\n", 30);
            write_aged(&dir.0.join("main.bbl"), stale_bbl, 20);
            write_aged(&dir.0.join("main.blg"), b"INFO - This is Biber 2.19\n", 20);
            let aux = format!(
                "\\relax\n\\abx@aux@read@bbl@mdfivesum{{{md5}}}\n\\abx@aux@read@bblrerun\n\\abx@aux@cite{{0}}{{b}}\n\\gdef\\@abspage@last{{1}}\n"
            );
            write_aged(&dir.0.join("main.aux"), aux.as_bytes(), 10);
            write_aged(&dir.0.join("main.bcf"), bcf_b.as_bytes(), 10);
            let tex_t = std::fs::metadata(dir.0.join("main.tex")).unwrap().modified().ok();
            assert!(!can_ship_bbl(&dir.0.join("main.bbl"), tex_t, true));
        }

        // 2. Hand-edited stale Biber bbl (bbl > blg) + single pdflatex (mdfivesum matches + bblrerun).
        {
            let dir = TempDir::new("r14l01-hand-edit-bblrerun");
            write_aged(&dir.0.join("main.blg"), b"INFO - This is Biber 2.19\n", 60);
            write_aged(&dir.0.join("main.tex"), b"\\cite{b}\n", 30);
            write_aged(&dir.0.join("main.bbl"), stale_bbl, 20);
            let aux = format!(
                "\\relax\n\\abx@aux@read@bbl@mdfivesum{{{md5}}}\n\\abx@aux@read@bblrerun\n\\abx@aux@cite{{0}}{{b}}\n\\gdef\\@abspage@last{{1}}\n"
            );
            write_aged(&dir.0.join("main.aux"), aux.as_bytes(), 10);
            write_aged(&dir.0.join("main.bcf"), bcf_b.as_bytes(), 10);
            let tex_t = std::fs::metadata(dir.0.join("main.tex")).unwrap().modified().ok();
            assert!(!can_ship_bbl(&dir.0.join("main.bbl"), tex_t, true));
        }

        // 3. Missing .blg, stale Biber bbl newer than .tex but older than .bcf citing b.
        {
            let dir = TempDir::new("r14l01-missing-blg-older-bbl");
            write_aged(&dir.0.join("main.tex"), b"\\cite{b}\n", 30);
            write_aged(&dir.0.join("main.bbl"), stale_bbl, 20);
            write_aged(
                &dir.0.join("main.aux"),
                b"\\relax\n\\abx@aux@cite{0}{b}\n\\gdef\\@abspage@last{1}\n",
                10,
            );
            write_aged(&dir.0.join("main.bcf"), bcf_b.as_bytes(), 10);
            let tex_t = std::fs::metadata(dir.0.join("main.tex")).unwrap().modified().ok();
            assert!(!can_ship_bbl(&dir.0.join("main.bbl"), tex_t, true));
        }

        // 4. biblatex(backend=bibtex) / BibTeX: bibtex-then-pdflatex (bbl <= blg, aux cites b).
        {
            let dir = TempDir::new("r14l01-bibtex-then-tex");
            write_aged(&dir.0.join("main.tex"), b"\\cite{b}\n", 30);
            write_aged(&dir.0.join("main.bbl"), b"\\entry{a}{article}{}\n\\endentry\n", 20);
            write_aged(&dir.0.join("main.blg"), b"This is BibTeX, Version 0.99d\n", 20);
            write_aged(
                &dir.0.join("main.aux"),
                b"\\relax\n\\citation{biblatex-control}\n\\citation{b}\n\\abx@aux@read@bblrerun\n\\gdef\\@abspage@last{1}\n",
                10,
            );
            let tex_t = std::fs::metadata(dir.0.join("main.tex")).unwrap().modified().ok();
            assert!(!can_ship_bbl(&dir.0.join("main.bbl"), tex_t, true));
        }
    }

    #[test]
    fn r15_strip_comments_preserves_href_opt_luacode_expl3_and_macro_catcode() {
        let href = "\\href[pdfnewwindow=true]{https://example.com/a%20b}{link} % drop\n";
        assert_eq!(
            strip_comments(href),
            "\\href[pdfnewwindow=true]{https://example.com/a%20b}{link} %\n"
        );
        let luacode = "\\begin{luacode*}\nlocal x = a % 2\n\\end{luacode*}\n% drop\n";
        assert_eq!(
            strip_comments(luacode),
            "\\begin{luacode*}\nlocal x = a % 2\n\\end{luacode*}\n"
        );
        for src in [
            "\\ExplSyntaxOn\n\\char_set_catcode_other:N \\%\n50% real\n",
            "\\cctab_begin:N \\c_other_cctab\n50% real\n",
            "\\catcodetable 1\n50% real\n",
            "\\catcode3\\seven=12\n50% real\n",
            "\\catcode3%comment\n7=12\n50% real\n",
        ] {
            assert_eq!(strip_comments(src), src, "must preserve: {src}");
        }
    }

    #[test]
    fn r15_biber_xref_keyalias_and_per_section_wildcard() {
        // Real Biber xref: `\true{xrefsource}` + `\strng{xref}{parent}` + `dataonly=true`.
        let xref_bbl = "\
\\refsection{0}
\\entry{child}{article}{}
  \\strng{xref}{parent}
\\endentry
\\entry{parent}{collection}{}
  \\true{xrefsource}
\\endentry
\\entry{data}{misc}{dataonly=true}
\\endentry
\\endrefsection
";
        let xref_bcf = "<bcf:controlfile><bcf:section number=\"0\"><bcf:citekey order=\"1\">child</bcf:citekey></bcf:section></bcf:controlfile>";
        assert!(biber_citations_match(xref_bcf, "", xref_bbl));

        // `\keyalias{oldalias}{target}`: accepted when `oldalias` is requested, rejected when removed.
        let alias_bbl = "\
\\refsection{0}
\\entry{target}{article}{}
\\endentry
\\keyalias{oldalias}{target}
\\endrefsection
";
        let bcf_with_alias = "<bcf:controlfile><bcf:section number=\"0\"><bcf:citekey order=\"1\">oldalias</bcf:citekey></bcf:section></bcf:controlfile>";
        let bcf_without_alias = "<bcf:controlfile><bcf:section number=\"0\"></bcf:section></bcf:controlfile>";
        assert!(biber_citations_match(bcf_with_alias, "", alias_bbl));
        assert!(!biber_citations_match(bcf_without_alias, "", alias_bbl));

        // `\nocite{*}` in section 0 must not exempt stale entries in section 1.
        let multi_bbl = "\
\\refsection{0}
\\entry{a}{article}{}
\\endentry
\\endrefsection
\\refsection{1}
\\entry{stale}{article}{}
\\endentry
\\endrefsection
";
        let multi_bcf = "<bcf:controlfile><bcf:section number=\"0\"><bcf:citekey order=\"1\">*</bcf:citekey></bcf:section><bcf:section number=\"1\"></bcf:section></bcf:controlfile>";
        assert!(!biber_citations_match_checked(multi_bcf, "", multi_bbl, true));
    }

    #[test]
    fn r15_revtex_and_ieeetran_control_keys_and_hand_edited_bib_rule() {
        let write_aged = |path: &Path, bytes: &[u8], age_secs: u64| {
            std::fs::write(path, bytes).unwrap();
            let t = SystemTime::now() - std::time::Duration::from_secs(age_secs);
            std::fs::File::options()
                .write(true)
                .open(path)
                .unwrap()
                .set_modified(t)
                .unwrap();
        };

        // REVTeX fresh build with control citations + mainNotes.bib: accepted.
        let revtex = TempDir::new("r15w01-revtex");
        write_aged(&revtex.0.join("main.tex"), b"\\cite{a}\n", 30);
        write_aged(
            &revtex.0.join("mainNotes.bib"),
            b"@CONTROL{REVTEX42Control}\n@CONTROL{apsrev42Control,author=\"08\"}\n",
            25,
        );
        write_aged(
            &revtex.0.join("main.bbl"),
            b"\\begin{thebibliography}{1}\n\\bibitem{a} A.\n\\end{thebibliography}\n",
            20,
        );
        write_aged(
            &revtex.0.join("main.blg"),
            b"This is BibTeX, Version 0.99d\ncontrol{REVTEX42Control}\ncontrol{apsrev42Control}\n",
            20,
        );
        write_aged(
            &revtex.0.join("main.aux"),
            b"\\citation{REVTEX42Control}\n\\citation{apsrev42Control}\n\\citation{a}\n\\bibdata{mainNotes,refs}\n\\gdef\\@abspage@last{1}\n",
            10,
        );
        let tex_t = std::fs::metadata(revtex.0.join("main.tex")).unwrap().modified().ok();
        assert!(can_ship_bbl(&revtex.0.join("main.bbl"), tex_t, true));

        // Real missing key beside REVTeX controls must still be rejected.
        write_aged(
            &revtex.0.join("main.aux"),
            b"\\citation{REVTEX42Control}\n\\citation{a}\n\\citation{missing}\n\\bibdata{mainNotes,refs}\n\\gdef\\@abspage@last{1}\n",
            10,
        );
        assert!(!can_ship_bbl(&revtex.0.join("main.bbl"), tex_t, true));

        // IEEEtran fresh build with BST control key evidenced by `.blg`: accepted.
        let ieee = TempDir::new("r15w01-ieee");
        write_aged(&ieee.0.join("main.tex"), b"\\bstctlcite{IEEEexample:BSTcontrol}\\cite{a}\n", 30);
        write_aged(
            &ieee.0.join("main.bbl"),
            b"\\begin{thebibliography}{1}\n\\bibitem{a} A.\n\\end{thebibliography}\n",
            20,
        );
        write_aged(
            &ieee.0.join("main.blg"),
            b"This is BibTeX, Version 0.99d\n** IEEEtran BST control entry \"IEEEexample:BSTcontrol\" detected.\n",
            20,
        );
        write_aged(
            &ieee.0.join("main.aux"),
            b"\\citation{IEEEexample:BSTcontrol}\n\\citation{a}\n\\gdef\\@abspage@last{1}\n",
            10,
        );
        let ieee_tex_t = std::fs::metadata(ieee.0.join("main.tex")).unwrap().modified().ok();
        assert!(can_ship_bbl(&ieee.0.join("main.bbl"), ieee_tex_t, true));

        // R15L-03: hand-edited `.bbl` + newer `.bib` + bare `pdflatex` (no fdb_latexmk) -> rejected;
        // once `main.fdb_latexmk` is at least as new as `.bib` -> accepted.
        let r03 = TempDir::new("r15l03-hand-edited-bib");
        write_aged(&r03.0.join("main.tex"), b"\\cite{a}\n", 60);
        write_aged(&r03.0.join("main.blg"), b"This is BibTeX, Version 0.99d\n", 50);
        write_aged(
            &r03.0.join("main.bbl"),
            b"\\begin{thebibliography}{1}\n\\bibitem{a} HandEdited.\n\\end{thebibliography}\n",
            40,
        );
        write_aged(&r03.0.join("refs.bib"), b"@article{a, title={New}}\n", 20);
        write_aged(
            &r03.0.join("main.aux"),
            b"\\citation{a}\n\\gdef\\@abspage@last{1}\n",
            10,
        );
        let t_tex = std::fs::metadata(r03.0.join("main.tex")).unwrap().modified().ok();
        let t_bib = std::fs::metadata(r03.0.join("refs.bib")).unwrap().modified().ok();
        assert!(!can_ship_bbl_checked(&r03.0.join("main.bbl"), t_tex, t_bib, t_tex.max(t_bib), false));
        write_aged(&r03.0.join("main.fdb_latexmk"), b"# fdb\n", 10);
        assert!(can_ship_bbl_checked(&r03.0.join("main.bbl"), t_tex, t_bib, t_tex.max(t_bib), false));
    }

    #[test]
    fn r15_secondary_bbl_outdated_after_bare_pdflatex_or_missing_citation() {
        let dir = TempDir::new("r15l04-secondary");
        let write_aged = |path: &Path, bytes: &[u8], age_secs: u64| {
            std::fs::write(path, bytes).unwrap();
            let t = SystemTime::now() - std::time::Duration::from_secs(age_secs);
            std::fs::File::options()
                .write(true)
                .open(path)
                .unwrap()
                .set_modified(t)
                .unwrap();
        };
        let sec_bbl = dir.0.join("sec.bbl");
        let sec_aux = dir.0.join("sec.aux");
        let refs_bib = dir.0.join("refs.bib");
        let fls = dir.0.join("main.fls");
        write_aged(&sec_bbl, b"\\begin{thebibliography}{1}\n\\bibitem{a} A.\n\\end{thebibliography}\n", 40);
        write_aged(&sec_aux, b"\\citation{a}\n\\bibdata{refs}\n", 10);
        write_aged(&refs_bib, b"@article{a, title={Updated}}\n", 20);
        write_aged(&fls, b"INPUT sec.bbl\n", 5);
        let built = std::fs::metadata(&fls).unwrap().modified().ok();
        // Even though `main.fls` is newer than `refs.bib`, `refs.bib` is >0.5s newer than `sec.bbl`.
        assert!(is_secondary_bbl_outdated(&sec_bbl, built, &dir.0, &dir.0, &[&refs_bib], &[]));

        // Fresh timestamps, but `sec.aux` cites `b` which is missing from `sec.bbl`.
        write_aged(&refs_bib, b"@article{a, title={Old}}\n", 50);
        write_aged(&sec_aux, b"\\citation{a,b}\n\\bibdata{refs}\n", 10);
        assert!(is_secondary_bbl_outdated(&sec_bbl, built, &dir.0, &dir.0, &[&refs_bib], &[]));
    }

    #[test]
    fn r16l09_missing_keys_are_read_from_either_log() {
        let log = "Warning--I didn't find a database entry for \"lost\"\nWarning--I didn't find a database entry for \"lost\"\n\
                   [12] Biber.pm:131> WARN - I didn't find a database entry for 'o'neil:20' (section 0)\n";
        assert_eq!(keys_without_entry(log), ["lost", "o'neil:20"]);
        assert!(keys_without_entry("This is BibTeX\nWarning--empty year in lost\n").is_empty());
    }

    /// R16L-10, 11, 12: which databases, keys and control entries decide
    /// whether a second bibliography is current.
    #[test]
    fn r16_secondary_bbl_is_checked_against_what_its_aux_names() {
        let dir = TempDir::new("r16l10-secondary");
        let root = std::fs::canonicalize(&dir.0).unwrap();
        let write_aged = |name: &str, text: &str, age_secs: u64| {
            let path = root.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, text).unwrap();
            let time = SystemTime::now() - std::time::Duration::from_secs(age_secs);
            std::fs::File::options().write(true).open(path).unwrap().set_modified(time).unwrap();
        };
        let main_bib = root.join("refs.bib");
        // Only the main paper's database is known from the sources.
        let outdated = || {
            let built = std::fs::metadata(root.join("main.fls")).unwrap().modified().ok();
            is_secondary_bbl_outdated(&root.join("s.bbl"), built, &root, &root, &[&main_bib], &[])
        };
        write_aged("main.fls", "", 30);
        write_aged("s.bbl", "\\begin{thebibliography}{1}\n\\bibitem{b} {BERT} and {a}.\n\\end{thebibliography}\n", 40);
        write_aged("s.aux", "\\citation{b}\n\\bibstyle{own}\n\\bibdata{lists/other,shared}\n", 30);
        write_aged("lists/other.bib", "@misc{b}", 50);
        write_aged("own.bst", "", 50);

        write_aged("refs.bib", "@misc{a}", 10);
        assert!(!outdated(), "the main database is not this bibliography's");
        write_aged("lists/other.bib", "@misc{b}", 10);
        assert!(outdated(), "its own database is newer");
        write_aged("lists/other.bib", "@misc{b}", 50);
        write_aged("own.bst", "", 10);
        assert!(outdated(), "its own style is newer");
        write_aged("own.bst", "", 50);

        // R16L-11: `{BERT}` in a title is no entry.
        write_aged("s.aux", "\\citation{b,BERT}\n\\bibdata{lists/other}\n", 30);
        assert!(outdated(), "BERT was never typeset");
        // harvard writes no \\bibitem.
        write_aged("s.bbl", "\\harvarditem{Doe}{2025}{b}\n", 40);
        write_aged("s.aux", "\\citation{b}\n\\bibdata{lists/other}\n", 30);
        assert!(!outdated(), "harvard");

        // R16L-12: the IEEEtran control entry prints nothing.
        write_aged("s.bbl", "\\begin{thebibliography}{1}\n\\bibitem{b} B.\n\\end{thebibliography}\n", 40);
        write_aged("s.aux", "\\citation{settings}\n\\citation{b}\n\\bibdata{lists/other}\n", 30);
        assert!(outdated(), "nothing says `settings` is a control entry");
        write_aged("s.blg", "** IEEEtran BST control entry \"settings\" detected.\n", 40);
        assert!(!outdated(), "IEEEtran control entry");

        // `latexmk -bibtex` runs BibTeX beside a chapter's `.aux`.
        write_aged("chapters/ch1.bbl", "\\begin{thebibliography}{1}\n\\bibitem{c} C.\n\\end{thebibliography}\n", 40);
        write_aged("chapters/ch1.aux", "\\citation{c}\n\\bibdata{own}\n", 30);
        write_aged("chapters/own.bib", "@misc{c}", 10);
        let built = std::fs::metadata(root.join("main.fls")).unwrap().modified().ok();
        assert!(is_secondary_bbl_outdated(&root.join("chapters/ch1.bbl"), built, &root, &root, &[&main_bib], &[]));

        // Without an `.aux` any changed database counts, as before.
        std::fs::remove_file(root.join("s.aux")).unwrap();
        assert!(outdated());
    }

    #[test]
    fn r23d03_unless_without_unread_text_strips_dead_and_keeps_active_and_guards() {
        // Active `\unless\iffalse` (including with intervening comments) stays intact and is not flagged as `kept`.
        let uf = "\\documentclass{article}\n\\begin{document}\nA \\unless\\iffalse ACTIVE \\fi B\n\\end{document}\n";
        assert_eq!(without_unread_text(uf, true, &[]), (uf.to_string(), false));
        let uf_comment = "\\documentclass{article}\n\\begin{document}\nA \\unless % flip\n  \\iffalse ACTIVE \\fi B\n\\end{document}\n";
        assert_eq!(without_unread_text(uf_comment, true, &[]), (uf_comment.to_string(), false));

        // Dead `\unless\iftrue ... \else ... \fi` and `\unless\iftrue ... \fi` strip only the dead branch.
        let ut_else = "\\documentclass{article}\n\\begin{document}\n\\unless\\iftrue\nSECRET DRAFT\n\\else\nLIVE TEXT\n\\fi\n\\end{document}\n";
        let (stripped, kept) = without_unread_text(ut_else, true, &[]);
        assert!(!kept);
        assert!(!stripped.contains("SECRET DRAFT"), "{stripped}");
        assert!(stripped.contains("LIVE TEXT"), "{stripped}");
        assert_eq!(without_unread_text(&stripped, true, &[]), (stripped.clone(), false));

        let ut_only = "\\documentclass{article}\n\\begin{document}\n\\unless % flip\n\\iftrue\nSECRET ONLY\n\\fi\nKEEP\n\\end{document}\n";
        let (stripped_only, kept_only) = without_unread_text(ut_only, true, &[]);
        assert!(!kept_only);
        assert!(!stripped_only.contains("SECRET ONLY"), "{stripped_only}");
        assert!(stripped_only.contains("KEEP"), "{stripped_only}");
        assert_eq!(without_unread_text(&stripped_only, true, &[]), (stripped_only.clone(), false));

        // Guards against `\expandafter` and redefined `\iftrue` / `\unless` keep the text and flag `kept`.
        for guarded in [
            "\\documentclass{article}\n\\begin{document}\n\\def\\t{x}\n\\expandafter\\unless\\iftrue KEEP \\fi\n\\end{document}\n",
            "\\documentclass{article}\n\\begin{document}\n{\\let\\iftrue\\iffalse \\unless\\iftrue KEEP \\fi}\n\\end{document}\n",
            "\\documentclass{article}\n\\begin{document}\n{\\let\\unless\\relax \\unless\\iftrue KEEP \\fi}\n\\end{document}\n",
        ] {
            let (out, kept) = without_unread_text(guarded, true, &[]);
            assert_eq!(out, guarded, "must not strip guarded branch: {guarded}");
            assert!(kept, "guarded branch must set kept: {guarded}");
        }

        // Dead `\else` branches of `\iftrue` and `\unless\iffalse` are blanked by `active_export_source`
        // while staying flagged as `kept` by `without_unread_text`.
        for src in [
            "\\documentclass{article}\n\\begin{document}\n\\iftrue LIVE \\else DEAD \\fi\n\\end{document}\n",
            "\\documentclass{article}\n\\begin{document}\n\\unless\\iffalse LIVE \\else DEAD \\fi\n\\end{document}\n",
        ] {
            let active = active_export_source(src, true, &[]);
            assert!(active.contains("LIVE") && !active.contains("DEAD"), "{active}");
            let (out, kept) = without_unread_text(src, true, &[]);
            assert_eq!(out, src);
            assert!(kept);
        }
    }

    #[test]
    fn r23d03_unless_export_includes_active_deps_excludes_dead_and_compiles_with_pdflatex() {
        let dir = TempDir::new("r23d03-unless-export");
        let root = dir.0.join("proj");
        std::fs::create_dir_all(root.join("chapters")).unwrap();
        std::fs::create_dir_all(root.join("figs")).unwrap();

        // Valid 1x1 white RGB PNG so `pdflatex` compiles `\includegraphics{figs/plot.png}`.
        const PNG_1X1: &[u8] = &[
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
            0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90, 0x77, 0x53,
            0xDE, 0x00, 0x00, 0x00, 0x0C, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0xF8, 0xFF, 0xFF, 0x3F,
            0x00, 0x05, 0xFE, 0x02, 0xFE, 0xA7, 0x35, 0x81, 0x84, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E,
            0x44, 0xAE, 0x42, 0x60, 0x82,
        ];

        let main_tex = concat!(
            "\\documentclass{article}\n",
            "\\usepackage{graphicx}\n",
            "\\unless % active style\n",
            "\\iffalse\n",
            "\\usepackage{localpkg}\n",
            "\\fi\n",
            "\\begin{document}\n",
            "\\unless\\iffalse\n",
            "\\localtag\n",
            "\\input{chapters/active_uf}\n",
            "\\includegraphics{figs/plot.png}\n",
            "\\fi\n",
            "\\unless % dead draft\n",
            "\\iftrue\n",
            "\\input{chapters/dead_ut}\n",
            "\\includegraphics{figs/secret.png}\n",
            "\\bibliography{private}\n",
            "\\else\n",
            "\\input{chapters/active_ute}\n",
            "\\fi\n",
            "\\unless\\iftrue\n",
            "\\input{chapters/dead_only}\n",
            "\\fi\n",
            "\\iffalse\n",
            "\\unless\\iffalse\n",
            "\\input{chapters/nested_dead}\n",
            "\\fi\n",
            "\\fi\n",
            "\\unless\\iffalse\n",
            "\\bibliographystyle{plain}\n",
            "\\bibliography{refs}\n",
            "\\fi\n",
            "\\end{document}\n",
        );
        std::fs::write(root.join("main.tex"), main_tex).unwrap();
        std::fs::write(root.join("localpkg.sty"), "\\ProvidesPackage{localpkg}\n\\newcommand{\\localtag}{LocalPkgLoaded}\n").unwrap();
        std::fs::write(root.join("chapters/active_uf.tex"), "ActiveUFBody\\cite{ref1}\n").unwrap();
        std::fs::write(root.join("chapters/active_ute.tex"), "ActiveUTEBody\n").unwrap();
        std::fs::write(root.join("chapters/dead_ut.tex"), "DeadUTSecret\n").unwrap();
        std::fs::write(root.join("chapters/dead_only.tex"), "DeadOnlySecret\n").unwrap();
        std::fs::write(root.join("chapters/nested_dead.tex"), "NestedDeadSecret\n").unwrap();
        std::fs::write(root.join("figs/plot.png"), PNG_1X1).unwrap();
        std::fs::write(root.join("figs/secret.png"), PNG_1X1).unwrap();
        std::fs::write(root.join("refs.bib"), "@article{ref1, author={Doe}, title={Active Ref}, year={2026}}\n").unwrap();
        std::fs::write(root.join("private.bib"), "@article{sec, author={Anon}, title={Private Ref}, year={2026}}\n").unwrap();

        let out_zip = dir.0.join("unless.zip");
        let report = export(&root, &root.join("main.tex"), &out_zip).unwrap();
        assert!(report.removed_text, "dead \\unless\\iftrue drafts should be removed: {report:?}");
        assert!(report.kept_text.is_empty(), "\\unless\\iffalse must not be misflagged as kept: {report:?}");

        let extract_dir = dir.0.join("unpacked");
        std::fs::create_dir_all(&extract_dir).unwrap();
        let py = Command::new("python3")
            .args([
                "-c",
                "import json, sys, zipfile\nz = zipfile.ZipFile(sys.argv[1])\nassert z.testzip() is None\nz.extractall(sys.argv[2])\nprint(json.dumps(sorted(z.namelist())))",
                out_zip.to_str().unwrap(),
                extract_dir.to_str().unwrap(),
            ])
            .output()
            .expect("unpack zip");
        assert!(py.status.success(), "{}", String::from_utf8_lossy(&py.stderr));
        let members: Vec<String> = serde_json::from_slice(&py.stdout).unwrap();
        let exported_main = std::fs::read_to_string(extract_dir.join("main.tex")).unwrap();

        assert!(members.contains(&"figs/plot.png".to_string()), "missing figs/plot.png: {members:?}");
        assert!(members.contains(&"localpkg.sty".to_string()), "missing localpkg.sty: {members:?}");
        assert!(
            members.contains(&"refs.bib".to_string()) || members.contains(&"main.bbl".to_string()),
            "missing refs.bib/main.bbl: {members:?}"
        );
        assert!(
            members.contains(&"chapters/active_uf.tex".to_string()) || exported_main.contains("ActiveUFBody"),
            "missing active_uf: {members:?}\n{exported_main}"
        );
        assert!(
            members.contains(&"chapters/active_ute.tex".to_string()) || exported_main.contains("ActiveUTEBody"),
            "missing active_ute: {members:?}\n{exported_main}"
        );

        for forbidden in [
            "figs/secret.png",
            "private.bib",
            "chapters/dead_ut.tex",
            "chapters/dead_only.tex",
            "chapters/nested_dead.tex",
        ] {
            assert!(!members.contains(&forbidden.to_string()), "{forbidden} leaked into zip: {members:?}");
        }
        for secret in ["DeadUTSecret", "DeadOnlySecret", "NestedDeadSecret", "dead_ut", "dead_only", "nested_dead"] {
            assert!(!exported_main.contains(secret), "{secret} leaked into main.tex:\n{exported_main}");
        }

        // Verify the exported ZIP compiles cleanly with real `pdflatex`.
        if let Ok(pdf_out) = Command::new("pdflatex")
            .args(["-interaction=nonstopmode", "-halt-on-error", "main.tex"])
            .current_dir(&extract_dir)
            .output()
        {
            assert!(
                pdf_out.status.success(),
                "pdflatex failed on exported ZIP:\n{}\n{}",
                String::from_utf8_lossy(&pdf_out.stdout),
                String::from_utf8_lossy(&pdf_out.stderr)
            );
            assert!(extract_dir.join("main.pdf").is_file(), "main.pdf not created");
            if let Ok(txt) = Command::new("pdftotext").args(["main.pdf", "-"]).current_dir(&extract_dir).output() {
                if txt.status.success() {
                    let body = String::from_utf8_lossy(&txt.stdout);
                    assert!(body.contains("LocalPkgLoaded"), "missing LocalPkgLoaded in PDF: {body}");
                    assert!(body.contains("ActiveUFBody"), "missing ActiveUFBody in PDF: {body}");
                    assert!(body.contains("ActiveUTEBody"), "missing ActiveUTEBody in PDF: {body}");
                    for secret in ["DeadUTSecret", "DeadOnlySecret", "NestedDeadSecret"] {
                        assert!(!body.contains(secret), "{secret} appeared in compiled PDF: {body}");
                    }
                }
            }
        }
    }

    #[test]
    fn r24d02_csname_before_ifmmode_preserves_live_input_and_strips_iffalse_secret() {
        let unpack_zip = |zip_path: &Path, out_dir: &Path| -> Vec<String> {
            std::fs::create_dir_all(out_dir).unwrap();
            let py = Command::new("python3")
                .args([
                    "-c",
                    "import json, sys, zipfile\nz = zipfile.ZipFile(sys.argv[1])\nassert z.testzip() is None\nz.extractall(sys.argv[2])\nprint(json.dumps(sorted(z.namelist())))",
                    zip_path.to_str().unwrap(),
                    out_dir.to_str().unwrap(),
                ])
                .output()
                .expect("unpack zip");
            assert!(py.status.success(), "{}", String::from_utf8_lossy(&py.stderr));
            serde_json::from_slice(&py.stdout).unwrap()
        };

        // Vector A: `\ifnum1=1 \csname small\endcsname \ifmmode x\else\input{f1}\fi \fi`
        // must keep `f1.tex` live in the exported archive and compile with `pdflatex`.
        {
            let dir = TempDir::new("r24d02-vector-a");
            let root = dir.0.join("proj");
            std::fs::create_dir_all(&root).unwrap();
            std::fs::write(
                root.join("main.tex"),
                concat!(
                    "\\documentclass{article}\n",
                    "\\begin{document}\n",
                    "\\ifnum1=1 \\csname small\\endcsname \\ifmmode x\\else\\input{f1}\\fi \\fi\n",
                    "\\end{document}\n",
                ),
            )
            .unwrap();
            std::fs::write(root.join("f1.tex"), "LIVEF1CONTENT\n").unwrap();

            let out_zip = dir.0.join("vec_a.zip");
            export(&root, &root.join("main.tex"), &out_zip).unwrap();
            let unpacked = dir.0.join("unpacked");
            let members = unpack_zip(&out_zip, &unpacked);
            let exported_main = std::fs::read_to_string(unpacked.join("main.tex")).unwrap();

            assert!(
                members.contains(&"f1.tex".to_string()) || exported_main.contains("LIVEF1CONTENT"),
                "Vector A dropped live f1.tex: members={members:?}\n{exported_main}"
            );
            if let Ok(pdf_out) = Command::new("pdflatex")
                .args(["-interaction=nonstopmode", "-halt-on-error", "main.tex"])
                .current_dir(&unpacked)
                .output()
            {
                assert!(
                    pdf_out.status.success(),
                    "pdflatex failed on Vector A export:\n{}\n{}",
                    String::from_utf8_lossy(&pdf_out.stdout),
                    String::from_utf8_lossy(&pdf_out.stderr)
                );
            }
        }

        // Vector B: `\iffalse \csname small\endcsname \ifmmode x\fi SECRET \input{secret}\fi`
        // must strip the confidential draft and exclude `secret.tex` from the archive.
        {
            let dir = TempDir::new("r24d02-vector-b");
            let root = dir.0.join("proj");
            std::fs::create_dir_all(&root).unwrap();
            std::fs::write(
                root.join("main.tex"),
                concat!(
                    "\\documentclass{article}\n",
                    "\\begin{document}\n",
                    "LIVEOUTSIDE\n",
                    "\\iffalse \\csname small\\endcsname \\ifmmode x\\fi\n",
                    "SECRET_AFTER_CSNAME_IF\n",
                    "\\input{secret}\\fi\n",
                    "\\end{document}\n",
                ),
            )
            .unwrap();
            std::fs::write(root.join("secret.tex"), "CONFIDENTIAL_SECRET_FILE\n").unwrap();

            let out_zip = dir.0.join("vec_b.zip");
            let report = export(&root, &root.join("main.tex"), &out_zip).unwrap();
            assert!(report.removed_text, "Vector B should strip \\iffalse draft: {report:?}");

            let unpacked = dir.0.join("unpacked");
            let members = unpack_zip(&out_zip, &unpacked);
            let exported_main = std::fs::read_to_string(unpacked.join("main.tex")).unwrap();

            assert!(!members.contains(&"secret.tex".to_string()), "Vector B leaked secret.tex: {members:?}");
            assert!(!exported_main.contains("SECRET_AFTER_CSNAME_IF"), "Vector B leaked draft:\n{exported_main}");
            assert!(!exported_main.contains("CONFIDENTIAL_SECRET_FILE"), "Vector B inlined secret.tex:\n{exported_main}");
            assert!(exported_main.contains("LIVEOUTSIDE"), "Vector B stripped live text:\n{exported_main}");
        }
    }

    #[test]
    fn r26d05_conditional_primitive_table_matches_language_core_28_primitives() {
        let expected: BTreeSet<&str> = [
            "if", "ifcat", "ifnum", "ifdim", "ifodd", "ifvmode", "ifhmode", "ifmmode",
            "ifinner", "ifvoid", "ifhbox", "ifvbox", "ifx", "ifeof", "iftrue",
            "iffalse", "ifcase", "ifdefined", "ifcsname", "iffontchar",
            "ifincsname", "ifpdfprimitive", "ifpdfabsnum", "ifpdfabsdim",
            "ifprimitive", "ifabsnum", "ifabsdim", "ifcondition",
        ]
        .into_iter()
        .collect();
        let actual: BTreeSet<&str> = language_core::TEX_CONDITIONAL_PRIMITIVES.iter().copied().collect();
        assert_eq!(language_core::TEX_CONDITIONAL_PRIMITIVES.len(), 28);
        assert_eq!(actual, expected);
        for &prim in &expected {
            assert!(
                language_core::is_tex_conditional_primitive(prim),
                "language_core::is_tex_conditional_primitive missed {prim}"
            );
            assert!(
                is_conditional(prim, &[]),
                "submission::is_conditional missed {prim}"
            );
        }
        for non_prim in ["iff", "ifdef", "ifundef", "ifthenelse", "ifdraft"] {
            assert!(!language_core::is_tex_conditional_primitive(non_prim));
            assert!(!is_conditional(non_prim, &[]));
        }
    }

    #[test]
    fn r26d03_surely_skipped_rejects_def_header_and_parameter_text() {
        let braces = regex::Regex::new(r"%[^\r\n]*|\\(?s:.)|([{}])").unwrap();
        // Even if called directly on a slice inside a `\def`/`\gdef`/`\edef`/`\xdef`
        // parameter text or header, `surely_skipped` must refuse to erase it.
        for src in [
            "\\def\\mya(\\iffalse){ok}LIVERESULTS\\def\\myb(\\fi){ok}",
            "\\gdef\\mya(\\iffalse){ok}LIVERESULTS\\gdef\\myb(\\fi){ok}",
            "\\edef\\mya(\\iffalse){ok}LIVERESULTS\\edef\\myb(\\fi){ok}",
            "\\xdef\\mya(\\iffalse){ok}LIVERESULTS\\xdef\\myb(\\fi){ok}",
            "\\def\\mya\\{(\\iffalse){ok}LIVERESULTS\\def\\myb(\\fi){ok}",
            "\\def\\mya % {\n(\\iffalse){ok}LIVERESULTS\\def\\myb(\\fi){ok}",
            "\\def\\mya#1(\\unless\\iftrue){ok}LIVERESULTS\\def\\myb(\\fi){ok}",
        ] {
            let words = control_words(src);
            let start = src
                .find("\\iffalse")
                .map(|i| i + "\\iffalse".len())
                .unwrap_or_else(|| src.find("\\iftrue").unwrap() + "\\iftrue".len());
            let end = src.rfind("\\fi").unwrap();
            assert!(
                !surely_skipped(src, &words, &braces, start, end),
                "surely_skipped accepted def parameter text: {src}"
            );
        }

        // Passing controls: real `\iffalse` after a completed `\def` or closed group is accepted.
        for src in [
            "\\def\\mya{ok}\n\\iffalse\nDEAD\n\\fi\n",
            "{\\def\\foo}\n\\iffalse\nDEAD\n\\fi\n",
        ] {
            let words = control_words(src);
            let start = src.find("\\iffalse").unwrap() + "\\iffalse".len();
            let end = src.rfind("\\fi").unwrap();
            assert!(
                surely_skipped(src, &words, &braces, start, end),
                "surely_skipped rejected valid \\iffalse: {src}"
            );
        }
    }

    #[test]
    fn r26d03_04_05_submission_export_preserves_live_and_strips_dead() {
        let unpack_zip = |zip_path: &Path, out_dir: &Path| -> BTreeMap<String, Vec<u8>> {
            std::fs::create_dir_all(out_dir).unwrap();
            let py = Command::new("python3")
                .args([
                    "-c",
                    "import json, sys, zipfile\nz = zipfile.ZipFile(sys.argv[1])\nassert z.testzip() is None\nz.extractall(sys.argv[2])\nprint(json.dumps(sorted(z.namelist())))",
                    zip_path.to_str().unwrap(),
                    out_dir.to_str().unwrap(),
                ])
                .output()
                .expect("unpack zip");
            assert!(py.status.success(), "{}", String::from_utf8_lossy(&py.stderr));
            let names: Vec<String> = serde_json::from_slice(&py.stdout).unwrap();
            names
                .into_iter()
                .map(|name| {
                    let data = std::fs::read(out_dir.join(&name)).unwrap();
                    (name, data)
                })
                .collect()
        };

        let compile_if_pdflatex = |dir: &Path| -> Option<String> {
            let pdf_out = Command::new("pdflatex")
                .args(["-interaction=nonstopmode", "-halt-on-error", "main.tex"])
                .current_dir(dir)
                .output()
                .ok()?;
            assert!(
                pdf_out.status.success(),
                "pdflatex failed in {}:\n{}\n{}",
                dir.display(),
                String::from_utf8_lossy(&pdf_out.stdout),
                String::from_utf8_lossy(&pdf_out.stderr)
            );
            let txt = Command::new("pdftotext")
                .args(["main.pdf", "-"])
                .current_dir(dir)
                .output()
                .ok()?;
            assert!(txt.status.success());
            Some(
                String::from_utf8_lossy(&txt.stdout)
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" "),
            )
        };

        let run_export = |tag: &str, files: &[(&str, &str)]| -> (ExportReport, BTreeMap<String, Vec<u8>>, String, Option<String>) {
            let dir = TempDir::new(tag);
            let root = dir.0.join("proj");
            std::fs::create_dir_all(&root).unwrap();
            for (rel, content) in files {
                let p = root.join(rel);
                if let Some(parent) = p.parent() {
                    std::fs::create_dir_all(parent).unwrap();
                }
                std::fs::write(&p, content).unwrap();
            }
            let out_zip = dir.0.join("out.zip");
            let rep = export(&root, &root.join("main.tex"), &out_zip).expect("export failed");
            let unpacked = dir.0.join("unpacked");
            let members = unpack_zip(&out_zip, &unpacked);
            let main_out = String::from_utf8_lossy(&members["main.tex"]).into_owned();
            let pdf_text = compile_if_pdflatex(&unpacked);
            (rep, members, main_out, pdf_text)
        };

        // Passing control: normal `\iffalse` strips SECRETBODY/secret.tex and keeps LIVEBODY/live.tex.
        let (rep, members, main_out, pdf) = run_export(
            "r26-ctrl",
            &[
                ("main.tex", "\\documentclass{article}\n\\begin{document}\n\\iffalse\nSECRETBODY\n\\input{secret}\n\\fi\nLIVEBODY\n\\input{live}\n\\end{document}\n"),
                ("secret.tex", "SECRETFILE\n"),
                ("live.tex", "LIVEFILE\n"),
            ],
        );
        assert!(rep.removed_text);
        assert!(!members.contains_key("secret.tex"));
        assert!(!main_out.contains("SECRETBODY") && !main_out.contains("SECRETFILE"));
        assert!(main_out.contains("LIVEBODY"));
        if let Some(pdf) = pdf {
            assert_eq!(pdf, "LIVEBODY LIVEFILE 1");
        }

        // R26D-03a: delimited `\def` parameter text with `\iffalse`/`\fi` preserves LIVERESULTS and live.tex.
        let (rep, members, main_out, pdf) = run_export(
            "r26d03-delim",
            &[
                ("main.tex", "\\documentclass{article}\n\\begin{document}\n\\def\\mya(\\iffalse){ok}LIVERESULTS\\input{live}\\def\\myb(\\fi){ok}\n\\end{document}\n"),
                ("live.tex", "LIVEFILE\n"),
            ],
        );
        assert!(!rep.removed_text, "delimited \\def must not strip live text: {rep:?}");
        assert!(main_out.contains("LIVERESULTS"), "LIVERESULTS erased:\n{main_out}");
        assert!(
            members.contains_key("live.tex") || main_out.contains("LIVEFILE"),
            "live.tex dropped: members={:?}\n{main_out}",
            members.keys().collect::<Vec<_>>()
        );
        if let Some(pdf) = pdf {
            assert_eq!(pdf, "LIVERESULTSLIVEFILE 1");
        }

        // R26D-03b: `\makeatletter \def\my@hide{\iffalse}` preserves LIVERESULTS and live.tex.
        let (rep, members, main_out, pdf) = run_export(
            "r26d03-at-macro",
            &[
                ("main.tex", "\\documentclass{article}\n\\begin{document}\n\\makeatletter\n\\def\\my@hide{\\iffalse}\nLIVERESULTS\n\\input{live}\n\\def\\my@end{\\fi}\n\\makeatother\n\\end{document}\n"),
                ("live.tex", "LIVEFILE\n"),
            ],
        );
        assert!(!rep.removed_text, "@-macro \\def must not strip live text: {rep:?}");
        assert!(main_out.contains("LIVERESULTS"), "LIVERESULTS erased:\n{main_out}");
        assert!(
            members.contains_key("live.tex") || main_out.contains("LIVEFILE"),
            "live.tex dropped: members={:?}\n{main_out}",
            members.keys().collect::<Vec<_>>()
        );
        if let Some(pdf) = pdf {
            assert_eq!(pdf, "LIVERESULTS LIVEFILE 1");
        }

        // R26D-04a & R26D-04b: active-mode `\else`/`\fi` operands inside `\iftrue` keep live.tex and exclude secret.tex.
        for (tag, op) in [
            ("r26d04-let-else", "\\let\\myelse\\else"),
            ("r26d04-let-eq-else", "\\let\\myelse=\\else"),
            ("r26d04-let-fi", "\\let\\myfi\\fi"),
            ("r26d04-let-eq-fi", "\\let\\myfi=\\fi"),
            ("r26d04-noexpand-else", "\\noexpand\\else"),
            ("r26d04-noexpand-fi", "\\noexpand\\fi"),
        ] {
            let main_tex = format!(
                "\\documentclass{{article}}\n\\begin{{document}}\n\\iftrue\n{op}\nLIVERESULTS\n\\input{{live}}\n\\else\nDEADDRAFT\n\\input{{secret}}\n\\fi\n\\end{{document}}\n"
            );
            let (_, members, main_out, pdf) = run_export(
                tag,
                &[
                    ("main.tex", &main_tex),
                    ("secret.tex", "SECRETFILE\n"),
                    ("live.tex", "LIVEFILE\n"),
                ],
            );
            assert!(!members.contains_key("secret.tex"), "{tag}: leaked secret.tex");
            assert!(!main_out.contains("SECRETFILE"), "{tag}: inlined secret.tex:\n{main_out}");
            assert!(
                members.contains_key("live.tex") || main_out.contains("LIVEFILE"),
                "{tag}: dropped live.tex:\n{main_out}"
            );
            if let Some(pdf) = pdf {
                assert_eq!(pdf, "LIVERESULTS LIVEFILE 1", "{tag}: unexpected PDF output");
            }
        }

        // R26D-05: all 8 newly added conditional primitives inside `\iffalse` strip SECRETTEXT/secret.tex and keep live.tex.
        for (prim, pdflatex_native) in [
            ("ifincsname", true),
            ("ifpdfprimitive", true),
            ("ifpdfabsnum", true),
            ("ifpdfabsdim", true),
            ("ifprimitive", false),
            ("ifabsnum", false),
            ("ifabsdim", false),
            ("ifcondition", false),
        ] {
            let main_tex = format!(
                "\\documentclass{{article}}\n\\begin{{document}}\nBEFORE\n\\iffalse\n\\let\\foo\\{prim}\n\\fi\nSECRETTEXT\n\\input{{secret}}\n\\end{{document}}\n\\fi\nLIVEAFTER\n\\input{{live}}\n\\end{{document}}\n"
            );
            let dir = TempDir::new(&format!("r26d05-{prim}"));
            let root = dir.0.join("proj");
            std::fs::create_dir_all(&root).unwrap();
            std::fs::write(root.join("main.tex"), &main_tex).unwrap();
            std::fs::write(root.join("secret.tex"), "SECRETFILE\n").unwrap();
            std::fs::write(root.join("live.tex"), "LIVEFILE\n").unwrap();
            let out_zip = dir.0.join("out.zip");
            let rep = export(&root, &root.join("main.tex"), &out_zip).expect("export failed");
            assert!(rep.removed_text, "{prim}: expected dead \\iffalse block to be stripped");
            let unpacked = dir.0.join("unpacked");
            let members = unpack_zip(&out_zip, &unpacked);
            let main_out = String::from_utf8_lossy(&members["main.tex"]).into_owned();
            assert!(!members.contains_key("secret.tex"), "{prim}: leaked secret.tex");
            assert!(!main_out.contains("SECRETTEXT"), "{prim}: leaked SECRETTEXT:\n{main_out}");
            assert!(!main_out.contains("SECRETFILE"), "{prim}: inlined secret.tex:\n{main_out}");
            assert!(main_out.contains("LIVEAFTER"), "{prim}: dropped LIVEAFTER:\n{main_out}");
            assert!(
                members.contains_key("live.tex") || main_out.contains("LIVEFILE"),
                "{prim}: dropped live.tex:\n{main_out}"
            );
            if pdflatex_native {
                if let Some(pdf) = compile_if_pdflatex(&unpacked) {
                    assert_eq!(pdf, "BEFORE LIVEAFTER LIVEFILE 1", "{prim}: unexpected PDF output");
                }
            }
        }

        // Stage-3 parity fix: `\let\mydef\def` before `\iffalse` (both adjacent and with
        // intervening `\noindent PRETEXT`) must still strip SECRETBODY and exclude secret.tex.
        for (tag, prefix, expected_pdf) in [
            (
                "r26-let-mydef-def-pretext",
                "\\let\\mydef\\def\n\\noindent PRETEXT\n",
                "PRETEXT LIVEBODY LIVEFILE 1",
            ),
            (
                "r26-let-mydef-def-adjacent",
                "\\let\\mydef\\def\n",
                "LIVEBODY LIVEFILE 1",
            ),
            (
                "r26-let-mydef-eq-def-adjacent",
                "\\let\\mydef=\\def\n",
                "LIVEBODY LIVEFILE 1",
            ),
            (
                "r26-ifdefined-def-adjacent",
                "\\ifdefined\\def\\fi\n",
                "LIVEBODY LIVEFILE 1",
            ),
        ] {
            let main_tex = format!(
                "\\documentclass{{article}}\n\\begin{{document}}\n{prefix}\\iffalse\nSECRETBODY\n\\input{{secret}}\n\\fi\nLIVEBODY\n\\input{{live}}\n\\end{{document}}\n"
            );
            let (rep, members, main_out, pdf) = run_export(
                tag,
                &[
                    ("main.tex", &main_tex),
                    ("secret.tex", "SECRETFILE\n"),
                    ("live.tex", "LIVEFILE\n"),
                ],
            );
            assert!(rep.removed_text, "{tag}: expected dead \\iffalse block to be stripped");
            assert!(!members.contains_key("secret.tex"), "{tag}: leaked secret.tex");
            assert!(!main_out.contains("SECRETBODY"), "{tag}: leaked SECRETBODY:\n{main_out}");
            assert!(!main_out.contains("SECRETFILE"), "{tag}: inlined secret.tex:\n{main_out}");
            assert!(main_out.contains("LIVEBODY"), "{tag}: dropped LIVEBODY:\n{main_out}");
            assert!(
                members.contains_key("live.tex") || main_out.contains("LIVEFILE"),
                "{tag}: dropped live.tex:\n{main_out}"
            );
            if let Some(pdf) = pdf {
                assert_eq!(pdf, expected_pdf, "{tag}: unexpected PDF output");
            }
        }
    }
}
