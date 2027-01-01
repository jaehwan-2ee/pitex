import BuildCore
import Foundation
import LanguageCore
import ProjectCore
import XCTest

final class BuildLangRound15RegressionTests: XCTestCase {
    // MARK: - R15M-12

    func testUnscopedRelativeOutputWrittenRejectsUnchangedPDFButAllowsUpdatedPDF() async throws {
        let fm = FileManager.default
        let root = fm.temporaryDirectory.appendingPathComponent("r15m12-\(UUID().uuidString)")
        defer { try? fm.removeItem(at: root) }
        try fm.createDirectory(at: root, withIntermediateDirectories: true)

        let mainURL = root.appendingPathComponent("main.tex")
        let pdfURL = root.appendingPathComponent("main.pdf")
        try Data("\\documentclass{article}\\begin{document}Hi\\end{document}\n".utf8).write(to: mainURL)
        try Data("%PDF-1.4\nold\n%%EOF\n".utf8).write(to: pdfURL)

        let target = try BuildTarget(
            projectRoot: root,
            sourcePath: "main.tex",
            outputPDFPath: "main.pdf",
            declaredGeneratedPaths: ["main.pdf"]
        )
        let authority = try ShellAuthority(source: .userConfiguration, approvedByUser: true, disclosure: "Test")
        let plan = try LoginShellCommandPlan(
            shellExecutable: "/bin/sh",
            command: "(cd other && latexmk -pdf main.tex)",
            authority: authority
        )
        let log = "Output written on main.pdf (1 page, 1234 bytes).\nLatexmk: All targets (main.pdf) are up-to-date\n"

        // Unchanged PDF with unscoped relative Output written on must fail.
        let unchangedExec = StubBuildExecutor(log: log, writePDF: nil)
        let orch1 = BuildOrchestrator(executor: unchangedExec)
        try await orch1.select(target: target, pipeline: .custom(plan))
        do {
            _ = try await orch1.build(id: try BuildID(rawValue: "r15m12-stale"))
            XCTFail("Expected unscoped relative Output written on with unchanged PDF to fail")
        } catch let error as BuildOrchestratorError {
            XCTAssertEqual(error, .processError("The build did not verify that main.pdf is up to date."))
        }

        // Actually updated PDF on disk must still succeed.
        let updatedExec = StubBuildExecutor(log: log, writePDF: (pdfURL, Data("%PDF-1.4\nnew\n%%EOF\n".utf8)))
        let orch2 = BuildOrchestrator(executor: updatedExec)
        try await orch2.select(target: target, pipeline: .custom(plan))
        let outcome = try await orch2.build(id: try BuildID(rawValue: "r15m12-fresh"))
        if case let .succeeded(exitCode, _) = outcome.lifecycle {
            XCTAssertEqual(exitCode, 0)
        } else {
            XCTFail("Expected succeeded lifecycle, got \(outcome.lifecycle)")
        }
    }

    // MARK: - R15M-49

    func testTeXRecorderSameBasenameRemoteRootDoesNotDoubleFolder() throws {
        let fm = FileManager.default
        let root = fm.temporaryDirectory.appendingPathComponent("r15m49-\(UUID().uuidString)")
        let paper = root.appendingPathComponent("paper", isDirectory: true)
        defer { try? fm.removeItem(at: root) }
        try fm.createDirectory(at: paper, withIntermediateDirectories: true)

        let fls = """
        PWD /srv/paper
        INPUT paper/main.tex
        INPUT shared/macros.tex
        OUTPUT paper/main.pdf
        """
        let rec = TeXRecorder(fls, workingDirectory: paper, projectRoot: root, onDevice: true)
        let expectedMain = paper.resolvingSymlinksInPath().appendingPathComponent("main.tex").standardizedFileURL.path
        let expectedMacros = root.resolvingSymlinksInPath().appendingPathComponent("shared/macros.tex").standardizedFileURL.path
        XCTAssertEqual(rec.inputs, [expectedMain, expectedMacros])
    }

