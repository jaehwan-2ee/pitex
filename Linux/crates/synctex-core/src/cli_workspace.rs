//! Prepare a Unicode-safe SyncTeX CLI query without executing a process.
//!
//! The Windows CLI uses narrow filename APIs. Native filesystem operations
//! stage the bound artifacts under ASCII basenames, and only generated
//! ASCII Input names reach its argv. Results restore original identities
//! before the application's revision and containment checks consume them.

use std::collections::{HashMap, HashSet};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

#[path = "anchors.rs"]
mod anchors;
pub use anchors::recount_anchors;

pub const PDF_FILE: &str = "document.pdf";
static NEXT_QUERY: AtomicU64 = AtomicU64::new(0);

pub struct CliWorkspace {
    directory: PathBuf,
    original_pdf: String,
    source_root: PathBuf,
    inputs: HashMap<String, String>, // generated ASCII alias -> original recorded Input
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn companion_has_input(path: &Path) -> bool {
    let Ok(file) = std::fs::File::open(path) else {
        return false;
    };
    let mut raw = Vec::new();
    let _ = file.take(8_192).read_to_end(&mut raw);
    let text = if path.extension().and_then(|ext| ext.to_str()) == Some("gz") {
        let mut decoded = Vec::new();
        let decoder = flate2::read::MultiGzDecoder::new(raw.as_slice());
        let _ = decoder.take(8_192).read_to_end(&mut decoded);
        if decoded.is_empty() {
            return false;
        }
        String::from_utf8_lossy(&decoded).into_owned()
    } else {
        String::from_utf8_lossy(&raw).into_owned()
    };
    text.lines().any(|line| {
        let Some(body) = line.strip_prefix("Input:") else {
            return false;
        };
        let Some((tag, recorded)) = body.split_once(':') else {
            return false;
        };
        tag.trim().parse::<i64>().is_ok() && !recorded.trim().is_empty()
    })
}

fn companion_file_usable(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    meta.is_file() && meta.len() > 0 && companion_has_input(path)
}

/// Returns the validated `.synctex` or `.synctex.gz` companion for `pdf`,
/// preferring a usable (non-empty, input-bearing) companion so an empty or
/// corrupt plain `.synctex` never masks a valid `.synctex.gz`. Age against
/// the PDF is not a test: XeLaTeX closes the SyncTeX file before xdvipdfmx
/// writes the PDF, seconds later for an image-heavy document. Between two
/// usable companions the one written later is the last build's (a plain file
/// left by an earlier `-synctex=-1` build must not win); on a tie the plain
/// one does, as in the synctex tool's own open order.
pub fn usable_companion_path(pdf: &Path) -> Option<PathBuf> {
    let modified = |path: &PathBuf| std::fs::metadata(path).and_then(|m| m.modified()).ok();
    let mut usable = [pdf.with_extension("synctex"), pdf.with_extension("synctex.gz")]
        .into_iter()
        .filter(|companion| companion_file_usable(companion));
    let plain_or_first = usable.next()?;
    Some(match usable.next() {
        Some(gz) if modified(&gz) > modified(&plain_or_first) => gz,
        _ => plain_or_first,
    })
}

/// The companion file to use for `pdf`: prefers a validated usable companion
/// (plain `.synctex`, then `.synctex.gz`), falling back to upstream's open
/// order when neither validates so callers see the same path for fingerprint,
/// parsed index, and CLI queries.
pub fn metadata_path(pdf: &Path) -> PathBuf {
    usable_companion_path(pdf).unwrap_or_else(|| {
        let plain = pdf.with_extension("synctex");
        let gz = pdf.with_extension("synctex.gz");
        if gz.is_file() || !plain.is_file() { gz } else { plain }
    })
}

/// Maximum decompressed SyncTeX metadata size accepted by `read_metadata` (R14L-11).
pub const MAX_SYNCTEX_BYTES: u64 = 64 * 1024 * 1024;

/// That file's bytes, decompressed, capped at [`MAX_SYNCTEX_BYTES`].
pub fn read_metadata(pdf: &Path) -> io::Result<Vec<u8>> {
    read_metadata_capped(pdf, MAX_SYNCTEX_BYTES)
}

fn read_metadata_capped(pdf: &Path, max_bytes: u64) -> io::Result<Vec<u8>> {
    let path = metadata_path(pdf);
    let file = std::fs::File::open(&path)?;
    let mut bytes = Vec::new();
    if path.extension().is_some_and(|extension| extension == "gz") {
        flate2::read::MultiGzDecoder::new(file)
            .take(max_bytes.saturating_add(1))
            .read_to_end(&mut bytes)?;
    } else {
        if file.metadata()?.len() > max_bytes {
            return Err(invalid("SyncTeX metadata exceeds maximum allowed size"));
        }
        file.take(max_bytes.saturating_add(1))
            .read_to_end(&mut bytes)?;
    }
    if bytes.len() as u64 > max_bytes {
        return Err(invalid("SyncTeX metadata exceeds maximum allowed size"));
    }
    Ok(bytes)
}

impl CliWorkspace {
    /// Read the original companion metadata and stage a private query copy.
    /// A hardlink preserves the PDF bytes without copying large documents;
    /// filesystems which cannot link fall back to a native filesystem copy.
    pub fn prepare(pdf: &Path, source_root: &Path) -> io::Result<Self> {
        Self::prepare_in(pdf, source_root, &std::env::temp_dir())
    }

