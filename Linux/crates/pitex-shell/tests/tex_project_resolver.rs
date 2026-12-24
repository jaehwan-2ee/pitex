//! Coverage for `TeXProjectResolver` — the BuildSupport.swift port that
//! resolves main documents from `% !TeX root` directives, the `subfiles`
//! document class, and real include/bibliography edges rather than basenames.

use pitex_shell::model::{standardize, ResolutionError, TeXProjectResolver};
use std::path::{Path, PathBuf};

fn temp_dir(tag: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "pitex-resolver-{tag}-{}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn write(path: &Path, text: &str) -> PathBuf {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, text).unwrap();
    standardize(path.to_path_buf())
}

const MAIN: &str = "\\documentclass{article}\n\\begin{document}\n\\end{document}\n";

#[test]
fn resolve_uses_root_directive_before_heuristics() {
    let root = temp_dir("directive");
    let main = write(&root.join("main.tex"), MAIN);
    let chapter = write(
        &root.join("sections/intro.tex"),
        "% !TeX root = ../main.tex\n\\section{Intro}\n",
    );
    let files = vec![main.clone(), chapter.clone()];
    let mut resolver = TeXProjectResolver::new();
    let resolved = resolver
        .resolve(Some(&chapter), &files, None)
        .unwrap();
    assert_eq!(resolved, Some(main));
}

#[test]
fn resolve_accepts_subfiles_documentclass_hint() {
    let root = temp_dir("subfiles");
    let main = write(&root.join("main.tex"), MAIN);
    let chapter = write(
        &root.join("chapters/one.tex"),
        "\\documentclass[../main.tex]{subfiles}\n\\begin{document}\n\\end{document}\n",
    );
    let files = vec![main.clone(), chapter.clone()];
    let mut resolver = TeXProjectResolver::new();
    let resolved = resolver
        .resolve(Some(&chapter), &files, None)
        .unwrap();
    assert_eq!(resolved, Some(main));
}

#[test]
fn resolve_finds_owner_through_nested_include() {
    let root = temp_dir("include");
    let main = write(
        &root.join("main.tex"),
        "\\documentclass{article}\n\\begin{document}\n\\input{sections/intro}\n\\end{document}\n",
    );
    let chapter = write(&root.join("sections/intro.tex"), "\\section{Intro}\n");
    let files = vec![main.clone(), chapter.clone()];
    let mut resolver = TeXProjectResolver::new();
    let resolved = resolver
        .resolve(Some(&chapter), &files, None)
        .unwrap();
    assert_eq!(resolved, Some(main));
}

#[test]
fn resolve_maps_bibliography_and_bbl_to_main() {
    let root = temp_dir("biblio");
    let main = write(
        &root.join("main.tex"),
        "\\documentclass{article}\n\\addbibresource{refs.bib}\n\\begin{document}\n\\end{document}\n",
    );
    let bib = write(&root.join("refs.bib"), "@book{a, title={A}}\n");
    let bbl = write(&root.join("main.bbl"), "");
    let files = vec![main.clone(), bib.clone(), bbl.clone()];
    let mut resolver = TeXProjectResolver::new();
    assert_eq!(
        resolver.resolve(Some(&bib), &files, None).unwrap(),
        Some(main.clone())
    );
    // A .bbl active document binds to the same-stem main document.
    assert_eq!(
        resolver.resolve(Some(&bbl), &files, None).unwrap(),
        Some(main)
    );
}

#[test]
fn resolve_ambiguous_mains_error() {
    let root = temp_dir("ambiguous");
    let shared = write(&root.join("shared/part.tex"), "\\section{S}\n");
    let a = write(
        &root.join("a.tex"),
        "\\documentclass{article}\n\\input{shared/part}\n",
    );
    let b = write(
        &root.join("b.tex"),
        "\\documentclass{article}\n\\input{shared/part}\n",
    );
    let files = vec![a, b, shared.clone()];
    let mut resolver = TeXProjectResolver::new();
    assert_eq!(
        resolver.resolve(Some(&shared), &files, None),
        Err(ResolutionError::Ambiguous)
    );
}

