//! Rust port of `Packages/TexApp/Sources/AppPorts` — the platform port
//! contracts the feature layer codes against. Traits are object-safe and
//! synchronous; Linux adapters provide the implementations.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;

pub mod identity;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlatformPortError {
    Unavailable { feature: String, platform: String },
    InvalidCapability,
    AccessDenied(PathBuf),
    StaleCapability(PathBuf),
    ProcessLaunchFailed { executable: PathBuf, reason: String },
    OperationInProgress(String),
    StaticCodeChanged,
    DefaultEditorNotSet(String),
}
impl fmt::Display for PlatformPortError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable { feature, platform } => {
                write!(f, "{feature} is not available on {platform}.")
            }
            Self::InvalidCapability => write!(
                f,
                "Pitex does not have a usable permission for this folder. Choose the folder again with Open."
            ),
            Self::AccessDenied(path) => write!(
                f,
                "Pitex cannot access {}. Choose the folder again with Open.",
                path.display()
            ),
            Self::StaleCapability(path) => write!(
                f,
                "The saved permission for {} is out of date. Choose the folder again with Open.",
                path.display()
            ),
            Self::ProcessLaunchFailed { executable, reason } => {
                write!(f, "Pitex could not run {}. {reason}", executable.display())
            }
            Self::OperationInProgress(name) => write!(f, "{name} is already running."),
            Self::StaticCodeChanged => write!(
                f,
                "Pitex was updated or changed on disk while it was running. Quit and reopen Pitex, then open the project again."
            ),
            Self::DefaultEditorNotSet(reason) => {
                write!(f, "Pitex could not make itself the default editor. {reason}")
            }
        }
    }
}
impl std::error::Error for PlatformPortError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum FileCapabilityAccess {
    ReadOnly,
    ReadWrite,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct FileCapability {
    #[serde(with = "serde_bytes_compat")]
    pub bookmark: Vec<u8>,
    pub access: FileCapabilityAccess,
}

mod serde_bytes_compat {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    pub fn serialize<S: Serializer>(bytes: &[u8], s: S) -> Result<S::Ok, S::Error> {
        // Swift `Data` Codable = array of bytes.
        bytes.serialize(s)
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        Vec::<u8>::deserialize(d)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct FileAccessLease {
    pub id: uuid::Uuid,
    pub url: PathBuf,
    pub access: FileCapabilityAccess,
}

/// Security-scoped-capability equivalent. On Linux the broker issues
/// canonical-path bookmarks; access enforcement is a no-op contract.
pub trait FileCapabilityBroker: Send + Sync {
    fn issue_capability(
        &self,
        url: &std::path::Path,
        access: FileCapabilityAccess,
    ) -> Result<FileCapability, PlatformPortError>;
    fn begin_access(
        &self,
        capability: &FileCapability,
    ) -> Result<FileAccessLease, PlatformPortError>;
    fn end_access(&self, lease: FileAccessLease) -> Result<(), PlatformPortError>;
}

#[derive(Debug, Clone)]
pub struct ProcessRequest {
    pub id: uuid::Uuid,
    pub executable: PathBuf,
    pub arguments: Vec<String>,
    pub environment: BTreeMap<String, String>,
    pub working_directory: Option<PathBuf>,
    pub standard_input: Option<Vec<u8>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessResult {
    pub termination_status: i32,
    pub standard_output: Vec<u8>,
    pub standard_error: Vec<u8>,
}

pub trait ProcessExecuting: Send + Sync {
    fn execute(&self, request: &ProcessRequest) -> Result<ProcessResult, PlatformPortError>;
    fn terminate(&self, id: uuid::Uuid) -> Result<(), PlatformPortError>;
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PDFPoint {
    pub x: f64,
    pub y: f64,
}
impl Eq for PDFPoint {}
impl std::hash::Hash for PDFPoint {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.x.to_bits().hash(state);
        self.y.to_bits().hash(state);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PDFRectangle {
    pub origin: PDFPoint,
    pub width: f64,
    pub height: f64,
}
impl Eq for PDFRectangle {}
impl std::hash::Hash for PDFRectangle {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.origin.hash(state);
        self.width.to_bits().hash(state);
        self.height.to_bits().hash(state);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PDFCoordinateSpace {
    PdfBottomLeft { page: i64, media_box: PDFRectangle },
    ViewTopLeft { page: i64, bounds: PDFRectangle },
}

pub trait PDFCoordinateConverting: Send + Sync {
    fn convert(
        &self,
        point: PDFPoint,
        from: PDFCoordinateSpace,
        to: PDFCoordinateSpace,
    ) -> Result<PDFPoint, PlatformPortError>;
}

pub trait WorkspaceOpening: Send + Sync {
    fn open_document(&self, url: &std::path::Path) -> Result<(), PlatformPortError>;
    fn reveal_in_file_manager(&self, urls: &[PathBuf]) -> Result<(), PlatformPortError>;
    fn trash_items(&self, urls: &[PathBuf]) -> Result<(), PlatformPortError>;
}

pub trait WallClock: Send + Sync {
    fn now_milliseconds(&self) -> u64;
}

pub trait UuidGenerating: Send + Sync {
    fn make_uuid(&self) -> uuid::Uuid;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LogLevel {
    Debug,
    Info,
    Notice,
    Error,
    Fault,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogRecord {
    pub level: LogLevel,
    pub message: String,
    pub metadata: BTreeMap<String, String>,
}

pub trait ApplicationLogging: Send + Sync {
    fn log(&self, record: &LogRecord) -> Result<(), PlatformPortError>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentSnapshot {
    pub revision: u64,
    pub text: document_session_core::DocumentText,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DocumentTextRange {
    pub location: usize,
    pub length: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentMutation {
    pub base_revision: u64,
    pub range: DocumentTextRange,
    pub replacement: String,
}

/// The byte span `before[start..old_end]` that became `after[start..new_end]`.
fn changed_span(before: &str, after: &str) -> (usize, usize, usize) {
    let mut start = common_prefix(before.as_bytes(), after.as_bytes());
    while !before.is_char_boundary(start) { start -= 1; }
    let suffix = common_suffix(&before.as_bytes()[start..], &after.as_bytes()[start..]);
    let mut old_end = before.len() - suffix;
    let mut new_end = after.len() - suffix;
    while !before.is_char_boundary(old_end) { old_end += 1; new_end += 1; }
    (start, old_end, new_end)
}

/// Equal 64-byte chunks compare as one memcmp; a byte-at-a-time walk over a
/// multi-megabyte prefix cost milliseconds per keystroke.
fn common_prefix(a: &[u8], b: &[u8]) -> usize {
    let chunks = a.chunks(64).zip(b.chunks(64)).take_while(|(x, y)| x == y).map(|(x, _)| x.len()).sum::<usize>();
    chunks + a[chunks..].iter().zip(&b[chunks..]).take_while(|(x, y)| x == y).count()
}

fn common_suffix(a: &[u8], b: &[u8]) -> usize {
    let chunks = a.rchunks(64).zip(b.rchunks(64)).take_while(|(x, y)| x == y).map(|(x, _)| x.len()).sum::<usize>();
    let (a, b) = (&a[..a.len() - chunks], &b[..b.len() - chunks]);
    chunks + a.iter().rev().zip(b.iter().rev()).take_while(|(x, y)| x == y).count()
}

impl DocumentMutation {
    pub fn between(before: &str, after: &str, base_revision: u64) -> Self {
        let (start, old_end, new_end) = changed_span(before, after);
        Self {
            base_revision,
            range: DocumentTextRange {
                location: document_session_core::utf16_len(&before[..start]),
                length: document_session_core::utf16_len(&before[start..old_end]),
            },
            replacement: after[start..new_end].to_owned(),
        }
    }
}

/// Replays the editor's pending change (`base` → `mine`) onto text that
/// changed underneath it (`base` → `theirs`). Typed text and their text
/// both survive: where the two changes overlap, only the part of my
/// deletion that their change also touched is not applied.
pub fn merge_pending_edit(base: &str, mine: &str, theirs: &str) -> String {
    let (my_start, my_end, my_new_end) = changed_span(base, mine);
    let (their_start, their_end, their_new_end) = changed_span(base, theirs);
    let shift = |offset: usize| offset - their_end + their_new_end;
    let (start, end) = if my_end <= their_start {
        (my_start, my_end)
    } else if my_start >= their_end {
        (shift(my_start), shift(my_end))
    } else if my_start < their_start {
        // Their text stays after mine; my deletion past it still applies.
        return [
            &theirs[..my_start],
            &mine[my_start..my_new_end],
            &theirs[their_start..their_new_end],
            &theirs[shift(my_end.max(their_end))..],
        ]
        .concat();
    } else {
        (their_new_end, their_new_end.max(shift(my_end.max(their_end))))
    };
    [&theirs[..start], &mine[my_start..my_new_end], &theirs[end..]].concat()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DocumentMutationResult {
    Applied(DocumentSnapshot),
    Rejected { current: DocumentSnapshot },
}

/// UTF-16-range mutation port owned by the editor adapter.
pub trait DocumentSessionPort: Send + Sync {
    fn snapshot(&self) -> DocumentSnapshot;
    fn submit(
        &self,
        mutation: &DocumentMutation,
    ) -> Result<DocumentMutationResult, PlatformPortError>;
}

#[cfg(test)]
mod partial_edit_tests {
    use super::DocumentMutation;
    #[test]
    fn diff_round_trips_unicode_insert_delete_and_replace() {
        let samples = ["", "abc", "한👩🏽‍💻 e\u{301}", "a한bc", "a漢bc", "line\nnext"];
        for before in samples {
            for after in samples {
                let edit = DocumentMutation::between(before, after, 7);
                let mut units: Vec<u16> = before.encode_utf16().collect();
                units.splice(edit.range.location..edit.range.location + edit.range.length,
                             edit.replacement.encode_utf16());
                assert_eq!(String::from_utf16(&units).unwrap(), after);
                assert_eq!(edit.base_revision, 7);
            }
        }
        // Prefixes and suffixes longer than the 64-byte compare chunks, with
        // the change at every alignment: the span is the minimal one.
        let pad = |n: usize| "a한😀".repeat(n);
        for n in 0..12 {
            for sample in samples {
                let before = format!("{}x{}", pad(n), pad(n + 5));
                let after = format!("{}{sample}{}", pad(n), pad(n + 5));
                let edit = DocumentMutation::between(&before, &after, 0);
                let mut units: Vec<u16> = before.encode_utf16().collect();
                units.splice(edit.range.location..edit.range.location + edit.range.length,
                             edit.replacement.encode_utf16());
                assert_eq!(String::from_utf16(&units).unwrap(), after);
                assert!(edit.range.location >= pad(n).encode_utf16().count());
                assert!(edit.range.length <= 1);
            }
        }
        let text = "unchanged ".repeat(10000);
        let edit = DocumentMutation::between(&text, &(text.clone() + "한"), 0);
        assert_eq!(edit.replacement, "한");
        assert_eq!(edit.range.length, 0);
    }

    #[test]
    fn pending_edit_merges_onto_a_concurrent_change() {
        use super::merge_pending_edit as merge;
        // Disjoint: both changes land.
        assert_eq!(merge("ab\ncd", "aXb\ncd", "ab\ncYd"), "aXb\ncYd");
        assert_eq!(merge("ab\ncd", "ab\ncXd", "Yab\ncd"), "Yab\ncXd");
        assert_eq!(merge("한글 text", "한글! text", "한글 텍스트"), "한글! 텍스트");
        // Nothing pending, or nothing changed underneath.
        assert_eq!(merge("abc", "abc", "aYc"), "aYc");
        assert_eq!(merge("abc", "aXc", "abc"), "aXc");
        // Overlap: typed text and their text both survive.
        assert_eq!(merge("abcdef", "abXef", "abcYf"), "abXYf");
        assert_eq!(merge("abcdef", "abcdXf", "aYdef"), "aYdXf");
        assert_eq!(merge("abcdef", "aXf", "abYef"), "aXYf");
        assert_eq!(merge("abcdef", "aXf", "abcYdef"), "aXYf");
        assert_eq!(merge("abc", "aXbc", "aYc"), "aXYc");
        assert_eq!(merge("abcdef", "abcXef", "abYef"), "abYXef");
    }
}

/// The `\\?\` prefix is for the Windows API. A shell association only
/// understands a drive path or a UNC path, and a volume GUID must keep
/// the prefix or the shell treats it as a relative name.
pub fn verbatim_shell_path(wide: &[u16]) -> Vec<u16> {
    const PREFIX: [u16; 4] = [
        b'\\' as u16,
        b'\\' as u16,
        b'?' as u16,
        b'\\' as u16,
    ];
    if !wide.starts_with(&PREFIX) {
        return wide.to_vec();
    }
    let rest = &wide[PREFIX.len()..];
    if rest.len() >= 2 && ascii_letter(rest[0]) && rest[1] == b':' as u16 {
        return rest.to_vec();
    }
    if rest.len() >= 4
        && ascii_upper(rest[0]) == b'U' as u16
        && ascii_upper(rest[1]) == b'N' as u16
        && ascii_upper(rest[2]) == b'C' as u16
        && rest[3] == b'\\' as u16
    {
        let mut out = vec![b'\\' as u16, b'\\' as u16];
        out.extend_from_slice(&rest[4..]);
        return out;
    }
    wide.to_vec()
}

fn ascii_letter(unit: u16) -> bool {
    (b'A' as u16..=b'Z' as u16).contains(&unit) || (b'a' as u16..=b'z' as u16).contains(&unit)
}

fn ascii_upper(unit: u16) -> u16 {
    if (b'a' as u16..=b'z' as u16).contains(&unit) {
        unit - 32
    } else {
        unit
    }
}

#[cfg(test)]
mod verbatim_shell_path_tests {
    use super::verbatim_shell_path;

    fn units(text: &str) -> Vec<u16> {
        text.encode_utf16().collect()
    }

    #[test]
    fn drive_letter_and_unc_drop_the_verbatim_prefix() {
        assert_eq!(
            verbatim_shell_path(&units(r"\\?\C:\논문\draft.pdf")),
            units(r"C:\논문\draft.pdf")
        );
        assert_eq!(
            verbatim_shell_path(&units(r"\\?\UNC\server\논문\draft.pdf")),
            units(r"\\server\논문\draft.pdf")
        );
        assert_eq!(
            verbatim_shell_path(&units(r"\\?\unc\server\share\draft.pdf")),
            units(r"\\server\share\draft.pdf")
        );
    }

    #[test]
    fn a_volume_guid_keeps_the_verbatim_prefix() {
        let path = r"\\?\Volume{12345678-1234-1234-1234-123456789abc}\draft.pdf";
        assert_eq!(verbatim_shell_path(&units(path)), units(path));
    }

    #[test]
    fn a_path_without_the_prefix_is_unchanged() {
        let path = r"C:\논문 & 100%\draft (1).pdf";
        assert_eq!(verbatim_shell_path(&units(path)), units(path));
        let settings = "ms-settings:defaultapps";
        assert_eq!(verbatim_shell_path(&units(settings)), units(settings));
    }
}

#[cfg(test)]
mod platform_port_error_tests {
    use super::PlatformPortError;
    use std::path::PathBuf;

    #[test]
    fn access_denied_names_the_folder_and_the_next_step() {
        let error = PlatformPortError::AccessDenied(PathBuf::from("/Users/me/paper"));
        let message = error.to_string();
        assert!(message.contains("/Users/me/paper"), "{message}");
        assert!(message.contains("Open"), "{message}");
        assert!(!message.contains("AccessDenied"), "{message}");
        assert!(!message.contains("PlatformPortError"), "{message}");
    }

    #[test]
    fn static_code_changed_tells_the_user_to_reopen_pitex() {
        let message = PlatformPortError::StaticCodeChanged.to_string();
        assert_eq!(
            message,
            "Pitex was updated or changed on disk while it was running. Quit and reopen Pitex, then open the project again."
        );
        assert!(!message.contains("permission"), "{message}");
        assert!(!message.contains("folder"), "{message}");
    }
}
