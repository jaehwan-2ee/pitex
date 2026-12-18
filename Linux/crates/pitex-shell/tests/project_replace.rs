//! Project-wide Replace all: closed files are rewritten on disk through the
//! safe transform path, an open file with unsaved changes that is not the
//! active editor is never written (and is reported), and the active file
//! comes back as one editor edit that undoes in one step. A file that
//! could not be written is named, not counted as a no-op.

use document_session_core::{DiskContentHash, DocumentMutation, DocumentSaveState};
use pitex_shell::model::{
    NewDocumentFormat, RenameError, ReplaceError, TodoEditOutcome, TodoLineEdit, WorkspaceMessage, WorkspaceModel,
    READ_ONLY_PROJECT,
};
use pitex_shell::settings::{Preferences, SettingsStore};
use pitex_shell::templates::ProjectTemplate;
use project_core::search::SearchOptions;
use std::path::{Path, PathBuf};
use std::sync::mpsc::channel;
use std::time::Duration;

struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn activate(model: &mut WorkspaceModel, url: &PathBuf) {
    let (tx, rx) = channel();
    model.activate_document(url.clone(), tx);
    match rx.recv_timeout(Duration::from_secs(10)).expect("activation reported back") {
        WorkspaceMessage::ActivateFinished { generation, root, result } => {
            assert!(model.finish_activate(generation, root, result).is_some());
        }
        other => panic!("expected ActivateFinished, got {other:?}"),
    }
}

