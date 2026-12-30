//! Port of `Packages/TexCore/Sources/DocumentSessionCore` — the canonical
//! revisioned document session, session registry, and atomic persistence.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tex_domain::{fnv1a64, NormalizedRelativePath, StableDocumentID};

mod recovery;
mod text;
pub use recovery::{create_private_dir, lock as try_lock_file, unlock as unlock_file, Orphans, RecoveredBuffer, RecoveryStore};
pub use text::DocumentText;

// ---------------------------------------------------------------------------
// DiskContentHash

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct DiskContentHash {
    pub raw_value: u64,
}

impl DiskContentHash {
    pub fn new(raw_value: u64) -> Self {
        Self { raw_value }
    }

    pub fn hashing(text: &str) -> Self {
        Self {
            raw_value: fnv1a64(text.as_bytes()),
        }
    }

    pub fn hashing_bytes(data: &[u8]) -> Self {
        Self {
            raw_value: fnv1a64(data),
        }
    }
}

/// A char weighs at most 2, so a chunk of 127 bytes sums in a `u8`: the
/// compiler vectorizes that sum 16 bytes at a time, ten times the speed of
/// a `usize` sum and far faster than a per-char walk.
const CHUNK: usize = 127;

fn chunk_weight(chunk: &[u8], weight: impl Fn(u8) -> u8) -> usize {
    chunk.iter().map(|&b| weight(b)).sum::<u8>() as usize
}

/// Byte index of the char boundary where the summed `weight` of the chars
/// before it reaches `target`; None when `target` falls inside a char or
/// past the end. A char's weight is read off its lead byte.
fn byte_at_weight(text: &str, target: usize, weight: impl Fn(u8) -> u8 + Copy) -> Option<usize> {
    let bytes = text.as_bytes();
    let (mut units, mut start) = (0, 0);
    // Skip whole chunks that end short of `target`.
    while let Some(chunk) = bytes.get(start..start + CHUNK) {
        let sum = chunk_weight(chunk, weight);
        if units + sum >= target {
            break;
        }
        units += sum;
        start += CHUNK;
    }
    for (index, &byte) in bytes.iter().enumerate().skip(start) {
        if byte & 0xC0 == 0x80 {
            continue;
        }
        if units == target {
            return Some(index);
        }
        if units > target {
            return None;
        }
        units += weight(byte) as usize;
    }
    (units == target).then_some(bytes.len())
}

fn is_lead(byte: u8) -> u8 {
    (byte & 0xC0 != 0x80) as u8
}

/// A 4-byte sequence (lead byte 0xF0 and up) is the one char that takes
/// two UTF-16 units.
fn utf16_units(byte: u8) -> u8 {
    is_lead(byte) + (byte >= 0xF0) as u8
}

/// `text.encode_utf16().count()`.
pub fn utf16_len(text: &str) -> usize {
    text.as_bytes().chunks(CHUNK).map(|chunk| chunk_weight(chunk, utf16_units)).sum()
}

/// Byte offset of the char at UTF-16 offset `utf16`; None inside a
/// surrogate pair or past the end.
pub fn utf16_to_byte(text: &str, utf16: usize) -> Option<usize> {
    byte_at_weight(text, utf16, utf16_units)
}

impl fmt::Display for DiskContentHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.raw_value)
    }
}

// ---------------------------------------------------------------------------
// Document session state

