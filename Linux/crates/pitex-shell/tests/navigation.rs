//! Go to Definition, Rename Label, Quick Open, Go to Line, completion
//! details and hover previews at the model level: definitions resolve
//! against the project index the last structure refresh kept, and a rename
//! either rewrites every file that uses the label or, when an unsaved open
//! file uses it, changes nothing.

use document_session_core::{DocumentMutation, DocumentSession};
use language_core::{CompletionContextDetector, CompletionKind, LanguageCompletion};
use pitex_shell::model::{standardize, Definition, ReferencePreview, RenameError, WorkspaceMessage, WorkspaceModel};
use project_core::ProjectFile;
use std::path::{Path, PathBuf};
use std::sync::mpsc::channel;
use std::time::Duration;
use tex_domain::{NormalizedRelativePath, StableDocumentID};

struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn temp_dir(tag: &str) -> TempDir {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let dir = std::env::temp_dir().join(format!("pitex-navigation-{tag}-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    TempDir(standardize(dir))
}

fn write(path: &Path, text: &str) -> PathBuf {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
    standardize(path.to_path_buf())
}

fn activate(model: &mut WorkspaceModel, url: &Path) {
    let (tx, rx) = channel();
    model.activate_document(url.to_path_buf(), tx);
    match rx.recv_timeout(Duration::from_secs(10)).expect("activation reported back") {
        WorkspaceMessage::ActivateFinished { generation, root, result } => {
            assert!(model.finish_activate(generation, root, result).is_some_and(|r| r.is_ok()));
        }
        other => panic!("expected ActivateFinished, got {other:?}"),
    }
}

const MAIN: &str = "\\documentclass{article}\n\\graphicspath{{figs/}}\n\\begin{document}\n\\input{chapters/intro}\n\
                    See \\ref{sec:intro} and \\cite{knuth}.\n\\includegraphics{plot} \\ref{missing}\n\
                    \\bibliography{refs}\n\\end{document}\n";

#[test]
fn go_to_definition_follows_labels_citations_includes_and_graphics() {
    let dir = temp_dir("definition");
    let main = write(&dir.0.join("main.tex"), MAIN);
    let intro = write(&dir.0.join("chapters/intro.tex"), "\\section{Intro}\nText \\label{sec:intro}\n");
    let bib = write(&dir.0.join("refs.bib"), "% header\n@book{knuth, title={TAOCP}}\n");
    let plot = write(&dir.0.join("figs/plot.png"), "png");
    let mut model = WorkspaceModel::new();
    model.project_url = Some(dir.0.clone());
    model.project_files = vec![main.clone(), intro.clone(), bib.clone(), plot.clone()];
    model.automatic_build_target = Some(main.clone());
    model.active_document_url = Some(main.clone());
    let file = ProjectFile {
        document_id: StableDocumentID::new("main").unwrap(),
        path: NormalizedRelativePath::new("main.tex").unwrap(),
    };
    model.document_snapshot = Some(DocumentSession::new(&file, MAIN.into(), None).snapshot());
    model.refresh_structure();

    let mut at = |needle: &str| model.definition_at(MAIN, MAIN.find(needle).unwrap() + 2);
    assert_eq!(at("sec:intro"), Some(Definition::Source(intro.clone(), 2, 5)));
    assert_eq!(at("knuth"), Some(Definition::Source(bib, 2, 0)));
    assert_eq!(at("chapters/intro"), Some(Definition::Source(intro, 1, 0)));
    assert_eq!(at("plot"), Some(Definition::External(plot)));
    assert_eq!(at("missing"), Some(Definition::Missing("missing".into())));
    assert_eq!(at("See"), None);
}

/// A target that is not one of the project's source files opens in its
/// default app, like a click on it in the Workspace tree.
#[test]
fn go_to_definition_opens_only_project_sources_in_the_editor() {
    let dir = temp_dir("external");
    let text = "\\documentclass{article}\n\\begin{document}\n\\input{figs/plot.tikz}\n\\input{extra}\n\\input{chapters/intro}\n\\input{setup.sh}\n\\includegraphics{run.command}\n\\input{sections/3.1}\n\\input{macros.def}\n\\input{data.v1}\n\\end{document}\n";
    let main = write(&dir.0.join("main.tex"), text);
    let intro = write(&dir.0.join("chapters/intro.tex"), "Intro\n");
    let tikz = write(&dir.0.join("figs/plot.tikz"), "\\begin{tikzpicture}\\end{tikzpicture}\n");
    let extra = write(&dir.0.join("extra.tex"), "Not listed\n");
    let dotted = write(&dir.0.join("sections/3.1.tex"), "\\section{Three One}\n");
    let macros = write(&dir.0.join("macros.def"), "\\def\\x{1}\n");
    // A folder and a data file that share the dotted name: TeX still reads the .tex file.
    std::fs::create_dir_all(dir.0.join("sections/3.1")).unwrap();
    write(&dir.0.join("data.v1"), "1 2 3\n");
    let data = write(&dir.0.join("data.v1.tex"), "Data\n");
    // TeX reads a name with one of its own suffixes as written.
    write(&dir.0.join("macros.def.tex"), "Not read\n");
    write(&dir.0.join("setup.sh"), "#!/bin/sh\n");
    write(&dir.0.join("run.command"), "#!/bin/sh\n");
    let mut model = WorkspaceModel::new();
    model.project_url = Some(dir.0.clone());
    model.project_files = vec![main.clone(), intro.clone(), tikz.clone(), dotted.clone(), data.clone()];
    model.automatic_build_target = Some(main.clone());
    model.active_document_url = Some(main.clone());
    let file = ProjectFile {
        document_id: StableDocumentID::new("main").unwrap(),
        path: NormalizedRelativePath::new("main.tex").unwrap(),
    };
    model.document_snapshot = Some(DocumentSession::new(&file, text.into(), None).snapshot());
    model.refresh_structure();

    let mut at = |needle: &str| model.definition_at(text, text.find(needle).unwrap() + 2);
    // A TikZ file is a source the editor opens, as a click on it in the Workspace tree does.
    assert_eq!(at("figs/plot.tikz"), Some(Definition::Source(tikz, 1, 0)));
    assert_eq!(at("extra"), Some(Definition::External(extra)));
    assert_eq!(at("chapters/intro"), Some(Definition::Source(intro, 1, 0)));
    // TeX reads `sections/3.1.tex` for a name the app takes for one with an extension.
    assert_eq!(at("sections/3.1"), Some(Definition::Source(dotted, 1, 0)));
    assert_eq!(at("macros.def"), Some(Definition::External(macros)));
    assert_eq!(at("data.v1"), Some(Definition::Source(data, 1, 0)));
    // The default app of a script runs it: F12 never hands one over.
    assert_eq!(at("setup.sh"), Some(Definition::Missing("setup.sh".into())));
    assert_eq!(at("run.command"), Some(Definition::Missing("run.command".into())));
}

/// `MAIN` with a labelled equation in the chapter, a .bib with a duplicate
/// and an overlong entry, and the graphic, indexed.
fn preview_project(tag: &str) -> (TempDir, WorkspaceModel, PathBuf) {
    let dir = temp_dir(tag);
    let main = write(&dir.0.join("main.tex"), MAIN);
    let intro = write(&dir.0.join("chapters/intro.tex"), "\\section{Intro}\n\\begin{equation}\\label{sec:intro}\n  E = mc^2\n\\end{equation}\n");
    let long = "e\u{301}".repeat(120);
    let bib = write(
        &dir.0.join("refs.bib"),
        &format!("@book{{knuth, title={{The {{\\TeX}}book}}, author={{Knuth, Donald and Roe, Ann}}, year=1984}}\n@misc{{knuth, title={{Second}}}}\n@misc{{long, title={{{long}}}}}\n"),
    );
    let plot = write(&dir.0.join("figs/plot.png"), "png");
    let mut model = WorkspaceModel::new();
    model.project_url = Some(dir.0.clone());
    model.project_files = vec![main.clone(), intro, bib, plot.clone()];
    model.automatic_build_target = Some(main.clone());
    model.active_document_url = Some(main);
    let file = ProjectFile {
        document_id: StableDocumentID::new("main").unwrap(),
        path: NormalizedRelativePath::new("main.tex").unwrap(),
    };
    model.document_snapshot = Some(DocumentSession::new(&file, MAIN.into(), None).snapshot());
    model.refresh_structure();
    (dir, model, plot)
}

#[test]
fn completions_carry_the_entry_and_label_context_as_detail() {
    let (_dir, model, _) = preview_project("completion");
    let complete = |source: &str| {
        let context = CompletionContextDetector::context(source, source.encode_utf16().count()).unwrap();
        model.editor_completions(&context)
    };
    // The first entry of a key wins.
    assert_eq!(
        complete("\\cite{kn"),
        [LanguageCompletion {
            text: "knuth".into(),
            kind: CompletionKind::Citation,
            detail: Some("The \\TeXbook — Knuth et al. (1984)".into()),
        }]
    );
    assert_eq!(
        complete("\\ref{sec"),
        [LanguageCompletion {
            text: "sec:intro".into(),
            kind: CompletionKind::Label,
            detail: Some("\\begin{equation} E = mc^2".into()),
        }]
    );
}

#[test]
fn hover_previews_describe_entries_labels_includes_and_graphics() {
    let (_dir, mut model, plot) = preview_project("preview");
    let mut hover = |text: &str, needle: &str| model.reference_preview(text, text.find(needle).unwrap() + 2);
    let preview = |text: &str, key: &str, shown: &str| ReferencePreview {
        range: text.find(key).unwrap()..text.find(key).unwrap() + key.len(),
        text: shown.into(),
        graphic: None,
    };
    // The first entry of a key wins, as in completion.
    assert_eq!(hover(MAIN, "knuth"), Some(preview(MAIN, "knuth", "knuth\nThe \\TeXbook\nKnuth, Donald and Roe, Ann\n1984\nrefs.bib")));
    assert_eq!(
        hover(MAIN, "sec:intro"),
        Some(preview(MAIN, "sec:intro", "sec:intro\n\\begin{equation} E = mc^2\nintro.tex:2"))
    );
    assert_eq!(hover(MAIN, "chapters/intro"), Some(preview(MAIN, "chapters/intro", "chapters/intro.tex\nIntro")));
    assert_eq!(
        hover(MAIN, "plot"),
        Some(ReferencePreview { graphic: Some(plot), ..preview(MAIN, "plot", "figs/plot.png") })
    );
    // 100 user-perceived characters, as on the Mac.
    let cut = format!("long\n{}…\nrefs.bib", "e\u{301}".repeat(100));
    assert_eq!(hover("\\cite{long}", "long"), Some(preview("\\cite{long}", "long", &cut)));
    for (text, needle) in [(MAIN, "missing"), (MAIN, "refs}"), (MAIN, "See"), ("\\label{sec:intro}", "sec"), ("\\input{absent}", "absent")] {
        assert_eq!(hover(text, needle), None, "{text:?} at {needle:?}");
    }
    // The pointer is on the brace or past it, not on a caret after the key.
    assert_eq!(model.reference_preview("\\cite{knuth}.", 11), Some(preview("\\cite{knuth}.", "knuth", "knuth\nThe \\TeXbook\nKnuth, Donald and Roe, Ann\n1984\nrefs.bib")));
    assert_eq!(model.reference_preview("\\cite{knuth}.", 12), None);
}

#[test]
fn rename_label_refuses_while_an_unsaved_file_uses_it_then_rewrites_every_file() {
    let dir = temp_dir("rename");
    let main_text = "\\section{A}\\label{a}\\label{b}\nSee \\ref{a}.\n";
    let main = write(&dir.0.join("main.tex"), main_text);
    let other = write(&dir.0.join("other.tex"), "\\ref{a} and \\ref{ab}\n");
    let dirty = write(&dir.0.join("dirty.tex"), "nothing\n");
    let mut model = WorkspaceModel::new();
    model.project_url = Some(dir.0.clone());
    model.project_files = vec![main.clone(), other.clone(), dirty.clone()];
    activate(&mut model, &dirty);
    let draft = model.registered_sessions[0].clone();
    draft.apply(DocumentMutation::ReplaceText("\\ref{a}\n".into()), 0).unwrap();
    activate(&mut model, &main);

    assert_eq!(model.rename_label("a", "b c", None), Err(RenameError::Invalid));
    assert_eq!(model.rename_label("a", "a", None), Ok(Default::default()));
    assert_eq!(model.rename_label("a", "b", None), Err(RenameError::Exists("b".into())));
    assert_eq!(model.rename_label("a", "sec:new", None), Err(RenameError::Dirty(dirty.clone())));
    assert_eq!(std::fs::read_to_string(&other).unwrap(), "\\ref{a} and \\ref{ab}\n", "a refused rename wrote a file");

    let revision = draft.snapshot().revision;
    draft.apply(DocumentMutation::ReplaceText("no references\n".into()), revision).unwrap();
    let done = model.rename_label("a", "sec:new", None).unwrap();
    assert_eq!(std::fs::read_to_string(&other).unwrap(), "\\ref{sec:new} and \\ref{ab}\n");
    assert_eq!(std::fs::read_to_string(&main).unwrap(), main_text, "the active file goes through the editor");
    // One edit per key, so text between the keys (and the caret, folds
    // and marks there) is never replaced.
    let key = "sec:new".to_string();
    assert_eq!(done.active_edits, [(18..19, key.clone()), (39..40, key)]);
    assert_eq!((done.files, done.matches), (2, 3));

    // The app runs the scan of every file on a worker thread, between two
    // short steps on the main thread.
    let inputs = model.rename_label_inputs("sec:new", "sec:z").unwrap();
    assert_eq!(inputs.iter().map(|(url, _)| url).collect::<Vec<_>>(), [&other, &dirty], "the active file is not scanned");
    let users = std::thread::spawn(move || WorkspaceModel::files_using_label(inputs, "sec:new")).join().unwrap();
    assert_eq!(users, [other.clone()]);
    let done = model.rename_label_apply("sec:new", "sec:z", None, users).unwrap();
    assert_eq!(std::fs::read_to_string(&other).unwrap(), "\\ref{sec:z} and \\ref{ab}\n");
    // The model test never applied the first rename's edits to the active buffer.
    assert_eq!((done.files, done.matches, done.active_edits.len()), (1, 1, 0));
}

#[test]
fn rename_label_names_a_file_it_could_not_write() {
    use std::os::unix::fs::PermissionsExt;
    let dir = temp_dir("rename-unwritable");
    let main = write(&dir.0.join("main.tex"), "\\section{A}\\label{old}\n");
    let chapter = write(&dir.0.join("chapters/one.tex"), "See \\ref{old}.\n");
    let mut model = WorkspaceModel::new();
    model.project_url = Some(dir.0.clone());
    model.project_files = vec![main.clone(), chapter.clone()];
    activate(&mut model, &main);
    let locked = dir.0.join("chapters");
    std::fs::set_permissions(&chapter, std::fs::Permissions::from_mode(0o444)).unwrap();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o555)).unwrap();
    let root = std::fs::write(locked.join("probe"), b"").is_ok();
    let done = model.rename_label("old", "new", None).unwrap();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::set_permissions(&chapter, std::fs::Permissions::from_mode(0o644)).unwrap();
    if root {
        return;
    }
    assert_eq!(std::fs::read_to_string(&chapter).unwrap(), "See \\ref{old}.\n");
    assert_eq!(done.failed, [chapter.clone()], "the unwritten chapter must be named");
    assert_eq!((done.files, done.matches), (1, 1), "only the active file changed");

    // The model test never applied the active edit, so `old` is still there to rename.
    let done = model.rename_label("old", "new", None).unwrap();
    assert_eq!(std::fs::read_to_string(&chapter).unwrap(), "See \\ref{new}.\n");
    assert!(done.failed.is_empty());
    assert_eq!((done.files, done.matches), (2, 2));
}

