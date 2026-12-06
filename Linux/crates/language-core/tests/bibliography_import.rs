//! Port of `BibliographyImportTests` from `Packages/TexCore/Tests/TexCoreTests`
//! — identifier parsing, DOI/arXiv/ISBN responses to BibTeX, Better BibTeX
//! picks, and cite-command-aware insertion. Keep both suites aligned.

use language_core::*;
use std::collections::BTreeSet;

fn set(items: &[&str]) -> BTreeSet<String> {
    items.iter().map(|s| s.to_string()).collect()
}

fn keys(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| s.to_string()).collect()
}

fn doi(s: &str) -> Option<ReferenceIdentifier> {
    Some(ReferenceIdentifier::Doi(s.into()))
}

fn arxiv(s: &str) -> Option<ReferenceIdentifier> {
    Some(ReferenceIdentifier::Arxiv(s.into()))
}

fn isbn(s: &str) -> Option<ReferenceIdentifier> {
    Some(ReferenceIdentifier::Isbn(s.into()))
}

/// The source after applying `citation_insertion` at the end of `source`
/// or at the `|` marker.
fn inserted(marked: &str, picked: &[&str], packages: &[&str]) -> String {
    let caret_byte = marked.find('|').unwrap_or(marked.len());
    let source = marked.replacen('|', "", 1);
    let caret = source[..caret_byte].encode_utf16().count();
    let (range, text) =
        BibliographyImport::citation_insertion(&source, caret, &keys(picked), &set(packages));
    let units: Vec<u16> = source.encode_utf16().collect();
    let mut out = units[..range.start].to_vec();
    out.extend(text.encode_utf16());
    out.extend_from_slice(&units[range.end..]);
    String::from_utf16(&out).unwrap()
}

// Verbatim doi.org responses (application/x-bibtex).
const DATACITE: &str = "@misc{https://doi.org/10.48550/arxiv.1706.03762,\n  doi = {10.48550/ARXIV.1706.03762},\n  url = {https://arxiv.org/abs/1706.03762},\n  author = {Vaswani, Ashish and Shazeer, Noam and Parmar, Niki and Uszkoreit, Jakob and Jones, Llion and Gomez, Aidan N. and Kaiser, Lukasz and Polosukhin, Illia},\n  keywords = {Computation and Language (cs.CL), Machine Learning (cs.LG)},\n  title = {Attention Is All You Need},\n  publisher = {arXiv},\n  year = {2017},\n  copyright = {arXiv.org perpetual, non-exclusive license}\n}";
const CROSSREF: &str = " @inproceedings{Akiba_2019, series={KDD ’19}, title={Optuna: A Next-generation Hyperparameter Optimization Framework}, url={http://dx.doi.org/10.1145/3292500.3330701}, DOI={10.1145/3292500.3330701}, booktitle={Proceedings of the 25th ACM SIGKDD International Conference on Knowledge Discovery &amp; Data Mining}, publisher={ACM}, author={Akiba, Takuya and Sano, Shotaro and Yanase, Toshihiko and Ohta, Takeru and Koyama, Masanori}, year={2019}, month=July, pages={2623–2631}, collection={KDD ’19} }";
// Open Library `jscmd=data`, reduced to the keys the import reads.
const OPEN_LIBRARY: &str = r#"{"ISBN:9780262033848": {"title": "Introduction to Algorithms", "authors": [{"name": "Thomas H. Cormen"}, {"name": "Charles E. Leiserson"}, {"name": "Ronald L. Rivest"}, {"name": "Clifford Stein"}], "publishers": [{"name": "The MIT Press"}], "publish_date": "2009"}}"#;

// ---------------------------------------------------------------------------
// ReferenceIdentifier.parse

#[test]
fn parse_reads_dois_with_or_without_a_prefix_and_keeps_their_case() {
    for input in [
        "10.1145/3292500.3330701",
        "doi:10.1145/3292500.3330701",
        "https://doi.org/10.1145/3292500.3330701",
        "http://dx.doi.org/10.1145/3292500.3330701",
        "  10.1145/3292500.3330701\n",
    ] {
        assert_eq!(ReferenceIdentifier::parse(input), doi("10.1145/3292500.3330701"), "{input:?}");
    }
    assert_eq!(
        ReferenceIdentifier::parse("10.48550/arXiv.1706.03762"),
        doi("10.48550/arXiv.1706.03762")
    );
}

