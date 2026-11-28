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