#[test]
fn rename_label_names_a_chapter_that_is_not_utf8_and_leaves_it_alone() {
    let dir = temp_dir("rename-latin1");
    let main = write(&dir.0.join("main.tex"), "\\section{A}\\label{sec:old}\n");
    let other = write(&dir.0.join("other.tex"), "\\ref{sec:old}\n");
    let latin1 = b"Caf\xe9 \\ref{sec:old}\n";
    let chapter = write(&dir.0.join("chapter.tex"), "");
    std::fs::write(&chapter, latin1).unwrap();
    let unrelated = write(&dir.0.join("unrelated.tex"), "");
    std::fs::write(&unrelated, b"Caf\xe9 \\ref{sec:other}\n").unwrap();
    let mut model = WorkspaceModel::new();
    model.project_url = Some(dir.0.clone());
    model.project_files = vec![main.clone(), chapter.clone(), other.clone(), unrelated.clone()];
    activate(&mut model, &main);

    let done = model.rename_label("sec:old", "sec:new", None).unwrap();
    assert_eq!(std::fs::read_to_string(&other).unwrap(), "\\ref{sec:new}\n");
    assert_eq!(done.failed, [chapter.clone()], "the chapter that may use the label must be named");
    assert_eq!(std::fs::read(&chapter).unwrap(), latin1, "a file that is not UTF-8 is never rewritten");
    assert_eq!((done.files, done.matches), (2, 2));
}

