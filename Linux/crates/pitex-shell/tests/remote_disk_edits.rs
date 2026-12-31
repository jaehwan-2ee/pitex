//! On an SSH project, Replace all and TODO edits rewrite closed files in the
//! local mirror. Nothing marks those files unsaved, so they must reach the
//! device on their own, without taking other unsaved mirror changes along.
//!
//! The "device" is a local folder reached through a fake `ssh` that runs the
//! remote command with `/bin/sh`, like the GTK remote workspace test.

#![cfg(unix)]

use pitex_shell::model::{DocumentTodoItem, Rewrite, TodoLineEdit, WorkspaceMessage, WorkspaceModel};
use pitex_shell::remote::{RemoteStatus, RemoteWorkspace, SharedGate};
use pitex_shell::workspace_ops::{self, ConflictChoice};
use project_core::search::SearchOptions;
use remote_core::{RemoteMirror, RemoteProject, RemoteSync, SshClient, SshConnection};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;
use std::time::Duration;

struct Fixture {
    base: PathBuf,
    device: PathBuf,
    model: WorkspaceModel,
    rx: Receiver<WorkspaceMessage>,
}

/// Writes a program from a child process: a write descriptor of this process
/// can leak into another test's fork, and the program is then "busy".
fn write_executable(path: &Path, body: &str) {
    use std::io::Write;
    let mut child = std::process::Command::new("/bin/sh")
        .args(["-c", "cat > \"$1\" && chmod 700 \"$1\"", "sh"])
        .arg(path)
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(body.as_bytes()).unwrap();
    assert!(child.wait().unwrap().success(), "could not write {}", path.display());
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.base);
    }
}

impl Fixture {
    fn new(tag: &str, files: &[(&str, &str)]) -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let base = std::env::temp_dir().join(format!("pitex-remote-edits-{tag}-{}-{nanos}", std::process::id()));
        let device = base.join("device");
        std::fs::create_dir_all(&device).unwrap();
        for (name, text) in files {
            write(&device.join(name), text);
        }
        // The device's Trash stays inside the fixture.
        let fake_ssh = base.join("fake-ssh");
        write_executable(
            &fake_ssh,
            &format!(
                "#!/bin/sh\nexport HOME={0}\nexport XDG_DATA_HOME={0}/xdg\necho call >> {0}/ssh-calls\nwhile [ $# -gt 1 ]; do shift; done\nexec /bin/sh -c \"$1\"\n",
                SshClient::quote(base.to_str().unwrap())
            ),
        );
        let connection = SshConnection::new("lab", "unused.test", None, None, None);
        let mirror = RemoteMirror::prepare(
            RemoteProject::new(connection.clone(), device.to_str().unwrap()),
            &base.join("mirrors"),
        )
        .unwrap();
        let mut client = SshClient::new(connection);
        client.ssh_executable = fake_ssh;
        client.control_directory = None;
        RemoteSync::install(mirror.clone(), client, Some(Arc::new(SharedGate))).pull().unwrap();

        let root = mirror.root();
        let mut model = WorkspaceModel::new();
        model.project_url = Some(root.clone());
        model.project_files = files.iter().map(|(name, _)| root.join(name)).collect();
        let mut remote = RemoteWorkspace::new(mirror);
        remote.status = RemoteStatus::Synced;
        model.remote = Some(remote);
        let (tx, rx) = channel();
        model.set_event_sink(tx);
        Fixture { base, device, model, rx }
    }

    fn mirror(&self, name: &str) -> PathBuf {
        self.model.project_url.as_ref().unwrap().join(name)
    }

    fn device(&self, name: &str) -> String {
        std::fs::read_to_string(self.device.join(name)).unwrap()
    }

    fn sync(&self) -> Arc<RemoteSync> {
        self.model.remote.as_ref().unwrap().sync.clone()
    }

    fn root(&self) -> PathBuf {
        self.model.project_url.clone().unwrap()
    }

    /// Lands the upload result the way the GTK dispatch does.
    fn wait_for_upload(&mut self) {
        loop {
            match self.rx.recv_timeout(Duration::from_secs(20)) {
                Ok(WorkspaceMessage::RemotePushFinished { root, result }) => {
                    assert_eq!(result, Ok(Vec::new()), "upload failed");
                    self.model.apply_remote_push(&root, result);
                    return;
                }
                Ok(_) => continue,
                Err(_) => panic!("the edit was never uploaded to the device"),
            }
        }
    }
}

/// None of these tests reaches a file only the mirror holds.
fn no_local_trash(urls: &[PathBuf]) -> Result<(), String> {
    panic!("unexpected local Trash: {urls:?}")
}

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn todo(url: &Path, line: usize, text: &str) -> DocumentTodoItem {
    DocumentTodoItem { file: "notes.tex".into(), url: url.to_path_buf(), line, text: text.into(), done: false }
}

