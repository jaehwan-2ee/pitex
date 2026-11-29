import Foundation

/// Names a project contributes to completion: commands it defines
/// (`\newcommand`, `\def`, `\DeclareMathOperator`, …), environments it
/// defines or uses, and the packages/classes it loads. Names carry no
/// leading `\`. Mirrored by `completion::CompletionVocabulary` in Rust.
public struct CompletionVocabulary: Hashable, Codable, Sendable {
    public var commands: Set<String>
    public var environments: Set<String>
    public var packages: Set<String>

    public init(commands: Set<String> = [], environments: Set<String> = [], packages: Set<String> = []) {
        self.commands = commands
        self.environments = environments
        self.packages = packages
    }

    public mutating func formUnion(_ other: CompletionVocabulary) {
        commands.formUnion(other.commands)
        environments.formUnion(other.environments)
        packages.formUnion(other.packages)
    }

    private static let commandDefiners: Set<String> = [
        "newcommand", "renewcommand", "providecommand", "DeclareRobustCommand",
        "DeclareMathOperator", "NewDocumentCommand", "RenewDocumentCommand",
        "ProvideDocumentCommand", "DeclareDocumentCommand",
    ]
    private static let primitiveDefiners: Set<String> = ["def", "gdef", "edef", "xdef", "let"]
    private static let environmentDefiners: Set<String> = [
        "newenvironment", "renewenvironment", "NewDocumentEnvironment",
        "RenewDocumentEnvironment", "newtheorem", "begin",
    ]
    private static let packageLoaders: Set<String> = ["usepackage", "RequirePackage", "documentclass"]
    private static let verbatimNames: Set<String> = ["verbatim", "verbatim*", "Verbatim", "lstlisting", "minted", "comment"]

    /// Scans one LaTeX source for definitions, environments and packages,
    /// skipping comments, `\verb` and verbatim-like environments.
    public static func scan(_ source: String) -> CompletionVocabulary {
        let bytes = Array(source.utf8)
        var result = CompletionVocabulary()
        var index = 0
        while index < bytes.count {
            if bytes[index] == 37 {
                while index < bytes.count, bytes[index] != 10, bytes[index] != 13 { index += 1 }
                continue
            }
            guard bytes[index] == 92 else { index += 1; continue }
            index += 1
            let nameStart = index
            while index < bytes.count, isLetter(bytes[index]) { index += 1 }
            if index == nameStart { index += 1; continue }
            let command = text(bytes, nameStart, index)
            if command == "verb" {
                if index < bytes.count {
                    let delimiter = bytes[index]
                    index += 1
                    while index < bytes.count, bytes[index] != delimiter, bytes[index] != 10, bytes[index] != 13 { index += 1 }
                    if index < bytes.count { index += 1 }
                }
                continue
            }
            if primitiveDefiners.contains(command) {
                if let (name, end) = controlSequence(after: index, bytes: bytes) {
                    result.commands.insert(name)
                    index = end
                }
                continue
            }
            let isDefiner = commandDefiners.contains(command)
            let isEnvironment = environmentDefiners.contains(command)
            let isLoader = packageLoaders.contains(command)
            guard isDefiner || isEnvironment || isLoader else { continue }
            var cursor = skipWhitespace(index, bytes)
            if cursor < bytes.count, bytes[cursor] == 42 { cursor = skipWhitespace(cursor + 1, bytes) }
            if isDefiner {
                if let (name, end) = controlSequence(after: cursor, bytes: bytes) {
                    result.commands.insert(name)
                    index = end
                } else if let group = group(after: cursor, bytes: bytes),
                          let (name, _) = controlSequence(after: group.contentStart, bytes: bytes) {
                    result.commands.insert(name)
                    index = group.end
                }
                continue
            }
            if isLoader {
                if let options = optional(after: cursor, bytes: bytes) { cursor = options }
                guard let group = group(after: cursor, bytes: bytes) else { continue }
                for name in text(bytes, group.contentStart, group.contentEnd).split(separator: ",") {
                    let package = trimmed(String(name))
                    if !package.isEmpty { result.packages.insert(package) }
                }
                index = group.end
                continue
            }
            guard let group = group(after: cursor, bytes: bytes) else { continue }
            let name = trimmed(text(bytes, group.contentStart, group.contentEnd))
            index = group.end
            guard !name.isEmpty, !name.contains("\\") else { continue }
            result.environments.insert(name)
            if command == "begin", verbatimNames.contains(name) {
                let marker = Array(("\\end{" + name + "}").utf8)
                index = find(marker, in: bytes, from: index).map { $0 + marker.count } ?? bytes.count
            }
        }
        return result
    }

