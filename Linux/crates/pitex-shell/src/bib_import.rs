//! GAP-04 shell glue: citation insertion into the editor buffer, and the
//! Better BibTeX / doi.org / Open Library requests (blocking `curl`, run
//! off the GTK main loop). The domain rules live in
//! `language_core::BibliographyImport`.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use gtk4::prelude::*;
use language_core::BibliographyImport;

use crate::model::TexLibrary;

/// Cites `keys` at `buffer`'s caret (a selection's start, keeping the
/// selection) as one undoable edit: inside an open cite group the keys join
/// its list, elsewhere a new cite command goes in.
pub fn insert_citation(buffer: &sourceview5::Buffer, keys: &[String], packages: &BTreeSet<String>) {
    let text = buffer.text(&buffer.start_iter(), &buffer.end_iter(), true);
    let caret = buffer
        .selection_bounds()
        .map_or_else(|| buffer.iter_at_mark(&buffer.get_insert()), |(start, _)| start)
        .offset() as usize;
    let caret = gtk_editor_adapter::char_offset_to_utf16(&text, caret);
    let (range, insertion) = BibliographyImport::citation_insertion(&text, caret, keys, packages);
    crate::search::apply_utf16_edits(buffer, &[(range, insertion)]);
}

/// One GET through `curl`, following redirects (doi.org answers with one);
/// HTTP errors and bodies over `MAX_RESPONSE_BYTES` fail. Blocking: call it
/// off the GTK main loop.
pub fn fetch(url: &str, accept: Option<&str>, timeout_secs: u64, version: &str) -> Result<String, String> {
    let user_agent = format!("User-Agent: Pitex/{version}");
    let accept = accept.map(|accept| format!("Accept: {accept}"));
    let max_size = BibliographyImport::MAX_RESPONSE_BYTES.to_string();
    // Better BibTeX listens on loopback; a configured HTTP proxy must not see it.
    let mut arguments = vec!["-fsSL", "--globoff", "--max-filesize", &max_size, "--noproxy", "127.0.0.1,localhost", "-H", &user_agent];
    if let Some(accept) = &accept {
        arguments.extend(["-H", accept]);
    }
    arguments.push(url);
    crate::update::curl(&arguments, timeout_secs)
        .map_err(|error| error.trim_start_matches("Download failed: ").to_string())
        .and_then(capped)
}

/// `body` as text. curl before 8.4 (Ubuntu 22.04) ignores --max-filesize
/// for a body of undeclared length, so the size is checked here too.
fn capped(body: Vec<u8>) -> Result<String, String> {
    if body.len() > BibliographyImport::MAX_RESPONSE_BYTES {
        return Err("the response is too large".into());
    }
    Ok(String::from_utf8_lossy(&body).into_owned())
}

/// What TeX's search from `directory` says about `name`, a declared .bib
/// the project lacks. `Missing` also without a TeX installation or an answer
/// within two seconds.
pub fn kpsewhich(directory: &Path, name: &str) -> TexLibrary {
    let Some(hit) = kpsewhich_line(directory, name) else { return TexLibrary::Missing };
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(PathBuf::from).unwrap_or_default();
    let mut roots: Vec<PathBuf> = kpsewhich_line(directory, "-var-value=TEXMFHOME")
        .map(|list| texmfhome_roots(&list, &home, directory, build_core::ansi_text))
        .unwrap_or_default();
    for variable in ["BIBINPUTS", "TEXBIB"] {
        if let Some(list) = std::env::var_os(variable) {
            roots.extend(search_roots(&list, &home, directory));
        }
    }
    found_library(&hit, &roots, directory, build_core::ansi_text)
}

/// The library at the path `hit` that kpsewhich printed. TeX found a file
/// there, so when its name cannot be told for certain it is not ours to write,
/// nor to hide behind a new one: `Shipped`.
fn found_library(hit: &[u8], roots: &[PathBuf], directory: &Path, ansi: impl Fn(&[u8]) -> Option<String>) -> TexLibrary {
    match build_core::recorded_path(hit, ansi, |path| directory.join(path).is_file()) {
        Some(path) => tex_library(&directory.join(path), roots),
        None => TexLibrary::Shipped,
    }
}

