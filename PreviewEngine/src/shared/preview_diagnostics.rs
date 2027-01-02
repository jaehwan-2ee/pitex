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

fn sanitize_aux_token(raw: &str, strip_leading_dot: bool) -> Option<String> {
    if raw.contains('/')
        || raw.contains('\\')
        || raw.contains("..")
        || raw.contains('\0')
        || raw.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return None;
    }
    let cleaned = if strip_leading_dot {
        raw.strip_prefix('.').unwrap_or(raw)
    } else {
        raw
    };
    if cleaned.is_empty() || cleaned == "." {
        return None;
    }
    Some(cleaned.to_string())
}

/// Parses `\@newglossary{<type>}{<log>}{<out>}{<in>}` entries from `.aux` bytes
/// and returns deduplicated `(in_ext, out_ext)` pairs.
pub fn glossary_pairs_from_aux(aux: &[u8]) -> Vec<(String, String)> {
    let text = String::from_utf8_lossy(aux);
    let mut pairs: Vec<(String, String)> = Vec::new();
    for line in text.lines() {
        let Some(rest) = line.trim_start().strip_prefix("\\@newglossary") else {
            continue;
        };
        let Some((_, rest)) = scan_arg(rest.trim_start(), '{', '}', '\\') else {
            continue;
        };
        let Some((_, rest)) = scan_arg(rest.trim_start(), '{', '}', '\\') else {
            continue;
        };
        let Some((out_raw, rest)) = scan_arg(rest.trim_start(), '{', '}', '\\') else {
            continue;
        };
        let Some((in_raw, _)) = scan_arg(rest.trim_start(), '{', '}', '\\') else {
            continue;
        };
        let Some(in_ext) = sanitize_aux_token(in_raw, true) else {
            continue;
        };
        let Some(out_ext) = sanitize_aux_token(out_raw, true) else {
            continue;
        };
        let pair = (in_ext, out_ext);
        if !pairs.contains(&pair) {
            pairs.push(pair);
        }
    }
    pairs
}

/// Parses `\glsxtr@resource{<opts>}{<basename>}` entries from `.aux` bytes
/// and returns deduplicated `<basename>.glstex` filenames sanitized against path traversal.
pub fn glsxtr_resources_from_aux(aux: &[u8]) -> Vec<String> {
    let text = String::from_utf8_lossy(aux);
    let mut files: Vec<String> = Vec::new();
    for line in text.lines() {
        let Some(rest) = line.trim_start().strip_prefix("\\glsxtr@resource") else {
            continue;
        };
        let Some((_, rest)) = scan_arg(rest.trim_start(), '{', '}', '\\') else {
            continue;
        };
        let Some((base_raw, _)) = scan_arg(rest.trim_start(), '{', '}', '\\') else {
            continue;
        };
        let trimmed = base_raw.trim();
        let base = trimmed.strip_suffix(".glstex").unwrap_or(trimmed);
        let Some(clean) = sanitize_aux_token(base, false) else {
            continue;
        };
        let file = format!("{clean}.glstex");
        if !files.contains(&file) {
            files.push(file);
        }
    }
    files
}

fn strip_tex_comments(tex: &str) -> String {
    let mut out = String::with_capacity(tex.len());
    for line in tex.lines() {
        let mut escaped = false;
        let mut cut = line.len();
        for (idx, c) in line.char_indices() {
            if c == '\\' {
                escaped = !escaped;
            } else if c == '%' && !escaped {
                cut = idx;
                break;
            } else {
                escaped = false;
            }
        }
        out.push_str(&line[..cut]);
        out.push('\n');
    }
    out
}

/// Parses CTAN `index` package `\newindex` / `\renewindex` declarations from TeX source
/// (ignoring `%` comments) and returns deduplicated `(raw_ext, out_ext)` pairs.
/// Matches `\newindex[opt]{tag}{raw_ext}{out_ext}{title}` (4 braced args, so `splitidx`'s
/// 1-arg `\newindex[title]{tag}` is ignored). Skips `raw_ext == "idx"` and `raw_ext == out_ext`.
pub fn custom_index_pairs_from_tex(tex: &str) -> Vec<(String, String)> {
    let stripped = strip_tex_comments(tex);
    let mut pairs: Vec<(String, String)> = Vec::new();
    let mut cursor = stripped.as_str();
    while let Some(pos) = cursor.find('\\') {
        let tail = &cursor[pos..];
        if tail.starts_with("\\\\") {
            cursor = &tail[2..];
            continue;
        }
        let Some(after_cmd) = tail
            .strip_prefix("\\newindex")
            .or_else(|| tail.strip_prefix("\\renewindex"))
        else {
            cursor = &tail[1..];
            continue;
        };
        if after_cmd
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic())
        {
            cursor = after_cmd;
            continue;
        }
        let mut rest = after_cmd.trim_start();
        if rest.starts_with('[') {
            let Some((_, after_opt)) = scan_arg(rest, '[', ']', '\\') else {
                cursor = after_cmd;
                continue;
            };
            rest = after_opt.trim_start();
        }
        let Some((_, r)) = scan_arg(rest, '{', '}', '\\') else {
            cursor = after_cmd;
            continue;
        };
        let Some((raw_ext_raw, r)) = scan_arg(r.trim_start(), '{', '}', '\\') else {
            cursor = after_cmd;
            continue;
        };
        let Some((out_ext_raw, r)) = scan_arg(r.trim_start(), '{', '}', '\\') else {
            cursor = after_cmd;
            continue;
        };
        let Some((_, after_all)) = scan_arg(r.trim_start(), '{', '}', '\\') else {
            cursor = after_cmd;
            continue;
        };
        if let (Some(raw_ext), Some(out_ext)) = (
            sanitize_aux_token(raw_ext_raw.trim(), true),
            sanitize_aux_token(out_ext_raw.trim(), true),
        ) {
            if raw_ext != "idx" && raw_ext != out_ext {
                let pair = (raw_ext, out_ext);
                if !pairs.contains(&pair) {
                    pairs.push(pair);
                }
            }
        }
        cursor = after_all;
    }
    pairs
}

