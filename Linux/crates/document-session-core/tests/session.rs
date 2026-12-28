//! Port of `Packages/TexCore/Tests/TexCoreTests/DocumentSessionPersistenceTests.swift`.

use document_session_core::*;
use project_core::ProjectFile;
use std::path::PathBuf;
use tex_domain::{NormalizedRelativePath, StableDocumentID};

fn temp_root() -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "texspark-tests-{}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn main_file() -> ProjectFile {
    ProjectFile {
        document_id: StableDocumentID::new("main").unwrap(),
        path: NormalizedRelativePath::new("main.tex").unwrap(),
    }
}

fn make_session(initial_text: &str) -> DocumentSession {
    DocumentSession::new(&main_file(), initial_text.to_string(), None)
}

#[test]
fn canonical_project_and_relative_path_aliases_coalesce() {
    let root = temp_root();
    let nested = root.join("sources");
    std::fs::create_dir_all(&nested).unwrap();

    let registry = DocumentSessionRegistry::new();
    let canonical_file = ProjectFile {
        document_id: StableDocumentID::new("main").unwrap(),
        path: NormalizedRelativePath::new("sources/main.tex").unwrap(),
    };
    let aliased_file = ProjectFile {
        document_id: canonical_file.document_id.clone(),
        path: NormalizedRelativePath::new("sources/./draft/../main.tex").unwrap(),
    };

    let first = registry
        .open(&root, &canonical_file, "first".to_string(), None)
        .unwrap();
    let second = registry
        .open(&nested.join(".."), &aliased_file, "first".to_string(), None)
        .unwrap();
    assert!(first.same_session(&second));
    assert_eq!(registry.count(), 1);
    let did_close = registry.close(&root, &first).unwrap();
    assert!(did_close);

    let reopened = registry
        .open(&root, &canonical_file, "reopened".to_string(), None)
        .unwrap();
    assert!(!first.same_session(&reopened));
    let reopened_snapshot = reopened.snapshot();
    assert_eq!(reopened_snapshot.text, "reopened");
    let stale_close = registry.close(&root, &first).unwrap();
    assert!(!stale_close);
    let registered = registry
        .session(&root, &canonical_file.path)
        .unwrap()
        .unwrap();
    assert!(registered.same_session(&reopened));

    let _ = std::fs::remove_dir_all(&root);
}

