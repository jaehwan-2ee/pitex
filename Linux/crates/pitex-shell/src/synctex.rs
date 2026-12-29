//! Port of `SyncTeXSupport.swift` — in-process SyncTeX queries (the `synctex`
//! CLI only when the parse failed) with raw-output normalization into the
//! strict `SyncTeXQueryParser` record shape, and the fingerprint binding
//! derived from the `.synctex(.gz)` bytes.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use build_core::{
    DirectCommandPlan, EnvironmentPolicy, ProcessRunner, ProcessTermination,
    WorkingDirectoryPolicy,
};
use synctex_core::{
    ExactSyncTeXQuerySelector, ForwardSyncQuery, InverseSyncQuery, NormalizedSourcePath,
    PDFLocation, PDFPoint, SourceLocation, SyncTeXOutputBinding, SyncTeXQueryCandidate,
    SyncTeXQueryParser, SyncTeXRevision, SyncTeXInput,
};
use synctex_core::native::SyncTeXIndex;

#[cfg(windows)]
use synctex_core::windows_spelling_to_parser_path;
#[cfg(windows)]
use synctex_core::cli_workspace::{CliWorkspace, PDF_FILE};
use synctex_core::cli_workspace::{metadata_path, read_metadata, usable_companion_path};
use crate::model::standardize;

/// Strips a parser-form directory prefix from `path` without doubling a
/// trailing `'/'` when `root` already ends in `'/'` (such as `"/"` or a
/// Windows drive root `"/Z:/"`).
fn strip_parser_prefix<'a>(path: &'a str, root: &str) -> Option<&'a str> {
    let trimmed = root.trim_end_matches('/');
    path.strip_prefix(&format!("{trimmed}/"))
}

/// Re-roots a Windows path spelling (`C:\…`, `\\?\…`, `\\s\s`) to the
/// parser's absolute form. It does NOT expand 8.3 short names — two spellings
/// compare equal only when the transform yields the same string. Windows-only.
#[cfg(windows)]
fn parser_form(p: &Path) -> String {
    let raw = p.to_string_lossy();
    windows_spelling_to_parser_path(&raw).unwrap_or_else(|| raw.into_owned())
}
/// Does `child` name `ancestor` or live under it? Windows-only: compares the
/// re-rooted parser form (verbatim vs plain `\`/`/` spellings collapse); it
/// does not expand 8.3 short names. Non-Windows callers keep PathBuf
/// semantics.
#[cfg(windows)]
fn path_is_within(child: &Path, ancestor: &Path) -> bool {
    let (c, a) = (parser_form(child), parser_form(ancestor));
    c == a || strip_parser_prefix(&c, &a).is_some()
}


/// `path` as the exact text the synctex CLI gets, refused when it is not
/// UTF-8: a lossy name could name a sibling file or folder.
fn native_text(path: &Path) -> Result<String, SyncTeXSupportError> {
    path.to_str().map(str::to_owned).ok_or_else(|| {
        SyncTeXSupportError::Query(format!(
            "SyncTeX cannot use {} because its name is not valid UTF-8.",
            path.display()
        ))
    })
}

#[derive(Debug)]
pub enum SyncTeXSupportError {
    ToolUnavailable,
    NoBinding,
    NoResult,
    StaleResult,
    AmbiguousResult(usize),
    MissingMetadata,
    Query(String),
}
impl std::fmt::Display for SyncTeXSupportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ToolUnavailable => {
                write!(f, "The synctex command-line tool is not installed.")
            }
            Self::NoBinding => write!(
                f,
                "SyncTeX metadata has not been captured for the latest build."
            ),
            Self::NoResult => write!(f, "SyncTeX found no matching location."),
            Self::StaleResult => write!(f, "stale"),
            Self::AmbiguousResult(n) => write!(f, "ambiguous:{n}"),
            Self::MissingMetadata => write!(
                f,
                "The build did not produce a .synctex file next to the PDF."
            ),
            Self::Query(e) => write!(f, "{e}"),
        }
    }
}
impl std::error::Error for SyncTeXSupportError {}

#[derive(Debug, Clone)]
pub struct SyncTeXBinding {
    pub revision: SyncTeXRevision,
    pub output_hash: String,
    pub pdf_url: PathBuf,
    pub project_root: PathBuf,
    /// Absolute directory the build was invoked in — the base every
    /// recorded *relative* `Input:` path resolves against. For a
    /// `.pitex-live` output this is the source's directory, never the
    /// PDF's directory.
    pub source_root: PathBuf,
    /// Normalized `Input:` path → relocated file under the project root.
    pub source_paths: HashMap<String, PathBuf>,
    /// Normalized `Input:` path → the spelling the engine recorded. The
    /// SyncTeX parser does not resolve `..`, so queries pass this one.
    pub recorded_inputs: HashMap<String, String>,
    /// The recorded bytes of the `Input:` paths and the path each stands for,
    /// when a Windows engine wrote them in the ANSI code page. Settled once
    /// here, so the CLI queries mean the same files as `source_paths`.
    pub ansi_inputs: Option<HashMap<Vec<u8>, String>>,
    /// The `.synctex` parsed once for this build; queries answer from it.
    /// `None` when the in-process parse failed: queries run the CLI.
    pub index: Option<Arc<SyncTeXIndex>>,
}

/// mtime alone can't flag a rewrite that restores it; the inode + ctime
/// pair pins the file on Unix. Stable `std` exposes no Windows equivalent
/// (`MetadataExt::file_index`/`change_time` are still unstable), so the
/// Windows stamp is size + last-write time: a rebuild always moves the
/// write time, which is what the cache needs to see.
#[cfg(unix)]
type FileStamp = (u64, u64, u64, i64, i64, i64, i64);
#[cfg(windows)]
type FileStamp = (u64, u64);

#[cfg(unix)]
fn file_stamp(path: &Path) -> Result<FileStamp, SyncTeXSupportError> {
    use std::os::unix::fs::MetadataExt;
    let m = std::fs::metadata(path).map_err(|_| SyncTeXSupportError::MissingMetadata)?;
    Ok((m.dev(), m.ino(), m.len(), m.mtime(), m.mtime_nsec(), m.ctime(), m.ctime_nsec()))
}

#[cfg(windows)]
fn file_stamp(path: &Path) -> Result<FileStamp, SyncTeXSupportError> {
    use std::os::windows::fs::MetadataExt;
    let m = std::fs::metadata(path).map_err(|_| SyncTeXSupportError::MissingMetadata)?;
    Ok((m.file_size(), m.last_write_time()))
}

pub fn companion_usable(pdf: &Path) -> bool {
    usable_companion_path(pdf).is_some()
}

/// Refuses CLI fallback when `SyncTeXIndex::open` rejected a readable file on
/// the same fingerprint due to a budget/bomb condition (R15L-01), while still
/// permitting legitimate `.synctex.gz` files with >16x ratio up to CSyncTeX's
/// 128x `READ_BUDGET_GZIP_RATIO` cap.
fn refuse_unsafe_cli_fallback(pdf: &Path, metadata: &[u8]) -> Result<(), SyncTeXSupportError> {
    if has_cyclic_form_references(metadata) {
        return Err(SyncTeXSupportError::Query(
            "SyncTeX metadata contains cyclic form references.".into(),
        ));
    }
    let path = metadata_path(pdf);
    let is_gz = path.extension().is_some_and(|ext| ext == "gz");
    if is_gz {
        if let Ok(file_meta) = std::fs::metadata(&path) {
            let ratio_limit = file_meta.len().saturating_mul(128).max(1 << 20);
            if (metadata.len() as u64) > ratio_limit {
                return Err(SyncTeXSupportError::Query(
                    "SyncTeX gzip expansion ratio exceeds safety budget.".into(),
                ));
            }
        }
    }
    Ok(())
}

/// The tag and path bytes of every `Input:` line in `metadata`.
fn input_records(metadata: &[u8]) -> impl Iterator<Item = (&[u8], &[u8])> {
    metadata.split(|byte| *byte == b'\n').filter_map(|line| {
        let body = line.strip_suffix(b"\r").unwrap_or(line).strip_prefix(b"Input:")?;
        let separator = body.iter().position(|byte| *byte == b':')?;
        Some((&body[..separator], &body[separator + 1..]))
    })
}

