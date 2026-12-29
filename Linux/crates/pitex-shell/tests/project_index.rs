//! The sidebar outline/labels and the Issues pane's static diagnostics come
//! from the project index: `\input` files are followed, comments and
//! verbatim are skipped, and the active buffer's unsaved text wins over its
//! file on disk.

use build_core::{BuildIssueRecord, BuildIssueSeverity};
use document_session_core::{DocumentMutation, DocumentSession};
use pitex_shell::l10n::tr1;
use pitex_shell::model::{standardize, WorkspaceMessage, WorkspaceModel};
use project_core::ProjectFile;
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc::channel;
use std::time::Duration;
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

    /// Activates `url` the way a tab or sidebar click does.
    fn activate(&mut self, url: &Path) {
        let (tx, rx) = channel();
        self.model.activate_document(url.to_path_buf(), tx);
        match rx.recv_timeout(Duration::from_secs(10)).expect("activation reported back") {
            WorkspaceMessage::ActivateFinished { generation, root, result } => {
                assert!(self.model.finish_activate(generation, root, result).is_some_and(|r| r.is_ok()));
            }
            other => panic!("expected ActivateFinished, got {other:?}"),
        }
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
fn outline_follows_every_input_form_the_build_reads() {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("pitex-index-forms-{}-{nanos}", std::process::id()));
    struct Removed(PathBuf);
    impl Drop for Removed {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let _removed = Removed(root.clone());
    let source = "\\documentclass{article}\n\\usepackage{import}\n\\begin{document}\n\\section{Main}\n\\input ch/plain\n\
                  \\input{ch/braced}\n\\import{ch/}{imported}\n\\InputIfFileExists{ch/ifexists}{}{}\n\\end{document}\n";
    let main = write(&root.join("main.tex"), source);
    let mut files = vec![main.clone()];
    for (name, text) in [
        ("plain", "\\section{plain}\n"),
        ("braced", "\\section{braced}\n"),
        // Inside an imported file, `\subimport` names are relative to its folder.
        ("imported", "\\section{imported}\n\\subimport{deep/}{nested}\n"),
        ("deep/nested", "\\section{nested}\n"),
        ("ifexists", "\\section{ifexists}\n"),
    ] {
        files.push(write(&root.join(format!("ch/{name}.tex")), text));
    }
    // A namesake beside main.tex is not what `\subimport` reads.
    files.push(write(&root.join("deep/nested.tex"), "\\section{wrong}\n"));
    let root = standardize(root);
    let mut model = WorkspaceModel::new();
    model.project_url = Some(root.clone());
    model.project_files = files;
    model.automatic_build_target = Some(main.clone());
    model.active_document_url = Some(main.clone());
    let file = ProjectFile {
        document_id: StableDocumentID::new("main").unwrap(),
        path: NormalizedRelativePath::new("main.tex").unwrap(),
    };
    model.document_snapshot = Some(DocumentSession::new(&file, source.into(), None).snapshot());
    model.refresh_structure();
    let titles: Vec<&str> = model.outline_items.iter().map(|i| i.title.as_str()).collect();
    assert_eq!(titles, ["Main", "plain", "braced", "imported", "nested", "ifexists"]);
}

#[test]
fn dotted_input_section_appears_in_project_outline_and_labels() {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("pitex-index-dotted-{}-{nanos}", std::process::id()));
    let source = "\\documentclass{article}\n\\begin{document}\n\\section{Intro}\n\\input{sections/3.1}\n\\end{document}\n";
    let main = write(&root.join("main.tex"), source);
    let sec = write(&root.join("sections/3.1.tex"), "\\section{Three One}\n\\label{sec:three.one}\n");
    let root = standardize(root);
    let mut model = WorkspaceModel::new();
    model.project_url = Some(root.clone());
    model.project_files = vec![main.clone(), sec.clone()];
    model.automatic_build_target = Some(main.clone());
    model.active_document_url = Some(main.clone());
    let file = ProjectFile {
        document_id: StableDocumentID::new("main").unwrap(),
        path: NormalizedRelativePath::new("main.tex").unwrap(),
    };
    model.document_snapshot = Some(DocumentSession::new(&file, source.into(), None).snapshot());
    model.refresh_structure();
    let titles: Vec<&str> = model.outline_items.iter().map(|i| i.title.as_str()).collect();
    assert_eq!(titles, ["Intro", "Three One"]);
    assert!(model.label_items.iter().any(|l| l.name == "sec:three.one" && l.file == sec));
    let _ = std::fs::remove_dir_all(root);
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
    // Its keys may live anywhere in the project it was never indexed with.
    let text = "\\section{Note}\n\\label{note}\nSee \\ref{sec:methods} and \\cite{known}.\n\\begin{thebibliography}{1}\n\\bibitem{other} Other.\n\\end{thebibliography}\n";
    p.model.document_snapshot = Some(DocumentSession::new(&file, text.into(), None).snapshot());
    p.model.refresh_structure();
    assert_eq!(p.outline(), vec![("Note".into(), notes.clone(), 1, 2)]);
    assert_eq!(p.labels(), vec![("note".into(), notes, 2)]);
    assert!(p.model.static_issues.is_empty(), "{:?}", p.model.static_issues);
}