/// LW-17: a clean session left by a superseded request is not handed to
/// a later open that read other bytes; a session with unsaved edits or a
/// conflict always is. `register` keeps an accepted session registered
/// after a stale release.
#[test]
fn registry_shares_only_a_session_that_holds_the_read_or_unsaved_edits() {
    let root = temp_root();
    let registry = DocumentSessionRegistry::new();
    let file = main_file();
    let open = |text: &str| {
        registry
            .open(
                &root,
                &file,
                text.into(),
                Some(DiskContentHash::hashing(text)),
            )
            .unwrap()
    };

    let stale = open("old bytes");
    assert!(
        open("old bytes").same_session(&stale),
        "the same read shares its session"
    );
    let fresh = open("new bytes");
    assert!(
        !fresh.same_session(&stale),
        "a newer read got the older bytes"
    );
    assert_eq!(fresh.snapshot().text, "new bytes");
    assert_eq!(registry.count(), 1);
    assert!(
        !registry.close(&root, &stale).unwrap(),
        "a stale release removed the newer session"
    );
    assert!(registry
        .session(&root, &file.path)
        .unwrap()
        .unwrap()
        .same_session(&fresh));

    // Same bytes, other baseline: not the session the caller read.
    let other_baseline = registry
        .open(
            &root,
            &file,
            "new bytes".into(),
            Some(DiskContentHash::new(7)),
        )
        .unwrap();
    assert!(!other_baseline.same_session(&fresh));

    let draft = open("disk");
    draft
        .apply(DocumentMutation::ReplaceText("unsaved".into()), 0)
        .unwrap();
    assert!(
        open("other disk").same_session(&draft),
        "unsaved edits were dropped"
    );
    draft
        .apply_text_neutral(DocumentMutation::RecordExternalChange {
            observed_disk_hash: Some(DiskContentHash::new(9)),
        })
        .unwrap();
    assert_eq!(draft.snapshot().save_state, DocumentSaveState::Conflicted);
    assert!(
        open("third disk").same_session(&draft),
        "a conflicted session was replaced"
    );

    // A stale release before acceptance; the accepted reply registers again.
    let accepted = open("accepted");
    assert!(registry.close(&root, &accepted).unwrap());
    assert_eq!(registry.count(), 0);
    registry.register(&root, &accepted).unwrap();
    assert!(registry
        .session(&root, &file.path)
        .unwrap()
        .unwrap()
        .same_session(&accepted));
    assert_eq!(registry.count(), 1);

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn non_native_mutation_requires_and_checks_expected_revision() {
    let session = make_session("zero");

    let err = session
        .apply_originated(OriginatedDocumentMutation {
            mutation: DocumentMutation::ReplaceText("unversioned".into()),
            origin: DocumentMutationOrigin::AiProposal,
            expected_revision: None,
        })
        .unwrap_err();
    match err {
        ApplyOriginatedError::Revision(
            OriginatedDocumentMutationError::ExpectedRevisionRequired {
                origin: DocumentMutationOrigin::AiProposal,
            },
        ) => {}
        other => panic!("expected revision-required error, got {other:?}"),
    }

    session
        .apply_originated(OriginatedDocumentMutation {
            mutation: DocumentMutation::ReplaceText("one".into()),
            origin: DocumentMutationOrigin::TextKit,
            expected_revision: None,
        })
        .unwrap();

    let err = session
        .apply_originated(OriginatedDocumentMutation {
            mutation: DocumentMutation::ReplaceText("stale".into()),
            origin: DocumentMutationOrigin::Recovery,
            expected_revision: Some(0),
        })
        .unwrap_err();
    match err {
        ApplyOriginatedError::Session(DocumentSessionError::StaleRevision {
            expected: 0,
            actual: 1,
        }) => {}
        other => panic!("expected stale revision error, got {other:?}"),
    }

    let snapshot = session.snapshot();
    assert_eq!(snapshot.text, "one");
    assert_eq!(snapshot.content_hash(), DiskContentHash::hashing("one"));
}

#[test]
fn external_collision_preserves_local_and_observed_disk_content() {
    let root = temp_root();
    let file = root.join("main.tex");
    std::fs::write(&file, "baseline").unwrap();
    let baseline_hash = DiskContentHash::hashing("baseline");
    std::fs::write(&file, "external edit").unwrap();

    let outcome = AtomicDocumentStore::new().save("local edit", &file, Some(baseline_hash));
    let DocumentSaveOutcome::StaleBaseline(conflict) = outcome else {
        panic!("expected stale baseline, got {outcome:?}")
    };
    assert_eq!(conflict.local.text, "local edit");
    assert_eq!(conflict.local.hash, DiskContentHash::hashing("local edit"));
    let observed = conflict.observed_disk.unwrap();
    assert_eq!(observed.text, "external edit");
    assert_eq!(observed.hash, DiskContentHash::hashing("external edit"));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "external edit");

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn atomic_successful_save_reloads_exact_content_and_hash() {
    let root = temp_root();
    let file = root.join("main.tex");
    std::fs::write(&file, "baseline").unwrap();
    let store = AtomicDocumentStore::new();

    let save = store.save(
        "saved π content",
        &file,
        Some(DiskContentHash::hashing("baseline")),
    );
    assert_eq!(
        save,
        DocumentSaveOutcome::Saved(PersistedDocument::new(
            "saved π content".to_string(),
            None
        ))
    );
    assert_eq!(
        store.load(&file, Some(DiskContentHash::hashing("saved π content"))),
        DocumentLoadOutcome::Loaded(PersistedDocument::new(
            "saved π content".to_string(),
            None
        ))
    );
    assert_eq!(std::fs::read(&file).unwrap(), "saved π content".as_bytes());

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn interrupted_write_removes_only_its_temporary_file() {
    let root = temp_root();
    let file = root.join("main.tex");
    let unrelated = root.join("keep.tmp");
    std::fs::create_dir(&file).unwrap();
    std::fs::write(&unrelated, "unrelated").unwrap();

    let outcome = AtomicDocumentStore::new().save(
        "local",
        &file,
        Some(DiskContentHash::new(1)),
    );
    assert!(
        matches!(outcome, DocumentSaveOutcome::InterruptedWrite { .. }),
        "expected interrupted write, got {outcome:?}"
    );

    assert!(file.is_dir());
    assert_eq!(std::fs::read_to_string(&unrelated).unwrap(), "unrelated");
    let names: std::collections::HashSet<String> = std::fs::read_dir(&root)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        names,
        ["main.tex".to_string(), "keep.tmp".to_string()]
            .into_iter()
            .collect()
    );

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn wrong_baseline_never_overwrites_or_loses_either_version() {
    let root = temp_root();
    let file = root.join("chapter.tex");
    std::fs::write(&file, "disk truth").unwrap();

    let outcome = AtomicDocumentStore::new().save(
        "valuable local work",
        &file,
        Some(DiskContentHash::hashing("old baseline")),
    );
    let DocumentSaveOutcome::StaleBaseline(conflict) = outcome else {
        panic!("expected stale baseline, got {outcome:?}")
    };
    assert_eq!(conflict.local.text, "valuable local work");
    assert_eq!(
        conflict.local.hash,
        DiskContentHash::hashing("valuable local work")
    );
    let observed = conflict.observed_disk.unwrap();
    assert_eq!(observed.text, "disk truth");
    assert_eq!(observed.hash, DiskContentHash::hashing("disk truth"));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "disk truth");

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn partial_edits_preserve_unicode_revisions_and_conflicts() {
    let session = make_session("한👩🏽‍💻 end");
    let first = session.apply(DocumentMutation::ReplaceRange {
        utf16_offset: 1, utf16_length: 7, text: "새".into(),
    }, 0).unwrap();
    assert_eq!(first.text, "한새 end");
    assert_eq!(first.content_hash(), DiskContentHash::hashing(&first.text));
    assert_eq!(first.save_state, DocumentSaveState::Dirty);
    assert!(matches!(session.apply(DocumentMutation::ReplaceRange {
        utf16_offset: 0, utf16_length: 0, text: "stale".into(),
    }, 0), Err(DocumentSessionError::StaleRevision { .. })));
    let emoji = make_session("👩x");
    assert!(matches!(emoji.apply(DocumentMutation::ReplaceRange {
        utf16_offset: 1, utf16_length: 0, text: "bad".into(),
    }, 0), Err(DocumentSessionError::InvalidRange)));
    assert_eq!(emoji.snapshot().revision, 0);
    assert_eq!(emoji.snapshot().text, "👩x");
    let appended = emoji.apply(DocumentMutation::ReplaceRange {
        utf16_offset: 3, utf16_length: 0, text: "!".into(),
    }, 0).unwrap();
    assert_eq!(appended.text, "👩x!");
}

// Off-main saves: edits and conflicts may land between the write and its
// commit (ports of the Swift commitSave(writtenRevision:resolving:) tests).

fn disk(written: &DocumentSnapshot) -> PersistedDocument {
    PersistedDocument::new(written.text.to_string(), None)
}

fn dirty_session() -> (DocumentSession, DocumentSnapshot) {
    let session = make_session("base");
    let edited = session
        .apply(DocumentMutation::ReplaceText("written".into()), 0)
        .unwrap();
    assert_eq!(edited.save_state, DocumentSaveState::Dirty);
    (session, edited)
}

#[test]
fn written_save_at_the_current_revision_is_commit_save() {
    let (session, written) = dirty_session();
    let committed = session
        .commit_written_save(&disk(&written), written.revision, None)
        .unwrap();
    assert_eq!(committed.save_state, DocumentSaveState::Clean);
    assert_eq!(committed.disk_baseline_hash, written.content_hash());
    assert_eq!(committed.revision, written.revision + 1);
    assert!(matches!(
        session.commit_written_save(&PersistedDocument::new("other".into(), None), committed.revision, None),
        Err(DocumentSessionError::SavedContentHashMismatch { .. })
    ));
}

#[test]
fn edits_during_the_write_only_move_the_baseline() {
    let (session, written) = dirty_session();
    let newer = session
        .apply(DocumentMutation::ReplaceText("written + typed".into()), written.revision)
        .unwrap();
    let committed = session
        .commit_written_save(&disk(&written), written.revision, None)
        .unwrap();
    assert_eq!(committed.text, "written + typed");
    assert_eq!(committed.content_hash(), newer.content_hash());
    assert_eq!(committed.disk_baseline_hash, written.content_hash());
    assert_eq!(committed.save_state, DocumentSaveState::Dirty);
    assert_eq!(committed.conflict, None);
    assert_eq!(committed.revision, newer.revision + 1);

    // The disk now holds the written text, so the next save of the newer
    // text is a normal save — not a false conflict.
    let root = temp_root();
    let url = root.join("main.tex");
    std::fs::write(&url, "written").unwrap();
    match AtomicDocumentStore::new().save(&committed.text, &url, Some(committed.disk_baseline_hash)) {
        DocumentSaveOutcome::Saved(_) => {}
        other => panic!("expected a clean save, got {other:?}"),
    }
}

#[test]
fn a_conflict_recorded_during_the_write_wins_unless_it_is_being_resolved() {
    let (session, written) = dirty_session();
    session
        .apply(DocumentMutation::ReplaceText("typed".into()), written.revision)
        .unwrap();
    let conflicted = session
        .apply_text_neutral(DocumentMutation::RecordExternalChange {
            observed_disk_hash: Some(DiskContentHash::hashing("external")),
        })
        .unwrap();
    let untouched = session
        .commit_written_save(&disk(&written), written.revision, None)
        .unwrap();
    assert_eq!(untouched, conflicted);

    // The keep-mine path names the conflict it resolves: that one yields.
    let resolved = session
        .commit_written_save(&disk(&written), written.revision, conflicted.conflict)
        .unwrap();
    assert_eq!(resolved.conflict, None);
    assert_eq!(resolved.disk_baseline_hash, written.content_hash());
    assert_eq!(resolved.save_state, DocumentSaveState::Dirty);

    assert!(matches!(
        session.commit_written_save(&disk(&written), resolved.revision + 1, None),
        Err(DocumentSessionError::StaleRevision { .. })
    ));
}

#[test]
fn text_neutral_mutations_apply_at_the_current_revision_only() {
    let (session, written) = dirty_session();
    session
        .apply(DocumentMutation::ReplaceText("typed".into()), written.revision)
        .unwrap();
    let conflicted = session
        .apply_text_neutral(DocumentMutation::RecordSaveConflict {
            observed_disk_hash: Some(DiskContentHash::hashing("disk")),
        })
        .unwrap();
    assert_eq!(conflicted.save_state, DocumentSaveState::Conflicted);
    for mutation in [
        DocumentMutation::ReplaceText("x".into()),
        DocumentMutation::CommitSave { written_disk_hash: conflicted.content_hash() },
        DocumentMutation::ResolveConflict { text: "x".into(), disk_baseline_hash: conflicted.content_hash() },
    ] {
        assert_eq!(session.apply_text_neutral(mutation), Err(DocumentSessionError::NotTextNeutral));
    }
    assert_eq!(session.snapshot(), conflicted);
}

/// LW-13: a second collision keeps the draft conflicted but moves the
/// observation to the newer disk state, missing included.
#[test]
fn a_second_collision_publishes_the_newer_disk_state() {
    let (session, written) = dirty_session();
    let first = session
        .apply_text_neutral(DocumentMutation::RecordExternalChange { observed_disk_hash: None })
        .unwrap();
    assert!(matches!(first.conflict, Some(DocumentConflict::ExternalModification { observed_disk: None, .. })));
    let newer = Some(DiskContentHash::hashing("external two"));
    let second = session
        .apply_text_neutral(DocumentMutation::RecordSaveConflict { observed_disk_hash: newer })
        .unwrap();
    assert_eq!(second.save_state, DocumentSaveState::Conflicted);
    assert_eq!(second.text, written.text);
    assert!(matches!(second.conflict, Some(DocumentConflict::ExternalModification { observed_disk, .. }) if observed_disk == newer));
}

#[test]
fn close_step_asks_before_unsaved_text_is_dropped() {
    assert_eq!(close_step(&[DocumentSaveState::Clean], None), CloseStep::Close);
    assert_eq!(close_step(&[DocumentSaveState::Dirty], None), CloseStep::Ask);
    assert_eq!(
        close_step(&[DocumentSaveState::Conflicted], Some(CloseChoice::Cancel)),
        CloseStep::Stay
    );
    assert_eq!(
        close_step(&[DocumentSaveState::Dirty], Some(CloseChoice::Save)),
        CloseStep::SaveThenClose
    );
    assert_eq!(
        close_step(&[DocumentSaveState::Dirty], Some(CloseChoice::Discard)),
        CloseStep::Close
    );
}

#[test]
fn replace_bytes_replaces_a_longer_file_and_leaves_its_neighbor() {
    let root = temp_root();
    let dest = root.join("draft.tex");
    let neighbor = root.join("other.tex");
    std::fs::write(&dest, b"original-and-longer").unwrap();
    std::fs::write(&neighbor, b"keep").unwrap();

    AtomicDocumentStore::replace_bytes(b"new", &dest).unwrap();

    assert_eq!(std::fs::read(&dest).unwrap(), b"new");
    assert_eq!(std::fs::read(&neighbor).unwrap(), b"keep");
}

#[cfg(unix)]
#[test]
fn replace_bytes_resolves_a_final_symlink_and_keeps_the_link() {
    let root = temp_root();
    let target = root.join("target.txt");
    let link = root.join("link.txt");
    std::fs::write(&target, b"original-and-longer").unwrap();
    std::os::unix::fs::symlink(&target, &link).unwrap();

    AtomicDocumentStore::replace_bytes_following_symlink(b"new", &link).unwrap();

    assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
    assert_eq!(std::fs::read(&link).unwrap(), b"new");
    assert_eq!(std::fs::read(&target).unwrap(), b"new");
    assert!(std::fs::read_dir(&root).unwrap().all(|entry| {
        !entry.unwrap().file_name().to_string_lossy().contains(".tmp")
    }));
}

/// As on the Mac: the rename needs only the folder's write permission, so a
/// read-only file would otherwise be replaced without a word.
#[cfg(unix)]
#[test]
fn saving_never_replaces_a_read_only_file() {
    use std::os::unix::fs::PermissionsExt;
    let root = temp_root();
    let target = root.join("library.bib");
    let link = root.join("refs.bib");
    std::fs::write(&target, b"baseline").unwrap();
    std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o444)).unwrap();
    std::os::unix::fs::symlink("library.bib", &link).unwrap();
    if std::fs::OpenOptions::new().write(true).open(&target).is_ok() {
        return; // root writes anything
    }

    for path in [&target, &link] {
        let outcome = AtomicDocumentStore::new().save("edit", path, Some(DiskContentHash::hashing("baseline")));
        let expected = DocumentSaveOutcome::PermissionFailure { path: path.to_string_lossy().into_owned() };
        assert_eq!(format!("{outcome:?}"), format!("{expected:?}"));
        assert_eq!(std::fs::read(&target).unwrap(), b"baseline");
    }
    assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
}

