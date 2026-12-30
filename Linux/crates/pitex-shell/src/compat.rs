//! Build-variant compatibility shims.
//!
//! Two orthogonal features select the surface:
//!
//! - `modern-gtk` — GTK 4.10+ / libadwaita 1.4+ APIs (file `add_suffix`,
//!   `ContentFit`, `FontDialogButton`, `ColorDialogButton`). Off for the
//!   Ubuntu 22.04 build (GTK 4.6 / libadwaita 1.1), on everywhere else.
//! - `vte` — the embedded VTE terminal. On for Unix desktop builds; off on
//!   Ubuntu 22.04 and Windows, which embed the terminal-core DrawingArea
//!   instead (same API). An external emulator (kgx / gnome-terminal / konsole
//!   / xterm on Linux, `wt` / conhost on Windows) is only the fallback for a
//!   shell that failed to spawn or already exited.

use gtk4::prelude::*;
use libadwaita as adw;
use adw::prelude::*;
#[cfg(feature = "vte")]
use vte4::prelude::*;
use std::path::{Path, PathBuf};

// ─── Settings rows (identical UX on every libadwaita ≥ 1.0) ─────────────

/// `adw::SwitchRow` equivalent — ActionRow + Switch suffix works on
/// libadwaita 1.1, where SwitchRow (1.4) doesn't exist yet.
pub fn switch_row(title: &str) -> (adw::ActionRow, gtk4::Switch) {
    let row = adw::ActionRow::new();
    row.set_title(title);
    let switch = gtk4::Switch::new();
    switch.set_valign(gtk4::Align::Center);
    row.add_suffix(&switch);
    row.set_activatable_widget(Some(&switch));
    (row, switch)
}

/// `adw::EntryRow` equivalent — the suffix entry takes the row's trailing
/// space and expands so long commands stay editable.
pub fn entry_row(title: &str) -> (adw::ActionRow, gtk4::Entry) {
    let row = adw::ActionRow::new();
    row.set_title(title);
    let entry = gtk4::Entry::new();
    entry.set_valign(gtk4::Align::Center);
    entry.set_hexpand(true);
    row.add_suffix(&entry);
    row.set_activatable_widget(Some(&entry));
    (row, entry)
}

/// `adw::SpinRow` equivalent — ActionRow + SpinButton suffix.
pub fn spin_row(title: &str, min: f64, max: f64, step: f64) -> (adw::ActionRow, gtk4::SpinButton) {
    let row = adw::ActionRow::new();
    row.set_title(title);
    let spin = gtk4::SpinButton::with_range(min, max, step);
    spin.set_valign(gtk4::Align::Center);
    row.add_suffix(&spin);
    row.set_activatable_widget(Some(&spin));
    (row, spin)
}

/// Set fixed help text before mounting. GTK 4.14 queries the X11 pointer for
/// any visible widget, even an unparented one. Keep it hidden during the setter
/// so the native tooltip/accessibility properties are stored without that query.
pub fn initial_tooltip(widget: &impl IsA<gtk4::Widget>, text: &str) {
    debug_assert!(widget.root().is_none());
    let visible = widget.is_visible();
    widget.set_visible(false);
    widget.set_tooltip_text(Some(text));
    widget.set_visible(visible);
}

/// Resolve changing help text only when GTK requests a tooltip, avoiding the
/// synchronous X11 pointer query triggered by updating tooltip-text.
pub fn dynamic_tooltip(widget: &impl IsA<gtk4::Widget>, text: impl Fn() -> Option<String> + 'static) {
    widget.connect_query_tooltip(move |_, _, _, _, tooltip| {
        let Some(text) = text() else { return false };
        tooltip.set_text(Some(&text));
        true
    });
    widget.set_has_tooltip(true);
}

// ─── File dialogs ────────────────────────────────────────────────────────
// Newer GTK (24.04+) uses the portal-backed `FileDialog`, which doesn't exist
// on Ubuntu 22.04 (GTK 4.6). The compat path uses `FileChooserDialog` rather
// than `FileChooserNative`: FileChooserNative's fallback never maps a real
// window when no usable xdg-desktop-portal is around, so Open/Save appeared
// to do nothing.

/// Single file picker filtered to TeX/BibTeX sources.
pub fn pick_image_file(
    window: Option<&gtk4::Window>,
    title: &str,
    initial_folder: &Path,
    on_path: impl Fn(PathBuf) + 'static,
) {
    let filter = gtk4::FileFilter::new();
    for ext in ["png", "jpg", "jpeg", "pdf", "eps", "svg", "gif", "webp"] {
        #[cfg(feature = "modern-gtk")]
        filter.add_suffix(ext);
        #[cfg(not(feature = "modern-gtk"))]
        filter.add_pattern(&format!("*.{ext}"));
    }
    #[cfg(feature = "modern-gtk")]
    {
        let dialog = gtk4::FileDialog::new();
        dialog.set_title(title);
        dialog.set_modal(true);
        dialog.set_initial_folder(Some(&gtk4::gio::File::for_path(initial_folder)));
        let filters = gtk4::gio::ListStore::new::<gtk4::FileFilter>();
        filters.append(&filter);
        dialog.set_filters(Some(&filters));
        dialog.set_default_filter(Some(&filter));
        dialog.open(window, gtk4::gio::Cancellable::NONE, move |result| {
            if let Ok(file) = result {
                if let Some(path) = file.path() {
                    on_path(path);
                }
            }
        });
        return;
    }
    #[cfg(not(feature = "modern-gtk"))]
    {
        let dialog = chooser_dialog(window, title, gtk4::FileChooserAction::Open, "Open");
        let _ = dialog.set_current_folder(Some(&gtk4::gio::File::for_path(initial_folder)));
        dialog.add_filter(&filter);
        dialog.connect_response(move |d, response| {
            if response == gtk4::ResponseType::Accept {
                if let Some(path) = d.file().and_then(|f| f.path()) {
                    on_path(path);
                }
            }
            d.close();
        });
        dialog.present();
    }
}

pub fn pick_source_file(
    window: Option<&gtk4::Window>,
    title: &str,
    on_path: impl Fn(PathBuf) + 'static,
) {
    #[cfg(feature = "modern-gtk")]
    {
        let dialog = gtk4::FileDialog::new();
        dialog.set_title(title);
        dialog.set_modal(true);
        let filter = gtk4::FileFilter::new();
        filter.add_suffix("tex");
        filter.add_suffix("bib");
        filter.add_suffix("md");
        filter.add_suffix("markdown");
        let filters = gtk4::gio::ListStore::new::<gtk4::FileFilter>();
        filters.append(&filter);
        dialog.set_filters(Some(&filters));
        dialog.set_default_filter(Some(&filter));
        dialog.open(window, gtk4::gio::Cancellable::NONE, move |result| {
            if let Ok(file) = result {
                if let Some(path) = file.path() {
                    on_path(path);
                }
            }
        });
        return;
    }
    #[cfg(not(feature = "modern-gtk"))]
    {
        let dialog = chooser_dialog(window, title, gtk4::FileChooserAction::Open, "Open");
        let filter = gtk4::FileFilter::new();
        filter.add_pattern("*.tex");
        filter.add_pattern("*.bib");
        filter.add_pattern("*.md");
        filter.add_pattern("*.markdown");
        dialog.add_filter(&filter);
        dialog.connect_response(move |d, response| {
            if response == gtk4::ResponseType::Accept {
                if let Some(path) = d.file().and_then(|f| f.path()) {
                    on_path(path);
                }
            }
            d.destroy();
        });
        dialog.present();
    }
}

/// Multi-select picker (attachment insertion) — returns every selection.
pub fn pick_files(
    window: Option<&gtk4::Window>,
    title: &str,
    on_paths: impl Fn(Vec<PathBuf>) + 'static,
) {
    #[cfg(feature = "modern-gtk")]
    {
        let dialog = gtk4::FileDialog::new();
        dialog.set_title(title);
        dialog.set_modal(true);
        dialog.open_multiple(window, gtk4::gio::Cancellable::NONE, move |result| {
            let Ok(files) = result else { return };
            let paths: Vec<PathBuf> = (0..files.n_items())
                .filter_map(|i| files.item(i).and_then(|o| o.downcast::<gtk4::gio::File>().ok()))
                .filter_map(|f| f.path())
                .collect();
            on_paths(paths);
        });
        return;
    }
    #[cfg(not(feature = "modern-gtk"))]
    {
        let dialog = chooser_dialog(window, title, gtk4::FileChooserAction::Open, "Open");
        dialog.set_select_multiple(true);
        dialog.connect_response(move |d, response| {
            if response == gtk4::ResponseType::Accept {
                let files = d.files();
                let paths: Vec<PathBuf> = (0..files.n_items())
                    .filter_map(|i| {
                        files
                            .item(i)
                            .and_then(|o| o.downcast::<gtk4::gio::File>().ok())
                    })
                    .filter_map(|f| f.path())
                    .collect();
                on_paths(paths);
            }
            d.destroy();
        });
        dialog.present();
    }
}