/// `search_roots` of the TEXMFHOME `list` that kpsewhich printed, without the
/// entries that cannot be told for certain: a root makes its files the user's.
fn texmfhome_roots(list: &[u8], home: &Path, directory: &Path, ansi: impl Fn(&[u8]) -> Option<String>) -> Vec<PathBuf> {
    let roots = |entry: &str| search_roots(std::ffi::OsStr::new(entry), home, directory);
    list.split(|byte| *byte == if cfg!(windows) { b';' } else { b':' })
        .filter_map(|entry| build_core::recorded_path(entry, &ansi, |entry| roots(entry).iter().any(|root| root.is_dir())))
        .flat_map(|entry| roots(&entry))
        .collect()
}

/// The directories a BIBINPUTS-style `list` names, with the leading `!!`,
/// `~` and `$HOME` expanded as kpathsea does; relative ones are in `directory`.
fn search_roots(list: &std::ffi::OsStr, home: &Path, directory: &Path) -> Vec<PathBuf> {
    std::env::split_paths(list)
        .filter_map(|entry| {
            let entry = entry.to_string_lossy();
            let entry = entry.trim_start_matches("!!");
            let in_home = ["~", "$HOME", "${HOME}"]
                .iter()
                .find_map(|prefix| entry.strip_prefix(prefix).filter(|rest| rest.is_empty() || rest.starts_with(['/', '\\'])));
            match in_home {
                Some(rest) => Some(home.join(rest.trim_start_matches(['/', '\\']))),
                None => (!entry.is_empty()).then(|| directory.join(entry)),
            }
        })
        .collect()
}

fn kpsewhich_command(directory: &Path, argument: &str) -> std::process::Command {
    use std::collections::HashMap;
    use std::process::Stdio;
    let mut command = std::process::Command::new("kpsewhich");
    command
        .arg(argument)
        .current_dir(directory)
        .envs(build_core::augmented_environment(&HashMap::new()))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    command
}

/// The first line `kpsewhich argument` prints when run in `directory`, as
/// bytes: on Windows its paths are in the ANSI code page.
fn kpsewhich_line(directory: &Path, argument: &str) -> Option<Vec<u8>> {
    let mut child = kpsewhich_command(directory, argument).spawn().ok()?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while child.try_wait().ok()?.is_none() {
        if std::time::Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let mut printed = Vec::new();
    std::io::Read::read_to_end(&mut child.stdout.take()?, &mut printed).ok()?;
    first_line(&printed).map(<[u8]>::to_vec)
}

/// The first line of `printed` without the spaces around it, unless blank.
fn first_line(printed: &[u8]) -> Option<&[u8]> {
    let line = printed.split(|byte| *byte == b'\n').next()?;
    let start = line.iter().position(|byte| !byte.is_ascii_whitespace())?;
    let end = line.iter().rposition(|byte| !byte.is_ascii_whitespace())?;
    Some(&line[start..=end])
}

/// `Own` when the file TeX found at `path` lies in one of the user's `roots`
/// (TEXMFHOME, BIBINPUTS), with its symlinks resolved so a write never
/// replaces a link by a copy. Any other hit is `Shipped`: TeX Live and
/// MiKTeX carry `sample.bib`, `xampl.bib` and more in their own trees.
fn tex_library(path: &Path, roots: &[PathBuf]) -> TexLibrary {
    let resolved = crate::model::standardize(path.to_path_buf());
    if !resolved.is_file() {
        return TexLibrary::Missing;
    }
    let own = roots.iter().any(|root| path.starts_with(root) || resolved.starts_with(crate::model::standardize(root.clone())));
    if own { TexLibrary::Own(resolved) } else { TexLibrary::Shipped }
}

/// What asking Better BibTeX for a pick came back with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ZoteroPick {
    /// The probe failed or did not answer `ready`.
    NotRunning,
    /// The picker's BibTeX; empty when the user cancelled.
    Picked(String),
    Failed(String),
}