/// `observed_disk` is `None` when the file was verified missing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DocumentConflict {
    ExternalModification {
        baseline: DiskContentHash,
        #[serde(rename = "observedDisk")]
        observed_disk: Option<DiskContentHash>,
    },
    SaveCollision {
        baseline: DiskContentHash,
        #[serde(rename = "observedDisk")]
        observed_disk: Option<DiskContentHash>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DocumentSaveState {
    Clean,
    Dirty,
    Conflicted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloseChoice {
    Save,
    Discard,
    Cancel,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloseStep {
    Close,
    Ask,
    SaveThenClose,
    Stay,
}

pub fn close_step(states: &[DocumentSaveState], choice: Option<CloseChoice>) -> CloseStep {
    let unsaved = states.iter().any(|state| *state != DocumentSaveState::Clean);
    if !unsaved {
        return CloseStep::Close;
    }
    match choice {
        None => CloseStep::Ask,
        Some(CloseChoice::Save) => CloseStep::SaveThenClose,
        Some(CloseChoice::Discard) => CloseStep::Close,
        Some(CloseChoice::Cancel) => CloseStep::Stay,
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DocumentSnapshot {
    #[serde(rename = "documentID")]
    pub document_id: StableDocumentID,
    pub path: NormalizedRelativePath,
    pub revision: u64,
    pub text: DocumentText,
    /// The revision that last changed `text`; saves and conflict records
    /// bump `revision` only.
    #[serde(rename = "textRevision")]
    pub text_revision: u64,
    #[serde(rename = "diskBaselineHash")]
    pub disk_baseline_hash: DiskContentHash,
    #[serde(rename = "saveState")]
    pub save_state: DocumentSaveState,
    pub conflict: Option<DocumentConflict>,
}

impl DocumentSnapshot {
    /// O(document): hashes `text` on every call.
    pub fn content_hash(&self) -> DiskContentHash {
        self.text.content_hash()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum DocumentMutation {
    ReplaceText(String),
    ReplaceRange { utf16_offset: usize, utf16_length: usize, text: String },
    /// `None`: the file was verified missing.
    RecordExternalChange { observed_disk_hash: Option<DiskContentHash> },
    /// Records a collision, or moves an existing conflict to the newer
    /// disk state so the next Keep Mine compares against what is there.
    RecordSaveConflict { observed_disk_hash: Option<DiskContentHash> },
    CommitSave { written_disk_hash: DiskContentHash },
    ResolveConflict {
        text: String,
        disk_baseline_hash: DiskContentHash,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DocumentSessionError {
    InvalidRange,
    StaleRevision { expected: u64, actual: u64 },
    SavedContentHashMismatch {
        expected: DiskContentHash,
        written: DiskContentHash,
    },
    RevisionExhausted,
    /// `apply_text_neutral` was handed a mutation that changes the text or
    /// the disk baseline.
    NotTextNeutral,
}

impl fmt::Display for DocumentSessionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidRange => write!(f, "invalid UTF-16 edit range"),
            Self::StaleRevision { expected, actual } => {
                write!(f, "stale revision (expected {expected}, actual {actual})")
            }
            Self::SavedContentHashMismatch { expected, written } => {
                write!(f, "saved content hash mismatch (expected {expected}, written {written})")
            }
            Self::RevisionExhausted => write!(f, "revision exhausted"),
            Self::NotTextNeutral => write!(f, "mutation is not text-neutral"),
        }
    }
}
impl std::error::Error for DocumentSessionError {}

struct SessionInner {
    revision: u64,
    text_revision: u64,
    text: DocumentText,
    /// FNV hash of `text`, hashed on demand: an edit clears it, so typing
    /// does not hash the document per keystroke.
    content_hash: Option<DiskContentHash>,
    disk_baseline_hash: DiskContentHash,
    /// What is known of the text `disk_baseline_hash` hashes.
    baseline: Baseline,
    conflict: Option<DocumentConflict>,
}

/// The saved text, so dirtiness is decided without hashing the document.
enum Baseline {
    /// `text` is the saved text; `text` and the session text share their
    /// first `prefix` and last `suffix` bytes. Edits shrink the two and a
    /// comparison grows `prefix` to the first difference, so a keystroke
    /// compares only what changed since the last one.
    Text { text: DocumentText, prefix: usize, suffix: usize },
    /// The saved text is not known: dirtiness hashes the session text.
    Unknown,
}

impl Baseline {
    fn saved(text: &DocumentText) -> Self {
        Self::Text { text: text.clone(), prefix: text.len(), suffix: text.len() }
    }

    /// A saved text with nothing known yet about what it shares.
    fn unrelated(text: DocumentText) -> Self {
        Self::Text { text, prefix: 0, suffix: 0 }
    }

    /// Bytes `start..end` of the session text (`len` bytes long before the
    /// edit) were just replaced.
    fn note_edit(&mut self, start: usize, end: usize, len: usize) {
        if let Self::Text { prefix, suffix, .. } = self {
            *prefix = (*prefix).min(start);
            *suffix = (*suffix).min(len - end);
        }
    }
}

impl SessionInner {
    fn content_hash(&mut self) -> DiskContentHash {
        *self.content_hash.get_or_insert_with(|| self.text.content_hash())
    }

    fn is_dirty(&mut self) -> bool {
        match &mut self.baseline {
            Baseline::Text { text, prefix, suffix } => {
                let len = self.text.len();
                if len != text.len() {
                    return true;
                }
                if *prefix + *suffix >= len {
                    return false;
                }
                match self.text.first_difference(text, *prefix, len - *suffix) {
                    Some(at) => {
                        *prefix = at;
                        true
                    }
                    None => {
                        *prefix = len;
                        false
                    }
                }
            }
            Baseline::Unknown => self.content_hash() != self.disk_baseline_hash,
        }
    }
}

/// Cloneable handle to the canonical revisioned session. In Swift this is an
/// `actor`; here the shared state lives behind a mutex and all operations are
/// serialized, preserving the same semantics.
#[derive(Clone)]
pub struct DocumentSession {
    document_id: StableDocumentID,
    path: NormalizedRelativePath,
    inner: Arc<Mutex<SessionInner>>,
}

/// A session's identity that outlives it: a closed or rekeyed session is
/// never mistaken for the one that replaced it.
#[derive(Clone)]
pub struct SessionRef(std::sync::Weak<Mutex<SessionInner>>);

impl SessionRef {
    pub fn is(&self, session: &DocumentSession) -> bool {
        std::sync::Weak::as_ptr(&self.0) == Arc::as_ptr(&session.inner)
    }
}

impl DocumentSession {
    pub fn new(
        file: &project_core::ProjectFile,
        initial_text: String,
        disk_baseline_hash: Option<DiskContentHash>,
    ) -> Self {
        Self {
            document_id: file.document_id.clone(),
            path: file.path.clone(),
            inner: Arc::new(Mutex::new({
                let content_hash = DiskContentHash::hashing(&initial_text);
                let disk_baseline_hash = disk_baseline_hash.unwrap_or(content_hash);
                let text = DocumentText::new(initial_text);
                SessionInner {
                    revision: 0,
                    text_revision: 0,
                    baseline: if disk_baseline_hash == content_hash {
                        Baseline::saved(&text)
                    } else {
                        Baseline::Unknown
                    },
                    content_hash: Some(content_hash),
                    disk_baseline_hash,
                    text,
                    conflict: None,
                }
            })),
        }
    }

    pub fn document_id(&self) -> &StableDocumentID {
        &self.document_id
    }

    pub fn path(&self) -> &NormalizedRelativePath {
        &self.path
    }

    /// Identity comparison — equivalent to Swift's `===` on the actor.
    pub fn same_session(&self, other: &DocumentSession) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }

    /// Names this session without keeping its text alive.
    pub fn downgrade(&self) -> SessionRef {
        SessionRef(Arc::downgrade(&self.inner))
    }

    pub fn snapshot(&self) -> DocumentSnapshot {
        let mut inner = self.inner.lock().unwrap();
        self.make_snapshot(&mut inner)
    }

    /// The hash of the current text, computed once per text revision.
    pub fn content_hash(&self) -> DiskContentHash {
        self.inner.lock().unwrap().content_hash()
    }

    pub fn apply(
        &self,
        mutation: DocumentMutation,
        expected_revision: u64,
    ) -> Result<DocumentSnapshot, DocumentSessionError> {
        let mut inner = self.inner.lock().unwrap();
        self.apply_locked(&mut inner, mutation, expected_revision)
    }

    /// Records a conflict at whatever revision the session is on — the
    /// atomic form of `apply(mutation, current_revision)` for writes that
    /// ran off the main thread: recording a conflict must not fail just
    /// because an edit landed meanwhile. Only `RecordExternalChange` and
    /// `RecordSaveConflict` are accepted.
    pub fn apply_text_neutral(
        &self,
        mutation: DocumentMutation,
    ) -> Result<DocumentSnapshot, DocumentSessionError> {
        match mutation {
            DocumentMutation::RecordExternalChange { .. }
            | DocumentMutation::RecordSaveConflict { .. } => {}
            _ => return Err(DocumentSessionError::NotTextNeutral),
        }
        let mut inner = self.inner.lock().unwrap();
        let revision = inner.revision;
        self.apply_locked(&mut inner, mutation, revision)
    }

    /// Commits a finished disk write atomically — `CommitSave` for writes
    /// that ran off the main thread, where edits may land between the write
    /// and its commit. `written_revision` is the revision whose text reached
    /// the disk: equal to the current revision this is exactly
    /// `CommitSave`; lower means the disk holds that older text, so its hash
    /// becomes the baseline while the newer text stays (dirty); higher is a
    /// caller error. A conflict recorded meanwhile wins and leaves the
    /// session untouched — unless it is `resolving`, the conflict the write
    /// was issued to resolve.
    pub fn commit_written_save(
        &self,
        written: &PersistedDocument,
        written_revision: u64,
        resolving: Option<DocumentConflict>,
    ) -> Result<DocumentSnapshot, DocumentSessionError> {
        let mut inner = self.inner.lock().unwrap();
        if written_revision > inner.revision {
            return Err(DocumentSessionError::StaleRevision {
                expected: written_revision,
                actual: inner.revision,
            });
        }
        if written_revision == inner.revision {
            let revision = inner.revision;
            return self.apply_locked(
                &mut inner,
                DocumentMutation::CommitSave { written_disk_hash: written.hash },
                revision,
            );
        }
        if inner.conflict.is_some() && inner.conflict != resolving {
            return Ok(self.make_snapshot(&mut inner));
        }
        if inner.revision == u64::MAX {
            return Err(DocumentSessionError::RevisionExhausted);
        }
        inner.disk_baseline_hash = written.hash;
        inner.baseline = Baseline::unrelated(DocumentText::from(written.text.as_str()));
        inner.conflict = None;
        inner.revision += 1;
        Ok(self.make_snapshot(&mut inner))
    }

    fn apply_locked(
        &self,
        inner: &mut SessionInner,
        mutation: DocumentMutation,
        expected_revision: u64,
    ) -> Result<DocumentSnapshot, DocumentSessionError> {
        if expected_revision != inner.revision {
            return Err(DocumentSessionError::StaleRevision {
                expected: expected_revision,
                actual: inner.revision,
            });
        }
        if inner.revision == u64::MAX {
            return Err(DocumentSessionError::RevisionExhausted);
        }

        let text_changed = matches!(
            mutation,
            DocumentMutation::ReplaceText(_)
                | DocumentMutation::ReplaceRange { .. }
                | DocumentMutation::ResolveConflict { .. }
        );
        match mutation {
            DocumentMutation::ReplaceText(replacement) => {
                let len = inner.text.len();
                inner.baseline.note_edit(0, len, len);
                inner.text = DocumentText::new(replacement);
                inner.content_hash = None;
            }
            DocumentMutation::ReplaceRange { utf16_offset, utf16_length, text } => {
                let start = inner.text.utf16_to_char(utf16_offset)
                    .ok_or(DocumentSessionError::InvalidRange)?;
                let end = utf16_offset
                    .checked_add(utf16_length)
                    .and_then(|end| inner.text.utf16_to_char(end))
                    .ok_or(DocumentSessionError::InvalidRange)?;
                let len = inner.text.len();
                let (start_byte, end_byte) = (inner.text.char_to_byte(start), inner.text.char_to_byte(end));
                inner.baseline.note_edit(start_byte, end_byte, len);
                inner.text = inner.text.replacing_chars(start, end, &text);
                inner.content_hash = None;
            }
            DocumentMutation::RecordExternalChange { observed_disk_hash } => {
                if observed_disk_hash != Some(inner.disk_baseline_hash) && inner.conflict.is_none() {
                    inner.conflict = Some(DocumentConflict::ExternalModification {
                        baseline: inner.disk_baseline_hash,
                        observed_disk: observed_disk_hash,
                    });
                }
            }
            DocumentMutation::RecordSaveConflict { observed_disk_hash } => match &mut inner.conflict {
                None => {
                    inner.conflict = Some(DocumentConflict::SaveCollision {
                        baseline: inner.disk_baseline_hash,
                        observed_disk: observed_disk_hash,
                    });
                }
                Some(
                    DocumentConflict::ExternalModification { observed_disk, .. }
                    | DocumentConflict::SaveCollision { observed_disk, .. },
                ) => *observed_disk = observed_disk_hash,
            },
            DocumentMutation::CommitSave { written_disk_hash } => {
                let current_hash = inner.content_hash();
                if written_disk_hash != current_hash {
                    return Err(DocumentSessionError::SavedContentHashMismatch {
                        expected: current_hash,
                        written: written_disk_hash,
                    });
                }
                inner.disk_baseline_hash = written_disk_hash;
                inner.baseline = Baseline::saved(&inner.text);
                inner.conflict = None;
            }
            DocumentMutation::ResolveConflict {
                text,
                disk_baseline_hash,
            } => {
                let content_hash = DiskContentHash::hashing(&text);
                let text = DocumentText::new(text);
                inner.baseline = if content_hash == disk_baseline_hash {
                    Baseline::saved(&text)
                } else if disk_baseline_hash == inner.disk_baseline_hash {
                    // The disk still holds the saved text we know (a
                    // restored recovery copy, Keep Mine).
                    match std::mem::replace(&mut inner.baseline, Baseline::Unknown) {
                        Baseline::Text { text, .. } => Baseline::unrelated(text),
                        Baseline::Unknown => Baseline::Unknown,
                    }
                } else {
                    Baseline::Unknown
                };
                inner.content_hash = Some(content_hash);
                inner.text = text;
                inner.disk_baseline_hash = disk_baseline_hash;
                inner.conflict = None;
            }
        }

        inner.revision += 1;
        if text_changed {
            inner.text_revision = inner.revision;
        }
        Ok(self.make_snapshot(inner))
    }
    fn make_snapshot(&self, inner: &mut SessionInner) -> DocumentSnapshot {
        let save_state = if inner.conflict.is_some() {
            DocumentSaveState::Conflicted
        } else if inner.is_dirty() {
            DocumentSaveState::Dirty
        } else {
            DocumentSaveState::Clean
        };
        DocumentSnapshot {
            document_id: self.document_id.clone(),
            path: self.path.clone(),
            revision: inner.revision,
            text: inner.text.clone(),
            text_revision: inner.text_revision,
            disk_baseline_hash: inner.disk_baseline_hash,
            save_state,
            conflict: inner.conflict,
        }
    }
}

// ---------------------------------------------------------------------------
// Originated mutations (registry-level API)

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DocumentMutationOrigin {
    TextKit,
    ExternalDisk,
    AiProposal,
    Recovery,
}

pub struct OriginatedDocumentMutation {
    pub mutation: DocumentMutation,
    pub origin: DocumentMutationOrigin,
    pub expected_revision: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OriginatedDocumentMutationError {
    ExpectedRevisionRequired { origin: DocumentMutationOrigin },
}

impl fmt::Display for OriginatedDocumentMutationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for OriginatedDocumentMutationError {}

#[derive(Debug)]
pub enum ApplyOriginatedError {
    Revision(OriginatedDocumentMutationError),
    Session(DocumentSessionError),
}

impl fmt::Display for ApplyOriginatedError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Revision(e) => write!(f, "{e}"),
            Self::Session(e) => write!(f, "{e}"),
        }
    }
}
impl std::error::Error for ApplyOriginatedError {}

impl DocumentSession {
    pub fn apply_originated(
        &self,
        originated: OriginatedDocumentMutation,
    ) -> Result<DocumentSnapshot, ApplyOriginatedError> {
        let revision = if let Some(expected) = originated.expected_revision {
            expected
        } else {
            if originated.origin != DocumentMutationOrigin::TextKit {
                return Err(ApplyOriginatedError::Revision(
                    OriginatedDocumentMutationError::ExpectedRevisionRequired {
                        origin: originated.origin,
                    },
                ));
            }
            self.snapshot().revision
        };
        self.apply(originated.mutation, revision)
            .map_err(ApplyOriginatedError::Session)
    }
}

// ---------------------------------------------------------------------------
// Registry

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DocumentSessionRegistryError {
    ProjectRootMustBeFileURL,
    DocumentIdentityMismatch {
        path: NormalizedRelativePath,
        existing: StableDocumentID,
        requested: StableDocumentID,
    },
    /// Another session already holds the path a moved session was to take.
    PathOccupied { path: NormalizedRelativePath },
}

impl fmt::Display for DocumentSessionRegistryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for DocumentSessionRegistryError {}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct RegistryKey {
    canonical_project_root: String,
    path: NormalizedRelativePath,
}

fn canonical_root(project_root: &Path) -> Result<String, DocumentSessionRegistryError> {
    // `standardizedFileURL + resolvingSymlinksInPath` on Linux: canonicalize
    // resolves symlinks and normalizes. Falls back to lexical cleanup when
    // the path does not exist yet (e.g. ejected drive or removed folder).
    match project_root.canonicalize() {
        Ok(p) => Ok(normalize_absolute_path(&p)),
        Err(_) => Ok(normalize_absolute_path(project_root)),
    }
}

fn strip_verbatim_prefix(raw: &str) -> std::borrow::Cow<'_, str> {
    if raw.len() >= 8 && raw.as_bytes()[..8].eq_ignore_ascii_case(br"\\?\UNC\") {
        return std::borrow::Cow::Owned(format!(r"\\{}", &raw[8..]));
    }
    if let Some(rest) = raw.strip_prefix(r"\\?\") {
        let bytes = rest.as_bytes();
        if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            return std::borrow::Cow::Borrowed(rest);
        }
    }
    std::borrow::Cow::Borrowed(raw)
}

fn normalize_windows_segments(rest: &str) -> Vec<&str> {
    let mut parts: Vec<&str> = Vec::new();
    for seg in rest.split(['\\', '/']) {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    parts
}

fn normalize_absolute_path(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let clean = strip_verbatim_prefix(raw.as_ref());
    let clean_str = clean.as_ref();

    // Preserve Windows drive, UNC, and verbatim Volume prefixes consistently
    // on both Windows and non-Windows hosts (e.g. unit tests on Linux).
    if let Some(rest) = clean_str.strip_prefix(r"\\?\") {
        let mut iter = rest.split(['\\', '/']).filter(|s| !s.is_empty());
        if let Some(volume) = iter.next() {
            let tail = rest
                .strip_prefix(volume)
                .unwrap_or("")
                .trim_start_matches(['\\', '/']);
            let parts = normalize_windows_segments(tail);
            return format!(r"\\?\{volume}\{}", parts.join("\\"));
        }
    }
    if let Some(rest) = clean_str.strip_prefix(r"\\") {
        let mut iter = rest.split(['\\', '/']).filter(|s| !s.is_empty());
        if let (Some(server), Some(share)) = (iter.next(), iter.next()) {
            let mut parts: Vec<&str> = Vec::new();
            for seg in iter {
                match seg {
                    "." => {}
                    ".." => {
                        parts.pop();
                    }
                    other => parts.push(other),
                }
            }
            return if parts.is_empty() {
                format!(r"\\{server}\{share}")
            } else {
                format!(r"\\{server}\{share}\{}", parts.join("\\"))
            };
        }
    }
    let bytes = clean_str.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        let drive = (bytes[0] as char).to_ascii_uppercase();
        let rest = &clean_str[2..];
        let rooted = rest.starts_with(['\\', '/']);
        let parts = normalize_windows_segments(rest);
        return if rooted {
            format!(r"{drive}:\{}", parts.join("\\"))
        } else {
            format!("{drive}:{}", parts.join("\\"))
        };
    }

    use std::path::Component;
    let mut has_root = false;
    let mut components: Vec<String> = Vec::new();
    for comp in Path::new(clean_str).components() {
        match comp {
            Component::Prefix(prefix) => {
                components.push(prefix.as_os_str().to_string_lossy().into_owned());
            }
            Component::RootDir => has_root = true,
            Component::CurDir => {}
            Component::ParentDir => {
                components.pop();
            }
            Component::Normal(seg) => components.push(seg.to_string_lossy().into_owned()),
        }
    }
    if has_root {
        format!("/{}", components.join("/"))
    } else {
        components.join("/")
    }
}

#[derive(Default)]
pub struct DocumentSessionRegistry {
    sessions: Mutex<HashMap<RegistryKey, DocumentSession>>,
}

impl DocumentSessionRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn open(
        &self,
        project_root: &Path,
        file: &project_core::ProjectFile,
        initial_text: String,
        disk_baseline_hash: Option<DiskContentHash>,
    ) -> Result<DocumentSession, DocumentSessionRegistryError> {
        let key = RegistryKey {
            canonical_project_root: canonical_root(project_root)?,
            path: file.path.clone(),
        };
        let mut sessions = self.sessions.lock().unwrap();
        if let Some(existing) = sessions.get(&key) {
            if existing.document_id() != &file.document_id {
                return Err(DocumentSessionRegistryError::DocumentIdentityMismatch {
                    path: file.path.clone(),
                    existing: existing.document_id().clone(),
                    requested: file.document_id.clone(),
                });
            }
            // Only a session that holds what the caller just read, or one
            // with unsaved edits or a conflict, is shared. A clean one
            // holding other bytes was left by a request that was superseded
            // before its reply arrived: handing it out would show those
            // older bytes as clean.
            let held = existing.snapshot();
            let baseline =
                disk_baseline_hash.unwrap_or_else(|| DiskContentHash::hashing(&initial_text));
            if held.save_state != DocumentSaveState::Clean
                || (held.text == initial_text && held.disk_baseline_hash == baseline)
            {
                return Ok(existing.clone());
            }
        }
        let session = DocumentSession::new(file, initial_text, disk_baseline_hash);
        sessions.insert(key, session.clone());
        Ok(session)
    }

    /// Moves the session for a file that moved (`old`, when it had one) to
    /// `file`'s path in one step: refused, with `old` still registered, when
    /// another session already holds that path. Handing that session out
    /// would show one draft under two tabs and drop the other.
    pub fn rekey(
        &self,
        project_root: &Path,
        old: Option<&DocumentSession>,
        file: &project_core::ProjectFile,
        text: String,
        disk_baseline_hash: Option<DiskContentHash>,
    ) -> Result<DocumentSession, DocumentSessionRegistryError> {
        let root = canonical_root(project_root)?;
        let key = RegistryKey {
            canonical_project_root: root.clone(),
            path: file.path.clone(),
        };
        let mut sessions = self.sessions.lock().unwrap();
        if let Some(held) = sessions.get(&key) {
            if !old.is_some_and(|old| held.same_session(old)) {
                return Err(DocumentSessionRegistryError::PathOccupied {
                    path: file.path.clone(),
                });
            }
        }
        if let Some(old) = old {
            let old_key = RegistryKey {
                canonical_project_root: root,
                path: old.path().clone(),
            };
            if sessions.get(&old_key).is_some_and(|held| held.same_session(old)) {
                sessions.remove(&old_key);
            }
        }
        let session = DocumentSession::new(file, text, disk_baseline_hash);
        sessions.insert(key, session.clone());
        Ok(session)
    }

    /// Registers `session` under its path, replacing whatever entry is
    /// there. The caller calls this when it accepts a reply, so the session
    /// it shows stays registered even when a superseded reply released the
    /// entry they shared first.
    pub fn register(
        &self,
        project_root: &Path,
        session: &DocumentSession,
    ) -> Result<(), DocumentSessionRegistryError> {
        let key = RegistryKey {
            canonical_project_root: canonical_root(project_root)?,
            path: session.path().clone(),
        };
        self.sessions.lock().unwrap().insert(key, session.clone());
        Ok(())
    }

    pub fn close(
        &self,
        project_root: &Path,
        session: &DocumentSession,
    ) -> Result<bool, DocumentSessionRegistryError> {
        let key = RegistryKey {
            canonical_project_root: canonical_root(project_root)?,
            path: session.path().clone(),
        };
        let mut sessions = self.sessions.lock().unwrap();
        match sessions.get(&key) {
            Some(registered) if registered.same_session(session) => {
                sessions.remove(&key);
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    pub fn session(
        &self,
        project_root: &Path,
        path: &NormalizedRelativePath,
    ) -> Result<Option<DocumentSession>, DocumentSessionRegistryError> {
        let key = RegistryKey {
            canonical_project_root: canonical_root(project_root)?,
            path: path.clone(),
        };
        Ok(self.sessions.lock().unwrap().get(&key).cloned())
    }

    pub fn count(&self) -> usize {
        self.sessions.lock().unwrap().len()
    }
}

// ---------------------------------------------------------------------------
// Atomic persistence

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersistedDocument {
    pub text: String,
    pub hash: DiskContentHash,
}

impl PersistedDocument {
    pub fn new(text: String, hash: Option<DiskContentHash>) -> Self {
        Self {
            hash: hash.unwrap_or_else(|| DiskContentHash::hashing(&text)),
            text,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentPersistenceConflict {
    pub expected_baseline_hash: Option<DiskContentHash>,
    pub local: PersistedDocument,
    pub observed_disk: Option<PersistedDocument>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DocumentLoadOutcome {
    Loaded(PersistedDocument),
    ExternalConflict(DocumentPersistenceConflict),
    PermissionFailure { path: String },
    InterruptedWrite { path: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DocumentSaveOutcome {
    Saved(PersistedDocument),
    StaleBaseline(DocumentPersistenceConflict),
    PermissionFailure { path: String },
    /// Another process holds the file open without delete sharing (Windows TeX/AV lock).
    Locked { path: String },
    InterruptedWrite { path: String },
    /// Over `MAX_DOCUMENT_BYTES`: nothing was written, since the store
    /// could not read the file back.
    TooLarge { path: String },
}

/// The largest document the store reads, so also the largest it writes.
pub const MAX_DOCUMENT_BYTES: u64 = 32 * 1024 * 1024;

/// Opens `path` for reading only if it is a regular file, so a FIFO or a
/// device cannot block the caller: on Unix the open does not wait for a
/// FIFO writer, and the opened file is checked again in case the entry was
/// replaced meanwhile.
pub fn open_regular_file(path: &Path) -> std::io::Result<std::fs::File> {
    let not_regular = || {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("{} is not a regular file", path.display()),
        )
    };
    if !std::fs::metadata(path)?.is_file() {
        return Err(not_regular());
    }
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(not_regular());
    }
    Ok(file)
}

/// The bytes of the regular file at `path`, refused when over `limit`.
pub fn read_regular_file(path: &Path, limit: u64) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let too_large = || {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("{} is larger than {limit} bytes", path.display()),
        )
    };
    let file = open_regular_file(path)?;
    if file.metadata()?.len() > limit {
        return Err(too_large());
    }
    let mut data = Vec::new();
    file.take(limit + 1).read_to_end(&mut data)?;
    if data.len() as u64 > limit {
        return Err(too_large());
    }
    Ok(data)
}

/// Read/write of exact UTF-8 with atomic-rename saves and disk-baseline
/// conflict detection — `FoundationAtomicDocumentStore` semantics.
pub struct AtomicDocumentStore;

enum StoreError {
    Permission,
    #[cfg_attr(not(windows), allow(dead_code))]
    Locked,
    InvalidUtf8,
    Other,
}

impl AtomicDocumentStore {
    pub fn new() -> Self {
        Self
    }

    pub fn load(&self, url: &Path, expected_baseline_hash: Option<DiskContentHash>) -> DocumentLoadOutcome {
        match read_document(url) {
            Ok(disk) => {
                if let Some(expected) = expected_baseline_hash {
                    if disk.hash != expected {
                        return DocumentLoadOutcome::ExternalConflict(DocumentPersistenceConflict {
                            expected_baseline_hash,
                            local: disk.clone(),
                            observed_disk: Some(disk),
                        });
                    }
                }
                DocumentLoadOutcome::Loaded(disk)
            }
            Err(StoreError::Permission) => DocumentLoadOutcome::PermissionFailure {
                path: url.to_string_lossy().into_owned(),
            },
            Err(_) => DocumentLoadOutcome::InterruptedWrite {
                path: url.to_string_lossy().into_owned(),
            },
        }
    }

    pub fn save(
        &self,
        text: &str,
        url: &Path,
        expected_baseline_hash: Option<DiskContentHash>,
    ) -> DocumentSaveOutcome {
        // Write through a symlinked file (refs.bib -> ~/bib/library.bib): the rename below would replace the link.
        let shown = url;
        let resolved = std::fs::symlink_metadata(url)
            .is_ok_and(|meta| meta.file_type().is_symlink())
            .then(|| std::fs::canonicalize(url).ok())
            .flatten();
        let url = resolved.as_deref().unwrap_or(url);
        if text.len() as u64 > MAX_DOCUMENT_BYTES {
            return DocumentSaveOutcome::TooLarge {
                path: shown.to_string_lossy().into_owned(),
            };
        }
        let local = PersistedDocument::new(text.to_string(), None);
        match replace(
            text.as_bytes(),
            url,
            Destination::Baseline(expected_baseline_hash),
        ) {
            Ok(Replaced::Done) => DocumentSaveOutcome::Saved(local),
            Ok(Replaced::Stale(observed_disk)) => {
                DocumentSaveOutcome::StaleBaseline(DocumentPersistenceConflict {
                    expected_baseline_hash,
                    local,
                    observed_disk,
                })
            }
            // The path the user opened, not Windows' `\\?\` form of the target.
            Err(StoreError::Permission) => DocumentSaveOutcome::PermissionFailure {
                path: shown.to_string_lossy().into_owned(),
            },
            Err(StoreError::Locked) => DocumentSaveOutcome::Locked {
                path: shown.to_string_lossy().into_owned(),
            },
            Err(_) => DocumentSaveOutcome::InterruptedWrite {
                path: shown.to_string_lossy().into_owned(),
            },
        }
    }

    /// Replaces whatever is at `url`, the name the user chose (exports, prints,
    /// recovery). Does not write through a symlink at `url`. A failed write
    /// leaves the destination as it was.
    pub fn replace_bytes(bytes: &[u8], url: &Path) -> Result<(), String> {
        Self::replace_bytes_at(bytes, url, url)
    }

    /// Replaces `url` for Save As, resolving a final symlink so the link itself
    /// stays intact and its target receives the saved bytes (R6-58).
    pub fn replace_bytes_following_symlink(bytes: &[u8], url: &Path) -> Result<(), String> {
        let resolved = resolve_final_symlink(url);
        let target = resolved.as_deref().unwrap_or(url);
        Self::replace_bytes_at(bytes, target, url)
    }

    fn replace_bytes_at(bytes: &[u8], target: &Path, shown: &Path) -> Result<(), String> {
        match replace(bytes, target, Destination::Chosen) {
            Ok(_) => Ok(()),
            Err(StoreError::Permission) => Err(format!(
                "The file {} could not be saved because access was denied.",
                shown.display()
            )),
            Err(StoreError::Locked) => Err(format!(
                "The file {} could not be saved because another program is using it.",
                shown.display()
            )),
            Err(_) => Err(format!("The file {} could not be saved.", shown.display())),
        }
    }
}

fn resolve_final_symlink(url: &Path) -> Option<PathBuf> {
    std::fs::symlink_metadata(url)
        .is_ok_and(|meta| meta.file_type().is_symlink())
        .then(|| std::fs::canonicalize(url).ok())
        .flatten()
}

/// What a write may replace at its destination.
enum Destination {
    /// Whatever is there: the user chose this name.
    Chosen,
    /// Only the version the caller last read; `None` is no entry at all.
    Baseline(Option<DiskContentHash>),
}

enum Replaced {
    Done,
    /// The destination no longer holds the baseline; this is what it holds.
    Stale(Option<PersistedDocument>),
}

/// Every store write: the bytes go to an exclusive temporary file beside
/// `url`, take the destination's permissions and reach the disk, then take
/// the destination's name. The rename needs only the folder's write permission,
/// so a file the user cannot write is refused first.
///
/// When `url` is a symlink (from `replace_bytes`; `save()` and
/// `replace_bytes_following_symlink()` resolve valid symlinks first), the
/// symlink entry itself is replaced cleanly without probing or copying
/// metadata from its target.
///
/// When a non-symlink `url` has additional hard links (`nlink > 1`), is owned
/// by another user on Unix, or sits in a folder where creating a temporary
/// file is denied while `url` itself is writable, writes in place so hard
/// links and foreign ownership/ACLs survive and writable files in read-only or
/// sticky folders stay saveable.
fn replace(bytes: &[u8], url: &Path, destination: Destination) -> Result<Replaced, StoreError> {
    let replacing_symlink = std::fs::symlink_metadata(url)
        .is_ok_and(|meta| meta.file_type().is_symlink());
    if !replacing_symlink {
        if url.exists() && !is_writable(url) {
            return Err(StoreError::Permission);
        }
        if has_multiple_hard_links(url) || is_foreign_owned(url) {
            return write_in_place(bytes, url, destination);
        }
    }
    let parent = url
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    // Not derived from the destination's name, which may already fill the
    // filesystem's 255-byte limit for one name.
    let temporary = parent.join(format!(".pitex-{}.tmp", uuid_v4()));
    let open_temp = || -> std::io::Result<std::fs::File> {
        #[cfg(windows)]
        if !replacing_symlink && url.exists() {
            return create_temp_windows(&temporary, url);
        }
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
    };
    let temp_file = match open_temp() {
        Ok(file) => file,
        Err(error) => {
            let classified = classify_io(error);
            if !replacing_symlink
                && matches!(classified, StoreError::Permission)
                && std::fs::metadata(url).is_ok_and(|meta| meta.is_file())
                && is_writable(url)
            {
                return write_in_place(bytes, url, destination);
            }
            return Err(classified);
        }
    };
    #[cfg(windows)]
    let mut own_list = None;
    let result = (|| {
        #[cfg(windows)]
        let mut pending_dacl: Option<Vec<u32>> = None;
        {
            use std::io::Write;
            let mut file = temp_file;
            #[cfg(windows)]
            if !replacing_symlink {
                pending_dacl = prepare_windows_metadata(&file, &temporary, url)
                    .map_err(classify_io)?;
            }
            #[cfg(unix)]
            if !replacing_symlink {
                adopt_permissions(&file, url)?;
            }
            file.write_all(bytes).map_err(classify_io)?;
            file.sync_all().map_err(classify_io)?;
        }
        let absent = match &destination {
            Destination::Chosen => false,
            Destination::Baseline(expected) => {
                let observed = observe(url)?;
                if observed.as_ref().map(|disk| disk.hash) != *expected {
                    return Ok(Replaced::Stale(observed));
                }
                observed.is_none()
            }
        };
        #[cfg(windows)]
        if let Some(mut list) = pending_dacl {
            let original = access_list(&temporary).map_err(classify_io)?;
            if list != original {
                own_list = Some(original);
                set_access_list(&temporary, &mut list).map_err(classify_io)?;
            }
        }
        // On Windows, a reader without `FILE_SHARE_DELETE` (such as TeX) blocks
        // atomic rename with a sharing violation (or `ERROR_ACCESS_DENIED` on
        // older NTFS/Wine). Retry briefly for transient locks while keeping the
        // save atomic; never fall back to non-atomic in-place truncation.
        #[cfg(windows)]
        const LOCK_RETRY_DELAYS_MS: [u64; 5] = [25, 50, 100, 150, 200];
        #[cfg(windows)]
        let mut attempt = 0usize;
        loop {
            match publish(&temporary, url, absent) {
                Ok(true) => break,
                Ok(false) => return Ok(Replaced::Stale(observe(url)?)),
                #[cfg(windows)]
                Err(error)
                    if matches!(error, StoreError::Locked)
                        || (matches!(error, StoreError::Permission)
                            && !absent
                            && !replacing_symlink
                            && is_sharing_locked(url)) =>
                {
                    if attempt >= LOCK_RETRY_DELAYS_MS.len() {
                        return Err(StoreError::Locked);
                    }
                    std::thread::sleep(std::time::Duration::from_millis(
                        LOCK_RETRY_DELAYS_MS[attempt],
                    ));
                    attempt += 1;
                    if let Destination::Baseline(expected) = &destination {
                        let observed = observe(url)?;
                        if observed.as_ref().map(|disk| disk.hash) != *expected {
                            return Ok(Replaced::Stale(observed));
                        }
                    }
                }
                Err(error) => return Err(error),
            }
        }
        synchronize_directory(&parent)?;
        Ok(Replaced::Done)
    })();
    // A rename consumed the temporary name; after a hard link or a failure
    // it is still there.
    let _removed = std::fs::remove_file(&temporary);
    // The copied list may let the user write but not delete. Whoever made a
    // file may always change its list, so it gets its first one back.
    #[cfg(windows)]
    if let (Err(error), Some(mut list)) = (_removed, own_list) {
        if error.kind() == std::io::ErrorKind::PermissionDenied {
            set_access_list(&temporary, &mut list).map_err(classify_io)?;
            std::fs::remove_file(&temporary).map_err(classify_io)?;
        }
    }
    result
}

fn is_foreign_owned(url: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(url)
            .is_ok_and(|meta| meta.is_file() && meta.uid() != unsafe { libc::geteuid() })
    }
    #[cfg(not(unix))]
    {
        let _ = url;
        false
    }
}

fn has_multiple_hard_links(url: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(url).is_ok_and(|meta| meta.is_file() && meta.nlink() > 1)
    }
    // `MetadataExt::number_of_links` is unstable (rust-lang/rust#63010).
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION};
        std::fs::File::open(url).is_ok_and(|file| {
            let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
            let read = unsafe { GetFileInformationByHandle(file.as_raw_handle() as _, &mut info) };
            read != 0 && info.nNumberOfLinks > 1
        })
    }
}

fn write_in_place(
    bytes: &[u8],
    url: &Path,
    destination: Destination,
) -> Result<Replaced, StoreError> {
    if let Destination::Baseline(expected) = destination {
        let observed = observe(url)?;
        if observed.as_ref().map(|disk| disk.hash) != expected {
            return Ok(Replaced::Stale(observed));
        }
    }
    let before = std::fs::read(url).map_err(classify_io)?;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .open(url)
        .map_err(classify_io)?;
    overwrite(&mut file, bytes).map_err(|error| {
        // A full disk, or a view Windows cannot cut, must not leave the new
        // text's start over the old one. Cutting first frees what the new
        // bytes took, so the old ones fit again.
        let _ = file.set_len(before.len() as u64);
        let _ = overwrite(&mut file, &before);
        classify_io(error)
    })?;
    Ok(Replaced::Done)
}

fn overwrite(file: &mut std::fs::File, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::{Seek, Write};
    file.rewind()?;
    file.write_all(bytes)?;
    file.set_len(bytes.len() as u64)?;
    file.sync_all()
}

/// What is at `url`. Absence is proven without following a final link: a
/// link that points nowhere is an entry nothing can read, not a free name.
/// Non-UTF-8 bytes are hashed raw so baseline comparison detects external
/// encoding rewrites as a stale baseline rather than an interrupted write.
fn observe(url: &Path) -> Result<Option<PersistedDocument>, StoreError> {
    match std::fs::symlink_metadata(url) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(classify_io(error)),
        Ok(_) => {
            let data = read_regular_file(url, MAX_DOCUMENT_BYTES).map_err(classify_io)?;
            let hash = DiskContentHash::hashing_bytes(&data);
            let text = match String::from_utf8(data) {
                Ok(text) => text,
                Err(error) => String::from_utf8_lossy(error.as_bytes()).into_owned(),
            };
            Ok(Some(PersistedDocument::new(text, Some(hash))))
        }
    }
}

