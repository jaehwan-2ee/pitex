//! Port of `Packages/TexCore/Tests/TexCoreTests/ProjectSearchTests.swift` —
//! keep both suites aligned.

use project_core::search::{changed_span, replace_all, search, CompiledSearch, PathFilter, SearchOptions};

fn opts(query: &str) -> SearchOptions {
    SearchOptions { query: query.into(), ..Default::default() }
}

fn ranges(text: &str, options: &SearchOptions) -> Vec<(usize, usize, usize)> {
    search(text, options)
        .unwrap()
        .into_iter()
        .map(|m| (m.line, m.range.start, m.range.end))
        .collect()
}

#[test]
fn literal_matches_every_occurrence_with_line_and_preview() {
    let found = search("foo bar foo", &opts("foo")).unwrap();
    assert_eq!(found.len(), 2);
    assert_eq!((found[0].line, found[0].range.clone()), (1, 0..3));
    assert_eq!((found[1].line, found[1].range.clone()), (1, 8..11));
    assert_eq!(&*found[0].preview, "foo bar foo");
}

#[test]
fn literal_query_escapes_regex_metacharacters() {
    assert_eq!(ranges("a.b axb", &opts("a.b")), vec![(1, 0, 3)]);
    assert_eq!(ranges("f(x)", &opts("(")), vec![(1, 1, 2)]);
}

#[test]
fn case_sensitivity_toggle() {
    assert_eq!(ranges("Foo foo FOO", &opts("foo")).len(), 3);
    let sensitive = SearchOptions { case_sensitive: true, ..opts("foo") };
    assert_eq!(ranges("Foo foo FOO", &sensitive), vec![(1, 4, 7)]);
}

#[test]
fn whole_word_rejects_matches_inside_words() {
    let whole = SearchOptions { whole_word: true, ..opts("cat") };
    assert_eq!(ranges("cat concat cat_ cats cat.", &whole), vec![(1, 0, 3), (1, 21, 24)]);
}

#[test]
fn whole_word_only_checks_word_character_edges() {
    let whole = SearchOptions { whole_word: true, ..opts("\\section") };
    assert_eq!(
        ranges("\\section \\sections a\\section", &whole),
        vec![(1, 0, 8), (1, 20, 28)]
    );
}

#[test]
fn matches_report_their_line_and_line_preview() {
    let found = search("alpha\nbeta\ngamma beta", &opts("beta")).unwrap();
    assert_eq!((found[0].line, found[0].range.clone()), (2, 6..10));
    assert_eq!(&*found[0].preview, "beta");
    assert_eq!((found[1].line, found[1].range.clone()), (3, 17..21));
    assert_eq!(&*found[1].preview, "gamma beta");
    assert_eq!((found[0].column, found[1].column), (0, 6));
    let crlf = search("a\r\nb\r\n", &opts("b")).unwrap();
    assert_eq!((crlf[0].line, &*crlf[0].preview), (2, "b"));
}

/// Hits number lines as TeX and the editor do: LF, CRLF and a lone CR each
/// end one line, on the ASCII, mixed UTF-8 and regex paths.
#[test]
fn hit_lines_count_lone_carriage_returns() {
    let places = |text: &str, options: &SearchOptions| {
        search(text, options).unwrap().into_iter().map(|m| [m.line, m.column]).collect::<Vec<_>>()
    };
    for options in [opts("c"), SearchOptions { case_sensitive: true, ..opts("c") }, SearchOptions { regex: true, ..opts("c") }] {
        assert_eq!(places("a\rb\nc\n", &options), [[3, 0]]);
        assert_eq!(places("é\rb\nc\n", &options), [[3, 0]]);
        assert_eq!(places("a\rb\rxc\r", &options), [[3, 1]]);
        assert_eq!(places("a\r\n\r\nc", &options), [[3, 0]]);
        assert_eq!(places("é\n\r\rc", &options), [[4, 0]]);
    }
    let hit = &search("a\rb c\rd", &opts("c")).unwrap()[0];
    assert_eq!((&*hit.preview, hit.excerpt().as_str()), ("b c", "b c"));
    // A match on the LF of a CRLF belongs to the line that CRLF ends.
    let lf = &search("ab\r\nc", &SearchOptions { regex: true, ..opts("\\n") }).unwrap()[0];
    assert_eq!([lf.line, lf.column, lf.byte_column], [1, 3, 2]);
    // A lone CR right before the match, split from its line by the scan.
    let cr = search("x\ry\rx", &opts("x")).unwrap();
    assert_eq!(cr.iter().map(|m| (m.line, &*m.preview)).collect::<Vec<_>>(), [(1, "x"), (3, "x")]);
}

