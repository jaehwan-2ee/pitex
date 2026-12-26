//! Port of `SettingsStore` + `AppearanceSettings` from
//! `Mac/Sources/Features/SettingsView.swift` and `AppearanceTheme.swift`.
//! `UserDefaults` maps to a JSON plist at
//! `~/.config/pitex/preferences.json` — same keys, same defaults.

use settings_feature::PersistedSettings;
use std::collections::BTreeMap;
use std::path::PathBuf;

/// Flat key→JSON store, mirroring `UserDefaults.standard` keys verbatim so a
/// user's macOS-era expectations carry over.
#[derive(Debug, Default)]
pub struct Preferences {
    values: BTreeMap<String, serde_json::Value>,
    path: PathBuf,
    /// The last write failed: `values` holds changes the file does not.
    unsaved: bool,
}
impl Preferences {
    pub fn standard() -> Self {
        Self::standard_with_notice().0
    }

    /// The store, and the file an unreadable `preferences.json` was moved
    /// to, so the window can say once why its settings were reset.
    pub fn standard_with_notice() -> (Self, Option<PathBuf>) {
        let dir = dirs::config_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(crate::identity::current().xdg_dir_name);
        Self::load(dir.join("preferences.json"))
    }

    pub(crate) fn load(path: PathBuf) -> (Self, Option<PathBuf>) {
        let (values, kept) = match read_values(&path) {
            Ok(values) => (values, None),
            Err(kept) => (BTreeMap::new(), kept),
        };
        (Self { values, path, unsaved: false }, kept)
    }

    /// Adopts what other windows wrote. Skipped while this window holds a
    /// change it could not save, so the next write retries it.
    pub fn refresh(&mut self) {
        if !self.unsaved {
            if let Ok(values) = read_values(&self.path) {
                self.values = values;
            }
        }
    }

    /// Every window is its own process: re-read the file under a lock and
    /// apply only this change, so another window's keys survive.
    fn update(&mut self, change: impl FnOnce(&mut BTreeMap<String, serde_json::Value>)) {
        if let Some(parent) = self.path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _lock = FileLock::acquire(self.path.with_extension("json.lock"));
        self.refresh();
        change(&mut self.values);
        let Ok(data) = serde_json::to_vec_pretty(&self.values) else { return };
        let tmp = self.path.with_extension(format!("json.{}.tmp", std::process::id()));
        let written = std::fs::write(&tmp, &data).and_then(|()| std::fs::rename(&tmp, &self.path));
        self.unsaved = written.is_err();
        if let Err(error) = written {
            let _ = std::fs::remove_file(&tmp);
            eprintln!("pitex: could not save {}: {error}", self.path.display());
        }
    }

    pub fn get(&self, key: &str) -> Option<&serde_json::Value> {
        self.values.get(key)
    }
    pub fn string(&self, key: &str) -> Option<String> {
        self.values.get(key)?.as_str().map(|s| s.to_string())
    }
    pub fn bool(&self, key: &str) -> Option<bool> {
        self.values.get(key)?.as_bool()
    }
    pub fn int(&self, key: &str) -> Option<i64> {
        self.values.get(key)?.as_i64()
    }
    pub fn double(&self, key: &str) -> Option<f64> {
        self.values.get(key)?.as_f64()
    }
    pub fn string_array(&self, key: &str) -> Option<Vec<String>> {
        self.values.get(key)?.as_array().map(|a| {
            a.iter().filter_map(|v| v.as_str().map(String::from)).collect()
        })
    }
    pub fn dictionary(&self, key: &str) -> Option<&serde_json::Map<String, serde_json::Value>> {
        self.values.get(key)?.as_object()
    }
    pub fn contains(&self, key: &str) -> bool {
        self.values.contains_key(key)
    }
    pub fn set(&mut self, key: &str, value: impl Into<serde_json::Value>) {
        let (before, after) = (self.values.get(key).cloned(), value.into());
        self.update(|values| {
            let merged = match values.remove(key) {
                Some(stored) => merge_change(stored, before.as_ref(), after),
                None => after,
            };
            values.insert(key.to_string(), merged);
        });
    }
    pub fn remove(&mut self, key: &str) {
        self.update(|values| {
            values.remove(key);
        });
    }

    /// Settings backup — the same key filter the macOS `SettingsBackup`
    /// applies. The `ai.*` Pitex Agent section and session state
    /// (`pitex.pref.workspace.*`, `commands.<path>`) are per-machine and
    /// never exported.
    const BACKUP_PREFIXES: &'static [&'static str] = &[
        "dev.pitex.",
        "pitex.pref.",
        "appearance.",
        "project.",
        "customShellExecutable",
    ];
    const BACKUP_EXCLUDES: &'static [&'static str] = &["ai.", "pitex.pref.workspace."];

    fn backup_key(key: &str) -> bool {
        Self::BACKUP_PREFIXES.iter().any(|p| key.starts_with(p))
            && !Self::BACKUP_EXCLUDES.iter().any(|p| key.starts_with(p))
    }

    /// `{format, version, preferences:{key: value}}` — the envelope the
    /// macOS export writes, so one file moves between platforms.
    pub fn export_backup(&self) -> serde_json::Value {
        let prefs: serde_json::Map<String, serde_json::Value> = self
            .values
            .iter()
            .filter(|(k, _)| Self::backup_key(k))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        serde_json::json!({
            "format": "pitex-settings",
            "version": 1,
            "preferences": prefs,
        })
    }

    /// Merge a backup file (the envelope above, or a bare key→value map)
    /// into the store; returns the number of applied keys.
    pub fn import_backup(&mut self, data: &[u8]) -> Result<usize, String> {
        let parsed: serde_json::Value =
            serde_json::from_slice(data).map_err(|e| e.to_string())?;
        let root = parsed.as_object().ok_or("Not a settings file")?;
        let prefs = parsed
            .get("preferences")
            .and_then(|v| v.as_object())
            .unwrap_or(root);
        let mut applied = Vec::new();
        for (key, value) in prefs.iter().filter(|(key, _)| Self::backup_key(key)) {
            if key == SettingsStore::SETTINGS_KEY {
                let decoded: PersistedSettings = serde_json::from_value(value.clone())
                    .map_err(|e| format!("Invalid {key}: {e}"))?;
                settings_feature::EditorPreferences::new(
                    decoded.editor.font_size,
                    decoded.editor.tab_width,
                    decoded.editor.wraps_lines,
                    decoded.editor.completes_delimiters,
                )
                .map_err(|e| format!("Invalid {key}: {e}"))?;
                settings_feature::BuildPreferences::new(
                    decoded.build.engine,
                    decoded.build.stops_after_first_error,
                    decoded.build.shell_execution.clone(),
                    decoded.build.custom_shell_acknowledged,
                )
                .map_err(|e| format!("Invalid {key}: {e}"))?;
                let normalized = serde_json::to_value(&decoded).map_err(|e| e.to_string())?;
                applied.push((key.clone(), normalized));
            } else if key == "customShellExecutable"
                && value
                    .as_str()
                    .is_some_and(|v| !v.trim().is_empty() && !runs_here(v))
            {
                // Another platform's shell (`/bin/zsh` from a Mac): this
                // machine keeps its own.
                continue;
            } else {
                applied.push((key.clone(), value.clone()));
            }
        }
        let count = applied.len();
        self.update(|values| values.extend(applied));
        Ok(count)
    }
}

fn executable_entry_exists(path: &std::path::Path, is_windows: bool) -> bool {
    if is_windows {
        // `metadata` / `is_file` fails on Microsoft Store App Execution Aliases
        // (`pwsh.exe`, `wsl.exe`), whereas `symlink_metadata` succeeds (R14W-05).
        std::fs::symlink_metadata(path).is_ok_and(|meta| !meta.is_dir())
    } else {
        path.is_file()
    }
}

fn runs_here_with(program: &str, folders: &[PathBuf], is_windows: bool) -> bool {
    let program = if is_windows {
        crate::compat::windows_shell_parts(program).0
    } else {
        program.trim()
    };
    if program.is_empty() {
        return false;
    }
    let path = std::path::Path::new(program);
    if path.components().count() > 1 || (is_windows && program.contains(['\\', '/', ':'])) {
        return executable_entry_exists(path, is_windows);
    }
    let names: Vec<String> = if is_windows && path.extension().is_none() {
        [".com", ".exe", ".bat", ".cmd"]
            .iter()
            .map(|ext| format!("{program}{ext}"))
            .collect()
    } else {
        vec![program.to_string()]
    };
    folders
        .iter()
        .filter(|dir| !dir.as_os_str().is_empty() && (!is_windows || dir.is_absolute()))
        .any(|dir| {
            names
                .iter()
                .any(|name| executable_entry_exists(&dir.join(name), is_windows))
        })
}

/// Whether `program`, a path or a name looked up on PATH (and System32 on
/// Windows), exists as a runnable file on this machine.
fn runs_here(program: &str) -> bool {
    let mut folders = Vec::new();
    if cfg!(windows) {
        if let Some(root) = std::env::var_os("SystemRoot") {
            if !root.is_empty() {
                folders.push(PathBuf::from(root).join("System32"));
            }
        }
    }
    if let Some(paths) = std::env::var_os("PATH") {
        folders.extend(std::env::split_paths(&paths));
    }
    runs_here_with(program, &folders, cfg!(windows))
}