#[test]
fn resolve_without_main_returns_none() {
    let root = temp_dir("nomains");
    let chapter = write(&root.join("chapter.tex"), "\\section{Only}\n");
    let files = vec![chapter.clone()];
    let mut resolver = TeXProjectResolver::new();
    assert_eq!(resolver.resolve(Some(&chapter), &files, None).unwrap(), None);
}

#[test]
fn root_directive_cycle_is_invalid() {
    let root = temp_dir("cycle");
    let a = write(&root.join("a.tex"), "% !TeX root = b.tex\n");
    write(&root.join("b.tex"), "% !TeX root = a.tex\n");
    let files = vec![a.clone()];
    let mut resolver = TeXProjectResolver::new();
    assert_eq!(
        resolver.resolve(Some(&a), &files, None),
        Err(ResolutionError::InvalidRoot)
    );
}

#[test]
fn unsaved_active_text_drives_resolution() {
    let root = temp_dir("activetext");
    let main = write(&root.join("main.tex"), MAIN);
    // On disk the chapter has no directive yet; the editor buffer does.
    let chapter = write(&root.join("chapter.tex"), "\\section{C}\n");
    let files = vec![main.clone(), chapter.clone()];
    let mut resolver = TeXProjectResolver::new();
    resolver.open_texts.insert(
        chapter.clone(),
        "% !TeX root = main.tex\n\\section{C}\n".to_string(),
    );
    let resolved = resolver
        .resolve(Some(&chapter), &files, None)
        .unwrap();
    assert_eq!(resolved, Some(main));
}

#[test]
fn initial_document_prefers_main_tex() {
    let root = temp_dir("initial");
    let chapter = write(&root.join("aaa_chapter.tex"), "\\section{C}\n");
    let main = write(&root.join("main.tex"), MAIN);
    let files = vec![chapter, main.clone()];
    let mut resolver = TeXProjectResolver::new();
    assert_eq!(resolver.initial_document(&files), Some(main));
}

#[test]
fn project_root_for_nested_chapter_finds_owner() {
    let root = temp_dir("projectroot");
    write(
        &root.join("main.tex"),
        "\\documentclass{article}\n\\begin{document}\n\\input{sections/intro}\n\\end{document}\n",
    );
    let chapter = write(&root.join("sections/intro.tex"), "\\section{I}\n");
    let mut resolver = TeXProjectResolver::new();
    assert_eq!(
        resolver.project_root(&chapter),
        standardize(root.clone())
    );
}

#[test]
fn project_root_without_owner_stays_local() {
    let root = temp_dir("localroot");
    let file = write(&root.join("standalone.tex"), "\\section{S}\n");
    let mut resolver = TeXProjectResolver::new();
    assert_eq!(
        resolver.project_root(&file),
        standardize(file.parent().unwrap().to_path_buf())
    );
}

#[test]
fn project_root_expands_to_cover_dependencies() {
    // The chapter declares its main in a sibling subtree — the resolved root
    // must climb until it covers the chapter as well as the main's deps.
    let base = temp_dir("expandroot");
    let main = write(
        &base.join("book/main.tex"),
        "\\documentclass{article}\n\\input{../parts/one}\n",
    );
    let chapter = write(
        &base.join("parts/one.tex"),
        "% !TeX root = ../book/main.tex\n\\section{O}\n",
    );
    let mut resolver = TeXProjectResolver::new();
    let root = resolver.project_root(&chapter);
    assert!(standardize(main.clone()).starts_with(&root));
    assert!(chapter.starts_with(&root));
    assert_eq!(root, standardize(base.clone()));
}

