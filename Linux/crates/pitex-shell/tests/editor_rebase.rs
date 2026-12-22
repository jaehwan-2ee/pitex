//! Run with: xvfb-run -a cargo test -p pitex-shell --test editor_rebase -- --ignored
//!
//! `commitSave`/`recordExternalChange`/`resolveConflict` bump the session
//! revision without the adapter knowing — the next native edit used to be
//! rejected and the buffer wholesale-replaced, losing the keystroke and
//! corrupting IME compositions. These run a real DocumentSession behind the
//! same `FnSessionClient` bridge `app_ui::session_client` builds.
//! One `#[test]` per binary: GTK can only be initialized once per process.
use app_ports::{DocumentMutationResult, DocumentSnapshot};
use document_session_core::{DiskContentHash, DocumentSession};
use gtk4::prelude::*;
use gtk_editor_adapter::{FnSessionClient, GtkEditorAdapter, SessionClient};
use project_core::ProjectFile;
use std::rc::Rc;
use tex_domain::{NormalizedRelativePath, StableDocumentID};

fn real_session(text: &str) -> DocumentSession {
    let file = ProjectFile {
        document_id: StableDocumentID::new("main").unwrap(),
        path: NormalizedRelativePath::new("main.tex").unwrap(),
    };
    DocumentSession::new(&file, text.to_string(), None)
}

