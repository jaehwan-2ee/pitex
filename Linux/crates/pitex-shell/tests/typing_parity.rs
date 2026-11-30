//! Run with: xvfb-run -a cargo test -p pitex-shell --test typing_parity -- --ignored
//!
//! Random editing of a real document through the GTK adapter and a real
//! DocumentSession: typing, deleting, replacing, undo and redo, with saves
//! (text-neutral revision bumps) and external writes landing in between.
//! After every step the session holds exactly the buffer's text.
//! One `#[test]` per binary: GTK can only be initialized once per process.
use app_ports::{DocumentMutationResult, DocumentSnapshot};
use document_session_core::{DiskContentHash, DocumentMutation, DocumentSession};
use gtk4::prelude::*;
use gtk_editor_adapter::{FnSessionClient, GtkEditorAdapter, SessionClient};
use project_core::ProjectFile;
use std::rc::Rc;
use tex_domain::{NormalizedRelativePath, StableDocumentID};

/// `app_ui::session_client`'s shape: Ok → Applied, any rejection →
/// Rejected carrying the current session snapshot.
fn session_client(session: DocumentSession) -> Rc<dyn SessionClient> {
    let snap = session.clone();
    let submit = session;
    Rc::new(FnSessionClient::new(
        move || {
            let s = snap.snapshot();
            DocumentSnapshot { revision: s.revision, text: s.text }
        },
        move |mutation| {
            match submit.apply(
                DocumentMutation::ReplaceRange {
                    utf16_offset: mutation.range.location,
                    utf16_length: mutation.range.length,
                    text: mutation.replacement.clone(),
                },
                mutation.base_revision,
            ) {
                Ok(s) => DocumentMutationResult::Applied(DocumentSnapshot { revision: s.revision, text: s.text }),
                Err(_) => {
                    let s = submit.snapshot();
                    DocumentMutationResult::Rejected {
                        current: DocumentSnapshot { revision: s.revision, text: s.text },
                    }
                }
            }
        },
    ))
}

struct Rng(u64);
impl Rng {
    fn next(&mut self, bound: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % bound.max(1) as u64) as usize
    }
}

fn buffer_text(buffer: &sourceview5::Buffer) -> String {
    let (start, end) = buffer.bounds();
    buffer.text(&start, &end, true).to_string()
}

fn drain() {
    let context = gtk4::glib::MainContext::default();
    while context.pending() {
        context.iteration(false);
    }
}

#[test]
#[ignore = "requires a GTK display (use xvfb-run)"]
fn random_editing_keeps_the_session_equal_to_the_buffer() {
    gtk4::init().unwrap();
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../Fixtures/projects/large/main.tex");
    let large = std::fs::read_to_string(path).unwrap();
    let mut cut = 60_000;
    while !large.is_char_boundary(cut) {
        cut += 1;
    }
    let documents = [large[..cut].to_string(), "a\r\nb\u{1F600}c\u{00E9}\n".to_string(), String::new()];
    let inserts = ["x", " ", "\u{1F600}", "\u{00E9}", "\r\n", "\n", "\\begin{equation}", "\u{10348}y"];
    for (seed, document) in documents.iter().enumerate() {
        let mut rng = Rng(0xD1B5_4A32_D192_ED03 ^ seed as u64);
        let file = ProjectFile {
            document_id: StableDocumentID::new("main").unwrap(),
            path: NormalizedRelativePath::new("main.tex").unwrap(),
        };
        let session = DocumentSession::new(&file, document.clone(), None);
        let adapter = GtkEditorAdapter::make(session_client(session.clone()));
        let buffer = adapter.buffer().clone();
        for step in 0..1500 {
            let chars = buffer.char_count();
            let at = rng.next(chars as usize + 1) as i32;
            match rng.next(12) {
                0..=3 => {
                    buffer.begin_user_action();
                    buffer.insert(&mut buffer.iter_at_offset(at), inserts[rng.next(inserts.len())]);
                    buffer.end_user_action();
                }
                4 | 5 => {
                    let end = (at + 1 + rng.next(4) as i32).min(chars);
                    buffer.begin_user_action();
                    buffer.delete(&mut buffer.iter_at_offset(at), &mut buffer.iter_at_offset(end));
                    buffer.end_user_action();
                }
                6 => {
                    // Typing over a selection: one user action, two edits.
                    let end = (at + rng.next(5) as i32).min(chars);
                    buffer.select_range(&buffer.iter_at_offset(at), &buffer.iter_at_offset(end));
                    buffer.begin_user_action();
                    buffer.delete_selection(true, true);
                    buffer.insert_at_cursor(inserts[rng.next(inserts.len())]);
                    buffer.end_user_action();
                }
                7 => adapter.undo(),
                8 => adapter.redo(),
                9 => {
                    // Autosave or a pre-build persist: the revision moves, the
                    // text does not; the next keystroke rebases.
                    let snapshot = session.snapshot();
                    session
                        .apply(
                            DocumentMutation::CommitSave {
                                written_disk_hash: DiskContentHash::hashing(&snapshot.text),
                            },
                            snapshot.revision,
                        )
                        .unwrap();
                }
                10 => {
                    // An external or agent write; half the time the editor
                    // refreshes, otherwise the next keystroke merges onto it.
                    let snapshot = session.snapshot();
                    session
                        .apply(
                            DocumentMutation::ReplaceRange { utf16_offset: 0, utf16_length: 0, text: "%ext\n".into() },
                            snapshot.revision,
                        )
                        .unwrap();
                    if rng.next(2) == 0 {
                        adapter.refresh_from_session();
                    }
                }
                _ => {
                    buffer.place_cursor(&buffer.iter_at_offset(at));
                    buffer.insert_at_cursor(inserts[rng.next(inserts.len())]);
                }
            }
            drain();
            let shown = buffer_text(&buffer);
            let held = session.snapshot().text.to_string();
            if held != shown {
                // An external write not yet merged: the next keystroke sends it.
                buffer.insert(&mut buffer.end_iter(), "z");
                drain();
                assert_eq!(session.snapshot().text.to_string(), buffer_text(&buffer), "document {seed}, step {step}");
            }
            assert_eq!(adapter.text(), buffer_text(&buffer));
            // The selection in UTF-16 units, as a walk over the buffer text counts it.
            let from = rng.next(buffer.char_count() as usize + 1) as i32;
            let to = (from + rng.next(6) as i32).min(buffer.char_count());
            buffer.select_range(&buffer.iter_at_offset(from), &buffer.iter_at_offset(to));
            let shown = buffer_text(&buffer);
            let units = |chars: i32| shown.chars().take(chars as usize).map(char::len_utf16).sum::<usize>() as i64;
            let range = adapter.selected_range();
            assert_eq!((range.location, range.length), (units(from), units(to) - units(from)), "document {seed}, step {step}");
        }
    }
}
