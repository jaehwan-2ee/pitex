//! Crash recovery for unsaved buffers: this window keeps a copy of each one
//! in its own recovery folder, and a new window offers to restore what a
//! window that ended without a clean exit left behind.

use crate::app_ui::{with_app_state_mut, AppState, STATE, UI};
use crate::l10n::{tr, trn};
use crate::model::WorkspacePhase;
use document_session_core::{
    create_private_dir, AtomicDocumentStore, DocumentMutation, DocumentSnapshot, Orphans, RecoveredBuffer,
    RecoveryStore,
};
use gtk4::glib;
use gtk4::prelude::*;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::Duration;

/// Machine-local app data, never next to the user's files (a mirror's sync
/// would upload them).
pub fn recovery_base() -> PathBuf {
    dirs::data_local_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join(crate::identity::current().xdg_dir_name)
        .join("Recovery")
}

/// Keeps `bytes`, which Accept Ours/Theirs is about to replace in the file
/// `name`, in a folder of its own beside the recovery folder: no launch
/// offers it as a draft. Returns the copy's path.
pub(crate) fn keep_replaced(name: &str, bytes: &[u8]) -> std::io::Result<PathBuf> {
    let base = recovery_base().with_file_name("Replaced");
    create_private_dir(&base)?;
    let now = glib::DateTime::now_local().and_then(|now| now.format("%Y-%m-%d %H.%M.%S")).map_err(std::io::Error::other)?;
    let mut folder = base.join(now.as_str());
    let mut count = 1;
    while let Err(error) = std::fs::create_dir(&folder) {
        if error.kind() != std::io::ErrorKind::AlreadyExists {
            return Err(error);
        }
        count += 1;
        folder = base.join(format!("{now} ({count})"));
    }
    let copy = folder.join(name);
    AtomicDocumentStore::replace_bytes(bytes, &copy).map_err(std::io::Error::other)?;
    Ok(copy)
}

const RECORD_INTERVAL: Duration = Duration::from_secs(5);

/// This window's `RecoveryStore`, on a thread of its own: a changed copy is
/// hashed, encoded and written with an fsync, which must not hold the GTK
/// thread every 5 s while the user types. One thread, so copies land in the
/// order they were sent.
pub(crate) struct RecoveryWriter {
    dir: PathBuf,
    jobs: mpsc::Sender<Job>,
    /// A queued copy could not be written: the next record sends all again.
    failed: Arc<AtomicBool>,
    /// The timer's last copy is still queued or being written.
    busy: Arc<AtomicBool>,
}

enum Job {
    /// The project root and its unsaved snapshots to make the folder hold
    /// (`None` writes nothing), and the caller waiting for the result.
    Record(Option<(PathBuf, Vec<DocumentSnapshot>)>, Option<mpsc::Sender<bool>>),
    Close(mpsc::Sender<()>),
}

impl RecoveryWriter {
    pub(crate) fn new(mut store: RecoveryStore) -> Self {
        let dir = store.dir().to_path_buf();
        let (jobs, queue) = mpsc::channel();
        let failed = Arc::new(AtomicBool::new(false));
        let busy = Arc::new(AtomicBool::new(false));
        let (flag, queued) = (failed.clone(), busy.clone());
        std::thread::spawn(move || {
            for job in queue {
                match job {
                    Job::Record(unsaved, done) => {
                        let buffers: Option<Vec<RecoveredBuffer>> = unsaved.map(|(root, dirty)| {
                            dirty.iter().filter_map(|snap| RecoveredBuffer::of(&root, snap)).collect()
                        });
                        let written = match buffers.map(|buffers| store.record(&buffers)) {
                            Some(Err(error)) => {
                                flag.store(true, Ordering::Relaxed);
                                eprintln!("pitex: could not keep a recovery copy: {error}");
                                false
                            }
                            // A full record that succeeds makes up for every earlier failure.
                            Some(Ok(())) => {
                                flag.store(false, Ordering::Relaxed);
                                true
                            }
                            None => true,
                        };
                        match done {
                            Some(done) => drop(done.send(written)),
                            None => queued.store(false, Ordering::Relaxed),
                        }
                    }
                    Job::Close(done) => {
                        store.close();
                        let _ = done.send(());
                        return;
                    }
                }
            }
        });
        Self { dir, jobs, failed, busy }
    }

    pub(crate) fn dir(&self) -> &Path {
        &self.dir
    }

    /// Whether a copy queued without waiting is not on disk yet.
    pub(crate) fn busy(&self) -> bool {
        self.busy.load(Ordering::Relaxed)
    }

    /// Queues `unsaved`. With `wait`, returns once every copy queued so far
    /// is on disk, and false when one of them could not be written.
    pub(crate) fn record(&self, unsaved: Option<(PathBuf, Vec<DocumentSnapshot>)>, wait: bool) -> bool {
        let (done, result) = mpsc::channel();
        self.busy.fetch_or(!wait, Ordering::Relaxed);
        if self.jobs.send(Job::Record(unsaved, wait.then_some(done))).is_err() {
            return false;
        }
        !wait || (result.recv().unwrap_or(false) && !self.failed.swap(false, Ordering::Relaxed))
    }

