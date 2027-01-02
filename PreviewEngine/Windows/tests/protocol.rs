use serde_json::{json, Value};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::OnceLock;
use std::time::{Duration, Instant, SystemTime};

// Exercise the same query preparation/restoration used by the Windows app;
// the helper crate stays independent of GTK and application dev dependencies.
#[path = "../../../Linux/crates/synctex-core/src/cli_workspace.rs"]
mod cli_workspace;

struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        let nonce = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        // Two tests on parallel threads can read the same clock tick on Windows.
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "pitex Windows 미리보기 {} {nonce} {}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

// Native subprocess fixture: no shell quoting/PowerShell/MSYS dependency.
const COMPILER: &str = r#"
use std::{env, fs, io::Write, path::PathBuf, process::Command, thread, time::Duration};
fn main() {
    let args: Vec<_> = env::args().skip(1).collect();
    let tool = env::current_exe().unwrap().file_stem().unwrap().to_string_lossy().into_owned();
    // The real tools read a file name like this one as an unknown option.
    if args.last().is_some_and(|a| a.starts_with('-') && a != "--descendant") {
        eprintln!("{tool}: unrecognized option '{}'", args.last().unwrap());
        std::process::exit(1);
    }
    if tool != "bibtex" && tool != "biber" && tool != "makeindex" && args[0] != "--descendant" {
        // `repstopdf` may run; a command of the paper's own may not.
        assert!(args.iter().any(|a| a == "-shell-restricted") && !args.iter().any(|a| a.contains("shell-escape")));
        // Nor a program that lies in the paper's folder.
        assert!(std::env::var_os("NoDefaultCurrentDirectoryInExePath").is_some());
        assert!(!PathBuf::from("CMD.exe").exists());
    }
    if tool == "makeindex" {
        assert!(std::env::var_os("NoDefaultCurrentDirectoryInExePath").is_some());
        let indexstyle = env::var("INDEXSTYLE").expect("INDEXSTYLE set for makeindex");
        let separator = if cfg!(windows) { ';' } else { ':' };
        fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open("../makeindex-runs.txt")
            .unwrap()
            .write_all(b"run\n")
            .unwrap();
        let mut style_tag = String::new();
        let mut i = 0;
        while i < args.len() {
            if args[i] == "-s" {
                if let Some(style) = args.get(i + 1) {
                    let content = indexstyle
                        .split(separator)
                        .filter(|d| !d.is_empty())
                        .find_map(|d| fs::read_to_string(PathBuf::from(d).join(style)).ok())
                        .unwrap_or_default();
                    style_tag = format!("{style}={}", content.trim());
                    i += 2;
                    continue;
                }
            }
            i += 1;
        }
        let idx_path = PathBuf::from(args.last().unwrap());
        let idx_text = fs::read_to_string(&idx_path).unwrap_or_default();
        fs::write(
            idx_path.with_extension("ind"),
            format!("makeindex:{style_tag}:{}", idx_text.trim()),
        )
        .unwrap();
        return;
    }
    if tool == "bibtex" || tool == "biber" {
        if PathBuf::from("../build").is_dir() {
            fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open("../bib-runs.txt")
                .unwrap()
                .write_all(b"run\n")
                .unwrap();
        }
        // `./refs` is relative to the working directory; a bare name comes from
        // BIBINPUTS. Biber tries --input-directory, then the working directory first.
        let stem = args.last().unwrap();
        let request = fs::read_to_string(format!("{stem}.{}", if tool == "bibtex" { "aux" } else { "bcf" })).unwrap();
        let name = request.split("\\bibdata{").nth(1).or_else(|| request.split("BIB=").nth(1)).unwrap();
        let name = &name[..name.find(|c| c == '}' || c == '\n').unwrap_or(name.len())];
        let inputs = env::var("BIBINPUTS").unwrap();
        let separator = if cfg!(windows) { ';' } else { ':' };
        let local = args[0].strip_prefix("--input-directory=")
            .and_then(|dir| fs::read_to_string(format!("{dir}/{name}.bib")).ok())
            .or_else(|| fs::read_to_string(format!("{name}.bib")).ok())
            .filter(|_| tool == "biber" || name.starts_with("./"));
        let bib = if let Some(bib) = local { bib } else {
            inputs.split(separator).find_map(|dir| fs::read_to_string(PathBuf::from(dir.trim_end_matches('/')).join(format!("{name}.bib"))).ok()).unwrap_or_else(|| {
                // Biber 2.19 without a database: a 0-byte .bbl and exit status 2.
                println!("ERROR - Cannot find '{name}.bib'!");
                fs::write(format!("{stem}.bbl"), "").unwrap();
                std::process::exit(2);
            })
        };
        let extra = if request.contains("key2") { ":key2" } else { "" };
        let conf = if tool == "biber" {
            let env_conf = env::var_os("BIBER_CONF")
                .filter(|v| !v.is_empty())
                .and_then(|p| fs::read_to_string(p).ok());
            fs::read_to_string("biber.conf")
                .ok()
                .or_else(|| fs::read_to_string(".biber.conf").ok())
                .or(env_conf)
                .map(|s| format!(":conf={}", s.trim()))
                .unwrap_or_default()
        } else {
            String::new()
        };
        fs::write(format!("{stem}.bbl"), format!("{tool}:{}{extra}{conf}", bib.trim())).unwrap();
        return;
    }
    if args.first().map(String::as_str) == Some("--descendant") {
        loop { thread::sleep(Duration::from_secs(1)); }
    }
    let out = PathBuf::from(args.iter().find_map(|a| a.strip_prefix("-output-directory=")).unwrap());
    let main = PathBuf::from(args.last().unwrap());
    let stem = main.file_stem().unwrap();
    let log = out.join(stem).with_extension("log");
    let text = fs::read_to_string(&main).unwrap_or_default();
    // One line per pass, outside the build directory the helper resets.
    fs::OpenOptions::new().create(true).append(true).open(out.parent().unwrap().join("compiler-runs.txt")).unwrap().write_all(b"pass\n").unwrap();
    if text.contains("NOLOG") { std::process::exit(1); }
    if text.contains("SLOW") { thread::sleep(Duration::from_millis(800)); }
    if text.contains("LOOP") {
        let child = Command::new(env::current_exe().unwrap()).arg("--descendant").spawn().unwrap();
        fs::write(out.join("descendant.pid"), child.id().to_string()).unwrap();
        fs::write(out.join("compiler.pid"), std::process::id().to_string()).unwrap();
        loop { thread::sleep(Duration::from_secs(1)); }
    }
    if text.contains("SUBINCLUDE") {
        if fs::write(out.join("chapters/intro.aux"), "% subinclude\n").is_err() {
            fs::write(log, "! I can't write on file `chapters/intro.aux'.\nNo pages of output.\n").unwrap();
            std::process::exit(1);
        }
    }
    let parent_preamble = if text.contains("PARENTINPUT") {
        match fs::read_to_string("../preamble.tex") {
            Ok(p) => p,
            Err(_) => {
                fs::write(log, "! LaTeX Error: File `../preamble.tex' not found.\nNo pages of output.\n").unwrap();
                std::process::exit(1);
            }
        }
    } else {
        String::new()
    };
    let chapter = fs::read_to_string("chapter.tex");
    if text.contains("FAIL") || (text.contains("INCLUDE") && chapter.is_err()) {
        fs::write(log, "! Fixture compilation failed.\nNo pages of output.\n").unwrap();
        std::process::exit(1);
    }
    // Like TeX: read the previous .aux, then rewrite it on every pass. Lines
    // another engine or a removed package (PKG) wrote break this pass.
    let aux = out.join(stem).with_extension("aux");
    let previous = fs::read_to_string(&aux).ok();
    let foreign = previous.as_deref().is_some_and(|p| {
        !p.starts_with(&format!("% {tool}\n")) || (p.contains("PKG") && !text.contains("PKG"))
    });
    let mut next = format!("% {tool}\n");
    if text.contains("PKG") { next += "PKG\n"; }
    if text.contains("WRITESBIB") { fs::write(out.join("refs.bib"), "written entry").unwrap(); }
    let refs = if text.contains("DOTREFS") { "./refs" } else { "refs" };
    if text.contains("CITE2") {
        next += &format!("\\citation{{key}}\n\\citation{{key2}}\n\\bibdata{{{refs}}}\n");
    } else if text.contains("CITE") {
        next += &format!("\\citation{{key}}\n\\bibdata{{{refs}}}\n");
    }
    if text.contains("LABELS") { next += "\\newlabel{draft}{{1}{1}}\n"; }
    if text.contains("SYMGLOSS") {
        next += "\\@newglossary{symbols}{slg}{syi}{syg}\n";
    }
    fs::write(&aux, next).unwrap();
    if text.contains("BIBLATEX2") {
        fs::write(out.join(stem).with_extension("bcf"), format!("BIB={refs}\nCITE=key2\n")).unwrap();
    } else if text.contains("BIBLATEX") {
        fs::write(out.join(stem).with_extension("bcf"), format!("BIB={refs}\n")).unwrap();
    }
    if let Some(entries) = text.split("MAKEINDEX:").nth(1).and_then(|s| s.split_whitespace().next()) {
        fs::write(out.join(stem).with_extension("idx"), format!("\\indexentry{{{entries}}}{{1}}\n")).unwrap();
    }
    if text.contains("SPLITIDX") {
        fs::write(
            out.join(stem).with_extension("idx"),
            "\\indexentry[idx]{Alpha}{1}\n\\indexentry[per]{Euler}{1}\n",
        )
        .unwrap();
    }
    let mut extra_log = String::new();
    if let Some(style) = text.split("INDSTYLE:").nth(1).and_then(|s| s.split_whitespace().next()) {
        extra_log += &format!("runsystem(makeindex -s {style} main.idx)...executed safely (allowed).\n");
    }
    if text.contains("XINDY") {
        extra_log += "Package imakeidx Warning: Remember to run xelatex again after calling\n(imakeidx)                `xindy -L english main.idx'\n";
    }
    if text.contains("GLOSSARY") {
        fs::write(out.join(stem).with_extension("glo"), "\\glossaryentry{term}{1}\n").unwrap();
        let gls = PathBuf::from(stem).with_extension("gls");
        if !out.join(&gls).is_file() && !gls.is_file() {
            extra_log += &format!("No file {}.\n", gls.display());
        }
    }
    if text.contains("SYMGLOSS") {
        fs::write(out.join(stem).with_extension("syg"), "\\glossaryentry{pi}{1}\n").unwrap();
        let syi = PathBuf::from(stem).with_extension("syi");
        if !out.join(&syi).is_file() && !syi.is_file() {
            extra_log += &format!("No file {}.\n", syi.display());
        }
    }
    if text.contains("MULTIBIB") {
        fs::write(out.join("sec.aux"), "\\citation{b}\n\\bibdata{refs}\n").unwrap();
        if !out.join("sec.bbl").is_file() && !PathBuf::from("sec.bbl").is_file() {
            extra_log += "No file sec.bbl.\n";
        }
    }
    if text.contains("NOMENCL") {
        fs::write(out.join(stem).with_extension("nlo"), "\\nomenclatureentry{sym}{1}\n").unwrap();
        let nls = PathBuf::from(stem).with_extension("nls");
        if !out.join(&nls).is_file() && !nls.is_file() {
            extra_log += &format!("No file {}.\n", nls.display());
        }
    }
    // TeX looks in the output directory, then beside the paper.
    let bbl = PathBuf::from(stem).with_extension("bbl");
    let bbl = fs::read_to_string(out.join(&bbl)).or_else(|_| fs::read_to_string(&bbl)).unwrap_or_default();
    let ind_path = PathBuf::from(stem).with_extension("ind");
    let ind = fs::read_to_string(out.join(&ind_path))
        .or_else(|_| fs::read_to_string(&ind_path))
        .map(|s| format!("IND={s}"))
        .unwrap_or_default();
    let body = format!("engine={tool} {} {} {} {bbl} {ind}", text, chapter.unwrap_or_default(), parent_preamble);
    fs::write(out.join(stem).with_extension("pdf"), format!("%PDF-1.4\n/Type /Page\n{body}\n%%EOF\n")).unwrap();
    let cwd = env::current_dir().unwrap();
    let extra_sync = if text.contains("PARENTINPUT") {
        format!("Input:3:{}\n", cwd.join("../preamble.tex").display())
    } else {
        String::new()
    };
    fs::write(out.join(stem).with_extension("synctex"), format!("SyncTeX Version:1\nInput:1:{}\nInput:2:{}\n{extra_sync}Content:\n", cwd.join(&main).display(), cwd.join("chapter.tex").display())).unwrap();
    let error = text.contains("ERROR_PDF") || foreign;
    let recoverable = if error { "! Undefined control sequence.\n" } else { "" };
    // References settle once an earlier pass left the .aux.
    let rerun = if text.contains("LABELS") && previous.is_none() {
        "LaTeX Warning: Label(s) may have changed. Rerun to get cross-references right.\n"
    } else { "" };
    let summary = if text.contains("WRAPPED_PAGES") {
        "Output written on C:/very/long/path/to/some/nested/directory/output_document_name.pdf (3\n1 pages, 12345 bytes).\n"
    } else {
        "Output written on main.pdf (1 page).\n"
    };
    let mut report = format!("{recoverable}{rerun}{extra_log}{summary}").into_bytes();
    // TeX prints an overfull line in the font's encoding (T1: \xe9 is é).
    if text.contains("OVERFULL") { report.splice(..0, *b"[]\\T1/cmr/m/n/10 caf\xe9\n"); }
    fs::write(log, report).unwrap();
    if error { std::process::exit(1); }
}
"#;

fn compiler() -> &'static Path {
    static FIXTURE: OnceLock<PathBuf> = OnceLock::new();
    FIXTURE.get_or_init(|| {
        // MinGW's linker cannot create its output under a Unicode path.
        // Compile in ASCII, then run the copied executable from Unicode to
        // keep native process/path coverage without testing linker behavior.
        let nonce = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let build_directory = Temp(std::env::temp_dir().join(format!(
            "pitex-preview-compiler-{}-{nonce}",
            std::process::id()
        )));
        fs::create_dir_all(&build_directory.0).unwrap();
        let directory = Temp::new();
        let name = if cfg!(windows) {
            "compiler.exe"
        } else {
            "compiler"
        };
        let source = build_directory.0.join("compiler.rs");
        let compiled = build_directory.0.join(name);
        let executable = directory.0.join(name);
        fs::write(&source, COMPILER).unwrap();
        assert!(Command::new("rustc")
            .arg(&source)
            .args(["--edition=2021", "-o"])
            .arg(&compiled)
            .status()
            .unwrap()
            .success());
        fs::copy(&compiled, &executable).unwrap();
        // One tiny fixture is shared across tests for this test process.
        std::mem::forget(directory);
        executable
    })
}

struct Peer {
    child: Child,
    events: Receiver<Value>,
    out: PathBuf,
}
impl Peer {
    fn new(root: &Path, out: &Path, engine: &Path) -> Self {
        let mut command = Command::new(env!("CARGO_BIN_EXE_pitex-preview"));
        command.arg("--engine").arg(engine);
        Self::spawn(root, out, command)
    }
    /// Without `--engine`, as the app starts it: the TeX tools come from PATH.
    fn from_path(root: &Path, out: &Path, bin: &Path, program: Option<&str>) -> Self {
        let mut command = Command::new(env!("CARGO_BIN_EXE_pitex-preview"));
        command.env("PATH", path_with(bin)).env_remove("PITEX_PREVIEW_TEX_ENGINE");
        match program {
            Some(program) => command.env("PITEX_PREVIEW_PROGRAM", program),
            None => command.env_remove("PITEX_PREVIEW_PROGRAM"),
        };
        Self::spawn(root, out, command)
    }
    fn spawn(root: &Path, out: &Path, command: Command) -> Self {
        Self::spawn_main(root, "main.tex", out, command)
    }
    fn spawn_main(root: &Path, main: &str, out: &Path, mut command: Command) -> Self {
        fs::create_dir_all(out).unwrap();
        let mut child = command
            .arg("--root")
            .arg(root)
            .args(["--main", main, "--out"])
            .arg(out)
            .env_remove("NoDefaultCurrentDirectoryInExePath")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap();
        let stdout = child.stdout.take().unwrap();
        let (sender, events) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if sender.send(serde_json::from_str(&line).unwrap()).is_err() {
                    break;
                }
            }
        });
        let mut peer = Self {
            child,
            events,
            out: out.to_path_buf(),
        };
        assert_eq!(peer.event()["event"], "ready");
        peer
    }
    fn send(&mut self, request: Value) {
        let stdin = self.child.stdin.as_mut().unwrap();
        serde_json::to_writer(&mut *stdin, &request).unwrap();
        stdin.write_all(b"\n").unwrap();
        stdin.flush().unwrap();
    }
    fn update(&mut self, generation: u64, files: Value, closed: Value) {
        self.send(json!({"op":"update", "generation":generation, "files":files, "closed":closed}));
    }
    fn event(&mut self) -> Value {
        self.events
            .recv_timeout(Duration::from_secs(30))
            .expect("helper event")
    }
    fn published(&mut self, generation: u64) -> Value {
        let value = self.event();
        assert_eq!(value["event"], "published", "{value}");
        assert_eq!(value["generation"], generation);
        assert_eq!(value["complete"], true);
        assert_eq!(value["coherent"], true);
        value
    }
    fn release(&mut self, value: &Value) {
        self.send(json!({"op":"release", "seq":value["seq"]}));
    }
    fn quit(&mut self) {
        self.send(json!({"op":"quit"}));
        let deadline = Instant::now() + Duration::from_secs(5);
        while self.child.try_wait().unwrap().is_none() {
            assert!(Instant::now() < deadline, "helper exits on quit");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}
impl Drop for Peer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn sources(temp: &Temp) -> PathBuf {
    let root = temp.0.join("프로젝트 sources");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("main.tex"), "INCLUDE original source").unwrap();
    fs::write(root.join("chapter.tex"), "disk chapter").unwrap();
    // TeX for Windows would start this one for `repstopdf`.
    fs::write(root.join("CMD.exe"), "").unwrap();
    root
}

