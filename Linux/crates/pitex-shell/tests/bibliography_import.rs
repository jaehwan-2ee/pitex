//! Reference import target and append (GAP-04): entries go to the first
//! .bib the root links, else a new `references.bib` beside the root; an
//! open .bib with unsaved edits takes them in its session, never on disk.

use document_session_core::DocumentMutation;
use pitex_shell::model::{TexLibrary, WorkspaceMessage, WorkspaceModel};
use std::path::{Path, PathBuf};
use std::sync::mpsc::channel;
use std::time::Duration;

struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn activate(model: &mut WorkspaceModel, url: &Path) {
    let (tx, rx) = channel();
    model.activate_document(url.to_path_buf(), tx);
    match rx.recv_timeout(Duration::from_secs(10)).expect("activation reported back") {
        WorkspaceMessage::ActivateFinished { generation, root, result } => {
            assert!(model.finish_activate(generation, root, result).is_some());
        }
        other => panic!("expected ActivateFinished, got {other:?}"),
    }
}

/// A project whose `main.tex` (the active document) has `preamble`, with
/// the given `(name, text)` files beside it.
fn project(tag: &str, preamble: &str, files: &[(&str, &str)]) -> (WorkspaceModel, TempDir) {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let dir = std::env::temp_dir().join(format!("pitex-bibimport-{tag}-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let dir = std::fs::canonicalize(&dir).unwrap();
    let main = dir.join("main.tex");
    std::fs::write(&main, format!("\\documentclass{{article}}\n{preamble}\n\\begin{{document}}\n\\end{{document}}\n")).unwrap();
    let mut paths = vec![main.clone()];
    for (name, text) in files {
        std::fs::create_dir_all(dir.join(name).parent().unwrap()).unwrap();
        std::fs::write(dir.join(name), text).unwrap();
        paths.push(dir.join(name));
    }
    let mut model = WorkspaceModel::new();
    model.project_url = Some(dir.clone());
    model.project_files = paths;
    activate(&mut model, &main);
    (model, TempDir(dir))
}

fn entries() -> Vec<String> {
    vec!["@misc{new,\n  title = {New}\n}".to_string()]
}

#[test]
fn imports_go_to_the_first_linked_bib_on_disk() {
    let (mut model, dir) = project(
        "linked",
        "\\addbibresource{zotero.bib}\n\\addbibresource{local.bib}\n\\addbibresource{missing.bib}",
        &[("zotero.bib", "@book{z, title = {Z}}"), ("local.bib", ""), ("other.bib", "")],
    );
    let target = model.bibliography_import_target(|_, _| TexLibrary::Missing).unwrap();
    assert_eq!(target, (dir.0.join("local.bib"), true), "the first linked .bib by path that exists");
    assert_eq!(model.append_bibliography(&dir.0.join("zotero.bib"), &entries()), Ok(false));
    assert_eq!(
        std::fs::read_to_string(dir.0.join("zotero.bib")).unwrap(),
        "@book{z, title = {Z}}\n\n@misc{new,\n  title = {New}\n}\n"
    );
}

#[test]
fn without_a_linked_bib_references_bib_is_created_beside_the_root() {
    let (mut model, dir) = project("created", "", &[]);
    let (target, declared) = model.bibliography_import_target(|_, _| TexLibrary::Missing).unwrap();
    assert_eq!((&target, declared), (&dir.0.join("references.bib"), false));
    assert_eq!(model.append_bibliography(&target, &entries()), Ok(true));
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "@misc{new,\n  title = {New}\n}\n");
    assert!(model.project_files.contains(&target), "the new .bib joins the project");
    assert_eq!(model.append_bibliography(&target, &entries()), Ok(false), "appending again creates nothing");
}

#[test]
fn an_open_bib_with_unsaved_edits_takes_the_entries_in_its_session() {
    let (mut model, dir) = project("dirty", "\\bibliography{refs}", &[("refs.bib", "@book{a, title = {A}}\n")]);
    let bib = dir.0.join("refs.bib");
    let main = dir.0.join("main.tex");
    activate(&mut model, &bib);
    let session = model.registered_sessions.iter().find(|s| s.path().raw_value() == "refs.bib").unwrap().clone();
    let revision = session.snapshot().revision;
    session.apply(DocumentMutation::ReplaceText("@book{draft, title = {D}}\n".into()), revision).unwrap();
    activate(&mut model, &main);

    assert_eq!(model.bibliography_import_target(|_, _| TexLibrary::Missing), Some((bib.clone(), true)));
    assert_eq!(model.background_text(&bib), "@book{draft, title = {D}}\n");
    assert_eq!(model.append_bibliography(&bib, &entries()), Ok(false));
    assert_eq!(session.snapshot().text, "@book{draft, title = {D}}\n\n@misc{new,\n  title = {New}\n}\n");
    assert_eq!(std::fs::read_to_string(&bib).unwrap(), "@book{a, title = {A}}\n", "the unsaved file was written");
}

#[test]
fn linked_bibs_are_ordered_by_path_string() {
    let (mut model, dir) = project(
        "order",
        "\\addbibresource{a/x.bib}\n\\addbibresource{a.bib}",
        &[("a/x.bib", ""), ("a.bib", "")],
    );
    assert_eq!(model.bibliography_import_target(|_, _| TexLibrary::Missing), Some((dir.0.join("a.bib"), true)));
}

#[test]
fn a_declared_bib_that_does_not_exist_yet_is_created_where_the_build_looks() {
    let (mut model, dir) = project("declared", "\\bibliography{refs,more}", &[]);
    let (target, declared) = model.bibliography_import_target(|_, _| TexLibrary::Missing).unwrap();
    assert_eq!((&target, declared), (&dir.0.join("refs.bib"), true));
    assert_eq!(model.append_bibliography(&target, &entries()), Ok(true));
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "@misc{new,\n  title = {New}\n}\n");

    let (mut model, dir) = project("declared-input", "\\input{preamble}", &[("preamble.tex", "\\addbibresource{zotero.bib}\n")]);
    assert_eq!(model.bibliography_import_target(|_, _| TexLibrary::Missing), Some((dir.0.join("zotero.bib"), true)));

    let (mut model, dir) = project("declared-dotted", "\\bibliography{refs.2024}", &[]);
    assert_eq!(model.bibliography_import_target(|_, _| TexLibrary::Missing), Some((dir.0.join("refs.2024.bib"), true)));
}