    /// R16M-03: a `paper/paper` folder does not make the main file's own folder look nested; the
    /// main source, which TeX opens first, tells where the run started.
    func testTeXRecorderWithASameNamedFolderInsideTheMainFolder() throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent("r16m03-\(UUID().uuidString)")
        let paper = root.appendingPathComponent("paper", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: root) }
        try FileManager.default.createDirectory(at: paper.appendingPathComponent("paper"), withIntermediateDirectories: true)
        let base = root.resolvingSymlinksInPath().standardizedFileURL.path
        for (first, other, expected) in [
            // `latexmk -cd paper/main.tex`: the run starts in the main's folder.
            ("main.tex", "paper/chapter.tex", ["paper/main.tex", "paper/paper/chapter.tex"]),
            ("./main.tex", "./paper/chapter.tex", ["paper/main.tex", "paper/paper/chapter.tex"]),
            ("/srv/proj/paper/main.tex", "paper/chapter.tex", ["paper/main.tex", "paper/paper/chapter.tex"]),
            // A project named `paper`, with its preamble format read before the main source.
            ("fast.fmt\nINPUT paper/main.tex", "paper/chapter.tex", ["fast.fmt", "paper/chapter.tex", "paper/main.tex"]),
        ] {
            let fls = "PWD /srv/proj/paper\nINPUT /usr/share/texmf/article.cls\nINPUT \(first)\nINPUT \(other)\n"
            let recorder = TeXRecorder(fls, workingDirectory: paper, projectRoot: root, onDevice: true)
            let inside = recorder.inputs.filter { $0.hasPrefix(base + "/") }
            XCTAssertEqual(inside.sorted(), expected.map { base + "/" + $0 }, first)
        }
    }

    /// R20D-24: `\\input{\\runs/../shared.dat}` with `\\runs` ending in a slash is recorded as `runs//../shared.dat`.
    func testTeXRecorderResolvesParentsAfterADoubledSlash() throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent("r20d24 \(UUID().uuidString)", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: root) }
        try FileManager.default.createDirectory(at: root.appendingPathComponent("runs"), withIntermediateDirectories: true)
        let base = root.resolvingSymlinksInPath().standardizedFileURL.path
        for (recorded, expected) in [
            ("runs//../shared.dat", "/shared.dat"), ("./runs///..//.//shared.dat", "/shared.dat"), ("runs//..//../x", "/../x"),
            ("runs//shared.dat", "/runs/shared.dat"), ("runs/../shared.dat", "/shared.dat"), ("./a/./b c%20.tex", "/a/b c%20.tex"),
            ("그림//../논문.tex", "/논문.tex"), ("e\u{301}.tex", "/e\u{301}.tex"), ("runs/", "/runs"), ("", ""),
        ] {
            let recorder = TeXRecorder("INPUT \(recorded)\nOUTPUT \(recorded)\n", workingDirectory: root)
            let path = expected.hasPrefix("/../") ? (base as NSString).deletingLastPathComponent + expected.dropFirst(3) : base + expected
            XCTAssertEqual(recorder.inputs, [path], recorded)
            XCTAssertEqual(recorder.outputs, [path], recorded)
        }
        let absolute = TeXRecorder("INPUT /srv/tex//../shared.dat\nINPUT //srv/x.tex\n", workingDirectory: root)
        XCTAssertEqual(absolute.inputs, ["/srv/shared.dat", "/srv/x.tex"])
    }

    /// R21D-05: a copied project keeps the recorder of the original, whose folder still exists.
    func testTeXRecorderOfACopiedProjectNamesTheFilesOfTheCopy() throws {
        let fm = FileManager.default
        let base = fm.temporaryDirectory.appendingPathComponent("r21d05-\(UUID().uuidString)", isDirectory: true)
        defer { try? fm.removeItem(at: base) }
        for folder in ["orig/paper/data", "orig/common", "copy/paper", "temp/tools", "copy/paper/v2", "copy/paper/figures"] {
            try fm.createDirectory(at: base.appendingPathComponent(folder), withIntermediateDirectories: true)
        }
        try fm.createSymbolicLink(at: base.appendingPathComponent("link"), withDestinationURL: base.appendingPathComponent("copy/paper"))
        let place = base.resolvingSymlinksInPath().standardizedFileURL.path + "/"
        for (what, main, fls, expected) in [
            ("a copy", "copy/paper", "PWD $orig/paper\nINPUT main.tex\nINPUT ./data/one.tex\nINPUT $orig/paper/two.tex\nINPUT ../common/x.tex\nINPUT $orig/common/y.tex\nINPUT ../../z.tex\nINPUT $temp/t.tex",
             ["copy/paper/main.tex", "copy/paper/data/one.tex", "copy/paper/two.tex", "copy/common/x.tex", "copy/common/y.tex", "z.tex", "temp/t.tex"]),
            ("a copy, built from the project folder", "copy/paper", "PWD $orig\nINPUT paper/main.tex\nINPUT common/x.tex",
             ["copy/paper/main.tex", "copy/common/x.tex"]),
            ("a copy inside the project", "copy/paper/v2", "PWD $copy/paper\nINPUT ./main.tex\nINPUT ./data/one.tex\nINPUT ../common/x.tex",
             ["copy/paper/v2/main.tex", "copy/paper/v2/data/one.tex", "copy/common/x.tex"]),
            ("a copy, with a tool in a subfolder", "copy/paper", "PWD $orig/paper\nINPUT main.tex\nPWD $orig/paper/data\nINPUT one.tex\nINPUT ../two.tex",
             ["copy/paper/main.tex", "copy/paper/data/one.tex", "copy/paper/two.tex"]),
            ("the project through a link", "copy/paper", "PWD $link\nINPUT main.tex\nINPUT $link/two.tex\nINPUT ../common/x.tex",
             ["copy/paper/main.tex", "copy/paper/two.tex", "copy/common/x.tex"]),
            ("the project folder", "copy/paper", "PWD $copy\nINPUT ./paper/main.tex\nINPUT common/x.tex",
             ["copy/paper/main.tex", "copy/common/x.tex"]),
            ("a temporary folder", "copy/paper", "PWD $temp\nINPUT $link/main.tex\nINPUT made.tex\nINPUT ../orig/common/x.tex",
             ["link/main.tex", "temp/made.tex", "orig/common/x.tex"]),
            ("a tool in a subfolder", "copy/paper", "PWD $copy/paper\nINPUT main.tex\nPWD $copy/paper/figures\nINPUT plot.tex\nPWD $temp\nINPUT made.tex",
             ["copy/paper/main.tex", "copy/paper/figures/plot.tex", "temp/made.tex"]),
        ] {
            let recorder = TeXRecorder(fls.replacingOccurrences(of: "$", with: place), workingDirectory: base.appendingPathComponent(main),
                                       projectRoot: base.appendingPathComponent("copy"))
            XCTAssertEqual(recorder.inputs, expected.map { place + $0 }, what)
        }
    }

    // MARK: - R15M-65

    func testProjectSearchFreeSpacingClassesAndExpandingFoldScalars() throws {
        func opts(_ query: String) -> SearchOptions {
            SearchOptions(query: query, caseSensitive: false, wholeWord: false, regex: true)
        }

        // (?x)[ ^ ] a-z ] must not match 'm' and must only replace '1'.
        let hits1 = try ProjectSearch.search("m", options: opts("(?x)[ ^ ] a-z ]"))
        XCTAssertTrue(hits1.isEmpty)
        let rep = try ProjectSearch.replaceAll("m1", options: opts("(?x)[ ^ ] a-z ]"), with: "X")
        XCTAssertEqual(rep.text, "mX")
        XCTAssertEqual(rep.count, 1)

        // [\Q\E]a-z] includes literal ']' and range a-z, so 'm' matches.
        let hits2 = try ProjectSearch.search("m", options: opts(#"[\Q\E]a-z]"#))
        XCTAssertEqual(hits2.count, 1)

        // Single-element classes and escaped Unicode letters must not expand-fold.
        XCTAssertTrue(try ProjectSearch.search("fi", options: opts("[ﬁ]")).isEmpty)
        XCTAssertTrue(try ProjectSearch.search("fi", options: opts(#"[\x{FB01}]"#)).isEmpty)
        XCTAssertTrue(try ProjectSearch.search(#"\documentclass"#, options: opts(#"\ß"#)).isEmpty)
        XCTAssertTrue(try ProjectSearch.search("figure", options: opts(#"\ﬁ"#)).isEmpty)
    }

    // MARK: - R15M-66, R15M-67, R15M-68, R15M-75

    func testBibliographyImportEntitiesBracesCommentsAndSpecials() throws {
        // R15M-66: decode entities after parsing BibTeX.
        let evenQuot = #"@article{k, author = "Alice Smith", title = "&quot;Hello, &quot;World", year = {2024}}"#
        let imp1 = try XCTUnwrap(BibliographyImport.importedEntry(response: evenQuot, for: .doi("10.1000/1"), existingKeys: []))
        XCTAssertTrue(imp1.bibtex.contains(#"title = {"Hello, "World}"#), imp1.bibtex)

        let oddQuot = #"@article{k, author = "Alice Smith", title = "5&quot; Floppy", year = {2024}}"#
        let imp2 = try XCTUnwrap(BibliographyImport.importedEntry(response: oddQuot, for: .doi("10.1000/2"), existingKeys: []))
        XCTAssertTrue(imp2.bibtex.contains(#"title = {5" Floppy}"#), imp2.bibtex)

        // R15M-67: track brace depth inside quoted values.
        let bracedInQuotes = #"@article{k, author = "Alice Smith", title = "{"A, B"}", year = {2024}}"#
        let imp3 = try XCTUnwrap(BibliographyImport.importedEntry(response: bracedInQuotes, for: .doi("10.1000/3"), existingKeys: []))
        XCTAssertTrue(imp3.bibtex.contains("title ="), imp3.bibtex)
        XCTAssertTrue(imp3.bibtex.contains("year = {2024}"), imp3.bibtex)

        // R15M-68: odd quote in @comment and literal '}' in @preamble.
        let withComment = """
        @comment{don't break on "odd quote}
        @preamble{"Close }"}
        @article{real2024, author = {Alice}, title = {Real}, year = {2024}}
        """
        let entries = LanguageIndex.bibliographyEntries(in: withComment)
        XCTAssertEqual(entries.map(\.key), ["real2024"])
        let imp4 = try XCTUnwrap(BibliographyImport.importedEntry(response: withComment, for: .doi("10.1000/4"), existingKeys: []))
        XCTAssertTrue(imp4.bibtex.contains("title = {Real}"), imp4.bibtex)

        // R15M-75: # concatenation, backslash parity, case-insensitive isbn and .PDF arXiv.
        let concatAndBackslash = ##"@article{k, author = "Alice", title = "Part 1" # " \\& \\% \\#1", year = {2024}}"##
        let imp5 = try XCTUnwrap(BibliographyImport.importedEntry(response: concatAndBackslash, for: .doi("10.1000/5"), existingKeys: []))
        XCTAssertTrue(imp5.bibtex.contains(##""Part 1" # " \\\& \\\% \\\#1""##), imp5.bibtex)
        XCTAssertEqual(ReferenceIdentifier.parse("isbn:978-0-306-40615-7"), .isbn("9780306406157"))
        XCTAssertEqual(ReferenceIdentifier.parse("https://arxiv.org/pdf/2301.00001.PDF"), .arxiv("2301.00001"))
    }

    // MARK: - R15M-69

    func testEquationPreviewSyntaxDelegatesToTeXSourceScan() {
        let cases: [(String, [String])] = [
            (#"\verb§a©$x$§ and $y$"#, ["y"]),
            (#"\verb |$| and $y$"#, ["y"]),
            (#"\href[opt]{https://a.example/$x$}{text $y$}"#, ["y"]),
            (#"\nolinkurl{a$b} and $y$"#, ["y"]),
            (#"\doi{10.1000/a$b} and $y$"#, ["y"]),
            ("\\NewTCBListing{mycode}{}\n\\begin{mycode}\n$fake$\n\\end{mycode}\n$y$\n", ["y"]),
        ]
        for (src, expected) in cases {
            let scan = MathSourceScanner.scan(src)
            let bodies = scan.regions.map { region -> String in
                let bytes = Array(src.utf8)
                return String(decoding: bytes[region.contentRange.utf8Offset..<region.contentRange.endUTF8Offset], as: UTF8.self)
            }
            XCTAssertEqual(bodies, expected, src)
        }
    }

    // MARK: - R15M-71

    func testCompletionContextCitationGroupCaretWhitespaceAndBraces() {
        let s1 = #"\cite[see] {a}"#
        let caret1 = (s1 as NSString).range(of: "ee").location
        XCTAssertEqual(CompletionContextDetector.citationGroupCaret(in: s1, caretUTF16Offset: caret1), (s1 as NSString).length - 1)

        let s2 = #"\cite[ {see [1]}]{a}"#
        let caret2 = (s2 as NSString).range(of: " ").location
        XCTAssertEqual(CompletionContextDetector.citationGroupCaret(in: s2, caretUTF16Offset: caret2), (s2 as NSString).length - 1)

        // Nested '[' without braces is invalid in LaTeX and must not match.
        let s3 = #"\cite[see [1]]{a}"#
        let caret3 = (s3 as NSString).range(of: "ee").location
        XCTAssertNil(CompletionContextDetector.citationGroupCaret(in: s3, caretUTF16Offset: caret3))
    }

    // MARK: - R15M-13, R15M-15, R15M-48, R15M-76

    func testTeXSourceScanAndLanguageCoreVerbatimAndLiterals() throws {
        // R15M-48: bare \url before % or } must not swallow comment.
        let bare1 = Array(#"\let\oldurl\url % secret"#.utf8)
        XCTAssertEqual(TeXSourceScan.commentStart(bare1, from: 0), bare1.firstIndex(of: UInt8(ascii: "%")))
        let bare2 = Array(#"\newcommand{\myurl}{\url} % secret"#.utf8)
        XCTAssertEqual(TeXSourceScan.commentStart(bare2, from: 0), bare2.firstIndex(of: UInt8(ascii: "%")))

        // R15M-15: \SaveVerb, \mint, and \href with escaped \}
        let sv = Array(#"\SaveVerb{v1}|100%| % real"#.utf8)
        XCTAssertEqual(TeXSourceScan.commentStart(sv, from: 0), sv.lastIndex(of: UInt8(ascii: "%")))
        let mint = Array(#"\mint{python}|x % 2| % real"#.utf8)
        XCTAssertEqual(TeXSourceScan.commentStart(mint, from: 0), mint.lastIndex(of: UInt8(ascii: "%")))
        let href = Array(#"\href{https://example.com/a\}b%20c}{ok} % real"#.utf8)
        XCTAssertEqual(TeXSourceScan.commentStart(href, from: 0), href.lastIndex(of: UInt8(ascii: "%")))

        // R15M-13 & R15M-76: verbatim declarations (multi-line & *TCBListing) and spaced \end.
        let decl = Array("\\NewTCBListing[\n  auto counter\n]{mybox}{}\n".utf8)
        XCTAssertEqual(TeXSourceScan.verbatimDeclaration(decl, name: 1..<14), ["mybox"])
        let renewDecl = Array("\\renewtcblisting{mybox2}{}".utf8)
        XCTAssertEqual(TeXSourceScan.verbatimDeclaration(renewDecl, name: 1..<16), ["mybox2"])

        // R15M-13: static \ifnum and \if11 inactive branches.
        let condSrc = """
        \\ifnum0=1
        \\input{secret_ifnum01}
        \\fi
        \\ifnum1=1
        \\input{real1}
        \\else
        \\input{secret_ifnum11_else}
        \\fi
        \\if11
        \\input{real2}
        \\else
        \\input{secret_if11_else}
        \\fi
        """
        let snap = try LanguageFileSnapshot(sourceID: "main.tex", revision: 1, source: condSrc)
        var activeBytes = Array(condSrc.utf8)
        for range in snap.inactiveBranches.reversed() { activeBytes.removeSubrange(range) }
        let activeSnap = try LanguageFileSnapshot(sourceID: "main.tex", revision: 2, source: String(decoding: activeBytes, as: UTF8.self))
        XCTAssertEqual(activeSnap.includes.map(\.target), ["real1", "real2"])

        // R15M-76: spaced \end {verbatim}, TeXBrackets, TodoComments, CompletionVocabulary, ReferenceNavigation.
        let spacedEnd = "\\begin{verbatim}\n\\label{fake}\n\\end {verbatim}\n\\label{real}\n"
        let snap2 = try LanguageFileSnapshot(sourceID: "v.tex", revision: 1, source: spacedEnd)
        XCTAssertEqual(snap2.references.map(\.key), ["real"])

        let bracketSrc = "\\section{\\begin{verbatim}\n}\n\\end{verbatim}ok}"
        let units = Array(bracketSrc.utf16)
        XCTAssertEqual(TeXBrackets.partner(in: units, at: 8), units.count - 1)

        let todoSrc = "\\NewTCBListing{code}{}\n\\begin{code}\n% TODO: fake\n\\end {code}\n% TODO: real\n"
        XCTAssertEqual(TodoComments.scan(todoSrc).map(\.text), ["real"])

        let vocabSrc = "\\NewTCBListing{code}{}\n\\begin{code}\n\\newcommand{\\fakeCmd}{}\\usepackage{fakePkg}\n\\end {code}\n"
        let vocab = CompletionVocabulary.scan(vocabSrc)
        XCTAssertFalse(vocab.commands.contains("fakeCmd"))
        XCTAssertFalse(vocab.packages.contains("fakePkg"))

        let navSrc = "\\begin{verbatim}\n\\ref{foo}\n\\end{verbatim}\n"
        let refOffset = navSrc.utf8.distance(from: navSrc.utf8.startIndex, to: navSrc.range(of: "foo")!.lowerBound)
        XCTAssertNil(ReferenceToken.at(source: navSrc, utf8Offset: refOffset))
    }

    // MARK: - R15M-50

    /// R16M-07: latexmk names the TeX rule that wrote `main.aux` or `main.bcf`, never "".
    func testBibliographyProvenanceAcceptsTheTeXRuleAsProducer() throws {
        for (ext, rule, producer) in [("aux", "bibtex", "pdflatex"), ("aux", "bibtex", "xelatex"), ("bcf", "biber", "lualatex")] {
            let fm = FileManager.default
            let root = fm.temporaryDirectory.appendingPathComponent("r16m07-\(UUID().uuidString)")
            defer { try? fm.removeItem(at: root) }
            try fm.createDirectory(at: root, withIntermediateDirectories: true)
            func put(_ name: String, _ text: String) throws -> (URL, String) {
                let url = root.appendingPathComponent(name)
                try Data(text.utf8).write(to: url)
                return (url, "\(text.utf8.count) \(BibliographyProvenance.md5Hex(Data(text.utf8)))")
            }
            let (main, mainSum) = try put("main.tex", "\\documentclass{article}\\begin{document}\\cite{k}\\end{document}\n")
            let (bib, bibSum) = try put("refs.bib", "@article{k, title={T}}\n")
            let (control, controlSum) = try put("main.\(ext)", "\\citation{k}\n")
            let (bbl, bblSum) = try put("main.bbl", "\\begin{thebibliography}{1}\\bibitem{k}T\\end{thebibliography}\n")
            _ = try put("main.fdb_latexmk", """
            # Fdb version 4
            ["\(rule) main"] 100 "main.\(ext)" "main.bbl" "main" 100 0
              "main.\(ext)" 100 \(controlSum) "\(producer)"
              "refs.bib" 100 \(bibSum) ""
              (generated)
              "main.bbl"
              "main.blg"
            ["\(producer)"] 200 "main.tex" "main.pdf" "main" 200 0
              "main.\(ext)" 200 \(controlSum) "\(producer)"
              "main.bbl" 100 \(bblSum) "\(rule) main"
              "main.tex" 200 \(mainSum) ""
              (generated)
              "main.\(ext)"
              "main.pdf"

            """)
            func isCurrent() -> Bool {
                BibliographyProvenance.isBibliographyCurrent(bbl: bbl, main: main, root: root, sources: [main], bibInputs: [bib])
            }
            XCTAssertTrue(isCurrent(), "\(rule) under \(producer)")
            // Other citations since then: the checksum still decides.
            try Data("\\citation{other}\n".utf8).write(to: control)
            XCTAssertFalse(isCurrent(), "\(rule) under \(producer)")
        }
    }

    /// R17M-05: `text.tex` and `a/text.tex` are two sources; a name that resolves here is only itself.
    func testBibliographyProvenanceTellsSameNamedSourcesApart() throws {
        let fm = FileManager.default
        let root = fm.temporaryDirectory.appendingPathComponent("r17m05-\(UUID().uuidString)")
        defer { try? fm.removeItem(at: root) }
        try fm.createDirectory(at: root.appendingPathComponent("a"), withIntermediateDirectories: true)
        func put(_ name: String, _ text: String) throws -> (URL, String) {
            let url = root.appendingPathComponent(name)
            try Data(text.utf8).write(to: url)
            return (url, "\(text.utf8.count) \(BibliographyProvenance.md5Hex(Data(text.utf8)))")
        }
        let (main, mainSum) = try put("main.tex", "\\input{a/text}\\input{text}\n")
        let (first, firstSum) = try put("a/text.tex", "A\n")
        let (second, secondSum) = try put("text.tex", "B \\cite{removed}\n")
        let (bib, bibSum) = try put("refs.bib", "@book{removed}\n")
        let (_, auxSum) = try put("main.aux", "\\citation{removed}\n")
        let (bbl, bblSum) = try put("main.bbl", "\\bibitem{removed}\n")
        _ = try put("main.fdb_latexmk", """
        # Fdb version 4
        ["bibtex main"] 100 "main.aux" "main.bbl" "main" 100 0
          "main.aux" 100 \(auxSum) "pdflatex"
          "refs.bib" 100 \(bibSum) ""
          (generated)
          "main.bbl"
        ["pdflatex"] 200 "main.tex" "main.pdf" "main" 200 0
          "a/text.tex" 200 \(firstSum) ""
          "main.aux" 200 \(auxSum) "pdflatex"
          "main.bbl" 100 \(bblSum) "bibtex main"
          "main.tex" 200 \(mainSum) ""
          "text.tex" 200 \(secondSum) ""
          (generated)
          "main.aux"

        """)
        for sources in [[main, first, second], [main, second, first]] {
            func isCurrent() -> Bool {
                BibliographyProvenance.isBibliographyCurrent(bbl: bbl, main: main, root: root, sources: sources, bibInputs: [bib])
            }
            _ = try put("text.tex", "B \\cite{removed}\n")
            XCTAssertTrue(isCurrent())
            _ = try put("text.tex", "A\n")
            XCTAssertFalse(isCurrent(), "the other file's contents")
        }
    }

    func testBibliographyProvenanceCurrentInFdbLatexmk() throws {
        let fm = FileManager.default
        let root = fm.temporaryDirectory.appendingPathComponent("r15m50-\(UUID().uuidString)")
        defer { try? fm.removeItem(at: root) }
        try fm.createDirectory(at: root, withIntermediateDirectories: true)

        let main = root.appendingPathComponent("main.tex")
        let bib = root.appendingPathComponent("refs.bib")
        let aux = root.appendingPathComponent("main.aux")
        let bbl = root.appendingPathComponent("main.bbl")
        let fdb = root.appendingPathComponent("main.fdb_latexmk")

        let mainData = Data("\\documentclass{article}\\begin{document}Edited prose\\cite{k}\\end{document}\n".utf8)
        let bibData = Data("@article{k, title={T}}\n".utf8)
        let auxData = Data("\\citation{k}\n\\bibdata{refs}\n\\gdef \\@abspage@last{1}\n".utf8)
        let bblData = Data("\\begin{thebibliography}{1}\\bibitem{k}T\\end{thebibliography}\n".utf8)

        try mainData.write(to: main)
        try bibData.write(to: bib)
        try auxData.write(to: aux)
        try bblData.write(to: bbl)

        let fdbText = """
        # Fdb version 4
        ["bibtex main"] 100 "main.aux" "main.bbl" "main" 100 0
          "main.aux" 100 \(auxData.count) \(BibliographyProvenance.md5Hex(auxData)) ""
          "refs.bib" 100 \(bibData.count) \(BibliographyProvenance.md5Hex(bibData)) ""
          (generated)
          "main.bbl"
          "main.blg"
        ["pdflatex"] 200 "main.tex" "main.pdf" "main" 200 0
          "main.tex" 200 \(mainData.count) \(BibliographyProvenance.md5Hex(mainData)) ""
          "main.bbl" 100 \(bblData.count) \(BibliographyProvenance.md5Hex(bblData)) "bibtex main"
        """
        try Data(fdbText.utf8).write(to: fdb)

        XCTAssertTrue(BibliographyProvenance.isBibliographyCurrent(
            bbl: bbl, main: main, root: root, sources: [main], bibInputs: [bib]
        ))

        // Modifying refs.bib invalidates fdb provenance.
        try Data("@article{k, title={Changed}}\n".utf8).write(to: bib)
        XCTAssertFalse(BibliographyProvenance.isBibliographyCurrent(
            bbl: bbl, main: main, root: root, sources: [main], bibInputs: [bib]
        ))
    }
}

private final class StubBuildExecutor: BuildProcessExecuting, @unchecked Sendable {
    let log: String
    let writePDF: (URL, Data)?

    init(log: String, writePDF: (URL, Data)?) {
        self.log = log
        self.writePDF = writePDF
    }

    func execute(
        _ request: BuildProcessRequest,
        output: @escaping @Sendable (BuildProcessOutput) async -> Void
    ) async throws -> BuildProcessResult {
        await output(BuildProcessOutput(channel: .standardOutput, bytes: Data(log.utf8)))
        if let (url, data) = writePDF {
            try data.write(to: url)
        }
        return BuildProcessResult(exitCode: 0)
    }

    func cancel(buildID: BuildID) async {}
}
