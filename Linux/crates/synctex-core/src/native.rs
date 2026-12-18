//! In-process `synctex view` / `synctex edit` over the vendored upstream
//! parser (Packages/TexCore/Sources/CSyncTeX). The `.synctex(.gz)` is parsed
//! once; each query returns the bytes the CLI prints between
//! `SyncTeX result begin` and `SyncTeX result end`, or "" for no result.
use std::ffi::{c_char, c_double, c_int, CStr, CString};
use std::fmt;
use std::path::Path;
use std::ptr::NonNull;
use std::sync::Mutex;

#[repr(C)]
struct RawIndex {
    _private: [u8; 0],
}

extern "C" {
    fn pitex_synctex_open(output: *const c_char) -> *mut RawIndex;
    fn pitex_synctex_close(handle: *mut RawIndex);
    fn pitex_synctex_view(
        handle: *mut RawIndex,
        input: *const c_char,
        line: c_int,
        column: c_int,
        output_label: *const c_char,
    ) -> *mut c_char;
    fn pitex_synctex_edit(
        handle: *mut RawIndex,
        page: c_int,
        x: c_double,
        y: c_double,
        output_label: *const c_char,
    ) -> *mut c_char;
    fn pitex_synctex_inputs(handle: *mut RawIndex) -> *mut c_char;
    fn pitex_synctex_free_text(text: *mut c_char);
}

struct Handle(NonNull<RawIndex>);
// The C scanner is only reached through the mutex below.
unsafe impl Send for Handle {}

pub struct SyncTeXIndex {
    handle: Mutex<Handle>,
}

impl fmt::Debug for SyncTeXIndex {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SyncTeXIndex")
    }
}

fn c_path(path: &Path) -> Option<CString> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        CString::new(path.as_os_str().as_bytes()).ok()
    }
    #[cfg(not(unix))]
    {
        CString::new(path.to_str()?).ok()
    }
}

fn clamp(value: i64) -> c_int {
    value.clamp(c_int::MIN as i64, c_int::MAX as i64) as c_int
}

impl SyncTeXIndex {
    /// Parses the `.synctex(.gz)` next to `output` (the PDF). `None` when
    /// it is missing or unreadable.
    pub fn open(output: &Path) -> Option<Self> {
        let selected = crate::cli_workspace::metadata_path(output);
        let plain = output.with_extension("synctex");
        if selected.extension().and_then(|ext| ext.to_str()) == Some("gz") && plain.is_file() {
            // Upstream's C parser always opens `<base>.synctex` first and never
            // falls through to `.synctex.gz` when an empty/unusable plain file
            // sits beside it. Stage only the validated `.synctex.gz` into a
            // private temp directory so the parser reads the selected companion.
            let staging = crate::cli_workspace::private_directory().ok()?;
            let staged_gz = staging.join("document.synctex.gz");
            let staged_pdf = staging.join("document.pdf");
            let linked = std::fs::hard_link(&selected, &staged_gz)
                .or_else(|_| std::fs::copy(&selected, &staged_gz).map(|_| ()));
            let opened = linked.ok().and_then(|()| {
                let c_staged = c_path(&staged_pdf)?;
                let raw = unsafe { pitex_synctex_open(c_staged.as_ptr()) };
                NonNull::new(raw).map(|raw| Self {
                    handle: Mutex::new(Handle(raw)),
                })
            });
            let _ = std::fs::remove_dir_all(&staging);
            return opened;
        }
        let output = c_path(output)?;
        let raw = unsafe { pitex_synctex_open(output.as_ptr()) };
        NonNull::new(raw).map(|raw| Self {
            handle: Mutex::new(Handle(raw)),
        })
    }

    /// `synctex view -i line:column:input -o output_label`.
    pub fn view(&self, input: &str, line: i64, column: i64, output_label: &str) -> Option<String> {
        let (input, label) = (CString::new(input).ok()?, CString::new(output_label).ok()?);
        let handle = self.handle.lock().unwrap_or_else(|e| e.into_inner());
        take(unsafe {
            pitex_synctex_view(handle.0.as_ptr(), input.as_ptr(), clamp(line), clamp(column), label.as_ptr())
        })
    }

    /// `synctex edit -o page:x:y:output_label`.
    pub fn edit(&self, page: i64, x: f64, y: f64, output_label: &str) -> Option<String> {
        let label = CString::new(output_label).ok()?;
        let handle = self.handle.lock().unwrap_or_else(|e| e.into_inner());
        take(unsafe { pitex_synctex_edit(handle.0.as_ptr(), clamp(page), x, y, label.as_ptr()) })
    }

    /// The `Input:tag:name` records the parse kept, one per line, so a caller
    /// needing the source table never reads the file again. Bytes as the
    /// engine wrote them: a name need not be UTF-8.
    pub fn input_lines(&self) -> Option<Vec<u8>> {
        let handle = self.handle.lock().unwrap_or_else(|e| e.into_inner());
        let text = unsafe { pitex_synctex_inputs(handle.0.as_ptr()) };
        if text.is_null() {
            return None;
        }
        let bytes = unsafe { CStr::from_ptr(text) }.to_bytes().to_vec();
        unsafe { pitex_synctex_free_text(text) };
        Some(bytes)
    }
}

fn take(text: *mut c_char) -> Option<String> {
    if text.is_null() {
        return None;
    }
    let owned = unsafe { CStr::from_ptr(text) }.to_string_lossy().into_owned();
    unsafe { pitex_synctex_free_text(text) };
    Some(owned)
}

impl Drop for SyncTeXIndex {
    fn drop(&mut self) {
        let handle = self.handle.get_mut().unwrap_or_else(|e| e.into_inner());
        unsafe { pitex_synctex_close(handle.0.as_ptr()) };
    }
}
