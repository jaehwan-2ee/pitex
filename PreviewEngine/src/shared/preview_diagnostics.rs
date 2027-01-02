// Pitex-authored preview diagnostics. Copyright (c) 2026 Pitex contributors.
// SPDX-License-Identifier: AGPL-3.0-or-later
use std::collections::BTreeMap;
use std::path::{Component, Path};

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
/// The warning for glossaries or nomenclature files that the preview does not build.
pub fn unserved_glossaries(mut files: Vec<String>) -> Option<String> {
    if files.is_empty() {
        return None;
    }
    files.sort();
    files.dedup();
    let list = files.join(", ");
    Some(format!(
        "The preview does not build glossaries or nomenclature ({list}); these sections stay empty until a full build has written these files"
    ))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexStyle {
    pub keyword: String,
    pub arg_open: char,
    pub arg_close: char,
    pub range_open: char,
    pub range_close: char,
    pub level: char,
    pub quote: char,
    pub actual: char,
    pub encap: char,
    pub escape: char,
    pub page_compositor: String,
    pub preamble: String,
    pub postamble: String,
    pub group_skip: String,
    pub headings_flag: i32,
    pub heading_prefix: String,
    pub heading_suffix: String,
    pub symhead_positive: String,
    pub symhead_negative: String,
    pub numhead_positive: String,
    pub numhead_negative: String,
    pub item_0: String,
    pub item_1: String,
    pub item_2: String,
    pub item_01: String,
    pub item_x1: String,
    pub item_12: String,
    pub item_x2: String,
    pub delim_0: String,
    pub delim_1: String,
    pub delim_2: String,
    pub delim_n: String,
    pub delim_r: String,
    pub delim_t: String,
    pub encap_prefix: String,
    pub encap_infix: String,
    pub encap_suffix: String,
    pub suffix_2p: Option<String>,
    pub suffix_3p: Option<String>,
    pub suffix_mp: Option<String>,
}

impl Default for IndexStyle {
    fn default() -> Self {
        Self {
            keyword: "\\indexentry".to_string(),
            arg_open: '{',
            arg_close: '}',
            range_open: '(',
            range_close: ')',
            level: '!',
            quote: '"',
            actual: '@',
            encap: '|',
            escape: '\\',
            page_compositor: "-".to_string(),
            preamble: "\\begin{theindex}\n".to_string(),
            postamble: "\n\n\\end{theindex}\n".to_string(),
            group_skip: "\n\n  \\indexspace\n".to_string(),
            headings_flag: 0,
            heading_prefix: String::new(),
            heading_suffix: String::new(),
            symhead_positive: "Symbols".to_string(),
            symhead_negative: "symbols".to_string(),
            numhead_positive: "Numbers".to_string(),
            numhead_negative: "numbers".to_string(),
            item_0: "\n  \\item ".to_string(),
            item_1: "\n    \\subitem ".to_string(),
            item_2: "\n      \\subsubitem ".to_string(),
            item_01: "\n    \\subitem ".to_string(),
            item_x1: "\n    \\subitem ".to_string(),
            item_12: "\n      \\subsubitem ".to_string(),
            item_x2: "\n      \\subsubitem ".to_string(),
            delim_0: ", ".to_string(),
            delim_1: ", ".to_string(),
            delim_2: ", ".to_string(),
            delim_n: ", ".to_string(),
            delim_r: "--".to_string(),
            delim_t: String::new(),
            encap_prefix: "\\".to_string(),
            encap_infix: "{".to_string(),
            encap_suffix: "}".to_string(),
            suffix_2p: None,
            suffix_3p: None,
            suffix_mp: None,
        }
    }
}

struct IstParser<'a> {
    src: &'a str,
    pos: usize,
}

impl<'a> IstParser<'a> {
    fn new(src: &'a str) -> Self {
        Self { src, pos: 0 }
    }

