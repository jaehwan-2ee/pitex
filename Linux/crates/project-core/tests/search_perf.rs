//! Performance budgets and parity tests for project-wide search/replace.
use project_core::search::{changed_span, CompiledSearch, SearchMatch, SearchOptions};
use std::ops::Range;
use std::time::Instant;

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(f64::total_cmp);
    v[v.len() / 2]
}

fn floor_char_boundary(s: &str, index: usize) -> usize {
    let mut i = index.min(s.len());
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

fn corpus() -> Vec<String> {
    let fixture_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("..")
        .join("Fixtures")
        .join("projects")
        .join("large")
        .join("main.tex");
    let base = std::fs::read_to_string(fixture_path).unwrap();
    let chunk = &base[..floor_char_boundary(&base, 20_000)];
    (0..300)
        .map(|i| format!("% chapter {i}\n{chunk}\n\\section{{Section {i}}}\n"))
        .collect()
}

/// Frozen reference implementation of `changed_span` (char-by-char zip).
fn ref_changed_span(old: &str, new: &str) -> (Range<usize>, String) {
    let prefix = old
        .char_indices()
        .zip(new.chars())
        .find(|((_, a), b)| a != b)
        .map(|((i, _), _)| i)
        .unwrap_or(old.len().min(new.len()));
    let suffix: usize = old[prefix..]
        .chars()
        .rev()
        .zip(new[prefix..].chars().rev())
        .take_while(|(a, b)| a == b)
        .map(|(a, _)| a.len_utf8())
        .sum();
    let start = old[..prefix].encode_utf16().count();
    (
        start..start + old[prefix..old.len() - suffix].encode_utf16().count(),
        new[prefix..new.len() - suffix].to_string(),
    )
}

/// Frozen reference UTF-16 line/column/preview calculation for a match span.
fn ref_match(text: &str, start: usize, end: usize) -> SearchMatch {
    // TeX lines: LF, CRLF and a lone CR each end one; a CR before an LF
    // is part of the CRLF break.
    let before = &text[..start];
    let ends: Vec<usize> = (0..start)
        .filter(|&i| text.as_bytes()[i] == b'\n' || (text.as_bytes()[i] == b'\r' && text.as_bytes().get(i + 1) != Some(&b'\n')))
        .collect();
    let line = ends.len() + 1;
    let line_start = ends.last().map_or(0, |i| i + 1);
    let utf16 = before.encode_utf16().count();
    let column = text[line_start..start].encode_utf16().count();
    let match_utf16 = text[start..end].encode_utf16().count();
    let rest = &text[line_start..];
    let preview: std::sync::Arc<str> = rest[..rest.find(['\n', '\r']).unwrap_or(rest.len())].into();
    SearchMatch { line, column, byte_column: (start - line_start).min(preview.len()), range: utf16..utf16 + match_utf16, preview }
}

#[test]
fn compiled_search_and_changed_span_match_reference_implementation() {
    let texts = [
        "foo bar foo\nbaz FOO\r\nqux foo\rfoo\n",
        "foo\nfoo bar foo\nfoo\nfoo\n",
        "é😀 foo foo\n😀foo\r\nÄRGER ärger 𐍈foo\n\\section \\sections a\\section",
        "\\emph{a} \\emph{😀}\r\n\\emph{e\u{301}} and \\emph{\u{e9}}\n",
        "line1\n\nline3\r\n",
        "foo\rbar foo\r\rfoo\r",
        "é foo\rfoo\r\nfoo\n\rfoo\r\n\r\nfoo",
        "a\r\nb\ra\nb\r\n",
        "",
    ];
    let cases = [
        (SearchOptions { query: "foo".into(), case_sensitive: false, whole_word: false, regex: false, ..Default::default() }, "BAR"),
        (SearchOptions { query: "foo".into(), case_sensitive: true, whole_word: true, regex: false, ..Default::default() }, "$1\\"),
        (SearchOptions { query: "\\section".into(), case_sensitive: true, whole_word: true, regex: false, ..Default::default() }, "\\chapter"),
        (SearchOptions { query: "ärger".into(), case_sensitive: false, whole_word: false, regex: false, ..Default::default() }, "ruhig"),
        (SearchOptions { query: r"\\emph\{([^}]*)\}".into(), case_sensitive: true, whole_word: false, regex: true, ..Default::default() }, r"\textit{$1}"),
        (SearchOptions { query: r"\\emph\{([^}]*)\}".into(), case_sensitive: true, whole_word: false, regex: true, ..Default::default() }, "plain"),
        (SearchOptions { query: "x*".into(), case_sensitive: false, whole_word: false, regex: true, ..Default::default() }, "-"),
        (SearchOptions { query: "foo\\s+foo".into(), case_sensitive: false, whole_word: false, regex: true, ..Default::default() }, "PAIR"),
        (SearchOptions { query: "".into(), case_sensitive: false, whole_word: false, regex: false, ..Default::default() }, "x"),
        (SearchOptions { query: "\\n".into(), regex: true, ..Default::default() }, " "),
        (SearchOptions { query: "\\r".into(), regex: true, ..Default::default() }, " "),
        (SearchOptions { query: "^foo".into(), regex: true, ..Default::default() }, "bar"),
    ];

    for text in texts {
        for (options, replacement) in &cases {
            let compiled = CompiledSearch::compile(options).unwrap();
            let got = compiled.search(text);
            let direct = project_core::search::search(text, options).unwrap();
            assert_eq!(got, direct);

            // Independently verify every match's line, column, UTF-16 range, and preview.
            for m in &got {
                let mut u16_pos = 0usize;
                let mut byte_start = None;
                let mut byte_end = None;
                for (b, ch) in text.char_indices() {
                    if u16_pos == m.range.start {
                        byte_start = Some(b);
                    }
                    u16_pos += ch.len_utf16();
                    if u16_pos == m.range.end {
                        byte_end = Some(b + ch.len_utf8());
                    }
                }
                let (bs, be) = (byte_start.unwrap(), byte_end.unwrap());
                assert_eq!(*m, ref_match(text, bs, be), "match coordinate mismatch for {options:?}");
            }

            let (replaced, count) = compiled.replace_all(text, replacement);
            let (direct_rep, direct_count) = project_core::search::replace_all(text, options, replacement).unwrap();
            assert_eq!((&replaced, count), (&direct_rep, direct_count));
            assert_eq!(count, got.len());
            assert_eq!(changed_span(text, &replaced), ref_changed_span(text, &replaced));
        }
    }

    // Extra UTF-8 multi-byte boundary cases for `changed_span`.
    let repeated_prefix = "prefix_".repeat(40);
    let repeated_emoji = "😀".repeat(100);
    let repeated_emoji_mid = format!("{}x{}", "😀".repeat(50), "😀".repeat(50));
    let chunk64_a = format!("{}😀{}", "a".repeat(62), "z".repeat(66));
    let chunk64_b = format!("{}😁{}", "a".repeat(62), "z".repeat(66));
    let pairs = [
        ("😀a😀", "😀b😀"),
        ("😀😁", "😀😂"), // share first 3 UTF-8 bytes of the 2nd emoji
        ("\u{00E1}", "\u{00A1}"), // share trailing UTF-8 continuation byte 0xA1
        ("\u{0800}", "\u{10800}"), // share trailing UTF-8 continuation bytes 0xA0 0x80
        ("aa", "aaa"),
        ("aaa", "aa"),
        ("e\u{301}", "\u{e9}"),
        (repeated_prefix.as_str(), repeated_prefix.as_str()),
        ("", "abc"),
        ("abc", ""),
        (repeated_emoji.as_str(), repeated_emoji_mid.as_str()),
        (chunk64_a.as_str(), chunk64_b.as_str()),
    ];
    for (old, new) in pairs {
        assert_eq!(changed_span(old, new), ref_changed_span(old, new), "changed_span mismatch on {old:?} -> {new:?}");
    }
}

#[test]
#[ignore = "release performance benchmark"]
fn project_search_and_replace_stay_in_budget() {
    let files = corpus();
    let total_bytes: usize = files.iter().map(String::len).sum();
    assert!(total_bytes > 5_000_000);

    let lit_ci = SearchOptions {
        query: "section".into(),
        case_sensitive: false,
        whole_word: false,
        regex: false,
        ..Default::default()
    };
    let regex_opt = SearchOptions {
        query: r"\\(section|subsection)\{([^}]+)\}".into(),
        case_sensitive: false,
        whole_word: false,
        regex: true,
        ..Default::default()
    };

    let mut lit_ms = Vec::new();
    let mut lit_hits = 0usize;
    for _ in 0..7 {
        let t0 = Instant::now();
        let compiled = CompiledSearch::compile(&lit_ci).unwrap();
        let mut n = 0usize;
        for f in &files {
            n += compiled.search(f).len();
        }
        lit_hits = n;
        lit_ms.push(t0.elapsed().as_secs_f64() * 1e3);
    }
    let lit_med = median(lit_ms.clone());

    let mut re_ms = Vec::new();
    let mut re_hits = 0usize;
    for _ in 0..7 {
        let t0 = Instant::now();
        let compiled = CompiledSearch::compile(&regex_opt).unwrap();
        let mut n = 0usize;
        for f in &files {
            n += compiled.search(f).len();
        }
        re_hits = n;
        re_ms.push(t0.elapsed().as_secs_f64() * 1e3);
    }
    let re_med = median(re_ms.clone());

    let mut prev_ms = Vec::new();
    for _ in 0..7 {
        let t0 = Instant::now();
        let compiled = CompiledSearch::compile(&regex_opt).unwrap();
        let mut rows = 500usize;
        for f in &files {
            rows -= std::hint::black_box(compiled.preview_replacements(f, r"\$1{$2}", rows)).len();
        }
        assert_eq!(rows, 0);
        prev_ms.push(t0.elapsed().as_secs_f64() * 1e3);
    }
    let prev_med = median(prev_ms.clone());

    let big = files[0].repeat(400); // ~8 MB
    let mut big_after = big.clone();
    let pos = big.rfind("Section 0").expect("trailing section sentinel");
    big_after.replace_range(pos..pos + 7, "CHANGED");
    let mut span_ms = Vec::new();
    for _ in 0..7 {
        let t0 = Instant::now();
        let (r, rep) = changed_span(&big, &big_after);
        assert_eq!(rep, "CHANGED");
        assert_eq!(r.end - r.start, 7);
        span_ms.push(t0.elapsed().as_secs_f64() * 1e3);
    }
    let span_med = median(span_ms.clone());

    println!("literal CI ({lit_hits} hits, 300 files): median={lit_med:.2} ms of {lit_ms:.2?}");
    println!("regex ({re_hits} hits, 300 files): median={re_med:.2} ms of {re_ms:.2?}");
    println!("500-row regex preview replace: median={prev_med:.2} ms of {prev_ms:.2?}");
    println!("8 MB changed_span: median={span_med:.2} ms of {span_ms:.2?}");

    if !cfg!(debug_assertions) {
        // CI sets this because hosted runners are slower than the machines the budgets were set on.
        let k: f64 = std::env::var("PITEX_PERF_BUDGET_SCALE").ok().and_then(|v| v.parse().ok()).unwrap_or(1.0);
        assert!(lit_med < 20.0 * k, "literal CI search took {lit_med:.2} ms (budget {} ms)", 20.0 * k);
        assert!(re_med < 20.0 * k, "regex search took {re_med:.2} ms (budget {} ms)", 20.0 * k);
        assert!(prev_med < 3.0 * k, "500-row regex preview took {prev_med:.2} ms (budget {} ms)", 3.0 * k);
        assert!(span_med < 5.0 * k, "8 MB changed_span took {span_med:.2} ms (budget {} ms)", 5.0 * k);
    }
}
