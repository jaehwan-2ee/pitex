//! Port of `Packages/TexCore/Tests/TexCoreTests/QuickOpenTests.swift` —
//! keep both suites aligned.

use project_core::QuickOpen;

fn filter(query: &str, candidates: &[&str]) -> Vec<String> {
    let candidates: Vec<String> = candidates.iter().map(|c| c.to_string()).collect();
    QuickOpen::filter(query, &candidates)
}

#[test]
fn empty_query_lists_every_candidate_sorted() {
    assert_eq!(filter("", &["main.tex", "b/x.tex", "a.bib"]), ["a.bib", "b/x.tex", "main.tex"]);
    assert_eq!(filter("  ", &["z.tex", "a.tex"]), ["a.tex", "z.tex"]);
}

#[test]
fn ranks_basename_then_path_then_subsequence_matches() {
    let candidates = ["src/in/tro.tex", "main.tex", "intro/notes.tex", "figures/intro-diagram.pdf", "chapters/intro.tex"];
    assert_eq!(
        filter("intro", &candidates),
        ["chapters/intro.tex", "figures/intro-diagram.pdf", "intro/notes.tex", "src/in/tro.tex"]
    );
}

#[test]
fn case_insensitive_and_spaces_ignored() {
    assert_eq!(filter("Ch In", &["chapters/intro.tex", "Chin.tex", "other.tex"]), ["Chin.tex", "chapters/intro.tex"]);
    assert_eq!(filter("MAIN", &["Main.tex"]), ["Main.tex"]);
}

#[test]
fn ties_break_by_length_then_lexicographically() {
    assert_eq!(filter("a", &["c/a.tex", "b/a.tex", "ab.tex", "a.tex"]), ["a.tex", "ab.tex", "b/a.tex", "c/a.tex"]);
}
