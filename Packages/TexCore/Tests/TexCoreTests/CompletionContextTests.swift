import LanguageCore
import XCTest

/// Ported to `Linux/crates/language-core/tests/completion.rs` — keep both
/// suites aligned for parity.
final class CompletionContextTests: XCTestCase {
    private func detect(_ source: String, _ caret: Int? = nil) -> CompletionContext? {
        CompletionContextDetector.context(
            in: source,
            caretUTF16Offset: caret ?? source.utf16.count
        )
    }

    func testCommandPrefixAtCaretIncludesBackslash() {
        let context = detect("\\sub")
        XCTAssertEqual(context?.kind, .command)
        XCTAssertEqual(context?.prefix, "\\sub")
        XCTAssertEqual(context?.prefixUTF16Offset, 0)
    }

    func testBareBackslashAndPlainText() {
        XCTAssertEqual(detect("\\")?.kind, .command)
        XCTAssertEqual(detect("\\")?.prefix, "\\")
        XCTAssertNil(detect("hello "))
        XCTAssertNil(detect(""))
        XCTAssertNil(detect("3 + 4"))
    }

    func testEscapedBackslashIsNotACommand() {
        XCTAssertNil(detect("\\\\ab"))
        XCTAssertNil(detect("x \\\\"))
    }

    func testCitationContexts() {
        let context = detect("\\cite{kim")
        XCTAssertEqual(context?.kind, .citation)
        XCTAssertEqual(context?.prefix, "kim")
        XCTAssertEqual(context?.prefixUTF16Offset, 6)

        let empty = detect("\\cite{")
        XCTAssertEqual(empty?.kind, .citation)
        XCTAssertEqual(empty?.prefix, "")
        XCTAssertEqual(empty?.prefixUTF16Offset, 6)
    }

    func testCommaSeparatedAndWhitespaceCitationKeys() {
        let second = detect("\\cite{foo,ba")
        XCTAssertEqual(second?.kind, .citation)
        XCTAssertEqual(second?.prefix, "ba")
        XCTAssertEqual(second?.prefixUTF16Offset, 10)

        let spaced = detect("\\cite{foo, ba")
        XCTAssertEqual(spaced?.kind, .citation)
        XCTAssertEqual(spaced?.prefix, "ba")

        let first = detect("\\cite{foo,ba", 8)
        XCTAssertEqual(first?.kind, .citation)
        XCTAssertEqual(first?.prefix, "fo")
    }

    func testOptionalArgumentAndStarredCitationCommands() {
        let optional = detect("\\cite[see]{ki")
        XCTAssertEqual(optional?.kind, .citation)
        XCTAssertEqual(optional?.prefix, "ki")

        let starred = detect("\\citep*{x")
        XCTAssertEqual(starred?.kind, .citation)
        XCTAssertEqual(starred?.prefix, "x")

        let natbib = detect("\\parencite{al")
        XCTAssertEqual(natbib?.kind, .citation)
        XCTAssertEqual(natbib?.prefix, "al")
    }

    func testReferenceContexts() {
        let reference = detect("\\ref{sec:in")
        XCTAssertEqual(reference?.kind, .reference)
        XCTAssertEqual(reference?.prefix, "sec:in")

        XCTAssertEqual(detect("\\pageref{a")?.kind, .reference)
        XCTAssertEqual(detect("\\eqref{eq:")?.kind, .reference)
        XCTAssertEqual(detect("\\cref{x")?.kind, .reference)
        XCTAssertEqual(detect("\\autoref{x")?.kind, .reference)
    }

    func testUnrecognisedGroupsAndEscapedGroupsDoNotComplete() {
        XCTAssertNil(detect("\\section{ti"))
        XCTAssertNil(detect("\\label{x"))
        XCTAssertNil(detect("\\foo{bar"))
        XCTAssertNil(detect("\\cite\\{k"))
        XCTAssertNil(detect("\\\\cite{k"))
    }

    func testWhitespaceBetweenCommandAndBrace() {
        let context = detect("\\cite {ki")
        XCTAssertEqual(context?.kind, .citation)
        XCTAssertEqual(context?.prefix, "ki")
    }

    func testNonBMPTextBeforeCaretKeepsUTF16Offsets() {
        // "한😀" is 3 UTF-16 units; `\cite{k` starts its prefix at 3 + 6.
        let context = detect("한😀\\cite{k")
        XCTAssertEqual(context?.kind, .citation)
        XCTAssertEqual(context?.prefix, "k")
        XCTAssertEqual(context?.prefixUTF16Offset, 9)
    }