#[cfg(unix)]
#[test]
fn saving_through_a_symlink_writes_the_target_and_keeps_the_link() {
    let root = temp_root();
    let shared = root.join("shared");
    std::fs::create_dir_all(&shared).unwrap();
    let target = shared.join("library.bib");
    let link = root.join("refs.bib");
    std::fs::write(&target, b"baseline").unwrap();
    std::os::unix::fs::symlink("shared/library.bib", &link).unwrap();

    let outcome = AtomicDocumentStore::new().save("edit", &link, Some(DiskContentHash::hashing("baseline")));

    assert!(matches!(outcome, DocumentSaveOutcome::Saved(_)), "{outcome:?}");
    assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
    assert_eq!(std::fs::read(&target).unwrap(), b"edit");
    assert!(std::fs::read_dir(&root).unwrap().chain(std::fs::read_dir(&shared).unwrap()).all(|entry| {
        !entry.unwrap().file_name().to_string_lossy().contains(".tmp")
    }));
}

#[cfg(unix)]
#[test]
fn saving_keeps_the_original_file_mode() {
    use std::os::unix::fs::PermissionsExt;
    let root = temp_root();
    for mode in [0o600, 0o755] {
        let saved = root.join(format!("saved-{mode:o}.tex"));
        let replaced = root.join(format!("replaced-{mode:o}.tex"));
        for file in [&saved, &replaced] {
            std::fs::write(file, b"baseline").unwrap();
            std::fs::set_permissions(file, std::fs::Permissions::from_mode(mode)).unwrap();
        }

        let outcome = AtomicDocumentStore::new().save("edit", &saved, Some(DiskContentHash::hashing("baseline")));
        assert!(matches!(outcome, DocumentSaveOutcome::Saved(_)));
        AtomicDocumentStore::replace_bytes(b"edit", &replaced).unwrap();

        for file in [&saved, &replaced] {
            assert_eq!(std::fs::read(file).unwrap(), b"edit");
            assert_eq!(std::fs::metadata(file).unwrap().permissions().mode() & 0o7777, mode, "{}", file.display());
        }
    }
}

/// A file shared through an ACL stays shared, and the ACL's mask does not
/// become its group's permission.
#[cfg(target_os = "linux")]
#[test]
fn saving_keeps_the_acl_and_the_user_attributes() {
    use std::os::unix::ffi::OsStrExt;
    let root = temp_root();
    let file = root.join("refs.bib");
    std::fs::write(&file, b"baseline").unwrap();
    let path = std::ffi::CString::new(file.as_os_str().as_bytes()).unwrap();
    let get = |name: &str| {
        let name = std::ffi::CString::new(name).unwrap();
        let mut value = [0u8; 256];
        let size = unsafe { libc::getxattr(path.as_ptr(), name.as_ptr(), value.as_mut_ptr().cast(), value.len()) };
        usize::try_from(size).ok().map(|size| value[..size].to_vec())
    };
    // user::rw-, user:12345:rw-, group::r--, mask::rw-, other::r--
    let mut acl = 2u32.to_le_bytes().to_vec();
    for (tag, bits, id) in [(1u16, 6u16, u32::MAX), (2, 6, 12345), (4, 4, u32::MAX), (16, 6, u32::MAX), (32, 4, u32::MAX)] {
        acl.extend(tag.to_le_bytes());
        acl.extend(bits.to_le_bytes());
        acl.extend(id.to_le_bytes());
    }
    for (name, value) in [("system.posix_acl_access", acl.as_slice()), ("user.tag", b"thesis")] {
        let attribute = std::ffi::CString::new(name).unwrap();
        let set = unsafe { libc::setxattr(path.as_ptr(), attribute.as_ptr(), value.as_ptr().cast(), value.len(), 0) };
        if set != 0 {
            return; // this filesystem has none to keep
        }
    }

    let outcome = AtomicDocumentStore::new().save("edit", &file, Some(DiskContentHash::hashing("baseline")));
    assert!(matches!(outcome, DocumentSaveOutcome::Saved(_)), "{outcome:?}");
    assert_eq!(std::fs::read(&file).unwrap(), b"edit");
    assert_eq!(get("system.posix_acl_access"), Some(acl));
    assert_eq!(get("user.tag").as_deref(), Some(b"thesis".as_slice()));
}