fn body(event: &Value) -> String {
    fs::read_to_string(event["pdf"].as_str().unwrap()).unwrap()
}

#[test]
fn unsaved_includes_sync_mapping_close_disk_changes_failure_and_recovery() {
    let temp = Temp::new();
    let root = sources(&temp);
    let main = root.join("main.tex");
    let chapter = root.join("chapter.tex");
    let mut peer = Peer::new(&root, &temp.0.join("preview"), compiler());
    peer.update(
        1,
        json!([{ "path":chapter, "text":"unsaved chapter 한글" }]),
        json!([]),
    );
    let first = peer.published(1);
    assert!(body(&first).contains("unsaved chapter 한글"));
    assert_eq!(fs::read_to_string(&chapter).unwrap(), "disk chapter");
    let sync = fs::read_to_string(first["synctex"].as_str().unwrap()).unwrap();
    assert!(sync.contains(&root.to_string_lossy().replace('\\', "/")));
    assert!(!sync.contains("/preview/sources/"));
    peer.release(&first);

    peer.update(2, json!([]), json!([chapter]));
    let second = peer.published(2);
    assert!(body(&second).contains("disk chapter"));
    peer.release(&second);

    fs::write(&chapter, "disk changed to longer text").unwrap();
    peer.update(3, json!([]), json!([]));
    let third = peer.published(3);
    assert!(body(&third).contains("disk changed to longer text"));
    // The newest good PDF survives a failed later generation.
    fs::remove_file(&chapter).unwrap();
    peer.update(4, json!([]), json!([]));
    let failed = peer.event();
    assert_eq!(failed["event"], "failed");
    assert_eq!(failed["generation"], 4);
    assert!(Path::new(third["pdf"].as_str().unwrap()).exists());

    fs::write(&chapter, "restored chapter").unwrap();
    peer.update(5, json!([]), json!([]));
    let recovered = peer.published(5);
    assert!(body(&recovered).contains("restored chapter"));
    peer.release(&third);
    peer.release(&recovered);

    peer.update(6, json!([{ "path":main, "text":"ERROR_PDF" }]), json!([]));
    let errors = peer.published(6);
    assert_eq!(errors["errors"], 1);
    assert!(errors["first_error"]
        .as_str()
        .unwrap()
        .contains("Undefined control"));
    peer.release(&errors);
    assert_eq!(
        fs::read_to_string(&main).unwrap(),
        "INCLUDE original source"
    );
    peer.quit();
}

#[test]
fn publications_are_bounded_and_latest_update_wins_when_released() {
    let temp = Temp::new();
    let root = sources(&temp);
    let main = root.join("main.tex");
    let mut peer = Peer::new(&root, &temp.0.join("preview"), compiler());
    let mut held = Vec::new();
    for generation in 1..=4 {
        peer.update(
            generation,
            json!([{ "path":main, "text":format!("generation {generation}") }]),
            json!([]),
        );
        held.push(peer.published(generation));
    }
    peer.update(
        5,
        json!([{ "path":main, "text":"obsolete fifth" }]),
        json!([]),
    );
    peer.update(
        6,
        json!([{ "path":main, "text":"newest sixth" }]),
        json!([]),
    );
    assert!(peer
        .events
        .recv_timeout(Duration::from_millis(200))
        .is_err());
    let dirs = fs::read_dir(&peer.out)
        .unwrap()
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().starts_with('p'))
        .count();
    assert_eq!(dirs, 4);
    peer.release(&held.remove(0));
    let newest = peer.published(6);
    assert!(body(&newest).contains("newest sixth"));
    peer.quit();
}

#[test]
fn typing_during_a_compile_publishes_it_then_the_newest_text() {
    let temp = Temp::new();
    let root = sources(&temp);
    let main = root.join("main.tex");
    let out = temp.0.join("preview");
    let mut peer = Peer::new(&root, &out, compiler());
    let first = published_body(&mut peer, 1, json!([{ "path":main, "text":"SLOW one" }]), json!([]));
    assert!(first.contains("SLOW one"));
    peer.update(2, json!([{ "path":main, "text":"SLOW two" }]), json!([]));
    let deadline = Instant::now() + Duration::from_secs(10);
    while compiler_runs(&out) < 2 {
        assert!(Instant::now() < deadline, "second compile starts");
        std::thread::sleep(Duration::from_millis(10));
    }
    peer.update(3, json!([{ "path":main, "text":"SLOW three" }]), json!([]));
    peer.update(4, json!([{ "path":main, "text":"SLOW four" }]), json!([]));
    let second = peer.published(2);
    assert!(body(&second).contains("SLOW two"));
    peer.release(&second);
    let newest = peer.published(4);
    assert!(body(&newest).contains("SLOW four"));
    assert_eq!(compiler_runs(&out), 3, "the typed burst compiles once");
    peer.quit();
}

/// PATH with `bin` first.
fn path_with(bin: &Path) -> std::ffi::OsString {
    std::env::join_paths(
        std::iter::once(bin.to_path_buf()).chain(std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())),
    )
    .unwrap()
}

/// The stub compiler installed under the names the helper looks up on PATH.
fn tex_tools(temp: &Temp) -> PathBuf {
    let bin = temp.0.join("bin");
    fs::create_dir(&bin).unwrap();
    for tool in ["xelatex", "pdflatex", "lualatex", "bibtex", "biber"] {
        fs::copy(compiler(), bin.join(tool).with_extension(std::env::consts::EXE_EXTENSION)).unwrap();
    }
    bin
}

#[test]
fn engine_follows_the_app_program_then_the_magic_line() {
    let temp = Temp::new();
    let root = sources(&temp);
    let bin = tex_tools(&temp);
    let main = root.join("main.tex");
    let magic = "% !TEX program = pdflatex\nmagic";

    let mut peer = Peer::from_path(&root, &temp.0.join("app"), &bin, Some("pdflatex"));
    peer.update(1, json!([{ "path":main, "text":"plain" }]), json!([]));
    assert!(body(&peer.published(1)).contains("engine=pdflatex"));
    peer.quit();

    // The build command's engine wins over the document's line.
    let mut peer = Peer::from_path(&root, &temp.0.join("app-xe"), &bin, Some("xelatex"));
    peer.update(1, json!([{ "path":main, "text":magic }]), json!([]));
    assert!(body(&peer.published(1)).contains("engine=xelatex"));
    peer.quit();

    // Without one, the (unsaved) document's line decides, per generation.
    let mut peer = Peer::from_path(&root, &temp.0.join("magic"), &bin, None);
    peer.update(1, json!([{ "path":main, "text":magic }]), json!([]));
    let first = peer.published(1);
    assert!(body(&first).contains("engine=pdflatex"));
    peer.release(&first);
    peer.update(2, json!([{ "path":main, "text":"no line" }]), json!([]));
    assert!(body(&peer.published(2)).contains("engine=xelatex"));
    peer.quit();
}

#[test]
fn citations_run_bibtex_or_biber_against_the_unsaved_snapshot() {
    let temp = Temp::new();
    let root = sources(&temp);
    let bin = tex_tools(&temp);
    let main = root.join("main.tex");
    fs::write(root.join("refs.bib"), "saved entry").unwrap();
    let mut peer = Peer::from_path(&root, &temp.0.join("preview"), &bin, None);
    peer.update(
        1,
        json!([{ "path":main, "text":"CITE" }, { "path":root.join("refs.bib"), "text":"unsaved entry" }]),
        json!([]),
    );
    let bibtex = peer.published(1);
    assert!(body(&bibtex).contains("bibtex:unsaved entry"), "{}", body(&bibtex));
    peer.release(&bibtex);
    peer.update(2, json!([{ "path":main, "text":"BIBLATEX" }]), json!([root.join("refs.bib")]));
    let biber = peer.published(2);
    assert!(body(&biber).contains("biber:saved entry"), "{}", body(&biber));
    peer.quit();
    assert_eq!(fs::read_to_string(root.join("refs.bib")).unwrap(), "saved entry");
}

/// R16W-08, R16W-09: BibTeX and Biber run in the paper's own folder, whatever
/// its name, so the database beside the paper wins over the project root's.
#[test]
fn citations_use_the_database_beside_a_nested_paper() {
    for folder in ["paper", "논문", "draft;2026"] {
        let temp = Temp::new();
        let root = sources(&temp);
        let bin = tex_tools(&temp);
        fs::create_dir(root.join(folder)).unwrap();
        let main = root.join(folder).join("main.tex");
        fs::write(&main, "CITE").unwrap();
        fs::write(root.join("refs.bib"), "root entry").unwrap();
        fs::write(root.join(folder).join("refs.bib"), "sibling entry").unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_pitex-preview"));
        command.env("PATH", path_with(&bin)).env_remove("PITEX_PREVIEW_TEX_ENGINE").env_remove("PITEX_PREVIEW_PROGRAM");
        let mut peer = Peer::spawn_main(&root, &format!("{folder}/main.tex"), &temp.0.join("preview"), command);
        // A database TeX writes itself comes first, but only while it writes it.
        for (generation, (text, tool, entry)) in (1..).zip([
            ("CITE", "bibtex", "sibling"),
            ("CITE DOTREFS", "bibtex", "sibling"),
            ("CITE WRITESBIB", "bibtex", "written"),
            ("CITE DOTREFS WRITESBIB", "bibtex", "written"),
            ("CITE", "bibtex", "sibling"),
            ("BIBLATEX", "biber", "sibling"),
            ("BIBLATEX DOTREFS", "biber", "sibling"),
            ("BIBLATEX WRITESBIB", "biber", "written"),
            ("BIBLATEX", "biber", "sibling"),
        ]) {
            peer.update(generation, json!([{ "path":main, "text":text }]), json!([]));
            let published = peer.published(generation);
            assert!(body(&published).contains(&format!("{tool}:{entry} entry")), "{folder} {text}: {}", body(&published));
            peer.release(&published);
        }
        peer.quit();
    }
}

/// R11L-113: TeX, BibTeX and Biber get a main file named like an option as a path.
#[test]
fn a_main_file_named_like_an_option_compiles_with_its_citations() {
    let temp = Temp::new();
    let root = sources(&temp);
    let bin = tex_tools(&temp);
    let main = root.join("-draft.tex");
    fs::write(&main, "CITE").unwrap();
    fs::write(root.join("refs.bib"), "saved entry").unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_pitex-preview"));
    command.arg("--engine").arg(bin.join("pdflatex").with_extension(std::env::consts::EXE_EXTENSION));
    command.env("PATH", path_with(&bin));
    let mut peer = Peer::spawn_main(&root, "-draft.tex", &temp.0.join("preview"), command);
    peer.update(1, json!([]), json!([]));
    let bibtex = peer.published(1);
    assert!(body(&bibtex).contains("bibtex:saved entry"), "{}", body(&bibtex));
    let sync = fs::read_to_string(bibtex["synctex"].as_str().unwrap()).unwrap();
    assert!(sync.contains(&format!("Input:1:{}\n", main.to_string_lossy().replace('\\', "/"))), "{sync}");
    peer.release(&bibtex);
    peer.update(2, json!([{ "path":main, "text":"BIBLATEX" }]), json!([]));
    let biber = peer.published(2);
    assert!(body(&biber).contains("biber:saved entry"), "{}", body(&biber));
    peer.quit();
}

