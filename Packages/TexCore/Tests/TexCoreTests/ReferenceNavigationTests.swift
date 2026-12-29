import LanguageCore
import XCTest

/// Ported to `Linux/crates/language-core/tests/navigation.rs` — keep both
/// suites aligned for parity.
final class ReferenceNavigationTests: XCTestCase {
    /// The token at the `|` caret of `marked` (the `|` is removed).
    private func token(_ marked: String) -> ReferenceToken? {
        let caret = marked.range(of: "|")!
        let offset = marked.utf8.distance(from: marked.startIndex, to: caret.lowerBound)
        return ReferenceToken.at(source: marked.replacingOccurrences(of: "|", with: ""), utf8Offset: offset)
    }

    private func range(_ offset: Int, _ length: Int) -> SourceRange {
        try! SourceRange(utf8Offset: offset, utf8Length: length)
    }

    private func describe(_ spans: [(key: String, range: SourceRange)]) -> [String] {
        spans.map { "\($0.key)@\($0.range.utf8Offset)+\($0.range.utf8Length)" }
    }

    func testTokenInsideReferenceArgumentCarriesKeySpanAndCommand() {
        let found = token("see \\eqref{eq:o|ne} now")
        XCTAssertEqual(found?.kind, .reference)
        XCTAssertEqual(found?.key, "eq:one")
        XCTAssertEqual(found?.command, "eqref")
        XCTAssertEqual(found?.range, range(11, 6))
    }

    func testCaretOnCommandNameSelectsFirstKey() {
        XCTAssertEqual(token("\\eq|ref{x}")?.key, "x")
        XCTAssertEqual(token("\\eq|ref{x}")?.range, range(7, 1))
        XCTAssertEqual(token("\\ci|te{a,b}")?.key, "a")
        XCTAssertEqual(token("|\\ref{a}")?.key, "a")
        XCTAssertEqual(token("\\cite[p.~5]{k}".replacingOccurrences(of: "ci", with: "c|i"))?.key, "k")
    }

    func testListKindsPickTheKeyUnderTheCaretAndNothingOnSeparators() {
        XCTAssertEqual(token("\\cite{alpha, be|ta}")?.key, "beta")
        XCTAssertEqual(token("\\cite{alpha, be|ta}")?.range, range(13, 4))
        XCTAssertEqual(token("\\cite{alpha|, beta}")?.key, "alpha")
        XCTAssertEqual(token("\\cite{alpha, |beta}")?.key, "beta")
        XCTAssertNil(token("\\cite{alpha,| beta}"))
        XCTAssertNil(token("\\cite{a,|}"))
        XCTAssertNil(token("\\ref{| a }"))
    }

    func testBracesAreBoundariesButOptionalArgumentsAreNot() {
        XCTAssertEqual(token("\\ref|{a}")?.key, "a")
        XCTAssertEqual(token("\\ref{|a}")?.key, "a")
        XCTAssertEqual(token("\\ref{a|}")?.key, "a")
        XCTAssertEqual(token("\\ref{a}|")?.key, "a")
        XCTAssertNil(token("\\ref{a} |x"))
        XCTAssertEqual(token("\\cite[p.~5]|{k}")?.key, "k")
        XCTAssertEqual(token("\\cref*{a|}")?.key, "a")
        XCTAssertNil(token("\\cite[p|.~5]{k}"))
        XCTAssertEqual(token("\\ref{a}|\\textbf{x}")?.key, "a")
    }

    func testCommandsMapToKinds() {
        XCTAssertEqual(token("\\label{sec:a|}")?.kind, .label)
        XCTAssertEqual(token("\\citep{k|}")?.kind, .citation)
        XCTAssertEqual(token("\\autocite{k|}")?.command, "autocite")
        XCTAssertEqual(token("\\input{chapters/intro|}")?.kind, .include)
        XCTAssertEqual(token("\\input{chapters/intro|}")?.key, "chapters/intro")
        XCTAssertEqual(token("\\include{c|}")?.kind, .include)
        XCTAssertEqual(token("\\subfile{c|}")?.kind, .include)
        XCTAssertEqual(token("\\bibliography{refs,ot|her}")?.kind, .bibliography)
        XCTAssertEqual(token("\\bibliography{refs,ot|her}")?.key, "other")
        XCTAssertEqual(token("\\addbibresource{refs.bib|}")?.key, "refs.bib")
        XCTAssertEqual(token("\\addbibresource{refs.bib|}")?.kind, .bibliography)
        let graphic = token("\\includegraphics[width=\\linewidth]{fig/plot|}")
        XCTAssertEqual(graphic?.kind, .graphic)
        XCTAssertEqual(graphic?.key, "fig/plot")
        XCTAssertNil(token("\\textbf{x|}"))
        XCTAssertNil(token("\\InputIfFileExists{x|}"))
        XCTAssertNil(token("plain |text"))
    }

