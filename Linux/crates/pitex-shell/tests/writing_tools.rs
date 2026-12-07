//! Check with ChkTeX end to end through the model: a fake `chktex` on PATH
//! lints the unsaved buffer, its issues join the Issues pane list under the
//! document's project path, and closing the project drops them.
#![cfg(unix)]

use pitex_shell::model::{standardize, ConsoleSection, WorkspaceMessage, WorkspaceModel};
use std::io::Write;
use std::sync::mpsc::channel;
use std::time::Duration;

#[test]
fn lint_issues_reach_the_issues_pane_until_close() {
    let root = std::env::temp_dir().join(format!("pitex-lint-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let bin = root.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::create_dir_all(root.join("project/chapters")).unwrap();
    let document = root.join("project/chapters/a.tex");
    std::fs::write(&document, "on disk\n").unwrap();
    // Written from a child process so no write descriptor leaks into a fork (ETXTBSY).
    let mut child = std::process::Command::new("/bin/sh")
        .args(["-c", "cat > \"$1\" && chmod 755 \"$1\"", "sh"])
        .arg(bin.join("chktex"))
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"#!/bin/sh\nPATH=/usr/bin:/bin\nprintf '2:3:Error:9:%s\\n' \"$(sed -n 2p \"$5\")\"; exit 3\n")
        .unwrap();
    assert!(child.wait().unwrap().success());
    // The only test in this binary, so the process PATH is ours to set.
    std::env::set_var("PATH", &bin);

    let mut model = WorkspaceModel::new();
    model.project_url = Some(standardize(root.join("project")));
    model.active_document_url = Some(standardize(document));
    let (tx, rx) = channel();
    model.lint_active_document("\\documentclass{article}\nunsaved line\n".into(), tx);
    let Ok(WorkspaceMessage::LintFinished { root: project, generation, result }) = rx.recv_timeout(Duration::from_secs(20)) else {
        panic!("lint reported back");
    };
    // Stale generation is ignored.
    assert_eq!(model.finish_lint(project.clone(), generation.wrapping_sub(1), Ok(vec![])), Ok(false));
    assert_eq!(model.finish_lint(project, generation, result), Ok(true));

    let issue = model.issues().last().expect("a lint issue").clone();
    assert_eq!(issue.message, "ChkTeX 9: unsaved line");
    assert_eq!((issue.file.as_deref(), issue.line, issue.column), (Some("chapters/a.tex"), Some(2), Some(2)));
    assert_eq!(issue.severity, build_core::BuildIssueSeverity::Error);
    assert!(model.bottom_panel_visible && model.console_section == ConsoleSection::Issues);

    model.close();
    assert_eq!(model.issues().count(), 0);
    let _ = std::fs::remove_dir_all(&root);
}