#[test]
fn project_root_ignores_absolute_bib_and_input_paths_outside_folder() {
    let base = temp_dir("abslink");
    let paper = base.join("paper");
    let external_bib = write(&base.join("outside/library.bib"), "@book{a, title={A}}\n");
    let external_tex = write(&base.join("outside/defs.tex"), "\\newcommand{\\foo}{bar}\n");
    let _decoy = write(&paper.join("sub/local.tex"), "\\section{Local}\n");
    let main = write(
        &paper.join("main.tex"),
        &format!(
            "\\documentclass{{article}}\n\\addbibresource{{{}}}\n\\input{{{}}}\n\\input{{/sub/local.tex}}\n\\begin{{document}}\n\\end{{document}}\n",
            external_bib.display(),
            external_tex.display(),
        ),
    );
    let mut resolver = TeXProjectResolver::new();
    assert_eq!(resolver.project_root(&main), standardize(paper.clone()));
    assert!(resolver.direct_dependencies(&main).is_empty());

    #[cfg(unix)]
    if Path::new("/etc/hosts").is_file() && !standardize(paper.clone()).starts_with("/etc") {
        let root_main = write(
            &paper.join("root_escape.tex"),
            "\\documentclass{article}\n\\input{/etc/hosts}\n\\begin{document}\n\\end{document}\n",
        );
        assert_eq!(resolver.project_root(&root_main), standardize(paper.clone()));
    }
    let _ = std::fs::remove_dir_all(base);
}

#[test]
fn direct_dependencies_returns_one_level_only() {
    let root = temp_dir("directdeps");
    let main = write(
        &root.join("main.tex"),
        "\\documentclass{article}\n\\begin{document}\n\\input{ch1}\n\\bibliography{refs}\n\\end{document}\n",
    );
    let ch1 = write(&root.join("ch1.tex"), "\\input{ch2}\n\\section{One}\n");
    write(&root.join("ch2.tex"), "\\section{Two}\n");
    let bib = write(&root.join("refs.bib"), "@book{a, title={A}}\n");
    let mut resolver = TeXProjectResolver::new();
    // ch2 is reachable through ch1 but is not a direct child of main.
    assert_eq!(resolver.direct_dependencies(&main), vec![ch1, bib]);
}

