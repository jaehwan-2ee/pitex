//! Cost of `refresh_after_agent_activity` (every agent turn and every SSH
//! pull) on a 2,000-file project with five large open files. Run with
//! `cargo test --release --test agent_refresh_perf -- --ignored --nocapture`.

use pitex_shell::model::{WorkspaceMessage, WorkspaceModel};
use std::path::PathBuf;
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

#[test]
#[ignore = "timing; run in release"]
fn agent_refresh_on_a_large_project() {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let root = std::env::temp_dir().join(format!("pitex-agent-refresh-{}-{nanos}", std::process::id()));
    let body = "\\section{S}\nSome text with \\cite{key} and $x^2$.\n".repeat(40);
    let mut files = Vec::new();
    for dir in 0..100 {
        for file in 0..20 {
            let path = root.join(format!("part{dir}/sec{file}.tex"));
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, &body).unwrap();
            files.push(path);
        }
    }
    let large = "Lorem ipsum dolor sit amet, \\emph{consectetur} adipiscing elit.\n".repeat(30_000);
    let mut open: Vec<PathBuf> = Vec::new();
    for i in 0..5 {
        let path = root.join(format!("open{i}.tex"));
        std::fs::write(&path, &large).unwrap();
        open.push(path.clone());
        files.push(path);
    }
    let main = root.join("main.tex");
    std::fs::write(&main, "\\documentclass{article}\n\\begin{document}\n\\input{open0}\n\\end{document}\n").unwrap();
    files.push(main.clone());

    let mut model = WorkspaceModel::new();
    model.project_url = Some(root.clone());
    model.project_files = files;
    for url in &open {
        let (tx, rx) = channel();
        model.activate_document(url.clone(), tx);
        match rx.recv_timeout(Duration::from_secs(10)).unwrap() {
            WorkspaceMessage::ActivateFinished { generation, root, result } => {
                assert!(model.finish_activate(generation, root, result).is_some());
            }
            other => panic!("expected ActivateFinished, got {other:?}"),
        }
    }
    assert_eq!(model.registered_sessions.len(), 5);
    // Like the app: results come back through the event sink, and the open
    // files were last written a while ago.
    let (tx, _rx) = channel();
    model.set_event_sink(tx);
    let old = std::time::SystemTime::now() - Duration::from_secs(60);
    for url in &open {
        std::fs::File::options().write(true).open(url).unwrap().set_modified(old).unwrap();
    }
    // Their change time settles too (the refresh trusts stamps over 2 s old).
    std::thread::sleep(Duration::from_millis(2100));
    model.refresh_after_agent_activity(true);

    let mut runs: Vec<Duration> = (0..9)
        .map(|_| {
            let started = Instant::now();
            model.refresh_after_agent_activity(true);
            started.elapsed()
        })
        .collect();
    runs.sort();
    let walk: Vec<Duration> = (0..9)
        .map(|_| {
            let started = Instant::now();
            WorkspaceModel::discover_tex_files(&root, &root, true).unwrap();
            started.elapsed()
        })
        .collect();
    let mut structure: Vec<Duration> = (0..9)
        .map(|_| {
            let started = Instant::now();
            model.refresh_structure();
            started.elapsed()
        })
        .collect();
    structure.sort();
    eprintln!("refresh_structure alone: median {:?}", structure[4]);
    let mut walk = walk;
    walk.sort();
    eprintln!(
        "refresh_after_agent_activity: median {:?} min {:?} max {:?}; discovery walk alone: median {:?}",
        runs[4], runs[0], runs[8], walk[4]
    );
    let _ = std::fs::remove_dir_all(&root);
}
