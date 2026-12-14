//! Coverage for the TODOs pane data path: `parse_todos` collects
//! `% TODO:`/`% DONE:` comments (trailing comments included) and the
//! disk-path edit helpers rewrite exactly the comment line — guarded by
//! the same session-clean rules as the Swift `editTodoOnDisk`.

use document_session_core::DocumentMutation;
use pitex_shell::model::{
    DocumentTodoItem, TodoEditOutcome, TodoLineEdit, WorkspaceMessage, WorkspaceModel,
};
use std::path::{Path, PathBuf};
use std::time::Duration;

fn temp_dir(tag: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "pitex-todos-{tag}-{}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// The file's TODO rows as the pane shows them right now.
fn rows(file: &Path) -> Vec<DocumentTodoItem> {
    let text = std::fs::read_to_string(file).unwrap();
    WorkspaceModel::parse_todos(&text, file, file.parent())
}

/// A model whose project is `file`'s folder, with no open session.
fn model_for(file: &Path) -> WorkspaceModel {
    let mut model = WorkspaceModel::new();
    model.project_url = Some(file.parent().unwrap().to_path_buf());
    model.project_files = vec![file.to_path_buf()];
    model
}

/// Shows `url` in the editor, as a click on its tab does.
fn activate(model: &mut WorkspaceModel, url: &Path) {
    let (tx, rx) = std::sync::mpsc::channel();
    model.activate_document(url.to_path_buf(), tx);
    match rx
        .recv_timeout(Duration::from_secs(10))
        .expect("activation reported back")
    {
        WorkspaceMessage::ActivateFinished {
            generation,
            root,
            result,
        } => {
            assert!(model
                .finish_activate(generation, root, result)
                .is_some_and(|r| r.is_ok()));
        }
        other => panic!("expected ActivateFinished, got {other:?}"),
    }
}

fn todo(file: &PathBuf, line: usize, text: &str, done: bool) -> DocumentTodoItem {
    DocumentTodoItem {
        file: "main.tex".into(),
        url: file.clone(),
        line,
        text: text.into(),
        done,
    }
}

#[test]
fn parse_todos_collects_pending_done_and_trailing_comments() {
    let text = "\\section{A}\n% TODO: first\nlet x % TODO:   spaced  \n% DONE: finished\n%% not a todo\n% TODO-ish: no colon match\n% TODO:\n";
    let items = WorkspaceModel::parse_todos(
        text,
        &PathBuf::from("/p/main.tex"),
        Some(std::path::Path::new("/p")),
    );
    assert_eq!(items.len(), 4, "{items:?}");
    assert_eq!(items[0].line, 2);
    assert_eq!(items[0].text, "first");
    assert!(!items[0].done);
    assert_eq!(items[1].line, 3);
    // Leading whitespace after the marker is stripped; trailing is kept,
    // matching the Swift `drop(while:)` parse.
    assert_eq!(items[1].text, "spaced  ");
    assert!(!items[1].done);
    assert_eq!(items[2].line, 4);
    assert_eq!(items[2].text, "finished");
    assert!(items[2].done);
    // An empty body stays an item — the pane can still navigate to it.
    assert_eq!(items[3].line, 7);
    assert_eq!(items[3].text, "");
}

#[test]
fn todo_disk_edits_toggle_rename_and_delete() {
    let root = temp_dir("edit");
    let file = root.join("main.tex");
    std::fs::write(&file, "a\n% TODO: task one\nb\n").unwrap();

    let mut model = WorkspaceModel::new();
    model.project_url = Some(root.clone());
    model.project_files = vec![file.clone()];

    let item = todo(&file, 2, "task one", false);
    // No session is dirty for the file → the disk path writes directly.
    model.edit_todo(&item, TodoLineEdit::ToggleDone);
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "a\n% DONE: task one\nb\n"
    );
    model.edit_todo(&rows(&file)[0], TodoLineEdit::Rename("renamed".into()));
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "a\n% DONE: renamed\nb\n"
    );
    model.edit_todo(&rows(&file)[0], TodoLineEdit::Delete);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "a\nb\n");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn todo_disk_edit_preserves_prefix_on_trailing_comments() {
    let root = temp_dir("trailing");
    let file = root.join("main.tex");
    std::fs::write(&file, "x = 1 % TODO: trailing\n").unwrap();

    let mut model = WorkspaceModel::new();
    model.project_url = Some(root.clone());
    model.project_files = vec![file.clone()];

    let item = todo(&file, 1, "trailing", false);
    model.edit_todo(&item, TodoLineEdit::ToggleDone);
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "x = 1 % DONE: trailing\n"
    );
    // Rename rewrites only the comment text — the code prefix stays.
    model.edit_todo(&rows(&file)[0], TodoLineEdit::Rename("new words".into()));
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "x = 1 % DONE: new words\n"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn todo_append_writes_to_build_target() {
    let root = temp_dir("append");
    let file = root.join("main.tex");
    std::fs::write(&file, "body\n").unwrap();

    let mut model = WorkspaceModel::new();
    model.project_url = Some(root.clone());
    model.project_files = vec![file.clone()];
    model.pinned_build_target = Some(file.clone());

    model.append_todo_to_target();
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "body\n% TODO: \n"
    );
    // A file without a trailing newline gets one before the comment.
    std::fs::write(&file, "body").unwrap();
    model.append_todo_to_target();
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "body\n% TODO: \n"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn todo_delete_removes_only_the_comment_from_a_source_line() {
    let root = temp_dir("delete-trailing");
    let file = root.join("main.tex");
    let mut model = model_for(&file);
    for (before, after) in [
        // Standalone comments take their whole line, terminator included.
        ("a\n% TODO: x\nb\n", "a\nb\n"),
        ("a\r\n\t % DONE: x\r\nb", "a\r\nb"),
        ("a\n  % TODO: x", "a\n"),
        // A trailing comment leaves the source and its terminator.
        ("\\section{Results} % TODO: polish\nb\n", "\\section{Results}\nb\n"),
        ("\\section{Results}\t% DONE: polish\r\nb\r\n", "\\section{Results}\r\nb\r\n"),
        ("Résumé café % TODO: ünïcode", "Résumé café"),
        ("Rate 50\\% here % TODO: check\n", "Rate 50\\% here\n"),
        // A comment glued to the text also ate the line break: its `%`
        // stays, so the line still joins the next one.
        ("word%TODO: x\nnext\n", "word%\nnext\n"),
    ] {
        std::fs::write(&file, before).unwrap();
        let row = rows(&file).remove(0);
        model.edit_todo(&row, TodoLineEdit::Delete);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), after, "from {before:?}");
    }
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn todo_actions_on_a_stale_row_change_nothing() {
    let root = temp_dir("stale");
    let file = root.join("main.tex");
    std::fs::write(&file, "a\n% TODO: intended\n").unwrap();
    let mut model = model_for(&file);
    let held = rows(&file).remove(0);
    // Another TODO lands above it before the pane refreshes.
    let moved = "a\n% TODO: newcomer\n% TODO: intended\n";
    std::fs::write(&file, moved).unwrap();
    for edit in [TodoLineEdit::ToggleDone, TodoLineEdit::Rename("renamed".into()), TodoLineEdit::Delete] {
        model.edit_todo(&held, edit);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), moved);
    }
    // The re-fetched row acts on the intended task.
    let fresh = rows(&file).remove(1);
    model.edit_todo(&fresh, TodoLineEdit::ToggleDone);
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "a\n% TODO: newcomer\n% DONE: intended\n"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn todo_disk_edits_report_what_happened() {
    let root = temp_dir("outcome");
    let file = root.join("main.tex");
    std::fs::write(&file, "% TODO: x\n").unwrap();
    let mut model = model_for(&file);
    let row = rows(&file).remove(0);

    let mut readonly = std::fs::metadata(&file).unwrap().permissions();
    readonly.set_readonly(true);
    std::fs::set_permissions(&file, readonly.clone()).unwrap();
    // Root writes through the read-only bit, so the case needs a plain user.
    if std::fs::OpenOptions::new().write(true).open(&file).is_err() {
        assert_eq!(model.edit_todo(&row, TodoLineEdit::ToggleDone), TodoEditOutcome::Failed);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "% TODO: x\n");
    }
    #[allow(clippy::permissions_set_readonly_false)]
    readonly.set_readonly(false);
    std::fs::set_permissions(&file, readonly).unwrap();

    std::fs::write(&file, "% TODO: y\n").unwrap();
    assert_eq!(model.edit_todo(&row, TodoLineEdit::ToggleDone), TodoEditOutcome::Stale);
    assert_eq!(model.edit_todo(&rows(&file)[0], TodoLineEdit::ToggleDone), TodoEditOutcome::Saved);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "% DONE: y\n");
    let _ = std::fs::remove_dir_all(&root);
}

