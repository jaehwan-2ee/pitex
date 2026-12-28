//! Port of `Packages/TexCore/Tests/TexCoreTests/WritingToolsTests.swift`.

use build_core::writing_tools::{self, caret_offset, lint, parse_chktex, parse_lacheck, WritingToolFailure};
use build_core::{BuildIssueRecord, BuildIssueSeverity, EnvironmentPolicy};

fn issue(sequence: u64, severity: BuildIssueSeverity, message: &str, file: &str, line: i64, column: Option<i64>) -> BuildIssueRecord {
    BuildIssueRecord { sequence, severity, message: message.into(), file: Some(file.into()), line: Some(line), column }
}

#[test]
fn chktex_output_becomes_issues_with_zero_based_columns() {
    let output = "3:12:Warning:26:You ought to remove spaces in front of punctuation.\n\
                  7:1:Error:15:No match found for `{'.\n\
                  9:4:Message:2:Non-breaking space (`~') should have been used: see \\ref.\n\
                  not a chktex line\n";
    assert_eq!(
        parse_chktex(output, "chapters/a.tex", &"twelve bytes\n".repeat(9)),
        vec![
            issue(0, BuildIssueSeverity::Warning, "ChkTeX 26: You ought to remove spaces in front of punctuation.", "chapters/a.tex", 3, Some(11)),
            issue(1, BuildIssueSeverity::Error, "ChkTeX 15: No match found for `{'.", "chapters/a.tex", 7, Some(0)),
            issue(2, BuildIssueSeverity::Warning, "ChkTeX 2: Non-breaking space (`~') should have been used: see \\ref.", "chapters/a.tex", 9, Some(3)),
        ]
    );
}

#[test]
fn lacheck_keeps_only_the_checked_file_including_windows_paths() {
    let checked = r"C:\Users\me\AppData\Local\Temp\pitex-tool-1\main.tex";
    let output = format!(
        "\"{checked}\", line 3: perhaps you should insert a `~' before \"\\ref\"\r\n\
         \"chapter.tex\", line 5: Dots should be ellipsis \"...\"\r\n\
         \"{checked}\", line 12: <- unmatched \"\\end{{itemize}}\": here\r\n"
    );
    assert_eq!(
        parse_lacheck(&output, "main.tex", checked, &"x\n".repeat(20)),
        vec![
            issue(0, BuildIssueSeverity::Warning, "lacheck: perhaps you should insert a `~' before \"\\ref\"", "main.tex", 3, None),
            issue(2, BuildIssueSeverity::Warning, "lacheck: <- unmatched \"\\end{itemize}\": here", "main.tex", 12, None),
        ]
    );
}

/// chktex and lacheck count LF-ended lines; issues name the TeX line (LF,
/// CRLF and a lone CR each end one) that jumps and the gutter use.
#[test]
fn tool_lines_become_tex_lines_in_files_with_lone_carriage_returns() {
    let text = "a\rb\nc é x\r\nd\re f\n";
    let output = "2:5:Warning:1:x\n1:3:Warning:1:b\n3:1:Warning:1:d\n3:4:Warning:1:f\n9:1:Warning:1:past\n";
    let places: Vec<_> = parse_chktex(output, "a.tex", text).iter().map(|i| [i.line.unwrap(), i.column.unwrap()]).collect();
    assert_eq!(places, [[3, 3], [2, 0], [4, 0], [5, 1], [9, 0]]);
    let lacheck = "\"t.tex\", line 2: c\n\"t.tex\", line 3: d\n\"t.tex\", line 7: past\n";
    let lines: Vec<_> = parse_lacheck(lacheck, "a.tex", "t.tex", text).iter().map(|i| i.line.unwrap()).collect();
    assert_eq!(lines, [3, 4, 7]);
}

#[test]
fn caret_keeps_its_line_across_formatting() {
    let formatted = "a\n\t\\item\nend";
    assert_eq!(caret_offset(1, 13, formatted), formatted.find("\nend").unwrap());
    assert_eq!(caret_offset(1, 1, formatted), 3);
    assert_eq!(caret_offset(2, 3, "a"), 1);
    // A lone CR ends a line, and a CRLF is one break (char offsets).
    assert_eq!(caret_offset(1, 1, "a\r\nbc\nd"), 4);
    assert_eq!(caret_offset(2, 1, "a\nb\rd"), 5);
    assert_eq!(caret_offset(2, 0, "é\r\r"), 3);
}