/// The path each recorded `Input:` stands for when decoded with `ansi`.
/// One that `ansi` cannot read exactly, or that reads as two files, is left out.
fn ansi_input_paths(
    metadata: &[u8],
    source_root: &Path,
    ansi: impl Fn(&[u8]) -> Option<String>,
) -> HashMap<Vec<u8>, String> {
    input_records(metadata)
        .filter_map(|(_, path)| {
            let exists = |path: &str| source_root.join(path.trim()).is_file();
            Some((path.to_vec(), build_core::recorded_path(path, &ansi, exists)?))
        })
        .collect()
}

/// Resolves `Input:` records on Windows when an engine recorded paths in the
/// system ANSI code page rather than UTF-8. Returns `Some(map)` ONLY when at
/// least one `Input:` path is non-UTF-8 or `recorded_path` selects an ANSI
/// spelling that differs from its UTF-8 interpretation — keeping the fast
/// in-process index for UTF-8 engines (LuaLaTeX, UTF-8 XeLaTeX).
fn resolve_ansi_input_paths(
    metadata: &[u8],
    source_root: &Path,
    ansi: impl Fn(&[u8]) -> Option<String>,
) -> Option<HashMap<Vec<u8>, String>> {
    if !input_records(metadata).any(|(_, path)| !path.is_ascii()) {
        return None;
    }
    let resolved = ansi_input_paths(metadata, source_root, ansi);
    let needs_ansi = input_records(metadata).any(|(_, path)| match std::str::from_utf8(path) {
        Err(_) => true,
        Ok(utf8) => resolved.get(path).is_some_and(|chosen| chosen != utf8),
    });
    needs_ansi.then_some(resolved)
}

/// Detects cyclic SyncTeX form references (`<tag` transitively referencing
/// `ftag:`). Iterative 3-color DFS avoids stack overflow on deep chains.
fn has_cyclic_form_references(metadata: &[u8]) -> bool {
    let mut form_stack: Vec<i64> = Vec::new();
    let mut edges: HashMap<i64, Vec<i64>> = HashMap::new();
    let text = String::from_utf8_lossy(metadata);
    for raw_line in text.lines() {
        let line = raw_line.trim_end_matches('\r');
        if let Some(rest) = line.strip_prefix('<') {
            let digits = rest.as_bytes().iter().take_while(|b| b.is_ascii_digit()).count();
            if digits > 0 {
                if let Ok(tag) = rest[..digits].parse::<i64>() {
                    form_stack.push(tag);
                }
            }
        } else if line.starts_with('>') {
            form_stack.pop();
        } else if let Some(rest) = line.strip_prefix('f') {
            if let Some(&enclosing) = form_stack.last() {
                if let Some(colon) = rest.find(':') {
                    if let Ok(target) = rest[..colon].trim().parse::<i64>() {
                        edges.entry(enclosing).or_default().push(target);
                    }
                }
            }
        }
    }
    // 0 = unvisited, 1 = visiting (on current DFS path), 2 = finished.
    let mut state: HashMap<i64, u8> = HashMap::new();
    for &start in edges.keys() {
        if state.get(&start).copied().unwrap_or(0) != 0 {
            continue;
        }
        let mut stack: Vec<(i64, usize)> = vec![(start, 0)];
        state.insert(start, 1);
        while let Some((node, idx)) = stack.last_mut() {
            let next_target = edges.get(node).and_then(|targets| targets.get(*idx)).copied();
            if let Some(target) = next_target {
                *idx += 1;
                match state.get(&target).copied().unwrap_or(0) {
                    1 => return true,
                    0 => {
                        state.insert(target, 1);
                        stack.push((target, 0));
                    }
                    _ => {}
                }
            } else {
                state.insert(*node, 2);
                stack.pop();
            }
        }
    }
    false
}

/// `SyncTeXRunner` — resolves the tool once, runs queries, normalizes output.
pub struct SyncTeXRunner {
    runner: ProcessRunner,
    tool_path: Mutex<Option<String>>,
    digest_cache: Mutex<HashMap<PathBuf, (FileStamp, String)>>,
    binding_turn: Mutex<()>,
}
impl SyncTeXRunner {
    const ALLOWED_FIELDS: [&'static str; 11] = [
        "Input", "Line", "Column", "Output", "Page", "x", "y", "h", "v", "W", "H",
    ];

    pub fn new() -> Self {
        Self {
            runner: ProcessRunner::default(),
            tool_path: Mutex::new(None),
            digest_cache: Mutex::new(HashMap::new()),
            binding_turn: Mutex::new(()),
        }
    }

    /// Held for the length of one binding refresh, so refreshes run one at
    /// a time.
    pub fn binding_turn(&self) -> std::sync::MutexGuard<'_, ()> {
        self.binding_turn.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// `refreshBinding` — resolved root/pdf + SHA-256 output hash + the
    /// `.synctex` fingerprint (first 8 digest bytes, big-endian).
    /// `main_relative` is the project-relative build source
    /// ("manuscript/main.tex"): recorded *relative* inputs resolve
    /// against its directory — the directory the engine ran in — never
    /// the PDF's output directory.
    pub fn refresh_binding(
        &self,
        project_root: &Path,
        pdf_url: &Path,
        pdf_bytes: Option<&[u8]>,
        build_id: &str,
        main_relative: &str,
    ) -> Result<SyncTeXBinding, SyncTeXSupportError> {
        let root = standardize(project_root.to_path_buf());
        let pdf = standardize(pdf_url.to_path_buf());
        self.digest_cache.lock().unwrap().clear();
        let output_hash = match pdf_bytes {
            Some(bytes) if !bytes.is_empty() => sha256_hex(bytes),
            _ => self.file_digest(&pdf)?,
        };
        let fingerprint = self.synctex_fingerprint(&pdf)?;
        // Parse once per build: the index already holds the `Input:` table,
        // so the file is read again only when the parse left no index. An
        // index parsed from a file that changed under us would answer for
        // another build; drop it and let the CLI path validate.
        // The directory the engine was invoked in — `.` components
        // normalized, `..` kept only where they can't escape the root.
        let source_root = standardize(root.join(
            Path::new(main_relative)
                .parent()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default(),
        ));
        let raw_index = SyncTeXIndex::open(&pdf);
        let open_failed = raw_index.is_none();
        let fingerprint_unchanged = self.synctex_fingerprint(&pdf).ok() == Some(fingerprint);
        let mut index = raw_index.filter(|_| fingerprint_unchanged);
        let metadata = match index.as_ref().and_then(SyncTeXIndex::input_lines) {
            Some(metadata) => metadata,
            None => read_metadata(&pdf).map_err(|error| {
                if error.kind() == std::io::ErrorKind::InvalidData {
                    SyncTeXSupportError::Query(error.to_string())
                } else {
                    SyncTeXSupportError::MissingMetadata
                }
            })?,
        };
        if open_failed && fingerprint_unchanged {
            refuse_unsafe_cli_fallback(&pdf, &metadata)?;
        }
        // The in-process index takes and returns UTF-8 paths. Drop it ONLY
        // when Windows ANSI decoding actually selects a path differing from
        // UTF-8 (or raw bytes are not UTF-8), so LuaLaTeX / UTF-8 XeLaTeX keep
        // the fast in-process index without requiring the `synctex` CLI.
        let ansi_inputs = if cfg!(windows) {
            resolve_ansi_input_paths(&metadata, &source_root, build_core::ansi_text)
        } else {
            None
        };
        if ansi_inputs.is_some() {
            index = None;
        }
        // Parse inputs line by line — one malformed or unresolvable entry
        // (a relative path with a leading `..`, an empty path) is skipped
        // rather than discarding the whole metadata file.
        let mut inputs: Vec<SyncTeXInput> = Vec::new();
        let mut seen_tags = std::collections::HashSet::new();
        let mut recorded_inputs = HashMap::new();
        for (tag, path) in input_records(&metadata) {
            let parsed = (|| {
                let tag = std::str::from_utf8(tag).ok()?.trim().parse::<i64>().ok()?;
                let raw = match &ansi_inputs {
                    Some(paths) => paths.get(path)?.trim().to_string(),
                    None => String::from_utf8_lossy(path).trim().to_string(),
                };
                let path = NormalizedSourcePath::new(&raw).ok()?;
                seen_tags.insert(tag).then_some((SyncTeXInput { tag, path }, raw))
            })();
            if let Some((input, raw)) = parsed {
                recorded_inputs.entry(input.path.value.clone()).or_insert(raw);
                inputs.push(input);
            }
        }
        if inputs.is_empty() {
            return Err(SyncTeXSupportError::MissingMetadata);
        }
        inputs.sort_by_key(|i| i.tag);
        let original_root = derive_original_root(main_relative, &inputs);
        let source_paths =
            map_source_paths(&root, &source_root, original_root.as_deref(), &inputs);
        let index = index.map(Arc::new);
        Ok(SyncTeXBinding {
            revision: SyncTeXRevision::new(build_id, fingerprint)
                .map_err(|e| SyncTeXSupportError::Query(e.to_string()))?,
            output_hash,
            pdf_url: pdf,
            project_root: root,
            source_root,
            source_paths,
            recorded_inputs,
            ansi_inputs,
            index,
        })
    }