    func testCommentsEscapesAndEmptyKeysGiveNothing() {
        XCTAssertNil(token("% \\ref{a|}"))
        XCTAssertNil(token("x % \\ref{a|}"))
        XCTAssertEqual(token("50\\% \\ref{a|}")?.key, "a")
        XCTAssertEqual(token("\\ref{a|} % note")?.key, "a")
        XCTAssertNil(token("\\ref{|}"))
        XCTAssertNil(token("\\ref|{}"))
        XCTAssertNil(token("\\\\ref{a|}"))
    }

    func testAPercentPrintedByALiteralIsNotAComment() {
        XCTAssertEqual(token("\\verb+%+ \\ref{a|}")?.key, "a")
        XCTAssertEqual(token("\\verb*!50%! \\ref{a|}")?.key, "a")
        XCTAssertEqual(token("\\lstinline{%} \\ref{a|}")?.key, "a")
        XCTAssertEqual(token("\\lstinline[x]!%! \\ref{a|}")?.key, "a")
        XCTAssertNil(token("\\verb+%+ % \\ref{a|}"))
        // A comment on an earlier line, ended by a lone CR, does not reach the caret.
        XCTAssertEqual(token("% note\r\\ref{a|}")?.key, "a")
    }

    /// `|` marks the caret, so these literals use other delimiters.
    func testACommandPrintedByALiteralIsNotAToken() {
        XCTAssertNil(token("\\verb+\\ref{a|}+"))
        XCTAssertNil(token("\\verb*+\\re|f{a}+"))
        XCTAssertNil(token("\\lstinline{\\cite[p]{k|}"))
        XCTAssertNil(token("\\lstinline[x]!\\input{ch|}!"))
        // A key group opened inside the literal is not the caret's group.
        XCTAssertNil(token("\\verb+\\ref{+ a|}"))
        XCTAssertNil(token("\\verb§\\ref{°a|§"))
        // The text around a literal still navigates.
        XCTAssertEqual(token("\\verb+\\ref{x}+ \\ref{a|}")?.key, "a")
        XCTAssertEqual(token("\\ref{a|} \\verb+\\ref{x}+")?.key, "a")
        XCTAssertEqual(token("\\\\verb+x+ \\ref{a|}")?.key, "a")
        XCTAssertEqual(token("\\verb+x\n\\ref{a|}+")?.key, "a")
    }

    func testScanWindowStopsAtBlankLinesAndAfter1024Bytes() {
        XCTAssertNil(token("\\cite{a,\n\nb|}"))
        XCTAssertNil(token("\\cite{a,\n  \nb|}"))
        XCTAssertEqual(token("\\cite{a,\nb|}")?.key, "b")
        XCTAssertNil(token("\\cite{" + String(repeating: "a,", count: 600) + "zz|}"))
        XCTAssertEqual(token("\\cite{" + String(repeating: "a,", count: 400) + "zz|}")?.key, "zz")
    }

    func testALoneCarriageReturnBreaksLinesInTheScanWindow() {
        XCTAssertNil(token("\\cite{a,\r\rb|}"))
        XCTAssertNil(token("\\cite{a,\r \rb|}"))
        XCTAssertNil(token("\\cite{a|,\r\rb}"))
        XCTAssertNil(token("\\cite{a,\r\n\r\nb|}"))
        XCTAssertEqual(token("\\cite{a,\rb|}")?.key, "b")
        XCTAssertEqual(token("\\cite{a,\r\nb|}")?.key, "b")
    }

