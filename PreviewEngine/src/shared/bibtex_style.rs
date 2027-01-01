// Pitex-authored BibTeX style-language interpreter.
// Copyright (c) 2026 Pitex contributors. SPDX-License-Identifier: AGPL-3.0-or-later
// Interface specification: Oren Patashnik, Designing BibTeX Styles (btxhak).
// https://tug.ctan.org/biblio/bibtex/base/btxhak.pdf
// No BibTeX/Biber implementation code is incorporated here. Installed .bst
// programs are runtime document resources, not compiled or bundled dependencies.
use super::{group, names, Entry};
use std::collections::BTreeMap;
#[derive(Clone, Debug, PartialEq)]
enum Token {
    Word(String),
    Int(i64),
    Str(String),
    Quote(String),
    Block(Vec<Token>),
    /// An empty line between commands, up to which BibTeX skips a wrong one.
    Blank,
}
#[derive(Clone, Debug, PartialEq)]
enum Value {
    Int(i64),
    Str(String),
    Missing,
    /// What BibTeX takes from an empty stack.
    Nothing,
    Function(Vec<Token>),
    Name(String),
}

const MAX_STYLE_NESTING: usize = 256;

fn tokens(s: &str, i: &mut usize, nested: bool) -> Result<Vec<Token>, String> {
    tokens_depth(s, i, nested, 0)
}

