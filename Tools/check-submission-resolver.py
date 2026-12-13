#!/usr/bin/env python3
"""check-submission-resolver.py [scratch-dir]

Runs the Mac app's TeXProjectResolver (Mac/Sources/Features/BuildSupport.swift)
on Linux or macOS against the TexApp and TexCore packages, without AppKit:
the struct is copied out of the source file into a throwaway SwiftPM package.
It checks which files a submission takes for figures, linked sources and
bibliographies, Go to Definition's figure, and that an unchanged unsaved tab
is not parsed again. Pass a scratch directory to reuse the package build.
"""
import re
import subprocess
import sys
import tempfile
from pathlib import Path

repo = Path(__file__).resolve().parent.parent
source = (repo / 'Mac/Sources/Features/BuildSupport.swift').read_text()
imports = ''.join(line + '\n' for line in source.splitlines() if re.fullmatch(r'import \w+', line))
start = source.index('struct TeXProjectResolver {')
end = source.index('\n}\n', start) + 3
resolver = imports + source[start:end]

check = r'''
import Foundation
import ProjectFeature

// The app members the resolver reads; resolve(active:files:), their only
// other user, is not checked here.
enum WorkspaceModel {
    static let maxTextBytes = 32 * 1024 * 1024
    static let projectConfigFileNames: Set<String> = []
    static func isSourceFile(_ url: URL) -> Bool { url.pathExtension == "tex" }
}

@main struct Check {
    static func main() throws {
        let fm = FileManager.default
        let base = URL(fileURLWithPath: CommandLine.arguments[1]).resolvingSymlinksInPath()
        var failed = false
        func require(_ condition: Bool, _ message: String) {
            if !condition { print("FAIL", message); failed = true }
        }
        func project(_ name: String, _ files: [String: String], links: [String: String] = [:]) throws -> URL {
            let root = base.appendingPathComponent(name, isDirectory: true)
            for (path, text) in files {
                let url = root.appendingPathComponent(path)
                try fm.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
                try text.write(to: url, atomically: true, encoding: .utf8)
            }
            for (link, target) in links {
                try fm.createDirectory(at: root.appendingPathComponent(link).deletingLastPathComponent(), withIntermediateDirectories: true)
                try fm.createSymbolicLink(atPath: root.appendingPathComponent(link).path, withDestinationPath: target)
            }
            return root
        }
        func inputs(_ root: URL, _ main: String = "main.tex") -> (files: [String], missing: [String]) {
            var resolver = TeXProjectResolver()
            let found = resolver.submissionInputs(for: root.appendingPathComponent(main))
            let prefix = root.path + "/"
            return (found.files.map { $0.path.hasPrefix(prefix) ? String($0.path.dropFirst(prefix.count)) : $0.path }.sorted(),
                    found.missingFigures)
        }
        let head = "\\documentclass{article}\n\\usepackage{graphicx}\n"

        // MAC-25: an old plot.png beside main must not replace files/plot.pdf.
        let order = try project("order", [
            "main.tex": head + "\\graphicspath{{files/}}\n\\begin{document}\n\\includegraphics{plot}\n\\end{document}\n",
            "plot.png": "old", "files/plot.pdf": "new",
        ])
        require(inputs(order).files == ["files/plot.pdf", "main.tex"], "MAC-25 lookup order: \(inputs(order))")
        var navigation = TeXProjectResolver()
        let main = order.appendingPathComponent("main.tex")
        require(navigation.graphic("plot", in: main, main: main)?.lastPathComponent == "plot.pdf",
                "Go to Definition opens the file the compiler reads")
        let reverse = try project("reverse", [
            "main.tex": head + "\\graphicspath{{files/}}\n\\begin{document}\n\\includegraphics{plot}\\includegraphics{shot.png}\n\\end{document}\n",
            "plot.pdf": "new", "files/plot.png": "old", "shot.png": "png", "files/shot.png.pdf": "other",
        ])
        require(inputs(reverse).files == ["main.tex", "plot.pdf", "shot.png"], "MAC-25 reverse layout and explicit suffix: \(inputs(reverse))")

        // MAC-26: two \graphicspath lists in one file reach two files named plot.
        let twoPaths = try project("two-paths", [
            "main.tex": head + "\\begin{document}\n\\input{chapter}\n\\end{document}\n",
            "chapter.tex": "\\graphicspath{{A/}}\n\\includegraphics{plot}\n\\graphicspath{{B/}}\n\\includegraphics{plot}\n",
            "A/plot.pdf": "A", "B/plot.pdf": "B",
        ])
        require(inputs(twoPaths).files == ["A/plot.pdf", "B/plot.pdf", "chapter.tex", "main.tex"] && inputs(twoPaths).missing.isEmpty,
                "MAC-26 both figures ship: \(inputs(twoPaths))")
        // A figure after a chapter that sets its own list: any list may be in force.
        let after = try project("after", [
            "main.tex": head + "\\graphicspath{{figs/}}\n\\begin{document}\n\\input{chapter}\n\\includegraphics{logo}\n\\end{document}\n",
            "chapter.tex": "\\graphicspath{{B/}}\n",
            "figs/logo.pdf": "figs", "B/logo.pdf": "B",
        ])
        require(inputs(after).files == ["B/logo.pdf", "chapter.tex", "figs/logo.pdf", "main.tex"], "a list set by another file: \(inputs(after))")

        // A list set by a local class or package reaches the main file's figures.
        let styled = try project("styled", [
            "main.tex": "\\documentclass{article}\n\\usepackage{figs}\n\\begin{document}\n\\includegraphics{plot}\n\\end{document}\n",
            "figs.sty": "\\RequirePackage{graphicx}\n\\graphicspath{{figures/}}\n", "figures/plot.pdf": "pdf",
        ])
        require(inputs(styled).files == ["figs.sty", "figures/plot.pdf", "main.tex"] && inputs(styled).missing.isEmpty,
                "a list set by a local package: \(inputs(styled))")
        let classed = try project("classed", [
            "main.tex": "\\documentclass{thesis}\n\\begin{document}\n\\includegraphics{plot}\n\\end{document}\n",
            "thesis.cls": "\\LoadClass{report}\n\\RequirePackage{graphicx}\n\\graphicspath{{figures/}}\n", "figures/plot.pdf": "pdf",
        ])
        require(inputs(classed).files == ["figures/plot.pdf", "main.tex", "thesis.cls"] && inputs(classed).missing.isEmpty,
                "a list set by a local class: \(inputs(classed))")

        // MAC-28: linked sources and bibliographies keep the names TeX opens.
        let linked = try project("linked", [
            "main.tex": head + "\\begin{document}\n\\input{chapter}\n\\bibliography{link}\n\\end{document}\n",
            "actual.tex": "Important paragraph\n", "refs.bib": "@misc{k}\n", "real/inner.tex": "Inner\n",
        ], links: ["chapter.tex": "actual.tex", "link.bib": "refs.bib", "dir": "real", "loop/up": ".."])
        require(inputs(linked).files == ["chapter.tex", "link.bib", "main.tex"], "MAC-28 linked names: \(inputs(linked))")
        let folder = try project("folder", [
            "main.tex": head + "\\begin{document}\n\\input{dir/inner}\n\\input{loop/up/loop/up/chapter}\n\\end{document}\n",
            "real/inner.tex": "Inner\n", "chapter.tex": "Chapter\n",
        ], links: ["dir": "real", "loop/up": ".."])
        let folderInputs = inputs(folder).files
        require(folderInputs.contains("dir/inner.tex") && !folderInputs.contains("real/inner.tex") && folderInputs.count == 3,
                "a linked folder keeps its name, a looping one ends: \(folderInputs)")

        func dependencies(of path: String, in project: DocumentProject) -> [String] {
            func find(_ nodes: [ProjectFileNode]) -> ProjectFileNode? {
                for node in nodes { if node.path == path { return node }; if let hit = find(node.children ?? []) { return hit } }
                return nil
            }
            return (find(project.tree)?.children ?? []).map(\.path)
        }
        // MAC-34: an unchanged unsaved chapter is parsed once; a change is parsed again.
        let dirty = try project("dirty", [
            "main.tex": head + "\\begin{document}\n\\input{chapter}\n\\end{document}\n",
            "chapter.tex": "", "one.tex": "", "two.tex": "",
        ])
        let chapter = dirty.appendingPathComponent("chapter.tex").resolvingSymlinksInPath()
        func children(_ text: String, _ cache: [URL: TeXProjectResolver.DiskEntry]) -> ([String], [URL: TeXProjectResolver.DiskEntry]) {
            var resolver = TeXProjectResolver()
            resolver.diskCache = cache
            resolver.bufferTexts = [chapter: text]
            let main = dirty.appendingPathComponent("main.tex")
            let project = resolver.documentProject(active: main, main: main, root: dirty, files: ["main.tex", "chapter.tex", "one.tex", "two.tex"].map { dirty.appendingPathComponent($0) })
            return (dependencies(of: "chapter.tex", in: project), resolver.diskCache)
        }
        let (first, cache) = children("\\input{one}\n", [:])
        require(first == ["one.tex"] && cache[chapter]?.source == "\\input{one}\n", "a draft's parse is kept: \(first)")
        // A fresh resolver given the same draft takes the kept parse: swap in another draft's parse to see it is not redone.
        let (_, other) = children("\\input{two}\n", [:])
        var planted = cache
        planted[chapter] = TeXProjectResolver.DiskEntry(mtime: .nan, size: 0, info: other[chapter]!.info, source: "\\input{one}\n")
        require(children("\\input{one}\n", planted).0 == ["two.tex"], "an unchanged draft is not parsed again")
        require(children("\\input{one}\n\\input{two}\n", planted).0 == ["one.tex", "two.tex"], "a changed draft is parsed again")
        var saved = TeXProjectResolver()
        saved.diskCache = cache
        try "\\input{two}\n".write(to: chapter, atomically: true, encoding: .utf8)
        let savedMain = dirty.appendingPathComponent("main.tex")
        let savedProject = saved.documentProject(active: savedMain, main: savedMain, root: dirty, files: ["main.tex", "chapter.tex", "two.tex"].map { dirty.appendingPathComponent($0) })
        require(dependencies(of: "chapter.tex", in: savedProject) == ["two.tex"], "after save and close the file on disk is read")

        if failed { exit(1) }
        print("PASS submission resolver: lookup order, graphicspath per figure, linked names, draft parse cache")
    }
}
'''