    func testHyperrefNamesItsLabelInTheOptionalArgumentAndCrefrangeInBothArguments() {
        let hyperref = token("see \\hyperref[sec:i|ntro]{the intro}")
        XCTAssertEqual(hyperref?.kind, .reference)
        XCTAssertEqual(hyperref?.key, "sec:intro")
        XCTAssertEqual(hyperref?.command, "hyperref")
        XCTAssertEqual(hyperref?.range, range(14, 9))
        XCTAssertEqual(token("\\hyper|ref[a]{text}")?.key, "a")
        XCTAssertEqual(token("\\hyperref|[a]{text}")?.key, "a")
        XCTAssertNil(token("\\hyperref[a]{te|xt}"))
        XCTAssertEqual(token("\\hyperref[a]{see \\ref{b|}}")?.key, "b")
        XCTAssertNil(token("\\hyperref{http://x.org|}{c}{n}{text}"))
        XCTAssertEqual(token("\\crefrange{a}{b|}")?.key, "b")
        XCTAssertEqual(token("\\crefrange{a}{b|}")?.range, range(14, 1))
        XCTAssertEqual(token("\\Crefrange{a|}{b}")?.key, "a")
        XCTAssertEqual(token("\\cref|range{a}{b}")?.key, "a")
        XCTAssertEqual(token("\\crefrange{a}{b|}")?.kind, .reference)
    }

    func testParserRecordsHyperrefAndCrefrangeKeysAsReferences() throws {
        let source = "\\crefrange{a}{b} \\hyperref[c]{text \\ref{d}}"
        let snapshot = try LanguageFileSnapshot(sourceID: "a.tex", revision: 0, source: source, includeTokens: false)
        let references = snapshot.references.filter { $0.kind == .reference }
        XCTAssertEqual(references.map(\.key), ["a", "b", "c", "d"])
        guard references.count == 4 else { return }
        XCTAssertEqual(describe(ReferenceToken.keySpans(source: source, commandRange: references[0].range)), ["a@11+1", "b@14+1"])
        XCTAssertEqual(describe(ReferenceToken.keySpans(source: source, commandRange: references[2].range)), ["c@27+1"])
    }

    func testOffsetsAndSpansAreUTF8() {
        let found = token("\\section{소개}\\ref{sec:소개|}")
        XCTAssertEqual(found?.key, "sec:소개")
        XCTAssertEqual(found?.range, range(21, 10))
    }

    func testTheNearestCommandWinsAndArgumentsKeepNestedBracesButNotComments() {
        XCTAssertEqual(token("\\ref{a}|\\ref{b}")?.key, "b")
        XCTAssertEqual(token("\\includegraphics{fig/{a}.p|ng}")?.key, "fig/{a}.png")
        XCTAssertEqual(token("\\cite{k1,% note\n  k|2}")?.key, "k2")
        let renamed = ProjectLanguageIndex.renameLabel(in: "\\cref{a,% note\n a}", from: "a", to: "b")
        XCTAssertEqual(renamed.text, "\\cref{b,% note\n b}")
        XCTAssertEqual(renamed.count, 2)
    }

    func testLabelContextBorrowsTheNextLineOnlyAfterExactlyABeginAndOneOption() throws {
        let source = "\\begin{figure} [h]\\label{spaced}\nNext\n\\begin{table}[h][t]\\label{two}\nNext\r\\label{cr}\rAfter\r"
        let index = try ProjectLanguageIndex(snapshots: [LanguageFileSnapshot(sourceID: "x.tex", revision: 0, source: source)])
        XCTAssertEqual(index.labelContext(key: "spaced")?.context, "\\begin{figure} [h]")
        XCTAssertEqual(index.labelContext(key: "two")?.context, "\\begin{table}[h][t]")
        XCTAssertEqual(index.labelContext(key: "cr")?.context, "After")
    }

    func testKeySpansOfAParsedCommandRange() throws {
        let source = "x \\cref[s]{ a ,b,a} y\n\\label{ k }"
        let snapshot = try LanguageFileSnapshot(sourceID: "a.tex", revision: 0, source: source, includeTokens: false)
        let cref = try XCTUnwrap(snapshot.references.first { $0.kind == .reference })
        XCTAssertEqual(cref.range, range(2, 17))
        XCTAssertEqual(describe(ReferenceToken.keySpans(source: source, commandRange: cref.range)), ["a@12+1", "b@15+1", "a@17+1"])
        let label = try XCTUnwrap(snapshot.references.first { $0.kind == .label })
        XCTAssertEqual(describe(ReferenceToken.keySpans(source: source, commandRange: label.range)), ["k@30+1"])
    }

    // MARK: - Definitions

    private let main = "\\input{chapters/a}\n\\bibliography{refs}\n\\ref{sec:a} \\cite{kim} \\cite{old} \\input{missing} \\ref{nope}\n"
    private let chapter = "\\section{A}\\label{sec:a}\n\\input{b}\\includegraphics{fig}\n"