/// `active.tex` is the editor, `dirty.tex` is open with an unsaved draft,
/// `closed.tex` is not open.
fn project(tag: &str) -> (WorkspaceModel, TempDir, PathBuf, PathBuf, PathBuf) {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("pitex-replace-{tag}-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let [active, dirty, closed] = ["active", "dirty", "closed"].map(|name| dir.join(format!("{name}.tex")));
    std::fs::write(&active, "é cat\nkeep\ncat end\n").unwrap();
    std::fs::write(&dirty, "cat on disk\n").unwrap();
    std::fs::write(&closed, "a cat, a concat\n").unwrap();
    let mut model = WorkspaceModel::new();
    model.project_url = Some(dir.clone());
    model.project_files = vec![active.clone(), dirty.clone(), closed.clone()];
    activate(&mut model, &dirty);
    let session = model.registered_sessions[0].clone();
    session.apply(DocumentMutation::ReplaceText("cat draft\n".into()), 0).unwrap();
    activate(&mut model, &active);
    (model, TempDir(dir), active, dirty, closed)
}

fn cat() -> SearchOptions {
    SearchOptions { query: "cat".into(), whole_word: true, ..Default::default() }
}

/// What a Replace all preview hands back: each file with hits and the hash
/// of the text it searched.
fn previewed(model: &WorkspaceModel, options: &SearchOptions) -> Vec<(PathBuf, DiskContentHash)> {
    WorkspaceModel::search_project_files(model.project_search_inputs(options), options, None)
        .unwrap()
        .into_iter()
        .map(|found| (found.url, found.text_hash))
        .collect()
}

fn on_disk(files: &[&PathBuf]) -> Vec<(PathBuf, DiskContentHash)> {
    files.iter().map(|url| ((*url).clone(), DiskContentHash::hashing(&std::fs::read_to_string(url).unwrap()))).collect()
}

#[test]
fn search_reads_live_text_of_open_documents() {
    let (model, _dir, active, dirty, closed) = project("search");
    let results = WorkspaceModel::search_project_files(model.project_search_inputs(&cat()), &cat(), None).unwrap();
    let lines: Vec<_> = results
        .iter()
        .map(|found| (found.url.clone(), found.matches.iter().map(|m| (m.line, m.preview.to_string())).collect::<Vec<_>>()))
        .collect();
    assert_eq!(
        lines,
        vec![
            (active, vec![(1, "é cat".to_string()), (3, "cat end".to_string())]),
            (dirty, vec![(1, "cat draft".to_string())]),
            (closed, vec![(1, "a cat, a concat".to_string())]),
        ]
    );
    let invalid = SearchOptions { query: "(".into(), regex: true, ..Default::default() };
    assert!(WorkspaceModel::search_project_files(model.project_search_inputs(&invalid), &invalid, None).is_err());
}

#[test]
fn search_reads_only_the_files_the_include_and_exclude_fields_keep() {
    let (model, _dir, active, _dirty, closed) = project("filter");
    let found = |options: SearchOptions| {
        let inputs = model.project_search_inputs(&options);
        WorkspaceModel::search_project_files(inputs, &options, None)
            .unwrap()
            .into_iter()
            .map(|found| found.url)
            .collect::<Vec<_>>()
    };
    assert_eq!(found(SearchOptions { include: "a*.tex, c*".into(), exclude: "closed.tex".into(), ..cat() }), vec![active.clone()]);
    assert_eq!(found(SearchOptions { exclude: "*ive.tex, dirty.*".into(), ..cat() }), vec![closed]);
    assert!(found(SearchOptions { include: "chapters/**".into(), ..cat() }).is_empty());
}

#[test]
fn replace_all_writes_closed_files_skips_unsaved_ones_and_edits_the_active_one() {
    let (mut model, _dir, active, dirty, closed) = project("replace");
    let files = previewed(&model, &cat());
    assert_eq!(files.iter().map(|(url, _)| url).collect::<Vec<_>>(), [&active, &dirty, &closed]);
    let done = model.replace_in_project(&files, &cat(), "dog", None).unwrap();

    assert_eq!(std::fs::read_to_string(&closed).unwrap(), "a dog, a concat\n");
    assert_eq!(std::fs::read_to_string(&dirty).unwrap(), "cat on disk\n", "unsaved file was written");
    assert_eq!(done.skipped, vec![dirty.clone()]);
    let draft = model.registered_sessions.iter().find(|s| s.path().raw_value() == "dirty.tex").unwrap();
    assert_eq!(draft.snapshot().text, "cat draft\n", "unsaved draft was replaced");

    // The active file is untouched on disk; its edit is the span between
    // the first and last change, in UTF-16 units.
    assert_eq!(std::fs::read_to_string(&active).unwrap(), "é cat\nkeep\ncat end\n");
    assert_eq!(done.active_edits, [(2..14, "dog\nkeep\ndog".to_string())]);
    assert_eq!((done.files, done.matches), (2, 3));
}

#[test]
fn replace_all_reports_a_file_it_could_not_write() {
    use std::os::unix::fs::PermissionsExt;
    let (mut model, dir, _active, _dirty, closed) = project("unwritable");
    let locked_dir = dir.0.join("chapter");
    std::fs::create_dir_all(&locked_dir).unwrap();
    let locked = locked_dir.join("locked.tex");
    std::fs::write(&locked, "cat in a locked chapter\n").unwrap();
    model.project_files.push(locked.clone());
    let files = on_disk(&[&closed, &locked]);
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o444)).unwrap();
    std::fs::set_permissions(&locked_dir, std::fs::Permissions::from_mode(0o555)).unwrap();
    let root = std::fs::write(locked_dir.join("probe"), b"").is_ok();
    let done = model.replace_in_project(&files, &cat(), "dog", None).unwrap();
    std::fs::set_permissions(&locked_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o644)).unwrap();
    if root {
        return;
    }

    assert_eq!(std::fs::read_to_string(&locked).unwrap(), "cat in a locked chapter\n");
    assert_eq!(done.failed, vec![locked.clone()], "the unwritten file must be named");
    assert_eq!((done.files, done.matches), (1, 1));

    let done = model.replace_in_project(&on_disk(&[&closed, &locked]), &cat(), "dog", None).unwrap();
    assert_eq!(std::fs::read_to_string(&locked).unwrap(), "dog in a locked chapter\n");
    assert!(done.failed.is_empty(), "a file with nothing left to replace is not a failure: {:?}", done.failed);
    assert_eq!((done.files, done.matches), (1, 1));
}

