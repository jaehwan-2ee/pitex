//! Export Submission Bundle — TeX-aware comment stripping, the project
//! files a build of the root reads (figures through \graphicspath, local
//! .sty/.cls/.bst, .bib), the zip writer, and the whole export on a
//! fixture project.

use pitex_shell::model::{SubmissionInputs, TeXProjectResolver};
use pitex_shell::submission::{
    bundle_entries, export, layout, strip_comments, write_zip, ExportError, Member,
};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

/// (input, stripped) — the same table as SubmissionBundleTests.swift.
const STRIP_CASES: &[(&str, &str)] = &[
    ("a\n% whole line\nb\n", "a\nb\n"),
    ("a\n   \t% indented\nb\n", "a\nb\n"),
    ("a % trailing\n", "a %\n"),
    ("a%\nb\n", "a%\nb\n"),
    ("50\\% rise\n", "50\\% rise\n"),
    ("50\\% rise % note\n", "50\\% rise %\n"),
    ("a\\\\% even backslashes\n", "a\\\\%\n"),
    ("a\\\\\\% odd backslashes\n", "a\\\\\\% odd backslashes\n"),
    (
        "\\begin{verbatim}\n% kept\nx % kept\n\\end{verbatim} % dropped\n",
        "\\begin{verbatim}\n% kept\nx % kept\n\\end{verbatim} %\n",
    ),
    ("\\begin{verbatim*}\n% kept\n\\end{verbatim*}\n", "\\begin{verbatim*}\n% kept\n\\end{verbatim*}\n"),
    ("\\begin{Verbatim}[numbers=left]\n% kept\n\\end{Verbatim}\n", "\\begin{Verbatim}[numbers=left]\n% kept\n\\end{Verbatim}\n"),
    ("\\begin{lstlisting}[language=C]\nx %= 2;\n\\end{lstlisting}\n", "\\begin{lstlisting}[language=C]\nx %= 2;\n\\end{lstlisting}\n"),
    ("\\begin{minted}{python}\nprint('%d' % 1)\n\\end{minted}\n", "\\begin{minted}{python}\nprint('%d' % 1)\n\\end{minted}\n"),
    ("\\begin{comment}\n% kept\n\\end{comment}\n", "\\begin{comment}\n% kept\n\\end{comment}\n"),
    ("\\begin {verbatim}\n% kept\n\\end{verbatim}\n", "\\begin {verbatim}\n% kept\n\\end{verbatim}\n"),
    ("\\begin{verbatim}%x\\end{verbatim} % y\n", "\\begin{verbatim}%x\\end{verbatim} %\n"),
    ("\\begin{itemize} % note\n\\item a\n", "\\begin{itemize} %\n\\item a\n"),
    ("\\verb|a%b| c % d\n", "\\verb|a%b| c %\n"),
    ("\\verb*+%+ % d\n", "\\verb*+%+ %\n"),
    ("\\url{http://x.org/a%20b} % d\n", "\\url{http://x.org/a%20b} %\n"),
    ("\\href{http://x.org/a%20b}{link} % d\n", "\\href{http://x.org/a%20b}{link} %\n"),
    (
        "% !TeX program = xelatex\n%!TEX root = main.tex\n% private\n\\documentclass{article}\n% !TeX not at the top\n",
        "% !TeX program = xelatex\n%!TEX root = main.tex\n\\documentclass{article}\n",
    ),
    // LX-29: every inline literal prints its `%`.
    ("\\lstinline|50% TODO: x| c % d\n", "\\lstinline|50% TODO: x| c %\n"),
    ("\\lstinline[language=TeX]{50%} c % d\n", "\\lstinline[language=TeX]{50%} c %\n"),
    ("\\lstinline{a{b}% d}\n", "\\lstinline{a{b}%\n"),
    ("\\Verb[fontsize=\\small]|a%b| c % d\n", "\\Verb[fontsize=\\small]|a%b| c %\n"),
    ("\\mintinline{tex}|a%b| c % d\n", "\\mintinline{tex}|a%b| c %\n"),
    ("\\path|a%b| c % d\n", "\\path|a%b| c %\n"),
    ("\\url {http://x.org/a%20b} % d\n", "\\url {http://x.org/a%20b} %\n"),
    ("\\nolinkurl{a%b} % d\n", "\\nolinkurl{a%b} %\n"),
    ("\\verb |a %b| c % d\n", "\\verb |a %b| c %\n"),
    ("\\lstinline|50% unclosed\n% y\nb\n", "\\lstinline|50% unclosed\nb\n"),
    ("\\begin{BVerbatim}\n% kept\n\\end{BVerbatim}\n", "\\begin{BVerbatim}\n% kept\n\\end{BVerbatim}\n"),
    ("a % x\r\n% y\r\nb\r\n", "a %\r\nb\r\n"),
    ("a % x\r% y\rb\r", "a %\rb\r"),
    ("a % no newline", "a %"),
    ("é % ü\n", "é %\n"),
    ("", ""),
];

#[test]
fn strip_comments_handles_tex_edge_cases_and_is_idempotent() {
    for (input, expected) in STRIP_CASES {
        let stripped = strip_comments(input);
        assert_eq!(&stripped, expected, "input {input:?}");
        assert_eq!(strip_comments(&stripped), stripped, "not idempotent for {input:?}");
    }
}

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("pitex-submission-{tag}-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

const MAIN: &str = "% !TeX program = pdflatex
\\documentclass{article}
\\usepackage{graphicx,localpkg} % local package
\\graphicspath{{figs/}}
\\begin{document}
\\input{sections/intro}
\\includegraphics{plot}
\\includegraphics[width=1cm]{photo.jpg}
\\includegraphics{missing-fig}
% \\includegraphics{commented}
\\bibliographystyle{custom}
\\bibliography{refs}
\\end{document}
";

/// A project with build output, an unused figure and a commented-out one.
fn fixture(tag: &str) -> (TempDir, PathBuf) {
    let dir = TempDir::new(tag);
    let write = |path: &str, text: &str| {
        let path = dir.0.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    write("main.tex", MAIN);
    write("sections/intro.tex", "Intro text % private note\n\\includegraphics{diagram}\n");
    write("figs/plot.pdf", "%PDF-1.4 plot");
    write("figs/diagram.png", "PNG diagram");
    write("photo.jpg", "JPG photo");
    write("commented.png", "PNG commented");
    write("unused.png", "PNG unused");
    write("localpkg.sty", "\\ProvidesPackage{localpkg}\n");
    write("custom.bst", "% custom style\n");
    write("refs.bib", "@misc{k, title={K}}\n");
    write("main.bbl", "\\begin{thebibliography}{1}\n\\bibitem{k} K.\n\\end{thebibliography}\n");
    for output in ["main.aux", "main.log", "main.pdf", ".pitex-live/main/main.pdf", ".git/HEAD"] {
        write(output, "output");
    }
    let main = dir.0.join("main.tex");
    (dir, main)
}

fn relative(root: &Path, files: &[PathBuf]) -> Vec<String> {
    let root = std::fs::canonicalize(root).unwrap();
    let mut out: Vec<String> = files
        .iter()
        .map(|f| f.strip_prefix(&root).unwrap().to_string_lossy().replace('\\', "/"))
        .collect();
    out.sort();
    out
}

#[test]
fn submission_inputs_follow_the_include_graph_figures_and_local_styles() {
    let (dir, main) = fixture("inputs");
    let inputs = TeXProjectResolver::new().submission_inputs(&main);
    assert_eq!(
        relative(&dir.0, &inputs.files),
        [
            "custom.bst",
            "figs/diagram.png",
            "figs/plot.pdf",
            "localpkg.sty",
            "main.tex",
            "photo.jpg",
            "refs.bib",
            "sections/intro.tex",
        ]
    );
    assert_eq!(inputs.missing_figures, ["missing-fig"]);
    assert!(
        inputs.missing_inputs.is_empty(),
        "{:?}",
        inputs.missing_inputs
    );
}

#[test]
fn bundle_entries_strip_every_tex_file_without_latexpand() {
    let (dir, main) = fixture("entries");
    let inputs = TeXProjectResolver::new().submission_inputs(&main);
    let layout = layout(&dir.0, &main, &inputs).unwrap();
    let entries: BTreeMap<String, Vec<u8>> =
        bundle_entries(&layout, None, Some(&std::fs::read(dir.0.join("main.bbl")).unwrap()))
            .unwrap()
            .into_iter()
            .map(|(name, member)| (name, member.read().unwrap()))
            .collect();
    let names: Vec<&str> = entries.keys().map(String::as_str).collect();
    assert_eq!(
        names,
        [
            "custom.bst",
            "figs/diagram.png",
            "figs/plot.pdf",
            "localpkg.sty",
            "main.bbl",
            "main.tex",
            "photo.jpg",
            "refs.bib",
            "sections/intro.tex",
        ]
    );
    assert_eq!(entries["main.tex"], strip_comments(MAIN).into_bytes());
    assert_eq!(entries["sections/intro.tex"], b"Intro text %\n\\includegraphics{diagram}\n");
    // Non-TeX files travel byte for byte — a .bst's comments are its own.
    assert_eq!(entries["custom.bst"], b"% custom style\n");
}

/// Unpacks with Python's zipfile (CRC-checked) — `None` when python3 is
/// not installed.
fn read_zip(path: &Path) -> Option<BTreeMap<String, Vec<u8>>> {
    let script = "import sys, zipfile, json\nz = zipfile.ZipFile(sys.argv[1])\nassert z.testzip() is None\n\
                  print(json.dumps({n: list(z.read(n)) for n in z.namelist()}))";
    let output = Command::new("python3").args(["-c", script]).arg(path).output().ok()?;
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let parsed: BTreeMap<String, Vec<u8>> = serde_json::from_slice(&output.stdout).unwrap();
    Some(parsed)
}

#[test]
fn zip_round_trips_through_a_standard_reader() {
    let dir = TempDir::new("zip");
    let binary: Vec<u8> = (0..=255u8).cycle().take(70_000).collect();
    let entries = vec![
        ("main.tex".to_string(), b"\\documentclass{article}\n".to_vec()),
        ("figs/plot.pdf".to_string(), binary.clone()),
        ("résumé.tex".to_string(), "é".as_bytes().to_vec()),
        ("empty.bib".to_string(), Vec::new()),
    ];
    let path = dir.0.join("bundle.zip");
    let members: Vec<(String, Member)> = entries
        .iter()
        .map(|(name, bytes)| (name.clone(), Member::Bytes(bytes.clone())))
        .collect();
    write_zip(&path, &members).unwrap();
    let Some(read) = read_zip(&path) else { return };
    assert_eq!(read, entries.into_iter().collect::<BTreeMap<_, _>>());
    if let Ok(status) = Command::new("unzip").arg("-tq").arg(&path).status() {
        assert!(status.success(), "unzip -t rejected the archive");
    }
}

#[test]
fn export_writes_the_bundle_and_reports_missing_figures() {
    let (dir, main) = fixture("export");
    let zip = dir.0.join("out/main.zip");
    std::fs::create_dir_all(zip.parent().unwrap()).unwrap();
    let report = export(&dir.0, &main, &zip).unwrap();
    assert_eq!(report.missing_figures, ["missing-fig"]);
    let Some(read) = read_zip(&zip) else { return };
    assert_eq!(report.files, read.len());
    let mut expected = vec![
        "custom.bst",
        "figs/diagram.png",
        "figs/plot.pdf",
        "localpkg.sty",
        "main.bbl",
        "main.tex",
        "photo.jpg",
        "refs.bib",
    ];
    if !report.latexpand {
        expected.push("sections/intro.tex");
        expected.sort();
    }
    assert_eq!(read.keys().map(String::as_str).collect::<Vec<_>>(), expected);
    let main_text = String::from_utf8(read["main.tex"].clone()).unwrap();
    assert!(main_text.starts_with("% !TeX program = pdflatex\n"), "{main_text}");
    for leaked in ["private note", "local package", "\\includegraphics{commented}"] {
        assert!(!main_text.contains(leaked), "{leaked:?} leaked into {main_text}");
    }
    if report.latexpand {
        // Flattened: the chapter and the bibliography are inline.
        assert!(main_text.contains("Intro text %\n"), "{main_text}");
        assert!(main_text.contains("\\bibitem{k}"), "{main_text}");
    }
}

/// Writes `sources` in order into a fresh project directory.
fn project(tag: &str, sources: &[(&str, &str)]) -> (TempDir, PathBuf) {
    let dir = TempDir::new(tag);
    for (path, text) in sources {
        let path = dir.0.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    let main = dir.0.join("main.tex");
    (dir, main)
}

/// The text of the PDF that pdfLaTeX makes from an unpacked archive in an
/// empty directory — `None` when the TeX tools are not installed.
fn compiled_text(archive: &BTreeMap<String, Vec<u8>>) -> Option<String> {
    let dir = TempDir::new("compile");
    for (path, bytes) in archive {
        let path = dir.0.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }
    let output = Command::new("pdflatex")
        .args(["-interaction=nonstopmode", "-halt-on-error", "main.tex"])
        .current_dir(&dir.0)
        .output()
        .ok()?;
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stdout));
    let text = Command::new("pdftotext").args(["main.pdf", "-"]).current_dir(&dir.0).output().ok()?;
    Some(String::from_utf8_lossy(&text.stdout).into_owned())
}

#[test]
fn export_keeps_tex_sources_that_latexpand_leaves_referenced() {
    // latexpand exits 0 but expands neither `\subfile` nor the first of two
    // `\input`s on one line, and it never reads style files.
    let cases: [(&str, &str, &[(&str, &str)]); 3] = [
        (
            "subfile",
            "\\documentclass{article}\n\\usepackage{subfiles}\n\\begin{document}\n\\subfile{sections/chapter}\n\\end{document}\n",
            &[(
                "sections/chapter.tex",
                "\\documentclass[../main]{subfiles}\n\\begin{document}\nChapterbody\n\\end{document}\n",
            )],
        ),
        (
            "same-line",
            "\\documentclass{article}\n\\begin{document}\n\\input{one} \\input{two}\n\\end{document}\n",
            &[("one.tex", "Chapterbody\n"), ("two.tex", "Second\n")],
        ),
        (
            "style-input",
            "\\documentclass{article}\n\\usepackage{outer}\n\\begin{document}\n\\body\n\\end{document}\n",
            &[("outer.sty", "\\input{macros}\n"), ("macros.tex", "\\newcommand\\body{Chapterbody}\n")],
        ),
    ];
    for (tag, main_text, others) in cases {
        let (dir, main) = project(tag, others);
        std::fs::write(&main, main_text).unwrap();
        let zip = dir.0.join("out.zip");
        let report = export(&dir.0, &main, &zip).unwrap();
        assert!(!report.latexpand, "{tag}: reported as flattened");
        let Some(read) = read_zip(&zip) else { return };
        for (path, _) in others {
            assert!(read.contains_key(*path), "{tag}: {path} missing from {:?}", read.keys());
        }
        if let Some(text) = compiled_text(&read) {
            assert!(text.contains("Chapterbody"), "{tag}: {text}");
        }
    }
}

#[test]
fn export_follows_local_styles_and_classes_through_their_own_dependencies() {
    let (dir, main) = project(
        "nested-styles",
        &[
            (
                "main.tex",
                "\\documentclass{house}\n\\usepackage{outer,inner}\n\\usepackage{inner}\n\\begin{document}\n\\innertext\n\\end{document}\n",
            ),
            ("house.cls", "\\ProvidesClass{house}\n\\LoadClass{housebase}\n"),
            ("housebase.cls", "\\ProvidesClass{housebase}\n\\LoadClass{article}\n"),
            (
                "outer.sty",
                "\\ProvidesPackage{outer}\n\\RequirePackage{graphicx}\n\\RequirePackage{inner}\n\\newcommand\\logo[1]{\\includegraphics{#1}}\n",
            ),
            ("inner.sty", "\\ProvidesPackage{inner}\n\\RequirePackage{outer}\n\\newcommand\\innertext{Innerbody}\n"),
        ],
    );
    let inputs = TeXProjectResolver::new().submission_inputs(&main);
    assert_eq!(
        relative(&dir.0, &inputs.files),
        [
            "house.cls",
            "housebase.cls",
            "inner.sty",
            "main.tex",
            "outer.sty"
        ]
    );

    let zip = dir.0.join("out.zip");
    let report = export(&dir.0, &main, &zip).unwrap();
    assert!(report.missing_figures.is_empty(), "macro argument reported: {:?}", report.missing_figures);
    let Some(read) = read_zip(&zip) else { return };
    if let Some(text) = compiled_text(&read) {
        assert!(text.contains("Innerbody"), "{text}");
    }
}

#[test]
fn export_refuses_a_bbl_older_than_its_bibliography() {
    use std::time::{Duration, SystemTime};
    let bbl = |title: &str| format!("\\begin{{thebibliography}}{{1}}\n\\bibitem{{k}} {title}.\n\\end{{thebibliography}}\n");
    let (dir, main) = project(
        "stale-bbl",
        &[
            (
                "main.tex",
                "\\documentclass{article}\n\\begin{document}\n\\cite{k}\n\\bibliographystyle{plain}\n\\bibliography{refs}\n\\end{document}\n",
            ),
            ("refs.bib", "@misc{k, title={Correctedtitle}}\n"),
            ("main.bbl", &bbl("Supersededtitle")),
            (".pitex-live/main/main.bbl", &bbl("Supersededtitle")),
            ("out.zip", "previous archive"),
        ],
    );
    let saved = SystemTime::now();
    let set_mtime = |path: &str, time: SystemTime| {
        std::fs::File::options().write(true).open(dir.0.join(path)).unwrap().set_modified(time).unwrap();
    };
    set_mtime("refs.bib", saved);
    set_mtime("main.bbl", saved - Duration::from_secs(60));
    set_mtime(".pitex-live/main/main.bbl", saved - Duration::from_secs(30));
    let zip = dir.0.join("out.zip");

    // No .blg says which program wrote the .bbl, so it cannot be rebuilt.
    let error = export(&dir.0, &main, &zip).unwrap_err();
    assert_eq!(error, ExportError::StaleBibliography("main.bbl".into()));
    for lang in ["en", "ko", "ja", "vi", "es", "ru", "zh-Hans"] {
        let text = pitex_shell::l10n::tr(lang, "submission.stale_bibliography");
        let clean = pitex_shell::l10n::tr(lang, "command.clean");
        assert!(text.contains("%@") && text.contains(&clean), "{lang}: {text}");
    }
    assert_eq!(std::fs::read(&zip).unwrap(), b"previous archive");

    // A live build newer than the bibliography is used over the stale one.
    std::fs::write(dir.0.join(".pitex-live/main/main.bbl"), bbl("Correctedtitle")).unwrap();
    set_mtime(".pitex-live/main/main.bbl", saved + Duration::from_secs(1));
    export(&dir.0, &main, &zip).unwrap();
    let Some(read) = read_zip(&zip) else { return };
    assert_eq!(read["main.bbl"], bbl("Correctedtitle").into_bytes());
    if let Some(text) = compiled_text(&read) {
        assert!(text.contains("Correctedtitle") && !text.contains("Supersededtitle"), "{text}");
    }
}

/// Runs a TeX tool — `None` when it is not installed.
fn run(dir: &Path, tool: &str, args: &[&str]) -> Option<()> {
    let output = Command::new(tool).args(args).current_dir(dir).output().ok()?;
    assert!(output.status.success(), "{tool}: {}", String::from_utf8_lossy(&output.stdout));
    Some(())
}

#[test]
fn export_rebuilds_an_edited_biber_list_after_the_citation_changes() {
    if !Command::new("kpsewhich").arg("biblatex.sty").output().is_ok_and(|o| o.status.success()) {
        return;
    }
    let document = |key| format!(
        "\\documentclass{{article}}\n\\usepackage[backend=biber]{{biblatex}}\n\\addbibresource{{refs.bib}}\n\\begin{{document}}\\cite{{{key}}}\\printbibliography\\end{{document}}\n"
    );
    let (dir, main) = project("changed-cite", &[
        ("main.tex", &document("a")),
        ("refs.bib", "@book{a,author={A. Fox},title={Firsttitle},year={2020}}\n@book{b,author={B. Jay},title={Secondtitle},year={2021}}\n"),
    ]);
    let tex = || run(&dir.0, "pdflatex", &["-no-shell-escape", "-interaction=batchmode", "-halt-on-error", "main.tex"]);
    if tex().is_none() || run(&dir.0, "biber", &["main"]).is_none() {
        return;
    }
    tex().unwrap();
    let bbl = dir.0.join("main.bbl");
    let edited = std::fs::read_to_string(&bbl).unwrap().replace("Firsttitle", "Patchedtitle");
    assert!(edited.contains("Patchedtitle"));
    std::fs::write(&bbl, &edited).unwrap();
    let now = std::time::SystemTime::now();
    for (path, age) in [(dir.0.join("main.blg"), 2), (bbl.clone(), 1)] {
        std::fs::File::options().write(true).open(path).unwrap()
            .set_modified(now - std::time::Duration::from_secs(age)).unwrap();
    }
    let zip = dir.0.join("out.zip");
    for (key, title) in [("a", "Patchedtitle"), ("b", "Secondtitle")] {
        std::fs::write(&main, document(key)).unwrap();
        tex().unwrap();
        export(&dir.0, &main, &zip).unwrap();
        let Some(read) = read_zip(&zip) else { return };
        assert!(String::from_utf8_lossy(&read["main.bbl"]).contains(title));
        assert_eq!(std::fs::read_to_string(&bbl).unwrap(), edited);
    }
}

#[test]
fn export_rebuilds_a_stale_bbl_with_the_program_that_wrote_it() {
    let bibtex = "\\documentclass{article}\n\\begin{document}\n\\include{sections/ch}\n\\bibliographystyle{plain}\n\\bibliography{bib/refs}\n\\end{document}\n";
    let biber = "\\documentclass{article}\n\\usepackage[backend=biber]{biblatex}\n\\addbibresource{bib/refs.bib}\n\\begin{document}\n\\include{sections/ch}\n\\printbibliography\n\\end{document}\n";
    for (tool, main_text) in [("bibtex", bibtex), ("biber", biber)] {
        // Small TeX installations have BibTeX but not biblatex.
        if tool == "biber" && !Command::new("kpsewhich").arg("biblatex.sty").output().is_ok_and(|o| o.status.success()) {
            continue;
        }
        let (dir, main) = project(
            &format!("rebuild-{tool}"),
            &[
                ("main.tex", main_text),
                ("sections/ch.tex", "\\cite{k}\n"),
                ("bib/refs.bib", "@misc{k, author={Ann Author}, title={Supersededtitle}, year={2020}}\n"),
            ],
        );
        // A live build: the outputs are not beside the source.
        let live = ".pitex-live/main";
        std::fs::create_dir_all(dir.0.join(live).join("sections")).unwrap();
        let outdir = format!("-output-directory={live}");
        let Some(()) = run(&dir.0, "pdflatex", &["-interaction=nonstopmode", &outdir, "main.tex"]) else { return };
        let built = dir.0.join(live);
        std::fs::create_dir_all(built.join("bib")).unwrap();
        std::fs::copy(dir.0.join("bib/refs.bib"), built.join("bib/refs.bib")).unwrap();
        if run(&built, tool, &["main"]).is_none() {
            continue;
        }
        let bbl = built.join("main.bbl");
        std::thread::sleep(std::time::Duration::from_millis(50));
        let edited = "@misc{k, author={Ann Author}, title={Correctedtitle}, year={2020}}\n";
        std::fs::write(dir.0.join("bib/refs.bib"), edited).unwrap();

        // An unfinished build may lack citations: its .bbl is not rebuilt.
        let aux = std::fs::read_to_string(built.join("main.aux")).unwrap();
        std::fs::write(built.join("main.aux"), aux.replace("\\gdef \\@abspage@last", "\\relax")).unwrap();
        let zip = dir.0.join("out.zip");
        let stale = std::fs::read(&bbl).unwrap();
        assert_eq!(export(&dir.0, &main, &zip).unwrap_err(), ExportError::StaleBibliography("main.bbl".into()));
        assert_eq!(std::fs::read(&bbl).unwrap(), stale);
        std::fs::write(built.join("main.aux"), aux).unwrap();

        // A .bib that BibTeX rejects leaves the .bbl alone.
        if tool == "bibtex" {
            std::fs::write(dir.0.join("bib/refs.bib"), "@misc{k, title={Broken\n").unwrap();
            assert!(export(&dir.0, &main, &zip).is_err());
            assert_eq!(std::fs::read(&bbl).unwrap(), stale);
            std::fs::write(dir.0.join("bib/refs.bib"), edited).unwrap();
        }

        let project = || {
            let mut files = snapshot(&dir.0);
            files.remove(&zip);
            files
        };
        let before = project();
        export(&dir.0, &main, &zip).unwrap();
        assert_eq!(project(), before, "{tool}: the export wrote into the project");
        let Some(read) = read_zip(&zip) else { return };
        let text = String::from_utf8_lossy(&read["main.bbl"]);
        assert!(text.contains("Correctedtitle") && !text.contains("Supersededtitle"), "{tool}: {text}");

        // Only the time changed, as after switching branches and back.
        std::fs::File::options()
            .write(true)
            .open(dir.0.join("bib/refs.bib"))
            .unwrap()
            .set_modified(std::time::SystemTime::now())
            .unwrap();
        export(&dir.0, &main, &zip).unwrap();
    }
}

/// The text and log of two pdfLaTeX runs on an unpacked archive, so its
/// citations resolve — `None` when the TeX tools are not installed.
fn compiled_twice(archive: &BTreeMap<String, Vec<u8>>) -> Option<(String, String)> {
    let dir = TempDir::new("compile-twice");
    for (path, bytes) in archive {
        let path = dir.0.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }
    for _ in 0..2 {
        run(&dir.0, "pdflatex", &["-interaction=nonstopmode", "-halt-on-error", "main.tex"])?;
    }
    let text = Command::new("pdftotext").args(["main.pdf", "-"]).current_dir(&dir.0).output().ok()?;
    let log = std::fs::read_to_string(dir.0.join("main.log")).unwrap();
    Some((String::from_utf8_lossy(&text.stdout).into_owned(), log))
}

#[test]
fn export_takes_the_citation_set_of_the_current_sources() {
    let (dir, main) = project(
        "citation-set",
        &[
            (
                "main.tex",
                "\\documentclass{article}\n\\begin{document}\n\\input{sections/ch}\n\\bibliographystyle{plain}\n\\bibliography{refs}\n\\end{document}\n",
            ),
            ("sections/ch.tex", "See \\cite{old}.\n"),
            (
                "refs.bib",
                "@misc{old, author={Ann Author}, title={Supersededtitle}, year={2020}}\n@misc{new, author={Ben Author}, title={Currenttitle}, year={2021}}\n",
            ),
            ("out.zip", "previous archive"),
        ],
    );
    let live = dir.0.join(".pitex-live/main");
    std::fs::create_dir_all(&live).unwrap();
    std::fs::copy(dir.0.join("refs.bib"), live.join("refs.bib")).unwrap();
    let pdflatex = |outdir: &str| run(&dir.0, "pdflatex", &["-interaction=nonstopmode", outdir, "main.tex"]);
    // An earlier build beside the source, then a live build, both citing `old`.
    let Some(()) = pdflatex("-output-directory=.") else { return };
    let Some(()) = run(&dir.0, "bibtex", &["main"]) else { return };
    pdflatex("-output-directory=.pitex-live/main").unwrap();
    run(&live, "bibtex", &["main"]).unwrap();
    let (beside, live_bbl) = (dir.0.join("main.bbl"), live.join("main.bbl"));
    std::thread::sleep(std::time::Duration::from_millis(50));
    // Only the citation changes; `new` is already in the unchanged .bib.
    std::fs::write(dir.0.join("sections/ch.tex"), "See \\cite{new}.\n").unwrap();
    let zip = dir.0.join("out.zip");
    let exported = || {
        let Some((text, log)) = read_zip(&zip).as_ref().and_then(compiled_twice) else { return };
        assert!(text.contains("Currenttitle") && !text.contains("Supersededtitle"), "{text}");
        assert!(text.contains("[1]") && !text.contains("[?]"), "{text}");
        assert!(!log.contains("undefined"), "{log}");
    };

    // The control files predate the edit, so they cannot certify a rebuild.
    let stale = std::fs::read(&live_bbl).unwrap();
    assert_eq!(export(&dir.0, &main, &zip).unwrap_err(), ExportError::StaleBibliography("main.bbl".into()));
    assert_eq!(std::fs::read(&zip).unwrap(), b"previous archive");
    assert_eq!(std::fs::read(&live_bbl).unwrap(), stale);

    // A live LaTeX run wrote current control files: they rebuild its .bbl
    // for the bundle.
    pdflatex("-output-directory=.pitex-live/main").unwrap();
    export(&dir.0, &main, &zip).unwrap();
    assert_eq!(std::fs::read(&live_bbl).unwrap(), stale);
    exported();

    // Two outputs newer than every source: the newest wins.
    std::thread::sleep(std::time::Duration::from_millis(50));
    run(&live, "bibtex", &["main"]).unwrap();
    let edited = std::fs::metadata(dir.0.join("sections/ch.tex")).unwrap().modified().unwrap();
    std::fs::File::options().write(true).open(&beside).unwrap().set_modified(edited).unwrap();
    std::fs::write(&zip, "previous archive").unwrap();
    export(&dir.0, &main, &zip).unwrap();
    exported();
}

#[test]
fn export_resolves_the_import_package_by_its_path_rules() {
    let (dir, main) = project(
        "import",
        &[
            (
                "main.tex",
                "\\documentclass{article}\n\\usepackage{import,graphicx}\n\\begin{document}\n\\import{parts/one/}{chapter}\n\\import*{parts/two}{chapter}\n\\end{document}\n",
            ),
            // The import path wins over the main directory, which is the fallback.
            ("parts/one/chapter.tex", "Firstbody \\input{note} \\input{shared}\n\\subimport{deep/}{leaf}\n\\input{sub/plain}\n"),
            ("parts/one/note.tex", "Rightnote\n"),
            ("note.tex", "Wrongnote\n"),
            ("shared.tex", "Sharedbody\n"),
            ("parts/one/deep/leaf.tex", "Leafbody \\input{twig}\n"),
            ("parts/one/deep/twig.tex", "Twigbody\n"),
            // `\subimport` extends the import path, not the including file's directory.
            ("parts/one/sub/plain.tex", "\\subimport{deep}{other}\n"),
            ("parts/one/deep/other.tex", "Otherbody\n"),
            ("parts/one/sub/deep/other.tex", "Wrongother\n"),
            ("parts/two/chapter.tex", "\n\nSecondbody\n% \\import{parts/}{commented}\n"),
            ("parts/commented.tex", "Commented\n"),
        ],
    );
    let zip = dir.0.join("out.zip");
    let report = export(&dir.0, &main, &zip).unwrap();
    assert!(!report.latexpand);
    let Some(read) = read_zip(&zip) else { return };
    assert_eq!(
        read.keys().map(String::as_str).collect::<Vec<_>>(),
        [
            "main.tex",
            "parts/one/chapter.tex",
            "parts/one/deep/leaf.tex",
            "parts/one/deep/other.tex",
            "parts/one/deep/twig.tex",
            "parts/one/note.tex",
            "parts/one/sub/plain.tex",
            "parts/two/chapter.tex",
            "shared.tex",
        ]
    );
    if let Some(text) = compiled_text(&read) {
        for body in ["Firstbody", "Rightnote", "Sharedbody", "Leafbody", "Twigbody", "Otherbody", "Secondbody"] {
            assert!(text.contains(body), "{body} missing from {text}");
        }
    }
}

#[test]
fn submission_inputs_resolve_figures_on_the_import_path() {
    let (dir, main) = project(
        "import-figure",
        &[
            ("main.tex", "\\import{parts/}{chapter}\n\\subimport{./}{loop}\n"),
            ("parts/chapter.tex", "\\input{sub/inner}\n"),
            ("parts/sub/inner.tex", "\\includegraphics{plot}\n"),
            ("parts/plot.pdf", "right"),
            ("plot.pdf", "wrong"),
            ("loop.tex", "\\subimport{./}{loop}\n\\subimport{nowhere/}{loop}\n"),
        ],
    );
    let inputs = TeXProjectResolver::new().submission_inputs(&main);
    assert_eq!(
        relative(&dir.0, &inputs.files),
        ["loop.tex", "main.tex", "parts/chapter.tex", "parts/plot.pdf", "parts/sub/inner.tex"]
    );
    assert!(
        inputs.missing_figures.is_empty(),
        "{:?}",
        inputs.missing_figures
    );
}

#[test]
fn submission_inputs_read_package_lists_broken_by_comments() {
    for newline in ["\n", "\r\n"] {
        let main_text = [
            "\\documentclass{article}",
            "\\usepackage[%",
            "  draft]%",
            "  {% local styles",
            "  first,% note, with } and {",
            "  second%",
            "}",
            "% \\usepackage{third}",
        ]
        .join(newline);
        let (dir, main) = project(
            "comment-list",
            &[("main.tex", &main_text), ("first.sty", ""), ("second.sty", ""), ("third.sty", "")],
        );
        let inputs = TeXProjectResolver::new().submission_inputs(&main);
        assert_eq!(
            relative(&dir.0, &inputs.files),
            ["first.sty", "main.tex", "second.sty"],
            "{newline:?}"
        );
    }
}

#[cfg(unix)]
#[test]
fn write_zip_replaces_existing_archive_atomically() {
    use std::os::unix::fs::MetadataExt;

    let dir = TempDir::new("atomic-zip");
    let dest = dir.0.join("submission.zip");
    let backup = dir.0.join("hardlink-to-old.zip");
    write_zip(
        &dest,
        &[(
            "old.tex".to_string(),
            Member::Bytes(b"old archive\n".to_vec()),
        )],
    )
    .unwrap();
    std::fs::hard_link(&dest, &backup).unwrap();
    let old_ino = std::fs::metadata(&dest).unwrap().ino();

    write_zip(
        &dest,
        &[(
            "new.tex".to_string(),
            Member::Bytes(b"new archive\n".to_vec()),
        )],
    )
    .unwrap();
    let new_ino = std::fs::metadata(&dest).unwrap().ino();
    assert_ne!(new_ino, old_ino, "write_zip must atomically rename a temp file instead of truncating in place");
    let Some(old_read) = read_zip(&backup) else { return };
    assert_eq!(old_read["old.tex"], b"old archive\n");
    let Some(new_read) = read_zip(&dest) else { return };
    assert_eq!(new_read["new.tex"], b"new archive\n");
}

#[test]
fn nested_manuscript_keeps_parent_project_graphics() {
    let dir = TempDir::new("nested-graphics");
    let write = |path: &str, text: &str| {
        let path = dir.0.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    write(
        "paper/main.tex",
        "\\documentclass{article}\n\\usepackage{graphicx}\n\\begin{document}\n\\includegraphics{../plot.pdf}\n\\end{document}\n",
    );
    write("plot.pdf", "%PDF-1.4 root plot");
    let main = dir.0.join("paper/main.tex");
    let zip = dir.0.join("out.zip");

    let report = export(&dir.0, &main, &zip).unwrap();
    assert!(report.missing_figures.is_empty(), "unexpected missing: {:?}", report.missing_figures);
    let Some(read) = read_zip(&zip) else { return };
    assert_eq!(read.keys().map(String::as_str).collect::<Vec<_>>(), ["paper/main.tex", "plot.pdf"]);
    assert_eq!(read["plot.pdf"], b"%PDF-1.4 root plot");
}

#[test]
fn export_never_flattens_files_outside_project_root() {
    let dir = TempDir::new("outside-flatten");
    let secret = dir.0.join("secret_notes.tex");
    std::fs::write(&secret, "TOP SECRET PRIVATE NOTES\n").unwrap();
    // An input outside the project cannot ship, so the export names it and
    // writes nothing rather than a paper that lacks it.
    let refused = |root: &Path, main: &Path, zip: &Path, name: &str| {
        match export(root, main, zip) {
            Err(ExportError::Failed(detail)) => assert!(detail.contains(name), "{detail}"),
            other => panic!("{name}: {other:?}"),
        }
        assert!(!zip.exists(), "{name}: an archive was written");
    };

    // Case 1: relative ../ include outside project root.
    let proj_rel = dir.0.join("proj-rel");
    std::fs::create_dir_all(&proj_rel).unwrap();
    let main_rel = proj_rel.join("main.tex");
    std::fs::write(
        &main_rel,
        "\\documentclass{article}\n\\begin{document}\n\\input{../secret_notes}\n\\end{document}\n",
    )
    .unwrap();
    refused(&proj_rel, &main_rel, &dir.0.join("rel.zip"), "secret_notes");

    // Case 2: absolute include outside project root: TeX's own search finds
    // it, so it is left to the reader like a package, never copied.
    let proj_abs = dir.0.join("proj-abs");
    std::fs::create_dir_all(&proj_abs).unwrap();
    let main_abs = proj_abs.join("main.tex");
    let secret_str = secret.to_string_lossy().replace('\\', "/");
    std::fs::write(
        &main_abs,
        format!("\\documentclass{{article}}\n\\begin{{document}}\n\\input{{{secret_str}}}\n\\end{{document}}\n"),
    )
    .unwrap();
    let zip_abs = dir.0.join("abs.zip");
    if export(&proj_abs, &main_abs, &zip_abs).is_ok() {
        if let Some(read) = read_zip(&zip_abs) {
            for (name, bytes) in &read {
                let text = String::from_utf8_lossy(bytes);
                assert!(
                    !text.contains("TOP SECRET"),
                    "outside absolute file leaked into {name}: {text}"
                );
            }
        }
    }

    // Case 3 (Unix): symlink inside project pointing outside project root.
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let proj_sym = dir.0.join("proj-sym");
        std::fs::create_dir_all(&proj_sym).unwrap();
        symlink(&secret, proj_sym.join("notes.tex")).unwrap();
        let main_sym = proj_sym.join("main.tex");
        std::fs::write(
            &main_sym,
            "\\documentclass{article}\n\\begin{document}\n\\input{notes}\n\\end{document}\n",
        )
        .unwrap();
        refused(&proj_sym, &main_sym, &dir.0.join("sym.zip"), "notes.tex");
    }

    // Case 4: nested chapter attempting ../ traversal relative to main.tex's cwd,
    // and quoted absolute path.
    let proj_nested = dir.0.join("proj-nested");
    std::fs::create_dir_all(proj_nested.join("a/b")).unwrap();
    let main_nested = proj_nested.join("main.tex");
    std::fs::write(
        &main_nested,
        "\\documentclass{article}\n\\begin{document}\n\\input{a/b/ch}\n\\end{document}\n",
    )
    .unwrap();
    std::fs::write(proj_nested.join("a/b/ch.tex"), "\\input{../secret_notes}\n").unwrap();
    refused(
        &proj_nested,
        &main_nested,
        &dir.0.join("nested.zip"),
        "secret_notes",
    );
    // TeX drops the quotes (LX-30): a quoted absolute name is an absolute
    // name, left to TeX like Case 2 and never copied.
    std::fs::write(
        proj_nested.join("a/b/ch.tex"),
        format!("\\input{{\"{secret_str}\"}}\n"),
    )
    .unwrap();
    let zip_quoted = dir.0.join("quoted.zip");
    if export(&proj_nested, &main_nested, &zip_quoted).is_ok() {
        for (name, bytes) in read_zip(&zip_quoted).unwrap_or_default() {
            let text = String::from_utf8_lossy(&bytes);
            assert!(!text.contains("TOP SECRET"), "outside quoted file leaked into {name}: {text}");
        }
    }
}

#[test]
fn unsaved_session_detection_and_flush_updates_exported_bundle() {
    use document_session_core::DocumentMutation;
    use pitex_shell::l10n::tr;
    use pitex_shell::model::{WorkspaceMessage, WorkspaceModel};
    use std::time::Duration;

    for lang in ["en", "ko", "ja", "vi", "es", "ru", "zh-Hans"] {
        for key in ["submission.unsaved_title", "submission.unsaved_detail", "submission.save_and_export"] {
            assert_ne!(tr(lang, key), key, "{lang}: {key} unlocalized");
        }
    }

    let dir = TempDir::new("dirty-export");
    let main = dir.0.join("main.tex");
    let chapter = dir.0.join("chapter.tex");
    std::fs::write(&main, "\\documentclass{article}\n\\begin{document}\n\\input{chapter}\n\\end{document}\n").unwrap();
    std::fs::write(&chapter, "OLD IDENTIFYING TEXT\n").unwrap();

    let mut model = WorkspaceModel::new();
    model.project_url = Some(dir.0.clone());
    model.project_files = vec![main.clone(), chapter.clone()];
    let (tx, rx) = std::sync::mpsc::channel();
    for doc in [&main, &chapter] {
        model.activate_document(doc.clone(), tx.clone());
        match rx.recv_timeout(Duration::from_secs(10)).expect("activation") {
            WorkspaceMessage::ActivateFinished { generation, root, result: Ok(activated) } => {
                assert!(model.finish_activate(generation, root, Ok(activated)).is_some());
            }
            other => panic!("expected ActivateFinished(Ok), got {other:?}"),
        }
    }
    assert!(!model.has_unsaved_sessions());

    // Simulate an unsaved edit in a second open tab / split pane.
    let chapter_session = model
        .registered_sessions
        .iter()
        .find(|s| s.path().raw_value() == "chapter.tex")
        .expect("chapter session")
        .clone();
    let snap = chapter_session.snapshot();
    chapter_session
        .apply(
            DocumentMutation::ReplaceRange {
                utf16_offset: 0,
                utf16_length: "OLD IDENTIFYING TEXT\n".len(),
                text: "ANONYMIZED RESULT\n".into(),
            },
            snap.revision,
        )
        .unwrap();
    assert!(model.has_unsaved_sessions(), "dirty chapter session must be detected before export");

    // Flushing dirty sessions before export writes the updated chapter to disk.
    assert!(model.persist_dirty_sessions().is_none());
    assert!(!model.has_unsaved_sessions());

    let zip = dir.0.join("out.zip");
    export(&dir.0, &main, &zip).unwrap();
    if let Some(read) = read_zip(&zip) {
        let joined: String = read
            .values()
            .map(|b| String::from_utf8_lossy(b).into_owned())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(joined.contains("ANONYMIZED RESULT"), "exported bundle missed flushed edit: {joined}");
        assert!(!joined.contains("OLD IDENTIFYING TEXT"), "stale saved text leaked: {joined}");
    }
}

/// A 1×1 PNG.
const PNG: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52, 0x00, 0x00, 0x00,
    0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f, 0x15, 0xc4, 0x89, 0x00, 0x00, 0x00, 0x0d, 0x49,
    0x44, 0x41, 0x54, 0x78, 0xda, 0x63, 0x64, 0x60, 0xf8, 0x5f, 0x0f, 0x00, 0x02, 0x87, 0x01, 0x80, 0xeb, 0x47, 0xba,
    0x92, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
];

