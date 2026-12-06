import Foundation
import LanguageCore
import XCTest

/// Ported to `Linux/crates/language-core/tests/bibliography_import.rs` —
/// keep both suites aligned for parity. The DOI and Open Library responses
/// are verbatim captures from the live services.
final class BibliographyImportTests: XCTestCase {
    // MARK: - Fixtures

    /// doi.org (DataCite) for 10.48550/arXiv.1706.03762.
    private let dataCiteResponse = #"""
    @misc{https://doi.org/10.48550/arxiv.1706.03762,
      doi = {10.48550/ARXIV.1706.03762},
      url = {https://arxiv.org/abs/1706.03762},
      author = {Vaswani, Ashish and Shazeer, Noam and Parmar, Niki and Uszkoreit, Jakob and Jones, Llion and Gomez, Aidan N. and Kaiser, Lukasz and Polosukhin, Illia},
      keywords = {Computation and Language (cs.CL), Machine Learning (cs.LG)},
      title = {Attention Is All You Need},
      publisher = {arXiv},
      year = {2017},
      copyright = {arXiv.org perpetual, non-exclusive license}
    }
    """#

    /// doi.org (Crossref) for 10.1145/3292500.3330701: one line, leading space.
    private let crossrefResponse = #" @inproceedings{Akiba_2019, series={KDD ’19}, title={Optuna: A Next-generation Hyperparameter Optimization Framework}, url={http://dx.doi.org/10.1145/3292500.3330701}, DOI={10.1145/3292500.3330701}, booktitle={Proceedings of the 25th ACM SIGKDD International Conference on Knowledge Discovery &amp; Data Mining}, publisher={ACM}, author={Akiba, Takuya and Sano, Shotaro and Yanase, Toshihiko and Ohta, Takeru and Koyama, Masanori}, year={2019}, month=July, pages={2623–2631}, collection={KDD ’19} }"#

    /// Open Library for ISBN 9780262033848 (the keys Pitex reads).
    private let openLibraryResponse = #"{"ISBN:9780262033848": {"title": "Introduction to Algorithms", "authors": [{"name": "Thomas H. Cormen"}, {"name": "Charles E. Leiserson"}, {"name": "Ronald L. Rivest"}, {"name": "Clifford Stein"}], "publishers": [{"name": "The MIT Press"}], "publish_date": "2009"}}"#

    // MARK: - ReferenceIdentifier

    func testParseRecognisesDoiForms() {
        XCTAssertEqual(ReferenceIdentifier.parse("10.1145/3292500.3330701"), .doi("10.1145/3292500.3330701"))
        XCTAssertEqual(ReferenceIdentifier.parse("  doi:10.1145/3292500.3330701 \n"), .doi("10.1145/3292500.3330701"))
        XCTAssertEqual(ReferenceIdentifier.parse("https://doi.org/10.48550/arXiv.1706.03762"), .doi("10.48550/arXiv.1706.03762"))
        XCTAssertEqual(ReferenceIdentifier.parse("http://dx.doi.org/10.1000/ABC-def"), .doi("10.1000/ABC-def"))
        XCTAssertNil(ReferenceIdentifier.parse("10.123/abc"))
        XCTAssertNil(ReferenceIdentifier.parse("10.1145/ 3292500"))
        XCTAssertNil(ReferenceIdentifier.parse("doi:"))
    }

    func testParseRecognisesArxivFormsWithoutVersion() {
        XCTAssertEqual(ReferenceIdentifier.parse("1706.03762"), .arxiv("1706.03762"))
        XCTAssertEqual(ReferenceIdentifier.parse("arXiv:1706.03762v5"), .arxiv("1706.03762"))
        XCTAssertEqual(ReferenceIdentifier.parse("ARXIV:2401.12345"), .arxiv("2401.12345"))
        XCTAssertEqual(ReferenceIdentifier.parse("https://arxiv.org/abs/1706.03762v7"), .arxiv("1706.03762"))
        XCTAssertEqual(ReferenceIdentifier.parse("https://arxiv.org/pdf/1706.03762v7.pdf"), .arxiv("1706.03762"))
        XCTAssertEqual(ReferenceIdentifier.parse("hep-th/9901001v2"), .arxiv("hep-th/9901001"))
        XCTAssertEqual(ReferenceIdentifier.parse("arXiv:math.GT/0309136"), .arxiv("math.GT/0309136"))
        XCTAssertNil(ReferenceIdentifier.parse("1706.037"))
        XCTAssertNil(ReferenceIdentifier.parse("hep-th/990100"))
    }

    func testParseRecognisesIsbnWithValidChecksum() {
        XCTAssertEqual(ReferenceIdentifier.parse("9780262033848"), .isbn("9780262033848"))
        XCTAssertEqual(ReferenceIdentifier.parse("978-0-262-03384-8"), .isbn("9780262033848"))
        XCTAssertEqual(ReferenceIdentifier.parse("ISBN-13: 978-0-262-03384-8"), .isbn("9780262033848"))
        XCTAssertEqual(ReferenceIdentifier.parse("ISBN 0-262-03384-4"), .isbn("0262033844"))
        XCTAssertEqual(ReferenceIdentifier.parse("ISBN:080442957x"), .isbn("080442957X"))
        XCTAssertNil(ReferenceIdentifier.parse("9780262033847"))
        XCTAssertNil(ReferenceIdentifier.parse("0262033845"))
        XCTAssertNil(ReferenceIdentifier.parse("026203384"))
        XCTAssertNil(ReferenceIdentifier.parse(""))
        XCTAssertNil(ReferenceIdentifier.parse("attention is all you need"))
    }

    func testRequestTargetsTheResolverForEachIdentifier() {
        let doi = ReferenceIdentifier.doi("10.1145/3292500.3330701").request()
        XCTAssertEqual(doi.url, "https://doi.org/10.1145/3292500.3330701")
        XCTAssertEqual(doi.accept, "application/x-bibtex")
        let arxiv = ReferenceIdentifier.arxiv("1706.03762").request()
        XCTAssertEqual(arxiv.url, "https://doi.org/10.48550/arXiv.1706.03762")
        XCTAssertEqual(arxiv.accept, "application/x-bibtex")
        let isbn = ReferenceIdentifier.isbn("9780262033848").request()
        XCTAssertEqual(isbn.url, "https://openlibrary.org/api/books?bibkeys=ISBN:9780262033848&format=json&jscmd=data")
        XCTAssertEqual(isbn.accept, "application/json")
    }

    // MARK: - importedEntry

    func testDataCiteEntryIsReKeyedByAuthorYearTitle() {
        let entry = BibliographyImport.importedEntry(
            response: dataCiteResponse, for: .arxiv("1706.03762"), existingKeys: []
        )
        XCTAssertEqual(entry?.key, "vaswani2017attention")
        XCTAssertEqual(entry?.bibtex, #"""
        @misc{vaswani2017attention,
          doi = {10.48550/ARXIV.1706.03762},
          url = {https://arxiv.org/abs/1706.03762},
          author = {Vaswani, Ashish and Shazeer, Noam and Parmar, Niki and Uszkoreit, Jakob and Jones, Llion and Gomez, Aidan N. and Kaiser, Lukasz and Polosukhin, Illia},
          keywords = {Computation and Language (cs.CL), Machine Learning (cs.LG)},
          title = {Attention Is All You Need},
          publisher = {arXiv},
          year = {2017},
          copyright = {arXiv.org perpetual, non-exclusive license}
        }
        """#)
    }

    func testCrossrefOneLineEntryIsSplitDecodedAndReKeyed() {
        let entry = BibliographyImport.importedEntry(
            response: crossrefResponse, for: .doi("10.1145/3292500.3330701"), existingKeys: []
        )
        XCTAssertEqual(entry?.key, "akiba2019optuna")
        XCTAssertEqual(entry?.bibtex, #"""
        @inproceedings{akiba2019optuna,
          series = {KDD ’19},
          title = {Optuna: A Next-generation Hyperparameter Optimization Framework},
          url = {http://dx.doi.org/10.1145/3292500.3330701},
          doi = {10.1145/3292500.3330701},
          booktitle = {Proceedings of the 25th ACM SIGKDD International Conference on Knowledge Discovery \& Data Mining},
          publisher = {ACM},
          author = {Akiba, Takuya and Sano, Shotaro and Yanase, Toshihiko and Ohta, Takeru and Koyama, Masanori},
          year = {2019},
          month = July,
          pages = {2623–2631},
          collection = {KDD ’19}
        }
        """#)
    }

    func testOpenLibraryRecordBecomesBookEntry() {
        let entry = BibliographyImport.importedEntry(
            response: openLibraryResponse, for: .isbn("9780262033848"), existingKeys: []
        )
        XCTAssertEqual(entry?.key, "cormen2009introduction")
        XCTAssertEqual(entry?.bibtex, #"""
        @book{cormen2009introduction,
          title = {Introduction to Algorithms},
          author = {Thomas H. Cormen and Charles E. Leiserson and Ronald L. Rivest and Clifford Stein},
          publisher = {The MIT Press},
          year = {2009},
          isbn = {9780262033848}
        }
        """#)
    }

    func testOpenLibraryValuesAreEscapedAndMissingRecordIsNil() {
        let entry = BibliographyImport.importedEntry(
            response: #"{"ISBN:0262033844": {"title": "R&D 100% $5 #1 a_b", "publish_date": "March 2001"}}"#,
            for: .isbn("0262033844"), existingKeys: []
        )
        XCTAssertEqual(entry?.key, "2001rd")
        XCTAssertEqual(entry?.bibtex, ##"""
        @book{2001rd,
          title = {R\&D 100\% \$5 \#1 a\_b},
          year = {2001},
          isbn = {0262033844}
        }
        """##)
        XCTAssertNil(BibliographyImport.importedEntry(response: "{}", for: .isbn("9780262033848"), existingKeys: []))
        XCTAssertNil(BibliographyImport.importedEntry(response: "not json", for: .isbn("9780262033848"), existingKeys: []))
    }

    func testBibTeXFieldsDropEmptiesKeepQuotedCommasAndFoldDiacriticsInKey() {
        let response = #"@Article{X, author = {M{\"u}ller, Jörg and Doe, Jane}, title = {The Ölfeld & R\&D}, year = 2020, note = {}, abstract = "", journal = "J. A, B"}"#
        let entry = BibliographyImport.importedEntry(response: response, for: .doi("10.1000/x"), existingKeys: [])
        XCTAssertEqual(entry?.key, "muller2020olfeld")
        XCTAssertEqual(entry?.bibtex, #"""
        @article{muller2020olfeld,
          author = {M{\"u}ller, Jörg and Doe, Jane},
          title = {The Ölfeld \& R\&D},
          year = 2020,
          journal = "J. A, B"
        }
        """#)
    }

    func testHtmlEntitiesAreDecodedBeforeAmpersandsAreEscaped() {
        let response = "@misc{k, title = {a &lt;b&gt; &quot;c&quot; &#39;d&#39; &amp; e \\& f &amp;amp;}}"
        let entry = BibliographyImport.importedEntry(response: response, for: .doi("10.1000/x"), existingKeys: [])
        XCTAssertEqual(entry?.key, "b")
        XCTAssertEqual(entry?.bibtex, "@misc{b,\n  title = {a <b> \"c\" 'd' \\& e \\& f \\&amp;}\n}")
    }

    func testKeyFallsBackToRefAndUnparseableResponseIsNil() {
        let entry = BibliographyImport.importedEntry(
            response: "@misc{k, note = {only a note}}", for: .doi("10.1000/x"), existingKeys: []
        )
        XCTAssertEqual(entry?.key, "ref")
        XCTAssertEqual(entry?.bibtex, "@misc{ref,\n  note = {only a note}\n}")
        XCTAssertNil(BibliographyImport.importedEntry(
            response: "<html>DOI Not Found</html>", for: .doi("10.1000/x"), existingKeys: []
        ))
    }

    func testTakenKeysGetLetterThenNumberSuffixes() {
        let id = ReferenceIdentifier.arxiv("1706.03762")
        let first = BibliographyImport.importedEntry(response: dataCiteResponse, for: id, existingKeys: ["vaswani2017attention"])
        XCTAssertEqual(first?.key, "vaswani2017attentiona")
        XCTAssertEqual(first?.bibtex.hasPrefix("@misc{vaswani2017attentiona,\n"), true)
        let letters = Set("abcdefghijklmnopqrstuvwxyz".map { "vaswani2017attention\($0)" })
        let lettersTaken = letters.union(["vaswani2017attention"])
        XCTAssertEqual(
            BibliographyImport.importedEntry(response: dataCiteResponse, for: id, existingKeys: lettersTaken)?.key,
            "vaswani2017attention2"
        )
        XCTAssertEqual(
            BibliographyImport.importedEntry(response: dataCiteResponse, for: id, existingKeys: lettersTaken.union(["vaswani2017attention2"]))?.key,
            "vaswani2017attention3"
        )
    }

    // MARK: - Zotero and .bib appending

    func testZoteroEntriesKeepsEveryPickedKeyAndReturnsOnlyNewEntries() {
        let response = "@article{smith2020deep,\n  title = {Déjà {Nets}},\n  year = {2020}\n}\n\n@book{doe2019book,\n  title = {Book}\n}\n"
        let result = BibliographyImport.zoteroEntries(bibtex: response, existingKeys: ["smith2020deep"])
        XCTAssertEqual(result.keys, ["smith2020deep", "doe2019book"])
        XCTAssertEqual(result.newEntries, ["@book{doe2019book,\n  title = {Book}\n}"])
        let fresh = BibliographyImport.zoteroEntries(bibtex: response, existingKeys: [])
        XCTAssertEqual(fresh.newEntries, [
            "@article{smith2020deep,\n  title = {Déjà {Nets}},\n  year = {2020}\n}",
            "@book{doe2019book,\n  title = {Book}\n}",
        ])
        let empty = BibliographyImport.zoteroEntries(bibtex: "", existingKeys: [])
        XCTAssertEqual(empty.keys, [])
        XCTAssertEqual(empty.newEntries, [])
    }

    func testAppendingSeparatesEntriesByOneBlankLine() {
        XCTAssertEqual(BibliographyImport.appending(["@a{x,\n}"], to: ""), "@a{x,\n}\n")
        XCTAssertEqual(BibliographyImport.appending(["@a{x,\n}"], to: "@b{y,\n}"), "@b{y,\n}\n\n@a{x,\n}\n")
        XCTAssertEqual(BibliographyImport.appending(["@a{x,\n}"], to: "@b{y,\n}\n"), "@b{y,\n}\n\n@a{x,\n}\n")
        XCTAssertEqual(BibliographyImport.appending(["@a{x,\n}", "@c{z,\n}"], to: ""), "@a{x,\n}\n\n@c{z,\n}\n")
    }

    func testZoteroProbeAndPickURLs() {
        XCTAssertEqual(BibliographyImport.zoteroProbeURL, "http://127.0.0.1:23119/better-bibtex/cayw?probe=true")
        XCTAssertEqual(
            BibliographyImport.zoteroPickURL,
            "http://127.0.0.1:23119/better-bibtex/cayw?format=translate&translator=bibtex&minimize=true"
        )
    }

    // MARK: - citationInsertion

    /// The source after applying the edit `citationInsertion` returns.
    private func cite(
        _ source: String, _ caret: Int? = nil, _ keys: [String] = ["b"], packages: Set<String> = []
    ) -> String {
        let edit = BibliographyImport.citationInsertion(
            source: source, caretUTF16Offset: caret ?? source.utf16.count, keys: keys, packages: packages
        )
        return (source as NSString).replacingCharacters(in: edit.range, with: edit.text)
    }

    func testCitationInsideAnOpenCiteGroupNeverNests() {
        XCTAssertEqual(cite("\\cite{a}", 7), "\\cite{b}")
        XCTAssertEqual(cite("\\cite{a,}", 8), "\\cite{a,b}")
        XCTAssertEqual(cite("\\cite{a,}", 8, packages: ["biblatex"]), "\\cite{a,b}")
    }

    func testCitationInsideAGroupAddsTheCommasItNeeds() {
        XCTAssertEqual(cite("\\cite{a }", 8), "\\cite{a ,b}")
        XCTAssertEqual(cite("\\cite{a}", 6), "\\cite{b,a}")
        XCTAssertEqual(cite("\\citep[p.~5]{x, }", 16), "\\citep[p.~5]{x, b}")
        XCTAssertEqual(cite("\\cite{a,"), "\\cite{a,b")
        XCTAssertEqual(cite("\\cite{}", 6, ["x", "y"]), "\\cite{x,y}")
        XCTAssertEqual(cite("😀 \\cite{}", 9), "😀 \\cite{b}")
    }

    func testCitationOutsideAGroupPicksTheCommandFromLoadedPackages() {
        XCTAssertEqual(cite("See ", nil, ["a", "b"]), "See \\cite{a,b}")
        XCTAssertEqual(cite("See ", nil, ["a", "b"], packages: ["natbib"]), "See \\citep{a,b}")
        XCTAssertEqual(cite("See ", nil, ["a"], packages: ["natbib", "biblatex"]), "See \\autocite{a}")
        XCTAssertEqual(cite("\\cite{a} "), "\\cite{a} \\cite{b}")
        XCTAssertEqual(cite("See  now", 4), "See \\cite{b} now")
    }
}
