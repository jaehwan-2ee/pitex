//! Port of `Packages/TexCore/Sources/LanguageCore/CompletionVocabulary.swift`
//! — project-defined commands/environments/packages and the built-in
//! completion catalogue. Keep both files identical for parity.

use std::collections::{BTreeMap, BTreeSet};

use crate::symbols::{SymbolCategory, TEX_SYMBOLS};

/// Names a project contributes to completion: commands it defines
/// (`\newcommand`, `\def`, `\DeclareMathOperator`, …), environments it
/// defines or uses, and the packages/classes it loads. No leading `\`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CompletionVocabulary {
    pub commands: BTreeSet<String>,
    pub environments: BTreeSet<String>,
    pub packages: BTreeSet<String>,
}

const COMMAND_DEFINERS: &[&str] = &[
    "newcommand",
    "renewcommand",
    "providecommand",
    "DeclareRobustCommand",
    "DeclareMathOperator",
    "NewDocumentCommand",
    "RenewDocumentCommand",
    "ProvideDocumentCommand",
    "DeclareDocumentCommand",
];
const PRIMITIVE_DEFINERS: &[&str] = &["def", "gdef", "edef", "xdef", "let"];
const ENVIRONMENT_DEFINERS: &[&str] = &[
    "newenvironment",
    "renewenvironment",
    "NewDocumentEnvironment",
    "RenewDocumentEnvironment",
    "newtheorem",
    "begin",
];
const PACKAGE_LOADERS: &[&str] = &["usepackage", "RequirePackage", "documentclass"];
const VERBATIM_NAMES: &[&str] = &[
    "verbatim",
    "verbatim*",
    "Verbatim",
    "lstlisting",
    "minted",
    "comment",
];

impl CompletionVocabulary {
    pub fn extend(&mut self, other: &CompletionVocabulary) {
        self.commands.extend(other.commands.iter().cloned());
        self.environments.extend(other.environments.iter().cloned());
        self.packages.extend(other.packages.iter().cloned());
    }

    /// Scans one LaTeX source for definitions, environments and packages,
    /// skipping comments, `\verb` and verbatim-like environments.
    pub fn scan(source: &str) -> CompletionVocabulary {
        let bytes = source.as_bytes();
        let mut result = CompletionVocabulary::default();
        let mut index = 0;
        while index < bytes.len() {
            if bytes[index] == b'%' {
                while index < bytes.len() && bytes[index] != b'\n' && bytes[index] != b'\r' {
                    index += 1;
                }
                continue;
            }
            if bytes[index] != b'\\' {
                index += 1;
                continue;
            }
            index += 1;
            let name_start = index;
            while index < bytes.len() && is_letter(bytes[index]) {
                index += 1;
            }
            if index == name_start {
                index += 1;
                continue;
            }
            let command = text(bytes, name_start, index);
            if command == "verb" {
                if index < bytes.len() {
                    let delimiter = bytes[index];
                    index += 1;
                    while index < bytes.len()
                        && bytes[index] != delimiter
                        && bytes[index] != b'\n'
                        && bytes[index] != b'\r'
                    {
                        index += 1;
                    }
                    if index < bytes.len() {
                        index += 1;
                    }
                }
                continue;
            }
            if PRIMITIVE_DEFINERS.contains(&command.as_str()) {
                if let Some((name, end)) = control_sequence(index, bytes) {
                    result.commands.insert(name);
                    index = end;
                }
                continue;
            }
            let is_definer = COMMAND_DEFINERS.contains(&command.as_str());
            let is_environment = ENVIRONMENT_DEFINERS.contains(&command.as_str());
            let is_loader = PACKAGE_LOADERS.contains(&command.as_str());
            if !(is_definer || is_environment || is_loader) {
                continue;
            }
            let mut cursor = skip_whitespace(index, bytes);
            if cursor < bytes.len() && bytes[cursor] == b'*' {
                cursor = skip_whitespace(cursor + 1, bytes);
            }
            if is_definer {
                if let Some((name, end)) = control_sequence(cursor, bytes) {
                    result.commands.insert(name);
                    index = end;
                } else if let Some(group) = group(cursor, bytes) {
                    if let Some((name, _)) = control_sequence(group.0, bytes) {
                        result.commands.insert(name);
                        index = group.2;
                    }
                }
                continue;
            }
            if is_loader {
                if let Some(options) = optional(cursor, bytes) {
                    cursor = options;
                }
                let Some(group) = group(cursor, bytes) else { continue };
                for name in text(bytes, group.0, group.1).split(',') {
                    let package = name.trim();
                    if !package.is_empty() {
                        result.packages.insert(package.to_string());
                    }
                }
                index = group.2;
                continue;
            }
            let Some(group) = group(cursor, bytes) else { continue };
            let name = text(bytes, group.0, group.1).trim().to_string();
            index = group.2;
            if name.is_empty() || name.contains('\\') {
                continue;
            }
            if command == "begin" && VERBATIM_NAMES.contains(&name.as_str()) {
                let marker = format!("\\end{{{name}}}");
                index = find(marker.as_bytes(), bytes, index)
                    .map(|at| at + marker.len())
                    .unwrap_or(bytes.len());
            }
            result.environments.insert(name);
        }
        result
    }
}

