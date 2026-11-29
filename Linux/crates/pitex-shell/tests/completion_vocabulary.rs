use document_session_core::DocumentSession;
use language_core::CompletionContextDetector;
use pitex_shell::model::WorkspaceModel;
use project_core::ProjectFile;
use std::fs;
use tex_domain::{NormalizedRelativePath, StableDocumentID};

fn candidates(model: &WorkspaceModel, text: &str) -> Vec<String> {
    let caret = text.encode_utf16().count();
    let context = CompletionContextDetector::context(text, caret).expect("completion context");
    model
        .editor_completions(&context)
        .into_iter()
        .map(|c| c.text)
        .collect()
}

/// Project macros, environments and packages from other files and from the
/// active unsaved buffer reach the editor's command/environment candidates.
#[test]
fn editor_completions_merge_project_and_live_vocabulary() {
    let root = std::env::temp_dir().join(format!("pitex-vocab-{}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    let main = root.join("main.tex");
    let macros = root.join("macros.tex");
    fs::write(&main, "\\documentclass{article}\n\\input{macros}\n").unwrap();
    fs::write(
        &macros,
        "\\usepackage{amsmath,graphicx}\n\\newcommand{\\Reals}{\\mathbb{R}}\n\\newtheorem{lemma}{Lemma}\n% \\newcommand{\\Dead}{}\n",
    )
    .unwrap();

    let mut model = WorkspaceModel::new();
    model.project_url = Some(root.clone());
    model.project_files = vec![main.clone(), macros.clone()];
    model.active_document_url = Some(main.clone());
    let file = ProjectFile {
        document_id: StableDocumentID::new("main").unwrap(),
        path: NormalizedRelativePath::new("main.tex").unwrap(),
    };
    model.document_snapshot = Some(
        DocumentSession::new(&file, "\\newcommand{\\liveMacro}{x}\n".to_string(), None).snapshot(),
    );
    model.refresh_structure();

    assert_eq!(candidates(&model, "\\Rea"), ["\\Reals"]);
    assert!(candidates(&model, "\\Dea").is_empty(), "commented definitions stay out");
    assert_eq!(candidates(&model, "\\liveM"), ["\\liveMacro"]);
    assert_eq!(candidates(&model, "\\includegr"), ["\\includegraphics"]);
    assert_eq!(candidates(&model, "\\alp"), ["\\alph", "\\alpha"]);
    assert_eq!(candidates(&model, "\\begin{lem"), ["lemma"]);
    assert_eq!(candidates(&model, "\\begin{gath"), ["gather", "gather*", "gathered"]);
    let _ = fs::remove_dir_all(&root);
}

/// File arguments complete project paths relative to the build root's
/// directory, falling back to the project root without one.
#[test]
fn editor_completions_offer_project_files_for_file_arguments() {
    let root = std::env::temp_dir().join(format!("pitex-files-{}", std::process::id()));
    let paper = root.join("paper");
    fs::create_dir_all(paper.join("chapters")).unwrap();
    fs::create_dir_all(paper.join("figs")).unwrap();
    let main = paper.join("main.tex");
    let intro = paper.join("chapters/intro.tex");
    let figure = paper.join("figs/fig-1.png");
    let bib = paper.join("refs.bib");
    for file in [&main, &intro, &figure, &bib] {
        fs::write(file, "").unwrap();
    }

    let mut model = WorkspaceModel::new();
    model.project_url = Some(root.clone());
    model.project_files = vec![main.clone(), intro.clone(), figure.clone(), bib.clone()];
    model.pinned_build_target = Some(main.clone());

    assert_eq!(candidates(&model, "\\input{chap"), ["chapters/intro"]);
    assert_eq!(candidates(&model, "\\input{"), ["chapters/intro"], "the root never includes itself");
    assert_eq!(candidates(&model, "\\includegraphics[width=3cm]{fig"), ["figs/fig-1.png"]);
    assert_eq!(candidates(&model, "\\addbibresource{"), ["refs.bib"]);
    assert_eq!(candidates(&model, "\\usepackage{graph"), ["graphicx"]);
    model.pinned_build_target = None;
    assert_eq!(candidates(&model, "\\input{paper/chap"), ["paper/chapters/intro"]);
    model.active_document_url = Some(intro.clone());
    assert!(!candidates(&model, "\\input{").iter().any(|c| c.ends_with("chapters/intro")), "nor the active document");
    let _ = fs::remove_dir_all(&root);
}