/// Single `.json` picker (settings import) — same dual-path pattern as
/// `pick_source_file` but filtered to JSON with an all-files fallback.
pub fn pick_settings_file(
    window: Option<&gtk4::Window>,
    title: &str,
    on_path: impl Fn(PathBuf) + 'static,
) {
    #[cfg(feature = "modern-gtk")]
    {
        let dialog = gtk4::FileDialog::new();
        dialog.set_title(title);
        dialog.set_modal(true);
        let filter = gtk4::FileFilter::new();
        filter.add_suffix("json");
        let filters = gtk4::gio::ListStore::new::<gtk4::FileFilter>();
        filters.append(&filter);
        dialog.set_filters(Some(&filters));
        dialog.open(window, gtk4::gio::Cancellable::NONE, move |result| {
            if let Ok(file) = result {
                if let Some(path) = file.path() {
                    on_path(path);
                }
            }
        });
        return;
    }
    #[cfg(not(feature = "modern-gtk"))]
    {
        let dialog = chooser_dialog(window, title, gtk4::FileChooserAction::Open, "Open");
        let filter = gtk4::FileFilter::new();
        filter.add_pattern("*.json");
        dialog.add_filter(&filter);
        dialog.connect_response(move |d, response| {
            if response == gtk4::ResponseType::Accept {
                if let Some(path) = d.file().and_then(|f| f.path()) {
                    on_path(path);
                }
            }
            d.destroy();
        });
        dialog.present();
    }
}

/// Folder picker (project open).
pub fn pick_folder(
    window: Option<&gtk4::Window>,
    title: &str,
    on_path: impl Fn(PathBuf) + 'static,
) {
    #[cfg(feature = "modern-gtk")]
    {
        let dialog = gtk4::FileDialog::new();
        dialog.set_title(title);
        dialog.set_modal(true);
        dialog.select_folder(window, gtk4::gio::Cancellable::NONE, move |result| {
            if let Ok(file) = result {
                if let Some(path) = file.path() {
                    on_path(path);
                }
            }
        });
        return;
    }
    #[cfg(not(feature = "modern-gtk"))]
    {
        let dialog = chooser_dialog(window, title, gtk4::FileChooserAction::SelectFolder, "Open");
        dialog.connect_response(move |d, response| {
            if response == gtk4::ResponseType::Accept {
                if let Some(path) = d.file().and_then(|f| f.path()) {
                    on_path(path);
                }
            }
            d.destroy();
        });
        dialog.present();
    }
}

/// Save-as dialog with an optional suggested name.
pub fn save_file(
    window: Option<&gtk4::Window>,
    title: &str,
    initial_name: Option<&str>,
    on_path: impl Fn(PathBuf) + 'static,
) {
    save_file_or_cancel(window, title, initial_name, move |path| {
        if let Some(path) = path {
            on_path(path);
        }
    });
}

/// `save_file` that also answers `None` when the user picks no file.
pub fn save_file_or_cancel(
    window: Option<&gtk4::Window>,
    title: &str,
    initial_name: Option<&str>,
    on_answer: impl Fn(Option<PathBuf>) + 'static,
) {
    #[cfg(feature = "modern-gtk")]
    {
        let dialog = gtk4::FileDialog::new();
        dialog.set_title(title);
        dialog.set_modal(true);
        if let Some(name) = initial_name {
            dialog.set_initial_name(Some(name));
        }
        dialog.save(window, gtk4::gio::Cancellable::NONE, move |result| {
            on_answer(result.ok().and_then(|file| file.path()));
        });
        return;
    }
    #[cfg(not(feature = "modern-gtk"))]
    {
        let dialog = chooser_dialog(window, title, gtk4::FileChooserAction::Save, "Save");
        if let Some(name) = initial_name {
            dialog.set_current_name(name);
        }
        dialog.connect_response(move |d, response| {
            let chosen = (response == gtk4::ResponseType::Accept).then(|| d.file()).flatten();
            on_answer(chosen.and_then(|f| f.path()));
            d.destroy();
        });
        dialog.present();
    }
}

// FileChooserNative routes through xdg-desktop-portal; without a working
// portal its fallback dialog never maps a real window, so the picker appears
// to do nothing (reported on Ubuntu 22.04). FileChooserDialog renders
// in-process and works everywhere GTK 4.6 runs.
#[allow(deprecated)]
#[cfg(not(feature = "modern-gtk"))]
fn chooser_dialog(
    window: Option<&gtk4::Window>,
    title: &str,
    action: gtk4::FileChooserAction,
    accept_label: &str,
) -> gtk4::FileChooserDialog {
    let dialog = gtk4::FileChooserDialog::new(
        Some(title),
        window,
        action,
        &[("Cancel", gtk4::ResponseType::Cancel), (accept_label, gtk4::ResponseType::Accept)],
    );
    dialog.set_modal(true);
    dialog
}

/// `GtkTextView` hides the mouse pointer while typing via a widget-level
/// "none" cursor and restores it on motion — but the restore is gated on a
/// device-timestamp check that fails on GTK 4.6 (Ubuntu 22.04), leaving the
/// pointer invisible. Re-assert the widget's "text" cursor at idle after
/// each commit — lands after GTK's hide and goes through GTK's normal
/// widget cursor tracking, so other widgets keep their own cursors.
/// (Never set the surface cursor here: while obscured, `view.cursor()` IS
/// the "none" cursor, and a raw surface set bypasses widget tracking.)
pub fn unhide_pointer_on_typing(view: &sourceview5::View) {
    let weak = view.downgrade();
    let buffer = view.buffer();
    let handler = buffer.connect_changed(move |_| {
        let Some(view) = weak.upgrade() else { return };
        gtk4::glib::idle_add_local_once(move || {
            view.set_cursor_from_name(Some("text"));
        });
    });
    disconnect_with_view(view, &buffer, handler);
}

/// Ends a handler on `buffer` when `view` takes another buffer: an open
/// document's buffer outlives the view that showed it.
pub(crate) fn disconnect_with_view(
    view: &sourceview5::View,
    buffer: &gtk4::TextBuffer,
    handler: gtk4::glib::SignalHandlerId,
) {
    let handler = std::cell::Cell::new(Some(handler));
    let buffer = buffer.downgrade();
    view.connect_buffer_notify(move |_| {
        if let (Some(buffer), Some(handler)) = (buffer.upgrade(), handler.take()) {
            buffer.disconnect(handler);
        }
    });
}

/// `set_content_fit(Contain)` is GTK 4.8+; on 4.6 the equivalent is
/// `can_shrink` — the widget preserves aspect by default either way.
pub fn fit_picture(picture: &gtk4::Picture) {
    #[cfg(feature = "modern-gtk")]
    picture.set_content_fit(gtk4::ContentFit::Contain);
    #[cfg(not(feature = "modern-gtk"))]
    picture.set_can_shrink(true);
}

// ─── Web views on Windows ───────────────────────────────────────────────

/// Left, top, right and bottom of `widget` in the pixels of its own window,
/// where a WebView2 child window has to lie to cover it.
pub fn window_edges(widget: &impl IsA<gtk4::Widget>) -> Option<[i32; 4]> {
    let native = widget.native()?;
    let offset = native.surface_transform();
    let bounds = widget.compute_bounds(&native.upcast::<gtk4::Widget>())?;
    Some(physical_edges(&bounds, offset, f64::from(widget.scale_factor())))
}

/// `bounds` in a toplevel or popover, in pixels. GTK draws that widget at
/// `offset` in its window, inside the shadow it draws around it (R11W-09).
fn physical_edges(bounds: &gtk4::graphene::Rect, offset: (f64, f64), scale: f64) -> [i32; 4] {
    let (x, y) = (f64::from(bounds.x()) + offset.0, f64::from(bounds.y()) + offset.1);
    let (width, height) = (f64::from(bounds.width()), f64::from(bounds.height()));
    [x, y, x + width, y + height].map(|edge| (edge * scale) as i32)
}

// ─── Embedded terminal ──────────────────────────────────────────────────

