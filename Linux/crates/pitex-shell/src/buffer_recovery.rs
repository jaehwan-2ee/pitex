//! Crash recovery for unsaved buffers: this window keeps a copy of each one
//! in its own recovery folder, and a new window offers to restore what a
//! window that ended without a clean exit left behind.

use crate::app_ui::{AppState, STATE, UI};
use crate::l10n::{tr, trn};
use crate::model::WorkspacePhase;
use document_session_core::{DocumentMutation, Orphans, RecoveredBuffer, RecoveryStore};
use gtk4::glib;
use gtk4::prelude::*;
use std::cell::RefCell;
use std::path::PathBuf;
use std::time::Duration;

/// Machine-local app data, never next to the user's files (a mirror's sync
/// would upload them).
pub fn recovery_base() -> PathBuf {
    dirs::data_local_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join(crate::identity::current().xdg_dir_name)
        .join("Recovery")
}

const RECORD_INTERVAL: Duration = Duration::from_secs(5);

/// Opens this window's recovery folder, starts the periodic copy, and
/// offers what a crashed window left.
pub(crate) fn start(state: &std::rc::Rc<RefCell<AppState>>) {
    let base = recovery_base();
    let own = match RecoveryStore::open(&base) {
        Ok(store) => {
            let own = store.dir().to_path_buf();
            state.borrow_mut().recovery = Some(store);
            Some(own)
        }
        Err(error) => {
            eprintln!("pitex: no crash recovery ({}): {error}", base.display());
            None
        }
    };
    let weak = std::rc::Rc::downgrade(state);
    glib::timeout_add_local(RECORD_INTERVAL, move || {
        let Some(state) = weak.upgrade() else { return glib::ControlFlow::Break };
        if let Ok(mut st) = state.try_borrow_mut() {
            st.record_recovery();
        }
        glib::ControlFlow::Continue
    });
    glib::idle_add_local_once(move || offer(Orphans::find(&base, own.as_deref())));
}

/// Snapshot key of the unsaved sessions last written to `RecoveryStore`.
pub(crate) type RecoverySignature = (
    PathBuf,
    Option<PathBuf>,
    Vec<(
        String,
        u64,
        document_session_core::DocumentSaveState,
        document_session_core::DiskContentHash,
        usize,
    )>,
);

impl AppState {
    /// Makes this window's recovery folder hold exactly its unsaved buffers;
    /// false when it has no folder or a copy could not be written.
    pub(crate) fn record_recovery(&mut self) -> bool {
        let Some(store_dir) = self.recovery.as_ref().map(|store| store.dir().to_path_buf()) else {
            return false;
        };
        // Skip cloning and hashing every dirty buffer on the 5 s idle timer
        // when neither the store, project root nor any unsaved session changed.
        let signature: RecoverySignature = (
            store_dir,
            self.model.project_url.clone(),
            match &self.model.project_url {
                Some(_) => self
                    .model
                    .registered_sessions
                    .iter()
                    .filter_map(|session| {
                        let snap = session.snapshot();
                        (snap.save_state != document_session_core::DocumentSaveState::Clean).then(|| {
                            (
                                snap.path.raw_value().to_string(),
                                snap.revision,
                                snap.save_state,
                                snap.disk_baseline_hash,
                                snap.text.len(),
                            )
                        })
                    })
                    .collect(),
                None => Vec::new(),
            },
        );
        if self.recovery_signature.as_ref() == Some(&signature) {
            return true;
        }
        let Some(store) = self.recovery.as_mut() else { return false };
        let buffers: Vec<RecoveredBuffer> = match &self.model.project_url {
            Some(root) => self
                .model
                .registered_sessions
                .iter()
                .filter_map(|session| RecoveredBuffer::of(root, &session.snapshot()))
                .collect(),
            None => Vec::new(),
        };
        if let Err(error) = store.record(&buffers) {
            eprintln!("pitex: could not keep a recovery copy: {error}");
            return false;
        }
        self.recovery_signature = Some(signature);
        true
    }

    /// Every buffer was saved or discarded: nothing is left to recover.
    pub(crate) fn close_recovery(&mut self) {
        self.recovery_signature = None;
        if let Some(store) = self.recovery.take() {
            store.close();
        }
    }

    /// The process is ending without a close decision (logout, signal):
    /// copies of buffers still unsaved stay for the next launch.
    pub(crate) fn finish_recovery(&mut self) {
        self.record_recovery();
        let unsaved = self.model.project_url.is_some()
            && self.model.registered_sessions.iter().any(|session| {
                session.snapshot().save_state != document_session_core::DocumentSaveState::Clean
            });
        if !unsaved {
            self.close_recovery();
        }
    }