#[test]
fn replace_all_uploads_closed_files_to_the_device() {
    let mut fx = Fixture::new("replace", &[("chapter.tex", "old word\n"), ("main.tex", "\\input{chapter}\n")]);
    // Persisted to the mirror (as before an agent turn) but never saved:
    // only an explicit Save uploads it.
    std::fs::write(fx.mirror("main.tex"), "local draft\n").unwrap();
    let files = vec![(fx.mirror("chapter.tex"), document_session_core::DiskContentHash::hashing("old word\n"))];
    let options = SearchOptions { query: "old".into(), ..Default::default() };
    let done = fx.model.replace_in_project(&files, &options, "new", None).unwrap();
    assert_eq!(done.files, 1);
    fx.wait_for_upload();
    assert_eq!(fx.device("chapter.tex"), "new word\n");
    assert_eq!(fx.device("main.tex"), "\\input{chapter}\n");
    assert!(matches!(fx.model.remote.as_ref().unwrap().status, RemoteStatus::Synced));
}

#[test]
fn todo_edits_upload_to_the_device() {
    let mut fx = Fixture::new("todo", &[("notes.tex", "a\n% TODO: task\n"), ("main.tex", "body\n")]);
    let notes = fx.mirror("notes.tex");
    fx.model.edit_todo(&todo(&notes, 2, "task"), TodoLineEdit::ToggleDone);
    fx.wait_for_upload();
    assert_eq!(fx.device("notes.tex"), "a\n% DONE: task\n");

    fx.model.pinned_build_target = Some(fx.mirror("main.tex"));
    fx.model.append_todo_to_target();
    fx.wait_for_upload();
    assert_eq!(fx.device("main.tex"), "body\n% TODO: \n");
}

/// The worker path Replace all and Rename Label take on an SSH project:
/// closed files are rewritten off the main thread, a file opened after the
/// confirmation that has unsaved edits by then is skipped, and only what
/// was written reaches the device.
#[test]
fn a_worker_rewrite_uploads_what_it_wrote_and_skips_a_file_opened_since() {
    let mut fx = Fixture::new(
        "worker",
        &[("chapter.tex", "old word\n"), ("notes.tex", "old note\n"), ("main.tex", "\\input{chapter}\n")],
    );
    std::fs::write(fx.mirror("main.tex"), "local draft\n").unwrap();
    // Opened and typed into after Replace all was confirmed.
    let notes = project_core::ProjectFile {
        document_id: tex_domain::StableDocumentID::new("notes").unwrap(),
        path: tex_domain::NormalizedRelativePath::new("notes.tex").unwrap(),
    };
    let session = fx.model.registry.open(&fx.root(), &notes, "old note\n".into(), None).unwrap();
    let revision = session.snapshot().revision;
    session
        .apply(document_session_core::DocumentMutation::ReplaceText("old note, typed\n".into()), revision)
        .unwrap();
    let (root, registry) = (fx.root(), fx.model.registry.clone());
    let files = vec![fx.mirror("chapter.tex"), fx.mirror("notes.tex")];
    let results = std::thread::spawn(move || {
        files
            .iter()
            .map(|url| {
                WorkspaceModel::rewrite_closed_file(&root, url, &registry, |disk| {
                    Rewrite::Write(disk.replace("old", "new"), 1)
                })
            })
            .collect::<Vec<_>>()
    })
    .join()
    .unwrap();
    assert_eq!(results[0].files, 1);
    assert_eq!(results[1].skipped, vec![fx.mirror("notes.tex")]);
    assert_eq!(std::fs::read_to_string(fx.mirror("notes.tex")).unwrap(), "old note\n");
    fx.model.record_disk_writes(&[fx.mirror("chapter.tex")]);
    fx.wait_for_upload();
    assert_eq!(fx.device("chapter.tex"), "new word\n");
    assert_eq!(fx.device("notes.tex"), "old note\n");
    assert_eq!(fx.device("main.tex"), "\\input{chapter}\n");
}

#[test]
fn rename_label_uploads_the_rewritten_files_to_the_device() {
    let mut fx = Fixture::new("rename", &[("chapter.tex", "\\label{sec:a}\n"), ("main.tex", "See \\ref{sec:a}.\n")]);
    let done = fx.model.rename_label("sec:a", "sec:b", None).unwrap();
    assert_eq!(done.files, 2);
    fx.wait_for_upload();
    assert_eq!(fx.device("chapter.tex"), "\\label{sec:b}\n");
    assert_eq!(fx.device("main.tex"), "See \\ref{sec:b}.\n");
}

#[test]
fn imported_bibliography_entries_upload_to_the_device() {
    let mut fx = Fixture::new("bib", &[("refs.bib", "@book{a,\n}\n"), ("main.tex", "body\n")]);
    let refs = fx.mirror("refs.bib");
    assert_eq!(fx.model.append_bibliography(&refs, &["@book{b,\n}".to_string()]), Ok(false));
    fx.wait_for_upload();
    assert!(fx.device("refs.bib").contains("@book{b,"), "{}", fx.device("refs.bib"));
    // A file the import creates reaches the device too.
    let created = fx.mirror("new.bib");
    assert_eq!(fx.model.append_bibliography(&created, &["@book{c,\n}".to_string()]), Ok(true));
    fx.wait_for_upload();
    assert!(fx.device("new.bib").contains("@book{c,"), "{}", fx.device("new.bib"));
}

