//! Recover source identities when a Windows TeX build writes its ANSI cwd
//! to SyncTeX. Aliases come only from known snapshot files, never wildcards.
#[path = "../../../Linux/crates/synctex-core/src/anchors.rs"]
mod anchors;
use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};

#[cfg(windows)]
fn ansi_bytes(text: &str) -> Option<Vec<u8>> {
    use windows_sys::Win32::Globalization::{WideCharToMultiByte, CP_ACP};
    let wide: Vec<_> = text.encode_utf16().collect();
    let len = i32::try_from(wide.len()).ok()?;
    let size = unsafe {
        WideCharToMultiByte(
            CP_ACP,
            0,
            wide.as_ptr(),
            len,
            std::ptr::null_mut(),
            0,
            std::ptr::null(),
            std::ptr::null_mut(),
        )
    };
    if size == 0 {
        return None;
    }
    let mut bytes = vec![0; size as usize];
    let written = unsafe {
        WideCharToMultiByte(
            CP_ACP,
            0,
            wide.as_ptr(),
            len,
            bytes.as_mut_ptr(),
            size,
            std::ptr::null(),
            std::ptr::null_mut(),
        )
    };
    (written == size).then_some(bytes)
}

#[cfg(windows)]
fn ansi_text(bytes: &[u8]) -> Option<String> {
    use windows_sys::Win32::Globalization::{MultiByteToWideChar, CP_ACP};
    if bytes.is_empty() {
        return Some(String::new());
    }
    let len = i32::try_from(bytes.len()).ok()?;
    let size =
        unsafe { MultiByteToWideChar(CP_ACP, 0, bytes.as_ptr(), len, std::ptr::null_mut(), 0) };
    if size == 0 {
        return None;
    }
    let mut wide = vec![0; size as usize];
    let written =
        unsafe { MultiByteToWideChar(CP_ACP, 0, bytes.as_ptr(), len, wide.as_mut_ptr(), size) };
    (written == size).then(|| String::from_utf16_lossy(&wide))
}

pub fn decode(bytes: Vec<u8>) -> io::Result<String> {
    match String::from_utf8(bytes) {
        Ok(text) => Ok(text),
        Err(error) => {
            #[cfg(windows)]
            if let Some(text) = ansi_text(error.as_bytes()) {
                return Ok(text);
            }
            Err(io::Error::new(io::ErrorKind::InvalidData, error))
        }
    }
}

pub fn legacy_path(path: &Path) -> Option<String> {
    #[cfg(windows)]
    {
        ansi_text(&ansi_bytes(&path.to_string_lossy())?)
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        None
    }
}

fn ansi_utf8_path(path: &Path) -> Option<String> {
    #[cfg(windows)]
    {
        String::from_utf8(ansi_bytes(&path.to_string_lossy())?).ok()
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        None
    }
}

fn utf8_ansi_paths(path: &Path) -> Vec<String> {
    #[cfg(windows)]
    {
        // A different ANSI Input can make the entire file require ACP
        // decoding, including records which were originally UTF-8.
        let raw = path.to_string_lossy();
        let slash = raw.replace('\\', "/");
        let mut aliases = Vec::new();
        if let Some(text) = ansi_text(slash.as_bytes()) {
            aliases.push(text);
        }
        if raw != slash {
            if let Some(text) = ansi_text(raw.as_bytes()) {
                if aliases.first().map(String::as_str) != Some(text.as_str()) {
                    aliases.push(text);
                }
            }
        }
        aliases
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        Vec::new()
    }
}

fn mixed_paths(work: &Path, relative: &Path) -> Vec<String> {
    #[cfg(windows)]
    {
        // Some engines concatenate an ANSI getcwd() with the UTF-8 input
        // filename. If another Input has invalid UTF-8, the byte decoder
        // uses ACP for the whole file; reproduce that exact mixed alias.
        let Some(mut bytes) = ansi_bytes(&work.to_string_lossy()) else {
            return Vec::new();
        };
        bytes.push(b'/');
        bytes.extend_from_slice(relative.to_string_lossy().replace('\\', "/").as_bytes());
        let mut aliases = Vec::new();
        if let Some(text) = ansi_text(&bytes) {
            aliases.push(text);
        }
        if let Ok(text) = String::from_utf8(bytes) {
            aliases.push(text);
        }
        aliases
    }
    #[cfg(not(windows))]
    {
        let _ = (work, relative);
        Vec::new()
    }
}