    private func definitionIndex() throws -> ProjectLanguageIndex {
        try ProjectLanguageIndex(snapshots: [
            LanguageFileSnapshot(sourceID: "main.tex", revision: 1, source: main),
            LanguageFileSnapshot(sourceID: "chapters/a.tex", revision: 1, source: chapter),
            LanguageFileSnapshot(sourceID: "chapters/b.tex", revision: 1, source: "B\n"),
            LanguageFileSnapshot(sourceID: "z.tex", revision: 1, source: "\\label{sec:a}\n"),
            LanguageFileSnapshot(sourceID: "thebib.tex", revision: 1, source: "\\bibitem{old} Old.\n\\bibitem{kim} Kim.\n"),
            LanguageFileSnapshot(sourceID: "refs.bib", revision: 1, source: "@article{kim, title={T}}\n", dialect: .bibtex),
        ])
    }

    /// The token just after the first occurrence of `needle` in `source`.
    private func token(in source: String, after needle: String) throws -> ReferenceToken {
        let end = try XCTUnwrap(source.range(of: needle)).upperBound
        return try XCTUnwrap(ReferenceToken.at(source: source, utf8Offset: source.utf8.distance(from: source.startIndex, to: end)))
    }

    func testDefinitionsOfReferencesCitationsIncludesAndBibliographies() throws {
        let index = try definitionIndex()
        func definition(_ needle: String, in source: String? = nil, from sourceID: String = "main.tex") throws -> SourceLocation? {
            index.definition(of: try token(in: source ?? main, after: needle), from: sourceID, root: "main.tex")
        }
        XCTAssertEqual(try definition("\\ref{sec"), SourceLocation(sourceID: "chapters/a.tex", range: range(11, 13)))
        XCTAssertEqual(try definition("\\cite{ki"), SourceLocation(sourceID: "refs.bib", range: range(0, 24)))
        XCTAssertEqual(try definition("\\cite{ol"), SourceLocation(sourceID: "thebib.tex", range: range(0, 13)))
        XCTAssertEqual(try definition("\\input{chap"), SourceLocation(sourceID: "chapters/a.tex", range: range(0, 0)))
        XCTAssertEqual(try definition("\\input{miss"), SourceLocation(sourceID: "missing.tex", range: range(0, 0)))
        XCTAssertEqual(try definition("\\bibliography{re"), SourceLocation(sourceID: "refs.bib", range: range(0, 0)))
        XCTAssertEqual(
            try definition("\\input{", in: chapter, from: "chapters/a.tex"),
            SourceLocation(sourceID: "chapters/b.tex", range: range(0, 0))
        )
        XCTAssertNil(try definition("\\ref{no"))
        XCTAssertNil(try definition("\\label{sec", in: chapter, from: "chapters/a.tex"))
        XCTAssertNil(try definition("\\includegraphics{f", in: chapter, from: "chapters/a.tex"))
    }

    func testDefinitionsOfHyperrefAndCrefrangeKeys() throws {
        let index = try definitionIndex()
        let source = "\\hyperref[sec:a]{A} \\crefrange{nope}{sec:a}"
        let label = SourceLocation(sourceID: "chapters/a.tex", range: range(11, 13))
        XCTAssertEqual(index.definition(of: try token(in: source, after: "\\hyperref[se"), from: "main.tex", root: "main.tex"), label)
        XCTAssertEqual(index.definition(of: try token(in: source, after: "{nope}{se"), from: "main.tex", root: "main.tex"), label)
    }

    /// A name with an extension is read as written when it has no `.tex` file.
    func testIncludeTargetsThatHaveAnExtensionKeepIt() throws {
        let index = try definitionIndex()
        let source = "\\input{figs/plot.tikz} \\include{body.ltx} \\input{chap}"
        func definition(_ needle: String) throws -> String? {
            index.definition(of: try token(in: source, after: needle), from: "main.tex", root: "main.tex")?.sourceID
        }
        XCTAssertEqual(try definition("\\input{fi"), "figs/plot.tikz")
        XCTAssertEqual(try definition("\\include{bo"), "body.ltx")
        XCTAssertEqual(try definition("\\input{ch"), "chap.tex")
    }

