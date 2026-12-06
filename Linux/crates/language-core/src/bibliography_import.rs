//! Port of `Packages/TexCore/Sources/LanguageCore/BibliographyImport.swift` —
//! DOI/arXiv/ISBN lookups turned into BibTeX entries, Better BibTeX picks,
//! and citation insertion that respects natbib/biblatex and never nests a
//! cite command. Keep both files identical for parity.

use std::collections::BTreeSet;
use std::ops::Range;

use crate::{BibTeXEntry, CompletionContextDetector, CompletionContextKind, LanguageIndex};

const BIBTEX: &str = "application/x-bibtex";
const ARXIV_DOI_PREFIX: &str = "10.48550/arXiv.";
const STOP_WORDS: &[&str] = &["a", "an", "the", "on", "of", "in", "for", "and", "to"];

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
            _ => (format!("https://doi.org/{}", self.doi().unwrap_or_default()), BIBTEX),
        }
    }
}

pub struct BibliographyImport;

impl BibliographyImport {
    pub const ZOTERO_PROBE_URL: &'static str = "http://127.0.0.1:23119/better-bibtex/cayw?probe=true";
    pub const ZOTERO_PICK_URL: &'static str =
        "http://127.0.0.1:23119/better-bibtex/cayw?format=translate&translator=bibtex&minimize=true";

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
            _ => bibtex_fields(&decode_entities(response))?,
        };
        let value = |name: &str| fields.iter().find(|(n, _)| n == name).map(|(_, v)| plain(v));
        let key = unique_key(citation_key(value("author"), value("year"), value("title")), existing_keys);
        let body: Vec<String> = fields.iter().map(|(name, value)| format!("  {name} = {value}")).collect();
        Some((key.clone(), format!("@{entry_type}{{{key},\n{}\n}}", body.join(",\n"))))
    }

    /// The key of the first entry in `bib` whose `doi` field is `doi`,
    /// ignoring case — importing a reference already there just cites it.
    pub fn key_for_doi(bib: &str, doi: &str) -> Option<String> {
        LanguageIndex::bibliography_entries(bib)
            .into_iter()
            .find(|entry| {
                bibtex_fields(entry_text(bib, entry)).is_some_and(|(_, fields)| {
                    fields.iter().any(|(name, value)| name == "doi" && plain(value).eq_ignore_ascii_case(doi))
                })
            })
            .map(|entry| entry.key)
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

    /// `bib` with `entries` appended, one blank line between entries.
    pub fn appending(entries: &[String], bib: &str) -> String {
        let separator = match bib {
            "" => "",
            _ if bib.ends_with('\n') => "\n",
            _ => "\n\n",
        };
        format!("{bib}{separator}{}\n", entries.join("\n\n"))
    }

    /// The UTF-16 range to replace, and its text, to cite `keys` at the
    /// caret. Inside a cite group the typed key prefix becomes the keys,
    /// with the commas the list needs; elsewhere a new `\autocite`
    /// (biblatex), `\citep` (natbib) or `\cite` goes in at the caret.
    pub fn citation_insertion(
        source: &str,
        caret_utf16_offset: usize,
        keys: &[String],
        packages: &BTreeSet<String>,
    ) -> (Range<usize>, String) {
        let joined = keys.join(",");
        let caret = caret_utf16_offset;
        match CompletionContextDetector::context(source, caret) {
            Some(context) if context.kind == CompletionContextKind::Citation => {
                let start = context.prefix_utf16_offset;
                let units: Vec<u16> = source.encode_utf16().collect();
                let is_space = |unit: &&u16| matches!(**unit, 0x20 | 0x09 | 0x0a | 0x0d);
                let before = units[..start].iter().rev().find(|u| !is_space(u));
                let after = units[caret..].iter().find(|u| !is_space(u));
                let lead = before.is_some_and(|&u| u != u16::from(b'{') && u != u16::from(b','));
                let trail = after.is_some_and(|&u| u != u16::from(b'}') && u != u16::from(b','));
                let comma = |needed: bool| if needed { "," } else { "" };
                (start..caret, format!("{}{joined}{}", comma(lead), comma(trail)))
            }
            _ => {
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

/// `10.\d{4,9}/\S+` after an optional `doi:` or doi.org URL prefix.
fn parse_doi(input: &str) -> Option<String> {
    let body = ["doi:", "https://doi.org/", "http://doi.org/", "https://dx.doi.org/", "http://dx.doi.org/"]
        .iter()
        .find_map(|prefix| strip_prefix_ignoring_case(input, prefix))
        .map_or(input, str::trim_start);
    let registrant = body.strip_prefix("10.")?;
    let digits = registrant.bytes().take_while(u8::is_ascii_digit).count();
    let suffix = registrant[digits..].strip_prefix('/')?;
    ((4..=9).contains(&digits) && !suffix.is_empty() && !suffix.contains(char::is_whitespace))
        .then(|| body.to_string())
}

/// New-style `\d{4}.\d{4,5}` or old-style `archive(.XX)/\d{7}` ids after an
/// optional `arXiv:` or arxiv.org URL prefix, without the `vN` suffix.
fn parse_arxiv(input: &str) -> Option<String> {
    let url = ["https://arxiv.org/abs/", "https://arxiv.org/pdf/", "http://arxiv.org/abs/", "http://arxiv.org/pdf/"]
        .iter()
        .find_map(|prefix| strip_prefix_ignoring_case(input, prefix));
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

/// ISBN-10 or ISBN-13 with a valid checksum, after dropping spaces, hyphens
/// and an optional `ISBN`, `ISBN-10:` or `ISBN-13:` prefix.
fn parse_isbn(input: &str) -> Option<String> {
    let compact: String = input.chars().filter(|c| *c != ' ' && *c != '-').collect();
    let Some(rest) = strip_prefix_ignoring_case(&compact, "ISBN") else {
        return valid_isbn(&compact);
    };
    // `ISBN-13:978…` loses its hyphen above; the tag is tried second so a
    // bare ISBN that starts with 10 or 13 keeps its digits.
    let tagged = rest.strip_prefix("10").or_else(|| rest.strip_prefix("13"));
    let parse = |body: &str| valid_isbn(body.strip_prefix(':').unwrap_or(body));
    let isbn = parse(rest).or_else(|| tagged.and_then(parse));
    isbn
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

/// Crossref escapes `&<>"'` as HTML entities: decodes each once and makes
/// every `&` a TeX `\&`.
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
        if decoded == '&' && !out.ends_with('\\') {
            out.push('\\');
        }
        out.push(decoded);
        rest = &rest[length..];
    }
    out.push_str(rest);
    out
}

/// `(type, [(name, value)])` of the first `@type{key, name = value, …}` in
/// `text`: names lowercased, values as written, empty fields dropped. None
/// without a closed entry holding at least one field.
fn bibtex_fields(text: &str) -> Option<(String, Vec<(String, String)>)> {
    let rest = &text[text.find('@')? + 1..];
    let open = rest.find(['{', '('])?;
    let entry_type = rest[..open].trim().to_ascii_lowercase();
    if entry_type.is_empty() || !entry_type.bytes().all(|b| b.is_ascii_alphabetic()) {
        return None;
    }
    let close = if rest.as_bytes()[open] == b'{' { b'}' } else { b')' };
    let body = &rest[open + 1..];
    let bytes = body.as_bytes();
    let mut fields = Vec::new();
    let mut push = |segment: &str| {
        if let Some((name, value)) = segment.split_once('=') {
            let (name, value) = (name.trim().to_ascii_lowercase(), value.trim());
            if !name.is_empty() && !plain(value).is_empty() {
                fields.push((name, value.to_string()));
            }
        }
    };
    let (mut depth, mut quoted) = (0usize, false);
    let mut start = body.find(',')? + 1;
    let mut index = start;
    loop {
        let byte = *bytes.get(index)?;
        match byte {
            b'\\' => index += 1,
            b'{' => depth += 1,
            b'}' if depth > 0 => depth -= 1,
            b'"' if depth == 0 => quoted = !quoted,
            b',' if depth == 0 && !quoted => {
                push(&body[start..index]);
                start = index + 1;
            }
            _ if byte == close && depth == 0 && !quoted => {
                push(&body[start..index]);
                break;
            }
            _ => {}
        }
        index += 1;
    }
    (!fields.is_empty()).then_some((entry_type, fields))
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

fn escape_tex(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        if matches!(c, '&' | '%' | '$' | '#' | '_') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// A field value for reading: braces and surrounding quotes dropped,
/// whitespace collapsed (the parser's display form).
fn plain(value: &str) -> String {
    let unbraced = value.replace(['{', '}'], "");
    unbraced.trim().trim_matches('"').split_whitespace().collect::<Vec<_>>().join(" ")
}

fn first_year(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    (0..bytes.len().saturating_sub(3))
        .find(|&i| bytes[i..i + 4].iter().all(u8::is_ascii_digit))
        .map(|i| text[i..i + 4].to_string())
}

/// `<family><year><word>` in lowercase ASCII letters: the first author's
/// family name (the completion-detail rule), the year, and the first title
/// word that is not a stop word; `ref` when all three are missing.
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
    let year = year.as_deref().and_then(first_year).unwrap_or_default();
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
/// shortcut: covers Latin-1 and Latin Extended-A only, add a row when a
/// name in another block needs folding.
fn fold_diacritic(c: char) -> char {
    const FOLDS: [(&str, char); 19] = [
        ("ÀÁÂÃÄÅàáâãäåĀāĂăĄą", 'a'),
        ("ÇçĆćĈĉĊċČč", 'c'),
        ("Ďď", 'd'),
        ("ÈÉÊËèéêëĒēĔĕĖėĘęĚě", 'e'),
        ("ĜĝĞğĠġĢģ", 'g'),
        ("Ĥĥ", 'h'),
        ("ÌÍÎÏìíîïĨĩĪīĬĭĮįİ", 'i'),
        ("Ĵĵ", 'j'),
        ("Ķķ", 'k'),
        ("ĹĺĻļĽľ", 'l'),
        ("ÑñŃńŅņŇň", 'n'),
        ("ÒÓÔÕÖòóôõöŌōŎŏŐő", 'o'),
        ("ŔŕŖŗŘř", 'r'),
        ("ŚśŜŝŞşŠš", 's'),
        ("ŢţŤť", 't'),
        ("ÙÚÛÜùúûüŨũŪūŬŭŮůŰűŲų", 'u'),
        ("Ŵŵ", 'w'),
        ("ÝýÿŶŷŸ", 'y'),
        ("ŹźŻżŽž", 'z'),
    ];
    if c.is_ascii() {
        return c;
    }
    FOLDS.iter().find(|(accented, _)| accented.contains(c)).map_or(c, |(_, base)| *base)
}

fn unique_key(base: String, existing: &BTreeSet<String>) -> String {
    if !existing.contains(&base) {
        return base;
    }
    ('a'..='z')
        .map(|c| format!("{base}{c}"))
        .chain((2..).map(|n| format!("{base}{n}")))
        .find(|key| !existing.contains(key))
        .expect("an unbounded candidate list has a free key")
}

fn entry_text<'a>(source: &'a str, entry: &BibTeXEntry) -> &'a str {
    &source[entry.range.utf8_offset as usize..entry.range.end_utf8_offset() as usize]
}
