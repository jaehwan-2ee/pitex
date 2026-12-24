//! Native PDF destination, duplicate-warning, and inclusion policy regressions,
//! and figures that need care: undrawable ones, EPS and JPEG resolutions.
//! PITEX_BIN=<helper directory> cargo run --manifest-path Tools/Native/Cargo.toml
//! --bin preview-regress-pdf-policy
//! pdfLaTeX is only the reference/fixture generator; preview uses no external converter.
use pitex_native_tools::{
    preview_regression::{self, output_timeout, Session},
    TempDir,
};
use serde_json::{json, Value};
use std::{
    error::Error,
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};
type Result<T> = std::result::Result<T, Box<dyn Error>>;
const TIMEOUT: Duration = Duration::from_secs(60);
fn check(ok: bool, message: &str) -> Result<()> {
    if ok {
        Ok(())
    } else {
        Err(message.into())
    }
}
fn command(command: &mut Command) -> Result<Vec<u8>> {
    let output = output_timeout(command, TIMEOUT)?;
    check(
        output.status.success(),
        &String::from_utf8_lossy(&output.stderr),
    )?;
    Ok(output.stdout)
}
fn show(pdf: &Path, key: &str) -> Result<String> {
    Ok(String::from_utf8(command(
        Command::new("mutool").arg("show").arg(pdf).arg(key),
    )?)?)
}
fn compile(root: &Path) -> Result<(bool, String)> {
    let output = output_timeout(
        Command::new("pdflatex")
            .args([
                "-no-shell-escape",
                "-interaction=nonstopmode",
                "-halt-on-error",
                "main.tex",
            ])
            .current_dir(root),
        TIMEOUT,
    )?;
    Ok((
        output.status.success(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
    ))
}
fn create_assets(root: &Path) -> Result<()> {
    let source = r"\documentclass{article}\pdfminorversion=7\pdfobjcompresslevel=0\usepackage[paperwidth=4cm,paperheight=2cm,margin=3mm]{geometry}\pagestyle{empty}\begin{document}Included figure.\end{document}";
    let build = root.join("asset-build");
    fs::create_dir(&build)?;
    fs::write(build.join("main.tex"), source)?;
    check(compile(&build)?.0, "figure oracle failed")?;
    fs::copy(build.join("main.pdf"), root.join("figure.pdf"))?;
    let grouped=source.replace(r"\pagestyle{empty}",r"\pagestyle{empty}\pdfpageattr{/Group << /Type /Group /S /Transparency /CS /DeviceRGB /I true >>}");
    fs::write(build.join("main.tex"), &grouped)?;
    check(compile(&build)?.0, "grouped figure oracle failed")?;
    fs::copy(build.join("main.pdf"), root.join("group-a.pdf"))?;
    fs::write(
        build.join("main.tex"),
        grouped.replace("Included figure", "Second grouped figure"),
    )?;
    check(compile(&build)?.0, "second grouped oracle failed")?;
    fs::copy(build.join("main.pdf"), root.join("group-b.pdf"))?;
    Ok(())
}
fn event(session: &mut Session, generation: i32) -> Result<Value> {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .ok_or("preview timeout")?;
        if let Some(event) = session.next_event(remaining)? {
            if event["event"] == "error"
                || event["event"] == "failed"
                || (event["event"] == "published"
                    && event["complete"] == true
                    && event["generation"] == generation)
            {
                return Ok(event);
            }
        }
    }
}
fn numbers(value: &str) -> Vec<f64> {
    value
        .split_whitespace()
        .filter_map(|v| v.parse().ok())
        .collect()
}
fn destination_rect(pdf: &Path) -> Result<Vec<f64>> {
    let names = show(pdf, "trailer/Root/Names/Dests/Names")?;
    let tokens = names.split_whitespace().collect::<Vec<_>>();
    let at = tokens
        .iter()
        .position(|s| *s == "(rect)")
        .ok_or("FitR destination missing")?;
    // Native stores arrays directly; pdfLaTeX stores a destination dictionary.
    let value = if tokens.get(at + 1) == Some(&"[") {
        names
    } else {
        show(
            pdf,
            &format!("{}/D", tokens.get(at + 1).ok_or("destination ref missing")?),
        )?
    };
    let position = value.find("/FitR").ok_or("FitR view missing")?;
    let tail = &value[position + 5..];
    let tail = &tail[..tail.find(']').ok_or("FitR array malformed")?];
    Ok(numbers(tail))
}
fn run_case(
    bin: &Path,
    work: &Path,
    name: &str,
    preamble: &str,
    body: &str,
    error: bool,
    warning: Option<&str>,
) -> Result<Vec<PathBuf>> {
    let root = work.join(name);
    fs::create_dir(&root)?;
    for file in ["figure.pdf", "group-a.pdf", "group-b.pdf"] {
        fs::copy(work.join(file), root.join(file))?;
    }
    let source=format!("\\documentclass{{article}}\n\\usepackage[paperwidth=12cm,paperheight=12cm,margin=12mm]{{geometry}}\n\\usepackage{{graphicx}}\n\\pagestyle{{empty}}\n{preamble}\n\\begin{{document}}\nPolicyMarker0.\\par\n{body}\n\\end{{document}}\n");
    let main = root.join("main.tex");
    fs::write(&main, &source)?;
    let reference = root.join("reference");
    fs::create_dir(&reference)?;
    for file in ["figure.pdf", "group-a.pdf", "group-b.pdf"] {
        fs::copy(work.join(file), reference.join(file))?;
    }
    let out = root.join("preview");
    fs::create_dir(&out)?;
    let mut session = Session::spawn(
        Command::new(bin.join("pitex-preview"))
            .arg("--root")
            .arg(&root)
            .args(["--main", "main.tex", "--out"])
            .arg(&out)
            .arg("--cache")
            .arg(work.join("cache"))
            .stderr(Stdio::null()),
        &out,
    )?;
    let mut pdfs = Vec::new();
    for generation in [1, 2] {
        let edited = source.replace("PolicyMarker0", &format!("PolicyMarker{generation}"));
        fs::write(reference.join("main.tex"), &edited)?;
        let (reference_ok, reference_log) = compile(&reference)?;
        check(
            reference_ok != error,
            &format!("{name}: reference status changed: {reference_log}"),
        )?;
        session.send(&json!({"op":"update","generation":generation,"files":[{"path":main,"text":edited}],"closed":[]}))?;
        let event = event(&mut session, generation)?;
        if error {
            check(
                matches!(event["event"].as_str(), Some("error" | "failed")),
                "strict PDF inclusion must reject publication",
            )?;
            continue;
        }
        check(
            event["event"] == "published" && event["errors"] == 0,
            &format!("{name}: {event}"),
        )?;
        let warnings = event["warnings"].as_str().unwrap_or("");
        if name.starts_with("version-") {
            let output_log = fs::read_to_string(event["log"].as_str().ok_or("missing log")?)?;
            let expected = reference_log
                .lines()
                .find(|line| line.starts_with("POLICY-AFTER="))
                .ok_or("reference did not report inclusion parameter state")?;
            check(
                output_log.contains(expected),
                "deprecated inclusion parameter consumption differs from pdfLaTeX",
            )?;
        }

        if let Some(expected) = warning {
            check(
                warnings.contains(expected),
                &format!("{name}: missing warning {expected}: {warnings}"),
            )?;
        } else {
            check(
                ![
                    "duplicate destination",
                    "duplicate font map",
                    "multiple page groups",
                    "newer than requested",
                ]
                .iter()
                .any(|message| warnings.contains(message)),
                &format!("{name}: policy warning not suppressed: {warnings}"),
            )?;
        }
        let pdf = root.join(format!("generation{generation}.pdf"));
        fs::copy(event["pdf"].as_str().ok_or("missing PDF")?, &pdf)?;
        if name.starts_with("destination-") {
            let actual = destination_rect(&pdf)?;
            let expected = destination_rect(&reference.join("main.pdf"))?;
            check(
                actual.len() == 4 && expected.len() == 4,
                "destination rectangle malformed",
            )?;
            check(
                (actual[2] - actual[0] - expected[2] + expected[0]).abs() < 0.05
                    && (actual[3] - actual[1] - expected[3] + expected[1]).abs() < 0.05,
                "destination fit rectangle/margin differs from pdfLaTeX",
            )?;
        }
        if name.starts_with("duplicate-dest") {
            let names = show(&pdf, "trailer/Root/Names/Dests/Names")?;
            check(
                names.matches("(same)").count() == 1,
                "duplicate destination not deduplicated",
            )?;
        }
        if name == "font-copy" || name == "font-local" {
            let all = show(&pdf, "grep")?;
            check(all.contains("/Subtype/Type1"), "included font missing")?;
            check(
                all.contains("/BaseFont/CMR10") == (name == "font-local"),
                "font inclusion copy policy did not change embedded-vs-local program",
            )?;
            command(
                Command::new("pdftoppm")
                    .args(["-f", "1", "-singlefile", "-r", "72"])
                    .arg(&pdf)
                    .arg(root.join(format!("render{generation}"))),
            )?;
        }
        pdfs.push(pdf);
    }
    // Destination rectangles and inclusion-parameter states are compared with
    // pdfLaTeX; the other cases check native warnings and font programs.
    let reference =
        (name.starts_with("destination-") || name.starts_with("version-")).then_some("pdftex");
    preview_regression::pass(
        name,
        reference,
        &[&source],
        "reference semantics and two unsaved generations",
    )?;
    Ok(pdfs)
}
/// The error-free preview of `source`.
fn preview(session: &mut Session, root: &Path, generation: u64, source: &str) -> Result<Value> {
    session.send(&json!({"op":"update","generation":generation,"files":[{"path":root.join("main.tex"),"text":source}],"closed":[]}))?;
    let event = session.wait_published(generation, TIMEOUT)?;
    check(event["errors"] == 0, &format!("{source}: {event}"))?;
    Ok(event)
}
fn session(bin: &Path, work: &Path, root: &Path, program: &str) -> Result<Session> {
    let out = root.join(format!("preview-{program}"));
    fs::create_dir(&out)?;
    Session::spawn(
        Command::new(bin.join("pitex-preview"))
            .arg("--root")
            .arg(root)
            .args(["--main", "main.tex", "--out"])
            .arg(&out)
            .arg("--cache")
            .arg(work.join("cache"))
            .env("PITEX_PREVIEW_PROGRAM", program)
            .stderr(Stdio::null()),
        &out,
    )
}
fn pdf_text(event: &Value, options: &[&str]) -> Result<String> {
    let pdf = event["pdf"].as_str().ok_or("missing PDF")?;
    Ok(String::from_utf8(command(
        Command::new("pdftotext").args(options).args([pdf, "-"]),
    )?)?)
}
/// R12L-04: a figure whose header can be read but whose content cannot. Only
/// that figure is missing, with a warning, and the text after it stays in place.
fn undrawable_figures(bin: &Path, work: &Path) -> Result<()> {
    let root = work.join("undrawable");
    fs::create_dir(&root)?;
    fs::copy(work.join("figure.pdf"), root.join("figure.pdf"))?;
    // Printing and editing locked by an owner password; opens without one.
    command(
        Command::new("mutool")
            .args(["clean", "-E", "aes-128", "-O", "secret", "-U", ""])
            .args(["figure.pdf", "locked.pdf"])
            .current_dir(&root),
    )?;
    // A PNG and a JPEG that a script is still writing: 400 x 200 pixels.
    let png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\x01\x90\0\0\0\xc8\x08\x02\0\0\0\x90\x93\x0a\xd6\0\0\x20\0IDATx\x9c";
    fs::write(root.join("half.png"), png)?;
    fs::write(root.join("half.jpg"), jpeg(&[]))?;
    let source = |file: &str| {
        format!("\\documentclass{{article}}\\usepackage{{graphicx}}\\begin{{document}}Before.\\par\\includegraphics[width=4cm,height=2cm]{{{file}}}\\par AfterFigure. GENERATION\\end{{document}}\n")
    };
    fs::write(root.join("main.tex"), source("figure.pdf"))?;
    // The height of the text after the figure: yMin of its box.
    let place = |event: &Value| -> Result<f64> {
        let boxes = pdf_text(event, &["-bbox"])?;
        let after = boxes.lines().find(|line| line.contains("AfterFigure."));
        let top = after.and_then(|line| line.split('"').nth(3));
        Ok(top.ok_or("text after the figure is missing")?.parse()?)
    };
    for program in ["pdflatex", "xelatex"] {
        let mut session = session(bin, work, &root, program)?;
        let expected = place(&preview(&mut session, &root, 1, &source("figure.pdf"))?)?;
        for (index, (file, warning)) in [
            ("locked.pdf", "encrypted PDF figures are not previewed: locked.pdf"),
            ("half.png", "could not decode image: half.png"),
            // The JPEG stream is copied as it is, as pdfTeX does.
            ("half.jpg", ""),
        ]
        .into_iter()
        .enumerate()
        {
            for edit in 0..2 {
                let generation = 2 + 2 * index as u64 + edit;
                let text = source(file).replace("GENERATION", &generation.to_string());
                let event = preview(&mut session, &root, generation, &text)?;
                let warnings = event["warnings"].as_str().unwrap_or("");
                check(
                    edit > 0 || warnings.contains(warning),
                    &format!("{program}: {file}: no warning: {warnings:?}"),
                )?;
                let actual = place(&event)?;
                check(
                    (actual - expected).abs() < 0.1,
                    &format!("{program}: {file} moved the text: {actual} instead of {expected}"),
                )?;
            }
        }
        println!("PASS: undrawable figures are skipped for {program}");
        // Deleted while TeX is on its way to the figure: an error, not the end of the session.
        let count = "\\count1=4000000 \\loop\\ifnum\\count1>0 \\advance\\count1-1 \\repeat ";
        let slow = source("figure.pdf").replace("Before.", count);
        session.send(&json!({"op":"update","generation":8,"files":[{"path":root.join("main.tex"),"text":&slow}],"closed":[]}))?;
        std::thread::sleep(Duration::from_millis(300));
        fs::remove_file(root.join("figure.pdf"))?;
        session.wait_published(8, TIMEOUT)?;
        fs::copy(work.join("figure.pdf"), root.join("figure.pdf"))?;
        preview(&mut session, &root, 9, &slow.replace("GENERATION", "9"))?;
        println!("PASS: a figure deleted meanwhile keeps the session for {program}");
    }
    Ok(())
}
/// R12L-19: pdfLaTeX converts EPS figures with a program. The preview runs
/// none: it draws the EPS, or uses the PDF of the last build while that is current.
fn eps_figures(bin: &Path, work: &Path) -> Result<()> {
    let root = work.join("eps");
    let reference = work.join("eps-reference");
    let eps = "%!PS-Adobe-3.0 EPSF-3.0\n%%BoundingBox: 50 40 250 140\n%%EndComments\n1 0 0 setrgbcolor 50 40 100 100 rectfill 0 0 1 setrgbcolor 150 40 100 50 rectfill 0 1 0 setrgbcolor 200 100 200 100 rectfill\n%%EOF\n";
    let source = "\\documentclass{article}\\usepackage{graphicx}\\graphicspath{{parts/}}\\pagestyle{empty}\\begin{document}\\includegraphics{fig.eps}\\par\\includegraphics[width=4cm]{fig} \\includegraphics[trim=20 10 30 20,clip,width=4cm,angle=30]{fig.eps}\\par\\includegraphics[height=2cm]{deep}\\par\\includegraphics[width=3cm]{both}\\par\\includegraphics[width=4cm]{end} \\includegraphics[width=4cm]{mac.eps}\\end{document}\n";
    for directory in [&root, &reference] {
        fs::create_dir_all(directory.join("parts"))?;
        fs::write(directory.join("main.tex"), source)?;
        fs::write(directory.join("fig.eps"), eps)?;
        fs::write(directory.join("parts/deep.eps"), eps)?;
        // The box at the end of the file, and the line ends of older Mac programs.
        let end = eps.replace("50 40 250 140\n", "(atend)\n").replace("%%EOF", "%%Trailer\n%%BoundingBox: 50 40 250 140\n%%EOF");
        fs::write(directory.join("end.eps"), end)?;
        fs::write(directory.join("mac.eps"), eps.replace('\n', "\r"))?;
        // A PDF of the same name wins over the EPS.
        fs::write(directory.join("both.eps"), eps)?;
        fs::copy(work.join("figure.pdf"), directory.join("both.pdf"))?;
    }
    command(
        Command::new("pdflatex")
            .args(["-shell-restricted", "-interaction=nonstopmode", "-halt-on-error", "main.tex"])
            .current_dir(&reference),
    )?;
    let converted = "fig-eps-converted-to.pdf";
    check(reference.join(converted).is_file(), "reference did not convert the EPS")?;
    let raster = |pdf: &Path| -> Result<Vec<u8>> {
        command(Command::new("pdftoppm").args(["-r", "72", "-singlefile"]).arg(pdf))
    };
    let mut session = session(bin, work, &root, "pdflatex")?;
    let event = preview(&mut session, &root, 1, source)?;
    let actual = raster(Path::new(event["pdf"].as_str().ok_or("missing PDF")?))?;
    let expected = raster(&reference.join("main.pdf"))?;
    let different = actual.iter().zip(&expected).filter(|(a, b)| a.abs_diff(**b) > 90).count();
    check(
        actual.len() == expected.len() && different < 1000,
        &format!("EPS figures differ from pdfLaTeX in {different} samples"),
    )?;
    check(!root.join(converted).exists(), "the preview wrote a converted figure")?;
    // The last build's PDF is used until the EPS changes. This one has text to
    // tell them apart; the trimmed figure cuts through it.
    let text = |event: &Value| Ok::<_, Box<dyn Error>>(pdf_text(event, &[])?.matches("Included").count());
    check(text(&event)? == 1, "both.pdf must win over both.eps")?;
    fs::copy(work.join("figure.pdf"), root.join(converted))?;
    let edited = source.replace("\\pagestyle", "\\relax\\pagestyle");
    let event = preview(&mut session, &root, 2, &edited)?;
    check(text(&event)? == 3, "the converted PDF of the last build was not used")?;
    let newer = std::time::SystemTime::now() + Duration::from_secs(60);
    fs::write(root.join("fig.eps"), eps.replace("1 0 0", "0 1 1"))?;
    fs::File::options().write(true).open(root.join("fig.eps"))?.set_modified(newer)?;
    session.send(&json!({"op":"update","generation":3,"files":[],"closed":[]}))?;
    let event = session.wait_published(3, TIMEOUT)?;
    check(text(&event)? == 1, "a converted PDF older than the EPS was used")?;
    println!("PASS: EPS figures match pdfLaTeX without a converter");
    Ok(())
}
/// A 600 x 400 JPEG header with the given metadata segments and no picture data.
fn jpeg(segments: &[(u8, Vec<u8>)]) -> Vec<u8> {
    let frame = [8, 1, 0x90, 2, 0x58, 1, 1, 0x11, 0].to_vec();
    let mut file = vec![0xff, 0xd8];
    for (marker, body) in segments.iter().chain([&(0xc0, frame)]) {
        file.extend([0xff, *marker]);
        file.extend((body.len() as u16 + 2).to_be_bytes());
        file.extend(body);
    }
    file.extend([0xff, 0xd9]);
    file
}
/// R12L-20: a JFIF header, even without a unit, hides the EXIF resolution.
fn jpeg_resolutions(bin: &Path, work: &Path) -> Result<()> {
    let jfif = |unit: u8, x: u8, y: u8| (0xe0, [b"JFIF\0\x01\x01".as_slice(), &[unit, 0, x, 0, y, 0, 0]].concat());
    let exif = |unit: u8, dpi: u16| {
        let mut body = b"Exif\0\0MM\0*\0\0\0\x08\0\x03\x01\x1a\0\x05\0\0\0\x01\0\0\0\x32\x01\x1b\0\x05\0\0\0\x01\0\0\0\x32\x01\x28\0\x03\0\0\0\x01\0".to_vec();
        body.extend([unit, 0, 0, 0, 0, 0, 0, 0, 0]);
        body.extend(dpi.to_be_bytes());
        body.extend([0, 0, 0, 1]);
        (0xe1, body)
    };
    let cases = [
        vec![],
        vec![jfif(0, 1, 1)],
        vec![jfif(0, 1, 2)],
        vec![jfif(1, 150, 150)],
        vec![jfif(2, 59, 59)],
        vec![exif(2, 300)],
        vec![exif(3, 118)],
        vec![jfif(0, 1, 1), exif(2, 300)],
        vec![jfif(0, 1, 1), exif(3, 118)],
        vec![jfif(0, 1, 2), exif(2, 300)],
        vec![jfif(1, 150, 150), exif(2, 300)],
        vec![jfif(2, 59, 59), exif(3, 118)],
    ];
    let root = work.join("jpeg");
    fs::create_dir(&root)?;
    let mut source = String::from("\\documentclass{article}\\usepackage{graphicx}\\begin{document}Sizes.\n");
    for (index, segments) in cases.iter().enumerate() {
        fs::write(root.join(format!("f{index}.jpg")), jpeg(segments))?;
        source += &format!("\\setbox0\\hbox{{\\includegraphics{{f{index}.jpg}}}}\\typeout{{SIZE {index} \\the\\wd0 \\the\\ht0}}\n");
    }
    source += "\\end{document}\n";
    fs::write(root.join("main.tex"), &source)?;
    let sizes = |log: &str| -> Vec<Vec<f64>> {
        log.lines()
            .filter_map(|line| line.strip_prefix("SIZE "))
            .map(|line| numbers(&line.replace("pt", " ")))
            .collect()
    };
    for program in ["pdflatex", "xelatex"] {
        let mut stock = Command::new(program);
        if program == "xelatex" {
            stock.arg("-no-pdf");
        }
        stock.args(["-interaction=nonstopmode", "-halt-on-error", "main.tex"]);
        let expected = sizes(&String::from_utf8_lossy(&command(stock.current_dir(&root))?));
        let mut session = session(bin, work, &root, program)?;
        let event = preview(&mut session, &root, 1, &source)?;
        let log = fs::read_to_string(event["log"].as_str().ok_or("missing log")?)?;
        let actual = sizes(&log);
        // Within 1%: pdfTeX cuts a density per centimetre to whole dots per inch.
        check(
            actual.len() == cases.len()
                && expected.len() == cases.len()
                && actual.iter().flatten().zip(expected.iter().flatten()).all(|(a, b)| (a - b).abs() <= 0.01 * b),
            &format!("{program}: JPEG sizes {actual:?} instead of {expected:?}"),
        )?;
        println!("PASS: JPEG resolutions match {program}");
    }
    Ok(())
}
fn run() -> Result<()> {
    preview_regression::watch_interrupt();
    let bin = fs::canonicalize(std::env::var_os("PITEX_BIN").ok_or("PITEX_BIN is required")?)?;
    let temporary = TempDir::new("pitex-pdf-policy-")?;
    let work = fs::canonicalize(temporary.path())?;
    create_assets(&work)?;
    undrawable_figures(&bin, &work)?;
    eps_figures(&bin, &work)?;
    jpeg_resolutions(&bin, &work)?;
    for margin in [0, 2] {
        run_case(
            &bin,
            &work,
            &format!("destination-{margin}"),
            &format!("\\pdfdestmargin={margin}pt"),
            r"\leavevmode\pdfdest name{rect} fitr width40pt height20pt depth5pt Rectangle destination.",
            false,
            None,
        )?;
    }
    for suppress in [0, 1] {
        run_case(
            &bin,
            &work,
            &format!("duplicate-dest-{suppress}"),
            &format!("\\pdfsuppresswarningdupdest={suppress}"),
            r"\leavevmode\pdfdest name{same} xyz First.\pdfdest name{same} xyz Second.",
            false,
            (suppress == 0).then_some("duplicate destination"),
        )?;
        run_case(&bin,&work,&format!("duplicate-map-{suppress}"),&format!("\\pdfsuppresswarningdupmap={suppress}\\pdfmapline{{+cmr10 CMR10 <cmr10.pfb}}\\pdfmapline{{+cmr10 CMR10 <cmr10.pfb}}"),"Font map policy.",false,(suppress==0).then_some("duplicate font map"))?;
        run_case(
            &bin,
            &work,
            &format!("page-group-{suppress}"),
            &format!("\\pdfminorversion=7\\pdfsuppresswarningpagegroup={suppress}"),
            r"\includegraphics[width=3cm]{group-a.pdf}\includegraphics[width=3cm]{group-b.pdf}",
            false,
            (suppress == 0).then_some("multiple page groups"),
        )?;
    }
    for (new, legacy) in [(0, 0), (-1, 0), (1, 0), (1, -1), (-1, 1)] {
        let effective = if legacy != 0 { legacy } else { new };
        let warning = (effective == 0).then_some("newer than requested");
        run_case(&bin,&work,&format!("version-{new}-{legacy}"),&format!("\\pdfminorversion=4\\pdfinclusionerrorlevel={new}\\pdfoptionpdfinclusionerrorlevel={legacy}"),r"\pdfximage width3cm{figure.pdf}\typeout{POLICY-AFTER=\the\pdfinclusionerrorlevel,\the\pdfoptionpdfinclusionerrorlevel}\pdfrefximage\pdflastximage",effective>0,warning)?;
    }
    let copied = run_case(
        &bin,
        &work,
        "font-copy",
        r"\pdfinclusioncopyfonts=1",
        r"\includegraphics[width=4cm]{figure.pdf}",
        false,
        None,
    )?;
    let local = run_case(
        &bin,
        &work,
        "font-local",
        r"\pdfinclusioncopyfonts=0",
        r"\includegraphics[width=4cm]{figure.pdf}",
        false,
        None,
    )?;
    for generation in 1..=2 {
        check(
            fs::read(
                work.join("font-copy")
                    .join(format!("render{generation}.ppm")),
            )? == fs::read(
                work.join("font-local")
                    .join(format!("render{generation}.ppm")),
            )?,
            "local font substitution changed pixels with matching installed font",
        )?;
    }
    check(
        fs::read(&copied[0])? != fs::read(&local[0])?,
        "font copy policy produced identical PDF programs",
    )?;
    println!("PASS: matching local font substitution preserves exact pixels");
    preview_regression::check_interrupt()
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