    func testContextualCompletionsFilterProjectKeySets() {
        let citations = LanguageIndex.completions(
            for: CompletionContext(kind: .citation, prefix: "k", prefixUTF16Offset: 0),
            labels: ["sec:intro"],
            citationKeys: ["kim2026", "knuth1984", "other"]
        )
        XCTAssertEqual(citations.map { $0.text }, ["kim2026", "knuth1984"])
        XCTAssertEqual(citations.map { $0.kind }, [.citation, .citation])

        let references = LanguageIndex.completions(
            for: CompletionContext(kind: .reference, prefix: "sec", prefixUTF16Offset: 0),
            labels: ["sec:intro", "sec:methods", "fig:x"],
            citationKeys: ["sec:cite"]
        )
        XCTAssertEqual(references.map { $0.text }, ["sec:intro", "sec:methods"])
        XCTAssertTrue(references.allSatisfy { $0.kind == .label })

        let commands = LanguageIndex.completions(
            for: CompletionContext(kind: .command, prefix: "\\sub", prefixUTF16Offset: 0),
            labels: [],
            citationKeys: []
        )
        XCTAssertEqual(commands.map { $0.text }, ["\\subparagraph", "\\subsection", "\\subset", "\\subseteq", "\\subsubsection"])
        XCTAssertTrue(commands.allSatisfy { $0.kind == .command })
    }