fn wait_for_file(path: &Path) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !path.exists() {
        assert!(Instant::now() < deadline, "file {} appears", path.display());
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn alive(pid: u32) -> bool {
    #[cfg(windows)]
    {
        use windows_sys::Win32::{
            Foundation::CloseHandle,
            System::Threading::{
                GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
            },
        };
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if handle.is_null() {
            return false;
        }
        let mut code = 0;
        let result = unsafe { GetExitCodeProcess(handle, &mut code) } != 0 && code == 259;
        unsafe { CloseHandle(handle) };
        result
    }
    #[cfg(unix)]
    {
        unsafe extern "C" {
            fn kill(pid: i32, signal: i32) -> i32;
        }
        // A zombie has already stopped; it may await the container's PID 1.
        let zombie = fs::read_to_string(format!("/proc/{pid}/stat"))
            .map(|s| s.contains(") Z "))
            .unwrap_or(false);
        !zombie && unsafe { kill(pid as i32, 0) } == 0
    }
}

fn assert_stopped(pid: u32) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while alive(pid) {
        assert!(Instant::now() < deadline, "process {pid} was stopped");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn cancellation_discards_stale_output_and_shutdown_stops_descendants() {
    let temp = Temp::new();
    let root = sources(&temp);
    let main = root.join("main.tex");
    let out = temp.0.join("preview");
    let mut peer = Peer::new(&root, &out, compiler());
    // A successful generation sets the time a stuck one is measured against.
    peer.update(1, json!([{ "path":main, "text":"quick" }]), json!([]));
    let quick = peer.published(1);
    peer.release(&quick);
    peer.update(2, json!([{ "path":main, "text":"LOOP" }]), json!([]));
    let descendant = out.join("build/descendant.pid");
    wait_for_file(&descendant);
    let pid: u32 = fs::read_to_string(&descendant).unwrap().parse().unwrap();
    peer.update(
        3,
        json!([{ "path":main, "text":"newest after loop" }]),
        json!([]),
    );
    let recovered = peer.published(3);
    assert!(body(&recovered).contains("newest after loop"));
    assert_stopped(pid);
    peer.release(&recovered);
    peer.update(4, json!([{ "path":main, "text":"LOOP" }]), json!([]));
    wait_for_file(&descendant);
    let pid: u32 = fs::read_to_string(&descendant).unwrap().parse().unwrap();
    peer.quit();
    assert_stopped(pid);
}

#[cfg(windows)]
#[test]
fn helper_crash_closes_job_and_stops_the_compiler_tree() {
    let temp = Temp::new();
    let root = sources(&temp);
    let out = temp.0.join("preview");
    let mut peer = Peer::new(&root, &out, compiler());
    peer.update(
        1,
        json!([{ "path":root.join("main.tex"), "text":"LOOP" }]),
        json!([]),
    );
    let parent = out.join("build/compiler.pid");
    wait_for_file(&parent);
    let parent: u32 = fs::read_to_string(parent).unwrap().parse().unwrap();
    let descendant: u32 = fs::read_to_string(out.join("build/descendant.pid"))
        .unwrap()
        .parse()
        .unwrap();
    peer.child.kill().unwrap();
    peer.child.wait().unwrap();
    assert_stopped(parent);
    assert_stopped(descendant);
}

fn compiler_runs(out: &Path) -> usize {
    fs::read_to_string(out.join("compiler-runs.txt"))
        .unwrap_or_default()
        .lines()
        .count()
}

#[test]
fn unchanged_references_reuse_auxiliaries() {
    let temp = Temp::new();
    let root = sources(&temp);
    let main = root.join("main.tex");
    let out = temp.0.join("preview");
    let mut peer = Peer::new(&root, &out, compiler());
    peer.update(
        1,
        json!([{ "path":main, "text":"LABELS first" }]),
        json!([]),
    );
    let first = peer.published(1);
    peer.release(&first);
    assert_eq!(compiler_runs(&out), 2, "a cold build reruns for references");
    peer.update(
        2,
        json!([{ "path":main, "text":"LABELS second" }]),
        json!([]),
    );
    assert!(body(&peer.published(2)).contains("LABELS second"));
    assert_eq!(compiler_runs(&out), 3, "an edit reuses the settled .aux");
    peer.quit();
}

/// R11W-05: one line that is not UTF-8 does not empty the log.
/// R18W-02: a command being typed must not turn every reference into `??`.
#[test]
fn a_recoverable_error_does_not_stop_the_reruns() {
    let temp = Temp::new();
    let root = sources(&temp);
    fs::write(root.join("main.tex"), "LABELS ERROR_PDF").unwrap();
    let mut peer = Peer::new(&root, &temp.0.join("preview"), compiler());
    peer.update(1, json!([]), json!([]));
    assert_eq!(peer.published(1)["errors"], 1);
    assert_eq!(compiler_runs(&peer.out), 2);
    peer.quit();
}

/// R18W-03, with Biber's output; CI has no Biber.
#[test]
fn a_supplied_bbl_is_used_while_biber_finds_no_database() {
    let temp = Temp::new();
    let root = sources(&temp);
    fs::write(root.join("main.tex"), "BIBLATEX").unwrap();
    fs::write(root.join("main.bbl"), "supplied").unwrap();
    let mut peer = Peer::from_path(&root, &temp.0.join("preview"), &tex_tools(&temp), Some("pdflatex"));
    let mut generation = 0;
    for database in [None, Some("entry"), None] {
        match database {
            Some(text) => fs::write(root.join("refs.bib"), text).unwrap(),
            None => drop(fs::remove_file(root.join("refs.bib"))),
        }
        generation += 1;
        let body = published_body(&mut peer, generation, json!([]), json!([]));
        assert!(body.contains(if database.is_some() { "biber:entry" } else { "supplied" }), "{database:?}: {body}");
    }
    peer.quit();
}

#[test]
fn a_log_that_is_not_utf8_still_reruns_and_reports_errors() {
    let temp = Temp::new();
    let root = sources(&temp);
    let main = root.join("main.tex");
    let out = temp.0.join("preview");
    let mut peer = Peer::new(&root, &out, compiler());
    published_body(&mut peer, 1, json!([{ "path":main, "text":"LABELS OVERFULL" }]), json!([]));
    assert_eq!(compiler_runs(&out), 2, "the references settle in a second pass");
    peer.update(2, json!([{ "path":main, "text":"LABELS OVERFULL ERROR_PDF" }]), json!([]));
    let errors = peer.published(2);
    assert_eq!(errors["errors"], 1);
    assert!(fs::read_to_string(errors["log"].as_str().unwrap()).unwrap().contains("Undefined control sequence"));
    peer.release(&errors);
    peer.quit();
}

/// Makes `path` unreadable for the helper until the guard goes: opened
/// without sharing, as Word holds its files, or without permission. None
/// where this user reads it anyway.
fn unreadable(path: &Path) -> Option<impl Drop> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        struct Held(#[allow(dead_code)] fs::File);
        impl Drop for Held {
            fn drop(&mut self) {}
        }
        Some(Held(fs::OpenOptions::new().read(true).share_mode(0).open(path).unwrap()))
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        struct Held(PathBuf, fs::Permissions);
        impl Drop for Held {
            fn drop(&mut self) {
                fs::set_permissions(&self.0, self.1.clone()).unwrap();
            }
        }
        let held = Held(path.to_path_buf(), fs::metadata(path).unwrap().permissions());
        fs::set_permissions(path, fs::Permissions::from_mode(0)).unwrap();
        let readable = if path.is_dir() { fs::read_dir(path).is_ok() } else { fs::File::open(path).is_ok() };
        (!readable).then_some(held)
    }
}

/// R11W-06: a file another program holds open stops no update.
#[test]
fn a_file_or_folder_that_cannot_be_read_is_left_out() {
    let temp = Temp::new();
    let root = sources(&temp);
    let chapter = root.join("chapter.tex");
    let letter = root.join("~$cover letter.docx");
    fs::write(&letter, "lock").unwrap();
    let Some(held_letter) = unreadable(&letter) else { return };
    #[cfg(unix)]
    let _held_folder = {
        fs::create_dir(root.join("System Volume Information")).unwrap();
        unreadable(&root.join("System Volume Information"))
    };
    let mut peer = Peer::new(&root, &temp.0.join("preview"), compiler());
    assert!(published_body(&mut peer, 1, json!([]), json!([])).contains("disk chapter"));
    // One TeX does need is reported by TeX, and is back once it is readable.
    fs::write(&chapter, "a longer chapter").unwrap();
    let held_chapter = unreadable(&chapter);
    peer.update(2, json!([]), json!([]));
    let failed = peer.event();
    assert_eq!((&failed["event"], &failed["code"]), (&json!("failed"), &json!("crashed")), "{failed}");
    drop((held_chapter, held_letter));
    assert!(published_body(&mut peer, 3, json!([]), json!([])).contains("a longer chapter"));
    peer.quit();
}

#[test]
fn auxiliaries_of_another_engine_are_never_reused() {
    let temp = Temp::new();
    let root = sources(&temp);
    let bin = tex_tools(&temp);
    let main = root.join("main.tex");
    let out = temp.0.join("preview");
    let mut peer = Peer::from_path(&root, &out, &bin, None);
    peer.update(1, json!([{ "path":main, "text":"% !TEX program = pdflatex\nLABELS" }]), json!([]));
    let first = peer.published(1);
    peer.release(&first);
    assert_eq!(compiler_runs(&out), 2);
    peer.update(2, json!([{ "path":main, "text":"LABELS xelatex" }]), json!([]));
    let second = peer.published(2);
    assert_eq!(second["errors"], 0, "{}", body(&second));
    assert!(body(&second).contains("engine=xelatex"));
    assert_eq!(compiler_runs(&out), 4, "an engine change starts cold");
    peer.quit();
}

#[test]
fn warm_pass_that_fails_is_redone_cold() {
    let temp = Temp::new();
    let root = sources(&temp);
    let main = root.join("main.tex");
    let out = temp.0.join("preview");
    let mut peer = Peer::new(&root, &out, compiler());
    peer.update(1, json!([{ "path":main, "text":"LABELS PKG" }]), json!([]));
    let first = peer.published(1);
    peer.release(&first);
    // The removed package's .aux lines break the warm pass; cold is clean.
    peer.update(2, json!([{ "path":main, "text":"LABELS" }]), json!([]));
    let second = peer.published(2);
    assert_eq!(second["errors"], 0, "{}", body(&second));
    assert_eq!(compiler_runs(&out), 5);
    peer.quit();
}

#[test]
fn dropped_biblatex_does_not_run_biber_on_a_warm_pass() {
    let temp = Temp::new();
    let root = sources(&temp);
    let bin = tex_tools(&temp);
    let main = root.join("main.tex");
    let out = temp.0.join("preview");
    fs::write(root.join("refs.bib"), "saved entry").unwrap();
    let mut peer = Peer::from_path(&root, &out, &bin, None);
    peer.update(1, json!([{ "path":main, "text":"BIBLATEX" }]), json!([]));
    let first = peer.published(1);
    peer.release(&first);
    assert_eq!(compiler_runs(&out), 2);
    peer.update(2, json!([{ "path":main, "text":"plain" }]), json!([]));
    peer.published(2);
    assert_eq!(compiler_runs(&out), 3, "a stale .bcf must not start biber");
    peer.quit();
}

#[test]
fn stale_output_is_never_republished_and_failure_restarts_cold() {
    let temp = Temp::new();
    let root = sources(&temp);
    let main = root.join("main.tex");
    let out = temp.0.join("preview");
    let mut peer = Peer::new(&root, &out, compiler());
    peer.update(
        1,
        json!([{ "path":main, "text":"LABELS first" }]),
        json!([]),
    );
    let first = peer.published(1);
    peer.release(&first);
    // The compiler dies without a log or PDF: generation 1's must not stand in.
    peer.update(2, json!([{ "path":main, "text":"NOLOG" }]), json!([]));
    let failed = peer.event();
    assert_eq!(failed["event"], "failed", "{failed}");
    assert_eq!(failed["generation"], 2);
    peer.update(
        3,
        json!([{ "path":main, "text":"LABELS third" }]),
        json!([]),
    );
    assert!(body(&peer.published(3)).contains("LABELS third"));
    assert_eq!(
        compiler_runs(&out),
        6,
        "the failed warm pass is redone cold and leaves no reusable .aux"
    );
    peer.quit();
}

#[test]
fn invalid_override_cannot_modify_outside_project_and_can_recover() {
    let temp = Temp::new();
    let root = sources(&temp);
    let outside = temp.0.join("outside.tex");
    fs::write(&outside, "protected").unwrap();
    let mut peer = Peer::new(&root, &temp.0.join("preview"), compiler());
    peer.update(
        1,
        json!([{ "path":outside, "text":"overwrite" }]),
        json!([]),
    );
    assert_eq!(peer.event()["event"], "error");
    assert_eq!(fs::read_to_string(outside).unwrap(), "protected");
    peer.update(2, json!([]), json!([]));
    peer.published(2);
    peer.quit();
}

fn published_body(peer: &mut Peer, generation: u64, files: Value, closed: Value) -> String {
    peer.update(generation, files, closed);
    let publication = peer.published(generation);
    let text = body(&publication);
    peer.release(&publication);
    text
}

#[test]
fn names_that_change_between_file_and_directory_keep_publishing() {
    let temp = Temp::new();
    let root = sources(&temp);
    let chapter = root.join("chapter.tex");
    let renamed = root.join("Chapter.tex");
    fs::write(root.join("main.tex"), "main without includes").unwrap();
    let nest = |path: &Path| {
        fs::create_dir_all(path.join("deep")).unwrap();
        fs::write(path.join("deep").join("x.tex"), "nested").unwrap();
    };
    let mut peer = Peer::new(&root, &temp.0.join("preview"), compiler());
    assert!(published_body(&mut peer, 1, json!([]), json!([])).contains("disk chapter"));

    fs::remove_file(&chapter).unwrap();
    nest(&chapter);
    assert!(!published_body(&mut peer, 2, json!([]), json!([])).contains("disk chapter"));

    fs::remove_dir_all(&chapter).unwrap();
    fs::write(&chapter, "file again").unwrap();
    assert!(published_body(&mut peer, 3, json!([]), json!([])).contains("file again"));

    // NTFS resolves the compiler's chapter.tex to Chapter.tex.
    fs::rename(&chapter, &renamed).unwrap();
    assert_eq!(
        published_body(&mut peer, 4, json!([]), json!([])).contains("file again"),
        cfg!(windows)
    );

    fs::remove_file(&renamed).unwrap();
    nest(&chapter);
    assert!(!published_body(&mut peer, 5, json!([]), json!([])).contains("file again"));

    fs::remove_dir_all(&chapter).unwrap();
    let buffer = json!([{ "path":chapter, "text":"unsaved chapter" }]);
    assert!(published_body(&mut peer, 6, buffer, json!([])).contains("unsaved chapter"));
    assert!(!published_body(&mut peer, 7, json!([]), json!([chapter])).contains("unsaved"));
    peer.quit();
}

#[cfg(unix)]
#[test]
fn a_folder_replaced_by_symlinks_follows_the_link_kind() {
    let temp = Temp::new();
    let root = sources(&temp);
    let chapter = root.join("chapter.tex");
    let target = root.join("linked.tex");
    let folder = root.join("elsewhere");
    fs::write(root.join("main.tex"), "main without includes").unwrap();
    fs::write(&target, "linked chapter").unwrap();
    fs::create_dir(&folder).unwrap();
    fs::remove_file(&chapter).unwrap();
    fs::create_dir(&chapter).unwrap();
    let mut peer = Peer::new(&root, &temp.0.join("preview"), compiler());
    published_body(&mut peer, 1, json!([]), json!([]));

    fs::remove_dir(&chapter).unwrap();
    std::os::unix::fs::symlink(&target, &chapter).unwrap();
    assert!(published_body(&mut peer, 2, json!([]), json!([])).contains("linked chapter"));

    // A directory link is not traversed, so the name leaves the snapshot.
    fs::remove_file(&chapter).unwrap();
    std::os::unix::fs::symlink(&folder, &chapter).unwrap();
    assert!(!published_body(&mut peer, 3, json!([]), json!([])).contains("linked chapter"));
    peer.quit();
}

#[cfg(unix)]
#[test]
fn file_symlink_alias_uses_canonical_buffer_override_and_closes_to_disk() {
    let temp = Temp::new();
    let root = sources(&temp);
    let target = root.join("canonical.tex");
    let alias = root.join("chapter.tex");
    fs::rename(&alias, &target).unwrap();
    std::os::unix::fs::symlink(&target, &alias).unwrap();
    let mut peer = Peer::new(&root, &temp.0.join("preview"), compiler());
    peer.update(
        1,
        json!([{ "path":alias, "text":"symlink draft" }]),
        json!([]),
    );
    let first = peer.published(1);
    assert!(body(&first).contains("symlink draft"));
    assert_eq!(fs::read_to_string(&target).unwrap(), "disk chapter");
    peer.release(&first);
    peer.update(2, json!([]), json!([alias]));
    assert!(body(&peer.published(2)).contains("disk chapter"));
    peer.quit();
}

#[test]
fn subdirectory_includes_mirror_directories_into_build_on_cold_and_warm_passes() {
    let temp = Temp::new();
    let root = sources(&temp);
    fs::create_dir_all(root.join("chapters")).unwrap();
    fs::write(root.join("chapters/intro.tex"), "Intro\n").unwrap();
    fs::write(root.join("main.tex"), "SUBINCLUDE\n").unwrap();
    let mut peer = Peer::new(&root, &temp.0.join("preview"), compiler());
    peer.update(1, json!([]), json!([]));
    let first = peer.published(1);
    assert_eq!(first["errors"], 0, "{first}");
    peer.release(&first);
    // A second pass stays warm and must also tolerate a newly added directory.
    fs::create_dir_all(root.join("appendix")).unwrap();
    fs::write(root.join("appendix/a.tex"), "App\n").unwrap();
    peer.update(2, json!([{ "path": root.join("main.tex"), "text": "SUBINCLUDE updated\n" }]), json!([]));
    let second = peer.published(2);
    assert_eq!(second["errors"], 0, "{second}");
    assert!(peer.out.join("build/appendix").is_dir());
    peer.quit();
}

#[test]
fn nested_main_runs_from_its_folder_and_resolves_parent_inputs_and_synctex() {
    let temp = Temp::new();
    let root = sources(&temp);
    fs::create_dir_all(root.join("tex/chapters")).unwrap();
    fs::write(root.join("preamble.tex"), "PREAMBLE_OK").unwrap();
    fs::write(root.join("tex/chapter.tex"), "CH").unwrap();
    fs::write(root.join("tex/chapters/intro.tex"), "INTRO").unwrap();
    fs::write(root.join("tex/main.tex"), "PARENTINPUT SUBINCLUDE\n").unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_pitex-preview"));
    command.arg("--engine").arg(compiler());
    let mut peer = Peer::spawn_main(&root, "tex/main.tex", &temp.0.join("preview"), command);
    peer.update(1, json!([]), json!([]));
    let published = peer.published(1);
    assert_eq!(published["errors"], 0, "{published}");
    assert!(body(&published).contains("PREAMBLE_OK"));
    let sync = fs::read_to_string(published["synctex"].as_str().unwrap()).unwrap();
    assert!(sync.contains(&root.join("preamble.tex").to_string_lossy().replace('\\', "/")), "{sync}");
    assert!(sync.contains(&root.join("tex/main.tex").to_string_lossy().replace('\\', "/")), "{sync}");
    peer.quit();
}

#[test]
fn updated_disk_file_overwrites_snapshot_target_even_if_previous_copy_was_readonly() {
    let temp = Temp::new();
    let root = sources(&temp);
    let data = root.join("data.tex");
    fs::write(&data, "v1").unwrap();
    fs::write(root.join("main.tex"), "ok").unwrap();
    let mut peer = Peer::new(&root, &temp.0.join("preview"), compiler());
    peer.update(1, json!([]), json!([]));
    let first = peer.published(1);
    peer.release(&first);
    // Simulate a read-only source file whose disk contents then change.
    let snap_data = peer.out.join("sources/data.tex");
    let mut perms = fs::metadata(&snap_data).unwrap().permissions();
    perms.set_readonly(true);
    let _ = fs::set_permissions(&snap_data, perms);
    // Ensure disk stamp changes (size differs).
    fs::write(&data, "v2-longer").unwrap();
    peer.update(2, json!([]), json!([]));
    let second = peer.published(2);
    assert_eq!(second["errors"], 0, "{second}");
    assert_eq!(fs::read_to_string(&snap_data).unwrap(), "v2-longer");
    peer.quit();
}

#[test]
#[ignore = "requires an installed XeLaTeX distribution"]
fn real_tex() {
    let temp = Temp::new();
    let root = sources(&temp);
    fs::write(root.join("main.tex"), "\\documentclass{article}\n\\begin{document}\n\\input{chapter}\nSee section~\\ref{draft}.\n\\section{Draft}\\label{draft}\n\\end{document}\n").unwrap();
    fs::write(root.join("chapter.tex"), "Saved chapter text.\n").unwrap();
    let mut peer = Peer::new(&root, &temp.0.join("preview"), Path::new("xelatex"));
    peer.update(
        1,
        json!([{ "path":root.join("chapter.tex"), "text":"Unsaved chapter preview.\n" }]),
        json!([]),
    );
    let first = peer.published(1);
    assert_eq!(first["errors"], 0, "{first}");
    let bytes = fs::read(first["pdf"].as_str().unwrap()).unwrap();
    assert!(bytes.starts_with(b"%PDF"));
    let sync = fs::read_to_string(first["synctex"].as_str().unwrap()).unwrap();
    assert!(
        sync.contains(&root.to_string_lossy().replace('\\', "/")),
        "{sync}"
    );
    assert!(sync.contains("chapter.tex"));
    assert_eq!(
        fs::read_to_string(root.join("chapter.tex")).unwrap(),
        "Saved chapter text.\n"
    );
    assert!(!root.join("main.aux").exists());
    verify_native_synctex(&root, &first);
    peer.release(&first);
    peer.update(2, json!([]), json!([root.join("chapter.tex")]));
    let second = peer.published(2);
    assert_eq!(second["errors"], 0);
    eprintln!(
        "real_tex elapsed_ms first={} second={}",
        first["elapsed_ms"], second["elapsed_ms"]
    );
    peer.quit();
}

#[test]
#[ignore = "requires an installed pdfLaTeX and BibTeX"]
fn real_tex_pdflatex_bibliography() {
    // R11L-113: the second name looks like an option to both tools.
    for stem in ["main", "-draft"] {
        let temp = Temp::new();
        let root = sources(&temp);
        let main = format!("{stem}.tex");
        fs::write(root.join(&main), "% !TEX program = pdflatex\n\\documentclass{article}\n\\begin{document}\nSee \\cite{knuth}.\n\\bibliographystyle{plain}\n\\bibliography{refs}\n\\end{document}\n").unwrap();
        // The entry exists only in the unsaved buffer.
        let bib = "@book{knuth, author={Donald Knuth}, title={The {\\TeX}book}, year={1984}}\n";
        let mut peer = Peer::spawn_main(&root, &main, &temp.0.join("preview"), Command::new(env!("CARGO_BIN_EXE_pitex-preview")));
        peer.update(1, json!([{ "path":root.join("refs.bib"), "text":bib }]), json!([]));
        let published = peer.published(1);
        let log = fs::read_to_string(published["log"].as_str().unwrap()).unwrap();
        assert!(log.starts_with("This is pdfTeX"), "{log}");
        let build = peer.out.join("build");
        let tool = fs::read_to_string(build.join("bibliography-output.log")).unwrap_or_default();
        let blg = fs::read_to_string(build.join(format!("{stem}.blg"))).unwrap_or_default();
        assert!(!log.contains("undefined"), "{log}\n--- bibtex\n{tool}\n--- blg\n{blg}");
        assert_eq!(published["errors"], 0, "{published}");
        let sync = fs::read_to_string(published["synctex"].as_str().unwrap()).unwrap();
        assert!(sync.contains(&root.join(&main).to_string_lossy().replace('\\', "/")), "{sync}");
        assert!(!root.join("refs.bib").exists());
        peer.quit();
    }
}

/// The `.bbl` BibTeX made for each update of `main`, whose citations must resolve.
fn real_bibliographies(root: &Path, out: &Path, main: &str, updates: &[&str]) -> Vec<String> {
    let mut peer = Peer::spawn_main(root, main, out, Command::new(env!("CARGO_BIN_EXE_pitex-preview")));
    let mut made = Vec::new();
    for (generation, text) in (1..).zip(updates) {
        peer.update(generation, json!([{ "path":root.join(main), "text":text }]), json!([]));
        let published = peer.published(generation);
        let build = peer.out.join("build");
        let log = fs::read_to_string(published["log"].as_str().unwrap()).unwrap();
        let tool = fs::read_to_string(build.join("bibliography-output.log")).unwrap_or_default();
        assert!(!log.contains("undefined"), "{main}: {log}\n--- bibtex\n{tool}");
        assert_eq!(published["errors"], 0, "{published}");
        made.push(fs::read_to_string(build.join(Path::new(main).with_extension("bbl").file_name().unwrap())).unwrap());
        peer.release(&published);
    }
    peer.quit();
    made
}

fn cited(title: &str) -> String {
    format!("@book{{knuth, author={{Donald Knuth}}, title={{{title}}}, publisher={{AW}}, year={{1984}}}}\n")
}

/// R16W-08, R16W-09: each database path means what it means in the paper's folder.
#[test]
#[ignore = "requires an installed pdfLaTeX and BibTeX"]
fn real_tex_bibliography_paths_resolve_from_the_papers_folder() {
    for (folder, database, title) in [
        ("paper", "refs", "Sibling"),
        ("paper", "./refs", "Sibling"),
        ("paper", "../refs", "Root"),
        ("논문", "refs", "Sibling"),
        ("draft;2026", "refs", "Sibling"),
    ] {
        let temp = Temp::new();
        let root = sources(&temp);
        fs::create_dir(root.join(folder)).unwrap();
        fs::write(root.join("refs.bib"), cited("Root")).unwrap();
        fs::write(root.join(folder).join("refs.bib"), cited("Sibling")).unwrap();
        let main = format!("{folder}/main.tex");
        let text = format!("% !TEX program = pdflatex\n\\documentclass{{article}}\n\\begin{{document}}\nSee \\cite{{knuth}}.\n\\bibliographystyle{{plain}}\n\\bibliography{{{database}}}\n\\end{{document}}\n");
        fs::write(root.join(&main), &text).unwrap();
        for bbl in real_bibliographies(&root, &temp.0.join("preview"), &main, &[&text, &text]) {
            assert!(bbl.contains(title), "{folder} {database}: {bbl}");
        }
    }
}

/// R16W-10: `\bibdata` is in the chapter's `.aux` when the chapter has the bibliography.
#[test]
#[ignore = "requires an installed pdfLaTeX and BibTeX"]
fn real_tex_bibliography_inside_an_included_chapter() {
    let temp = Temp::new();
    let root = sources(&temp);
    fs::create_dir(root.join("chapters")).unwrap();
    fs::write(root.join("refs.bib"), cited("Included")).unwrap();
    fs::write(root.join("chapters/intro.tex"), "See \\cite{knuth}.\n").unwrap();
    fs::write(root.join("chapters/references.tex"), "\\bibliographystyle{plain}\n\\bibliography{refs}\n").unwrap();
    let text = "% !TEX program = pdflatex\n\\documentclass{article}\n\\begin{document}\n\\include{chapters/intro}\n\\include{chapters/references}\n\\end{document}\n";
    // One session each: a bibliography left from the other spelling would hide a failure.
    for (out, text) in [("plain", text), ("dotted", &text.replace("{chapters", "{./chapters"))] {
        for bbl in real_bibliographies(&root, &temp.0.join(out), "main.tex", &[text, text]) {
            assert!(bbl.contains("Included"), "{out}: {bbl}");
        }
    }
}

/// REVTeX writes its footnotes to `\jobname Notes.bib` on every pass. The one an
/// ordinary build left beside the paper is older.
#[test]
#[ignore = "requires an installed pdfLaTeX and BibTeX"]
fn real_tex_bibliography_the_paper_writes_wins_over_an_old_copy() {
    let temp = Temp::new();
    let root = sources(&temp);
    fs::write(root.join("mainNotes.bib"), cited("Stale")).unwrap();
    let text = |title: &str| {
        format!("% !TEX program = pdflatex\n\\documentclass{{article}}\n\\newwrite\\notes\n\\immediate\\openout\\notes=\\jobname Notes.bib\n\\immediate\\write\\notes{{{}}}\n\\immediate\\closeout\\notes\n\\begin{{document}}\nSee \\cite{{knuth}}.\n\\bibliographystyle{{plain}}\n\\bibliography{{\\jobname Notes}}\n\\end{{document}}\n", cited(title).trim())
    };
    let made = real_bibliographies(&root, &temp.0.join("preview"), "main.tex", &[&text("First"), &text("Second")]);
    assert!(made[0].contains("First") && made[1].contains("Second"), "{made:?}");
    assert_eq!(fs::read_to_string(root.join("mainNotes.bib")).unwrap(), cited("Stale"));
}

/// A database only an earlier generation wrote no longer hides the project's.
#[test]
#[ignore = "requires an installed pdfLaTeX and BibTeX"]
fn real_tex_bibliography_moved_out_of_the_paper_comes_from_the_project() {
    let temp = Temp::new();
    let root = sources(&temp);
    // The project's copy is under another folder, so LaTeX still writes its own.
    fs::create_dir(root.join("tex")).unwrap();
    let paper = "\\documentclass{article}\n\\begin{document}\nSee \\cite{knuth}.\n\\bibliographystyle{plain}\n\\bibliography{refs}\n\\end{document}\n";
    let embedded = |title: &str| format!("% !TEX program = pdflatex\n\\begin{{filecontents*}}[overwrite]{{refs.bib}}\n{}\\end{{filecontents*}}\n{paper}", cited(title));
    fs::write(root.join("refs.bib"), cited("Project")).unwrap();
    fs::write(root.join("tex/main.tex"), "").unwrap();
    let made = real_bibliographies(&root, &temp.0.join("preview"), "tex/main.tex",
        &[&embedded("First"), &embedded("Second"), &format!("% !TEX program = pdflatex\n{paper}")]);
    assert!(made[0].contains("First") && made[1].contains("Second") && made[2].contains("Project"), "{made:?}");
}

/// The event for `text` in `main`, and the log of its last pass.
fn real_pass(peer: &mut Peer, generation: u64, main: &Path, text: &str) -> (Value, String) {
    peer.update(generation, json!([{ "path":main, "text":text }]), json!([]));
    let event = peer.event();
    if event["event"] == "failed" {
        let log = event["log_tail"].as_str().unwrap().to_owned();
        return (event, log);
    }
    assert_eq!(event["generation"], generation, "{event}");
    // The helper deletes the publication once it is released.
    assert!(Path::new(event["synctex"].as_str().unwrap()).is_file(), "{event}");
    peer.release(&event);
    let log_bytes = fs::read(peer.out.join("build").join(main.file_name().unwrap()).with_extension("log")).unwrap();
    let log = String::from_utf8_lossy(&log_bytes).into_owned();
    (event, log)
}

fn pdflatex(preamble: &str, body: &str) -> String {
    format!("% !TEX program = pdflatex\n{preamble}\n\\documentclass{{article}}\n\\begin{{document}}\nText.\n{body}\n\\end{{document}}\n")
}

/// R18W-02: numbers and citations stay while a command is only half typed.
#[test]
#[ignore = "requires an installed pdfLaTeX and BibTeX"]
fn real_tex_recoverable_error_keeps_references_and_citations() {
    let temp = Temp::new();
    let root = sources(&temp);
    let main = root.join("main.tex");
    fs::write(root.join("refs.bib"), cited("TeXbook")).unwrap();
    let text = |typed: &str| pdflatex("", &format!("\\section{{S}}\\label{{s}} \\ref{{s}} \\cite{{knuth}} {typed}\\bibliographystyle{{plain}}\\bibliography{{refs}}"));
    let mut peer = Peer::spawn_main(&root, "main.tex", &temp.0.join("preview"), Command::new(env!("CARGO_BIN_EXE_pitex-preview")));
    for (generation, typed) in (1..).zip(["", "\\bogus ", "\\bogus more ", ""]) {
        let (event, log) = real_pass(&mut peer, generation, &main, &text(typed));
        assert_eq!(event["errors"], u64::from(!typed.is_empty()), "{event}");
        assert!(!log.contains("undefined on"), "{typed}: {log}");
    }
    peer.quit();
}

/// R18W-03: a paper sent with its `.bbl` and no database, as arXiv sources are.
#[test]
#[ignore = "requires an installed pdfLaTeX and BibTeX"]
fn real_tex_bibliography_supplied_with_the_paper_is_used_without_its_database() {
    let cite = "\\bibliographystyle{plain}\\bibliography{refs}";
    let plain = pdflatex("", &format!("\\cite{{knuth}} {cite}"));
    let chapter = pdflatex("", "\\include{chapters/references}");
    // REVTeX's own database is always there and holds no reference.
    let notes = plain.replace("{refs}", "{mainNotes,refs}").replace("\\begin{document}", "\\newwrite\\n\\immediate\\openout\\n=\\jobname Notes.bib\\immediate\\write\\n{@book{note, title={Note}}}\\immediate\\closeout\\n\\begin{document}");
    let other = plain.replace("{refs}", "{other,refs}");
    for (folder, text, supplied) in [("", &plain, true), ("tex", &plain, true), ("", &chapter, true), ("", &notes, true), ("", &other, false)] {
        let temp = Temp::new();
        let root = sources(&temp);
        let paper = root.join(folder);
        fs::create_dir_all(paper.join("chapters")).unwrap();
        fs::write(paper.join("chapters/references.tex"), format!("\\cite{{knuth}} {cite}\n")).unwrap();
        fs::write(paper.join("other.bib"), cited("Other")).unwrap();
        fs::write(paper.join("main.bbl"), "\\begin{thebibliography}{1}\n\\bibitem{knuth} \\typeout{SUPPLIED}Handmade.\n\\end{thebibliography}\n").unwrap();
        fs::write(paper.join("main.tex"), text).unwrap();
        let main = Path::new(folder).join("main.tex");
        let mut peer = Peer::spawn_main(&root, main.to_str().unwrap(), &temp.0.join("preview"), Command::new(env!("CARGO_BIN_EXE_pitex-preview")));
        for (generation, database) in (1..).zip([false, false, true, false]) {
            if database {
                fs::write(paper.join("refs.bib"), cited("Database")).unwrap();
            } else {
                let _ = fs::remove_file(paper.join("refs.bib"));
            }
            let (event, log) = real_pass(&mut peer, generation, &paper.join("main.tex"), text);
            assert_eq!(event["errors"], 0, "{event}");
            assert_eq!(log.contains("SUPPLIED"), supplied && !database, "{folder} {generation} {text}: {log}");
            assert!(!log.contains("undefined on"), "{folder} {generation} {text}: {log}");
            let build = peer.out.join("build");
            assert_eq!(fs::read_to_string(build.join("bibliography-output.log")).unwrap().contains("couldn't open database file"), !database);
            if database {
                let bbl = fs::read_to_string(build.join("main.bbl")).unwrap();
                assert!(bbl.contains(if supplied { "Database" } else { "Other" }), "{bbl}");
            }
        }
        peer.quit();
    }
}

/// R18W-06: an old copy of an installed file in another folder is not the paper's,
/// and a file the paper's own build does not find is missing here too.
#[test]
#[ignore = "requires an installed pdfLaTeX"]
fn real_tex_other_folders_are_not_searched() {
    let temp = Temp::new();
    let root = sources(&temp);
    fs::create_dir_all(root.join("old/deep")).unwrap();
    fs::create_dir_all(root.join("tex")).unwrap();
    // An environment variable reaches Windows TeX in the ANSI code page.
    let user = Temp(std::env::temp_dir().join(format!("pitex-preview-user-{}", std::process::id())));
    fs::create_dir_all(&user.0).unwrap();
    let mark = |name: &str| format!("\\typeout{{READ {name}}}\n");
    fs::write(root.join("old/article.cls"), format!("\\ProvidesClass{{article}}\\LoadClass{{report}}{}", mark("old class"))).unwrap();
    fs::write(root.join("old/ifthen.sty"), mark("old package")).unwrap();
    fs::write(root.join("old/deep/buriedonly.sty"), mark("buried")).unwrap();
    fs::write(root.join("rootonly.sty"), mark("root")).unwrap();
    fs::write(user.0.join("inherited.sty"), mark("inherited")).unwrap();
    for main in ["main.tex", "tex/main.tex"] {
        let folder = root.join(main).parent().unwrap().to_owned();
        fs::write(folder.join("alltt.sty"), mark("beside")).unwrap();
        let text = pdflatex("", "Text.").replace("\\begin{document}", "\\usepackage{ifthen,rootonly,inherited,alltt}\\IfFileExists{buriedonly.sty}{\\usepackage{buriedonly}}{}\\begin{document}");
        fs::write(root.join(main), &text).unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_pitex-preview"));
        command.env("TEXINPUTS", &user.0);
        let mut peer = Peer::spawn_main(&root, main, &temp.0.join(main.replace('/', "-")), command);
        let (event, log) = real_pass(&mut peer, 1, &root.join(main), &text);
        assert_eq!(event["errors"], 0, "{event}");
        let read: Vec<_> = log.lines().filter_map(|line| line.strip_prefix("READ ")).collect();
        assert_eq!(read, ["root", "inherited", "beside"], "{main}: {log}");
        peer.quit();
    }
}

/// The folders of `\\graphicspath` decide which figure is shown, not a file of the
/// same name in another folder. A nested paper still names files from the root.
#[test]
#[ignore = "requires an installed pdfLaTeX"]
fn real_tex_a_figure_comes_from_the_folder_the_paper_names() {
    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x01\0\0\0\x01\x08\0\0\0\0\x3a\x7e\x9b\x55\0\0\0\nIDAT\x78\x9c\x63\x60\0\0\0\x02\0\x01\x48\xaf\xa4\x71\0\0\0\0IEND\xae\x42\x60\x82";
    let temp = Temp::new();
    let root = sources(&temp);
    fs::create_dir(root.join("tex")).unwrap();
    for folder in ["aaa", "figures", "zzz"] {
        fs::create_dir(root.join(folder)).unwrap();
        fs::write(root.join(folder).join("plot.png"), PNG).unwrap();
    }
    fs::write(root.join("zzz/lost.png"), PNG).unwrap();
    for main in ["main.tex", "tex/main.tex"] {
        fs::write(root.join(main), "").unwrap();
        let mut peer = Peer::spawn_main(&root, main, &temp.0.join(main.replace('/', "-")), Command::new(env!("CARGO_BIN_EXE_pitex-preview")));
        let text = |name: &str| pdflatex("", &format!("\\includegraphics{{{name}}}")).replace("\\begin{document}", "\\usepackage{graphicx}\\graphicspath{{figures/}}\\begin{document}");
        for (generation, name) in [(1, "plot"), (2, "plot.png")] {
            let (event, log) = real_pass(&mut peer, generation, &root.join(main), &text(name));
            assert_eq!(event["errors"], 0, "{event}");
            assert!(log.contains("File: figures/plot.png"), "{main} {name}: {log}");
        }
        let (event, _) = real_pass(&mut peer, 3, &root.join(main), &text("lost"));
        assert!(event["first_error"].as_str().unwrap().contains("`lost' not found"), "{event}");
        peer.quit();
    }
}

/// `IEEEabrv.bib` of the distribution is found though the paper came without any
/// database. A database of the user's own TeX folders is used as before.
#[test]
#[ignore = "requires an installed pdfLaTeX and BibTeX"]
fn real_tex_bibliography_supplied_with_the_paper_survives_an_outside_database() {
    let user = Temp(std::env::temp_dir().join(format!("pitex-preview-bibinputs-{}", std::process::id())));
    fs::create_dir_all(&user.0).unwrap();
    fs::write(user.0.join("outside.bib"), cited("Outside")).unwrap();
    let text = |databases: &str| pdflatex("", &format!("\\cite{{knuth}} \\bibliographystyle{{plain}}\\bibliography{{{databases}}}"));
    let temp = Temp::new();
    let root = sources(&temp);
    // Not beside the paper: its own build finds neither.
    fs::create_dir(root.join("old")).unwrap();
    fs::write(root.join("old/refs.bib"), cited("Old")).unwrap();
    fs::write(root.join("old/plain.bst"), "").unwrap();
    let main = root.join("main.tex");
    let mut command = Command::new(env!("CARGO_BIN_EXE_pitex-preview"));
    command.env("BIBINPUTS", &user.0);
    let mut peer = Peer::spawn_main(&root, "main.tex", &temp.0.join("preview"), command);
    let supplied = "\\begin{thebibliography}{1}\n\\bibitem{knuth} \\typeout{SUPPLIED}Handmade.\n\\end{thebibliography}\n";
    for (generation, databases, bbl, expected) in [
        (1, "outside,refs", true, None),
        (2, "outside,./old/refs", true, Some("Outside")),
        (3, "outside,refs", true, None),
        (4, "outside", true, Some("Outside")),
        (5, "outside", false, Some("Outside")),
    ] {
        if bbl {
            fs::write(root.join("main.bbl"), supplied).unwrap();
        } else {
            fs::remove_file(root.join("main.bbl")).unwrap();
        }
        let (event, log) = real_pass(&mut peer, generation, &main, &text(databases));
        assert_eq!(event["errors"], 0, "{event}");
        assert!(!log.contains("undefined on"), "{databases}: {log}");
        assert_eq!(log.contains("SUPPLIED"), expected.is_none(), "{databases}: {log}");
        if let Some(title) = expected {
            assert!(fs::read_to_string(peer.out.join("build/main.bbl")).unwrap().contains(title));
        }
    }
    peer.quit();
}

fn eps(width: u32) -> String {
    format!("%!PS-Adobe-3.0 EPSF-3.0\n%%BoundingBox: 0 0 {width} 20\n%%EndComments\n0 0 {width} 20 rectfill\nshowpage\n%%EOF\n")
}

/// Whether this TeX converts an EPS figure at all: a small one may lack `epstopdf` or Ghostscript.
fn converts_eps() -> bool {
    let temp = Temp::new();
    fs::write(temp.0.join("fig.eps"), eps(10)).unwrap();
    fs::write(temp.0.join("main.tex"), "\\documentclass{article}\\usepackage{graphicx}\\begin{document}\\includegraphics{fig}\\end{document}").unwrap();
    let _ = Command::new("pdflatex").args(["-interaction=nonstopmode", "-shell-restricted", "main.tex"])
        .current_dir(&temp.0).stdout(Stdio::null()).status();
    let converts = temp.0.join("fig-eps-converted-to.pdf").is_file();
    if !converts {
        eprintln!("skipped: pdflatex converts no EPS figure here");
    }
    converts
}

/// `repstopdf` runs, writes only into the session, and follows every change of
/// the figure, also two in one second. No other command of the paper runs.
#[test]
#[ignore = "requires an installed pdfLaTeX"]
fn real_tex_eps_figures_are_converted_in_the_session() {
    if !converts_eps() {
        return;
    }
    for (main, option, figure) in [
        ("main.tex", "", "fig"),
        ("main.tex", "", "figs/fig"),
        ("tex/main.tex", "", "figs/fig.eps"),
        ("main.tex", "\\usepackage[outdir=./]{epstopdf}", "figs/fig"),
    ] {
        let temp = Temp::new();
        let root = sources(&temp);
        let paper = root.join(main).parent().unwrap().to_owned();
        fs::create_dir_all(paper.join("figs")).unwrap();
        let file = paper.join(figure).with_extension("eps");
        let text = |edit: u32| pdflatex(&format!("% edit {edit}"), &format!("\\immediate\\write18{{pdflatex -version > ran.txt}}\\sbox0{{\\includegraphics{{{figure}}}}}\\typeout{{WIDTH \\the\\wd0}}\\copy0"))
            .replace("\\begin{document}", &format!("\\usepackage{{graphicx}}{option}\\begin{{document}}"));
        fs::write(root.join(main), text(0)).unwrap();
        let names = || {
            let mut names: Vec<_> = [&root, &paper, &paper.join("figs")].into_iter()
                .flat_map(|folder| fs::read_dir(folder).unwrap().map(|entry| entry.unwrap().path())).collect();
            names.sort();
            names
        };
        let mut before = Vec::new();
        let mut peer = Peer::spawn_main(&root, main, &temp.0.join("preview"), Command::new(env!("CARGO_BIN_EXE_pitex-preview")));
        for (generation, width) in (1..).zip([100, 50, 80, 80, 30]) {
            fs::write(&file, eps(width)).unwrap();
            if before.is_empty() {
                before = names();
            }
            let (event, log) = real_pass(&mut peer, generation, &root.join(main), &text(generation as u32));
            assert_eq!(event["errors"], 0, "{event}: {log}");
            let shown: f64 = log.split("WIDTH ").nth(1).and_then(|rest| rest.split("pt").next()).unwrap().parse().unwrap();
            // The bounding box is in big points; Ghostscript may round it up.
            assert!((shown * 72.0 / 72.27 - f64::from(width)).abs() < 1.5, "{main} {figure} {generation}: {shown}, {width}: {log}");
        }
        assert_eq!(names(), before);
        let work = peer.out.join("sources").join(Path::new(main).parent().unwrap());
        assert!(!work.join("ran.txt").exists());
        peer.quit();
    }
}

/// R18W-07: LaTeX does not say that a contents list changed.
#[test]
#[ignore = "requires an installed pdfLaTeX"]
fn real_tex_contents_and_lists_show_the_newest_text() {
    let temp = Temp::new();
    let root = sources(&temp);
    let main = root.join("main.tex");
    let list = |name: &str| format!("\\let\\old{name}\\l@{name}\\def\\l@{name}#1#2{{\\typeout{{LISTED \\detokenize{{#1}}}}\\old{name}{{#1}}{{#2}}}}");
    let text = |body: &str| pdflatex("", &format!("\\makeatletter {}{}{}\\makeatother\n{body}", list("section"), list("figure"), list("table")));
    let mut peer = Peer::spawn_main(&root, "main.tex", &temp.0.join("preview"), Command::new(env!("CARGO_BIN_EXE_pitex-preview")));
    let mut generation = 0;
    for (body, listed) in [
        ("\\tableofcontents\\section{Alpha}", vec!["Alpha"]),
        ("\\tableofcontents\\section{Alpha}\\section{Beta}", vec!["Alpha", "Beta"]),
        ("\\tableofcontents\\section{Beta}", vec!["Beta"]),
        ("\\tableofcontents", vec![]),
        ("\\listoffigures\\begin{figure}x\\caption{Gamma}\\end{figure}", vec!["Gamma"]),
        ("\\listoftables\\begin{table}x\\caption{Delta}\\end{table}", vec!["Delta"]),
    ] {
        generation += 1;
        let (event, log) = real_pass(&mut peer, generation, &main, &text(body));
        assert_eq!(event["errors"], 0, "{event}");
        let shown: Vec<_> = log.lines().filter(|line| line.starts_with("LISTED ")).collect();
        assert_eq!(shown.len(), listed.len(), "{body}: {shown:?}");
        assert!(shown.iter().zip(&listed).all(|(shown, name)| shown.contains(name)), "{body}: {shown:?}");
    }
    peer.quit();
}

/// R18W-08: `\input{gen}` reads what this paper writes, and only while it writes it.
#[test]
#[ignore = "requires an installed pdfLaTeX"]
fn real_tex_generated_inputs_follow_their_writer() {
    for (main, name) in [("main.tex", "gen"), ("tex/main.tex", "gen"), ("tex/main.tex", "chapters/gen")] {
        let temp = Temp::new();
        let root = sources(&temp);
        fs::create_dir_all(root.join(main).parent().unwrap().join("chapters")).unwrap();
        fs::write(root.join(main), "").unwrap();
        let mut peer = Peer::spawn_main(&root, main, &temp.0.join("preview"), Command::new(env!("CARGO_BIN_EXE_pitex-preview")));
        let newwrite = |text: &str| pdflatex("", &format!("\\newwrite\\w\\immediate\\openout\\w={name}.tex \\immediate\\write\\w{{\\string\\typeout{{GEN {text}}}}}\\immediate\\closeout\\w\\input{{{name}}}"));
        let filecontents = |text: &str| pdflatex(&format!("\\begin{{filecontents*}}{{{name}.tex}}\n\\typeout{{GEN {text}}}\n\\end{{filecontents*}}"), &format!("\\input{{{name}}}"));
        // The writer is gone; an extension finds the output directory by itself.
        let gone = |input: &str| pdflatex("", &format!("\\InputIfFileExists{{{input}}}{{}}{{\\typeout{{GEN none}}}}"));
        let dotted = format!("{name}.tex");
        let mut generation = 0;
        for (text, expected) in [
            (newwrite("one"), "one"), (newwrite("two"), "two"), (gone(name), "none"),
            (filecontents("three"), "three"), (filecontents("four"), "four"), (gone(&dotted), "none"),
        ] {
            generation += 1;
            let (event, log) = real_pass(&mut peer, generation, &root.join(main), &text);
            assert_eq!(event["errors"], 0, "{event}");
            let read: Vec<_> = log.lines().filter_map(|line| line.strip_prefix("GEN ")).collect();
            assert_eq!(read, [expected], "{main} {name} {generation}: {log}");
        }
        peer.quit();
    }
}

/// R18W-08: a paper may read at the start what it writes at the end.
#[test]
#[ignore = "requires an installed pdfLaTeX"]
fn real_tex_input_written_after_it_is_read_shows_the_newest_text() {
    let temp = Temp::new();
    let root = sources(&temp);
    let main = root.join("main.tex");
    let mut peer = Peer::from_path(&root, &temp.0.join("preview"), Path::new(""), Some("pdflatex"));
    for (generation, total) in [(1, "1"), (2, "2"), (3, "2"), (4, "3")] {
        let text = pdflatex(&format!("% edit {generation}"), &format!("\\InputIfFileExists{{points.tex}}{{}}{{\\typeout{{TOTAL none}}}}x\\newwrite\\w\\immediate\\openout\\w=points.tex \\immediate\\write\\w{{\\string\\typeout{{TOTAL {total}}}}}\\immediate\\closeout\\w"));
        let (event, log) = real_pass(&mut peer, generation, &main, &text);
        assert_eq!(event["errors"], 0, "{event}");
        assert!(log.contains(&format!("\nTOTAL {total}")), "{generation}: {log}");
    }
    peer.quit();
}

/// R18W-02, R18W-07: a heading that breaks the pass reading its `.toc` leaves
/// the pass before to show, with the error.
#[test]
#[ignore = "requires an installed pdfLaTeX"]
fn real_tex_a_fatal_later_pass_keeps_the_finished_one() {
    let temp = Temp::new();
    let root = sources(&temp);
    let main = root.join("main.tex");
    let mut peer = Peer::from_path(&root, &temp.0.join("preview"), Path::new(""), Some("pdflatex"));
    for (generation, heading, broken) in [(1, "Fine", false), (2, "The \\string\\end\\ command", true), (3, "The \\string\\end\\ command", true), (4, "Fine", false)] {
        let (event, log) = real_pass(&mut peer, generation, &main, &pdflatex("", &format!("\\tableofcontents\\section{{{heading}}}text {generation}")));
        assert_eq!(event["event"], "published", "{event}");
        assert_eq!(event["errors"] != 0, broken, "{event}: {log}");
    }
    peer.quit();
}

/// R18W-09: the snapshot holds only the opened folder, and the error says so.
#[test]
#[ignore = "requires an installed pdfLaTeX"]
fn real_tex_input_above_the_opened_folder_is_explained() {
    let temp = Temp::new();
    let root = sources(&temp);
    fs::create_dir_all(root.join("paper")).unwrap();
    fs::create_dir_all(root.join("shared")).unwrap();
    fs::write(root.join("shared/m.tex"), "\\typeout{SHARED}\n").unwrap();
    let main = root.join("paper/main.tex");
    let text = pdflatex("", "\\input{../shared/m}");
    fs::write(&main, &text).unwrap();
    let helper = || Command::new(env!("CARGO_BIN_EXE_pitex-preview"));

    let mut peer = Peer::spawn_main(&root.join("paper"), "main.tex", &temp.0.join("folder"), helper());
    let (event, _) = real_pass(&mut peer, 1, &main, &text);
    assert_eq!(event["event"], "failed", "{event}");
    assert!(event["message"].as_str().unwrap().contains("Open the parent folder"), "{event}");
    let (event, _) = real_pass(&mut peer, 2, &main, &pdflatex("", "\\input{missing}"));
    assert!(!event["message"].as_str().unwrap().contains("parent folder"), "{event}");
    peer.quit();

    let mut peer = Peer::spawn_main(&root, "paper/main.tex", &temp.0.join("parent"), helper());
    let (event, log) = real_pass(&mut peer, 1, &main, &text);
    assert!(event["errors"] == 0 && log.contains("SHARED"), "{event}: {log}");
    peer.quit();
}

/// Query the published bytes through the installed native CLI. Metadata
/// string replacement alone does not prove forward/inverse navigation.
fn verify_native_synctex(root: &Path, publication: &Value) {
    let chapter = root.join("chapter.tex");
    let pdf = Path::new(publication["pdf"].as_str().unwrap());
    // A Korean Windows username can put TEMP itself under Unicode. Query
    // filenames are ASCII, but the real native tool must also tolerate a
    // Unicode current directory, using the production staging implementation.
    let query_parent = root.parent().unwrap().join("SyncTeX query 작업");
    fs::create_dir_all(&query_parent).unwrap();
    let workspace = cli_workspace::CliWorkspace::prepare_in(pdf, root, &query_parent)
        .expect("production native query workspace must prepare the original Unicode PDF");
    let input = workspace
        .input_alias(&chapter.to_string_lossy())
        .expect("production native query workspace must resolve the original Unicode source");
    let forward = Command::new("synctex")
        .args(["view", "-i"])
        .arg(format!("1:1:{input}"))
        .arg("-o")
        .arg(cli_workspace::PDF_FILE)
        .current_dir(workspace.directory())
        .output()
        .expect("native synctex tool must be installed for real_tex acceptance");
    let forward_text = workspace
        .restore(&String::from_utf8_lossy(&forward.stdout))
        .expect("production native query adapter must restore original PDF/source identities");
    assert!(
        forward.status.success(),
        "native synctex view failed for Unicode source/PDF paths:\n{forward_text}\n{}",
        String::from_utf8_lossy(&forward.stderr)
    );
    let field = |text: &str, name: &str| {
        text.lines()
            .find_map(|line| line.strip_prefix(&format!("{name}:")))
            .map(|value| value.trim().to_owned())
    };
    let page = field(&forward_text, "Page").unwrap_or_else(|| {
        panic!(
            "forward query must return a page for {} in {}:\n{forward_text}\n{}",
            chapter.display(),
            pdf.display(),
            String::from_utf8_lossy(&forward.stderr)
        )
    });
    let x = field(&forward_text, "x").expect("forward query must return x");
    let y = field(&forward_text, "y").expect("forward query must return y");
    let output =
        field(&forward_text, "Output").expect("forward query must identify the original PDF");
    assert_eq!(
        Path::new(&output).canonicalize().unwrap(),
        pdf.canonicalize().unwrap(),
        "forward query must retain the original Unicode publication PDF: {forward_text}"
    );
    assert_eq!(page.parse::<usize>().unwrap(), 1, "{forward_text}");
    assert!(x.parse::<f64>().unwrap().is_finite(), "{forward_text}");
    assert!(y.parse::<f64>().unwrap().is_finite(), "{forward_text}");

    let inverse = Command::new("synctex")
        .args(["edit", "-o"])
        .arg(format!("{page}:{x}:{y}:{}", cli_workspace::PDF_FILE))
        .current_dir(workspace.directory())
        .output()
        .expect("native synctex inverse query");
    let inverse_text = workspace
        .restore(&String::from_utf8_lossy(&inverse.stdout))
        .expect("production native query adapter must restore inverse source identity");
    assert!(
        inverse.status.success(),
        "native synctex edit failed:\n{inverse_text}\n{}",
        String::from_utf8_lossy(&inverse.stderr)
    );
    let input =
        field(&inverse_text, "Input").expect("inverse query must return the original source");
    assert_eq!(
        Path::new(&input)
            .canonicalize()
            .unwrap_or_else(|error| panic!(
                "inverse source {input:?} must exist: {error}; {inverse_text}"
            )),
        chapter.canonicalize().unwrap(),
        "inverse query must identify the original Unicode source: {inverse_text}"
    );
    assert_eq!(
        field(&inverse_text, "Line").as_deref(),
        Some("1"),
        "{inverse_text}"
    );
}

// FolderScanLimits.swift caps the app's walk at 50,000 names and 2,000
// directories; the snapshot copy also stops at 1 GiB of sources.
fn refused_then_recovers(root: &Path, out: &Path, undo: impl FnOnce()) {
    let mut peer = Peer::new(root, out, compiler());
    peer.update(1, json!([]), json!([]));
    let refused = peer.event();
    assert_eq!(refused["event"], "failed", "{refused}");
    assert_eq!(refused["generation"], 1);
    assert!(refused["message"].as_str().unwrap().contains("preview copies at most"), "{refused}");
    assert_eq!(compiler_runs(out), 0, "an oversized project never compiles");
    undo();
    peer.update(2, json!([]), json!([]));
    let recovered = peer.published(2);
    assert!(body(&recovered).contains("disk chapter"));
    peer.quit();
}

#[test]
fn oversized_source_bytes_are_refused() {
    let temp = Temp::new();
    let root = sources(&temp);
    let out = temp.0.join("preview");
    let big = root.join("video.bin");
    // Sparse: no 1 GiB write on the test machine, only on the old helper's copy.
    fs::File::create(&big).unwrap().set_len((1 << 30) + 1).unwrap();
    refused_then_recovers(&root, &out, || fs::remove_file(&big).unwrap());
    assert!(!out.join("sources").join("video.bin").exists());
}

#[test]
fn too_many_directories_are_refused() {
    let temp = Temp::new();
    let root = sources(&temp);
    let out = temp.0.join("preview");
    let tree = root.join("tree");
    for i in 0..2_000 {
        fs::create_dir_all(tree.join(i.to_string())).unwrap();
    }
    refused_then_recovers(&root, &out, || fs::remove_dir_all(&tree).unwrap());
}

#[test]
fn too_many_names_are_refused() {
    let temp = Temp::new();
    let root = sources(&temp);
    let out = temp.0.join("preview");
    let names = root.join("names");
    fs::create_dir(&names).unwrap();
    for i in 0..50_000 {
        fs::File::create(names.join(i.to_string())).unwrap();
    }
    refused_then_recovers(&root, &out, || fs::remove_dir_all(&names).unwrap());
}

fn count_lines(path: &Path) -> usize {
    fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .count()
}

/// R23P-03 / R23I-01 / R23P-01(c)+(d): warm edits preserve `build/*.ind` and
/// skip `makeindex` + pass 2 when `.idx` and style are unchanged, while editing
/// an index entry, editing `.ist`, switching to `xindy`, or removing `\makeindex`
/// updates/removes `.ind` immediately.
#[test]
fn warm_edits_preserve_and_cache_indices_and_invalidate_on_changes() {
    let temp = Temp::new();
    let root = sources(&temp);
    let bin = tex_tools(&temp);
    fs::copy(
        compiler(),
        bin.join("makeindex").with_extension(std::env::consts::EXE_EXTENSION),
    )
    .unwrap();
    let main = root.join("main.tex");
    let style = root.join("my.ist");
    fs::write(&style, "style_v1").unwrap();
    let out = temp.0.join("preview");
    let makeindex_log = out.join("makeindex-runs.txt");
    let mut peer = Peer::from_path(&root, &out, &bin, None);

    // Gen 1 (cold): runs pass 1 -> makeindex -> pass 2 (pass 2 hits cache).
    let g1 = published_body(
        &mut peer,
        1,
        json!([{ "path": main, "text": "MAKEINDEX:alpha INDSTYLE:my.ist body1" }]),
        json!([]),
    );
    assert!(g1.contains("IND=makeindex:my.ist=style_v1:\\indexentry{alpha}{1}"), "{g1}");
    assert_eq!(compiler_runs(&out), 2);
    assert_eq!(count_lines(&makeindex_log), 1);

    // Gen 2 (warm body-only edit): preserves build/main.ind, skips makeindex AND pass 2.
    let g2 = published_body(
        &mut peer,
        2,
        json!([{ "path": main, "text": "MAKEINDEX:alpha INDSTYLE:my.ist body2" }]),
        json!([]),
    );
    assert!(g2.contains("body2"), "{g2}");
    assert!(g2.contains("IND=makeindex:my.ist=style_v1:\\indexentry{alpha}{1}"), "{g2}");
    assert_eq!(compiler_runs(&out), 3, "warm body edit must compile in 1 pass");
    assert_eq!(count_lines(&makeindex_log), 1, "warm body edit must skip makeindex");

    // Gen 3 (warm index entry edit): invalidates cache -> runs makeindex + pass 2.
    let g3 = published_body(
        &mut peer,
        3,
        json!([{ "path": main, "text": "MAKEINDEX:alpha,beta INDSTYLE:my.ist body2" }]),
        json!([]),
    );
    assert!(g3.contains("IND=makeindex:my.ist=style_v1:\\indexentry{alpha,beta}{1}"), "{g3}");
    assert_eq!(compiler_runs(&out), 5);
    assert_eq!(count_lines(&makeindex_log), 2);

    // Gen 4 (warm edit of project-local .ist): invalidates cache -> runs makeindex + pass 2.
    let g4 = published_body(
        &mut peer,
        4,
        json!([{ "path": style, "text": "style_v2" }]),
        json!([]),
    );
    assert!(g4.contains("IND=makeindex:my.ist=style_v2:\\indexentry{alpha,beta}{1}"), "{g4}");
    assert_eq!(compiler_runs(&out), 7);
    assert_eq!(count_lines(&makeindex_log), 3);

    // Gen 5 (remove \makeindex): deletes stale build/main.ind and reruns pass 2 without makeindex.
    let g5 = published_body(
        &mut peer,
        5,
        json!([{ "path": main, "text": "plain body without index" }]),
        json!([]),
    );
    assert!(!g5.contains("IND=makeindex:"), "{g5}");
    assert_eq!(compiler_runs(&out), 9);
    assert_eq!(count_lines(&makeindex_log), 3);

    // Gen 6 (unsupported xindy processor): emits warning and does NOT spawn makeindex.
    peer.update(
        6,
        json!([{ "path": main, "text": "MAKEINDEX:gamma XINDY" }]),
        json!([]),
    );
    let g6 = peer.published(6);
    assert!(
        g6["warnings"]
            .as_str()
            .is_some_and(|w| w.contains("xindy")),
        "{g6}"
    );
    assert!(!body(&g6).contains("IND=makeindex:"), "{}", body(&g6));
    assert_eq!(count_lines(&makeindex_log), 3);
    peer.release(&g6);

    peer.quit();
}

/// R23I-02: warm body-only edits with BibTeX or Biber skip the bibliography tool
/// and pass 2 (1 compiler pass total), while adding a citation or modifying/deleting
/// `.bib` re-runs bibliography and updates immediately.
#[test]
fn warm_body_edits_skip_bibliography_and_pass_two_while_bib_changes_rerun() {
    for (mode, cite1, cite2, tool) in [
        ("bibtex", "CITE", "CITE2", "bibtex"),
        ("biber", "BIBLATEX", "BIBLATEX2", "biber"),
    ] {
        let temp = Temp::new();
        let root = sources(&temp);
        let bin = tex_tools(&temp);
        let main = root.join("main.tex");
        let bib = root.join("refs.bib");
        fs::write(&bib, "entry1").unwrap();
        let out = temp.0.join(format!("preview-{mode}"));
        let bib_log = out.join("bib-runs.txt");
        let mut peer = Peer::from_path(&root, &out, &bin, None);

        // Gen 1 (cold): pass 1 -> bib tool -> pass 2.
        let g1 = published_body(
            &mut peer,
            1,
            json!([{ "path": main, "text": format!("{cite1} body1") }]),
            json!([]),
        );
        assert!(g1.contains(&format!("{tool}:entry1")), "{mode}: {g1}");
        assert_eq!(compiler_runs(&out), 2, "{mode}: cold build runs 2 passes");
        assert_eq!(count_lines(&bib_log), 1, "{mode}: cold build runs bib once");

        // Gen 2 (warm body-only edit): Fast Path A skips bib tool AND pass 2.
        let g2 = published_body(
            &mut peer,
            2,
            json!([{ "path": main, "text": format!("{cite1} body2") }]),
            json!([]),
        );
        assert!(g2.contains("body2") && g2.contains(&format!("{tool}:entry1")), "{mode}: {g2}");
        assert_eq!(compiler_runs(&out), 3, "{mode}: warm body edit runs only 1 pass");
        assert_eq!(count_lines(&bib_log), 1, "{mode}: warm body edit skips bib tool");

        // Gen 3 (warm citation added): signature control changes -> re-runs bib + pass 2.
        let g3 = published_body(
            &mut peer,
            3,
            json!([{ "path": main, "text": format!("{cite2} body2") }]),
            json!([]),
        );
        assert!(g3.contains(&format!("{tool}:entry1:key2")), "{mode}: {g3}");
        assert_eq!(compiler_runs(&out), 5, "{mode}: new citation runs 2 passes");
        assert_eq!(count_lines(&bib_log), 2, "{mode}: new citation re-runs bib");

        // Gen 4 (warm whitespace-only .bib edit -> identical .bbl): Fast Path B runs bib but skips pass 2!
        let g4 = published_body(
            &mut peer,
            4,
            json!([{ "path": bib, "text": "entry1   \n" }]),
            json!([]),
        );
        assert!(g4.contains(&format!("{tool}:entry1:key2")), "{mode}: {g4}");
        assert_eq!(compiler_runs(&out), 6, "{mode}: unchanged .bbl skips pass 2");
        assert_eq!(count_lines(&bib_log), 3, "{mode}: edited .bib runs bib");

        // Gen 5 (warm substantive .bib edit): re-runs bib + pass 2 immediately.
        let g5 = published_body(
            &mut peer,
            5,
            json!([{ "path": bib, "text": "entry2" }]),
            json!([]),
        );
        assert!(g5.contains(&format!("{tool}:entry2:key2")), "{mode}: {g5}");
        assert_eq!(compiler_runs(&out), 8, "{mode}: changed .bbl runs pass 2");
        assert_eq!(count_lines(&bib_log), 4, "{mode}: edited .bib runs bib");

        // Gen 6 (delete .bib): re-runs bib (fails) + pass 2 and clears old bibliography.
        fs::remove_file(&bib).unwrap();
        let g6 = published_body(&mut peer, 6, json!([]), json!([bib]));
        assert!(!g6.contains(&format!("{tool}:entry2")), "{mode}: {g6}");
        assert_eq!(count_lines(&bib_log), 5, "{mode}: deleted .bib re-runs bib");

        peer.quit();
    }
}

/// R23P-04: missing `.gls` / `.nls` emits non-empty `"warnings"` in `published`
/// and omits `"warnings"` once cleared or supplied by the author.
#[test]
fn missing_glossaries_and_nomenclature_emit_published_warnings() {
    let temp = Temp::new();
    let root = sources(&temp);
    let main = root.join("main.tex");
    let mut peer = Peer::new(&root, &temp.0.join("preview"), compiler());

    peer.update(
        1,
        json!([{ "path": main, "text": "GLOSSARY NOMENCL" }]),
        json!([]),
    );
    let g1 = peer.published(1);
    let warnings = g1["warnings"].as_str().expect("published warnings");
    assert!(warnings.contains("glossaries or nomenclature"), "{warnings}");
    assert!(warnings.contains("main.gls"), "{warnings}");
    assert!(warnings.contains("main.nls"), "{warnings}");
    peer.release(&g1);

    // Removing glossaries/nomenclature omits `warnings` cleanly.
    peer.update(2, json!([{ "path": main, "text": "plain" }]), json!([]));
    let g2 = peer.published(2);
    assert!(g2.get("warnings").is_none(), "{g2}");
    peer.release(&g2);

    // Author-supplied `main.gls` suppresses the warning for `.gls`.
    fs::write(root.join("main.gls"), "% prebuilt glossary\n").unwrap();
    peer.update(3, json!([{ "path": main, "text": "GLOSSARY" }]), json!([]));
    let g3 = peer.published(3);
    assert!(g3.get("warnings").is_none(), "{g3}");
    peer.release(&g3);

    peer.quit();
}

/// R23P-05: 79-column wrapped `Output written on ...` lines report the exact
/// multi-page count in `published`.
#[test]
fn wrapped_output_written_reports_exact_multipage_count() {
    let temp = Temp::new();
    let root = sources(&temp);
    let main = root.join("main.tex");
    let mut peer = Peer::new(&root, &temp.0.join("preview"), compiler());

    peer.update(
        1,
        json!([{ "path": main, "text": "WRAPPED_PAGES" }]),
        json!([]),
    );
    let published = peer.published(1);
    assert_eq!(published["pages"], 31, "{published}");
    assert_eq!(published["current_pages"], 31, "{published}");
    peer.release(&published);

    peer.quit();
}

/// R24P-04: `lualatex` is selected from `PITEX_PREVIEW_PROGRAM` or the document's
/// `% !TEX program = lualatex` magic comment, and switching engines starts cold.
#[test]
fn lualatex_follows_app_program_and_magic_line() {
    let temp = Temp::new();
    let root = sources(&temp);
    let bin = tex_tools(&temp);
    let main = root.join("main.tex");

    let mut peer = Peer::from_path(&root, &temp.0.join("app-lua"), &bin, Some("lualatex"));
    peer.update(1, json!([{ "path": main, "text": "plain" }]), json!([]));
    assert!(body(&peer.published(1)).contains("engine=lualatex"));
    peer.quit();

    let out = temp.0.join("magic-lua");
    let mut peer = Peer::from_path(&root, &out, &bin, None);
    peer.update(
        1,
        json!([{ "path": main, "text": "% !TEX program = lualatex\nLABELS" }]),
        json!([]),
    );
    let first = peer.published(1);
    assert!(body(&first).contains("engine=lualatex"));
    assert_eq!(first["errors"], 0, "{first}");
    assert!(first.get("warnings").is_none(), "{first}");
    peer.release(&first);
    assert_eq!(compiler_runs(&out), 2);

    // Switching away from lualatex starts cold and does not reuse lualatex's .aux.
    peer.update(2, json!([{ "path": main, "text": "LABELS xelatex" }]), json!([]));
    let second = peer.published(2);
    assert!(body(&second).contains("engine=xelatex"));
    assert_eq!(second["errors"], 0, "{second}");
    assert_eq!(compiler_runs(&out), 4);
    peer.release(&second);
    peer.quit();
}

/// R24P-05: editing `biber.conf` (via overlay or disk) invalidates `BibSignature`
/// and re-runs `biber` immediately while body-only edits stay cached.
#[test]
fn biber_conf_overlay_edit_invalidates_bib_signature_cache() {
    let temp = Temp::new();
    let root = sources(&temp);
    let bin = tex_tools(&temp);
    let main = root.join("main.tex");
    let conf = root.join("biber.conf");
    fs::write(root.join("refs.bib"), "entry1").unwrap();
    fs::write(&conf, "ConfOne").unwrap();
    let out = temp.0.join("preview");
    let bib_log = out.join("bib-runs.txt");
    let mut peer = Peer::from_path(&root, &out, &bin, None);

    let g1 = published_body(
        &mut peer,
        1,
        json!([{ "path": main, "text": "BIBLATEX body1" }]),
        json!([]),
    );
    assert!(g1.contains("biber:entry1:conf=ConfOne"), "{g1}");
    assert_eq!(count_lines(&bib_log), 1);

    // Warm body-only edit keeps BibSignature cached (no extra biber run).
    let g2 = published_body(
        &mut peer,
        2,
        json!([{ "path": main, "text": "BIBLATEX body2" }]),
        json!([]),
    );
    assert!(g2.contains("body2") && g2.contains("biber:entry1:conf=ConfOne"), "{g2}");
    assert_eq!(count_lines(&bib_log), 1);

    // Warm overlay edit to `biber.conf` invalidates BibSignature and re-runs biber.
    let g3 = published_body(
        &mut peer,
        3,
        json!([{ "path": conf, "text": "ConfTwo" }]),
        json!([]),
    );
    assert!(g3.contains("biber:entry1:conf=ConfTwo"), "{g3}");
    assert_eq!(count_lines(&bib_log), 2);
    assert_eq!(fs::read_to_string(&conf).unwrap(), "ConfOne");

    // Closing the overlay reverts to disk `ConfOne` and re-runs biber.
    let g4 = published_body(&mut peer, 4, json!([]), json!([conf]));
    assert!(g4.contains("biber:entry1:conf=ConfOne"), "{g4}");
    assert_eq!(count_lines(&bib_log), 3);

    peer.quit();
}

/// R24P-03 & R24P-06: custom `\newglossary`, `splitidx`, and secondary
/// bibliographies emit clear warnings when outputs are missing and suppress
/// them once supplied by the author.
#[test]
fn custom_glossaries_splitidx_and_secondary_bibliographies_emit_warnings() {
    let temp = Temp::new();
    let root = sources(&temp);
    let main = root.join("main.tex");
    let mut peer = Peer::new(&root, &temp.0.join("preview"), compiler());

    peer.update(
        1,
        json!([{ "path": main, "text": "SYMGLOSS SPLITIDX MULTIBIB" }]),
        json!([]),
    );
    let g1 = peer.published(1);
    let warnings = g1["warnings"].as_str().expect("published warnings");
    assert!(warnings.contains("main.syi"), "{warnings}");
    assert!(
        warnings.contains("The preview could not build indices for main-idx.ind, main-per.ind"),
        "{warnings}"
    );
    assert!(
        warnings.contains("The preview builds only the main bibliography; citations and lists from sec.bbl"),
        "{warnings}"
    );
    peer.release(&g1);

    // Author-supplied files suppress every warning.
    fs::write(root.join("main.syi"), "% symbols\n").unwrap();
    fs::write(root.join("main-idx.ind"), "% idx\n").unwrap();
    fs::write(root.join("main-per.ind"), "% per\n").unwrap();
    fs::write(root.join("sec.bbl"), "% sec\n").unwrap();
    peer.update(2, json!([]), json!([]));
    let g2 = peer.published(2);
    assert!(g2.get("warnings").is_none(), "{g2}");
    peer.release(&g2);

    peer.quit();
}

fn has_tex_file(name: &str) -> bool {
    Command::new("kpsewhich")
        .arg(name)
        .output()
        .is_ok_and(|out| out.status.success() && !String::from_utf8_lossy(&out.stdout).trim().is_empty())
}

fn has_tool(name: &str) -> bool {
    Command::new(name)
        .arg("--version")
        .output()
        .is_ok_and(|out| out.status.success())
}

/// R24P-03: real TeX tests for custom `\newglossary`, `glossaries-extra`,
/// and `splitidx` warnings (and author-supplied suppression).
#[test]
#[ignore = "requires an installed pdfLaTeX"]
fn real_tex_r24p03_custom_glossaries_and_splitidx() {
    // 0. Core-LaTeX check (works even on minimal TinyTeX without optional packages).
    {
        let temp = Temp::new();
        let root = sources(&temp);
        let main = root.join("main.tex");
        let text = concat!(
            "% !TEX program = pdflatex\n",
            "\\documentclass{article}\n",
            "\\makeatletter\n",
            "\\providecommand\\@newglossary[4]{}\n",
            "\\newwrite\\sygout\n",
            "\\newwrite\\idxout\n",
            "\\begin{document}\n",
            "\\immediate\\write\\@auxout{\\string\\@newglossary{symbols}{slg}{syi}{syg}}\n",
            "\\immediate\\openout\\sygout=\\jobname.syg\n",
            "\\immediate\\write\\sygout{\\string\\glossaryentry{pi}{1}}\n",
            "\\immediate\\closeout\\sygout\n",
            "\\immediate\\openout\\idxout=\\jobname.idx\n",
            "\\immediate\\write\\idxout{\\string\\indexentry[idx]{Alpha}{1}}\n",
            "\\immediate\\closeout\\idxout\n",
            "Hello.\n",
            "\\@input@{\\jobname.syi}\n",
            "\\@input@{\\jobname-idx.ind}\n",
            "\\end{document}\n",
        );
        fs::write(&main, text).unwrap();
        let mut peer = Peer::spawn_main(
            &root,
            "main.tex",
            &temp.0.join("preview-core-r24p03"),
            Command::new(env!("CARGO_BIN_EXE_pitex-preview")),
        );
        let (g1, _) = real_pass(&mut peer, 1, &main, text);
        assert_eq!(g1["errors"], 0, "{g1}");
        let w = g1["warnings"].as_str().expect("custom glossary + splitidx warnings");
        assert!(w.contains("main.syi"), "{w}");
        assert!(w.contains("main-idx.ind"), "{w}");

        fs::write(root.join("main.syi"), "% prebuilt symbols\n").unwrap();
        fs::write(root.join("main-idx.ind"), "% prebuilt splitidx\n").unwrap();
        let (g2, _) = real_pass(&mut peer, 2, &main, text);
        assert_eq!(g2["errors"], 0, "{g2}");
        assert!(g2.get("warnings").is_none(), "{g2}");
        peer.quit();
    }

    // 1. Custom `\newglossary[slg]{symbols}{syi}{syg}{List of Symbols}`
    if has_tex_file("glossaries.sty") {
        let temp = Temp::new();
        let root = sources(&temp);
        let main = root.join("main.tex");
        let text = concat!(
            "% !TEX program = pdflatex\n",
            "\\documentclass{article}\n",
            "\\usepackage{glossaries}\n",
            "\\newglossary[slg]{symbols}{syi}{syg}{List of Symbols}\n",
            "\\makeglossaries\n",
            "\\newglossaryentry{pi}{type=symbols,name={$\\pi$},description={Circle ratio.}}\n",
            "\\begin{document}\n",
            "Value \\gls{pi}.\n",
            "\\printglossary[type=symbols]\n",
            "\\end{document}\n",
        );
        fs::write(&main, text).unwrap();
        let mut peer = Peer::spawn_main(
            &root,
            "main.tex",
            &temp.0.join("preview-newglossary"),
            Command::new(env!("CARGO_BIN_EXE_pitex-preview")),
        );
        let (g1, _) = real_pass(&mut peer, 1, &main, text);
        assert_eq!(g1["errors"], 0, "{g1}");
        let w = g1["warnings"].as_str().expect("custom glossary warning");
        assert!(w.contains("main.syi"), "{w}");

        // Supplying `main.syi` suppresses the warning.
        fs::write(root.join("main.syi"), "% prebuilt symbols\n").unwrap();
        let (g2, _) = real_pass(&mut peer, 2, &main, text);
        assert_eq!(g2["errors"], 0, "{g2}");
        assert!(g2.get("warnings").is_none(), "{g2}");
        peer.quit();
    } else {
        eprintln!("skipped: glossaries.sty not installed here");
    }

    // 2. `glossaries-extra` with `[abbreviations,symbols]`
    if has_tex_file("glossaries-extra.sty") {
        let temp = Temp::new();
        let root = sources(&temp);
        let main = root.join("main.tex");
        let text = concat!(
            "% !TEX program = pdflatex\n",
            "\\documentclass{article}\n",
            "\\usepackage[abbreviations,symbols]{glossaries-extra}\n",
            "\\makeglossaries\n",
            "\\newabbreviation{api}{API}{Application Programming Interface}\n",
            "\\glsxtrnewsymbol[description={Circle ratio.}]{pi}{$\\pi$}\n",
            "\\begin{document}\n",
            "Use \\gls{api} and \\gls{pi}.\n",
            "\\printglossary[type=abbreviations]\n",
            "\\printglossary[type=symbols]\n",
            "\\end{document}\n",
        );
        fs::write(&main, text).unwrap();
        let mut peer = Peer::spawn_main(
            &root,
            "main.tex",
            &temp.0.join("preview-glsextra"),
            Command::new(env!("CARGO_BIN_EXE_pitex-preview")),
        );
        let (g1, _) = real_pass(&mut peer, 1, &main, text);
        assert_eq!(g1["errors"], 0, "{g1}");
        let w = g1["warnings"].as_str().expect("glossaries-extra warning");
        assert!(w.contains("main.gls-abr") && w.contains("main.sls"), "{w}");
        peer.quit();
    } else {
        eprintln!("skipped: glossaries-extra.sty not installed here");
    }

    // 3. `splitidx` with `\newindex[General]{idx}` and `\sindex[idx]{Alpha}`
    if has_tex_file("splitidx.sty") {
        let temp = Temp::new();
        let root = sources(&temp);
        let main = root.join("main.tex");
        let text = concat!(
            "% !TEX program = pdflatex\n",
            "\\documentclass{article}\n",
            "\\usepackage{splitidx}\n",
            "\\makeindex\n",
            "\\newindex[General]{idx}\n",
            "\\begin{document}\n",
            "Hello \\sindex[idx]{Alpha}.\n",
            "\\printindex*\n",
            "\\end{document}\n",
        );
        fs::write(&main, text).unwrap();
        let mut peer = Peer::spawn_main(
            &root,
            "main.tex",
            &temp.0.join("preview-splitidx"),
            Command::new(env!("CARGO_BIN_EXE_pitex-preview")),
        );
        let (g1, _) = real_pass(&mut peer, 1, &main, text);
        assert_eq!(g1["errors"], 0, "{g1}");
        let w = g1["warnings"].as_str().expect("splitidx warning");
        assert!(
            w.contains("The preview could not build indices for main-idx.ind"),
            "{w}"
        );

        fs::write(
            root.join("main-idx.ind"),
            "\\begin{theindex}\n\\item Alpha, 1\n\\end{theindex}\n",
        )
        .unwrap();
        let (g2, _) = real_pass(&mut peer, 2, &main, text);
        assert_eq!(g2["errors"], 0, "{g2}");
        assert!(g2.get("warnings").is_none(), "{g2}");
        peer.quit();
    } else {
        eprintln!("skipped: splitidx.sty not installed here");
    }
}

/// R24P-04: real `lualatex` executes natively for `% !TEX program = lualatex`
/// and `PITEX_PREVIEW_PROGRAM=lualatex`, taking the `\ifluatex` branch and
/// publishing a valid PDF + rewritten SyncTeX.
#[test]
#[ignore = "requires an installed LuaLaTeX distribution"]
fn real_tex_r24p04_lualatex_compiles_natively() {
    let temp = Temp::new();
    let root = sources(&temp);
    let main = root.join("main.tex");
    let text = concat!(
        "% !TEX program = lualatex\n",
        "\\documentclass{article}\n",
        "\\usepackage{ifluatex}\n",
        "\\begin{document}\n",
        "\\ifluatex\\typeout{BRANCH_LUALATEX}\\else\\typeout{BRANCH_OTHER}\\fi\n",
        "Engine: \\ifluatex LUALATEXBRANCH\\else NOTLUABRANCH\\fi.\n",
        "\\end{document}\n",
    );
    fs::write(&main, text).unwrap();
    let mut peer = Peer::spawn_main(
        &root,
        "main.tex",
        &temp.0.join("preview-magic"),
        Command::new(env!("CARGO_BIN_EXE_pitex-preview")),
    );
    peer.update(1, json!([]), json!([]));
    let published = peer.published(1);
    assert_eq!(published["errors"], 0, "{published}");
    assert!(published.get("warnings").is_none(), "{published}");
    let log = fs::read_to_string(published["log"].as_str().unwrap()).unwrap();
    assert!(log.contains("LuaHBTeX") || log.contains("LuaTeX"), "{log}");
    assert!(log.contains("BRANCH_LUALATEX"), "{log}");
    assert!(!log.contains("BRANCH_OTHER"), "{log}");
    let sync = fs::read_to_string(published["synctex"].as_str().unwrap()).unwrap();
    assert!(
        sync.contains(&root.join("main.tex").to_string_lossy().replace('\\', "/")),
        "{sync}"
    );
    peer.release(&published);
    peer.quit();

    // `PITEX_PREVIEW_PROGRAM=lualatex` without magic comment also runs LuaLaTeX.
    let no_magic = text.replace("% !TEX program = lualatex\n", "");
    fs::write(&main, &no_magic).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_pitex-preview"));
    cmd.env("PITEX_PREVIEW_PROGRAM", "lualatex")
        .env_remove("PITEX_PREVIEW_TEX_ENGINE");
    let mut peer = Peer::spawn_main(&root, "main.tex", &temp.0.join("preview-env"), cmd);
    let (g1, log) = real_pass(&mut peer, 1, &main, &no_magic);
    assert_eq!(g1["errors"], 0, "{g1}");
    assert!(log.contains("BRANCH_LUALATEX"), "{log}");
    peer.quit();
}

/// R24P-05: real `biber` with `biber.conf` sourcemap updates immediately when
/// `biber.conf` is edited via overlay `update.files`.
#[test]
#[ignore = "requires an installed pdfLaTeX, biblatex, and Biber"]
fn real_tex_r24p05_biber_conf_overlay_edit_invalidates_cache() {
    if !has_tex_file("biblatex.sty") || !has_tool("biber") {
        eprintln!("skipped: biblatex/biber not installed here");
        return;
    }
    let temp = Temp::new();
    let root = sources(&temp);
    let main = root.join("main.tex");
    let conf = root.join("biber.conf");
    let tex = concat!(
        "% !TEX program = pdflatex\n",
        "\\documentclass{article}\n",
        "\\usepackage[backend=biber]{biblatex}\n",
        "\\addbibresource{refs.bib}\n",
        "\\begin{document}\n",
        "See \\cite{ada}.\n",
        "\\printbibliography\n",
        "\\end{document}\n",
    );
    let bib = "@article{ada, author={Ada Lovelace}, title={OrigTitle}, journal={J}, year={2025}}\n";
    let make_conf = |replacement: &str| {
        format!(
            concat!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n",
                "<config>\n",
                "  <sourcemap>\n",
                "    <maps datatype=\"bibtex\">\n",
                "      <map>\n",
                "        <map_step map_field_source=\"TITLE\" map_match=\"OrigTitle\" map_replace=\"{}\"/>\n",
                "      </map>\n",
                "    </maps>\n",
                "  </sourcemap>\n",
                "</config>\n",
            ),
            replacement,
        )
    };
    fs::write(&main, tex).unwrap();
    fs::write(root.join("refs.bib"), bib).unwrap();
    fs::write(&conf, make_conf("ConfOne")).unwrap();

    let mut peer = Peer::spawn_main(
        &root,
        "main.tex",
        &temp.0.join("preview"),
        Command::new(env!("CARGO_BIN_EXE_pitex-preview")),
    );
    peer.update(1, json!([]), json!([]));
    let g1 = peer.published(1);
    assert_eq!(g1["errors"], 0, "{g1}");
    let bbl1 = fs::read_to_string(peer.out.join("build/main.bbl")).unwrap();
    assert!(bbl1.contains("ConfOne"), "{bbl1}");
    peer.release(&g1);

    // Warm overlay edit to `biber.conf` must invalidate `BibSignature` and update `.bbl`.
    peer.update(
        2,
        json!([{ "path": conf, "text": make_conf("ConfTwo") }]),
        json!([]),
    );
    let g2 = peer.published(2);
    assert_eq!(g2["errors"], 0, "{g2}");
    let bbl2 = fs::read_to_string(peer.out.join("build/main.bbl")).unwrap();
    assert!(bbl2.contains("ConfTwo") && !bbl2.contains("ConfOne"), "{bbl2}");
    peer.release(&g2);
    peer.quit();
}