/// LW-25: a drop or a paste uploads what it imported, and only that: a
/// pending mirror draft waits for an explicit Save.
#[test]
fn importing_files_uploads_only_what_the_import_created() {
    let fx = Fixture::new("import", &[("main.tex", "original\n")]);
    write(&fx.mirror("main.tex"), "pending mirror draft\n");
    let external = fx.base.join("external");
    write(&external.join("chapter.tex"), "my chapter\n");
    write(&external.join("figs/a.png"), "a");
    write(&external.join("figs/deep/b.png"), "b");
    let root = fx.root();
    let ops = workspace_ops::plan_copy_in(
        &[external.join("chapter.tex"), external.join("figs")],
        &root,
        &root,
    )
    .unwrap();
    let ((created, error), pushed) =
        workspace_ops::execute_remote_copy_in(&fx.sync(), &root, &ops, ConflictChoice::Skip, &no_local_trash);
    assert_eq!(error, None);
    assert_eq!(created, vec![root.join("chapter.tex"), root.join("figs")]);
    assert_eq!(pushed, Some(Ok(Vec::new())));
    assert_eq!(fx.device("chapter.tex"), "my chapter\n");
    assert_eq!(fx.device("figs/a.png"), "a");
    assert_eq!(fx.device("figs/deep/b.png"), "b");
    assert_eq!(fx.device("main.tex"), "original\n");

    // A pasted image lands beside a namesake under its own name.
    write(&external.join("paste/a.png"), "pasted");
    let ops =
        workspace_ops::plan_copy_in(&[external.join("paste/a.png")], &root.join("figs"), &root)
            .unwrap();
    let ((created, error), _) =
        workspace_ops::execute_remote_copy_in(&fx.sync(), &root, &ops, ConflictChoice::KeepBoth, &no_local_trash);
    assert_eq!((created, error), (vec![root.join("figs/a (1).png")], None));
    assert_eq!(fx.device("figs/a (1).png"), "pasted");
    assert_eq!(fx.device("figs/a.png"), "a");
    assert_eq!(fx.device("main.tex"), "original\n");
}

/// LW-26: a file the device gained since the last pull is not overwritten
/// by an import of the same name, and the conflict reaches the window.
#[test]
fn an_import_that_collides_on_the_device_reports_the_conflict() {
    let mut fx = Fixture::new("import-conflict", &[("main.tex", "body\n")]);
    write(&fx.device.join("chapter.tex"), "their chapter\n");
    let external = fx.base.join("external");
    write(&external.join("chapter.tex"), "my chapter\n");
    let root = fx.root();
    let ops = workspace_ops::plan_copy_in(&[external.join("chapter.tex")], &root, &root).unwrap();
    assert!(!ops[0].conflict, "the mirror has no chapter.tex yet");
    let ((created, error), pushed) =
        workspace_ops::execute_remote_copy_in(&fx.sync(), &root, &ops, ConflictChoice::Skip, &no_local_trash);
    assert_eq!((created, error), (vec![root.join("chapter.tex")], None));
    let pushed = pushed.expect("the import was uploaded");
    assert_eq!(pushed, Ok(vec!["chapter.tex".to_string()]));
    let mirror_dir = fx.sync().mirror.directory.clone();
    fx.model.apply_remote_push(&mirror_dir, pushed);
    let shown = fx.model.remote.as_ref().unwrap().conflicts.clone();
    assert_eq!(shown.keys().collect::<Vec<_>>(), ["chapter.tex"]);
    assert_eq!(fx.device("chapter.tex"), "their chapter\n");
    assert_eq!(
        std::fs::read_to_string(fx.mirror("chapter.tex")).unwrap(),
        "my chapter\n"
    );
    // Keep Mine settles it; the next upload of that file then replaces theirs.
    assert_eq!(
        fx.sync().accept_local_conflict("chapter.tex", shown.get("chapter.tex").cloned()).unwrap(),
        Vec::<String>::new()
    );
    assert_eq!(fx.device("chapter.tex"), "their chapter\n");
    fx.sync().push_paths(&["chapter.tex".to_string()]).unwrap();
    assert_eq!(fx.device("chapter.tex"), "my chapter\n");
}

