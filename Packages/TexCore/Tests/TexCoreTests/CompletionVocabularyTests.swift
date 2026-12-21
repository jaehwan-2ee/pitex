import LanguageCore
import XCTest

final class CompletionVocabularyTests: XCTestCase {
    func testScanFindsDefinitionsEnvironmentsAndPackages() {
        let source = """
        \\documentclass[11pt]{amsart}
        \\usepackage[utf8]{inputenc}
        \\usepackage{graphicx, cleveref}
        \\newcommand{\\R}{\\mathbb{R}}
        \\newcommand*\\norm[1]{\\lVert #1\\rVert}
        \\DeclareMathOperator*{\\argmax}{arg\\,max}
        \\def\\eps{\\varepsilon}
        \\let\\oldphi\\phi
        \\NewDocumentCommand{\\pair}{mm}{(#1,#2)}
        \\newenvironment{claim}{}{}
        \\newtheorem{lemma}{Lemma}
        \\begin{tabular}{ll}\\end{tabular}
        """
        let vocabulary = CompletionVocabulary.scan(source)
        XCTAssertEqual(vocabulary.commands, ["R", "norm", "argmax", "eps", "oldphi", "pair"])
        XCTAssertEqual(vocabulary.environments, ["claim", "lemma", "tabular"])
        XCTAssertEqual(vocabulary.packages, ["amsart", "inputenc", "graphicx", "cleveref"])
    }

    func testScanSkipsCommentsVerbAndVerbatim() {
        let source = """
        % \\newcommand{\\dead}{x}
        \\verb|\\newcommand{\\inline}{x}|
        \\begin{verbatim}
        \\newcommand{\\quoted}{x}
        \\usepackage{fake}
        \\end{verbatim}
        \\newcommand{\\live}{x}
        """
        let vocabulary = CompletionVocabulary.scan(source)
        XCTAssertEqual(vocabulary.commands, ["live"])
        XCTAssertEqual(vocabulary.packages, [])
        XCTAssertEqual(vocabulary.environments, ["verbatim"])
    }

    func testScanSkipsInlineListingsAndStarredVerbAndEndsAnUnclosedVerbAtItsLine() {
        for terminator in ["\n", "\r", "\r\n"] {
            let source = [
                "\\lstinline|\\newcommand{\\listing}{x}|",
                "\\lstinline[language=TeX]{\\newcommand{\\braced}{x}}",
                "\\verb*!\\newcommand{\\starred}{x}!",
                "\\verb|unclosed",
                "\\newcommand{\\live}{x}",
            ].joined(separator: terminator)
            XCTAssertEqual(CompletionVocabulary.scan(source).commands, ["live"], terminator.debugDescription)
        }
    }

    func testCommandCompletionsCoverSymbolsPackagesAndProjectMacros() {
        func complete(_ prefix: String, _ vocabulary: CompletionVocabulary = CompletionVocabulary()) -> [String] {
            let context = CompletionContext(kind: .command, prefix: prefix, prefixUTF16Offset: 0)
            return LanguageIndex.completions(for: context, labels: [], citationKeys: [], vocabulary: vocabulary).map(\.text)
        }
        XCTAssertEqual(complete("\\alp"), ["\\alph", "\\alpha"])
        XCTAssertTrue(complete("\\fr").contains("\\frac"))
        XCTAssertTrue(complete("\\includegr").isEmpty, "graphicx not loaded")
        XCTAssertEqual(complete("\\includegr", CompletionVocabulary(packages: ["graphicx"])), ["\\includegraphics"])
        XCTAssertEqual(complete("\\eqr", CompletionVocabulary(packages: ["mathtools"])), ["\\eqref"])
        XCTAssertEqual(complete("\\cre", CompletionVocabulary(packages: ["cleveref"])), ["\\cref", "\\crefrange"])
        XCTAssertTrue(complete("\\mathb").contains("\\mathbf"))
        XCTAssertFalse(complete("\\mathb").contains("\\mathbb"))
        XCTAssertTrue(complete("\\mathb", CompletionVocabulary(packages: ["amssymb"])).contains("\\mathbb"))
        XCTAssertFalse(complete("\\lesss").contains("\\lessgtr"), "AMS symbols need amssymb")
        XCTAssertEqual(complete("\\argm", CompletionVocabulary(commands: ["argmax"])), ["\\argmax"])
    }

