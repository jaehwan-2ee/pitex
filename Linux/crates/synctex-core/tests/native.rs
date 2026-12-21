//! In-process queries must print exactly what the `synctex` CLI printed for
//! the same query (Fixtures/synctex/corpus, regenerated and checked against
//! the CLI by Tools/synctex-corpus.py).
use std::path::{Path, PathBuf};
use synctex_core::native::SyncTeXIndex;

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../Fixtures/synctex")
}

/// `PITEX_SYNCTEX_CORPUS` replays goldens this host's CLI wrote with
/// `Tools/synctex-corpus.py --out`.
fn corpus() -> PathBuf {
    std::env::var_os("PITEX_SYNCTEX_CORPUS").map_or_else(|| fixtures().join("corpus"), PathBuf::from)
}

fn replay(doc: &Path) -> usize {
    let golden = std::fs::read_to_string(doc.join("golden.txt")).unwrap();
    let mut lines = golden.lines();
    assert_eq!(lines.next(), Some("pitex-synctex-golden 1"));
    let label = lines.next().unwrap().strip_prefix("output ").unwrap().to_owned();
    let index = SyncTeXIndex::open(&doc.join("main.pdf")).expect("fixture parses");
    let mut queries: Vec<(String, String)> = Vec::new();
    for line in lines {
        if line.starts_with('@') {
            queries.push((line.to_owned(), String::new()));
        } else {
            let expected = &mut queries.last_mut().expect("record before query").1;
            expected.push_str(line);
            expected.push('\n');
        }
    }
    for (query, expected) in &queries {
        let actual = if let Some(rest) = query.strip_prefix("@view ") {
            let mut parts = rest.splitn(3, ' ');
            let line = parts.next().unwrap().parse().unwrap();
            let column = parts.next().unwrap().parse().unwrap();
            index.view(parts.next().unwrap(), line, column, &label)
        } else {
            let rest = query.strip_prefix("@edit ").unwrap();
            let parts: Vec<&str> = rest.split(' ').collect();
            index.edit(parts[0].parse().unwrap(), parts[1].parse().unwrap(), parts[2].parse().unwrap(), &label)
        }
        .unwrap();
        assert_eq!(&actual, expected, "{}: {query}", doc.display());
    }
    queries.len()
}

#[test]
fn in_process_queries_match_the_cli_on_the_corpus() {
    let mut docs: Vec<PathBuf> = std::fs::read_dir(corpus())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.join("golden.txt").is_file())
        .collect();
    docs.sort();
    assert!(docs.len() >= 5, "corpus documents missing");
    for doc in &docs {
        let count = replay(doc);
        assert!(count > 100, "{}: only {count} queries", doc.display());
    }
}

/// The binding takes its source table from the parsed index instead of
/// reading the `.synctex.gz` a second time; it must see the same inputs.
#[test]
fn input_lines_match_the_decompressed_input_records() {
    let mut docs: Vec<PathBuf> = std::fs::read_dir(corpus())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.join("main.synctex.gz").is_file())
        .collect();
    docs.sort();
    assert!(docs.len() >= 5, "corpus documents missing");
    for doc in &docs {
        let mut text = String::new();
        std::io::Read::read_to_string(
            &mut flate2::read::MultiGzDecoder::new(std::fs::File::open(doc.join("main.synctex.gz")).unwrap()),
            &mut text,
        )
        .unwrap();
        let mut recorded: Vec<&str> = text.lines().filter(|line| line.starts_with("Input:")).collect();
        recorded.sort_unstable();
        let index = SyncTeXIndex::open(&doc.join("main.pdf")).expect("fixture parses");
        let lines = String::from_utf8(index.input_lines().unwrap()).unwrap();
        let mut parsed: Vec<&str> = lines.lines().collect();
        parsed.sort_unstable();
        assert_eq!(parsed, recorded, "{}", doc.display());
    }
}

#[test]
fn missing_metadata_does_not_parse() {
    assert!(SyncTeXIndex::open(&corpus().join("missing/main.pdf")).is_none());
}

/// The parser runs inside the app, so a corrupt `.synctex` must never take
/// it down. A ref as the first child of a sheet was a use-after-free (the
/// unpatched parser and the TeX Live 2023 CLI segfault on it), a ref last
/// in the last sheet read through NULL, and an empty
/// `Input:` name was a heap over-read.
#[test]
fn corrupt_metadata_is_answered_without_crashing() {
    for (doc, input) in [
        ("ref-first-in-sheet", "./main.tex"),
        ("ref-last-in-sheet", "./main.tex"),
        ("empty-input-name", "other.tex"),
    ] {
        let index = SyncTeXIndex::open(&fixtures().join("corrupt").join(doc).join("main.pdf")).unwrap();
        for page in 0..3 {
            for (x, y) in [(0.0, 0.0), (5.0, 5.0), (50.0, 90.0)] {
                index.edit(page, x, y, "main.pdf").unwrap();
            }
        }
        for line in 0..4 {
            index.view(input, line, 0, "main.pdf").unwrap();
        }
    }
}