    /// TeX reads `name.tex` before `name`, and BibTeX always adds `.bib`.
    func testDottedIncludeNamesGetTexWhenThatFileIsInTheProject() throws {
        let index = try ProjectLanguageIndex(snapshots: [
            LanguageFileSnapshot(sourceID: "main.tex", revision: 1, source: "\\input{sections/3.1}\n"),
            LanguageFileSnapshot(sourceID: "sections/3.1.tex", revision: 1, source: "\\section{Three One}\n"),
        ])
        let source = "\\input{sections/3.1} \\input{figs/plot.tikz} \\bibliography{refs.2024}"
        func definition(_ needle: String) throws -> String? {
            index.definition(of: try token(in: source, after: needle), from: "main.tex", root: "main.tex")?.sourceID
        }
        XCTAssertEqual(try definition("\\input{se"), "sections/3.1.tex")
        XCTAssertEqual(try definition("\\input{fi"), "figs/plot.tikz")
        XCTAssertEqual(try definition("\\bibliography{re"), "refs.2024.bib")
        XCTAssertEqual(index.recursiveOutline(from: "main.tex").map(\.record.title), ["Three One"])
    }

    func testLabelContextIsTheDefiningLineWithoutTheLabel() throws {
        let long = String(repeating: "abcdefghij", count: 10)
        let source = """
        \\begin{equation}
          E = mc^2 \\label{eq:e}
        \\end{equation}
        \\begin{equation}\\label{eq:x}

          a  =   b
        \\end{equation}
        \\begin{figure}[htbp] \\label{fig:x}
          \\centering
        \\end{figure}
        \\label{solo}
        Next line
        \\section{Intro}\\label{sec:intro}
        \(long)\\label{long}

        """
        let index = try ProjectLanguageIndex(snapshots: [LanguageFileSnapshot(sourceID: "ctx.tex", revision: 1, source: source)])
        XCTAssertEqual(index.labelContext(key: "eq:e")?.context, "E = mc^2")
        XCTAssertEqual(index.labelContext(key: "eq:x")?.context, "\\begin{equation} a = b")
        XCTAssertEqual(index.labelContext(key: "fig:x")?.context, "\\begin{figure}[htbp] \\centering")
        XCTAssertEqual(index.labelContext(key: "solo")?.context, "Next line")
        XCTAssertEqual(index.labelContext(key: "sec:intro")?.context, "\\section{Intro}")
        XCTAssertEqual(index.labelContext(key: "long")?.context, String(long.prefix(80)) + "…")
        XCTAssertNil(index.labelContext(key: "missing"))
        let labelOffset = source.utf8.distance(from: source.startIndex, to: source.range(of: "\\label{eq:e}")!.lowerBound)
        XCTAssertEqual(index.labelContext(key: "eq:e")?.location, SourceLocation(sourceID: "ctx.tex", range: range(labelOffset, 12)))
    }

    func testLabelContextsAreEachKeysLabelContextInOnePass() throws {
        let index = try ProjectLanguageIndex(snapshots: [
            LanguageFileSnapshot(sourceID: "b.tex", revision: 0, source: "\\section{B}\\label{dup}\n\\label{solo}\nNext\n"),
            LanguageFileSnapshot(
                sourceID: "a.tex", revision: 0,
                source: "\\ref{dup}\n\\begin{equation}\\label{dup}\n  x\n\\end{equation}\n\\label{dup}\n"),
        ])
        let contexts = index.labelContexts()
        XCTAssertEqual(contexts.keys.sorted(), ["dup", "solo"])
        for key in ["dup", "solo"] {
            XCTAssertEqual(contexts[key]?.location, index.labelContext(key: key)?.location, key)
            XCTAssertEqual(contexts[key]?.context, index.labelContext(key: key)?.context, key)
        }
        XCTAssertEqual(contexts["dup"]?.context, "\\begin{equation} x")
    }

    /// What a typing pause costs a 3,000-label, 60,000-reference project:
    /// `PITEX_TIMING=1 swift test -c release -Xswiftc -enable-testing --filter testLabelContextsTiming`
    func testLabelContextsTiming() throws {
        try XCTSkipUnless(ProcessInfo.processInfo.environment["PITEX_TIMING"] != nil, "timing; run in release")
        let files = try (0..<30).map { file in
            var source = ""
            for label in 0..<100 {
                source += "\\section{Part \(file).\(label)}\\label{sec:\(file)-\(label)}\n"
                for reference in 0..<20 { source += "See \\ref{sec:\((file * 7 + reference) % 30)-\((label + reference) % 100)}.\n" }
            }
            return try LanguageFileSnapshot(sourceID: String(format: "chapter%02d.tex", file), revision: 0, source: source, includeTokens: false)
        }
        let index = try ProjectLanguageIndex(snapshots: files)
        let keys = Set(index.references.filter { $0.record.kind == .label }.map(\.record.key))
        XCTAssertEqual([keys.count, index.references.count], [3_000, 63_000])
        let clock = ContinuousClock()
        var each: [String: String] = [:]
        let perKey = clock.measure { for key in keys { each[key] = index.labelContext(key: key)?.context } }
        print("labelContext per key: \(perKey)")
        var once: [String: (location: SourceLocation, context: String)] = [:]
        print("labelContexts: \(clock.measure { once = index.labelContexts() })")
        XCTAssertEqual([each.count, once.count], [3_000, 3_000])
    }