/// Moves `temporary` to `url`; into an absence only without clobbering, so
/// an entry that arrived since `observe` stays. `false` when one did.
fn publish(temporary: &Path, url: &Path, absent: bool) -> Result<bool, StoreError> {
    if !absent {
        std::fs::rename(temporary, url).map_err(classify_io)?;
        return Ok(true);
    }
    match std::fs::hard_link(temporary, url) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
        // shortcut: a filesystem without hard links (FAT, some shares) gets a
        // last absence check, leaving a race only with the rename itself.
        Err(_) if observe(url)?.is_none() => std::fs::rename(temporary, url)
            .map(|()| true)
            .map_err(classify_io),
        Err(_) => Ok(false),
    }
}

/// Gives the still-empty temporary file the destination's mode, group, ACL
/// and user attributes, so the rename does not widen a private file's access,
/// drop its executable bits, reset its group ownership or take the file from
/// the people it is shared with.
///
/// On Linux, `user.*` extended attributes are copied BEFORE `fchmod` narrows
/// owner write bits (e.g. `0o460`) because `fsetxattr("user.*")` checks live
/// inode write permission and fails with `EACCES` once owner write is cleared;
/// `system.posix_acl_access` is synchronized after `fchmod` so exact ACL and
/// mode bits are preserved.
#[cfg(unix)]
fn adopt_permissions(file: &std::fs::File, destination: &Path) -> Result<(), StoreError> {
    use std::os::unix::fs::MetadataExt;
    use std::os::unix::io::AsRawFd;
    match std::fs::metadata(destination) {
        Ok(metadata) => {
            // Best-effort group preservation: succeeds when the process
            // belongs to the destination's group; ignored on EPERM.
            let _ = unsafe {
                libc::fchown(file.as_raw_fd(), libc::uid_t::MAX, metadata.gid())
            };
            #[cfg(target_os = "linux")]
            copy_user_extended_attributes(file, destination).map_err(classify_io)?;
            file
                .set_permissions(metadata.permissions())
                .map_err(classify_io)?;
            #[cfg(target_os = "linux")]
            copy_posix_acl(file, destination).map_err(classify_io)?;
            Ok(())
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(classify_io(error)),
    }
}

/// R12W-10: a new file starts with the folder's attributes; the one replacing
/// `destination` stays hidden, or encrypted, if that was. Not read-only: a
/// read-only file is refused, and the flag would block removing a failed temp.
#[cfg(windows)]
fn kept_attributes(destination: &Path) -> u32 {
    use std::os::windows::fs::MetadataExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_ARCHIVE, FILE_ATTRIBUTE_ENCRYPTED, FILE_ATTRIBUTE_HIDDEN,
        FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_NOT_CONTENT_INDEXED, FILE_ATTRIBUTE_SYSTEM,
    };
    const KEPT: u32 = FILE_ATTRIBUTE_ARCHIVE
        | FILE_ATTRIBUTE_ENCRYPTED
        | FILE_ATTRIBUTE_HIDDEN
        | FILE_ATTRIBUTE_NOT_CONTENT_INDEXED
        | FILE_ATTRIBUTE_SYSTEM;
    let kept = std::fs::symlink_metadata(destination)
        .map_or(0, |meta| meta.file_attributes() & KEPT);
    if kept == 0 {
        FILE_ATTRIBUTE_NORMAL
    } else {
        kept
    }
}

