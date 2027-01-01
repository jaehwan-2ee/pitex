// Pitex-authored preview diagnostics. Copyright (c) 2026 Pitex contributors.
// SPDX-License-Identifier: AGPL-3.0-or-later
pub fn excerpt(bytes:&[u8])->String {
    let text=String::from_utf8_lossy(bytes);
    if text.len()<=4096{return text.into_owned();}
    const TAIL:&str="\n[truncated; see driver.log]";
    let mut length=4096-TAIL.len();while !text.is_char_boundary(length){length-=1;}
    format!("{}{TAIL}",&text[..length])
}
/// The rest of a LaTeX message, given the log after its first line: the lines
/// `(package)      text` that `\MessageBreak` starts, up to one without text.
pub fn message_continuation(log:&[u8])->String {
    let mut message=String::new();
    for line in log.split(|&byte|byte==b'\n').skip(1) {
        let line=String::from_utf8_lossy(line);
        let Some((name,text))=line.strip_prefix('(').and_then(|line|line.split_once(")  ")) else {break;};
        if name.contains(['(','/'])||text.trim().is_empty(){break;}
        message.push(' ');message.push_str(text.trim());
    }
    message
}
/// Whether an AUX file names a BibTeX database of its own.
pub fn names_bibliography(aux:&[u8])->bool {
    aux.split(|&byte|byte==b'\n').any(|line|line.starts_with(b"\\bibdata{"))
}
/// Whether a BBL file that TeX wrote itself has entries.
pub fn holds_references(bbl:&[u8])->bool {
    bbl.windows(8).any(|text|text==b"\\bibitem")
}
/// The warning for bibliographies that need a BibTeX run the preview does not make.
pub fn unserved_bibliographies(mut jobs:Vec<String>)->Option<String> {
    if jobs.is_empty(){return None;}
    jobs.sort();
    let files=jobs.iter().map(|job|format!("{job}.bbl")).collect::<Vec<_>>().join(", ");
    Some(format!("The preview builds only the main bibliography; citations and lists from {files} stay empty until a full build has written these files"))
}
/// The warning for indices whose `.ind` could not be built in the preview.
pub fn unserved_indices(mut jobs: Vec<String>) -> Option<String> {
    if jobs.is_empty() {
        return None;
    }
    jobs.sort();
    jobs.dedup();
    let files = jobs
        .iter()
        .map(|job| format!("{job}.ind"))
        .collect::<Vec<_>>()
        .join(", ");
    Some(format!(
        "The preview could not build indices for {files}; they stay empty until a full build has written these files"
    ))
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct IndexLevel {
    sort: String,
    actual: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum RangeKind {
    Open,
    None,
    Close,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PageRef {
    raw: String,
    encap: String,
    range: RangeKind,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum PageKey {
    LowerRoman(u32),
    Arabic(u32),
    LowerAlpha(u32),
    UpperRoman(u32),
    UpperAlpha(u32),
    Other(String),
}

struct IndexNode {
    sort: String,
    actual: String,
    pages: Vec<PageRef>,
    children: Vec<IndexNode>,
}

fn scan_braced(bytes: &[u8], start: usize) -> Option<(String, usize)> {
    if bytes.get(start) != Some(&b'{') {
        return None;
    }
    let mut depth = 0usize;
    let mut i = start;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => {
                i += 2;
                continue;
            }
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    let inner = String::from_utf8_lossy(&bytes[start + 1..i]).into_owned();
                    return Some((inner, i + 1));
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

fn unescape_index_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars();
    while let Some(c) = chars.next() {
        if c == '"' {
            if let Some(next) = chars.next() {
                out.push(next);
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn normalize_sort_key(input: &str) -> String {
    let unescaped = unescape_index_text(input);
    let mut out = String::with_capacity(unescaped.len());
    let mut in_space = false;
    for c in unescaped.trim().chars() {
        if c.is_ascii_whitespace() {
            if !in_space {
                out.push(' ');
                in_space = true;
            }
        } else {
            out.push(c);
            in_space = false;
        }
    }
    out
}

fn split_unescaped_once(input: &str, needle: char) -> Option<(&str, &str)> {
    let mut escaped = false;
    for (idx, c) in input.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if c == '"' {
            escaped = true;
        } else if c == needle {
            return Some((&input[..idx], &input[idx + c.len_utf8()..]));
        }
    }
    None
}

fn split_unescaped(input: &str, needle: char) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0;
    let mut escaped = false;
    for (idx, c) in input.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if c == '"' {
            escaped = true;
        } else if c == needle {
            parts.push(&input[start..idx]);
            start = idx + c.len_utf8();
        }
    }
    parts.push(&input[start..]);
    parts
}

fn parse_index_entry(line: &str) -> Option<(Vec<IndexLevel>, PageRef)> {
    let trimmed = line.trim();
    let rest = trimmed.strip_prefix("\\indexentry")?;
    let rest_bytes = rest.as_bytes();
    let (key, next) = scan_braced(rest_bytes, 0)?;
    let mut pos = next;
    while pos < rest_bytes.len() && rest_bytes[pos].is_ascii_whitespace() {
        pos += 1;
    }
    let (page, end) = scan_braced(rest_bytes, pos)?;
    if !rest_bytes[end..].iter().all(|b| b.is_ascii_whitespace()) {
        return None;
    }
    let page = page.trim().to_string();
    if page.is_empty() {
        return None;
    }
    let (levels_raw, encap_raw) = match split_unescaped_once(&key, '|') {
        Some((before, after)) => (before, after),
        None => (key.as_str(), ""),
    };
    let (range, encap_body) = if let Some(rest) = encap_raw.strip_prefix('(') {
        (RangeKind::Open, rest)
    } else if let Some(rest) = encap_raw.strip_prefix(')') {
        (RangeKind::Close, rest)
    } else {
        (RangeKind::None, encap_raw)
    };
    let raw_parts = split_unescaped(levels_raw, '!');
    if raw_parts.is_empty() || raw_parts.len() > 3 {
        return None;
    }
    let mut levels = Vec::with_capacity(raw_parts.len());
    for part in raw_parts {
        let (sort_raw, actual_raw) = match split_unescaped_once(part, '@') {
            Some((sort, actual)) => (sort, actual),
            None => (part, part),
        };
        let sort = normalize_sort_key(sort_raw);
        let actual = unescape_index_text(actual_raw).trim().to_string();
        if actual.is_empty() {
            return None;
        }
        levels.push(IndexLevel { sort, actual });
    }
    Some((
        levels,
        PageRef {
            raw: page,
            encap: unescape_index_text(encap_body.trim()),
            range,
        },
    ))
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum SortGroup {
    Symbol,
    Number,
    Letter(char),
}

fn sort_group(sort: &str) -> SortGroup {
    match sort.chars().next() {
        Some(c) if c.is_ascii_digit() => SortGroup::Number,
        Some(c) if c.is_alphabetic() => {
            SortGroup::Letter(c.to_uppercase().next().unwrap_or(c))
        }
        _ => SortGroup::Symbol,
    }
}

fn leading_number(s: &str) -> Option<u128> {
    let digits: String = s.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        None
    } else {
        digits.parse().ok()
    }
}

fn cmp_sort_keys(a: &str, b: &str) -> std::cmp::Ordering {
    let ga = sort_group(a);
    let gb = sort_group(b);
    let class_ord = match (ga, gb) {
        (SortGroup::Symbol, SortGroup::Symbol) => std::cmp::Ordering::Equal,
        (SortGroup::Symbol, _) => std::cmp::Ordering::Less,
        (_, SortGroup::Symbol) => std::cmp::Ordering::Greater,
        (SortGroup::Number, SortGroup::Number) => {
            leading_number(a).cmp(&leading_number(b))
        }
        (SortGroup::Number, SortGroup::Letter(_)) => std::cmp::Ordering::Less,
        (SortGroup::Letter(_), SortGroup::Number) => std::cmp::Ordering::Greater,
        (SortGroup::Letter(_), SortGroup::Letter(_)) => std::cmp::Ordering::Equal,
    };
    class_ord
        .then_with(|| a.to_lowercase().cmp(&b.to_lowercase()))
        .then_with(|| a.cmp(b))
}

fn parse_roman(s: &str, upper: bool) -> Option<u32> {
    if s.is_empty() {
        return None;
    }
    let mut total = 0u32;
    let mut prev = 0u32;
    for b in s.bytes().rev() {
        let val = match (upper, b) {
            (false, b'i') | (true, b'I') => 1,
            (false, b'v') | (true, b'V') => 5,
            (false, b'x') | (true, b'X') => 10,
            (false, b'l') | (true, b'L') => 50,
            (false, b'c') | (true, b'C') => 100,
            (false, b'd') | (true, b'D') => 500,
            (false, b'm') | (true, b'M') => 1000,
            _ => return None,
        };
        if val < prev {
            total = total.checked_sub(val)?;
        } else {
            total = total.checked_add(val)?;
            prev = val;
        }
    }
    (1..=3999).contains(&total).then_some(total)
}

fn page_key(raw: &str) -> PageKey {
    if let Some(n) = parse_roman(raw, false) {
        return PageKey::LowerRoman(n);
    }
    if !raw.is_empty() && raw.bytes().all(|b| b.is_ascii_digit()) {
        if let Ok(n) = raw.parse::<u32>() {
            return PageKey::Arabic(n);
        }
    }
    if raw.len() == 1 && raw.as_bytes()[0].is_ascii_lowercase() {
        return PageKey::LowerAlpha((raw.as_bytes()[0] - b'a') as u32);
    }
    if let Some(n) = parse_roman(raw, true) {
        return PageKey::UpperRoman(n);
    }
    if raw.len() == 1 && raw.as_bytes()[0].is_ascii_uppercase() {
        return PageKey::UpperAlpha((raw.as_bytes()[0] - b'A') as u32);
    }
    PageKey::Other(raw.to_string())
}

fn is_next_page(prev: &PageKey, next: &PageKey) -> bool {
    match (prev, next) {
        (PageKey::LowerRoman(a), PageKey::LowerRoman(b))
        | (PageKey::Arabic(a), PageKey::Arabic(b))
        | (PageKey::LowerAlpha(a), PageKey::LowerAlpha(b))
        | (PageKey::UpperRoman(a), PageKey::UpperRoman(b))
        | (PageKey::UpperAlpha(a), PageKey::UpperAlpha(b)) => *b == a.saturating_add(1),
        _ => false,
    }
}

fn wrap_encap(encap: &str, text: String) -> String {
    if encap.is_empty() {
        text
    } else {
        format!("\\{encap}{{{text}}}")
    }
}

fn format_pages(pages: &mut [PageRef]) -> String {
    pages.sort_by(|a, b| {
        page_key(&a.raw)
            .cmp(&page_key(&b.raw))
            .then_with(|| a.encap.cmp(&b.encap))
            .then_with(|| a.range.cmp(&b.range))
    });
    let mut rendered: Vec<(PageKey, String, String)> = Vec::new();
    let mut open_ranges: Vec<(String, PageKey, String)> = Vec::new();
    let mut normals: Vec<(PageKey, String, String)> = Vec::new();

    for page in pages.iter() {
        let key = page_key(&page.raw);
        match page.range {
            RangeKind::Open => {
                open_ranges.push((page.encap.clone(), key, page.raw.clone()));
            }
            RangeKind::Close => {
                let pos = open_ranges
                    .iter()
                    .position(|(e, _, _)| e == &page.encap)
                    .or_else(|| {
                        (page.encap.is_empty() && !open_ranges.is_empty()).then_some(0)
                    });
                if let Some(pos) = pos {
                    let (encap, start_key, start_raw) = open_ranges.remove(pos);
                    let span = if start_raw == page.raw {
                        start_raw
                    } else {
                        format!("{start_raw}--{}", page.raw)
                    };
                    rendered.push((start_key, encap.clone(), wrap_encap(&encap, span)));
                } else {
                    normals.push((key, page.encap.clone(), page.raw.clone()));
                }
            }
            RangeKind::None => {
                normals.push((key, page.encap.clone(), page.raw.clone()));
            }
        }
    }
    for (encap, key, raw) in open_ranges {
        normals.push((key, encap, raw));
    }

    normals.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)).then_with(|| a.2.cmp(&b.2)));
    normals.dedup_by(|a, b| a.1 == b.1 && a.2 == b.2);

    let mut i = 0;
    while i < normals.len() {
        let mut j = i;
        while j + 1 < normals.len()
            && normals[j + 1].1 == normals[i].1
            && is_next_page(&normals[j].0, &normals[j + 1].0)
        {
            j += 1;
        }
        let encap = &normals[i].1;
        if j >= i + 2 {
            let span = format!("{}--{}", normals[i].2, normals[j].2);
            rendered.push((normals[i].0.clone(), encap.clone(), wrap_encap(encap, span)));
        } else {
            for item in &normals[i..=j] {
                rendered.push((item.0.clone(), encap.clone(), wrap_encap(encap, item.2.clone())));
            }
        }
        i = j + 1;
    }

    rendered.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)).then_with(|| a.2.cmp(&b.2)));
    rendered.dedup_by(|a, b| a.2 == b.2);
    rendered.into_iter().map(|(_, _, text)| text).collect::<Vec<_>>().join(", ")
}

