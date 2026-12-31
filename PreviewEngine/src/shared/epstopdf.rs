// Converts EPS figures as pdfTeX does, with repstopdf, beside the session loop.
// Copyright (c) 2026 Pitex contributors. SPDX-License-Identifier: AGPL-3.0-or-later
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

/// Most figures take a tenth of a second, large images one or two.
const TIME_LIMIT: Duration = Duration::from_secs(30);
const WORKERS: usize = 2;
/// One endless figure must fill neither the disk nor the memory. A figure may write
/// any number of scratch files; all of its files may take twice this.
const MAX_FILE: u64 = 256 << 20;
const MAX_ADDRESS_SPACE: u64 = 4 << 30;
/// EPS files that wait for a worker. The caller asks for the others again later.
const MAX_QUEUED: usize = 256 << 20;
const MAX_CACHE_FILES: usize = 1000;
const MAX_CACHE_BYTES: u64 = 512 << 20;
/// The end of a key that asks for the %%HiResBoundingBox.
const HIRES: &str = "-hires";
/// How long finished figures wait for those still in work before the pages show them.
const PATIENCE: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, PartialEq)]
enum State {
    Making,
    Made,
    Failed,
}
struct Job {
    key: String,
    eps: Vec<u8>,
}
struct Maker {
    /// The folder of the converted figures, the program and what else changes its
    /// results. None when the installation cannot convert.
    setup: Option<(PathBuf, PathBuf, String)>,
    /// Every figure asked for in this session and not found in the folder.
    asked: BTreeMap<String, State>,
    queue: VecDeque<Job>,
    running: usize,
    /// Figures made since the pages were last written, and when the first of them was.
    unused: BTreeSet<String>,
    since: Option<Instant>,
}

static MAKER: Mutex<Maker> = Mutex::new(Maker {
    setup: None,
    asked: BTreeMap::new(),
    queue: VecDeque::new(),
    running: 0,
    unused: BTreeSet::new(),
    since: None,
});

fn maker() -> std::sync::MutexGuard<'static, Maker> {
    MAKER.lock().unwrap_or_else(|poison| poison.into_inner())
}

pub enum Figure {
    /// The PDF and the size of its page. `reject` is for one that does not suit.
    Converted(Vec<u8>, (f64, f64)),
    /// In work; `made` says when it is there.
    Making,
    /// Only the interpreter can draw it.
    Unavailable,
}

/// The program as the shell finds it, and what tells this version from another.
fn program(name: &str) -> Option<(PathBuf, String)> {
    std::env::split_paths(&std::env::var_os("PATH")?).find_map(|folder| {
        let path = folder.join(name);
        let file = path.metadata().ok().filter(|file| file.is_file() && file.mode() & 0o111 != 0)?;
        let version = format!("{} {} {} {}\n", path.display(), file.mtime(), file.mtime_nsec(), file.len());
        Some((path, version))
    })
}

/// Keeps the converted figures below `cache`. Without this call, or without
/// repstopdf and Ghostscript (BasicTeX has no `gs`), nothing is converted.
pub fn set_folder(cache: PathBuf) {
    let cache = std::path::absolute(&cache).unwrap_or(cache);
    maker().setup = program("repstopdf").zip(program("gs")).map(|((converter, version), (_, gs))| {
        let mut identity = version + &gs;
        for name in ["GS_OPTIONS", "GS_LIB", "GS_FONTPATH"] {
            identity += &format!("{:?}\n", std::env::var_os(name));
        }
        (cache.join("epstopdf"), converter, identity)
    });
}

/// The size of the first page, which is the one TeX shows. None for anything but a PDF.
fn page_size(bytes: &[u8]) -> Option<(f64, f64)> {
    use crate::shared_pdfread::{pr_close, pr_is_encrypted, pr_open, pr_page};
    if !bytes.starts_with(b"%PDF") {
        return None;
    }
    unsafe {
        let document = pr_open(bytes.as_ptr(), bytes.len());
        if document.is_null() {
            return None;
        }
        let mut page: crate::shared_pdfread::pr_page_info = std::mem::zeroed();
        let good = !pr_is_encrypted(document) && pr_page(document, 0, 1, &mut page);
        pr_close(document);
        let [left, bottom, right, top] = page.box_0;
        let (width, height) = (right - left, top - bottom);
        let size = if page.rotate % 180 == 0 { (width, height) } else { (height, width) };
        (good && width > 0. && height > 0.).then_some(size)
    }
}

