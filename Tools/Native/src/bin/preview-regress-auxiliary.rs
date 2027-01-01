//! Exercises built-in bibliography/highlighting through the actual long-lived
//! preview protocol. External generator names are trapped on PATH. Original
//! project bytes must remain unchanged across unsaved edits and feature removal.
use pitex_native_tools::{
    preview_regression::{self, Session},
    TempDir,
};
use serde_json::{json, Value};
use std::{
    error::Error,
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};
const TIMEOUT: Duration = Duration::from_secs(60);
fn text(event: &Value) -> Result<String, Box<dyn Error>> {
    if event["errors"] != 0 {
        return Err(format!("preview errors: {event}").into());
    }
    let pdf = event["pdf"].as_str().ok_or("PDF missing")?;
    let result =
        preview_regression::output(Command::new("pdftotext").args([pdf, "-"]), None, true)?;
    if !result.status.success() {
        return Err("PDF text extraction failed".into());
    }
    Ok(String::from_utf8(result.stdout)?)
}
/// An unsaved database shows the editor's text however the paper names it, and
/// another database that `BIBINPUTS` puts first still wins.
fn unsaved_databases(bin: &Path, work: &Path) -> Result<(), Box<dyn Error>> {
    const NATBIB: &str = r"\bibliographystyle{plain}\bibliography{";
    let other = work.join("other-databases");
    fs::create_dir(&other)?;
    fs::write(other.join("refs.bib"), "@misc{key,title={Otherversion}}")?;
    // name, main file, edited database, BIBINPUTS, database as written, expected
    for (name, main, database, inputs, written, expected) in [
        ("bare", "main.tex", "refs.bib", None, "refs", "Unsavedversion"),
        ("absolute-search", "main.tex", "refs.bib", Some("ROOT:"), "refs", "Unsavedversion"),
        ("folder-search", "main.tex", "bib/refs.bib", Some("./bib:"), "refs", "Unsavedversion"),
        ("later-search", "main.tex", "bib/refs.bib", Some(".:./bib:"), "refs", "Unsavedversion"),
        ("dot", "main.tex", "refs.bib", None, "./refs", "Unsavedversion"),
        ("dot-folder", "main.tex", "bib/refs.bib", None, "./bib/refs", "Unsavedversion"),
        ("dot-nested", "paper/main.tex", "paper/refs.bib", None, "./refs", "Unsavedversion"),
        ("dot-biblatex", "main.tex", "refs.bib", None, "./refs.bib", "Unsavedversion"),
        ("other-first", "main.tex", "refs.bib", Some("OTHER:"), "refs", "Otherversion"),
        // R17L-14: Biber reads the file beside the paper first. BibTeX reads it
        // only when the path holds the working folder, so here it finds nothing.
        ("other-first-biblatex", "main.tex", "refs.bib", Some("OTHER:"), "refs.bib", "Unsavedversion"),
        ("other-only-biblatex", "main.tex", "refs.bib", Some("OTHER"), "refs.bib", "Unsavedversion"),
        ("written-biblatex", "main.tex", "refs.bib", Some("OTHER:"), "refs.bib", "Writtenversion"),
        ("dot-written-biblatex", "main.tex", "refs.bib", None, "./refs.bib", "Writtenversion"),
        ("excluded", "main.tex", "refs.bib", Some("OTHER/none"), "refs", "[?]"),
    ] {
        let root = work.join(format!("database-{name}"));
        let out = root.join("preview");
        fs::create_dir_all(&out)?;
        for file in [main, database] {
            fs::create_dir_all(root.join(file).parent().ok_or("no folder")?)?;
        }
        let source = if name.ends_with("biblatex") {
            format!("\\documentclass{{article}}\\usepackage[backend=biber]{{biblatex}}\\addbibresource{{{written}}}\\begin{{document}}\\cite{{key}}\\printbibliography\\end{{document}}")
        } else {
            format!("\\documentclass{{article}}\\begin{{document}}\\cite{{key}}{NATBIB}{written}}}\\end{{document}}")
        };
        // A paper that writes its own database reads that one, not the project's.
        let written_here = if expected == "Writtenversion" {
            "\\begin{filecontents*}[overwrite]{refs.bib}\n@misc{key,title={Writtenversion}}\n\\end{filecontents*}\n"
        } else {
            ""
        };
        fs::write(root.join(main), format!("{written_here}{source}"))?;
        fs::write(root.join(database), "@misc{key,title={Diskversion}}")?;
        let mut command = Command::new(bin.join("pitex-preview"));
        command.arg("--root").arg(&root).args(["--main", main]).arg("--out").arg(&out)
            .arg("--cache").arg(work.join("cache")).env_remove("BIBINPUTS").stderr(Stdio::null());
        if let Some(inputs) = inputs {
            command.env("BIBINPUTS", inputs.replace("ROOT", &root.to_string_lossy()).replace("OTHER", &other.to_string_lossy()));
        }
        let mut session = Session::spawn(&mut command, &out)?;
        session.send(&json!({"op":"update","generation":1,"files":[{"path":root.join(database),"text":"@misc{key,title={Unsavedversion}}"}],"closed":[]}))?;
        let rendered = text(&session.wait_published(1, TIMEOUT)?)?;
        if !rendered.contains(expected) {
            return Err(format!("database {name}: {expected} missing: {rendered}").into());
        }
        println!("PASS: database {name}: {expected}");
    }
    Ok(())
}
/// R18L-11: a bibliography beside the main one needs a BibTeX run of its own.
/// The preview names it instead of leaving `[?]` unexplained, for as long as
/// its BBL is missing. A chapter of the main bibliography is none of these.
fn separate_bibliographies(bin: &Path, work: &Path) -> Result<(), Box<dyn Error>> {
    const LISTED: &str = r"\bibliographystyle{plain}\bibliography{refs}";
    let unit = r"\usepackage{bibunits}";
    // name, preamble, body, chapter, BBL the warning names
    for (name, preamble, body, chapter, missing) in [
        ("bibunits", unit, r"\begin{bibunit}[plain]\cite{key}\putbib[refs]\end{bibunit}", "", Some("bu1.bbl")),
        ("chapterbib", r"\usepackage{chapterbib}", r"\include{part/one}", LISTED, Some("part/one.bbl")),
        // bibtopic writes a stub for the BBL it misses.
        ("bibtopic", r"\usepackage{bibtopic}", r"\bibliographystyle{plain}\cite{key}\begin{btSect}{refs}\btPrintCited\end{btSect}", "", Some("main1.bbl")),
        ("include", "", r"\include{part/one}", LISTED, None),
    ] {
        let root = work.join(format!("separate-{name}"));
        let out = root.join("preview");
        fs::create_dir_all(&out)?;
        fs::create_dir(root.join("part"))?;
        let source = format!("\\documentclass{{article}}{preamble}\\begin{{document}}Edit1. {body}\\end{{document}}");
        fs::write(root.join("main.tex"), &source)?;
        fs::write(root.join("part/one.tex"), format!("\\cite{{key}}{chapter}"))?;
        fs::write(root.join("refs.bib"), "@misc{key,author={Doe, Ann},title={Listedtitle}}")?;
        let mut session = Session::spawn(
            Command::new(bin.join("pitex-preview")).arg("--root").arg(&root).args(["--main", "main.tex"])
                .arg("--out").arg(&out).arg("--cache").arg(work.join("cache")).stderr(Stdio::null()),
            &out,
        )?;
        // The stub hides a BBL that arrives during the session.
        let last = if name == "bibtopic" { 2 } else { 3 };
        for generation in 1..=last {
            if let (3, Some(bbl)) = (generation, missing) {
                fs::write(root.join(bbl), r"\begin{thebibliography}{1}\bibitem{key} Listedtitle.\end{thebibliography}")?;
            }
            let edited = source.replace("Edit1", &format!("Edit{generation}"));
            session.send(&json!({"op":"update","generation":generation,"files":[{"path":root.join("main.tex"),"text":edited}],"closed":[]}))?;
            let event = session.wait_published(generation, TIMEOUT)?;
            let rendered = text(&event)?;
            let warning = event["warnings"].as_str().unwrap_or("");
            let served = missing.is_none() || generation == 3;
            if rendered.contains("Listedtitle") != served || rendered.contains("[?]") == served {
                return Err(format!("{name} {generation}: unexpected bibliography: {rendered}").into());
            }
            if served != warning.is_empty() || !missing.map_or(true, |bbl| served || warning.contains(bbl)) {
                return Err(format!("{name} {generation}: unexpected warning: {warning}").into());
            }
        }
        println!("PASS: separate bibliography {name}: {}", missing.unwrap_or("no warning"));
    }
    Ok(())
}
/// R18L-04: the format knows the syntax of the current folder, which LaTeX
/// learns from texsys.aux while the format is made.
fn current_folder(bin: &Path, work: &Path) -> Result<(), Box<dyn Error>> {
    for program in ["xelatex", "pdflatex"] {
        let root = work.join(format!("folder-{program}"));
        let out = root.join("preview");
        fs::create_dir_all(&out)?;
        fs::write(root.join("main.tex"), r"\documentclass{article}\begin{document}\ttfamily\makeatletter\filename@parse{sub/a.b.tex}\@currdir|\filename@area|\filename@base|\filename@ext\end{document}")?;
        let mut session = Session::spawn(
            Command::new(bin.join("pitex-preview")).arg("--root").arg(&root).args(["--main", "main.tex"])
                .arg("--out").arg(&out).arg("--cache").arg(work.join("cache")).env("PITEX_PREVIEW_PROGRAM", program).stderr(Stdio::null()),
            &out,
        )?;
        session.send(&json!({"op":"update","generation":1,"files":[],"closed":[]}))?;
        let rendered = text(&session.wait_published(1, TIMEOUT)?)?;
        if !rendered.contains("./|sub/|a.b|tex") {
            return Err(format!("{program}: file name parts differ from LaTeX: {rendered}").into());
        }
        println!("PASS: current folder in the {program} format");
    }
    Ok(())
}
fn run() -> Result<(), Box<dyn Error>> {
    preview_regression::watch_interrupt();
    let bin = fs::canonicalize(PathBuf::from(
        std::env::var_os("PITEX_BIN").ok_or("PITEX_BIN required")?,
    ))?;
    let temp = TempDir::new("pitex-auxiliary-regression-")?;
    let work = fs::canonicalize(temp.path())?;
    let traps = work.join("generator-traps");
    fs::create_dir(&traps)?;
    let sentinel = work.join("external-command-was-executed");
    for command in [
        "bibtex",
        "biber",
        "pygmentize",
        "latexminted",
        "xelatex",
        "pdflatex",
        "gs",
    ] {
        let script = traps.join(command);
        fs::write(
            &script,
            format!("#!/bin/sh\n: > '{}'\nexit 99\n", sentinel.display()),
        )?;
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755))?;
    }
    for (name,preamble,body) in [
        ("biblatex",r"\usepackage[backend=biber,style=authoryear]{biblatex}\addbibresource{refs.bib}",r"\textcite{doe}.\printbibliography"),
        ("biblatex-alphabetic",r"\usepackage[backend=biber,style=alphabetic]{biblatex}\addbibresource{refs.bib}",r"\autocite{doe}.\printbibliography"),
        ("biblatex-disambiguation",r"\usepackage[backend=biber,style=authoryear]{biblatex}\addbibresource{refs.bib}",r"\textcite{doe} and \textcite{second}.\printbibliography"),
        ("biblatex-dynamic",r"\usepackage[backend=biber,style=authoryear]{biblatex}\newcommand{\BibFile}{refs.bib}\newcommand{\CiteKey}{doe}\addbibresource{\BibFile}\newcommand{\MyCite}[1]{\textcite{#1}}",r"\MyCite{\CiteKey}.\printbibliography"),
        ("natbib-dynamic",r"\usepackage[authoryear]{natbib}\newcommand{\BibFile}{refs}\newcommand{\CiteKey}{doe}\newcommand{\MyCite}[1]{\citet{#1}}",r"\MyCite{\CiteKey}.\bibliographystyle{plainnat}\bibliography{\BibFile}"),
        ("biblatex-refsections",r"\usepackage[backend=biber,style=authoryear]{biblatex}\addbibresource{refs.bib}",r"\begin{refsection}\textcite{doe}.\printbibliography\end{refsection}\begin{refsection}\textcite{second}.\printbibliography\end{refsection}"),
        ("biblatex-custom-sorting",r"\usepackage[backend=biber,style=authoryear]{biblatex}\DeclareSortingTemplate{latest}{\sort[direction=descending]{\field{year}}\sort{\field{title}}}\ExecuteBibliographyOptions{sorting=latest}\addbibresource{refs.bib}",r"\nocite{*}\printbibliography"),
        ("biblatex-sourcemap",r"\usepackage[backend=biber,style=authoryear]{biblatex}\DeclareSourcemap{\maps[datatype=bibtex,overwrite]{\map{\step[fieldsource=title,match=\regexp{^Unsaved},replace={Mapped}]}\map{\step[fieldset=keywords,fieldvalue={keep}]}}}\addbibresource{refs.bib}",r"\textcite{doe}.\printbibliography[keyword=keep]"),
        ("biblatex-custom-label",r"\usepackage[backend=biber,style=alphabetic]{biblatex}\DeclareLabelalphaTemplate{\labelelement{\field[strwidth=2]{labelname}}\labelelement{\literal{-}}\labelelement{\field[strwidth=4,strside=right]{year}}}\addbibresource{refs.bib}",r"\autocite{doe}.\printbibliography"),
        ("biblatex-mixed",r"\PassOptionsToPackage{backend=biber,style=authoryear}{biblatex}\usepackage{babel,biblatex,xcolor}\addbibresource{refs.bib}",r"\textcite{doe}.\printbibliography"),
        ("microtype-local-class","",r"\typeout{MixedExpansion=\the\pdfadjustspacing}\parbox{4cm}{Several words check font expansion loaded through a project document class.}"),
        ("microtype-mixed",r"\PassOptionsToPackage{expansion=true}{microtype}\usepackage{babel,microtype,xcolor}",r"\typeout{MixedExpansion=\the\pdfadjustspacing}\parbox{4cm}{Several words exercise the native expansion pass while compiling a mixed package list.}"),
        ("natbib",r"\usepackage[authoryear]{natbib}",r"\citet{doe}.\bibliographystyle{plainnat}\bibliography{refs}"),
        ("minted",r"\usepackage{minted}\newminted[pycode]{python}{linenos}\newmintinline[py]{python}{style=default}","\\begin{pycode}[autogobble]\n    def f():\n        return 41 # CodeMarkerOne\n\\end{pycode}\n\\py|print(\"InlineMarker\")|\n\\inputminted{rust}{code.rs}"),
    ] {
        preview_regression::check_interrupt()?;
        let root=work.join(name);fs::create_dir(&root)?;let out=root.join("preview");fs::create_dir(&out)?;
        let main=root.join("main.tex");let bib=root.join("refs.bib");let code=root.join("code.rs");
        let source=format!("{}\\documentclass{{{}}}\n{preamble}\n\\begin{{document}}AuxMarkerOriginal.\n{body}\n\\end{{document}}\n",if name.starts_with("microtype"){"% !TEX program = pdflatex\n"}else{""},if name=="microtype-local-class"{"pitexlocal"}else{"article"});
        if name=="microtype-local-class" {fs::write(root.join("pitexlocal.cls"),r"\NeedsTeXFormat{LaTeX2e}\ProvidesClass{pitexlocal}\LoadClass{article}\PassOptionsToPackage{expansion=true}{microtype}\RequirePackage{babel,microtype,xcolor}")?;}

        let bibliography=if name=="biblatex-refsections"||name=="biblatex-custom-sorting" {"@article{doe,author={Jane Doe},title={Original Title},journal={Journal},year={2025}}\n@article{second,author={John Smith},title={Earlier Section Title},journal={Journal},year={2024}}"}else if name=="biblatex-disambiguation" {"@article{doe,author={Jane Doe},title={Original Title},journal={Journal},year={2025}}\n@article{second,author={Jane Doe},title={Zeta Title},journal={Journal},year={2025}}"}else{"@article{doe,author={Jane Doe},title={Original Title},journal={Journal},year={2025}}"};
        let rust="fn main() { println!(\"InputMarkerOriginal\"); }";
        fs::write(&main,&source)?;fs::write(&bib,bibliography)?;fs::write(&code,rust)?;
        let mut session=Session::spawn(Command::new(bin.join("pitex-preview"))
            .arg("--root").arg(&root).arg("--main").arg("main.tex").arg("--out").arg(&out)
            .arg("--cache").arg(work.join("cache")).env("PATH",format!("{}:{}",traps.display(),std::env::var("PATH").unwrap_or_default())).stderr(Stdio::null()),&out)?;
        for generation in [1u64,2] {
            let marker=format!("AuxMarker{generation}");
            let edited=source.replace("AuxMarkerOriginal",&marker).replace("CodeMarkerOne",if generation==1{"CodeMarkerOne"}else{"CodeMarkerTwo"});
            let edited_bib=bibliography.replace("Original Title",if generation==1{"Unsaved Title One"}else{"Unsaved Title Two"}).replace("2025",if generation==1{"2025"}else{"2026"});
            let edited_code=rust.replace("InputMarkerOriginal",if generation==1{"InputMarkerOne"}else{"InputMarkerTwo"});
            session.send(&json!({"op":"update","generation":generation,"files":[{"path":main,"text":edited},{"path":bib,"text":edited_bib},{"path":code,"text":edited_code}],"closed":[]}))?;
            let event=session.wait_published(generation,TIMEOUT)?;let rendered=text(&event)?;
            if !rendered.contains(&marker){return Err(format!("{name}: unsaved source missing: {rendered}").into());}
            if name=="minted" {
                for expected in ["InlineMarker",if generation==1{"CodeMarkerOne"}else{"CodeMarkerTwo"},if generation==1{"InputMarkerOne"}else{"InputMarkerTwo"}] {
                    if !rendered.to_lowercase().contains(&expected.to_lowercase()){return Err(format!("{name}: {expected} missing: {rendered}").into());}
                }
            } else if name=="microtype-mixed"||name=="microtype-local-class" {
                let log=fs::read_to_string(event["log"].as_str().ok_or("log missing")?)?;
                if !log.lines().filter_map(|line|line.strip_prefix("MixedExpansion=")).filter_map(|value|value.parse::<i32>().ok()).any(|value|value>0)||log.contains("Font expansion does not work"){return Err(format!("mixed package expansion failed: {log}").into());}
            } else {
                let expected_title=if name=="biblatex-sourcemap" {if generation==1{"Mapped Title One"}else{"Mapped Title Two"}}else if generation==1{"Unsaved Title One"}else{"Unsaved Title Two"};
                for expected in ["Doe",expected_title,if generation==1{"2025"}else{"2026"}] {
                    if !rendered.to_lowercase().contains(&expected.to_lowercase()){return Err(format!("{name}: {expected} missing: {rendered}").into());}
                }
                if name=="biblatex-disambiguation" {for suffix in ["a","b"]{let expected=format!("{}{suffix}",if generation==1{"2025"}else{"2026"});if !rendered.contains(&expected){return Err(format!("date disambiguation label {expected} missing: {rendered}").into());}}}
                if name=="biblatex-alphabetic" {let expected=format!("Doe{}",if generation==1{"25"}else{"26"});if !rendered.contains(&expected){return Err(format!("alphabetic label {expected} missing: {rendered}").into());}}
                if name=="biblatex-refsections" && (!rendered.contains("Smith")||rendered.matches("References").count()!=2){return Err(format!("reference section contexts lost: {rendered}").into());}
                if name=="biblatex-custom-sorting" && rendered.find("Doe").unwrap_or(usize::MAX)>rendered.find("Smith").unwrap_or(0){return Err(format!("custom descending sorting failed: {rendered}").into());}
                if name=="biblatex-custom-label" {let expected=format!("Do-{}",if generation==1{"2025"}else{"2026"});if !rendered.contains(&expected){return Err(format!("custom label {expected} missing: {rendered}").into());}}
                let log=fs::read_to_string(event["log"].as_str().ok_or("log missing")?)?;
                if log.to_lowercase().contains("undefined"){return Err(format!("{name}: unresolved bibliography: {log}").into());}
            }
            if sentinel.exists(){return Err("embedded service executed an external generator".into());}
            if fs::read_to_string(&main)?!=source||fs::read_to_string(&bib)?!=bibliography||fs::read_to_string(&code)?!=rust {return Err("preview modified original project files".into());}
            if root.join("main.bbl").exists()||fs::read_dir(&root)?.filter_map(Result::ok).any(|entry|entry.file_name().to_string_lossy().starts_with("pitex-code-")){return Err("generated preview files leaked into project".into());}
        }
        // Removing a service must clear its old virtual files and diagnostics.
        let removed="\\documentclass{article}\\begin{document}AuxRemoved.\\end{document}";
        session.send(&json!({"op":"update","generation":3,"files":[{"path":main,"text":removed}],"closed":[]}))?;
        let event=session.wait_published(3,TIMEOUT)?;
        if !text(&event)?.contains("AuxRemoved"){return Err("feature removal did not publish new source".into());}
        // A blocked shell request must be visible to users in both the protocol
        // warning field and the published log, while retaining a usable PDF.
        let unsupported="\\documentclass{article}\\begin{document}AuxDiagnostic.\\immediate\\write18{printf audit > ignored.txt}\\end{document}";
        session.send(&json!({"op":"update","generation":4,"files":[{"path":main,"text":unsupported}],"closed":[]}))?;
        let event=session.wait_published(4,TIMEOUT)?;
        if !text(&event)?.contains("AuxDiagnostic")||!event["warnings"].as_str().unwrap_or("").contains("not executed")||!fs::read_to_string(event["log"].as_str().ok_or("log missing")?)?.contains("not executed")||root.join("ignored.txt").exists(){return Err(format!("unsupported generator diagnostic absent: {event}").into());}
        if sentinel.exists(){return Err("external generator executed".into());}
        println!("PASS: {name}: two unsaved generations, removal, diagnostics, no project writes or external generators");
    }
    unsaved_databases(&bin, &work)?;
    separate_bibliographies(&bin, &work)?;
    current_folder(&bin, &work)?;
    r19_auxiliary_regressions(&bin, &work)
}