#[test]
fn quick_open_lists_project_source_files_by_relative_path() {
    let dir = temp_dir("quickopen");
    let main = write(&dir.0.join("main.tex"), "");
    let intro = write(&dir.0.join("chapters/intro.tex"), "");
    let bib = write(&dir.0.join("refs.bib"), "");
    let plot = write(&dir.0.join("figs/plot.png"), "");
    let mut model = WorkspaceModel::new();
    model.project_url = Some(dir.0.clone());
    model.project_files = vec![main.clone(), intro.clone(), bib.clone(), plot];
    let mut paths: Vec<(String, PathBuf)> = model.quick_open_paths().into_iter().collect();
    paths.sort();
    assert_eq!(
        paths,
        vec![("chapters/intro.tex".into(), intro), ("main.tex".into(), main), ("refs.bib".into(), bib)]
    );
}

#[test]
fn go_to_line_takes_a_line_or_line_and_column_and_clamps_the_line() {
    let target = |input: &str| WorkspaceModel::go_to_line_target(input, 100);
    assert_eq!(target("12"), Some((12, 0)));
    assert_eq!(target("12:5"), Some((12, 4)));
    assert_eq!(target(" 7:3\t"), Some((7, 2)));
    assert_eq!(target("500"), Some((100, 0)));
    for invalid in ["", "0", "x", "3:", ":4", "3:0", "-1", "1:2:3", "7 : 3"] {
        assert_eq!(target(invalid), None, "{invalid:?}");
    }
}
