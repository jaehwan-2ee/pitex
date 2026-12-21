//! Click-latency budget for SyncTeX lookups on a 400-page document.
//! Needs pdflatex: `cargo test -p pitex-shell --test synctex_click_latency -- --ignored`.
use pitex_shell::synctex::SyncTeXRunner;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};
use synctex_core::PDFPoint;

const BUDGET: Duration = Duration::from_millis(5);

fn write_book(path: &Path) -> usize {
    const WORDS: [&str; 16] = [
        "lorem", "ipsum", "dolor", "sit", "amet", "consectetur", "adipiscing", "elit", "sed",
        "do", "eiusmod", "tempor", "incididunt", "ut", "labore", "magna",
    ];
    let mut seed: u32 = 7;
    let mut tex = String::from("\\documentclass{book}\n\\usepackage{amsmath}\n\\begin{document}\n");
    for chapter in 0..40 {
        tex += &format!("\\chapter{{Chapter {chapter}}}\n");
        for section in 0..5 {
            tex += &format!("\\section{{Section {chapter}.{section}}}\n");
            for _ in 0..6 {
                for _ in 0..120 {
                    seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                    tex += WORDS[(seed >> 16) as usize % WORDS.len()];
                    tex.push(' ');
                }
                tex += "\n\n";
            }
            tex += &format!("\\begin{{equation}} E_{{{section}}} = \\sum_{{i=1}}^{{n}} x_i^2 \\end{{equation}}\n");
        }
    }
    tex += "\\end{document}\n";
    std::fs::write(path, &tex).unwrap();
    tex.lines().count()
}

fn median(mut samples: Vec<Duration>) -> Duration {
    samples.sort();
    samples[samples.len() / 2]
}

#[test]
#[ignore = "requires pdflatex"]
fn click_lookups_stay_under_budget_on_a_400_page_document() {
    let root = std::env::temp_dir().join(format!("pitex-synctex-latency-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let lines = write_book(&root.join("main.tex"));
    let status = Command::new("pdflatex")
        .args(["-synctex=1", "-interaction=batchmode", "main.tex"])
        .current_dir(&root)
        .status()
        .expect("pdflatex");
    assert!(status.success());

    let runner = SyncTeXRunner::new();
    let started = Instant::now();
    let binding = runner
        .refresh_binding(&root, &root.join("main.pdf"), None, "latency", "main.tex")
        .unwrap();
    eprintln!("refresh_binding: {:?}", started.elapsed());

    let source = root.join("main.tex");
    let (mut forward, mut inverse) = (Vec::new(), Vec::new());
    for i in 0..20usize {
        let line = 5 + i * (lines - 10) / 20;
        let started = Instant::now();
        let hit = runner.forward(&binding, &source, line as i64, 0).unwrap();
        forward.push(started.elapsed());
        let point = PDFPoint::new(hit.h + 1.0, hit.v - 1.0).unwrap();
        let started = Instant::now();
        let back = runner.inverse(&binding, hit.pdf.page, &point).unwrap();
        inverse.push(started.elapsed());
        assert!(back.source.line > 0);
    }
    eprintln!("forward: {forward:?}\ninverse: {inverse:?}");
    let (forward, inverse) = (median(forward), median(inverse));
    eprintln!("median forward {forward:?}, inverse {inverse:?}");
    let _ = std::fs::remove_dir_all(&root);
    assert!(forward < BUDGET, "forward median {forward:?} exceeds {BUDGET:?}");
    assert!(inverse < BUDGET, "inverse median {inverse:?} exceeds {BUDGET:?}");
}
