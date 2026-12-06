//! Typing-pause structure refresh, session attach, and idle crash recovery
//! budgets on an 8 MB document.
use super::*;
use std::time::Instant;

fn drain() {
    let context = glib::MainContext::default();
    while context.pending() {
        context.iteration(false);
    }
}

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(f64::total_cmp);
    v[v.len() / 2]
}

fn large_tex(bytes: usize) -> String {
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

#[test]
#[ignore = "requires a GTK display"]
fn typing_pause_structure_attach_and_recovery_stay_in_budget() {
    adw::init().unwrap();
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let root = std::env::temp_dir().join(format!("pitex-typing-pause-{}-{stamp}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let text = large_tex(8 << 20);
    let main_tex = root.join("main.tex");
    std::fs::write(&main_tex, &text).unwrap();

    let (tx, _rx) = std::sync::mpsc::channel();
    let state = Rc::new(RefCell::new(AppState::new(
        SettingsStore::new(Preferences::default()),
        tx,
        "typing-pause".into(),
    )));
    STATE.with(|s| *s.borrow_mut() = Some(state.clone()));
    let sidebar = UI.with(|ui| build_sidebar(&state, ui));
    let scroller = gtk4::ScrolledWindow::new();
    let overlay = gtk4::Overlay::new();
    overlay.set_child(Some(&scroller));
    UI.with(|ui| {
        *ui.editor_scroller.borrow_mut() = Some(scroller);
        *ui.editor_overlay.borrow_mut() = Some(overlay);
        *ui.search_count.borrow_mut() = Some(gtk4::Label::new(None));
        *ui.ghost_label.borrow_mut() = Some(gtk4::Label::new(None));
    });
    let file = project_core::ProjectFile {
        document_id: tex_domain::StableDocumentID::new("main").unwrap(),
        path: tex_domain::NormalizedRelativePath::new("main.tex").unwrap(),
    };
    let session = DocumentSession::new(&file, text.clone(), None);
    // 0. Session attach on 8 MB (must not double-lex via FoldEngine::attach).
    let attach_started = Instant::now();
    {
        let mut st = state.borrow_mut();
        st.model.project_url = Some(root.clone());
        st.model.project_files = vec![main_tex.clone()];
        st.model.active_document_url = Some(main_tex.clone());
        st.model.registered_sessions = vec![session.clone()];
        st.model.document_snapshot = Some(session.snapshot());
        st.attach_session(session.clone());
    }
    let attach_ms = attach_started.elapsed().as_secs_f64() * 1e3;
    drain();
    let deferred_regions = state.borrow().fold.as_ref().unwrap().regions();
    assert!(deferred_regions.len() > 5_000, "deferred attach + rehighlight must populate folds");
    let tokens = language_core::DeterministicTeXLexer::tokenize(&text, language_core::TeXDialect::Latex);
    let expected_regions = editor_feature::fold::find_regions_with_tokens(
        &text,
        &editor_feature::fold::compute_line_starts(&text),
        &tokens,
    );
    assert_eq!(
        deferred_regions,
        expected_regions,
        "deferred attach + rehighlight must match full-token fold regions"
    );
    println!("8 MB attach_session: {attach_ms:.2} ms (folds={})", deferred_regions.len());
    let attach_budget = if cfg!(debug_assertions) { 2_500.0 } else { 600.0 } * crate::perf_budget_scale();
    assert!(attach_ms < attach_budget, "attach_session took {attach_ms:.2} ms (budget {attach_budget} ms)");

    // 1. Typing-pause structure refresh after rehighlight.
    let mut struct_ms = Vec::new();
    for i in 0..7 {
        let rev = session.snapshot().revision;
        session
            .apply(
                DocumentMutation::ReplaceRange {
                    utf16_offset: 100 + i,
                    utf16_length: 0,
                    text: "a".into(),
                },
                rev,
            )
            .unwrap();
        state.borrow_mut().model.document_snapshot = Some(session.snapshot());
        state.borrow().refresh_editor_from_session();
        state.borrow().rehighlight();
        let started = Instant::now();
        state.borrow_mut().refresh_structure_now();
        struct_ms.push(started.elapsed().as_secs_f64() * 1e3);
    }
    let struct_med = median(struct_ms.clone());
    let expected_wc = language_core::ProseText::word_count(&session.snapshot().text);
    assert_eq!(state.borrow().model.word_count(), expected_wc, "incremental word count must match ProseText::word_count");
    assert!(state.borrow().model.outline_items.len() > 5_000, "outline must be populated");
    println!("8 MB typing-pause refresh_structure: median={struct_med:.2} ms of {struct_ms:.2?}");
    let struct_budget = if cfg!(debug_assertions) { 180.0 } else { 55.0 } * crate::perf_budget_scale();
    assert!(struct_med < struct_budget, "refresh_structure took {struct_med:.2} ms (budget {struct_budget} ms)");

    // 2. Idle crash recovery on an unchanged dirty 8 MB buffer.
    let rec_dir = root.join("recovery");
    std::fs::create_dir_all(&rec_dir).unwrap();
    state.borrow_mut().recovery = Some(crate::buffer_recovery::RecoveryWriter::new(
        document_session_core::RecoveryStore::open(&rec_dir).unwrap(),
    ));
    assert!(state.borrow_mut().record_recovery());
    let mut rec_ms = Vec::new();
    for _ in 0..7 {
        let started = Instant::now();
        assert!(state.borrow_mut().record_recovery());
        rec_ms.push(started.elapsed().as_secs_f64() * 1e3);
    }
    let rec_med = median(rec_ms.clone());
    println!("8 MB idle record_recovery: median={rec_med:.3} ms of {rec_ms:.3?}");
    assert!(rec_med < 0.5, "idle record_recovery took {rec_med:.3} ms on an unchanged dirty buffer");
    // Parity: a subsequent edit still writes to recovery.
    let rev = session.snapshot().revision;
    session
        .apply(
            DocumentMutation::ReplaceRange { utf16_offset: 0, utf16_length: 0, text: "% rec\n".into() },
            rev,
        )
        .unwrap();
    assert!(state.borrow_mut().record_recovery());
    let rec_files: Vec<_> = std::fs::read_dir(state.borrow().recovery.as_ref().unwrap().dir())
        .unwrap()
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
        .collect();
    assert_eq!(rec_files.len(), 1);
    let saved_json = std::fs::read_to_string(rec_files[0].path()).unwrap();
    assert!(saved_json.contains("% rec\\n"), "recovery must record edits after an idle skip");
    // 3. The 5 s timer only queues a changed 8 MB buffer: the GTK thread never
    // waits for the hash, the JSON or the fsync.
    let mut tick_ms = Vec::new();
    for i in 0..7 {
        let rev = session.snapshot().revision;
        session
            .apply(
                DocumentMutation::ReplaceRange { utf16_offset: 0, utf16_length: 0, text: format!("% tick {i}\n") },
                rev,
            )
            .unwrap();
        let started = Instant::now();
        state.borrow_mut().record_recovery_later();
        tick_ms.push(started.elapsed().as_secs_f64() * 1e3);
    }
    let tick_med = median(tick_ms.clone());
    println!("8 MB changed timer tick on the GTK thread: median={tick_med:.3} ms of {tick_ms:.3?}");
    assert!(tick_med < 2.0, "a changed timer tick held the GTK thread for {tick_med:.3} ms");
    // A record that waits finds the newest queued copy on disk.
    assert!(state.borrow_mut().record_recovery());
    let saved_json = std::fs::read_to_string(rec_files[0].path()).unwrap();
    assert!(saved_json.contains("% tick 6\\n"), "the newest queued copy must be on disk");
    // Parity: a recreated session at the same revision/length/baseline still writes.
    let reopened = DocumentSession::new(&file, text.clone(), None);
    let rev = reopened.snapshot().revision;
    reopened
        .apply(
            DocumentMutation::ReplaceRange { utf16_offset: 0, utf16_length: 0, text: "% new\n".into() },
            rev,
        )
        .unwrap();
    state.borrow_mut().model.registered_sessions = vec![reopened];
    assert!(state.borrow_mut().record_recovery());
    let saved_json = std::fs::read_to_string(rec_files[0].path()).unwrap();
    assert!(saved_json.contains("% new\\n"), "recovery must not confuse a recreated session with the prior one");

    drop(sidebar);
    let _ = std::fs::remove_dir_all(&root);
    STATE.with(|s| s.borrow_mut().take());
}
