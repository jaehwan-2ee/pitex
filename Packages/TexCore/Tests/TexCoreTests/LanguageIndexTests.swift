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
}
