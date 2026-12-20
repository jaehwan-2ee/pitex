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

/// LW-11: an unsaved edit left in a large background chapter does not make
/// each typing pause in a small main file re-parse that chapter.
#[test]
#[ignore = "measures release timings with the other typing-pause budgets"]
fn an_unsaved_background_chapter_is_not_reparsed_on_each_pause() {
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let root = std::env::temp_dir().join(format!("pitex-dirty-chapter-{}-{stamp}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let main = root.join("main.tex");
    let chapter = root.join("chapter.tex");
    std::fs::write(&main, "\\documentclass{article}\n\\begin{document}\nMain words.\n\\input{chapter}\n\\end{document}\n").unwrap();
    let prose = "Some plain words in a long chapter.\n".repeat((8 << 20) / 36);
    std::fs::write(&chapter, format!("\\section{{Prose}}\n{prose}")).unwrap();
    let mut model = WorkspaceModel::new();
    model.project_url = Some(root.clone());
    model.project_files = vec![main.clone(), chapter.clone()];
    for url in [&chapter, &main] {
        let (tx, rx) = std::sync::mpsc::channel();
        model.activate_document(url.clone(), tx);
        let Ok(crate::model::WorkspaceMessage::ActivateFinished { generation, root, result }) =
            rx.recv_timeout(std::time::Duration::from_secs(30))
        else {
            panic!("activation did not finish");
        };
        assert!(model.finish_activate(generation, root, result).is_some());
    }
    let session = |name: &str| model.registered_sessions.iter().find(|s| s.path().raw_value() == name).unwrap().clone();
    let (main_session, chapter_session) = (session("main.tex"), session("chapter.tex"));
    let insert = |session: &DocumentSession, offset: usize, text: &str| {
        let revision = session.snapshot().revision;
        session.apply(DocumentMutation::ReplaceRange { utf16_offset: offset, utf16_length: 0, text: text.into() }, revision).unwrap();
    };
    // Median refresh after one-character edits to main, the GTK timer's step.
    let pauses = |model: &mut WorkspaceModel| {
        model.refresh_structure();
        let mut ms = Vec::new();
        for _ in 0..9 {
            insert(&main_session, 43, "a");
            model.document_snapshot = Some(main_session.snapshot());
            let started = Instant::now();
            model.refresh_structure();
            ms.push(started.elapsed().as_secs_f64() * 1e3);
        }
        (median(ms), model.project_word_count, model.outline_items.len())
    };
    let (clean_ms, clean_words, clean_outline) = pauses(&mut model);
    insert(&chapter_session, 0, " ");
    let (dirty_ms, dirty_words, dirty_outline) = pauses(&mut model);
    println!("8 MB background chapter, main typing pause: clean {clean_ms:.2} ms, unsaved {dirty_ms:.2} ms");
    assert_eq!((dirty_words, dirty_outline), (clean_words, clean_outline));
    let budget = 3.0 * clean_ms + 5.0 * crate::perf_budget_scale();
    assert!(dirty_ms < budget, "an unsaved chapter cost {dirty_ms:.2} ms per pause (clean {clean_ms:.2} ms)");

    // A real chapter edit still reaches the outline and the word count.
    insert(&chapter_session, 0, "\\section{Added} More words here.\n");
    model.refresh_structure();
    assert_eq!(model.outline_items.len(), clean_outline + 1);
    let edited_words = model.project_word_count;
    assert!(edited_words > clean_words, "{edited_words:?} after {clean_words:?}");
    assert!(model.persist_dirty_sessions().is_none());
    model.refresh_structure();
    assert_eq!((model.project_word_count, model.outline_items.len()), (edited_words, clean_outline + 1));
    let _ = std::fs::remove_dir_all(&root);
}

/// R7LW-30: a typing pause that changes no include does no file-system
/// work for the rest of a large project's include graph.
#[test]
#[ignore = "measures release timings with the other typing-pause budgets"]
fn a_typing_pause_in_a_large_project_reuses_its_resolved_links() {
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let root = std::env::temp_dir().join(format!("pitex-many-chapters-{}-{stamp}", std::process::id()));
    std::fs::create_dir_all(root.join("chapters")).unwrap();
    std::fs::create_dir_all(root.join("figures")).unwrap();
    let main = root.join("main.tex");
    let mut files = vec![main.clone()];
    let mut inputs = String::new();
    for c in 0..300 {
        let chapter = root.join(format!("chapters/ch{c}.tex"));
        let mut text = format!("\\section{{Chapter {c}}}\\label{{ch:{c}}}\nWords.\n");
        for f in 0..3 {
            let figure = root.join(format!("figures/f{c}-{f}.png"));
            std::fs::write(&figure, "png").unwrap();
            files.push(figure);
            text.push_str(&format!("\\includegraphics{{figures/f{c}-{f}}}\n"));
        }
        std::fs::write(&chapter, text).unwrap();
        files.push(chapter);
        inputs.push_str(&format!("\\input{{chapters/ch{c}}}\n"));
    }
    std::fs::write(&main, format!("\\documentclass{{article}}\n\\begin{{document}}\nMain words.\n{inputs}\\end{{document}}\n")).unwrap();
    let mut model = WorkspaceModel::new();
    model.project_url = Some(root.clone());
    model.project_files = files;
    let (tx, rx) = std::sync::mpsc::channel();
    model.activate_document(main.clone(), tx);
    let Ok(crate::model::WorkspaceMessage::ActivateFinished { generation, root: active_root, result }) =
        rx.recv_timeout(std::time::Duration::from_secs(30))
    else {
        panic!("activation did not finish");
    };
    assert!(model.finish_activate(generation, active_root, result).is_some());
    let session = model.registered_sessions.iter().find(|s| s.path().raw_value() == "main.tex").unwrap().clone();
    model.refresh_structure();
    let outline = model.outline_items.len();
    let mut ms = Vec::new();
    for _ in 0..9 {
        let revision = session.snapshot().revision;
        session.apply(DocumentMutation::ReplaceRange { utf16_offset: 45, utf16_length: 0, text: "a".into() }, revision).unwrap();
        model.document_snapshot = Some(session.snapshot());
        let started = Instant::now();
        model.refresh_structure();
        ms.push(started.elapsed().as_secs_f64() * 1e3);
    }
    let pause = median(ms.clone());
    println!("300 chapters x 3 figures, typing pause: median={pause:.2} ms of {ms:.2?}");
    assert_eq!(model.outline_items.len(), outline);
    let budget = if cfg!(debug_assertions) { 200.0 } else { 15.0 } * crate::perf_budget_scale();
    assert!(pause < budget, "a typing pause took {pause:.2} ms (budget {budget} ms)");
    let _ = std::fs::remove_dir_all(&root);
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