#[cfg(target_os = "linux")]
#[test]
fn replacing_a_plain_file_drops_the_directory_default_acl() {
    use std::os::unix::{ffi::OsStrExt, fs::PermissionsExt};
    let root = temp_root();
    let file = root.join("main.tex");
    std::fs::write(&file, "before").unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o640)).unwrap();
    let path = std::ffi::CString::new(root.as_os_str().as_bytes()).unwrap();
    let mut acl = 2u32.to_le_bytes().to_vec();
    let user = unsafe { libc::getuid() };
    for (tag, bits, id) in [(1u16, 7u16, u32::MAX), (2, 4, user), (4, 0, u32::MAX), (16, 4, u32::MAX), (32, 0, u32::MAX)] {
        acl.extend(tag.to_le_bytes());
        acl.extend(bits.to_le_bytes());
        acl.extend(id.to_le_bytes());
    }
    let set = unsafe { libc::setxattr(path.as_ptr(), b"system.posix_acl_default\0".as_ptr().cast(), acl.as_ptr().cast(), acl.len(), 0) };
    if set != 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ENOTSUP) {
        return;
    }
    assert_eq!(set, 0);
    let has_acl = |path: &std::path::Path| {
        let path = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
        let size = unsafe { libc::getxattr(path.as_ptr(), b"system.posix_acl_access\0".as_ptr().cast(), std::ptr::null_mut(), 0) };
        if size < 0 { assert_eq!(std::io::Error::last_os_error().raw_os_error(), Some(libc::ENODATA)); }
        size > 0
    };
    let control = root.join("new.tex");
    AtomicDocumentStore::replace_bytes(b"inherits", &control).unwrap();
    assert!(has_acl(&control));
    assert!(!has_acl(&file));
    let outcome = AtomicDocumentStore::new().save("saved", &file, Some(DiskContentHash::hashing("before")));
    assert!(matches!(outcome, DocumentSaveOutcome::Saved(_)), "{outcome:?}");
    assert!(!has_acl(&file));
    assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o640);
}

fn entry_names(dir: &std::path::Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// Save As, PDF export and the submission archive write through
/// `replace_bytes`: like Save, it must not use the folder's permission to
/// replace a file the user cannot write.
#[cfg(unix)]
#[test]
fn every_store_write_refuses_a_read_only_file_and_keeps_it() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let root = temp_root();
    let file = root.join("paper.tex");
    std::fs::write(&file, b"new work").unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o444)).unwrap();
    if std::fs::OpenOptions::new().write(true).open(&file).is_ok() {
        return; // root writes anything
    }
    let inode = std::fs::metadata(&file).unwrap().ino();

    let error = AtomicDocumentStore::replace_bytes(b"a on disk", &file).unwrap_err();
    assert!(
        error.contains("access was denied") && error.contains("paper.tex"),
        "{error}"
    );
    let outcome = AtomicDocumentStore::new().save(
        "a on disk",
        &file,
        Some(DiskContentHash::hashing("new work")),
    );
    assert!(
        matches!(outcome, DocumentSaveOutcome::PermissionFailure { .. }),
        "{outcome:?}"
    );
    assert_eq!(std::fs::read(&file).unwrap(), b"new work");
    assert_eq!(std::fs::metadata(&file).unwrap().ino(), inode);
    assert_eq!(entry_names(&root), ["paper.tex"]);

    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
    AtomicDocumentStore::replace_bytes(b"a on disk", &file).unwrap();
    assert_eq!(std::fs::read(&file).unwrap(), b"a on disk");
}

/// Keep Mine after a deletion saves against an absent file. A link that
/// arrived at the name since, even one that points nowhere, is not absence.
#[cfg(unix)]
#[test]
fn saving_against_absence_never_replaces_an_entry_that_arrived() {
    let root = temp_root();
    let dangling = root.join("chapter.tex");
    let looped = root.join("loop.tex");
    std::os::unix::fs::symlink("gone/chapter.tex", &dangling).unwrap();
    std::os::unix::fs::symlink("loop.tex", &looped).unwrap();
    for (link, target) in [(&dangling, "gone/chapter.tex"), (&looped, "loop.tex")] {
        let outcome = AtomicDocumentStore::new().save("local", link, None);
        assert!(
            matches!(outcome, DocumentSaveOutcome::InterruptedWrite { .. }),
            "{outcome:?}"
        );
        assert!(std::fs::symlink_metadata(link)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(
            std::fs::read_link(link).unwrap(),
            std::path::Path::new(target)
        );
    }
    assert_eq!(entry_names(&root), ["chapter.tex", "loop.tex"]);

    // A name that is really free is created; an empty file is a version.
    let absent = root.join("absent.tex");
    let outcome = AtomicDocumentStore::new().save("local", &absent, None);
    assert!(
        matches!(outcome, DocumentSaveOutcome::Saved(_)),
        "{outcome:?}"
    );
    assert_eq!(std::fs::read(&absent).unwrap(), b"local");
    let empty = root.join("empty.tex");
    std::fs::write(&empty, b"").unwrap();
    let DocumentSaveOutcome::StaleBaseline(conflict) =
        AtomicDocumentStore::new().save("local", &empty, None)
    else {
        panic!("an empty file is not absence")
    };
    assert_eq!(
        conflict.observed_disk.map(|disk| disk.hash),
        Some(DiskContentHash::hashing(""))
    );
    assert_eq!(std::fs::read(&empty).unwrap(), b"");
    assert_eq!(
        entry_names(&root),
        ["absent.tex", "chapter.tex", "empty.tex", "loop.tex"]
    );
}

/// The temporary file sits beside the destination, so its name must fit the
/// same 255-byte component limit even when the destination's name already
/// does; multibyte names reach the limit sooner.
#[test]
fn saves_fit_beside_names_at_the_component_limit() {
    let root = temp_root();
    let names = ["a".repeat(251) + ".tex", "\u{d55c}".repeat(83) + ".tex"];
    for name in &names {
        let file = root.join(name);
        std::fs::write(&file, "initial").unwrap();
        let outcome = AtomicDocumentStore::new().save(
            "saved",
            &file,
            Some(DiskContentHash::hashing("initial")),
        );
        assert!(
            matches!(outcome, DocumentSaveOutcome::Saved(_)),
            "{outcome:?}"
        );
        assert_eq!(std::fs::read(&file).unwrap(), b"saved");
        AtomicDocumentStore::replace_bytes(b"replaced", &file).unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"replaced");
        let created = root.join(format!(
            "b{}",
            &name[name.chars().next().unwrap().len_utf8()..]
        ));
        AtomicDocumentStore::replace_bytes(b"save as", &created).unwrap();
        assert_eq!(std::fs::read(&created).unwrap(), b"save as");
    }
    assert_eq!(entry_names(&root).len(), 4, "{:?}", entry_names(&root));
}

/// Windows' own text for an access list, and the call that sets one from it.
#[cfg(windows)]
mod access_list {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;
    use windows_sys::Win32::Security::{GetFileSecurityW, SetFileSecurityW, DACL_SECURITY_INFORMATION};

    #[link(name = "advapi32")]
    extern "system" {
        fn ConvertStringSecurityDescriptorToSecurityDescriptorW(text: *const u16, revision: u32, descriptor: *mut *mut c_void, size: *mut u32) -> i32;
        fn ConvertSecurityDescriptorToStringSecurityDescriptorW(descriptor: *mut c_void, revision: u32, information: u32, text: *mut *mut u16, length: *mut u32) -> i32;
    }

    fn wide(text: &std::ffi::OsStr) -> Vec<u16> {
        text.encode_wide().chain([0]).collect()
    }

    // Only the `\\?\` form of a path may have more than 260 characters.
    fn wide_path(path: &Path) -> Vec<u16> {
        wide(std::fs::canonicalize(path).unwrap().as_os_str())
    }

    pub fn set(path: &Path, text: &str) {
        let mut descriptor = std::ptr::null_mut();
        unsafe {
            assert_ne!(ConvertStringSecurityDescriptorToSecurityDescriptorW(wide(text.as_ref()).as_ptr(), 1, &mut descriptor, std::ptr::null_mut()), 0);
            assert_ne!(SetFileSecurityW(wide_path(path).as_ptr(), DACL_SECURITY_INFORMATION, descriptor), 0);
        }
    }