    fn rest(&self) -> &'a str {
        &self.src[self.pos..]
    }

    fn peek(&self) -> Option<char> {
        self.rest().chars().next()
    }

    fn next_char(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.pos += c.len_utf8();
        Some(c)
    }

    fn skip_ws_and_comments(&mut self) {
        loop {
            while let Some(c) = self.peek() {
                if c.is_ascii_whitespace() {
                    self.pos += c.len_utf8();
                } else {
                    break;
                }
            }
            if self.peek() == Some('%') {
                while let Some(c) = self.next_char() {
                    if c == '\n' {
                        break;
                    }
                }
            } else {
                break;
            }
        }
    }

    fn read_ident(&mut self) -> Result<&'a str, String> {
        self.skip_ws_and_comments();
        let start = self.pos;
        while let Some(c) = self.peek() {
            if c.is_ascii_alphanumeric() || c == '_' {
                self.pos += c.len_utf8();
            } else {
                break;
            }
        }
        if self.pos == start {
            let found = self
                .peek()
                .map(|c| format!("`{c}`"))
                .unwrap_or_else(|| "end of input".to_string());
            return Err(format!("expected directive name in index style, found {found}"));
        }
        Ok(&self.src[start..self.pos])
    }

    fn read_escaped(&mut self) -> Result<char, String> {
        let next = self
            .next_char()
            .ok_or_else(|| "unterminated escape sequence in index style".to_string())?;
        Ok(match next {
            'n' => '\n',
            't' => '\t',
            'r' => '\r',
            '\\' => '\\',
            '"' => '"',
            '\'' => '\'',
            other => other,
        })
    }

    fn read_char_literal(&mut self, directive: &str) -> Result<char, String> {
        self.skip_ws_and_comments();
        if self.next_char() != Some('\'') {
            return Err(format!(
                "expected character literal for index style directive `{directive}`"
            ));
        }
        let c = match self.next_char() {
            Some('\\') => self.read_escaped()?,
            Some('\'') => {
                return Err(format!(
                    "empty character literal for index style directive `{directive}`"
                ));
            }
            Some(c) => c,
            None => {
                return Err(format!(
                    "unterminated character literal for index style directive `{directive}`"
                ));
            }
        };
        if self.next_char() != Some('\'') {
            return Err(format!(
                "unterminated character literal for index style directive `{directive}`"
            ));
        }
        Ok(c)
    }

    fn read_string_literal(&mut self, directive: &str) -> Result<String, String> {
        self.skip_ws_and_comments();
        if self.next_char() != Some('"') {
            return Err(format!(
                "expected string literal for index style directive `{directive}`"
            ));
        }
        let mut out = String::new();
        loop {
            match self.next_char() {
                Some('"') => return Ok(out),
                Some('\\') => out.push(self.read_escaped()?),
                Some(c) => out.push(c),
                None => {
                    return Err(format!(
                        "unterminated string literal for index style directive `{directive}`"
                    ));
                }
            }
        }
    }

    fn read_int_literal(&mut self, directive: &str) -> Result<i32, String> {
        self.skip_ws_and_comments();
        let start = self.pos;
        if matches!(self.peek(), Some('+' | '-')) {
            self.pos += 1;
        }
        let digits_start = self.pos;
        while let Some(c) = self.peek() {
            if c.is_ascii_digit() {
                self.pos += 1;
            } else {
                break;
            }
        }
        if self.pos == digits_start {
            return Err(format!(
                "expected integer literal for index style directive `{directive}`"
            ));
        }
        self.src[start..self.pos].parse::<i32>().map_err(|_| {
            format!("invalid integer literal for index style directive `{directive}`")
        })
    }
}

/// Parses a MakeIndex `.ist` style file into an `IndexStyle`.
pub fn parse_index_style(text: &str) -> Result<IndexStyle, String> {
    let mut style = IndexStyle::default();
    let mut parser = IstParser::new(text);
    loop {
        parser.skip_ws_and_comments();
        if parser.peek().is_none() {
            break;
        }
        let key = parser.read_ident()?;
        match key {
            "keyword" => style.keyword = parser.read_string_literal(key)?,
            "arg_open" => style.arg_open = parser.read_char_literal(key)?,
            "arg_close" => style.arg_close = parser.read_char_literal(key)?,
            "range_open" => style.range_open = parser.read_char_literal(key)?,
            "range_close" => style.range_close = parser.read_char_literal(key)?,
            "level" => style.level = parser.read_char_literal(key)?,
            "quote" => style.quote = parser.read_char_literal(key)?,
            "actual" => style.actual = parser.read_char_literal(key)?,
            "encap" => style.encap = parser.read_char_literal(key)?,
            "escape" => style.escape = parser.read_char_literal(key)?,
            "page_compositor" => style.page_compositor = parser.read_string_literal(key)?,
            "preamble" => style.preamble = parser.read_string_literal(key)?,
            "postamble" => style.postamble = parser.read_string_literal(key)?,
            "group_skip" => style.group_skip = parser.read_string_literal(key)?,
            "headings_flag" | "lethead_flag" => {
                style.headings_flag = parser.read_int_literal(key)?;
            }
            "heading_prefix" | "lethead_prefix" => {
                style.heading_prefix = parser.read_string_literal(key)?;
            }
            "heading_suffix" | "lethead_suffix" => {
                style.heading_suffix = parser.read_string_literal(key)?;
            }
            "symhead_positive" => style.symhead_positive = parser.read_string_literal(key)?,
            "symhead_negative" => style.symhead_negative = parser.read_string_literal(key)?,
            "numhead_positive" => style.numhead_positive = parser.read_string_literal(key)?,
            "numhead_negative" => style.numhead_negative = parser.read_string_literal(key)?,
            "item_0" => style.item_0 = parser.read_string_literal(key)?,
            "item_1" => style.item_1 = parser.read_string_literal(key)?,
            "item_2" => style.item_2 = parser.read_string_literal(key)?,
            "item_01" => style.item_01 = parser.read_string_literal(key)?,
            "item_x1" => style.item_x1 = parser.read_string_literal(key)?,
            "item_12" => style.item_12 = parser.read_string_literal(key)?,
            "item_x2" => style.item_x2 = parser.read_string_literal(key)?,
            "delim_0" => style.delim_0 = parser.read_string_literal(key)?,
            "delim_1" => style.delim_1 = parser.read_string_literal(key)?,
            "delim_2" => style.delim_2 = parser.read_string_literal(key)?,
            "delim_n" => style.delim_n = parser.read_string_literal(key)?,
            "delim_r" => style.delim_r = parser.read_string_literal(key)?,
            "delim_t" => style.delim_t = parser.read_string_literal(key)?,
            "encap_prefix" => style.encap_prefix = parser.read_string_literal(key)?,
            "encap_infix" => style.encap_infix = parser.read_string_literal(key)?,
            "encap_suffix" => style.encap_suffix = parser.read_string_literal(key)?,
            "suffix_2p" => {
                let s = parser.read_string_literal(key)?;
                style.suffix_2p = (!s.is_empty()).then_some(s);
            }
            "suffix_3p" => {
                let s = parser.read_string_literal(key)?;
                style.suffix_3p = (!s.is_empty()).then_some(s);
            }
            "suffix_mp" => {
                let s = parser.read_string_literal(key)?;
                style.suffix_mp = (!s.is_empty()).then_some(s);
            }
            "line_max" | "indent_length" => {
                let _ = parser.read_int_literal(key)?;
            }
            "indent_space" | "setpage_prefix" | "setpage_suffix" | "page_precedence" => {
                let _ = parser.read_string_literal(key)?;
            }
            _ => return Err(format!("unknown index style directive `{key}`")),
        }
    }
    Ok(style)
}