    /// Every buffer was saved or discarded: removes the folder, after the
    /// copies already queued.
    pub(crate) fn close(self) {
        let (done, closed) = mpsc::channel();
        if self.jobs.send(Job::Close(done)).is_ok() {
            let _ = closed.recv();
        }
    }
}

/// Opens this window's recovery folder, starts the periodic copy, and
/// offers what a crashed window left.
pub(crate) fn start(state: &std::rc::Rc<RefCell<AppState>>) {
    let base = recovery_base();
    let own = match RecoveryStore::open(&base) {
        Ok(store) => {
            let own = store.dir().to_path_buf();
            state.borrow_mut().recovery = Some(RecoveryWriter::new(store));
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
            st.record_recovery_later();
        }
        glib::ControlFlow::Continue
    });
    glib::idle_add_local_once(move || offer(Orphans::find(&base, own.as_deref())));
}

/// Snapshot key of the unsaved sessions last written to `RecoveryStore`.
/// `DocumentText` is `Arc`-backed so unchanged ticks match via pointer equality
/// without cloning or hashing the buffer.
pub(crate) type RecoverySignature = (
    PathBuf,
    Option<PathBuf>,
    Vec<(
        String,
        document_session_core::DocumentText,
        document_session_core::DiskContentHash,
    )>,
);

#[cfg_attr(not(test), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RestoreDecision {
    OpenProject,
    RestoreIntoOpen,
    AttachToLoading,
    KeptForOtherProject,
    AlreadyRestoring,
}

fn join_relative(root: &Path, relative: &str) -> PathBuf {
    let mut path = root.to_path_buf();
    for component in relative.split('/').filter(|part| !part.is_empty()) {
        path.push(component);
    }
    path
}

fn loading_matches_root(loading: &Path, std_root: &Path) -> bool {
    let std_loading = crate::model::standardize(loading.to_path_buf());
    std_loading == std_root || (!std_loading.is_dir() && std_loading.starts_with(std_root))
}

impl AppState {
    /// Makes this window's recovery folder hold exactly its unsaved buffers;
    /// false when it has no folder or a copy could not be written.
    pub(crate) fn record_recovery(&mut self) -> bool {
        self.send_recovery(true)
    }

    /// The 5 s timer's record: queued, so the GTK thread never waits for the disk.
    pub(crate) fn record_recovery_later(&mut self) {
        self.send_recovery(false);
    }

    fn send_recovery(&mut self, wait: bool) -> bool {
        let Some(writer) = self.recovery.as_ref() else { return false };
        // A slow disk must not build a queue that a save or a close then
        // waits out: the next tick sends the newest state instead.
        if !wait && writer.busy() {
            return true;
        }
        if writer.failed.swap(false, Ordering::Relaxed) {
            self.recovery_signature = None;
        }
        let store_dir = writer.dir().to_path_buf();
        let dirty: Vec<document_session_core::DocumentSnapshot> = match &self.model.project_url {
            Some(_) => self
                .model
                .registered_sessions
                .iter()
                .map(|session| session.snapshot())
                .filter(|snap| snap.save_state != document_session_core::DocumentSaveState::Clean)
                .collect(),
            None => Vec::new(),
        };
        // Skip copying and hashing every dirty buffer on the 5 s idle timer
        // when neither the store, project root nor any unsaved text changed.
        let signature: RecoverySignature = (
            store_dir,
            self.model.project_url.clone(),
            dirty
                .iter()
                .map(|snap| {
                    (
                        snap.path.raw_value().to_string(),
                        snap.text.clone(),
                        snap.disk_baseline_hash,
                    )
                })
                .collect(),
        );
        // Unchanged: nothing to send, but a waiting caller still needs the
        // copies the timer queued to be on disk.
        let unsaved = (self.recovery_signature.as_ref() != Some(&signature))
            .then(|| (self.model.project_url.clone().unwrap_or_default(), dirty));
        if unsaved.is_none() && !wait {
            return true;
        }
        let written = writer.record(unsaved, wait);
        self.recovery_signature = written.then_some(signature);
        written
    }

