//! LX-01..03: a moved session takes its new path only when no other session
//! holds it, and keeps its old registration until then.

use document_session_core::*;
use project_core::ProjectFile;
use std::path::PathBuf;
use tex_domain::{NormalizedRelativePath, StableDocumentID};

fn temp_root(tag: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir =
        std::env::temp_dir().join(format!("pitex-rekey-{tag}-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn file(path: &str) -> ProjectFile {
    ProjectFile {
        document_id: StableDocumentID::new(path.replace(".tex", "")).unwrap(),
        path: NormalizedRelativePath::new(path).unwrap(),
    }
}

fn edited(
    registry: &DocumentSessionRegistry,
    root: &std::path::Path,
    path: &str,
    draft: &str,
) -> DocumentSession {
    let session = registry
        .open(root, &file(path), "disk".into(), None)
        .unwrap();
    let revision = session.snapshot().revision;
    session
        .apply(DocumentMutation::ReplaceText(draft.to_string()), revision)
        .unwrap();
    session
}

#[test]
fn a_moved_session_never_takes_a_path_another_session_holds() {
    let root = temp_root("occupied");
    let registry = DocumentSessionRegistry::new();
    let a = edited(&registry, &root, "a.tex", "DRAFT-A");
    let b = edited(&registry, &root, "b.tex", "DRAFT-B");

    let refused = registry.rekey(&root, Some(&a), &file("b.tex"), "DRAFT-A".into(), None);
    assert!(matches!(
        refused,
        Err(DocumentSessionRegistryError::PathOccupied { .. })
    ));
    // Both drafts stay registered under their own names.
    let held_a = registry
        .session(&root, &file("a.tex").path)
        .unwrap()
        .unwrap();
    let held_b = registry
        .session(&root, &file("b.tex").path)
        .unwrap()
        .unwrap();
    assert!(held_a.same_session(&a) && held_b.same_session(&b));
    assert_eq!(held_a.snapshot().text, "DRAFT-A");
    assert_eq!(held_b.snapshot().text, "DRAFT-B");

    // A document with no session yet is refused too: it would share B's tab.
    assert!(registry
        .rekey(&root, None, &file("b.tex"), "disk".into(), None)
        .is_err());

    // A free path takes the draft and releases the old one.
    let moved = registry
        .rekey(&root, Some(&a), &file("c.tex"), "DRAFT-A".into(), None)
        .unwrap();
    assert_eq!(moved.snapshot().text, "DRAFT-A");
    assert!(registry
        .session(&root, &file("a.tex").path)
        .unwrap()
        .is_none());
    assert!(registry
        .session(&root, &file("c.tex").path)
        .unwrap()
        .unwrap()
        .same_session(&moved));
    assert_eq!(registry.count(), 2);
    let _ = std::fs::remove_dir_all(&root);
}
