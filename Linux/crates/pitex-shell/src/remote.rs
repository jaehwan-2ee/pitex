//! Port of `RemoteSupport.swift` — the app side of the SSH feature:
//! `RemoteWorkspace` session state, `beginRemoteSession` (called from
//! `open` before any file is read) and the status/recents strings. The
//! `WorkspaceBuildExecutor` routing lives with the model (model.rs).

use remote_core::{
    MirrorWriteGate, MirrorWrites, RemoteBuildExecutor, RemoteFileState, RemoteMirror, RemoteSync, SshConnection,
};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

/// `MirrorWriteGate` over the process-wide `MirrorWrites` — Rust has no
/// `&'static` → `Arc` conversion, so the shared gate gets a named shell.
/// Public so tests and embedders can pre-register an engine through
/// `RemoteSync::install` with the same gate the app uses.
pub struct SharedGate;
impl MirrorWriteGate for SharedGate {
    fn begin_sync_commit(&self) {
        MirrorWrites::shared().begin_sync_commit();
    }
    fn end_sync_commit(&self) {
        MirrorWrites::shared().end_sync_commit();
    }
}

/// `RemoteWorkspace.Status` — `offline` carries the last transfer's error.
#[derive(Debug)]
pub enum RemoteStatus {
    Synced,
    Syncing,
    Offline(String),
}

/// A project opened through "Open via SSH": the local mirror the editor
/// works on, its sync engine and the device's build executor.
pub struct RemoteWorkspace {
    pub project: remote_core::RemoteProject,
    pub sync: Arc<RemoteSync>,
    pub executor: Arc<RemoteBuildExecutor>,
    pub status: RemoteStatus,
    /// Files changed both here and on the device since the last sync, as the
    /// banner shows them: each with what the device held then, which is what
    /// "Keep mine" decides on.
    pub conflicts: BTreeMap<String, RemoteFileState>,
    /// `lastPull` — `None` until the first successful pull (stale then).
    pub last_pull: Option<Instant>,
    /// Last offline/partial-pull diagnostic preserved while `last_pull` is
    /// `None` so an intervening push/resolve does not mask the failure.
    pub(crate) pending_offline_reason: Option<String>,
    /// Where on the device the entries trashed so far were.
    pub(crate) trashed_places: Vec<String>,
}

/// Closing the project ends its SSH logins once no other window has the
/// same remote folder open.
impl Drop for RemoteWorkspace {
    fn drop(&mut self) {
        self.sync.client.release_sessions();
    }
}

impl RemoteWorkspace {
    pub fn new(mirror: RemoteMirror) -> Self {
        let sync = RemoteSync::shared(mirror.clone(), Some(Arc::new(SharedGate)));
        sync.client.hold_sessions();
        let executor = Arc::new(RemoteBuildExecutor::new(sync.clone()));
        Self {
            project: mirror.project.clone(),
            sync,
            executor,
            status: RemoteStatus::Syncing,
            conflicts: BTreeMap::new(),
            last_pull: None,
            pending_offline_reason: None,
            trashed_places: Vec::new(),
        }
    }

    pub fn device_name(&self) -> &str {
        &self.project.connection.name
    }

    /// Detailed offline or partial-sync diagnostic, if any, for tooltips and
    /// user-facing error notices.
    pub fn offline_reason(&self) -> Option<&str> {
        match &self.status {
            RemoteStatus::Offline(reason) if !reason.trim().is_empty() => Some(reason.as_str()),
            _ => None,
        }
    }

    /// What a finished pull shows: a file it could not bring over leaves the
    /// project out of sync, and the next check pulls again.
    pub(crate) fn note_pull(&mut self, report: &remote_core::SyncReport) {
        self.conflicts = self.sync.reported_conflicts();
        if report.is_partial() {
            let reason = format!(
                "Partial sync: could not update {}.",
                report.failed.join(", ")
            );
            self.last_pull = None;
            self.pending_offline_reason = Some(reason.clone());
            self.status = RemoteStatus::Offline(reason);
        } else {
            self.last_pull = Some(Instant::now());
            self.pending_offline_reason = None;
            self.status = RemoteStatus::Synced;
        }
    }
}

