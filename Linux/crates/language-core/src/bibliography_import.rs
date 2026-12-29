//! Port of `Packages/TexCore/Sources/LanguageCore/BibliographyImport.swift` —
//! DOI/arXiv/ISBN lookups turned into BibTeX entries, Better BibTeX picks,
//! and citation insertion that respects natbib/biblatex and never nests a
//! cite command. Keep both files identical for parity.

use std::collections::BTreeSet;
use std::ops::Range;
use std::path::{Path, PathBuf};

use crate::{BibTeXEntry, CompletionContextDetector, LanguageIndex};

const BIBTEX: &str = "application/x-bibtex";
const ARXIV_DOI_PREFIX: &str = "10.48550/arXiv.";
const STOP_WORDS: &[&str] = &["a", "an", "the", "on", "of", "in", "for", "and", "to"];
/// Fields that hold links or paths: entities are decoded but `&` stays bare.
const VERBATIM_FIELDS: &[&str] = &["url", "doi", "eprint", "file"];

/// What the user typed into "Add Reference": a DOI, an arXiv id without its
/// version suffix, or an ISBN as typed (digits, uppercase `X`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReferenceIdentifier {
    Doi(String),
    Arxiv(String),
    Isbn(String),
}

impl ReferenceIdentifier {
    pub fn parse(input: &str) -> Option<Self> {
        let input = input.trim();
        parse_doi(input)
            .map(Self::Doi)
            .or_else(|| parse_arxiv(input).map(Self::Arxiv))
            .or_else(|| parse_isbn(input).map(Self::Isbn))
    }

    /// The DOI the lookup resolves (arXiv ids through DataCite); none for ISBNs.
    pub fn doi(&self) -> Option<String> {
        match self {
            Self::Doi(doi) => Some(doi.clone()),
            Self::Arxiv(id) => Some(format!("{ARXIV_DOI_PREFIX}{id}")),
            Self::Isbn(_) => None,
        }
    }

    /// `(url, accept)` of the one GET that fetches the record.
    pub fn request(&self) -> (String, &'static str) {
        match self {
            Self::Isbn(isbn) => (
                format!("https://openlibrary.org/api/books?bibkeys=ISBN:{isbn}&format=json&jscmd=data"),
                "application/json",
            ),
            _ => (format!("https://doi.org/{}", percent_encoded(&self.doi().unwrap_or_default())), BIBTEX),
        }
    }
}

pub struct BibliographyImport;

impl BibliographyImport {
    pub const ZOTERO_PROBE_URL: &'static str = "http://127.0.0.1:23119/better-bibtex/cayw?probe=true";
    pub const ZOTERO_PICK_URL: &'static str =
        "http://127.0.0.1:23119/better-bibtex/cayw?format=translate&translator=bibtex&minimize=true";
    /// The largest lookup or Zotero response accepted, in bytes.
    pub const MAX_RESPONSE_BYTES: usize = 2_000_000;

    /// Where imported references go, and whether the document declares that
    /// file: the first `linked` .bib by path string, else the first
    /// `declared` one (created on import), else `references.bib` beside
    /// `main`, which the document does not name yet.
    pub fn import_target(main: &Path, linked: &[PathBuf], declared: Option<PathBuf>) -> (PathBuf, bool) {
        match linked.iter().min_by(|a, b| a.as_os_str().cmp(b.as_os_str())).cloned().or(declared) {
            Some(url) => (url, true),
            None => (main.with_file_name("references.bib"), false),
        }
    }

    /// `(key, entry)` for a lookup response: doi.org BibTeX (DOI, arXiv) or
    /// Open Library JSON (ISBN), re-keyed `<family><year><word>` so it is
    /// unique among `existing_keys`. None when the response holds no record.
    pub fn imported_entry(
        response: &str,
        id: &ReferenceIdentifier,
        existing_keys: &BTreeSet<String>,
    ) -> Option<(String, String)> {
        let (entry_type, fields) = match id {
            ReferenceIdentifier::Isbn(isbn) => ("book".to_string(), open_library_fields(response, isbn)?),
            _ if response.trim_start().starts_with('{') => csl_json_entry(response)?,
            _ => {
                let (entry_type, fields) = bibtex_fields(&decode_entities(response))?;
                let fields = fields
                    .into_iter()
                    .filter_map(|(name, value)| {
                        if VERBATIM_FIELDS.contains(&name.as_str()) {
                            return Some((name, value));
                        }
                        let formatted = convert_paired_html_tags(&escape_specials(&value));
                        if name == "author" || name == "editor" {
                            let cleaned = clean_name_list_field(&formatted)?;
                            return Some((name, cleaned));
                        }
                        Some((name, formatted))
                    })
                    .collect();
                (entry_type, fields)
            }
        };
        let value = |name: &str| fields.iter().find(|(n, _)| n == name).map(|(_, v)| plain(v));
        let key = unique_key(citation_key(value("author"), value("year"), value("title")), existing_keys);
        let body: Vec<String> = fields.iter().map(|(name, value)| format!("\n  {name} = {value}")).collect();
        Some((key.clone(), format!("@{entry_type}{{{key},{}\n}}", body.join(","))))
    }

