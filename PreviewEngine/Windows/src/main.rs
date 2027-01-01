//! Windows editing preview: persistent protocol peer, isolated source
//! snapshots, cancellable full XeLaTeX passes, and source-mapped SyncTeX.
//! Unlike the Unix engine, this backend does not use fork checkpoints.
mod process_tree;
mod synctex;

use flate2::read::GzDecoder;
use process_tree::ProcessTree;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::io::{self, BufRead, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant, SystemTime};

const MAX_PUBLICATIONS: usize = 4;
const PASS_TIMEOUT: Duration = Duration::from_secs(60);
/// Nothing in a project has this name; no leading dot, `openout_any=p` refuses it.
const BIBLIOGRAPHY_JOB: &str = "pitex-bibliography";
const MAX_PASSES: u8 = 3;
/// What a pass makes for the reader; the next pass starts from the rest.
const FINISHED: [&str; 3] = ["pdf", "synctex", "synctex.gz"];
// An update lets the running generation finish and publish unless it has
// one pass that has taken this many times the last finished generation's time.
const SUPERSEDE_FACTOR: u32 = 3;
// The generation time assumed before one has succeeded, so the first and
// slowest compile is not given up at the next keystroke.
const FIRST_RUN_BASELINE: Duration = Duration::from_secs(10);
// The app's walk caps (Mac/Sources/AppShell/FolderScanLimits.swift). A
// bigger project is refused instead of copied into %TEMP% without a bound.
const MAX_SCAN_ENTRIES: usize = 50_000;
const MAX_SCAN_DIRECTORIES: usize = 2_000;
const MAX_SNAPSHOT_BYTES: u64 = 1 << 30;

/// What one snapshot walk has seen and counted against the caps.
#[derive(Default)]
struct Walk {
    tree: BTreeMap<PathBuf, Entry>,
    entries: usize,
    directories: usize,
    bytes: u64,
}

impl Walk {
    fn check(&self) -> io::Result<()> {
        let over = if self.entries > MAX_SCAN_ENTRIES {
            format!("{MAX_SCAN_ENTRIES} files and folders")
        } else if self.directories > MAX_SCAN_DIRECTORIES {
            format!("{MAX_SCAN_DIRECTORIES} folders")
        } else if self.bytes > MAX_SNAPSHOT_BYTES {
            format!("{} MiB of files", MAX_SNAPSHOT_BYTES >> 20)
        } else {
            return Ok(());
        };
        Err(io::Error::other(format!(
            "The project folder is too large: the preview copies at most {over}. Open the folder that holds the document."
        )))
    }
}

/// Copies the project file `source` to `target`, with its date: `epstopdf`
/// converts a figure again when it is newer than the PDF beside it. False, and
/// no `target`, when `source` cannot be read to its end.
fn copy_readable(source: &Path, target: &Path) -> io::Result<bool> {
    let Ok(mut source) = File::open(source) else { return Ok(false) };
    let mut copy = File::create(target)?;
    let mut buffer = vec![0; 64 * 1024];
    loop {
        match source.read(&mut buffer) {
            Ok(0) => {
                if let Ok(modified) = source.metadata().and_then(|meta| meta.modified()) {
                    let _ = copy.set_modified(modified);
                }
                return Ok(true);
            }
            Ok(count) => copy.write_all(&buffer[..count])?,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => {
                drop(copy);
                fs::remove_file(target)?;
                return Ok(false);
            }
        }
    }
}

fn emit(value: Value) {
    let mut stdout = io::stdout().lock();
    let _ = serde_json::to_writer(&mut stdout, &value);
    let _ = stdout.write_all(b"\n");
    let _ = stdout.flush();
}

fn error(code: &str, message: impl std::fmt::Display) {
    emit(json!({"event":"error", "code":code, "message":message.to_string()}));
}

/// TeX accepts ordinary drive/UNC paths, not Rust's verbatim \\?\ paths.
fn tex_path(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        let text = path.to_string_lossy();
        if let Some(unc) = text.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{unc}"));
        }
        if let Some(drive) = text.strip_prefix(r"\\?\") {
            return PathBuf::from(drive);
        }
    }
    path
}

fn remove_file_if_present(path: &Path) -> io::Result<()> {
    #[cfg(windows)]
    if let Ok(meta) = fs::metadata(path) {
        let mut permissions = meta.permissions();
        if permissions.readonly() {
            permissions.set_readonly(false);
            let _ = fs::set_permissions(path, permissions);
        }
    }
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

/// Removes the TeX inputs and the BibTeX databases and styles an earlier
/// generation's TeX wrote.
fn remove_written_inputs(directory: &Path) -> io::Result<()> {
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type()?.is_dir() {
            remove_written_inputs(&path)?;
        } else if path.extension().is_some_and(|e| ["tex", "bib", "bst"].iter().any(|written| e.eq_ignore_ascii_case(written))) {
            remove_file_if_present(&path)?;
        }
    }
    Ok(())
}

/// The `.tex` files TeX wrote under `directory`, by their path below it with `/`.
fn written_inputs(directory: &Path, below: &str, found: &mut BTreeMap<String, Vec<u8>>) {
    for entry in fs::read_dir(directory).into_iter().flatten().flatten() {
        let path = entry.path();
        let name = format!("{below}{}", entry.file_name().to_string_lossy());
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            written_inputs(&path, &format!("{name}/"), found);
        } else if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("tex")) {
            found.insert(name, fs::read(&path).unwrap_or_default());
        }
    }
}

/// Removes index files (`.idx`, `.ind`, `.ilg`) left in `build` by an earlier
/// generation so a warm start never reuses a stale index.
fn remove_written_indices(directory: &Path) -> io::Result<()> {
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type()?.is_dir() {
            remove_written_indices(&path)?;
        } else if path
            .extension()
            .is_some_and(|e| ["idx", "ind", "ilg"].iter().any(|ext| e.eq_ignore_ascii_case(ext)))
        {
            remove_file_if_present(&path)?;
        }
    }
    Ok(())
}

/// Collects regular `*.idx` files under `directory` as relative paths.
fn written_idx_files(directory: &Path, below: &Path, found: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(directory).into_iter().flatten().flatten() {
        let path = entry.path();
        let rel = below.join(entry.file_name());
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            written_idx_files(&path, &rel, found);
        } else if entry.file_type().is_ok_and(|kind| kind.is_file())
            && path.extension().is_some_and(|e| e.eq_ignore_ascii_case("idx"))
        {
            found.push(rel);
        }
    }
}

/// Whether `log` records TeX opening `name` for output (`\openoutN = \`name'.`).
fn log_opened_output(log: &str, name: &OsStr) -> bool {
    let name = name.to_string_lossy();
    log.lines().any(|line| {
        let Some(rest) = line.strip_prefix("\\openout") else {
            return false;
        };
        let Some((_, target)) = rest.split_once(" = `") else {
            return false;
        };
        let Some(target) = target.strip_suffix("'.") else {
            return false;
        };
        let target = target.trim_matches('"');
        let target = target
            .strip_prefix("./")
            .or_else(|| target.strip_prefix(".\\"))
            .unwrap_or(target);
        if cfg!(windows) {
            target.eq_ignore_ascii_case(&name)
        } else {
            target == name.as_ref()
        }
    })
}

fn canonical(path: &Path) -> io::Result<PathBuf> {
    path.canonicalize().map(tex_path)
}

struct Config {
    root: PathBuf,
    main: PathBuf,
    out: PathBuf,
    /// An explicit executable (`--engine`, `PITEX_PREVIEW_TEX_ENGINE`).
    engine: Option<OsString>,
    /// The build command's engine the app passes, as to the Unix helper.
    program: Option<String>,
}

fn config() -> Result<Config, String> {
    let mut root = None;
    let mut main = None;
    let mut out = None;
    let mut engine = std::env::var_os("PITEX_PREVIEW_TEX_ENGINE");
    let mut args = std::env::args_os().skip(1);
    while let Some(arg) = args.next() {
        let value = args
            .next()
            .ok_or_else(|| format!("Missing value for {}", arg.to_string_lossy()))?;
        match arg.to_str() {
            Some("--root") => root = Some(PathBuf::from(value)),
            Some("--main") => main = Some(PathBuf::from(value)),
            Some("--out") => out = Some(PathBuf::from(value)),
            Some("--engine") => engine = Some(value),
            Some("--cache") => {} // Formats belong to the installed TeX distribution.
            _ => return Err(format!("Unknown option: {}", arg.to_string_lossy())),
        }
    }
    let root = canonical(&root.ok_or("--root is required")?).map_err(|e| e.to_string())?;
    let supplied_main = main.ok_or("--main is required")?;
    let main_path = canonical(&root.join(&supplied_main)).map_err(|e| e.to_string())?;
    let main = main_path
        .strip_prefix(&root)
        .map_err(|_| "Main file must be inside the project")?
        .to_path_buf();
    if !main_path.is_file() {
        return Err("Main file is not a file".into());
    }
    let out = out.ok_or("--out is required")?;
    fs::create_dir_all(&out).map_err(|e| e.to_string())?;
    let out = canonical(&out).map_err(|e| e.to_string())?;
    if out == root || root.starts_with(&out) {
        return Err("Session output must not contain the project".into());
    }
    Ok(Config {
        root,
        main,
        out,
        engine,
        program: std::env::var("PITEX_PREVIEW_PROGRAM")
            .ok()
            .filter(|p| p == "pdflatex" || p == "xelatex"),
    })
}

/// `% !TEX program = x` or `% !TEX TS-program = x` among the leading comment
/// lines, as the Unix engine reads it.
fn magic_program(source: &str) -> Option<String> {
    let source = source.strip_prefix('\u{feff}').unwrap_or(source);
    for line in source.lines() {
        let line = line.trim().to_ascii_lowercase();
        if line.is_empty() {
            continue;
        }
        let comment = line.strip_prefix('%')?;
        let Some(rest) = comment.trim_start().strip_prefix("!tex") else {
            continue;
        };
        let rest = rest.trim_start();
        let rest = rest.strip_prefix("ts-").unwrap_or(rest);
        let Some(value) = rest
            .strip_prefix("program")
            .and_then(|r| r.trim_start().strip_prefix('='))
        else {
            continue;
        };
        return value.split_whitespace().next().map(str::to_string);
    }
    None
}

fn relative_inside(root: &Path, path: &Path) -> Result<PathBuf, String> {
    let rel = path
        .strip_prefix(root)
        .map_err(|_| "Override is outside the project".to_string())?;
    if rel.as_os_str().is_empty()
        || rel
            .components()
            .any(|c| !matches!(c, Component::Normal(_) | Component::CurDir))
    {
        return Err("Override must name a project file without parent traversal".into());
    }
    Ok(rel.to_path_buf())
}

