//! Session start cost through the long-lived preview protocol. A cold build
//! whose AUX and TOC files appear in the first pass must still rerun to resolve
//! references, but the rerun resumes the running engine at `\begin{document}`
//! instead of launching a new one, and the parsed TeX Live `ls-R` index
//! is cached in `--cache` so subsequent sessions make zero `kpsewhich` calls.
//! A session that cannot start says which file it lacks.
use pitex_native_tools::{
    preview_regression::{self, Session},
    TempDir,
};
use serde_json::json;
use std::{
    error::Error,
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};
const TIMEOUT: Duration = Duration::from_secs(120);
const SOURCE: &str = "\\documentclass{article}\n\\usepackage{hyperref}\n  \\begin{document}\n\\tableofcontents\n\\section{First}\\label{first}\nSee Section~\\ref{second} on page~\\pageref{second}.\n\\section{Second}\\label{second}\nSecondBody.\n\\end{document}\n";

fn real_kpsewhich() -> Result<PathBuf, Box<dyn Error>> {
    std::env::split_paths(&std::env::var_os("PATH").ok_or("PATH unset")?)
        .map(|dir| dir.join("kpsewhich"))
        .find(|path| path.is_file())
        .ok_or_else(|| "kpsewhich not on PATH".into())
}

/// Runs one cold session; returns (PDF text, driver log, kpsewhich ls-R calls).
fn cold_session(
    bin: &Path,
    root: &Path,
    cache: &Path,
    path: &str,
    counter: &Path,
) -> Result<(String, String, usize), Box<dyn Error>> {
    let out = root.join(format!("preview-{}", fs::read_dir(root)?.count()));
    fs::create_dir(&out)?;
    let _ = fs::remove_file(counter);
    let mut session = Session::spawn(
        Command::new(bin.join("pitex-preview"))
            .arg("--root")
            .arg(root)
            .arg("--main")
            .arg("main.tex")
            .arg("--out")
            .arg(&out)
            .arg("--cache")
            .arg(cache)
            .env("PATH", path)
            .env_remove("PITEX_PREVIEW_LS_R")
            .stderr(Stdio::null()),
        &out,
    )?;
    session.send(&json!({"op":"update","generation":1,"files":[],"closed":[]}))?;
    let event = session.wait_published(1, TIMEOUT)?;
    if event["errors"] != 0 {
        return Err(format!("preview errors: {event}").into());
    }
    let pdf = event["pdf"].as_str().ok_or("PDF missing")?;
    let text = preview_regression::output(Command::new("pdftotext").args([pdf, "-"]), None, true)?;
    drop(session);
    let calls = fs::read_to_string(counter).unwrap_or_default().lines().count();
    Ok((
        String::from_utf8(text.stdout)?,
        fs::read_to_string(out.join("driver.log"))?,
        calls,
    ))
}