    /// The key of the first entry in `bib` whose `doi` field is `doi`,
    /// ignoring case — importing a reference already there just cites it.
    pub fn key_for_doi(bib: &str, doi: &str) -> Option<String> {
        LanguageIndex::bibliography_entries(bib)
            .into_iter()
            .find(|entry| {
                bibtex_fields(entry_text(bib, entry)).is_some_and(|(_, fields)| {
                    fields.iter().any(|(name, value)| name == "doi" && field_doi(value).eq_ignore_ascii_case(doi))
                })
            })
            .map(|entry| entry.key)
    }

    /// The DOI of the entry `key` in `bib`, as `field_doi` reads it.
    pub fn doi_for_key(bib: &str, key: &str) -> Option<String> {
        let entries = LanguageIndex::bibliography_entries(bib);
        let entry = entries.iter().find(|entry| entry.key == key)?;
        let (_, fields) = bibtex_fields(entry_text(bib, entry))?;
        fields.iter().find(|(name, _)| name == "doi").and_then(|(_, value)| parse_doi(&field_doi(value)))
    }

    /// A Better BibTeX pick: every picked key in order, and the source text
    /// of the entries whose key is not in `existing_keys`.
    pub fn zotero_entries(bibtex: &str, existing_keys: &BTreeSet<String>) -> (Vec<String>, Vec<String>) {
        let entries = LanguageIndex::bibliography_entries(bibtex);
        let new_entries = entries
            .iter()
            .filter(|entry| !existing_keys.contains(&entry.key))
            .map(|entry| entry_text(bibtex, entry).to_string())
            .collect();
        (entries.into_iter().map(|entry| entry.key).collect(), new_entries)
    }

    /// `bib` with `entries` appended, one blank line between entries, in
    /// `bib`'s line ending (CRLF when it has any).
    pub fn appending(entries: &[String], bib: &str) -> String {
        let separator = match bib {
            "" => "",
            _ if bib.ends_with('\n') => "\n",
            _ => "\n\n",
        };
        let tail = format!("{separator}{}\n", entries.join("\n\n")).replace("\r\n", "\n");
        let tail = if bib.contains("\r\n") { tail.replace('\n', "\r\n") } else { tail };
        format!("{bib}{tail}")
    }

    /// The UTF-16 range to replace, and its text, to cite `keys` at the
    /// caret. Inside a cite command the keys join its list (at the caret in
    /// the key group, at the group's end from an optional argument) with
    /// the commas it needs, keeping everything typed; elsewhere a new
    /// `\autocite` (biblatex), `\citep` (natbib) or `\cite` goes in.
    pub fn citation_insertion(
        source: &str,
        caret_utf16_offset: usize,
        keys: &[String],
        packages: &BTreeSet<String>,
    ) -> (Range<usize>, String) {
        let mut fresh: Vec<&str> = Vec::new();
        match CompletionContextDetector::citation_group_caret(source, caret_utf16_offset) {
            Some(caret) => {
                let units: Vec<u16> = source.encode_utf16().collect();
                // Keys already in the group (from its `{` to its `}`) are not cited twice.
                let open = units[..caret].iter().rposition(|&u| u == u16::from(b'{')).map_or(0, |i| i + 1);
                let close = units[caret..].iter().position(|&u| u == u16::from(b'}')).map_or(units.len(), |i| caret + i);
                let group = String::from_utf16_lossy(&units[open..close]);
                let present: BTreeSet<&str> = group.split(',').map(str::trim).collect();
                for key in keys {
                    if !present.contains(key.as_str()) && !fresh.contains(&key.as_str()) {
                        fresh.push(key);
                    }
                }
                if fresh.is_empty() {
                    return (caret..caret, String::new());
                }
                let joined = fresh.join(",");
                let is_space = |unit: &&u16| matches!(**unit, 0x20 | 0x09 | 0x0a | 0x0d);
                let is_delim_or_space = |u: u16| {
                    matches!(u, 0x20 | 0x09 | 0x0a | 0x0d)
                        || u == u16::from(b'{')
                        || u == u16::from(b'}')
                        || u == u16::from(b',')
                };
                // Never split an existing key in half: move to the end of the current key.
                let mut insert_at = caret;
                if insert_at > open
                    && insert_at < close
                    && !is_delim_or_space(units[insert_at - 1])
                    && !is_delim_or_space(units[insert_at])
                {
                    while insert_at < close && !is_delim_or_space(units[insert_at]) {
                        insert_at += 1;
                    }
                }
                let before = units[..insert_at].iter().rev().find(|u| !is_space(u));
                let after = units[insert_at..].iter().find(|u| !is_space(u));
                let lead = before.is_some_and(|&u| u != u16::from(b'{') && u != u16::from(b','));
                let trail = after.is_some_and(|&u| u != u16::from(b'}') && u != u16::from(b','));
                let comma = |needed: bool| if needed { "," } else { "" };
                (insert_at..insert_at, format!("{}{joined}{}", comma(lead), comma(trail)))
            }
            None => {
                let caret = caret_utf16_offset;
                for key in keys {
                    if !fresh.contains(&key.as_str()) {
                        fresh.push(key);
                    }
                }
                let joined = fresh.join(",");
                let command = if packages.contains("biblatex") {
                    "autocite"
                } else if packages.contains("natbib") {
                    "citep"
                } else {
                    "cite"
                };
                (caret..caret, format!("\\{command}{{{joined}}}"))
            }
        }
    }
}