    // MARK: - Rename

    func testRenameLabelRewritesDefinitionsAndReferencesOnly() {
        let source = """
        \\section{A}\\label{a}
        See \\ref{a}, \\cref{a,b,a} and \\eqref{ab}.
        \\cite{a} % \\ref{a}
        \\begin{verbatim}
        \\ref{a}
        \\end{verbatim}
        \\pageref{ a }
        """
        let renamed = ProjectLanguageIndex.renameLabel(in: source, from: "a", to: "sec:new")
        XCTAssertEqual(renamed.count, 5)
        XCTAssertEqual(renamed.text, """
        \\section{A}\\label{sec:new}
        See \\ref{sec:new}, \\cref{sec:new,b,sec:new} and \\eqref{ab}.
        \\cite{a} % \\ref{a}
        \\begin{verbatim}
        \\ref{a}
        \\end{verbatim}
        \\pageref{ sec:new }
        """)
        let untouched = ProjectLanguageIndex.renameLabel(in: source, from: "zzz", to: "y")
        XCTAssertEqual(untouched.count, 0)
        XCTAssertEqual(untouched.text, source)
    }

    /// R18M-23: the label token is recognised in any file, so the file type decides whether a rename may begin.
    func testRenameLabelBeginsOnlyInTeXFiles() {
        for name in ["main.tex", "MAIN.TEX", "논문.tex", "a.tikz.tex"] {
            XCTAssertTrue(ProjectLanguageIndex.canRenameLabels(in: URL(fileURLWithPath: "/p/" + name)), name)
        }
        for name in ["fig.tikz", "local.sty", "thesis.cls", "notes.md", "refs.bib", "tex", "a.tex.txt"] {
            XCTAssertFalse(ProjectLanguageIndex.canRenameLabels(in: URL(fileURLWithPath: "/p/" + name)), name)
        }
    }

    func testRenameLabelCoversHyperrefAndBothCrefrangeArguments() {
        let source = "\\label{a}\n\\hyperref[a]{see \\ref{a}} \\crefrange{a}{b} \\Crefrange{b}{ a }\n"
            + "\\hyperref{http://a}{a}{a}{a} \\newcommand{\\x}{\\ref{a}}"
        let renamed = ProjectLanguageIndex.renameLabel(in: source, from: "a", to: "z")
        XCTAssertEqual(renamed.text, "\\label{z}\n\\hyperref[z]{see \\ref{z}} \\crefrange{z}{b} \\Crefrange{b}{ z }\n"
            + "\\hyperref{http://a}{a}{a}{a} \\newcommand{\\x}{\\ref{a}}")
        XCTAssertEqual(renamed.count, 5)
    }

    /// One span per key, so an editor can replace each key on its own.
    func testLabelKeyRangesAreTheKeysARenameReplaces() {
        let source = "\\label{a} \\cref{b, a} \\cite{a} \\hyperref[a]{x}"
        XCTAssertEqual(ProjectLanguageIndex.labelKeyRanges(in: source, key: "a"), [range(7, 1), range(19, 1), range(41, 1)])
        XCTAssertEqual(ProjectLanguageIndex.labelKeyRanges(in: source, key: "zzz"), [])
    }