/// "Keep mine" in the window decides on the conflict its banner shows, also
/// when the engine has seen a newer text on the device since.
#[test]
fn keep_mine_settles_only_what_the_banner_showed() {
    let mut fx = Fixture::new("keep-mine", &[("main.tex", "base\n")]);
    let directory = fx.sync().mirror.directory.clone();
    write(&fx.mirror("main.tex"), "mine\n");
    write(&fx.device.join("main.tex"), "theirs\n");
    let pulled = fx.sync().pull().map_err(|e| e.to_string());
    fx.model.apply_remote_pull(&directory, pulled);

    write(&fx.device.join("main.tex"), "theirs, written later\n");
    let pulled = fx.sync().pull().map_err(|e| e.to_string());
    let keep_mine = |fx: &mut Fixture| {
        fx.model.resolve_remote_conflict("main.tex".into(), true);
        loop {
            match fx.rx.recv_timeout(Duration::from_secs(20)).unwrap() {
                WorkspaceMessage::RemoteResolveFinished { root, keep_local, result } => {
                    fx.model.apply_remote_resolve(&root, keep_local, result);
                    return fx.model.remote.as_ref().unwrap().conflicts.keys().cloned().collect::<Vec<_>>();
                }
                _ => continue,
            }
        }
    };
    // Clicked before the result of the second pull reached the window.
    assert_eq!(keep_mine(&mut fx), ["main.tex"]);
    fx.model.apply_remote_pull(&directory, pulled);
    assert_eq!(fx.sync().push().unwrap().conflicts, ["main.tex"]);
    assert_eq!(fx.device("main.tex"), "theirs, written later\n");

    assert!(keep_mine(&mut fx).is_empty());
    assert_eq!(fx.device("main.tex"), "theirs, written later\n", "only Save uploads");
    assert_eq!(fx.sync().push().unwrap().uploaded, ["main.tex"]);
    assert_eq!(fx.device("main.tex"), "mine\n");
}

/// LW-23 and LW-24 on an SSH project: Replace acts on the collision the
/// prompt showed, and never on a folder holding the item being moved.
#[test]
fn a_remote_move_replaces_only_what_the_prompt_showed() {
    let fx = Fixture::new(
        "remote-move",
        &[
            ("src/first.tex", "my first\n"),
            ("src/second.tex", "my second\n"),
            ("dst/first.tex", "their first\n"),
            ("docs/docs/draft.tex", "draft\n"),
            ("docs/sibling.tex", "sibling\n"),
        ],
    );
    let root = fx.root();
    let ops = workspace_ops::plan_move(
        &[fx.mirror("src/first.tex"), fx.mirror("src/second.tex")],
        &fx.mirror("dst"),
        &root,
    )
    .unwrap();
    assert!(ops[0].conflict && !ops[1].conflict);
    // A collaborator's second.tex arrives (device and mirror) while the prompt waits.
    write(&fx.device.join("dst/second.tex"), "their late second\n");
    write(&fx.mirror("dst/second.tex"), "their late second\n");
    let (moved, error) =
        workspace_ops::execute_remote_move(&fx.sync(), &root, &ops, ConflictChoice::Replace, &no_local_trash);
    assert_eq!(
        moved,
        vec![(fx.mirror("src/first.tex"), fx.mirror("dst/first.tex"))]
    );
    assert!(error.is_some());
    assert_eq!(fx.device("dst/first.tex"), "my first\n");
    assert_eq!(fx.device("dst/second.tex"), "their late second\n");
    assert_eq!(fx.device("src/second.tex"), "my second\n");

    let ops = workspace_ops::plan_move(&[fx.mirror("docs/docs")], &root, &root).unwrap();
    let (moved, error) =
        workspace_ops::execute_remote_move(&fx.sync(), &root, &ops, ConflictChoice::Replace, &no_local_trash);
    assert!(moved.is_empty() && error.is_some(), "{moved:?} {error:?}");
    assert_eq!(fx.device("docs/docs/draft.tex"), "draft\n");
    assert_eq!(fx.device("docs/sibling.tex"), "sibling\n");
    // The device-side refusal holds on its own too.
    assert!(fx.sync().move_entry("docs/docs", "docs", Some(&no_local_trash)).is_err());
    assert_eq!(fx.device("docs/docs/draft.tex"), "draft\n");
}

/// Opens `url` in the model the way the window does, with `draft` typed.
fn open_with_draft(model: &mut WorkspaceModel, url: &Path, draft: Option<&str>) {
    let (tx, rx) = channel();
    model.activate_document(url.to_path_buf(), tx);
    match rx.recv_timeout(Duration::from_secs(10)).unwrap() {
        WorkspaceMessage::ActivateFinished { generation, root, result } => {
            assert!(model.finish_activate(generation, root, result).is_some());
        }
        other => panic!("{other:?}"),
    }
    if let Some(draft) = draft {
        let session = model.registered_sessions.last().unwrap().clone();
        let revision = session.snapshot().revision;
        session
            .apply(document_session_core::DocumentMutation::ReplaceText(draft.into()), revision)
            .unwrap();
    }
}

fn drafts(model: &WorkspaceModel) -> Vec<(String, String)> {
    let mut drafts: Vec<(String, String)> = model
        .registered_sessions
        .iter()
        .map(|s| (s.path().raw_value().to_string(), s.snapshot().text.to_string()))
        .collect();
    drafts.sort();
    drafts
}