#[test]
fn selecting_and_closing_files_refreshes_highlight_without_changing_folders() {
    use document_session_core::DocumentSession;
    use pitex_shell::model::{ActivatedDocument, TeXProjectResolver, WorkspaceModel};
    use project_core::ProjectFile;
    use tex_domain::{NormalizedRelativePath, StableDocumentID};

    let root = temp_dir("project-selection");
    let main = write(&root.join("journal/main.tex"), MAIN);
    let mut model = WorkspaceModel::new();
    model.project_url = Some(root.clone());
    model.automatic_build_target = Some(main.clone());
    model.collapsed_project_dirs.insert("other".into());
    for (name, text) in [("main.tex", MAIN), ("main.bib", "@book{key, title={Book}}"), ("notes.md", "# Notes")] {
        let url = write(&root.join("journal").join(name), text);
        model.project_files.push(url.clone());
        let file = ProjectFile {
            document_id: StableDocumentID::new(name.replace('.', "-")).unwrap(),
            path: NormalizedRelativePath::new(format!("journal/{name}")).unwrap(),
        };
        let before = model.files_revision;
        model.apply_activate(ActivatedDocument {
            url: url.clone(), session: DocumentSession::new(&file, text.into(), None),
            resolution: (Ok(Some(main.clone())), Default::default()), bibliography: None,
            label_scan: Default::default(), resolver: TeXProjectResolver::new(), built_pdf: None,
        });
        assert_eq!(model.active_document_url.as_ref(), Some(&url));
        assert!(model.files_revision > before, "selection must refresh when the build target stays the same");
        assert!(model.collapsed_project_dirs.contains("other"));
    }
    let before = model.files_revision;
    model.close_document(&root.join("journal/notes.md"));
    assert_eq!(model.active_document_url.as_ref(), Some(&main));
    assert!(model.files_revision > before);
    assert!(model.collapsed_project_dirs.contains("other"));
    model.close();
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn document_project_resolves_nested_tex_bib_and_graphicspath_without_other_manuscripts() {
    let root = temp_dir("document-project");
    let main = write(&root.join("journal/main.tex"), r"\documentclass{article}
\graphicspath{{figures/}}
\input{sections/intro}
\bibliography{refs}
% \includegraphics{ignored}
");
    let intro = write(&root.join("journal/sections/intro.tex"), r"\input{sections/deep}\includegraphics[width=5cm]{chart}");
    let deep = write(&root.join("journal/sections/deep.tex"), r"\input{main}");
    let bib = write(&root.join("journal/refs.bib"), "@book{key, title={Book}}");
    let figure = write(&root.join("journal/figures/chart.pdf"), "pdf fixture");
    let output = write(&root.join("journal/main.pdf"), "pdf fixture");
    let markdown = write(&root.join("notes.md"), "# Notes");
    let other = write(&root.join("other/main.tex"), MAIN);
    let ignored = write(&root.join("journal/ignored.pdf"), "unused");
    let files = vec![main.clone(), intro.clone(), deep, bib, figure, output, markdown.clone(), other, ignored];
    let mut resolver = TeXProjectResolver::new();
    let project = resolver.document_project(Some(&intro), Some(&main), Some(&root), &files);
    assert_eq!(project.tree[0].path, "journal/main.tex");
    let children = project.tree[0].children.as_ref().unwrap();
    assert_eq!(children.iter().map(|n| n.path.as_str()).collect::<Vec<_>>(), ["journal/sections/intro.tex", "journal/refs.bib"]);
    let nested = children[0].children.as_ref().unwrap();
    assert_eq!(nested.iter().map(|n| n.path.as_str()).collect::<Vec<_>>(), ["journal/sections/deep.tex", "journal/figures/chart.pdf"]);
    assert!(nested[0].children.is_none());
    assert_eq!(project.outputs[0].path, "journal/main.pdf");
    let project = resolver.document_project(Some(&markdown), Some(&main), Some(&root), &files);
    assert_eq!(project.tree[0].path, "notes.md");
    assert!(project.tree[0].children.is_none());
    assert!(project.outputs.is_empty());
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn dotted_names_resolve_tex_bib_root_and_graphics() {
    let root = temp_dir("dotted-names");
    let main = write(
        &root.join("thesis.v2.tex"),
        "\\documentclass{article}\n\\begin{document}\n\\input{sections/3.1}\n\\input{sections/dir.only}\n\\input{macros.def}\n\\input{figs/plot.tikz}\n\\bibliography{refs.2024}\n\\includegraphics{figs/fig3.1}\n\\end{document}\n",
    );
    // Directories must not shadow or match as readable files.
    std::fs::create_dir_all(root.join("sections/3.1")).unwrap();
    std::fs::create_dir_all(root.join("sections/dir.only")).unwrap();
    std::fs::create_dir_all(root.join("figs/fig3.1")).unwrap();
    let sec = write(&root.join("sections/3.1.tex"), "\\section{Three One}\n");
    let macros = write(&root.join("macros.def"), "% def\n");
    let _macros_shadow = write(&root.join("macros.def.tex"), "% not read by TeX\n");
    let tikz = write(&root.join("figs/plot.tikz"), "% tikz\n");
    let bib = write(&root.join("refs.2024.bib"), "@book{a, title={A}}\n");
    let fig = write(&root.join("figs/fig3.1.pdf"), "pdf fixture");
    let sub = write(&root.join("chapters/sub.tex"), "% !TeX root = ../thesis.v2\n\\section{Sub}\n");
    let files = vec![main.clone(), sec.clone(), macros.clone(), tikz.clone(), bib.clone(), fig.clone(), sub.clone()];

    let mut resolver = TeXProjectResolver::new();
    assert_eq!(resolver.direct_dependencies(&main), vec![sec.clone(), macros.clone(), tikz.clone(), bib.clone()]);
    assert_eq!(resolver.resolve(Some(&sec), &files, None).unwrap(), Some(main.clone()));
    assert_eq!(resolver.resolve(Some(&sub), &files, None).unwrap(), Some(main.clone()));
    assert_eq!(resolver.project_root(&sec), standardize(root.clone()));

    let project = resolver.document_project(Some(&sec), Some(&main), Some(&root), &files);
    let children: Vec<&str> = project.tree[0]
        .children
        .as_ref()
        .unwrap()
        .iter()
        .map(|n| n.path.as_str())
        .collect();
    assert_eq!(children, ["sections/3.1.tex", "macros.def", "figs/plot.tikz", "refs.2024.bib", "figs/fig3.1.pdf"]);
    std::fs::remove_dir_all(root).unwrap();
}

/// `call`'s result, or a failure when it does not return in time: a resolver
/// read that waits for a FIFO writer never returns.
#[cfg(unix)]
fn within<T: Send + 'static>(what: &str, call: impl FnOnce() -> T + Send + 'static) -> T {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(call());
    });
    rx.recv_timeout(std::time::Duration::from_secs(10))
        .unwrap_or_else(|_| panic!("{what} waited for a FIFO writer"))
}