    func testEnvironmentContextAndCompletions() throws {
        let text = "\\begin{ali"
        let context = try XCTUnwrap(CompletionContextDetector.context(in: text, caretUTF16Offset: 10))
        XCTAssertEqual(context, CompletionContext(kind: .environment, prefix: "ali", prefixUTF16Offset: 7))
        let amsmath = CompletionVocabulary(packages: ["amsmath"])
        XCTAssertEqual(
            LanguageIndex.completions(for: context, labels: [], citationKeys: [], vocabulary: amsmath).map(\.text),
            ["align", "align*", "alignat", "alignat*", "aligned"]
        )
        let end = try XCTUnwrap(CompletionContextDetector.context(in: "x\n\\end{ite", caretUTF16Offset: 10))
        XCTAssertEqual(end.kind, .environment)
        XCTAssertEqual(
            LanguageIndex.completions(for: end, labels: [], citationKeys: [], vocabulary: CompletionVocabulary(environments: ["itemlist"])).map(\.text),
            ["itemize", "itemlist"]
        )
        XCTAssertEqual(CompletionContextDetector.context(in: "\\begin{align*", caretUTF16Offset: 13)?.prefix, "align*")
        XCTAssertNil(CompletionContextDetector.context(in: "\\begin{a, b", caretUTF16Offset: 11))
        XCTAssertNil(CompletionContextDetector.context(in: "\\emph{ali", caretUTF16Offset: 9))
    }

    func testEnvironmentClosureAddsEndAtTheLineIndent() throws {
        let text = "x\n  \\begin{itemize"
        let closure = try XCTUnwrap(CompletionContextDetector.environmentClosure(in: text, caretUTF16Offset: 18))
        XCTAssertEqual(closure.range, NSRange(location: 18, length: 0))
        XCTAssertEqual(closure.text, "}\n  \n  \\end{itemize}")
        XCTAssertEqual(closure.caretUTF16Offset, 18 + 4)

        let star = try XCTUnwrap(CompletionContextDetector.environmentClosure(in: "\\begin{align*  \nnext", caretUTF16Offset: 13))
        XCTAssertEqual(star.range, NSRange(location: 13, length: 0))
        XCTAssertEqual(star.text, "}\n\n\\end{align*}")
        // Renaming an existing environment: its `}` and `\end` already exist.
        XCTAssertNil(CompletionContextDetector.environmentClosure(
            in: "\\begin{enumerate}\n  \\item a\n\\end{itemize}", caretUTF16Offset: 16))

        // The closer of an auto-paired `\[‸\]` after the caret does not block it.
        let paired = try XCTUnwrap(CompletionContextDetector.environmentClosure(in: "\\[\\begin{aligned\\]", caretUTF16Offset: 16))
        XCTAssertEqual(paired.text, "}\n\n\\end{aligned}")
        XCTAssertEqual(paired.caretUTF16Offset, 18)
        XCTAssertNil(CompletionContextDetector.environmentClosure(in: "$\\begin{aligned $) x", caretUTF16Offset: 15))

        // A CRLF document gets CRLF breaks.
        let crlfText = "x\r\n  \\begin{itemize\r\nnext"
        let crlf = try XCTUnwrap(CompletionContextDetector.environmentClosure(in: crlfText, caretUTF16Offset: 19))
        XCTAssertEqual(crlf.text, "}\r\n  \r\n  \\end{itemize}")
        XCTAssertEqual(crlf.caretUTF16Offset, 19 + 5)
        XCTAssertEqual(TeXSourceScan.matchingLineBreaks("a\nb\n", in: crlfText), "a\r\nb\r\n")
        XCTAssertEqual(TeXSourceScan.matchingLineBreaks("a\nb\n", in: "x\ny"), "a\nb\n")

        XCTAssertNil(CompletionContextDetector.environmentClosure(in: "\\begin{itemize} text", caretUTF16Offset: 14))
        XCTAssertNil(CompletionContextDetector.environmentClosure(in: "\\end{itemize", caretUTF16Offset: 12))
        XCTAssertNil(CompletionContextDetector.environmentClosure(in: "\\begin{", caretUTF16Offset: 7))
    }
}