/// Existing files resolve through symlinks; new buffers use a lexical path
/// inside the canonical project. Never let an override escape the snapshot.
/// Returns the canonical relative path and, when different, the validated
/// lexical relative path so case-only renames retire the previous spelling.
fn relative_aliases(root: &Path, supplied: &str) -> Result<(PathBuf, Option<PathBuf>), String> {
    let path = PathBuf::from(supplied);
    let path = if path.is_absolute() {
        path
    } else {
        root.join(path)
    };
    let lexical = tex_path(path.clone());
    let resolved = canonical(&path).unwrap_or_else(|_| lexical.clone());
    let canonical_rel = relative_inside(root, &resolved)?;
    let lexical_rel = relative_inside(root, &lexical)
        .ok()
        .filter(|rel| rel != &canonical_rel);
    Ok((canonical_rel, lexical_rel))
}

fn fold_path(path: &Path) -> String {
    path.to_string_lossy().to_lowercase()
}

fn is_folded_alias(path: &Path, files: &HashSet<String>, dirs: &HashSet<String>) -> bool {
    if !files.is_empty() && files.contains(&fold_path(path)) {
        return true;
    }
    if !dirs.is_empty() {
        return path
            .ancestors()
            .any(|ancestor| !ancestor.as_os_str().is_empty() && dirs.contains(&fold_path(ancestor)));
    }
    false
}

#[derive(Clone, PartialEq, Eq)]
enum Stamp {
    Disk(u64, Option<SystemTime>),
    Buffer(String),
}

/// One project-relative name in the source snapshot.
#[derive(Clone, PartialEq, Eq)]
enum Entry {
    Directory,
    File(Stamp),
}

struct Running {
    tree: ProcessTree,
    generation: u64,
    /// The TeX pass this run is, or precedes when it is the bibliography tool.
    pass: u8,
    bibliography: bool,
    /// The build `.bbl` bytes as they existed before pass 1 started.
    bbl_before: Option<Vec<u8>>,
    /// Whether pass 1's TeX itself wrote `build/<job>.bbl` in this generation.
    tex_wrote_bbl: bool,
    /// The contents lists and `.aux` values as this run found them.
    lists: BTreeMap<String, Vec<u8>>,
    /// The `.tex` files the paper wrote before this run.
    inputs: BTreeMap<String, Vec<u8>>,
    /// How many figures were converted before this run.
    figures: usize,
    started: Instant,
    total_started: Instant,
}

struct PublicationStage(PathBuf);
impl Drop for PublicationStage {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Session {
    cfg: Config,
    overrides: BTreeMap<PathBuf, String>,
    materialized: HashMap<PathBuf, Entry>,
    generation: u64,
    pending: bool,
    running: Option<Running>,
    completed: Option<(u64, Instant)>,
    publications: BTreeMap<u64, PathBuf>,
    seq: u64,
    // A source change invalidates a previous compiler output, so outputs are
    // reset for every new generation. Auxiliaries (.aux, .toc, .out) are kept
    // only after a pass that exited cleanly; a killed pass can truncate them.
    // `warm` names the engine that wrote them; another engine starts cold.
    work: PathBuf,
    build: PathBuf,
    warm: Option<OsString>,
    warm_start: bool,
    /// Whether `build/<job>.bbl` currently on disk was written by TeX itself
    /// (e.g. `filecontents*`) rather than BibTeX/Biber, so warm starts remove
    /// it before pass 1 and let TeX regenerate it fresh.
    bbl_written_by_tex: bool,
    /// How long the last successful generation took, from its first pass.
    last_duration: Option<Duration>,
    /// The pages of the pass set aside, and of a restored one: the log of the
    /// fatal pass after it does not tell.
    finished_pages: usize,
    restored_pages: Option<usize>,
}

impl Session {
    fn new(cfg: Config) -> Self {
        Self {
            work: cfg.out.join("sources"),
            build: cfg.out.join("build"),
            warm: None,
            warm_start: false,
            bbl_written_by_tex: false,
            last_duration: None,
            finished_pages: 0,
            restored_pages: None,
            cfg,
            overrides: BTreeMap::new(),
            materialized: HashMap::new(),
            generation: 0,
            pending: false,
            running: None,
            completed: None,
            publications: BTreeMap::new(),
            seq: 0,
        }
    }

    fn request(&mut self, request: Value) -> bool {
        match request["op"].as_str() {
            Some("quit") => return false,
            Some("release") => {
                if let Some(dir) = request["seq"]
                    .as_u64()
                    .and_then(|seq| self.publications.remove(&seq))
                {
                    let _ = fs::remove_dir_all(dir);
                }
            }
            Some("update") => {
                let Some(generation) = request["generation"]
                    .as_u64()
                    .filter(|g| *g > self.generation)
                else {
                    error("protocol", "Update generation must increase");
                    return true;
                };
                let result = (|| -> Result<_, String> {
                    let files = request["files"]
                        .as_array()
                        .ok_or("files must be an array")?;
                    let closed = request["closed"]
                        .as_array()
                        .ok_or("closed must be an array")?;
                    let mut replacements = Vec::new();
                    let mut removals = Vec::new();
                    for file in files {
                        let path = file["path"].as_str().ok_or("file.path must be a string")?;
                        let text = file["text"].as_str().ok_or("file.text must be a string")?;
                        let (canonical_rel, lexical_rel) = relative_aliases(&self.cfg.root, path)?;
                        replacements.push((canonical_rel, lexical_rel, text.to_owned()));
                    }
                    for path in closed {
                        removals.push(relative_aliases(
                            &self.cfg.root,
                            path.as_str().ok_or("closed path must be a string")?,
                        )?);
                    }
                    Ok((replacements, removals))
                })();
                let (replacements, removals) = match result {
                    Ok(delta) => delta,
                    Err(message) => {
                        error("protocol", message);
                        return true;
                    }
                };
                for (path, lexical) in removals {
                    self.retire_override(&path, lexical.as_deref());
                }
                for (path, lexical, text) in replacements {
                    self.retire_override(&path, lexical.as_deref());
                    self.overrides.insert(path, text);
                }
                self.generation = generation;
                self.pending = true;
                self.cancel_if_superseded();
            }
            _ => error("protocol", "Unknown request operation"),
        }
        true
    }

    /// Retires the canonical key, its previously validated lexical spelling,
    /// and any existing override whose path canonicalizes to the same file,
    /// while preserving genuinely distinct paths.
    fn retire_override(&mut self, canonical_rel: &Path, lexical_rel: Option<&Path>) {
        self.overrides.remove(canonical_rel);
        if let Some(lexical) = lexical_rel {
            self.overrides.remove(lexical);
        }
        if self.overrides.is_empty() {
            return;
        }
        let target = self.cfg.root.join(canonical_rel);
        let aliases: Vec<PathBuf> = self
            .overrides
            .keys()
            .filter(|key| {
                canonical(&self.cfg.root.join(key))
                    .ok()
                    .is_some_and(|resolved| resolved == target)
            })
            .cloned()
            .collect();
        for alias in aliases {
            self.overrides.remove(&alias);
        }
    }

    /// Dropping the tree kills the compiler and every child before its
    /// output directory can be reset or sources can be changed. A run that
    /// is on time finishes and publishes first; one far over the last
    /// generation's time is likely stuck, so a newer generation replaces it.
    /// Each pass is timed by itself: a document with an error is redone cold in
    /// several passes, and typing on must not keep it from ever publishing.
    fn cancel_if_superseded(&mut self) {
        let Some(run) = &self.running else { return };
        if superseded(run.started.elapsed(), self.last_duration) {
            self.stop_run();
        }
    }

    /// The figure PDFs `repstopdf` finished stay for the next generation; the one
    /// it was writing when it was killed looks newer than its figure, so it goes.
    fn stop_run(&mut self) {
        self.running = None;
        for figure in self.converted_figures() {
            let unfinished = fs::read(&figure)
                .is_ok_and(|pdf| !pdf[pdf.len().saturating_sub(1024)..].windows(5).any(|bytes| bytes == b"%%EOF"));
            if unfinished {
                let _ = remove_file_if_present(&figure);
            }
        }
    }

    fn converted_figures(&self) -> impl Iterator<Item = PathBuf> + '_ {
        self.materialized.keys().filter_map(|path| self.converted_figure(path)).flatten().map(|figure| self.work.join(figure))
    }

    /// Where the PDF made of the EPS figure `path` is in the snapshot: beside it,
    /// or beside the paper with the `epstopdf` option `outdir=./`.
    fn converted_figure(&self, path: &Path) -> Option<[PathBuf; 2]> {
        let extension = path.extension()?.to_str().filter(|e| e.eq_ignore_ascii_case("eps"))?;
        let mut name = path.file_stem()?.to_os_string();
        name.push(format!("-{extension}-converted-to.pdf"));
        Some([path.with_file_name(&name), self.main_parent().unwrap_or(Path::new("")).join(name)])
    }

    /// A file or folder that cannot be read (one another program holds open
    /// alone, a system folder) is left out; if TeX needs it, TeX's own
    /// message names it (R11W-06).
    fn snapshot_directory(&self, directory: &Path, walk: &mut Walk) -> io::Result<()> {
        walk.directories += 1;
        walk.check()?;
        let entries = match fs::read_dir(directory) {
            Ok(entries) => entries,
            Err(error) if directory == self.cfg.root => return Err(error),
            Err(_) => return Ok(()),
        };
        for entry in entries {
            let Ok(entry) = entry else { continue };
            walk.entries += 1;
            walk.check()?;
            let path = entry.path();
            let relative = path.strip_prefix(&self.cfg.root).unwrap().to_path_buf();
            let name = entry.file_name();
            if matches!(
                name.to_str(),
                Some(
                    ".git"
                        | ".hg"
                        | ".svn"
                        | ".pitex-live"
                        | ".pitex-preview"
                        | "node_modules"
                        | ".venv"
                        | "venv"
                        | "__pycache__"
                )
            ) || path.starts_with(&self.cfg.out)
                // TeX for Windows starts `cmd.exe` from the paper's own folder
                // if there is one; no paper needs a program.
                || path.extension().is_some_and(|e| e.eq_ignore_ascii_case("exe"))
            {
                continue;
            }
            let Ok(kind) = entry.file_type() else { continue };
            // Do not traverse directory symlinks/junctions (cycles and large
            // unrelated trees). File symlinks are materialized as normal files.
            if kind.is_dir() && !kind.is_symlink() {
                self.snapshot_directory(&path, walk)?;
                walk.tree.insert(relative, Entry::Directory);
            } else if path.is_file() {
                // Under the canonical root only a symlink can resolve elsewhere.
                let canonical_relative = kind
                    .is_symlink()
                    .then(|| canonical(&path).ok())
                    .flatten()
                    .and_then(|path| {
                        path.strip_prefix(&self.cfg.root)
                            .ok()
                            .map(Path::to_path_buf)
                    });
                // A file symlink is materialized in the snapshot. Every
                // alias must use the override for its canonical target.
                let override_text = self.overrides.get(&relative).or_else(|| {
                    canonical_relative
                        .as_ref()
                        .and_then(|path| self.overrides.get(path))
                });
                let stamp = match override_text {
                    Some(text) => {
                        walk.bytes += text.len() as u64;
                        Stamp::Buffer(text.clone())
                    }
                    None => {
                        let Ok(meta) = fs::metadata(&path) else { continue };
                        walk.bytes += meta.len();
                        Stamp::Disk(meta.len(), meta.modified().ok())
                    }
                };
                walk.check()?;
                walk.tree.insert(relative, Entry::File(stamp));
            }
        }
        Ok(())
    }