/// LW-07: TeX prints `\%`, and `\verb`, `\url` and verbatim environments
/// print `%` too. Only a real comment holds a task.
#[test]
fn only_a_real_comment_holds_a_task() {
    let file = PathBuf::from("/p/main.tex");
    let listed = |text: &str| -> Vec<(usize, String)> {
        WorkspaceModel::parse_todos(text, &file, Some(Path::new("/p")))
            .into_iter()
            .map(|item| (item.line, item.text))
            .collect()
    };
    for printed in [
        "We printed 50\\% TODO: compare \\ref{old}.\n",
        "a break and a percent \\\\\\% TODO: odd run\n",
        "\\verb|50% TODO: x| tail\n",
        "\\verb*+% TODO: x+\n",
        "\\url{https://example.org/50%TODO:x}\n",
        "\\href{https://example.org/%TODO:x}{site}\n",
        "\\begin{verbatim}\n% TODO: printed\n\\end{verbatim}\n",
        "\\begin{lstlisting}[language=TeX]\n  % TODO: listed code\n\\end{lstlisting}\n",
        "\\begin{verbatim} 50% TODO: same line\n\\end{verbatim}\n",
        "\\begin {verbatim}\n\u{E9}t\u{E9} 50% TODO: spaced begin\n\\end {verbatim}\n",
        // LX-12: every inline literal prints its `%`.
        "\\lstinline|50% TODO: print| real body\n",
        "\\lstinline[language=TeX]{50% TODO: print} real body\n",
        "\\Verb|50% TODO: print| real body\n",
        "\\Verb[fontsize=\\small] +50% TODO: print+ real body\n",
        "\\path|50% TODO: print| real body\n",
        "\\path{a/50% TODO: print} real body\n",
        "\\url {https://example.org/50%TODO: print} real body\n",
        "\\nolinkurl{50% TODO: print} real body\n",
        "\\mintinline{tex}|50% TODO: print| real body\n",
        "\\verb |a %TODO: print| real body\n",
        "\\begin{BVerbatim}\n% TODO: printed\n\\end{BVerbatim}\n",
        // An unclosed literal prints to the line's end: nothing there is cut.
        "\\lstinline|50% TODO: unclosed\n",
    ] {
        assert_eq!(listed(printed), [], "{printed:?}");
    }
    for (text, line, task) in [
        ("line\\\\% TODO: after a break\n", 1, "after a break"),
        ("Rate 50\\% here % TODO: check\n", 1, "check"),
        ("\\verb|%| and % TODO: real\n", 1, "real"),
        ("\\lstinline|50%| and % TODO: real\n", 1, "real"),
        ("\\lstinline{a{b}% TODO: after the first close\n", 1, "after the first close"),
        ("\\path{a/50%} body % TODO: real\n", 1, "real"),
        ("\\url {https://example.org/%} % TODO: real\n", 1, "real"),
        ("\\mintinline[x]{tex}+%+ % TODO: real\n", 1, "real"),
        ("\\lstinline|50% unclosed\n% TODO: next line\n", 2, "next line"),
        (
            "\\href{https://example.org/%}{site} % TODO: real\n",
            1,
            "real",
        ),
        (
            "\\begin{verbatim}\n%\n\\end{verbatim} % TODO: after\n",
            3,
            "after",
        ),
        (
            "% \\begin{verbatim}\n% TODO: still a comment\n",
            2,
            "still a comment",
        ),
        (
            "% note % TODO: later in the comment\n",
            1,
            "later in the comment",
        ),
        ("Rate 50\\% here\r\n% TODO: crlf\r\n", 2, "crlf"),
        ("\\\u{E9}% TODO: after a control symbol\n", 1, "after a control symbol"),
        // `\verb` ends with its line.
        ("\\verb|50% TODO: unclosed\n% TODO: next line\n", 2, "next line"),
        // Only its own `\end` closes a verbatim environment.
        (
            "\\begin{verbatim*}\n\\end{verbatim}\n% TODO: inside\n\\end{verbatim*}\n% TODO: after\n",
            5,
            "after",
        ),
        (
            "\\begin{verbatim}\n\u{E9}t\u{E9} % TODO: no\n\\end{verbatim}\n% TODO: yes\n",
            4,
            "yes",
        ),
    ] {
        assert_eq!(listed(text), [(line, task.to_string())], "{text:?}");
    }
}