/// Returns true iff `name` is a safe relative MakeIndex style file name.
pub fn is_safe_style_name(name: &str) -> bool {
    if name.is_empty() || name.starts_with('-') || name.chars().any(|c| c.is_control()) {
        return false;
    }
    let mut has_normal = false;
    for component in Path::new(name).components() {
        match component {
            Component::Normal(_) => has_normal = true,
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return false,
        }
    }
    has_normal
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IndexJobRequest {
    pub style: Option<String>,
    pub unsupported_reason: Option<String>,
}

fn tokenize_command(cmd: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_token = false;
    let mut chars = cmd.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            c if c.is_ascii_whitespace() => {
                if in_token {
                    tokens.push(std::mem::take(&mut current));
                    in_token = false;
                }
            }
            '\'' => {
                in_token = true;
                for next in chars.by_ref() {
                    if next == '\'' {
                        break;
                    }
                    current.push(next);
                }
            }
            '"' => {
                in_token = true;
                while let Some(next) = chars.next() {
                    if next == '"' {
                        break;
                    }
                    if next == '\\' {
                        if let Some(&escaped) = chars.peek() {
                            if escaped == '"' || escaped == '\\' {
                                current.push(escaped);
                                chars.next();
                                continue;
                            }
                        }
                    }
                    current.push(next);
                }
            }
            _ => {
                in_token = true;
                current.push(c);
            }
        }
    }
    if in_token {
        tokens.push(current);
    }
    tokens
}

fn command_basename(exe: &str) -> String {
    let base = exe.rsplit(['/', '\\']).next().unwrap_or(exe);
    let lower = base.to_ascii_lowercase();
    lower.strip_suffix(".exe").unwrap_or(&lower).to_string()
}

fn normalize_job_name(arg: &str) -> String {
    let trimmed = arg.strip_prefix("./").unwrap_or(arg);
    trimmed.strip_suffix(".idx").unwrap_or(trimmed).to_string()
}

fn merge_index_request(
    requests: &mut BTreeMap<String, IndexJobRequest>,
    job: String,
    req: IndexJobRequest,
) {
    let entry = requests.entry(job).or_default();
    if req.style.is_some() {
        entry.style = req.style;
    }
    if req.unsupported_reason.is_some() {
        entry.unsupported_reason = req.unsupported_reason;
    }
}

fn parse_index_command(
    cmd: &str,
    main_job: &str,
    requests: &mut BTreeMap<String, IndexJobRequest>,
) {
    let tokens = tokenize_command(cmd);
    let Some(exe_raw) = tokens.first() else {
        return;
    };
    let exe = command_basename(exe_raw);
    if exe == "makeindex" {
        let mut req = IndexJobRequest::default();
        let mut target_job: Option<String> = None;
        let mut i = 1;
        while i < tokens.len() {
            let tok = &tokens[i];
            if tok == "-s" {
                i += 1;
                if let Some(style_name) = tokens.get(i) {
                    if is_safe_style_name(style_name) {
                        req.style = Some(style_name.clone());
                    } else if req.unsupported_reason.is_none() {
                        req.unsupported_reason =
                            Some(format!("unsupported makeindex style `{style_name}`"));
                    }
                } else if req.unsupported_reason.is_none() {
                    req.unsupported_reason =
                        Some("makeindex option `-s` is missing a style name".to_string());
                }
            } else if let Some(style_name) = tok.strip_prefix("-s") {
                if is_safe_style_name(style_name) {
                    req.style = Some(style_name.to_string());
                } else if req.unsupported_reason.is_none() {
                    req.unsupported_reason =
                        Some(format!("unsupported makeindex style `{style_name}`"));
                }
            } else if matches!(tok.as_str(), "-o" | "-t" | "-p") {
                i += 1;
            } else if tok.starts_with("-o") || tok.starts_with("-t") || tok.starts_with("-p") {
                // Inline option argument.
            } else if let Some(flags) = tok.strip_prefix('-') {
                if !flags.is_empty() && flags.chars().all(|c| matches!(c, 'q' | 'c' | 'r' | 'i')) {
                    // Safe boolean makeindex options.
                } else if req.unsupported_reason.is_none() {
                    req.unsupported_reason =
                        Some(format!("unsupported makeindex option `{tok}`"));
                }
            } else {
                let job = normalize_job_name(tok);
                if !job.is_empty() {
                    target_job = Some(job);
                }
            }
            i += 1;
        }
        let job = target_job.unwrap_or_else(|| main_job.to_string());
        if !job.is_empty() {
            merge_index_request(requests, job, req);
        }
    } else if matches!(
        exe.as_str(),
        "xindy" | "texindy" | "truexindy" | "mendex" | "upmendex" | "splitindex"
    ) {
        let mut idx_job: Option<String> = None;
        let mut last_positional: Option<String> = None;
        let mut i = 1;
        while i < tokens.len() {
            let tok = &tokens[i];
            if matches!(
                tok.as_str(),
                "-L" | "-C" | "-M" | "-I" | "-o" | "-t" | "-s" | "-p" | "-l" | "-d" | "-m" | "-r"
            ) {
                i += 2;
                continue;
            }
            if tok.starts_with('-') {
                i += 1;
                continue;
            }
            if tok.ends_with(".idx") {
                idx_job = Some(normalize_job_name(tok));
            }
            last_positional = Some(normalize_job_name(tok));
            i += 1;
        }
        let job = idx_job
            .or(last_positional)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| main_job.to_string());
        if !job.is_empty() {
            merge_index_request(
                requests,
                job,
                IndexJobRequest {
                    style: None,
                    unsupported_reason: Some(format!("unsupported index processor `{exe}`")),
                },
            );
        }
    }
}