/// Update References writes a whole planned text, so a file that changed
/// after the plan (the prompt waits for the user) keeps that change.
#[test]
fn a_reference_update_writes_only_a_file_that_still_holds_the_planned_text() {
    let (mut model, _dir, _active, dirty, closed) = project("planned");
    let draft = model.registered_sessions.iter().find(|s| s.path().raw_value() == "dirty.tex").unwrap().clone();

    std::fs::write(&closed, "a cat, a concat\nAppended elsewhere.\n").unwrap();
    assert!(!model.apply_file_text_update(&closed, "a cat, a concat\n", "planned\n".into()));
    assert_eq!(std::fs::read_to_string(&closed).unwrap(), "a cat, a concat\nAppended elsewhere.\n");

    let revision = draft.snapshot().revision;
    draft.apply(DocumentMutation::ReplaceText("cat draft\ntyped meanwhile\n".into()), revision).unwrap();
    assert!(!model.apply_file_text_update(&dirty, "cat draft\n", "planned\n".into()));
    assert_eq!(draft.snapshot().text, "cat draft\ntyped meanwhile\n");

    assert!(model.apply_file_text_update(&closed, "a cat, a concat\nAppended elsewhere.\n", "planned\n".into()));
    assert_eq!(std::fs::read_to_string(&closed).unwrap(), "planned\n");
    assert!(model.apply_file_text_update(&dirty, "cat draft\ntyped meanwhile\n", "planned\n".into()));
    assert_eq!(draft.snapshot().text, "planned\n");
    assert_eq!(std::fs::read_to_string(&dirty).unwrap(), "cat on disk\n", "an unsaved buffer takes the update in memory");
}

#[test]
#[ignore = "requires GTK display; run alone"]
fn active_file_replacement_is_one_undoable_buffer_edit() {
    use gtk4::prelude::*;
    gtk4::init().unwrap();
    let (mut model, _dir, active, _, _) = project("undo");
    let original = model.document_snapshot.as_ref().unwrap().text.clone();
    let buffer = sourceview5::Buffer::new(None);
    buffer.begin_irreversible_action();
    buffer.set_text(&original);
    buffer.end_irreversible_action();
    assert!(!buffer.can_undo());
    let done = model.replace_in_project(&previewed(&model, &cat())[..1], &cat(), "dog", None).unwrap();
    assert!(done.failed.is_empty() && !done.active_edits.is_empty(), "{done:?}");
    pitex_shell::search::apply_utf16_edits(&buffer, &done.active_edits);
    let text = |b: &sourceview5::Buffer| b.text(&b.start_iter(), &b.end_iter(), true).to_string();
    assert_eq!(text(&buffer), "é dog\nkeep\ndog end\n");
    assert!(buffer.can_undo());
    buffer.undo();
    assert_eq!(text(&buffer), original);
}

/// The editor commits each buffer change to the session at once, while
/// `document_snapshot` catches up on idle: search and replace must read the
/// session, or the active-file edit lands on stale offsets.
#[test]
fn active_document_text_comes_from_its_session_not_the_lagging_snapshot() {
    let (mut model, _dir, active, _, _) = project("live");
    let session = model.registered_sessions.iter().find(|s| s.path().raw_value() == "active.tex").unwrap().clone();
    let revision = session.snapshot().revision;
    session.apply(DocumentMutation::ReplaceText("typed cat\né cat\n".into()), revision).unwrap();
    assert_eq!(model.document_snapshot.as_ref().unwrap().text, "é cat\nkeep\ncat end\n");

    let results = WorkspaceModel::search_project_files(model.project_search_inputs(&cat()), &cat(), None).unwrap();
    let lines: Vec<_> = results[0].matches.iter().map(|m| m.line).collect();
    assert_eq!((&results[0].url, lines), (&active, vec![1, 2]));
    let done = model.replace_in_project(&[(active, results[0].text_hash)], &cat(), "dog", None).unwrap();
    assert_eq!(done.active_edits, [(6..15, "dog\né dog".to_string())]);
}

/// A pending keystroke puts the buffer ahead of the session; the active
/// edit is computed on the buffer text so its offsets land where shown.
/// A buffer that differs from the previewed text is left alone.
#[test]
fn active_document_edit_uses_the_editor_text_when_given() {
    let (mut model, _dir, active, _, _) = project("ahead");
    let shown = vec![(active.clone(), DiskContentHash::hashing("xx cat\n"))];
    let done = model.replace_in_project(&shown, &cat(), "dog", Some("xx cat\n".into())).unwrap();
    assert_eq!((done.active_edits, done.matches), (vec![(3..6, "dog".to_string())], 1));

    let preview = previewed(&model, &cat());
    let done = model.replace_in_project(&preview[..1], &cat(), "dog", Some("cat typed after\n".into())).unwrap();
    assert_eq!((done.active_edits.len(), done.matches, done.changed), (0, 0, vec![active]));
    assert!(done.failed.is_empty());
}