    /// `forward` — `synctex view -i line:col:source -o pdf`.
    pub fn forward(
        &self,
        binding: &SyncTeXBinding,
        source_url: &Path,
        line: i64,
        column: i64,
    ) -> Result<SyncTeXQueryCandidate, SyncTeXSupportError> {
        let resolved_source = standardize(source_url.to_path_buf());
        let input_path = match binding.source_paths.iter().find(|(_, v)| **v == resolved_source) {
            Some((k, _)) => binding.recorded_inputs.get(k).unwrap_or(k).clone(),
            // SyncTeX matches a path it does not know by its file name; that
            // would land in another file that is found here under its own path.
            None if binding.source_paths.values().any(|v| v.file_name() == resolved_source.file_name()) => {
                return Err(map_selector_error(synctex_core::SyncTeXQueryError::NoMatch));
            }
            None => native_text(&resolved_source)?,
        };
        let stdout = match &binding.index {
            Some(index) => {
                self.validate(binding)?;
                index
                    .view(&input_path, line, column, &binding.pdf_url.to_string_lossy())
                    .ok_or_else(|| SyncTeXSupportError::Query("SyncTeX query failed".into()))?
            }
            None => self.cli_view(binding, &input_path, line, column)?,
        };
        Self::forward_candidate(
            &stdout,
            binding,
            &resolved_source,
            line,
            column,
        )
    }

    /// The bound PDF and its metadata staged under ASCII names for the CLI.
    #[cfg(windows)]
    fn query_workspace(binding: &SyncTeXBinding) -> Result<CliWorkspace, SyncTeXSupportError> {
        match &binding.ansi_inputs {
            Some(paths) => CliWorkspace::prepare_named(&binding.pdf_url, &binding.source_root, paths),
            None => CliWorkspace::prepare(&binding.pdf_url, &binding.source_root),
        }
        .map_err(|e| SyncTeXSupportError::Query(e.to_string()))
    }

    /// Fallback when the in-process parse failed: the `synctex view` CLI.
    fn cli_view(
        &self,
        binding: &SyncTeXBinding,
        input_path: &str,
        line: i64,
        column: i64,
    ) -> Result<String, SyncTeXSupportError> {
        #[cfg(not(windows))]
        let (output_path, query_directory) = (
            native_text(&binding.pdf_url)?,
            native_text(&binding.source_root)?,
        );
        let synctex = self.resolved_tool()?;
        self.validate(binding)?;
        #[cfg(windows)]
        let workspace = Self::query_workspace(binding)?;
        #[cfg(windows)]
        let (input_path, output_path, query_directory) = (
            workspace.input_alias(input_path).map_err(|e| SyncTeXSupportError::Query(e.to_string()))?,
            PDF_FILE.to_owned(),
            workspace.directory().to_string_lossy().into_owned(),
        );
        let plan = DirectCommandPlan::new(
            synctex,
            vec![
                "view".into(),
                "-i".into(),
                format!("{line}:{column}:{input_path}"),
                "-o".into(),
                output_path,
            ],
            // The CLI resolves recorded relative Input paths against the
            // working directory — the invocation directory, not the PDF's.
            WorkingDirectoryPolicy::Explicit(query_directory),
            EnvironmentPolicy::Inherit {
                overrides: Self::query_environment(),
            },
        )
        .map_err(|e| SyncTeXSupportError::Query(e.to_string()))?;
        let result = self
            .runner
            .run(
                &plan,
                &binding.project_root,
                None,
                Some(Duration::from_secs(15)),
                None,
                None,
            )
            .map_err(|e| SyncTeXSupportError::Query(e.to_string()))?;
        self.validate(binding)?;
        let stdout = String::from_utf8_lossy(&result.standard_output).into_owned();
        #[cfg(windows)]
        let stdout = workspace.restore(&stdout)
            .map_err(|e| SyncTeXSupportError::Query(e.to_string()))?;
        Ok(stdout)
    }

    /// Parse and select the `synctex view` result for the bound PDF.
    fn forward_candidate(
        stdout: &str,
        binding: &SyncTeXBinding,
        resolved_source: &Path,
        line: i64,
        column: i64,
    ) -> Result<SyncTeXQueryCandidate, SyncTeXSupportError> {
        let normalized = Self::normalize(
            stdout,
            &[
                ("Input", resolved_source.to_string_lossy().into_owned()),
                ("Line", line.to_string()),
                ("Column", column.to_string()),
                ("Output", Self::parser_pdf_url(binding)),
            ],
            binding,
        );
        let document = SyncTeXQueryParser::parse(
            &normalized,
            &binding.project_root.to_string_lossy(),
            &SyncTeXOutputBinding::new(binding.revision.clone(), &binding.output_hash)
                .map_err(|e| SyncTeXSupportError::Query(e.to_string()))?,
        )
        .map_err(map_selector_error)?;
        // Windows: the resolved source and project root may disagree in
        // spelling (verbatim/8.3/long), so strip with a parser-form fallback.
        #[cfg(windows)]
        let source_path = NormalizedSourcePath::new(
            &strip_parser_prefix(
                &resolved_source.to_string_lossy(),
                &binding.project_root.to_string_lossy(),
            )
            .map(str::to_string)
            .or_else(|| {
                let source = parser_form(resolved_source);
                let root = parser_form(&binding.project_root);
                strip_parser_prefix(&source, &root).map(str::to_string)
            })
            .unwrap_or_else(|| resolved_source.to_string_lossy().into_owned()),
        )
        .map_err(|e| SyncTeXSupportError::Query(e.to_string()))?;
        #[cfg(not(windows))]
        let source_path = NormalizedSourcePath::new(
            strip_parser_prefix(
                &resolved_source.to_string_lossy(),
                &binding.project_root.to_string_lossy(),
            )
            .unwrap_or(&resolved_source.to_string_lossy()),
        )
        .map_err(|e| SyncTeXSupportError::Query(e.to_string()))?;
        let pdf_path = NormalizedSourcePath::new(&Self::parser_pdf_path(binding))
            .map_err(|e| SyncTeXSupportError::Query(e.to_string()))?;
        ExactSyncTeXQuerySelector::forward(
            &document.candidates[..document.candidates.len().min(1)],
            &ForwardSyncQuery {
                revision: binding.revision.clone(),
                source: SourceLocation::new(source_path, line, column)
                    .map_err(|e| SyncTeXSupportError::Query(e.to_string()))?,
                expected_pdf: pdf_path,
            },
            &binding.output_hash,
        )
        .map_err(map_selector_error)
    }

    /// Project-relative path the strict query parser sees for the bound
    /// PDF. An editing preview lives in its session directory outside the
    /// project, so it goes by its file name; `validate` pins the exact
    /// bytes (SHA-256 and SyncTeX fingerprint) around every query.
    fn parser_pdf_path(binding: &SyncTeXBinding) -> String {
        // spelling-agnostic: on Windows the bound pdf and project root can be
        // canonicalized into different spellings (verbatim/8.3/long), so
        // compare the re-rooted parser form, not PathBuf::strip_prefix.
        #[cfg(windows)]
        {
            let (pdf, root) = (parser_form(&binding.pdf_url), parser_form(&binding.project_root));
            if let Some(rel) = strip_parser_prefix(&pdf, &root).filter(|rel| !rel.is_empty()) {
                return rel.to_string();
            }
            return binding
                .pdf_url
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
        }
        #[cfg(not(windows))]
        match binding.pdf_url.strip_prefix(&binding.project_root) {
            Ok(relative) => relative.to_string_lossy().into_owned(),
            Err(_) => binding
                .pdf_url
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
        }
    }

    fn parser_pdf_url(binding: &SyncTeXBinding) -> String {
        binding
            .project_root
            .join(Self::parser_pdf_path(binding))
            .to_string_lossy()
            .into_owned()
    }