    func testCitationCompletionsMatchKeyPrefixesThenEntryWordsWithDetails() throws {
        let bibliography = LanguageIndex.bibliographyEntries(in: """
            @misc{snow, title = {Winter is coming}}
            @article{zeta, title = {Snow and ice}, author = {Roe, Ann and Poe, Bo}, year = 2020}
            @book{alpha, title = {Snowfall}, author = {Donald E. Knuth}}
            @misc{orphan, title = {Snowy}}
            """)
        let keys: Set = ["snow", "zeta", "alpha", "sn-bibitem"]
        func complete(_ prefix: String) -> [LanguageCompletion] {
            LanguageIndex.completions(
                for: CompletionContext(kind: .citation, prefix: prefix, prefixUTF16Offset: 0),
                labels: [], citationKeys: keys, bibliography: bibliography
            )
        }
        let snow = LanguageCompletion(text: "snow", kind: .citation, detail: "Winter is coming")
        let zeta = LanguageCompletion(text: "zeta", kind: .citation, detail: "Snow and ice — Roe et al. (2020)")
        let alpha = LanguageCompletion(text: "alpha", kind: .citation, detail: "Snowfall — Knuth")
        let bibitem = LanguageCompletion(text: "sn-bibitem", kind: .citation)

        // Key-prefix matches first, then entries whose key, title, author or
        // year contain the prefix; each group sorted by key. Only project
        // keys are offered (`orphan` is not one).
        XCTAssertEqual(complete("sn"), [bibitem, snow, alpha, zeta])
        XCTAssertEqual(complete(""), [alpha, bibitem, snow, zeta])
        XCTAssertEqual(complete("Win"), [snow], "keys match case-sensitively, entry words do not")
        XCTAssertEqual(complete("knuth"), [alpha])
        XCTAssertEqual(complete("2020"), [zeta])
        XCTAssertEqual(complete("x"), [])

        // A nil detail is left out of the JSON, as serde's skip_serializing_if does.
        let encoder = JSONEncoder()
        encoder.outputFormatting = .sortedKeys
        XCTAssertEqual(
            String(decoding: try encoder.encode([bibitem, snow]), as: UTF8.self),
            #"[{"kind":"citation","text":"sn-bibitem"},{"detail":"Winter is coming","kind":"citation","text":"snow"}]"#
        )
        XCTAssertEqual(
            try JSONDecoder().decode(LanguageCompletion.self, from: Data(#"{"text":"k","kind":"citation"}"#.utf8)),
            LanguageCompletion(text: "k", kind: .citation)
        )
    }

    func testReferenceCompletionsCarryLabelContextAsDetail() {
        let labels: Set = ["fig:plot", "eq:energy", "sec:intro"]
        let details = ["eq:energy": "\\begin{equation} E = mc^2", "sec:intro": "\\section{Introduction}"]
        func complete(_ prefix: String) -> [LanguageCompletion] {
            LanguageIndex.completions(
                for: CompletionContext(kind: .reference, prefix: prefix, prefixUTF16Offset: 0),
                labels: labels, citationKeys: [], labelDetails: details
            )
        }
        XCTAssertEqual(complete(""), [
            LanguageCompletion(text: "eq:energy", kind: .label, detail: "\\begin{equation} E = mc^2"),
            LanguageCompletion(text: "fig:plot", kind: .label),
            LanguageCompletion(text: "sec:intro", kind: .label, detail: "\\section{Introduction}"),
        ])
        XCTAssertEqual(complete("eq"), [LanguageCompletion(text: "eq:energy", kind: .label, detail: "\\begin{equation} E = mc^2")])
        XCTAssertEqual(complete("Intro"), [], "references match the key prefix only")
    }

    // ── file and package arguments ──

    private let projectFiles = [
        "main.tex", "chapters/intro.tex", "chapters/method.tex", "chapters/old.TEX", "figs/plot-1.png", "figs/a_b.PDF",
        "figs/diagram.svg", "notes.md", "refs.bib", "lib/extra.bib",
    ]

    private func argument(_ source: String) -> (kind: CompletionContextKind?, prefix: String?, offset: Int?, names: [String]) {
        guard let context = detect(source) else { return (nil, nil, nil, []) }
        let names = LanguageIndex.completions(
            for: context, labels: [], citationKeys: [], projectFiles: projectFiles
        ).map(\.text)
        return (context.kind, context.prefix, context.prefixUTF16Offset, names)
    }

    private func assertArgument(
        _ source: String, _ kind: CompletionContextKind, _ prefix: String, _ offset: Int, _ names: [String],
        file: StaticString = #filePath, line: UInt = #line
    ) {
        let found = argument(source)
        XCTAssertEqual(found.kind, kind, file: file, line: line)
        XCTAssertEqual(found.prefix, prefix, file: file, line: line)
        XCTAssertEqual(found.offset, offset, file: file, line: line)
        XCTAssertEqual(found.names, names, file: file, line: line)
    }

    func testFileArgumentsCompleteProjectPaths() {
        assertArgument("\\input{chap", .input, "chap", 7, ["chapters/intro", "chapters/method"])
        XCTAssertEqual(argument("\\include{chapters/in").names, ["chapters/intro"])
        XCTAssertEqual(argument("\\subfile{").names, ["chapters/intro", "chapters/method", "main"])
        assertArgument("\\includeonly{chapters/intro,chapters/m", .input, "chapters/m", 28, ["chapters/method"])
        XCTAssertNil(detect("\\input{main,ch"), "\\input takes one file")
        assertArgument("\\includegraphics[width=0.5\\linewidth]{figs/p", .graphic, "figs/p", 38, ["figs/plot-1.png"])
        XCTAssertEqual(argument("\\includegraphics{fig").names, ["figs/a_b.PDF", "figs/plot-1.png"])
        assertArgument("\\bibliography{refs,li", .bibliography, "li", 19, ["lib/extra"])
        assertArgument("\\addbibresource{", .bibResource, "", 16, ["lib/extra.bib", "refs.bib"])
        let context = detect("\\input{ma")!
        XCTAssertEqual(
            LanguageIndex.completions(for: context, labels: [], citationKeys: [], projectFiles: ["main.tex"]),
            [LanguageCompletion(text: "main", kind: .file)]
        )
    }

    func testPackageAndClassArgumentsCompleteCatalogueNames() {
        assertArgument("\\usepackage[utf8]{ams", .package, "ams", 18, ["amsmath", "amssymb", "amsthm"])
        XCTAssertEqual(argument("\\RequirePackage{xcolor,list").names, ["listings"])
        XCTAssertEqual(argument("\\usepackage{math").names, ["mathtools"])
        XCTAssertEqual(argument("\\usepackage{amsa").names, [], "classes are not packages")
        assertArgument("\\documentclass[11pt]{ams", .documentClass, "ams", 21, ["amsart", "amsbook", "amsproc"])
        XCTAssertEqual(argument("\\documentclass{art").names, ["article"])
    }

    /// R16M-13: a closed `{…}` group before the caret and a `%` comment after it do not hide the
    /// key group; text after a citation is still no citation.
    func testCitationGroupCaretSkipsClosedGroupsAndComments() {
        func inserted(_ source: String, at marker: String) -> String? {
            let units = source as NSString
            return CompletionContextDetector.citationGroupCaret(in: source, caretUTF16Offset: units.range(of: marker).location)
                .map { units.replacingCharacters(in: NSRange(location: $0, length: 0), with: ",new") }
        }
        for source in [
            #"\cite[\emph{see} p. 2]{old}"#,
            #"\cite[{see [1]} p. 2]{old}"#,
            "\\cite[see p. 2]% note\n{old}",
            "\\cite[see p. 2 % old ]{draft}\n]{old}",
        ] {
            XCTAssertEqual(inserted(source, at: "p. 2"), source.replacingOccurrences(of: "{old}", with: "{old,new}"), source)
        }
        // R17M-11: the group's end is not the brace in a comment.
        XCTAssertEqual(inserted("\\cite[see p. 2]{old,% } gone\nreal}", at: "p. 2"), "\\cite[see p. 2]{old,% } gone\nreal,new}")
        XCTAssertNil(inserted(#"\cite[see]{old} p. 2"#, at: "p. 2"))
        XCTAssertNil(inserted(#"\footnote{\cite{old} p. 2}"#, at: "p. 2"))
    }
}
