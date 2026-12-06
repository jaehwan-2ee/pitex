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
    let mut roots: Vec<PathBuf> = kpsewhich_line(directory, "-var-value=TEXMFHOME").map(PathBuf::from).into_iter().collect();
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(PathBuf::from).unwrap_or_default();
    for variable in ["BIBINPUTS", "TEXBIB"] {
        if let Some(list) = std::env::var_os(variable) {
            roots.extend(search_roots(&list, &home, directory));
        }
    }
    tex_library(&directory.join(hit), &roots)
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

/// The first line `kpsewhich argument` prints when run in `directory`.
fn kpsewhich_line(directory: &Path, argument: &str) -> Option<String> {
    use std::process::Stdio;
    let mut command = std::process::Command::new("kpsewhich");
    command.arg(argument).current_dir(directory).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let mut child = command.spawn().ok()?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while child.try_wait().ok()?.is_none() {
        if std::time::Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let mut printed = String::new();
    std::io::Read::read_to_string(&mut child.stdout.take()?, &mut printed).ok()?;
    printed.lines().next().map(|line| line.trim().to_string()).filter(|line| !line.is_empty())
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
}