    fn snapshot(&mut self) -> io::Result<()> {
        fs::create_dir_all(&self.work)?;
        let mut walk = Walk::default();
        self.snapshot_directory(&self.cfg.root, &mut walk)?;
        let mut tree = walk.tree;
        // A buffer with no file on disk brings its folders along; a directory
        // on disk keeps its name.
        for (path, text) in &self.overrides {
            for folder in path.ancestors().skip(1) {
                if !folder.as_os_str().is_empty() {
                    tree.entry(folder.to_path_buf()).or_insert(Entry::Directory);
                }
            }
            tree.entry(path.clone())
                .or_insert_with(|| Entry::File(Stamp::Buffer(text.clone())));
        }
        // A name that is gone, or changed between file and directory, leaves
        // the snapshot before anything is written in its place.
        let stale: Vec<_> = self
            .materialized
            .iter()
            .filter(|(path, old)| {
                tree.get(*path).map(std::mem::discriminant) != Some(std::mem::discriminant(*old))
            })
            .map(|(path, _)| path.clone())
            .collect();
        let mut stale_files = HashSet::new();
        let mut stale_dirs = HashSet::new();
        for path in stale {
            let target = self.work.join(&path);
            let removed = match self.materialized[&path] {
                Entry::Directory => {
                    stale_dirs.insert(fold_path(&path));
                    fs::remove_dir_all(target)
                }
                Entry::File(_) => {
                    stale_files.insert(fold_path(&path));
                    remove_file_if_present(&target)
                }
            };
            match removed {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
            self.materialized.remove(&path);
        }
        if !stale_files.is_empty() || !stale_dirs.is_empty() {
            self.materialized
                .retain(|path, _| !is_folded_alias(path, &stale_files, &stale_dirs));
        }
        if !self.materialized.is_empty() {
            let mut changed_files = HashSet::new();
            for (path, entry) in &tree {
                if matches!(entry, Entry::File(_)) && self.materialized.get(path) != Some(entry) {
                    changed_files.insert(fold_path(path));
                    // TeX compares dates in whole seconds. Without its old PDF
                    // a changed figure is converted again in any case; one the
                    // project has is copied anew below.
                    for converted in self.converted_figure(path).into_iter().flatten() {
                        let _ = remove_file_if_present(&self.work.join(&converted));
                        changed_files.insert(fold_path(&converted));
                    }
                }
            }
            if !changed_files.is_empty() {
                self.materialized.retain(|path, entry| {
                    !matches!(entry, Entry::File(_))
                        || tree.get(path) != Some(entry)
                        || !changed_files.contains(&fold_path(path))
                });
            }
        }
        // A directory sorts before the names inside it.
        for (path, entry) in tree {
            if self.materialized.get(&path) == Some(&entry) {
                continue;
            }
            let target = self.work.join(&path);
            match &entry {
                Entry::Directory => fs::create_dir_all(&target)?,
                Entry::File(Stamp::Buffer(text)) => {
                    remove_file_if_present(&target)?;
                    fs::write(&target, text)?;
                }
                Entry::File(Stamp::Disk(..)) => {
                    // Remove any prior target and stream into a fresh normal
                    // file so Windows hidden/read-only/system attributes from
                    // the project file are never copied onto the snapshot.
                    remove_file_if_present(&target)?;
                    if !copy_readable(&self.cfg.root.join(&path), &target)? {
                        self.materialized.remove(&path);
                        continue;
                    }
                }
            }
            self.materialized.insert(path, entry);
        }
        self.warm_start = self.warm.take() == Some(self.engine());
        if self.warm_start {
            // A stale log or PDF must never be published for this generation,
            // and an old .bcf would start Biber after biblatex is dropped.
            for extension in ["pdf", "log", "synctex", "synctex.gz", "bcf"] {
                remove_file_if_present(&self.artifact(extension))?;
            }
            fs::create_dir_all(&self.build)?;
            if self.bbl_written_by_tex {
                remove_file_if_present(&self.artifact("bbl"))?;
                self.bbl_written_by_tex = false;
            }
            // TeX writes the inputs and databases it still needs again; one the
            // paper no longer writes must not be read or hide the project's.
            remove_written_inputs(&self.build)?;
            remove_written_indices(&self.build)?;
            self.mirror_build_directories()
        } else {
            self.clear_build()
        }
    }

    fn main_parent(&self) -> Option<&Path> {
        self.cfg
            .main
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
    }

    fn main_dir(&self) -> PathBuf {
        match self.main_parent() {
            Some(parent) => self.work.join(parent),
            None => self.work.clone(),
        }
    }

    /// Mirror snapshot subdirectories under `build` so `\include{folder/file}`
    /// can create `<build>/folder/file.aux` under `-output-directory`.
    fn mirror_build_directories(&self) -> io::Result<()> {
        let base = self.main_parent().unwrap_or_else(|| Path::new(""));
        for (path, entry) in &self.materialized {
            if !matches!(entry, Entry::Directory) {
                continue;
            }
            if let Ok(rel) = path.strip_prefix(base) {
                if !rel.as_os_str().is_empty() {
                    fs::create_dir_all(self.build.join(rel))?;
                }
            }
        }
        Ok(())
    }

    fn clear_build(&mut self) -> io::Result<()> {
        self.bbl_written_by_tex = false;
        match fs::remove_dir_all(&self.build) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        fs::create_dir_all(&self.build)?;
        self.mirror_build_directories()
    }

    /// The executable for this generation; only the allowlisted names come
    /// from the app or the document.
    fn engine(&self) -> OsString {
        if let Some(engine) = &self.cfg.engine {
            return engine.clone();
        }
        let pdflatex = match &self.cfg.program {
            Some(program) => program == "pdflatex",
            None => {
                let source = fs::read(self.work.join(&self.cfg.main)).unwrap_or_default();
                magic_program(&String::from_utf8_lossy(&source)).as_deref() == Some("pdflatex")
            }
        };
        if pdflatex { "pdflatex" } else { "xelatex" }.into()
    }

    /// `name` searches the source snapshot first, then the distribution
    /// (trailing separator). No original source is overwritten, even if an
    /// unsaved include is compiled.
    fn search_path(&self, command: &mut Command, name: &str, bibliography: bool) {
        let separator = if cfg!(windows) { ";" } else { ":" };
        let existing = std::env::var(name).unwrap_or_default();
        command.env(
            name,
            format_search_path(&self.cfg.main, bibliography, &existing, separator),
        );
    }

    fn spawn(
        &mut self,
        mut command: Command,
        generation: u64,
        pass: u8,
        bibliography: bool,
        tex_wrote_bbl: bool,
        total_started: Instant,
    ) -> io::Result<()> {
        let lists = self.contents_lists();
        let inputs = self.written_inputs();
        let bbl_before = if !bibliography && pass == 1 {
            fs::read(self.artifact("bbl")).ok()
        } else {
            None
        };
        // `cmd.exe`, which runs the trusted programs, would look for them
        // (`repstopdf.bat`) in the paper's folder first.
        command.env("NoDefaultCurrentDirectoryInExePath", "1");
        self.running = Some(Running {
            tree: ProcessTree::spawn(&mut command)?,
            generation,
            pass,
            bibliography,
            bbl_before,
            tex_wrote_bbl,
            lists,
            inputs,
            figures: self.converted_figures().filter(|figure| figure.is_file()).count(),
            started: Instant::now(),
            total_started,
        });
        Ok(())
    }

    /// BibTeX for `\bibdata` (natbib, biblatex's bibtex backend), else Biber
    /// for a biblatex control file, as the Unix engine converges citations.
    fn bibliography_tool(&self) -> Option<&'static str> {
        if self.bibliography_aux().windows(9).any(|w| w == b"\\bibdata{") {
            Some("bibtex")
        } else if self.artifact("bcf").is_file() {
            Some("biber")
        } else {
            None
        }
    }

    /// The main `.aux` with each `\include`d chapter's in place of the line
    /// naming it, as BibTeX reads them.
    fn bibliography_aux(&self) -> Vec<u8> {
        let main = fs::read(self.artifact("aux")).unwrap_or_default();
        let mut out = Vec::new();
        for line in main.split_inclusive(|&b| b == b'\n') {
            let chapter = std::str::from_utf8(line)
                .ok()
                .and_then(|line| line.trim_end().strip_prefix("\\@input{")?.strip_suffix('}'))
                .map(Path::new)
                .filter(|name| name.components().all(|c| matches!(c, Component::Normal(_) | Component::CurDir)));
            match chapter {
                Some(name) => out.extend(fs::read(self.build.join(name)).unwrap_or_default()),
                None => out.extend(line),
            }
        }
        // `./refs` is read from the paper's folder and nowhere else. The
        // paper's own build would find what TeX wrote there; here that is in
        // `build`, which only a bare name searches.
        for (command, extension) in [("\\bibdata{", "bib"), ("\\bibstyle{", "bst")] {
            out = self.bare_written_names(&out, command, extension);
        }
        out
    }

    fn bare_written_names(&self, aux: &[u8], command: &str, extension: &str) -> Vec<u8> {
        let mut out = Vec::with_capacity(aux.len());
        for line in aux.split_inclusive(|&b| b == b'\n') {
            let names = std::str::from_utf8(line)
                .ok()
                .and_then(|line| line.trim_end().strip_prefix(command)?.strip_suffix('}'));
            let Some(names) = names else {
                out.extend(line);
                continue;
            };
            let written = |name: &str| {
                let path = self.build.join(name);
                path.is_file() || path.with_file_name(format!("{}.{extension}", path.file_name().unwrap_or_default().to_string_lossy())).is_file()
            };
            let names: Vec<&str> = names
                .split(',')
                .map(|name| name.strip_prefix("./").filter(|bare| written(bare)).unwrap_or(name))
                .collect();
            out.extend(format!("{command}{}}}\n", names.join(",")).as_bytes());
        }
        out
    }

    /// Runs in the paper's own folder, as its own build does: `refs`, `./refs`
    /// and `../refs` resolve there, and no folder name has to survive the ANSI
    /// code page of an environment variable. The job name spares project files.
    fn start_bibliography(
        &mut self,
        tool: &str,
        generation: u64,
        total_started: Instant,
        tex_wrote_bbl: bool,
    ) -> io::Result<()> {
        let job = self.main_dir().join(BIBLIOGRAPHY_JOB);
        remove_file_if_present(&job.with_extension("bbl"))?;
        if tool == "biber" {
            fs::copy(self.artifact("bcf"), job.with_extension("bcf"))?;
        } else {
            fs::write(job.with_extension("aux"), self.bibliography_aux())?;
        }
        let capture = File::create(self.build.join("bibliography-output.log"))?;
        let mut command = Command::new(tool);
        if tool == "biber" {
            // Biber tries its working directory before BIBINPUTS.
            let build = work_relative_from_main(&self.cfg.main) + "/../build";
            command.arg(format!("--input-directory={build}"));
        }
        command
            .current_dir(self.main_dir())
            .arg(BIBLIOGRAPHY_JOB)
            .stdin(Stdio::null())
            .stdout(Stdio::from(capture.try_clone()?))
            .stderr(Stdio::from(capture));
        self.search_path(&mut command, "BIBINPUTS", true);
        self.search_path(&mut command, "BSTINPUTS", true);
        self.spawn(command, generation, 2, true, tex_wrote_bbl, total_started)
    }