/// Wide path for creating `temporary`, using the canonicalized parent so
/// paths exceeding `MAX_PATH` (260 chars) succeed with `CreateFileW`.
#[cfg(windows)]
fn temp_create_path(temporary: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    let path = temporary
        .parent()
        .and_then(|parent| std::fs::canonicalize(parent).ok())
        .and_then(|parent| temporary.file_name().map(|name| parent.join(name)))
        .unwrap_or_else(|| temporary.to_path_buf());
    path.as_os_str().encode_wide().chain([0]).collect()
}

/// Creates `temporary` exclusively with an owner-only protected DACL granting
/// the creator `FILE_ALL_ACCESS`, so copying named data streams, writing the
/// default stream, and cleaning up on stale-baseline conflicts never fail
/// against `destination`'s restrictive DACL, while keeping draft bytes private
/// before `destination`'s DACL is applied immediately prior to `publish`.
#[cfg(windows)]
fn create_temp_windows(temporary: &Path, destination: &Path) -> std::io::Result<std::fs::File> {
    use std::os::windows::io::FromRawHandle;
    use windows_sys::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Security::{
        AddAccessAllowedAce, CreateWellKnownSid, GetLengthSid, GetTokenInformation, InitializeAcl,
        InitializeSecurityDescriptor, SetSecurityDescriptorControl, SetSecurityDescriptorDacl,
        TokenOwner, WinCreatorOwnerRightsSid, ACCESS_ALLOWED_ACE, ACL, ACL_REVISION, PSID,
        SECURITY_ATTRIBUTES, SECURITY_DESCRIPTOR, SE_DACL_PROTECTED, TOKEN_OWNER,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, CREATE_NEW, FILE_ALL_ACCESS, FILE_GENERIC_WRITE, FILE_SHARE_DELETE,
        FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    use windows_sys::Win32::System::SystemServices::SECURITY_DESCRIPTOR_REVISION;

    // Pseudo-handle for the current process token (Windows 8+ GetCurrentProcessToken).
    const CURRENT_PROCESS_TOKEN: HANDLE = (-4isize) as HANDLE;
    let mut token_buf: Vec<u8> = Vec::new();
    let mut well_known_sid: Vec<u8> = Vec::new();
    let owner_sid: Option<PSID> = unsafe {
        let mut needed = 0u32;
        GetTokenInformation(
            CURRENT_PROCESS_TOKEN,
            TokenOwner,
            std::ptr::null_mut(),
            0,
            &mut needed,
        );
        if needed > 0 {
            token_buf.resize(needed as usize, 0);
            if GetTokenInformation(
                CURRENT_PROCESS_TOKEN,
                TokenOwner,
                token_buf.as_mut_ptr().cast(),
                needed,
                &mut needed,
            ) != 0
            {
                let owner = std::ptr::read_unaligned(token_buf.as_ptr().cast::<TOKEN_OWNER>());
                Some(owner.Owner)
            } else {
                None
            }
        } else {
            None
        }
    }
    .or_else(|| unsafe {
        let mut size = 68u32;
        well_known_sid.resize(size as usize, 0);
        if CreateWellKnownSid(
            WinCreatorOwnerRightsSid,
            std::ptr::null_mut(),
            well_known_sid.as_mut_ptr().cast(),
            &mut size,
        ) != 0
        {
            Some(well_known_sid.as_mut_ptr().cast())
        } else {
            None
        }
    });

    let mut sd: SECURITY_DESCRIPTOR = unsafe { std::mem::zeroed() };
    let mut acl: Vec<u32> = Vec::new();
    let mut sa: SECURITY_ATTRIBUTES = unsafe { std::mem::zeroed() };
    let sa_ptr = if let Some(sid) = owner_sid {
        let sid_len = unsafe { GetLengthSid(sid) } as usize;
        let acl_bytes = std::mem::size_of::<ACL>()
            + std::mem::size_of::<ACCESS_ALLOWED_ACE>()
            - std::mem::size_of::<u32>()
            + sid_len;
        acl.resize(acl_bytes.div_ceil(4), 0);
        let acl_len = (acl.len() * 4) as u32;
        let ok = unsafe {
            InitializeSecurityDescriptor(
                std::ptr::addr_of_mut!(sd).cast(),
                SECURITY_DESCRIPTOR_REVISION,
            ) != 0
                && SetSecurityDescriptorControl(
                    std::ptr::addr_of_mut!(sd).cast(),
                    SE_DACL_PROTECTED,
                    SE_DACL_PROTECTED,
                ) != 0
                && InitializeAcl(acl.as_mut_ptr().cast(), acl_len, ACL_REVISION) != 0
                && AddAccessAllowedAce(
                    acl.as_mut_ptr().cast(),
                    ACL_REVISION,
                    FILE_ALL_ACCESS,
                    sid,
                ) != 0
                && SetSecurityDescriptorDacl(
                    std::ptr::addr_of_mut!(sd).cast(),
                    1,
                    acl.as_ptr().cast(),
                    0,
                ) != 0
        };
        if ok {
            sa.nLength = std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32;
            sa.lpSecurityDescriptor = std::ptr::addr_of_mut!(sd).cast();
            sa.bInheritHandle = 0;
            std::ptr::addr_of!(sa)
        } else {
            std::ptr::null()
        }
    } else {
        std::ptr::null()
    };

    let wide = temp_create_path(temporary);
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            FILE_GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            sa_ptr,
            CREATE_NEW,
            kept_attributes(destination),
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(std::io::Error::last_os_error());
    }
    Ok(unsafe { std::fs::File::from_raw_handle(handle as _) })
}

