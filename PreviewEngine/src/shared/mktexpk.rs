// Makes a missing bitmap font as pdfTeX does, with mktexpk, beside the session loop.
// Copyright (c) 2026 Pitex contributors. SPDX-License-Identifier: AGPL-3.0-or-later
use std::collections::{BTreeMap, VecDeque};
use std::ffi::{OsStr, OsString};
use std::io::Read;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::io::AsRawFd;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// A font takes one to two seconds; a slow disk or a cold cache a few more.
const TIME_LIMIT: Duration = Duration::from_secs(15);
/// A document that asks for one size after another must not run mktexpk for ever.
const MAX_FONTS: usize = 256;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Request {
    pub name: String,
    pub mode: String,
    pub base: u32,
    pub dpi: u32,
}

struct Maker {
    /// The folder of the document and the private one of the session. A program
    /// that did not set them makes no fonts.
    folders: Option<(PathBuf, PathBuf)>,
    /// Every font asked for in this session. None is still being made or failed.
    asked: BTreeMap<Request, Option<PathBuf>>,
    queue: VecDeque<Request>,
    running: bool,
    made: bool,
}

static MAKER: Mutex<Maker> = Mutex::new(Maker {
    folders: None,
    asked: BTreeMap::new(),
    queue: VecDeque::new(),
    running: false,
    made: false,
});

fn maker() -> std::sync::MutexGuard<'static, Maker> {
    MAKER.lock().unwrap_or_else(|poison| poison.into_inner())
}

/// The names kpathsea passes to a script, without folders. mktexpk leaves its
/// arguments unquoted, so a name from a document may hold nothing else.
fn is_font_name(name: &str) -> bool {
    name.len() <= 128
        && name.starts_with(|c: char| c.is_ascii_alphanumeric())
        && name.bytes().all(|c| c.is_ascii_alphanumeric() || b"+-_.".contains(&c))
}

impl Request {
    /// The arguments kpathsea gives mktexpk for pdfTeX.
    fn arguments(&self) -> Option<[String; 9]> {
        let Self { name, mode, base, dpi } = self;
        // shortcut: Metafont reads no number above 4095, so kpathsea splits a larger
        // base resolution; copy its formula if a document needs \pdfpkresolution=8000.
        if !is_font_name(name) || !(mode.is_empty() || is_font_name(mode)) || !(1..=4000).contains(base) {
            return None;
        }
        let mode = if mode.is_empty() { "/" } else { mode };
        Some([
            "--mfmode".into(), mode.into(), "--bdpi".into(), base.to_string(),
            "--mag".into(), format!("{}+{}/{base}", dpi / base, dpi % base),
            "--dpi".into(), dpi.to_string(), name.clone(),
        ])
    }
}

/// kpathsea runs the script unless MKTEXPK, in the environment or in
/// texmf.cnf, says something else than 1.
fn enabled() -> bool {
    Command::new("kpsewhich")
        .args(pitex_preview_engine::lsr_cache::kpse_args())
        .arg("--expand-var=$MKTEXPK")
        .output()
        .is_ok_and(|result| {
            let value = String::from_utf8_lossy(&result.stdout);
            value.trim() == "$MKTEXPK" || value.starts_with('1')
        })
}