    pub fn of(path: &Path) -> String {
        let mut descriptor = [0u32; 1024];
        let (mut text, mut length, mut size) = (std::ptr::null_mut(), 0, 0);
        unsafe {
            assert_ne!(GetFileSecurityW(wide_path(path).as_ptr(), DACL_SECURITY_INFORMATION, descriptor.as_mut_ptr().cast(), 4096, &mut size), 0);
            assert_ne!(ConvertSecurityDescriptorToStringSecurityDescriptorW(descriptor.as_mut_ptr().cast(), 1, DACL_SECURITY_INFORMATION, &mut text, &mut length), 0);
            String::from_utf16_lossy(std::slice::from_raw_parts(text, length as usize)).trim_end_matches('\0').to_owned()
        }
    }
}

/// R12W-10: a file its folder would open to everyone stays closed, and a
/// hidden one hidden, whichever way it is written.
#[cfg(windows)]
#[test]
fn a_saved_file_keeps_its_access_list_and_attributes() {
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    const HIDDEN: u32 = 0x2;
    // Deep enough for the temporary file's path to pass 260 characters.
    let root = temp_root().join("a shared folder ".repeat(12).trim_end());
    std::fs::create_dir(&root).unwrap();
    let file = root.join("referee.tex");
    std::fs::OpenOptions::new().write(true).create_new(true).attributes(HIDDEN).open(&file).unwrap();
    let from_folder = access_list::of(&file);
    // The system and the file's creator, nothing from the folder.
    access_list::set(&file, "D:P(A;;FA;;;SY)(A;;FA;;;CO)(A;;FA;;;BU)");
    let own = access_list::of(&file);
    assert_ne!(own, from_folder);
    let state = || (access_list::of(&file), std::fs::metadata(&file).unwrap().file_attributes() & HIDDEN);

    let outcome = AtomicDocumentStore::new().save("saved", &file, Some(DiskContentHash::hashing("")));
    assert!(matches!(outcome, DocumentSaveOutcome::Saved(_)), "{outcome:?}");
    assert_eq!(state(), (own.clone(), HIDDEN), "after a save");
    AtomicDocumentStore::replace_bytes(b"replaced", &file).unwrap();
    assert_eq!(state(), (own, HIDDEN), "after an export over it");
    assert_eq!(std::fs::read(&file).unwrap(), b"replaced");

    // A file beside it still gets the folder's list.
    let new = root.join("new.tex");
    AtomicDocumentStore::replace_bytes(b"new", &new).unwrap();
    assert_eq!(access_list::of(&new), from_folder);
    assert_eq!(entry_names(&root).len(), 2, "{:?}", entry_names(&root));
}

#[cfg(windows)]
#[test]
fn a_save_and_an_export_keep_named_data_streams() {
    let root = temp_root();
    let file = root.join("main.tex");
    let notes = root.join("main.tex:notes");
    let other = root.join("main.tex:메모");
    std::fs::write(&file, "a much longer document").unwrap();
    std::fs::write(&notes, b"private\0notes").unwrap();
    std::fs::write(&other, b"second").unwrap();
    let check = |expected: &[u8]| {
        assert_eq!(std::fs::read(&file).unwrap(), expected);
        assert_eq!(std::fs::read(&notes).unwrap(), b"private\0notes");
        assert_eq!(std::fs::read(&other).unwrap(), b"second");
    };
    let outcome = AtomicDocumentStore::new().save("short", &file, Some(DiskContentHash::hashing("a much longer document")));
    assert!(matches!(outcome, DocumentSaveOutcome::Saved(_)), "{outcome:?}");
    check(b"short");
    AtomicDocumentStore::replace_bytes(b"zip", &file).unwrap();
    check(b"zip");
}

#[cfg(windows)]
#[test]
fn a_save_with_an_unreadable_access_list_stops_before_publication() {
    let root = temp_root();
    let file = root.join("main.tex");
    std::fs::write(&file, "original").unwrap();
    // Owner Rights denies READ_CONTROL, while still granting writes and WRITE_DAC.
    access_list::set(&file, "D:P(D;;RC;;;OW)(A;;FA;;;WD)");
    let result = AtomicDocumentStore::replace_bytes(b"replacement", &file);
    access_list::set(&file, "D:P(A;;FA;;;WD)");
    assert!(result.is_err());
    assert_eq!(std::fs::read(&file).unwrap(), b"original");
    assert_eq!(entry_names(&root), ["main.tex"]);
}

/// A shared folder whose users write each other's files but delete only their
/// own: the save cannot take the file's name, and leaves nothing behind.
#[cfg(windows)]
#[test]
fn a_save_that_may_not_replace_the_file_leaves_no_temporary() {
    let root = temp_root();
    let file = root.join("main.tex");
    std::fs::write(&file, "theirs").unwrap();
    // Everyone reads and writes, without the right to delete.
    access_list::set(&file, "D:P(A;;0x1201bf;;;WD)");
    access_list::set(&root, "D:P(A;;0x1201bf;;;WD)(A;OICIIO;FA;;;CO)");
    let saved = AtomicDocumentStore::replace_bytes(b"mine", &file);
    access_list::set(&root, "D:P(A;OICI;FA;;;WD)");
    assert_eq!(entry_names(&root), ["main.tex"], "{saved:?}");
}

#[test]
fn offset_conversions_match_a_char_walk() {
    let text = "a\u{e9}한😀\n".repeat(80);
    assert_eq!(utf16_len(&text), text.encode_utf16().count());
    let mut boundaries = std::collections::HashMap::new();
    let mut units = 0;
    for (byte, ch) in text.char_indices() {
        boundaries.insert(units, byte);
        units += ch.len_utf16();
    }
    boundaries.insert(units, text.len());
    for utf16 in 0..=units + 2 {
        assert_eq!(utf16_to_byte(&text, utf16), boundaries.get(&utf16).copied(), "{utf16}");
    }
}

#[test]
fn save_state_and_text_revision_follow_the_text() {
    let session = make_session("saved");
    let typed = session.apply(DocumentMutation::ReplaceRange {
        utf16_offset: 5, utf16_length: 0, text: "!".into(),
    }, 0).unwrap();
    assert_eq!((typed.save_state, typed.text_revision), (DocumentSaveState::Dirty, 1));
    let erased = session.apply(DocumentMutation::ReplaceRange {
        utf16_offset: 5, utf16_length: 1, text: String::new(),
    }, 1).unwrap();
    assert_eq!(erased.save_state, DocumentSaveState::Clean);
    // Same length as the disk text, other bytes: still dirty.
    let swapped = session.apply(DocumentMutation::ReplaceText("SAVED".into()), 2).unwrap();
    assert_eq!(swapped.save_state, DocumentSaveState::Dirty);
    let saved = session
        .commit_written_save(&PersistedDocument::new("SAVED".into(), None), 3, None)
        .unwrap();
    assert_eq!((saved.save_state, saved.text_revision), (DocumentSaveState::Clean, 3));
    // A save that raced typing: the written text is the baseline.
    let raced = session.apply(DocumentMutation::ReplaceText("SAVED+".into()), 4).unwrap();
    let older = session
        .commit_written_save(&PersistedDocument::new("SAVED".into(), None), 3, None)
        .unwrap();
    assert_eq!(older.save_state, DocumentSaveState::Dirty);
    assert_eq!(older.text_revision, raced.revision);
    let back = session.apply(DocumentMutation::ReplaceText("SAVED".into()), older.revision).unwrap();
    assert_eq!(back.save_state, DocumentSaveState::Clean);
    // Opened against a different disk baseline: dirty, and hashed to tell.
    let recovered = DocumentSession::new(&main_file(), "draft".into(), Some(DiskContentHash::hashing("disk")));
    assert_eq!(recovered.snapshot().save_state, DocumentSaveState::Dirty);
}

/// Old code hashed the whole document on every edit: 7 ms at 8 MB in a
/// release build, about 60 ms in this debug one. Typing near the top keeps
/// the walk to the edit short, so the time left is the per-edit copies.
#[test]
fn typing_in_a_large_document_does_not_hash_it_per_keystroke() {
    let text = "Some $x$ text {with} \\cmd tokens.\n".repeat((8 << 20) / 36);
    let session = make_session(&text);
    let started = std::time::Instant::now();
    for revision in 0..100 {
        let typed = session.apply(DocumentMutation::ReplaceRange {
            utf16_offset: 40, utf16_length: 0, text: "x".into(),
        }, revision).unwrap();
        assert_eq!(typed.save_state, DocumentSaveState::Dirty);
    }
    let elapsed = started.elapsed();
    println!("100 edits near the top of 8 MB: {elapsed:?}");
    assert!(elapsed < std::time::Duration::from_secs(1), "{elapsed:?}");
}