/// Runs `program` on the figure in `work`, a folder of its own.
fn run(program: &Path, eps: &[u8], hires: bool, work: &Path, limit: Duration) -> Option<Vec<u8>> {
    // The names are ours, so no name from a document is read as an option or a pipe,
    // and TeX's rules for output files (openout_any) allow them.
    std::fs::write(work.join("figure.eps"), eps).ok()?;
    let mut command = Command::new(program);
    command
        .arg("--outfile=figure.pdf")
        .args(hires.then_some("--hires"))
        .arg("figure.eps")
        .current_dir(work)
        // Ghostscript leaves its scratch files behind when it is killed.
        .env("TMPDIR", work)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    let seconds = limit.as_secs().max(1);
    // The host may kill the helper at any time; a looping figure then ends by itself.
    unsafe {
        command.pre_exec(move || {
            // macOS refuses a limit for the address space.
            for (kind, value) in [(libc::RLIMIT_CPU, seconds), (libc::RLIMIT_FSIZE, MAX_FILE), (libc::RLIMIT_AS, MAX_ADDRESS_SPACE)] {
                let mut limit = std::mem::zeroed();
                libc::getrlimit(kind, &mut limit);
                limit.rlim_max = limit.rlim_max.min(value as _);
                limit.rlim_cur = limit.rlim_max;
                libc::setrlimit(kind, &limit);
            }
            Ok(())
        });
    }
    let mut child = command.spawn().ok()?;
    let full = || {
        let files = std::fs::read_dir(work).into_iter().flatten().flatten();
        files.filter_map(|file| file.metadata().ok()).map(|file| file.len()).sum::<u64>() > 2 * MAX_FILE
    };
    if !crate::mktexpk::finish(&mut child, limit, full) {
        return None;
    }
    std::fs::read(work.join("figure.pdf")).ok().filter(|pdf| page_size(pdf).is_some())
}

/// Converts into `folder`. Another helper may do the same at the same time.
fn convert(folder: &Path, program: &Path, job: &Job, limit: Duration) -> bool {
    let work = folder.join(format!("{}-{}.work", job.key, std::process::id()));
    let _ = std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&work);
    let made = run(program, &job.eps, job.key.ends_with(HIRES), &work, limit).is_some()
        && std::fs::rename(work.join("figure.pdf"), folder.join(&job.key)).is_ok();
    let _ = std::fs::remove_dir_all(&work);
    prune(folder, MAX_CACHE_FILES, MAX_CACHE_BYTES);
    made
}

