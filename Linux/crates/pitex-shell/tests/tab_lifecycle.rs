//! Tab lifecycle — what a discarded tab leaves behind in the session
//! registry, and which activation wins when results arrive late.

use document_session_core::{DiskContentHash, DocumentMutation, DocumentSaveState};
use pitex_shell::model::{
    OpenFailure, OpenedProject, WorkspaceMessage, WorkspaceModel, WorkspaceOpenError,
    WorkspacePhase,
};
use pitex_shell::settings::{Preferences, SettingsStore};
use project_core::search::SearchOptions;
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver};
use std::time::Duration;

struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// An open local project with `a.tex`, `b.tex` and `c.tex` listed.
fn project(tag: &str) -> (WorkspaceModel, TempDir, [PathBuf; 3]) {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("pitex-tabs-{tag}-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let files = ["a", "b", "c"].map(|name| {
        let url = dir.join(format!("{name}.tex"));
        std::fs::write(&url, format!("{name} on disk\n")).unwrap();
        url
    });
    let mut model = WorkspaceModel::new();
    model.project_url = Some(dir.clone());
    model.project_files = files.to_vec();
    (model, TempDir(dir), files)
}

fn request(model: &mut WorkspaceModel, url: &PathBuf) -> Receiver<WorkspaceMessage> {
    let (tx, rx) = channel();
    model.activate_document(url.clone(), tx);
    rx
}

fn deliver(model: &mut WorkspaceModel, rx: Receiver<WorkspaceMessage>) -> bool {
    match rx.recv_timeout(Duration::from_secs(10)).expect("activation reported back") {
        WorkspaceMessage::ActivateFinished { generation, root, result } => {
            model.finish_activate(generation, root, result).is_some()
        }
        other => panic!("expected ActivateFinished, got {other:?}"),
    }
}

fn activate(model: &mut WorkspaceModel, url: &PathBuf) {
    let rx = request(model, url);
    assert!(deliver(model, rx), "the latest activation applies");
    assert_eq!(model.active_document_url.as_ref(), Some(url));
}

/// The error an activation of `url` reports, `None` when it opened.
fn activation_error(model: &mut WorkspaceModel, url: &PathBuf) -> Option<String> {
    let rx = request(model, url);
    match rx
        .recv_timeout(Duration::from_secs(10))
        .expect("activation reported back")
    {
        WorkspaceMessage::ActivateFinished {
            generation,
            root,
            result,
        } => model
            .finish_activate(generation, root, result)
            .expect("the latest activation applies")
            .err(),
        other => panic!("expected ActivateFinished, got {other:?}"),
    }
}

/// R11: Don't Save on an inactive tab must drop its draft, so reopening
/// shows the disk text, clean.
#[test]
fn discarding_an_inactive_tab_drops_its_draft() {
    let (mut model, _dir, [a, b, _]) = project("discard-inactive");
    activate(&mut model, &a);
    let session = model.registered_sessions[0].clone();
    session
        .apply(DocumentMutation::ReplaceText("unsaved draft\n".into()), 0)
        .unwrap();
    activate(&mut model, &b);
    // The unsaved dialog's Don't Save ends in `close_document`.
    model.close_document(&a);
    activate(&mut model, &a);
    let snapshot = model.document_snapshot.clone().unwrap();
    assert_eq!(snapshot.text, "a on disk\n", "the discarded draft came back");
    assert_eq!(snapshot.save_state, DocumentSaveState::Clean);
    assert_eq!(std::fs::read_to_string(&a).unwrap(), "a on disk\n");
}

/// R10: selecting B then C keeps C even when B's read finishes last, and
/// B's unused session is released.
#[test]
fn a_superseded_activation_does_not_take_focus() {
    let (mut model, _dir, [_, b, c]) = project("superseded");
    let from_b = request(&mut model, &b);
    let from_c = request(&mut model, &c);
    assert!(deliver(&mut model, from_c));
    assert!(!deliver(&mut model, from_b), "B's late result was applied");
    assert_eq!(model.active_document_url.as_ref(), Some(&c));
    assert_eq!(model.open_documents, vec![c.clone()]);
    assert_eq!(model.registry.count(), 1, "B's stale session stayed registered");
}

/// R10: a result that lands after the project closed must not reopen it.
#[test]
fn an_activation_after_close_keeps_the_workspace_closed() {
    let (mut model, _dir, [_, b, _]) = project("after-close");
    let from_b = request(&mut model, &b);
    model.close();
    assert!(!deliver(&mut model, from_b));
    assert!(model.project_url.is_none() && model.active_document_url.is_none());
    assert!(!matches!(model.phase, WorkspacePhase::Ready));
    assert_eq!(model.registry.count(), 0, "the stale session stayed registered");
}

/// R10: re-selecting a superseded file keeps the session the newer request
/// shares with it registered.
#[test]
fn reselecting_a_superseded_file_keeps_its_session() {
    let (mut model, _dir, [_, b, c]) = project("reselect");
    let first_b = request(&mut model, &b);
    let from_c = request(&mut model, &c);
    let second_b = request(&mut model, &b);
    assert!(!deliver(&mut model, first_b));
    assert!(!deliver(&mut model, from_c));
    assert!(deliver(&mut model, second_b));
    let session = model.registered_sessions.iter().find(|s| s.path().raw_value() == "b.tex").unwrap().clone();
    let root = model.project_url.clone().unwrap();
    let held = model.registry.session(&root, session.path()).unwrap().unwrap();
    assert!(held.same_session(&session), "the registry lost the active tab's session");
    assert_eq!(model.registry.count(), 1);
}

/// E2: Replace all writes only the open project's files. A path from a
/// closed project with the same relative name stays untouched.
#[test]
fn replace_all_writes_only_files_of_the_open_project() {
    let (mut model, _dir, [a, _, _]) = project("replace-scope");
    let (_closed, _closed_dir, [closed_a, _, _]) = project("replace-scope-closed");
    let options = SearchOptions { query: "disk".into(), ..Default::default() };
    let done = model
        .replace_in_project(&[closed_a.clone(), a.clone()].map(|url| (url, DiskContentHash::hashing("a on disk\n"))), &options, "memory", None)
        .unwrap();
    assert_eq!(std::fs::read_to_string(&closed_a).unwrap(), "a on disk\n", "Replace wrote a closed project");
    assert_eq!(std::fs::read_to_string(&a).unwrap(), "a on memory\n");
    assert_eq!((done.files, done.matches), (1, 1));
}

