import DocumentSessionCore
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
          month = {July},
          pages = {2623–2631},
          collection = {KDD ’19}
        }
        """#)
    }

    func testImportedEntryBracesBareWordsBibTeXWouldReadAsUndefinedMacros() {
        let id = ReferenceIdentifier.doi("10.1/x1234")
        var entry = BibliographyImport.importedEntry(
            response: "@article{k, title = {T}, year = 2019, month = July, volume = 12a, pages = jan-feb}", for: id, existingKeys: []
        )
        XCTAssertEqual(entry?.bibtex, "@article{2019t,\n  title = {T},\n  year = 2019,\n  month = {July},\n  volume = {12a},\n  pages = {jan-feb}\n}")
        entry = BibliographyImport.importedEntry(
            response: "@article{k, title = {T}, year = 2019, month = JUL}", for: id, existingKeys: []
        )
        XCTAssertEqual(entry?.bibtex, "@article{2019t,\n  title = {T},\n  year = 2019,\n  month = JUL\n}")
    }

    func testParseDecodesThePercentEscapesOfADoiURLOnce() {
        let parsed = ReferenceIdentifier.parse("https://doi.org/10.1002/(SICI)49:8%3C693::AID-ASI4%3E3.0.CO;2-%23")
        XCTAssertEqual(parsed, .doi("10.1002/(SICI)49:8<693::AID-ASI4>3.0.CO;2-#"))
        XCTAssertEqual(parsed?.request().url, "https://doi.org/10.1002/%28SICI%2949%3A8%3C693%3A%3AAID-ASI4%3E3.0.CO%3B2-%23")
        XCTAssertEqual(ReferenceIdentifier.parse("doi.org/10.1000/caf%C3%A9"), .doi("10.1000/café"))
        // Not a URL, a broken escape or bytes that are not UTF-8: kept as typed.
        XCTAssertEqual(ReferenceIdentifier.parse("10.1000/a%3Cb"), .doi("10.1000/a%3Cb"))
        XCTAssertEqual(ReferenceIdentifier.parse("https://doi.org/10.1000/100%"), .doi("10.1000/100%"))
        XCTAssertEqual(ReferenceIdentifier.parse("https://doi.org/10.1000/a%FFb"), .doi("10.1000/a%FFb"))
    }

    func testImportedEntryEscapesPercentAndHashInTextFields() {
        let entry = BibliographyImport.importedEntry(
            response: "@article{x, title = {Reaching 99% with #1 and 5\\% more}, url = {https://x.org/a%20b#c}, year = {2020}}",
            for: .doi("10.1/x1234"), existingKeys: []
        )
        XCTAssertEqual(
            entry?.bibtex,
            "@article{2020reaching,\n  title = {Reaching 99\\% with \\#1 and 5\\% more},\n  url = {https://x.org/a%20b#c},\n  year = {2020}\n}"
        )
    }

    /// BibTeX counts `\\{` as a brace, so this title would swallow the rest of the .bib.
    func testImportedEntryDropsAFieldWithAnEscapedBrace() {
        let entry = BibliographyImport.importedEntry(
            response: "@article{x, title = {Using \\{ as an opener}, year = {2020}}", for: .doi("10.1/x1234"), existingKeys: []
        )
        XCTAssertEqual(entry?.bibtex, "@article{2020,\n  year = {2020}\n}")
    }

    func testCitationInsertionJoinsTheKeyGroupFromAnOptionalArgumentOrAfterAnyKey() {
        // The caret in an optional argument: the keys go to the end of the key group.
        XCTAssertEqual(inserted("\\cite[see|]{a}", ["b"]), "\\cite[see]{a,b}")
        // R17M-11: a comment between the command and its keys.
        XCTAssertEqual(inserted("\\cite[see]% note\n{a|}", ["b"]), "\\cite[see]% note\n{a,b}")
        XCTAssertEqual(inserted("\\citep[see][p.~5|]{a, c}", ["b", "c"], ["natbib"]), "\\citep[see][p.~5]{a, c,b}")
        XCTAssertEqual(inserted("\\cite[|]{}", ["b"]), "\\cite[]{b}")
        XCTAssertEqual(inserted("\\cite[for $\\{x_n\\}$ see|]{a}", ["b"]), "\\cite[for $\\{x_n\\}$ see]{a,b}")
        // Keys are not only ASCII, and a comment may sit between them.
        XCTAssertEqual(inserted("\\cite{müller2020|}", ["b"]), "\\cite{müller2020,b}")
        XCTAssertEqual(inserted("😀 \\cite{o'brien|, z}", ["b"]), "😀 \\cite{o'brien,b, z}")
        XCTAssertEqual(inserted("\\cite{a,% old\n  b|}", ["c"]), "\\cite{a,% old\n  b,c}")
        // Other groups, a closed cite and a new paragraph are not a cite group.
        XCTAssertEqual(inserted("\\textbf{x|}", ["b"]), "\\textbf{x\\cite{b}}")
        XCTAssertEqual(inserted("a [note|] b", ["b"]), "a [note\\cite{b}] b")
        XCTAssertEqual(inserted("\\cite{a} and|", ["b"]), "\\cite{a} and\\cite{b}")
        XCTAssertEqual(inserted("\\cite{a\n\nNew|", ["b"]), "\\cite{a\n\nNew\\cite{b}")
        XCTAssertEqual(inserted("\\[ x_{i|} \\]", ["b"]), "\\[ x_{i\\cite{b}} \\]")
    }

    func testCitationInsertionJoinsBiblatexCiteCommands() {
        for command in ["Cite", "Autocite", "fullcite", "footfullcite", "citetitle", "citeurl", "citedate", "footcitetext", "Smartcite"] {
            XCTAssertEqual(inserted("\\\(command){a|}", ["b"], ["biblatex"]), "\\\(command){a,b}", command)
        }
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

    func testKeyFoldsVietnameseLettersLikeTheRustTable() {
        let response = "@article{x, author = {Nguyễn, Văn Ánh}, title = {Ước lượng}, year = {2021}}"
        XCTAssertEqual(BibliographyImport.importedEntry(response: response, for: .doi("10.1234/x"), existingKeys: [])?.key, "nguyen2021uoc")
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

    // MARK: - Cases shared with the Rust suite

    func testParseAcceptsTheRustSuiteForms() {
        for input in ["  10.1145/3292500.3330701\n", "http://dx.doi.org/10.1145/3292500.3330701"] {
            XCTAssertEqual(ReferenceIdentifier.parse(input), .doi("10.1145/3292500.3330701"), input)
        }
        XCTAssertEqual(ReferenceIdentifier.parse("10.48550/arXiv.1706.03762"), .doi("10.48550/arXiv.1706.03762"))
        for input in ["1706.03762v5", "ARXIV:1706.03762v2", "http://arxiv.org/pdf/1706.03762"] {
            XCTAssertEqual(ReferenceIdentifier.parse(input), .arxiv("1706.03762"), input)
        }
        for input in ["978 0 262 03384 8", "ISBN 978-0-262-03384-8", "ISBN:9780262033848"] {
            XCTAssertEqual(ReferenceIdentifier.parse(input), .isbn("9780262033848"), input)
        }
        XCTAssertEqual(ReferenceIdentifier.parse("0-262-03384-4"), .isbn("0262033844"))
        XCTAssertEqual(ReferenceIdentifier.parse("ISBN-10: 0-262-03384-4"), .isbn("0262033844"))
        XCTAssertEqual(ReferenceIdentifier.parse("0-8044-2957-x"), .isbn("080442957X"))
        for input in ["   ", "10.12/short-registrant", "10.1145/", "978026203384", "arXiv:"] {
            XCTAssertNil(ReferenceIdentifier.parse(input), input)
        }
    }

    func testImportedEntryRustSuiteCases() {
        let doi = ReferenceIdentifier.doi("10.1/x1234")
        let entities = #"@Article{X, title={A &lt;b&gt; &quot;c&quot; &#39;d&#39; \&amp; e &amp;lt;}, note = {}, Volume = "" , year = 2020,}"#
        XCTAssertEqual(
            BibliographyImport.importedEntry(response: entities, for: doi, existingKeys: [])?.bibtex,
            "@article{2020b,\n  title = {A <b> \"c\" 'd' \\& e \\&lt;},\n  year = 2020\n}"
        )
        let book = BibliographyImport.importedEntry(
            response: #"{"ISBN:0262033844": {"title": "Tom & Jerry_100% $5 #1", "publish_date": "March 1999"}}"#,
            for: .isbn("0262033844"), existingKeys: []
        )
        XCTAssertEqual(book?.key, "1999tom")
        XCTAssertEqual(book?.bibtex, "@book{1999tom,\n  title = {Tom \\& Jerry\\_100\\% \\$5 \\#1},\n  year = {1999},\n  isbn = {0262033844}\n}")
        XCTAssertNil(BibliographyImport.importedEntry(response: "", for: .doi("10.1145/3292500.3330701"), existingKeys: []))
        let theory = #"@article{x, author = {M{\"u}ller, J. and Šimić, Ana}, title = {The {Theory} of Everything}, year = {2001}}"#
        XCTAssertEqual(BibliographyImport.importedEntry(response: theory, for: doi, existingKeys: [])?.key, "muller2001theory")
        let elan = "@article{x, author = {Šimić, Ana}, title = {On an Élan}, year = {1999}}"
        XCTAssertEqual(BibliographyImport.importedEntry(response: elan, for: doi, existingKeys: [])?.key, "simic1999elan")
        let taken: Set<String> = ["vaswani2017attention", "vaswani2017attentiona"]
        let next = BibliographyImport.importedEntry(response: dataCiteResponse, for: .arxiv("1706.03762"), existingKeys: taken)
        XCTAssertEqual(next?.key, "vaswani2017attentionb")
    }

    func testKeyForDOIMatchesTheDoiFieldIgnoringCase() {
        let bib = "@book{other, doi = {10.1/other}}\n@misc{vaswani,\n  doi = {10.48550/ARXIV.1706.03762},\n  title = {Attention}\n}\n"
        let id = ReferenceIdentifier.arxiv("1706.03762")
        XCTAssertEqual(id.doi, "10.48550/arXiv.1706.03762")
        XCTAssertEqual(BibliographyImport.keyForDOI(bib: bib, doi: id.doi ?? ""), "vaswani")
        XCTAssertNil(BibliographyImport.keyForDOI(bib: bib, doi: "10.1/missing"))
        XCTAssertEqual(ReferenceIdentifier.doi("10.1/X").doi, "10.1/X")
        XCTAssertNil(ReferenceIdentifier.isbn("9780262033848").doi)
    }

    func testZoteroAndAppendingRustSuiteCases() {
        let response = "@article{knuth1984,\n  title = {Literate Programming},\n  author = {Knuth, Donald E.},\n  year = {1984}\n}\n\n@book{lamport1994,\n  title = {{\\LaTeX}},\n  year = {1994}\n}\n"
        let pick = BibliographyImport.zoteroEntries(bibtex: response, existingKeys: ["knuth1984"])
        XCTAssertEqual(pick.keys, ["knuth1984", "lamport1994"])
        XCTAssertEqual(pick.newEntries, ["@book{lamport1994,\n  title = {{\\LaTeX}},\n  year = {1994}\n}"])
        let entries = ["@a{x,}", "@b{y,}"]
        XCTAssertEqual(BibliographyImport.appending(entries, to: ""), "@a{x,}\n\n@b{y,}\n")
        XCTAssertEqual(BibliographyImport.appending(entries, to: "@c{z,}"), "@c{z,}\n\n@a{x,}\n\n@b{y,}\n")
        XCTAssertEqual(BibliographyImport.appending(entries, to: "@c{z,}\n"), "@c{z,}\n\n@a{x,}\n\n@b{y,}\n")
    }

    /// The source after citing `keys` at the `|` marker (or the end).
    private func inserted(_ marked: String, _ keys: [String], _ packages: Set<String> = []) -> String {
        let caret = marked.range(of: "|").map { marked[..<$0.lowerBound].utf16.count } ?? marked.utf16.count
        return cite(marked.replacingOccurrences(of: "|", with: ""), caret, keys, packages: packages)
    }

    func testCitationInsertionSkipsKeysAlreadyInTheGroup() {
        XCTAssertEqual(inserted("\\cite{a,|}", ["a", "b"]), "\\cite{a,b}")
        XCTAssertEqual(inserted("\\cite{ a |, c}", ["c", "a"]), "\\cite{ a , c}")
        XCTAssertEqual(inserted("\\cite{x|}", ["b", "b"]), "\\cite{x,b}")
        XCTAssertEqual(inserted("See |.", ["b", "b"]), "See \\cite{b}.")
    }

    func testCitationInsertionRustSuiteCases() {
        XCTAssertEqual(inserted("See |.", ["a", "b"]), "See \\cite{a,b}.")
        XCTAssertEqual(inserted("See |.", ["a"], ["natbib"]), "See \\citep{a}.")
        XCTAssertEqual(inserted("See |.", ["a"], ["biblatex"]), "See \\autocite{a}.")
        XCTAssertEqual(inserted("\\ref{|}", ["a"]), "\\ref{\\cite{a}}")
        XCTAssertEqual(inserted("\\cite{|}", ["b"], ["biblatex"]), "\\cite{b}")
        XCTAssertEqual(inserted("\\cite{a, |}", ["b", "c"]), "\\cite{a, b,c}")
        XCTAssertEqual(inserted("\\cite{| , a}", ["b"]), "\\cite{b , a}")
        XCTAssertEqual(inserted("\\citep[p.~5]{a,|", ["b"]), "\\citep[p.~5]{a,b")
        XCTAssertEqual(inserted("\\cite{vas|}", ["vaswani2017attention"]), "\\cite{vas,vaswani2017attention}")
        XCTAssertEqual(inserted("\\cite{a,vas|}", ["vaswani2017attention"]), "\\cite{a,vas,vaswani2017attention}")
        XCTAssertEqual(inserted("\\textcite{a|}", ["b"]), "\\textcite{a,b}")
        XCTAssertEqual(inserted("é𝔸 \\cite{a,|}", ["b"]), "é𝔸 \\cite{a,b}")
        XCTAssertEqual(inserted("é𝔸 |", ["b"]), "é𝔸 \\cite{b}")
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
        XCTAssertEqual(cite("\\cite{a}", 7), "\\cite{a,b}")
        XCTAssertEqual(cite("\\cite{knu}", 9), "\\cite{knu,b}")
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

    /// R11M-28: a caret inside a key adds after that key, never splitting it.
    func testCitationWithTheCaretInsideAKeyGoesAfterThatKey() {
        XCTAssertEqual(cite("\\cite{smith}", 8, ["jones"]), "\\cite{smith,jones}")
        XCTAssertEqual(cite("\\cite{smith,doe}", 8, ["jones"]), "\\cite{smith,jones,doe}")
        XCTAssertEqual(cite("\\cite{smith}", 6, ["jones"]), "\\cite{jones,smith}")
        XCTAssertEqual(cite("\\cite{smith}", 11, ["jones"]), "\\cite{smith,jones}")
        XCTAssertEqual(cite("\\cite{smith,doe}", 12, ["jones"]), "\\cite{smith,jones,doe}")
    }

    func testCitationOutsideAGroupPicksTheCommandFromLoadedPackages() {
        XCTAssertEqual(cite("See ", nil, ["a", "b"]), "See \\cite{a,b}")
        XCTAssertEqual(cite("See ", nil, ["a", "b"], packages: ["natbib"]), "See \\citep{a,b}")
        XCTAssertEqual(cite("See ", nil, ["a"], packages: ["natbib", "biblatex"]), "See \\autocite{a}")
        XCTAssertEqual(cite("\\cite{a} "), "\\cite{a} \\cite{b}")
        XCTAssertEqual(cite("See  now", 4), "See \\cite{b} now")
    }

    // MARK: - Review fixes: requests, untrusted responses, line endings, wider parsing

    func testRequestPercentEncodesTheDoi() {
        let sici = "10.1002/(SICI)1097-4571(199806)49:8<693::AID-ASI4>3.0.CO;2-#"
        XCTAssertEqual(
            ReferenceIdentifier.doi(sici).request().url,
            "https://doi.org/10.1002/%28SICI%291097-4571%28199806%2949%3A8%3C693%3A%3AAID-ASI4%3E3.0.CO%3B2-%23"
        )
        XCTAssertEqual(ReferenceIdentifier.doi("10.1000/a?b[c]{d}é~_.-").request().url, "https://doi.org/10.1000/a%3Fb%5Bc%5D%7Bd%7D%C3%A9~_.-")
        XCTAssertEqual(ReferenceIdentifier.arxiv("hep-th/9901001").request().url, "https://doi.org/10.48550/arXiv.hep-th/9901001")
        XCTAssertEqual(BibliographyImport.maxResponseBytes, 2_000_000)
    }

    func testParseReadsPrefixesInAnyCaseAndURLsWithoutAScheme() {
        for input in [
            "DOI:10.1145/3292500.3330701",
            "Doi: 10.1145/3292500.3330701",
            "doi:   10.1145/3292500.3330701",
            "https://www.doi.org/10.1145/3292500.3330701",
            "doi.org/10.1145/3292500.3330701",
            "www.doi.org/10.1145/3292500.3330701",
            "dx.doi.org/10.1145/3292500.3330701",
            "HTTPS://DOI.ORG/10.1145/3292500.3330701",
        ] {
            XCTAssertEqual(ReferenceIdentifier.parse(input), .doi("10.1145/3292500.3330701"), input)
        }
        for input in [
            "arxiv.org/abs/1706.03762",
            "www.arxiv.org/abs/1706.03762v2",
            "https://www.arxiv.org/pdf/1706.03762.pdf",
            "http://www.arxiv.org/abs/1706.03762",
            "arxiv.org/pdf/1706.03762v1",
        ] {
            XCTAssertEqual(ReferenceIdentifier.parse(input), .arxiv("1706.03762"), input)
        }
        for input in [
            "doi: ",
            "doi.org/",
            "doi.org/1706.03762",
            "www.doi.org/10.1145/",
            "https://doi.org.evil.com/10.1145/3292500.3330701",
            "ftp://doi.org/10.1145/3292500.3330701",
            "doi:arXiv:1706.03762",
            "arxiv.org/abs/",
            "arxiv.org/list/1706.03762",
            "10.١٢٣٤/abc",
            "١٧٠٦.٠٣٧٦٢",
            "arXiv:１７０６.０３７６２",
        ] {
            XCTAssertNil(ReferenceIdentifier.parse(input), input)
        }
    }

    func testImportedEntryKeepsOnlyWellFormedFieldsOfAClosedEntry() {
        let id = ReferenceIdentifier.doi("10.1/x1234")
        let response = #"@misc{k, title = {T}, bad name = {x}, 9lives = {y}, ok_1:x-y = {z}, note = "a}b", year = 2020}"#
        XCTAssertEqual(
            BibliographyImport.importedEntry(response: response, for: id, existingKeys: [])?.bibtex,
            "@misc{2020t,\n  title = {T},\n  ok_1:x-y = {z},\n  year = 2020\n}"
        )
        for response in ["@misc{k, title = {T}", "@misc{k, title = {T},\n  note = {a}", "@mi$c{k, title = {T}}"] {
            XCTAssertNil(BibliographyImport.importedEntry(response: response, for: id, existingKeys: []), response)
        }
    }

    func testImportedEntryKeepsAmpersandsVerbatimInLinkFields() {
        let response = "@article{x, title = {R&amp;D}, url = {https://x.org/?a=1&amp;b=2}, doi = {10.1000/A&amp;B}, eprint = {x&amp;y}, file = {a&amp;b.pdf}, year = {2020}}"
        let entry = BibliographyImport.importedEntry(response: response, for: .doi("10.1000/a&b"), existingKeys: [])
        XCTAssertEqual(
            entry?.bibtex,
            "@article{2020rd,\n  title = {R\\&D},\n  url = {https://x.org/?a=1&b=2},\n  doi = {10.1000/A&B},\n  eprint = {x&y},\n  file = {a&b.pdf},\n  year = {2020}\n}"
        )
        XCTAssertEqual(BibliographyImport.keyForDOI(bib: entry?.bibtex ?? "", doi: "10.1000/a&b"), entry?.key)
    }

    func testKeyForDOIFoldsASCIICaseOnly() {
        XCTAssertNil(BibliographyImport.keyForDOI(bib: "@misc{k, doi = {10.1/É}}", doi: "10.1/é"))
        XCTAssertEqual(BibliographyImport.keyForDOI(bib: "@misc{k, doi = {10.1/ÉX}}", doi: "10.1/Éx"), "k")
    }

    func testOpenLibraryValuesEscapeBraces() {
        let response = #"{"ISBN:0262033844": {"title": "Sets {A} & {B}", "publish_date": "2001"}}"#
        let entry = BibliographyImport.importedEntry(response: response, for: .isbn("0262033844"), existingKeys: [])
        XCTAssertEqual(entry?.key, "2001sets")
        XCTAssertEqual(entry?.bibtex, "@book{2001sets,\n  title = {Sets \\{A\\} \\& \\{B\\}},\n  year = {2001},\n  isbn = {0262033844}\n}")
    }

    func testOpenLibrarySkipsBlankTitlesAndItemsWithoutAName() {
        let response = #"{"ISBN:0262033844": {"title": " \t ", "authors": [{"name": "Ann Lee"}, "junk", {"x": 1}, {"name": "Bo Chen"}], "publishers": [{"x": 1}, {"name": "MIT Press"}], "publish_date": "٢٠٠٩, reprinted 2010"}}"#
        let entry = BibliographyImport.importedEntry(response: response, for: .isbn("0262033844"), existingKeys: [])
        XCTAssertEqual(entry?.key, "lee2010")
        XCTAssertEqual(
            entry?.bibtex,
            "@book{lee2010,\n  author = {Ann Lee and Bo Chen},\n  publisher = {MIT Press},\n  year = {2010},\n  isbn = {0262033844}\n}"
        )
    }

    func testAppendingKeepsTheBibLineEnding() {
        XCTAssertEqual(BibliographyImport.appending(["@a{x,\n}"], to: "@b{y,\r\n}\r\n"), "@b{y,\r\n}\r\n\r\n@a{x,\r\n}\r\n")
        XCTAssertEqual(BibliographyImport.appending(["@a{x,\n}"], to: "@b{y,\r\n}"), "@b{y,\r\n}\r\n\r\n@a{x,\r\n}\r\n")
        XCTAssertEqual(
            BibliographyImport.appending(["@a{x,\r\n}", "@c{z,\n}"], to: "@b{y,\r\n}\r\n"),
            "@b{y,\r\n}\r\n\r\n@a{x,\r\n}\r\n\r\n@c{z,\r\n}\r\n"
        )
        XCTAssertEqual(BibliographyImport.appending(["@a{x,\r\n}"], to: "@b{y,\n}\n"), "@b{y,\n}\n\n@a{x,\n}\n")
    }

    func testImportTargetPrefersLinkedBibsByPathThenTheFirstDeclared() {
        let main = URL(fileURLWithPath: "/p/main.tex")
        let linked = [URL(fileURLWithPath: "/p/a/x.bib"), URL(fileURLWithPath: "/p/a.bib")]
        let declared = URL(fileURLWithPath: "/p/refs.bib")
        let first = BibliographyImport.importTarget(main: main, linked: linked, declared: declared)
        XCTAssertEqual(first.url.path, "/p/a.bib")
        XCTAssertTrue(first.declared)
        let missing = BibliographyImport.importTarget(main: main, linked: [], declared: declared)
        XCTAssertEqual(missing.url.path, "/p/refs.bib")
        XCTAssertTrue(missing.declared)
        let fallback = BibliographyImport.importTarget(main: main, linked: [], declared: nil)
        XCTAssertEqual(fallback.url.path, "/p/references.bib")
        XCTAssertFalse(fallback.declared)
    }
}

extension BibliographyImportTests {
    /// MAC-11: two imports into one shared .bib outside the project. Each
    /// writes against the bytes it read, so the one that read first and
    /// wrote second fails instead of dropping the other's entry, and a
    /// retry from the current bytes keeps both.
    func testAnImportWrittenAgainstOlderBytesNeverDropsAnotherImport() throws {
        let folder = FileManager.default.temporaryDirectory.appendingPathComponent("pitex-bib-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: folder) }
        let shared = folder.appendingPathComponent("library.bib")
        let original = "@misc{old, title={Old}}\n"
        try Data(original.utf8).write(to: shared)
        let store = FoundationAtomicDocumentStore()
        let first = BibliographyImport.appending(["@misc{first, title={First}}"], to: original)
        let second = BibliographyImport.appending(["@misc{second, title={Second}}"], to: original)

        XCTAssertEqual(store.save(text: first, to: shared, expectedBaselineHash: .hashing(original)), .saved(PersistedDocument(text: first)))
        guard case .staleBaseline = store.save(text: second, to: shared, expectedBaselineHash: .hashing(original)) else {
            return XCTFail("The second import must not replace the first")
        }
        let current = try XCTUnwrap(String(data: try RegularFile.read(shared), encoding: .utf8))
        XCTAssertEqual(current, first)
        let retried = BibliographyImport.appending(["@misc{second, title={Second}}"], to: current)
        XCTAssertEqual(store.save(text: retried, to: shared, expectedBaselineHash: .hashing(current)), .saved(PersistedDocument(text: retried)))
        let keys = LanguageIndex.bibliographyEntries(in: try String(contentsOf: shared, encoding: .utf8)).map(\.key)
        XCTAssertEqual(keys, ["old", "first", "second"])
    }

    func testImportedKeyAvoidsCaseInsensitiveCollisions() {
        let response = "@article{x, author = {Smith, Alice}, year = {2020}, title = {Deep Learning}}"
        let entry = BibliographyImport.importedEntry(response: response, for: .doi("10.1000/x"), existingKeys: ["Smith2020Deep"])
        XCTAssertEqual(entry?.key, "smith2020deepa")
    }

    func testZoteroSelectionDisambiguatesCollidingKeysAndDeduplicatesIdenticalEntries() {
        let colliding = "@book{key, title={A}}\n@book{key, title={B}}\n"
        let result = BibliographyImport.zoteroEntries(bibtex: colliding, existingKeys: [])
        XCTAssertEqual(result.keys, ["key", "keya"])
        XCTAssertEqual(result.newEntries.count, 2)
        XCTAssertTrue(result.newEntries[1].hasPrefix("@book{keya,"))

        let identical = "@book{key, title={A}}\n@book{key, title={A}}\n"
        let deduped = BibliographyImport.zoteroEntries(bibtex: identical, existingKeys: [])
        XCTAssertEqual(deduped.keys, ["key"])
        XCTAssertEqual(deduped.newEntries.count, 1)
    }

    func testAtomicSnapshotImportingReusesExistingDOIAndAssignsUniqueKey() {
        let response = "@article{x, author = {Smith, Alice}, year = {2020}, title = {Deep Learning}, doi = {10.1000/xyz}}"
        let existing = "@article{Smith2020Deep, author = {Smith, Alice}, year = {2020}, title = {Deep Learning}, doi = {10.1000/xyz}}\n"
        let reused = BibliographyImport.importing(response: response, for: .doi("10.1000/xyz"), into: existing)
        XCTAssertEqual(reused?.key, "Smith2020Deep")
        XCTAssertEqual(reused?.added, false)
        XCTAssertEqual(reused?.bib, existing)
    }

    /// R18M-04: the document reads every linked .bib, so a work in another one
    /// is cited instead of repeated, whether by DOI or by key.
    func testImportsMatchAndAvoidTheEntriesOfOtherLinkedBibs() throws {
        let refs = "@misc{old, title={Old}}\n"
        let second = "@article{Kim2020Deep, title={Deep Nets}, year={2020}, doi={https://doi.org/10.1234/ABC\\_d}}\n"
        let lookup = "@article{x, author={Kim, Ann}, title={Deep Nets}, year={2020}, doi={10.1234/abc_d}}"
        let known = try XCTUnwrap(BibliographyImport.importing(
            response: lookup, for: .doi("10.1234/abc_d"), into: refs, others: [second]))
        XCTAssertEqual(known.key, "Kim2020Deep")
        XCTAssertFalse(known.added)
        XCTAssertEqual(known.bib, refs)
        let sameKeyPick = "@article{kim2020deep, title={Deep Nets}, doi={10.1234/abc_d}}\n"
        let otherKeyPick = "@article{kimDeep, title={Deep Nets}, doi={10.1234/ABC_D}}\n"
        for pick in [sameKeyPick, otherKeyPick] {
            let merged = BibliographyImport.mergingZotero(bibtex: pick, into: refs, others: [second])
            XCTAssertEqual(merged.keys, ["Kim2020Deep"])
            XCTAssertEqual(merged.bib, refs)
        }

        // Another work whose key the other .bib uses gets its own key; an ISBN has no DOI to match.
        let another = try XCTUnwrap(BibliographyImport.importing(
            response: lookup.replacingOccurrences(of: "abc_d", with: "other"), for: .doi("10.1234/other"), into: refs, others: [second]))
        XCTAssertEqual(another.key, "kim2020deepa")
        XCTAssertTrue(another.added)
        XCTAssertFalse(another.bib.contains("Kim2020Deep"), "only the target's text is written")
        let book = #"{"ISBN:0262033844": {"title": "Deep Books", "authors": [{"name": "Ann Kim"}], "publish_date": "2020"}}"#
        XCTAssertEqual(BibliographyImport.importing(
            response: book, for: .isbn("0262033844"), into: refs, others: [second])?.key, "kim2020deepa")

        // Control: without the other .bib the plain key is free.
        XCTAssertEqual(BibliographyImport.importing(response: lookup, for: .doi("10.1234/abc_d"), into: refs)?.key, "kim2020deep")
    }

    /// R18M-04: a picked key that belongs to a work with another DOI must not
    /// cite that work.
    func testZoteroPickWithAnotherDOIGetsItsOwnKey() {
        let bib = "@article{kim2020, title={One}, doi={10.1234/one}}\n"
        let pick = "@article{kim2020, title={Two}, doi={10.1234/two}}\n"
        for (target, others) in [(bib, []), ("", [bib])] {
            let merged = BibliographyImport.mergingZotero(bibtex: pick + pick, into: target, others: others)
            XCTAssertEqual(merged.keys, ["kim2020a"], "the repeated pick is one work")
            XCTAssertEqual(merged.addedCount, 1)
            XCTAssertTrue(merged.bib.hasPrefix(target))
            XCTAssertTrue(merged.bib.contains("@article{kim2020a, title={Two}"))
            // Picked again, the work is found under the key it got.
            let again = BibliographyImport.mergingZotero(bibtex: pick, into: merged.bib, others: others)
            XCTAssertEqual(again.keys, ["kim2020a"])
            XCTAssertEqual(again.addedCount, 0)
        }

        // Control: without two DOIs to compare, the key is that work.
        for same in ["@article{kim2020, title={One}}\n", "@article{KIM2020, title={One}, doi={10.1234/ONE}}\n"] {
            let merged = BibliographyImport.mergingZotero(bibtex: same, into: bib)
            XCTAssertEqual(merged.keys, ["kim2020"])
            XCTAssertEqual(merged.bib, bib)
        }
    }

    func testZoteroPickRepeatingADisambiguatedEntryAddsItOnce() {
        let one = "@book{key, title={A}}\n", two = "@book{key, title={B}}\n"
        let merged = BibliographyImport.mergingZotero(bibtex: one + two + two, into: "")
        XCTAssertEqual(merged.keys, ["key", "keya"])
        XCTAssertEqual(merged.addedCount, 2)
    }

    /// R14M-40: `@string`, `@preamble`, and `@comment` blocks (with braces,
    /// parens, nested braces, or quoted delimiters) before the real entry are
    /// skipped until the first real entry is parsed.
    func testImportedEntrySkipsStringPreambleAndCommentBlocks() {
        let id = ReferenceIdentifier.doi("10.1000/test")
        let withString = """
        @string{jgr = "Journal of Geophysical Research"}
        @article{smith2020,
          author = {Alice Smith},
          title = {Ocean Dynamics},
          journal = jgr,
          year = {2020}
        }
        """
        let fromString = BibliographyImport.importedEntry(response: withString, for: id, existingKeys: [])
        XCTAssertEqual(fromString?.key, "smith2020ocean")
        XCTAssertEqual(fromString?.bibtex, """
        @article{smith2020ocean,
          author = {Alice Smith},
          title = {Ocean Dynamics},
          journal = {jgr},
          year = {2020}
        }
        """)

        let withCommentAndPreamble = """
        % Generated by resolver (support@example.org)
        @COMMENT{Exported from publisher with @article{fake, title={Fake}} and {nested}}
        @Preamble("\\newcommand{\\foo}{bar}" # " } still quoted")
        @String(j = "J. (Test) @book{fake2, title={Nope}}")
        @article(doe2021,
          author = {Jane Doe},
          title = {Deep Currents},
          year = {2021}
        )
        """
        let fromMulti = BibliographyImport.importedEntry(response: withCommentAndPreamble, for: id, existingKeys: [])
        XCTAssertEqual(fromMulti?.key, "doe2021deep")
        XCTAssertEqual(fromMulti?.bibtex, """
        @article{doe2021deep,
          author = {Jane Doe},
          title = {Deep Currents},
          year = {2021}
        }
        """)

        // Responses with only special blocks or unclosed special blocks return nil.
        XCTAssertNil(BibliographyImport.importedEntry(
            response: "@string{a = \"1\"}\n@comment{nothing else}", for: id, existingKeys: []
        ))
        XCTAssertNil(BibliographyImport.importedEntry(
            response: "@string{a = \"unclosed\n@article{x, title={T}}", for: id, existingKeys: []
        ))
    }

    /// R19M-54: convert paired HTML formatting tags, drop empty authors, keep lone `<b>` untouched.
    func testR19M54PairedHTMLTagsAndEmptyAuthors() throws {
        let response = " @article{2016, title={The\n <i>Gaia</i>\n mission}, DOI={10.1051/0004-6361/201629272}, "
            + "journal={Astronomy &amp; Astrophysics}, author={ and Prusti, T. and de Bruijne, J. H. J.}, year={2016}, month=Nov }\n"
        let id = try XCTUnwrap(ReferenceIdentifier.parse("10.1051/0004-6361/201629272"))
        let imported = try XCTUnwrap(BibliographyImport.importedEntry(response: response, for: id, existingKeys: []))
        XCTAssertEqual(imported.key, "prusti2016gaia")
        XCTAssertTrue(imported.bibtex.contains("\\textit{Gaia}"))
        XCTAssertFalse(imported.bibtex.contains("<i>"))
        XCTAssertTrue(imported.bibtex.contains("author = {Prusti, T. and de Bruijne, J. H. J.}"))
        // Lone `<b>` stays untouched.
        let lone = try XCTUnwrap(BibliographyImport.importedEntry(
            response: "@misc{k, title = {a &lt;b&gt; c}}", for: id, existingKeys: []
        ))
        XCTAssertTrue(lone.bibtex.contains("a <b> c"))
        // CSL-JSON fallback (e.g. RECOVERY group paper whose BibTeX omits title/author).
        let csl = #"{"type":"article-journal","title":"Dexamethasone in <i>COVID-19</i>","author":[{"literal":"RECOVERY Collaborative Group"}],"container-title":"NEJM","issued":{"date-parts":[[2021]]},"DOI":"10.1056/NEJMoa2021436"}"#
        let fromCSL = try XCTUnwrap(BibliographyImport.importedEntry(response: csl, for: id, existingKeys: []))
        XCTAssertTrue(fromCSL.bibtex.contains("title = {Dexamethasone in \\textit{COVID-19}}"))
        XCTAssertTrue(fromCSL.bibtex.contains("author = {{RECOVERY Collaborative Group}}"))
    }
}