/// LW-07: a row for printed text (as the old scanner listed it) cuts
/// nothing, on a closed file or in the editor; a row the pane lists acts.
#[test]
fn a_row_for_printed_text_changes_nothing() {
    let root = temp_dir("printed");
    let file = root.join("main.tex");
    let printed = "We printed 50\\% TODO: compare \\ref{old}.\n\\begin{verbatim}\n% TODO: printed\n\\end{verbatim}\n\\lstinline|50% TODO: print| real body\n\\Verb|50% TODO: print| real body\n\\path|50% TODO: print| real body\n\\url {x/50% TODO: print} real body\n";
    let forged = [
        todo(&file, 1, "compare \\ref{old}.", false),
        todo(&file, 3, "printed", false),
        todo(&file, 5, "print| real body", false),
        todo(&file, 6, "print| real body", false),
        todo(&file, 7, "print| real body", false),
        todo(&file, 8, "print} real body", false),
    ];
    let edits = || {
        [
            TodoLineEdit::Delete,
            TodoLineEdit::ToggleDone,
            TodoLineEdit::Rename("renamed".into()),
        ]
    };
    std::fs::write(&file, printed).unwrap();
    let mut model = model_for(&file);
    for row in &forged {
        for edit in edits() {
            assert_eq!(
                model.edit_todo(row, edit),
                TodoEditOutcome::Stale,
                "{row:?}"
            );
        }
    }
    assert_eq!(std::fs::read_to_string(&file).unwrap(), printed);
    activate(&mut model, &file);
    for row in &forged {
        for edit in edits() {
            assert_eq!(
                model.edit_todo(row, edit),
                TodoEditOutcome::Stale,
                "{row:?}"
            );
        }
    }

    let closed = root.join("closed.tex");
    for (before, after) in [
        ("\\verb|%| and % TODO: real\n", "\\verb|%| and\n"),
        ("line\\\\% TODO: after a break\n", "line\\\\%\n"),
        (
            "\\begin{verbatim}\n%\n\\end{verbatim} % TODO: after\n",
            "\\begin{verbatim}\n%\n\\end{verbatim}\n",
        ),
        (
            "\\lstinline|50%| body % TODO: real\n",
            "\\lstinline|50%| body\n",
        ),
    ] {
        std::fs::write(&closed, before).unwrap();
        let row = rows(&closed).remove(0);
        assert_eq!(
            model.edit_todo(&row, TodoLineEdit::Delete),
            TodoEditOutcome::Saved,
            "{before:?}"
        );
        assert_eq!(
            std::fs::read_to_string(&closed).unwrap(),
            after,
            "{before:?}"
        );
    }
    let _ = std::fs::remove_dir_all(&root);
}