    /// Whether a database a tool read is the project's, in the snapshot or by an
    /// absolute path. `IEEEabrv.bib` of the distribution and a file in `~/texmf`
    /// are not. BibTeX logs the name in the paper, Biber the path it found.
    fn project_database(&self, name: &str) -> bool {
        [&self.build, &self.main_dir(), &self.work]
            .iter()
            .flat_map(|folder| [folder.join(name), folder.join(format!("{name}.bib"))])
            .filter(|path| path.is_file())
            .filter_map(|path| canonical(&path).ok())
            .any(|path| path.starts_with(&self.cfg.root) || path.starts_with(&self.cfg.out))
    }

    /// Whether the bibliography tool failed because it could read none of the
    /// paper's databases. Both tools stop at the first one they cannot open.
    fn databases_missing(&self) -> bool {
        let output = fs::read(self.build.join("bibliography-output.log")).unwrap_or_default();
        let output = String::from_utf8_lossy(&output);
        if output.contains("ERROR - Cannot find '") {
            return !output
                .lines()
                .filter_map(|line| line.split_once("Found BibTeX data source '")?.1.strip_suffix('\''))
                .any(|path| self.project_database(path));
        }
        if !output.contains("I couldn't open database file ") {
            return false;
        }
        // BibTeX read the names before that one. Those REVTeX, biblatex and
        // achemso write themselves hold settings and footnotes, no references.
        let read = output.lines().filter(|line| line.starts_with("Database file #")).count();
        let aux = self.bibliography_aux();
        let aux = String::from_utf8_lossy(&aux);
        let names = aux.lines().find_map(|line| line.strip_prefix("\\bibdata{")).unwrap_or_default();
        let stem = self.cfg.main.file_stem().unwrap().to_string_lossy();
        let own = [format!("{stem}Notes"), format!("{stem}-blx"), format!("acs-{stem}")];
        names.split(',').take(read).all(|name| own.iter().any(|own| own == name) || !self.project_database(name))
    }

    /// Whether TeX wrote `build/<job>.bbl` during this pass (and not left over
    /// from an earlier BibTeX/Biber run on a warm start).
    fn tex_wrote_bbl(&self, bbl_before: Option<&[u8]>, pass_log: &str) -> bool {
        let bbl = self.artifact("bbl");
        let Ok(after) = fs::read(&bbl) else {
            return false;
        };
        match bbl_before {
            None => true,
            Some(before) => {
                after.as_slice() != before
                    || log_opened_output(pass_log, bbl.file_name().unwrap_or_default())
            }
        }
    }

    fn collect_bibliography(&mut self, succeeded: bool, tex_wrote_bbl: bool) -> io::Result<()> {
        let job = self.main_dir().join(BIBLIOGRAPHY_JOB);
        // A paper sent with its `.bbl` or writing one during this pass (e.g. via
        // `filecontents*`) keeps it when no database can be read.
        let supplied = self.main_dir().join(self.artifact("bbl").file_name().unwrap());
        if !succeeded && tex_wrote_bbl && self.databases_missing() {
            remove_file_if_present(&job.with_extension("bbl"))?;
            self.bbl_written_by_tex = true;
        } else if !succeeded && supplied.is_file() && self.databases_missing() {
            remove_file_if_present(&job.with_extension("bbl"))?;
            remove_file_if_present(&self.artifact("bbl"))?;
            self.bbl_written_by_tex = false;
        } else {
            self.bbl_written_by_tex = false;
        }
        for extension in ["bbl", "blg"] {
            match fs::rename(job.with_extension(extension), self.artifact(extension)) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
                _ => {}
            }
        }
        Ok(())
    }

    /// Runs installed `makeindex` in `build` for any `.idx` TeX wrote whose
    /// `.ind` is not already supplied by the author in the project snapshot.
    /// Never writes into the project folder. Returns whether any `.ind` changed.
    fn build_indices(&self) -> io::Result<bool> {
        let mut idx_files = Vec::new();
        written_idx_files(&self.build, Path::new(""), &mut idx_files);
        idx_files.sort();
        let mut changed = false;
        for rel_idx in idx_files {
            let rel_ind = rel_idx.with_extension("ind");
            let build_ind = self.build.join(&rel_ind);
            // Author-provided `.ind` beside the document always wins.
            if self.main_dir().join(&rel_ind).is_file() {
                remove_file_if_present(&build_ind)?;
                continue;
            }
            let before = fs::read(&build_ind).ok().unwrap_or_default();
            let status = Command::new("makeindex")
                .current_dir(&self.build)
                .env("NoDefaultCurrentDirectoryInExePath", "1")
                .arg("-q")
                .arg(file_argument(rel_idx.as_os_str()))
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            match status {
                Ok(_) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
                Err(e) => return Err(e),
            }
            let after = fs::read(&build_ind).ok().unwrap_or_default();
            if after != before {
                changed = true;
            }
        }
        Ok(changed)
    }

    fn start_pass(&mut self, generation: u64, pass: u8, total_started: Instant) -> io::Result<()> {
        self.restored_pages = None;
        if pass > 1 {
            self.set_finished_aside()?;
        }
        let capture = File::create(self.build.join("compiler-output.log"))?;
        let mut command = Command::new(self.engine());
        let main_name = self.cfg.main.file_name().unwrap();
        command
            .current_dir(self.main_dir())
            .arg("-interaction=nonstopmode")
            // The default of TeX Live, which MiKTeX knows by this name too: only
            // the programs the distribution trusts, such as `repstopdf`. They
            // write into the snapshot. Never `-shell-escape`: papers are untrusted.
            .arg("-shell-restricted")
            .arg("-synctex=-1")
            .arg(format!(
                "-output-directory={}",
                self.build.to_string_lossy()
            ))
            .arg(file_argument(main_name))
            .stdin(Stdio::null())
            .stdout(Stdio::from(capture.try_clone()?))
            .stderr(Stdio::from(capture));
        self.search_path(&mut command, "TEXINPUTS", false);
        self.spawn(command, generation, pass, false, false, total_started)
    }

    fn artifact(&self, extension: &str) -> PathBuf {
        let mut name = self.cfg.main.file_stem().unwrap().to_os_string();
        name.push(".");
        name.push(extension);
        self.build.join(name)
    }

    /// What the next pass reads and may print differently: the `.aux` values
    /// and the lists `\@writefile` fills. LaTeX does not warn when packages
    /// update `.aux` values or custom lists, nor when a label/citation changes
    /// alongside a duplicate label. A missing list prints like an empty one.
    fn contents_lists(&self) -> BTreeMap<String, Vec<u8>> {
        const KNOWN: [&[u8]; 7] = [
            b"\\relax",
            b"\\providecommand",
            b"\\citation",
            b"\\bibstyle",
            b"\\bibdata",
            b"\\@input",
            b"\\gdef \\@abspage@last",
        ];
        let mut found = BTreeMap::new();
        let mut values = Vec::new();
        let mut keep = false;
        for line in self.bibliography_aux().split_inclusive(|&byte| byte == b'\n') {
            if let Some(rest) = line.strip_prefix(b"\\@writefile{") {
                keep = false;
                let extension = rest.split(|&byte| byte == b'}').next().unwrap_or_default();
                if let Ok(extension) = std::str::from_utf8(extension) {
                    if !extension.is_empty()
                        && !extension.contains(['/', '\\'])
                        && !found.contains_key(extension)
                    {
                        found.insert(
                            extension.to_owned(),
                            fs::read(self.artifact(extension)).unwrap_or_default(),
                        );
                    }
                }
            } else if line.starts_with(b"\\") {
                keep = !KNOWN.iter().any(|known| line.starts_with(known));
                if keep {
                    values.extend_from_slice(line);
                }
            } else if keep {
                values.extend_from_slice(line);
            }
        }
        for extension in ["toc", "lof", "lot"] {
            found
                .entry(extension.to_owned())
                .or_insert_with(|| fs::read(self.artifact(extension)).unwrap_or_default());
        }
        found.insert(".aux".into(), values);
        found.retain(|_, bytes| !bytes.is_empty());
        found
    }

    fn written_inputs(&self) -> BTreeMap<String, Vec<u8>> {
        let mut found = BTreeMap::new();
        written_inputs(&self.build, "", &mut found);
        found
    }

    /// Whether a pass wrote an input anew that its log does not show it read: the
    /// paper may have looked for it earlier. TeX breaks long log lines,
    /// inside a character too, and MiKTeX may write `\`.
    fn missed_input(&self, before: &BTreeMap<String, Vec<u8>>) -> bool {
        let mut log = fs::read(self.artifact("log")).unwrap_or_default();
        log.retain(|byte| !b"\r\n".contains(byte));
        let log = String::from_utf8_lossy(&log).replace('\\', "/");
        self.written_inputs()
            .iter()
            .any(|(name, bytes)| before.get(name) != Some(bytes) && !log.contains(&format!("build/{name}")))
    }

    /// Keeps what a finished pass made while the next one runs, for a paper
    /// whose `.aux` or `.toc` breaks that one.
    fn set_finished_aside(&mut self) -> io::Result<()> {
        self.finished_pages = page_count(&fs::read(self.artifact("pdf")).unwrap_or_default(), &self.log());
        for extension in FINISHED {
            let kept = self.finished(extension);
            remove_file_if_present(&kept)?;
            match fs::rename(self.artifact(extension), kept) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
                _ => {}
            }
        }
        Ok(())
    }

    fn restore_finished(&mut self) -> io::Result<bool> {
        for extension in FINISHED {
            remove_file_if_present(&self.artifact(extension))?;
            match fs::rename(self.finished(extension), self.artifact(extension)) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
                _ => {}
            }
        }
        self.restored_pages = Some(self.finished_pages);
        Ok(self.artifact("pdf").is_file())
    }

    fn finished(&self, extension: &str) -> PathBuf {
        self.cfg.out.join(format!("finished-pass.{extension}"))
    }

    /// TeX prints a badly broken line in the font's own encoding, so the
    /// log need not be UTF-8 (R11W-05).
    fn log(&self) -> String {
        let bytes = fs::read(self.artifact("log"))
            .or_else(|_| fs::read(self.build.join("compiler-output.log")))
            .unwrap_or_default();
        String::from_utf8_lossy(&bytes).into_owned()
    }

    fn failed(&self, generation: u64, code: &str, message: impl std::fmt::Display) {
        let log = self.log();
        let tail: String = log
            .chars()
            .rev()
            .take(4000)
            .collect::<String>()
            .chars()
            .rev()
            .collect();
        emit(
            json!({"event":"failed", "generation":generation, "code":code,
            "message":message.to_string(), "log_tail":tail}),
        );
    }

    fn tick(&mut self) {
        if self.pending {
            self.cancel_if_superseded();
        }
        // A finished older generation publishes before the next one resets
        // the build directory; the app shows it as still updating.
        if self.running.is_none() && self.publications.len() < MAX_PUBLICATIONS {
            if let Some((generation, started)) = self.completed.take() {
                if let Err(e) = self.publish(generation, started) {
                    self.failed(generation, "io", e);
                }
            }
        }
        if self.pending
            && self.running.is_none()
            && self.completed.is_none()
            && self.publications.len() < MAX_PUBLICATIONS
        {
            self.pending = false;
            if let Err(e) = self.snapshot() {
                self.failed(self.generation, "io", e);
                return;
            }
            if let Err(e) = self.start_pass(self.generation, 1, Instant::now()) {
                if e.kind() == io::ErrorKind::NotFound {
                    let engine = self.engine();
                    let engine = engine.to_string_lossy();
                    error("no_tex", format!("{engine} is unavailable: {e}. Install TeX Live or MiKTeX and make {engine} available."));
                } else {
                    self.failed(self.generation, "io", e);
                }
            }
        }
        let Some(run) = self.running.as_mut() else {
            return;
        };
        if run.started.elapsed() > PASS_TIMEOUT {
            let (generation, started, later, bibliography, figures) = (
                run.generation,
                run.total_started,
                run.pass > 1 && !run.bibliography,
                run.bibliography,
                run.figures,
            );
            self.stop_run();
            // Pass 1 already produced a valid PDF: publish it instead of
            // discarding it when a later pass or bibliography tool times out.
            let recovered = if later {
                self.restore_finished().unwrap_or(false)
            } else if bibliography {
                self.artifact("pdf").is_file()
            } else {
                false
            };
            if recovered {
                self.warm = None;
                self.completed = Some((generation, started));
                return;
            }
            // Not stuck: many EPS figures take longer than one pass may. The
            // finished ones stay, so the next try gets further.
            if self.converted_figures().filter(|figure| figure.is_file()).count() > figures {
                self.warm_start = false;
                if let Err(e) = self.clear_build().and_then(|()| self.start_pass(generation, 1, started)) {
                    self.failed(generation, "io", e);
                }
                return;
            }
            self.failed(
                generation,
                "stuck",
                "Preview compilation exceeded 60 seconds",
            );
            return;
        }
        match run.tree.child.try_wait() {
            Ok(Some(status)) => {
                let run = self.running.take().unwrap();
                if run.bibliography {
                    // Its warnings and errors still leave TeX to report what
                    // is missing; the database log lands in the .blg file.
                    if let Err(e) = self
                        .collect_bibliography(status.success(), run.tex_wrote_bbl)
                        .and_then(|()| self.start_pass(run.generation, run.pass, run.total_started))
                    {
                        self.failed(run.generation, "io", e);
                    }
                    return;
                }
                if !status.success() && std::mem::take(&mut self.warm_start) {
                    // The kept auxiliaries may be what broke this pass (e.g. a
                    // removed package's .toc lines): redo the generation cold.
                    if let Err(e) = self.clear_build().and_then(|()| self.start_pass(run.generation, 1, run.total_started)) {
                        self.failed(run.generation, "io", e);
                    }
                    return;
                }
                let log = self.log();
                // Nonstop TeX can finish a valid document with recoverable
                // errors (exit 1). Publish that PDF with error status, as the
                // Unix backend does. Crashes/fatal aborts keep the last PDF.
                if !status.success() && !log.contains("Output written on") {
                    // The pass before was fine by itself: show it with this error.
                    if run.pass > 1 && self.restore_finished().unwrap_or(false) {
                        self.warm = None;
                        self.completed = Some((run.generation, run.total_started));
                        return;
                    }
                    let message = log
                        .lines()
                        .find(|l| l.starts_with('!'))
                        .unwrap_or("Preview compiler stopped without producing a document");
                    let message = message.to_owned() + &input_above_root(&self.cfg.main, &log);
                    self.failed(run.generation, "crashed", message);
                    return;
                }
                let tex_wrote_bbl =
                    run.pass == 1 && self.tex_wrote_bbl(run.bbl_before.as_deref(), &log);
                if tex_wrote_bbl {
                    self.bbl_written_by_tex = true;
                }
                let indices_changed = if run.pass < MAX_PASSES {
                    match self.build_indices() {
                        Ok(changed) => changed,
                        Err(e) => {
                            self.failed(run.generation, "io", e);
                            return;
                        }
                    }
                } else {
                    false
                };
                if run.pass == 1 {
                    if let Some(tool) = self.bibliography_tool() {
                        match self.start_bibliography(
                            tool,
                            run.generation,
                            run.total_started,
                            tex_wrote_bbl,
                        ) {
                            Ok(()) => return,
                            // A distribution without the tool keeps `[?]`, as
                            // its own build would; publish what TeX made.
                            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                            Err(e) => {
                                self.failed(run.generation, "io", e);
                                return;
                            }
                        }
                    }
                }
                let rerun = run.pass < MAX_PASSES
                    && (indices_changed
                        || run.lists != self.contents_lists()
                        || self.missed_input(&run.inputs)
                        || log.contains("Rerun to get")
                        || log.contains("Please rerun")
                        || log.contains("Label(s) may have changed")
                        || log.contains("rerunfilecheck Warning"));
                if rerun {
                    if let Err(e) = self.start_pass(run.generation, run.pass + 1, run.total_started) {
                        self.failed(run.generation, "io", e);
                    }
                } else {
                    self.warm = status.success().then(|| self.engine());
                    // A run that fails at once says nothing about how long a
                    // good one takes.
                    if status.success() {
                        self.last_duration = Some(run.total_started.elapsed());
                    }
                    self.completed = Some((run.generation, run.total_started));
                }
            }
            Ok(None) => {}
            Err(e) => {
                let generation = run.generation;
                self.running = None;
                self.failed(generation, "crashed", e);
            }
        }
    }

    fn publish(&mut self, generation: u64, started: Instant) -> io::Result<()> {
        let bytes = fs::read(self.artifact("pdf"))?;
        if !bytes.starts_with(b"%PDF") {
            self.failed(
                generation,
                "no_pages",
                "Preview compiler did not produce a valid PDF",
            );
            return Ok(());
        }
        self.seq += 1;
        let temp = self.cfg.out.join(format!(".p{}", self.seq));
        let dir = self.cfg.out.join(format!("p{}", self.seq));
        fs::create_dir(&temp)?;
        let _cleanup = PublicationStage(temp.clone());
        fs::write(temp.join("main.pdf"), &bytes)?;
        let log = self.log();
        fs::write(temp.join("main.log"), &log)?;
        let sync = self.synctex()?;
        if let Some(sync) = sync.as_ref() {
            fs::write(temp.join("main.synctex"), sync)?;
        }
        fs::rename(&temp, &dir)?;
        self.publications.insert(self.seq, dir.clone());
        let errors: Vec<_> = log.lines().filter(|l| l.starts_with('!')).collect();
        let first_error = errors
            .first()
            .map(|line| line.trim_start_matches("! ").to_owned() + &input_above_root(&self.cfg.main, &log));
        let pages = self.restored_pages.unwrap_or_else(|| page_count(&bytes, &log));
        emit(
            json!({"event":"published", "seq":self.seq, "generation":generation,
            "complete":true, "coherent":true, "pages":pages, "current_pages":pages,
            "errors":errors.len(), "first_error":first_error,
            "elapsed_ms":started.elapsed().as_millis() as u64, "dir":dir,
            "pdf":dir.join("main.pdf"), "log":dir.join("main.log"),
            "synctex":sync.map(|_| dir.join("main.synctex"))}),
        );
        Ok(())
    }

    fn synctex(&self) -> io::Result<Option<String>> {
        let bytes = match fs::read(self.artifact("synctex")) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let compressed = self.artifact("synctex.gz");
                if !compressed.exists() {
                    return Ok(None);
                }
                let mut bytes = Vec::new();
                GzDecoder::new(File::open(compressed)?).read_to_end(&mut bytes)?;
                bytes
            }
            Err(e) => return Err(e),
        };
        let source = synctex::decode(bytes)?;
        Ok(synctex::rewrite_from(
            &source,
            &self.work,
            &self.main_dir(),
            &self.cfg.root,
            self.materialized
                .iter()
                .filter(|(_, entry)| matches!(entry, Entry::File(_)))
                .map(|(path, _)| path.as_path()),
            synctex::legacy_path,
        ))
    }
}