/// Scans `.idx` lines for `\indexentry[<tag>]{...}` and returns deduplicated
/// non-empty, path-safe `<tag>` names.
pub fn splitidx_tags(idx: &[u8]) -> Vec<String> {
    let text = String::from_utf8_lossy(idx);
    let mut tags: Vec<String> = Vec::new();
    for line in text.lines() {
        let Some(rest) = line.trim_start().strip_prefix("\\indexentry[") else {
            continue;
        };
        let Some((tag_raw, after)) = rest.split_once(']') else {
            continue;
        };
        if !after.trim_start().starts_with('{') {
            continue;
        }
        let Some(tag) = sanitize_aux_token(tag_raw, false) else {
            continue;
        };
        if !tags.contains(&tag) {
            tags.push(tag);
        }
    }
    tags
}

/// Warning emitted when a document requests LuaLaTeX and the embedded preview
/// falls back to XeLaTeX.
pub fn lualatex_fallback_warning() -> String {
    "This document requests LuaLaTeX; embedded preview is running XeLaTeX instead, so LuaTeX-specific code may differ from a full build".to_string()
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
    pub page_precedence: [u8; 5],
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
            page_precedence: *b"rnaRA",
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
            "page_precedence" => {
                let s = parser.read_string_literal(key)?;
                style.page_precedence = parse_page_precedence(&s)?;
            }
            "indent_space" | "setpage_prefix" | "setpage_suffix" => {
                let _ = parser.read_string_literal(key)?;
            }
            _ => return Err(format!("unknown index style directive `{key}`")),
        }
    }
    Ok(style)
}