/// Reads `destination`'s DACL (returned to be applied immediately before
/// `publish`) and copies any named data streams while `temporary` still has
/// full creator access.
#[cfg(windows)]
fn prepare_windows_metadata(
    file: &std::fs::File,
    temporary: &Path,
    destination: &Path,
) -> std::io::Result<Option<Vec<u32>>> {
    use std::os::windows::io::AsRawHandle;
    use std::ptr::null_mut;
    use windows_sys::Win32::Security::{SE_DACL_AUTO_INHERITED, SE_DACL_AUTO_INHERIT_REQ};
    use windows_sys::Win32::Storage::FileSystem::GetVolumeInformationByHandleW;
    use windows_sys::Win32::System::SystemServices::{FILE_NAMED_STREAMS, FILE_PERSISTENT_ACLS};
    if !destination.try_exists()? {
        return Ok(None);
    }
    let mut flags = 0;
    if unsafe {
        GetVolumeInformationByHandleW(
            file.as_raw_handle(),
            null_mut(),
            0,
            null_mut(),
            null_mut(),
            &mut flags,
            null_mut(),
            0,
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error());
    }
    let pending_dacl = if flags & FILE_PERSISTENT_ACLS != 0 {
        let mut list = access_list(destination)?;
        // Keep inherited entries marked as such when writing the descriptor.
        if (list[0] >> 16) as u16 & SE_DACL_AUTO_INHERITED != 0 {
            list[0] |= u32::from(SE_DACL_AUTO_INHERIT_REQ) << 16;
        }
        Some(list)
    } else {
        None
    };
    if flags & FILE_NAMED_STREAMS != 0 {
        copy_named_streams(temporary, destination)?;
    }
    Ok(pending_dacl)
}

