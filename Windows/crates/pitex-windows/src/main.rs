// GUI subsystem in release builds — no console window when launched from
// Explorer or the Start Menu. Debug builds keep the console for stderr logs.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    #[cfg(windows)]
    ignore_dlls_in_the_current_folder();
    configure_runtime_environment();
    #[cfg(windows)]
    if let Some(icon) = std::env::var_os("PITEX_RUNTIME_SMOKE_ICON") {
        match decode_runtime_icon(std::path::Path::new(&icon)) {
            Ok(()) => std::process::exit(0),
            Err(error) => {
                eprintln!("Bundled icon decode failed: {error}");
                std::process::exit(2);
            }
        }
    }
    #[cfg(windows)]
    if std::env::var_os("PITEX_RUNTIME_SMOKE_SPELLING").is_some() {
        std::process::exit(if pitex_shell::spell::finds_a_typo() { 0 } else { 2 });
    }
    std::process::exit(pitex_shell::run(pitex_shell::identity::app_version(
        env!("CARGO_PKG_VERSION"),
    )));
}

/// R12W-02: a DLL loaded by name alone, as the terminal does with the optional
/// `conpty.dll`, was also looked for in the current folder: for a document
/// opened from Explorer, the folder of a project someone else may have made.
/// A folder given to `SetDllDirectoryW` takes that one's place, and the system
/// folder is searched anyway. Pitex's own folder and `PATH` still are too.
#[cfg(windows)]
fn ignore_dlls_in_the_current_folder() {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetSystemDirectoryW(buffer: *mut u16, size: u32) -> u32;
        fn SetDllDirectoryW(path: *const u16) -> i32;
    }
    let mut system = [0u16; 260];
    unsafe {
        GetSystemDirectoryW(system.as_mut_ptr(), system.len() as u32);
        SetDllDirectoryW(system.as_ptr());
    }
}

/// The bundled layout keeps DLLs in `bin/` beside the exe; GLib/GdkPixbuf
/// resolve `../share` and `../lib` relative to their own DLL, and Fontconfig
/// its `../etc/fonts`. Explicitly select the bundled schemas and loader
/// cache so an inherited MSYS2 setting cannot hide the application's
/// portable runtime.
#[cfg(windows)]
fn configure_runtime_environment() {
    use std::ffi::c_void;
    #[link(name = "gdk_pixbuf-2.0")]
    extern "C" {
        fn gdk_pixbuf_get_formats() -> *mut c_void;
    }
    #[link(name = "gio-2.0")]
    extern "C" {
        fn g_settings_schema_source_get_default() -> *mut c_void;
    }
    #[link(name = "glib-2.0")]
    extern "C" {
        fn g_slist_free(list: *mut c_void);
    }

    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let Some(prefix) = exe.parent().and_then(|bin| bin.parent()) else {
        return;
    };
    // Each library reads its variable once, the first time it is used.
    with_environment(bundled_runtime_environment(prefix), || unsafe {
        g_slist_free(gdk_pixbuf_get_formats());
        g_settings_schema_source_get_default();
    });
}

#[cfg(not(windows))]
fn configure_runtime_environment() {}