/// `stored` with this window's change from `before` to `after` applied:
/// changed object fields recurse, list items are added or removed, other
/// values are replaced. When nobody else changed the value it is `after`.
fn merge_change(
    stored: serde_json::Value,
    before: Option<&serde_json::Value>,
    after: serde_json::Value,
) -> serde_json::Value {
    use serde_json::Value;
    // A key this window had not seen yet: its change adds to an empty list or object.
    let (no_items, no_fields) = (Value::Array(Vec::new()), Value::Object(Default::default()));
    let before = match (before, &stored, &after) {
        (None, Value::Array(_), Value::Array(_)) => Some(&no_items),
        (None, Value::Object(_), Value::Object(_)) => Some(&no_fields),
        (before, ..) => before,
    };
    if before == Some(&stored) {
        return after;
    }
    match (stored, before, after) {
        (Value::Object(mut stored), Some(Value::Object(before)), Value::Object(after)) => {
            for key in before.keys().filter(|key| !after.contains_key(*key)) {
                stored.remove(key);
            }
            for (key, value) in after {
                if before.get(&key) != Some(&value) {
                    let merged = match stored.remove(&key) {
                        Some(old) => merge_change(old, before.get(&key), value),
                        None => value,
                    };
                    stored.insert(key, merged);
                }
            }
            Value::Object(stored)
        }
        (Value::Array(mut stored), Some(Value::Array(before)), Value::Array(after)) => {
            stored.retain(|item| !before.contains(item) || after.contains(item));
            for item in after {
                if !before.contains(&item) && !stored.contains(&item) {
                    stored.push(item);
                }
            }
            Value::Array(stored)
        }
        (_, _, after) => after,
    }
}

/// The stored map. `Err(None)`: no file yet (or unreadable for a reason a
/// retry may fix). `Err(Some(bad))`: it did not parse and was moved to `bad`,
/// so the next write cannot overwrite the user's settings.
fn read_values(path: &std::path::Path) -> Result<BTreeMap<String, serde_json::Value>, Option<PathBuf>> {
    let data = std::fs::read(path).map_err(|_| None)?;
    serde_json::from_slice(&data).map_err(|_| {
        // A name of its own, so a second unreadable file never replaces the first kept copy.
        let millis = std::time::UNIX_EPOCH.elapsed().map_or(0, |since| since.as_millis());
        let bad = path.with_extension(format!("json.{millis}.bad"));
        std::fs::rename(path, &bad).ok().map(|()| bad)
    })
}

/// A lock file shared by every window process, created exclusively.
struct FileLock(Option<PathBuf>);

impl FileLock {
    /// Longer than any real write: a lock this old was left by a killed process.
    const STALE: std::time::Duration = std::time::Duration::from_secs(3);

    /// Bounded: past twice `STALE` the write goes ahead unlocked, as it did
    /// before the lock, so the window never hangs.
    fn acquire(path: PathBuf) -> Self {
        let deadline = std::time::Instant::now() + 2 * Self::STALE;
        let mut denied = 0;
        while std::time::Instant::now() < deadline {
            match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(_) => return Self(Some(path)),
                // PermissionDenied: Windows is still deleting the previous lock. Past 200 ms it is
                // a folder that cannot be written, and waiting longer would only freeze the window.
                Err(error)
                    if error.kind() == std::io::ErrorKind::AlreadyExists
                        || (cfg!(windows) && error.kind() == std::io::ErrorKind::PermissionDenied && {
                            denied += 1;
                            denied <= 40
                        }) =>
                {
                    let stale = std::fs::metadata(&path).and_then(|meta| meta.modified()).is_ok_and(|modified| {
                        // A lock dated in the future (the clock moved back) is stale too.
                        modified.elapsed().map_or(true, |age| age > Self::STALE)
                    });
                    if stale {
                        let _ = std::fs::remove_file(&path);
                    }
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                // An unwritable folder: the write below fails and says so.
                Err(_) => break,
            }
        }
        Self(None)
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        if let Some(path) = &self.0 {
            let _ = std::fs::remove_file(path);
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum AgentTransport {
    Pi,
    CliBridge,
    OnDevice,
}

pub(crate) struct AgentProviderChoice {
    pub id: &'static str,
    pub label_key: &'static str,
    pub transport: AgentTransport,
}

pub(crate) const AGENT_PROVIDER_CHOICES: &[AgentProviderChoice] = &[
    AgentProviderChoice {
        id: "pi",
        label_key: "settings.ai.backend_pi",
        transport: AgentTransport::Pi,
    },
    AgentProviderChoice {
        id: "claude",
        label_key: "settings.ai.backend_claude",
        transport: AgentTransport::CliBridge,
    },
    AgentProviderChoice {
        id: "agy",
        label_key: "settings.ai.backend_agy",
        transport: AgentTransport::CliBridge,
    },
    AgentProviderChoice {
        id: "apple-fm",
        label_key: "settings.ai.backend_apple_fm",
        transport: AgentTransport::OnDevice,
    },
];

/// Same sentence as `AppleFMHost.unavailableMessage`. The GTK shell shows it
/// when a Mac preference is opened on Linux or Windows.
pub const ON_DEVICE_UNAVAILABLE_MESSAGE: &str =
    "Apple Foundation Models run in the Pitex Mac app when Apple Intelligence is on. This build cannot start them.";

pub(crate) fn visible_agent_providers() -> impl Iterator<Item = &'static AgentProviderChoice> {
    AGENT_PROVIDER_CHOICES
        .iter()
        .filter(|choice| choice.transport != AgentTransport::OnDevice)
}

pub fn normalize_agent_provider(value: Option<&str>) -> &'static str {
    value
        .and_then(|raw| {
            AGENT_PROVIDER_CHOICES
                .iter()
                .find(|choice| choice.id == raw)
                .map(|choice| choice.id)
        })
        .unwrap_or("pi")
}

/// Claude Code and Antigravity CLI launch the bundled bridge.
pub fn agent_provider_uses_bridge(value: &str) -> bool {
    AGENT_PROVIDER_CHOICES.iter().any(|choice| {
        choice.transport == AgentTransport::CliBridge && choice.id == value
    })
}

pub fn agent_provider_is_on_device(value: &str) -> bool {
    AGENT_PROVIDER_CHOICES
        .iter()
        .any(|choice| choice.transport == AgentTransport::OnDevice && choice.id == value)
}

/// Port of `SettingsStore` — every @Published field with its UserDefaults key
/// and default.
pub struct SettingsStore {
    prefs: Preferences,
    pub settings: PersistedSettings,
}

impl SettingsStore {
    const SETTINGS_KEY: &'static str = "dev.pitex.settings";

    pub fn new(prefs: Preferences) -> Self {
        let settings = prefs
            .get(Self::SETTINGS_KEY)
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_else(PersistedSettings::safe_defaults);
        Self { prefs, settings }
    }

    /// Writes the fields this window changed since `before` and adopts the
    /// stored result, so another window's settings changes survive.
    fn persist_settings(&mut self, before: &PersistedSettings) {
        let (Ok(before), Ok(after)) = (serde_json::to_value(before), serde_json::to_value(&self.settings)) else {
            return;
        };
        self.prefs.update(|values| {
            let merged = match values.remove(Self::SETTINGS_KEY) {
                Some(stored) => merge_change(stored, Some(&before), after.clone()),
                None => after.clone(),
            };
            // A stored blob this version cannot decode (another platform's backup, a hand edit) is
            // replaced whole: merged field by field it would never decode and no change would stick.
            let decodes = serde_json::from_value::<PersistedSettings>(merged.clone()).is_ok();
            values.insert(Self::SETTINGS_KEY.to_string(), if decodes { merged } else { after });
        });
        self.reload();
    }

