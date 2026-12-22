//! Fold regions from the marks against the token walk they replaced,
//! frozen here, on real documents and random markup.
use editor_feature::fold::{compute_line_starts, find_regions_with_tokens, header_signature, line_index, FoldRegion};
use language_core::{DeterministicTeXLexer, LanguageToken, LanguageTokenKind, TeXDialect};

fn old_find_regions_with_tokens(text: &str, line_starts: &[(usize, usize)], tokens: &[LanguageToken]) -> Vec<FoldRegion> {
    let mut regions: Vec<FoldRegion> = Vec::new();
    let mut env_stack: Vec<(String, usize, String)> = Vec::new();
    let mut open_sections: Vec<(i32, usize, String)> = Vec::new();

    let section_level = |name: &str| -> Option<i32> {
        match name {
            "part" => Some(0),
            "chapter" => Some(1),
            "section" => Some(2),
            "subsection" => Some(3),
            "subsubsection" => Some(4),
            "paragraph" => Some(5),
            _ => None,
        }
    };

    // `closeSections(atOrAbove:endLine:)` — pops every open section at or
    // above `level`, emitting a region when the body spans >1 hidden line.
    fn close_sections(
        open_sections: &mut Vec<(i32, usize, String)>,
        regions: &mut Vec<FoldRegion>,
        level: i32,
        end_line: usize,
    ) {
        while let Some(last) = open_sections.last() {
            if last.0 < level {
                break;
            }
            let last = open_sections.pop().unwrap();
            if last.1 + 1 < end_line {
                regions.push(FoldRegion {
                    header_line: last.1,
                    hidden_line_range: (last.1 + 1, end_line - 1),
                    signature: last.2,
                    folded: false,
                });
            }
        }
    }

    let mut i = 0usize;
    while i < tokens.len() {
        let token = &tokens[i];
        let name = match &token.kind {
            LanguageTokenKind::ControlSequence(name) => name.as_str(),
            _ => {
                i += 1;
                continue;
            }
        };
        if name == "begin" || name == "end" {
            // The environment name follows as the next environmentName token.
            let mut name_value: Option<String> = None;
            let mut j = i + 1;
            while j < tokens.len() && j < i + 4 {
                match &tokens[j].kind {
                    LanguageTokenKind::EnvironmentName(env) => {
                        name_value = Some(env.clone());
                        break;
                    }
                    LanguageTokenKind::Whitespace(_) | LanguageTokenKind::LeftBrace => j += 1,
                    _ => break,
                }
            }
            let start = token.range.utf8_offset.max(0) as usize;
            if start >= text.len() {
                i += 1;
                continue;
            }
            let line = line_index(line_starts, start);
            if name == "begin" {
                if let Some(env_name) = name_value {
                    env_stack.push((
                        env_name.clone(),
                        line,
                        header_signature(
                            text,
                            line_starts,
                            &format!("begin:{env_name}"),
                            line,
                        ),
                    ));
                }
            } else if let Some(env_name) = name_value {
                if let Some(match_index) = env_stack.iter().rposition(|e| e.0 == env_name) {
                    let entry = env_stack.remove(match_index);
                    if entry.1 + 1 < line {
                        regions.push(FoldRegion {
                            header_line: entry.1,
                            hidden_line_range: (entry.1 + 1, line),
                            signature: entry.2,
                            folded: false,
                        });
                    }
                }
            }
        } else if let Some(level) = section_level(name) {
            let start = token.range.utf8_offset.max(0) as usize;
            if start < text.len() {
                let line = line_index(line_starts, start);
                close_sections(&mut open_sections, &mut regions, level, line);
                open_sections.push((
                    level,
                    line,
                    header_signature(text, line_starts, &format!("section:{name}"), line),
                ));
            }
        }
        i += 1;
    }
    close_sections(&mut open_sections, &mut regions, -1, line_starts.len());
    regions.sort_by_key(|r| r.header_line);
    let mut seen: std::collections::HashMap<(usize, String), usize> = std::collections::HashMap::new();
    for region in &mut regions {
        let count = seen.entry((region.header_line, region.signature.clone())).or_insert(0);
        *count += 1;
        if *count > 1 {
            region.signature = format!("{}#{}", region.signature, *count);
        }
    }
    regions
}

struct Rng(u64);
impl Rng {
    fn next(&mut self, bound: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % bound.max(1) as u64) as usize
    }
}

#[test]
fn regions_from_marks_match_the_token_walk() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../Fixtures/projects/large/main.tex");
    let mut documents = vec![std::fs::read_to_string(path).unwrap()];
    let pieces = [
        "\\begin{a}", "\\end{a}", "\\begin{b}", "\\end{b}", "\\begin {c}", "\\end{c}", "\\begin\n{d}",
        "\\section{S}", "\\subsection{T}", "\\part{P}", "\\paragraph{Q}", "\\chapter{C}", "\\section*{X}",
        "\n", "\n\n", "text ", "% c\n", "\\begin{}", "\\end",
    ];
    let mut rng = Rng(0x2545F4914F6CDD1D);
    for _ in 0..300 {
        documents.push((0..rng.next(80)).map(|_| pieces[rng.next(pieces.len())]).collect());
    }
    for (index, text) in documents.iter().enumerate() {
        let starts = compute_line_starts(text);
        let tokens = DeterministicTeXLexer::tokenize(text, TeXDialect::Latex);
        assert_eq!(find_regions_with_tokens(text, &starts, &tokens), old_find_regions_with_tokens(text, &starts, &tokens), "document {index}");
    }
}
