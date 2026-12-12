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
    let (session, buffer) = attach(state, text);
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

fn attach(state: &Rc<RefCell<AppState>>, text: &str) -> (DocumentSession, sourceview5::Buffer) {
    let file = project_core::ProjectFile {
        document_id: tex_domain::StableDocumentID::new("main").unwrap(),
        path: tex_domain::NormalizedRelativePath::new("main.tex").unwrap(),
    };
    let session = DocumentSession::new(&file, text.to_string(), None);
    state.borrow_mut().model.document_snapshot = Some(session.snapshot());
    state.borrow_mut().attach_session(session.clone());
    drain();
    let buffer = state.borrow().editor.as_ref().unwrap().buffer().clone();
    (session, buffer)
}

/// UI publications (each refreshes the selection attachment) after one
/// key typed into `occurrences` multi-cursor selections: the burst of
/// session commits publishes the newest snapshot once.
fn publications_after_multi_cursor_key(state: &Rc<RefCell<AppState>>, occurrences: usize) -> usize {
    let line = "\\cite{foo} and text.\n";
    let text = line.repeat(occurrences);
    let (session, buffer) = attach(state, &text);
    buffer.select_range(&buffer.iter_at_offset(6), &buffer.iter_at_offset(9));
    let mc = state.borrow().multi_cursor.clone().unwrap();
    mc.select_all_occurrences();
    drain();
    let published = Rc::new(Cell::new(0));
    let count = published.clone();
    state.borrow_mut().model.on_selection_attachment = Some(Box::new(move |_| count.set(count.get() + 1)));

    assert!(mc.handle_key(gdk::Key::x, gdk::ModifierType::empty()));
    drain();
    let published = published.get();
    let expected = text.replace("{foo}", "{x}");
    assert_eq!(session.snapshot().text.to_string(), expected);
    let st = state.borrow();
    let snapshot = st.model.document_snapshot.as_ref().unwrap();
    assert_eq!(snapshot.revision, session.snapshot().revision, "the newest revision is published");
    assert_eq!(snapshot.text.to_string(), expected);
    drop(st);
    buffer.undo();
    drain();
    assert_eq!(session.snapshot().text.to_string(), text, "one Undo restores every occurrence");
    state.borrow_mut().model.on_selection_attachment = None;
    published
}

/// Median cost of the selection update (the idle after the marks move) for
/// a one-character selection at the start and at the end of `text`.
fn selection_ms(state: &Rc<RefCell<AppState>>, text: &str) -> (f64, f64) {
    let (_session, buffer) = attach(state, text);
    let end = buffer.char_count() - 40;
    let mut medians = [0.0; 2];
    for (median_ms, base) in medians.iter_mut().zip([0, end]) {
        let mut times = Vec::new();
        for i in 0..31 {
            buffer.select_range(&buffer.iter_at_offset(base + i), &buffer.iter_at_offset(base + i + 1));
            let t = Instant::now();
            drain();
            times.push(t.elapsed().as_secs_f64() * 1e3);
        }
        *median_ms = median(times);
    }
    (medians[0], medians[1])
}

/// Toggle Comment on `B` of `😀B text`: the `%` shifts the selection by one
/// UTF-16 unit, so the selection taken before the edit would start inside
/// the emoji of the new text.
fn comment_after_an_emoji_selection(state: &Rc<RefCell<AppState>>) {
    let (session, buffer) = attach(state, "😀B text\n");
    let seen = Rc::new(RefCell::new(Vec::new()));
    let sink = seen.clone();
    state.borrow_mut().model.on_selection_attachment = Some(Box::new(move |a| sink.borrow_mut().push(a)));
    buffer.select_range(&buffer.iter_at_offset(1), &buffer.iter_at_offset(2));
    drain();
    seen.borrow_mut().clear();

    state.borrow_mut().toggle_comment_action();
    drain();
    assert_eq!(session.snapshot().text.to_string(), "%😀B text\n");
    // Replacing the line may collapse the selection: no chip, or `B`.
    let last = seen.borrow().last().cloned().expect("the edit refreshed the selection chip");
    let last = last.map(|(_, start, end, selected)| (start, end, selected));
    assert!(matches!(&last, None | Some((1, 1, _))) && last.as_ref().map_or(true, |a| a.2 == "B"), "{last:?}");
    buffer.undo();
    drain();
    assert_eq!(session.snapshot().text.to_string(), "😀B text\n");
    state.borrow_mut().model.on_selection_attachment = None;
}

/// Toggle Comment right after a keystroke, before the idle that publishes
/// the snapshot: the comment applies to the text the keystroke made.
fn comment_right_after_typing(state: &Rc<RefCell<AppState>>) {
    let (session, buffer) = attach(state, "body alpha here\n");
    buffer.place_cursor(&buffer.iter_at_offset(6));
    drain();

    buffer.insert_interactive_at_cursor("z", true);
    state.borrow_mut().toggle_comment_action();
    drain();
    assert_eq!(session.snapshot().text.to_string(), "%body azlpha here\n");
    buffer.undo();
    drain();
    assert_eq!(session.snapshot().text.to_string(), "body azlpha here\n");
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

    for occurrences in [100, 500, 1500] {
        let published = publications_after_multi_cursor_key(&state, occurrences);
        println!("{occurrences} replacements: {published} UI publications");
        // The burst's snapshot, plus the selection update after the carets move.
        assert!(published <= 2, "{occurrences} replacements published the UI {published} times");
    }

    let (small_start, small_end) = selection_ms(&state, &document(256 << 10));
    let (large_start, large_end) = selection_ms(&state, &document(8 << 20));
    let (huge_start, huge_end) = selection_ms(&state, &document(24 << 20));
    println!(
        "selection ms: 256 KB start {small_start:.3} end {small_end:.3}; \
         8 MB start {large_start:.3} end {large_end:.3}; 24 MB start {huge_start:.3} end {huge_end:.3}"
    );
    // The selection's cost tracks its length, not where it sits.
    for large in [small_end, large_start, large_end, huge_start, huge_end] {
        assert!(large < small_start * 2.0 + 0.5, "{large:.3} ms vs 256 KB start {small_start:.3} ms");
    }

    comment_after_an_emoji_selection(&state);
    comment_right_after_typing(&state);
    STATE.with(|s| s.borrow_mut().take());
}
