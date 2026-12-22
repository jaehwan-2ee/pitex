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

    /// Milliseconds since the page count last grew.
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
}

/// BibTeX copies .bib bytes to the .bbl as they are. A byte that is not UTF-8
/// passes through the bibliography as this private character plus the byte.
const RAW_BYTE: u32 = 0x10_FF00;

fn bib_text(bytes: &[u8]) -> String {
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
    if path.extension().is_some_and(|extension| extension == "bib") {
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
        LAST_PREPARED.set(Some(PreparedInputs {
            main: main.to_string(),
            reads,
            prepared: prepared.clone(),
        }));
        prepared
    });
    reuse_executed_bbl(main, &mut result.files);
    result
}

fn prepare_uncached(main: &str, mut load: impl FnMut(&str) -> Option<String>) -> Prepared {
    let mut result = Prepared::default();
    let sources = collect_sources(main, &mut load);
    let combined = sources
        .values()
        .map(|s| uncomment(s))
        .collect::<Vec<_>>()
        .join("\n");
    bibliography(main, &combined, &mut load, &mut result, None);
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
        for (path, source) in sources {
            let rewritten = highlight_source(&path, &source, &mut load, &mut result);
            if rewritten != source {
                result.files.insert(path, rewritten);
            }
        }
    }
    if package_used(&combined, "microtype") {
        if let Some(original) = result.files.get(main).cloned().or_else(|| load(main)) {
            // Install the driver adapter only when the real engine primitives
            // are present. Native paragraph line breaking applies expansion.
            // The pdfLaTeX personality (no \XeTeXversion) keeps microtype's pdftex driver;
            // the hook is dropped as an argument so its unbalanced \ifMT@expansion is never scanned.
            let hook = r"\long\def\PitexKeep#1{#1}\long\def\PitexDrop#1{}\ifdefined\XeTeXversion\let\PitexMicrotype\PitexKeep\else\let\PitexMicrotype\PitexDrop\fi\PitexMicrotype{\ifdefined\PitexFontExpansion\AddToHook{package/microtype/after}{\expandafter\def\csname MT@setup@expansion\endcsname{\csname ifMT@expansion\endcsname\global\PitexFontExpansion=2 \global\PitexFontStretch=20 \global\PitexFontShrink=20 \global\PitexFontStep=1 \ifcsname MT@stretch\endcsname\ifnum\csname MT@stretch\endcsname>-1 \global\PitexFontStretch=\csname MT@stretch\endcsname\relax\fi\fi\ifcsname MT@shrink\endcsname\ifnum\csname MT@shrink\endcsname>-1 \global\PitexFontShrink=\csname MT@shrink\endcsname\relax\fi\fi\ifcsname MT@step\endcsname\ifnum\csname MT@step\endcsname>0 \global\PitexFontStep=\csname MT@step\endcsname\relax\fi\fi\fi}}\fi}";
            result
                .files
                .insert(main.to_string(), format!("{hook}{original}"));
        }
    }
    result
}

thread_local! {
    // Per main file: the last source-scan BBL and the executed-control BBL that replaced it.
    static BBL_CACHE: std::cell::RefCell<BTreeMap<String, (String, String)>> =
        const { std::cell::RefCell::new(BTreeMap::new()) };
}

fn bbl_name(main: &str) -> String {
    let job = Path::new(main).file_stem().unwrap_or_default().to_string_lossy();
    format!("{job}.bbl")
}

// Any change to main.bbl reruns TeX. The bootstrap is a pure function of the cited
// keys, the bibliography databases and the sorting options, so while it is unchanged
// the executed BBL still holds; refresh_embedded_bibliography corrects anything else.
fn reuse_executed_bbl(main: &str, files: &mut BTreeMap<String, String>) {
    BBL_CACHE.with_borrow_mut(|cache| {
        let Some(bbl) = files.get_mut(&bbl_name(main)) else {
            cache.remove(main);
            return;
        };
        match cache.get(main) {
            Some((bootstrap, executed)) if bootstrap == bbl => *bbl = executed.clone(),
            _ => {
                cache.insert(main.to_string(), (bbl.clone(), bbl.clone()));
            }
        }
    });
}