/// Save state must be exactly what hashing the whole text against the disk
/// baseline says (the old rule), over random typing that keeps returning to
/// the saved text, with saves, replace-all and conflicts in between.
#[test]
fn save_state_matches_hashing_the_text_over_random_edits() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../Fixtures/projects/large/main.tex");
    let large = std::fs::read_to_string(path).unwrap();
    let mut cut = 20_000;
    while !large.is_char_boundary(cut) {
        cut += 1;
    }
    let mut state = 0x2545_F491_4F6C_DD1Du64;
    let mut next = |bound: usize| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state % bound.max(1) as u64) as usize
    };
    let check = |after: &DocumentSnapshot, step: usize| {
        let expected = if after.conflict.is_some() {
            DocumentSaveState::Conflicted
        } else if DiskContentHash::hashing(&after.text) != after.disk_baseline_hash {
            DocumentSaveState::Dirty
        } else {
            DocumentSaveState::Clean
        };
        assert_eq!(after.save_state, expected, "step {step}");
    };
    for (initial, baseline) in [
        (&large[..cut], None),
        ("ab\u{1F600}c\r\n", None),
        ("recovered", Some(DiskContentHash::hashing("on disk"))),
    ] {
        let session = DocumentSession::new(&main_file(), initial.to_string(), baseline);
        let mut undo: Vec<(usize, usize, String)> = Vec::new();
        let mut history: Vec<(u64, String)> = Vec::new();
        for step in 0..2000 {
            let snapshot = session.snapshot();
            let text = snapshot.text.to_string();
            let units = text.encode_utf16().count();
            history.push((snapshot.revision, text.clone()));
            if next(25) == 0 {
                // A background save of an older revision lands while typing.
                let (revision, written) = history[next(history.len())].clone();
                let document = PersistedDocument::new(written, None);
                if let Ok(after) = session.commit_written_save(&document, revision, None) {
                    check(&after, step);
                }
                continue;
            }
            let mutation = match next(21) {
                0 => DocumentMutation::CommitSave { written_disk_hash: DiskContentHash::hashing(&text) },
                20 => DocumentMutation::ResolveConflict {
                    // Restoring a recovery copy over the disk text we hold.
                    text: format!("{text}?"),
                    disk_baseline_hash: snapshot.disk_baseline_hash,
                },
                1 => DocumentMutation::ReplaceText(format!("{text}!")),
                2 if snapshot.conflict.is_none() => DocumentMutation::RecordExternalChange {
                    observed_disk_hash: Some(DiskContentHash::new(step as u64)),
                },
                3..=9 if !undo.is_empty() => {
                    // Undo the last edit, so the text keeps coming back.
                    let (offset, length, removed) = undo.pop().unwrap();
                    DocumentMutation::ReplaceRange { utf16_offset: offset, utf16_length: length, text: removed }
                }
                _ => {
                    let offset = next(units + 1);
                    let length = next(3).min(units - offset);
                    let inserted = ["x", "", "\u{1F600}", "yz"][next(4)].to_string();
                    let start = text.encode_utf16().take(offset).count();
                    let removed: String = String::from_utf16_lossy(
                        &text.encode_utf16().skip(start).take(length).collect::<Vec<_>>(),
                    );
                    if removed.contains('\u{FFFD}') {
                        continue;
                    }
                    undo.push((offset, inserted.encode_utf16().count(), removed));
                    DocumentMutation::ReplaceRange { utf16_offset: offset, utf16_length: length, text: inserted }
                }
            };
            if matches!(
                mutation,
                DocumentMutation::ReplaceText(_) | DocumentMutation::CommitSave { .. } | DocumentMutation::ResolveConflict { .. }
            ) {
                undo.clear();
            }
            let Ok(after) = session.apply(mutation, snapshot.revision) else { continue };
            check(&after, step);
        }
    }
}

/// Makes a FIFO at `path`.
#[cfg(unix)]
fn fifo(path: &std::path::Path) {
    let status = std::process::Command::new("mkfifo").arg(path).status().unwrap();
    assert!(status.success());
}

/// LX-17: a FIFO or a link to one, standing where the document was, fails
/// load and save at once (no writer ever opens it) and is left in place.
#[cfg(unix)]
#[test]
fn a_fifo_in_the_documents_place_fails_without_waiting() {
    let root = temp_root();
    let pipe = root.join("main.tex");
    fifo(&pipe);
    let link = root.join("link.tex");
    std::os::unix::fs::symlink("main.tex", &link).unwrap();
    for url in [&pipe, &link] {
        let (done, report) = std::sync::mpsc::channel();
        let url = url.clone();
        std::thread::spawn(move || {
            let store = AtomicDocumentStore::new();
            let loaded = store.load(&url, None);
            let saved = store.save("edit", &url, Some(DiskContentHash::hashing("baseline")));
            let _ = done.send((loaded, saved));
        });
        let (loaded, saved) = report
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("a store call waited on a FIFO");
        assert!(matches!(loaded, DocumentLoadOutcome::InterruptedWrite { .. }), "{loaded:?}");
        assert!(matches!(saved, DocumentSaveOutcome::InterruptedWrite { .. }), "{saved:?}");
    }
    use std::os::unix::fs::FileTypeExt;
    assert!(std::fs::symlink_metadata(&pipe).unwrap().file_type().is_fifo());
    assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
    assert!(!entry_names(&root).iter().any(|name| name.contains(".tmp")));
    std::fs::remove_dir_all(&root).unwrap();
}

/// LX-17/LX-26: the shared reader takes a file of exactly `limit` bytes,
/// refuses one byte more, and refuses what is not a regular file.
#[test]
fn read_regular_file_holds_its_limit_and_refuses_directories() {
    let root = temp_root();
    let file = root.join("data");
    for (len, accepted) in [(9, true), (10, true), (11, false)] {
        std::fs::write(&file, vec![b'x'; len]).unwrap();
        assert_eq!(read_regular_file(&file, 10).is_ok(), accepted, "{len} bytes");
    }
    assert!(read_regular_file(&root, 10).is_err());
    std::fs::remove_dir_all(&root).unwrap();
}

/// LX-26: the store writes no document larger than it reads back. At the
/// cap the save lands and loads again; one byte over (here a two-byte
/// character crossing the cap) nothing is written.
#[test]
fn the_store_writes_only_what_it_can_read_back() {
    let root = temp_root();
    let url = root.join("main.tex");
    std::fs::write(&url, "small").unwrap();
    let limit = MAX_DOCUMENT_BYTES as usize;
    let at_cap = "x".repeat(limit);
    let over = format!("{}é", "x".repeat(limit - 1));
    assert_eq!(over.len(), limit + 1);
    let store = AtomicDocumentStore::new();

    let outcome = store.save(&over, &url, Some(DiskContentHash::hashing("small")));
    assert!(matches!(outcome, DocumentSaveOutcome::TooLarge { .. }), "{outcome:?}");
    assert_eq!(std::fs::read(&url).unwrap(), b"small");

    let outcome = store.save(&at_cap, &url, Some(DiskContentHash::hashing("small")));
    assert!(matches!(outcome, DocumentSaveOutcome::Saved(_)), "{outcome:?}");
    assert!(matches!(store.load(&url, None), DocumentLoadOutcome::Loaded(disk) if disk.text.len() == limit));
    std::fs::remove_dir_all(&root).unwrap();
}