/// `\name` (letters) at `start` after optional whitespace.
fn control_sequence(start: usize, bytes: &[u8]) -> Option<(String, usize)> {
    let mut index = skip_whitespace(start, bytes);
    if index >= bytes.len() || bytes[index] != b'\\' {
        return None;
    }
    index += 1;
    let name_start = index;
    while index < bytes.len() && is_letter(bytes[index]) {
        index += 1;
    }
    (index > name_start).then(|| (text(bytes, name_start, index), index))
}

fn optional(start: usize, bytes: &[u8]) -> Option<usize> {
    let index = skip_whitespace(start, bytes);
    if index >= bytes.len() || bytes[index] != b'[' {
        return None;
    }
    let mut depth = 0i32;
    for (cursor, byte) in bytes.iter().enumerate().skip(index) {
        if *byte == b'[' {
            depth += 1;
        }
        if *byte == b']' {
            depth -= 1;
            if depth == 0 {
                return Some(cursor + 1);
            }
        }
    }
    None
}

/// `(content_start, content_end, end)` of the `{…}` group at `start`.
fn group(start: usize, bytes: &[u8]) -> Option<(usize, usize, usize)> {
    let mut index = skip_whitespace(start, bytes);
    if index >= bytes.len() || bytes[index] != b'{' {
        return None;
    }
    let content_start = index + 1;
    let mut depth = 1;
    index += 1;
    while index < bytes.len() {
        if bytes[index] == b'\\' {
            index += 2;
            continue;
        }
        if bytes[index] == b'{' {
            depth += 1;
        }
        if bytes[index] == b'}' {
            depth -= 1;
            if depth == 0 {
                return Some((content_start, index, index + 1));
            }
        }
        index += 1;
    }
    None
}

fn find(needle: &[u8], bytes: &[u8], start: usize) -> Option<usize> {
    if needle.len() > bytes.len() || start > bytes.len() - needle.len() {
        return None;
    }
    (start..=bytes.len() - needle.len()).find(|&at| &bytes[at..at + needle.len()] == needle)
}

fn skip_whitespace(start: usize, bytes: &[u8]) -> usize {
    let mut index = start;
    while index < bytes.len() && matches!(bytes[index], b' ' | b'\t' | b'\n' | b'\r') {
        index += 1;
    }
    index
}

fn text(bytes: &[u8], start: usize, end: usize) -> String {
    String::from_utf8_lossy(&bytes[start..end.min(bytes.len())]).into_owned()
}

fn is_letter(byte: u8) -> bool {
    byte.is_ascii_alphabetic()
}

/// Built-in completion catalogue: LaTeX kernel commands and environments,
/// the symbol palette's commands, and per-package lists offered only when
/// the project loads that package. Mirrors Swift `CommandCatalogue`.
pub struct CommandCatalogue;