/// A folder with a buildable `main.tex`.
fn tex_project(tag: &str) -> TempDir {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("pitex-open-{tag}-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("main.tex"), "\\documentclass{article}\n\\begin{document}\nHi.\n\\end{document}\n").unwrap();
    TempDir(dir)
}

type OpenReply = (u64, Result<OpenedProject, OpenFailure>);

/// Starts an open and holds its reply, as the main loop would before
/// dispatching it.
fn open_reply(model: &mut WorkspaceModel, path: &PathBuf) -> OpenReply {
    let (tx, rx) = channel();
    model.open(path.clone(), tx);
    match rx.recv_timeout(Duration::from_secs(10)).expect("open reported back") {
        WorkspaceMessage::OpenFinished { generation, result } => (generation, result),
        other => panic!("expected OpenFinished, got {other:?}"),
    }
}

/// Dispatches a held reply like the window does; false when it was ignored.
fn deliver_open(model: &mut WorkspaceModel, (generation, result): OpenReply) -> bool {
    match model.finish_open(generation, result) {
        None => false,
        Some(Ok(opened)) => {
            model.apply_open(&mut SettingsStore::new(Preferences::default()), opened);
            true
        }
        Some(Err(_)) => {
            model.open_failed("open failed".into());
            true
        }
    }
}

/// The error opening `path` reports, `None` when it opened.
fn open_error(path: &PathBuf) -> Option<String> {
    match open_reply(&mut WorkspaceModel::new(), path).1 {
        Ok(_) => None,
        Err(OpenFailure::Error(error)) => Some(error),
        Err(OpenFailure::RemoteOpen { error, .. }) => Some(error),
    }
}

fn is_project(model: &WorkspaceModel, dir: &TempDir) -> bool {
    matches!(model.phase, WorkspacePhase::Ready)
        && model.project_url.as_ref().map(|p| p.canonicalize().unwrap()) == Some(dir.0.canonicalize().unwrap())
}

/// E6: an open that finishes after Close Project leaves the status page
/// up and its session unregistered; opening the same folder again works.
#[test]
fn an_open_finishing_after_close_keeps_the_workspace_closed() {
    let dir = tex_project("after-close");
    let mut model = WorkspaceModel::new();
    let reply = open_reply(&mut model, &dir.0);
    model.close();
    assert!(!deliver_open(&mut model, reply), "the closed open was applied");
    assert!(matches!(model.phase, WorkspacePhase::NoProject));
    assert!(model.project_url.is_none() && model.registered_sessions.is_empty());
    assert_eq!(model.registry.count(), 0, "the closed open's session stayed registered");
    let reply = open_reply(&mut model, &dir.0);
    assert!(deliver_open(&mut model, reply));
    assert!(is_project(&model, &dir));
}

/// E6: a superseded open, success or failure, cannot replace the project
/// opened after it, even when both open the same folder.
#[test]
fn a_superseded_open_does_not_replace_the_current_project() {
    let (a, b) = (tex_project("superseded-a"), tex_project("superseded-b"));
    let mut model = WorkspaceModel::new();
    let from_a = open_reply(&mut model, &a.0);
    let from_b = open_reply(&mut model, &b.0);
    assert!(deliver_open(&mut model, from_b));
    assert!(!deliver_open(&mut model, from_a), "A's late open was applied");
    assert!(is_project(&model, &b));
    assert_eq!(model.registry.count(), 1, "A's stale session stayed registered");

    let failed = open_reply(&mut model, &a.0.join("missing.tex"));
    assert!(failed.1.is_err());
    let from_a = open_reply(&mut model, &a.0);
    assert!(deliver_open(&mut model, from_a));
    assert!(!deliver_open(&mut model, failed), "a stale failure closed the project");
    assert!(is_project(&model, &a));

    let first = open_reply(&mut model, &a.0);
    let second = open_reply(&mut model, &a.0);
    assert!(deliver_open(&mut model, second));
    assert!(!deliver_open(&mut model, first));
    assert!(is_project(&model, &a));
    let session = model.registered_sessions[0].clone();
    let root = model.project_url.clone().unwrap();
    let held = model.registry.session(&root, session.path()).unwrap().unwrap();
    assert!(held.same_session(&session), "the stale open released the current project's session");
}

/// A save that fails keeps the workspace and its unsaved text on screen, as
/// on the Mac: the error page is only for opening.
#[cfg(unix)]
#[test]
fn a_failed_save_keeps_the_workspace_and_its_unsaved_text() {
    use std::os::unix::fs::PermissionsExt;
    let (mut model, dir, [a, _, _]) = project("failed-save");
    activate(&mut model, &a);
    model.phase = WorkspacePhase::Ready;
    let session = model.registered_sessions[0].clone();
    let draft = session.apply(DocumentMutation::ReplaceText("unsaved draft\n".into()), 0).unwrap();
    model.document_snapshot = Some(draft);
    let autosaves = std::rc::Rc::new(std::cell::Cell::new(0));
    let armed = autosaves.clone();
    model.on_autosave_schedule = Some(Box::new(move || armed.set(armed.get() + 1)));
    std::fs::set_permissions(&a, std::fs::Permissions::from_mode(0o444)).unwrap();
    std::fs::set_permissions(&dir.0, std::fs::Permissions::from_mode(0o555)).unwrap();
    let root = std::fs::write(dir.0.join("probe"), b"").is_ok();
    model.save();
    let (tx, _rx) = channel();
    let new_file = model.create_document(pitex_shell::model::NewDocumentFormat::Latex, tx);
    std::fs::set_permissions(&dir.0, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::set_permissions(&a, std::fs::Permissions::from_mode(0o644)).unwrap();
    if root {
        return;
    }
    assert!(new_file.is_some(), "a New File that cannot be written reports why");
    // Autosave must not retry the failed write every few seconds until the next edit.
    assert_eq!(autosaves.get(), 0);
    assert!(matches!(model.phase, WorkspacePhase::Ready), "{:?}", model.phase);
    let snapshot = model.document_snapshot.clone().unwrap();
    assert_eq!(snapshot.text, "unsaved draft\n");
    assert_eq!(snapshot.save_state, DocumentSaveState::Dirty);
    assert!(model.save_failure.is_some_and(|problem| problem.contains("a.tex")));
    assert_eq!(std::fs::read_to_string(&a).unwrap(), "a on disk\n");
}

/// LW-14: Don't Save on a tab whose activation is still in flight. The
/// late reply must not reopen the discarded draft, so Save All leaves the
/// disk alone.
#[test]
fn closing_a_tab_drops_its_activation_in_flight() {
    let (mut model, _dir, [a, b, _]) = project("close-activating");
    activate(&mut model, &a);
    let session = model.registered_sessions[0].clone();
    session.apply(DocumentMutation::ReplaceText("discard me\n".into()), 0).unwrap();
    activate(&mut model, &b);
    let from_a = request(&mut model, &a);
    model.close_document(&a);
    assert!(!deliver(&mut model, from_a), "the closed tab's activation was applied");
    assert_eq!(model.active_document_url.as_ref(), Some(&b));
    assert_eq!(model.open_documents, vec![b.clone()]);
    assert_eq!(model.registered_sessions.len(), 1);
    assert_eq!(model.registry.count(), 1);
    assert_eq!(model.persist_dirty_sessions(), None);
    model.wait_for_pending_writes();
    assert_eq!(std::fs::read_to_string(&a).unwrap(), "a on disk\n");
    activate(&mut model, &a);
    let snapshot = model.document_snapshot.clone().unwrap();
    assert_eq!(snapshot.text, "a on disk\n");
    assert_eq!(snapshot.save_state, DocumentSaveState::Clean);
}

/// An active `a.tex` with the unsaved draft "mine".
fn dirty_a(tag: &str) -> (WorkspaceModel, TempDir, PathBuf) {
    let (mut model, dir, [a, _, _]) = project(tag);
    activate(&mut model, &a);
    let draft = model.registered_sessions[0].apply(DocumentMutation::ReplaceText("mine\n".into()), 0).unwrap();
    model.document_snapshot = Some(draft);
    (model, dir, a)
}

fn save_state(model: &WorkspaceModel) -> DocumentSaveState {
    model.document_snapshot.as_ref().unwrap().save_state
}

/// LW-13: a dirty file deleted on disk. Use External says why it cannot,
/// Keep Mine recreates the file and Save All is no longer blocked.
#[test]
fn keep_mine_recreates_a_file_deleted_on_disk() {
    let (mut model, _dir, a) = dirty_a("deleted");
    std::fs::remove_file(&a).unwrap();
    model.process_disk_change(&a);
    assert_eq!(save_state(&model), DocumentSaveState::Conflicted);
    model.resolve_conflict(true);
    assert!(model.save_failure.take().is_some_and(|problem| problem.contains("deleted")));
    assert_eq!(save_state(&model), DocumentSaveState::Conflicted);
    model.resolve_conflict(false);
    assert_eq!(model.save_failure, None);
    assert_eq!(std::fs::read_to_string(&a).unwrap(), "mine\n");
    assert_eq!(save_state(&model), DocumentSaveState::Clean);
    assert_eq!(model.persist_dirty_sessions(), None);
}

/// Another program wrote exactly the unsaved text: there is nothing to choose,
/// so the document is saved. A conflict already shown ends the same way.
#[test]
fn a_disk_change_to_the_unsaved_text_is_no_conflict() {
    let (mut model, _dir, a) = dirty_a("same-text");
    std::fs::write(&a, "mine\n").unwrap();
    model.process_disk_change(&a);
    assert_eq!(save_state(&model), DocumentSaveState::Clean);
    assert_eq!(model.persist_dirty_sessions(), None);

    let (mut model, _dir, a) = dirty_a("same-text-later");
    std::fs::write(&a, "theirs\n").unwrap();
    model.process_disk_change(&a);
    assert_eq!(save_state(&model), DocumentSaveState::Conflicted);
    std::fs::write(&a, "mine\n").unwrap();
    model.process_disk_change(&a);
    assert_eq!(save_state(&model), DocumentSaveState::Clean);
    assert_eq!(model.document_snapshot.as_ref().unwrap().text, "mine\n");
}

/// LW-13: an empty file is content, not absence.
#[test]
fn keep_mine_overwrites_a_file_emptied_on_disk() {
    let (mut model, _dir, a) = dirty_a("emptied");
    std::fs::write(&a, "").unwrap();
    model.process_disk_change(&a);
    assert_eq!(save_state(&model), DocumentSaveState::Conflicted);
    model.resolve_conflict(false);
    assert_eq!(std::fs::read_to_string(&a).unwrap(), "mine\n");
    assert_eq!(save_state(&model), DocumentSaveState::Clean);
}

/// LW-13: the disk moves again during a conflict (recreated after a
/// deletion, or a second external save). The first Keep Mine keeps the
/// newer version and asks again; the second, informed one replaces it.
#[test]
fn keep_mine_never_overwrites_a_version_it_has_not_seen() {
    for deleted in [true, false] {
        let (mut model, _dir, a) = dirty_a(if deleted { "recreated" } else { "edited-twice" });
        if deleted {
            std::fs::remove_file(&a).unwrap();
        } else {
            std::fs::write(&a, "external one\n").unwrap();
        }
        model.process_disk_change(&a);
        std::fs::write(&a, "external two\n").unwrap();
        model.process_disk_change(&a);
        model.resolve_conflict(false);
        assert_eq!(std::fs::read_to_string(&a).unwrap(), "external two\n", "deleted: {deleted}");
        assert!(model.save_failure.take().is_some_and(|problem| problem.contains("again")), "deleted: {deleted}");
        assert_eq!(save_state(&model), DocumentSaveState::Conflicted);
        model.resolve_conflict(false);
        assert_eq!(model.save_failure, None, "deleted: {deleted}");
        assert_eq!(std::fs::read_to_string(&a).unwrap(), "mine\n", "deleted: {deleted}");
        assert_eq!(save_state(&model), DocumentSaveState::Clean);
    }
}

/// LW-13: an unreadable file is not an observation. No conflict is
/// invented and Save refuses to replace it.
#[test]
fn an_unreadable_file_records_no_conflict() {
    use std::os::unix::fs::PermissionsExt;
    let (mut model, _dir, a) = dirty_a("unreadable");
    std::fs::set_permissions(&a, std::fs::Permissions::from_mode(0o000)).unwrap();
    let readable = std::fs::read(&a).is_ok();
    model.process_disk_change(&a);
    let state = save_state(&model);
    model.save();
    model.wait_for_pending_writes();
    std::fs::set_permissions(&a, std::fs::Permissions::from_mode(0o644)).unwrap();
    if readable {
        return;
    }
    assert_eq!(state, DocumentSaveState::Dirty);
    assert_eq!(std::fs::read_to_string(&a).unwrap(), "a on disk\n");
}

/// LW-01: the editor cannot hold a NUL. A source with one (a stray NUL, or
/// UTF-16 saved without a BOM) mounted blank, and the first keystroke then
/// replaced the whole file. Activation, reload and open refuse it by name,
/// so no session exists to save and the bytes stay as they were.
#[test]
fn a_source_with_nul_bytes_is_refused_and_never_written() {
    let refused = WorkspaceOpenError::UnsupportedText.to_string();
    let utf16: Vec<u8> = "\\section{A}\n"
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect();
    for (tag, bytes) in [("nul", b"part one\0part two\n".to_vec()), ("utf16", utf16)] {
        let (mut model, _dir, [a, b, c]) = project(tag);
        std::fs::write(&a, &bytes).unwrap();
        activate(&mut model, &b);
        assert_eq!(
            activation_error(&mut model, &a),
            Some(refused.clone()),
            "{tag}"
        );
        assert!(
            model
                .registered_sessions
                .iter()
                .all(|s| s.path().raw_value() != "a.tex"),
            "{tag}: a tab was mounted for a.tex"
        );
        // Search reads through the same rule: no hit for Replace All to refuse.
        let options = SearchOptions {
            query: "o".into(),
            ..Default::default()
        };
        let hits = WorkspaceModel::search_project_files(
            model.project_search_inputs(&options),
            &options,
            None,
        )
        .unwrap();
        let searched: Vec<_> = hits.iter().map(|file| file.url.clone()).collect();
        assert_eq!(searched, [b.clone(), c], "{tag}");
        // A clean open tab keeps its text when the disk gains a NUL.
        std::fs::write(&b, &bytes).unwrap();
        model.process_disk_change(&b);
        assert_eq!(
            model.document_snapshot.as_ref().unwrap().text,
            "b on disk\n",
            "{tag}"
        );
        assert_eq!(model.persist_dirty_sessions(), None, "{tag}");
        model.wait_for_pending_writes();
        assert_eq!(std::fs::read(&a).unwrap(), bytes, "{tag}");
        assert_eq!(std::fs::read(&b).unwrap(), bytes, "{tag}");

        let dir = tex_project(&format!("{tag}-open"));
        let main = dir.0.join("main.tex");
        std::fs::write(&main, &bytes).unwrap();
        assert_eq!(open_error(&main), Some(refused.clone()), "{tag}");
        assert_eq!(std::fs::read(&main).unwrap(), bytes, "{tag}");
    }
}

/// LW-04: on Linux a file name is bytes. `x<ff>.tex` and a real
/// `x\u{FFFD}.tex` shared one lossy session key, so Save All wrote an edit
/// of the first into the second. The undecodable name gets no session;
/// every decodable name, including NFC/NFD and case-only twins, saves its
/// own edit to its own file.
#[cfg(target_os = "linux")]
#[test]
fn an_undecodable_file_name_never_aliases_its_lossy_sibling() {
    use std::os::unix::ffi::OsStrExt;
    let refused = WorkspaceOpenError::UnsupportedFileName.to_string();
    let (mut model, dir, _) = project("lossy-name");
    let raw = dir.0.join(std::ffi::OsStr::from_bytes(b"x\xff.tex"));
    let decodable = [
        "x\u{FFFD}.tex",
        "\u{B17C}\u{BB38}.tex",
        "caf\u{E9}.tex",
        "cafe\u{301}.tex",
        "Main.tex",
        "main.tex",
    ]
    .map(|name| dir.0.join(name));
    for url in decodable.iter().chain([&raw]) {
        std::fs::write(url, "paper\n").unwrap();
        model.project_files.push(url.clone());
    }
    assert_eq!(activation_error(&mut model, &raw), Some(refused.clone()));
    assert!(
        model.registered_sessions.is_empty(),
        "the undecodable name got a session"
    );
    assert_eq!(open_error(&raw), Some(refused));

    for url in &decodable {
        activate(&mut model, url);
        let draft = model.document_snapshot.clone().unwrap();
        let session = model
            .registered_sessions
            .iter()
            .find(|s| s.path() == &draft.path)
            .unwrap()
            .clone();
        let edit = format!("{}\n", draft.path.raw_value());
        session
            .apply(DocumentMutation::ReplaceText(edit), draft.revision)
            .unwrap();
        assert_eq!(model.persist_dirty_sessions(), None);
        model.wait_for_pending_writes();
    }
    for url in &decodable {
        let name = url.file_name().unwrap().to_str().unwrap();
        assert_eq!(
            std::fs::read_to_string(url).unwrap(),
            format!("{name}\n"),
            "{url:?}"
        );
    }
    assert_eq!(
        std::fs::read_to_string(&raw).unwrap(),
        "paper\n",
        "Save All wrote the undecodable name"
    );
}

/// Replaces the text of the session for `url` with the draft `text`.
fn edit(model: &mut WorkspaceModel, url: &std::path::Path, text: &str) {
    let root = model.project_url.clone().unwrap();
    let rel = WorkspaceModel::relative_path(url, &root).unwrap();
    let session = model
        .registered_sessions
        .iter()
        .find(|s| s.path() == &rel)
        .unwrap()
        .clone();
    let draft = session
        .apply(
            DocumentMutation::ReplaceText(text.into()),
            session.snapshot().revision,
        )
        .unwrap();
    if model
        .document_snapshot
        .as_ref()
        .is_some_and(|s| s.path == rel)
    {
        model.document_snapshot = Some(draft);
    }
}

/// Every tab, session and registry entry names a file that exists, one each.
fn assert_tabs_match_disk(model: &WorkspaceModel) {
    let root = model.project_url.clone().unwrap();
    for url in &model.open_documents {
        assert!(url.exists(), "a tab for a missing file: {url:?}");
    }
    let mut paths: Vec<String> = model
        .registered_sessions
        .iter()
        .map(|s| s.path().raw_value().to_string())
        .collect();
    paths.sort();
    paths.dedup();
    assert_eq!(
        paths.len(),
        model.open_documents.len(),
        "{paths:?} vs {:?}",
        model.open_documents
    );
    assert_eq!(model.registry.count(), paths.len());
    for session in &model.registered_sessions {
        let held = model
            .registry
            .session(&root, session.path())
            .unwrap()
            .unwrap();
        assert!(
            held.same_session(session),
            "{} is not the registered session",
            session.path().raw_value()
        );
    }
}

/// LW-16: an activation in flight while its file is renamed, its folder
/// moved, or its folder trashed. The late reply must not bring the old
/// path back, nor its parked jump fire; the one draft saves to the new path.
#[test]
fn a_move_or_trash_drops_the_activation_in_flight() {
    for case in ["rename", "parent-move", "trash-unopened"] {
        let (mut model, dir, [_, b, _]) = project(&format!("move-activating-{case}"));
        let sub = dir.0.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        let a = sub.join("a.tex");
        std::fs::write(&a, "sub a on disk\n").unwrap();
        model.project_files.push(a.clone());
        let jumps = std::rc::Rc::new(std::cell::Cell::new(0));
        let seen = jumps.clone();
        model.on_jump_to = Some(Box::new(move |_, _| seen.set(seen.get() + 1)));
        if case != "trash-unopened" {
            activate(&mut model, &a);
            edit(&mut model, &a, "draft\n");
        }
        activate(&mut model, &b);
        let (tx, from_a) = channel();
        model.activate_document_at_line(a.clone(), 1, 0, tx);
        let new_a = match case {
            "rename" => {
                let new_a = sub.join("new.tex");
                std::fs::rename(&a, &new_a).unwrap();
                model.adopt_moved_paths(&[(a.clone(), new_a.clone())]);
                new_a
            }
            "parent-move" => {
                let moved = dir.0.join("moved");
                std::fs::rename(&sub, &moved).unwrap();
                model.adopt_moved_paths(&[(sub.clone(), moved.clone())]);
                moved.join("a.tex")
            }
            _ => {
                std::fs::remove_dir_all(&sub).unwrap();
                model.close_documents_under(std::slice::from_ref(&sub), &[]);
                a.clone()
            }
        };
        model.rescan_project();
        assert!(
            !deliver(&mut model, from_a),
            "{case}: the moved file's activation was applied"
        );
        assert_eq!(
            jumps.get(),
            0,
            "{case}: a jump parked for the old path fired"
        );
        assert_eq!(model.active_document_url.as_ref(), Some(&b), "{case}");
        assert_tabs_match_disk(&model);
        if case == "trash-unopened" {
            assert_eq!(model.open_documents, vec![b.clone()]);
            continue;
        }
        assert_eq!(
            model.open_documents.len(),
            2,
            "{case}: {:?}",
            model.open_documents
        );
        assert!(model.open_documents.contains(&new_a), "{case}");
        assert_eq!(model.persist_dirty_sessions(), None, "{case}");
        model.wait_for_pending_writes();
        assert_eq!(
            std::fs::read_to_string(&new_a).unwrap(),
            "draft\n",
            "{case}"
        );
        assert!(!a.exists(), "{case}: the old path came back");
        activate(&mut model, &new_a);
        assert_eq!(
            model.document_snapshot.as_ref().unwrap().save_state,
            DocumentSaveState::Clean
        );
        assert_tabs_match_disk(&model);
    }
}

/// LW-17: an open held while the project closes, the file changes on disk
/// and the same path opens again. In either delivery order the new project
/// shows the newest bytes, clean, against a matching baseline, with its
/// session the only registry entry. Same bytes too: the stale release must
/// not take the shared session from the accepted open.
#[test]
fn reopening_a_file_never_shows_the_closed_opens_bytes() {
    for (newer, stale_first) in [(true, true), (true, false), (false, true), (false, false)] {
        let dir = tex_project(&format!("reopen-{newer}-{stale_first}"));
        let main = dir.0.join("main.tex");
        let mut model = WorkspaceModel::new();
        let first = open_reply(&mut model, &main);
        model.close();
        let expected = if newer {
            "NEW BYTES\n".to_string()
        } else {
            std::fs::read_to_string(&main).unwrap()
        };
        std::fs::write(&main, &expected).unwrap();
        let second = open_reply(&mut model, &main);
        if stale_first {
            assert!(!deliver_open(&mut model, first));
            assert!(deliver_open(&mut model, second));
        } else {
            assert!(deliver_open(&mut model, second));
            assert!(!deliver_open(&mut model, first));
        }
        let label = format!("newer {newer}, stale first {stale_first}");
        let snapshot = model.document_snapshot.clone().unwrap();
        assert_eq!(snapshot.text, expected.as_str(), "{label}");
        assert_eq!(snapshot.save_state, DocumentSaveState::Clean, "{label}");
        assert_eq!(
            snapshot.disk_baseline_hash,
            DiskContentHash::hashing(&expected),
            "{label}"
        );
        assert_tabs_match_disk(&model);
    }
}

/// LW-17, activation: B's read held while C activates, B changes on disk
/// and B activates again. The newer read wins whichever reply lands first.
#[test]
fn reactivating_a_file_never_shows_a_superseded_reads_bytes() {
    for stale_first in [true, false] {
        let (mut model, _dir, [_, b, c]) = project(&format!("reactivate-{stale_first}"));
        let first_b = request(&mut model, &b);
        // Wait until the first read registered its session.
        let first_b = {
            let message = first_b.recv_timeout(Duration::from_secs(10)).unwrap();
            let (tx, rx) = channel();
            tx.send(message).unwrap();
            rx
        };
        activate(&mut model, &c);
        std::fs::write(&b, "NEW BYTES\n").unwrap();
        let second_b = request(&mut model, &b);
        if stale_first {
            assert!(!deliver(&mut model, first_b));
            assert!(deliver(&mut model, second_b));
        } else {
            assert!(deliver(&mut model, second_b));
            assert!(!deliver(&mut model, first_b));
        }
        let snapshot = model.document_snapshot.clone().unwrap();
        assert_eq!(snapshot.text, "NEW BYTES\n", "stale first {stale_first}");
        assert_eq!(snapshot.save_state, DocumentSaveState::Clean);
        assert_eq!(
            snapshot.disk_baseline_hash,
            DiskContentHash::hashing("NEW BYTES\n")
        );
        assert_tabs_match_disk(&model);
    }
}

/// LW-18: Save As from A onto an open B. A clean B shows what was saved,
/// clean, and its next edit saves; a B with unsaved edits keeps them and
/// gets a conflict instead of a silent overwrite of either version.
#[test]
fn save_as_onto_an_open_file_rebinds_or_protects_its_tab() {
    for dirty in [false, true] {
        let (mut model, _dir, [a, b, _]) = project(&format!("save-as-open-{dirty}"));
        activate(&mut model, &b);
        if dirty {
            edit(&mut model, &b, "b draft\n");
        }
        activate(&mut model, &a);
        let (tx, rx) = channel();
        assert_eq!(model.save_as(b.clone(), tx), None);
        assert!(deliver(&mut model, rx), "dirty {dirty}");
        assert_eq!(model.active_document_url.as_ref(), Some(&b));
        assert_eq!(std::fs::read_to_string(&b).unwrap(), "a on disk\n");
        let snapshot = model.document_snapshot.clone().unwrap();
        assert_tabs_match_disk(&model);
        if dirty {
            assert_eq!(snapshot.text, "b draft\n");
            assert_eq!(snapshot.save_state, DocumentSaveState::Conflicted);
            continue;
        }
        assert_eq!(snapshot.text, "a on disk\n");
        assert_eq!(snapshot.save_state, DocumentSaveState::Clean);
        assert_eq!(
            snapshot.disk_baseline_hash,
            DiskContentHash::hashing("a on disk\n")
        );
        edit(&mut model, &b, "b edited after save as\n");
        model.phase = WorkspacePhase::Ready;
        assert_eq!(model.persist_dirty_sessions(), None);
        model.wait_for_pending_writes();
        assert_eq!(
            std::fs::read_to_string(&b).unwrap(),
            "b edited after save as\n"
        );
    }
}

fn open_state(model: &WorkspaceModel, url: &std::path::Path) -> Option<DocumentSaveState> {
    let root = model.project_url.clone().unwrap();
    let rel = WorkspaceModel::relative_path(url, &root).unwrap();
    model.registered_sessions.iter().find(|s| s.path() == &rel).map(|s| s.snapshot().save_state)
}

/// A trash or a replacing copy or move runs on a worker while the window
/// stays editable. When it finishes, a tab edited after the user confirmed
/// keeps its text as a conflict with the disk; what the user agreed to
/// discard (clean, or unsaved and unchanged since the prompt) closes.
#[test]
fn a_worker_finish_keeps_a_tab_edited_after_the_prompt() {
    let (mut model, _dir, [a, b, c]) = project("finish-dirty");
    for url in [&a, &b, &c] {
        activate(&mut model, url);
    }
    edit(&mut model, &c, "agreed draft\n");
    let targets = vec![a.clone(), b.clone(), c.clone()];
    let agreed = model.open_revisions_under(&targets);
    assert_eq!(agreed.len(), 3);

    // While the worker runs: a typed into, b untouched; a is trashed,
    // b and c are replaced.
    edit(&mut model, &a, "typed during the trash\n");
    std::fs::remove_file(&a).unwrap();
    std::fs::write(&b, "replacement b\n").unwrap();
    std::fs::write(&c, "replacement c\n").unwrap();
    model.close_documents_under(&targets, &agreed);

    assert_eq!(model.open_documents, vec![a.clone()]);
    assert_eq!(open_state(&model, &a), Some(DocumentSaveState::Conflicted));
    assert_eq!(open_state(&model, &b), None);
    assert_eq!(open_state(&model, &c), None);
    assert!(!a.exists());

    // Closing the active c left a, the one tab, active. Keep Mine brings
    // the typed text back.
    assert_eq!(model.active_document_url.as_ref(), Some(&a));
    assert_eq!(model.document_snapshot.as_ref().map(|s| s.save_state), Some(DocumentSaveState::Conflicted));
    model.resolve_conflict(false);
    assert_eq!(model.save_failure, None);
    assert_eq!(std::fs::read_to_string(&a).unwrap(), "typed during the trash\n");
}

/// The same for a replaced file: an agreed draft edited again during the
/// copy stays open against the new disk text, which it does not overwrite.
#[test]
fn a_worker_finish_keeps_a_draft_edited_again_after_the_prompt() {
    let (mut model, _dir, [a, _, _]) = project("finish-redirty");
    activate(&mut model, &a);
    edit(&mut model, &a, "agreed draft\n");
    let agreed = model.open_revisions_under(std::slice::from_ref(&a));
    edit(&mut model, &a, "agreed draft, then more\n");
    std::fs::write(&a, "replacement a\n").unwrap();
    model.close_documents_under(std::slice::from_ref(&a), &agreed);
    assert_eq!(model.open_documents, vec![a.clone()]);
    assert_eq!(open_state(&model, &a), Some(DocumentSaveState::Conflicted));
    assert_eq!(std::fs::read_to_string(&a).unwrap(), "replacement a\n");
}

/// Every registered session as (path, text), sorted.
fn drafts(model: &WorkspaceModel) -> Vec<(String, String)> {
    let mut drafts: Vec<(String, String)> = model
        .registered_sessions
        .iter()
        .map(|s| (s.path().raw_value().to_string(), s.snapshot().text.to_string()))
        .collect();
    drafts.sort();
    drafts
}

/// LX-01: a rename or move to a name the project cannot key (`1:2.tex` at
/// the root reads as a drive) is refused before anything moves, for a file
/// and for a folder holding an open draft. A move that happened anyway
/// (outside Pitex) keeps the draft under the old name.
#[test]
fn a_name_the_project_cannot_key_never_drops_a_background_draft() {
    use pitex_shell::workspace_ops::{self, WorkspaceOpError};
    let (mut model, dir, [a, b, _]) = project("unkeyable");
    let root = dir.0.clone();
    let chapter = root.join("ch/x.tex");
    std::fs::create_dir_all(root.join("ch")).unwrap();
    std::fs::write(&chapter, "x on disk\n").unwrap();
    model.project_files.push(chapter.clone());
    activate(&mut model, &a);
    edit(&mut model, &a, "a draft\n");
    activate(&mut model, &chapter);
    edit(&mut model, &chapter, "x draft\n");
    activate(&mut model, &b);

    for (source, name) in [(&a, "1:2.tex"), (&root.join("ch"), "1:2")] {
        let refused = workspace_ops::rename_entry(source, name, &root);
        assert!(matches!(refused, Err(WorkspaceOpError::InvalidName(_))), "{refused:?}");
        assert!(source.exists());
    }
    // A folder that moves to the root keeps its key, a file of it does not.
    std::fs::create_dir_all(root.join("sub")).unwrap();
    std::fs::write(root.join("sub/1:2.tex"), "inner\n").unwrap();
    assert!(workspace_ops::plan_move(&[root.join("sub/1:2.tex")], &root, &root).is_err());
    assert!(workspace_ops::ensure_project_key("sub/1:2.tex").is_ok());
    assert!(workspace_ops::ensure_project_key("1:2.tex").is_err());

    // Moved by another program: the model keeps both drafts reachable.
    let odd = root.join("1:2.tex");
    std::fs::rename(&a, &odd).unwrap();
    model.adopt_moved_paths(&[(a.clone(), odd.clone())]);
    assert!(model.open_documents.contains(&a));
    assert!(model.has_unsaved_sessions());
    assert_eq!(
        drafts(&model),
        [
            ("a.tex".to_string(), "a draft\n".to_string()),
            ("b.tex".to_string(), "b on disk\n".to_string()),
            ("ch/x.tex".to_string(), "x draft\n".to_string()),
        ]
    );
}

/// LX-02: two names of one file (a hard link) are two entries. Renaming
/// one onto the other is refused, case-only spellings included, and the
/// model never folds two drafts into one session.
#[test]
#[cfg(unix)]
fn a_hard_link_never_folds_two_drafts_into_one() {
    use pitex_shell::workspace_ops::{self, WorkspaceOpError};
    let (mut model, dir, [a, b, _]) = project("hard-link");
    let root = dir.0.clone();
    let link = root.join("d.tex");
    std::fs::hard_link(&a, &link).unwrap();
    model.project_files.push(link.clone());
    activate(&mut model, &a);
    edit(&mut model, &a, "DRAFT-A\n");
    activate(&mut model, &link);
    edit(&mut model, &link, "DRAFT-D\n");
    activate(&mut model, &b);

    let refused = workspace_ops::rename_entry(&a, "d.tex", &root);
    assert!(matches!(refused, Err(WorkspaceOpError::AlreadyExists(_))), "{refused:?}");
    let upper = root.join("A.tex");
    std::fs::hard_link(&a, &upper).unwrap();
    assert!(matches!(
        workspace_ops::rename_entry(&upper, "a.tex", &root),
        Err(WorkspaceOpError::AlreadyExists(_))
    ));
    assert!(a.exists() && link.exists() && upper.exists());

    // Even when told about it, the model keeps each draft in its own tab.
    model.adopt_moved_paths(&[(a.clone(), link.clone())]);
    assert_eq!(model.open_documents.iter().filter(|u| **u == link).count(), 1);
    assert!(model.open_documents.contains(&a));
    assert_eq!(
        drafts(&model),
        [
            ("a.tex".to_string(), "DRAFT-A\n".to_string()),
            ("b.tex".to_string(), "b on disk\n".to_string()),
            ("d.tex".to_string(), "DRAFT-D\n".to_string()),
        ]
    );
}

/// LX-09: a mode 0444 main.tex opened directly gets no write lease, and
/// Clean then leaves its outputs. The writable folder opened as the
/// project cleans them.
#[test]
fn clean_follows_the_write_lease_of_the_real_open() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tex_project("clean-lease");
    let main = dir.0.join("main.tex");
    let outputs = ["main.pdf", "main.aux"].map(|name| dir.0.join(name));
    for output in &outputs {
        std::fs::write(output, "built").unwrap();
    }
    std::fs::set_permissions(&main, std::fs::Permissions::from_mode(0o444)).unwrap();
    let mut model = WorkspaceModel::new();
    let reply = open_reply(&mut model, &main);
    assert!(deliver_open(&mut model, reply));
    if model.read_write {
        // Running as root ignores the file's mode: nothing to check.
        return;
    }
    assert!(model.clean_build_artifacts().is_err());
    for output in &outputs {
        assert_eq!(std::fs::read_to_string(output).unwrap(), "built");
    }
    let mut model = WorkspaceModel::new();
    let reply = open_reply(&mut model, &dir.0);
    assert!(deliver_open(&mut model, reply));
    assert!(model.read_write);
    assert_eq!(model.clean_build_artifacts(), Ok(()));
    assert!(outputs.iter().all(|output| !output.exists()));
}

/// Lets a reader stuck on the FIFO at `path` go after 5 s, so a regression
/// fails on its timing instead of hanging the run.
fn release_fifo_later(path: PathBuf) {
    std::thread::spawn(move || {
        use std::os::unix::fs::OpenOptionsExt;
        std::thread::sleep(Duration::from_secs(5));
        for _ in 0..50 {
            let writer = std::fs::OpenOptions::new().write(true).custom_flags(libc::O_NONBLOCK).open(&path);
            if writer.is_ok() {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    });
}

/// LX-17: a source replaced by a FIFO. The disk monitor's reload and a
/// Save both fail at once instead of waiting for a writer; the draft and
/// the FIFO stay.
#[test]
fn a_source_replaced_by_a_fifo_never_blocks_reload_or_save() {
    let (mut model, _dir, a) = dirty_a("fifo");
    std::fs::remove_file(&a).unwrap();
    assert!(std::process::Command::new("mkfifo").arg(&a).status().unwrap().success());
    release_fifo_later(a.clone());
    let started = std::time::Instant::now();
    model.process_disk_change(&a);
    let failure = model.persist_dirty_sessions();
    assert!(started.elapsed() < Duration::from_secs(4), "reload or save waited on the FIFO");
    assert!(failure.is_some_and(|problem| problem.contains("could not be saved")));
    let snapshot = model.document_snapshot.clone().unwrap();
    assert_eq!(snapshot.text, "mine\n");
    assert_eq!(snapshot.save_state, DocumentSaveState::Dirty);
    use std::os::unix::fs::FileTypeExt;
    assert!(std::fs::symlink_metadata(&a).unwrap().file_type().is_fifo());
}

/// LX-20: Save As onto the active file's own name is a Save. The session
/// takes the new baseline, so the next Save All and the watcher's echo of
/// the write find nothing to report.
#[test]
fn save_as_onto_its_own_name_commits_the_session() {
    let (mut model, _dir, a) = dirty_a("save-as-self");
    model.phase = WorkspacePhase::Ready;
    let (tx, _rx) = channel();
    assert_eq!(model.save_as(a.clone(), tx), None);
    assert_eq!(std::fs::read_to_string(&a).unwrap(), "mine\n");
    let snapshot = model.document_snapshot.clone().unwrap();
    assert_eq!(snapshot.save_state, DocumentSaveState::Clean);
    assert_eq!(snapshot.disk_baseline_hash, DiskContentHash::hashing("mine\n"));
    assert_eq!(model.persist_dirty_sessions(), None);
    model.process_disk_change(&a);
    assert_eq!(save_state(&model), DocumentSaveState::Clean);
    assert_eq!(model.document_snapshot.as_ref().unwrap().text, "mine\n");
}

/// LX-20: a change made on disk since the file was read still wins a
/// conflict, not a silent overwrite, when Save As names the same file.
#[test]
fn save_as_onto_its_own_changed_name_keeps_the_external_version() {
    let (mut model, _dir, a) = dirty_a("save-as-self-changed");
    std::fs::write(&a, "external\n").unwrap();
    let (tx, _rx) = channel();
    assert!(model.save_as(a.clone(), tx).is_some());
    assert_eq!(std::fs::read_to_string(&a).unwrap(), "external\n");
    assert_eq!(save_state(&model), DocumentSaveState::Conflicted);
    assert_eq!(model.document_snapshot.as_ref().unwrap().text, "mine\n");
}

/// LX-26: a draft over the 32 MB the editor opens is never written, by
/// Save All or Save As, and stays in the editor; one at the cap saves and
/// opens again. The byte past the cap is half of a two-byte character.
#[test]
fn a_draft_beyond_the_open_cap_is_kept_and_not_saved() {
    use pitex_shell::model::MAX_TEXT_BYTES;
    let limit = MAX_TEXT_BYTES as usize;
    let over = format!("{}é", "x".repeat(limit - 1));
    assert_eq!(over.len(), limit + 1);
    let (mut model, dir, [a, _, _]) = project("too-large");
    activate(&mut model, &a);
    edit(&mut model, &a, &over);
    model.phase = WorkspacePhase::Ready;
    let problem = model.persist_dirty_sessions().expect("an oversized save is refused");
    assert!(problem.contains("32 MB"), "{problem}");
    let copy = dir.0.join("copy.tex");
    let (tx, _rx) = channel();
    assert!(model.save_as(copy.clone(), tx).is_some_and(|problem| problem.contains("32 MB")));
    assert!(!copy.exists());
    assert_eq!(std::fs::read_to_string(&a).unwrap(), "a on disk\n");
    let snapshot = model.document_snapshot.clone().unwrap();
    assert_eq!(snapshot.save_state, DocumentSaveState::Dirty);
    assert_eq!(snapshot.text.len(), limit + 1);

    edit(&mut model, &a, &"x".repeat(limit));
    assert_eq!(model.persist_dirty_sessions(), None);
    assert_eq!(WorkspaceModel::read_exact_utf8(&a).ok().map(|text| text.len()), Some(limit));
}

/// LX-21: the record of an own write belongs to the session that wrote it.
/// Save "One", close the tab, reopen it after the disk became "Two", then
/// put "One" back on disk: the reopened tab takes it, as any external edit.
#[test]
fn an_own_write_of_a_closed_tab_never_hides_a_later_disk_change() {
    let (mut model, _dir, [a, _, _]) = project("own-write-closed");
    activate(&mut model, &a);
    edit(&mut model, &a, "One\n");
    model.phase = WorkspacePhase::Ready;
    assert_eq!(model.persist_dirty_sessions(), None);
    model.close_document(&a);
    std::fs::write(&a, "Two\n").unwrap();
    activate(&mut model, &a);
    assert_eq!(model.document_snapshot.as_ref().unwrap().text, "Two\n");
    std::fs::write(&a, "One\n").unwrap();
    model.process_disk_change(&a);
    let snapshot = model.document_snapshot.clone().unwrap();
    assert_eq!(snapshot.text, "One\n");
    assert_eq!(snapshot.save_state, DocumentSaveState::Clean);
    assert_eq!(snapshot.disk_baseline_hash, DiskContentHash::hashing("One\n"));
}

/// LX-21: the same session still takes its own write's echo for its own,
/// even after typing past it.
#[test]
fn an_own_write_echo_leaves_its_session_alone() {
    let (mut model, _dir, [a, _, _]) = project("own-write-echo");
    activate(&mut model, &a);
    edit(&mut model, &a, "One\n");
    model.phase = WorkspacePhase::Ready;
    assert_eq!(model.persist_dirty_sessions(), None);
    edit(&mut model, &a, "One and more\n");
    model.process_disk_change(&a);
    let snapshot = model.document_snapshot.clone().unwrap();
    assert_eq!(snapshot.text, "One and more\n");
    assert_eq!(snapshot.save_state, DocumentSaveState::Dirty);
    assert_eq!(snapshot.conflict, None);
}

/// R17L-04: Save As onto a hard link outside a read-only project would change
/// the project's file with it; any other place outside still works.
#[cfg(unix)]
#[test]
fn save_as_through_an_outside_hard_link_keeps_a_read_only_project() {
    let (dir, outside) = (tex_project("read-only-link"), tex_project("read-only-elsewhere"));
    let (chapter, backup, copy) = (dir.0.join("chapter.tex"), outside.0.join("backup.tex"), outside.0.join("copy.tex"));
    std::fs::write(&chapter, "Original chapter\n").unwrap();
    std::fs::hard_link(&chapter, &backup).unwrap();
    std::fs::write(&copy, "Old copy\n").unwrap();
    let mut model = WorkspaceModel::new();
    let reply = open_reply(&mut model, &dir.0.join("main.tex"));
    assert!(deliver_open(&mut model, reply));
    model.read_write = false;
    assert!(model.save_as(backup, channel().0).is_some());
    assert_eq!(std::fs::read_to_string(&chapter).unwrap(), "Original chapter\n");
    assert_eq!(model.save_as(copy.clone(), channel().0), None);
    assert!(std::fs::read_to_string(&copy).unwrap().contains("Hi."));
}
