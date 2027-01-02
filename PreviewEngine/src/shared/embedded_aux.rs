// Pitex-authored in-process bibliography and source-highlighting services.
// Copyright (c) 2026 Pitex contributors. SPDX-License-Identifier: AGPL-3.0-or-later
// These implementations use documented BibTeX/BBL/TeX interfaces; they do not
// incorporate Biber, BibTeX, Pygments, or shell-command implementation code.
#[path = "bibliography_control.rs"]
mod bibliography_control;
#[path = "bibtex_style.rs"]
mod bibtex_style;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path};

#[derive(Default, Debug, Clone)]
pub struct Prepared {
    pub files: BTreeMap<String, String>,
    pub warnings: Vec<String>,
    pub bibliography_warning_count: usize,
}

pub fn vfs_key_for_path(root: &str, main_dir: &str, abs: &str) -> String {
    let root_path = Path::new(root);
    let abs_path = Path::new(abs);
    if !abs_path.starts_with(root_path) {
        return abs.to_string();
    }
    let main_components: Vec<_> = Path::new(main_dir).components().collect();
    let abs_components: Vec<_> = abs_path.components().collect();
    let common = main_components
        .iter()
        .zip(abs_components.iter())
        .take_while(|(a, b)| a == b)
        .count();
    let mut rel = Vec::new();
    for _ in common..main_components.len() {
        rel.push("..".to_string());
    }
    for component in &abs_components[common..] {
        if let Component::Normal(part) = component {
            rel.push(part.to_string_lossy().into_owned());
        }
    }
    rel.join("/")
}

pub fn is_valid_relative_main(main_rel: &str) -> bool {
    if main_rel.is_empty() {
        return false;
    }
    let mut has_normal = false;
    for component in Path::new(main_rel).components() {
        match component {
            Component::Normal(_) => has_normal = true,
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return false,
        }
    }
    has_normal
}

pub fn is_contained_in_root(root_real: &str, candidate_real: &str) -> bool {
    let root = Path::new(root_real);
    let candidate = Path::new(candidate_real);
    candidate.starts_with(root) && candidate != root
}

pub fn default_extension_for_kind(kind: u32) -> Option<&'static str> {
    match kind {
        5784916 => Some(".tex"),    // TXP_KIND_TEX
        4410949 => Some(".enc"),    // TXP_KIND_ENC
        1346456902 => Some(".map"), // TXP_KIND_FONT_MAP
        5064276 => Some(".tfm"),    // TXP_KIND_TFM
        18006 => Some(".vf"),       // TXP_KIND_VF
        4609108 => Some(".ttf"),    // TXP_KIND_TRUE_TYPE
        827349332 => Some(".pfb"),  // TXP_KIND_TYPE1
        4609103 => Some(".otf"),    // TXP_KIND_OPEN_TYPE
        _ => None,
    }
}

/// The engine's project folders and the keys it has already resolved, so a
/// file the engine opens on every pass costs one `realpath` walk per update.
struct EngineKeys {
    root: String,
    main_dir: String,
    keys: BTreeMap<String, String>,
}

static ENGINE_KEYS: std::sync::Mutex<EngineKeys> = std::sync::Mutex::new(EngineKeys {
    root: String::new(),
    main_dir: String::new(),
    keys: BTreeMap::new(),
});

pub fn set_project_paths(root: &str, main_dir: &str) {
    if let Ok(mut guard) = ENGINE_KEYS.lock() {
        *guard = EngineKeys {
            root: root.to_string(),
            main_dir: main_dir.to_string(),
            keys: BTreeMap::new(),
        };
    }
}

/// Files and links may have changed on disk; resolve every key again.
pub fn forget_engine_keys() {
    if let Ok(mut guard) = ENGINE_KEYS.lock() {
        guard.keys.clear();
    }
}

fn canonicalize_existing_prefix(path: &Path) -> Option<std::path::PathBuf> {
    if let Ok(canon) = std::fs::canonicalize(path) {
        return Some(canon);
    }
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    let mut cur = path;
    while let Some(name) = cur.file_name() {
        tail.push(name.to_os_string());
        let Some(parent) = cur.parent() else {
            break;
        };
        cur = parent;
        if let Ok(mut canon) = std::fs::canonicalize(cur) {
            for part in tail.into_iter().rev() {
                canon.push(part);
            }
            return Some(canon);
        }
    }
    None
}

pub fn canonical_vfs_key(root: &str, main_dir: &str, raw_path: &str) -> String {
    let mut trimmed = raw_path;
    if let Some(rest) = trimmed.strip_prefix("./") {
        trimmed = rest.trim_start_matches('/');
    }
    if trimmed.is_empty() || trimmed == "stdout" {
        return trimmed.to_string();
    }
    let fallback_cwd = if main_dir.is_empty() {
        std::env::current_dir()
            .ok()
            .and_then(|d| std::fs::canonicalize(&d).ok().or(Some(d)))
            .map(|d| d.to_string_lossy().into_owned())
            .unwrap_or_default()
    } else {
        String::new()
    };
    let eff_main_dir = if !main_dir.is_empty() {
        main_dir
    } else {
        fallback_cwd.as_str()
    };
    let eff_root = if !root.is_empty() {
        root
    } else {
        eff_main_dir
    };
    let candidate = if Path::new(trimmed).is_absolute() {
        std::path::PathBuf::from(trimmed)
    } else if !eff_main_dir.is_empty() {
        Path::new(eff_main_dir).join(trimmed)
    } else {
        std::path::PathBuf::from(trimmed)
    };
    let Some(canon) = canonicalize_existing_prefix(&candidate) else {
        return trimmed.to_string();
    };
    let canon_str = canon.to_string_lossy();
    if eff_root.is_empty() || eff_main_dir.is_empty() {
        return canon_str.into_owned();
    }
    vfs_key_for_path(eff_root, eff_main_dir, canon_str.as_ref())
}

pub fn canonical_vfs_key_for_engine(raw_path: &str) -> String {
    let Ok(mut guard) = ENGINE_KEYS.lock() else {
        return canonical_vfs_key("", "", raw_path);
    };
    if let Some(key) = guard.keys.get(raw_path) {
        return key.clone();
    }
    let key = canonical_vfs_key(&guard.root, &guard.main_dir, raw_path);
    guard.keys.insert(raw_path.to_string(), key.clone());
    key
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum GenerationBudgetExceeded {
    IdleTimeout,
    NoNewPage,
    PageBudget,
}

/// When the running pass last shipped a new page. A long document keeps
/// shipping pages; a loop that never ships one stalls.
#[derive(Copy, Clone, Debug)]
pub struct PageProgress {
    pages: i32,
    at_ms: i64,
}

impl PageProgress {
    pub const fn new() -> Self {
        Self { pages: 0, at_ms: 0 }
    }

    /// A restarted or rerun pass ships its pages again from the first.
    pub fn restart(&mut self, now_ms: i64) {
        *self = Self { pages: 0, at_ms: now_ms };
    }

    /// Time that the driver itself used, such as to convert figures.
    pub fn leave_out(&mut self, work_ms: i64) {
        self.at_ms += work_ms;
    }

    /// Milliseconds of TeX since the page count last grew.
    pub fn stalled_ms(&mut self, pages: i32, now_ms: i64) -> i64 {
        if pages > self.pages {
            *self = Self { pages, at_ms: now_ms };
        }
        now_ms - self.at_ms
    }
}

pub fn check_generation_budget(
    idle_ms: i64,
    stalled_ms: i64,
    pages: i32,
    max_idle_ms: i64,
    max_stalled_ms: i64,
    max_pages: i32,
) -> Option<GenerationBudgetExceeded> {
    if max_idle_ms > 0 && idle_ms > max_idle_ms {
        return Some(GenerationBudgetExceeded::IdleTimeout);
    }
    if max_pages > 0 && pages > max_pages {
        return Some(GenerationBudgetExceeded::PageBudget);
    }
    if max_stalled_ms > 0 && stalled_ms > max_stalled_ms {
        return Some(GenerationBudgetExceeded::NoNewPage);
    }
    None
}

/// Every intermediate publication converts the whole document again, so the
/// wait before the next one grows with what the last conversion cost.
pub fn intermediate_publish_interval_ms(min_interval_ms: i64, last_conversion_ms: i64) -> i64 {
    min_interval_ms.max(4 * last_conversion_ms)
}

pub const MAX_AUX_READ_BYTES: usize = 16 * 1024 * 1024;

/// Inputs the preview looks up in the TeX tree when the project lacks them:
/// biblatex metadata, BibTeX styles and, as BibTeX does, databases such as
/// IEEEabrv.bib.
pub fn searched_in_tex_tree(path: &str) -> bool {
    path == "biblatex.sty"
        || path.ends_with(".bbx")
        || path.ends_with(".bst")
        || path.ends_with(".bib")
        || path.ends_with(".ist")
}

/// BibTeX copies .bib bytes to the .bbl as they are, and TeX decodes the bytes of
/// a .bbl itself. A byte that is not UTF-8 passes through the bibliography as
/// this private character plus the byte.
const RAW_BYTE: u32 = 0x10_FF00;

pub fn bib_text(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len());
    for chunk in bytes.utf8_chunks() {
        text.push_str(chunk.valid());
        text.extend(chunk.invalid().iter().filter_map(|&byte| char::from_u32(RAW_BYTE + byte as u32)));
    }
    text
}
fn raw_byte(c: char) -> Option<u8> {
    (c as u32).checked_sub(RAW_BYTE).map(|byte| byte as u8)
}
/// The bytes TeX reads from a generated file.
pub fn file_bytes(text: &str) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(text.len());
    for c in text.chars() {
        match raw_byte(c) {
            Some(byte) => bytes.push(byte),
            None => bytes.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes()),
        }
    }
    bytes
}

pub fn read_regular_file_bounded(
    path: &Path,
    nonblock_flag: i32,
    max_bytes: usize,
) -> Option<String> {
    use std::fs::OpenOptions;
    use std::io::Read;
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(nonblock_flag);
    }
    #[cfg(not(unix))]
    let _ = nonblock_flag;
    let file = options.open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.file_type().is_file() || meta.len() > max_bytes as u64 {
        return None;
    }
    let mut buf = Vec::new();
    file.take((max_bytes as u64).saturating_add(1))
        .read_to_end(&mut buf)
        .ok()?;
    if buf.len() > max_bytes {
        return None;
    }
    if path
        .extension()
        .is_some_and(|extension| ["bib", "bst", "bbl"].iter().any(|name| extension == *name))
    {
        return Some(bib_text(&buf));
    }
    String::from_utf8(buf).ok()
}

fn normalize(path: &Path) -> String {
    let mut parts = Vec::new();
    for p in path.components() {
        match p {
            Component::Normal(s) => parts.push(s.to_string_lossy().into_owned()),
            Component::ParentDir => {
                if parts.last().map(|p| p.as_str()) == Some("..") || parts.is_empty() {
                    parts.push("..".into());
                } else {
                    parts.pop();
                }
            }
            Component::RootDir => parts.push(String::new()),
            _ => {}
        }
    }
    parts.join("/")
}
fn whitespace(s: &str, mut i: usize) -> usize {
    while i < s.len() && s.as_bytes()[i].is_ascii_whitespace() {
        i += 1;
    }
    i
}
fn group(s: &str, start: usize, open: u8, close: u8) -> Option<(String, usize)> {
    let mut i = whitespace(s, start);
    if s.as_bytes().get(i).copied() != Some(open) {
        return None;
    }
    i += 1;
    let begin = i;
    let mut depth = 1;
    while i < s.len() {
        if s.as_bytes()[i] == b'\\' {
            i += 1;
            if let Some(ch) = s[i..].chars().next() {
                i += ch.len_utf8();
            }
            continue;
        }
        if s.as_bytes()[i] == open {
            depth += 1;
        }
        if s.as_bytes()[i] == close {
            depth -= 1;
            if depth == 0 {
                return Some((s[begin..i].into(), i + 1));
            }
        }
        i += 1;
    }
    None
}
fn command_args(s: &str, name: &str) -> Vec<String> {
    let needle = format!("\\{name}");
    let mut out = Vec::new();
    let mut i = 0;
    while let Some(p) = s[i..].find(&needle) {
        let p = i + p;
        i = p + needle.len();
        if s.as_bytes()
            .get(i)
            .map(|b| b.is_ascii_alphabetic())
            .unwrap_or(false)
        {
            continue;
        }
        if s.as_bytes().get(i) == Some(&b'*') {
            i += 1;
        }
        for _ in 0..2 {
            if let Some((_, end)) = group(s, i, b'[', b']') {
                i = end;
            } else {
                break;
            }
        }
        if let Some((arg, end)) = group(s, i, b'{', b'}') {
            out.push(arg);
            i = end;
        }
    }
    out
}
fn package_used(source: &str, name: &str) -> bool {
    ["usepackage", "RequirePackage"].iter().any(|command| {
        command_args(source, command).iter().any(|packages| {
            split_top(packages, ",")
                .iter()
                .any(|package| package.trim() == name)
        })
    })
}
const VERBATIM_ENVS: &[&str] = &[
    "verbatim",
    "verbatim*",
    "Verbatim",
    "Verbatim*",
    "BVerbatim",
    "BVerbatim*",
    "LVerbatim",
    "LVerbatim*",
    "SaveVerbatim",
    "lstlisting",
    "comment",
];

fn non_executable_spans(s: &str) -> Vec<(usize, usize)> {
    let bytes = s.as_bytes();
    let mut spans = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' => {
                let start = i;
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
                spans.push((start, i));
            }
            b'\\' => {
                let start = i;
                i += 1;
                if i >= bytes.len() {
                    break;
                }
                if !bytes[i].is_ascii_alphabetic() {
                    if let Some(ch) = s[i..].chars().next() {
                        i += ch.len_utf8();
                    }
                    continue;
                }
                let name_start = i;
                while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
                    i += 1;
                }
                let name = &s[name_start..i];
                if name == "begin" {
                    if let Some((env, body_start)) = group(s, i, b'{', b'}') {
                        let env_trimmed = env.trim();
                        if VERBATIM_ENVS.contains(&env_trimmed) {
                            let end_marker = format!("\\end{{{env_trimmed}}}");
                            let end = s[body_start..]
                                .find(&end_marker)
                                .map(|pos| body_start + pos + end_marker.len())
                                .unwrap_or(bytes.len());
                            spans.push((start, end));
                            i = end;
                            continue;
                        }
                    }
                } else if matches!(name, "verb" | "Verb" | "lstinline") {
                    let mut j = i;
                    if bytes.get(j) == Some(&b'*') {
                        j += 1;
                    }
                    if name != "verb" {
                        if let Some((_, after_opts)) = group(s, j, b'[', b']') {
                            j = after_opts;
                        }
                        j = whitespace(s, j);
                    }
                    if name == "lstinline" && bytes.get(j) == Some(&b'{') {
                        if let Some((_, end)) = group(s, j, b'{', b'}') {
                            spans.push((start, end));
                            i = end;
                            continue;
                        }
                    } else if let Some(delim) = s[j..].chars().next() {
                        if delim != '\n' && delim != '\r' {
                            let after_open = j + delim.len_utf8();
                            let line_end = s[after_open..]
                                .find('\n')
                                .map(|p| after_open + p)
                                .unwrap_or(bytes.len());
                            let end = s[after_open..line_end]
                                .find(delim)
                                .map(|p| after_open + p + delim.len_utf8())
                                .unwrap_or(line_end);
                            spans.push((start, end));
                            i = end;
                            continue;
                        }
                    }
                }
            }
            _ => {
                i += 1;
            }
        }
    }
    spans
}

fn strip_non_executable(s: &str) -> String {
    let spans = non_executable_spans(s);
    if spans.is_empty() {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut cursor = 0;
    for (start, end) in spans {
        out.push_str(&s[cursor..start]);
        for b in s[start..end].bytes() {
            if b == b'\n' {
                out.push('\n');
            }
        }
        cursor = end;
    }
    out.push_str(&s[cursor..]);
    out
}

fn in_spans(spans: &[(usize, usize)], pos: usize) -> bool {
    let idx = spans.partition_point(|&(_, end)| end <= pos);
    idx < spans.len() && spans[idx].0 <= pos && pos < spans[idx].1
}

fn find_executable(
    s: &str,
    mut offset: usize,
    needle: &str,
    check_word_boundary: bool,
) -> Option<usize> {
    let spans = non_executable_spans(s);
    while let Some(rel) = s[offset..].find(needle) {
        let pos = offset + rel;
        let after = pos + needle.len();
        if in_spans(&spans, pos) {
            offset = after;
            continue;
        }
        if check_word_boundary
            && s.as_bytes()
                .get(after)
                .map(|b| b.is_ascii_alphabetic())
                .unwrap_or(false)
        {
            offset = after;
            continue;
        }
        return Some(pos);
    }
    None
}

fn option_enables_frozencache(opts: &str) -> bool {
    split_top(opts, ",").iter().any(|opt| {
        let opt = opt.trim();
        if opt == "frozencache" {
            return true;
        }
        if let Some(value) = opt.strip_prefix("frozencache") {
            if let Some(rhs) = value.trim_start().strip_prefix('=') {
                return !rhs.trim().eq_ignore_ascii_case("false");
            }
        }
        false
    })
}

fn minted_uses_frozencache(source: &str) -> bool {
    for command in ["usepackage", "RequirePackage"] {
        let needle = format!("\\{command}");
        let mut i = 0;
        while let Some(rel) = source[i..].find(&needle) {
            let p = i + rel;
            i = p + needle.len();
            if source
                .as_bytes()
                .get(i)
                .map(|b| b.is_ascii_alphabetic())
                .unwrap_or(false)
            {
                continue;
            }
            let opts = group(source, i, b'[', b']').map(|(o, end)| {
                i = end;
                o
            });
            let Some((packages, end)) = group(source, i, b'{', b'}') else {
                continue;
            };
            i = end;
            let loads_minted = split_top(&packages, ",")
                .iter()
                .any(|pkg| pkg.trim() == "minted");
            if loads_minted && opts.as_deref().is_some_and(option_enables_frozencache) {
                return true;
            }
        }
    }
    let needle = "\\PassOptionsToPackage";
    let mut i = 0;
    while let Some(rel) = source[i..].find(needle) {
        let p = i + rel;
        i = p + needle.len();
        if source
            .as_bytes()
            .get(i)
            .map(|b| b.is_ascii_alphabetic())
            .unwrap_or(false)
        {
            continue;
        }
        let Some((opts, after_opts)) = group(source, i, b'{', b'}') else {
            continue;
        };
        let Some((pkg, end)) = group(source, after_opts, b'{', b'}') else {
            i = after_opts;
            continue;
        };
        i = end;
        if pkg.trim() == "minted" && option_enables_frozencache(&opts) {
            return true;
        }
    }
    false
}

fn uncomment(s: &str) -> String {
    s.lines()
        .map(|line| {
            let mut escaped = false;
            for (i, c) in line.char_indices() {
                if c == '%' && !escaped {
                    return &line[..i];
                }
                if c == '\\' {
                    escaped = !escaped;
                } else {
                    escaped = false;
                }
            }
            line
        })
        .collect::<Vec<_>>()
        .join("\n")
}
fn collect_sources(
    main: &str,
    load: &mut impl FnMut(&str) -> Option<String>,
) -> BTreeMap<String, String> {
    let mut files = BTreeMap::new();
    let mut pending = vec![main.to_string()];
    while let Some(path) = pending.pop() {
        if files.contains_key(&path) || files.len() >= 256 {
            continue;
        }
        let Some(text) = load(&path) else {
            continue;
        };
        let clean = uncomment(&text);
        for command in ["input", "include", "subfile"] {
            for input in command_args(&clean, command) {
                if input.contains('\\') || input.contains('#') {
                    continue;
                }
                const TEX_SUFFIXES: [&str; 9] = ["tex", "sty", "cls", "fd", "aux", "bbl", "def", "clo", "ldf"];
                let has_tex_suffix = Path::new(&input)
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| TEX_SUFFIXES.iter().any(|s| e.eq_ignore_ascii_case(s)));
                let candidates: Vec<String> = if has_tex_suffix {
                    vec![input]
                } else {
                    vec![format!("{input}.tex"), input]
                };
                let parent = Path::new(&path).parent().unwrap_or(Path::new(""));
                if let Some(found) = candidates.iter().find_map(|candidate| {
                    let direct = normalize(Path::new(candidate));
                    if load(&direct).is_some() {
                        return Some(direct);
                    }
                    let relative = normalize(&parent.join(candidate));
                    if load(&relative).is_some() {
                        return Some(relative);
                    }
                    None
                }) {
                    pending.push(found);
                }
            }
        }
        // Project document classes can load packages directly or through a
        // local base class. Installed classes remain engine-provided inputs.
        for command in ["documentclass", "LoadClass", "LoadClassWithOptions"] {
            for class in command_args(&clean, command) {
                if class.contains('\\') || class.contains('#') {
                    continue;
                }
                let class_file = format!("{class}.cls");
                if load(&class_file).is_some() {
                    pending.push(class_file);
                }
            }
        }
        // Local style packages can load these features through RequirePackage.
        // Installed biblatex is metadata, not an editor source buffer.
        for command in ["usepackage", "RequirePackage"] {
            for packages in command_args(&clean, command) {
                for package in split_top(&packages, ",") {
                    if package == "biblatex" || package.contains('\\') || package.contains('#') {
                        continue;
                    }
                    let style = format!("{package}.sty");
                    if load(&style).is_some() {
                        pending.push(style);
                    }
                }
            }
        }
        files.insert(path, text);
    }
    files
}

/// The last `prepare` result with every input it read, as `load` returned it.
struct PreparedInputs {
    main: String,
    reads: BTreeMap<String, Option<String>>,
    /// Stands for the databases and styles among them.
    databases: String,
    prepared: Prepared,
}

thread_local! {
    static LAST_PREPARED: std::cell::RefCell<Option<PreparedInputs>> =
        const { std::cell::RefCell::new(None) };
}

/// Runs at every update. Reading the inputs again is cheap; parsing the
/// bibliography and running its style is not, so an unchanged set of inputs
/// reuses the last result.
pub fn prepare(main: &str, mut load: impl FnMut(&str) -> Option<String>) -> Prepared {
    let cached = LAST_PREPARED.with_borrow(|last| {
        let last = last.as_ref().filter(|last| last.main == main)?;
        let unchanged = last.reads.iter().all(|(path, text)| load(path) == *text);
        unchanged.then(|| last.prepared.clone())
    });
    let mut result = cached.unwrap_or_else(|| {
        let mut reads = BTreeMap::new();
        let prepared = prepare_uncached(main, |path| {
            let text = load(path);
            reads.entry(path.to_string()).or_insert_with(|| text.clone());
            text
        });
        let databases = database_digest(&reads);
        LAST_PREPARED.set(Some(PreparedInputs {
            main: main.to_string(),
            databases,
            reads,
            prepared: prepared.clone(),
        }));
        prepared
    });
    let databases = LAST_PREPARED.with_borrow(|last| last.as_ref().map_or(String::new(), |last| last.databases.clone()));
    reuse_executed_bbl(main, &mut result.files, databases, &mut load);
    result
}
fn is_biber_conf(path: &str) -> bool {
    matches!(
        path.strip_prefix("./").unwrap_or(path),
        "biber.conf" | ".biber.conf"
    )
}
fn is_database(path: &str) -> bool {
    path.ends_with(".bib") || path.ends_with(".bst") || is_biber_conf(path)
}
fn database_digest(reads: &BTreeMap<String, Option<String>>) -> String {
    let mut buf = String::new();
    for (path, text) in reads {
        if is_database(path) {
            buf.push_str(path);
            match text {
                Some(content) => {
                    buf.push_str("=1:");
                    buf.push_str(&content.len().to_string());
                    buf.push(':');
                    buf.push_str(content);
                }
                None => buf.push_str("=0"),
            }
            buf.push('\n');
        }
    }
    md5(buf)
}
fn warn_biber_conf(load: &mut impl FnMut(&str) -> Option<String>, warnings: &mut Vec<String>) {
    let mut found = Vec::new();
    for name in ["biber.conf", ".biber.conf"] {
        if load(name).is_some() {
            found.push(name);
        }
    }
    if !found.is_empty() {
        let names = found.join(" / ");
        let warning = format!(
            "Biber configuration file ({names}) is not applied by the embedded bibliography engine; bibliography output may differ from a full Biber build"
        );
        if !warnings.contains(&warning) {
            warnings.push(warning);
        }
    }
}

#[derive(PartialEq, Eq)]
struct BibCacheKey {
    main: String,
    biblatex: bool,
    resources: Vec<String>,
    style: String,
    cite_keys: Vec<String>,
    sorting: Option<String>,
    bibstyle: Option<String>,
    style_opt: Option<String>,
    mincrossrefs: Option<String>,
    minxrefs: Option<String>,
    natbib: bool,
}

struct CachedBib {
    key: BibCacheKey,
    reads: BTreeMap<String, Option<String>>,
    files: BTreeMap<String, String>,
    warnings: Vec<String>,
}

thread_local! {
    static LAST_BIB: std::cell::RefCell<Option<CachedBib>> =
        const { std::cell::RefCell::new(None) };
    #[cfg(test)]
    static BIB_CACHE_MISSES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn bibliography_cached(
    main: &str,
    source: &str,
    load: &mut impl FnMut(&str) -> Option<String>,
    result: &mut Prepared,
) {
    let biblatex = package_used(source, "biblatex");
    let resources = if biblatex {
        command_args(source, "addbibresource")
    } else {
        command_args(source, "bibliography")
    };
    if resources.is_empty() {
        return;
    }
    let style = command_args(source, "bibliographystyle")
        .first()
        .cloned()
        .unwrap_or_else(|| "plain".into());
    let cite_keys = extract_cite_keys(source);
    let key = BibCacheKey {
        main: main.to_string(),
        biblatex,
        resources,
        style,
        cite_keys,
        sorting: option_value(source, "sorting"),
        bibstyle: option_value(source, "bibstyle"),
        style_opt: option_value(source, "style"),
        mincrossrefs: option_value(source, "mincrossrefs"),
        minxrefs: option_value(source, "minxrefs"),
        natbib: source.contains("{natbib}"),
    };
    let hit = LAST_BIB.with_borrow(|last| {
        let last = last.as_ref().filter(|last| last.key == key)?;
        let unchanged = last.reads.iter().all(|(path, text)| load(path) == *text);
        unchanged.then(|| (last.files.clone(), last.warnings.clone()))
    });
    if let Some((files, warnings)) = hit {
        result.files.extend(files);
        result.warnings.extend(warnings);
        return;
    }
    #[cfg(test)]
    BIB_CACHE_MISSES.with(|c| c.set(c.get() + 1));
    let mut reads = BTreeMap::new();
    let mut bib_result = Prepared::default();
    bibliography(
        main,
        source,
        &mut |path| {
            let text = load(path);
            reads.entry(path.to_string()).or_insert_with(|| text.clone());
            text
        },
        &mut bib_result,
        None,
    );
    LAST_BIB.set(Some(CachedBib {
        key,
        reads,
        files: bib_result.files.clone(),
        warnings: bib_result.warnings.clone(),
    }));
    result.files.extend(bib_result.files);
    result.warnings.extend(bib_result.warnings);
}

fn prepare_uncached(main: &str, mut load: impl FnMut(&str) -> Option<String>) -> Prepared {
    let mut result = Prepared::default();
    let sources = collect_sources(main, &mut load);
    let combined = sources
        .values()
        .map(|s| uncomment(s))
        .collect::<Vec<_>>()
        .join("\n");
    bibliography_cached(main, &combined, &mut load, &mut result);
    result.bibliography_warning_count = result.warnings.len();
    for command in command_args(&combined, "ShellEscape") {
        result.warnings.push(format!(
            "External shell command is not executed by embedded preview: {command}"
        ));
    }
    let mut shell_offset = 0;
    while let Some(position) = combined[shell_offset..].find("\\write18") {
        shell_offset += position + "\\write18".len();
        if let Some((command, end)) = group(&combined, shell_offset, b'{', b'}') {
            result.warnings.push(format!(
                "External shell command is not executed by embedded preview: {command}"
            ));
            shell_offset = end;
        }
    }
    // A valid frozen Pygments cache is already handled by the installed minted
    // package. Preserve its exact styling and package behavior.
    let executable_combined = sources
        .values()
        .map(|s| strip_non_executable(s))
        .collect::<Vec<_>>()
        .join("\n");
    if !minted_uses_frozencache(&executable_combined)
        && (package_used(&executable_combined, "minted")
            || executable_combined.contains("\\begin{minted}")
            || executable_combined.contains("\\inputminted")
            || executable_combined.contains("\\mintinline"))
    {
        let mut settings = MintedSettings::default();
        for source in sources.values() {
            settings.collect(source);
        }
        for (path, source) in sources {
            let rewritten = highlight_source(&path, &source, &settings, &mut load, &mut result);
            if rewritten != source {
                result.files.insert(path, rewritten);
            }
        }
    }
    result
}

#[derive(Clone, PartialEq, Eq)]
struct BiblatexTemplateMeta {
    resources: Vec<String>,
    sorting: Option<String>,
    bibstyle: Option<String>,
    style_opt: Option<String>,
    mincrossrefs: Option<String>,
    minxrefs: Option<String>,
}

/// Per main file: the last source-scan BBL and the executed-control BBL that replaced it.
struct ExecutedBbl {
    bootstrap: String,
    databases: String,
    executed: String,
    /// The AUX and BCF files that name what `executed` holds.
    controls: BTreeMap<String, Option<String>>,
    biblatex_meta: Option<BiblatexTemplateMeta>,
}
thread_local! {
    static BBL_CACHE: std::cell::RefCell<BTreeMap<String, ExecutedBbl>> =
        const { std::cell::RefCell::new(BTreeMap::new()) };
}

fn bbl_name(main: &str) -> String {
    let job = Path::new(main).file_stem().unwrap_or_default().to_string_lossy();
    format!("{job}.bbl")
}

fn bcf_name(main: &str) -> String {
    let job = Path::new(main).file_stem().unwrap_or_default().to_string_lossy();
    format!("{job}.bcf")
}

fn current_biblatex_state(main: &str) -> Option<(BiblatexTemplateMeta, Vec<String>)> {
    LAST_BIB.with_borrow(|last| {
        let key = &last.as_ref()?.key;
        (key.main == main && key.biblatex).then(|| {
            (
                BiblatexTemplateMeta {
                    resources: key.resources.clone(),
                    sorting: key.sorting.clone(),
                    bibstyle: key.bibstyle.clone(),
                    style_opt: key.style_opt.clone(),
                    mincrossrefs: key.mincrossrefs.clone(),
                    minxrefs: key.minxrefs.clone(),
                },
                key.cite_keys.clone(),
            )
        })
    })
}

fn patch_single_section_bcf(bcf_xml: &str, cite_keys: &[String]) -> Option<String> {
    if cite_keys.is_empty() {
        return None;
    }
    let mut deduped = Vec::with_capacity(cite_keys.len());
    let mut seen = BTreeSet::new();
    for key in cite_keys {
        if key.is_empty()
            || key
                .chars()
                .any(|c| matches!(c, '&' | '<' | '>' | '"' | '\'') || c.is_control())
        {
            return None;
        }
        if seen.insert(key.as_str()) {
            deduped.push(key.as_str());
        }
    }

    let section_starts: Vec<usize> = bcf_xml
        .match_indices("<bcf:section")
        .filter_map(|(pos, _)| {
            let next = bcf_xml.as_bytes().get(pos + "<bcf:section".len()).copied();
            matches!(next, Some(b' ' | b'\t' | b'\r' | b'\n' | b'>' | b'/')).then_some(pos)
        })
        .collect();
    if section_starts.len() != 1 {
        return None;
    }
    let open_tag = r#"<bcf:section number="0">"#;
    let section_start = section_starts[0];
    if !bcf_xml[section_start..].starts_with(open_tag) {
        return None;
    }
    let close_tag = "</bcf:section>";
    if bcf_xml.matches(close_tag).count() != 1 {
        return None;
    }
    let body_start = section_start + open_tag.len();
    let body_end = body_start + bcf_xml[body_start..].find(close_tag)?;
    let body = &bcf_xml[body_start..body_end];
    if body.contains(r#"type="set""#) || body.contains("type='set'") {
        return None;
    }

    let mut cleaned = String::with_capacity(body.len());
    let mut cursor = 0;
    while let Some(rel) = body[cursor..].find("<bcf:citekey") {
        let elem_start = cursor + rel;
        let after_name = elem_start + "<bcf:citekey".len();
        if !matches!(
            body.as_bytes().get(after_name).copied(),
            Some(b' ' | b'\t' | b'\r' | b'\n' | b'>' | b'/')
        ) {
            cleaned.push_str(&body[cursor..after_name]);
            cursor = after_name;
            continue;
        }
        let open_end = after_name + body[after_name..].find('>')?;
        let elem_end = if body.as_bytes()[open_end - 1] == b'/' {
            open_end + 1
        } else {
            let close_start = open_end + 1 + body[open_end + 1..].find("</bcf:citekey>")?;
            close_start + "</bcf:citekey>".len()
        };

        cleaned.push_str(&body[cursor..elem_start]);
        let line_prefix_start = cleaned.rfind('\n').map_or(0, |p| p + 1);
        let prefix_is_ws = cleaned[line_prefix_start..]
            .bytes()
            .all(|b| b == b' ' || b == b'\t');
        let rest = &body[elem_end..];
        let rest_ws_len = rest
            .bytes()
            .take_while(|&b| b == b' ' || b == b'\t')
            .count();
        let after_ws = &rest[rest_ws_len..];
        let (suffix_is_line_end, advance_len) = if after_ws.starts_with("\r\n") {
            (true, rest_ws_len + 2)
        } else if after_ws.starts_with('\n') {
            (true, rest_ws_len + 1)
        } else if after_ws.is_empty() {
            (true, rest_ws_len)
        } else {
            (false, 0)
        };
        if prefix_is_ws && suffix_is_line_end {
            cleaned.truncate(line_prefix_start);
            cursor = elem_end + advance_len;
        } else {
            cursor = elem_end;
        }
    }
    cleaned.push_str(&body[cursor..]);

    let mut out = String::with_capacity(bcf_xml.len() + deduped.len() * 48);
    out.push_str(&bcf_xml[..body_start]);
    out.push_str(&cleaned);
    for (idx, key) in deduped.iter().enumerate() {
        out.push_str(&format!(
            r#"<bcf:citekey order="{}">{}</bcf:citekey>"#,
            idx + 1,
            key
        ));
    }
    out.push_str(&bcf_xml[body_end..]);
    Some(out)
}

// Any change to main.bbl reruns TeX. The bootstrap is a function of the citations and
// databases a source scan finds, so while it is unchanged the executed BBL still holds;
// refresh_embedded_bibliography corrects anything else. The scan misses citations by
// other commands and what the control file says about fields, so with other databases
// the last control files say what is new. On a warm biblatex citation edit with
// unchanged preamble options, carrying forward the single-section .bcf template avoids
// polluting pass 1 with a crude bootstrap BBL.
fn reuse_executed_bbl(main: &str, files: &mut BTreeMap<String, String>, databases: String, load: &mut impl FnMut(&str) -> Option<String>) {
    let name = bbl_name(main);
    let biblatex_state = current_biblatex_state(main);
    let current_meta = biblatex_state.as_ref().map(|(meta, _)| meta.clone());
    BBL_CACHE.with_borrow_mut(|cache| {
        let Some(bbl) = files.get_mut(&name) else {
            cache.remove(main);
            return;
        };
        match cache.get_mut(main) {
            Some(last) if last.bootstrap == *bbl => {
                if last.databases != databases {
                    last.databases = databases;
                    let controls = &last.controls;
                    let prepared = prepare_from_controls_uncached(main, |path| controls.get(path).cloned().unwrap_or_else(|| load(path)));
                    last.executed = prepared.files.get(&name).unwrap_or(&last.executed).clone();
                }
                bbl.clone_from(&last.executed);
            }
            Some(last) => {
                let bcf = bcf_name(main);
                let patched = biblatex_state
                    .as_ref()
                    .filter(|(meta, _)| last.biblatex_meta.as_ref() == Some(meta))
                    .and_then(|(_, cite_keys)| {
                        let bcf_xml = last.controls.get(&bcf).and_then(Option::as_deref)?;
                        patch_single_section_bcf(bcf_xml, cite_keys)
                    });
                if let Some(patched_bcf) = patched {
                    let prepared = {
                        let controls = &last.controls;
                        prepare_from_controls_uncached(main, |path| {
                            if path == bcf {
                                Some(patched_bcf.clone())
                            } else {
                                controls.get(path).cloned().unwrap_or_else(|| load(path))
                            }
                        })
                    };
                    if prepared.warnings.is_empty() {
                        if let Some(new_bbl) = prepared.files.get(&name).filter(|s| !s.is_empty()) {
                            last.bootstrap.clone_from(bbl);
                            last.databases = databases;
                            last.executed.clone_from(new_bbl);
                            last.controls.insert(bcf, Some(patched_bcf));
                            bbl.clone_from(new_bbl);
                            return;
                        }
                    }
                }
                *last = ExecutedBbl {
                    bootstrap: bbl.clone(),
                    databases,
                    executed: bbl.clone(),
                    controls: BTreeMap::new(),
                    biblatex_meta: current_meta,
                };
            }
            None => {
                let last = ExecutedBbl {
                    bootstrap: bbl.clone(),
                    databases,
                    executed: bbl.clone(),
                    controls: BTreeMap::new(),
                    biblatex_meta: current_meta,
                };
                cache.insert(main.to_string(), last);
            }
        }
    });
}

struct ControlPreparedInputs {
    main: String,
    reads: BTreeMap<String, Option<String>>,
    controls: BTreeMap<String, Option<String>>,
    prepared: Prepared,
}

thread_local! {
    static LAST_CONTROL_PREPARED: std::cell::RefCell<Option<ControlPreparedInputs>> =
        const { std::cell::RefCell::new(None) };
    #[cfg(test)]
    static CONTROL_PREPARE_MISSES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

// Actual TeX execution supplies expanded citation/resource names and section
// contexts. Source scanning is only the first-pass bootstrap.
pub fn prepare_from_controls(main: &str, mut load: impl FnMut(&str) -> Option<String>) -> Prepared {
    let cached = LAST_CONTROL_PREPARED.with_borrow(|last| {
        let last = last.as_ref().filter(|last| last.main == main)?;
        let unchanged = last.reads.iter().all(|(path, text)| load(path) == *text);
        unchanged.then(|| (last.prepared.clone(), last.controls.clone()))
    });
    let (result, controls) = cached.unwrap_or_else(|| {
        #[cfg(test)]
        CONTROL_PREPARE_MISSES.with(|c| c.set(c.get() + 1));
        let mut reads = BTreeMap::new();
        let mut controls = BTreeMap::new();
        let prepared = prepare_from_controls_uncached(main, |path| {
            let text = load(path);
            if path.ends_with(".aux") || path.ends_with(".bcf") {
                controls.entry(path.to_string()).or_insert_with(|| text.clone());
            }
            reads.entry(path.to_string()).or_insert_with(|| text.clone());
            text
        });
        LAST_CONTROL_PREPARED.set(Some(ControlPreparedInputs {
            main: main.to_string(),
            reads,
            controls: controls.clone(),
            prepared: prepared.clone(),
        }));
        (prepared, controls)
    });
    if let Some(bbl) = result.files.get(&bbl_name(main)) {
        BBL_CACHE.with_borrow_mut(|cache| {
            if let Some(last) = cache.get_mut(main) {
                last.executed.clone_from(bbl);
                last.controls = controls;
            }
        });
    }
    result
}

fn prepare_from_controls_uncached(
    main: &str,
    mut load: impl FnMut(&str) -> Option<String>,
) -> Prepared {
    let mut result = Prepared::default();
    let control = match bibliography_control::read(main, &mut load) {
        Ok(Some(control)) => control,
        Ok(None) => return result,
        Err(error) => {
            result.warnings.push(error);
            return result;
        }
    };
    let job = Path::new(main)
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy();
    let output = format!("{job}.bbl");
    if load(&output).is_some() {
        return result;
    }
    if !control.biblatex {
        let section = &control.sections[0];
        let source = format!(
            "\\bibliographystyle{{{}}}\\bibliography{{{}}}\\nocite{{{}}}",
            control.style,
            section.resources.join(","),
            section.keys.join(",")
        );
        bibliography(main, &source, &mut load, &mut result, None);
        return result;
    }
    warn_biber_conf(&mut load, &mut result.warnings);
    let mut assembled = String::new();
    for section in &control.sections {
        if section.keys.is_empty() {
            continue;
        }
        let lists = if section.lists.is_empty() {
            vec![bibliography_control::List {
                name: "nty/global//global/global".into(),
                sorting: "nty".into(),
                kind: "entry".into(),
                ..bibliography_control::List::default()
            }]
        } else {
            section.lists.clone()
        };
        let mut blocks = Vec::new();
        let (mut aliases, mut known) = (Vec::new(), BTreeSet::new());
        for list in lists {
            let source = format!(
                "\\usepackage[sorting={}]{{biblatex}}{}\\nocite{{{}}}",
                list.sorting,
                section
                    .resources
                    .iter()
                    .map(|path| format!("\\addbibresource{{{path}}}"))
                    .collect::<String>(),
                section.keys.join(",")
            );
            let mut prepared = Prepared::default();
            bibliography(
                main,
                &source,
                &mut load,
                &mut prepared,
                control.document.as_ref().map(|doc| (doc, &list)),
            );
            for warning in prepared.warnings {
                if !result.warnings.contains(&warning) {
                    result.warnings.push(warning);
                }
            }
            if let Some(bbl) = prepared.files.get(&output) {
                if assembled.is_empty() {
                    assembled.push_str(bbl.split("\\refsection{").next().unwrap_or(""));
                }
                if let Some(start) = bbl.find("\\datalist[").filter(|_| bbl.contains("\n\\entry{")) {
                    if let Some(end) = bbl.rfind("\\enddatalist") {
                        let mut block = bbl[start..end + "\\enddatalist".len()].to_string();
                        if let (Some(open), Some(close)) = (block.find('{'), block.find('}')) {
                            block.replace_range(open + 1..close, &list.name);
                        }
                        if list.kind != "entry" {
                            block = block.replacen("\\datalist[entry]", &format!("\\datalist[{}]", list.kind), 1);
                        }
                        blocks.push(block);
                    }
                }
                for line in bbl.lines().filter(|line| line.starts_with("\\keyalias")) {
                    if known.insert(line.to_string()) {
                        aliases.push(line.to_string());
                    }
                }
            }
        }
        if !blocks.is_empty() {
            assembled.push_str(&format!(
                "\\refsection{{{}}}\n{}\n{}\\endrefsection\n",
                section.number,
                blocks.join("\n"),
                aliases.iter().map(|alias| format!("{alias}\n")).collect::<String>()
            ));
        }
    }
    if !assembled.is_empty() {
        assembled.push_str("\\endinput\n");
        if let Some(encoding) = control.document.as_ref().and_then(|document| bibliography_control::encoding(document, None)) {
            assembled = bibliography_control::encoded(&assembled, &encoding);
        }
        result.files.insert(output, assembled);
    }
    result
}

#[derive(Clone, Debug)]
struct Entry {
    kind: String,
    key: String,
    fields: BTreeMap<String, String>,
}
struct BibParser<'a> {
    s: &'a str,
    /// Biber takes the last of two equal fields, BibTeX the first.
    biber: bool,
    i: usize,
    strings: BTreeMap<String, String>,
    /// Bytes that strings may still add: each may name the one before twice, and so on.
    room: usize,
    warnings: Vec<String>,
    /// Strings nothing defines, with the key of the entry that names them.
    undefined: Vec<(String, String)>,
    entry: String,
    preamble: String,
}
impl<'a> BibParser<'a> {
    fn advance_char(&mut self) {
        if let Some(ch) = self.s[self.i..].chars().next() {
            self.i += ch.len_utf8();
        }
    }
    fn skip(&mut self) {
        loop {
            self.i = whitespace(self.s, self.i);
            if self.biber && self.s.as_bytes().get(self.i) == Some(&b'%') {
                while self.i < self.s.len() && self.s.as_bytes()[self.i] != b'\n' {
                    self.i += 1;
                }
            } else {
                break;
            }
        }
    }
    fn token(&mut self) -> String {
        self.skip();
        let start = self.i;
        while self.i < self.s.len()
            && !self.s.as_bytes()[self.i].is_ascii_whitespace()
            && !b"=,{}()#\"%'".contains(&self.s.as_bytes()[self.i])
        {
            self.i += 1;
        }
        self.s[start..self.i].into()
    }
    fn value(&mut self) -> Option<String> {
        let mut output = String::new();
        loop {
            self.skip();
            if let Some((v, end)) = group(self.s, self.i, b'{', b'}') {
                output.push_str(&v);
                self.i = end;
            } else if self.s.as_bytes().get(self.i) == Some(&b'"') {
                self.i += 1;
                let start = self.i;
                let mut braces = 0i32;
                while self.i < self.s.len() {
                    match self.s.as_bytes()[self.i] {
                        b'\\' => {
                            self.i += 1;
                            self.advance_char();
                            continue;
                        }
                        b'{' => braces += 1,
                        b'}' if !self.biber && braces == 0 => return None,
                        b'}' => braces -= 1,
                        b'"' if braces == 0 => break,
                        _ => {}
                    }
                    self.i += 1;
                }
                output.push_str(&self.s[start..self.i]);
                if self.i < self.s.len() {
                    self.i += 1;
                }
            } else {
                let token = self.token();
                if token.starts_with(|c: char| c.is_ascii_digit()) {
                    // A number, or a slip such as 2020-05: no string name starts with a digit.
                    output.push_str(&token);
                } else if let Some(value) = self.strings.get(&token.to_lowercase()) {
                    if let Some(room) = self.room.checked_sub(value.len()) {
                        self.room = room;
                        output.push_str(value);
                    } else if std::mem::take(&mut self.room) > 0 {
                        self.warnings.push(format!("BibTeX string '{token}' and what follows is left out, since the strings are too long"));
                    }
                } else if !token.is_empty() {
                    self.undefined.push((self.entry.clone(), token));
                }
            }
            self.skip();
            if self.s.as_bytes().get(self.i) != Some(&b'#') {
                break;
            }
            self.i += 1;
        }
        // BibTeX and Biber reduce every run of white space in a value, line
        // breaks included, to one space; outer blanks are kept on @string parts
        // and trimmed only after field concatenation.
        let blank = |c: Option<char>| {
            if c.is_some_and(|c| c.is_ascii_whitespace()) {
                " "
            } else {
                ""
            }
        };
        let words = output.split_ascii_whitespace().collect::<Vec<_>>().join(" ");
        if words.is_empty() {
            return Some(blank(output.chars().next()).into());
        }
        Some(format!(
            "{}{words}{}",
            blank(output.chars().next()),
            blank(output.chars().next_back())
        ))
    }
    // BibTeX ends an entry key only at white space, a comma or the closing
    // brace, so keys such as DOIs keep their parentheses.
    fn key(&mut self, close: u8) -> String {
        self.skip();
        let start = self.i;
        while self.i < self.s.len() {
            let b = self.s.as_bytes()[self.i];
            if b.is_ascii_whitespace() || b == b',' || (close == b'}' && b == close) {
                break;
            }
            self.i += 1;
        }
        self.s[start..self.i].into()
    }
    fn parse(&mut self) -> Vec<Entry> {
        let mut entries = Vec::new();
        while self.i < self.s.len() {
            let mut comment = false;
            let Some(p) = self.s[self.i..].bytes().position(|b| {
                match b {
                    b'\n' | b'\r' => comment = false,
                    b'%' if self.biber => comment = true,
                    _ => {}
                }
                b == b'@' && !comment
            }) else {
                break;
            };
            self.i += p + 1;
            let kind = self.token().to_lowercase();
            self.entry.clear();
            self.skip();
            let Some(open) = self.s.as_bytes().get(self.i).copied() else {
                break;
            };
            if open != b'{' && open != b'(' {
                // No entry, such as an e-mail address. The next one can start here.
                continue;
            }
            let close = if open == b'{' { b'}' } else { b')' };
            self.i += 1;
            if kind == "preamble" {
                if let Some(value) = self.value() {
                    self.preamble.push_str(value.trim());
                }
                while self.i < self.s.len() && self.s.as_bytes()[self.i] != close {
                    self.i += 1;
                }
                self.i += usize::from(self.i < self.s.len());
                continue;
            }
            if kind == "comment" {
                if !self.biber {
                    continue;
                }
                if let Some((_, end)) = group(self.s, self.i - 1, open, close) {
                    self.i = end;
                }
                continue;
            }
            if kind == "string" {
                let key = self.token().to_lowercase();
                self.skip();
                if self.s.as_bytes().get(self.i) == Some(&b'=') {
                    self.i += 1;
                    if let Some(v) = self.value() {
                        self.strings.insert(key, v);
                    }
                }
                while self.i < self.s.len() && self.s.as_bytes()[self.i] != close {
                    self.i += 1;
                }
                self.i += usize::from(self.i < self.s.len());
                continue;
            }
            let key = self.key(close);
            self.entry = key.clone();
            self.skip();
            let mut fields = BTreeMap::new();
            let mut need_comma = false;
            if self.s.as_bytes().get(self.i) == Some(&b',') {
                self.i += 1;
            } else if !self.biber && self.s.as_bytes().get(self.i) != Some(&close) {
                self.warnings
                    .push(format!("Malformed BibTeX field in '{key}'"));
                entries.push(Entry { kind, key, fields });
                continue;
            }
            loop {
                self.skip();
                if self.i >= self.s.len() {
                    self.warnings.push(format!("Unclosed BibTeX entry '{key}'"));
                    break;
                }
                if self.s.as_bytes()[self.i] == close {
                    self.i += 1;
                    break;
                }
                if need_comma {
                    if self.s.as_bytes()[self.i] == b',' {
                        self.i += 1;
                        need_comma = false;
                        continue;
                    }
                    if !self.biber {
                        self.warnings
                            .push(format!("Malformed BibTeX field in '{key}'"));
                        break;
                    }
                } else if self.s.as_bytes()[self.i] == b',' {
                    if !self.biber {
                        self.warnings
                            .push(format!("Malformed BibTeX field in '{key}'"));
                        break;
                    }
                    self.i += 1;
                    continue;
                }
                let name = self.token().to_lowercase();
                self.skip();
                if name.is_empty() || self.s.as_bytes().get(self.i) != Some(&b'=') {
                    self.warnings
                        .push(format!("Malformed BibTeX field in '{key}'"));
                    if !self.biber {
                        break;
                    }
                    if !matches!(
                        self.s.as_bytes().get(self.i).copied(),
                        Some(b) if b == close || b == b','
                    ) {
                        self.advance_char();
                    }
                    continue;
                }
                self.i += 1;
                let Some(v) = self.value() else {
                    self.warnings
                        .push(format!("Malformed BibTeX field in '{key}'"));
                    break;
                };
                let v = v.trim().to_string();
                if self.biber || !fields.contains_key(&name) {
                    fields.insert(name, v);
                }
                need_comma = true;
            }
            entries.push(Entry { kind, key, fields });
        }
        entries
    }
}
const PARSED_BIB_CACHE_MAX: usize = 16;

type ParsedBibOutput = (Vec<Entry>, Vec<String>, Vec<(String, String)>, String);

struct ParsedBibEntry {
    biber: bool,
    style_macros: BTreeMap<String, String>,
    content_hash: u64,
    content: String,
    output: ParsedBibOutput,
}

thread_local! {
    static PARSED_BIB_CACHE: std::cell::RefCell<Vec<ParsedBibEntry>> =
        const { std::cell::RefCell::new(Vec::new()) };
    #[cfg(test)]
    static PARSED_BIB_MISSES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn hash_str(s: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::hash::DefaultHasher::new();
    s.hash(&mut hasher);
    hasher.finish()
}

#[cfg(test)]
fn parse_bib(s: &str) -> (Vec<Entry>, Vec<String>) {
    let (entries, warnings, _, _) = parse_bib_with_macros(s, &BTreeMap::new(), false);
    (entries, warnings)
}
fn parse_bib_with_macros(
    s: &str,
    style_macros: &BTreeMap<String, String>,
    biber: bool,
) -> ParsedBibOutput {
    let content_hash = hash_str(s);
    let cached = PARSED_BIB_CACHE.with_borrow_mut(|cache| {
        let idx = cache.iter().position(|entry| {
            entry.biber == biber
                && entry.content_hash == content_hash
                && entry.content.len() == s.len()
                && entry.style_macros == *style_macros
                && entry.content == s
        })?;
        let entry = cache.remove(idx);
        let output = entry.output.clone();
        cache.push(entry);
        Some(output)
    });
    if let Some(output) = cached {
        return output;
    }
    #[cfg(test)]
    PARSED_BIB_MISSES.with(|c| c.set(c.get() + 1));
    let output = parse_bib_with_macros_uncached(s, style_macros, biber);
    PARSED_BIB_CACHE.with_borrow_mut(|cache| {
        if cache.len() >= PARSED_BIB_CACHE_MAX {
            cache.remove(0);
        }
        cache.push(ParsedBibEntry {
            biber,
            style_macros: style_macros.clone(),
            content_hash,
            content: s.to_string(),
            output: output.clone(),
        });
    });
    output
}
fn parse_bib_with_macros_uncached(
    s: &str,
    style_macros: &BTreeMap<String, String>,
    biber: bool,
) -> ParsedBibOutput {
    let months = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];
    let mut strings = BTreeMap::new();
    for (index, m) in months.iter().enumerate() {
        let value = if biber { (index + 1).to_string() } else { m.to_string() };
        strings.insert(m[..3].to_lowercase(), value);
    }
    strings.extend(style_macros.clone());
    let mut parser = BibParser {
        s,
        biber,
        i: 0,
        strings,
        room: 16 << 20,
        warnings: Vec::new(),
        undefined: Vec::new(),
        entry: String::new(),
        preamble: String::new(),
    };
    let entries = parser.parse();
    (entries, parser.warnings, parser.undefined, parser.preamble)
}
/// biblatex's name lists.
const NAME_FIELDS: [&str; 19] = [
    "author",
    "shortauthor",
    "editor",
    "shorteditor",
    "editora",
    "editorb",
    "editorc",
    "translator",
    "bookauthor",
    "annotator",
    "commentator",
    "introduction",
    "foreword",
    "afterword",
    "holder",
    "namea",
    "nameb",
    "namec",
    "sortname",
];
const VERBATIM_FIELDS: [&str; 7] = ["url", "doi", "eprint", "file", "verba", "verbb", "verbc"];
/// The TeX accent commands and their combining marks.
const ACCENTS: [(&str, char); 20] = [
    ("`", '\u{300}'),
    ("'", '\u{301}'),
    ("^", '\u{302}'),
    ("~", '\u{303}'),
    ("=", '\u{304}'),
    ("u", '\u{306}'),
    (".", '\u{307}'),
    ("\"", '\u{308}'),
    ("h", '\u{309}'),
    ("r", '\u{30a}'),
    ("H", '\u{30b}'),
    ("v", '\u{30c}'),
    ("G", '\u{30f}'),
    ("d", '\u{323}'),
    ("textcommabelow", '\u{326}'),
    ("c", '\u{327}'),
    ("k", '\u{328}'),
    ("b", '\u{331}'),
    ("t", '\u{311}'),
    ("textrighthorn", '\u{31b}'),
];
/// The combining mark of a TeX accent command.
fn accent_mark(command: &str) -> Option<char> {
    ACCENTS.iter().find(|(name, _)| *name == command).map(|(_, mark)| *mark)
}
/// The letters TeX has commands for. The first command is the one Biber writes.
const TEX_LETTERS: [(&str, &str); 30] = [
    ("aa", "å"), ("AA", "Å"), ("ae", "æ"), ("AE", "Æ"), ("oe", "œ"), ("OE", "Œ"), ("o", "ø"), ("O", "Ø"), ("l", "ł"),
    ("L", "Ł"), ("ss", "ß"), ("i", "ı"), ("j", "ȷ"), ("dh", "ð"), ("DH", "Ð"), ("dj", "đ"), ("DJ", "Đ"), ("ng", "ŋ"),
    ("NG", "Ŋ"), ("th", "þ"), ("TH", "Þ"), ("ij", "ĳ"), ("IJ", "Ĳ"), ("ohorn", "ơ"), ("OHORN", "Ơ"), ("uhorn", "ư"),
    ("UHORN", "Ư"), ("textflorin", "ƒ"), ("textthorn", "þ"), ("Thorn", "Þ"),
];
/// The other characters that Biber reads from a command.
const TEX_SYMBOLS: [(&str, &str); 53] = [
    ("textendash", "–"), ("textemdash", "—"), ("textquoteleft", "‘"), ("textquoteright", "’"),
    ("quotesinglbase", "‚"), ("textquotedblleft", "“"), ("textquotedblright", "”"), ("quotedblbase", "„"),
    ("guilsinglleft", "‹"), ("guilsinglright", "›"), ("guillemotleft", "«"), ("guillemotright", "»"),
    ("textexclamdown", "¡"), ("textquestiondown", "¿"), ("dag", "†"), ("ddag", "‡"), ("textbullet", "•"),
    ("textperthousand", "‰"), ("textpertenthousand", "‱"), ("textreferencemark", "※"), ("textinterrobang", "‽"),
    ("textoverline", "‾"), ("langle", "⟨"), ("rangle", "⟩"), ("S", "§"), ("textsection", "§"), ("P", "¶"),
    ("textparagraph", "¶"), ("pounds", "£"), ("textsterling", "£"), ("copyright", "©"), ("textcopyright", "©"),
    ("textregistered", "®"), ("textcent", "¢"), ("textcurrency", "¤"), ("textyen", "¥"), ("textbrokenbar", "¦"),
    ("textasciidieresis", "¨"), ("textasciimacron", "¯"), ("textasciiacute", "´"), ("textasciicedilla", "¸"),
    ("textordfeminine", "ª"), ("textordmasculine", "º"), ("textdegree", "°"), ("textminus", "−"),
    ("textonesuperior", "¹"), ("texttwosuperior", "²"), ("textthreesuperior", "³"), ("textperiodcentered", "·"),
    ("textcentereddot", "·"), ("textonequarter", "¼"), ("textonehalf", "½"), ("textthreequarters", "¾"),
];
fn named(table: &[(&str, &'static str)], command: &str) -> Option<&'static str> {
    table.iter().find(|(name, _)| *name == command).map(|(_, text)| *text)
}
/// The letter a TeX command stands for.
fn tex_letter(command: &str) -> Option<&'static str> {
    named(&TEX_LETTERS, command)
}
/// Decomposed text with its accents and special characters as TeX commands. Of
/// the characters without a command here, Biber knows only phonetic letters.
fn tex_commands(text: &str) -> String {
    let accent = |c: char| ACCENTS.iter().find(|(_, mark)| *mark == c).map(|(name, _)| *name);
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        let mut buffer = [0; 4];
        let c = &*c.encode_utf8(&mut buffer);
        let name = |table: &[(&'static str, &str)]| table.iter().find(|(_, text)| *text == c).map(|(name, _)| *name);
        let mut letter = match c {
            "\u{2010}" | "\u{2011}" => "-".into(),
            "\u{2012}" | "–" => "--".into(),
            "—" => "---".into(),
            "…" => "{$\\dots$}".into(),
            // Biber leaves these two to the encoding.
            "£" | "¶" => c.into(),
            "i" if chars.peek().is_some_and(|next| accent(*next).is_some()) => "\\i".into(),
            _ => match (name(&TEX_LETTERS), name(&TEX_SYMBOLS)) {
                (Some(name), _) => format!("\\{name}{{}}"),
                (None, Some(name)) if name.starts_with("text") || name.starts_with("guil") => format!("\\{name}{{}}"),
                (None, Some(name)) => format!("{{$\\{name}$}}"),
                _ => c.into(),
            },
        };
        if !c.chars().all(char::is_alphabetic) {
            out.push_str(&std::mem::take(&mut letter));
        }
        // shortcut: more marks than any letter has stay as they are.
        for _ in 0..8 {
            let Some(name) = chars.peek().and_then(|next| accent(*next)) else { break };
            chars.next();
            letter = format!("\\{name}{{{letter}}}");
        }
        out.push_str(&letter);
    }
    out
}
/// Where the command after the backslash at `start` ends: a word or one character.
fn command_end(s: &str, start: usize) -> usize {
    let name = &s[start + 1..];
    let word = name.find(|c: char| !c.is_ascii_alphabetic()).unwrap_or(name.len());
    start + 1 + if word > 0 { word } else { name.chars().next().map_or(0, char::len_utf8) }
}
/// Where the command at `start` ends, with the space before the letter of \v S.
fn accent_end(s: &str, start: usize) -> usize {
    let end = command_end(s, start);
    let command = &s[start + 1..end];
    if accent_mark(command).is_some() || tex_letter(command).is_some() {
        whitespace(s, end)
    } else {
        end
    }
}
/// The accented letter written by the command at `start`, and where it ends.
/// None when the command is no accent or Unicode has no such letter.
fn accented_letter(s: &str, start: usize) -> Option<(String, usize)> {
    let end = command_end(s, start);
    let mark = accent_mark(&s[start + 1..end])?;
    let at = whitespace(s, end);
    let (base, end) = match s[at..].chars().next()? {
        // No letter has more than a few accents; each deeper level would double the work.
        '{' => group(&s[..(at + 99..s.len()).find(|&end| s.is_char_boundary(end)).unwrap_or(s.len())], at, b'{', b'}')
            .filter(|(inner, _)| inner.matches('\\').count() < 4)
            .map(|(inner, end)| (decode_accents(inner.trim()), end))?,
        '\\' => {
            let end = command_end(s, at);
            (tex_letter(&s[at + 1..end])?.to_string(), whitespace(s, end))
        }
        c => (c.to_string(), at + c.len_utf8()),
    };
    let base = match base.as_str() {
        "ı" => "i",
        "ȷ" => "j",
        base => base,
    };
    let letter = bibliography_control::compose(&format!("{base}{mark}"))?;
    let mut chars = letter.chars();
    (chars.next()?.is_alphabetic() && chars.next().is_none()).then_some((letter, end))
}
/// Biber turns TeX accents and letters into Unicode before it does anything
/// else with a value: {\"U}ber becomes Über and {\O}ks becomes {Ø}ks.
fn decode_accents(s: &str) -> String {
    // The braces of \emph{\'e} belong to the command.
    let after_command = |mut text: &str| {
        while text.ends_with('}') {
            let Some(open) = text.rfind('{') else { return false };
            text = &text[..open];
        }
        let name = text.trim_end_matches(|c: char| c.is_ascii_alphabetic());
        name.len() < text.len() && name.ends_with('\\')
    };
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while let Some(c) = s[i..].chars().next() {
        if c == '{' && s[i + 1..].starts_with('\\') {
            if let Some((letter, end)) = accented_letter(s, i + 1) {
                if s[end..].starts_with('}') && !after_command(&out) {
                    out.push_str(&letter);
                    i = end + 1;
                    continue;
                }
            }
        }
        if c == '\\' {
            if let Some((letter, end)) = accented_letter(s, i) {
                out.push_str(&letter);
                i = end;
                continue;
            }
            let end = command_end(s, i);
            let command = &s[i + 1..end];
            let dashes = s[end..].len() - s[end..].trim_start_matches('-').len();
            // The space of \TeX\ is a plain one behind \TeX{}.
            let control_space = command.starts_with(|c: char| c.is_ascii_alphabetic()) && s[end..].starts_with('\\') && whitespace(s, end + 1) > end + 1;
            if let Some(letter) = tex_letter(command) {
                out.push_str(letter);
                i = if control_space {
                    end + 1
                } else if s[end..].starts_with("{}") {
                    end + 2
                } else {
                    whitespace(s, end)
                };
            } else if control_space {
                out.push_str(named(&TEX_SYMBOLS, command).unwrap_or(&s[i..end]));
                out.push_str("{}");
                i = end + 1;
            } else if let Some(symbol) = named(&TEX_SYMBOLS, command) {
                out.push_str(symbol);
                i = whitespace(s, end);
            } else if command == "-" && (1..3).contains(&dashes) && s[end + dashes..].starts_with(|c: char| c.is_alphanumeric() || c.is_whitespace()) {
                out.push(if dashes > 1 { '—' } else { '–' });
                i = whitespace(s, end + dashes);
            } else {
                out.push_str(&s[i..end]);
                i = end;
            }
            continue;
        }
        out.push(c);
        i += c.len_utf8();
    }
    if out.is_ascii() {
        out
    } else {
        bibliography_control::compose(&out).unwrap_or(out)
    }
}
fn field<'a>(e: &'a Entry, name: &str) -> &'a str {
    e.fields.get(name).map(String::as_str).unwrap_or("")
}
fn split_top(s: &str, delimiter: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut i = 0;
    let mut depth = 0;
    while i < s.len() {
        let c = s.as_bytes()[i];
        if c == b'{' {
            depth += 1;
        } else if c == b'}' {
            depth -= 1;
        }
        if depth == 0 && s.as_bytes()[i..].get(..delimiter.len()).is_some_and(|text| text.eq_ignore_ascii_case(delimiter.as_bytes())) {
            out.push(s[start..i].trim().into());
            i += delimiter.len();
            start = i;
        } else {
            i += s[i..].chars().next().unwrap().len_utf8();
        }
    }
    out.push(s[start..].trim().into());
    out
}
/// The parts of a name as the database writes them, braces included.
#[derive(Debug, Default)]
struct Name {
    family: String,
    given: String,
    prefix: String,
    suffix: String,
    /// Parts that only the data model of a style may know, such as cjk.
    own: BTreeMap<String, String>,
    /// The initials the database gives for a part.
    initials: BTreeMap<String, String>,
    useprefix: Option<bool>,
    /// The templates this name asks for, by the option that names them.
    templates: BTreeMap<&'static str, String>,
}
const NAME_TEMPLATES: [&str; 3] = ["uniquenametemplatename", "sortingnamekeytemplatename", "labelalphanametemplatename"];
fn extended_name(parts: &[String]) -> Option<Name> {
    let mut name = Name::default();
    let mut found = false;
    for part in parts {
        // Quotes may protect a part with a comma.
        let part = part.strip_prefix('"').and_then(|part| part.strip_suffix('"')).unwrap_or(part).trim();
        if part.is_empty() {
            continue;
        }
        let (key, value) = part.split_once('=')?;
        let key = key.trim().to_lowercase();
        let value = value.trim();
        let inner = group(value, 0, b'{', b'}').filter(|(_, end)| *end == value.len()).map(|(inner, _)| inner);
        let text = || inner.clone().unwrap_or_else(|| value.into());
        let (part, is_initials) = key.strip_suffix("-i").map_or((key.as_str(), false), |part| (part, true));
        found |= bibliography_control::NAME_PARTS.contains(&part);
        if is_initials {
            if !value.is_empty() {
                name.initials.insert(part.into(), value.into());
            }
            continue;
        }
        match part {
            "useprefix" => match value.to_ascii_lowercase().as_str() {
                "true" | "1" => name.useprefix = Some(true),
                "false" | "0" => name.useprefix = Some(false),
                _ => {}
            },
            "nametemplates" => name.templates.extend(NAME_TEMPLATES.map(|option| (option, text()))),
            _ => {
                if let Some(option) = NAME_TEMPLATES.into_iter().find(|option| *option == part) {
                    name.templates.insert(option, text());
                    continue;
                }
                // Braces make one word of a part, which has one initial.
                if let Some(inner) = inner.as_ref().filter(|inner| inner.contains(char::is_whitespace)) {
                    if let Some(letters) = initial_letters(&inner.replace(char::is_whitespace, "_")).first() {
                        name.initials.entry(part.into()).or_insert_with(|| format!("{{{}}}", letters.join("-")));
                    }
                }
                match part {
                    "family" => name.family = text(),
                    "given" => name.given = text(),
                    "prefix" => name.prefix = text(),
                    "suffix" => name.suffix = text(),
                    _ => drop(name.own.insert(part.into(), text())),
                }
            }
        }
    }
    found.then_some(name)
}
/// Cuts a name into its parts. BibTeX also ends a word at a tie or a hyphen and
/// finds a prefix by the first ASCII letter of a word; Biber looks at its first
/// character. In both the last word always belongs to the family name.
fn name(s: &str, bibtex: bool) -> Name {
    type Word = (String, Option<char>);
    let is_prefix = |(word, _): &Word| {
        if bibtex {
            bibtex_style::starts_lower(word)
        } else {
            word.chars().next().is_some_and(char::is_lowercase)
        }
    };
    let text = |words: &[Word]| {
        let mut text = String::new();
        for (word, separator) in words {
            if !text.is_empty() {
                text.push(separator.unwrap_or(' '));
            }
            text.push_str(word);
        }
        text
    };
    // Biber overlooks the comma of "J. B. Mason, and J. P. Habicht".
    let comma = split_top(if bibtex { s } else { s.trim_end_matches([',', ' ']) }, ",");
    if !bibtex {
        if let Some(parts) = extended_name(&comma) {
            return parts;
        }
    }
    let mut words = bibtex_style::name_tokens(&comma[0], if bibtex { "~-" } else { "" });
    let mut result = Name::default();
    if comma.len() > 1 {
        result.given = comma[comma.len() - 1].clone();
        if comma.len() > 2 {
            result.suffix = comma[1].clone();
        }
    } else if let Some(last) = words.len().checked_sub(1) {
        let start = words[..last].iter().position(is_prefix).unwrap_or_else(|| {
            // BibTeX keeps the words of a hyphenated family name together.
            let mut start = last;
            while start > 0 && words[start].1 == Some('-') {
                start -= 1;
            }
            start
        });
        let family = words.split_off(start);
        result.given = text(&words);
        words = family;
    }
    let before_last = &words[..words.len().saturating_sub(1)];
    let family = if bibtex {
        before_last
            .iter()
            .rposition(is_prefix)
            .map_or(0, |last| last + 1)
    } else {
        // btparse: only the first run of lower-case words is the prefix.
        before_last.iter().take_while(|word| is_prefix(word)).count()
    };
    result.prefix = text(&words[..family]);
    result.family = text(&words[family..]);
    result
}
fn names(s: &str) -> Vec<Name> {
    if s.is_empty() {
        Vec::new()
    } else {
        split_top(s, " and ").iter().map(|s| name(s, true)).collect()
    }
}
/// A name list as Biber reads it: a name "others" only says that names are missing.
struct NameList {
    names: Vec<Name>,
    others: bool,
}
fn name_list(s: &str) -> NameList {
    // Biber takes the "\ " of "J.\ K." for a space.
    let mut list = split_top(&s.replace("\\ ", " "), " and ");
    let total = list.len();
    list.retain(|name| !name.eq_ignore_ascii_case("others"));
    NameList {
        others: list.len() < total,
        names: list.iter().filter(|s| !s.is_empty()).map(|s| name(s, false)).collect(),
    }
}
fn names_text(s: &str) -> String {
    names(s)
        .iter()
        .map(|n| {
            [
                n.given.as_str(),
                n.prefix.as_str(),
                n.family.as_str(),
                n.suffix.as_str(),
            ]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" ")
        })
        .collect::<Vec<_>>()
        .join(", ")
}
fn author_or_editor(e: &Entry) -> &str {
    if field(e, "author").is_empty() {
        field(e, "editor")
    } else {
        field(e, "author")
    }
}
fn author_label(e: &Entry, bibtex: bool) -> String {
    let authors = author_or_editor(e);
    let ns = if bibtex { names(authors) } else { name_list(authors).names };
    match ns.len() {
        0 => field(e, "key").to_string(),
        1 => ns[0].family.clone(),
        2 => format!("{} and {}", ns[0].family, ns[1].family),
        _ => format!("{} et~al.", ns[0].family),
    }
}
fn extract_cite_keys(source: &str) -> Vec<String> {
    let mut occurrences = Vec::new();
    for command in [
        "cite",
        "citep",
        "citet",
        "citealp",
        "citealt",
        "citeauthor",
        "citeyear",
        "autocite",
        "parencite",
        "textcite",
        "footcite",
        "smartcite",
        "supercite",
        "fullcite",
        "nocite",
    ] {
        let needle = format!("\\{command}");
        let mut offset = 0;
        while let Some(position) = source[offset..].find(&needle) {
            let position = position + offset;
            let mut i = position + needle.len();
            offset = i;
            if source
                .as_bytes()
                .get(i)
                .map(|b| b.is_ascii_alphabetic())
                .unwrap_or(false)
            {
                continue;
            }
            if source.as_bytes().get(i) == Some(&b'*') {
                i += 1;
            }
            for _ in 0..2 {
                if let Some((_, end)) = group(source, i, b'[', b']') {
                    i = end;
                } else {
                    break;
                }
            }
            if let Some((keys, end)) = group(source, i, b'{', b'}') {
                occurrences.push((position, keys));
                offset = end;
            }
        }
    }
    occurrences.sort_by_key(|(p, _)| *p);
    let mut out = Vec::new();
    for (_, keys) in occurrences {
        for key in keys.split(',').map(str::trim).filter(|key| !key.is_empty()) {
            out.push(key.to_string());
        }
    }
    out
}

fn bibliography(
    main: &str,
    source: &str,
    load: &mut impl FnMut(&str) -> Option<String>,
    result: &mut Prepared,
    control: Option<(&bibliography_control::Xml, &bibliography_control::List)>,
) {
    let biblatex = package_used(source, "biblatex");
    let resources = if biblatex {
        command_args(source, "addbibresource")
    } else {
        command_args(source, "bibliography")
    };
    if resources.is_empty() {
        return;
    }
    let job = Path::new(main)
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy();
    let output = format!("{job}.bbl");
    if load(&output).is_some() {
        return;
    }
    if biblatex {
        warn_biber_conf(load, &mut result.warnings);
    }
    let style = command_args(source, "bibliographystyle")
        .first()
        .cloned()
        .unwrap_or_else(|| "plain".into());
    let style_program = if biblatex {
        None
    } else {
        load(&format!("{style}.bst"))
    };
    let style_macros = style_program
        .as_deref()
        .map(bibtex_style::macros)
        .unwrap_or_default();
    let empty = bibliography_control::Xml::default();
    let document = control.map_or(&empty, |(document, _)| document);
    let mut all = BTreeMap::new();
    let mut database_order = Vec::new();
    let mut database = String::new();
    let mut loaded_database = false;
    for resource in resources {
        for item in split_top(&resource, ",") {
            let path = if item.ends_with(".bib") {
                item
            } else {
                format!("{item}.bib")
            };
            // Biber reads the file beside the paper first, whatever BIBINPUTS says.
            // One `./` only: a database TeX wrote itself is not found under two.
            let beside = if biblatex {
                load(&format!("./{}", path.trim_start_matches("./")))
            } else {
                None
            };
            if let Some(source) = beside.or_else(|| load(&path)) {
                loaded_database = true;
                database.push_str(&bibliography_control::database(document, &path, source));
                database.push('\n');
            } else {
                result
                    .warnings
                    .push(format!("Bibliography resource '{path}' is unavailable"));
            }
        }
    }
    if !loaded_database {
        return;
    }
    if biblatex {
        // Biber cannot read other bytes than the encoding has; show them as
        // Latin letters. Normalize NFD input to NFC for biblatex only.
        database = database.chars().map(|c| raw_byte(c).map_or(c, char::from)).collect();
        if let Some(composed) = bibliography_control::compose(&database) {
            database = composed;
        }
    }
    let (parsed, warnings, undefined, preamble) = parse_bib_with_macros(&database, &style_macros, biblatex);
    result.warnings.extend(warnings);
    // BibTeX matches keys without regard to case, Biber exactly. Both keep
    // the first entry of a repeated key.
    let lookup = |key: &str| {
        if biblatex {
            key.to_string()
        } else {
            key.to_lowercase()
        }
    };
    for entry in parsed {
        if let std::collections::btree_map::Entry::Vacant(slot) = all.entry(lookup(&entry.key)) {
            database_order.push(entry.key.clone());
            slot.insert(entry);
        }
    }
    let model = bibliography_control::data_model(document);
    if let Some((document, list)) = control {
        for entry in all.values_mut() {
            for (name, value) in &mut entry.fields {
                if value.contains('\\') && !model.verbatim_fields.contains(name) {
                    *value = decode_accents(value);
                }
            }
        }
        bibliography_control::sourcemap(&mut all, document, &list.section, &mut result.warnings);
    }
    if biblatex {
        for entry in all.values_mut() {
            // Biber takes an empty field, also one a map emptied, as absent.
            entry.fields.retain(|name, value| !value.is_empty() && model.knows(name));
            // It knows a month by its first three letters: Sept., July--August.
            if let Some(month) = entry.fields.get_mut("month") {
                let start = month.get(..3).unwrap_or("").to_lowercase();
                let names = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
                if let Some(index) = names.iter().position(|name| *name == start) {
                    *month = (index + 1).to_string();
                }
            }
            split_dates(entry, &model.date_fields);
        }
    }
    let document_sets = bibliography_control::document_sets(document, control.map_or("", |(_, list)| &list.section));
    for (&key, &members) in &document_sets {
        let fields = BTreeMap::from([("entryset".into(), members.into())]);
        all.entry(key.into()).or_insert(Entry { kind: "set".into(), key: key.into(), fields });
    }
    let mut cited = Vec::new();
    let mut seen = BTreeSet::new();
    let raw_cite_keys = extract_cite_keys(source);
    // Biber resolves a citation of a key listed in an entry's ids field to
    // that entry and records the alias with \keyalias.
    let mut aliases = BTreeMap::new();
    if biblatex {
        for e in all.values() {
            for alias in field(e, "ids").split(',').map(str::trim) {
                if !alias.is_empty() && !all.contains_key(alias) {
                    aliases.entry(alias.to_string()).or_insert_with(|| e.key.clone());
                }
            }
        }
        // The other fields that name entries: by their own keys, and only
        // entries that exist.
        let keys = all.keys().cloned().collect::<BTreeSet<_>>();
        for entry in all.values_mut() {
            for name in ["crossref", "xref", "xdata", "related", "entryset"] {
                let Some(value) = entry.fields.get(name) else { continue };
                let named = comma_list(value)
                    .into_iter()
                    .map(|key| aliases.get(key).map_or(key, String::as_str))
                    .filter(|key| keys.contains(*key))
                    .collect::<Vec<_>>()
                    .join(",");
                if named.is_empty() {
                    entry.fields.remove(name);
                } else {
                    entry.fields.insert(name.into(), named);
                }
            }
        }
    }
    let mut cited_aliases = BTreeMap::new();
    let mut all_cited = false;
    // Where the star put the entries, for BibTeX, which spells their keys as a
    // later citation does.
    let mut by_star = BTreeMap::new();
    for key in raw_cite_keys {
        let key = key.as_str();
        if key == "*" {
            // The whole database is cited at the place of the star.
            all_cited = true;
            cited_aliases.clone_from(&aliases);
            for key in &database_order {
                if all.contains_key(&lookup(key)) && seen.insert(lookup(key)) {
                    by_star.insert(lookup(key), cited.len());
                    cited.push(key.clone());
                }
            }
            continue;
        }
        let key = match aliases.get(key) {
            Some(target) => {
                cited_aliases.insert(key.to_string(), target.clone());
                target.as_str()
            }
            None => key,
        };
        if seen.insert(lookup(key)) {
            cited.push(key.to_string());
        } else if let Some(place) = by_star.remove(&lookup(key)) {
            cited[place] = key.to_string();
        }
    }
    if all_cited && control.is_some() {
        // Biber then starts to sort from the order of the database.
        let position = database_order.iter().enumerate().map(|(i, key)| (key, i)).collect::<BTreeMap<_, _>>();
        cited.sort_by_key(|key| position.get(key).copied().unwrap_or(usize::MAX));
    }
    if biblatex {
        clone_related(&mut all, &mut cited, &mut seen, &document_sets);
        for member in join_sets(&mut all, &cited) {
            if seen.insert(member.clone()) {
                cited.push(member);
            }
        }
        let mut parents = Vec::new();
        for (field_name, option) in [("crossref", "mincrossrefs"), ("xref", "minxrefs")] {
            let mut counts = BTreeMap::<&str, usize>::new();
            for parent in cited.iter().filter_map(|key| all.get(key)?.fields.get(field_name)) {
                *counts.entry(parent).or_default() += 1;
            }
            let minimum = match control {
                Some((document, _)) => bibliography_control::minimum_references(document, option),
                None => option_value(source, option).and_then(|value| value.parse().ok()),
            }
            .unwrap_or(2);
            parents.extend(counts.into_iter().filter(|(_, count)| *count >= minimum).map(|(key, _)| (key.to_string(), field_name)));
        }
        parents.retain(|(parent, _)| seen.insert(parent.clone()));
        cited.extend(parents.iter().map(|(parent, _)| parent.clone()));
        inherit_biblatex_fields(&mut all, &cited, control.map(|(document, _)| document), &model, &mut result.warnings);
        for (parent, field_name) in parents {
            if let Some(entry) = all.get_mut(&parent) {
                entry.fields.insert(format!("{field_name}source"), "true".into());
            }
        }
    } else {
        inherit_parent_fields(&mut all);
        let mut referenced = BTreeMap::<String, (String, usize)>::new();
        for key in &cited {
            if let Some(entry) = all.get(&lookup(key)) {
                let parent = field(entry, "crossref");
                if !parent.is_empty() {
                    // A parent BibTeX adds itself is named by its database key.
                    let spelling = all.get(&lookup(parent)).map_or(parent, |p| p.key.as_str());
                    referenced
                        .entry(lookup(parent))
                        .or_insert_with(|| (spelling.to_string(), 0))
                        .1 += 1;
                }
            }
        }
        for (parent_key, (parent, count)) in referenced {
            if count >= 2 && seen.insert(parent_key.clone()) && all.contains_key(&parent_key) {
                cited.push(parent);
            }
        }
        for key in &cited {
            if let Some(entry) = all.get_mut(&lookup(key)) {
                let parent = field(entry, "crossref").to_string();
                if !parent.is_empty() && !seen.contains(&lookup(&parent)) {
                    entry.fields.remove("crossref");
                }
            }
        }
    }
    let (cited_keys, nocited_keys) = bibliography_control::cited_keys(document, control.map_or("", |(_, list)| &list.section));
    let mut entries = Vec::new();
    let spelling = cited
        .iter()
        .map(|key| (lookup(key), key.clone()))
        .collect::<BTreeMap<_, _>>();
    for key in cited {
        if let Some(e) = all.get(&lookup(&key)) {
            // cite$ gives the key as the document wrote it, so \bibitem
            // matches the \cite even when the database spells it otherwise;
            // a crossref names its parent the same way.
            let mut e = e.clone();
            e.key = key;
            if let Some(parent) = e.fields.get_mut("crossref") {
                if let Some(spelled) = spelling.get(&lookup(parent)) {
                    *parent = spelled.clone();
                }
            }
            if biblatex {
                // biblatex reads these two only when the list has the entry they name.
                e.fields.retain(|name, parent| !["crossref", "xref"].contains(&name.as_str()) || seen.contains(parent));
                if !cited_keys.contains(e.key.as_str()) && ["*", &e.key].iter().any(|key| nocited_keys.contains(key)) {
                    e.fields.insert("nocite".into(), "true".into());
                }
            }
            entries.push(e);
        } else {
            result
                .warnings
                .push(format!("Citation '{key}' has no bibliography entry"));
        }
    }
    // Biber names every undefined string of a database, BibTeX those it reads:
    // of the listed entries, and outside entries.
    for (key, name) in undefined {
        let warning = format!("Undefined BibTeX string '{name}'");
        if (biblatex || key.is_empty() || entries.iter().any(|entry| lookup(&entry.key) == lookup(&key)))
            && !result.warnings.contains(&warning)
        {
            result.warnings.push(warning);
        }
    }
    let mut labels = if biblatex {
        bibliography_control::labels(&entries, document, control.map(|(_, list)| list), &mut result.warnings)
    } else {
        BTreeMap::new()
    };
    if let Some((_, list)) = control {
        if list.kind == "list" && !list.filters.is_empty() {
            entries.retain(|entry| {
                list.filters.iter().all(|(kind, value)| match kind.as_str() {
                    "field" => !field(entry, &value.to_lowercase()).is_empty(),
                    "notfield" => field(entry, &value.to_lowercase()).is_empty(),
                    "type" => entry.kind == *value,
                    "nottype" => entry.kind != *value,
                    "keyword" => field(entry, "keywords")
                        .split(',')
                        .any(|k| k.trim() == value),
                    "notkeyword" => !field(entry, "keywords")
                        .split(',')
                        .any(|k| k.trim() == value),
                    _ => true,
                })
            });
        } else if list.shorthands() {
            entries.retain(|entry| !field(entry, "shorthand").is_empty());
        }
    }
    let plain_sorting = |value: &String| {
        !value.is_empty()
            && value
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    };
    let sorting = option_value(source, "sorting")
        .filter(|value| control.is_some() || plain_sorting(value))
        .unwrap_or_else(|| {
            if biblatex {
                let style = option_value(source, "bibstyle")
                    .or_else(|| option_value(source, "style"))
                    .unwrap_or_else(|| "numeric".into());
                let mut next = vec![style.clone()];
                let mut seen = BTreeSet::new();
                while let Some(style) = next.pop() {
                    if !seen.insert(style.clone()) || seen.len() > 16 {
                        continue;
                    }
                    if let Some(template) = load(&format!("{style}.bbx")) {
                        if let Some(sorting) =
                            option_value(&template, "sorting").filter(plain_sorting)
                        {
                            return sorting;
                        }
                        next.extend(command_args(&template, "RequireBibliographyStyle"));
                    }
                }
                if style.starts_with("authoryear") {
                    "nyt".into()
                } else if style.starts_with("alphabetic") {
                    "anyt".into()
                } else {
                    "nty".into()
                }
            } else {
                "plain".into()
            }
        });

    let controlled_sort = if let Some((document, list)) = control {
        bibliography_control::sort(&mut entries, list, document, &mut labels, &mut result.warnings)
    } else {
        false
    };
    if biblatex
        && !controlled_sort
        && !["nty", "nyt", "nyvt", "ynt", "ydnt", "none", "debug", "anyt"]
            .contains(&sorting.as_str())
    {
        result.warnings.push(format!("Custom bibliography sorting '{sorting}' uses the embedded canonical ordering; custom Biber sorting templates are not yet supported"));
    }
    let unsorted = if biblatex {
        sorting == "none"
    } else {
        style.starts_with("unsrt")
    };
    if biblatex && !unsorted && !controlled_sort {
        entries.sort_by_key(|e| {
            let n = format!("{} {}", author_label(e, false), field(e, "title")).to_lowercase();
            if sorting.starts_with('y') {
                format!("{} {n}", field(e, "year"))
            } else if sorting == "nyt" || sorting == "nyvt" {
                format!(
                    "{} {} {}",
                    author_label(e, false),
                    field(e, "year"),
                    field(e, "title")
                )
                .to_lowercase()
            } else {
                n
            }
        });
        if sorting == "ydnt" {
            entries.reverse();
        }
    }
    let bbl = if biblatex {
        let label_prefix = control
            .map(|(_, list)| list.label_prefix.as_str())
            .unwrap_or("");
        let bbl = biblatex_bbl(
            &entries,
            &cited_aliases,
            &sorting,
            label_prefix,
            load,
            document,
            &model,
            &labels,
        );
        if preamble.is_empty() {
            bbl
        } else {
            bbl.replacen(
                "\\refsection{",
                &format!("\\preamble{{%\n{preamble}%\n}}\n\\refsection{{"),
                1,
            )
        }
    } else {
        match style_program
            .as_deref()
            .map(|program| bibtex_style::render_with_preamble(program, &entries, &preamble))
        {
            Some(Ok((output, warnings))) => {
                result.warnings.extend(warnings);
                output
            }
            error => {
                result.warnings.push(match error {Some(Err(error))=>format!("Embedded BibTeX style '{style}' failed: {error}; canonical formatting is shown"),_=>format!("Bibliography style '{style}.bst' is unavailable; canonical formatting is shown")});
                bibtex_bbl(
                    &entries,
                    &style,
                    source.contains("{natbib}") || style.ends_with("nat"),
                )
            }
        }
    };
    result.files.insert(output, bbl);
}
/// The items of a field that lists keys, keywords or options.
fn comma_list(value: &str) -> Vec<&str> {
    let mut items = value.split(',').map(str::trim).collect::<Vec<_>>();
    while items.last().is_some_and(|item| item.is_empty()) {
        items.pop();
    }
    items
}
/// The field an annotation such as author+an or title+an:note belongs to.
fn annotated_field(name: &str) -> Option<&str> {
    let (field, rest) = name.split_once("+an")?;
    (rest.is_empty() || rest.starts_with(':')).then_some(field)
}
/// The options of entries that only lend their data to another one.
const DATA_ONLY: &str = "skipbib,skiplab,skipbiblist,uniquename=false,uniquelist=false";
/// Biber prints a related entry from a copy under a key of its own, which the
/// list itself leaves out unless `relatedoptions` says otherwise. Adds the copies
/// of what the cited entries and the members of cited sets name, and of what those
/// name in turn, to the database and to the cited keys. An entry that is copied
/// after its own related entries were gets copies of these copies, as in Biber.
fn clone_related(all: &mut BTreeMap<String, Entry>, cited: &mut Vec<String>, seen: &mut BTreeSet<String>, document_sets: &BTreeMap<&str, &str>) {
    struct Open {
        key: String,
        related: std::vec::IntoIter<String>,
        options: Option<String>,
        copies: Vec<String>,
    }
    let open = |all: &BTreeMap<String, Entry>, key: &String| {
        let fields = &all.get(key)?.fields;
        let related = comma_list(fields.get("related")?).into_iter().map(String::from).collect::<Vec<_>>();
        Some(Open { key: key.clone(), related: related.into_iter(), options: fields.get("relatedoptions").cloned(), copies: Vec::new() })
    };
    let members = |own: bool| {
        let sets = cited.iter().filter(move |key| document_sets.contains_key(key.as_str()) == own).filter_map(|key| all.get(key));
        sets.filter(|entry| entry.kind == "set").flat_map(|set| comma_list(field(set, "entryset"))).map(String::from)
    };
    // Biber takes the members of the document's own sets first, and again among
    // all the cited entries, to which they belong.
    let (own, other) = (members(true).collect::<Vec<_>>(), members(false).collect::<Vec<_>>());
    cited.extend(own.iter().filter(|key| seen.insert(key.to_string())).cloned());
    let mut copied = BTreeSet::new();
    // shortcut: a long chain of related entries needs the square of its length in
    // copies of copies. When their text fills this, an entry names the first copy.
    let mut room = 2 << 20;
    for stage in 0..3 {
        let starts = [&own, &*cited, &other][stage].clone();
        for key in &starts {
            let mut stack = open(all, key).into_iter().collect::<Vec<_>>();
            while let Some(entry) = stack.last_mut() {
                let Some(source) = entry.related.next() else {
                    let entry = stack.pop().expect("the loop just read it");
                    all.get_mut(&entry.key).expect("the entry was opened").fields.insert("related".into(), entry.copies.join(","));
                    cited.extend(entry.copies.into_iter().filter(|copy| seen.insert(copy.clone())));
                    continue;
                };
                let copy = md5(&source);
                if copied.contains(&source) {
                    entry.copies.push(copy);
                    continue;
                }
                let mut clone = all[&source].clone();
                if clone.fields.contains_key("clonesourcekey") {
                    let size = 256 + clone.fields.values().map(String::len).sum::<usize>();
                    if size > room {
                        entry.copies.push(source);
                        continue;
                    }
                    room -= size;
                }
                // The options that come last win.
                let options = match &entry.options {
                    Some(options) if seen.contains(&source) => format!("{options},skipbib,skipbiblist"),
                    Some(options) => options.clone(),
                    None => format!("{DATA_ONLY},{}", field(&clone, "options")),
                };
                clone.fields.insert("options".into(), options);
                clone.fields.insert("clonesourcekey".into(), source.clone());
                clone.key.clone_from(&copy);
                // Biber's copy no longer says that a date is open.
                clone.fields.retain(|name, _| !name.ends_with("dateunknown"));
                entry.copies.push(copy.clone());
                all.insert(copy.clone(), clone);
                copied.insert(source);
                stack.extend(open(all, &copy));
            }
        }
    }
}
/// Lets each cited set get its label and place from its first member, and marks
/// the members, which the list shows within the set. Returns their keys.
fn join_sets(all: &mut BTreeMap<String, Entry>, cited: &[String]) -> Vec<String> {
    let mut joined = Vec::new();
    for key in cited {
        let Some(set) = all.get(key).filter(|entry| entry.kind == "set") else { continue };
        let members = comma_list(field(set, "entryset")).into_iter().map(String::from).collect::<Vec<_>>();
        let Some(mut fields) = members.first().map(|first| all[first].fields.clone()) else { continue };
        fields.retain(|name, _| !["annotation", "crossref", "options"].contains(&name.as_str()) && annotated_field(name).is_none());
        for member in &members {
            let member = all.get_mut(member).expect("the database has every member");
            member.fields.insert("entryset".into(), key.clone());
            if !field(member, "options").ends_with(DATA_ONLY) {
                let options = format!("{},{DATA_ONLY}", field(member, "options"));
                member.fields.insert("options".into(), options);
            }
        }
        let set = all.get_mut(key).expect("the set was just read");
        fields.append(&mut set.fields);
        set.fields = fields;
        joined.extend(members);
    }
    joined
}
/// What a date such as 1997? or 2001/2003 says beside its numbers. `datesplit`
/// only marks a date field, which year and month fields are not.
const DATE_MARKS: [&str; 10] = [
    "datesplit", "dateunspecified", "dateuncertain", "enddateuncertain", "datecirca", "enddatecirca",
    "dateera", "enddateera", "yeardivision", "endyeardivision",
];
/// The date that a field such as urlendmonth is a number of, without "date".
fn date_of(field: &str) -> Option<&str> {
    let prefix = ["year", "month", "day", "hour", "minute", "second", "timezone"].iter().find_map(|part| field.strip_suffix(part))?;
    Some(prefix.strip_suffix("end").unwrap_or(prefix))
}
/// The fields biblatex entries get from the xdata entries they name and then,
/// through any number of levels, from their crossref parents.
fn inherit_biblatex_fields(
    all: &mut BTreeMap<String, Entry>,
    cited: &[String],
    document: Option<&bibliography_control::Xml>,
    model: &bibliography_control::DataModel,
    warnings: &mut Vec<String>,
) {
    let marks = model.date_fields.iter().flat_map(|date| DATE_MARKS.map(|mark| format!("{}{mark}", date.strip_suffix("date").unwrap_or(date)))).collect::<BTreeSet<_>>();
    let mut done = BTreeSet::new();
    let mut xdata = Xdata { model, marks: &marks, resolved: BTreeSet::new(), room: 2 << 20, warnings };
    let mut chains = Vec::new();
    for key in cited {
        let mut chain = Vec::new();
        let mut next = Some(key.clone());
        while let Some(key) = next.filter(|key| done.insert(key.clone())) {
            xdata.insert(all, &key, 0);
            next = all.get(&key).and_then(|entry| entry.fields.get("crossref")).cloned();
            chain.push(key);
        }
        chains.push(chain);
    }
    // No xdata entry gives away what it inherits itself.
    for chain in chains {
        for key in chain.into_iter().rev() {
            let Some(parent) = all.get(&key).and_then(|entry| all.get(field(entry, "crossref"))).cloned() else { continue };
            let child = all.get_mut(&key).expect("the entry was just read");
            let own = child.fields.keys().filter_map(|name| date_of(name)).map(String::from).collect::<BTreeSet<_>>();
            let both_dated = [&parent, &*child].iter().all(|entry| entry.fields.contains_key("datesplit"));
            let (mut renamed, mut same) = (Vec::new(), Vec::new());
            for (name, value) in parent.fields {
                if annotated_field(&name).is_some() || name.ends_with("dateunknown") || name == "options" {
                    continue;
                }
                let targets = document
                    .and_then(|document| bibliography_control::inherited_fields(document, &parent.kind, &child.kind, &name))
                    .unwrap_or_else(|| {
                        biblatex_inherited_fields(&parent.kind, &child.kind, &name)
                            .into_iter()
                            .map(|field| bibliography_control::InheritTarget { field, override_target: false })
                            .collect()
                    });
                for target in targets.into_iter().filter(|target| marks.contains(&name) || model.knows(&target.field)) {
                    let list = if target.field == name { &mut same } else { &mut renamed };
                    list.push((name.clone(), value.clone(), target));
                }
            }
            // The title of the parent becomes the booktitle before its own booktitle does.
            for (name, value, target) in renamed.into_iter().chain(same) {
                if marks.contains(&name)
                    || target.override_target
                    || !child.fields.contains_key(&target.field) && !(both_dated && date_of(&name).is_some_and(|date| own.contains(date)))
                {
                    child.fields.insert(target.field, value);
                }
            }
        }
    }
}
/// Copies what xdata entries hold into the entries that name them.
struct Xdata<'a> {
    model: &'a bibliography_control::DataModel,
    marks: &'a BTreeSet<String>,
    resolved: BTreeSet<String>,
    /// shortcut: lists of lists grow without end, so single fields copy this much text in all.
    room: usize,
    warnings: &'a mut Vec<String>,
}
impl Xdata<'_> {
    fn insert(&mut self, all: &mut BTreeMap<String, Entry>, key: &str, depth: usize) {
        // shortcut: 50 levels of xdata entries within xdata entries are no document.
        if depth > 50 || !all.contains_key(key) || !self.resolved.insert(key.into()) {
            return;
        }
        self.insert_items(all, key, depth);
        let Some(sources) = all[key].fields.get("xdata").cloned() else { return };
        for source in comma_list(&sources) {
            if all.get(source).is_none_or(|entry| entry.kind != "xdata") {
                continue;
            }
            self.insert(all, source, depth + 1);
            let fields = all[source].fields.clone();
            let entry = all.get_mut(key).expect("the entry was just read");
            entry.fields.extend(fields.into_iter().filter(|(name, _)| {
                !["ids", "options", "xdata"].contains(&name.as_str()) && annotated_field(name).is_none() && !self.marks.contains(name) && !name.ends_with("dateunknown")
            }));
        }
    }
    /// The references to single fields of xdata entries, such as
    /// author = {xdata=key-author-2 and Bo Berg}.
    fn insert_items(&mut self, all: &mut BTreeMap<String, Entry>, key: &str, depth: usize) {
        let marker = |value: &String| value.as_bytes().windows(6).any(|text| text.eq_ignore_ascii_case(b"xdata="));
        let is_field = |name: &String| !self.model.comma_fields.contains(name) && annotated_field(name).is_none();
        let fields = all[key].fields.iter().filter(|(name, value)| is_field(name) && marker(value));
        for (name, value) in fields.map(|(name, value)| (name.clone(), value.clone())).collect::<Vec<_>>() {
            let names = self.model.all_name_fields.contains(&name);
            let list = names || self.model.list_fields.contains(&name);
            let items = |value: &str| if list { split_top(value, " and ") } else { vec![value.to_string()] };
            let mut found = Vec::new();
            for item in items(&value) {
                let bare = if list && !names { without_braces(item.clone()) } else { item.clone() };
                let Some(reference) = xdata_reference(&bare) else {
                    found.push(item);
                    continue;
                };
                let mut parts = reference.split('-');
                let (source, field, position) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""), parts.next());
                self.insert(all, source, depth + 1);
                let mut values = all
                    .get(source)
                    .filter(|entry| entry.kind == "xdata" && parts.next().is_none() && self.model.same_type(&name, field))
                    .and_then(|entry| entry.fields.get(field).filter(|value| value.len() <= self.room))
                    .map_or(Vec::new(), |value| items(value));
                values.retain(|value| xdata_reference(value).is_none() && !(names && value.eq_ignore_ascii_case("others")));
                if let Some(position) = position.filter(|_| list) {
                    values = position.parse().ok().and_then(|position: usize| values.into_iter().nth(position.checked_sub(1)?)).into_iter().collect();
                }
                if values.is_empty() {
                    self.warnings.push(format!("Bibliography field '{name}' of '{key}' names '{reference}', which no xdata entry has"));
                    // Biber prints the reference itself, but no such name.
                    values.extend(Some(item).filter(|_| !names));
                }
                self.room -= values.iter().map(String::len).sum::<usize>().min(self.room);
                found.extend(values);
            }
            let fields = &mut all.get_mut(key).expect("the entry was just read").fields;
            if found.is_empty() {
                fields.remove(&name);
            } else {
                fields.insert(name, found.join(" and "));
            }
        }
    }
}
/// What a value such as xdata=key-field names.
fn xdata_reference(value: &str) -> Option<&str> {
    let marker = value.get(..6)?;
    (marker.eq_ignore_ascii_case("xdata=") && value.len() > 6 && !value.contains(char::is_whitespace)).then_some(&value[6..])
}
/// Lets BibTeX entries inherit from their crossref parents. Chains are followed
/// up to eight levels; a round that inherits nothing ends it.
fn inherit_parent_fields(all: &mut BTreeMap<String, Entry>) {
    let parents = |e: &Entry| {
        ["xdata", "crossref"]
            .into_iter()
            .flat_map(|parent| field(e, parent).split(','))
            .map(|key| key.trim().to_lowercase())
            .filter(|key| !key.is_empty())
            .collect::<Vec<_>>()
    };
    if all.values().all(|e| parents(e).is_empty()) {
        return;
    }
    for _ in 0..8 {
        let previous = all.clone();
        let mut inherited = false;
        for e in all.values_mut() {
            for key in parents(e) {
                if let Some(p) = previous.get(&key) {
                    for (k, v) in &p.fields {
                        if k != "crossref" && k != "xdata" && !e.fields.contains_key(k) {
                            e.fields.insert(k.clone(), v.clone());
                            inherited = true;
                        }
                    }
                }
            }
        }
        if !inherited {
            break;
        }
    }
}
/// The fields a crossref child receives a parent field as, by the default
/// \DeclareDataInheritance rules of biblatex.def.
fn biblatex_inherited_fields(parent: &str, child: &str, field: &str) -> Vec<String> {
    let child = if child == "conference" { "inproceedings" } else { child };
    if [
        "ids",
        "crossref",
        "xref",
        "entryset",
        "entrysubtype",
        "execute",
        "label",
        "options",
        "presort",
        "related",
        "relatedoptions",
        "relatedstring",
        "relatedtype",
        "shorthand",
        "shorthandintro",
        "sortkey",
    ]
    .contains(&field)
    {
        return Vec::new();
    }
    let book_parts = ["inbook", "bookinbook", "suppbook"];
    if field == "author" && ["mvbook", "book"].contains(&parent) && book_parts.contains(&child) {
        return vec!["author".into(), "bookauthor".into()];
    }
    let collection_parts = ["incollection", "inreference", "suppcollection"];
    let title_prefix = match parent {
        "mvbook" if child == "book" || book_parts.contains(&child) => "main",
        "mvcollection" | "mvreference"
            if ["collection", "reference"].contains(&child) || collection_parts.contains(&child) =>
        {
            "main"
        }
        "mvproceedings" if ["proceedings", "inproceedings"].contains(&child) => "main",
        "book" if book_parts.contains(&child) => "book",
        "collection" | "reference" if collection_parts.contains(&child) => "book",
        "proceedings" if child == "inproceedings" => "book",
        "periodical" if ["article", "suppperiodical"].contains(&child) => "journal",
        _ => return vec![field.into()],
    };
    match field {
        "title" | "subtitle" | "titleaddon" => vec![format!("{title_prefix}{field}")],
        "shorttitle" | "sorttitle" | "indextitle" | "indexsorttitle" => Vec::new(),
        _ => vec![field.into()],
    }
}
fn option_value(s: &str, key: &str) -> Option<String> {
    for (position, _) in s.match_indices(key) {
        if position > 0 && s.as_bytes()[position - 1].is_ascii_alphanumeric() {
            continue;
        }
        let mut i = whitespace(s, position + key.len());
        if s.as_bytes().get(i) != Some(&b'=') {
            continue;
        }
        i = whitespace(s, i + 1);
        if let Some((value, _)) = group(s, i, b'{', b'}') {
            return Some(value);
        }
        return Some(
            s[i..]
                .split(|c: char| c == ',' || c == ']' || c == '}' || c.is_whitespace())
                .next()?
                .to_string(),
        );
    }
    None
}

fn bibtex_bbl(entries: &[Entry], style: &str, natbib: bool) -> String {
    let mut s = format!(
        "% Pitex in-process bibliography\n\\begin{{thebibliography}}{{{}}}\n",
        entries.len().max(1)
    );
    for (index, e) in entries.iter().enumerate() {
        let label = if natbib {
            format!("[{}({})]", author_label(e, true), field(e, "year"))
        } else if style == "alpha" {
            let letters = author_label(e, true)
                .chars()
                .filter(|c| c.is_alphabetic())
                .take(3)
                .collect::<String>();
            format!("[{letters}{}]", year_suffix(field(e, "year")))
        } else {
            String::new()
        };
        s.push_str(&format!("\\bibitem{label}{{{}}}\n", e.key));
        let author = names_text(author_or_editor(e));
        if !author.is_empty() {
            s.push_str(&format!("{author}.\n\\newblock "));
        }
        if !field(e, "title").is_empty() {
            s.push_str(&format!(
                "{}{}.\n\\newblock ",
                if e.kind == "book" { "\\emph{" } else { "" },
                if e.kind == "book" {
                    format!("{}}}", field(e, "title"))
                } else {
                    field(e, "title").to_string()
                }
            ));
        }
        let journal = field(e, "journal");
        let booktitle = field(e, "booktitle");
        if !journal.is_empty() {
            s.push_str(&format!("\\emph{{{journal}}}"));
        } else if !booktitle.is_empty() {
            s.push_str(&format!("In \\emph{{{booktitle}}}"));
        }
        for f in [
            "volume",
            "number",
            "pages",
            "publisher",
            "institution",
            "school",
            "address",
            "edition",
            "year",
            "note",
        ] {
            let v = field(e, f);
            if !v.is_empty() {
                s.push_str(&format!(", {v}"));
            }
        }
        s.push_str(".\n");
        let doi = field(e, "doi");
        let url = field(e, "url");
        if !doi.is_empty() {
            s.push_str(&format!(
                "\\newblock DOI: \\texttt{{{}}}.\n",
                tex_escape(doi)
            ));
        } else if !url.is_empty() {
            s.push_str(&format!("\\newblock \\texttt{{{}}}.\n", tex_escape(url)));
        }
        let _ = index;
    }
    s.push_str("\\end{thebibliography}\n");
    s
}
/// Biber's name hash: RFC 1321 MD5 of the UTF-8 NFC name parts concatenated without separators.
pub(super) fn md5(text: impl AsRef<[u8]>) -> String {
    const K: [u32; 64] = [
        0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613, 0xfd469501,
        0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193, 0xa679438e, 0x49b40821,
        0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d, 0x02441453, 0xd8a1e681, 0xe7d3fbc8,
        0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed, 0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a,
        0xfffa3942, 0x8771f681, 0x6d9d6122, 0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70,
        0x289b7ec6, 0xeaa127fa, 0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665,
        0xf4292244, 0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
        0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb, 0xeb86d391,
    ];
    const S: [[u32; 4]; 4] = [
        [7, 12, 17, 22],
        [5, 9, 14, 20],
        [4, 11, 16, 23],
        [6, 10, 15, 21],
    ];
    let mut data = text.as_ref().to_vec();
    let bits = (data.len() as u64) * 8;
    data.push(0x80);
    while data.len() % 64 != 56 {
        data.push(0);
    }
    data.extend(bits.to_le_bytes());
    let mut state = [0x67452301u32, 0xefcdab89, 0x98badcfe, 0x10325476];
    for block in data.chunks_exact(64) {
        let word = |i: usize| u32::from_le_bytes(block[i * 4..i * 4 + 4].try_into().unwrap());
        let [mut a, mut b, mut c, mut d] = state;
        for (i, &k) in K.iter().enumerate() {
            let (f, g) = match i / 16 {
                0 => ((b & c) | (!b & d), i),
                1 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                2 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | !d), (7 * i) % 16),
            };
            let sum = a.wrapping_add(f).wrapping_add(k).wrapping_add(word(g));
            a = d;
            d = c;
            c = b;
            b = b.wrapping_add(sum.rotate_left(S[i / 16][i % 4]));
        }
        for (s, v) in state.iter_mut().zip([a, b, c, d]) {
            *s = s.wrapping_add(v);
        }
    }
    state
        .iter()
        .flat_map(|v| v.to_le_bytes())
        .map(|b| format!("{b:02x}"))
        .collect()
}
fn stable_hash_bytes(bytes: &[u8]) -> String {
    let mut h = 0xcbf29ce484222325u64;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("{h:016x}")
}
fn stable_hash(s: &str) -> String {
    stable_hash_bytes(s.as_bytes())
}
/// The first letter of a name; {\'E}mile gives the special character {\'E}.
fn first_letter(name: &str) -> Option<String> {
    if !name.starts_with("{\\") {
        return name.chars().find(|c| c.is_alphabetic()).map(String::from);
    }
    let mut depth = 0;
    let end = name.find(|c| {
        depth += i32::from(c == '{') - i32::from(c == '}');
        depth == 0
    });
    Some(name[..end.map_or(name.len(), |end| end + 1)].to_string())
}
/// Biber leaves the two-letter article of a name such as al-Khalili and an ayn
/// out of initials and sorting; `letter` says which letters make an article.
fn without_article(text: &str, letter: fn(&u8) -> bool) -> String {
    let text = match text.as_bytes() {
        [first, second, b'-', next, ..] if letter(first) && letter(second) && !next.is_ascii_whitespace() => &text[3..],
        _ => text,
    };
    text.replace(['ʿ', '‘'], "")
}
/// The initials of a name part, one list for each word with an entry for each
/// piece of a hyphenated word. Braces hide spaces and hyphens.
fn initial_letters(part: &str) -> Vec<Vec<String>> {
    let mut words = Vec::<Vec<String>>::new();
    for (word, _) in bibtex_style::name_tokens(part, "~") {
        let letters = bibtex_style::name_tokens(&without_article(&word, u8::is_ascii_lowercase), "-")
            .iter()
            .filter_map(|(piece, _)| {
                let bare = piece.trim_start_matches('{');
                match bare.strip_prefix('\\') {
                    Some(command) => {
                        let name = command.find(|c: char| !c.is_ascii_alphabetic()).unwrap_or(command.len());
                        if name == 0 || accent_mark(&command[..name]).is_some() || tex_letter(&command[..name]).is_some() {
                            let bare = accented_letter(piece, 0).filter(|_| piece.starts_with('\\'));
                            bare.map(|(_, end)| format!("{{{}}}", &piece[..end])).or_else(|| first_letter(piece))
                        } else {
                            command[name..].chars().find(|c| c.is_alphanumeric()).map(String::from)
                        }
                    }
                    None => bare.chars().find(|c| *c != '}').map(String::from),
                }
            })
            .collect::<Vec<_>>();
        if !letters.is_empty() {
            words.push(letters);
        }
    }
    words
}
/// Explicit `*-i` override in extended name format: `{JL}` is one unit,
/// `{J-L}` is a hyphenated unit, and unbraced `JL` splits by character.
fn explicit_initial_letters(raw: &str) -> Vec<Vec<String>> {
    let mut words = Vec::new();
    let mut i = 0;
    while i < raw.len() {
        if raw.as_bytes()[i] == b'{' {
            if let Some((inner, end)) = group(raw, i, b'{', b'}') {
                words.push(inner.split('-').map(String::from).collect());
                i = end;
                continue;
            }
        }
        let ch = raw[i..].chars().next().unwrap();
        i += ch.len_utf8();
        if ch == '-' {
            words.push(vec![String::new(), String::new()]);
        } else {
            words.push(vec![ch.to_string()]);
        }
    }
    words
}
fn name_initial_letters(name: &Name, part_name: &str) -> Vec<Vec<String>> {
    match name.initials.get(part_name) {
        Some(raw) => explicit_initial_letters(raw),
        None => initial_letters(bibliography_control::part(name, part_name)),
    }
}
// Biber joins the initials of a hyphenated name with \bibinithyphendelim,
// which prints "M.-W.".
fn format_initials(words: &[Vec<String>]) -> String {
    words
        .iter()
        .map(|letters| format!("{}\\bibinitperiod", letters.join("\\bibinithyphendelim ")))
        .collect::<Vec<_>>()
        .join("\\bibinitdelim ")
}
#[cfg(test)]
fn initials(s: &str) -> String {
    format_initials(&initial_letters(s))
}
/// A name part with biblatex's delimiters between its words: \bibnamedelimi
/// after a period, \bibnamedelima before the last word and after a first word
/// of one or two characters, \bibnamedelimb elsewhere.
fn name_part(part: &str) -> String {
    let words = bibtex_style::name_tokens(part, "~");
    let mut text = String::new();
    for (index, (word, _)) in words.iter().enumerate() {
        if index > 0 {
            let before = words[index - 1].0.replace(['{', '}'], "");
            text.push_str(if before.ends_with('.') {
                "\\bibnamedelimi "
            } else if index + 1 == words.len() || (index == 1 && before.chars().count() < 3) {
                "\\bibnamedelima "
            } else {
                "\\bibnamedelimb "
            });
        }
        text.push_str(word);
    }
    text
}
const DATE_FIELDS: [&str; 4] = ["date", "urldate", "eventdate", "origdate"];
fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}
fn parse_two_digits(s: &str) -> Option<u32> {
    (s.len() == 2 && s.bytes().all(|b| b.is_ascii_digit()))
        .then(|| s.parse().ok())
        .flatten()
}
fn parse_edtf_side(raw: &str, allow_unspecified: bool) -> Option<Vec<(&'static str, String)>> {
    // ISO 8601-2 year divisions 21 through 41, in biblatex's spelling.
    const DIVISIONS: [&str; 21] = [
        "spring", "summer", "autumn", "winter",
        "springN", "summerN", "autumnN", "winterN",
        "springS", "summerS", "autumnS", "winterS",
        "Q1", "Q2", "Q3", "Q4", "QD1", "QD2", "QD3", "S1", "S2",
    ];
    // Biber expands unspecified digits only without a sign or a qualifier.
    let allow_unspecified =
        allow_unspecified && !raw.starts_with('-') && !raw.ends_with(['?', '~', '%']);
    let (body, uncertain, circa) = if let Some(rest) = raw.strip_suffix('?') {
        (rest, true, false)
    } else if let Some(rest) = raw.strip_suffix('~') {
        (rest, false, true)
    } else if let Some(rest) = raw.strip_suffix('%') {
        (rest, true, true)
    } else {
        (raw, false, false)
    };
    let (date, time) = body
        .split_once('T')
        .map_or((body, None), |(date, time)| (date, Some(time)));
    let mut out = Vec::new();
    if let Some(rest) = date.strip_prefix('Y') {
        if time.is_some() {
            return None;
        }
        let (bce, digits) = match rest.strip_prefix('-') {
            Some(digits) => (true, digits),
            None => (false, rest),
        };
        if digits.len() < 5 || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let year = digits.trim_start_matches('0');
        out.push(("year", if year.is_empty() { "0" } else { year }.into()));
        out.push(("dateera", if bce || year.is_empty() { "bce" } else { "ce" }.into()));
    } else {
        let (bce, rest) = match date.strip_prefix('-') {
            Some(rest) => (true, rest),
            None => (false, date),
        };
        let parts = rest.split('-').collect::<Vec<_>>();
        if parts.is_empty() || parts.len() > 3 {
            return None;
        }
        let year_str = parts[0];
        if year_str.len() != 4 {
            return None;
        }
        if !year_str.bytes().all(|b| b.is_ascii_digit()) {
            if !allow_unspecified || parts.len() != 1 || time.is_some() {
                return None;
            }
            let (start_y, end_y, unspec) = if let Some(prefix) = year_str.strip_suffix("XX") {
                if !prefix.bytes().all(|b| b.is_ascii_digit()) {
                    return None;
                }
                let base = prefix.parse::<i64>().ok()? * 100;
                (base, base + 99, "yearincentury")
            } else if let Some(prefix) = year_str.strip_suffix('X') {
                if !prefix.bytes().all(|b| b.is_ascii_digit()) {
                    return None;
                }
                let base = prefix.parse::<i64>().ok()? * 10;
                (base, base + 9, "yearindecade")
            } else {
                return None;
            };
            out.push(("year", start_y.to_string()));
            out.push(("dateera", if bce || start_y == 0 { "bce" } else { "ce" }.into()));
            out.push(("endyear", end_y.to_string()));
            out.push(("enddateera", if bce { "bce" } else { "ce" }.into()));
            out.push(("dateunspecified", unspec.into()));
        } else {
            let year_abs = year_str.parse::<i64>().ok()?;
            let signed_year = if bce { -year_abs } else { year_abs };
            let year = year_str.trim_start_matches('0');
            let year_out = if year.is_empty() { "0" } else { year };
            let era = if bce || year.is_empty() { "bce" } else { "ce" };
            out.push(("year", year_out.into()));
            out.push(("dateera", era.into()));
            let mut has_day = false;
            if let Some(&month_str) = parts.get(1) {
                if month_str == "XX" {
                    if !allow_unspecified || time.is_some() {
                        return None;
                    }
                    if let Some(&day_str) = parts.get(2) {
                        if day_str != "XX" {
                            return None;
                        }
                        out.push(("month", "1".into()));
                        out.push(("day", "1".into()));
                        out.push(("endyear", year_out.into()));
                        out.push(("endmonth", "12".into()));
                        out.push(("endday", "31".into()));
                        out.push(("enddateera", era.into()));
                        out.push(("dateunspecified", "dayinyear".into()));
                    } else {
                        out.push(("month", "1".into()));
                        out.push(("endyear", year_out.into()));
                        out.push(("endmonth", "12".into()));
                        out.push(("enddateera", era.into()));
                        out.push(("dateunspecified", "monthinyear".into()));
                    }
                } else {
                    let code = parse_two_digits(month_str)?;
                    if (21..=41).contains(&code) {
                        if parts.len() > 2 || time.is_some() {
                            return None;
                        }
                        out.push(("yeardivision", DIVISIONS[(code - 21) as usize].into()));
                    } else if (1..=12).contains(&code) {
                        out.push(("month", code.to_string()));
                        if let Some(&day_str) = parts.get(2) {
                            if day_str == "XX" {
                                if !allow_unspecified || time.is_some() {
                                    return None;
                                }
                                out.push(("day", "1".into()));
                                out.push(("endyear", year_out.into()));
                                out.push(("endmonth", code.to_string()));
                                out.push(("endday", days_in_month(signed_year, code).to_string()));
                                out.push(("enddateera", era.into()));
                                out.push(("dateunspecified", "dayinmonth".into()));
                            } else {
                                let day = parse_two_digits(day_str)?;
                                if day == 0 || day > days_in_month(signed_year, code) {
                                    return None;
                                }
                                out.push(("day", day.to_string()));
                                has_day = true;
                            }
                        }
                    } else {
                        return None;
                    }
                }
            }
            if let Some(time) = time {
                if !has_day {
                    return None;
                }
                let (clock, zone) = time.split_at(time.find(['Z', '+', '-']).unwrap_or(time.len()));
                let clock_parts = clock.split(':').collect::<Vec<_>>();
                if clock_parts.len() != 3 {
                    return None;
                }
                let hour = parse_two_digits(clock_parts[0])?;
                let minute = parse_two_digits(clock_parts[1])?;
                let second = parse_two_digits(clock_parts[2])?;
                if hour > 23 || minute > 59 || second > 59 {
                    return None;
                }
                out.push(("hour", hour.to_string()));
                out.push(("minute", minute.to_string()));
                out.push(("second", second.to_string()));
                match zone {
                    "" => {}
                    "Z" | "+00:00" | "-00:00" => out.push(("timezone", "Z".into())),
                    _ => {
                        let sign = zone.as_bytes().first().copied()?;
                        if sign != b'+' && sign != b'-' {
                            return None;
                        }
                        let (zh, zm) = zone[1..].split_once(':')?;
                        if parse_two_digits(zh)? > 23 || parse_two_digits(zm)? > 59 {
                            return None;
                        }
                        out.push(("timezone", zone.replace(':', "\\bibtzminsep ")));
                    }
                }
            }
        }
    }
    if uncertain {
        out.push(("dateuncertain", "true".into()));
    }
    if circa {
        out.push(("datecirca", "true".into()));
    }
    Some(out)
}
fn parse_date_field(prefix: &str, value: &str) -> Option<Vec<(String, String)>> {
    let mut fields = Vec::new();
    let push_side = |fields: &mut Vec<(String, String)>, side: &str, parts: Vec<(&str, String)>| {
        for (part, val) in parts {
            fields.push((format!("{prefix}{side}{part}"), val));
        }
    };
    let Some((start, end)) = value.split_once('/') else {
        push_side(&mut fields, "", parse_edtf_side(value, true)?);
        return Some(fields);
    };
    if end.contains('/') || (start.is_empty() && end.is_empty()) {
        return None;
    }
    // Biber expands the unspecified digits of a first side and ignores the second.
    if let Some(parts) = parse_edtf_side(start, true)
        .filter(|parts| parts.iter().any(|(name, _)| *name == "dateunspecified"))
    {
        push_side(&mut fields, "", parts);
        return Some(fields);
    }
    let start_empty_or_open = start.is_empty() || start == "..";
    if start.is_empty() {
        fields.push((format!("{prefix}year"), String::new()));
        fields.push((format!("{prefix}dateunknown"), "true".into()));
    } else if start == ".." {
        fields.push((format!("{prefix}year"), String::new()));
    } else {
        push_side(&mut fields, "", parse_edtf_side(start, false)?);
    }
    if end.is_empty() {
        fields.push((format!("{prefix}endyear"), String::new()));
        fields.push((format!("{prefix}enddateunknown"), "true".into()));
    } else if end == ".." {
        fields.push((format!("{prefix}endyear"), String::new()));
    } else if let Some(end_parts) = parse_edtf_side(end, false) {
        push_side(&mut fields, "end", end_parts);
    } else if start_empty_or_open {
        return None;
    }
    Some(fields)
}
/// Biber keeps a date as the integers of its parts, with an empty year for the
/// open/unknown side of a range, and prefers it to the year and month fields.
fn split_dates(e: &mut Entry, dates: &BTreeSet<String>) {
    for name in dates {
        let Some(value) = e.fields.remove(name).filter(|value| !value.is_empty()) else {
            continue;
        };
        let prefix = name.strip_suffix("date").unwrap_or(name);
        if let Some(parts) = parse_date_field(prefix, &value) {
            e.fields.extend(parts);
            e.fields.insert(format!("{prefix}datesplit"), "true".into());
        }
    }
}
/// The ranges of a page field as Biber cuts them: a start and, behind a dash, an
/// end, which is empty for an open range.
fn ranges(value: &str) -> Vec<(String, Option<String>)> {
    let dash = |c: char| matches!(c, '-' | '\u{2010}'..='\u{2015}');
    // Braces hide a dash in front of the one that makes the range.
    let first = |text: &str| {
        let end = match text.strip_prefix('{').and_then(|inner| inner.find('}')) {
            Some(end) => end + 2,
            None => text.find(|c| dash(c) || c == ' ').unwrap_or(text.len()),
        };
        let rest = text[end..].trim_start();
        let after = rest.trim_start_matches(dash).trim_start();
        let whole = after.strip_prefix('{').and_then(|inner| inner.strip_suffix('}')).is_some_and(|inner| !inner.contains('}'));
        (end > 0 && rest.starts_with(dash) && (whole || !after.contains(dash))).then_some((end, text.len() - after.len()))
    };
    // Otherwise the last long dash counts, or else the last one: M-1--M-4.
    let last = |text: &str, length: usize| {
        let chars = text.char_indices().collect::<Vec<_>>();
        let at = (1..chars.len().saturating_sub(length)).rev().find(|&i| chars[i..i + length].iter().all(|(_, c)| dash(*c)))?;
        Some((chars[at].0, chars[at + length].0))
    };
    let bare = |side: &str| {
        let side = side.trim();
        let inner = side.strip_prefix('{').and_then(|side| side.strip_suffix('}'));
        inner.filter(|inner| !inner.is_empty() && !inner.contains('}')).unwrap_or(side).to_string()
    };
    let mut values = value.split([',', ';']).map(|value| value.trim().replace('~', " ")).collect::<Vec<_>>();
    while values.last().is_some_and(String::is_empty) {
        values.pop();
    }
    values
        .iter()
        .map(|value| match first(value).or_else(|| last(value, 2)).or_else(|| last(value, 1)) {
            Some((start, end)) => (bare(&value[..start]), Some(bare(&value[end..]))),
            None => (bare(value), None),
        })
        .collect()
}
/// A page field as Biber writes it: each range in the list with \bibrangedash.
fn page_ranges(value: &str) -> String {
    let range = |(start, end): (String, Option<String>)| match end {
        Some(end) if end.is_empty() => format!("{start}\\bibrangedash"),
        Some(end) => format!("{start}\\bibrangedash {end}"),
        None => start,
    };
    ranges(value).into_iter().map(range).collect::<Vec<_>>().join("\\bibrangessep ")
}
/// The value of a Roman number.
fn roman(text: &str) -> Option<i64> {
    const NUMERALS: [(&str, i64); 13] = [
        ("m", 1000), ("cm", 900), ("d", 500), ("cd", 400), ("c", 100), ("xc", 90), ("l", 50), ("xl", 40), ("x", 10), ("ix", 9),
        ("v", 5), ("iv", 4), ("i", 1),
    ];
    let text = Some(text.to_ascii_lowercase()).filter(|text| (1..16).contains(&text.len()))?;
    let mut rest = text.as_str();
    let mut value = 0;
    for (numeral, worth) in NUMERALS {
        while let Some(after) = rest.strip_prefix(numeral) {
            (value, rest) = (value + worth, after);
        }
    }
    // Only the regular way to write the value counts.
    let mut left = value;
    let regular = NUMERALS.iter().map(|(numeral, worth)| {
        let count = left / worth;
        left %= worth;
        numeral.repeat(count as usize)
    });
    (regular.collect::<String>() == text).then_some(value)
}
fn alpha_label(e: &Entry) -> String {
    let ns = name_list(author_or_editor(e)).names;
    let prefix_initials = |n: &Name| {
        if n.useprefix == Some(true) {
            n.prefix
                .split([' ', '-'])
                .filter_map(|w| w.chars().find(|c| c.is_alphabetic()))
                .collect::<String>()
        } else {
            String::new()
        }
    };
    // Past three names biblatex keeps only the first (maxalphanames=3,
    // minalphanames=1) and marks the cut with "+".
    let family = if ns.len() == 1 || ns.len() > 3 {
        let mut family = format!(
            "{}{}",
            prefix_initials(&ns[0]),
            ns[0]
                .family
                .chars()
                .filter(|c| c.is_alphabetic())
                .take(3)
                .collect::<String>()
        );
        if ns.len() > 3 {
            family.push('+');
        }
        family
    } else if !ns.is_empty() {
        ns.iter()
            .map(|n| {
                format!(
                    "{}{}",
                    prefix_initials(n),
                    n.family
                        .chars()
                        .find(|c| c.is_alphabetic())
                        .map(String::from)
                        .unwrap_or_default()
                )
            })
            .collect::<String>()
    } else {
        field(e, "title")
            .chars()
            .filter(|c| c.is_alphabetic())
            .take(3)
            .collect()
    };
    format!("{family}{}", year_suffix(field(e, "year")))
}
/// The last two characters of a year, as alpha labels show it.
fn year_suffix(year: &str) -> &str {
    let start = year.char_indices().rev().nth(1).map_or(0, |(i, _)| i);
    &year[start..]
}
/// How many pages a range field names, or -1 when it does not say.
fn range_length(value: &str) -> i64 {
    let number = |text: &str| roman(text).or_else(|| text.parse::<i64>().ok().filter(|_| text.bytes().all(|b| b.is_ascii_digit())));
    let length = |(start, end): (String, Option<String>)| {
        let Some(end) = end else {
            let digits = "0123456789ivxlcdmIVXLCDM";
            return (!start.is_empty() && start.chars().all(|c| digits.contains(c))).then_some(1);
        };
        let first = number(&start)?;
        let mut last = number(&end)?;
        if last < first {
            // 135--38 leaves out the digits that stay.
            let (first, last_digits) = (first.to_string(), last.to_string());
            let kept = first.len().saturating_sub(last_digits.len());
            let digits = last_digits.bytes().zip(first[kept..].bytes()).map(|(last, first)| if last == b'0' { first } else { last });
            last = String::from_utf8(first[..kept].bytes().chain(digits).collect()).ok()?.parse().ok()?;
        }
        Some(last.saturating_sub(first).saturating_add(1))
    };
    ranges(value).into_iter().map(length).try_fold(0i64, |total, length| Some(total.saturating_add(length?))).unwrap_or(-1)
}
/// Text without the braces around all of it.
fn without_braces(text: String) -> String {
    match group(&text, 0, b'{', b'}') {
        Some((inner, end)) if end == text.len() && !inner.is_empty() => inner,
        _ => text,
    }
}
/// The annotations in the field `key`, such as author+an, of `field`: values for
/// the whole field, for one of its items, or for a part of a name.
fn annotations(field: &str, key: &str, value: &str) -> String {
    let name = key.split_once("+an:").map_or("default", |(_, name)| name);
    let mut found = BTreeMap::new();
    for annotation in value.split(';').map(str::trim) {
        let (place, value) = match annotation.split_once('=') {
            Some((place, value)) if !value.is_empty() => (place, value),
            _ => ("", ""),
        };
        let part = place.trim_start_matches(|c: char| c.is_ascii_digit());
        let item = &place[..place.len() - part.len()];
        let part = part.strip_prefix(':').unwrap_or(part);
        let scope = if !part.is_empty() {
            "part"
        } else if item.is_empty() {
            "field"
        } else {
            "item"
        };
        let quoted = value.trim().strip_prefix('"').and_then(|value| value.strip_suffix('"')).filter(|value| !value.is_empty());
        found.insert((scope, item, part), (u8::from(quoted.is_some()), quoted.unwrap_or(value)));
    }
    found
        .into_iter()
        .map(|((scope, item, part), (literal, value))| {
            format!("\\annotation{{{scope}}}{{{field}}}{{{name}}}{{{item}}}{{{part}}}{{{literal}}}{{{value}}}\n")
        })
        .collect()
}
fn biblatex_bbl(
    entries: &[Entry],
    aliases: &BTreeMap<String, String>,
    sorting: &str,
    label_prefix: &str,
    load: &mut impl FnMut(&str) -> Option<String>,
    document: &bibliography_control::Xml,
    datamodel: &bibliography_control::DataModel,
    labels: &BTreeMap<String, bibliography_control::Label>,
) -> String {
    let package = load("biblatex.sty").unwrap_or_default();
    let version = package
        .split("\\def\\blx@bblversion{")
        .nth(1)
        .and_then(|s| s.split('}').next())
        .unwrap_or("3.2");
    let format = version
        .split_once('.')
        .and_then(|(major, minor)| Some((major.parse::<u32>().ok()?, minor.parse::<u32>().ok()?)))
        .unwrap_or((3, 2));
    // bbl format 3.3 (biblatex 3.21) adds a sixth refcontext part and a fourth \entry argument.
    let (context_tail, entry_tail) = if format >= (3, 3) { ("/global", "{}") } else { ("", "") };
    let mut s=format!("% $ biblatex auxiliary file $\n% $ biblatex bbl format version {version} $\n% Pitex in-process bibliography data\n\\refsection{{0}}\n\\datalist[entry]{{{sorting}/global//global/global{context_tail}}}\n");
    // Labels that look the same in several entries get numbers.
    let same = |label: &bibliography_control::Label| {
        let pair = |pair: &Option<(String, String)>| pair.as_ref().map(|(first, second)| format!("{first}\u{0}{second}"));
        [
            ("extraname", label.extraname.clone()),
            ("extradate", pair(&label.extradate)),
            ("extratitle", pair(&label.extratitle)),
            ("extratitleyear", pair(&label.extratitleyear)),
            ("extraalpha", label.alpha.clone()),
        ]
        .into_iter()
        .filter_map(|(field, text)| Some((field, text?)))
    };
    let mut same_labels = BTreeMap::<_, (usize, usize)>::new();
    for label in labels.values().flat_map(same) {
        same_labels.entry(label).or_default().0 += 1;
    }
    let position = entries.iter().enumerate().map(|(i, e)| (e.key.as_str(), i)).collect::<BTreeMap<_, _>>();
    for e in entries {
        let label = &labels[&e.key];
        let mut numbers = Vec::new();
        for key in same(label) {
            let field = key.0;
            if let Some((_, number)) = same_labels.get_mut(&key).filter(|(count, _)| *count > 1) {
                *number += 1;
                numbers.push((field, *number));
            }
        }
        // xdata entries count, but only lend their fields to others.
        if datamodel.hidden.contains(&e.kind) {
            continue;
        }
        s.push_str(&format!(
            "\\entry{{{}}}{{{}}}{{{}}}{entry_tail}\n",
            e.key,
            if e.kind == "conference" {
                "inproceedings"
            } else {
                &e.kind
            },
            bibliography_control::output_options(e, document)
        ));
        // A set shows nothing but its label; its members have the data.
        let set = e.kind == "set";
        let mut members = comma_list(field(e, "entryset"));
        // biblatex would follow a set in a set until TeX stops.
        members.retain(|member| !position.get(member).is_some_and(|i| set && entries[*i].kind == "set"));
        if set && bibliography_control::sorts_sets(document) {
            members.sort_by_key(|member| position.get(member));
        }
        if !members.is_empty() {
            s.push_str(&format!("\\{}{{{}}}\n", if set { "set" } else { "inset" }, members.join(",")));
        }
        let mut shown = e.clone();
        shown.fields.retain(|name, _| !set || ["label", "annotation", "keywords", "shorthand", "options"].contains(&name.as_str()));
        let e = &shown;
        let mut hashes = String::new();
        for role in &datamodel.name_fields {
            let role = role.as_str();
            let list = name_list(field(e, role));
            if list.names.is_empty() {
                continue;
            }
            let labels_entry = label.name.as_deref() == Some(role);
            let unique_list = label.unique_list.filter(|_| labels_entry);
            // Formats before 3.1 (biblatex 3.12) have other keys for un and ul.
            let keyed = labels_entry && format >= (3, 1);
            if list.others {
                s.push_str(&format!("\\true{{more{role}}}\n"));
                if labels_entry {
                    s.push_str("\\true{morelabelname}\n");
                }
            }
            s.push_str(&format!(
                "\\name{{{role}}}{{{}}}{{{}}}{{%\n",
                list.names.len(),
                unique_list.filter(|_| keyed).map_or(String::new(), |count| format!("ul={count}"))
            ));
            for (index, n) in list.names.iter().enumerate() {
                let options = |part: &str| if keyed { label.part_options(index, part) } else { String::new() };
                let parts = datamodel.name_parts
                    .iter()
                    .map(|part| (part, bibliography_control::part(n, part)))
                    .filter(|(_, text)| !text.is_empty())
                    .map(|(part, text)| {
                        format!(
                            "{part}={{{}}},\n{part}i={{{}}}{}",
                            name_part(text),
                            format_initials(&name_initial_letters(n, part)),
                            options(part)
                        )
                    })
                    .collect::<Vec<_>>();
                let useprefix = match n.useprefix {
                    Some(true) => "useprefix=true,",
                    Some(false) => "useprefix=false,",
                    None => "",
                };
                s.push_str(&format!(
                    "{{{{{}{useprefix}{}hash={}}}{{%\n{}}}}}%\n",
                    if keyed { label.name_options(index) } else { String::new() },
                    n.templates.iter().map(|(option, template)| format!("{option}={template},")).collect::<String>(),
                    bibliography_control::name_hash(n, &datamodel.name_parts),
                    parts.join(",\n")
                ));
            }
            s.push_str("}\n");
            // biblatex tells repeated authors by these hashes; "name" and "bib"
            // stand for the names it shows in citations and in the list.
            for (hash, kind) in [("namehash", "cite"), ("bibnamehash", "bib"), ("fullhash", "full")] {
                let value = bibliography_control::list_hash(&list, kind, unique_list, e, document);
                hashes.push_str(&format!("\\strng{{{role}{hash}}}{{{value}}}\n"));
                let source = if kind == "full" { &label.full_name } else { &label.name };
                if source.as_deref() == Some(role) {
                    hashes.push_str(&format!("\\strng{{{hash}}}{{{value}}}\n"));
                }
            }
        }
        s.push_str(&hashes);
        for (source, value) in [
            ("labelnamesource", &label.name),
            ("labeltitlesource", &label.title),
            ("extradatescope", &label.extradate_scope),
            ("labeldatesource", &label.date),
            ("labelalpha", &label.alpha),
        ] {
            if let Some(value) = value.as_ref().filter(|_| !set || source == "labelalpha") {
                s.push_str(&format!("\\field{{{source}}}{{{value}}}\n"));
            }
        }
        for (field, number) in numbers.iter().filter(|(field, _)| !set || *field == "extraalpha") {
            s.push_str(&format!("\\field{{{field}}}{{{number}}}\n"));
        }
        for (name, holds) in [
            ("singletitle", label.single_title),
            ("uniquetitle", label.unique_title),
            ("uniquebaretitle", label.unique_bare_title),
            ("uniquework", label.unique_work),
            ("uniqueprimaryauthor", label.unique_primary_author),
        ] {
            if holds && !set {
                s.push_str(&format!("\\true{{{name}}}\n"));
            }
        }
        let sort_init = label.sort_init.clone().or_else(|| {
            let title = label.title.as_deref().map(|title| field(e, title).to_string());
            [author_label(e, false), title.unwrap_or_default()].iter().find_map(|text| {
                bibliography_control::label_text(text).chars().find(|c| c.is_alphanumeric()).map(String::from)
            })
        });
        if let Some(init) = sort_init {
            let init_hash = label
                .sort_init_hash
                .clone()
                .unwrap_or_else(|| bibliography_control::sort_init_hash(&init, document));
            s.push_str(&format!(
                "\\field{{sortinit}}{{{init}}}\n\\field{{sortinithash}}{{{init_hash}}}\n"
            ));
        }
        // An entry with a shorthand shows that alone.
        if !label_prefix.is_empty() && field(e, "labelprefix").is_empty() && (set || field(e, "shorthand").is_empty()) {
            s.push_str(&format!("\\field{{labelprefix}}{{{label_prefix}}}\n"));
        }
        for (key, value) in &e.fields {
            if set && ["shorthand", "nocite"].contains(&key.as_str()) {
                continue;
            }
            if let Some(field) = annotated_field(key) {
                s.push_str(&annotations(datamodel.output_name(field), key, value));
                continue;
            }
            if datamodel.all_name_fields.contains(key.as_str()) || datamodel.hidden.contains(key) || key.ends_with("datesplit") {
                continue;
            }
            if key.strip_suffix("dateera").is_some_and(|date| !e.fields.contains_key(&format!("{date}year"))) {
                continue;
            }
            let target = match key.as_str() {
                "journal" => "journaltitle",
                "address" => "location",
                "school" => "institution",
                _ => key,
            };
            if datamodel.list_fields.contains(target) {
                let mut items = split_top(value, " and ").into_iter().map(without_braces).collect::<Vec<_>>();
                if items
                    .last()
                    .is_some_and(|item| item.trim().eq_ignore_ascii_case("others"))
                {
                    items.pop();
                    s.push_str(&format!("\\true{{more{target}}}\n"));
                }
                if !items.is_empty() {
                    s.push_str(&format!("\\list{{{target}}}{{{}}}{{", items.len()));
                    for item in items {
                        s.push_str(&format!("{{{item}}}"));
                    }
                    s.push_str("}\n");
                }
            } else if datamodel.range_fields.contains(target) {
                s.push_str(&format!("\\field{{{target}}}{{{}}}\n", page_ranges(value)));
                s.push_str(&format!("\\range{{{target}}}{{{}}}\n", range_length(value)));
            } else if datamodel.verbatim_fields.contains(target) {
                let encoded = if target == "url" {
                    value
                        .bytes()
                        .map(|b| {
                            if b > b' ' && b < 127 && !b"<>\"{}|\\^`".contains(&b) {
                                char::from(b).to_string()
                            } else {
                                format!("%{b:02X}")
                            }
                        })
                        .collect()
                } else {
                    value.clone()
                };
                if target == "url" {
                    s.push_str(&format!("\\verb{{urlraw}}\n\\verb {value}\n\\endverb\n"));
                }
                s.push_str(&format!("\\verb{{{target}}}\n\\verb {encoded}\n\\endverb\n"));
            } else if ["dateuncertain", "datecirca", "dateunknown"].iter().any(|end| target.ends_with(end))
                || ["nocite", "crossrefsource", "xrefsource"].contains(&target)
            {
                if value == "true" {
                    s.push_str(&format!("\\true{{{target}}}\n"));
                }
            } else if ["crossref", "xref"].contains(&target) {
                s.push_str(&format!("\\strng{{{target}}}{{{value}}}\n"));
            } else if target == "keywords" {
                s.push_str(&format!("\\keyw{{{}}}\n", comma_list(value).join(",")));
            } else if datamodel.comma_fields.contains(target) {
                let name = datamodel.output_name(target);
                s.push_str(&format!("\\field{{{name}}}{{{}}}\n", comma_list(value).join(",")));
            } else {
                let name = datamodel.output_name(target);
                s.push_str(&format!("\\field{{{name}}}{{{value}}}\n"));
            }
        }
        s.push_str("\\endentry\n");
    }
    s.push_str("\\enddatalist\n");
    for (alias, key) in aliases {
        s.push_str(&format!("\\keyalias{{{alias}}}{{{key}}}\n"));
    }
    s.push_str("\\endrefsection\n\\endinput\n");
    s
}
fn tex_escape(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\textbackslash{}"),
            '{' => out.push_str("\\{"),
            '}' => out.push_str("\\}"),
            '#' | '$' | '%' | '&' | '_' => {
                out.push('\\');
                out.push(c);
            }
            '^' => out.push_str("\\textasciicircum{}"),
            '~' => out.push_str("\\textasciitilde{}"),
            _ => out.push(c),
        }
    }
    out
}

/// Document-wide minted settings collected across all source files.
#[derive(Default)]
struct MintedSettings {
    /// (inline_only, language, options); language None applies to every language.
    options: Vec<(bool, Option<String>, String)>,
    /// (environment, alias_name, language, options)
    aliases: Vec<(bool, String, String, String)>,
    /// Package options passed via \PassOptionsToPackage{...}{minted}.
    package_options: Vec<String>,
}
impl MintedSettings {
    fn of(&self, language: &str, inline: bool) -> String {
        let language = language.trim();
        let applies = |(inline_only, lang, _): &&(bool, Option<String>, String)| {
            (!inline_only || inline)
                && lang
                    .as_deref()
                    .map_or(true, |l| l.trim().eq_ignore_ascii_case(language))
        };
        let (general, special): (Vec<_>, Vec<_>) = self
            .options
            .iter()
            .filter(applies)
            .partition(|(_, lang, _)| lang.is_none());
        general
            .into_iter()
            .chain(special)
            .map(|(_, _, opts)| format!(",{opts}"))
            .collect()
    }
    fn collect(&mut self, s: &str) {
        let mut offset = 0;
        while let Some(p) = find_executable(s, offset, "\\PassOptionsToPackage", true) {
            let mut i = p + "\\PassOptionsToPackage".len();
            let Some((opts, end)) = group(s, i, b'{', b'}') else {
                offset = i;
                continue;
            };
            i = end;
            let Some((pkg, end)) = group(s, i, b'{', b'}') else {
                offset = i;
                continue;
            };
            offset = end;
            if pkg.trim() == "minted" {
                self.package_options.push(opts);
            }
        }
        for (command, inline_only) in [
            ("setminted", false),
            ("setmintedinline", true),
            ("usemintedstyle", false),
        ] {
            let needle = format!("\\{command}");
            let mut offset = 0;
            while let Some(p) = find_executable(s, offset, &needle, true) {
                offset = p + needle.len();
                let language = group(s, offset, b'[', b']').map(|(l, end)| {
                    offset = end;
                    l
                });
                if let Some((opts, end)) = group(s, offset, b'{', b'}') {
                    offset = end;
                    self.options.push((
                        inline_only,
                        language,
                        if command == "usemintedstyle" {
                            format!("style={opts}")
                        } else {
                            opts
                        },
                    ));
                }
            }
        }
        for (declaration, environment) in [("newminted", true), ("newmintinline", false)] {
            let needle = format!("\\{declaration}");
            let mut offset = 0;
            while let Some(p) = find_executable(s, offset, &needle, true) {
                offset = p + needle.len();
                let alias = group(s, offset, b'[', b']').map(|(name, end)| {
                    offset = end;
                    name
                });
                let Some((language, end)) = group(s, offset, b'{', b'}') else {
                    continue;
                };
                offset = end;
                let Some((options, end)) = group(s, offset, b'{', b'}') else {
                    continue;
                };
                offset = end;
                let name = alias.unwrap_or_else(|| {
                    format!("{language}{}", if environment { "code" } else { "inline" })
                });
                self.aliases.push((environment, name, language, options));
            }
        }
    }
}

/// Byte spans of macro definition bodies in `s` where `#1`..`#9` are parameter tokens.
fn macro_definition_spans(s: &str) -> Vec<(usize, usize)> {
    let skip = non_executable_spans(s);
    let bytes = s.as_bytes();
    let mut spans = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if in_spans(&skip, i) {
            i += 1;
            continue;
        }
        if bytes[i] != b'\\' {
            i += 1;
            continue;
        }
        let name_start = i + 1;
        let mut j = name_start;
        while j < bytes.len() && bytes[j].is_ascii_alphabetic() {
            j += 1;
        }
        let command = &s[name_start..j];
        i = j;
        let body_count = match command {
            "newcommand" | "renewcommand" | "providecommand" | "DeclareRobustCommand" => 1,
            "NewDocumentCommand" | "RenewDocumentCommand" | "ProvideDocumentCommand"
            | "DeclareDocumentCommand" => 1,
            "newenvironment" | "renewenvironment" | "NewDocumentEnvironment"
            | "RenewDocumentEnvironment" => 2,
            "def" | "edef" | "gdef" | "xdef" => 1,
            _ => continue,
        };
        let mut cursor = whitespace(s, j);
        if bytes.get(cursor) == Some(&b'*') {
            cursor = whitespace(s, cursor + 1);
        }
        if matches!(command, "def" | "edef" | "gdef" | "xdef") {
            if bytes.get(cursor) == Some(&b'\\') {
                cursor = command_end(s, cursor);
            }
            while cursor < bytes.len() && bytes[cursor] != b'{' {
                if bytes[cursor] == b'\\' {
                    cursor = command_end(s, cursor);
                } else {
                    cursor += 1;
                }
            }
        } else {
            if bytes.get(cursor) == Some(&b'{') {
                let Some((_, end)) = group(s, cursor, b'{', b'}') else {
                    continue;
                };
                cursor = end;
            } else if bytes.get(cursor) == Some(&b'\\') {
                cursor = command_end(s, cursor);
            }
            if command.ends_with("DocumentCommand") || command.ends_with("DocumentEnvironment") {
                let Some((_, end)) = group(s, cursor, b'{', b'}') else {
                    continue;
                };
                cursor = end;
            } else {
                for _ in 0..2 {
                    if let Some((_, end)) = group(s, cursor, b'[', b']') {
                        cursor = end;
                    } else {
                        break;
                    }
                }
            }
        }
        for _ in 0..body_count {
            let start = whitespace(s, cursor);
            let Some((_, end)) = group(s, start, b'{', b'}') else {
                break;
            };
            spans.push((start, end));
            cursor = end;
        }
    }
    spans.sort_by_key(|&(start, _)| start);
    spans
}

/// True when `value` contains an unescaped TeX macro parameter (`#1`..`#9`).
fn has_macro_param(value: &str) -> bool {
    let bytes = value.as_bytes();
    let mut i = 0;
    while i + 1 < bytes.len() {
        if bytes[i] == b'#' {
            if bytes[i + 1] == b'#' {
                i += 2;
                continue;
            }
            if (b'1'..=b'9').contains(&bytes[i + 1]) {
                return true;
            }
        }
        i += 1;
    }
    false
}

/// Preserve source line count for SyncTeX without introducing blank lines (`\par`).
fn minted_line_padding(newlines: usize, tail: &str) -> String {
    if newlines == 0 {
        return String::new();
    }
    let rest_of_line = tail.split(['\n', '\r']).next().unwrap_or("");
    let trail = if rest_of_line.bytes().all(|b| b == b' ' || b == b'\t') {
        "%"
    } else {
        ""
    };
    format!("{}{trail}", "%\n".repeat(newlines))
}

fn highlight_source(
    path: &str,
    source: &str,
    settings: &MintedSettings,
    load: &mut impl FnMut(&str) -> Option<String>,
    result: &mut Prepared,
) -> String {
    let mut s = source.to_string();
    // Replace only a package request containing minted, preserving the remaining
    // package list. The generated Verbatim inputs use fvextra and xcolor directly.
    let mut replacements = Vec::new();
    for command in ["usepackage", "RequirePackage"] {
        let needle = format!("\\{command}");
        let mut start = 0;
        while let Some(p) = find_executable(&s, start, &needle, true) {
            let mut i = p + needle.len();
            let mut within = String::new();
            let mut newfloat = false;
            let mut parse_opts = |opts: &str| {
                for option in split_top(opts, ",") {
                    let option = option.trim();
                    let (k, v) = option
                        .split_once('=')
                        .map_or((option, "true"), |(k, v)| (k.trim(), v.trim()));
                    match k {
                        "newfloat" => newfloat = v != "false",
                        "section" | "chapter" => within = k.to_string(),
                        _ => {}
                    }
                }
            };
            for passed in &settings.package_options {
                parse_opts(passed);
            }
            if let Some((options, end)) = group(&s, i, b'[', b']') {
                i = end;
                parse_opts(&options);
            }
            let Some((packages, end)) = group(&s, i, b'{', b'}') else {
                start = i;
                continue;
            };
            start = end;
            if packages.split(',').any(|p| p.trim() == "minted") {
                let other = packages
                    .split(',')
                    .filter(|p| p.trim() != "minted")
                    .collect::<Vec<_>>()
                    .join(",");
                let mut replacement = String::new();
                if !other.is_empty() {
                    replacement.push_str(&format!("\\{command}{{{other}}}"));
                }
                replacement.push_str(&format!(
                    "\\{command}{{fvextra,xcolor,{}}}",
                    if newfloat { "newfloat" } else { "float" }
                ));
                let parent = if within.is_empty() {
                    String::new()
                } else if newfloat {
                    format!(",within={within}")
                } else {
                    format!("[{within}]")
                };
                replacement.push_str(&if newfloat {
                    format!("\\ifdefined\\listing\\else\\DeclareFloatingEnvironment[fileext=lol,placement=tbp{parent}]{{listing}}\\fi")
                } else {
                    format!("\\ifdefined\\listing\\else\\newfloat{{listing}}{{tbp}}{{lol}}{parent}\\floatname{{listing}}{{Listing}}\\fi")
                });
                replacement.push_str(r"\ifdefined\listoflistings\else\newcommand{\listoflistings}{\listof{listing}{List of Listings}}\fi ");
                // Preserve line numbering of the source file for SyncTeX.
                replacement
                    .push_str(&"\n".repeat(s[p..end].bytes().filter(|b| *b == b'\n').count()));
                replacements.push((p, end, replacement));
            }
        }
    }
    for (p, end, text) in replacements.into_iter().rev() {
        s.replace_range(p..end, &text);
    }
    for command in ["setminted", "setmintedinline", "usemintedstyle"] {
        let needle = format!("\\{command}");
        let mut offset = 0;
        while let Some(p) = find_executable(&s, offset, &needle, true) {
            let mut i = p + needle.len();
            if let Some((_, end)) = group(&s, i, b'[', b']') {
                i = end;
            }
            if let Some((_, end)) = group(&s, i, b'{', b'}') {
                let new = "\n".repeat(s[p..end].bytes().filter(|b| *b == b'\n').count());
                s.replace_range(p..end, &new);
                offset = p + new.len();
            } else {
                offset = i;
            }
        }
    }
    // Resolve minted's common environment/inline aliases before highlighting.
    // Definitions are source adapters, not executable shell-generator stubs.
    for (declaration, environment) in [("newminted", true), ("newmintinline", false)] {
        let needle = format!("\\{declaration}");
        let mut offset = 0;
        while let Some(p) = find_executable(&s, offset, &needle, true) {
            let mut i = p + needle.len();
            if let Some((_, end)) = group(&s, i, b'[', b']') {
                i = end;
            }
            let Some((_, end)) = group(&s, i, b'{', b'}') else {
                offset = i;
                continue;
            };
            i = end;
            let Some((_, end)) = group(&s, i, b'{', b'}') else {
                offset = i;
                continue;
            };
            let replacement = "\n".repeat(s[p..end].bytes().filter(|b| *b == b'\n').count());
            s.replace_range(p..end, &replacement);
            offset = p + replacement.len();
        }
        for (alias, language, options) in settings
            .aliases
            .iter()
            .filter(|a| a.0 == environment)
            .map(|a| (&a.1, &a.2, &a.3))
        {
            if environment {
                let needle = format!("\\begin{{{alias}}}");
                let mut offset = 0;
                while let Some(p) = find_executable(&s, offset, &needle, false) {
                    let mut end = p + needle.len();
                    let mut opts = options.clone();
                    if let Some((extra, next)) = group(&s, end, b'[', b']') {
                        end = next;
                        opts.push_str(&format!(",{extra}"));
                    }
                    let replacement = format!("\\begin{{minted}}[{opts}]{{{language}}}");
                    s.replace_range(p..end, &replacement);
                    offset = p + replacement.len();
                }
                let end_needle = format!("\\end{{{alias}}}");
                let mut offset = 0;
                while let Some(p) = find_executable(&s, offset, &end_needle, false) {
                    let end = p + end_needle.len();
                    let replacement = "\\end{minted}";
                    s.replace_range(p..end, replacement);
                    offset = p + replacement.len();
                }
            } else {
                let needle = format!("\\{alias}");
                let mut offset = 0;
                while let Some(p) = find_executable(&s, offset, &needle, true) {
                    let mut end = p + needle.len();
                    let mut opts = options.clone();
                    if let Some((extra, next)) = group(&s, end, b'[', b']') {
                        end = next;
                        opts.push_str(&format!(",{extra}"));
                    }
                    let replacement = format!("\\mintinline[{opts}]{{{language}}}");
                    s.replace_range(p..end, &replacement);
                    offset = p + replacement.len();
                }
            }
        }
    }

    let mut offset = 0;
    let mut number = 0;
    while let Some(p) = find_executable(&s, offset, "\\begin{minted}", false) {
        let mut i = p + "\\begin{minted}".len();
        let mut options = String::new();
        if let Some((opts, end)) = group(&s, i, b'[', b']') {
            options.push_str(&format!(",{opts}"));
            i = end;
        }
        let Some((language, end)) = group(&s, i, b'{', b'}') else {
            offset = i;
            continue;
        };
        options.insert_str(0, &settings.of(&language, false));
        i = end;
        let Some(end) = s[i..].find("\\end{minted}").map(|e| i + e) else {
            result
                .warnings
                .push(format!("Unclosed minted environment in '{path}'"));
            break;
        };
        let raw = &s[i..end];
        let code = raw
            .strip_prefix("\r\n")
            .or_else(|| raw.strip_prefix('\n'))
            .unwrap_or(raw)
            .trim_end_matches([' ', '\t']);
        number += 1;
        let name = format!("pitex-code-{}-{number}.tex", stable_hash(path));
        let rendered = highlight_block(code, &language, &options, &mut result.warnings);
        result.files.insert(name.clone(), rendered);
        let until = end + "\\end{minted}".len();
        let newlines = s[p..until].bytes().filter(|b| *b == b'\n').count();
        let padding = minted_line_padding(newlines, &s[until..]);
        let replacement = format!("\\input{{{name}}}{padding}");
        s.replace_range(p..until, &replacement);
        offset = p + replacement.len();
    }
    for command in ["inputminted", "mintinline", "mint"] {
        let needle = format!("\\{command}");
        let mut offset = 0;
        while let Some(p) = find_executable(&s, offset, &needle, true) {
            let mut i = p + needle.len();
            let mut options = String::new();
            if let Some((opts, end)) = group(&s, i, b'[', b']') {
                options.push_str(&format!(",{opts}"));
                i = end;
            }
            let Some((lang, end)) = group(&s, i, b'{', b'}') else {
                offset = i;
                continue;
            };
            options.insert_str(0, &settings.of(&lang, command == "mintinline"));
            i = whitespace(&s, end);
            let value = if let Some(v) = group(&s, i, b'{', b'}') {
                Some(v)
            } else if command == "mintinline" || command == "mint" {
                let delim = s[i..].chars().next();
                delim.and_then(|d| {
                    s[i + d.len_utf8()..].find(d).map(|p| {
                        (
                            s[i + d.len_utf8()..i + d.len_utf8() + p].into(),
                            i + d.len_utf8() + p + d.len_utf8(),
                        )
                    })
                })
            } else {
                None
            };
            let Some((value, end)) = value else {
                offset = i;
                continue;
            };
            let replacement = if command == "mint" {
                number += 1;
                let name = format!("pitex-code-{}-{number}.tex", stable_hash(path));
                result.files.insert(
                    name.clone(),
                    highlight_block(&value, &lang, &options, &mut result.warnings),
                );
                format!("\\input{{{name}}}")
            } else if command == "inputminted" {
                let direct = load(&value);
                let relative = normalize(
                    &Path::new(path)
                        .parent()
                        .unwrap_or(Path::new(""))
                        .join(&value),
                );
                if let Some(code) = direct.or_else(|| load(&relative)) {
                    number += 1;
                    let name = format!("pitex-code-{}-{number}.tex", stable_hash(path));
                    result.files.insert(
                        name.clone(),
                        highlight_block(&code, &lang, &options, &mut result.warnings),
                    );
                    format!("\\input{{{name}}}")
                } else {
                    result
                        .warnings
                        .push(format!("minted input file '{value}' is unavailable"));
                    format!("\\texttt{{{}}}", tex_escape(&value))
                }
            } else if has_macro_param(&value) && in_spans(&macro_definition_spans(&s), p) {
                format!("{{\\ttfamily\\detokenize{{{value}}}}}")
            } else {
                format!(
                    "{{\\ttfamily {}}}",
                    highlight_inline(&value, &lang, &mut result.warnings)
                )
            };
            let newlines = s[p..end].bytes().filter(|b| *b == b'\n').count();
            let padding = minted_line_padding(newlines, &s[end..]);
            let replacement = format!("{replacement}{padding}");
            s.replace_range(p..end, &replacement);
            offset = p + replacement.len();
        }
    }
    if find_executable(&s, 0, "\\newmint", false).is_some() {
        result.warnings.push("minted custom command/environment declarations are not yet supported by the embedded highlighter".into());
    }
    s
}
#[derive(Clone, Copy)]
enum Kind {
    Normal,
    Keyword,
    String,
    Comment,
    Number,
}
fn language_family(language: &str) -> Option<&'static str> {
    match language.trim().to_lowercase().as_str() {
        "python" | "py" | "python3" => Some("python"),
        "c" | "cpp" | "c++" | "csharp" | "c#" | "java" | "javascript" | "js" | "typescript"
        | "ts" | "rust" | "rs" | "go" | "swift" | "kotlin" => Some("c"),
        "bash" | "sh" | "shell" | "zsh" => Some("shell"),
        "json" | "yaml" | "yml" | "toml" | "ini" => Some("data"),
        "tex" | "latex" => Some("tex"),
        "sql" => Some("sql"),
        "r" => Some("r"),
        "text" | "txt" => Some("text"),
        _ => None,
    }
}
fn lex(code: &str, language: &str, warnings: &mut Vec<String>) -> Vec<(Kind, String)> {
    let Some(family) = language_family(language) else {
        warnings.push(format!(
            "minted language '{language}' has no embedded lexer; verbatim text is shown"
        ));
        return vec![(Kind::Normal, code.into())];
    };
    let keywords=match family{
        "python"=>"False None True and as assert async await break class continue def del elif else except finally for from global if import in is lambda nonlocal not or pass raise return try while with yield print",
        "c"=>"abstract alignas alignof as asm async await auto bool boolean break case catch char class const constexpr continue crate default defer delete do double dyn else enum export extern false final finally float fn for friend func function goto if impl import in inline int interface let long match mod move mut namespace new noexcept null nullptr override package private protected pub public readonly register return sealed self short signed sizeof static struct super switch synchronized template this throw trait true try type typedef typeof union unsafe unsigned use using var virtual void volatile where while yield",
        "shell"=>"if then else elif fi for do done while until case esac function in local export readonly return exit source",
        "data"=>"true false null True False None",
        "sql"=>"SELECT FROM WHERE INSERT INTO VALUES UPDATE DELETE CREATE TABLE JOIN LEFT RIGHT INNER OUTER ON GROUP BY ORDER ASC DESC LIMIT HAVING AS AND OR NOT NULL IS DISTINCT UNION ALL ALTER DROP INDEX PRIMARY KEY REFERENCES",
        "r"=>"if else repeat while function for in next break TRUE FALSE NULL Inf NaN NA library require",
        _=>""
    };
    let mut tokens = Vec::new();
    let mut i = 0;
    while i < code.len() {
        let start = i;
        let tail = &code[i..];
        let c = tail.chars().next().unwrap();
        let mut kind = Kind::Normal;
        if (family == "python" || family == "shell" || family == "r" || family == "data")
            && c == '#'
            || family == "tex" && c == '%'
            || family == "sql" && tail.starts_with("--")
            || family == "c" && tail.starts_with("//")
        {
            kind = Kind::Comment;
            i += tail.find('\n').unwrap_or(tail.len());
        } else if (family == "c" || family == "sql") && tail.starts_with("/*") {
            kind = Kind::Comment;
            i += tail[2..].find("*/").map(|p| p + 4).unwrap_or(tail.len());
        } else if c == '\'' || c == '"' || family == "c" && c == '`' {
            kind = Kind::String;
            let triple = family == "python" && tail.starts_with(&c.to_string().repeat(3));
            let delimiter = c.to_string().repeat(if triple { 3 } else { 1 });
            i += delimiter.len();
            while i < code.len() {
                if code[i..].starts_with(&delimiter) {
                    i += delimiter.len();
                    break;
                }
                let ch = code[i..].chars().next().unwrap();
                i += ch.len_utf8();
                if ch == '\\' && i < code.len() {
                    i += code[i..].chars().next().unwrap().len_utf8();
                }
            }
        } else if c.is_ascii_digit() {
            kind = Kind::Number;
            i += c.len_utf8();
            while i < code.len()
                && code[i..]
                    .chars()
                    .next()
                    .map(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_')
                    .unwrap_or(false)
            {
                i += code[i..].chars().next().unwrap().len_utf8();
            }
        } else if c.is_alphabetic() || c == '_' {
            i += c.len_utf8();
            while i < code.len()
                && code[i..]
                    .chars()
                    .next()
                    .map(|c| c.is_alphanumeric() || c == '_')
                    .unwrap_or(false)
            {
                i += code[i..].chars().next().unwrap().len_utf8();
            }
            let word = &code[start..i];
            if keywords.split_whitespace().any(|k| {
                if family == "sql" {
                    k.eq_ignore_ascii_case(word)
                } else {
                    k == word
                }
            }) {
                kind = Kind::Keyword;
            }
        } else if family == "tex" && c == '\\' {
            kind = Kind::Keyword;
            i += 1;
            while i < code.len() && code.as_bytes()[i].is_ascii_alphabetic() {
                i += 1;
            }
        } else {
            i += c.len_utf8();
        }
        tokens.push((kind, code[start..i].into()));
    }
    tokens
}
fn color(kind: Kind) -> Option<&'static str> {
    match kind {
        Kind::Normal => None,
        Kind::Keyword => Some("0.12,0.20,0.65"),
        Kind::String => Some("0.60,0.12,0.16"),
        Kind::Comment => Some("0.30,0.45,0.30"),
        Kind::Number => Some("0.45,0.16,0.60"),
    }
}
fn highlight_inline(code: &str, language: &str, warnings: &mut Vec<String>) -> String {
    lex(code, language, warnings)
        .iter()
        .map(|(k, s)| match color(*k) {
            Some(c) => format!("\\textcolor[rgb]{{{c}}}{{{}}}", tex_escape(s)),
            None => tex_escape(s),
        })
        .collect()
}
fn highlight_block(
    code: &str,
    language: &str,
    options: &str,
    warnings: &mut Vec<String>,
) -> String {
    let mut fv = vec!["commandchars=\\\\\\{\\}".to_string()];
    let mut gobble = 0usize;
    let mut autogobble = false;
    let mut mathescape = false;
    let mut first = 1usize;
    let mut last = usize::MAX;
    for item in split_top(options, ",") {
        let item = item.trim();
        if item.is_empty() {
            continue;
        }
        let (k, v) = item
            .split_once('=')
            .map_or((item, "true"), |(k, v)| (k.trim(), v.trim()));
        match k {
            "linenos" => {
                if v != "false" {
                    fv.push("numbers=left".into());
                }
            }
            "fontsize" | "numbersep" | "tabsize" | "frame" | "framesep" | "framerule"
            | "rulecolor" | "label" | "labelposition" | "breaklines" | "breakanywhere"
            | "firstnumber" | "stepnumber" | "numberblanklines" | "highlightlines"
            | "highlightcolor" | "showspaces" | "showtabs" => {
                fv.push(format!("{k}={v}"))
            }
            "mathescape" => {
                mathescape = v != "false";
                fv.push(format!("{k}={v}"))
            }
            "gobble" => gobble = v.parse().unwrap_or(0),
            "autogobble" => autogobble = v != "false",
            "firstline" => first = v.parse().unwrap_or(1),
            "lastline" => last = v.parse().unwrap_or(usize::MAX),
            "style" => {
                if v != "default" {
                    warnings.push(format!("minted style '{v}' uses the embedded palette; Pygments theme definitions are not interpreted"));
                }
            }
            "cache" | "cachedir" | "outputdir" | "draft" | "final" => {}
            _ => warnings.push(format!(
                "minted option '{k}' is not yet supported by the embedded highlighter"
            )),
        }
    }
    let lines = code
        .lines()
        .enumerate()
        .filter(|(i, _)| i + 1 >= first && i + 1 <= last)
        .map(|(_, s)| s)
        .collect::<Vec<_>>();
    if autogobble {
        gobble = lines
            .iter()
            .filter(|s| !s.trim().is_empty())
            .map(|s| s.chars().take_while(|c| *c == ' ' || *c == '\t').count())
            .min()
            .unwrap_or(0);
    }
    let selected = lines
        .iter()
        .map(|s| s.chars().skip(gobble).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n");
    let mut s = String::from("\\definecolor{PitexCodeKeyword}{rgb}{0.12,0.20,0.65}\n\\definecolor{PitexCodeString}{rgb}{0.60,0.12,0.16}\n\\definecolor{PitexCodeComment}{rgb}{0.30,0.45,0.30}\n\\definecolor{PitexCodeNumber}{rgb}{0.45,0.16,0.60}\n");
    s.push_str(&format!("\\begin{{Verbatim}}[{}]\n", fv.join(",")));
    for (kind, text) in lex(&selected, language, warnings) {
        // Each physical code line must stay a physical FancyVerb line. Close
        // color commands before a newline and reopen them on the next line.
        for (index, line) in text.split('\n').enumerate() {
            if index > 0 {
                s.push('\n');
            }
            if !line.is_empty() {
                let escaped = if mathescape
                    && matches!(kind, Kind::Comment)
                    && line.matches('$').count() % 2 == 0
                {
                    line.split('$')
                        .enumerate()
                        .map(|(i, part)| {
                            if i % 2 == 0 {
                                tex_escape(part)
                            } else {
                                format!("${part}$")
                            }
                        })
                        .collect()
                } else {
                    tex_escape(line)
                };
                if let Some(c) = color(kind) {
                    let name = match kind {
                        Kind::Keyword => "PitexCodeKeyword",
                        Kind::String => "PitexCodeString",
                        Kind::Comment => "PitexCodeComment",
                        Kind::Number => "PitexCodeNumber",
                        _ => unreachable!(),
                    };
                    let _ = c;
                    s.push_str(&format!("\\textcolor{{{name}}}{{{escaped}}}"));
                } else {
                    s.push_str(&escaped);
                }
            }
        }
    }
    s.push_str("\n\\end{Verbatim}\n");
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn prepare_reuses_its_result_only_while_every_input_is_unchanged() {
        let mut map = BTreeMap::from([
            (
                "main.tex".to_string(),
                "\\usepackage[backend=biber]{biblatex}\\addbibresource{refs.bib}\\autocite{doe}"
                    .to_string(),
            ),
            (
                "refs.bib".into(),
                "@article{doe,author={Jane Doe},title={Paper},year=2025}".into(),
            ),
        ]);
        let first = prepare("main.tex", |p| map.get(p).cloned());
        let again = prepare("main.tex", |p| map.get(p).cloned());
        assert_eq!(again.files, first.files);
        map.insert(
            "refs.bib".into(),
            "@article{doe,author={Jane Doe},title={Paper},year=2026}".into(),
        );
        let edited = prepare("main.tex", |p| map.get(p).cloned());
        assert!(edited.files["main.bbl"].contains("\\field{year}{2026}"));
        map.insert("extra.bib".into(), "@book{other,title={Other}}".into());
        map.insert(
            "main.tex".into(),
            "\\usepackage[backend=biber]{biblatex}\\addbibresource{refs.bib}\\addbibresource{extra.bib}\\autocite{other}"
                .into(),
        );
        let cited = prepare("main.tex", |p| map.get(p).cloned());
        assert!(cited.files["main.bbl"].contains("\\entry{other}{book}"));
    }
    #[test]
    fn bib_macros_crossrefs_and_names() {
        let (mut es, ws) = parse_bib(
            r#"@string{j = "Journal" # " Name"} @article{key,author={Doe, Jane and {Research Group}},title={{Nested} title},journal=j,year=2025} @book{parent,title={Book}}"#,
        );
        assert!(ws.is_empty());
        assert_eq!(field(&es.remove(0), "journal"), "Journal Name");
        assert_eq!(
            names("Doe, Jane and {Research Group}")[1].family,
            "{Research Group}"
        );
    }
    #[test]
    fn bibliography_generates_without_programs() {
        let map = BTreeMap::from([
            (
                "main.tex".to_string(),
                "\\usepackage[backend=biber]{biblatex}\\addbibresource{refs.bib}\\autocite{doe}"
                    .to_string(),
            ),
            (
                "refs.bib".into(),
                "@article{doe,author={Jane Doe},title={Paper},year=2025}".into(),
            ),
        ]);
        let result = prepare("main.tex", |p| map.get(p).cloned());
        let bbl = &result.files["main.bbl"];
        assert!(bbl.contains("\\entry{doe}{article}"));
        assert!(bbl.contains("family={Doe}"));
        assert!(bbl.contains("\\field{year}{2025}"));
    }
    #[test]
    fn bbl_follows_installed_biblatex_format() {
        for (version, datalist, entry) in [
            ("3.2", "/global//global/global}\n", "\\entry{doe}{article}{}\n"),
            ("3.3", "/global//global/global/global}\n", "\\entry{doe}{article}{}{}\n"),
        ] {
            let map = BTreeMap::from([
                (
                    "main.tex".to_string(),
                    "\\usepackage[backend=biber]{biblatex}\\addbibresource{refs.bib}\\autocite{doe}"
                        .to_string(),
                ),
                (
                    "refs.bib".into(),
                    "@article{doe,author={Jane Doe},title={Paper},year=2025}".into(),
                ),
                (
                    "biblatex.sty".into(),
                    format!("\\def\\blx@bblversion{{{version}}}"),
                ),
            ]);
            let bbl = &prepare("main.tex", |p| map.get(p).cloned()).files["main.bbl"];
            assert!(bbl.contains(&format!("format version {version} $")), "{bbl}");
            assert!(bbl.contains(datalist), "{version}: {bbl}");
            assert!(bbl.contains(entry), "{version}: {bbl}");
        }
    }
    #[test]
    fn prepared_bbl_is_preserved() {
        let map: BTreeMap<String, String> = BTreeMap::from([
            ("main.tex".into(), "\\bibliography{refs}".into()),
            ("main.bbl".into(), "user cache".into()),
        ]);
        assert!(!prepare("main.tex", |p| map.get(p).cloned())
            .files
            .contains_key("main.bbl"));
    }
    #[test]
    fn minted_escapes_and_colors() {
        let map:BTreeMap<String,String>=BTreeMap::from([("main.tex".into(),"\\usepackage{minted}\n\\begin{minted}[linenos]{python}\ndef f(x):\n    return \"a_{%}\\\\\" # comment\n\\end{minted}".into())]);
        let p = prepare("main.tex", |s| map.get(s).cloned());
        assert!(p.files["main.tex"].contains("fvextra,xcolor"));
        let code = p
            .files
            .iter()
            .find(|(k, _)| k.starts_with("pitex-code-"))
            .unwrap()
            .1;
        assert!(code.contains("numbers=left"));
        assert!(code.contains("textcolor"));
        assert!(code.contains("\\_"));
        assert!(!p.files["main.tex"].contains("\\begin{minted}"));
    }
    #[test]
    fn braces_and_utf8_are_retained() {
        let p = highlight_block("let s = \"한국어\"; // {x}\n", "rust", "", &mut vec![]);
        assert!(p.contains("한국어"));
        assert!(p.contains("\\{x\\}"));
    }
    #[test]
    fn alpha_fallback_labels_keep_multibyte_years_whole() {
        let map: BTreeMap<String, String> = BTreeMap::from([
            ("main.tex".into(), r"\cite{a}\cite{b}\cite{c}\bibliographystyle{alpha}\bibliography{refs}".into()),
            ("refs.bib".into(), "@book{a,author={Jane Doe},year={2020年}} @book{b,author={Max Roe},year={２０２１}} @book{c,author={Ann Poe},year={7}}".into()),
        ]);
        let bbl = &prepare("main.tex", |s| map.get(s).cloned()).files["main.bbl"];
        assert!(bbl.contains("\\bibitem[Doe0年]{a}"), "{bbl}");
        assert!(bbl.contains("\\bibitem[Roe２１]{b}"), "{bbl}");
        assert!(bbl.contains("\\bibitem[Poe7]{c}"), "{bbl}");
    }
    #[test]
    fn source_citation_order_and_crossref() {
        let map:BTreeMap<String,String>=BTreeMap::from([
            ("main.tex".into(),r"\usepackage{natbib}\citet{second}\cite{first}\bibliographystyle{unsrtnat}\bibliography{refs}".into()),
            ("refs.bib".into(),r"@article{first,title={First},year=2024} @article{second,title={Second},crossref={parent}} @book{parent,year=2025,publisher={Press}}".into())]);
        let p = prepare("main.tex", |s| map.get(s).cloned());
        let bbl = &p.files["main.bbl"];
        assert!(bbl.find("{second}").unwrap() < bbl.find("{first}").unwrap());
        assert!(bbl.contains("2025"));
        assert!(bbl.contains("Press"));
    }
    #[test]
    fn crossref_chains_inherit_through_every_level() {
        let map: BTreeMap<String, String> = BTreeMap::from([
            ("main.tex".into(), r"\usepackage{natbib}\cite{paper}\bibliographystyle{unsrtnat}\bibliography{refs}".into()),
            ("refs.bib".into(), r"@inproceedings{paper,title={Paper},crossref={proc}} @proceedings{proc,booktitle={Proceedings},crossref={series}} @book{series,year=2023,publisher={Series Press}}".into()),
        ]);
        let bbl = &prepare("main.tex", |s| map.get(s).cloned()).files["main.bbl"];
        assert!(bbl.contains("Proceedings"), "{bbl}");
        assert!(bbl.contains("Series Press"), "{bbl}");
        assert!(bbl.contains("2023"), "{bbl}");
    }
    #[test]
    fn minted_aliases_options_and_inline() {
        let source = r"\usepackage{minted}\newminted[pycode]{python}{linenos}\newmintinline[py]{python}{style=default}\begin{pycode}[autogobble]
    def f(): pass
\end{pycode}\py|print('x')|";
        let p = prepare("main.tex", |s| {
            if s == "main.tex" {
                Some(source.into())
            } else {
                None
            }
        });
        assert!(!p.files["main.tex"].contains("newmint"));
        assert!(!p.files["main.tex"].contains("\\py|"));
        assert!(p.warnings.is_empty(), "{:?}", p.warnings);
        let code = p
            .files
            .iter()
            .find(|(path, _)| path.starts_with("pitex-code-"))
            .unwrap()
            .1;
        assert!(code.contains("numbers=left"));
        assert!(!code.contains("    \\textcolor"));
    }
    #[test]
    fn shell_escape_has_explicit_diagnostic() {
        let source = r"\immediate\write18{printf audit > sentinel.txt}";
        let p = prepare("main.tex", |s| {
            if s == "main.tex" {
                Some(source.into())
            } else {
                None
            }
        });
        assert!(p.files.is_empty());
        assert_eq!(p.warnings.len(), 1);
        assert!(p.warnings[0].contains("not executed"));
    }
    #[test]
    fn bibtex_von_and_suffix_names() {
        let n = name("Ludwig van Beethoven", true);
        assert_eq!(n.prefix, "van");
        assert_eq!(n.family, "Beethoven");
        assert_eq!(n.given, "Ludwig");
        let n = name("von Last, Jr, First", true);
        assert_eq!(n.suffix, "Jr");
        assert_eq!(n.prefix, "von");
        assert_eq!(n.family, "Last");
    }
    #[test]
    fn bibliography_year_and_alphabetic_disambiguation() {
        let source = r"\usepackage[style=authoryear]{biblatex}\addbibresource{refs.bib}\nocite{*}";
        let bib = r"@article{a,author={Jane Doe},title={A},year=2025} @article{b,author={Jane Doe},title={B},year=2025}";
        let p = prepare("main.tex", |path| match path {
            "main.tex" => Some(source.into()),
            "refs.bib" => Some(bib.into()),
            _ => None,
        });
        let bbl = &p.files["main.bbl"];
        assert!(bbl.contains("nyt/global"));
        assert!(bbl.contains("\\field{labelalpha}{Doe25}"));
        assert!(bbl.contains("\\field{extradate}{1}"));
        assert!(bbl.contains("\\field{extradate}{2}"));
        assert!(bbl.contains("\\field{extraalpha}{2}"));
    }
    #[test]
    fn executed_aux_resolves_dynamic_source_keys() {
        let data: BTreeMap<&str, &str> = BTreeMap::from([
            (
                "main.aux",
                r"\citation{actual-key}\bibdata{expanded-resource}\bibstyle{tiny}",
            ),
            (
                "expanded-resource.bib",
                r"@article{actual-key,title={Executed Citation}}",
            ),
            (
                "tiny.bst",
                r"ENTRY {title} {} {} FUNCTION {out} { title write$ newline$ } READ ITERATE {out}",
            ),
        ]);
        let prepared =
            prepare_from_controls("main.tex", |path| data.get(path).map(|s| s.to_string()));
        assert_eq!(prepared.files["main.bbl"], "Executed Citation\n");
        assert!(prepared.warnings.is_empty());
    }
    #[test]
    fn executed_bcf_preserves_two_reference_sections() {
        let bcf = r#"<bcf:controlfile><bcf:bibdata section="1"><bcf:datasource type="file" datatype="bibtex">refs.bib</bcf:datasource></bcf:bibdata><bcf:bibdata section="2"><bcf:datasource type="file" datatype="bibtex">refs.bib</bcf:datasource></bcf:bibdata><bcf:section number="1"><bcf:citekey order="1">a</bcf:citekey></bcf:section><bcf:section number="2"><bcf:citekey order="1">b</bcf:citekey></bcf:section><bcf:datalist section="1" type="entry" name="none/global//global/global" sortingtemplatename="none"/><bcf:datalist section="2" type="entry" name="none/global//global/global" sortingtemplatename="none"/></bcf:controlfile>"#;
        let bib = r"@article{a,author={Jane Doe},title={Section One},year=2025}@article{b,author={John Smith},title={Section Two},year=2024}";
        let prepared = prepare_from_controls("main.tex", |path| match path {
            "main.bcf" => Some(bcf.into()),
            "refs.bib" => Some(bib.into()),
            _ => None,
        });
        let bbl = &prepared.files["main.bbl"];
        assert!(bbl.contains("\\refsection{1}"));
        assert!(bbl.contains("\\refsection{2}"));
        assert_eq!(bbl.matches("\\entry{a}").count(), 1);
        assert_eq!(bbl.matches("\\entry{b}").count(), 1);
        assert_eq!(bbl.matches("\\endinput").count(), 1);
    }
    // The executed BCF also cites `hidden`, as a macro-expanded \cite would, so the
    // executed BBL differs from the source-scan bootstrap.
    const BIB: &str = r"@article{a,author={Jane Doe},title={One},year=2025}@article{hidden,author={Ann Lee},title={Hidden},year=2023}@article{b,author={John Roe},title={Two},year=2024}";
    const SOURCE: &str = r"\usepackage[backend=biber,sorting=nty]{biblatex}\addbibresource{refs.bib}\begin{document}\cite{a}\end{document}";
    fn edit_after_executed_bbl(main: &str, edited: &str, bib: &str) -> (String, String) {
        let bcf = r#"<bcf:controlfile><bcf:bibdata section="0"><bcf:datasource type="file" datatype="bibtex">refs.bib</bcf:datasource></bcf:bibdata><bcf:section number="0"><bcf:citekey order="1">a</bcf:citekey><bcf:citekey order="2">hidden</bcf:citekey></bcf:section><bcf:datalist section="0" type="entry" name="nty/global//global/global" sortingtemplatename="nty"/></bcf:controlfile>"#;
        let job = main.trim_end_matches(".tex");
        let run = |tex: &str, bib: &str| {
            prepare(main, |p| match p {
                p if p == main => Some(tex.into()),
                "refs.bib" => Some(bib.into()),
                _ => None,
            })
            .files
            .remove(&format!("{job}.bbl"))
            .unwrap()
        };
        let bootstrap = run(SOURCE, BIB);
        let executed = prepare_from_controls(main, |p| match p {
            p if p == format!("{job}.bcf") => Some(bcf.into()),
            "refs.bib" => Some(BIB.into()),
            _ => None,
        })
        .files
        .remove(&format!("{job}.bbl"))
        .unwrap();
        assert!(!bootstrap.contains("{Hidden}") && executed.contains("{Hidden}"));
        (run(edited, bib), executed)
    }
    #[test]
    fn body_edit_keeps_executed_bbl() {
        let edited = SOURCE.replace("\\cite{a}", "Edited \\cite{a}");
        let (bbl, executed) = edit_after_executed_bbl("main.tex", &edited, BIB);
        assert_eq!(bbl, executed);
    }
    #[test]
    fn new_citation_replaces_executed_bbl() {
        let edited = SOURCE.replace("\\cite{a}", "\\cite{a}\\cite{b}");
        let (bbl, _) = edit_after_executed_bbl("main.tex", &edited, BIB);
        assert!(bbl.contains("\\entry{b}"), "{bbl}");
    }
    #[test]
    fn bib_edit_replaces_executed_bbl() {
        let (bbl, _) = edit_after_executed_bbl("main.tex", SOURCE, &BIB.replace("{One}", "{Changed}"));
        assert!(bbl.contains("{Changed}"), "{bbl}");
        // The scan of the source does not know that this entry is cited.
        let (bbl, executed) = edit_after_executed_bbl("hidden.tex", SOURCE, &BIB.replace("{Hidden}", "{Changed}"));
        assert_eq!(bbl, executed.replace("{Hidden}", "{Changed}"));
        let (bbl, executed) = edit_after_executed_bbl("new.tex", SOURCE, &format!("{BIB}@misc{{new, title={{New}}}}"));
        assert_eq!(bbl, executed);
    }
    #[test]
    fn biblatex_option_edit_replaces_executed_bbl() {
        let edited = SOURCE.replace("sorting=nty", "sorting=ynt");
        let (bbl, _) = edit_after_executed_bbl("main.tex", &edited, BIB);
        assert!(bbl.contains("\\datalist[entry]{ynt/"), "{bbl}");
    }
    #[test]
    fn mixed_package_lists_and_local_requirepackage() {
        let source = r"\documentclass{article}\usepackage{localstyle}";
        let local = r"\RequirePackage{babel,microtype,xcolor}\RequirePackage{babel,minted,xcolor}";
        let prepared = prepare("main.tex", |path| match path {
            "main.tex" => Some(source.into()),
            "localstyle.sty" => Some(local.into()),
            _ => None,
        });
        // microtype itself says that XeTeX cannot expand fonts.
        assert!(!prepared.files.contains_key("main.tex"));
        assert!(prepared.files["localstyle.sty"].contains("fvextra,xcolor,float"));
    }
    #[test]
    fn local_documentclass_loadclass_package_traversal() {
        let source = r"\documentclass{outer}";
        let outer = r"\ProvidesClass{outer}\LoadClass{inner}";
        let inner = r"\ProvidesClass{inner}\RequirePackage{babel,minted,xcolor}";
        let prepared = prepare("main.tex", |path| match path {
            "main.tex" => Some(source.into()),
            "outer.cls" => Some(outer.into()),
            "inner.cls" => Some(inner.into()),
            _ => None,
        });
        assert!(prepared.files["inner.cls"].contains("fvextra,xcolor,float"));
    }
    #[test]
    fn dotted_input_name_resolves_tex_in_collect_sources() {
        let main = r"\documentclass{article}\begin{document}\input{sections/3.1}\end{document}";
        let sec = r"\section{Three One}\cite{alpha}";
        let mut load = |path: &str| match path {
            "main.tex" => Some(main.to_string()),
            "sections/3.1.tex" => Some(sec.to_string()),
            _ => None,
        };
        let collected = collect_sources("main.tex", &mut load);
        assert!(collected.contains_key("sections/3.1.tex"));
    }
    #[test]
    fn vfs_key_compares_complete_path_components() {
        assert_eq!(
            vfs_key_for_path("/proj", "/proj/doc", "/proj/docs/a.tex"),
            "../docs/a.tex"
        );
        assert_eq!(
            vfs_key_for_path("/proj", "/proj/doc", "/proj/doc/sub/b.tex"),
            "sub/b.tex"
        );
        assert_eq!(
            vfs_key_for_path("/proj", "/proj/a/b", "/proj/c.tex"),
            "../../c.tex"
        );
        assert_eq!(
            vfs_key_for_path("/proj", "/proj/doc", "/proj_other/a.tex"),
            "/proj_other/a.tex"
        );
    }
    #[test]
    fn relative_main_allows_double_dots_in_name_and_checks_containment() {
        assert!(is_valid_relative_main("draft..v2.tex"));
        assert!(is_valid_relative_main("sub/draft..v2.tex"));
        assert!(is_valid_relative_main("./draft..v2.tex"));
        assert!(!is_valid_relative_main(""));
        assert!(!is_valid_relative_main("../outside.tex"));
        assert!(!is_valid_relative_main("sub/../main.tex"));
        assert!(!is_valid_relative_main("/abs/main.tex"));
        assert!(is_contained_in_root("/proj", "/proj/draft..v2.tex"));
        assert!(!is_contained_in_root("/proj", "/proj"));
        assert!(!is_contained_in_root("/proj", "/proj_other/main.tex"));
        assert!(!is_contained_in_root("/proj", "/outside/main.tex"));
    }
    #[cfg(target_os = "linux")]
    #[test]
    fn bounded_regular_file_reader_skips_fifo_and_oversized_files() {
        use std::process::Command;
        use std::time::{SystemTime, UNIX_EPOCH};
        const LINUX_O_NONBLOCK: i32 = 0o4000;
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("pitex-aux-fifo-{stamp}"));
        std::fs::create_dir_all(&dir).unwrap();
        let fifo = dir.join("unused.tex");
        let status = Command::new("mkfifo").arg(&fifo).status().unwrap();
        assert!(status.success());
        assert_eq!(read_regular_file_bounded(&fifo, LINUX_O_NONBLOCK, 1024), None);

        let regular = dir.join("ok.tex");
        std::fs::write(&regular, "hello").unwrap();
        assert_eq!(
            read_regular_file_bounded(&regular, LINUX_O_NONBLOCK, 1024).as_deref(),
            Some("hello")
        );
        assert_eq!(read_regular_file_bounded(&regular, LINUX_O_NONBLOCK, 3), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
    #[test]
    fn malformed_bibtex_with_non_ascii_recovers_without_panicking() {
        for bib in [
            "@misc{x,title 한}",
            "@misc 한",
            "@misc{x,title = \"\\한\"}",
            "@misc{x,title}",
            "@misc{x,title = \"unterminated\\",
        ] {
            let main = "\\documentclass{article}\\begin{document}\\cite{x}\\bibliographystyle{plain}\\bibliography{refs}\\end{document}";
            let prepared = prepare("main.tex", |path| match path {
                "main.tex" => Some(main.to_string()),
                "refs.bib" => Some(bib.to_string()),
                _ => None,
            });
            assert!(
                !prepared.warnings.is_empty() || !prepared.files.is_empty(),
                "input should recover cleanly: {bib}"
            );
        }
    }
    #[test]
    fn commented_minted_markers_do_not_swallow_live_prose() {
        let source = concat!(
            "\\documentclass{article}\n",
            "\\usepackage{minted}\n",
            "\\begin{document}\n",
            "% \\begin{minted}{python}\n",
            "NORMAL PROSE\n",
            "% \\end{minted}\n",
            "After\n",
            "\\begin{minted}{python}\n",
            "x = 1\n",
            "\\end{minted}\n",
            "\\end{document}\n",
        );
        let prepared = prepare("main.tex", |path| match path {
            "main.tex" => Some(source.to_string()),
            _ => None,
        });
        let main = &prepared.files["main.tex"];
        assert!(main.contains("NORMAL PROSE"), "{main}");
        assert!(main.contains("% \\begin{minted}{python}"), "{main}");
        assert!(main.contains("\\input{pitex-code-"), "{main}");
    }
    #[test]
    fn verbatim_and_inline_literal_minted_examples_are_not_replaced() {
        let without_pkg = concat!(
            "\\documentclass{article}\n",
            "\\begin{document}\n",
            "\\begin{verbatim}\n",
            "\\mintinline{python}|x|\n",
            "\\end{verbatim}\n",
            "\\verb|\\mintinline{python}{y}|\n",
            "\\end{document}\n",
        );
        let prepared = prepare("main.tex", |path| match path {
            "main.tex" => Some(without_pkg.to_string()),
            _ => None,
        });
        assert!(!prepared.files.contains_key("main.tex"), "{:?}", prepared.files);

        let with_pkg = concat!(
            "\\documentclass{article}\n",
            "\\usepackage{minted}\n",
            "\\begin{document}\n",
            "\\begin{verbatim}\n",
            "\\mintinline{python}|x|\n",
            "\\end{verbatim}\n",
            "\\verb|\\mintinline{python}{y}|\n",
            "\\mintinline{python}|z|\n",
            "\\end{document}\n",
        );
        let prepared = prepare("main.tex", |path| match path {
            "main.tex" => Some(with_pkg.to_string()),
            _ => None,
        });
        let main = &prepared.files["main.tex"];
        assert!(main.contains("\\begin{verbatim}\n\\mintinline{python}|x|\n\\end{verbatim}"), "{main}");
        assert!(main.contains("\\verb|\\mintinline{python}{y}|"), "{main}");
        assert!(main.contains("{\\ttfamily z}"), "{main}");
    }
    #[test]
    fn frozencache_in_prose_does_not_disable_minted_highlighting() {
        let prose = concat!(
            "\\documentclass{article}\n",
            "\\usepackage{minted}\n",
            "\\begin{document}\n",
            "The word frozencache appears in prose.\n",
            "\\mintinline{python}|x|\n",
            "\\end{document}\n",
        );
        let prepared = prepare("main.tex", |path| match path {
            "main.tex" => Some(prose.to_string()),
            _ => None,
        });
        assert!(prepared.files.contains_key("main.tex"));
        assert!(prepared.files["main.tex"].contains("{\\ttfamily x}"));

        let frozen = concat!(
            "\\documentclass{article}\n",
            "\\usepackage[frozencache]{minted}\n",
            "\\begin{document}\n",
            "\\mintinline{python}|x|\n",
            "\\end{document}\n",
        );
        let prepared = prepare("main.tex", |path| match path {
            "main.tex" => Some(frozen.to_string()),
            _ => None,
        });
        assert!(!prepared.files.contains_key("main.tex"));

        let passed = concat!(
            "\\documentclass{article}\n",
            "\\PassOptionsToPackage{frozencache}{minted}\n",
            "\\usepackage{minted}\n",
            "\\begin{document}\n",
            "\\mintinline{python}|x|\n",
            "\\end{document}\n",
        );
        let prepared = prepare("main.tex", |path| match path {
            "main.tex" => Some(passed.to_string()),
            _ => None,
        });
        assert!(!prepared.files.contains_key("main.tex"));

        let explicit_false = concat!(
            "\\documentclass{article}\n",
            "\\usepackage[frozencache=false]{minted}\n",
            "\\begin{document}\n",
            "\\mintinline{python}|x|\n",
            "\\end{document}\n",
        );
        let prepared = prepare("main.tex", |path| match path {
            "main.tex" => Some(explicit_false.to_string()),
            _ => None,
        });
        assert!(prepared.files.contains_key("main.tex"));
    }

    #[test]
    fn default_extension_for_kind_matches_xetex_formats() {
        assert_eq!(default_extension_for_kind(5784916), Some(".tex"));
        assert_eq!(default_extension_for_kind(4410949), Some(".enc"));
        assert_eq!(default_extension_for_kind(1346456902), Some(".map"));
        assert_eq!(default_extension_for_kind(5064276), Some(".tfm"));
        assert_eq!(default_extension_for_kind(18006), Some(".vf"));
        assert_eq!(default_extension_for_kind(4609108), Some(".ttf"));
        assert_eq!(default_extension_for_kind(827349332), Some(".pfb"));
        assert_eq!(default_extension_for_kind(4609103), Some(".otf"));
        assert_eq!(default_extension_for_kind(1380471887), None);
    }

    #[cfg(unix)]
    #[cfg(unix)]
    #[test]
    fn engine_keys_follow_a_retargeted_link_after_a_rescan() {
        use std::fs;
        use std::os::unix::fs::symlink;
        let dir = std::env::temp_dir().join(format!(
            "pitex-engine-keys-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        for folder in ["draft", "final"] {
            fs::create_dir_all(dir.join(folder)).unwrap();
            fs::write(dir.join(folder).join("intro.tex"), folder).unwrap();
        }
        symlink(dir.join("draft"), dir.join("current")).unwrap();
        let root = fs::canonicalize(&dir).unwrap().to_string_lossy().into_owned();
        set_project_paths(&root, &root);
        assert_eq!(canonical_vfs_key_for_engine("current/intro.tex"), "draft/intro.tex");

        fs::remove_file(dir.join("current")).unwrap();
        symlink(dir.join("final"), dir.join("current")).unwrap();
        // Within one update the engine keeps the key it resolved.
        assert_eq!(canonical_vfs_key_for_engine("current/intro.tex"), "draft/intro.tex");
        forget_engine_keys();
        assert_eq!(canonical_vfs_key_for_engine("current/intro.tex"), "final/intro.tex");

        let _ = fs::remove_dir_all(&dir);
    }
    #[test]
    fn canonical_vfs_key_resolves_symlink_aliases_to_override_identity() {
        use std::fs;
        use std::os::unix::fs::symlink;
        let unique = format!(
            "pitex-canon-vfs-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let dir = std::env::temp_dir().join(unique);
        fs::create_dir_all(dir.join("chapters")).unwrap();
        fs::create_dir_all(dir.join("sub")).unwrap();
        fs::write(dir.join("chapters/intro.tex"), "hello").unwrap();
        symlink(dir.join("chapters"), dir.join("chap_alias")).unwrap();

        let root_real = fs::canonicalize(&dir).unwrap();
        let root_str = root_real.to_string_lossy().into_owned();
        let sub_str = root_real.join("sub").to_string_lossy().into_owned();

        assert_eq!(
            canonical_vfs_key(&root_str, &root_str, "chap_alias/intro.tex"),
            "chapters/intro.tex"
        );
        assert_eq!(
            canonical_vfs_key(&root_str, &root_str, "./chap_alias/intro.tex"),
            "chapters/intro.tex"
        );
        assert_eq!(
            canonical_vfs_key(&root_str, &root_str, "chap_alias/unsaved.tex"),
            "chapters/unsaved.tex"
        );
        assert_eq!(
            canonical_vfs_key(&root_str, &sub_str, "../chap_alias/intro.tex"),
            "../chapters/intro.tex"
        );
        assert_eq!(canonical_vfs_key(&root_str, &root_str, "stdout"), "stdout");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn check_generation_budget_enforces_idle_stall_and_page_limits() {
        assert_eq!(
            check_generation_budget(1_000, 5_000, 100, 20_000, 30_000, 5_000),
            None
        );
        assert_eq!(
            check_generation_budget(20_000, 30_000, 5_000, 20_000, 30_000, 5_000),
            None
        );
        assert_eq!(
            check_generation_budget(20_001, 5_000, 10, 20_000, 30_000, 5_000),
            Some(GenerationBudgetExceeded::IdleTimeout)
        );
        // Infinite loop making forward progress (idle == 0) still trips page budget.
        assert_eq!(
            check_generation_budget(0, 2_500, 5_001, 20_000, 30_000, 5_000),
            Some(GenerationBudgetExceeded::PageBudget)
        );
        // A loop that keeps the engine busy without shipping a page stalls.
        assert_eq!(
            check_generation_budget(0, 30_001, 10, 20_000, 30_000, 5_000),
            Some(GenerationBudgetExceeded::NoNewPage)
        );
    }

    #[test]
    fn long_documents_that_keep_shipping_pages_never_stall() {
        let mut progress = PageProgress::new();
        progress.restart(0);
        // 110 pages at 200 ms each, then a second pass after a rerun.
        for page in 1..=110 {
            let now = page as i64 * 200;
            assert_eq!(progress.stalled_ms(page, now), 0);
        }
        assert_eq!(progress.stalled_ms(110, 22_000 + 29_000), 29_000);
        progress.restart(51_000);
        for page in 1..=110 {
            let now = 51_000 + page as i64 * 200;
            let stalled = progress.stalled_ms(page, now);
            assert_eq!(
                check_generation_budget(0, stalled, page, 20_000, 30_000, 5_000),
                None
            );
        }
        // Nothing new for longer than the limit is a stall.
        let stalled = progress.stalled_ms(110, 51_000 + 22_000 + 30_001);
        assert_eq!(
            check_generation_budget(0, stalled, 110, 20_000, 30_000, 5_000),
            Some(GenerationBudgetExceeded::NoNewPage)
        );
    }

    #[test]
    fn a_conversion_of_figures_is_no_stall_and_a_loop_behind_it_is() {
        let mut progress = PageProgress::new();
        progress.restart(0);
        let verdict = |progress: &mut PageProgress, now| {
            let stalled = progress.stalled_ms(3, now);
            check_generation_budget(0, stalled, 3, 20_000, 30_000, 5_000)
        };
        assert_eq!(verdict(&mut progress, 1_000), None);
        progress.leave_out(40_000);
        assert_eq!(verdict(&mut progress, 41_500), None);
        progress.leave_out(40_000);
        assert_eq!(verdict(&mut progress, 111_000), None);
        assert_eq!(verdict(&mut progress, 111_001), Some(GenerationBudgetExceeded::NoNewPage));
    }

    #[test]
    fn intermediate_publications_back_off_with_conversion_cost() {
        assert_eq!(intermediate_publish_interval_ms(350, 6), 350);
        assert_eq!(intermediate_publish_interval_ms(350, 254), 1_016);
    }

    const KEYS_BST: &str = r#"ENTRY {title} {} {} FUNCTION {out} { cite$ " " * title * write$ newline$ } READ ITERATE {out}"#;

    #[test]
    fn bib_values_collapse_white_space_like_bibtex() {
        let (entries, warnings) = parse_bib(
            "@string{j = \"Journal\n  of  Things\"}\n@inproceedings{bert,\n  author = \"Devlin, Jacob  and\n      Chang, Ming-Wei\",\n  title = \"  Lead  \" # { trail } # \"x\",\n  journal = j,\n}",
        );
        assert!(warnings.is_empty(), "{warnings:?}");
        let authors = names(field(&entries[0], "author"));
        assert_eq!(authors.len(), 2);
        assert_eq!(authors[1].family, "Chang");
        assert_eq!(authors[1].given, "Ming-Wei");
        assert_eq!(field(&entries[0], "title"), "Lead trail x");
        assert_eq!(field(&entries[0], "journal"), "Journal of Things");
    }

    #[test]
    fn included_aux_files_are_read_where_they_are_met() {
        let data: BTreeMap<&str, &str> = BTreeMap::from([
            (
                "main.aux",
                r"\citation{front}\@input{one.aux}\@input{two.aux}\citation{back}\bibdata{refs}\bibstyle{keys}",
            ),
            ("one.aux", r"\citation{aaa}\@input{nested.aux}"),
            ("nested.aux", r"\citation{ccc}\@input{main.aux}"),
            ("two.aux", r"\citation{bbb}"),
            (
                "refs.bib",
                "@misc{aaa,title={A}} @misc{bbb,title={B}} @misc{ccc,title={C}} @misc{front,title={F}} @misc{back,title={Z}}",
            ),
            ("keys.bst", KEYS_BST),
        ]);
        let prepared =
            prepare_from_controls("main.tex", |path| data.get(path).map(|s| s.to_string()));
        assert_eq!(
            prepared.files["main.bbl"],
            "front F\naaa A\nccc C\nbbb B\nback Z\n"
        );
    }

    #[test]
    fn bibtex_databases_are_searched_in_the_tex_tree() {
        assert!(searched_in_tex_tree("IEEEabrv.bib"));
        assert!(searched_in_tex_tree("IEEEtran.bst"));
        assert!(searched_in_tex_tree("biblatex.sty"));
        assert!(searched_in_tex_tree("gind.ist"));
        assert!(!searched_in_tex_tree("main.aux"));
        assert!(!searched_in_tex_tree("chapter.tex"));
    }

    #[test]
    fn biblatex_months_are_known_by_three_letters() {
        for (month, expected) in [
            ("jul", "7"), ("{jul}", "7"), ("{July--August}", "7"), ("{SEPT.}", "9"), ("{mayor}", "5"), ("{ Dec 3}", "12"),
            ("{7}", "7"), ("{07}", "07"), ("{3 July}", "3 July"), ("{{July}}", "{July}"), ("{märz}", "märz"),
            ("{ma}", "ma"), ("{Spring}", "Spring"), ("jul # \"/\" # aug", "7/8"), ("\"15~\" # jan", "15~1"),
        ] {
            let bib = format!("@article{{a, title={{A}}, month={month}, note={{July}}}}");
            let bbl = biber_section("", "<bcf:citekey order=\"1\">a</bcf:citekey>", "", &bib).files["main.bbl"].clone();
            assert!(bbl.contains(&format!("\\field{{month}}{{{expected}}}")), "{month}: {bbl}");
            assert!(bbl.contains("\\field{note}{July}"), "{month}: {bbl}");
            let bst = "ENTRY {month} {} {} FUNCTION {out} { month write$ newline$ } READ ITERATE {out}";
            let bibtex = prepare_from_controls("main.tex", |path| match path {
                "main.aux" => Some("\\citation{a}\\bibdata{refs}\\bibstyle{month}".into()),
                "refs.bib" => Some("@article{a, month={jul}}".into()),
                "month.bst" => Some(bst.into()),
                _ => None,
            });
            assert_eq!(bibtex.files["main.bbl"], "jul\n");
        }
    }

    #[test]
    fn a_star_puts_the_rest_of_the_database_at_its_place() {
        let bib = "@article{a, title={A}, ids={old}}\n@article{b, title={B}}\n@article{c, title={C}}\n@article{B, title={Again}}\n@article{d, title={D}}\n";
        let bibtex = |citations: &str| {
            let aux = format!("{citations}\\bibdata{{refs}}\\bibstyle{{keys}}");
            let p = prepare_from_controls("main.tex", |path| match path {
                "main.aux" => Some(aux.clone()),
                "refs.bib" => Some(bib.into()),
                "keys.bst" => Some(KEYS_BST.into()),
                _ => None,
            });
            assert!(p.warnings.is_empty(), "{:?}", p.warnings);
            p.files["main.bbl"].lines().filter_map(|line| line.split(' ').next()).collect::<String>()
        };
        assert_eq!(bibtex(r"\citation{*}\citation{c}\citation{a}"), "abcd");
        assert_eq!(bibtex(r"\citation{d}\citation{*}\citation{B}\citation{*}"), "daBc");
        assert_eq!(bibtex(r"\citation{c,a}\citation{*}"), "cabd");
        assert_eq!(bibtex(r"\citation{*}\citation{C}\citation{c}"), "abCd");

        let biber = |sorting: &str, keys: &[&str]| {
            let cites = keys.iter().enumerate().map(|(i, key)| format!(r#"<bcf:citekey order="{}">{key}</bcf:citekey>"#, i + 1)).collect::<String>();
            let lists = format!(
                r#"<bcf:sortingtemplate name="none"><bcf:sort order="1"><bcf:sortitem order="1">citeorder</bcf:sortitem></bcf:sort></bcf:sortingtemplate><bcf:sortingtemplate name="cited"><bcf:sort order="1"><bcf:sortitem order="1">year</bcf:sortitem></bcf:sort><bcf:sort order="2"><bcf:sortitem order="1">citeorder</bcf:sortitem></bcf:sort></bcf:sortingtemplate><bcf:datalist section="0" name="{sorting}/global//global/global" type="entry" sortingtemplatename="{sorting}"/>"#
            );
            let p = biber_section("", &cites, &lists, bib);
            assert!(p.warnings.is_empty(), "{:?}", p.warnings);
            let bbl = &p.files["main.bbl"];
            assert_eq!(bbl.contains("\\keyalias{old}{a}"), true, "{bbl}");
            bbl.split("\\entry{").skip(1).filter_map(|entry| entry.split('}').next()).collect::<String>()
        };
        for sorting in ["none", "cited"] {
            assert_eq!(biber(sorting, &["*", "c", "a"]), "abcBd", "{sorting}");
            assert_eq!(biber(sorting, &["d", "*", "b"]), "dabcB", "{sorting}");
            assert_eq!(biber(sorting, &["d", "c", "*"]), "dcabB", "{sorting}");
            // Behind a reference section the document goes on in a second node.
            assert_eq!(biber(sorting, &["*", "c", r#"d</bcf:citekey></bcf:section><bcf:section number="0"><bcf:citekey order="4">a</bcf:citekey><bcf:citekey order="5">*"#]), "cdabB", "{sorting}");
        }
    }

    #[test]
    fn bibtex_keys_keep_parentheses_ignore_case_and_keep_the_first_entry() {
        let data: BTreeMap<&str, &str> = BTreeMap::from([
            (
                "main.aux",
                r"\citation{10.1016/S0022-0000(05)80063-7}\citation{Smith2001}\citation{x}\bibdata{refs}\bibstyle{keys}",
            ),
            (
                "refs.bib",
                "@article{10.1016/S0022-0000(05)80063-7, title={Doi}}\n@article{smith2001, title={Smith}}\n@article{x, title={First}}\n@article{X, title={Second}}\n",
            ),
            ("keys.bst", KEYS_BST),
        ]);
        let prepared =
            prepare_from_controls("main.tex", |path| data.get(path).map(|s| s.to_string()));
        assert_eq!(
            prepared.files["main.bbl"],
            "10.1016/S0022-0000(05)80063-7 Doi\nSmith2001 Smith\nx First\n"
        );
        assert!(prepared.warnings.is_empty(), "{:?}", prepared.warnings);
    }

    #[test]
    fn bibtex_crossref_names_the_parent_by_its_database_key() {
        let data: BTreeMap<&str, &str> = BTreeMap::from([
            ("main.aux", r"\citation{p}\citation{q}\bibdata{refs}\bibstyle{parents}"),
            (
                "refs.bib",
                "@inproceedings{p, crossref={Conf}} @inproceedings{q, crossref={conf}} @proceedings{conf, title={Proc}}",
            ),
            (
                "parents.bst",
                r#"ENTRY {crossref title} {} {} FUNCTION {out} { cite$ write$ crossref empty$ 'skip$ { " " write$ crossref write$ } if$ " " write$ title write$ newline$ } READ ITERATE {out}"#,
            ),
        ]);
        let prepared =
            prepare_from_controls("main.tex", |path| data.get(path).map(|s| s.to_string()));
        assert_eq!(prepared.files["main.bbl"], "p conf Proc\nq conf Proc\nconf Proc\n");
    }

    #[test]
    fn biber_keys_are_exact_and_keep_the_first_entry() {
        let source = r"\usepackage{biblatex}\addbibresource{refs.bib}\cite{x,smith2001}";
        let bib = "@article{x,title={First}} @article{x,title={Second}} @article{Smith2001,title={S}}";
        let p = prepare("main.tex", |path| match path {
            "main.tex" => Some(source.into()),
            "refs.bib" => Some(bib.into()),
            _ => None,
        });
        let bbl = &p.files["main.bbl"];
        assert!(bbl.contains("\\field{title}{First}"), "{bbl}");
        assert!(!bbl.contains("Second"), "{bbl}");
        assert!(!bbl.contains("\\entry{Smith2001}"), "{bbl}");
        assert!(p
            .warnings
            .contains(&"Citation 'smith2001' has no bibliography entry".to_string()));
    }

    #[test]
    fn biblatex_initials_of_hyphenated_names() {
        assert_eq!(initials("Ming-Wei"), "M\\bibinithyphendelim W\\bibinitperiod");
        assert_eq!(initials(r"{\'E}mile"), r"{\'E}\bibinitperiod");
        assert_eq!(
            initials("Jean-Paul Pierre"),
            "J\\bibinithyphendelim P\\bibinitperiod\\bibinitdelim P\\bibinitperiod"
        );
    }

    #[test]
    fn a_bib_file_that_is_not_utf8_keeps_its_bytes() {
        let dir = std::env::temp_dir().join(format!("pitex-aux-latin1-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let bib = dir.join("refs.bib");
        let tex = dir.join("refs.tex");
        std::fs::write(&bib, b"@misc{a, title={Caf\xe9 \xc3\xa9}}").unwrap();
        std::fs::write(&tex, b"Caf\xe9").unwrap();
        let database = read_regular_file_bounded(&bib, 0, 1024).unwrap();
        assert_eq!(read_regular_file_bounded(&tex, 0, 1024), None);
        std::fs::remove_dir_all(&dir).unwrap();

        let bibtex = BTreeMap::from([
            ("main.aux", r"\citation{a}\bibdata{refs}\bibstyle{keys}".to_string()),
            ("refs.bib", database.clone()),
            ("keys.bst", KEYS_BST.to_string()),
        ]);
        let p = prepare_from_controls("main.tex", |path| bibtex.get(path).cloned());
        assert_eq!(file_bytes(&p.files["main.bbl"]), b"a Caf\xe9 \xc3\xa9\n");
        let p = prepare("main.tex", |path| match path {
            "main.tex" => Some(r"\usepackage{biblatex}\addbibresource{refs.bib}\cite{a}".into()),
            "refs.bib" => Some(database.clone()),
            _ => None,
        });
        assert!(p.files["main.bbl"].contains("\\field{title}{Café é}"), "{}", p.files["main.bbl"]);
    }

    #[test]
    fn biblatex_crossref_inherits_titles_by_entry_type() {
        let source = r"\usepackage{biblatex}\addbibresource{refs.bib}\cite{p}";
        let bib = "@inproceedings{p, title={Paper}, crossref={conf}} @proceedings{conf, title={Proceedings}, shorttitle={Pr}, year=2010}";
        let p = prepare("main.tex", |path| match path {
            "main.tex" => Some(source.into()),
            "refs.bib" => Some(bib.into()),
            _ => None,
        });
        let bbl = &p.files["main.bbl"];
        assert!(bbl.contains("\\field{booktitle}{Proceedings}"), "{bbl}");
        assert!(bbl.contains("\\field{title}{Paper}"), "{bbl}");
        assert!(bbl.contains("\\field{year}{2010}"), "{bbl}");
        assert!(!bbl.contains("shorttitle"), "{bbl}");
    }

    #[test]
    fn biblatex_alpha_labels_date_ranges_and_id_aliases_follow_biber() {
        let source = r"\usepackage[style=alphabetic]{biblatex}\addbibresource{refs.bib}\cite{four,oldkey,range,open}";
        let bib = "@article{four, author={Ann Alpha and Bob Beta and Carl Gamma and Dan Delta}, title={Four}, year=2001}\n@article{newkey, ids={oldkey}, author={A Author}, title={Aliased}, date={2001}}\n@article{range, author={B Author}, title={Range}, date={2019/2020-05}}\n@article{open, author={C Author}, title={Open}, date={2015/..}}";
        let p = prepare("main.tex", |path| match path {
            "main.tex" => Some(source.into()),
            "refs.bib" => Some(bib.into()),
            _ => None,
        });
        let bbl = &p.files["main.bbl"];
        assert!(bbl.contains("\\field{labelalpha}{Alp+01}"), "{bbl}");
        assert!(bbl.contains("\\entry{newkey}"), "{bbl}");
        assert!(bbl.contains("\\keyalias{oldkey}{newkey}\n\\endrefsection"), "{bbl}");
        assert!(bbl.contains("\\field{endmonth}{5}\n\\field{endyear}{2020}\n"), "{bbl}");
        assert!(bbl.contains("\\field{labelalpha}{Aut19}"), "{bbl}");
        assert!(bbl.contains("\\field{endyear}{}\n"), "{bbl}");
        assert!(p.warnings.is_empty(), "{:?}", p.warnings);
    }

    #[test]
    fn controlled_alpha_labels_cut_long_name_lists() {
        let root = bibliography_control::xml(r#"<bcf:controlfile><bcf:options component="biblatex" type="global"><bcf:option type="singlevalued"><bcf:key>maxalphanames</bcf:key><bcf:value>3</bcf:value></bcf:option><bcf:option type="singlevalued"><bcf:key>minalphanames</bcf:key><bcf:value>1</bcf:value></bcf:option><bcf:option type="singlevalued"><bcf:key>alphaothers</bcf:key><bcf:value>+</bcf:value></bcf:option></bcf:options><bcf:datamodel><bcf:fields><bcf:field>shorthand</bcf:field><bcf:field>label</bcf:field></bcf:fields></bcf:datamodel><bcf:labelalphatemplate type="global"><bcf:labelelement order="1"><bcf:labelpart final="1">shorthand</bcf:labelpart><bcf:labelpart>label</bcf:labelpart><bcf:labelpart substring_width="3" substring_side="left" ifnames="1">labelname</bcf:labelpart><bcf:labelpart substring_width="1" substring_side="left">labelname</bcf:labelpart></bcf:labelelement><bcf:labelelement order="2"><bcf:labelpart substring_width="2" substring_side="right">year</bcf:labelpart></bcf:labelelement></bcf:labelalphatemplate></bcf:controlfile>"#).unwrap();
        let entry = |authors: &str, year: &str| Entry {
            kind: "article".into(),
            key: "k".into(),
            fields: BTreeMap::from([
                ("author".to_string(), authors.to_string()),
                ("year".to_string(), year.to_string()),
            ]),
        };
        let mut warnings = Vec::new();
        assert_eq!(
            bibliography_control::alpha_label(
                &entry("Ann Alpha and Bob Beta and Carl Gamma and Dan Delta", "2001"),
                &root,
                None,
                "",
                "alphaothers",
                &mut warnings
            ),
            "Alp+01"
        );
        assert_eq!(
            bibliography_control::alpha_label(&entry("Ann Alpha and Bob Beta", "2003"), &root, None, "", "alphaothers", &mut warnings),
            "AB03"
        );
        // Without useprefix the "de la" prefix stays out of the label.
        assert_eq!(
            bibliography_control::alpha_label(&entry("de la Fontaine, Jean", "2003"), &root, None, "", "alphaothers", &mut warnings),
            "Fon03"
        );
        assert!(warnings.is_empty(), "{warnings:?}");
    }

    /// The fields of a data model for the names it declares, as biblatex writes them.
    fn data_model() -> String {
        [
            (r#"fieldtype="list" datatype="name""#, "author shortauthor editor translator bookauthor sortname"),
            (r#"fieldtype="list" datatype="literal""#, "publisher location"),
            (r#"fieldtype="field" datatype="literal""#, "title shorttitle subtitle titleaddon maintitle booktitle note addendum relatedtype relatedstring usera userb userc userd usere userf verba lista journaltitle type volume number shorthand label month gender extradate annotation"),
            (r#"fieldtype="field" datatype="literal" skip_output="true""#, "sorttitle sortkey presort"),
            (r#"fieldtype="field" datatype="datepart""#, "year day endyear endmonth endday eventyear eventmonth eventday eventendyear eventendmonth eventendday"),
            (r#"fieldtype="field" datatype="date" skip_output="true""#, "date origdate eventdate urldate"),
            (r#"fieldtype="field" datatype="range""#, "pages"),
            (r#"fieldtype="field" datatype="uri""#, "url"),
            (r#"fieldtype="field" format="xsv" datatype="keyword""#, "keywords"),
            (r#"fieldtype="field" format="xsv" datatype="entrykey""#, "related entryset"),
            (r#"fieldtype="field" format="xsv" datatype="option" skip_output="true""#, "options relatedoptions ids xdata"),
            (r#"fieldtype="field" datatype="entrykey""#, "crossref xref"),
        ]
        .iter()
        .flat_map(|(kind, names)| names.split(' ').map(move |name| format!("<bcf:field {kind}>{name}</bcf:field>")))
        .collect()
    }
    /// The .bbl and the warnings for `bib` with the control file biblatex
    /// writes for authoryear. `options` replace the global ones, `extra` adds
    /// elements. The expected values below come from Biber 2.19.
    #[cfg(pitex_native_icu)]
    fn biber(options: &[(&str, &str)], extra: &str, bib: &str) -> (String, Vec<String>) {
        let mut values = BTreeMap::from([
            ("alphaothers", "+"),
            ("labelalpha", "0"),
            ("labeldateparts", "1"),
            ("maxalphanames", "3"),
            ("minalphanames", "1"),
            ("maxcitenames", "3"),
            ("mincitenames", "1"),
            ("maxsortnames", "3"),
            ("minsortnames", "1"),
            ("sortalphaothers", "+"),
            ("sorting", "nyt"),
            ("uniquelist", "true"),
            ("uniquename", "full"),
        ]);
        values.extend(options.iter().copied());
        let sorting = values.remove("sorting").unwrap();
        let options = values
            .iter()
            .map(|(key, value)| format!("<bcf:option type=\"singlevalued\"><bcf:key>{key}</bcf:key><bcf:value>{value}</bcf:value></bcf:option>"))
            .collect::<String>();
        let fields = data_model();
        let bcf = format!(
            r#"<bcf:controlfile><bcf:options component="biblatex" type="global">{options}</bcf:options>
<bcf:optionscope type="ENTRY"><bcf:option datatype="boolean" backendout="1">skipbib</bcf:option><bcf:option datatype="boolean" backendout="1">skiplab</bcf:option><bcf:option datatype="boolean" backendout="1">useauthor</bcf:option><bcf:option datatype="boolean" backendout="1">useprefix</bcf:option><bcf:option datatype="integer" backendout="1" backendin="maxcitenames,maxsortnames">maxnames</bcf:option><bcf:option datatype="integer" backendout="1">maxcitenames</bcf:option><bcf:option datatype="integer" backendout="1">maxsortnames</bcf:option></bcf:optionscope>
<bcf:datamodel><bcf:fields>{fields}</bcf:fields></bcf:datamodel>
<bcf:labelalphatemplate type="global"><bcf:labelelement order="1"><bcf:labelpart final="1">shorthand</bcf:labelpart><bcf:labelpart>label</bcf:labelpart><bcf:labelpart substring_width="3" substring_side="left" ifnames="1">labelname</bcf:labelpart><bcf:labelpart substring_width="1" substring_side="left">labelname</bcf:labelpart></bcf:labelelement><bcf:labelelement order="2"><bcf:labelpart substring_width="2" substring_side="right">year</bcf:labelpart></bcf:labelelement></bcf:labelalphatemplate>
<bcf:sortingnamekeytemplate name="global" visibility="sort"><bcf:keypart order="1"><bcf:part type="namepart" order="1" use="1">prefix</bcf:part><bcf:part type="namepart" order="2">family</bcf:part></bcf:keypart><bcf:keypart order="2"><bcf:part type="namepart" order="1">given</bcf:part></bcf:keypart><bcf:keypart order="3"><bcf:part type="namepart" order="1">suffix</bcf:part></bcf:keypart><bcf:keypart order="4"><bcf:part type="namepart" order="1" use="0">prefix</bcf:part></bcf:keypart></bcf:sortingnamekeytemplate>
<bcf:sortingtemplate name="anyt"><bcf:sort order="1"><bcf:sortitem order="1">labelalpha</bcf:sortitem></bcf:sort><bcf:sort order="2"><bcf:sortitem order="1">author</bcf:sortitem></bcf:sort></bcf:sortingtemplate>
<bcf:sortingtemplate name="nyt"><bcf:sort order="1"><bcf:sortitem order="1">author</bcf:sortitem><bcf:sortitem order="2">editor</bcf:sortitem><bcf:sortitem order="3">title</bcf:sortitem></bcf:sort><bcf:sort order="2"><bcf:sortitem order="1">year</bcf:sortitem></bcf:sort><bcf:sort order="3"><bcf:sortitem order="1">title</bcf:sortitem></bcf:sort></bcf:sortingtemplate>
{extra}<bcf:bibdata section="0"><bcf:datasource type="file" datatype="bibtex">refs.bib</bcf:datasource></bcf:bibdata><bcf:section number="0"><bcf:citekey order="0" nocite="1">*</bcf:citekey></bcf:section>
<bcf:datalist section="0" name="{sorting}/global//global/global" type="entry" sortingtemplatename="{sorting}" sortingnamekeytemplatename="global" uniquenametemplatename="global"/></bcf:controlfile>"#
        );
        let prepared = prepare_from_controls("main.tex", |path| match path {
            "main.bcf" => Some(bcf.clone()),
            "refs.bib" => Some(bib.into()),
            _ => None,
        });
        (prepared.files["main.bbl"].clone(), prepared.warnings)
    }
    #[cfg(pitex_native_icu)]
    fn entry_keys(bbl: &str) -> Vec<&str> {
        bbl.split("\\entry{").skip(1).filter_map(|entry| entry.split('}').next()).collect()
    }
    #[cfg(pitex_native_icu)]
    fn entry_text<'a>(bbl: &'a str, key: &str) -> &'a str {
        let entry = &bbl[bbl.find(&format!("\\entry{{{key}}}")).unwrap()..];
        &entry[..entry.find("\\endentry").unwrap()]
    }

    const TEX_NAMES: [&str; 14] = [
        r"{\v S}ime Lee",
        r"{\c C}elik, Ahmet",
        r"{\O}ksendal, Bernt",
        r"{Abbott}, B.~P.",
        r"Fran{\c c}ois Chollet",
        r"Paul Erd{\H o}s",
        r"{\'A}lvarez, Jos{\'e}",
        r"\'Alvarez, Jos\'e",
        r"{World Health Organization}",
        r"{\relax Ch}ristos Papadimitriou",
        r"John {Van Dyke}",
        r"bell hooks and others",
        r"al-Khalili, Jim",
        r"d'Inverno, Ray and Hinton, Geoffrey {E.}",
    ];
    fn assert_balanced(bbl: &str) {
        for name in bbl.lines() {
            let mut depth = 0;
            for c in name.replace("\\{", "").replace("\\}", "").chars() {
                depth += i32::from(c == '{') - i32::from(c == '}');
            }
            // A name opens on one line and closes on another; a value never does.
            assert!(depth == 0 || name.ends_with("{%") || name.ends_with("}%") || name == "}", "{name}");
        }
        for (_, value) in bbl.match_indices("sortinit}").map(|(at, _)| bbl.split_at(at + 9)) {
            assert!(!value.starts_with("{{}") && !value.starts_with("{\\}"), "{}", &value[..20]);
        }
    }

    #[test]
    fn tex_names_leave_balanced_biblatex_names_before_the_control_file() {
        let bib = TEX_NAMES
            .iter()
            .enumerate()
            .map(|(i, name)| format!("@article{{k{i}, author={{{name}}}, title={{T}}, year=2001}}\n"))
            .collect::<String>();
        let p = prepare("main.tex", |path| match path {
            "main.tex" => Some(r"\usepackage{biblatex}\addbibresource{refs.bib}\nocite{*}".into()),
            "refs.bib" => Some(bib.clone()),
            _ => None,
        });
        let bbl = &p.files["main.bbl"];
        assert_balanced(bbl);
        assert!(bbl.contains(r"given={{\v S}ime},"), "{bbl}");
        assert!(bbl.contains(r"giveni={{\v S}\bibinitperiod}"), "{bbl}");
        assert!(bbl.contains(r"family={Erd{\H o}s},"), "{bbl}");
    }

    #[test]
    #[cfg(pitex_native_icu)]
    fn tex_names_follow_biber() {
        let bib = TEX_NAMES
            .iter()
            .enumerate()
            .map(|(i, name)| format!("@article{{k{i}, author={{{name}}}, title={{T}}, year=2001}}\n"))
            .collect::<String>();
        let (bbl, warnings) = biber(&[], "", &bib);
        assert_balanced(&bbl);
        for (key, expected) in [
            ("k0", r"family={Lee},|familyi={L\bibinitperiod},|given={Šime},|giveni={Š\bibinitperiod},|\field{sortinit}{L}"),
            ("k1", r"family={Çelik},|familyi={Ç\bibinitperiod},|given={Ahmet},|\field{sortinit}{Ç}"),
            ("k2", r"family={{Ø}ksendal},|familyi={Ø\bibinitperiod},|\field{sortinit}{Ø}"),
            ("k3", r"family={{Abbott}},|familyi={A\bibinitperiod},|given={B.\bibnamedelimi P.},|giveni={B\bibinitperiod\bibinitdelim P\bibinitperiod},|\field{sortinit}{A}"),
            ("k4", r"family={Chollet},|given={François},|giveni={F\bibinitperiod},"),
            ("k5", r"family={Erdős},|given={Paul},|giveni={P\bibinitperiod},"),
            ("k6", r"family={Álvarez},|familyi={Á\bibinitperiod},|given={José},|\field{sortinit}{Á}"),
            ("k7", r"family={Álvarez},|familyi={Á\bibinitperiod},|given={José},|\field{sortinit}{Á}"),
            ("k8", r"family={{World Health Organization}},|familyi={W\bibinitperiod}}}%|\field{sortinit}{W}"),
            ("k9", r"family={Papadimitriou},|giveni={C\bibinitperiod},"),
            ("k10", r"family={{Van Dyke}},|familyi={V\bibinitperiod},|given={John},"),
            ("k11", r"\name{author}{1}{|\true{moreauthor}|\true{morelabelname}|family={hooks},|prefix={bell},|prefixi={b\bibinitperiod},|\field{sortinit}{h}"),
            ("k12", r"family={al-Khalili},|familyi={K\bibinitperiod},|given={Jim},|\field{sortinit}{K}"),
            ("k13", r"\name{author}{2}{|family={d'Inverno},|familyi={d\bibinitperiod},|given={Geoffrey\bibnamedelima {E.}},|giveni={G\bibinitperiod\bibinitdelim E\bibinitperiod},|\field{sortinit}{d}"),
        ] {
            let entry = entry_text(&bbl, key);
            for part in expected.split('|') {
                assert!(entry.contains(part), "{part} not in {entry}");
            }
        }
        assert!(!bbl.contains("others}"), "{bbl}");
        assert!(warnings.is_empty(), "{warnings:?}");
    }

    #[test]
    #[cfg(pitex_native_icu)]
    fn odd_names_leave_a_balanced_list() {
        let bib = format!(
            r"@article{{a, author={{{{}}}}, title={{A}}, year=2001}}
            @article{{b, author={{Smith, {{}} and {{NASA}} and {{}}}}, title={{B}}, year=2001}}
            @article{{c, author={{Knuth, D.\ E. and J.\ K. Garc\'\i a}}, title={{C}}, year=2001}}
            @article{{d, author={{{}}}, title={{D}}, year=2001}}
            @article{{e, author={{{}}}, title={{E}}, year=2001}}",
            // One pasted "name" for a whole collaboration, and accents nobody can nest.
            "Smith A.; ".repeat(7000),
            r"\'{".repeat(40) + "x" + &"}".repeat(40),
        );
        let (bbl, _) = biber(&[], "", &bib);
        assert_balanced(&bbl);
        assert_eq!(entry_keys(&bbl).len(), 5);
        assert_eq!(entry_keys(&bbl)[0], "a");
        for part in [r"given={D.\bibnamedelimi E.}", r"given={J.\bibnamedelimi K.}", "family={García}"] {
            assert!(entry_text(&bbl, "c").contains(part), "{bbl}");
        }
        // Accents that stay commands end no word either.
        let latin = r#"<bcf:options component="biber" type="global"><bcf:option type="singlevalued"><bcf:key>output_encoding</bcf:key><bcf:value>latin1</bcf:value></bcf:option></bcf:options>"#;
        let (bbl, _) = biber(&[], latin, r"@article{a, author={Mu\~noz, \v Zo\'e and \O ksendal, B.}, title={A}, year=2001}");
        for part in [r"family={Mu\~{n}oz}", r"familyi={M\bibinitperiod}", r"given={\v{Z}o\'{e}}", r"giveni={\v{Z}\bibinitperiod}", r"family={\O{}ksendal}"] {
            assert!(bbl.contains(part), "{part} not in {bbl}");
        }
    }

    #[test]
    #[cfg(pitex_native_icu)]
    fn the_list_is_written_in_the_encoding_of_the_document() {
        let bibliography = |output: &str, input: &str, source: &str, bib: &[u8]| {
            let option = |key: &str, value: &str| format!(r#"<bcf:option type="singlevalued"><bcf:key>{key}</bcf:key><bcf:value>{value}</bcf:value></bcf:option>"#);
            let bcf = format!(
                r#"<bcf:controlfile><bcf:options component="biber" type="global">{}{}</bcf:options><bcf:bibdata section="0"><bcf:datasource type="file" datatype="bibtex"{source}>refs.bib</bcf:datasource></bcf:bibdata><bcf:section number="0"><bcf:citekey>*</bcf:citekey></bcf:section></bcf:controlfile>"#,
                option("output_encoding", output), option("input_encoding", input)
            );
            let p = prepare_from_controls("main.tex", |path| match path {
                "main.bcf" => Some(bcf.clone()),
                "refs.bib" => Some(bib_text(bib)),
                _ => None,
            });
            assert!(p.warnings.is_empty(), "{:?}", p.warnings);
            file_bytes(&p.files["main.bbl"])
        };
        let has = |bbl: &[u8], title: &[u8]| {
            let field = [b"\\field{title}{", title, b"}\n"].concat();
            assert!(bbl.windows(field.len()).any(|text| text == field), "{:?} in {}", String::from_utf8_lossy(title), String::from_utf8_lossy(bbl));
        };
        // One letter that the encoding lacks makes commands of all in its entry.
        let bib = "@book{a, title={Caf\\'e \u{a7}5}} @book{b, title={\u{160}\u{ed}n \u{2013} \u{201c}x\u{201d}\u{2020} \u{e6}\u{df} \u{1ed9} \u{d55c}}}";
        for (name, cafe) in [("latin1", b"Caf\xe9 \xa75".as_slice()), ("latin9", b"Caf\xe9 \xa75"), ("applemac", b"Caf\x8e \xa45"), ("cp850", b"Caf\x82 \xf55"), ("utf8", "Café §5".as_bytes())] {
            let bbl = bibliography(name, "utf8", "", bib.as_bytes());
            has(&bbl, cafe);
            has(&bbl, if name == "utf8" { "Šín – “x”† æß ộ 한".as_bytes() } else { br#"\v{S}\'{\i}n -- \textquotedblleft{}x\textquotedblright{}{$\dag$} \ae{}\ss{} \^{\d{o}} \x{d55c}"# });
        }
        has(&bibliography("ascii", "utf8", "", bib.as_bytes()), br"Caf\'{e} {$\S$}5");
        // The database is read in its own encoding.
        has(&bibliography("utf8", "cp1251", "", b"@book{a, title={\xcc\xe8\xf0}}"), "Мир".as_bytes());
        has(&bibliography("cp1251", "cp1251", "", b"@book{a, title={\xcc\xe8\xf0}}"), b"\xcc\xe8\xf0");
        has(&bibliography("ansinew", "utf8", r#" encoding="latin2""#, b"@book{a, title={\xb9\xe1}}"), b"\x9a\xe1");
        has(&bibliography("gbk", "gbk", "", b"@book{a, title={\xce\xc4}}"), b"\xce\xc4");
        // A name that no encoding has leaves plain TeX.
        has(&bibliography("nothing", "utf8", "", bib.as_bytes()), br"Caf\'{e} {$\S$}5");
    }

    #[test]
    fn commands_for_signs_and_dashes_become_characters() {
        for (text, read) in [
            (r"\pounds 5 \S~4, \textendash{} \copyright", "£5 §~4, –{} ©"),
            (r"Dor\-ma\--Stür a\---b \--, \----x", r"Dor\-ma–Stür a—b \--, \----x"),
            (r"\TeX\ is \o\ x \S\ 5", r"\TeX{} is ø x §{} 5"),
            (r"\dagger \dots \textbar \&", r"\dagger \dots \textbar \&"),
            (r"\c s \textcommabelow{s} \h{a} \G{a}", "ş ș ả ȁ"),
        ] {
            if cfg!(pitex_native_icu) || !text.contains("comma") {
                assert_eq!(decode_accents(text), read, "{text}");
            }
        }
    }

    #[test]
    #[cfg(pitex_native_icu)]
    fn labels_tell_names_lists_and_dates_apart() {
        let bib = "@article{a, author={Smith, John}, title={A}, year=2001}
            @article{b, author={Smith, Jane}, title={B}, year=2001}
            @article{c, author={Smith, Adam}, title={C}, year=2001}
            @article{d, author={Kim, A. and Lee, B. and Park, C. and Choi, D.}, title={D}, year=2001}
            @article{e, author={Kim, A. and Lee, B. and Park, C. and Jung, E.}, title={E}, year=2001}
            @article{f, author={Doe, Ann}, title={F}, year=2001}
            @article{g, author={Doe, Ann}, title={G}, year=2001}
            @misc{h, title={H}, year=2001}
            @misc{i, title={I}, year=2001}
            @misc{j, author={Doe, Ann}, title={J}}";
        let (bbl, _) = biber(&[("singletitle", "1")], "", bib);
        assert_eq!(entry_keys(&bbl), ["f", "g", "j", "h", "i", "d", "e", "c", "b", "a"]);
        for (keys, present, absent) in [
            ("a b", r"{{un=2,uniquepart=given,|givenun=2|\true{singletitle}", r"\field{extradate}"),
            ("c", r"{{un=1,uniquepart=given,|givenun=1", r"\field{extradate}"),
            ("d e", r"\name{author}{4}{ul=4}{%|{{un=0,uniquepart=base,|\true{singletitle}", r"\field{extradate}"),
            ("f", r"{{un=0,uniquepart=base,|\field{extradate}{1}|\field{labelnamesource}{author}", r"\true{singletitle}"),
            ("g", r"\field{extradate}{2}|\field{labeldatesource}{}", r"\true{singletitle}"),
            // Entries without names get no letter and no label name.
            ("h i", r"\field{labeltitlesource}{title}", r"\field{extradate}|labelnamesource"),
            ("j", r"\field{labeldatesource}{nodate}", r"\field{extradate}"),
        ] {
            for entry in keys.split(' ').map(|key| entry_text(&bbl, key)) {
                assert!(present.split('|').all(|part| entry.contains(part)), "{present} not in {entry}");
                assert!(absent.split('|').all(|part| !entry.contains(part)), "{absent} in {entry}");
            }
        }
        // The letters count a prefix the same with and without useprefix.
        let (prefixed, _) = biber(&[], "", "@article{a, author={van Dyke, Ann}, title={A}, year=2001}
            @article{b, author={van Dyke, Ann}, title={B}, year=2001, options={useprefix=true}}");
        assert_eq!(prefixed.matches(r"\field{extradate}").count(), 2, "{prefixed}");
        let (bbl, _) = biber(&[("uniquename", "init"), ("uniquelist", "false")], "", bib);
        assert!(!bbl.contains("ul="), "{bbl}");
        assert!(entry_text(&bbl, "a").contains("un=1") && entry_text(&bbl, "d").contains("un=0"), "{bbl}");
    }

    #[test]
    fn name_options_need_a_bbl_format_that_has_them() {
        let document = bibliography_control::xml(r#"<bcf:controlfile><bcf:options component="biblatex" type="global"><bcf:option type="singlevalued"><bcf:key>uniquename</bcf:key><bcf:value>full</bcf:value></bcf:option></bcf:options></bcf:controlfile>"#).unwrap();
        let (entries, _) = parse_bib("@article{a, author={Doe, Ann}} @article{b, author={Doe, Bob}}");
        let labels = bibliography_control::labels(&entries, &document, None, &mut Vec::new());
        for (version, options) in [("3.0", 0), ("3.1", 2), ("3.2", 2), ("3.3", 2)] {
            let mut load = |_: &str| Some(format!("\\def\\blx@bblversion{{{version}}}"));
            let bbl = biblatex_bbl(&entries, &BTreeMap::new(), "nyt", "", &mut load, &document, &bibliography_control::data_model(&document), &labels);
            assert_eq!(bbl.matches("un=1,uniquepart=given,").count(), options, "{version}: {bbl}");
        }
    }

    #[test]
    #[cfg(pitex_native_icu)]
    fn order_follows_the_names_and_labels_that_are_shown() {
        let bib = r"@article{z, author={Smith, A. and Zorn, B. and Ames, C. and Bell, D.}, title={Z}, year=2001}
            @article{y, author={Smith, A. and Zorn, B.}, title={Y}, year=2002}
            @article{x, author={Smith, A.}, title={X}, year=2003}
            @article{w, author={Smith Jones, A.}, title={W}, year=2000}
            @article{v, author={{\'A}lvarez, Jos{\'e}}, title={V}, year=2007}
            @article{u, author={Ames, Zoe}, title={U}, year=2007}";
        let (bbl, _) = biber(&[], "", bib);
        assert_eq!(entry_keys(&bbl), ["v", "u", "x", "y", "z", "w"]);
        let (bbl, _) = biber(&[("sorting", "anyt"), ("labelalpha", "1"), ("labeldateparts", "0")], "", bib);
        assert_eq!(entry_keys(&bbl), ["v", "u", "z", "w", "x", "y"]);
        // Labels take the letter, not the command that writes it.
        assert!(bbl.contains(r"\field{labelalpha}{Álv07}"), "{bbl}");
        // A document in another encoding gets the letter in that encoding.
        let latin = r#"<bcf:options component="biber" type="global"><bcf:option type="singlevalued"><bcf:key>output_encoding</bcf:key><bcf:value>latin1</bcf:value></bcf:option></bcf:options>"#;
        let (bbl, _) = biber(&[], latin, bib);
        assert!(file_bytes(entry_text(&bbl, "v")).windows(16).any(|text| text == b"family={\xc1lvarez}"), "{bbl}");
    }

    #[test]
    #[cfg(pitex_native_icu)]
    fn biber_named_parts_drive_sorting_labels_and_hashes() {
        let (bbl, warnings) = biber(&[("labelalpha", "1"), ("sorting", "anyt")], "",
            "@book{a,author={family=Smith, given=Jane},title={One},year={1998}}
             @book{b,author={Smith, Jane},title={Two},year={1999}}
             @book{c,author={given=Jan, prefix=van, family={Meer}, suffix=Jr.},title={Three},year={2000}}");
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(entry_keys(&bbl), ["c", "a", "b"]);
        let author = entry_text(&bbl, "a");
        assert!(author.contains(r"\field{labelalpha}{Smi98}"), "{author}");
        let hashes = |key| entry_text(&bbl, key).lines().find(|line| line.starts_with(r"\strng{fullhash}")).unwrap();
        assert_eq!(hashes("a"), hashes("b"));
        let entry = entry_text(&bbl, "c");
        for part in ["given={Jan}", "prefix={van}", "family={Meer}", "suffix={Jr.}"] {
            assert!(entry.contains(part), "{part} missing in {entry}");
        }
    }

    #[test]
    #[cfg(pitex_native_icu)]
    fn biber_dates_preserve_era_season_and_clock() {
        let (bbl, _) = biber(&[("labelalpha", "1")], "",
            "@book{a,author={Jane Smith},date={-0044-03-15},eventdate={2018-21/2020-24}}
             @online{b,date={2021-02-03T09:15:06Z},urldate={2021-02-03T00:09:00-03:30}}");
        for (key, fields) in [
            ("a", "{dateera}{bce}|{year}{44}|{month}{3}|{day}{15}|{labelalpha}{Smi44}|{eventyeardivision}{spring}|{eventendyeardivision}{winter}"),
            ("b", r"{dateera}{ce}|{year}{2021}|{day}{3}|{hour}{9}|{minute}{15}|{second}{6}|{timezone}{Z}|{urlhour}{0}|{urltimezone}{-03\bibtzminsep 30}"),
        ] {
            let entry = entry_text(&bbl, key);
            for part in fields.split('|') {
                assert!(entry.contains(&format!("\\field{part}\n")), "{part} missing in {entry}");
            }
        }
        assert!(!bbl.contains(r"\field{eventmonth}"));
    }

    /// R17L-15: the expected fields are what Biber 2.19 writes.
    #[test]
    fn a_range_that_starts_with_unspecified_digits_follows_biber() {
        let decade = "year=1990 dateera=ce endyear=1999 enddateera=ce dateunspecified=yearindecade";
        for (date, expected) in [
            ("199X/2020", decade),
            ("199X/", decade),
            ("199X/..", decade),
            ("199X/199X", decade),
            ("19XX/", "year=1900 dateera=ce endyear=1999 enddateera=ce dateunspecified=yearincentury"),
            ("1999-XX/", "year=1999 dateera=ce month=1 endyear=1999 endmonth=12 enddateera=ce dateunspecified=monthinyear"),
            ("1999-01-XX/", "year=1999 dateera=ce month=1 day=1 endyear=1999 endmonth=1 endday=31 enddateera=ce dateunspecified=dayinmonth"),
            ("1999-XX-XX/2001", "year=1999 dateera=ce month=1 day=1 endyear=1999 endmonth=12 endday=31 enddateera=ce dateunspecified=dayinyear"),
            // A second side is not expanded, and Biber drops it.
            ("1999/200X", "year=1999 dateera=ce"),
        ] {
            let fields = parse_date_field("", date).unwrap_or_default();
            let fields = fields.iter().map(|(name, value)| format!("{name}={value}")).collect::<Vec<_>>();
            assert_eq!(fields.join(" "), expected, "{date}");
        }
        assert!(parse_date_field("", "199X/2020/2021").is_none());
    }

    #[test]
    #[cfg(pitex_native_icu)]
    fn dates_and_pages_follow_biber() {
        let (bbl, _) = biber(&[], "", "@article{a, author={Doe, Ann}, title={A}, date={2020-05-03}, pages={1-10}}
            @article{b, author={Doe, Ann}, title={B}, date={2019/2020-05}, pages={12, 15--20}}
            @article{c, author={Doe, Ann}, title={C}, pages={{A-1}-{A-4}}}
            @article{d, author={Doe, Ann}, title={D}, year={2001}, date={2003-11}, month=5, pages={100-}}
            @online{e, author={Doe, Ann}, title={E}, year=2012, urldate={2021-07-08}, pages={33}}");
        for (key, expected) in [
            ("a", r"{day}{3}|{month}{5}|{year}{2020}|{pages}{1\bibrangedash 10}"),
            ("b", r"{endmonth}{5}|{endyear}{2020}|{year}{2019}|{pages}{12\bibrangessep 15\bibrangedash 20}"),
            ("c", r"{pages}{A-1\bibrangedash A-4}"),
            ("d", r"{month}{11}|{year}{2003}|{pages}{100\bibrangedash}"),
            ("e", r"{urlday}{8}|{urlmonth}{7}|{urlyear}{2021}|{pages}{33}"),
        ] {
            let entry = entry_text(&bbl, key);
            for part in expected.split('|') {
                assert!(entry.contains(&format!("\\field{part}\n")), "{part} not in {entry}");
            }
            assert!(entry.matches("\\field{year}").count() <= 1, "{entry}");
        }
    }

    #[test]
    #[cfg(pitex_native_icu)]
    fn entry_options_reach_the_list_and_the_order() {
        let (bbl, _) = biber(&[], "", "@article{a, author={Doe, Ann}, title={Alpha}, year=2020, options={skipbib=true}}
            @article{b, author={von Berg, Bob}, title={Beta}, year=2021, options={useprefix=true}}
            @article{c, author={Doe, Ann}, title={Gamma}, year=2020, options={skiplab}}
            @book{e, author={Zz, Z}, editor={Ab, Q}, title={Eps}, year=2020, options={useauthor=false}}
            @article{f, author={Cc, C and Dd, D}, title={Zeta}, year=2020, options={maxnames=1}}
            @article{g, author={Doe, Ann}, title={Eta}, year=2020}
            @misc{h, title={Zzz}, year=2022, options={useauthor=first}} @misc{i, author={{Zzz}}, title={Zzzz}, year=2022}");
        assert_eq!(entry_keys(&bbl), ["e", "f", "a", "g", "c", "b", "h", "i"]);
        for expected in [
            r"\entry{a}{article}{skipbib=true}",
            r"\entry{b}{article}{useprefix=true}",
            r"\entry{c}{article}{skiplab=true}",
            r"\entry{e}{book}{useauthor=false}",
            r"\entry{f}{article}{maxcitenames=1,maxsortnames=1}",
            r"\entry{g}{article}{}",
            r"\entry{h}{misc}{useauthor}",
        ] {
            assert!(bbl.contains(expected), "{expected} not in {bbl}");
        }
        assert!(entry_text(&bbl, "e").contains(r"\field{labelnamesource}{editor}"), "{bbl}");
        assert!(entry_text(&bbl, "g").contains(r"\field{extradate}{2}"), "{bbl}");
        assert!(!entry_text(&bbl, "c").contains(r"\field{extradate}"), "{bbl}");
        // The label Zzz 2022 is there twice, once from a title.
        assert!(entry_text(&bbl, "h").contains(r"\field{extradate}{1}") && entry_text(&bbl, "i").contains(r"\field{extradate}{2}"), "{bbl}");
        assert!(!bbl.contains(r"\field{options}"), "{bbl}");
    }

    #[test]
    #[cfg(pitex_native_icu)]
    fn a_sourcemap_can_delete_text() {
        let map = r#"<bcf:sourcemap><bcf:maps datatype="bibtex" level="user"><bcf:map><bcf:map_step map_field_source="title" map_match="\s*\[preprint\]" map_replace=""/><bcf:map_step map_field_source="note" map_match=".+" map_replace=""/></bcf:map></bcf:maps></bcf:sourcemap>"#;
        let (bbl, warnings) = biber(&[], map, "@article{a, author={Doe, Ann}, title={Deep Things [preprint]}, note={Gone}, year=2020}");
        assert!(bbl.contains(r"\field{title}{Deep Things}"), "{bbl}");
        assert!(!bbl.contains(r"\field{note}"), "{bbl}");
        assert!(warnings.is_empty(), "{warnings:?}");
    }

    #[test]
    #[cfg(pitex_native_icu)]
    fn a_final_sort_value_stands_for_every_later_column() {
        let template = r#"<bcf:sortingtemplate name="keyed"><bcf:sort order="1"><bcf:sortitem order="1">presort</bcf:sortitem></bcf:sort><bcf:sort order="2" final="1"><bcf:sortitem order="1">sortkey</bcf:sortitem></bcf:sort><bcf:sort order="3" sort_direction="descending"><bcf:sortitem order="1">author</bcf:sortitem></bcf:sort><bcf:sort order="4"><bcf:sortitem order="1">year</bcf:sortitem></bcf:sort></bcf:sortingtemplate>"#;
        let (bbl, _) = biber(&[("sorting", "keyed")], template, "@article{a, author={Adams, Ann}, title={One}, year=2020}
            @article{b, author={Zimmer, Zoe}, title={Two}, sortkey={Baker}, year=2020}
            @article{b2, author={Baker}, title={Two}, year=2019}
            @article{c, author={Clark, Cid}, title={Three}, year=2020}
            @article{p, author={Clark, Cid}, title={Four}, year=2020, sortkey={Aa}, presort={zz}}");
        // "Baker" is no year, so it follows the years of an equal author.
        assert_eq!(entry_keys(&bbl), ["c", "b2", "b", "a", "p"]);
    }

    fn biber_section(options: &str, citekeys: &str, lists: &str, bib: &str) -> Prepared {
        let bcf = format!(
            r#"<bcf:controlfile>{options}<bcf:bibdata section="0"><bcf:datasource type="file" datatype="bibtex">refs.bib</bcf:datasource></bcf:bibdata><bcf:section number="0">{citekeys}</bcf:section>{lists}</bcf:controlfile>"#
        );
        prepare_from_controls("main.tex", |path| match path {
            "main.bcf" => Some(bcf.clone()),
            "refs.bib" => Some(bib.into()),
            _ => None,
        })
    }

    #[test]
    fn biber_adds_parents_that_enough_cited_children_name() {
        let cite = |keys: &[&str]| {
            keys.iter()
                .enumerate()
                .map(|(order, key)| format!(r#"<bcf:citekey order="{order}">{key}</bcf:citekey>"#))
                .collect::<String>()
        };
        let options = |crossrefs: usize, xrefs: usize| {
            format!(
                r#"<bcf:options component="biber" type="global"><bcf:option type="singlevalued"><bcf:key>mincrossrefs</bcf:key><bcf:value>{crossrefs}</bcf:value></bcf:option><bcf:option type="singlevalued"><bcf:key>minxrefs</bcf:key><bcf:value>{xrefs}</bcf:value></bcf:option></bcf:options>"#
            )
        };
        let bib = "@inproceedings{p, title={P}, crossref={v}} @inproceedings{q, title={Q}, crossref={v}} @inproceedings{r, title={R}, crossref={v}}
            @inbook{x, title={X}, xref={w}} @inbook{y, title={Y}, xref={w}} @inbook{z, title={Z}, xref={missing}}
            @proceedings{v, title={Volume}, year=2007} @book{w, title={Work}, year=2008}";
        let cited = |options: &str, keys: &[&str]| {
            let bbl = biber_section(options, &cite(keys), "", bib).files["main.bbl"].clone();
            let mut keys = bbl
                .split("\\entry{")
                .skip(1)
                .map(|entry| entry.split('}').next().unwrap().to_string())
                .collect::<Vec<_>>();
            keys.sort();
            (keys.concat(), bbl)
        };
        let (keys, bbl) = cited("", &["p", "q", "x", "y", "z"]);
        assert_eq!(keys, "pqvwxyz");
        assert!(bbl.contains("\\field{booktitle}{Volume}"), "{bbl}");
        // Only cited children count, each once, and no parent comes twice.
        assert_eq!(cited("", &["p", "p", "x"]).0, "px");
        assert_eq!(cited("", &["v", "p", "q"]).0, "pqv");
        assert_eq!(cited(&options(3, 1), &["p", "q", "x"]).0, "pqwx");
        assert_eq!(cited(&options(3, 3), &["p", "q", "r", "x", "y"]).0, "pqrvxy");
    }

    #[test]
    #[cfg(pitex_native_icu)]
    fn sourcemap_captures_and_the_entry_key_reach_later_steps() {
        let maps = |maps: &str| format!(r#"<bcf:sourcemap><bcf:maps datatype="bibtex">{maps}</bcf:maps></bcf:sourcemap>"#);
        let bib = "@article{a, author={Doe, Ann}, title={Alpha}, year={in press}} @article{b, author={Doe, Ann}, title={Beta}, year=2020}";
        let (bbl, warnings) = biber(&[], &maps(r#"<bcf:map map_overwrite="1"><bcf:map_step map_field_source="year" map_match="[a-z]" map_final="1"/><bcf:map_step map_field_source="year" map_match="(\w+) (\w+)" map_final="1"/><bcf:map_step map_field_set="addendum" map_field_value="$2, $1$3"/><bcf:map_step map_field_set="year" map_null="1"/></bcf:map>
            <bcf:map><bcf:map_step map_field_set="titleaddon" map_field_value="[$1]"/></bcf:map>
            <bcf:map><bcf:map_step map_field_source="entrykey" map_match="^(a)$" map_final="1"/><bcf:map_step map_field_set="note" map_field_value="starred $1"/><bcf:map_step map_field_source="entrykey" map_match="a" map_replace="z"/><bcf:map_step map_field_source="entrykey" map_field_target="usera"/></bcf:map>"#), bib);
        let (a, b) = (entry_text(&bbl, "a"), entry_text(&bbl, "b"));
        assert!(a.contains(r"\field{addendum}{press, in}"), "{a}");
        assert!(a.contains(r"\field{note}{starred a}"), "{a}");
        // Another map does not see the captures, and the key cannot be changed.
        assert!(a.contains(r"\field{titleaddon}{[]}"), "{a}");
        assert!(!a.contains("usera"), "{a}");
        assert!(!b.contains("addendum") && !b.contains("starred"), "{b}");
        assert!(warnings.is_empty(), "{warnings:?}");
    }

    #[test]
    #[cfg(pitex_native_icu)]
    fn sourcemap_guards_stop_the_steps_they_guard() {
        let maps = |maps: &str| format!(r#"<bcf:sourcemap><bcf:maps datatype="bibtex">{maps}</bcf:maps></bcf:sourcemap>"#);
        let bib = "@inproceedings{a, author={Doe, Ann}, editor={Miller, Max}, title={A}} @inproceedings{b, author={Doe, Ann}, title={B}}";
        let (bbl, warnings) = biber(&[], &maps(r#"<bcf:map><bcf:map_step map_notfield="editor" map_final="1"/><bcf:map_step map_type_source="inproceedings" map_type_target="article"/></bcf:map>
            <bcf:map><bcf:map_step map_notfield="editor" map_field_set="usera" map_field_value="no editor"/><bcf:map_step map_field_set="userb" map_field_value="all"/></bcf:map>
            <bcf:map><bcf:map_step map_entrykey_cited="1" map_final="1"/><bcf:map_step map_field_set="note" map_field_value="cited"/></bcf:map>
            <bcf:map><bcf:map_step map_entrykey_nocited="1" map_final="1"/><bcf:map_step map_field_set="addendum" map_field_value="nocited"/></bcf:map>
            <bcf:map refsection="1"><bcf:map_step map_field_set="note" map_field_value="section"/></bcf:map>
            <bcf:map><bcf:per_datasource>other.bib</bcf:per_datasource><bcf:map_step map_field_set="note" map_field_value="other"/></bcf:map>
            <bcf:map><bcf:per_datasource>refs.bib</bcf:per_datasource><bcf:map_step map_field_set="userc" map_field_value="refs"/></bcf:map>"#), bib);
        assert!(bbl.contains(r"\entry{a}{inproceedings}"), "{bbl}");
        assert!(bbl.contains(r"\entry{b}{article}"), "{bbl}");
        assert!(!entry_text(&bbl, "a").contains("no editor"), "{bbl}");
        assert!(entry_text(&bbl, "b").contains(r"\field{usera}{no editor}"), "{bbl}");
        for text in ["{userb}{all}", "{addendum}{nocited}", "{userc}{refs}"] {
            assert_eq!(bbl.matches(text).count(), 2, "{text} in {bbl}");
        }
        assert!(!bbl.contains(r"\field{note}"), "{bbl}");
        assert!(warnings.is_empty(), "{warnings:?}");

        let (bbl, warnings) = biber(&[], &(maps(r#"<bcf:map map_foreach="names"><bcf:map_step map_field_set="$MAPLOOP" map_field_value="loop"/></bcf:map>
            <bcf:map><bcf:map_step map_entrytarget="other" map_field_set="note" map_field_value="target"/></bcf:map>"#)
            + r#"<bcf:datafieldset name="names"><bcf:member field="usera"/></bcf:datafieldset>"#), bib);
        assert!(!bbl.contains("loop") && !bbl.contains("target"), "{bbl}");
        for name in ["map_foreach", "map_entrytarget"] {
            assert!(warnings.iter().any(|warning| warning.contains(name)), "{name} in {warnings:?}");
        }
    }

    #[test]
    #[cfg(pitex_native_icu)]
    fn sourcemap_loops_and_fields_that_exist() {
        let bib = "@article{a, author={Doe, Ann}, title={A & B}, note={C & D}, keywords={ai}, usera={note, title, }, userd={}} @article{b, author={Doe, Ann}, title={B}}";
        let (bbl, warnings) = biber(&[], r#"<bcf:sourcemap><bcf:maps datatype="bibtex">
            <bcf:map map_overwrite="1" map_foreach="TITLE, note,"><bcf:map_step map_field_source="$MAPLOOP" map_match="&amp;" map_replace="and"/></bcf:map>
            <bcf:map map_foreach="usera"><bcf:map_step map_field_set="userb" map_field_value="$MAPLOOP"/><bcf:map_step map_field_set="user$MAPLOOP" map_field_value="x"/></bcf:map>
            <bcf:map map_overwrite="1"><bcf:map_step map_field_set="userb" map_field_value="+" map_appendstrict="1"/><bcf:map_step map_field_set="userf" map_field_value="lost" map_appendstrict="1"/></bcf:map>
            <bcf:map map_foreach="userd"><bcf:map_step map_field_set="usere" map_field_value="$MAPLOOP"/></bcf:map>
            <bcf:map><bcf:map_step map_field_set="keywords" map_field_value=",own" map_append="1"/><bcf:map_step map_field_set="userc" map_field_value="on"/></bcf:map>
            <bcf:map><bcf:map_step map_field_set="note" map_field_value="new" map_final="1"/><bcf:map_step map_field_set="addendum" map_field_value="reached"/></bcf:map>
        </bcf:maps></bcf:sourcemap>"#, bib);
        let (a, b) = (entry_text(&bbl, "a"), entry_text(&bbl, "b"));
        for text in ["{title}{A and B}", "{note}{C and D}", "{userb}{note+}", "{usere}{userd}", "{userc}{on}"] {
            assert!(a.contains(text), "{text} in {a}");
        }
        assert!(!bbl.contains("MAPLOOP") && !bbl.contains("lost") && !a.contains("own") && !a.contains("reached"), "{a}");
        assert!(b.contains("own") && b.contains("{note}{new}") && b.contains("{addendum}{reached}"), "{b}");
        assert!(warnings.is_empty(), "{warnings:?}");
    }

    #[test]
    fn strings_made_of_each_other_do_not_grow_without_end() {
        let doubled = (0..60).map(|i| format!("@string{{s{} = s{i} # s{i}}}\n", i + 1)).collect::<String>();
        let bib = format!("@string{{s0 = \"abcdefgh\"}}\n{doubled}@book{{a, note=s3, title=s60, year=2020}} @book{{b, title={{Plain}}}}");
        let (entries, warnings, ..) = parse_bib_with_macros(&bib, &BTreeMap::new(), true);
        assert!(field(&entries[0], "title").len() < 32 << 20 && field(&entries[0], "year") == "2020");
        assert_eq!(field(&entries[1], "title"), "Plain");
        assert_eq!(warnings.len(), 1, "{warnings:?}");
    }

    #[test]
    fn undefined_bib_strings_are_empty() {
        let macros = BTreeMap::from([("acmcs".to_string(), "Surveys".to_string())]);
        let bib = r#"@article{a, month=July, journal=physrev, note="A" # unknown # 42, year=2020, volume=ACMCS, title={July}, number=jul, publisher=July, date=2020-05}"#;
        let (entries, _, undefined, _) = parse_bib_with_macros(bib, &macros, false);
        for (name, value) in [("month", ""), ("journal", ""), ("note", "A42"), ("year", "2020"), ("volume", "Surveys"), ("title", "July"), ("number", "July"), ("publisher", ""), ("date", "2020-05")] {
            assert_eq!(field(&entries[0], name), value, "{name}");
        }
        assert_eq!(undefined, ["July", "physrev", "unknown", "July"].map(|name| ("a".to_string(), name.to_string())));
        // BibTeX reads no string of an entry that is not cited; Biber does.
        let bib = "@article{a, title={A}, month=sept, note=} @article{b, title={B}, month=uncited}";
        let data = BTreeMap::from([
            ("main.aux", r"\citation{A}\bibdata{refs}\bibstyle{keys}"),
            ("refs.bib", bib),
            ("keys.bst", KEYS_BST),
        ]);
        let p = prepare_from_controls("main.tex", |path| data.get(path).map(|s| s.to_string()));
        assert_eq!(p.warnings, ["Undefined BibTeX string 'sept'"]);
        let p = biber_section("", "<bcf:citekey>a</bcf:citekey>", "", bib);
        assert_eq!(p.warnings, ["Undefined BibTeX string 'sept'", "Undefined BibTeX string 'uncited'"]);
    }

    #[test]
    fn an_address_in_front_of_an_entry_does_not_hide_it() {
        let (entries, _) = parse_bib("% Mail: me@example.org\n% ---\n@article{a, title={A}} @ @book{b, title={B}} @@misc{c, title={C}}");
        assert_eq!(entries.iter().map(|entry| entry.key.as_str()).collect::<Vec<_>>(), ["a", "b", "c"]);
    }

    #[test]
    fn a_repeated_field_is_the_first_for_bibtex_and_the_last_for_biber() {
        let bib = "@article{a, title={First}, Title={Second}}";
        let data = BTreeMap::from([
            ("main.aux", r"\citation{a}\bibdata{refs}\bibstyle{keys}"),
            ("refs.bib", bib),
            ("keys.bst", KEYS_BST),
        ]);
        let p = prepare_from_controls("main.tex", |path| data.get(path).map(|s| s.to_string()));
        assert_eq!(p.files["main.bbl"], "a First\n");
        let p = biber_section("", "<bcf:citekey>a</bcf:citekey>", "", bib);
        assert!(p.files["main.bbl"].contains("\\field{title}{Second}"), "{}", p.files["main.bbl"]);
    }

    #[test]
    #[cfg(pitex_native_icu)]
    fn a_set_leaves_out_members_that_are_sets() {
        let (bbl, _) = biber(&[], "", "@set{a, entryset={a,b}} @set{b, entryset={a,b}} @set{s, entryset={c}} @article{c, title={C}}");
        assert_eq!(entry_keys(&bbl).len(), 4);
        assert!(bbl.contains("\\set{c}\n") && bbl.matches("\\set{").count() == 1, "{bbl}");
    }

    #[test]
    #[cfg(pitex_native_icu)]
    fn a_set_names_its_members_and_gets_their_label() {
        let bib = "@article{a, author={Ann Abel}, title={A}, year=2001} @article{c, author={Carl Cobb}, title={C}, year=2002, annotation={Mine}}
            @set{s, entryset={c,a}, annotation={Both}} @article{b, author={Bo Berg}, title={B}, year=2001}";
        let (bbl, warnings) = biber(&[("sortsets", "1")], "", bib);
        assert_eq!(entry_keys(&bbl), ["a", "b", "c", "s"]);
        let set = entry_text(&bbl, "s");
        assert!(set.contains("\\entry{s}{set}{}\n\\set{a,c}\n") && set.contains("\\field{annotation}{Both}"), "{set}");
        assert!(!set.contains("\\name") && !set.contains("{title}"), "{set}");
        for member in ["a", "c"] {
            let member = entry_text(&bbl, member);
            assert!(member.contains("{skipbib=true,skiplab=true}\n\\inset{s}\n"), "{member}");
        }
        assert!(!entry_text(&bbl, "b").contains("inset"), "{bbl}");
        assert!(warnings.is_empty(), "{warnings:?}");
        let cited = biber_section("", r#"<bcf:citekey order="1">s</bcf:citekey>"#, "", bib);
        assert!(cited.files["main.bbl"].contains("\\set{c,a}"), "{}", cited.files["main.bbl"]);
        assert!(cited.files["main.bbl"].contains("\\entry{c}"), "{}", cited.files["main.bbl"]);

        // A set of the document itself.
        let own = r#"<bcf:citekey type="set" members="b, lost,a">own</bcf:citekey><bcf:citekey order="1">own</bcf:citekey>"#;
        let own = biber_section("", own, "", bib);
        assert!(own.warnings.is_empty(), "{:?}", own.warnings);
        assert!(own.files["main.bbl"].contains("\\set{b,a}") && own.files["main.bbl"].contains("\\entry{a}"), "{}", own.files["main.bbl"]);
    }

    #[test]
    #[cfg(pitex_native_icu)]
    fn related_entries_come_as_copies_that_the_list_leaves_out() {
        let bib = "@book{a, author={Ann Abel}, title={A}, related={b, lost, old}, relatedtype={reprintof}, relatedstring={See}}
            @book{b, ids={older}, author={Bo Berg}, title={B}, related={a}, options={useauthor=false}, title+an={=x}}
            @book{c, ids={old}, title={C}} @book{d, title={D}, related={older}, relatedoptions={skiplab}} @book{e, title={E}, related={lost}}";
        let (copy_a, copy_b, copy_c) = (md5("a"), md5("b"), md5("c"));
        let (bbl, warnings) = biber(&[], "", bib);
        assert!(warnings.is_empty(), "{warnings:?}");
        let a = entry_text(&bbl, "a");
        assert!(a.contains(&format!("\\field{{related}}{{{copy_b},{copy_c}}}")), "{a}");
        assert!(a.contains("\\field{relatedtype}{reprintof}") && a.contains("\\field{relatedstring}{See}"), "{a}");
        let copy = entry_text(&bbl, &copy_b);
        assert!(copy.contains("{book}{skipbib=true,skiplab=true,useauthor=false}"), "{copy}");
        assert!(copy.contains("\\field{clonesourcekey}{b}") && copy.contains("\\annotation{field}{title}{default}{}{}{0}{x}"), "{copy}");
        assert!(copy.contains(&format!("\\field{{related}}{{{copy_a}}}")) && copy.contains("{title}{B}"), "{copy}");
        assert!(!entry_text(&bbl, "e").contains("related"), "{bbl}");
        assert_eq!(bbl.matches("\\entry{").count(), 8, "{bbl}");

        // Copies are made for cited entries only. An entry that stands in the
        // list itself is never listed twice, whatever relatedoptions says.
        let cite = |keys: &[&str]| {
            let cites = keys.iter().map(|key| if *key == "own" { r#"<bcf:citekey type="set" members="b">own</bcf:citekey>"#.into() } else { format!("<bcf:citekey>{key}</bcf:citekey>") }).collect::<String>();
            let scope = r#"<bcf:optionscope type="ENTRY"><bcf:option datatype="boolean" backendout="1">skipbib</bcf:option><bcf:option datatype="boolean" backendout="1">skiplab</bcf:option></bcf:optionscope>"#;
            biber_section(scope, &cites, "", bib).files["main.bbl"].clone()
        };
        assert!(cite(&["d"]).contains(&format!("\\entry{{{copy_b}}}{{book}}{{skiplab=true}}")), "{}", cite(&["d"]));
        assert!(cite(&["d", "b"]).contains(&format!("\\entry{{{copy_b}}}{{book}}{{skipbib=true,skiplab=true}}")), "{}", cite(&["d", "b"]));
        assert!(cite(&["own", "d"]).contains(&format!("\\entry{{{copy_b}}}{{book}}{{skipbib=true,skiplab=true")), "{}", cite(&["own", "d"]));
        assert_eq!(cite(&["c"]).matches("\\entry{").count(), 1);
    }

    #[test]
    fn annotations_reach_fields_items_and_name_parts() {
        let bib = r#"@article{a, author={Ann Abel and Bo Berg}, title={A}, author+an={1=own; 2:family="Mr; B"; =all}, title+an:note={="Q"}, publisher+an={2=x}, crossref={p}}
            @proceedings{p, title={P}, title+an={=parent}}"#;
        let bbl = biber_section("", "<bcf:citekey>a</bcf:citekey>", "", bib).files["main.bbl"].clone();
        for annotation in [
            "{item}{author}{default}{1}{}{0}{own}",
            "{part}{author}{default}{2}{family}{0}{\"Mr}",
            "{field}{author}{default}{}{}{0}{all}",
            "{field}{title}{note}{}{}{1}{Q}",
            "{item}{publisher}{default}{2}{}{0}{x}",
        ] {
            assert!(bbl.contains(&format!("\\annotation{annotation}\n")), "{annotation} in {bbl}");
        }
        assert!(!bbl.contains("parent}"), "{bbl}");
    }

    #[test]
    fn the_crossref_fields_name_parents_that_are_listed() {
        let bib = "@inbook{one, title={One}, crossref={Alias}} @inbook{two, title={Two}, crossref={Book}} @inbook{three, title={Three}, xref={Book}} @inbook{four, title={Four}, crossref={lost}}
            @book{Book, ids={Alias}, title={Whole}, date={1999-05/}}";
        let cite = |keys: &[&str]| {
            let cites = keys.iter().map(|key| format!("<bcf:citekey>{key}</bcf:citekey>")).collect::<String>();
            biber_section("", &cites, "", bib).files["main.bbl"].clone()
        };
        let both = cite(&["one", "two"]);
        assert_eq!(both.matches("\\strng{crossref}{Book}").count(), 2, "{both}");
        assert_eq!(both.matches("\\true{crossrefsource}").count(), 1, "{both}");
        let single = cite(&["one"]);
        assert!(single.contains("{booktitle}{Whole}") && !single.contains("{crossref}"), "{single}");
        let cited = cite(&["one", "three", "Book"]);
        assert!(cited.contains("\\strng{crossref}{Book}") && cited.contains("\\strng{xref}{Book}"), "{cited}");
        assert!(!cited.contains("crossrefsource"), "{cited}");
        assert!(!cite(&["four"]).contains("lost"), "{}", cite(&["four"]));
    }

    #[test]
    fn a_child_takes_the_title_of_its_parent_but_not_its_options() {
        let bib = "@incollection{a, title={A}, crossref={p}} @collection{p, title={Whole}, booktitle={Own}, options={skipbib}}";
        let bbl = biber_section("", "<bcf:citekey>a</bcf:citekey>", "", bib).files["main.bbl"].clone();
        assert!(bbl.contains("{booktitle}{Whole}") && !bbl.contains("skipbib"), "{bbl}");
    }

    #[test]
    fn a_child_inherits_the_parts_of_a_date_it_lacks() {
        let bib = "@inbook{old, title={O}, year=2000, crossref={p}} @inbook{own, title={W}, date={2001~}, crossref={p}} @inbook{none, title={N}, crossref={p}}
            @book{p, title={P}, date={1999-05/2003}, urldate={2020-01-02}}";
        let text = |key: &str| {
            let bbl = biber_section("", &format!("<bcf:citekey>{key}</bcf:citekey>"), "", bib).files["main.bbl"].clone();
            assert!(bbl.contains("\\field{urlday}{2}"), "{bbl}");
            bbl
        };
        let old = text("old");
        assert!(["{year}{2000}", "{month}{5}", "{endyear}{2003}", "{dateera}{ce}"].iter().all(|part| old.contains(part)), "{old}");
        let own = text("own");
        assert!(own.contains("{year}{2001}") && own.contains("\\true{datecirca}") && !own.contains("{month}"), "{own}");
        assert!(!own.contains("endyear") && !own.contains("enddateera"), "{own}");
        assert!(text("none").contains("{year}{1999}"), "{}", text("none"));
    }

    #[test]
    fn xdata_entries_are_read_once_however_often_they_are_named() {
        // Each entry names the next one twice, and the last one the first.
        let mut bib = String::from("@article{a, title={A}, xdata={x0, x1}} @xdata{x30, publisher={Deep}, xdata={x0}}");
        for i in 0..30 {
            bib += &format!("@xdata{{x{i}, volume={{{i}}}, xdata={{x{0}, x{0}}}}}", i + 1);
        }
        let bbl = biber_section("", "<bcf:citekey>a</bcf:citekey>", "", &bib).files["main.bbl"].clone();
        assert!(bbl.contains("{Deep}") && bbl.contains("\\field{title}{A}") && !bbl.contains("\\entry{x"), "{bbl}");
    }

    #[test]
    fn names_dates_and_hidden_fields_of_a_data_model_count() {
        let model = r#"<bcf:datamodel><bcf:constants><bcf:constant type="list" name="nameparts">family,given,prefix,suffix</bcf:constant><bcf:constant type="list" name="nameparts">prefix,family,given,suffix,cjk</bcf:constant></bcf:constants><bcf:entrytypes><bcf:entrytype skip_output="true">hiddenkind</bcf:entrytype></bcf:entrytypes><bcf:fields>
<bcf:field fieldtype="list" datatype="name">author</bcf:field><bcf:field fieldtype="list" datatype="name">illustrator</bcf:field><bcf:field fieldtype="field" datatype="literal">title</bcf:field><bcf:field fieldtype="field" datatype="literal" skip_output="true">sorttitle</bcf:field><bcf:field fieldtype="field" datatype="date" skip_output="true">update</bcf:field><bcf:field fieldtype="field" format="xsv" datatype="key">topics</bcf:field></bcf:fields></bcf:datamodel>"#;
        let inheritance = r#"<bcf:inheritance><bcf:defaults inherit_all="true" override_target="false"/><bcf:inherit><bcf:type_pair source="*" target="*"/><bcf:field source="title" target="lostfield"/></bcf:inherit></bcf:inheritance>"#;
        let model = &format!("{model}{inheritance}");
        let bib = "@book{a, crossref={x}, author={family=Hua, cjk={林}}, illustrator={Ivo Ink}, title={A}, sorttitle={Z}, update={2003-04?/2005}, topics={x , y,}, owner={me # you}} @hiddenkind{h, title={H}} @book{x, title={X}}";
        let p = biber_section(model, "<bcf:citekey nocite=\"1\">*</bcf:citekey><bcf:citekey>x</bcf:citekey>", "", bib);
        let bbl = &p.files["main.bbl"];
        for part in ["\\name{illustrator}{1}", "{upyear}{2003}", "{upmonth}{4}", "\\true{updateuncertain}", "{upendyear}{2005}", "{updateera}{ce}", "{topics}{x,y}"] {
            assert!(bbl.contains(part), "{part} in {bbl}");
        }
        for part in ["sorttitle", "owner", "\\entry{h}", "datesplit", "lostfield"] {
            assert!(!bbl.contains(part), "{part} in {bbl}");
        }
        assert_eq!(bbl.matches("\\true{nocite}").count(), 1, "{bbl}");
        assert!(entry_text(bbl, "a").contains("family={Hua},\nfamilyi={H\\bibinitperiod},\ncjk={林},\ncjki={林\\bibinitperiod}"), "{bbl}");
        assert!(p.warnings.is_empty(), "{:?}", p.warnings);
    }

    #[test]
    #[cfg(pitex_native_icu)]
    fn names_are_told_apart_and_sorted_by_the_templates_they_ask_for() {
        let bib = "@book{b, author={given=Kebede, father=Zewde, nametemplates=eth}, title={B}} @book{a, author={given=Kebede, father=Abel, father-i={Ab}, nametemplates=eth}, title={A}} @book{c, author={family={Van Den}, given={Kim Lee}}, title={C}}";
        let extra = r#"<bcf:options component="biblatex" type="global"><bcf:option type="singlevalued"><bcf:key>uniquename</bcf:key><bcf:value>full</bcf:value></bcf:option></bcf:options><bcf:datamodel><bcf:constants><bcf:constant type="list" name="nameparts">family,given,prefix,suffix,father</bcf:constant></bcf:constants></bcf:datamodel><bcf:uniquenametemplate name="eth"><bcf:namepart order="1" base="1">given</bcf:namepart><bcf:namepart order="2" disambiguation="full">father</bcf:namepart></bcf:uniquenametemplate>
<bcf:sortingnamekeytemplate name="eth" visibility="sort"><bcf:keypart order="1"><bcf:part type="namepart" order="1">given</bcf:part></bcf:keypart><bcf:keypart order="2"><bcf:part type="namepart" order="1">father</bcf:part></bcf:keypart></bcf:sortingnamekeytemplate>"#;
        let list = r#"<bcf:datalist section="0" name="nty/global//global/global" type="entry" sortingtemplatename="nty" sortingnamekeytemplatename="global"/><bcf:sortingtemplate name="nty"><bcf:sort order="1"><bcf:sortitem order="1">author</bcf:sortitem></bcf:sort></bcf:sortingtemplate>"#;
        let bbl = &biber_section(extra, r#"<bcf:citekey nocite="1">*</bcf:citekey>"#, list, bib).files["main.bbl"];
        assert_eq!(entry_keys(bbl), ["a", "b", "c"], "{bbl}");
        let first = entry_text(bbl, "a");
        for part in ["un=2,uniquepart=father,", "sortingnamekeytemplatename=eth,", "father={Abel},\nfatheri={Ab\\bibinitperiod},\nfatherun=2"] {
            assert!(first.contains(part), "{part} in {first}");
        }
        // Braces make one word of a part.
        assert!(entry_text(bbl, "c").contains("giveni={K\\bibinitperiod},\n"), "{bbl}");
    }

    #[test]
    fn single_fields_of_xdata_entries_are_read() {
        let bib = "@xdata{x, author={Ann Abel and Bo Berg and others}, publisher={One and Two}, note={N}, title={T}, url={u_v}} @xdata{y, author={xdata=x-author-2 and Di Dorn}, note={xdata=y-note}}
@book{a, author={Cy Cole and xdata=x-author and Ed Ede}, publisher={xdata=x-publisher-2 and Own}, title={XDATA=x-title}, url={xdata=x-url}, note={see xdata=x-note}} @book{b, author={xdata=y-author and xdata=x-author-7}, note={xdata=x-publisher}, title={xdata=y-note}}";
        let p = biber_section("", r#"<bcf:citekey order="1">a</bcf:citekey><bcf:citekey order="2">b</bcf:citekey>"#, "", bib);
        let families = |key: &str| {
            let entry = entry_text(&p.files["main.bbl"], key);
            entry.split("family={").skip(1).map(|name| name.split('}').next().unwrap_or("").to_string()).collect::<Vec<_>>()
        };
        assert_eq!(families("a"), ["Cole", "Abel", "Berg", "Ede"]);
        assert_eq!(families("b"), ["Berg", "Dorn"]);
        let first = entry_text(&p.files["main.bbl"], "a");
        for part in ["\\list{publisher}{2}{{Two}{Own}}", "\\field{title}{T}", "\\verb u_v\n", "\\field{note}{see xdata=x-note}"] {
            assert!(first.contains(part), "{part} in {first}");
        }
        assert!(!first.contains("moreauthor"), "{first}");
        let missing = ["y-note", "x-author-7", "x-publisher", "y-note"];
        assert_eq!(p.warnings.len(), missing.len(), "{:?}", p.warnings);
        for (warning, reference) in p.warnings.iter().zip(missing) {
            assert!(warning.contains(&format!("names '{reference}'")), "{warning}");
        }
        // An xdata entry keeps its options, the mark of an open date and what it inherits to itself.
        let bib = "@xdata{x, options={useprefix}, date={2004/}, crossref={p}, author={Ann Abel}} @book{a, title={A}, shorthand={S}, publisher={Own}, xdata={x}, related={o}} @book{p, publisher={Parent}, title={P}} @book{o, title={O}, date={2004/}}";
        let lists = r#"<bcf:datalist section="0" name="nty/X/global/global" type="entry" sortingtemplatename="nty" labelprefix="X"/>"#;
        let bbl = biber_section("", r#"<bcf:citekey order="1">*</bcf:citekey>"#, lists, bib).files["main.bbl"].clone();
        let first = entry_text(&bbl, "a");
        assert!(first.contains("\\list{publisher}{1}{{Own}}") && first.contains("{endyear}{}"), "{first}");
        assert!(!first.contains("useprefix") && !first.contains("dateunknown") && !first.contains("labelprefix"), "{first}");
        assert!(entry_text(&bbl, "p").contains("{labelprefix}{X}") && entry_text(&bbl, "o").contains("dateunknown"), "{bbl}");
        assert!(!entry_text(&bbl, &md5("o")).contains("dateunknown"), "{bbl}");
        // Lists that double at every level stay small.
        let mut bib = String::from("@book{a, author={xdata=x40-author}} @xdata{x0, author={Ann Abel}}");
        for i in 0..40 {
            bib += &format!("@xdata{{x{}, author={{xdata=x{i}-author and xdata=x{i}-author}}}}", i + 1);
        }
        let bbl = biber_section("", "<bcf:citekey>a</bcf:citekey>", "", &bib).files["main.bbl"].clone();
        assert!(bbl.len() < 100 << 20, "{}", bbl.len());
    }

    #[test]
    #[cfg(pitex_native_icu)]
    fn labels_say_which_names_titles_and_works_repeat() {
        let bib = "@book{a, author={Ann Abel}, title={Same}, year=2001} @book{b, author={Ann Abel}, title={Same}, year=2002} @book{c, author={Bo Berg}, title={Same}, year=2001} @book{d, title={Lone}, year=2001}";
        let options = [("labeltitle", "1"), ("labeltitleyear", "1"), ("singletitle", "1"), ("uniquetitle", "1"), ("uniquebaretitle", "1"), ("uniquework", "1")];
        let (bbl, _) = biber(&options, "", bib);
        let numbers = |key: &str| {
            let entry = entry_text(&bbl, key);
            let field = |name: &str| entry.split(&format!("\\field{{{name}}}{{")).nth(1).and_then(|rest| rest.split('}').next()).unwrap_or("-").to_string();
            let flags = ["singletitle", "uniquetitle", "uniquebaretitle", "uniquework"].map(|name| entry.contains(&format!("\\true{{{name}}}")) as u8);
            (["extraname", "extratitle", "extratitleyear"].map(field).join(" "), flags)
        };
        assert_eq!(numbers("a"), ("1 1 1".into(), [0, 0, 0, 0]));
        assert_eq!(numbers("b"), ("2 2 -".into(), [0, 0, 0, 0]));
        assert_eq!(numbers("c"), ("- - 2".into(), [1, 0, 0, 1]));
        assert_eq!(numbers("d"), ("- - -".into(), [0, 1, 1, 0]));
        assert!(!biber(&[], "", bib).0.contains("extratitle"));
    }

    #[test]
    #[cfg(pitex_native_icu)]
    fn label_templates_have_literals_types_titles_and_name_ranges() {
        let bib = "@book{a, author={Ann Abel}, title={One}, year=2001} @book{b, author={Bo Berg and Al Cobb and Di Dorn}, title={Two}, year=2002} @misc{c, author={Carl Cobb}, title={Three}} @book{d, title={Four}, year={[2004?]}}";
        let template = |kind: &str, parts: &str| format!(r#"<bcf:labelalphatemplate type="{kind}">{parts}</bcf:labelalphatemplate>"#);
        let extra = template("misc", r#"<bcf:labelelement order="1"><bcf:labelpart>entrykey</bcf:labelpart></bcf:labelelement>"#)
            + &template(
                "global",
                r#"<bcf:labelelement order="1"><bcf:labelpart ifnames="2-" substring_width="1">labelname</bcf:labelpart><bcf:labelpart ifnames="-1" noalphaothers="1" substring_width="2">author</bcf:labelpart><bcf:labelpart substring_width="2">labeltitle</bcf:labelpart></bcf:labelelement><bcf:labelelement order="2"><bcf:labelpart>X_</bcf:labelpart></bcf:labelelement><bcf:labelelement order="3"><bcf:labelpart substring_width="2" substring_side="right">year</bcf:labelpart></bcf:labelelement>"#,
            );
        let options = r#"<bcf:options component="biblatex" type="global"><bcf:option type="singlevalued"><bcf:key>labelalpha</bcf:key><bcf:value>1</bcf:value></bcf:option><bcf:option type="singlevalued"><bcf:key>maxalphanames</bcf:key><bcf:value>3</bcf:value></bcf:option><bcf:option type="singlevalued"><bcf:key>alphaothers</bcf:key><bcf:value>+</bcf:value></bcf:option></bcf:options>"#;
        let p = biber_section(&format!("{options}<bcf:datamodel><bcf:fields>{}</bcf:fields></bcf:datamodel>{extra}", data_model()), r#"<bcf:citekey nocite="1">*</bcf:citekey>"#, "", bib);
        let (bbl, warnings) = (&p.files["main.bbl"], &p.warnings);
        for (key, label) in [("a", "AbX\\_01"), ("d", "FoX\\_04"), ("b", "BCDX\\_02"), ("c", "c")] {
            assert!(entry_text(bbl, key).contains(&format!("\\field{{labelalpha}}{{{label}}}")), "{key}: {bbl}");
        }
        assert!(warnings.is_empty(), "{warnings:?}");
    }

    #[test]
    #[cfg(pitex_native_icu)]
    fn excluded_fields_do_not_sort_an_entry_type() {
        let bib = "@inbook{a, editor={Zoe Zorn}, title={Apple}} @book{b, editor={Mia Moor}, title={Pear}} @inbook{c, author={Bo Berg}, title={Fig}}";
        let extra = r#"<bcf:sortexclusion type="inbook"><bcf:exclusion>editor</bcf:exclusion></bcf:sortexclusion><bcf:sortexclusion type="*"><bcf:exclusion>author</bcf:exclusion></bcf:sortexclusion><bcf:sortinclusion type="inbook"><bcf:inclusion>author</bcf:inclusion></bcf:sortinclusion>"#;
        assert_eq!(entry_keys(&biber(&[], extra, bib).0), ["a", "c", "b"]);
        assert_eq!(entry_keys(&biber(&[], "", bib).0), ["c", "b", "a"]);
    }

    #[test]
    fn page_ranges_and_their_length_follow_biber() {
        for (value, text, length) in [
            ("5", "5", 1), ("5--8", "5\\bibrangedash 8", 4), ("5, 7-9", "5\\bibrangessep 7\\bibrangedash 9", 4), ("135--38", "135\\bibrangedash 38", 4),
            ("xi-xv", "xi\\bibrangedash xv", 5), ("12--", "12\\bibrangedash", -1), ("M-1--M-4", "M-1\\bibrangedash M-4", -1), ("A-1", "A\\bibrangedash 1", -1),
            ("{A-1}--{A-3}", "A-1\\bibrangedash A-3", -1), ("11\\recto-11\\verso", "11\\recto\\bibrangedash 11\\verso", -1), ("e12", "e12", -1), ("", "", 0),
            ("9999999999999999999--2", "9999999999999999999\\bibrangedash 2", -1), ("iiii", "iiii", 1), ("iiii-vi", "iiii\\bibrangedash vi", -1),
        ] {
            assert_eq!((page_ranges(value).as_str(), range_length(value)), (text, length), "{value}");
        }
        assert_eq!(["MCMXCIX", "iv", "ic", "vv", "", "x1"].map(roman), [Some(1999), Some(4), None, None, None, None]);
    }

    #[test]
    fn the_shorthand_list_holds_only_entries_with_a_shorthand() {
        let bib = "@article{a, title={A}, shorthand={SH}} @article{c, title={C}}";
        let list = |kind: &str, name: &str| {
            format!(r#"<bcf:datalist section="0" name="{name}/global//global/global" type="{kind}" sortingtemplatename="nty"/>"#)
        };
        let lists = list("list", "shorthand:shorthand") + &list("shorthand", "old") + &list("entry", "nty");
        let p = biber_section("", r#"<bcf:citekey order="1">a</bcf:citekey><bcf:citekey order="2">c</bcf:citekey>"#, &lists, bib);
        let blocks = p.files["main.bbl"].split("\\datalist[").skip(1).collect::<Vec<_>>();
        assert_eq!(blocks.len(), 3);
        for (block, start, entries) in [
            (blocks[0], "list]{shorthand:shorthand/global//global/global}", 1),
            (blocks[1], "shorthand]{old/global//global/global}", 1),
            (blocks[2], "entry]{nty/global//global/global}", 2),
        ] {
            assert!(block.starts_with(start), "{block}");
            assert!(block.contains("\\entry{a}"), "{block}");
            assert_eq!(block.matches("\\entry{").count(), entries, "{block}");
        }
    }

    #[test]
    #[cfg(pitex_native_icu)]
    fn extended_names_preserve_initials_useprefix_and_trailing_commas() {
        let bib = r"
            @article{init, author={family=Smith, given=Jean-Luc, given-i={JL}, family-i={Sm}}, title={Init}, date={2020}}
            @article{init_unbraced, author={family=Smith, given=Jean-Luc, given-i=JL, prefix=van der, prefix-i={vd}, suffix=Jr., suffix-i={J}}, title={Unbraced}, date={2020}}
            @article{init_hyph, author={family=Smith, given=Jean-Luc, given-i={J-L}}, title={Hyph}, date={2020}}
            @article{pref_true, author={family=Beethoven, given=Ludwig, prefix=van, useprefix=true}, title={True}, date={2020}}
            @article{pref_false, author={family=Beethoven, given=Ludwig, prefix=van, useprefix=false}, title={False}, date={2020}}
            @article{pref_override, author={family=Beethoven, given=Ludwig, prefix=van, useprefix=false}, title={Override}, date={2020}, options={useprefix=true}}
            @article{mixed, author={family=Beethoven, given=Ludwig, prefix=van, useprefix=true and family=Gogh, given=Vincent, prefix=van, useprefix=false}, title={Mixed}, date={2020}}
            @article{trailing, author={family=Smith, given=Jane,}, title={Trailing}, date={2020}}
            @article{beeth_carl, author={family=Beethoven, given=Carl}, title={Carl}, date={2020}}
        ";
        let (bbl, warnings) = biber(&[("labelalpha", "1"), ("sorting", "nyt"), ("useprefix", "0")], "", bib);
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_balanced(&bbl);

        let init = entry_text(&bbl, "init");
        assert!(init.contains(r"familyi={Sm\bibinitperiod}"), "{init}");
        assert!(init.contains(r"giveni={JL\bibinitperiod}"), "{init}");

        let unbraced = entry_text(&bbl, "init_unbraced");
        assert!(unbraced.contains(r"giveni={J\bibinitperiod\bibinitdelim L\bibinitperiod}"), "{unbraced}");
        assert!(unbraced.contains(r"prefixi={vd\bibinitperiod}"), "{unbraced}");
        assert!(unbraced.contains(r"suffixi={J\bibinitperiod}"), "{unbraced}");

        let hyph = entry_text(&bbl, "init_hyph");
        assert!(hyph.contains(r"giveni={J\bibinithyphendelim L\bibinitperiod}"), "{hyph}");

        let trailing = entry_text(&bbl, "trailing");
        assert!(trailing.contains("family={Smith},"), "{trailing}");
        assert!(trailing.contains("given={Jane},"), "{trailing}");
        assert!(trailing.contains(r"\field{labelalpha}{Smi20}"), "{trailing}");
        assert!(!trailing.contains("suffix="), "{trailing}");

        let pt = entry_text(&bbl, "pref_true");
        assert!(pt.contains("un=0,uniquepart=base,useprefix=true,hash="), "{pt}");
        assert!(pt.contains(r"\field{labelalpha}{vBee20}"), "{pt}");
        assert!(pt.contains(r"\field{sortinit}{v}"), "{pt}");
        assert!(!pt.contains("prefixun="), "{pt}");

        let pf = entry_text(&bbl, "pref_false");
        assert!(pf.contains("un=1,uniquepart=given,useprefix=false,hash="), "{pf}");
        assert!(pf.contains(r"\field{labelalpha}{Bee20}"), "{pf}");
        assert!(pf.contains(r"\field{sortinit}{B}"), "{pf}");
        assert!(pf.contains("prefixun=0"), "{pf}");

        let po = entry_text(&bbl, "pref_override");
        assert!(po.contains("useprefix=false,hash="), "{po}");
        assert!(po.contains(r"\field{labelalpha}{Bee20}"), "{po}");
        assert!(po.contains(r"\field{sortinit}{B}"), "{po}");

        let mixed = entry_text(&bbl, "mixed");
        assert!(mixed.contains(r"\field{labelalpha}{vBG20}"), "{mixed}");

        // Hash ignores per-name useprefix, matching Biber 2.19.
        let hash_of = |key: &str| {
            entry_text(&bbl, key)
                .lines()
                .find(|l| l.starts_with(r"\strng{fullhash}"))
                .unwrap()
        };
        assert_eq!(hash_of("pref_true"), hash_of("pref_false"));
        assert_eq!(hash_of("pref_true"), hash_of("pref_override"));

        // Per-name useprefix=true sorts under 'v' after Smith, while useprefix=false sorts under 'B'.
        let keys = entry_keys(&bbl);
        let pos = |k: &str| keys.iter().position(|&x| x == k).unwrap();
        assert!(pos("pref_false") < pos("trailing"));
        assert!(pos("pref_override") < pos("trailing"));
        assert!(pos("trailing") < pos("pref_true"));

        // Explicit given-i drives uniquename disambiguation and inits=1 sorting.
        let (inits_bbl, _) = biber(
            &[("uniquename", "full"), ("sortgiveninits", "1")],
            "",
            "@article{a, author={family=Smith, given=Jean-Luc, given-i={X}}, title={A}, year=2020}
             @article{b, author={family=Smith, given=Xavier}, title={B}, year=2020}
             @article{c, author={family=Smith, given=Zoe, given-i={AA}}, title={C}, year=2020}",
        );
        assert_eq!(entry_keys(&inits_bbl), ["c", "a", "b"]);
        assert!(entry_text(&inits_bbl, "a").contains("un=2,uniquepart=given,"), "{inits_bbl}");
        assert!(entry_text(&inits_bbl, "b").contains("un=2,uniquepart=given,"), "{inits_bbl}");
    }

    #[test]
    #[cfg(pitex_native_icu)]
    fn edtf_qualifiers_y_years_unknown_endpoints_non_iso_and_crossref() {
        let ynt = r#"<bcf:sortingtemplate name="ynt"><bcf:sort order="1"><bcf:sortitem order="1">year</bcf:sortitem><bcf:sortitem order="2" literal="1">9999</bcf:sortitem></bcf:sort><bcf:sort order="2"><bcf:sortitem order="1">author</bcf:sortitem></bcf:sort><bcf:sort order="3"><bcf:sortitem order="1">title</bcf:sortitem></bcf:sort></bcf:sortingtemplate>"#;
        let bib = r"
            @article{pct, author={A, A}, title={Pct}, date={2020%}}
            @article{unc, author={A, A}, title={Unc}, date={2020?}}
            @article{cir, author={A, A}, title={Cir}, date={2020~}}
            @article{sea, author={A, A}, title={Sea}, date={2020-21?}}
            @article{bce_unc, author={A, A}, title={BceUnc}, date={-0044?}}
            @article{y_neg, author={A, A}, title={YNeg}, date={Y-17000000000}}
            @article{y_pos, author={A, A}, title={YPos}, date={Y12000}}
            @article{y_bad, author={A, A}, title={YBad}, date={Y1000}}
            @article{unk_end, author={A, A}, title={UnkEnd}, date={2020/}}
            @article{unk_start, author={A, A}, title={UnkStart}, date={/2020}}
            @article{open_end, author={A, A}, title={OpenEnd}, date={2020/..}}
            @article{open_start, author={A, A}, title={OpenStart}, date={../2020}}
            @article{noniso, author={A, A}, title={NonIso}, date={forthcoming}}
            @article{range_qual, author={A, A}, title={RangeQual}, date={2018-21?/2020-24~}, origdate={2010%/2011?}}
            @proceedings{pproc, editor={Ed, Ed}, title={Proc}, date={2019-06-15/2019-06-20}, eventdate={2019-06-10/2019-06-12}}
            @inproceedings{cproc_date, author={Child, Ivan}, title={CDate}, crossref={pproc}, date={2020}}
            @inproceedings{cproc_year, author={Child, Jane}, title={CYear}, crossref={pproc}, year={2020}}
            @inproceedings{cproc_bad, author={Child, Karl}, title={CBad}, crossref={pproc}, date={forthcoming}}
        ";
        let (bbl, warnings) = biber(&[("labelalpha", "1"), ("sorting", "ynt")], ynt, bib);
        assert!(warnings.is_empty(), "{warnings:?}");

        // Never emit raw EDTF qualifiers into TeX \field values.
        assert!(!bbl.contains("2020%"), "{bbl}");
        assert!(!bbl.contains("2020?"), "{bbl}");
        assert!(!bbl.contains("2020~"), "{bbl}");
        assert!(!bbl.contains("44?"), "{bbl}");
        assert!(!bbl.contains("21?"), "{bbl}");

        let pct = entry_text(&bbl, "pct");
        assert!(pct.contains("\\field{year}{2020}\n"), "{pct}");
        assert!(pct.contains("\\true{dateuncertain}\n"), "{pct}");
        assert!(pct.contains("\\true{datecirca}\n"), "{pct}");
        assert!(pct.contains("\\field{dateera}{ce}\n"), "{pct}");

        let sea = entry_text(&bbl, "sea");
        assert!(sea.contains("\\field{yeardivision}{spring}\n"), "{sea}");
        assert!(sea.contains("\\true{dateuncertain}\n"), "{sea}");
        assert!(!sea.contains("\\field{month}"), "{sea}");

        let bce = entry_text(&bbl, "bce_unc");
        assert!(bce.contains("\\field{year}{44}\n"), "{bce}");
        assert!(bce.contains("\\field{dateera}{bce}\n"), "{bce}");
        assert!(bce.contains("\\true{dateuncertain}\n"), "{bce}");

        let y_neg = entry_text(&bbl, "y_neg");
        assert!(y_neg.contains("\\field{year}{17000000000}\n"), "{y_neg}");
        assert!(y_neg.contains("\\field{dateera}{bce}\n"), "{y_neg}");
        assert!(!y_neg.contains("\\field{month}"), "{y_neg}");

        let y_pos = entry_text(&bbl, "y_pos");
        assert!(y_pos.contains("\\field{year}{12000}\n"), "{y_pos}");
        assert!(y_pos.contains("\\field{dateera}{ce}\n"), "{y_pos}");

        let unk_end = entry_text(&bbl, "unk_end");
        assert!(unk_end.contains("\\field{endyear}{}\n"), "{unk_end}");
        assert!(unk_end.contains("\\true{enddateunknown}\n"), "{unk_end}");
        let open_end = entry_text(&bbl, "open_end");
        assert!(open_end.contains("\\field{endyear}{}\n"), "{open_end}");
        assert!(!open_end.contains("enddateunknown"), "{open_end}");

        let unk_start = entry_text(&bbl, "unk_start");
        assert!(unk_start.contains("\\field{year}{}\n"), "{unk_start}");
        assert!(unk_start.contains("\\field{endyear}{2020}\n"), "{unk_start}");
        assert!(unk_start.contains("\\true{dateunknown}\n"), "{unk_start}");
        let open_start = entry_text(&bbl, "open_start");
        assert!(open_start.contains("\\field{year}{}\n"), "{open_start}");
        assert!(!open_start.contains("dateunknown"), "{open_start}");

        for invalid in ["noniso", "y_bad"] {
            let entry = entry_text(&bbl, invalid);
            assert!(!entry.contains("\\field{year}"), "{entry}");
            assert!(!entry.contains("\\field{dateera}"), "{entry}");
            assert!(entry.contains("\\field{labeldatesource}{nodate}\n"), "{entry}");
        }

        let rq = entry_text(&bbl, "range_qual");
        assert!(rq.contains("\\true{dateuncertain}\n"), "{rq}");
        assert!(rq.contains("\\true{enddatecirca}\n"), "{rq}");
        assert!(rq.contains("\\true{origdateuncertain}\n"), "{rq}");
        assert!(rq.contains("\\true{origdatecirca}\n"), "{rq}");
        assert!(rq.contains("\\true{origenddateuncertain}\n"), "{rq}");

        // A date of the child keeps out every part of the parent's date, a
        // year alone keeps out the year.
        let cd = entry_text(&bbl, "cproc_date");
        assert!(cd.contains("\\field{year}{2020}\n"), "{cd}");
        assert!(cd.contains("\\field{dateera}{ce}\n"), "{cd}");
        assert!(!cd.contains("\\field{month}"), "{cd}");
        assert!(!cd.contains("\\field{day}"), "{cd}");
        assert!(!cd.contains("\\field{endyear}"), "{cd}");
        assert!(cd.contains("\\field{eventyear}{2019}\n"), "{cd}");
        assert!(cd.contains("\\field{eventendday}{12}\n"), "{cd}");

        let cy = entry_text(&bbl, "cproc_year");
        assert!(cy.contains("\\field{year}{2020}\n"), "{cy}");
        assert!(cy.contains("\\field{month}{6}\n") && cy.contains("\\field{endyear}{2019}\n"), "{cy}");

        let cb = entry_text(&bbl, "cproc_bad");
        assert!(cb.contains("\\field{year}{2019}\n"), "{cb}");
        assert!(cb.contains("\\field{endday}{20}\n"), "{cb}");

        // BCE uncertain and Y-years sort numerically before CE dates and 9999 fallback.
        let keys = entry_keys(&bbl);
        let pos = |k: &str| keys.iter().position(|&x| x == k).unwrap();
        assert!(pos("y_neg") < pos("bce_unc"));
        assert!(pos("bce_unc") < pos("pct"));
        assert!(pos("pct") < pos("noniso"));
        assert!(pos("noniso") < pos("y_pos"));
    }

    #[test]
    fn executed_bcf_skips_empty_refsections() {
        let bcf = concat!(
            r#"<bcf:controlfile>"#,
            r#"<bcf:bibdata section="0"><bcf:datasource type="file" datatype="bibtex">refs.bib</bcf:datasource></bcf:bibdata>"#,
            r#"<bcf:section number="0"></bcf:section>"#,
            r#"<bcf:bibdata section="1"><bcf:datasource type="file" datatype="bibtex">refs.bib</bcf:datasource></bcf:bibdata>"#,
            r#"<bcf:section number="1"><bcf:citekey order="1">a</bcf:citekey></bcf:section>"#,
            r#"<bcf:datalist section="1" type="entry" name="none/global//global/global" sortingtemplatename="none"/>"#,
            r#"</bcf:controlfile>"#,
        );
        let bib = r"@article{a,author={Jane Doe},title={Section One},year=2025}";
        let prepared = prepare_from_controls("main.tex", |path| match path {
            "main.bcf" => Some(bcf.into()),
            "refs.bib" => Some(bib.into()),
            _ => None,
        });
        let bbl = &prepared.files["main.bbl"];
        assert!(!bbl.contains("\\refsection{0}"), "{bbl}");
        assert!(bbl.contains("\\refsection{1}"), "{bbl}");
    }

    #[test]
    fn bibliography_files_that_are_not_utf8_keep_their_bytes() {
        let dir = std::env::temp_dir().join(format!(
            "pitex-bst-latin1-{}",
            std::process::id()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let raw = b"% caf\xe9\nENTRY {} {} {}\n";
        for name in ["latin1.bst", "latin1.bib", "latin1.bbl"] {
            let file = dir.join(name);
            std::fs::write(&file, raw).unwrap();
            let text = read_regular_file_bounded(&file, 0, 1024).expect("decode latin1 text");
            assert_eq!(file_bytes(&text), raw, "{name}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn edtf_unspecified_digits_and_second_slash_rejection() {
        let map = |v: &str| -> BTreeMap<String, String> {
            parse_date_field("", v)
                .expect(v)
                .into_iter()
                .collect()
        };
        let dec = map("198X");
        assert_eq!(dec.get("year").map(String::as_str), Some("1980"));
        assert_eq!(dec.get("endyear").map(String::as_str), Some("1989"));
        assert_eq!(dec.get("dateunspecified").map(String::as_str), Some("yearindecade"));

        let cent = map("19XX");
        assert_eq!(cent.get("year").map(String::as_str), Some("1900"));
        assert_eq!(cent.get("endyear").map(String::as_str), Some("1999"));
        assert_eq!(cent.get("dateunspecified").map(String::as_str), Some("yearincentury"));

        let mon = map("2020-XX");
        assert_eq!(mon.get("year").map(String::as_str), Some("2020"));
        assert_eq!(mon.get("month").map(String::as_str), Some("1"));
        assert_eq!(mon.get("endmonth").map(String::as_str), Some("12"));
        assert_eq!(mon.get("dateunspecified").map(String::as_str), Some("monthinyear"));

        let day_leap = map("2020-02-XX");
        assert_eq!(day_leap.get("day").map(String::as_str), Some("1"));
        assert_eq!(day_leap.get("endday").map(String::as_str), Some("29"));
        assert_eq!(day_leap.get("dateunspecified").map(String::as_str), Some("dayinmonth"));

        let day_noleap = map("2021-02-XX");
        assert_eq!(day_noleap.get("endday").map(String::as_str), Some("28"));

        let day_year = map("2020-XX-XX");
        assert_eq!(day_year.get("month").map(String::as_str), Some("1"));
        assert_eq!(day_year.get("endmonth").map(String::as_str), Some("12"));
        assert_eq!(day_year.get("day").map(String::as_str), Some("1"));
        assert_eq!(day_year.get("endday").map(String::as_str), Some("31"));
        assert_eq!(day_year.get("dateunspecified").map(String::as_str), Some("dayinyear"));

        // Biber 2.19 gives these no date.
        for form in ["198X", "19XX", "2020-XX", "2020-XX-XX", "2021-06-XX"] {
            assert!(parse_date_field("", form).is_some(), "{form}");
            for unsupported in [
                format!("-{form}"),
                format!("{form}?"),
                format!("{form}~"),
                format!("{form}%"),
            ] {
                assert_eq!(parse_date_field("", &unsupported), None, "{unsupported}");
            }
        }
        // Signs and qualifiers still work on a date without unspecified digits.
        assert_eq!(map("-0190").get("dateera").map(String::as_str), Some("bce"));
        assert_eq!(map("2021-06-05?").get("dateuncertain").map(String::as_str), Some("true"));

        assert_eq!(parse_date_field("", "2018/2019/2020"), None);
    }

    #[test]
    fn bib_comments_string_edges_and_name_split_respect_mode() {
        // R19L-10 & R19L-37: % comments and @comment groups differ between Biber and BibTeX.
        let src = "% contact jane@example.org\n@comment{\n@book{a, title={InComment}}\n}\n%@book{b, title={PercentOut}}\n@book{c, title={Real}}\n";
        let (biber_entries, _, _, _) = parse_bib_with_macros(src, &BTreeMap::new(), true);
        assert_eq!(biber_entries.iter().map(|e| e.key.as_str()).collect::<Vec<_>>(), ["c"]);
        let (bibtex_entries, _, _, _) = parse_bib_with_macros(src, &BTreeMap::new(), false);
        assert_eq!(bibtex_entries.iter().map(|e| e.key.as_str()).collect::<Vec<_>>(), ["a", "b", "c"]);

        // R19L-17: @string preserves edge blanks until after concatenation.
        let str_src = r#"@string{p = "Proceedings of the "} @string{c = " Conference"} @inproceedings{k, booktitle = p # "31st" # c}"#;
        let (entries, _) = parse_bib(str_src);
        assert_eq!(field(&entries[0], "booktitle"), "Proceedings of the 31st Conference");

        // R19L-16: Biber takes only the first lowercase run as prefix; BibTeX takes up to the last.
        let b = name("José da Silva dos Santos", false);
        assert_eq!((b.given.as_str(), b.prefix.as_str(), b.family.as_str()), ("José", "da", "Silva dos Santos"));
        let t = name("José da Silva dos Santos", true);
        assert_eq!((t.given.as_str(), t.prefix.as_str(), t.family.as_str()), ("José", "da Silva dos", "Santos"));
    }

    #[test]
    fn biber_md5_hashes_match_biber_for_ascii_accented_braced_and_unicode() {
        for (raw, want) in [
            ("Smith, Alice", "eee72da1c6acd489d587984ffea324fd"),
            ("Müller, Jürgen", "00162bed44b55cdf8ac11fb4b8242f4c"),
            ("Mu\u{0308}ller, Ju\u{0308}rgen", "00162bed44b55cdf8ac11fb4b8242f4c"),
            ("{World Health Organization}", "531217507bec092b6ec36c0f78f46736"),
            ("van der Berg, Jr., Jean-Luc", "a43210b3fe83442447f6278298e0f045"),
            ("Doe, J.~K.", "4f5e0342c19baf4d4ceb6c88ff80f9e6"),
            ("홍길동", "d2b17c3cfbb03d8bf712200055411290"),
        ] {
            let n = name(raw, false);
            assert_eq!(bibliography_control::name_hash(&n, &bibliography_control::NAME_PARTS), want, "{raw}");
        }
    }

    #[test]
    fn r19_bcf_controls_inheritance_datamodel_labelalpha_prefix_and_biblist() {
        // R19L-03: synthetic global list only added when sortingtemplatename is in .bcf.
        let bcf_with_sort = concat!(
            r#"<bcf:controlfile>"#,
            r#"<bcf:options component="biblatex" type="global"><bcf:option><bcf:key>sortingtemplatename</bcf:key><bcf:value>nyt</bcf:value></bcf:option></bcf:options>"#,
            r#"<bcf:bibdata section="0"><bcf:datasource type="file" datatype="bibtex">refs.bib</bcf:datasource></bcf:bibdata>"#,
            r#"<bcf:section number="1"><bcf:citekey order="1">a</bcf:citekey></bcf:section>"#,
            r#"</bcf:controlfile>"#,
        );
        let ctrl = bibliography_control::read("main.tex", &mut |p| (p == "main.bcf").then(|| bcf_with_sort.into())).unwrap().unwrap();
        assert!(ctrl.sections.iter().any(|s| s.number == "1" && s.lists.iter().any(|l| l.name == "nyt/global//global/global")));
        let ctrl_v33 = bibliography_control::read("main.tex", &mut |p| match p {
            "main.bcf" => Some(bcf_with_sort.into()),
            "biblatex.sty" => Some("\\def\\blx@bblversion{3.3}".into()),
            _ => None,
        })
        .unwrap()
        .unwrap();
        assert!(ctrl_v33.sections.iter().any(|s| s.number == "1" && s.lists.iter().any(|l| l.name == "nyt/global//global/global/global")));

        let bcf_legacy = r#"<bcf:controlfile><bcf:bibdata section="0"><bcf:datasource type="file" datatype="bibtex">refs.bib</bcf:datasource></bcf:bibdata><bcf:section number="0"><bcf:citekey order="1">a</bcf:citekey></bcf:section></bcf:controlfile>"#;
        let legacy = bibliography_control::read("main.tex", &mut |p| (p == "main.bcf").then(|| bcf_legacy.into())).unwrap().unwrap();
        assert!(legacy.sections[0].lists.is_empty());

        // R19L-12, 13, 14, 15, 30, 31, 33, 61: end-to-end prepare_from_controls check.
        let bcf = [
            r#"<bcf:controlfile>"#,
            r#"<bcf:options component="biblatex" type="global">"#,
            r#"<bcf:option><bcf:key>sortingtemplatename</bcf:key><bcf:value>nyt</bcf:value></bcf:option>"#,
            r#"<bcf:option><bcf:key>useprefix</bcf:key><bcf:value>1</bcf:value></bcf:option>"#,
            r#"</bcf:options>"#,
            r#"<bcf:inheritance>"#,
            r#"<bcf:defaults inherit_all="true" override_target="false"/>"#,
            r#"<bcf:inherit><bcf:type_pair source="*" target="*"/><bcf:field source="note" skip="true"/></bcf:inherit>"#,
            r#"<bcf:inherit><bcf:type_pair source="proceedings" target="inproceedings"/><bcf:field source="title" target="booktitle"/></bcf:inherit>"#,
            r#"</bcf:inheritance>"#,
            r#"<bcf:datamodel><bcf:fields>"#,
            r#"<bcf:field fieldtype="list" datatype="name">illustrator</bcf:field>"#,
            r#"<bcf:field fieldtype="list" datatype="literal">archive</bcf:field>"#,
            r#"<bcf:field fieldtype="field" datatype="range">myrange</bcf:field>"#,
            &data_model(),
            r#"<bcf:field fieldtype="field" datatype="literal">shortjournal</bcf:field>"#,
            r#"</bcf:fields></bcf:datamodel>"#,
            r#"<bcf:labelalphatemplate type="global"><bcf:labelelement order="1"><bcf:labelpart substring_width="1">labelname</bcf:labelpart></bcf:labelelement><bcf:labelelement order="2"><bcf:labelpart substring_width="2" substring_side="right">year</bcf:labelpart></bcf:labelelement></bcf:labelalphatemplate>"#,
            r#"<bcf:labelalphanametemplate name="global"><bcf:namepart order="1">family</bcf:namepart></bcf:labelalphanametemplate>"#,
            r#"<bcf:bibdata section="0"><bcf:datasource type="file" datatype="bibtex">refs.bib</bcf:datasource></bcf:bibdata>"#,
            r#"<bcf:section number="0"><bcf:citekey order="1">a</bcf:citekey></bcf:section>"#,
            r#"<bcf:datalist section="0" name="nyt/global/PREF/global/global" type="entry" sortingtemplatename="nyt" labelprefix="P" labelalphanametemplatename="global"/>"#,
            r#"<bcf:datalist section="0" name="shortjournal:nyt/global//global/global" type="list" sortingtemplatename="nyt"><bcf:filter type="field">shortjournal</bcf:filter></bcf:datalist>"#,
            r#"</bcf:controlfile>"#,
        ]
        .concat();
        let bib = concat!(
            r#"@preamble{"\providecommand{\own}{OK}"}"#, "\n",
            r#"@conference{a, author={van der Aalst, Wil}, illustrator={Gray, Gil}, archive={Bonn and others}, myrange={1--5}, shortjournal={JLN}, url={https://ex.org/München}, year={2013}, crossref={p}}"#, "\n",
            r#"@proceedings{p, title={Proc}, note={SkipMe}, publisher={Press and others}, year={2013}}"#, "\n",
        );
        let prepared = prepare_from_controls("main.tex", |p| match p {
            "main.bcf" => Some(bcf.clone()),
            "refs.bib" => Some(bib.into()),
            _ => None,
        });
        let bbl = &prepared.files["main.bbl"];
        assert!(bbl.contains("\\preamble{%\n\\providecommand{\\own}{OK}%\n}"), "{bbl}");
        assert!(!bbl.contains("SkipMe"), "noinherit ignored: {bbl}");
        assert!(bbl.contains("\\field{booktitle}{Proc}"), "conference alias inheritance failed: {bbl}");
        assert!(bbl.contains("\\name{illustrator}{1}"), "{bbl}");
        assert!(bbl.contains("\\list{archive}{1}{{Bonn}}"), "{bbl}");
        assert!(bbl.contains("\\true{morearchive}"), "{bbl}");
        assert!(bbl.contains("\\true{morepublisher}"), "{bbl}");
        assert!(bbl.contains("\\field{myrange}{1\\bibrangedash 5}"), "{bbl}");
        assert!(bbl.contains("\\range{myrange}{5}"), "{bbl}");
        assert!(bbl.contains("\\field{labelalpha}{A13}"), "{bbl}");
        assert!(bbl.contains("\\field{labelprefix}{P}"), "{bbl}");
        assert!(bbl.contains("\\verb{urlraw}\n\\verb https://ex.org/München"), "{bbl}");
        assert!(bbl.contains("\\verb{url}\n\\verb https://ex.org/M%C3%BCnchen"), "{bbl}");
        assert!(bbl.contains("\\datalist[list]{shortjournal:nyt/global//global/global}"), "{bbl}");
    }

    #[test]
    fn r19_minted_guardrails_macro_color_and_post_para_synctex() {
        let main = concat!(
            "\\documentclass{article}\n",
            "\\usepackage[newfloat,section]{minted}\n",
            "\\setminted[python]{linenos = true}\n",
            "\\newcommand{\\code}[1]{\\mintinline{python}{#1}}\n",
            "\\DeclareRobustCommand{\\rcode}[1]{\\mintinline{python}{#1}}\n",
            "\\begin{document}\n",
            "Literal \\mintinline{python}{#1} keeps comment color.\n",
            "The code\n",
            "\\begin{minted}[mathescape = true]{python}\n",
            "# value $\\pi$\n",
            "a = 1\n",
            "  \\end{minted}\n",
            "sets two values.\n",
            "\\end{document}\n",
        );
        let prepared = prepare("main.tex", |p| (p == "main.tex").then(|| main.into()));
        let rewritten = &prepared.files["main.tex"];
        // Guardrail 8: macro gets \detokenize{#1}, literal outside macro keeps syntax color!
        assert!(rewritten.contains("\\newcommand{\\code}[1]{{\\ttfamily\\detokenize{#1}}}"), "{rewritten}");
        assert!(rewritten.contains("\\DeclareRobustCommand{\\rcode}[1]{{\\ttfamily\\detokenize{#1}}}"), "{rewritten}");
        assert!(rewritten.contains("Literal {\\ttfamily \\textcolor[rgb]{0.30,0.45,0.30}{\\#1}}"), "{rewritten}");
        // R19L-49: newfloat + section.
        assert!(rewritten.contains("\\DeclareFloatingEnvironment[fileext=lol,placement=tbp,within=section]{listing}"), "{rewritten}");
        // Guardrail 9: \input{...} stays on the \begin{minted} line with %\n AFTER it, and preserves line count!
        let orig_line = main.lines().position(|l| l == "sets two values.").unwrap();
        let new_line = rewritten.lines().position(|l| l == "sets two values.").unwrap();
        assert_eq!(new_line, orig_line, "line count shifted: {rewritten}");
        let begin_line = main.lines().position(|l| l.starts_with("\\begin{minted}")).unwrap();
        assert!(rewritten.lines().nth(begin_line).unwrap().starts_with("\\input{pitex-code-"), "{rewritten}");
        assert!(!rewritten.contains("\n\nsets two values."), "blank line introduced: {rewritten}");
        // R19L-52 & R19L-53: mathescape unescaped in comment, indented \end{minted} trimmed.
        let code_file = prepared.files.iter().find(|(k, _)| k.starts_with("pitex-code-")).unwrap().1;
        assert!(code_file.contains("numbers=left"), "{code_file}");
        assert!(code_file.contains("$\\pi$"), "{code_file}");
        assert!(!code_file.ends_with("  \n\\end{Verbatim}\n"), "{code_file}");
    }

    #[test]
    fn r22_bibtex_malformed_entry_recovers_at_next_entry() {
        let first = "@article{alpha, author = {Alpha, Ann}, title = {First title}, journal = {J. One}, year = 2001}\n";
        let second = "@book{bravo,\n  author = {Bravo, Bob},\n  title = {Second title},\n  publisher = {Springer},\n  year = 2002\n}\n";
        let last = "@article{charlie,\n  author = {Charlie, Cid},\n  title = {Third title},\n  journal = {J. Three},\n  year = 2003\n}\n";

        // Missing closing brace on bravo: keeps bravo's fields and parses charlie cleanly.
        let (entries, warnings) = parse_bib(&format!("{first}{}{last}", &second[..second.len() - 2]));
        assert_eq!(entries.iter().map(|e| e.key.as_str()).collect::<Vec<_>>(), ["alpha", "bravo", "charlie"]);
        assert_eq!(field(&entries[1], "year"), "2002");
        assert_eq!(field(&entries[2], "author"), "Charlie, Cid");
        assert!(!warnings.is_empty());

        // Commented-out entry in LaTeX % style: stops old on % and parses charlie cleanly.
        let commented = second.replace("bravo", "old").lines().map(|l| format!("% {l}\n")).collect::<String>();
        let (entries, warnings) = parse_bib(&format!("{first}{second}{commented}%%%%%%%%\n% MISC\n%%%%%%%%\n{last}"));
        let keys: Vec<&str> = entries.iter().map(|e| e.key.as_str()).collect();
        assert!(keys.contains(&"alpha") && keys.contains(&"bravo") && keys.contains(&"charlie"), "{keys:?}");
        let charlie = entries.iter().find(|e| e.key == "charlie").unwrap();
        assert_eq!(field(charlie, "title"), "Third title");
        assert!(!warnings.is_empty());

        // Missing comma between fields: keeps author & title, drops publisher & year, parses charlie.
        let (entries, warnings) = parse_bib(&format!("{first}{}{last}", second.replace("title},", "title}")));
        assert_eq!(entries.iter().map(|e| e.key.as_str()).collect::<Vec<_>>(), ["alpha", "bravo", "charlie"]);
        assert_eq!(field(&entries[1], "title"), "Second title");
        assert_eq!(field(&entries[1], "publisher"), "");
        assert_eq!(field(&entries[1], "year"), "");
        assert_eq!(field(&entries[2], "year"), "2003");
        assert!(!warnings.is_empty());

        // Unbalanced brace in quoted value: skips rest of bravo without swallowing charlie.
        let bad_quote = "@book{bravo, author = {Bravo, Bob}, title = \"Unclosed,\n year = 2002\n}\n";
        let (entries, warnings) = parse_bib(&format!("{first}{bad_quote}{last}"));
        assert_eq!(entries.iter().map(|e| e.key.as_str()).collect::<Vec<_>>(), ["alpha", "bravo", "charlie"]);
        assert_eq!(field(&entries[1], "author"), "Bravo, Bob");
        assert_eq!(field(&entries[1], "title"), "");
        assert_eq!(field(&entries[2], "title"), "Third title");
        assert!(!warnings.is_empty());

        // Biber mode still accepts % comments inside entries.
        let biber_percent = "@book{bravo,\n  author = {Bravo, Bob},\n  % comment\n  title = {Second title},\n  year = 2002\n}\n";
        let (entries, warnings, ..) = parse_bib_with_macros(biber_percent, &BTreeMap::new(), true);
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(field(&entries[0], "title"), "Second title");
    }

    #[test]
    fn r22_draft_bbl_ignores_macro_sorting_and_bcf_replaces_it() {
        let main = r"\usepackage[style=mine,backend=biber]{biblatex}\addbibresource{refs.bib}\nocite{*}";
        let bbx = "\\ProvidesFile{mine.bbx}\n\\RequireBibliographyStyle{numeric}\n\\newcommand*{\\mine@order}{ynt}\n\\ExecuteBibliographyOptions{sorting=\\mine@order}\n";
        let bib = "@book{b, author={Zoe}, title={B}, year=2001}\n@book{a, author={Ann}, title={A}, year=2020}\n";
        let draft = prepare("r22-sorting.tex", |p| match p {
            "r22-sorting.tex" => Some(main.into()),
            "mine.bbx" => Some(bbx.into()),
            "refs.bib" => Some(bib.into()),
            _ => None,
        });
        let draft_bbl = &draft.files["r22-sorting.bbl"];
        assert!(draft_bbl.contains("\\datalist[entry]{nty/global//global/global"), "{draft_bbl}");
        assert!(!draft_bbl.contains("\\mine@order"), "{draft_bbl}");

        // Second pass from .bcf replaces the draft with the expanded ynt template.
        let bcf = concat!(
            r#"<bcf:controlfile>"#,
            r#"<bcf:options component="biblatex" type="global"><bcf:option type="singlevalued"><bcf:key>sortingtemplatename</bcf:key><bcf:value>ynt</bcf:value></bcf:option></bcf:options>"#,
            r#"<bcf:sortingtemplate name="ynt"><bcf:sort order="1"><bcf:sortitem order="1">year</bcf:sortitem></bcf:sort></bcf:sortingtemplate>"#,
            r#"<bcf:bibdata section="0"><bcf:datasource type="file" datatype="bibtex">refs.bib</bcf:datasource></bcf:bibdata>"#,
            r#"<bcf:section number="0"><bcf:citekey order="1">*</bcf:citekey></bcf:section>"#,
            r#"<bcf:datalist section="0" name="ynt/global//global/global" type="entry" sortingtemplatename="ynt"/>"#,
            r#"</bcf:controlfile>"#,
        );
        let executed = prepare_from_controls("r22-sorting.tex", |p| match p {
            "r22-sorting.bcf" => Some(bcf.into()),
            "refs.bib" => Some(bib.into()),
            _ => None,
        });
        let real_bbl = &executed.files["r22-sorting.bbl"];
        assert!(real_bbl.contains("\\datalist[entry]{ynt/global//global/global}"), "{real_bbl}");
        assert!(real_bbl.find("\\entry{b}").unwrap() < real_bbl.find("\\entry{a}").unwrap(), "{real_bbl}");
    }

    #[test]
    fn r22_datamodel_preserves_declared_field_casing() {
        let model = format!(
            "<bcf:datamodel><bcf:fields>{}<bcf:field fieldtype=\"field\" datatype=\"literal\">distinctURL</bcf:field></bcf:fields></bcf:datamodel>",
            data_model()
        );
        let bib = "@book{a, author={Ann Aa}, title={One}, year=2001, distincturl={one.org}}\n@book{b, author={Bob Bb}, title={Two}, year=2002, DISTINCTURL={two.org}}\n";
        let prepared = biber_section(&model, r#"<bcf:citekey nocite="1">*</bcf:citekey>"#, "", bib);
        let bbl = &prepared.files["main.bbl"];
        assert!(bbl.contains("\\field{distinctURL}{one.org}"), "{bbl}");
        assert!(bbl.contains("\\field{distinctURL}{two.org}"), "{bbl}");
    }

    #[test]
    fn r22_missing_bib_leaves_bbl_to_tex_and_deleted_bib_drops_stale_bbl() {
        let tex = "\\begin{filecontents*}{\\jobname.bbl}\n\\begin{thebibliography}{1}\n\\bibitem{knuth} Knuth.\n\\end{thebibliography}\n\\end{filecontents*}\n\\cite{knuth}\\bibliographystyle{plain}\\bibliography{refs}";
        // No refs.bib on disk: do not pre-create an empty .bbl before pass 1.
        let missing = prepare("r22-filecontents.tex", |p| (p == "r22-filecontents.tex").then(|| tex.into()));
        assert!(!missing.files.contains_key("r22-filecontents.bbl"), "{:?}", missing.files);
        // Same after pass 1 control files when refs.bib still cannot be read.
        let after_pass = prepare_from_controls("r22-filecontents.tex", |p| match p {
            "r22-filecontents.aux" => Some("\\citation{knuth}\\bibdata{refs}\\bibstyle{plain}".into()),
            _ => None,
        });
        assert!(!after_pass.files.contains_key("r22-filecontents.bbl"), "{:?}", after_pass.files);

        // Guardrail: when refs.bib existed earlier and is later deleted, stale .bbl does not return.
        let plain_tex = "\\cite{a}\\bibliographystyle{plain}\\bibliography{refs}";
        let bib = "@book{a, author={Ann}, title={Book}, publisher={P}, year=2020}";
        let with_bib = prepare("r22-deleted-bib.tex", |p| match p {
            "r22-deleted-bib.tex" => Some(plain_tex.into()),
            "refs.bib" => Some(bib.into()),
            _ => None,
        });
        assert!(with_bib.files.contains_key("r22-deleted-bib.bbl"));
        let after_delete = prepare("r22-deleted-bib.tex", |p| match p {
            "r22-deleted-bib.tex" => Some(plain_tex.into()),
            _ => None,
        });
        assert!(!after_delete.files.contains_key("r22-deleted-bib.bbl"), "{:?}", after_delete.files);
    }

    #[cfg(pitex_native_icu)]
    #[test]
    fn r22_sortinithash_uses_locale_primary_key() {
        let extract_hash = |bbl: &str, key: &str| -> String {
            let entry = entry_text(bbl, key);
            entry
                .split("\\field{sortinithash}{")
                .nth(1)
                .and_then(|rest| rest.split('}').next())
                .unwrap_or("")
                .to_string()
        };
        let bib = concat!(
            "@book{a1, author={Adams, Ann}, title={T1}, year=2001}\n",
            "@book{a2, author={Ábel, Jan}, title={T2}, year=2001}\n",
            "@book{a3, author={åberg, Bo}, title={T3}, year=2001}\n",
            "@book{s1, author={Sand, Eve}, title={T4}, year=2001}\n",
            "@book{s2, author={Šimek, Petr}, title={T5}, year=2001}\n",
            "@book{v1, author={Vik, Per}, title={T6}, year=2001}\n",
            "@book{w1, author={Wahl, Ann}, title={T7}, year=2001}\n",
        );
        let nty = r#"<bcf:sortingtemplate name="nty"><bcf:sort order="1"><bcf:sortitem order="1">author</bcf:sortitem></bcf:sort></bcf:sortingtemplate>"#;
        let en = biber_section(nty, r#"<bcf:citekey nocite="1">*</bcf:citekey>"#, "", bib).files["main.bbl"].clone();
        assert_eq!(extract_hash(&en, "a1"), extract_hash(&en, "a2"), "Á folds to A in en_US: {en}");
        assert_eq!(extract_hash(&en, "a1"), extract_hash(&en, "a3"), "å folds to A in en_US: {en}");
        assert_eq!(extract_hash(&en, "s1"), extract_hash(&en, "s2"), "Š folds to S in en_US: {en}");
        assert_ne!(extract_hash(&en, "v1"), extract_hash(&en, "w1"), "V != W in en_US: {en}");

        let sv_opt = format!(
            r#"{nty}<bcf:options component="biblatex" type="global"><bcf:option type="singlevalued"><bcf:key>sortlocale</bcf:key><bcf:value>sv_SE</bcf:value></bcf:option></bcf:options>"#
        );
        let sv = biber_section(&sv_opt, r#"<bcf:citekey nocite="1">*</bcf:citekey>"#, "", bib).files["main.bbl"].clone();
        assert_eq!(extract_hash(&sv, "a1"), extract_hash(&sv, "a2"), "Á folds to A in sv_SE: {sv}");
        assert_ne!(extract_hash(&sv, "a1"), extract_hash(&sv, "a3"), "å is distinct from A in sv_SE: {sv}");
        assert_eq!(extract_hash(&sv, "v1"), extract_hash(&sv, "w1"), "V == W in sv_SE: {sv}");
        assert!(sv.find("\\entry{w1}").unwrap() < sv.find("\\entry{v1}").unwrap(), "Wahl sorts before Vik in sv_SE: {sv}");
    }

    #[test]
    fn r24p05_biber_conf_warning_and_invalidation() {
        assert!(is_database("biber.conf"));
        assert!(is_database(".biber.conf"));
        assert!(is_database("./biber.conf"));
        assert!(is_database("./.biber.conf"));

        let biblatex_tex = "\\usepackage[backend=biber]{biblatex}\\addbibresource{refs.bib}\\autocite{doe}";
        let bcf = concat!(
            r#"<bcf:controlfile>"#,
            r#"<bcf:bibdata section="0"><bcf:datasource type="file" datatype="bibtex">refs.bib</bcf:datasource></bcf:bibdata>"#,
            r#"<bcf:section number="0"><bcf:citekey order="1">doe</bcf:citekey></bcf:section>"#,
            r#"<bcf:datalist section="0" type="entry" name="nty/global//global/global" sortingtemplatename="nty"/>"#,
            r#"</bcf:controlfile>"#,
        );
        let bib = "@article{doe,author={Jane Doe},title={OrigTitle},year=2025}";
        let has_conf_warn = |warnings: &[String]| {
            warnings
                .iter()
                .any(|w| w.contains("biber.conf") && w.contains("not applied"))
        };

        // Absent biber.conf: no warning in either path.
        let mut files = BTreeMap::from([
            ("r24p05.tex".to_string(), biblatex_tex.to_string()),
            ("r24p05.bcf".to_string(), bcf.to_string()),
            ("refs.bib".to_string(), bib.to_string()),
        ]);
        let prep_absent = prepare("r24p05.tex", |p| files.get(p).cloned());
        assert!(!has_conf_warn(&prep_absent.warnings), "{:?}", prep_absent.warnings);
        let ctrl_absent = prepare_from_controls("r24p05.tex", |p| files.get(p).cloned());
        assert!(!has_conf_warn(&ctrl_absent.warnings), "{:?}", ctrl_absent.warnings);

        // Creating biber.conf immediately invalidates caches and warns in both paths.
        files.insert("biber.conf".into(), "<config/>".into());
        let prep_with_conf = prepare("r24p05.tex", |p| files.get(p).cloned());
        assert!(has_conf_warn(&prep_with_conf.warnings), "{:?}", prep_with_conf.warnings);
        assert_eq!(
            prep_with_conf
                .warnings
                .iter()
                .filter(|w| w.contains("biber.conf"))
                .count(),
            1
        );
        assert_eq!(prep_with_conf.bibliography_warning_count, prep_with_conf.warnings.len());
        let ctrl_with_conf = prepare_from_controls("r24p05.tex", |p| files.get(p).cloned());
        assert!(has_conf_warn(&ctrl_with_conf.warnings), "{:?}", ctrl_with_conf.warnings);

        // Removing biber.conf immediately clears the warning in both paths.
        files.remove("biber.conf");
        let prep_removed = prepare("r24p05.tex", |p| files.get(p).cloned());
        assert!(!has_conf_warn(&prep_removed.warnings), "{:?}", prep_removed.warnings);
        let ctrl_removed = prepare_from_controls("r24p05.tex", |p| files.get(p).cloned());
        assert!(!has_conf_warn(&ctrl_removed.warnings), "{:?}", ctrl_removed.warnings);

        // Hidden .biber.conf is also detected and warns.
        files.insert(".biber.conf".into(), "<config/>".into());
        let prep_dot = prepare("r24p05.tex", |p| files.get(p).cloned());
        assert!(
            prep_dot.warnings.iter().any(|w| w.contains(".biber.conf")),
            "{:?}",
            prep_dot.warnings
        );
        let ctrl_dot = prepare_from_controls("r24p05.tex", |p| files.get(p).cloned());
        assert!(
            ctrl_dot.warnings.iter().any(|w| w.contains(".biber.conf")),
            "{:?}",
            ctrl_dot.warnings
        );

        // Plain BibTeX does NOT warn even when biber.conf is present.
        let bibtex_files = BTreeMap::from([
            (
                "r24p05-bt.tex".to_string(),
                "\\bibliographystyle{plain}\\bibliography{refs}\\cite{doe}".to_string(),
            ),
            (
                "r24p05-bt.aux".to_string(),
                "\\citation{doe}\n\\bibstyle{plain}\n\\bibdata{refs}\n".to_string(),
            ),
            ("refs.bib".to_string(), bib.to_string()),
            ("biber.conf".to_string(), "<config/>".to_string()),
            (".biber.conf".to_string(), "<config/>".to_string()),
        ]);
        let bt_prep = prepare("r24p05-bt.tex", |p| bibtex_files.get(p).cloned());
        assert!(!has_conf_warn(&bt_prep.warnings), "{:?}", bt_prep.warnings);
        let bt_ctrl = prepare_from_controls("r24p05-bt.tex", |p| bibtex_files.get(p).cloned());
        assert!(!has_conf_warn(&bt_ctrl.warnings), "{:?}", bt_ctrl.warnings);
    }

    #[test]
    fn r24i01_prepare_from_controls_cache_hit_and_invalidation() {
        let bcf_a = concat!(
            r#"<bcf:controlfile>"#,
            r#"<bcf:bibdata section="0"><bcf:datasource type="file" datatype="bibtex">refs.bib</bcf:datasource></bcf:bibdata>"#,
            r#"<bcf:section number="0"><bcf:citekey order="1">a</bcf:citekey></bcf:section>"#,
            r#"<bcf:datalist section="0" type="entry" name="nty/global//global/global" sortingtemplatename="nty"/>"#,
            r#"</bcf:controlfile>"#,
        );
        let bcf_ab = bcf_a.replace(
            r#"<bcf:citekey order="1">a</bcf:citekey>"#,
            r#"<bcf:citekey order="1">a</bcf:citekey><bcf:citekey order="2">b</bcf:citekey>"#,
        );
        let mut files = BTreeMap::from([
            ("r24i01-ctrl.bcf".to_string(), bcf_a.to_string()),
            (
                "refs.bib".to_string(),
                "@article{a,author={Ann},title={TitleV1},year=2025}\n@article{b,author={Bob},title={Second},year=2024}".to_string(),
            ),
        ]);

        let before = CONTROL_PREPARE_MISSES.with(|c| c.get());
        let first = prepare_from_controls("r24i01-ctrl.tex", |p| files.get(p).cloned());
        assert_eq!(CONTROL_PREPARE_MISSES.with(|c| c.get()), before + 1);
        assert!(first.files["r24i01-ctrl.bbl"].contains("TitleV1"));

        // Identical inputs hit LAST_CONTROL_PREPARED without re-running.
        let second = prepare_from_controls("r24i01-ctrl.tex", |p| files.get(p).cloned());
        assert_eq!(CONTROL_PREPARE_MISSES.with(|c| c.get()), before + 1);
        assert_eq!(second.files, first.files);

        // Editing .bib invalidates immediately.
        files.insert(
            "refs.bib".into(),
            "@article{a,author={Ann},title={TitleV2},year=2025}\n@article{b,author={Bob},title={Second},year=2024}".into(),
        );
        let after_bib = prepare_from_controls("r24i01-ctrl.tex", |p| files.get(p).cloned());
        assert_eq!(CONTROL_PREPARE_MISSES.with(|c| c.get()), before + 2);
        assert!(after_bib.files["r24i01-ctrl.bbl"].contains("TitleV2"));

        // Editing .bcf invalidates immediately.
        files.insert("r24i01-ctrl.bcf".into(), bcf_ab);
        let after_bcf = prepare_from_controls("r24i01-ctrl.tex", |p| files.get(p).cloned());
        assert_eq!(CONTROL_PREPARE_MISSES.with(|c| c.get()), before + 3);
        assert!(after_bcf.files["r24i01-ctrl.bbl"].contains("\\entry{b}"));

        // Adding biber.conf invalidates immediately.
        files.insert("biber.conf".into(), "<config/>".into());
        let after_conf = prepare_from_controls("r24i01-ctrl.tex", |p| files.get(p).cloned());
        assert_eq!(CONTROL_PREPARE_MISSES.with(|c| c.get()), before + 4);
        assert!(after_conf.warnings.iter().any(|w| w.contains("biber.conf")));

        // BibTeX .bst edit invalidates immediately.
        let mut bt = BTreeMap::from([
            (
                "r24i01-bst.aux".to_string(),
                "\\citation{a}\n\\bibstyle{custom}\n\\bibdata{refs}\n".to_string(),
            ),
            (
                "refs.bib".to_string(),
                "@article{a,author={Ann},title={Paper},year=2025}".to_string(),
            ),
            (
                "custom.bst".to_string(),
                "ENTRY { title } {} {}\nFUNCTION {article} { \"STYLE_V1:\" title * write$ newline$ }\nREAD\nITERATE { call.type$ }\n".to_string(),
            ),
        ]);
        let bst1 = prepare_from_controls("r24i01-bst.tex", |p| bt.get(p).cloned());
        assert!(bst1.files["r24i01-bst.bbl"].contains("STYLE_V1:Paper"), "{:?}", bst1.files);
        let misses_after_bst1 = CONTROL_PREPARE_MISSES.with(|c| c.get());
        let bst1_hit = prepare_from_controls("r24i01-bst.tex", |p| bt.get(p).cloned());
        assert_eq!(CONTROL_PREPARE_MISSES.with(|c| c.get()), misses_after_bst1);
        assert_eq!(bst1_hit.files, bst1.files);

        bt.insert(
            "custom.bst".into(),
            "ENTRY { title } {} {}\nFUNCTION {article} { \"STYLE_V2:\" title * write$ newline$ }\nREAD\nITERATE { call.type$ }\n".into(),
        );
        let bst2 = prepare_from_controls("r24i01-bst.tex", |p| bt.get(p).cloned());
        assert_eq!(CONTROL_PREPARE_MISSES.with(|c| c.get()), misses_after_bst1 + 1);
        assert!(bst2.files["r24i01-bst.bbl"].contains("STYLE_V2:Paper"), "{:?}", bst2.files);
    }

    #[test]
    fn r24i01_prepare_body_edit_cache_hit_and_invalidation() {
        let mut files = BTreeMap::from([
            (
                "r24i01-body.tex".to_string(),
                "\\documentclass{article}\n\\bibliographystyle{plain}\n\\begin{document}\nHello v1 \\cite{a}.\n\\bibliography{refs}\n\\end{document}\n".to_string(),
            ),
            (
                "refs.bib".to_string(),
                "@article{a,author={Ann},title={Alpha},year=2025}\n@article{b,author={Bob},title={Beta},year=2024}".to_string(),
            ),
        ]);

        let before = BIB_CACHE_MISSES.with(|c| c.get());
        let first = prepare("r24i01-body.tex", |p| files.get(p).cloned());
        assert_eq!(BIB_CACHE_MISSES.with(|c| c.get()), before + 1);
        assert!(first.files["r24i01-body.bbl"].contains("Alpha"));

        // Body-only edit misses LAST_PREPARED (main.tex changed) but hits LAST_BIB.
        files.insert(
            "r24i01-body.tex".into(),
            "\\documentclass{article}\n\\bibliographystyle{plain}\n\\begin{document}\nHello edited prose v2 \\cite{a}.\n\\bibliography{refs}\n\\end{document}\n".into(),
        );
        let body_edit = prepare("r24i01-body.tex", |p| files.get(p).cloned());
        assert_eq!(BIB_CACHE_MISSES.with(|c| c.get()), before + 1);
        assert_eq!(body_edit.files["r24i01-body.bbl"], first.files["r24i01-body.bbl"]);

        // Editing refs.bib immediately invalidates LAST_BIB.
        files.insert(
            "refs.bib".into(),
            "@article{a,author={Ann},title={AlphaEdited},year=2025}\n@article{b,author={Bob},title={Beta},year=2024}".into(),
        );
        let bib_edit = prepare("r24i01-body.tex", |p| files.get(p).cloned());
        assert_eq!(BIB_CACHE_MISSES.with(|c| c.get()), before + 2);
        assert!(bib_edit.files["r24i01-body.bbl"].contains("AlphaEdited"));

        // Adding a new citation immediately invalidates LAST_BIB.
        files.insert(
            "r24i01-body.tex".into(),
            "\\documentclass{article}\n\\bibliographystyle{plain}\n\\begin{document}\nHello edited prose v2 \\cite{a} and \\cite{b}.\n\\bibliography{refs}\n\\end{document}\n".into(),
        );
        let new_cite = prepare("r24i01-body.tex", |p| files.get(p).cloned());
        assert_eq!(BIB_CACHE_MISSES.with(|c| c.get()), before + 3);
        assert!(new_cite.files["r24i01-body.bbl"].contains("Beta"));
    }

    #[test]
    fn r24i01_parsed_bib_cache_hit_invalidation_and_lru_eviction() {
        PARSED_BIB_CACHE.with_borrow_mut(|c| c.clear());
        let macros = BTreeMap::new();
        let make_bib = |i: usize| format!("@article{{k{i},author={{Author {i}}},title={{Title {i}}},year=2025}}");

        let before = PARSED_BIB_MISSES.with(|c| c.get());
        let b0 = make_bib(0);
        let (e0, _, _, _) = parse_bib_with_macros(&b0, &macros, false);
        assert_eq!(PARSED_BIB_MISSES.with(|c| c.get()), before + 1);
        assert_eq!(e0[0].key, "k0");

        // Identical call hits cache.
        let (e0_hit, _, _, _) = parse_bib_with_macros(&b0, &macros, false);
        assert_eq!(PARSED_BIB_MISSES.with(|c| c.get()), before + 1);
        assert_eq!(e0_hit[0].key, "k0");

        // Different mode (biber=true) or different style_macros misses cache.
        let _ = parse_bib_with_macros(&b0, &macros, true);
        assert_eq!(PARSED_BIB_MISSES.with(|c| c.get()), before + 2);
        let alt_macros = BTreeMap::from([("j".to_string(), "Journal".to_string())]);
        let _ = parse_bib_with_macros(&b0, &alt_macros, false);
        assert_eq!(PARSED_BIB_MISSES.with(|c| c.get()), before + 3);

        // Fill cache to exact capacity (16 entries), touch k0 so k1 becomes LRU, then add k16.
        PARSED_BIB_CACHE.with_borrow_mut(|c| c.clear());
        let base = PARSED_BIB_MISSES.with(|c| c.get());
        for i in 0..PARSED_BIB_CACHE_MAX {
            let _ = parse_bib_with_macros(&make_bib(i), &macros, false);
        }
        assert_eq!(PARSED_BIB_MISSES.with(|c| c.get()), base + PARSED_BIB_CACHE_MAX);
        assert_eq!(PARSED_BIB_CACHE.with_borrow(|c| c.len()), PARSED_BIB_CACHE_MAX);

        // Touch k0 (moves k0 to MRU; k1 is now LRU).
        let _ = parse_bib_with_macros(&make_bib(0), &macros, false);
        assert_eq!(PARSED_BIB_MISSES.with(|c| c.get()), base + PARSED_BIB_CACHE_MAX);

        // Inserting k16 evicts k1 while keeping capacity bounded at 16.
        let _ = parse_bib_with_macros(&make_bib(PARSED_BIB_CACHE_MAX), &macros, false);
        assert_eq!(PARSED_BIB_MISSES.with(|c| c.get()), base + PARSED_BIB_CACHE_MAX + 1);
        assert_eq!(PARSED_BIB_CACHE.with_borrow(|c| c.len()), PARSED_BIB_CACHE_MAX);

        // k0 is still cached (hit), whereas k1 was evicted (miss).
        let _ = parse_bib_with_macros(&make_bib(0), &macros, false);
        assert_eq!(PARSED_BIB_MISSES.with(|c| c.get()), base + PARSED_BIB_CACHE_MAX + 1);
        let _ = parse_bib_with_macros(&make_bib(1), &macros, false);
        assert_eq!(PARSED_BIB_MISSES.with(|c| c.get()), base + PARSED_BIB_CACHE_MAX + 2);
    }

    fn r25i01_authoryear_bcf(citekeys: &str) -> String {
        format!(
            concat!(
                r#"<bcf:controlfile>"#,
                r#"<bcf:options component="biblatex" type="global">"#,
                r#"<bcf:option type="singlevalued"><bcf:key>uniquename</bcf:key><bcf:value>full</bcf:value></bcf:option>"#,
                r#"<bcf:option type="singlevalued"><bcf:key>uniquelist</bcf:key><bcf:value>true</bcf:value></bcf:option>"#,
                r#"<bcf:option type="singlevalued"><bcf:key>sortingtemplatename</bcf:key><bcf:value>nyt</bcf:value></bcf:option>"#,
                r#"</bcf:options>"#,
                r#"<bcf:bibdata section="0"><bcf:datasource type="file" datatype="bibtex">refs.bib</bcf:datasource></bcf:bibdata>"#,
                "\n<bcf:section number=\"0\">\n{}\n</bcf:section>\n",
                r#"<bcf:datalist section="0" type="entry" name="nyt/global//global/global/global" sortingtemplatename="nyt" sortingnamekeytemplatename="global" uniquenametemplatename="global"/>"#,
                r#"</bcf:controlfile>"#,
            ),
            citekeys,
        )
    }

    #[test]
    fn r25i01_warm_cite_edit_reuses_single_section_bcf_template() {
        let bib = concat!(
            "@article{a1,author={Smith, Alice},title={First Paper},year=2025}\n",
            "@article{a2,author={Smith, Alice},title={Second Paper},year=2025}\n",
            "@article{b1,author={Smith, Alan},title={Third Paper},year=2025}\n",
        );
        let tex_v1 = "\\usepackage[style=authoryear]{biblatex}\\addbibresource{refs.bib}\\begin{document}\\cite{a1}\\end{document}";
        let tex_v2 = "\\usepackage[style=authoryear]{biblatex}\\addbibresource{refs.bib}\\begin{document}\\cite{a1}\\cite{a2}\\cite{b1}\\end{document}";
        let bcf_v1 = r25i01_authoryear_bcf(r#"  <bcf:citekey order="1">a1</bcf:citekey>"#);
        let bcf_v2 = r25i01_authoryear_bcf(
            r#"  <bcf:citekey order="1">a1</bcf:citekey>
  <bcf:citekey order="2">a2</bcf:citekey>
  <bcf:citekey order="3">b1</bcf:citekey>"#,
        );

        let main = "r25i01-reuse.tex";
        let _ = prepare(main, |p| match p {
            p if p == main => Some(tex_v1.into()),
            "refs.bib" => Some(bib.into()),
            _ => None,
        });
        let _ = prepare_from_controls(main, |p| match p {
            "r25i01-reuse.bcf" => Some(bcf_v1.clone()),
            "refs.bib" => Some(bib.into()),
            _ => None,
        });

        let warm = prepare(main, |p| match p {
            p if p == main => Some(tex_v2.into()),
            "refs.bib" => Some(bib.into()),
            _ => None,
        });
        let warm_bbl = &warm.files["r25i01-reuse.bbl"];

        let expected = prepare_from_controls("r25i01-reuse-expected.tex", |p| match p {
            "r25i01-reuse-expected.bcf" => Some(bcf_v2.clone()),
            "refs.bib" => Some(bib.into()),
            _ => None,
        });
        let expected_bbl = &expected.files["r25i01-reuse-expected.bbl"];

        let bootstrap = prepare("r25i01-reuse-boot.tex", |p| match p {
            "r25i01-reuse-boot.tex" => Some(tex_v2.into()),
            "refs.bib" => Some(bib.into()),
            _ => None,
        });
        let bootstrap_bbl = &bootstrap.files["r25i01-reuse-boot.bbl"];

        assert_ne!(expected_bbl, bootstrap_bbl);
        assert_eq!(warm_bbl, expected_bbl);
        assert!(warm_bbl.contains("nyt/global//global/global/global"), "{warm_bbl}");
        assert!(warm_bbl.contains("un=2,uniquepart=given"), "{warm_bbl}");
        assert!(warm_bbl.contains("\\field{extradate}{1}"), "{warm_bbl}");
        assert!(warm_bbl.contains("\\field{extradate}{2}"), "{warm_bbl}");
    }

    #[test]
    fn r25i01_invalidates_on_preamble_style_and_bib_edits() {
        let bib = concat!(
            "@article{a1,author={Smith, Alice},title={OldTitle},year=2025}\n",
            "@article{b1,author={Smith, Alan},title={SecondPaper},year=2024}\n",
        );
        let bib2 = "@article{c1,author={Jones, Carol},title={ExtraRes},year=2023}\n";
        let bcf_v1 = r25i01_authoryear_bcf(r#"  <bcf:citekey order="1">a1</bcf:citekey>"#);

        // 1. style=authoryear -> style=numeric must not reuse the old .bcf template.
        let style_main = "r25i01-style.tex";
        let _ = prepare(style_main, |p| match p {
            p if p == style_main => Some("\\usepackage[style=authoryear]{biblatex}\\addbibresource{refs.bib}\\cite{a1}".into()),
            "refs.bib" => Some(bib.into()),
            _ => None,
        });
        let _ = prepare_from_controls(style_main, |p| match p {
            "r25i01-style.bcf" => Some(bcf_v1.clone()),
            "refs.bib" => Some(bib.into()),
            _ => None,
        });
        let after_style = prepare(style_main, |p| match p {
            p if p == style_main => Some("\\usepackage[style=numeric]{biblatex}\\addbibresource{refs.bib}\\cite{a1}\\cite{b1}".into()),
            "refs.bib" => Some(bib.into()),
            _ => None,
        });
        let style_bbl = &after_style.files["r25i01-style.bbl"];
        assert!(!style_bbl.contains("nyt/global//global/global/global"), "{style_bbl}");
        assert!(style_bbl.contains("nty/global//global/global"), "{style_bbl}");

        // 2. sorting=nty -> sorting=ydnt must not reuse the old .bcf template.
        let sort_main = "r25i01-sort.tex";
        let sort_bcf = concat!(
            r#"<bcf:controlfile>"#,
            r#"<bcf:bibdata section="0"><bcf:datasource type="file" datatype="bibtex">refs.bib</bcf:datasource></bcf:bibdata>"#,
            r#"<bcf:section number="0"><bcf:citekey order="1">a1</bcf:citekey></bcf:section>"#,
            r#"<bcf:datalist section="0" type="entry" name="nty/global//global/global/global" sortingtemplatename="nty"/>"#,
            r#"</bcf:controlfile>"#,
        );
        let _ = prepare(sort_main, |p| match p {
            p if p == sort_main => Some("\\usepackage[sorting=nty]{biblatex}\\addbibresource{refs.bib}\\cite{a1}".into()),
            "refs.bib" => Some(bib.into()),
            _ => None,
        });
        let _ = prepare_from_controls(sort_main, |p| match p {
            "r25i01-sort.bcf" => Some(sort_bcf.into()),
            "refs.bib" => Some(bib.into()),
            _ => None,
        });
        let after_sort = prepare(sort_main, |p| match p {
            p if p == sort_main => Some("\\usepackage[sorting=ydnt]{biblatex}\\addbibresource{refs.bib}\\cite{a1}\\cite{b1}".into()),
            "refs.bib" => Some(bib.into()),
            _ => None,
        });
        let sort_bbl = &after_sort.files["r25i01-sort.bbl"];
        assert!(!sort_bbl.contains("nty/global//global/global/global"), "{sort_bbl}");
        assert!(sort_bbl.contains("ydnt/global//global/global"), "{sort_bbl}");

        // 3. Adding a new \addbibresource must not reuse the old .bcf template.
        let res_main = "r25i01-res.tex";
        let _ = prepare(res_main, |p| match p {
            p if p == res_main => Some("\\usepackage[style=authoryear]{biblatex}\\addbibresource{refs.bib}\\cite{a1}".into()),
            "refs.bib" => Some(bib.into()),
            _ => None,
        });
        let _ = prepare_from_controls(res_main, |p| match p {
            "r25i01-res.bcf" => Some(bcf_v1.clone()),
            "refs.bib" => Some(bib.into()),
            _ => None,
        });
        let after_res = prepare(res_main, |p| match p {
            p if p == res_main => Some("\\usepackage[style=authoryear]{biblatex}\\addbibresource{refs.bib}\\addbibresource{extra.bib}\\cite{a1}\\cite{c1}".into()),
            "refs.bib" => Some(bib.into()),
            "extra.bib" => Some(bib2.into()),
            _ => None,
        });
        let res_bbl = &after_res.files["r25i01-res.bbl"];
        assert!(!res_bbl.contains("nyt/global//global/global/global"), "{res_bbl}");
        assert!(res_bbl.contains("\\entry{c1}"), "{res_bbl}");

        // 4. Live .bib edit alongside a citation edit picks up the updated title and author immediately.
        let bib_main = "r25i01-bibedit.tex";
        let _ = prepare(bib_main, |p| match p {
            p if p == bib_main => Some("\\usepackage[style=authoryear]{biblatex}\\addbibresource{refs.bib}\\cite{a1}".into()),
            "refs.bib" => Some(bib.into()),
            _ => None,
        });
        let _ = prepare_from_controls(bib_main, |p| match p {
            "r25i01-bibedit.bcf" => Some(bcf_v1.clone()),
            "refs.bib" => Some(bib.into()),
            _ => None,
        });
        let edited_bib = bib
            .replace("OldTitle", "LiveEditedTitle")
            .replace("Smith, Alice", "Smith, Alicia");
        let after_bib = prepare(bib_main, |p| match p {
            p if p == bib_main => Some("\\usepackage[style=authoryear]{biblatex}\\addbibresource{refs.bib}\\cite{a1}\\cite{b1}".into()),
            "refs.bib" => Some(edited_bib.clone()),
            _ => None,
        });
        let bib_bbl = &after_bib.files["r25i01-bibedit.bbl"];
        assert!(bib_bbl.contains("nyt/global//global/global/global"), "{bib_bbl}");
        assert!(bib_bbl.contains("\\entry{b1}"), "{bib_bbl}");
        assert!(bib_bbl.contains("LiveEditedTitle"), "{bib_bbl}");
        assert!(bib_bbl.contains("Alicia"), "{bib_bbl}");
    }

    #[test]
    fn r25i01_falls_back_on_multi_refsection_sets_and_xml_special_keys() {
        let bib = concat!(
            "@article{a1,author={Smith, Alice},title={One},year=2025}\n",
            "@article{b1,author={Smith, Alan},title={Two},year=2025}\n",
        );

        // 1. Multi-refsection .bcf refuses template patching and falls back to bootstrap.
        let multi_main = "r25i01-multi.tex";
        let multi_bcf = concat!(
            r#"<bcf:controlfile>"#,
            r#"<bcf:bibdata section="0"><bcf:datasource type="file" datatype="bibtex">refs.bib</bcf:datasource></bcf:bibdata>"#,
            r#"<bcf:section number="0"><bcf:citekey order="1">a1</bcf:citekey></bcf:section>"#,
            r#"<bcf:section number="1"><bcf:citekey order="1">a1</bcf:citekey></bcf:section>"#,
            r#"<bcf:datalist section="0" type="entry" name="nyt/global//global/global/global" sortingtemplatename="nyt"/>"#,
            r#"<bcf:datalist section="1" type="entry" name="nyt/global//global/global/global" sortingtemplatename="nyt"/>"#,
            r#"</bcf:controlfile>"#,
        );
        let _ = prepare(multi_main, |p| match p {
            p if p == multi_main => Some("\\usepackage[style=authoryear]{biblatex}\\addbibresource{refs.bib}\\cite{a1}".into()),
            "refs.bib" => Some(bib.into()),
            _ => None,
        });
        let _ = prepare_from_controls(multi_main, |p| match p {
            "r25i01-multi.bcf" => Some(multi_bcf.into()),
            "refs.bib" => Some(bib.into()),
            _ => None,
        });
        let after_multi = prepare(multi_main, |p| match p {
            p if p == multi_main => Some("\\usepackage[style=authoryear]{biblatex}\\addbibresource{refs.bib}\\cite{a1}\\cite{b1}".into()),
            "refs.bib" => Some(bib.into()),
            _ => None,
        });
        let multi_bbl = &after_multi.files["r25i01-multi.bbl"];
        assert!(!multi_bbl.contains("nyt/global//global/global/global"), "{multi_bbl}");
        assert!(multi_bbl.contains("\\entry{b1}"), "{multi_bbl}");

        // 2. <bcf:citekey type="set"> refuses template patching.
        let set_main = "r25i01-set.tex";
        let set_bcf = r25i01_authoryear_bcf(
            r#"  <bcf:citekey order="1">a1</bcf:citekey>
  <bcf:citekey order="2" type="set" members="a1,b1">myset</bcf:citekey>"#,
        );
        let _ = prepare(set_main, |p| match p {
            p if p == set_main => Some("\\usepackage[style=authoryear]{biblatex}\\addbibresource{refs.bib}\\cite{a1}".into()),
            "refs.bib" => Some(bib.into()),
            _ => None,
        });
        let _ = prepare_from_controls(set_main, |p| match p {
            "r25i01-set.bcf" => Some(set_bcf.clone()),
            "refs.bib" => Some(bib.into()),
            _ => None,
        });
        let after_set = prepare(set_main, |p| match p {
            p if p == set_main => Some("\\usepackage[style=authoryear]{biblatex}\\addbibresource{refs.bib}\\cite{a1}\\cite{b1}".into()),
            "refs.bib" => Some(bib.into()),
            _ => None,
        });
        let set_bbl = &after_set.files["r25i01-set.bbl"];
        assert!(!set_bbl.contains("nyt/global//global/global/global"), "{set_bbl}");
        assert!(set_bbl.contains("\\entry{b1}"), "{set_bbl}");

        // 3. Citekeys containing XML-special characters refuse template patching.
        let simple_bcf = r25i01_authoryear_bcf(r#"  <bcf:citekey order="1">a1</bcf:citekey>"#);
        for bad in ["bad<key", "bad&key", "bad>key", "bad\"key", "bad'key", "bad\nkey", ""] {
            assert!(
                patch_single_section_bcf(&simple_bcf, &[bad.to_string()]).is_none(),
                "expected None for key {bad:?}"
            );
        }
        let xml_main = "r25i01-xmlkey.tex";
        let _ = prepare(xml_main, |p| match p {
            p if p == xml_main => Some("\\usepackage[style=authoryear]{biblatex}\\addbibresource{refs.bib}\\cite{a1}".into()),
            "refs.bib" => Some(bib.into()),
            _ => None,
        });
        let _ = prepare_from_controls(xml_main, |p| match p {
            "r25i01-xmlkey.bcf" => Some(simple_bcf.clone()),
            "refs.bib" => Some(bib.into()),
            _ => None,
        });
        let after_xml = prepare(xml_main, |p| match p {
            p if p == xml_main => Some("\\usepackage[style=authoryear]{biblatex}\\addbibresource{refs.bib}\\cite{a1}\\cite{b1}\\cite{bad<key}".into()),
            "refs.bib" => Some(bib.into()),
            _ => None,
        });
        let xml_bbl = &after_xml.files["r25i01-xmlkey.bbl"];
        assert!(!xml_bbl.contains("nyt/global//global/global/global"), "{xml_bbl}");
        assert!(xml_bbl.contains("\\entry{b1}"), "{xml_bbl}");
    }

    #[test]
    fn r25i01_macro_generated_citation_corrected_by_prepare_from_controls() {
        let bib = concat!(
            "@article{a1,author={Smith, Alice},title={First},year=2025}\n",
            "@article{b1,author={Smith, Alan},title={Second},year=2025}\n",
            "@article{c1,author={Jones, Carol},title={MacroHidden},year=2024}\n",
        );
        let main = "r25i01-macro.tex";
        let tex_v1 = "\\usepackage[style=authoryear]{biblatex}\\addbibresource{refs.bib}\\begin{document}\\cite{a1}\\end{document}";
        let tex_v2 = "\\usepackage[style=authoryear]{biblatex}\\addbibresource{refs.bib}\\newcommand{\\mycite}{\\cite{a1,b1}}\\newcommand{\\hiddencite}[1]{\\cite{#1}}\\begin{document}\\mycite\\hiddencite{c1}\\end{document}";
        let tex_v2_body_edit = tex_v2.replace("\\mycite", "Prose edit \\mycite");

        let bcf_v1 = r25i01_authoryear_bcf(r#"  <bcf:citekey order="1">a1</bcf:citekey>"#);
        let bcf_v2_full = r25i01_authoryear_bcf(
            r#"  <bcf:citekey order="1">a1</bcf:citekey>
  <bcf:citekey order="2">b1</bcf:citekey>
  <bcf:citekey order="3">c1</bcf:citekey>"#,
        );

        let _ = prepare(main, |p| match p {
            p if p == main => Some(tex_v1.into()),
            "refs.bib" => Some(bib.into()),
            _ => None,
        });
        let _ = prepare_from_controls(main, |p| match p {
            "r25i01-macro.bcf" => Some(bcf_v1.clone()),
            "refs.bib" => Some(bib.into()),
            _ => None,
        });

        // Pre-pass warm prepare sees source-level a1,b1 via template carryover, missing macro-hidden c1.
        let warm = prepare(main, |p| match p {
            p if p == main => Some(tex_v2.into()),
            "refs.bib" => Some(bib.into()),
            _ => None,
        });
        let warm_bbl = &warm.files["r25i01-macro.bbl"];
        assert!(warm_bbl.contains("\\entry{a1}") && warm_bbl.contains("\\entry{b1}"), "{warm_bbl}");
        assert!(!warm_bbl.contains("\\entry{c1}"), "{warm_bbl}");

        // Pass 1 writes the authoritative .bcf containing a1, b1, and c1; prepare_from_controls
        // produces the full bibliography and refreshes BBL_CACHE.
        let after_pass1 = prepare_from_controls(main, |p| match p {
            "r25i01-macro.bcf" => Some(bcf_v2_full.clone()),
            "refs.bib" => Some(bib.into()),
            _ => None,
        });
        let full_bbl = &after_pass1.files["r25i01-macro.bbl"];
        assert!(full_bbl.contains("\\entry{a1}"), "{full_bbl}");
        assert!(full_bbl.contains("\\entry{b1}"), "{full_bbl}");
        assert!(full_bbl.contains("\\entry{c1}"), "{full_bbl}");
        assert!(full_bbl.contains("nyt/global//global/global/global"), "{full_bbl}");
        assert!(full_bbl.contains("un=2,uniquepart=given"), "{full_bbl}");

        // A subsequent body-only edit keeps the refreshed BBL_CACHE entry with all three keys.
        let after_body = prepare(main, |p| match p {
            p if p == main => Some(tex_v2_body_edit.clone()),
            "refs.bib" => Some(bib.into()),
            _ => None,
        });
        assert_eq!(&after_body.files["r25i01-macro.bbl"], full_bbl);
    }
}