/// Relative ASCII path from `main_dir` (inside `work`) back to `work`.
fn work_relative_from_main(main: &Path) -> String {
    let depth = main
        .parent()
        .map(|parent| {
            parent
                .components()
                .filter(|c| matches!(c, Component::Normal(_)))
                .count()
        })
        .unwrap_or(0);
    if depth == 0 {
        ".".into()
    } else {
        vec![".."; depth].join("/")
    }
}

/// Formats `TEXINPUTS`, `BIBINPUTS` or `BSTINPUTS` for a tool running in the
/// main file's folder. `.` comes before the snapshot root so sibling files next
/// to a nested `main.tex` are not shadowed by other folders. `build` holds what
/// TeX itself writes (`\input` files, REVTeX, biblatex and filecontents databases).
/// The root is for files a nested paper names from there. Its other folders are
/// not searched, as in the paper's own build: an old copy of a figure, package or
/// database in one of them must not replace the right one or hide that it is missing.
fn format_search_path(main: &Path, bibliography: bool, existing: &str, separator: &str) -> String {
    let root = work_relative_from_main(main);
    let written = format!("{root}/../build");
    let [first, second] = if bibliography { [written.as_str(), "."] } else { [".", written.as_str()] };
    // The empty last element stands for the distribution.
    [first, second, &root, existing, ""].join(separator)
}

/// The files the errors in `log` say are missing, with the line breaks TeX puts
/// into long log lines taken out.
fn missing_files(log: &str) -> Vec<String> {
    let log = log.replace('\r', "");
    let errors = log.split("\n!").skip(1);
    errors
        .filter_map(|error| {
            let error = error.split("\n\n").next()?.replace('\n', "");
            let (_, name) = error.split_once("File `").or_else(|| error.split_once("can't find file `"))?;
            let end = name.find("' not found").or_else(|| name.find("'."))?;
            Some(name[..end].to_owned())
        })
        .collect()
}

/// What to add to an error when TeX missed an input above the opened folder,
/// which the snapshot does not hold.
fn input_above_root(main: &Path, log: &str) -> String {
    let above = missing_files(log).into_iter().find(|name| {
        let mut depth = main.components().count() - 1;
        for component in Path::new(name).components() {
            match component {
                Component::Normal(_) => depth += 1,
                Component::ParentDir if depth == 0 => return true,
                Component::ParentDir => depth -= 1,
                Component::CurDir => {}
                _ => return false,
            }
        }
        false
    });
    match above {
        Some(name) => format!(" (The preview reads only the opened folder, and {name} is above it. Open the parent folder that holds both.)"),
        None => String::new(),
    }
}

/// `name` as an argument that names a file: TeX, BibTeX and Biber read one
/// that starts with `-` as an option (R11L-113).
fn file_argument(name: &OsStr) -> OsString {
    if name.to_string_lossy().starts_with('-') {
        let mut path = OsString::from("./");
        path.push(name);
        path
    } else {
        name.to_os_string()
    }
}