    // Field accessors with the exact UserDefaults key + default.
    pub fn custom_shell_executable(&self) -> String {
        // The Windows default is cmd — `LoginShellCommandPlan` pairs it with
        // `/c`, the counterpart of bash's `-l -c`.
        let default = if cfg!(windows) { "cmd.exe" } else { "/bin/bash" };
        self.prefs
            .string("customShellExecutable")
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| default.into())
    }
    pub fn set_custom_shell_executable(&mut self, v: &str) {
        self.prefs.set("customShellExecutable", v);
    }
    pub fn switch_to_pdf_on_build(&self) -> bool {
        self.prefs.bool("pitex.pref.build.switchToPDFOnBuild").unwrap_or(true)
    }
    pub fn set_switch_to_pdf_on_build(&mut self, v: bool) {
        self.prefs.set("pitex.pref.build.switchToPDFOnBuild", v);
    }
    /// `pitex.pref.preview.invertPDF` — Dark PDF: the preview inverts page luma.
    pub fn pdf_invert(&self) -> bool {
        self.prefs.bool("pitex.pref.preview.invertPDF").unwrap_or(false)
    }
    pub fn set_pdf_invert(&mut self, v: bool) {
        self.prefs.set("pitex.pref.preview.invertPDF", v);
    }
    /// `pitex.pref.preview.separateWindow` — detach the preview when a project opens.
    pub fn preview_in_separate_window(&self) -> bool {
        self.prefs.bool("pitex.pref.preview.separateWindow").unwrap_or(false)
    }
    pub fn set_preview_in_separate_window(&mut self, v: bool) {
        self.prefs.set("pitex.pref.preview.separateWindow", v);
    }
    pub fn jump_to_cursor_after_build(&self) -> bool {
        self.prefs.bool("pitex.pref.build.jumpToCursorAfterBuild").unwrap_or(true)
    }
    pub fn set_jump_to_cursor_after_build(&mut self, v: bool) {
        self.prefs.set("pitex.pref.build.jumpToCursorAfterBuild", v);
    }
    /// `pitex.pref.build.liveCompileEnabled` — rebuild on source edits
    /// after a coalescing delay, default off. Live builds auto-save open edited
    /// files first and write to the hidden `.pitex-live` output directory
    /// for local projects; SSH projects use the local embedded preview.
    pub fn live_compile_enabled(&self) -> bool {
        self.prefs.bool("pitex.pref.build.liveCompileEnabled").unwrap_or(false)
    }
    pub fn set_live_compile_enabled(&mut self, v: bool) {
        self.prefs.set("pitex.pref.build.liveCompileEnabled", v);
    }
    /// `pitex.pref.build.liveCompileDelayMilliseconds` — coalescing window
    /// from the first pending edit, clamped to 200…10_000, default 700.
    /// SSH preview uses this local coalescing window too.
    pub fn live_compile_delay_milliseconds(&self) -> i64 {
        self.prefs
            .int("pitex.pref.build.liveCompileDelayMilliseconds")
            .unwrap_or(700)
            .clamp(200, 10_000)
    }
    pub fn set_live_compile_delay_milliseconds(&mut self, v: i64) {
        self.prefs.set("pitex.pref.build.liveCompileDelayMilliseconds", v);
    }
    /// `pitex.pref.build.liveCompileFollowCursor` — after a successful
    /// live build, scroll the preview to the caret; default off.
    pub fn live_compile_follow_cursor(&self) -> bool {
        self.prefs
            .bool("pitex.pref.build.liveCompileFollowCursor")
            .unwrap_or(false)
    }
    pub fn set_live_compile_follow_cursor(&mut self, v: bool) {
        self.prefs.set("pitex.pref.build.liveCompileFollowCursor", v);
    }
    /// `pitex.pref.build.livePreviewBackend` — which engine produces the
    /// live editing preview: `"embedded"` (previews edits without saving
    /// source files) or `"compiler"` (project toolchain compatibility
    /// path). Missing or unknown stored values resolve to `"embedded"`;
    /// a persisted `"compiler"` choice is kept. Manual Build still uses
    /// the selected project compiler either way.
    pub fn live_preview_backend(&self) -> &'static str {
        match self.prefs.string("pitex.pref.build.livePreviewBackend").as_deref() {
            Some("compiler") => "compiler",
            _ => "embedded",
        }
    }
    /// Stores only `"embedded"`/`"compiler"`; anything else persists as
    /// `"embedded"`.
    pub fn set_live_preview_backend(&mut self, v: &str) {
        let v = if v == "compiler" { "compiler" } else { "embedded" };
        self.prefs.set("pitex.pref.build.livePreviewBackend", v);
    }
    /// `pitex.pref.update.autoInstall` — on launch, check GitHub Releases
    /// and install a newer package without asking.
    pub fn auto_install_updates(&self) -> bool {
        self.prefs.bool("pitex.pref.update.autoInstall").unwrap_or(false)
    }
    pub fn set_auto_install_updates(&mut self, v: bool) {
        self.prefs.set("pitex.pref.update.autoInstall", v);
    }
    /// Legacy backup key. Plain launches always show Open, even when an
    /// older preferences file still contains true here.
    pub fn restore_session(&self) -> bool {
        self.prefs.bool("pitex.pref.editor.restoreSession").unwrap_or(false)
    }
    pub fn set_restore_session(&mut self, v: bool) {
        self.prefs.set("pitex.pref.editor.restoreSession", v);
    }
    pub fn code_folding(&self) -> bool {
        self.prefs.bool("pitex.pref.editor.codeFolding").unwrap_or(true)
    }
    pub fn set_code_folding(&mut self, v: bool) {
        self.prefs.set("pitex.pref.editor.codeFolding", v);
    }
    pub fn vim_mode(&self) -> bool {
        self.prefs.bool("pitex.pref.editor.vimMode").unwrap_or(false)
    }
    pub fn set_vim_mode(&mut self, v: bool) {
        self.prefs.set("pitex.pref.editor.vimMode", v);
    }
    /// `pitex.pref.editor.spellCheck` — underline misspelled prose, default on.
    pub fn spell_check(&self) -> bool {
        self.prefs.bool("pitex.pref.editor.spellCheck").unwrap_or(true)
    }
    pub fn set_spell_check(&mut self, v: bool) {
        self.prefs.set("pitex.pref.editor.spellCheck", v);
    }
    /// `pitex.pref.editor.spellCheckLanguage` — a dictionary tag, or ""
    /// (the default) to follow the system language.
    pub fn spell_check_language(&self) -> String {
        self.prefs.string("pitex.pref.editor.spellCheckLanguage").unwrap_or_default()
    }
    pub fn set_spell_check_language(&mut self, v: &str) {
        self.prefs.set("pitex.pref.editor.spellCheckLanguage", v);
    }
    pub fn minimap(&self) -> bool {
        self.prefs.bool("pitex.pref.editor.minimap").unwrap_or(true)
    }
    pub fn set_minimap(&mut self, v: bool) {
        self.prefs.set("pitex.pref.editor.minimap", v);
    }
    /// `pitex.pref.editor.snippets` — user snippet library text; default
    /// library is returned when unset, and only a changed library is stored.
    pub fn snippets(&self) -> String {
        self.prefs
            .string(editor_feature::snippets::PREFERENCE_KEY)
            .unwrap_or_else(|| editor_feature::snippets::DEFAULT_SNIPPETS.to_string())
    }
    pub fn set_snippets(&mut self, v: &str) {
        if v == editor_feature::snippets::DEFAULT_SNIPPETS {
            self.prefs.remove(editor_feature::snippets::PREFERENCE_KEY);
        } else {
            self.prefs.set(editor_feature::snippets::PREFERENCE_KEY, v);
        }
    }

    /// `pitex.pref.editor.languageToolEnabled` — optional LanguageTool grammar
    /// check, default off.
    pub fn language_tool_enabled(&self) -> bool {
        self.prefs
            .bool(build_core::language_tool::ENABLED_KEY)
            .unwrap_or(false)
    }
    pub fn set_language_tool_enabled(&mut self, v: bool) {
        self.prefs.set(build_core::language_tool::ENABLED_KEY, v);
    }
    /// `pitex.pref.editor.languageToolURL` — LanguageTool server base URL.
    pub fn language_tool_url(&self) -> String {
        self.prefs
            .string(build_core::language_tool::SERVER_URL_KEY)
            .unwrap_or_else(|| build_core::language_tool::DEFAULT_SERVER_URL.to_string())
    }
    pub fn set_language_tool_url(&mut self, v: &str) {
        self.prefs.set(build_core::language_tool::SERVER_URL_KEY, v);
    }
    /// `inverseSyncHighlight`/`forwardSyncHighlight` — persisted separately,
    /// default off; navigation still works with highlights disabled.
    pub fn inverse_sync_highlight(&self) -> bool {
        self.prefs
            .bool("pitex.pref.synctex.inverseHighlight")
            .unwrap_or(false)
    }
    pub fn set_inverse_sync_highlight(&mut self, v: bool) {
        self.prefs.set("pitex.pref.synctex.inverseHighlight", v);
    }
    pub fn forward_sync_highlight(&self) -> bool {
        self.prefs
            .bool("pitex.pref.synctex.forwardHighlight")
            .unwrap_or(false)
    }
    pub fn set_forward_sync_highlight(&mut self, v: bool) {
        self.prefs.set("pitex.pref.synctex.forwardHighlight", v);
    }
    pub fn auto_save(&self) -> bool {
        self.prefs.bool("pitex.pref.editor.autoSave").unwrap_or(false)
    }
    pub fn set_auto_save(&mut self, v: bool) {
        self.prefs.set("pitex.pref.editor.autoSave", v);
    }
    pub fn auto_save_delay(&self) -> i64 {
        self.prefs.int("pitex.pref.editor.autoSaveDelay").unwrap_or(5)
    }
    pub fn set_auto_save_delay(&mut self, v: i64) {
        self.prefs.set("pitex.pref.editor.autoSaveDelay", v);
    }
    pub fn chat_history_limit(&self) -> i64 {
        self.prefs.int("ai.chatHistoryLimit").unwrap_or(50)
    }
    pub fn set_chat_history_limit(&mut self, v: i64) {
        self.prefs.set("ai.chatHistoryLimit", v);
    }
    pub fn ai_default_model(&self) -> String {
        self.prefs.string("ai.defaultModel").unwrap_or_default()
    }
    pub fn set_ai_default_model(&mut self, v: &str) {
        self.prefs.set("ai.defaultModel", v);
    }
    pub fn ai_attach_default(&self) -> bool {
        self.prefs.bool("ai.attachDefault").unwrap_or(true)
    }
    pub fn set_ai_attach_default(&mut self, v: bool) {
        self.prefs.set("ai.attachDefault", v);
    }
    /// `ai.autocompletion` — Copilot-style ghost text while typing LaTeX.
    /// Same key and default-OFF as the Mac `SettingsStore`: the feature
    /// spawns a pi subprocess, so it is opt-in, and silently no-ops until
    /// a `.tex` document is open and pi resolves.
    pub fn ai_autocompletion(&self) -> bool {
        self.prefs.bool("ai.autocompletion").unwrap_or(false)
    }
    pub fn set_ai_autocompletion(&mut self, v: bool) {
        self.prefs.set("ai.autocompletion", v);
    }
    /// `ai.autocompletionModel` — the pi `--model` pattern for inline
    /// completion; empty uses pi's default model.
    pub fn ai_autocompletion_model(&self) -> String {
        self.prefs.string("ai.autocompletionModel").unwrap_or_default().trim().to_string()
    }
    pub fn set_ai_autocompletion_model(&mut self, v: &str) {
        self.prefs.set("ai.autocompletionModel", v);
    }
    /// `ai.fontSize` — conversation text size, clamped to 10…24, default 13.
    pub fn ai_font_size(&self) -> f64 {
        self.prefs.double("ai.fontSize").unwrap_or(13.0).clamp(10.0, 24.0)
    }
    pub fn set_ai_font_size(&mut self, v: f64) {
        self.prefs.set("ai.fontSize", v);
    }
    pub fn agent_provider(&self) -> String {
        normalize_agent_provider(self.prefs.string("ai.agentProvider").as_deref()).into()
    }
    pub fn set_agent_provider(&mut self, v: &str) {
        self.prefs.set("ai.agentProvider", normalize_agent_provider(Some(v)));
    }
    pub fn disabled_backend_ids(&self) -> Option<Vec<String>> {
        if !self.prefs.contains("ai.disabledBackends") {
            return None;
        }
        Some(self.prefs.string_array("ai.disabledBackends").unwrap_or_default())
    }
    pub fn set_disabled_backend_ids(&mut self, ids: &[String]) {
        let values: Vec<serde_json::Value> = ids
            .iter()
            .cloned()
            .map(serde_json::Value::String)
            .collect();
        self.prefs
            .set("ai.disabledBackends", serde_json::Value::Array(values));
    }
    pub fn default_build_command(&self) -> String {
        self.prefs
            .string("project.defaultBuildCommand")
            .unwrap_or_else(|| "xelatex -interaction=nonstopmode -synctex=1 {file}".into())
    }
    pub fn set_default_build_command(&mut self, v: &str) {
        self.prefs.set("project.defaultBuildCommand", v);
    }
    pub fn default_custom_command(&self) -> String {
        self.prefs.string("project.defaultCustomCommand").unwrap_or_default()
    }
    pub fn set_default_custom_command(&mut self, v: &str) {
        self.prefs.set("project.defaultCustomCommand", v);
    }
    /// `pitex.pref.markdown.livePreview` — render on every edit, default on.
    /// Off renders on activation and after save instead.
    pub fn markdown_live_preview(&self) -> bool {
        self.prefs.bool("pitex.pref.markdown.livePreview").unwrap_or(true)
    }
    pub fn set_markdown_live_preview(&mut self, v: bool) {
        self.prefs.set("pitex.pref.markdown.livePreview", v);
    }
    /// `pitex.pref.markdown.syncScroll` — editor↔preview scroll sync,
    /// default on.
    pub fn markdown_sync_scroll(&self) -> bool {
        self.prefs.bool("pitex.pref.markdown.syncScroll").unwrap_or(true)
    }
    pub fn set_markdown_sync_scroll(&mut self, v: bool) {
        self.prefs.set("pitex.pref.markdown.syncScroll", v);
    }
    /// `pitex.pref.markdown.theme` — "system" | "light" | "dark"; missing
    /// or unknown values resolve to "system".
    pub fn markdown_theme(&self) -> &'static str {
        match self.prefs.string("pitex.pref.markdown.theme").as_deref() {
            Some("light") => "light",
            Some("dark") => "dark",
            _ => "system",
        }
    }
    pub fn set_markdown_theme(&mut self, v: &str) {
        self.prefs.set("pitex.pref.markdown.theme", v);
    }
    /// `pitex.pref.markdown.fontSize` — preview root size, 10…28, default 16.
    pub fn markdown_font_size(&self) -> f64 {
        self.prefs
            .double("pitex.pref.markdown.fontSize")
            .unwrap_or(16.0)
            .clamp(10.0, 28.0)
    }
    pub fn set_markdown_font_size(&mut self, v: f64) {
        self.prefs.set("pitex.pref.markdown.fontSize", v);
    }

    /// `pitex.pref.equationPreview.enabled` — equation hover/caret preview,
    /// default on (same keys/defaults as the macOS SettingsStore).
    pub fn equation_preview_enabled(&self) -> bool {
        self.prefs.bool("pitex.pref.equationPreview.enabled").unwrap_or(true)
    }
    pub fn set_equation_preview_enabled(&mut self, v: bool) {
        self.prefs.set("pitex.pref.equationPreview.enabled", v);
    }
    /// `pitex.pref.equationPreview.whileTyping` — update while typing,
    /// default on.
    pub fn equation_preview_while_typing(&self) -> bool {
        self.prefs.bool("pitex.pref.equationPreview.whileTyping").unwrap_or(true)
    }
    pub fn set_equation_preview_while_typing(&mut self, v: bool) {
        self.prefs.set("pitex.pref.equationPreview.whileTyping", v);
    }
    /// `pitex.pref.equationPreview.placement` — "above" | "below"; missing
    /// or unknown values resolve to "above" so picker tags never desync.
    pub fn equation_preview_placement(&self) -> &'static str {
        match self.prefs.string("pitex.pref.equationPreview.placement").as_deref() {
            Some("below") => "below",
            _ => "above",
        }
    }
    pub fn set_equation_preview_placement(&mut self, v: &str) {
        self.prefs.set("pitex.pref.equationPreview.placement", v);
    }
    /// `pitex.pref.equationPreview.renderer` — "fast" | "fastWithTeXFallback";
    /// missing or unknown values resolve to "fast".
    pub fn equation_preview_renderer(&self) -> &'static str {
        match self.prefs.string("pitex.pref.equationPreview.renderer").as_deref() {
            Some("fastWithTeXFallback") => "fastWithTeXFallback",
            _ => "fast",
        }
    }
    pub fn set_equation_preview_renderer(&mut self, v: &str) {
        self.prefs.set("pitex.pref.equationPreview.renderer", v);
    }
    /// `pitex.pref.equationPreview.delay` — debounce ms; only the persisted
    /// presets 0/80/150 survive, anything else (absurd, negative, non-preset)
    /// falls back to the 80 default — mirrors the engine's ALLOWED_DELAYS.
    pub fn equation_preview_delay_milliseconds(&self) -> i64 {
        match self.prefs.int("pitex.pref.equationPreview.delay") {
            Some(v @ (0 | 80 | 150)) => v,
            _ => 80,
        }
    }
    pub fn set_equation_preview_delay_milliseconds(&mut self, v: i64) {
        self.prefs.set("pitex.pref.equationPreview.delay", v);
    }
    /// `pitex.pref.referenceHover.enabled` — previews of `\cite`, `\ref`,
    /// `\input` and `\includegraphics` targets on hover, default on.
    pub fn reference_hover_enabled(&self) -> bool {
        self.prefs.bool("pitex.pref.referenceHover.enabled").unwrap_or(true)
    }
    pub fn set_reference_hover_enabled(&mut self, v: bool) {
        self.prefs.set("pitex.pref.referenceHover.enabled", v);
    }

    pub fn update_settings(&mut self, next: PersistedSettings) {
        let before = std::mem::replace(&mut self.settings, next);
        self.persist_settings(&before);
    }
    /// Re-read the `PersistedSettings` blob after a settings import wrote
    /// new values behind the store's back (flat keys read live already).
    pub fn reload(&mut self) {
        if let Some(v) = self.prefs.get(Self::SETTINGS_KEY) {
            if let Ok(decoded) = serde_json::from_value(v.clone()) {
                self.settings = decoded;
            }
        }
    }
    /// `pitex.pref.keybindings.gtk` — the user's shortcut overrides, action
    /// id → GTK accelerator (`""` = unbound). Non-string values are skipped.
    pub fn keybinding_overrides(&self) -> BTreeMap<String, String> {
        self.prefs
            .dictionary("pitex.pref.keybindings.gtk")
            .map(|map| map.iter().filter_map(|(id, v)| Some((id.clone(), v.as_str()?.to_owned()))).collect())
            .unwrap_or_default()
    }
    pub fn set_keybinding_overrides(&mut self, v: &BTreeMap<String, String>) {
        self.prefs.set("pitex.pref.keybindings.gtk", serde_json::json!(v));
    }
    pub fn prefs(&self) -> &Preferences {
        &self.prefs
    }
    pub fn prefs_mut(&mut self) -> &mut Preferences {
        &mut self.prefs
    }

    /// `pitex.pref.ssh.connections` — the devices "Open via SSH" offers;
    /// the JSON schema matches what the macOS SettingsStore writes.
    pub fn ssh_connections(&self) -> Vec<remote_core::SshConnection> {
        self.prefs
            .get("pitex.pref.ssh.connections")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default()
    }

    pub fn set_ssh_connections(&mut self, connections: &[remote_core::SshConnection]) {
        if let Ok(value) = serde_json::to_value(connections) {
            self.prefs.set("pitex.pref.ssh.connections", value);
        }
    }

    /// `pitex.pref.ssh.lastConnection` — the device "Open via SSH"
    /// preselects (a connection `id`, a UUID string like macOS stores).
    pub fn last_ssh_connection(&self) -> Option<String> {
        self.prefs.string("pitex.pref.ssh.lastConnection")
    }

    pub fn set_last_ssh_connection(&mut self, id: &str) {
        self.prefs.set("pitex.pref.ssh.lastConnection", id);
    }
}

