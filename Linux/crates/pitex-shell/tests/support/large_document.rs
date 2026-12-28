//! An 8 MB real document opened in a shown editor through the real AppState
//! (decorations, folds, spelling, search, minimap): memory stays bounded
//! while GTK lays it out, and wherever the view goes (scrolling, a jump, a
//! search hit, the minimap) the lines on screen carry the token colors.
use super::*;
use language_core::{DeterministicTeXLexer, LanguageToken};
use std::time::Instant;

fn rss_mb() -> usize {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let line = status.lines().find(|l| l.starts_with("VmRSS:")).unwrap();
    line.split_whitespace().nth(1).unwrap().parse::<usize>().unwrap() / 1024
}

fn pump(duration: Duration) {
    let context = glib::MainContext::default();
    let deadline = Instant::now() + duration;
    while Instant::now() < deadline {
        if !context.iteration(false) {
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

fn assert_visible_tokens_tagged(view: &impl IsA<gtk4::TextView>, text: &str, tokens: &[LanguageToken], what: &str) {
    if let Err(problem) = visible_tokens_tagged(view, text, tokens, what) {
        panic!("{problem}");
    }
}

/// Every token that starts on a line `view` shows carries its kind's tag.
fn visible_tokens_tagged(view: &impl IsA<gtk4::TextView>, text: &str, tokens: &[LanguageToken], what: &str) -> Result<(), String> {
    let view = view.as_ref();
    let buffer = view.buffer();
    let rect = view.visible_rect();
    let (top, _) = view.line_at_y(rect.y());
    let (mut bottom, _) = view.line_at_y(rect.y() + rect.height());
    bottom.forward_to_line_end();
    let first = top.offset() as usize;
    let byte = |chars: usize| text.char_indices().nth(chars).map_or(text.len(), |(b, _)| b);
    let (first_byte, last_byte) = (byte(first), byte(bottom.offset() as usize));
    let mut checked = 0;
    for token in tokens.iter().filter(|t| (first_byte..last_byte).contains(&(t.range.utf8_offset as usize))) {
        let offset = (first + text[first_byte..token.range.utf8_offset as usize].chars().count()) as i32;
        // Exactly its kind's tag: a stale tag from an older paint fails too.
        let tags: Vec<_> = buffer.iter_at_offset(offset).tags().iter()
            .filter_map(|tag| tag.name()).filter(|name| name.starts_with("pitex.decoration.")).collect();
        if tags.len() != 1 || tags[0] != editor_feature::decoration_tag_name(&token.kind) {
            return Err(format!("{what}: token at char {offset} ({:?}) has tags {tags:?}", token.kind));
        }
        checked += 1;
    }
    if checked <= 50 {
        return Err(format!("{what}: only {checked} tokens on screen (lines {}..{})", top.line(), bottom.line()));
    }
    Ok(())
}

/// Scrolls to `line` and waits until the view shows it: GTK applies a
/// scroll once the layout around the target is validated.
pub(crate) fn scroll_to_line(view: &sourceview5::View, line: i32) {
    let buffer = view.buffer();
    buffer.place_cursor(&buffer.iter_at_line(line).unwrap());
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        // GTK scrolls by estimated line heights while the layout there is
        // unvalidated, so ask again until the line is on screen.
        view.scroll_to_mark(&buffer.get_insert(), 0.0, true, 0.0, 0.5);
        pump(Duration::from_millis(200));
        let rect = view.visible_rect();
        let (top, _) = view.line_at_y(rect.y());
        let (bottom, _) = view.line_at_y(rect.y() + rect.height());
        if (top.line()..=bottom.line()).contains(&line) {
            break;
        }
        assert!(Instant::now() < deadline, "the view never showed line {line}");
    }
    pump(Duration::from_millis(500));
}

#[test]
#[ignore = "requires a GTK display"]
fn large_document_memory_stays_bounded_and_colors_follow_the_view() {
    adw::init().unwrap();
    let (tx, _rx) = std::sync::mpsc::channel();
    let state = Rc::new(RefCell::new(AppState::new(
        SettingsStore::new(Preferences::default()),
        tx,
        "large".into(),
    )));
    STATE.with(|s| *s.borrow_mut() = Some(state.clone()));
    let scroller = gtk4::ScrolledWindow::new();
    scroller.set_hexpand(true);
    let overlay = gtk4::Overlay::new();
    overlay.set_child(Some(&scroller));
    let minimap = sourceview5::Map::new();
    crate::fold::withhold_primary(minimap.upcast_ref());
    let row = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
    row.append(&overlay);
    row.append(&minimap);
    UI.with(|ui| {
        *ui.editor_scroller.borrow_mut() = Some(scroller.clone());
        *ui.minimap.borrow_mut() = Some(minimap.clone());
        *ui.search_count.borrow_mut() = Some(gtk4::Label::new(None));
        *ui.ghost_label.borrow_mut() = Some(gtk4::Label::new(None));
        *ui.editor_overlay.borrow_mut() = Some(overlay.clone());
    });
    let window = gtk4::Window::builder().default_width(1100).default_height(800).child(&row).build();
    window.present();

    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../Fixtures/projects/large/main.tex");
    let fixture = std::fs::read_to_string(path).unwrap();
    let text = fixture.repeat((8 << 20) / fixture.len() + 1);
    let file = project_core::ProjectFile {
        document_id: tex_domain::StableDocumentID::new("main").unwrap(),
        path: tex_domain::NormalizedRelativePath::new("main.tex").unwrap(),
    };
    let session = DocumentSession::new(&file, text.clone(), None);
    state.borrow_mut().model.document_snapshot = Some(session.snapshot());
    state.borrow_mut().attach_session(session);
    pump(Duration::from_secs(2));

    // GTK lays the whole document out in idle time, moving its own marks as
    // it goes; a resize lays it out again.
    let before = rss_mb();
    for second in (5..=45).step_by(5) {
        if second == 10 {
            window.set_default_size(1500, 950);
        }
        pump(Duration::from_secs(5));
        let grown = rss_mb().saturating_sub(before);
        println!("{second} s after opening: RSS +{grown} MB");
        assert!(grown < 1000, "RSS grew {grown} MB in {second} s while GTK laid out an 8 MB document");
    }

    let editor = state.borrow().editor.as_ref().unwrap().clone();
    let view = editor.view().clone();
    let buffer = editor.buffer().clone();
    let tokens = DeterministicTeXLexer::tokenize(&text, TeXDialect::Latex);
    let lines = buffer.line_count();
    assert_visible_tokens_tagged(&view, &text, &tokens, "top");
    for (what, line) in [("middle", lines / 2), ("end", lines - 5), ("start", 3), ("three quarters", lines * 3 / 4)] {
        if what == "start" {
            // Stop on the first main-loop iteration where the minimap reaches line 0
            // (before any later idle runs): tags must already cover the minimap's viewport.
            buffer.place_cursor(&buffer.iter_at_line(line).unwrap());
            let context = glib::MainContext::default();
            let deadline = Instant::now() + Duration::from_secs(30);
            let mut next_scroll = Instant::now();
            loop {
                if Instant::now() >= next_scroll {
                    view.scroll_to_mark(&buffer.get_insert(), 0.0, true, 0.0, 0.5);
                    next_scroll = Instant::now() + Duration::from_millis(200);
                }
                if !context.iteration(false) {
                    std::thread::sleep(Duration::from_millis(2));
                }
                let mr = minimap.visible_rect();
                let (mt, _) = minimap.line_at_y(mr.y());
                if mt.line() == 0 {
                    break;
                }
                assert!(Instant::now() < deadline, "minimap never returned to line 0");
            }
            assert_visible_tokens_tagged(&minimap, &text, &tokens, "start (minimap, immediate)");
        }
        // What a jump, a search hit or a minimap click does: scroll the view.
        scroll_to_line(&view, line);
        assert_visible_tokens_tagged(&view, &text, &tokens, what);
        assert_visible_tokens_tagged(&minimap, &text, &tokens, &format!("{what} (minimap)"));
    }

    // A save bumps the revision of the same text: colors still follow.
    let session = state.borrow().active_session.clone().unwrap();
    let saved = session.snapshot();
    session.apply(DocumentMutation::CommitSave { written_disk_hash: saved.content_hash() }, saved.revision).unwrap();
    state.borrow().refresh_editor_from_session();
    scroll_to_line(&view, lines / 3);
    assert_visible_tokens_tagged(&view, &text, &tokens, "after a save");

    // An outside edit replaces the text: it is highlighted again.
    let before_edit = session.snapshot().revision;
    session.apply(DocumentMutation::ReplaceRange { utf16_offset: 0, utf16_length: 0, text: "% outside\n".into() }, before_edit).unwrap();
    state.borrow().refresh_editor_from_session();
    let edited = session.snapshot().text.to_string();
    let edited_tokens = DeterministicTeXLexer::tokenize(&edited, TeXDialect::Latex);
    // Far from the lines/3 the view and the minimap were last tagged around.
    scroll_to_line(&view, lines / 8);
    let deadline = Instant::now() + Duration::from_secs(120);
    while let Err(problem) = visible_tokens_tagged(&view, &edited, &edited_tokens, "after an outside edit") {
        assert!(Instant::now() < deadline, "{problem}");
        pump(Duration::from_millis(500));
    }

    // A typing pause after a word, and after a line break: the highlight
    // pass covers what changed, not the 8 MB. One pass first, so the view
    // has settled on the caret.
    buffer.insert_at_cursor("x");
    pump(Duration::from_millis(50));
    state.borrow().rehighlight();
    pump(Duration::from_millis(500));
    // 16 ms in the release build CI runs; the debug build's allocations
    // cost about twice that.
    let budget = if cfg!(debug_assertions) { 64.0 } else { 16.0 };
    // The median of five pauses, so one scheduler hiccup does not decide.
    for (what, typed) in [("word", "qzxv "), ("line break", "\n")] {
        let mut costs: Vec<f64> = (0..5)
            .map(|_| {
                buffer.insert_at_cursor(typed);
                pump(Duration::from_millis(50));
                let started = Instant::now();
                state.borrow().rehighlight();
                started.elapsed().as_secs_f64() * 1e3
            })
            .collect();
        costs.sort_by(f64::total_cmp);
        let cost = costs[2];
        println!("highlight pass after a {what}: median {cost:.2} ms of {costs:.2?}");
        assert!(cost < budget, "the highlight pass after a {what} took {cost:.2} ms at 8 MB");
    }
    window.close();

    // Its 7,000 sections: the outline holds widgets only for the rows on screen.
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let root = std::env::temp_dir().join(format!("pitex-large-outline-{}-{stamp}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("main.tex"), &text).unwrap();
    {
        let mut st = state.borrow_mut();
        st.model.project_url = Some(root.clone());
        st.model.active_document_url = Some(root.join("main.tex"));
        st.model.refresh_structure();
    }
    let outline = gio::ListStore::new::<glib::BoxedAnyObject>();
    let activated = Rc::new(std::cell::Cell::new(None));
    let list = row_list(&outline, {
        let activated = activated.clone();
        move |index| activated.set(Some(index))
    });
    UI.with(|ui| *ui.outline_list.borrow_mut() = Some(outline.clone()));
    state.borrow_mut().refresh_sidebar();
    // A keystroke with the whole structure in place: the idle after it must
    // not walk the outline or the issue lists.
    let mut costs = Vec::new();
    for _ in 0..21 {
        let started = Instant::now();
        buffer.insert_at_cursor("x");
        let context = glib::MainContext::default();
        while context.pending() {
            context.iteration(false);
        }
        costs.push(started.elapsed().as_secs_f64() * 1e3);
    }
    costs.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let issues = state.borrow().model.static_issues.len();
    println!("keystroke with {issues} static issues: median {:.2} ms", costs[10]);
    assert!(costs[10] < 1.5, "a keystroke cost {:.2} ms with {issues} static issues", costs[10]);
    let sections = state.borrow().model.outline_items.len();
    assert!(sections > 5_000, "only {sections} sections");
    assert_eq!(outline.n_items() as usize, sections);
    let sidebar = gtk4::ScrolledWindow::builder().child(&list).build();
    let window = gtk4::Window::builder().default_width(300).default_height(800).child(&sidebar).build();
    window.present();
    pump(Duration::from_secs(1));
    fn widgets(widget: &gtk4::Widget) -> usize {
        let mut count = 1;
        let mut child = widget.first_child();
        while let Some(current) = child {
            count += widgets(&current);
            child = current.next_sibling();
        }
        count
    }
    let built = widgets(list.upcast_ref());
    println!("outline: {sections} sections, {built} widgets");
    assert!(built < 2000, "{built} widgets for {sections} outline rows");
    list.emit_by_name::<()>("activate", &[&7u32]);
    assert_eq!(activated.get(), Some(7));
    window.close();
    let _ = std::fs::remove_dir_all(&root);
    STATE.with(|s| s.borrow_mut().take());
}