#[test]
fn regex_mode_matches_and_expands_capture_groups() {
    let re = SearchOptions { regex: true, ..opts("[a-z](\\d+)") };
    assert_eq!(ranges("x1 y22 z333", &re), vec![(1, 0, 2), (1, 3, 6), (1, 7, 11)]);
    assert_eq!(replace_all("x1 y22 z333", &re, "$1-").unwrap(), ("1- 22- 333-".to_string(), 3));
}

/// Shared template rule (both ports): in regex mode `$N` and `${N}` insert
/// group N, `$$` inserts `$`; every other character, `\` included, is
/// literal. `$N` takes the longest digit run that names an existing group,
/// so `$1st` is group 1 then `st`; a missing group inserts nothing.
#[test]
fn regex_replacement_template_keeps_backslashes_and_expands_dollar_groups() {
    let re = |q: &str| SearchOptions { regex: true, ..opts(q) };
    let rep = |text: &str, q: &str, template: &str| replace_all(text, &re(q), template).unwrap().0;
    let emph = "\\\\emph\\{([^}]*)\\}";
    assert_eq!(rep("\\emph{a} \\emph{b}", emph, "\\textit{$1}"), "\\textit{a} \\textit{b}");
    assert_eq!(rep("ab", "(a)(b)", "$1x"), "ax");
    assert_eq!(rep("ab", "(a)(b)", "$1st"), "ast");
    assert_eq!(rep("ab", "(a)(b)", "${1}x"), "ax");
    assert_eq!(rep("ab", "(a)(b)", "$12"), "a2");
    assert_eq!(rep("ab", "(a)(b)", "$3|${3}"), "|");
    assert_eq!(rep("ab", "(a)(b)", "$$1 $x $"), "$1 $x $");
    assert_eq!(rep("ab", "(a)(b)", "\\$2\\n"), "\\b\\n");
    assert_eq!(rep("ab", "(a)|(z)", "[$2]"), "[]b");
}

#[test]
fn regex_anchors_match_before_crlf() {
    let text = "foo\r\nbar foo\r\nfoo";
    assert_eq!(ranges(text, &SearchOptions { regex: true, ..opts("foo$") }), vec![(1, 0, 3), (2, 9, 12), (3, 14, 17)]);
    assert_eq!(ranges(text, &SearchOptions { regex: true, ..opts("^bar") }), vec![(2, 5, 8)]);
}

#[test]
fn regex_anchors_match_at_line_boundaries() {
    let re = SearchOptions { regex: true, ..opts("^b\\w*$") };
    assert_eq!(ranges("abc\nbeta\nb x", &re), vec![(2, 4, 8)]);
}

#[test]
fn invalid_regex_is_an_error_for_search_and_replace() {
    let re = SearchOptions { regex: true, ..opts("(") };
    assert!(search("f(x)", &re).is_err());
    assert!(replace_all("f(x)", &re, "y").is_err());
}

#[test]
fn ranges_are_utf16_offsets_with_non_ascii_text() {
    let found = search("é😀 foo\n😀foo", &opts("foo")).unwrap();
    assert_eq!((found[0].line, found[0].range.clone()), (1, 4..7));
    assert_eq!((found[1].line, found[1].range.clone()), (2, 10..13));
    assert_eq!((found[0].column, found[1].column), (4, 2));
    assert_eq!(&*found[1].preview, "😀foo");
    assert_eq!(ranges("ÄRGER ärger", &opts("ärger")), vec![(1, 0, 5), (1, 6, 11)]);
}

#[test]
fn zero_length_regex_matches_are_skipped_and_do_not_loop() {
    let star = SearchOptions { regex: true, ..opts("x*") };
    assert!(ranges("abc", &star).is_empty());
    assert_eq!(replace_all("abc", &star, "-").unwrap(), ("abc".to_string(), 0));
    let caret = SearchOptions { regex: true, ..opts("^") };
    assert!(ranges("a\nb", &caret).is_empty());
    let a_star = SearchOptions { regex: true, ..opts("a*") };
    assert_eq!(ranges("baaac", &a_star), vec![(1, 1, 4)]);
    assert_eq!(replace_all("baaac", &a_star, "-").unwrap(), ("b-c".to_string(), 1));
}

#[test]
fn literal_mode_inserts_the_replacement_verbatim() {
    assert_eq!(
        replace_all("a a", &opts("a"), "$1\\").unwrap(),
        ("$1\\ $1\\".to_string(), 2)
    );
}