/// LW-09: Replace all writes only the text its preview showed. A match
/// added after the preview, here by another program, is not replaced
/// unseen: the file stays as it is and is named.
#[test]
fn replace_all_leaves_a_file_that_changed_after_the_preview() {
    let (mut model, _dir, _active, _dirty, closed) = project("changed");
    let preview = previewed(&model, &cat());
    std::fs::write(&closed, "a cat, a concat\nanother cat from a collaborator\n").unwrap();
    let done = model.replace_in_project(&preview, &cat(), "dog", None).unwrap();
    assert_eq!(
        std::fs::read_to_string(&closed).unwrap(),
        "a cat, a concat\nanother cat from a collaborator\n",
        "unpreviewed text was replaced"
    );
    assert_eq!((done.changed, done.failed), (vec![closed.clone()], vec![]));
    assert_eq!((done.files, done.matches, done.active_edits.len()), (1, 2, 1));

    let done = model.replace_in_project(&previewed(&model, &cat()), &cat(), "dog", None).unwrap();
    assert_eq!(std::fs::read_to_string(&closed).unwrap(), "a dog, a concat\nanother dog from a collaborator\n");
    assert!(done.failed.is_empty() && done.changed.is_empty(), "{done:?}");
}

/// LW-10: a dense pattern keeps at most the rows the list shows across all
/// files, yet counts every hit and still lists a file past the cap, so
/// Replace all reaches it.
#[test]
fn search_keeps_rows_under_the_cap_and_replace_reaches_files_past_it() {
    use pitex_shell::model::PROJECT_SEARCH_ROW_CAP;
    let (mut model, dir, _active, _dirty, _closed) = project("capped");
    let (dense, late) = (dir.0.join("dense.tex"), dir.0.join("late.tex"));
    std::fs::write(&dense, "x".repeat(4 << 20)).unwrap();
    std::fs::write(&late, "late x\n").unwrap();
    model.project_files.extend([dense.clone(), late.clone()]);
    let options = SearchOptions { query: ".".into(), regex: true, include: "dense.tex, late.tex".into(), ..Default::default() };
    let results = WorkspaceModel::search_project_files(model.project_search_inputs(&options), &options, None).unwrap();
    let totals: Vec<_> = results.iter().map(|found| (&found.url, found.total, found.matches.len())).collect();
    assert_eq!(totals, [(&dense, 4 << 20, PROJECT_SEARCH_ROW_CAP), (&late, 6, 0)]);
    let kept: usize = results.iter().map(|found| found.matches.capacity()).sum();
    assert!(kept <= 2 * PROJECT_SEARCH_ROW_CAP, "kept {kept} match slots");
    assert_eq!(results[0].matches[1999].range, 1999..2000);

    let x = SearchOptions { query: "x".into(), ..Default::default() };
    let done = model.replace_in_project(&previewed(&model, &x), &x, "y", None).unwrap();
    assert_eq!(std::fs::read_to_string(&late).unwrap(), "late y\n");
    assert_eq!((done.files, done.matches), (2, (4 << 20) + 1));
}

fn read(url: &Path) -> String {
    std::fs::read_to_string(url).unwrap()
}