const CORE_COMMANDS: &[&str] = &[
    "Alph", "Huge", "LARGE", "Large", "Roman", "addtocounter", "addtolength", "alph", "appendix",
    "arabic", "author", "bar", "begin", "bfseries", "bibliography", "bibliographystyle", "big",
    "bigskip", "caption", "centering", "chapter", "cite", "cleardoublepage", "clearpage", "date",
    "ddot", "documentclass", "dot", "emph", "end", "fbox", "footnote", "footnotemark",
    "footnotesize", "footnotetext", "frac", "framebox", "hat", "hfill", "hline", "hspace", "huge",
    "include", "includeonly", "indent", "input", "item", "itshape", "label", "large", "ldots",
    "left", "linebreak", "linewidth", "listoffigures", "listoftables", "makebox", "maketitle",
    "mathbf", "mathcal", "mathit", "mathrm", "mathsf", "mathtt", "mbox", "mdseries", "medskip",
    "multicolumn", "newcommand", "newcounter", "newenvironment", "newline", "newpage",
    "newtheorem", "nocite", "noindent", "normalfont", "normalsize", "overline", "pagebreak",
    "pageref", "paragraph", "par", "parbox", "part", "providecommand", "raggedleft",
    "raggedright", "ref", "renewcommand", "renewenvironment", "right", "rmfamily", "scriptsize",
    "scshape", "section", "setcounter", "setlength", "sffamily", "small", "smallskip", "sqrt",
    "stepcounter", "subparagraph", "subsection", "subsubsection", "tableofcontents", "textbf",
    "textheight", "textit", "textmd", "textnormal", "textrm", "textsc", "textsf", "textsl",
    "texttt", "textup", "textwidth", "thanks", "tilde", "tiny", "title", "today", "ttfamily",
    "underline", "upshape", "usepackage", "vec", "vfill", "vspace", "widehat", "widetilde",
];

const CORE_ENVIRONMENTS: &[&str] = &[
    "abstract", "array", "center", "description", "displaymath", "document", "enumerate",
    "eqnarray", "equation", "figure", "figure*", "flushleft", "flushright", "itemize", "math",
    "minipage", "quotation", "quote", "table", "table*", "tabular", "tabular*", "thebibliography",
    "titlepage", "verbatim", "verse",
];

/// Package (or class) → (commands, environments) it provides.
const PACKAGES: &[(&str, &[&str], &[&str])] = &[
    (
        "amsmath",
        &[
            "DeclareMathOperator", "binom", "boxed", "cfrac", "dbinom", "dfrac", "eqref",
            "intertext", "notag", "numberwithin", "operatorname", "substack", "tag", "tbinom",
            "text", "tfrac",
        ],
        &[
            "Bmatrix", "Vmatrix", "align", "align*", "aligned", "alignat", "alignat*", "bmatrix",
            "cases", "equation*", "flalign", "flalign*", "gather", "gather*", "gathered", "matrix",
            "multline", "multline*", "pmatrix", "smallmatrix", "split", "subequations", "vmatrix",
        ],
    ),
    ("amssymb", &["mathbb", "mathfrak"], &[]),
    ("amsthm", &["qedhere", "theoremstyle"], &["proof"]),
    (
        "graphicx",
        &["graphicspath", "includegraphics", "resizebox", "rotatebox", "scalebox"],
        &[],
    ),
    (
        "hyperref",
        &["autoref", "href", "hypersetup", "hyperref", "nameref", "url"],
        &[],
    ),
    ("url", &["url"], &[]),
    (
        "cleveref",
        &["Cref", "Crefrange", "cref", "crefrange", "labelcref"],
        &[],
    ),
    ("varioref", &["Vref", "vref"], &[]),
    (
        "natbib",
        &[
            "Citealp", "Citealt", "Citeauthor", "Citep", "Citet", "citealp", "citealt",
            "citeauthor", "citep", "citet", "citeyear", "citeyearpar",
        ],
        &[],
    ),
    (
        "biblatex",
        &[
            "Parencite", "Textcite", "addbibresource", "autocite", "footcite", "parencite",
            "printbibliography", "smartcite", "supercite", "textcite",
        ],
        &[],
    ),
    ("xcolor", &["color", "colorbox", "definecolor", "textcolor"], &[]),
    ("booktabs", &["bottomrule", "cmidrule", "midrule", "toprule"], &[]),
    (
        "tikz",
        &["draw", "fill", "node", "path", "usetikzlibrary"],
        &["scope", "tikzpicture"],
    ),
    (
        "listings",
        &["lstinline", "lstinputlisting", "lstset"],
        &["lstlisting"],
    ),
    ("siunitx", &["SI", "num", "qty", "si", "unit"], &[]),
    ("subcaption", &["subcaptionbox"], &["subfigure", "subtable"]),
    ("geometry", &["geometry", "newgeometry"], &[]),
    ("enumitem", &["setlist"], &[]),
    ("todonotes", &["listoftodos", "todo"], &[]),
    ("multirow", &["multirow"], &[]),
    ("algorithm2e", &["KwData", "KwResult", "SetKwInOut"], &["algorithm"]),
    ("algorithm", &[], &["algorithm"]),
    (
        "algpseudocode",
        &[
            "ElsIf", "Else", "EndFor", "EndIf", "EndWhile", "For", "If", "Return", "State",
            "While",
        ],
        &["algorithmic"],
    ),
];

