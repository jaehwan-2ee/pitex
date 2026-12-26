#!/usr/bin/env python3
"""check-submission-resolver.py [scratch-dir]

Runs the Mac app's TeXProjectResolver (Mac/Sources/Features/BuildSupport.swift)
on Linux or macOS against the TexApp and TexCore packages, without AppKit:
the struct is copied out of the source file into a throwaway SwiftPM package.
It checks which files a submission takes for figures, linked sources,
bibliographies, conditional and absent inputs and non-UTF-8 sources, Go to
Definition's figure, the build target of an imported chapter and of a main that
names itself, that a whole drive is never the project, that an unchanged
unsaved tab is not parsed again, and that a same-size rewrite with its old
timestamp is parsed again. Pass a scratch directory to reuse the package build.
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
import BuildCore
import DocumentSessionCore
import Foundation
import LanguageCore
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
        func inputs(_ root: URL, _ main: String = "main.tex", recorders: [URL] = [], onDevice: Bool = false) -> (files: [String], missing: [String]) {
            var resolver = TeXProjectResolver()
            let found = resolver.submissionInputs(for: root.appendingPathComponent(main), projectRoot: root, recorders: recorders, onDevice: onDevice)
            let prefix = root.path + "/"
            return (found.files.map { $0.path.hasPrefix(prefix) ? String($0.path.dropFirst(prefix.count)) : $0.path }.sorted(),
                    found.missingFigures.sorted())
        }
        // What a latexmk run records: the working directory, then each file read.
        func record(_ root: URL, _ read: [String], as name: String = "main.fls") throws -> URL {
            let url = root.appendingPathComponent(name)
            try fm.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
            try (["PWD \(root.path)"] + read.map { "INPUT \($0)" } + ["OUTPUT main.pdf", ""]).joined(separator: "\n")
                .write(to: url, atomically: true, encoding: .utf8)
            return url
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
        planted[chapter] = TeXProjectResolver.DiskEntry(info: other[chapter]!.info, source: "\\input{one}\n")
        require(children("\\input{one}\n", planted).0 == ["two.tex"], "an unchanged draft is not parsed again")
        require(children("\\input{one}\n\\input{two}\n", planted).0 == ["one.tex", "two.tex"], "a changed draft is parsed again")
        var saved = TeXProjectResolver()
        saved.diskCache = cache
        try "\\input{two}\n".write(to: chapter, atomically: true, encoding: .utf8)
        let savedMain = dirty.appendingPathComponent("main.tex")
        let savedProject = saved.documentProject(active: savedMain, main: savedMain, root: dirty, files: ["main.tex", "chapter.tex", "two.tex"].map { dirty.appendingPathComponent($0) })
        require(dependencies(of: "chapter.tex", in: savedProject) == ["two.tex"], "after save and close the file on disk is read")

        // MAC-13: a conditional chapter and a tested data file ship; a guarded input may be absent.
        let conditional = try project("conditional", [
            "main.tex": head + "\\begin{document}\n\\InputIfFileExists{chap.tex}{}{FALLBACK}\n"
                + "\\IfFileExists{data.csv}{DATA}{}\n\\IfFileExists{opt}{\\input{opt}}{}\n\\end{document}\n",
            "chap.tex": "REAL\n\\input{inner}\n", "inner.tex": "Inner\n", "data.csv": "1,2\n",
        ])
        require(inputs(conditional).files == ["chap.tex", "data.csv", "inner.tex", "main.tex"], "MAC-13 conditional inputs: \(inputs(conditional))")

        // MAC-14: a required source the last build read and the project now
        // lacks is listed where TeX read it, so the export fails naming it;
        // from a chapter too.
        let absentFiles = [
            "main.tex": head + "\\begin{document}\n\\input{chap}\n\\input{missing}\n\\subimport{parts/}{gone}\n\\end{document}\n",
            "chap.tex": "\\include{lost}\n\\input{\\jobname-macros}\n", "parts/.keep": "",
        ]
        let absent = try project("absent", absentFiles)
        _ = try record(absent, ["./main.tex", "./chap.tex", "lost.tex", "./missing.tex", "\(absent.path)/parts/gone.tex",
                                "/usr/share/texmf/tex/latex/base/article.cls"])
        require(inputs(absent) == (["chap.tex", "lost.tex", "main.tex", "missing.tex", "parts/gone.tex"], []),
                "MAC-14 absent required sources: \(inputs(absent))")
        // The live preview's recorder counts as well.
        let live = try project("absent-live", absentFiles)
        let liveRecorder = try record(live, ["./chap.tex", "./lost.tex", "./missing.tex", "./parts/gone.tex"], as: ".pitex-live/main/main.fls")
        require(inputs(live, recorders: [liveRecorder]).files == ["chap.tex", "lost.tex", "main.tex", "missing.tex", "parts/gone.tex"],
                "MAC-14 absent sources a live build read: \(inputs(live, recorders: [liveRecorder]))")
        // R5M-01: with no build to tell, a name only the text holds is reported, not required.
        let unbuilt = try project("absent-unbuilt", absentFiles)
        require(inputs(unbuilt) == (["chap.tex", "main.tex"], ["lost.tex", "missing.tex", "parts/gone.tex"]),
                "R5M-01 unbuilt absent sources are reported: \(inputs(unbuilt))")
        // R5M-01: an input in a branch TeX skips, or printed as code, never fails an export that compiles.
        for (name, body, reported) in [
            ("iffalse", "\\iffalse \\input{oldnotes} \\fi\n", ["oldnotes.tex"]),
            ("ifdraft", "\\newif\\ifdraft\\draftfalse\n\\ifdraft\\input{notes}\\fi\n", ["notes.tex"]),
            ("lstinline", "\\lstinline|\\input{yourfile}|\n", nil),
            ("bbl", "\\input{main.bbl}\n", []),
        ] as [(String, String, [String]?)] {
            let paper = try project("skipped-" + name, ["main.tex": head + "\\begin{document}\n" + body + "\\end{document}\n"])
            _ = try record(paper, ["./main.tex", "/usr/share/texmf/tex/latex/base/article.cls"])
            let found = inputs(paper)
            require(found.files == ["main.tex"] && (reported == nil || found.missing == reported!),
                    "R5M-01 \(name): a skipped input stays out of the bundle: \(found)")
        }

        // MAC-15: a list set inside a group ends with it; both plot files ship.
        let grouped = try project("grouped", [
            "main.tex": head + "\\graphicspath{{A/}}\n\\begin{document}\n{\\graphicspath{{B/}}\\includegraphics{plot}}\n"
                + "\\includegraphics{plot}\n\\end{document}\n",
            "A/plot.pdf": "A", "B/plot.pdf": "B",
        ])
        require(inputs(grouped).files == ["A/plot.pdf", "B/plot.pdf", "main.tex"] && inputs(grouped).missing.isEmpty,
                "MAC-15 group-local graphicspath: \(inputs(grouped))")
        var groupNavigation = TeXProjectResolver()
        let groupedMain = grouped.appendingPathComponent("main.tex")
        require(groupNavigation.graphic("plot", in: groupedMain, main: groupedMain)?.deletingLastPathComponent().lastPathComponent == "B",
                "Go to Definition takes the list in force at the first use")

        // R5M-11: a chapter read in the body sees the body's list, not the preamble's.
        let body = try project("body-path", [
            "main.tex": head + "\\graphicspath{{A/}}\n\\begin{document}\n\\graphicspath{{B/}}\n\\input{chapter}\n\\end{document}\n",
            "chapter.tex": "\\includegraphics{plot}\n", "A/plot.pdf": "A", "B/plot.pdf": "B",
        ])
        var bodyNavigation = TeXProjectResolver()
        let bodyFigure = bodyNavigation.graphic("plot", in: body.appendingPathComponent("chapter.tex"), main: body.appendingPathComponent("main.tex"))
        require(bodyFigure?.deletingLastPathComponent().lastPathComponent == "B", "R5M-11 a chapter's figure under the body's list: \(String(describing: bodyFigure))")

        // MAC-16: a Latin-1 chapter is still followed for its own inputs and figures.
        let latin = try project("latin", [
            "main.tex": head + "\\begin{document}\n\\input{legacy}\n\\end{document}\n",
            "nested.tex": "Nested\n", "fig.pdf": "pdf",
        ])
        try Data([0x63, 0x61, 0x66, 0xE9, 0x0A] + Array("\\input{nested}\n\\includegraphics{fig}\n".utf8))
            .write(to: latin.appendingPathComponent("legacy.tex"))
        require(inputs(latin).files == ["fig.pdf", "legacy.tex", "main.tex", "nested.tex"], "MAC-16 Latin-1 source followed: \(inputs(latin))")

        // MAC-28: a same-size rewrite that puts the modification time back is
        // seen; a warm cache answers as a cold resolver does.
        let stale = try project("stale", [
            "a.tex": "\\documentclass{article}\n\\begin{document}\n\\input{chapter}\n\\end{document}\n",
            "chapter.tex": "Chapter\n",
        ])
        let a = stale.appendingPathComponent("a.tex")
        let chapterFile = stale.appendingPathComponent("chapter.tex")
        let staleFiles = [a, chapterFile]
        var warm = TeXProjectResolver()
        require((try? warm.resolve(active: chapterFile, files: staleFiles))?.lastPathComponent == "a.tex", "MAC-28 warm resolution finds a.tex")
        let modified = try fm.attributesOfItem(atPath: a.path)[.modificationDate] as! Date
        try String(repeating: " ", count: "\\documentclass{article}".utf8.count).appending("\n\\begin{document}\n\\input{chapter}\n\\end{document}\n")
            .write(to: a, atomically: false, encoding: .utf8)
        try fm.setAttributes([.modificationDate: modified], ofItemAtPath: a.path)
        // Even a parse trusted on its stamp alone is read again.
        var rewarmed = TeXProjectResolver()
        rewarmed.diskCache = warm.diskCache
        rewarmed.diskCache[a.resolvingSymlinksInPath().standardizedFileURL]?.unsettled = nil
        var cold = TeXProjectResolver()
        let coldAnswer = try? cold.resolve(active: chapterFile, files: staleFiles)
        require(coldAnswer == nil, "MAC-28 cold resolution finds no main: \(String(describing: coldAnswer))")
        require((try? rewarmed.resolve(active: chapterFile, files: staleFiles)) == nil, "MAC-28 a warm cache answers as a cold one")
        // A parse read while its stamp was recent is checked against the text,
        // a settled one is trusted: plant the old main parse to see which.
        let aKey = a.resolvingSymlinksInPath().standardizedFileURL
        let oldParse = warm.diskCache[aKey]!.info
        var checked = TeXProjectResolver()
        checked.diskCache = [aKey: TeXProjectResolver.DiskEntry(
            info: oldParse, stamp: FileStamp.regularFile(aKey), unsettled: DiskContentHash.hashing("other text"))]
        require((try? checked.resolve(active: chapterFile, files: staleFiles)) == nil, "MAC-28 a recent stamp is checked against the text")
        var trusted = TeXProjectResolver()
        trusted.diskCache = [aKey: TeXProjectResolver.DiskEntry(info: oldParse, stamp: FileStamp.regularFile(aKey))]
        require((try? trusted.resolve(active: chapterFile, files: staleFiles))?.lastPathComponent == "a.tex",
                "MAC-28 a settled stamp reuses the parse")

        func state(_ root: URL, recorders: [URL] = []) -> (listings: [String], recorder: SubmissionBundle.RecorderState) {
            var resolver = TeXProjectResolver()
            let found = resolver.submissionInputs(for: root.appendingPathComponent("main.tex"), recorders: recorders)
            return (found.listings.map { String($0.path.dropFirst(root.path.count + 1)) }.sorted(), found.recorder)
        }
        func age(_ url: URL, _ seconds: Double) throws {
            try fm.setAttributes([.modificationDate: Date(timeIntervalSinceNow: -seconds)], ofItemAtPath: url.path)
        }
        // R11M-05: a recorder older than a source is not used: the line that
        // read private-notes is gone. An old live recorder gives way to a newer final one.
        let removed = try project("stale-recorder", [
            "main.tex": head + "\\begin{document}\n\\input{ch1}\n\\end{document}\n", "ch1.tex": "One\n", "private-notes.tex": "secret\n",
        ])
        try age(try record(removed, ["./main.tex", "./ch1.tex", "./private-notes.tex"]), 100)
        require(inputs(removed).files == ["ch1.tex", "main.tex"] && state(removed).recorder == .stale,
                "R11M-05 a stale recorder is not used: \(inputs(removed)) \(state(removed))")
        let renamed = try project("renamed-chapter", [
            "main.tex": head + "\\begin{document}\n\\input{background}\n\\def\\file{gone-macro-input.tex}\\input{\\file}\n\\end{document}\n",
            "background.tex": "Background\n",
        ])
        let oldLive = try record(renamed, ["./main.tex", "./intro.tex"], as: ".pitex-live/main/main.fls")
        try age(oldLive, 200)
        try age(renamed.appendingPathComponent("main.tex"), 300)
        try age(renamed.appendingPathComponent("background.tex"), 300)
        _ = try record(renamed, ["./main.tex", "./background.tex", "./gone-macro-input.tex"])
        let required = inputs(renamed, recorders: [oldLive]).files
        require(required == ["background.tex", "gone-macro-input.tex", "main.tex"] && state(renamed, recorders: [oldLive]).recorder == .used,
                "R13M-07 only the newest recorder counts and every input is required: \(required)")
        do {
            _ = try SubmissionBundle.bundleEntries(root: renamed, main: renamed.appendingPathComponent("main.tex"),
                files: required.map { renamed.appendingPathComponent($0) }, flattened: nil, bbl: nil)
            require(false, "R13M-07 exported a paper without a required input")
        } catch let error as SubmissionBundle.UnreadableInputError {
            require(error.path == "gone-macro-input.tex", "R13M-07 wrong unreadable input: \(error)")
        }

        let sibling = try project("sibling", [
            "paper/main.tex": head + "\\def\\file{../common/readme.tex}\\input{\\file}\n",
            "common/readme.tex": "Shared\n",
        ])
        let paper = sibling.appendingPathComponent("paper")
        for (pwd, input) in [(paper.path, "../common/readme.tex"), ("/device/paper", "../common/readme.tex"),
                             ("/device/paper", "/device/common/readme.tex")] {
            try "PWD \(pwd)\nINPUT main.tex\nINPUT \(input)\nINPUT /device-other/notes.tex\nOUTPUT main.pdf\n"
                .write(to: paper.appendingPathComponent("main.fls"), atomically: true, encoding: .utf8)
            let names = inputs(sibling, "paper/main.tex", onDevice: pwd != paper.path).files
            let bundle = try SubmissionBundle.bundleEntries(root: sibling, main: paper.appendingPathComponent("main.tex"),
                files: names.map { sibling.appendingPathComponent($0) }, flattened: nil, bbl: nil)
            require(bundle.map(\.path) == ["common/readme.tex", "paper/main.tex"], "R13M-08 missing sibling from \(pwd): \(names)")
        }

        let privateDraft = try project("disabled", [
            "main.tex": head + "\\begin{document}\n\\iffalse\n\\input{draft}\\includegraphics{draft}\\bibliography{draft}\n"
                + "\\else\n\\input{live}\n\\fi\n\\end{document}\n",
            "draft.tex": "PRIVATE TEXT", "draft.pdf": "%PDF", "draft.bib": "PRIVATE BIB", "live.tex": "Published\n",
        ])
        for built in [false, true] {
            if built { _ = try record(privateDraft, ["main.tex", "live.tex"]) }
            let names = inputs(privateDraft).files
            require(names == ["live.tex", "main.tex"], "R13M-09 disabled inputs in export: \(names)")
            let main = privateDraft.appendingPathComponent("main.tex")
            let files = names.map { privateDraft.appendingPathComponent($0) }
            if let flat = SubmissionBundle.flatten(root: privateDraft, main: main, files: files, bbl: nil, path: "/usr/bin:/bin") {
                require(!flat.contains("PRIVATE TEXT") && flat.contains("Published"), "R13M-09 incorrect flattened source")
            }
        }

        // R11M-08: an SSH build's recorder names the device's folder.
        let device = try project("device", [
            "main.tex": head + "\\newcommand\\dir{parts}\n\\begin{document}\n\\input{\\dir/intro}\n\\end{document}\n",
            "parts/intro.tex": "Intro\n", "appendix.pdf": "%PDF",
        ])
        try (["PWD /pitex-no-such-device/home/me/paper", "INPUT ./main.tex", "INPUT ./parts/intro.tex",
              "INPUT /pitex-no-such-device/home/me/paper/appendix.pdf", "INPUT /pitex-no-such-device/home/me/secret.tex", ""])
            .joined(separator: "\n").write(to: device.appendingPathComponent("main.fls"), atomically: true, encoding: .utf8)
        require(inputs(device).files == ["appendix.pdf", "main.tex", "parts/intro.tex"], "R11M-08 a device recorder moves onto the project: \(inputs(device))")
        // R12M-24: the device's folder exists on this Mac too (same account and path).
        let twin = try project("device-twin", ["main.tex": "Another copy\n", "parts/intro.tex": "Another copy\n"])
        try "PWD \(twin.path)\nINPUT ./main.tex\nINPUT ./parts/intro.tex\n"
            .write(to: device.appendingPathComponent("main.fls"), atomically: true, encoding: .utf8)
        require(inputs(device, onDevice: true).files == ["main.tex", "parts/intro.tex"],
                "R12M-24 a device recorder whose folder exists here: \(inputs(device, onDevice: true))")
        // R12M-05: what BibTeX and makeindex wrote ships, from the live build's
        // folder too; the paper's own .bbl is not taken from the recorder. A second
        // bibliography older than its .bib stays out and asks for a build, and one
        // that is not here is reported.
        for folder in ["", ".pitex-live/main/"] {
            let tools = try project("tools-" + (folder.isEmpty ? "beside" : "live"), [
                "main.tex": head + "\\begin{document}\n\\cite{a}\\bibliography{refs}\n\\end{document}\n", "refs.bib": "@misc{a}\n",
                folder + "main.bbl": "", folder + "s.bbl": "", folder + "main.ind": "", folder + "main.gls": "", folder + "main.aux": "",
            ])
            let fls = try record(tools, ["./main.tex"] + ["main.bbl", "s.bbl", "main.ind", "main.gls", "main.aux", "gone.bbl"].map { "./" + folder + $0 },
                                 as: folder + "main.fls")
            let shipped = ["main.gls", "main.ind", "s.bbl"].map { folder + $0 } + ["main.tex", "refs.bib"]
            require(inputs(tools, recorders: [fls]) == (shipped.sorted(), ["gone.bbl"]) && state(tools, recorders: [fls]).recorder == .used,
                    "R12M-05 the tools' output in '\(folder)': \(inputs(tools, recorders: [fls]))")
            for (name, seconds) in [("main.tex", 500.0), (folder + "s.bbl", 400), (folder + "main.fls", 300), ("refs.bib", 200)] {
                try age(tools.appendingPathComponent(name), seconds)
            }
            require(!inputs(tools, recorders: [fls]).files.contains(folder + "s.bbl") && state(tools, recorders: [fls]).recorder == .stale,
                    "R12M-05 an outdated second bibliography in '\(folder)': \(inputs(tools, recorders: [fls])) \(state(tools, recorders: [fls]))")
        }
        // Files the text names without any recorder, and names TeX reads without quotes or braces.
        let named = try project("named", [
            "main.tex": head + "\\usepackage{listings,overpic,glossaries,pgfplotstable,pdfpages}\n\\loadglsentries{terms}\n\\begin{document}\n"
                + "\\includegraphics<2->{plot}\n\\begin{overpic}{base}\\end{overpic}\n\\pgfplotstabletypeset{data.csv}\n"
                + "\\lstinputlisting{code.py}\n\\includepdf{appendix}\n\\includegraphics{\"my fig\"}\n\\includegraphics{{fig.v1}.png}\n"
                + "\\input{\"space here\"}\n\\end{document}\n",
            "terms.tex": "\\newglossaryentry{a}{name=a,description=b}\n", "plot.pdf": "%PDF", "base.png": "png", "data.csv": "1,2\n",
            "code.py": "print(1) # 100%\n", "appendix.pdf": "%PDF", "my fig.pdf": "%PDF", "fig.v1.png": "png", "space here.tex": "Spaced\n",
        ])
        require(inputs(named) == (["appendix.pdf", "base.png", "code.py", "data.csv", "fig.v1.png", "main.tex", "my fig.pdf", "plot.pdf",
                                   "space here.tex", "terms.tex"], []),
                "R11M-08 every file the text names: \(inputs(named))")
        require(state(named).listings == ["code.py"] && state(named).recorder == .absent, "R11M-06 the listing and no recorder: \(state(named))")

        // R12M-25: what pgfplots and datatool read; inline data names no file and is not missing.
        let plotted = try project("plotted", [
            "main.tex": head + "\\usepackage{pgfplots,datatool}\n\\DTLloaddb{d}{data/d.csv}\n\\begin{document}\n"
                + "\\addplot+[mark=none] table [x=x] {data/x.dat};\n\\addplot3 file {data/z.dat};\n\\addplot graphics [xmin=0] {figs/bg};\n"
                + "\\addplot table[row sep=\\\\] {x y\\\\ 0 0\\\\};\n\\addplot table {\nx y\n0 0\n};\n\\end{document}\n",
            "data/d.csv": "1\n", "data/x.dat": "x\n", "data/z.dat": "z\n", "figs/bg.pdf": "%PDF",
        ])
        require(inputs(plotted) == (["data/d.csv", "data/x.dat", "data/z.dat", "figs/bg.pdf", "main.tex"], []),
                "R12M-25 pgfplots and datatool files: \(inputs(plotted))")

        // R11M-22: with two mains, a chapter read by \import, \subimport or
        // \InputIfFileExists, or a nested \subimport, has its main as the target.
        for (name, line, chapter) in [
            ("import", "\\import{chapters/}{intro}", "chapters/intro.tex"),
            ("subimport", "\\subimport{chapters/}{intro}", "chapters/intro.tex"),
            ("inputif", "\\InputIfFileExists{chapters/intro}{}{}", "chapters/intro.tex"),
            ("nested", "\\import{chapters/}{intro}", "chapters/sec/part.tex"),
        ] {
            let owned = try project("owner-" + name, [
                "a.tex": "\\documentclass{article}\n\\usepackage{import}\n\\begin{document}\n\(line)\n\\end{document}\n",
                "b.tex": "\\documentclass{article}\n\\begin{document}\nB\n\\end{document}\n",
                "chapters/intro.tex": "Intro\n\\subimport{sec/}{part}\n", "chapters/sec/part.tex": "Part\n",
            ])
            var resolver = TeXProjectResolver()
            let target = try? resolver.resolve(active: owned.appendingPathComponent(chapter),
                                               files: ["a.tex", "b.tex", "chapters/intro.tex", "chapters/sec/part.tex"].map { owned.appendingPathComponent($0) })
            require(target?.lastPathComponent == "a.tex", "R11M-22 \(name): \(chapter) builds a.tex: \(String(describing: target))")
        }

        // R12M-22: a main that names itself as the root is the build target, also
        // when a file it reads holds its \documentclass; a root that is gone is not.
        let selfRoot = try project("self-root", [
            "main.tex": "% !TeX root = main.tex\n\\input{preamble}\n\\begin{document}\n\\input{ch/intro}\n\\end{document}\n",
            "preamble.tex": "\\documentclass{article}\n", "ch/intro.tex": "% !TeX root = ../main.tex\nIntro\n", "lost.tex": "% !TeX root = gone.tex\n",
        ])
        for (file, expected) in [("main.tex", "main.tex"), ("ch/intro.tex", "main.tex"), ("lost.tex", nil)] as [(String, String?)] {
            var resolver = TeXProjectResolver()
            let target = try? resolver.resolve(active: selfRoot.appendingPathComponent(file),
                                               files: ["main.tex", "preamble.tex", "ch/intro.tex", "lost.tex"].map { selfRoot.appendingPathComponent($0) })
            require(target?.lastPathComponent == expected, "R12M-22 \(file) builds \(expected ?? "nothing"): \(String(describing: target))")
        }

        // R12M-56: a whole drive is never the project, whatever a paper on it
        // reads; a folder below it is. /dev/shm is the one every Linux has.
        let drive = URL(fileURLWithPath: "/dev/shm", isDirectory: true)
        let work = drive.appendingPathComponent("pitex-drive-\(ProcessInfo.processInfo.processIdentifier)", isDirectory: true)
        if (try? fm.createDirectory(at: work, withIntermediateDirectories: false)) != nil {
            defer { try? fm.removeItem(at: work) }
            for (path, text) in [
                "one/paper/main.tex": head + "\\begin{document}\n\\input{../shared/intro}\n\\input{../../../\(work.lastPathComponent)-macros}\n\\end{document}\n",
                "one/shared/intro.tex": "Intro\n", "one/paper/ch/a.tex": "% !TeX root = ../main.tex\n",
            ] {
                let url = work.appendingPathComponent(path)
                try fm.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
                try text.write(to: url, atomically: true, encoding: .utf8)
            }
            let macros = drive.appendingPathComponent("\(work.lastPathComponent)-macros.tex")
            defer { try? fm.removeItem(at: macros) }
            try "Macros\n".write(to: macros, atomically: true, encoding: .utf8)
            for file in ["one/paper/main.tex", "one/paper/ch/a.tex"] {
                var resolver = TeXProjectResolver()
                let root = resolver.projectRoot(for: work.appendingPathComponent(file))
                require(root.path == work.appendingPathComponent("one").path, "R12M-56 the project of \(file) on a drive: \(root.path)")
            }
        }

        // R5M-10: a .bib rewritten in place with its size and old time is parsed again;
        // an unchanged one is taken from the cache.
        let bibProject = try project("bib-stamp", [
            "main.tex": head + "\\begin{document}\n\\cite{aaaa}\n\\bibliography{refs}\n\\end{document}\n",
            "refs.bib": "@misc{aaaa,}\n",
        ])
        let bibMain = bibProject.appendingPathComponent("main.tex")
        let bib = bibProject.appendingPathComponent("refs.bib").resolvingSymlinksInPath().standardizedFileURL
        let bibDate = Date(timeIntervalSince1970: 1_600_000_000)
        try fm.setAttributes([.modificationDate: bibDate], ofItemAtPath: bib.path)
        func bibKeys(_ cache: inout [URL: (stamp: FileStamp, snapshot: LanguageFileSnapshot)]) -> [String] {
            var resolver = TeXProjectResolver()
            let indexed = resolver.languageIndex(main: bibMain, active: bibMain, bibliographies: [bib], bibtexCache: &cache)
            return (indexed?.index.bibliography ?? []).map(\.entry.key).sorted()
        }
        let plantedBib = try LanguageFileSnapshot(sourceID: bib.path, revision: 0, source: "@misc{zzzz,}\n", dialect: .bibtex, includeTokens: false)
        var bibCache = [bib: (stamp: FileStamp.regularFile(bib)!, snapshot: plantedBib)]
        let cachedKeys = bibKeys(&bibCache)
        require(cachedKeys == ["zzzz"], "R5M-10 an unchanged .bib is taken from the cache: \(cachedKeys)")
        // Linux stamps change times at the kernel's coarse clock tick: let one pass.
        Thread.sleep(forTimeInterval: 0.02)
        let bibHandle = try FileHandle(forWritingTo: bib)
        try bibHandle.write(contentsOf: Data("@misc{bbbb,}\n".utf8))
        try bibHandle.close()
        try fm.setAttributes([.modificationDate: bibDate], ofItemAtPath: bib.path)
        let rewrittenKeys = bibKeys(&bibCache)
        require(rewrittenKeys == ["bbbb"], "R5M-10 a same-size, same-mtime .bib rewrite is parsed again: \(rewrittenKeys)")
        require(bibCache[bib] == nil, "R5M-10 a parse from the current clock tick is not kept")

        if failed { exit(1) }
        print("PASS submission resolver: lookup order, graphicspath per figure and group, linked names, draft parse cache, "
              + "conditional and absent inputs gated on the build recorder, non-UTF-8 sources, stamped disk and .bib caches, "
              + "build targets through imports and self-named roots, projects on a drive")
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
