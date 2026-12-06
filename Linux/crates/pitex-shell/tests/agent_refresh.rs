//! After an agent turn or a pull, open files adopt what is on disk and new
//! project files join the list. The refresh skips files whose stamp has not
//! moved, so a same-size rewrite inside one timestamp tick must still land.

use pitex_shell::model::{WorkspaceMessage, WorkspaceModel};
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver};
use std::time::Duration;

struct Project {
    root: PathBuf,
    model: WorkspaceModel,
    rx: Receiver<WorkspaceMessage>,
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// `main.tex` is open; the model reports through a channel like the app.
fn project(tag: &str) -> (Project, PathBuf) {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let root = std::env::temp_dir().join(format!("pitex-agent-refresh-{tag}-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let main = root.join("main.tex");
    std::fs::write(&main, "version 0\n").unwrap();
    let mut model = WorkspaceModel::new();
    model.project_url = Some(root.clone());
    model.project_files = vec![main.clone()];
    let (tx, rx) = channel();
    model.activate_document(main.clone(), tx.clone());
    match rx.recv_timeout(Duration::from_secs(10)).unwrap() {
        WorkspaceMessage::ActivateFinished { generation, root, result } => {
            assert!(model.finish_activate(generation, root, result).is_some());
        }
        other => panic!("expected ActivateFinished, got {other:?}"),
    }
    model.set_event_sink(tx);
    (Project { root, model, rx }, main)
}

fn open_text(model: &WorkspaceModel) -> String {
    model.registered_sessions[0].snapshot().text.to_string()
}

#[test]
fn same_size_rewrites_in_one_tick_are_adopted() {
    let (mut p, main) = project("tick");
    for version in 1..=5 {
        std::fs::write(&main, format!("version {version}\n")).unwrap();
        p.model.refresh_after_agent_activity(false);
        assert_eq!(open_text(&p.model), format!("version {version}\n"));
    }
}

#[test]
fn a_settled_file_still_adopts_a_replace_that_keeps_size_and_mtime() {
    let (mut p, main) = project("settled");
    // Settle the file past the racy window (its change time included) so
    // its stamp is cached.
    let old = std::time::SystemTime::now() - Duration::from_secs(60);
    std::fs::write(&main, "version 1\n").unwrap();
    std::fs::File::options().write(true).open(&main).unwrap().set_modified(old).unwrap();
    std::thread::sleep(Duration::from_millis(2100));
    p.model.refresh_after_agent_activity(false);
    assert_eq!(open_text(&p.model), "version 1\n");
    p.model.refresh_after_agent_activity(false);
    // Like a pull: new bytes of the same size, the old mtime, renamed in.
    let incoming = p.root.join(".incoming");
    std::fs::write(&incoming, "version 2\n").unwrap();
    std::fs::File::options().write(true).open(&incoming).unwrap().set_modified(old).unwrap();
    std::fs::rename(&incoming, &main).unwrap();
    p.model.refresh_after_agent_activity(false);
    assert_eq!(open_text(&p.model), "version 2\n");
}

#[test]
fn files_an_agent_creates_join_the_project_after_the_walk() {
    let (mut p, _) = project("new");
    let created = p.root.join("chapters/new.tex");
    std::fs::create_dir_all(created.parent().unwrap()).unwrap();
    std::fs::write(&created, "\\section{New}\n").unwrap();
    p.model.refresh_after_agent_activity(false);
    let revision = p.model.files_revision;
    loop {
        match p.rx.recv_timeout(Duration::from_secs(10)).expect("the walk reported back") {
            WorkspaceMessage::AgentFilesScanned { root, scan } => {
                assert!(p.model.apply_agent_files_scan(&root, scan.unwrap()));
                break;
            }
            _ => continue,
        }
    }
    assert!(p.model.project_files.iter().any(|f| f.ends_with("chapters/new.tex")));
    assert!(p.model.files_revision > revision);
}

#[test]
fn a_late_walk_does_not_bring_back_a_file_that_is_gone() {
    let (mut p, _) = project("late");
    let gone = p.root.join("renamed-away.tex");
    let scan = WorkspaceModel::discover_tex_files(&p.root, &p.root, true).unwrap();
    let mut files = scan.files;
    files.push(gone.clone());
    let stale = pitex_shell::model::ProjectFileScan { files, directories: scan.directories, limited: false };
    p.model.apply_agent_files_scan(&p.root.clone(), stale);
    assert!(!p.model.project_files.contains(&gone));
}