/// Copy streams before publication so a failed read or write leaves the original intact.
#[cfg(windows)]
fn copy_named_streams(temporary: &Path, destination: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::Foundation::{ERROR_HANDLE_EOF, HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        FindClose, FindFirstStreamW, FindNextStreamW, FindStreamInfoStandard, WIN32_FIND_STREAM_DATA,
    };
    struct Streams(HANDLE);
    impl Drop for Streams {
        fn drop(&mut self) { unsafe { FindClose(self.0) }; }
    }
    let end = || {
        let error = std::io::Error::last_os_error();
        if error.raw_os_error() == Some(ERROR_HANDLE_EOF as i32) { Ok(()) } else { Err(error) }
    };
    let mut info = WIN32_FIND_STREAM_DATA::default();
    let handle = unsafe {
        FindFirstStreamW(security_path(destination).as_ptr(), FindStreamInfoStandard, std::ptr::addr_of_mut!(info).cast(), 0)
    };
    if handle == INVALID_HANDLE_VALUE {
        return end();
    }
    let streams = Streams(handle);
    loop {
        let len = info.cStreamName.iter().position(|&c| c == 0).unwrap_or(info.cStreamName.len());
        let name = std::ffi::OsString::from_wide(&info.cStreamName[..len]);
        if name != "::$DATA" {
            let stream = |path: &Path| {
                let mut value = path.as_os_str().to_owned();
                value.push(&name);
                value
            };
            let mut source = std::fs::File::open(stream(destination))?;
            let mut target = std::fs::File::options().write(true).create_new(true).open(stream(temporary))?;
            if std::io::copy(&mut source, &mut target)? != info.StreamSize as u64 {
                return Err(std::io::ErrorKind::UnexpectedEof.into());
            }
            target.sync_all()?;
        }
        if unsafe { FindNextStreamW(streams.0, std::ptr::addr_of_mut!(info).cast()) } == 0 {
            return end();
        }
    }
}

