//! Check with ChkTeX end to end through the model: a fake `chktex` on PATH
//! lints the unsaved buffer, its issues join the Issues pane list under the
//! document's project path, they hold only for the text they checked
//! (LX-25), and closing the project drops them.
#![cfg(unix)]

use document_session_core::DocumentMutation;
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
    let project = standardize(root.join("project"));
    let document = standardize(document);
    let other = project.join("b.tex");
    std::fs::write(&other, "other\n").unwrap();
    model.project_url = Some(project.clone());
    model.project_files = vec![document.clone(), other.clone()];
    activate(&mut model, &other);
    activate(&mut model, &document);
    let text = "\\documentclass{article}\nunsaved line\n";
    edit(&mut model, text);
    let lint = |model: &mut WorkspaceModel| {
        let (tx, rx) = channel();
        model.lint_active_document(model.document_snapshot.as_ref().unwrap().text.to_string(), tx);
        match rx.recv_timeout(Duration::from_secs(20)) {
            Ok(WorkspaceMessage::LintFinished { root, generation, result }) => (root, generation, result),
            other => panic!("lint reported back, got {other:?}"),
        }
    };
    let (project_root, generation, result) = lint(&mut model);
    // Stale generation is ignored.
    assert_eq!(model.finish_lint(project_root.clone(), generation.wrapping_sub(1), Ok(vec![])), Ok(false));
    assert_eq!(model.finish_lint(project_root, generation, result), Ok(true));

    let issue = model.issues().last().expect("a lint issue").clone();
    assert_eq!(issue.message, "ChkTeX 9: unsaved line");
    assert_eq!((issue.file.as_deref(), issue.line, issue.column), (Some("chapters/a.tex"), Some(2), Some(2)));
    assert_eq!(issue.severity, build_core::BuildIssueSeverity::Error);
    assert!(model.bottom_panel_visible && model.console_section == ConsoleSection::Issues);

    // LX-25: a line inserted above retires the shown lines...
    assert!(!model.retire_stale_checker_issues(), "nothing changed yet");
    edit(&mut model, &format!("NEW\n{text}"));
    assert!(model.retire_stale_checker_issues());
    assert_eq!(model.issues().count(), 0);
    // ...and a reply for text edited while the check ran is dropped.
    let (project_root, generation, result) = lint(&mut model);
    edit(&mut model, &format!("NEW\nNEWER\n{text}"));
    assert_eq!(model.finish_lint(project_root, generation, result), Ok(false));
    assert_eq!(model.issues().count(), 0);
    // Switching tabs leaves the checked text as it was: the reply holds.
    let (project_root, generation, result) = lint(&mut model);
    activate(&mut model, &other);
    assert_eq!(model.finish_lint(project_root, generation, result), Ok(true));
    assert!(!model.retire_stale_checker_issues());
    assert_eq!(model.issues().count(), 1);
    activate(&mut model, &document);

    // The grammar check follows the same rule; its reply is stood in for.
    let grammar_issue = || build_core::BuildIssueRecord { line: Some(1), ..issue.clone() };
    let grammar = |model: &mut WorkspaceModel| {
        let (tx, rx) = channel();
        let text = model.document_snapshot.as_ref().unwrap().text.to_string();
        model.check_grammar_active_document(text, "http://127.0.0.1:9".into(), "en-US".into(), tx);
        match rx.recv_timeout(Duration::from_secs(30)) {
            Ok(WorkspaceMessage::GrammarFinished { root, generation, .. }) => (root, generation),
            other => panic!("grammar reported back, got {other:?}"),
        }
    };
    let (project_root, generation) = grammar(&mut model);
    edit(&mut model, &format!("NEW\n{text}"));
    assert_eq!(model.finish_grammar(project_root, generation, Ok(vec![grammar_issue()])), Ok(false));
    assert!(model.grammar_issues.is_empty());
    let (project_root, generation) = grammar(&mut model);
    assert_eq!(model.finish_grammar(project_root, generation, Ok(vec![grammar_issue()])), Ok(true));
    assert_eq!(model.grammar_issues.len(), 1);
    edit(&mut model, text);
    assert!(model.retire_stale_checker_issues());
    assert!(model.grammar_issues.is_empty() && model.lint_issues.is_empty());

    model.close();
    assert_eq!(model.issues().count(), 0);
    let _ = std::fs::remove_dir_all(&root);
}

fn activate(model: &mut WorkspaceModel, url: &std::path::Path) {
    let (tx, rx) = channel();
    model.activate_document(url.to_path_buf(), tx);
    match rx.recv_timeout(Duration::from_secs(10)) {
        Ok(WorkspaceMessage::ActivateFinished { generation, root, result }) => {
            assert!(model.finish_activate(generation, root, result).is_some_and(|r| r.is_ok()));
        }
        other => panic!("expected ActivateFinished, got {other:?}"),
    }
}

/// Replaces the active session's text, as typing does.
fn edit(model: &mut WorkspaceModel, text: &str) {
    let path = model.document_snapshot.as_ref().unwrap().path.clone();
    let session = model.registered_sessions.iter().find(|s| s.path() == &path).unwrap().clone();
    let revision = session.snapshot().revision;
    model.document_snapshot = Some(session.apply(DocumentMutation::ReplaceText(text.into()), revision).unwrap());
}