/// `app_ui::session_client` verbatim shape: Ok → Applied, any rejection →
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
                document_session_core::DocumentMutation::ReplaceRange {
                    utf16_offset: mutation.range.location,
                    utf16_length: mutation.range.length,
                    text: mutation.replacement.clone(),
                },
                mutation.base_revision,
            ) {
                Ok(s) => DocumentMutationResult::Applied(
                    DocumentSnapshot { revision: s.revision, text: s.text },
                ),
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

/// The pre-build/pre-agent save path: a text-neutral revision bump.
fn commit_save(session: &DocumentSession) {
    let revision = session.snapshot().revision;
    session
        .apply(
            document_session_core::DocumentMutation::CommitSave {
                written_disk_hash: DiskContentHash::hashing(&session.snapshot().text),
            },
            revision,
        )
        .unwrap();
}

fn caret_offset(buffer: &sourceview5::Buffer) -> i32 {
    buffer.iter_at_mark(&buffer.get_insert()).offset()
}

#[test]
#[ignore = "requires a GTK display (use xvfb-run)"]
fn stale_base_rebase_and_caret_regressions() {
    gtk4::init().unwrap();

    // 1. Type "ab", bump the revision text-neutrally (CommitSave), then insert
    //    "%" at offset 1 — the keystroke must survive the rebase.
    let session = real_session("ab");
    let adapter = GtkEditorAdapter::make(session_client(session.clone()));
    commit_save(&session);
    let buffer = adapter.buffer();
    buffer.place_cursor(&buffer.iter_at_offset(1));
    buffer.insert_at_cursor("%");
    assert_eq!(adapter.text(), "a%b");
    assert_eq!(session.snapshot().text, "a%b");
    assert_eq!(caret_offset(&buffer), 2);

    // 2. Save→build→agent persist cycles landing between every keystroke.
    let session = real_session("");
    let adapter = GtkEditorAdapter::make(session_client(session.clone()));
    let buffer = adapter.buffer();
    for ch in ["a", "%", "b"] {
        commit_save(&session);
        buffer.place_cursor(&buffer.end_iter());
        buffer.insert_at_cursor(ch);
    }
    assert_eq!(adapter.text(), "a%b");
    assert_eq!(session.snapshot().text, "a%b");
    assert_eq!(caret_offset(&buffer), 3);

    // 3. An external change BEFORE the caret (ResolveConflict with a prefix)
    //    followed by refresh must shift the caret by the inserted length and
    //    keep it on the same logical character.
    let session = real_session("aXb");
    let adapter = GtkEditorAdapter::make(session_client(session.clone()));
    let buffer = adapter.buffer();
    buffer.place_cursor(&buffer.iter_at_offset(2));
    let revision = session.snapshot().revision;
    session
        .apply(
            document_session_core::DocumentMutation::ResolveConflict {
                text: "prefix_aXb".into(),
                disk_baseline_hash: DiskContentHash::hashing("prefix_aXb"),
            },
            revision,
        )
        .unwrap();
    adapter.refresh_from_session();
    assert_eq!(adapter.text(), "prefix_aXb");
    assert_eq!(caret_offset(&buffer), 2 + "prefix_".len() as i32);
    assert_eq!(buffer.iter_at_mark(&buffer.get_insert()).char(), 'b');

    // 4. Shift+Return in the editor fires the build callback and is consumed;
    //    extra modifiers leave it alone.
    let view = sourceview5::View::new();
    let built = Rc::new(std::cell::Cell::new(0u32));
    let marked = Rc::new(std::cell::Cell::new(false));
    let controller = pitex_shell::app_ui::install_build_key(
        &view,
        Rc::new({
            let marked = marked.clone();
            move || marked.get()
        }),
        Rc::new({
            let built = built.clone();
            move || built.set(built.get() + 1)
        }),
    );
    let press = |key: gtk4::gdk::Key, state: gtk4::gdk::ModifierType| -> bool {
        controller.emit_by_name::<bool>("key-pressed", &[&key, &0u32, &state])
    };
    assert!(press(gtk4::gdk::Key::Return, gtk4::gdk::ModifierType::SHIFT_MASK));
    assert_eq!(built.get(), 1);
    assert!(view.buffer().text(&view.buffer().start_iter(), &view.buffer().end_iter(), true).is_empty());
    // KP_Enter too.
    assert!(press(gtk4::gdk::Key::KP_Enter, gtk4::gdk::ModifierType::SHIFT_MASK));
    assert_eq!(built.get(), 2);
    // Extra modifiers pass through.
    assert!(!press(gtk4::gdk::Key::Return, gtk4::gdk::ModifierType::SHIFT_MASK | gtk4::gdk::ModifierType::CONTROL_MASK));
    assert_eq!(built.get(), 2);
    // An IM that composes and has no use for the key does not cost the build.
    marked.set(true);
    assert!(press(gtk4::gdk::Key::Return, gtk4::gdk::ModifierType::SHIFT_MASK));
    assert_eq!(built.get(), 3);

    // 5. Return on an `\item` line continues the list in one undo step, also
    //    at the end of an IME composition; a chord, another owner of the keys
    //    or a line without `\item` keeps the plain newline.
    let view = sourceview5::View::new();
    let marked = Rc::new(std::cell::Cell::new(false));
    let yields = Rc::new(std::cell::Cell::new(false));
    let controller = pitex_shell::app_ui::install_list_item_key(
        &view,
        Rc::new({
            let marked = marked.clone();
            move || marked.get()
        }),
        Rc::new({
            let yields = yields.clone();
            move || yields.get()
        }),
    );
    let press = |key: gtk4::gdk::Key, state: gtk4::gdk::ModifierType| -> bool {
        controller.emit_by_name::<bool>("key-pressed", &[&key, &0u32, &state])
    };
    let buffer = view.buffer().downcast::<sourceview5::Buffer>().unwrap();
    let text = || buffer.text(&buffer.start_iter(), &buffer.end_iter(), true).to_string();
    let original = "\\begin{itemize}\n\\item 한글 😀\n\\end{itemize}";
    buffer.begin_irreversible_action();
    buffer.set_text(original);
    buffer.end_irreversible_action();
    let item_end = "\\begin{itemize}\n\\item 한글 😀".chars().count() as i32;
    let plain = gtk4::gdk::ModifierType::empty();
    buffer.place_cursor(&buffer.iter_at_offset(item_end));
    assert!(press(gtk4::gdk::Key::Return, plain));
    assert_eq!(text(), "\\begin{itemize}\n\\item 한글 😀\n\\item \n\\end{itemize}");
    assert_eq!(caret_offset(&buffer), item_end + "\n\\item ".len() as i32);
    buffer.undo();
    assert_eq!(text(), original);
    buffer.place_cursor(&buffer.iter_at_offset(item_end));
    assert!(!press(gtk4::gdk::Key::Return, gtk4::gdk::ModifierType::CONTROL_MASK));
    yields.set(true);
    assert!(!press(gtk4::gdk::Key::Return, plain));
    yields.set(false);
    marked.set(true);
    assert!(press(gtk4::gdk::Key::Return, plain));
    assert_eq!(text(), "\\begin{itemize}\n\\item 한글 😀\n\\item \n\\end{itemize}");
    marked.set(false);
    buffer.undo();
    buffer.place_cursor(&buffer.iter_at_offset(3));
    assert!(!press(gtk4::gdk::Key::Return, plain));
    assert_eq!(text(), original);

    // An external reload or agent write moves the session text while the
    // adapter still holds the old text: the next keystroke is rejected with
    // diverged text. Both the keystroke and the external change survive.
    let session = real_session("one\ntwo\n");
    let adapter = GtkEditorAdapter::make(session_client(session.clone()));
    let revision = session.snapshot().revision;
    session
        .apply(document_session_core::DocumentMutation::ReplaceText("one\nTWO changed\n".into()), revision)
        .unwrap();
    let buffer = adapter.buffer();
    buffer.place_cursor(&buffer.iter_at_offset(3));
    buffer.insert_at_cursor("!");
    assert_eq!(adapter.text(), "one!\nTWO changed\n");
    assert_eq!(session.snapshot().text, "one!\nTWO changed\n");
    assert_eq!(caret_offset(&buffer), 4);

    // 5. selected_range stays exact in UTF-16 units across astral edits.
    let utf16_caret = |adapter: &GtkEditorAdapter| adapter.selected_range().location;
    let session = real_session("a😀b");
    let adapter = GtkEditorAdapter::make(session_client(session.clone()));
    let buffer = adapter.buffer();
    buffer.place_cursor(&buffer.iter_at_offset(3));
    assert_eq!(utf16_caret(&adapter), 4);
    buffer.select_range(&buffer.iter_at_offset(1), &buffer.iter_at_offset(3));
    assert_eq!((adapter.selected_range().location, adapter.selected_range().length), (1, 3));
    let (mut s, mut e) = (buffer.iter_at_offset(1), buffer.iter_at_offset(2));
    buffer.delete(&mut s, &mut e);
    buffer.place_cursor(&buffer.iter_at_offset(2));
    assert_eq!(utf16_caret(&adapter), 2);
    let session = real_session("ab");
    let adapter = GtkEditorAdapter::make(session_client(session.clone()));
    let buffer = adapter.buffer();
    buffer.place_cursor(&buffer.end_iter());
    buffer.insert_at_cursor("é");
    assert_eq!(utf16_caret(&adapter), 3);
    buffer.insert_at_cursor("😀");
    assert_eq!(utf16_caret(&adapter), 5);
    adapter.apply(DocumentSnapshot { revision: session.snapshot().revision, text: "😀😀".into() });
    buffer.place_cursor(&buffer.end_iter());
    assert_eq!(utf16_caret(&adapter), 4);

    // The change hook mirrors each edit into the submitted text instead of
    // copying the buffer: multibyte inserts, deletes, a replace and undo
    // must all reach the session intact.
    let session = real_session("héllo wörld");
    let adapter = GtkEditorAdapter::make(session_client(session.clone()));
    let buffer = adapter.buffer();
    let (mut s, mut e) = (buffer.iter_at_offset(1), buffer.iter_at_offset(7));
    buffer.delete(&mut s, &mut e);
    assert_eq!(session.snapshot().text, "hörld");
    buffer.insert(&mut buffer.iter_at_offset(1), "€😀ü");
    assert_eq!(session.snapshot().text, "h€😀üörld");
    buffer.begin_user_action();
    let (mut s, mut e) = (buffer.iter_at_offset(2), buffer.iter_at_offset(4));
    buffer.delete(&mut s, &mut e);
    buffer.insert(&mut s, "ç");
    buffer.end_user_action();
    assert_eq!(session.snapshot().text, "h€çörld");
    buffer.undo();
    assert_eq!(session.snapshot().text, "h€😀üörld");
    assert_eq!(session.snapshot().text, adapter.text());

    // 6. A caret move in a large document must not copy the text before
    //    the caret: 500 reads at the end of 8 MB stay far under a copy each.
    let session = real_session(&"x".repeat(8 << 20));
    let adapter = GtkEditorAdapter::make(session_client(session.clone()));
    let buffer = adapter.buffer();
    buffer.place_cursor(&buffer.end_iter());
    let started = std::time::Instant::now();
    for _ in 0..500 {
        assert_eq!(utf16_caret(&adapter), 8 << 20);
    }
    let elapsed = started.elapsed();
    eprintln!("selected_range at 8 MB caret: {:.1} us/call", elapsed.as_secs_f64() * 1e6 / 500.0);
    assert!(elapsed < std::time::Duration::from_millis(50), "500 selected_range calls took {elapsed:?}");
}