#[test]
fn parse_reads_arxiv_ids_and_drops_the_version() {
    for input in [
        "1706.03762",
        "1706.03762v5",
        "arXiv:1706.03762",
        "ARXIV:1706.03762v2",
        "https://arxiv.org/abs/1706.03762v7",
        "https://arxiv.org/pdf/1706.03762v7.pdf",
        "http://arxiv.org/pdf/1706.03762",
    ] {
        assert_eq!(ReferenceIdentifier::parse(input), arxiv("1706.03762"), "{input:?}");
    }
    assert_eq!(ReferenceIdentifier::parse("2401.12345"), arxiv("2401.12345"));
    assert_eq!(ReferenceIdentifier::parse("hep-th/9901001v2"), arxiv("hep-th/9901001"));
    assert_eq!(ReferenceIdentifier::parse("arXiv:math.GT/0309136"), arxiv("math.GT/0309136"));
}

#[test]
fn parse_reads_isbns_with_a_valid_checksum() {
    for input in [
        "9780262033848",
        "978-0-262-03384-8",
        "978 0 262 03384 8",
        "ISBN 978-0-262-03384-8",
        "ISBN-13: 978-0-262-03384-8",
        "ISBN:9780262033848",
    ] {
        assert_eq!(ReferenceIdentifier::parse(input), isbn("9780262033848"), "{input:?}");
    }
    assert_eq!(ReferenceIdentifier::parse("0-262-03384-4"), isbn("0262033844"));
    assert_eq!(ReferenceIdentifier::parse("ISBN-10: 0-262-03384-4"), isbn("0262033844"));
    assert_eq!(ReferenceIdentifier::parse("0-8044-2957-x"), isbn("080442957X"));
}

#[test]
fn parse_rejects_anything_else() {
    for input in [
        "",
        "   ",
        "attention is all you need",
        "doi:",
        "10.12/short-registrant",
        "10.1145/",
        "1706.037",
        "9780262033847",
        "0262033845",
        "978026203384",
        "arXiv:",
    ] {
        assert_eq!(ReferenceIdentifier::parse(input), None, "{input:?}");
    }
}

#[test]
fn request_asks_doi_org_for_bibtex_and_open_library_for_json() {
    assert_eq!(
        doi("10.1145/3292500.3330701").unwrap().request(),
        ("https://doi.org/10.1145/3292500.3330701".to_string(), "application/x-bibtex")
    );
    assert_eq!(
        arxiv("1706.03762").unwrap().request(),
        ("https://doi.org/10.48550/arXiv.1706.03762".to_string(), "application/x-bibtex")
    );
    assert_eq!(
        isbn("9780262033848").unwrap().request(),
        (
            "https://openlibrary.org/api/books?bibkeys=ISBN:9780262033848&format=json&jscmd=data".to_string(),
            "application/json"
        )
    );
}

// ---------------------------------------------------------------------------
// importedEntry

#[test]
fn imported_entry_rekeys_a_datacite_response() {
    let (key, bibtex) =
        BibliographyImport::imported_entry(DATACITE, &arxiv("1706.03762").unwrap(), &set(&[])).unwrap();
    assert_eq!(key, "vaswani2017attention");
    assert_eq!(
        bibtex,
        "@misc{vaswani2017attention,\n  doi = {10.48550/ARXIV.1706.03762},\n  url = {https://arxiv.org/abs/1706.03762},\n  author = {Vaswani, Ashish and Shazeer, Noam and Parmar, Niki and Uszkoreit, Jakob and Jones, Llion and Gomez, Aidan N. and Kaiser, Lukasz and Polosukhin, Illia},\n  keywords = {Computation and Language (cs.CL), Machine Learning (cs.LG)},\n  title = {Attention Is All You Need},\n  publisher = {arXiv},\n  year = {2017},\n  copyright = {arXiv.org perpetual, non-exclusive license}\n}"
    );
}

