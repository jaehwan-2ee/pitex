//! On an SSH project, Replace all and TODO edits rewrite closed files in the
//! local mirror. Nothing marks those files unsaved, so they must reach the
//! device on their own, without taking other unsaved mirror changes along.
//!
//! The "device" is a local folder reached through a fake `ssh` that runs the
//! remote command with `/bin/sh`, like the GTK remote workspace test.

#![cfg(unix)]

use pitex_shell::model::{DocumentTodoItem, TodoLineEdit, WorkspaceMessage, WorkspaceModel};
use pitex_shell::remote::{RemoteStatus, RemoteWorkspace, SharedGate};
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
            std::fs::write(device.join(name), text).unwrap();
        }
        let fake_ssh = base.join("fake-ssh");
        std::fs::write(&fake_ssh, "#!/bin/sh\nwhile [ $# -gt 1 ]; do shift; done\nexec /bin/sh -c \"$1\"\n").unwrap();
        std::fs::set_permissions(&fake_ssh, std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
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