/// The path for the two calls below, which take one of over 260 characters
/// only in its `\\?\` form.
#[cfg(windows)]
fn security_path(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    let path = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    path.as_os_str().encode_wide().chain([0]).collect()
}

/// The access list of `path` in a self-relative security descriptor, aligned
/// as its header wants.
#[cfg(windows)]
fn access_list(path: &Path) -> std::io::Result<Vec<u32>> {
    use windows_sys::Win32::Foundation::ERROR_INSUFFICIENT_BUFFER;
    use windows_sys::Win32::Security::{GetFileSecurityW, DACL_SECURITY_INFORMATION};
    let path = security_path(path);
    let mut size = 0;
    unsafe { GetFileSecurityW(path.as_ptr(), DACL_SECURITY_INFORMATION, std::ptr::null_mut(), 0, &mut size) };
    let error = std::io::Error::last_os_error();
    if error.raw_os_error() != Some(ERROR_INSUFFICIENT_BUFFER as i32) || size == 0 {
        return Err(error);
    }
    let mut list = vec![0u32; (size as usize).div_ceil(4)];
    let read = unsafe {
        GetFileSecurityW(path.as_ptr(), DACL_SECURITY_INFORMATION, list.as_mut_ptr().cast(), size, &mut size)
    };
    if read == 0 { return Err(std::io::Error::last_os_error()); }
    Ok(list)
}

#[cfg(windows)]
fn set_access_list(path: &Path, list: &mut [u32]) -> std::io::Result<()> {
    use windows_sys::Win32::Security::{SetFileSecurityW, DACL_SECURITY_INFORMATION};
    if unsafe { SetFileSecurityW(security_path(path).as_ptr(), DACL_SECURITY_INFORMATION, list.as_mut_ptr().cast()) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn read_xattr_buf(call: impl Fn(*mut u8, usize) -> isize) -> std::io::Result<Vec<u8>> {
    use std::io::{Error, ErrorKind};
    let size = usize::try_from(call(std::ptr::null_mut(), 0)).map_err(|_| Error::last_os_error())?;
    let mut value = vec![0u8; size];
    let actual = usize::try_from(call(value.as_mut_ptr(), size)).map_err(|_| Error::last_os_error())?;
    if actual != size {
        return Err(ErrorKind::InvalidData.into());
    }
    Ok(value)
}

#[cfg(target_os = "linux")]
fn optional_xattr(result: std::io::Result<Vec<u8>>) -> std::io::Result<Option<Vec<u8>>> {
    match result {
        Err(e) if matches!(e.raw_os_error(), Some(libc::ENODATA | libc::ENOTSUP)) => Ok(None),
        other => other.map(Some),
    }
}

/// Copies `user.*` extended attributes while `temporary` still has owner write
/// bits (before `fchmod` can narrow them, e.g. `0o460`).
#[cfg(target_os = "linux")]
fn copy_user_extended_attributes(temporary: &std::fs::File, destination: &Path) -> std::io::Result<()> {
    use std::io::Error;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::io::AsRawFd;
    let fd = temporary.as_raw_fd();
    let path = std::ffi::CString::new(destination.as_os_str().as_bytes())?;
    let names = optional_xattr(read_xattr_buf(|buf, len| unsafe {
        libc::listxattr(path.as_ptr(), buf.cast(), len)
    }))?
    .unwrap_or_default();
    for name in names.split(|byte| *byte == 0).filter(|name| name.starts_with(b"user.")) {
        let name = std::ffi::CString::new(name)?;
        let value = read_xattr_buf(|buf, len| unsafe {
            libc::getxattr(path.as_ptr(), name.as_ptr(), buf.cast(), len)
        })?;
        if unsafe { libc::fsetxattr(fd, name.as_ptr(), value.as_ptr().cast(), value.len(), 0) } != 0 {
            return Err(Error::last_os_error());
        }
    }
    Ok(())
}

/// chmod updates the ACL mask but leaves entries inherited from a directory
/// default. Match the source ACL, including its absence, before writing data.
#[cfg(target_os = "linux")]
fn copy_posix_acl(temporary: &std::fs::File, destination: &Path) -> std::io::Result<()> {
    use std::io::{Error, ErrorKind};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::io::AsRawFd;
    let acl = b"system.posix_acl_access\0".as_ptr().cast();
    let fd = temporary.as_raw_fd();
    let path = std::ffi::CString::new(destination.as_os_str().as_bytes())?;
    let source = |name| read_xattr_buf(|buf, len| unsafe { libc::getxattr(path.as_ptr(), name, buf.cast(), len) });
    let target_acl = || optional_xattr(read_xattr_buf(|buf, len| unsafe { libc::fgetxattr(fd, acl, buf.cast(), len) }));
    let original = optional_xattr(source(acl))?;
    if let Some(value) = &original {
        if unsafe { libc::fsetxattr(fd, acl, value.as_ptr().cast(), value.len(), 0) } != 0 {
            return Err(Error::last_os_error());
        }
    } else if target_acl()?.is_some() && unsafe { libc::fremovexattr(fd, acl) } != 0 {
        return Err(Error::last_os_error());
    }
    if target_acl()? != original {
        return Err(ErrorKind::PermissionDenied.into());
    }
    Ok(())
}

/// `FileManager.isWritableFile`: `access(2)` on Unix; on Windows, checks both
/// the read-only attribute and effective NTFS write permission via a
/// non-truncating `CreateFileW(FILE_WRITE_DATA)` probe.
pub fn is_writable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        std::ffi::CString::new(path.as_os_str().as_bytes())
            .is_ok_and(|path| unsafe { libc::access(path.as_ptr(), libc::W_OK) } == 0)
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{
            CloseHandle, ERROR_SHARING_VIOLATION, INVALID_HANDLE_VALUE,
        };
        use windows_sys::Win32::Storage::FileSystem::{
            CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_FLAG_BACKUP_SEMANTICS, FILE_SHARE_DELETE,
            FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_WRITE_DATA, OPEN_EXISTING,
        };
        let Ok(meta) = std::fs::metadata(path) else {
            return false;
        };
        if meta.is_file() && meta.permissions().readonly() {
            return false;
        }
        let flags = if meta.is_dir() {
            FILE_FLAG_BACKUP_SEMANTICS
        } else {
            FILE_ATTRIBUTE_NORMAL
        };
        let handle = unsafe {
            CreateFileW(
                security_path(path).as_ptr(),
                FILE_WRITE_DATA,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                std::ptr::null(),
                OPEN_EXISTING,
                flags,
                std::ptr::null_mut(),
            )
        };
        if handle != INVALID_HANDLE_VALUE {
            unsafe { CloseHandle(handle) };
            return true;
        }
        // NTFS checks the DACL before share access: a sharing violation means
        // the caller has write permission, while another reader holds the file
        // without FILE_SHARE_WRITE (atomic rename can still succeed when
        // FILE_SHARE_DELETE is shared).
        std::io::Error::last_os_error().raw_os_error() == Some(ERROR_SHARING_VIOLATION as i32)
    }
    #[cfg(not(any(unix, windows)))]
    {
        std::fs::metadata(path).map_or(true, |meta| !meta.permissions().readonly())
    }
}

/// `fsync` on the containing directory after rename. Tolerates EINVAL,
/// EOPNOTSUPP, and EROFS on Linux (matching the Swift Glibc branch).
#[cfg(unix)]
fn synchronize_directory(directory: &Path) -> Result<(), StoreError> {
    use std::os::unix::io::AsRawFd;
    let file = std::fs::File::open(directory).map_err(classify_io)?;
    let fd = file.as_raw_fd();
    let result = unsafe { libc::fsync(fd) };
    if result == 0 {
        return Ok(());
    }
    let code = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
    if code == libc::EINVAL || code == libc::EOPNOTSUPP || code == libc::EROFS {
        return Ok(());
    }
    Err(if code == libc::EACCES || code == libc::EPERM {
        StoreError::Permission
    } else {
        StoreError::Other
    })
}

/// Windows counterpart — `std::fs` cannot open a directory for syncing and
/// NTFS already journals the rename's directory entry, so durability comes
/// from the file sync performed before the rename.
#[cfg(windows)]
fn synchronize_directory(_directory: &Path) -> Result<(), StoreError> {
    Ok(())
}

fn read_document(url: &Path) -> Result<PersistedDocument, StoreError> {
    let data = read_regular_file(url, MAX_DOCUMENT_BYTES).map_err(classify_io)?;
    let text = String::from_utf8(data).map_err(|_| StoreError::InvalidUtf8)?;
    Ok(PersistedDocument::new(text, None))
}