fn normalized_with_parent(path: &str) -> Option<(String, bool)> {
    let slash = path.trim_matches('"').replace('\\', "/");
    let mut components = Vec::new();
    let mut had_parent = false;
    for part in slash.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                had_parent = true;
                components.pop()?;
            }
            _ => components.push(part),
        }
    }
    let prefix = if slash.starts_with("//") {
        "//"
    } else if slash.starts_with('/') {
        "/"
    } else {
        ""
    };
    let normalized = format!("{prefix}{}", components.join("/"));
    let normalized = if cfg!(windows) {
        normalized.to_lowercase()
    } else {
        normalized
    };
    Some((normalized, had_parent))
}

fn normalized(path: &str) -> Option<String> {
    let (normalized, had_parent) = normalized_with_parent(path)?;
    (!had_parent).then_some(normalized)
}

/// Slash/case-normalized pre-normalization form that keeps `..` components so
/// parent-traversal checks see whether an absolute path started inside `work`.
fn lexical_clean(path: &str) -> String {
    let slash = path.trim_matches('"').replace('\\', "/");
    let prefix = if slash.starts_with("//") {
        "//"
    } else if slash.starts_with('/') {
        "/"
    } else {
        ""
    };
    let joined = slash
        .split('/')
        .filter(|part| !matches!(*part, "" | "."))
        .collect::<Vec<_>>()
        .join("/");
    let cleaned = format!("{prefix}{joined}");
    if cfg!(windows) {
        cleaned.to_lowercase()
    } else {
        cleaned
    }
}

fn insert_alias(aliases: &mut HashMap<String, Option<PathBuf>>, key: String, relative: &Path) {
    let entry = aliases
        .entry(key)
        .or_insert_with(|| Some(relative.to_path_buf()));
    if entry.as_deref() != Some(relative) {
        *entry = None;
    }
}

#[cfg(test)]
pub fn rewrite<'a>(
    text: &str,
    work: &Path,
    root: &Path,
    files: impl IntoIterator<Item = &'a Path>,
    legacy: impl Fn(&Path) -> Option<String>,
) -> Option<String> {
    rewrite_from(text, work, work, root, files, legacy)
}

