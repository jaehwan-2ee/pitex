//! Rust port of `Packages/TexApp/Sources/SettingsFeature`.

use serde::{Deserialize, Serialize};
use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SettingsValidationError {
    EditorFontSizeOutOfRange,
    EditorTabWidthOutOfRange,
    EmptyCustomShell,
    InvalidCustomShell,
}
impl fmt::Display for SettingsValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for SettingsValidationError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SettingsKey {
    Editor,
    Build,
    Pdf,
    DiagnosticsConsent,
    Project,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditorPreferences {
    #[serde(alias = "fontSize")]
    pub font_size: u8,
    #[serde(alias = "tabWidth")]
    pub tab_width: u8,
    #[serde(alias = "wrapsLines")]
    pub wraps_lines: bool,
    #[serde(alias = "completesDelimiters")]
    pub completes_delimiters: bool,
    /// Tab and auto-indent insert spaces instead of a tab character; absent
    /// in settings written before it existed. Mirrors Swift `insertsSpaces`.
    #[serde(default = "inserts_spaces_default", alias = "insertsSpaces")]
    pub inserts_spaces: bool,
}
fn inserts_spaces_default() -> bool {
    true
}
impl EditorPreferences {
    pub fn new(
        font_size: u8,
        tab_width: u8,
        wraps_lines: bool,
        completes_delimiters: bool,
    ) -> Result<Self, SettingsValidationError> {
        if !(8..=72).contains(&font_size) {
            return Err(SettingsValidationError::EditorFontSizeOutOfRange);
        }
        if !(1..=16).contains(&tab_width) {
            return Err(SettingsValidationError::EditorTabWidthOutOfRange);
        }
        Ok(Self { font_size, tab_width, wraps_lines, completes_delimiters, inserts_spaces: true })
    }
    pub fn safe_defaults() -> Self {
        Self::new(14, 4, true, true).unwrap()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TeXEnginePreference {
    PdfLaTeX,
    XeLaTeX,
    LuaLaTeX,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ShellExecutionPreference {
    Disabled,
    Custom { command: String },
}

impl<'de> Deserialize<'de> for ShellExecutionPreference {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        enum RustWire {
            Disabled,
            Custom { command: String },
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        enum SwiftWire {
            Disabled {},
            Custom { command: String },
        }
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Either {
            Rust(RustWire),
            Swift(SwiftWire),
        }
        match Either::deserialize(deserializer)? {
            Either::Rust(RustWire::Disabled) | Either::Swift(SwiftWire::Disabled {}) => Ok(Self::Disabled),
            Either::Rust(RustWire::Custom { command }) | Either::Swift(SwiftWire::Custom { command }) => {
                Ok(Self::Custom { command })
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuildPreferences {
    pub engine: TeXEnginePreference,
    #[serde(alias = "stopsAfterFirstError")]
    pub stops_after_first_error: bool,
    #[serde(alias = "shellExecution")]
    pub shell_execution: ShellExecutionPreference,
    #[serde(alias = "customShellAcknowledged")]
    pub custom_shell_acknowledged: bool,
}
impl BuildPreferences {
    pub fn new(
        engine: TeXEnginePreference,
        stops_after_first_error: bool,
        shell_execution: ShellExecutionPreference,
        custom_shell_acknowledged: bool,
    ) -> Result<Self, SettingsValidationError> {
        if let ShellExecutionPreference::Custom { command } = &shell_execution {
            if command.is_empty() {
                return Err(SettingsValidationError::EmptyCustomShell);
            }
            if command.contains('\0') {
                return Err(SettingsValidationError::InvalidCustomShell);
            }
        }
        Ok(Self {
            engine,
            stops_after_first_error,
            shell_execution,
            custom_shell_acknowledged,
        })
    }
    pub fn safe_defaults() -> Self {
        Self::new(
            TeXEnginePreference::PdfLaTeX,
            false,
            ShellExecutionPreference::Disabled,
            false,
        )
        .unwrap()
    }
    pub fn selecting_shell_execution(
        &self,
        selection: ShellExecutionPreference,
    ) -> Result<Self, SettingsValidationError> {
        Self::new(
            self.engine,
            self.stops_after_first_error,
            selection,
            false,
        )
    }
    /// The command a build runs: the build-command field, or the fallback
    /// command when that field is blank.
    pub fn build_command<'a>(&'a self, field: &'a str) -> &'a str {
        match &self.shell_execution {
            ShellExecutionPreference::Custom { command } if field.trim().is_empty() => command,
            _ => field,
        }
    }
    pub fn acknowledging_custom_shell(&self) -> Result<Self, SettingsValidationError> {
        Self::new(
            self.engine,
            self.stops_after_first_error,
            self.shell_execution.clone(),
            true,
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PDFPageLayout {
    SinglePage,
    Continuous,
    TwoUp,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PDFPreferences {
    #[serde(alias = "autoReloadAfterBuild")]
    pub auto_reload_after_build: bool,
    #[serde(alias = "highlightsSyncLocation")]
    pub highlights_sync_location: bool,
    #[serde(alias = "pageLayout")]
    pub page_layout: PDFPageLayout,
}
impl PDFPreferences {
    pub fn new(
        auto_reload_after_build: bool,
        highlights_sync_location: bool,
        page_layout: PDFPageLayout,
    ) -> Self {
        Self { auto_reload_after_build, highlights_sync_location, page_layout }
    }
    pub fn safe_defaults() -> Self {
        Self::new(true, true, PDFPageLayout::Continuous)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ConsentPreference {
    NotGranted,
    Granted,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiagnosticsConsentPreferences {
    #[serde(alias = "evidenceLogging")]
    pub evidence_logging: ConsentPreference,
    #[serde(alias = "debugLogging")]
    pub debug_logging: ConsentPreference,
}
impl DiagnosticsConsentPreferences {
    pub fn new(evidence_logging: ConsentPreference, debug_logging: ConsentPreference) -> Self {
        Self { evidence_logging, debug_logging }
    }
    pub fn safe_defaults() -> Self {
        Self::new(ConsentPreference::NotGranted, ConsentPreference::NotGranted)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RootFileBehavior {
    AskEveryTime,
    UseLastSuccessful,
    DiscoverFromDocument,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectPreferences {
    #[serde(alias = "restoresLastProject")]
    pub restores_last_project: bool,
    #[serde(alias = "autosavesDocuments")]
    pub autosaves_documents: bool,
    #[serde(alias = "rootFileBehavior")]
    pub root_file_behavior: RootFileBehavior,
}
impl ProjectPreferences {
    pub fn new(
        restores_last_project: bool,
        autosaves_documents: bool,
        root_file_behavior: RootFileBehavior,
    ) -> Self {
        Self { restores_last_project, autosaves_documents, root_file_behavior }
    }
    pub fn safe_defaults() -> Self {
        Self::new(false, true, RootFileBehavior::AskEveryTime)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistedSettings {
    pub editor: EditorPreferences,
    pub build: BuildPreferences,
    pub pdf: PDFPreferences,
    #[serde(alias = "diagnosticsConsent")]
    pub diagnostics_consent: DiagnosticsConsentPreferences,
    pub project: ProjectPreferences,
}
impl PersistedSettings {
    pub fn safe_defaults() -> Self {
        Self {
            editor: EditorPreferences::safe_defaults(),
            build: BuildPreferences::safe_defaults(),
            pdf: PDFPreferences::safe_defaults(),
            diagnostics_consent: DiagnosticsConsentPreferences::safe_defaults(),
            project: ProjectPreferences::safe_defaults(),
        }
    }
}
impl Default for PersistedSettings {
    fn default() -> Self {
        Self::safe_defaults()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CapabilityAvailability {
    Available,
    Unavailable { reason: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsRuntimeStatus {
    pub build_capability: CapabilityAvailability,
    pub pdf_capability: CapabilityAvailability,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsState {
    pub preferences: PersistedSettings,
    pub runtime: SettingsRuntimeStatus,
}

#[cfg(test)]
mod editor_preferences_tests {
    use super::EditorPreferences;

    /// Settings written before `inserts_spaces` existed load with spaces.
    #[test]
    fn inserts_spaces_defaults_on_for_older_settings() {
        let old: EditorPreferences = serde_json::from_str(
            r#"{"font_size":14,"tab_width":4,"wraps_lines":true,"completes_delimiters":true}"#,
        )
        .unwrap();
        assert!(old.inserts_spaces);
        let tabs = EditorPreferences { inserts_spaces: false, ..EditorPreferences::safe_defaults() };
        let round: EditorPreferences = serde_json::from_str(&serde_json::to_string(&tabs).unwrap()).unwrap();
        assert_eq!(round, tabs);
    }

    #[test]
    fn macos_camel_case_settings_blobs_decode() {
        use super::*;

        let editor: EditorPreferences = serde_json::from_str(
            r#"{"completesDelimiters":false,"fontSize":16,"insertsSpaces":false,"tabWidth":2,"wrapsLines":false}"#,
        )
        .unwrap();
        assert_eq!(
            editor,
            EditorPreferences {
                font_size: 16,
                tab_width: 2,
                wraps_lines: false,
                completes_delimiters: false,
                inserts_spaces: false,
            }
        );

        let build: BuildPreferences = serde_json::from_str(
            r#"{"engine":"luaLaTeX","stopsAfterFirstError":true,"shellExecution":{"disabled":{}},"customShellAcknowledged":false}"#,
        )
        .unwrap();
        assert_eq!(build.engine, TeXEnginePreference::LuaLaTeX);
        assert!(build.stops_after_first_error);
        assert_eq!(build.shell_execution, ShellExecutionPreference::Disabled);

        let build_custom: BuildPreferences = serde_json::from_str(
            r#"{"engine":"xeLaTeX","stopsAfterFirstError":false,"shellExecution":{"custom":{"command":"latexmk"}},"customShellAcknowledged":true}"#,
        )
        .unwrap();
        assert_eq!(
            build_custom.shell_execution,
            ShellExecutionPreference::Custom { command: "latexmk".into() }
        );
        assert!(build_custom.custom_shell_acknowledged);

        let full: PersistedSettings = serde_json::from_str(
            r#"{
                "editor":{"fontSize":18,"tabWidth":2,"wrapsLines":false,"completesDelimiters":true,"insertsSpaces":false},
                "build":{"engine":"pdfLaTeX","stopsAfterFirstError":true,"shellExecution":{"disabled":{}},"customShellAcknowledged":false},
                "pdf":{"autoReloadAfterBuild":false,"highlightsSyncLocation":false,"pageLayout":"twoUp"},
                "diagnosticsConsent":{"evidenceLogging":"granted","debugLogging":"notGranted"},
                "project":{"restoresLastProject":true,"autosavesDocuments":false,"rootFileBehavior":"discoverFromDocument"}
            }"#,
        )
        .unwrap();
        assert_eq!(full.editor.font_size, 18);
        assert_eq!(full.editor.tab_width, 2);
        assert_eq!(full.pdf.page_layout, PDFPageLayout::TwoUp);
        assert_eq!(full.diagnostics_consent.evidence_logging, ConsentPreference::Granted);
        assert_eq!(full.project.root_file_behavior, RootFileBehavior::DiscoverFromDocument);
    }
}