/// LX-03: typing into the Replace target while the move runs keeps both
/// drafts: the destination's under its name, the moved one under its old
/// name, never one path registered twice.
#[test]
fn editing_a_move_destination_during_the_move_keeps_both_drafts() {
    let mut fx = Fixture::new("move-dest-edit", &[("src/p.tex", "orig A\n"), ("dst/p.tex", "orig B\n")]);
    let root = fx.root();
    let (src, dst) = (fx.mirror("src/p.tex"), fx.mirror("dst/p.tex"));
    open_with_draft(&mut fx.model, &src, Some("draft A\n"));
    open_with_draft(&mut fx.model, &dst, None);
    let ops = workspace_ops::plan_move(std::slice::from_ref(&src), &fx.mirror("dst"), &root).unwrap();
    assert!(ops[0].conflict);
    let agreed = fx.model.open_revisions_under(std::slice::from_ref(&dst));
    // Typed into the destination after Replace was confirmed.
    let target = fx.model.registered_sessions.last().unwrap().clone();
    target
        .apply(
            document_session_core::DocumentMutation::ReplaceText("new draft B\n".into()),
            target.snapshot().revision,
        )
        .unwrap();
    let (moved, error) = workspace_ops::execute_remote_move(&fx.sync(), &root, &ops, ConflictChoice::Replace, &no_local_trash);
    assert_eq!((moved.clone(), error), (vec![(src.clone(), dst.clone())], None));
    // The GTK completion order.
    fx.model.close_documents_under(std::slice::from_ref(&dst), &agreed);
    fx.model.adopt_moved_paths(&moved);
    assert_eq!(
        drafts(&fx.model),
        [
            ("dst/p.tex".to_string(), "new draft B\n".to_string()),
            ("src/p.tex".to_string(), "draft A\n".to_string()),
        ]
    );
    let mut open = fx.model.open_documents.clone();
    open.sort();
    assert_eq!(open, vec![dst, src]);
}

/// A sparse file of `len` bytes.
fn sized(path: &Path, len: u64) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::File::create(path).unwrap().set_len(len).unwrap();
}

fn device_len(fx: &Fixture, name: &str) -> Option<u64> {
    std::fs::metadata(fx.device.join(name)).ok().map(|m| m.len())
}

/// LX-10: a file an SSH project cannot sync (50 MB or more) is refused
/// before anything is displaced or copied, to a free name and over an
/// existing one; one byte under the limit is copied and uploaded.
#[test]
fn a_file_too_large_to_sync_never_displaces_the_remote_file() {
    let limit = remote_core::RemoteSyncRules::MAXIMUM_FILE_SIZE;
    let fx = Fixture::new("too-large", &[("main.tex", "body\n"), ("taken.pdf", "old poster")]);
    let root = fx.root();
    let external = fx.base.join("external");
    for (len, ok) in [(limit - 1, true), (limit, false), (limit + 1, false)] {
        for target in ["fresh.pdf", "taken.pdf"] {
            let source = external.join(len.to_string()).join(target);
            sized(&source, len);
            let ops = workspace_ops::plan_copy_in(std::slice::from_ref(&source), &root, &root).unwrap();
            assert_eq!(ops[0].conflict, target == "taken.pdf");
            let ((created, error), pushed) =
                workspace_ops::execute_remote_copy_in(&fx.sync(), &root, &ops, ConflictChoice::Replace, &no_local_trash);
            if ok {
                assert_eq!((created, error), (vec![root.join(target)], None), "{len} {target}");
                assert!(pushed.unwrap().is_ok());
                assert_eq!(device_len(&fx, target), Some(len));
                assert_eq!(std::fs::metadata(fx.mirror(target)).unwrap().len(), len);
                // Back to the starting state for the next size.
                fx.sync().trash_entry(target, &no_local_trash).unwrap();
                if target == "taken.pdf" {
                    write(&fx.device.join("taken.pdf"), "old poster");
                    fx.sync().pull().unwrap();
                }
            } else {
                assert!(created.is_empty() && error.is_some() && pushed.is_none(), "{len} {target}");
                assert!(!fx.mirror("fresh.pdf").exists());
                assert_eq!(device_len(&fx, "fresh.pdf"), None);
                assert_eq!(fx.device("taken.pdf"), "old poster");
                assert_eq!(std::fs::read_to_string(fx.mirror("taken.pdf")).unwrap(), "old poster");
            }
        }
    }
    // A requested upload that cannot happen is an error, never success.
    sized(&fx.mirror("big.pdf"), limit);
    let refused = fx.sync().push_paths(&["big.pdf".to_string()]);
    assert!(refused.is_err(), "{refused:?}");
}

