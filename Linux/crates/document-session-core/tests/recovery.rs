use document_session_core::*;
use project_core::ProjectFile;
use std::path::{Path, PathBuf};
use tex_domain::{NormalizedRelativePath, StableDocumentID};

fn temp_dir(tag: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("pitex-recovery-{tag}-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn session(path: &str, text: &str) -> DocumentSession {
    let file = ProjectFile {
        document_id: StableDocumentID::new(path.trim_end_matches(".tex")).unwrap(),
        path: NormalizedRelativePath::new(path).unwrap(),
    };
    DocumentSession::new(&file, text.to_string(), None)
}

fn edit(session: &DocumentSession, text: &str) {
    let revision = session.snapshot().revision;
    session.apply(DocumentMutation::ReplaceText(text.to_string()), revision).unwrap();
}

fn unsaved(root: &Path, sessions: &[&DocumentSession]) -> Vec<RecoveredBuffer> {
    sessions.iter().filter_map(|s| RecoveredBuffer::of(root, &s.snapshot())).collect()
}

fn texts(orphans: &Orphans) -> Vec<(String, String)> {
    orphans.buffers.iter().map(|b| (b.path.clone(), b.text.clone())).collect()
}

#[test]
fn a_crash_leaves_the_unsaved_buffers_and_nothing_else() {
    let base = temp_dir("crash");
    let root = PathBuf::from("/projects/paper");
    let main = session("main.tex", "saved");
    let intro = session("intro.tex", "saved");
    let notes = session("notes.tex", "saved");
    let mut store = RecoveryStore::open(&base).unwrap();
    edit(&main, "first draft");
    edit(&intro, "intro draft");
    store.record(&unsaved(&root, &[&main, &intro, &notes])).unwrap();
    edit(&main, "second draft");
    // intro is saved: its copy goes.
    let saved = intro.snapshot();
    intro.apply(DocumentMutation::CommitSave { written_disk_hash: saved.content_hash() }, saved.revision).unwrap();
    store.record(&unsaved(&root, &[&main, &intro, &notes])).unwrap();
    // A live process's copies are not offered.
    assert!(Orphans::find(&base, None).buffers.is_empty());

    drop(store); // the process dies: its lock goes with it
    let orphans = Orphans::find(&base, None);
    assert_eq!(texts(&orphans), [("main.tex".to_string(), "second draft".to_string())]);
    let buffer = &orphans.buffers[0];
    assert_eq!(buffer.root, root);
    assert_eq!(buffer.url(), root.join("main.tex"));
    assert_eq!(buffer.disk_baseline_hash, DiskContentHash::hashing("saved"));
    // A second instance cannot take the same copies while they are offered.
    assert!(Orphans::find(&base, None).buffers.is_empty());
    drop(orphans);
    // Declined, not discarded: offered again next time.
    assert_eq!(Orphans::find(&base, None).buffers.len(), 1);
    std::fs::remove_dir_all(&base).unwrap();
}

#[test]
fn discarding_every_copy_removes_the_folder() {
    let base = temp_dir("discard");
    let root = PathBuf::from("/projects/paper");
    let main = session("main.tex", "saved");
    edit(&main, "draft");
    let mut store = RecoveryStore::open(&base).unwrap();
    store.record(&unsaved(&root, &[&main])).unwrap();
    drop(store);
    let orphans = Orphans::find(&base, None);
    for buffer in &orphans.buffers {
        buffer.discard().unwrap();
    }
    drop(orphans);
    assert!(Orphans::find(&base, None).buffers.is_empty());
    assert_eq!(std::fs::read_dir(&base).unwrap().count(), 0);
    std::fs::remove_dir_all(&base).unwrap();
}

#[test]
fn a_crash_before_the_lock_is_renamed_leaves_nothing_behind() {
    let base = temp_dir("pending");
    let stale = base.join("4242-000000001");
    std::fs::create_dir_all(&stale).unwrap();
    std::fs::write(stale.join("lock.pending"), b"").unwrap();
    // Just created: it may be a live process that has not locked it yet.
    let starting = base.join("4243-000000002");
    std::fs::create_dir_all(&starting).unwrap();
    std::fs::write(starting.join("lock.pending"), b"").unwrap();
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(120);
    std::fs::File::options().write(true).open(stale.join("lock.pending")).unwrap().set_modified(old).unwrap();
    let live = RecoveryStore::open(&base).unwrap();

    let orphans = Orphans::find(&base, Some(live.dir()));
    assert!(orphans.buffers.is_empty());
    drop(orphans);

    assert!(!stale.exists());
    assert!(starting.join("lock.pending").exists());
    assert!(live.dir().exists());
    live.close();
    std::fs::remove_dir_all(&base).unwrap();
}

#[test]
fn a_clean_exit_and_a_discard_leave_nothing() {
    let base = temp_dir("clean");
    let root = PathBuf::from("/projects/paper");
    let main = session("main.tex", "saved");
    edit(&main, "draft");
    let mut store = RecoveryStore::open(&base).unwrap();
    store.record(&unsaved(&root, &[&main])).unwrap();
    // Closing the tab with Don't Save: the buffer is no longer open.
    store.record(&[]).unwrap();
    drop(store);
    assert!(Orphans::find(&base, None).buffers.is_empty());

    let mut store = RecoveryStore::open(&base).unwrap();
    store.record(&unsaved(&root, &[&main])).unwrap();
    store.close();
    assert!(Orphans::find(&base, None).buffers.is_empty());
    assert_eq!(std::fs::read_dir(&base).unwrap().count(), 0);
    std::fs::remove_dir_all(&base).unwrap();
}

#[test]
fn a_restored_buffer_saves_only_over_the_disk_text_it_was_based_on() {
    let dir = temp_dir("restore");
    let url = dir.join("main.tex");
    std::fs::write(&url, "saved").unwrap();
    let main = session("main.tex", "saved");
    edit(&main, "draft");
    let recovered = RecoveredBuffer::of(&dir, &main.snapshot()).unwrap();
    // The file changed on disk after the crash.
    std::fs::write(&url, "changed elsewhere").unwrap();
    let reopened = session("main.tex", "changed elsewhere");
    let revision = reopened.snapshot().revision;
    let restored = reopened
        .apply(
            DocumentMutation::ResolveConflict {
                text: recovered.text.clone(),
                disk_baseline_hash: recovered.disk_baseline_hash,
            },
            revision,
        )
        .unwrap();
    assert_eq!(restored.text, "draft");
    assert_eq!(restored.save_state, DocumentSaveState::Dirty);
    let outcome = AtomicDocumentStore::new().save(&restored.text, &url, Some(restored.disk_baseline_hash));
    assert!(matches!(outcome, DocumentSaveOutcome::StaleBaseline(_)), "{outcome:?}");
    assert_eq!(std::fs::read_to_string(&url).unwrap(), "changed elsewhere");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_newest_copy_of_a_file_comes_first() {
    let base = temp_dir("duplicates");
    let root = PathBuf::from("/projects/paper");
    for text in ["older draft", "newer draft"] {
        let main = session("main.tex", "saved");
        edit(&main, text);
        let mut store = RecoveryStore::open(&base).unwrap();
        store.record(&unsaved(&root, &[&main])).unwrap();
        drop(store);
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let orphans = Orphans::find(&base, None);
    assert_eq!(texts(&orphans), [
        ("main.tex".to_string(), "newer draft".to_string()),
        ("main.tex".to_string(), "older draft".to_string()),
    ]);
    drop(orphans);
    std::fs::remove_dir_all(&base).unwrap();
}

/// LX-22: the same draft returns after a save of other text. Its copy
/// carries the newer disk baseline, so a restore after a crash saves over
/// the file it was based on without a false conflict.
#[test]
fn a_draft_recorded_again_over_a_newer_baseline_is_rewritten() {
    let base = temp_dir("baseline");
    let root = PathBuf::from("/projects/paper");
    let main = session("main.tex", "original");
    let mut store = RecoveryStore::open(&base).unwrap();
    edit(&main, "draft");
    store.record(&unsaved(&root, &[&main])).unwrap();
    edit(&main, "intermediate");
    let saved = main.snapshot();
    main.apply(DocumentMutation::CommitSave { written_disk_hash: saved.content_hash() }, saved.revision).unwrap();
    // Saved and edited back between two recovery ticks.
    edit(&main, "draft");
    store.record(&unsaved(&root, &[&main])).unwrap();

    drop(store);
    let orphans = Orphans::find(&base, None);
    assert_eq!(texts(&orphans), [("main.tex".to_string(), "draft".to_string())]);
    assert_eq!(orphans.buffers[0].disk_baseline_hash, DiskContentHash::hashing("intermediate"));
    drop(orphans);
    std::fs::remove_dir_all(&base).unwrap();
}

#[test]
fn recovered_buffer_url_joins_relative_components_with_native_separator() {
    let root = PathBuf::from(if cfg!(windows) {
        r"\\?\Volume{1234-5678}\"
    } else {
        "/projects/paper"
    });
    let file = ProjectFile {
        document_id: StableDocumentID::new("intro").unwrap(),
        path: NormalizedRelativePath::new("sections/intro.tex").unwrap(),
    };
    let nested = DocumentSession::new(&file, "saved".to_string(), None);
    edit(&nested, "draft");
    let buffer = RecoveredBuffer::of(&root, &nested.snapshot()).unwrap();
    let expected = root.join("sections").join("intro.tex");
    assert_eq!(buffer.url(), expected);
    if cfg!(windows) {
        assert!(!buffer.url().to_string_lossy().contains('/'));
    }
}