/// LW-29: the pane lists what each open tab holds. A task added, renamed
/// or deleted without saving stays listed after its tab goes to the
/// background, and actions on it stay refused until it is saved.
#[test]
fn a_background_tab_lists_its_unsaved_tasks() {
    let root = temp_dir("background");
    let (a, b) = (root.join("a.tex"), root.join("b.tex"));
    std::fs::write(&a, "% TODO: saved task\nbody\n").unwrap();
    std::fs::write(&b, "b\n").unwrap();
    // The project is reached through a link while its files are listed by
    // their real paths: a tab's text must still find its file.
    #[cfg(unix)]
    let opened = {
        let link = root.with_extension("link");
        std::os::unix::fs::symlink(&root, &link).unwrap();
        link
    };
    #[cfg(not(unix))]
    let opened = root.clone();
    let mut model = WorkspaceModel::new();
    model.project_url = Some(opened.clone());
    model.project_files = vec![a.clone(), b.clone()];
    activate(&mut model, &a);
    let session = model.registered_sessions[0].clone();
    let edit = |text: &str| {
        let revision = session.snapshot().revision;
        session
            .apply(DocumentMutation::ReplaceText(text.into()), revision)
            .unwrap()
    };
    let tasks = |model: &WorkspaceModel| {
        model
            .todo_items
            .iter()
            .map(|item| item.text.clone())
            .collect::<Vec<_>>()
    };

    model.document_snapshot = Some(edit("% TODO: unsaved chapter notes\nbody\n"));
    model.refresh_structure();
    assert_eq!(tasks(&model), ["unsaved chapter notes"]);
    activate(&mut model, &b);
    assert_eq!(
        tasks(&model),
        ["unsaved chapter notes"],
        "the background tab's task fell back to disk"
    );
    edit("% TODO: renamed notes\nbody\n");
    model.refresh_structure();
    assert_eq!(tasks(&model), ["renamed notes"]);
    let row = model.todo_items[0].clone();
    assert_eq!(
        model.edit_todo(&row, TodoLineEdit::ToggleDone),
        TodoEditOutcome::Dirty
    );
    assert_eq!(
        std::fs::read_to_string(&a).unwrap(),
        "% TODO: saved task\nbody\n"
    );
    edit("body\n");
    model.refresh_structure();
    assert!(tasks(&model).is_empty(), "{:?}", tasks(&model));

    edit("% TODO: kept\nbody\n");
    assert_eq!(model.persist_dirty_sessions(), None);
    model.wait_for_pending_writes();
    model.refresh_structure();
    assert_eq!(tasks(&model), ["kept"]);
    edit("% TODO: discarded\nbody\n");
    model.refresh_structure();
    assert_eq!(tasks(&model), ["discarded"]);
    model.close_document(&a);
    model.refresh_structure();
    assert_eq!(tasks(&model), ["kept"]);
    let _ = std::fs::remove_file(&opened);
    let _ = std::fs::remove_dir_all(&root);
}