#[test]
fn replace_honours_case_and_whole_word() {
    assert_eq!(replace_all("Foo foo", &opts("foo"), "bar").unwrap(), ("bar bar".to_string(), 2));
    let whole = SearchOptions { whole_word: true, ..opts("cat") };
    assert_eq!(replace_all("cat concat", &whole, "dog").unwrap(), ("dog concat".to_string(), 1));
}

/// R9L-15: a whole-word match that overlaps a rejected one is still found,
/// and Replace All reaches it.
#[test]
fn whole_word_finds_a_match_overlapping_a_rejected_one() {
    let whole = SearchOptions { whole_word: true, ..opts("a-a") };
    assert_eq!(ranges("xa-a-a", &whole), vec![(1, 3, 6)]);
    assert_eq!(replace_all("xa-a-a", &whole, "b").unwrap(), ("xa-b".to_string(), 1));
}

/// Every hit of a long line keeps its own position, and all of them share one
/// copy of the line.
#[test]
fn hits_on_one_long_line_share_its_text_and_show_a_bounded_excerpt() {
    let found = search(&"0.25 ".repeat(4096), &opts("0.25")).unwrap();
    assert_eq!(found.len(), 4096);
    for (i, m) in found.iter().enumerate() {
        assert_eq!((m.line, m.column, m.range.clone()), (1, i * 5, i * 5..i * 5 + 4));
        assert_eq!(m.preview.as_ptr(), found[0].preview.as_ptr(), "hit {i} copied its line");
        assert!(m.excerpt().starts_with(if i < 6 { "0.25" } else { "…0.25" }));
        assert!(m.excerpt().chars().count() <= 228, "hit {i}");
    }
    assert_eq!(search("  é😀 한글 foo\r\n", &opts("foo")).unwrap()[0].excerpt(), "é😀 한글 foo");
}

/// A capped search keeps only the first hits but still counts every one, so
/// a dense pattern on a large file does not hold a record per character.
#[test]
fn capped_search_keeps_the_first_hits_and_counts_the_rest() {
    let dense = "x".repeat(4 << 20);
    let any = SearchOptions { regex: true, ..opts(".") };
    let (kept, total) = CompiledSearch::compile(&any).unwrap().search_capped(&dense, 2000);
    assert_eq!((kept.len(), total), (2000, 4_194_304));
    assert!(kept.capacity() <= 4096, "kept {} slots for 2000 hits", kept.capacity());
    assert_eq!(kept[1999].range, 1999..2000);

    let text = "a b\né a\r\nb a\n";
    let all = search(text, &opts("a")).unwrap();
    for limit in 0..=all.len() + 1 {
        let (kept, total) = CompiledSearch::compile(&opts("a")).unwrap().search_capped(text, limit);
        assert_eq!((kept.as_slice(), total), (&all[..limit.min(all.len())], all.len()), "limit {limit}");
    }
    assert_eq!(CompiledSearch::compile(&opts("")).unwrap().search_capped(text, 5), (Vec::new(), 0));
}

/// A preview shows the match as the whole text has it: across lines, with
/// its groups expanded, and with the context a pattern needs.
#[test]
fn replacement_previews_come_from_the_whole_text_match() {
    let previews = |text: &str, options: &SearchOptions, replacement: &str| {
        CompiledSearch::compile(options)
            .unwrap()
            .preview_replacements(text, replacement, 10)
            .into_iter()
            .map(|p| [p.before, p.after])
            .collect::<Vec<_>>()
    };
    let re = |q: &str| SearchOptions { regex: true, ..opts(q) };
    assert_eq!(previews("red\nblue\n", &re("red\\s+blue"), "green"), [["red↵blue", "green"]]);
    assert_eq!(previews("a red\r\nblue b\r\nc", &re("(red)\\s+(blue)"), "$2 $1"), [["a red↵blue b", "a blue red b"]]);
    assert_eq!(previews("end\nnext\n", &re("end\\n"), ""), [["end↵next", "next"]]);
    // A lone CR ends the excerpt's lines too, and a CRLF shows one ↵.
    assert_eq!(previews("x\ra red\r\nblue\rb", &re("red\\s+blue"), "g"), [["a red↵blue", "a g"]]);
    assert_eq!(previews("x\rred\rblue\ry", &re("red\\s+blue"), "g"), [["red↵blue", "g"]]);
    // Each row replaces its own match only; the literal `$1` stays.
    assert_eq!(previews("  a b a", &opts("a"), "$1"), [["a b a", "$1 b a"], ["a b a", "a b $1"]]);
    // A long line is cut around the match on both sides.
    let long = format!("{}X{}", "a".repeat(5000), "b".repeat(5000));
    let around = |shown: &str, tail: usize| format!("…{}{shown}{}…", "a".repeat(26), "b".repeat(tail));
    assert_eq!(previews(&long, &opts("x"), "yz"), [[around("X", 199), around("yz", 198)]]);
    let limited = CompiledSearch::compile(&opts("a")).unwrap().preview_replacements("a a a", "b", 2);
    assert_eq!(limited.len(), 2);
    assert!(previews("abc", &opts(""), "x").is_empty());
}

