import Foundation

/// The files TeX tries for a name a document reads, in the order it tries
/// them, so every feature that follows a reference (submission export, Go
/// to Definition, Update References) picks the file the compiler reads.
/// Paths are relative to the project root. `mainDirectory` is the main
/// document's folder, TeX's working directory: a name resolves against it
/// whichever file the command is written in. A candidate that would climb
/// above the project is left out.
public enum TeXLookupOrder {
    /// What `\includegraphics` tries under pdfLaTeX and LuaLaTeX
    /// (pdftex.def, luatex.def), plus the `.eps` they append under TeX
    /// Live's default restricted shell escape.
    public static let pdfTeXGraphicExtensions = [
        "pdf", "png", "jpg", "mps", "jpeg", "jbig2", "jb2",
        "PDF", "PNG", "JPG", "JPEG", "JBIG2", "JB2", "eps",
    ]

    /// What `\includegraphics` tries under XeLaTeX (xetex.def).
    public static let xeTeXGraphicExtensions = [
        "pdf", "PDF", "ai", "AI", "png", "PNG", "jpg", "JPG", "jpeg", "JPEG",
        "jp2", "JP2", "jpf", "JPF", "bmp", "BMP", "ps", "PS", "eps", "EPS", "mps", "MPS",
    ]

    /// `\input{name}`: `name.tex`, then `name` as written; a name already
    /// ending in `.tex` only as written.
    public static func inputCandidates(_ name: String, mainDirectory: String) -> [String] {
        let names = name.hasSuffix(".tex") ? [name] : [name + ".tex", name]
        return names.compactMap { resolve($0, in: mainDirectory) }
    }

    /// `\includegraphics{name}` under the `\graphicspath` entries in force
    /// (`{figures/}` as `figures/`; TeX prefixes an entry to the name as
    /// written). A name with an extension is tried as written first. Then,
    /// for each extension in turn, the main folder and then each entry, as
    /// graphicx does: a `plot.pdf` in the last entry wins over a `plot.png`
    /// beside the main document.
    public static func graphicCandidates(
        _ name: String,
        mainDirectory: String,
        graphicsPaths: [String],
        extensions: [String],
        searchPrefixes: [String] = []
    ) -> [String] {
        // Inside `\import`, `import.sty` puts the import folder(s) before
        // `\graphicspath` in `\Ginput@path`, and checks the main document's folder last.
        let prefixes = searchPrefixes.isEmpty ? [""] + graphicsPaths : searchPrefixes + graphicsPaths + [""]
        var names: [String] = []
        if !(name as NSString).pathExtension.isEmpty { names.append(name) }
        names += extensions.map { "\(name).\($0)" }
        var seen = Set<String>()
        return names.flatMap { candidate in prefixes.compactMap { resolve($0 + candidate, in: mainDirectory) } }
            .filter { seen.insert($0).inserted }
    }

    private static func resolve(_ path: String, in directory: String) -> String? {
        guard !path.hasPrefix("/") else { return nil }
        var out: [Substring] = []
        for part in (directory + "/" + path).split(separator: "/") where part != "." {
            if part == ".." {
                guard !out.isEmpty else { return nil }
                out.removeLast()
            } else {
                out.append(part)
            }
        }
        return out.isEmpty ? nil : out.joined(separator: "/")
    }
}
