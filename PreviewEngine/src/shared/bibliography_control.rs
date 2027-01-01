// Pitex-authored bibliography control-file reader. SPDX-License-Identifier: AGPL-3.0-or-later
// Reads data emitted by TeX, not a source approximation. XML has no external
// entity resolution, network access, executable extensions, or subprocesses.
use super::{command_args, Entry};
#[path = "bibliography_icu.rs"]
mod bibliography_icu;
use std::collections::{BTreeMap, BTreeSet};
#[derive(Clone, Default, Debug)]
pub(super) struct Xml {
    pub name: String,
    pub attrs: BTreeMap<String, String>,
    pub text: String,
    pub children: Vec<Xml>,
}
impl Xml {
    pub fn children<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Xml> {
        self.children.iter().filter(move |n| n.name == name)
    }
    pub fn attr(&self, name: &str) -> &str {
        self.attrs.get(name).map(String::as_str).unwrap_or("")
    }
    pub fn child(&self, name: &str) -> Option<&Xml> {
        self.children.iter().find(|n| n.name == name)
    }
}
fn unescape(s: &str) -> String {
    let mut result = String::new();
    let mut i = 0;
    while i < s.len() {
        if s.as_bytes()[i] == b'&' {
            if let Some(end) = s[i..].find(';') {
                let entity = &s[i + 1..i + end];
                let decoded = match entity {
                    "amp" => Some('&'),
                    "lt" => Some('<'),
                    "gt" => Some('>'),
                    "quot" => Some('"'),
                    "apos" => Some('\''),
                    _ if entity.starts_with("#x") => u32::from_str_radix(&entity[2..], 16)
                        .ok()
                        .and_then(char::from_u32),
                    _ if entity.starts_with('#') => {
                        entity[1..].parse().ok().and_then(char::from_u32)
                    }
                    _ => None,
                };
                if let Some(c) = decoded {
                    result.push(c);
                    i += end + 1;
                    continue;
                }
            }
        }
        let c = s[i..].chars().next().unwrap();
        result.push(c);
        i += c.len_utf8();
    }
    result
}
pub(super) fn xml(s: &str) -> Result<Xml, String> {
    let mut stack = vec![Xml {
        name: "root".into(),
        ..Xml::default()
    }];
    let mut i = 0;
    while i < s.len() {
        if s[i..].starts_with("<!--") {
            i += s[i..].find("-->").ok_or("Unclosed XML comment")? + 3;
            continue;
        }
        if s[i..].starts_with("<?") {
            i += s[i..].find("?>").ok_or("Unclosed XML declaration")? + 2;
            continue;
        }
        if s[i..].starts_with("<!") {
            return Err("Unsupported XML declaration in bibliography control file".into());
        }
        if s.as_bytes()[i] != b'<' {
            let end = s[i..].find('<').map(|p| i + p).unwrap_or(s.len());
            stack
                .last_mut()
                .unwrap()
                .text
                .push_str(&unescape(&s[i..end]));
            i = end;
            continue;
        }
        let mut end = i + 1;
        let mut quote = None;
        while end < s.len() {
            let c = s.as_bytes()[end];
            if let Some(q) = quote {
                if c == q {
                    quote = None;
                }
            } else if c == b'\'' || c == b'"' {
                quote = Some(c);
            } else if c == b'>' {
                break;
            }
            end += 1;
        }
        if end == s.len() {
            return Err("Unclosed XML tag in bibliography control file".into());
        }
        let tag = s[i + 1..end].trim();
        i = end + 1;
        if let Some(close) = tag.strip_prefix('/') {
            if stack.len() < 2 {
                return Err("Unexpected XML closing tag".into());
            }
            let node = stack.pop().unwrap();
            if node.name != close.trim().split(':').last().unwrap_or("") {
                return Err("Mismatched XML closing tag".into());
            }
            stack.last_mut().unwrap().children.push(node);
            continue;
        }
        let empty = tag.ends_with('/');
        let tag = tag.trim_end_matches('/').trim();
        let split = tag.find(char::is_whitespace).unwrap_or(tag.len());
        let name = tag[..split].split(':').last().unwrap_or("").to_string();
        let mut attrs = BTreeMap::new();
        let mut p = split;
        while p < tag.len() {
            while p < tag.len() && tag.as_bytes()[p].is_ascii_whitespace() {
                p += 1;
            }
            if p == tag.len() {
                break;
            }
            let start = p;
            while p < tag.len() && !b"= \t\r\n".contains(&tag.as_bytes()[p]) {
                p += 1;
            }
            let key = &tag[start..p];
            while p < tag.len() && tag.as_bytes()[p].is_ascii_whitespace() {
                p += 1;
            }
            if tag.as_bytes().get(p) != Some(&b'=') {
                return Err("XML attribute is missing =".into());
            }
            p += 1;
            while p < tag.len() && tag.as_bytes()[p].is_ascii_whitespace() {
                p += 1;
            }
            let q = *tag.as_bytes().get(p).ok_or("Missing XML attribute value")?;
            if q != b'\'' && q != b'"' {
                return Err("Unquoted XML attribute".into());
            }
            p += 1;
            let start = p;
            while p < tag.len() && tag.as_bytes()[p] != q {
                p += 1;
            }
            if p == tag.len() {
                return Err("Unclosed XML attribute".into());
            }
            attrs.insert(key.into(), unescape(&tag[start..p]));
            p += 1;
        }
        let node = Xml {
            name,
            attrs,
            ..Xml::default()
        };
        if empty {
            stack.last_mut().unwrap().children.push(node);
        } else {
            stack.push(node);
            if stack.len() > 256 {
                return Err("Bibliography XML nesting limit exceeded".into());
            }
        }
    }
    if stack.len() != 1 {
        return Err("Incomplete bibliography XML".into());
    }
    let root = stack.pop().unwrap();
    root.children
        .into_iter()
        .find(|n| n.name == "controlfile")
        .ok_or_else(|| "No bibliography controlfile XML root".into())
}
#[derive(Clone, Default, Debug)]
pub(super) struct Section {
    pub number: String,
    pub resources: Vec<String>,
    pub keys: Vec<String>,
    pub lists: Vec<List>,
    pub has_cited_keys: bool,
}
#[derive(Clone, Default, Debug)]
pub(super) struct List {
    pub name: String,
    pub sorting: String,
    pub kind: String,
    pub locale: String,
    pub name_template: String,
    pub unique_template: String,
    pub alpha_name_template: String,
    pub label_prefix: String,
    pub section: String,
    pub filters: Vec<(String, String)>,
}
impl List {
    /// The list of \printbiblist{shorthand}. biblatex 3 names it in a list of type "list".
    pub fn shorthands(&self) -> bool {
        self.kind == "shorthand" || self.kind == "list" && self.name.starts_with("shorthand:")
    }
}
#[derive(Clone, Default, Debug)]
pub(super) struct Control {
    pub biblatex: bool,
    pub sections: Vec<Section>,
    pub style: String,
    pub document: Option<Xml>,
}
pub(super) fn read(
    main: &str,
    load: &mut impl FnMut(&str) -> Option<String>,
) -> Result<Option<Control>, String> {
    let job = std::path::Path::new(main)
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy();
    let current_aux = load(&format!("{job}.aux"));
    let use_bcf = current_aux
        .as_ref()
        .map(|aux| aux.contains("\\abx@aux@"))
        .unwrap_or(true);
    if let Some(xml_text) = if use_bcf {
        load(&format!("{job}.bcf"))
    } else {
        None
    } {
        if xml_text.contains("<bcf:controlfile") && xml_text.contains("</bcf:controlfile>") {
            let root = xml(&xml_text)?;
            let mut sections = BTreeMap::<String, Section>::new();
            for node in root.children("bibdata") {
                let number = node.attr("section").to_string();
                let section = sections.entry(number.clone()).or_insert_with(|| Section {
                    number,
                    ..Section::default()
                });
                for source in node.children("datasource") {
                    if source.attr("type") == "file"
                        && (source.attr("datatype") == "bibtex"
                            || source.attr("datatype").is_empty())
                    {
                        section.resources.push(source.text.trim().into());
                    }
                }
            }
            for node in root.children("section") {
                let number = node.attr("number").to_string();
                let section = sections.entry(number.clone()).or_insert_with(|| Section {
                    number,
                    ..Section::default()
                });
                let mut keys = node.children("citekey").collect::<Vec<_>>();
                keys.sort_by_key(|n| {
                    (
                        n.attr("order").parse::<usize>().unwrap_or(0),
                        n.attr("intorder").parse::<usize>().unwrap_or(0),
                    )
                });
                for key in keys {
                    if key.attr("nocite") != "1" {
                        section.has_cited_keys = true;
                    }
                    section.keys.push(key.text.trim().into());
                }
            }
            for node in root.children("datalist") {
                let number = node.attr("section").to_string();
                let section = sections.entry(number.clone()).or_insert_with(|| Section {
                    number,
                    ..Section::default()
                });
                section.lists.push(List {
                    name: node.attr("name").into(),
                    sorting: node.attr("sortingtemplatename").into(),
                    kind: node.attr("type").into(),
                    locale: node.attr("sortlocale").into(),
                    name_template: node.attr("sortingnamekeytemplatename").into(),
                    unique_template: node.attr("uniquenametemplatename").into(),
                    alpha_name_template: node.attr("labelalphanametemplatename").into(),
                    label_prefix: node.attr("labelprefix").into(),
                    section: node.attr("section").into(),
                    filters: node
                        .children("filter")
                        .map(|f| (f.attr("type").into(), f.text.trim().into()))
                        .collect(),
                });
            }
            let global = sections
                .get("0")
                .map(|s| s.resources.clone())
                .unwrap_or_default();
            let sorting = option(&root, "biblatex", "sortingtemplatename", None);
            let has_lists = sections.values().any(|s| !s.lists.is_empty());
            let six_parts = if has_lists {
                sections
                    .values()
                    .flat_map(|s| &s.lists)
                    .any(|list| list.name.matches('/').count() >= 5)
            } else {
                load("biblatex.sty")
                    .and_then(|pkg| {
                        let ver = pkg.split("\\def\\blx@bblversion{").nth(1)?.split('}').next()?;
                        let (maj, min) = ver.split_once('.')?;
                        Some((maj.parse::<u32>().ok()?, min.parse::<u32>().ok()?) >= (3, 3))
                    })
                    .unwrap_or(false)
            };
            for section in sections.values_mut() {
                if section.resources.is_empty() {
                    section.resources = global.clone();
                }
                let Some(sorting) = &sorting else { continue };
                let has_entry_list = section.lists.iter().any(|list| list.kind == "entry");
                if has_entry_list && !section.has_cited_keys {
                    continue;
                }
                let name = format!(
                    "{sorting}/global//global/global{}",
                    if six_parts { "/global" } else { "" }
                );
                if !section
                    .lists
                    .iter()
                    .any(|list| list.kind == "entry" && list.name == name)
                {
                    section.lists.push(List {
                        name,
                        sorting: sorting.clone(),
                        kind: "entry".into(),
                        name_template: "global".into(),
                        unique_template: "global".into(),
                        alpha_name_template: "global".into(),
                        section: section.number.clone(),
                        ..List::default()
                    });
                }
            }
            let mut sections = sections.into_values().collect::<Vec<_>>();
            sections.sort_by_key(|s| s.number.parse::<usize>().unwrap_or(0));
            return Ok(Some(Control {
                biblatex: true,
                sections,
                document: Some(root),
                ..Control::default()
            }));
        }
    }
    let mut seen = std::collections::BTreeSet::new();
    let mut text = String::new();
    read_aux(&format!("{job}.aux"), load, &mut seen, &mut text);
    let resources = command_args(&text, "bibdata");
    if resources.is_empty() {
        return Ok(None);
    }
    let keys = command_args(&text, "citation")
        .into_iter()
        .flat_map(|s| {
            s.split(',')
                .map(str::trim)
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
        .collect();
    let style = command_args(&text, "bibstyle")
        .first()
        .cloned()
        .unwrap_or_else(|| "plain".into());
    Ok(Some(Control {
        biblatex: false,
        style,
        sections: vec![Section {
            number: "0".into(),
            resources,
            keys,
            ..Section::default()
        }],
        ..Control::default()
    }))
}
// Like BibTeX, read an \@input file where it is met, so citations from
// \include'd chapters keep document order.
fn read_aux(
    path: &str,
    load: &mut impl FnMut(&str) -> Option<String>,
    seen: &mut std::collections::BTreeSet<String>,
    text: &mut String,
) {
    if !seen.insert(path.to_string()) || seen.len() > 256 {
        return;
    }
    let Some(source) = load(path) else {
        return;
    };
    let needle = "\\@input";
    let mut start = 0;
    while let Some(position) = source[start..].find(needle) {
        let command = start + position;
        let after = command + needle.len();
        if let Some((child, end)) = super::group(&source, after, b'{', b'}') {
            text.push_str(&source[start..command]);
            text.push('\n');
            read_aux(&child, load, seen, text);
            start = end;
        } else {
            text.push_str(&source[start..after]);
            start = after;
        }
    }
    text.push_str(&source[start..]);
    text.push('\n');
}
pub(super) struct DataModel {
    pub name_fields: Vec<String>,
    pub all_name_fields: BTreeSet<String>,
    pub list_fields: BTreeSet<String>,
    pub range_fields: BTreeSet<String>,
    pub verbatim_fields: BTreeSet<String>,
    pub date_fields: BTreeSet<String>,
    /// Fields that hold several values with commas between them.
    pub comma_fields: BTreeSet<String>,
    /// Fields and entry types that Biber keeps out of the .bbl.
    pub hidden: BTreeSet<String>,
    /// The parts of names, in Biber's order.
    pub name_parts: Vec<String>,
    /// Every field there is and its type. Empty without a data model; then any field counts.
    known: BTreeMap<String, String>,
    /// Case-preserving field names declared in `<bcf:datamodel>`, keyed by lowercase.
    declared: BTreeMap<String, String>,
}
impl DataModel {
    /// Whether Biber reads the field; it leaves out what the data model lacks.
    pub fn knows(&self, field: &str) -> bool {
        let field = super::annotated_field(field).unwrap_or(field);
        self.known.is_empty()
            || self.known.contains_key(field)
            || self.known.contains_key(&field.to_lowercase())
    }
    pub fn same_type(&self, field: &str, other: &str) -> bool {
        self.known.get(field) == self.known.get(other)
            && [&self.all_name_fields, &self.list_fields].iter().all(|set| set.contains(field) == set.contains(other))
    }
    /// Field name spelling declared by `<bcf:datamodel>` (e.g. `distinctURL`).
    pub fn output_name<'a>(&'a self, field: &'a str) -> &'a str {
        self.declared.get(field).map_or(field, String::as_str)
    }
}

/// The parts names have. A style's own list comes behind the one of biblatex.
fn name_parts(root: &Xml) -> Vec<&str> {
    let constants = root.child("datamodel").and_then(|model| model.child("constants"));
    constants
        .and_then(|constants| constants.children("constant").filter(|constant| constant.attr("name") == "nameparts").last())
        .map_or(NAME_PARTS.to_vec(), |constant| super::comma_list(&constant.text))
}
/// Field classifications from `<bcf:datamodel>`, seeded with standard biblatex fields.
pub(super) fn data_model(root: &Xml) -> DataModel {
    let mut name_fields: Vec<String> = super::NAME_FIELDS
        .iter()
        .filter(|&&f| f != "sortname")
        .map(|&f| f.to_string())
        .collect();
    let mut all_name_fields: BTreeSet<String> =
        super::NAME_FIELDS.iter().map(|&f| f.to_string()).collect();
    let mut list_fields: BTreeSet<String> = [
        "publisher",
        "location",
        "institution",
        "organization",
        "language",
        "origlanguage",
        "origlocation",
        "origpublisher",
        "lista",
        "listb",
        "listc",
        "listd",
        "liste",
        "listf",
    ]
    .into_iter()
    .map(String::from)
    .collect();
    let mut range_fields: BTreeSet<String> = BTreeSet::from(["pages".to_string()]);
    let mut verbatim_fields: BTreeSet<String> = super::VERBATIM_FIELDS
        .iter()
        .map(|&f| f.to_string())
        .collect();
    let set = |fields: &[&str]| fields.iter().map(|field| field.to_string()).collect::<BTreeSet<_>>();
    let mut date_fields = set(&super::DATE_FIELDS);
    let mut comma_fields = set(&["related", "keywords"]);
    let mut hidden = set(&["xdata", "ids", "entryset", "options", "relatedoptions"]);
    let mut known = BTreeMap::new();
    let mut declared = BTreeMap::new();
    let model = root.child("datamodel");
    let name_parts = name_parts(root).into_iter().map(String::from).collect();
    for kind in model.and_then(|m| m.child("entrytypes")).into_iter().flat_map(|types| types.children("entrytype")) {
        if kind.attr("skip_output") == "true" {
            hidden.insert(kind.text.trim().to_lowercase());
        }
    }
    if let Some(fields) = model.and_then(|m| m.child("fields")) {
        for field in fields.children("field") {
            let name = field.text.trim();
            if name.is_empty() {
                continue;
            }
            let lower = name.to_lowercase();
            if lower != name {
                declared.insert(lower.clone(), name.to_string());
            }
            let fieldtype = field.attr("fieldtype");
            let datatype = field.attr("datatype");
            let skip_output = field.attr("skip_output") == "true";
            known.insert(lower.clone(), format!("{fieldtype} {datatype}"));
            if skip_output {
                hidden.insert(lower.clone());
            }
            if field.attr("format") == "xsv" {
                comma_fields.insert(lower.clone());
            }
            if datatype == "date" {
                date_fields.insert(lower.clone());
            }
            if fieldtype == "list" && datatype == "name" {
                all_name_fields.insert(lower.clone());
                if !skip_output && !name_fields.iter().any(|existing| existing == &lower) {
                    name_fields.push(lower);
                }
            } else if fieldtype == "list" {
                list_fields.insert(lower);
            } else if datatype == "range" {
                range_fields.insert(lower);
            } else if matches!(datatype, "verbatim" | "uri") {
                verbatim_fields.insert(lower);
            }
        }
    }
    DataModel {
        name_fields,
        all_name_fields,
        list_fields,
        range_fields,
        verbatim_fields,
        date_fields,
        comma_fields,
        hidden,
        name_parts,
        known,
        declared,
    }
}

fn is_name_field(root: &Xml, field: &str) -> bool {
    super::NAME_FIELDS.contains(&field)
        || root
            .child("datamodel")
            .and_then(|m| m.child("fields"))
            .is_some_and(|fields| {
                fields.children("field").any(|node| {
                    node.attr("fieldtype") == "list"
                        && node.attr("datatype") == "name"
                        && node.text.trim().eq_ignore_ascii_case(field)
                })
            })
}

pub(super) struct InheritTarget {
    pub field: String,
    pub override_target: bool,
}

fn pair_specificity(pair: &Xml, parent: &str, child: &str) -> Option<u8> {
    let source = pair.attr("source");
    let target = pair.attr("target");
    let source_match = source == "*" || source == parent;
    let target_match = target == "*" || target == child;
    if !source_match || !target_match {
        return None;
    }
    Some(u8::from(source != "*") + u8::from(target != "*"))
}

/// Crossref inheritance targets from `<bcf:inheritance>`, or `None` when absent.
pub(super) fn inherited_fields(
    root: &Xml,
    parent: &str,
    child: &str,
    field: &str,
) -> Option<Vec<InheritTarget>> {
    let parent = if parent == "conference" { "inproceedings" } else { parent };
    let child = if child == "conference" { "inproceedings" } else { child };
    let inheritance = root.child("inheritance")?;
    let mut inherit_all = true;
    let mut default_override = false;
    if let Some(defaults) = inheritance.child("defaults") {
        if !defaults.attr("inherit_all").is_empty() {
            inherit_all = boolean(Some(defaults.attr("inherit_all").into()), true);
        }
        if !defaults.attr("override_target").is_empty() {
            default_override = boolean(Some(defaults.attr("override_target").into()), false);
        }
        let mut best_spec = None;
        for pair in defaults.children("type_pair") {
            let Some(spec) = pair_specificity(pair, parent, child) else {
                continue;
            };
            if best_spec.is_none_or(|best| spec >= best) {
                best_spec = Some(spec);
                if !pair.attr("inherit_all").is_empty() {
                    inherit_all = boolean(Some(pair.attr("inherit_all").into()), inherit_all);
                }
                if !pair.attr("override_target").is_empty() {
                    default_override =
                        boolean(Some(pair.attr("override_target").into()), default_override);
                }
            }
        }
    }
    let mut matched: Option<(u8, Vec<InheritTarget>)> = None;
    for inherit in inheritance.children("inherit") {
        let Some(spec) = inherit
            .children("type_pair")
            .filter_map(|pair| pair_specificity(pair, parent, child))
            .max()
        else {
            continue;
        };
        let rules: Vec<&Xml> = inherit
            .children("field")
            .filter(|f| f.attr("source").eq_ignore_ascii_case(field))
            .collect();
        if rules.is_empty() {
            continue;
        }
        let block_override = if inherit.attr("override_target").is_empty() {
            default_override
        } else {
            boolean(Some(inherit.attr("override_target").into()), default_override)
        };
        let targets = if rules.iter().any(|r| r.attr("skip") == "true") {
            Vec::new()
        } else {
            rules
                .into_iter()
                .filter_map(|r| {
                    let target = r.attr("target");
                    if target.is_empty() {
                        return None;
                    }
                    let override_target = if r.attr("override_target").is_empty() {
                        block_override
                    } else {
                        boolean(Some(r.attr("override_target").into()), block_override)
                    };
                    Some(InheritTarget {
                        field: target.to_lowercase(),
                        override_target,
                    })
                })
                .collect()
        };
        if matched.as_ref().is_none_or(|(best, _)| spec >= *best) {
            matched = Some((spec, targets));
        }
    }
    if let Some((_, targets)) = matched {
        Some(targets)
    } else if inherit_all {
        Some(vec![InheritTarget {
            field: field.into(),
            override_target: default_override,
        }])
    } else {
        Some(Vec::new())
    }
}

/// Text in composed form (NFC), or None without ICU.
pub(super) fn compose(text: &str) -> Option<String> {
    bibliography_icu::normalize(text, true).ok()
}
/// The encoding of a database when `file` names it, or else of the .bbl, which
/// Biber writes as the document is written. None for UTF-8.
pub(super) fn encoding(root: &Xml, file: Option<&str>) -> Option<String> {
    if cfg!(not(pitex_native_icu)) {
        return None;
    }
    let own = file.and_then(|file| {
        let mut sources = root.children("bibdata").flat_map(|node| node.children("datasource"));
        sources.find(|source| source.text.trim() == file).map(|source| source.attr("encoding")).filter(|name| !name.is_empty())
    });
    let name = match own {
        Some(name) => name.to_string(),
        None => option(root, "biber", if file.is_some() { "input_encoding" } else { "output_encoding" }, None)?,
    };
    // The names of inputenc that ICU does not know.
    let name = match name.to_lowercase().as_str() {
        "utf8" | "utf-8" | "utf8x" | "lutf8" => return None,
        // Biber reads such a database as UTF-8.
        "ascii" | "x-ascii" if file.is_some() => return None,
        "ascii" | "x-ascii" => "us-ascii",
        "ansinew" => "cp1252",
        "applemac" | "x-mac-roman" | "macroman" | "next" | "x-nextstep" => "macintosh",
        "macce" | "applemacce" | "x-mac-centeuro" => "x-mac-centraleurroman",
        "maccyr" => "x-mac-cyrillic",
        "cp437de" => "cp437",
        "iso88595" => "iso-8859-5",
        _ => return Some(name),
    };
    Some(name.into())
}
/// A database as the control file says it is written.
pub(super) fn database(root: &Xml, file: &str, text: String) -> String {
    encoding(root, Some(file)).and_then(|encoding| bibliography_icu::decode(&super::file_bytes(&text), &encoding)).unwrap_or(text)
}
/// The .bbl in the encoding of the document. Biber writes every accent and
/// special character of an entry as a command when the encoding lacks one.
pub(super) fn encoded(bbl: &str, encoding: &str) -> String {
    let bytes = |text: &str| bibliography_icu::encode(text, encoding).map(|bytes| super::bib_text(&bytes));
    let mut known = BTreeMap::new();
    let mut out = String::with_capacity(bbl.len());
    for part in bbl.split_inclusive("\\endentry\n") {
        // The first part also has what stands in front of the entry.
        let (before, entry) = part.split_at(part.find("\\entry{").unwrap_or(0));
        for text in [before, entry] {
            if text.is_ascii() {
                out.push_str(text);
                continue;
            }
            if let Some(text) = bytes(text) {
                out.push_str(&text);
                continue;
            }
            let text = super::tex_commands(&bibliography_icu::normalize(text, false).unwrap_or_else(|_| text.into()));
            for c in compose(&text).unwrap_or(text).chars() {
                if c.is_ascii() {
                    out.push(c);
                } else {
                    out.push_str(known.entry(c).or_insert_with(|| bytes(&c.to_string()).unwrap_or_else(|| format!("\\x{{{:04x}}}", c as u32))));
                }
            }
        }
    }
    out
}
// Read actual emitted option scopes; per-entry data options take precedence.
fn option_node<'a>(root: &'a Xml, component: &str, name: &str, entry: Option<&Entry>) -> Option<&'a Xml> {
    let mut found = None;
    for scope in ["global", entry.map(|e| e.kind.as_str()).unwrap_or("global")] {
        for options in root
            .children("options")
            .filter(|n| n.attr("component") == component && n.attr("type") == scope)
        {
            for option in options.children("option") {
                if option
                    .child("key")
                    .is_some_and(|key| key.text.trim() == name)
                {
                    found = Some(option);
                }
            }
        }
    }
    found
}
fn option(root: &Xml, component: &str, name: &str, entry: Option<&Entry>) -> Option<String> {
    entry
        .and_then(|entry| entry_options(entry, root).remove(name))
        .or_else(|| option_node(root, component, name, entry)?.child("value").map(|v| v.text.trim().to_string()))
}
fn number(root: &Xml, name: &str, entry: &Entry, default: usize) -> usize {
    option(root, "biblatex", name, Some(entry))
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}
fn flag(root: &Xml, name: &str, entry: &Entry, default: bool) -> bool {
    boolean(option(root, "biblatex", name, Some(entry)), default)
}
/// How many cited children bring an uncited parent into the bibliography.
pub(super) fn minimum_references(root: &Xml, name: &str) -> Option<usize> {
    option(root, "biber", name, None)?.parse().ok()
}
/// Whether the members of a set stand in the order of the list.
pub(super) fn sorts_sets(root: &Xml) -> bool {
    boolean(option(root, "biblatex", "sortsets", None), false)
}
fn entry_scope<'a>(root: &'a Xml, name: &str) -> Option<&'a Xml> {
    root.children("optionscope")
        .find(|scope| scope.attr("type") == "ENTRY")?
        .children("option")
        .find(|option| option.text.trim() == name)
}
/// The options field of an entry. The control file says which options stand for
/// others, such as dataonly or maxnames.
fn entry_options(entry: &Entry, root: &Xml) -> BTreeMap<String, String> {
    let mut options = BTreeMap::new();
    let field = super::field(entry, "options");
    if field.is_empty() {
        return options;
    }
    for setting in super::split_top(field, ",") {
        let (name, value) = setting.split_once('=').unwrap_or((&setting, "true"));
        let (name, value) = (name.trim(), value.trim().trim_matches(['{', '}']));
        let stands_for = entry_scope(root, name).map_or("", |option| option.attr("backendin"));
        if stands_for.is_empty() {
            options.insert(name.to_string(), value.to_string());
            continue;
        }
        let on = boolean(Some(value.into()), false);
        for part in stands_for.split(',') {
            match part.split_once('=') {
                None => options.insert(part.into(), value.into()),
                Some((part, set)) if on => options.insert(part.into(), set.into()),
                Some((part, "true")) => options.insert(part.into(), "false".into()),
                Some(_) => None,
            };
        }
    }
    options
}
/// The entry options biblatex wants back in the third argument of \entry.
pub(super) fn output_options(entry: &Entry, root: &Xml) -> String {
    entry_options(entry, root)
        .iter()
        .filter_map(|(name, value)| {
            let scope = entry_scope(root, name).filter(|scope| scope.attr("backendout") == "1")?;
            let value = match value.as_str() {
                value if scope.attr("datatype") != "boolean" => value,
                "1" => "true",
                "0" => "false",
                value if ["true", "false"].contains(&value) => value,
                // A style may take more than its switch says; Biber drops that.
                _ => return Some(name.clone()),
            };
            Some(format!("{name}={value}"))
        })
        .collect::<Vec<_>>()
        .join(",")
}
/// The fields of a list-valued option such as labelnamespec that the entry has
/// and that no use option turns off. The first of them makes the label.
fn label_fields(entry: &Entry, root: &Xml, option: &str, default: &[&str]) -> Vec<String> {
    let listed = option_node(root, "biblatex", option, Some(entry))
        .map(|node| node.children("value").map(|value| value.text.trim()).collect::<Vec<_>>())
        .unwrap_or_else(|| default.to_vec());
    listed
        .into_iter()
        .filter(|field| {
            !super::field(entry, field).is_empty()
                && flag(root, &format!("use{}", field.trim_start_matches("short")), entry, true)
        })
        .map(String::from)
        .collect()
}
fn name_fields(entry: &Entry, root: &Xml) -> Vec<String> {
    label_fields(entry, root, "labelnamespec", &["shortauthor", "author", "shorteditor", "editor"])
}
/// One way to write a name, from its base (the family name) to all its parts.
struct Form {
    text: String,
    part: String,
    /// 1 shows the initials of `part`, 2 all of it, as biblatex counts them.
    shows: usize,
}
struct LabelName {
    base: Vec<String>,
    whole: String,
    forms: Vec<Form>,
    /// The form that tells the name from the others in labels, and from every
    /// name of every list.
    shown: Option<usize>,
    listed: Option<usize>,
    hash: String,
}
/// What Biber works out about an entry's label from the whole list, which both
/// the order and the .bbl need.
#[derive(Default)]
pub(super) struct Label {
    pub name: Option<String>,
    /// The same without the short forms, for the hash of all names.
    pub full_name: Option<String>,
    pub title: Option<String>,
    /// The date field the label year comes from, or "nodate".
    pub date: Option<String>,
    pub extradate_scope: Option<String>,
    /// Entries with the same value here get extradate numbers.
    pub extradate: Option<(String, String)>,
    /// The same for extraname, extratitle and extratitleyear.
    pub extraname: Option<String>,
    pub extratitle: Option<(String, String)>,
    pub extratitleyear: Option<(String, String)>,
    pub alpha: Option<String>,
    pub sort_init: Option<String>,
    pub sort_init_hash: Option<String>,
    pub single_title: bool,
    pub unique_title: bool,
    pub unique_bare_title: bool,
    pub unique_work: bool,
    pub unique_primary_author: bool,
    /// How many names tell the list from the others; the "ul" of the .bbl.
    pub unique_list: Option<usize>,
    pub others: bool,
    names: Vec<LabelName>,
    sort_alpha: String,
    year: String,
    unique_name: String,
    unique_list_option: String,
    max: usize,
    min: usize,
}
impl Label {
    fn cites(&self, index: usize) -> bool {
        self.unique_name.starts_with("all")
            || self.unique_list.is_some_and(|list| index < list)
            || self.others
            || self.names.len() <= self.max
            || index < self.min
    }
    /// The disambiguation keys of a label name, or an empty string.
    pub fn name_options(&self, index: usize) -> String {
        match self.names.get(index).and_then(|name| Some((name, name.shown?))) {
            Some((name, form)) => format!("un={},uniquepart={},", name.forms[form].shows, name.forms[form].part),
            None => String::new(),
        }
    }
    pub fn part_options(&self, index: usize, part: &str) -> String {
        let Some((name, form)) = self.names.get(index).and_then(|name| Some((name, name.shown?))) else {
            return String::new();
        };
        if name.base.iter().any(|base| base == part) {
            return String::new();
        }
        let initials = name.forms.iter().any(|form| form.part == part && form.shows == 1);
        let shows = name.forms[..=form]
            .iter()
            .enumerate()
            .filter(|(i, shown)| shown.part == part && (*i == form || shown.shows == 1 || !initials))
            .map(|(_, shown)| shown.shows)
            .last()
            .unwrap_or(0);
        format!(",\n{part}un={shows}")
    }
}
pub(super) fn part<'a>(name: &'a super::Name, part: &str) -> &'a str {
    match part {
        "family" => &name.family,
        "given" => &name.given,
        "prefix" => &name.prefix,
        "suffix" => &name.suffix,
        _ => name.own.get(part).map_or("", String::as_str),
    }
}
pub(super) const NAME_PARTS: [&str; 4] = ["family", "given", "prefix", "suffix"];
/// Hashes stand for equal names, whatever their braces, ties and periods. A
/// command counts as its name, an accent as its number.
fn bare(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(c) = rest.chars().next() {
        rest = &rest[c.len_utf8()..];
        if c != '\\' {
            out.extend(Some(c).filter(|c| !matches!(c, '{' | '}' | '~' | '.') && !c.is_whitespace()));
            continue;
        }
        let end = rest.find(|c: char| !c.is_alphabetic()).unwrap_or(rest.len());
        match rest.chars().next() {
            Some(symbol) if end == 0 => {
                out.push_str(&format!("{}:", symbol as u32));
                rest = &rest[symbol.len_utf8()..];
            }
            _ => {
                out.push_str(&format!("{}:", &rest[..end]));
                rest = &rest[end..];
            }
        }
    }
    out
}
fn name_text<T: AsRef<str>>(name: &super::Name, parts: &[T]) -> String {
    let raw = parts.iter().map(|part_name| bare(part(name, part_name.as_ref()))).collect::<String>();
    if raw.is_ascii() {
        raw
    } else {
        compose(&raw).unwrap_or(raw)
    }
}
pub(super) fn name_hash<T: AsRef<str>>(name: &super::Name, parts: &[T]) -> String {
    super::md5(&name_text(name, parts))
}
/// How many names of a list biblatex shows where max<kind>names and
/// min<kind>names apply.
fn visible(count: usize, kind: &str, unique_list: Option<usize>, entry: &Entry, root: &Xml) -> usize {
    let max = number(root, &format!("max{kind}names"), entry, if kind == "sort" { usize::MAX } else { 3 });
    let shown = if count > max {
        unique_list.unwrap_or_else(|| number(root, &format!("min{kind}names"), entry, 1)).min(count)
    } else {
        count
    };
    if kind == "cite" && shown + 1 == count && flag(root, "pluralothers", entry, false) {
        count
    } else {
        shown
    }
}
/// The hash of the names biblatex shows for `kind`, or of all of them ("full").
pub(super) fn list_hash(list: &super::NameList, kind: &str, unique_list: Option<usize>, entry: &Entry, root: &Xml) -> String {
    let count = list.names.len();
    let shown = if kind == "full" { count } else { visible(count, kind, unique_list, entry, root) };
    let parts = name_parts(root);
    let mut text = list.names[..shown].iter().map(|name| name_text(name, &parts)).collect::<String>();
    if (shown < count || list.others) && (kind == "full" || !flag(root, "nohashothers", entry, false)) {
        text.push('+');
    }
    super::md5(&text)
}
fn label_names(entry: &Entry, field: &str, root: &Xml, list: Option<&List>, unique_name: &str) -> Vec<LabelName> {
    let mut wanted = entry_options(entry, root)
        .remove("uniquenametemplatename")
        .or_else(|| list.map(|list| list.unique_template.clone()))
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "global".into());
    let template = |wanted: &str| {
        // Without a template: the prefix with useprefix, the family name, then the given name.
        let Some(node) = root.children("uniquenametemplate").find(|node| node.attr("name") == wanted) else {
            return vec![("prefix", true, true, ""), ("family", true, false, ""), ("given", false, false, "")];
        };
        let mut parts = node.children("namepart").collect::<Vec<_>>();
        parts.sort_by_key(|part| part.attr("order").parse::<usize>().unwrap_or(0));
        parts
            .iter()
            .filter(|part| part.attr("disambiguation") != "none")
            .map(|part| (part.text.trim(), part.attr("base") == "1", part.attr("use") == "1", part.attr("disambiguation")))
            .collect::<Vec<_>>()
    };
    let mut parts = template(&wanted);
    let every_part = name_parts(root);
    let entry_use_prefix = flag(root, "useprefix", entry, false);
    super::name_list(super::field(entry, field))
        .names
        .iter()
        .map(|name| {
            // As in Biber, a name's own template also holds for the names behind it.
            if let Some(own) = name.templates.get("uniquenametemplatename").filter(|own| **own != wanted) {
                wanted.clone_from(own);
                parts = template(own);
            }
            let use_prefix = name.useprefix.unwrap_or(entry_use_prefix);
            let words = |text: &str| text.replace(['~', '{', '}'], " ").split_whitespace().collect::<Vec<_>>().join(" ");
            let present = |base: bool| {
                parts
                    .iter()
                    .filter(move |(part_name, is_base, conditional, _)| {
                        (use_prefix || !*conditional)
                            && *is_base == base
                            && !part(name, part_name).is_empty()
                    })
                    .map(|(part_name, _, _, level)| (*part_name, *level))
            };
            let text = |base: bool| present(base).map(|(part_name, _)| words(part(name, part_name))).collect::<String>();
            let mut forms = vec![Form {
                text: text(true),
                part: "base".into(),
                shows: 0,
            }];
            for (part_name, level) in present(false) {
                let before = forms[forms.len() - 1].text.clone();
                if level != "full" {
                    let initials = joined_initials(name, part_name);
                    forms.push(Form {
                        text: format!("{before}\u{0}{initials}"),
                        part: part_name.into(),
                        shows: 1,
                    });
                }
                if level != "init" && (level == "full" || !unique_name.ends_with("init")) {
                    forms.push(Form {
                        text: format!("{before}\u{0}{}", words(part(name, part_name))),
                        part: part_name.into(),
                        shows: 2,
                    });
                }
            }
            LabelName {
                base: present(true).map(|(part_name, _)| part_name.into()).collect(),
                whole: text(true) + &text(false),
                forms,
                shown: None,
                listed: None,
                hash: name_hash(name, &every_part),
            }
        })
        .collect()
}
/// Finds for each label the forms of its names and the length of its list that
/// tell it from the others, as the biblatex options uniquename and uniquelist
/// ask. A longer list shows more names, so both repeat until nothing changes.
fn tell_apart(labels: &mut [Label]) {
    for _ in 0..16 {
        let names_changed = tell_names_apart(labels);
        if !tell_lists_apart(labels) && !names_changed {
            break;
        }
    }
}
fn tell_names_apart(labels: &mut [Label]) -> bool {
    // The min options compare only names in lists with the same family names.
    let scopes = labels
        .iter()
        .map(|label| {
            if !label.unique_name.starts_with("min") {
                return None;
            }
            let shown = (0..label.names.len()).filter(|&i| label.cites(i)).collect::<Vec<_>>();
            let text = |form: fn(&LabelName) -> &String| {
                let mut text = shown.iter().map(|&i| form(&label.names[i]).as_str()).collect::<Vec<_>>();
                if shown.len() < label.names.len() || label.others {
                    text.push("et al");
                }
                text.join("\u{1}")
            };
            Some((text(|name| &name.forms[0].text), text(|name| &name.whole)))
        })
        .collect::<Vec<_>>();
    // For each form in a scope, the names seen with it.
    let mut seen = [(); 2].map(|_| BTreeMap::<(String, String), BTreeSet<String>>::new());
    for (label, scope) in labels.iter().zip(&scopes) {
        if label.unique_name == "false" {
            continue;
        }
        for (index, name) in label.names.iter().enumerate() {
            let (scope, key) = scope.clone().unwrap_or_else(|| {
                (String::new(), name.forms.iter().map(|form| form.text.as_str()).collect::<Vec<_>>().join("\u{1}"))
            });
            for form in &name.forms {
                for (seen, counts) in seen.iter_mut().zip([label.cites(index), label.unique_list_option != "false"]) {
                    if counts {
                        seen.entry((form.text.clone(), scope.clone())).or_default().insert(key.clone());
                    }
                }
            }
        }
    }
    let mut changed = false;
    for (label, scope) in labels.iter_mut().zip(scopes) {
        if label.unique_name == "false" {
            continue;
        }
        let scope = scope.map(|(scope, _)| scope).unwrap_or_default();
        for index in 0..label.names.len() {
            let cites = label.cites(index);
            let name = &mut label.names[index];
            let form = |seen: &BTreeMap<(String, String), BTreeSet<String>>, before: Option<usize>| {
                name.forms
                    .iter()
                    .position(|form| seen.get(&(form.text.clone(), scope.clone())).is_some_and(|names| names.len() == 1))
                    .or(before)
                    .or(Some(0))
            };
            let shown = if cites { form(&seen[0], name.shown) } else { Some(0) };
            let listed = if label.unique_list_option == "false" { None } else { form(&seen[1], name.listed) };
            changed |= (shown, listed) != (name.shown, name.listed);
            (name.shown, name.listed) = (shown, listed);
        }
    }
    changed
}
fn tell_lists_apart(labels: &mut [Label]) -> bool {
    let lists = labels
        .iter()
        .map(|label| {
            let texts = label.names.iter().map(|name| name.forms[name.listed.unwrap_or(0)].text.clone());
            (label.unique_list_option != "false").then(|| texts.collect::<Vec<_>>()).filter(|list| !list.is_empty())
        })
        .collect::<Vec<_>>();
    // How many names each list has in common with the one most like it, which
    // is next to it in sorted order.
    let mut common = vec![0; lists.len()];
    let mut sorted = lists.iter().enumerate().filter_map(|(i, list)| Some((list.as_ref()?, i))).collect::<Vec<_>>();
    sorted.sort();
    for pair in sorted.windows(2) {
        let shared = pair[0].0.iter().zip(pair[1].0).take_while(|(a, b)| a == b).count();
        for (_, i) in pair {
            common[*i] = shared.max(common[*i]);
        }
    }
    let mut whole = BTreeMap::<&[String], usize>::new();
    let mut by_year = BTreeMap::<(&[String], &str), BTreeSet<&[String]>>::new();
    for (label, list) in labels.iter().zip(&lists) {
        let Some(list) = list else { continue };
        *whole.entry(list).or_default() += 1;
        if label.unique_list_option == "minyear" && list.len() > label.max {
            by_year.entry((&list[..label.min.min(list.len())], label.year.as_str())).or_default().insert(list);
        }
    }
    let found = labels
        .iter()
        .zip(lists.iter().zip(&common))
        .map(|(label, (list, common))| {
            let list = list.as_ref()?;
            let count = list.len();
            if count <= label.max
                || label.unique_list_option == "minyear"
                    && by_year[&(&list[..label.min.min(count)], label.year.as_str())].len() == 1
            {
                return None;
            }
            let mut shown = (common + 1).min(count);
            if shown <= 1 || shown <= label.min && label.min != count {
                return None;
            }
            let others = |other: &&&[String]| ***other != list[..];
            if shown == count && whole[&list[..]] > 1 {
                // Equal lists need no more names than tell them from a third.
                let common = whole
                    .keys()
                    .filter(others)
                    .map(|other| other.iter().zip(list).take_while(|(a, b)| a == b).count())
                    .max()
                    .filter(|&common| common > 0)?;
                shown = (common + 1).min(count);
            } else if count > shown {
                // The last name is needed only when another list differs there;
                // with minyear one of the same year, so never without a year.
                let same_year = |other: &&[String]| {
                    label.unique_list_option != "minyear"
                        || !label.year.is_empty()
                            && labels
                                .iter()
                                .zip(&lists)
                                .any(|(l, list)| l.year == label.year && list.as_deref() == Some(*other))
                };
                let differs = whole.keys().any(|other| {
                    other.len() >= shown
                        && other[shown - 1] != list[shown - 1]
                        && other[..shown - 1] == list[..shown - 1]
                        && same_year(other)
                });
                if !differs {
                    shown -= 1;
                }
            }
            Some(shown)
        })
        .collect::<Vec<_>>();
    let mut changed = false;
    for (label, found) in labels.iter_mut().zip(found) {
        if found.is_some() && found != label.unique_list {
            label.unique_list = found;
            changed = true;
        }
    }
    changed
}
/// The labels of all entries of a list, by key.
pub(super) fn labels(
    entries: &[Entry],
    root: &Xml,
    list: Option<&List>,
    warnings: &mut Vec<String>,
) -> BTreeMap<String, Label> {
    let mut labels = entries
        .iter()
        .map(|entry| {
            let names = name_fields(entry, root);
            let full_name = names.iter().find(|name| !name.starts_with("short")).cloned();
            let name = names.into_iter().next();
            let sources = option_node(root, "biblatex", "labeldatespec", Some(entry))
                .map(|node| node.children("value").map(|v| (v.text.trim(), v.attr("type"))).collect())
                .unwrap_or_else(|| vec![("date", "field"), ("nodate", "string")]);
            let date = sources
                .into_iter()
                .filter(|_| flag(root, "labeldateparts", entry, true))
                .find_map(|(source, kind)| {
                    if kind == "string" {
                        return Some((source, String::new()));
                    }
                    let prefix = source.strip_suffix("date");
                    let year = prefix.map_or(source.to_string(), |prefix| format!("{prefix}year"));
                    let end = prefix.and_then(|prefix| entry.fields.get(&format!("{prefix}endyear")));
                    let start = entry.fields.get(&year);
                    (start.is_some() || end.is_some()).then(|| {
                        let start = start.cloned().unwrap_or_default();
                        (
                            prefix.unwrap_or(source),
                            match end {
                                Some(end) if *end != start => format!("{start}\\bibdatedash {end}"),
                                _ => start,
                            },
                        )
                    })
                });
            let word = |name: &str, default: &str| option(root, "biblatex", name, Some(entry)).unwrap_or_else(|| default.into());
            let unique_name = word("uniquename", "false");
            Label {
                title: label_fields(entry, root, "labeltitlespec", &["shorttitle", "title", "maintitle"]).into_iter().next(),
                date: date.as_ref().map(|(source, _)| source.to_string()),
                year: date.map(|(_, year)| year).unwrap_or_default(),
                others: name.as_ref().is_some_and(|name| super::name_list(super::field(entry, name)).others),
                names: name.as_ref().map_or(Vec::new(), |name| label_names(entry, name, root, list, &unique_name)),
                name,
                full_name,
                unique_name,
                unique_list_option: word("uniquelist", "false"),
                max: number(root, "maxcitenames", entry, 3),
                min: number(root, "mincitenames", entry, 1),
                ..Label::default()
            }
        })
        .collect::<Vec<_>>();
    tell_apart(&mut labels);
    // How many entries have the name, the title without and with a name, and both.
    let mut works = BTreeMap::<(&str, String), usize>::new();
    let mut primary = BTreeMap::<String, BTreeSet<String>>::new();
    for (entry, label) in entries.iter().zip(&mut labels) {
        let skip = flag(root, "skiplab", entry, false);
        for work in work_keys(entry, label, root).into_iter().flatten() {
            *works.entry(work).or_default() += 1;
        }
        if label.name.is_some() {
            if let Some(first) = label.names.first().filter(|_| flag(root, "uniqueprimaryauthor", entry, false)) {
                primary.entry(first.forms[0].text.clone()).or_default().insert(first.hash.clone());
            }
        }
        if !skip && flag(root, "labelalpha", entry, true) {
            label.alpha = Some(alpha_label(entry, root, list, &label.year, "alphaothers", warnings)).filter(|alpha| !alpha.is_empty());
            label.sort_alpha = alpha_label(entry, root, list, &label.year, "sortalphaothers", warnings);
        }
        if skip {
            continue;
        }
        if flag(root, "labeldateparts", entry, true) {
            extradate(entry, root, label);
        }
        label.extraname = shown_names(entry, root, label);
        if let Some(title) = label.title.as_ref().map(|title| super::field(entry, title)) {
            if flag(root, "labeltitle", entry, false) {
                label.extratitle = Some((label.extraname.clone().unwrap_or_default(), title.into()));
            }
            if flag(root, "labeltitleyear", entry, false) {
                let year = if label.year.is_empty() { super::field(entry, "year") } else { &label.year };
                label.extratitleyear = Some((title.into(), year.into()));
            }
        }
    }
    for (entry, label) in entries.iter().zip(&mut labels) {
        [label.single_title, label.unique_title, label.unique_bare_title, label.unique_work] =
            work_keys(entry, label, root).map(|work| work.is_some_and(|work| works[&work] == 1));
        if label.name.is_some() {
            label.unique_primary_author = label
                .names
                .first()
                .and_then(|first| primary.get(&first.forms[0].text))
                .is_some_and(|hashes| hashes.len() == 1);
        }
    }
    entries.iter().map(|entry| entry.key.clone()).zip(labels).collect()
}
/// What the options singletitle, uniquetitle, uniquebaretitle and uniquework
/// compare, where they are on and the entry has it.
fn work_keys(entry: &Entry, label: &Label, root: &Xml) -> [Option<(&'static str, String)>; 4] {
    let on = |option: &'static str, key: &dyn Fn() -> Option<String>| Some((option, flag(root, option, entry, false).then(key)??));
    let names = || Some(list_hash(&super::name_list(super::field(entry, label.name.as_ref()?)), "full", None, entry, root));
    let title = || label.title.as_ref().map(|title| super::field(entry, title).to_string());
    [
        on("singletitle", &names),
        on("uniquetitle", &title),
        on("uniquebaretitle", &|| title().filter(|_| label.name.is_none())),
        on("uniquework", &|| Some(names()? + &title()?)),
    ]
}
/// The names a label shows, in the form it shows them.
fn shown_names(entry: &Entry, root: &Xml, label: &Label) -> Option<String> {
    let count = label.names.len();
    let shown = visible(count, "cite", label.unique_list, entry, root);
    // A prefix counts the same whether the label shows it or not.
    let mut text = super::name_list(super::field(entry, label.name.as_ref()?)).names[..shown]
        .iter()
        .zip(&label.names)
        .map(|(name, form)| {
            let prefix = bare(&name.prefix);
            let form = bare(&form.forms[form.shown.unwrap_or(0)].text);
            format!("{}/{prefix}", form.strip_prefix(&prefix).unwrap_or(&form))
        })
        .collect::<Vec<_>>()
        .join(";");
    if (shown < count || label.others) && !flag(root, "nohashothers", entry, false) {
        text.push('+');
    }
    Some(text)
}
/// Entries whose labels show the same names (or title) and the same date.
fn extradate(entry: &Entry, root: &Xml, label: &mut Label) {
    let context = option_node(root, "biblatex", "extradatecontext", Some(entry))
        .map(|node| node.children("value").map(|value| value.text.trim()).collect())
        .unwrap_or_else(|| vec!["labelname", "labeltitle"])
        .into_iter()
        .find_map(|context| match context {
            "labelname" => shown_names(entry, root, label),
            // A title counts as the same as an author that is one bare name.
            "labeltitle" => label.title.as_ref().map(|title| bare(super::field(entry, title)) + "/"),
            field => Some(bare(super::field(entry, field))).filter(|text| !text.is_empty()),
        });
    let mut date = String::new();
    let part = |field: &str| match field.strip_prefix("label") {
        Some("year") => Some(label.year.clone()).filter(|_| label.date.as_deref() != Some("nodate")),
        Some(part) => {
            let source = label.date.as_deref().unwrap_or("");
            entry.fields.get(&format!("{source}{part}")).cloned()
        }
        None => entry.fields.get(field).cloned(),
    };
    let scopes = root
        .child("extradatespec")
        .map(|spec| spec.children("scope").map(|scope| scope.children("field").map(|f| f.text.trim()).collect()).collect())
        .unwrap_or_else(|| vec![vec!["labelyear", "year"]]);
    for scope in scopes {
        if let Some((field, value)) = scope.into_iter().find_map(|field| Some((field, part(field)?))) {
            date.push_str(&value);
            label.extradate_scope = Some(field.into());
        }
    }
    // Without a name or title there is nothing for a letter to tell apart.
    label.extradate = context.map(|context| (context, date));
}
fn boolean(value: Option<String>, default: bool) -> bool {
    value
        .as_deref()
        .map(|v| ["1", "true"].contains(&v))
        .unwrap_or(default)
}
fn locale_name(locale: &str) -> &str {
    match locale {
        "" | "auto" | "english" | "american" | "USenglish" => "en_US",
        "british" | "UKenglish" => "en_GB",
        "german" | "ngerman" => "de_DE",
        "austrian" | "naustrian" => "de_AT",
        "french" => "fr_FR",
        "canadian" => "fr_CA",
        "swedish" => "sv_SE",
        "danish" => "da_DK",
        "norsk" | "norwegian" => "nb_NO",
        "finnish" => "fi_FI",
        "dutch" => "nl_NL",
        "spanish" => "es_ES",
        "catalan" => "ca_ES",
        "galician" => "gl_ES",
        "slovene" | "slovenian" => "sl_SI",
        "italian" => "it_IT",
        "portuguese" => "pt_PT",
        "brazilian" => "pt_BR",
        "russian" => "ru_RU",
        "polish" => "pl_PL",
        "czech" => "cs_CZ",
        "slovak" => "sk_SK",
        "hungarian" => "hu_HU",
        "turkish" => "tr_TR",
        "greek" => "el_GR",
        "korean" => "ko_KR",
        "japanese" => "ja_JP",
        "chinese" => "zh_CN",
        "arabic" => "ar",
        "hebrew" => "he",
        "icelandic" => "is_IS",
        "estonian" => "et_EE",
        "latvian" => "lv_LV",
        "lithuanian" => "lt_LT",
        "ukrainian" => "uk_UA",
        _ => locale,
    }
}
/// Hash of `init`'s primary-level collation key in the document's sort locale.
pub(super) fn sort_init_hash(init: &str, root: &Xml) -> String {
    let locale = option(root, "biblatex", "sortlocale", None).unwrap_or_else(|| "en_US".into());
    match bibliography_icu::Collator::new(locale_name(&locale), true, true) {
        Ok(collator) => super::stable_hash_bytes(&collator.primary_key(init)),
        Err(_) => super::stable_hash(&init.to_lowercase()),
    }
}
fn sort_item(value: &str, item: &Xml) -> String {
    let mut result = value.to_string();
    if !item.attr("substring_width").is_empty() || !item.attr("substring_side").is_empty() {
        let mut part = item.clone();
        if part.attr("substring_width").is_empty() {
            part.attrs.insert("substring_width".into(), "4".into());
        }
        result = substring(&result, &part);
    }
    if ["pad_width", "pad_side", "pad_char"]
        .iter()
        .any(|a| !item.attr(a).is_empty())
    {
        let width = item
            .attr("pad_width")
            .parse::<usize>()
            .unwrap_or(4)
            .min(65_536);
        let padding = item
            .attr("pad_char")
            .chars()
            .next()
            .unwrap_or('0')
            .to_string()
            .repeat(width.saturating_sub(result.chars().count()));
        result = if item.attr("pad_side") == "right" {
            format!("{result}{padding}")
        } else {
            format!("{padding}{result}")
        };
    }
    result
}
/// Text as Biber sorts it: commands and braces are no letters, a tie is a space.
fn sort_text(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(c) = rest.chars().next() {
        rest = &rest[c.len_utf8()..];
        let symbol = rest.chars().next().filter(|c| !c.is_ascii_alphabetic());
        match c {
            '\\' if symbol.is_none() => rest = rest.trim_start_matches(|c: char| c.is_ascii_alphabetic()),
            '\\' if symbol.is_some_and(|c| super::accent_mark(c.encode_utf8(&mut [0; 4])).is_some()) => rest = &rest[1..],
            '{' | '}' => {}
            '~' => out.push(' '),
            c => out.push(c),
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}
/// Text without what \DeclareNosort leaves out of the order. Undeclared, that
/// is the article of a name such as al-Khalili and an ayn.
fn without_nosort(text: &str, field: &str, root: &Xml) -> String {
    if text.is_empty() {
        return String::new();
    }
    let is_name = is_name_field(root, field);
    let Some(rules) = root.child("nosorts") else {
        return if is_name { super::without_article(text, u8::is_ascii_alphabetic) } else { text.into() };
    };
    let mut text = text.to_string();
    for rule in rules.children("nosort") {
        let set = root.children("datafieldset").find(|set| set.attr("name") == rule.attr("field"));
        let applies = set.map_or(rule.attr("field") == field, |set| {
            set.children("member")
                .any(|member| member.attr("field") == field || is_name && member.attr("datatype") == "name")
        });
        if applies {
            if let Ok((_, Some(rest))) = bibliography_icu::regex(rule.attr("value"), &text, false, Some("")) {
                text = rest;
            }
        }
    }
    text
}
/// The initials of a name part in one string.
fn joined_initials(name: &super::Name, part_name: &str) -> String {
    super::name_initial_letters(name, part_name)
        .iter()
        .map(|letters| letters.join("-"))
        .collect()
}
/// Decomposed text, whose length Biber counts.
fn decompose(text: String) -> String {
    bibliography_icu::normalize(&text, false).unwrap_or(text)
}
/// The longest value of each name part; shorter ones are padded to it, so that
/// "Smith, Zoe" sorts before "Smith Jones, Al".
type PartWidths<'a> = BTreeMap<(&'a str, bool), usize>;
fn part_widths<'a>(entries: &[Entry], root: &'a Xml) -> PartWidths<'a> {
    let model = data_model(root);
    let parts = name_parts(root);
    let mut widths = PartWidths::new();
    for entry in entries {
        for field in &model.all_name_fields {
            for name in super::name_list(super::field(entry, field)).names {
                for &part_name in &parts {
                    let text = part(&name, part_name);
                    for (initials, text) in [(false, text.to_string()), (true, joined_initials(&name, part_name))] {
                        let width = widths.entry((part_name, initials)).or_default();
                        // shortcut: text of 1000 letters is no name; longer ones sort unpadded.
                        *width = decompose(text).chars().count().min(1000).max(*width);
                    }
                }
            }
        }
    }
    widths
}
fn sort_names(entry: &Entry, field: &str, root: &Xml, list: &List, label: &Label, widths: &PartWidths) -> String {
    let names = super::name_list(super::field(entry, field)).names;
    let entry_prefix = flag(root, "useprefix", entry, false);
    let given_initials = flag(root, "sortgiveninits", entry, false);
    let wanted = entry_options(entry, root)
        .remove("sortingnamekeytemplatename")
        .unwrap_or_else(|| {
            if list.name_template.is_empty() {
                "global".into()
            } else {
                list.name_template.clone()
            }
        });
    let named = |wanted: &str| root.children("sortingnamekeytemplate").find(|n| n.attr("name") == wanted);
    let mut template = named(&wanted);
    let kind = if template.is_some_and(|template| template.attr("visibility") == "cite") { "cite" } else { "sort" };
    let unique_list = label.unique_list.filter(|_| label.name.as_deref() == Some(field));
    let shown = visible(names.len(), kind, unique_list, entry, root);
    let sort_part = |name: &super::Name, part_name: &str, initials: bool| {
        let text = if initials {
            joined_initials(name, part_name)
        } else {
            part(name, part_name).to_string()
        };
        decompose(sort_text(&without_nosort(&text, field, root)))
    };
    let mut result = names[..shown]
        .iter()
        .map(|name| {
            let prefix = name.useprefix.unwrap_or(entry_prefix);
            // As in Biber, a name's own template also holds for the names behind it.
            if let Some(own) = name.templates.get("sortingnamekeytemplatename") {
                template = named(own);
            }
            if let Some(template) = template {
                let mut keys = template.children("keypart").collect::<Vec<_>>();
                keys.sort_by_key(|n| n.attr("order").parse::<usize>().unwrap_or(0));
                keys.iter()
                    .flat_map(|key| {
                        let mut parts = key.children("part").collect::<Vec<_>>();
                        parts.sort_by_key(|n| n.attr("order").parse::<usize>().unwrap_or(0));
                        let last = parts.len();
                        parts.into_iter().enumerate().map(move |(index, part)| (index + 1 == last, part))
                    })
                    .filter(|(_, part)| part.attr("use").is_empty() || (part.attr("use") == "1") == prefix)
                    .map(|(last, part)| {
                        if part.attr("type") == "literal" {
                            return part.text.trim().to_string();
                        }
                        let name_part = part.text.trim();
                        let initials = part.attr("inits") == "1" || name_part == "given" && given_initials;
                        let value = sort_item(&sort_part(name, name_part, initials), part);
                        let width = widths.get(&(name_part, initials)).filter(|_| last && !value.is_empty()).map_or(0, |width| *width);
                        format!("{value:width$}")
                    })
                    .collect::<String>()
            } else {
                let order = if prefix {
                    ["prefix", "family", "given", "suffix"]
                } else {
                    ["family", "given", "suffix", "prefix"]
                };
                order.map(|part_name| sort_part(name, part_name, part_name == "given" && given_initials)).join(" ")
            }
        })
        .collect::<String>();
    // A list that is cut short sorts after every list that goes on.
    if shown < names.len() && !flag(root, "nosortothers", entry, false) {
        result.push('\u{10fffd}');
    }
    // A name of braces only sorts first, not by the next field.
    if result.is_empty() && !names.is_empty() {
        result.push(' ');
    }
    result
}
// Alternatives, per-sort options, final keys and refcontext locales come from
// the BCF generated by TeX. ICU sort keys are computed once per entry/group.
pub(super) fn sort(
    entries: &mut Vec<Entry>,
    list: &List,
    root: &Xml,
    labels: &mut BTreeMap<String, Label>,
    warnings: &mut Vec<String>,
) -> bool {
    let Some(template) = root
        .children("sortingtemplate")
        .find(|n| n.attr("name") == list.sorting)
    else {
        return false;
    };
    let citation_order = entries
        .iter()
        .enumerate()
        .map(|(i, e)| (e.key.clone(), i))
        .collect::<BTreeMap<_, _>>();
    let mut emitted_order = BTreeMap::new();
    for section in root.children("section").filter(|section| {
        section.attr("number")
            == if list.section.is_empty() {
                "0"
            } else {
                &list.section
            }
    }) {
        let mut star = None;
        for cite in section.children("citekey").filter(|cite| cite.attr("type") != "set") {
            let order = cite.attr("order").parse::<usize>().unwrap_or(0);
            let internal = cite.attr("intorder").parse::<usize>().unwrap_or(0);
            if cite.text.trim() == "*" {
                star.get_or_insert((order, internal));
            } else {
                emitted_order.entry(cite.text.trim().to_string()).or_insert((order, internal));
            }
        }
        // Behind another section the document goes on in a node of its own,
        // whose star replaces the one in front.
        emitted_order.extend(star.map(|place| ("*".to_string(), place)));
    }
    let star = emitted_order.get("*").map(|(order, _)| *order);
    let last_cited = emitted_order.values().map(|(order, _)| *order).max().unwrap_or(0);
    let mut groups = template.children("sort").collect::<Vec<_>>();
    groups.sort_by_key(|n| n.attr("order").parse::<usize>().unwrap_or(0));
    let global_locale =
        option(root, "biblatex", "sortlocale", None).unwrap_or_else(|| "en_US".into());
    let list_locale = if list.locale.is_empty() {
        global_locale.as_str()
    } else {
        list.locale.as_str()
    };
    let template_locale = if template.attr("locale").is_empty() {
        list_locale
    } else {
        template.attr("locale")
    };
    let global_case = boolean(option(root, "biber", "sortcase", None), true);
    let global_upper = boolean(option(root, "biber", "sortupper", None), true);
    let mut collators = Vec::new();
    for group in &groups {
        let locale = if group.attr("locale").is_empty() {
            template_locale
        } else {
            group.attr("locale")
        };
        let case_setting = if group.attr("sortcase").is_empty() {
            group.attr("sort_case")
        } else {
            group.attr("sortcase")
        };
        let upper_setting = if group.attr("sortupper").is_empty() {
            group.attr("sort_upper")
        } else {
            group.attr("sortupper")
        };
        let case = boolean(
            (!case_setting.is_empty()).then(|| case_setting.into()),
            global_case,
        );
        let upper = boolean(
            (!upper_setting.is_empty()).then(|| upper_setting.into()),
            global_upper,
        );
        match bibliography_icu::Collator::new(locale_name(locale), case, upper) {
            Ok(collator) => collators.push(collator),
            Err(error) => {
                let warning =
                    format!("Bibliography locale collation failed for '{locale}': {error}");
                if !warnings.contains(&warning) {
                    warnings.push(warning);
                }
                return false;
            }
        }
    }
    let widths = part_widths(entries, root);
    // Biber compares numbers as numbers, with anything else after them.
    let numeric = root
        .child("datamodel")
        .and_then(|model| model.child("fields"))
        .into_iter()
        .flat_map(|fields| fields.children("field"))
        .filter(|field| ["integer", "datepart"].contains(&field.attr("datatype")))
        .map(|field| field.text.trim().to_lowercase())
        .chain(["citeorder".into(), "intciteorder".into()])
        .collect::<BTreeSet<_>>();
    // \DeclareSortExclusion: fields that do not count for an entry type.
    let excluded = |list: &str, kind: &str, field: &str| {
        root.children(list)
            .filter(|node| node.attr("type") == kind)
            .flat_map(|node| &node.children)
            .any(|node| node.text.trim().eq_ignore_ascii_case(field))
    };
    let keys = entries
        .iter()
        .map(|entry| {
            let label = labels.get_mut(&entry.key).expect("every entry has a label");
            let mut result = Vec::new();
            let mut texts = String::new();
            let mut init_collator = None;
            let presort = match super::field(entry, "presort") {
                "" => root.child("presort").map_or("", |node| node.text.trim()),
                presort => presort,
            };
            let mut master = None;
            for (group, collator) in groups.iter().zip(&collators) {
                let mut items = group.children("sortitem").collect::<Vec<_>>();
                items.sort_by_key(|n| n.attr("order").parse::<usize>().unwrap_or(0));
                let number = items
                    .first()
                    .is_some_and(|item| numeric.contains(&item.text.trim().to_lowercase()));
                let mut value = String::new();
                for item in items {
                    let raw = item.text.trim();
                    let lower = raw.to_lowercase();
                    let field = match lower.as_str() {
                        "labelname" => label.name.as_deref().unwrap_or(""),
                        "labeltitle" => label.title.as_deref().unwrap_or(""),
                        field => field,
                    };
                    if [lower.as_str(), field].iter().any(|field| excluded("sortexclusion", &entry.kind, field)
                        || excluded("sortexclusion", "*", field) && !excluded("sortinclusion", &entry.kind, field))
                    {
                        continue;
                    }
                    let candidate = if item.attr("literal") == "1" {
                        raw.into()
                    } else if !super::field(entry, field).is_empty() && is_name_field(root, field) {
                        if !flag(root, &format!("use{field}"), entry, true) {
                            String::new()
                        } else {
                            sort_names(entry, field, root, list, label, &widths)
                        }
                    } else if field == "entrykey" {
                        entry.key.clone()
                    } else if field == "labelalpha" {
                        label.sort_alpha.clone()
                    } else if field == "citeorder" {
                        // With \nocite{*} the entries that are not cited in front of
                        // it follow in the order of the database.
                        match (emitted_order.get(&entry.key), star) {
                            (Some((order, _)), None) => order.to_string(),
                            (Some((order, _)), Some(star)) if *order <= star => order.to_string(),
                            (None, None) => String::new(),
                            _ => (last_cited + 1 + citation_order[&entry.key]).to_string(),
                        }
                    } else if field == "intciteorder" {
                        emitted_order.get(&entry.key).map_or(String::new(), |(_, internal)| internal.to_string())
                    } else if field == "presort" && super::field(entry, field).is_empty() {
                        root.child("presort")
                            .map(|n| n.text.clone())
                            .unwrap_or_default()
                    } else if field.strip_suffix("year").is_some_and(|prefix| {
                        super::field(entry, &format!("{prefix}dateera")) == "bce"
                    }) {
                        format!("-{}", super::field(entry, field))
                    } else {
                        sort_text(&without_nosort(super::field(entry, field), field, root))
                    };
                    if !candidate.is_empty() {
                        value = sort_item(&candidate, item);
                        break;
                    }
                }
                // The value of a "final" column is the key of its entry in every
                // later column. Its own column is blank, so entries without
                // that value do not all sort before or after this one.
                let found = master.is_some();
                if !value.is_empty() && ["1", "true"].contains(&group.attr("final")) {
                    master = Some(value.clone());
                }
                if let Some(master) = &master {
                    value = if found { master.clone() } else { String::new() };
                }
                if !(texts.is_empty() && (value.is_empty() || value == presort)) {
                    if texts.is_empty() {
                        init_collator = Some(collator);
                    }
                    texts.push_str(&value);
                }
                let desc = group.attr("direction") == "descending"
                    || group.attr("sort_direction") == "descending";
                result.push((
                    desc,
                    if number {
                        let number = value.trim().parse().ok().or_else(|| super::roman(&value)).unwrap_or(2_000_000_000);
                        (number.wrapping_sub(i64::MIN) as u64).to_be_bytes().to_vec()
                    } else {
                        collator.key(&value)
                    },
                ));
            }
            // The letter of the entry in an index of the list.
            label.sort_init = Some(texts).filter(|text| !text.is_empty()).map(|text| {
                let text = compose(&text).unwrap_or(text);
                // The zero alone stands for a missing volume.
                text.chars().find(|c| c.is_alphanumeric() && text != "0").map_or(String::new(), String::from)
            });
            label.sort_init_hash = label.sort_init.as_deref().map(|init| {
                match init_collator.or_else(|| collators.first()) {
                    Some(collator) => super::stable_hash_bytes(&collator.primary_key(init)),
                    None => super::stable_hash(&init.to_lowercase()),
                }
            });
            (entry.key.clone(), result)
        })
        .collect::<BTreeMap<_, _>>();
    entries.sort_by(|a, b| {
        for ((desc, a), (_, b)) in keys[&a.key].iter().zip(&keys[&b.key]) {
            let cmp = a.cmp(b);
            if !cmp.is_eq() {
                return if *desc { cmp.reverse() } else { cmp };
            }
        }
        std::cmp::Ordering::Equal
    });
    true
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reads_entities_sections_and_lists() {
        let source = r#"<?xml version="1.0"?><bcf:controlfile><bcf:bibdata section="1"><bcf:datasource type="file" datatype="bibtex">a&amp;b.bib</bcf:datasource></bcf:bibdata><bcf:section number="1"><bcf:citekey order="1">key&amp;1</bcf:citekey></bcf:section><bcf:datalist section="1" name="nyt/global//global/global" type="entry" sortingtemplatename="nyt"/></bcf:controlfile>"#;
        let c = read("main.tex", &mut |p| {
            if p == "main.bcf" {
                Some(source.into())
            } else {
                None
            }
        })
        .unwrap()
        .unwrap();
        assert_eq!(c.sections[0].resources[0], "a&b.bib");
        assert_eq!(c.sections[0].keys[0], "key&1");
        assert_eq!(c.sections[0].lists[0].sorting, "nyt");
    }
    #[test]
    fn aux_reads_nested_actual_keys() {
        let files = BTreeMap::from([
            (
                "main.aux",
                r"\bibstyle{plain}\bibdata{dynamic}\@input{chapter.aux}",
            ),
            ("chapter.aux", r"\citation{expanded-key}"),
        ]);
        let c = read("main.tex", &mut |p| files.get(p).map(|s| s.to_string()))
            .unwrap()
            .unwrap();
        assert_eq!(c.style, "plain");
        assert_eq!(c.sections[0].keys, ["expanded-key"]);
    }
}