fn insert_node(nodes: &mut Vec<IndexNode>, levels: &[IndexLevel], page: PageRef) {
    let Some((first, rest)) = levels.split_first() else {
        return;
    };
    let node = match nodes
        .iter_mut()
        .find(|n| n.sort == first.sort && n.actual == first.actual)
    {
        Some(existing) => existing,
        None => {
            nodes.push(IndexNode {
                sort: first.sort.clone(),
                actual: first.actual.clone(),
                pages: Vec::new(),
                children: Vec::new(),
            });
            nodes.last_mut().unwrap()
        }
    };
    if rest.is_empty() {
        node.pages.push(page);
    } else {
        insert_node(&mut node.children, rest, page);
    }
}

fn sort_nodes(nodes: &mut [IndexNode]) {
    nodes.sort_by(|a, b| cmp_sort_keys(&a.sort, &b.sort).then_with(|| a.actual.cmp(&b.actual)));
    for node in nodes.iter_mut() {
        sort_nodes(&mut node.children);
    }
}

fn write_nodes(nodes: &mut [IndexNode], depth: usize, out: &mut String) {
    let (indent, cmd) = match depth {
        0 => ("  ", "\\item"),
        1 => ("    ", "\\subitem"),
        _ => ("      ", "\\subsubitem"),
    };
    let mut prev_group: Option<SortGroup> = None;
    for node in nodes.iter_mut() {
        if depth == 0 {
            let group = sort_group(&node.sort);
            if let Some(prev) = prev_group {
                if prev != group {
                    out.push_str("\n  \\indexspace\n\n");
                }
            }
            prev_group = Some(group);
        }
        out.push_str(indent);
        out.push_str(cmd);
        out.push(' ');
        out.push_str(&node.actual);
        if !node.pages.is_empty() {
            out.push_str(", ");
            out.push_str(&format_pages(&mut node.pages));
        }
        out.push('\n');
        if !node.children.is_empty() {
            write_nodes(&mut node.children, depth + 1, out);
        }
    }
}