fn remember_executed_bbl(main: &str, files: &BTreeMap<String, String>) {
    if let Some(bbl) = files.get(&bbl_name(main)) {
        BBL_CACHE.with_borrow_mut(|cache| {
            if let Some((_, executed)) = cache.get_mut(main) {
                *executed = bbl.clone();
            }
        });
    }
}

// Actual TeX execution supplies expanded citation/resource names and section
// contexts. Source scanning is only the first-pass bootstrap.
pub fn prepare_from_controls(main: &str, load: impl FnMut(&str) -> Option<String>) -> Prepared {
    let result = prepare_from_controls_uncached(main, load);
    remember_executed_bbl(main, &result.files);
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
    let mut assembled = String::new();
    for section in &control.sections {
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
        let mut aliases = Vec::new();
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
            result.warnings.extend(prepared.warnings);
            if let Some(bbl) = prepared.files.get(&output) {
                if assembled.is_empty() {
                    assembled.push_str(bbl.split("\\refsection{").next().unwrap_or(""));
                }
                if let Some(start) = bbl.find("\\datalist[") {
                    if let Some(end) = bbl.rfind("\\enddatalist") {
                        let mut block = bbl[start..end + "\\enddatalist".len()].to_string();
                        if let (Some(open), Some(close)) = (block.find('{'), block.find('}')) {
                            block.replace_range(open + 1..close, &list.name);
                        }
                        if list.kind == "shorthand" {
                            block = block.replacen("\\datalist[entry]", "\\datalist[shorthand]", 1);
                        }
                        blocks.push(block);
                    }
                }
                for line in bbl.lines().filter(|line| line.starts_with("\\keyalias")) {
                    if !aliases.iter().any(|alias| alias == line) {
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
    i: usize,
    strings: BTreeMap<String, String>,
    warnings: Vec<String>,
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
            if self.s.as_bytes().get(self.i) == Some(&b'%') {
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
            && !b"=,{}()#\"".contains(&self.s.as_bytes()[self.i])
        {
            self.i += 1;
        }
        self.s[start..self.i].into()
    }
    fn value(&mut self) -> String {
        let mut output = String::new();
        loop {
            self.skip();
            if let Some((v, end)) = group(self.s, self.i, b'{', b'}') {
                output.push_str(&v);
                self.i = end;
            } else if self.s.as_bytes().get(self.i) == Some(&b'"') {
                self.i += 1;
                let start = self.i;
                let mut braces = 0;
                while self.i < self.s.len() {
                    match self.s.as_bytes()[self.i] {
                        b'\\' => {
                            self.i += 1;
                            self.advance_char();
                            continue;
                        }
                        b'{' => braces += 1,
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
                output.push_str(
                    self.strings
                        .get(&token.to_lowercase())
                        .map(String::as_str)
                        .unwrap_or(&token),
                );
            }
            self.skip();
            if self.s.as_bytes().get(self.i) != Some(&b'#') {
                break;
            }
            self.i += 1;
        }
        // BibTeX and Biber reduce every run of white space in a value, line
        // breaks included, to one space and drop it at both ends.
        output.split_ascii_whitespace().collect::<Vec<_>>().join(" ")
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
            let Some(p) = self.s[self.i..].find('@') else {
                break;
            };
            self.i += p + 1;
            let kind = self.token().to_lowercase();
            self.skip();
            let Some(open) = self.s.as_bytes().get(self.i).copied() else {
                break;
            };
            if open != b'{' && open != b'(' {
                self.advance_char();
                continue;
            }
            let close = if open == b'{' { b'}' } else { b')' };
            self.i += 1;
            if kind == "preamble" {
                let value = self.value();
                self.preamble.push_str(&value);
                while self.i < self.s.len() && self.s.as_bytes()[self.i] != close {
                    self.i += 1;
                }
                self.i += usize::from(self.i < self.s.len());
                continue;
            }
            if kind == "comment" {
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
                    let v = self.value();
                    self.strings.insert(key, v);
                }
                while self.i < self.s.len() && self.s.as_bytes()[self.i] != close {
                    self.i += 1;
                }
                self.i += usize::from(self.i < self.s.len());
                continue;
            }
            let key = self.key(close);
            self.skip();
            if self.s.as_bytes().get(self.i) == Some(&b',') {
                self.i += 1;
            }
            let mut fields = BTreeMap::new();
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
                if self.s.as_bytes()[self.i] == b',' {
                    self.i += 1;
                    continue;
                }
                let name = self.token().to_lowercase();
                self.skip();
                if name.is_empty() || self.s.as_bytes().get(self.i) != Some(&b'=') {
                    self.warnings
                        .push(format!("Malformed BibTeX field in '{key}'"));
                    if !matches!(
                        self.s.as_bytes().get(self.i).copied(),
                        Some(b) if b == close || b == b','
                    ) {
                        self.advance_char();
                    }
                    continue;
                }
                self.i += 1;
                let v = self.value();
                fields.insert(name, v);
            }
            entries.push(Entry { kind, key, fields });
        }
        entries
    }
}
#[cfg(test)]
fn parse_bib(s: &str) -> (Vec<Entry>, Vec<String>) {
    let (entries, warnings, _) = parse_bib_with_macros(s, &BTreeMap::new());
    (entries, warnings)
}
fn parse_bib_with_macros(
    s: &str,
    style_macros: &BTreeMap<String, String>,
) -> (Vec<Entry>, Vec<String>, String) {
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
    for m in months {
        strings.insert(m[..3].to_lowercase(), m.into());
    }
    strings.extend(style_macros.clone());
    let mut parser = BibParser {
        s,
        i: 0,
        strings,
        warnings: Vec::new(),
        preamble: String::new(),
    };
    let entries = parser.parse();
    (entries, parser.warnings, parser.preamble)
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
        if depth == 0 && s[i..].starts_with(delimiter) {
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
#[derive(Debug)]
struct Name {
    family: String,
    given: String,
    prefix: String,
    suffix: String,
    literal: bool,
}
fn name(s: &str) -> Name {
    if s.starts_with('{') && s.ends_with('}') {
        return Name {
            family: s[1..s.len() - 1].into(),
            given: String::new(),
            prefix: String::new(),
            suffix: String::new(),
            literal: true,
        };
    }
    let comma = split_top(s, ",");
    let (family, given, suffix) = if comma.len() > 1 {
        (
            comma[0].clone(),
            comma.last().unwrap().clone(),
            if comma.len() > 2 {
                comma[1].clone()
            } else {
                String::new()
            },
        )
    } else {
        let words = s.split_whitespace().collect::<Vec<_>>();
        if words.len() > 1 {
            let von = words[..words.len() - 1]
                .iter()
                .position(|word| word.chars().next().map(char::is_lowercase).unwrap_or(false))
                .unwrap_or(words.len() - 1);
            (
                words[von..].join(" "),
                words[..von].join(" "),
                String::new(),
            )
        } else {
            (s.into(), String::new(), String::new())
        }
    };
    let words = family.split_whitespace().collect::<Vec<_>>();
    let prefix_count = words
        .iter()
        .take_while(|w| w.chars().next().map(char::is_lowercase).unwrap_or(false))
        .count();
    Name {
        family: words[prefix_count..].join(" "),
        given,
        prefix: words[..prefix_count].join(" "),
        suffix,
        literal: false,
    }
}
fn names(s: &str) -> Vec<Name> {
    if s.is_empty() {
        Vec::new()
    } else {
        split_top(s, " and ").iter().map(|s| name(s)).collect()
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
fn author_label(e: &Entry) -> String {
    let ns = names(if field(e, "author").is_empty() {
        field(e, "editor")
    } else {
        field(e, "author")
    });
    match ns.len() {
        0 => field(e, "key").to_string(),
        1 => ns[0].family.clone(),
        2 => format!("{} and {}", ns[0].family, ns[1].family),
        _ => format!("{} et~al.", ns[0].family),
    }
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
    let mut all = BTreeMap::new();
    let mut database_order = Vec::new();
    let mut database = String::new();
    for resource in resources {
        for item in split_top(&resource, ",") {
            let path = if item.ends_with(".bib") {
                item
            } else {
                format!("{item}.bib")
            };
            if let Some(source) = load(&path) {
                database.push_str(&source);
                database.push('\n');
            } else {
                result
                    .warnings
                    .push(format!("Bibliography resource '{path}' is unavailable"));
            }
        }
    }
    if biblatex {
        // Biber writes UTF-8; a file it can read with other bytes declares a
        // Latin encoding in bibencoding.
        database = database.chars().map(|c| raw_byte(c).map_or(c, char::from)).collect();
    }
    let (parsed, warnings, preamble) = parse_bib_with_macros(&database, &style_macros);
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
    if let Some((document, _)) = control {
        bibliography_control::sourcemap(&mut all, document, &mut result.warnings);
    }
    inherit_parent_fields(&mut all, biblatex);
    let mut cited = Vec::new();
    let mut seen = BTreeSet::new();
    let mut all_cited = false;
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
    }
    let mut cited_aliases = Vec::new();
    for (_, keys) in occurrences {
        for key in keys.split(',').map(str::trim).filter(|key| !key.is_empty()) {
            if key == "*" {
                all_cited = true;
                continue;
            }
            let key = match aliases.get(key) {
                Some(target) => {
                    let alias = (key.to_string(), target.clone());
                    if !cited_aliases.contains(&alias) {
                        cited_aliases.push(alias);
                    }
                    target.as_str()
                }
                None => key,
            };
            if seen.insert(lookup(key)) {
                cited.push(key.to_string());
            }
        }
    }
    if all_cited {
        for key in &database_order {
            if seen.insert(lookup(key)) {
                cited.push(key.clone());
            }
        }
    }
    if !biblatex {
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
            entries.push(e);
        } else {
            result
                .warnings
                .push(format!("Citation '{key}' has no bibliography entry"));
        }
    }
    if let Some((_, list)) = control {
        if list.kind == "shorthand" {
            entries.retain(|entry| !field(entry, "shorthand").is_empty());
        }
    }
    let sorting = option_value(source, "sorting").unwrap_or_else(|| {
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
                    if let Some(sorting) = option_value(&template, "sorting") {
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
        bibliography_control::sort(&mut entries, list, document, &mut result.warnings)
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
            let n = format!("{} {}", author_label(e), field(e, "title")).to_lowercase();
            if sorting.starts_with('y') {
                format!("{} {n}", field(e, "year"))
            } else if sorting == "nyt" || sorting == "nyvt" {
                format!(
                    "{} {} {}",
                    author_label(e),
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
        biblatex_bbl(
            &entries,
            &cited_aliases,
            &sorting,
            load,
            control.map(|(document, _)| document),
            &mut result.warnings,
        )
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
/// Resolve crossref/xdata without mutating the input database. Chains are
/// followed up to eight levels; a round that inherits nothing ends it.
fn inherit_parent_fields(all: &mut BTreeMap<String, Entry>, biblatex: bool) {
    let parents = |e: &Entry| {
        ["xdata", "crossref"]
            .into_iter()
            .flat_map(|parent| field(e, parent).split(',').map(move |key| (parent, key)))
            .map(|(parent, key)| (parent, key.trim()))
            .filter(|(_, key)| !key.is_empty())
            .map(|(parent, key)| {
                (
                    parent,
                    if biblatex {
                        key.to_string()
                    } else {
                        key.to_lowercase()
                    },
                )
            })
            .collect::<Vec<_>>()
    };
    if all.values().all(|e| parents(e).is_empty()) {
        return;
    }
    for _ in 0..8 {
        let previous = all.clone();
        let mut inherited = false;
        for e in all.values_mut() {
            for (relation, key) in parents(e) {
                if let Some(p) = previous.get(&key) {
                    for (k, v) in &p.fields {
                        if k == "crossref" || k == "xdata" {
                            continue;
                        }
                        let targets = if biblatex && relation == "crossref" {
                            biblatex_inherited_fields(&p.kind, &e.kind, k)
                        } else {
                            vec![k.clone()]
                        };
                        for target in targets {
                            if !e.fields.contains_key(&target) {
                                e.fields.insert(target, v.clone());
                                inherited = true;
                            }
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
            format!("[{}({})]", author_label(e), field(e, "year"))
        } else if style == "alpha" {
            let letters = author_label(e)
                .chars()
                .filter(|c| c.is_alphabetic())
                .take(3)
                .collect::<String>();
            format!("[{letters}{}]", year_suffix(field(e, "year")))
        } else {
            String::new()
        };
        s.push_str(&format!("\\bibitem{label}{{{}}}\n", e.key));
        let author = names_text(if field(e, "author").is_empty() {
            field(e, "editor")
        } else {
            field(e, "author")
        });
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
fn stable_hash(s: &str) -> String {
    let mut h = 0xcbf29ce484222325u64;
    for b in s.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("{h:016x}")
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
// Biber joins the initials of a hyphenated name with \bibinithyphendelim,
// which prints "M.-W.".
fn initials(s: &str) -> String {
    s.split_whitespace()
        .filter_map(|word| {
            let parts = word
                .split('-')
                .filter_map(first_letter)
                .collect::<Vec<_>>();
            (!parts.is_empty()).then(|| format!("{}\\bibinitperiod", parts.join("\\bibinithyphendelim ")))
        })
        .collect::<Vec<_>>()
        .join("\\bibinitdelim ")
}
fn bib_year(e: &Entry) -> String {
    if !field(e, "year").is_empty() {
        field(e, "year").to_string()
    } else {
        field(e, "date").split(['-', '/']).next().unwrap_or("").to_string()
    }
}
fn alpha_label(e: &Entry) -> String {
    let ns = names(if field(e, "author").is_empty() {
        field(e, "editor")
    } else {
        field(e, "author")
    });
    // Past three names biblatex keeps only the first (maxalphanames=3,
    // minalphanames=1) and marks the cut with "+".
    let family = if ns.len() == 1 || ns.len() > 3 {
        let mut family = ns[0]
            .family
            .chars()
            .filter(|c| c.is_alphabetic())
            .take(3)
            .collect::<String>();
        if ns.len() > 3 {
            family.push('+');
        }
        family
    } else if !ns.is_empty() {
        ns.iter()
            .filter_map(|n| n.family.chars().find(|c| c.is_alphabetic()))
            .collect::<String>()
    } else {
        field(e, "title")
            .chars()
            .filter(|c| c.is_alphabetic())
            .take(3)
            .collect()
    };
    format!("{family}{}", year_suffix(&bib_year(e)))
}
/// The last two characters of a year, as alpha labels show it.
fn year_suffix(year: &str) -> &str {
    let start = year.char_indices().rev().nth(1).map_or(0, |(i, _)| i);
    &year[start..]
}
fn biblatex_bbl(
    entries: &[Entry],
    aliases: &[(String, String)],
    sorting: &str,
    load: &mut impl FnMut(&str) -> Option<String>,
    document: Option<&bibliography_control::Xml>,
    warnings: &mut Vec<String>,
) -> String {
    let package = load("biblatex.sty").unwrap_or_default();
    let version = package
        .split("\\def\\blx@bblversion{")
        .nth(1)
        .and_then(|s| s.split('}').next())
        .unwrap_or("3.2");
    // bbl format 3.3 (biblatex 3.21) adds a sixth refcontext part and a fourth \entry argument.
    let v33 = version
        .split_once('.')
        .and_then(|(major, minor)| Some((major.parse::<u32>().ok()?, minor.parse::<u32>().ok()?)))
        .is_some_and(|v| v >= (3, 3));
    let (context_tail, entry_tail) = if v33 { ("/global", "{}") } else { ("", "") };
    let mut s=format!("% $ biblatex auxiliary file $\n% $ biblatex bbl format version {version} $\n% Pitex in-process bibliography data\n\\refsection{{0}}\n\\datalist[entry]{{{sorting}/global//global/global{context_tail}}}\n");
    let mut alpha_labels = BTreeMap::new();
    for entry in entries {
        let alpha = if let Some(root) = document {
            bibliography_control::alpha_label(entry, root, warnings)
        } else {
            alpha_label(entry)
        };
        alpha_labels.insert(entry.key.clone(), alpha);
    }
    let mut date_counts = BTreeMap::<String, usize>::new();
    let mut alpha_counts = BTreeMap::<String, usize>::new();
    for e in entries {
        let date = format!("{}:{}", field(e, "author"), bib_year(e));
        *date_counts.entry(date).or_default() += 1;
        *alpha_counts
            .entry(alpha_labels[&e.key].clone())
            .or_default() += 1;
    }
    let mut date_seen = BTreeMap::<String, usize>::new();
    let mut alpha_seen = BTreeMap::<String, usize>::new();
    for e in entries {
        s.push_str(&format!(
            "\\entry{{{}}}{{{}}}{{}}{entry_tail}\n",
            e.key,
            if e.kind == "conference" {
                "inproceedings"
            } else {
                &e.kind
            }
        ));
        for role in ["author", "editor", "translator", "bookauthor"] {
            let ns = names(field(e, role));
            if ns.is_empty() {
                continue;
            }
            s.push_str(&format!("\\name{{{role}}}{{{}}}{{}}{{%\n", ns.len()));
            for n in ns {
                let hash = stable_hash(&format!("{} {}", n.family, n.given));
                s.push_str(&format!("{{{{hash={hash}}}{{family={{{}}}, familyi={{{}}}, given={{{}}}, giveni={{{}}}, prefix={{{}}}, prefixi={{{}}}, suffix={{{}}}, suffixi={{{}}}}}}}%\n",n.family,initials(&n.family),n.given,initials(&n.given),n.prefix,initials(&n.prefix),n.suffix,initials(&n.suffix)));
                let _ = n.literal;
            }
            s.push_str("}\n");
        }
        let hash = stable_hash(if field(e, "author").is_empty() {
            field(e, "editor")
        } else {
            field(e, "author")
        });
        for name in [
            "namehash",
            "fullhash",
            "bibnamehash",
            "authorbibnamehash",
            "authornamehash",
            "authorfullhash",
        ] {
            s.push_str(&format!("\\strng{{{name}}}{{{hash}}}\n"));
        }
        let label = if !field(e, "author").is_empty() {
            "author"
        } else {
            "editor"
        };
        s.push_str(&format!(
            "\\field{{labelnamesource}}{{{label}}}\n\\field{{labeltitlesource}}{{title}}\n"
        ));
        if !field(e, "year").is_empty() || !field(e, "date").is_empty() {
            s.push_str("\\field{extradatescope}{labelyear}\n\\field{labeldatesource}{}\n");
        }
        let date_key = format!("{}:{}", field(e, "author"), bib_year(e));
        if !bib_year(e).is_empty() && date_counts.get(&date_key).copied().unwrap_or(0) > 1 {
            let number = date_seen.entry(date_key).or_default();
            *number += 1;
            s.push_str(&format!("\\field{{extradate}}{{{number}}}\n"));
        }
        let alpha = alpha_labels[&e.key].clone();
        s.push_str(&format!("\\field{{labelalpha}}{{{alpha}}}\n"));
        if alpha_counts.get(&alpha).copied().unwrap_or(0) > 1 {
            let number = alpha_seen.entry(alpha).or_default();
            *number += 1;
            s.push_str(&format!("\\field{{extraalpha}}{{{number}}}\n"));
        }
        let sortinit = author_label(e).chars().next().unwrap_or('A');
        s.push_str(&format!(
            "\\field{{sortinit}}{{{sortinit}}}\n\\field{{sortinithash}}{{{hash}}}\n"
        ));
        for (key, value) in &e.fields {
            if [
                "author",
                "editor",
                "translator",
                "bookauthor",
                "crossref",
                "xdata",
                "entryset",
                "ids",
                "keywords",
                "options",
            ]
            .contains(&key.as_str())
            {
                continue;
            }
            let target = match key.as_str() {
                "journal" => "journaltitle",
                "address" => "location",
                "school" => "institution",
                _ => key,
            };
            if [
                "publisher",
                "location",
                "institution",
                "organization",
                "language",
            ]
            .contains(&target)
            {
                let items = split_top(value, " and ");
                s.push_str(&format!("\\list{{{target}}}{{{}}}{{", items.len()));
                for item in items {
                    s.push_str(&format!("{{{item}}}"));
                }
                s.push_str("}\n");
            } else if ["url", "doi", "eprint", "file"].contains(&target) {
                s.push_str(&format!(
                    "\\verb{{{target}}}\n\\verb {}\n\\endverb\n",
                    value
                ));
            } else if ["date", "urldate", "eventdate", "origdate"].contains(&target) {
                let prefix = target.trim_end_matches("date");
                // A range "start/end" gives endyear, endmonth and endday too.
                // Biber writes an empty year for an open side.
                let side = |date: &'_ str| if date == ".." { String::new() } else { date.to_string() };
                let (start, end) = match value.split_once('/') {
                    Some((start, end)) => (side(start), Some(side(end))),
                    None => (value.clone(), None),
                };
                for (k, v) in ["year", "month", "day"].iter().zip(start.split('-')) {
                    s.push_str(&format!("\\field{{{prefix}{k}}}{{{v}}}\n"));
                }
                for (k, v) in ["year", "month", "day"].iter().zip(end.iter().flat_map(|end| end.split('-'))) {
                    s.push_str(&format!("\\field{{{prefix}end{k}}}{{{v}}}\n"));
                }
            } else {
                let numeric_month = if target == "month" {
                    [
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
                    ]
                    .iter()
                    .position(|month| month.eq_ignore_ascii_case(value))
                    .map(|index| (index + 1).to_string())
                } else {
                    None
                };
                s.push_str(&format!(
                    "\\field{{{target}}}{{{}}}\n",
                    numeric_month.as_deref().unwrap_or(value)
                ));
            }
        }
        if !field(e, "keywords").is_empty() {
            s.push_str(&format!("\\keyw{{{}}}\n", field(e, "keywords")));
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

fn highlight_source(
    path: &str,
    source: &str,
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
            if let Some((_, end)) = group(&s, i, b'[', b']') {
                i = end;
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
                replacement.push_str(&format!("\\{command}{{fvextra,xcolor,float}}"));
                replacement.push_str(r"\ifdefined\listing\else\newfloat{listing}{tbp}{lol}\floatname{listing}{Listing}\fi\ifdefined\listoflistings\else\newcommand{\listoflistings}{\listof{listing}{List of Listings}}\fi ");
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
    let mut defaults = String::new();
    for command in ["setminted", "setmintedinline", "usemintedstyle"] {
        let needle = format!("\\{command}");
        let mut offset = 0;
        while let Some(p) = find_executable(&s, offset, &needle, true) {
            let mut i = p + needle.len();
            if let Some((_, end)) = group(&s, i, b'[', b']') {
                i = end;
            }
            if let Some((opts, end)) = group(&s, i, b'{', b'}') {
                defaults.push_str(&if command == "usemintedstyle" {
                    format!(",style={opts}")
                } else {
                    format!(",{opts}")
                });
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
        let mut aliases = Vec::new();
        while let Some(p) = find_executable(&s, offset, &needle, true) {
            let mut i = p + needle.len();
            let alias = group(&s, i, b'[', b']').map(|(name, end)| {
                i = end;
                name
            });
            let Some((language, end)) = group(&s, i, b'{', b'}') else {
                offset = i;
                continue;
            };
            i = end;
            let Some((options, end)) = group(&s, i, b'{', b'}') else {
                offset = i;
                continue;
            };
            let name = alias.unwrap_or_else(|| {
                format!("{language}{}", if environment { "code" } else { "inline" })
            });
            aliases.push((name, language, options));
            let replacement = "\n".repeat(s[p..end].bytes().filter(|b| *b == b'\n').count());
            s.replace_range(p..end, &replacement);
            offset = p + replacement.len();
        }
        for (alias, language, options) in aliases {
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
        let mut options = defaults.clone();
        if let Some((opts, end)) = group(&s, i, b'[', b']') {
            options.push_str(&format!(",{opts}"));
            i = end;
        }
        let Some((language, end)) = group(&s, i, b'{', b'}') else {
            offset = i;
            continue;
        };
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
            .unwrap_or(raw);
        number += 1;
        let name = format!("pitex-code-{}-{number}.tex", stable_hash(path));
        let rendered = highlight_block(code, &language, &options, &mut result.warnings);
        result.files.insert(name.clone(), rendered);
        let until = end + "\\end{minted}".len();
        let replacement = format!(
            "\\input{{{name}}}{}",
            "\n".repeat(s[p..until].bytes().filter(|b| *b == b'\n').count())
        );
        s.replace_range(p..until, &replacement);
        offset = p + replacement.len();
    }
    for command in ["inputminted", "mintinline", "mint"] {
        let needle = format!("\\{command}");
        let mut offset = 0;
        while let Some(p) = find_executable(&s, offset, &needle, true) {
            let mut i = p + needle.len();
            let mut options = defaults.clone();
            if let Some((opts, end)) = group(&s, i, b'[', b']') {
                options.push_str(&format!(",{opts}"));
                i = end;
            }
            let Some((lang, end)) = group(&s, i, b'{', b'}') else {
                offset = i;
                continue;
            };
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
            } else {
                format!(
                    "{{\\ttfamily {}}}",
                    highlight_inline(&value, &lang, &mut result.warnings)
                )
            };
            let replacement = format!(
                "{replacement}{}",
                "\n".repeat(s[p..end].bytes().filter(|b| *b == b'\n').count())
            );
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
    let mut first = 1usize;
    let mut last = usize::MAX;
    for item in split_top(options, ",") {
        let item = item.trim();
        if item.is_empty() {
            continue;
        }
        let (k, v) = item.split_once('=').unwrap_or((item, "true"));
        match k.trim() {
            "linenos" => {
                if v != "false" {
                    fv.push("numbers=left".into());
                }
            }
            "fontsize" | "numbersep" | "tabsize" | "frame" | "framesep" | "framerule"
            | "rulecolor" | "label" | "labelposition" | "breaklines" | "breakanywhere"
            | "firstnumber" | "stepnumber" | "numberblanklines" | "highlightlines"
            | "highlightcolor" | "mathescape" | "showspaces" | "showtabs" => {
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
                let escaped = tex_escape(line);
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
            "Research Group"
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
        let n = name("Ludwig van Beethoven");
        assert_eq!(n.prefix, "van");
        assert_eq!(n.family, "Beethoven");
        assert_eq!(n.given, "Ludwig");
        let n = name("von Last, Jr, First");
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
        assert!(prepared.files["main.tex"].contains("ifdefined\\PitexFontExpansion"));
        assert!(prepared.files["localstyle.sty"].contains("fvextra,xcolor,float"));
    }
    #[test]
    fn local_documentclass_loadclass_package_traversal() {
        let source = r"\documentclass{outer}";
        let outer = r"\ProvidesClass{outer}\LoadClass{inner}";
        let inner = r"\ProvidesClass{inner}\RequirePackage{babel,microtype,xcolor}";
        let prepared = prepare("main.tex", |path| match path {
            "main.tex" => Some(source.into()),
            "outer.cls" => Some(outer.into()),
            "inner.cls" => Some(inner.into()),
            _ => None,
        });
        assert!(prepared.files["main.tex"].contains("ifdefined\\PitexFontExpansion"));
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
        assert!(!searched_in_tex_tree("main.aux"));
        assert!(!searched_in_tex_tree("chapter.tex"));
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
        assert!(bbl.contains("\\field{year}{2019}\n\\field{endyear}{2020}\n\\field{endmonth}{05}"), "{bbl}");
        assert!(bbl.contains("\\field{labelalpha}{Aut19}"), "{bbl}");
        assert!(bbl.contains("\\field{year}{2015}\n\\field{endyear}{}\n"), "{bbl}");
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
                &mut warnings
            ),
            "Alp+01"
        );
        assert_eq!(
            bibliography_control::alpha_label(&entry("Ann Alpha and Bob Beta", "2003"), &root, &mut warnings),
            "AB03"
        );
        // Without useprefix the "de la" prefix stays out of the label.
        assert_eq!(
            bibliography_control::alpha_label(&entry("de la Fontaine, Jean", "2003"), &root, &mut warnings),
            "Fon03"
        );
        assert!(warnings.is_empty(), "{warnings:?}");
    }
}