fn strip_prefix_ignoring_case<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    text.get(..prefix.len())
        .filter(|head| head.eq_ignore_ascii_case(prefix))
        .map(|_| &text[prefix.len()..])
}

fn all_digits(text: &str) -> bool {
    text.bytes().all(|b| b.is_ascii_digit())
}

/// What follows `host` (one of `hosts`) in `input`, after an optional
/// `http(s)://`, ignoring case.
fn url_path<'a>(input: &'a str, hosts: &[&str]) -> Option<&'a str> {
    let rest = ["https://", "http://"]
        .iter()
        .find_map(|scheme| strip_prefix_ignoring_case(input, scheme))
        .unwrap_or(input);
    hosts.iter().find_map(|host| strip_prefix_ignoring_case(rest, host))
}

/// `10.\d{4,9}/\S+` after an optional `doi:` (any case, spaces allowed
/// after it) or doi.org URL prefix (scheme and `www.`/`dx.` optional); a URL's
/// percent-escapes are decoded.
fn parse_doi(input: &str) -> Option<String> {
    let url = url_path(input, &["doi.org/", "www.doi.org/", "dx.doi.org/"]);
    let body = strip_prefix_ignoring_case(input, "doi:").map(str::trim_start).or(url).unwrap_or(input);
    let registrant = body.strip_prefix("10.")?;
    let digits = registrant.bytes().take_while(u8::is_ascii_digit).count();
    let suffix = registrant[digits..].strip_prefix('/')?;
    // A copied link is already percent-encoded; `request` encodes once.
    ((4..=9).contains(&digits) && !suffix.is_empty() && !suffix.contains(char::is_whitespace))
        .then(|| url.and_then(percent_decoded).unwrap_or_else(|| body.to_string()))
}

/// `text` with its `%XX` escapes decoded. None when an escape is malformed
/// or the bytes are not UTF-8.
pub fn percent_decoded(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let hex = text.get(index + 1..index + 3).filter(|hex| hex.bytes().all(|b| b.is_ascii_hexdigit()))?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// New-style `\d{4}.\d{4,5}` or old-style `archive(.XX)/\d{7}` ids after an
/// optional `arXiv:` or arxiv.org abs/pdf URL prefix (scheme and `www.`
/// optional), without the `vN` suffix.
fn parse_arxiv(input: &str) -> Option<String> {
    let url = url_path(input, &["arxiv.org/abs/", "arxiv.org/pdf/", "www.arxiv.org/abs/", "www.arxiv.org/pdf/"]);
    let body = match url {
        Some(rest) => rest.strip_suffix(".pdf").unwrap_or(rest),
        None => strip_prefix_ignoring_case(input, "arXiv:").unwrap_or(input),
    };
    let id = match body.rfind('v') {
        Some(v) if v + 1 < body.len() && all_digits(&body[v + 1..]) => &body[..v],
        _ => body,
    };
    let new_style = id.split_once('.').is_some_and(|(year_month, number)| {
        year_month.len() == 4 && all_digits(year_month) && (4..=5).contains(&number.len()) && all_digits(number)
    });
    let old_style = id.split_once('/').is_some_and(|(archive, number)| {
        let (name, class) = archive.split_once('.').unwrap_or((archive, "XX"));
        !name.is_empty()
            && name.bytes().all(|b| b.is_ascii_lowercase() || b == b'-')
            && class.len() == 2
            && class.bytes().all(|b| b.is_ascii_uppercase())
            && number.len() == 7
            && all_digits(number)
    });
    (new_style || old_style).then(|| id.to_string())
}

/// ISBN-10 or ISBN-13 with a valid checksum, after an optional `ISBN`,
/// `ISBN-10` or `ISBN-13` prefix (and `:`) and without spaces and hyphens.
fn parse_isbn(input: &str) -> Option<String> {
    let body = input.strip_prefix("ISBN").map_or(input, |rest| {
        let rest = rest.strip_prefix("-10").or_else(|| rest.strip_prefix("-13")).unwrap_or(rest);
        rest.strip_prefix(':').unwrap_or(rest)
    });
    valid_isbn(&body.chars().filter(|c| *c != ' ' && *c != '-').collect::<String>())
}

fn valid_isbn(candidate: &str) -> Option<String> {
    let isbn = candidate.to_ascii_uppercase();
    let digits: Vec<u32> = isbn
        .chars()
        .map(|c| if c == 'X' { 10 } else { c.to_digit(10).unwrap_or(99) })
        .collect();
    let valid = match digits.len() {
        10 => {
            digits[..9].iter().all(|&d| d < 10)
                && digits[9] <= 10
                && digits.iter().enumerate().map(|(i, d)| (10 - i as u32) * d).sum::<u32>() % 11 == 0
        }
        13 => {
            digits.iter().all(|&d| d < 10)
                && digits.iter().enumerate().map(|(i, d)| if i % 2 == 0 { *d } else { 3 * d }).sum::<u32>() % 10 == 0
        }
        _ => false,
    };
    valid.then_some(isbn)
}

/// Crossref escapes `&<>"'` as HTML entities: decodes each once.
fn decode_entities(text: &str) -> String {
    const ENTITIES: [(&str, char); 5] =
        [("&amp;", '&'), ("&lt;", '<'), ("&gt;", '>'), ("&quot;", '"'), ("&#39;", '\'')];
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let (decoded, length) = ENTITIES
            .iter()
            .find(|(entity, _)| rest.starts_with(entity))
            .map_or(('&', 1), |(entity, c)| (*c, entity.len()));
        out.push(decoded);
        rest = &rest[length..];
    }
    out.push_str(rest);
    out
}

