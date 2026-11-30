//! A keystroke through the real AppState: the adapter's change hook, the
//! session apply and the idle that publishes the snapshot. Its cost must not
//! grow with the document.
use super::*;
use std::time::Instant;

fn drain() {
    let context = glib::MainContext::default();
    while context.pending() {
        context.iteration(false);
    }
}

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    v[v.len() / 2]
}

/// `Fixtures/projects/large/main.tex` (real LaTeX with astral characters),
/// cut or repeated to at least `bytes`.
fn document(bytes: usize) -> String {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../Fixtures/projects/large/main.tex");
    let fixture = std::fs::read_to_string(path).unwrap();
    let mut text = fixture.repeat(bytes / fixture.len() + 1);
    let mut cut = bytes;
    while !text.is_char_boundary(cut) {
        cut += 1;
    }
    text.truncate(cut);
    text
}

/// Median cost of one typed character and one backspace at mid-document,
/// change hook plus the idles it queues.
fn keystroke_ms(state: &Rc<RefCell<AppState>>, text: &str) -> (f64, f64) {
    let file = project_core::ProjectFile {
        document_id: tex_domain::StableDocumentID::new("main").unwrap(),
        path: tex_domain::NormalizedRelativePath::new("main.tex").unwrap(),
    };
    let session = DocumentSession::new(&file, text.to_string(), None);
    state.borrow_mut().model.document_snapshot = Some(session.snapshot());
    state.borrow_mut().attach_session(session.clone());
    drain();
    let editor = state.borrow().editor.as_ref().unwrap().clone();
    let buffer = editor.buffer().clone();
    buffer.place_cursor(&buffer.iter_at_offset(buffer.char_count() / 2));
    drain();
    let (mut typed, mut erased) = (Vec::new(), Vec::new());
    for _ in 0..31 {
        let t = Instant::now();
        buffer.insert_at_cursor("x");
        drain();
        typed.push(t.elapsed().as_secs_f64() * 1e3);
        let t = Instant::now();
        let mut at = buffer.iter_at_mark(&buffer.get_insert());
        buffer.backspace(&mut at, false, true);
        drain();
        erased.push(t.elapsed().as_secs_f64() * 1e3);
    }
    buffer.insert_at_cursor("ok");
    drain();
    let (start, end) = buffer.bounds();
    assert_eq!(session.snapshot().text.to_string(), buffer.text(&start, &end, true).as_str());
    (median(typed), median(erased))
}

/// Ctrl+S right after typing, before the idle that publishes the snapshot
/// has run (GTK layout of a large file starves idles for minutes): the
/// typed text reaches the disk.
fn save_right_after_typing(state: &Rc<RefCell<AppState>>) {
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let root = std::env::temp_dir().join(format!("pitex-typing-save-{}-{stamp}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let url = root.join("main.tex");
    std::fs::write(&url, "\\section{A}\nbody\n").unwrap();
    let file = project_core::ProjectFile {
        document_id: tex_domain::StableDocumentID::new("main").unwrap(),
        path: tex_domain::NormalizedRelativePath::new("main.tex").unwrap(),
    };
    let session = DocumentSession::new(&file, std::fs::read_to_string(&url).unwrap(), None);
    {
        let mut st = state.borrow_mut();
        st.model.project_url = Some(root.clone());
        st.model.active_document_url = Some(url.clone());
        st.model.registered_sessions = vec![session.clone()];
        st.model.read_write = true;
        st.model.document_snapshot = Some(session.snapshot());
        st.attach_session(session.clone());
    }
    drain();
    let buffer = state.borrow().editor.as_ref().unwrap().buffer().clone();
    buffer.place_cursor(&buffer.end_iter());
    buffer.insert_at_cursor("typed");
    state.borrow_mut().save_action();
    state.borrow_mut().model.wait_for_pending_writes();
    assert_eq!(std::fs::read_to_string(&url).unwrap(), "\\section{A}\nbody\ntyped");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
#[ignore = "requires a GTK display"]
fn keystroke_cost_does_not_grow_with_the_document() {
    adw::init().unwrap();
    let (tx, _rx) = std::sync::mpsc::channel();
    let state = Rc::new(RefCell::new(AppState::new(
        SettingsStore::new(Preferences::default()),
        tx,
        "typing".into(),
    )));
    STATE.with(|s| *s.borrow_mut() = Some(state.clone()));
    UI.with(|ui| {
        *ui.editor_scroller.borrow_mut() = Some(gtk4::ScrolledWindow::new());
        *ui.minimap.borrow_mut() = Some(sourceview5::Map::new());
        *ui.search_count.borrow_mut() = Some(gtk4::Label::new(None));
        *ui.ghost_label.borrow_mut() = Some(gtk4::Label::new(None));
        *ui.editor_overlay.borrow_mut() = Some(gtk4::Overlay::new());
    });
    let (small_typed, small_erased) = keystroke_ms(&state, &document(256 << 10));
    let (large_typed, large_erased) = keystroke_ms(&state, &document(8 << 20));
    println!(
        "keystroke ms: 256 KB type {small_typed:.3} erase {small_erased:.3}; \
         8 MB type {large_typed:.3} erase {large_erased:.3}"
    );
    // A 32x larger document may cost noise, not 32x the work.
    for (small, large) in [(small_typed, large_typed), (small_erased, large_erased)] {
        assert!(large < small * 2.0 + 0.5, "8 MB {large:.3} ms vs 256 KB {small:.3} ms");
    }
    save_right_after_typing(&state);
    STATE.with(|s| s.borrow_mut().take());
}
