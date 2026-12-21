//! When a plain `.synctex` and a `.synctex.gz` both sit next to the PDF,
//! the newer one is the last build's. The binding must describe the file
//! the queries read: its source table once came from the `.gz` while
//! queries read the plain one.
use pitex_shell::synctex::SyncTeXRunner;
use std::io::{Read, Write};
use std::path::Path;

#[test]
fn the_binding_reads_the_file_synctex_reads() {
    let corpus = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../Fixtures/synctex/corpus/inputs");
    let root = std::env::temp_dir().join(format!("pitex-synctex-binding-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("main.pdf"), b"%PDF-1.5\n").unwrap();
    // Only inputs that exist under the root are mapped.
    std::fs::create_dir_all(root.join("sections")).unwrap();
    for source in ["main.tex", "sections/intro.tex", "stale-only.tex"] {
        std::fs::write(root.join(source), b"").unwrap();
    }

    let mut fresh = String::new();
    flate2::read::MultiGzDecoder::new(std::fs::File::open(corpus.join("main.synctex.gz")).unwrap())
        .read_to_string(&mut fresh)
        .unwrap();
    std::fs::write(root.join("main.synctex"), &fresh).unwrap();
    // A stale .gz from an earlier build, with an input the plain file lacks.
    let stale = fresh.replacen(
        "Output:",
        "Input:77:/tmp/pitex-synctex-corpus/inputs/./stale-only.tex\nOutput:",
        1,
    );
    let mut gz = flate2::write::GzEncoder::new(
        std::fs::File::create(root.join("main.synctex.gz")).unwrap(),
        flate2::Compression::default(),
    );
    gz.write_all(stale.as_bytes()).unwrap();
    gz.finish().unwrap();
    let plain_time = std::fs::metadata(root.join("main.synctex")).unwrap().modified().unwrap();
    std::fs::File::options()
        .write(true)
        .open(root.join("main.synctex.gz"))
        .unwrap()
        .set_modified(plain_time - std::time::Duration::from_secs(600))
        .unwrap();

    let binding = SyncTeXRunner::new()
        .refresh_binding(&root, &root.join("main.pdf"), None, "open-order", "main.tex")
        .unwrap();
    let mut sources: Vec<&str> = binding.source_paths.keys().map(String::as_str).collect();
    sources.sort_unstable();
    assert!(sources.iter().any(|path| path.ends_with("sections/intro.tex")), "{sources:?}");
    assert!(!sources.iter().any(|path| path.ends_with("stale-only.tex")), "{sources:?}");
    assert!(binding.index.is_some());
    let _ = std::fs::remove_dir_all(&root);
}

/// R9L-02: TeX records `\\input{../chapters/x}` as `manuscript/../chapters/x.tex`.
/// The parser does not resolve `..`, so a forward query must pass that
/// recorded spelling, not the normalized path.
#[test]
fn forward_search_finds_an_input_reached_through_dot_dot() {
    let on_path = |tool: &str| {
        std::env::var_os("PATH").is_some_and(|paths| std::env::split_paths(&paths).any(|dir| dir.join(tool).is_file()))
    };
    if !on_path("pdflatex") {
        return eprintln!("skipped: pdflatex is not installed");
    }
    let root = std::env::temp_dir().join(format!("pitex-synctex-dotdot-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("manuscript")).unwrap();
    std::fs::create_dir_all(root.join("chapters")).unwrap();
    std::fs::write(
        root.join("manuscript/main.tex"),
        "\\documentclass{article}\n\\begin{document}\nMain.\n\n\\input{../chapters/unique}\n\\end{document}\n",
    )
    .unwrap();
    std::fs::write(root.join("chapters/unique.tex"), "Unique chapter text.\n").unwrap();
    let status = std::process::Command::new("pdflatex")
        .args(["-synctex=1", "-interaction=nonstopmode", "main.tex"])
        .current_dir(root.join("manuscript"))
        .stdout(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(status.success());
    let pdf = root.join("manuscript/main.pdf");
    let runner = SyncTeXRunner::new();
    let binding = runner.refresh_binding(&root, &pdf, None, "dotdot", "manuscript/main.tex").unwrap();
    let hit = runner.forward(&binding, &root.join("chapters/unique.tex"), 1, 0);
    assert!(hit.is_ok(), "{hit:?}");
    let _ = std::fs::remove_dir_all(&root);
}