#[cfg(unix)]
#[test]
fn resolver_skips_fifos_without_waiting_for_a_writer() {
    use std::os::unix::fs::symlink;
    let root = temp_dir("fifo");
    let main = write(
        &root.join("main.tex"),
        "\\documentclass{article}\n\\begin{document}\n\\input{pipe}\n\\input{linked}\n\\includegraphics{figure}\n\\includegraphics{picture}\n\\end{document}\n",
    );
    let chapter = write(&root.join("chapters/real.tex"), "\\section{Real}\n");
    write(&root.join("figs/picture.pdf"), "pdf fixture");
    symlink("chapters/real.tex", root.join("linked.tex")).unwrap();
    symlink("figs/picture.pdf", root.join("picture.pdf")).unwrap();
    for fifo in ["pipe.tex", "figure.pdf", "stray.tex"] {
        assert!(std::process::Command::new("mkfifo")
            .arg(root.join(fifo))
            .status()
            .unwrap()
            .success());
    }
    let stray = root.join("stray.tex");
    let files = vec![main.clone(), stray.clone(), chapter.clone()];

    // A FIFO among the project's files, opened as the active document.
    let (active, listed) = (stray.clone(), files.clone());
    let resolved = within("resolve", move || {
        TeXProjectResolver::new().resolve(Some(&active), &listed, None)
    });
    assert_eq!(resolved, Ok(Some(main.clone())));

    // A FIFO an \input names; a link to an ordinary file still resolves.
    let named = main.clone();
    let direct = within("direct_dependencies", move || {
        TeXProjectResolver::new().direct_dependencies(&named)
    });
    assert_eq!(direct, vec![chapter.clone()]);

    // A FIFO an \includegraphics names.
    let (named, project_root, listed) = (main.clone(), root.clone(), files.clone());
    let project = within("document_project", move || {
        TeXProjectResolver::new().document_project(
            Some(&named),
            Some(&named),
            Some(&project_root),
            &listed,
        )
    });
    assert_eq!(project.tree[0].path, "main.tex");

    let named = main.clone();
    let inputs = within("submission_inputs", move || {
        TeXProjectResolver::new().submission_inputs(&named)
    });
    assert_eq!(inputs.missing_inputs, ["pipe"]);
    assert_eq!(inputs.missing_figures, ["figure"]);
    for linked in ["linked.tex", "picture.pdf"] {
        assert!(
            inputs
                .files
                .contains(&standardize(root.clone()).join(linked)),
            "{linked} not in {:?}",
            inputs.files
        );
    }
    std::fs::remove_dir_all(root).unwrap();
}