    /// BLOCK-2 (R19M-28) & BLOCK-3 (R19M-26): Rename Label and Go to Definition keep
    /// commas inside single-key `\label`/`\ref` and cover `\linelabel`/`\nllabel`.
    func testR19RenameLabelCommaKeysAndLineLabels() {
        let commaSrc = "\\begin{equation}\\label{eq:1,2}x\\end{equation} See \\ref{eq:1,2}."
        let commaRenamed = ProjectLanguageIndex.renameLabel(in: commaSrc, from: "eq:1,2", to: "eq:new")
        XCTAssertEqual(commaRenamed.count, 2)
        XCTAssertEqual(commaRenamed.text, "\\begin{equation}\\label{eq:new}x\\end{equation} See \\ref{eq:new}.")
        let refOffset = commaSrc.utf8.distance(from: commaSrc.startIndex, to: commaSrc.range(of: "\\ref{eq:1,2}")!.lowerBound) + 6
        XCTAssertEqual(ReferenceToken.at(source: commaSrc, utf8Offset: refOffset)?.key, "eq:1,2")

        let lineSrc = "A line.\\linelabel{ln:c} See \\ref{ln:c}."
        let lineRenamed = ProjectLanguageIndex.renameLabel(in: lineSrc, from: "ln:c", to: "ln:new")
        XCTAssertEqual(lineRenamed.count, 2)
        XCTAssertEqual(lineRenamed.text, "A line.\\linelabel{ln:new} See \\ref{ln:new}.")
        let labelOffset = lineSrc.utf8.distance(from: lineSrc.startIndex, to: lineSrc.range(of: "\\linelabel{ln:c}")!.lowerBound) + 12
        XCTAssertEqual(ReferenceToken.at(source: lineSrc, utf8Offset: labelOffset)?.key, "ln:c")
    }

    func testValidLabelNames() {
        for valid in ["sec:intro", "fig-1_a", "eq.2", "소개"] {
            XCTAssertTrue(ProjectLanguageIndex.isValidLabel(valid), valid)
        }
        for invalid in ["", "a b", "a\tb", "a{", "a}", "a,b", "a%", "a\\b", "a#1"] {
            XCTAssertFalse(ProjectLanguageIndex.isValidLabel(invalid), invalid)
        }
    }

    func testRenameLabelHandlesMixedUnicodeNormalizationsWithoutCorruption() {
        let nfc = "sec:\u{C11C}\u{B860}"
        let nfd = nfc.decomposedStringWithCanonicalMapping
        XCTAssertNotEqual(nfc.utf8.count, nfd.utf8.count)
        let source = "\\section{Intro}\\label{\(nfc)}\nSee \\ref{\(nfd)}."
        let fromNFC = ProjectLanguageIndex.renameLabel(in: source, from: nfc, to: "sec:intro")
        XCTAssertEqual(fromNFC.count, 2)
        XCTAssertEqual(fromNFC.text, "\\section{Intro}\\label{sec:intro}\nSee \\ref{sec:intro}.")
        let fromNFD = ProjectLanguageIndex.renameLabel(in: source, from: nfd, to: "sec:intro")
        XCTAssertEqual(fromNFD.count, 2)
        XCTAssertEqual(fromNFD.text, "\\section{Intro}\\label{sec:intro}\nSee \\ref{sec:intro}.")
        let atEOF = ProjectLanguageIndex.renameLabel(in: "\\label{\(nfc)}\\ref{\(nfd)}", from: nfd, to: "x")
        XCTAssertEqual(atEOF.count, 2)
        XCTAssertEqual(atEOF.text, "\\label{x}\\ref{x}")
    }

    func testRenameLabelIncludesExtendedReferenceCommandsAndRefsAfterURLPercent() {
        let source = """
        \\label{fig:left}
        See \\url{https://example.org/a%20b} and \\ref{fig:left}.
        See \\href{https://example.org/a%20b}{\\autoref{fig:left}}.
        \\subref{fig:left} \\subref*{fig:left} \\vpageref{fig:left} \\autopageref{fig:left} \\namecref{fig:left} \\cpagerefrange{fig:left}{fig:left}
        """
        let renamed = ProjectLanguageIndex.renameLabel(in: source, from: "fig:left", to: "fig:baseline")
        XCTAssertEqual(renamed.count, 10)
        XCTAssertFalse(renamed.text.contains("fig:left"))
    }