/// R24P-06: real `multibib` and `bibunits` emit the secondary bibliography
/// warning and suppress it when the author supplies the secondary `.bbl`.
#[test]
#[ignore = "requires an installed pdfLaTeX and BibTeX"]
fn real_tex_r24p06_secondary_bibliographies_warn_and_respect_author_bbl() {
    let bib = concat!(
        "@book{a, author={A}, title={Mainref}, publisher={P}, year={2025}}\n",
        "@book{b, author={B}, title={Secref}, publisher={P}, year={2025}}\n",
    );

    // 0. Core-LaTeX check (works even on minimal TinyTeX without multibib/bibunits).
    {
        let temp = Temp::new();
        let root = sources(&temp);
        let main = root.join("main.tex");
        fs::write(root.join("refs.bib"), bib).unwrap();
        let text = concat!(
            "% !TEX program = pdflatex\n",
            "\\documentclass{article}\n",
            "\\makeatletter\n",
            "\\newwrite\\secaux\n",
            "\\begin{document}\n",
            "Main \\cite{a}.\n",
            "\\immediate\\openout\\secaux=sec.aux\n",
            "\\immediate\\write\\secaux{\\string\\citation{b}}\n",
            "\\immediate\\write\\secaux{\\string\\bibstyle{plain}}\n",
            "\\immediate\\write\\secaux{\\string\\bibdata{refs}}\n",
            "\\immediate\\closeout\\secaux\n",
            "\\bibliographystyle{plain}\\bibliography{refs}\n",
            "\\@input@{sec.bbl}\n",
            "\\end{document}\n",
        );
        fs::write(&main, text).unwrap();
        let mut peer = Peer::spawn_main(
            &root,
            "main.tex",
            &temp.0.join("preview-core-secbib"),
            Command::new(env!("CARGO_BIN_EXE_pitex-preview")),
        );
        let (g1, _) = real_pass(&mut peer, 1, &main, text);
        assert_eq!(g1["errors"], 0, "{g1}");
        let w = g1["warnings"].as_str().expect("secondary bibliography warning");
        assert!(
            w.contains("The preview builds only the main bibliography; citations and lists from sec.bbl"),
            "{w}"
        );

        fs::write(
            root.join("sec.bbl"),
            "\\begin{thebibliography}{1}\n\\bibitem{b} B. Secref. 2025.\n\\end{thebibliography}\n",
        )
        .unwrap();
        let (g2, _) = real_pass(&mut peer, 2, &main, text);
        assert_eq!(g2["errors"], 0, "{g2}");
        assert!(g2.get("warnings").is_none(), "{g2}");
        peer.quit();
    }

    // 1. `multibib`
    if has_tex_file("multibib.sty") {
        let temp = Temp::new();
        let root = sources(&temp);
        let main = root.join("main.tex");
        fs::write(root.join("refs.bib"), bib).unwrap();
        let text = concat!(
            "% !TEX program = pdflatex\n",
            "\\documentclass{article}\n",
            "\\usepackage{multibib}\n",
            "\\newcites{sec}{Secondary}\n",
            "\\begin{document}\n",
            "Main \\cite{a}. Sec \\citesec{b}.\n",
            "\\bibliographystyle{plain}\\bibliography{refs}\n",
            "\\bibliographystylesec{plain}\\bibliographysec{refs}\n",
            "\\end{document}\n",
        );
        fs::write(&main, text).unwrap();
        let mut peer = Peer::spawn_main(
            &root,
            "main.tex",
            &temp.0.join("preview-multibib"),
            Command::new(env!("CARGO_BIN_EXE_pitex-preview")),
        );
        let (g1, _) = real_pass(&mut peer, 1, &main, text);
        assert_eq!(g1["errors"], 0, "{g1}");
        let w = g1["warnings"].as_str().expect("multibib warning");
        assert!(
            w.contains("The preview builds only the main bibliography; citations and lists from sec.bbl"),
            "{w}"
        );

        // Supplying `sec.bbl` beside the paper suppresses the warning.
        fs::write(
            root.join("sec.bbl"),
            "\\begin{thebibliography}{1}\n\\bibitem{b} B. Secref. 2025.\n\\end{thebibliography}\n",
        )
        .unwrap();
        let (g2, _) = real_pass(&mut peer, 2, &main, text);
        assert_eq!(g2["errors"], 0, "{g2}");
        assert!(g2.get("warnings").is_none(), "{g2}");
        peer.quit();
    } else {
        eprintln!("skipped: multibib.sty not installed here");
    }

    // 2. `bibunits`
    if has_tex_file("bibunits.sty") {
        let temp = Temp::new();
        let root = sources(&temp);
        let main = root.join("main.tex");
        fs::write(root.join("refs.bib"), bib).unwrap();
        let text = concat!(
            "% !TEX program = pdflatex\n",
            "\\documentclass{article}\n",
            "\\usepackage{bibunits}\n",
            "\\begin{document}\n",
            "Main \\cite{a}.\n",
            "\\begin{bibunit}[plain]\n",
            "Unit \\cite{b}.\n",
            "\\putbib[refs]\n",
            "\\end{bibunit}\n",
            "\\bibliographystyle{plain}\\bibliography{refs}\n",
            "\\end{document}\n",
        );
        fs::write(&main, text).unwrap();
        let mut peer = Peer::spawn_main(
            &root,
            "main.tex",
            &temp.0.join("preview-bibunits"),
            Command::new(env!("CARGO_BIN_EXE_pitex-preview")),
        );
        let (g1, _) = real_pass(&mut peer, 1, &main, text);
        assert_eq!(g1["errors"], 0, "{g1}");
        let w = g1["warnings"].as_str().expect("bibunits warning");
        assert!(
            w.contains("The preview builds only the main bibliography; citations and lists from bu1.bbl"),
            "{w}"
        );
        peer.quit();
    } else {
        eprintln!("skipped: bibunits.sty not installed here");
    }
}