fn tokens_depth(
    s: &str,
    i: &mut usize,
    nested: bool,
    depth: usize,
) -> Result<Vec<Token>, String> {
    if depth > MAX_STYLE_NESTING {
        return Err("Bibliography style nesting limit exceeded".into());
    }
    let mut out = Vec::new();
    while *i < s.len() {
        let c = s.as_bytes()[*i];
        if c.is_ascii_whitespace() {
            *i += 1;
            let line = s[*i..].split('\n').next().unwrap_or("");
            if depth == 0 && c == b'\n' && line.trim().is_empty() && out.last() != Some(&Token::Blank) {
                out.push(Token::Blank);
            }
            continue;
        }
        if c == b'%' {
            while *i < s.len() && s.as_bytes()[*i] != b'\n' {
                *i += 1;
            }
            continue;
        }
        if c == b'}' {
            if nested {
                *i += 1;
                return Ok(out);
            }
            return Err("Unexpected } in bibliography style".into());
        }
        if c == b'{' {
            *i += 1;
            out.push(Token::Block(tokens_depth(s, i, true, depth + 1)?));
            continue;
        }
        if c == b'"' {
            *i += 1;
            let start = *i;
            while *i < s.len() && s.as_bytes()[*i] != b'"' {
                *i += 1;
            }
            if *i == s.len() {
                return Err("Unclosed bibliography style string".into());
            }
            out.push(Token::Str(s[start..*i].into()));
            *i += 1;
            continue;
        }
        let prefix = if c == b'\'' || c == b'#' {
            *i += 1;
            Some(c)
        } else {
            None
        };
        let start = *i;
        while *i < s.len()
            && !s.as_bytes()[*i].is_ascii_whitespace()
            && !b"{}\"%".contains(&s.as_bytes()[*i])
        {
            *i += 1;
        }
        if start == *i {
            return Err(format!("Invalid bibliography style token near byte{start}"));
        }
        let word = &s[start..*i];
        out.push(match prefix {
            Some(b'#') => Token::Int(
                word.parse()
                    .map_err(|_| format!("Invalid style integer {word}"))?,
            ),
            Some(b'\'') => Token::Quote(word.to_lowercase()),
            _ => Token::Word(word.to_lowercase()),
        });
    }
    if nested {
        return Err("Unclosed bibliography style function".into());
    }
    Ok(out)
}
fn block<'a>(ts: &'a [Token], i: &mut usize) -> Result<&'a [Token], String> {
    while ts.get(*i) == Some(&Token::Blank) {
        *i += 1;
    }
    match ts.get(*i) {
        Some(Token::Block(body)) => {
            *i += 1;
            Ok(body)
        }
        _ => Err("Expected bibliography style argument block".into()),
    }
}
fn symbol(ts: &[Token]) -> Result<String, String> {
    match ts.first() {
        Some(Token::Word(s)) => Ok(s.clone()),
        _ => Err("Expected bibliography style identifier".into()),
    }
}
#[derive(Clone)]
struct Row {
    entry: Entry,
    variables: BTreeMap<String, Value>,
}
struct Vm {
    functions: BTreeMap<String, Vec<Token>>,
    globals: BTreeMap<String, Value>,
    rows: Vec<Row>,
    order: Vec<usize>,
    current: Option<usize>,
    stack: Vec<Value>,
    output: String,
    warnings: Vec<String>,
    steps: usize,
    preamble: String,
}
impl Vm {
    /// BibTeX reports a problem, goes on and leaves an empty string or a zero.
    fn problem(&mut self, text: &str) {
        let text = format!("Bibliography style {text}");
        if !self.warnings.contains(&text) {
            self.warnings.push(text);
        }
    }
    /// No value of one entry reaches the next.
    fn empty_stack(&mut self) {
        if !self.stack.is_empty() {
            self.problem("left values on its stack");
            self.stack.clear();
        }
    }
    fn pop(&mut self) -> Value {
        self.stack.pop().unwrap_or_else(|| {
            self.problem("stack underflow");
            Value::Nothing
        })
    }
    fn integer(&mut self) -> Option<i64> {
        match self.pop() {
            Value::Int(i) => return Some(i),
            Value::Nothing => {}
            _ => self.problem("expected an integer"),
        }
        None
    }
    fn string(&mut self) -> Option<String> {
        match self.pop() {
            Value::Str(s) => return Some(s),
            Value::Nothing => {}
            _ => self.problem("expected a string"),
        }
        None
    }
    fn pushs(&mut self, s: String) {
        self.stack.push(Value::Str(s));
    }
    fn pushi(&mut self, i: i64) {
        self.stack.push(Value::Int(i));
    }
    fn run(&mut self, body: &[Token], depth: usize) -> Result<(), String> {
        if depth > 512 {
            return Err("Bibliography style recursion limit exceeded".into());
        }
        for token in body {
            self.steps += 1;
            if self.steps > 5_000_000 + 20_000 * self.rows.len() {
                return Err("Bibliography style instruction limit exceeded".into());
            }
            match token {
                Token::Int(i) => self.pushi(*i),
                Token::Str(s) => self.pushs(s.clone()),
                Token::Quote(n) => self.stack.push(Value::Name(n.clone())),
                Token::Block(b) => self.stack.push(Value::Function(b.clone())),
                Token::Word(n) => self.call(n, depth + 1)?,
                Token::Blank => {}
            }
        }
        Ok(())
    }
    fn invoke(&mut self, value: Value, depth: usize) -> Result<(), String> {
        match value {
            Value::Name(n) => self.call(&n, depth + 1),
            Value::Function(b) => self.run(&b, depth + 1),
            _ => {
                self.problem("expected a function");
                Ok(())
            }
        }
    }
    fn call(&mut self, name: &str, depth: usize) -> Result<(), String> {
        if let Some(f) = self.functions.get(name).cloned() {
            return self.run(&f, depth + 1);
        }
        match name {
            "+" | "-" | ">" | "<" => {
                let (b, a) = (self.integer(), self.integer());
                self.pushi(match a.zip(b) {
                    None => 0,
                    Some((a, b)) => match name {
                        "+" => a.saturating_add(b),
                        "-" => a.saturating_sub(b),
                        ">" => i64::from(a > b),
                        _ => i64::from(a < b),
                    },
                });
            }
            "=" => {
                let (b, a) = (self.pop(), self.pop());
                self.pushi(i64::from(a == b && matches!(a, Value::Int(_) | Value::Str(_))));
            }
            "*" => {
                let (b, a) = (self.string(), self.string());
                let (a, b) = a.zip(b).unwrap_or_default();
                if a.len().saturating_add(b.len()) > 8 * 1024 * 1024 {
                    return Err("Bibliography style string limit exceeded".into());
                }
                self.pushs(a + &b);
            }
            ":=" => {
                let (var, value) = (self.pop(), self.pop());
                let Value::Name(var) = var else {
                    self.problem("assigned to what is no variable");
                    return Ok(());
                };
                let row = self.current.and_then(|i| self.rows.get_mut(i)).and_then(|row| row.variables.get_mut(&var));
                let Some(old) = row.or_else(|| self.globals.get_mut(&var)) else {
                    self.problem(&format!("has no variable {var}"));
                    return Ok(());
                };
                match (&old, &value) {
                    (Value::Int(_), Value::Int(_)) | (Value::Str(_), Value::Str(_)) => *old = value,
                    _ => self.problem(&format!("gave {var} a value of the wrong type")),
                }
            }
            "duplicate$" => {
                let v = self.pop();
                self.stack.extend([v.clone(), v]);
            }
            "swap$" => {
                let (b, a) = (self.pop(), self.pop());
                self.stack.extend([b, a]);
            }
            // BibTeX only shows what top$ pops on the terminal and in its log.
            "pop$" | "top$" => {
                self.pop();
            }
            "skip$" => {}
            "if$" => {
                let (otherwise, yes) = (self.pop(), self.pop());
                if let Some(c) = self.integer() {
                    self.invoke(if c > 0 { yes } else { otherwise }, depth + 1)?;
                }
            }
            "while$" => {
                let (body, condition) = (self.pop(), self.pop());
                loop {
                    self.invoke(condition.clone(), depth + 1)?;
                    if self.integer().unwrap_or(0) <= 0 {
                        break;
                    }
                    self.invoke(body.clone(), depth + 1)?;
                }
            }
            "write$" => {
                let s = self.string().unwrap_or_default();
                if self.output.len().saturating_add(s.len()) > 64 * 1024 * 1024 {
                    return Err("Bibliography output limit exceeded".into());
                }
                self.output.push_str(&s);
            }
            "newline$" => self.output.push('\n'),
            "warning$" => {
                if let Some(w) = self.string() {
                    self.warnings.push(w);
                }
            }
            "stack$" => {
                self.warnings
                    .push(format!("Bibliography style stack: {:?}", self.stack));
                self.stack.clear();
            }
            "empty$" => {
                let v = self.pop();
                self.pushi(i64::from(match v {
                    Value::Missing => true,
                    Value::Str(s) => s.trim().is_empty(),
                    _ => false,
                }));
            }
            "missing$" => {
                let v = self.pop();
                self.pushi(i64::from(v == Value::Missing));
            }
            "cite$" => {
                let s = self
                    .current
                    .map(|i| self.rows[i].entry.key.clone())
                    .unwrap_or_default();
                self.pushs(s);
            }
            "type$" => {
                let s = self
                    .current
                    .map(|i| self.rows[i].entry.kind.clone())
                    .filter(|kind| self.functions.contains_key(kind))
                    .unwrap_or_default();
                self.pushs(s);
            }
            "call.type$" => {
                let n = self
                    .current
                    .map(|i| self.rows[i].entry.kind.clone())
                    .unwrap_or_default();
                if self.functions.contains_key(&n) {
                    self.call(&n, depth + 1)?;
                } else if self.functions.contains_key("default.type") {
                    self.call("default.type", depth + 1)?;
                }
            }
            "preamble$" => self.pushs(self.preamble.clone()),
            "quote$" => self.pushs("\"".into()),
            "global.max$" | "entry.max$" => self.pushi(1_000_000),
            "int.to.str$" => {
                let i = self.integer();
                self.pushs(i.map_or(String::new(), |i| i.to_string()));
            }
            "int.to.chr$" => {
                let i = self.integer();
                self.pushs(i.map_or(String::new(), |i| char::from_u32(i as u32).unwrap_or('\u{fffd}').to_string()));
            }
            "chr.to.int$" => {
                let s = self.string().unwrap_or_default();
                self.pushi(s.chars().next().map(|c| c as i64).unwrap_or(0));
            }
            "num.names$" => {
                let s = self.string().unwrap_or_default();
                self.pushi(names(&s).len() as i64);
            }
            "format.name$" => {
                let (f, n, s) = (self.string(), self.integer(), self.string());
                let name = match (f, n, s) {
                    (Some(f), Some(n), Some(s)) => format_name(&s, n, &f)?,
                    _ => String::new(),
                };
                self.pushs(name);
            }
            "add.period$" => {
                let mut s = self.string().unwrap_or_default();
                if !s.trim_end_matches('}').ends_with(['.', '?', '!']) && !s.is_empty() {
                    s.push('.');
                }
                self.pushs(s);
            }
            "change.case$" => {
                let (mode, s) = (self.string(), self.string());
                self.pushs(s.zip(mode).map_or(String::new(), |(s, mode)| change_case(&s, &mode)));
            }
            "purify$" => {
                let s = self.string().unwrap_or_default();
                self.pushs(purify(&s));
            }
            "substring$" => {
                let (count, from, s) = (self.integer(), self.integer(), self.string());
                let (count, from, s) = (count.unwrap_or(0), from.unwrap_or(0), s.unwrap_or_default());
                let chars = s.chars().collect::<Vec<_>>();
                let (start, end) = if from > 0 {
                    (from - 1, (from - 1).saturating_add(count))
                } else if from < 0 {
                    let end = chars.len() as i64 + from + 1;
                    (end.saturating_sub(count), end)
                } else {
                    (0, 0)
                };
                let mut out = String::new();
                if count > 0 {
                    let len = chars.len() as i64;
                    let lo = start.clamp(0, len) as usize;
                    let hi = end.clamp(0, len) as usize;
                    if lo < hi {
                        out.extend(&chars[lo..hi]);
                    }
                }
                self.pushs(out);
            }
            "text.length$" => {
                let s = self.string().unwrap_or_default();
                self.pushi(text_units(&s).len() as i64);
            }
            "text.prefix$" => {
                let (count, s) = (self.integer().unwrap_or(0), self.string().unwrap_or_default());
                self.pushs(text_prefix(&s, count.max(0) as usize));
            }
            "width$" => {
                let s = self.string().unwrap_or_default();
                self.pushi(width(&s));
            }
            _ => {
                if let Some(i) = self.current {
                    if let Some(v) = self.rows[i].variables.get(name).cloned() {
                        self.stack.push(v);
                        return Ok(());
                    }
                    if let Some(v) = self.rows[i].entry.fields.get(name).cloned() {
                        self.pushs(v);
                        return Ok(());
                    }
                }
                if let Some(v) = self.globals.get(name).cloned() {
                    self.stack.push(v);
                    return Ok(());
                }
                if self.globals.get(&format!("@field:{name}")).is_some() {
                    self.stack.push(Value::Missing);
                    return Ok(());
                }
                self.problem(&format!("has no function '{name}'"));
            }
        }
        Ok(())
    }
}
// BibTeX's change.case$: only ASCII letters change; "t" keeps the first
// character and the one after ": "; a top-level {\...} group is a special
// character whose text changes case too.
fn change_case(s: &str, mode: &str) -> String {
    let (title, upper) = match mode {
        "t" | "T" => (true, false),
        "l" | "L" => (false, false),
        "u" | "U" => (false, true),
        _ => return s.into(),
    };
    let convert = |c: char| {
        if upper {
            c.to_ascii_uppercase()
        } else {
            c.to_ascii_lowercase()
        }
    };
    let chars = s.chars().collect::<Vec<_>>();
    let mut out = String::new();
    let mut depth = 0;
    let mut prev_colon = false;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let kept = title && (i == 0 || (prev_colon && chars[i - 1].is_ascii_whitespace()));
        if c == '{' {
            depth += 1;
            prev_colon = false;
            out.push(c);
            i += 1;
            if depth == 1 && chars.get(i) == Some(&'\\') && i + 3 <= chars.len() && !kept {
                while i < chars.len() && depth > 0 {
                    // chars[i] is a backslash.
                    i += 1;
                    let start = i;
                    while i < chars.len() && chars[i].is_ascii_alphabetic() {
                        i += 1;
                    }
                    let name = chars[start..i].iter().collect::<String>();
                    if upper && ["i", "j", "ss"].contains(&name.as_str()) {
                        out.push_str(&name.to_ascii_uppercase());
                        while i < chars.len() && chars[i].is_ascii_whitespace() {
                            i += 1;
                        }
                    } else {
                        out.push('\\');
                        if upper && ["l", "o", "oe", "ae", "aa"].contains(&name.as_str()) {
                            out.push_str(&name.to_ascii_uppercase());
                        } else if !upper && ["L", "O", "OE", "AE", "AA"].contains(&name.as_str()) {
                            out.push_str(&name.to_ascii_lowercase());
                        } else {
                            out.push_str(&name);
                        }
                    }
                    while i < chars.len() && depth > 0 && chars[i] != '\\' {
                        if chars[i] == '}' {
                            depth -= 1;
                        } else if chars[i] == '{' {
                            depth += 1;
                        }
                        out.push(convert(chars[i]));
                        i += 1;
                    }
                }
            }
            continue;
        }
        if c == '}' {
            if depth > 0 {
                depth -= 1;
            }
            prev_colon = false;
            out.push(c);
        } else if depth > 0 {
            out.push(c);
        } else if title {
            out.push(if kept { c } else { convert(c) });
            if c == ':' {
                prev_colon = true;
            } else if !c.is_ascii_whitespace() {
                prev_colon = false;
            }
        } else {
            out.push(convert(c));
        }
        i += 1;
    }
    out
}
/// BibTeX's purify$: letters, digits and spaces. Only a {\...} group loses the
/// name of its command, and with it its spaces.
fn purify(s: &str) -> String {
    let mut out = String::new();
    let mut i = 0;
    let mut depth = 0;
    let mut special = false;
    while let Some(c) = s[i..].chars().next() {
        i += c.len_utf8();
        if c == '{' {
            depth += 1;
            special |= depth == 1 && s[i..].starts_with('\\');
        } else if c == '}' {
            depth -= 1;
            special &= depth > 0;
        } else if c == '\\' && special {
            let start = i;
            while i < s.len() && s.as_bytes()[i].is_ascii_alphabetic() {
                i += 1;
            }
            let cmd = &s[start..i];
            if ["ae", "AE", "oe", "OE", "o", "O", "l", "L", "ss", "i", "j"].contains(&cmd) {
                out.push_str(cmd);
            } else if ["aa", "AA"].contains(&cmd) {
                out.push_str(&cmd[1..]);
            }
        } else if c.is_alphanumeric() || c.is_whitespace() && !special {
            out.push(c);
        } else if "~-".contains(c) && !special {
            out.push(' ');
        }
    }
    out
}
fn text_units(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < s.len() {
        if s[i..].starts_with("{\\") {
            if let Some((_, end)) = group(s, i, b'{', b'}') {
                out.push(s[i..end].into());
                i = end;
                continue;
            }
        }
        let c = s[i..].chars().next().unwrap();
        i += c.len_utf8();
        if c != '{' && c != '}' {
            out.push(c.to_string());
        }
    }
    out
}
fn text_prefix(s: &str, count: usize) -> String {
    let mut out = String::new();
    let mut i = 0;
    let mut used = 0;
    let mut depth = 0;
    while i < s.len() && used < count {
        if s[i..].starts_with("{\\") {
            if let Some((_, end)) = group(s, i, b'{', b'}') {
                out.push_str(&s[i..end]);
                i = end;
                used += 1;
                continue;
            }
        }
        let c = s[i..].chars().next().unwrap();
        i += c.len_utf8();
        out.push(c);
        if c == '{' {
            depth += 1;
        } else if c == '}' {
            depth -= 1;
        } else {
            // BibTeX counts bytes while preserving whole UTF-8 codepoints.
            used += c.len_utf8();
        }
    }
    for _ in 0..depth.max(0) {
        out.push('}');
    }
    out
}
fn width(s: &str) -> i64 {
    // Computer Modern Roman 10 advances, rounded to BibTeX's thousand-em
    // interface units; these are font metric facts rather than engine code.
    const CMR: [i64; 128] = [
        625, 833, 778, 694, 667, 750, 722, 778, 722, 778, 722, 583, 556, 556, 833, 833, 278, 306,
        500, 500, 500, 500, 500, 750, 444, 500, 722, 778, 500, 903, 1014, 778, 278, 278, 500, 833,
        500, 833, 778, 278, 389, 389, 500, 778, 278, 333, 278, 500, 500, 500, 500, 500, 500, 500,
        500, 500, 500, 500, 278, 278, 278, 778, 472, 472, 778, 750, 708, 722, 764, 681, 653, 785,
        750, 361, 514, 778, 625, 917, 750, 778, 681, 778, 736, 556, 722, 750, 750, 1028, 750, 750,
        611, 278, 500, 278, 500, 278, 278, 500, 556, 444, 556, 444, 306, 500, 556, 278, 306, 528,
        278, 833, 556, 500, 556, 528, 392, 394, 389, 556, 528, 722, 528, 528, 444, 500, 1000, 500,
        500, 500,
    ];
    let letter = |c: char| if c.is_ascii() { CMR[c as usize] } else { 500 };
    let mut total = 0;
    let mut i = 0;
    while i < s.len() {
        if s[i..].starts_with("{\\") {
            if let Some((inner, end)) = group(s, i, b'{', b'}') {
                i = end;
                // A command counts as the letter it prints or not at all, and
                // everything around it but the braces counts.
                let mut rest = inner.as_str();
                while let Some(command) = rest.strip_prefix('\\') {
                    let letters = command.bytes().take_while(u8::is_ascii_alphabetic).count();
                    let end = letters.max(command.chars().next().map_or(0, char::len_utf8));
                    total += match &command[..letters] {
                        "ss" => 500,
                        "ae" => 722,
                        "oe" => 778,
                        "AE" => 903,
                        "OE" => 1014,
                        name @ ("i" | "j" | "o" | "O" | "l" | "L" | "aa" | "AA") => letter(name.as_bytes()[0].into()),
                        _ => 0,
                    };
                    let text = command[end..].trim_start();
                    let end = text.find('\\').unwrap_or(text.len());
                    total += text[..end].chars().filter(|c| !"{}".contains(*c)).map(letter).sum::<i64>();
                    rest = &text[end..];
                }
                continue;
            }
        }
        let c = s[i..].chars().next().unwrap();
        i += c.len_utf8();
        total += letter(c);
    }
    total
}