#[cfg(feature = "vte")]
#[derive(Clone)]
pub struct VteTerminal {
    terminal: vte4::Terminal,
    alive: std::rc::Rc<std::cell::Cell<bool>>,
    spawning: std::rc::Rc<std::cell::Cell<bool>>,
    pending: std::rc::Rc<std::cell::RefCell<Vec<(String, Option<std::path::PathBuf>)>>>,
}

/// Filters `std::env::vars_os()` into UTF-8 `KEY=VALUE` pairs without panicking
/// on non-UTF-8 environment entries (R6-51).
#[cfg(any(feature = "vte", test))]
fn utf8_env_entries(
    vars: impl IntoIterator<Item = (std::ffi::OsString, std::ffi::OsString)>,
) -> Vec<String> {
    vars.into_iter()
        .filter_map(|(k, v)| Some(format!("{}={}", k.into_string().ok()?, v.into_string().ok()?)))
        .collect()
}

/// Prefixes a Unix shell command with `cd -- <dir> &&` when a project directory
/// is given so commands run in the active project even if the shell started in
/// the app's launch directory or another project (R6-45).
pub(crate) fn unix_command_in_dir(command: &str, dir: Option<&Path>) -> String {
    let Some(dir) = dir.and_then(|d| d.to_str()).filter(|s| !s.is_empty()) else {
        return command.to_string();
    };
    let quoted = format!("'{}'", dir.replace('\'', "'\\''"));
    if command.trim().is_empty() {
        format!("cd -- {quoted}")
    } else {
        format!("cd -- {quoted} && {command}")
    }
}

/// The command language of a Windows terminal shell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WindowsShell {
    Cmd,
    PowerShell,
    /// Git Bash, MSYS2 shells: `cd -- '<dir>' && …`.
    Posix,
    /// Converts Windows paths inside the selected distribution.
    Wsl,
    /// Nushell or another shell with its own syntax.
    Other,
}

/// Keep the argument tail verbatim for CreateProcess. The setting also
/// accepts an unquoted path with spaces and no arguments.
pub(crate) fn windows_shell_parts(setting: &str) -> (&str, &str) {
    let setting = setting.trim();
    if let Some((path, arguments)) = setting.strip_prefix('"').and_then(|s| s.split_once('"')) {
        return (path, arguments.trim_start());
    }
    let lower = setting.to_ascii_lowercase();
    for ext in [".exe", ".cmd", ".bat", ".com"] {
        let mut offset = 0;
        while let Some(pos) = lower[offset..].find(ext) {
            let end = offset + pos + ext.len();
            let rest = &setting[end..];
            if rest.is_empty() {
                return (setting, "");
            }
            if rest.starts_with([' ', '\t']) {
                return (&setting[..end], rest.trim_start());
            }
            offset = end;
        }
    }
    if let Some(space) = setting.find([' ', '\t']) {
        let (word, rest) = setting.split_at(space);
        if !word.contains(['\\', '/', ':']) && rest.trim_start().starts_with(['-', '/']) {
            return (word, rest.trim_start());
        }
    }
    (setting, "")
}

/// Classifies the `customShellExecutable` setting by its file name; no
/// setting means `%COMSPEC%`, cmd.exe.
pub(crate) fn windows_shell(program: Option<&str>) -> WindowsShell {
    let Some(program) = program.map(str::trim).filter(|p| !p.is_empty()) else {
        return WindowsShell::Cmd;
    };
    windows_executable_shell(windows_shell_parts(program).0)
}

pub(crate) fn windows_executable_shell(program: &str) -> WindowsShell {
    let name = program.rsplit(['\\', '/']).next().unwrap_or(program).to_ascii_lowercase();
    match name.strip_suffix(".exe").unwrap_or(&name) {
        "cmd" => WindowsShell::Cmd,
        "powershell" | "pwsh" => WindowsShell::PowerShell,
        "wsl" => WindowsShell::Wsl,
        // R9W-11: System32's `bash.exe` is the WSL launcher, which has no
        // `C:\` paths; a bare `bash` finds it first when WSL is installed.
        "bash" if is_wsl_launcher(program) => WindowsShell::Wsl,
        "bash" | "sh" | "zsh" | "dash" | "ksh" | "mksh" | "fish" => WindowsShell::Posix,
        _ => WindowsShell::Other,
    }
}

fn is_wsl_launcher(program: &str) -> bool {
    let lower = program.to_ascii_lowercase().replace('/', "\\");
    match lower.rsplit_once('\\') {
        Some((folder, _)) => folder.ends_with("\\system32") || folder.ends_with("\\sysnative"),
        None => {
            cfg!(windows)
                && std::env::var_os("SystemRoot")
                    .is_some_and(|root| Path::new(&root).join("System32").join("bash.exe").is_file())
        }
    }
}

/// R9W-10: the line that runs the `.bat` at `script` from the configured
/// shell. MSYS shells (Git Bash) rewrite a lone `/c` into a path, so they
/// get `cmd //c` and single quotes.
///
/// R10W-08: `cmd /c "<path>"` drops the quotes when the path holds one of
/// `&<>()@^|` (a profile folder `Kim (Lab)`). With `/s` only the outer pair
/// of `""<path>""` goes. The line is read by the shell first: `cmd` takes
/// `^"` as a plain quote, so the path stays inside one quoted run;
/// PowerShell passes what follows `--%` as it is; Git Bash enters the
/// folder itself and hands `cmd` only the file name.
#[cfg(any(windows, test))]
/// R15W-08: trusted absolute system path for `cmd.exe`, avoiding bare `cmd`
/// lookup in the project or mirror working directory.
fn windows_cmd_executable() -> String {
    let root = std::env::var("SystemRoot")
        .ok()
        .filter(|s| {
            let trimmed = s.trim();
            !trimmed.is_empty()
                && !trimmed.contains(['%', '"', '\r', '\n', '\0'])
                && (cfg!(windows)
                    || (trimmed.as_bytes().len() >= 2
                        && trimmed.as_bytes()[0].is_ascii_alphabetic()
                        && trimmed.as_bytes()[1] == b':'))
        })
        .unwrap_or_else(|| r"C:\Windows".to_string());
    format!(r"{}\System32\cmd.exe", root.trim_end_matches('\\'))
}

#[cfg(any(windows, test))]
pub(crate) fn windows_batch_command(script: &str, shell: WindowsShell) -> String {
    let quote = |text: &str| format!("'{}'", text.replace('\'', "'\\''"));
    match shell {
        WindowsShell::Wsl => match script.rsplit_once('\\') {
            Some((folder, name)) => format!("({} && cmd.exe /c {})", wsl_change_directory(folder), quote(name)),
            None => format!("cmd.exe /c {}", quote(script)),
        },
        WindowsShell::Posix => match script.rsplit_once('\\') {
            Some((folder, name)) => format!("(cd {} && cmd //c {})", quote(folder), quote(name)),
            None => format!("cmd //c {}", quote(script)),
        },
        // R14W-32 + R15W-08: avoid PowerShell `--%` (which expands `%VAR%`);
        // pass the script through a single-quoted environment variable and
        // invoke the trusted absolute `cmd.exe` path.
        WindowsShell::PowerShell => format!(
            "$env:PITEX_BATCH = {}; try {{ & {} /s /c '\"\"%PITEX_BATCH%\"\"' }} finally {{ Remove-Item Env:PITEX_BATCH -ErrorAction SilentlyContinue }}",
            remote_core::quote_powershell(script),
            remote_core::quote_powershell(&windows_cmd_executable()),
        ),
        // R14W-32 + R15W-08: under interactive `cmd.exe`, a bare `%VAR%` inside
        // double quotes still expands before execution. Use the trusted
        // absolute `cmd.exe` path for normal paths (R10W-08), and when `script`
        // contains `%`, invoke the batch file directly with `%` split outside
        // quotes via `^%` so no two `%` enclose a live variable name and
        // metacharacters stay quoted.
        WindowsShell::Cmd | WindowsShell::Other => {
            if script.contains('%') {
                let mut out = String::new();
                for (index, part) in script.split('%').enumerate() {
                    if index > 0 {
                        out.push_str("^%");
                    }
                    if !part.is_empty() {
                        out.push('"');
                        out.push_str(part);
                        out.push('"');
                    }
                }
                out
            } else {
                format!("\"{}\" /s /c ^\"\"{script}\"^\"", windows_cmd_executable())
            }
        }
    }
}

/// R9W-10: the SSH terminal command's dialect for the configured shell; a
/// POSIX shell would expand `$1` inside `cmd.exe`'s double quotes.
pub(crate) fn windows_local_shell(shell: WindowsShell) -> remote_core::LocalShell {
    match shell {
        WindowsShell::PowerShell => remote_core::LocalShell::PowerShell,
        WindowsShell::Posix => remote_core::LocalShell::Posix,
        WindowsShell::Wsl => remote_core::LocalShell::Wsl,
        WindowsShell::Cmd | WindowsShell::Other => remote_core::LocalShell::Cmd,
    }
}