/// Removes the figures that were not used for the longest time, and what helpers
/// that were killed left behind.
fn prune(folder: &Path, files: usize, bytes: u64) {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
        let Ok(file) = entry.metadata() else { continue };
        let Ok(used) = file.modified() else { continue };
        if file.is_file() {
            found.push((used, file.len(), entry.path()));
        } else if used.elapsed().is_ok_and(|age| age > Duration::from_secs(3600)) {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
    found.sort();
    let mut total: u64 = found.iter().map(|(_, size, _)| size).sum();
    let mut count = found.len();
    for (_, size, path) in found {
        if count <= files && total <= bytes {
            break;
        }
        let _ = std::fs::remove_file(path);
        count -= 1;
        total -= size;
    }
}

fn read(path: &Path) -> Option<(Vec<u8>, (f64, f64))> {
    let pdf = std::fs::read(path).ok()?;
    let Some(size) = page_size(&pdf) else {
        let _ = std::fs::remove_file(path);
        return None;
    };
    // `prune` goes by this time.
    let _ = std::fs::File::open(path).and_then(|file| file.set_modified(SystemTime::now()));
    Some((pdf, size))
}

fn work(folder: PathBuf, program: PathBuf) {
    loop {
        let job = {
            let mut maker = maker();
            let Some(job) = maker.queue.pop_front() else {
                maker.running -= 1;
                return;
            };
            job
        };
        let made = convert(&folder, &program, &job, TIME_LIMIT);
        eprintln!("[epstopdf] {} of {} bytes: {made}", job.key, job.eps.len());
        let mut maker = maker();
        if made {
            maker.asked.insert(job.key.clone(), State::Made);
            maker.unused.insert(job.key);
            maker.since.get_or_insert_with(Instant::now);
        } else {
            maker.asked.insert(job.key, State::Failed);
        }
    }
}

/// The name of a figure for the functions below, and of its PDF in the folder. With
/// `hires` repstopdf takes the %%HiResBoundingBox. It reads the whole file, so keep it.
pub fn key(eps: &[u8], hires: bool) -> String {
    let identity = maker().setup.as_ref().map_or(String::new(), |(_, _, identity)| identity.clone());
    let md5 = crate::embedded_aux::md5;
    md5(format!("{identity}{} {}", eps.len(), md5(eps)).as_bytes()) + if hires { HIRES } else { "" }
}

/// The PDF that repstopdf makes of a figure. The first call for a new one only starts
/// the work: the interpreter draws the figure, and `take_made` says when to write the
/// pages again. A failure is not tried again in this session.
pub fn figure(eps: &[u8], key: &str) -> Figure {
    let mut maker = maker();
    let Some((folder, program, _)) = maker.setup.clone() else {
        return Figure::Unavailable;
    };
    let state = maker.asked.get(key).copied();
    match state {
        Some(State::Making) => return Figure::Making,
        Some(State::Failed) => return Figure::Unavailable,
        Some(State::Made) | None => {}
    }
    if let Some((pdf, size)) = read(&folder.join(key)) {
        maker.unused.remove(key);
        return Figure::Converted(pdf, size);
    }
    if state == Some(State::Made) {
        // Gone at once: another try could go on for ever.
        maker.asked.insert(key.into(), State::Failed);
        return Figure::Unavailable;
    }
    if maker.queue.iter().map(|job| job.eps.len()).sum::<usize>() + eps.len() > MAX_QUEUED && !maker.queue.is_empty() {
        return Figure::Unavailable;
    }
    maker.asked.insert(key.into(), State::Making);
    maker.queue.push_back(Job { key: key.into(), eps: eps.to_vec() });
    if maker.running < WORKERS && std::thread::Builder::new().spawn(move || work(folder, program)).is_ok() {
        maker.running += 1;
    }
    Figure::Making
}

/// Whether figures can be converted at all.
pub fn available() -> bool {
    maker().setup.is_some()
}

/// Whether the work on this figure has ended with a PDF.
pub fn made(key: &str) -> bool {
    maker().asked.get(key) == Some(&State::Made)
}

/// The interpreter draws this figure from now on.
pub fn reject(key: &str) {
    maker().asked.insert(key.into(), State::Failed);
}

/// Whether `take_made` can soon say yes.
pub fn working() -> bool {
    let maker = maker();
    maker.running > 0 || !maker.unused.is_empty()
}

/// True once when figures are ready that the pages do not show yet.
pub fn take_made() -> bool {
    let mut maker = maker();
    let ready = maker.since.is_some_and(|since| maker.running == 0 || since.elapsed() > PATIENCE);
    if ready {
        maker.since = None;
    }
    ready && !std::mem::take(&mut maker.unused).is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    const PDF: &str = "%PDF-1.4\n1 0 obj<</Type/Catalog/Pages 2 0 R>>endobj\n2 0 obj<</Type/Pages/Count 1/Kids[3 0 R]>>endobj\n3 0 obj<</Type/Page/Parent 2 0 R/MediaBox[0 0 100 80]>>endobj\ntrailer<</Root 1 0 R>>\n";

    struct Scratch(PathBuf);
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    impl Scratch {
        fn new(tag: &str) -> Self {
            let folder = std::env::temp_dir().join(format!("pitex-epstopdf-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&folder);
            std::fs::create_dir_all(folder.join("work")).unwrap();
            std::fs::write(folder.join("page.pdf"), PDF).unwrap();
            Self(folder)
        }
        /// A stand-in for repstopdf that runs `body`; $good is a PDF.
        fn program(&self, body: &str) -> PathBuf {
            let path = self.0.join("program");
            let text = format!("#!/bin/sh\ngood='{}'\n{body}\n", self.0.join("page.pdf").display());
            // Written elsewhere first: a test beside this one may fork while the file is open.
            std::fs::write(self.0.join("text"), text).unwrap();
            assert!(Command::new("cp").arg(self.0.join("text")).arg(&path).status().unwrap().success());
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
            path
        }
        fn run(&self, program: &Path, hires: bool, limit: Duration) -> Option<Vec<u8>> {
            let work = self.0.join("work");
            let _ = std::fs::remove_dir_all(&work);
            std::fs::create_dir(&work).unwrap();
            run(program, b"%!PS figure", hires, &work, limit)
        }
    }

    #[test]
    fn the_program_sees_only_our_names_in_a_folder_of_its_own() {
        let scratch = Scratch::new("names");
        let limit = Duration::from_secs(10);
        let program = scratch.program("test \"$(cat figure.eps)\" = '%!PS figure' || exit 1\necho \"$* $PWD $TMPDIR\" > ../said\ncp \"$good\" figure.pdf");
        assert_eq!(scratch.run(&program, false, limit).unwrap(), PDF.as_bytes());
        let work = scratch.0.join("work").canonicalize().unwrap();
        let said = || std::fs::read_to_string(scratch.0.join("said")).unwrap();
        assert_eq!(said(), format!("--outfile=figure.pdf figure.eps {} {}\n", work.display(), scratch.0.join("work").display()));
        assert!(scratch.run(&program, true, limit).is_some());
        assert!(said().starts_with("--outfile=figure.pdf --hires figure.eps "));
    }
    #[test]
    fn what_is_no_good_pdf_is_a_failure() {
        let scratch = Scratch::new("failures");
        let limit = Duration::from_secs(10);
        for body in [
            "cp \"$good\" figure.pdf; exit 1",
            "exit 0",
            "echo garbage > figure.pdf",
            "printf '%%PDF-1.4 cut off' > figure.pdf",
            "cp \"$good\" figure.pdf; kill -9 $$",
        ] {
            assert_eq!(scratch.run(&scratch.program(body), false, limit), None, "{body}");
        }
        assert_eq!(scratch.run(&scratch.0.join("missing"), false, limit), None);
    }
    #[test]
    fn a_conversion_that_hangs_is_stopped_with_its_children() {
        let scratch = Scratch::new("hang");
        let program = scratch.program("trap '' TERM\nsleep 600 &\necho $! > ../child\nwait\nwhile :; do sleep 600; done");
        let start = Instant::now();
        assert_eq!(scratch.run(&program, false, Duration::from_secs(3)), None);
        assert!(start.elapsed() < Duration::from_secs(20));
        let child: libc::pid_t = std::fs::read_to_string(scratch.0.join("child")).unwrap().trim().parse().unwrap();
        // The orphan is reaped by init, which may take a moment.
        let gone = (0..500).any(|_| {
            std::thread::sleep(Duration::from_millis(20));
            unsafe { libc::kill(child, 0) != 0 }
        });
        assert!(gone, "the child outlived its group");
    }
    #[test]
    fn a_conversion_that_fills_the_disk_is_stopped() {
        let scratch = Scratch::new("full");
        // Files without data have a size, too, but take no place.
        let program = scratch.program("for i in 1 2 3; do dd if=/dev/zero of=scratch$i bs=1048576 count=0 seek=200; done\nsleep 600");
        let start = Instant::now();
        assert_eq!(scratch.run(&program, false, Duration::from_secs(60)), None);
        assert!(start.elapsed() < Duration::from_secs(30));
    }
    #[test]
    fn the_folder_keeps_the_figures_that_were_used_last() {
        let scratch = Scratch::new("prune");
        let folder = scratch.0.join("work");
        let names = || {
            let mut names: Vec<_> = std::fs::read_dir(&folder).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
            names.sort();
            names.concat()
        };
        let age = |name: &str, minutes: u64| {
            let file = std::fs::File::open(folder.join(name)).unwrap();
            file.set_modified(SystemTime::now() - Duration::from_secs(60 * minutes)).unwrap();
        };
        for (minutes, name) in ["a", "b", "c", "d"].iter().enumerate() {
            std::fs::write(folder.join(name), PDF).unwrap();
            age(name, 10 - minutes as u64);
        }
        std::fs::create_dir(folder.join("Killed.work")).unwrap();
        std::fs::create_dir(folder.join("Running.work")).unwrap();
        age("Killed.work", 120);
        let size = PDF.len() as u64;
        prune(&folder, 4, 4 * size);
        assert_eq!(names(), "Running.workabcd");
        assert_eq!(read(&folder.join("a")).unwrap().1, (100., 80.));
        prune(&folder, 3, 4 * size);
        assert_eq!(names(), "Running.workacd", "a was used just now");
        prune(&folder, 4, 2 * size + 1);
        assert_eq!(names(), "Running.workad");
        // What is damaged goes, so that the figure is converted again.
        std::fs::write(folder.join("d"), "%PDF").unwrap();
        assert!(read(&folder.join("d")).is_none());
        assert_eq!(names(), "Running.worka");
    }
    #[test]
    fn a_conversion_that_fails_leaves_nothing_behind() {
        let scratch = Scratch::new("leftovers");
        let folder = scratch.0.join("work");
        let killed = folder.join("Killed.work");
        std::fs::create_dir(&killed).unwrap();
        std::fs::write(killed.join("figure.eps"), "%!PS").unwrap();
        std::fs::File::open(&killed).unwrap().set_modified(SystemTime::now() - Duration::from_secs(7200)).unwrap();
        let job = Job { key: "key".into(), eps: b"%!PS".to_vec() };
        assert!(!convert(&folder, &scratch.program("exit 1"), &job, Duration::from_secs(10)));
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 0);
    }
    /// The only test of the state that a session shares.
    #[test]
    fn a_figure_is_converted_once_and_a_failure_is_not_tried_again() {
        let scratch = Scratch::new("session");
        let folder = scratch.0.join("epstopdf");
        let program = scratch.program("echo x >> ../../runs\ngrep -q good figure.eps && cp \"$good\" figure.pdf");
        let figure = |eps: &[u8]| super::figure(eps, &key(eps, false));
        assert!(!available() && matches!(figure(b"%!PS good"), Figure::Unavailable));
        maker().setup = Some((folder.clone(), program, "version 1".into()));
        let finish = |eps: &[u8]| {
            let key = key(eps, false);
            assert!(matches!(figure(eps), Figure::Making), "nothing was started");
            assert!(matches!(figure(eps), Figure::Making | Figure::Converted(..) | Figure::Unavailable));
            for _ in 0..1500 {
                if maker().asked.get(&key) != Some(&State::Making) && maker().running == 0 {
                    return key;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            panic!("no end");
        };
        let runs = || std::fs::read(scratch.0.join("runs")).unwrap().len() / 2;
        let key = finish(b"%!PS good");
        assert!(made(&key) && working());
        assert!(take_made() && !take_made() && !working());
        assert!(matches!(figure(b"%!PS good"), Figure::Converted(pdf, (100., 80.)) if pdf == PDF.as_bytes()));
        assert_eq!(runs(), 1);
        // The pages that a session writes with the figure need not be written again.
        finish(b"%!PS another good one");
        assert!(matches!(figure(b"%!PS another good one"), Figure::Converted(..)));
        assert!(!take_made());
        let key = finish(b"%!PS bad");
        assert!(!made(&key) && !take_made() && !working());
        assert!(matches!(figure(b"%!PS bad"), Figure::Unavailable));
        assert_eq!(runs(), 3);
        // Another session finds the first figure, but not with another Ghostscript.
        maker().asked.clear();
        assert!(matches!(figure(b"%!PS good"), Figure::Converted(..)));
        maker().setup.as_mut().unwrap().2 = "version 2".into();
        finish(b"%!PS good");
        assert_eq!(runs(), 4);
        assert!(take_made());
        // A result that disappears at once is not made again and again.
        std::fs::remove_dir_all(&folder).unwrap();
        assert!(matches!(figure(b"%!PS good"), Figure::Unavailable));
        maker().setup = None;
    }
}