    /// R11M-24: `label=` in the options of a listing or a box defines a
    /// label; Rename Label rewrites it with every reference, `\zcref` too.
    func testRenameLabelCoversOptionLabelKeysAndTheRustReferenceCommands() {
        let source = """
        \\begin{lstlisting}[language=Python, label=lst:code, caption={Demo}]
        x = 1
        \\end{lstlisting}
        \\begin{tcolorbox}[label={box:a}]
        Hi
        \\end{tcolorbox}
        \\lstinputlisting[label = lst:file]{a.py}
        Panel \\subref{fig:a} on \\autopageref{fig:a}, \\Cpageref{fig:a}, \\vpageref{fig:a}, \\titleref{fig:a},
        \\namecref{fig:a}, \\zcref{fig:a}, \\zcpageref{fig:a}, \\fullref{fig:a}, \\zcrefrange{fig:a}{fig:b}.
        \\label{fig:a} \\ref{lst:code} \\ref{box:a} \\zref{lst:file}
        """
        let fig = ProjectLanguageIndex.renameLabel(in: source, from: "fig:a", to: "fig:panel")
        XCTAssertEqual(fig.count, 11)
        XCTAssertFalse(fig.text.contains("fig:a"), fig.text)
        let listing = ProjectLanguageIndex.renameLabel(in: source, from: "lst:code", to: "lst:solver")
        XCTAssertEqual(listing.count, 2)
        XCTAssertTrue(listing.text.contains("label=lst:solver,"), listing.text)
        XCTAssertTrue(listing.text.contains("\\ref{lst:solver}"), listing.text)
        let box = ProjectLanguageIndex.renameLabel(in: source, from: "box:a", to: "box:b")
        XCTAssertEqual(box.count, 2)
        XCTAssertTrue(box.text.contains("[label={box:b}]"), box.text)
        XCTAssertEqual(ProjectLanguageIndex.renameLabel(in: source, from: "lst:file", to: "lst:f").count, 2)
    }

    /// R11M-24: reading the options hides nothing else: a `\ref` in a theorem's or proof's optional argument
    /// is still renamed, and a half-open interval at the start of an equation does not swallow the text after it.
    func testReadingOptionLabelsKeepsWhatTheBracketsHold() throws {
        let proof = """
        \\begin{theorem}[Main result, see \\cite{knuth}]\\label{thm:a}
        \\end{theorem}
        \\begin{proof}[Proof of Theorem~\\ref{thm:a}]
        \\end{proof}
        See \\ref{thm:a}.
        """
        let renamed = ProjectLanguageIndex.renameLabel(in: proof, from: "thm:a", to: "thm:main")
        XCTAssertEqual(renamed.count, 3)
        XCTAssertFalse(renamed.text.contains("thm:a"), renamed.text)
        let interval = """
        \\begin{equation}
          [0, 1) \\to R \\label{eq:map}
        \\end{equation}
        \\section{Results}
        By \\eqref{eq:map} and \\cite{knuth}, $f(x) \\in (a, b]$.
        """
        let snapshot = try LanguageFileSnapshot(sourceID: "main.tex", revision: 1, source: interval)
        XCTAssertEqual(snapshot.references.map(\.key), ["eq:map", "eq:map", "knuth"])
        XCTAssertEqual(snapshot.outline.map(\.title), ["Results"])
    }

    /// R11M-24: the item marks of a list and the frame title of a printed file are text, not labels.
    func testAPrintedLabelOptionIsNoLabel() throws {
        let source = """
        \\begin{itemize}[label=--]
        \\item a
        \\end{itemize}
        \\begin{enumerate}[label=A]
        \\item b
        \\end{enumerate}
        \\begin{steps}[label=$-$]
        \\end{steps}
        \\begin{minted}[label=demo.py]{python}
        \\end{minted}
        \\inputminted[label=demo.py]{python}{demo.py}
        \\begin{theorem}[label=thm:a]
        \\end{theorem}
        """
        let snapshot = try LanguageFileSnapshot(sourceID: "main.tex", revision: 1, source: source)
        XCTAssertEqual(snapshot.references.map(\.key), ["thm:a"])
    }

    /// R11M-24: an option label is defined for diagnostics, completion,
    /// hover and Go to Definition.
    func testOptionLabelsAreDefinedLabels() throws {
        let source = "\\begin{lstlisting}[caption={A, b}, label=lst:code]\nprint(1)\n\\end{lstlisting}\nSee \\ref{lst:code} and \\zcref{lst:code}."
        let snapshot = try LanguageFileSnapshot(sourceID: "main.tex", revision: 1, source: source)
        let index = try ProjectLanguageIndex(snapshots: [snapshot])
        XCTAssertEqual(index.diagnostics, [])
        XCTAssertEqual(index.completions(prefix: "lst").map(\.text), ["lst:code"])
        let label = try XCTUnwrap(index.labelContext(key: "lst:code"))
        XCTAssertEqual(label.context, "\\begin{lstlisting}[caption={A, b}, label=] print(1)")
        let use = try XCTUnwrap(ReferenceToken.at(source: source, utf8Offset: source.utf8.count - 4))
        XCTAssertEqual(use.command, "zcref")
        XCTAssertEqual(index.definition(of: use, from: "main.tex", root: "/")?.range, label.location.range)
    }
}