/// R15W-23: fish-compatible (and POSIX sh/bash/zsh-compatible) WSL directory
/// guard that checks for a nonempty converted path before calling `cd`.
fn wsl_change_directory(dir: &str) -> String {
    let quoted = dir.replace('\'', "'\\''");
    format!("test -n \"$(wslpath -u '{quoted}')\" && cd -- \"$(wslpath -u '{quoted}')\"")
}

pub(crate) const CMD_UNSAFE_DIR_MESSAGE: &str =
    "cmd.exe cannot safely open folders containing '%' or '\"'; switch the terminal shell to PowerShell.";

/// Checked variant of `cmd_change_directory` that refuses `%`, `"`, and
/// control characters so `cmd.exe` cannot expand `%VAR%` or split lines.
pub(crate) fn try_cmd_change_directory(dir: &str) -> Result<String, &'static str> {
    if dir.chars().any(|c| matches!(c, '\r' | '\n' | '\0')) {
        return Err("Directory path contains control characters.");
    }
    if dir.contains(['%', '"']) {
        return Err(CMD_UNSAFE_DIR_MESSAGE);
    }
    if dir.starts_with(r"\\") {
        Ok(format!("popd 2>nul & pushd \"{dir}\""))
    } else {
        Ok(format!("cd /d \"{dir}\""))
    }
}

/// `cmd.exe` text that enters `dir`. `cd` refuses a UNC path, and `pushd`
/// maps a drive letter for one that only `popd` releases (R9W-07): a UNC
/// folder pops the previous command's letter first; any other uses `cd /d`.
/// Returns empty when `dir` cannot be safely represented in `cmd.exe`.
#[cfg(test)]
pub(crate) fn cmd_change_directory(dir: &str) -> String {
    try_cmd_change_directory(dir).unwrap_or_default()
}

/// R10W-07: `cmd.exe` refuses a UNC current directory and starts in
/// `C:\Windows`, so the terminal starts it without one and sends
/// `cmd_change_directory` for the folder this returns.
#[cfg(any(windows, test))]
pub(crate) fn cmd_unc_directory(dir: Option<&Path>, shell: WindowsShell) -> Option<String> {
    let clean = dir.map(crate::workspace_ops::strip_verbatim_prefix);
    let dir = clean.as_deref().and_then(Path::to_str).filter(|d| d.starts_with(r"\\"))?;
    (shell == WindowsShell::Cmd).then(|| dir.to_owned())
}

/// Checked Windows counterpart of `unix_command_in_dir`, in the language of `shell`.
pub(crate) fn try_windows_command_in_dir(
    command: &str,
    dir: Option<&Path>,
    shell: WindowsShell,
) -> Result<String, &'static str> {
    let clean = dir.map(crate::workspace_ops::strip_verbatim_prefix);
    let Some(dir) = clean.as_deref().and_then(|d| d.to_str()).filter(|s| !s.is_empty()) else {
        return Ok(command.to_string());
    };
    if dir.chars().any(|c| matches!(c, '\r' | '\n' | '\0')) {
        return Err("Directory path contains control characters.");
    }
    match shell {
        WindowsShell::PowerShell => {
            let quoted = remote_core::quote_powershell(dir);
            if command.trim().is_empty() {
                Ok(format!("Set-Location -LiteralPath {quoted}"))
            } else {
                // R15W-22: gate execution on Set-Location success using syntax
                // compatible with Windows PowerShell 5.1 and PowerShell 7.
                Ok(format!("Set-Location -LiteralPath {quoted}; if ($?) {{ {command} }}"))
            }
        }
        WindowsShell::Cmd => {
            let change = try_cmd_change_directory(dir)?;
            if command.trim().is_empty() {
                Ok(change)
            } else {
                Ok(format!("{change} && {command}"))
            }
        }
        WindowsShell::Posix => Ok(unix_command_in_dir(command, Some(Path::new(dir)))),
        WindowsShell::Wsl => {
            let change = wsl_change_directory(dir);
            if command.trim().is_empty() {
                Ok(change)
            } else {
                Ok(format!("{change} && {command}"))
            }
        }
        WindowsShell::Other => Ok(command.to_string()),
    }
}

/// Windows counterpart of `unix_command_in_dir`, in the language of `shell`.
/// Never emits an unsafe `cmd.exe` directory change containing `%` or `"`.
pub(crate) fn windows_command_in_dir(command: &str, dir: Option<&Path>, shell: WindowsShell) -> String {
    try_windows_command_in_dir(command, dir, shell).unwrap_or_default()
}

/// R10W-09 + R15W-13: the raw command line of the conhost fallback's `cmd`.
/// `/s /k "{command}"` wraps the command in a single outer quote pair that
/// `cmd.exe /s` always strips once, preserving inner quotes and `%`-split
/// batch paths without `\"` mangling.
#[cfg(any(windows, test))]
fn windows_conhost_line(command: &str) -> String {
    format!("/s /k \"{command}\"")
}

/// R15W-14: Windows Terminal (`wt.exe`) parses its command line through
/// `CommandLineToArgvW`, which strips syntactic `cmd.exe` quotes and splits
/// quote-sensitive commands (Agent Sign-In, `cd /d "C:\"`, `cd /d "C:\R&D"`).
/// Route quote/metacharacter-sensitive commands straight to the direct
/// new-console `cmd.exe /s /k` path.
#[cfg(any(windows, test))]
fn prefer_direct_conhost(command: &str) -> bool {
    command.contains(['"', '^', '&', '|', '<', '>', '%', '(', ')', ';'])
}

/// R14W-06: raw command line for Windows Terminal (`wt.exe`). Passes `-d`
/// with any verbatim prefix stripped, escapes `;` as `\;` so `wt.exe` does
/// not split subcommands, and passes `cmd /k <command>` without `\"` mangling.
#[cfg(any(windows, test))]
fn windows_wt_line(command: &str, dir: Option<&Path>) -> String {
    let mut line = String::new();
    if let Some(clean) = dir.map(crate::workspace_ops::strip_verbatim_prefix) {
        if let Some(text) = clean.to_str().filter(|s| !s.is_empty()) {
            let escaped = text.replace(';', r"\;");
            line.push_str("-d ");
            line.push('"');
            let mut backslashes = 0usize;
            for ch in escaped.chars() {
                match ch {
                    '\\' => backslashes += 1,
                    '"' => {
                        for _ in 0..backslashes * 2 + 1 {
                            line.push('\\');
                        }
                        line.push('"');
                        backslashes = 0;
                    }
                    _ => {
                        for _ in 0..backslashes {
                            line.push('\\');
                        }
                        backslashes = 0;
                        line.push(ch);
                    }
                }
            }
            for _ in 0..backslashes * 2 {
                line.push('\\');
            }
            line.push_str("\" ");
        }
    }
    line.push_str("cmd /k ");
    line.push_str(&command.replace(';', r"\;"));
    line
}

/// The bottom-console terminal. `vte` builds embed a real VTE widget
/// running a login shell; Ubuntu 22.04 and Windows have no VTE-GTK4, so
/// they embed the `terminal-core` + DrawingArea terminal instead — same
/// API, same behavior. An external emulator is only the fallback for a
/// shell that failed to spawn or already exited.
pub enum ShellTerminal {
    #[cfg(feature = "vte")]
    Embedded(VteTerminal),
    #[cfg(not(feature = "vte"))]
    Embedded(crate::terminal::EmbeddedTerminal),
}

impl ShellTerminal {
    pub fn new() -> Self {
        #[cfg(feature = "vte")]
        {
            let terminal = vte4::Terminal::new();
            terminal.set_scrollback_lines(10_000);
            terminal.set_scroll_on_output(false);
            terminal.set_scroll_on_keystroke(true);
            let alive = std::rc::Rc::new(std::cell::Cell::new(false));
            let alive_exit = alive.clone();
            terminal.connect_child_exited(move |_, _| alive_exit.set(false));
            Self::Embedded(VteTerminal {
                terminal,
                alive,
                spawning: std::rc::Rc::new(std::cell::Cell::new(false)),
                pending: std::rc::Rc::new(std::cell::RefCell::new(Vec::new())),
            })
        }
        #[cfg(not(feature = "vte"))]
        {
            Self::Embedded(crate::terminal::EmbeddedTerminal::new())
        }
    }

