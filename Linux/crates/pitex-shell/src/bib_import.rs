//! GAP-04 shell glue: citation insertion into the editor buffer, and the
//! Better BibTeX / doi.org / Open Library requests (blocking `curl`, run
//! off the GTK main loop). The domain rules live in
//! `language_core::BibliographyImport`.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use gtk4::prelude::*;
use language_core::BibliographyImport;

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
    crate::search::apply_utf16_edit(buffer, range, &insertion);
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

/// The user's own copy of `name` that TeX finds from `directory` (on
/// BIBINPUTS or in TEXMFHOME). None without a TeX installation, a match or
/// an answer within two seconds.
pub fn kpsewhich(directory: &Path, name: &str) -> Option<PathBuf> {
    use std::process::Stdio;
    let mut command = std::process::Command::new("kpsewhich");
    command.arg(name).current_dir(directory).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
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
    let mut found = String::new();
    std::io::Read::read_to_string(&mut child.stdout.take()?, &mut found).ok()?;
    user_library(&directory.join(found.lines().next()?.trim()))
}

/// `path` with its symlinks resolved, so a write never replaces a link by a
/// copy. None for a file of the TeX distribution: TeX Live ships
/// `sample.bib`, `report.bib` and more, which are not the user's library.
fn user_library(path: &Path) -> Option<PathBuf> {
    let path = crate::model::standardize(path.to_path_buf());
    let shipped = path.components().any(|part| {
        let part = part.as_os_str().to_string_lossy().to_ascii_lowercase();
        part == "texmf-dist" || part.contains("miktex")
    });
    (path.is_file() && !shipped).then_some(path)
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
    fn a_body_over_the_cap_is_refused_whatever_curl_let_through() {
        assert_eq!(capped(b"ready".to_vec()), Ok("ready".into()));
        assert!(capped(vec![b'a'; BibliographyImport::MAX_RESPONSE_BYTES + 1]).is_err());
    }

    #[test]
    fn a_kpsewhich_hit_counts_only_outside_the_tex_distribution() {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("pitex-kpsewhich-{}-{nanos}", std::process::id()));
        let shipped = root.join("texlive/texmf-dist/bibtex/bib/gloss/sample.bib");
        let own = root.join("home/texmf/bibtex/bib/library.bib");
        for file in [&shipped, &own] {
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, "@book{a, title = {A}}\n").unwrap();
        }
        let own = crate::model::standardize(own);
        assert_eq!(user_library(&shipped), None);
        assert_eq!(user_library(&own), Some(own.clone()));
        assert_eq!(user_library(&root.join("home/texmf/bibtex/bib/absent.bib")), None);
        // A write must reach the file a link points at, not replace the link.
        #[cfg(unix)]
        {
            let link = root.join("home/texmf/bibtex/bib/link.bib");
            std::os::unix::fs::symlink(&own, &link).unwrap();
            assert_eq!(user_library(&link), Some(own));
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