def main():
    scratch = Path(sys.argv[1]).resolve() if len(sys.argv) > 1 else Path(tempfile.mkdtemp(prefix='pitex-resolver-'))
    package = scratch / 'ResolverCheck'
    sources = package / 'Sources/ResolverCheck'
    sources.mkdir(parents=True, exist_ok=True)
    (package / 'Package.swift').write_text(f'''// swift-tools-version: 6.0
import PackageDescription
let package = Package(
    name: "ResolverCheck",
    platforms: [.macOS(.v15)],
    dependencies: [.package(path: "{repo / 'Packages/TexApp'}"), .package(path: "{repo / 'Packages/TexCore'}")],
    targets: [.executableTarget(name: "ResolverCheck", dependencies: [
        {', '.join(f'.product(name: "{name}", package: "TexApp")' for name in ['ProjectFeature', 'BuildFeature', 'SettingsFeature'])},
        {', '.join(f'.product(name: "{name}", package: "TexCore")' for name in ['BuildCore', 'DocumentSessionCore', 'LanguageCore', 'ProjectCore', 'TexDomain'])},
    ])]
)
''')
    (sources / 'Resolver.swift').write_text(resolver)
    (sources / 'Check.swift').write_text(check)
    fixtures = Path(tempfile.mkdtemp(prefix='pitex-resolver-fixtures-'))
    subprocess.run(['swift', 'run', '--package-path', str(package), 'ResolverCheck', str(fixtures)], check=True)

main()