    /// The widget placed inside the console pane.
    pub fn widget(&self) -> gtk4::Widget {
        match self {
            #[cfg(feature = "vte")]
            Self::Embedded(t) => t.terminal.clone().upcast(),
            #[cfg(not(feature = "vte"))]
            Self::Embedded(t) => t.widget(),
        }
    }

    /// ANSI status text — rendered into the grid like child output.
    pub fn feed(&self, text: &str) {
        match self {
            #[cfg(feature = "vte")]
            Self::Embedded(t) => t.terminal.feed(text.as_bytes()),
            #[cfg(not(feature = "vte"))]
            Self::Embedded(t) => t.feed(text),
        }
    }

    /// A command line to the shell's stdin. If the embedded shell never
    /// spawned or already exited, respawns it in `dir` (falling back to an
    /// external terminal emulator if respawn fails) so interactive flows
    /// (Pi sign-in, custom commands) keep working (R6-41, R6-45).
    pub fn send(&self, command: &str, dir: Option<&Path>) {
        match self {
            #[cfg(feature = "vte")]
            Self::Embedded(t) => {
                if t.alive.get() {
                    let line = unix_command_in_dir(command, dir);
                    t.terminal.feed_child(format!("{line}\r").as_bytes());
                } else if t.spawning.get() {
                    t.pending
                        .borrow_mut()
                        .push((command.to_string(), dir.map(Path::to_path_buf)));
                } else {
                    t.pending
                        .borrow_mut()
                        .push((command.to_string(), dir.map(Path::to_path_buf)));
                    self.spawn_shell(dir, |_| {});
                }
            }
            #[cfg(not(feature = "vte"))]
            Self::Embedded(t) => t.send(command, dir),
        }
    }

    /// Spawn the login shell on the embedded PTY. The non-VTE spawn is
    /// synchronous — the callback still reports success/failure so
    /// `terminal_running` stays honest.
    pub fn spawn_shell(&self, dir: Option<&Path>, on_result: impl Fn(bool) + 'static) {
        match self {
            #[cfg(feature = "vte")]
            Self::Embedded(t) => {
                t.spawning.set(true);
                let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/bash".into());
                let mut env = utf8_env_entries(std::env::vars_os());
                env.push("TERM=xterm-256color".into());
                env.push("COLORTERM=truecolor".into());
                env.push("TERM_PROGRAM=Pitex".into());
                let argv = [shell.as_str(), "-l"];
                let envv: Vec<&str> = env.iter().map(|s| s.as_str()).collect();
                let spawn_dir = dir.map(Path::to_path_buf);
                let dir_str = dir.map(|d| d.to_string_lossy().into_owned());
                let vte = t.clone();
                t.terminal.spawn_async(
                    vte4::PtyFlags::DEFAULT,
                    dir_str.as_deref(),
                    &argv,
                    &envv,
                    gtk4::glib::SpawnFlags::DEFAULT,
                    || {},
                    -1,
                    gtk4::gio::Cancellable::NONE,
                    move |result| {
                        vte.spawning.set(false);
                        let ok = result.is_ok();
                        vte.alive.set(ok);
                        let queued: Vec<_> = vte.pending.borrow_mut().drain(..).collect();
                        for (cmd, cmd_dir) in queued {
                            if ok {
                                let line = if cmd_dir == spawn_dir {
                                    cmd
                                } else {
                                    unix_command_in_dir(&cmd, cmd_dir.as_deref())
                                };
                                vte.terminal.feed_child(format!("{line}\r").as_bytes());
                            } else if run_in_external_terminal(&cmd, cmd_dir.as_deref()) {
                                vte.terminal.feed(
                                    format!("\r\n\u{1b}[90m→ ran in external terminal: {cmd}\u{1b}[0m\r\n")
                                        .as_bytes(),
                                );
                            } else {
                                vte.terminal.feed(
                                    format!("\r\nNo terminal emulator found to run: {cmd}\r\n")
                                        .as_bytes(),
                                );
                            }
                        }
                        on_result(ok);
                    },
                );
            }
            #[cfg(not(feature = "vte"))]
            Self::Embedded(t) => t.spawn_shell(dir, on_result),
        }
    }

    pub fn set_font(&self, font: Option<&gtk4::pango::FontDescription>) {
        match self {
            #[cfg(feature = "vte")]
            Self::Embedded(t) => t.terminal.set_font(font),
            #[cfg(not(feature = "vte"))]
            Self::Embedded(t) => t.set_font(font),
        }
    }

    /// Embedded shells report exit so the transcript can note it.
    pub fn connect_exited(&self, f: impl Fn(&Self) + Send + 'static) {
        match self {
            #[cfg(feature = "vte")]
            Self::Embedded(t) => {
                let this = self.clone_ref();
                t.terminal.connect_child_exited(move |_, _| f(&this));
            }
            #[cfg(not(feature = "vte"))]
            Self::Embedded(t) => {
                t.connect_exited(move |inner| f(&Self::Embedded(inner.clone())));
            }
        }
    }

    #[cfg(feature = "vte")]
    fn clone_ref(&self) -> Self {
        match self {
            Self::Embedded(t) => Self::Embedded(t.clone()),
        }
    }

    /// Ensures the embedded Windows terminal is spawned (falling back to
    /// `WindowsShell::Cmd` for the external `cmd /k` fallback if ConPTY fails).
    #[cfg(all(windows, not(feature = "vte")))]
    #[allow(dead_code)]
    pub(crate) fn ensure_running_shell(&self, dir: Option<&Path>) -> WindowsShell {
        match self {
            Self::Embedded(t) => {
                t.ensure_spawned(dir);
                t.running_shell().unwrap_or(WindowsShell::Cmd)
            }
        }
    }
}

/// Fallback for a dead/unspawned embedded shell — the updater uses the
/// same path for `sudo apt install`.
pub fn run_in_external_terminal(command: &str, dir: Option<&Path>) -> bool {
    spawn_external_terminal(command, dir)
}

/// Spawns a terminal emulator, briefly checks for immediate launch failure so
/// we can try the next candidate, and always reaps the child so no zombie is
/// left behind (R14L-64).
#[cfg(windows)]
fn spawn_and_reap_terminal(cmd: std::process::Command) -> bool {
    spawn_and_reap_terminal_with_probe(cmd, std::time::Duration::from_millis(500))
}

fn spawn_and_reap_terminal_with_probe(
    mut cmd: std::process::Command,
    probe: std::time::Duration,
) -> bool {
    let Ok(mut child) = cmd.spawn() else {
        return false;
    };
    let probe_deadline = std::time::Instant::now() + probe;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) => {
                if std::time::Instant::now() >= probe_deadline {
                    std::thread::spawn(move || {
                        let _ = child.wait();
                    });
                    return true;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Err(_) => {
                std::thread::spawn(move || {
                    let _ = child.wait();
                });
                return true;
            }
        }
    }
}

/// Try common terminal emulators in order; each stays open after the
/// command finishes so sign-in output remains readable.
#[cfg(unix)]
fn spawn_external_terminal(command: &str, dir: Option<&Path>) -> bool {
    spawn_external_terminal_with_probe(command, dir, std::time::Duration::from_millis(500))
}

#[cfg(unix)]
fn spawn_external_terminal_with_probe(
    command: &str,
    dir: Option<&Path>,
    probe: std::time::Duration,
) -> bool {
    // The native folder name: a lossy one could name another folder.
    let dir_arg = dir.map(|d| {
        let mut arg = std::ffi::OsString::from("--working-directory=");
        arg.push(d);
        arg
    });
    let hold = format!("{command}; exec bash");
    let candidates: [(&str, Vec<String>); 4] = [
        (
            "kgx",
            vec!["--".into(), "bash".into(), "-c".into(), hold.clone()],
        ),
        (
            "gnome-terminal",
            vec!["--".into(), "bash".into(), "-c".into(), hold.clone()],
        ),
        (
            "konsole",
            vec!["-e".into(), "bash".into(), "-c".into(), hold.clone()],
        ),
        ("xterm", vec!["-e".into(), "bash".into(), "-c".into(), hold]),
    ];
    for (bin, args) in candidates {
        let mut cmd = std::process::Command::new(bin);
        // Only the GNOME emulators take --working-directory; the rest
        // inherit the app's cwd.
        if let Some(d) = dir {
            cmd.current_dir(d);
        }
        if let Some(d) = &dir_arg {
            if matches!(bin, "kgx" | "gnome-terminal") {
                cmd.arg(d);
            }
        }
        cmd.args(&args);
        if spawn_and_reap_terminal_with_probe(cmd, probe) {
            return true;
        }
    }
    false
}

