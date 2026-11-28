//! The sidebar outline/labels and the Issues pane's static diagnostics come
//! from the project index: `\input` files are followed, comments and
//! verbatim are skipped, and the active buffer's unsaved text wins over its
//! file on disk.

use build_core::{BuildIssueRecord, BuildIssueSeverity};
use document_session_core::DocumentSession;
use pitex_shell::l10n::tr1;
use pitex_shell::model::{standardize, WorkspaceModel};
use project_core::ProjectFile;
use std::path::{Path, PathBuf};
use tex_domain::{NormalizedRelativePath, StableDocumentID};

const MAIN: &str = "\\documentclass{article}\n\\begin{document}\n\\section{Intro}\n\\input{chapters/a}\n\\bibliography{refs}\n\\end{document}\n";
const CHAPTER: &str = "\\section{Methods}\n% \\section{Commented}\n% \\label{sec:commented}\n\\label{sec:methods}\n\\begin{verbatim}\n\\label{sec:verbatim}\n\\end{verbatim}\n\\label{dup}\n\\label{dup}\nSee \\ref{sec:missing} and \\cite{nokey}, \\cite{known}.\n";
const BIB: &str = "@article{known, title={Known}}\n";

fn write(path: &Path, text: &str) -> PathBuf {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
    standardize(path.to_path_buf())
}

struct Project {
    root: PathBuf,
    main: PathBuf,
    chapter: PathBuf,
    model: WorkspaceModel,
}

/// main.tex → \input{chapters/a} → chapters/a.tex, plus refs.bib; the
/// chapter is the active document.
fn project(tag: &str) -> Project {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("pitex-index-{tag}-{}-{nanos}", std::process::id()));
    let main = write(&root.join("main.tex"), MAIN);
    let chapter = write(&root.join("chapters/a.tex"), CHAPTER);
    let bib = write(&root.join("refs.bib"), BIB);
    let root = standardize(root);
    let mut model = WorkspaceModel::new();
    model.project_url = Some(root.clone());
    model.project_files = vec![main.clone(), chapter.clone(), bib];
    model.automatic_build_target = Some(main.clone());
    model.active_document_url = Some(chapter.clone());
    let mut project = Project { root, main, chapter, model };
    project.edit(CHAPTER);
    project
}

impl Project {
    /// Replaces the active buffer text without saving it.
    fn edit(&mut self, text: &str) {
        let file = ProjectFile {
            document_id: StableDocumentID::new("chapter").unwrap(),
            path: NormalizedRelativePath::new("chapters/a.tex").unwrap(),
        };
        self.model.document_snapshot = Some(DocumentSession::new(&file, text.into(), None).snapshot());
        self.model.refresh_structure();
    }

    fn outline(&self) -> Vec<(String, PathBuf, usize, usize)> {
        self.model
            .outline_items
            .iter()
            .map(|i| (i.title.clone(), i.file.clone(), i.line, i.level))
            .collect()
    }