#[test]
fn export_picks_the_figure_suffix_the_build_picks_across_the_graphics_path() {
    // A PDF whose text shows in the PDF that includes it; a stand-in
    // when the TeX tools are not installed.
    let figure = TempDir::new("figure");
    std::fs::write(figure.0.join("fig.tex"), "\\documentclass{article}\n\\pagestyle{empty}\n\\begin{document}\nCurrentfigure\n\\end{document}\n").unwrap();
    let compiled = run(&figure.0, "pdflatex", &["-interaction=nonstopmode", "fig.tex"]).is_some();
    let pdf = if compiled { std::fs::read(figure.0.join("fig.pdf")).unwrap() } else { b"%PDF-1.4 current".to_vec() };

    for (name, kept, dropped) in [("plot", "files/plot.pdf", "plot.png"), ("plot.png", "plot.png", "files/plot.pdf")] {
        let main_text = format!(
            "\\documentclass{{article}}\n\\usepackage{{graphicx}}\n\\graphicspath{{{{files/}}}}\n\\begin{{document}}\n\\includegraphics[width=2cm]{{{name}}}\n\\end{{document}}\n"
        );
        let (dir, main) = project("figure-suffix", &[("main.tex", &main_text)]);
        std::fs::write(dir.0.join("plot.png"), PNG).unwrap();
        std::fs::create_dir_all(dir.0.join("files")).unwrap();
        std::fs::write(dir.0.join("files/plot.pdf"), &pdf).unwrap();
        let zip = dir.0.join("out.zip");
        let report = export(&dir.0, &main, &zip).unwrap();
        assert!(report.missing_figures.is_empty(), "{name}: {:?}", report.missing_figures);
        let Some(read) = read_zip(&zip) else { return };
        assert!(read.contains_key(kept) && !read.contains_key(dropped), "{name}: {:?}", read.keys());
        if compiled {
            let text = compiled_text(&read).unwrap();
            assert_eq!(text.contains("Currentfigure"), kept.ends_with(".pdf"), "{name}: {text}");
        }
    }
}

#[test]
fn export_refuses_a_bbl_older_than_a_package_or_input_that_cites() {
    let main_text = |load: &str| {
        format!("\\documentclass{{article}}\n{load}\n\\begin{{document}}\nSee \\paperref.\n\\bibliographystyle{{plain}}\n\\bibliography{{refs}}\n\\end{{document}}\n")
    };
    let cases = [
        ("paper.sty", "\\ProvidesPackage{paper}\n", main_text("\\usepackage{paper}")),
        ("macros.ins", "", main_text("\\input{macros.ins}")),
    ];
    for (macros, header, main_text) in cases {
        let cite = |key: &str| format!("{header}\\newcommand\\paperref{{\\cite{{{key}}}}}\n");
        let (dir, main) = project(
            "macro-citation",
            &[
                ("main.tex", &main_text),
                (macros, &cite("old")),
                (
                    "refs.bib",
                    "@misc{old, author={Ann Author}, title={Supersededtitle}, year={2020}}\n@misc{new, author={Ben Author}, title={Currenttitle}, year={2021}}\n",
                ),
                ("out.zip", "previous archive"),
            ],
        );
        let pdflatex = || run(&dir.0, "pdflatex", &["-interaction=nonstopmode", "main.tex"]);
        let Some(()) = pdflatex() else { return };
        let Some(()) = run(&dir.0, "bibtex", &["main"]) else { return };
        std::thread::sleep(std::time::Duration::from_millis(50));
        // Only the macro changes; `new` is already in the unchanged .bib.
        std::fs::write(dir.0.join(macros), cite("new")).unwrap();
        let (zip, bbl) = (dir.0.join("out.zip"), dir.0.join("main.bbl"));

        // The control files predate the edit, so they cannot certify a rebuild.
        let stale = std::fs::read(&bbl).unwrap();
        assert_eq!(export(&dir.0, &main, &zip).unwrap_err(), ExportError::StaleBibliography("main.bbl".into()), "{macros}");
        assert_eq!(std::fs::read(&zip).unwrap(), b"previous archive", "{macros}");
        assert_eq!(std::fs::read(&bbl).unwrap(), stale, "{macros}");

        // A LaTeX run wrote current control files: they rebuild the .bbl.
        pdflatex().unwrap();
        export(&dir.0, &main, &zip).unwrap();
        let (text, log) = compiled_twice(&read_zip(&zip).unwrap()).unwrap();
        assert!(text.contains("Currenttitle") && !text.contains("Supersededtitle"), "{macros}: {text}");
        assert!(text.contains("[1]") && !text.contains("[?]"), "{macros}: {text}");
        assert!(!log.contains("undefined"), "{macros}: {log}");
    }
}

#[test]
fn export_keeps_the_previous_archive_when_main_disappears() {
    let (dir, main) = project("main-gone", &[("main.tex", "\\documentclass{article}\n\\begin{document}\nBody\n\\end{document}\n")]);
    let zip = dir.0.join("out.zip");
    export(&dir.0, &main, &zip).unwrap();
    let previous = std::fs::read(&zip).unwrap();

    // Moved while the destination chooser was open.
    std::fs::rename(&main, dir.0.join("moved.tex")).unwrap();
    match export(&dir.0, &main, &zip) {
        Err(ExportError::Failed(detail)) => assert!(detail.contains("main.tex"), "{detail}"),
        other => panic!("{other:?}"),
    }
    assert_eq!(std::fs::read(&zip).unwrap(), previous);

    // A resolved input that cannot be read is named, not left out.
    std::fs::rename(dir.0.join("moved.tex"), &main).unwrap();
    let gone = dir.0.join("gone.tex");
    let inputs = SubmissionInputs {
        files: vec![main.clone(), gone],
        sources: vec![main.clone()],
        ..Default::default()
    };
    match layout(&dir.0, &main, &inputs) {
        Err(ExportError::Failed(detail)) => assert!(detail.contains("gone.tex"), "{detail}"),
        other => panic!("{other:?}"),
    }
}

/// A one-page PDF that shows `text` where a paper includes it, and whether
/// pdfLaTeX made it; a stand-in otherwise.
fn text_pdf(text: &str) -> (Vec<u8>, bool) {
    let dir = TempDir::new("text-pdf");
    let source = format!("\\documentclass{{article}}\n\\pagestyle{{empty}}\n\\begin{{document}}\n{text}\n\\end{{document}}\n");
    std::fs::write(dir.0.join("fig.tex"), source).unwrap();
    match run(&dir.0, "pdflatex", &["-interaction=nonstopmode", "fig.tex"]) {
        Some(()) => (std::fs::read(dir.0.join("fig.pdf")).unwrap(), true),
        None => (format!("%PDF-1.4 {text}").into_bytes(), false),
    }
}

#[test]
fn export_follows_conditional_inputs_and_keeps_absent_ones_optional() {
    let (dir, main) = project(
        "conditional",
        &[
            (
                "main.tex",
                "\\documentclass{article}\n\\begin{document}\n\\InputIfFileExists{chapter.tex}{}{Missingchapter}\n\\InputIfFileExists{optional}{}{Fallbacktext}\n\\IfFileExists{flag.tex}{Flagon}{Flagoff}\n\\end{document}\n",
            ),
            ("chapter.tex", "Chapterbody \\input{sections/inner}\n"),
            ("sections/inner.tex", "Innerbody\n"),
            ("flag.tex", "% a marker\n"),
        ],
    );
    let zip = dir.0.join("out.zip");
    let report = export(&dir.0, &main, &zip).unwrap();
    assert!(
        !report.latexpand,
        "latexpand leaves \\InputIfFileExists in place"
    );
    let Some(read) = read_zip(&zip) else { return };
    for path in ["chapter.tex", "sections/inner.tex", "flag.tex"] {
        assert!(
            read.contains_key(path),
            "{path} missing from {:?}",
            read.keys()
        );
    }
    if let Some(text) = compiled_text(&read) {
        for shown in ["Chapterbody", "Innerbody", "Fallbacktext", "Flagon"] {
            assert!(text.contains(shown), "{shown} missing from {text}");
        }
        assert!(
            !text.contains("Missingchapter") && !text.contains("Flagoff"),
            "{text}"
        );
    }
}

#[test]
fn export_refuses_a_missing_required_input_and_keeps_the_previous_archive() {
    let main_text = "\\documentclass{article}\n\\begin{document}\n\\input{chapters/gone}\n\\InputIfFileExists{optional}{}{Fallbacktext}\n\\IfFileExists{draft.tex}{\\input{draft}}{}\n\\begin{verbatim}\n\\input chapters/shown\n\\end{verbatim}\n\\verb|\\input chapters/inline|\n\\end{document}\n";
    let (dir, main) = project(
        "missing-input",
        &[
            ("main.tex", main_text),
            ("chapters/gone.tex", "Necessaryparagraph\n"),
        ],
    );
    let zip = dir.0.join("out.zip");
    export(&dir.0, &main, &zip).unwrap();
    let previous = std::fs::read(&zip).unwrap();
    if let Some(text) = read_zip(&zip).as_ref().and_then(compiled_text) {
        assert!(
            text.contains("Necessaryparagraph") && text.contains("Fallbacktext"),
            "{text}"
        );
    }

    // Moved while the destination chooser was open.
    std::fs::rename(dir.0.join("chapters/gone.tex"), dir.0.join("elsewhere.tex")).unwrap();
    match export(&dir.0, &main, &zip) {
        Err(ExportError::Failed(detail)) => assert!(detail.contains("chapters/gone"), "{detail}"),
        other => panic!("{other:?}"),
    }
    assert_eq!(std::fs::read(&zip).unwrap(), previous);

    for (tag, line) in [
        ("include", "\\include{chapters/gone}"),
        ("primitive", "\\input chapters/gone "),
        ("import", "\\import{chapters/}{gone}"),
        ("subfile", "\\subfile{chapters/gone}"),
        ("nested", "\\input{chapters/present}"),
    ] {
        let main_text =
            format!("\\documentclass{{article}}\n\\begin{{document}}\n{line}\n\\end{{document}}\n");
        let (dir, main) = project(
            tag,
            &[
                ("main.tex", &main_text),
                ("chapters/present.tex", "\\input{chapters/gone}\n"),
            ],
        );
        match export(&dir.0, &main, &dir.0.join("out.zip")) {
            Err(ExportError::Failed(detail)) => {
                assert!(detail.contains("chapters/gone"), "{tag}: {detail}")
            }
            other => panic!("{tag}: {other:?}"),
        }
    }

    // A bare name may come from TeX's own tree; only TeX can tell.
    if Command::new("kpsewhich")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
    {
        let bare = "\\documentclass{article}\n\\input{glyphtounicode}\n\\begin{document}\n\\input{gone}\n\\end{document}\n";
        let (dir, main) = project("bare-input", &[("main.tex", bare)]);
        match export(&dir.0, &main, &dir.0.join("out.zip")) {
            Err(ExportError::Failed(detail)) => assert!(
                detail.contains("gone") && !detail.contains("glyphtounicode"),
                "{detail}"
            ),
            other => panic!("{other:?}"),
        }
    }
}

#[test]
fn export_keeps_the_figure_each_graphics_path_can_pick() {
    let (first, compiled) = text_pdf("Firstfigure");
    let (second, _) = text_pdf("Secondfigure");
    let (dir, main) = project(
        "graphics-scopes",
        &[
            (
                "main.tex",
                "\\documentclass{article}\n\\usepackage{graphicx}\n\\begin{document}\n\\input{first}\n\\input{second}\n\\end{document}\n",
            ),
            ("first.tex", "\\graphicspath{{A/}}\\includegraphics[width=2cm]{plot}\n\n"),
            ("second.tex", "\\graphicspath{{B/}}\\includegraphics[width=2cm]{plot}\n"),
        ],
    );
    for (path, bytes) in [("A/plot.pdf", &first), ("B/plot.pdf", &second)] {
        std::fs::create_dir_all(dir.0.join(path).parent().unwrap()).unwrap();
        std::fs::write(dir.0.join(path), bytes).unwrap();
    }
    let zip = dir.0.join("out.zip");
    let report = export(&dir.0, &main, &zip).unwrap();
    assert!(
        report.missing_figures.is_empty(),
        "{:?}",
        report.missing_figures
    );
    let Some(read) = read_zip(&zip) else { return };
    assert!(
        read.contains_key("A/plot.pdf") && read.contains_key("B/plot.pdf"),
        "{:?}",
        read.keys()
    );
    if compiled {
        let text = compiled_text(&read).unwrap();
        assert!(
            text.contains("Firstfigure") && text.contains("Secondfigure"),
            "{text}"
        );
    }

    // A chapter's own directory is not on the graphics path: a namesake there
    // does not stand in for the figure the build takes.
    let (expected, _) = text_pdf("Expectedfigure");
    let (namesake, _) = text_pdf("Namesakefigure");
    let (dir, main) = project(
        "graphics-namesake",
        &[
            (
                "main.tex",
                "\\documentclass{article}\n\\usepackage{graphicx}\n\\graphicspath{{correct/}}\n\\begin{document}\n\\input{a/section}\n\\end{document}\n",
            ),
            ("a/section.tex", "\\includegraphics[width=2cm]{plot}\n"),
        ],
    );
    for (path, bytes) in [("correct/plot.pdf", &expected), ("a/plot.pdf", &namesake)] {
        std::fs::create_dir_all(dir.0.join(path).parent().unwrap()).unwrap();
        std::fs::write(dir.0.join(path), bytes).unwrap();
    }
    let zip = dir.0.join("out.zip");
    export(&dir.0, &main, &zip).unwrap();
    let Some(read) = read_zip(&zip) else { return };
    assert!(read.contains_key("correct/plot.pdf"), "{:?}", read.keys());
    if compiled {
        let text = compiled_text(&read).unwrap();
        assert!(
            text.contains("Expectedfigure") && !text.contains("Namesakefigure"),
            "{text}"
        );
    }
}