/// Whether a running generation should give way to a newer one.
fn superseded(elapsed: Duration, last_duration: Option<Duration>) -> bool {
    elapsed > last_duration.unwrap_or(FIRST_RUN_BASELINE) * SUPERSEDE_FACTOR
}

fn page_count(pdf: &[u8], log: &str) -> usize {
    for line in log.lines().rev() {
        if line.starts_with("Output written on") {
            if let Some(pages) = line
                .rsplit('(')
                .next()
                .and_then(|s| s.split_whitespace().next())
                .and_then(|s| s.parse().ok())
            {
                return pages;
            }
        }
    }
    // XeTeX normally reports the count in the log; this also supports small
    // fixture PDFs and producers that leave page dictionaries uncompressed.
    pdf.windows(12)
        .filter(|w| w.starts_with(b"/Type /Page") && w[11] != b's')
        .count()
        .max(1)
}

fn requests() -> Receiver<Option<Result<Value, serde_json::Error>>> {
    let (sender, receiver) = mpsc::sync_channel(4);
    std::thread::spawn(move || {
        for line in io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            if sender.send(Some(serde_json::from_str(&line))).is_err() {
                return;
            }
        }
        let _ = sender.send(None);
    });
    receiver
}

fn main() {
    let cfg = match config() {
        Ok(cfg) => cfg,
        Err(message) => {
            error("usage", message);
            std::process::exit(2);
        }
    };
    let mut session = Session::new(cfg);
    let receiver = requests();
    emit(json!({"event":"ready", "backend":"windows-snapshot"}));
    loop {
        match receiver.recv_timeout(Duration::from_millis(20)) {
            Ok(None) | Err(RecvTimeoutError::Disconnected) => break,
            Ok(Some(request)) => {
                let mut batch = vec![request];
                let mut eof = false;
                while let Ok(next) = receiver.try_recv() {
                    match next {
                        Some(request) => batch.push(request),
                        None => {
                            eof = true;
                            break;
                        }
                    }
                }
                for request in batch {
                    match request {
                        Ok(value) => {
                            if !session.request(value) {
                                return;
                            }
                        }
                        Err(e) => error("protocol", e),
                    }
                }
                if eof {
                    break;
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
        }
        session.tick();
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    #[test]
    fn a_run_on_time_finishes_and_a_stuck_one_gives_way() {
        let last = Some(Duration::from_secs(2));
        assert!(!super::superseded(Duration::from_secs(1), last));
        assert!(!super::superseded(Duration::from_secs(6), last));
        assert!(super::superseded(Duration::from_millis(6_001), last));
        assert!(!super::superseded(Duration::from_secs(29), None));
        assert!(super::superseded(Duration::from_secs(31), None));
    }

    /// R18W-02: an error costs a cold restart and more passes. Typing on must
    /// not cancel them all while each one is on time.
    #[test]
    fn a_generation_of_many_passes_on_time_is_not_stuck() {
        let (base, _, mut session) = test_session("r18w02-passes");
        session.last_duration = Some(Duration::from_secs(1));
        let (now, earlier) = (super::Instant::now(), super::Instant::now() - Duration::from_secs(4));
        for (started, kept) in [(now, true), (earlier, false)] {
            let mut command = super::Command::new(std::env::current_exe().unwrap());
            command.arg("--list").stdout(super::Stdio::null());
            session.spawn(command, 1, 3, false, false, earlier).unwrap();
            session.running.as_mut().unwrap().started = started;
            session.cancel_if_superseded();
            assert_eq!(session.running.is_some(), kept);
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    /// The fatal log of a later pass has no page count, and a long log line may
    /// break inside a character of an input's name.
    #[test]
    fn a_finished_pass_keeps_its_pages_and_a_logged_input_is_read() {
        let (base, _, mut session) = test_session("r18w-finished");
        std::fs::create_dir_all(&session.build).unwrap();
        std::fs::write(session.artifact("pdf"), "%PDF").unwrap();
        std::fs::write(session.artifact("log"), "Output written on main.pdf (4 pages, 9 bytes).\n").unwrap();
        session.set_finished_aside().unwrap();
        assert!(!session.artifact("pdf").exists());
        std::fs::write(session.artifact("log"), "! Missing \\endcsname inserted.\n").unwrap();
        assert!(session.restore_finished().unwrap());
        assert_eq!(session.restored_pages, Some(4));

        let before = session.written_inputs();
        std::fs::write(session.build.join("논문.tex"), "x").unwrap();
        assert!(session.missed_input(&before));
        let name = "논문.tex".as_bytes();
        for folder in ["(../build/", "(C:\\p\\build\\"] {
            std::fs::write(session.artifact("log"), [folder.as_bytes(), &name[..1], b"\r\n", &name[1..], b")"].concat()).unwrap();
            assert!(!session.missed_input(&before), "{folder}");
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn walk_caps_match_the_app() {
        let swift = include_str!("../../../Mac/Sources/AppShell/FolderScanLimits.swift");
        for line in [
            format!("static let maxScanEntries = {}", super::MAX_SCAN_ENTRIES),
            format!("static let maxScanDirectories = {}", super::MAX_SCAN_DIRECTORIES),
        ] {
            assert!(swift.replace('_', "").contains(&line), "{line}");
        }
    }

    #[test]
    fn utf8_bom_magic_program_detected() {
        assert_eq!(
            super::magic_program("\u{feff}% !TEX program = pdflatex\n\\documentclass{article}\n")
                .as_deref(),
            Some("pdflatex")
        );
        assert_eq!(
            super::magic_program("\u{feff}\n  % !TEX TS-program = xelatex\r\n").as_deref(),
            Some("xelatex")
        );
        assert_eq!(
            super::magic_program("% !TEX program = pdflatex\n").as_deref(),
            Some("pdflatex")
        );
    }

    #[test]
    fn texinputs_prepends_dot_before_relative_snapshot_root() {
        use std::path::Path;
        assert_eq!(
            super::format_search_path(Path::new("main.tex"), false, "", ";"),
            ".;./../build;.;;"
        );
        assert_eq!(
            super::format_search_path(Path::new("tex/main.tex"), false, "", ";"),
            ".;../../build;..;;"
        );
        assert_eq!(
            super::format_search_path(Path::new("논문/2026/main.tex"), false, "/extra", ":"),
            ".:../../../build:../..:/extra:"
        );
        assert_eq!(
            super::format_search_path(Path::new("main.tex"), false, "/user;", ";"),
            ".;./../build;.;/user;;"
        );
        assert_eq!(
            super::format_search_path(Path::new("main.tex"), true, "", ";"),
            "./../build;.;.;;"
        );
        assert_eq!(
            super::format_search_path(Path::new("tex/main.tex"), true, "", ";"),
            "../../build;.;..;;"
        );
        assert_eq!(
            super::format_search_path(Path::new("tex/sub/main.tex"), true, "/extra", ":"),
            "../../../build:.:../..:/extra:"
        );
        assert_eq!(
            super::format_search_path(Path::new("논문/2026/main.tex"), true, "", ";"),
            "../../../build;.;../..;;"
        );
        assert_eq!(
            super::format_search_path(Path::new("a;b/main.tex"), true, "", ";"),
            "../../build;.;..;;"
        );
    }

    /// R18W-09, with the line breaks TeX puts into a long log line.
    #[test]
    fn only_a_missing_file_above_the_opened_folder_is_explained() {
        use std::path::Path;
        let latex = |name: &str| format!("This is pdfTeX\n! LaTeX Error: File `{name}' not found.\n\nType X to quit\n");
        for (main, log, above) in [
            ("main.tex", latex("../shared/m.tex"), true),
            ("main.tex", latex("../shared/m.tex").replace('\n', "\r\n"), true),
            ("main.tex", latex("./sub/../../sha\nred/m.tex"), true),
            ("main.tex", "x\n! Undefined control sequence.\nl.3 \\bogus\n".to_owned() + &latex("../m.tex"), true),
            ("main.tex", "x\n! I can't find file `../shared/m'.\nl.3 \\input ../shared/m\n".into(), true),
            ("main.tex", latex("sub/../m.tex"), false),
            ("main.tex", latex("/shared/../m.tex"), false),
            ("main.tex", "x\nFile `../m.tex' not found.\n".into(), false),
            ("tex/main.tex", latex("../shared/m.tex"), false),
            ("tex/main.tex", latex("../../shared/m.tex"), true),
        ] {
            assert_eq!(!super::input_above_root(Path::new(main), &log).is_empty(), above, "{main}: {log}");
        }
    }

    fn test_session(name: &str) -> (std::path::PathBuf, std::path::PathBuf, super::Session) {
        let base = std::env::temp_dir().join(format!(
            "pitex-pew-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        let root = base.join("proj");
        let out = base.join("out");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&out).unwrap();
        std::fs::write(root.join("main.tex"), "\\input{chapter}\n").unwrap();
        let root_c = super::canonical(&root).unwrap();
        let cfg = super::Config {
            root: root_c.clone(),
            main: std::path::PathBuf::from("main.tex"),
            out,
            engine: None,
            program: None,
        };
        (base, root_c, super::Session::new(cfg))
    }

    /// Reading only databases of the distribution or the user is like reading none;
    /// one of the project counts however its path is written.
    #[test]
    fn only_a_project_database_counts_as_read() {
        let (base, root, mut session) = test_session("project-database");
        session.cfg.main = "tex/main.tex".into();
        for folder in ["tex", "sub"] {
            std::fs::create_dir(root.join(folder)).unwrap();
        }
        std::fs::write(root.join("tex/main.tex"), "").unwrap();
        for name in ["root.bib", "tex/beside.bib", "sub/deep.bib"] {
            std::fs::write(root.join(name), "").unwrap();
        }
        session.overrides.insert("tex/unsaved.bib".into(), String::new());
        session.snapshot().unwrap();
        std::fs::write(session.build.join("written.bib"), "").unwrap();
        let outside = base.join("texmf");
        std::fs::create_dir(&outside).unwrap();
        std::fs::write(outside.join("my.bib"), "").unwrap();
        let mut cases = vec![
            ("IEEEabrv".to_owned(), "/usr/share/texlive/IEEEabrv.bib".to_owned(), true),
            (outside.join("my").to_string_lossy().into(), outside.join("my.bib").to_string_lossy().into(), true),
            ("root".into(), "../root.bib".into(), false),
            ("beside".into(), "beside.bib".into(), false),
            ("../sub/deep".into(), "../sub/deep.bib".into(), false),
            ("unsaved".into(), "unsaved.bib".into(), false),
            ("written".into(), "./../../build/written.bib".into(), false),
            (root.join("root").to_string_lossy().into(), root.join("root.bib").to_string_lossy().into(), false),
        ];
        #[cfg(unix)]
        {
            let link = base.join("link");
            std::os::unix::fs::symlink(&root, &link).unwrap();
            cases.push((link.join("root").to_string_lossy().into(), link.join("root.bib").to_string_lossy().into(), false));
        }
        #[cfg(windows)]
        for path in [root.join("ROOT.BIB").to_string_lossy().into_owned(), root.join("root.bib").canonicalize().unwrap().to_string_lossy().into_owned()] {
            cases.push(("root".into(), path, false));
        }
        for (name, path, missing) in cases {
            for output in [
                format!("Database file #1: {name}.bib\nI couldn't open database file refs.bib\n"),
                format!("INFO - Found BibTeX data source '{path}'\nERROR - Cannot find 'refs.bib'!\n"),
            ] {
                std::fs::write(session.artifact("aux"), format!("\\bibdata{{{name},refs}}\n")).unwrap();
                std::fs::write(session.build.join("bibliography-output.log"), &output).unwrap();
                assert_eq!(session.databases_missing(), missing, "{output}");
            }
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    /// A figure PDF must not outlive the EPS it was made of, nor be left half
    /// written by a run that was stopped, since it looks new then.
    #[test]
    fn a_converted_figure_goes_with_its_eps_and_with_a_stopped_run() {
        use std::fs;
        let (base, root, mut session) = test_session("converted-figure");
        session.cfg.main = "tex/main.tex".into();
        for folder in ["tex", "figs"] {
            fs::create_dir(root.join(folder)).unwrap();
        }
        fs::write(root.join("tex/main.tex"), "").unwrap();
        for name in ["figs/a.eps", "figs/b.EPS", "figs/shipped.eps", "figs/shipped-eps-converted-to.pdf"] {
            fs::write(root.join(name), "one").unwrap();
        }
        let dated = std::time::SystemTime::now() - Duration::from_secs(100_000);
        fs::File::options().write(true).open(root.join("figs/a.eps")).unwrap().set_modified(dated).unwrap();
        session.snapshot().unwrap();
        let work = session.work.clone();
        let modified = |path: &str| fs::metadata(work.join(path)).unwrap().modified().unwrap();
        let project = |path: &str| fs::metadata(root.join(path)).unwrap().modified().unwrap();
        for name in ["figs/a.eps", "figs/shipped-eps-converted-to.pdf"] {
            // A file system may keep the date less exactly.
            let (a, b) = (modified(name), project(name));
            assert!(a.max(b).duration_since(a.min(b)).unwrap() < Duration::from_millis(10), "{name}");
        }

        let made = ["figs/a-eps-converted-to.pdf", "tex/a-eps-converted-to.pdf", "figs/b-EPS-converted-to.pdf"];
        for name in made.iter().chain(&["figs/shipped-eps-converted-to.pdf"]) {
            fs::write(work.join(name), "%PDF made here %%EOF\n").unwrap();
        }
        let present = || made.map(|name| work.join(name).exists());
        fs::write(root.join("tex/main.tex"), "another text").unwrap();
        session.snapshot().unwrap();
        assert_eq!(present(), [true; 3]);
        fs::write(root.join("figs/a.eps"), "other").unwrap();
        fs::write(root.join("figs/shipped.eps"), "other").unwrap();
        session.snapshot().unwrap();
        assert_eq!(present(), [false, false, true]);
        assert_eq!(fs::read_to_string(work.join("figs/shipped-eps-converted-to.pdf")).unwrap(), "one");

        fs::write(work.join(made[0]), "%PDF cut o").unwrap();
        session.stop_run();
        assert_eq!(present(), [false, false, true]);
        let _ = fs::remove_dir_all(&base);
    }

    fn simulate_case_rename(from: &std::path::Path, to: &std::path::Path) {
        std::fs::rename(from, to).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(to, from).unwrap();
    }

    #[test]
    fn case_rename_retires_old_override_in_both_directions_and_on_changed_draft() {
        use std::path::Path;
        for (label, old_name, new_name) in [
            ("lower-to-upper", "chapter.tex", "Chapter.tex"),
            ("upper-to-lower", "Chapter.tex", "chapter.tex"),
        ] {
            let (base, root, mut session) = test_session(&format!("r15w09-close-{label}"));
            let old_path = root.join(old_name);
            let new_path = root.join(new_name);
            std::fs::write(&old_path, "disk v1\n").unwrap();

            assert!(session.request(serde_json::json!({
                "op": "update",
                "generation": 1,
                "files": [{"path": &old_path, "text": "stale draft\n"}],
                "closed": []
            })));
            assert!(session.overrides.contains_key(Path::new(old_name)));
            session.snapshot().unwrap();

            simulate_case_rename(&old_path, &new_path);

            // Direct close of the old lexical spelling after rename retires the stale draft.
            assert!(session.request(serde_json::json!({
                "op": "update",
                "generation": 2,
                "files": [],
                "closed": [&old_path]
            })));
            assert!(session.overrides.is_empty(), "{:?}", session.overrides);
            session.snapshot().unwrap();
            assert_eq!(
                std::fs::read_to_string(session.work.join(new_name)).unwrap(),
                "disk v1\n"
            );

            // Re-seed an override under the old spelling, then replace with a changed draft.
            session
                .overrides
                .insert(std::path::PathBuf::from(old_name), "stale draft\n".into());
            assert!(session.request(serde_json::json!({
                "op": "update",
                "generation": 3,
                "files": [{"path": &old_path, "text": "changed draft\n"}],
                "closed": []
            })));
            assert!(!session.overrides.contains_key(Path::new(old_name)));
            assert_eq!(
                session.overrides.get(Path::new(new_name)).map(String::as_str),
                Some("changed draft\n")
            );
            session.snapshot().unwrap();
            assert_eq!(
                std::fs::read_to_string(session.work.join(new_name)).unwrap(),
                "changed draft\n"
            );

            // Closing via the canonical path also retires the override cleanly.
            assert!(session.request(serde_json::json!({
                "op": "update",
                "generation": 4,
                "files": [],
                "closed": [&new_path]
            })));
            assert!(session.overrides.is_empty(), "{:?}", session.overrides);
            session.snapshot().unwrap();
            assert_eq!(
                std::fs::read_to_string(session.work.join(new_name)).unwrap(),
                "disk v1\n"
            );

            let _ = std::fs::remove_dir_all(&base);
        }
    }

    #[cfg(unix)]
    #[test]
    fn distinct_case_siblings_remain_independent_overrides() {
        use std::path::Path;
        let (base, root, mut session) = test_session("r15w09-distinct");
        let lower = root.join("chapter.tex");
        let upper = root.join("Chapter.tex");
        std::fs::write(&lower, "lower disk\n").unwrap();
        std::fs::write(&upper, "upper disk\n").unwrap();

        assert!(session.request(serde_json::json!({
            "op": "update",
            "generation": 1,
            "files": [
                {"path": &lower, "text": "lower draft\n"},
                {"path": &upper, "text": "upper draft\n"}
            ],
            "closed": []
        })));
        assert_eq!(session.overrides.len(), 2);

        assert!(session.request(serde_json::json!({
            "op": "update",
            "generation": 2,
            "files": [],
            "closed": [&lower]
        })));
        assert!(!session.overrides.contains_key(Path::new("chapter.tex")));
        assert_eq!(
            session.overrides.get(Path::new("Chapter.tex")).map(String::as_str),
            Some("upper draft\n")
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn snapshot_invalidates_materialized_case_alias_before_reusing_equal_stamp() {
        use std::path::PathBuf;
        let (base, root, mut session) = test_session("r15w09-materialized-alias");
        let upper = root.join("Chapter.tex");
        std::fs::write(&upper, "disk content\n").unwrap();

        session.snapshot().unwrap();
        let disk_entry = session
            .materialized
            .get(&PathBuf::from("Chapter.tex"))
            .cloned()
            .expect("Chapter.tex materialized");

        // Simulate a stale alias ("chapter.tex") in materialized while the real
        // snapshot file for "Chapter.tex" was deleted by removing the alias on a
        // case-insensitive filesystem.
        session
            .materialized
            .insert(PathBuf::from("chapter.tex"), super::Entry::File(super::Stamp::Buffer("stale\n".into())));
        std::fs::remove_file(session.work.join("Chapter.tex")).unwrap();

        session.snapshot().unwrap();
        assert!(session.materialized.get(&PathBuf::from("Chapter.tex")) == Some(&disk_entry));
        assert_eq!(
            std::fs::read_to_string(session.work.join("Chapter.tex")).unwrap(),
            "disk content\n"
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    /// R17W-08: Windows reads `refs.BIB` for `refs`, so a leftover one goes too.
    #[test]
    fn leftover_databases_go_whatever_the_case_of_their_extension() {
        let build = std::env::temp_dir().join(format!("pitex-r17w08-{}", std::process::id()));
        std::fs::create_dir_all(build.join("sub")).unwrap();
        for name in ["refs.bib", "sub/written.BIB", "local.Bst", "main.bbl", "sub/gen.TeX", "main.aux"] {
            std::fs::write(build.join(name), "x").unwrap();
        }
        super::remove_written_inputs(&build).unwrap();
        let left = ["refs.bib", "sub/written.BIB", "local.Bst", "main.bbl", "sub/gen.TeX", "main.aux"].map(|name| build.join(name).exists());
        std::fs::remove_dir_all(&build).unwrap();
        assert_eq!(left, [false, false, false, true, false, true]);
    }

    #[test]
    fn contents_lists_tracks_writefile_lists_and_filtered_aux_values() {
        let (base, _root, session) = test_session("r19w02-lists");
        std::fs::create_dir_all(&session.build).unwrap();
        std::fs::write(
            session.artifact("aux"),
            "\\relax \n\\citation{a}\n\\@writefile{lol}{\\contentsline {lstlisting}{Quicksort}{1}{}}\n\\newlabel{eq}{{1}{1}}\n\\gdef \\@abspage@last{1}\n",
        )
        .unwrap();
        std::fs::write(session.artifact("lol"), "\\contentsline {lstlisting}{Quicksort}{1}{}\n").unwrap();

        let before = session.contents_lists();
        assert!(before.contains_key("lol"));
        assert!(before.contains_key(".aux"));

        // Ignored lines (citations, last page) do not trigger another pass.
        std::fs::write(
            session.artifact("aux"),
            "\\relax \n\\citation{a}\n\\citation{b}\n\\@writefile{lol}{\\contentsline {lstlisting}{Quicksort}{1}{}}\n\\newlabel{eq}{{1}{1}}\n\\gdef \\@abspage@last{2}\n",
        )
        .unwrap();
        assert_eq!(before, session.contents_lists());

        // A changed bibcite/newlabel or custom list entry does trigger a rerun.
        std::fs::write(
            session.artifact("aux"),
            "\\relax \n\\@writefile{lol}{\\contentsline {lstlisting}{Quicksort}{1}{}}\n\\newlabel{eq}{{1}{1}}\n\\bibcite{a}{1}\n",
        )
        .unwrap();
        assert_ne!(before, session.contents_lists());

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn contents_lists_retains_indented_continuations_of_kept_aux_commands() {
        let (base, _root, session) = test_session("r19w02-longtable-cont");
        std::fs::create_dir_all(&session.build).unwrap();

        let aux_v1 = concat!(
            "\\relax \n",
            "\\@writefile{toc}{\\contentsline {section}{Intro}\n",
            "    {1}{}}\n",
            "\\gdef \\LT@i {\\LT@entry \n",
            "    {1}{17.00003pt}\\LT@entry \n",
            "    {1}{17.55559pt}}\n",
            "\\gdef \\@abspage@last{1}\n",
            "    ignored-known-continuation\n",
        );
        std::fs::write(session.artifact("aux"), aux_v1).unwrap();
        let before = session.contents_lists();

        // Changing continuation lines under `\@writefile` or `KNOWN` does not trigger a rerun.
        let aux_same = concat!(
            "\\relax \n",
            "\\@writefile{toc}{\\contentsline {section}{Intro}\n",
            "    {99}{}}\n",
            "\\gdef \\LT@i {\\LT@entry \n",
            "    {1}{17.00003pt}\\LT@entry \n",
            "    {1}{17.55559pt}}\n",
            "\\gdef \\@abspage@last{2}\n",
            "    different-known-continuation\n",
        );
        std::fs::write(session.artifact("aux"), aux_same).unwrap();
        assert_eq!(before, session.contents_lists());

        // Widening a `longtable` column updates only indented continuation lines -> must differ.
        let aux_wider = concat!(
            "\\relax \n",
            "\\@writefile{toc}{\\contentsline {section}{Intro}\n",
            "    {99}{}}\n",
            "\\gdef \\LT@i {\\LT@entry \n",
            "    {1}{146.4725pt}\\LT@entry \n",
            "    {1}{17.55559pt}}\n",
            "\\gdef \\@abspage@last{2}\n",
        );
        std::fs::write(session.artifact("aux"), aux_wider).unwrap();
        assert_ne!(before, session.contents_lists());

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn timeout_recovers_pass_one_pdf_on_later_pass_and_bibliography() {
        use std::process::{Command, Stdio};
        use std::time::{Duration, Instant};

        let spawn_sleeper = || {
            let mut cmd = if cfg!(windows) {
                let mut c = Command::new("cmd");
                c.args(["/C", "ping -n 10 127.0.0.1 >nul"]);
                c
            } else {
                let mut c = Command::new("sleep");
                c.arg("10");
                c
            };
            cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
            super::ProcessTree::spawn(&mut cmd).unwrap()
        };

        // Case 1: pass 2 times out after set_finished_aside -> restores pass 1 PDF and clears warm.
        let (base, _root, mut session) = test_session("r19w08-pass2-timeout");
        std::fs::create_dir_all(&session.build).unwrap();
        std::fs::write(session.artifact("pdf"), b"%PDF-1.4\npass1").unwrap();
        std::fs::write(session.artifact("log"), "Output written on main.pdf (1 page).\n").unwrap();
        session.set_finished_aside().unwrap();
        assert!(!session.artifact("pdf").is_file());
        session.warm = Some("pdflatex".into());
        session.running = Some(super::Running {
            tree: spawn_sleeper(),
            generation: 7,
            pass: 2,
            bibliography: false,
            bbl_before: None,
            tex_wrote_bbl: false,
            lists: Default::default(),
            inputs: Default::default(),
            figures: 0,
            started: Instant::now() - super::PASS_TIMEOUT - Duration::from_secs(1),
            total_started: Instant::now(),
        });
        session.tick();
        assert!(session.running.is_none());
        assert!(session.warm.is_none());
        assert_eq!(session.completed.map(|(g, _)| g), Some(7));
        assert_eq!(std::fs::read(session.artifact("pdf")).unwrap(), b"%PDF-1.4\npass1");
        let _ = std::fs::remove_dir_all(&base);

        // Case 2: bibliography tool times out -> publishes pass 1 PDF still in build and clears warm.
        let (base, _root, mut session) = test_session("r19w08-bib-timeout");
        std::fs::create_dir_all(&session.build).unwrap();
        std::fs::write(session.artifact("pdf"), b"%PDF-1.4\nbib-pass1").unwrap();
        session.warm = Some("pdflatex".into());
        session.running = Some(super::Running {
            tree: spawn_sleeper(),
            generation: 9,
            pass: 2,
            bibliography: true,
            bbl_before: None,
            tex_wrote_bbl: false,
            lists: Default::default(),
            inputs: Default::default(),
            figures: 0,
            started: Instant::now() - super::PASS_TIMEOUT - Duration::from_secs(1),
            total_started: Instant::now(),
        });
        session.tick();
        assert!(session.running.is_none());
        assert!(session.warm.is_none());
        assert_eq!(session.completed.map(|(g, _)| g), Some(9));
        let _ = std::fs::remove_dir_all(&base);

        // Case 3: the first pass was converting figures -> tried again while more of them are done.
        let (base, root, mut session) = test_session("figures-timeout");
        session.cfg.engine = Some(std::env::current_exe().unwrap().into());
        for name in ["main.tex", "a.eps", "b.eps"] {
            std::fs::write(root.join(name), "").unwrap();
        }
        session.snapshot().unwrap();
        std::fs::write(session.work.join("a-eps-converted-to.pdf"), "%PDF %%EOF").unwrap();
        for (figures, again) in [(0, true), (2, false)] {
            session.running = Some(super::Running {
                tree: spawn_sleeper(),
                generation: 11,
                pass: 1,
                bibliography: false,
                bbl_before: None,
                tex_wrote_bbl: false,
                lists: Default::default(),
                inputs: Default::default(),
                figures,
                started: Instant::now() - super::PASS_TIMEOUT - Duration::from_secs(1),
                total_started: Instant::now(),
            });
            session.tick();
            assert_eq!(session.running.take().map(|run| (run.generation, run.pass)), again.then_some((11, 1)));
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    /// R22P-18: preserve a `.bbl` that TeX itself wrote in this pass when no
    /// `.bib` database can be read, while never reviving a stale `.bbl` left
    /// over from an earlier BibTeX/Biber run after the `.bib` is deleted.
    #[test]
    fn tex_written_bbl_is_preserved_but_stale_bibtex_bbl_is_not() {
        let (base, root, mut session) = test_session("r22p18-bbl");
        std::fs::write(root.join("main.tex"), "\\documentclass{article}\n").unwrap();
        session.snapshot().unwrap();
        let aux = "\\bibdata{refs}\n";
        let missing_log = "I couldn't open database file refs.bib\n";
        let tex_bbl = "\\begin{thebibliography}{1}\n\\bibitem{knuth} Knuth.\n\\end{thebibliography}\n";
        let empty_bbl = "\\begin{thebibliography}{}\n\n\\end{thebibliography}\n";
        let job_bbl = session.main_dir().join(super::BIBLIOGRAPHY_JOB).with_extension("bbl");

        // Case 1: cold start, TeX writes `build/main.bbl` (filecontents*), no refs.bib.
        assert!(session.artifact("bbl").exists() == false);
        std::fs::write(session.artifact("aux"), aux).unwrap();
        std::fs::write(session.artifact("bbl"), tex_bbl).unwrap();
        assert!(session.tex_wrote_bbl(None, ""));
        std::fs::write(session.build.join("bibliography-output.log"), missing_log).unwrap();
        std::fs::write(&job_bbl, empty_bbl).unwrap();
        session.collect_bibliography(false, true).unwrap();
        assert_eq!(std::fs::read_to_string(session.artifact("bbl")).unwrap(), tex_bbl);
        assert!(session.bbl_written_by_tex);

        // Warm start after a TeX-written `.bbl` clears it before pass 1 so edits regenerate.
        session.warm = Some(session.engine());
        session.snapshot().unwrap();
        assert!(!session.artifact("bbl").exists());
        assert!(!session.bbl_written_by_tex);

        // Case 2: earlier BibTeX run succeeded -> then `.bib` is deleted on warm start.
        // TeX does NOT write `.bbl` in pass 1 -> stale BibTeX `.bbl` MUST NOT come back.
        let stale_bbl = "\\begin{thebibliography}{1}\n\\bibitem{old} Old.\n\\end{thebibliography}\n";
        std::fs::write(&job_bbl, stale_bbl).unwrap();
        session.collect_bibliography(true, false).unwrap();
        assert!(!session.bbl_written_by_tex);
        assert_eq!(std::fs::read_to_string(session.artifact("bbl")).unwrap(), stale_bbl);

        let before = std::fs::read(session.artifact("bbl")).ok();
        assert!(!session.tex_wrote_bbl(before.as_deref(), "\\openout1 = `main.aux'.\n"));
        std::fs::write(session.artifact("aux"), aux).unwrap();
        std::fs::write(session.build.join("bibliography-output.log"), missing_log).unwrap();
        std::fs::write(&job_bbl, empty_bbl).unwrap();
        session.collect_bibliography(false, false).unwrap();
        assert_eq!(std::fs::read_to_string(session.artifact("bbl")).unwrap(), empty_bbl);

        // Case 3: warm start where TeX overwrites an existing `.bbl` with identical bytes.
        assert!(session.tex_wrote_bbl(
            Some(empty_bbl.as_bytes()),
            "LaTeX Info: Writing file `./main.bbl'.\n\\openout15 = `main.bbl'.\n",
        ));

        let _ = std::fs::remove_dir_all(&base);
    }

    /// R22P-27: build `.ind` in `build` from TeX's `.idx` without writing into
    /// the project folder, while letting an author-provided `.ind` always win.
    #[test]
    fn build_indices_runs_in_build_and_respects_author_ind() {
        if std::process::Command::new("makeindex")
            .arg("-q")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_err()
        {
            return;
        }
        let (base, root, mut session) = test_session("r22p27-idx");
        std::fs::write(root.join("main.tex"), "\\documentclass{article}\n").unwrap();
        session.snapshot().unwrap();

        // Empty `.idx` does not trigger a wasted rerun.
        std::fs::write(session.build.join("empty.idx"), "").unwrap();
        assert!(!session.build_indices().unwrap());
        let _ = std::fs::remove_file(session.build.join("empty.idx"));
        let _ = std::fs::remove_file(session.build.join("empty.ind"));

        // Non-empty `.idx` generates `.ind` in `build`, never in `root` or `work`.
        std::fs::write(
            session.build.join("main.idx"),
            "\\indexentry{alpha}{1}\n\\indexentry{beta}{1}\n",
        )
        .unwrap();
        assert!(session.build_indices().unwrap());
        let ind = std::fs::read_to_string(session.build.join("main.ind")).unwrap();
        assert!(ind.contains("\\item alpha, 1"), "{ind}");
        assert!(ind.contains("\\item beta, 1"), "{ind}");
        assert!(!root.join("main.ind").exists());
        assert!(!session.main_dir().join("main.ind").exists());

        // Identical `.idx` on pass 2 produces identical `.ind` -> no extra rerun.
        assert!(!session.build_indices().unwrap());

        // Author-provided `.ind` in project always wins and removes any generated build `.ind`.
        let author_ind = "\\begin{theindex}\n  \\item custom, 9\n\\end{theindex}\n";
        std::fs::write(root.join("main.ind"), author_ind).unwrap();
        session.snapshot().unwrap();
        std::fs::write(
            session.build.join("main.idx"),
            "\\indexentry{alpha}{1}\n",
        )
        .unwrap();
        assert!(!session.build_indices().unwrap());
        assert!(!session.build.join("main.ind").exists());
        assert_eq!(std::fs::read_to_string(root.join("main.ind")).unwrap(), author_ind);

        let _ = std::fs::remove_dir_all(&base);
    }
}