/// Waits for the child and stops its process group at the limit, or when `full` says so.
pub fn finish(child: &mut Child, limit: Duration, full: impl Fn() -> bool) -> bool {
    let mut end = Instant::now() + limit;
    let group = child.id() as libc::pid_t;
    let mut stopping = false;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if stopping {
                    unsafe { libc::killpg(group, libc::SIGKILL) };
                }
                return status.success() && !stopping;
            }
            Err(_) => return false,
            Ok(None) => {}
        }
        if Instant::now() >= end + Duration::from_secs(1) {
            unsafe { libc::killpg(group, libc::SIGKILL) };
            let _ = child.wait();
            return false;
        }
        if !stopping && (Instant::now() >= end || full()) {
            end = end.min(Instant::now());
            // The script removes its temporary folder when it is asked to stop.
            unsafe { libc::killpg(group, libc::SIGTERM) };
            stopping = true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Runs `program` in `folder` and returns the font file it names.
fn run(program: &OsStr, request: &Request, project: &Path, folder: &Path, limit: Duration) -> Option<PathBuf> {
    // The script leaves the log of a failed run in its working folder, which must
    // not be the project. Metafont still finds a font source beside the document.
    // kpathsea reads braces and $ in a search path as its own, and an unmatched one
    // would hide every font source.
    let mut inputs = OsString::new();
    if !project.as_os_str().as_bytes().iter().any(|byte| b"{}$".contains(byte)) {
        inputs.push(project);
    }
    inputs.push(":");
    inputs.push(std::env::var_os("MFINPUTS").unwrap_or_default());
    let mut command = Command::new(program);
    command
        .args(request.arguments()?)
        .current_dir(folder)
        .env("KPSE_DOT", folder)
        .env("MFINPUTS", inputs)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0);
    let seconds = limit.as_secs().max(1) as libc::rlim_t;
    // The host may kill the helper at any time; a looping Metafont then ends by itself.
    unsafe {
        command.pre_exec(move || {
            let limit = libc::rlimit { rlim_cur: seconds, rlim_max: seconds };
            if libc::setrlimit(libc::RLIMIT_CPU, &limit) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = command.spawn().ok()?;
    if !finish(&mut child, limit, || false) {
        return None;
    }
    // Read without waiting for a process that might still hold the pipe.
    let mut stdout = child.stdout.take()?;
    unsafe { libc::fcntl(stdout.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) };
    let mut output = [0; 4096];
    let length = stdout.read(&mut output).ok()?;
    let path = output[..length].split(|&byte| byte == b'\n').next()?;
    let path = PathBuf::from(OsStr::from_bytes(path));
    (path.is_absolute() && path.is_file()).then_some(path)
}

fn work(project: PathBuf, folder: PathBuf) {
    let enabled = enabled();
    loop {
        let request = {
            let mut maker = maker();
            let Some(request) = maker.queue.pop_front() else {
                maker.running = false;
                return;
            };
            request
        };
        let made = enabled.then(|| run(OsStr::new("mktexpk"), &request, &project, &folder, TIME_LIMIT)).flatten();
        eprintln!("[mktexpk] {} {} dpi: {made:?}", request.name, request.dpi);
        let mut maker = maker();
        maker.made |= made.is_some();
        maker.asked.insert(request, made);
    }
}

pub fn set_folders(project: PathBuf, private: PathBuf) {
    maker().folders = Some((project, private));
}

/// The font made for `request` in this session. The first call only starts the
/// work: the caller draws the page without the font, and `take_made` says when to
/// draw it again. A failure is not tried again.
pub fn font(request: Request) -> Option<PathBuf> {
    let mut maker = maker();
    if let Some(made) = maker.asked.get(&request) {
        return made.clone();
    }
    if maker.asked.len() >= MAX_FONTS || request.arguments().is_none() {
        return None;
    }
    let (project, folder) = maker.folders.clone()?;
    maker.asked.insert(request.clone(), None);
    maker.queue.push_back(request);
    if !maker.running {
        maker.running = std::thread::Builder::new().spawn(move || work(project, folder)).is_ok();
    }
    None
}

/// Whether `take_made` can soon say yes.
pub fn working() -> bool {
    let maker = maker();
    maker.running || maker.made
}

/// True once when the last font asked for is ready and any was made.
pub fn take_made() -> bool {
    let mut maker = maker();
    !maker.running && std::mem::take(&mut maker.made)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn request(name: &str) -> Request {
        Request { name: name.into(), mode: String::new(), base: 600, dpi: 1037 }
    }

    fn scratch(tag: &str) -> PathBuf {
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let folder = std::env::temp_dir().join(format!("pitex-mktexpk-{tag}-{}-{stamp}", std::process::id()));
        std::fs::create_dir_all(folder.join("project")).unwrap();
        folder.canonicalize().unwrap()
    }

    fn script(folder: &Path, body: &str) -> PathBuf {
        let path = folder.join("script");
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        path
    }

    #[test]
    fn arguments_are_those_of_pdftex_and_a_name_cannot_be_an_option() {
        assert_eq!(
            request("bbm10").arguments().unwrap().join(" "),
            "--mfmode / --bdpi 600 --mag 1+437/600 --dpi 1037 bbm10"
        );
        let cx = Request { mode: "cx".into(), dpi: 378, ..request("bbm10") };
        assert_eq!(cx.arguments().unwrap().join(" "), "--mfmode cx --bdpi 600 --mag 0+378/600 --dpi 378 bbm10");
        for name in ["", "-help", "../a", "a/b", ".a", "a b", "a;b", "$(a)", "a\nb", "\u{ae00}", &"a".repeat(129)] {
            assert_eq!(request(name).arguments(), None, "{name:?}");
            assert_eq!(Request { mode: name.into(), ..request("a") }.arguments().is_some(), name.is_empty());
        }
        for base in [0, 4001, u32::MAX] {
            assert_eq!(Request { base, ..request("a") }.arguments(), None);
        }
    }

    #[test]
    fn a_made_font_is_the_file_the_script_names_and_the_project_stays_clean() {
        let folder = scratch("made");
        let project = folder.join("project");
        let limit = Duration::from_secs(10);
        let program = script(&folder, "test \"$PWD\" = \"$KPSE_DOT\" || exit 1\ntouch \"$9.log\"\necho \"$MFINPUTS\" > \"$9.pk\"\necho \"$PWD/$9.pk\"");
        let made = run(program.as_os_str(), &request("a"), &project, &folder, limit).unwrap();
        assert!(std::fs::read(&made).unwrap().starts_with(project.as_os_str().as_bytes()));
        assert_eq!(std::fs::read_dir(&project).unwrap().count(), 0);
        for name in ["a{b", "a}b", "a${b"] {
            let made = run(program.as_os_str(), &request("a"), &folder.join(name), &folder, limit).unwrap();
            assert!(std::fs::read(&made).unwrap().starts_with(b":"), "kpathsea cannot read {name}");
        }
        for body in ["echo \"$PWD/a.pk\"; exit 1", "echo a.pk", "echo /nowhere/a.pk", "exit 0"] {
            let program = script(&folder, body);
            assert_eq!(run(program.as_os_str(), &request("a"), &project, &folder, limit), None, "{body}");
        }
        assert_eq!(run(folder.join("missing").as_os_str(), &request("a"), &project, &folder, limit), None);
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn a_script_that_hangs_is_stopped_with_its_children() {
        let folder = scratch("hang");
        let program = script(&folder, "trap '' TERM\nsleep 600 &\necho $! > child\nwait\nwhile :; do sleep 600; done");
        let start = Instant::now();
        assert_eq!(run(program.as_os_str(), &request("a"), &folder.join("project"), &folder, Duration::from_millis(500)), None);
        assert!(start.elapsed() < Duration::from_secs(10));
        let child: libc::pid_t = std::fs::read_to_string(folder.join("child")).unwrap().trim().parse().unwrap();
        // The orphan is reaped by init, which may take a moment.
        let gone = (0..200).any(|_| {
            std::thread::sleep(Duration::from_millis(20));
            unsafe { libc::kill(child, 0) != 0 }
        });
        assert!(gone, "the child outlived its group");
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