fn parse_page_precedence(raw: &str) -> Result<[u8; 5], String> {
    let bytes = raw.as_bytes();
    if bytes.len() != 5 {
        return Err(format!(
            "invalid `page_precedence` value `{raw}`: expected a 5-character permutation of `rnaRA`"
        ));
    }
    let mut seen = [false; 5];
    for &b in bytes {
        let idx = match b {
            b'r' => 0,
            b'n' => 1,
            b'a' => 2,
            b'R' => 3,
            b'A' => 4,
            _ => {
                return Err(format!(
                    "invalid `page_precedence` value `{raw}`: expected a 5-character permutation of `rnaRA`"
                ));
            }
        };
        if seen[idx] {
            return Err(format!(
                "invalid `page_precedence` value `{raw}`: duplicate page class `{}`",
                b as char
            ));
        }
        seen[idx] = true;
    }
    Ok([bytes[0], bytes[1], bytes[2], bytes[3], bytes[4]])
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
    pub disable_implicit_ranges: bool,
    pub compress_blanks: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct IndexBuildOptions {
    pub disable_implicit_ranges: bool,
    pub compress_blanks: bool,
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
    entry.disable_implicit_ranges |= req.disable_implicit_ranges;
    entry.compress_blanks |= req.compress_blanks;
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
                    for flag in flags.chars() {
                        match flag {
                            'c' => req.compress_blanks = true,
                            'r' => req.disable_implicit_ranges = true,
                            _ => {}
                        }
                    }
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
                    ..Default::default()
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
                ..Default::default()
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
    key: PageKey,
    encap: String,
    range: RangeKind,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PageClass {
    LowerRoman,
    Arabic,
    LowerAlpha,
    UpperRoman,
    UpperAlpha,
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
struct RankedPageAtom {
    rank: u8,
    atom: PageAtom,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct PageKey(Vec<RankedPageAtom>);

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

fn compress_ascii_blanks(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_blank = false;
    for c in input.trim_matches(|c: char| c == ' ' || c == '\t').chars() {
        if c == ' ' || c == '\t' {
            if !in_blank {
                out.push(' ');
                in_blank = true;
            }
        } else {
            out.push(c);
            in_blank = false;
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

fn parse_index_entry(
    line: &str,
    style: &IndexStyle,
    opts: IndexBuildOptions,
    prev_types: &mut Vec<Option<PageClass>>,
) -> Option<(Vec<IndexLevel>, PageRef)> {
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
        let sort_unescaped = unescape_index_text(sort_raw, style.quote, style.escape);
        let actual_unescaped = unescape_index_text(actual_raw, style.quote, style.escape);
        let (sort, actual) = if opts.compress_blanks {
            (
                compress_ascii_blanks(&sort_unescaped),
                compress_ascii_blanks(&actual_unescaped),
            )
        } else {
            (sort_unescaped, actual_unescaped)
        };
        if actual.trim().is_empty() {
            return None;
        }
        levels.push(IndexLevel { sort, actual });
    }
    let page_key = page_key(&page, style, prev_types);
    Some((
        levels,
        PageRef {
            raw: page,
            key: page_key,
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
    if !sort.is_empty() && sort.bytes().all(|b| b.is_ascii_digit()) {
        return SortGroup::Number;
    }
    match sort.chars().next() {
        Some(c) if c.is_alphabetic() => {
            SortGroup::Letter(c.to_uppercase().next().unwrap_or(c))
        }
        _ => SortGroup::Symbol,
    }
}

fn cmp_sort_keys(a: &str, b: &str) -> std::cmp::Ordering {
    let ga = sort_group(a);
    let gb = sort_group(b);
    let class_ord = match (ga, gb) {
        (SortGroup::Symbol, SortGroup::Symbol) => a
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_digit)
            .cmp(&b.as_bytes().first().is_some_and(u8::is_ascii_digit)),
        (SortGroup::Symbol, _) => std::cmp::Ordering::Less,
        (_, SortGroup::Symbol) => std::cmp::Ordering::Greater,
        (SortGroup::Number, SortGroup::Number) => {
            a.parse::<u128>().ok().cmp(&b.parse::<u128>().ok())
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

fn single_roman_value(b: u8) -> u32 {
    match b.to_ascii_lowercase() {
        b'i' => 1,
        b'v' => 5,
        b'x' => 10,
        b'l' => 50,
        b'c' => 100,
        b'd' => 500,
        b'm' => 1000,
        _ => unreachable!(),
    }
}

fn page_atom_class(atom: &PageAtom) -> Option<PageClass> {
    match atom {
        PageAtom::LowerRoman(_) => Some(PageClass::LowerRoman),
        PageAtom::Arabic(_) => Some(PageClass::Arabic),
        PageAtom::LowerAlpha(_) => Some(PageClass::LowerAlpha),
        PageAtom::UpperRoman(_) => Some(PageClass::UpperRoman),
        PageAtom::UpperAlpha(_) => Some(PageClass::UpperAlpha),
        PageAtom::Other(_) => None,
    }
}

fn set_prev_type(prev_types: &mut Vec<Option<PageClass>>, idx: usize, atom: &PageAtom) {
    if let Some(class) = page_atom_class(atom) {
        if prev_types.len() <= idx {
            prev_types.resize(idx + 1, None);
        }
        prev_types[idx] = Some(class);
    }
}

fn parse_page_atom(raw: &str, prev: Option<PageClass>) -> PageAtom {
    if !raw.is_empty() && raw.bytes().all(|b| b.is_ascii_digit()) {
        if let Ok(n) = raw.parse::<u32>() {
            return PageAtom::Arabic(n);
        }
    }
    if raw.len() == 1 {
        let b = raw.as_bytes()[0];
        if b.is_ascii_lowercase() {
            return match b {
                b'i' | b'v' | b'x' => {
                    if prev == Some(PageClass::LowerAlpha) {
                        PageAtom::LowerAlpha((b - b'a') as u32)
                    } else {
                        PageAtom::LowerRoman(single_roman_value(b))
                    }
                }
                b'l' | b'c' | b'd' | b'm' => {
                    if prev == Some(PageClass::LowerRoman) {
                        PageAtom::LowerRoman(single_roman_value(b))
                    } else {
                        PageAtom::LowerAlpha((b - b'a') as u32)
                    }
                }
                _ => PageAtom::LowerAlpha((b - b'a') as u32),
            };
        }
        if b.is_ascii_uppercase() {
            return match b {
                b'I' | b'V' | b'X' => {
                    if prev == Some(PageClass::UpperAlpha) {
                        PageAtom::UpperAlpha((b - b'A') as u32)
                    } else {
                        PageAtom::UpperRoman(single_roman_value(b))
                    }
                }
                b'L' | b'C' | b'D' | b'M' => {
                    if prev == Some(PageClass::UpperRoman) {
                        PageAtom::UpperRoman(single_roman_value(b))
                    } else {
                        PageAtom::UpperAlpha((b - b'A') as u32)
                    }
                }
                _ => PageAtom::UpperAlpha((b - b'A') as u32),
            };
        }
    }
    if raw.len() > 1 {
        if let Some(n) = parse_roman(raw, false) {
            return PageAtom::LowerRoman(n);
        }
        if let Some(n) = parse_roman(raw, true) {
            return PageAtom::UpperRoman(n);
        }
    }
    PageAtom::Other(raw.to_string())
}

fn rank_page_atom(atom: PageAtom, precedence: &[u8; 5]) -> RankedPageAtom {
    let code = match &atom {
        PageAtom::LowerRoman(_) => Some(b'r'),
        PageAtom::Arabic(_) => Some(b'n'),
        PageAtom::LowerAlpha(_) => Some(b'a'),
        PageAtom::UpperRoman(_) => Some(b'R'),
        PageAtom::UpperAlpha(_) => Some(b'A'),
        PageAtom::Other(_) => None,
    };
    let rank = code
        .and_then(|c| precedence.iter().position(|&b| b == c))
        .map(|i| i as u8)
        .unwrap_or(5);
    RankedPageAtom { rank, atom }
}

fn page_key(raw: &str, style: &IndexStyle, prev_types: &mut Vec<Option<PageClass>>) -> PageKey {
    if !style.page_compositor.is_empty() && raw.contains(&style.page_compositor) {
        let parts: Vec<&str> = raw.split(&style.page_compositor).collect();
        if parts.len() > 1 && parts.iter().all(|p| !p.is_empty()) {
            let ranked = parts
                .into_iter()
                .enumerate()
                .map(|(idx, part)| {
                    let prev = prev_types.get(idx).copied().flatten();
                    let atom = parse_page_atom(part, prev);
                    set_prev_type(prev_types, idx, &atom);
                    rank_page_atom(atom, &style.page_precedence)
                })
                .collect();
            return PageKey(ranked);
        }
    }
    if raw.contains('.') {
        let parts: Vec<&str> = raw.split('.').collect();
        if parts.len() > 1 && parts.iter().all(|p| !p.is_empty()) {
            let atoms: Vec<PageAtom> = parts
                .into_iter()
                .enumerate()
                .map(|(idx, part)| {
                    let prev = prev_types.get(idx).copied().flatten();
                    parse_page_atom(part, prev)
                })
                .collect();
            if atoms.iter().all(|a| !matches!(a, PageAtom::Other(_))) {
                for (idx, atom) in atoms.iter().enumerate() {
                    set_prev_type(prev_types, idx, atom);
                }
                return PageKey(
                    atoms
                        .into_iter()
                        .map(|atom| rank_page_atom(atom, &style.page_precedence))
                        .collect(),
                );
            }
        }
    }
    let prev = prev_types.first().copied().flatten();
    let atom = parse_page_atom(raw, prev);
    set_prev_type(prev_types, 0, &atom);
    PageKey(vec![rank_page_atom(atom, &style.page_precedence)])
}

fn atom_distance(start: &PageAtom, end: &PageAtom) -> Option<u32> {
    match (start, end) {
        (PageAtom::LowerRoman(a), PageAtom::LowerRoman(b))
        | (PageAtom::Arabic(a), PageAtom::Arabic(b))
        | (PageAtom::LowerAlpha(a), PageAtom::LowerAlpha(b))
        | (PageAtom::UpperRoman(a), PageAtom::UpperRoman(b))
        | (PageAtom::UpperAlpha(a), PageAtom::UpperAlpha(b)) => b.checked_sub(*a),
        _ => None,
    }
}

fn page_distance(start: &PageKey, end: &PageKey) -> Option<u32> {
    if start.0.len() != end.0.len() || start.0.is_empty() {
        return None;
    }
    let last = start.0.len() - 1;
    if start.0[..last] != end.0[..last] {
        return None;
    }
    atom_distance(&start.0[last].atom, &end.0[last].atom)
}

fn is_next_page(prev: &PageKey, next: &PageKey) -> bool {
    page_distance(prev, next) == Some(1)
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

struct PageSpan {
    start_key: PageKey,
    start_raw: String,
    end_key: PageKey,
    end_raw: String,
    encap: String,
    explicit: bool,
}

fn format_pages(pages: &mut [PageRef], style: &IndexStyle, opts: IndexBuildOptions) -> String {
    pages.sort_by(|a, b| {
        a.key
            .cmp(&b.key)
            .then_with(|| a.encap.cmp(&b.encap))
            .then_with(|| a.range.cmp(&b.range))
    });
    let mut open_ranges: Vec<(String, PageKey, String)> = Vec::new();
    let mut spans: Vec<PageSpan> = Vec::new();

    for page in pages.iter() {
        let key = page.key.clone();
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
                    spans.push(PageSpan {
                        start_key,
                        start_raw,
                        end_key: key,
                        end_raw: page.raw.clone(),
                        encap,
                        explicit: true,
                    });
                } else {
                    spans.push(PageSpan {
                        start_key: key.clone(),
                        start_raw: page.raw.clone(),
                        end_key: key,
                        end_raw: page.raw.clone(),
                        encap: page.encap.clone(),
                        explicit: false,
                    });
                }
            }
            RangeKind::None => {
                spans.push(PageSpan {
                    start_key: key.clone(),
                    start_raw: page.raw.clone(),
                    end_key: key,
                    end_raw: page.raw.clone(),
                    encap: page.encap.clone(),
                    explicit: false,
                });
            }
        }
    }
    for (encap, key, raw) in open_ranges {
        spans.push(PageSpan {
            start_key: key.clone(),
            start_raw: raw.clone(),
            end_key: key,
            end_raw: raw,
            encap,
            explicit: false,
        });
    }

    spans.sort_by(|a, b| {
        a.encap
            .cmp(&b.encap)
            .then_with(|| a.start_key.cmp(&b.start_key))
            .then_with(|| b.explicit.cmp(&a.explicit))
            .then_with(|| a.end_key.cmp(&b.end_key))
            .then_with(|| a.start_raw.cmp(&b.start_raw))
            .then_with(|| a.end_raw.cmp(&b.end_raw))
    });

    let mut merged: Vec<PageSpan> = Vec::with_capacity(spans.len());
    for span in spans {
        if let Some(last) = merged.last_mut().filter(|last| last.encap == span.encap) {
            let overlaps = span.start_key <= last.end_key;
            let adjacent =
                !opts.disable_implicit_ranges && is_next_page(&last.end_key, &span.start_key);
            if overlaps || adjacent {
                if span.end_key > last.end_key {
                    last.end_key = span.end_key;
                    last.end_raw = span.end_raw;
                }
                last.explicit |= span.explicit;
                continue;
            }
        }
        merged.push(span);
    }

    let mut rendered: Vec<(PageKey, PageKey, String, String)> = Vec::new();
    for span in merged {
        let span_len =
            page_distance(&span.start_key, &span.end_key).and_then(|d| d.checked_add(1));
        if span.start_raw == span.end_raw || span_len == Some(1) {
            let text = wrap_encap(&span.encap, span.start_raw, style);
            rendered.push((span.start_key.clone(), span.start_key, span.encap, text));
        } else if span_len == Some(2) {
            if let Some(suffix) = style.suffix_2p.as_deref() {
                let text = wrap_encap(&span.encap, format!("{}{suffix}", span.start_raw), style);
                rendered.push((span.start_key, span.end_key, span.encap, text));
            } else if span.explicit {
                let text = wrap_encap(
                    &span.encap,
                    format!("{}{}{}", span.start_raw, style.delim_r, span.end_raw),
                    style,
                );
                rendered.push((span.start_key, span.end_key, span.encap, text));
            } else {
                let first = wrap_encap(&span.encap, span.start_raw, style);
                let second = wrap_encap(&span.encap, span.end_raw, style);
                rendered.push((
                    span.start_key.clone(),
                    span.start_key,
                    span.encap.clone(),
                    first,
                ));
                rendered.push((span.end_key.clone(), span.end_key, span.encap, second));
            }
        } else if span_len == Some(3) {
            let body = if let Some(suffix) =
                style.suffix_3p.as_deref().or(style.suffix_mp.as_deref())
            {
                format!("{}{suffix}", span.start_raw)
            } else {
                format!("{}{}{}", span.start_raw, style.delim_r, span.end_raw)
            };
            let text = wrap_encap(&span.encap, body, style);
            rendered.push((span.start_key, span.end_key, span.encap, text));
        } else {
            let body = if span_len.is_some() {
                if let Some(suffix) = style.suffix_mp.as_deref() {
                    format!("{}{suffix}", span.start_raw)
                } else {
                    format!("{}{}{}", span.start_raw, style.delim_r, span.end_raw)
                }
            } else {
                format!("{}{}{}", span.start_raw, style.delim_r, span.end_raw)
            };
            let text = wrap_encap(&span.encap, body, style);
            rendered.push((span.start_key, span.end_key, span.encap, text));
        }
    }

    rendered.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| a.2.cmp(&b.2))
            .then_with(|| a.3.cmp(&b.3))
    });
    rendered.dedup_by(|a, b| a.3 == b.3);
    rendered
        .into_iter()
        .map(|(_, _, _, text)| text)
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
    opts: IndexBuildOptions,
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
            out.push_str(&format_pages(&mut node.pages, style, opts));
            out.push_str(&style.delim_t);
        }
        if !node.children.is_empty() {
            write_nodes(&mut node.children, depth + 1, has_pages, style, opts, out);
        }
    }
}

/// Returns whether `bytes` contains at least one standard MakeIndex `\indexentry` line.
pub fn has_makeindex_entries(bytes: &[u8]) -> bool {
    let text = String::from_utf8_lossy(bytes);
    let style = IndexStyle::default();
    let opts = IndexBuildOptions::default();
    let mut prev_types = Vec::new();
    text.lines().any(|line| {
        !line.trim().is_empty() && parse_index_entry(line, &style, opts, &mut prev_types).is_some()
    })
}

/// Builds a `makeindex`-compatible `.ind` document in-process from TeX `.idx`
/// output using the given `IndexStyle` and `IndexBuildOptions`. Returns `None`
/// when the `.idx` contains no matching index entries.
pub fn build_index_with_options(
    idx: &[u8],
    style: &IndexStyle,
    opts: IndexBuildOptions,
) -> Option<String> {
    let text = String::from_utf8_lossy(idx);
    let mut roots: Vec<IndexNode> = Vec::new();
    let mut prev_types: Vec<Option<PageClass>> = Vec::new();
    let mut accepted = 0usize;
    for line in text.lines() {
        if line.trim().is_empty() {
            continue;
        }
        if let Some((levels, page)) = parse_index_entry(line, style, opts, &mut prev_types) {
            insert_node(&mut roots, &levels, page);
            accepted += 1;
        }
    }
    if accepted == 0 {
        return None;
    }
    sort_nodes(&mut roots);
    let mut out = style.preamble.clone();
    write_nodes(&mut roots, 0, false, style, opts, &mut out);
    out.push_str(&style.postamble);
    Some(out)
}

/// Builds a `makeindex`-compatible `.ind` document in-process from TeX `.idx`
/// output using the given `IndexStyle`. Returns `None` when the `.idx` contains
/// no matching index entries.
pub fn build_index_with_style(idx: &[u8], style: &IndexStyle) -> Option<String> {
    build_index_with_options(idx, style, IndexBuildOptions::default())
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
                ..Default::default()
            })
        );
        assert_eq!(
            reqs.get("main"),
            Some(&IndexJobRequest {
                style: Some("styles/other-very-long-style-name-for-wrapping.ist".to_string()),
                unsupported_reason: None,
                ..Default::default()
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
                    ..Default::default()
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
                ..Default::default()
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
    #[test]fn r24p02_makeindex_r_and_c_flags_parsed_and_applied(){
        let log = b"runsystem(makeindex -rc -s my.ist main.idx)...disabled.\n\
                    Package imakeidx Warning: Remember to run (pdf)latex again after calling\n\
                    (imakeidx)                `makeindex -q -c names.idx'\n";
        let reqs = index_requests_from_log(log, "main");
        assert_eq!(
            reqs.get("main"),
            Some(&IndexJobRequest {
                style: Some("my.ist".to_string()),
                unsupported_reason: None,
                disable_implicit_ranges: true,
                compress_blanks: true,
            })
        );
        assert_eq!(
            reqs.get("names"),
            Some(&IndexJobRequest {
                style: None,
                unsupported_reason: None,
                disable_implicit_ranges: false,
                compress_blanks: true,
            })
        );

        let idx_r = b"\\indexentry{alpha}{1}\n\\indexentry{alpha}{2}\n\\indexentry{alpha}{3}\n\
                      \\indexentry{beta|(}{1}\n\\indexentry{beta|)}{4}\n\
                      \\indexentry{beta}{2}\n\
                      \\indexentry{gamma}{1}\n\\indexentry{gamma|(}{2}\n\\indexentry{gamma|)}{4}\n";
        let ind_r = build_index_with_options(
            idx_r,
            &IndexStyle::default(),
            IndexBuildOptions {
                disable_implicit_ranges: true,
                compress_blanks: false,
            },
        )
        .unwrap();
        assert!(ind_r.contains("  \\item alpha, 1, 2, 3\n"), "{ind_r}");
        assert!(ind_r.contains("  \\item beta, 1--4\n"), "{ind_r}");
        assert!(ind_r.contains("  \\item gamma, 1, 2--4\n"), "{ind_r}");

        let idx_c = b"\\indexentry{foo  bar}{1}\n\\indexentry{foo bar}{2}\n\
                      \\indexentry{  lead\t\tspace  }{3}\n\\indexentry{lead space}{4}\n";
        let ind_no_c = build_index(idx_c).unwrap();
        assert!(ind_no_c.contains("  \\item foo  bar, 1\n  \\item foo bar, 2\n"), "{ind_no_c}");
        let ind_c = build_index_with_options(
            idx_c,
            &IndexStyle::default(),
            IndexBuildOptions {
                disable_implicit_ranges: false,
                compress_blanks: true,
            },
        )
        .unwrap();
        assert!(ind_c.contains("  \\item foo bar, 1, 2\n"), "{ind_c}");
        assert!(ind_c.contains("  \\item lead space, 3, 4\n"), "{ind_c}");
    }
    #[test]fn r24p02_page_precedence_orders_simple_and_composite_pages(){
        let style = parse_index_style("page_precedence \"anrRA\"\n").unwrap();
        assert_eq!(style.page_precedence, *b"anrRA");
        let idx = b"\\indexentry{alpha}{i}\n\\indexentry{alpha}{1}\n\\indexentry{alpha}{b}\n\
                    \\indexentry{alpha}{I}\n\\indexentry{alpha}{B}\n\
                    \\indexentry{comp}{1-ii}\n\\indexentry{comp}{1-1}\n\\indexentry{comp}{1-b}\n\
                    \\indexentry{comp}{ii-1}\n\\indexentry{comp}{b-1}\n";
        let ind = build_index_with_style(idx, &style).unwrap();
        assert!(ind.contains("  \\item alpha, b, 1, i, I, B\n"), "{ind}");
        assert!(ind.contains("  \\item comp, b-1, 1-b, 1-1, 1-ii, ii-1\n"), "{ind}");

        assert!(parse_index_style("page_precedence \"rna\"\n").is_err());
        assert!(parse_index_style("page_precedence \"rrnRA\"\n").is_err());
        assert!(parse_index_style("page_precedence \"rnaRX\"\n").is_err());
    }
    #[test]fn r24p02_merges_adjacent_and_overlapping_ranges_and_applies_suffixes(){
        let idx = concat!(
            "\\indexentry{before}{1}\n\\indexentry{before|(}{2}\n\\indexentry{before|)}{4}\n",
            "\\indexentry{after|(}{1}\n\\indexentry{after|)}{2}\n\\indexentry{after}{3}\n",
            "\\indexentry{overlap|(}{1}\n\\indexentry{overlap|)}{3}\n\\indexentry{overlap|(}{2}\n\\indexentry{overlap|)}{4}\n",
            "\\indexentry{diffencap}{1}\n\\indexentry{diffencap|(textbf}{2}\n\\indexentry{diffencap|)}{4}\n",
            "\\indexentry{sameencap|textbf}{1}\n\\indexentry{sameencap|(textbf}{2}\n\\indexentry{sameencap|)}{4}\n",
        );
        let ind = build_index(idx.as_bytes()).unwrap();
        assert!(ind.contains("  \\item after, 1--3\n"), "{ind}");
        assert!(ind.contains("  \\item before, 1--4\n"), "{ind}");
        assert!(ind.contains("  \\item diffencap, 1, \\textbf{2--4}\n"), "{ind}");
        assert!(ind.contains("  \\item overlap, 1--4\n"), "{ind}");
        assert!(ind.contains("  \\item sameencap, \\textbf{1--4}\n"), "{ind}");

        let sfx = parse_index_style("suffix_2p \"f.\"\nsuffix_3p \"t.\"\nsuffix_mp \"m.\"\n").unwrap();
        let idx_sfx = concat!(
            "\\indexentry{exp2|(}{1}\n\\indexentry{exp2|)}{2}\n",
            "\\indexentry{norm2}{1}\n\\indexentry{norm2}{2}\n",
            "\\indexentry{exp3|(}{1}\n\\indexentry{exp3|)}{3}\n",
            "\\indexentry{exp4|(}{1}\n\\indexentry{exp4|)}{4}\n",
            "\\indexentry{adj3|(}{1}\n\\indexentry{adj3|)}{2}\n\\indexentry{adj3}{3}\n",
        );
        let ind_sfx = build_index_with_style(idx_sfx.as_bytes(), &sfx).unwrap();
        assert!(ind_sfx.contains("  \\item adj3, 1t.\n"), "{ind_sfx}");
        assert!(ind_sfx.contains("  \\item exp2, 1f.\n"), "{ind_sfx}");
        assert!(ind_sfx.contains("  \\item exp3, 1t.\n"), "{ind_sfx}");
        assert!(ind_sfx.contains("  \\item exp4, 1m.\n"), "{ind_sfx}");
        assert!(ind_sfx.contains("  \\item norm2, 1f.\n"), "{ind_sfx}");

        let ind_sfx_r = build_index_with_options(
            idx_sfx.as_bytes(),
            &sfx,
            IndexBuildOptions {
                disable_implicit_ranges: true,
                compress_blanks: false,
            },
        )
        .unwrap();
        assert!(ind_sfx_r.contains("  \\item exp2, 1f.\n"), "{ind_sfx_r}");
        assert!(ind_sfx_r.contains("  \\item norm2, 1, 2\n"), "{ind_sfx_r}");
        assert!(ind_sfx_r.contains("  \\item adj3, 1f., 3\n"), "{ind_sfx_r}");
    }
    #[test]fn r24p03_and_r24p04_helpers_parse_glossaries_splitidx_and_lualatex_warning(){
        let aux = concat!(
            "\\relax\n",
            "\\@newglossary{main}{glg}{gls}{glo}\n",
            "\\@newglossary{symbols}{slg}{.syi}{.syg}\n",
            "\\@newglossary{dup}{slg}{syi}{syg}\n",
            "\\@newglossary{bad1}{x}{../evil}{syg}\n",
            "\\@newglossary{bad2}{x}{syi}{a/b}\n",
            "\\@newglossary{bad3}{x}{syi}{a\\b}\n",
            "\\@newglossary{bad4}{x}{syi}{a b}\n",
            "\\@newglossary{bad5}{x}{}{syg}\n",
            "\\@newglossary{bad6}{x}{syi}{.}\n",
        );
        assert_eq!(
            glossary_pairs_from_aux(aux.as_bytes()),
            vec![
                ("glo".to_string(), "gls".to_string()),
                ("syg".to_string(), "syi".to_string()),
            ]
        );
        assert_eq!(
            glossary_pairs_from_aux(b"\\@newglossary{nul}{x}{syi}{sy\0g}\n"),
            Vec::<(String, String)>::new()
        );

        let idx = concat!(
            "\\indexentry{plain}{1}\n",
            "\\indexentry[idx]{Alpha}{1}\n",
            "\\indexentry[persons]{Euler}{2}\n",
            "\\indexentry[idx]{Beta}{3}\n",
            "\\indexentry[]{Empty}{4}\n",
            "\\indexentry[../bad]{Evil}{5}\n",
            "\\indexentry[a/b]{Slash}{6}\n",
            "\\indexentry[a\\b]{Backslash}{7}\n",
            "\\indexentry[a b]{Space}{8}\n",
        );
        assert_eq!(
            splitidx_tags(idx.as_bytes()),
            vec!["idx".to_string(), "persons".to_string()]
        );
        assert_eq!(
            splitidx_tags(b"\\indexentry[a\0b]{Nul}{1}\n"),
            Vec::<String>::new()
        );

        assert_eq!(
            lualatex_fallback_warning(),
            "This document requests LuaLaTeX; embedded preview is running XeLaTeX instead, so LuaTeX-specific code may differ from a full build"
        );
    }
    #[test]fn r25p03_page_atom_classification_matches_makeindex_scanid(){
        let fwd_app = concat!(
            "\\indexentry{app}{A-1}\n",
            "\\indexentry{app}{B-1}\n",
            "\\indexentry{app}{C-1}\n",
            "\\indexentry{app}{D-1}\n",
            "\\indexentry{app}{E-1}\n",
            "\\indexentry{app}{I-1}\n",
            "\\indexentry{app}{V-1}\n",
            "\\indexentry{app}{Z-1}\n",
        );
        let ind_fwd = build_index(fwd_app.as_bytes()).unwrap();
        assert!(
            ind_fwd.contains("  \\item app, A-1, B-1, C-1, D-1, E-1, I-1, V-1, Z-1\n"),
            "{ind_fwd}"
        );

        let rev_app = concat!(
            "\\indexentry{app}{Z-1}\n",
            "\\indexentry{app}{V-1}\n",
            "\\indexentry{app}{I-1}\n",
            "\\indexentry{app}{E-1}\n",
            "\\indexentry{app}{D-1}\n",
            "\\indexentry{app}{C-1}\n",
            "\\indexentry{app}{B-1}\n",
            "\\indexentry{app}{A-1}\n",
        );
        let ind_rev = build_index(rev_app.as_bytes()).unwrap();
        assert!(
            ind_rev.contains("  \\item app, A-1, B-1, C-1, D-1, E-1, I-1, V-1, Z-1\n"),
            "{ind_rev}"
        );

        let alph = concat!(
            "\\indexentry{alph}{a}\n",
            "\\indexentry{alph}{b}\n",
            "\\indexentry{alph}{c}\n",
            "\\indexentry{alph}{d}\n",
            "\\indexentry{alph}{e}\n",
            "\\indexentry{alph}{i}\n",
            "\\indexentry{alph}{l}\n",
            "\\indexentry{alph}{v}\n",
        );
        let ind_alph = build_index(alph.as_bytes()).unwrap();
        assert!(ind_alph.contains("  \\item alph, a--e, i, l, v\n"), "{ind_alph}");

        let style_anr = parse_index_style("page_precedence \"anrRA\"\n").unwrap();
        let idx_anr = concat!(
            "\\indexentry{mix}{a}\n",
            "\\indexentry{mix}{b}\n",
            "\\indexentry{mix}{c}\n",
            "\\indexentry{mix}{i}\n",
            "\\indexentry{mix}{ii}\n",
            "\\indexentry{mix}{1}\n",
        );
        let ind_anr = build_index_with_style(idx_anr.as_bytes(), &style_anr).unwrap();
        assert!(ind_anr.contains("  \\item mix, a--c, i, 1, ii\n"), "{ind_anr}");

        let style_rna_ar = parse_index_style("page_precedence \"rnaAR\"\n").unwrap();
        let idx_upper = concat!(
            "\\indexentry{up}{A}\n",
            "\\indexentry{up}{B}\n",
            "\\indexentry{up}{C}\n",
            "\\indexentry{up}{I}\n",
            "\\indexentry{up}{II}\n",
            "\\indexentry{up}{V}\n",
            "\\indexentry{up}{X}\n",
            "\\indexentry{up}{Z}\n",
        );
        let ind_upper = build_index_with_style(idx_upper.as_bytes(), &style_rna_ar).unwrap();
        assert!(ind_upper.contains("  \\item up, A--C, I, Z, II, V, X\n"), "{ind_upper}");

        let roman = concat!(
            "\\indexentry{rom}{i}\n",
            "\\indexentry{rom}{ii}\n",
            "\\indexentry{rom}{iii}\n",
            "\\indexentry{rom}{iv}\n",
            "\\indexentry{rom}{v}\n",
            "\\indexentry{rom}{ix}\n",
            "\\indexentry{rom}{x}\n",
            "\\indexentry{rom}{xi}\n",
            "\\indexentry{rom}{l}\n",
            "\\indexentry{rom}{c}\n",
            "\\indexentry{rom}{d}\n",
            "\\indexentry{rom}{m}\n",
        );
        let ind_roman = build_index(roman.as_bytes()).unwrap();
        assert!(
            ind_roman.contains("  \\item rom, i--v, ix--xi, l, c, d, m\n"),
            "{ind_roman}"
        );

        let iso_a = b"\\indexentry{iso}{a}\n\\indexentry{iso}{1-i}\n\\indexentry{iso}{1-1}\n";
        let ind_iso_a = build_index(iso_a).unwrap();
        assert!(ind_iso_a.contains("  \\item iso, 1-i, 1-1, a\n"), "{ind_iso_a}");

        let iso_b = b"\\indexentry{iso}{1-a}\n\\indexentry{iso}{1-i}\n\\indexentry{iso}{1-1}\n";
        let ind_iso_b = build_index(iso_b).unwrap();
        assert!(ind_iso_b.contains("  \\item iso, 1-1, 1-a, 1-i\n"), "{ind_iso_b}");
    }
    #[test]fn r25p04_glsxtr_resources_from_aux_parses_and_sanitizes(){
        let aux = concat!(
            "\\relax\n",
            "\\providecommand*{\\glsxtr@resource}[2]{}\n",
            "\\glsxtr@resource{src={entries},sort=en}{main}\n",
            "\\glsxtr@resource{src={syms}}{symbols.glstex}\n",
            "\\glsxtr@resource{src={dup}}{main}\n",
            "\\glsxtr@resource{src={x}}{../evil}\n",
            "\\glsxtr@resource{src={x}}{a/b}\n",
            "\\glsxtr@resource{src={x}}{a\\b}\n",
            "\\glsxtr@resource{src={x}}{a b}\n",
            "\\glsxtr@resource{src={x}}{}\n",
            "\\glsxtr@resource{src={x}}{.glstex}\n",
        );
        assert_eq!(
            glsxtr_resources_from_aux(aux.as_bytes()),
            vec!["main.glstex".to_string(), "symbols.glstex".to_string()]
        );
        assert_eq!(
            glsxtr_resources_from_aux(b"\\glsxtr@resource{src={x}}{a\0b}\n"),
            Vec::<String>::new()
        );
    }
    #[test]fn r25p02_makeindex_detection_and_custom_index_pairs(){
        assert!(has_makeindex_entries(b"\\indexentry {Euler}{1}\n"));
        assert!(has_makeindex_entries(b"\\indexentry{Gauss}{2}\n"));
        assert!(!has_makeindex_entries(b""));
        assert!(!has_makeindex_entries(b"\\relax\n\\@writefile{toc}{\\contentsline {section}{Intro}{1}}\n"));
        assert!(!has_makeindex_entries(b"\\glossaryentry{term?}{1}\n"));
        assert!(!has_makeindex_entries(b"\\indexentry[sub]{Euler}{1}\n"));

        let tex = concat!(
            "\\usepackage{index}\n",
            "% \\newindex{commented}{cdx}{cnd}{Commented}\n",
            "foo \\\\% \\newindex{afterbr}{bdx}{bnd}{After Linebreak}\n",
            "100\\% \\newindex{esc}{edx}{end}{Escaped Percent}\n",
            "\\newindex{aut}{adx}{and}{Author Index}\n",
            "\\newindex[thepage]{sub}{.sdx}{.snd}{Subjects}\n",
            "\\renewindex{aut}{adx}{and}{Updated Authors}\n",
            "\\renewindex[page]{sym}{ydx}{ynd}{Symbols}\n",
            "\\newindex{default}{idx}{ind}{Main Index}\n",
            "\\newindex{same}{qdx}{qdx}{Same Ext}\n",
            "\\newindex[General]{idx}\n",
            "\\newindexentry{foo}{fdx}{fnd}{Not Newindex}\n",
            "\\newindex{bad1}{bad}{../and}{Traversal}\n",
            "\\newindex{bad2}{a/b}{and}{Slash}\n",
        );
        assert_eq!(
            custom_index_pairs_from_tex(tex),
            vec![
                ("edx".to_string(), "end".to_string()),
                ("adx".to_string(), "and".to_string()),
                ("sdx".to_string(), "snd".to_string()),
                ("ydx".to_string(), "ynd".to_string()),
            ]
        );
    }
    #[test]fn r26p01_digit_prefixed_alphanumeric_keys_sort_as_symbols(){
        let style = parse_index_style("headings_flag 1\n").unwrap();
        let idx = concat!(
            "\\indexentry{2D}{1}\n",
            "\\indexentry{3D}{1}\n",
            "\\indexentry{10D}{1}\n",
            "\\indexentry{2-SAT}{1}\n",
            "\\indexentry{1st}{1}\n",
            "\\indexentry{3.14}{1}\n",
            "\\indexentry{42num}{1}\n",
            "\\indexentry{-1}{1}\n",
            "\\indexentry{+5}{1}\n",
            "\\indexentry{_under}{1}\n",
            "\\indexentry{9}{1}\n",
            "\\indexentry{42}{1}\n",
            "\\indexentry{100}{1}\n",
            "\\indexentry{alpha}{1}\n",
        );
        let ind = build_index_with_style(idx.as_bytes(), &style).unwrap();
        let expected = concat!(
            "\\begin{theindex}\n",
            "Symbols\n",
            "  \\item +5, 1\n",
            "  \\item -1, 1\n",
            "  \\item _under, 1\n",
            "  \\item 10D, 1\n",
            "  \\item 1st, 1\n",
            "  \\item 2-SAT, 1\n",
            "  \\item 2D, 1\n",
            "  \\item 3.14, 1\n",
            "  \\item 3D, 1\n",
            "  \\item 42num, 1\n\n",
            "  \\indexspace\n",
            "Numbers\n",
            "  \\item 9, 1\n",
            "  \\item 42, 1\n",
            "  \\item 100, 1\n\n",
            "  \\indexspace\n",
            "A\n",
            "  \\item alpha, 1\n\n",
            "\\end{theindex}\n",
        );
        assert_eq!(ind, expected);
    }
    #[test]fn r26p02_same_start_page_single_entries_precede_ranges(){
        let idx = concat!(
            "\\indexentry{alpha|(}{1}\n",
            "\\indexentry{alpha|see{beta}}{1}\n",
            "\\indexentry{alpha|)}{3}\n",
            "\\indexentry{alpha|seealso{gamma}}{3}\n",
            "\\indexentry{bold|(}{1}\n",
            "\\indexentry{bold|textbf}{1}\n",
            "\\indexentry{bold|)}{3}\n",
            "\\indexentry{boldrange|(textbf}{1}\n",
            "\\indexentry{boldrange|see{other}}{1}\n",
            "\\indexentry{boldrange|)textbf}{3}\n",
            "\\indexentry{samepage|(}{1}\n",
            "\\indexentry{samepage|)}{1}\n",
            "\\indexentry{samepage|see{x}}{1}\n",
            "\\indexentry{plain}{1}\n",
            "\\indexentry{plain|textbf}{1}\n",
            "\\indexentry{plain|see{y}}{1}\n",
            "\\indexentry{plain|emph}{1}\n",
        );
        let ind = build_index(idx.as_bytes()).unwrap();
        assert!(
            ind.contains("  \\item alpha, \\see{beta}{1}, 1--3, \\seealso{gamma}{3}\n"),
            "{ind}"
        );
        assert!(ind.contains("  \\item bold, \\textbf{1}, 1--3\n"), "{ind}");
        assert!(
            ind.contains("  \\item boldrange, \\see{other}{1}, \\textbf{1--3}\n"),
            "{ind}"
        );
        assert!(ind.contains("  \\item plain, 1, \\emph{1}, \\see{y}{1}, \\textbf{1}\n"), "{ind}");
        assert!(ind.contains("  \\item samepage, 1, \\see{x}{1}\n"), "{ind}");
    }
}