// Each token of a name part with the hyphen or tie written before it;
// BibTeX keeps those between tokens and chooses any other separator itself.
// `separators` are the characters besides white space that end a token.
pub(super) fn name_tokens(s: &str, separators: &str) -> Vec<(String, Option<char>)> {
    let mut out = Vec::new();
    let mut i = 0;
    let mut start = 0;
    let mut depth = 0;
    let mut separator = None;
    while i < s.len() {
        let c = s[i..].chars().next().unwrap();
        if c == '{' {
            depth += 1;
        }
        if c == '}' {
            depth -= 1;
        }
        if depth == 0 && c == '\\' && separators != "~-" {
            // Unlike BibTeX, Biber reads \~n and \v S as one letter.
            i = super::accent_end(s, i);
        } else if depth == 0 && (c.is_whitespace() || separators.contains(c)) {
            if start < i {
                out.push((s[start..i].into(), separator.take()));
                if !c.is_whitespace() {
                    separator = Some(c);
                }
            }
            i += c.len_utf8();
            start = i;
        } else {
            i += c.len_utf8();
        }
    }
    if start < i {
        out.push((s[start..].into(), separator));
    }
    out
}
// BibTeX's test for a "von" word: its first ASCII letter outside braces, or the
// letter of a {\...} group there, is lower case.
pub(super) fn starts_lower(word: &str) -> bool {
    let mut i = 0;
    while let Some(c) = word[i..].chars().next() {
        if c == '{' {
            let Some((inner, end)) = group(word, i, b'{', b'}') else {
                return false;
            };
            if let Some(command) = inner.strip_prefix('\\') {
                let name = command.find(|c: char| !c.is_ascii_alphabetic()).unwrap_or(command.len());
                return match &command[..name] {
                    "i" | "j" | "o" | "oe" | "l" | "ae" | "aa" | "ss" => true,
                    "O" | "OE" | "L" | "AE" | "AA" => false,
                    _ => command[name..]
                        .chars()
                        .find(char::is_ascii_alphabetic)
                        .is_some_and(|c| c.is_ascii_lowercase()),
                };
            }
            i = end;
        } else if c.is_ascii_alphabetic() {
            return c.is_ascii_lowercase();
        } else {
            i += c.len_utf8();
        }
    }
    false
}
/// Text character count as BibTeX measures it: bytes, and 1 for a {\...} special character.
fn text_length(s: &str) -> usize {
    text_units(s)
        .iter()
        .map(|unit| if unit.starts_with('{') { 1 } else { unit.len() })
        .sum()
}
fn format_name(s: &str, n: i64, format: &str) -> Result<String, String> {
    let ns = names(s);
    // Behind the end BibTeX takes the last name.
    let none = super::Name::default();
    let name = usize::try_from(n.saturating_sub(1)).ok().and_then(|index| ns.get(index).or(ns.last())).unwrap_or(&none);
    let mut out = String::new();
    let mut i = 0;
    while i < format.len() {
        if format.as_bytes()[i] == b'{' {
            let (piece, end) = group(format, i, b'{', b'}').ok_or("Unclosed name format group")?;
            i = end;
            let mut depth = 0;
            let mut spec = None;
            for (p, c) in piece.char_indices() {
                if c == '{' {
                    depth += 1;
                } else if c == '}' {
                    depth -= 1;
                } else if depth == 0 && "fvlj".contains(c) {
                    spec = Some((p, c));
                    break;
                }
            }
            let Some((p, c)) = spec else {
                out.push_str(&piece);
                continue;
            };
            let part = match c {
                'f' => &name.given,
                'v' => &name.prefix,
                'l' => &name.family,
                _ => &name.suffix,
            };
            if part.is_empty() {
                continue;
            }
            let repeated = piece[p..].starts_with(&c.to_string().repeat(2));
            let after = p + if repeated { 2 } else { 1 };
            let prefix = &piece[..p];
            let mut suffix = piece[after..].to_string();
            let mut separator = None;
            if let Some((sep, end)) = group(&suffix, 0, b'{', b'}') {
                separator = Some(sep);
                suffix = suffix[end..].into();
            }
            let ts = name_tokens(part, "~-");
            let abbreviation = !repeated;
            let rendered = ts
                .iter()
                .map(|(t, _)| {
                    if abbreviation {
                        super::first_letter(t).unwrap_or_default()
                    } else {
                        t.clone()
                    }
                })
                .collect::<Vec<_>>();
            out.push_str(prefix);
            let mut joined = String::new();
            for (index, token) in rendered.iter().enumerate() {
                if index > 0 {
                    if let Some(separator) = &separator {
                        joined.push_str(separator);
                    } else {
                        if abbreviation {
                            joined.push('.');
                        }
                        if let Some(written) = ts[index].1 {
                            joined.push(written);
                            joined.push_str(token);
                            continue;
                        }
                        // enough_text_chars(3): count what the group wrote so far including prefix.
                        let tied = index + 1 == rendered.len()
                            || text_length(&format!("{prefix}{joined}")) < 3;
                        joined.push(if tied { '~' } else { ' ' });
                    }
                }
                joined.push_str(token);
            }
            out.push_str(&joined);
            // A single ~ at the end is BibTeX's discretionary tie: names
            // containing at least three text characters may break there.
            if suffix.ends_with('~')
                && !suffix.ends_with("~~")
                && text_length(&format!("{prefix}{joined}{}", &suffix[..suffix.len() - 1])) >= 3
            {
                let end = suffix.len();
                suffix.replace_range(end - 1..end, " ");
            }
            if suffix.ends_with("~~") {
                suffix.pop();
            }
            out.push_str(&suffix);
        } else {
            let c = format[i..].chars().next().unwrap();
            out.push(c);
            i += c.len_utf8();
        }
    }
    Ok(out)
}
#[cfg(test)]
pub(super) fn render(style: &str, entries: &[Entry]) -> Result<(String, Vec<String>), String> {
    render_with_preamble(style, entries, "")
}
pub(super) fn render_with_preamble(
    style: &str,
    entries: &[Entry],
    preamble: &str,
) -> Result<(String, Vec<String>), String> {
    let ts = tokens(style, &mut 0, false)?;
    let mut vm = Vm {
        functions: BTreeMap::new(),
        globals: BTreeMap::new(),
        rows: entries
            .iter()
            .cloned()
            .map(|entry| Row {
                entry,
                variables: BTreeMap::from([("sort.key$".into(), Value::Str(String::new()))]),
            })
            .collect(),
        order: (0..entries.len()).collect(),
        current: None,
        stack: Vec::new(),
        output: String::new(),
        warnings: Vec::new(),
        steps: 0,
        preamble: preamble.to_string(),
    };
    vm.globals.insert("@field:crossref".into(), Value::Missing);
    let mut i = 0;
    while i < ts.len() {
        let directive = match &ts[i] {
            Token::Word(s) => s.as_str(),
            Token::Blank => {
                i += 1;
                continue;
            }
            _ => "",
        };
        i += 1;
        match directive {
            "entry" => {
                let fields = block(&ts, &mut i)?;
                let integers = block(&ts, &mut i)?;
                let strings = block(&ts, &mut i)?;
                for token in fields {
                    if let Token::Word(n) = token {
                        vm.globals.insert(format!("@field:{n}"), Value::Missing);
                    }
                }
                for row in &mut vm.rows {
                    row.entry.fields.retain(|name, _| vm.globals.contains_key(&format!("@field:{name}")));
                    for t in integers {
                        if let Token::Word(n) = t {
                            row.variables.insert(n.clone(), Value::Int(0));
                        }
                    }
                    for t in strings {
                        if let Token::Word(n) = t {
                            row.variables.insert(n.clone(), Value::Str(String::new()));
                        }
                    }
                }
            }
            "integers" | "strings" => {
                let body = block(&ts, &mut i)?;
                for t in body {
                    if let Token::Word(n) = t {
                        vm.globals.insert(
                            n.clone(),
                            if directive == "integers" {
                                Value::Int(0)
                            } else {
                                Value::Str(String::new())
                            },
                        );
                    }
                }
            }
            "function" => {
                let n = symbol(block(&ts, &mut i)?)?;
                let body = block(&ts, &mut i)?.to_vec();
                vm.functions.insert(n, body);
            }
            // Macros live in their own namespace in BibTeX (for .bib strings only).
            "macro" => {
                block(&ts, &mut i)?;
                block(&ts, &mut i)?;
            }
            "read" => {}
            "execute" => {
                let body = block(&ts, &mut i)?;
                vm.current = None;
                vm.run(body, 0)?;
                vm.empty_stack();
            }
            "iterate" | "reverse" => {
                let body = block(&ts, &mut i)?;
                let mut order = vm.order.clone();
                if directive == "reverse" {
                    order.reverse();
                }
                for index in order {
                    vm.current = Some(index);
                    vm.run(body, 0)?;
                    vm.empty_stack();
                }
                vm.current = None;
            }
            "sort" => {
                // Equal keys keep the citation order, also after another SORT.
                let rows = &vm.rows;
                vm.order
                    .sort_by_key(|i| match rows[*i].variables.get("sort.key$") {
                        Some(Value::Str(s)) => (s.clone(), *i),
                        _ => (String::new(), *i),
                    });
            }
            _ => {
                vm.problem(&format!("has no command '{directive}'"));
                while i < ts.len() && ts[i] != Token::Blank {
                    i += 1;
                }
            }
        }
    }
    Ok((vm.output, vm.warnings))
}
pub(super) fn macros(style: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    if let Ok(ts) = tokens(style, &mut 0, false) {
        let mut i = 0;
        while i < ts.len() {
            if let Token::Word(ref n) = ts[i] {
                if n == "macro" {
                    i += 1;
                    if let Ok(name) = block(&ts, &mut i).and_then(symbol) {
                        if let Ok(body) = block(&ts, &mut i) {
                            if let Some(Token::Str(s)) = body.first() {
                                out.insert(name, s.clone());
                            }
                        }
                    }
                    continue;
                }
            }
            i += 1;
        }
    }
    out
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn custom_program_and_builtins() {
        let entry = Entry {
            kind: "article".into(),
            key: "doe".into(),
            fields: BTreeMap::from([
                ("author".into(), "Jane Doe".into()),
                ("title".into(), "My TITLE".into()),
            ]),
        };
        let program = r#"ENTRY {author title year} {count} {sortlabel} INTEGERS {i} STRINGS {s} FUNCTION {one} { title "t" change.case$ write$ newline$ author #1 "{ll}, {f.}" format.name$ write$ newline$ year missing$ { "MISSING" write$ } { "wrong" write$ } if$ #2 'count := count int.to.str$ write$ } READ ITERATE {one}"#;
        let (out, w) = render(program, &[entry]).unwrap();
        assert_eq!(out, "My title\nDoe, J.\nMISSING2");
        assert!(w.is_empty());
    }
    #[test]
    fn loop_sort_reverse() {
        let entries = vec![
            Entry {
                kind: "misc".into(),
                key: "b".into(),
                fields: BTreeMap::new(),
            },
            Entry {
                kind: "misc".into(),
                key: "a".into(),
                fields: BTreeMap::new(),
            },
        ];
        let program = r#"ENTRY {} {} {} INTEGERS {n} FUNCTION {key} {cite$ 'sort.key$ :=} FUNCTION {out} { cite$ write$ } READ ITERATE {key} SORT ITERATE {out} REVERSE {out} EXECUTE { #0 'n := { n #3 < } { n #1 + 'n := } while$ n int.to.str$ write$ }"#;
        assert_eq!(render(program, &entries).unwrap().0, "abba3");
        let program = r#"ENTRY {} {} {} FUNCTION {key} {cite$ 'sort.key$ :=} FUNCTION {same} {"" 'sort.key$ :=} FUNCTION {out} { cite$ write$ } READ ITERATE {key} SORT ITERATE {same} SORT ITERATE {out}"#;
        assert_eq!(render(program, &entries).unwrap().0, "ba");
    }

    // The expected names and labels come from BibTeX 0.99d.
    #[test]
    fn names_split_like_bibtex() {
        for (name, parts, short) in [
            (r"Paul Erd{\H o}s", r"[Paul][][Erd{\H o}s][]", r"P.~Erd{\H o}s E"),
            (r"Ahmet {\c C}elik", r"[Ahmet][][{\c C}elik][]", r"A.~{\c C}elik {\c C}"),
            (r"Fran{\c c}ois Chollet", r"[Fran{\c c}ois][][Chollet][]", "F.~Chollet C"),
            ("John {Van Dyke}", "[John][][{Van Dyke}][]", "J.~{Van Dyke} V"),
            (r"{\'A}lvarez, Jos{\'e}", r"[Jos{\'e}][][{\'A}lvarez][]", r"J.~{\'A}lvarez {\'A}"),
            ("{Research Group}", "[][][{Research Group}][]", "{Research Group} R"),
            ("{Abbott}, B.~P.", "[B.~P.][][{Abbott}][]", "B.~P. {Abbott} A"),
            ("d'Inverno, Ray", "[Ray][][d'Inverno][]", "R.~d'Inverno d"),
            ("al-Khalili, Jim", "[Jim][al][Khalili][]", "J.~al~Khalili aK"),
            ("bell hooks", "[][bell][hooks][]", "bell hooks bh"),
            ("others", "[][][others][]", "others o"),
            (r"Jean-Paul de la Vall{\'e}e Poussin", r"[Jean-Paul][de~la][Vall{\'e}e~Poussin][]", r"J.-P. de~la Vall{\'e}e~Poussin dlVP"),
            ("von Last, Jr, First", "[First][von][Last][Jr]", "F.~von Last, Jr vL"),
        ] {
            assert_eq!(format_name(name, 1, "[{ff}][{vv}][{ll}][{jj}]").unwrap(), parts, "{name}");
            assert_eq!(format_name(name, 1, "{f.~}{vv~}{ll}{, jj} {v{}}{l{}}").unwrap(), short, "{name}");
        }
        assert!(format_name("Smith, John and others", 2, "{ll}").unwrap() == "others");
    }
    #[test]
    fn commands_count_and_sort_as_in_bibtex() {
        assert_eq!(purify(r"{\AA}str{\'o}m Garc{\'\i}a {\OE}"), "Astrom Garcia OE");
        assert_eq!(purify(r"{\v S}ime {\c C}elik-Erd\H{o}s"), "Sime Celik ErdHos");
        assert_eq!(purify(r"\emph{In} {\it vitro-A}~B"), "emphIn vitroA B");
        assert_eq!(purify(r"\AA ngstrom {{\v S}x} {\ss y-z{a b}} q"), "AA ngstrom v Sx ssyzab q");
        for (text, expected) in [
            (r"{\etalchar{+}}", 778),
            (r"{\'A}", 750),
            (r"{\AA}", 750),
            (r"{\ss}{\ae}{\oe}{\AE}{\OE}", 3917),
            (r"{\o}{\O}{\l}{\L}{\aa}{\i}{\j}", 3265),
            (r"{\relax Ch}", 1278),
            (r"{\v{S}}x", 1084),
            (r"{A}b", 2306),
            (r"a~b c", 2278),
            (r"{\'{\i}}", 278),
            (r"\'A", 1528),
        ] {
            assert_eq!(width(text), expected, "{text}");
        }
    }
    // The expected text comes from BibTeX 0.99d.
    #[test]
    fn mistakes_of_a_style_are_passed_over_as_in_bibtex() {
        let entry = |key: &str| Entry { kind: "book".into(), key: key.into(), fields: BTreeMap::from([("title".into(), "T".into()), ("isbn".into(), "I".into())]) };
        let head = "n%% a letter too many\n%\n\nENTRY {title note} {} {} INTEGERS {i} STRINGS {s}\n\n";
        for (body, expected) in [
            // An empty stack, a missing field and values of a wrong type give nothing.
            ("title * \"a\" * write$", "a"),
            ("\"x\" note * write$ \"b\" write$", "b"),
            ("#1 \"x\" + int.to.str$ write$", "0"),
            ("\"x\" #2 =  note note = + int.to.str$ write$", "0"),
            ("\"s\" 's := #3 's := note 's := s write$", "s"),
            ("\"c\" write$ if$ pop$ \"d\" write$", "cd"),
            ("title {\"y\" write$} {\"n\" write$} if$ \"e\" write$", "e"),
            ("title #2 #1 text.prefix$ \"-\" * write$", "-"),
            // So do names that the style does not declare.
            ("\"f\" is.kanji.str$ isbn write$", "f"),
            // Behind the end of a list of names stands the last one.
            ("\"Ann Abel and Bo Berg\" #3 \"{ll}\" format.name$ write$", "Berg"),
            ("\"\" #1 \"{ll}-\" format.name$ write$", "-"),
            ("\"Ann Abel\" #0 \"{ll}-\" format.name$ write$", "-"),
        ] {
            let style = format!("{head}FUNCTION {{f}}\n\n{{ {body} }}\n\nREAD\n\nITERATE {{f}}\n\n\\endinput\n%% end \n");
            let (text, warnings) = render(&style, &[entry("a")]).unwrap();
            assert_eq!(text, expected, "{body}");
            assert!(warnings.iter().any(|warning| warning.contains("no command '\\endinput'")), "{warnings:?}");
        }
        // What one entry leaves on the stack is not there for the next one.
        let style = format!("{head}FUNCTION {{f}} {{ cite$ \"a\" = {{ \"left\" }} {{ write$ \"|\" write$ }} if$ }} READ ITERATE {{f}}");
        assert_eq!(render(&style, &[entry("a"), entry("b")]).unwrap().0, "|");
        assert_eq!(format_name("Ann Abel", i64::MIN, "{ll}-").unwrap(), "-");
    }

    #[test]
    fn a_long_list_may_take_longer_than_a_short_one() {
        let program = "ENTRY {} {} {} INTEGERS {i} FUNCTION {f} { #3000 'i := { i #0 > } { i #1 - 'i := } while$ } READ ITERATE {f}";
        let entry = Entry { kind: "book".into(), key: "k".into(), fields: BTreeMap::new() };
        assert!(render(program, &vec![entry.clone(); 300]).is_ok());
        let endless = program.replace("i #1 -", "i");
        assert!(render(&endless, &[entry]).unwrap_err().contains("limit"));
    }

    #[test]
    fn top_is_no_problem_of_the_document() {
        let program = r#"ENTRY {} {} {} FUNCTION {out} { "-- style version 1" top$ "text" write$ } READ EXECUTE {out}"#;
        assert_eq!(render(program, &[]).unwrap(), ("text".into(), Vec::new()));
    }

    #[test]
    fn change_case_follows_bibtex() {
        for (input, mode, expected) in [
            ("3D Reconstruction of Things", "t", "3d reconstruction of things"),
            ("Zur {\\\"U}bung Macht", "t", "Zur {\\\"u}bung macht"),
            ("{\\\"U}ber Alles: {\\\"U}ber", "t", "{\\\"U}ber alles: {\\\"U}ber"),
            ("Foo:Bar Baz: Qux", "t", "Foo:bar baz: Qux"),
            ("Zur Übung {\\AA}ngstr{\\\"O}m {\\O}l", "t", "Zur Übung {\\aa}ngstr{\\\"o}m {\\o}l"),
            ("{\\ss} and {\\o} {BERT}", "u", "{SS} AND {\\O} {BERT}"),
        ] {
            assert_eq!(change_case(input, mode), expected, "{input}");
        }
    }
    #[test]
    fn abbreviated_names_keep_hyphens_and_ties() {
        let names = "Chang, Ming-Wei and Jean-Paul Sartre and Kim, Hyun~Woo and Zola, {\\'{E}}mile";
        let abbrv = "{f.~}{vv~}{ll}{, jj}";
        let plain = "{ff~}{vv~}{ll}{, jj}";
        assert_eq!(format_name(names, 1, abbrv).unwrap(), "M.-W. Chang");
        assert_eq!(format_name(names, 2, abbrv).unwrap(), "J.-P. Sartre");
        assert_eq!(format_name(names, 3, abbrv).unwrap(), "H.~W. Kim");
        assert_eq!(format_name(names, 4, abbrv).unwrap(), "{\\'{E}}.~Zola");
        assert_eq!(format_name(names, 1, plain).unwrap(), "Ming-Wei Chang");
        assert_eq!(format_name(names, 3, plain).unwrap(), "Hyun~Woo Kim");
    }
    #[test]
    fn deeply_nested_style_blocks_return_error() {
        let deep = "{".repeat(50_000);
        let err = render(&deep, &[]).unwrap_err();
        assert!(err.contains("nesting limit"), "{err}");
        assert!(macros(&deep).is_empty());
    }
    #[test]
    fn substring_clamps_huge_counts_without_hanging() {
        let program = r#"
            ENTRY {} {} {}
            FUNCTION {out} {
                "abc" #1 #100000000000 substring$ write$
                "|" write$
                "abc" #-1 #100000000000 substring$ write$
                "|" write$
                "abc" #10 #100000000000 substring$ write$
                "|" write$
                "abc" #-10 #100000000000 substring$ write$
            }
            READ
            EXECUTE {out}
        "#;
        assert_eq!(render(program, &[]).unwrap(), ("abc|abc||".into(), Vec::new()));
    }
    #[test]
    fn sort_prefix_ties_type_and_macro_namespace_match_bibtex() {
        // R19L-34: case-sensitive sort.key$ ('Z' < 'a' in ASCII).
        let entries = vec![
            Entry { kind: "article".into(), key: "kim2020attack".into(), fields: BTreeMap::new() },
            Entry { kind: "article".into(), key: "kim2020Zeta".into(), fields: BTreeMap::new() },
        ];
        let prog = r#"ENTRY {} {} {} FUNCTION {k} { cite$ 'sort.key$ := } FUNCTION {o} { cite$ " " * write$ } READ ITERATE {k} SORT ITERATE {o}"#;
        assert_eq!(render(prog, &entries).unwrap().0, "kim2020Zeta kim2020attack ");

        // R19L-35: text.prefix$ counts UTF-8 bytes without splitting a scalar value.
        assert_eq!(text_prefix("홍길동", 3), "홍");
        assert_eq!(text_prefix("홍길동", 2), "홍");
        assert_eq!(text_prefix("Hong", 3), "Hon");

        // R19L-36: ties in format.name$ and empty type$ for unknown entry types.
        assert_eq!(format_name("A. B. Kim", 1, "{f.~~}{ll}").unwrap(), "A.~B.~Kim");
        let unknown = vec![Entry { kind: "strange".into(), key: "k".into(), fields: BTreeMap::new() }];
        let prog = r#"ENTRY {} {} {} FUNCTION {article} { type$ write$ } FUNCTION {default.type} { "[" type$ * "]" * write$ } READ ITERATE {call.type$}"#;
        assert_eq!(render(prog, &unknown).unwrap().0, "[]");

        // R19L-69: MACRO does not shadow a style's own string variable.
        let prog = r#"ENTRY {} {} {} STRINGS { sep } MACRO {sep} {"Sept."} FUNCTION {init} { ", " 'sep := sep write$ } READ EXECUTE {init}"#;
        assert_eq!(render(prog, &[]).unwrap().0, ", ");
        assert_eq!(macros(prog).get("sep").map(String::as_str), Some("Sept."));
    }

    #[test]
    fn consecutive_name_separators_keep_first_like_bibtex() {
        let abbrv = "{f.~}{vv~}{ll}{, jj}";
        let plain = "{ff~}{vv~}{ll}{, jj}";
        assert_eq!(format_name("{Chen}, Y. -J.", 1, abbrv).unwrap(), "Y.~J. {Chen}");
        assert_eq!(format_name("{Loison}, J. -C.", 1, abbrv).unwrap(), "J.~C. {Loison}");
        assert_eq!(format_name("{Chen}, Y.-J.", 1, abbrv).unwrap(), "Y.-J. {Chen}");
        assert_eq!(format_name("{Chen}, A.-~B.", 1, abbrv).unwrap(), "A.-B. {Chen}");
        assert_eq!(format_name("{Chen}, A.~-B.", 1, abbrv).unwrap(), "A.~B. {Chen}");
        assert_eq!(format_name("Alexander -Paul George Sartre", 1, plain).unwrap(), "Alexander Paul~George Sartre");
        assert_eq!(format_name("Alexander~ Paul George Sartre", 1, plain).unwrap(), "Alexander~Paul~George Sartre");
        assert_eq!(format_name("Alexander- Paul George Sartre", 1, plain).unwrap(), "Alexander-Paul~George Sartre");
        assert_eq!(format_name("John Smith -Jones", 1, abbrv).unwrap(), "J.~S. Jones");
        assert_eq!(format_name("John Smith- Jones", 1, abbrv).unwrap(), "J.~Smith-Jones");
    }
}