#[test]
fn unsaved_edits_in_an_inactive_tab_feed_the_index() {
    let mut p = project("inactive-tab");
    let (main, chapter) = (p.main.clone(), p.chapter.clone());
    p.activate(&main);
    p.activate(&chapter);
    let session = p.model.registered_sessions.iter().find(|s| s.path().raw_value() == "chapters/a.tex").unwrap().clone();
    let draft = CHAPTER.replacen("\\label{dup}\n", "\\section{Draft}\n", 1);
    session.apply(DocumentMutation::ReplaceText(draft), session.snapshot().revision).unwrap();
    p.activate(&main);
    assert_eq!(
        p.outline(),
        vec![
            ("Intro".into(), main, 3, 2),
            ("Methods".into(), chapter.clone(), 1, 2),
            ("Draft".into(), chapter.clone(), 8, 2),
        ]
    );
    assert!(p.model.static_issues.iter().all(|i| !i.message.contains("dup")), "{:?}", p.model.static_issues);
    assert_eq!(std::fs::read_to_string(&chapter).unwrap(), CHAPTER, "the draft stays unsaved");
}

#[cfg(unix)]
#[test]
fn an_include_through_a_symlinked_directory_stays_in_the_outline() {
    let mut p = project("symlink");
    std::os::unix::fs::symlink(p.root.join("chapters"), p.root.join("linked")).unwrap();
    std::fs::write(&p.main, MAIN.replace("\\input{chapters/a}", "\\input{linked/a}")).unwrap();
    p.edit(CHAPTER);
    assert_eq!(
        p.outline(),
        vec![
            ("Intro".into(), p.main.clone(), 3, 2),
            ("Methods".into(), p.chapter.clone(), 1, 2),
        ]
    );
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

/// main.tex errors before and after `\input{chapters/a}` list as main,
/// chapter, main: both directions still reach the chapter's issue, opening
/// each file the way the UI's jump does.
#[test]
fn next_and_previous_issue_reach_a_file_listed_between_two_of_main() {
    let mut p = project("step-interleaved");
    p.model.static_issues.clear();
    let issue = |file: &str, line: i64| BuildIssueRecord {
        sequence: 1,
        severity: BuildIssueSeverity::Error,
        message: "Undefined control sequence.".into(),
        file: Some(file.into()),
        line: Some(line),
        column: None,
    };
    p.model.build_issues = vec![issue("main.tex", 3), issue("chapters/a.tex", 2), issue("main.tex", 5)];
    let walk = |p: &mut Project, forward: bool| {
        let mut visited = Vec::new();
        let mut caret = (1, 0);
        let main = p.main.clone();
        let show = |p: &mut Project, file: &str| {
            let (url, text) = if file == "main.tex" {
                (main.clone(), MAIN)
            } else {
                (p.chapter.clone(), CHAPTER)
            };
            let file = ProjectFile {
                document_id: StableDocumentID::new("issue-walk").unwrap(),
                path: NormalizedRelativePath::new(file).unwrap(),
            };
            p.model.active_document_url = Some(url);
            p.model.document_snapshot = Some(DocumentSession::new(&file, text.into(), None).snapshot());
        };
        show(p, "main.tex");
        for _ in 0..4 {
            let next = p.model.step_issue(caret, forward).expect("an issue");
            let file = next.file.unwrap();
            show(p, &file);
            caret = (next.line.unwrap(), 0);
            visited.push((file, caret.0));
        }
        visited
    };
    let main = |line| ("main.tex".to_string(), line);
    let chapter = ("chapters/a.tex".to_string(), 2);
    assert_eq!(walk(&mut p, true), vec![main(3), main(5), chapter.clone(), main(3)]);
    assert_eq!(walk(&mut p, false), vec![chapter.clone(), main(5), main(3), chapter]);
}

/// A build issue in a file outside the project (a TEXMF class, say).
fn unreachable_issue() -> BuildIssueRecord {
    BuildIssueRecord {
        sequence: 1,
        severity: BuildIssueSeverity::Error,
        message: "Option clash.".into(),
        file: Some("texmf/vendor.cls".into()),
        line: Some(7),
        column: None,
    }
}

#[test]
fn next_issue_skips_issues_in_files_pitex_cannot_open() {
    let mut p = project("step-unreachable");
    p.model.build_issues = vec![unreachable_issue()];
    let cite = column(CHAPTER, 10, "\\cite{nokey}");
    let at = |issue: Option<BuildIssueRecord>| {
        let issue = issue.expect("an issue");
        (issue.file.unwrap(), issue.line.unwrap(), issue.column.unwrap_or(0))
    };
    // Past the chapter's last issue the walk wraps to its first, not to a
    // file that would never open (and pin Next Issue there).
    assert_eq!(at(p.model.step_issue((10, cite), true)), ("chapters/a.tex".into(), 8, 0));
    assert_eq!(at(p.model.step_issue((1, 0), false)), ("chapters/a.tex".into(), 10, cite));
}

#[test]
fn opening_an_issue_pitex_cannot_open_leaves_no_jump_behind() {
    let mut p = project("jump-unreachable");
    let jumps = Rc::new(RefCell::new(Vec::new()));
    let sink = jumps.clone();
    p.model.on_jump_to = Some(Box::new(move |line, column| sink.borrow_mut().push((line, column))));
    let (tx, _rx) = channel();
    p.model.activate_document_at_line(p.root.join("texmf/vendor.cls"), 7, 0, tx);
    let main = p.main.clone();
    p.activate(&main);
    assert!(jumps.borrow().is_empty(), "a later activation replayed the refused jump: {:?}", jumps.borrow());
}

fn completions(model: &WorkspaceModel, text: &str) -> Vec<String> {
    let caret = text.encode_utf16().count();
    let context = language_core::CompletionContextDetector::context(text, caret).expect("completion context");
    let mut texts: Vec<String> = model.editor_completions(&context).into_iter().map(|c| c.text).collect();
    texts.dedup();
    texts
}

/// `\ref` and `\cite` offer what the index sees from the build root: no
/// commented or verbatim labels, nothing from a document the root never
/// inputs, and `\bibitem` keys next to the .bib entries.
#[test]
fn ref_and_cite_completions_come_from_the_project_index() {
    let mut p = project("complete");
    let other = write(&p.root.join("other.tex"), "\\label{sec:other}\n% \\label{sec:dead}\n");
    p.model.project_files.push(other.clone());
    p.edit(&format!("{CHAPTER}\\begin{{thebibliography}}{{9}}\n\\bibitem{{knuth84}} Knuth.\n\\end{{thebibliography}}\n"));
    assert_eq!(completions(&p.model, "\\ref{sec:"), ["sec:methods"]);
    assert_eq!(completions(&p.model, "\\eqref{d"), ["dup"]);
    assert_eq!(completions(&p.model, "\\cite{kn"), ["known", "knuth84"]);

    // A file the root does not reach still sees every project label, lexed.
    p.activate(&other);
    assert_eq!(completions(&p.model, "\\ref{sec:"), ["sec:methods", "sec:other"]);
}

/// Outline, label and issue lines count a lone CR or a CRLF as one line
/// end, as TeX and the editor do: a classic Mac chapter reads the same.
#[test]
fn lines_count_lone_carriage_returns_and_crlf() {
    for ending in ["\r", "\r\n"] {
        let mut p = project("cr");
        let expected = (p.labels(), {
            let mut issues: Vec<_> = p.model.static_issues.iter().map(|i| (i.line, i.column)).collect();
            issues.sort();
            issues
        });
        p.edit(&CHAPTER.replace('\n', ending));
        let mut issues: Vec<_> = p.model.static_issues.iter().map(|i| (i.line, i.column)).collect();
        issues.sort();
        assert_eq!((p.labels(), issues), expected, "{ending:?}");
        assert!(p.outline().contains(&("Methods".into(), p.chapter.clone(), 1, 2)), "{ending:?}");
    }
}

/// The static issues of `main.tex` with `body` beside `files`, by message.
fn issues_of(tag: &str, body: &str, files: &[(&str, &str)]) -> Vec<String> {
    let mut p = project(tag);
    p.model.project_files = files.iter().map(|(name, text)| write(&p.root.join(name), text)).collect();
    p.model.project_files.push(p.main.clone());
    std::fs::write(&p.main, body).unwrap();
    p.model.active_document_url = Some(p.main.clone());
    let file = ProjectFile {
        document_id: StableDocumentID::new("main").unwrap(),
        path: NormalizedRelativePath::new("main.tex").unwrap(),
    };
    p.model.document_snapshot = Some(DocumentSession::new(&file, body.into(), None).snapshot());
    p.model.refresh_structure();
    p.model.static_issues.iter().map(|issue| issue.message.clone()).collect()
}

#[test]
fn a_file_the_index_cannot_follow_may_define_the_label() {
    let undefined = |key: &str| vec![tr1("en", "issues.undefined_reference", key)];
    let label = [("chapters/a.tex", "\\label{sec:a}\n"), ("main-extra.tex", "\\label{sec:a}\n")];
    for body in [
        "\\input{chapters/a}\\ref{sec:a}",
        "\\input chapters/a \\ref{sec:a}",
        "\\import{chapters/}{a}\\ref{sec:a}",
        "\\subfileinclude{chapters/a}\\ref{sec:a}",
        "\\InputIfFileExists{chapters/a}{}{}\\ref{sec:a}",
        "\\input{\\chapterdir/a}\\ref{sec:a}",
        "\\input{\\jobname-extra}\\ref{sec:a}",
        "\\def\\input@path{{chapters/}}\\input{a}\\ref{sec:a}",
        "\\IfFileExists{chapters/a.tex}{\\input{chapters/a}}{}\\ref{sec:a}",
    ] {
        assert_eq!(issues_of("reads", body, &label), [""; 0], "{body}");
    }
    // Each of these files is in the index, or does not exist.
    for body in [
        "\\input{chapters/a}\\input chapters/a \\import{chapters/}{a}\\ref{gone}",
        "\\InputIfFileExists{none}{}{}\\input{\\jobname-none}\\ref{gone}",
        "\\IfFileExists{none.tex}{\\input{none}}{}\\ref{gone}",
    ] {
        assert_eq!(issues_of("reads-known", body, &label), undefined("gone"), "{body}");
    }
}

/// `\begin{refsection}[two.bib]` names a database no other command does.
#[test]
fn a_reference_section_searches_its_own_database() {
    let body = "\\usepackage{biblatex}\\addbibresource{refs.bib}\\cite{a}\\cite{b}\n\\begin{refsection}[two.bib]\\cite{b}\\cite{gone}\\end{refsection}";
    let files = [("refs.bib", "@book{a, title={A}}\n"), ("two.bib", "@book{b, title={B}}\n@book{a, title={A}}\n")];
    let undefined = |key: &str| tr1("en", "issues.undefined_citation", key);
    assert_eq!(issues_of("section", body, &files), [undefined("b"), undefined("gone")]);
    // Without the database nothing is known about the section.
    assert_eq!(issues_of("section-missing", body, &files[..1]), [undefined("b")]);
}

/// `\excludecomment` hides the block of a chapter read after it, not before.
#[test]
fn an_excluded_environment_hides_only_the_blocks_after_it() {
    let files = [("a.tex", "\\begin{sol}\n\\label{q}\n\\end{sol}\n")];
    let undefined = [tr1("en", "issues.undefined_reference", "q")];
    assert_eq!(issues_of("sol-chapter", "\\excludecomment{sol}\\input{a}\\ref{q}", &files), undefined);
    assert_eq!(issues_of("sol-before", "\\input{a}\\excludecomment{sol}\\ref{q}", &files), [""; 0]);
}
