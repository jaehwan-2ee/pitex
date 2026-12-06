//! The footer word count reads `ProseText::word_count` for TeX, so markup,
//! math, comments and reference keys are not words.

use pitex_shell::model::{WorkspaceMessage, WorkspaceModel};
use std::time::Duration;

#[test]
fn footer_word_count_skips_markup_math_comments_and_keys() {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("pitex-words-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let main = dir.join("main.tex");
    std::fs::write(
        &main,
        "\\documentclass{article}\n\\begin{document}\n\\section{Intro}\\label{sec:intro}\n\
         Two words $x + y = z$ % a comment\nsee \\cite{knuth2026}\n\\end{document}\n",
    )
    .unwrap();
    let markdown = dir.join("notes.md");
    std::fs::write(&markdown, "Markdown keeps $5 and 100% as words\n").unwrap();
    let mut model = WorkspaceModel::new();
    model.project_url = Some(dir.clone());
    model.project_files = vec![main.clone(), markdown.clone()];
    for url in [&main, &markdown] {
        let (tx, rx) = std::sync::mpsc::channel();
        model.activate_document(url.clone(), tx);
        match rx.recv_timeout(Duration::from_secs(10)).expect("activation reported back") {
            WorkspaceMessage::ActivateFinished { generation, root, result } => {
                assert!(model.finish_activate(generation, root, result).is_some());
            }
            other => panic!("expected ActivateFinished, got {other:?}"),
        }
        let expected = if url == &main { 4 } else { 7 };
        assert_eq!(model.word_count(), expected, "{}", url.display());
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Activates `url` in a fresh model over `files` and returns the project count.
fn project_count(dir: &std::path::Path, files: &[&std::path::PathBuf], url: &std::path::Path) -> Option<usize> {
    let mut model = WorkspaceModel::new();
    model.project_url = Some(dir.to_path_buf());
    model.project_files = files.iter().map(|file| (*file).clone()).collect();
    let (tx, rx) = std::sync::mpsc::channel();
    model.activate_document(url.to_path_buf(), tx);
    match rx.recv_timeout(Duration::from_secs(10)).expect("activation reported back") {
        WorkspaceMessage::ActivateFinished { generation, root, result } => {
            assert!(model.finish_activate(generation, root, result).is_some());
        }
        other => panic!("expected ActivateFinished, got {other:?}"),
    }
    model.refresh_structure();
    model.project_word_count
}

#[test]
fn project_word_count_sums_the_main_file_and_its_inputs() {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("pitex-project-words-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(dir.join("sections")).unwrap();
    std::fs::create_dir_all(dir.join("solo")).unwrap();
    let main = dir.join("main.tex");
    std::fs::write(
        &main,
        "\\documentclass{article}\n\\input{macros}\n\\begin{document}\nOne two.\n\\input{sections/intro}\n\\bibliography{refs}\n\\end{document}\n",
    )
    .unwrap();
    // Preamble inputs hold macros, not prose, and so do the files they input.
    let macros = dir.join("macros.tex");
    std::fs::write(&macros, "\\newcommand{\\name}{Seven eight}\n\\input{more}\n").unwrap();
    let more = dir.join("more.tex");
    std::fs::write(&more, "\\newcommand{\\other}{Ten eleven twelve}\n").unwrap();
    let intro = dir.join("sections/intro.tex");
    std::fs::write(&intro, "Three four five $x$.\n").unwrap();
    let refs = dir.join("refs.bib");
    std::fs::write(&refs, "@book{key, title = {Thirteen}}\n").unwrap();
    // Not reached from main: no project count while it is active.
    let orphan = dir.join("orphan.tex");
    std::fs::write(&orphan, "Nine.\n").unwrap();
    let files = [&intro, &macros, &main, &more, &orphan, &refs];
    for (url, expected) in [(&main, Some(5)), (&intro, Some(5)), (&orphan, None), (&refs, None)] {
        assert_eq!(project_count(&dir, &files, url), expected, "{}", url.display());
    }
    // A document without inputs has no project count.
    let alone = dir.join("solo/alone.tex");
    std::fs::write(&alone, "\\documentclass{article}\n\\begin{document}\nSix.\n\\end{document}\n").unwrap();
    assert_eq!(project_count(&dir.join("solo"), &[&alone], &alone), None);
    let _ = std::fs::remove_dir_all(&dir);
}