#[cfg(unix)]
#[test]
fn export_ships_linked_files_under_the_names_the_paper_reads() {
    use std::os::unix::fs::symlink;
    let (figure, compiled) = text_pdf("Linkedfigure");
    let main_text = "\\documentclass{article}\n\\usepackage{graphicx}\n\\begin{document}\n\\input{alias}\n\\input{chapters/real}\n\\includegraphics[width=2cm]{current}\n\\includegraphics[width=2cm]{latest.pdf}\n\\includegraphics[width=2cm]{shelf/plot}\n\\end{document}\n";
    let (dir, main) = project(
        "linked-names",
        &[
            ("main.tex", main_text),
            ("chapters/real.tex", "Chapterbody\n"),
        ],
    );
    std::fs::create_dir_all(dir.0.join("A")).unwrap();
    std::fs::write(dir.0.join("A/plot.pdf"), &figure).unwrap();
    symlink("A/plot.pdf", dir.0.join("current.pdf")).unwrap();
    symlink("A/plot.pdf", dir.0.join("latest.pdf")).unwrap();
    symlink("A", dir.0.join("shelf")).unwrap();
    symlink("chapters/real.tex", dir.0.join("alias.tex")).unwrap();
    let figures = ["current.pdf", "latest.pdf", "shelf/plot.pdf"];

    // Direct: every file under its own name.
    let inputs = TeXProjectResolver::new().submission_inputs(&main);
    let entries = bundle_entries(&layout(&dir.0, &main, &inputs).unwrap(), None, None).unwrap();
    let direct = dir.0.join("direct.zip");
    write_zip(&direct, &entries).unwrap();
    // Flattened when latexpand is installed.
    let flattened = dir.0.join("flattened.zip");
    let report = export(&dir.0, &main, &flattened).unwrap();
    assert!(
        report.missing_figures.is_empty(),
        "{:?}",
        report.missing_figures
    );
    for zip in [&direct, &flattened] {
        let Some(read) = read_zip(zip) else { return };
        for path in figures {
            assert_eq!(read.get(path), Some(&figure), "{path} in {:?}", read.keys());
        }
        if zip == &direct || !report.latexpand {
            assert!(
                read.contains_key("alias.tex") && read.contains_key("chapters/real.tex"),
                "{:?}",
                read.keys()
            );
        }
        if compiled {
            let text = compiled_text(&read).unwrap();
            assert_eq!(text.matches("Chapterbody").count(), 2, "{text}");
            assert!(text.contains("Linkedfigure"), "{text}");
        }
    }

    // A link out of the project is reported, and its bytes stay out.
    let outside = TempDir::new("linked-outside");
    std::fs::write(outside.0.join("private.pdf"), b"%PDF-1.4 private figure").unwrap();
    let main_text = "\\documentclass{article}\n\\usepackage{graphicx}\n\\begin{document}\n\\includegraphics{current}\n\\includegraphics{escape}\n\\end{document}\n";
    std::fs::write(&main, main_text).unwrap();
    symlink(outside.0.join("private.pdf"), dir.0.join("escape.pdf")).unwrap();
    let zip = dir.0.join("outside.zip");
    let report = export(&dir.0, &main, &zip).unwrap();
    assert_eq!(report.missing_figures, ["escape.pdf"]);
    let Some(read) = read_zip(&zip) else { return };
    assert!(
        read.contains_key("current.pdf") && !read.contains_key("escape.pdf"),
        "{:?}",
        read.keys()
    );
    assert!(read
        .values()
        .all(|bytes| bytes.as_slice() != b"%PDF-1.4 private figure"));
}

#[cfg(unix)]
#[test]
fn export_skips_a_figure_that_is_a_fifo() {
    let (dir, main) = project(
        "fifo-figure",
        &[("main.tex", "\\documentclass{article}\n\\usepackage{graphicx}\n\\begin{document}\n\\includegraphics{pipe}\n\\end{document}\n")],
    );
    assert!(Command::new("mkfifo")
        .arg(dir.0.join("pipe.pdf"))
        .status()
        .unwrap()
        .success());
    let (tx, rx) = std::sync::mpsc::channel();
    let (root, zip) = (dir.0.clone(), dir.0.join("out.zip"));
    std::thread::spawn(move || {
        let _ = tx.send(export(&root, &main, &zip));
    });
    let report = rx
        .recv_timeout(std::time::Duration::from_secs(20))
        .expect("export waited for a FIFO writer")
        .unwrap();
    assert_eq!(report.missing_figures, ["pipe"]);
}

/// The rename needs only the folder's permission, so a read-only archive is
/// refused before anything is written, as the store's checked replace does.
#[cfg(unix)]
#[test]
fn write_zip_refuses_an_archive_the_user_cannot_write() {
    use std::os::unix::fs::PermissionsExt;
    let dir = TempDir::new("zip-read-only");
    let dest = dir.0.join("bundle.zip");
    std::fs::write(&dest, b"kept").unwrap();
    std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(0o444)).unwrap();
    if std::fs::OpenOptions::new().write(true).open(&dest).is_ok() {
        return; // root writes any file
    }
    let entries = [("new.tex".to_string(), Member::Bytes(b"new\n".to_vec()))];
    let error = write_zip(&dest, &entries).unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied, "{error}");
    assert_eq!(std::fs::read(&dest).unwrap(), b"kept");
    assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 1, "a temporary archive was left behind");
}

#[test]
fn write_zip_keeps_the_previous_archive_when_a_member_cannot_be_read() {
    let dir = TempDir::new("zip-rollback");
    let dest = dir.0.join("bundle.zip");
    write_zip(
        &dest,
        &[(
            "old.tex".to_string(),
            Member::Bytes(b"old archive\n".to_vec()),
        )],
    )
    .unwrap();
    let previous = std::fs::read(&dest).unwrap();
    std::fs::write(dir.0.join("first.pdf"), b"first").unwrap();
    let entries = [
        (
            "first.pdf".to_string(),
            Member::File(dir.0.join("first.pdf")),
        ),
        ("gone.pdf".to_string(), Member::File(dir.0.join("gone.pdf"))),
    ];
    let error = write_zip(&dest, &entries).unwrap_err();
    assert!(error.to_string().contains("gone.pdf"), "{error}");
    assert_eq!(std::fs::read(&dest).unwrap(), previous);
    let mut left: Vec<String> = std::fs::read_dir(&dir.0)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    left.sort();
    assert_eq!(
        left,
        ["bundle.zip", "first.pdf"],
        "a partial archive was left behind"
    );
}