#[test]
fn imported_entry_splits_a_one_line_crossref_response_and_decodes_entities() {
    let (key, bibtex) = BibliographyImport::imported_entry(
        CROSSREF,
        &doi("10.1145/3292500.3330701").unwrap(),
        &set(&[]),
    )
    .unwrap();
    assert_eq!(key, "akiba2019optuna");
    assert_eq!(
        bibtex,
        "@inproceedings{akiba2019optuna,\n  series = {KDD ’19},\n  title = {Optuna: A Next-generation Hyperparameter Optimization Framework},\n  url = {http://dx.doi.org/10.1145/3292500.3330701},\n  doi = {10.1145/3292500.3330701},\n  booktitle = {Proceedings of the 25th ACM SIGKDD International Conference on Knowledge Discovery \\& Data Mining},\n  publisher = {ACM},\n  author = {Akiba, Takuya and Sano, Shotaro and Yanase, Toshihiko and Ohta, Takeru and Koyama, Masanori},\n  year = {2019},\n  month = July,\n  pages = {2623–2631},\n  collection = {KDD ’19}\n}"
    );
}

#[test]
fn imported_entry_decodes_every_entity_once_and_drops_empty_fields() {
    let response = r#"@Article{X, title={A &lt;b&gt; &quot;c&quot; &#39;d&#39; \&amp; e &amp;lt;}, note = {}, Volume = "" , year = 2020,}"#;
    let (_, bibtex) =
        BibliographyImport::imported_entry(response, &doi("10.1/x1234").unwrap(), &set(&[])).unwrap();
    assert_eq!(
        bibtex,
        "@article{2020b,\n  title = {A <b> \"c\" 'd' \\& e \\&lt;},\n  year = 2020\n}"
    );
}

#[test]
fn imported_entry_builds_a_book_from_open_library() {
    let (key, bibtex) = BibliographyImport::imported_entry(
        OPEN_LIBRARY,
        &isbn("9780262033848").unwrap(),
        &set(&[]),
    )
    .unwrap();
    assert_eq!(key, "cormen2009introduction");
    assert_eq!(
        bibtex,
        "@book{cormen2009introduction,\n  title = {Introduction to Algorithms},\n  author = {Thomas H. Cormen and Charles E. Leiserson and Ronald L. Rivest and Clifford Stein},\n  publisher = {The MIT Press},\n  year = {2009},\n  isbn = {9780262033848}\n}"
    );
}

#[test]
fn imported_entry_escapes_tex_specials_in_open_library_values() {
    let response = r#"{"ISBN:0262033844": {"title": "Tom & Jerry_100% $5 #1", "publish_date": "March 1999"}}"#;
    let (key, bibtex) =
        BibliographyImport::imported_entry(response, &isbn("0262033844").unwrap(), &set(&[])).unwrap();
    assert_eq!(key, "1999tom");
    assert_eq!(
        bibtex,
        "@book{1999tom,\n  title = {Tom \\& Jerry\\_100\\% \\$5 \\#1},\n  year = {1999},\n  isbn = {0262033844}\n}"
    );
}

#[test]
fn imported_entry_is_none_without_a_record() {
    let id = isbn("9780262033848").unwrap();
    assert_eq!(BibliographyImport::imported_entry("{}", &id, &set(&[])), None);
    assert_eq!(BibliographyImport::imported_entry("not json", &id, &set(&[])), None);
    let id = doi("10.1145/3292500.3330701").unwrap();
    assert_eq!(BibliographyImport::imported_entry("<html>Not found</html>", &id, &set(&[])), None);
    assert_eq!(BibliographyImport::imported_entry("", &id, &set(&[])), None);
}