fn has_makeindex() -> bool {
    Command::new("makeindex")
        .arg("-q")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// R25P-01: real `lualatex` + `imakeidx` honors `-s`, `-r`, `-c`, `-l` via
/// source fallback and warns for `program=xindy`.
#[test]
#[ignore = "requires an installed LuaLaTeX with imakeidx and makeindex"]
fn real_tex_r25p01_lualatex_imakeidx_options_and_xindy() {
    if !has_tex_file("imakeidx.sty") || !has_tool("lualatex") || !has_makeindex() {
        eprintln!("skipped: lualatex/imakeidx/makeindex not installed here");
        return;
    }

    // 1. Custom style `-s my.ist` + `-r -c -l` flags under LuaLaTeX.
    {
        let temp = Temp::new();
        let root = sources(&temp);
        let main = root.join("main.tex");
        fs::write(
            root.join("my.ist"),
            "preamble \"\\\\begin{theindex}\\\\typeout{LUA_MY_STYLE_APPLIED}\\n\"\n",
        )
        .unwrap();
        let text = concat!(
            "% !TEX program = lualatex\n",
            "\\documentclass{article}\n",
            "\\usepackage{imakeidx}\n",
            "\\makeindex[options={-s my.ist -r -c -l}]\n",
            "\\begin{document}\n",
            "P1 \\index{alpha}\\index{aa}\\index{a   b}\\clearpage\n",
            "P2 \\index{alpha}\\clearpage\n",
            "P3 \\index{alpha}\\clearpage\n",
            "\\printindex\n",
            "\\end{document}\n",
        );
        fs::write(&main, text).unwrap();
        let mut peer = Peer::spawn_main(
            &root,
            "main.tex",
            &temp.0.join("preview-r25p01-style"),
            Command::new(env!("CARGO_BIN_EXE_pitex-preview")),
        );
        let (g1, log) = real_pass(&mut peer, 1, &main, text);
        assert_eq!(g1["errors"], 0, "{g1}: {log}");
        assert!(g1.get("warnings").is_none(), "{g1}");
        assert!(log.contains("LUA_MY_STYLE_APPLIED"), "{log}");
        let ind = fs::read_to_string(peer.out.join("build/main.ind")).unwrap();
        assert!(ind.contains("LUA_MY_STYLE_APPLIED"), "{ind}");
        // `-r` disables implicit page range formation (`1, 2, 3` instead of `1--3`).
        assert!(ind.contains("1, 2, 3") && !ind.contains("1--3"), "{ind}");
        // `-c` compresses multiple spaces inside `a   b` -> `a b`.
        assert!(ind.contains("a b") && !ind.contains("a   b"), "{ind}");
        // `-l` letter order sorts `aa` before `a b` (unlike word order).
        assert!(ind.find("aa").unwrap() < ind.find("a b").unwrap(), "{ind}");
        assert!(!root.join("main.ind").exists());
        peer.quit();
    }

    // 2. Unsupported `program=xindy` under LuaLaTeX emits warning.
    {
        let temp = Temp::new();
        let root = sources(&temp);
        let main = root.join("main.tex");
        let text = concat!(
            "% !TEX program = lualatex\n",
            "\\documentclass{article}\n",
            "\\usepackage{imakeidx}\n",
            "\\makeindex[program=xindy]\n",
            "\\begin{document}\n",
            "Hello \\index{Alpha}.\n",
            "\\printindex\n",
            "\\end{document}\n",
        );
        fs::write(&main, text).unwrap();
        let mut peer = Peer::spawn_main(
            &root,
            "main.tex",
            &temp.0.join("preview-r25p01-xindy"),
            Command::new(env!("CARGO_BIN_EXE_pitex-preview")),
        );
        let (g1, log) = real_pass(&mut peer, 1, &main, text);
        assert_eq!(g1["errors"], 0, "{g1}: {log}");
        let w = g1["warnings"].as_str().expect("xindy warning");
        assert!(
            w.contains("The preview does not run") && w.contains("xindy"),
            "{w}"
        );
        assert!(!peer.out.join("build/main.ind").exists());
        peer.quit();
    }
}

/// R25P-02: real CTAN `index` package secondary index builds `main.and`,
/// lets an author-provided `main.and` win, and cleans up on warm removal.
#[test]
#[ignore = "requires an installed pdfLaTeX with index.sty and makeindex"]
fn real_tex_r25p02_index_package_secondary_index() {
    if !has_tex_file("index.sty") || !has_makeindex() {
        eprintln!("skipped: index.sty/makeindex not installed here");
        return;
    }
    let temp = Temp::new();
    let root = sources(&temp);
    let main = root.join("main.tex");
    let with_sec = concat!(
        "% !TEX program = pdflatex\n",
        "\\documentclass{article}\n",
        "\\usepackage{index}\n",
        "\\makeindex\n",
        "\\newindex{aut}{adx}{and}{Author Index}\n",
        "\\begin{document}\n",
        "Body \\index{Concept}\\index[aut]{Euler}.\n",
        "\\printindex\n",
        "\\printindex[aut]\n",
        "\\end{document}\n",
    );
    fs::write(&main, with_sec).unwrap();
    let mut peer = Peer::spawn_main(
        &root,
        "main.tex",
        &temp.0.join("preview-r25p02"),
        Command::new(env!("CARGO_BIN_EXE_pitex-preview")),
    );

    // 1. Secondary index (`main.adx` -> `main.and`) is built in `build` and read by TeX.
    let (g1, log1) = real_pass(&mut peer, 1, &main, with_sec);
    assert_eq!(g1["errors"], 0, "{g1}: {log1}");
    assert!(g1.get("warnings").is_none(), "{g1}");
    assert!(!log1.contains("No file main.and."), "{log1}");
    let and_text = fs::read_to_string(peer.out.join("build/main.and")).unwrap();
    assert!(and_text.contains("Euler"), "{and_text}");
    let ind_text = fs::read_to_string(peer.out.join("build/main.ind")).unwrap();
    assert!(ind_text.contains("Concept"), "{ind_text}");
    assert!(!root.join("main.and").exists());
    assert!(!root.join("main.ind").exists());

    // 2. Author-provided `main.and` beside the document wins and removes `build/main.and`.
    fs::write(
        root.join("main.and"),
        "\\begin{theindex}\\typeout{AUTHOR_AND_WINS}\n  \\item CustomAuthor, 9\n\\end{theindex}\n",
    )
    .unwrap();
    let (g2, log2) = real_pass(&mut peer, 2, &main, with_sec);
    assert_eq!(g2["errors"], 0, "{g2}: {log2}");
    assert!(g2.get("warnings").is_none(), "{g2}");
    assert!(log2.contains("AUTHOR_AND_WINS"), "{log2}");
    assert!(!peer.out.join("build/main.and").exists());

    // 3. Removing author `main.and` regenerates `build/main.and`, then a warm edit
    //    dropping the secondary index cleans up `build/main.and`.
    fs::remove_file(root.join("main.and")).unwrap();
    let (g3, log3) = real_pass(&mut peer, 3, &main, with_sec);
    assert_eq!(g3["errors"], 0, "{g3}: {log3}");
    assert!(peer.out.join("build/main.and").is_file());

    let without_sec = concat!(
        "% !TEX program = pdflatex\n",
        "\\documentclass{article}\n",
        "\\usepackage{index}\n",
        "\\makeindex\n",
        "\\begin{document}\n",
        "Body \\index{Concept}.\n",
        "\\printindex\n",
        "\\end{document}\n",
    );
    let (g4, log4) = real_pass(&mut peer, 4, &main, without_sec);
    assert_eq!(g4["errors"], 0, "{g4}: {log4}");
    assert!(g4.get("warnings").is_none(), "{g4}");
    assert!(!peer.out.join("build/main.and").exists());
    peer.quit();
}

/// R25P-04: real `glossaries-extra` with `[record]` (`bib2gls`) warns when
/// `main.glstex` is missing (despite zero `.glo` files) and stays silent once
/// `main.glstex` is supplied beside the document.
#[test]
#[ignore = "requires an installed pdfLaTeX with glossaries-extra"]
fn real_tex_r25p04_glossaries_extra_record_bib2gls() {
    if !has_tex_file("glossaries-extra.sty") {
        eprintln!("skipped: glossaries-extra.sty not installed here");
        return;
    }
    let temp = Temp::new();
    let root = sources(&temp);
    let main = root.join("main.tex");
    let text = concat!(
        "% !TEX program = pdflatex\n",
        "\\documentclass{article}\n",
        "\\usepackage[record]{glossaries-extra}\n",
        "\\GlsXtrLoadResources[src={entries}]\n",
        "\\begin{document}\n",
        "Hello world.\n",
        "\\printunsrtglossaries\n",
        "\\end{document}\n",
    );
    fs::write(&main, text).unwrap();
    let mut peer = Peer::spawn_main(
        &root,
        "main.tex",
        &temp.0.join("preview-r25p04"),
        Command::new(env!("CARGO_BIN_EXE_pitex-preview")),
    );

    let (g1, log1) = real_pass(&mut peer, 1, &main, text);
    assert_eq!(g1["errors"], 0, "{g1}: {log1}");
    assert!(!peer.out.join("build/main.glo").exists());
    let w = g1["warnings"].as_str().expect("bib2gls glstex warning");
    assert!(w.contains("main.glstex"), "{w}");

    // Author supplies `main.glstex` -> zero warnings.
    fs::write(root.join("main.glstex"), "% prebuilt by bib2gls\n").unwrap();
    let (g2, log2) = real_pass(&mut peer, 2, &main, text);
    assert_eq!(g2["errors"], 0, "{g2}: {log2}");
    assert!(g2.get("warnings").is_none(), "{g2}");
    peer.quit();
}
