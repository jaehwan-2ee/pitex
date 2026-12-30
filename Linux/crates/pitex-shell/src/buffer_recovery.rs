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

    /// Puts recovered text into the buffers of the project that just
    /// opened, activating each file in turn; called again as each opens, or
    /// `failed` to.
    pub(crate) fn continue_restore(&mut self, failed: bool) {
        let root = self.model.project_url.clone();
        let mut restored = Vec::new();
        while let Some(buffer) = self.restoring.first() {
            let in_root = root.as_ref() == Some(&buffer.root);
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
                let listed = self.model.project_files.contains(&buffer.url());
                let requested = self.restore_requested.as_ref() == Some(&buffer.path);
                if !in_root || !listed || requested {
                    // The user opened something else meanwhile: the copy
                    // stays and is offered again at the next launch.
                    let interrupted = if in_root { listed && !failed } else { root.is_some() };
                    let buffer = self.take_newest_draft();
                    if !interrupted {
                        self.unplaced.push(buffer);
                    }
                    continue;
                }
                self.restore_requested = Some(buffer.path.clone());
                let url = buffer.url();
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
        self.restoring.retain(|other| other.root != buffer.root || other.path != buffer.path);
        buffer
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

/// Asks whether to restore the first crashed project's unsaved buffers, then
/// about the next project until one is restored into this window. The rest
/// waits for the next empty window.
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
