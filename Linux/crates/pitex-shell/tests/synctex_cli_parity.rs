//! The in-process SyncTeX path must give the app exactly what the CLI path
//! gives it, on real builds of Fixtures/synctex/corpus in a non-ASCII
//! directory. Needs TeX and the synctex CLI:
//! `cargo test -p pitex-shell --test synctex_cli_parity -- --ignored --nocapture`.
use pitex_shell::synctex::{SyncTeXBinding, SyncTeXRunner};
use std::path::{Path, PathBuf};
use std::process::Command;
use synctex_core::PDFPoint;

fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let path = entry.unwrap().path();
        let target = to.join(path.file_name().unwrap());
        if path.is_dir() {
            copy_tree(&path, &target);
        } else if path.extension().is_some_and(|e| e == "tex") {
            std::fs::copy(&path, &target).unwrap();
        }
    }
}

fn tex_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            tex_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "tex") {
            out.push(path);
        }
    }
}

fn build(dir: &Path, engine: &str) -> bool {
    (0..2).all(|_| {
        Command::new(engine)
            .args(["-synctex=1", "-interaction=nonstopmode", "main.tex"])
            .current_dir(dir)
            .output()
            .is_ok_and(|o| o.status.success())
    })
}

/// Returns (forward, inverse, hits) query counts. Without an index both
/// sides are the CLI, so its answers are only counted.
fn compare(runner: &SyncTeXRunner, dir: &Path, binding: &SyncTeXBinding) -> (usize, usize, usize) {
    let cli = SyncTeXBinding { index: None, ..binding.clone() };
    let mut sources = Vec::new();
    tex_files(dir, &mut sources);
    let (mut forward, mut inverse, mut hits, mut pages) = (0, 0, 0, 1);
    for source in &sources {
        let lines = std::fs::read_to_string(source).unwrap().lines().count() as i64;
        for line in 1..=lines + 2 {
            let ours = runner.forward(binding, source, line, 0);
            if binding.index.is_some() {
                let theirs = runner.forward(&cli, source, line, 0);
                assert_eq!(format!("{ours:?}"), format!("{theirs:?}"), "{} line {line}", source.display());
            }
            if let Ok(hit) = ours {
                pages = pages.max(hit.pdf.page);
                hits += 1;
            }
            forward += 1;
        }
    }
    for page in 1..=pages {
        for x in (0..=600).step_by(50) {
            for y in (0..=850).step_by(50) {
                let point = PDFPoint::new(x as f64 + 0.25, y as f64 + 0.5).unwrap();
                let ours = runner.inverse(binding, page, &point);
                hits += usize::from(ours.is_ok());
                inverse += 1;
                if binding.index.is_none() {
                    continue;
                }
                let theirs = runner.inverse(&cli, page, &point);
                // Windows' synctex.exe computes box areas in a 32-bit `long`
                // and overflows on line boxes, so inverse lookups there may
                // differ where it is wrong. The golden replay pins Windows
                // to the 64-bit CLI's answers byte for byte instead.
                // Only a wrong-box pick: both found a location in the same file.
                let overflow_shape = matches!((&ours, &theirs), (Ok(a), Ok(b)) if a.source.path == b.source.path);
                if cfg!(windows) && overflow_shape && format!("{ours:?}") != format!("{theirs:?}") {
                    eprintln!("page {page} at {x},{y}: in-process {ours:?}, Windows CLI {theirs:?}");
                } else {
                    assert_eq!(format!("{ours:?}"), format!("{theirs:?}"), "page {page} at {x},{y}");
                }
            }
        }
    }
    (forward, inverse, hits)
}

#[test]
#[ignore = "requires TeX and the synctex CLI"]
fn in_process_lookups_match_the_cli_on_real_documents() {
    let corpus = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../Fixtures/synctex/corpus");
    // Windows engines record a non-ASCII directory in the ANSI code page, which
    // the index does not take, so Windows compares in an ASCII directory. One
    // document is built again below, in a directory of this code page.
    let base = std::env::temp_dir().join(format!(
        "pitex-synctex-{}-{}",
        if cfg!(windows) { "parity" } else { "parité" },
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&base);
    let runner = SyncTeXRunner::new();
    let mut built = Vec::new();
    let mut docs: Vec<(PathBuf, PathBuf)> = std::fs::read_dir(&corpus)
        .unwrap()
        .map(|e| e.unwrap().path())
        .map(|doc| (doc.clone(), base.join(doc.file_name().unwrap())))
        .collect();
    docs.sort();
    let legacy = [(&b"r\xe9sum\xe9"[..], "résumé"), (b"\xb3\xed\xb9\xae", "논문")]
        .into_iter()
        .find(|(bytes, name)| build_core::ansi_text(bytes).as_deref() == Some(*name))
        .map(|(_, name)| base.join(name));
    docs.extend(legacy.iter().map(|dir| (corpus.join("inputs"), dir.clone())));
    for (doc, dir) in docs {
        let name = dir.file_name().unwrap().to_string_lossy().into_owned();
        copy_tree(&doc, &dir);
        let engine = if name == "xelatex-unicode" { "xelatex" } else { "pdflatex" };
        if !build(&dir, engine) {
            eprintln!("{name}: {engine} could not build it here; skipped");
            continue;
        }
        let binding = runner
            .refresh_binding(&dir, &dir.join("main.pdf"), None, "parity", "main.tex")
            .unwrap();
        // Windows engines record non-ASCII names in the ANSI code page; the
        // app then answers through the CLI alone.
        let mut text = Vec::new();
        std::io::Read::read_to_end(
            &mut flate2::read::MultiGzDecoder::new(std::fs::File::open(dir.join("main.synctex.gz")).unwrap()),
            &mut text,
        )
        .unwrap();
        let ansi = cfg!(windows) && std::str::from_utf8(&text).is_err();
        assert_eq!(binding.index.is_some(), !ansi, "{name}: in-process parse (ANSI metadata: {ansi})");
        assert!(ansi || legacy.as_ref() != Some(&dir), "{name}: the code page fixture must record its bytes");
        let (forward, inverse, hits) = compare(&runner, &dir, &binding);
        eprintln!("{name}: {forward} forward and {inverse} inverse lookups{}, {hits} found a location", if ansi { "" } else { " identical" });
        assert!(hits * 2 > forward + inverse, "{name}: too few lookups found anything");
        built.push(name);
    }
    let _ = std::fs::remove_dir_all(&base);
    assert!(built.iter().any(|name| name == "inputs"), "the \\input/\\include document must build");
    assert!(built.len() >= 2, "only {built:?} built");
    if let Some(dir) = &legacy {
        assert!(built.iter().any(|name| dir.ends_with(name)), "the code page fixture must build");
    }
}