/// Probes Better BibTeX (3 s), then waits for the user's pick in Zotero
/// (600 s). `get(url, timeout_secs)` is the GET: `fetch` in the app.
pub fn zotero_pick(get: impl Fn(&str, u64) -> Result<String, String>) -> ZoteroPick {
    match get(BibliographyImport::ZOTERO_PROBE_URL, 3) {
        Ok(body) if body.trim() == "ready" => {}
        _ => return ZoteroPick::NotRunning,
    }
    match get(BibliographyImport::ZOTERO_PICK_URL, 600) {
        Ok(body) => ZoteroPick::Picked(body),
        Err(reason) => ZoteroPick::Failed(reason),
    }
}

/// Resolves the final `(target_path, declared)` off the GTK main loop,
/// invoking `tex_search` (typically `kpsewhich`) only when `linked` is empty
/// and `declared` does not yet exist on disk.
pub fn resolve_import_target(
    main: &Path,
    linked: &[PathBuf],
    declared: Option<PathBuf>,
    tex_search: impl FnOnce(&Path, &str) -> TexLibrary,
) -> (PathBuf, bool) {
    let resolved_declared = declared.and_then(|path| {
        if !linked.is_empty() || path.exists() {
            return Some(path);
        }
        let found = main
            .parent()
            .and_then(|dir| path.strip_prefix(dir).ok()?.to_str().map(|name| tex_search(dir, name)))
            .unwrap_or(TexLibrary::Missing);
        match found {
            TexLibrary::Missing => Some(path),
            TexLibrary::Own(library) => Some(library),
            TexLibrary::Shipped => None,
        }
    });
    BibliographyImport::import_target(main, linked, resolved_declared)
}

/// Like `BibliographyImport::zotero_entries`, but also detects duplicate keys
/// within a single Zotero pick response: identical duplicate entries are
/// collapsed once, while distinct entries sharing a key are disambiguated so
/// conflicting BibTeX entries are never appended and every distinct item is
/// cited. A picked key that `target_bib` gives to a work with another DOI is
/// such a conflict too; without two DOIs to compare, the key is that work.
pub fn zotero_entries(
    bibtex: &str,
    existing_keys: &BTreeSet<String>,
    target_bib: &str,
) -> (Vec<String>, Vec<String>) {
    let (raw_keys, raw_entries) = BibliographyImport::zotero_entries(bibtex, &BTreeSet::new());
    // BibTeX compares keys without regard to ASCII case.
    let mut used: BTreeSet<String> = existing_keys.iter().map(|key| key.to_ascii_lowercase()).collect();
    let mut seen_new_bodies: std::collections::HashMap<String, Vec<String>> = std::collections::HashMap::new();
    let mut cited_keys = Vec::with_capacity(raw_keys.len());
    let mut entries_to_append = Vec::new();

    for (key, entry_src) in raw_keys.into_iter().zip(raw_entries) {
        if existing_keys.contains(&key) {
            let doi = BibliographyImport::doi_for_key(&entry_src, &key);
            let other_work = doi.filter(|doi| {
                BibliographyImport::doi_for_key(target_bib, &key).is_some_and(|own| !own.eq_ignore_ascii_case(doi))
            });
            // The work may be in the file already, under an earlier suffix.
            let known = match other_work {
                None => Some(key.clone()),
                Some(doi) => BibliographyImport::key_for_doi(target_bib, &doi),
            };
            if let Some(known) = known {
                if !cited_keys.contains(&known) {
                    cited_keys.push(known);
                }
                continue;
            }
        }
        let normalized = entry_src.trim().to_string();
        if seen_new_bodies
            .get(&key)
            .is_some_and(|bodies| bodies.iter().any(|b| b == &normalized))
        {
            continue;
        }
        let final_key = if used.contains(&key.to_ascii_lowercase()) {
            next_unique_zotero_key(&key, &used)
        } else {
            key.clone()
        };
        let final_entry = if final_key == key {
            entry_src
        } else {
            rewrite_bibtex_entry_key(&entry_src, &key, &final_key)
        };
        used.insert(final_key.to_ascii_lowercase());
        seen_new_bodies.entry(key).or_default().push(normalized);
        cited_keys.push(final_key);
        entries_to_append.push(final_entry);
    }
    (cited_keys, entries_to_append)
}