fn warn_once(warnings: &mut Vec<String>, message: String) {
    if !warnings.contains(&message) {
        warnings.push(message);
    }
}
/// Text of a map step with $1 and on from the last match of its map.
fn with_captures(text: &str, digits: usize, captures: &[String]) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(position) = rest.find('$') {
        let (before, after) = (&rest[..position], &rest[position + 1..]);
        let length = after.bytes().take(digits).take_while(u8::is_ascii_digit).count();
        out.push_str(before);
        if length == 0 || before.ends_with('\\') {
            out.push('$');
            rest = after;
        } else {
            let index = after[..length].parse::<usize>().unwrap_or(0).wrapping_sub(1);
            out.push_str(captures.get(index).map_or("", String::as_str));
            rest = &after[length..];
        }
    }
    out + rest
}

/// The sets that the document itself makes with \defbibentryset, by their key.
pub(super) fn document_sets<'a>(root: &'a Xml, section: &str) -> BTreeMap<&'a str, &'a str> {
    let section = if section.is_empty() { "0" } else { section };
    root.children("section")
        .filter(|node| node.attr("number") == section)
        .flat_map(|node| node.children("citekey"))
        .filter(|node| node.attr("type") == "set")
        .map(|node| (node.text.trim(), node.attr("members")))
        .collect()
}
/// The keys a section cites, and those it names in \nocite.
pub(super) fn cited_keys<'a>(root: &'a Xml, section: &str) -> (BTreeSet<&'a str>, BTreeSet<&'a str>) {
    let section = if section.is_empty() { "0" } else { section };
    let citekeys = |nocite: bool| {
        root.children("section")
            .filter(|node| node.attr("number") == section)
            .flat_map(|node| node.children("citekey"))
            .filter(|node| (node.attr("nocite") == "1") == nocite)
            .map(|node| node.text.trim())
            .collect::<BTreeSet<_>>()
    };
    (citekeys(false), citekeys(true))
}
// Apply the maps actually emitted by biblatex. This includes installed driver
// maps (legacy entry/field names) and document-declared field/type/regex maps.
pub(super) fn sourcemap(
    entries: &mut BTreeMap<String, Entry>,
    root: &Xml,
    section: &str,
    warnings: &mut Vec<String>,
) {
    let Some(sourcemap) = root.child("sourcemap") else {
        return;
    };
    let (cited_keys, nocited_keys) = cited_keys(root, section);
    let section = if section.is_empty() { "0" } else { section };
    let all_nocited = nocited_keys.contains("*");
    let databases = root
        .children("bibdata")
        .filter(|node| node.attr("section") == section)
        .flat_map(|node| node.children("datasource"))
        .map(|node| node.text.trim())
        .collect::<Vec<_>>();
    let mut removed = Vec::new();
    for (key, entry) in entries.iter_mut() {
        let cited = cited_keys.contains(key.as_str());
        let nocited = nocited_keys.contains(key.as_str());
        for maps in sourcemap.children("maps") {
            if maps.attr("datatype") != "bibtex" && !maps.attr("datatype").is_empty() {
                continue;
            }
            for map in maps.children("map") {
                for child in &map.children {
                    if !["map_step", "per_type", "per_nottype", "per_datasource"].contains(&child.name.as_str()) {
                        let warning = format!(
                            "Bibliography sourcemap element '{}' is not yet implemented",
                            child.name
                        );
                        if !warnings.contains(&warning) {
                            warnings.push(warning);
                        }
                    }
                }
                if !["", section].contains(&map.attr("refsection")) {
                    continue;
                }
                let foreach = map.attr("map_foreach");
                if root.children("datafieldset").any(|set| set.attr("name") == foreach) {
                    warn_once(
                        warnings,
                        "Bibliography sourcemap attribute 'map_foreach' is not yet implemented for data field sets".into(),
                    );
                    continue;
                }
                if map.child("per_datasource").is_some() {
                    // Which database an entry comes from is not kept, so only
                    // a map for all of them or for none can be decided.
                    let matching = databases
                        .iter()
                        .filter(|path| {
                            let name = if path.starts_with('/') { path.rsplit('/').next().unwrap() } else { path };
                            map.children("per_datasource").any(|node| node.text.trim() == name)
                        })
                        .count();
                    if matching != databases.len() {
                        if matching > 0 {
                            warn_once(
                                warnings,
                                "Bibliography sourcemap element 'per_datasource' is not yet implemented".into(),
                            );
                        }
                        continue;
                    }
                }
                let allowed = map
                    .children("per_type")
                    .map(|n| n.text.trim())
                    .collect::<Vec<_>>();
                let forbidden = map
                    .children("per_nottype")
                    .map(|n| n.text.trim())
                    .collect::<Vec<_>>();
                if !allowed.is_empty() && !allowed.contains(&entry.kind.as_str())
                    || forbidden.contains(&entry.kind.as_str())
                {
                    continue;
                }
                let overwrite =
                    map.attr("map_overwrite") == "1" || maps.attr("map_overwrite") == "1";
                let original_type = entry.kind.clone();
                let mut last_field = String::new();
                let mut last_value = String::new();
                let mut captures = Vec::new();
                // $MAPLOOP stands for each item of a list, or of the field it names.
                let loops = entry.fields.get(&foreach.to_lowercase()).filter(|value| !value.is_empty()).map_or(foreach, String::as_str);
                let mut loops = loops.split(',').map(|item| item.trim().to_string()).collect::<Vec<_>>();
                // Perl's split drops empty items at the end.
                while !foreach.is_empty() && loops.last().is_some_and(String::is_empty) {
                    loops.pop();
                }
                for item in &loops {
                    let steps = map.children("map_step").cloned().map(|mut step| {
                        if !item.is_empty() {
                            step.attrs.values_mut().for_each(|value| *value = value.replace("$MAPLOOP", item));
                        }
                        // Field names are in lower case here, as Biber folds them.
                        for name in ["map_field_source", "map_field_target", "map_field_set", "map_notfield"] {
                            if let Some(value) = step.attrs.get_mut(name) {
                                *value = value.to_lowercase();
                            }
                        }
                        step
                    });
                    for step in steps {
                        if step.attr("map_entry_null") == "1" {
                            removed.push(key.clone());
                            break;
                        }
                        if step.attrs.contains_key("map_entrytarget") {
                            warn_once(
                                warnings,
                                "Bibliography sourcemap attribute 'map_entrytarget' is not yet implemented".into(),
                            );
                            continue;
                        }
                        let type_source = step.attr("map_type_source");
                        if !type_source.is_empty() {
                            if entry.kind != type_source {
                                if step.attr("map_final") == "1" {
                                    break;
                                } else {
                                    continue;
                                }
                            }
                            let target = step.attr("map_type_target");
                            if !target.is_empty() {
                                entry.kind = target.into();
                            }
                        }
                        let absent = step.attr("map_notfield");
                        if !absent.is_empty() && entry.fields.contains_key(absent)
                            || [
                                ("map_entrykey_citedornocited", cited || nocited),
                                ("map_entrykey_cited", cited),
                                ("map_entrykey_nocited", !cited && (nocited || all_nocited)),
                                ("map_entrykey_allnocited", all_nocited),
                                ("map_entrykey_starnocited", !(all_nocited && (cited || nocited))),
                            ]
                            .into_iter()
                            .any(|(guard, holds)| step.attr(guard) == "1" && !holds)
                        {
                            if step.attr("map_final") == "1" {
                                break;
                            } else {
                                continue;
                            }
                        }
                        if !absent.is_empty() {
                            last_field.clear();
                            last_value.clear();
                        }
                        let source = step.attr("map_field_source");
                        if !source.is_empty() {
                            // The key can be read and matched, but not changed.
                            let entrykey = source == "entrykey";
                            let value = if entrykey { Some(key) } else { entry.fields.get(source) };
                            let Some(value) = value.cloned() else {
                                if step.attr("map_final") == "1" {
                                    break;
                                } else {
                                    continue;
                                }
                            };
                            last_field = source.into();
                            last_value = value.clone();
                            let mut transformed = value.clone();
                            let pattern = if !step.attr("map_matchi").is_empty() {
                                step.attr("map_matchi")
                            } else {
                                step.attr("map_match")
                            };
                            let negated = if step.attr("map_notmatchi").is_empty() {
                                step.attr("map_notmatch")
                            } else {
                                step.attr("map_notmatchi")
                            };
                            if !pattern.is_empty() || !negated.is_empty() {
                                let pattern = if !pattern.is_empty() {
                                    pattern
                                } else {
                                    negated
                                };
                                let replacement = step
                                    .attrs
                                    .contains_key("map_replace")
                                    .then(|| step.attr("map_replace"));
                                if entrykey && replacement.is_some() {
                                    continue;
                                }
                                let insensitive = !step.attr("map_matchi").is_empty()
                                    || !step.attr("map_notmatchi").is_empty();
                                let result = if replacement.is_some() {
                                    bibliography_icu::regex(pattern, &value, insensitive, replacement)
                                } else {
                                    let pattern = with_captures(pattern, usize::MAX, &captures);
                                    if pattern.is_empty() {
                                        // Biber lets a pattern pass that its captures left empty.
                                        captures = vec!["0".into()];
                                        Ok((negated.is_empty(), None))
                                    } else {
                                        bibliography_icu::captures(&pattern, &value, insensitive).map(|found| {
                                            let matches = !found.is_empty();
                                            // Perl's failed match leaves nothing, and a
                                            // negated one that holds leaves 1.
                                            captures = match (negated.is_empty(), matches) {
                                                (false, false) => vec!["1".into()],
                                                (false, true) => Vec::new(),
                                                _ => found,
                                            };
                                            (matches, None)
                                        })
                                    }
                                };
                                match result {
                                    Ok((matches, replaced)) => {
                                        if if negated.is_empty() {
                                            !matches
                                        } else {
                                            matches
                                        } {
                                            if step.attr("map_final") == "1" {
                                                break;
                                            } else {
                                                continue;
                                            }
                                        }
                                        if let Some(replaced) = replaced {
                                            transformed = replaced;
                                        }
                                    }
                                    Err(error) => {
                                        let message=format!("Unsupported bibliography sourcemap regex '{pattern}': {error}");
                                        if !warnings.contains(&message) {
                                            warnings.push(message);
                                        }
                                        break;
                                    }
                                }
                            }
                            if step.attr("map_lowercase") == "1" {
                                transformed = transformed.to_lowercase();
                            }
                            if step.attr("map_uppercase") == "1" {
                                transformed = transformed.to_uppercase();
                            }
                            let target = step.attr("map_field_target");
                            if entrykey {
                                if !target.is_empty() {
                                    continue;
                                }
                            } else if !target.is_empty() {
                                if overwrite || !entry.fields.contains_key(target) {
                                    entry.fields.insert(target.into(), transformed);
                                    entry.fields.remove(source);
                                }
                            } else if transformed != value {
                                entry.fields.insert(source.into(), transformed);
                            }
                        }
                        let target = step.attr("map_field_set");
                        if !target.is_empty() {
                            if step.attr("map_null") == "1" {
                                entry.fields.remove(target);
                                continue;
                            }
                            if !overwrite && entry.fields.contains_key(target) {
                                if step.attr("map_final") == "1" {
                                    break;
                                } else {
                                    continue;
                                }
                            }
                            let value = if step.attr("map_origfieldval") == "1" {
                                last_value.clone()
                            } else if step.attr("map_origfield") == "1" {
                                last_field.clone()
                            } else if step.attr("map_origentrytype") == "1" {
                                original_type.clone()
                            } else {
                                with_captures(step.attr("map_field_value"), 1, &captures)
                            };
                            if value.is_empty()
                                && (step.attr("map_origfieldval") == "1" || step.attr("map_origfield") == "1")
                            {
                                continue;
                            }
                            if step.attr("map_appendstrict") == "1" {
                                // Appends only to a field that is there.
                                if let Some(field) = entry.fields.get_mut(target) {
                                    field.push_str(&value);
                                }
                            } else if step.attr("map_append") == "1" {
                                entry
                                    .fields
                                    .entry(target.into())
                                    .or_default()
                                    .push_str(&value);
                            } else {
                                entry.fields.insert(target.into(), value);
                            }
                        }
                        for attribute in step.attrs.keys() {
                            if ![
                                "map_entry_null",
                                "map_type_source",
                                "map_type_target",
                                "map_field_source",
                                "map_notfield",
                                "map_entrykey_citedornocited",
                                "map_entrykey_cited",
                                "map_entrykey_nocited",
                                "map_entrykey_allnocited",
                                "map_entrykey_starnocited",
                                "map_field_target",
                                "map_match",
                                "map_matchi",
                                "map_notmatch",
                                "map_notmatchi",
                                "map_replace",
                                "map_final",
                                "map_lowercase",
                                "map_uppercase",
                                "map_field_set",
                                "map_null",
                                "map_origfieldval",
                                "map_origfield",
                                "map_origentrytype",
                                "map_field_value",
                                "map_append",
                                "map_appendstrict",
                            ]
                            .contains(&attribute.as_str())
                            {
                                let message=format!("Bibliography sourcemap attribute '{attribute}' is not yet implemented");
                                if !warnings.contains(&message) {
                                    warnings.push(message);
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    for key in removed {
        entries.remove(&key);
    }
}

fn substring(s: &str, part: &Xml) -> String {
    let width = part.attr("substring_width").parse::<usize>().ok();
    let chars = s.chars().collect::<Vec<_>>();
    match width {
        Some(width) if part.attr("substring_side") == "right" => chars
            .into_iter()
            .rev()
            .take(width)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect(),
        Some(width) => chars.into_iter().take(width).collect(),
        None => s.into(),
    }
}
/// Text as alphabetic labels show it: letters and digits with their spaces and
/// hyphens.
pub(super) fn label_text(text: &str) -> String {
    let keep = |c: &char| c.is_alphanumeric() || matches!(c, ' ' | '-' | '\u{2010}'..='\u{2015}' | '\u{300}'..='\u{36f}');
    let kept = sort_text(text).chars().filter(keep).collect::<String>();
    kept.split_whitespace().collect::<Vec<_>>().join(" ")
}
/// The alphabetic label of an entry. `others` names the option with the mark of
/// a cut list: alphaothers in the label, sortalphaothers in its sorting form.
pub(super) fn alpha_label(
    entry: &Entry,
    root: &Xml,
    list: Option<&List>,
    label_year: &str,
    others: &str,
    warnings: &mut Vec<String>,
) -> String {
    let Some(template) = [entry.kind.as_str(), "global"]
        .iter()
        .find_map(|kind| root.children("labelalphatemplate").find(|n| n.attr("type") == *kind))
    else {
        return super::alpha_label(entry);
    };
    let label_name = name_fields(entry, root).into_iter().next();
    let mut authors = super::name_list(label_name.as_ref().map_or("", |name| super::field(entry, name)));
    // Biber cuts a list longer than maxalphanames to minalphanames names and
    // appends alphaothers; ifnames counts the names that are left.
    let shown = visible(authors.names.len(), "alpha", None, entry, root);
    let others = if shown < authors.names.len() || authors.others {
        option(root, "biblatex", others, None).unwrap_or_else(|| "+".into())
    } else {
        String::new()
    };
    authors.names.truncate(shown);
    let authors = authors.names;
    let mut elements = template.children("labelelement").collect::<Vec<_>>();
    elements.sort_by_key(|n| n.attr("order").parse::<usize>().unwrap_or(0));
    let mut result = String::new();
    for element in elements {
        for part in element.children("labelpart") {
            // A number of names, or a range such as 2-3 or 4-.
            let (from, to) = part.attr("ifnames").split_once('-').unwrap_or((part.attr("ifnames"), part.attr("ifnames")));
            if from.parse::<usize>().is_ok_and(|from| authors.len() < from) || to.parse::<usize>().is_ok_and(|to| authors.len() > to) {
                continue;
            }
            if !part.attr("substring_width").is_empty()
                && part.attr("substring_width").parse::<usize>().is_err()
            {
                let warning = format!(
                    "Bibliography variable-width labelalpha '{}' is not yet implemented",
                    part.attr("substring_width")
                );
                if !warnings.contains(&warning) {
                    warnings.push(warning);
                }
            }
            let raw_field = part.text.trim();
            let field_lower = raw_field.to_lowercase();
            let field = field_lower.as_str();
            let known_field = root
                .child("datamodel")
                .and_then(|model| model.child("fields"))
                .map(|fields| {
                    fields
                        .children("field")
                        .any(|node| node.text.trim().eq_ignore_ascii_case(raw_field))
                })
                .unwrap_or(false);
            let value = if part.attr("literal") == "1"
                || (!known_field
                    && !["labelname", "labelyear", "year", "labeltitle", "entrykey", "citekey"].contains(&field)
                    && !entry.fields.contains_key(field))
            {
                raw_field.chars().map(|c| if "_^$#%&".contains(c) { format!("\\{c}") } else { c.to_string() }).collect()
            } else if field == "labelname" || label_name.as_deref() == Some(field) {
                let entry_useprefix = flag(root, "useprefix", entry, false);
                let wanted_name_template = entry_options(entry, root)
                    .remove("labelalphanametemplatename")
                    .or_else(|| list.map(|l| l.alpha_name_template.clone()))
                    .filter(|name| !name.is_empty())
                    .unwrap_or_else(|| "global".into());
                let mut name_template = root
                    .children("labelalphanametemplate")
                    .find(|n| n.attr("name") == wanted_name_template)
                    .or_else(|| {
                        root.children("labelalphanametemplate")
                            .find(|n| n.attr("name") == "global")
                    });
                authors
                    .iter()
                    .map(|name| {
                        let useprefix = name.useprefix.unwrap_or(entry_useprefix);
                        if let Some(own) = name.templates.get("labelalphanametemplatename") {
                            name_template = root.children("labelalphanametemplate").find(|n| n.attr("name") == own).or(name_template);
                        }
                        if let Some(tmpl) = name_template {
                            let mut nameparts = tmpl.children("namepart").collect::<Vec<_>>();
                            nameparts.sort_by_key(|np| np.attr("order").parse::<usize>().unwrap_or(0));
                            let mut built = String::new();
                            for np in nameparts {
                                let part_name = np.text.trim();
                                let use_attr = np.attr("use");
                                if !use_attr.is_empty() {
                                    let active = if part_name == "prefix" {
                                        useprefix
                                    } else {
                                        flag(root, &format!("use{part_name}"), entry, true)
                                    };
                                    if (use_attr == "1") != active {
                                        continue;
                                    }
                                }
                                let text = label_text(super::bibliography_control::part(name, part_name));
                                if text.is_empty() {
                                    continue;
                                }
                                let spec = if !np.attr("substring_width").is_empty()
                                    || !np.attr("substring_side").is_empty()
                                {
                                    np
                                } else {
                                    part
                                };
                                if np.attr("substring_compound") == "1" {
                                    for word in text.split([' ', '-']).filter(|w| !w.is_empty()) {
                                        built.push_str(&substring(word, spec));
                                    }
                                } else {
                                    built.push_str(&substring(&text, spec));
                                }
                            }
                            built
                        } else {
                            let prefix = label_text(&name.prefix)
                                .split([' ', '-'])
                                .filter(|_| useprefix)
                                .filter_map(|word| word.chars().next())
                                .collect::<String>();
                            format!("{prefix}{}", substring(&label_text(&name.family), part))
                        }
                    })
                    .collect::<String>()
                    + if part.attr("noalphaothers") == "1" { "" } else { &others }
            } else if field == "labelyear" || field == "year" {
                let year = label_text(if field == "year" { super::field(entry, "year") } else { label_year });
                if year.is_empty() || year == "0" {
                    String::new()
                } else if super::field(entry, "dateera") == "bce" {
                    substring(&format!("-{year}"), part)
                } else {
                    substring(&year, part)
                }
            } else if ["entrykey", "citekey"].contains(&field) {
                substring(&entry.key, part)
            } else if field == "labeltitle" {
                let title = label_fields(entry, root, "labeltitlespec", &["shorttitle", "title", "maintitle"]).into_iter().next();
                substring(&label_text(title.as_ref().map_or("", |title| super::field(entry, title))), part)
            } else if ["shorthand", "label", "sortkey"].contains(&field) {
                substring(super::field(entry, field), part)
            } else {
                substring(&label_text(super::field(entry, field)), part)
            };
            if value.is_empty() {
                continue;
            }
            result.push_str(&value);
            if part.attr("final") == "1" {
                return result;
            }
            for attribute in part.attrs.keys() {
                if ![
                    "literal",
                    "ifnames",
                    "noalphaothers",
                    "final",
                    "substring_width",
                    "substring_side",
                ]
                .contains(&attribute.as_str())
                {
                    let warning = format!(
                        "Bibliography labelalpha attribute '{attribute}' is not yet implemented"
                    );
                    if !warnings.contains(&warning) {
                        warnings.push(warning);
                    }
                }
            }
            break;
        }
    }
    result
}