/// Outcome of `begin_remote_session` for the open worker.
pub enum RemoteOpen {
    /// `selected` is not inside a mirror — a plain local open.
    NotRemote,
    /// The workspace is ready (synced, or offline with a cached mirror).
    Ready(Box<RemoteWorkspace>),
    /// Nothing cached and the device is unreachable — fail the open.
    Failed { device: String, error: String },
}

/// `beginRemoteSession(for:)` — a mirror path makes this a remote
/// workspace and pulls the device's current state; a failed pull still
/// opens the cached copy (offline) when there is one, and fails the open
/// when there is none.
pub fn begin_remote_session(selected: &Path) -> RemoteOpen {
    begin_remote_session_in_store(selected, &RemoteMirror::default_store())
}

fn begin_remote_session_in_store(selected: &Path, store: &Path) -> RemoteOpen {
    let Some(mirror) = RemoteMirror::containing(selected, store) else {
        return RemoteOpen::NotRemote;
    };
    let mut workspace = RemoteWorkspace::new(mirror.clone());
    let cached = std::fs::read_dir(mirror.root())
        .map(|mut entries| entries.next().is_some())
        .unwrap_or(false);
    match workspace.sync.pull() {
        Ok(report) => {
            workspace.note_pull(&report);
            RemoteOpen::Ready(Box::new(workspace))
        }
        Err(error) => {
            if !cached {
                return RemoteOpen::Failed {
                    device: workspace.project.connection.name.clone(),
                    error: error.to_string(),
                };
            }
            let reason = error.to_string();
            workspace.pending_offline_reason = Some(reason.clone());
            workspace.status = RemoteStatus::Offline(reason);
            RemoteOpen::Ready(Box::new(workspace))
        }
    }
}

/// `summary(_:)` — `user@destination:port` for the connection rows.
pub fn connection_summary(connection: &SshConnection) -> String {
    let mut text = connection.destination.clone();
    if let Some(user) = &connection.user {
        if !user.is_empty() {
            text = format!("{user}@{text}");
        }
    }
    if let Some(port) = connection.port {
        text += &format!(":{port}");
    }
    text
}

/// `remote.statusText` — the window-title subtitle while a remote project
/// is open.
pub fn status_text(language: &str, workspace: &RemoteWorkspace) -> String {
    let device = workspace.device_name();
    if !workspace.conflicts.is_empty() {
        return crate::l10n::trn(
            language,
            "remote.status.conflicts",
            &[device, &workspace.conflicts.len().to_string()],
        );
    }
    match &workspace.status {
        RemoteStatus::Synced => crate::l10n::trn(language, "remote.status.synced", &[device]),
        RemoteStatus::Syncing => crate::l10n::trn(language, "remote.status.syncing", &[device]),
        RemoteStatus::Offline(reason) => {
            let base = crate::l10n::trn(language, "remote.status.offline", &[device]);
            let reason = reason.trim();
            if reason.is_empty() {
                base
            } else {
                format!("{base} ({reason})")
            }
        }
    }
}