    /// `inverse` — `synctex edit -o page:x:y:pdf`.
    pub fn inverse(
        &self,
        binding: &SyncTeXBinding,
        page: i64,
        point: &PDFPoint,
    ) -> Result<SyncTeXQueryCandidate, SyncTeXSupportError> {
        let stdout = match &binding.index {
            Some(index) => {
                self.validate(binding)?;
                index
                    .edit(page, point.x, point.y, &binding.pdf_url.to_string_lossy())
                    .ok_or_else(|| SyncTeXSupportError::Query("SyncTeX query failed".into()))?
            }
            None => self.cli_edit(binding, page, point)?,
        };
        Self::inverse_candidate(&stdout, binding, page, point)
    }

    /// Fallback when the in-process parse failed: the `synctex edit` CLI.
    fn cli_edit(
        &self,
        binding: &SyncTeXBinding,
        page: i64,
        point: &PDFPoint,
    ) -> Result<String, SyncTeXSupportError> {
        #[cfg(not(windows))]
        let (output_path, query_directory) = (
            native_text(&binding.pdf_url)?,
            native_text(&binding.source_root)?,
        );
        let synctex = self.resolved_tool()?;
        self.validate(binding)?;
        #[cfg(windows)]
        let workspace = Self::query_workspace(binding)?;
        #[cfg(windows)]
        let (output_path, query_directory) = (
            PDF_FILE.to_owned(), workspace.directory().to_string_lossy().into_owned(),
        );
        let plan = DirectCommandPlan::new(
            synctex,
            vec![
                "edit".into(),
                "-o".into(),
                format!(
                    "{page}:{}:{}:{}",
                    point.x,
                    point.y,
                    output_path
                ),
            ],
            WorkingDirectoryPolicy::Explicit(query_directory),
            EnvironmentPolicy::Inherit {
                overrides: Self::query_environment(),
            },
        )
        .map_err(|e| SyncTeXSupportError::Query(e.to_string()))?;
        let result = self
            .runner
            .run(
                &plan,
                &binding.project_root,
                None,
                Some(Duration::from_secs(15)),
                None,
                None,
            )
            .map_err(|e| SyncTeXSupportError::Query(e.to_string()))?;
        self.validate(binding)?;
        let stdout = String::from_utf8_lossy(&result.standard_output).into_owned();
        #[cfg(windows)]
        let stdout = workspace.restore(&stdout)
            .map_err(|e| SyncTeXSupportError::Query(e.to_string()))?;
        Ok(stdout)
    }

    /// Parse and select the `synctex edit` result for the bound PDF.
    fn inverse_candidate(
        stdout: &str,
        binding: &SyncTeXBinding,
        page: i64,
        point: &PDFPoint,
    ) -> Result<SyncTeXQueryCandidate, SyncTeXSupportError> {
        let normalized = Self::normalize(
            stdout,
            &[
                ("Column", "0".to_string()),
                ("Page", page.to_string()),
                ("x", point.x.to_string()),
                ("y", point.y.to_string()),
                ("h", point.x.to_string()),
                ("v", point.y.to_string()),
                ("W", "0".to_string()),
                ("H", "0".to_string()),
                ("Output", Self::parser_pdf_url(binding)),
            ],
            binding,
        );
        let document = SyncTeXQueryParser::parse(
            &normalized,
            &binding.project_root.to_string_lossy(),
            &SyncTeXOutputBinding::new(binding.revision.clone(), &binding.output_hash)
                .map_err(|e| SyncTeXSupportError::Query(e.to_string()))?,
        )
        .map_err(map_selector_error)?;
        let pdf_path = NormalizedSourcePath::new(&Self::parser_pdf_path(binding))
            .map_err(|e| SyncTeXSupportError::Query(e.to_string()))?;
        let candidate = ExactSyncTeXQuerySelector::inverse(
            &document.candidates[..document.candidates.len().min(1)],
            &InverseSyncQuery {
                revision: binding.revision.clone(),
                pdf: PDFLocation::new(pdf_path, page, point.clone())
                    .map_err(|e| SyncTeXSupportError::Query(e.to_string()))?,
            },
            &binding.output_hash,
            2.0,
        )
        .map_err(map_selector_error)?;
        Ok(candidate)
    }

    fn query_environment() -> HashMap<String, String> {
        #[cfg(windows)]
        {
            // Query workspaces contain private aliases, so only the native
            // result protocol may consume them. The app opens its own viewer.
            return [("SYNCTEX_VIEWER".to_owned(), String::new()),
                    ("SYNCTEX_EDITOR".to_owned(), String::new())].into_iter().collect();
        }
        #[cfg(not(windows))]
        HashMap::new()
    }

    /// `validate` — the fingerprint and the PDF bytes must still match the
    /// bound artifacts or every query result is stale.
    fn validate(&self, binding: &SyncTeXBinding) -> Result<(), SyncTeXSupportError> {
        let fingerprint = self.synctex_fingerprint(&binding.pdf_url)
            .map_err(|_| SyncTeXSupportError::StaleResult)?;
        let digest = self.file_digest(&binding.pdf_url).map_err(|_| SyncTeXSupportError::StaleResult)?;
        if fingerprint != binding.revision.fingerprint || digest != binding.output_hash
        {
            return Err(SyncTeXSupportError::StaleResult);
        }
        Ok(())
    }

    /// `normalize` — verbatim: drop non-allowed fields, fill missing from the
    /// query, prepend version+fingerprint headers, resolve Input/Output paths.
    fn normalize(
        raw: &str,
        query_fields: &[(&str, String)],
        binding: &SyncTeXBinding,
    ) -> String {
        let mut normalized = format!(
            "SyncTeX Version:1\nSyncTeX Fingerprint:{}\n",
            binding.revision.fingerprint
        );
        let mut in_block = false;
        let mut fields: Vec<(String, String)> = Vec::new();

        let flush = |fields: &[(String, String)], normalized: &mut String| {
            if fields.is_empty() {
                return;
            }
            normalized.push_str("SyncTeX result begin\n");
            for key in Self::ALLOWED_FIELDS {
                let value = fields
                    .iter()
                    .find(|(k, _)| k == key)
                    .map(|(_, v)| v.clone())
                    .or_else(|| {
                        query_fields
                            .iter()
                            .find(|(k, _)| *k == key)
                            .map(|(_, v)| v.clone())
                    });
                if let Some(value) = value {
                    normalized.push_str(&format!("{key}:{value}\n"));
                }
            }
            normalized.push_str("SyncTeX result end\n");
        };

        for raw_line in raw.split('\n') {
            let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
            if line == "SyncTeX result begin" {
                in_block = true;
                fields.clear();
                continue;
            }
            if line == "SyncTeX result end" {
                if in_block {
                    flush(&fields, &mut normalized);
                }
                in_block = false;
                continue;
            }
            if !in_block {
                continue;
            }
            let Some(sep) = line.find(':') else { continue };
            let key = &line[..sep];
            let mut value = line[sep + 1..].to_string();
            #[cfg(windows)]
            if key == "Input" {
                // Restored Input records keep the original identity. Map
                // backslash spellings too before strict project containment.
                let raw = NormalizedSourcePath::new(&value).map(|p| p.value).unwrap_or_else(|_| value.clone());
                if let Some(mapped) = binding.source_paths.get(&raw) {
                    value = standardize(mapped.clone()).to_string_lossy().replace('\\', "/");
                }
            }
            // The CLI encloses all ranked hits in one begin/end pair. Each
            // repeated Output starts another hit; keep that ranking instead
            // of overwriting the best hit with the last one.
            if key == "Output" && fields.iter().any(|(k, _)| k == "Output") {
                flush(&fields, &mut normalized);
                fields.clear();
            }
            // `synctex` emits Column:-1 for whole-line hits; the normalized
            // format requires nonnegative values, so the query fallback wins.
            if key == "Column" && value.starts_with('-') {
                continue;
            }
            // Canonicalize CLI paths exactly like the binding root, relocating
            // recorded Input paths through the source map when possible.
            // Leave invalid paths intact for the strict parser to reject.
            if (key == "Input" || key == "Output")
                && !value.contains('\\')
                && !value.contains('\0')
            {
                let path = NormalizedSourcePath::new(&value)
                    .map(|p| p.value)
                    .unwrap_or_else(|_| value.clone());
                let mapped = if key == "Input" {
                    binding.source_paths.get(&path).cloned()
                } else {
                    None
                };
                let candidate = mapped.unwrap_or_else(|| {
                    if Path::new(&value).is_absolute() {
                        PathBuf::from(&value)
                    } else {
                        binding.source_root.join(&value)
                    }
                });
                value = standardize(candidate).to_string_lossy().into_owned();
                // The CLI's Output is the `-o` PDF; one outside the project
                // (an editing preview) is renamed like `parser_pdf_path`.
                if key == "Output" && !binding.pdf_url.starts_with(&binding.project_root) {
                    value = Self::parser_pdf_url(binding);
                }
            }
            // Windows only: an Output path carries backslashes and skipped the
            // canonicalize-and-rename block above, so rename it here. Outside a
            // Windows spelling this is unreachable (the block handles POSIX).
            #[cfg(windows)]
            if key == "Output" && !path_is_within(&binding.pdf_url, &binding.project_root) {
                value = Self::parser_pdf_url(binding);
            }
            if Self::ALLOWED_FIELDS.contains(&key) {
                fields.retain(|(k, _)| k != key);
                fields.push((key.to_string(), value));
            }
        }
        normalized
    }