/// Every bare `&`, `%` and `#` with TeX's backslash before it.
fn escape_specials(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        if matches!(c, '&' | '%' | '#') && !out.ends_with('\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

const MONTH_MACROS: [&str; 12] = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];

/// `(type, [(name, value)])` of the first real `@type{key, name = value, …}`
/// (or `@type(key, …)`) in `text`, skipping `%` line comments and `@string`,
/// `@preamble`, and `@comment` blocks: names lowercased, values as written.
/// Fields that are empty, whose name is not `[A-Za-z][A-Za-z0-9_:-]*` or whose
/// value has unbalanced braces are dropped. None unless the entry closes cleanly.
fn bibtex_fields(text: &str) -> Option<(String, Vec<(String, String)>)> {
    let bytes = text.as_bytes();
    let mut cursor = 0usize;
    while cursor < bytes.len() {
        if bytes[cursor] == b'%' {
            while cursor < bytes.len() && bytes[cursor] != b'\n' && bytes[cursor] != b'\r' {
                cursor += 1;
            }
            continue;
        }
        if bytes[cursor] != b'@' {
            cursor += 1;
            continue;
        }
        let mut index = cursor + 1;
        let type_start = index;
        while index < bytes.len() && bytes[index].is_ascii_alphabetic() {
            index += 1;
        }
        let entry_type = text[type_start..index].to_ascii_lowercase();
        while index < bytes.len() && bytes[index].is_ascii_whitespace() {
            index += 1;
        }
        if entry_type.is_empty() || index >= bytes.len() || !matches!(bytes[index], b'{' | b'(') {
            cursor = index;
            continue;
        }
        let opening = bytes[index];
        let closing = if opening == b'{' { b'}' } else { b')' };
        if matches!(entry_type.as_str(), "string" | "preamble" | "comment") {
            cursor = balanced_block_end(bytes, index + 1, opening)?;
            continue;
        }
        let body = &text[index + 1..];
        let body_bytes = body.as_bytes();
        let key_end = body_bytes
            .iter()
            .position(|&b| b == b',' || b == closing)
            .filter(|&i| body_bytes[i] == b',')?;
        let (mut brace_depth, mut paren_depth, mut quoted) = (0usize, 0usize, false);
        let mut start = key_end + 1;
        let mut segments = Vec::new();
        let mut i = start;
        while i < body_bytes.len() {
            match body_bytes[i] {
                b'\\' => i += 1,
                b'"' if brace_depth == 0 => quoted = !quoted,
                b'{' if !quoted => brace_depth += 1,
                b'}' if !quoted => {
                    if opening == b'{' && brace_depth == 0 {
                        break;
                    }
                    brace_depth = brace_depth.saturating_sub(1);
                }
                b'(' if !quoted && opening == b'(' && brace_depth == 0 => paren_depth += 1,
                b')' if !quoted && opening == b'(' && brace_depth == 0 => {
                    if paren_depth == 0 {
                        break;
                    }
                    paren_depth -= 1;
                }
                b',' if brace_depth == 0 && paren_depth == 0 && !quoted => {
                    segments.push(&body[start..i]);
                    start = i + 1;
                }
                _ => {}
            }
            i += 1;
        }
        if i >= body_bytes.len() {
            return None;
        }
        segments.push(&body[start..i]);
        let valid_name = |name: &str| {
            name.starts_with(|c: char| c.is_ascii_alphabetic())
                && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"_:-".contains(&b))
        };
        let fields = segments
            .into_iter()
            .filter_map(|segment| {
                let (name, value) = segment.split_once('=')?;
                let (name, value) = (name.trim(), value.trim());
                let inner = [('{', '}'), ('"', '"')]
                    .iter()
                    .find_map(|&(open, close)| value.strip_prefix(open)?.strip_suffix(close))
                    .unwrap_or(value);
                // A bare word is a macro to BibTeX, which drops the field when it
                // is undefined (Crossref sends `month=July`).
                let macro_or_number = all_digits(value) || MONTH_MACROS.contains(&value.to_ascii_lowercase().as_str());
                let written = if inner.len() == value.len() && !macro_or_number { format!("{{{value}}}") } else { value.to_string() };
                (valid_name(name) && balanced_braces(value) && !inner.trim().is_empty())
                    .then(|| (name.to_ascii_lowercase(), written))
            })
            .collect();
        return Some((entry_type, fields));
    }
    None
}