#[test]
fn imported_key_folds_diacritics_and_skips_leading_stop_words() {
    let response = "@article{x, author = {M{\\\"u}ller, J. and Šimić, Ana}, title = {The {Theory} of Everything}, year = {2001}}";
    let (key, _) =
        BibliographyImport::imported_entry(response, &doi("10.1/x1234").unwrap(), &set(&[])).unwrap();
    assert_eq!(key, "muller2001theory");
    let response = "@article{x, author = {Šimić, Ana}, title = {On an Élan}, year = {1999}}";
    let (key, _) =
        BibliographyImport::imported_entry(response, &doi("10.1/x1234").unwrap(), &set(&[])).unwrap();
    assert_eq!(key, "simic1999elan");
    let response = "@article{x, author = {Nguyễn, Văn Ánh}, title = {Ước lượng}, year = {2021}}";
    let (key, _) =
        BibliographyImport::imported_entry(response, &doi("10.1/x1234").unwrap(), &set(&[])).unwrap();
    assert_eq!(key, "nguyen2021uoc");
    let response = "@misc{x, note = {nothing to name it by}}";
    let (key, _) =
        BibliographyImport::imported_entry(response, &doi("10.1/x1234").unwrap(), &set(&[])).unwrap();
    assert_eq!(key, "ref");
}

#[test]
fn imported_key_appends_letters_then_numbers_when_taken() {
    let id = arxiv("1706.03762").unwrap();
    let taken = set(&["vaswani2017attention", "vaswani2017attentiona"]);
    let (key, bibtex) = BibliographyImport::imported_entry(DATACITE, &id, &taken).unwrap();
    assert_eq!(key, "vaswani2017attentionb");
    assert!(bibtex.starts_with("@misc{vaswani2017attentionb,\n"));
    let mut taken = set(&["vaswani2017attention"]);
    taken.extend(('a'..='z').map(|c| format!("vaswani2017attention{c}")));
    let (key, _) = BibliographyImport::imported_entry(DATACITE, &id, &taken).unwrap();
    assert_eq!(key, "vaswani2017attention2");
}

// ---------------------------------------------------------------------------
// keyForDOI, zoteroEntries, appending

#[test]
fn key_for_doi_matches_the_doi_field_ignoring_case() {
    let bib = "@book{other, doi = {10.1/other}}\n@misc{vaswani,\n  doi = {10.48550/ARXIV.1706.03762},\n  title = {Attention}\n}\n";
    let id = arxiv("1706.03762").unwrap();
    assert_eq!(id.doi().as_deref(), Some("10.48550/arXiv.1706.03762"));
    assert_eq!(BibliographyImport::key_for_doi(bib, &id.doi().unwrap()), Some("vaswani".into()));
    assert_eq!(BibliographyImport::key_for_doi(bib, "10.1/missing"), None);
    assert_eq!(isbn("9780262033848").unwrap().doi(), None);
}

#[test]
fn zotero_entries_keeps_every_picked_key_and_only_new_entries() {
    let response = "@article{knuth1984,\n  title = {Literate Programming},\n  author = {Knuth, Donald E.},\n  year = {1984}\n}\n\n@book{lamport1994,\n  title = {{\\LaTeX}},\n  year = {1994}\n}\n";
    let (picked, new_entries) = BibliographyImport::zotero_entries(response, &set(&["knuth1984"]));
    assert_eq!(picked, keys(&["knuth1984", "lamport1994"]));
    assert_eq!(new_entries, keys(&["@book{lamport1994,\n  title = {{\\LaTeX}},\n  year = {1994}\n}"]));
    assert_eq!(BibliographyImport::zotero_entries("", &set(&[])), (vec![], vec![]));
}

#[test]
fn appending_separates_entries_by_one_blank_line() {
    let entries = keys(&["@a{x,}", "@b{y,}"]);
    assert_eq!(BibliographyImport::appending(&entries, ""), "@a{x,}\n\n@b{y,}\n");
    assert_eq!(BibliographyImport::appending(&entries, "@c{z,}"), "@c{z,}\n\n@a{x,}\n\n@b{y,}\n");
    assert_eq!(BibliographyImport::appending(&entries, "@c{z,}\n"), "@c{z,}\n\n@a{x,}\n\n@b{y,}\n");
}

// ---------------------------------------------------------------------------
// citationInsertion

#[test]
fn citation_insertion_outside_a_cite_group_uses_the_loaded_package_command() {
    assert_eq!(inserted("See |.", &["a", "b"], &[]), "See \\cite{a,b}.");
    assert_eq!(inserted("See |.", &["a"], &["natbib"]), "See \\citep{a}.");
    assert_eq!(inserted("See |.", &["a"], &["biblatex"]), "See \\autocite{a}.");
    assert_eq!(inserted("See |.", &["a"], &["natbib", "biblatex"]), "See \\autocite{a}.");
    assert_eq!(inserted("\\ref{|}", &["a"], &[]), "\\ref{\\cite{a}}");
}