    /// First 8 SHA-256 bytes of the `.synctex(.gz)` file next to the PDF.
    fn synctex_fingerprint(&self, pdf_url: &Path) -> Result<u64, SyncTeXSupportError> {
        let digest = self.file_digest(&metadata_path(pdf_url))?;
        u64::from_str_radix(&digest[..16], 16).map_err(|_| SyncTeXSupportError::MissingMetadata)
    }

    fn file_digest(&self, path: &Path) -> Result<String, SyncTeXSupportError> {
        let before = file_stamp(path)?;
        if let Some((stamp, digest)) = self.digest_cache.lock().unwrap().get(path) {
            if *stamp == before { return Ok(digest.clone()); }
        }
        let data = std::fs::read(path).map_err(|_| SyncTeXSupportError::MissingMetadata)?;
        if data.is_empty() { return Err(SyncTeXSupportError::MissingMetadata); }
        let digest = sha256_hex(&data);
        if file_stamp(path)? != before { return Err(SyncTeXSupportError::StaleResult); }
        self.digest_cache.lock().unwrap().insert(path.to_path_buf(), (before, digest.clone()));
        Ok(digest)
    }

    /// Tool resolution: fixed candidates, then `env synctex --version` probe.
    fn resolved_tool(&self) -> Result<String, SyncTeXSupportError> {
        if let Some(path) = self.tool_path.lock().unwrap().clone() {
            return Ok(path);
        }
        #[cfg(unix)]
        let mut candidates = vec![
            "/usr/bin/synctex".to_string(),
            "/usr/local/bin/synctex".to_string(),
            "/home/linuxbrew/.linuxbrew/bin/synctex".to_string(),
        ];
        #[cfg(windows)]
        let mut candidates = vec![
            "C:/texlive/2025/bin/windows/synctex.exe".to_string(),
            "C:/texlive/2024/bin/windows/synctex.exe".to_string(),
            "C:/Program Files/MiKTeX/miktex/bin/x64/synctex.exe".to_string(),
        ];
        candidates.extend(
            crate::model::texlive_bin_dirs()
                .iter()
                .map(|d| d.join(synctex_binary_name()).to_string_lossy().into_owned()),
        );
        for candidate in &candidates {
            if Path::new(candidate).exists() && is_executable(candidate) {
                *self.tool_path.lock().unwrap() = Some(candidate.clone());
                return Ok(candidate.clone());
            }
        }
        // PATH probe — `/usr/bin/env` on Unix, the bare name on Windows
        // (resolved through the runner's own PATH/PATHEXT search).
        #[cfg(unix)]
        let (probe_exe, probe_args) = ("/usr/bin/env", vec!["synctex".into(), "--version".into()]);
        #[cfg(windows)]
        let (probe_exe, probe_args) = ("synctex", vec!["--version".into()]);
        let plan = DirectCommandPlan::new(
            probe_exe,
            probe_args,
            WorkingDirectoryPolicy::ProjectRoot,
            EnvironmentPolicy::Inherit {
                overrides: Default::default(),
            },
        )
        .map_err(|e| SyncTeXSupportError::Query(e.to_string()))?;
        if let Ok(probe) = self.runner.run(
            &plan,
            &std::env::temp_dir(),
            None,
            Some(Duration::from_secs(10)),
            None,
            None,
        ) {
            if let ProcessTermination::Exited { code: 0 } = probe.termination {
                *self.tool_path.lock().unwrap() = Some("synctex".to_string());
                return Ok("synctex".to_string());
            }
        }
        Err(SyncTeXSupportError::ToolUnavailable)
    }
}

fn map_selector_error(e: synctex_core::SyncTeXQueryError) -> SyncTeXSupportError {
    use synctex_core::SyncTeXQueryError::*;
    match e {
        StaleResult => SyncTeXSupportError::StaleResult,
        AmbiguousMatch { count } => SyncTeXSupportError::AmbiguousResult(count),
        NoMatch => SyncTeXSupportError::Query("no_match".into()),
        other => SyncTeXSupportError::Query(format!("{other}")),
    }
}

/// TeX Live installs `synctex` on Unix and `synctex.exe` on Windows.
fn synctex_binary_name() -> &'static str {
    if cfg!(windows) {
        "synctex.exe"
    } else {
        "synctex"
    }
}

#[cfg(unix)]
fn is_executable(path: &str) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .map(|m| m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

#[cfg(windows)]
fn is_executable(path: &str) -> bool {
    Path::new(path).is_file()
}

// ─── SHA-256 (reuses the shared implementation in tex-domain) ───────────────

/// Lexical normalization of a *recorded* path string — `.`/`..` resolved
/// against `/` separators regardless of the host. SyncTeX metadata
/// records POSIX paths on remote devices and native paths locally;
/// cross-referencing them must never depend on the client's separators.
pub(crate) fn normalize_recorded(raw: &str) -> String {
    let slashed = raw.replace('\\', "/");
    let absolute = slashed.starts_with('/');
    let mut parts: Vec<&str> = Vec::new();
    for part in slashed.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if parts.last().is_some_and(|p| *p != "..") {
                    parts.pop();
                } else if !absolute {
                    parts.push("..");
                }
            }
            p => parts.push(p),
        }
    }
    format!("{}{}", if absolute { "/" } else { "" }, parts.join("/"))
}

/// The project root recorded on the build device — remote builds write
/// device paths. Input 1 is the original main source: normalize its
/// `.`/`..` segments lexically, then strip the known project-relative
/// main. The derivation works on the recorded STRING (`/`-separated)
/// so a POSIX device path maps identically on every client platform —
/// never guessed by basename.
fn derive_original_root(main_relative: &str, inputs: &[SyncTeXInput]) -> Option<String> {
    let suffix = format!("/{}", main_relative.replace('\\', "/"));
    let normalized = inputs
        .iter()
        .find(|i| i.tag == 1)
        .map(|i| normalize_recorded(&i.path.value))?;
    normalized.strip_suffix(&suffix).map(str::to_string)
}

/// Relocate every recorded `Input:` path into the project root.
/// Containment uses native `Path` components; remote-root suffix
/// matching uses the recorded `/`-separated string — the two never mix.
/// Mapped targets must exist on disk and stay inside the root.
fn map_source_paths(
    root: &Path,
    source_root: &Path,
    original_root: Option<&str>,
    inputs: &[SyncTeXInput],
) -> HashMap<String, PathBuf> {
    let mut source_paths = HashMap::new();
    for input in inputs {
        let raw = input.path.value.clone();
        let mapped = if Path::new(&raw).is_absolute() {
            // Native-absolute — a local path on this client's platform
            // (and on Unix the remote POSIX path parses the same way, so
            // it falls through to the remote-root suffix when it isn't
            // under the local root).
            let normalized = standardize(PathBuf::from(&raw));
            if normalized.starts_with(root) {
                normalized
            } else {
                let recorded = normalize_recorded(&raw);
                match original_root
                    .and_then(|o| strip_parser_prefix(&recorded, o))
                {
                    Some(tail) => standardize(root.join(tail)),
                    None => continue,
                }
            }
        } else if raw.starts_with('/') {
            // Rooted POSIX but not native-absolute — the signature of a
            // remote device path read on a Windows client. Normalize it
            // lexically and map through the remote original root.
            let recorded = normalize_recorded(&raw);
            match original_root
                .and_then(|o| strip_parser_prefix(&recorded, o))
            {
                Some(tail) => standardize(root.join(tail)),
                None => continue,
            }
        } else {
            // Relative input — recorded relative to the invocation
            // directory, not the PDF directory.
            standardize(source_root.join(&raw))
        };
        if !mapped.starts_with(root) || std::fs::File::open(&mapped).is_err() {
            continue;
        }
        source_paths.insert(raw, mapped);
    }
    source_paths
}