/// LX-10: names an SSH project never syncs (`.DS_Store`, `.git/…`,
/// `node_modules/…`) are skipped by an import, even one too large to
/// upload, and the rest of the folder still copies and uploads cleanly.
#[test]
fn an_import_skips_names_the_project_never_syncs() {
    let limit = remote_core::RemoteSyncRules::MAXIMUM_FILE_SIZE;
    let fx = Fixture::new("excluded", &[("main.tex", "body\n")]);
    let root = fx.root();
    let external = fx.base.join("external");
    write(&external.join("paper/a.tex"), "a\n");
    write(&external.join("paper/.DS_Store"), "finder");
    write(&external.join("paper/.git/HEAD"), "ref: refs/heads/main\n");
    sized(
        &external.join("paper/.git/objects/pack/big.pack"),
        limit + 1,
    );
    write(&external.join("paper/node_modules/x/index.js"), "x");
    let ops = workspace_ops::plan_copy_in(&[external.join("paper")], &root, &root).unwrap();
    let ((created, error), pushed) =
        workspace_ops::execute_remote_copy_in(&fx.sync(), &root, &ops, ConflictChoice::Skip, &no_local_trash);
    assert_eq!((created, error), (vec![root.join("paper")], None));
    assert_eq!(pushed, Some(Ok(Vec::new())));
    assert_eq!(fx.device("paper/a.tex"), "a\n");
    for skipped in [".DS_Store", ".git", "node_modules"] {
        assert!(!fx.device.join("paper").join(skipped).exists(), "{skipped}");
    }
    // Asked directly, an excluded name is skipped, not reported as failed.
    write(&fx.mirror(".DS_Store"), "finder");
    assert!(fx
        .sync()
        .push_paths(&[".DS_Store".to_string(), "paper/.git/HEAD".to_string()])
        .is_ok());
}

/// LX-11: Replace compares the device's destination with the version the
/// prompt listed. A collaborator's save on the device only (the mirror
/// still old) is never displaced, by a move or by a copy.
#[test]
fn a_device_only_edit_is_never_displaced_by_replace() {
    let fx = Fixture::new(
        "device-only",
        &[("src/p.tex", "orig A\n"), ("dst/p.tex", "orig B\n"), ("copy/p.tex", "orig C\n")],
    );
    let root = fx.root();
    let move_ops = workspace_ops::plan_move(&[fx.mirror("src/p.tex")], &fx.mirror("dst"), &root).unwrap();
    let external = fx.base.join("external");
    write(&external.join("p.tex"), "copy\n");
    let copy_ops = workspace_ops::plan_copy_in(&[external.join("p.tex")], &fx.mirror("copy"), &root).unwrap();
    assert!(move_ops[0].conflict && copy_ops[0].conflict);
    write(&fx.device.join("dst/p.tex"), "collaborator update\n");
    write(&fx.device.join("copy/p.tex"), "collaborator copy update\n");

    let (moved, error) = workspace_ops::execute_remote_move(&fx.sync(), &root, &move_ops, ConflictChoice::Replace, &no_local_trash);
    assert!(moved.is_empty() && error.is_some(), "{moved:?} {error:?}");
    assert_eq!(fx.device("dst/p.tex"), "collaborator update\n");
    assert_eq!(fx.device("src/p.tex"), "orig A\n");

    let ((created, error), pushed) =
        workspace_ops::execute_remote_copy_in(&fx.sync(), &root, &copy_ops, ConflictChoice::Replace, &no_local_trash);
    assert!(created.is_empty() && error.is_some() && pushed.is_none(), "{created:?} {error:?}");
    assert_eq!(fx.device("copy/p.tex"), "collaborator copy update\n");
    assert_eq!(std::fs::read_to_string(fx.mirror("copy/p.tex")).unwrap(), "orig C\n");

    // Unchanged on the device, Replace goes ahead.
    write(&fx.device.join("dst/p.tex"), "orig B\n");
    let (moved, error) = workspace_ops::execute_remote_move(&fx.sync(), &root, &move_ops, ConflictChoice::Replace, &no_local_trash);
    assert_eq!((moved.len(), error), (1, None));
    assert_eq!(fx.device("dst/p.tex"), "orig A\n");
}

/// LX-11 for a folder target: a file a collaborator added inside it on the
/// device, which the mirror never recorded, keeps the folder out of the
/// Trash; so does an unrecorded target that is now a link. An unchanged
/// folder is still replaced.
#[test]
fn a_device_only_file_in_a_replaced_folder_is_never_displaced() {
    let fx = Fixture::new(
        "device-only-folder",
        &[
            ("src/fig/a.tex", "mine\n"),
            ("dst/fig/a.tex", "theirs\n"),
            ("other/fig/a.tex", "o\n"),
        ],
    );
    let root = fx.root();
    let ops = workspace_ops::plan_move(&[fx.mirror("src/fig")], &fx.mirror("dst"), &root).unwrap();
    assert!(ops[0].conflict);
    write(&fx.device.join("dst/fig/new.tex"), "collaborator file\n");

    let (moved, error) =
        workspace_ops::execute_remote_move(&fx.sync(), &root, &ops, ConflictChoice::Replace, &no_local_trash);
    assert!(moved.is_empty() && error.is_some(), "{moved:?} {error:?}");
    assert!(fx.sync().trash_replaced_entry("dst/fig", &no_local_trash).is_err());
    assert_eq!(fx.device("dst/fig/new.tex"), "collaborator file\n");
    assert_eq!(fx.device("dst/fig/a.tex"), "theirs\n");
    assert_eq!(fx.device("src/fig/a.tex"), "mine\n");

    // An unrecorded target the device now holds as a link.
    std::os::unix::fs::symlink(fx.device.join("other"), fx.device.join("linked")).unwrap();
    assert!(fx.sync().trash_replaced_entry("linked", &no_local_trash).is_err());
    assert!(fx.device.join("linked").exists());

    // Gone again, the recorded folder is replaced as shown.
    std::fs::remove_file(fx.device.join("dst/fig/new.tex")).unwrap();
    let (moved, error) =
        workspace_ops::execute_remote_move(&fx.sync(), &root, &ops, ConflictChoice::Replace, &no_local_trash);
    assert_eq!((moved.len(), error), (1, None));
    assert_eq!(fx.device("dst/fig/a.tex"), "mine\n");
    assert!(fx.sync().trash_replaced_entry("other/fig", &no_local_trash).is_ok());
}