#[cfg(unix)]
mod fake_tools {
    use super::*;
    use std::path::{Path, PathBuf};

    /// Written from a child process: a write descriptor held in this
    /// multithreaded test process can leak into another thread's fork and
    /// make exec fail with ETXTBSY.
    fn tool(bin: &Path, name: &str, body: &str) {
        use std::io::Write;
        let path = bin.join(name);
        let mut child = std::process::Command::new("/bin/sh")
            .args(["-c", "cat > \"$1\" && chmod 755 \"$1\"", "sh"])
            .arg(&path)
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        // The fake's own PATH: the tool search PATH holds only `bin`.
        let script = format!("#!/bin/sh\nPATH=/usr/bin:/bin\n{body}\n");
        child.stdin.take().unwrap().write_all(script.as_bytes()).unwrap();
        assert!(child.wait().unwrap().success());
    }

    /// An empty bin folder for fake tools and `doc/main.tex` in a project folder.
    fn fixture(tag: &str) -> (PathBuf, PathBuf, EnvironmentPolicy) {
        let root = std::env::temp_dir().join(format!("WritingToolsTests-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (bin, doc) = (root.join("bin"), root.join("doc"));
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::create_dir_all(&doc).unwrap();
        std::fs::write(doc.join("main.tex"), "on disk\n").unwrap();
        let path = bin.to_string_lossy().into_owned();
        (bin, doc.join("main.tex"), EnvironmentPolicy::Replace([("PATH".to_string(), path)].into()))
    }

    #[test]
    fn lint_prefers_chktex_and_runs_in_the_document_folder() {
        let (bin, document, environment) = fixture("chktex");
        tool(&bin, "chktex", "printf '2:5:Warning:1:in %s\\n' \"$(pwd)\"; exit 2");
        tool(&bin, "lacheck", "exit 1");
        let folder = document.parent().unwrap().canonicalize().unwrap();
        assert_eq!(
            lint("a\nbbbbb\n", &document, "doc/main.tex", &environment),
            Ok(vec![issue(0, BuildIssueSeverity::Warning, &format!("ChkTeX 1: in {}", folder.display()), "doc/main.tex", 2, Some(4))])
        );
    }

    /// chktex exits 0 when it cannot open the file, which is not a clean document.
    #[test]
    fn a_file_chktex_cannot_open_is_a_failure() {
        let (bin, document, environment) = fixture("chktex-open");
        tool(&bin, "lacheck", "exit 1");
        let message = "chktex: WARNING -- Unable to open the TeX file `x.tex'.";
        tool(&bin, "chktex", &format!("echo \"{}\" >&2", message.replace('`', "\\`")));
        assert_eq!(
            lint("a\n", &document, "main.tex", &environment),
            Err(WritingToolFailure::Failed { tool: "chktex".into(), detail: message.into() })
        );
        // Any other note on stderr leaves the result as it is.
        for (status, output, count) in [(0, "", 0), (2, "1:1:Warning:1:x", 1), (3, "1:1:Error:1:x", 1)] {
            tool(&bin, "chktex", &format!("echo 'WARNING -- Could not find global resource file.' >&2; echo '{output}'; exit {status}"));
            assert_eq!(lint("a\n", &document, "main.tex", &environment).map(|issues| issues.len()), Ok(count), "{status}");
        }
    }

    #[test]
    fn chktex_columns_land_on_the_flagged_character() {
        let (bin, document, environment) = fixture("columns");
        // Reports each space before `\ref` as chktex does: one-based bytes
        // after expanding tabs to 8-column stops.
        tool(
            &bin,
            "chktex",
            r#"LC_ALL=C; export LC_ALL
for file; do :; done
expand "$file" | awk '{ print NR ":" index($0, " \\ref") ":Warning:2:Non-breaking space" }'
exit 2"#,
        );
        let text = "Figure \\ref{a}\r\né Figure \\ref{a}\n한글 Figure \\ref{a}\n😀 Figure \\ref{a}\n\tFigure \\ref{a}\né\tFigure \\ref{a}\n";
        let issues = lint(text, &document, "main.tex", &environment).unwrap();
        assert_eq!(
            issues.iter().map(|i| (i.line.unwrap(), i.column.unwrap())).collect::<Vec<_>>(),
            [(1, 6), (2, 8), (3, 9), (4, 8), (5, 7), (6, 8)]
        );
    }

    #[test]
    fn lint_falls_back_to_lacheck_on_the_buffer_text() {
        let (bin, document, environment) = fixture("lacheck");
        // Reports the scratch copy's second line, proving it holds the unsaved buffer.
        tool(&bin, "lacheck", "printf '\"%s\", line 2: %s\\n' \"$1\" \"$(sed -n 2p \"$1\")\"");
        // lacheck warns about tabs, so it must see them.
        let issues = lint("saved\nunsaved\tedit\n", &document, "main.tex", &environment).unwrap();
        assert_eq!(issues.iter().map(|i| i.message.as_str()).collect::<Vec<_>>(), ["lacheck: unsaved\tedit"]);
    }

    #[test]
    fn missing_tools_and_failures_are_reported() {
        let (bin, document, environment) = fixture("missing");
        assert_eq!(lint("", &document, "main.tex", &environment), Err(WritingToolFailure::NotInstalled));
        tool(&bin, "latexindent", "echo 'YAML broken' >&2; exit 255");
        assert_eq!(
            writing_tools::format("x", &document, &environment),
            Err(WritingToolFailure::Failed { tool: "latexindent".into(), detail: "YAML broken".into() })
        );
    }

    #[test]
    fn format_prefers_tex_fmt_then_latexindent_with_scratch_log() {
        let (bin, document, environment) = fixture("format");
        // latexindent must keep its indent.log out of the project: -c names the scratch folder.
        tool(&bin, "latexindent", "[ \"$1\" = -c ] && [ -d \"$2\" ] && tr a-z A-Z < \"$3\"");
        assert_eq!(writing_tools::format("abc\n", &document, &environment), Ok("ABC\n".into()));
        tool(&bin, "tex-fmt", "[ \"$1\" = --print ] && sed 's/^/fmt:/' \"$2\"");
        assert_eq!(writing_tools::format("abc\n", &document, &environment), Ok("fmt:abc\n".into()));
        let entries: Vec<_> = std::fs::read_dir(document.parent().unwrap()).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(entries, ["main.tex"]);
    }

    /// R11W-10: Perl ends lines its own way, CRLF on Windows and LF here.
    #[test]
    fn formatted_text_keeps_the_line_break_of_the_buffer() {
        let (bin, document, environment) = fixture("line-breaks");
        tool(&bin, "latexindent", "printf 'a\\r\\n\\tb\\r\\n'");
        assert_eq!(writing_tools::format("a\nb\n", &document, &environment), Ok("a\n\tb\n".into()));
        tool(&bin, "latexindent", "printf 'a\\n\\tb\\n'");
        assert_eq!(writing_tools::format("a\r\nb\r\n", &document, &environment), Ok("a\r\n\tb\r\n".into()));
    }

    #[test]
    fn scratch_directory_is_private_and_never_deletes_existing_dirs() {
        let (bin, document, environment) = fixture("private");
        // Inspect the scratch directory and file modes from inside the tool.
        tool(
            &bin,
            "lacheck",
            "dir=$(dirname \"$1\"); \
             dmode=$(stat -c '%a' \"$dir\" 2>/dev/null || stat -f '%Lp' \"$dir\"); \
             fmode=$(stat -c '%a' \"$1\" 2>/dev/null || stat -f '%Lp' \"$1\"); \
             printf '\"%s\", line 1: %s %s\\n' \"$1\" \"$dmode\" \"$fmode\"",
        );
        // Pre-populate predictable pitex-tool-<pid>-<n> directories to verify
        // writing tools neither reuse nor recursively delete existing dirs.
        let pid = std::process::id();
        let precreated: Vec<PathBuf> = (0..16)
            .map(|n| {
                let dir = std::env::temp_dir().join(format!("pitex-tool-{pid}-{n}"));
                let _ = std::fs::create_dir_all(&dir);
                std::fs::write(dir.join("sentinel.txt"), "keep").unwrap();
                dir
            })
            .collect();

        let issues = lint("secret draft\n", &document, "main.tex", &environment).unwrap();

        let kept_all = precreated.iter().all(|d| d.join("sentinel.txt").exists());
        for dir in &precreated {
            let _ = std::fs::remove_dir_all(dir);
        }
        assert!(kept_all, "writing tool deleted a pre-existing directory");
        assert_eq!(
            issues.iter().map(|i| i.message.as_str()).collect::<Vec<_>>(),
            ["lacheck: 700 600"]
        );
    }
}