#[test]
fn citation_insertion_inside_a_cite_group_never_nests_a_cite() {
    assert_eq!(inserted("\\cite{|}", &["b"], &["biblatex"]), "\\cite{b}");
    assert_eq!(inserted("\\cite{a,|}", &["b"], &[]), "\\cite{a,b}");
    assert_eq!(inserted("\\cite{a, |}", &["b", "c"], &[]), "\\cite{a, b,c}");
    assert_eq!(inserted("\\cite{a |}", &["b"], &[]), "\\cite{a ,b}");
    assert_eq!(inserted("\\cite{|a}", &["b"], &[]), "\\cite{b,a}");
    assert_eq!(inserted("\\cite{| , a}", &["b"], &[]), "\\cite{b , a}");
    assert_eq!(inserted("\\citep[p.~5]{a,|", &["b"], &[]), "\\citep[p.~5]{a,b");
}

#[test]
fn citation_insertion_never_deletes_typed_text() {
    assert_eq!(inserted("\\cite{knuth|}", &["lamport"], &[]), "\\cite{knuth,lamport}");
    assert_eq!(inserted("\\cite{vas|}", &["vaswani2017attention"], &[]), "\\cite{vas,vaswani2017attention}");
    assert_eq!(inserted("\\cite{a,vas|}", &["b"], &[]), "\\cite{a,vas,b}");
    assert_eq!(inserted("\\textcite{a|}", &["b"], &[]), "\\textcite{a,b}");
    assert_eq!(inserted("\\cite{ab|cd}", &["x"], &[]), "\\cite{ab,x,cd}");
}

#[test]
fn citation_insertion_skips_keys_already_in_the_group() {
    assert_eq!(inserted("\\cite{a,|}", &["a", "b"], &[]), "\\cite{a,b}");
    assert_eq!(inserted("\\cite{ a |, c}", &["c", "a"], &[]), "\\cite{ a , c}");
    assert_eq!(inserted("\\cite{x|}", &["b", "b"], &[]), "\\cite{x,b}");
    assert_eq!(inserted("See |.", &["b", "b"], &[]), "See \\cite{b}.");
}

#[test]
fn citation_insertion_counts_utf16_units() {
    assert_eq!(inserted("é𝔸 \\cite{a,|}", &["b"], &[]), "é𝔸 \\cite{a,b}");
    assert_eq!(inserted("é𝔸 |", &["b"], &[]), "é𝔸 \\cite{b}");
}

// ---------------------------------------------------------------------------
// Cases from the Swift suite (`BibliographyImportTests`)

#[test]
fn parse_swift_suite_forms() {
    assert_eq!(ReferenceIdentifier::parse("  doi:10.1145/3292500.3330701 \n"), doi("10.1145/3292500.3330701"));
    assert_eq!(ReferenceIdentifier::parse("http://dx.doi.org/10.1000/ABC-def"), doi("10.1000/ABC-def"));
    assert_eq!(ReferenceIdentifier::parse("ARXIV:2401.12345"), arxiv("2401.12345"));
    assert_eq!(ReferenceIdentifier::parse("ISBN 0-262-03384-4"), isbn("0262033844"));
    assert_eq!(ReferenceIdentifier::parse("ISBN:080442957x"), isbn("080442957X"));
    for input in ["10.123/abc", "10.1145/ 3292500", "hep-th/990100", "026203384"] {
        assert_eq!(ReferenceIdentifier::parse(input), None, "{input:?}");
    }
}