/// LW-05: Replace all writes the file its preview read, inside the project.
/// A previewed chapter whose path now leads elsewhere, through a link to a
/// copy with the very bytes the preview hashed or through a linked folder,
/// in or out of the project, is left alone and named as changed.
#[test]
fn replace_all_leaves_a_previewed_file_whose_path_now_leads_elsewhere() {
    use std::os::unix::fs::symlink;
    let (mut model, dir, _active, _dirty, _closed) = project("alias");
    let outside = TempDir(dir.0.with_extension("outside"));
    std::fs::create_dir_all(&outside.0).unwrap();
    let chapters = dir.0.join("chapters");
    let chapter = chapters.join("Résumé.tex");
    let body = "a bird\n";
    let restore = || {
        let _ = std::fs::remove_file(&chapters);
        std::fs::create_dir_all(&chapters).unwrap();
        let _ = std::fs::remove_file(&chapter);
        std::fs::write(&chapter, body).unwrap();
    };
    restore();
    model.project_files.push(chapter.clone());
    let bird = SearchOptions { query: "bird".into(), ..Default::default() };
    // Twins with the previewed bytes: outside the project, and inside it
    // under the same name in another case and in decomposed Unicode.
    let outside_twin = outside.0.join("Résumé.tex");
    let case_twin = chapters.join("résumé.tex");
    let nfd_twin = chapters.join("Re\u{301}sume\u{301}.tex");
    let swaps: [(&str, &PathBuf, &dyn Fn()); 4] = [
        ("a link to an outside copy", &outside_twin, &|| symlink(&outside_twin, &chapter).unwrap()),
        ("a linked folder", &outside_twin, &|| {
            std::fs::remove_dir_all(&chapters).unwrap();
            symlink(&outside.0, &chapters).unwrap();
        }),
        ("a link to a case twin", &case_twin, &|| symlink(&case_twin, &chapter).unwrap()),
        ("a link to a decomposed twin", &nfd_twin, &|| symlink(&nfd_twin, &chapter).unwrap()),
    ];
    for (swap, twin, link) in swaps {
        restore();
        let preview = previewed(&model, &bird);
        assert_eq!(preview.iter().map(|(url, ..)| url).collect::<Vec<_>>(), [&chapter]);
        std::fs::write(twin, body).unwrap();
        std::fs::remove_file(&chapter).unwrap();
        link();
        let done = model.replace_in_project(&preview, &bird, "dog", None).unwrap();
        assert_eq!(read(twin), body, "{swap}: the write left the previewed file");
        assert_eq!((&done.changed, done.files, &done.failed), (&vec![chapter.clone()], 0, &vec![]), "{swap}");
        if twin.starts_with(&chapters) {
            std::fs::remove_file(twin).unwrap();
        }
    }

    // A fresh preview of the file in place replaces it.
    restore();
    let done = model.replace_in_project(&previewed(&model, &bird), &bird, "dog", None).unwrap();
    assert_eq!((read(&chapter), done.files, done.changed), ("a dog\n".to_string(), 1, vec![]));
    assert_eq!(read(&outside_twin), body);
}

fn open(model: &mut WorkspaceModel, selected: &Path) {
    let (tx, rx) = channel();
    model.open(selected.to_path_buf(), tx);
    match rx.recv_timeout(Duration::from_secs(10)).expect("open reported back") {
        WorkspaceMessage::OpenFinished { generation, result } => {
            let Some(Ok(opened)) = model.finish_open(generation, result) else {
                panic!("{} did not open", selected.display())
            };
            model.apply_open(&mut SettingsStore::new(Preferences::default()), opened);
        }
        other => panic!("expected OpenFinished, got {other:?}"),
    }
}

