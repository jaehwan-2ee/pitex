//! Port of `SubmissionBundle.swift` — Export Submission Bundle: TeX-aware
//! comment stripping, optional `latexpand` flattening, bundle entry assembly,
//! and deflate+CRC32 zip writer (Linux + Windows).

use crate::model::TeXProjectResolver;
use flate2::write::DeflateEncoder;
use flate2::{Compression, Crc};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportReport {
    pub files: usize,
    pub latexpand: bool,
    pub missing_figures: Vec<String>,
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

/// Finds `<stem>.bbl` next to `main`, or in `.pitex-live/<rel-dir>/<stem>/<stem>.bbl`.
pub fn bbl_path(main: &Path, root: &Path) -> Option<PathBuf> {
    let canonical = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let main_canon = canonical(main);
    let root_canon = canonical(root);
    let stem = main_canon.file_stem()?.to_string_lossy();
    let main_dir = main_canon.parent()?;
    let inside_root = |p: &Path| {
        p.is_file() && std::fs::canonicalize(p).ok().is_some_and(|c| c.starts_with(&root_canon))
    };
    let beside = main_dir.join(format!("{stem}.bbl"));
    if inside_root(&beside) {
        return Some(beside);
    }
    let mut live = root_canon.join(".pitex-live");
    if let Ok(rel_dir) = main_dir.strip_prefix(&root_canon) {
        if !rel_dir.as_os_str().is_empty() {
            live = live.join(rel_dir);
        }
    }
    let live = live.join(stem.as_ref()).join(format!("{stem}.bbl"));
    inside_root(&live).then_some(live)
}

/// Runs `latexpand --keep-comments [--expand-bbl <bbl>] <main>` if installed.
pub fn flatten(main: &Path, bbl: Option<&Path>, path_env: &str) -> Option<String> {
    let main_name = main.file_name()?.to_string_lossy().into_owned();
    let cwd = main.parent()?;
    let mut cmd = Command::new("latexpand");
    cmd.arg("--keep-comments");
    if let Some(bbl) = bbl {
        cmd.arg("--expand-bbl").arg(bbl);
    }
    cmd.arg("--").arg(&main_name)
        .current_dir(cwd)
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
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Assembles relative archive paths and contents for the bundle.
/// All entries are confined within `root`; when a nested manuscript references
/// project assets in parent directories (e.g. `../plot.pdf`), the archive base
/// widens to their common ancestor inside `root` so relative paths stay intact.
pub fn bundle_entries(
    root: &Path,
    main: &Path,
    files: &[PathBuf],
    flattened: Option<&str>,
    bbl: Option<&Path>,
) -> Vec<(String, Vec<u8>)> {
    let canonical = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let root_canon = canonical(root);
    let main_canon = canonical(main);
    if !main_canon.starts_with(&root_canon) {
        return Vec::new();
    }
    let main_dir = main_canon.parent().unwrap_or(&root_canon).to_path_buf();

    let in_root: Vec<PathBuf> = files
        .iter()
        .map(|p| canonical(p))
        .filter(|canon| canon.starts_with(&root_canon))
        .collect();

    let mut base_dir = main_dir;
    for canon in &in_root {
        while !canon.starts_with(&base_dir) {
            let Some(parent) = base_dir.parent() else { break };
            if !parent.starts_with(&root_canon) {
                base_dir = root_canon.clone();
                break;
            }
            base_dir = parent.to_path_buf();
        }
    }

    let rel_string = |canon: &Path| -> Option<String> {
        let rel = canon.strip_prefix(&base_dir).ok()?;
        let text = rel.to_string_lossy().replace('\\', "/");
        if text.is_empty() || text.split('/').any(|c| c == "..") {
            return None;
        }
        Some(text)
    };

    let mut map: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    if let Some(flat) = flattened {
        if let Some(rel) = rel_string(&main_canon) {
            map.insert(rel, strip_comments(flat).into_bytes());
        }
    }

    for canon in &in_root {
        let Some(rel) = rel_string(canon) else { continue };
        let is_tex = canon.extension().is_some_and(|e| e.eq_ignore_ascii_case("tex"));
        if flattened.is_some() && is_tex {
            continue;
        }
        let Ok(raw) = std::fs::read(canon) else { continue };
        if is_tex {
            let text = String::from_utf8_lossy(&raw);
            map.insert(rel, strip_comments(&text).into_bytes());
        } else {
            map.insert(rel, raw);
        }
    }

    if let Some(bbl) = bbl {
        let bbl_canon = canonical(bbl);
        if bbl_canon.starts_with(&root_canon) {
            if let (Some(stem), Ok(data)) = (main_canon.file_stem(), std::fs::read(&bbl_canon)) {
                let bbl_target = main_canon.with_file_name(format!("{}.bbl", stem.to_string_lossy()));
                if let Some(rel) = rel_string(&bbl_target) {
                    map.insert(rel, data);
                }
            }
        }
    }

    map.into_iter().collect()
}

/// Writes a standard ZIP archive with DEFLATE compression and CRC-32 checksums
/// (UTF-8 filename flag bit 11 set).
pub fn write_zip(destination: &Path, entries: &[(String, Vec<u8>)]) -> std::io::Result<()> {
    let mut buf: Vec<u8> = Vec::new();
    let mut central: Vec<u8> = Vec::new();

    let overflow = || std::io::Error::new(std::io::ErrorKind::InvalidData, "ZIP32 limit exceeded");
    for (name, data) in entries {
        let name_bytes = name.as_bytes();
        let name_len = u16::try_from(name_bytes.len()).map_err(|_| overflow())?;
        let uncomp_len = u32::try_from(data.len()).map_err(|_| overflow())?;
        let mut crc = Crc::new();
        crc.update(data);
        let checksum = crc.sum();

        let mut encoder = DeflateEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(data)?;
        let compressed = encoder.finish()?;
        let comp_len = u32::try_from(compressed.len()).map_err(|_| overflow())?;
        let local_offset = u32::try_from(buf.len()).map_err(|_| overflow())?;
        let flags: u16 = 0x0800; // UTF-8 filename encoding
        let method: u16 = 8; // DEFLATE

        // Local file header
        buf.extend_from_slice(&0x04034b50u32.to_le_bytes());
        buf.extend_from_slice(&20u16.to_le_bytes()); // version needed
        buf.extend_from_slice(&flags.to_le_bytes());
        buf.extend_from_slice(&method.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes()); // mod time
        buf.extend_from_slice(&0u16.to_le_bytes()); // mod date
        buf.extend_from_slice(&checksum.to_le_bytes());
        buf.extend_from_slice(&comp_len.to_le_bytes());
        buf.extend_from_slice(&uncomp_len.to_le_bytes());
        buf.extend_from_slice(&name_len.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes()); // extra len
        buf.extend_from_slice(name_bytes);
        buf.extend_from_slice(&compressed);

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

    let cd_offset = u32::try_from(buf.len()).map_err(|_| overflow())?;
    let cd_size = u32::try_from(central.len()).map_err(|_| overflow())?;
    let count = u16::try_from(entries.len()).map_err(|_| overflow())?;
    buf.extend_from_slice(&central);

    // End of central directory record
    buf.extend_from_slice(&0x06054b50u32.to_le_bytes());
    buf.extend_from_slice(&0u16.to_le_bytes()); // disk number
    buf.extend_from_slice(&0u16.to_le_bytes()); // cd start disk
    buf.extend_from_slice(&count.to_le_bytes());
    buf.extend_from_slice(&count.to_le_bytes());
    buf.extend_from_slice(&cd_size.to_le_bytes());
    buf.extend_from_slice(&cd_offset.to_le_bytes());
    buf.extend_from_slice(&0u16.to_le_bytes()); // comment len

    document_session_core::AtomicDocumentStore::replace_bytes(&buf, destination)
        .map_err(|msg| std::io::Error::new(std::io::ErrorKind::Other, msg))
}

/// Full submission bundle export for `main` in `root` to `destination`.
pub fn export(root: &Path, main: &Path, destination: &Path) -> Result<ExportReport, String> {
    let mut resolver = TeXProjectResolver::new();
    let (files, missing_figures) = resolver.submission_inputs(main);
    let bbl = bbl_path(main, root);
    let env = build_core::augmented_environment(&std::collections::HashMap::new());
    let path_env = env
        .get("PATH")
        .cloned()
        .or_else(|| std::env::var("PATH").ok())
        .unwrap_or_default();
    let flattened = flatten(main, bbl.as_deref(), &path_env);
    let entries = bundle_entries(root, main, &files, flattened.as_deref(), bbl.as_deref());
    write_zip(destination, &entries).map_err(|e| e.to_string())?;
    Ok(ExportReport {
        files: entries.len(),
        latexpand: flattened.is_some(),
        missing_figures,
    })
}