/// Runs `load` with `settings` in the environment, then puts back what was
/// there: a program Pitex starts gets the user's own environment. TeX Live
/// reads some of these variables too (R11W-04).
#[cfg(any(windows, test))]
fn with_environment(settings: Vec<(&'static str, std::path::PathBuf)>, load: impl FnOnce()) {
    let inherited: Vec<_> = settings.iter().map(|(name, _)| (*name, std::env::var_os(name))).collect();
    for (name, path) in settings {
        std::env::set_var(name, path);
    }
    load();
    for (name, value) in inherited {
        match value {
            Some(value) => std::env::set_var(name, value),
            None => std::env::remove_var(name),
        }
    }
}

#[cfg(any(windows, test))]
fn bundled_runtime_environment(prefix: &std::path::Path) -> Vec<(&'static str, std::path::PathBuf)> {
    let mut settings = Vec::new();
    let schemas = prefix.join("share/glib-2.0/schemas");
    if schemas.join("gschemas.compiled").is_file() {
        settings.push(("GSETTINGS_SCHEMA_DIR", schemas));
    }
    let pixbuf_cache = prefix.join("lib/gdk-pixbuf-2.0/2.10.0/loaders.cache");
    if pixbuf_cache.is_file() {
        settings.push(("GDK_PIXBUF_MODULE_FILE", pixbuf_cache));
    }
    settings
}

/// Release acceptance decodes a real packaged SVG with the same DLLs and
/// environment as ordinary startup. The optional hook exits before GTK
/// opens a window, so loader errors are visible in the runner's stderr.
#[cfg(windows)]
fn decode_runtime_icon(path: &std::path::Path) -> Result<(), String> {
    use std::ffi::{CStr, CString};
    use std::os::raw::c_char;

    #[repr(C)]
    struct PixbufError {
        domain: u32,
        code: i32,
        message: *mut c_char,
    }
    #[link(name = "gdk_pixbuf-2.0")]
    extern "C" {
        fn gdk_pixbuf_new_from_file(
            filename: *const c_char,
            error: *mut *mut PixbufError,
        ) -> *mut std::ffi::c_void;
    }
    #[link(name = "gobject-2.0")]
    extern "C" {
        fn g_object_unref(object: *mut std::ffi::c_void);
    }
    #[link(name = "glib-2.0")]
    extern "C" {
        fn g_error_free(error: *mut PixbufError);
    }

    let filename = CString::new(path.to_string_lossy().as_bytes()).map_err(|e| e.to_string())?;
    let mut error = std::ptr::null_mut();
    // GTK/GdkPixbuf filename APIs use UTF-8 on Windows, unlike Win32 APIs.
    let image = unsafe { gdk_pixbuf_new_from_file(filename.as_ptr(), &mut error) };
    let message = if error.is_null() {
        None
    } else {
        let message = unsafe { CStr::from_ptr((*error).message) }
            .to_string_lossy()
            .into_owned();
        unsafe { g_error_free(error) };
        Some(message)
    };
    if image.is_null() {
        Err(message.unwrap_or_else(|| format!("Could not decode {}", path.display())))
    } else {
        unsafe { g_object_unref(image) };
        Ok(())
    }
}

#[cfg(test)]
mod runtime_tests {
    use super::{bundled_runtime_environment, with_environment};
    use std::path::PathBuf;

    struct RuntimeDirectory(PathBuf);
    impl RuntimeDirectory {
        fn new() -> Self {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let path =
                std::env::temp_dir().join(format!("pitex-runtime-{}-{nanos}", std::process::id()));
            std::fs::create_dir_all(path.join("etc/fonts")).unwrap();
            std::fs::create_dir_all(path.join("share/glib-2.0/schemas")).unwrap();
            std::fs::create_dir_all(path.join("lib/gdk-pixbuf-2.0/2.10.0")).unwrap();
            Self(path)
        }
    }
    impl Drop for RuntimeDirectory {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn portable_runtime_requires_resources_and_leaves_fontconfig_alone() {
        let runtime = RuntimeDirectory::new();
        assert!(bundled_runtime_environment(&runtime.0).is_empty());
        let schemas = runtime.0.join("share/glib-2.0/schemas");
        let pixbuf_cache = runtime.0.join("lib/gdk-pixbuf-2.0/2.10.0/loaders.cache");
        std::fs::write(runtime.0.join("etc/fonts/fonts.conf"), "<fontconfig/>").unwrap();
        std::fs::write(schemas.join("gschemas.compiled"), b"compiled").unwrap();
        std::fs::write(&pixbuf_cache, b"loaders").unwrap();
        // R11W-04: Fontconfig finds the file beside its own DLL, and TeX
        // Live's XeTeX would read a variable that names it.
        assert_eq!(
            bundled_runtime_environment(&runtime.0),
            vec![("GSETTINGS_SCHEMA_DIR", schemas), ("GDK_PIXBUF_MODULE_FILE", pixbuf_cache)]
        );
    }

    /// R12W-02: `conpty.dll` beside a project's `main.tex` was loaded.
    #[cfg(windows)]
    #[test]
    fn a_dll_in_the_current_folder_is_not_loaded_by_name() {
        #[link(name = "kernel32")]
        extern "system" {
            fn LoadLibraryW(name: *const u16) -> *mut std::ffi::c_void;
            fn FreeLibrary(module: *mut std::ffi::c_void) -> i32;
        }
        let loads = |name: &str| unsafe {
            let module = LoadLibraryW(name.encode_utf16().chain([0]).collect::<Vec<_>>().as_ptr());
            !module.is_null() && FreeLibrary(module) != 0
        };
        let project = RuntimeDirectory::new();
        let system = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32");
        for name in ["pitex-planted-1.dll", "pitex-planted-2.dll"] {
            std::fs::copy(system.join("version.dll"), project.0.join(name)).unwrap();
        }
        let before = std::env::current_dir().unwrap();
        std::env::set_current_dir(&project.0).unwrap();
        let without = loads("pitex-planted-1.dll");
        super::ignore_dlls_in_the_current_folder();
        let with = loads("pitex-planted-2.dll");
        std::env::set_current_dir(before).unwrap();
        assert!(without, "the current folder is searched unless told otherwise");
        assert!(!with);
        assert!(loads("version.dll"), "system folders are still searched");
    }

    /// R11W-04: what a program started later inherits.
    #[test]
    fn runtime_settings_are_gone_once_the_libraries_read_them() {
        const UNSET: &str = "PITEX_TEST_RUNTIME_UNSET";
        const USERS: &str = "PITEX_TEST_RUNTIME_USERS";
        std::env::set_var(USERS, "the user's own");
        with_environment(vec![(UNSET, "bundled".into()), (USERS, "bundled".into())], || {
            assert_eq!(std::env::var(UNSET).unwrap(), "bundled");
            assert_eq!(std::env::var(USERS).unwrap(), "bundled");
        });
        assert_eq!(std::env::var_os(UNSET), None);
        assert_eq!(std::env::var(USERS).unwrap(), "the user's own");
    }

    #[test]
    fn workspace_ops_round_trip_on_windows_paths() {
        use pitex_shell::workspace_ops::*;
        let runtime = RuntimeDirectory::new();
        let project = runtime.0.join("project");
        let external = runtime.0.join("external");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::create_dir_all(&external).unwrap();

        let chapters = create_new_folder(&project, "chapters", &project).unwrap();
        let intro = create_new_file(&chapters, "intro.tex", &project).unwrap();
        let main = create_new_file(&project, "main.tex", &project).unwrap();
        std::fs::write(&main, "\\input{chapters/intro}\n").unwrap();
        std::fs::write(&intro, "Hello").unwrap();

        // External copy-in with conflict handling.
        let ext_file = external.join("intro.tex");
        std::fs::write(&ext_file, "External").unwrap();
        let copy_plan = plan_copy_in(&[ext_file], &chapters, &project).unwrap();
        assert!(copy_plan[0].conflict);
        let (created, error) = execute_copy_in(&copy_plan, ConflictChoice::KeepBoth, &mut |_| Ok(()));
        assert!(error.is_none());
        assert_eq!(created.len(), 1);
        assert!(created[0].ends_with("intro (1).tex"));

        // Drag-to-editor produces POSIX `/` relative paths even on Windows.
        let (snippet, left_out) = latex_insertion_for_drop(&[intro.clone()], &main, &project, "");
        assert_eq!(snippet.as_deref(), Some("\\input{chapters/intro}"));
        assert!(left_out.is_empty());

        // Rename + reference update produces POSIX `/` relative paths, and
        // follows the file by the letter case NTFS finds it in (R12W-13).
        let renamed = rename_entry(&intro, "overview.tex", &project).unwrap();
        let plan = plan_reference_updates(
            &[(intro, renamed)],
            &project,
            &[(main.clone(), "\\input{chapters/intro}\n\\input{Chapters/Intro}\n".to_string())],
        );
        assert_eq!(plan.updates.len(), 1);
        assert_eq!(plan.updates[0].updated_text, "\\input{chapters/overview}\n\\input{chapters/overview}\n");
        assert!(plan.unwritable.is_empty());

        for name in ["COM¹", "com².tex", "COM³.aux", "Lpt¹", "LPT².tex", "lpt³.aux"] {
            assert!(validate_entry_name(name).is_err(), "{name}");
        }
        assert_eq!(validate_entry_name("plot².tex").unwrap(), "plot².tex");
    }

    #[test]
    fn renaming_a_chapter_keeps_references_to_a_distinct_directory_entry() {
        use pitex_shell::workspace_ops::*;
        let runtime = RuntimeDirectory::new();
        let root = &runtime.0;
        let old = create_new_file(root, "K.tex", root).unwrap();
        let other = create_new_file(root, "K.tex", root).unwrap();
        std::fs::write(&old, "one").unwrap();
        std::fs::write(&other, "two").unwrap();
        let renamed = rename_entry(&old, "renamed.tex", root).unwrap();
        assert_eq!(std::fs::read(&other).unwrap(), b"two");
        assert_eq!(std::fs::read(&renamed).unwrap(), b"one");
        let plan = plan_reference_updates(
            &[(old, renamed)],
            root,
            &[(root.join("main.tex"), "\\input{K}\n\\input{K}\n".into())],
        );
        assert_eq!(plan.updates.len(), 1);
        assert_eq!(plan.updates[0].updated_text, "\\input{K}\n\\input{renamed}\n");
    }
}