pub fn rewrite_from<'a>(
    text: &str,
    work: &Path,
    cwd: &Path,
    root: &Path,
    files: impl IntoIterator<Item = &'a Path>,
    legacy: impl Fn(&Path) -> Option<String>,
) -> Option<String> {
    let mut bases = vec![work];
    if cwd != work {
        let mut dir = cwd;
        while dir != work && dir.starts_with(work) {
            bases.push(dir);
            let Some(parent) = dir.parent() else { break };
            dir = parent;
        }
        if bases.len() == 1 {
            bases.push(cwd);
        }
    }
    let legacy_bases: Vec<(&Path, Option<String>)> = bases
        .into_iter()
        .map(|base| (base, legacy(base)))
        .collect();
    let mut aliases = HashMap::new();
    for relative in files {
        let source = work.join(relative);
        insert_alias(
            &mut aliases,
            normalized(&source.to_string_lossy())?,
            relative,
        );
        if let Some(path) = legacy(&source) {
            insert_alias(&mut aliases, normalized(&path)?, relative);
        }
        // Native ANSI bytes can accidentally form valid UTF-8 (CP1252
        // "Â©" becomes UTF-8 "©"). Account for both interpretations before
        // choosing a source, even when the decoded spelling names a file.
        if let Some(path) = ansi_utf8_path(&source) {
            insert_alias(&mut aliases, normalized(&path)?, relative);
        }
        for path in utf8_ansi_paths(&source) {
            insert_alias(&mut aliases, normalized(&path)?, relative);
        }
        for (base, legacy_base) in &legacy_bases {
            let Ok(rel_base) = source.strip_prefix(base) else {
                continue;
            };
            if let Some(prefix) = legacy_base.as_ref() {
                // ANSI cwd plus a still-valid UTF-8 relative source name.
                let hybrid = Path::new(prefix).join(rel_base);
                insert_alias(
                    &mut aliases,
                    normalized(&hybrid.to_string_lossy())?,
                    relative,
                );
            }
            for mangled in utf8_ansi_paths(rel_base) {
                // ACP-decoded relative Input joined onto UTF-8 cwd/work.
                let hybrid = base.join(mangled);
                insert_alias(
                    &mut aliases,
                    normalized(&hybrid.to_string_lossy())?,
                    relative,
                );
            }
            for path in mixed_paths(base, rel_base) {
                insert_alias(&mut aliases, normalized(&path)?, relative);
            }
        }
    }
    let mut prefixes = vec![normalized(&work.to_string_lossy())?];
    if let Some(path) = legacy_bases[0].1.as_ref() {
        prefixes.push(normalized(path)?);
    }
    if let Some(path) = ansi_utf8_path(work) {
        prefixes.push(normalized(&path)?);
    }
    for path in utf8_ansi_paths(work) {
        prefixes.push(normalized(&path)?);
    }
    let in_snapshot = |candidate: &str| {
        prefixes.iter().any(|prefix| {
            candidate
                .strip_prefix(prefix.as_str())
                .is_some_and(|rest| rest.starts_with('/'))
        })
    };
    // Generated files the paper wrote and read back live beside `sources` in `<session>/build/`.
    let in_session_build = |candidate: &str| {
        prefixes.iter().any(|prefix| {
            prefix
                .rsplit_once('/')
                .and_then(|(session, _)| candidate.strip_prefix(session))
                .and_then(|rest| rest.strip_prefix("/build/"))
                .is_some_and(|tail| !tail.is_empty())
        })
    };
    let mut rewritten = String::with_capacity(text.len());
    for line in text.lines() {
        if let Some((tag, path)) = line.strip_prefix("Input:").and_then(|s| s.split_once(':')) {
            let supplied = PathBuf::from(path.trim_matches('"'));
            let is_relative = !supplied.is_absolute() && !supplied.has_root();
            let absolute = if supplied.is_absolute() {
                supplied
            } else {
                cwd.join(&supplied)
            };
            let absolute_str = absolute.to_string_lossy();
            let (key, had_parent) = normalized_with_parent(&absolute_str)?;
            let pre_normalized = lexical_clean(&absolute_str);
            match aliases.get(&key) {
                Some(Some(relative)) => rewritten.push_str(&format!(
                    "Input:{tag}:{}",
                    root.join(relative).to_string_lossy().replace('\\', "/")
                )),
                // An ANSI alias can identify several source names. Returning
                // no SyncTeX is safer than attaching coordinates to one of them.
                Some(None) => return None,
                None if in_session_build(&key) => rewritten.push_str(line),
                None if (had_parent && (is_relative || in_snapshot(&pre_normalized)))
                    || in_snapshot(&key) =>
                {
                    return None
                }
                None => rewritten.push_str(line), // distribution/auxiliary input
            }
        } else {
            rewritten.push_str(line);
        }
        rewritten.push('\n');
    }
    Some(anchors::recount_anchors(&rewritten))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lossy(path: &Path) -> Option<String> {
        Some(
            path.to_string_lossy()
                .chars()
                .map(|c| if c.is_ascii() { c } else { '?' })
                .collect(),
        )
    }

    #[test]
    fn mangled_snapshot_prefix_and_dot_components_recover_original_unicode_paths() {
        let work = Path::new("/private/미리보기/sources");
        let root = Path::new("/project/논문");
        let text = "SyncTeX Version:1\nInput:1:/private/????/sources/./main.tex\nInput:2:/TeX/texmf/article.cls\nInput:3:/private/????/sources/./chapter.tex\nContent:\n";
        let result = rewrite(
            text,
            work,
            root,
            [Path::new("main.tex"), Path::new("chapter.tex")],
            lossy,
        )
        .unwrap();
        assert!(result.contains("Input:1:/project/논문/main.tex"));
        assert!(result.contains("Input:3:/project/논문/chapter.tex"));
        assert!(result.contains("Input:2:/TeX/texmf/article.cls"));
        assert!(!result.contains("/sources/"));
    }

    #[test]
    fn ambiguous_ansi_filenames_disable_synctex_while_exact_unicode_names_work() {
        let work = Path::new("/private/미리보기/sources");
        let root = Path::new("/project/논문");
        let files = [Path::new("가.tex"), Path::new("나.tex")];
        assert!(rewrite(
            "Input:1:/private/????/sources/?.tex\n",
            work,
            root,
            files,
            lossy
        )
        .is_none());
        let result = rewrite(
            "Input:1:/private/미리보기/sources/가.tex\n",
            work,
            root,
            files,
            lossy,
        )
        .unwrap();
        assert_eq!(result, "Input:1:/project/논문/가.tex\n");
        let hybrid = rewrite(
            "Input:1:/private/????/sources/가.tex\n",
            work,
            root,
            files,
            lossy,
        )
        .unwrap();
        assert_eq!(hybrid, "Input:1:/project/논문/가.tex\n");
    }

    #[test]
    fn best_fit_alias_colliding_with_literal_ascii_name_disables_synctex() {
        let work = Path::new("/private/sources");
        let root = Path::new("/project");
        let files = [Path::new("α.tex"), Path::new("a.tex")];
        let best_fit = |path: &Path| Some(path.to_string_lossy().replace('α', "a"));
        assert!(rewrite(
            "Input:1:/private/sources/a.tex\n",
            work,
            root,
            files,
            best_fit
        )
        .is_none());
    }

    #[cfg(windows)]
    #[test]
    fn native_ansi_bytes_decode_and_mixed_utf8_source_name_recover_identity() {
        let line = "Input:1:C:/café/main.tex\n";
        assert_eq!(decode(ansi_bytes(line).unwrap()).unwrap(), line);
        let work = Path::new("C:/café/sources");
        let root = Path::new("C:/논문");
        let relative = Path::new("가.tex");
        let mut raw = ansi_bytes(&work.to_string_lossy()).unwrap();
        raw.extend_from_slice(b"/./");
        raw.extend_from_slice(relative.to_string_lossy().as_bytes());
        let mut record = b"Input:1:".to_vec();
        record.extend_from_slice(&raw);
        record.push(b'\n');
        let text = decode(record).unwrap();
        let rewritten = rewrite(&text, work, root, [relative], legacy_path).unwrap();
        assert_eq!(rewritten, "Input:1:C:/논문/가.tex\n");
    }

    #[cfg(windows)]
    #[test]
    fn ansi_bytes_that_are_valid_utf8_cannot_bind_to_a_different_existing_file() {
        use windows_sys::Win32::Globalization::GetACP;
        if unsafe { GetACP() } != 1252 {
            return;
        }
        let work = Path::new("C:/private/sources");
        let root = Path::new("C:/project");
        let files = [Path::new("Â©.tex"), Path::new("©.tex")];
        let raw = ansi_bytes("Input:1:C:/private/sources/Â©.tex\n").unwrap();
        let text = decode(raw).unwrap();
        assert_eq!(text, "Input:1:C:/private/sources/©.tex\n");
        assert!(rewrite(&text, work, root, files, legacy_path).is_none());
        let work = Path::new("C:/Â©/sources");
        let unknown = "Input:1:C:/©/sources/missing.tex\n";
        assert!(rewrite(unknown, work, root, [Path::new("main.tex")], legacy_path).is_none());
        let work = Path::new("C:/미리보기/sources");
        let relative = Path::new("가.tex");
        let mut raw = format!("Input:1:{}/{}\n", work.display(), relative.display()).into_bytes();
        raw.extend_from_slice(b"Input:2:C:/external/caf\xe9.cls\n");
        let text = decode(raw).unwrap();
        let rewritten = rewrite(&text, work, root, [relative], legacy_path).unwrap();
        assert!(rewritten.contains("Input:1:C:/project/가.tex\n"));
        assert!(rewritten.contains("Input:2:C:/external/café.cls\n"));
    }

    #[test]
    fn unknown_snapshot_inputs_and_parent_traversal_are_not_bound() {
        let work = Path::new("/private/미리보기/sources");
        let root = Path::new("/project/논문");
        let files = [Path::new("main.tex")];
        assert!(rewrite(
            "Input:1:/private/????/sources/missing.tex\n",
            work,
            root,
            files,
            lossy
        )
        .is_none());
        assert!(rewrite(
            "Input:1:/private/????/sources/../outside.tex\n",
            work,
            root,
            files,
            lossy
        )
        .is_none());
        let unrelated = "Input:1:/other/private/????/sources/main.tex\n";
        assert_eq!(
            rewrite(unrelated, work, root, files, lossy).unwrap(),
            unrelated
        );
    }

    #[test]
    fn utf8_content_roundtrips_without_codepage_conversion() {
        assert_eq!(
            decode("Input:1:/논문/café.tex\n".as_bytes().to_vec()).unwrap(),
            "Input:1:/논문/café.tex\n"
        );
    }

    #[test]
    fn nested_main_dir_resolves_parent_inputs_inside_snapshot_and_rejects_escapes() {
        let work = Path::new("/private/sources");
        let cwd = work.join("tex");
        let root = Path::new("/project");
        let files = [Path::new("tex/main.tex"), Path::new("preamble.tex")];
        let text = "SyncTeX Version:1\nInput:1:/private/sources/tex/./main.tex\nInput:2:/private/sources/tex/./../preamble.tex\nInput:3:../preamble.tex\nContent:\n";
        let rewritten = rewrite_from(text, work, &cwd, root, files, lossy).unwrap();
        assert!(rewritten.contains("Input:1:/project/tex/main.tex\n"), "{rewritten}");
        assert!(rewritten.contains("Input:2:/project/preamble.tex\n"), "{rewritten}");
        assert!(rewritten.contains("Input:3:/project/preamble.tex\n"), "{rewritten}");
        assert!(rewrite_from(
            "Input:1:/private/sources/tex/../../outside.tex\n",
            work,
            &cwd,
            root,
            files,
            lossy
        )
        .is_none());
    }

    #[test]
    fn nested_non_ascii_cwd_synctex_rewrites() {
        let work = Path::new("/private/미리보기/sources");
        let cwd = work.join("논문");
        let root = Path::new("/project");
        let files = [Path::new("논문/가.tex"), Path::new("공통.tex")];
        let text = "SyncTeX Version:1\nInput:1:/private/????/sources/??/./가.tex\nInput:2:/private/????/sources/??/./../공통.tex\nContent:\n";
        let got = rewrite_from(text, work, &cwd, root, files, lossy).unwrap();
        assert!(got.contains("Input:1:/project/논문/가.tex\n"), "{got}");
        assert!(got.contains("Input:2:/project/공통.tex\n"), "{got}");

        let deep_cwd = work.join("논문/장1");
        let deep_files = [Path::new("논문/장1/본문.tex"), Path::new("논문/가.tex")];
        let deep_text = "SyncTeX Version:1\nInput:1:/private/????/sources/??/?1/./본문.tex\nInput:2:/private/????/sources/??/?1/./../가.tex\nContent:\n";
        let deep_got = rewrite_from(deep_text, work, &deep_cwd, root, deep_files, lossy).unwrap();
        assert!(deep_got.contains("Input:1:/project/논문/장1/본문.tex\n"), "{deep_got}");
        assert!(deep_got.contains("Input:2:/project/논문/가.tex\n"), "{deep_got}");
    }

    #[cfg(windows)]
    #[test]
    fn nested_non_ascii_cwd_acp_mixed_and_relative_inputs_rewrite() {
        use windows_sys::Win32::Globalization::GetACP;
        if unsafe { GetACP() } != 1252 {
            return;
        }
        let work = Path::new("C:/café/sources");
        let cwd = work.join("논문");
        let root = Path::new("C:/프로젝트");
        let files = [Path::new("논문/가.tex"), Path::new("나.tex")];
        // Mixed ANSI cwd + UTF-8 leaf alongside ACP-decoded relative UTF-8 inputs
        // and an external Windows distribution path containing `..`.
        let mut raw = b"Input:1:".to_vec();
        raw.extend_from_slice(&ansi_bytes(&cwd.to_string_lossy()).unwrap());
        raw.extend_from_slice(b"/./");
        raw.extend_from_slice("가.tex".as_bytes());
        raw.extend_from_slice(b"\nInput:2:");
        raw.extend_from_slice("가.tex".as_bytes());
        raw.extend_from_slice(b"\nInput:3:../");
        raw.extend_from_slice("나.tex".as_bytes());
        raw.extend_from_slice(b"\nInput:4:C:/external/pkg/../caf\xe9.cls\n");
        let text = decode(raw).unwrap();
        let got = rewrite_from(&text, work, &cwd, root, files, legacy_path).unwrap();
        assert!(got.contains("Input:1:C:/프로젝트/논문/가.tex\n"), "{got}");
        assert!(got.contains("Input:2:C:/프로젝트/논문/가.tex\n"), "{got}");
        assert!(got.contains("Input:3:C:/프로젝트/나.tex\n"), "{got}");
        assert!(got.contains("Input:4:C:/external/pkg/../café.cls\n"), "{got}");
    }

    #[test]
    fn external_dotdot_input_does_not_disable_synctex() {
        let work = Path::new("/private/미리보기/sources");
        let cwd = work.join("tex");
        let root = Path::new("/project");
        let files = [Path::new("tex/main.tex")];
        let text = "SyncTeX Version:1\nInput:1:/private/미리보기/sources/tex/main.tex\nInput:2:/texlive/texmf-dist/tex/latex/pkg/../common.sty\nContent:\n";
        let got = rewrite_from(text, work, &cwd, root, files, lossy).unwrap();
        assert!(got.contains("Input:1:/project/tex/main.tex\n"), "{got}");
        assert!(
            got.contains("Input:2:/texlive/texmf-dist/tex/latex/pkg/../common.sty\n"),
            "{got}"
        );
        // Relative parent escapes and snapshot-rooted parent escapes still fail closed.
        for escape in [
            "Input:1:../../outside.tex\n",
            "Input:1:/private/미리보기/sources/../outside.tex\n",
            "Input:1:/private/미리보기/sources/./../outside.tex\n",
            "Input:1:/private/????/sources/../outside.tex\n",
            "Input:1:/other/../private/미리보기/sources/missing.tex\n",
            "Input:1:/private/미리보기/sources/../build\n",
            "Input:1:/private/미리보기/sources/../build-other/gen.tex\n",
            "Input:1:/private/미리보기/sources/../build/../outside.tex\n",
        ] {
            assert!(
                rewrite_from(escape, work, &cwd, root, files, lossy).is_none(),
                "expected None for {escape:?}"
            );
        }
    }

    #[test]
    fn generated_input_in_session_build_keeps_synctex() {
        let work = Path::new("/private/미리보기/sources");
        let cwd = work.join("tex");
        let root = Path::new("/project");
        let files = [Path::new("tex/main.tex")];
        let text = "SyncTeX Version:1\nInput:1:/private/미리보기/sources/tex/main.tex\nInput:2:/private/미리보기/sources/./../build/gen.tex\nInput:3:../../build/sub/gen2.tex\nContent:\n";
        let got = rewrite_from(text, work, &cwd, root, files, lossy).unwrap();
        assert!(got.contains("Input:1:/project/tex/main.tex\n"), "{got}");
        assert!(
            got.contains("Input:2:/private/미리보기/sources/./../build/gen.tex\n"),
            "{got}"
        );
        assert!(got.contains("Input:3:../../build/sub/gen2.tex\n"), "{got}");
    }
}