/// Parses index processor requests from a TeX log (`imakeidx` warnings,
/// `runsystem(...)` calls, and `ltxdoc`/`doc` default `gind.ist`).
pub fn index_requests_from_log(log: &[u8], main_job: &str) -> BTreeMap<String, IndexJobRequest> {
    let text = String::from_utf8_lossy(log);
    let lines: Vec<&str> = text.lines().map(|l| l.trim_end_matches('\r')).collect();
    let mut requests: BTreeMap<String, IndexJobRequest> = BTreeMap::new();

    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        if line.starts_with("Package imakeidx Warning:") {
            let mut block = line.to_string();
            let mut prev_len = line.len();
            let mut j = i + 1;
            while j < lines.len() {
                let next = lines[j];
                if next.is_empty() {
                    break;
                }
                if let Some(rest) = next.strip_prefix("(imakeidx)") {
                    block.push(' ');
                    block.push_str(rest.trim_start());
                    prev_len = next.len();
                    j += 1;
                } else if prev_len >= 78
                    && !next.starts_with("Package ")
                    && !next.starts_with("LaTeX ")
                {
                    block.push_str(next);
                    prev_len = next.len();
                    j += 1;
                } else {
                    break;
                }
            }
            if block.contains("Remember to run") {
                if let Some((_, after_tick)) = block.split_once('`') {
                    if let Some((cmd, _)) = after_tick.split_once('\'') {
                        parse_index_command(cmd.trim(), main_job, &mut requests);
                    }
                }
            }
            i = j;
            continue;
        }
        if line.starts_with("runsystem(") {
            let mut buf = line.to_string();
            let mut prev_len = line.len();
            let mut j = i + 1;
            while !buf.contains(")...") && j < lines.len() {
                if prev_len < 78 && buf.contains(')') {
                    break;
                }
                let next = lines[j];
                if next.is_empty() {
                    break;
                }
                buf.push_str(next);
                prev_len = next.len();
                j += 1;
            }
            if let Some(after_open) = buf.strip_prefix("runsystem(") {
                let cmd = after_open
                    .split_once(")...")
                    .map(|(c, _)| c)
                    .or_else(|| after_open.rsplit_once(')').map(|(c, _)| c));
                if let Some(cmd) = cmd {
                    parse_index_command(cmd.trim(), main_job, &mut requests);
                }
            }
            i = j;
            continue;
        }
        i += 1;
    }

    let uses_ltxdoc =
        text.contains("Document Class: ltxdoc") || text.contains("Document Class: l3doc");
    if uses_ltxdoc && !main_job.is_empty() && !requests.contains_key(main_job) {
        requests.insert(
            main_job.to_string(),
            IndexJobRequest {
                style: Some("gind.ist".to_string()),
                unsupported_reason: None,
            },
        );
    }

    requests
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
enum PageAtom {
    LowerRoman(u32),
    Arabic(u32),
    LowerAlpha(u32),
    UpperRoman(u32),
    UpperAlpha(u32),
    Other(String),
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct PageKey(Vec<PageAtom>);

struct IndexNode {
    sort: String,
    actual: String,
    pages: Vec<PageRef>,
    children: Vec<IndexNode>,
}

fn scan_arg<'a>(input: &'a str, open: char, close: char, escape: char) -> Option<(&'a str, &'a str)> {
    let rest = input.strip_prefix(open)?;
    let mut depth = 1usize;
    let mut chars = rest.char_indices();
    while let Some((idx, c)) = chars.next() {
        if c == escape {
            let _ = chars.next();
            continue;
        }
        if c == close {
            depth -= 1;
            if depth == 0 {
                return Some((&rest[..idx], &rest[idx + c.len_utf8()..]));
            }
        } else if c == open {
            depth += 1;
        }
    }
    None
}