/// `\\jobname.bib` is a macro, and a library TeX finds on BIBINPUTS must not
/// be hidden by a new file of that name beside main.
#[test]
fn a_declared_bib_outside_the_project_is_never_created_beside_main() {
    let (mut model, dir) = project("jobname", "\\bibliography{\\jobname}", &[]);
    assert_eq!(model.bibliography_import_target(|_, _| TexLibrary::Missing), Some((dir.0.join("references.bib"), false)));

    let (mut model, dir) = project("texmf", "\\bibliography{library}", &[("texmf/library.bib", "@book{a, title = {A}}\n")]);
    let shared = dir.0.join("texmf/library.bib");
    let target = model.bibliography_import_target(|from, name| {
        assert_eq!((from, name), (dir.0.as_path(), "library.bib"));
        TexLibrary::Own(shared.clone())
    });
    assert_eq!(target, Some((shared.clone(), true)));

    let (mut model, dir) = project("found", "\\bibliography{refs}", &[("refs.bib", "")]);
    let target = model.bibliography_import_target(|_, _| panic!("a .bib in the project needs no search"));
    assert_eq!(target, Some((dir.0.join("refs.bib"), true)));

    // TeX Live ships a sample.bib: a copy beside main would hide it, and it is not ours to write.
    let (mut model, dir) = project("shipped", "\\bibliography{sample}", &[]);
    assert_eq!(model.bibliography_import_target(|_, _| TexLibrary::Shipped), Some((dir.0.join("references.bib"), false)));

    let (mut model, dir) = project("lazy", "\\bibliography{absent,refs}", &[("refs.bib", "")]);
    let target = model.bibliography_import_target(|_, _| panic!("a linked .bib wins without a search"));
    assert_eq!(target, Some((dir.0.join("refs.bib"), true)));
}

/// The link resolves to `lib/library.bib`; its open tab with unsaved edits
/// must take the entries, not the file on disk.
#[cfg(unix)]
#[test]
fn a_symlinked_bib_open_with_unsaved_edits_takes_the_entries_in_its_session() {
    let (mut model, dir) = project("symlink", "\\bibliography{refs}", &[("lib/library.bib", "@book{a, title = {A}}\n")]);
    let link = dir.0.join("refs.bib");
    std::os::unix::fs::symlink("lib/library.bib", &link).unwrap();
    model.project_files.push(link.clone());
    let main = dir.0.join("main.tex");
    activate(&mut model, &link);
    let session = model.registered_sessions.iter().find(|s| s.path().raw_value() != "main.tex").unwrap().clone();
    let revision = session.snapshot().revision;
    session.apply(DocumentMutation::ReplaceText("@book{draft, title = {D}}\n".into()), revision).unwrap();
    activate(&mut model, &main);

    let (target, _) = model.bibliography_import_target(|_, _| TexLibrary::Missing).unwrap();
    assert_eq!(model.append_bibliography(&target, &entries()), Ok(false));
    assert_eq!(session.snapshot().text, "@book{draft, title = {D}}\n\n@misc{new,\n  title = {New}\n}\n");
    assert_eq!(std::fs::read_to_string(&link).unwrap(), "@book{a, title = {A}}\n", "the unsaved file was written");
}