fn sha256_hex(data: &[u8]) -> String {
    tex_domain::sha256(data)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

#[cfg(test)]
mod binding_tests {
    use super::*;

    /// Self-contained project tree under /tmp; removed on drop.
    struct Dir(PathBuf);
    impl Dir {
        fn new(tag: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "pitex-stx-{tag}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
        fn write(&self, rel: &str, text: &str) -> PathBuf {
            let path = self.0.join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, text).unwrap();
            path
        }
    }
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn input(tag: i64, path: &str) -> SyncTeXInput {
        SyncTeXInput {
            tag,
            path: NormalizedSourcePath::new(path).unwrap(),
        }
    }

    /// A Windows-local absolute spelling for assertions — on Unix the
    /// native absolute form is the POSIX path itself; on Windows the
    /// remote POSIX inputs below still exercise the host-lexical branch.
    /// These tests build `SyncTeXInput`s directly and exercise the pure
    /// mapping functions, so they run on Windows CI without a synctex
    /// binary.
    #[test]
    fn nested_relative_inputs_use_invocation_directory() {
        let dir = Dir::new("nested");
        dir.write("manuscript/main.tex", "main");
        dir.write("manuscript/sections/intro.tex", "nested");
        // Same spelling under the project root — must NOT win.
        dir.write("sections/intro.tex", "collider");
        dir.write("shared/common.tex", "common");
        let root = standardize(dir.0.clone());
        let source_root = standardize(root.join("manuscript"));
        let root_slash = root.to_string_lossy().replace('\\', "/");
        let inputs = vec![
            input(1, &format!("{root_slash}/manuscript/./main.tex")),
            input(2, "sections/intro.tex"),
            input(3, &format!("{root_slash}/manuscript/../shared/common.tex")),
            input(4, &format!("{root_slash}/manuscript/sections/intro.tex")),
            input(5, &format!("{root_slash}/sections/intro.tex")),
        ];
        let original = derive_original_root("manuscript/main.tex", &inputs);
        assert_eq!(original.as_deref(), Some(root_slash.as_str()));
        let paths = map_source_paths(&root, &source_root, original.as_deref(), &inputs);
        // Relative input → manuscript/sections/intro.tex, not the root
        // collider.
        assert_eq!(
            paths["sections/intro.tex"],
            root.join("manuscript").join("sections").join("intro.tex")
        );
        // Absolute input under the root keeps identity — the root
        // collider is only reached through its own absolute spelling.
        assert_eq!(
            paths[&format!("{root_slash}/sections/intro.tex")],
            root.join("sections").join("intro.tex")
        );
        // `../` inside an absolute input normalizes to the shared sibling.
        assert_eq!(
            paths[&format!("{root_slash}/shared/common.tex")],
            root.join("shared").join("common.tex")
        );
    }

    /// Remote metadata records device paths. Input 1 — normalized for
    /// `.`/`..` first — pins the original project root; every other
    /// remote-absolute input maps into the local mirror by exact suffix
    /// (nested mains, `../shared` siblings) while paths outside that
    /// root are rejected. POSIX device spellings map identically on a
    /// Windows client, where they are not native-absolute.
    #[test]
    fn remote_absolute_inputs_map_by_original_root_suffix() {
        let dir = Dir::new("remote");
        dir.write("manuscript/main.tex", "main");
        dir.write("manuscript/sections/intro.tex", "nested");
        dir.write("shared/common.tex", "common");
        let root = standardize(dir.0.clone());
        let source_root = standardize(root.join("manuscript"));
        let inputs = vec![
            input(1, "/device/./proj/manuscript/main.tex"),
            input(2, "/device/proj/manuscript/sections/intro.tex"),
            input(3, "/device/proj/manuscript/../shared/common.tex"),
            input(4, "/elsewhere/proj/manuscript/sections/intro.tex"),
            input(5, "/device/proj/../outside.tex"),
        ];
        let original = derive_original_root("manuscript/main.tex", &inputs);
        assert_eq!(original.as_deref(), Some("/device/proj"));
        let paths = map_source_paths(&root, &source_root, original.as_deref(), &inputs);
        assert_eq!(
            paths["/device/proj/manuscript/sections/intro.tex"],
            root.join("manuscript").join("sections").join("intro.tex")
        );
        // Normalized: /device/proj/shared/common.tex → root/shared/...
        assert_eq!(
            paths["/device/proj/shared/common.tex"],
            root.join("shared").join("common.tex")
        );
        // Outside the derived remote root — and the `..` escape — never
        // map, even to a file that exists locally.
        assert!(!paths.contains_key("/elsewhere/proj/manuscript/sections/intro.tex"));
        assert!(!paths.contains_key("/device/outside.tex"));
    }

    /// Inputs that normalize outside the project root are rejected even
    /// when the target exists on disk — absolute `..` escapes and
    /// unresolvable relative paths alike.
    #[test]
    fn escaping_inputs_are_rejected() {
        let dir = Dir::new("escape");
        dir.write("manuscript/main.tex", "main");
        let root = standardize(dir.0.clone());
        let source_root = standardize(root.join("manuscript"));
        // A real file one level above the root.
        let outside = dir.0.parent().unwrap().join("escape-target.tex");
        std::fs::write(&outside, "outside").unwrap();
        let root_slash = root.to_string_lossy().replace('\\', "/");
        let inputs = vec![
            input(1, &format!("{root_slash}/manuscript/main.tex")),
            input(2, &format!("{root_slash}/../escape-target.tex")),
        ];
        let original = derive_original_root("manuscript/main.tex", &inputs);
        let paths = map_source_paths(&root, &source_root, original.as_deref(), &inputs);
        // The main mapped; the absolute escape did not.
        assert_eq!(paths.len(), 1);
        assert!(!paths
            .values()
            .any(|p| p.ends_with("escape-target.tex")));
        // A relative input carrying leading `..` can't even be
        // constructed — NormalizedSourcePath rejects it upstream.
        assert!(NormalizedSourcePath::new("../../../escape-target.tex").is_err());
        let _ = std::fs::remove_file(&outside);
    }

    /// LX-04: the synctex CLI never gets a lossy project, PDF or source
    /// path, which could name a sibling; the query is refused instead.
    #[cfg(unix)]
    #[test]
    fn cli_queries_refuse_non_utf8_paths() {
        use std::os::unix::ffi::OsStrExt;
        let root = PathBuf::from(std::ffi::OsStr::from_bytes(b"/w/paper\xFF"));
        let pdf = root.join("main.pdf");
        let binding = SyncTeXBinding {
            revision: SyncTeXRevision::new("b", 1).unwrap(),
            output_hash: "ab".repeat(32),
            pdf_url: pdf,
            project_root: root.clone(),
            source_root: root.clone(),
            source_paths: HashMap::new(),
            recorded_inputs: HashMap::new(),
            ansi_inputs: None,
            index: None,
        };
        let runner = SyncTeXRunner::new();
        let refused = |result: Result<SyncTeXQueryCandidate, SyncTeXSupportError>| matches!(result, Err(SyncTeXSupportError::Query(message)) if message.contains("not valid UTF-8"));
        assert!(refused(runner.forward(
            &binding,
            &root.join("main.tex"),
            1,
            0
        )));
        assert!(refused(runner.inverse(
            &binding,
            1,
            &PDFPoint { x: 1.0, y: 1.0 }
        )));
        // A UTF-8 source in a non-UTF-8 project folder: the folder is refused.
        let binding = SyncTeXBinding {
            source_paths: HashMap::from([("main.tex".into(), PathBuf::from("/w/main.tex"))]),
            ..binding
        };
        assert!(refused(runner.forward(
            &binding,
            Path::new("/w/main.tex"),
            1,
            0
        )));
    }

    /// R18W-01: pdfTeX and XeTeX on Windows record paths in the ANSI code page.
    #[test]
    fn ansi_inputs_are_read_exactly_and_the_ones_with_two_files_are_left_out() {
        let dir = Dir::new("ansi");
        for file in ["논문/main.tex", "홍.tex", "박.tex", "ȫ.tex"] {
            dir.write(file, "x");
        }
        // CP949 for the paths below; "\xc8\xab" and "\xc8\xac" are UTF-8 too.
        let cp949 = |bytes: &[u8]| match bytes {
            b"\xb3\xed\xb9\xae/./main.tex" => Some("논문/./main.tex".to_string()),
            b"\xc8\xab.tex" => Some("홍.tex".to_string()),
            b"\xc8\xac.tex" => Some("박.tex".to_string()),
            _ => std::str::from_utf8(bytes).ok().filter(|text| text.is_ascii()).map(str::to_string),
        };
        let metadata = b"SyncTeX Version:1\nInput:1:\xb3\xed\xb9\xae/./main.tex\r\nInput:2:\xc8\xab.tex\nInput:3:\xc8\xac.tex\nInput:4:\xff.tex\nInput:5:plain.tex\nContent:\n";
        let paths = ansi_input_paths(metadata, &dir.0, cp949);
        assert_eq!(
            paths,
            HashMap::from([
                (b"\xb3\xed\xb9\xae/./main.tex".to_vec(), "논문/./main.tex".to_string()),
                // Only 박.tex exists; 홍.tex and ȫ.tex both do, so tag 2 is unknown.
                (b"\xc8\xac.tex".to_vec(), "박.tex".to_string()),
                (b"plain.tex".to_vec(), "plain.tex".to_string()),
            ])
        );
    }

    /// An editing preview's PDF lives in the helper's session directory,
    /// outside the project. Its forward results must still parse and
    /// select (the strict parser accepts only project-relative outputs);
    /// this is the `synctex view` output for such a PDF.
    #[test]
    fn forward_result_for_pdf_outside_project_selects() {
        let dir = Dir::new("preview");
        let main = standardize(dir.write("proj/main.tex", "main"));
        let root = standardize(dir.0.join("proj"));
        let pdf = standardize(dir.0.join("session/p3/main.pdf"));
        let binding = SyncTeXBinding {
            revision: SyncTeXRevision::new("preview", 7).unwrap(),
            output_hash: "ab".repeat(32),
            pdf_url: pdf.clone(),
            project_root: root.clone(),
            source_root: root,
            source_paths: HashMap::from([(main.to_string_lossy().into_owned(), main.clone())]),
            recorded_inputs: HashMap::new(),
            ansi_inputs: None,
            index: None,
        };
        let stdout = format!(
            "This is SyncTeX command line utility, version 1.5\nSyncTeX result begin\n\
             Output:{}\nPage:7\nx:308.11\ny:702.63\nh:133.76\nv:702.85\nW:343.71\nH:6.95\n\
             before:\noffset:-1\nmiddle:\nafter:\nSyncTeX result end\n",
            pdf.display()
        );
        let hit = SyncTeXRunner::forward_candidate(&stdout, &binding, &main, 17, 0)
            .unwrap_or_else(|e| {
                panic!(
                    "preview forward result selects: {e:?}\n                     normalized stdout would be:\n{}\n                     binding project_root={} pdf_url={} parser_pdf_url={}",
                    SyncTeXRunner::normalize(
                        &stdout,
                        &[
                            ("Input", main.to_string_lossy().into_owned()),
                            ("Line", "17".to_string()),
                            ("Column", "0".to_string()),
                            ("Output", SyncTeXRunner::parser_pdf_url(&binding)),
                        ],
                        &binding,
                    ),
                    binding.project_root.display(),
                    binding.pdf_url.display(),
                    SyncTeXRunner::parser_pdf_url(&binding),
                )
            });
        assert_eq!(hit.pdf.page, 7);
    }

    /// The model tells "no hit" from output it cannot read by this text.
    #[test]
    fn no_hit_and_unreadable_output_are_told_apart_both_ways() {
        let dir = Dir::new("nohit");
        let main = standardize(dir.write("main.tex", "main"));
        let root = standardize(dir.0.clone());
        let binding = SyncTeXBinding {
            revision: SyncTeXRevision::new("nohit", 7).unwrap(),
            output_hash: "ab".repeat(32),
            pdf_url: root.join("main.pdf"),
            project_root: root.clone(),
            source_root: root,
            source_paths: HashMap::from([("main.tex".to_string(), main.clone())]),
            recorded_inputs: HashMap::new(),
            ansi_inputs: None,
            index: None,
        };
        let point = PDFPoint::new(10.0, 10.0).unwrap();
        let forward = |stdout: &str| SyncTeXRunner::forward_candidate(stdout, &binding, &main, 3, 0).map(|_| ()).map_err(|e| e.to_string());
        let inverse = |stdout: &str| SyncTeXRunner::inverse_candidate(stdout, &binding, 1, &point).map(|_| ()).map_err(|e| e.to_string());
        assert_eq!(forward(""), Err("no_match".to_string()));
        assert_eq!(inverse(""), Err("no_match".to_string()));
        let broken = "SyncTeX result begin\nOutput:main.pdf\nPage:x\nSyncTeX result end\n";
        for result in [forward(broken), inverse(broken)] {
            assert!(matches!(&result, Err(e) if e != "no_match" && e != "stale" && !e.starts_with("ambiguous:")), "{result:?}");
        }
    }

    #[test]
    fn empty_plain_synctex_does_not_mask_valid_gz() {
        use flate2::write::GzEncoder;
        use flate2::Compression;
        use std::io::Write;

        let dir = std::env::temp_dir().join(format!("pitex-r6b-24-{}", crate::model::uuid_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let main = dir.join("main.tex");
        let pdf = dir.join("main.pdf");
        std::fs::write(&main, "\\documentclass{article}\\begin{document}hi\\end{document}\n").unwrap();
        std::fs::write(&pdf, b"%PDF-1.7\n").unwrap();
        // An empty plain .synctex sits beside a valid compressed .synctex.gz.
        std::fs::write(dir.join("main.synctex"), b"").unwrap();
        let mut gz = GzEncoder::new(Vec::new(), Compression::default());
        write!(
            gz,
            "SyncTeX Version:1\nInput:1:{}\nOutput:main.pdf\nMagnification:1000\nUnit:1\nX Offset:0\nY Offset:0\nContent:\n!0\n{{1\n[1,1:0,0:1000,1000,0\n]\n}}1\nPostamble:\nCount:1\n!0\nPost scriptum:\n",
            main.display()
        )
        .unwrap();
        std::fs::write(dir.join("main.synctex.gz"), gz.finish().unwrap()).unwrap();

        assert!(companion_usable(&pdf));
        let binding = SyncTeXRunner::new()
            .refresh_binding(&dir, &pdf, None, "build-1", "main.tex")
            .expect("valid .synctex.gz must bind despite empty plain .synctex");
        assert!(binding.source_paths.values().any(|p| p == &standardize(main.clone())));
        assert!(binding.index.is_some(), "native SyncTeX index should open the valid .gz");
        // A publication passes the bytes it already read: same binding.
        let from_bytes = SyncTeXRunner::new()
            .refresh_binding(&dir, &pdf, Some(b"%PDF-1.7\n"), "build-1", "main.tex")
            .unwrap();
        assert_eq!(from_bytes.output_hash, binding.output_hash);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn strip_parser_prefix_handles_windows_drive_roots_without_double_slash() {
        let drive_root = synctex_core::windows_spelling_to_parser_path(r"Z:\").unwrap();
        let verbatim_root = synctex_core::windows_spelling_to_parser_path(r"\\?\Z:\").unwrap();
        let main = synctex_core::windows_spelling_to_parser_path(r"Z:\main.tex").unwrap();
        let nested = synctex_core::windows_spelling_to_parser_path(r"Z:\chapters\intro.tex").unwrap();
        assert_eq!(strip_parser_prefix(&main, &drive_root), Some("main.tex"));
        assert_eq!(strip_parser_prefix(&main, &verbatim_root), Some("main.tex"));
        assert_eq!(strip_parser_prefix(&nested, &drive_root), Some("chapters/intro.tex"));

        let folder = synctex_core::windows_spelling_to_parser_path(r"C:\proj").unwrap();
        let inside = synctex_core::windows_spelling_to_parser_path(r"C:\proj\main.tex").unwrap();
        let sibling = synctex_core::windows_spelling_to_parser_path(r"C:\projectile\main.tex").unwrap();
        assert_eq!(strip_parser_prefix(&inside, &folder), Some("main.tex"));
        assert_eq!(strip_parser_prefix(&sibling, &folder), None);
        assert_eq!(strip_parser_prefix("/main.tex", "/"), Some("main.tex"));
    }

    /// R15L-01: cyclic form reference bombs (plain `.synctex` and `.synctex.gz`)
    /// must fail closed in `refresh_binding` rather than falling back to the
    /// unbounded system `synctex` CLI.
    #[test]
    fn refresh_binding_refuses_cyclic_form_bomb_cli_fallback() {
        use flate2::write::GzEncoder;
        use flate2::Compression;
        use std::io::Write;

        let dir = Dir::new("r15l01-cyclic");
        let main = dir.write("main.tex", "\\documentclass{article}\\begin{document}hi\\end{document}\n");
        let pdf = dir.write("main.pdf", "%PDF-1.7\n");
        let bomb = format!(
            "SyncTeX Version:1\nInput:1:{}\nOutput:main.pdf\nMagnification:1000\nUnit:1\nX Offset:0\nY Offset:0\nContent:\n!0\n<1\n[1,1:0,0:1000,1000,0\nf1:0,0\n]\n>\n{{1\n[1,1:0,0:1000,1000,0\nf1:0,0\n]\n}}1\nPostamble:\nCount:1\n!0\nPost scriptum:\n",
            main.display()
        );
        assert!(has_cyclic_form_references(bomb.as_bytes()));
        // Plain .synctex cyclic form bomb.
        dir.write("main.synctex", &bomb);
        let plain_res = SyncTeXRunner::new().refresh_binding(&dir.0, &pdf, None, "b1", "main.tex");
        assert!(
            matches!(plain_res, Err(SyncTeXSupportError::Query(_))),
            "plain cyclic form bomb must refuse CLI fallback, got {plain_res:?}"
        );

        // Compressed .synctex.gz cyclic form bomb (transitive 1 -> 2 -> 1).
        let _ = std::fs::remove_file(dir.0.join("main.synctex"));
        let transitive_bomb = format!(
            "SyncTeX Version:1\nInput:1:{}\nOutput:main.pdf\nMagnification:1000\nUnit:1\nX Offset:0\nY Offset:0\nContent:\n!0\n<1\n[1,1:0,0:1000,1000,0\nf2:0,0\n]\n>\n<2\n[1,1:0,0:1000,1000,0\nf1:0,0\n]\n>\n{{1\n[1,1:0,0:1000,1000,0\nf1:0,0\n]\n}}1\nPostamble:\nCount:1\n!0\nPost scriptum:\n",
            main.display()
        );
        assert!(has_cyclic_form_references(transitive_bomb.as_bytes()));
        let mut gz = GzEncoder::new(Vec::new(), Compression::default());
        gz.write_all(transitive_bomb.as_bytes()).unwrap();
        std::fs::write(dir.0.join("main.synctex.gz"), gz.finish().unwrap()).unwrap();
        let gz_res = SyncTeXRunner::new().refresh_binding(&dir.0, &pdf, None, "b2", "main.tex");
        assert!(
            matches!(gz_res, Err(SyncTeXSupportError::Query(_))),
            "gzipped cyclic form bomb must refuse CLI fallback, got {gz_res:?}"
        );
    }

    /// R15L-01: a `.synctex.gz` whose inflated size exceeds CSyncTeX's 128x
    /// `READ_BUDGET_GZIP_RATIO` (and >1 MiB) must fail closed rather than
    /// falling back to the `synctex` CLI.
    #[test]
    fn refresh_binding_refuses_high_ratio_gzip_bomb_cli_fallback() {
        use flate2::write::GzEncoder;
        use flate2::Compression;
        use std::io::Write;

        let dir = Dir::new("r15l01-gzbomb");
        let main = dir.write("main.tex", "\\documentclass{article}\\begin{document}hi\\end{document}\n");
        let pdf = dir.write("main.pdf", "%PDF-1.7\n");
        let mut payload = format!(
            "SyncTeX Version:1\nInput:1:{}\nOutput:main.pdf\nMagnification:1000\nUnit:1\nX Offset:0\nY Offset:0\nContent:\n!0\n{{1\n",
            main.display()
        );
        // 2 MiB of repetitive padding compresses to ~3 KiB (>600x ratio, >1 MiB).
        for _ in 0..40_000 {
            payload.push_str("% 000000000000000000000000000000000000000000000000000\n");
        }
        payload.push_str("}1\nPostamble:\nCount:1\n!0\nPost scriptum:\n");
        let mut gz = GzEncoder::new(Vec::new(), Compression::best());
        gz.write_all(payload.as_bytes()).unwrap();
        let compressed = gz.finish().unwrap();
        assert!(
            (payload.len() as u64) > (compressed.len() as u64).saturating_mul(128).max(1 << 20),
            "test fixture must exceed 128x ratio and 1 MiB"
        );
        std::fs::write(dir.0.join("main.synctex.gz"), compressed).unwrap();

        let res = SyncTeXRunner::new().refresh_binding(&dir.0, &pdf, None, "b3", "main.tex");
        assert!(
            matches!(res, Err(SyncTeXSupportError::Query(_))),
            "high-ratio gzip bomb must refuse CLI fallback, got {res:?}"
        );
    }
}

#[cfg(test)]
mod digest_cache_tests {
    use super::*;

    fn temp_file(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!("pitex-digest-{tag}-{}-{}", std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()))
    }

    /// An untouched file hits the cache; a rewrite moves the stamp and a
    /// delete makes the digest fail — the portable core of the cache.
    #[test]
    fn digest_cache_tracks_content_changes() {
        let path = temp_file("rewrite");
        std::fs::write(&path, b"first").unwrap();
        let runner = SyncTeXRunner::new();
        let original = runner.file_digest(&path).unwrap();
        assert_eq!(original, runner.file_digest(&path).unwrap());
        std::fs::write(&path, b"other content, longer").unwrap();
        assert_ne!(original, runner.file_digest(&path).unwrap());
        std::fs::remove_file(&path).unwrap();
        assert!(runner.file_digest(&path).is_err());
    }

    /// Same-size rewrite with the mtime forged back, done the way editors
    /// actually save — write sibling + rename over. The new inode changes
    /// the Unix stamp deterministically; the pure-truncate variant of this
    /// test relied on ctime moving, which a jiffy-granular clock can merge
    /// into one tick.
    #[cfg(unix)]
    #[test]
    fn digest_cache_detects_same_size_edits_with_restored_mtime() {
        let path = temp_file("forged");
        let staged = temp_file("forged-staged");
        std::fs::write(&path, b"first").unwrap();
        let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
        let runner = SyncTeXRunner::new();
        let original = runner.file_digest(&path).unwrap();
        assert_eq!(original, runner.file_digest(&path).unwrap());
        std::fs::write(&staged, b"other").unwrap();
        std::fs::rename(&staged, &path).unwrap();
        std::fs::File::open(&path).unwrap().set_times(std::fs::FileTimes::new().set_modified(modified)).unwrap();
        assert_ne!(original, runner.file_digest(&path).unwrap());
        std::fs::remove_file(&path).unwrap();
        assert!(runner.file_digest(&path).is_err());
    }

    #[test]
    fn resolve_ansi_inputs_drops_index_only_when_ansi_differs_from_utf8() {
        let dir = temp_file("r19w06");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("main.tex"), "main").unwrap();
        std::fs::write(dir.join("표1.tex"), "korean").unwrap();

        // Mock CP949 decoder for `표1.tex` (`\xc7\xa51.tex`, which is also valid UTF-8 `ǥ1.tex`).
        let mock_cp949 = |bytes: &[u8]| -> Option<String> {
            if bytes == b"main.tex" {
                Some("main.tex".into())
            } else if bytes == b"\xc7\xa51.tex" {
                Some("표1.tex".into())
            } else {
                None
            }
        };

        // Case 1: CP949 bytes that are also valid UTF-8 (`표1.tex` vs `ǥ1.tex`) -> selects ANSI.
        let ansi_meta = b"Input:1:main.tex\nInput:2:\xc7\xa51.tex\n";
        let map = resolve_ansi_input_paths(ansi_meta, &dir, mock_cp949)
            .expect("CP949 bytes matching 표1.tex on disk must select ANSI map");
        assert_eq!(map.get(&b"\xc7\xa51.tex"[..]).map(String::as_str), Some("표1.tex"));

        // Case 2: UTF-8 bytes (`표1.tex`, as LuaLaTeX writes) -> keeps in-process index (`None`).
        let utf8_meta = "Input:1:main.tex\nInput:2:표1.tex\n".as_bytes();
        assert!(
            resolve_ansi_input_paths(utf8_meta, &dir, mock_cp949).is_none(),
            "UTF-8 non-ASCII inputs must keep the in-process SyncTeX index"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
