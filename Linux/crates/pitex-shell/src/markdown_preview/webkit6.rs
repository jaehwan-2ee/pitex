//! WebKitGTK 6.0 engine — the original backend. The WebView is a real GTK
//! widget composited by the toolkit, so there are no bounds/airspace
//! concerns; `set_covered` is a no-op here. See `markdown_preview.rs` for
//! the shared contract (`pitexRender`, `pitexScrollToLine`, `pitexScroll`,
//! `NavigationPolicy`).

use std::cell::{Cell, RefCell};
use std::path::Path;
use std::rc::Rc;

use gtk4::prelude::*;
use webkit6::prelude::*;

use super::{EngineHooks, NavVerdict, NavigationPolicy, PREVIEW_HTML};

/// The widget half of the preview — the WebView itself plus the hooks its
/// print failure handler still needs.
pub(super) struct Engine {
    /// `pub(super)` for `MarkdownPreview::webview_for_test`.
    pub(super) view: webkit6::WebView,
    hooks: EngineHooks,
}

/// WebKitGTK is a hard dependency of the feature — the engine always
/// exists, so `runtime_available` is unconditionally true.
pub(super) fn runtime_available() -> bool {
    true
}

impl Engine {
    /// Build the WebView under `host` and kick off the shared page load.
    /// Always succeeds — the `Option` return is for the Windows engine.
    pub(super) fn create(host: &gtk4::Box, hooks: EngineHooks) -> Option<Self> {
        let manager = webkit6::UserContentManager::new();
        manager.register_script_message_handler("pitexScroll", None);
        let scroll = hooks.scroll.clone();
        manager.connect_script_message_received(Some("pitexScroll"), move |_, value| {
            if !value.is_number() {
                return;
            }
            scroll(value.to_double());
        });
        let view = webkit6::WebView::builder()
            .user_content_manager(&manager)
            .build();
        // Strict navigation: only the initial `load_html` is allowed. Every
        // later navigation (link clicks, meta refresh, location=…) is
        // cancelled — clicked links go through `preview_link_action`.
        let policy = Rc::new(RefCell::new(NavigationPolicy::new()));
        let policy_nav = policy.clone();
        let open_link = hooks.open_link.clone();
        view.connect_decide_policy(move |_, decision, kind| {
            use webkit6::{NavigationType, PolicyDecisionType};
            let (uri, is_link) = match kind {
                PolicyDecisionType::NavigationAction | PolicyDecisionType::NewWindowAction => {
                    decision
                        .downcast_ref::<webkit6::NavigationPolicyDecision>()
                        .and_then(|d| d.navigation_action())
                        .map(|mut a| {
                            (
                                a.request().and_then(|r| r.uri()).map(|u| u.to_string()),
                                a.navigation_type() == NavigationType::LinkClicked,
                            )
                        })
                        .unwrap_or((None, false))
                }
                PolicyDecisionType::Response => {
                    decision.use_();
                    return true;
                }
                _ => {
                    decision.ignore();
                    return true;
                }
            };
            let verdict = if kind == PolicyDecisionType::NewWindowAction {
                policy_nav.borrow_mut().new_window(uri.as_deref())
            } else {
                policy_nav.borrow_mut().navigate(uri.as_deref(), is_link)
            };
            match verdict {
                NavVerdict::Allow => decision.use_(),
                NavVerdict::Cancel => decision.ignore(),
                NavVerdict::Route(uri) => {
                    decision.ignore();
                    open_link(uri);
                }
            }
            true
        });
        let crash_retries = Rc::new(Cell::new(0u8));
        let loaded = hooks.loaded.clone();
        let retries_ok = crash_retries.clone();
        view.connect_load_changed(move |_, event| {
            if event != webkit6::LoadEvent::Finished {
                return;
            }
            retries_ok.set(0);
            loaded();
        });
        let reset = hooks.reset.clone();
        let policy_reset = policy.clone();
        let retries_crash = crash_retries;
        view.connect_web_process_terminated(move |view, _reason| {
            reset();
            let count = retries_crash.get();
            if count >= 3 {
                return;
            }
            retries_crash.set(count + 1);
            *policy_reset.borrow_mut() = NavigationPolicy::new();
            view.load_html(PREVIEW_HTML, Some("file:///"));
        });
        // file:/// origin so relative file:// images resolve.
        view.load_html(PREVIEW_HTML, Some("file:///"));
        view.set_vexpand(true);
        host.append(&view);
        Some(Self { view, hooks })
    }

    /// `pitexRender`/`pitexScrollToLine` — fire-and-forget page JavaScript.
    pub(super) fn eval(&self, script: &str) {
        self.view
            .evaluate_javascript(script, None, None, gtk4::gio::Cancellable::NONE, |_| {});
    }