    /// A caller-owned parent permits native validation under a Unicode user
    /// profile without mutating global TEMP or sharing another query's files.
    pub fn prepare_in(pdf: &Path, source_root: &Path, query_parent: &Path) -> io::Result<Self> {
        let bytes = read_metadata(pdf)?;
        // Lossy decoding could collapse distinct source identities into the
        // same replacement characters. Published previews are UTF-8; refuse
        // unknown encodings rather than guessing another source's location.
        std::str::from_utf8(&bytes).map_err(|_| invalid("SyncTeX metadata is not UTF-8"))?;
        Self::stage(pdf, source_root, query_parent, &bytes, |path| {
            std::str::from_utf8(path).ok().map(str::to_owned)
        })
    }

    /// For metadata whose Input paths are not UTF-8: `names` gives the text the
    /// caller settled on for the recorded bytes. A path it leaves out keeps
    /// its alias but no identity, so a query that ends in it fails.
    pub fn prepare_named(
        pdf: &Path,
        source_root: &Path,
        names: &HashMap<Vec<u8>, String>,
    ) -> io::Result<Self> {
        let bytes = read_metadata(pdf)?;
        Self::stage(pdf, source_root, &std::env::temp_dir(), &bytes, |path| {
            names.get(path).cloned()
        })
    }

    fn stage(
        pdf: &Path,
        source_root: &Path,
        query_parent: &Path,
        bytes: &[u8],
        name: impl Fn(&[u8]) -> Option<String>,
    ) -> io::Result<Self> {
        let mut staged = String::with_capacity(bytes.len());
        let mut inputs = HashMap::new();
        let mut tags = HashSet::new();
        for line in bytes.split_inclusive(|byte| *byte == b'\n') {
            let line = line.strip_suffix(b"\n").map_or(line, |line| line.strip_suffix(b"\r").unwrap_or(line));
            if let Some(record) = line.strip_prefix(b"Input:") {
                let separator = record
                    .iter()
                    .position(|byte| *byte == b':')
                    .ok_or_else(|| invalid("Malformed SyncTeX input record"))?;
                let path = &record[separator + 1..];
                let tag = std::str::from_utf8(&record[..separator])
                    .map_err(|_| invalid("Malformed SyncTeX input tag"))?;
                let number = tag
                    .parse::<u64>()
                    .ok()
                    .filter(|n| *n > 0)
                    .ok_or_else(|| invalid("Malformed SyncTeX input tag"))?;
                if !tags.insert(number) {
                    return Err(invalid("Duplicate SyncTeX input tag"));
                }
                if path.is_empty() || path.contains(&0) {
                    return Err(invalid("Malformed SyncTeX source path"));
                }
                let alias = format!("input-{number}.tex");
                staged.push_str(&format!("Input:{tag}:{alias}"));
                if let Some(path) = name(path) {
                    inputs.insert(alias, path);
                }
            } else {
                staged.push_str(
                    std::str::from_utf8(line)
                        .map_err(|_| invalid("SyncTeX metadata is not UTF-8"))?,
                );
            }
            staged.push('\n');
        }
        if inputs.is_empty() {
            return Err(invalid("SyncTeX has no input records"));
        }
        let directory = private_directory_in(query_parent)?;
        let workspace = Self {
            directory,
            original_pdf: pdf.to_string_lossy().into_owned(),
            source_root: source_root.to_path_buf(),
            inputs,
        };
        let target = workspace.directory.join(PDF_FILE);
        // A read-only hardlink shares attributes with the original and
        // prevents Windows cleanup. Only an independent copy may clear them.
        if std::fs::metadata(pdf)?.permissions().readonly()
            || std::fs::hard_link(pdf, &target).is_err()
        {
            std::fs::copy(pdf, &target)?;
            #[cfg(windows)]
            {
                let mut permissions = std::fs::metadata(&target)?.permissions();
                permissions.set_readonly(false);
                std::fs::set_permissions(&target, permissions)?;
            }
        }
        std::fs::write(
            workspace.directory.join("document.synctex"),
            recount_anchors(&staged),
        )?;
        Ok(workspace)
    }