/// A PDF written long after its SyncTeX file (xdvipdfmx after a slow image
/// pass) still binds to it. With two usable companions the newer one wins,
/// and on a tie the plain one, as in the synctex tool's own open order.
#[test]
fn a_lone_companion_is_used_however_much_older_than_the_pdf() {
    let source_doc = std::fs::read_dir(corpus())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.join("main.synctex.gz").is_file())
        .expect("corpus document with main.synctex.gz");
    let temp = std::env::temp_dir().join(format!("pitex-synctex-r7-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&temp);
    std::fs::create_dir_all(&temp).unwrap();
    let pdf = temp.join("main.pdf");
    let gz = temp.join("main.synctex.gz");
    std::fs::write(&pdf, b"%PDF-1.4\n%%EOF\n").unwrap();
    std::fs::write(&gz, std::fs::read(source_doc.join("main.synctex.gz")).unwrap()).unwrap();
    let later = std::fs::metadata(&gz).unwrap().modified().unwrap() + std::time::Duration::from_secs(30);
    std::fs::File::options().write(true).open(&pdf).unwrap().set_modified(later).unwrap();
    assert_eq!(synctex_core::cli_workspace::usable_companion_path(&pdf), Some(gz.clone()));
    assert_eq!(synctex_core::cli_workspace::metadata_path(&pdf), gz);

    let plain = temp.join("main.synctex");
    std::fs::write(&plain, b"SyncTeX Version:1\nInput:1:main.tex\n").unwrap();
    let gz_time = std::fs::metadata(&gz).unwrap().modified().unwrap();
    std::fs::File::options().write(true).open(&plain).unwrap().set_modified(gz_time).unwrap();
    assert_eq!(synctex_core::cli_workspace::usable_companion_path(&pdf), Some(plain.clone()));

    // R8LW-13: a plain file left by an earlier uncompressed build loses to
    // the newer compressed one, and wins again once it is the newer.
    let earlier = gz_time - std::time::Duration::from_secs(600);
    std::fs::File::options().write(true).open(&plain).unwrap().set_modified(earlier).unwrap();
    assert_eq!(synctex_core::cli_workspace::usable_companion_path(&pdf), Some(gz.clone()));
    assert_eq!(synctex_core::cli_workspace::metadata_path(&pdf), gz);
    std::fs::File::options().write(true).open(&plain).unwrap().set_modified(later).unwrap();
    assert_eq!(synctex_core::cli_workspace::usable_companion_path(&pdf), Some(plain));

    let _ = std::fs::remove_dir_all(&temp);
}

#[test]
fn empty_plain_synctex_does_not_mask_valid_compressed_companion() {
    let source_doc = std::fs::read_dir(corpus())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.join("main.synctex.gz").is_file())
        .expect("corpus document with main.synctex.gz");
    let temp = std::env::temp_dir().join(format!(
        "pitex-synctex-r6b24-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&temp);
    std::fs::create_dir_all(&temp).unwrap();
    let pdf = temp.join("main.pdf");
    let gz = temp.join("main.synctex.gz");
    let empty_plain = temp.join("main.synctex");
    std::fs::write(&pdf, b"%PDF-1.4\n%%EOF\n").unwrap();
    let gz_bytes = std::fs::read(source_doc.join("main.synctex.gz")).unwrap();
    std::fs::write(&gz, gz_bytes).unwrap();
    std::fs::write(&empty_plain, b"").unwrap();

    assert_eq!(synctex_core::cli_workspace::metadata_path(&pdf), gz);
    assert_eq!(
        synctex_core::cli_workspace::usable_companion_path(&pdf),
        Some(gz.clone())
    );
    let decompressed = synctex_core::cli_workspace::read_metadata(&pdf).unwrap();
    assert!(!decompressed.is_empty());
    let index = SyncTeXIndex::open(&pdf).expect("valid .synctex.gz must open despite empty .synctex");
    let inputs = String::from_utf8(index.input_lines().expect("input lines")).unwrap();
    assert!(inputs.lines().any(|line| line.starts_with("Input:")));

    let _ = std::fs::remove_dir_all(&temp);
}