// ─── Appearance ────────────────────────────────────────────────────────────

/// `AppearanceColorRole` — the eleven highlight roles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AppearanceColorRole {
    EditorBackground,
    GutterBackground,
    LineNumbers,
    BodyText,
    Commands,
    Environments,
    Math,
    Braces,
    Comments,
    FoldAccent,
    BracketMatch,
}
impl AppearanceColorRole {
    pub const ALL: [Self; 11] = [
        Self::EditorBackground,
        Self::GutterBackground,
        Self::LineNumbers,
        Self::BodyText,
        Self::Commands,
        Self::Environments,
        Self::Math,
        Self::Braces,
        Self::Comments,
        Self::FoldAccent,
        Self::BracketMatch,
    ];
    pub fn raw_value(self) -> &'static str {
        match self {
            Self::EditorBackground => "editorBackground",
            Self::GutterBackground => "gutterBackground",
            Self::LineNumbers => "lineNumbers",
            Self::BodyText => "bodyText",
            Self::Commands => "commands",
            Self::Environments => "environments",
            Self::Math => "math",
            Self::Braces => "braces",
            Self::Comments => "comments",
            Self::FoldAccent => "foldAccent",
            Self::BracketMatch => "bracketMatch",
        }
    }
    /// Palette default for an unset role — resolved against the effective
    /// appearance so the editor follows light/dark mode (`defaultHex(dark:)`).
    pub fn default_hex(self, dark: bool) -> &'static str {
        if dark {
            AppearanceThemePreset::Dark
        } else {
            AppearanceThemePreset::Light
        }
        .hex_for(&self)
    }
    /// `titleKey` — localization key for the row title.
    pub fn title_key(self) -> &'static str {
        match self {
            Self::EditorBackground => "appearance.color.editor_background",
            Self::GutterBackground => "appearance.color.gutter_background",
            Self::LineNumbers => "appearance.color.line_numbers",
            Self::BodyText => "appearance.color.body_text",
            Self::Commands => "appearance.color.commands",
            Self::Environments => "appearance.color.environments",
            Self::Math => "appearance.color.math",
            Self::Braces => "appearance.color.braces",
            Self::Comments => "appearance.color.comments",
            Self::FoldAccent => "appearance.color.fold_accent",
            Self::BracketMatch => "appearance.color.bracket_match",
        }
    }
    /// `detailKey` — localization key for the row's secondary text.
    pub fn detail_key(self) -> &'static str {
        match self {
            Self::EditorBackground => "appearance.color.editor_background_d",
            Self::GutterBackground => "appearance.color.gutter_background_d",
            Self::LineNumbers => "appearance.color.line_numbers_d",
            Self::BodyText => "appearance.color.body_text_d",
            Self::Commands => "appearance.color.commands_d",
            Self::Environments => "appearance.color.environments_d",
            Self::Math => "appearance.color.math_d",
            Self::Braces => "appearance.color.braces_d",
            Self::Comments => "appearance.color.comments_d",
            Self::FoldAccent => "appearance.color.fold_accent_d",
            Self::BracketMatch => "appearance.color.bracket_match_d",
        }
    }
}