/// Windows counterpart: `cmd /k` keeps the console open after the command —
/// the same "stay readable" contract the Unix `; exec bash` tail gives.
/// Windows Terminal (`wt`) is preferred; the conhost fallback works on every
/// Windows install.
#[cfg(windows)]
fn spawn_external_terminal(command: &str, dir: Option<&Path>) -> bool {
    use std::os::windows::process::CommandExt;
    let clean_dir = dir.map(crate::workspace_ops::strip_verbatim_prefix);
    if !prefer_direct_conhost(command) {
        let mut wt = std::process::Command::new("wt");
        wt.raw_arg(windows_wt_line(command, clean_dir.as_deref()));
        if let Some(d) = &clean_dir {
            wt.current_dir(d);
        }
        if spawn_and_reap_terminal(wt) {
            return true;
        }
    }
    const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;
    let mut conhost = std::process::Command::new(windows_cmd_executable());
    conhost.raw_arg(windows_conhost_line(command)).creation_flags(CREATE_NEW_CONSOLE);
    if let Some(d) = &clean_dir {
        conhost.current_dir(d);
    }
    spawn_and_reap_terminal(conhost)
}

// ─── Font / color pickers ────────────────────────────────────────────────

/// Editor-font picker. GTK 4.10's `FontDialogButton` on modern builds;
/// `GtkFontButton` on 22.04 — deprecated in 4.10, but the only stock font
/// picker GTK 4.6 ships.
pub enum FontPicker {
    #[cfg(feature = "modern-gtk")]
    Dialog(gtk4::FontDialogButton),
    /// Only constructed when `modern-gtk` is off.
    #[allow(dead_code)]
    #[allow(deprecated)]
    Button(gtk4::FontButton),
}

impl FontPicker {
    pub fn new() -> Self {
        #[cfg(feature = "modern-gtk")]
        {
            Self::Dialog(gtk4::FontDialogButton::new(Some(gtk4::FontDialog::new())))
        }
        #[cfg(not(feature = "modern-gtk"))]
        #[allow(deprecated)]
        {
            Self::Button(gtk4::FontButton::new())
        }
    }

    pub fn widget(&self) -> &gtk4::Widget {
        match self {
            #[cfg(feature = "modern-gtk")]
            Self::Dialog(b) => b.upcast_ref(),
            Self::Button(b) => b.upcast_ref(),
        }
    }

    pub fn set_font_desc(&self, desc: &gtk4::pango::FontDescription) {
        match self {
            #[cfg(feature = "modern-gtk")]
            Self::Dialog(b) => b.set_font_desc(desc),
            #[allow(deprecated)]
            Self::Button(b) => b.set_font_desc(desc),
        }
    }

    pub fn font_desc(&self) -> Option<gtk4::pango::FontDescription> {
        match self {
            #[cfg(feature = "modern-gtk")]
            Self::Dialog(b) => b.font_desc(),
            #[allow(deprecated)]
            Self::Button(b) => b.font_desc(),
        }
    }

    /// Fires on notify::font-desc — same signal on both widget families.
    pub fn connect_changed(&self, f: impl Fn(&Self) + 'static) {
        match self {
            #[cfg(feature = "modern-gtk")]
            Self::Dialog(b) => {
                let this = self.clone_ref();
                b.connect_font_desc_notify(move |_| f(&this));
            }
            #[allow(deprecated)]
            Self::Button(b) => {
                let this = self.clone_ref();
                b.connect_font_desc_notify(move |_| f(&this));
            }
        }
    }

    pub fn clone_ref(&self) -> Self {
        match self {
            #[cfg(feature = "modern-gtk")]
            Self::Dialog(b) => Self::Dialog(b.clone()),
            #[allow(deprecated)]
            Self::Button(b) => Self::Button(b.clone()),
        }
    }
}

/// Palette color well. GTK 4.10's `ColorDialogButton` on modern builds;
/// `GtkColorButton` on 22.04 — deprecated in 4.10, but the only stock
/// color picker GTK 4.6 ships. Alpha stays on, matching the modern
/// dialog's `with_alpha`.
pub enum ColorWell {
    #[cfg(feature = "modern-gtk")]
    Dialog(gtk4::ColorDialogButton),
    /// Only constructed when `modern-gtk` is off.
    #[allow(dead_code)]
    #[allow(deprecated)]
    Button(gtk4::ColorButton),
}

impl ColorWell {
    pub fn new() -> Self {
        #[cfg(feature = "modern-gtk")]
        {
            let dialog = gtk4::ColorDialog::new();
            dialog.set_with_alpha(true);
            Self::Dialog(gtk4::ColorDialogButton::new(Some(dialog)))
        }
        #[cfg(not(feature = "modern-gtk"))]
        #[allow(deprecated)]
        {
            let button = gtk4::ColorButton::new();
            button.set_use_alpha(true);
            Self::Button(button)
        }
    }

    pub fn widget(&self) -> &gtk4::Widget {
        match self {
            #[cfg(feature = "modern-gtk")]
            Self::Dialog(b) => b.upcast_ref(),
            Self::Button(b) => b.upcast_ref(),
        }
    }

    pub fn set_rgba(&self, rgba: &gtk4::gdk::RGBA) {
        match self {
            #[cfg(feature = "modern-gtk")]
            Self::Dialog(b) => b.set_rgba(rgba),
            #[allow(deprecated)]
            Self::Button(b) => b.set_rgba(rgba),
        }
    }

    pub fn rgba(&self) -> gtk4::gdk::RGBA {
        match self {
            #[cfg(feature = "modern-gtk")]
            Self::Dialog(b) => b.rgba(),
            #[allow(deprecated)]
            Self::Button(b) => b.rgba(),
        }
    }

    /// notify::rgba on both widget families.
    pub fn connect_changed(&self, f: impl Fn(&Self) + 'static) {
        match self {
            #[cfg(feature = "modern-gtk")]
            Self::Dialog(b) => {
                let this = self.clone_ref();
                b.connect_rgba_notify(move |_| f(&this));
            }
            #[allow(deprecated)]
            Self::Button(b) => {
                let this = self.clone_ref();
                b.connect_rgba_notify(move |_| f(&this));
            }
        }
    }