    /// Puts recovered text into the buffers of the project that just
    /// opened, activating each file in turn; called again as each opens.
    pub(crate) fn continue_restore(&mut self) {
        let Some(root) = self.model.project_url.clone() else { return };
        let mut restored = Vec::new();
        while let Some(buffer) = self.restoring.first() {
            let session = (buffer.root == root)
                .then(|| {
                    self.model
                        .registered_sessions
                        .iter()
                        .find(|session| session.path().raw_value() == buffer.path)
                        .cloned()
                })
                .flatten();
            let Some(session) = session else {
                // Not openable here (moved, deleted, another project): its
                // copy stays and is offered again at the next launch.
                let openable = buffer.root == root && self.model.project_files.contains(&buffer.url());
                if !openable || self.restore_requested.as_ref() == Some(&buffer.path) {
                    self.restoring.remove(0);
                    continue;
                }
                self.restore_requested = Some(buffer.path.clone());
                let url = buffer.url();
                self.restore_progress(restored);
                self.activate_document(url);
                return;
            };
            let buffer = self.restoring.remove(0);
            // The newest copy wins; older copies of the file stay on disk.
            self.restoring.retain(|other| other.root != buffer.root || other.path != buffer.path);
            let current = session.snapshot();
            if current.text == buffer.text {
                restored.push(buffer); // the disk already holds it
                continue;
            }
            if current.save_state != document_session_core::DocumentSaveState::Clean {
                continue; // edited here since: never replace that typing
            }
            let revision = current.revision;
            // The baseline is the disk text the copy was based on: if the
            // file changed since, saving reports a conflict instead of
            // overwriting it.
            let mutation = DocumentMutation::ResolveConflict {
                text: buffer.text.clone(),
                disk_baseline_hash: buffer.disk_baseline_hash,
            };
            if session.apply(mutation, revision).is_ok() {
                restored.push(buffer);
            }
        }
        self.restore_progress(restored);
        self.restore_requested = None;
        self.recovered = None;
    }

    fn restore_progress(&mut self, restored: Vec<RecoveredBuffer>) {
        if restored.is_empty() {
            return;
        }
        self.refresh_editor_from_session();
        self.refresh_after_document_change();
        // This window's own copies first, then the crashed ones can go.
        if !self.record_recovery() {
            return;
        }
        for buffer in &restored {
            if let Err(error) = buffer.discard() {
                eprintln!("pitex: could not remove a restored recovery copy: {error}");
            }
        }
    }
}

/// Asks whether to restore the first crashed project's unsaved buffers.
#[allow(deprecated)]
fn offer(mut orphans: Orphans) {
    let Some(root) = orphans.buffers.first().map(|buffer| buffer.root.clone()) else { return };
    let buffers: Vec<RecoveredBuffer> = {
        let (mine, rest) = std::mem::take(&mut orphans.buffers).into_iter().partition(|b| b.root == root);
        orphans.buffers = rest;
        mine
    };
    let Some(state) = STATE.with(|slot| slot.borrow().clone()) else { return };
    let lang = state.borrow().language;
    let window = UI.with(|ui| ui.window.borrow().clone());
    let files: Vec<&str> = buffers.iter().map(|buffer| buffer.path.as_str()).collect();
    let dialog = gtk4::MessageDialog::new(
        window.as_ref().map(|window| window.upcast_ref::<gtk4::Window>()),
        gtk4::DialogFlags::MODAL,
        gtk4::MessageType::Question,
        gtk4::ButtonsType::None,
        tr(lang, "recovery.title").as_str(),
    );
    dialog.set_secondary_text(Some(&trn(
        lang,
        "recovery.detail",
        &[&root.display().to_string(), &files.join("\n")],
    )));
    dialog.add_button(&tr(lang, "recovery.later"), gtk4::ResponseType::Cancel);
    dialog.add_button(&tr(lang, "recovery.discard"), gtk4::ResponseType::Reject);
    dialog.add_button(&tr(lang, "recovery.restore"), gtk4::ResponseType::Accept);
    dialog.set_default_response(gtk4::ResponseType::Accept);
    let pending = RefCell::new(Some((orphans, buffers)));
    dialog.connect_response(move |dialog, response| {
        // `close` re-enters with a delete-event response: take first.
        let taken = pending.borrow_mut().take();
        dialog.close();
        let Some((orphans, buffers)) = taken else { return };
        match response {
            gtk4::ResponseType::Accept => {
                let Ok(mut st) = state.try_borrow_mut() else { return };
                let busy = st.model.project_url.is_some()
                    || matches!(st.model.phase, WorkspacePhase::Loading(_));
                if busy {
                    // A project opened meanwhile: keep the copies for later.
                    return;
                }
                st.restoring = buffers;
                st.recovered = Some(orphans);
                st.open_selected(root.clone());
            }
            gtk4::ResponseType::Reject => {
                for buffer in &buffers {
                    if let Err(error) = buffer.discard() {
                        eprintln!("pitex: could not discard a recovery copy: {error}");
                    }
                }
            }
            _ => {}
        }
    });
    dialog.present();
}