fn unescape_index_text(input: &str, quote: char, escape: char) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if escape != quote && c == escape && chars.peek() == Some(&quote) {
            out.push(c);
            out.push(chars.next().unwrap());
        } else if c == quote {
            if let Some(next) = chars.next() {
                out.push(next);
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn normalize_sort_key(input: &str, quote: char, escape: char) -> String {
    let unescaped = unescape_index_text(input, quote, escape);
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

fn split_unescaped_once(input: &str, needle: char, quote: char, escape: char) -> Option<(&str, &str)> {
    let mut chars = input.char_indices().peekable();
    while let Some((idx, c)) = chars.next() {
        if escape != quote && c == escape && chars.peek().is_some_and(|&(_, next)| next == quote) {
            let _ = chars.next();
            continue;
        }
        if c == quote {
            let _ = chars.next();
            continue;
        }
        if c == needle {
            return Some((&input[..idx], &input[idx + c.len_utf8()..]));
        }
    }
    None
}

fn split_unescaped(input: &str, needle: char, quote: char, escape: char) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0;
    let mut chars = input.char_indices().peekable();
    while let Some((idx, c)) = chars.next() {
        if escape != quote && c == escape && chars.peek().is_some_and(|&(_, next)| next == quote) {
            let _ = chars.next();
            continue;
        }
        if c == quote {
            let _ = chars.next();
            continue;
        }
        if c == needle {
            parts.push(&input[start..idx]);
            start = idx + c.len_utf8();
        }
    }
    parts.push(&input[start..]);
    parts
}

fn parse_index_entry(line: &str, style: &IndexStyle) -> Option<(Vec<IndexLevel>, PageRef)> {
    let trimmed = line.trim();
    let rest = trimmed.strip_prefix(style.keyword.as_str())?;
    let (key, after_key) = scan_arg(rest.trim_start(), style.arg_open, style.arg_close, style.escape)?;
    let (page_raw, trailing) = scan_arg(
        after_key.trim_start(),
        style.arg_open,
        style.arg_close,
        style.escape,
    )?;
    if !trailing.trim().is_empty() {
        return None;
    }
    let page = page_raw.trim().to_string();
    if page.is_empty() {
        return None;
    }
    let (levels_raw, encap_raw) = match split_unescaped_once(key, style.encap, style.quote, style.escape) {
        Some((before, after)) => (before, after),
        None => (key, ""),
    };
    let (range, encap_body) = if let Some(rest) = encap_raw.strip_prefix(style.range_open) {
        (RangeKind::Open, rest)
    } else if let Some(rest) = encap_raw.strip_prefix(style.range_close) {
        (RangeKind::Close, rest)
    } else {
        (RangeKind::None, encap_raw)
    };
    let raw_parts = split_unescaped(levels_raw, style.level, style.quote, style.escape);
    if raw_parts.is_empty() || raw_parts.len() > 3 {
        return None;
    }
    let mut levels = Vec::with_capacity(raw_parts.len());
    for part in raw_parts {
        let (sort_raw, actual_raw) =
            match split_unescaped_once(part, style.actual, style.quote, style.escape) {
                Some((sort, actual)) => (sort, actual),
                None => (part, part),
            };
        let sort = normalize_sort_key(sort_raw, style.quote, style.escape);
        let actual = unescape_index_text(actual_raw, style.quote, style.escape)
            .trim()
            .to_string();
        if actual.is_empty() {
            return None;
        }
        levels.push(IndexLevel { sort, actual });
    }
    Some((
        levels,
        PageRef {
            raw: page,
            encap: unescape_index_text(encap_body.trim(), style.quote, style.escape),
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

fn parse_page_atom(raw: &str) -> PageAtom {
    if let Some(n) = parse_roman(raw, false) {
        return PageAtom::LowerRoman(n);
    }
    if !raw.is_empty() && raw.bytes().all(|b| b.is_ascii_digit()) {
        if let Ok(n) = raw.parse::<u32>() {
            return PageAtom::Arabic(n);
        }
    }
    if raw.len() == 1 && raw.as_bytes()[0].is_ascii_lowercase() {
        return PageAtom::LowerAlpha((raw.as_bytes()[0] - b'a') as u32);
    }
    if let Some(n) = parse_roman(raw, true) {
        return PageAtom::UpperRoman(n);
    }
    if raw.len() == 1 && raw.as_bytes()[0].is_ascii_uppercase() {
        return PageAtom::UpperAlpha((raw.as_bytes()[0] - b'A') as u32);
    }
    PageAtom::Other(raw.to_string())
}

fn page_key(raw: &str, page_compositor: &str) -> PageKey {
    if !page_compositor.is_empty() && raw.contains(page_compositor) {
        let parts: Vec<&str> = raw.split(page_compositor).collect();
        if parts.len() > 1 && parts.iter().all(|p| !p.is_empty()) {
            return PageKey(parts.into_iter().map(parse_page_atom).collect());
        }
    }
    if raw.contains('.') {
        let parts: Vec<&str> = raw.split('.').collect();
        if parts.len() > 1 && parts.iter().all(|p| !p.is_empty()) {
            let atoms: Vec<PageAtom> = parts.into_iter().map(parse_page_atom).collect();
            if atoms.iter().all(|atom| !matches!(atom, PageAtom::Other(_))) {
                return PageKey(atoms);
            }
        }
    }
    PageKey(vec![parse_page_atom(raw)])
}

fn is_next_atom(prev: &PageAtom, next: &PageAtom) -> bool {
    match (prev, next) {
        (PageAtom::LowerRoman(a), PageAtom::LowerRoman(b))
        | (PageAtom::Arabic(a), PageAtom::Arabic(b))
        | (PageAtom::LowerAlpha(a), PageAtom::LowerAlpha(b))
        | (PageAtom::UpperRoman(a), PageAtom::UpperRoman(b))
        | (PageAtom::UpperAlpha(a), PageAtom::UpperAlpha(b)) => *b == a.saturating_add(1),
        _ => false,
    }
}

fn is_next_page(prev: &PageKey, next: &PageKey) -> bool {
    if prev.0.len() != next.0.len() || prev.0.is_empty() {
        return false;
    }
    let last = prev.0.len() - 1;
    prev.0[..last] == next.0[..last] && is_next_atom(&prev.0[last], &next.0[last])
}

fn wrap_encap(encap: &str, text: String, style: &IndexStyle) -> String {
    if encap.is_empty() {
        text
    } else {
        format!(
            "{}{encap}{}{text}{}",
            style.encap_prefix, style.encap_infix, style.encap_suffix
        )
    }
}

fn format_pages(pages: &mut [PageRef], style: &IndexStyle) -> String {
    pages.sort_by(|a, b| {
        page_key(&a.raw, &style.page_compositor)
            .cmp(&page_key(&b.raw, &style.page_compositor))
            .then_with(|| a.encap.cmp(&b.encap))
            .then_with(|| a.range.cmp(&b.range))
    });
    let mut rendered: Vec<(PageKey, String, String)> = Vec::new();
    let mut open_ranges: Vec<(String, PageKey, String)> = Vec::new();
    let mut closed_ranges: Vec<(PageKey, PageKey, String)> = Vec::new();
    let mut normals: Vec<(PageKey, String, String)> = Vec::new();

    for page in pages.iter() {
        let key = page_key(&page.raw, &style.page_compositor);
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
                    closed_ranges.push((start_key.clone(), key, encap.clone()));
                    let span = if start_raw == page.raw {
                        start_raw
                    } else {
                        format!("{start_raw}{}{}", style.delim_r, page.raw)
                    };
                    rendered.push((start_key, encap.clone(), wrap_encap(&encap, span, style)));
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

    normals.retain(|(key, encap, _)| {
        !closed_ranges
            .iter()
            .any(|(start, end, r_encap)| r_encap == encap && key >= start && key <= end)
    });

    normals.sort_by(|a, b| {
        a.1.cmp(&b.1)
            .then_with(|| a.0.cmp(&b.0))
            .then_with(|| a.2.cmp(&b.2))
    });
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
        let run_len = j - i + 1;
        if run_len == 2 {
            if let Some(suffix) = style.suffix_2p.as_deref() {
                let span = format!("{}{suffix}", normals[i].2);
                rendered.push((normals[i].0.clone(), encap.clone(), wrap_encap(encap, span, style)));
            } else {
                for item in &normals[i..=j] {
                    rendered.push((
                        item.0.clone(),
                        encap.clone(),
                        wrap_encap(encap, item.2.clone(), style),
                    ));
                }
            }
        } else if run_len == 3 {
            if let Some(suffix) = style.suffix_3p.as_deref().or(style.suffix_mp.as_deref()) {
                let span = format!("{}{suffix}", normals[i].2);
                rendered.push((normals[i].0.clone(), encap.clone(), wrap_encap(encap, span, style)));
            } else {
                let span = format!("{}{}{}", normals[i].2, style.delim_r, normals[j].2);
                rendered.push((normals[i].0.clone(), encap.clone(), wrap_encap(encap, span, style)));
            }
        } else if run_len > 3 {
            if let Some(suffix) = style.suffix_mp.as_deref() {
                let span = format!("{}{suffix}", normals[i].2);
                rendered.push((normals[i].0.clone(), encap.clone(), wrap_encap(encap, span, style)));
            } else {
                let span = format!("{}{}{}", normals[i].2, style.delim_r, normals[j].2);
                rendered.push((normals[i].0.clone(), encap.clone(), wrap_encap(encap, span, style)));
            }
        } else {
            let item = &normals[i];
            rendered.push((
                item.0.clone(),
                encap.clone(),
                wrap_encap(encap, item.2.clone(), style),
            ));
        }
        i = j + 1;
    }

    rendered.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)).then_with(|| a.2.cmp(&b.2)));
    rendered.dedup_by(|a, b| a.2 == b.2);
    rendered
        .into_iter()
        .map(|(_, _, text)| text)
        .collect::<Vec<_>>()
        .join(&style.delim_n)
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

fn group_heading(group: SortGroup, style: &IndexStyle) -> Option<String> {
    if style.headings_flag == 0 {
        return None;
    }
    let text = if style.headings_flag > 0 {
        match group {
            SortGroup::Symbol => style.symhead_positive.clone(),
            SortGroup::Number => style.numhead_positive.clone(),
            SortGroup::Letter(c) => c.to_uppercase().to_string(),
        }
    } else {
        match group {
            SortGroup::Symbol => style.symhead_negative.clone(),
            SortGroup::Number => style.numhead_negative.clone(),
            SortGroup::Letter(c) => c.to_lowercase().to_string(),
        }
    };
    (!text.is_empty()).then_some(text)
}

fn write_nodes(
    nodes: &mut [IndexNode],
    depth: usize,
    parent_had_pages: bool,
    style: &IndexStyle,
    out: &mut String,
) {
    let mut prev_group: Option<SortGroup> = None;
    for (idx, node) in nodes.iter_mut().enumerate() {
        if depth == 0 {
            let group = sort_group(&node.sort);
            let is_new_group = match prev_group {
                None => true,
                Some(prev) if prev != group => {
                    out.push_str(&style.group_skip);
                    true
                }
                Some(_) => false,
            };
            if is_new_group {
                if let Some(heading) = group_heading(group, style) {
                    out.push_str(&style.heading_prefix);
                    out.push_str(&heading);
                    out.push_str(&style.heading_suffix);
                }
            }
            prev_group = Some(group);
        }
        let item_prefix = match depth {
            0 => &style.item_0,
            1 => {
                if idx == 0 {
                    if parent_had_pages {
                        &style.item_01
                    } else {
                        &style.item_x1
                    }
                } else {
                    &style.item_1
                }
            }
            _ => {
                if idx == 0 {
                    if parent_had_pages {
                        &style.item_12
                    } else {
                        &style.item_x2
                    }
                } else {
                    &style.item_2
                }
            }
        };
        out.push_str(item_prefix);
        out.push_str(&node.actual);
        let has_pages = !node.pages.is_empty();
        if has_pages {
            let delim = match depth {
                0 => &style.delim_0,
                1 => &style.delim_1,
                _ => &style.delim_2,
            };
            out.push_str(delim);
            out.push_str(&format_pages(&mut node.pages, style));
            out.push_str(&style.delim_t);
        }
        if !node.children.is_empty() {
            write_nodes(&mut node.children, depth + 1, has_pages, style, out);
        }
    }
}

/// Builds a `makeindex`-compatible `.ind` document in-process from TeX `.idx`
/// output using the given `IndexStyle`. Returns `None` when the `.idx` contains
/// no matching index entries.
pub fn build_index_with_style(idx: &[u8], style: &IndexStyle) -> Option<String> {
    let text = String::from_utf8_lossy(idx);
    let mut roots: Vec<IndexNode> = Vec::new();
    let mut accepted = 0usize;
    for line in text.lines() {
        if line.trim().is_empty() {
            continue;
        }
        if let Some((levels, page)) = parse_index_entry(line, style) {
            insert_node(&mut roots, &levels, page);
            accepted += 1;
        }
    }
    if accepted == 0 {
        return None;
    }
    sort_nodes(&mut roots);
    let mut out = style.preamble.clone();
    write_nodes(&mut roots, 0, false, style, &mut out);
    out.push_str(&style.postamble);
    Some(out)
}

/// Builds a `makeindex`-compatible `.ind` document in-process from TeX `.idx`
/// output. Returns `None` when the `.idx` contains no standard `\indexentry`
/// lines (e.g. empty `.idx`, `splitindex`, or `xindy` raw output).
pub fn build_index(idx: &[u8]) -> Option<String> {
    build_index_with_style(idx, &IndexStyle::default())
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
    #[test]fn unserved_glossaries_are_named_in_one_warning(){
        assert_eq!(unserved_glossaries(Vec::new()),None);
        let warning=unserved_glossaries(vec!["main.nls".into(),"main.gls".into(),"main.nls".into()]).unwrap();
        assert!(warning.contains("(main.gls, main.nls)"),"{warning}");
        assert!(!warning.contains('\n'));
    }
    #[test]fn is_safe_style_name_rejects_traversal_flags_and_control_chars(){
        assert!(is_safe_style_name("my.ist"));
        assert!(is_safe_style_name("gind.ist"));
        assert!(is_safe_style_name("styles/my.ist"));
        assert!(is_safe_style_name("./my.ist"));
        assert!(!is_safe_style_name(""));
        assert!(!is_safe_style_name("."));
        assert!(!is_safe_style_name("-s"));
        assert!(!is_safe_style_name("../my.ist"));
        assert!(!is_safe_style_name("sub/../my.ist"));
        assert!(!is_safe_style_name("/etc/passwd"));
        assert!(!is_safe_style_name("my\nist"));
        assert!(!is_safe_style_name("my\0ist"));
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
    #[test]fn build_index_drops_redundant_inner_range_mentions_and_keeps_distinct_encaps(){
        let idx = concat!(
            "\\indexentry{alpha|(}{1}\n",
            "\\indexentry{alpha}{2}\n",
            "\\indexentry{alpha|)}{3}\n",
            "\\indexentry{beta|(}{1}\n",
            "\\indexentry{beta|textbf}{2}\n",
            "\\indexentry{beta|)}{3}\n",
        );
        let ind = build_index(idx.as_bytes()).unwrap();
        assert!(ind.contains("  \\item alpha, 1--3\n"), "{ind}");
        assert!(!ind.contains("1--3, 2"), "{ind}");
        assert!(ind.contains("  \\item beta, 1--3, \\textbf{2}\n"), "{ind}");
    }
    #[test]fn build_index_sorts_and_collapses_composite_page_numbers(){
        let idx = concat!(
            "\\indexentry{chap}{1-11}\n",
            "\\indexentry{chap}{1-2}\n",
            "\\indexentry{chap}{1-10}\n",
            "\\indexentry{chap}{1-1}\n",
            "\\indexentry{run}{1-12}\n",
            "\\indexentry{run}{1-10}\n",
            "\\indexentry{run}{1-11}\n",
            "\\indexentry{dotted}{2.10}\n",
            "\\indexentry{dotted}{2.2}\n",
            "\\indexentry{dotted}{2.1}\n",
        );
        let ind = build_index(idx.as_bytes()).unwrap();
        assert!(ind.contains("  \\item chap, 1-1, 1-2, 1-10, 1-11\n"), "{ind}");
        assert!(ind.contains("  \\item run, 1-10--1-12\n"), "{ind}");
        assert!(ind.contains("  \\item dotted, 2.1, 2.2, 2.10\n"), "{ind}");
    }
    #[test]fn parse_and_build_custom_styles_including_gind(){
        let my_ist = concat!(
            "% custom style\n",
            "headings_flag 1\n",
            "heading_prefix \"\\\\textbf{\"\n",
            "heading_suffix \"}\\\\nopagebreak\\n\"\n",
            "delim_0 \": \"\n",
        );
        let style = parse_index_style(my_ist).unwrap();
        let ind = build_index_with_style(b"\\indexentry{Euler}{1}\n", &style).unwrap();
        assert_eq!(
            ind,
            "\\begin{theindex}\n\\textbf{E}\\nopagebreak\n\n  \\item Euler: 1\n\n\\end{theindex}\n"
        );

        let gind_ist = concat!(
            "actual '='\n",
            "quote '!'\n",
            "level '>'\n",
            "preamble\n",
            "\"\\n \\\\begin{theindex} \\n \\\\makeatletter\\\\scan@allowedfalse\\n\"\n",
            "postamble\n",
            "\"\\n\\n \\\\end{theindex}\\n\"\n",
            "item_x1   \"\\\\efill \\n \\\\subitem \"\n",
            "item_x2   \"\\\\efill \\n \\\\subsubitem \"\n",
            "delim_0   \"\\\\pfill \"\n",
            "delim_1   \"\\\\pfill \"\n",
            "delim_2   \"\\\\pfill \"\n",
            "lethead_prefix   \"{\\\\bfseries\\\\hfil \"\n",
            "lethead_suffix   \"\\\\hfil}\\\\nopagebreak\\n\"\n",
            "lethead_flag       1\n",
            "heading_prefix   \"{\\\\bfseries\\\\hfil \"\n",
            "heading_suffix   \"\\\\hfil}\\\\nopagebreak\\n\"\n",
            "headings_flag       1\n",
        );
        let gind = parse_index_style(gind_ist).unwrap();
        let idx = concat!(
            "\\indexentry{foo=\\verb!*+\\foo+|hdclindex{2}{usage}}{1}\n",
            "\\indexentry{bar=\\!bar}{2}\n",
        );
        let gind_ind = build_index_with_style(idx.as_bytes(), &gind).unwrap();
        assert!(
            gind_ind.contains("{\\bfseries\\hfil F\\hfil}\\nopagebreak\n\n  \\item \\verb*+\\foo+\\pfill \\hdclindex{2}{usage}{1}"),
            "{gind_ind}"
        );
        assert!(gind_ind.contains("  \\item \\!bar\\pfill 2"), "{gind_ind}");

        assert!(parse_index_style("unknown_directive \"x\"\n").is_err());
        assert!(parse_index_style("delim_0 123\n").is_err());
    }
    #[test]fn index_requests_from_log_handles_imakeidx_runsystem_xindy_and_ltxdoc(){
        let line79 = "(imakeidx)                `makeindex -s styles/custom-index-style-very-long.ist";
        assert_eq!(line79.len(), 79);
        let run79 = "runsystem(makeindex -s styles/other-very-long-style-name-for-wrapping.ist main.";
        assert_eq!(run79.len(), 79);
        let log = format!(
            "Package imakeidx Warning: Remember to run (pdf)latex again after calling\n{line79}\n names.idx'\n(imakeidx)                on input line 20.\n{run79}\nidx)...disabled (restricted).\n"
        );
        let reqs = index_requests_from_log(log.as_bytes(), "main");
        assert_eq!(
            reqs.get("names"),
            Some(&IndexJobRequest {
                style: Some("styles/custom-index-style-very-long.ist".to_string()),
                unsupported_reason: None,
            })
        );
        assert_eq!(
            reqs.get("main"),
            Some(&IndexJobRequest {
                style: Some("styles/other-very-long-style-name-for-wrapping.ist".to_string()),
                unsupported_reason: None,
            })
        );

        let xindy_log = b"runsystem(xindy -L german -C utf8 main.idx)...disabled.\n";
        let xindy_reqs = index_requests_from_log(xindy_log, "main");
        assert!(xindy_reqs["main"].unsupported_reason.is_some());

        let bad_flag_log = b"runsystem(makeindex -g -s ../bad.ist main.idx)...disabled.\n";
        let bad_reqs = index_requests_from_log(bad_flag_log, "main");
        assert!(bad_reqs["main"].unsupported_reason.is_some());

        for doc_log in [
            "Document Class: ltxdoc 2024/01/01 Standard LaTeX doc class\n",
            "Document Class: l3doc 2024/01/01 L3 documentation class\n",
        ] {
            let ltxdoc_reqs = index_requests_from_log(doc_log.as_bytes(), "pkg");
            assert_eq!(
                ltxdoc_reqs.get("pkg"),
                Some(&IndexJobRequest {
                    style: Some("gind.ist".to_string()),
                    unsupported_reason: None,
                }),
                "{doc_log}"
            );
        }

        // Explicit makeindex request without -s must not be overridden with gind.ist
        let explicit_log =
            b"Document Class: ltxdoc 2024/01/01\nrunsystem(makeindex pkg.idx)...executed.\n";
        let explicit_reqs = index_requests_from_log(explicit_log, "pkg");
        assert_eq!(
            explicit_reqs.get("pkg"),
            Some(&IndexJobRequest {
                style: None,
                unsupported_reason: None,
            })
        );

        // Ordinary documents mentioning doc.sty / *doc.sty / Package: doc must not trigger gind.ist
        for benign_log in [
            "Document Class: article\n(./thesisdoc.sty\nPackage: thesisdoc 2024/01/01)\n",
            "Document Class: article\n(/usr/share/texlive/texmf-dist/tex/latex/hypdoc/hypdoc.sty\nPackage: doc 2023/06/17 v3.0l)\n",
            "Document Class: article\n(./sub/doc.sty)\n",
            "Document Class: article\nsee (doc.sty for details\n",
        ] {
            let benign_reqs = index_requests_from_log(benign_log.as_bytes(), "main");
            assert!(
                !benign_reqs.contains_key("main"),
                "unexpected gind.ist for log: {benign_log}"
            );
        }
    }
    #[test]fn a_wrapped_package_error_keeps_its_whole_reason(){
        assert_eq!(message_continuation(b"\n(fontspec)                      LuaTeX.\n(fontspec)                      \n(fontspec)                      You must change\n")," LuaTeX.");
        assert_eq!(message_continuation(b"\n\nSee the LaTeX manual\n"),"");
        assert_eq!(message_continuation(b"\n(/tmp/a.tex)  (b.tex\n"),"");
    }
    #[test]fn unicode_warnings_remain_json_strings(){let message="가".repeat(1400);let result=excerpt(message.as_bytes());assert!(result.len()<=4096);assert!(result.ends_with("[truncated; see driver.log]"));assert!(result.starts_with("가가"));assert_eq!(excerpt(b"invalid \xff diagnostic"),"invalid \u{FFFD} diagnostic");}
}