/// The first free `base` with a suffix; `used` holds lowercased keys.
fn next_unique_zotero_key(base: &str, used: &BTreeSet<String>) -> String {
    for suffix in 'a'..='z' {
        let candidate = format!("{base}{suffix}");
        if !used.contains(&candidate.to_ascii_lowercase()) {
            return candidate;
        }
    }
    let mut n = 2usize;
    loop {
        let candidate = format!("{base}{n}");
        if !used.contains(&candidate.to_ascii_lowercase()) {
            return candidate;
        }
        n += 1;
    }
}

fn rewrite_bibtex_entry_key(entry: &str, old_key: &str, new_key: &str) -> String {
    if let Some(open) = entry.find('{') {
        let rest = &entry[open + 1..];
        let trimmed_start = rest.len() - rest.trim_start().len();
        let key_start = open + 1 + trimmed_start;
        if entry[key_start..].starts_with(old_key) {
            let key_end = key_start + old_key.len();
            return format!("{}{}{}", &entry[..key_start], new_key, &entry[key_end..]);
        }
    }
    entry.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::io::{Read, Write};

    #[test]
    fn zotero_pick_probes_then_waits_for_the_pick() {
        let calls = RefCell::new(Vec::new());
        let answers = |probe: Result<&str, &str>, pick: Result<&str, &str>| {
            calls.borrow_mut().clear();
            zotero_pick(|url, timeout| {
                calls.borrow_mut().push((url.to_string(), timeout));
                let answer = if url == BibliographyImport::ZOTERO_PROBE_URL { probe } else { pick };
                answer.map(str::to_string).map_err(str::to_string)
            })
        };
        assert_eq!(answers(Err("refused"), Ok("@misc{a,}")), ZoteroPick::NotRunning);
        assert_eq!(calls.borrow().len(), 1, "no pick without a running Better BibTeX");
        assert_eq!(answers(Ok("no"), Ok("@misc{a,}")), ZoteroPick::NotRunning);
        assert_eq!(answers(Ok("ready\n"), Ok("@misc{a,}")), ZoteroPick::Picked("@misc{a,}".into()));
        assert_eq!(
            *calls.borrow(),
            vec![
                (BibliographyImport::ZOTERO_PROBE_URL.to_string(), 3),
                (BibliographyImport::ZOTERO_PICK_URL.to_string(), 600),
            ]
        );
        assert_eq!(answers(Ok("ready"), Ok("")), ZoteroPick::Picked(String::new()));
        assert_eq!(answers(Ok("ready"), Err("timed out")), ZoteroPick::Failed("timed out".into()));
    }

    /// A loopback HTTP server answering each request with the next status
    /// and a 5-byte body.
    fn serve(statuses: &'static [&'static str]) -> (String, std::thread::JoinHandle<Vec<String>>) {
        serve_declaring(statuses, 5)
    }

    /// `serve`, with `length` as the declared Content-Length.
    fn serve_declaring(statuses: &'static [&'static str], length: usize) -> (String, std::thread::JoinHandle<Vec<String>>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://127.0.0.1:{}/better-bibtex/cayw?probe=true", listener.local_addr().unwrap().port());
        let server = std::thread::spawn(move || {
            statuses
                .iter()
                .map(|status| {
                    let (mut stream, _) = listener.accept().unwrap();
                    let mut request = Vec::new();
                    let mut chunk = [0u8; 1024];
                    while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                        let read = stream.read(&mut chunk).unwrap();
                        assert!(read > 0, "request ended early");
                        request.extend_from_slice(&chunk[..read]);
                    }
                    // The client may hang up after the headers (an oversized body).
                    let _ = write!(stream, "HTTP/1.1 {status}\r\nContent-Length: {length}\r\nConnection: close\r\n\r\nready");
                    String::from_utf8_lossy(&request).into_owned()
                })
                .collect()
        });
        (url, server)
    }

    #[test]
    fn fetch_sends_accept_and_user_agent_and_fails_on_http_errors() {
        let (url, server) = serve(&["200 OK", "404 Not Found"]);
        assert_eq!(fetch(&url, Some("application/x-bibtex"), 5, "9.9.9"), Ok("ready".into()));
        let error = fetch(&url, None, 5, "9.9.9").unwrap_err();
        assert!(error.contains("404"), "{error}");
        let requests = server.join().unwrap();
        assert!(requests[0].contains("\r\nAccept: application/x-bibtex\r\n"), "{}", requests[0]);
        assert!(requests[0].contains("\r\nUser-Agent: Pitex/9.9.9\r\n"), "{}", requests[0]);
        assert!(!requests[1].contains("Accept: application/x-bibtex"));
    }

    #[test]
    fn fetch_sends_brackets_and_braces_verbatim_and_refuses_oversized_bodies() {
        let (url, server) = serve(&["200 OK"]);
        assert_eq!(fetch(&format!("{url}&x={{a}}[b]"), None, 5, "9.9.9"), Ok("ready".into()));
        let requests = server.join().unwrap();
        assert!(requests[0].starts_with("GET /better-bibtex/cayw?probe=true&x={a}[b] HTTP/1.1\r\n"), "{}", requests[0]);
        let (url, server) = serve_declaring(&["200 OK"], BibliographyImport::MAX_RESPONSE_BYTES + 1);
        let error = fetch(&url, None, 5, "9.9.9").unwrap_err();
        assert!(error.contains("(63)"), "{error}");
        server.join().unwrap();
    }

    #[test]
    fn capped_refuses_a_body_over_the_limit() {
        assert_eq!(capped(b"ready".to_vec()), Ok("ready".into()));
        assert!(capped(vec![b'a'; BibliographyImport::MAX_RESPONSE_BYTES + 1]).is_err());
    }

    #[test]
    fn fetch_refuses_an_oversized_body_that_declares_no_length() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://127.0.0.1:{}/x", listener.local_addr().unwrap().port());
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = stream.read(&mut [0u8; 1024]);
            // The client may hang up once it has seen too much.
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n");
            let _ = stream.write_all(&vec![b'a'; BibliographyImport::MAX_RESPONSE_BYTES + 1]);
        });
        assert!(fetch(&url, None, 5, "9.9.9").is_err());
        server.join().unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn search_roots_expand_what_kpathsea_expands() {
        let roots = search_roots(std::ffi::OsStr::new("~/bib//:$HOME/b2::!!/abs/x:rel:${HOME}:~other"), Path::new("/h"), Path::new("/p"));
        let expected = ["/h/bib//", "/h/b2", "/abs/x", "/p/rel", "/h", "/p/~other"];
        assert_eq!(roots, expected.map(PathBuf::from));
    }

    #[test]
    fn a_kpsewhich_hit_is_the_users_library_only_inside_the_users_roots() {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("pitex-kpsewhich-{}-{nanos}", std::process::id()));
        let shipped = root.join("texlive/texmf-dist/bibtex/bib/gloss/sample.bib");
        let miktex = root.join("home/.miktex/texmfs/install/bibtex/bib/base/xampl.bib");
        let own = root.join("home/texmf/bibtex/bib/library.bib");
        let export = root.join("home/Zotero/export.bib");
        for file in [&shipped, &miktex, &own, &export] {
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, "@book{a, title = {A}}\n").unwrap();
        }
        let roots = [root.join("home/texmf"), root.join("home/bibinputs//")];
        assert_eq!(tex_library(&shipped, &roots), TexLibrary::Shipped);
        assert_eq!(tex_library(&miktex, &roots), TexLibrary::Shipped);
        assert_eq!(tex_library(&own, &roots), TexLibrary::Own(crate::model::standardize(own.clone())));
        assert_eq!(tex_library(&root.join("home/texmf/absent.bib"), &roots), TexLibrary::Missing);
        assert_eq!(tex_library(&own, &[]), TexLibrary::Shipped);
        // A link in the user's tree to a Zotero export: the write must reach
        // the export, not replace the link.
        #[cfg(unix)]
        {
            let link = root.join("home/bibinputs/zotero.bib");
            std::fs::create_dir_all(link.parent().unwrap()).unwrap();
            std::os::unix::fs::symlink(&export, &link).unwrap();
            assert_eq!(tex_library(&link, &roots), TexLibrary::Own(crate::model::standardize(export)));
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    /// R18W-14: kpsewhich prints paths in the ANSI code page on Windows.
    #[test]
    fn a_kpsewhich_hit_in_the_code_page_is_the_users_library_when_it_is_certain() {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("pitex-kpse-ansi-{}-{nanos}", std::process::id()));
        for file in ["논문/a.bib", "홍/a.bib", "박/a.bib", "ȫ/a.bib", "texmf/a.bib"] {
            let file = root.join(file);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, "@book{a, title = {A}}\n").unwrap();
        }
        // CP949 for the folders below; 홍 and 박 stand for bytes that are UTF-8 too.
        let cp949 = |bytes: &[u8]| {
            let text = [(&b"\xb3\xed\xb9\xae"[..], "논문"), (b"\xc8\xab", "홍"), (b"\xc8\xac", "박")]
                .iter()
                .find_map(|(code, name)| Some((bytes.strip_prefix(*code)?, *name)));
            let (rest, name) = text.unwrap_or((bytes, ""));
            std::str::from_utf8(rest).ok().filter(|rest| rest.is_ascii()).map(|rest| format!("{name}{rest}"))
        };
        let own = |folder: &str| TexLibrary::Own(crate::model::standardize(root.join(folder).join("a.bib")));
        let printed: &[u8] = b"\xb3\xed\xb9\xae/a.bib\r\nsecond \xff line\r\n";
        let hit = first_line(printed).unwrap();
        assert_eq!(hit, b"\xb3\xed\xb9\xae/a.bib");
        assert_eq!(first_line(b" \r\nx\n"), None);

        let list: &[u8] = if cfg!(windows) { b"\xb3\xed\xb9\xae;texmf;\xc8\xab;\xc8\xac;\xff" } else { b"\xb3\xed\xb9\xae:texmf:\xc8\xab:\xc8\xac:\xff" };
        let roots = texmfhome_roots(list, &root, &root, cp949);
        // 홍 and ȫ both exist, so that entry owns nothing.
        assert_eq!(roots, ["논문", "texmf", "박"].map(|folder| root.join(folder)));
        assert_eq!(found_library(hit, &roots, &root, cp949), own("논문"));
        assert_eq!(found_library(b"texmf/a.bib", &roots, &root, cp949), own("texmf"));
        assert_eq!(found_library(b"\xc8\xac/a.bib", &roots, &root, cp949), own("박"));
        // Not in a root of the user's, two files, no exact reading, no file.
        assert_eq!(found_library(hit, &roots[1..], &root, cp949), TexLibrary::Shipped);
        assert_eq!(found_library(b"\xc8\xab/a.bib", &[root.clone()], &root, cp949), TexLibrary::Shipped);
        assert_eq!(found_library(b"\xff/a.bib", &[root.clone()], &root, cp949), TexLibrary::Shipped);
        assert_eq!(found_library(b"\xb3\xed\xb9\xae/b.bib", &roots, &root, cp949), TexLibrary::Missing);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// GTK binds to the first thread that initialises it, so the cases run
    /// in one test.
    #[test]
    #[ignore = "requires GTK display; run alone"]
    fn insert_citation_is_one_undoable_edit_at_the_caret() {
        gtk4::init().unwrap();
        let packages = BTreeSet::from(["natbib".to_string()]);
        for (text, caret, cited) in [
            ("é𝔸 \\cite{a,}", 11, "é𝔸 \\cite{a,b}"),
            ("é𝔸 ", 3, "é𝔸 \\citep{b}"),
        ] {
            let buffer = sourceview5::Buffer::new(None);
            buffer.set_text(text);
            buffer.place_cursor(&buffer.iter_at_offset(caret));
            insert_citation(&buffer, &["b".to_string()], &packages);
            assert_eq!(buffer.text(&buffer.start_iter(), &buffer.end_iter(), true), cited);
            buffer.undo();
            assert_eq!(buffer.text(&buffer.start_iter(), &buffer.end_iter(), true), text);
        }
        // A left-to-right drag leaves the caret at the selection's end; the
        // citation goes in at its start and the selection stays.
        let buffer = sourceview5::Buffer::new(None);
        buffer.set_text("See ab.");
        buffer.select_range(&buffer.iter_at_offset(6), &buffer.iter_at_offset(4));
        insert_citation(&buffer, &["b".to_string()], &packages);
        assert_eq!(buffer.text(&buffer.start_iter(), &buffer.end_iter(), true), "See \\citep{b}ab.");
    }

    #[test]
    fn zotero_entries_disambiguates_colliding_keys_within_one_pick() {
        let pick = "@misc{same,title={one}}\n@misc{same,title={two}}";
        let existing = BTreeSet::new();
        let (keys, entries) = zotero_entries(pick, &existing, "");
        assert_eq!(keys, vec!["same".to_string(), "samea".to_string()]);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0], "@misc{same,title={one}}");
        assert_eq!(entries[1], "@misc{samea,title={two}}");

        // Identical duplicate entries in one pick collapse to a single key/entry.
        let dup = "@misc{same,title={one}}\n@misc{same,title={one}}";
        let (dup_keys, dup_entries) = zotero_entries(dup, &existing, "");
        assert_eq!(dup_keys, vec!["same".to_string()]);
        assert_eq!(dup_entries.len(), 1);
    }

    #[test]
    fn zotero_entries_keep_keys_apart_regardless_of_case() {
        let existing: BTreeSet<String> = ["Smith2020Deep".to_string()].into();
        let pick = "@misc{smith2020deep,title={one}}\n@misc{Jones2021,title={two}}\n@misc{jones2021,title={three}}";
        let (keys, entries) = zotero_entries(pick, &existing, "");
        assert_eq!(keys, ["smith2020deepa", "Jones2021", "jones2021a"]);
        assert_eq!(
            entries,
            ["@misc{smith2020deepa,title={one}}", "@misc{Jones2021,title={two}}", "@misc{jones2021a,title={three}}"]
        );
        // The very key already there is that reference: it is cited, not added.
        let (keys, entries) = zotero_entries("@misc{Smith2020Deep,title={one}}", &existing, "");
        assert_eq!((keys, entries.len()), (vec!["Smith2020Deep".to_string()], 0));
    }

    /// R16L-14: `kim2020` from another Zotero library is another paper.
    #[test]
    fn zotero_entries_never_cite_a_work_with_another_doi() {
        let existing: BTreeSet<String> = ["kim2020".to_string()].into();
        let bib = "@misc{kim2020,title={First},doi={10.1234/First}}\n";
        let other = "@misc{kim2020,title={Second},doi={10.1234/second}}";
        let (keys, entries) = zotero_entries(other, &existing, bib);
        assert_eq!(keys, ["kim2020a"]);
        assert_eq!(entries, ["@misc{kim2020a,title={Second},doi={10.1234/second}}"]);

        // Picked again, the entry just added is cited, not added twice.
        let existing_now: BTreeSet<String> = ["kim2020".to_string(), "kim2020a".to_string()].into();
        for doi in ["10.1234/second", "https://doi.org/10.1234/second", "10.1234/sec\\_ond"] {
            let pick = format!("@misc{{kim2020,title={{Second}},doi={{{doi}}}}}");
            let (keys, entries) = zotero_entries(&pick, &existing, bib);
            assert_eq!(keys, ["kim2020a"], "{doi}");
            let added = format!("{bib}\n{}\n", entries[0]);
            assert_eq!(zotero_entries(&pick, &existing_now, &added), (vec!["kim2020a".to_string()], vec![]), "{doi}");
        }
        let escaped = "@misc{kim2020,title={First},doi={10.1007/978-3\\_24}}\n";
        let raw = "@misc{kim2020,title={First},doi={10.1007/978-3_24}}";
        assert_eq!(zotero_entries(raw, &existing, escaped), (vec!["kim2020".to_string()], vec![]));

        for same in [
            "@misc{kim2020,title={First},doi={10.1234/FIRST}}",
            "@misc{kim2020,title={First},doi={https://doi.org/10.1234/first}}",
            "@misc{kim2020,title={First}}",
        ] {
            assert_eq!(zotero_entries(same, &existing, bib), (vec!["kim2020".to_string()], vec![]), "{same}");
        }
        let no_doi = "@misc{kim2020,title={First}}\n";
        assert_eq!(zotero_entries(other, &existing, no_doi), (vec!["kim2020".to_string()], vec![]));
        // The key belongs to another .bib of the project.
        assert_eq!(zotero_entries(other, &existing, ""), (vec!["kim2020".to_string()], vec![]));
    }

    #[test]
    fn resolve_import_target_runs_tex_search_only_when_declared_is_missing_and_unlinked() {
        let main = PathBuf::from("/proj/main.tex");
        let missing_declared = PathBuf::from("/proj/custom.bib");
        let own_lib = PathBuf::from("/texmf/bibtex/bib/custom.bib");
        let (target, declared) = resolve_import_target(
            &main,
            &[],
            Some(missing_declared.clone()),
            |dir, name| {
                assert_eq!(dir, Path::new("/proj"));
                assert_eq!(name, "custom.bib");
                TexLibrary::Own(own_lib.clone())
            },
        );
        assert_eq!(target, own_lib);
        assert!(declared);

        // When a linked .bib already exists, tex_search is never called.
        let linked = vec![PathBuf::from("/proj/refs.bib")];
        let (target, declared) = resolve_import_target(
            &main,
            &linked,
            Some(missing_declared),
            |_, _| panic!("tex_search must not run when linked bibs exist"),
        );
        assert_eq!(target, PathBuf::from("/proj/refs.bib"));
        assert!(declared);
    }

    #[test]
    fn kpsewhich_command_uses_augmented_environment_path() {
        let expected = build_core::augmented_environment(&std::collections::HashMap::new());
        let command = kpsewhich_command(Path::new("."), "refs.bib");
        let path_env = command
            .get_envs()
            .find(|(k, _)| *k == std::ffi::OsStr::new("PATH"))
            .and_then(|(_, v)| v)
            .map(|v| v.to_string_lossy().into_owned());
        assert_eq!(path_env, expected.get("PATH").cloned());
    }

    #[test]
    fn multi_path_texmfhome_roots_recognize_libraries_in_each_tree() {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("pitex-texmfhome-{}-{nanos}", std::process::id()));
        let first_tree = root.join("tree-a");
        let second_tree = root.join("tree-b");
        let bib = second_tree.join("bibtex/bib/shared.bib");
        std::fs::create_dir_all(&first_tree).unwrap();
        std::fs::create_dir_all(bib.parent().unwrap()).unwrap();
        std::fs::write(&bib, "@article{k, title = {T}}\n").unwrap();
        let joined = std::env::join_paths([&first_tree, &second_tree]).unwrap();
        let roots = search_roots(&joined, &root, &root);
        assert_eq!(roots, vec![first_tree, second_tree]);
        assert_eq!(tex_library(&bib, &roots), TexLibrary::Own(crate::model::standardize(bib)));
        let _ = std::fs::remove_dir_all(&root);
    }
}