/// R12L-21: TeX ends at a file that `\input` cannot find. In both formats the
/// failure names the file, as the build does, and the next edit recovers.
fn missing_input(bin: &Path, work: &Path, cache: &Path) -> Result<(), Box<dyn Error>> {
    let source = |body: &str| format!("\\documentclass{{article}}\n\\begin{{document}}\n{body}\n\\end{{document}}\n");
    for program in ["pdflatex", "xelatex"] {
        let root = work.join(format!("missing-{program}"));
        let out = root.join("preview");
        fs::create_dir_all(&out)?;
        let main = root.join("main.tex");
        fs::write(&main, source("Start."))?;
        fs::write(root.join("chap.tex"), "ChapterBody.\n")?;
        let mut session = Session::spawn(
            Command::new(bin.join("pitex-preview"))
                .arg("--root")
                .arg(&root)
                .args(["--main", "main.tex", "--out"])
                .arg(&out)
                .arg("--cache")
                .arg(cache)
                .env("PITEX_PREVIEW_PROGRAM", program)
                .stderr(Stdio::null()),
            &out,
        )?;
        let mut generation = 0;
        for (body, name) in [
            (r"\input nosuch ", "`nosuch'"),
            (r#"\makeatletter\@@input "no such"\relax"#, "`\"no such\"'"),
            (r#"\input|"echo hi" "#, "`\"|echo hi\"'"),
        ] {
            generation += 1;
            session.send(&json!({"op":"update","generation":generation,"files":[{"path":main,"text":source(body)}],"closed":[]}))?;
            let reason = format!("I can't find file {name}");
            let error = match session.wait_published(generation, TIMEOUT) {
                Ok(event) => return Err(format!("{program}: {body} was published: {event}").into()),
                Err(error) => error.to_string().replace("\\\"", "\""),
            };
            if !error.contains(&format!("\"message\":\"{reason}")) {
                return Err(format!("{program}: {body} failed without {reason:?}: {error}").into());
            }
            generation += 1;
            let found = source(&format!("Edit {generation}. \\input chap "));
            session.send(&json!({"op":"update","generation":generation,"files":[{"path":main,"text":found}],"closed":[]}))?;
            let event = session.wait_published(generation, TIMEOUT)?;
            let pdf = event["pdf"].as_str().ok_or("PDF missing")?;
            let text = preview_regression::output(Command::new("pdftotext").args([pdf, "-"]), None, true)?;
            if event["errors"] != 0 || !String::from_utf8(text.stdout)?.contains("ChapterBody.") {
                return Err(format!("{program}: no recovery after {body}: {event}").into());
            }
        }
        println!("PASS: session-start: a missing \\input file is named for {program}");
    }
    Ok(())
}

fn run() -> Result<(), Box<dyn Error>> {
    preview_regression::watch_interrupt();
    let bin = fs::canonicalize(PathBuf::from(
        std::env::var_os("PITEX_BIN").ok_or("PITEX_BIN required")?,
    ))?;
    let temp = TempDir::new("pitex-session-start-regression-")?;
    let work = fs::canonicalize(temp.path())?;
    let shims = work.join("shims");
    fs::create_dir(&shims)?;
    let counter = work.join("ls-r-calls");
    let shim = shims.join("kpsewhich");
    fs::write(
        &shim,
        format!(
            "#!/bin/sh\ncase \"$*\" in *ls-R*) echo call >> '{}';; esac\nexec '{}' \"$@\"\n",
            counter.display(),
            real_kpsewhich()?.display()
        ),
    )?;
    fs::set_permissions(&shim, fs::Permissions::from_mode(0o755))?;
    let path = format!(
        "{}:{}",
        shims.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let root = work.join("project");
    fs::create_dir(&root)?;
    fs::write(root.join("main.tex"), SOURCE)?;
    let cache = work.join("cache");
    // The first session populates the format and ls-R index cache with one kpsewhich call;
    // a second cold session sharing that cache must hit the cached ls-R index with zero calls.
    let (_, _, first_calls) = cold_session(&bin, &root, &cache, &path, &counter)?;
    if first_calls != 1 {
        return Err(format!(
            "first session listed ls-R {first_calls} times, expected 1"
        )
        .into());
    }
    let (text, log, calls) = cold_session(&bin, &root, &cache, &path, &counter)?;
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    for expected in ["Contents", "1 First", "2 Second", "See Section 2 on page 1"] {
        if !text.contains(expected) {
            return Err(format!("references not resolved by the rerun ({expected}): {text}").into());
        }
    }
    if !log.contains("[rerun]") {
        return Err(format!("no auxiliary rerun: {log}").into());
    }
    let launches = log.matches("[process] launched").count();
    if launches != 1 {
        return Err(format!("the AUX rerun launched {launches} engine processes").into());
    }
    if calls != 0 {
        return Err(format!("warm-cache session listed ls-R {calls} times, expected 0").into());
    }
    // Changing the TeX search environment must invalidate the cached ls-R index.
    let shims2 = work.join("shims2");
    fs::create_dir(&shims2)?;
    let shim2 = shims2.join("kpsewhich");
    fs::copy(&shim, &shim2)?;
    fs::set_permissions(&shim2, fs::Permissions::from_mode(0o755))?;
    let path2 = format!(
        "{}:{}",
        shims2.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let (_, _, invalidated_calls) = cold_session(&bin, &root, &cache, &path2, &counter)?;
    if invalidated_calls != 1 {
        return Err(format!(
            "session after PATH change listed ls-R {invalidated_calls} times, expected 1"
        )
        .into());
    }
    if fs::read_to_string(root.join("main.tex"))? != SOURCE
        || root.join("main.aux").exists()
        || root.join("main.toc").exists()
    {
        return Err("preview wrote into the project".into());
    }
    missing_input(&bin, &work, &cache)?;
    println!("PASS: session-start: cold AUX/TOC rerun resolved in one engine process, cached ls-R index reused with 0 kpsewhich calls");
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
