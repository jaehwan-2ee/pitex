//! Original auxiliary implementation vs Biber as a test-only oracle. Every
//! control file is emitted by TeX; comparisons inspect BBL fields and ordering.
#[allow(dead_code)]
#[path = "../../../../PreviewEngine/src/shared/embedded_aux.rs"]
mod embedded_aux;
use pitex_native_tools::{
    preview_regression::{self, Session},
    TempDir,
};
use serde_json::json;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::{
    collections::{BTreeMap, BTreeSet},
    error::Error,
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};

fn entries(bbl: &str) -> Vec<(String, String)> {
    let entry = regex::Regex::new(r"\\entry\{([^}]+)\}").unwrap();
    let title = regex::Regex::new(r"(?s)\\field\{title\}\{(.*?)\}\s*\n").unwrap();
    let positions = entry
        .captures_iter(bbl)
        .map(|capture| (capture.get(0).unwrap().start(), capture[1].to_string()))
        .collect::<Vec<_>>();
    positions
        .iter()
        .enumerate()
        .map(|(index, (start, key))| {
            let end = positions
                .get(index + 1)
                .map(|(start, _)| *start)
                .unwrap_or(bbl.len());
            let value = title
                .captures(&bbl[*start..end])
                .map(|capture| capture[1].split_whitespace().collect::<Vec<_>>().join(" "))
                .unwrap_or_default();
            (key.clone(), value)
        })
        .collect()
}
/// Everything an entry says, in one order. Biber's hashes are its own, and the
/// preview leaves out what no style prints. In citation order Biber's sortinit
/// is the number of the citation.
fn facts(bbl: &str, sorted: bool) -> Vec<Vec<String>> {
    let hash = regex::Regex::new(r",?hash=[0-9a-f]+").unwrap();
    let ours = regex::Regex::new(
        r"^\\(?:keyw|range|strng|true\{nocite|field\{(?:sortinithash|sortkey|extraname))\b",
    )
    .unwrap();
    bbl.split("\\entry{")
        .skip(1)
        .map(|entry| {
            let mut facts = vec![String::new()];
            for line in entry.split("\\endentry").next().unwrap().lines() {
                let line = line.trim().trim_end_matches('%');
                if line.starts_with('\\') {
                    facts.push(String::new());
                }
                facts.last_mut().unwrap().push_str(&hash.replace(line, ""));
            }
            facts.retain(|fact| !ours.is_match(fact) && (sorted || !fact.starts_with("\\field{sortinit}")));
            facts.sort();
            facts
        })
        .collect()
}
/// Biber can add a default list for a custom reference context. Only the
/// contexts requested by biblatex in the BCF are required in the preview.
fn requested_lists(bcf: &str, oracle: &str, actual: &str) -> Result<String, Box<dyn Error>> {
    let section = regex::Regex::new(r"(?s)\\refsection\{(\d+)\}(.*?)\\endrefsection")?;
    let list = regex::Regex::new(r"(?s)\\datalist\[entry\]\{([^}]+)\}(.*?)\\enddatalist")?;
    let index = |bbl: &str| -> Result<(BTreeSet<String>, BTreeMap<(String, String), String>), Box<dyn Error>> {
        let mut sections = BTreeSet::new();
        let mut lists = BTreeMap::new();
        for block in section.captures_iter(bbl) {
            let number = block[1].to_string();
            if !sections.insert(number.clone()) {
                return Err(format!("Duplicate refsection {number}").into());
            }
            for item in list.captures_iter(&block[2]) {
                let id = (number.clone(), item[1].to_string());
                if lists.insert(id, item[2].to_string()).is_some() {
                    return Err(format!("Duplicate datalist {} in section {}", &item[1], &block[1]).into());
                }
            }
        }
        Ok((sections, lists))
    };
    let (_, oracle) = index(oracle)?;
    let (mut preview_sections, mut preview) = index(actual)?;
    let header = regex::Regex::new(r"<bcf:datalist\b[^>]*>")?;
    let attribute = regex::Regex::new(r#"(\w+)="([^"]*)""#)?;
    let mut expected = String::new();
    for tag in header.find_iter(bcf) {
        let attrs = attribute.captures_iter(tag.as_str())
            .map(|c| (c[1].to_string(), c[2].to_string()))
            .collect::<BTreeMap<_, _>>();
        if attrs.get("type").is_some_and(|kind| kind != "entry") {
            continue;
        }
        let section_id = attrs.get("section").ok_or("Missing BCF section")?.clone();
        let id = (
            section_id.clone(),
            attrs.get("name").ok_or("Missing BCF list name")?.clone(),
        );
        let reference = oracle.get(&id).ok_or_else(|| format!("Biber is missing list {id:?}"))?;
        let result = preview.remove(&id).ok_or_else(|| format!("Preview is missing list {id:?}"))?;
        preview_sections.remove(&section_id);
        if entries(reference) != entries(&result) {
            return Err(format!("Different entries in list {id:?}: expected {:?}, got {:?}", entries(reference), entries(&result)).into());
        }
        expected.push_str(reference);
    }
    if expected.is_empty() || !preview.is_empty() || !preview_sections.is_empty() {
        return Err(format!(
            "Expected a BCF bibliography and no extra preview sections/lists, got sections {:?} lists {:?}",
            preview_sections,
            preview.keys()
        )
        .into());
    }
    Ok(expected)
}

#[test]
fn requires_the_bcf_list_in_its_own_section() {
    let bcf = r#"<bcf:datalist section="1" type="entry" name="first"/>"#;
    let oracle = r"\refsection{1}\datalist[entry]{first}\entry{a}{book}{}\endentry\enddatalist\endrefsection";
    assert!(requested_lists(bcf, oracle, oracle).is_ok());
    for bad in [
        r"\refsection{1}\endrefsection".to_string(),
        oracle.replace("section{1}", "section{2}"),
        oracle.replace("{first}", "{second}"),
        format!("{oracle}\\refsection{{99}}\\endrefsection"),
        format!("{oracle}\\refsection{{1}}\\endrefsection"),
    ] {
        assert!(requested_lists(bcf, oracle, &bad).is_err(), "expected error for {bad}");
    }
    let multi_bcf = concat!(
        r#"<bcf:datalist section="1" type="entry" name="first"/>"#,
        r#"<bcf:datalist section="2" type="entry" name="second"/>"#,
    );
    let multi_bbl = concat!(
        r"\refsection{1}\datalist[entry]{first}\entry{a}{book}{}\endentry\enddatalist\endrefsection",
        r"\refsection{2}\datalist[entry]{second}\entry{b}{book}{}\endentry\enddatalist\endrefsection",
    );
    assert!(requested_lists(multi_bcf, multi_bbl, multi_bbl).is_ok());
    assert!(requested_lists(multi_bcf, multi_bbl, &format!("{multi_bbl}\\refsection{{0}}\\endrefsection")).is_err());
}
struct Case {
    name: &'static str,
    options: &'static str,
    preamble: &'static str,
    bib: &'static str,
    body: &'static str,
}
fn cases() -> Vec<Case> {
    let names = r"@book{z,title={EntryZ},author={Zebra, Zoe},year={2025},publisher={Press}}
@book{a,title={EntryA},author={Åberg, Anna},year={2025},publisher={Press}}
@book{ae,title={EntryAe},author={Äberg, Bea},year={2025},publisher={Press}}
@book{o,title={EntryO},author={Öberg, Cai},year={2025},publisher={Press}}
@book{e,title={EntryE},author={Éberg, Dan},year={2025},publisher={Press}}";
    let case_names = r"@book{lower,title={alpha},author={Doe, Jane},year={2025},publisher={Press}}
@book{upper,title={Alpha},author={Doe, Jane},year={2025},publisher={Press}}
@book{accent,title={Álpha},author={Doe, Jane},year={2025},publisher={Press}}";
    let regex_bib = r"@book{a,title={Prefix Alpha Alpha suffix},author={Doe, Jane},year={2025},publisher={Press}}";
    // Accents, brace groups, prefixes, "and others", lists of one to six names,
    // and names and lists that only uniquename and uniquelist tell apart.
    let tex_names = r"@article{a,title={EntryA},author={{\v S}ime Lee},year=2025}
@article{b,title={EntryB},author={{\c C}elik, Ahmet and {\O}ksendal, Bernt},year=2025}
@article{c,title={EntryC},author={{Abbott}, B.~P. and Paul Erd{\H o}s and Fran{\c c}ois Chollet},year=2025}
@article{d,title={EntryD},author={d'Inverno, Ray and al-Khalili, Jim and bell hooks and others},year=2025}
@article{e,title={EntryE},author={{\'A}lvarez, Jos{\'e} and John {Van Dyke}},year=2025}
@article{f,title={EntryF},author={\'Alvarez, Jos\'e and others},year=2025}
@article{g,title={EntryG},author={{World Health Organization} and {\'E}mile de la Vall{\'e}e Poussin},year=2025}
@article{h,title={EntryH},author={Smith, John},year=2025}
@article{i,title={EntryI},author={Smith, Jane},year=2025}
@article{j,title={EntryJ},author={Smith, Adam},year=2025}
@article{k,title={EntryK},author={Smith Jones, Adam},year=2024}
@article{l,title={EntryL},author={Kim, A. and Lee, B. and Park, C. and Choi, D.},year=2025}
@article{m,title={EntryM},author={Kim, A. and Lee, B. and Park, C. and Jung, E. and Han, F.},year=2025}
@article{n,title={EntryN},author={Kim, A. and Lee, B. and Seo, C. and Jung, E. and Han, F. and Oh, G.},year=2025}
@article{o,title={EntryO},author={Kim, A. and Lee, B. and Park, C. and Choi, D.},year=2025}
@article{p,title={EntryP},author={Kim, A.},year=2024}
@article{q,title={EntryQ},author={김, 철수 and Jean-Paul {de Gaulle}},year=2025}
@article{r,title={EntryR},author={von der Berg, Jr., Hans-Peter and J.-P. Serre},year=2025}
@misc{s,title={EntryS},year=2025}
@misc{t,title={EntryT},year=2025}
@misc{u,title={EntryU},author={Smith, John}}
@article{v,title={EntryV},author={Garc\'\i a, D.\ E. and Juan Mart\'\i nez},year=2025}
@article{w,title={EntryW},author={family=Smith, given=Jane},year=1998}";
    vec![
        Case {
            name: "tex-names",
            options: "",
            preamble: "",
            bib: tex_names,
            body: r"\nocite{*}\printbibliography",
        },
        Case {
            name: "unique-minimal",
            options: "useprefix=true,maxcitenames=2,uniquename=minfull,uniquelist=minyear",
            preamble: "",
            bib: tex_names,
            body: r"\nocite{*}\printbibliography",
        },
        Case {
            name: "alphabetic-labels",
            options: "labelalpha=true,sorting=anyt,singletitle=true,uniquename=init",
            preamble: "",
            bib: tex_names,
            body: r"\nocite{*}\printbibliography",
        },
        Case {
            name: "historic-and-seasonal-dates",
            options: "",
            preamble: "",
            bib: r"@book{a,title={Caesar},author={Díaz, Javier},date={-0044-03-15}}
@book{b,title={Spring},author={Hunt, A.},date={2020-21}}
@book{c,title={Clock},author={Ray, Jan},date={2021-02-03T09:15:06Z}}
@book{d,title={Earlier},author={Díaz, Javier},date={-0050-03-15}}",
            body: r"\nocite{*}\printbibliography",
        },
        Case {
            name: "dates-pages-options",
            options: "",
            preamble: "",
            bib: r"@article{a,title={EntryA},author={von Alpha, Ann},date={2025-05-03},pages={1-10},options={useprefix=true}}
@article{b,title={EntryB},author={Doe, Ann},date={2019/2020-05},pages={12, 15--20},options={skiplab}}
@article{c,title={EntryC},author={Doe, Ann},date={2019-01-02/2019-01-09},pages={{A-1}-{A-4}}}
@article{d,title={EntryD},author={Doe, Ann},year={2019},pages={100-},month=5}
@book{e,title={EntryE},author={Zebra, Zoe},editor={Berg, Bea},year={2025},options={useauthor=false}}
@book{f,title={EntryF},author={Kim, A. and Lee, B. and Park, C.},year={2025},pages={33},options={maxnames=1}}
@book{g,title={EntryG},author={Kim, A. and Lee, B.},year={2025},publisher={}}
@online{h,title={EntryH},author={Roe, Bob},date={2015/..},urldate={2021-07-08}}",
            body: r"\nocite{*}\printbibliography",
        },
        Case {
            name: "empty-replacement",
            options: "",
            preamble: r"\DeclareSourcemap{\maps[datatype=bibtex]{\map{\step[fieldsource=title,match=\regexp{\s*\[preprint\]},replace={}]\step[fieldsource=note,match=\regexp{.+},replace={}]}}}",
            bib: r"@book{a,title={EntryA [preprint]},author={Doe, Jane},year={2025},note={Dropped},publisher={Press}}",
            body: r"\nocite{*}\printbibliography",
        },
        Case {
            name: "lookarounds",
            options: "sorting=none",
            preamble: r"\DeclareSourcemap{\maps[datatype=bibtex,overwrite]{\map{\step[fieldsource=title,match=\regexp{(?&lt;=Prefix\s)\p{L}+(?=\s\p{L}+\ssuffix)},replace={Mapped}]}}}",
            bib: regex_bib,
            body: r"\nocite{*}\printbibliography",
        },
        Case {
            name: "backreference",
            options: "sorting=none",
            preamble: r"\DeclareSourcemap{\maps[datatype=bibtex,overwrite]{\map{\step[fieldsource=title,match=\regexp{(\p{L}+)\s+\1},replace=\regexp{$1}]}}}",
            bib: regex_bib,
            body: r"\nocite{*}\printbibliography",
        },
        Case {
            name: "named-capture",
            options: "sorting=none",
            preamble: r"\DeclareSourcemap{\maps[datatype=bibtex,overwrite]{\map{\step[fieldsource=title,match=\regexp{(?&lt;word&gt;\p{L}+)\s+\k&lt;word&gt;},replace=\regexp{$+{word}-Mapped}]}}}",
            bib: regex_bib,
            body: r"\nocite{*}\printbibliography",
        },
        Case {
            name: "negative-lookaround",
            options: "sorting=none",
            preamble: r"\DeclareSourcemap{\maps[datatype=bibtex,overwrite]{\map{\step[fieldsource=title,match=\regexp{(?&lt;!Bad\s)\p{L}+(?!\sBad)},replace={Mapped}]}}}",
            bib: regex_bib,
            body: r"\nocite{*}\printbibliography",
        },
        Case {
            name: "case-interpolation",
            options: "sorting=none",
            preamble: r"\DeclareSourcemap{\maps[datatype=bibtex,overwrite]{\map{\step[fieldsource=title,match=\regexp{(\p{L}+)},replace=\regexp{\U$1\E}]}}}",
            bib: regex_bib,
            body: r"\nocite{*}\printbibliography",
        },
        Case {
            name: "swedish-locale",
            options: "sorting=nty,sortlocale=sv_SE",
            preamble: "",
            bib: names,
            body: r"\nocite{*}\printbibliography",
        },
        Case {
            name: "english-locale",
            options: "sorting=nty,sortlocale=en_US",
            preamble: "",
            bib: names,
            body: r"\nocite{*}\printbibliography",
        },
        Case {
            name: "sortupper-true",
            options: "sortupper=true,sortcase=true",
            preamble: r"\DeclareSortingTemplate{controls}{\sort{\field{title}}}\ExecuteBibliographyOptions{sorting=controls}",
            bib: case_names,
            body: r"\nocite{*}\printbibliography",
        },
        Case {
            name: "sortupper-false",
            options: "sortupper=false,sortcase=true",
            preamble: r"\DeclareSortingTemplate{controls}{\sort{\field{title}}}\ExecuteBibliographyOptions{sorting=controls}",
            bib: case_names,
            body: r"\nocite{*}\printbibliography",
        },
        Case {
            name: "sortcase-false",
            options: "sortcase=false",
            preamble: r"\DeclareSortingTemplate{controls}{\sort{\field{title}}}\ExecuteBibliographyOptions{sorting=controls}",
            bib: case_names,
            body: r"\nocite{*}\printbibliography",
        },
        Case {
            name: "sort-group-locale",
            options: "sortlocale=en_US",
            preamble: r"\DeclareSortingTemplate{controls}{\sort[locale=sv_SE,direction=descending]{\field{author}}}\ExecuteBibliographyOptions{sorting=controls}",
            bib: names,
            body: r"\nocite{*}\printbibliography",
        },
        Case {
            name: "sort-template-locale",
            options: "sortlocale=en_US",
            preamble: r"\DeclareSortingTemplate[locale=sv_SE]{controls}{\sort{\field{author}}}\ExecuteBibliographyOptions{sorting=controls}",
            bib: names,
            body: r"\nocite{*}\printbibliography",
        },
        Case {
            name: "substring-padding",
            options: "",
            preamble: r"\DeclareSortingTemplate{controls}{\sort{\field[strwidth=2,strside=right,padwidth=4,padchar=0]{volume}}\sort{\field{title}}}\ExecuteBibliographyOptions{sorting=controls}",
            bib: r"@book{a,title={EntryA},volume={109},year={2025},publisher={Press}}@book{b,title={EntryB},volume={12},year={2025},publisher={Press}}@book{c,title={EntryC},volume={5},year={2025},publisher={Press}}",
            body: r"\nocite{*}\printbibliography",
        },
        Case {
            name: "sort-final",
            options: "",
            preamble: r"\DeclareSortingTemplate{controls}{\sort[final]{\field{sortkey}}\sort{\field{title}}}\ExecuteBibliographyOptions{sorting=controls}",
            bib: r"@book{a,title={EntryZ},sortkey={same},year={2025},publisher={Press}}@book{b,title={EntryA},sortkey={same},year={2025},publisher={Press}}",
            body: r"\nocite{*}\printbibliography",
        },
        Case {
            name: "given-first-name-template",
            options: "",
            preamble: r"\DeclareSortingNamekeyTemplate[givenfirst]{\keypart{\namepart{given}}\keypart{\namepart{family}}}",
            bib: r"@book{a,title={EntryA},author={Alpha, Zoe},year={2025},publisher={Press}}@book{b,title={EntryB},author={Zulu, Anna},year={2025},publisher={Press}}",
            body: r"\newrefcontext[sortingnamekeytemplatename=givenfirst]\nocite{*}\printbibliography",
        },
        Case {
            name: "explicit-backreference",
            options: "sorting=none",
            preamble: r"\DeclareSourcemap{\maps[datatype=bibtex,overwrite]{\map{\step[fieldsource=title,match=\regexp{(\p{L}+)\s+\g{1}},replace=\regexp{${1}-Mapped}]}}}",
            bib: regex_bib,
            body: r"\nocite{*}\printbibliography",
        },
        Case {
            name: "sort-group-case",
            options: "sortcase=true,sortupper=true",
            preamble: r"\DeclareSortingTemplate{controls}{\sort[sortupper=false]{\field{title}}}\ExecuteBibliographyOptions{sorting=controls}",
            bib: case_names,
            body: r"\nocite{*}\printbibliography",
        },
        Case {
            name: "useprefix",
            options: "useprefix=true",
            preamble: r"\DeclareSortingTemplate{controls}{\sort{\field{author}}}\ExecuteBibliographyOptions{sorting=controls}",
            bib: r"@book{a,title={EntryA},author={van Gogh, Vincent},year={2025},publisher={Press}}@book{b,title={EntryB},author={Zulu, Anna},year={2025},publisher={Press}}",
            body: r"\nocite{*}\printbibliography",
        },
        Case {
            name: "semantic-citeorder",
            options: "",
            preamble: r"\DeclareSortingTemplate{controls}{\sort{\citeorder}\sort{\field{title}}}\ExecuteBibliographyOptions{sorting=controls}",
            bib: r"@book{a,title={EntryA},year={2025},publisher={Press}}@book{b,title={EntryB},year={2025},publisher={Press}}",
            body: r"\nocite{b,a}\printbibliography",
        },
        Case {
            name: "internal-citeorder",
            options: "",
            preamble: r"\DeclareSortingTemplate{controls}{\sort{\citeorder}\sort{\intciteorder}\sort{\field{title}}}\ExecuteBibliographyOptions{sorting=controls}",
            bib: r"@book{a,title={EntryA},year={2025},publisher={Press}}@book{b,title={EntryB},year={2025},publisher={Press}}",
            body: r"\nocite{b,a}\printbibliography",
        },
        Case {
            name: "unicode-captures",
            options: "sorting=none",
            preamble: r"\DeclareSourcemap{\maps[datatype=bibtex,overwrite]{\map{\step[fieldsource=title,match=\regexp{(\p{L}+)\s+\1},replace=\regexp{\l$1\E-Mapped}]}}}",
            bib: r"@book{a,title={Prefix Ångström Ångström suffix},author={Doe, Jane},year={2025},publisher={Press}}",
            body: r"\nocite{*}\printbibliography",
        },
        Case {
            name: "unicode-mark-captures",
            options: "sorting=none",
            preamble: r"\DeclareSourcemap{\maps[datatype=bibtex,overwrite]{\map{\step[fieldsource=title,match=\regexp{([\p{L}\p{M}]+)\s+\1},replace=\regexp{\l$1\E-Mapped}]}}}",
            bib: r"@book{a,title={Prefix Ångström Ångström suffix},author={Doe, Jane},year={2025},publisher={Press}}",
            body: r"\nocite{*}\printbibliography",
        },
        Case {
            name: "sortgiveninits",
            options: "sortgiveninits=true",
            preamble: r"\DeclareSortingTemplate{controls}{\sort{\field{author}}\sort{\field{title}}}\ExecuteBibliographyOptions{sorting=controls}",
            bib: r"@book{a,title={EntryA},author={Doe, John},year={2025},publisher={Press}}@book{b,title={EntryB},author={Doe, Jane},year={2025},publisher={Press}}",
            body: r"\nocite{*}\printbibliography",
        },
        Case {
            name: "maxsortnames",
            options: "maxsortnames=1,minsortnames=1,uniquelist=false",
            preamble: r"\DeclareSortingTemplate{controls}{\sort{\field{author}}\sort{\field{title}}}\ExecuteBibliographyOptions{sorting=controls}",
            bib: r"@book{a,title={EntryA},author={Doe, Jane and Zebra, Zed},year={2025},publisher={Press}}@book{b,title={EntryB},author={Doe, Jane and Alpha, Ann},year={2025},publisher={Press}}",
            body: r"\nocite{*}\printbibliography",
        },
        Case {
            name: "multi-refsection",
            options: "sorting=nyt",
            preamble: "",
            bib: r"@book{a,title={EntryA},author={Alpha, Ann},year={2025},publisher={Press}}
@book{b,title={EntryB},author={Beta, Bob},year={2024},publisher={Press}}
@book{c,title={EntryC},author={Gamma, Gus},year={2025},publisher={Press}}
@book{d,title={EntryD},author={Delta, Dan},year={2023},publisher={Press}}",
            body: r"\begin{refsection}\cite{a,b}\printbibliography\end{refsection}\begin{refsection}\cite{c,d}\printbibliography\end{refsection}",
        },
        Case {
            name: "extended-names",
            options: "labelalpha=true,sorting=anyt,useprefix=false,uniquename=full",
            preamble: "",
            bib: r"@article{ext_init,title={EntryInit},author={family=Smith, given=Jean-Luc, given-i={JL}, family-i={Sm}},date={2025}}
@article{ext_init_hyph,title={EntryHyph},author={family=Smith, given=Jean-Luc, given-i={J-L}, prefix=van der, prefix-i={vd}, suffix=Jr., suffix-i={J}},date={2025}}
@article{ext_prefix_true,title={EntryPrefTrue},author={family=Beethoven, given=Ludwig, prefix=van, useprefix=true},date={2025}}
@article{ext_prefix_false,title={EntryPrefFalse},author={family=Beethoven, given=Ludwig, prefix=van, useprefix=false},date={2025}}
@article{ext_opt_override,title={EntryOptOverride},author={family=Beethoven, given=Ludwig, prefix=van, useprefix=false},date={2025},options={useprefix=true}}
@article{ext_mixed,title={EntryMixed},author={family=Beethoven, given=Ludwig, prefix=van, useprefix=true and family=Alpha, given=Ann, prefix=de la, useprefix=false},date={2025}}
@article{ext_trailing,title={EntryTrailing},author={family=Smith, given=Jane,},date={2025}}",
            body: r"\nocite{*}\printbibliography",
        },
        Case {
            name: "edtf-dates-and-crossref",
            options: "labelalpha=true,sorting=ynt,uniquename=false",
            preamble: "",
            bib: r"@article{edtf_pct,title={EntryPct},author={Alpha, Ann},date={2025%}}
@article{edtf_unc,title={EntryUnc},author={Beta, Bob},date={2024?}}
@article{edtf_cir,title={EntryCir},author={Gamma, Gus},date={2023~}}
@article{edtf_sea,title={EntrySea},author={Delta, Dan},date={2022-21?}}
@article{edtf_bce_unc,title={EntryBceUnc},author={Cicero, Marcus},date={-0044?}}
@article{edtf_y_pos,title={EntryYPos},author={Future, Eve},date={Y12000}}
@article{edtf_y_neg,title={EntryYNeg},author={Past, Adam},date={Y-12000}}
@article{edtf_unk_end,title={EntryUnkEnd},author={Open, Frank},date={2021/}}
@article{edtf_unk_start,title={EntryUnkStart},author={Start, Grace},date={/2021}}
@article{edtf_open_range,title={EntryOpenRange},author={Range, Heidi},date={2018-21?/2020-24~},origdate={2010%/2011?}}
@proceedings{pproc,title={ProcParent},editor={Ed, Ed},date={2019-06-15/2019-06-20},eventdate={2019-06-10/2019-06-12}}
@inproceedings{cproc_own,title={ChildOwn},author={Child, Ivan},crossref={pproc},date={2025}}
@inproceedings{cproc_inh,title={ChildInh},author={Child, Jane},crossref={pproc}}",
            body: r"\nocite{*}\printbibliography",
        },
    ]
}
fn typeset(root: &Path) -> Result<(), Box<dyn Error>> {
    let latex = preview_regression::output_timeout(
        Command::new("xelatex")
            .args(["-interaction=nonstopmode", "-halt-on-error", "main.tex"])
            .current_dir(root),
        Duration::from_secs(30),
    )?;
    if !latex.status.success() {
        return Err(format!(
            "TeX oracle failed: {}",
            String::from_utf8_lossy(&latex.stdout)
        )
        .into());
    }
    Ok(())
}

fn oracle(
    root: &Path,
    source: &str,
    bib: &str,
) -> Result<(String, String, String), Box<dyn Error>> {
    fs::create_dir_all(root)?;
    fs::write(root.join("main.tex"), source)?;
    fs::write(root.join("refs.bib"), bib)?;
    typeset(root)?;
    let bcf = fs::read_to_string(root.join("main.bcf"))?;
    let aux = fs::read_to_string(root.join("main.aux"))?;
    let biber = preview_regression::output_timeout(
        Command::new("biber").arg("main").current_dir(root),
        Duration::from_secs(30),
    )?;
    if !biber.status.success() {
        return Err(format!(
            "Biber oracle failed: {}",
            format!(
                "{}\n{}",
                String::from_utf8_lossy(&biber.stdout),
                bcf.lines()
                    .filter(|line| line.contains("map_"))
                    .collect::<Vec<_>>()
                    .join("\n")
            )
        )
        .into());
    }
    Ok((bcf, aux, fs::read_to_string(root.join("main.bbl"))?))
}
fn run() -> Result<(), Box<dyn Error>> {
    preview_regression::watch_interrupt();
    let temp = TempDir::new("pitex-bibliography-controls-")?;
    let root = fs::canonicalize(temp.path())?;
    let package =
        preview_regression::output(Command::new("kpsewhich").arg("biblatex.sty"), None, true)?;
    let package = fs::read_to_string(String::from_utf8(package.stdout)?.trim())?;
    let bin = std::env::var_os("PITEX_BIN").map(PathBuf::from);
    let traps = root.join("traps");
    fs::create_dir(&traps)?;
    let sentinel = root.join("external-generator-executed");
    #[cfg(unix)]
    for command in [
        "biber",
        "bibtex",
        "pygmentize",
        "latexminted",
        "xelatex",
        "pdflatex",
        "gs",
    ] {
        let path = traps.join(command);
        fs::write(
            &path,
            format!("#!/bin/sh\n: > '{}'\nexit 99\n", sentinel.display()),
        )?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o755))?;
    }
    for case in cases() {
        if std::env::var("PITEX_BIB_CONTROL_CASE")
            .ok()
            .is_some_and(|filter| !case.name.contains(&filter))
        {
            continue;
        }
        let source=format!("\\documentclass{{article}}\n\\usepackage[backend=biber,style=authoryear,{}]{{biblatex}}\n{}\n\\addbibresource{{refs.bib}}\n\\begin{{document}}ControlMarkerOriginal.\n{}\n\\end{{document}}",case.options,case.preamble,case.body);
        let project = root.join(case.name);
        fs::create_dir(&project)?;
        let main = project.join("main.tex");
        let bibfile = project.join("refs.bib");
        fs::write(&main, &source)?;
        fs::write(&bibfile, case.bib)?;
        let out = project.join("preview");
        fs::create_dir(&out)?;
        let mut session = if let Some(bin) = &bin {
            Some(Session::spawn(
                Command::new(bin.join("pitex-preview"))
                    .args(["--root"])
                    .arg(&project)
                    .args(["--main", "main.tex", "--out"])
                    .arg(&out)
                    .arg("--cache")
                    .arg(root.join("cache"))
                    .env(
                        "PATH",
                        format!(
                            "{}:{}",
                            traps.display(),
                            std::env::var("PATH").unwrap_or_default()
                        ),
                    )
                    .stderr(Stdio::null()),
                &out,
            )?)
        } else {
            None
        };
        for generation in [1, 2] {
            let marker = format!("ControlMarker{generation}");
            let edited = source.replace("ControlMarkerOriginal", &marker);
            let bib = if generation == 1 {
                case.bib.to_string()
            } else {
                case.bib
                    .replace("Alpha", "Omega")
                    .replace("Åberg", "Aardvark")
                    .replace("Ångström", "Öström")
                    .replace("2025", "2026")
            };
            let reference = root.join("oracle").join(case.name).join(generation.to_string());
            let (bcf, aux, expected) = oracle(&reference, &edited, &bib)?;
            let files = BTreeMap::from([
                ("main.tex", edited.clone()),
                ("refs.bib", bib.clone()),
                ("main.bcf", bcf.clone()),
                ("main.aux", aux),
                ("biblatex.sty", package.clone()),
            ]);
            let prepared =
                embedded_aux::prepare_from_controls("main.tex", |path| files.get(path).cloned());
            let bbl = prepared
                .files
                .get("main.bbl")
                .ok_or("embedded BBL missing")?;
            let actual_entries = entries(bbl);
            let expected = requested_lists(&bcf, &expected, bbl)
                .map_err(|error| format!("{} generation {generation}: {error}", case.name))?;
            let expected_entries = entries(&expected);
            if actual_entries != expected_entries {
                return Err(format!("{} generation {generation}: BBL mismatch\nexpected={expected_entries:?}\nactual={actual_entries:?}\nwarnings={:?}\nBCF tail={}\nactual BBL={bbl}",case.name,prepared.warnings,bcf.chars().rev().take(3500).collect::<String>().chars().rev().collect::<String>()).into());
            }
            let sorted = !case.options.contains("sorting=none") && !case.name.ends_with("citeorder");
            for (((key, _), expected), actual) in
                expected_entries.iter().zip(&facts(&expected, sorted)).zip(&facts(bbl, sorted))
            {
                if expected != actual {
                    let only = |these: &[String], those: &[String]| {
                        these.iter().filter(|fact| !those.contains(fact)).cloned().collect::<Vec<_>>().join("\n  ")
                    };
                    return Err(format!(
                        "{} generation {generation}: entry {} differs\nonly Biber:\n  {}\nonly the preview:\n  {}",
                        case.name, key, only(expected, actual), only(actual, expected)
                    )
                    .into());
                }
            }
            if !prepared.warnings.is_empty() {
                return Err(format!("{} warnings: {:?}", case.name, prepared.warnings).into());
            }
            if let Some(session) = &mut session {
                session.send(&json!({"op":"update","generation":generation,"files":[{"path":main,"text":edited},{"path":bibfile,"text":bib}],"closed":[]}))?;
                let event = session.wait_published(generation, Duration::from_secs(60))?;
                if event["errors"] != 0 {
                    return Err(format!("{} preview failed: {event}", case.name).into());
                }
                let pdf = event["pdf"].as_str().ok_or("PDF missing")?;
                let text = preview_regression::output(
                    Command::new("pdftotext").args([pdf, "-"]),
                    None,
                    true,
                )?;
                let text = String::from_utf8(text.stdout)?;
                if expected.contains(r"\field{dateera}") {
                    typeset(&reference)?;
                    let stock = preview_regression::output(
                        Command::new("pdftotext").arg(reference.join("main.pdf")).arg("-"),
                        None,
                        true,
                    )?;
                    let stock = String::from_utf8(stock.stdout)?;
                    if !stock.split_whitespace().eq(text.split_whitespace()) {
                        return Err(format!("{} rendered dates differ\nBiber: {stock}\nPreview: {text}", case.name).into());
                    }
                }
                if !text.contains(&marker) {
                    return Err(format!("{} unsaved marker missing: {text}", case.name).into());
                }
                let mut offset = 0;
                for (_, title) in &expected_entries {
                    let remaining = &text[offset..];
                    let Some(index) = remaining.find(title) else {
                        return Err(format!("{} embedded rendered bibliography order/title mismatch: title={title:?}, text={text}",case.name).into());
                    };
                    offset += index + title.len();
                }
                if event["warnings"]
                    .as_str()
                    .unwrap_or("")
                    .contains("Unsupported bibliography")
                {
                    return Err(format!("unexpected protocol warning: {event}").into());
                }
            }
            if sentinel.exists() {
                return Err("production preview executed a trapped external generator".into());
            }
            if fs::read_to_string(&main)? != source
                || fs::read_to_string(&bibfile)? != case.bib
                || project.join("main.bbl").exists()
                || project.join("main.bcf").exists()
            {
                return Err("preview modified project inputs or leaked auxiliary files".into());
            }
        }
        println!(
            "PASS: {}, emitted BCF and BBL fields/order match Biber for two unsaved generations{}",
            case.name,
            if session.is_some() {
                ", protocol/PDF verified, generators trapped"
            } else {
                ""
            }
        );
    }
    Ok(())
}
fn main() {
    if let Err(error) = run() {
        eprintln!("{error}");
        std::process::exit(if preview_regression::interrupted(error.as_ref()) {
            130
        } else {
            1
        });
    }
}