/// Whether another handle holds `url` open without `FILE_SHARE_DELETE`,
/// distinguishing transient TeX/AV sharing locks from ACL/read-only denials.
#[cfg(windows)]
fn is_sharing_locked(url: &Path) -> bool {
    use std::os::windows::fs::OpenOptionsExt;
    const DELETE: u32 = 0x0001_0000;
    const SHARE_ALL: u32 = 1 | 2 | 4;
    matches!(
        std::fs::OpenOptions::new()
            .access_mode(DELETE)
            .share_mode(SHARE_ALL)
            .open(url)
            .err()
            .and_then(|error| error.raw_os_error()),
        Some(32 | 33)
    )
}

fn classify_io(error: std::io::Error) -> StoreError {
    use std::io::ErrorKind;
    #[cfg(windows)]
    match error.raw_os_error() {
        // ERROR_SHARING_VIOLATION / ERROR_LOCK_VIOLATION
        Some(32 | 33) => return StoreError::Locked,
        // ERROR_ACCESS_DENIED / ERROR_WRITE_PROTECT
        Some(5 | 19) => return StoreError::Permission,
        _ => {}
    }
    match error.kind() {
        ErrorKind::PermissionDenied => StoreError::Permission,
        _ => match error.raw_os_error() {
            #[cfg(unix)]
            Some(code) if code == libc::EACCES || code == libc::EPERM || code == libc::EROFS => {
                StoreError::Permission
            }
            _ => StoreError::Other,
        },
    }
}

fn uuid_v4() -> String {
    let mut bytes = [0u8; 16];
    getrandom_16(&mut bytes);
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        bytes[8], bytes[9], bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15]
    )
}

fn getrandom_16(buf: &mut [u8; 16]) {
    // The `getrandom` crate wraps the OS CSPRNG on every platform
    // (getrandom(2) on Unix, BCryptGenRandom on Windows) — one code path.
    if getrandom::getrandom(buf).is_ok() {
        return;
    }
    // Last resort: uniqueness mixing, never expected to run. Time + pid +
    // counter keeps ids distinct even within a single process.
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let mut state = (nanos as u64)
        ^ ((std::process::id() as u64) << 32)
        ^ COUNTER.fetch_add(0x9e3779b97f4a7c15, Ordering::Relaxed);
    for byte in buf.iter_mut() {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        *byte = state as u8;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_absolute_path_preserves_windows_and_unix_roots() {
        assert_eq!(normalize_absolute_path(Path::new(r"E:\thesis\..\paper")), r"E:\paper");
        assert_eq!(normalize_absolute_path(Path::new(r"\\?\E:\thesis\..\paper")), r"E:\paper");
        assert_eq!(normalize_absolute_path(Path::new(r"E:\")), r"E:\");
        assert_eq!(normalize_absolute_path(Path::new(r"\\?\E:\")), r"E:\");
        assert_eq!(
            normalize_absolute_path(Path::new(r"\\?\UNC\server\share\thesis\..\paper")),
            r"\\server\share\paper"
        );
        assert_eq!(
            normalize_absolute_path(Path::new(r"\\server\share\thesis\..\paper")),
            r"\\server\share\paper"
        );
        assert_eq!(
            normalize_absolute_path(Path::new(r"\\?\Volume{1234-5678}\a\..\b")),
            r"\\?\Volume{1234-5678}\b"
        );
        assert_eq!(normalize_absolute_path(Path::new("/tmp/a/b/../c")), "/tmp/a/c");
        assert_eq!(normalize_absolute_path(Path::new("/")), "/");
    }

    #[test]
    fn registry_closes_session_after_project_root_disappears() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "pitex-r14-reg-gone-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let canonical = root.canonicalize().unwrap();
        let file = project_core::ProjectFile {
            document_id: StableDocumentID::new("main").unwrap(),
            path: NormalizedRelativePath::new("main.tex").unwrap(),
        };
        let registry = DocumentSessionRegistry::new();
        let session = registry.open(&canonical, &file, "hello".into(), None).unwrap();
        std::fs::remove_dir_all(&canonical).unwrap();

        assert!(registry.session(&canonical, &file.path).unwrap().is_some());
        assert!(registry.close(&canonical, &session).unwrap());
        assert_eq!(registry.count(), 0);
    }

    #[cfg(unix)]
    #[test]
    fn is_foreign_owned_distinguishes_own_and_foreign_files() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let own = std::env::temp_dir().join(format!(
            "pitex-r14-own-{}-{nanos}.tex",
            std::process::id()
        ));
        std::fs::write(&own, "hi").unwrap();
        assert!(!is_foreign_owned(&own));
        let _ = std::fs::remove_file(&own);

        if unsafe { libc::geteuid() } != 0 {
            let foreign = Path::new("/etc/passwd");
            if foreign.exists() {
                assert!(is_foreign_owned(foreign));
            }
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn adopt_permissions_copies_user_xattr_before_narrowing_0460_mode() {
        use std::ffi::CString;
        use std::os::unix::fs::PermissionsExt;

        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "pitex-r14-0460-xattr-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let dest = dir.join("dest.tex");
        let temp = dir.join("temp.tex");
        std::fs::write(&dest, "dest").unwrap();
        let c_dest = CString::new(dest.to_str().unwrap()).unwrap();
        let c_name = CString::new("user.pitex_origin").unwrap();
        let val = b"origin-value";
        let rc = unsafe {
            libc::setxattr(
                c_dest.as_ptr(),
                c_name.as_ptr(),
                val.as_ptr().cast(),
                val.len(),
                0,
            )
        };
        if rc != 0 {
            let _ = std::fs::remove_dir_all(&dir);
            return;
        }
        std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(0o460)).unwrap();

        let temp_file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)
            .unwrap();
        let res = adopt_permissions(&temp_file, &dest);
        drop(temp_file);

        let mode = std::fs::metadata(&temp).unwrap().permissions().mode() & 0o777;
        let c_temp = CString::new(temp.to_str().unwrap()).unwrap();
        let mut buf = [0u8; 32];
        let got = unsafe {
            libc::getxattr(
                c_temp.as_ptr(),
                c_name.as_ptr(),
                buf.as_mut_ptr().cast(),
                buf.len(),
            )
        };
        let _ = std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(0o644));
        let _ = std::fs::set_permissions(&temp, std::fs::Permissions::from_mode(0o644));
        let _ = std::fs::remove_dir_all(&dir);

        assert!(res.is_ok(), "adopt_permissions failed on 0o460 file with user.* xattr");
        assert_eq!(mode, 0o460);
        assert_eq!(got, val.len() as isize);
        assert_eq!(&buf[..val.len()], val);
    }

    /// R15L-66: read-only folder fallback must check `is_file()` so a writable
    /// FIFO in a `0o555` directory fails immediately instead of hanging.
    #[cfg(unix)]
    #[test]
    fn readonly_folder_fallback_refuses_fifo_without_blocking() {
        use std::ffi::CString;
        use std::os::unix::fs::PermissionsExt;

        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "pitex-r15l66-fifo-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let fifo = dir.join("pipe.tex");
        let c_fifo = CString::new(fifo.to_str().unwrap()).unwrap();
        let rc = unsafe { libc::mkfifo(c_fifo.as_ptr(), 0o666) };
        assert_eq!(rc, 0, "mkfifo failed");
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o555)).unwrap();

        let result = replace(b"hello", &fifo, Destination::Chosen);

        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755));
        let _ = std::fs::remove_dir_all(&dir);

        assert!(
            matches!(result, Err(StoreError::Permission)),
            "expected Permission error on FIFO in 0o555 dir"
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_sharing_lock_retries_and_distinguishes_locked_from_permission() {
        use std::os::windows::fs::OpenOptionsExt;

        // classify_io separates sharing/lock violations (32, 33) from access denied (5, 19).
        assert!(matches!(
            classify_io(std::io::Error::from_raw_os_error(32)),
            StoreError::Locked
        ));
        assert!(matches!(
            classify_io(std::io::Error::from_raw_os_error(33)),
            StoreError::Locked
        ));
        assert!(matches!(
            classify_io(std::io::Error::from_raw_os_error(5)),
            StoreError::Permission
        ));

        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "pitex-r19w01-lock-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("main.tex");
        std::fs::write(&path, "old\n").unwrap();

        // Persistent reader lock without FILE_SHARE_DELETE -> Locked (not PermissionFailure),
        // and the file on disk stays untouched (no non-atomic in-place truncation).
        let held = std::fs::File::options()
            .read(true)
            .share_mode(1 | 2)
            .open(&path)
            .unwrap();
        let outcome = AtomicDocumentStore::new().save(
            "new\n",
            &path,
            Some(DiskContentHash::hashing("old\n")),
        );
        assert!(
            matches!(outcome, DocumentSaveOutcome::Locked { .. }),
            "expected Locked, got {outcome:?}"
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "old\n");
        drop(held);

        // Transient lock released within the retry window -> atomic Saved.
        let held = std::fs::File::options()
            .read(true)
            .share_mode(1 | 2)
            .open(&path)
            .unwrap();
        let releaser = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(80));
            drop(held);
        });
        let outcome = AtomicDocumentStore::new().save(
            "updated\n",
            &path,
            Some(DiskContentHash::hashing("old\n")),
        );
        releaser.join().unwrap();
        assert!(
            matches!(outcome, DocumentSaveOutcome::Saved(_)),
            "expected Saved after transient lock release, got {outcome:?}"
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "updated\n");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