/// A bibliography or chapter that is a link belongs to the folder the link
/// is in: the project does not grow to hold what the link points to.
#[cfg(unix)]
#[test]
fn project_root_stays_with_the_links_of_a_paper() {
    let base = temp_dir("linkscope");
    write(&base.join("library/refs.bib"), "@book{a, title={A}}\n");
    write(&base.join("library/shared.tex"), "\\input{beside}\n");
    write(&base.join("library/beside.tex"), "beside\n");
    let paper = base.join("papers/acl");
    let main = write(
        &paper.join("main.tex"),
        "\\documentclass{article}\n\\begin{document}\n\\input{chapters/one}\n\\bibliography{refs}\n\\end{document}\n",
    );
    std::fs::create_dir_all(paper.join("chapters")).unwrap();
    std::os::unix::fs::symlink(base.join("library/refs.bib"), paper.join("refs.bib")).unwrap();
    std::os::unix::fs::symlink(base.join("library/shared.tex"), paper.join("chapters/one.tex")).unwrap();
    let mut resolver = TeXProjectResolver::new();
    assert_eq!(resolver.project_root(&main), standardize(paper.clone()));
    // The linked chapter itself opens as the file it is, not with both folders.
    assert_eq!(resolver.project_root(&paper.join("chapters/one.tex")), standardize(base.join("library")));
    let _ = std::fs::remove_dir_all(base);
}

/// The home folder never becomes the project, whatever a paper reads.
#[test]
fn project_root_never_reaches_the_home_folder() {
    if std::env::var_os("PITEX_HOME_SCOPE_CHILD").is_none() {
        let home = temp_dir("homescope");
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["project_root_never_reaches_the_home_folder", "--exact"])
            .env("PITEX_HOME_SCOPE_CHILD", "1")
            .env("HOME", &home)
            .env("USERPROFILE", &home)
            .status()
            .unwrap();
        let _ = std::fs::remove_dir_all(home);
        assert!(status.success());
        return;
    }
    let home = standardize(dirs::home_dir().unwrap());
    let document = |inputs: &str| format!("\\documentclass{{article}}\n\\begin{{document}}\n{inputs}\n\\end{{document}}\n");
    write(&home.join("library/macros.tex"), "macros\n");
    let paper = write(&home.join("papers/acl/main.tex"), &document("\\input{../../library/macros}\\input{../shared/intro}"));
    write(&home.join("papers/shared/intro.tex"), "intro\n");
    let mut resolver = TeXProjectResolver::new();
    assert_eq!(resolver.project_root(&paper), home.join("papers"), "a folder both share is fine below the home folder");

    write(&home.join("main.tex"), &document("\\input{notes/one}"));
    let note = write(&home.join("notes/one.tex"), "one\n");
    let mut resolver = TeXProjectResolver::new();
    assert_eq!(resolver.project_root(&note), home.join("notes"));
}

/// R12W-05: neither does a whole drive that holds the paper and the files it
/// reads: `/dev/shm` here, on Windows any drive but the home folder's.
#[test]
fn project_root_never_reaches_a_drive_root() {
    let drives = if cfg!(windows) { ('D'..='Z').map(|letter| format!("{letter}:\\")).collect() } else { vec!["/dev/shm/".to_string()] };
    let name = format!("pitex-drive-{}", std::process::id());
    let Some(drive) = drives.iter().map(PathBuf::from).find(|drive| std::fs::create_dir(drive.join(&name)).is_ok()) else {
        eprintln!("skipped: no second drive to write to");
        return;
    };
    let base = drive.join(&name);
    let shared = drive.join(format!("{name}-shared"));
    let document = |inputs: &str| format!("\\documentclass{{article}}\n\\begin{{document}}\n{inputs}\n\\end{{document}}\n");
    write(&shared.join("macros.tex"), "macros\n");
    write(&base.join("shared/intro.tex"), "intro\n");
    let chapter = write(&base.join("paper/ch/one.tex"), "one\n");
    let paper = write(
        &base.join("paper/main.tex"),
        &document(&format!("\\input{{../../{name}-shared/macros}}\\input{{../shared/intro}}\\input{{ch/one}}")),
    );
    let roots = [&paper, &chapter].map(|file| TeXProjectResolver::new().project_root(file));
    let _ = std::fs::remove_dir_all(&shared);
    let _ = std::fs::remove_dir_all(&base);
    assert_eq!(roots, [standardize(base.clone()), standardize(base)], "a folder both share is fine below the drive");
}