/// R6-18: a file rewritten on disk in another encoding (e.g. Latin-1) reports
/// a stale baseline with the raw-byte hash so Keep Mine can replace it.
#[test]
fn non_utf8_disk_rewrite_reports_stale_baseline_and_keep_mine_saves() {
    let root = temp_root();
    let url = root.join("main.tex");
    std::fs::write(&url, "café\n").unwrap();
    let baseline = DiskContentHash::hashing("café\n");
    let store = AtomicDocumentStore::new();

    // External tool rewrites the file as Latin-1.
    let latin1 = b"caf\xe9\n";
    std::fs::write(&url, latin1).unwrap();

    let first = store.save("café and my new paragraph\n", &url, Some(baseline));
    let observed_hash = match first {
        DocumentSaveOutcome::StaleBaseline(conflict) => {
            let observed = conflict
                .observed_disk
                .expect("non-UTF-8 rewrite must still provide an observed disk hash");
            assert_eq!(observed.hash, DiskContentHash::hashing_bytes(latin1));
            observed.hash
        }
        other => panic!("expected StaleBaseline for Latin-1 rewrite, got {other:?}"),
    };

    // Keep Mine retries against the observed raw-byte hash and succeeds.
    let kept = store.save("café and my new paragraph\n", &url, Some(observed_hash));
    assert!(matches!(kept, DocumentSaveOutcome::Saved(_)), "{kept:?}");
    assert_eq!(
        std::fs::read_to_string(&url).unwrap(),
        "café and my new paragraph\n"
    );
    std::fs::remove_dir_all(&root).unwrap();
}

/// R6-57: a writable file inside a read-only directory falls back to an
/// in-place write instead of failing with PermissionFailure.
#[cfg(unix)]
#[test]
fn writable_file_in_readonly_directory_saves_in_place() {
    use std::os::unix::fs::PermissionsExt;
    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    let root = temp_root();
    let dir = root.join("locked");
    std::fs::create_dir(&dir).unwrap();
    let url = dir.join("main.tex");
    std::fs::write(&url, "before\n").unwrap();
    let baseline = DiskContentHash::hashing("before\n");
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o555)).unwrap();

    let store = AtomicDocumentStore::new();
    let outcome = store.save("after\n", &url, Some(baseline));
    assert!(matches!(outcome, DocumentSaveOutcome::Saved(_)), "{outcome:?}");
    assert_eq!(std::fs::read_to_string(&url).unwrap(), "after\n");

    // Stale baseline check still protects against clobbering.
    let stale = store.save("newer\n", &url, Some(baseline));
    assert!(matches!(stale, DocumentSaveOutcome::StaleBaseline(_)), "{stale:?}");
    assert_eq!(std::fs::read_to_string(&url).unwrap(), "after\n");

    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::remove_dir_all(&root).unwrap();
}

/// R6-58, R11W-13: saving a hard-linked file preserves the link so sibling
/// names see the updated bytes.
#[test]
fn saving_preserves_hard_links() {
    let root = temp_root();
    let main = root.join("main.tex");
    let alias = root.join("alias.tex");
    std::fs::write(&main, "one").unwrap();
    std::fs::hard_link(&main, &alias).unwrap();

    let store = AtomicDocumentStore::new();
    let outcome = store.save("two", &main, Some(DiskContentHash::hashing("one")));
    assert!(matches!(outcome, DocumentSaveOutcome::Saved(_)), "{outcome:?}");
    assert_eq!(std::fs::read_to_string(&main).unwrap(), "two");
    assert_eq!(std::fs::read_to_string(&alias).unwrap(), "two");
    std::fs::remove_dir_all(&root).unwrap();
}

/// The in-place write replaces the whole text: a shorter save leaves no tail
/// of the longer one behind.
#[test]
fn saving_shorter_text_over_a_hard_link_leaves_no_old_tail() {
    let root = temp_root();
    let main = root.join("main.tex");
    let alias = root.join("alias.tex");
    std::fs::write(&main, "a much longer first version").unwrap();
    std::fs::hard_link(&main, &alias).unwrap();

    let store = AtomicDocumentStore::new();
    let outcome = store.save("short", &main, Some(DiskContentHash::hashing("a much longer first version")));
    assert!(matches!(outcome, DocumentSaveOutcome::Saved(_)), "{outcome:?}");
    assert_eq!(std::fs::read_to_string(&alias).unwrap(), "short");
    std::fs::remove_dir_all(&root).unwrap();
}

/// R6-59: crash recovery records and reloads buffers whose project root
/// contains non-UTF-8 bytes.
#[cfg(unix)]
#[test]
fn recovery_store_round_trips_non_utf8_project_root() {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;

    let base = temp_root();
    let non_utf8_root = PathBuf::from(OsString::from_vec(b"/tmp/pitex-caf\xe9".to_vec()));
    let session = make_session("saved\n");
    let dirty = session
        .apply(DocumentMutation::ReplaceText("unsaved draft\n".into()), 0)
        .unwrap();
    let buffer = RecoveredBuffer::of(&non_utf8_root, &dirty).expect("dirty snapshot produces copy");

    let mut store = RecoveryStore::open(&base).unwrap();
    store.record(&[buffer.clone()]).expect("non-UTF-8 root must record without error");
    // Drop without close() to simulate a crash.
    drop(store);

    let orphans = Orphans::find(&base, None);
    assert_eq!(orphans.buffers.len(), 1);
    assert_eq!(orphans.buffers[0].root, non_utf8_root);
    assert_eq!(orphans.buffers[0].path, "main.tex");
    assert_eq!(orphans.buffers[0].text, "unsaved draft\n");
    drop(orphans);
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn session_content_hash_follows_every_edit() {
    let session = make_session("abc");
    assert_eq!(session.content_hash(), session.snapshot().content_hash());
    session.apply(DocumentMutation::ReplaceRange { utf16_offset: 1, utf16_length: 1, text: "X".into() }, 0).unwrap();
    assert_eq!(session.content_hash(), session.snapshot().content_hash());
    session.apply(DocumentMutation::ReplaceText("new".into()), 1).unwrap();
    assert_eq!(session.content_hash(), DiskContentHash::hashing("new"));
}

#[cfg(unix)]
#[test]
fn replace_bytes_does_not_write_through_symlink_to_hardlink() {
    let root = temp_root();
    let target = root.join("target.txt");
    let alias = root.join("alias.txt");
    let link = root.join("export.pdf");
    std::fs::write(&target, "original").unwrap();
    std::fs::hard_link(&target, &alias).unwrap();
    std::os::unix::fs::symlink(&target, &link).unwrap();

    AtomicDocumentStore::replace_bytes(b"exported", &link).unwrap();
    let target_after = std::fs::read_to_string(&target).unwrap();
    let alias_after = std::fs::read_to_string(&alias).unwrap();
    let link_after = std::fs::read_to_string(&link).unwrap();
    let still_symlink = std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink();
    let _ = std::fs::remove_dir_all(&root);

    assert_eq!(target_after, "original");
    assert_eq!(alias_after, "original");
    assert_eq!(link_after, "exported");
    assert!(!still_symlink);
}

#[cfg(unix)]
#[test]
fn replace_bytes_does_not_write_through_symlink_in_readonly_parent() {
    use std::os::unix::fs::PermissionsExt;
    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    let root = temp_root();
    let target = root.join("target.txt");
    let ro_dir = root.join("locked");
    std::fs::create_dir(&ro_dir).unwrap();
    let link = ro_dir.join("export.pdf");
    std::fs::write(&target, "original").unwrap();
    std::os::unix::fs::symlink(&target, &link).unwrap();
    std::fs::set_permissions(&ro_dir, std::fs::Permissions::from_mode(0o555)).unwrap();

    let res = AtomicDocumentStore::replace_bytes(b"exported", &link);
    let target_after = std::fs::read_to_string(&target).unwrap();
    let still_symlink = std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink();
    std::fs::set_permissions(&ro_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    let _ = std::fs::remove_dir_all(&root);

    assert!(res.is_err(), "replace_bytes must refuse replacing a symlink in a read-only parent");
    assert_eq!(target_after, "original");
    assert!(still_symlink);
}

#[cfg(target_os = "linux")]
#[test]
fn replace_bytes_does_not_leak_symlink_target_xattr() {
    use std::ffi::CString;
    let root = temp_root();
    let target = root.join("target.txt");
    let link = root.join("export.pdf");
    std::fs::write(&target, "secret").unwrap();
    let c_target = CString::new(target.to_str().unwrap()).unwrap();
    let c_name = CString::new("user.pitex_secret").unwrap();
    let val = b"private";
    let rc = unsafe {
        libc::setxattr(
            c_target.as_ptr(),
            c_name.as_ptr(),
            val.as_ptr().cast(),
            val.len(),
            0,
        )
    };
    if rc != 0 {
        let _ = std::fs::remove_dir_all(&root);
        return;
    }
    std::os::unix::fs::symlink(&target, &link).unwrap();
    AtomicDocumentStore::replace_bytes(b"exported", &link).unwrap();
    let c_link = CString::new(link.to_str().unwrap()).unwrap();
    let mut buf = [0u8; 32];
    let got = unsafe {
        libc::getxattr(
            c_link.as_ptr(),
            c_name.as_ptr(),
            buf.as_mut_ptr().cast(),
            buf.len(),
        )
    };
    let _ = std::fs::remove_dir_all(&root);
    assert!(got < 0, "replace_bytes leaked symlink target xattr ({got} bytes)");
}

#[cfg(unix)]
#[test]
fn save_and_replace_bytes_following_symlink_keep_valid_symlink_intact() {
    let root = temp_root();
    let target = root.join("real.tex");
    let link = root.join("link.tex");
    std::fs::write(&target, "v1").unwrap();
    std::os::unix::fs::symlink(&target, &link).unwrap();

    let saved = AtomicDocumentStore::new().save("v2", &link, Some(DiskContentHash::hashing("v1")));
    assert!(matches!(saved, DocumentSaveOutcome::Saved(_)), "{saved:?}");
    assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "v2");

    AtomicDocumentStore::replace_bytes_following_symlink(b"v3", &link).unwrap();
    assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "v3");
    let _ = std::fs::remove_dir_all(&root);
}