#[test]
fn imported_entry_swift_suite_cases() {
    let id = doi("10.1000/x").unwrap();
    let (key, bibtex) = BibliographyImport::imported_entry(
        r#"{"ISBN:0262033844": {"title": "R&D 100% $5 #1 a_b", "publish_date": "March 2001"}}"#,
        &isbn("0262033844").unwrap(),
        &set(&[]),
    )
    .unwrap();
    assert_eq!(key, "2001rd");
    assert_eq!(bibtex, "@book{2001rd,\n  title = {R\\&D 100\\% \\$5 \\#1 a\\_b},\n  year = {2001},\n  isbn = {0262033844}\n}");

    let response = r#"@Article{X, author = {M{\"u}ller, Jörg and Doe, Jane}, title = {The Ölfeld & R\&D}, year = 2020, note = {}, abstract = "", journal = "J. A, B"}"#;
    let (key, bibtex) = BibliographyImport::imported_entry(response, &id, &set(&[])).unwrap();
    assert_eq!(key, "muller2020olfeld");
    assert_eq!(
        bibtex,
        "@article{muller2020olfeld,\n  author = {M{\\\"u}ller, Jörg and Doe, Jane},\n  title = {The Ölfeld \\& R\\&D},\n  year = 2020,\n  journal = \"J. A, B\"\n}"
    );

    let response = "@misc{k, title = {a &lt;b&gt; &quot;c&quot; &#39;d&#39; &amp; e \\& f &amp;amp;}}";
    let (key, bibtex) = BibliographyImport::imported_entry(response, &id, &set(&[])).unwrap();
    assert_eq!(key, "b");
    assert_eq!(bibtex, "@misc{b,\n  title = {a <b> \"c\" 'd' \\& e \\& f \\&amp;}\n}");

    let (key, bibtex) =
        BibliographyImport::imported_entry("@misc{k, note = {only a note}}", &id, &set(&[])).unwrap();
    assert_eq!((key.as_str(), bibtex.as_str()), ("ref", "@misc{ref,\n  note = {only a note}\n}"));
    assert_eq!(BibliographyImport::imported_entry("<html>DOI Not Found</html>", &id, &set(&[])), None);

    let mut taken = set(&["vaswani2017attention", "vaswani2017attention2"]);
    taken.extend(('a'..='z').map(|c| format!("vaswani2017attention{c}")));
    let (key, _) = BibliographyImport::imported_entry(DATACITE, &arxiv("1706.03762").unwrap(), &taken).unwrap();
    assert_eq!(key, "vaswani2017attention3");
}

#[test]
fn zotero_and_appending_swift_suite_cases() {
    let response = "@article{smith2020deep,\n  title = {Déjà {Nets}},\n  year = {2020}\n}\n\n@book{doe2019book,\n  title = {Book}\n}\n";
    let (picked, new_entries) = BibliographyImport::zotero_entries(response, &set(&["smith2020deep"]));
    assert_eq!(picked, keys(&["smith2020deep", "doe2019book"]));
    assert_eq!(new_entries, keys(&["@book{doe2019book,\n  title = {Book}\n}"]));
    let (_, fresh) = BibliographyImport::zotero_entries(response, &set(&[]));
    assert_eq!(
        fresh,
        keys(&["@article{smith2020deep,\n  title = {Déjà {Nets}},\n  year = {2020}\n}", "@book{doe2019book,\n  title = {Book}\n}"])
    );
    assert_eq!(BibliographyImport::appending(&keys(&["@a{x,\n}"]), ""), "@a{x,\n}\n");
    assert_eq!(BibliographyImport::appending(&keys(&["@a{x,\n}"]), "@b{y,\n}"), "@b{y,\n}\n\n@a{x,\n}\n");
    assert_eq!(BibliographyImport::appending(&keys(&["@a{x,\n}"]), "@b{y,\n}\n"), "@b{y,\n}\n\n@a{x,\n}\n");
    assert_eq!(BibliographyImport::appending(&keys(&["@a{x,\n}", "@c{z,\n}"]), ""), "@a{x,\n}\n\n@c{z,\n}\n");
}

#[test]
fn zotero_probe_and_pick_urls() {
    assert_eq!(BibliographyImport::ZOTERO_PROBE_URL, "http://127.0.0.1:23119/better-bibtex/cayw?probe=true");
    assert_eq!(
        BibliographyImport::ZOTERO_PICK_URL,
        "http://127.0.0.1:23119/better-bibtex/cayw?format=translate&translator=bibtex&minimize=true"
    );
}