    fn labels(&self) -> Vec<(String, PathBuf, usize)> {
        self.model
            .label_items
            .iter()
            .map(|i| (i.name.clone(), i.file.clone(), i.line))
            .collect()
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn column(text: &str, line: usize, needle: &str) -> i64 {
    text.lines().nth(line - 1).unwrap().find(needle).unwrap() as i64
}

#[test]
fn outline_and_labels_follow_inputs_and_skip_comments_and_verbatim() {
    let p = project("outline");
    assert_eq!(
        p.outline(),
        vec![
            ("Intro".into(), p.main.clone(), 3, 2),
            ("Methods".into(), p.chapter.clone(), 1, 2),
        ]
    );
    assert_eq!(
        p.labels(),
        vec![
            ("sec:methods".into(), p.chapter.clone(), 4),
            ("dup".into(), p.chapter.clone(), 8),
            ("dup".into(), p.chapter.clone(), 9),
        ]
    );
}

#[test]
fn static_issues_report_duplicates_and_undefined_keys() {
    let p = project("issues");
    let warning = |template: &str, key: &str, line: i64, column: i64| BuildIssueRecord {
        sequence: 0,
        severity: BuildIssueSeverity::Warning,
        message: tr1("en", template, key),
        file: Some("chapters/a.tex".into()),
        line: Some(line),
        column: Some(column),
    };
    let mut expected = vec![
        warning("issues.duplicate_label", "dup", 8, 0),
        warning("issues.duplicate_label", "dup", 9, 0),
        warning("issues.undefined_reference", "sec:missing", 10, column(CHAPTER, 10, "\\ref")),
        warning("issues.undefined_citation", "nokey", 10, column(CHAPTER, 10, "\\cite{nokey}")),
    ];
    let mut actual = p.model.static_issues.clone();
    for issue in &mut actual {
        issue.sequence = 0;
    }
    let order = |i: &BuildIssueRecord| (i.line, i.column);
    actual.sort_by_key(order);
    expected.sort_by_key(order);
    assert_eq!(actual, expected);
    for (issue, key) in actual.iter().zip(["dup", "dup", "sec:missing", "nokey"]) {
        assert!(issue.message.contains(key), "{issue:?}");
    }
    // A build wipes its own issues, never the static ones.
    assert!(p.model.build_issues.is_empty());
}

#[test]
fn unsaved_buffer_and_disk_edits_refresh_the_index() {
    let mut p = project("unsaved");
    let edited = CHAPTER.replacen("\\label{dup}\n", "\\section{Results}\n", 1);
    p.edit(&edited);
    assert_eq!(
        p.outline(),
        vec![
            ("Intro".into(), p.main.clone(), 3, 2),
            ("Methods".into(), p.chapter.clone(), 1, 2),
            ("Results".into(), p.chapter.clone(), 8, 2),
        ]
    );
    assert!(p.model.static_issues.iter().all(|i| !i.message.contains("dup")), "{:?}", p.model.static_issues);
    assert_eq!(std::fs::read_to_string(&p.chapter).unwrap(), CHAPTER, "the edit stays unsaved");

    // A changed file on disk is re-read on the next refresh.
    std::fs::write(&p.main, MAIN.replace("\\section{Intro}", "\\section{Overview}")).unwrap();
    let modified = std::fs::metadata(&p.main).unwrap().modified().unwrap();
    std::fs::File::open(&p.main)
        .unwrap()
        .set_times(std::fs::FileTimes::new().set_modified(modified + std::time::Duration::from_secs(5)))
        .unwrap();
    p.edit(&edited);
    assert_eq!(p.outline()[0].0, "Overview");
}

#[test]
fn an_active_file_the_build_target_does_not_reach_is_indexed_alone() {
    let mut p = project("orphan");
    let notes = write(&p.root.join("notes.tex"), "\\section{Note}\n\\label{note}\n");
    p.model.project_files.push(notes.clone());
    p.model.active_document_url = Some(notes.clone());
    let file = ProjectFile {
        document_id: StableDocumentID::new("notes").unwrap(),
        path: NormalizedRelativePath::new("notes.tex").unwrap(),
    };
    p.model.document_snapshot =
        Some(DocumentSession::new(&file, "\\section{Note}\n\\label{note}\n".into(), None).snapshot());
    p.model.refresh_structure();
    assert_eq!(p.outline(), vec![("Note".into(), notes.clone(), 1, 2)]);
    assert_eq!(p.labels(), vec![("note".into(), notes, 2)]);
    assert!(p.model.static_issues.is_empty(), "{:?}", p.model.static_issues);
}

#[test]
fn next_and_previous_issue_start_at_the_caret_and_wrap() {
    let mut p = project("step");
    p.model.build_issues = vec![BuildIssueRecord {
        sequence: 1,
        severity: BuildIssueSeverity::Error,
        message: "Undefined control sequence.".into(),
        file: Some("main.tex".into()),
        line: Some(2),
        column: None,
    }];
    let at = |issue: Option<BuildIssueRecord>| {
        let issue = issue.expect("an issue");
        (issue.file.unwrap(), issue.line.unwrap(), issue.column.unwrap_or(0))
    };
    let chapter = |line: i64, column: i64| ("chapters/a.tex".to_string(), line, column);
    let cite = column(CHAPTER, 10, "\\cite{nokey}");
    assert_eq!(at(p.model.step_issue((1, 0), true)), chapter(8, 0));
    assert_eq!(at(p.model.step_issue((8, 0), true)), chapter(9, 0));
    assert_eq!(at(p.model.step_issue((10, 4), true)), chapter(10, cite));
    // Past the active file's last issue: the next one in list order, wrapping.
    assert_eq!(at(p.model.step_issue((10, cite), true)), ("main.tex".into(), 2, 0));
    assert_eq!(at(p.model.step_issue((10, cite), false)), chapter(10, 4));
    assert_eq!(at(p.model.step_issue((1, 0), false)), ("main.tex".into(), 2, 0));
    p.model.build_issues.clear();
    p.model.static_issues.clear();
    assert!(p.model.step_issue((1, 0), true).is_none());
}