/// `AppearanceThemePreset` — twelve palettes in the Swift role order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AppearanceThemePreset {
    Light,
    Dark,
    Monokai,
    Dracula,
    Nord,
    OneDark,
    SolarizedDark,
    SolarizedLight,
    Gruvbox,
    CatppuccinLatte,
    CatppuccinFrappe,
    CatppuccinMacchiato,
    CatppuccinMocha,
}
impl AppearanceThemePreset {
    pub const ALL: [Self; 13] = [
        Self::Light,
        Self::Dark,
        Self::Monokai,
        Self::Dracula,
        Self::Nord,
        Self::OneDark,
        Self::SolarizedDark,
        Self::SolarizedLight,
        Self::Gruvbox,
        Self::CatppuccinLatte,
        Self::CatppuccinFrappe,
        Self::CatppuccinMacchiato,
        Self::CatppuccinMocha,
    ];
    pub fn title(self) -> &'static str {
        match self {
            Self::Light => "Light",
            Self::Dark => "Dark",
            Self::Monokai => "Monokai",
            Self::Dracula => "Dracula",
            Self::Nord => "Nord",
            Self::OneDark => "One Dark",
            Self::SolarizedDark => "Solarized Dark",
            Self::SolarizedLight => "Solarized Light",
            Self::Gruvbox => "Gruvbox",
            Self::CatppuccinLatte => "Catppuccin Latte",
            Self::CatppuccinFrappe => "Catppuccin Frappé",
            Self::CatppuccinMacchiato => "Catppuccin Macchiato",
            Self::CatppuccinMocha => "Catppuccin Mocha",
        }
    }
    pub fn is_dark(self) -> bool {
        !matches!(self, Self::Light | Self::SolarizedLight | Self::CatppuccinLatte)
    }
    fn palette(self) -> [&'static str; 11] {
        match self {
            Self::Light => [
                "#FFFFFF", "#F6F8FA", "#BABBBD", "#24292E", "#D73A49", "#6F42C1",
                "#005CC5", "#24292E", "#6A737D", "#0366D6", "#0366D622",
            ],
            Self::Dark => [
                "#2C2C33", "#3C3D42", "#9E9E9E", "#E0E0DA", "#77C3F3", "#9FD790",
                "#D0A5E3", "#9E9D92", "#929D92", "#FF902F", "#6DB6E566",
            ],
            Self::Monokai => [
                "#272822", "#2E2F28", "#90908A", "#F8F8F2", "#F92672", "#A6E22E",
                "#AE81FF", "#F8F8F2", "#75715E", "#66D9EF", "#66D9EF33",
            ],
            Self::Dracula => [
                "#282A36", "#21222C", "#6272A4", "#F8F8F2", "#FF79C6", "#8BE9FD",
                "#BD93F9", "#F8F8F2", "#6272A4", "#BD93F9", "#BD93F933",
            ],
            Self::Nord => [
                "#2E3440", "#3B4252", "#4C566A", "#D8DEE9", "#81A1C1", "#8FBCBB",
                "#B48EAD", "#ECEFF4", "#616E88", "#88C0D0", "#88C0D033",
            ],
            Self::OneDark => [
                "#282C34", "#2C313A", "#4B5263", "#ABB2BF", "#C678DD", "#E5C07B",
                "#D19A66", "#ABB2BF", "#5C6370", "#61AFEF", "#61AFEF33",
            ],
            Self::SolarizedDark => [
                "#002B36", "#073642", "#586E75", "#839496", "#268BD2", "#2AA198",
                "#D33682", "#93A1A1", "#586E75", "#B58900", "#268BD233",
            ],
            Self::SolarizedLight => [
                "#FDF6E3", "#EEE8D5", "#93A1A1", "#657B83", "#268BD2", "#2AA198",
                "#D33682", "#586E75", "#93A1A1", "#B58900", "#268BD226",
            ],
            Self::Gruvbox => [
                "#282828", "#3C3836", "#7C6F64", "#EBDBB2", "#FB4934", "#8EC07C",
                "#D3869B", "#EBDBB2", "#928374", "#FE8019", "#83A59833",
            ],
            Self::CatppuccinLatte => [
                "#EFF1F5", "#E6E9EF", "#8C8FA1", "#4C4F69", "#1E66F5", "#40A02B",
                "#8839EF", "#DF8E1D", "#7C7F93", "#FE640B", "#1E66F533",
            ],
            Self::CatppuccinFrappe => [
                "#303446", "#292C3C", "#737994", "#C6D0F5", "#8CAAEE", "#A6D189",
                "#CA9EE6", "#E5C890", "#949CBB", "#EF9F76", "#8CAAEE33",
            ],
            Self::CatppuccinMacchiato => [
                "#24273A", "#1E2030", "#6E738D", "#CAD3F5", "#8AADF4", "#A6DA95",
                "#C6A0F6", "#EED49F", "#939AB7", "#F5A97F", "#8AADF433",
            ],
            Self::CatppuccinMocha => [
                "#1E1E2E", "#181825", "#6C7086", "#CDD6F4", "#89B4FA", "#A6E3A1",
                "#CBA6F7", "#F9E2AF", "#9399B2", "#FAB387", "#89B4FA33",
            ],
        }
    }
    pub fn hex_for(&self, role: &AppearanceColorRole) -> &'static str {
        let palette = self.palette();
        palette[AppearanceColorRole::ALL.iter().position(|r| r == role).unwrap()]
    }
}

/// Parse `#RRGGBB` / `#RRGGBBAA` into (r,g,b,a) 0–1 floats.
pub fn parse_hex_color(hex: &str) -> Option<(f64, f64, f64, f64)> {
    let h = hex.trim().trim_start_matches('#');
    if h.len() != 6 && h.len() != 8 {
        return None;
    }
    let mut value = u64::from_str_radix(h, 16).ok()?;
    let mut alpha = 255u64;
    if h.len() == 8 {
        alpha = value & 0xFF;
        value >>= 8;
    }
    Some((
        ((value >> 16) & 0xFF) as f64 / 255.0,
        ((value >> 8) & 0xFF) as f64 / 255.0,
        (value & 0xFF) as f64 / 255.0,
        alpha as f64 / 255.0,
    ))
}

