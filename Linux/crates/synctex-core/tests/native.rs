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