    pub fn directory(&self) -> &Path {
        &self.directory
    }

    /// The full recorded identity is compared, never its basename. A source
    /// with several tags is ambiguous and must not select the first alias.
    pub fn input_alias(&self, input: &str) -> io::Result<String> {
        let requested = path_key(input);
        let rooted = rooted_key(input, &self.source_root);
        let found = self
            .inputs
            .iter()
            .filter(|(_, original)| {
                path_key(original) == requested || rooted_key(original, &self.source_root) == rooted
            })
            .map(|(alias, _)| alias)
            .collect::<Vec<_>>();
        match found.as_slice() {
            [alias] => Ok((*alias).clone()),
            [] => Err(invalid("SyncTeX has no recorded location for this source")),
            _ => Err(invalid("SyncTeX has several input tags for this source")),
        }
    }

    /// Restore only generated names inside native result records. Unexpected
    /// Input/Output identities fail instead of escaping through a fallback.
    pub fn restore(&self, stdout: &str) -> io::Result<String> {
        let mut restored = String::with_capacity(stdout.len());
        let mut in_result = false;
        for line in stdout.lines() {
            if line == "SyncTeX result begin" {
                in_result = true;
            }
            if in_result {
                if let Some(alias) = line.strip_prefix("Input:") {
                    let source = self
                        .inputs
                        .get(alias.trim_matches('"'))
                        .ok_or_else(|| invalid("Unrecognized SyncTeX query source"))?;
                    restored.push_str("Input:");
                    restored.push_str(source);
                } else if let Some(output) = line.strip_prefix("Output:") {
                    let output = output.trim_matches('"');
                    if path_key(output) != path_key(PDF_FILE)
                        && path_key(output)
                            != path_key(&self.directory.join(PDF_FILE).to_string_lossy())
                    {
                        return Err(invalid("Unrecognized SyncTeX query PDF"));
                    }
                    restored.push_str("Output:");
                    restored.push_str(&self.original_pdf);
                } else {
                    restored.push_str(line);
                }
            } else {
                restored.push_str(line);
            }
            restored.push('\n');
            if line == "SyncTeX result end" {
                in_result = false;
            }
        }
        Ok(restored)
    }
}

impl Drop for CliWorkspace {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

pub(crate) fn private_directory() -> io::Result<PathBuf> {
    private_directory_in(&std::env::temp_dir())
}

fn private_directory_in(parent: &Path) -> io::Result<PathBuf> {
    for _ in 0..16 {
        let counter = NEXT_QUERY.fetch_add(1, Ordering::Relaxed);
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let directory = parent.join(format!(
            "pitex-synctex-{}-{nonce}-{counter}",
            std::process::id()
        ));
        #[allow(unused_mut)]
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        match builder.create(&directory) {
            Ok(()) => return Ok(directory),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "Unable to allocate a private SyncTeX query directory",
    ))
}

fn rooted_key(path: &str, root: &Path) -> String {
    let key = path_key(path);
    let bytes = key.as_bytes();
    if key.starts_with('/') || (bytes.len() >= 3 && bytes[1] == b':' && bytes[2] == b'/') {
        key
    } else {
        path_key(&format!("{}/{key}", root.to_string_lossy()))
    }
}

fn path_key(path: &str) -> String {
    let mut path = path.trim_matches('"').replace('\\', "/");
    if let Some(rest) = path.strip_prefix("//?/UNC/") {
        path = format!("//{rest}");
    } else if let Some(rest) = path.strip_prefix("//?/") {
        path = rest.to_owned();
    }
    // The strict application's parser prefixes Windows drive paths with '/'.
    let bytes = path.as_bytes();
    if bytes.len() >= 4
        && bytes[0] == b'/'
        && bytes[1].is_ascii_alphabetic()
        && bytes[2] == b':'
        && bytes[3] == b'/'
    {
        path.remove(0);
    }
    let absolute = path.starts_with('/');
    let mut components = Vec::new();
    for component in path.split('/') {
        match component {
            "" | "." => {}
            ".." => {
                components.push("..");
            } // Preserve traversal for the caller's strict checks.
            _ => components.push(component),
        }
    }
    let key = format!(
        "{}{}",
        if absolute { "/" } else { "" },
        components.join("/")
    );
    #[cfg(windows)]
    return key.to_ascii_lowercase();
    #[cfg(not(windows))]
    key
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> (PathBuf, PathBuf) {
        let root = private_directory().unwrap();
        let pdf = root.join("문서 sample.pdf");
        std::fs::write(&pdf, b"%PDF-1.4\n%%EOF").unwrap();
        (root, pdf)
    }

    #[test]
    fn aliases_keep_same_basename_sources_distinct_and_restore_originals() {
        let (root, pdf) = fixture();
        let first = root.join("첫째/chapter.tex").to_string_lossy().into_owned();
        let second = root.join("둘째/chapter.tex").to_string_lossy().into_owned();
        let original =
            format!("SyncTeX Version:1\nInput:1:{first}\nInput:2:{second}\nContent:\n!0\n");
        std::fs::write(pdf.with_extension("synctex"), &original).unwrap();
        let workspace = CliWorkspace::prepare(&pdf, &root).unwrap();
        assert_ne!(
            workspace.input_alias(&first).unwrap(),
            workspace.input_alias(&second).unwrap()
        );
        assert!(
            workspace.input_alias("chapter.tex").is_err(),
            "basename-only lookup must not guess"
        );
        let alias = workspace.input_alias(&second).unwrap();
        let restored = workspace.restore(&format!("SyncTeX result begin\nInput:{alias}\nOutput:{PDF_FILE}\nLine:1\nSyncTeX result end\n")).unwrap();
        assert!(restored.contains(&format!("Input:{second}\n")));
        assert!(restored.contains(&format!("Output:{}\n", pdf.display())));
        assert_eq!(
            std::fs::read(pdf.with_extension("synctex")).unwrap(),
            original.as_bytes()
        );
        assert!(workspace
            .restore("SyncTeX result begin\nInput:../evil.tex\nSyncTeX result end\n")
            .is_err());
        let staging = workspace.directory().to_path_buf();
        drop(workspace);
        assert!(!staging.exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn separate_queries_and_ambiguous_recorded_sources() {
        let (root, pdf) = fixture();
        std::fs::write(
            pdf.with_extension("synctex"),
            "Input:1:chapter.tex\nInput:2:chapter.tex\nContent:\n",
        )
        .unwrap();
        let first = CliWorkspace::prepare(&pdf, &root).unwrap();
        let second = CliWorkspace::prepare(&pdf, &root).unwrap();
        assert_ne!(first.directory(), second.directory());
        assert!(first
            .input_alias(&root.join("chapter.tex").to_string_lossy())
            .is_err());
        drop(first);
        assert!(second.directory().is_dir());
        drop(second);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn invalid_encoding_cannot_collapse_into_a_real_replacement_character_name() {
        let (root, pdf) = fixture();
        std::fs::write(
            pdf.with_extension("synctex"),
            b"Input:1:file\xff.tex\nInput:2:file\xef\xbf\xbd.tex\n",
        )
        .unwrap();
        assert!(CliWorkspace::prepare(&pdf, &root).is_err());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn named_paths_are_staged_under_ascii_aliases_and_unnamed_ones_stay_unknown() {
        let (root, pdf) = fixture();
        // CP949 "논문", a path the caller could not settle, and a plain one.
        std::fs::write(
            pdf.with_extension("synctex"),
            b"SyncTeX Version:1\nInput:1:C:/\xb3\xed\xb9\xae/./main.tex\r\nInput:2:C:/\xc8\xab.tex\nInput:3:C:/b.tex\nContent:\n!99\n",
        )
        .unwrap();
        assert!(CliWorkspace::prepare(&pdf, &root).is_err(), "the default stays strict");
        let names = HashMap::from([
            (b"C:/\xb3\xed\xb9\xae/./main.tex".to_vec(), "C:/논문/./main.tex".to_string()),
            (b"C:/b.tex".to_vec(), "C:/b.tex".to_string()),
        ]);
        let workspace = CliWorkspace::prepare_named(&pdf, &root, &names).unwrap();
        let staged = std::fs::read_to_string(workspace.directory().join("document.synctex")).unwrap();
        let header = "SyncTeX Version:1\nInput:1:input-1.tex\nInput:2:input-2.tex\nInput:3:input-3.tex\nContent:\n";
        assert_eq!(staged, format!("{header}!{}\n", header.len()));
        assert_eq!(workspace.input_alias("C:/논문/main.tex").unwrap(), "input-1.tex");
        for unknown in ["C:/홍.tex", "C:/\u{22b}.tex", "C:/\u{fffd}.tex"] {
            assert!(workspace.input_alias(unknown).is_err(), "{unknown}");
        }
        let result = |alias: &str| workspace.restore(&format!("SyncTeX result begin\nInput:{alias}\nSyncTeX result end\n"));
        assert!(result("input-1.tex").unwrap().contains("Input:C:/논문/./main.tex\n"));
        assert!(result("input-2.tex").is_err());
        // Two tags of one source stay ambiguous, whatever bytes named them.
        let names = HashMap::from([
            (b"C:/\xb3\xed\xb9\xae/./main.tex".to_vec(), "C:/b.tex".to_string()),
            (b"C:/b.tex".to_vec(), "C:/b.tex".to_string()),
        ]);
        let workspace = CliWorkspace::prepare_named(&pdf, &root, &names).unwrap();
        assert!(workspace.input_alias("C:/b.tex").is_err());
        // Only Input paths may be in another encoding.
        std::fs::write(pdf.with_extension("synctex"), b"Input:1:C:/b.tex\nx\xff\n").unwrap();
        assert!(CliWorkspace::prepare_named(&pdf, &root, &names).is_err());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn readonly_original_remains_readonly_and_query_copy_is_removed() {
        let (root, pdf) = fixture();
        std::fs::write(
            pdf.with_extension("synctex"),
            "Input:1:chapter.tex\nContent:\n",
        )
        .unwrap();
        let original_permissions = std::fs::metadata(&pdf).unwrap().permissions();
        let mut readonly = original_permissions.clone();
        readonly.set_readonly(true);
        std::fs::set_permissions(&pdf, readonly).unwrap();
        let workspace = CliWorkspace::prepare_in(&pdf, &root, &root).unwrap();
        let staging = workspace.directory().to_path_buf();
        assert!(std::fs::metadata(&pdf).unwrap().permissions().readonly());
        drop(workspace);
        assert!(!staging.exists());
        assert!(std::fs::metadata(&pdf).unwrap().permissions().readonly());
        std::fs::set_permissions(&pdf, original_permissions).unwrap();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn read_metadata_caps_gzip_and_plain_decompression() {
        use std::io::Write;
        let (root, pdf) = fixture();

        // Exact boundary and over-boundary with a small cap for fast exact checks.
        let mut plain_at_cap = b"SyncTeX Version:1\nInput:1:a.tex\n".to_vec();
        plain_at_cap.resize(128, b'\n');
        let mut gz_encoder =
            flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        gz_encoder.write_all(&plain_at_cap).unwrap();
        std::fs::write(pdf.with_extension("synctex.gz"), gz_encoder.finish().unwrap()).unwrap();
        assert_eq!(read_metadata_capped(&pdf, 128).unwrap().len(), 128);
        assert_eq!(
            read_metadata_capped(&pdf, 127).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );

        // Plain .synctex over cap is also rejected.
        std::fs::remove_file(pdf.with_extension("synctex.gz")).unwrap();
        std::fs::write(pdf.with_extension("synctex"), &plain_at_cap).unwrap();
        assert_eq!(read_metadata_capped(&pdf, 128).unwrap().len(), 128);
        assert_eq!(
            read_metadata_capped(&pdf, 127).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        std::fs::remove_file(pdf.with_extension("synctex")).unwrap();

        // Full default 64 MiB cap: a tiny compressed gzip stream expanding past
        // MAX_SYNCTEX_BYTES must fail cleanly without exhausting memory (R14L-11).
        let mut bomb = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        bomb.write_all(b"SyncTeX Version:1\nInput:1:main.tex\nContent:\n")
            .unwrap();
        let chunk = vec![b'\n'; 1024 * 1024];
        for _ in 0..65 {
            bomb.write_all(&chunk).unwrap();
        }
        std::fs::write(pdf.with_extension("synctex.gz"), bomb.finish().unwrap()).unwrap();
        let err = read_metadata(&pdf).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        std::fs::remove_dir_all(root).unwrap();
    }
}