/// Document classes `\documentclass{…}` completes.
const CLASSES: &[&str] = &[
    "amsart", "amsbook", "amsproc", "article", "beamer", "book", "letter", "memoir", "report",
    "scrartcl", "scrbook", "scrreprt",
];

/// Packages a loaded package or class pulls in.
const IMPLIED: &[(&str, &[&str])] = &[
    ("mathtools", &["amsmath"]),
    ("amsart", &["amsmath", "amsthm", "amssymb"]),
    ("amsbook", &["amsmath", "amsthm", "amssymb"]),
    ("amsproc", &["amsmath", "amsthm", "amssymb"]),
    ("tikz", &["xcolor"]),
    ("cleveref", &["hyperref"]),
    ("algorithm2e", &["algorithm"]),
];

impl CommandCatalogue {
    fn expand(loaded: &BTreeSet<String>) -> BTreeSet<String> {
        let mut result = loaded.clone();
        let mut queue: Vec<String> = loaded.iter().cloned().collect();
        while let Some(package) = queue.pop() {
            for (name, implied) in IMPLIED {
                if *name != package {
                    continue;
                }
                for implied in *implied {
                    if result.insert(implied.to_string()) {
                        queue.push(implied.to_string());
                    }
                }
            }
        }
        result
    }

    fn package_table() -> BTreeMap<&'static str, (&'static [&'static str], &'static [&'static str])> {
        PACKAGES
            .iter()
            .map(|(name, commands, environments)| (*name, (*commands, *environments)))
            .collect()
    }

    /// Every command name (no `\`) available with `vocabulary` loaded.
    pub fn commands(vocabulary: &CompletionVocabulary) -> BTreeSet<String> {
        let loaded = Self::expand(&vocabulary.packages);
        let mut names: BTreeSet<String> = CORE_COMMANDS.iter().map(|c| c.to_string()).collect();
        names.extend(vocabulary.commands.iter().cloned());
        for symbol in TEX_SYMBOLS {
            let is_ams = matches!(
                symbol.category,
                SymbolCategory::AmsDelimiters
                    | SymbolCategory::AmsGreekHebrew
                    | SymbolCategory::AmsBinaryOperators
                    | SymbolCategory::AmsBinaryRelations
                    | SymbolCategory::AmsArrows
            );
            if is_ams && !loaded.contains("amssymb") {
                continue;
            }
            let Some(name) = symbol.command.strip_prefix('\\') else { continue };
            if !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphabetic()) {
                names.insert(name.to_string());
            }
        }
        let table = Self::package_table();
        for package in &loaded {
            if let Some((commands, _)) = table.get(package.as_str()) {
                names.extend(commands.iter().map(|c| c.to_string()));
            }
        }
        names
    }

    /// Every package name the catalogue knows.
    pub fn packages() -> BTreeSet<String> {
        PACKAGES
            .iter()
            .map(|(name, _, _)| *name)
            .chain(IMPLIED.iter().map(|(name, _)| *name))
            .filter(|name| !CLASSES.contains(name))
            .map(String::from)
            .collect()
    }

    /// Every document class name the catalogue knows.
    pub fn classes() -> BTreeSet<String> {
        CLASSES.iter().map(|name| name.to_string()).collect()
    }

    /// Every environment name available with `vocabulary` loaded.
    pub fn environments(vocabulary: &CompletionVocabulary) -> BTreeSet<String> {
        let mut names: BTreeSet<String> = CORE_ENVIRONMENTS.iter().map(|e| e.to_string()).collect();
        names.extend(vocabulary.environments.iter().cloned());
        let table = Self::package_table();
        for package in Self::expand(&vocabulary.packages) {
            if let Some((_, environments)) = table.get(package.as_str()) {
                names.extend(environments.iter().map(|e| e.to_string()));
            }
        }
        names
    }
}