    fn clone_ref(&self) -> Self {
        match self {
            #[cfg(feature = "modern-gtk")]
            Self::Dialog(b) => Self::Dialog(b.clone()),
            #[allow(deprecated)]
            Self::Button(b) => Self::Button(b.clone()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// R11W-09: 25 px of shadow around a window that is not maximized.
    #[test]
    fn the_page_lies_over_its_pane_inside_the_window_shadow() {
        let pane = gtk4::graphene::Rect::new(1213.0, 93.0, 67.0, 707.0);
        assert_eq!(physical_edges(&pane, (25.0, 25.0), 1.0), [1238, 118, 1305, 825]);
        assert_eq!(physical_edges(&pane, (0.0, 0.0), 2.0), [2426, 186, 2560, 1600]);
    }

    #[test]
    fn unix_command_in_dir_prefixes_cd_and_quotes_single_quotes() {
        assert_eq!(unix_command_in_dir("make pdf", None), "make pdf");
        assert_eq!(
            unix_command_in_dir("pdflatex main.tex", Some(Path::new("/tmp/o'brien/proj"))),
            "cd -- '/tmp/o'\\''brien/proj' && pdflatex main.tex"
        );
        assert_eq!(
            unix_command_in_dir("   ", Some(Path::new("/tmp/proj"))),
            "cd -- '/tmp/proj'"
        );
    }

    #[test]
    fn windows_command_in_dir_speaks_the_language_of_the_shell() {
        let dir = Some(Path::new(r"C:\o'brien"));
        let run = |program: Option<&str>| windows_command_in_dir("pdflatex main.tex", dir, windows_shell(program));
        assert_eq!(
            windows_command_in_dir("pdflatex main.tex", Some(Path::new(r"C:\my paper")), windows_shell(None)),
            r#"cd /d "C:\my paper" && pdflatex main.tex"#
        );
        assert_eq!(run(Some(r"C:\Windows\System32\cmd.exe")), r#"cd /d "C:\o'brien" && pdflatex main.tex"#);
        // R9W-07: each command releases the drive letter the previous
        // `pushd` mapped, so repeated commands never use the letters up.
        assert_eq!(
            windows_command_in_dir("pdflatex main.tex", Some(Path::new(r"\\server\share\paper")), windows_shell(None)),
            r#"popd 2>nul & pushd "\\server\share\paper" && pdflatex main.tex"#
        );
        assert_eq!(run(Some("pwsh.exe")), r"Set-Location -LiteralPath 'C:\o''brien'; if ($?) { pdflatex main.tex }");
        assert_eq!(run(Some(r"C:\Program Files\PowerShell\7\pwsh.exe")), run(Some("powershell")));
        assert_eq!(run(Some(r"C:\Program Files\Git\bin\bash.exe")), r"cd -- 'C:\o'\''brien' && pdflatex main.tex");
        assert_eq!(run(Some(r"C:\msys64\usr\bin\zsh.exe")), run(Some("bash")));
        assert_eq!(
            run(Some("wsl.exe")),
            r#"test -n "$(wslpath -u 'C:\o'\''brien')" && cd -- "$(wslpath -u 'C:\o'\''brien')" && pdflatex main.tex"#
        );
        // R9W-11: the WSL launcher is not Git Bash.
        for launcher in [r"C:\Windows\System32\bash.exe", r"C:\WINDOWS\Sysnative\BASH.EXE"] {
            assert_eq!(windows_shell(Some(launcher)), WindowsShell::Wsl);
            assert_eq!(run(Some(launcher)), run(Some("wsl.exe")));
        }
        assert_eq!(windows_shell(Some(r"C:\Program Files\Git\bin\bash.exe")), WindowsShell::Posix);
        assert_eq!(run(Some(r"C:\tools\nu.exe")), "pdflatex main.tex");
    }

    #[test]
    fn quoted_shell_arguments_do_not_change_the_terminal_dialect() {
        let shell = windows_shell(Some(r#""C:\Program Files\PowerShell\7\pwsh.exe" -NoProfile"#));
        assert_eq!(windows_local_shell(shell), remote_core::LocalShell::PowerShell);
        let ps_bat = windows_batch_command(r"C:\a b\x.bat", shell);
        assert!(!ps_bat.contains("--%"), "PowerShell batch must not use --%: {ps_bat}");
        assert!(
            ps_bat.contains(&format!("& '{}' /s /c", windows_cmd_executable()))
                && ps_bat.contains(r"'C:\a b\x.bat'"),
            "{ps_bat}"
        );
        let wsl = windows_shell(Some(r#""wsl.exe" -d Ubuntu"#));
        assert_eq!(windows_local_shell(wsl), remote_core::LocalShell::Wsl);
        assert_eq!(
            windows_batch_command(r"C:\My Apps\login.bat", wsl),
            r#"(test -n "$(wslpath -u 'C:\My Apps')" && cd -- "$(wslpath -u 'C:\My Apps')" && cmd.exe /c 'login.bat')"#
        );
    }

    /// R9W-10: Git Bash gets its own syntax for the sign-in script and the
    /// SSH terminal command.
    #[test]
    fn a_posix_windows_shell_gets_posix_hand_offs() {
        let bash = windows_shell(Some(r"C:\Git\bin\bash.exe"));
        assert_eq!(windows_batch_command(r"C:\Users\me\Pitex Agent Login.bat", bash), r"(cd 'C:\Users\me' && cmd //c 'Pitex Agent Login.bat')");
        assert_eq!(windows_batch_command(r"C:\o'k\a.bat", bash), r"(cd 'C:\o'\''k' && cmd //c 'a.bat')");
        assert_eq!(
            windows_batch_command(r"C:\a b\x.bat", windows_shell(None)),
            format!("\"{}\" /s /c ^\"\"C:\\a b\\x.bat\"^\"", windows_cmd_executable())
        );
        assert_eq!(windows_local_shell(bash), remote_core::LocalShell::Posix);
        assert_eq!(windows_local_shell(windows_shell(Some("pwsh"))), remote_core::LocalShell::PowerShell);
        assert_eq!(windows_local_shell(windows_shell(None)), remote_core::LocalShell::Cmd);
    }

    #[test]
    fn windows_conhost_fallback_passes_the_command_raw() {
        let command = windows_batch_command(r"C:\Users\Kim (Lab)\pi\Pitex Agent Login.bat", WindowsShell::Cmd);
        assert_eq!(windows_conhost_line(&command), format!("/s /k \"{command}\""));
        assert!(!windows_conhost_line(&command).contains(r#"\""#));
    }

    /// R10W-07: only `cmd` with a UNC folder enters it after the start.
    #[test]
    fn cmd_enters_a_unc_folder_after_it_starts() {
        let unc = Some(Path::new(r"\\nas\share\paper"));
        assert_eq!(cmd_unc_directory(unc, WindowsShell::Cmd).as_deref(), Some(r"\\nas\share\paper"));
        assert_eq!(cmd_unc_directory(Some(Path::new(r"\\?\UNC\nas\share\paper")), WindowsShell::Cmd).as_deref(), Some(r"\\nas\share\paper"));
        assert_eq!(cmd_unc_directory(unc, WindowsShell::PowerShell), None);
        assert_eq!(cmd_unc_directory(Some(Path::new(r"C:\paper")), WindowsShell::Cmd), None);
        assert_eq!(cmd_unc_directory(None, WindowsShell::Cmd), None);
    }

    /// R10W-08: the script path keeps its quotes in `cmd` through `&()@^`.
    #[test]
    fn a_batch_path_with_cmd_special_characters_stays_quoted() {
        let script = r"C:\Users\Kim (Lab) & Co\pi\Pitex Agent Login.bat";
        assert_eq!(
            windows_batch_command(script, WindowsShell::Cmd),
            format!("\"{}\" /s /c ^\"\"{script}\"^\"", windows_cmd_executable())
        );
        let ps = windows_batch_command(script, WindowsShell::PowerShell);
        assert!(!ps.contains("--%"), "must not use --%: {ps}");
        assert!(
            ps.contains(&format!("& '{}' /s /c", windows_cmd_executable()))
                && ps.contains(&format!("'{script}'")),
            "{ps}"
        );
        assert_eq!(
            windows_batch_command(script, WindowsShell::Posix),
            r"(cd 'C:\Users\Kim (Lab) & Co\pi' && cmd //c 'Pitex Agent Login.bat')"
        );
    }

    #[cfg(unix)]
    #[test]
    fn utf8_env_entries_skips_non_utf8_without_panicking() {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;
        let entries = utf8_env_entries([
            (OsString::from("OK"), OsString::from("value")),
            (OsString::from("BAD_VAL"), OsString::from_vec(vec![0xff, 0xfe])),
            (OsString::from_vec(vec![0x80]), OsString::from("ignored")),
        ]);
        assert_eq!(entries, vec!["OK=value".to_string()]);
    }

    #[test]
    fn r14_win_powershell_quotes_unicode_smart_quotes() {
        let cmd = windows_command_in_dir(
            "",
            Some(Path::new("C:\\paper\u{2019} ; whoami ; \u{2018}\u{201A}\u{201B}")),
            WindowsShell::PowerShell,
        );
        assert!(
            cmd.contains("\u{2019}\u{2019}")
                && cmd.contains("\u{2018}\u{2018}")
                && cmd.contains("\u{201A}\u{201A}")
                && cmd.contains("\u{201B}\u{201B}"),
            "PowerShell smart quotes were not escaped: {cmd}"
        );
    }

    #[test]
    fn r14_win_windows_shell_parts_splits_cmd_and_bat_with_flags() {
        assert_eq!(
            windows_shell_parts(r"C:\msys64\msys2_shell.cmd -ucrt64"),
            (r"C:\msys64\msys2_shell.cmd", "-ucrt64")
        );
        assert_eq!(
            windows_shell_parts(r"C:\tools\run.BAT /k foo"),
            (r"C:\tools\run.BAT", "/k foo")
        );
        assert_eq!(
            windows_shell_parts(r"C:\tools\shell.COM -flag"),
            (r"C:\tools\shell.COM", "-flag")
        );
        assert_eq!(
            windows_shell_parts(r#""C:\Program Files\PowerShell\7\pwsh.exe" -NoLogo"#),
            (r"C:\Program Files\PowerShell\7\pwsh.exe", "-NoLogo")
        );
        assert_eq!(
            windows_shell_parts(r"C:\Program Files\PowerShell\7\pwsh.exe"),
            (r"C:\Program Files\PowerShell\7\pwsh.exe", "")
        );
    }

    #[test]
    fn r14_win_wsl_unc_cd_guards_empty_wslpath_and_keeps_dir_for_commands() {
        let unc = windows_command_in_dir("", Some(Path::new(r"\\server\share\paper")), WindowsShell::Wsl);
        assert_ne!(
            unc, r#"cd -- "$(wslpath -u '\\server\share\paper')""#,
            "unguarded wslpath -u silently executes `cd -- \"\"` with exit 0 on unmounted UNC"
        );
        assert!(
            unc.contains(r#"test -n "$(wslpath -u '\\server\share\paper')""#)
                && unc.contains(r#"cd -- "$(wslpath -u '\\server\share\paper')""#),
            "{unc}"
        );
        let with_cmd = windows_command_in_dir("ls", Some(Path::new(r"C:\proj")), WindowsShell::Wsl);
        assert!(with_cmd.contains("wslpath") && with_cmd.ends_with(" && ls"), "WSL terminal_send dropped dir: {with_cmd}");
        assert_eq!(windows_local_shell(WindowsShell::Wsl), remote_core::LocalShell::Wsl);
    }

    #[test]
    fn r14_win_wt_line_passes_dir_escapes_semicolons_and_keeps_raw_cmd_quotes() {
        let bat = windows_batch_command(r"C:\Users\Kim (Lab)\pi\Pitex Agent Login.bat", WindowsShell::Cmd);
        let line = windows_wt_line(&bat, Some(Path::new(r"\\?\C:\my;paper")));
        assert!(line.starts_with(r#"-d "C:\my\;paper" cmd /k "#), "{line}");
        assert!(line.ends_with(&bat), "{line}");
        assert!(!line.contains(r#"\""#), "wt line mangled cmd quotes: {line}");

        let root_line = windows_wt_line("echo a; echo b", Some(Path::new(r"C:\")));
        assert_eq!(root_line, r#"-d "C:\\" cmd /k echo a\; echo b"#);

        let unc_line = windows_wt_line("echo ok", Some(Path::new(r"\\?\UNC\server\share\paper")));
        assert_eq!(unc_line, r#"-d "\\server\share\paper" cmd /k echo ok"#);
    }

    #[test]
    fn r14_win_cmd_percent_and_powershell_batch_guards() {
        assert!(try_cmd_change_directory(r"C:\100%TEMP%").is_err());
        assert!(try_cmd_change_directory(r"\\server\share\100%TEMP%").is_err());
        assert!(try_cmd_change_directory("C:\\bad\ncmd").is_err());
        assert!(try_windows_command_in_dir("echo hi", Some(Path::new(r"C:\100%TEMP%")), WindowsShell::Cmd).is_err());
        assert_eq!(windows_command_in_dir("echo hi", Some(Path::new(r"C:\100%TEMP%")), WindowsShell::Cmd), "");
        assert_eq!(cmd_change_directory(r"C:\100%TEMP%"), "");

        let ps = windows_batch_command("C:\\100%TEMP%\\O\u{2019}Brien\\login.bat", WindowsShell::PowerShell);
        assert!(!ps.contains("--%"), "{ps}");
        assert!(
            ps.contains(&format!("& '{}' /s /c", windows_cmd_executable()))
                && ps.contains("O\u{2019}\u{2019}Brien"),
            "{ps}"
        );

        let cmd_pct = windows_batch_command(r"C:\Users\100%TEMP%\Kim (Lab)\login.bat", WindowsShell::Cmd);
        assert_eq!(cmd_pct, r#""C:\Users\100"^%"TEMP"^%"\Kim (Lab)\login.bat""#);
        assert!(!cmd_pct.contains("%TEMP%"), "{cmd_pct}");

        assert_eq!(
            windows_shell_parts(r"C:\Program Files\PowerShell\7\pwsh.exe -NoLogo"),
            (r"C:\Program Files\PowerShell\7\pwsh.exe", "-NoLogo")
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn r14_linux_external_terminal_reaps_children_and_detects_fast_failure() {
        // Isolate PATH mutation in a child process so sibling test threads are unaffected.
        if std::env::var("PITEX_R14_TERM_REAP_CHILD").as_deref() != Ok("1") {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "compat::tests::r14_linux_external_terminal_reaps_children_and_detects_fast_failure",
                    "--nocapture",
                ])
                .env("PITEX_R14_TERM_REAP_CHILD", "1")
                .env("TMPDIR", "/tmp")
                .output()
                .unwrap();
            assert!(
                output.status.success()
                    && String::from_utf8_lossy(&output.stdout).contains("1 passed; 0 failed"),
                "isolated terminal reaper test failed:\n{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }
        let root = std::env::temp_dir().join(format!("pitex-r14-term-reap-{}", crate::model::uuid_v4()));
        let bin = root.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let pid_file = root.join("kgx.pid");
        crate::write_test_executable(
            &bin.join("kgx"),
            &format!("#!/bin/sh\necho $$ > '{}'\nexit 1\n", pid_file.display()),
            0o755,
        );
        struct Cleanup(PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = Cleanup(root.clone());
        std::env::set_var("PATH", &bin);

        // Use a generous probe window under heavy parallel test load so a slow
        // `/bin/sh` startup never beats the failure detector.
        let probe = std::time::Duration::from_secs(3);
        assert!(!spawn_external_terminal_with_probe("echo nope", None, probe));
        let pid: i32 = std::fs::read_to_string(&pid_file).unwrap().trim().parse().unwrap();
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
        let state = stat
            .rsplit_once(')')
            .and_then(|(_, rest)| rest.split_whitespace().next())
            .unwrap_or("gone");
        assert_ne!(state, "Z", "failed terminal child pid={pid} was left as zombie");

        // Adding a succeeding fallback candidate (xterm) lets fallback succeed after failing kgx.
        let ran = root.join("xterm.ran");
        crate::write_test_executable(
            &bin.join("xterm"),
            &format!("#!/bin/sh\necho ok > '{}'\nexit 0\n", ran.display()),
            0o755,
        );
        assert!(spawn_external_terminal_with_probe("echo ok", None, probe));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while !ran.exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(ran.exists());
    }

    #[test]
    fn r15w_08_13_14_22_23_windows_terminal_command_guards() {
        // R15W-08: trusted absolute cmd.exe path, never bare `cmd `.
        let bat = windows_batch_command(r"C:\Users\Kim (Lab)\pi\Pitex Agent Login.bat", WindowsShell::Cmd);
        assert!(
            bat.starts_with('"') && bat.contains(r"\System32\cmd.exe") && !bat.starts_with("cmd "),
            "{bat}"
        );
        let ps_bat = windows_batch_command(r"C:\Users\Kim (Lab)\pi\Pitex Agent Login.bat", WindowsShell::PowerShell);
        assert!(
            ps_bat.contains(r"\System32\cmd.exe' /s /c") && !ps_bat.contains("& cmd.exe "),
            "{ps_bat}"
        );

        // R15W-13: conhost wraps once with `/s /k "{command}"` for both normal and %-split batch paths.
        let pct_bat = windows_batch_command(r"C:\Users\Kim (Lab)\100%TEMP%\login.bat", WindowsShell::Cmd);
        let conhost_pct = windows_conhost_line(&pct_bat);
        assert_eq!(conhost_pct, format!("/s /k \"{pct_bat}\""));
        assert!(try_cmd_change_directory(r"C:\Papers\100% final").is_err());

        // R15W-14: quote/metacharacter-sensitive commands bypass wt.exe for direct conhost.
        assert!(prefer_direct_conhost(&bat));
        assert!(prefer_direct_conhost(&pct_bat));
        assert!(prefer_direct_conhost(r#"cd /d "C:\""#));
        assert!(prefer_direct_conhost(r#"cd /d "C:\R&D""#));
        assert!(!prefer_direct_conhost("pdflatex main.tex"));

        // R15W-22: PowerShell gates command on Set-Location success using PS 5.1 compatible `if ($?)`.
        let ps_dir = try_windows_command_in_dir("pdflatex main.tex", Some(Path::new(r"C:\my paper")), WindowsShell::PowerShell).unwrap();
        assert_eq!(ps_dir, r"Set-Location -LiteralPath 'C:\my paper'; if ($?) { pdflatex main.tex }");
        let ps_only = try_windows_command_in_dir("", Some(Path::new(r"C:\my paper")), WindowsShell::PowerShell).unwrap();
        assert_eq!(ps_only, r"Set-Location -LiteralPath 'C:\my paper'");

        // R15W-23: WSL directory guard is fish-compatible (no `p=$(...)` assignment) with nonempty check.
        let wsl_dir = try_windows_command_in_dir("echo ok", Some(Path::new(r"C:\O'Brien\My paper")), WindowsShell::Wsl).unwrap();
        assert!(!wsl_dir.contains("p=$("), "POSIX assignment breaks fish: {wsl_dir}");
        assert_eq!(
            wsl_dir,
            r#"test -n "$(wslpath -u 'C:\O'\''Brien\My paper')" && cd -- "$(wslpath -u 'C:\O'\''Brien\My paper')" && echo ok"#
        );
    }
}
