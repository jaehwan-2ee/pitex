//! The incremental highlight pass against highlighting the same text from
//! scratch, after random edits, undo, retyping and scrolling of a real
//! document in a shown editor with its minimap: the colors and spelling
//! marks on every line the views show, and the folds.
use super::*;
use editor_feature::fold::{compute_line_starts, find_regions_with_tokens};
use language_core::{DeterministicTeXLexer, LanguageToken, ProseText};
use std::time::Instant;

fn pump(duration: Duration) {
    let context = glib::MainContext::default();
    let deadline = Instant::now() + duration;
    while Instant::now() < deadline {
        if !context.iteration(false) {
            std::thread::sleep(Duration::from_millis(2));
        }
    }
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

/// Char span of the lines `view` shows.
fn shown(view: &impl IsA<gtk4::TextView>) -> (i32, i32) {
    let view = view.as_ref();
    let rect = view.visible_rect();
    let (top, _) = view.line_at_y(rect.y());
    let (mut bottom, _) = view.line_at_y(rect.y() + rect.height());
    bottom.forward_to_line_end();
    (top.offset(), bottom.offset())
}

fn check(view: &impl IsA<gtk4::TextView>, text: &str, tokens: &[LanguageToken], misspelled: Option<&[(i32, i32)]>, what: &str) {
    let buffer = view.as_ref().buffer();
    let (first, last) = shown(view);
    let char_of: Vec<usize> = text.char_indices().map(|(b, _)| b).collect();
    let byte = |chars: i32| char_of.get(chars as usize).copied().unwrap_or(text.len());
    let (first_byte, last_byte) = (byte(first), byte(last));
    for token in tokens.iter().filter(|t| (first_byte..last_byte).contains(&(t.range.utf8_offset as usize))) {
        let offset = char_of.partition_point(|b| *b < token.range.utf8_offset as usize) as i32;
        let tags: Vec<_> = buffer.iter_at_offset(offset).tags().iter()
            .filter_map(|tag| tag.name()).filter(|name| name.starts_with("pitex.decoration.")).collect();
        assert!(
            tags.len() == 1 && tags[0] == editor_feature::decoration_tag_name(&token.kind),
            "{what}: token at char {offset} ({:?}) has tags {tags:?}", token.kind
        );
    }
    let Some(misspelled) = misspelled else { return };
    let tag = buffer.tag_table().lookup(crate::spell::MISSPELLED_TAG);
    let mut marked = Vec::new();
    if let Some(tag) = &tag {
        let mut at = buffer.iter_at_offset(first);
        loop {
            if at.starts_tag(Some(tag)) || (at.offset() == first && at.has_tag(tag)) {
                let start = at.offset();
                let mut end = at;
                end.forward_to_tag_toggle(Some(tag));
                marked.push((start, end.offset()));
                at = end;
            }
            if !at.forward_to_tag_toggle(Some(tag)) || at.offset() >= last {
                break;
            }
        }
    }
    let marked: Vec<_> = marked.into_iter().filter(|(start, end)| *end > first && *start < last).collect();
    let expected: Vec<_> = misspelled.iter().copied().filter(|(start, end)| *end > first && *start < last).collect();
    assert_eq!(marked, expected, "{what}: spelling marks");
}

#[test]
#[ignore = "requires a GTK display"]
fn incremental_highlight_matches_a_full_one_under_random_edits() {
    adw::init().unwrap();
    let (tx, _rx) = std::sync::mpsc::channel();
    let state = Rc::new(RefCell::new(AppState::new(SettingsStore::new(Preferences::default()), tx, "parity".into())));
    STATE.with(|s| *s.borrow_mut() = Some(state.clone()));
    let scroller = gtk4::ScrolledWindow::new();
    scroller.set_hexpand(true);
    let overlay = gtk4::Overlay::new();
    overlay.set_child(Some(&scroller));
    let minimap = sourceview5::Map::new();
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
    let window = gtk4::Window::builder().default_width(1000).default_height(700).child(&row).build();
    window.present();

    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../Fixtures/projects/large/main.tex");
    let fixture = std::fs::read_to_string(path).unwrap();
    let mut cut = 400_000;
    while !fixture.is_char_boundary(cut) {
        cut += 1;
    }
    let file = project_core::ProjectFile {
        document_id: tex_domain::StableDocumentID::new("main").unwrap(),
        path: tex_domain::NormalizedRelativePath::new("main.tex").unwrap(),
    };
    let session = DocumentSession::new(&file, fixture[..cut].to_string(), None);
    state.borrow_mut().model.document_snapshot = Some(session.snapshot());
    state.borrow_mut().attach_session(session);
    pump(Duration::from_secs(2));
    let editor = state.borrow().editor.as_ref().unwrap().clone();
    let view = editor.view().clone();
    let buffer = editor.buffer().clone();
    let language = state.borrow().store.spell_check_language();
    let spelling = crate::spell::dictionary_available(&language);
    println!("spell checking with {language:?}: {spelling}");

    let pieces = [
        "x", " ", "\n", "qzxv ", "wrold ", "$", "$a$", "\\(", "\\)", "\\begin{verbatim}\n", "\\end{verbatim}\n",
        "\\section{Zq tset}\n", "\\begin{itemize}\n", "\\end{itemize}\n", "\\verb|x|", "%", "{", "}", "\\cite{k} ", "\u{1F9ED}",
    ];
    let mut rng = Rng(0x9E3779B97F4A7C15);
    for step in 0..80 {
        let chars = buffer.char_count();
        let (first, last) = shown(&view);
        // Mostly where the user looks, sometimes anywhere.
        let at = if rng.next(3) > 0 { first + rng.next((last - first).max(1) as usize) as i32 } else { rng.next(chars as usize) as i32 };
        let what = match rng.next(11) {
            0..=4 => {
                let piece = pieces[rng.next(pieces.len())];
                buffer.begin_user_action();
                buffer.insert(&mut buffer.iter_at_offset(at), piece);
                buffer.end_user_action();
                format!("insert {piece:?} at {at}")
            }
            5 | 6 => {
                let end = (at + 1 + rng.next(20) as i32).min(chars);
                buffer.begin_user_action();
                buffer.delete(&mut buffer.iter_at_offset(at), &mut buffer.iter_at_offset(end));
                buffer.end_user_action();
                format!("delete {at}..{end}")
            }
            7 => {
                // Retyping the same text leaves it untagged in GTK.
                let end = (at + 1 + rng.next(30) as i32).min(chars);
                let same = buffer.text(&buffer.iter_at_offset(at), &buffer.iter_at_offset(end), true).to_string();
                buffer.begin_user_action();
                buffer.delete(&mut buffer.iter_at_offset(at), &mut buffer.iter_at_offset(end));
                buffer.insert(&mut buffer.iter_at_offset(at), &same);
                buffer.end_user_action();
                format!("retype {at}..{end}")
            }
            8 => {
                editor.undo();
                "undo".to_string()
            }
            9 if rng.next(2) == 0 => {
                // A save lands before the pause: the session's revision moves
                // ahead of the editor's with the same text.
                buffer.insert(&mut buffer.iter_at_offset(at), "wrold ");
                let session = state.borrow().active_session.clone().unwrap();
                let saved = session.snapshot();
                session.apply(DocumentMutation::CommitSave { written_disk_hash: saved.content_hash() }, saved.revision).unwrap();
                format!("insert then save at {at}")
            }
            9 => {
                let fold = state.borrow().fold.clone().unwrap();
                let regions = fold.regions();
                if regions.is_empty() {
                    "no fold".to_string()
                } else {
                    let line = regions[rng.next(regions.len())].header_line;
                    fold.toggle(line);
                    format!("toggle fold at line {line}")
                }
            }
            _ => {
                let line = rng.next(buffer.line_count() as usize) as i32;
                crate::app_ui::large_document_tests::scroll_to_line(&view, line);
                format!("scroll to line {line}")
            }
        };
        pump(Duration::from_millis(50));
        state.borrow().rehighlight();
        pump(Duration::from_millis(300));

        let (start, end) = buffer.bounds();
        let text = buffer.text(&start, &end, true).to_string();
        let tokens = DeterministicTeXLexer::tokenize(&text, TeXDialect::Latex);
        let misspelled = spelling.then(|| {
            let prose = ProseText::ranges(&tokens, &text);
            let words = crate::spell::check(&text, &prose, &language).unwrap();
            let char_at = |b: usize| text[..b].chars().count() as i32;
            words.into_iter().map(|w| (char_at(w.start), char_at(w.end))).collect::<Vec<_>>()
        });
        let label = format!("step {step} ({what})");
        check(&view, &text, &tokens, misspelled.as_deref(), &label);
        check(&minimap, &text, &tokens, misspelled.as_deref(), &format!("{label}, minimap"));
        let regions = state.borrow().fold.as_ref().unwrap().regions();
        let mut expected = find_regions_with_tokens(&text, &compute_line_starts(&text), &tokens);
        // Folded state is the user's; it carries over by signature.
        let folded: Vec<String> = regions.iter().filter(|r| r.folded).map(|r| r.signature.clone()).collect();
        for region in expected.iter_mut() {
            region.folded = folded.contains(&region.signature);
        }
        assert_eq!(regions, expected, "{label}: folds");
        let hidden = buffer.tag_table().lookup("pitex.fold.hidden").unwrap();
        for region in regions.iter().filter(|r| r.folded) {
            for line in region.hidden_line_range.0..=region.hidden_line_range.1.min(buffer.line_count() as usize - 1) {
                let start = buffer.iter_at_line(line as i32).unwrap();
                if !start.ends_line() {
                    assert!(start.has_tag(&hidden), "{label}: folded line {line} is shown");
                }
            }
        }
    }

    // Text that arrives inside a folded region stays hidden: GTK extends
    // the collapse tag to text inserted inside it, and an insertion at its
    // start touches the header line, which rebuilds the folds.
    let fold = state.borrow().fold.clone().unwrap();
    // At the start of a region's first hidden line, where GTK does not
    // extend the collapse tag to inserted text; plain text, so the folds
    // stay as they are.
    let plain = |line: usize| {
        let start = buffer.iter_at_line(line as i32).unwrap();
        let mut end = start;
        end.forward_to_line_end();
        let text = buffer.text(&start, &end, true);
        !text.is_empty() && !text.contains('\\') && !text.contains('%')
    };
    let (region, line) = fold.regions().into_iter()
        .find_map(|r| plain(r.hidden_line_range.0).then_some((r.hidden_line_range.0, r)).map(|(l, r)| (r, l)))
        .unwrap();
    if !region.folded {
        fold.toggle(region.header_line);
    }
    let at = buffer.iter_at_line(line as i32).unwrap().offset();
    buffer.insert(&mut buffer.iter_at_offset(at), "hidden words ");
    pump(Duration::from_millis(50));
    state.borrow().rehighlight();
    pump(Duration::from_millis(300));
    let hidden = buffer.tag_table().lookup("pitex.fold.hidden").unwrap();
    assert!(buffer.iter_at_offset(at + 3).has_tag(&hidden), "text typed into a folded region shows");
    window.close();
    STATE.with(|s| s.borrow_mut().take());
}