    /// `\name` (letters) at `start` after optional whitespace.
    private static func controlSequence(after start: Int, bytes: [UInt8]) -> (String, Int)? {
        var index = skipWhitespace(start, bytes)
        guard index < bytes.count, bytes[index] == 92 else { return nil }
        index += 1
        let nameStart = index
        while index < bytes.count, isLetter(bytes[index]) { index += 1 }
        guard index > nameStart else { return nil }
        return (text(bytes, nameStart, index), index)
    }

    private static func optional(after start: Int, bytes: [UInt8]) -> Int? {
        let index = skipWhitespace(start, bytes)
        guard index < bytes.count, bytes[index] == 91 else { return nil }
        var depth = 0
        var cursor = index
        while cursor < bytes.count {
            if bytes[cursor] == 91 { depth += 1 }
            if bytes[cursor] == 93 {
                depth -= 1
                if depth == 0 { return cursor + 1 }
            }
            cursor += 1
        }
        return nil
    }

    private static func group(after start: Int, bytes: [UInt8]) -> (contentStart: Int, contentEnd: Int, end: Int)? {
        var index = skipWhitespace(start, bytes)
        guard index < bytes.count, bytes[index] == 123 else { return nil }
        let contentStart = index + 1
        var depth = 1
        index += 1
        while index < bytes.count {
            if bytes[index] == 92 { index += 2; continue }
            if bytes[index] == 123 { depth += 1 }
            if bytes[index] == 125 {
                depth -= 1
                if depth == 0 { return (contentStart, index, index + 1) }
            }
            index += 1
        }
        return nil
    }

    private static func find(_ needle: [UInt8], in bytes: [UInt8], from start: Int) -> Int? {
        guard needle.count <= bytes.count, start <= bytes.count - needle.count else { return nil }
        for index in start...(bytes.count - needle.count) where bytes[index..<(index + needle.count)].elementsEqual(needle) {
            return index
        }
        return nil
    }

    private static func skipWhitespace(_ start: Int, _ bytes: [UInt8]) -> Int {
        var index = start
        while index < bytes.count, bytes[index] == 32 || bytes[index] == 9 || bytes[index] == 10 || bytes[index] == 13 { index += 1 }
        return index
    }

    private static func text(_ bytes: [UInt8], _ start: Int, _ end: Int) -> String {
        String(decoding: bytes[start..<min(end, bytes.count)], as: UTF8.self)
    }

    private static func trimmed(_ value: String) -> String {
        value.trimmingCharacters(in: .whitespacesAndNewlines)
    }

    private static func isLetter(_ byte: UInt8) -> Bool {
        (byte >= 65 && byte <= 90) || (byte >= 97 && byte <= 122)
    }
}

/// Built-in completion catalogue: LaTeX kernel commands and environments,
/// the symbol palette's commands, and per-package lists offered only when
/// the project loads that package. Mirrored by `catalogue` in Rust.
public enum CommandCatalogue {
    static let coreCommands: [String] = [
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
    ]

    static let coreEnvironments: [String] = [
        "abstract", "array", "center", "description", "displaymath", "document", "enumerate",
        "eqnarray", "equation", "figure", "figure*", "flushleft", "flushright", "itemize", "math",
        "minipage", "quotation", "quote", "table", "table*", "tabular", "tabular*", "thebibliography",
        "titlepage", "verbatim", "verse",
    ]