/// LX-28 on an SSH project: an import that leaves a linked folder out says
/// so, and uploads what it did copy.
#[test]
fn a_remote_import_that_leaves_a_linked_folder_out_reports_it() {
    let fx = Fixture::new("linked-folder", &[("main.tex", "body\n")]);
    let root = fx.root();
    let external = fx.base.join("external");
    write(&external.join("real/a.png"), "a");
    write(&external.join("photos/cover.png"), "cover");
    std::os::unix::fs::symlink(external.join("real"), external.join("photos/pictures")).unwrap();
    let ops = workspace_ops::plan_copy_in(&[external.join("photos")], &root, &root).unwrap();
    let ((created, error), pushed) =
        workspace_ops::execute_remote_copy_in(&fx.sync(), &root, &ops, ConflictChoice::Skip, &no_local_trash);
    assert_eq!(created, vec![root.join("photos")]);
    assert!(error.is_some_and(|e| e.to_string().contains("pictures")));
    assert_eq!(pushed, Some(Ok(Vec::new())));
    assert_eq!(fx.device("photos/cover.png"), "cover");
    assert!(!fx.device.join("photos/pictures").exists());
}

/// LX-27 on an SSH project: when the device's Trash refuses the target,
/// the moved source goes back and the target keeps its bytes.
#[test]
fn a_refused_device_trash_leaves_both_sides_of_a_remote_move() {
    let fx = Fixture::new("trash-refused", &[("src/p.tex", "mine\n"), ("dst/p.tex", "theirs\n")]);
    let root = fx.root();
    let ops = workspace_ops::plan_move(&[fx.mirror("src/p.tex")], &fx.mirror("dst"), &root).unwrap();
    // Every Trash tool on the device fails from now on.
    let stubs = fx.base.join("stubs");
    std::fs::create_dir_all(&stubs).unwrap();
    for tool in ["gio", "trash-put"] {
        std::fs::write(stubs.join(tool), "#!/bin/sh\nexit 1\n").unwrap();
        std::fs::set_permissions(stubs.join(tool), std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
    }
    let fake_ssh = fx.base.join("fake-ssh");
    let script = std::fs::read_to_string(&fake_ssh).unwrap();
    let script = script.replacen("\n", &format!("\nexport PATH={}:$PATH\n", stubs.display()), 1);
    std::fs::write(&fake_ssh, script).unwrap();

    let (moved, error) = workspace_ops::execute_remote_move(&fx.sync(), &root, &ops, ConflictChoice::Replace, &no_local_trash);
    assert!(moved.is_empty() && error.is_some(), "{moved:?} {error:?}");
    assert_eq!(fx.device("src/p.tex"), "mine\n");
    assert_eq!(fx.device("dst/p.tex"), "theirs\n");
    let leftovers: Vec<_> = std::fs::read_dir(fx.device.join("dst"))
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with(".pitex-incoming-"))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
}

/// Save As in an SSH project uploads the new file and nothing else: the
/// original keeps its text here and on the device, and its tab its edits.
#[test]
fn save_as_uploads_only_the_new_file() {
    let mut fx = Fixture::new("save-as", &[("main.tex", "original\n")]);
    let main = fx.mirror("main.tex");
    open_with_draft(&mut fx.model, &main, Some("second version\n"));
    let session = fx.model.registered_sessions[0].clone();
    fx.model.document_snapshot = Some(session.snapshot());
    let (tx, _activation) = channel();
    let copy = fx.mirror("main-v2.tex");
    assert_eq!(fx.model.save_as(copy, tx), None);
    fx.model.push_remote();
    fx.wait_for_upload();
    assert_eq!(fx.device("main-v2.tex"), "second version\n");
    assert_eq!(fx.device("main.tex"), "original\n");
    assert_eq!(std::fs::read_to_string(&main).unwrap(), "original\n");
    assert_eq!(session.snapshot().text, "second version\n");
    assert_eq!(session.snapshot().save_state, document_session_core::DocumentSaveState::Dirty);
}

/// Save As under the document's own name is a Save: the device gets it too.
#[test]
fn save_as_under_its_own_name_uploads_the_file() {
    let mut fx = Fixture::new("save-as-same", &[("main.tex", "original\n")]);
    let main = fx.mirror("main.tex");
    open_with_draft(&mut fx.model, &main, Some("second version\n"));
    fx.model.document_snapshot = Some(fx.model.registered_sessions[0].snapshot());
    let (tx, _activation) = channel();
    assert_eq!(fx.model.save_as(main, tx), None);
    fx.model.push_remote();
    fx.wait_for_upload();
    assert_eq!(fx.device("main.tex"), "second version\n");
}