#[cfg(windows)]
#[test]
fn ntfs_dacl_denying_write_is_rejected_without_readonly_attribute() {
    let root = temp_root();
    let file = root.join("readonly_acl.tex");
    std::fs::write(&file, "original").unwrap();
    assert!(!std::fs::metadata(&file).unwrap().permissions().readonly());
    // Deny write data to Everyone while allowing read; DOS read-only bit stays clear.
    access_list::set(&file, "D:P(D;;GW;;;WD)(A;;FR;;;WD)");
    let writable = is_writable(&file);
    let outcome = AtomicDocumentStore::new().save(
        "overwritten",
        &file,
        Some(DiskContentHash::hashing("original")),
    );
    let replace_res = AtomicDocumentStore::replace_bytes(b"overwritten", &file);
    access_list::set(&file, "D:P(A;;FA;;;WD)");
    let content = std::fs::read_to_string(&file).unwrap();
    let _ = std::fs::remove_dir_all(&root);

    assert!(!writable, "is_writable must respect NTFS write-deny DACLs");
    assert!(matches!(outcome, DocumentSaveOutcome::PermissionFailure { .. }), "{outcome:?}");
    assert!(replace_res.is_err());
    assert_eq!(content, "original");
}

#[cfg(windows)]
#[test]
fn named_streams_and_stale_baseline_succeed_with_restrictive_dacl() {
    let root = temp_root();
    let file = root.join("downloaded.tex");
    let zone = root.join("downloaded.tex:Zone.Identifier");
    std::fs::write(&file, "v1").unwrap();
    std::fs::write(&zone, "[ZoneTransfer]\r\nZoneId=3\r\n").unwrap();
    // Grant read/write without DELETE or WRITE_DAC on OWNER RIGHTS; parent has full control.
    access_list::set(&file, "D:P(A;;0x1201bf;;;WD)(A;;0x1201bf;;;OW)");

    let stale = AtomicDocumentStore::new().save(
        "v2",
        &file,
        Some(DiskContentHash::hashing("wrong-baseline")),
    );
    assert!(matches!(stale, DocumentSaveOutcome::StaleBaseline(_)), "{stale:?}");
    assert_eq!(entry_names(&root), ["downloaded.tex"], "stale baseline must not leak temp files");

    let saved = AtomicDocumentStore::new().save(
        "v2",
        &file,
        Some(DiskContentHash::hashing("v1")),
    );
    access_list::set(&file, "D:P(A;;FA;;;WD)");
    assert!(matches!(saved, DocumentSaveOutcome::Saved(_)), "{saved:?}");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "v2");
    assert_eq!(std::fs::read_to_string(&zone).unwrap(), "[ZoneTransfer]\r\nZoneId=3\r\n");
    let _ = std::fs::remove_dir_all(&root);
}

/// R17W-01, R17L-01: a save that fails partway through a hard-linked file puts the old text back.
#[cfg(target_os = "linux")]
#[test]
fn a_save_that_runs_out_of_room_keeps_the_old_text_under_both_names() {
    const NAME: &str = "a_save_that_runs_out_of_room_keeps_the_old_text_under_both_names";
    if std::env::var_os("PITEX_TEST_SMALL_FILES").is_none() {
        // The size limit stays with a child process.
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", NAME, "--nocapture"])
            .env("PITEX_TEST_SMALL_FILES", "1")
            .output()
            .unwrap();
        assert!(child.status.success(), "{}", String::from_utf8_lossy(&child.stderr));
        return;
    }
    let root = temp_root();
    let (paper, alias) = (root.join("main.tex"), root.join("alias.tex"));
    std::fs::write(&paper, "Original text").unwrap();
    std::fs::hard_link(&paper, &alias).unwrap();
    unsafe {
        libc::signal(libc::SIGXFSZ, libc::SIG_IGN);
        let limit = libc::rlimit { rlim_cur: 16, rlim_max: 16 };
        assert_eq!(libc::setrlimit(libc::RLIMIT_FSIZE, &limit), 0);
    }
    let saved = AtomicDocumentStore::new().save("Replacement text with more lines", &paper, Some(DiskContentHash::hashing("Original text")));
    let texts = [&paper, &alias].map(|path| std::fs::read_to_string(path).unwrap());
    std::fs::remove_dir_all(&root).unwrap();
    assert!(matches!(saved, DocumentSaveOutcome::InterruptedWrite { .. }), "{saved:?}");
    assert_eq!(texts, ["Original text", "Original text"]);
}

/// R17W-01: the same where another program's view of the file keeps Windows from shortening it.
#[cfg(windows)]
#[test]
fn a_save_that_cannot_shorten_a_mapped_file_keeps_the_old_text() {
    use std::{ffi::c_void, os::windows::io::AsRawHandle, ptr::null};
    #[link(name = "kernel32")]
    extern "system" {
        fn CreateFileMappingW(file: *mut c_void, security: *const c_void, protect: u32, high: u32, low: u32, name: *const u16) -> *mut c_void;
        fn MapViewOfFile(mapping: *mut c_void, access: u32, high: u32, low: u32, bytes: usize) -> *mut c_void;
        fn UnmapViewOfFile(view: *mut c_void) -> i32;
        fn CloseHandle(handle: *mut c_void) -> i32;
    }
    let root = temp_root();
    let (paper, alias) = (root.join("main.tex"), root.join("alias.tex"));
    std::fs::write(&paper, "Original text").unwrap();
    std::fs::hard_link(&paper, &alias).unwrap();
    let file = std::fs::File::open(&alias).unwrap();
    // PAGE_READONLY, FILE_MAP_READ
    let mapping = unsafe { CreateFileMappingW(file.as_raw_handle().cast(), null(), 2, 0, 0, null()) };
    let view = unsafe { MapViewOfFile(mapping, 4, 0, 0, 0) };
    assert!(!mapping.is_null() && !view.is_null());
    let saved = AtomicDocumentStore::new().save("Short", &paper, Some(DiskContentHash::hashing("Original text")));
    unsafe {
        UnmapViewOfFile(view);
        CloseHandle(mapping);
    }
    drop(file);
    let texts = [&paper, &alias].map(|path| std::fs::read_to_string(path).unwrap());
    std::fs::remove_dir_all(&root).unwrap();
    assert!(matches!(saved, DocumentSaveOutcome::InterruptedWrite { .. }), "{saved:?}");
    assert_eq!(texts, ["Original text", "Original text"]);
}