    /// GTK's "Print to File" — paginated PDF, no dialog. WebKit prints into
    /// a private folder; the finished PDF then replaces `path` through the
    /// store's checked replace, like every other PDF export, so a link or a
    /// read-only file at `path` is never written through. `failed_message`
    /// is unused: the print operation reports its own error text.
    pub(super) fn print_to_pdf(&self, path: &Path, failed_message: &str) {
        let _ = failed_message;
        let toast = self.hooks.toast.clone();
        let dir = match crate::embedded_preview::create_export_dir() {
            Ok(dir) => dir,
            Err(error) => return toast(error.to_string()),
        };
        let printed = dir.join("print.pdf");
        let settings = gtk4::PrintSettings::new();
        settings.set_printer(&super::gtk_file_printer_name());
        settings.set(&gtk4::PRINT_SETTINGS_OUTPUT_FILE_FORMAT, Some("pdf"));
        settings.set(
            &gtk4::PRINT_SETTINGS_OUTPUT_URI,
            Some(&gtk4::gio::File::for_path(&printed).uri()),
        );
        let operation = webkit6::PrintOperation::new(&self.view);
        operation.set_print_settings(&settings);
        let failed = Rc::new(Cell::new(false));
        {
            let (failed, toast) = (failed.clone(), toast.clone());
            operation.connect_failed(move |_, error| {
                failed.set(true);
                toast(error.message().to_string());
            });
        }
        let path = path.to_path_buf();
        // WebKit emits `finished` after `failed` too.
        operation.connect_finished(move |_| {
            if !failed.get() {
                if let Err(error) = publish_printed(&printed, &path) {
                    toast(error);
                }
            }
            let _ = std::fs::remove_dir_all(&dir);
        });
        operation.print();
    }

    /// GTK composites the WebView itself — overlays just draw over it.
    pub(super) fn set_covered(&self, _covered: bool) {}

    /// A GTK widget follows its toplevel by itself.
    pub(super) fn follow_parent(&self) {}

    /// WebKitGTK reloads itself on `web-process-terminated`.
    pub(super) fn retry_if_mapped(&self) {}
}

/// The printed PDF at `printed` replaces `path`, the name the user chose.
fn publish_printed(printed: &Path, path: &Path) -> Result<(), String> {
    let bytes = std::fs::read(printed)
        .map_err(|_| format!("The file {} could not be saved.", path.display()))?;
    document_session_core::AtomicDocumentStore::replace_bytes(&bytes, path)
}

#[cfg(test)]
mod tests {
    use super::publish_printed;
    use std::path::{Path, PathBuf};

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("pitex-md-pdf-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn printed(dir: &Path) -> PathBuf {
        let printed = dir.join("print.pdf");
        std::fs::write(&printed, b"%PDF new").unwrap();
        printed
    }

    #[test]
    fn a_printed_pdf_replaces_the_chosen_file() {
        let dir = temp_dir("plain");
        let chosen = dir.join("notes.pdf");
        std::fs::write(&chosen, b"old").unwrap();
        publish_printed(&printed(&dir), &chosen).unwrap();
        assert_eq!(std::fs::read(&chosen).unwrap(), b"%PDF new");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A link at the chosen name is replaced; the file it points at is not
    /// written through.
    #[test]
    fn a_link_at_the_chosen_name_is_not_written_through() {
        let dir = temp_dir("link");
        let target = dir.join("elsewhere.pdf");
        std::fs::write(&target, b"keep").unwrap();
        let chosen = dir.join("notes.pdf");
        std::os::unix::fs::symlink(&target, &chosen).unwrap();
        publish_printed(&printed(&dir), &chosen).unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"keep");
        assert!(!std::fs::symlink_metadata(&chosen).unwrap().file_type().is_symlink());
        assert_eq!(std::fs::read(&chosen).unwrap(), b"%PDF new");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A read-only file at the chosen name is refused like Save As, and
    /// keeps its bytes.
    #[test]
    fn a_read_only_chosen_file_is_refused_and_kept() {
        use std::os::unix::fs::PermissionsExt;
        let dir = temp_dir("readonly");
        let chosen = dir.join("notes.pdf");
        std::fs::write(&chosen, b"old").unwrap();
        std::fs::set_permissions(&chosen, std::fs::Permissions::from_mode(0o444)).unwrap();
        if std::fs::OpenOptions::new().write(true).open(&chosen).is_ok() {
            let _ = std::fs::remove_dir_all(&dir);
            return; // root writes any file
        }
        let error = publish_printed(&printed(&dir), &chosen).unwrap_err();
        assert!(error.contains("access was denied"), "{error}");
        assert_eq!(std::fs::read(&chosen).unwrap(), b"old");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A print that left no file reports the chosen name, not the temp one.
    #[test]
    fn a_missing_print_is_reported_and_the_chosen_file_kept() {
        let dir = temp_dir("missing");
        let chosen = dir.join("notes.pdf");
        std::fs::write(&chosen, b"old").unwrap();
        let error = publish_printed(&dir.join("print.pdf"), &chosen).unwrap_err();
        assert!(error.contains("notes.pdf"), "{error}");
        assert_eq!(std::fs::read(&chosen).unwrap(), b"old");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