/// Runs a remote Save and lands its result the way the GTK dispatch does.
fn save(fx: &mut Fixture) -> Result<Vec<String>, String> {
    fx.model.save_remote_sources(None)?;
    loop {
        match fx.rx.recv_timeout(Duration::from_secs(20)) {
            Ok(WorkspaceMessage::RemoteSaveFinished { root, result }) => {
                fx.model.apply_remote_push(&root, result.clone());
                return result;
            }
            Ok(_) => continue,
            Err(_) => panic!("the Save never finished"),
        }
    }
}

fn type_draft(model: &WorkspaceModel, path: &str, draft: &str) {
    let session = model.registered_sessions.iter().find(|s| s.path().raw_value() == path).unwrap();
    let revision = session.snapshot().revision;
    session.apply(document_session_core::DocumentMutation::ReplaceText(draft.into()), revision).unwrap();
}

/// Save checks on the device only what it wrote or uploaded: another open
/// tab whose file changed there, or became a link there, does not fail it.
/// An edit that did not reach the device still does.
#[test]
fn save_checks_only_what_it_wrote_on_the_device() {
    let mut fx = Fixture::new("save-verify", &[("main.tex", "main v1\n"), ("refs.bib", "@book{a}\n")]);
    let (main, refs) = (fx.mirror("main.tex"), fx.mirror("refs.bib"));
    open_with_draft(&mut fx.model, &refs, None);
    open_with_draft(&mut fx.model, &main, Some("main v2\n"));
    write(&fx.device.join("refs.bib"), "@book{a}\n@book{coauthor}\n");
    assert_eq!(save(&mut fx), Ok(Vec::new()));
    assert_eq!(fx.device("main.tex"), "main v2\n");

    std::fs::remove_file(fx.device.join("refs.bib")).unwrap();
    write(&fx.base.join("shared.bib"), "@book{a}\n");
    std::os::unix::fs::symlink(fx.base.join("shared.bib"), fx.device.join("refs.bib")).unwrap();
    type_draft(&fx.model, "main.tex", "main v3\n");
    assert_eq!(save(&mut fx), Ok(Vec::new()));
    assert_eq!(fx.device("main.tex"), "main v3\n");

    type_draft(&fx.model, "refs.bib", "@book{a}\n@book{mine}\n");
    let error = save(&mut fx).unwrap_err();
    assert!(error.contains("refs.bib"), "{error}");
    assert_eq!(std::fs::read_to_string(&refs).unwrap(), "@book{a}\n@book{mine}\n");
    assert_eq!(fx.device("refs.bib"), "@book{a}\n");
}

/// A dropped folder reaches the device whole: its empty folders too, and
/// an empty folder dropped on its own.
#[test]
fn an_imported_empty_folder_is_made_on_the_device() {
    let fx = Fixture::new("import-empty", &[("main.tex", "main\n")]);
    let external = fx.base.join("external");
    write(&external.join("template/main.tex"), "template\n");
    std::fs::create_dir_all(external.join("template/figures")).unwrap();
    std::fs::create_dir_all(external.join("scratch")).unwrap();
    let root = fx.root();
    let ops = workspace_ops::plan_copy_in(&[external.join("template"), external.join("scratch")], &root, &root).unwrap();
    let ((created, error), pushed) =
        workspace_ops::execute_remote_copy_in(&fx.sync(), &root, &ops, ConflictChoice::Skip, &no_local_trash);
    assert_eq!(error, None);
    assert_eq!(created, vec![root.join("template"), root.join("scratch")]);
    assert_eq!(pushed, Some(Ok(Vec::new())));
    assert_eq!(fx.device("template/main.tex"), "template\n");
    assert!(fx.device.join("template/figures").is_dir());
    assert!(fx.device.join("scratch").is_dir());
}

/// The upload makes the folders of the files it sends: a dropped tree of
/// many folders does not cost a request for each.
#[test]
fn an_imported_tree_is_sent_in_a_few_requests() {
    let fx = Fixture::new("import-tree", &[("main.tex", "main\n")]);
    let data = fx.base.join("external/data");
    for i in 0..30 {
        write(&data.join(format!("run{i}/seed/log.txt")), "x\n");
    }
    let calls = || std::fs::read_to_string(fx.base.join("ssh-calls")).unwrap().lines().count();
    let root = fx.root();
    let ops = workspace_ops::plan_copy_in(&[data], &root, &root).unwrap();
    let before = calls();
    let ((_, error), pushed) =
        workspace_ops::execute_remote_copy_in(&fx.sync(), &root, &ops, ConflictChoice::Skip, &no_local_trash);
    assert_eq!((error, pushed), (None, Some(Ok(Vec::new()))));
    assert_eq!(fx.device("data/run29/seed/log.txt"), "x\n");
    assert!(calls() - before < 10, "{} requests", calls() - before);
}
