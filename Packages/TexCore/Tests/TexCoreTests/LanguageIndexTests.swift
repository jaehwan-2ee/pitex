import LanguageCore
import XCTest

final class LanguageIndexTests: XCTestCase {
    func testCrossFileDefinitionsUsesAndDeterministicCompletions() throws {
        let main = try LanguageFileSnapshot(
            sourceID: "main.tex",
            revision: 1,
            source: "\\section{소개}\\label{sec:intro}\\input{chapter}"
        )
        let chapter = try LanguageFileSnapshot(
            sourceID: "chapter.tex",
            revision: 1,
            source: "\\subsection{Details}\\ref{sec:intro}\\cite{kim2026}"
        )
        let bib = try LanguageFileSnapshot(
            sourceID: "refs.bib",
            revision: 1,
            source: "@article{kim2026, title={제목}}",
            dialect: .bibtex
        )
        let index = try ProjectLanguageIndex(snapshots: [chapter, bib, main])

        XCTAssertTrue(index.diagnostics.isEmpty)
        XCTAssertEqual(index.references.map { $0.record.key }, ["sec:intro", "kim2026", "sec:intro"])
        XCTAssertEqual(index.bibliography.map { $0.entry.key }, ["kim2026"])
        XCTAssertEqual(
            index.completions(prefix: "sec").map { $0.text },
            ["sec:intro"]
        )
        XCTAssertEqual(
            LanguageIndex.commandCompletions(prefix: "\\subs").map { $0.text },
            ["\\subsection", "\\subset", "\\subseteq", "\\subsubsection"]
        )
        XCTAssertEqual(index.completions(), index.completions())
    }

    func testRecursiveOutlineFollowsIncludesAtTheirSourcePosition() throws {
        let main = try LanguageFileSnapshot(
            sourceID: "main.tex",
            revision: 1,
            source: "\\section{Before}\\input{chapters/a}\\section{After}"
        )
        let a = try LanguageFileSnapshot(
            sourceID: "chapters/a.tex",
            revision: 1,
            source: "\\subsection{A}\\include{b}"
        )
        let b = try LanguageFileSnapshot(
            sourceID: "chapters/b.tex",
            revision: 1,
            source: "\\subsubsection{B}"
        )
        let index = try ProjectLanguageIndex(snapshots: [b, main, a])

        let outline = index.recursiveOutline(from: "main.tex")
        XCTAssertEqual(outline.map { $0.sourceID }, ["main.tex", "chapters/a.tex", "chapters/b.tex", "main.tex"])
        XCTAssertEqual(outline.map { $0.record.title }, ["Before", "A", "B", "After"])
        XCTAssertEqual(outline.map { $0.record.depth }, [2, 3, 4, 2])
    }

    func testBibTeXIndexHandlesNestedGroupsAndIgnoresSpecialEntries() throws {
        let snapshot = try LanguageFileSnapshot(
            sourceID: "library.bib",
            revision: 4,
            source: "% @article{ignored,}\n@string{name = \"Journal\"}\n@article{alpha, title={A {Nested} Title}}\n@book(beta, title=\"B\")",
            dialect: .bibtex
        )

        XCTAssertEqual(snapshot.bibliography.map { $0.type }, ["article", "book"])
        XCTAssertEqual(snapshot.bibliography.map { $0.key }, ["alpha", "beta"])
        XCTAssertEqual(snapshot.minimapRanges.map { $0.kind }, [.bibliography, .bibliography])
        XCTAssertTrue(snapshot.diagnostics.isEmpty)
    }

    func testBibTeXIndexKeepsAnUnclosedLastEntryAndSkipsCommentAndPreamble() throws {
        let snapshot = try LanguageFileSnapshot(
            sourceID: "library.bib",
            revision: 1,
            source: "@comment{old, x}\n@preamble{\"p\"}\n@article{done, title={A}}\n@article{typing, title={Half",
            dialect: .bibtex
        )

        XCTAssertEqual(snapshot.bibliography.map { $0.key }, ["done", "typing"])
        XCTAssertEqual(snapshot.minimapRanges.count, 1)
        XCTAssertEqual(snapshot.diagnostics.count, 1)
    }

    func testBibTeXUnclosedEntryMidFileStopsAtTheNextEntryLine() throws {
        let source = "@article{broken, title={Lost\n  author = {Nobody},\n@book{later, title={Later}, author={Kept}, year=2001}\n@misc{last, year=2002}\n"
        let snapshot = try LanguageFileSnapshot(sourceID: "refs.bib", revision: 1, source: source, dialect: .bibtex)
        let entries = snapshot.bibliography
        XCTAssertEqual(entries.map(\.key), ["broken", "later", "last"])
        XCTAssertEqual(entries.map(\.title), ["Lost author = Nobody,", "Later", nil])
        XCTAssertEqual(entries.map(\.author), [nil, "Kept", nil])
        XCTAssertEqual(entries.map(\.year), [nil, "2001", "2002"])
        XCTAssertEqual(entries.first?.range.utf8Length, source.components(separatedBy: "@book")[0].utf8.count)
        XCTAssertEqual(snapshot.minimapRanges.count, 2)
        XCTAssertEqual(snapshot.diagnostics.count, 1)
    }