/// `NSColor.hexString` — "#RRGGBB", or "#RRGGBBAA" when alpha < 255.
pub fn rgba_to_hex_string(r: f64, g: f64, b: f64, a: f64) -> String {
    let clamp = |v: f64| (v.clamp(0.0, 1.0) * 255.0).round() as u32;
    let (r, g, b, a) = (clamp(r), clamp(g), clamp(b), clamp(a));
    if a < 255 {
        format!("#{r:02X}{g:02X}{b:02X}{a:02X}")
    } else {
        format!("#{r:02X}{g:02X}{b:02X}")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Theme {
    System,
    Light,
    Dark,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppLanguage {
    System,
    En,
    Ko,
    Ja,
    Vi,
    Ru,
    ZhHans,
    Es,
}
impl AppLanguage {
    pub fn raw_value(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::En => "en",
            Self::Ko => "ko",
            Self::Ja => "ja",
            Self::Vi => "vi",
            Self::Ru => "ru",
            Self::ZhHans => "zh-Hans",
            Self::Es => "es",
        }
    }
    pub fn from_raw(v: &str) -> Self {
        match v {
            "en" => Self::En,
            "ko" => Self::Ko,
            "ja" => Self::Ja,
            "vi" => Self::Vi,
            "ru" => Self::Ru,
            "zh-Hans" => Self::ZhHans,
            "es" => Self::Es,
            _ => Self::System,
        }
    }
}

/// Port of `AppearanceSettings` — same keys and behavior.
pub struct AppearanceSettings {
    pub theme: Theme,
    pub language: AppLanguage,
    pub launched_language: AppLanguage,
    pub font_family: String,
    pub font_size: f64,
    pub terminal_font_family: String,
    pub terminal_font_size: f64,
    pub color_revision: u64,
    /// Last effective dark state observed for `Theme::System`, refreshed by
    /// `apply_theme` from `adw::StyleManager`. A `Cell` so the GTK-free
    /// model stays `&self`-readable while the shell updates it in place.
    pub resolved_dark: std::cell::Cell<bool>,
}
impl AppearanceSettings {
    pub fn new(prefs: &Preferences) -> Self {
        let language = AppLanguage::from_raw(
            &prefs.string("appearance.language").unwrap_or_else(|| "system".into()),
        );
        let theme = match prefs.string("appearance.theme").as_deref() {
            Some("light") => Theme::Light,
            Some("dark") => Theme::Dark,
            _ => Theme::System,
        };
        Self {
            theme,
            language,
            launched_language: language,
            font_family: prefs.string("appearance.fontFamily").unwrap_or_default(),
            font_size: prefs.double("appearance.fontSize").unwrap_or(13.0),
            terminal_font_family: prefs
                .string("appearance.terminalFontFamily")
                .unwrap_or_default(),
            terminal_font_size: prefs
                .double("appearance.terminalFontSize")
                .unwrap_or(13.0),
            color_revision: 0,
            resolved_dark: std::cell::Cell::new(true),
        }
    }
    /// `effectiveDark` — `Light`/`Dark` pin the answer; `System` resolves to
    /// the last value `apply_theme` read from the style manager.
    pub fn effective_dark(&self) -> bool {
        match self.theme {
            Theme::Light => false,
            Theme::Dark => true,
            Theme::System => self.resolved_dark.get(),
        }
    }
    pub fn language_restart_pending(&self) -> bool {
        self.language != self.launched_language
    }
    pub fn stored_hex(&self, prefs: &Preferences, role: AppearanceColorRole) -> String {
        prefs
            .string(&format!("appearance.color.{}", role.raw_value()))
            .unwrap_or_else(|| role.default_hex(self.effective_dark()).to_string())
    }
    pub fn color(&self, prefs: &Preferences, role: AppearanceColorRole) -> (f64, f64, f64, f64) {
        prefs
            .string(&format!("appearance.color.{}", role.raw_value()))
            .and_then(|h| parse_hex_color(&h))
            .or_else(|| parse_hex_color(role.default_hex(self.effective_dark())))
            .unwrap_or((0.0, 0.0, 0.0, 1.0))
    }
    pub fn matching_preset(&self, prefs: &Preferences) -> Option<AppearanceThemePreset> {
        AppearanceThemePreset::ALL.iter().copied().find(|preset| {
            AppearanceColorRole::ALL.iter().all(|role| {
                self.stored_hex(prefs, *role).eq_ignore_ascii_case(preset.hex_for(role))
            })
        })
    }
    pub fn apply_preset(&mut self, prefs: &mut Preferences, preset: AppearanceThemePreset) {
        for role in AppearanceColorRole::ALL {
            prefs.set(
                &format!("appearance.color.{}", role.raw_value()),
                preset.hex_for(&role),
            );
        }
        self.theme = if preset.is_dark() { Theme::Dark } else { Theme::Light };
        prefs.set("appearance.theme", if preset.is_dark() { "dark" } else { "light" });
        self.color_revision += 1;
    }
    pub fn set_color(&mut self, prefs: &mut Preferences, role: AppearanceColorRole, hex: &str) {
        prefs.set(&format!("appearance.color.{}", role.raw_value()), hex);
        self.color_revision += 1;
    }
    pub fn set_theme(&mut self, prefs: &mut Preferences, theme: Theme) {
        self.theme = theme;
        prefs.set(
            "appearance.theme",
            match theme {
                Theme::System => "system",
                Theme::Light => "light",
                Theme::Dark => "dark",
            },
        );
    }
    pub fn set_language(&mut self, prefs: &mut Preferences, language: AppLanguage) {
        self.language = language;
        prefs.set("appearance.language", language.raw_value());
    }
    pub fn set_font(&mut self, prefs: &mut Preferences, family: &str, size: f64) {
        self.font_family = family.to_string();
        self.font_size = size;
        prefs.set("appearance.fontFamily", family);
        prefs.set("appearance.fontSize", size);
    }
    pub fn set_terminal_font(&mut self, prefs: &mut Preferences, family: &str, size: f64) {
        self.terminal_font_family = family.to_string();
        self.terminal_font_size = size;
        prefs.set("appearance.terminalFontFamily", family);
        prefs.set("appearance.terminalFontSize", size);
    }
    /// Re-read after a settings import — mirrors `AppearanceSettings.reload`
    /// on macOS: `launched_language` stays so the restart hint still works.
    pub fn reload(&mut self, prefs: &Preferences) {
        self.language = AppLanguage::from_raw(
            &prefs.string("appearance.language").unwrap_or_else(|| "system".into()),
        );
        self.theme = match prefs.string("appearance.theme").as_deref() {
            Some("light") => Theme::Light,
            Some("dark") => Theme::Dark,
            _ => Theme::System,
        };
        self.font_family = prefs.string("appearance.fontFamily").unwrap_or_default();
        self.font_size = prefs.double("appearance.fontSize").unwrap_or(13.0);
        self.terminal_font_family = prefs
            .string("appearance.terminalFontFamily")
            .unwrap_or_default();
        self.terminal_font_size = prefs
            .double("appearance.terminalFontSize")
            .unwrap_or(13.0);
        self.color_revision += 1;
    }
    /// Font description for Pango; empty family = system monospace.
    pub fn font_description(&self) -> String {
        if self.font_family.is_empty() {
            format!("Monospace {}", self.font_size.max(1.0) as i64)
        } else {
            format!("{} {}", self.font_family, self.font_size.max(1.0) as i64)
        }
    }
    /// Terminal font description; empty family = system monospace (the
    /// "follow editor" fallback lives in `AppState::terminal_font_desc`).
    pub fn terminal_font_description(&self) -> String {
        if self.terminal_font_family.is_empty() {
            format!("Monospace {}", self.terminal_font_size.max(1.0) as i64)
        } else {
            format!(
                "{} {}",
                self.terminal_font_family,
                self.terminal_font_size.max(1.0) as i64
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use settings_feature::{BuildPreferences, ShellExecutionPreference};

    fn temp_preferences_path(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("pitex-prefs-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("preferences.json")
    }

    fn stored(path: &std::path::Path) -> BTreeMap<String, serde_json::Value> {
        serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
    }

    /// Two windows loaded the same file; the second one's write keeps the
    /// first one's change instead of writing back its stale copy.
    #[test]
    fn a_second_window_keeps_the_first_windows_change() {
        let path = temp_preferences_path("windows");
        let mut first = Preferences { values: BTreeMap::new(), path: path.clone(), ..Default::default() };
        let mut second = Preferences { values: BTreeMap::new(), path: path.clone(), ..Default::default() };
        first.set("pitex.pref.editor.spellCheck", false);
        second.set("ai.defaultModel", "model-b");
        second.remove("pitex.pref.missing");
        let disk = stored(&path);
        assert_eq!(disk["pitex.pref.editor.spellCheck"], serde_json::json!(false));
        assert_eq!(disk["ai.defaultModel"], serde_json::json!("model-b"));
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    /// Windows writing at once lose nothing.
    #[test]
    fn concurrent_writers_keep_every_key() {
        let path = temp_preferences_path("concurrent");
        let writers: Vec<_> = (0..4)
            .map(|writer| {
                let path = path.clone();
                std::thread::spawn(move || {
                    let mut prefs = Preferences { values: BTreeMap::new(), path, ..Default::default() };
                    for i in 0..25 {
                        prefs.set(&format!("pitex.pref.test.{writer}.{i}"), i);
                    }
                })
            })
            .collect();
        for writer in writers {
            writer.join().unwrap();
        }
        assert_eq!(stored(&path).len(), 100);
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    /// The settings struct and the SSH host list are single keys: two windows
    /// changing different fields or adding different hosts keep both.
    #[test]
    fn windows_changing_one_key_keep_each_others_fields_and_list_items() {
        let path = temp_preferences_path("fields");
        let store = |path: &PathBuf| SettingsStore::new(Preferences::load(path.clone()).0);
        let (mut first, mut second) = (store(&path), store(&path));
        let mut next = first.settings.clone();
        next.editor.tab_width = 8;
        first.update_settings(next);
        let mut next = second.settings.clone();
        next.editor.font_size = 20;
        second.update_settings(next);
        assert_eq!((second.settings.editor.tab_width, second.settings.editor.font_size), (8, 20));
        let reread = store(&path);
        assert_eq!((reread.settings.editor.tab_width, reread.settings.editor.font_size), (8, 20));

        let host = |name: &str| remote_core::SshConnection::new(name, name, None, None, None);
        let (mut first, mut second) = (store(&path), store(&path));
        let mut hosts = first.ssh_connections();
        hosts.push(host("alpha"));
        first.set_ssh_connections(&hosts);
        let mut hosts = second.ssh_connections();
        hosts.push(host("beta"));
        second.set_ssh_connections(&hosts);
        let names: Vec<String> = store(&path).ssh_connections().into_iter().map(|c| c.name).collect();
        assert_eq!(names, ["alpha", "beta"]);
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn merging_a_change_keeps_order_when_nobody_else_wrote() {
        let before = serde_json::json!(["a", "b", "c"]);
        let after = serde_json::json!(["c", "a", "b"]);
        assert_eq!(merge_change(before.clone(), Some(&before), after.clone()), after);
        let stored = serde_json::json!(["a", "b", "c", "d"]);
        assert_eq!(merge_change(stored, Some(&before), serde_json::json!(["a", "c"])), serde_json::json!(["a", "c", "d"]));
    }

    /// A file that does not parse is kept aside, not replaced by one key.
    #[test]
    fn an_unreadable_file_is_kept_aside() {
        let path = temp_preferences_path("unreadable");
        std::fs::write(&path, b"{\"pitex.pref.editor.spellCheck\": fal").unwrap();
        let mut prefs = Preferences { values: BTreeMap::new(), path: path.clone(), ..Default::default() };
        prefs.set("ai.defaultModel", "model-b");
        let kept_files = || {
            let mut kept: Vec<Vec<u8>> = std::fs::read_dir(path.parent().unwrap())
                .unwrap()
                .flatten()
                .filter(|entry| entry.file_name().to_string_lossy().ends_with(".bad"))
                .map(|entry| std::fs::read(entry.path()).unwrap())
                .collect();
            kept.sort();
            kept
        };
        assert_eq!(kept_files(), [b"{\"pitex.pref.editor.spellCheck\": fal".to_vec()]);
        assert_eq!(stored(&path)["ai.defaultModel"], serde_json::json!("model-b"));

        // A second unreadable file never replaces the first kept copy.
        std::thread::sleep(std::time::Duration::from_millis(2));
        std::fs::write(&path, b"not json").unwrap();
        let (loaded, kept) = Preferences::load(path.clone());
        assert!(loaded.values.is_empty());
        assert_eq!(std::fs::read(kept.unwrap()).unwrap(), b"not json");
        assert_eq!(kept_files().len(), 2);
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn a_settings_blob_this_version_cannot_read_is_replaced_by_the_next_change() {
        let path = temp_preferences_path("undecodable");
        // The macOS app's field names: a backup imported from it does not decode here.
        std::fs::write(&path, br#"{"dev.pitex.settings": {"editor": {"fontSize": 14, "tabWidth": 2}}}"#).unwrap();
        let mut store = SettingsStore::new(Preferences::load(path.clone()).0);
        let mut next = store.settings.clone();
        next.editor.tab_width = 8;
        store.update_settings(next);
        let reread = SettingsStore::new(Preferences::load(path.clone()).0);
        assert_eq!(reread.settings.editor.tab_width, 8);
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    /// R6-37: importing a macOS camelCase settings backup decodes, reloads in
    /// the current session, and survives relaunch; invalid blobs are rejected
    /// without clobbering existing settings.
    #[test]
    fn import_backup_decodes_macos_camel_case_and_rejects_invalid_settings_blob() {
        let path = temp_preferences_path("macos-import");
        let mut store = SettingsStore::new(Preferences::load(path.clone()).0);

        let macos_backup = br#"{
            "format": "pitex-settings",
            "version": 1,
            "preferences": {
                "dev.pitex.settings": {
                    "editor": {
                        "fontSize": 16,
                        "tabWidth": 2,
                        "wrapsLines": false,
                        "completesDelimiters": false,
                        "insertsSpaces": false
                    },
                    "build": {
                        "engine": "luaLaTeX",
                        "stopsAfterFirstError": true,
                        "shellExecution": { "disabled": {} },
                        "customShellAcknowledged": false
                    },
                    "pdf": {
                        "autoReloadAfterBuild": false,
                        "highlightsSyncLocation": false,
                        "pageLayout": "twoUp"
                    },
                    "diagnosticsConsent": {
                        "evidenceLogging": "granted",
                        "debugLogging": "notGranted"
                    },
                    "project": {
                        "restoresLastProject": true,
                        "autosavesDocuments": false,
                        "rootFileBehavior": "discoverFromDocument"
                    }
                },
                "pitex.pref.editor.spellCheck": false
            }
        }"#;
        let imported = store.prefs_mut().import_backup(macos_backup).expect("macOS backup imports");
        assert_eq!(imported, 2);
        store.reload();
        assert_eq!(store.settings.editor.font_size, 16);
        assert_eq!(store.settings.editor.tab_width, 2);
        assert!(!store.settings.editor.wraps_lines);
        assert!(!store.settings.editor.inserts_spaces);
        assert!(store.settings.build.stops_after_first_error);
        assert_eq!(store.settings.pdf.page_layout, settings_feature::PDFPageLayout::TwoUp);

        // Relaunch reads back the exact imported settings, not factory defaults.
        let relaunched = SettingsStore::new(Preferences::load(path.clone()).0);
        assert_eq!(relaunched.settings, store.settings);

        // R8M-33: a shell this machine does not have is not imported; one it has is.
        let shell = store.prefs().string("customShellExecutable");
        let missing = br#"{"preferences": {"customShellExecutable": "/nonexistent/pitex/zsh"}}"#;
        assert_eq!(store.prefs_mut().import_backup(missing).unwrap(), 0);
        assert_eq!(store.prefs().string("customShellExecutable"), shell);
        let here = std::env::current_exe().unwrap();
        let present = serde_json::json!({"preferences": {"customShellExecutable": here}}).to_string();
        assert_eq!(store.prefs_mut().import_backup(present.as_bytes()).unwrap(), 1);
        assert_eq!(store.prefs().string("customShellExecutable").as_deref(), here.to_str());
        // An empty value (the default shell) still clears a custom one.
        let default = br#"{"preferences": {"customShellExecutable": ""}}"#;
        assert_eq!(store.prefs_mut().import_backup(default).unwrap(), 1);

        // An invalid `dev.pitex.settings` blob is rejected and preserves prior settings.
        let invalid_backup = br#"{"preferences": {"dev.pitex.settings": {"editor": {"fontSize": 14}}}}"#;
        let err = store.prefs_mut().import_backup(invalid_backup).unwrap_err();
        assert!(err.contains("dev.pitex.settings"), "error should name key: {err}");
        let still_good = SettingsStore::new(Preferences::load(path.clone()).0);
        assert_eq!(still_good.settings, store.settings);

        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_change_that_could_not_be_saved_is_written_with_the_next_one() {
        use std::os::unix::fs::PermissionsExt;
        let path = temp_preferences_path("unsaved");
        let dir = path.parent().unwrap();
        let mut prefs = Preferences::load(path.clone()).0;
        prefs.set("ai.defaultModel", "model-a");
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o555)).unwrap();
        let root = std::fs::write(dir.join("probe"), b"").is_ok();
        prefs.set("pitex.pref.editor.spellCheck", false);
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        prefs.set("appearance.theme", "dark");
        if !root {
            assert_eq!(stored(&path)["pitex.pref.editor.spellCheck"], serde_json::json!(false));
        }
        assert_eq!(stored(&path).len(), 3);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// `NSColor.hexString` — opaque colors serialize as #RRGGBB, translucent
    /// ones carry the alpha suffix like the reference editor stores them.
    #[test]
    fn rgba_to_hex_string_matches_swift_format() {
        assert_eq!(rgba_to_hex_string(0.4, 0.85, 0.94, 1.0), "#66D9F0");
        assert_eq!(rgba_to_hex_string(0.4, 0.85, 0.94, 0.2), "#66D9F033");
        assert_eq!(rgba_to_hex_string(0.0, 0.0, 0.0, 1.0), "#000000");
        assert_eq!(rgba_to_hex_string(1.0, 1.0, 1.0, 1.0), "#FFFFFF");
    }

    /// Round-trip through `parse_hex_color` for both storage formats.
    #[test]
    fn hex_color_round_trip() {
        for hex in ["#66D9F0", "#66D9F033", "#1E1E2E", "#FFFFFF"] {
            let (r, g, b, a) = parse_hex_color(hex).expect("parses");
            assert_eq!(rgba_to_hex_string(r, g, b, a), hex);
        }
        assert!(parse_hex_color("#FFF").is_none());
        assert!(parse_hex_color("not-a-color").is_none());
    }

    /// Every role exposes both localization keys, matching `titleKey`/`detailKey`.
    #[test]
    fn color_role_localization_keys() {
        let titles: std::collections::HashSet<_> = AppearanceColorRole::ALL
            .iter()
            .map(|r| r.title_key())
            .collect();
        let details: std::collections::HashSet<_> = AppearanceColorRole::ALL
            .iter()
            .map(|r| r.detail_key())
            .collect();
        assert_eq!(titles.len(), AppearanceColorRole::ALL.len());
        assert_eq!(details.len(), AppearanceColorRole::ALL.len());
        assert!(titles.contains("appearance.color.editor_background"));
        assert!(details.contains("appearance.color.bracket_match_d"));
    }

    /// Unset role colors default to the effective mode's palette — light
    /// mode gets Light, dark gets Dark, System resolves `resolved_dark`.
    /// An explicit stored value always wins.
    #[test]
    fn default_palette_follows_effective_mode() {
        let prefs = Preferences::load(temp_preferences_path("palette-defaults")).0;
        let mut a = AppearanceSettings::new(&prefs);
        assert_eq!(a.theme, Theme::System);
        // System starts resolved-dark until apply_theme observes the OS.
        assert_eq!(
            a.stored_hex(&prefs, AppearanceColorRole::EditorBackground),
            "#2C2C33"
        );
        a.resolved_dark.set(false);
        assert_eq!(
            a.stored_hex(&prefs, AppearanceColorRole::EditorBackground),
            "#FFFFFF"
        );
        let mut prefs = prefs;
        a.set_theme(&mut prefs, Theme::Light);
        assert_eq!(
            a.stored_hex(&prefs, AppearanceColorRole::EditorBackground),
            "#FFFFFF"
        );
        a.set_theme(&mut prefs, Theme::Dark);
        assert_eq!(
            a.stored_hex(&prefs, AppearanceColorRole::EditorBackground),
            "#2C2C33"
        );
        // Explicit colors survive any mode.
        a.set_color(&mut prefs, AppearanceColorRole::EditorBackground, "#123456");
        a.set_theme(&mut prefs, Theme::Light);
        assert_eq!(
            a.stored_hex(&prefs, AppearanceColorRole::EditorBackground),
            "#123456"
        );
        let _ = std::fs::remove_file(&prefs.path);
    }

    /// `languageRestartPending` — set_language marks the delta against the
    /// launched language.
    #[test]
    fn language_restart_pending_tracks_launched_language() {
        let mut prefs = Preferences {
            values: BTreeMap::new(),
            path: std::env::temp_dir().join("pitex-test-preferences.json"),
            ..Default::default()
        };
        let mut appearance = AppearanceSettings::new(&prefs);
        assert!(!appearance.language_restart_pending());
        appearance.set_language(&mut prefs, AppLanguage::Ko);
        assert!(appearance.language_restart_pending());
        let launched = appearance.launched_language;
        appearance.set_language(&mut prefs, launched);
        assert!(!appearance.language_restart_pending());
        let _ = std::fs::remove_file(&prefs.path);
    }

    /// `inverseSyncHighlight`/`forwardSyncHighlight` — independent keys,
    /// both defaulting off, persisted through the JSON store.
    #[test]
    fn sync_highlight_preferences_default_off_and_persist() {
        let path = std::env::temp_dir().join(format!(
            "pitex-prefs-sync-{}.json",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        let mut store = SettingsStore::new(Preferences {
            values: BTreeMap::new(),
            path: path.clone(),
            ..Default::default()
        });
        assert!(!store.inverse_sync_highlight());
        assert!(!store.forward_sync_highlight());
        store.set_inverse_sync_highlight(true);
        store.set_forward_sync_highlight(true);
        // A fresh store over the same file sees the persisted values.
        let values: BTreeMap<String, serde_json::Value> =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        let store = SettingsStore::new(Preferences {
            values,
            path: path.clone(),
            ..Default::default()
        });
        assert!(store.inverse_sync_highlight());
        assert!(store.forward_sync_highlight());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn keybinding_overrides_default_empty_skip_non_strings_and_persist() {
        let path = std::env::temp_dir().join(format!("pitex-prefs-keys-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let mut store = SettingsStore::new(Preferences { values: BTreeMap::new(), path: path.clone(), ..Default::default() });
        assert!(store.keybinding_overrides().is_empty());
        let overrides = BTreeMap::from([("build".to_owned(), "<Control><Alt>k".to_owned()), ("save".to_owned(), String::new())]);
        store.set_keybinding_overrides(&overrides);
        let mut values: BTreeMap<String, serde_json::Value> =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        values.get_mut("pitex.pref.keybindings.gtk").unwrap()["open"] = serde_json::json!(3);
        let store = SettingsStore::new(Preferences { values, path: path.clone(), ..Default::default() });
        assert_eq!(store.keybinding_overrides(), overrides);
        let _ = std::fs::remove_file(&path);
    }

    /// Spell check is a flat key outside `PersistedSettings`, so stores
    /// saved before it existed still decode: on, automatic language.
    #[test]
    fn spell_check_preferences_default_on_automatic_and_persist() {
        let path = std::env::temp_dir().join(format!("pitex-prefs-spell-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let mut store = SettingsStore::new(Preferences { values: BTreeMap::new(), path: path.clone(), ..Default::default() });
        assert!(store.spell_check());
        assert_eq!(store.spell_check_language(), "");
        store.set_spell_check(false);
        store.set_spell_check_language("en_GB");
        let values: BTreeMap<String, serde_json::Value> =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(values["pitex.pref.editor.spellCheck"], serde_json::json!(false));
        let store = SettingsStore::new(Preferences { values, path: path.clone(), ..Default::default() });
        assert!(!store.spell_check());
        assert_eq!(store.spell_check_language(), "en_GB");
        let _ = std::fs::remove_file(&path);
    }

    /// `ai.autocompletionModel` — empty (pi's default) until set, trimmed,
    /// persisted through the JSON store.
    #[test]
    fn autocompletion_model_defaults_empty_and_persists() {
        let path = std::env::temp_dir().join(format!(
            "pitex-prefs-completion-model-{}.json",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        let mut store = SettingsStore::new(Preferences {
            values: BTreeMap::new(),
            path: path.clone(),
            ..Default::default()
        });
        assert_eq!(store.ai_autocompletion_model(), "");
        store.set_ai_autocompletion_model("  haiku \n");
        let values: BTreeMap<String, serde_json::Value> =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        let store = SettingsStore::new(Preferences {
            values,
            path: path.clone(),
            ..Default::default()
        });
        assert_eq!(store.ai_autocompletion_model(), "haiku");
        let _ = std::fs::remove_file(&path);
    }

    /// `pitex.pref.markdown.*` — live preview + sync scroll default on,
    /// font size clamps to 10…28, and an unknown theme falls back to
    /// "system".
    #[test]
    fn markdown_preferences_defaults_persist_and_fallback() {
        let path = std::env::temp_dir().join(format!(
            "pitex-prefs-markdown-{}.json",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        let mut store = SettingsStore::new(Preferences {
            values: BTreeMap::new(),
            path: path.clone(),
            ..Default::default()
        });
        assert!(store.markdown_live_preview());
        assert!(store.markdown_sync_scroll());
        assert_eq!(store.markdown_font_size(), 16.0);
        assert_eq!(store.markdown_theme(), "system");
        store.set_markdown_live_preview(false);
        store.set_markdown_sync_scroll(false);
        store.set_markdown_font_size(99.0);
        store.set_markdown_theme("dark");
        // A fresh store over the same file sees the persisted values.
        let values: BTreeMap<String, serde_json::Value> =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        let mut store = SettingsStore::new(Preferences {
            values,
            path: path.clone(),
            ..Default::default()
        });
        assert!(!store.markdown_live_preview());
        assert!(!store.markdown_sync_scroll());
        assert_eq!(store.markdown_font_size(), 28.0);
        assert_eq!(store.markdown_theme(), "dark");
        // An unknown stored theme resolves to "system".
        store.set_markdown_theme("sepia");
        assert_eq!(store.markdown_theme(), "system");
        let _ = std::fs::remove_file(&path);
    }

    /// `pitex.pref.build.live*` — live compile defaults to off, a 700 ms
    /// delay and no cursor following; the delay clamps to 200…10_000 and
    /// all three persist under the same keys macOS writes.
    #[test]
    fn live_compile_preferences_defaults_clamp_and_persist() {
        let path = std::env::temp_dir().join(format!(
            "pitex-prefs-live-{}.json",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        let mut store = SettingsStore::new(Preferences {
            values: BTreeMap::new(),
            path: path.clone(),
            ..Default::default()
        });
        assert!(!store.live_compile_enabled());
        assert_eq!(store.live_compile_delay_milliseconds(), 700);
        assert!(!store.live_compile_follow_cursor());
        // Out-of-range stored values clamp on read.
        store.set_live_compile_delay_milliseconds(50);
        assert_eq!(store.live_compile_delay_milliseconds(), 200);
        store.set_live_compile_delay_milliseconds(99_999);
        assert_eq!(store.live_compile_delay_milliseconds(), 10_000);
        store.set_live_compile_enabled(true);
        store.set_live_compile_follow_cursor(true);
        store.set_live_compile_delay_milliseconds(1_500);
        // A fresh store over the same file sees the persisted values.
        let values: BTreeMap<String, serde_json::Value> =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        let store = SettingsStore::new(Preferences {
            values,
            path: path.clone(),
            ..Default::default()
        });
        assert!(store.live_compile_enabled());
        assert!(store.live_compile_follow_cursor());
        assert_eq!(store.live_compile_delay_milliseconds(), 1_500);
        let _ = std::fs::remove_file(&path);
    }

    /// `selecting_shell_execution` asks for a fresh approval; the approval
    /// itself holds with or without a fallback command.
    #[test]
    fn shell_execution_binding_semantics() {
        let custom = ShellExecutionPreference::Custom {
            command: "make".into(),
        };
        let build = BuildPreferences::safe_defaults()
            .selecting_shell_execution(custom)
            .unwrap();
        assert!(!build.custom_shell_acknowledged);
        assert!(build.acknowledging_custom_shell().unwrap().custom_shell_acknowledged);

        let approved = BuildPreferences::safe_defaults()
            .acknowledging_custom_shell()
            .unwrap();
        assert_eq!(approved.shell_execution, ShellExecutionPreference::Disabled);
        assert!(approved.custom_shell_acknowledged);
    }

    /// The fallback command stands in only for a blank build-command field.
    #[test]
    fn build_command_falls_back_only_when_field_is_blank() {
        let none = BuildPreferences::safe_defaults();
        assert_eq!(none.build_command(" "), " ");
        let fallback = none
            .selecting_shell_execution(ShellExecutionPreference::Custom { command: "make".into() })
            .unwrap();
        assert_eq!(fallback.build_command(" \n"), "make");
        assert_eq!(fallback.build_command("xelatex {file}"), "xelatex {file}");
    }

    #[test]
    fn r14_win_empty_custom_shell_falls_back_to_default() {
        let dir = std::env::temp_dir().join(format!("pitex-r14-empty-shell-{}", crate::model::uuid_v4()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut store = SettingsStore::new(Preferences::load(dir.join("prefs.json")).0);
        for blank in ["", "   \t\n"] {
            store.set_custom_shell_executable(blank);
            let shell = store.custom_shell_executable();
            assert!(
                !shell.trim().is_empty(),
                "custom_shell_executable() returned blank {shell:?} for {blank:?}"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn r14_win_runs_here_supports_store_aliases_extensions_quotes_and_system32() {
        let root = std::env::temp_dir().join(format!("pitex-r14-runs-here-{}", crate::model::uuid_v4()));
        let system32 = root.join("System32");
        let tools = root.join("tools");
        let spaced = root.join("Program Files").join("PowerShell");
        std::fs::create_dir_all(&system32).unwrap();
        std::fs::create_dir_all(&tools).unwrap();
        std::fs::create_dir_all(&spaced).unwrap();

        let cmd_shell = tools.join("msys2_shell.cmd");
        let bat_shell = tools.join("launch.bat");
        let com_shell = tools.join("shell.com");
        let pwsh_path = spaced.join("pwsh.exe");
        let wsl_sys = system32.join("wsl.exe");
        for f in [&cmd_shell, &bat_shell, &com_shell, &pwsh_path, &wsl_sys] {
            std::fs::write(f, b"").unwrap();
        }
        #[cfg(unix)]
        {
            // Dangling symlink simulates a Store App Execution Alias where
            // `is_file()` fails while `symlink_metadata()` succeeds.
            std::os::unix::fs::symlink("/nonexistent/windowsapps/pwsh.exe", tools.join("store_pwsh.exe")).unwrap();
        }

        let folders = vec![system32.clone(), tools.clone()];
        assert!(runs_here_with("wsl", &folders, true), "System32 wsl.exe");
        assert!(runs_here_with("wsl -d Ubuntu", &folders, true), "System32 wsl with flags");
        assert!(runs_here_with("msys2_shell", &folders, true), ".cmd extension lookup");
        assert!(runs_here_with("launch", &folders, true), ".bat extension lookup");
        assert!(runs_here_with("shell", &folders, true), ".com extension lookup");
        assert!(
            runs_here_with(&format!("{} -ucrt64", cmd_shell.display()), &folders, true),
            "unquoted .cmd path with flags"
        );
        assert!(
            runs_here_with(&format!("\"{}\" -NoLogo", pwsh_path.display()), &folders, true),
            "quoted path with spaces and flags"
        );
        #[cfg(unix)]
        {
            assert!(
                runs_here_with("store_pwsh", &folders, true),
                "Windows symlink_metadata must accept Store App Execution Aliases"
            );
            assert!(
                !runs_here_with("store_pwsh.exe", &folders, false),
                "Unix runs_here must reject broken symlinks"
            );
        }
        assert!(!runs_here_with("missing_shell", &folders, true));
        assert!(!runs_here_with("   ", &folders, true));
        let _ = std::fs::remove_dir_all(&root);
    }
}