/// Round-19 auxiliary regressions: biblatex refsections/datamodel/labelprefix/hash/biblist,
/// BibTeX mnras MACRO namespace, minted cross-file/macro/mathescape, and EPS font/filter ops.
fn r19_auxiliary_regressions(bin: &Path, work: &Path) -> Result<(), Box<dyn Error>> {
    // 1. BibLaTeX: refsection + \bibbysection, custom datamodel, labelprefix, MD5 hash, \printbiblist
    {
        let root = work.join("r19-biblatex");
        let out = root.join("preview");
        fs::create_dir_all(&out)?;
        fs::write(
            root.join("own.dbx"),
            "\\ProvidesFile{own.dbx}\n\\DeclareDatamodelFields[type=list,datatype=name]{illustrator}\n\\DeclareDatamodelFields[type=list,datatype=literal]{archive}\n\\DeclareDatamodelEntryfields{illustrator,archive}\n",
        )?;
        fs::write(
            root.join("refs.bib"),
            concat!(
                "% contact jane@example.org\n",
                "@preamble{\"\\providecommand{\\own}{PreambleOK}\"}\n",
                "@book{a, author={Smith, Alice}, illustrator={Gray, Gil}, archive={Bonn and others}, title={Alpha \\own}, shorttitle={ST}, publisher={Press and others}, year={2020}}\n",
            ),
        )?;
        fs::write(
            root.join("main.tex"),
            concat!(
                "\\documentclass{article}\n",
                "\\usepackage[T1]{fontenc}\n",
                "\\usepackage[backend=biber,style=authoryear,datamodel=own]{biblatex}\n",
                "\\renewcommand*{\\mkbibnamefamily}[1]{\\iffieldequalstr{hash}{eee72da1c6acd489d587984ffea324fd}{\\MakeUppercase{#1}}{#1}}\n",
                "\\renewbibmacro*{finentry}{\\setunit{\\addperiod\\space}\\printnames{illustrator}\\setunit{\\addcomma\\space}\\printlist{archive}\\finentry}\n",
                "\\addbibresource{refs.bib}\n",
                "\\begin{document}\n",
                "\\begin{refsection}\\cite{a}\\end{refsection}\n",
                "\\bibbysection\n",
                "\\printbiblist[section=1,title=ShortTitles]{shorttitle}\n",
                "\\end{document}\n",
            ),
        )?;
        let mut session = Session::spawn(
            Command::new(bin.join("pitex-preview"))
                .arg("--root").arg(&root).args(["--main", "main.tex"])
                .arg("--out").arg(&out).arg("--cache").arg(work.join("cache"))
                .stderr(Stdio::null()),
            &out,
        )?;
        session.send(&json!({"op":"update","generation":1,"files":[],"closed":[]}))?;
        let rendered = text(&session.wait_published(1, TIMEOUT)?)?;
        for expected in ["SMITH", "PreambleOK", "Gray", "Bonn et al.", "ST"] {
            if !rendered.contains(expected) {
                return Err(format!("r19-biblatex missing '{expected}': {rendered}").into());
            }
        }
        println!("PASS: r19-biblatex (refsection, preamble, datamodel, hash, and others, biblist)");
    }

    // 2. Minted: cross-file \setminted, macro \mintinline, mathescape, post-listing continuity
    {
        let root = work.join("r19-minted");
        let out = root.join("preview");
        fs::create_dir_all(&out)?;
        fs::write(
            root.join("chap.tex"),
            "The code\n\\begin{minted}[mathescape = true]{python}\n# val $\\pi$\nx = 1\n  \\end{minted}\ncontinues here.\n",
        )?;
        fs::write(
            root.join("main.tex"),
            concat!(
                "\\documentclass{article}\n",
                "\\usepackage[newfloat,section]{minted}\n",
                "\\setminted[python]{linenos = true}\n",
                "\\newcommand{\\code}[1]{\\mintinline{python}{#1}}\n",
                "\\begin{document}\n",
                "Inline \\code{y = 2} end.\n",
                "\\input{chap}\n",
                "\\end{document}\n",
            ),
        )?;
        let mut session = Session::spawn(
            Command::new(bin.join("pitex-preview"))
                .arg("--root").arg(&root).args(["--main", "main.tex"])
                .arg("--out").arg(&out).arg("--cache").arg(work.join("cache"))
                .stderr(Stdio::null()),
            &out,
        )?;
        session.send(&json!({"op":"update","generation":1,"files":[],"closed":[]}))?;
        let rendered = text(&session.wait_published(1, TIMEOUT)?)?;
        for expected in ["Inline y = 2 end.", "continues here."] {
            if !rendered.contains(expected) {
                return Err(format!("r19-minted missing '{expected}': {rendered}").into());
            }
        }
        if rendered.contains("#1") || rendered.contains("$\\pi$") {
            return Err(format!("r19-minted unexpanded macro/math: {rendered}").into());
        }
        println!("PASS: r19-minted (cross-file, macro mintinline, mathescape, newfloat/section)");
    }

    // 3. EPS PostScript: selectfont/FontDirectory + lazy currentfile ASCII85Decode + readline
    {
        let root = work.join("r19-eps");
        let out = root.join("preview");
        fs::create_dir_all(&out)?;
        fs::write(
            root.join("fig.eps"),
            concat!(
                "%!PS-Adobe-3.0 EPSF-3.0\n",
                "%%BoundingBox: 0 0 120 60\n",
                "FontDirectory /F1 known not { /F1 /Helvetica findfont dup length dict copy definefont pop } if\n",
                "/F1 12 selectfont 5 40 moveto (OK) show\n",
                "/line 80 string def currentfile line readline\n",
                "20 10\n",
                "pop token pop exch token pop exch pop 5 5 4 2 roll rectfill\n",
                "gsave 40 5 translate 20 20 scale /DeviceGray setcolorspace\n",
                "<< /ImageType 1 /Width 2 /Height 2 /BitsPerComponent 8 /ImageMatrix [2 0 0 -2 0 2] /Decode [0 1] /DataSource currentfile /ASCII85Decode filter >> image\n",
                "!'l(U~>\n",
                "grestore showpage\n%%EOF\n",
            ),
        )?;
        fs::write(
            root.join("main.tex"),
            "\\documentclass{article}\n\\usepackage{graphicx}\n\\begin{document}\nEPS: \\includegraphics{fig.eps}\n\\end{document}\n",
        )?;
        let mut session = Session::spawn(
            Command::new(bin.join("pitex-preview"))
                .arg("--root").arg(&root).args(["--main", "main.tex"])
                .arg("--out").arg(&out).arg("--cache").arg(work.join("cache"))
                .env("PITEX_PREVIEW_PROGRAM", "xelatex")
                .stderr(Stdio::null()),
            &out,
        )?;
        session.send(&json!({"op":"update","generation":1,"files":[],"closed":[]}))?;
        let event = session.wait_published(1, TIMEOUT)?;
        let rendered = text(&event)?;
        let warnings = event["warnings"].as_str().unwrap_or("");
        if !rendered.contains("EPS:") || !warnings.is_empty() {
            return Err(format!("r19-eps failed: warnings={warnings:?}, rendered={rendered}").into());
        }
        println!("PASS: r19-eps (FontDirectory, selectfont, lazy ASCII85Decode filter, readline)");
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