    func testBibTeXEntriesExposeTitleAuthorAndYear() throws {
        let source = "@string{jacm = \"J. ACM\"}\n@article{alpha,\n  Title = {A {Nested}\n    Title},\n  % note = {skipped},\n  author = \"Doe, Jane and {R\\\"o}ck, Bob\",\n  journal = jacm,\n  year = 2024,\n}\n@misc(beta, title = \"Part\" # { Two}, YEAR = {1999})\n@book{gamma, publisher = {X}}"
        let entries = LanguageIndex.bibliographyEntries(in: source)
        let snapshot = try LanguageFileSnapshot(sourceID: "refs.bib", revision: 1, source: source, dialect: .bibtex)
        XCTAssertEqual(entries, snapshot.bibliography)

        XCTAssertEqual(entries.map(\.key), ["alpha", "beta", "gamma"])
        XCTAssertEqual(entries.map(\.title), ["A Nested Title", "Part Two", nil])
        XCTAssertEqual(entries.map(\.author), ["Doe, Jane and R\\\"ock, Bob", nil, nil])
        XCTAssertEqual(entries.map(\.year), ["2024", "1999", nil])

        let alpha = entries[0]
        XCTAssertTrue(alpha.matches(""))
        XCTAssertTrue(alpha.matches("ALPHA"))
        XCTAssertTrue(alpha.matches("nested doe"))
        XCTAssertTrue(alpha.matches("  2024 "))
        XCTAssertFalse(alpha.matches("nested 1999"))
        XCTAssertFalse(alpha.matches("jacm"))

        let json = try String(decoding: JSONEncoder().encode(entries[2]), as: UTF8.self)
        XCTAssertFalse(json.contains("title"), json)
        let decoded = try JSONDecoder().decode(
            BibTeXEntry.self,
            from: Data(#"{"type":"book","key":"old","range":{"utf8Offset":0,"utf8Length":1}}"#.utf8)
        )
        XCTAssertNil(decoded.title)
    }

    func testBibTeXCompletionDetailJoinsTitleFirstAuthorAndYear() throws {
        let source = "@article{alpha, title = {A {Nested} Title}, author = \"Doe, Jane and {R\\\"o}ck, Bob\", year = 2024}\n@misc(beta, title = \"Part\" # { Two}, YEAR = {1999})\n@book{gamma, publisher = {X}}"
        XCTAssertEqual(
            LanguageIndex.bibliographyEntries(in: source).map(\.completionDetail),
            ["A Nested Title — Doe et al. (2024)", "Part Two — (1999)", nil]
        )
        // A brace group is one name: a corporate author is not split at its spaces or its "and".
        let corporate = "@misc{who, title={Report}, author={{World Health Organization}}, year=2020}\n@book{bn, author = {{Barnes and Noble} and Doe, J.}}\n@book{nasa, author = \"{NASA} and Roe, A.\"}\n@book{cruz, author = {Cruz, {Mar{\\'\\i}a Jos{\\'e}} and others}}\n@book{cern, author = {{ European Organization for Nuclear\n    Research }}}"
        XCTAssertEqual(
            LanguageIndex.bibliographyEntries(in: corporate).map(\.completionDetail),
            ["Report — World Health Organization (2020)", "Barnes and Noble et al.", "NASA et al.", "Cruz et al.", "European Organization for Nuclear Research"]
        )
        func detail(title: String? = nil, author: String? = nil, year: String? = nil) throws -> String? {
            try BibTeXEntry(
                type: "book", key: "k", range: SourceRange(utf8Offset: 0, utf8Length: 1),
                title: title, author: author, year: year
            ).completionDetail
        }
        XCTAssertEqual(try detail(title: "The {\\TeX}book", author: "Donald E. Knuth", year: "1984"), "The \\TeXbook — Knuth (1984)")
        XCTAssertEqual(try detail(author: "Lamport, Leslie"), "Lamport")
        XCTAssertEqual(try detail(author: "D.~E.~Knuth and A.~Other"), "Knuth et al.")
        XCTAssertEqual(try detail(author: "Jos\\'e Mu\\~noz and A. Other"), "Mu\\~noz et al.")
        XCTAssertEqual(try detail(author: "Ann Roe and Bo Poe", year: "2001"), "Roe et al. (2001)")
        XCTAssertEqual(try detail(year: "1999"), "(1999)")
        XCTAssertEqual(try detail(title: "Alone"), "Alone")
        XCTAssertNil(try detail())
        // Cut like a label context: 80 user-perceived characters, then "…".
        let long = String(repeating: "e\u{301}", count: 90)
        XCTAssertEqual(try detail(title: long), String(repeating: "e\u{301}", count: 80) + "…")
    }

    func testCommentsVerbatimAndEscapedCommandsAreConservative() throws {
        let source = """
        % \\section{commented}
        \\begin{verbatim}
        \\section{verbatim}
        \\label{fake}
        \\end{verbatim}
        \\verb|\\ref{also-fake}|
        \\% \\section{real}
        """
        let snapshot = try LanguageFileSnapshot(sourceID: "main.tex", revision: 1, source: source)

        XCTAssertEqual(snapshot.outline.map { $0.title }, ["real"])
        XCTAssertTrue(snapshot.references.isEmpty)
        // An environment the file declares as a listing prints its body too.
        let declared = try LanguageFileSnapshot(sourceID: "main.tex", revision: 1, source: """
        \\lstnewenvironment{code}{}{}
        \\begin{code}
        \\section{listed}\\label{fake}
        \\end{code}
        """)
        XCTAssertTrue(declared.outline.isEmpty)
        XCTAssertTrue(declared.references.isEmpty)
    }

    func testInlineListingsAreLiteralAndAnUnclosedVerbEndsAtItsLine() throws {
        for terminator in ["\n", "\r", "\r\n"] {
            let source = [
                "\\lstinline|\\label{fake}\\input{fake}|",
                "\\lstinline[language=TeX]{\\ref{fake}} \\verb*+\\cite{fake}+",
                "\\verb|unclosed \\ref{fake}",
                "\\label{real}\\input{chapter}",
            ].joined(separator: terminator)
            let snapshot = try LanguageFileSnapshot(sourceID: "main.tex", revision: 1, source: source)
            XCTAssertEqual(snapshot.references.map(\.key), ["real"], terminator.debugDescription)
            XCTAssertEqual(snapshot.includes.map(\.target), ["chapter"], terminator.debugDescription)
        }
    }

    func testMissingDuplicatesCyclesAndMalformedGroupsAreExplicitAndStable() throws {
        let a = try LanguageFileSnapshot(
            sourceID: "a.tex",
            revision: 1,
            source: "\\label{same}\\ref{missing}\\cite{absent}\\input{b}\\section{oops"
        )
        let b = try LanguageFileSnapshot(
            sourceID: "b.tex",
            revision: 1,
            source: "\\label{same}\\input{a}\\bibitem{present}"
        )
        let index = try ProjectLanguageIndex(snapshots: [b, a])
        let diagnostics = index.diagnostics

        XCTAssertEqual(diagnostics, index.diagnostics)
        XCTAssertTrue(diagnostics.contains { if case .malformedGroup(sourceID: "a.tex", command: "section", range: _) = $0 { true } else { false } })
        XCTAssertTrue(diagnostics.contains { if case .duplicateLabel(key: "same", definitions: _) = $0 { true } else { false } })
        XCTAssertTrue(diagnostics.contains { if case .missingLabel(key: "missing", use: _) = $0 { true } else { false } })
        XCTAssertTrue(diagnostics.contains { if case .missingCitation(key: "absent", use: _) = $0 { true } else { false } })
        XCTAssertTrue(diagnostics.contains { if case .includeCycle(["a.tex", "b.tex", "a.tex"]) = $0 { true } else { false } })
    }

    func testParserReadsHeadingLevelsOptionalArgumentsAndReferenceFamilies() throws {
        let source = """
        \\part{P}\\chapter*{C}\\section[Short]{Long \\emph{x} y}\\paragraph{Par}
        % \\section{Dead}\\label{dead}
        \\label{eq:1}\\eqref{eq:1}\\cref{eq:1, fig:2}\\autoref{fig:2}
        \\cite[p.~5]{knuth}\\citep[see][]{a,b}\\nocite{*}\\parencite{c}
        \\bibitem[K]{knuth}
        \\newcommand{\\r}[1]{\\ref{#1}}\\label{sec:\\thesection}\\input{\\jobname-extra}
        """
        let snapshot = try LanguageFileSnapshot(sourceID: "main.tex", revision: 1, source: source)
        XCTAssertEqual(snapshot.outline.map(\.title), ["P", "C", "Long \\emph{x} y", "Par"])
        XCTAssertEqual(snapshot.outline.map(\.kind), [.part, .chapter, .section, .paragraph])
        XCTAssertEqual(snapshot.outline.map(\.depth), [0, 1, 2, 5])
        XCTAssertEqual(snapshot.diagnostics, [])
        XCTAssertEqual(snapshot.includes, [])
        XCTAssertEqual(snapshot.references.map { "\($0.kind.rawValue):\($0.key)" }, [
            "label:eq:1", "reference:eq:1", "reference:eq:1", "reference:fig:2", "reference:fig:2",
            "citation:knuth", "citation:a", "citation:b", "citation:c", "bibliographyEntry:knuth",
        ])
        let index = try ProjectLanguageIndex(snapshots: [snapshot])
        XCTAssertEqual(index.diagnostics.map { diagnostic -> String in
            switch diagnostic {
            case let .missingLabel(key, _): return "label:\(key)"
            case let .missingCitation(key, _): return "cite:\(key)"
            default: return "\(diagnostic)"
            }
        }, ["label:fig:2", "label:fig:2", "cite:a", "cite:b", "cite:c"])
    }

    func testRecursiveOutlineResolvesInputsAgainstTheRootWithAbsoluteIDs() throws {
        let main = try LanguageFileSnapshot(sourceID: "/p/main.tex", revision: 1, source: "\\section{Intro}\\input{chapters/a}")
        // TeX reads `chapters/b` from the root's directory, not chapters/chapters/.
        let a = try LanguageFileSnapshot(sourceID: "/p/chapters/a.tex", revision: 1, source: "\\section{A}\\input{chapters/b}")
        let b = try LanguageFileSnapshot(sourceID: "/p/chapters/b.tex", revision: 1, source: "\\section{B}")
        let outline = try ProjectLanguageIndex(snapshots: [main, a, b]).recursiveOutline(from: "/p/main.tex")
        XCTAssertEqual(outline.map(\.sourceID), ["/p/main.tex", "/p/chapters/a.tex", "/p/chapters/b.tex"])
        XCTAssertEqual(outline.map(\.record.title), ["Intro", "A", "B"])
    }

    func testMissingCitationsNeedEveryDeclaredBibliographyInTheIndex() throws {
        let main = try LanguageFileSnapshot(sourceID: "main.tex", revision: 1, source: "\\cite{external}\\bibliography{refs}")
        XCTAssertEqual(try ProjectLanguageIndex(snapshots: [main]).diagnostics, [], "refs.bib is not indexed")
        let bib = try LanguageFileSnapshot(sourceID: "refs.bib", revision: 1, source: "@book{local, title={T}}", dialect: .bibtex)
        let diagnostics = try ProjectLanguageIndex(snapshots: [main, bib]).diagnostics
        XCTAssertEqual(diagnostics.count, 1)
        guard case .missingCitation(key: "external", use: _) = diagnostics.first else { return XCTFail("\(diagnostics)") }
        let skipped = try LanguageFileSnapshot(sourceID: "main.tex", revision: 1,
            source: main.source + #"\iffalse \bibliography{draft} \fi"#)
        XCTAssertEqual(try ProjectLanguageIndex(snapshots: [skipped, bib]).diagnostics, diagnostics)
        // A second resource outside the project (a reference manager's
        // library) may hold any key.
        let zotero = try LanguageFileSnapshot(
            sourceID: "main.tex", revision: 1,
            source: "\\cite{local}\\cite{zotero}\\addbibresource{refs.bib}\\addbibresource{/Users/me/Zotero/library.bib}")
        XCTAssertEqual(try ProjectLanguageIndex(snapshots: [zotero, bib]).diagnostics, [])
    }

    func testHeadingLabelsMacroBodiesCommentsPackageLabelsAndSubfiles() throws {
        let main = try LanguageFileSnapshot(sourceID: "main.tex", revision: 1, source: """
        \\newcommand{\\chapterref}[1]{\\ref{#1}}
        \\renewcommand\\paragraph{\\section*{Not a heading}}
        \\def\\x#1{\\label{macro}}
        \\chapter{Intro\\label{chap:intro}}
        \\section{Body}
        \\begin{comment}
        \\label{chap:intro}\\ref{gone}
        \\end{comment}
        See \\ref{chap:intro} on \\pageref{LastPage}.
        \\subfile{chapters/one}
        """)
        let one = try LanguageFileSnapshot(sourceID: "chapters/one.tex", revision: 1, source: "\\section{One}")
        XCTAssertEqual(main.outline.map(\.title), ["Intro", "Body"])
        XCTAssertEqual(main.references.map(\.key), ["chap:intro", "chap:intro", "LastPage"])
        let index = try ProjectLanguageIndex(snapshots: [main, one])
        XCTAssertEqual(index.diagnostics, [])
        XCTAssertEqual(index.recursiveOutline(from: "main.tex").map(\.record.title), ["Intro", "Body", "One"])
    }

    func testStaleSuppressionAndLargeEditRevisionReplacement() throws {
        let old = try LanguageFileSnapshot(sourceID: "main.tex", revision: 8, source: "\\section{Old}")
        let largeSource = String(repeating: "가나다라마바사아자차카타파하\n", count: 10_000) + "\\section{New}"
        let replacement = try LanguageFileSnapshot(sourceID: "main.tex", revision: 9, source: largeSource)
        let stale = try LanguageFileSnapshot(sourceID: "main.tex", revision: 7, source: "stale")

        let replaced = try ProjectLanguageIndex(snapshots: [old]).replacing(replacement)
        XCTAssertEqual(replaced.snapshots["main.tex"]?.outline.map { $0.title }, ["New"])
        XCTAssertEqual(replaced.snapshots["main.tex"]?.revision, replacement.revision)
        XCTAssertThrowsError(try replaced.replacing(stale)) { error in
            XCTAssertEqual(error as? LanguageCoreError, .staleResult(expected: replacement.revision, actual: stale.revision))
        }
        XCTAssertThrowsError(try replaced.snapshot(sourceID: "main.tex", revision: old.revision))
    }

    func testMinimapOrderingIsBySourceRange() throws {
        let snapshot = try LanguageFileSnapshot(
            sourceID: "main.tex",
            revision: 1,
            source: "\\section{A}\n\\label{x}\n\\ref{x}\n\\input{child}"
        )
        XCTAssertEqual(snapshot.minimapRanges.map { $0.kind }, [.outline, .definition, .use, .include])
        XCTAssertEqual(snapshot.minimapRanges.map { $0.range.utf8Offset }, snapshot.minimapRanges.map { $0.range.utf8Offset }.sorted())
    }

    func testTokenlessSnapshotAndStripCommentsMatchFullTokenization() throws {
        let samples = [
            "",
            "% \\documentclass{article}\n\\section{Commented}\n",
            """
            % !TeX root = main.tex
            \\documentclass[11pt]{article} % trailing comment 한글 🚀
            \\begin{document}
            50\\% done and $a%notcomment$ and \\(x%y\\)
            \\section{Intro}\\label{sec:intro}
            See \\ref{sec:intro} and \\cite{knuth84}. % \\bibliography{ignored}
            \\input{chapters/one}
            \\subfile{chapters/two}
            \\bibliography{refs}
            \\addbibresource{extra.bib}
            \\includegraphics{fig1}
            % EOF comment without newline
            """,
            "Plain text with no comments and no documentclass.\n"
        ]
        for (i, source) in samples.enumerated() {
            let full = try LanguageFileSnapshot(sourceID: "s\(i).tex", revision: 1, source: source)
            let tokenless = try LanguageFileSnapshot(sourceID: "s\(i).tex", revision: 1, source: source, includeTokens: false)
            XCTAssertTrue(tokenless.tokens.isEmpty)
            XCTAssertEqual(tokenless.revision, full.revision)
            XCTAssertEqual(tokenless.outline, full.outline)
            XCTAssertEqual(tokenless.includes, full.includes)
            XCTAssertEqual(tokenless.references, full.references)
            XCTAssertEqual(tokenless.bibliography, full.bibliography)
            XCTAssertEqual(tokenless.minimapRanges, full.minimapRanges)
            XCTAssertEqual(tokenless.diagnostics, full.diagnostics)
            XCTAssertEqual(tokenless.bibliographyResources, full.bibliographyResources)

            // Reference behavior: remove lexer .comment tokens and check for .controlSequence("documentclass").
            var expectedCommentFree = source
            for token in full.tokens.reversed() {
                guard case .comment = token.kind else { continue }
                let bytes = expectedCommentFree.utf8
                let lower = bytes.index(bytes.startIndex, offsetBy: token.range.utf8Offset)
                let upper = bytes.index(lower, offsetBy: token.range.utf8Length)
                expectedCommentFree.removeSubrange(lower..<upper)
            }
            let expectedDocClass = full.tokens.contains { $0.kind == .controlSequence("documentclass") }
            let actual = DeterministicTeXLexer.stripCommentsAndDetectDocumentClass(source)
            XCTAssertEqual(actual.commentFree, expectedCommentFree, "Comment stripping mismatch on sample \(i)")
            XCTAssertEqual(actual.hasDocumentClass, expectedDocClass, "documentclass detection mismatch on sample \(i)")
        }

        let bibSource = "% comment\n@article{knuth84, title={TeX}, author={Knuth}, year={1984}}\n"
        let fullBib = try LanguageFileSnapshot(sourceID: "refs.bib", revision: 1, source: bibSource, dialect: .bibtex)
        let tokenlessBib = try LanguageFileSnapshot(sourceID: "refs.bib", revision: 1, source: bibSource, dialect: .bibtex, includeTokens: false)
        XCTAssertTrue(tokenlessBib.tokens.isEmpty)
        XCTAssertEqual(tokenlessBib.bibliography, fullBib.bibliography)
        XCTAssertEqual(tokenlessBib.minimapRanges, fullBib.minimapRanges)
        XCTAssertEqual(tokenlessBib.diagnostics, fullBib.diagnostics)
    }

    func testBibTeXQuoteInsideBracedFieldDoesNotHideFollowingEntries() throws {
        let bib = """
        @article{mueller2001,
          author = {M"uller, Hans},
          title = {First}
        }
        @book{knuth1984,
          author = {Knuth, Donald},
          title = {TeXbook}
        }
        @article{schroeder2010,
          author = {Schr"oder, Eva},
          title = {Third}
        }
        @book{lamport1994,
          author = {Lamport, Leslie},
          title = {LaTeX}
        }
        """
        let entries = LanguageIndex.bibliographyEntries(in: bib)
        XCTAssertEqual(entries.map(\.key), ["mueller2001", "knuth1984", "schroeder2010", "lamport1994"])
    }

    func testBracelessInputIsIndexedWithoutMalformedGroupDiagnostic() throws {
        let source = "\\input chapters/intro\n\\input{chapters/method}\n"
        let snapshot = try LanguageFileSnapshot(sourceID: "main.tex", revision: 0, source: source, includeTokens: false)
        XCTAssertEqual(snapshot.includes.map(\.target), ["chapters/intro", "chapters/method"])
        XCTAssertTrue(snapshot.diagnostics.isEmpty)
    }

    private func verdict(_ source: String) throws -> (duplicate: [String], missing: [String]) {
        let index = try ProjectLanguageIndex(snapshots: [
            LanguageFileSnapshot(sourceID: "main.tex", revision: 1, source: source, includeTokens: false),
        ])
        return index.diagnostics.reduce(into: ([], [])) { found, diagnostic in
            switch diagnostic {
            case let .duplicateLabel(key, _): found.duplicate.append(key)
            case let .missingLabel(key, _): found.missing.append(key)
            default: break
            }
        }
    }

    /// R12M-21: `\iffalse … \fi` counts as a comment and TeX runs one branch
    /// of a conditional. Every verdict is LaTeX's own.
    func testConditionalsDecideWhichLabelsMeet() throws {
        let cases: [(source: String, duplicate: [String], missing: [String])] = [
            (#"\iffalse \newcommand{\tagit}[1]{\label{#1}} \fi \ref{missing}"#, [], ["missing"]),
            (#"\iffalse \externaldocument{draft} \else \ref{missing} \fi"#, [], ["missing"]),
            (#"\externaldocument{live} \iffalse \section{Draft} \fi \ref{external}"#, [], []),
            (#"\iffalse \newlist{problems}{enumerate}{1} \fi \begin{problems}[label=key]\ref{key}"#, [], []),
            (#"\label{q}\iffalse \label{q}\ref{none}\section{Old}\fi \ref{q}"#, [], []),
            (#"\label{q}\iffalse{\label{q}}\fi \ref{q}"#, [], []),
            (#"\iffalse\label{q}\ref{none}\else\label{q}\fi\ref{q}"#, [], []),
            (#"\label{q}\iffalse \ifnum1=1 \label{q}\else x\fi \ref{none}\label{q}\else\ref{gone}\fi"#, [], ["gone"]),
            (#"\label{q}\iffalse \newif\ifdraft \label{q}\fi \label{r}\label{r}\ifnum1=1 x\fi"#, ["r"], []),
            (#"\label{q}\iffalse $a \iff b$ \ifthenelse{a}{b}{c} \label{q}\fi \label{r}\label{r}\ifnum1=1 x\fi"#, ["r"], []),
            (#"\label{q}\iffalse % \fi\#n\label{q}\ref{none}\#n\fi"#, [], []),
            (#"\label{q}\iffalse\begin{verbatim}\#n\fi \ref{none}"#, [], ["none"]),
            (#"\label{q}\iffalse \label{q}\ref{none}"#, ["q"], ["none"]),
            (#"\label{q}% \iffalse\#n\label{q}\ref{none}% \fi\#n"#, ["q"], ["none"]),
            (#"\label{q}\verb|\iffalse| \label{q}\ref{none}\verb|\fi|"#, ["q"], ["none"]),
            (#"\label{q}\begin{verbatim}\#n\iffalse\#n\end{verbatim}\#n\label{q}\ref{none}\begin{verbatim}\#n\fi\#n\end{verbatim}\#n"#, ["q"], ["none"]),
            (#"\newcommand{\open}{\iffalse x\fi}\newcommand{\shut}{\iftrue x\fi}\label{q}\label{q}\ref{none}"#, ["q"], ["none"]),
            (#"\newif\ifdraft\let\ifpaper\iffalse\#n\let\ifbook=\iffalse\#n\label{q}\ifpaper\else\fi\label{q}\ref{none}"#, ["q"], ["none"]),
            (#"\ifx\ifdraft\iffalse\label{q}\else\label{q}\fi\label{r}\label{r}"#, ["r"], []),
            (#"\iflong\label{q}\else\label{q}\fi\ref{q}"#, [], []),
            (#"\ifcase1 \label{q}\or\label{q}\or\label{q}\else\label{q}\fi\ref{q}"#, [], []),
            (#"\iflong\label{q}\else\ifdraft\label{q}\else\label{q}\fi\fi"#, [], []),
            (#"\iflong\label{q}\else\label{q}\fi\label{q}"#, ["q"], []),
            (#"\iflong\else\label{q}\label{q}\fi"#, ["q"], []),
            (#"\iflong\label{q}\fi\ifdraft\else\label{q}\fi"#, ["q"], []),
            (#"\label{q}\iffalse \ifdefempty\x{a}{b}\label{q}\fi \label{r}\ifdraft{x}\fi \ref{r}"#, [], []),
            (#"\iffalse \ifpaper x\fi \label{r}\ifdraft{x}\else{y}\fi \ref{r}"#, [], []),
            (#"\iflong{\label{q}}\else{\label{q}}\fi \ref{q}"#, [], []),
        ]
        for (source, duplicate, missing) in cases {
            let found = try verdict(source)
            XCTAssertEqual(found.duplicate, duplicate, source)
            XCTAssertEqual(found.missing, missing, source)
        }
        let source = #"\section{A}\iffalse\section{B}\input{old}\label{b}\cite{c}\fi\section{C}"#
        let snapshot = try LanguageFileSnapshot(sourceID: "main.tex", revision: 1, source: source)
        XCTAssertEqual(snapshot.outline.map(\.title), ["A", "C"])
        XCTAssertEqual(snapshot.references, [])
        // Navigation and build-target resolution still see the file.
        XCTAssertEqual(snapshot.includes.map(\.target), ["old"])
        // Branches of conditionals in two files are not alternatives.
        let main = try LanguageFileSnapshot(sourceID: "main.tex", revision: 1, source: #"\iflong\label{q}\else\label{r}\fi"#)
        let other = try LanguageFileSnapshot(sourceID: "other.tex", revision: 1, source: #"\iflong\label{r}\else\label{q}\fi"#)
        XCTAssertEqual(try ProjectLanguageIndex(snapshots: [main, other]).diagnostics.count, 2)
    }

    /// R12M-21: a label a macro, a tcolorbox theorem or `xr` makes is not
    /// in the text, so no `\ref` is called undefined beside one.
    func testMacroMadeLabelsSilenceUndefinedReferences() throws {
        let use = try LanguageFileSnapshot(sourceID: "chapter.tex", revision: 1, source: #"\ref{x}"#)
        func missing(_ preamble: String) throws -> Int {
            let main = try LanguageFileSnapshot(sourceID: "main.tex", revision: 1, source: preamble)
            return try ProjectLanguageIndex(snapshots: [main, use]).diagnostics.count
        }
        for preamble in [
            #"\newcommand{\fig}[2]{\begin{figure}x\caption{#1}\label{#2}\end{figure}}"#,
            #"\newcommand{\seclabel}[1]{\label{sec:#1}}"#,
            #"\long\def\fig#1#2{\section{#1}\label{#2}}"#,
            #"\newenvironment{eqn}[1]{\begin{equation}\label{#1}}{\end{equation}}"#,
            #"\newcommandx{\fig}[2][1=x]{\section{#1}\label{#2}}"#,
            #"\newtcbtheorem{mythm}{T}{}{th}"#,
            #"\newtcolorbox[auto counter]{bx}[2][]{title=B, label=#2, #1}"#,
            #"\lstnewenvironment{py}[2][]{\lstset{caption=x, label = #2, #1}}{}"#,
            #"\newcommand{\code}[2]{\lstinputlisting[caption=\textbf{#1}, label=#2]{#1}}"#,
            #"\newenvironment{note}[1]{\begin{tcolorbox}[label=#1]}{\end{tcolorbox}}"#,
            #"\newcommand{\sub}[2]{\subfloat[#1\label{#2}]{x}}"#,
            #"\externaldocument[E-]{other}"#,
            #"\newcommand*{\myexternaldocument}[1]{\externaldocument{#1}}"#,
        ] {
            XCTAssertEqual(try missing(preamble), 0, preamble)
        }
        for preamble in [
            #"\newcommand{\secref}[1]{Section~\ref{sec:#1}}"#,
            #"\newcommand{\marks}{\renewcommand{\labelenumi}{(a)}\begin{axis}[xlabel=x]\end{axis}}"#,
            #"\newtcolorbox{bx}{title=B}"#,
            #"\newenvironment{steps}{\begin{enumerate}[label=(\arabic*)]}{\end{enumerate}}"#,
            #"\newlist{parts}{enumerate}{1}\newenvironment{steps}{\begin{parts}[label=A]}{\end{parts}}"#,
            #"\newcommand{\vertex}[2]{\node[circle, draw, label=above:#1] (#2) {};}"#,
            #"\newcommand{\arrow}[1]{\draw (0,0) -- (1,0) node[label=above:#1] {};}"#,
            #"\lstnewenvironment{py}{}{}"#,
        ] {
            XCTAssertEqual(try missing(preamble), 1, preamble)
        }
    }

    /// R12M-17: a `label=` option is a label where the package writes one to
    /// the .aux: listings, tcolorbox, thm-tools, beamer and tabularray do;
    /// TikZ, pgfplots, enumitem, tasks, fancyvrb and minted print it.
    func testOnlyALabelOptionThatWritesALabelIsOne() throws {
        let cases: [(source: String, isLabel: Bool)] = [
            (#"\begin{lstlisting}[caption=x, label=k]\#nx\#n\end{lstlisting}"#, true),
            (#"\lstinputlisting[label=k]{a.py}"#, true),
            (#"\begin{tcolorbox}[label={k}]x\end{tcolorbox}"#, true),
            (#"\begin{mybox}[label=k]x\end{mybox}"#, true),
            (#"\tcbox[label=k]{x}"#, true),
            (#"\begin{tcbitemize}\tcbitem[label=k] x\end{tcbitemize}"#, true),
            (#"\begin{lemma}[name=N, label=k]x\end{lemma}"#, true),
            (#"\begin{restatable}[label=k]{lemma}{main}x\end{restatable}"#, true),
            (#"\begin{frame}[<+->][label=k]x\#n\end{frame}"#, true),
            (#"\frame[label=k]{x}"#, true),
            (#"\begin{longtblr}[caption={c}, label={k}]{l}a\end{longtblr}"#, true),
            (#"\begin{longtblr}[caption={c}, label=none]{l}a\end{longtblr}"#, false),
            (#"\ctable[caption=c, label=k]{l}{}{a}"#, true),
            (#"\begin{tikzpicture}[label=k]\node[circle, draw, label=above:A, pin=B] {};\end{tikzpicture}"#, false),
            (#"\coordinate[label=left:B] (b); \node[label={[red]left:B}] {}; \pic[label=k]{};"#, false),
            (#"\begin{scope}[label=k]\end{scope}\begin{axis}[label=k]\addplot[label=k]{x};\end{axis}"#, false),
            (#"\begin{enumerate}[label=(\alph*)]\item x\end{enumerate}\begin{itemize}[label=k]\item x\end{itemize}"#, false),
            (#"\newlist{steps}{enumerate}{1}\begin{steps}[label=k]\item x\end{steps}"#, false),
            (#"\begin{tasks}[label=k]\task x\end{tasks}"#, false),
            (#"\begin{minted}[label=k]{python}\#nx\#n\end{minted}\inputminted[label=k]{python}{a.py}"#, false),
            (#"\begin{Verbatim}[label=k]\#nx\#n\end{Verbatim}\VerbatimInput[label=k]{a.txt}"#, false),
        ]
        for (source, isLabel) in cases {
            let snapshot = try LanguageFileSnapshot(sourceID: "main.tex", revision: 1, source: source, includeTokens: false)
            XCTAssertEqual(snapshot.references.filter { $0.kind == .label }.map(\.key), isLabel ? ["k"] : [], source)
        }
    }

    /// R12M-21: Rename Label also follows the text `\iffalse` hides and every
    /// branch, so no key is left behind when the text comes back.
    func testRenameLabelReachesInactiveText() {
        let source = #"\label{q}\iffalse\ref{q}\label{q}\fi\iflong\ref{q}\else\eqref{q}\fi"#
        let renamed = ProjectLanguageIndex.renameLabel(in: source, from: "q", to: "z")
        XCTAssertEqual(renamed.count, 5)
        XCTAssertEqual(renamed.text, source.replacingOccurrences(of: "{q}", with: "{z}"))

        let trueElse = #"\iftrue\label{q}\else\ref{q}\fi\if0\n\eqref{q}\fi"#
        let renamedTrueElse = ProjectLanguageIndex.renameLabel(in: trueElse, from: "q", to: "z")
        XCTAssertEqual(renamedTrueElse.count, 3)
        XCTAssertEqual(renamedTrueElse.text, trueElse.replacingOccurrences(of: "{q}", with: "{z}"))
    }

    /// R14M-20: `\iftrue...\else...\fi` and `\if0...\fi` record their skipped
    /// branches in `inactiveBranches`, suppress diagnostics/declarations inside
    /// them (preserving R13M-17), and handle nested conditionals cleanly.
    func testIfTrueElseAndIfZeroRecordInactiveBranchesWithoutBreakingR13M17() throws {
        func strippingInactive(_ snapshot: LanguageFileSnapshot) -> String {
            var bytes = Array(snapshot.source.utf8)
            for range in snapshot.inactiveBranches.reversed() {
                bytes.removeSubrange(range)
            }
            return String(decoding: bytes, as: UTF8.self)
        }

        // P5a: \iftrue ... \else ... \fi must record the \else branch as inactive.
        let ifTrueSource = """
        \\documentclass{article}
        \\begin{document}
        \\iftrue
        \\input{live}
        \\label{live:1}
        \\else
        \\input{draft}
        \\includegraphics{draft}
        \\bibliography{draft}
        \\section{Draft}
        \\label{dead:1}
        \\ref{missing:dead}
        \\externaldocument{other}
        \\lstnewenvironment{fakeverb}{}{}
        \\newlist{mybox}{enumerate}{1}
        \\fi
        \\begin{fakeverb}
        \\label{real:1}
        \\end{fakeverb}
        \\begin{mybox}[label=box:1]
        \\end{mybox}
        \\ref{live:1}\\ref{real:1}\\ref{box:1}\\ref{dead:1}
        \\end{document}
        """
        let snapTrue = try LanguageFileSnapshot(sourceID: "main.tex", revision: 1, source: ifTrueSource)
        XCTAssertEqual(snapTrue.inactiveBranches.count, 1)
        let activeTrue = strippingInactive(snapTrue)
        XCTAssertTrue(activeTrue.contains("\\input{live}"))
        XCTAssertFalse(activeTrue.contains("draft"))
        XCTAssertEqual(snapTrue.outline, [])
        XCTAssertEqual(snapTrue.bibliographyResources, [])
        XCTAssertFalse(snapTrue.definesHiddenLabels)
        XCTAssertEqual(snapTrue.references.filter { $0.kind == .label }.map(\.key), ["live:1", "real:1", "box:1"])
        let idxTrue = try ProjectLanguageIndex(snapshots: [snapTrue])
        XCTAssertEqual(idxTrue.diagnostics.compactMap { if case let .missingLabel(k, _) = $0 { return k }; return nil }, ["dead:1"])

        // \if0 (with newline, space, and \if01) mirrors \iffalse; \if00 and \if0\flag stay active.
        let ifZeroSource = """
        \\if0
        \\input{draft0}
        \\label{dead0}
        \\externaldocument{fake0}
        \\lstnewenvironment{fakev0}{}{}
        \\else
        \\input{live0}
        \\label{live0}
        \\fi
        \\if01
        \\input{draft01}
        \\label{dead01}
        \\fi
        \\if00
        \\label{active00}
        \\fi
        \\if0\\flag
        \\label{activeFlag}
        \\fi
        \\begin{fakev0}\\label{after0}\\end{fakev0}
        \\ref{dead0}\\ref{dead01}
        """
        let snapZero = try LanguageFileSnapshot(sourceID: "main.tex", revision: 1, source: ifZeroSource)
        XCTAssertEqual(snapZero.inactiveBranches.count, 2)
        let activeZero = strippingInactive(snapZero)
        XCTAssertTrue(activeZero.contains("\\input{live0}"))
        XCTAssertFalse(activeZero.contains("draft0"))
        XCTAssertFalse(activeZero.contains("draft01"))
        XCTAssertFalse(snapZero.definesHiddenLabels)
        XCTAssertEqual(snapZero.references.filter { $0.kind == .label }.map(\.key), ["live0", "active00", "activeFlag", "after0"])
        let idxZero = try ProjectLanguageIndex(snapshots: [snapZero])
        XCTAssertEqual(idxZero.diagnostics.compactMap { if case let .missingLabel(k, _) = $0 { return k }; return nil }, ["dead0", "dead01"])

        // Nested conditionals produce non-overlapping, ascending inactiveBranches.
        let nested = """
        \\iftrue
          \\iftrue
            \\label{a}
          \\else
            \\label{b}
          \\fi
        \\else
          \\iffalse
            \\label{c}
          \\else
            \\label{d}
          \\fi
          \\label{e}
        \\fi
        \\iffalse
          \\iftrue
            \\label{f}
          \\else
            \\label{g}
          \\fi
        \\else
          \\iftrue
            \\label{h}
          \\else
            \\label{i}
          \\fi
        \\fi
        """
        let snapNested = try LanguageFileSnapshot(sourceID: "main.tex", revision: 1, source: nested)
        XCTAssertEqual(snapNested.references.filter { $0.kind == .label }.map(\.key), ["a", "h"])
        XCTAssertEqual(snapNested.inactiveBranches.count, 4)
        for pair in zip(snapNested.inactiveBranches, snapNested.inactiveBranches.dropFirst()) {
            XCTAssertLessThanOrEqual(pair.0.upperBound, pair.1.lowerBound)
        }
        let activeNested = strippingInactive(snapNested)
        XCTAssertTrue(activeNested.contains("\\label{a}"))
        XCTAssertTrue(activeNested.contains("\\label{h}"))
        for dead in ["\\label{b}", "\\label{c}", "\\label{d}", "\\label{e}", "\\label{f}", "\\label{g}", "\\label{i}"] {
            XCTAssertFalse(activeNested.contains(dead), dead)
        }

        // Unclosed \iftrue ... \else without \fi hides nothing.
        let unclosed = try LanguageFileSnapshot(sourceID: "main.tex", revision: 1, source: #"\iftrue\label{a}\else\label{b}"#)
        XCTAssertTrue(unclosed.inactiveBranches.isEmpty)
        XCTAssertEqual(unclosed.references.filter { $0.kind == .label }.map(\.key), ["a", "b"])
    }

    /// R14M-56: unclosed verbatim environments skip to EOF instead of emitting
    /// bogus labels, references, outlines, or diagnostics from their body.
    func testUnclosedVerbatimEnvironmentSkipsBodyToEOF() throws {
        let plain = """
        \\begin{verbatim}
        \\section{Fake}
        \\label{fake}
        \\ref{missing}
        \\cite{nope}
        """
        let snapPlain = try LanguageFileSnapshot(sourceID: "main.tex", revision: 1, source: plain)
        XCTAssertTrue(snapPlain.outline.isEmpty)
        XCTAssertTrue(snapPlain.references.isEmpty)
        XCTAssertTrue(try ProjectLanguageIndex(snapshots: [snapPlain]).diagnostics.isEmpty)

        // Opening-line options are still collected, while body lines are skipped.
        let withOption = """
        \\begin{lstlisting}[label=lst:open]
        \\label{fake}
        \\ref{missing}
        """
        let snapOption = try LanguageFileSnapshot(sourceID: "main.tex", revision: 1, source: withOption)
        XCTAssertEqual(snapOption.references.map { "\($0.kind.rawValue):\($0.key)" }, ["label:lst:open"])
        XCTAssertTrue(try ProjectLanguageIndex(snapshots: [snapOption]).diagnostics.isEmpty)

        // A bracketed line inside an unclosed verbatim body is not an option.
        let bodyBracket = """
        \\begin{verbatim}
        [label=fake_body]
        \\label{fake}
        """
        let snapBodyBracket = try LanguageFileSnapshot(sourceID: "main.tex", revision: 1, source: bodyBracket)
        XCTAssertTrue(snapBodyBracket.references.isEmpty)

        // Custom declared verbatim environments also skip to EOF when unclosed.
        let custom = """
        \\lstnewenvironment{mycode}{}{}
        \\begin{mycode}
        \\label{fake}
        \\ref{missing}
        """
        let snapCustom = try LanguageFileSnapshot(sourceID: "main.tex", revision: 1, source: custom)
        XCTAssertTrue(snapCustom.references.isEmpty)
        XCTAssertTrue(try ProjectLanguageIndex(snapshots: [snapCustom]).diagnostics.isEmpty)
    }

    /// R16M-04 / R23D-03 / R24D-02: `\unless` negates static conditionals (even across comments),
    /// while a macro or comment splitting digits after the second number stays dynamic.
    func testUnlessAndAMacroAfterTheNumberKeepBothBranches() throws {
        func hidden(_ test: String) throws -> [String] {
            let source = test + "\n\\input{yes}\\else\\input{no}\\fi\n"
            let bytes = Array(source.utf8)
            return try LanguageFileSnapshot(sourceID: "main.tex", revision: 1, source: source)
                .inactiveBranches.map { String(decoding: bytes[$0], as: UTF8.self) }
        }
        for test in [#"\ifnum10=1\zero\relax"#, "\\ifnum10=1%\n0\\relax"] { // R17M-10: a comment ends neither
            XCTAssertEqual(try hidden(test), [], test)
        }
        for test in [#"\ifnum1=1"#, #"\ifnum1=1\relax"#, #"\unless \iffalse"#, "\\unless% why\n\\iffalse", #"\unless\ifnum0=1"#] {
            XCTAssertEqual(try hidden(test), [#"\input{no}"#], test)
        }
        for test in [#"\ifnum0=1"#, #"\unless\ifnum1=1"#, #"\unless\iftrue"#, "\\unless % why\n\\iftrue"] {
            XCTAssertEqual(try hidden(test), ["\n\\input{yes}"], test)
        }
    }

    /// R19M-26: text after `\end{document}` or `\endinput` is ignored, `\iftoggle` branches are alternatives,
    /// and `\linelabel`/`\zlabel` define labels.
    func testR19M26InactiveEndToggleAndLineLabels() throws {
        let afterEnd = "\\begin{document}\n\\section{Intro}\\label{sec:intro}\nSee \\ref{sec:intro}.\n\\end{document}\n\\section{Old}\\label{sec:intro}\nSee \\ref{sec:gone}.\n"
        let snap1 = try LanguageFileSnapshot(sourceID: "main.tex", revision: 1, source: afterEnd)
        XCTAssertTrue(try ProjectLanguageIndex(snapshots: [snap1]).diagnostics.isEmpty)

        let toggle = "\\begin{document}\n\\iftoggle{long}{\\section{Long}\\label{sec:m}}{\\section{Short}\\label{sec:m}}\nA line.\\linelabel{ln:c}\nSee \\ref{sec:m} and \\ref{ln:c}.\n\\end{document}\n"
        let snap2 = try LanguageFileSnapshot(sourceID: "main.tex", revision: 1, source: toggle)
        XCTAssertTrue(try ProjectLanguageIndex(snapshots: [snap2]).diagnostics.isEmpty)

        let main = try LanguageFileSnapshot(sourceID: "main.tex", revision: 1, source: "\\begin{document}\n\\input{one}\nSee \\ref{sec:old}.\n\\end{document}\n")
        let one = try LanguageFileSnapshot(sourceID: "one.tex", revision: 1, source: "Text.\n\\endinput\n\\label{sec:old}\n")
        let diags = try ProjectLanguageIndex(snapshots: [main, one]).diagnostics
        XCTAssertTrue(diags.contains { if case .missingLabel(key: "sec:old", use: _) = $0 { return true }; return false })
    }

    /// R19M-27: BibTeX folds citation key case; Biber stays case-sensitive and indexes `ids` aliases.
    func testR19M27BibTeXCaseFoldingAndBiblatexAliases() throws {
        let bib = "@book{Knuth84, ids={texbook}, author={D. Knuth}, title={The TeXbook}, year={1984}}\n"
        let bibSnap = try LanguageFileSnapshot(sourceID: "refs.bib", revision: 1, source: bib, dialect: .bibtex)
        let bibtexMain = try LanguageFileSnapshot(sourceID: "main.tex", revision: 1, source: "\\begin{document}\\cite{knuth84}\\bibliography{refs}\\end{document}")
        XCTAssertTrue(try ProjectLanguageIndex(snapshots: [bibtexMain, bibSnap]).diagnostics.isEmpty)

        let biberMain = try LanguageFileSnapshot(sourceID: "main.tex", revision: 1, source: "\\usepackage[backend=biber]{biblatex}\\addbibresource{refs.bib}\\begin{document}\\cite{texbook}\\end{document}")
        XCTAssertTrue(try ProjectLanguageIndex(snapshots: [biberMain, bibSnap]).diagnostics.isEmpty)

        let biberWrongCase = try LanguageFileSnapshot(sourceID: "main.tex", revision: 1, source: "\\usepackage[backend=biber]{biblatex}\\addbibresource{refs.bib}\\begin{document}\\cite{knuth84}\\end{document}")
        let biberDiags = try ProjectLanguageIndex(snapshots: [biberWrongCase, bibSnap]).diagnostics
        XCTAssertTrue(biberDiags.contains { if case .missingCitation(key: "knuth84", use: _) = $0 { return true }; return false })
    }

    /// R19M-28: commas inside single-key `\label`/`\ref` stay part of the key; `\cref` still splits on commas.
    func testR19M28CommaInsideLabelAndRef() throws {
        let source = "\\begin{document}\\label{eq:1,2} See \\ref{eq:1,2}. \\label{a}\\label{b} \\cref{a, b}\\end{document}"
        let snap = try LanguageFileSnapshot(sourceID: "main.tex", revision: 1, source: source)
        XCTAssertTrue(try ProjectLanguageIndex(snapshots: [snap]).diagnostics.isEmpty)
        XCTAssertTrue(snap.references.contains { $0.kind == .label && $0.key == "eq:1,2" })
    }

    /// R19M-29, R19M-30, R19M-59, R19M-61, R19L-25: math comments, completion after `\\`,
    /// display math prose exclusion, listing option references, and bounded `\renewcommand`.
    func testR19LanguageCoreRegressions() throws {
        // R19M-29
        for mathSrc in ["$a % in $\n+ b$", "\\(a % see \\)\n+ b\\)", "\\[a % see \\]\n+ b\\]"] {
            let math = DeterministicTeXLexer.tokenize("Cost " + mathSrc + " end.").compactMap { token -> String? in
                if case let .math(text) = token.kind { text } else { nil }
            }
            XCTAssertEqual(math, [mathSrc])
        }
        // R19M-30
        for (text, prefix) in [("\\hl", "\\hl"), ("\\\\\\hl", "\\hl"), ("a & b \\\\\\mid", "\\mid"), ("x \\\\\\cite{ab", "ab")] {
            XCTAssertEqual(CompletionContextDetector.context(in: text, caretUTF16Offset: text.utf16.count)?.prefix, prefix, text)
        }
        // R19M-59
        for (open, close) in [("\\[", "\\]"), ("\\begin{equation}", "\\end{equation}"), ("\\begin{align*}", "\\end{align*}")] {
            let src = "\\begin{document}\nTwo words.\n\(open)\n  x = \\frac{aa}{bb} \\quad cc\n\(close)\n\\end{document}\n"
            XCTAssertEqual(ProseText.wordCount(src), 2, open)
            let shown = ProseText.ranges(tokens: DeterministicTeXLexer.tokenize(src), source: src).map {
                String(decoding: Array(src.utf8)[$0.utf8Offset..<$0.endUTF8Offset], as: UTF8.self)
            }
            XCTAssertFalse(shown.contains("aa"), open)
        }
        // R19M-61
        let listing = "\\begin{theorem}\\label{thm:1}T\\end{theorem}\n\\begin{lstlisting}[caption={After \\ref{thm:1}}]\n[label=lst:fake]\n\\end{lstlisting}\n"
        let renamed = ProjectLanguageIndex.renameLabel(in: listing, from: "thm:1", to: "thm:main")
        XCTAssertFalse(renamed.text.contains("{thm:1}"))
        let listSnap = try LanguageFileSnapshot(sourceID: "main.tex", revision: 1, source: listing)
        XCTAssertFalse(listSnap.references.contains { $0.kind == .label && $0.key == "lst:fake" })
        // R19L-25
        let renew = "\\begin{document}\n\\renewcommand{\\arraystretch}{1.3}\n{\\small \\caption{C}\\label{tab:x}}\nSee \\ref{tab:x}.\n\\end{document}\n"
        let renewSnap = try LanguageFileSnapshot(sourceID: "main.tex", revision: 1, source: renew)
        XCTAssertTrue(renewSnap.references.contains { $0.kind == .label && $0.key == "tab:x" })
        XCTAssertTrue(try ProjectLanguageIndex(snapshots: [renewSnap]).diagnostics.isEmpty)
    }

    /// R24D-02: `\csname...\endcsname` before conditionals only makes the next token an operand
    /// when `\csname` itself is preceded by `\let` or `\ifx`, and `\unless` negates static tests.
    func testR24D02CsnameConditionalsAndUnlessParity() throws {
        func inactiveSlices(_ source: String) throws -> [String] {
            let snap = try LanguageFileSnapshot(sourceID: "main.tex", revision: 1, source: source, includeTokens: false)
            let bytes = Array(source.utf8)
            return snap.inactiveBranches.map { String(decoding: bytes[$0], as: UTF8.self) }
        }

        // Vector A: `\csname small\endcsname \ifmmode` must open a conditional so `\input{f1}` stays active.
        let vecA = "\\documentclass{article}\n\\begin{document}\n\\ifnum1=1 \\csname small\\endcsname \\ifmmode x\\else\\input{f1}\\fi \\fi\n\\end{document}\n"
        XCTAssertEqual(try inactiveSlices(vecA), [])

        // Vector B: `\iffalse \csname small\endcsname \ifmmode x\fi SECRET \input{secret}\fi` keeps everything inactive until the outer `\fi`.
        let vecB = "\\documentclass{article}\n\\begin{document}\nLIVE\n\\iffalse \\csname small\\endcsname \\ifmmode x\\fi\nSECRET_AFTER_CSNAME_IF\n\\input{secret}\\fi\n\\end{document}\n"
        let slicesB = try inactiveSlices(vecB)
        XCTAssertEqual(slicesB.count, 1)
        XCTAssertTrue(slicesB[0].contains("SECRET_AFTER_CSNAME_IF"))
        XCTAssertTrue(slicesB[0].contains("\\input{secret}"))

        // Vector C: `\unless\iftrue` marks its first branch inactive; `\unless\iffalse` keeps its body active and marks `\else` inactive.
        let vecC = "\\documentclass{article}\n\\begin{document}\n\\unless\\iftrue\nSECRET_UNLESS\n\\input{secret}\n\\else\n\\input{live}\n\\fi\n\\end{document}\n"
        let slicesC = try inactiveSlices(vecC)
        XCTAssertEqual(slicesC, ["\nSECRET_UNLESS\n\\input{secret}\n"])

        let vecCComment = "\\unless % flip\n  % next\n  \\iftrue\nDEAD\\fi\n"
        XCTAssertEqual(try inactiveSlices(vecCComment), ["\nDEAD"])

        let vecCFalse = "\\unless\\iffalse\n\\section{Live}\n\\else\n\\section{Dead}\n\\fi\n"
        let snapCFalse = try LanguageFileSnapshot(sourceID: "main.tex", revision: 1, source: vecCFalse)
        XCTAssertEqual(snapCFalse.outline.map(\.title), ["Live"])
        XCTAssertEqual(try inactiveSlices(vecCFalse), ["\n\\section{Dead}\n"])

        // Dynamic `\unless\ifmmode` keeps both branches active.
        XCTAssertEqual(try inactiveSlices("\\unless\\ifmmode a\\else b\\fi"), [])

        // Controls: `\let`/`\ifx` with `\csname...\endcsname` still treat the following conditional as an operand.
        for control in [
            "\\expandafter\\let\\csname iffoo\\endcsname\\iffalse\n\\section{Live}\n",
            "\\expandafter\\let\\csname iffoo\\endcsname=\\iffalse\n\\section{Live}\n",
            "\\expandafter\\ifx\\csname iffoo\\endcsname\\iftrue\\section{Live}\\fi\n",
            "\\expandafter\\let\\csname a\\csname b\\endcsname c\\endcsname\\iffalse\n\\section{Live}\n",
            "\\expandafter\\let % comment\n\\csname iffoo\\endcsname\\iffalse\n\\section{Live}\n",
            "\\expandafter\\let\\csname iffoo\\endcsname\\expandafter\\iffalse\n\\section{Live}\n",
        ] {
            let snap = try LanguageFileSnapshot(sourceID: "main.tex", revision: 1, source: control)
            XCTAssertTrue(snap.inactiveBranches.isEmpty, control)
            XCTAssertEqual(snap.outline.map(\.title), ["Live"], control)
        }

        // `\expandafter\newif\csname ifmyflag\endcsname` takes one operand, so a following `\unless\iffalse` still runs.
        XCTAssertEqual(
            try inactiveSlices("\\expandafter\\newif\\csname ifmyflag\\endcsname\n\\unless\\iffalse \\input{f1}\\fi\n"),
            []
        )
        // `\let\foo\unless` names `\unless` as an operand, so `\iftrue` is NOT negated.
        XCTAssertEqual(
            try inactiveSlices("\\let\\foo\\unless\\iftrue \\input{yes}\\else\\input{no}\\fi"),
            ["\\input{no}"]
        )
    }

    /// R25D-01: skipped TeX conditional branches (`\iffalse` / `\unless\iftrue`) do not execute
    /// `\let`/`\string`/`\ifx`/`\ifdefined` and count every nested conditional token lexically,
    /// while active-mode operands still do not open conditionals.
    func testR25D01SkippedConditionalsCountNestedTokensLexically() throws {
        func inactiveSlices(_ source: String) throws -> [String] {
            let snap = try LanguageFileSnapshot(sourceID: "main.tex", revision: 1, source: source, includeTokens: false)
            let bytes = Array(source.utf8)
            return snap.inactiveBranches.map { String(decoding: bytes[$0], as: UTF8.self) }
        }

        let skippedFixtures: [(name: String, block: String)] = [
            ("iffalse_let", "\\iffalse\n\\let\\foo\\iftrue\n\\fi\nSECRETTEXT\n\\input{secret}\n\\fi"),
            ("iffalse_string", "\\iffalse\n\\string\\iftrue\n\\fi\nSECRETTEXT\n\\input{secret}\n\\fi"),
            ("iffalse_ifx", "\\iffalse\n\\ifx\\foo\\iftrue\n\\fi\n\\fi\nSECRETTEXT\n\\input{secret}\n\\fi"),
            ("iffalse_ifdefined", "\\iffalse\n\\ifdefined\\iftrue\n\\fi\n\\fi\nSECRETTEXT\n\\input{secret}\n\\fi"),
            ("unless_iftrue_let", "\\unless\\iftrue\n\\let\\foo\\iftrue\n\\fi\nSECRETTEXT\n\\input{secret}\n\\fi"),
        ]
        for (name, block) in skippedFixtures {
            let source = "\\documentclass{article}\n\\begin{document}\n\(block)\n\\section{Live}\n\\label{live:1}\n\\end{document}\n"
            let snap = try LanguageFileSnapshot(sourceID: "main.tex", revision: 1, source: source, includeTokens: false)
            let bytes = Array(source.utf8)
            let slices = snap.inactiveBranches.map { String(decoding: bytes[$0], as: UTF8.self) }
            XCTAssertEqual(slices.count, 1, name)
            XCTAssertTrue(slices[0].contains("SECRETTEXT"), name)
            XCTAssertTrue(slices[0].contains("\\input{secret}"), name)
            XCTAssertEqual(snap.outline.map(\.title), ["Live"], name)
            XCTAssertEqual(snap.references.filter { $0.kind == .label }.map(\.key), ["live:1"], name)
        }

        // `iffalse_let` with `\end{document}` inside the skipped branch must not cut off live `\input{live}` or labels after `\fi`.
        let endDocVariant = """
        \\documentclass{article}
        \\begin{document}
        See \\ref{live:after}.
        \\iffalse
        \\let\\foo\\iftrue
        \\fi
        \\end{document}
        \\fi
        \\input{live}
        \\section{LiveAfter}
        \\label{live:after}
        \\end{document}
        """
        let endSnap = try LanguageFileSnapshot(sourceID: "main.tex", revision: 1, source: endDocVariant, includeTokens: false)
        let endSlices = try inactiveSlices(endDocVariant)
        XCTAssertEqual(endSlices.count, 1)
        XCTAssertTrue(endSlices[0].contains("\\end{document}"))
        XCTAssertEqual(endSnap.includes.map(\.target), ["live"])
        XCTAssertEqual(endSnap.outline.map(\.title), ["LiveAfter"])
        XCTAssertTrue(try ProjectLanguageIndex(snapshots: [endSnap]).diagnostics.isEmpty)

        // Active-mode controls: operand conditionals at top level must NOT open conditionals or hide live sections/inputs.
        for control in [
            "\\let\\foo\\iftrue\n\\section{Live}\n\\input{live}\n\\else\n\\section{AlsoLive}\n\\fi\n",
            "\\let\\foo\\iffalse\n\\section{Live}\n\\input{live}\n\\fi\n",
            "\\ifx\\foo\\iftrue\n\\section{Live}\n\\input{live}\n\\else\n\\section{AlsoLive}\n\\fi\n",
            "\\string\\iftrue\n\\section{Live}\n\\input{live}\n\\else\n\\section{AlsoLive}\n\\fi\n",
            "\\ifdefined\\iftrue\n\\section{Live}\n\\input{live}\n\\else\n\\section{AlsoLive}\n\\fi\n",
            "\\expandafter\\let\\csname iffoo\\endcsname\\iffalse\n\\section{Live}\n\\input{live}\n\\fi\n",
        ] {
            let snap = try LanguageFileSnapshot(sourceID: "main.tex", revision: 1, source: control, includeTokens: false)
            XCTAssertTrue(snap.inactiveBranches.isEmpty, control)
            XCTAssertTrue(snap.outline.map(\.title).contains("Live"), control)
            XCTAssertEqual(snap.includes.map(\.target), ["live"], control)
        }

        // Undefined custom `\if...` operands inside skipped branches are not conditionals in TeX,
        // while TeX/e-TeX conditional primitives still count lexically.
        let undefFixtures: [(name: String, block: String)] = [
            ("iffalse_newif_undef", "\\iffalse\n\\newif\\ifdraft\n\\section{Dead}\n\\label{dead:1}\n\\input{secret}\n\\fi"),
            ("iffalse_let_undef_iftrue", "\\iffalse\n\\let\\ifdraft\\iftrue\n\\fi\n\\section{Dead}\n\\label{dead:1}\n\\input{secret}\n\\fi"),
            ("iffalse_ifdefined_undef", "\\iffalse\n\\ifdefined\\ifdraft\n\\fi\n\\section{Dead}\n\\label{dead:1}\n\\input{secret}\n\\fi"),
        ]
        for (name, block) in undefFixtures {
            let source = "\\documentclass{article}\n\\begin{document}\nBEFORE\n\(block)\n\\section{Live}\n\\label{live:1}\n\\input{live}\n\\end{document}\n"
            let snap = try LanguageFileSnapshot(sourceID: "main.tex", revision: 1, source: source, includeTokens: false)
            let bytes = Array(source.utf8)
            let slices = snap.inactiveBranches.map { String(decoding: bytes[$0], as: UTF8.self) }
            XCTAssertEqual(slices.count, 1, name)
            XCTAssertTrue(slices[0].contains("\\section{Dead}"), name)
            XCTAssertTrue(slices[0].contains("\\input{secret}"), name)
            XCTAssertFalse(slices[0].contains("\\section{Live}"), name)
            XCTAssertFalse(slices[0].contains("\\input{live}"), name)
            XCTAssertEqual(snap.outline.map(\.title), ["Live"], name)
            XCTAssertEqual(snap.references.filter { $0.kind == .label }.map(\.key), ["live:1"], name)
            let secretInc = try XCTUnwrap(snap.includes.first { $0.target == "secret" }, name)
            let liveInc = try XCTUnwrap(snap.includes.first { $0.target == "live" }, name)
            XCTAssertTrue(snap.inactiveBranches[0].contains(secretInc.range.utf8Offset), name)
            XCTAssertFalse(snap.inactiveBranches[0].contains(liveInc.range.utf8Offset), name)
        }

        let nestedUndef = """
        \\documentclass{article}
        \\begin{document}
        BEFORE
        \\iftrue
        \\iffalse
        \\newif\\ifdraft
        DEAD
        \\fi
        LIVEOUT
        \\section{Live}
        \\input{live}
        \\fi
        \\end{document}
        """
        let nestedSnap = try LanguageFileSnapshot(sourceID: "main.tex", revision: 1, source: nestedUndef, includeTokens: false)
        let nestedSlices = try inactiveSlices(nestedUndef)
        XCTAssertEqual(nestedSlices.count, 1, "iftrue_iffalse_newif_undef")
        XCTAssertTrue(nestedSlices[0].contains("DEAD"), "iftrue_iffalse_newif_undef")
        XCTAssertFalse(nestedSlices[0].contains("LIVEOUT"), "iftrue_iffalse_newif_undef")
        XCTAssertFalse(nestedSlices[0].contains("\\input{live}"), "iftrue_iffalse_newif_undef")
        XCTAssertEqual(nestedSnap.outline.map(\.title), ["Live"], "iftrue_iffalse_newif_undef")
        XCTAssertEqual(nestedSnap.includes.map(\.target), ["live"], "iftrue_iffalse_newif_undef")
    }

    /// R26D-03, R26D-04, R26D-05: `@`-macro & delimited `\def` skipping (with unclosed mid-edit safety),
    /// active-mode `\else`/`\or`/`\fi` operand gating, and unified 28 TeX/e-TeX/pdfTeX/XeTeX/LuaTeX
    /// conditional primitives.
    func testR26D03_04_05DefinitionSkippingActiveOperandsAndAll28Primitives() throws {
        func parse(_ source: String) throws -> (outline: [String], inactive: [String], labels: [String]) {
            let snap = try LanguageFileSnapshot(sourceID: "main.tex", revision: 1, source: source, includeTokens: false)
            let bytes = Array(source.utf8)
            return (
                snap.outline.map(\.title),
                snap.inactiveBranches.map { String(decoding: bytes[$0], as: UTF8.self) },
                snap.references.filter { $0.kind == .label }.map(\.key)
            )
        }

        // R26D-03: `@`-containing macro names and delimited `\def`/`\gdef`/`\edef`/`\xdef` parameter text.
        for defCmd in ["def", "gdef", "edef", "xdef"] {
            let atMacro = "\\makeatletter\n\\\(defCmd)\\my@hide{\\iffalse}\n\\makeatother\n\\section{LiveOne}\n\\\(defCmd)\\my@end{\\fi}\n"
            let atRes = try parse(atMacro)
            XCTAssertEqual(atRes.outline, ["LiveOne"], defCmd)
            XCTAssertEqual(atRes.inactive, [], defCmd)

            let delim = "\\\(defCmd)\\mya(\\iffalse){ok}\\section{LiveOne}\\label{live:1}\\\(defCmd)\\myb(\\fi){ok}\n"
            let delimRes = try parse(delim)
            XCTAssertEqual(delimRes.outline, ["LiveOne"], defCmd)
            XCTAssertEqual(delimRes.labels, ["live:1"], defCmd)
            XCTAssertEqual(delimRes.inactive, [], defCmd)
        }

        // Escaped braces, brackets, `%` comments in parameter text, and ExplSyntax `_`/`:` names.
        for extraDef in [
            "\\def\\foo\\{\\iffalse\\}{ok}\\section{LiveOne}\\def\\bar\\{\\fi\\}{ok}\n",
            "\\def\\foo[#1\\iffalse]{ok}\\section{LiveOne}\\def\\bar[#1\\fi]{ok}\n",
            "\\def\\mya(% comment\n  \\iffalse){ok}\\section{LiveOne}\\def\\myb(\\fi){ok}\n",
            "\\ExplSyntaxOn\n\\def\\my_hide:n#1{\\iffalse}\n\\ExplSyntaxOff\n\\section{LiveOne}\n\\def\\my_end:n#1{\\fi}\n",
            "\\makeatletter\\newcommand\\@hide{\\iffalse}\\makeatother\\section{LiveOne}\\newcommand\\@end{\\fi}\n",
            "\\def\\foo\n{\\iffalse}\\section{LiveOne}\\def\\bar\n{\\fi}\n",
        ] {
            let res = try parse(extraDef)
            XCTAssertEqual(res.outline, ["LiveOne"], extraDef)
            XCTAssertEqual(res.inactive, [], extraDef)
        }

        // R26D-03 guardrail: unclosed `\def\foo` typed mid-edit must NOT consume following sections or labels.
        for midEdit in [
            "\\def\\foo\n\\section{Intro}\\label{sec:intro}\n",
            "\\def\\foo#1\n\\section{Intro}\\label{sec:intro}\n",
            "{\\def\\foo}\\section{Intro}\\label{sec:intro}\n",
            "\\def\\foo(unclosed\n\\section{Intro}\\label{sec:intro}\n",
            "\\def\\foo{unclosed\n\\section{Intro}\\label{sec:intro}\n",
        ] {
            let res = try parse(midEdit)
            XCTAssertEqual(res.outline, ["Intro"], midEdit)
            XCTAssertEqual(res.labels, ["sec:intro"], midEdit)
        }

        // R26D-03 Stage-3 parity: `@`-prefixed control words like `\def@foo{...}` are not `\def`,
        // and unclosed `\def\foo` must not skip across a blank line (`\par`) into a following group.
        let defAtFoo = "\\makeatletter\n\\def@foo{\\section{Keep}\\input{live}}\n\\makeatother\n"
        let defAtFooSnap = try LanguageFileSnapshot(sourceID: "main.tex", revision: 1, source: defAtFoo, includeTokens: false)
        XCTAssertEqual(defAtFooSnap.outline.map(\.title), ["Keep"])
        XCTAssertEqual(defAtFooSnap.includes.map(\.target), ["live"])

        for afterBlank in [
            "\\def\\foo\n\n{\\section{AfterBlank}}\n",
            "\\def\\foo\r\n\r\n{\\section{AfterBlank}}\n",
            "\\def\\foo#1\n\n{\\section{AfterBlank}}\n",
        ] {
            let res = try parse(afterBlank)
            XCTAssertEqual(res.outline, ["AfterBlank"], afterBlank)
        }
        // Control: a single line break (or comment line) directly before `{` still skips the definition body.
        let commentBridged = "\\def\\foo\n  % body follows\n  {\\iffalse}\\section{LiveOne}\\def\\bar\n{\\fi}\n"
        let commentBridgedRes = try parse(commentBridged)
        XCTAssertEqual(commentBridgedRes.outline, ["LiveOne"])
        XCTAssertEqual(commentBridgedRes.inactive, [])

        // R26D-04: active-mode `\else`, `\or`, `\fi` operands inside `\iftrue` / `\ifcase` do not flip or close branches.
        let elseOperands = [
            "\\let\\myelse\\else",
            "\\let\\myelse=\\else",
            "\\let\\my@else = \\else",
            "\\futurelet\\a\\b\\else",
            "\\string\\else",
            "\\meaning\\else",
            "\\noexpand\\else",
            "\\expandafter\\let\\csname myelse\\endcsname\\else",
            "\\string % a=\n\\else",
        ]
        for op in elseOperands {
            let src = "\\iftrue\n\(op)\n\\section{Live}\n\\else\n\\section{Dead}\n\\fi\n"
            let res = try parse(src)
            XCTAssertEqual(res.outline, ["Live"], op)
            XCTAssertEqual(res.inactive, ["\n\\section{Dead}\n"], op)
        }

        let fiOperands = [
            "\\let\\myfi\\fi",
            "\\let\\myfi=\\fi",
            "\\futurelet\\a\\b\\fi",
            "\\string\\fi",
            "\\meaning\\fi",
            "\\noexpand\\fi",
            "\\expandafter\\let\\csname myfi\\endcsname=\\fi",
        ]
        for op in fiOperands {
            let src = "\\iftrue\n\(op)\n\\section{Live}\n\\else\n\\section{Dead}\n\\fi\n"
            let res = try parse(src)
            XCTAssertEqual(res.outline, ["Live"], op)
            XCTAssertEqual(res.inactive, ["\n\\section{Dead}\n"], op)
        }

        let orOperands = [
            "\\let\\myor\\or",
            "\\let\\myor=\\or",
            "\\futurelet\\a\\b\\or",
            "\\string\\or",
            "\\meaning\\or",
            "\\noexpand\\or",
        ]
        for op in orOperands {
            let src = "\\iftrue\n\(op)\n\\section{Live}\n\\else\n\\section{Dead}\n\\fi\n"
            let res = try parse(src)
            XCTAssertEqual(res.outline, ["Live"], op)
            XCTAssertEqual(res.inactive, ["\n\\section{Dead}\n"], op)
        }

        // R26D-04 controls: complete `\let\a\b`, `\ifx\a\b`, and `\string=` followed by real `\else`/`\fi` still act normally.
        for control in [
            "\\iftrue\n\\let\\a\\b\n\\section{Live}\n\\else\n\\section{Dead}\n\\fi\n",
            "\\iftrue\n\\string=\\else\n\\section{Dead}\n\\fi\n\\section{Live}\n",
        ] {
            let res = try parse(control)
            XCTAssertEqual(res.outline, ["Live"], control)
            XCTAssertEqual(res.inactive.count, 1, control)
            XCTAssertTrue(res.inactive[0].contains("\\section{Dead}"), control)
        }

        // R26D-05: canonical 28 primitives table and lexical counting inside skipped `\iffalse` branches.
        let expected28: Set<String> = [
            "if", "ifcat", "ifnum", "ifdim", "ifodd", "ifvmode", "ifhmode", "ifmmode",
            "ifinner", "ifvoid", "ifhbox", "ifvbox", "ifx", "ifeof", "iftrue",
            "iffalse", "ifcase", "ifdefined", "ifcsname", "iffontchar", "ifincsname",
            "ifpdfprimitive", "ifpdfabsnum", "ifpdfabsdim",
            "ifprimitive", "ifabsnum", "ifabsdim", "ifcondition",
        ]
        XCTAssertEqual(LanguageIndex.texConditionalPrimitives, expected28)
        XCTAssertEqual(LanguageIndex.texConditionalPrimitives.count, 28)

        for prim in [
            "ifincsname", "ifpdfprimitive", "ifpdfabsnum", "ifpdfabsdim",
            "ifprimitive", "ifabsnum", "ifabsdim", "ifcondition",
        ] {
            let src = "\\iffalse\n\\let\\foo\\\(prim)\n\\fi\n\\section{Dead}\n\\fi\n\\section{Live}\n"
            let res = try parse(src)
            XCTAssertEqual(res.outline, ["Live"], prim)
            XCTAssertEqual(res.inactive.count, 1, prim)
            XCTAssertTrue(res.inactive[0].contains("\\section{Dead}"), prim)
            XCTAssertFalse(res.inactive[0].contains("\\section{Live}"), prim)
        }
    }
}