/// Peak resident memory of an export whose figures are incompressible: it
/// must not grow with the number of figures, only with the largest one.
/// Each export runs in a fresh process, this test run again with `PROBE` set.
#[cfg(target_os = "linux")]
#[test]
fn export_memory_tracks_one_member_not_the_bundle() {
    const PROBE: &str = "PITEX_EXPORT_MEMORY_PROBE";
    const FIGURE: usize = 1 << 20;
    if let Some(dir) = std::env::var_os(PROBE) {
        let dir = PathBuf::from(dir);
        let report = export(&dir, &dir.join("main.tex"), &dir.join("out.zip")).unwrap();
        let status = std::fs::read_to_string("/proc/self/status").unwrap();
        let peak = status
            .lines()
            .find_map(|l| l.strip_prefix("VmHWM:"))
            .unwrap()
            .trim()
            .trim_end_matches("kB")
            .trim()
            .to_string();
        println!("export-probe files={} peak_kib={peak}", report.files);
        return;
    }
    let peak_kib = |count: usize| -> u64 {
        let body: String = (0..count)
            .map(|i| format!("\\includegraphics{{fig{i}}}\n"))
            .collect();
        let main_text = format!("\\documentclass{{article}}\n\\usepackage{{graphicx}}\n\\begin{{document}}\n{body}\\end{{document}}\n");
        let (dir, _) = project("memory", &[("main.tex", &main_text)]);
        let mut state = 0x9e37_79b9_7f4a_7c15_u64;
        for i in 0..count {
            let bytes: Vec<u8> = (0..FIGURE)
                .map(|_| {
                    state ^= state << 13;
                    state ^= state >> 7;
                    state ^= state << 17;
                    (state >> 32) as u8
                })
                .collect();
            std::fs::write(dir.0.join(format!("fig{i}.pdf")), bytes).unwrap();
        }
        let output = Command::new(std::env::current_exe().unwrap())
            .args([
                "export_memory_tracks_one_member_not_the_bundle",
                "--exact",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(PROBE, &dir.0)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        let Some(line) = stdout
            .lines()
            .find_map(|l| Some(l.split_once("export-probe ")?.1))
        else {
            panic!("{stdout}{}", String::from_utf8_lossy(&output.stderr));
        };
        assert!(line.starts_with(&format!("files={} ", count + 1)), "{line}");
        let script = "import sys, zipfile\nz = zipfile.ZipFile(sys.argv[1])\nassert z.testzip() is None\nprint(len(z.namelist()))";
        if let Ok(check) = Command::new("python3")
            .args(["-c", script])
            .arg(dir.0.join("out.zip"))
            .output()
        {
            assert!(
                check.status.success(),
                "{}",
                String::from_utf8_lossy(&check.stderr)
            );
            assert_eq!(
                String::from_utf8_lossy(&check.stdout).trim(),
                (count + 1).to_string()
            );
        }
        line.rsplit('=').next().unwrap().parse().unwrap()
    };
    let (few, many) = (peak_kib(8), peak_kib(32));
    // Holding every figure, raw and compressed, would add twice 24 MiB.
    assert!(
        many < few + 8 * 1024,
        "peak {few} KiB with 8 figures, {many} KiB with 32"
    );
}

/// R20D-16: a source in Latin-1 is read for the files it names and ships as its
/// exact bytes, comments too. One TeX cannot read as text stops the export.
#[test]
fn export_ships_a_source_that_is_not_utf8_as_its_exact_bytes() {
    let (dir, main) = project(
        "non-utf8",
        &[
            ("main.tex", "\\documentclass{article}\n\\usepackage[latin1]{inputenc}\n\\usepackage{old}\n\\begin{document}\n\\input{chapter}\n\\input{child} % note\n\\end{document}\n"),
            ("child.tex", "\\begin{code}\n% Childtext\n\\end{code}\n"),
            ("grand.tex", "Grandtext\n"),
        ],
    );
    let chapter = b"Caf\xe9 % Latin-1\n\\input{grand}\n\\iffalse dead \\fi\n";
    let style = b"% Universit\xe9\n\\RequirePackage{fancyvrb}\n\\DefineVerbatimEnvironment{code}{Verbatim}{}\n";
    std::fs::write(dir.0.join("chapter.tex"), chapter).unwrap();
    std::fs::write(dir.0.join("old.sty"), style).unwrap();
    let inputs = TeXProjectResolver::new().submission_inputs(&main);
    assert!(inputs.unreadable_sources.is_empty(), "{inputs:?}");
    let zip = dir.0.join("out.zip");
    let report = export(&dir.0, &main, &zip).unwrap();
    assert_eq!((report.kept_comments, report.commented_files), (1, vec!["chapter.tex".to_string()]));
    assert_eq!(report.kept_text, ["chapter.tex"]);
    if let Some(read) = read_zip(&zip) {
        assert_eq!(read["chapter.tex"], chapter);
        assert_eq!(read["old.sty"], style);
        assert_eq!(read["child.tex"], std::fs::read(dir.0.join("child.tex")).unwrap(), "old.sty declares `code`");
        assert!(read.contains_key("grand.tex") && !String::from_utf8_lossy(&read["main.tex"]).contains("note"));
        if let Some(text) = compiled_text(&read) {
            assert!(text.contains("Caf") && text.contains("% Childtext") && text.contains("Grandtext"), "{text}");
        }
    }

    // UTF-16 names nothing the scan can read.
    std::fs::write(dir.0.join("chapter.tex"), b"\\\0i\0n\0").unwrap();
    std::fs::write(&zip, b"previous").unwrap();
    match export(&dir.0, &main, &zip) {
        Err(ExportError::Failed(detail)) => assert!(detail.contains("chapter.tex"), "{detail}"),
        other => panic!("{other:?}"),
    }
    assert_eq!(std::fs::read(&zip).unwrap(), b"previous");

    // A `.tex` member that turned undecodable after discovery is refused
    // too, never shipped through a lossy decode.
    std::fs::write(dir.0.join("chapter.tex"), chapter).unwrap();
    let bad = dir.0.join("chapter.tex");
    let error = write_zip(&zip, &[("chapter.tex".into(), Member::Tex(bad))]).unwrap_err();
    assert!(error.to_string().contains("chapter.tex"), "{error}");
    assert_eq!(std::fs::read(&zip).unwrap(), b"previous");
}

/// graphicx never searches the including file's own folder: a namesake there
/// with an earlier suffix must not displace the figure the build reads, but
/// is still kept when the build's path has none.
#[test]
fn submission_inputs_try_the_including_folder_only_after_the_graphics_path() {
    let main_text = "\\documentclass{article}\n\\usepackage{graphicx}\n\\begin{document}\n\\input{chapters/ch1}\n\\end{document}\n";
    let (dir, main) = project(
        "figure-parent",
        &[
            ("main.tex", main_text),
            ("chapters/ch1.tex", "\\includegraphics{plot}\n\\includegraphics{local}\n"),
            ("plot.png", "PNG main"),
            ("chapters/plot.pdf", "%PDF chapter namesake"),
            ("chapters/local.pdf", "%PDF only here"),
        ],
    );
    let inputs = TeXProjectResolver::new().submission_inputs(&main);
    assert_eq!(
        relative(&dir.0, &inputs.files),
        ["chapters/ch1.tex", "chapters/local.pdf", "main.tex", "plot.png"]
    );
    assert!(inputs.missing_figures.is_empty(), "{:?}", inputs.missing_figures);
}

/// Listings, verbatim inputs, included PDF pages and SVGs are files the
/// build reads: they ship, and a missing one is reported, not left out.
#[test]
fn submission_inputs_collect_listings_pages_and_local_biblatex_styles() {
    let main_text = "\\documentclass{article}\n\
\\usepackage[backend=biber, style=mystyle]{biblatex}\n\
\\newcommand{\\code}[1]{\\lstinputlisting{#1}}\n\
\\begin{document}\n\
\\lstinputlisting[language=Python]{code/a.py}\n\
\\inputminted[linenos]{python}{code/b.py}\n\
\\verbatiminput{notes.txt}\n\
\\VerbatimInput[frame=single]{run}\n\
\\includepdf[pages=-]{paper}\n\
\\includesvg[width=2cm]{diagram}\n\
% \\lstinputlisting{commented.py}\n\
\\includepdf{absent}\n\
\\end{document}\n";
    let (dir, main) = project(
        "resources",
        &[
            ("main.tex", main_text),
            ("code/a.py", "print('a')\n"),
            ("code/b.py", "print('b')\n"),
            ("notes.txt", "notes\n"),
            ("run", "plain log\n"),
            ("figs/paper.pdf", "%PDF misplaced"),
            ("paper.pdf", "%PDF paper"),
            ("diagram.svg", "<svg/>"),
            ("mystyle.bbx", "\\ProvidesFile{mystyle.bbx}\n"),
            ("mystyle.cbx", "\\ProvidesFile{mystyle.cbx}\n"),
        ],
    );
    let inputs = TeXProjectResolver::new().submission_inputs(&main);
    assert_eq!(
        relative(&dir.0, &inputs.files),
        [
            "code/a.py",
            "code/b.py",
            "diagram.svg",
            "main.tex",
            "mystyle.bbx",
            "mystyle.cbx",
            "notes.txt",
            "paper.pdf",
            "run",
        ]
    );
    assert!(inputs.missing_inputs.is_empty(), "{:?}", inputs.missing_inputs);
    assert_eq!(inputs.missing_figures, ["absent"]);

    for (tag, line) in [
        ("listing", "\\lstinputlisting{code/gone.py}"),
        ("minted", "\\inputminted{python}{code/gone.py}"),
        ("verbatim", "\\verbatiminput{code/gone.py}"),
    ] {
        let main_text =
            format!("\\documentclass{{article}}\n\\begin{{document}}\n{line}\n\\end{{document}}\n");
        let (dir, main) = project(tag, &[("main.tex", &main_text)]);
        let zip = dir.0.join("out.zip");
        match export(&dir.0, &main, &zip) {
            Err(ExportError::Failed(detail)) => assert!(detail.contains("code/gone.py"), "{tag}: {detail}"),
            other => panic!("{tag}: {other:?}"),
        }
        assert!(!zip.exists(), "{tag}");
    }
}

/// LX-29: an inline listing's printed `%` and a printed `\input` survive
/// export: the archive compiles in an empty directory and prints them.
#[test]
fn export_keeps_inline_literals_whole() {
    for (tag, body, shown) in [
        ("lstinline-percent", "\\lstinline|50% TODO: literal after| tail\n", "50% TODO: literal after"),
        ("lstinline-input", "\\lstinline|\\input{demo}| tail\n", "\\input{demo}"),
        ("path-percent", "\\path{a/50%b} tail % real comment\n", "a/50%b"),
        ("url-spaced", "\\url {x/50%b} tail\n", "x/50%b"),
    ] {
        let main_text = format!(
            "\\documentclass{{article}}\n\\usepackage{{listings,url}}\n\\begin{{document}}\n{body}\\end{{document}}\n"
        );
        let (dir, main) = project(tag, &[("main.tex", &main_text)]);
        let zip = dir.0.join("out.zip");
        let report = export(&dir.0, &main, &zip).unwrap_or_else(|e| panic!("{tag}: {e:?}"));
        assert_eq!(report.files, 1, "{tag}");
        let Some(read) = read_zip(&zip) else { return };
        let main_member = String::from_utf8(read["main.tex"].clone()).unwrap();
        assert!(main_member.contains(body.split(" tail").next().unwrap()), "{tag}: {main_member}");
        assert!(!main_member.contains("real comment"), "{tag}: {main_member}");
        if let Some(text) = compiled_text(&read) {
            assert!(text.contains(shown), "{tag}: {text}");
        }
    }
}

/// LX-29 discovery: a command printed by an inline literal names no file,
/// and a printed `%` hides none of the real commands after it.
#[test]
fn submission_inputs_skip_printed_commands_and_see_past_printed_percents() {
    let (dir, main) = project(
        "literal-discovery",
        &[
            (
                "main.tex",
                "\\documentclass{article}\n\\begin{document}\n\\lstinline|\\input{ghost}| \\Verb+\\includegraphics{ghostfig}+ \\path{\\subfile{ghostsub}}\n\\lstinline|50%| \\includegraphics{fig} \\subfile{sub} \\bibliography{refs}\n\\end{document}\n",
            ),
            ("fig.png", "PNG"),
            ("sub.tex", "Sub\n"),
            ("refs.bib", "@misc{k, title={K}}\n"),
        ],
    );
    let inputs = TeXProjectResolver::new().submission_inputs(&main);
    assert!(inputs.missing_inputs.is_empty(), "{:?}", inputs.missing_inputs);
    assert!(inputs.missing_figures.is_empty(), "{:?}", inputs.missing_figures);
    assert_eq!(relative(&dir.0, &inputs.files), ["fig.png", "main.tex", "refs.bib", "sub.tex"]);
}

/// LX-12/LX-29: TikZ's `\path` is not url's. A comment after it is still
/// stripped from the export, and a figure it draws is still found.
#[test]
fn a_tikz_path_keeps_its_comments_and_figures_visible() {
    let (dir, main) = project(
        "tikz-path",
        &[
            (
                "main.tex",
                "\\documentclass{article}\n\\usepackage{tikz,graphicx}\n\\begin{document}\n\\begin{tikzpicture}\n\\path[draw,->] (a) -- (b); % reviewer 2 is wrong\n\\path[draw] (0,0) node {\\includegraphics{logo}};\n\\end{tikzpicture}\n\\end{document}\n",
            ),
            ("logo.png", "PNG"),
        ],
    );
    let inputs = TeXProjectResolver::new().submission_inputs(&main);
    assert!(
        inputs.missing_figures.is_empty(),
        "{:?}",
        inputs.missing_figures
    );
    assert_eq!(relative(&dir.0, &inputs.files), ["logo.png", "main.tex"]);
    let zip = dir.0.join("out.zip");
    export(&dir.0, &main, &zip).unwrap();
    let Some(read) = read_zip(&zip) else { return };
    let main_member = String::from_utf8(read["main.tex"].clone()).unwrap();
    assert!(!main_member.contains("reviewer 2"), "{main_member}");
    assert!(
        main_member.contains("\\path[draw,->] (a) -- (b);"),
        "{main_member}"
    );
    assert!(read.contains_key("logo.png"));
}

/// LX-13: a `.tex` file the paper prints with `\verbatiminput` or
/// `\lstinputlisting` ships byte for byte, flattened or not, and the
/// unpacked archive prints it.
#[test]
fn export_ships_printed_listings_as_their_exact_bytes() {
    let sample = "Example % printed\n\\input{nothing}\n";
    for (tag, package, command) in [
        ("verbatiminput", "verbatim", "\\verbatiminput{sample.tex}"),
        ("lstinputlisting", "listings", "\\lstinputlisting{sample.tex}"),
        ("BVerbatimInput", "fancyvrb", "\\BVerbatimInput{sample.tex}"),
        ("LVerbatimInput", "fancyvrb", "\\LVerbatimInput{sample.tex}"),
    ] {
        let main_text = format!(
            "\\documentclass{{article}}\n\\usepackage{{{package}}}\n\\begin{{document}}\n{command}\n\\end{{document}}\n"
        );
        let (dir, main) = project(tag, &[("main.tex", &main_text), ("sample.tex", sample)]);
        let inputs = TeXProjectResolver::new().submission_inputs(&main);
        let layout = layout(&dir.0, &main, &inputs).unwrap();
        for flattened in [None, Some(main_text.as_str())] {
            let entries: BTreeMap<String, Member> =
                bundle_entries(&layout, flattened, None).unwrap().into_iter().collect();
            assert_eq!(
                entries.get("sample.tex").map(|m| m.read().unwrap()),
                Some(sample.as_bytes().to_vec()),
                "{tag}, flattened: {}",
                flattened.is_some()
            );
        }
        let zip = dir.0.join("out.zip");
        export(&dir.0, &main, &zip).unwrap();
        let Some(read) = read_zip(&zip) else { return };
        assert_eq!(read.get("sample.tex").map(Vec::as_slice), Some(sample.as_bytes()), "{tag}");
        if let Some(text) = compiled_text(&read) {
            // listings sets each character in its own column.
            assert!(text.replace(' ', "").contains("Example%printed"), "{tag}: {text}");
        }
    }
}

/// LX-15: two `\graphicspath` declarations in one file each govern the
/// figures after them, so both plots ship and the unpacked paper prints
/// both; an input between a declaration and a figure may set another, so
/// that one ships too.
#[test]
fn export_ships_the_figure_of_each_graphics_path_in_one_file() {
    let (first, compiled) = text_pdf("Firstfigure");
    let (second, _) = text_pdf("Secondfigure");
    for (tag, main_text, others) in [
        (
            "one-file",
            "\\documentclass{article}\n\\usepackage{graphicx}\n\\begin{document}\n\\graphicspath{{A/}}\\includegraphics[width=2cm]{plot}\n\n\\graphicspath{{B/}}\\includegraphics[width=2cm]{plot}\n\\end{document}\n",
            &[][..],
        ),
        (
            "input-between",
            "\\documentclass{article}\n\\usepackage{graphicx}\n\\begin{document}\n\\graphicspath{{A/}}\\includegraphics[width=2cm]{plot}\n\n\\input{chapter}\\includegraphics[width=2cm]{plot}\n\\end{document}\n",
            &[("chapter.tex", "\\graphicspath{{B/}}\n")][..],
        ),
    ] {
        let mut files = vec![("main.tex", main_text)];
        files.extend_from_slice(others);
        let (dir, main) = project(tag, &files);
        for (path, bytes) in [("A/plot.pdf", &first), ("B/plot.pdf", &second)] {
            std::fs::create_dir_all(dir.0.join(path).parent().unwrap()).unwrap();
            std::fs::write(dir.0.join(path), bytes).unwrap();
        }
        let zip = dir.0.join("out.zip");
        let report = export(&dir.0, &main, &zip).unwrap();
        assert!(report.missing_figures.is_empty(), "{tag}: {:?}", report.missing_figures);
        let Some(read) = read_zip(&zip) else { return };
        assert!(
            read.contains_key("A/plot.pdf") && read.contains_key("B/plot.pdf"),
            "{tag}: {:?}",
            read.keys()
        );
        if compiled {
            let text = compiled_text(&read).unwrap();
            assert!(text.contains("Firstfigure") && text.contains("Secondfigure"), "{tag}: {text}");
        }
    }
}

/// LX-30: TeX drops the quotes around a file name with spaces, in braced
/// and primitive `\input` alike; the archive member keeps the real name.
#[test]
fn export_reads_quoted_file_names_with_spaces() {
    for (tag, line) in [
        ("braced", "\\input{\"space here.tex\"}"),
        ("braced-bare", "\\input{\"space here\"}"),
        ("primitive", "\\input \"space here.tex\" "),
        ("unicode", "\\input{\"r\u{e9}sum\u{e9} part\"}"),
    ] {
        let main_text =
            format!("\\documentclass{{article}}\n\\begin{{document}}\n{line}\n\\end{{document}}\n");
        let (dir, main) = project(
            tag,
            &[
                ("main.tex", &main_text),
                ("space here.tex", "Spacebody\n"),
                ("r\u{e9}sum\u{e9} part.tex", "Spacebody\n"),
            ],
        );
        let zip = dir.0.join("out.zip");
        export(&dir.0, &main, &zip).unwrap_or_else(|e| panic!("{tag}: {e:?}"));
        let Some(read) = read_zip(&zip) else { return };
        let member = if tag == "unicode" { "r\u{e9}sum\u{e9} part.tex" } else { "space here.tex" };
        assert!(read.contains_key(member), "{tag}: {:?}", read.keys());
        if let Some(text) = compiled_text(&read) {
            assert!(text.contains("Spacebody"), "{tag}: {text}");
        }
    }
    // A missing quoted input is named as TeX looks for it. It has a folder,
    // so no TeX tree could supply it, with or without kpsewhich.
    let main_text = "\\documentclass{article}\n\\begin{document}\n\\input{\"sub/gone file\"}\n\\end{document}\n";
    let (dir, main) = project("quoted-missing", &[("main.tex", main_text)]);
    match export(&dir.0, &main, &dir.0.join("out.zip")) {
        Err(ExportError::Failed(detail)) => {
            assert!(detail.contains("gone file") && !detail.contains('"'), "{detail}")
        }
        other => panic!("{other:?}"),
    }
}

/// LX-31: whether an input must exist is decided per use. A use TeX skips
/// (`\iffalse`, an `\include` outside `\includeonly`, the branch of an
/// `\IfFileExists` that does not run) may name an absent file; a required
/// use is refused even when another `\IfFileExists` tests the same name,
/// and the previous archive stays.
#[test]
fn export_decides_each_input_use_by_its_own_condition() {
    for (tag, preamble, body) in [
        ("iffalse", "", "A\\iffalse \\input{unfinished} \\fi B"),
        ("iffalse-nested", "", "A\\iffalse \\ifx a b \\input{u} \\fi \\fi B"),
        ("includeonly", "\\includeonly{included}", "\\include{included}\\include{excluded}"),
        ("inactive-yes", "", "\\IfFileExists{optional.tex}{\\input{chapter}}{F}"),
        ("inactive-no", "", "\\IfFileExists{included.tex}{T}{\\input{gone}}"),
        // TeX's own tree may hold absent.tex, which only TeX can tell: the
        // export never refuses on a guess (this paper fails in the project
        // too, so it is not compiled below).
        ("unsure-no", "", "\\IfFileExists{absent.tex}{T}{\\input{gone}}"),
    ] {
        let main_text =
            format!("\\documentclass{{article}}\n{preamble}\n\\begin{{document}}\n{body}\n\\end{{document}}\n");
        let (dir, main) = project(tag, &[("main.tex", &main_text), ("included.tex", "Incbody\n")]);
        let zip = dir.0.join("out.zip");
        export(&dir.0, &main, &zip).unwrap_or_else(|e| panic!("{tag}: {e:?}"));
        if tag != "unsure-no" {
            if let Some(text) = read_zip(&zip).as_ref().and_then(compiled_text) {
                assert!(!text.is_empty(), "{tag}");
            }
        }
    }
    for (tag, preamble, body, missing) in [
        ("unrelated-test", "", "\\IfFileExists{sub/gone.tex}{YES}{NO}\\input{sub/gone}", "sub/gone"),
        ("active-yes", "", "\\IfFileExists{included.tex}{\\input{sub/gone}}{}", "sub/gone"),
        ("after-iffalse", "", "\\iffalse x \\fi \\input{sub/gone}", "sub/gone"),
        ("else-runs", "", "\\iffalse x \\else \\input{sub/gone} \\fi", "sub/gone"),
        ("included-only", "\\includeonly{sub/gone}", "\\include{sub/gone}", "sub/gone"),
    ] {
        let main_text =
            format!("\\documentclass{{article}}\n{preamble}\n\\begin{{document}}\n{body}\n\\end{{document}}\n");
        let (dir, main) = project(tag, &[("main.tex", &main_text), ("included.tex", "Incbody\n")]);
        let zip = dir.0.join("out.zip");
        std::fs::write(&zip, b"previous").unwrap();
        match export(&dir.0, &main, &zip) {
            Err(ExportError::Failed(detail)) => assert!(detail.contains(missing), "{tag}: {detail}"),
            other => panic!("{tag}: {other:?}"),
        }
        assert_eq!(std::fs::read(&zip).unwrap(), b"previous", "{tag}");
    }
}

/// LX-31 sibling: latexpand expands every `\include`, so a paper that sets
/// `\includeonly` is not flattened and still prints only what it chose.
#[test]
fn export_never_flattens_past_includeonly() {
    let main_text = "\\documentclass{article}\n\\includeonly{included}\n\\begin{document}\n\\include{included}\n\\include{excluded}\n\\end{document}\n";
    let (dir, main) = project(
        "includeonly-flatten",
        &[("main.tex", main_text), ("included.tex", "Incbody\n"), ("excluded.tex", "Excbody\n")],
    );
    let zip = dir.0.join("out.zip");
    let report = export(&dir.0, &main, &zip).unwrap();
    assert!(!report.latexpand);
    let Some(read) = read_zip(&zip) else { return };
    if let Some(text) = compiled_text(&read) {
        assert!(text.contains("Incbody") && !text.contains("Excbody"), "{text}");
    }
}

/// A `.tex` file only the live build's recorder names (a macro-built
/// `\input` path) still ships without its comments.
#[test]
fn export_strips_comments_from_files_only_the_live_recorder_names() {
    let (dir, main) = project(
        "live-recorder",
        &[
            ("main.tex", "\\documentclass{article}\n\\newcommand\\dir{sec}\n\\begin{document}\n\\input{\\dir/intro}\n\\end{document}\n"),
            ("sec/intro.tex", "Intro text. % SECRET reviewer note\n% whole-line private comment\nMore.\n"),
        ],
    );
    let live = dir.0.join(".pitex-live/main");
    std::fs::create_dir_all(&live).unwrap();
    std::fs::write(
        live.join("main.fls"),
        format!("PWD {}\nINPUT ./main.tex\nINPUT ./sec/intro.tex\n", dir.0.display()),
    )
    .unwrap();
    let zip = dir.0.join("out.zip");
    export(&dir.0, &main, &zip).unwrap();
    let Some(read) = read_zip(&zip) else { return };
    let intro = String::from_utf8(read["sec/intro.tex"].clone()).unwrap();
    assert!(!intro.contains("SECRET") && !intro.contains("private"), "{intro}");
    assert!(intro.contains("Intro text.") && intro.contains("More."), "{intro}");
}

/// A recorder older than the sources describes an earlier build: a file
/// the paper no longer reads must not enter the bundle, and one only the
/// recorder knew must not silently leave it. Export asks for a build, and
/// the fresh recorder then decides.
#[test]
fn export_asks_for_a_build_when_the_recorder_is_older_than_the_sources() {
    let (dir, main) = project(
        "stale-recorder",
        &[
            ("main.tex", "\\documentclass{article}\n\\begin{document}\n\\input{ch1}\n\\end{document}\n"),
            ("ch1.tex", "One.\n"),
            ("old-notes.tex", "Removed text.\n"),
        ],
    );
    let fls = dir.0.join("main.fls");
    std::fs::write(
        &fls,
        format!("PWD {}\nINPUT ./main.tex\nINPUT ./ch1.tex\nINPUT ./old-notes.tex\n", dir.0.display()),
    )
    .unwrap();
    let day_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(86_400);
    std::fs::File::options().write(true).open(&fls).unwrap().set_modified(day_ago).unwrap();
    let zip = dir.0.join("out.zip");
    match export(&dir.0, &main, &zip) {
        Err(ExportError::Failed(detail)) => assert!(detail.contains("old-notes.tex"), "{detail}"),
        other => panic!("a stale recorder naming an extra input must refuse: {other:?}"),
    }
    assert!(!zip.exists());
    // The build after the edit records what the paper reads now.
    std::fs::write(&fls, format!("PWD {}\nINPUT ./main.tex\nINPUT ./ch1.tex\n", dir.0.display())).unwrap();
    export(&dir.0, &main, &zip).unwrap();
    let Some(read) = read_zip(&zip) else { return };
    assert!(!read.contains_key("old-notes.tex"), "{:?}", read.keys().collect::<Vec<_>>());
}

/// R8LW-12: an input built from a macro is known only to the recorder. A
/// source saved after the build must not drop it from the bundle silently.
#[test]
fn export_never_drops_a_macro_input_silently_after_a_save() {
    let (dir, main) = project(
        "macro-input",
        &[
            (
                "main.tex",
                "\\documentclass{article}\n\\newcommand{\\dir}{sections}\n\\begin{document}\n\\input{\\dir/intro}\n\\end{document}\n",
            ),
            ("sections/intro.tex", "Intro.\n"),
        ],
    );
    let fls = dir.0.join("main.fls");
    std::fs::write(&fls, format!("PWD {}\nINPUT ./main.tex\nINPUT ./sections/intro.tex\n", dir.0.display())).unwrap();
    let zip = dir.0.join("out.zip");
    let report = export(&dir.0, &main, &zip).unwrap();
    assert_eq!(report.files, 2, "a fresh recorder adds the macro input");
    std::fs::remove_file(&zip).unwrap();
    let day_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(86_400);
    std::fs::File::options().write(true).open(&fls).unwrap().set_modified(day_ago).unwrap();
    match export(&dir.0, &main, &zip) {
        Err(ExportError::Failed(detail)) => assert!(detail.contains("sections/intro.tex"), "{detail}"),
        other => panic!("a saved source after the build must not export without the macro input: {other:?}"),
    }
}

/// R9W-17: a build after the save that writes the PDF but no recorder (a
/// custom command, direct engine stages) cannot clear the refusal, so the
/// message names Clean instead of another build.
#[test]
fn export_names_clean_when_the_build_recipe_writes_no_recorder() {
    let (dir, main) = project(
        "orphan-recorder",
        &[
            (
                "main.tex",
                "\\documentclass{article}\n\\newcommand{\\dir}{sections}\n\\begin{document}\n\\input{\\dir/intro}\n\\end{document}\n",
            ),
            ("sections/intro.tex", "Intro.\n"),
        ],
    );
    let fls = dir.0.join("main.fls");
    std::fs::write(&fls, format!("PWD {}\nINPUT ./main.tex\nINPUT ./sections/intro.tex\n", dir.0.display())).unwrap();
    let day_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(86_400);
    std::fs::File::options().write(true).open(&fls).unwrap().set_modified(day_ago).unwrap();
    let zip = dir.0.join("out.zip");
    match export(&dir.0, &main, &zip) {
        Err(ExportError::Failed(detail)) => assert!(detail.contains("Build the project"), "{detail}"),
        other => panic!("{other:?}"),
    }
    // The rebuild writes the PDF only.
    std::fs::write(dir.0.join("main.pdf"), b"%PDF-1.5").unwrap();
    match export(&dir.0, &main, &zip) {
        Err(ExportError::Failed(detail)) => assert!(detail.contains("Clean the build files"), "{detail}"),
        other => panic!("{other:?}"),
    }
}

/// R9L-01: with real latexmk, re-saving a source with the same text makes
/// the recorder look stale; latexmk's "up-to-date" rebuild then runs no
/// pass, and Export must accept the recorder after that rebuild.
#[test]
fn export_accepts_the_recorder_after_an_up_to_date_latexmk_rebuild() {
    use build_core::{BuildID, BuildOrchestrator, BuildPipeline, BuildTarget, BuildToolStage, EngineOptions, StreamingBuildExecutor};
    let on_path = |tool: &str| {
        std::env::var_os("PATH").is_some_and(|paths| std::env::split_paths(&paths).any(|dir| dir.join(tool).is_file()))
    };
    if !on_path("pdflatex") || !on_path("latexmk") {
        return eprintln!("skipped: pdflatex or latexmk is not installed");
    }
    let main_text = "\\documentclass{article}\n\\newcommand{\\dir}{sections}\n\\begin{document}\n\\input{\\dir/intro}\n\\end{document}\n";
    let (dir, main) = project("latexmk-resave", &[("main.tex", main_text), ("sections/intro.tex", "Intro.\n")]);
    let generated = ["main.pdf", "main.aux", "main.log", "main.fls", "main.fdb_latexmk", "main.synctex.gz"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    let target = BuildTarget::new(&dir.0, "main.tex", "main.pdf", generated, None).unwrap();
    let orchestrator = BuildOrchestrator::new(StreamingBuildExecutor::default());
    let build = |id: &str| {
        orchestrator
            .select(target.clone(), BuildPipeline::single_pass(BuildToolStage::Latexmk, EngineOptions::default()))
            .unwrap();
        orchestrator.build(BuildID::new(id).unwrap(), std::sync::Arc::new(|_| {})).unwrap();
    };
    build("first");
    let zip = dir.0.join("out.zip");
    assert_eq!(export(&dir.0, &main, &zip).unwrap().files, 2);
    std::fs::remove_file(&zip).unwrap();

    // Same text, newer time (a Discard, a branch switch, a sync tool).
    std::thread::sleep(std::time::Duration::from_millis(1100));
    std::fs::write(&main, main_text).unwrap();
    assert!(export(&dir.0, &main, &zip).is_err(), "the recorder is older than the save");
    build("up-to-date");
    assert_eq!(export(&dir.0, &main, &zip).unwrap().files, 2);
}

/// Every file under `dir` with its bytes and time.
fn snapshot(dir: &Path) -> BTreeMap<PathBuf, (Vec<u8>, std::time::SystemTime)> {
    let mut files = BTreeMap::new();
    let mut folders = vec![dir.to_path_buf()];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(&folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                folders.push(path);
            } else {
                let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
                files.insert(path.clone(), (std::fs::read(&path).unwrap(), modified));
            }
        }
    }
    files
}

/// The text pdftotext reads from `pdf`.
fn pdf_text(pdf: &Path) -> String {
    let output = Command::new("pdftotext").arg(pdf).arg("-").output().unwrap();
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// Export writes nothing into the project. A reference corrected by hand in
/// the `.bbl`, which latexmk keeps while only the prose (or the `.bib`'s
/// time) changes, ships as the paper shows it; a `.bbl` rebuilt for an
/// edited `.bib` goes into the bundle only.
#[test]
fn export_ships_a_hand_corrected_bbl_and_leaves_the_project_alone() {
    use std::time::{Duration, SystemTime};
    let tex = |prose: &str| {
        format!("\\documentclass{{article}}\n\\begin{{document}}\n{prose} \\cite{{k}}.\n\\bibliographystyle{{plain}}\n\\bibliography{{refs}}\n\\end{{document}}\n")
    };
    let bib = |title: &str| format!("@book{{k, author={{Donald Knuth}}, title={{{title}}}, publisher={{AW}}, year=1984}}\n");
    let (dir, main) = project("hand-bbl", &[("main.tex", &tex("See")), ("refs.bib", &bib("The TeXbook"))]);
    let latexmk = || run(&dir.0, "latexmk", &["-pdf", "-interaction=nonstopmode", "main.tex"]);
    let Some(()) = latexmk() else { return };
    let (bbl, blg, bib_path) = (dir.0.join("main.bbl"), dir.0.join("main.blg"), dir.0.join("refs.bib"));
    let set_mtime = |path: &Path, time: SystemTime| {
        std::fs::File::options().write(true).open(path).unwrap().set_modified(time).unwrap();
    };
    let corrected = std::fs::read_to_string(&bbl).unwrap().replace("Donald Knuth", "Donald~E. Knuth");
    std::fs::write(&bbl, &corrected).unwrap();
    // BibTeX wrote the .blg last; the correction came after it, the prose after that.
    let now = SystemTime::now();
    set_mtime(&blg, now - Duration::from_secs(2));
    set_mtime(&bbl, now - Duration::from_secs(1));
    std::fs::write(&main, tex("For background see")).unwrap();
    latexmk().unwrap();
    assert_eq!(std::fs::read_to_string(&bbl).unwrap(), corrected, "latexmk kept the corrected .bbl");
    assert!(pdf_text(&dir.0.join("main.pdf")).contains("Donald E. Knuth"));

    let out = TempDir::new("hand-bbl-out");
    let zip = out.0.join("out.zip");
    let shipped = |title: &str| {
        let before = snapshot(&dir.0);
        export(&dir.0, &main, &zip).unwrap();
        assert_eq!(snapshot(&dir.0), before, "the export wrote into the project");
        let Some(read) = read_zip(&zip) else { return };
        let (text, _) = compiled_twice(&read).unwrap();
        assert!(text.contains(title), "{text}");
        assert_eq!(text.contains("Donald E. Knuth"), title == "The TeXbook", "{text}");
    };
    shipped("The TeXbook");

    // Only the .bib's time changed, as after switching branches and back,
    // and the prose: latexmk keeps the .bbl, and so does the bundle.
    set_mtime(&bib_path, SystemTime::now());
    std::fs::write(&main, tex("As shown in")).unwrap();
    latexmk().unwrap();
    assert_eq!(std::fs::read_to_string(&bbl).unwrap(), corrected);
    shipped("The TeXbook");

    // An edited .bib: the bundle holds the rebuilt .bbl, the project its own.
    std::fs::write(&bib_path, bib("The TeXbook, Second Printing")).unwrap();
    shipped("The TeXbook, Second Printing");
    assert_eq!(std::fs::read_to_string(&bbl).unwrap(), corrected);
}

/// TeX ends every file it inputs with an end of line, also a file without
/// one and an empty file. The flattened bundle typesets as the paper does,
/// and the project's files keep their bytes.
#[test]
fn export_flattens_inputs_without_a_final_line_break_as_tex_reads_them() {
    let main_text = "\\documentclass{article}\n\\begin{document}\n\\input{lf}\n\nSecond paragraph.\n\n\\input{crlf} After crlf.\n\n\\input{comment} After comment.\n\nBefore empty.\n\\input{empty}\nAfter empty.\n\n\\input{endinput} After endinput.\n\\end{document}\n";
    let (dir, main) = project(
        "final-newline",
        &[
            ("main.tex", main_text),
            ("lf.tex", "First paragraph."),
            ("crlf.tex", "One.\r\nTwo."),
            ("comment.tex", "Commented % note"),
            ("empty.tex", ""),
            ("endinput.tex", "Ended.\n\\endinput"),
        ],
    );
    let out = TempDir::new("final-newline-out");
    let zip = out.0.join("out.zip");
    let before = snapshot(&dir.0);
    let report = export(&dir.0, &main, &zip).unwrap();
    assert_eq!(snapshot(&dir.0), before, "the export wrote into the project");
    let Some(()) = run(&dir.0, "pdflatex", &["-interaction=nonstopmode", "-halt-on-error", "main.tex"]) else { return };
    let paper = pdf_text(&dir.0.join("main.pdf"));
    assert!(paper.contains("After comment."), "{paper}");
    assert_eq!(report.latexpand, Command::new("latexpand").arg("--help").output().is_ok());
    let Some(read) = read_zip(&zip) else { return };
    assert_eq!(compiled_text(&read).unwrap(), paper);
}

/// latexpand inlines the `.bbl` at every `\bibliography{…}`, also one in a
/// comment or a comment environment. It goes in where the paper prints it
/// only (a `\%` is no comment), the bundle drops the comments as it always
/// does, and it compiles to the paper's text.
#[test]
fn export_inlines_the_bibliography_only_where_the_paper_has_it() {
    for (tag, body, inlined) in [
        ("comments", "%\\bibliography{sample-base}\nSee % \\bibliography{other}\nUp 50\\% \\bibliography{refs}\n", true),
        ("comment-environment", "\\begin{comment}\n\\bibliography{incomment}\n\\end{comment}\n\\bibliography{refs}\n", false),
    ] {
        let main_text = format!(
            "\\documentclass{{article}}\n\\usepackage{{verbatim}}\n\\begin{{document}}\nText \\cite{{k}}.\n\\bibliographystyle{{plain}}\n{body}\\end{{document}}\n"
        );
        let (dir, main) = project(
            tag,
            &[
                ("main.tex", &main_text),
                ("refs.bib", "@book{k, author={Donald Knuth}, title={The TeXbook}, publisher={AW}, year=1984}\n"),
            ],
        );
        let Some(()) = run(&dir.0, "latexmk", &["-pdf", "-interaction=nonstopmode", "main.tex"]) else { return };
        let paper = pdf_text(&dir.0.join("main.pdf"));
        let out = TempDir::new("bibliography-out");
        let zip = out.0.join("out.zip");
        let report = export(&dir.0, &main, &zip).unwrap();
        let Some(read) = read_zip(&zip) else { return };
        let member = String::from_utf8(read["main.tex"].clone()).unwrap();
        for comment in ["sample-base", "other"] {
            assert!(!member.contains(comment), "{tag}: {member}");
        }
        if report.latexpand {
            let count = member.matches("\\begin{thebibliography}").count();
            assert_eq!(count, usize::from(inlined), "{tag}: {member}");
            assert_eq!(member.contains("\\bibliography{refs}"), !inlined, "{tag}: {member}");
        }
        let (text, log) = compiled_twice(&read).unwrap();
        assert_eq!(text, paper, "{tag}");
        assert!(!log.contains("undefined"), "{tag}: {log}");
    }
}

/// An SSH project's recorder comes from the device: its `PWD` and absolute
/// paths name the device's folders. They map onto the project through the
/// path that names `main` there, as SyncTeX maps them; one that leaves the
/// project stays out.
#[test]
fn export_maps_the_device_folders_of_an_ssh_recorder_onto_the_project() {
    let main_text = "\\documentclass{article}\n\\newcommand{\\dir}{parts}\n\\begin{document}\n\\input{\\dir/one}\n\\input{\\dir/two}\n\\end{document}\n";
    let (dir, main) = project(
        "device-recorder",
        &[("main.tex", main_text), ("parts/one.tex", "Onebody\n"), ("parts/two.tex", "Twobody\n")],
    );
    // The device's folder does not exist on this computer.
    let device = dir.0.join("gone/home/alice/paper").to_string_lossy().replace('\\', "/");
    let outside = TempDir::new("device-outside");
    std::fs::write(outside.0.join("secret.tex"), "Secretbody\n").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside.0, dir.0.join("link")).unwrap();
    std::fs::write(
        dir.0.join("main.fls"),
        format!(
            "PWD {device}\nINPUT /usr/share/texlive/texmf-dist/web2c/texmf.cnf\nINPUT main.tex\nOUTPUT main.log\nINPUT ./parts/one.tex\nINPUT {device}/parts/two.tex\nINPUT {device}/../secret.tex\nINPUT {device}/link/secret.tex\nOUTPUT main.pdf\n"
        ),
    )
    .unwrap();
    let zip = dir.0.join("out.zip");
    export(&dir.0, &main, &zip).unwrap();
    let Some(read) = read_zip(&zip) else { return };
    for (name, bytes) in &read {
        assert!(!String::from_utf8_lossy(bytes).contains("Secretbody"), "{name} left the project");
    }
    if let Some(text) = compiled_text(&read) {
        assert!(text.contains("Onebody") && text.contains("Twobody"), "{text}");
    } else {
        assert!(read.contains_key("parts/one.tex") && read.contains_key("parts/two.tex"), "{:?}", read.keys());
    }
}

/// R12M-05: what BibTeX, makeindex and makeglossaries wrote and the build read
/// ships beside `main`, also when a live build left it in its own folder; what
/// TeX itself wrote stays out, and the paper's own `.bbl` keeps its own rules.
#[test]
fn export_ships_what_the_build_read_from_bibtex_and_makeindex() {
    for (paper, output) in [("", ""), ("paper/", "paper/"), ("", ".pitex-live/main/"), ("paper/", ".pitex-live/paper/main/")] {
        let (dir, _) = project(
            "tool-output",
            &[
                (&format!("{paper}main.tex"), "\\documentclass{article}\n\\begin{document}\n\\cite{a}\n\\bibliography{refs}\n\\end{document}\n"),
                (&format!("{paper}refs.bib"), "@misc{a, title={A}}\n"),
                ("other/main.ind", "not read"),
            ],
        );
        let built = dir.0.join(output);
        std::fs::create_dir_all(&built).unwrap();
        let tools = ["s.bbl", "main.ind", "main.gls", "main.acr", "main.nls"];
        let mut fls = format!("PWD {}\nINPUT ./main.tex\n", dir.0.join(paper).display());
        for name in tools.iter().chain(&["main.bbl", "main.aux", "main.toc", "main.out", "main.idx"]) {
            std::fs::write(built.join(name), format!("{name}\n")).unwrap();
            fls += &format!("INPUT {}\n", built.join(name).display());
        }
        for name in ["main.aux", "main.toc", "main.out", "main.idx", "main.pdf"] {
            fls += &format!("OUTPUT {}\n", built.join(name).display());
        }
        std::fs::write(built.join("main.fls"), fls).unwrap();
        let zip = dir.0.join("out.zip");
        let report = export(&dir.0, &dir.0.join(format!("{paper}main.tex")), &zip).unwrap();
        assert!(report.missing_figures.is_empty(), "{report:?}");
        let Some(read) = read_zip(&zip) else { return };
        let mut expected = vec!["main.bbl", "main.tex", "refs.bib"];
        expected.extend(tools);
        expected.sort_unstable();
        assert_eq!(read.keys().collect::<Vec<_>>(), expected, "main in {paper:?}, built in {output:?}");
        assert_eq!(read["s.bbl"], b"s.bbl\n");
    }
}

/// R12M-05: the unpacked bundle prints the paper with pdfLaTeX alone, citation
/// numbers, chapter bibliographies and index included.
#[test]
fn a_bundle_with_several_bibliographies_and_an_index_prints_the_paper() {
    let bib = "@article{a,author={A. Kim},title={Alpha},journal={J},year=2020}\n@article{b,author={B. Lee},title={Beta},journal={J},year=2021}\n";
    let cite = "\\bibliographystyle{plain}\n\\bibliography{refs}\n";
    let chapterbib = "\\documentclass{article}\n\\usepackage{chapterbib,makeidx}\n\\makeindex\n\\begin{document}\n\\include{c1}\n\\include{c2}\n\\printindex\n\\end{document}\n";
    let (c1, c2) = (format!("One \\cite{{a}}.\\index{{word}}\n{cite}"), format!("Two \\cite{{b}}.\n{cite}"));
    let multibib = format!(
        "\\documentclass{{article}}\n\\usepackage{{multibib}}\n\\newcites{{s}}{{Second}}\n\\begin{{document}}\nSee \\cite{{a}} and \\cites{{b}}.\n{cite}\\bibliographystyles{{plain}}\n\\bibliographys{{refs}}\n\\end{{document}}\n"
    );
    let papers: [(&str, Vec<(&str, &str)>, &[(&str, &str)]); 2] = [
        (
            "chapterbib.sty",
            vec![("refs.bib", bib), ("main.tex", chapterbib), ("c1.tex", &c1), ("c2.tex", &c2)],
            &[("bibtex", "c1"), ("bibtex", "c2"), ("makeindex", "main")],
        ),
        ("multibib.sty", vec![("refs.bib", bib), ("main.tex", &multibib)], &[("bibtex", "main"), ("bibtex", "s")]),
    ];
    for (package, sources, tools) in papers {
        // Ubuntu's basic TeX packages have no multibib.
        if !Command::new("kpsewhich").arg(package).output().is_ok_and(|found| found.status.success()) {
            eprintln!("skipped: {package} is not installed");
            continue;
        }
        let (dir, main) = project("several-bibliographies", &sources);
        let tex = || run(&dir.0, "pdflatex", &["-interaction=nonstopmode", "-recorder", "main.tex"]);
        if tex().is_none() {
            return eprintln!("skipped: pdflatex is not installed");
        }
        for (tool, job) in tools {
            if run(&dir.0, tool, &[job]).is_none() {
                return eprintln!("skipped: {tool} is not installed");
            }
        }
        tex();
        tex();
        let zip = dir.0.join("out.zip");
        export(&dir.0, &main, &zip).unwrap();
        let Some((text, log)) = read_zip(&zip).and_then(|read| compiled_twice(&read)) else { return };
        assert_eq!(text, pdf_text(&dir.0.join("main.pdf")), "{log}");
        assert!(!text.contains('?') && !log.contains("No file main.ind"), "{text}");
    }
}

/// R12M-05: a chapter's bibliography is out of date once the `.bib` changed
/// after both BibTeX and the last build, and Export asks for a build. One that
/// build read and that is not here (an SSH live build) is reported.
#[test]
fn export_never_ships_an_outdated_second_bibliography_or_drops_one_silently() {
    let (dir, main) = project(
        "second-bibliography",
        &[
            ("main.tex", "\\documentclass{article}\n\\usepackage{chapterbib}\n\\begin{document}\n\\include{c1}\n\\end{document}\n"),
            ("c1.tex", "One \\cite{a}. % note\n\\bibliography{refs}\n"),
            ("refs.bib", "@misc{a, title={A}}\n"),
            ("c1.bbl", "\\begin{thebibliography}{1}\n\\bibitem{a} A.\n\\end{thebibliography}\n"),
        ],
    );
    std::fs::write(dir.0.join("main.fls"), format!("PWD {}\nINPUT ./main.tex\nINPUT ./c1.tex\nINPUT ./c1.bbl\n", dir.0.display())).unwrap();
    let age = |name: &str, seconds: u64| {
        let time = std::time::SystemTime::now() - std::time::Duration::from_secs(seconds);
        std::fs::File::options().write(true).open(dir.0.join(name)).unwrap().set_modified(time).unwrap();
    };
    for (name, seconds) in [("main.tex", 500), ("c1.tex", 500), ("c1.bbl", 400), ("main.fls", 300), ("refs.bib", 200)] {
        age(name, seconds);
    }
    let zip = dir.0.join("out.zip");
    match export(&dir.0, &main, &zip) {
        Err(ExportError::Failed(detail)) => assert!(detail.contains("c1.bbl") && detail.contains("Build the project"), "{detail}"),
        other => panic!("an outdated bibliography must not ship: {other:?}"),
    }
    // Renewing `c1.bbl` itself makes it current; renewing only `main.fls` or
    // `main.fdb_latexmk` while `refs.bib` is still newer than `c1.bbl` must
    // still refuse to ship the outdated secondary bibliography (R15L-04).
    std::fs::write(dir.0.join("main.fdb_latexmk"), "").unwrap();
    age("main.fdb_latexmk", 300);
    age("c1.bbl", 100);
    export(&dir.0, &main, &zip).unwrap();
    let Some(read) = read_zip(&zip) else { return };
    assert!(read.contains_key("c1.bbl"), "{:?}", read.keys());
    // Flattened, the paper would read `main.bbl`.
    assert_eq!(String::from_utf8_lossy(&read["c1.tex"]), "One \\cite{a}. %\n\\bibliography{refs}\n");
    age("c1.bbl", 400);
    for stale_only in ["main.fls", "main.fdb_latexmk"] {
        age("main.fls", 300);
        age("main.fdb_latexmk", 300);
        age(stale_only, 100);
        match export(&dir.0, &main, &zip) {
            Err(ExportError::Failed(detail)) => {
                assert!(detail.contains("c1.bbl") && detail.contains("Build the project"), "{stale_only}: {detail}")
            }
            other => panic!("{stale_only}: outdated secondary bibliography must not ship: {other:?}"),
        }
    }
    age("refs.bib", 600);
    std::fs::remove_file(dir.0.join("c1.bbl")).unwrap();
    assert_eq!(export(&dir.0, &main, &zip).unwrap().missing_figures, ["c1.bbl"]);
}

/// (declaration, whether a `%` may print after it) — the same table as
/// SubmissionBundleTests.swift.
const PERCENT_DECLARATIONS: &[(&str, bool)] = &[
    ("\\MakeShortVerb{\\|}", true),
    ("\\DeleteShortVerb\\|", true),
    ("\\DefineShortVerb[fontsize=\\small]{\\|}", true),
    ("\\lstMakeShortInline[columns=fixed]|", true),
    ("\\newmintinline{python}{}", true),
    ("\\newverbcommand{\\code}{}{}", true),
    ("\\newenvironment{code}{\\verbatim}{\\endverbatim}", true),
    ("\\newenvironment{code}{\\small\\alltt}{\\endalltt}", true),
    ("\\newenvironment{code}{\\VerbatimEnvironment\\begin{Verbatim}}{\\end{Verbatim}}", true),
    ("\\AtBeginDocument{\\catcode`\\%=12 }", true),
    ("\\catcode 37=12", true),
    ("\\catcode\"25 12", true),
    ("\\@makeother\\%", true),
    ("\\def\\code{\\begingroup\\let\\do\\@makeother\\dospecials\\codeaux}", true),
    ("\\NewDocumentCommand{\\code}{O{x} v}{\\texttt{#2}}", true),
    ("\\DeclareTotalTCBox{\\code}{ s v }{}{#2}", true),
    ("% \\MakeShortVerb{\\|}", false),
    ("\\verb|\\MakeShortVerb|", false),
    ("\\begin{verbatim}\n\\MakeShortVerb{\\|}\n\\end{verbatim}", false),
    ("\\makeatletter\\renewcommand\\verbatim@font{\\small\\ttfamily}\\makeatother", false),
    ("\\NewDocumentCommand{\\code}{O{v} m}{value #2}", false),
    ("\\newcommand{\\cover}{\\catcode`\\@=11 \\verbatiminput{x}}", false),
];

/// R12M-06: with a command in any file of the paper that lets a `%` print,
/// every source ships byte for byte; without one, comments still go.
#[test]
fn export_strips_no_comment_when_a_percent_may_print() {
    let main_text = "\\documentclass{article} % note\n\\usepackage{pitexdefs}\n\\input{defs}\n\\begin{document}\n\\input{ch}\n\\end{document}\n";
    let chapter = "Type |50 % done| and more. % note\n% whole line\n";
    for (declaration, prints) in PERCENT_DECLARATIONS {
        for holder in ["pitexdefs.sty", "defs.tex"] {
            let mut sources = vec![("main.tex", main_text), ("ch.tex", chapter), ("pitexdefs.sty", "\n"), ("defs.tex", "\n")];
            let text = format!("{declaration}\n");
            sources.push((holder, &text));
            let (dir, main) = project("printed-percent", &sources);
            let zip = dir.0.join("out.zip");
            export(&dir.0, &main, &zip).unwrap();
            let Some(read) = read_zip(&zip) else { return };
            if *prints {
                for name in ["main.tex", "ch.tex", "pitexdefs.sty", "defs.tex"] {
                    assert_eq!(read.get(name), Some(&std::fs::read(dir.0.join(name)).unwrap()), "{declaration} in {holder}: {name}");
                }
            } else {
                assert!(!read.iter().any(|(name, bytes)| name.ends_with(".tex") && String::from_utf8_lossy(bytes).contains("note")),
                        "{declaration} in {holder}: comments stay");
            }
        }
    }
    // A Matplotlib figure changes catcodes inside each label only.
    let figure = "{\\catcode`\\%=\\active\\def%{\\%}50\\%}%\n";
    let main_text = "\\documentclass{article}\n\\begin{document}\nText % note\n\\input{plot.pgf}\n\\end{document}\n";
    let (dir, main) = project("matplotlib-figure", &[("main.tex", main_text), ("plot.pgf", figure)]);
    let zip = dir.0.join("out.zip");
    export(&dir.0, &main, &zip).unwrap();
    let Some(read) = read_zip(&zip) else { return };
    assert_eq!(read.get("plot.pgf").map(Vec::as_slice), Some(figure.as_bytes()));
    assert_eq!(read["main.tex"], main_text.replace(" % note", " %").into_bytes());
    // A REVTeX bibliography changes catcodes for its own addresses only, and
    // BibTeX puts an address on the line after its `\href`.
    let bbl = "\\begin{thebibliography}{1}%\n\\providecommand\\@sanitize@url[0]{\\catcode`\\%12\\relax}%\n\\bibitem{a} \\href\n  {http://x.y/a%20b} {A}.\n\\end{thebibliography}\n";
    for (command, name) in [("\\bibliography{refs}", "main.bbl"), ("\\input{list.bbl}", "list.bbl")] {
        let main_text = format!("\\documentclass{{article}}\n\\begin{{document}}\nText % note\n{command}\n\\end{{document}}\n");
        let (dir, main) = project("revtex-bibliography", &[("refs.bib", ""), ("main.tex", &main_text), (name, bbl)]);
        let zip = dir.0.join("out.zip");
        export(&dir.0, &main, &zip).unwrap();
        let Some(read) = read_zip(&zip) else { return };
        assert_eq!(read.get(name).map(Vec::as_slice), Some(bbl.as_bytes()), "{name}");
        let text = String::from_utf8_lossy(&read["main.tex"]);
        assert!(!text.contains("note"), "{name}: comments stay");
        assert!(text.contains(command), "{name}: a stripped copy of the bibliography would lose its address: {text}");
    }
}

/// (body, the data files and figures it names) — the same table as
/// SubmissionBundleTests.swift.
const PLOTTED_FILES: &[(&str, &[&str])] = &[
    ("\\addplot table {data/x.dat};", &["data/x.dat"]),
    ("\\addplot+[mark=none] table [x=x, y expr={\\thisrow{y}*2}]\n  {data/x.dat};", &["data/x.dat"]),
    ("\\addplot +[red] plot[mark=none] table[row sep=newline] from {data/x.dat};", &["data/x.dat"]),
    ("\\addplot3[nodes near coords={[yshift=1pt]\\pgfplotspointmeta}, % c\n  surf] file[skip first] {data/x.dat};", &["data/x.dat"]),
    ("\\addplot graphics [xmin=0,xmax=1] {figs/bg};", &["figs/bg.pdf"]),
    ("\\addplot3+[red] graphics {figs/bg.pdf};", &["figs/bg.pdf"]),
    ("\\DTLloaddb[noheader,keys={a,b}]{d}{data/x.dat}", &["data/x.dat"]),
    ("\\DTLloadrawdb{d}{data/x.dat}", &["data/x.dat"]),
    ("\\addplot table {\nx y\n0 0\n1 1\n};", &[]),
    ("\\addplot table[row sep=\\\\] {x y\\\\ 0 0\\\\};", &[]),
    ("\\addplot table[x=a] {\\loaded};\\addplot coordinates {(0,0) (1,1)};\\addplot {x^2};", &[]),
];

/// R12M-25: the data files and figures pgfplots and datatool read ship without
/// a recorder too; a table that holds its data names no file.
#[test]
fn submission_inputs_collect_what_pgfplots_and_datatool_read() {
    for (body, expected) in PLOTTED_FILES {
        let main_text = format!("\\documentclass{{article}}\n\\begin{{document}}\n{body}\n\\end{{document}}\n");
        let (dir, main) = project("plotted", &[("main.tex", &main_text), ("data/x.dat", "x y\n0 0\n"), ("figs/bg.pdf", "%PDF-1.4\n")]);
        let inputs = TeXProjectResolver::new().submission_inputs(&main);
        let mut names = relative(&dir.0, &inputs.files);
        names.retain(|name| name != "main.tex");
        assert_eq!(names, *expected, "{body}");
        assert!(inputs.missing_figures.is_empty() && inputs.missing_inputs.is_empty(), "{body}: {inputs:?}");
    }
}

/// R16L-02: a style's tcolorbox listing prints its body, whichever command
/// declares it, so an `\input` shown in it names no file.
#[test]
fn submission_inputs_skip_listings_declared_by_any_tcolorbox_command() {
    for command in ["newtcblisting", "renewtcblisting", "NewTCBListing", "RenewTCBListing", "ProvideTCBListing", "DeclareTCBListing"] {
        let style = format!("\\RequirePackage{{tcolorbox}}\n\\{command}{{mydemo}}{{}}{{listing only}}\n");
        let (dir, main) = project("tcb-listing", &[
            ("main.tex", "\\documentclass{article}\n\\usepackage{localdefs}\n\\begin{document}\n\\input{chapter}\n\\end{document}\n"),
            ("localdefs.sty", &style),
            ("chapter.tex", "\\begin{mydemo}\n\\input{private} % shown\n\\end{mydemo}\n"),
            ("private.tex", "PRIVATE\n"),
        ]);
        let files = relative(&dir.0, &TeXProjectResolver::new().submission_inputs(&main).files);
        assert!(files.contains(&"chapter.tex".to_string()) && !files.contains(&"private.tex".to_string()), "{command}: {files:?}");
        // The comment it prints stays.
        let zip = dir.0.join("out.zip");
        export(&dir.0, &main, &zip).unwrap();
        let Some(read) = read_zip(&zip) else { return };
        assert!(read.values().any(|bytes| String::from_utf8_lossy(bytes).contains("\\input{private} % shown")), "{command}");
    }
}

/// R16L-03: TeX stops at `\end{document}`: what is named after it never
/// ships, and a file missing there does not stop the export.
#[test]
fn export_leaves_out_what_the_paper_names_after_its_end() {
    let (dir, main) = project("after-end", &[
        ("main.tex", "\\documentclass{article}\n\\newif\\ifshort\n\\begin{document}\nVisible \\input{body}\n\\ifshort\\end{document}\\fi\n\\input{late}\n\\end{document}\n\\input{notes}\n\\input{gone/away}\n\\includegraphics{secretfig}\n"),
        ("body.tex", "Body\n"),
        ("late.tex", "Late\n"),
        ("notes.tex", "UNPUBLISHED\n"),
        ("secretfig.png", "png"),
    ]);
    let inputs = TeXProjectResolver::new().submission_inputs(&main);
    let mut files = relative(&dir.0, &inputs.files);
    files.sort();
    assert_eq!(files, ["body.tex", "late.tex", "main.tex"]);
    assert!(inputs.missing_inputs.is_empty() && inputs.missing_figures.is_empty(), "{inputs:?}");
    let zip = dir.0.join("out.zip");
    export(&dir.0, &main, &zip).unwrap();
    let Some(read) = read_zip(&zip) else { return };
    assert!(read.values().all(|bytes| !String::from_utf8_lossy(bytes).contains("UNPUBLISHED")));
    if let Some(text) = compiled_text(&read) {
        assert!(text.contains("Body") && text.contains("Late"), "{text}");
    }
}

/// R16L-04: the alternative of a file TeX finds is not shipped. TeX does not
/// search the chapter's own folder, so a flag found only there proves nothing.
#[test]
fn submission_inputs_skip_the_alternative_only_when_tex_finds_the_tested_file() {
    let main_text = "\\documentclass{article}\n\\begin{document}\n\\include{chapters/ch1}\n\\end{document}\n";
    let chapter = "\\IfFileExists{flag.tex}{Flagged}{\\input{chapters/fallback}}\n\\InputIfFileExists{flag}{}{\\input{chapters/second}}\n";
    for (flag, ships) in [("flag.tex", false), ("chapters/flag.tex", true)] {
        let (dir, main) = project("if-file", &[
            ("main.tex", main_text),
            ("chapters/ch1.tex", chapter),
            ("chapters/fallback.tex", "Fallback one\n"),
            ("chapters/second.tex", "Fallback two\n"),
            (flag, "Flag text\n"),
        ]);
        let files = relative(&dir.0, &TeXProjectResolver::new().submission_inputs(&main).files);
        for name in ["chapters/fallback.tex", "chapters/second.tex"] {
            assert_eq!(files.contains(&name.to_string()), ships, "{flag}: {files:?}");
        }
        assert!(files.contains(&flag.to_string()), "{flag}: {files:?}");
        let zip = dir.0.join("out.zip");
        export(&dir.0, &main, &zip).unwrap();
        let Some(read) = read_zip(&zip) else { return };
        if let Some(text) = compiled_text(&read) {
            assert_eq!(text.contains("Fallback one") && text.contains("Fallback two"), ships, "{flag}: {text}");
        }
    }
}

/// R16L-04: a figure linked from outside the project does not ship, so the
/// paper needs its alternative.
#[cfg(unix)]
#[test]
fn submission_inputs_keep_the_alternative_of_a_file_that_does_not_ship() {
    let (dir, main) = project("if-file-link", &[
        ("paper/main.tex", "\\documentclass{article}\n\\begin{document}\n\\IfFileExists{fig.pdf}{\\includegraphics{fig.pdf}}{\\input{drawn}}\n\\end{document}\n"),
        ("paper/drawn.tex", "Drawn\n"),
        ("library/fig.pdf", "%PDF"),
    ]);
    let paper = main.parent().unwrap().join("paper");
    std::os::unix::fs::symlink(dir.0.join("library/fig.pdf"), paper.join("fig.pdf")).unwrap();
    let files = relative(&paper, &TeXProjectResolver::new().submission_inputs(&paper.join("main.tex")).files);
    assert!(files.contains(&"drawn.tex".to_string()), "{files:?}");
}

/// R16L-13: brackets in a listing's options do not hide the file it prints.
#[test]
fn submission_inputs_read_listing_options_with_nested_brackets() {
    let (dir, main) = project("listing-options", &[
        ("main.tex", "\\documentclass{article}\n\\begin{document}\n\\lstinputlisting[language={[LaTeX]TeX}]{a.tex}\n\\lstinputlisting[caption={Array [i]}, label=x]{b.py}\n\\VerbatimInput[label={[x]y}]{c.txt}\n\\inputminted[label={[x]y}]{python}{d.py}\n\\lstinputlisting{e.py}\n\\lstinputlisting[caption={\\texttt{\\textbf{main}} loop}]{f.py}\n\\lstinputlisting[caption={The \\{ char}]{g.py}\n\\VerbatimInput[label={\\texttt{\\textbf{x}}}]{h.txt}\n\\inputminted[label={a \\} b}]{python}{i.py}\n\\end{document}\n"),
        ("a.tex", "n = 42 % 10\n"),
        ("b.py", "b"),
        ("c.txt", "c"),
        ("d.py", "d"),
        ("e.py", "e"),
        ("f.py", "f"),
        ("g.py", "g"),
        ("h.txt", "h"),
        ("i.py", "i"),
    ]);
    let inputs = TeXProjectResolver::new().submission_inputs(&main);
    let mut listings = relative(&dir.0, &inputs.listings);
    listings.sort();
    assert_eq!(listings, ["a.tex", "b.py", "c.txt", "d.py", "e.py", "f.py", "g.py", "h.txt", "i.py"]);
}

/// R16L-09: a cited key that no database has any more still exports, and the
/// report names it.
#[test]
fn export_names_the_citations_a_rebuilt_bibliography_has_no_entry_for() {
    let bibtex = "\\documentclass{article}\n\\begin{document}\n\\cite{keep,lost}\n\\bibliographystyle{plain}\n\\bibliography{refs}\n\\end{document}\n";
    let biber = "\\documentclass{article}\n\\usepackage[backend=biber]{biblatex}\n\\addbibresource{refs.bib}\n\\begin{document}\\cite{keep,lost}\\printbibliography\\end{document}\n";
    for (tool, text) in [("bibtex", bibtex), ("biber", biber)] {
        if tool == "biber" && !Command::new("kpsewhich").arg("biblatex.sty").output().is_ok_and(|o| o.status.success()) {
            continue;
        }
        let entry = |key: &str, title: &str| format!("@book{{{key},author={{A. Fox}},title={{{title}}},publisher={{P}},year={{2020}}}}\n");
        let (dir, main) = project("lost-cite", &[("main.tex", text), ("refs.bib", &(entry("keep", "Keptbook") + &entry("lost", "Lostbook")))]);
        let tex = || run(&dir.0, "pdflatex", &["-no-shell-escape", "-interaction=batchmode", "main.tex"]);
        if tex().is_none() || run(&dir.0, tool, &["main"]).is_none() {
            return;
        }
        tex().unwrap();
        let zip = dir.0.join("out.zip");
        assert!(export(&dir.0, &main, &zip).unwrap().missing_figures.is_empty(), "{tool}");
        std::thread::sleep(std::time::Duration::from_millis(25));
        std::fs::write(dir.0.join("refs.bib"), entry("keep", "Changedbook")).unwrap();
        assert_eq!(export(&dir.0, &main, &zip).unwrap().missing_figures, ["\\cite{lost}"], "{tool}");
        let Some(read) = read_zip(&zip) else { return };
        assert!(String::from_utf8_lossy(&read["main.bbl"]).contains("Changedbook"), "{tool}");
    }
}

/// R17W-03, R17W-04, R17L-05: what TeX never reads stays out of the bundle, also inside a flattened main file.
#[test]
fn export_leaves_out_an_old_draft_and_a_fallback_whose_flag_is_elsewhere_in_the_project() {
    let paper = |body: &str| format!("\\documentclass{{article}}\n\\begin{{document}}\n{body}\n\\end{{document}}\n");
    for (name, main, text) in [
        ("draft", "main.tex", format!("{}{}", paper("Public"), paper("\\input{notes}"))),
        ("unfinished", "main.tex", format!("{}\\input{{notes}}\n\\section{{Unfinished\n", paper("Public"))),
        ("flag", "paper/main.tex", paper("\\IfFileExists{../shared/flag.tex}{Public}{\\input{notes}}")),
    ] {
        let (dir, _) = project(&format!("r17w03-{name}"), &[(main, &text), ("shared/flag.tex", "Flag\n"), ("notes.tex", "UNPUBLISHED\n"), ("paper/notes.tex", "UNPUBLISHED\n")]);
        let zip = dir.0.join("out.zip");
        export(&dir.0, &dir.0.join(main), &zip).unwrap();
        let files = read_zip(&zip).unwrap();
        assert!(!files.values().any(|bytes| String::from_utf8_lossy(bytes).contains("UNPUBLISHED")), "{name}: {:?}", files.keys());
        assert_eq!(files.contains_key("shared/flag.tex"), name == "flag");
    }
}

/// R17L-06: TeX looks for an absent `./` name nowhere else, so what only its
/// `yes` branch reads does not ship. Any other name may be in TeX's own tree.
#[test]
fn export_leaves_out_the_branch_of_an_absent_explicit_flag_only() {
    for (flag, ships) in [
        ("./internal.flag", false),
        ("../internal.flag", false),
        ("microtype.sty", true),
        ("internal.flag", true),
        ("./\\jobname.flag", true),
        ("./present.tex", true),
    ] {
        for command in ["IfFileExists", "InputIfFileExists"] {
            let text = format!("\\documentclass{{article}}\n\\begin{{document}}\n\\{command}{{{flag}}}{{\\input{{private}}}}{{\\input{{public}}}}\n\\end{{document}}\n");
            let (dir, main) = project("absent-flag", &[("main.tex", &text), ("private.tex", "UNPUBLISHED\n"), ("public.tex", "Public\n"), ("present.tex", "Present\n")]);
            let zip = dir.0.join("out.zip");
            export(&dir.0, &main, &zip).unwrap();
            let read = read_zip(&zip).unwrap();
            let holds = |text: &str| read.values().any(|bytes| String::from_utf8_lossy(bytes).contains(text));
            assert_eq!(holds("UNPUBLISHED"), ships, "{command} {flag}: {:?}", read.keys());
            assert_eq!(holds("Public"), flag != "./present.tex", "{command} {flag}: {:?}", read.keys());
        }
    }
}

/// R17L-06: `\subfile` looks in the chapter's folder, so a flag there is not absent.
#[test]
fn submission_inputs_follow_a_flag_beside_a_subfile() {
    let (dir, main) = project("subfile-flag", &[
        ("main.tex", "\\documentclass{article}\n\\usepackage{subfiles}\n\\begin{document}\n\\subfile{ch/c}\n\\end{document}\n"),
        ("ch/c.tex", "\\IfFileExists{./flag.tex}{\\input{x}}{none}\n"),
        ("ch/flag.tex", "Flag\n"),
        ("ch/x.tex", "X\n"),
    ]);
    let files = relative(&dir.0, &TeXProjectResolver::new().submission_inputs(&main).files);
    assert!(files.contains(&"ch/x.tex".to_string()), "{files:?}");
}

/// R17L-07: BibTeX run by hand in a chapter's folder reads that folder's
/// database; run from the main folder, or by latexmk, it reads the main one.
#[test]
fn export_compares_a_chapter_bibliography_with_the_database_bibtex_read() {
    let (dir, main) = project("chapter-database", &[
        ("main.tex", "\\documentclass{article}\n\\usepackage{chapterbib}\n\\begin{document}\n\\IfFileExists{chapters/refs.bib}{}{}\n\\include{chapters/one}\n\\end{document}\n"),
        ("chapters/one.tex", "One \\cite{a}.\n\\bibliography{refs}\n"),
        ("chapters/one.aux", "\\citation{a}\n\\bibdata{refs}\n"),
        ("chapters/one.bbl", "\\begin{thebibliography}{1}\n\\bibitem{a} A.\n\\end{thebibliography}\n"),
        ("refs.bib", "@misc{a, title={Main}}\n"),
        ("chapters/refs.bib", "@misc{a, title={Chapter}}\n"),
    ]);
    std::fs::write(dir.0.join("main.fls"), format!("PWD {}\nINPUT ./main.tex\nINPUT ./chapters/one.tex\nINPUT ./chapters/one.bbl\n", dir.0.display())).unwrap();
    let age = |name: &str, seconds: u64| {
        let time = std::time::SystemTime::now() - std::time::Duration::from_secs(seconds);
        std::fs::File::options().write(true).open(dir.0.join(name)).unwrap().set_modified(time).unwrap();
    };
    let latexmk = "[\"bibtex chapters/one\"] 1 \"chapters/one.aux\" \"chapters/one.bbl\" \"chapters/one\" 1 0\n";
    for (run, aux, rules, reads) in [
        ("by hand in the folder", "one.aux", "", "chapters/refs.bib"),
        ("in the folder, beside another rule", "one.aux", "[\"bibtex main\"] 1\n", "chapters/refs.bib"),
        ("by latexmk", "one.aux", latexmk, "refs.bib"),
        ("by hand in the main folder", "chapters/one.aux", "", "refs.bib"),
    ] {
        std::fs::write(dir.0.join("chapters/one.blg"), format!("This is BibTeX, Version 0.99d\nThe top-level auxiliary file: {aux}\n")).unwrap();
        std::fs::write(dir.0.join("main.fdb_latexmk"), rules).unwrap();
        for edited in ["refs.bib", "chapters/refs.bib"] {
            for (name, seconds) in [("main.tex", 500), ("chapters/one.tex", 500), ("refs.bib", 500), ("chapters/refs.bib", 500), ("chapters/one.bbl", 400), ("main.fdb_latexmk", 300), ("main.fls", 300)] {
                age(name, seconds);
            }
            age(edited, 200);
            let exported = export(&dir.0, &main, &dir.0.join("out.zip"));
            assert_eq!(exported.is_err(), edited == reads, "{run}, {edited} edited: {exported:?}");
        }
    }
}

/// R17L-08: a tcolorbox listing also runs its body unless it says `listing only`.
#[test]
fn submission_inputs_follow_a_tcolorbox_example_that_runs() {
    for (declaration, runs) in [
        ("\\NewTCBListing{myexample}{}{listing and text}", true),
        ("\\newtcblisting{myexample}{colback=red}", true),
        ("\\newtcblisting[auto counter]{myexample}[2][]{title={#2},listing only,#1}", false),
        ("\\DeclareTCBListing{myexample}{ O{} m }{listing only}", false),
        ("\\newtcblisting{myexample}[1][language={[LaTeX]TeX}]{listing only,listing options={#1}}", false),
        ("\\newtcblisting{other}{listing only}\\newtcblisting{myexample}{}", true),
    ] {
        let (dir, main) = project("tcb-example", &[
            ("main.tex", "\\documentclass{article}\n\\usepackage{myboxes}\n\\begin{document}\n\\begin{myexample}\n\\input{answer}\n\\end{myexample}\n\\end{document}\n"),
            ("myboxes.sty", &format!("\\RequirePackage{{tcolorbox}}\n{declaration}\n")),
            ("answer.tex", "Answer\n"),
        ]);
        let files = relative(&dir.0, &TeXProjectResolver::new().submission_inputs(&main).files);
        assert_eq!(files.contains(&"answer.tex".to_string()), runs, "{declaration}: {files:?}");
    }
    // A style can make a listing print only: a name it shows need not exist.
    let (dir, main) = project("tcb-style", &[
        ("main.tex", "\\documentclass{article}\n\\usepackage{myboxes}\n\\begin{document}\n\\begin{code}\n\\input{chapters/intro}\n\\includegraphics{photo}\n\\end{code}\n\\end{document}\n"),
        ("myboxes.sty", "\\RequirePackage{tcolorbox}\n\\tcbset{codebox/.style={listing only}}\n\\newtcblisting{code}{codebox}\n"),
    ]);
    assert!(export(&dir.0, &main, &dir.0.join("out.zip")).unwrap().missing_figures.is_empty());
}

/// R17L-09: a bracket under three levels of braces, or beside an escaped brace.
#[test]
fn submission_inputs_read_options_with_brackets_deep_in_braces() {
    for options in [
        "caption={See \\texttt{\\textbf{array[i]}} here}",
        "caption={\\{ array[i] \\}}",
        "caption={A \\} b[i]}, label=x",
        "caption={a\\\nb}",
        "language={[LaTeX]TeX}",
    ] {
        for command in ["\\lstinputlisting", "\\VerbatimInput", "\\includegraphics"] {
            let text = format!("\\documentclass{{article}}\n\\begin{{document}}\n{command}[{options}]{{code.png}}\n\\end{{document}}\n");
            let (dir, main) = project("deep-options", &[("main.tex", &text), ("code.png", "x\n")]);
            let files = relative(&dir.0, &TeXProjectResolver::new().submission_inputs(&main).files);
            assert!(files.contains(&"code.png".to_string()), "{command}[{options}]: {files:?}");
        }
    }
}

/// R17L-11: Biber's own `.bbl` names the cited keys it found no entry for.
#[test]
fn export_names_the_citations_an_unchanged_biber_list_misses() {
    let (dir, main) = project("missing-key", &[
        ("main.tex", "\\documentclass{article}\n\\begin{document}\n\\end{document}\n"),
        ("main.bbl", "\\refsection{0}\n  \\datalist[entry]{nty/global//global/global/global}\n  \\enddatalist\n  \\missing{lost}\n  \\missing{gone too}\n\\endrefsection\n\\refsection{1}\n  \\missing{lost}\n\\endrefsection\n\\endinput\n"),
    ]);
    let report = export(&dir.0, &main, &dir.0.join("out.zip")).unwrap();
    assert_eq!(report.missing_figures, ["\\cite{lost}", "\\cite{gone too}"]);
}

fn paper(preamble: &str, body: &str) -> String {
    format!("\\documentclass{{article}}\n{preamble}\\begin{{document}}\n{body}\n\\end{{document}}\n")
}

/// R18L-14: a conditional a command only names, or an etoolbox test, does not
/// hide the `\end{document}` that ends the paper.
#[test]
fn export_ends_the_paper_after_a_preamble_that_only_names_conditionals() {
    let etoolbox = "\\usepackage{etoolbox}\n";
    for preamble in [
        "\\newif\\ifdraft\n\\drafttrue\n",
        "\\let\\ifdraft\\iftrue\n",
        "\\let\\ifdraft = \\iffalse\n",
        "\\let\\ifdraft\\undefined\n",
        "\\expandafter\\let\\csname ifdraft\\endcsname\\iffalse\n",
        "\\ifdefined\\ifpdf\\else\\newif\\ifpdf\\fi\n",
        "\\ifx\\ifpdf\\undefined\\newif\\ifpdf\\fi\n",
        "\\expandafter\\ifx\\csname ifpdf\\endcsname\\relax\\newif\\ifpdf\\fi\n",
        &format!("{etoolbox}\\ifdef{{\\chapter}}{{}}{{}}\n"),
        &format!("{etoolbox}\\ifdef\\ifpdf{{}}{{}}\n"),
        &format!("{etoolbox}\\newcommand{{\\foo}}{{}}\\ifdefempty{{\\foo}}{{}}{{}}\n"),
        &format!("{etoolbox}\\ifcsdef{{chapter}}{{}}{{}}\\ifnumcomp{{1}}{{<}}{{2}}{{}}{{}}\n"),
    ] {
        let text = format!("{}{}", paper(preamble, "Public"), paper("", "\\includegraphics{secret}\n\\input{notes}"));
        let (dir, main) = project("named-if", &[("main.tex", &text), ("notes.tex", "UNPUBLISHED\n"), ("secret.pdf", "x")]);
        let zip = dir.0.join("out.zip");
        export(&dir.0, &main, &zip).unwrap();
        let Some(read) = read_zip(&zip) else { return };
        assert_eq!(read.keys().collect::<Vec<_>>(), ["main.tex"], "{preamble}");
        assert!(!String::from_utf8_lossy(&read["main.tex"]).contains("UNPUBLISHED"), "{preamble}");
        if let Some(printed) = compiled_text(&read) {
            assert!(printed.contains("Public"), "{preamble}: {printed}");
        }
    }
}

/// R18L-14: a real conditional still hides an end, whatever stands around it.
#[test]
fn export_keeps_what_the_paper_reads_after_an_end_in_a_real_conditional() {
    for (preamble, hidden) in [
        ("", "\\iffalse{}\n\\end{document}\n\\fi"),
        ("\\def\\tokenA{x}\n", "\\expandafter\\iffalse\\tokenA\n\\end{document}\n\\fi"),
        ("\\let\\ifshort\\iffalse\n", "\\ifshort{}\n\\end{document}\n\\fi"),
        ("\\newif\\ifshort\n", "\\ifshort\n\\end{document}\n\\fi"),
        ("", "\\ifx\\undefined\\relax\n\\iftrue\n\\end{document}\n\\fi\n\\end{document}\n\\fi"),
        ("\\newif\\ifblank\n", "\\ifblank\n\\end{document}\n\\fi"),
        ("", "\\ifdefined\\iftrue\\else\n\\end{document}\n\\fi"),
    ] {
        let (dir, main) = project("real-if", &[
            ("main.tex", &paper(preamble, &format!("Start\n{hidden}\n\\input{{late}}"))),
            ("late.tex", "Lateword\n"),
        ]);
        let zip = dir.0.join("out.zip");
        export(&dir.0, &main, &zip).unwrap();
        let Some(read) = read_zip(&zip) else { return };
        assert!(read.values().any(|bytes| String::from_utf8_lossy(bytes).contains("Lateword")), "{hidden}");
        // TeX counts the `\iftrue` it skips over, so that one paper never ends.
        if let Some(printed) = (!hidden.contains("\\ifdefined")).then(|| compiled_text(&read)).flatten() {
            assert!(printed.contains("Lateword"), "{hidden}: {printed}");
        }
    }
}

/// R18L-15: tcolorbox runs the body of its own `tcblisting` unless that says
/// `listing only`; the body is still printed, so its comments stay.
#[test]
fn export_ships_what_a_built_in_tcblisting_runs() {
    for (options, runs) in [
        ("", true),
        ("listing and text", true),
        ("colback=red", true),
        ("listing side text,\n  title={A \\% [b]}", true),
        ("listing only", false),
        ("colback=red,\n  listing only", false),
    ] {
        let body = format!("% \\begin{{tcblisting}}{{}}\n\\begin{{tcblisting}}{{{options}}}\n\\input{{answer}} % shown\n\\end{{tcblisting}}\n\\input{{after}}");
        let (dir, main) = project("built-in-tcb", &[
            ("main.tex", &paper("\\usepackage[listings]{tcolorbox}\n", &body)),
            ("answer.tex", "\\includegraphics{plot}\n"),
            ("plot.png", "x"),
            ("after.tex", "After\n"),
        ]);
        let zip = dir.0.join("out.zip");
        export(&dir.0, &main, &zip).unwrap();
        let Some(read) = read_zip(&zip) else { return };
        assert_eq!(read.contains_key("answer.tex") && read.contains_key("plot.png"), runs, "{options}: {:?}", read.keys());
        let main_text = String::from_utf8_lossy(&read["main.tex"]);
        assert!(main_text.contains("\\input{answer} % shown"), "{options}: {main_text}");
        assert!(read.contains_key("after.tex") || main_text.contains("After"), "{options}: {:?}", read.keys());
    }
    // Printed in another listing, or by an undefined starred form, it runs nothing.
    for body in [
        "\\begin{verbatim}\n\\begin{tcblisting}{}\n\\input{answer}\n\\end{tcblisting}\n\\end{verbatim}",
        "\\begin{tcblisting*}{}\n\\input{answer}\n\\end{tcblisting*}",
        "% \\begin{tcblisting}{}\n% \\input{answer}\n% \\end{tcblisting}",
    ] {
        let (dir, main) = project("printed-tcb", &[("main.tex", &paper("", body)), ("answer.tex", "Answer\n")]);
        let files = relative(&dir.0, &TeXProjectResolver::new().submission_inputs(&main).files);
        assert_eq!(files, ["main.tex"], "{body}");
    }
    // The option may come from a style, so a name it shows need not exist.
    let (dir, main) = project("tcb-absent", &[("main.tex", &paper("", "\\begin{tcblisting}{codebox}\n\\input{sub/gone}\n\\includegraphics{photo}\n\\end{tcblisting}"))]);
    let report = export(&dir.0, &main, &dir.0.join("out.zip")).unwrap();
    assert!(report.missing_figures.is_empty(), "{report:?}");
}

/// R18L-13: the readers of subfiles, standalone and animate name their files.
#[test]
fn export_collects_the_files_of_named_readers_without_a_recorder() {
    let (pdf, compiled) = text_pdf("Frameword");
    let standalone = "\\documentclass{standalone}\n\\begin{document}\nChapterword\n\\end{document}\n";
    for (preamble, body, expected) in [
        ("\\usepackage{subfiles}\n", "\\subfileinclude{chapters/a}", &["chapters/a.tex"][..]),
        ("\\usepackage{standalone}\n", "\\includestandalone[width=2cm]{chapters/a}", &["chapters/a.tex"]),
        ("\\usepackage[mode=image|tex]{standalone}\n", "\\includestandalone{chapters/a}", &["chapters/a.pdf", "chapters/a.tex"]),
        ("\\usepackage{graphicx,animate}\n", "\\animategraphics[loop]{2}{figs/f-}{1}{3}", &["figs/f-1.pdf", "figs/f-2.pdf", "figs/f-3.pdf"]),
        ("\\usepackage{graphicx,animate}\n", "\\animategraphics[every=2]{2}{figs/f-}{3}{1}", &["figs/f-1.pdf", "figs/f-3.pdf"]),
        ("\\usepackage{graphicx,animate}\n\\graphicspath{{figs/}}\n", "\\animategraphics{2}{f-}{08}{10}", &["figs/f-08.pdf", "figs/f-09.pdf", "figs/f-10.pdf"]),
        ("\\usepackage{graphicx,animate}\n", "\\animategraphics{2}{figs/f-1}{}{}", &["figs/f-1.pdf"]),
    ] {
        let (dir, main) = project("named-reader", &[("main.tex", &paper(preamble, body)), ("chapters/a.tex", standalone), ("figs/readme", "")]);
        std::fs::write(dir.0.join("chapters/a.pdf"), &pdf).unwrap();
        for frame in ["1", "2", "3", "08", "09", "10"] {
            std::fs::write(dir.0.join(format!("figs/f-{frame}.pdf")), &pdf).unwrap();
        }
        let zip = dir.0.join("out.zip");
        let report = export(&dir.0, &main, &zip).unwrap();
        assert!(report.missing_figures.is_empty() && report.build_first.is_none(), "{body}: {report:?}");
        let Some(read) = read_zip(&zip) else { return };
        let shipped: Vec<&str> = read.keys().map(String::as_str).filter(|name| *name != "main.tex").collect();
        assert_eq!(shipped, expected, "{body}");
        if compiled {
            compiled_text(&read);
        }
    }
    // Its file is required like that of any other `\include`.
    let (dir, main) = project("subfileinclude-gone", &[("main.tex", &paper("", "\\subfileinclude{sub/gone}"))]);
    assert!(matches!(export(&dir.0, &main, &dir.0.join("out.zip")), Err(ExportError::Failed(detail)) if detail.contains("sub/gone")));
}

/// R18L-13: without a recorder, a read only a build can follow is named, and a
/// build is advised unless the recipe has shown that it writes no recorder.
#[test]
fn export_names_what_only_a_recorder_can_follow() {
    for (preamble, body, named) in [
        ("\\newcommand{\\dir}{chapters}\n", "\\input{\\dir/a}", Some("\\input{\\dir/a}")),
        ("\\newcommand{\\chap}[1]{\\input{chapters/#1}}\n", "\\chap{a}", Some("\\input{chapters/#1}")),
        ("\\NewDocumentCommand{\\chap}{m}{\\include{chapters/#1}}\n", "\\chap{a}", Some("\\include{chapters/#1}")),
        ("", "\\def\\file{chapters/a}\\input\\file", Some("\\input \\file")),
        ("\\usepackage{import}\n\\def\\dir{chapters/}\n", "\\import{\\dir}{a}", Some("\\import{\\dir}{a}")),
        ("\\usepackage{pgffor}\n", "\\foreach \\n in {a}{\\input{chapters/\\n}}", Some("\\input{chapters/\\n}")),
        ("\\usepackage{pgfplots}\n\\def\\dir{data}\n", "\\addplot table {\\dir/x.csv};", Some("\\addplot{\\dir/x.csv}")),
        ("\\usepackage{animate}\n", "\\animategraphics{2}{figs/f-}{1}{4}", Some("\\animategraphics{figs/f-}{1}{4}")),
        ("\\usepackage{animate}\n\\def\\dir{figs}\n", "\\animategraphics{2}{\\dir/f-}{1}{4}", Some("\\animategraphics{\\dir/f-}{1}{4}")),
        // Nothing the build reads is unknown here.
        ("\\newcommand{\\chap}[1]{\\input{chapters/#1}}\n", "Text", None),
        ("\\newcommand{\\chap}[1]{\\input{chapters/#1}}\n", "% \\chap{a}\n\\verb|\\input{\\dir/a}|", None),
        ("\\let\\oldinput\\input\n\\def\\input#1{\\oldinput{#1}}\n", "Text", None),
        ("", "\\iffalse\\input{\\dir/a}\\fi", None),
        ("", "\\InputIfFileExists{\\jobname.cfg}{}{}", None),
        ("", "\\IfFileExists{\\jobname.cfg}{\\input{\\jobname.cfg}}{}", None),
        ("\\usepackage{pgfplotstable}\n", "\\pgfplotstabletypeset{\\mytable}\\pgfplotstabletypeset{1.5\\\\2.5\\\\}", None),
    ] {
        let (dir, main) = project("dynamic", &[
            ("main.tex", &paper(preamble, body)),
            ("chapters/a.tex", "A\n"),
            ("figs/f-1.pdf", "x"),
        ]);
        let zip = dir.0.join("out.zip");
        let report = export(&dir.0, &main, &zip).unwrap_or_else(|e| panic!("{body}: {e:?}"));
        assert_eq!(report.missing_figures, named.into_iter().collect::<Vec<_>>(), "{body}");
        assert_eq!(report.build_first, named.map(|_| "submission.recorder_absent"), "{body}");
        // This recipe wrote the PDF and no recorder: another build adds nothing.
        std::fs::write(dir.0.join("main.pdf"), "%PDF-1.5").unwrap();
        let report = export(&dir.0, &main, &zip).unwrap();
        assert_eq!(report.missing_figures, named.into_iter().collect::<Vec<_>>(), "{body}");
        assert_eq!(report.build_first, None, "{body}");
        // A recorder of these sources knows every file, so nothing is left to say.
        std::fs::write(dir.0.join("main.fls"), format!("PWD {}\nINPUT ./main.tex\n", dir.0.display())).unwrap();
        let report = export(&dir.0, &main, &zip).unwrap();
        assert!(report.missing_figures.is_empty() && report.build_first.is_none(), "{body}: {report:?}");
    }
    // A style: a macro the paper uses, or a name with a folder, but not what a
    // package reads of its own in TeX's tree.
    for (style, named) in [
        ("\\newcommand{\\chap}[1]{\\input{#1}}\n", &["\\input{#1}"][..]),
        ("\\newcommand{\\chap}[1]{}\n\\def\\cover{\\input{\\dir/a}}\n\\AtEndDocument{\\cover}\n", &["\\input{\\dir/a}"]),
        ("\\newcommand{\\chap}[1]{\\my@read}\n\\def\\my@read{\\input{size1\\@ptsize.clo}}\n\\input{\\jobname.cfg}\n", &[]),
    ] {
        let (dir, main) = project("dynamic-style", &[
            ("main.tex", &paper("\\usepackage{local}\n", "\\chap{chapters/a}")),
            ("local.sty", style),
            ("chapters/a.tex", "A\n"),
        ]);
        assert_eq!(export(&dir.0, &main, &dir.0.join("out.zip")).unwrap().missing_figures, named, "{style}");
    }
    // A read added after the build is not in its recorder.
    let (dir, main) = project("dynamic-later", &[("main.tex", &paper("\\def\\dir{chapters}\n", "\\input{\\dir/a}")), ("chapters/a.tex", "A\n")]);
    let fls = dir.0.join("main.fls");
    std::fs::write(&fls, format!("PWD {}\nINPUT ./main.tex\n", dir.0.display())).unwrap();
    let day_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(86_400);
    std::fs::File::options().write(true).open(&fls).unwrap().set_modified(day_ago).unwrap();
    let report = export(&dir.0, &main, &dir.0.join("out.zip")).unwrap();
    assert_eq!((report.missing_figures, report.build_first), (vec!["\\input{\\dir/a}".to_string()], Some("submission.recorder_stale")));
    for lang in ["en", "ko"] {
        for key in ["submission.recorder_stale", "submission.recorder_absent"] {
            assert_ne!(pitex_shell::l10n::tr(lang, key), key);
        }
    }
}

/// R18L-15: what a `tcblisting` shows says nothing about the paper around it,
/// whether a style makes it only print or not.
#[test]
fn export_reads_the_paper_around_a_tcblisting_as_written() {
    let preamble = "\\usepackage{graphicx}\\usepackage[listings]{tcolorbox}\n\\tcbset{latexcode/.style={listing only}}\n";
    let shown = |text: &str| format!("\\begin{{tcblisting}}{{latexcode}}\n{text}\n\\end{{tcblisting}}\n");
    for text in ["\\begin{comment}", "\\begin{lstlisting}[language=C]", "\\iffalse", "\\verb|", "\\end{document}", "{"] {
        let body = format!("{}\\includegraphics{{plot}}\n\\lstinputlisting{{code.c}}", shown(text));
        let (dir, main) = project("tcb-around", &[("main.tex", &paper(preamble, &body)), ("plot.png", "x"), ("code.c", "int x;\n")]);
        let files = relative(&dir.0, &TeXProjectResolver::new().submission_inputs(&main).files);
        assert_eq!(files, ["code.c", "main.tex", "plot.png"], "{text}");
    }
    for (text, read) in [("\\iffalse", "\\input{sub/gone}"), ("\\includeonly{x}", "\\include{sub/gone}"), ("\\begin{comment}", "\\input{sub/gone}")] {
        let (dir, main) = project("tcb-gone", &[("main.tex", &paper(preamble, &format!("{}{read}", shown(text))))]);
        assert!(
            matches!(export(&dir.0, &main, &dir.0.join("out.zip")), Err(ExportError::Failed(detail)) if detail.contains("gone")),
            "{text}"
        );
    }
    let figure = "\\includegraphics{photo}";
    let (dir, main) = project("tcb-photo", &[("main.tex", &paper(preamble, &format!("{}{figure}", shown(figure))))]);
    assert_eq!(export(&dir.0, &main, &dir.0.join("out.zip")).unwrap().missing_figures, ["photo"]);

    // Each body is read by itself, in the `\graphicspath` around it; what it
    // skips does not ship.
    let body = format!(
        "\\graphicspath{{{{a/}}}}\n{}{}\\graphicspath{{{{b/}}}}",
        shown("\\begin{comment}"),
        shown("\\includegraphics{plot}\n\\iffalse\\input{private}\\fi")
    );
    let (dir, main) = project("tcb-each", &[("main.tex", &paper(preamble, &body)), ("a/plot.png", "x"), ("b/plot.png", "x"), ("private.tex", "x")]);
    let files = relative(&dir.0, &TeXProjectResolver::new().submission_inputs(&main).files);
    assert_eq!(files, ["a/plot.png", "main.tex"]);
}

/// R18L-15: a comment may stand before or in the options.
#[test]
fn export_ships_what_a_tcblisting_with_commented_options_runs() {
    for (options, runs) in [
        ("%\n{colback=red}", true),
        ("{colback=red, % }\n  colframe=blue}", true),
        ("{colback=red, % listing only\n  colframe=blue}", true),
        ("% {}\n{listing only}", false),
    ] {
        let body = format!("\\begin{{tcblisting}}{options}\n\\input{{answer}}\n\\end{{tcblisting}}");
        let (dir, main) = project("tcb-comment", &[("main.tex", &paper("\\usepackage[listings]{tcolorbox}\n", &body)), ("answer.tex", "Answer\n")]);
        let files = relative(&dir.0, &TeXProjectResolver::new().submission_inputs(&main).files);
        assert_eq!(files.contains(&"answer.tex".to_string()), runs, "{options}");
    }
}

/// R18L-14: a paper or its style may give a real conditional an etoolbox name.
#[test]
fn export_keeps_what_follows_an_end_in_a_conditional_with_an_etoolbox_name() {
    for (preamble, style) in [
        ("\\let\\ifundef\\iffalse\n", ""),
        ("\\let\\ifbool=\\iffalse\n", ""),
        ("\\newif \\ifundef\n", ""),
        ("\\usepackage{loc}\n", "\\newif\\ifundef\n"),
    ] {
        let name = if preamble.contains("ifbool") { "ifbool" } else { "ifundef" };
        let (dir, main) = project("etoolbox-name", &[
            ("main.tex", &paper(preamble, &format!("Start\n\\{name}\n\\end{{document}}\n\\fi\n\\input{{late}}"))),
            ("loc.sty", style),
            ("late.tex", "Lateword\n"),
        ]);
        let zip = dir.0.join("out.zip");
        export(&dir.0, &main, &zip).unwrap();
        let Some(read) = read_zip(&zip) else { return };
        assert!(read.values().any(|bytes| String::from_utf8_lossy(bytes).contains("Lateword")), "{preamble}");
        if let Some(printed) = compiled_text(&read) {
            assert!(printed.contains("Lateword"), "{preamble}: {printed}");
        }
    }
}

/// R18L-13: reads behind a copied macro, in a group after a definition, of a
/// database and of an animation's timeline are named too.
#[test]
fn export_names_reads_behind_copies_groups_databases_and_timelines() {
    let chap = "\\newcommand{\\chap}[1]{\\input{sub/#1}}\n";
    let bib = "\\cite{a}\\bibliographystyle{plain}\\bibliography{\\dir/refs}";
    for (preamble, body, named) in [
        (format!("{chap}\\let\\ch\\chap\n"), "\\ch{a}", Some("\\input{sub/#1}")),
        (format!("{chap}\\let\\ch=\\chap\\let\\c\\ch\n"), "\\c{a}", Some("\\input{sub/#1}")),
        (format!("{chap}\\let\\ch\\chap\n"), "Text", None),
        ("\\newcommand{\\dir}{sub}\\newcommand{\\blue}{x}\n".into(), "{\\small\\input{\\dir/a}}", Some("\\input{\\dir/a}")),
        ("\\newcommand{\\dir}{sub}\n".into(), "\\newcommand{\\blue}{x}\n{\\small\\input{\\dir/a}}", Some("\\input{\\dir/a}")),
        ("\\newcommand{\\chap}[2][{x}]{\\input{sub/#2}}\n".into(), "Text", None),
        ("\\def\\chap#1#2{\\input{sub/#2}}\n".into(), "Text", None),
        ("\\def\\dir{sub}\n".into(), bib, Some("\\bibliography{\\dir/refs}")),
        ("\\usepackage{biblatex}\\def\\dir{sub}\\addbibresource{\\dir/refs.bib}\n".into(), "\\cite{a}", Some("\\addbibresource{\\dir/refs.bib}")),
        ("\\usepackage{animate}\n".into(), "\\animategraphics[loop,timeline=gone.txt]{2}{f-}{1}{1}", Some("timeline=gone.txt")),
    ] {
        let (dir, main) = project("dynamic-more", &[
            ("main.tex", &paper(&preamble, body)),
            ("sub/a.tex", "A\n"),
            ("sub/refs.bib", "@misc{a, title={T}}\n"),
            ("f-1.png", "x"),
        ]);
        let report = export(&dir.0, &main, &dir.0.join("out.zip")).unwrap();
        assert_eq!(report.missing_figures, named.into_iter().collect::<Vec<_>>(), "{preamble}{body}");
        assert_eq!(report.build_first, named.map(|_| "submission.recorder_absent"), "{preamble}{body}");
    }
    // The archive's `.bbl` replaces the database.
    let (dir, main) = project("dynamic-bbl", &[
        ("main.tex", &paper("\\def\\dir{sub}\n", bib)),
        ("sub/refs.bib", "@misc{a, title={T}}\n"),
        ("main.bbl", "\\begin{thebibliography}{1}\n\\bibitem{a} T.\n\\end{thebibliography}\n"),
    ]);
    let report = export(&dir.0, &main, &dir.0.join("out.zip")).unwrap();
    assert!(report.missing_figures.is_empty() && report.build_first.is_none(), "{report:?}");
    let (dir, main) = project("timeline", &[
        ("main.tex", &paper("\\usepackage{animate}\n", "\\animategraphics[timeline=tl.txt]{2}{f-}{1}{2}")),
        ("tl.txt", "::0\n::1\n"),
        ("f-1.png", "x"),
        ("f-2.png", "x"),
    ]);
    let files = relative(&dir.0, &TeXProjectResolver::new().submission_inputs(&main).files);
    assert_eq!(files, ["f-1.png", "f-2.png", "main.tex", "tl.txt"]);
}

/// R18L-13: `\jobname` is the main file's name, so a read by it is known.
#[test]
fn export_knows_the_files_named_after_the_job() {
    let bbl = "\\begin{thebibliography}{1}\n\\bibitem{a} T.\n\\end{thebibliography}\n";
    let (dir, main) = project("jobname-bbl", &[("main.tex", &paper("", "\\cite{a}\\input{\\jobname.bbl}")), ("main.bbl", bbl)]);
    let zip = dir.0.join("out.zip");
    // Also after an edit since the last build.
    for recorder in [false, true] {
        if recorder {
            let fls = dir.0.join("main.fls");
            std::fs::write(&fls, format!("PWD {}\nINPUT ./main.tex\nINPUT ./main.bbl\n", dir.0.display())).unwrap();
            let day_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(86_400);
            std::fs::File::options().write(true).open(&fls).unwrap().set_modified(day_ago).unwrap();
        }
        let report = export(&dir.0, &main, &zip).unwrap();
        assert!(report.missing_figures.is_empty() && report.build_first.is_none(), "{report:?}");
        let Some(read) = read_zip(&zip) else { return };
        assert_eq!(read.keys().collect::<Vec<_>>(), ["main.bbl", "main.tex"]);
    }
    let (dir, main) = project("jobname-none", &[("main.tex", &paper("", "\\input{\\jobname.bbl}\\input{\\jobname-gone}"))]);
    let report = export(&dir.0, &main, &dir.0.join("out.zip")).unwrap();
    assert_eq!(report.missing_figures, ["\\input{\\jobname-gone}", "\\input{\\jobname.bbl}"]);

    let (dir, main) = project("jobname-more", &[
        ("main.tex", &paper("\\usepackage{listings}\n", "\\input{\\jobname-tables}\\lstinputlisting{\\jobname.c}\\InputIfFileExists{\\jobname.cfg}{}{}")),
        ("main-tables.tex", "Tableword \\input{deep}\n"),
        ("deep.tex", "Deepword\n"),
        ("main.c", "int x;\n"),
        ("main.cfg", "\\relax\n"),
    ]);
    let zip = dir.0.join("out.zip");
    let report = export(&dir.0, &main, &zip).unwrap();
    assert!(report.missing_figures.is_empty() && report.build_first.is_none(), "{report:?}");
    let files = relative(&dir.0, &TeXProjectResolver::new().submission_inputs(&main).files);
    assert_eq!(files, ["deep.tex", "main-tables.tex", "main.c", "main.cfg", "main.tex"]);
    let Some(read) = read_zip(&zip) else { return };
    if let Some(printed) = compiled_text(&read) {
        assert!(printed.contains("Tableword") && printed.contains("Deepword"), "{printed}");
    }
}

/// R19M-01 & R19M-02: `\endinput` inside a conditional or after text, and
/// `standalone`/`docmute` sub-documents with `\documentclass`/`\begin{document}`,
/// disable flattening so the exported bundle compiles identically to the paper.
#[test]
fn r19_export_handles_endinput_and_standalone_docmute_subdocuments() {
    let cases = [
        (
            "r19-include-guard",
            vec![
                ("main.tex", "\\documentclass{article}\n\\input{macros}\n\\begin{document}\n\\input{one}\nClosing \\myname.\n\\end{document}\n"),
                ("macros.tex", "\\ifdefined\\loaded\\endinput\\fi\n\\def\\loaded{1}\n\\newcommand{\\myname}{Pitex}\n"),
                ("one.tex", "\\input{macros}\nChapter by \\myname.\n"),
            ],
            false,
        ),
        (
            "r19-ifdraft-endinput",
            vec![
                ("main.tex", "\\documentclass{article}\n\\newif\\ifdraft\\draftfalse\n\\begin{document}\nIntro.\n\\input{app}\nClosing.\n\\end{document}\n"),
                ("app.tex", "Appendix.\n\\ifdraft\n\\endinput\n\\fi\nPrinted appendix.\n"),
            ],
            false,
        ),
        (
            "r19-inline-endinput",
            vec![
                ("main.tex", "\\documentclass{article}\n\\begin{document}\nIntro.\n\\input{one}\nClosing.\n\\end{document}\n"),
                ("one.tex", "Chapter one. \\endinput\nPrivate notes.\n"),
            ],
            false,
        ),
        (
            "r19-lone-endinput-control",
            vec![
                ("main.tex", "\\documentclass{article}\n\\begin{document}\nIntro.\n\\input{one}\nClosing.\n\\end{document}\n"),
                ("one.tex", "Chapter one.\n\\endinput\nPrivate notes.\n"),
            ],
            true,
        ),
        (
            "r19-standalone-subdoc",
            vec![
                ("main.tex", "\\documentclass{article}\n\\usepackage{standalone}\n\\begin{document}\nIntro.\n\\input{figs/plot}\nClosing.\n\\end{document}\n"),
                ("figs/plot.tex", "\\documentclass{standalone}\n\\begin{document}\nStandalone text\n\\end{document}\n"),
            ],
            false,
        ),
        (
            "r19-docmute-subdoc",
            vec![
                ("main.tex", "\\documentclass{article}\n\\usepackage{docmute}\n\\begin{document}\nIntro.\n\\input{one}\nClosing.\n\\end{document}\n"),
                ("one.tex", "\\documentclass{article}\n\\begin{document}\nDocmute text\n\\end{document}\n"),
            ],
            false,
        ),
    ];
    let has_latexpand = Command::new("latexpand").arg("--help").output().is_ok();
    for (tag, files, should_flatten) in cases {
        let (dir, main) = project(tag, &files);
        let zip = dir.0.join("out.zip");
        let report = export(&dir.0, &main, &zip).unwrap();
        if has_latexpand {
            assert_eq!(report.latexpand, should_flatten, "{tag}: {report:?}");
        }
        let Some(()) = run(&dir.0, "pdflatex", &["-interaction=nonstopmode", "-halt-on-error", "main.tex"]) else { continue };
        let paper = pdf_text(&dir.0.join("main.pdf"));
        let Some(read) = read_zip(&zip) else { continue };
        assert_eq!(compiled_text(&read).unwrap(), paper, "{tag}");
    }
}

/// R19M-03 & R19M-07: join hazards (unspaced `%`, trailing control word,
/// control word before `\input`) and Beamer `frame` / brace-unsafe `\input`
/// preserve exact TeX output, while harmless `\resizebox{...}{!}{\input{table}}`
/// stays flattenable.
#[test]
fn r19_export_guards_input_joins_frames_and_braced_inputs() {
    let has_latexpand = Command::new("latexpand").arg("--help").output().is_ok();
    let cases = [
        (
            "r19-join-pct",
            vec![
                ("main.tex", "\\documentclass{article}\n\\begin{document}\nAccuracy is \\input{acc} on the test set.\n\\end{document}\n"),
                ("acc.tex", "93.2%"),
            ],
            false,
        ),
        (
            "r19-join-cmd",
            vec![
                ("main.tex", "\\documentclass{article}\n\\begin{document}\nBuilt with \\input{tool}\non Linux.\n\\end{document}\n"),
                ("tool.tex", "the \\TeX\n"),
            ],
            false,
        ),
        (
            "r19-join-ifdraft",
            vec![
                ("main.tex", "\\documentclass{article}\n\\newif\\ifdraft\\draftfalse\n\\begin{document}\nIntro. \\ifdraft\\input{draft}\\else FINAL\\fi\n\\end{document}\n"),
                ("draft.tex", "DRAFT TEXT\n"),
            ],
            false,
        ),
        (
            "r19-frame-listing",
            vec![
                ("main.tex", "\\documentclass{beamer}\n\\usepackage{listings}\n\\begin{document}\n\\begin{frame}{Code}\n\\input{code}\n\\end{frame}\n\\end{document}\n"),
                ("code.tex", "The code:\n\\begin{lstlisting}\nint x = 10;\n\\end{lstlisting}\nDone.\n"),
            ],
            false,
        ),
        (
            "r19-braced-verb",
            vec![
                ("main.tex", "\\documentclass{article}\n\\begin{document}\n\\fbox{\\parbox{5cm}{\\input{code}}}\nClosing.\n\\end{document}\n"),
                ("code.tex", "Run \\verb|a_b| now.\n"),
            ],
            false,
        ),
        (
            "r19-braced-para",
            vec![
                ("main.tex", "\\documentclass{article}\n\\begin{document}\n\\textbf{\\input{x}}\nClosing.\n\\end{document}\n"),
                ("x.tex", "First paragraph.\n\nSecond paragraph.\n"),
            ],
            false,
        ),
        (
            "r19-resizebox-control",
            vec![
                ("main.tex", "\\documentclass{article}\n\\usepackage{graphicx}\n\\begin{document}\n\\resizebox{0.5\\textwidth}{!}{\\input{table}}\n\\end{document}\n"),
                ("table.tex", "\\begin{tabular}{ll}\na & b \\\\\nc & d\n\\end{tabular}\n"),
            ],
            true,
        ),
    ];
    for (tag, files, should_flatten) in cases {
        let (dir, main) = project(tag, &files);
        let zip = dir.0.join("out.zip");
        let report = export(&dir.0, &main, &zip).unwrap();
        if has_latexpand {
            assert_eq!(report.latexpand, should_flatten, "{tag}: {report:?}");
        }
        let Some(()) = run(&dir.0, "pdflatex", &["-interaction=nonstopmode", "-halt-on-error", "main.tex"]) else { continue };
        let paper = pdf_text(&dir.0.join("main.pdf"));
        let Some(read) = read_zip(&zip) else { continue };
        assert_eq!(compiled_text(&read).unwrap(), paper, "{tag}");
    }
}

/// R19M-05, R19M-08/R19L-41, R19M-09, R19M-42, R19L-40: fontspec `Path=` ships
/// only referenced fonts (never unrelated fonts in the same folder) and reports
/// macro paths; `xr` ships `<name>.aux` or reports it missing; comment-only
/// included `.tex` ships `%\n`; `moreverb` listings keep `%`; `curve` ships
/// `main.bbl` beside `main.tex` without `--expand-bbl`.
#[test]
fn r19_export_fontspec_xr_comment_only_listings_and_curve_bibliography() {
    // R19M-05: referenced font only, unrelated font excluded, macro Path= reported.
    let (dir, main) = project(
        "r19-fontspec",
        &[
            (
                "main.tex",
                "\\documentclass{article}\n\\usepackage{fontspec}\n\\setmainfont{MyBody.otf}[Path=fonts/]\n\\newfontfamily\\dyn[Path=\\fontdir/]{Dyn.otf}\n\\begin{document}\nHi\n\\end{document}\n",
            ),
            ("fonts/MyBody.otf", "OTTO-body"),
            ("fonts/CommercialUnrelated.otf", "OTTO-secret"),
        ],
    );
    let zip = dir.0.join("out.zip");
    let report = export(&dir.0, &main, &zip).unwrap();
    assert!(report.missing_figures.contains(&"\\fontdir/".to_string()), "{report:?}");
    let Some(read) = read_zip(&zip) else { return };
    assert!(read.contains_key("fonts/MyBody.otf"), "{:?}", read.keys().collect::<Vec<_>>());
    assert!(!read.contains_key("fonts/CommercialUnrelated.otf"), "{:?}", read.keys().collect::<Vec<_>>());

    // R19M-09: xr `\externaldocument` ships existing `.aux` and reports absent ones.
    let (dir, main) = project(
        "r19-xr",
        &[
            (
                "main.tex",
                "\\documentclass{article}\n\\usepackage{xr}\n\\externaldocument{supp}\n\\externaldocument[A-]{absent}[absent.pdf]\n\\begin{document}\nSee \\ref{sec:s}.\n\\end{document}\n",
            ),
            ("supp.aux", "\\relax\n\\newlabel{sec:s}{{2}{1}}\n"),
        ],
    );
    let zip = dir.0.join("out.zip");
    let report = export(&dir.0, &main, &zip).unwrap();
    assert!(report.missing_figures.contains(&"absent.aux".to_string()), "{report:?}");
    let Some(read) = read_zip(&zip) else { return };
    assert!(read.contains_key("supp.aux"), "{:?}", read.keys().collect::<Vec<_>>());

    // R19M-42: comment-only included `.tex` ships `%\n` instead of 0 bytes.
    let (dir, main) = project(
        "r19-comment-only",
        &[
            (
                "main.tex",
                "\\documentclass{article}\n\\usepackage{import}\n\\begin{document}\n\\everypar{[P]}Before \\input{note} after.\n\\import{./}{one}\n\\end{document}\n",
            ),
            ("note.tex", "% nothing yet\n"),
            ("one.tex", "\nChapter.\n"),
        ],
    );
    let zip = dir.0.join("out.zip");
    let _ = export(&dir.0, &main, &zip).unwrap();
    let Some(read) = read_zip(&zip) else { return };
    assert_eq!(read.get("note.tex").map(Vec::as_slice), Some(b"%\n".as_slice()));
    if run(&dir.0, "pdflatex", &["-interaction=nonstopmode", "-halt-on-error", "main.tex"]).is_some() {
        let paper = pdf_text(&dir.0.join("main.pdf"));
        assert_eq!(compiled_text(&read).unwrap(), paper);
    }

    // R19M-08 / R19L-41: `%` lines inside moreverb/spverbatim/codehigh stay intact.
    let (dir, main) = project(
        "r19-moreverb",
        &[(
            "main.tex",
            "\\documentclass{article}\n\\usepackage{moreverb}\n\\begin{document}\n\\begin{verbatimtab}\nx = 10 % 3\n% printed tab\n\\end{verbatimtab}\n\\begin{boxedverbatim}\n% printed boxed\n\\end{boxedverbatim}\n% real comment\n\\end{document}\n",
        )],
    );
    let zip = dir.0.join("out.zip");
    let _ = export(&dir.0, &main, &zip).unwrap();
    let Some(read) = read_zip(&zip) else { return };
    let shipped = std::str::from_utf8(&read["main.tex"]).unwrap();
    assert!(shipped.contains("% printed tab\n"), "{shipped}");
    assert!(shipped.contains("% printed boxed\n"), "{shipped}");
    assert!(!shipped.contains("% real comment"), "{shipped}");

    // R19L-40: `curve` class keeps `\bibliography{refs}` and ships `main.bbl` beside `main.tex`.
    let (dir, main) = project(
        "r19-curve",
        &[
            ("refs.bib", "@article{k, author={Doe, Jane}, title={One}, journal={J}, year={2020}}\n"),
            ("main.tex", "\\documentclass{curve}\n\\leftheader{Left}\n\\rightheader{Right}\n\\title{CV}\n\\begin{document}\n\\makeheaders[t]\n\\maketitle\n\\nocite{*}\n\\bibliographystyle{plain}\n\\bibliography{refs}\n\\end{document}\n"),
        ],
    );
    if run(&dir.0, "latexmk", &["-norc", "-pdf", "-interaction=nonstopmode", "-halt-on-error", "main.tex"]).is_some() {
        let zip = dir.0.join("out.zip");
        let _ = export(&dir.0, &main, &zip).unwrap();
        let Some(read) = read_zip(&zip) else { return };
        assert!(read.contains_key("main.bbl"), "{:?}", read.keys().collect::<Vec<_>>());
        let shipped_main = std::str::from_utf8(&read["main.tex"]).unwrap();
        assert!(shipped_main.contains("\\bibliography{refs}"), "{shipped_main}");
        let verify = TempDir::new("r19-curve-out");
        for (name, bytes) in &read {
            let p = verify.0.join(name);
            if let Some(parent) = p.parent() {
                std::fs::create_dir_all(parent).unwrap();
            }
            std::fs::write(p, bytes).unwrap();
        }
        assert!(
            run(&verify.0, "latexmk", &["-norc", "-pdf", "-interaction=nonstopmode", "-halt-on-error", "main.tex"]).is_some(),
            "exported curve CV must typeset cleanly"
        );
    }
}

#[test]
fn r19_stage3_export_ignores_inactive_and_post_end_document_fonts_and_xr_and_guards_joins() {
    // BLOCK-2a: fontspec and xr references behind `\end{document}` must neither ship nor report missing.
    let (dir, main) = project(
        "r19-s3-after-end",
        &[
            (
                "main.tex",
                "\\documentclass{article}\n\\begin{document}\nPublic.\n\\end{document}\n\\setmainfont{Secret.otf}[Path=fonts/]\n\\setmainfont{MissingOld.otf}[Path=fonts/]\n\\externaldocument{secret}\n\\externaldocument{missingold}\n",
            ),
            ("fonts/Secret.otf", "SECRET-FONT"),
            ("secret.aux", "\\relax\n\\newlabel{sec:priv}{{1}{1}}\n"),
        ],
    );
    let zip = dir.0.join("out.zip");
    let report = export(&dir.0, &main, &zip).unwrap();
    assert!(report.missing_figures.is_empty(), "dead post-end refs leaked into missing: {report:?}");
    let Some(read) = read_zip(&zip) else { return };
    assert_eq!(read.keys().cloned().collect::<Vec<_>>(), vec!["main.tex".to_string()]);

    // BLOCK-2b: fontspec, `\defaultfontfeatures`, and xr inside `\iffalse ... \fi` must neither leak nor corrupt active `Path=`.
    let (dir, main) = project(
        "r19-s3-iffalse",
        &[
            (
                "main.tex",
                "\\documentclass{article}\n\\usepackage{fontspec}\n\\usepackage{xr}\n\\iffalse\n\\defaultfontfeatures{Path=old/}\n\\setmainfont{Secret.otf}[Path=fonts/]\n\\setmainfont{MissingOld.otf}[Path=fonts/]\n\\externaldocument{secret}\n\\externaldocument{missingold}\n\\fi\n\\setmainfont{Active.otf}[Path=live/]\n\\begin{document}\nPublic.\n\\end{document}\n",
            ),
            ("fonts/Secret.otf", "SECRET-FONT"),
            ("old/Active.otf", "OLD-FONT"),
            ("live/Active.otf", "LIVE-FONT"),
            ("secret.aux", "\\relax\n\\newlabel{sec:priv}{{1}{1}}\n"),
        ],
    );
    let zip = dir.0.join("out.zip");
    let report = export(&dir.0, &main, &zip).unwrap();
    assert!(report.missing_figures.is_empty(), "iffalse refs leaked into missing: {report:?}");
    let Some(read) = read_zip(&zip) else { return };
    let keys: Vec<_> = read.keys().cloned().collect();
    assert_eq!(keys, vec!["live/Active.otf".to_string(), "main.tex".to_string()]);

    // DEF-2: remaining R19M-03 join-hazard edge cases disable flattening and match pdflatex output.
    for (tag, files) in [
        (
            "r19-s3-comment-inline",
            vec![
                ("main.tex", "\\documentclass{article}\n\\begin{document}\nBefore\\input{part} after.\n\\end{document}\n"),
                ("part.tex", "% only comment\n"),
            ],
        ),
        (
            "r19-s3-transitive-percent",
            vec![
                ("main.tex", "\\documentclass{article}\n\\begin{document}\nAccuracy is \\input{a} on the test set.\n\\end{document}\n"),
                ("a.tex", "\\input{b}\n"),
                ("b.tex", "93.2%"),
            ],
        ),
        (
            "r19-s3-inline-empty",
            vec![
                ("main.tex", "\\documentclass{article}\n\\begin{document}\n\\everypar{[P]}Before \\input{empty} after.\n\\end{document}\n"),
                ("empty.tex", ""),
            ],
        ),
        (
            "r19-s3-inline-leading-blank",
            vec![
                ("main.tex", "\\documentclass{article}\n\\begin{document}\nBefore \\input{lead} after.\n\\end{document}\n"),
                ("lead.tex", "\nHello.\n"),
            ],
        ),
    ] {
        let (dir, main) = project(tag, &files);
        let zip = dir.0.join("out.zip");
        let report = export(&dir.0, &main, &zip).unwrap();
        assert!(!report.latexpand, "{tag} must disable flattening");
        let Some(read) = read_zip(&zip) else { return };
        if run(&dir.0, "pdflatex", &["-interaction=nonstopmode", "-halt-on-error", "main.tex"]).is_some() {
            let paper = pdf_text(&dir.0.join("main.pdf"));
            assert_eq!(compiled_text(&read).unwrap(), paper, "{tag}");
        }
    }

    // DEF-2 braced empty file also disables flattening.
    let (dir, main) = project(
        "r19-s3-braced-empty",
        &[
            ("main.tex", "\\documentclass{article}\n\\begin{document}\n\\textbf{\\input{empty}}\n\\end{document}\n"),
            ("empty.tex", ""),
        ],
    );
    let zip = dir.0.join("out.zip");
    let report = export(&dir.0, &main, &zip).unwrap();
    assert!(!report.latexpand, "braced empty file must disable flattening");
}

/// The bundle of a paper with `preamble` and `body`, `tail` behind its end and
/// `files` beside it, and what its export reports. Where TeX is installed the
/// bundle prints the paper.
fn exported_paper(
    tag: &str,
    preamble: &str,
    body: &str,
    tail: &str,
    files: &[(&str, &str)],
) -> Option<(BTreeMap<String, String>, pitex_shell::submission::ExportReport)> {
    let main_text = format!("{}{tail}", paper(preamble, body));
    let (dir, main) = project(tag, &[&[("main.tex", main_text.as_str())], files].concat());
    let zip = dir.0.join("out.zip");
    let report = export(&dir.0, &main, &zip).unwrap();
    let read = read_zip(&zip)?;
    if run(&dir.0, "pdflatex", &["-interaction=nonstopmode", "-halt-on-error", "main.tex"]).is_some() {
        assert_eq!(compiled_text(&read).unwrap(), pdf_text(&dir.0.join("main.pdf")), "{main_text}");
    }
    let read = read.into_iter().map(|(name, bytes)| (name, String::from_utf8_lossy(&bytes).into_owned())).collect();
    Some((read, report))
}

/// R20D-04: text TeX never reads does not leave with the bundle, and the
/// report says so.
#[test]
fn export_leaves_out_the_text_tex_never_reads() {
    for (preamble, body, tail) in [
        ("", "Text", "Reply to the referees: SECRET\n"),
        ("", "Text", "\\begin{verbatim}\nSECRET\n\\end{verbatim}\n\\end{document}\nSECRET\n"),
        ("\\newif\\ifdraft\n", "Text", "\\ifdraft SECRET\\fi\\iffalse SECRET\\fi SECRET $a\\iff b$\n"),
        ("", "Text \\iffalse SECRET \\fi more", ""),
        ("", "A\n\\iffalse\n\nSECRET % \\fi\nSECRET\n\\else B\\fi C\\footnote{d\\iffalse SECRET {x}\n\ny\\fi e}", ""),
        ("\\newif\\ifdraft\n", "A \\iffalse \\ifdraft SECRET\\else\\ifnum1<2 SECRET\\fi\\fi SECRET\\fi B", ""),
        ("", "\\begin{tabular}{l}a\\\\\n\\iffalse SECRET & b\\\\\n\\fi\n\\hline b\\iffalse SECRET\\fi\\\\\\end{tabular}", ""),
        ("", "$a\\iffalse SECRET_b \\fi^2$", ""),
        ("", "\\input{ch}", ""),
    ] {
        let chapter = ("ch.tex", "Chapter\\iffalse SECRET\\fi\\ one.\n");
        let Some((read, report)) = exported_paper("unread-text", preamble, body, tail, &[chapter]) else { return };
        assert!(read.values().all(|text| !text.contains("SECRET")), "{body} {tail}: {read:?}");
        assert!(report.removed_text && report.kept_text.is_empty(), "{body} {tail}: {report:?}");
    }
    let Some((read, report)) = exported_paper("all-read", "\\newif\\ifdraft\n", "Text\n\\ifdraft x\\fi", "% end\n\n", &[]) else { return };
    assert!(!report.removed_text && report.kept_text.is_empty() && report.kept_comments == 0, "{report:?}");
    assert_eq!(read["main.tex"], paper("\\newif\\ifdraft\n", "Text\n\\ifdraft x\\fi") + "\n");
}

/// R20D-04: where the scan cannot be sure that TeX skips a text, it ships as
/// written and the report names the file, unless the text is printed.
#[test]
fn export_keeps_and_names_text_that_tex_may_read() {
    let listing = "\\usepackage{fancyvrb}\n\\DefineVerbatimEnvironment{code}{Verbatim}{}\n";
    for (preamble, body, tail, named) in [
        ("", "A \\verb|\\end{document}| \\verb|\\iffalse| WORD \\verb|\\fi|", "", false),
        ("", "\\begin{verbatim}\n\\iffalse WORD \\fi\n\\end{document}\n\\end{verbatim}\nWORD", "", false),
        ("\\usepackage{defs}\n", "\\begin{code}\n\\iffalse WORD \\fi\n\\end{document}\n\\end{code}\nWORD", "", false),
        ("\\let\\ifdraft\\iffalse\n", "A \\ifdraft WORD \\fi B", "", false),
        ("\\def\\never{\\end{document}}\n", "A WORD", "", false),
        ("", "A `\\string\\iffalse' WORD `\\string\\fi'", "", false),
        // Another conditional, or a macro, hides the first end.
        ("\\newif\\ifundef\n", "A\n\\ifundef\n\\end{document}\n\\fi\nWORD", "", true),
        ("\\let\\maybe\\iffalse\n", "A\n\\maybe\n\\end{document}\n$a\\iff b$\\fi\nWORD", "", true),
        ("\\long\\def\\skipped#1\\endskipped{}\n", "A\n\\skipped\n\\end{document}\n\\endskipped\nWORD", "", true),
        ("", "A\\makeatletter\\let\\stop\\enddocument\\def\\enddocument{\\let\\enddocument\\stop\\begingroup}\n\\end{document}\nWORD", "", true),
        ("", "{\\let\\iffalse\\iftrue A \\iffalse WORD \\fi B}", "", true),
        ("\\def\\hide{\\iffalse}\n", "A \\hide WORD \\fi B", "", true),
        ("\\newcommand\\draft[1]{\\iffalse #1\\fi}\n", "A \\draft{WORD} B", "", true),
        ("", "{A \\iffalse{\\fi } WORD", "", true),
        ("\\def\\two{b\\fi}\n", "A \\expandafter\\iffalse\\two WORD", "", false),
        ("\\def\\two{b\\fi}\n", "A \\iftrue\\expandafter\\iffalse\\two WORD \\fi B", "", true),
        // TeX does not count the undefined `\ifnope`, so it reads the WORD.
        ("", "A \\iftrue\\iffalse \\ifnope a\\fi WORD \\fi B", "", true),
        ("", "A \\if0 WORD\\fi B", "", true),
        ("", "A \\unless\\iffalse WORD\\fi B", "", false),
        // An environment, or a name for `\\verb`, that may print its text.
        ("\\usepackage{moreverb}\n", "\\begin{listing}{1}\n\\iffalse WORD \\fi\n\\end{listing}", "", true),
        ("\\usepackage{fancyvrb}\n\\newcommand{\\code}{\\Verb}\n", "\\code|\\iffalse WORD \\fi|", "", true),
        ("", "A \\iftrue c\\else WORD\\fi B", "", true),
    ] {
        let Some((read, report)) = exported_paper("read-text", preamble, body, tail, &[("defs.sty", listing)]) else { return };
        assert_eq!(read["main.tex"], paper(preamble, body) + tail, "{report:?}");
        assert!(!report.removed_text, "{body}: {report:?}");
        assert_eq!(report.kept_text, if named { vec!["main.tex"] } else { vec![] }, "{body}");
    }
    let subfile = "\\documentclass[main]{subfiles}\n\\begin{document}\nPart.\n\\end{document}\nWORD\n";
    let kept = exported_paper("subfile-text", "\\usepackage{subfiles}\n", "\\subfile{part}", "", &[("part.tex", subfile)]);
    let Some((read, report)) = kept else { return };
    assert_eq!((read["part.tex"].as_str(), report.kept_text), (subfile, vec!["part.tex".to_string()]));

    // With text behind it on its line, a command the scan does not know may print it.
    let text = paper("", "A").trim_end().to_string() + " WORD\n";
    let (dir, main) = project("end-with-text", &[("main.tex", &text)]);
    let report = export(&dir.0, &main, &dir.0.join("out.zip")).unwrap();
    assert_eq!((report.removed_text, report.kept_text), (false, vec!["main.tex".to_string()]));
}

/// R20D-15: what `main` holds before it changes `%` loses its comments; the
/// report counts those that stay, here and where another file changes `%`.
#[test]
fn export_strips_comments_up_to_the_first_change_of_percent_and_counts_the_rest() {
    let change = "50% \\catcode`\\%=14 % left\n";
    let body = format!("Text % SECRET\n% SECRET\n\\input{{ch}}\nA \\catcode`\\%=12 {change}% left\nB");
    let Some((read, report)) = exported_paper("percent-in-main", "% SECRET\n", &body, "% left\n", &[("ch.tex", "Ch % left\n%%%%\n")])
    else {
        return;
    };
    assert_eq!(read["main.tex"], paper("", &body).replace("% SECRET\n\\input", "\\input").replace("% SECRET", "%") + "% left\n");
    assert_eq!(read["ch.tex"], "Ch % left\n%%%%\n");
    assert_eq!((report.kept_comments, report.commented_files), (4, vec!["ch.tex".to_string(), "main.tex".to_string()]));

    // An environment that may print its text ends the part that is safe.
    let listing = "% SECRET\n\\begin{listing}{1}\nx = 5 % 3\n\\end{listing}\n% left\n";
    let body = format!("{listing}\\catcode`\\%=12 {change}");
    let kept = exported_paper("percent-in-listing", "\\usepackage{moreverb}\n", &body, "", &[]);
    let Some((read, report)) = kept else { return };
    assert_eq!(read["main.tex"], paper("\\usepackage{moreverb}\n", &body.replace("% SECRET\n", "")));
    assert_eq!(report.commented_files, ["main.tex"]);

    // Old Mac line ends hide no comment, and none is left to report.
    let Some((_, report)) = exported_paper("cr-line-ends", "", "A % SECRET\rB", "", &[]) else { return };
    assert_eq!((report.kept_comments, report.commented_files), (0, vec![]));

    let chapter = format!("\\catcode`\\%=12 {change}");
    let kept = exported_paper("percent-in-chapter", "% left\n", "\\input{ch}\n\\iffalse old\\fi", "", &[("ch.tex", &chapter)]);
    let Some((read, report)) = kept else { return };
    assert_eq!(read["main.tex"], paper("% left\n", "\\input{ch}\n\\iffalse old\\fi"));
    assert_eq!((report.kept_comments, report.commented_files), (2, vec!["ch.tex".to_string(), "main.tex".to_string()]));
    assert!(!report.removed_text && !report.latexpand);
    assert_eq!(report.kept_text, ["main.tex"]);
}

/// R20D-05: an input that is not there, which the last build never asked for,
/// is a note. Only a clean log of the recorder's own run proves that: the
/// recorder lists no file TeX failed to open.
#[test]
fn export_names_an_input_the_last_build_never_asked_for() {
    let class = "\\ProvidesClass{local}\n\\newif\\ifsym\n\\ifsym\\input sub/gone \\fi\n\\LoadClass{article}\n";
    let (dir, main) = project("unread-input", &[
        ("main.tex", &paper("", "Text").replace("{article}", "{local}")),
        ("local.cls", class),
    ]);
    let age = |name: &str, seconds: u64| {
        let time = std::time::SystemTime::now() - std::time::Duration::from_secs(seconds);
        std::fs::File::options().write(true).open(dir.0.join(name)).unwrap().set_modified(time).unwrap();
    };
    let (fls, log, zip) = (dir.0.join("main.fls"), dir.0.join("main.log"), dir.0.join("out.zip"));
    let export_after = |recorder: &str, text: Option<&str>, ages: (u64, u64)| {
        std::fs::write(&fls, format!("PWD {}\nINPUT ./main.tex\nINPUT ./local.cls\n{recorder}", dir.0.display())).unwrap();
        age("main.fls", ages.0);
        let _ = std::fs::remove_file(&log);
        if let Some(text) = text {
            std::fs::write(&log, text).unwrap();
            age("main.log", ages.1);
        }
        let _ = std::fs::remove_file(&zip);
        let result = export(&dir.0, &main, &zip);
        assert_eq!(result.is_ok(), zip.exists());
        result
    };
    age("main.tex", 100);
    age("local.cls", 100);
    // pdfTeX shows a line for its warnings too.
    let wrote = "pdfTeX warning (ext4): duplicate ignored\nl.12 \\x\nOutput written on main.pdf (1 page, 9 bytes).\n";
    let report = export_after("", Some(wrote), (50, 50)).unwrap();
    assert_eq!(report.unread_inputs, ["sub/gone"]);
    assert!(report.missing_figures.is_empty(), "{report:?}");

    for (recorder, text, ages, why) in [
        ("", None, (50, 50), "no log"),
        ("", Some(wrote), (150, 150), "both older than the class"),
        ("", Some(wrote), (50, 80), "the log of an earlier run"),
        ("", Some(wrote), (80, 50), "the log of a later run"),
        ("INPUT ./sub/gone.tex\n", Some(wrote), (50, 50), "read then, gone now"),
        ("INPUT ../sub/gone.tex\n", Some(wrote), (50, 50), "read outside the project, gone now"),
        ("", Some("No pages of output.\n"), (50, 50), "no output"),
        ("", Some(&format!("! LaTeX Error: File `x.sty' not found.\n{wrote}")), (50, 50), "an error"),
        ("", Some(&format!("./main.tex:12: Undefined control sequence.\n{wrote}")), (50, 50), "an error with its line"),
        ("", Some(&format!("/a/long/folder/main.tex:1\n2: Undefined control sequence.\n{wrote}")), (50, 50), "a broken line"),
        ("", Some(&format!("/a/long/folder/main.tex:12\n: Undefined control sequence.\n{wrote}")), (50, 50), "a break behind the number"),
        ("", Some(&format!("No file sub/go\nne.tex.\n{wrote}")), (50, 50), "asked for by an include"),
    ] {
        match export_after(recorder, text, ages) {
            Err(ExportError::Failed(detail)) => assert!(detail.contains("sub/gone"), "{why}: {detail}"),
            other => panic!("{why}: {other:?}"),
        }
    }
    std::fs::remove_file(&fls).unwrap();
    assert!(export(&dir.0, &main, &zip).is_err(), "no recorder");

    // Real runs: the branch not taken, then an `\include` that only warns.
    let args = ["-interaction=nonstopmode", "-recorder", "main.tex"];
    if run(&dir.0, "pdflatex", &args).is_none() {
        return;
    }
    assert_eq!(export(&dir.0, &main, &zip).unwrap().unread_inputs, ["sub/gone"]);
    std::fs::write(&main, paper("", "Text\\include{gone}").replace("{article}", "{local}")).unwrap();
    run(&dir.0, "pdflatex", &args).unwrap();
    assert!(export(&dir.0, &main, &zip).is_err(), "the paper asks for gone.tex");
}

/// Each word of the PDF that pdfLaTeX makes of `main.tex` in `dir`, with its
/// place on the page; `None` when the TeX tools are not installed.
fn placed_words(dir: &Path) -> Option<Vec<String>> {
    run(dir, "pdflatex", &["-interaction=nonstopmode", "-halt-on-error", "-recorder", "main.tex"])?;
    let output = Command::new("pdftotext").args(["-bbox", "main.pdf", "-"]).current_dir(dir).output().ok()?;
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    Some(text.lines().filter(|line| line.contains("<word")).map(str::to_string).collect())
}

/// Exports `main.tex` in `root` and unpacks the bundle beside it.
fn unpacked_export(root: &Path) -> Option<(pitex_shell::submission::ExportReport, PathBuf)> {
    let (zip, out) = (root.with_extension("zip"), root.with_extension("bundle"));
    let report = export(root, &root.join("main.tex"), &zip).unwrap();
    let _ = std::fs::remove_dir_all(&out);
    let output = Command::new("python3").args(["-m", "zipfile", "-e"]).arg(&zip).arg(&out).output().ok()?;
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    if let Ok(status) = Command::new("unzip").arg("-tq").arg(&zip).status() {
        assert!(status.success(), "unzip rejects the archive");
    }
    Some((report, out))
}

/// R20D-17: a folder that a name only passes through (`runs/a/../x`) is in the
/// bundle too, empty: the system needs it to follow the name.
#[test]
fn export_keeps_the_folders_a_name_passes_through() {
    let body = "\\input{runs/a/../shared.dat}\\input{\\runs/../shared.dat} \\input runs/c/d/../../shared.dat\n\
                \\input{sec/one}\\input{sec/../runs/shared.dat}\\input{../paper/runs/shared.dat}\n% runs/e/../x";
    let (dir, _) = project("passed-folders", &[
        ("paper/main.tex", &paper("\\def\\runs{runs/b}\n", body)),
        ("paper/runs/shared.dat", "Data.\n"),
        ("paper/runs/a/unused.txt", "x"),
        ("paper/runs/b/unused.txt", "x"),
        ("paper/runs/c/d/unused.txt", "x"),
        ("paper/runs/e/unused.txt", "x"),
        ("paper/sec/one.tex", "One.\n"),
        ("other/unused.txt", "x"),
    ]);
    let root = dir.0.join("paper");
    let recorder = format!(
        "PWD {0}\nINPUT ./main.tex\nINPUT runs/b/../shared.dat\nINPUT ../other/../paper/runs/shared.dat\nINPUT {0}/../other/../x\n",
        root.display()
    );
    std::fs::write(root.join("main.fls"), recorder).unwrap();
    let Some((report, out)) = unpacked_export(&root) else { return };
    let folders: Vec<&str> =
        ["runs/a", "runs/b", "runs/c/d", "runs/e", "sec", "other"].into_iter().filter(|name| out.join(name).is_dir()).collect();
    assert_eq!(folders, ["runs/a", "runs/b", "runs/c/d", "sec"]);
    let names = read_zip(&root.with_extension("zip")).unwrap();
    assert!(names.keys().all(|name| !name.starts_with('/') && !name.contains("..")), "{:?}", names.keys());
    assert_eq!(report.files, names.keys().filter(|name| !name.ends_with('/')).count());
    // Unpacked under the paper's own name, as `../paper` asks for it.
    let copy = dir.0.join("copy/paper");
    std::fs::create_dir_all(copy.parent().unwrap()).unwrap();
    std::fs::rename(&out, &copy).unwrap();
    if let Some(words) = placed_words(&root) {
        assert_eq!(placed_words(&copy).unwrap(), words);
    }
}

/// R20D-23: TeX reads one space at the end of an input and one after
/// `\input{x}`. The flattened paper keeps both, so no word moves.
#[test]
fn export_keeps_the_space_after_an_input_when_it_flattens() {
    let line = "The last line of this file is just as wide as the column.";
    let part = format!("{line}\n");
    let full = format!("\\setbox0=\\hbox{{{line}}}\\hsize=\\wd0 \\parindent=0pt\n");
    for (body, kept) in [
        ("\\input{part}\n\nBelow", true),
        ("\\input{part}  \n\nBelow", true),
        ("\\input{part} % note\n\nBelow", true),
        ("\\input{part} text\n\nBelow", true),
        ("\\input{part}\r\n\r\nBelow", true),
        ("\\input{mid}\n\nBelow", true),
        // No space is read after these.
        ("\\input{part}% note\n\nBelow", false),
        ("\\input part\n\nBelow", false),
        ("\\include{part}\n\nBelow", false),
        // Printed, and a space that prints nothing.
        ("\\begin{verbatim}\n\\input {part} \n\\end{verbatim}\n\\input{part}\n\nBelow", false),
        ("\\begin{tabular}{l}\na\\\\\n\\input{rows} \n\\end{tabular}", true),
        ("\\macro", true),
        ("$a\n\\input{math}\n^2$ \\textbf{\\input{math}\n}", true),
    ] {
        let define = if body == "\\macro" { "\\newcommand{\\macro}{\\input{part} \\par}\n" } else { "" };
        let (dir, _) = project("input-space", &[
            ("paper/main.tex", &paper(&format!("\\input{{macros}}\n{define}"), &format!("{full}{body}"))),
            ("paper/macros.tex", "\\def\\other{x}\n"),
            ("paper/part.tex", &part),
            ("paper/mid.tex", "\\input{part}\n"),
            ("paper/rows.tex", "\\relax x\\\\\n"),
            ("paper/math.tex", "x\n"),
        ]);
        let root = dir.0.join("paper");
        let words = placed_words(&root);
        let Some((report, out)) = unpacked_export(&root) else { return };
        let text = std::fs::read_to_string(out.join("main.tex")).unwrap();
        assert_eq!(text.contains("\\detokenize{}"), kept && report.latexpand, "{body:?}: {text}");
        if let Some(words) = words {
            assert_eq!(placed_words(&out).unwrap(), words, "{body:?}: {text}");
        }
    }
}

/// A `.tex` file the paper prints as a listing is read as text: nothing in it
/// is unread or a comment.
#[test]
fn export_does_not_report_a_printed_listing() {
    let sample = ("sample.tex", "\\iffalse shown \\fi\n% shown\n");
    let kept = exported_paper("printed-listing", "\\usepackage{listings}\n", "\\lstinputlisting{sample.tex}", "", &[sample]);
    let Some((read, report)) = kept else { return };
    assert_eq!(read["sample.tex"], sample.1);
    assert!(!report.removed_text && report.kept_text.is_empty() && report.kept_comments == 0, "{report:?}");
}

/// The `%` that a command prints stays in the bundle, and the notes around it go.
#[test]
fn export_keeps_the_percent_that_a_command_prints() {
    for (preamble, body) in [
        ("\\usepackage{hyperref}\n", "See \\href\n  {http://x.org/a%26b}{the page}. % NOTE"),
        ("\\usepackage{hyperref}\n", "See \\hyperref{http://x.org/a%20b}{}{}{the page}. % NOTE"),
        ("\\usepackage{makeidx}\\makeindex\n", "Text\\index{80% rule}. % NOTE"),
        ("\\makeglossary\n", "Text\\glossary{80% rule}. % NOTE"),
        ("\\usepackage{graphicx,psfrag}\n", "\\psfrag{N 80% F}[l][l]{$x$}Text. % NOTE"),
        ("\\usepackage{url}\n\\DeclareUrlCommand\\link{\\urlstyle{tt}}\n", "See \\link{x.org/a%20b}. % NOTE"),
        ("\\usepackage{links}\n", "See \\link{x.org/a%20b}. % NOTE"),
        // No list knows this one.
        ("\\usepackage{hyperref}\n", "See \\hyperimage{http://x.org/a%20b}{the page}. % NOTE }"),
    ] {
        let links = "\\RequirePackage{url}\n\\DeclareUrlCommand\\link{\\urlstyle{tt}}\n";
        let Some((read, report)) = exported_paper("printed-percent", preamble, body, "", &[("links.sty", links)]) else { return };
        assert!(!read["main.tex"].contains("NOTE"), "{body}: {}", read["main.tex"]);
        assert!(report.missing_figures.is_empty(), "{body}: {report:?}");
    }
}

/// A font file beside `main.tex` ships when the paper asks for it by name, as
/// TeX finds it there without a `Path=`. A font of the system is not missing.
#[test]
fn export_ships_the_fonts_named_by_their_file() {
    let fonts = ["Paper-Regular.otf", "Paper-Bold.otf", "Paper-Italic.TTF", "Songti.ttc", "Private.otf", "fonts/Sub.ttf"];
    for (source, shipped) in [
        ("\\setmainfont{Paper-Regular.otf}", &["Paper-Regular.otf"][..]),
        ("\\setmainfont{Paper-Regular.otf}[BoldFont=Paper-Bold]", &["Paper-Bold.otf", "Paper-Regular.otf"]),
        ("\\setsansfont[ItalicFont=Paper-Italic.TTF]{Paper-Regular.otf}", &["Paper-Italic.TTF", "Paper-Regular.otf"]),
        (
            "\\setmainfont{Paper}[Extension=.otf, UprightFont=*-Regular, BoldFont={*-Bold}, ItalicFont=*-Italic]",
            &["Paper-Bold.otf", "Paper-Regular.otf"],
        ),
        ("\\defaultfontfeatures{Extension=.otf}\n\\newfontfamily\\x{Paper-Bold}", &["Paper-Bold.otf"]),
        ("\\fontspec{fonts/Sub.ttf}", &["fonts/Sub.ttf"]),
        ("\\setmainfont{[Paper-Regular.otf]}", &["Paper-Regular.otf"]),
        // LuaTeX looks for the file by this name too.
        ("\\setmainfont{Paper-Regular}", &["Paper-Regular.otf"]),
        ("\\setCJKmainfont{Songti.ttc}\\setCJKfamilyfont{hei}{Paper-Bold.otf}", &["Paper-Bold.otf", "Songti.ttc"]),
        ("\\newCJKfontfamily[song]\\x[FontIndex=1]{Songti.ttc}", &["Songti.ttc"]),
        ("\\setmainhangulfont{Paper-Regular.otf}\\babelfont[korean]{rm}[Scale=1]{Paper-Bold.otf}", &["Paper-Bold.otf", "Paper-Regular.otf"]),
        ("\\font\\x=\"[Paper-Regular.otf]:+smcp\" at 10pt \\font\\y=[Paper-Bold] scaled 900", &["Paper-Bold.otf", "Paper-Regular.otf"]),
        ("\\font\\x = \"[Songti.ttc:0]\" at 10pt\\font\\y=\"file:Paper-Bold.otf:mode=node\"", &["Paper-Bold.otf", "Songti.ttc"]),
        // Another letter case: TeX takes the file, and so does the bundle.
        ("\\setmainfont{paper-regular.otf}[BoldFont=*-x, ItalicFont=paper-italic.ttf]", &["Paper-Italic.TTF", "Paper-Regular.otf"]),
        // Not in the project, not a file name, not run.
        ("\\setmainfont{Latin Modern Roman}[BoldFont=lmroman10-bold.otf]", &[]),
        ("\\setmainfont{Notes}\\font\\x=\"[Notes]\"\\font\\y=\"[/tmp/Paper-Bold.otf]\"\\setmonofont{\\mono}", &[]),
        ("% \\setmainfont{Private.otf}\n\\verb|\\setmainfont{Private.otf}|", &[]),
    ] {
        let text = paper("\\usepackage{fontspec}\n", source);
        let mut files = vec![("main.tex", text.as_str()), ("Notes", "x"), ("notes.pdf", "x")];
        files.extend(fonts.map(|font| (font, "OTTO")));
        let (dir, main) = project("named-fonts", &files);
        let zip = dir.0.join("out.zip");
        let report = export(&dir.0, &main, &zip).unwrap();
        assert!(report.missing_figures.is_empty(), "{source}: {report:?}");
        let Some(read) = read_zip(&zip) else { return };
        let read: Vec<&str> = read.keys().map(String::as_str).filter(|name| *name != "main.tex").collect();
        // A file system without letter case ships the name as the paper writes it.
        let same = |a: &str, b: &str| a == b || cfg!(not(target_os = "linux")) && a.eq_ignore_ascii_case(b);
        assert!(read.len() == shipped.len() && read.iter().zip(shipped).all(|(a, b)| same(a, b)), "{source}: {read:?}");
    }
    // Under a `Path=` the paper names its own files: one that is not there is missing.
    let (dir, main) = project("path-fonts", &[
        ("main.tex", &paper("", "\\setmainfont{Paper.otf}[Path=fonts/, BoldFont=*-Bold, ItalicFont=*-Italic]")),
        ("fonts/Paper.otf", "OTTO"),
        ("fonts/Paper-Bold.otf", "OTTO"),
        ("Paper-Italic.otf", "OTTO"),
    ]);
    let zip = dir.0.join("out.zip");
    assert_eq!(export(&dir.0, &main, &zip).unwrap().missing_figures, ["fonts/Paper-Italic"]);
    let Some(read) = read_zip(&zip) else { return };
    assert_eq!(read.keys().collect::<Vec<_>>(), ["fonts/Paper-Bold.otf", "fonts/Paper.otf", "main.tex"]);
}

/// R23D-03 F1: `\unless` directly after `\endcsname` must still negate the
/// following conditional so active inputs are exported and dead ones are not.
#[test]
fn export_keeps_active_inputs_under_unless_after_endcsname() {
    for (name, body) in [
        ("ifnum-lt", "\\csname small\\endcsname\n\\unless\\ifnum2<1\n\\input{f1}\n\\fi\nEND"),
        ("ifnum-eq-else", "\\csname small\\endcsname\n\\unless\\ifnum1=1\n\\input{f2}\n\\else\n\\input{f1}\n\\fi\nEND"),
        ("if11-else", "\\csname small\\endcsname\n\\unless\\if11\\input{f2}\\else\\input{f1}\\fi\nEND"),
        ("iffalse", "\\csname small\\endcsname\n\\unless\\iffalse\n\\input{f1}\n\\fi\nEND"),
        (
            "newif-endcsname-iffalse",
            "\\expandafter\\newif\\csname ifmyflag\\endcsname\n\\unless\\iffalse\n\\input{f1}\n\\fi\nEND",
        ),
        ("relax-control", "\\relax\n\\unless\\iffalse\n\\input{f1}\n\\fi\nEND"),
    ] {
        let main_tex = paper("", body);
        let (dir, main) = project(
            &format!("unless-endcsname-{name}"),
            &[("main.tex", &main_tex), ("f1.tex", "FILEONE\n"), ("f2.tex", "FILETWO\n")],
        );
        let zip = dir.0.join("out.zip");
        export(&dir.0, &main, &zip).unwrap();
        let Some(read) = read_zip(&zip) else { return };
        let main_out = String::from_utf8_lossy(&read["main.tex"]);
        let has_f1 = read.contains_key("f1.tex") || main_out.contains("FILEONE");
        assert!(has_f1, "{name}: f1.tex missing from export: keys={:?}, main={main_out}", read.keys().collect::<Vec<_>>());
        assert!(
            !read.contains_key("f2.tex") && !main_out.contains("FILETWO"),
            "{name}: dead f2.tex leaked into export: keys={:?}",
            read.keys().collect::<Vec<_>>()
        );
    }
}

/// R25D-01 Vector A: `\let`/`\string`/`\ifx`/`\ifdefined` operands inside skipped
/// `\iffalse`/`\unless\iftrue` branches are counted lexically by TeX; an
/// `\end{document}` inside the skipped branch must not cut off live `\input{live}`
/// or break `pdflatex` compilation of the exported bundle.
#[test]
fn r25d01_skipped_conditional_operands_keep_live_input_and_compile() {
    let cases = [
        ("iffalse_let", "\\iffalse\n\\let\\foo\\iftrue\n\\fi\n\\end{document}\n\\fi\n"),
        ("iffalse_string", "\\iffalse\n\\string\\iftrue\n\\fi\n\\end{document}\n\\fi\n"),
        ("iffalse_ifx", "\\iffalse\n\\ifx\\foo\\iftrue\n\\fi\n\\fi\n\\end{document}\n\\fi\n"),
        ("iffalse_ifdefined", "\\iffalse\n\\ifdefined\\iftrue\n\\fi\n\\fi\n\\end{document}\n\\fi\n"),
        ("unless_iftrue_let", "\\unless\\iftrue\n\\let\\foo\\iftrue\n\\fi\n\\end{document}\n\\fi\n"),
    ];
    for (name, skipped) in cases {
        let main_tex = format!(
            "\\documentclass{{article}}\n\\begin{{document}}\nBEFORE\n{skipped}LIVEAFTEREND\n\\input{{live}}\n\\end{{document}}\n"
        );
        let live_tex = "LIVEFILECONTENT\n";
        let orig_files: BTreeMap<String, Vec<u8>> = [
            ("main.tex".to_string(), main_tex.as_bytes().to_vec()),
            ("live.tex".to_string(), live_tex.as_bytes().to_vec()),
        ]
        .into_iter()
        .collect();
        if let Some(orig_txt) = compiled_text(&orig_files) {
            assert!(orig_txt.contains("LIVEFILECONTENT"), "{name}: orig txt={orig_txt}");
        }

        let (dir, main) = project(
            &format!("r25d01-a-{name}"),
            &[("main.tex", &main_tex), ("live.tex", live_tex)],
        );
        let zip = dir.0.join("out.zip");
        export(&dir.0, &main, &zip).unwrap();
        let Some(read) = read_zip(&zip) else { return };
        let main_out = String::from_utf8_lossy(&read["main.tex"]);
        let has_live = read.contains_key("live.tex") || main_out.contains("LIVEFILECONTENT");
        assert!(
            has_live && main_out.contains("LIVEAFTEREND"),
            "{name}: live content missing from export: keys={:?}, main={main_out}",
            read.keys().collect::<Vec<_>>()
        );
        if let Some(exp_txt) = compiled_text(&read) {
            assert!(exp_txt.contains("LIVEFILECONTENT"), "{name}: exp txt={exp_txt}");
        }
    }
}

/// R25D-01 Vector B: confidential draft text and `\input{secret}` after a
/// skipped `\let`/`\string`/`\ifx`/`\ifdefined` conditional operand must be
/// stripped from the exported bundle.
#[test]
fn r25d01_skipped_conditional_operands_strip_secret_draft_and_input() {
    let cases = [
        ("iffalse_let", "\\iffalse\n\\let\\foo\\iftrue\n\\fi\nSECRETTEXT\n\\input{secret}\n\\fi\n"),
        ("iffalse_string", "\\iffalse\n\\string\\iftrue\n\\fi\nSECRETTEXT\n\\input{secret}\n\\fi\n"),
        ("iffalse_ifx", "\\iffalse\n\\ifx\\foo\\iftrue\n\\fi\n\\fi\nSECRETTEXT\n\\input{secret}\n\\fi\n"),
        ("iffalse_ifdefined", "\\iffalse\n\\ifdefined\\iftrue\n\\fi\n\\fi\nSECRETTEXT\n\\input{secret}\n\\fi\n"),
    ];
    for (name, skipped) in cases {
        let main_tex = format!(
            "\\documentclass{{article}}\n\\begin{{document}}\nBEFORE\n{skipped}AFTER\n\\end{{document}}\n"
        );
        let secret_tex = "SECRETFILE\n";
        let orig_files: BTreeMap<String, Vec<u8>> = [
            ("main.tex".to_string(), main_tex.as_bytes().to_vec()),
            ("secret.tex".to_string(), secret_tex.as_bytes().to_vec()),
        ]
        .into_iter()
        .collect();
        if let Some(orig_txt) = compiled_text(&orig_files) {
            assert!(
                !orig_txt.contains("SECRETTEXT") && !orig_txt.contains("SECRETFILE"),
                "{name}: orig txt={orig_txt}"
            );
        }

        let (dir, main) = project(
            &format!("r25d01-b-{name}"),
            &[("main.tex", &main_tex), ("secret.tex", secret_tex)],
        );
        let zip = dir.0.join("out.zip");
        export(&dir.0, &main, &zip).unwrap();
        let Some(read) = read_zip(&zip) else { return };
        let main_out = String::from_utf8_lossy(&read["main.tex"]);
        assert!(
            !read.contains_key("secret.tex")
                && !main_out.contains("SECRETTEXT")
                && !main_out.contains("SECRETFILE"),
            "{name}: skipped-branch secret leaked: keys={:?}, main={main_out}",
            read.keys().collect::<Vec<_>>()
        );
        if let Some(exp_txt) = compiled_text(&read) {
            assert!(
                exp_txt.contains("BEFORE")
                    && exp_txt.contains("AFTER")
                    && !exp_txt.contains("SECRETTEXT")
                    && !exp_txt.contains("SECRETFILE"),
                "{name}: exp txt={exp_txt}"
            );
        }
    }
}

/// R26 Stage-3 regression: `\let\mydef\def` before `\iffalse` (both adjacent
/// and separated by `\noindent PRETEXT`) must strip `SECRETBODY`, exclude
/// `secret.tex` (`SECRETFILE`), and preserve `LIVEBODY` and `live.tex`.
#[test]
fn r26_let_def_operand_before_iffalse_strips_secret_and_keeps_live() {
    for (name, prefix) in [
        ("pretext", "\\let\\mydef\\def\n\\noindent PRETEXT\n"),
        ("adjacent", "\\let\\mydef\\def\n"),
        ("adjacent_eq", "\\let\\mydef=\\def\n"),
    ] {
        let main_tex = format!(
            "\\documentclass{{article}}\n\\begin{{document}}\n{prefix}\\iffalse\nSECRETBODY\n\\input{{secret}}\n\\fi\nLIVEBODY\n\\input{{live}}\n\\end{{document}}\n"
        );
        let (dir, main) = project(
            &format!("r26-let-def-{name}"),
            &[
                ("main.tex", &main_tex),
                ("secret.tex", "SECRETFILE\n"),
                ("live.tex", "LIVEFILE\n"),
            ],
        );
        let zip = dir.0.join("out.zip");
        let report = export(&dir.0, &main, &zip).unwrap();
        assert!(report.removed_text, "{name}: expected removed_text=true");
        let Some(read) = read_zip(&zip) else { return };
        let main_out = String::from_utf8_lossy(&read["main.tex"]);
        assert!(
            !read.contains_key("secret.tex")
                && !main_out.contains("SECRETBODY")
                && !main_out.contains("SECRETFILE"),
            "{name}: leaked secret: keys={:?}, main={main_out}",
            read.keys().collect::<Vec<_>>()
        );
        assert!(
            main_out.contains("LIVEBODY")
                && (read.contains_key("live.tex") || main_out.contains("LIVEFILE")),
            "{name}: dropped live content: keys={:?}, main={main_out}",
            read.keys().collect::<Vec<_>>()
        );
        if let Some(exp_txt) = compiled_text(&read) {
            assert!(
                exp_txt.contains("LIVEBODY")
                    && exp_txt.contains("LIVEFILE")
                    && !exp_txt.contains("SECRETBODY")
                    && !exp_txt.contains("SECRETFILE"),
                "{name}: exp txt={exp_txt}"
            );
        }
    }
}