    /// Every buffer was saved or discarded: nothing is left to recover.
    pub(crate) fn close_recovery(&mut self) {
        self.recovery_signature = None;
        if let Some(writer) = self.recovery.take() {
            writer.close();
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

    /// Handles clicking Restore in the crash-recovery prompt.
    pub(crate) fn accept_restore(
        &mut self,
        root: &Path,
        buffers: Vec<RecoveredBuffer>,
        orphans: Orphans,
    ) -> (RestoreDecision, Option<Orphans>) {
        if !self.restoring.is_empty() {
            self.toast(&format!(
                "Another restore is in progress. Unsaved changes for {} were kept for the next launch.",
                root.display()
            ));
            return (RestoreDecision::AlreadyRestoring, None);
        }
        let std_root = crate::model::standardize(root.to_path_buf());
        if let WorkspacePhase::Loading(loading) = &self.model.phase {
            if loading_matches_root(loading, &std_root) {
                self.restoring = buffers;
                self.recovered = Some(orphans);
                return (RestoreDecision::AttachToLoading, None);
            }
            self.toast(&format!(
                "Another project is opening. Unsaved changes for {} were kept for the next empty window.",
                root.display()
            ));
            return (RestoreDecision::KeptForOtherProject, Some(orphans));
        }
        if let Some(open) = &self.model.project_url {
            if crate::model::standardize(open.clone()) == std_root {
                self.restoring = buffers;
                self.recovered = Some(orphans);
                self.continue_restore(false);
                return (RestoreDecision::RestoreIntoOpen, None);
            }
            self.toast(&format!(
                "Another project is open. Unsaved changes for {} were kept for the next empty window.",
                root.display()
            ));
            return (RestoreDecision::KeptForOtherProject, Some(orphans));
        }
        self.restoring = buffers;
        self.recovered = Some(orphans);
        self.open_selected(root.to_path_buf());
        (RestoreDecision::OpenProject, None)
    }

    /// Puts recovered text into the buffers of the project that just
    /// opened, activating each file in turn; called again as each opens, or
    /// `failed` to.
    pub(crate) fn continue_restore(&mut self, failed: bool) {
        let open_root = self.model.project_url.clone().map(crate::model::standardize);
        let mut restored = Vec::new();
        while let Some(buffer) = self.restoring.first() {
            let in_root = open_root
                .as_ref()
                .is_some_and(|open| *open == crate::model::standardize(buffer.root.clone()));
            let session = in_root
                .then(|| {
                    self.model
                        .registered_sessions
                        .iter()
                        .find(|session| session.path().raw_value() == buffer.path)
                        .cloned()
                })
                .flatten();
            let Some(session) = session else {
                let url = if in_root {
                    let standardized = open_root
                        .as_ref()
                        .map(|open| join_relative(open, &buffer.path))
                        .unwrap_or_else(|| buffer.url());
                    if self.model.project_files.contains(&standardized) {
                        standardized
                    } else {
                        buffer.url()
                    }
                } else {
                    buffer.url()
                };
                let listed = self.model.project_files.contains(&url);
                let requested = self.restore_requested.as_ref() == Some(&buffer.path);
                if !in_root || !listed || requested {
                    // The user opened something else meanwhile: the copy
                    // stays and is offered again at the next launch.
                    let interrupted = if in_root { listed && !failed } else { open_root.is_some() };
                    let buffer = self.take_newest_draft();
                    if !interrupted {
                        self.unplaced.push(buffer);
                    }
                    continue;
                }
                self.restore_requested = Some(buffer.path.clone());
                self.restore_progress(restored);
                self.activate_document(url);
                return;
            };
            let buffer = self.take_newest_draft();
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
        let orphans = self.recovered.take();
        let unplaced = std::mem::take(&mut self.unplaced);
        if !unplaced.is_empty() {
            offer_save_as(self.language, unplaced, orphans);
        }
    }

    /// The newest copy wins; older copies of the file stay on disk.
    fn take_newest_draft(&mut self) -> RecoveredBuffer {
        let buffer = self.restoring.remove(0);
        let root = crate::model::standardize(buffer.root.clone());
        self.restoring.retain(|other| {
            other.path != buffer.path || crate::model::standardize(other.root.clone()) != root
        });
        buffer
    }

    fn publish_restored_snapshot(&mut self) {
        if let Some(session) = &self.active_session {
            self.model.document_snapshot = Some(session.snapshot());
            return;
        }
        if let Some(path) = self.model.document_snapshot.as_ref().map(|s| s.path.clone()) {
            if let Some(session) = self
                .model
                .registered_sessions
                .iter()
                .find(|s| s.path() == &path)
            {
                self.model.document_snapshot = Some(session.snapshot());
            }
        }
    }

    fn restore_progress(&mut self, restored: Vec<RecoveredBuffer>) {
        if restored.is_empty() {
            return;
        }
        self.publish_restored_snapshot();
        if gtk4::is_initialized_main_thread() {
            self.refresh_editor_from_session();
            self.refresh_after_document_change();
        }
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

/// Asks whether to restore the first crashed project's unsaved buffers, then
/// about the next project until one is restored into this window. The rest
/// waits for the next empty window.
#[allow(deprecated)]
fn offer(mut orphans: Orphans) {
    let Some(root) = orphans.buffers.first().map(|buffer| buffer.root.clone()) else { return };
    let buffers: Vec<RecoveredBuffer> = {
        let std_root = crate::model::standardize(root.clone());
        let (mine, rest) = std::mem::take(&mut orphans.buffers)
            .into_iter()
            .partition(|b| b.root == root || crate::model::standardize(b.root.clone()) == std_root);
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
                let (_, remaining) = st.accept_restore(&root, buffers, orphans);
                drop(st);
                if let Some(orphans) = remaining {
                    offer(orphans);
                }
            }
            gtk4::ResponseType::Reject => {
                for buffer in &buffers {
                    if let Err(error) = buffer.discard() {
                        eprintln!("pitex: could not discard a recovery copy: {error}");
                    }
                }
                offer(orphans);
            }
            _ => offer(orphans),
        }
    });
    dialog.present();
}

/// Names the drafts the restore could not put into a file and offers to save
/// each as a new one. `orphans` keeps the copies locked until it is answered.
#[allow(deprecated)]
fn offer_save_as(lang: &'static str, drafts: Vec<RecoveredBuffer>, orphans: Option<Orphans>) {
    let window = UI.with(|ui| ui.window.borrow().clone());
    let files: Vec<&str> = drafts.iter().map(|draft| draft.path.as_str()).collect();
    let dialog = gtk4::MessageDialog::new(
        window.as_ref().map(|window| window.upcast_ref::<gtk4::Window>()),
        gtk4::DialogFlags::MODAL,
        gtk4::MessageType::Warning,
        gtk4::ButtonsType::None,
        tr(lang, "recovery.unplaced_title").as_str(),
    );
    dialog.set_secondary_text(Some(&trn(
        lang,
        "recovery.unplaced_detail",
        &[&drafts[0].root.display().to_string(), &files.join("\n")],
    )));
    dialog.add_button(&tr(lang, "recovery.later"), gtk4::ResponseType::Cancel);
    dialog.add_button(&tr(lang, "command.save_as"), gtk4::ResponseType::Accept);
    dialog.set_default_response(gtk4::ResponseType::Accept);
    let pending = RefCell::new(Some((VecDeque::from(drafts), orphans)));
    dialog.connect_response(move |dialog, response| {
        // `close` re-enters with a delete-event response: take first.
        let taken = pending.borrow_mut().take();
        dialog.close();
        let Some((drafts, orphans)) = taken else { return };
        if response == gtk4::ResponseType::Accept {
            save_drafts_as(drafts, orphans);
        }
    });
    dialog.present();
}

/// Asks where to save the first draft, then the next. A draft the user skips
/// or that cannot be written keeps its copy for the next launch.
fn save_drafts_as(mut drafts: VecDeque<RecoveredBuffer>, orphans: Option<Orphans>) {
    let Some(draft) = drafts.pop_front() else { return };
    let window = UI.with(|ui| ui.window.borrow().clone());
    let name = draft.path.rsplit('/').next().map(str::to_string);
    let pending = RefCell::new(Some((draft, drafts, orphans)));
    crate::compat::save_file_or_cancel(
        window.as_ref().map(|window| window.upcast_ref::<gtk4::Window>()),
        "Save As",
        name.as_deref(),
        move |path| {
            let Some((draft, drafts, orphans)) = pending.borrow_mut().take() else { return };
            with_app_state_mut(move |st| {
                if let Some(path) = path {
                    match st.model.save_draft_as(&path, &draft.text) {
                        Some(error) => st.toast(&error),
                        None => {
                            st.after_save_as(&path);
                            st.refresh_editor_from_session();
                            st.refresh_after_document_change();
                            if let Err(error) = draft.discard() {
                                eprintln!("pitex: could not remove a saved recovery copy: {error}");
                            }
                        }
                    }
                }
                save_drafts_as(drafts, orphans);
            });
        },
    );
}

#[cfg(test)]
mod writer_tests {
    use super::RecoveryWriter;
    use document_session_core::{DocumentMutation, DocumentSession, RecoveryStore};
    use std::path::PathBuf;

    fn edit(session: &DocumentSession, text: &str) {
        let revision = session.snapshot().revision;
        session.apply(DocumentMutation::ReplaceText(text.to_string()), revision).unwrap();
    }

    /// The timer only queues its copies. A record that waits still finds
    /// every queued copy on disk, newest last, and a close leaves nothing.
    #[test]
    fn queued_copies_land_in_order_and_a_close_leaves_nothing() {
        let base = std::env::temp_dir().join(format!("pitex-recovery-writer-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let writer = RecoveryWriter::new(RecoveryStore::open(&base).unwrap());
        let file = project_core::ProjectFile {
            document_id: tex_domain::StableDocumentID::new("main").unwrap(),
            path: tex_domain::NormalizedRelativePath::new("main.tex").unwrap(),
        };
        let session = DocumentSession::new(&file, "saved".to_string(), None);
        let root = PathBuf::from("/projects/paper");
        let big = "lorem ipsum dolor sit amet\n".repeat(200_000);
        for draft in ["first", "second", "third"] {
            edit(&session, &format!("{big}{draft} draft"));
            assert!(writer.record(Some((root.clone(), vec![session.snapshot()])), false));
        }
        assert!(writer.record(None, true));
        let copies: Vec<PathBuf> = std::fs::read_dir(writer.dir())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.extension().is_some_and(|extension| extension == "json"))
            .collect();
        assert_eq!(copies.len(), 1);
        assert!(std::fs::read_to_string(&copies[0]).unwrap().contains("third draft"));
        writer.close();
        assert_eq!(std::fs::read_dir(&base).unwrap().count(), 0);
        let _ = std::fs::remove_dir_all(&base);
    }

    /// The timer sends nothing while its last copy is still being written, so
    /// a slow disk never builds a queue that a save or a close must wait out.
    /// A full record that succeeds makes up for a queued copy that failed.
    #[cfg(unix)]
    #[test]
    fn a_slow_or_failed_queued_copy_neither_piles_up_nor_fails_the_next_record() {
        use std::os::unix::fs::PermissionsExt;
        let base = std::env::temp_dir().join(format!("pitex-recovery-busy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let writer = RecoveryWriter::new(RecoveryStore::open(&base).unwrap());
        let file = project_core::ProjectFile {
            document_id: tex_domain::StableDocumentID::new("main").unwrap(),
            path: tex_domain::NormalizedRelativePath::new("main.tex").unwrap(),
        };
        let session = DocumentSession::new(&file, "saved".to_string(), None);
        let root = PathBuf::from("/projects/paper");
        edit(&session, "draft");
        assert!(!writer.busy());
        // The folder turns read-only, so the queued copy cannot be written.
        std::fs::set_permissions(writer.dir(), std::fs::Permissions::from_mode(0o500)).unwrap();
        assert!(writer.record(Some((root.clone(), vec![session.snapshot()])), false));
        while writer.busy() {
            std::thread::yield_now();
        }
        std::fs::set_permissions(writer.dir(), std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(writer.record(Some((root, vec![session.snapshot()])), true));
        writer.close();
        let _ = std::fs::remove_dir_all(&base);
    }

    /// R6-59: a project whose folder name contains non-UTF-8 bytes still gets
    /// crash recovery copies that round-trip through `Orphans::find`.
    #[cfg(unix)]
    #[test]
    fn non_utf8_project_root_records_and_recovers() {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;

        let base = std::env::temp_dir().join(format!("pitex-recovery-nonutf8-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let store = RecoveryStore::open(&base).unwrap();
        let store_dir = store.dir().to_path_buf();
        let writer = RecoveryWriter::new(store);
        let file = project_core::ProjectFile {
            document_id: tex_domain::StableDocumentID::new("main").unwrap(),
            path: tex_domain::NormalizedRelativePath::new("main.tex").unwrap(),
        };
        let session = DocumentSession::new(&file, "saved".to_string(), None);
        edit(&session, "unsaved draft in non-utf8 root");

        let root = PathBuf::from(OsString::from_vec(b"/tmp/pitex-proj-\xff\xfe".to_vec()));
        assert!(writer.record(Some((root.clone(), vec![session.snapshot()])), true));

        let copies: Vec<PathBuf> = std::fs::read_dir(&store_dir)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
            .collect();
        assert_eq!(copies.len(), 1);

        // Simulate a crash by dropping the writer without calling `close()`,
        // then wait for the worker thread to release the store lock.
        drop(writer);
        let mut orphans = document_session_core::Orphans::find(&base, None);
        for _ in 0..50 {
            if !orphans.buffers.is_empty() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
            orphans = document_session_core::Orphans::find(&base, None);
        }
        assert_eq!(orphans.buffers.len(), 1);
        assert_eq!(orphans.buffers[0].root, root);
        assert_eq!(orphans.buffers[0].path, "main.tex");
        assert_eq!(orphans.buffers[0].text, "unsaved draft in non-utf8 root");
        let _ = std::fs::remove_dir_all(&base);
    }
}

#[cfg(test)]
mod restore_tests {
    use super::{loading_matches_root, RecoveryWriter, RestoreDecision};
    use crate::app_ui::{AppState, LAST_TOAST};
    use crate::model::{WorkspaceMessage, WorkspacePhase};
    use crate::settings::{Preferences, SettingsStore};
    use document_session_core::{
        DiskContentHash, DocumentMutation, DocumentSaveState, DocumentSession, Orphans,
        RecoveredBuffer, RecoveryStore,
    };
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::mpsc;
    use std::time::Duration;

    static NEXT_ID: AtomicU64 = AtomicU64::new(0);

    fn unique_dir(tag: &str) -> PathBuf {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "pitex-r22-recovery-{tag}-{}-{id}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        crate::model::standardize(dir)
    }

    fn project_file(rel: &str) -> project_core::ProjectFile {
        let id: String = rel
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .collect();
        project_core::ProjectFile {
            document_id: tex_domain::StableDocumentID::new(id).unwrap(),
            path: tex_domain::NormalizedRelativePath::new(rel).unwrap(),
        }
    }

    fn make_state() -> (AppState, mpsc::Receiver<WorkspaceMessage>) {
        let (tx, rx) = mpsc::channel();
        let state = AppState::new(
            SettingsStore::new(Preferences::default()),
            tx,
            "test".into(),
        );
        (state, rx)
    }

    fn make_orphan(
        base: &Path,
        root: &Path,
        rel: &str,
        baseline_text: &str,
        draft_text: &str,
    ) -> (Vec<RecoveredBuffer>, Orphans) {
        let mut store = RecoveryStore::open(base).unwrap();
        let file = project_file(rel);
        let session = DocumentSession::new(
            &file,
            baseline_text.to_string(),
            Some(DiskContentHash::hashing(baseline_text)),
        );
        let revision = session.snapshot().revision;
        session
            .apply(DocumentMutation::ReplaceText(draft_text.to_string()), revision)
            .unwrap();
        let buffer = RecoveredBuffer::of(root, &session.snapshot()).expect("dirty snapshot");
        store.record(&[buffer]).unwrap();
        drop(store);
        let mut orphans = Orphans::find(base, None);
        let buffers = std::mem::take(&mut orphans.buffers);
        assert!(!buffers.is_empty(), "expected orphaned recovery copy");
        (buffers, orphans)
    }

    fn open_clean_session(
        st: &mut AppState,
        root: &Path,
        rel: &str,
        disk_text: &str,
    ) -> DocumentSession {
        let url = root.join(rel);
        if let Some(parent) = url.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(&url, disk_text).unwrap();
        let file = project_file(rel);
        let session = st
            .model
            .registry
            .open(
                root,
                &file,
                disk_text.to_string(),
                Some(DiskContentHash::hashing(disk_text)),
            )
            .unwrap();
        st.model.project_url = Some(root.to_path_buf());
        st.model.project_files = vec![url.clone()];
        st.model.read_write = true;
        st.model.phase = WorkspacePhase::Ready;
        st.model.registered_sessions = vec![session.clone()];
        st.model.active_document_url = Some(url.clone());
        st.model.open_documents = vec![url];
        st.model.document_snapshot = Some(session.snapshot());
        st.active_session = Some(session.clone());
        session
    }

    /// Empty window keeps existing behavior: queues buffers and opens the project.
    #[test]
    fn accept_restore_on_empty_window_opens_project() {
        crate::app_ui::on_shared_gtk_thread(|| {
            libadwaita::init().unwrap();
            let dir = unique_dir("empty");
            let paper = dir.join("paper");
            let recovery_base = dir.join("recovery");
            std::fs::create_dir_all(&paper).unwrap();
            std::fs::write(
                paper.join("main.tex"),
                "\\documentclass{article}\n\\begin{document}\nHi\n\\end{document}\n",
            )
            .unwrap();
            let (buffers, orphans) = make_orphan(&recovery_base, &paper, "main.tex", "on disk\n", "draft\n");
            let (mut st, rx) = make_state();

            let (decision, remaining) = st.accept_restore(&paper, buffers, orphans);
            assert_eq!(decision, RestoreDecision::OpenProject);
            assert!(remaining.is_none());
            assert_eq!(st.restoring.len(), 1);
            assert!(st.recovered.is_some());
            assert!(matches!(&st.model.phase, WorkspacePhase::Loading(p) if p == &paper));

            // Wait for the background open worker before deleting the temp directory.
            loop {
                match rx.recv_timeout(Duration::from_secs(5)).unwrap() {
                    WorkspaceMessage::OpenFinished { .. } => break,
                    _ => continue,
                }
            }
            st.recovered = None;
            let _ = std::fs::remove_dir_all(&dir);
        });
    }

    /// R22D-03 + R22D-08: clicking Restore when the same project is already open
    /// restores directly into it (even via a non-standardized path), publishes the
    /// dirty snapshot so Ctrl+S (`can_save` / `save`) works immediately, and discards
    /// the crashed copy after recording this window's own copy.
    #[test]
    fn accept_restore_into_matching_open_project_enables_immediate_save() {
        crate::app_ui::on_shared_gtk_thread(|| {
            libadwaita::init().unwrap();
            let dir = unique_dir("open-match");
            let paper = dir.join("paper");
            let recovery_base = dir.join("recovery");
            std::fs::create_dir_all(&paper).unwrap();

            #[cfg(unix)]
            let offered_root = {
                let link = dir.join("paper-link");
                std::os::unix::fs::symlink(&paper, &link).unwrap();
                link
            };
            #[cfg(not(unix))]
            let offered_root = paper.join(".");

            let (buffers, orphans) =
                make_orphan(&recovery_base, &offered_root, "main.tex", "on disk\n", "unsaved draft\n");
            let (mut st, rx) = make_state();
            let own_store = RecoveryStore::open(&recovery_base).unwrap();
            let own_dir = own_store.dir().to_path_buf();
            st.recovery = Some(RecoveryWriter::new(own_store));
            let session = open_clean_session(&mut st, &paper, "main.tex", "on disk\n");
            assert!(!st.model.can_save());

            let (decision, remaining) = st.accept_restore(&offered_root, buffers, orphans);
            assert_eq!(decision, RestoreDecision::RestoreIntoOpen);
            assert!(remaining.is_none());
            assert!(st.restoring.is_empty());
            assert!(st.recovered.is_none());
            assert_eq!(session.snapshot().text, "unsaved draft\n");
            assert_eq!(session.snapshot().save_state, DocumentSaveState::Dirty);

            // R22D-08: model.document_snapshot must already reflect Dirty so Ctrl+S works at once.
            let published = st.model.document_snapshot.as_ref().expect("published snapshot");
            assert_eq!(published.text, "unsaved draft\n");
            assert_eq!(published.save_state, DocumentSaveState::Dirty);
            assert!(st.model.can_save(), "Ctrl+S must be enabled immediately after Restore");

            // Saving immediately writes the restored text to disk.
            st.model.save();
            loop {
                match rx.recv_timeout(Duration::from_secs(5)).unwrap() {
                    WorkspaceMessage::SaveFinished { path, result } => {
                        st.model.apply_save_finished(&path, result);
                        break;
                    }
                    _ => continue,
                }
            }
            assert_eq!(
                std::fs::read_to_string(paper.join("main.tex")).unwrap(),
                "unsaved draft\n"
            );
            assert!(Orphans::find(&recovery_base, Some(&own_dir)).buffers.is_empty());

            st.close_recovery();
            let _ = std::fs::remove_dir_all(&dir);
        });
    }

    /// R22D-03: clicking Restore while the same project is still loading (launched
    /// with either its folder or a file inside it) attaches the recovery buffers
    /// so `continue_restore` runs once opening completes.
    #[test]
    fn accept_restore_attaches_to_matching_loading_project_folder_and_file() {
        crate::app_ui::on_shared_gtk_thread(|| {
            libadwaita::init().unwrap();
            let dir = unique_dir("loading-match");
            let paper = dir.join("paper");
            let sub_dir = paper.join("sub");
            let sibling = dir.join("paper-other");
            let recovery_base = dir.join("recovery");
            std::fs::create_dir_all(&sub_dir).unwrap();
            std::fs::create_dir_all(&sibling).unwrap();
            let main_tex = paper.join("main.tex");
            let nested_tex = sub_dir.join("intro.tex");
            std::fs::write(&main_tex, "on disk\n").unwrap();
            std::fs::write(&nested_tex, "nested\n").unwrap();
            std::fs::write(sibling.join("main.tex"), "other\n").unwrap();

            // Folder launch loading.
            {
                let (buffers, orphans) =
                    make_orphan(&recovery_base, &paper, "main.tex", "on disk\n", "draft folder\n");
                let (mut st, _rx) = make_state();
                st.model.phase = WorkspacePhase::Loading(paper.clone());
                let (decision, remaining) = st.accept_restore(&paper, buffers, orphans);
                assert_eq!(decision, RestoreDecision::AttachToLoading);
                assert!(remaining.is_none());
                assert_eq!(st.restoring.len(), 1);
                assert!(st.recovered.is_some());
                st.recovered = None;
            }

            // File launch loading (both root file and nested file), followed by load completion.
            {
                let recovery_file_base = dir.join("recovery-file");
                let (buffers, orphans) =
                    make_orphan(&recovery_file_base, &paper, "main.tex", "on disk\n", "draft file\n");
                let (mut st, _rx) = make_state();
                st.model.phase = WorkspacePhase::Loading(main_tex.clone());
                let (decision, remaining) = st.accept_restore(&paper, buffers, orphans);
                assert_eq!(decision, RestoreDecision::AttachToLoading);
                assert!(remaining.is_none());
                assert_eq!(st.restoring.len(), 1);

                let session = open_clean_session(&mut st, &paper, "main.tex", "on disk\n");
                st.continue_restore(false);
                assert!(st.restoring.is_empty());
                assert_eq!(session.snapshot().text, "draft file\n");
                assert!(st.model.can_save());
            }

            // Nested file matches, while sibling prefix and explicit subdirectory do not.
            assert!(loading_matches_root(&nested_tex, &paper));
            assert!(!loading_matches_root(&sibling.join("main.tex"), &paper));
            assert!(!loading_matches_root(&sub_dir, &paper));

            let _ = std::fs::remove_dir_all(&dir);
        });
    }

    /// R22D-03: clicking Restore while a different project is open or loading
    /// never silently drops the request — it notifies via toast and keeps the
    /// recovery copies on disk for the next empty window.
    #[test]
    fn accept_restore_with_different_open_or_loading_project_notifies_and_keeps_copies() {
        crate::app_ui::on_shared_gtk_thread(|| {
            libadwaita::init().unwrap();
            let dir = unique_dir("different-project");
            let paper = dir.join("paper");
            let other = dir.join("other");
            let recovery_base = dir.join("recovery");
            std::fs::create_dir_all(&paper).unwrap();
            std::fs::create_dir_all(&other).unwrap();

            // Different project already open.
            {
                let (buffers, orphans) =
                    make_orphan(&recovery_base, &paper, "main.tex", "on disk\n", "draft\n");
                let (mut st, _rx) = make_state();
                open_clean_session(&mut st, &other, "other.tex", "other\n");
                LAST_TOAST.take();

                let (decision, remaining) = st.accept_restore(&paper, buffers, orphans);
                assert_eq!(decision, RestoreDecision::KeptForOtherProject);
                assert!(remaining.is_some());
                drop(remaining);
                assert!(!LAST_TOAST.take().is_empty(), "must notify instead of silently returning");
                assert!(st.restoring.is_empty());
                assert_eq!(Orphans::find(&recovery_base, None).buffers.len(), 1);
            }

            // Different project currently loading.
            {
                let recovery_loading = dir.join("recovery-loading");
                let (buffers, orphans) =
                    make_orphan(&recovery_loading, &paper, "main.tex", "on disk\n", "draft\n");
                let (mut st, _rx) = make_state();
                st.model.phase = WorkspacePhase::Loading(other.clone());
                LAST_TOAST.take();

                let (decision, remaining) = st.accept_restore(&paper, buffers, orphans);
                assert_eq!(decision, RestoreDecision::KeptForOtherProject);
                assert!(remaining.is_some());
                drop(remaining);
                assert!(!LAST_TOAST.take().is_empty(), "must notify instead of silently returning");
                assert!(st.restoring.is_empty());
                assert_eq!(Orphans::find(&recovery_loading, None).buffers.len(), 1);
            }

            let _ = std::fs::remove_dir_all(&dir);
        });
    }

    /// Clicking Restore while another restore is already in progress must not
    /// overwrite `restoring` and must keep the second set of copies on disk.
    #[test]
    fn accept_restore_does_not_overwrite_in_progress_restore() {
        crate::app_ui::on_shared_gtk_thread(|| {
            libadwaita::init().unwrap();
            let dir = unique_dir("already-restoring");
            let paper = dir.join("paper");
            let base_a = dir.join("rec-a");
            let base_b = dir.join("rec-b");
            std::fs::create_dir_all(&paper).unwrap();

            let (buffers_a, orphans_a) =
                make_orphan(&base_a, &paper, "main.tex", "on disk\n", "in progress\n");
            let (buffers_b, orphans_b) =
                make_orphan(&base_b, &paper, "intro.tex", "on disk\n", "second draft\n");
            let (mut st, _rx) = make_state();
            st.restoring = buffers_a;
            st.recovered = Some(orphans_a);
            LAST_TOAST.take();

            let (decision, remaining) = st.accept_restore(&paper, buffers_b, orphans_b);
            assert_eq!(decision, RestoreDecision::AlreadyRestoring);
            assert!(remaining.is_none());
            assert_eq!(st.restoring.len(), 1);
            assert_eq!(st.restoring[0].text, "in progress\n");
            assert!(!LAST_TOAST.take().is_empty());
            assert_eq!(Orphans::find(&base_b, None).buffers.len(), 1);

            st.recovered = None;
            let _ = std::fs::remove_dir_all(&dir);
        });
    }

    /// R22D-03 guardrail: restoring into an already-open project must never
    /// overwrite post-launch unsaved edits, and must keep the crashed copy on disk.
    #[test]
    fn restore_into_open_project_preserves_post_launch_unsaved_edits() {
        crate::app_ui::on_shared_gtk_thread(|| {
            libadwaita::init().unwrap();
            let dir = unique_dir("preserve-edits");
            let paper = dir.join("paper");
            let recovery_base = dir.join("recovery");
            std::fs::create_dir_all(&paper).unwrap();

            let (buffers, orphans) =
                make_orphan(&recovery_base, &paper, "main.tex", "on disk\n", "older crashed draft\n");
            let (mut st, _rx) = make_state();
            let session = open_clean_session(&mut st, &paper, "main.tex", "on disk\n");
            let revision = session.snapshot().revision;
            session
                .apply(
                    DocumentMutation::ReplaceText("new post-launch typing\n".into()),
                    revision,
                )
                .unwrap();
            st.model.document_snapshot = Some(session.snapshot());

            let (decision, remaining) = st.accept_restore(&paper, buffers, orphans);
            assert_eq!(decision, RestoreDecision::RestoreIntoOpen);
            assert!(remaining.is_none());
            assert_eq!(session.snapshot().text, "new post-launch typing\n");
            assert_eq!(session.snapshot().save_state, DocumentSaveState::Dirty);
            assert_eq!(Orphans::find(&recovery_base, None).buffers.len(), 1);

            let _ = std::fs::remove_dir_all(&dir);
        });
    }

    /// R22D-08 guardrail: a recovered buffer whose text already equals the file
    /// on disk must remain Clean (`can_save` stays false) and discard the stale copy.
    #[test]
    fn restore_identical_to_disk_stays_clean() {
        crate::app_ui::on_shared_gtk_thread(|| {
            libadwaita::init().unwrap();
            let dir = unique_dir("identical-disk");
            let paper = dir.join("paper");
            let recovery_base = dir.join("recovery");
            std::fs::create_dir_all(&paper).unwrap();

            let (buffers, orphans) =
                make_orphan(&recovery_base, &paper, "main.tex", "before\n", "already on disk\n");
            let (mut st, _rx) = make_state();
            let own_store = RecoveryStore::open(&recovery_base).unwrap();
            let own_dir = own_store.dir().to_path_buf();
            st.recovery = Some(RecoveryWriter::new(own_store));
            let session = open_clean_session(&mut st, &paper, "main.tex", "already on disk\n");
            assert!(!st.model.can_save());

            let (decision, remaining) = st.accept_restore(&paper, buffers, orphans);
            assert_eq!(decision, RestoreDecision::RestoreIntoOpen);
            assert!(remaining.is_none());
            assert_eq!(session.snapshot().save_state, DocumentSaveState::Clean);
            assert_eq!(
                st.model.document_snapshot.as_ref().unwrap().save_state,
                DocumentSaveState::Clean
            );
            assert!(!st.model.can_save(), "identical-to-disk restore must stay Clean");
            assert!(Orphans::find(&recovery_base, Some(&own_dir)).buffers.is_empty());

            st.close_recovery();
            let _ = std::fs::remove_dir_all(&dir);
        });
    }
}