    /// Package (or class) → commands and environments it provides.
    static let packages: [String: (commands: [String], environments: [String])] = [
        "amsmath": (["DeclareMathOperator", "binom", "boxed", "cfrac", "dbinom", "dfrac", "eqref",
                     "intertext", "notag", "numberwithin", "operatorname", "substack", "tag",
                     "tbinom", "text", "tfrac"],
                    ["Bmatrix", "Vmatrix", "align", "align*", "aligned", "alignat", "alignat*",
                     "bmatrix", "cases", "equation*", "flalign", "flalign*", "gather", "gather*",
                     "gathered", "matrix", "multline", "multline*", "pmatrix", "smallmatrix",
                     "split", "subequations", "vmatrix"]),
        "amssymb": (["mathbb", "mathfrak"], []),
        "amsthm": (["qedhere", "theoremstyle"], ["proof"]),
        "graphicx": (["graphicspath", "includegraphics", "resizebox", "rotatebox", "scalebox"], []),
        "hyperref": (["autoref", "href", "hypersetup", "hyperref", "nameref", "url"], []),
        "url": (["url"], []),
        "cleveref": (["Cref", "Crefrange", "cref", "crefrange", "labelcref"], []),
        "varioref": (["Vref", "vref"], []),
        "natbib": (["Citealp", "Citealt", "Citeauthor", "Citep", "Citet", "citealp", "citealt",
                    "citeauthor", "citep", "citet", "citeyear", "citeyearpar"], []),
        "biblatex": (["Parencite", "Textcite", "addbibresource", "autocite", "footcite",
                      "parencite", "printbibliography", "smartcite", "supercite", "textcite"], []),
        "xcolor": (["color", "colorbox", "definecolor", "textcolor"], []),
        "booktabs": (["bottomrule", "cmidrule", "midrule", "toprule"], []),
        "tikz": (["draw", "fill", "node", "path", "usetikzlibrary"], ["scope", "tikzpicture"]),
        "listings": (["lstinline", "lstinputlisting", "lstset"], ["lstlisting"]),
        "siunitx": (["SI", "num", "qty", "si", "unit"], []),
        "subcaption": (["subcaptionbox"], ["subfigure", "subtable"]),
        "geometry": (["geometry", "newgeometry"], []),
        "enumitem": (["setlist"], []),
        "todonotes": (["listoftodos", "todo"], []),
        "multirow": (["multirow"], []),
        "algorithm2e": (["KwData", "KwResult", "SetKwInOut"], ["algorithm"]),
        "algorithm": ([], ["algorithm"]),
        "algpseudocode": (["ElsIf", "Else", "EndFor", "EndIf", "EndWhile", "For", "If", "Return",
                          "State", "While"], ["algorithmic"]),
    ]

    /// Document classes `\documentclass{…}` completes.
    static let classes: Set<String> = [
        "amsart", "amsbook", "amsproc", "article", "beamer", "book", "letter", "memoir", "report",
        "scrartcl", "scrbook", "scrreprt",
    ]

    /// Packages a loaded package or class pulls in.
    static let implied: [String: [String]] = [
        "mathtools": ["amsmath"],
        "amsart": ["amsmath", "amsthm", "amssymb"],
        "amsbook": ["amsmath", "amsthm", "amssymb"],
        "amsproc": ["amsmath", "amsthm", "amssymb"],
        "tikz": ["xcolor"],
        "cleveref": ["hyperref"],
        "algorithm2e": ["algorithm"],
    ]

    static func expand(_ loaded: Set<String>) -> Set<String> {
        var result = loaded
        var queue = Array(loaded)
        while let package = queue.popLast() {
            for implied in implied[package] ?? [] where result.insert(implied).inserted {
                queue.append(implied)
            }
        }
        return result
    }

    /// Every command name (no `\`) available with `vocabulary` loaded.
    public static func commands(for vocabulary: CompletionVocabulary) -> Set<String> {
        let loaded = expand(vocabulary.packages)
        var names = Set(coreCommands).union(vocabulary.commands)
        for symbol in TexSymbolCatalogue.symbols {
            let isAMS = symbol.category.rawValue.hasPrefix("ams")
            guard !isAMS || loaded.contains("amssymb") else { continue }
            let name = symbol.command.dropFirst()
            guard symbol.command.hasPrefix("\\"), !name.isEmpty,
                  name.utf8.allSatisfy({ ($0 >= 65 && $0 <= 90) || ($0 >= 97 && $0 <= 122) }) else { continue }
            names.insert(String(name))
        }
        for package in loaded { names.formUnion(packages[package]?.commands ?? []) }
        return names
    }

    /// Every package name the catalogue knows.
    public static func packageNames() -> Set<String> {
        Set(packages.keys).union(implied.keys).subtracting(classes)
    }

    /// Every document class name the catalogue knows.
    public static func classNames() -> Set<String> { classes }

    /// Every environment name available with `vocabulary` loaded.
    public static func environments(for vocabulary: CompletionVocabulary) -> Set<String> {
        var names = Set(coreEnvironments).union(vocabulary.environments)
        for package in expand(vocabulary.packages) { names.formUnion(packages[package]?.environments ?? []) }
        return names
    }
}