/// Builds a `makeindex`-compatible `.ind` document in-process from TeX `.idx`
/// output. Returns `None` when the `.idx` contains no standard `\indexentry`
/// lines (e.g. empty `.idx`, `splitindex`, or `xindy` raw output).
pub fn build_index(idx: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(idx);
    let mut roots: Vec<IndexNode> = Vec::new();
    let mut accepted = 0usize;
    for line in text.lines() {
        if line.trim().is_empty() {
            continue;
        }
        if let Some((levels, page)) = parse_index_entry(line) {
            insert_node(&mut roots, &levels, page);
            accepted += 1;
        }
    }
    if accepted == 0 {
        return None;
    }
    sort_nodes(&mut roots);
    let mut out = String::from("\\begin{theindex}\n\n");
    write_nodes(&mut roots, 0, &mut out);
    out.push_str("\n\\end{theindex}\n");
    Some(out)
}

#[cfg(test)]mod tests {use super::*;
    #[test]fn unserved_bibliographies_are_named_in_one_warning(){
        assert!(names_bibliography(b"\\relax \n\\citation{c}\n\\bibdata{refs}\n"));
        assert!(!names_bibliography(b"\\relax \n\\citation{c}\n"));
        assert!(holds_references(b"\\begin{thebibliography}{1}\n\\bibitem{c} C.\n"));
        assert!(!holds_references(b"% written by bibtopic\n"));
        assert_eq!(unserved_bibliographies(Vec::new()),None);
        let warning=unserved_bibliographies(vec!["two".into(),"ch/one".into()]).unwrap();
        assert!(warning.contains("from ch/one.bbl, two.bbl stay empty"),"{warning}");
        assert!(!warning.contains('\n'));
    }
    #[test]fn unserved_indices_are_named_in_one_warning(){
        assert_eq!(unserved_indices(Vec::new()),None);
        let warning=unserved_indices(vec!["names".into(),"main".into(),"names".into()]).unwrap();
        assert!(warning.contains("for main.ind, names.ind;"),"{warning}");
        assert!(!warning.contains('\n'));
    }
    #[test]fn build_index_matches_makeindex_for_standard_entries(){
        let idx=b"\\indexentry{beta}{1}\n\\indexentry{alpha}{1}\n";
        assert_eq!(
            build_index(idx).as_deref(),
            Some("\\begin{theindex}\n\n  \\item alpha, 1\n\n  \\indexspace\n\n  \\item beta, 1\n\n\\end{theindex}\n")
        );
        assert_eq!(build_index(b"   \n\n"),None);
        assert_eq!(build_index(b"(indexentry :tkey ((\"alpha\")) :locref \"1\")\n"),None);
        assert_eq!(build_index(b"\\indexentry[sub]{alpha}{1}\n"),None);
    }
    #[test]fn build_index_handles_subitems_sorting_ranges_encaps_and_escapes(){
        let idx=concat!(
            "\\indexentry{animal!dog!puppy}{2}\n",
            "\\indexentry{animal!cat}{1}\n",
            "\\indexentry{animal}{1}\n",
            "\\indexentry{alpha@$\\alpha$}{1}\n",
            "\\indexentry{alpha@$\\alpha$}{2}\n",
            "\\indexentry{alpha@$\\alpha$}{3}\n",
            "\\indexentry{alpha@$\\alpha$}{5}\n",
            "\\indexentry{alpha@$\\alpha$}{6}\n",
            "\\indexentry{bar|(textbf}{2}\n",
            "\\indexentry{bar|)}{4}\n",
            "\\indexentry{same|(}{3}\n",
            "\\indexentry{same|)}{3}\n",
            "\\indexentry{qux|see{bar}}{5}\n",
            "\\indexentry{a\"!b}{1}\n",
            "\\indexentry{brace \\{ test}{1}\n",
            "\\indexentry{10}{1}\n",
            "\\indexentry{2}{1}\n",
            "\\indexentry{preface}{ii}\n",
            "\\indexentry{preface}{i}\n",
            "\\indexentry{preface}{iii}\n",
            "\\indexentry{preface}{1}\n",
        );
        let ind=build_index(idx.as_bytes()).unwrap();
        assert!(ind.contains("  \\item 2, 1\n  \\item 10, 1\n"),"{ind}");
        assert!(ind.contains("  \\item a!b, 1\n"),"{ind}");
        assert!(ind.contains("  \\item $\\alpha$, 1--3, 5, 6\n"),"{ind}");
        assert!(ind.contains("  \\item animal, 1\n    \\subitem cat, 1\n    \\subitem dog\n      \\subsubitem puppy, 2\n"),"{ind}");
        assert!(ind.contains("  \\item bar, \\textbf{2--4}\n"),"{ind}");
        assert!(ind.contains("  \\item brace \\{ test, 1\n"),"{ind}");
        assert!(ind.contains("  \\item preface, i--iii, 1\n"),"{ind}");
        assert!(ind.contains("  \\item qux, \\see{bar}{5}\n"),"{ind}");
        assert!(ind.contains("  \\item same, 3\n"),"{ind}");
    }
    #[test]fn a_wrapped_package_error_keeps_its_whole_reason(){
        assert_eq!(message_continuation(b"\n(fontspec)                      LuaTeX.\n(fontspec)                      \n(fontspec)                      You must change\n")," LuaTeX.");
        assert_eq!(message_continuation(b"\n\nSee the LaTeX manual\n"),"");
        assert_eq!(message_continuation(b"\n(/tmp/a.tex)  (b.tex\n"),"");
    }
    #[test]fn unicode_warnings_remain_json_strings(){let message="가".repeat(1400);let result=excerpt(message.as_bytes());assert!(result.len()<=4096);assert!(result.ends_with("[truncated; see driver.log]"));assert!(result.starts_with("가가"));assert_eq!(excerpt(b"invalid \xff diagnostic"),"invalid � diagnostic");}
}