/// `recentTitle(for:)` — an Open Recent label naming the device a mirror
/// belongs to.
pub fn recent_title(language: &str, url: &Path) -> String {
    let name = url
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| url.display().to_string());
    match RemoteMirror::containing(url, &RemoteMirror::default_store()) {
        Some(mirror) => crate::l10n::trn(
            language,
            "remote.recent_title",
            &[&name, &mirror.project.connection.name],
        ),
        None => name,
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use remote_core::{RemoteProject, SshClient};
    use std::path::PathBuf;

    struct TempDir(PathBuf);

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn opening_remote_project_never_uploads_cached_edits() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let temporary = TempDir(std::env::temp_dir().join(format!(
            "pitex-remote-open-{}-{nonce}",
            std::process::id()
        )));
        std::fs::create_dir_all(&temporary.0).unwrap();
        let store = std::fs::canonicalize(&temporary.0).unwrap().join("store");
        let connection = SshConnection::new("test", "unused.test", None, None, None);
        let mirror = RemoteMirror::prepare(
            RemoteProject::new(connection.clone(), "/project"),
            &store,
        )
        .unwrap();
        let cached_file = mirror.root().join("main.tex");
        std::fs::write(&cached_file, "% cached edit\n").unwrap();

        // Empty remote listing. A push would make another SSH request to
        // probe the cached file before attempting an upload.
        let calls = temporary.0.join("ssh-calls");
        let executable = temporary.0.join("ssh");
        crate::write_test_executable(
            &executable,
            &format!(
                "#!/bin/sh\nprintf 'call\\n' >> {}\n",
                SshClient::quote(calls.to_str().unwrap())
            ),
            0o700,
        );
        let mut client = SshClient::new(connection);
        client.ssh_executable = executable;
        client.control_directory = None;
        RemoteSync::install(mirror, client, Some(Arc::new(SharedGate)));

        let RemoteOpen::Ready(workspace) = begin_remote_session_in_store(&cached_file, &store) else {
            panic!("cached remote project should open");
        };
        assert!(matches!(workspace.status, RemoteStatus::Synced), "{:?}", workspace.status);
        assert!(workspace.last_pull.is_some());
        assert_eq!(std::fs::read_to_string(calls).unwrap(), "call\n");
        assert_eq!(std::fs::read_to_string(cached_file).unwrap(), "% cached edit\n");
    }

    /// R6B-45: Reopening the same remote folder with a connection that differs
    /// only in `identity_file` must rebind the shared sync client.
    #[test]
    fn reopening_mirror_with_different_identity_rebinds_client() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let temporary = TempDir(std::env::temp_dir().join(format!(
            "pitex-remote-id-{}-{nonce}",
            std::process::id()
        )));
        std::fs::create_dir_all(&temporary.0).unwrap();
        let store = std::fs::canonicalize(&temporary.0).unwrap().join("store");

        let conn_one = SshConnection::new(
            "lab",
            "host.example.invalid",
            Some("alice".into()),
            Some(2222),
            Some("/keys/one".into()),
        );
        let conn_two = SshConnection::new(
            "lab",
            "host.example.invalid",
            Some("alice".into()),
            Some(2222),
            Some("/keys/two".into()),
        );

        let mirror_one =
            RemoteMirror::prepare(RemoteProject::new(conn_one, "/paper"), &store).unwrap();
        let ws_one = RemoteWorkspace::new(mirror_one.clone());
        assert_eq!(
            ws_one.sync.client.connection.identity_file.as_deref(),
            Some("/keys/one")
        );
        drop(ws_one);

        let mirror_two =
            RemoteMirror::prepare(RemoteProject::new(conn_two, "/paper"), &store).unwrap();
        assert_eq!(mirror_one.directory, mirror_two.directory);
        let loaded = RemoteMirror::containing(&mirror_two.root(), &store).unwrap();
        let ws_two = RemoteWorkspace::new(loaded);
        assert_eq!(
            ws_two.project.connection.identity_file.as_deref(),
            Some("/keys/two")
        );
        assert_eq!(
            ws_two.sync.client.connection.identity_file.as_deref(),
            Some("/keys/two")
        );
    }

    /// R6B-46: Pulling an unchanged device file whose local mirror copy was
    /// removed must re-download and restore the missing local file.
    #[test]
    fn opening_remote_project_restores_locally_missing_unchanged_file() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let temporary = TempDir(std::env::temp_dir().join(format!(
            "pitex-remote-restore-{}-{nonce}",
            std::process::id()
        )));
        std::fs::create_dir_all(&temporary.0).unwrap();
        let root_tmp = std::fs::canonicalize(&temporary.0).unwrap();
        let store = root_tmp.join("store");
        let device_root = root_tmp.join("device");
        std::fs::create_dir_all(&device_root).unwrap();
        let content = b"% chapter restored from device\n";
        std::fs::write(device_root.join("chapter.tex"), content).unwrap();

        let connection = SshConnection::new("test", "unused.test", None, None, None);
        let mirror = RemoteMirror::prepare(
            RemoteProject::new(connection.clone(), device_root.to_str().unwrap()),
            &store,
        )
        .unwrap();

        // Seed manifest as if chapter.tex was previously synced, while deleting
        // chapter.tex from the local mirror.
        let mut manifest = std::collections::HashMap::new();
        manifest.insert("chapter.tex".to_string(), remote_core::sha256_hex(content));
        std::fs::write(
            mirror.manifest_path(),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();
        assert!(!mirror.root().join("chapter.tex").exists());

        // Fake ssh executes the remote command locally via /bin/sh -c.
        let executable = root_tmp.join("ssh");
        crate::write_test_executable(
            &executable,
            "#!/bin/sh\nwhile [ \"$#\" -gt 1 ]; do shift; done\nexec /bin/sh -c \"$1\"\n",
            0o700,
        );
        let mut client = SshClient::new(connection);
        client.ssh_executable = executable;
        client.control_directory = None;
        RemoteSync::install(mirror.clone(), client, Some(Arc::new(SharedGate)));

        let RemoteOpen::Ready(workspace) = begin_remote_session_in_store(&mirror.root(), &store) else {
            panic!("remote project should open");
        };
        assert!(
            matches!(workspace.status, RemoteStatus::Synced),
            "{:?}",
            workspace.status
        );
        assert_eq!(
            std::fs::read(mirror.root().join("chapter.tex")).unwrap(),
            content
        );
    }

    /// A file that did not come over on open shows as a partial sync, not as
    /// Connected, like the pulls after it.
    #[test]
    fn opening_a_remote_project_reports_a_partial_pull() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let temporary = TempDir(std::env::temp_dir().join(format!(
            "pitex-remote-partial-{}-{nonce}",
            std::process::id()
        )));
        std::fs::create_dir_all(&temporary.0).unwrap();
        let base = std::fs::canonicalize(&temporary.0).unwrap();
        let (store, device) = (base.join("store"), base.join("device"));
        std::fs::create_dir_all(&device).unwrap();
        std::fs::write(device.join("main.tex"), "doc\n").unwrap();
        std::fs::write(device.join("refs"), "a file on the device\n").unwrap();
        let connection = SshConnection::new("test", "unused.test", None, None, None);
        let project = RemoteProject::new(connection.clone(), device.to_str().unwrap());
        let mirror = RemoteMirror::prepare(project, &store).unwrap();
        // A folder with a file of one's own stands where `refs` belongs.
        std::fs::create_dir_all(mirror.root().join("refs")).unwrap();
        std::fs::write(mirror.root().join("refs/mine.bib"), "mine\n").unwrap();
        let executable = base.join("ssh");
        crate::write_test_executable(
            &executable,
            "#!/bin/sh\nwhile [ \"$#\" -gt 1 ]; do shift; done\nexec /bin/sh -c \"$1\"\n",
            0o700,
        );
        let mut client = SshClient::new(connection);
        client.ssh_executable = executable;
        client.control_directory = None;
        RemoteSync::install(mirror.clone(), client, Some(Arc::new(SharedGate)));

        let RemoteOpen::Ready(workspace) = begin_remote_session_in_store(&mirror.root(), &store) else {
            panic!("remote project should open");
        };
        assert_eq!(std::fs::read(mirror.root().join("main.tex")).unwrap(), b"doc\n");
        let RemoteStatus::Offline(reason) = &workspace.status else {
            panic!("{:?}", workspace.status);
        };
        assert!(reason.contains("refs"), "{reason}");
        assert!(workspace.last_pull.is_none(), "the next check pulls again");
    }

    #[test]
    fn r14_win_partial_pull_clears_last_pull_and_surfaces_reason() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = TempDir(std::env::temp_dir().join(format!(
            "pitex-r14-remote-status-{}-{nonce}",
            std::process::id()
        )));
        let conn = SshConnection::new("lab", "host.test", None, None, None);
        let mirror = RemoteMirror::prepare(RemoteProject::new(conn, "/remote/paper"), &dir.0).unwrap();
        let mut ws = RemoteWorkspace::new(mirror);
        ws.note_pull(&remote_core::SyncReport::default());
        assert!(ws.last_pull.is_some());
        assert!(ws.offline_reason().is_none());
        let mut partial = remote_core::SyncReport::default();
        partial.failed.push("main.tex".into());
        ws.note_pull(&partial);
        let label = status_text("en", &ws);
        assert!(ws.last_pull.is_none(), "partial pull kept stale last_pull");
        assert!(label.contains("main.tex"), "status_text discarded Offline reason: {label:?}");
        assert!(
            ws.offline_reason().is_some_and(|r| r.contains("main.tex")),
            "offline_reason should surface partial-sync detail"
        );
    }
}