/// Byte index just past the matching `closing` delimiter (`}` or `)`) of a
/// skipped `@string`/`@preamble`/`@comment` block starting at `start`
/// (immediately after `opening`), respecting escapes, quoted strings, and
/// nested `{…}` / `(…)` groups.
fn balanced_block_end(bytes: &[u8], start: usize, opening: u8) -> Option<usize> {
    let (mut brace_depth, mut paren_depth, mut quoted) = (0usize, 0usize, false);
    let mut i = start;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => {
                i = (i + 2).min(bytes.len());
                continue;
            }
            b'"' if brace_depth == 0 => quoted = !quoted,
            b'{' if !quoted => brace_depth += 1,
            b'}' if !quoted => {
                if opening == b'{' && brace_depth == 0 {
                    return Some(i + 1);
                }
                brace_depth = brace_depth.saturating_sub(1);
            }
            b'(' if !quoted && opening == b'(' && brace_depth == 0 => paren_depth += 1,
            b')' if !quoted && opening == b'(' && brace_depth == 0 => {
                if paren_depth == 0 {
                    return Some(i + 1);
                }
                paren_depth -= 1;
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// The Open Library `jscmd=data` record for `isbn` as `@book` fields.
fn open_library_fields(response: &str, isbn: &str) -> Option<Vec<(String, String)>> {
    let json: serde_json::Value = serde_json::from_str(response).ok()?;
    let record = json.get(format!("ISBN:{isbn}"))?.as_object()?;
    let names = |key: &str| -> Vec<&str> {
        record
            .get(key)
            .and_then(|list| list.as_array())
            .map(|list| list.iter().filter_map(|item| item.get("name")?.as_str()).collect())
            .unwrap_or_default()
    };
    let text = |key: &str| record.get(key).and_then(|v| v.as_str()).map(str::to_string);
    let authors = names("authors").join(" and ");
    let pieces = [
        ("title", text("title")),
        ("author", Some(authors)),
        ("publisher", names("publishers").first().map(|s| s.to_string())),
        ("year", text("publish_date").as_deref().and_then(first_year)),
        ("isbn", Some(isbn.to_string())),
    ];
    Some(
        pieces
            .into_iter()
            .filter_map(|(name, value)| {
                let value = value.filter(|v| !v.trim().is_empty())?;
                Some((name.to_string(), format!("{{{}}}", escape_tex(&value))))
            })
            .collect(),
    )
}

fn balanced_braces(value: &str) -> bool {
    let mut depth = 0i32;
    value.chars().all(|c| {
        depth += match c {
            '{' => 1,
            '}' => -1,
            _ => 0,
        };
        depth >= 0
    }) && depth == 0
}

/// `value` with TeX's specials and braces escaped.
fn escape_tex(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        if matches!(c, '&' | '%' | '$' | '#' | '_' | '{' | '}') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// Every UTF-8 byte of `text` outside RFC 3986 unreserved characters and
/// `/` as `%XX`.
fn percent_encoded(text: &str) -> String {
    text.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' => char::from(b).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// Converts paired HTML formatting tags (`<i>…</i>`, `<em>…</em>`,
/// `<b>…</b>`, `<strong>…</strong>`, `<sub>…</sub>`, `<sup>…</sup>`,
/// `<sc>…</sc>`, `<scp>…</scp>`) to TeX equivalents. Unpaired tags such
/// as a lone `<b>` are left untouched.
fn convert_paired_html_tags(value: &str) -> String {
    if !value.contains('<') {
        return value.to_string();
    }
    const MAPPINGS: [(&str, &str); 8] = [
        ("i", "\\textit"),
        ("em", "\\textit"),
        ("b", "\\textbf"),
        ("strong", "\\textbf"),
        ("sub", "\\textsubscript"),
        ("sup", "\\textsuperscript"),
        ("scp", "\\textsc"),
        ("sc", "\\textsc"),
    ];
    let mut result = value.to_string();
    for (tag, command) in MAPPINGS {
        let open_pat = format!("<{tag}>");
        let close_pat = format!("</{tag}>");
        let mut start_search = 0;
        while start_search < result.len() {
            let lower = result.to_ascii_lowercase();
            let Some(rel_open) = lower[start_search..].find(&open_pat) else { break };
            let open_idx = start_search + rel_open;
            let content_start = open_idx + open_pat.len();
            let Some(rel_close) = lower[content_start..].find(&close_pat) else { break };
            let close_idx = content_start + rel_close;
            let end_idx = close_idx + close_pat.len();
            let inner = result[content_start..close_idx].to_string();
            let replacement = format!("{command}{{{inner}}}");
            result.replace_range(open_idx..end_idx, &replacement);
            start_search = open_idx + replacement.len();
        }
    }
    result
}

/// Drops empty names around BibTeX `and` separators in `author`/`editor`
/// fields (e.g. `{ and Prusti, T.}` -> `{Prusti, T.}`). Returns None when
/// no usable name remains.
fn clean_name_list_field(value: &str) -> Option<String> {
    let trimmed = value.trim();
    let (delim, inner) = if trimmed.len() >= 2 && trimmed.starts_with('{') && trimmed.ends_with('}') {
        (Some(('{', '}')), &trimmed[1..trimmed.len() - 1])
    } else if trimmed.len() >= 2 && trimmed.starts_with('"') && trimmed.ends_with('"') {
        (Some(('"', '"')), &trimmed[1..trimmed.len() - 1])
    } else {
        (None, trimmed)
    };
    let parts: Vec<&str> = split_bibtex_names(inner)
        .into_iter()
        .map(str::trim)
        .filter(|part| part.chars().any(char::is_alphanumeric))
        .collect();
    if parts.is_empty() {
        return None;
    }
    let joined = parts.join(" and ");
    Some(match delim {
        Some((l, r)) => format!("{l}{joined}{r}"),
        None => joined,
    })
}

/// Splits a BibTeX name list on top-level `and` keywords (case-insensitive,
/// separated from surrounding tokens by whitespace or string boundaries).
fn split_bibtex_names(text: &str) -> Vec<&str> {
    let bytes = text.as_bytes();
    let mut parts = Vec::new();
    let mut start = 0;
    let mut i = 0;
    let mut depth = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            i += 2;
            continue;
        }
        if bytes[i] == b'{' {
            depth += 1;
            i += 1;
            continue;
        }
        if bytes[i] == b'}' {
            depth = depth.saturating_sub(1);
            i += 1;
            continue;
        }
        if depth == 0
            && i + 3 <= bytes.len()
            && bytes[i..i + 3].eq_ignore_ascii_case(b"and")
            && (i == 0 || bytes[i - 1].is_ascii_whitespace())
            && (i + 3 == bytes.len() || bytes[i + 3].is_ascii_whitespace())
        {
            parts.push(&text[start..i]);
            start = i + 3;
            i += 3;
            continue;
        }
        i += 1;
    }
    parts.push(&text[start..]);
    parts
}

/// Parses a CSL-JSON object (e.g. `Accept: application/vnd.citationstyles.csl+json`
/// fallback when doi.org BibTeX omits title/author) into BibTeX fields.
fn csl_json_entry(response: &str) -> Option<(String, Vec<(String, String)>)> {
    let record: serde_json::Value = serde_json::from_str(response).ok()?;
    let obj = record.as_object()?;
    let raw_title = obj.get("title").and_then(|v| {
        v.as_str()
            .or_else(|| v.as_array().and_then(|a| a.first()).and_then(|x| x.as_str()))
    })?;
    if raw_title.trim().is_empty() {
        return None;
    }
    let bib_type = match obj.get("type").and_then(|v| v.as_str()).unwrap_or("").to_ascii_lowercase().as_str() {
        "article-journal" | "article-magazine" | "article-newspaper" | "article" => "article",
        "book" | "monograph" => "book",
        "paper-conference" => "inproceedings",
        "chapter" => "incollection",
        "thesis" => "phdthesis",
        "report" => "techreport",
        _ => "misc",
    };
    let authors: Vec<String> = obj
        .get("author")
        .and_then(|v| v.as_array())
        .into_iter()
        .flatten()
        .filter_map(|item| {
            let a = item.as_object()?;
            if let Some(lit) = a.get("literal").and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty()) {
                return Some(format!("{{{lit}}}"));
            }
            let family = a.get("family").and_then(|v| v.as_str()).map(str::trim).unwrap_or("");
            let given = a.get("given").and_then(|v| v.as_str()).map(str::trim).unwrap_or("");
            match (!family.is_empty(), !given.is_empty()) {
                (true, true) => Some(format!("{family}, {given}")),
                (true, false) => Some(family.to_string()),
                (false, true) => Some(given.to_string()),
                (false, false) => None,
            }
        })
        .collect();
    let container = obj.get("container-title").and_then(|v| {
        v.as_str()
            .or_else(|| v.as_array().and_then(|a| a.first()).and_then(|x| x.as_str()))
    });
    let year = obj
        .get("issued")
        .and_then(|v| v.get("date-parts"))
        .and_then(|v| v.as_array())
        .and_then(|a| a.first())
        .and_then(|v| v.as_array())
        .and_then(|a| a.first())
        .and_then(|v| v.as_i64().map(|n| n.to_string()).or_else(|| v.as_str().map(str::to_string)));
    let as_string = |k: &str| {
        obj.get(k).and_then(|v| {
            v.as_str()
                .map(str::to_string)
                .or_else(|| v.as_i64().map(|n| n.to_string()))
        })
    };
    let venue_key = if matches!(bib_type, "inproceedings" | "incollection") { "booktitle" } else { "journal" };
    let author_joined = (!authors.is_empty()).then(|| authors.join(" and "));
    let raw_fields: [(&str, Option<String>); 9] = [
        ("author", author_joined),
        ("title", Some(raw_title.to_string())),
        (venue_key, container.map(str::to_string)),
        ("year", year),
        ("volume", as_string("volume")),
        ("number", as_string("issue")),
        ("pages", as_string("page")),
        ("doi", as_string("DOI")),
        ("url", as_string("URL")),
    ];
    let fields: Vec<(String, String)> = raw_fields
        .into_iter()
        .filter_map(|(name, val)| {
            let val = val?;
            let trimmed = val.trim();
            if trimmed.is_empty() {
                return None;
            }
            let decoded = decode_entities(trimmed);
            let formatted = if VERBATIM_FIELDS.contains(&name) {
                decoded
            } else {
                convert_paired_html_tags(&escape_specials(&decoded))
            };
            Some((name.to_string(), format!("{{{formatted}}}")))
        })
        .collect();
    (!fields.is_empty()).then(|| (bib_type.to_string(), fields))
}

/// A field value without its braces, quotes, and TeX formatting command
/// names (`\textit{Gaia}` -> `Gaia`) for citation-key generation.
fn plain(value: &str) -> String {
    let mut stripped = value.to_string();
    for cmd in ["\\textit", "\\textbf", "\\textsubscript", "\\textsuperscript", "\\textsc", "\\emph"] {
        stripped = stripped.replace(cmd, "");
    }
    stripped.replace(['{', '}', '"'], "")
}

/// The DOI in a `doi` field: without a `https://doi.org/` and without the
/// backslashes some exporters put before `_`, `%` or `&`.
fn field_doi(value: &str) -> String {
    let text = plain(value).replace('\\', "");
    parse_doi(text.trim()).unwrap_or(text)
}

fn first_year(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    (0..bytes.len().saturating_sub(3))
        .find(|&i| bytes[i..i + 4].iter().all(u8::is_ascii_digit))
        .map(|i| text[i..i + 4].to_string())
}

/// `<family><year><word>`: the first author's family name (the
/// completion-detail rule) and the first title word that is not a stop
/// word in lowercase ASCII letters, with the year's digits between them;
/// `ref` when all three are missing.
fn citation_key(author: Option<String>, year: Option<String>, title: Option<String>) -> String {
    let family = author
        .as_deref()
        .map(|authors| {
            let first = authors.split(" and ").next().unwrap_or(authors);
            match first.split_once(',') {
                Some((family, _)) => family,
                None => first.split_whitespace().last().unwrap_or(""),
            }
        })
        .map(key_letters)
        .unwrap_or_default();
    let year: String = year.unwrap_or_default().chars().filter(char::is_ascii_digit).collect();
    let word = title
        .as_deref()
        .and_then(|title| {
            title
                .split_whitespace()
                .map(key_letters)
                .find(|word| !word.is_empty() && !STOP_WORDS.contains(&word.as_str()))
        })
        .unwrap_or_default();
    let key = format!("{family}{year}{word}");
    if key.is_empty() { "ref".to_string() } else { key }
}

fn key_letters(text: &str) -> String {
    text.chars()
        .map(fold_diacritic)
        .filter(char::is_ascii_alphabetic)
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

/// The base letter of a precomposed Latin letter with a diacritic.
/// Every precomposed Latin letter (U+00C0–U+024F, U+1E00–U+1EFF) whose
/// canonical decomposition starts with an ASCII letter, like Swift's
/// diacritic-insensitive folding; generated from Unicode data.
fn fold_diacritic(c: char) -> char {
    const FOLDS: [(&str, char); 25] = [
        ("ÀÁÂÃÄÅàáâãäåĀāĂăĄąǍǎǞǟǠǡǺǻȀȁȂȃȦȧḀḁẠạẢảẤấẦầẨẩẪẫẬậẮắẰằẲẳẴẵẶặ", 'a'),
        ("ḂḃḄḅḆḇ", 'b'),
        ("ÇçĆćĈĉĊċČčḈḉ", 'c'),
        ("ĎďḊḋḌḍḎḏḐḑḒḓ", 'd'),
        ("ÈÉÊËèéêëĒēĔĕĖėĘęĚěȄȅȆȇȨȩḔḕḖḗḘḙḚḛḜḝẸẹẺẻẼẽẾếỀềỂểỄễỆệ", 'e'),
        ("Ḟḟ", 'f'),
        ("ĜĝĞğĠġĢģǦǧǴǵḠḡ", 'g'),
        ("ĤĥȞȟḢḣḤḥḦḧḨḩḪḫẖ", 'h'),
        ("ÌÍÎÏìíîïĨĩĪīĬĭĮįİǏǐȈȉȊȋḬḭḮḯỈỉỊị", 'i'),
        ("Ĵĵǰ", 'j'),
        ("ĶķǨǩḰḱḲḳḴḵ", 'k'),
        ("ĹĺĻļĽľḶḷḸḹḺḻḼḽ", 'l'),
        ("ḾḿṀṁṂṃ", 'm'),
        ("ÑñŃńŅņŇňǸǹṄṅṆṇṈṉṊṋ", 'n'),
        ("ÒÓÔÕÖòóôõöŌōŎŏŐőƠơǑǒǪǫǬǭȌȍȎȏȪȫȬȭȮȯȰȱṌṍṎṏṐṑṒṓỌọỎỏỐốỒồỔổỖỗỘộỚớỜờỞởỠỡỢợ", 'o'),
        ("ṔṕṖṗ", 'p'),
        ("ŔŕŖŗŘřȐȑȒȓṘṙṚṛṜṝṞṟ", 'r'),
        ("ŚśŜŝŞşŠšȘșṠṡṢṣṤṥṦṧṨṩ", 's'),
        ("ŢţŤťȚțṪṫṬṭṮṯṰṱẗ", 't'),
        ("ÙÚÛÜùúûüŨũŪūŬŭŮůŰűŲųƯưǓǔǕǖǗǘǙǚǛǜȔȕȖȗṲṳṴṵṶṷṸṹṺṻỤụỦủỨứỪừỬửỮữỰự", 'u'),
        ("ṼṽṾṿ", 'v'),
        ("ŴŵẀẁẂẃẄẅẆẇẈẉẘ", 'w'),
        ("ẊẋẌẍ", 'x'),
        ("ÝýÿŶŷŸȲȳẎẏẙỲỳỴỵỶỷỸỹ", 'y'),
        ("ŹźŻżŽžẐẑẒẓẔẕ", 'z'),
    ];
    if c.is_ascii() {
        return c;
    }
    FOLDS.iter().find(|(accented, _)| accented.contains(c)).map_or(c, |(_, base)| *base)
}

/// `base`, or it with the first free suffix. BibTeX compares keys without
/// regard to ASCII case: an existing `Smith2020` also takes `smith2020`.
fn unique_key(base: String, existing: &BTreeSet<String>) -> String {
    let taken: BTreeSet<String> = existing.iter().map(|key| key.to_ascii_lowercase()).collect();
    let free = |key: &String| !taken.contains(&key.to_ascii_lowercase());
    if free(&base) {
        return base;
    }
    ('a'..='z')
        .map(|c| format!("{base}{c}"))
        .chain((2..).map(|n| format!("{base}{n}")))
        .find(free)
        .expect("an unbounded candidate list has a free key")
}

fn entry_text<'a>(source: &'a str, entry: &BibTeXEntry) -> &'a str {
    &source[entry.range.utf8_offset as usize..entry.range.end_utf8_offset() as usize]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn apply_insertion(source: &str, caret: usize, key: &str) -> String {
        let (range, text) = BibliographyImport::citation_insertion(
            source,
            caret,
            &[key.to_string()],
            &BTreeSet::new(),
        );
        let mut units: Vec<u16> = source.encode_utf16().collect();
        let repl: Vec<u16> = text.encode_utf16().collect();
        units.splice(range, repl);
        String::from_utf16(&units).unwrap()
    }

    #[test]
    fn citation_insertion_inside_key_moves_to_key_end() {
        // Caret inside `smith` (`sm|ith`) appends after `smith` instead of splitting it.
        assert_eq!(apply_insertion("\\cite{smith}", 8, "jones"), "\\cite{smith,jones}");
        assert_eq!(apply_insertion("\\cite{smith,doe}", 8, "jones"), "\\cite{smith,jones,doe}");
        // At boundaries, inserts right at the boundary.
        assert_eq!(apply_insertion("\\cite{smith}", 6, "jones"), "\\cite{jones,smith}");
        assert_eq!(apply_insertion("\\cite{smith}", 11, "jones"), "\\cite{smith,jones}");
        assert_eq!(apply_insertion("\\cite{smith,doe}", 11, "jones"), "\\cite{smith,jones,doe}");
        assert_eq!(apply_insertion("\\cite{smith,doe}", 12, "jones"), "\\cite{smith,jones,doe}");
    }

    #[test]
    fn bibtex_fields_accepts_comments_meta_blocks_and_parentheses() {
        let doi = ReferenceIdentifier::Doi("10.1000/xyz".into());
        let resp = "\
% exported by editor@example.org
@string{J = {Journal}}
@preamble{\"\\newcommand{\\noop}[1]{}\"}
@comment{ignored @article{fake, title={No}}}
@article(smith2020,
  author = {Alice Smith},
  title = {A (Good) Paper},
  year = 2020,
  doi = {10.1000/xyz}
)";
        let (key, entry) = BibliographyImport::imported_entry(resp, &doi, &BTreeSet::new()).unwrap();
        assert_eq!(key, "smith2020good");
        assert!(entry.contains("title = {A (Good) Paper}"));
        assert_eq!(BibliographyImport::key_for_doi(resp, "10.1000/xyz").as_deref(), Some("smith2020"));
    }
}