/// LW-06: a project opened read-only takes no project-wide write, even to
/// a chapter that is writable itself. Replace all, Rename Label, a TODO
/// row, an appended TODO, a reference update, a reference import, Save
/// All of another dirty tab, File > New (plain or from a template) and Keep
/// Mine of a conflict refuse and leave every file as it was. Opened
/// writable, the same edits land.
#[test]
fn a_read_only_project_refuses_every_project_wide_write() {
    use std::os::unix::fs::PermissionsExt;
    let dir = TempDir(std::env::temp_dir().join(format!("pitex-replace-lease-{}", std::process::id())));
    std::fs::create_dir_all(&dir.0).unwrap();
    let [main, chapter, draft, refs] =
        ["main.tex", "chapter.tex", "draft.tex", "refs.bib"].map(|name| dir.0.join(name));
    let texts = [
        (
            &main,
            "\\documentclass{article}\n\\begin{document}\n\\input{chapter}\n\\bibliography{refs}\n\\end{document}\n",
        ),
        (&chapter, "A cat.\\label{sec:one} % TODO: check\n"),
        (&draft, "draft on disk\n"),
        (&refs, "@book{a, title={A}}\n"),
    ];
    for (url, text) in texts {
        std::fs::write(url, text).unwrap();
    }
    std::fs::set_permissions(&main, std::fs::Permissions::from_mode(0o444)).unwrap();
    if std::fs::OpenOptions::new().write(true).open(&main).is_ok() {
        return;
    }
    let mut model = WorkspaceModel::new();
    open(&mut model, &main);
    assert!(!model.read_write, "a mode 0444 main opens read-only");
    activate(&mut model, &draft);
    let session = model.registered_sessions.iter().find(|s| s.path().raw_value() == "draft.tex").unwrap().clone();
    session.apply(DocumentMutation::ReplaceText("draft typed\n".into()), session.snapshot().revision).unwrap();
    activate(&mut model, &main);
    let unchanged = || {
        for (url, text) in texts {
            assert_eq!(read(url), text, "{} was written", url.display());
        }
    };

    let preview = previewed(&model, &cat());
    assert_eq!(model.replace_in_project(&preview, &cat(), "dog", None), Err(ReplaceError::ReadOnly));
    unchanged();
    assert_eq!(model.rename_label("sec:one", "sec:two", None), Err(RenameError::ReadOnly));
    unchanged();
    let todo = WorkspaceModel::parse_todos(&read(&chapter), &chapter, Some(&dir.0)).remove(0);
    assert_eq!(model.edit_todo(&todo, TodoLineEdit::ToggleDone), TodoEditOutcome::ReadOnly);
    assert_eq!(model.append_todo_to_target(), TodoEditOutcome::ReadOnly);
    assert!(!model.apply_file_text_update(&chapter, texts[1].1, "planned\n".into()));
    assert_eq!(model.append_bibliography(&refs, &["@book{b, title={B}}".into()]), Err(READ_ONLY_PROJECT.into()));
    assert_eq!(model.persist_dirty_sessions().as_deref(), Some(READ_ONLY_PROJECT));
    let (tx, _rx) = channel();
    assert_eq!(model.create_document(NewDocumentFormat::Latex, tx).as_deref(), Some(READ_ONLY_PROJECT));
    let (tx, _rx) = channel();
    let thesis = ProjectTemplate::named("thesis").unwrap();
    assert_eq!(model.create_document_from_template(thesis, tx).as_deref(), Some(READ_ONLY_PROJECT));
    unchanged();
    // Neither an untitled file nor a template companion was written.
    let entries = std::fs::read_dir(&dir.0).unwrap().flatten().map(|e| e.file_name()).collect::<Vec<_>>();
    assert_eq!(entries.len(), texts.len(), "{entries:?}");

    // Keep Mine of a conflicted tab is a session write too.
    activate(&mut model, &draft);
    std::fs::write(&draft, "external\n").unwrap();
    model.process_disk_change(&draft, true);
    assert_eq!(model.document_snapshot.as_ref().unwrap().save_state, DocumentSaveState::Conflicted);
    model.resolve_conflict(false);
    assert_eq!(model.save_failure.take().as_deref(), Some(READ_ONLY_PROJECT));
    assert_eq!(read(&draft), "external\n");
    assert_eq!(model.document_snapshot.as_ref().unwrap().save_state, DocumentSaveState::Conflicted);

    // The same project opened from its writable folder takes them.
    open(&mut model, &dir.0);
    assert!(model.read_write);
    let done = model.replace_in_project(&previewed(&model, &cat()), &cat(), "dog", None).unwrap();
    assert_eq!((read(&chapter), done.files), ("A dog.\\label{sec:one} % TODO: check\n".to_string(), 1));
    let todo = WorkspaceModel::parse_todos(&read(&chapter), &chapter, Some(&dir.0)).remove(0);
    assert_eq!(model.edit_todo(&todo, TodoLineEdit::ToggleDone), TodoEditOutcome::Saved);
    assert_eq!(model.append_bibliography(&refs, &["@book{b, title={B}}".into()]), Ok(false));
    std::fs::set_permissions(&main, std::fs::Permissions::from_mode(0o644)).unwrap();
}