#[test]
fn empty_query_finds_nothing() {
    assert!(ranges("abc", &opts("")).is_empty());
    assert_eq!(replace_all("abc", &opts(""), "x").unwrap(), ("abc".to_string(), 0));
}

#[test]
fn changed_span_is_the_smallest_utf16_edit() {
    assert_eq!(
        changed_span("é cat\nkeep\ncat end\n", "é dog\nkeep\ndog end\n"),
        (2..14, "dog\nkeep\ndog".to_string())
    );
    assert_eq!(changed_span("abc", "abc"), (3..3, String::new()));
    assert_eq!(changed_span("ab", "aXb"), (1..1, "X".to_string()));
    assert_eq!(changed_span("aa", "aaa"), (2..2, "a".to_string()));
    assert_eq!(changed_span("😀a😀", "😀b😀"), (2..3, "b".to_string()));
    assert_eq!(changed_span("e\u{301}", "\u{e9}"), (0..2, "\u{e9}".to_string()));
}

#[test]
fn file_fields_keep_included_globs_and_drop_excluded_ones() {
    let filter = |include: &str, exclude: &str| {
        PathFilter::new(&SearchOptions { include: include.into(), exclude: exclude.into(), ..opts("x") })
    };
    let keeps = |f: &PathFilter, paths: &[&str]| paths.iter().filter(|p| f.matches(p)).map(|p| p.to_string()).collect::<Vec<_>>();
    let paths = ["main.tex", "refs.bib", "chapters/intro.tex", "chapters/old/draft.tex", "old/main.tex", "style/My.STY"];
    assert_eq!(keeps(&filter("", ""), &paths), paths);
    // `*` stays in one folder; a name pattern applies at every depth.
    assert_eq!(keeps(&filter("*.tex", ""), &paths), ["main.tex", "chapters/intro.tex", "chapters/old/draft.tex", "old/main.tex"]);
    assert_eq!(keeps(&filter("chapters/*.tex", ""), &paths), ["chapters/intro.tex"]);
    // `**` crosses folders, including none; a folder keeps what is under it.
    assert_eq!(keeps(&filter("chapters/**/*.tex", ""), &paths), ["chapters/intro.tex", "chapters/old/draft.tex"]);
    assert_eq!(keeps(&filter("./chapters/", ""), &paths), ["chapters/intro.tex", "chapters/old/draft.tex"]);
    assert_eq!(keeps(&filter("chapters\\old", ""), &paths), ["chapters/old/draft.tex"]);
    assert_eq!(keeps(&filter("chapters/*", ""), &paths), ["chapters/intro.tex"]);
    // Excludes win, lists are comma-separated, and case is ignored.
    assert_eq!(keeps(&filter("", "old, *.bib"), &paths), ["main.tex", "chapters/intro.tex", "style/My.STY"]);
    assert_eq!(keeps(&filter("*.sty , refs.???", ""), &paths), ["refs.bib", "style/My.STY"]);
    assert_eq!(keeps(&filter("?ain.tex", "old/**"), &paths), ["main.tex"]);
    // Many `*` over a long name must not retry the same position.
    let long = format!("{}.tex", "a".repeat(60));
    assert!(!filter(&format!("{}b.tex", "*a".repeat(20)), "").matches(&long));
    assert!(filter(&format!("{}.tex", "*a".repeat(20)), "").matches(&long));
    assert!(filter(&format!("{}*.tex", "**/".repeat(20)), "").matches(&format!("{}x.tex", "d/".repeat(20))));
}

#[test]
fn path_filter_handles_long_star_patterns_without_stack_overflow() {
    let handle = std::thread::Builder::new()
        .stack_size(512 * 1024)
        .spawn(|| {
            let stars = "*".repeat(60_000);
            let f = PathFilter::new(&SearchOptions { include: stars, ..opts("x") });
            assert!(f.matches("a.tex"));
            assert!(f.matches("dir/a.tex"));
            let alternating = "**/".repeat(15_000) + "a.tex";
            let f2 = PathFilter::new(&SearchOptions { include: alternating, ..opts("x") });
            assert!(f2.matches("a.tex"));
            assert!(f2.matches("x/y/a.tex"));
            assert!(!f2.matches("b.tex"));
        })
        .unwrap();
    handle.join().unwrap();
}
